//! (Regions, step 3) Three machines with a part of the world each, which tell each other what comes near (world-model.md 3.5b),
//! beside one that has everything: the same entries, some of them late, and messages that take a few frames. Once nothing is on
//! its way, each has what lies in its places exactly as the whole world has it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_replica::mock::MockClock;
use pe_replica::replica::sending::EditLacks;
use pe_replica::replica::telling::HearError;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::acting::ActAt;
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::told::{BEFORE, Cause, Heard, Leap, RUN, Said, State, THINGS, Tells, Told, state_hash};
use pe_seams::{
    Before, Class, DomainId, EntryRef, EntrySource, Frame, Hash, HostTime, MemberKey, ObjectId, Offset, Outcome, Pos,
    Reason, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::{Access, Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Precondition, Row, Target, Transaction};
use pe_world::here::{CellState, Here, Known};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Cells of 32 m, one for each site.
const SITE: i32 = ORDINARY;
/// From 256 m on, every cell is here: the floor and the ship lie in one.
const ALL_FROM: i32 = -2;
const SITES: u128 = 9;
/// Boxes in each site's tower.
const HIGH: u128 = 4;
/// Each player stands at the middle one of three sites of their own, with a range of one cell on every side.
const PLAYERS: usize = 3;
/// Lists of what two both work out are there at its multiples.
const EVERY: u64 = 5;
/// The frame at which they have all signed that.
const SIGNED: u64 = 2;
/// The object with the world's settings.
const SETTINGS: u128 = 8;
/// As light as this (6.25 kg a box), all pushes of a player stay within what they may do in a second.
const DENSITY: f32 = 50.0;
/// Large enough to lie in a cell that everybody has, whatever their places.
const SHIP: u128 = 7;
/// A lamp without a body, and a post that nothing moves: at sites 0 and 2, in the tests that have them.
const LAMP: u128 = 20;
const POST: u128 = 21;
/// A part of the uppermost box of site 0, a shape without a body of its own.
const DOOR: u128 = 22;
/// A house at site 2 in larger cells than that, with a wall that is a part of it.
const HOUSE: u128 = 23;
const WALL: u128 = 24;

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

/// Nothing brakes it but what it touches.
fn free(kind: u32, density: f32) -> RigidBody {
    let free = RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
    RigidBody { kind, density, ..free }
}

fn cuboid(half: [f32; 3]) -> Collider {
    Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }
}

fn genesis(keys: &TestKeys, ship: bool) -> World {
    let mut w = World::new(1, BlobStore::default());
    let k = keys.key(0);
    for m in 0..PLAYERS {
        w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
    }
    w.create(oid(SETTINGS), None, k, GENESIS).expect("made");
    w.set_access(oid(SETTINGS), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    let mut make = |id: ObjectId, at: Pos, kind: u32, density: f32, half: [f32; 3]| {
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        w.insert(id, free(kind, density)).expect("a body");
        w.insert(id, cuboid(half)).expect("a shape");
    };
    make(oid(1), pos(144.0, -0.5, 16.0), body_kind::STATIC, DENSITY, [160.0, 0.5, 20.0]);
    if ship {
        // A raft of 120 m along the row, beside the towers.
        make(oid(SHIP), pos(144.0, 0.5, 24.0), body_kind::DYNAMIC, 0.001 * DENSITY, [60.0, 0.5, 2.0]);
    }
    for site in 0..SITES {
        for n in 0..HIGH {
            let off = 0.05 * ((n * 7 + site * 3) % 5) as f64;
            let at = pos(middle(site) + off, 0.25 + 0.5 * n as f64, 16.0 - off);
            make(brick(site, n), at, body_kind::DYNAMIC, DENSITY, [0.25; 3]);
        }
    }
    w
}

/// The site where player `p` stands at first.
fn first(p: usize) -> u128 {
    3 * p as u128 + 1
}

/// What somebody at a site signs.
fn stand(site: u128) -> Centres {
    Centres::of(pos(middle(site), 1.0, 16.0), SITE).expect("a place")
}

/// The cells of one level in range of somebody there.
fn cells(site: u128, level: i32) -> impl Iterator<Item = CellKey> {
    let c = stand(site).at(level).expect("a level there is").c;
    let all = (-1..=1).flat_map(|x| (-1..=1).flat_map(move |y| (-1..=1).map(move |z| [x, y, z])));
    all.map(move |by| CellKey { level, c: std::array::from_fn(|a| c[a] + by[a]) })
}

fn known(within: bool) -> Known {
    Known { state: CellState::Whole { since: Frame(0) }, within }
}

/// What somebody has who stands at site `at`, the others standing at `others`.
fn here_at(at: u128, others: &[u128]) -> Here {
    let mut here = Here::only_from(ALL_FROM);
    for level in SITE..ALL_FROM {
        let mine: BTreeSet<CellKey> = cells(at, level).collect();
        let others: BTreeSet<CellKey> = others.iter().flat_map(|q| cells(*q, level)).collect();
        let up = |c: i128| c >> (level - SITE);
        // One more on every side: everybody has the cells next to theirs on each level.
        let all = |from: i128, to: i128| up(from) - 1..=up(to) + 1;
        for (x, y, z) in
            all(-3, SITES as i128 + 2).flat_map(|x| all(-3, 3).flat_map(move |y| all(-3, 3).map(move |z| (x, y, z))))
        {
            let c = CellKey { level, c: [x, y, z] };
            // Where nobody is, whoever comes there has it: nothing. Where others are, they tell what comes.
            if mine.contains(&c) || !others.contains(&c) {
                here.set(c, known(level == SITE));
            } else if level == SITE {
                // Nobody is present in cells as small as those in it. There is nothing in them either.
                let half = |a: usize, k: usize| 2 * c.c[a] + (k >> a & 1) as i128;
                let small = |k: usize| CellKey { level: SITE - 1, c: std::array::from_fn(|a| half(a, k)) };
                (0..8).for_each(|k| here.set(small(k), known(true)));
            }
        }
    }
    here
}

/// The world with only what is in the places of somebody at `at`, the others standing at `others`.
fn part(w: &World, at: u128, others: &[u128], ship: bool) -> World {
    let near = |s: u128| s.abs_diff(at) <= 1;
    let ids = (0..SITES).filter(|s| near(*s)).flat_map(|s| (0..HIGH).map(move |n| brick(s, n))).chain([oid(1)]);
    let more = [(LAMP, 0), (POST, 2)].into_iter().filter(|(x, s)| near(*s) && w.store().exists(oid(*x)));
    let ids = ids.chain(more.map(|(x, _)| oid(x))).chain(ship.then_some(oid(SHIP)));
    // By the cells of 64 m, of which site 2 is in the second.
    let house = [HOUSE, WALL].into_iter().filter(|x| (at / 2).abs_diff(1) <= 1 && w.store().exists(oid(*x)));
    let ids = ids.chain(house.map(oid));
    let mut out = w.part(ids).expect("the same registry");
    out.set_here(here_at(at, others));
    out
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

/// How far back a change is stepped again in the live line, where a copy takes the older ones, and how far back those go.
const SHORT: u64 = 6;
const BEHIND: u64 = 64;

struct Machine {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    /// Whether a copy steps older changes beside it.
    beside: bool,
}

impl Machine {
    fn new(w: World, beside: bool) -> Machine {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = if beside { SHORT } else { u64::MAX };
        config.cut_every = 8;
        config.skip_replay_roots = false;
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        let r = if beside { r.with_reruns().with_swaps(15) } else { r };
        Machine { r, source: Source::default(), beside }
    }

    /// One of the three players' machines.
    fn of(w: World, me: MemberKey, beside: bool) -> Machine {
        let mut m = Machine::new(w, beside);
        m.r.tell_others(me, EVERY);
        // They had all their places from the start.
        m.r.places_load_within(0);
        // Off the end of the row there is nothing at all. Until they have signed where they are, nobody says that they would tell what
        // comes from there; nothing does so soon.
        let (first, last) = (pos(0.0, -32.0, -32.0), pos(32.0 * SITES as f64, 64.0, 64.0));
        let off = move |lo: Pos, hi: Pos| (0..3).any(|a| (hi - first).0[a] < 0.0 || (lo - last).0[a] > 0.0);
        m.r.ask_who_tells(Arc::new(move |f, lo, hi| f.0 <= SIGNED || off(lo, hi)));
        m
    }

    fn to(&mut self, f: u64) {
        self.source.horizon = self.beside.then(|| Frame(f.saturating_sub(BEHIND)));
        self.r.advance(Frame(f), &mut self.source);
        // A copy that has just taken the live line's place stands some frames back, and is stepped on by the next call.
        if self.beside && self.r.frame() < Frame(f) {
            self.r.advance(Frame(f), &mut self.source);
        }
        let (reruns, cells) = (self.r.reruns(), self.r.cell_counts());
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0), "{reruns:?}, {cells:?}");
    }
}

