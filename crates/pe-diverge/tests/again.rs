//! (Regions, step 4) Two sides of a session are apart and meet again: the sorting says which cells have to be worked out again
//! ([`pe_diverge::returned`]), and a small world does that ([`pe_replica::replica::again`]). Beside them a machine that had
//! everybody's actions all the time. In the end everything has to be what it is there, to the bit, whether it was worked out or
//! taken over.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_diverge::returned::{Noted, Side, Span, Verdict, sort};
use pe_replica::mock::MockClock;
use pe_replica::replica::again::{About, Again, Failed, Lacks, Past, Worked};
use pe_replica::replica::all_again::AllAgain;
use pe_replica::replica::past::PastPart;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, MemberKey, ObjectId, Offset, Outcome, Pos, Replica,
    SignedEntry,
};
use pe_sim::{Component, Transform};
use pe_world::components::{Collider, Playback, RigidBody, shape_kind};
use pe_world::edit::{Actor, Op, Precondition, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Cells of 16 m, in a row.
const LEVEL: i32 = -6;
const WIDE: f64 = 16.0;
const CELLS: u64 = 6;
/// The first frame that the two don't share, and the one at which they meet.
const APART: u64 = 64;
const MEET: u64 = 304;
const CUT: u64 = 8;
/// What a touch and two frames of the fastest thing may span, m.
const STRIP: f64 = 3.0;
const FLOOR: u128 = 1;
/// Things that move, and walls.
const LOOSE: std::ops::Range<u128> = 100..124;
const WALLS: std::ops::Range<u128> = 200..208;
/// Walls from here on hang below one of the first, and move when it does.
const HANGING: u128 = 206;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn cell(x: u64, y: i128) -> CellKey {
    CellKey { level: LEVEL, c: [i128::from(x), y, 0] }
}

struct Random(u64);

impl Random {
    fn new(seed: u64) -> Random {
        Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }

    fn part(&mut self) -> f64 {
        self.below(10_000) as f64 / 10_000.0
    }

    /// Mostly within two metres of a border between two cells.
    fn along(&mut self) -> f64 {
        if self.below(3) == 0 {
            1.0 + self.part() * (WIDE * CELLS as f64 - 2.0)
        } else {
            WIDE * (1 + self.below(CELLS - 1)) as f64 + 4.0 * self.part() - 2.0
        }
    }
}

const WALL: [f32; 3] = [0.1, 0.25, 0.3];

/// How far away the second row lies, in a world that has two, m: many places.
const FAR: f64 = 1_024.0;

/// Where in its row something at `x` lies, with one row or two.
fn in_row(x: f64) -> f64 {
    if x > FAR / 2.0 { x - FAR } else { x }
}

/// `rows`: one, or two far from each other.
fn genesis(keys: &TestKeys, r: &mut Random, rows: u64) -> World {
    let mut w = World::new(1, BlobStore::default());
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    for m in 0..2 {
        w.set_member(keys.key(m), perm::EDITOR | perm::ADMIN);
    }
    // Some of it is a guest's, who isn't here any more.
    let guest = TestKeys::new(4, 1).key(0);
    let by = |r: &mut Random| if r.below(4) == 0 { guest } else { keys.key(0) };
    let mut make = |maker: MemberKey, id: u128, at: Pos, body: RigidBody, shape: Collider| {
        w.create(oid(id), None, maker, GENESIS).expect("made");
        w.insert(oid(id), Transform::at(at)).expect("placed");
        w.insert(oid(id), body).expect("a body");
        w.insert(oid(id), shape).expect("a shape");
    };
    let cuboid = |half| Collider { kind: shape_kind::BOX, size: half, ..Collider::default() };
    let long = WIDE * CELLS as f64 / 2.0;
    let row = |r: &mut Random| if rows > 1 { FAR * r.below(rows) as f64 } else { 0.0 };
    for (n, id) in (0..rows).zip([FLOOR, FLOOR + 1]) {
        let half = [long as f32 + 20.0, 0.5, 30.0];
        make(keys.key(0), id, pos(long + FAR * n as f64, -0.5, 8.0), RigidBody::STATIC_DEFAULT, cuboid(half));
    }
    for (n, id) in LOOSE.enumerate() {
        // Every third on another one, so that there are heaps.
        let (x, z, y) = (row(r) + r.along(), 7.0 + 2.0 * r.part(), if n % 3 == 0 { 0.9 } else { 0.3 });
        let shape = if r.below(2) == 0 {
            Collider { kind: shape_kind::SPHERE, size: [0.3; 3], ..Collider::default() }
        } else {
            cuboid([0.25; 3])
        };
        // They slide and roll far, across several places: nothing brakes them but a little friction.
        let far =
            RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
        make(by(r), id, pos(x, y, z), RigidBody { density: 200.0, friction: 0.15, ..far }, shape);
    }
    for id in WALLS.start..HANGING {
        let at = pos(row(r) + r.along(), 0.25, 7.0 + 2.0 * r.part());
        make(by(r), id, at, RigidBody::STATIC_DEFAULT, cuboid(WALL));
    }
    for id in HANGING..WALLS.end {
        let above = oid(id - HANGING + WALLS.start);
        w.create(oid(id), Some(above), by(r), GENESIS).expect("made");
        w.insert(oid(id), beside(r)).expect("placed");
        w.insert(oid(id), RigidBody::STATIC_DEFAULT).expect("a body");
        w.insert(oid(id), cuboid(WALL)).expect("a shape");
    }
    w
}

/// A place in reach of what it hangs below, often across a border.
fn beside(r: &mut Random) -> Transform {
    let far = 3.0 + 14.0 * r.part();
    Transform::local([if r.below(2) == 0 { far } else { -far }, 0.0, r.part() - 0.5])
}

#[derive(Clone, Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let at = self.entries.entry(e.entry.stamp).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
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
        None
    }
}

struct Machine {
    /// Boxed: a few of these on the stack are more than a test's thread has.
    r: Box<ReplicaImpl<PeWorld>>,
    source: Source,
}

