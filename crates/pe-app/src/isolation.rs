//! Isolation Invariance (docs/refound-plan.md): what happens in one part of a world costs the same, however much else the
//! world holds. A tower of 100 boxes stands with 0, 10 and 100 others like it that nothing touches, and the world rests, a
//! box is grabbed and thrown, a wall is placed in frames that are stepped again, and the tower tips over, all in the
//! game's own world type and settings. Two more worlds have a script, one of them on every box nobody touches. And in two
//! the boxes' ids are spread out as they are in play, where each is a hash: boxes built together then lie far apart in the
//! world's trees, and a step copies more of a tree the more it holds.
//!
//! Times are too noisy on a shared machine, so the test counts the processor's instructions with valgrind's callgrind,
//! which it starts on itself: that also sees a new loop over every object which no counter knows of. Each part of the
//! run ([`Span`]) is one part that the run asks callgrind to write down ([`Ask`]).
//!
//! - **The goal, and the limit,** is that each part costs at most a tenth more beside 100 other towers than alone.
//! - **What is left to do** shows in the slope between 10 and 100 other towers: instructions a frame for each box that
//!   nobody touches.
//! - **The fall must be the same** with 10 and with 100 others, body for body, or the slope compares two different falls.
//!   Between the two kinds of ids it may differ: the solver goes by them.
//! - **What it doesn't see:** memory. A copy of a large block takes few instructions, and a walk through scattered memory
//!   takes longer than it counts. So the data read and written are printed too.
//! - **Nor the rest of the game:** it steps the world and publishes it. The network, agreement, the files, the menus and
//!   the drawing aren't in it.
//! - **Nor what running a script costs:** the runner here does nothing, so the worlds with scripts count what the engine
//!   does for each object that has one.
//! - **Other threads** (a signature frame's root, a re-run) are printed as each thread's sum of the whole run.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use bytes::Bytes;
use pe_replica::{PeWorld, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, FrameClock, Hash, HostTime, LineId, MemberKey, ObjectId, Offset, Pos, Replica,
    SignedEntry, SimRate,
};
use pe_sim::{Component, Transform};
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, BodyHandPose, GENESIS, Input, InputSettings, MoveSample, World, perm};

use crate::clock::LocalClock;
use crate::fault::FaultWorld;

const LINE: LineId = LineId(Hash([7; 32]));
const RATE: SimRate = SimRate::DEFAULT;
/// One world, counted in a run of the program of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Case {
    /// How many other towers stand in it.
    others: u64,
    /// The world has a script, and each of the other towers' boxes has it.
    scripts: bool,
    /// The boxes' ids are spread out like hashes, not counted up.
    spread: bool,
}

const PLAIN: Case = Case { others: 0, scripts: false, spread: false };
const CASES: [Case; 7] = [
    PLAIN,
    Case { others: 10, ..PLAIN },
    Case { others: 100, ..PLAIN },
    Case { scripts: true, ..PLAIN },
    Case { others: 100, scripts: true, ..PLAIN },
    Case { spread: true, ..PLAIN },
    Case { others: 100, spread: true, ..PLAIN },
];
/// The worlds the goal compares, by their place in [`CASES`]: the tower alone, and the same with 100 times as many boxes.
const GOALS: [(usize, usize); 3] = [(0, 2), (3, 4), (5, 6)];
/// How much more the second may cost (the user's goal, 2026-12-22: "under 10 %").
const MORE: f64 = 0.10;
/// The worlds whose difference is a slope: both have others, so they take the same paths.
const SLOPE: (usize, usize) = (1, 2);

impl std::fmt::Display for Case {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scripts = if self.scripts { " with scripts" } else { "" };
        write!(f, "{}{scripts}{}", self.others, if self.spread { " with ids as in play" } else { "" })
    }
}

/// The child's world: how many other towers it has, whether they have scripts, and whether the ids are spread out. Set only
/// for the runs under valgrind.
const ENV: &str = "PE_ISOLATION_OTHERS";
const ENV_SCRIPTS: &str = "PE_ISOLATION_SCRIPTS";
const ENV_SPREAD: &str = "PE_ISOLATION_SPREAD";
/// The tower: 2 boxes deep (the way it falls, +X), 5 wide, 10 high, each of 0.3 m and 6.75 kg.
const TOWER: [u64; 3] = [2, 5, 10];
const BOXES: u64 = TOWER[0] * TOWER[1] * TOWER[2];
const FOOT: [f64; 2] = [0.0, -6.0];
/// The loose box, in front of the first player.
const LOOSE: [f64; 3] = [-6.0, 0.151, 4.0 - 0.87];
/// The frames of one pack of a player's inputs.
const PACK: u64 = 4;
/// How late the late inputs come.
const LATE_HAND: u64 = 9;
const LATE_PUSH: u64 = 15;
/// How far the horizon is behind the present, frames: behind the latest input.
const SETTLES: u64 = 30;
/// How long after the push the wall is placed.
const WALL_AFTER: u64 = 5;
/// How fast the tower is made to turn about its foot, rad/s. It falls from about 0.43.
const TIP: f64 = 0.8;