fn push(b: &mut EntryBuilder, f: u64, object: ObjectId, impulse: [f32; 3]) -> SignedEntry {
    b.next(Class::Input, Frame(f), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
}

/// Where a body is, how it moves, whether it's awake, and its place in the world.
type Seen = (Option<pe_physics::Pose>, Option<([f32; 3], [f32; 3])>, Option<bool>, Option<Transform>);

fn seen(m: &Machine, x: ObjectId) -> Seen {
    let ph = m.r.physics();
    let at = m.r.world().world().store().get::<Transform>(x).copied();
    (ph.pose(x).ok(), ph.velocity(x).ok(), ph.is_awake(x).ok(), at)
}

/// Three machines and the whole world, and what is on its way between them.
struct Net {
    whole: Machine,
    parts: Vec<Machine>,
    keys: Vec<MemberKey>,
    /// The site where each stands.
    stands: Vec<u128>,
    /// When it arrives, from whom, for whom.
    line: VecDeque<(u64, usize, usize, Heard)>,
    delay: u64,
    /// Whoever is to send a state doesn't, so it has to be asked for.
    silent: bool,
    /// Whether somebody may guess anything.
    guesses: bool,
    /// What was done, for who was too far away to do it: such an action does nothing, and a test of what it does would
    /// test nothing.
    acts: Vec<EntryRef>,
    /// Whether that may happen here.
    too_far: bool,
    /// Now and then a message is lost, from one to another.
    lossy: bool,
    lost: [[bool; PLAYERS]; PLAYERS],
    sent: u64,
    /// When whom was asked for which.
    asked: BTreeMap<(usize, Hash), u64>,
    told: u64,
    back: u64,
    /// Who told whom of what from afar, as it is and as it was before the step.
    leaps: BTreeSet<(usize, usize, ObjectId)>,
    before: BTreeSet<(usize, usize, ObjectId)>,
    /// How many things were in the lists of what two both work out.
    both: std::cell::Cell<usize>,
}

impl Net {
    /// With everybody's first entry, which says where they are.
    fn new(w: World, how: [bool; 2], delay: u64, keys: &TestKeys, b: &mut [EntryBuilder]) -> Net {
        Net::at(w, how, delay, keys, b, [0, 1, 2].map(first))
    }

    /// [`Self::new`], with the players at these sites.
    fn at(
        w: World,
        [ship, beside]: [bool; 2],
        delay: u64,
        keys: &TestKeys,
        b: &mut [EntryBuilder],
        stands: [u128; PLAYERS],
    ) -> Net {
        let all: Vec<MemberKey> = (0..PLAYERS).map(|p| keys.key(p)).collect();
        let others = |p: usize| (0..PLAYERS).filter(|q| *q != p).map(|q| stands[q]).collect::<Vec<_>>();
        let one = |p: usize| Machine::of(part(&w, stands[p], &others(p), ship), all[p], beside);
        let parts = (0..PLAYERS).map(one).collect();
        let (line, asked) = (VecDeque::new(), BTreeMap::new());
        let mut net = Net {
            whole: Machine::new(w, false),
            parts,
            keys: all,
            stands: stands.to_vec(),
            line,
            delay,
            silent: false,
            guesses: false,
            acts: Vec::new(),
            too_far: false,
            lossy: false,
            lost: Default::default(),
            sent: 0,
            asked,
            told: 0,
            back: 0,
            leaps: BTreeSet::new(),
            before: BTreeSet::new(),
            both: Default::default(),
        };
        for (p, b) in b.iter_mut().enumerate() {
            let here = Input::Present { centres: stand(stands[p]), jumps: false };
            net.add(&b.next(Class::Input, Frame(SIGNED), Bytes::from(here.encode())));
        }
        net
    }

    fn add(&mut self, e: &SignedEntry) {
        self.acts.push(e.id());
        self.parts.iter_mut().chain([&mut self.whole]).for_each(|m| m.source.add(e.clone()));
    }

    /// What was refused because its author was too far away.
    fn refused_far(&self) -> usize {
        let far = |e: &&EntryRef| {
            let outcome = self.whole.r.outcome(e).map(|(_, o)| o);
            matches!(outcome, Some(Outcome::Refused { reason: Reason::TooFar { .. }, .. }))
        };
        self.acts.iter().filter(far).count()
    }

    /// Steps everybody to `f`. `false` while anything is on its way.
    fn to(&mut self, f: u64) -> bool {
        self.whole.to(f);
        assert!(self.too_far || self.refused_far() == 0, "frame {f}: somebody did something too far away");
        let mut quiet = true;
        while self.line.front().is_some_and(|(at, ..)| *at <= f) {
            let (_, from, to, m) = self.line.pop_front().expect("one");
            let r = &mut self.parts[to].r;
            match m {
                Heard::Told { teller, anew, told } => {
                    r.hear_all(teller, anew, told).unwrap_or_else(|e| panic!("frame {f}, {from} to {to}: {e:?}"));
                }
                Heard::States(all) => all.into_iter().for_each(|s| r.hear_state(s).expect("sound")),
                Heard::Asked { by, hashes } => {
                    // It may have been taken back there by now.
                    let found = Heard::States(r.states_told(&hashes));
                    let to_whom = self.place(&by);
                    self.line.push_back((f + self.delay, to, to_whom, found));
                }
            }
        }
        for p in 0..PLAYERS {
            self.parts[p].to(f);
            self.parts[p].r.take_what_waited();
            for (who, mut told) in self.parts[p].r.to_tell() {
                quiet = false;
                let q = self.place(&who);
                assert_ne!(p, q, "nobody tells themselves");
                for t in &mut told {
                    assert!(self.guesses || !t.said.is_some_and(|s| s.open), "frame {f}: a guess is told");
                    self.told += u64::from(t.said.is_some());
                    self.back += u64::from(t.said.is_none());
                    self.leaps.extend(t.leap.map(|_| (p, q, t.what)));
                    let before = t.state.as_ref().is_some_and(|s| s[0] == BEFORE);
                    self.before.extend(before.then_some((p, q, t.what)));
                    t.state = t.state.take().filter(|_| !self.silent);
                }
                self.sent += 1;
                // Every so often a message is lost, and a while later all of it is told once more.
                if self.lossy && self.sent.is_multiple_of(7) {
                    self.lost[p][q] = true;
                } else {
                    self.line.push_back((f + self.delay, p, q, Heard::Told { teller: self.keys[p], anew: None, told }));
                }
            }
            for q in (0..PLAYERS).filter(|_| f.is_multiple_of(40)) {
                if std::mem::take(&mut self.lost[p][q]) {
                    quiet = false;
                    let from = Frame(0);
                    let told = self.parts[p].r.tell_again(&self.keys[q], from);
                    let all = Heard::Told { teller: self.keys[p], anew: Some(from), told };
                    self.line.push_back((f + self.delay, p, q, all));
                }
            }
        }
        // Whoever has a hash and no state asks, there and back, once it should have come.
        for p in 0..PLAYERS {
            for (hash, who) in self.parts[p].r.wanted() {
                quiet = false;
                let since = *self.asked.entry((p, hash)).or_insert(f);
                if f == since + 3 {
                    let ask = Heard::Asked { by: self.keys[p], hashes: vec![hash] };
                    self.line.push_back((f + self.delay, p, self.place(&who[0]), ask));
                }
            }
        }
        let idle = self.parts.iter().all(|m| m.r.rerun_idle());
        let whole = self.lost.iter().flatten().all(|l| !l);
        quiet && idle && whole && self.line.is_empty() && f > SIGNED
    }

    fn place(&self, who: &MemberKey) -> usize {
        self.keys.iter().position(|m| m == who).expect("one of them")
    }

    /// Every machine has what lies in its places as the whole world has it, and nothing else there.
    fn check(&self, what: &str, ship: bool) {
        let all: BTreeSet<ObjectId> = (0..SITES).flat_map(|s| (0..HIGH).map(move |n| brick(s, n))).collect();
        // What came to be meanwhile, too.
        let all: BTreeSet<ObjectId> = all.into_iter().chain(self.whole.r.world().world().store().objects()).collect();
        for (p, m) in self.parts.iter().enumerate() {
            assert!(m.r.world().world().open().is_empty(), "{what}: {p}, {:?}", m.r.world().world().open());
            let mine: BTreeSet<CellKey> = cells(self.stands[p], SITE).collect();
            let places = [m, &self.whole].map(|m| m.r.world().world().places());
            for &x in &all {
                let [here, there] = places.each_ref().map(|at| at.cell(x).is_some_and(|c| mine.contains(&c)));
                assert_eq!(here, there, "{what}, {:?}: whether {x:?} is at {p}'s", self.whole.r.frame());
                if there {
                    assert_eq!(seen(m, x), seen(&self.whole, x), "{what}, {:?}: {x:?} at {p}'s", self.whole.r.frame());
                }
            }
            // What two told each other fits.
            for (q, other) in self.parts.iter().enumerate().filter(|(q, _)| *q != p) {
                let at = m.r.frame();
                let [told, got] = [m.r.told_sum(&self.keys[q], at), other.r.got_sum(&self.keys[p], at)];
                assert_eq!(told, got, "{what}, {at:?}: what {p} told {q}");
                // What both work out outside the places they share, and it is as the whole world has it.
                let both = [m.r.both(&self.keys[q], at), other.r.both(&self.keys[p], at)];
                assert_eq!(both[0], both[1], "{what}, {at:?}: what {p} and {q} both have");
                assert_eq!(both[0].is_some(), at.0.is_multiple_of(EVERY), "{at:?}");
                for x in both.into_iter().flatten().flatten() {
                    assert_eq!(seen(m, x), seen(&self.whole, x), "{what}, {at:?}: {x:?}, which {p} and {q} have");
                    self.both.set(self.both.get() + 1);
                }
            }
            if ship {
                let x = oid(SHIP);
                assert_eq!(seen(m, x), seen(&self.whole, x), "{what}, {:?}: the ship at {p}'s", self.whole.r.frame());
            }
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

/// Towers are pushed about and boxes thrown along the row, over the borders, up to 20 frames late.
#[test]
fn three_parts_that_tell_each_other_are_the_whole_world() {
    towers_pushed_about(false);
}

/// The same where whatever comes more than 6 frames late is stepped by a copy beside the live line, which then takes its place:
/// the copy asks who needs what as the live line does.
#[test]
fn three_parts_whose_copies_tell_too_are_the_whole_world() {
    let copies = towers_pushed_about(true);
    assert!(copies > 20, "{copies} copies took the live line's place");
}

/// Gives how often a copy took the live line's place.
fn towers_pushed_about(beside: bool) -> u64 {
    let (mut copies, mut counts) = (0, 0);
    let (mut told, mut back, mut checks, mut crossed, mut both) = (0, 0, 0, 0, 0);
    for seed in 0..6u64 {
        let mut next = random(seed + 1);
        let keys = TestKeys::new(5, PLAYERS as u32);
        let ship = seed % 2 == 1;
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::new(genesis(&keys, ship), [ship, beside], 1 + seed % 5, &keys, &mut b);
        net.silent = seed >= 4;
        // A box may have gone over a border by the time somebody pushes it.
        net.too_far = true;
        net.lossy = seed == 2;
        let mut last = [SIGNED; PLAYERS];
        for f in 1..=900u64 {
            if f < 600 && next(10) == 0 {
                // Mostly beside the borders between two players, and by whoever has that place.
                let site = if next(3) == 0 { next(SITES as u64) } else { [2, 3, 5, 6][next(4) as usize] };
                let who = site as usize / 3;
                let late = who == 1;
                let at = if late { f.saturating_sub(next(20)).max(last[who] + 1) } else { f };
                if at > last[who] {
                    last[who] = at;
                    let object = brick(u128::from(site), u128::from(next(HIGH as u64)));
                    let way = if next(2) == 0 { 1.0 } else { -1.0 };
                    let impulse = match if late { 0 } else { next(3) } {
                        0 => [way * (60.0 + next(70) as f32), 15.0 + next(20) as f32, next(4) as f32 - 2.0],
                        _ => [next(8) as f32 - 4.0, 0.0, next(8) as f32 - 4.0],
                    };
                    // A push goes to everybody, for its author's sum. An edit goes only to who has the box.
                    let rubs = RigidBody { friction: 0.5 + 0.1 * next(5) as f32, ..free(body_kind::DYNAMIC, DENSITY) };
                    let rubs = Op::SetRow { id: Target::Existing(object), row: Row::of(&rubs) };
                    net.add(&match next(4) {
                        0 => edit(&mut b[who], at, vec![rubs]),
                        _ => push(&mut b[who], at, object, impulse),
                    });
                }
            }
            if net.to(f) {
                net.check(&format!("seed {seed}"), ship);
                checks += 1;
            }
        }
        let far = net.refused_far();
        assert!(6 * far < net.acts.len(), "seed {seed}: {far} of {} were too far away", net.acts.len());
        let places = net.whole.r.world().world().places();
        let of = |x: ObjectId| places.cell(x).map(|c| c.c[0]);
        crossed += (0..SITES)
            .flat_map(|s| (0..HIGH).map(move |n| (s, n)))
            .filter(|(s, n)| of(brick(*s, *n)) != Some(*s as i128))
            .count();
        (told, back, both) = (told + net.told, back + net.back, both + net.both.get());
        // Not every action concerns everybody. Counted once a frame is past: a machine on which nothing was stepped by a copy keeps them
        // all.
        for c in net.parts.iter().map(|m| m.r.send_counts()).filter(|c| beside && c.acts > 0) {
            assert!(c.acts > 10 && c.would < c.went && c.counted > 5, "{c:?}");
            counts += 1;
        }
        copies += net.parts.iter().map(|m| m.r.reruns().swaps).sum::<u64>();
        println!("seed {seed}: {:?}", net.parts.iter().map(|m| m.r.tell_counts()).collect::<Vec<_>>());
    }
    println!(
        "{told} told, {back} taken back, {checks} frames compared, {crossed} boxes elsewhere at the end, {both} in both"
    );
    assert!(told > 20 && back > 0 && checks > 1_000 && crossed > 12, "{told}, {back}, {checks}, {crossed}");
    assert!(both > 1_000, "{both}");
    assert!(!beside || counts > 9, "{counts}");
    copies
}

/// A box is thrown against the raft where only player 1 is. Players 0 and 2, 48 m away, have the raft and not the box: they are
/// told of it before the two meet, so their raft is moved by it as everybody else's is.
#[test]
fn a_box_that_hits_a_raft_is_told_to_everybody_who_has_the_raft() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, true), [true, false], 2, &keys, &mut b);
    net.add(&push(&mut b[1], 5, brick(4, HIGH - 1), [0.0, 10.0, 90.0]));
    let before = seen(&net.whole, oid(SHIP));
    let mut checks = 0;
    for f in 1..=400 {
        if net.to(f) {
            net.check("the raft", true);
            checks += 1;
        }
    }
    assert_ne!(seen(&net.whole, oid(SHIP)), before, "it was hit");
    assert!(checks > 100 && net.told > 0, "{checks}, {}", net.told);
}

/// Only somebody who is where a thing is can have worked it out. Player 0 takes a box in player 1's place from player 1 and not from
/// player 2, whatever hash they give it, and nothing that is of another frame or another thing than it says, or that is no
/// thing at all. Who needs a thing goes by who has its place, whether it moves or not.
#[test]
fn what_somebody_says_who_is_not_there_is_not_taken() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, false), [false; 2], 2, &keys, &mut b);
    (1..=40).for_each(|f| {
        net.to(f);
    });
    let x = brick(4, 0);
    let one = &net.parts[1].r;
    let (at, bytes) =
        (1..=40).rev().find_map(|f| Some((Frame(f), one.things_at(Frame(f), [x])?.to_bytes()?))).expect("a kept state");
    let of = |kind: u8, at: Frame, what: ObjectId| {
        let state: Arc<[u8]> = [&[kind], &bytes[..]].concat().into();
        let said = Some(Said { hash: state_hash(&state), open: false, large: false });
        vec![Told { at, what, said, state: Some(state), leap: None }]
    };
    let tell = |at, what| of(THINGS, at, what);
    let all: Vec<MemberKey> = (0..PLAYERS).map(|p| keys.key(p)).collect();
    let needs = |x| {
        let mut who = one.who_needs(at, x)?;
        who.sort();
        Some(who)
    };
    let mut everybody = all.clone();
    everybody.sort();
    assert_eq!((needs(x), needs(oid(1))), (Some(vec![all[1]]), Some(everybody)), "a box at rest, and the floor");
    assert_eq!(needs(brick(8, 0)), None, "player 1 has nothing of player 2's place");
    let Machine { r: zero, source, .. } = &mut net.parts[0];
    let has = |r: &ReplicaImpl<PeWorld>| r.world().world().store().exists(x);
    assert_eq!(zero.hear_all(keys.key(2), None, tell(at, x)), Ok(()));
    zero.advance(Frame(41), source);
    assert!(!has(zero) && zero.tell_counts().strange > 0, "{at:?}, {}, {:?}", has(zero), zero.tell_counts());
    // Of another frame, or for a thing that isn't in it.
    for (at, what) in [(Frame(at.0 - 1), x), (at, brick(8, 0))] {
        assert_eq!(zero.hear_all(keys.key(1), None, tell(at, what)), Err((1, HearError::Another)));
    }
    assert_eq!(zero.hear_all(keys.key(1), None, of(RUN, at, x)), Err((1, HearError::Kind)));
    let far = zero.hear_all(keys.key(1), None, tell(Frame(u64::MAX), x));
    assert_eq!(far, Err((1, HearError::Ahead)));
    // From player 1, though player 2 says the same of it.
    assert_eq!(zero.hear_all(keys.key(1), None, tell(at, x)), Ok(()));
    zero.advance(Frame(42), source);
    assert!(has(zero));
}