impl Machine {
    fn new(w: &World, source: Source) -> Machine {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = CUT;
        config.skip_replay_roots = false;
        config.policy.spacing = 8;
        // Put together by hand: it lacks the marks that others may hang below something.
        let mut w = w.clone();
        w.settle_apart_anew();
        let mut r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica").with_places();
        r.take_notes(true);
        if r.world().world().shared_modules().next().is_some() {
            r = r.with_runner(Box::new(scripts::Counts::default()));
        }
        Machine { r: Box::new(r), source }
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    /// Each place that is to wake gets its minute, as beside a game, and goes in with the next step.
    fn wake(&mut self) {
        let places = self.r.places().expect("with places");
        for job in places.wake_here(64) {
            places.put_in(job().expect("stepped")).expect("it goes in");
        }
    }

    fn to(&mut self, f: u64) {
        while self.r.frame().0 < f {
            let next = Frame(self.r.frame().0 + 1);
            self.r.advance(next, &mut self.source);
            self.wake();
        }
        assert_eq!((self.r.frame(), self.r.faults()), (Frame(f), 0));
        assert_eq!(self.r.cell_counts().woke_late, 0);
    }
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// One link of a chain: in this frame this wall moves or goes, if that other one still stands where it stood.
type Link = (u64, u128, Option<u128>);

/// In every other world, a chain across both sides: each wall moves only if the one before it didn't. So what one side did decides whether
/// something of the other counted, which decides about something of the first again.
fn chain(r: &mut Random) -> [Vec<Link>; 2] {
    let mut out = [vec![], vec![]];
    if r.below(2) == 0 {
        return out;
    }
    let mut walls: Vec<u128> = WALLS.collect();
    let (mut f, mut before) = (APART + r.below(30), None);
    for _ in 0..3 + r.below(3) {
        let id = walls.swap_remove(r.below(walls.len() as u64) as usize);
        out[r.below(2) as usize].push((f, id, before));
        f += 1 + r.below(40);
        before = Some(id);
    }
    out
}

/// What the player of side `n` does, who is in the cells from `cells.0` up to `cells.1`, that one not with them.
fn doings(r: &mut Random, b: &mut EntryBuilder, w: &World, cells: (u64, u64), chain: Vec<Link>) -> Vec<SignedEntry> {
    let mut frames: Vec<(u64, Option<Link>)> =
        (0..2 + r.below(7)).map(|_| (APART + r.below(MEET - APART - 30), None)).collect();
    frames.extend(chain.into_iter().map(|l| (l.0, Some(l))));
    frames.sort_by_key(|(f, _)| *f);
    let lies = |id: u128| {
        let at = w.store().world_transform(oid(id)).expect("placed").pos;
        (in_row((at - Pos::ORIGIN).0[0]) / WIDE).max(0.0) as u64
    };
    let near: Vec<u128> = LOOSE.filter(|&id| (cells.0..cells.1).contains(&lies(id))).collect();
    let walls: Vec<u128> = WALLS.filter(|&id| (cells.0..cells.1).contains(&lies(id))).collect();
    let at = |r: &mut Random| {
        let x = loop {
            let x = r.along();
            if (cells.0..cells.1).contains(&((x / WIDE) as u64)) {
                break x;
            }
        };
        Transform::at(pos(x, 0.25, 7.0 + 2.0 * r.part()))
    };
    let to = |r: &mut Random, id: u128| {
        let row = row(if id < HANGING { at(r) } else { beside(r) });
        Op::SetRow { id: Target::Existing(oid(id)), row }
    };
    let stands = |id: u128| {
        let stood = w.store().get::<Transform>(oid(id)).expect("a wall");
        let hash = Hash::of("pe.content", bytemuck::bytes_of(stood));
        Precondition::Content { id: oid(id), component: Transform::ID, instance: 0, hash }
    };
    let send = |b: &mut EntryBuilder, f: u64, preconditions: Vec<Precondition>, ops: Vec<Op>| {
        let t = Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions, ops, blobs: vec![] };
        b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
    };
    let edit = |b: &mut EntryBuilder, r: &mut Random, f: u64, op: Op| {
        // Often it only counts if another wall, wherever it is, still stands where it stood, or it moves another one as well.
        let other = WALLS.start + u128::from(r.below((WALLS.end - WALLS.start) as u64));
        let (preconditions, ops) = match r.below(4) {
            0 | 1 => (vec![stands(other)], vec![op]),
            2 => (vec![], vec![op, to(r, other)]),
            _ => (vec![], vec![op]),
        };
        send(b, f, preconditions, ops)
    };
    let mut out = Vec::new();
    for (f, link) in frames {
        if let Some((_, id, before)) = link {
            let op = if r.below(4) == 0 { Op::Delete { id: Target::Existing(oid(id)) } } else { to(r, id) };
            out.push(send(b, f, before.map(stands).into_iter().collect(), vec![op]));
            continue;
        }
        let wall = (!walls.is_empty()).then(|| walls[r.below(walls.len() as u64) as usize]);
        out.push(match (r.below(9), wall) {
            (0, _) => {
                let shape = Collider { kind: shape_kind::BOX, size: WALL, ..Collider::default() };
                let rows = vec![row(at(r)), row(RigidBody::STATIC_DEFAULT), row(shape)];
                edit(b, r, f, Op::Create { new: 0, parent: Target::Root, index: None, rows })
            }
            (1, Some(id)) => edit(b, r, f, Op::Delete { id: Target::Existing(oid(id)) }),
            (2 | 3, Some(id)) => {
                let op = to(r, id);
                edit(b, r, f, op)
            }
            // What a guest made, or the second player.
            (8, _) => {
                let maker = if r.below(3) == 0 { TestKeys::new(3, 2).key(1) } else { TestKeys::new(4, 1).key(0) };
                b.next(Class::Input, Frame(f), Bytes::from(Input::Clear { maker }.encode()))
            }
            _ if near.is_empty() => continue,
            _ => {
                let object = oid(near[r.below(near.len() as u64) as usize]);
                let speed =
                    |r: &mut Random| (40.0 + 160.0 * r.part()) as f32 * if r.below(2) == 0 { 1.0 } else { -1.0 };
                let impulse = [speed(r), 0.0, 0.2 * speed(r)];
                b.next(Class::Input, Frame(f), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
            }
        });
    }
    out
}

/// All there is of `id` in a machine, to the bit; `None` without it.
fn state(r: &ReplicaImpl<PeWorld>, id: ObjectId) -> Option<impl std::fmt::Debug + PartialEq + use<>> {
    let (w, ph) = (r.world().world(), r.physics());
    let at = w.store().get::<Transform>(id).copied()?;
    let of = w.store();
    let rows = (of.get::<RigidBody>(id).copied(), of.get::<Collider>(id).copied(), of.get::<Playback>(id).copied());
    let counted = scripts::number(of, scripts::component("Counts").id(), id);
    // The count first, since only the beginning of this is printed.
    Some((counted, at, rows, ph.pose(id).ok(), ph.velocity(id).ok(), ph.is_awake(id).ok()))
}

/// What the sorting asks for, from what a machine wrote down. The world is no world of parts, so who is where comes from here.
fn noted(m: &Machine, cells: &BTreeSet<CellKey>) -> Noted {
    let here = Span::new(Frame(APART), None);
    let mut out = m.r.noted(Frame(APART), &BTreeSet::new()).expect("notes from before they parted");
    out.present = cells.iter().map(|c| (*c, here)).collect();
    m.r.hash_noted(&BTreeSet::new(), &mut out).expect("a world");
    out
}

#[derive(Debug, Default)]
struct Tally {
    worlds: u32,
    /// Worlds in which some cell had to be worked out, and cells taken over from one side.
    again: u32,
    taken: u32,
    joined: usize,
    /// Of those that joined, how many came out otherwise than on a side: the others joined for nothing, or to be there for these.
    changed: usize,
    back: u64,
    /// Small worlds, those with something in them, and frames they stepped.
    parts: usize,
    full: usize,
    stepped: u64,
    /// Boxes of which it was asked what lies around them, and those for which that was looked up.
    near: [u64; 2],
    /// Places of the other side's history that were asked for on the way.
    asked: usize,
    /// Things that were worked out and came out otherwise than on either side.
    new: u32,
    /// Actions that count together and didn't on their own side, or the other way round, and those that clear something away.
    turned: usize,
    clears: usize,
    /// The places that the sorting says have to be worked out.
    cells: BTreeSet<CellKey>,
    failed: BTreeMap<String, u32>,
    /// Places that aren't compared as to since when time stands there.
    passed_over: usize,
    wrong: Vec<String>,
}

/// The space around everything, in two halves that each take the larger cells with them.
fn halves() -> [(Pos, Pos); 2] {
    let half = WIDE * CELLS as f64 / 2.0;
    [(-40.0, half), (half, 2.0 * half + 40.0)].map(|(a, b)| (pos(a, -5.0, -40.0), pos(b, 20.0, 60.0)))
}

/// What of `past` lay, looked or happened in this box, over the line and back.
fn sent(past: &Past, own: &Past, (lo, hi): (Pos, Pos)) -> PastPart {
    let cubes = pe_world::here::cells_around(lo, hi);
    let part =
        past.part(&cubes, Frame(APART), Frame(MEET), Pos::ORIGIN, &|_, _, _| true).expect("from before they parted");
    PastPart::from_bytes(&part.to_bytes().expect("physics with bytes"), own).expect("as it was sent")
}

/// Which cells the player of each side is in, the last one not with them.
const PRESENT: [(u64, u64); 2] = [(0, 4), (2, CELLS)];

/// These cells of the row, and the larger ones around them: a wall with others hanging off it lies in one.
fn places((from, to): (u64, u64)) -> BTreeSet<CellKey> {
    let all = (0..6).flat_map(|up| (from..to).flat_map(move |x| [-1, 0].map(|y| (up, x, y))));
    all.map(|(up, x, y)| CellKey { level: LEVEL + up, c: [i128::from(x) >> up, y, 0] }).collect()
}

/// How the small world is made: with both histories at hand; with the other side's asked for as it goes; or as several.
#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Whole,
    Asking,
    Divided,
}

/// What worked it out.
enum Done {
    One(Box<Again<PeWorld>>),
    All(Box<AllAgain<PeWorld>>),
}

impl Done {
    fn parts(&self) -> Vec<&Again<PeWorld>> {
        match self {
            Done::One(a) => vec![a],
            Done::All(a) => a.parts().collect(),
        }
    }
}

/// One random world. `slack`: how coarse the notes are.
fn check(seed: u64, slack: Option<f64>, how: How, tally: &mut Tally) {
    let keys = TestKeys::new(3, 2);
    let mut r = Random::new(seed);
    let rows = if how == How::Divided { 2 } else { 1 };
    let w = genesis(&keys, &mut r, rows);
    let mut by = [EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1)];
    let mut chain = chain(&mut r);
    let doings = [0, 1].map(|s| doings(&mut r, &mut by[s], &w, PRESENT[s], std::mem::take(&mut chain[s])));
    let far = (FAR / WIDE) as u64;
    let present = PRESENT.map(|(a, b)| (0..rows).flat_map(|n| places((a + n * far, b + n * far))).collect());
    let _ = compare(seed, &w, &doings, Some(present), slack, how, tally);
}

