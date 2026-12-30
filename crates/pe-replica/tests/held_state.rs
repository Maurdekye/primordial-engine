//! (Regions; `pe-app`'s `home/apart.rs`) What it costs in memory to hold the last common state while the game goes on: from a parting until the two are one again. In a program of its own: it counts what is
//! allocated.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::{
    DomainId, EntrySource, Frame, HostTime, MemberKey, ObjectId, Offset, Pos, Replica, SignedEntry, SimRate,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::{BlobStore, GENESIS, World};

/// The system's allocator, counting what each thread has.
struct Counting;

thread_local! {
    static HAS: Cell<isize> = const { Cell::new(0) };
}

// SAFETY: every call is the system allocator's own, with the caller's layout; the counter touches no memory it gives.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // Nothing to count on a thread that is ending.
        let _ = HAS.try_with(|n| n.set(n.get() + l.size() as isize));
        // SAFETY: as the caller promised us.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let _ = HAS.try_with(|n| n.set(n.get() - l.size() as isize));
        // SAFETY: as the caller promised us.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A session in which nobody does anything, settled up to this frame.
struct Quiet(Frame);

impl EntrySource for Quiet {
    fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn horizon(&self) -> Option<Frame> {
        Some(self.0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

/// `resting` boxes apart, so high above a floor.
fn boxes(resting: usize, high: f64) -> World {
    let mut w = World::new(1, BlobStore::default());
    let mut put = |n: usize, at: [f64; 3], kind: u32, half: [f32; 3]| {
        let id = ObjectId::from_u128(n as u128 + 1);
        w.create(id, None, MemberKey([1; 32]), GENESIS).expect("an object");
        w.insert(id, Transform::at(Pos::ORIGIN.checked_add(Offset(at)).expect("in range"))).expect("its place");
        let body = RigidBody { kind, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, ..RigidBody::STATIC_DEFAULT };
        w.insert(id, body).expect("its body");
        let shape =
            Collider { kind: shape_kind::BOX, density: 500.0, own_density: 1, size: half, ..Collider::default() };
        w.insert(id, shape).expect("its shape");
    };
    put(0, [0.0, -0.5, 0.0], body_kind::STATIC, [40.0, 0.5, 40.0]);
    for n in 0..resting {
        let (x, z) = ((n % 150) as f64, (n / 150) as f64);
        put(n + 1, [x * 0.5 - 37.0, 0.1 + high, z * 0.5 - 37.0], body_kind::DYNAMIC, [0.1; 3]);
    }
    w
}

/// What a state that is held for `after` frames keeps in memory by itself, in a world of `n` boxes that fall from `high`: what is freed as it is let go. And how long it takes to copy the world and to make its snapshot; its physics is kept already.
fn held(n: usize, high: f64) -> (isize, [Duration; 2]) {
    let clock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };
    let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
    (config.cut_every, config.sig_every, config.on_loop_cap) = (6, 120, 60);
    (config.skip_unsigned_roots, config.check_handed, config.check_kept_view) = (true, false, false);
    let mut live = ReplicaImpl::new(PeWorld::new(boxes(n, high), DomainId(0)), config).expect("a replica");
    live.advance(Frame(10), &mut Quiet(Frame(5)));
    let state = live.state_to_save().expect("a state");
    let timed = |f: &mut dyn FnMut()| {
        let began = std::time::Instant::now();
        f();
        began.elapsed()
    };
    let (mut world, mut snap) = (None, None);
    let took = [
        timed(&mut || world = Some(live.world().world().clone())),
        timed(&mut || snap = Some(live.world().world().snapshot(Frame(5)))),
    ];
    for f in 11..=900 {
        live.advance(Frame(f), &mut Quiet(Frame(f - 5)));
    }
    let before = HAS.get();
    drop((state, world, snap));
    (before - HAS.get(), took)
}

/// A measurement: printed, with the most that is allowed for each box.
#[test]
#[cfg_attr(debug_assertions, ignore = "a measurement: run it with --release")]
fn what_the_last_common_state_costs_while_it_is_held() {
    for (what, high) in [("nothing moved since", 0.0), ("everything moved since", 3.0)] {
        for n in [1_000, 4_000, 10_000] {
            let (bytes, took) = held(n, high);
            println!(
                "{what}: {n} boxes: {:.2} MB, {} bytes each, the world copied and its snapshot made in {took:?}",
                bytes as f64 / 1e6,
                bytes / n as isize
            );
            assert!(bytes < 8_000 * n as isize, "{what}: {n}: {bytes}");
        }
    }
}