/// Somebody states that a box is only a guess of theirs. Whoever has it for real and is there tells them how it is at that frame, once,
/// and still does after a roll-back to before it; nobody else can. What two told each other fits.
#[test]
fn whoever_guesses_a_thing_is_told_how_it_is() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, false), [false; 2], 2, &keys, &mut b);
    for f in 1..=40 {
        let _ = net.to(f);
    }
    let (x, zero) = (brick(4, 0), keys.key(0));
    let one = &mut net.parts[1].r;
    let at = (1..=39).rev().map(Frame).find(|f| one.things_at(*f, [x]).is_some()).expect("a kept state");
    let _ = one.take_passed_anew();
    assert!(!one.tell_what_is_guessed(zero, Frame(99), &[x]), "nobody is there yet");
    assert!(one.tell_what_is_guessed(zero, at, &[x]) && !one.tell_what_is_guessed(zero, at, &[x]));
    assert_eq!((one.take_passed_anew(), one.take_passed_anew()), (Some(at), None));
    let all = one.to_tell();
    let [(who, told)] = &all[..] else { panic!("{all:?}") };
    let [Told { at: then, what, said: Some(said), state, leap: None }] = &told[..] else { panic!("{told:?}") };
    assert_eq!((*who, *then, *what, said.open, state.is_some()), (zero, at, x, false, true));
    // Player 2 has nothing of it.
    let two = &mut net.parts[2].r;
    two.tell_what_is_guessed(zero, at, &[x]);
    assert!(two.to_tell().is_empty());

    let r = &mut net.parts[0].r;
    let _ = r.take_passed_anew();
    assert_eq!(r.hear_all(keys.key(1), None, told.clone()), Ok(()));
    assert_eq!(r.take_passed_anew(), Some(at));
    assert_eq!(r.hear_all(keys.key(1), None, told.clone()), Ok(()));
    assert_eq!(r.take_passed_anew(), None, "said twice, nothing new");
    net.parts[0].to(41);
    net.parts[1].to(41);
    assert!(net.parts[0].r.world().world().store().exists(x));
    let fits = |net: &Net| {
        let [told, got] = [net.parts[1].r.told_sum(&keys.key(0), at), net.parts[0].r.got_sum(&keys.key(1), at)];
        assert_eq!(told, got);
    };
    fits(&net);
    // Something late moves it, from before that frame on.
    net.parts[1].source.add(push(&mut b[1], at.0 - 3, x, [3.0, 0.0, 0.0]));
    net.parts[1].to(42);
    let all = net.parts[1].r.to_tell();
    let again = all.iter().filter(|(m, _)| *m == zero).flat_map(|(_, told)| told).filter(|t| t.at == at);
    let again: Vec<Told> = again.cloned().collect();
    assert!(again.iter().any(|t| t.said.is_some_and(|s| s != *said)), "told as it is now: {again:?}");
    assert_eq!(net.parts[0].r.hear_all(keys.key(1), None, again), Ok(()));
    fits(&net);
}

/// One edit lifts the raft, which everybody has, and changes a box that only player 1 has. The others can't say whether it counted:
/// it might have been refused for the box. Player 1 tells them what became of the raft.
#[test]
fn what_an_edit_did_is_told_to_whoever_lacks_something_it_takes() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, true), [true, false], 2, &keys, &mut b);
    net.guesses = true;
    let body = RigidBody { friction: 0.9, ..free(body_kind::DYNAMIC, DENSITY) };
    let set = |id: ObjectId, row: Row| Op::SetRow { id: Target::Existing(id), row };
    let ops =
        vec![set(oid(SHIP), Row::of(&Transform::at(pos(144.0, 1.5, 24.0)))), set(brick(4, HIGH - 1), Row::of(&body))];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    net.add(&b[1].next(Class::Edit, Frame(30), Bytes::from(tx.encode())));
    let mut checks = 0;
    let mut most = 0.0f64;
    for f in 1..=300 {
        if net.to(f) {
            net.check("the edit", true);
            checks += u64::from(f > 40);
        }
        most = most.max(net.parts[0].r.physics().pose(oid(SHIP)).expect("a raft").position[1]);
    }
    assert!(checks > 100 && net.told > 0 && most > 1.2, "{checks}, {}, {most}", net.told);
}

/// `genesis` with the lamp and the post.
fn with_a_lamp(keys: &TestKeys) -> World {
    let mut w = genesis(keys, false);
    for (x, site) in [(LAMP, 0), (POST, 2)] {
        w.create(oid(x), None, keys.key(0), GENESIS).expect("made");
        w.insert(oid(x), Transform::at(pos(middle(site), 0.5, 12.0))).expect("placed");
    }
    w.insert(oid(POST), free(body_kind::STATIC, DENSITY)).expect("a body");
    w.insert(oid(POST), cuboid([0.1, 0.5, 0.1])).expect("a shape");
    w.create(oid(DOOR), Some(brick(0, HIGH - 1)), keys.key(0), GENESIS).expect("made");
    w.insert(oid(DOOR), Transform::local([0.0, 0.0, 0.2])).expect("placed");
    w.insert(oid(DOOR), cuboid([0.1; 3])).expect("a shape");
    w
}

/// Where a site is, `up` metres high and off the towers.
fn beside(site: u128, up: f64) -> Row {
    Row::of(&Transform::at(pos(middle(site), up, 12.0)))
}

fn put(x: ObjectId, site: u128, up: f64) -> Op {
    Op::SetRow { id: Target::Existing(x), row: beside(site, up) }
}

/// A copy of `x`, at a site.
fn copied(x: ObjectId, site: u128, up: f64) -> Vec<Op> {
    let of = pe_world::edit::copied_mark(&[x]);
    let copy = Op::Copy { source: Target::Existing(x), new: 0, parent: Target::Root, index: None, size: 1, of };
    vec![copy, Op::SetRow { id: Target::New(0), row: beside(site, up) }]
}

fn exists(m: &Machine, x: ObjectId) -> bool {
    exists_in(&m.r, x)
}

fn exists_in(r: &ReplicaImpl<PeWorld>, x: ObjectId) -> bool {
    r.world().world().store().exists(x)
}

/// What the whole world has that wasn't there at first.
fn new_ones(net: &Net) -> Vec<ObjectId> {
    let known: BTreeSet<ObjectId> = with_a_lamp(&TestKeys::new(5, PLAYERS as u32)).store().objects().collect();
    net.whole.r.world().world().store().objects().filter(|x| !known.contains(x)).collect()
}

/// The others copy a box, a lamp without a body and a fixed post that only player 0 has, into their own places, which player 0 has no
/// cell of. Only player 0 has what the edits take, so they tell it as it was before, and the others make the copies themselves. What
/// is done to one of them there goes in as usual, late. Red with only those telling who are where it is; with a leap taken only from those; and with
/// a copy taken for something that whoever needs it can judge.
#[test]
fn what_is_copied_from_far_away_is_told_by_whoever_has_it() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for (delay, beside, silent) in [(2, false, false), (9, false, true), (3, true, false)] {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::new(with_a_lamp(&keys), [false, beside], delay, &keys, &mut b);
        net.silent = silent;
        net.add(&edit(&mut b[2], 30, copied(brick(0, HIGH - 2), 8, 3.0)));
        net.add(&edit(&mut b[1], 35, copied(oid(LAMP), 4, 2.0)));
        net.add(&edit(&mut b[2], 40, copied(oid(POST), 7, 0.5)));
        let (mut checks, mut made) = (0, Vec::new());
        for f in 1..=300 {
            if f == 80 {
                made = new_ones(&net);
                let at = |x: &ObjectId| net.whole.r.world().world().places().cell(*x).map(|c| c.c[0]);
                let mut sites: Vec<_> = made.iter().filter_map(at).collect();
                sites.sort();
                assert_eq!(sites, [4, 7, 8]);
                let lamp = *made.iter().find(|x| at(x) == Some(4)).expect("one at site 4");
                net.add(&edit(&mut b[1], 60, vec![Op::Delete { id: Target::Existing(lamp) }]));
            }
            if net.to(f) {
                net.check("copied from far away", false);
                checks += u64::from(f > 60);
            }
        }
        assert!(checks > 150, "{checks}");
        let has = |p: usize| made.iter().filter(|x| exists(&net.parts[p], **x)).count();
        assert_eq!([1, 2].map(has), [0, 2], "the lamp was deleted there");
        let by: BTreeSet<(usize, usize)> = net.before.iter().map(|(p, q, _)| (*p, *q)).collect();
        assert_eq!((by, net.before.len(), net.leaps.len()), ([(0, 1), (0, 2)].into(), 3, 0), "delay {delay}");
        // The tower that the box stood in came along, and is gone again.
        assert!((0..HIGH).all(|n| !exists(&net.parts[2], brick(0, n))), "delay {delay}");
        assert!(net.parts.iter().all(|m| m.r.tell_counts().strange == 0 && m.r.uncaused().is_empty()));
    }
}

