//! (Case 46, `l46-1070b`) Whoever steps more than half a minute again can still state frames of all that time, and what that takes is no great load.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::statement::THIN;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, Frame, HostTime, ObjectId, Offset, Pos, Replica, SignedEntry, SimRate};
use pe_sim::Transform;
use pe_world::components::{Access, Collider, RigidBody, shape_kind};
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// The system's allocator, counting what is in use.
struct Counting;

static IN_USE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is the system allocator's own, with the caller's layout; the counter touches no memory of theirs.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        IN_USE.fetch_add(l.size(), Ordering::Relaxed);
        // SAFETY: as the caller promised us.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        IN_USE.fetch_sub(l.size(), Ordering::Relaxed);
        // SAFETY: as the caller promised us.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A frame is stated every two seconds, as in the game.
const EVERY: u64 = 120;
/// Nothing settles after it.
const SETTLED: u64 = 60;
const MASS: f32 = 10.0;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

/// A floor with `boxes` boxes on it, apart from each other.
fn genesis(keys: &TestKeys, boxes: usize) -> World {
    let mut w = World::new(1, BlobStore::default());
    let k = keys.key(0);
    (0..2).for_each(|n| w.set_member(keys.key(n), perm::EDITOR | perm::ADMIN));
    w.create(oid(8), None, k, GENESIS).expect("made");
    w.set_access(oid(8), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    let mut make = |id: u128, at: Pos, body: RigidBody, half: [f32; 3]| {
        let id = oid(id);
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        w.insert(id, body).expect("a body");
        w.insert(id, Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("a shape");
    };
    make(1, pos(16.0, -0.5, 40.0), RigidBody::STATIC_DEFAULT, [40.0, 0.5, 60.0]);
    for n in 0..boxes {
        let (x, z) = ((n % 40) as f64 * 0.75 + 1.0, (n / 40) as f64 * 0.75 + 1.0);
        let body = RigidBody { density: MASS / 0.125, ..RigidBody::default() };
        make(100 + n as u128, pos(x, 0.25, z), body, [0.25; 3]);
    }
    w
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
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(SETTLED))
    }
}

struct Game {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    by: EntryBuilder,
    f: u64,
}

impl Game {
    fn new(boxes: usize) -> Game {
        let keys = TestKeys::new(43, 2);
        let clock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };
        let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
        (config.on_loop_cap, config.cut_every, config.sig_every, config.kept.every) = (12, 6, EVERY, 60);
        let r = ReplicaImpl::new(PeWorld::new(genesis(&keys, boxes), DomainId(0)), config).expect("a replica");
        let mut r = r.with_reruns().with_swaps(15);
        r.tell_others(keys.key(0), EVERY);
        let mut g = Game { r, source: Source::default(), by: EntryBuilder::new(&keys, 0), f: 0 };
        let centres = Centres::of(pos(16.0, 1.0, 16.0), ORDINARY).expect("a place");
        g.add(2, Input::Present { centres, jumps: false, angle: None });
        g
    }

    fn add(&mut self, f: u64, input: Input) -> u64 {
        let e = self.by.next(Class::Input, Frame(f), Bytes::from(input.encode()));
        let seq = e.entry.seq;
        self.has(e);
        seq
    }

    fn has(&mut self, e: SignedEntry) {
        let f = e.entry.stamp.0;
        self.source.entries.entry(Frame(f)).or_default().push(e);
        self.source.changed = Some(self.source.changed.map_or(Frame(f), |c| c.min(Frame(f))));
    }

    fn push(&mut self, f: u64, which: u128) {
        self.add(f, Input::Push { object: oid(100 + which), impulse: [0.0, 4.0 * MASS, 0.0], at: None });
    }

    fn step(&mut self) {
        self.f += 1;
        self.r.advance(Frame(self.f), &mut self.source);
        assert_eq!(self.r.faults(), 0, "at {}", self.f);
    }

    fn to(&mut self, f: u64) {
        while self.f < f {
            self.step();
        }
    }

    /// Whether something is stepped again beside it.
    fn steps_again(&self) -> bool {
        self.r.rerun_status().lacking_from.is_some()
    }

    fn can_state(&self, f: u64) -> bool {
        !self.r.passed().expect("it tells").forgot(Frame(f))
    }
}

/// Two actions come late, from three quarters of a minute ago, and the second one while the first is still being brought in. Afterwards every tenth frame that is stated can be stated again, from the last settled
/// one on, and so can the newest ones, and they wait for it while more time passes. Red with where things were kept only for as long as a round keeps states of its own.
#[test]
fn frames_from_long_ago_can_still_be_stated_after_stepping_them_again() {
    let mut g = Game::new(12);
    g.to(2_700);
    let far = THIN * EVERY;
    let tenths = |g: &Game| -> Vec<u64> { (1..=g.f / far).map(|n| n * far).collect() };
    assert!(tenths(&g).iter().all(|f| g.can_state(*f)), "before");
    g.push(100, 3);
    (0..20).for_each(|_| g.step());
    assert!(g.steps_again(), "it is on its way");
    g.push(130, 5);
    let from = g.f;
    while g.steps_again() {
        g.step();
        assert!(g.f < from + 3_000, "it never comes in: {:?}", g.r.rerun_status());
    }
    println!("two rounds from 100 and 130 were in at {}, {:?}", g.f, g.r.rerun_status().jobs_started);
    let newest: Vec<u64> = (g.f / EVERY - 3..=g.f / EVERY).map(|n| n * EVERY).collect();
    let all = tenths(&g);
    assert!(all.len() >= 2, "{all:?}");
    for _ in 0..60 {
        let gone: Vec<&u64> = all.iter().chain(&newest).filter(|f| !g.can_state(**f)).collect();
        assert!(gone.is_empty(), "at {}: {gone:?} can't be stated any more", g.f);
        g.step();
    }
}