/// The one who had everything, and the two sides.
type Machines = (Machine, [Machine; 2]);

/// What the two did from `w` on, sorted, worked out and compared. `present`: where each of them is all the time, in a world where nobody
/// says so; `None` where they do.
fn compare(
    seed: u64,
    w: &World,
    doings: &[Vec<SignedEntry>; 2],
    present: Option<[BTreeSet<CellKey>; 2]>,
    slack: Option<f64>,
    how: How,
    tally: &mut Tally,
) -> Machines {
    compare_at((MEET, &[]), seed, w, doings, present, slack, how, tally)
}

/// The same where they meet at this frame. Long after they parted a machine keeps few states: those up to [`MEET`] stay all the same, as in a game in which somebody is away, and of what comes after that the newest
/// one at each of the frames that come with it.
#[allow(clippy::too_many_arguments)]
fn compare_at(
    (meet, kept): (u64, &[u64]),
    seed: u64,
    w: &World,
    doings: &[Vec<SignedEntry>; 2],
    present: Option<[BTreeSet<CellKey>; 2]>,
    slack: Option<f64>,
    how: How,
    tally: &mut Tally,
) -> Machines {
    let (mut all, mut each) = (Source::default(), [Source::default(), Source::default()]);
    for (s, es) in doings.iter().enumerate() {
        es.iter().for_each(|e| {
            all.add(e.clone());
            each[s].add(e.clone());
            if e.entry.stamp < Frame(APART) {
                each[1 - s].add(e.clone());
            }
        });
    }
    let mut truth = Machine::new(w, all.clone());
    let mut sides = each.map(|e| Machine::new(w, e));
    truth.to(meet);
    let states = sides.each_mut().map(|m| {
        let of = |m: &Machine| m.r.past().expect("notes and states").states;
        m.to(MEET.min(meet));
        let mut states = of(m);
        for f in kept {
            m.to(*f);
            states.extend(of(m).pop_last());
        }
        m.to(meet);
        states
    });
    if let Some(slack) = slack {
        sides.iter_mut().for_each(|m| m.r.notes_mut().expect("taken").fold(Frame(meet - 20), slack));
    }

    let notes = [0, 1].map(|s| match &present {
        Some(present) => noted(&sides[s], &present[s]),
        None => sides[s].r.noted(Frame(APART), &[TestKeys::new(3, 2).key(s)].into()).expect("from before they parted"),
    });
    // Only a machine without a map has everything for sure; the others ask.
    let asks = how == How::Asking || present.is_none();
    let verdicts = sort(Frame(APART), STRIP, [&notes[0], &notes[1]]);
    let mut cells = BTreeMap::new();
    let mut right = BTreeMap::new();
    for (&c, v) in &verdicts {
        match v {
            Verdict::Same => {}
            Verdict::From(s) => drop(right.insert(c, usize::from(*s == Side::B))),
            Verdict::Again { from, .. } => drop(cells.insert(c, *from)),
        }
    }
    let counts = |m: &Machine, e: &SignedEntry| matches!(m.r.outcome(&e.id()), Some((_, Outcome::Applied { .. })));
    for (s, es) in doings.iter().enumerate() {
        tally.turned += es.iter().filter(|e| counts(&truth, e) != counts(&sides[s], e)).count();
        let clears = |e: &&SignedEntry| matches!(Input::decode(&e.entry.payload), Some(Input::Clear { .. }));
        tally.clears += es.iter().filter(|e| e.entry.class == Class::Input).filter(clears).count();
    }
    tally.cells.extend(cells.keys());
    tally.worlds += 1;
    tally.taken += right.len() as u32;
    let worked = if cells.is_empty() {
        None
    } else {
        tally.again += 1;
        let mut past = [0, 1].map(|s| {
            let mut past = sides[s].r.past().expect("notes and states");
            if meet > MEET {
                past.states = states[s].clone();
            }
            past
        });
        let (own, theirs) = (past[0].clone(), past[1].clone());
        // What a request for these places from this frame on brings.
        let give = |cubes: &[(CellKey, bool)], from: Frame| {
            let part = theirs.part(cubes, from, Frame(meet), Pos::ORIGIN, &|_, _, _| true).expect("from so far back");
            PastPart::from_bytes(&part.to_bytes().expect("physics with bytes"), &own).expect("as it was sent")
        };
        let over = how == How::Asking;
        if over {
            let cubes: Vec<(CellKey, bool)> = cells.keys().map(|c| (*c, false)).collect();
            past[1] = Past::default();
            past[1].add(give(&cubes, Frame(APART)), &own).expect("they go together");
        }
        let about = About::new(Frame(APART), cells.clone(), right.clone(), all.entries.clone());
        let mut ask = |lacks: &Lacks| {
            let Lacks { places: [own, places], things } = lacks.clone();
            assert!(own.is_empty(), "this machine has all of its own: {own:?}");
            let from = places.values().copied().min().unwrap_or(Frame(APART));
            let mut cubes: BTreeSet<(CellKey, bool)> = places.into_keys().collect();
            let lay = |x| theirs.states.values().filter_map(move |(w, _)| w.places().cell(x));
            cubes.extend(things.into_iter().flat_map(lay).map(|c| (c, false)));
            tally.asked += cubes.len();
            Some(give(&cubes.into_iter().collect::<Vec<_>>(), from))
        };
        let done = match how {
            How::Divided => {
                let mut a = sides[0].r.all_again(about, past, &BTreeSet::new());
                // A few frames at a time, as beside a game.
                let ran = loop {
                    match a.run(Frame(meet), 100) {
                        Ok(false) => {}
                        Err(Failed::Lacks) if asks => {
                            let part = ask(a.lacks().expect("one runs"));
                            a.give(1, part).expect("they go together");
                        }
                        done => break done,
                    }
                };
                ran.and_then(|_| Ok((a.worked()?, Done::All(Box::new(a)))))
            }
            How::Whole | How::Asking => {
                let of = (about.cells.clone(), right.clone(), all.entries.clone());
                sides[0].r.again(Frame(APART), &of.0, of.1, past, of.2).and_then(|mut a| {
                    a.compares_what_is_near();
                    loop {
                        match a.run(Frame(meet), u64::MAX) {
                            Err(Failed::Lacks) if asks => {}
                            done => break done,
                        }
                        let part = ask(a.lacks());
                        a.give(1, part).expect("they go together");
                    }?;
                    Ok((vec![a.worked()?], Done::One(Box::new(a))))
                })
            }
        };
        // For looking into one world: PE_SEED.
        if std::env::var("PE_SEED").is_ok_and(|s| s == seed.to_string()) {
            for e in all.entries.values().flatten() {
                let of =
                    |r: &ReplicaImpl<PeWorld>| format!("{:?}", r.outcome(&e.id())).chars().take(60).collect::<String>();
                let what = match Transaction::decode(&e.entry.payload) {
                    Some(t) => format!("{:?} if {:?}", t.ops, t.preconditions),
                    None => format!("{:?}", Input::decode(&e.entry.payload)),
                };
                println!("{} by {:?}: {:.400}", e.entry.stamp.0, e.entry.chain, what);
                println!("    truth {} | sides {} | {}", of(&truth.r), of(&sides[0].r), of(&sides[1].r));
            }
            for (a, w) in done.iter().flat_map(|(w, a)| a.parts().into_iter().zip(w)) {
                println!("joined {:?}; cells {cells:?}; inside {:?}", a.joined(), w.arrival.ids);
            }
        }
        match done {
            Ok(done) => Some(done),
            Err(why) => {
                *tally.failed.entry(format!("{why:?} in {seed}")).or_default() += 1;
                return (truth, sides);
            }
        }
    };
    let worked: Vec<(&Again<PeWorld>, &Worked)> =
        worked.iter().flat_map(|(w, a)| a.parts().into_iter().zip(w)).collect();
    tally.parts += worked.len();
    tally.full += worked.iter().filter(|(_, w)| !w.arrival.ids.is_empty()).count();
    tally.stepped += worked.iter().map(|(a, _)| a.counts.stepped).sum::<u64>();
    for (a, _) in &worked {
        tally.near = [tally.near[0] + a.counts.boxes, tally.near[1] + a.counts.looked_up];
        let joined = a.joined();
        let differs = |x: &&ObjectId| sides.iter().any(|m| state(&m.r, **x) != state(&truth.r, **x));
        tally.joined += joined.len();
        tally.changed += joined.iter().filter(differs).count();
        tally.back += a.counts.back;
    }

    // Since when time stands still in each place that was worked out.
    for c in worked.iter().flat_map(|(_, w)| w.arrival.cells.iter().map(|(c, _)| *c)) {
        let of = |w: &World| w.cell_stands(&c);
        let got: BTreeSet<Option<u64>> =
            worked.iter().map(|(_, w)| of(&w.arrival.world)).filter(Option::is_some).collect();
        let want: BTreeSet<Option<u64>> = [of(truth.world())].into_iter().filter(Option::is_some).collect();
        if got != want {
            tally.wrong.push(format!("seed {seed}, {c:?} stands since {got:?}, right is {want:?}"));
        }
    }
    // Each says that what it has of a place is all there is.
    let mut had = BTreeSet::new();
    for c in worked.iter().flat_map(|(_, w)| w.arrival.cells.iter().map(|(c, _)| *c)) {
        if !had.insert(c) {
            tally.wrong.push(format!("seed {seed}, {c:?} was worked out twice"));
        }
    }
    // Every other place in which time stands does so on the side that is right about it, since the same frame. Not where something lies
    // that was worked out, as it may have stopped there earlier; a world by hand (0) has no such place. That both sides say the same once
    // it is in is seen in `joined.rs`.
    let lie = truth.world().store().objects().filter_map(|x| truth.world().places().cell(x)).collect::<BTreeSet<_>>();
    let new = worked.iter().flat_map(|(_, w)| &w.arrival.ids).filter_map(|&x| truth.world().places().cell(x));
    let new: BTreeSet<CellKey> = new.collect();
    for c in lie.into_iter().filter(|c| present.is_none() && !had.contains(c)) {
        let of = match verdicts.get(&c) {
            Some(Verdict::From(s)) => vec![usize::from(*s == Side::B)],
            Some(Verdict::Same) => vec![0, 1],
            _ => continue,
        };
        let want = truth.world().cell_stands(&c);
        for s in of.into_iter().filter(|s| sides[*s].world().cell_stands(&c) != want) {
            let got = sides[s].world().cell_stands(&c);
            // One without a mark would never be woken: a bare place gets that of the first thing that comes in with its own. And one with an
            // earlier mark than there was anything would catch up too much.
            let comes = worked.iter().flat_map(|(_, w)| w.arrival.ids.iter().map(|&x| (&w.arrival.world, x)));
            let own = comes.filter(|(w, x)| w.places().cell(*x) == Some(c)).filter_map(|(w, x)| Some(w.stop_of(x)?.0));
            if seed != 0 && new.contains(&c) && (want.is_none() || got.or(own.min()) >= want) {
                tally.passed_over += 1;
                continue;
            }
            tally.wrong.push(format!("seed {seed}, {c:?} stands since {got:?} on side {s}, right is {want:?}"));
        }
    }

    let of = |m: &ReplicaImpl<PeWorld>, x: ObjectId| state(m, x);
    let mut ids: BTreeSet<ObjectId> = truth.world().store().objects().collect();
    sides.iter().for_each(|m| ids.extend(m.world().store().objects()));
    for x in ids.into_iter() {
        let want = of(&truth.r, x);
        let mut say = |what: &str, got: &dyn std::fmt::Debug| {
            let v = verdicts
                .iter()
                .map(|(c, v)| format!("{} {:?} {v:?}", c.level - LEVEL, c.c))
                .collect::<Vec<_>>()
                .join("; ");
            let short = |s: String| s.chars().filter(|c| !c.is_whitespace()).take(180).collect::<String>();
            let (got, want) = (short(format!("{got:?}")), short(format!("{want:?}")));
            tally.wrong.push(format!("seed {seed}, {x:?}, {what}:\n  got   {got}\n  right {want}\n  {v}"));
        };
        let mut found = false;
        for (a, w) in &worked {
            if w.arrival.ids.contains(&x) {
                let got = of(a.replica(), x);
                if got != want {
                    say("worked out", &got);
                } else if sides.iter().all(|m| of(&m.r, x) != want) {
                    tally.new += 1;
                }
                found = true;
            } else if w.absent.contains(&x) {
                if want.is_some() {
                    say("gone", &());
                }
                found = true;
            }
        }
        if found {
            continue;
        }
        // In a place that neither side has to take over, and that isn't worked out, each side has it, if it has the place at all.
        let place = truth.world().places().cell(x).filter(|c| !cells.contains_key(c) && !right.contains_key(c));
        if let Some(c) = place.filter(|_| want.is_some()) {
            for (s, m) in sides.iter().enumerate().filter(|(_, m)| m.world().here().has(&c)) {
                if m.world().places().cell(x) != Some(c) {
                    say(&format!("missing on side {s} in {c:?}, which nobody has to work out"), &of(&m.r, x));
                }
            }
        }
        let mut anywhere = false;
        for (s, m) in sides.iter().enumerate() {
            let Some(c) = m.world().places().cell(x) else { continue };
            if right.get(&c).is_some_and(|r| *r != s) {
                continue;
            }
            anywhere = true;
            if cells.contains_key(&c) {
                // Whatever lies in one of them and didn't come out of it is gone.
                if want.is_some() {
                    say("in a cell that was worked out, and not in it", &c);
                }
            } else if of(&m.r, x) != want {
                say(&format!("taken over from side {s}"), &of(&m.r, x));
            }
        }
        if !anywhere && want.is_some() {
            say("nowhere", &());
        }
    }
    (truth, sides)
}