/// A copy is put down on the tower at its new place, so that the two touch in the first frame. Whoever has the box doesn't have that
/// tower. In the same frame two others paint the box, so that one of them comes before the copy and one after it, or both on one side;
/// one of them paints a post there with the same edit, and somebody the box's door. The edit that copies the box copies a lamp too. Everybody ends up with it as the whole world has it, to the bit. Red with the result told in place
/// of what was there before; with only the box told; with only the edit that made the copy named, or only those that name the
/// box; and without the post that one of these takes.
#[test]
fn what_lands_on_something_is_worked_out_where_that_is() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut orders = BTreeSet::new();
    for restart in 0..6 {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::restarted(&keys, m, restart));
        let mut net = Net::at(with_a_lamp(&keys), [false; 2], 2, &keys, &mut b, [1, 1, 7]);
        let top = brick(0, HIGH - 1);
        // Nobody named it: it comes along as a part.
        let door = Row::of(&Collider { size: [0.07; 3], ..cuboid([0.1; 3]) });
        let on = net.whole.r.world().world().store().get::<Transform>(brick(8, HIGH - 1)).copied().expect("a box");
        let on = Transform { pos: [on.pos[0], on.pos[1] + 0.499, on.pos[2]], ..on };
        let copy = |x, new| {
            let of = pe_world::edit::copied_mark(&[x]);
            Op::Copy { source: Target::Existing(x), new, parent: Target::Root, index: None, size: 1, of }
        };
        let of = pe_world::edit::copied_mark(&[top, oid(DOOR)]);
        let ops = vec![
            Op::Copy { source: Target::Existing(top), new: 0, parent: Target::Root, index: None, size: 2, of },
            Op::SetRow { id: Target::New(0), row: Row::of(&on) },
            copy(oid(LAMP), 2),
            Op::SetRow { id: Target::New(2), row: beside(7, 2.0) },
        ];
        let mut all = vec![edit(&mut b[2], 30, ops)];
        for (m, friction) in [(0, 0.2), (1, 0.9)] {
            let row = Row::of(&RigidBody { friction, ..free(body_kind::DYNAMIC, DENSITY) });
            let paint = |x, row| Op::SetRow { id: Target::Existing(x), row };
            let post = Row::of(&RigidBody { friction, ..free(body_kind::STATIC, DENSITY) });
            let also = if m == 1 { paint(oid(POST), post) } else { paint(oid(DOOR), door.clone()) };
            all.push(edit(&mut b[m], 30, vec![paint(top, row), also]));
        }
        orders.insert(all[1..].iter().filter(|e| e.entry.chain < all[0].entry.chain).count());
        all.iter().for_each(|e| net.add(e));
        let mut checks = 0;
        for f in 1..=200 {
            if net.to(f) {
                net.check("on a tower", false);
                checks += u64::from(f > 50);
            }
        }
        let made = new_ones(&net);
        assert!(made.len() == 3 && checks > 80, "{made:?}, {checks}");
        let [two, whole] = [&net.parts[2], &net.whole].map(|m| m.r.world().world());
        for x in made {
            assert!(two.same_object(whole, x), "{restart}: {x:?}");
        }
        assert!(net.leaps.is_empty() && net.before.len() == 1, "{:?}", net.before);
        assert!(net.parts.iter().all(|m| m.r.tell_counts().strange == 0));
    }
    assert!(orders.len() > 1, "{orders:?}");
}

/// The door of a box is let go of by somebody in the same frame in which the box is copied. Nobody holds it, but whoever makes the copy
/// can't tell that: they are told the copy itself. Red with only what the edit names asked for hands.
#[test]
fn what_a_hand_did_to_a_part_has_the_result_told() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(with_a_lamp(&keys), [false; 2], 2, &keys, &mut b);
    let top = brick(0, HIGH - 1);
    let of = pe_world::edit::copied_mark(&[top, oid(DOOR)]);
    let copy = Op::Copy { source: Target::Existing(top), new: 0, parent: Target::Root, index: None, size: 2, of };
    let ops = vec![copy, Op::SetRow { id: Target::New(0), row: beside(8, 3.0) }];
    net.add(&edit(&mut b[2], 30, ops));
    let lets = Input::Release { object: oid(DOOR) };
    net.add(&b[0].next(Class::Input, Frame(30), Bytes::from(lets.encode())));
    let mut checks = 0;
    for f in 1..=200 {
        if net.to(f) {
            net.check("a door in hand", false);
            checks += u64::from(f > 50);
        }
    }
    assert_eq!((net.leaps.len(), net.before.len(), new_ones(&net).len()), (1, 0, 2));
    assert!(checks > 80 && new_ones(&net).iter().all(|x| exists(&net.parts[2], *x)), "{checks}");
}

/// The wall of a house gets a body that can move, so it is a thing of its own and lies in a cell of its own, though nothing moved. Player 2
/// is only linked to that cell. Player 1 has both, but only since a moment ago; so player 0 tells it, who has the house alone. No entry
/// moves anything, so it is told as it is. Or the wall is deleted, by which the house comes into a cell that player 2 has, who never
/// had the wall. Red with it always told as it was before: nobody is told anything.
#[test]
fn a_wall_that_becomes_a_thing_of_its_own_is_told() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for how in ["body", "delete"] {
        let mut w = genesis(&keys, false);
        w.create(oid(HOUSE), None, keys.key(2), GENESIS).expect("made");
        w.insert(oid(HOUSE), Transform::at(pos(middle(2), 0.5, 4.0))).expect("placed");
        w.insert(oid(HOUSE), free(body_kind::STATIC, DENSITY)).expect("a body");
        w.insert(oid(HOUSE), cuboid([0.5; 3])).expect("a shape");
        w.create(oid(WALL), Some(oid(HOUSE)), keys.key(0), GENESIS).expect("made");
        w.insert(oid(WALL), Transform::local([1.2, 0.0, 0.0])).expect("placed");
        w.insert(oid(WALL), cuboid([0.1, 0.5, 0.4])).expect("a shape");
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::at(w, [false; 2], 2, &keys, &mut b, [4, 8, 7]);
        net.parts.iter_mut().for_each(|m| m.r.places_load_within(60));
        let places = net.whole.r.world().world().places();
        let level = |x| places.cell(oid(x)).expect("a place").level;
        assert_eq!([HOUSE, WALL].map(level), [SITE + 1; 2], "a part lies where its thing does");
        let cells = vec![pos(middle(2), 0.5, 4.0).cell(SITE).expect("a cell")];
        net.add(&b[2].next(Class::Input, Frame(100), Bytes::from(Input::Linked { cells }.encode())));
        let goes = Input::Present { centres: stand(3), jumps: true };
        net.add(&b[1].next(Class::Input, Frame(200), Bytes::from(goes.encode())));
        let row = Row::of(&free(body_kind::DYNAMIC, DENSITY));
        let id = Target::Existing(oid(WALL));
        let op = if how == "body" { Op::SetRow { id, row } } else { Op::Delete { id } };
        // One word with both, by the name of the edit.
        let e = edit(&mut b[1], 220, vec![op]);
        let what = named(&e);
        net.add(&e);
        for f in 1..=300 {
            net.to(f);
        }
        let whole = net.whole.r.world().world();
        assert_eq!(whole.places().cell(oid(WALL)).map(|c| c.level), (how != "delete").then_some(SITE));
        // The house without it is smaller, and lies in another cell than before too.
        assert_eq!(whole.places().cell(oid(HOUSE)).map(|c| c.level), Some(SITE));
        let told: BTreeSet<_> = (1..=2).map(|q| (0, q, what)).collect();
        assert_eq!((net.leaps, net.before.len()), (told, 0), "{how}");
        for m in &net.parts[1..] {
            for x in [HOUSE, WALL].map(oid) {
                let is = whole.store().exists(x);
                assert_eq!(exists(m, x), is, "{how}");
                // The one who tells it has let it go by now. The rows of what a body does are written now and then, on each machine at
                // another frame. (In the whole world the wall stands still: nobody was there before player 1, and nothing wakes a place
                // in this test.)
                let at = |m: &Machine| {
                    let (pose, moves, awake, _) = seen(m, x);
                    (pose, moves, awake, m.r.world().world().places().cell(x))
                };
                assert_eq!(at(m), at(&net.parts[1]), "{how}, {x:?}");
            }
            assert_eq!(m.r.tell_counts().strange, 0, "{how}");
        }
    }
}

/// Player 1 copies a box from the tower next to their place, which player 0 has. The tower came along for that step and is a guess
/// after it. A few frames later the box itself flies over to player 1, and is told as anything that comes near: what was left
/// here of it doesn't keep it out. Also when all of it is stepped again. Red with the leftovers taken to be right.
#[test]
fn what_is_left_of_a_step_keeps_nothing_out() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for again in [false, true] {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::new(with_a_lamp(&keys), [false; 2], 2, &keys, &mut b);
        // Something in its way that player 1 never hears of: a box on the post.
        let mut on_post = copied(brick(1, HIGH - 1), 2, 0.0);
        on_post[1] = Op::SetRow { id: Target::New(0), row: Row::of(&Transform::at(pos(81.2, 1.55, 15.9))) };
        let row = Row::of(&Transform::at(pos(81.2, 0.8, 15.9)));
        on_post.push(Op::SetRow { id: Target::Existing(oid(POST)), row });
        net.add(&edit(&mut b[0], 5, on_post));
        let top = brick(2, HIGH - 1);
        net.add(&edit(&mut b[1], 30, copied(top, 4, 3.0)));
        net.add(&push(&mut b[0], 33, top, [190.0, 0.0, 0.0]));
        let late = push(&mut b[2], 28, brick(7, 0), [20.0, 5.0, 0.0]);
        let mut checks = 0;
        for f in 1..=300 {
            if f == 50 && again {
                net.add(&late);
            }
            if net.to(f) {
                net.check("left over", false);
                checks += u64::from(f > 100);
            }
        }
        let whole = net.whole.r.world().world().places();
        assert!(whole.cell(top).is_some_and(|c| c.c[0] >= 3), "it came over: {:?}", whole.cell(top));
        assert!(exists(&net.parts[1], top) && !net.before.is_empty() && checks > 100, "{checks}");
    }
}

/// Two boxes slide on a plate when player 1 walks up to it. They lie apart, so each is told by itself, and the plate, which player 1
/// lacks too, only once: what player 0 told is what player 1 got. Red with it told with each of the two.
#[test]
fn what_two_things_slide_on_is_told_once() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut w = with_a_lamp(&keys);
    w.insert(oid(POST), Transform::at(pos(80.0, 0.05, 12.0))).expect("placed");
    w.insert(oid(POST), cuboid([2.0, 0.05, 2.0])).expect("a plate");
    let mut net = Net::new(w, [false; 2], 2, &keys, &mut b);
    net.parts.iter_mut().for_each(|m| m.r.places_load_within(60));
    let boxes = [brick(2, HIGH - 1), brick(2, HIGH - 2)];
    let at = |z: f64| Row::of(&Transform::at(pos(79.5, 0.35, z)));
    let ops = boxes.iter().zip([11.0, 13.0]).map(|(x, z)| Op::SetRow { id: Target::Existing(*x), row: at(z) });
    net.add(&edit(&mut b[0], 20, ops.collect()));
    for x in boxes {
        net.add(&push(&mut b[0], 200, x, [19.0, 0.0, 0.0]));
    }
    let walks = Input::Present { centres: stand(3), jumps: false };
    net.add(&b[1].next(Class::Input, Frame(205), Bytes::from(walks.encode())));
    let mut quiet = 0;
    for f in 1..=320 {
        if f == 204 {
            assert!([boxes[0], boxes[1], oid(POST)].iter().all(|x| !exists(&net.parts[1], *x)), "nobody told them yet");
            assert_eq!(boxes.map(|x| seen(&net.whole, x).2), [Some(true); 2], "they slide");
        }
        quiet += u64::from(net.to(f) && f > 280);
    }
    assert!([boxes[0], boxes[1], oid(POST)].iter().all(|x| exists(&net.parts[1], *x)));
    let at = net.parts[1].r.frame();
    let sums = [net.parts[0].r.told_sum(&net.keys[1], at), net.parts[1].r.got_sum(&net.keys[0], at)];
    assert!(sums[0] == sums[1] && sums[0] != Default::default(), "{sums:?}");
    assert!(quiet > 20 && net.parts[1].r.tell_counts().strange == 0, "{quiet}");
}