/// The counted parts of the run, by the last frame before each and the last frame in it. Every world starts them at the same
/// frame, so signature frames (every 120), cuts and packs fall alike; between two of them nothing is counted.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Span {
    /// Nobody does anything but stand there. One signature frame, 480.
    Rest,
    /// The second player's hand moves a little each frame, and what it sends arrives [`LATE_HAND`] frames late: the usual
    /// quiet world in VR, which rolls back many times a second though nothing happens.
    LateHand,
    /// The first player takes the loose box, lifts it and throws it.
    Grab,
    /// The second player pushes the loose box, [`LATE_PUSH`] frames late, and the first has placed a wall far from
    /// everything in the frames that are stepped again: a static body is made in a rollback.
    Wall,
    /// The second player's pushes that tip the tower over, [`LATE_PUSH`] frames late: one rollback across them, and the
    /// first two seconds of the fall.
    Tip,
}

const SPANS: [(Span, u64, u64); 5] = [
    (Span::Rest, 360, 480),
    (Span::LateHand, 480, 596),
    (Span::Grab, 604, 700),
    (Span::Wall, 844, 900),
    (Span::Tip, 960, 1079),
];

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    /// Everything stamped below it is here: what the replica settles, signs and drops its old states by.
    horizon: Frame,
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
        Some(self.horizon)
    }
}

fn place(at: [f64; 3]) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset(at)).expect("a place"))
}

/// Box `n`'s id: counted up, or with `spread` anywhere among all ids, as a hash is. The same `n` gets the same id in every
/// world of its kind.
fn box_id(n: u64, spread: bool) -> ObjectId {
    let counted = (0xC0BEu128 << 64) | u128::from(n);
    if !spread {
        return ObjectId::from_u128(counted);
    }
    let hash = blake3::hash(&counted.to_be_bytes());
    ObjectId::from_u128(u128::from_be_bytes(*hash.as_bytes().first_chunk().expect("32 bytes")))
}

fn a_box(w: &mut World, id: ObjectId, at: [f64; 3]) -> ObjectId {
    w.create(id, None, MemberKey::LOGIC, GENESIS).expect("a box");
    w.insert(id, place(at)).expect("its place");
    let body = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        gravity_scale: 1.0,
        may_sleep: 1,
        grabbable: 1,
        ..RigidBody::STATIC_DEFAULT
    };
    w.insert(id, body).expect("its body");
    w.insert(
        id,
        Collider { kind: shape_kind::BOX, density: 250.0, own_density: 1, size: [0.15; 3], ..Collider::default() },
    )
    .expect("its shape");
    id
}

/// Box `i` of the tower whose foot is centred on `foot`: a millimetre between neighbours.
fn tower_box(i: u64, foot: [f64; 2]) -> [f64; 3] {
    let (x, z, y) = (i % TOWER[0], i / TOWER[0] % TOWER[1], i / (TOWER[0] * TOWER[1]));
    let mid = |k: u64, n: u64| (k as f64 - (n as f64 - 1.0) / 2.0) * 0.301;
    [foot[0] + mid(x, TOWER[0]), 0.151 + 0.301 * y as f64, foot[1] + mid(z, TOWER[1])]
}

/// What [`Idle`] calls the one script's program.
const MODULE: Hash = Hash([3; 32]);

/// A script runner that does nothing: see the module's docs for what that leaves out.
struct Idle;

impl pe_replica::ScriptRunner for Idle {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the idle runner")
    }
    fn holds(&self, module: &Hash) -> bool {
        *module == MODULE
    }
    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"idle"))
    }
    fn run_stage(
        &mut self,
        _stage: pe_seams::Stage,
        _scripts: &[pe_replica::logic::ScriptRow],
        _store: &mut pe_sim::SimStore,
        _world: &pe_replica::logic::StageWorld<'_>,
    ) -> pe_replica::logic::StageOutcome {
        pe_replica::logic::StageOutcome::default()
    }
    fn fork_runner(&self) -> Option<Box<dyn pe_replica::ScriptRunner>> {
        Some(Box::new(Idle))
    }
}