/// (Case 46, `l46-1100g`) Somebody else is five kilometres away. A round goes in, and the next one begins from a state that the first one kept, longer ago than a round keeps every one of its
/// own. What this player did in the very step with which it begins still goes to nobody far away. Red with no word kept of who was near what there: it went to everybody then, all of
/// them stepped everything since that frame again, and what they did in their first step went to everybody in turn.
#[test]
fn what_is_done_where_a_round_begins_goes_to_nobody_far_away() {
    let mut g = Game::new(12);
    let keys = TestKeys::new(43, 2);
    let far = Input::Present {
        centres: Centres::of(pos(5_016.0, 1.0, 16.0), ORDINARY).expect("a place"),
        jumps: false,
        angle: None,
    };
    let far = EntryBuilder::new(&keys, 1).next(Class::Input, Frame(2), Bytes::from(far.encode()));
    g.has(far);
    // Of a box beside this player, at every frame of which a state may be kept.
    let own: BTreeMap<u64, u64> =
        (1..=45).map(|n| (g.add(n * 60, Input::Release { object: oid(103) }), n * 60)).collect();
    let to_far = |g: &mut Game| -> Vec<u64> {
        let to = g.r.acts_to_send().into_iter().filter(|(_, who)| who.contains(&keys.key(1)));
        to.filter_map(|(at, _)| own.get(&at.seq).copied()).collect()
    };
    let round = |g: &mut Game, f: u64| {
        g.push(f, 3);
        (0..20).for_each(|_| g.step());
        assert!(g.steps_again(), "from {f} on: it is on its way");
        let base = g.r.rerun_base();
        let from = g.f;
        while g.steps_again() {
            g.step();
            assert!(g.f < from + 3_000, "it never comes in: {:?}", g.r.rerun_status());
        }
        base
    };
    g.to(2_710);
    assert_eq!(to_far(&mut g), [0_u64; 0], "as it happened");
    let first = round(&mut g, 100);
    assert_eq!(to_far(&mut g), [0_u64; 0], "after the first round, from {first:?} on");
    // Neither one of the newest, of which a round knows everything anyway (eight that are stated), nor one of those that are stated all the same.
    let kept: Vec<u64> = g.r.handed_states().iter().map(|f| f.0).collect();
    let old = |f: &&u64| **f > 100 && **f + 10 * EVERY < g.f && !f.is_multiple_of(THIN * EVERY);
    let begins = *kept.iter().rev().find(old).unwrap_or_else(|| panic!("it tests nothing at {}: {kept:?}", g.f));
    let (now, noted) = (g.f, g.can_state(begins));
    assert_eq!(round(&mut g, begins + 1), Some(Frame(begins)), "it tests nothing: {kept:?}");
    assert_eq!(
        to_far(&mut g),
        [0_u64; 0],
        "after the second one, from {begins} on, begun at {now}; who was near what there was known: {noted}; states {kept:?}"
    );
}

/// Four minutes without anything settling, with something pushed every second. What it takes to keep where things were, with all that a statement says of each frame, stays below 100 MB (@engine-architect).
/// MEASURED on 2026-12-29: 20 MB with 600 boxes and 22 MB with 4,000. Nearly all of it is of frames that had a state once: it went, and what was noted of the frame stays until something settles.
#[test]
#[cfg_attr(debug_assertions, ignore = "four minutes of 4,000 boxes: run it with --release")]
fn what_is_kept_to_state_frames_again_is_little() {
    for boxes in [600, 4_000] {
        let mut g = Game::new(boxes);
        for s in 1..=240 {
            g.push(s * 60 + 30, u128::from(s * 7 % 600));
            g.to((s + 1) * 60);
        }
        let mut frees = |drops: u8| {
            let before = IN_USE.load(Ordering::Relaxed);
            let kept = g.r.notes_kept(drops);
            (kept, before.saturating_sub(IN_USE.load(Ordering::Relaxed)) / 1024)
        };
        let ((kept, left), (_, stated), (after, rest)) = (frees(1), frees(2), frees(3));
        println!(
            "MEASURED {boxes} boxes, 241 s without settling: notes of {} frames, {} whole parts. Of {} frames whose state is gone: {left} KB. Of {} only to be stated: {stated} KB. Of the other {}, with {} parts: {rest} KB",
            kept[0], kept[3], kept[1], kept[2], after[0], after[3]
        );
        assert!(left + stated + rest < 100 << 10, "{boxes} boxes: {left}, {stated} and {rest} KB");
    }
}