/// What a copy takes is told as it was before, by player 2 to player 0 who made it. It is taken from whoever had it there, by the name of
/// the edit that takes it, once all the entries it names were stepped here; a guest's word alone isn't enough yet.
#[test]
fn what_was_before_is_taken_only_from_whoever_had_it() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for guest in [false, true] {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let w = if guest { with_a_guest(&keys) } else { genesis(&keys, false) };
        let mut net = Net::new(w, [false; 2], 2, &keys, &mut b);
        let copies = edit(&mut b[0], 30, copied(brick(8, HIGH - 1), 0, 3.0));
        let row = Row::of(&RigidBody { friction: 0.9, ..free(body_kind::DYNAMIC, DENSITY) });
        let paints = edit(&mut b[1], 30, vec![Op::SetRow { id: Target::Existing(brick(4, 0)), row }]);
        [&copies, &paints].into_iter().for_each(|e| net.add(e));
        net.parts.iter_mut().for_each(|m| (1..=40).for_each(|f| m.to(f)));
        let told = net.parts[2].r.to_tell();
        let [(who, told)] = &told[..] else { panic!("{told:?}") };
        let [one] = &told[..] else { panic!("{told:?}") };
        assert_eq!((*who, one.at, one.leap), (keys.key(0), Frame(31), None));
        let truth = net.parts[2].r.told_sum(&keys.key(0), Frame(40));
        let (copies, paints) = (act_at(&copies), act_at(&paints));
        let none = ActAt { seq: 99, ..copies };
        // The things without the entries.
        let state = one.state.clone().expect("it says it itself");
        let things = &state[1 + 1 + 72..];
        let with = |acts: &[ActAt]| {
            let what = name_of(&acts[0]);
            let mut all = vec![BEFORE];
            all.push(acts.len() as u8);
            for a in acts {
                all.extend([&a.author.0[..], &a.chain.0.0, &a.seq.to_le_bytes()].concat());
            }
            all.extend(things);
            let said = Some(Said { hash: state_hash(&all), open: false, large: false });
            Told { at: one.at, what, said, state: Some(all.into()), leap: None }
        };
        assert_eq!(with(&[copies]), *one);
        net.whole.to(40);
        let made = new_ones(&net);
        let Machine { r: zero, source, .. } = &mut net.parts[0];
        let has = |r: &ReplicaImpl<PeWorld>| exists_in(r, made[0]);
        let false_ones = [(1, with(&[copies])), (2, with(&[paints])), (2, with(&[copies, none])), (2, with(&[none]))];
        for (n, (teller, told)) in false_ones.into_iter().enumerate() {
            let teller = keys.key(teller);
            assert_eq!(zero.hear_all(teller, None, vec![told.clone()]), Ok(()));
            zero.advance(Frame(41 + n as u64), source);
            assert!(!has(zero), "{n}");
            let lacks = if n >= 2 { vec![(none, vec![teller], Frame(31))] } else { Vec::new() };
            assert_eq!(zero.uncaused(), lacks, "{n}");
            assert_eq!(zero.got_sum(&teller, Frame(41)), Default::default(), "{n}: it isn't got");
            assert_eq!(zero.hear_all(teller, None, vec![Told { said: None, state: None, ..told }]), Ok(()));
        }
        assert_eq!(zero.hear_all(keys.key(2), None, vec![one.clone()]), Ok(()));
        zero.advance(Frame(60), source);
        assert_eq!((has(zero), zero.tell_counts().unproven), (!guest, u64::from(guest)));
        assert_eq!(zero.got_sum(&keys.key(2), Frame(40)) == truth, !guest);
    }
}

/// A word counts as got once its state is here, so that nobody settles a frame in which something is missing; what was stated of
/// it before is void then. A state too large to be sent isn't asked for, and the word alone counts. Red with every word counted at once, and with
/// one that is too large asked for.
#[test]
fn a_word_counts_as_got_once_its_state_is_here() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, false), [false; 2], 2, &keys, &mut b);
    net.add(&edit(&mut b[0], 30, copied(brick(8, HIGH - 1), 0, 3.0)));
    net.parts.iter_mut().for_each(|m| (1..=40).for_each(|f| m.to(f)));
    let two = keys.key(2);
    let told = net.parts[2].r.to_tell().remove(0).1.remove(0);
    let truth = net.parts[2].r.told_sum(&keys.key(0), Frame(40));
    let Machine { r: zero, .. } = &mut net.parts[0];
    let said = told.said.expect("it says something");
    assert!(!said.large && told.state.is_some());
    assert_eq!(zero.hear_all(two, None, vec![Told { state: None, ..told.clone() }]), Ok(()));
    zero.take_passed_anew();
    assert_eq!((zero.got_sum(&two, Frame(40)), zero.wanted()), (Default::default(), vec![(said.hash, vec![two])]));
    let (at, what, bytes) = (told.at, told.what, told.state.clone().expect("a state"));
    assert_eq!(zero.hear_state(State { at, what, bytes }), Ok(()));
    assert_eq!((zero.got_sum(&two, Frame(40)), zero.wanted()), (truth, vec![]));
    assert_eq!(zero.take_passed_anew(), Some(at));
    // The same as somebody would tell it who can't send it.
    let large = Told { said: Some(Said { large: true, ..said }), state: None, ..told };
    let Machine { r: one, .. } = &mut net.parts[1];
    assert_eq!(one.hear_all(two, None, vec![large]), Ok(()));
    assert_eq!((one.got_sum(&two, Frame(40)), one.wanted()), (truth, vec![]));
}

/// Until a frame has settled, what is told of it may still come or be taken back, however long all actions of it have been here: the
/// states for that are kept. Where they aren't, this world counts as lacking something, and the word never as got, so nobody takes the two
/// for alike; so too with a word about an edit so long ago that nobody here knows it any more. Of a frame that has settled nothing is
/// lacking. Red with the states kept only for as long as actions may come, with the word counted all the same, with that edit waited
/// for, and with a loss at a settled frame.
#[test]
fn what_is_told_too_late_never_counts_as_got() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    // Something told before that is taken back; what an edit did, and what somebody has, heard of for the first time. The last one also of a
    // frame of which nothing heard is kept any more: it is, as long as the state of an earlier word is still to come.
    const BACK: u8 = 0;
    const EDIT: u8 = 1;
    const KEPT: u8 = 2;
    const OLDER: u8 = 3;
    let cases = [BACK, EDIT, KEPT, OLDER].into_iter().flat_map(|kind| [None, Some(500), Some(700)].map(|f| (kind, f)));
    for (kind, settled) in cases {
        let (how, back) = (format!("{kind}, {settled:?}"), kind == BACK);
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::new(genesis(&keys, false), [false, true], 2, &keys, &mut b);
        // A state is kept every ten seconds, one of them at 600. What is taken back is a copy that player 0 made in the step after it. What
        // is new is such a copy in the last step before it, and a box in player 1's place, a little earlier.
        let at = [600, 599, 590, 590][usize::from(kind)];
        if kind <= EDIT {
            net.add(&edit(&mut b[0], at, copied(brick(8, HIGH - 1), 0, 3.0)));
        }
        net.parts.iter_mut().for_each(|m| (1..=at + 10).for_each(|f| m.to(f)));
        net.whole.to(at + 10);
        let (it, teller, told) = if kind <= EDIT {
            (new_ones(&net)[0], keys.key(2), net.parts[2].r.to_tell().remove(0).1.remove(0))
        } else {
            let (x, one) = (brick(4, 0), &net.parts[1].r);
            let state = |f: &u64| one.things_at(Frame(*f), [x])?.to_bytes().map(|b| (Frame(*f), b));
            let (f, bytes) = (1..=at).rev().find_map(|f| state(&f)).expect("a kept state");
            let state: Arc<[u8]> = [&[THINGS], &bytes[..]].concat().into();
            let said = Some(Said { hash: state_hash(&state), open: false, large: false });
            (x, keys.key(1), Told { at: f, what: x, said, state: Some(state), leap: None })
        };
        let first = if kind <= EDIT { at + 1 } else { 501 };
        assert!((first..=at + 1).contains(&told.at.0), "{how}: {:?}", told.at);
        let zero = &mut net.parts[0];
        let settles = |m: &mut Machine, f| pe_seams::Replica::states_as(&mut m.r, keys.key(0), EVERY, Some(Frame(f)));
        if settled == Some(500) {
            settles(zero, 500);
        }
        let taken_back = Told { said: None, state: None, ..told.clone() };
        if back {
            assert_eq!(zero.r.hear_all(teller, None, vec![told.clone()]), Ok(()), "{how}");
        }
        if kind == KEPT {
            let said = Some(Said { hash: state_hash(b"on its way"), open: false, large: false });
            let earlier = Told { at: Frame(told.at.0 - 10), what: brick(4, 1), said, state: None, leap: None };
            assert_eq!(zero.r.hear_all(teller, None, vec![earlier]), Ok(()), "{how}");
        }
        (at + 11..=at + 200).for_each(|f| zero.to(f));
        if settled == Some(700) {
            settles(zero, 700);
        }
        assert_eq!(exists(zero, it), back, "{how}");
        let r = zero.r.hear_all(teller, None, vec![if back { taken_back } else { told }]);
        let lost = |m: &Machine| pe_seams::Replica::rerun_status(&m.r).lost;
        if settled != Some(500) {
            // What comes of a frame that has settled is no loss, and of those that nothing is kept of any more not even looked at.
            let late = matches!(r, Err((1, HearError::Late(_))));
            assert!(late || settled.is_some() && kind == OLDER && r.is_ok(), "{how}: {r:?}");
            let lacks = lost(zero).is_some_and(|f| f <= Frame(at));
            assert_eq!(
                (lacks, lost(zero).is_some()),
                (settled.is_none(), settled.is_none()),
                "{how}: {:?}",
                lost(zero)
            );
            if settled.is_none() {
                assert_eq!(zero.r.got_sum(&teller, Frame(at + 10)), Default::default(), "{how}: it isn't got");
            }
            (at + 201..=at + 210).for_each(|f| zero.to(f));
            assert_eq!(exists(zero, it), back, "{how}: nothing came of it");
            continue;
        }
        assert_eq!(r, Ok(()), "{how}");
        let done = (at + 201..at + 1_200).find(|f| {
            zero.to(*f);
            exists(zero, it) != back
        });
        assert!(done.is_some() && lost(zero).is_none(), "{how}: {done:?}, {:?}", zero.r.reruns());
        assert_eq!(zero.r.got_sum(&teller, Frame(at + 10)) == Default::default(), back, "{how}");
    }
}

/// Somebody who still lacks a word of another's is told everything again since the last frame that has settled for whoever tells it. For
/// them more may have settled, and what they heard of it is no longer kept: it doesn't count a second time, or the two would never
/// agree again. Nor is anything lacking. So with what an edit did, with a thing that went in, and with one they had like that themselves.
/// Red with what is told once more counting again, and with it looked at again: then what was stated since would be stated anew.
#[test]
fn what_is_told_again_after_it_settled_counts_once() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for kind in ["an edit", "a thing", "their own"] {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::new(genesis(&keys, false), [false, true], 2, &keys, &mut b);
        if kind == "an edit" {
            net.add(&edit(&mut b[0], 520, copied(brick(8, HIGH - 1), 0, 3.0)));
        }
        let settles =
            |m: &mut Machine, p, f| pe_seams::Replica::states_as(&mut m.r, keys.key(p), EVERY, Some(Frame(f)));
        for (p, m) in net.parts.iter_mut().enumerate() {
            settles(m, p, 500);
            (1..=530).for_each(|f| m.to(f));
        }
        net.whole.to(530);
        let (teller, told) = if kind == "an edit" {
            (2, net.parts[2].r.to_tell().remove(0).1.remove(0))
        } else {
            let (x, by) = if kind == "a thing" { (brick(4, 0), 1) } else { (brick(0, 0), 0) };
            let state = |f: &u64| net.parts[by].r.things_at(Frame(*f), [x])?.to_bytes().map(|b| (Frame(*f), b));
            let (f, bytes) = (1..=525).rev().find_map(|f| state(&f)).expect("a kept state");
            let state: Arc<[u8]> = [&[THINGS], &bytes[..]].concat().into();
            let said = Some(Said { hash: state_hash(&state), open: false, large: false });
            (1, Told { at: f, what: x, said, state: Some(state), leap: None })
        };
        assert!((501..530).contains(&told.at.0), "{kind}: {:?}", told.at);
        let who = keys.key(teller);
        let got = |m: &Machine| m.r.got_sum(&who, Frame(700));
        let zero = &mut net.parts[0];
        assert_eq!(zero.r.hear_all(who, None, vec![told.clone()]), Ok(()), "{kind}");
        (531..=790).for_each(|f| zero.to(f));
        let once = got(zero);
        assert_ne!(once, Default::default(), "{kind}: it counts");
        // For player 0 it settles, and what is older goes. Whoever tells it has settled no further than before.
        settles(zero, 0, 700);
        (791..=800).for_each(|f| zero.to(f));
        assert_eq!(got(&net.parts[0]), once, "{kind}");
        let from = Frame(501);
        let again = if kind == "an edit" {
            let two = &mut net.parts[2];
            (531..=800).for_each(|f| two.to(f));
            assert_eq!(two.r.told_sum(&keys.key(0), Frame(700)), once, "both have the same");
            two.r.tell_again(&keys.key(0), from)
        } else {
            vec![told.clone()]
        };
        assert!(again.iter().any(|t| (t.at, t.what, t.said) == (told.at, told.what, told.said)), "{kind}: {again:?}");
        let it = if kind == "an edit" { new_ones(&net)[0] } else { told.what };
        let zero = &mut net.parts[0];
        for f in [801, 811] {
            let _ = zero.r.take_passed_anew();
            assert_eq!(zero.r.hear_all(who, Some(from), again.clone()), Ok(()), "{kind}, {f}");
            assert_eq!(zero.r.take_passed_anew(), None, "{kind}, {f}: nothing has to be stated anew");
            assert_eq!(got(zero), once, "{kind}, {f}: it counts once");
            (f..f + 10).for_each(|f| zero.to(f));
            assert_eq!(got(zero), once, "{kind}, {f}: also once it isn't kept");
        }
        assert_eq!(pe_seams::Replica::rerun_status(&zero.r).lost, None, "{kind}");
        assert!(exists(zero, it), "{kind}: it is there");
    }
}