fn transaction(ops: Vec<Op>) -> Bytes {
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    Bytes::from(tx.encode())
}

/// Before the first frame: the world's one script, put on each of `boxes`.
fn add_scripts(w: &mut World, boxes: &[ObjectId]) {
    let archive: Bytes =
        pe_world::script::pack_source(&[("src/lib.rs", b"// nothing\n".as_slice())]).expect("an archive").into();
    let version = Hash(pe_world::BlobRef::of(&archive).hash);
    let commit = Op::commit_script(AssetTarget::New(0), None, archive, Hash([1; 32]), Hash([2; 32]), MODULE, 0);
    let tag = pe_world::script::tag_desc(&version);
    let component = tag.id();
    let mut edits = vec![vec![Op::Register { components: vec![tag], modes: vec![] }, commit.as_local()]];
    edits.extend(boxes.chunks(2_000).map(|some| {
        let row = |&id: &ObjectId| Op::SetRow {
            id: Target::Existing(id),
            row: Row { component, instance: 0, bytes: vec![] },
        };
        some.iter().map(row).collect()
    }));
    // A chain of its own, so nothing the run creates later gets the id of the script made here.
    let mut chain = EntryBuilder::on_chain(&keys(), 0, LINE, 1);
    for ops in edits {
        let e = chain.next(Class::Edit, Frame(0), transaction(ops));
        let outcome = w.apply_edit(Frame(0), &e).0;
        assert!(matches!(outcome, pe_seams::Outcome::Applied { .. }), "the scripts: {outcome:?}");
    }
    w.end_frame(Frame(0));
    assert_eq!(w.modules().len(), 1, "one script");
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// The wall of [`Span::Wall`]: static, on the free side of the plane.
fn wall() -> Bytes {
    let shape = Collider { kind: shape_kind::BOX, size: [2.0, 1.0, 0.1], ..Collider::default() };
    let rows = vec![row(place([20.0, 1.0, 20.0])), row(RigidBody::STATIC_DEFAULT), row(shape)];
    transaction(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }])
}

struct Player {
    body: ObjectId,
    hands: [ObjectId; 2],
}

struct Scene {
    world: World,
    falls: Vec<ObjectId>,
    loose: ObjectId,
    others: Vec<ObjectId>,
    players: [Player; 2],
}

/// Two players, a loose box, the tower that falls and `others` more, 47 m away and farther. Half of the others are laid
/// before the one that falls and have lower ids, half after it, as in a world people built in. (Spread ids have no order.)
fn scene(case: Case) -> Scene {
    let others = case.others;
    let k = keys();
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: RATE,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(k.key(0), perm::ADMIN | perm::EDITOR), (k.key(1), perm::EDITOR)],
    };
    let mut w = m1_session(&s, BlobStore::default()).expect("the plane");
    let players = [0, 1].map(|i| {
        let body = w.body_of(k.key(i)).expect("a body");
        w.insert(body, place([if i == 0 { -6.0 } else { 6.0 }, 0.0, 4.0])).expect("its feet");
        Player { body, hands: [0, 1].map(|side| ObjectId::hand(LINE, k.key(i), side, Frame(0))) }
    });
    // The others stand on a floor of their own beyond the plane's, which is there in every world.
    assert!(others <= 200, "room for 200 towers on their floor");
    let floor = ObjectId::from_u128(0xF200u128 << 64);
    w.create(floor, None, MemberKey::LOGIC, GENESIS).expect("the floor");
    w.insert(floor, place([0.0, -0.5, -77.5])).expect("its place");
    w.insert(floor, RigidBody::STATIC_DEFAULT).expect("its body");
    w.insert(floor, Collider { kind: shape_kind::BOX, size: [60.0, 0.5, 25.0], ..Collider::default() })
        .expect("its shape");
    let id = |n| box_id(n, case.spread);
    let mut standing = Vec::new();
    let mut lay = |w: &mut World, k: u64| {
        let foot = [-57.0 + 6.0 * (k % 20) as f64, -55.0 - 5.0 * (k / 20) as f64];
        let base = if k < others / 2 { 3_000_000 } else { 5_000_000 } + 1_000 * k;
        standing.extend((0..BOXES).map(|i| a_box(w, id(base + i), tower_box(i, foot))));
    };
    (0..others / 2).for_each(|k| lay(&mut w, k));
    let falls = (0..BOXES).map(|i| a_box(&mut w, id(4_000_000 + i), tower_box(i, FOOT))).collect();
    let loose = a_box(&mut w, id(4_500_000), LOOSE);
    (others / 2..others).for_each(|k| lay(&mut w, k));
    // Room for 100 pushes at once: a player's budget is 2 N s in a second.
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("a larger push budget");
    if case.scripts {
        add_scripts(&mut w, &standing);
    }
    Scene { world: w, falls, loose, others: standing, players }
}