fn run(worlds: std::ops::Range<u64>, slack: Option<f64>, how: How) -> Tally {
    let mut tally = Tally::default();
    let one = std::env::var("PE_SEED").ok().and_then(|s| s.parse().ok());
    let worlds = one.map_or(worlds, |s| s..s + 1);
    for seed in worlds {
        check(seed, slack, how, &mut tally);
        if tally.wrong.len() > 3 {
            break;
        }
    }
    let Tally {
        worlds,
        again,
        taken,
        joined,
        changed,
        back,
        parts,
        full,
        stepped,
        near,
        asked,
        new,
        turned,
        clears,
        failed,
        wrong,
        ..
    } = &tally;
    println!(
        "slack {slack:?}: {worlds} worlds, {again} with something to work out, {taken} cells taken over; {joined} things joined, {changed} of them changed, \
         {back} times back, {parts} small worlds, {full} with something in them, {stepped} frames stepped, {near:?} boxes asked about and looked up, {asked} places asked for, {new} came out as on neither side; {turned} actions judged otherwise, {clears} that clear away; failed {failed:?}; {} wrong",
        wrong.len()
    );
    tally
}

#[path = "again/by_hand.rs"]
mod by_hand;
#[path = "again/scripts.rs"]
mod scripts;
#[path = "again/wakes.rs"]
mod wakes;
#[path = "again/without.rs"]
mod without;