/// What it costs to keep one more state before an edit that may take something far away: with a thousand and four thousand boxes at
/// rest, a frame with such an edit against one with an edit that can't. Printed.
#[test]
#[ignore = "measures time"]
fn what_a_state_before_an_edit_costs() {
    for n in [1_000u128, 4_000] {
        let keys = TestKeys::new(5, PLAYERS as u32);
        let mut w = genesis(&keys, false);
        for i in 0..n {
            let x = oid(1_000_000 + i);
            w.create(x, None, keys.key(0), GENESIS).expect("made");
            let at = pos(20.0 + (i % 100) as f64, 0.25, 1.0 + (i / 100) as f64 * 0.7);
            w.insert(x, Transform::at(at)).expect("placed");
            w.insert(x, free(body_kind::DYNAMIC, DENSITY)).expect("a body");
            w.insert(x, cuboid([0.25; 3])).expect("a shape");
        }
        let mut b = EntryBuilder::new(&keys, 0);
        let mut m = Machine::of(w, keys.key(0), false);
        let here = Input::Present { centres: stand(1), jumps: false };
        m.source.add(b.next(Class::Input, Frame(SIGNED), Bytes::from(here.encode())));
        m.to(400);
        let x = oid(1_000_000);
        let mut time = |f: u64, moves: bool| {
            let row = match moves {
                true => Row::of(&Transform::at(pos(20.0, 0.25 + 1e-4 * (f % 2) as f64, 1.0))),
                false => {
                    Row::of(&RigidBody { friction: 0.5 + 0.1 * (f % 2) as f32, ..free(body_kind::DYNAMIC, DENSITY) })
                }
            };
            m.source.add(edit(&mut b, f, vec![Op::SetRow { id: Target::Existing(x), row }]));
            let t = std::time::Instant::now();
            m.to(f + 1);
            t.elapsed().as_secs_f64() * 1e6
        };
        // A hundred in a row, as when somebody drags something.
        let mut all = [Vec::new(), Vec::new()];
        (0..600u64).for_each(|k| all[(k / 100 % 2) as usize].push(time(401 + k, k / 100 % 2 == 1)));
        let [other, moves] = all.map(|mut v| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        });
        println!("{n} at rest: a frame with another edit {other:.0} us, with one that moves something {moves:.0} us");
    }
}

/// The box was deleted before it was copied, and that comes in late: whoever told of the copy takes it back, and it goes again.
#[test]
fn what_was_copied_from_far_away_goes_again_if_it_was_not_so() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(with_a_lamp(&keys), [false; 2], 3, &keys, &mut b);
    let top = brick(0, HIGH - 2);
    net.add(&edit(&mut b[2], 30, copied(top, 8, 3.0)));
    let late = edit(&mut b[0], 28, vec![Op::Delete { id: Target::Existing(top) }]);
    let (mut checks, mut made) = (0, Vec::new());
    for f in 1..=200 {
        if f == 60 {
            made = new_ones(&net);
            assert!(made.len() == 1 && exists(&net.parts[2], made[0]));
            net.add(&late);
        }
        if net.to(f) {
            net.check("not so", false);
            checks += u64::from(f > 70);
        }
    }
    assert!(!exists(&net.parts[2], made[0]));
    assert!(checks > 80 && net.back > 0, "{checks}, {}", net.back);
}

/// Player 1 has both the place a box is put from and the one it lands in, player 0 only the first and player 2 only the second. Player 1
/// tells the box as anything that comes near, and nobody tells it as a leap. What the edit takes both tell, so that player 2 can
/// judge it, and one of them sends its state. Red with only those told who need what an edit made; and with what an edit puts
/// elsewhere looked for only among what the physics moved: nobody is told anything.
#[test]
fn whoever_has_both_places_tells_it_alone() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::at(genesis(&keys, false), [false; 2], 2, &keys, &mut b, [1, 3, 5]);
    let top = brick(2, HIGH - 1);
    let puts = edit(&mut b[1], 30, vec![put(top, 4, 3.0)]);
    net.add(&puts);
    let mut checks = 0;
    for f in 1..=200 {
        if net.to(f) {
            net.check("both", false);
            checks += u64::from(f > 50);
        }
    }
    assert!(exists(&net.parts[2], top));
    assert!(checks > 80 && net.leaps.is_empty(), "{checks}, {:?}", net.leaps);
    assert_eq!(net.before, [(1, 2, named(&puts))].into());
}

/// Player 1 drags a box towards player 2's place by edits, five centimetres a frame. Player 2 is told of it while it is still metres before
/// the border, as of anything that comes near. Red with only the last frame looked at, in which it hardly moved.
#[test]
fn what_is_dragged_a_little_at_a_time_is_told_in_time() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, false), [false; 2], 2, &keys, &mut b);
    let x = brick(5, HIGH - 1);
    for k in 0..90 {
        // Player 2's first cell begins at 192 m. They need what is up to 13.5 m from there.
        let row = Row::of(&Transform::at(pos(177.0 + 0.05 * k as f64, 0.25, 12.0)));
        net.add(&edit(&mut b[1], 30 + k, vec![Op::SetRow { id: Target::Existing(x), row }]));
    }
    let mut checks = 0;
    for f in 1..=200 {
        if net.to(f) {
            net.check("dragged", false);
            checks += 1;
        }
        if f == 40 {
            assert!(!exists(&net.parts[2], x), "it is too far yet");
        }
    }
    assert_eq!(net.whole.r.world().world().places().cell(x).map(|c| c.c[0]), Some(5), "it stays before the border");
    assert!(exists(&net.parts[2], x) && checks > 100, "{checks}");
}

/// Player 1 walks up to a place at frame 200, and moves a box from there to where player 2 is, whose place they had all along. Player 0
/// had the box for long, so they tell it, to both. Once player 1 hasn't loaded it yet and takes it; once they have, and count it
/// as got, though they worked it out themselves. Red with whoever has a place for a moment taken to have what is in
/// it: nobody tells it; with that asked of whoever hears it: player 1 doesn't take it; and with only what goes in counted as got.
#[test]
fn whoever_came_to_a_place_a_moment_ago_does_not_count_as_having_it() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for loaded in [false, true] {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::at(genesis(&keys, false), [false; 2], 2, &keys, &mut b, [2, 5, 6]);
        net.parts.iter_mut().for_each(|m| m.r.places_load_within(60));
        let top = brick(3, HIGH - 1);
        let walks = Input::Present { centres: stand(4), jumps: false };
        net.add(&b[1].next(Class::Input, Frame(200), Bytes::from(walks.encode())));
        net.add(&edit(&mut b[1], 220, vec![put(top, 5, 3.0)]));
        let mut quiet = 0;
        for f in 1..=300 {
            if f == 212 && loaded {
                // All that is at that site, as of a frame at which they were there. Nothing of it moves.
                let cell = (stand(3).at(SITE).expect("a cell"), known(true));
                let a = (201..=f).rev().find_map(|k| net.parts[0].r.cells_at(Frame(k), &[cell]));
                net.parts[1].r.arrive(a.expect("a kept state")).expect("it goes in");
            }
            if f == 219 {
                assert_eq!(exists(&net.parts[1], top), loaded);
            }
            quiet += u64::from(net.to(f) && f > 230);
        }
        assert_eq!(net.before.iter().map(|(p, q, _)| (*p, *q)).collect::<Vec<_>>(), [(0, 1), (0, 2)]);
        for p in [1, 2] {
            assert_eq!(seen(&net.parts[p], top), seen(&net.whole, top), "{p}'s, {loaded}");
            let at = net.parts[p].r.frame();
            let sums = [net.parts[0].r.told_sum(&net.keys[p], at), net.parts[p].r.got_sum(&net.keys[0], at)];
            assert!(sums[0] == sums[1] && sums[0] != Default::default(), "{p}'s, {loaded}: {sums:?}");
            assert_eq!(net.parts[p].r.tell_counts().strange, 0);
        }
        assert!(quiet > 40, "{quiet}");
    }
}

/// Player 2 tells player 0 of a copy that player 0 made of a box in player 2's place, as it is after the step, since a hand did something
/// to that box in it as well. It is taken only as it really is: with the edit, which has to be here and name the box, from somebody who has that place, and not if whoever hears it has it themselves. The word
/// of a guest alone isn't enough yet. What isn't taken doesn't count as got. Red with each of these left out.
#[test]
fn a_leap_is_taken_only_with_the_edit_that_did_it() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    for guest in [false, true] {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let w = if guest { with_a_guest(&keys) } else { genesis(&keys, false) };
        let mut net = Net::new(w, [false; 2], 2, &keys, &mut b);
        let (from_it, other) = (brick(8, HIGH - 1), brick(4, 0));
        net.add(&edit(&mut b[0], 30, copied(from_it, 0, 3.0)));
        // In vain: nobody holds it. But where a hand is doesn't follow from this.
        let lets = Input::Release { object: from_it };
        net.add(&b[2].next(Class::Input, Frame(30), Bytes::from(lets.encode())));
        // Somebody else's edit of the same frame, about another thing that player 0 doesn't have.
        let row = Row::of(&RigidBody { friction: 0.9, ..free(body_kind::DYNAMIC, DENSITY) });
        let theirs = edit(&mut b[1], 30, vec![Op::SetRow { id: Target::Existing(other), row }]);
        net.add(&theirs);
        let known: BTreeSet<ObjectId> = net.whole.r.world().world().store().objects().collect();
        net.whole.to(40);
        net.parts.iter_mut().for_each(|m| (1..=40).for_each(|f| m.to(f)));
        let told = net.parts[2].r.to_tell();
        let [(who, told)] = &told[..] else { panic!("{told:?}") };
        let [one] = &told[..] else { panic!("{told:?}") };
        assert_eq!((*who, one.at), (keys.key(0), Frame(31)));
        let Some(leap @ Leap { from, cause: Cause::Act { at, by } }) = one.leap else { panic!("{one:?}") };
        assert_eq!((from.c[0], at.author, by, one.what), (8, keys.key(0), from_it, name_of(&at)));
        let truth = net.parts[2].r.told_sum(&keys.key(0), Frame(40));
        let Machine { r: zero, source, .. } = &mut net.parts[0];
        let made = net.whole.r.world().world().store().objects().filter(|x| !known.contains(x)).collect::<Vec<_>>();
        let has = |r: &ReplicaImpl<PeWorld>| exists_in(r, made[0]);
        let act = |at, by| Some(Leap { from, cause: Cause::Act { at, by } });
        let none = ActAt { seq: at.seq + 9, ..at };
        let theirs = ActAt { author: keys.key(1), chain: theirs.entry.chain, seq: theirs.entry.seq };
        let own = CellKey { c: [1, from.c[1], from.c[2]], ..from };
        let false_ones = [
            (2, None),
            (2, Some(Leap { cause: Cause::Script, ..leap })),
            (2, act(at, other)),
            (2, act(none, by)),
            (2, act(theirs, other)),
            (2, Some(Leap { from: own, ..leap })),
            (1, one.leap),
        ];
        for (n, (teller, leap)) in false_ones.into_iter().enumerate() {
            let teller = keys.key(teller);
            // Each by the name of the edit it says did it; without one the name says nothing.
            let what =
                leap.map_or(one.what, |l| if let Cause::Act { at, .. } = l.cause { name_of(&at) } else { one.what });
            let says = Told { what, leap, ..one.clone() };
            let taken_in = if n < 2 { Err((1, HearError::Another)) } else { Ok(()) };
            assert_eq!(zero.hear_all(teller, None, vec![says.clone()]), taken_in, "{n}");
            zero.advance(Frame(41 + n as u64), source);
            assert!(!has(zero), "{n}");
            let lacks = if n == 3 { vec![(none, vec![teller], Frame(31))] } else { Vec::new() };
            assert_eq!(zero.uncaused(), lacks, "{n}");
            assert_eq!(zero.got_sum(&teller, Frame(41)), Default::default(), "{n}: it isn't got");
            let back = Told { said: None, state: None, leap: None, ..says };
            assert_eq!(zero.hear_all(teller, None, vec![back]), Ok(()));
        }
        let before = zero.tell_counts().unproven;
        assert_eq!(zero.hear_all(keys.key(2), None, vec![one.clone()]), Ok(()));
        zero.advance(Frame(60), source);
        assert_eq!((has(zero), zero.tell_counts().unproven - before), (!guest, u64::from(guest)));
        assert_eq!(zero.got_sum(&keys.key(2), Frame(40)) == truth, !guest);
    }
}