/// Where the first player's hand is `t` frames into [`Span::Grab`], in the body's frame, and whether it is closed. It
/// swings as it lets go: a thrown box gets no more than the hand's own speed.
fn grabbing(t: u64) -> ([f64; 3], bool) {
    let mix = |a: [f64; 3], b: [f64; 3], k: f64| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k.clamp(0.0, 1.0));
    let (rest, low, high) = ([0.25, 1.1, -0.3], [0.0, 0.3, -0.8], [0.0, 1.2, -0.6]);
    let thrown = [-0.45, 1.6, -0.6];
    match t {
        0..GRABS => (mix(rest, low, t as f64 / 10.0), false),
        GRABS..SWINGS => (mix(low, high, (t - GRABS) as f64 / 40.0), true),
        SWINGS..THROWS => (mix(high, thrown, (t - SWINGS) as f64 / (THROWS - SWINGS) as f64), true),
        _ => (rest, false),
    }
}
const GRABS: u64 = 12;
const SWINGS: u64 = 60;
const THROWS: u64 = 72;

struct Run {
    r: ReplicaImpl<FaultWorld>,
    source: Source,
    chains: [EntryBuilder; 2],
    held: Vec<(u64, SignedEntry)>,
    falls: Vec<ObjectId>,
    loose: ObjectId,
    others: Vec<ObjectId>,
    players: [Player; 2],
    /// Signature frames whose root was taken.
    signed: usize,
    /// A line a frame: the awake bodies, and the falling tower's places and speeds, as a hash. Taken only between spans.
    fall: Vec<(u64, i32, u64)>,
}

impl Run {
    fn new(case: Case) -> Run {
        let Scene { world, falls, loose, others, players } = scene(case);
        let k = keys();
        let clock: Arc<dyn FrameClock> = Arc::new(LocalClock::new(HostTime(0), RATE));
        let mut config = crate::genesis::replica_config(&crate::genesis::settings(), RATE, clock);
        config.local = Some(k.key(0));
        // As a release has it: this crate's own tests compare each view with one built anew, which goes over every object.
        (config.keep_view, config.check_kept_view) = (true, false);
        let world = FaultWorld::new(PeWorld::new(world, DomainId(0)), None);
        // As a build runs it, its off-thread jobs on threads of their own.
        let r = ReplicaImpl::new(world, config).expect("a replica");
        let r = crate::world::threaded(if case.scripts { r.with_runner(Box::new(Idle)) } else { r });
        let chains = [0, 1].map(|i| EntryBuilder::on_line(&k, i, LINE));
        Run {
            r,
            source: Source::default(),
            chains,
            held: vec![],
            falls,
            loose,
            others,
            players,
            signed: 0,
            fall: vec![],
        }
    }