/// Red with any one line of the rules left out (`35-working-cells-out.md`, sections 2 and 3). What lies near something is the same as if nothing of it were kept, and what rests isn't looked up in each step
/// (case 4: that took 6 of 8 ms of a step; red with it looked up each time).
#[test]
fn what_two_sides_did_apart_comes_out_as_if_they_had_never_been() {
    let tally = run(1..61, None, How::Whole);
    assert!(tally.wrong.is_empty(), "{}", tally.wrong.join("\n"));
    assert!(tally.failed.is_empty(), "{:?}", tally.failed);
    // Fewer are taken over since a cell that was empty on both sides all the time isn't any more (14 of these worlds' cells are left).
    assert!(tally.again > 20 && tally.taken > 10 && tally.new > 20 && tally.joined > 20);
    assert!(tally.turned > 10 && tally.clears > 10, "{} and {}", tally.turned, tally.clears);
    assert!(tally.near[0] > 1000 && 4 * tally.near[1] < tally.near[0], "{:?}", tally.near);
}

/// However coarse the notes are, the same comes out: they only make more join.
#[test]
fn coarse_notes_come_to_the_same() {
    let tally = run(1..31, Some(1_000.0), How::Whole);
    assert!(tally.wrong.is_empty(), "{}", tally.wrong.join("\n"));
    assert!(tally.failed.is_empty(), "{:?}", tally.failed);
}