/// Players 0, 1 and 2 stand at sites 1, 4 and 6. An edit of player 1 is about a box at site 3, which only they have, and what is at site
/// 5, which player 2 has as well. Whatever comes of it, player 2 can't judge it without the box. So they are told: the box as it was
/// before, if the edit places something; else all that the edit did. Also if it is refused, if its author names only the first place, and
/// if nothing it changes is at site 5, but its author names that. Then either player 2 has a verdict, or that edit is answered. If its author doesn't name it either, they are told nothing. Red
/// with only what the edit did told; by the named places alone, or never by them; and with a result without its edit's name.
#[test]
fn whoever_is_where_an_edit_acts_can_judge_it_or_is_told_what_it_did() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let (far, near) = (brick(3, HIGH - 1), brick(5, 0));
    let row = Row::of(&RigidBody { friction: 0.9, ..free(body_kind::DYNAMIC, DENSITY) });
    let paint = |x| Op::SetRow { id: Target::Existing(x), row: row.clone() };
    let (puts, paints) = (vec![put(far, 5, 3.0)], vec![paint(far), paint(near)]);
    // The operations, whether it is refused, which sites its author names; whether player 2 is told, as it was before or what it did.
    #[allow(clippy::type_complexity)]
    let cases: [(&[Op], bool, &[u128], Option<bool>); 7] = [
        (&puts, false, &[3, 5], Some(true)),
        (&puts, false, &[3], Some(true)),
        (&puts, true, &[3, 5], Some(true)),
        (&puts, true, &[3], None),
        (&paints, false, &[3, 5], Some(false)),
        (&paints, true, &[3, 5], Some(false)),
        (&paints, true, &[], Some(false)),
    ];
    for (n, (ops, refused, names, told)) in cases.into_iter().enumerate() {
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::at(genesis(&keys, false), [false; 2], 2, &keys, &mut b, [1, 4, 6]);
        // Until they are told, what they can't judge is a guess.
        net.guesses = true;
        let e = edit_if(&mut b[1], 30, ops.to_vec(), refused.then_some(Precondition::Absent(far)), |x| {
            names
                .iter()
                .map(|s| stand(4).number(&pos(middle(*s), 1.0, 16.0).cell(x).expect("a cell")).expect("near"))
                .collect()
        });
        net.add(&e);
        // Until its word is here, whoever is where it acts knows what they lack for it.
        let lacks = told.map(|_| EditLacks {
            at: Frame(30),
            edit: e.id(),
            lacks: vec![far],
            cells: vec![pos(middle(5), 1.0, 16.0).cell(SITE).expect("a cell")],
        });
        // Not where its author doesn't say that it acts there.
        let lacks: Vec<EditLacks> = lacks.filter(|_| names.is_empty() || names.contains(&5)).into_iter().collect();
        let mut checks = 0;
        for f in 1..=200 {
            let quiet = net.to(f);
            if f == 31 {
                assert_eq!(net.parts[2].r.edits_lacking(), lacks, "case {n}");
            }
            // Where an edit was answered the place stays a guess until the step goes by what is answered ([`ReplicaImpl::answered`]).
            if quiet && told != Some(false) {
                net.check(&format!("case {n}"), false);
                checks += u64::from(f > 60);
            }
        }
        if told == Some(false) {
            assert_eq!(seen(&net.parts[2], near), seen(&net.whole, near), "case {n}");
        } else {
            assert!(checks > 80, "case {n}: {checks}");
        }
        let word = BTreeSet::from([(1, 2, named(&e))]);
        let none = BTreeSet::new();
        let want = match told {
            Some(true) => (&word, &none),
            Some(false) => (&none, &word),
            None => (&none, &none),
        };
        assert_eq!((&net.before, &net.leaps), want, "case {n}");
        let two = &net.parts[2].r;
        let undone: Vec<ActAt> = two.left_undone(&keys.key(1), Frame(0)).into_iter().map(|(_, act)| act).collect();
        let answered: Vec<ActAt> = two.answered().into_iter().map(|(_, act)| act).collect();
        let without = if told == Some(true) { vec![] } else { vec![act_at(&e)] };
        assert_eq!(undone, without, "case {n}");
        assert!(two.edits_lacking().is_empty(), "case {n}");
        assert_eq!(answered, if told == Some(false) { without } else { vec![] }, "case {n}");
        // The box that only came along for the step is gone again.
        assert_eq!(exists(&net.parts[2], far), !refused && ops.len() == 1, "case {n}");
        assert!(net.parts.iter().all(|m| m.r.tell_counts().strange == 0 && m.r.uncaused().is_empty()), "case {n}");
    }
}

/// An edit of these operations.
fn edit(b: &mut EntryBuilder, f: u64, ops: Vec<Op>) -> SignedEntry {
    edit_if(b, f, ops, None, |_| Vec::new())
}

/// The same, if that holds; `names`: the numbers of the cells of a level that it names.
fn edit_if(
    b: &mut EntryBuilder,
    f: u64,
    ops: Vec<Op>,
    only_if: Option<Precondition>,
    names: impl Fn(i32) -> Vec<u32>,
) -> SignedEntry {
    let preconditions = only_if.into_iter().collect();
    let tx = Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions, ops, blobs: vec![] };
    let places = names(SITE).into_iter().map(|place| Before { place, last: 0 }).collect();
    let e = b.next_at(Class::Edit, Frame(f), Bytes::from(tx.encode()), places);
    b.sign(e)
}

fn act_at(e: &SignedEntry) -> ActAt {
    ActAt { author: e.entry.author, chain: e.entry.chain, seq: e.entry.seq }
}

/// The name under which what an edit takes is told, or what it did.
fn name_of(act: &ActAt) -> ObjectId {
    let mut h = pe_seams::Hasher::new("pe.told.before.v1");
    h.write(&act.author.0).write_hash(&act.chain.0).write(&act.seq.to_le_bytes());
    ObjectId::from_u128(u128::from_le_bytes(*h.finish().0.first_chunk().expect("16 bytes")))
}

fn named(e: &SignedEntry) -> ObjectId {
    name_of(&act_at(e))
}

/// `n` things without a body, above a site.
fn made_at(site: u128, n: u32) -> Vec<Op> {
    let row = |k: u32| Row::of(&Transform::at(pos(middle(site), 10.0 + 0.1 * f64::from(k), 16.0)));
    (0..n).map(|new| Op::Create { new, parent: Target::Root, index: None, rows: vec![row(new)] }).collect()
}

/// A world in which player 2 is a guest; one in which they all are; and what guests made in it, everywhere.
fn with_a_guest(keys: &TestKeys) -> World {
    let mut w = genesis(keys, false);
    w.set_member(keys.key(2), perm::EDIT);
    w
}

fn with_guests(keys: &TestKeys) -> World {
    let mut w = genesis(keys, false);
    (0..PLAYERS).for_each(|m| w.set_member(keys.key(m), perm::EDIT));
    w
}

fn made_by_guests(m: &Machine) -> Vec<ObjectId> {
    m.r.world().world().store().iter::<pe_world::components::Made>().map(|(id, _)| id).collect()
}

/// Three guests make things in their places and delete some of them again, up to 10 frames late. Everybody counts what
/// guests have made alike, though each sees only a third of it, and all that is common to them fits. In half the worlds
/// nobody has had their place long enough to have loaded it for certain, so each is told of it what they work out
/// themselves. Red with nothing told, with what one still has of another's place counted, and with what is told added
/// to what one worked out.
#[test]
fn everybody_counts_alike_what_guests_make() {
    let (mut checks, mut told, mut went) = (0, 0, 0);
    for seed in 0..6u64 {
        let mut next = random(seed + 31);
        let keys = TestKeys::new(5, PLAYERS as u32);
        let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
        let mut net = Net::new(with_guests(&keys), [false, seed % 3 == 2], 1 + seed % 4, &keys, &mut b);
        net.silent = seed == 4;
        net.lossy = seed == 5;
        if seed % 2 == 1 {
            net.parts.iter_mut().for_each(|m| m.r.places_load_within(10_000));
        }
        let (mut last, mut gone) = ([SIGNED; PLAYERS], BTreeSet::new());
        for f in 1..=500u64 {
            if f < 350 && next(6) == 0 {
                let there = made_by_guests(&net.whole);
                let deletes = !there.is_empty() && next(3) == 0;
                // A guest deletes only what they made, and it stays where it was made: in their own places.
                let (site, ops) = if deletes {
                    let x = there[next(there.len() as u64) as usize];
                    gone.insert(x);
                    let cell = net.whole.r.world().world().places().cell(x).expect("a place");
                    (cell.c[0] as u128, vec![Op::Delete { id: Target::Existing(x) }])
                } else {
                    let site = u128::from(next(SITES as u64));
                    (site, made_at(site, 1 + next(3) as u32))
                };
                let who = site as usize / 3;
                let at = f.saturating_sub(next(10)).max(last[who] + 1);
                last[who] = at;
                net.add(&edit(&mut b[who], at, ops));
            }
            if net.to(f) {
                let whole = net.whole.r.world().world();
                assert_eq!(*whole.guests(), whole.guests_anew());
                for (p, m) in net.parts.iter().enumerate() {
                    let w = m.r.world().world();
                    assert_eq!(w.guests(), whole.guests(), "seed {seed}, frame {f}: {p}'s");
                    assert_eq!(w.common_hash(), whole.common_hash(), "seed {seed}, frame {f}: {p}'s");
                }
                checks += u64::from(!whole.guests().is_empty());
            }
        }
        told += net.told;
        went += gone.iter().filter(|x| !exists(&net.whole, **x)).count();
    }
    assert!(checks > 300 && told > 100 && went > 20, "{checks}, {told}, {went}");
}

/// A guest between two others who has made as much as they may at the one can't make more at the other, who has seen
/// none of it. Once something of theirs went, they can. Within one step only what they make in the same place counts,
/// on every machine alike.
#[test]
fn what_a_guest_made_elsewhere_counts_against_the_limit() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::at(with_a_guest(&keys), [false; 2], 2, &keys, &mut b, [1, 4, 2]);
    // At player 0's, and then at player 1's.
    net.add(&edit(&mut b[2], 10, made_at(1, 100)));
    net.add(&edit(&mut b[2], 40, made_at(3, 1)));
    let count = |net: &Net, f: u64| {
        let of = |m: &Machine| m.r.world().world().guests().members.get(&keys.key(2)).map_or(0, |c| c.things);
        let all: BTreeSet<u32> = net.parts.iter().chain([&net.whole]).map(of).collect();
        assert_eq!(all.len(), 1, "frame {f}: {all:?}");
        all.into_iter().next().expect("one")
    };
    let mut counts = Vec::new();
    for f in 1..=240 {
        if f == 60 || f == 100 {
            let places = net.whole.r.world().world().places();
            let at = |x: &ObjectId| places.cell(*x).map(|c| c.c[0]);
            let one = made_by_guests(&net.whole).into_iter().find(|x| at(x) == Some(1)).expect("one of the first");
            net.add(&edit(&mut b[0], f, vec![Op::Delete { id: Target::Existing(one) }]));
        }
        match f {
            80 => net.add(&edit(&mut b[2], f, made_at(3, 1))),
            // Room for one: twice in one place, and once in another.
            120 => {
                for site in [1, 1, 3] {
                    net.add(&edit(&mut b[2], f, made_at(site, 1)));
                }
            }
            _ => {}
        }
        let quiet = net.to(f);
        if matches!(f, 39 | 59 | 79 | 99 | 119 | 140) {
            assert!(quiet, "frame {f}: something is on its way");
            counts.push(count(&net, f));
        }
    }
    assert_eq!(counts, [100, 100, 99, 100, 99, 101]);
    let theirs: BTreeSet<CellKey> = cells(net.stands[1], SITE).collect();
    let there = [&net.parts[1], &net.whole].map(|m| {
        let places = m.r.world().world().places();
        made_by_guests(m).into_iter().filter(|x| places.cell(*x).is_some_and(|c| theirs.contains(&c))).count()
    });
    assert_eq!((there, made_by_guests(&net.whole).len()), ([2, 2], 101));
}