    /// One pack of a player's inputs, stamped `f`: it stands, its head and hands swaying a little, as a headset's do.
    fn pack(&mut self, who: usize, f: u64, span: Option<(Span, u64)>) -> Vec<SignedEntry> {
        let hold = 15;
        let rot = [0.0, 0.0, 0.0, 1.0];
        let (mut samples, mut hands) = (Vec::new(), [Vec::new(), Vec::new()]);
        for g in f..f + PACK {
            let s = g as f64 / 60.0;
            let sway = |a: f64, b: f64| 0.004 * (s * a + b).sin();
            let head_pos = [sway(1.7, 0.0) as f32, 1.6 + sway(2.3, 1.0) as f32, sway(1.3, 2.0) as f32];
            samples.push(MoveSample {
                stick: [0, 0],
                stick_yaw: 0,
                heading: 0,
                jumps: 0,
                head_pos,
                head_rot: rot,
                tracked: true,
            });
            let (right, closed) = match span {
                Some((Span::Grab, from)) if who == 0 => grabbing(g - from),
                Some((Span::LateHand, _)) if who == 1 => ([0.25 + sway(3.1, 0.3), 1.1 + sway(2.7, 0.9), -0.3], false),
                _ => ([0.25, 1.1, -0.3], false),
            };
            let grip = if closed { 1.0 } else { 0.0 };
            hands[0].push(BodyHandPose {
                offset: Offset([-0.25, 1.1, -0.3]),
                rot,
                grip: 0.0,
                engaged: false,
                fingers: None,
            });
            hands[1].push(BodyHandPose { offset: Offset(right), rot, grip, engaged: closed, fingers: None });
        }
        let p = &self.players[who];
        let [left, right] = hands;
        let mut out = vec![
            Input::Move { body: p.body, samples, hold },
            Input::BodyHand { hand: p.hands[1], poses: right, hold },
            Input::BodyHand { hand: p.hands[0], poses: left, hold },
        ];
        if let (0, Some((Span::Grab, from))) = (who, span) {
            let object = self.loose;
            match f - from {
                GRABS..THROWS => out.push(Input::Grab { object, hand: Some(p.hands[1]) }),
                THROWS => out.push(Input::Throw { object, linear: [-2.5, 3.0, 0.0], angular: [0.0, 0.0, 4.0] }),
                _ => {}
            }
        }
        out.iter().map(|i| self.chains[who].next(Class::Input, Frame(f), Bytes::from(i.encode()))).collect()
    }

    /// The pushes that tip the tower, stamped `f`: each box's speed is its height times [`TIP`].
    fn tip(&mut self, f: u64) -> Vec<SignedEntry> {
        let mass = 250.0 * 0.3f64.powi(3);
        let pushes: Vec<Input> = (0..)
            .zip(&self.falls)
            .map(|(i, &object)| {
                let impulse = [(mass * TIP * tower_box(i, FOOT)[1]) as f32, 0.0, 0.0];
                Input::Push { object, impulse, at: None }
            })
            .collect();
        pushes.iter().map(|p| self.chains[1].next(Class::Input, Frame(f), Bytes::from(p.encode()))).collect()
    }

    /// Steps to frame `to`, with everything that is sent and arrives on the way.
    fn step_to(&mut self, to: u64, span: Option<(Span, u64)>) {
        while self.r.frame().0 < to {
            let f = self.r.frame().0;
            if f.is_multiple_of(PACK) {
                for who in [0, 1] {
                    let sent = self.pack(who, f, span);
                    if who == 1 && matches!(span, Some((Span::LateHand, _))) {
                        self.held.extend(sent.into_iter().map(|e| (f + LATE_HAND, e)));
                    } else {
                        sent.into_iter().for_each(|e| self.source.add(e));
                    }
                }
            }
            if span == Some((Span::Tip, f)) {
                let pushes = self.tip(f);
                self.held.extend(pushes.into_iter().map(|e| (f + LATE_PUSH, e)));
            }
            match span {
                Some((Span::Wall, from)) if f == from => {
                    let push = Input::Push { object: self.loose, impulse: [0.0, 0.0, 10.0], at: None };
                    let e = self.chains[1].next(Class::Input, Frame(f), Bytes::from(push.encode()));
                    self.held.push((f + LATE_PUSH, e));
                }
                Some((Span::Wall, from)) if f == from + WALL_AFTER => {
                    let e = self.chains[0].next(Class::Edit, Frame(f), wall());
                    self.source.add(e);
                }
                _ => {}
            }
            let (now, later) = std::mem::take(&mut self.held).into_iter().partition(|(at, _)| *at <= f);
            self.held = later;
            now.into_iter().for_each(|(_, e)| self.source.add(e));
            self.source.horizon = Frame(f.saturating_sub(SETTLES));
            self.r.advance(Frame(f + 1), &mut self.source);
            self.signed += self.r.sig_points_due(Some(self.source.horizon), 8, &self.source).len();
            std::hint::black_box(self.r.view());
        }
    }

    fn lies(&self, id: ObjectId) -> [f64; 3] {
        (self.r.world().world().store().world_transform(id).expect("a box's place").pos - Pos::ORIGIN).0
    }

    fn note(&mut self) {
        let mut h = mixed(0, 0);
        for &id in &self.falls {
            let (v, w) = self.r.physics().velocity(id).expect("a box's speeds");
            self.lies(id).iter().for_each(|x| h = mixed(h, x.to_bits()));
            v.iter().chain(&w).for_each(|x| h = mixed(h, u64::from(x.to_bits())));
        }
        self.fall.push((self.r.frame().0, self.r.physics().awake_body_count(), h));
    }
}