/// The same comes out of several small worlds that have nothing to do with each other. Red where two of them go on though something of
/// the one came near something of the other, and where one takes in what the other has.
#[test]
fn several_small_worlds_come_to_the_same() {
    let tally = run(1..61, None, How::Divided);
    assert!(
        tally.wrong.is_empty(),
        "{}",
        tally.wrong.join(
            "
"
        )
    );
    assert!(tally.failed.is_empty(), "{:?}", tally.failed);
    assert!(tally.full >= tally.again as usize + 5, "there are several now and then: {tally:?}");
}

/// Without states or notes from before they parted nothing is worked out, and it says so.
#[test]
fn without_a_state_from_before_nothing_is_worked_out() {
    let keys = TestKeys::new(3, 2);
    let w = genesis(&keys, &mut Random::new(1), 1);
    let mut m = Machine::new(&w, Source::default());
    m.to(40);
    let past = || m.r.past().expect("notes and states");
    let none = pe_replica::replica::again::Past { states: BTreeMap::new(), ..past() };
    let cells = [(cell(0, 0), Frame(20))].into();
    let got = m.r.again(Frame(APART), &cells, BTreeMap::new(), [past(), none], BTreeMap::new());
    assert_eq!(got.err(), Some(Failed::NoState));
}

/// (@chunks-reviewer) This machine has no state of a place from when the two parted, since its player only came there later. The other side has one, and that is as good
/// where both have the same up to then. If the other one lacks something from before that ([`About::own_only`]), it is no beginning. Red with the
/// other side's state taken all the same.
#[test]
fn a_state_that_lacks_something_is_no_beginning() {
    let keys = TestKeys::new(3, 2);
    let w = genesis(&keys, &mut Random::new(1), 1);
    let mut m = Machine::new(&w, Source::default());
    m.to(MEET);
    let whole = m.r.past().expect("notes and states");
    let part = |c: CellKey| {
        let part = whole.part(&[(c, false)], Frame(APART), Frame(MEET), Pos::ORIGIN, &|_, _, _| true);
        let bytes = part.expect("from before they parted").to_bytes().expect("physics with bytes");
        let mut out = Past::default();
        out.add(PastPart::from_bytes(&bytes, &whole).expect("as it was sent"), &whole).expect("they go together");
        out
    };
    let (here, later) = (cell(0, 0), cell(3, 0));
    let begin = |c: CellKey, alone: bool| {
        let about = About::new(Frame(APART), [(c, Frame(APART))].into(), BTreeMap::new(), BTreeMap::new());
        let about = if alone { about.own_only() } else { about };
        m.r.again_about(about, [part(here), whole.clone()]).err()
    };
    assert_eq!([begin(here, false), begin(here, true), begin(later, false)], [None; 3]);
    assert_eq!(begin(later, true), Some(Failed::NoState));
}