/// Player 0 moves a box in a place of theirs which they take to be player 1's as well, and is gone before they learn
/// that it's player 2's. Player 1 has the action and not the box, and knows that. Once player 2 has it too, however
/// late, the box is where the whole world has it.
#[test]
fn what_somebody_left_who_was_wrong_about_a_place_is_known() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::at(genesis(&keys, false), [false; 2], 2, &keys, &mut b, [5, 3, 7]);
    for f in 1..=40 {
        let _ = net.to(f);
    }
    let (x, zero) = (brick(6, HIGH - 1), keys.key(0));
    let there = Transform::at(pos(middle(6) + 3.0, 1.0, 16.0));
    let e = edit(&mut b[0], 38, vec![Op::SetRow { id: Target::Existing(x), row: Row::of(&there) }]);
    let at = ActAt { author: zero, chain: e.entry.chain, seq: e.entry.seq };
    [&mut net.whole, &mut net.parts[0]].into_iter().for_each(|m| m.source.add(e.clone()));
    net.parts[1].source.add(e.clone());
    for f in 41..=60 {
        let _ = net.to(f);
    }
    let left = |p: usize, from| net.parts[p].r.left_undone(&zero, Frame(from));
    assert_eq!((left(1, 0), left(1, 39), left(2, 0)), (vec![(Frame(38), at)], vec![], vec![]));
    assert_ne!(seen(&net.parts[2], x), seen(&net.whole, x), "nobody moved it there");
    assert_eq!(seen(&net.parts[0], x), seen(&net.whole, x), "its author did");
    net.parts[2].source.add(e);
    let mut checks = 0;
    for f in 61..=400 {
        if net.to(f) {
            net.check("left behind", false);
            checks += 1;
        }
    }
    assert!(checks > 100 && net.parts[2].r.left_undone(&zero, Frame(0)).is_empty(), "{checks}");
}

/// Player 0 comes to where player 1 is in the very frame in which player 1 changes a box there that lies still. Nobody tells them of
/// a thing that doesn't move, so the change has to go to them; what was done the frame before is asked for. It goes too once player 1
/// learns of their coming only afterwards. Red with only those asked who had the box when the change came.
#[test]
fn what_is_done_in_the_frame_in_which_somebody_comes_goes_to_them() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, false), [false; 2], 2, &keys, &mut b);
    let (zero, two) = (keys.key(0), keys.key(2));
    let comes = Input::Present { centres: stand(4), jumps: true };
    let comes = b[0].next(Class::Input, Frame(60), Bytes::from(comes.encode()));
    let body = RigidBody { friction: 0.9, ..free(body_kind::DYNAMIC, DENSITY) };
    let one = &mut net.parts[1];
    let mut change = |f| {
        let e = edit(&mut b[1], f, vec![Op::SetRow { id: Target::Existing(brick(4, 0)), row: Row::of(&body) }]);
        (e.entry.seq, e)
    };
    let [before, then, after] = [59, 60, 61].map(&mut change);
    [&before, &then, &after].into_iter().for_each(|(_, e)| one.source.add(e.clone()));
    let goes = |one: &mut Machine, f| -> Vec<(u64, Vec<MemberKey>)> {
        one.to(f);
        one.r.acts_to_send().into_iter().map(|(at, who)| (at.seq, who)).collect()
    };
    // Everybody gets an author's first one.
    assert_eq!(goes(one, 50).len(), 1);
    assert_eq!(goes(one, 64), [], "nobody else is there");
    one.source.add(comes);
    assert_eq!(goes(one, 65), [(then.0, vec![zero]), (after.0, vec![zero])]);
    // Two whose results differ then ask each other about that frame too.
    let cell = stand(4).at(SITE).expect("a cell");
    let both = [59, 60, 61].map(|f| one.r.both_had(Frame(f), &zero, &cell));
    assert_eq!((both, one.r.both_had(Frame(60), &two, &cell)), ([false, true, true], false));
}

/// Player 0 walks to where player 1 is. Player 1 gives them the cells there, and with them a box that lies past the last one's
/// border, near enough to matter. One of the cells comes much later, as it was when a box had rolled out of it already into one
/// that was there first, as it was before: they are told of it. From then on each of the two has the place as the whole
/// world has it, though boxes went in and out of it on the way.
#[test]
fn whoever_walks_to_another_place_has_it_as_everybody_there_has_it() {
    let keys = TestKeys::new(5, PLAYERS as u32);
    let mut b = [0, 1, 2].map(|m| EntryBuilder::new(&keys, m));
    let mut net = Net::new(genesis(&keys, true), [true, false], 2, &keys, &mut b);
    net.parts.iter_mut().for_each(|m| m.r.places_load_within(290));
    // Player 0, while the cell is missing.
    net.guesses = true;
    // Player 2's, thrown towards the others: it comes to rest a few metres before the border.
    let near = brick(6, HIGH - 1);
    let rolls = brick(3, HIGH - 1);
    let mut all = vec![push(&mut b[2], 5, near, [-40.0, 0.0, 0.0])];
    // When they go, when most of it is there, and when the rest is.
    let (walks, most, rest) = (301, 306, 500);
    let goes = Input::Present { centres: stand(4), jumps: true };
    // Out over the border while the cells are on their way.
    all.push(push(&mut b[1], 290, brick(5, HIGH - 1), [90.0, 25.0, -20.0]));
    all.push(b[0].next(Class::Input, Frame(walks), Bytes::from(goes.encode())));
    // From the cell that is still missing.
    all.push(push(&mut b[1], 320, rolls, [90.0, 25.0, 0.0]));
    all.push(push(&mut b[2], 600, near, [-90.0, 10.0, 0.0]));
    all.iter().for_each(|e| net.add(e));
    let late = |c: &CellKey| c.level == SITE && c.c[0] == 3;
    let mut given = None;
    let (mut checks, mut crossed) = (0, false);
    for f in 1..=900 {
        let quiet = net.to(f);
        if f == most - 2 || f == rest - 2 {
            let one = &net.parts[1].r;
            let range = one.world().world().presences().range(&net.keys[0]).cloned().expect("signed");
            assert!(!range.is_everywhere() && cells(4, SITE).all(|c| range.holds(&c)));
            // With the rest they ask for what is a guess there again.
            let open = &net.parts[0].r.world().world().open().cells;
            let wanted: Vec<(CellKey, Known)> = (SITE..ALL_FROM)
                .flat_map(|l| cells(4, l).map(move |c| (c, known(l == SITE))))
                .filter(|(c, _)| late(c) == (f == rest - 2) || f == rest - 2 && open.contains_key(c))
                .collect();
            let guesses: Vec<ObjectId> = net.parts[0].r.world().world().open().things.keys().copied().collect();
            // The newest kept state since they signed it.
            let found = (walks + 1..=f).rev().find_map(|k| one.cells_for(Frame(k), &wanted, &range, &guesses));
            let kept = || (walks..=f).filter(|k| one.ring_world(Frame(*k)).is_some()).collect::<Vec<_>>();
            let found = found.unwrap_or_else(|| panic!("a kept state, frame {f}: {:?}", kept()));
            let two = net.parts[2].r.cells_for(found.arrival.at, &[], &range, &[]);
            assert!(two.is_none_or(|two| two.actions == found.actions), "computed with the same");
            let found = found.arrival;
            assert!(found.ids.contains(&near), "what lies past the border comes along");
            let at = found.world.places().cell(rolls).map(|c| c.c[0]);
            match f == rest - 2 {
                true => assert_ne!(at, Some(3), "it has left the late cell"),
                false => assert_eq!(at, None, "it isn't in one of the others yet"),
            }
            given = Some(found.to_bytes().expect("bytes"));
        }
        if f == most || f == rest {
            let zero = &mut net.parts[0].r;
            assert_eq!(zero.world().world().store().exists(near), f == rest);
            zero.arrive(zero.read_arrival(given.as_deref().expect("given")).expect("sound")).expect("kept");
            net.stands[0] = 4;
        } else if (most..rest).contains(&f) {
            // It's told while its cell isn't there.
            let zero = net.parts[0].r.world().world();
            crossed |= zero.places().cell(rolls).is_some_and(|c| c.c[0] == 4);
        } else if quiet && !(walks..=rest).contains(&f) {
            net.check("the walk", true);
            checks += u64::from(f > rest);
        }
    }
    assert!(crossed, "seen before its cell came");
    let places = net.whole.r.world().world().places();
    let of = |x: ObjectId| places.cell(x).map(|c| c.c[0]);
    let ends = [near, brick(5, HIGH - 1), rolls].map(of);
    assert_eq!(ends, [Some(5), Some(6), Some(4)], "each went over a border");
    assert!(checks > 200 && net.both.get() > 0, "{checks}, {}", net.both.get());
}

/// What it costs that eight are there: four on each side of a border when a wall of a hundred boxes falls towards it, into the strip
/// where those beyond have to be told. Printed: what one of the four that have it sends, by the hash alone and with the
/// states. No box is told more often than its group changes, and nothing once it lies still.
#[test]
fn a_wall_that_falls_towards_a_border_between_eight_players() {
    let keys = TestKeys::new(5, 8);
    let mut w = World::new(1, BlobStore::default());
    (0..8).for_each(|m| {
        w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
    });
    w.create(oid(SETTINGS), None, keys.key(0), GENESIS).expect("made");
    w.set_access(oid(SETTINGS), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let mut make = |id: ObjectId, at: Pos, kind: u32, half: [f32; 3]| {
        w.create(id, None, keys.key(0), GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        w.insert(id, free(kind, 500.0)).expect("a body");
        w.insert(id, cuboid(half)).expect("a shape");
    };
    make(oid(1), pos(144.0, -0.5, 16.0), body_kind::STATIC, [160.0, 0.5, 20.0]);
    // Ten wide and ten high and leaning, 16 m before the border at 96 m: too far yet for anybody beyond it.
    let boxes: Vec<ObjectId> = (0..100).map(|n| oid(100 + n)).collect();
    for (n, x) in boxes.iter().enumerate() {
        let (row, col) = ((n / 10) as f64, (n % 10) as f64);
        make(*x, pos(80.0 + 0.1 * row, 0.25 + 0.5 * row, 13.0 + 0.55 * col), body_kind::DYNAMIC, [0.25; 3]);
    }
    let mut own = w.part(boxes.iter().copied().chain([oid(1)])).expect("the same registry");
    own.set_here(here_at(1, &[4]));
    let mut m = Machine::of(own, keys.key(0), false);
    for p in 0..8 {
        let at = Input::Present { centres: stand(if p < 4 { 1 } else { 4 }), jumps: false };
        m.source.add(EntryBuilder::new(&keys, p).next(Class::Input, Frame(SIGNED), Bytes::from(at.encode())));
    }
    let (mut tells, mut hashes, mut states, mut most, mut last) = (0u64, 0u64, 0u64, 0u64, 0);
    for f in 1..=1_200 {
        m.to(f);
        let mut now = 0;
        for (who, told) in m.r.to_tell() {
            assert!((4..8).any(|p| keys.key(p) == who), "frame {f}: only those beyond the border");
            for t in told {
                tells += 1;
                now += 60;
                states += t.state.map_or(0, |s| s.len() as u64);
            }
        }
        hashes += now;
        most = most.max(now);
        last = if now > 0 { f } else { last };
    }
    let c = m.r.tell_counts();
    println!(
        "one of four tellers, four listeners: {tells} tells, {hashes} bytes of hashes (at most {most} in a frame), {states} bytes of states if it sends them; last at frame {last}; {c:?}"
    );
    let places = m.r.world().world().places();
    let near =
        |x: &&ObjectId| places.home(**x).and_then(|h| places.thing(h.thing?)?.at).map(|t| (t.pos - Pos::ORIGIN).0[0]);
    let in_strip = boxes.iter().filter_map(|x| near(&x)).filter(|x| *x > 82.75).count();
    println!("{in_strip} of 100 boxes ended in the strip");
    assert!(in_strip > 10 && tells > 0 && last < 1_100, "{in_strip}, {tells}, {last}");
    assert!(tells <= 4 * 100 * 6, "{tells}: a box is told again and again");
}