/// A plain 64-bit mix, to compare two runs of this test and nothing else.
fn mixed(h: u64, x: u64) -> u64 {
    (h ^ x).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29)
}

/// What the counted run asks of callgrind (its client requests, callgrind.h). Without valgrind they do nothing.
#[derive(Clone, Copy)]
#[cfg_attr(not(all(target_os = "linux", target_arch = "x86_64")), allow(dead_code))]
enum Ask {
    /// Count from here on. Until then the child runs several times faster: the towers' settling is most of its frames' work
    /// and none of its parts.
    Start,
    /// Write down what this thread did since the last such request, under this name, and count from 0 again.
    Write(&'static std::ffi::CStr),
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn callgrind(ask: Ask) {
    const TOOL: u64 = 0x4354_0000;
    let (request, name) = match ask {
        Ask::Start => (TOOL + 4, 0),
        Ask::Write(name) => (TOOL + 3, name.as_ptr() as u64),
    };
    let words: [u64; 6] = [request, name, 0, 0, 0, 0];
    // SAFETY: valgrind reads the six words behind rax, and the name one of them points to, when it meets this sequence, and
    // leaves an answer in rdx. To a processor it is four turns of rdi that add up to 128 bits, and an exchange of rbx with
    // itself.
    unsafe {
        std::arch::asm!(
            "rol rdi, 3",
            "rol rdi, 13",
            "rol rdi, 61",
            "rol rdi, 51",
            "xchg rbx, rbx",
            in("rax") words.as_ptr(),
            inout("rdx") 0u64 => _,
            inout("rdi") 0u64 => _,
            options(nostack),
        );
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn callgrind(_ask: Ask) {}

/// The run that is counted: started by [`cost_beside_other_towers`] under valgrind.
#[test]
#[ignore = "started by cost_beside_other_towers, under valgrind"]
fn the_counted_run() {
    let Ok(others) = std::env::var(ENV) else {
        println!("nothing to do: started without {ENV}");
        return;
    };
    let [scripts, spread] = [ENV_SCRIPTS, ENV_SPREAD].map(|k| std::env::var_os(k).is_some());
    let mut run = Run::new(Case { others: others.parse().expect("a number of towers"), scripts, spread });
    run.step_to(SPANS[0].1, None);
    callgrind(Ask::Start);
    assert!(run.r.physics().awake_body_count() <= 8, "the towers stand still by the first span");
    let laid: Vec<[f64; 3]> = run.others.iter().map(|&id| run.lies(id)).collect();
    let mut objects = 0;
    let mut pushed = [[0.0; 3]; 2];
    for (span, from, to) in SPANS {
        // In the gap the world comes to rest again.
        run.step_to(from, None);
        run.note();
        if span == Span::Wall {
            (objects, pushed[0]) = (run.r.world().world().store().world_transforms().len(), run.lies(run.loose));
        }
        let before = run.r.view().counters.frames_resimulated;
        callgrind(Ask::Write(c"between"));
        run.step_to(to, Some((span, from)));
        callgrind(Ask::Write(c"a span"));
        run.note();
        println!("ISOLATION again {span:?} {}", run.r.view().counters.frames_resimulated - before);
        if span == Span::Wall {
            assert_eq!(run.r.world().world().store().world_transforms().len(), objects + 1, "the wall was placed");
            pushed[1] = run.lies(run.loose);
        }
    }
    let loose = run.lies(run.loose);
    assert!((loose[0] - LOOSE[0]).hypot(loose[2] - LOOSE[2]) > 1.0, "the loose box wasn't thrown: {loose:?}");
    assert!((pushed[1][2] - pushed[0][2]).abs() > 0.05, "the late push didn't move the loose box: {pushed:?}");
    let fallen = (0..).zip(&run.falls).filter(|&(i, &id)| run.lies(id)[1] < tower_box(i, FOOT)[1] - 0.3).count();
    assert!(fallen > 40, "the tower didn't fall: {fallen} boxes are lower");
    assert!(run.others.iter().zip(&laid).all(|(&id, at)| run.lies(id) == *at), "a box of another tower moved");
    assert_eq!(run.r.faults(), 0);
    assert!(run.signed >= 3, "frames settle and are signed: {}", run.signed);
    for (frame, awake, hash) in &run.fall {
        println!("ISOLATION fall {frame} awake {awake} {hash:016x}");
    }
}

/// What callgrind wrote about one part of the run: instructions, data reads and data writes.
type Cost = [u64; 3];

/// The costs of the spans, in order, and of every other thread over the whole run.
struct Counted {
    spans: Vec<Cost>,
    threads: Vec<Cost>,
    /// What the run printed about the fall and its rollbacks.
    said: Vec<String>,
}

/// One of callgrind's files: its part's number, its thread, what made it write the file, and the sum.
fn read_part(text: &str) -> Option<(u64, u64, String, Cost)> {
    let line = |head: &str| text.lines().find_map(|l| l.strip_prefix(head)).map(str::trim);
    let names: Vec<&str> = line("events:")?.split_whitespace().collect();
    let sums: Vec<u64> =
        line("totals:").or_else(|| line("summary:"))?.split_whitespace().map_while(|x| x.parse().ok()).collect();
    let of = |name: &str| names.iter().position(|n| *n == name).and_then(|i| sums.get(i)).copied().unwrap_or(0);
    let number = |head: &str| line(head).and_then(|x| x.parse().ok()).unwrap_or(0);
    let why = line("desc: Trigger:").unwrap_or_default().to_string();
    Some((number("part:"), number("thread:"), why, [of("Ir"), of("Dr"), of("Dw")]))
}

fn count(case: Case, dir: &Path) -> Counted {
    std::fs::create_dir_all(dir).expect("a folder for callgrind's files");
    let mut run = Command::new("valgrind");
    if case.scripts {
        run.env(ENV_SCRIPTS, "1");
    }
    if case.spread {
        run.env(ENV_SPREAD, "1");
    }
    let out = run
        .args(["--tool=callgrind", "--separate-threads=yes", "--cache-sim=yes", "--fair-sched=yes"])
        .arg("--instr-atstart=no")
        .arg(format!("--callgrind-out-file={}", dir.join("part").display()))
        .arg(std::env::current_exe().expect("this program"))
        .args(["isolation::the_counted_run", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(ENV, case.others.to_string())
        .output()
        .expect("valgrind starts");
    let (said, log) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "the counted run beside {case} failed:\n{said}\n{log}");
    let mut parts: Vec<_> = std::fs::read_dir(dir)
        .expect("callgrind's files")
        .filter_map(|f| read_part(&std::fs::read_to_string(f.ok()?.path()).ok()?))
        .collect();
    parts.sort_by_key(|p| (p.0, p.1));
    let spans: Vec<_> = parts.iter().filter(|p| p.2.contains("a span")).collect();
    let seen = || parts.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>().join("\n");
    assert_eq!(spans.len(), SPANS.len(), "callgrind wrote one file for each part of the run:\n{}\n{log}", seen());
    let main = spans[0].1;
    assert!(spans.iter().all(|p| p.1 == main && p.3[0] > 0), "every part ran on one thread:\n{}", seen());
    let mut threads: BTreeMap<u64, Cost> = BTreeMap::new();
    for (_, thread, _, cost) in parts.iter().filter(|p| p.1 != main) {
        let sum = threads.entry(*thread).or_default();
        sum.iter_mut().zip(cost).for_each(|(s, c)| *s += c);
    }
    // Said at once, so a job that runs out of its time still shows the worlds that were through.
    println!("counted beside {case}: {:?}", spans.iter().map(|p| p.3).collect::<Vec<_>>());
    let said = said.lines().filter_map(|l| Some(l[l.find("ISOLATION ")?..].to_string())).collect();
    Counted { spans: spans.iter().map(|p| p.3).collect(), threads: threads.into_values().collect(), said }
}

/// Each part of the run costs at most [`MORE`] more beside 100 other towers than alone, with scripts and without, and with
/// ids as in play.
/// `PE_ISOLATION_RUNS` counts each world so many times and takes the least: two counts of one world were at most 1 % apart
/// (run 51239535904), most of them not by one instruction.
#[test]
#[ignore = "needs valgrind (Linux) and a release build"]
fn cost_beside_other_towers() {
    if cfg!(debug_assertions) {
        panic!(
            "run with --release: a debug build compares whole worlds as it goes, so everything grows with the world"
        );
    }
    let there = Command::new("valgrind").arg("--version").output().is_ok_and(|o| o.status.success());
    assert!(
        there,
        "valgrind isn't installed: this test counts nothing without it (a GitHub row asks for it with `needs valgrind`)"
    );
    let runs: usize = std::env::var("PE_ISOLATION_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let root: PathBuf = std::env::temp_dir().join(format!("pe-isolation-{}", std::process::id()));
    let (mut report, mut over) = (String::new(), Vec::new());
    let mut worlds: Vec<Vec<Counted>> = CASES.iter().map(|_| Vec::new()).collect();
    for n in 0..runs {
        // One process for each world, side by side.
        let counted: Vec<Counted> = std::thread::scope(|s| {
            let started: Vec<_> = (0..)
                .zip(CASES)
                .map(|(i, case): (u32, Case)| (case, root.join(format!("{n}-{i}"))))
                .map(|(case, dir)| s.spawn(move || count(case, &dir)))
                .collect();
            started.into_iter().map(|t| t.join().expect("counted")).collect()
        });
        worlds.iter_mut().zip(counted).for_each(|(w, c)| w.push(c));
    }
    let _ = std::fs::remove_dir_all(&root);
    for (i, &(span, from, to)) in SPANS.iter().enumerate() {
        let frames = (to - from) as f64;
        for (case, world) in CASES.iter().zip(&worlds) {
            for c in world {
                let [ir, dr, dw] = c.spans[i].map(|x| x as f64 / frames);
                writeln!(
                    report,
                    "{span:?} beside {case}: {ir:.0} instructions a frame, {dr:.0} data reads, {dw:.0} data writes"
                )
                .unwrap();
            }
        }
        let least = |w: usize, k: usize| worlds[w].iter().map(|c| c.spans[i][k]).min().unwrap() as f64;
        let (few, many) = SLOPE;
        let boxes = ((CASES[many].others - CASES[few].others) * BOXES) as f64;
        let slope = |k: usize| (least(many, k) - least(few, k)) / frames / boxes;
        writeln!(
            report,
            "{span:?} SLOPE: {:.1} instructions a frame for each box nobody touches, {:.1} data reads, {:.1} data writes",
            slope(0),
            slope(1),
            slope(2)
        )
        .unwrap();
        for (alone, many) in GOALS {
            let more = least(many, 0) / least(alone, 0) - 1.0;
            let line = format!(
                "{span:?} GOAL: beside {} it costs {:.1} % more than beside {}",
                CASES[many],
                more * 100.0,
                CASES[alone]
            );
            writeln!(report, "{line}").unwrap();
            if more > MORE {
                over.push(format!(
                    "isolation: {span:?} costs {:.1} % more, at most {:.0} % (instructions; other towers: {} against {})",
                    more * 100.0,
                    MORE * 100.0,
                    CASES[many],
                    CASES[alone]
                ));
            }
        }
    }
    for (case, world) in CASES.iter().zip(&worlds) {
        for c in world {
            writeln!(
                report,
                "the other threads beside {case}, the whole run, instructions: {:?}",
                c.threads.iter().map(|t| t[0]).collect::<Vec<_>>()
            )
            .unwrap();
            c.said.iter().for_each(|l| writeln!(report, "beside {case}: {l}").unwrap());
        }
    }
    println!("{report}");
    let fall = |c: &Counted| c.said.iter().filter(|l| l.contains(" fall ")).cloned().collect::<Vec<_>>();
    // The ids decide the order in which the solver takes the boxes, so each kind of ids has a fall of its own.
    let first = |spread: bool| fall(&worlds[CASES.iter().position(|c| c.spread == spread).expect("such a world")][0]);
    let alike = CASES.iter().zip(&worlds).all(|(case, world)| world.iter().all(|c| fall(c) == first(case.spread)));
    assert!(alike, "the tower must fall the same in every world whose ids are of one kind, body for body (above)");
    // `error:` puts a line into the note a failed step leaves on GitHub (scripts/candidate_checks.sh, annotate).
    over.iter().for_each(|l| println!("error: {l}"));
    assert!(
        over.is_empty(),
        "more than {:.0} % dearer beside 100 other towers:
{}",
        MORE * 100.0,
        over.join(
            "
"
        )
    );
}

#[test]
fn a_part_callgrind_wrote_is_read() {
    let text = "# callgrind format\nversion: 1\npart: 3\nthread: 2\n\ndesc: Timerange: Basic block 1 - 2\ndesc: Trigger: Client Request: a span\n\nevents: Ir Dr Dw I1mr\nsummary: 10 4 3 1\n\nfn=(1) a\n1 10 4 3 1\n\ntotals: 10 4 3 1\n";
    assert_eq!(read_part(text), Some((3, 2, "Client Request: a span".to_string(), [10, 4, 3])));
    assert_eq!(read_part("nothing of callgrind's"), None);
}
