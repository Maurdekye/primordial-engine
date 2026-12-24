//! (Isolation Invariance) What a world at rest asks of the thread that steps it, counted in bytes, since a time depends on
//! the machine. In a program of its own: it counts what is allocated.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, WorldModel};
use pe_seams::{
    DomainId, EntrySource, Frame, Hash, HostTime, MemberKey, ObjectId, Offset, Pos, Replica, SignedEntry, SimRate,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::{BlobStore, GENESIS, World};

/// The system's allocator, counting what each thread asks for.
struct Counting;

thread_local! {
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: every call is the system allocator's own, with the caller's layout; the counter touches no memory it gives.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // Nothing to count on a thread that is ending.
        let _ = ASKED.try_with(|n| n.set(n.get() + l.size()));
        // SAFETY: as the caller promised us.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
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

/// `resting` boxes that lie apart on a floor.
fn boxes(resting: usize) -> World {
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
        put(n + 1, [x * 0.5 - 37.0, 0.1, z * 0.5 - 37.0], body_kind::DYNAMIC, [0.1; 3]);
    }
    w
}

/// What this thread asks for in each tick of a world of `resting` boxes that all lie still, over two signed values.
fn asked_by_tick(resting: usize) -> Vec<usize> {
    let w = boxes(resting);
    let clock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };
    let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
    (config.cut_every, config.sig_every, config.on_loop_cap) = (6, 120, 60);
    (config.skip_unsigned_roots, config.check_handed, config.check_kept_view) = (true, false, false);
    let live = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
    let mut live = live.with_threaded_reruns(None).with_swaps(15).with_sig_thread(None).with_sig_check(false);
    live.advance(Frame(600), &mut Quiet(Frame(590)));
    assert_eq!(live.physics().awake_body_count(), 0, "all at rest");
    let (mut asked, mut signed) = (Vec::new(), 0);
    for f in 601..=1_080 {
        let mut s = Quiet(Frame(f - 10));
        let before = ASKED.get();
        live.advance(Frame(f), &mut s);
        signed += live.sig_points_due(Some(s.0), 8, &s).len();
        // The first of them settle in.
        if f > 800 {
            asked.push(ASKED.get() - before);
        }
        live.finish_sig_roots();
    }
    assert!(signed >= 3 && live.faults() == 0, "{signed} signed");
    asked
}

/// No tick of a world at rest asks for more memory in a larger world, the one that hands a state to the signing thread
/// included. Red with a list of every object copied along with that state's world.
#[test]
#[cfg_attr(debug_assertions, ignore = "debug builds compare whole worlds at each tick; run it with --release")]
fn a_tick_at_rest_asks_for_no_more_in_a_larger_world() {
    let (few, many) = (asked_by_tick(200), asked_by_tick(1_600));
    // Tick by tick: both worlds step the same frames, and a tick that grew could stay below another's size.
    let more = few.iter().zip(&many).map(|(few, many)| many.saturating_sub(*few));
    let (at, most) = more.enumerate().max_by_key(|&(_, more)| more).expect("ticks");
    println!("tick {at}: {} bytes beside 200 boxes, {} beside 1,600", few[at], many[at]);
    assert!(most < 20_000, "tick {at}: {} bytes beside 200 boxes, {} beside 1,600", few[at], many[at]);
}

/// The list of the leaves a write of the physics refreshed names every object after a whole write. Letting it go copies
/// nothing while a clone of the world holds it too. Red with the list handed out as one of the taker's own.
#[test]
fn a_shared_list_of_leaves_is_let_go_without_a_copy() {
    let mut world = PeWorld::new(boxes(1_600), DomainId(0));
    world.write_physics(&[], &Hash([0; 32]).into());
    let other = world.clone();
    let before = ASKED.get();
    let leaves = world.take_cut_leaves().expect("written");
    let asked = ASKED.get() - before;
    assert!(leaves.len() >= 1_600, "{} leaves", leaves.len());
    drop((leaves, other));
    assert!(asked < 1_000, "{asked} bytes asked for");
}