/// Nobody did anything for a while after the two parted, so the other side gives its history only from later on: from where the first place has to be
/// worked out. This machine begins at its own state from before the parting all the same, and gets to the end. Red with a state asked for
/// that both sides' notes reach back to: then there is none, however often it is tried.
#[test]
fn it_begins_before_the_other_side_s_history_does() {
    let keys = TestKeys::new(3, 2);
    let w = genesis(&keys, &mut Random::new(1), 1);
    let mut m = Machine::new(&w, Source::default());
    m.to(MEET);
    let whole = m.r.past().expect("notes and states");
    // From a state on that it kept: of long ago there are only a few.
    let late = *whole.states.keys().find(|f| **f > Frame(APART)).expect("states since they parted");
    let c = cell(0, 0);
    let given = |cells: &[(CellKey, bool)], from: Frame| {
        let part = whole.part(cells, from, Frame(MEET), Pos::ORIGIN, &|_, _, _| true).expect("it has all");
        PastPart::from_bytes(&part.to_bytes().expect("physics with bytes"), &whole).expect("as it was sent")
    };
    let mut theirs = Past::default();
    theirs.add(given(&[(c, false)], late), &whole).expect("they go together");
    let first = whole.states.range(..=Frame(APART)).next_back().map(|(f, _)| *f).expect("a state from before");
    assert!(theirs.notes.whole_from() > Frame(APART) && first <= Frame(APART), "it tests nothing");
    let about = About::new(Frame(APART), [(c, late)].into(), BTreeMap::new(), m.source.entries.clone());
    let mut again = m.r.again_about(about, [whole.clone(), theirs]).expect("a state of its own");
    let there = (0..20).find_map(|_| match again.run(Frame(MEET), u64::MAX) {
        Err(Failed::Lacks) => {
            let lacks = again.lacks().clone();
            for (side, places) in lacks.places.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
                let from = places.values().copied().min().expect("one at least");
                let cells: Vec<(CellKey, bool)> = places.keys().copied().collect();
                again.give(side, Some(given(&cells, from))).expect("they go together");
            }
            None
        }
        got => Some(got),
    });
    assert_eq!(there, Some(Ok(true)));
}

/// Of the other side's history only the places to work out come over the line at first, and then whatever the small world asks for;
/// the same comes out. Red with what rests left out of a later state, with nothing that only looked in from elsewhere, and with
/// what is missing taken for nothing.
#[test]
fn what_the_other_side_did_can_come_over_the_line() {
    let tally = run(1..61, None, How::Asking);
    assert!(
        tally.wrong.is_empty(),
        "{}",
        tally.wrong.join(
            "
"
        )
    );
    assert!(tally.failed.is_empty(), "{:?}", tally.failed);
    assert!(tally.again > 20 && tally.new > 20 && tally.joined > 20 && tally.asked > 20);
}

/// (@chunks-reviewer) Somebody whose notes begin only later has states from before, and gives none of that away: whoever got it would take it
/// for all there was. Red where a part is given without a look at the notes.
#[test]
fn a_history_with_a_gap_is_not_given() {
    let keys = TestKeys::new(3, 2);
    let mut r = Random::new(5);
    let w = genesis(&keys, &mut r, 1);
    let mut m = Machine::new(&w, Source::default());
    m.r.take_notes(false);
    m.to(APART + 100);
    m.r.take_notes(true);
    m.to(MEET);
    let past = m.r.past().expect("notes and states");
    let [left, right] = halves();
    let all = pe_world::here::cells_around(left.0, right.1);
    let from = |f: u64| past.part(&all, Frame(f), Frame(MEET), Pos::ORIGIN, &|_, _, _| true);
    assert!(past.states.range(..=Frame(APART)).next().is_some(), "it has states from before");
    assert!(from(APART).is_none() && from(APART + 80).is_none());
    let (first, _) = past.states.range(past.notes.whole_from()..).next().expect("states since then");
    assert!(first.0 < MEET && from(first.0).is_some(), "from {first:?} on it has all");
}

/// A state from before all that is noted is no use to begin with: nobody could say what happened since. The world's first state is one of
/// those, and it is always there. Red where it is named: then each try comes to nothing, and nobody learns that the next one will too.
#[test]
fn a_state_from_before_all_that_is_noted_isnt_one_to_begin_with() {
    use pe_seams::returning::Returns;
    let keys = TestKeys::new(3, 2);
    let w = genesis(&keys, &mut Random::new(5), 1);
    let mut m = Machine::new(&w, Source::default());
    m.r.take_notes(false);
    m.to(APART + 100);
    m.r.take_notes(true);
    m.to(MEET);
    let past = m.r.past().expect("notes and states");
    assert!(past.states.range(..=Frame(APART)).next().is_some(), "it has states from before");
    let (first, _) = past.states.range(past.notes.whole_from()..).next().expect("states since then");
    let begins = |f: u64| m.r.kept_before(Frame(f));
    assert_eq!([begins(APART), begins(first.0 - 1)], [None; 2]);
    assert_eq!([begins(first.0), begins(first.0 + 1)], [Some(*first); 2]);
    let said = m.r.kept_around(Frame(APART));
    let noted = format!("it is noted from Some({}) on", past.notes.whole_from().0);
    assert!(said.contains(&noted), "{said}");
}

/// Every state that comes over the line is what it was, to the bit, though what rests is in it once. What isn't here is named, and bytes
/// that are cut short make nothing.
#[test]
fn a_history_over_the_line_is_the_same() {
    let keys = TestKeys::new(3, 2);
    let mut r = Random::new(5);
    let w = genesis(&keys, &mut r, 1);
    let mut source = Source::default();
    doings(&mut r, &mut EntryBuilder::new(&keys, 0), &w, (0, CELLS), vec![]).into_iter().for_each(|e| source.add(e));
    let mut m = Machine::new(&w, source);
    m.to(MEET);
    let past = m.r.past().expect("notes and states");
    let [left, right] = halves();
    let image = |p: &Past, f: Frame| match &*p.states[&f].1 {
        pe_physics::Keyframe::Grouped(g) => g.clone(),
        _ => panic!("by group"),
    };

    let whole = pe_world::here::cells_around(left.0, right.1);
    let part = past.part(&whole, Frame(APART), Frame(MEET), Pos::ORIGIN, &|_, _, _| true).expect("from before");
    let times = part.steps.iter().filter(|s| s.came.ids.contains(&oid(FLOOR))).count();
    let states = part.steps.len();
    assert_eq!((times, states > 5), (1, true), "the floor lies there all the time");
    let bytes = part.to_bytes().expect("physics with bytes");
    println!("{} bytes for {states} states of {} things", bytes.len(), part.steps[0].came.ids.len());
    let read = PastPart::from_bytes(&bytes, &past).expect("as it was sent");
    let places = |p: &PastPart| p.steps.iter().map(|s| s.came.cells.clone()).collect::<Vec<_>>();
    assert_eq!(places(&read), places(&part), "of the same places, in the same order");
    let mut got = Past::default();
    got.add(PastPart::from_bytes(&bytes, &past).expect("as it was sent"), &past).expect("they go together");
    assert_eq!(got.states.len(), states);
    for (f, (world, _)) in &got.states {
        let (was, is) = (image(&past, *f), image(&got, *f));
        let then = &past.states[f].0;
        assert!(then.store().objects().eq(world.store().objects()), "{f:?}");
        for x in then.store().objects() {
            assert!(world.same_object(then, x), "{f:?}, {x:?}");
            assert!(is.body_row(x) == was.body_row(x), "{f:?}, {x:?}");
            let group = |i: &pe_physics::GroupedImage| i.group_of(x).map(|g| (g.members.clone(), g.digests().to_vec()));
            assert!(group(&is) == group(&was), "{f:?}, {x:?}");
        }
    }
    let ids = |p: &Past| p.notes.trails(Frame(APART), Frame(MEET)).map(|t| t.id).collect::<BTreeSet<_>>();
    assert_eq!(ids(&got), ids(&past));
    for n in (0..bytes.len()).step_by(bytes.len() / 200 + 1) {
        assert!(PastPart::from_bytes(&bytes[..n], &past).is_err(), "{n} bytes");
    }

    // Of one narrow place only that is here, and all that ever looked into it.
    let near = (pos(2.0, 0.0, 6.0), pos(8.0, 1.0, 10.0));
    let mut some = Past::default();
    let first = Frame(APART);
    let at = *past.states.range(..=first).next_back().expect("a state").0;
    assert!(!some.lacks(at, near.0, near.1).is_empty());
    some.add(sent(&past, &past, near), &past).expect("nothing is here yet");
    assert_eq!(some.lacks(at, near.0, near.1), []);
    let far = (pos(70.0, 0.0, 6.0), pos(76.0, 1.0, 10.0));
    let lacks = some.lacks(at, far.0, far.1);
    assert!(!lacks.is_empty() && lacks.len() < pe_world::here::cells_around(far.0, far.1).len(), "{lacks:?}");
    // Not what the giver has, but had no part in.
    let nothing = past.part(&whole, first, Frame(MEET), Pos::ORIGIN, &|_, _, _| false).expect("from before");
    assert!(nothing.steps.iter().all(|s| s.came.cells.is_empty()));
}

/// (Case 4) What an answer says of thousands of places in which nothing changes costs next to nothing for each further state: it was 62 bytes for each place and state, some 33 MB in case 4, and
/// sending that took longer than all else. What does change is told, in whatever order the places come, also of a place that isn't right for a while. Red with each state's places written out.
#[test]
fn places_that_stay_as_they_are_cost_next_to_nothing_in_an_answer() {
    let keys = TestKeys::new(3, 2);
    let mut r = Random::new(5);
    let w = genesis(&keys, &mut r, 1);
    let mut m = Machine::new(&w, Source::default());
    m.to(MEET);
    let past = m.r.past().expect("notes and states");
    // Whoever is asked has them all. Every seventh is no part of the answer in some of the states.
    let asked = |n: i128| -> Vec<(CellKey, bool)> {
        let mut all: Vec<_> =
            (0..n).map(|i| (CellKey { level: 0, c: [1_000 + i % 61, i / 61, 7] }, i % 5 == 0)).collect();
        all.sort_by_key(|(c, _)| (c.c[0] * 31 + c.c[1] * 17) % 101);
        all
    };
    let had = |f: Frame, c: &CellKey, _: &_| (c.c[0] + c.c[1]) % 7 != 0 || !(f.0 / 8).is_multiple_of(3);
    let mut sizes = Vec::new();
    for (n, right) in [(10, true), (3_000, true), (3_000, false)] {
        let right = |f: Frame, c: &CellKey, known: &pe_world::here::Known| right || had(f, c, known);
        let part = past.part(&asked(n), Frame(APART), Frame(MEET), Pos::ORIGIN, &right).expect("from before");
        let bytes = part.to_bytes().expect("physics with bytes");
        let read = PastPart::from_bytes(&bytes, &past).expect("as it was sent");
        let places = |p: &PastPart| p.steps.iter().map(|s| s.came.cells.clone()).collect::<Vec<_>>();
        assert_eq!(places(&read), places(&part));
        let named: Vec<usize> = places(&part).iter().map(Vec::len).collect();
        println!("{n} places: {} bytes, {named:?} in the states", bytes.len());
        sizes.push((bytes.len(), named));
    }
    let states = sizes[1].1.len();
    assert!(states > 5 && sizes[1].1.iter().all(|n| *n == 3_000), "{:?}", sizes[1].1);
    assert!(sizes[2].1.iter().collect::<BTreeSet<_>>().len() > 1, "it tests nothing: {:?}", sizes[2].1);
    let more = sizes[1].0 - sizes[0].0;
    assert!(more < 3_000 * 24, "{more} bytes for 3,000 places in {states} states");
}
