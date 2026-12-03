//! S7 row 4b, piece 2: restore at an old final cut. First, the measurement its store's spacing comes from: what one
//! kept cut costs on the M1 ball pit (the canonical transfer, plus the world bytes it doesn't share with the previous
//! kept cut, since a world save is copy-on-write), and how long a copy takes to replay one spacing of final entries.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::offloop::{OffLoop, RestoreError};
use pe_replica::vector::Vector;
use pe_replica::world::{WorldModel, apply_order};
use pe_replica::{KeptPolicy, PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutImport, CutRef, DomainId, EntrySource, FinalCut, Finalized, Frame, GroupSel, Hash,
    HostTime, LeafKey, LineId, ObjectId, Pos, Replica, RootError, SignedEntry,
};
use pe_world::components::{Body, body_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

fn keys() -> TestKeys {
    TestKeys::new(9, 4)
}

/// The M1 ball pit with its 200 balls and four members.
fn pit() -> World {
    let keys = keys();
    let s = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: pe_world::preset::BALLS },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    m1_session(&s, BlobStore::default()).expect("the pit")
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    /// The history horizon it gives (P2), and the tail the replica last asked it to keep entries from.
    horizon: Option<Frame>,
    tail: Option<Frame>,
    /// Every tail it was told, in order.
    tails: Vec<Frame>,
    /// The entries S3 voided, with its reason.
    voids: BTreeMap<pe_seams::EntryRef, pe_seams::agree::VoidReason>,
    /// The first frame it keeps (S3 v1.2): 0 unless a test trims.
    kept: Frame,
    /// Below this it has no entries at all, whatever it promised (`keep_from`): a source that broke its promise, as
    /// pe-agree's time cap on kept entries (keep_s) does for a member dark longer than it. 0 unless a test drops.
    gone: Frame,
    /// For the cuts at or above this frame, `entries_for_cut` leaves this entry out though the cut includes it: a
    /// source that broke its promise silently (the C1 backstop's forced row). `None` unless a test sets it.
    hidden: Option<(Frame, pe_seams::EntryRef)>,
    /// A change at or past this frame is dropped, never reported: a driver that withholds changes the live line steps
    /// anyway, as pe-app's coalescer does at or past the replica's frame (the seam allows it). `None` unless a test
    /// sets it, before each advance, to the replica's frame.
    withhold: Option<Frame>,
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
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame < self.gone {
            return None;
        }
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn entries_for_cut(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        let all = self.entries_at(frame)?;
        if frame >= cut.at.frame {
            return Some(all.to_vec());
        }
        let hidden = self.hidden.filter(|(from, _)| cut.at.frame >= *from).map(|(_, e)| e);
        let inc = |e: &&SignedEntry| cut.includes(&e.entry.chain, e.entry.seq) && Some(e.id()) != hidden;
        Some(all.iter().filter(inc).cloned().collect())
    }
    fn kept_from(&self) -> Frame {
        self.kept
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        let withhold = self.withhold;
        self.changed.take().filter(|f| withhold.is_none_or(|w| *f < w))
    }
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
    fn keep_from(&mut self, tail: Frame) {
        self.tail = Some(tail);
        self.tails.push(tail);
    }
    fn void_reason(&self, entry: &pe_seams::EntryRef) -> Option<pe_seams::agree::VoidReason> {
        self.voids.get(entry).copied()
    }
}

/// Every 6 frames (100 ms at 60 Hz) one member, in turn, pushes a ball picked by a fixed LCG: the pit kept in motion.
fn pushes(world: &World, to: u64) -> Source {
    pushes_holding(world, to, None).0
}

/// [`pushes`], holding back the push stamped at `held` (a multiple of 6): it arrives late, when the test adds it.
fn pushes_holding(world: &World, to: u64, held: Option<u64>) -> (Source, Option<SignedEntry>) {
    let balls: Vec<ObjectId> =
        world.store().iter::<Body>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let keys = keys();
    let mut builders: Vec<EntryBuilder> = (0..4).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let mut s = Source::default();
    let mut late = None;
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for (n, f) in (6..to).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        let e = builders[n % 4].next(Class::Input, Frame(f), Bytes::from(input.encode()));
        if held == Some(f) {
            late = Some(e);
        } else {
            s.add(e);
        }
    }
    (s, late)
}

/// The vector of the source's entries stamped below `k`: what a state at `k` that stepped them all holds.
fn vector_below(s: &Source, k: u64) -> Vector {
    let mut v = Vector::default();
    for (&f, es) in s.entries.range(..Frame(k)) {
        v.fold_entries(f, es);
    }
    v
}

/// The bytes of `b`'s store that it doesn't share with `a`'s: every column whose ids or rows sit in another buffer
/// (a copy-on-write column copied since), plus the object list if copied. Row versions and the hash cache are not
/// visible through the store's API and are left out [I: each is about a tenth of its column].
fn unshared(a: &World, b: &World) -> usize {
    let (sa, sb) = (a.store(), b.store());
    let mut n = 0;
    for desc in sb.registry().iter() {
        let (ia, ra) = sa.column_raw(desc.id());
        let (ib, rb) = sb.column_raw(desc.id());
        if ib.as_ptr() != ia.as_ptr() {
            n += std::mem::size_of_val(ib);
        }
        if rb.as_ptr() != ra.as_ptr() {
            n += rb.len();
        }
    }
    n
}

fn total(w: &World) -> usize {
    let s = w.store();
    s.registry().iter().map(|d| s.column_raw(d.id())).map(|(i, r)| std::mem::size_of_val(i) + r.len()).sum()
}

/// The cost of one off-loop copy by world size (a user question, 2026-11-30; run alone, release: `cargo test -p
/// pe-replica --release --locked --test restore -- --ignored --nocapture measure_one_copy`). A ball pit of each size
/// (`PE_COPY_BALLS`, default 500,5000,20000), stepped a second so the balls are awake, then one copy of its present
/// timed (the world's copy-on-write save, the physics transfer serialized and a physics world built from it), with the
/// transfer's bytes and the world bytes the copy shares.
#[test]
#[ignore = "a measurement: run alone, in release"]
fn measure_one_copy_by_world_size() {
    let sizes = std::env::var("PE_COPY_BALLS").unwrap_or_else(|_| "500,5000,20000".into());
    for n in sizes.split(',').map(|x| x.trim().parse::<usize>().expect("a ball count")) {
        let keys = keys();
        let session = Session {
            seed: 11,
            origin: Pos::ORIGIN,
            preset: Preset::BallPit { balls: n },
            line: LINE,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"pe-agree's settings".to_vec(),
            members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
        };
        let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
        // The preset clamps at 500: the rest fall from a grid above the pit, awake.
        for i in 0..n.saturating_sub(pe_world::preset::MAX_BALLS) {
            use pe_world::components::{Shape, shape_kind};
            let id = ObjectId::from_u128(0x7000_0000 + i as u128);
            let (x, z, y) =
                ((i % 100) as f64 * 0.3 - 15.0, ((i / 100) % 100) as f64 * 0.3 - 15.0, 4.0 + (i / 10_000) as f64);
            world.create(id, None, pe_seams::MemberKey([1; 32]), pe_world::GENESIS).expect("a ball");
            world
                .insert(
                    id,
                    pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([x, y, z])).expect("in range")),
                )
                .expect("its transform");
            world.insert(id, Body { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..Body::default() }).expect("a body");
            let shape = Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.1, 0.0, 0.0], ..Shape::default() };
            world.insert(id, shape).expect("a shape");
        }
        let mut s = Source::default();
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        let t = Instant::now();
        live.advance(Frame(60), &mut s);
        let second = t.elapsed();
        let mut builds = Vec::new();
        let mut copy = None;
        for _ in 0..5 {
            let t = Instant::now();
            copy = Some(OffLoop::of_present(&live, None).expect("a copy"));
            builds.push(t.elapsed().as_secs_f64() * 1e3);
        }
        builds.sort_by(f64::total_cmp);
        let transfer = live.physics().save_transfer().expect("a transfer").to_bytes().len();
        let w = live.world().world();
        let c = copy.expect("built").replica().world().world().clone();
        println!(
            "MEASURED {n:>6} balls: copy built in {:.1} ms (median of 5; min {:.1}), transfer {} kB, world {} kB of which the copy shares all but {} kB; 60 frames stepped in {:.0} ms",
            builds[2],
            builds[0],
            transfer / 1024,
            total(w) / 1024,
            unshared(w, &c) / 1024,
            second.as_secs_f64() * 1e3
        );
    }
}

/// Piece 2's spacing measurement (run alone, release: `cargo test -p pe-replica --release --locked --test restore --
/// --ignored --nocapture`). Kept cuts every 10 s over 60 s of the pushed pit: each one's transfer bytes and unshared
/// world bytes, then a copy built at each kept cut and replayed one spacing, timed.
#[test]
#[ignore = "a measurement: run alone, in release"]
fn measure_a_kept_cut_on_the_ball_pit() {
    const P: u64 = 600;
    const TO: u64 = 3600;
    let world = pit();
    let mut s = pushes(&world, TO + P);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let mut prev: Option<World> = None;
    let t0 = Instant::now();
    for f in (P..=TO).step_by(P as usize) {
        live.advance(Frame(f), &mut s);
        let w = live.world().world().clone();
        let transfer = live.physics().save_transfer().expect("a transfer").to_bytes().len();
        let fresh = prev.as_ref().map_or(total(&w), |p| unshared(p, &w));
        println!(
            "MEASURED kept cut at {:>5} ({:>3} s): transfer {:>8} B, world {:>8} B unshared of {:>8} B, objects {}",
            f,
            f / 60,
            transfer,
            fresh,
            total(&w),
            w.store().objects().len()
        );
        prev = Some(w);
    }
    println!("MEASURED live stepping: {} frames in {:.2} s", TO, t0.elapsed().as_secs_f64());
    assert_eq!(live.faults(), 0);
    // A copy at the newest kept cut, replayed one spacing: what a restore costs at worst.
    let copy_t = Instant::now();
    let mut copy = OffLoop::of_present(&live, None).expect("a copy");
    let built = copy_t.elapsed();
    let replay_t = Instant::now();
    while copy.frame().0 < TO + P {
        let entries = s.entries_at(copy.frame()).unwrap_or_default();
        for e in apply_order(entries.iter(), <PeWorld as WorldModel>::phase) {
            copy.apply(e).expect("applied");
        }
        copy.end_frame().expect("stepped");
    }
    println!(
        "MEASURED restore: copy built in {:.1} ms, {} frames replayed in {:.2} s",
        built.as_secs_f64() * 1e3,
        P,
        replay_t.elapsed().as_secs_f64()
    );
    assert_eq!(copy.faults(), 0);
}

/// A cut of the entries stamped below `frame`, at `height`, on the pit's line.
fn cut_at(s: &Source, height: u64, frame: u64) -> Cut {
    let mut heads: BTreeMap<_, ChainHead> = BTreeMap::new();
    for e in s.entries.range(..Frame(frame)).flat_map(|(_, es)| es) {
        let h = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    Cut { at: CutRef { line: LINE, height, frame: Frame(frame) }, heads: heads.into_values().collect() }
}

/// A small pushed pit whose cuts go final every 8 frames to `to`, keeping a cut every 16 frames within `window`.
fn finalized_pit(to: u64, window: u64) -> (ReplicaImpl<PeWorld>, Source, BTreeMap<u64, Hash>) {
    let (live, s, roots, _) = finalized_pit_holding(to, window, None);
    (live, s, roots)
}

/// [`finalized_pit`], with the push stamped at `held` held back ([`pushes_holding`]).
fn finalized_pit_holding(
    to: u64,
    window: u64,
    held: Option<u64>,
) -> (ReplicaImpl<PeWorld>, Source, BTreeMap<u64, Hash>, Option<SignedEntry>) {
    let keys = keys();
    let s = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 24 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    let world = m1_session(&s, BlobStore::default()).expect("the pit");
    let (mut s, late) = pushes_holding(&world, to + 16, held);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every: 16, window, max_bytes: usize::MAX };
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let mut roots = BTreeMap::new();
    for (height, f) in (K..=to).step_by(K as usize).enumerate() {
        live.advance(Frame(f), &mut s);
        let cut = cut_at(&s, height as u64 + 1, f);
        let root = live.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
        roots.insert(f, root);
    }
    assert_eq!(live.faults(), 0);
    (live, s, roots, late)
}

/// v0.1.3 part (1), P1 (design note 2.1): each kept final cut's state has the vector of the entries stamped below its
/// frame, and so does the live state after the votes' re-steps, which put the live vector back. A push held back to
/// 48 arrives after the floor passed it: every kept state above 48 then lacks it, so it is no base for the set as it
/// is now and its hint says so, while it stays the base for the set without the push. Those below 48 hold everything.
/// A copy restored at a kept cut steps on with the vector of what it applies.
#[test]
fn each_kept_state_has_its_vector_and_a_late_change_invalidates_those_above_it() {
    let (mut live, mut s, _, late) = finalized_pit_holding(112, 10_000, Some(48));
    let kept = live.kept_cuts();
    assert_eq!(kept, [8, 24, 40, 56, 72, 88, 104].map(Frame));
    for &k in &kept {
        let want = vector_below(&s, k.0);
        assert_eq!(live.kept_vector(k), Some((&want, true)), "the kept state at {k:?}");
        assert!(live.valid_base(k, &want));
    }
    assert_eq!(live.vector(), &vector_below(&s, 112), "the live state at 112, after the votes' re-steps");
    let late = late.expect("held back");
    let a = late.entry.chain;
    let behind = live.kept_vector(Frame(88)).and_then(|(v, _)| v.chain(&a).copied()).expect("a's chain");
    s.add(late);
    live.advance(Frame(112), &mut s);
    for &k in &kept {
        let (vector, valid) = live.kept_vector(k).expect("still kept");
        let now = vector_below(&s, k.0);
        assert_eq!(valid, k.0 <= 48, "the state at {k:?} holds everything only below the change");
        assert_eq!(live.valid_base(k, &now), k.0 <= 48, "a base for the present set at {k:?}");
        if k.0 > 48 {
            assert_ne!(vector, &now, "the state at {k:?} lacks the late push");
            assert!(live.valid_base(k, &vector.clone()), "still the base for the set without it at {k:?}");
        }
    }
    let (copy, from) = live.restore_final(Frame(64), None).expect("kept");
    assert_eq!((from, copy.replica().vector()), (Frame(56), live.kept_vector(Frame(56)).expect("kept").0));
    let mut copy = copy;
    while copy.frame() < Frame(64) {
        for e in apply_order(s.entries_at(copy.frame()).unwrap_or_default().iter(), <PeWorld as WorldModel>::phase) {
            copy.apply(e).expect("applied");
        }
        copy.end_frame().expect("stepped");
    }
    let mut want = live.kept_vector(Frame(56)).expect("kept").0.clone();
    for f in 56..64 {
        want.fold_entries(Frame(f), s.entries_at(Frame(f)).unwrap_or_default());
    }
    assert_eq!(copy.replica().vector(), &want, "the copy's vector after stepping 56 to 64");
    // The late push sits in a's chain below entries the kept state at 88 already has: its count says one is missing.
    assert!(behind.count < behind.seq, "a hole in a's chain at 88: {behind:?}");
}

/// The 24-ball pushed pit, and a replica over it keeping a cut every `every` frames within `window`, its source giving
/// the history horizon `horizon` (P2), with the push stamped at `held` held back.
fn small_pit(
    to: u64,
    every: u64,
    window: u64,
    horizon: Option<u64>,
    held: Option<u64>,
) -> (ReplicaImpl<PeWorld>, Source, Option<SignedEntry>) {
    small_pit_signing(to, every, window, horizon, held, 120)
}

/// [`small_pit`], with frame signatures every `sig_every` frames (M2 F1).
fn small_pit_signing(
    to: u64,
    every: u64,
    window: u64,
    horizon: Option<u64>,
    held: Option<u64>,
    sig_every: u64,
) -> (ReplicaImpl<PeWorld>, Source, Option<SignedEntry>) {
    let keys = keys();
    let session = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 24 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    let world = m1_session(&session, BlobStore::default()).expect("the pit");
    let (mut s, late) = pushes_holding(&world, to + 16, held);
    s.horizon = horizon.map(Frame);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every, window, max_bytes: usize::MAX };
    config.sig_every = sig_every;
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    (live, s, late)
}

/// One cut's advance as [`drive`] records it: the frame, the rollback and change it reported, my root at the cut, and
/// the view's frame.
type Step = (u64, Option<Frame>, Option<Frame>, Hash, Frame);

/// Step `live` to `to` a cut at a time, two frames short of each cut first, voting at each cut, and finalizing each
/// cut `lag` cuts later when `lag` is given; `late` is added between the two advances to its cut's frame.
fn drive(
    live: &mut ReplicaImpl<PeWorld>,
    s: &mut Source,
    to: u64,
    lag: Option<usize>,
    mut late: Option<(u64, SignedEntry)>,
) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut voted = std::collections::VecDeque::new();
    for (height, f) in (K..=to).step_by(K as usize).enumerate() {
        let first = live.advance(Frame(f - 2), s);
        if late.as_ref().is_some_and(|(at, _)| *at == f) {
            s.add(late.take().expect("checked").1);
        }
        let out = live.advance(Frame(f), s);
        steps.push((f - 2, first.rolled_back_to, first.changed_from, Hash([0; 32]), live.view().frame));
        let cut = cut_at(s, height as u64 + 1, f);
        let root = live.root_at_cut(&cut, s).expect("a root");
        steps.push((f, out.rolled_back_to, out.changed_from, root, live.view().frame));
        let Some(lag) = lag else { continue };
        voted.push_back(FinalCut { cut, root, voters: vec![] });
        if voted.len() > lag {
            let fc = voted.pop_front().expect("one");
            assert_eq!(live.finalize(&fc, s), Finalized::Agreed);
        }
    }
    steps
}

/// v0.1.3 part (1), P2 changes no root, view or rollback (@fable-reviewer, @engine-architect): the pushed pit,
/// finalized every 8 frames, with a push stamped at 60 arriving at frame 62 (above the floor at 56, below the frame),
/// gives the same advances,
/// roots, views, faults and live vector with the horizon at 0 (all history below the floor kept) as with none.
#[test]
fn keeping_history_below_the_floor_changes_no_root_view_or_rollback() {
    let run = |horizon| {
        let (mut live, mut s, late) = small_pit(200, 16, 10_000, horizon, Some(60));
        let steps = drive(&mut live, &mut s, 200, Some(0), late.map(|e| (64, e)));
        (steps, live.faults(), live.vector().clone(), live.kept_cuts())
    };
    let (none, some) = (run(None), run(Some(0)));
    assert!(none.0.iter().any(|s| s.1.is_some()), "the late push rolls back");
    assert_eq!(none, some);
}

/// P2: with the horizon at 0, the ring keeps a log-thinned tail of keyframes below the floor, down to frame 0, and the
/// source is told to keep entries from there. A push stamped at 300 that arrives once the floor is at 400 is today's
/// protocol fault (counted, no rollback below the floor: the tail is for P3's re-run only, @engine-architect), and the
/// tail above 300 goes.
#[test]
fn with_a_horizon_below_the_floor_the_ring_keeps_a_thinned_tail_no_rollback_reaches() {
    let (mut live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(300));
    drive(&mut live, &mut s, 400, Some(0), None);
    let floor = live.floor_frame();
    assert_eq!(floor, Frame(400));
    let tail: Vec<Frame> = live.ring_frames().into_iter().filter(|f| *f < floor).collect();
    assert_eq!(tail.first(), Some(&Frame(0)), "down to the first state: {tail:?}");
    assert!(tail.len() > 3 && tail.len() < 24, "log-thinned: {tail:?}");
    assert_eq!(s.tail, Some(Frame(0)), "the source keeps entries from the tail");
    let faults = live.faults();
    s.add(late.expect("held back"));
    let out = live.advance(Frame(400), &mut s);
    assert_eq!(live.faults(), faults + 1, "below the floor, still a protocol fault");
    assert!(out.rolled_back_to.is_none_or(|k| k >= floor), "no rollback below the floor: {out:?}");
    let left: Vec<Frame> = live.ring_frames().into_iter().filter(|f| *f < floor).collect();
    assert!(left.iter().all(|f| f.0 <= 300), "the tail above 300 went: {left:?}");
}

/// P2: in a finality stall, the keyframes the ring's trim lets go become derived states, at most one per kept slot of
/// 16 frames, each with the vector of what was stepped below it. A push stamped at 300 then arriving late drops those
/// above 300, and the re-step's own come back: every derived state is a base for the set as it is.
#[test]
fn in_a_stall_the_trim_keeps_derived_states_and_a_late_push_drops_those_above_it() {
    let (mut live, mut s, late) = small_pit(600, 16, 10_000, Some(0), Some(300));
    drive(&mut live, &mut s, 600, None, None);
    let derived = live.derived_states();
    assert!(derived.len() >= 10, "{derived:?}");
    assert!(derived.windows(2).all(|w| w[0].0 / 16 != w[1].0 / 16), "one per slot: {derived:?}");
    for &k in &derived {
        assert!(live.valid_base(k, &vector_below(&s, k.0)), "the derived state at {k:?}");
    }
    s.add(late.expect("held back"));
    let mut without_rows = false;
    for _ in 0..100 {
        let done = live.advance(Frame(600), &mut s).caught_up;
        without_rows |= !live.ring_without_rows().is_empty();
        if done {
            break;
        }
    }
    // The re-step after the late push leaves cut frames' rows to the votes (E3), and no such keyframe becomes a derived
    // state: its row source may be gone by a re-run (@fable-reviewer, @engine-architect's M2).
    assert!(without_rows, "the re-step left some grid frame's rows unwritten");
    assert_eq!(live.derived_without_rows(), 0);
    let after = live.derived_states();
    assert!(after.iter().any(|k| k.0 <= 300), "those at or below 300 stay: {after:?}");
    for &k in &after {
        assert!(live.valid_base(k, &vector_below(&s, k.0)), "the derived state at {k:?} after the late push");
    }
    assert_eq!(live.faults(), 0);
}

/// P2: after a stall leaves derived states, finality returns, the first cut final at 24 and the rest each 8 frames on,
/// with the horizon at 36. Certified states land in the derived states' slots, which never takes the tail's state, so
/// the tail told to the source never goes back (@engine-architect's M3), and a state at or below 36 stays a base.
#[test]
fn the_tail_told_to_the_source_never_goes_back_as_finality_returns() {
    let (mut live, mut s, _) = small_pit(200, 16, 10_000, Some(36), None);
    drive(&mut live, &mut s, 200, None, None);
    assert!(!live.derived_states().is_empty());
    for (height, f) in (24..=192).step_by(K as usize).enumerate() {
        let cut = cut_at(&s, height as u64 + 3, f);
        let root = live.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
        live.advance(Frame(200), &mut s);
    }
    assert!(s.tails.windows(2).all(|w| w[0] <= w[1]), "the tails: {:?}", s.tails);
    assert!((0..=36).any(|k| live.valid_base(Frame(k), &vector_below(&s, k))), "a base at or below the horizon");
    assert_eq!(live.horizon_seen(), (Some(Frame(36)), 0, 0));
    assert_eq!(live.faults(), 0);
}

/// P2: the kept state at or below the horizon outlives the window (@fable-reviewer): with the horizon pinned at 8 and
/// a 64-frame window, the cut kept at 8 stays while the others go, and it stays a base. A lower horizon is counted and
/// never lowers the one kept (@engine-architect).
#[test]
fn the_state_at_or_below_the_horizon_outlives_the_window_and_regressions_are_counted() {
    let (mut live, mut s, _) = small_pit(400, 16, 64, Some(8), None);
    drive(&mut live, &mut s, 400, Some(0), None);
    let kept = live.kept_cuts();
    assert_eq!(kept.first(), Some(&Frame(8)), "the cut at the horizon stays past the window: {kept:?}");
    assert!(kept[1..].iter().all(|f| f.0 >= 400 - 64), "{kept:?}");
    assert!(live.valid_base(Frame(8), &vector_below(&s, 8)));
    s.horizon = Some(Frame(4));
    live.advance(Frame(400), &mut s);
    assert_eq!(live.horizon_seen(), (Some(Frame(8)), 1, 0));
}

/// v0.1.3 part (1), P3: with re-runs on and the horizon at 0, a push stamped at 60 that arrives once the floor is at 160
/// starts a job instead of counting a protocol fault. The job's copy reaches the present with the state of a replica
/// that held the push from the start: the same vector and the same root at the newest cut frame it reached.
#[test]
fn a_late_push_below_the_floor_is_re_run_to_the_oracle_s_state() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    assert_eq!(live.floor_frame(), Frame(160));
    // The base is the newest state at or below 60 (a ring tail key, a kept cut or the first state).
    let newest = (live.ring_frames().into_iter().chain(live.kept_cuts()).chain(live.derived_states()))
        .filter(|f| f.0 <= 60)
        .max()
        .expect("a state at or below 60");
    let faults = live.faults();
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let done = live.last_rerun().cloned().expect("the job reached the present");
    let counts = live.reruns();
    assert_eq!((counts.started, counts.done, counts.failed, counts.no_base), (1, 1, 0, 0), "{counts:?}");
    assert_eq!(done.base, newest, "the newest valid base at or below the push: {done:?}");
    assert_eq!(live.faults(), faults, "a re-run, not a protocol fault");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(done.frame, &mut all);
    assert_eq!(&done.vector, oracle.vector(), "the copy holds what the oracle stepped");
    let (at, root) = done.root.expect("a cut frame reached");
    assert_eq!(oracle.grid_root(at), Some(root), "the root at {at:?}");
}

/// The pushed pit with member `m`'s pushes from frame `from` on held back: a backlog that arrives late, in order.
fn backlog_pit(to: u64, m: usize, from: u64) -> (ReplicaImpl<PeWorld>, Source, Vec<SignedEntry>, World) {
    let (live, mut all, _) = small_pit(to, 16, 10_000, Some(0), None);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let mut held = Vec::new();
    for (f, es) in std::mem::take(&mut all.entries) {
        for e in es {
            let author = (0..4).position(|i| keys().key(i) == e.entry.author).expect("a member");
            if author == m && f.0 >= from {
                held.push(e);
            } else {
                s.add(e);
            }
        }
    }
    let world = live.world().world().clone();
    (live, s, held, world)
}

/// P3 step 3 (engine-architect, fable): while a backlog stamped below the floor is re-run, a cut proposed before it
/// arrived (its set lacks the backlog, as the live line does) gets the live line's root; a cut holding the backlog is
/// `Pending` until the job's copy reaches its frame, then gets the copy's root, which is the oracle's; and its
/// finalize waits for the swap (P4), counting no fault.
#[test]
fn a_covered_cut_is_rooted_by_the_line_whose_vector_it_has() {
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    live.advance(Frame(170), &mut s);
    let before = cut_at(&s, 21, 168);
    let live_root = live.grid_root(Frame(168)).expect("the live root");
    for e in &backlog {
        s.add(e.clone());
    }
    live.advance(Frame(172), &mut s);
    assert_eq!(live.reruns().started, 1);
    assert_eq!(live.root_at_cut(&before, &mut s), Ok(live_root), "the cut without the backlog: the live line's");
    // At a frame with no ring key (M2): a cut without the backlog at 172 is the live line's at once.
    live.advance(Frame(176), &mut s);
    let between = cut_at(&s, 99, 172);
    let between = Cut { heads: before.heads.clone(), ..between };
    assert!(live.root_at_cut(&between, &mut s).is_ok(), "the live line's, without Pending");
    let after = cut_at(&s, 22, 176);
    assert_eq!(live.root_at_cut(&after, &mut s), Err(RootError::Pending), "the copy hasn't reached 176");
    let faults = live.faults();
    let mut present = 172;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let root = live.root_at_cut(&after, &mut s).expect("the copy's root");
    assert_eq!(Some(root), oracle.grid_root(Frame(176)), "the copy's root is the oracle's");
    let fc = FinalCut { cut: after, root, voters: vec![] };
    assert_eq!(live.finalize(&fc, &mut s), Finalized::NotReady, "final only once P4 swaps the copy in");
    assert_eq!(live.faults(), faults);
}

/// P6 (the user's never-rewind rule): a second late push below the running job's base doesn't rewind or replace it.
/// The job runs on to the present, and then one follow-up job starts from a base at or below the new push, and
/// reaches the oracle's state.
#[test]
fn a_late_push_below_the_running_job_s_base_waits_for_one_follow_up() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(120));
    let mut live = live.with_reruns();
    let early = s.entries.remove(&Frame(60)).expect("a push at 60");
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    live.advance(Frame(162), &mut s);
    assert_eq!(live.reruns().started, 1);
    for e in early {
        s.add(e);
    }
    let mut present = 162;
    while live.reruns().done < 2 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.missed, counts.restarts, counts.done), (2, 0, 0, 2), "{counts:?}");
    let done = live.last_rerun().cloned().expect("the follow-up reached the present");
    assert!(done.base <= Frame(60), "{done:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(done.frame, &mut all);
    assert_eq!(&done.vector, oracle.vector());
}

/// P3 step 4: the same re-run on a thread of its own: the copy is built and stepped there, the live thread only feeds
/// and reads, and the result is the oracle's. Dropping the replica mid-job stops and joins the thread.
#[test]
fn a_threaded_re_run_reaches_the_oracle_s_state_and_stops_with_its_replica() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_threaded_reruns(None);
    drive(&mut live, &mut s, 160, Some(0), None);
    let faults = live.faults();
    s.add(late.expect("held back"));
    let mut present = 160;
    for _ in 0..2_000 {
        if live.last_rerun().is_some() {
            break;
        }
        present = (present + 1).min(400);
        live.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(2));
    }
    let done = live.last_rerun().cloned().expect("the threaded job reached the present");
    assert_eq!((live.reruns().started, live.reruns().failed), (1, 0));
    assert_eq!(live.faults(), faults);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(done.frame, &mut all);
    assert_eq!(&done.vector, oracle.vector());
    let (at, root) = done.root.expect("a cut frame reached");
    assert_eq!(oracle.grid_root(at), Some(root));
    // Another late push, and the replica dropped while its job runs: the thread stops and is joined.
    let (live2, mut s2, late2) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live2 = live2.with_threaded_reruns(None);
    drive(&mut live2, &mut s2, 160, Some(0), None);
    s2.add(late2.expect("held back"));
    live2.advance(Frame(161), &mut s2);
    assert_eq!(live2.reruns().started, 1);
    drop(live2);
}

/// What a view carries below its final frame other than change records (P4 item 5: none, a swap included): effects,
/// their retractions, hits and activation records, by frame.
fn below_final(view: &pe_seams::FrameView) -> Vec<Frame> {
    let Some(fin) = view.final_frame else { return Vec::new() };
    let frames = (view.effects.iter().map(|e| e.key.frame))
        .chain(view.retracted.iter().map(|k| k.frame))
        .chain(view.hits.iter().map(|h| h.frame))
        .chain(view.activations.iter().map(|a| a.frame));
    frames.filter(|f| *f < fin).collect()
}

/// P4 step 2: with swaps on (a window of 15 frames), the job's copy is swapped into the live replica near the present,
/// and from then on the live line is the oracle's: the same vector at the present and the same root at the next cut
/// frames. The swap is no rollback below its frame, and the live re-step after it is at most the window plus one.
#[test]
fn a_swap_installs_the_copy_and_the_live_line_is_the_oracle_s() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let faults = live.faults();
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        assert_eq!(below_final(&live.view()), [], "nothing below the final frame at {present}");
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    let t = live.rerun_floor().expect("a swap frame");
    assert!(present - t.0 <= 15 + 2, "within the window: T {t:?}, present {present}");
    let out = live.advance(Frame(present + 2), &mut s);
    assert_eq!(below_final(&live.view()), [], "item 5: the swap publishes nothing below the final frame");
    assert!(out.rolled_back_to.is_none_or(|k| k >= t), "never below T: {out:?}");
    assert!(out.resimulated <= 15 + 4, "the live re-step after the swap: {out:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the late push");
    // The swap installed the copy's record of the late push: applied, never dropped (pe-api must not re-send it).
    let late_id = all.entries[&Frame(60)][0].id();
    assert!(
        matches!(live.outcome(&late_id), Some((Frame(60), pe_seams::Outcome::Applied { .. }))),
        "the late push is applied: {:?}",
        live.outcome(&late_id)
    );
    // Step 3 (C1, C2): a cut holding the push at or above T is re-stepped from T's held state; one below T is the
    // copy's root there; both are the oracle's. A cut without the push at or above T is Pending.
    let above = Frame(t.0 + 8);
    let c_above = cut_at(&s, above.0 / 8, above.0);
    assert_eq!(live.root_at_cut(&c_above, &mut s).ok(), oracle.grid_root(above), "the cut above T");
    let below = Frame(t.0 - 8);
    let c_below = cut_at(&s, below.0 / 8 + 1000, below.0);
    assert_eq!(live.root_at_cut(&c_below, &mut s).ok(), oracle.grid_root(below), "the cut below T, from the copy");
    // Step 4: both go final. Below T the floor moves without a state; at or above T it moves as usual and the swap's
    // state clears. The late push reads applied, never dropped (pe-api must not re-send it).
    let r_below = live.root_at_cut(&c_below, &mut s).expect("a root");
    assert_eq!(live.finalize(&FinalCut { cut: c_below, root: r_below, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!((live.floor_frame(), live.rerun_floor()), (below, Some(t)));
    let r_above = live.root_at_cut(&c_above, &mut s).expect("a root");
    live.advance(Frame(above.0 + 2), &mut s);
    assert_eq!(live.finalize(&FinalCut { cut: c_above, root: r_above, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!((live.floor_frame(), live.rerun_floor()), (above, None));

    let next = (present + 2) / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the live root at {next}");
    assert_eq!(live.faults(), faults);
}

/// P2-1's red in pe-app (2026-12-01), at the replica: a late push and the horizon its own arrival raised come in one
/// advance, the horizon far past the push. The replica reads the change before it moves the horizon, so its tail
/// stays at or below the push, and the push is re-run, not counted as a change below the tail; the job reads every
/// frame it needs (none fails as not kept). The live line ends the oracle's.
/// Before the fix the tail went past the push at once, and the push was a fault, never re-run.
#[test]
fn a_late_push_and_the_horizon_its_arrival_raised_in_one_advance_are_re_run() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(59), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let faults = live.faults();
    assert!(s.tail.is_some_and(|t| t <= Frame(59)), "the tail before: {:?}", s.tail);
    s.add(late.expect("held back"));
    s.horizon = Some(Frame(150));
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if present == 162 {
            assert!(s.tail.is_some_and(|t| t <= Frame(60)), "the tail as the push comes: {:?}", s.tail);
        }
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.swaps, counts.no_base, counts.failed), (1, 1, 0, 0), "{counts:?}");
    assert_eq!(live.faults(), faults, "the push isn't a change below the tail");
    present += 2;
    live.advance(Frame(present), &mut s);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the late push");
}

/// P2-1's red in pe-app (2026-12-01), the freeze at 204, at the replica: a swap whose T is the floor (pe-app's floor
/// runs within the swap window of the present) makes the ring's key at the floor the installed state's, with the
/// copy's vector, so the live and held vectors there are equal and the cut's heads read as both lines'. Before the
/// fix that took the live line's path, which at or above T is `Pending` (no line without the late push runs there),
/// for good: no cut went final again. Now such a cut is rooted from T's held state (C1), and every cut from the floor
/// to well past T goes final, each with the oracle's root.
#[test]
fn after_a_swap_a_cut_at_or_above_t_goes_final() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    // The present waits at the floor until the job reaches it, so the swap's T is the floor: the ring's key there is
    // then the installed state's, with the copy's vector, the same as the fold's (as in pe-app, whose floor runs
    // within the swap window of the present).
    let mut present = 160;
    for _ in 0..200 {
        if live.reruns().swaps > 0 {
            break;
        }
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("a swap frame");
    assert_eq!(t, live.floor_frame(), "the swap at the floor");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    // Finalize every cut from the floor on, one at a time, up to well past T: each is rooted and agreed.
    let mut height = 1000;
    let mut g = live.floor_frame().0 + K;
    while g <= t.0 + 4 * K {
        // At least one advance after each finalize, as each tick has: a final cut at or above T re-bases the live line
        // on the floor, which the next advance steps back up to the present.
        loop {
            present += 2;
            live.advance(Frame(present), &mut s);
            if present >= g + 2 {
                break;
            }
        }
        oracle.advance(Frame(present), &mut all);
        height += 1;
        let cut = cut_at(&s, height, g);
        let root = live.root_at_cut(&cut, &mut s);
        assert_eq!(root.ok(), oracle.grid_root(Frame(g)), "my root at {g} (T {t:?}): {root:?}");
        let fc = FinalCut { cut, root: root.expect("a root"), voters: vec![] };
        assert_eq!(live.finalize(&fc, &mut s), Finalized::Agreed, "the cut at {g} (T {t:?}) goes final");
        g += K;
    }
    assert_eq!(live.floor_frame(), Frame(g - K));
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the late push");
}

/// P2-1's red in pe-app (2026-12-01), the dark member stuck at 156, at the replica: a late push arrives after the
/// source has lost frames its re-run needs (pe-agree's keep_s cap, a member dark longer than it). The re-run can't
/// start, and the cuts that hold the push go to rung 2 (`Damaged`), rather than waiting for good. An import would end
/// the repair.
#[test]
fn a_re_run_that_can_t_start_sends_the_cuts_holding_the_push_to_repair() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.gone = Frame(120);
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.reruns().no_base == 0 && present < 240 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.no_base), (0, 1), "{counts:?}");
    present += 8;
    live.advance(Frame(present), &mut s);
    let g = (present - 2) / K * K;
    let cut = cut_at(&s, 1000, g);
    assert_eq!(live.root_at_cut(&cut, &mut s), Err(RootError::Damaged), "the cut at {g} holds the push");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let root = oracle.grid_root(Frame(g)).expect("the oracle's root");
    assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Damaged, "to rung 2");
}

/// P4 item 0 (@engine-architect): the author's own push, stamped at 60, is stepped on time; the final
/// cut at 64 leaves it out (its chain's head there is older), and a later cut includes it. With swaps on it is never
/// `Dropped` (pe-api would re-send it): held over, re-run once a cut includes it, and swapped in applied; the live line
/// is then the oracle's.
#[test]
fn the_author_s_push_a_final_cut_left_out_is_held_over_and_applied_never_dropped() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 56, Some(0), None);
    let c64 = cut_at(&s, 8, 64);
    let push = late.expect("held back");
    let id = push.id();
    s.add(push);
    let mut changes = Vec::new();
    let mut read = |live: &ReplicaImpl<PeWorld>| {
        changes.extend(live.view().changes.iter().filter(|c| c.entry == id).map(|c| (c.outcome.clone(), c.corrected)));
    };
    live.advance(Frame(64), &mut s);
    read(&live);
    assert!(matches!(live.outcome(&id), Some((Frame(60), pe_seams::Outcome::Applied { .. }))), "stepped on time");
    let r64 = live.root_at_cut(&c64, &mut s).expect("a root without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    let faults = live.faults();
    // The cuts from 72 up hold the push (its chain's next entry is at 84).
    let mut present = 64;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        read(&live);
        if present % 8 == 0 && present >= 72 {
            let _ = live.root_at_cut(&cut_at(&s, present / 8, present), &mut s);
        }
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    live.advance(Frame(present + 2), &mut s);
    read(&live);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the push again");
    assert!(!changes.iter().any(|o| matches!(o.0, pe_seams::Outcome::Dropped { .. })), "never dropped: {changes:?}");
    // S5 v1.13: its frame, 60, was below the final frame views carried (64): the swap's record is a correction.
    assert!(matches!(changes.last(), Some((pe_seams::Outcome::Applied { .. }, true))), "applied last: {changes:?}");
    assert!(!changes[0].1, "the first, live, record is no correction");
    assert_eq!(live.faults(), faults);
}

/// P4 item 0: a held-over push that S3 then voids reads `Dropped` with S3's reason, at the next final cut, and no
/// job starts for it.
#[test]
fn a_held_over_push_s3_voids_reads_dropped_with_its_reason() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 56, Some(0), None);
    let (c64, c72) = (cut_at(&s, 8, 64), cut_at(&s, 9, 72));
    let push = late.expect("held back");
    let id = push.id();
    s.add(push);
    live.advance(Frame(64), &mut s);
    let r64 = live.root_at_cut(&c64, &mut s).expect("a root without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    live.advance(Frame(72), &mut s);
    let held: Vec<_> = live.view().changes.iter().filter(|c| c.entry == id).map(|c| c.outcome.clone()).collect();
    assert!(held.is_empty(), "held over, no record yet: {held:?}");
    s.voids.insert(id, pe_seams::agree::VoidReason::BackStamped);
    let r72 = live.root_at_cut(&c72, &mut s).expect("a root without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c72, root: r72, voters: vec![] }, &mut s), Finalized::Agreed);
    live.advance(Frame(74), &mut s);
    let told: Vec<_> = live.view().changes.iter().filter(|c| c.entry == id).map(|c| c.outcome.clone()).collect();
    assert_eq!(told, [pe_seams::Outcome::Dropped { reason: pe_seams::agree::VoidReason::BackStamped }]);
    assert_eq!(live.reruns().started, 0);
}

/// P4: after the swap at T, a cut below T that holds the late push goes final with another root (a quorum this
/// replica disagrees with). `Cv` stayed at the last agreed cut whose state is held, at 160, and its state lacks the
/// push, stamped at 60; the copy's states below T are gone. So no replay from `Cv` gives the cut's root: rung 1
/// refuses (`NotKept`) before restoring anything, the live state is unchanged, and the ladder goes on to rung 2.
/// (Replaying from `Cv` anyway gave the line without the push, a wrong root, before this refusal.)
#[test]
fn rung_1_at_a_cut_holding_a_late_entry_below_cv_is_refused_for_rung_2() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("a swap frame");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    let below = Frame(t.0 - 8);
    assert!(below.0 > 160, "between the floor and T");
    let c_below = cut_at(&s, below.0 / 8 + 1000, below.0);
    let bogus = Hash([7; 32]);
    let verdict = live.finalize(&FinalCut { cut: c_below.clone(), root: bogus, voters: vec![] }, &mut s);
    assert_eq!(verdict, Finalized::Diverged { mine: oracle.grid_root(below).expect("the oracle's") });
    let (vector, frame) = (live.vector().clone(), live.view().frame);
    assert_eq!(live.replay_to(&c_below, &mut s), Err(RootError::NotKept), "Cv's state lacks the late push");
    assert_eq!((live.vector(), live.view().frame), (&vector, frame), "the live state is unchanged");
    // At or above T too: Cv is the same.
    let above = Frame(t.0 + 8);
    live.advance(Frame(above.0 + 2), &mut s);
    let c_above = cut_at(&s, above.0 / 8, above.0);
    assert_eq!(live.replay_to(&c_above, &mut s), Err(RootError::NotKept));
}

/// The donor's whole state at `cut`, as rung 2 fetches it (peworld.rs's `full_import`): no object is created or
/// removed in the pit.
fn full_import(donor: &mut ReplicaImpl<PeWorld>, s: &mut Source, cut: &Cut) -> CutImport {
    let root = donor.root_at_cut(cut, s).expect("the donor's root");
    let mut keys: Vec<LeafKey> =
        donor.world().world().store().objects().iter().map(|&id| LeafKey::Object(id)).collect();
    keys.extend((0..pe_world::tree::table::COUNT as u8).map(LeafKey::Table));
    keys.push(LeafKey::Config);
    let records = donor.tree(&root).expect("held").export(&keys);
    CutImport {
        blobs: vec![],
        cut: cut.clone(),
        target_root: root,
        records,
        absent: Vec::new(),
        physics: donor.physics_image(&root),
    }
}

/// P4 C3: a swap whose installed state doesn't have the copy's root is refused. The backup goes back, so the live line
/// is the one without the late push, unchanged; one fault is counted, and no new job starts (it would repeat it). The
/// cuts holding the push are the live line's again (@engine-architect's M1): its root there isn't the others', so such
/// a cut goes final as `Diverged`; rung 1 refuses, as `Cv`'s state lacks the push; and rung 2's import at the cut
/// takes this replica's floor past it, with the others' root.
#[test]
fn a_swap_whose_installed_root_isn_t_the_copy_s_is_refused_and_the_live_line_is_unchanged() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_wrong_swap_roots(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let faults = live.faults();
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.reruns().install_failed == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    for _ in 0..10 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.swaps, counts.install_failed, counts.failed), (1, 0, 1, 0), "{counts:?}");
    assert_eq!(live.faults(), faults + 1, "the refusal is a fault");
    assert_eq!(live.rerun_floor(), None);
    let (mut without, mut s2, _) = small_pit(400, 16, 10_000, None, Some(60));
    without.advance(Frame(present), &mut s2);
    assert_eq!(live.vector(), without.vector(), "the live line is the one without the late push");
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), without.grid_root(Frame(next)), "and so is its root at {next}");
    // M1: the ladder takes the floor past a cut holding the push.
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let f = 168;
    let c = cut_at(&s, 5000, f);
    let theirs = oracle.root_at_cut(&c, &mut all).expect("the others' root");
    assert_ne!(live.root_at_cut(&c, &mut s).ok(), Some(theirs), "mine lacks the push");
    let verdict = live.finalize(&FinalCut { cut: c.clone(), root: theirs, voters: vec![] }, &mut s);
    assert!(matches!(verdict, Finalized::Diverged { .. }), "{verdict:?}");
    assert_eq!(live.replay_to(&c, &mut s), Err(RootError::NotKept), "rung 1: Cv's state lacks the push");
    let import = full_import(&mut oracle, &mut all, &c);
    assert_eq!(live.import_at_cut(&GroupSel::Domain, import, &mut s), Ok(theirs), "rung 2");
    assert_eq!(live.finalize(&FinalCut { cut: c, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(live.floor_frame(), Frame(f));
    present += 8;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the others' line from there, at {next}");
}

/// P4: finality close to the present (the floor at 160, the push stamped at 150, a swap window of 15): the job parks
/// at a grid frame at or above the floor, so its first swap installs. Parked within the window alone, at 152, it was
/// stale (below the floor), and every new job parked there again while finality kept up.
#[test]
fn the_job_parks_at_or_above_the_floor_when_finality_is_near_the_present() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(150));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.swaps, counts.install_failed), (1, 1, 0), "{counts:?}");
    assert!(live.rerun_floor().is_some_and(|t| t >= Frame(160)), "T {:?}", live.rerun_floor());
}

/// A held-over push whose re-run hasn't started holds the tail told to the source at or below its frame, however far
/// the horizon goes, so the source keeps the frame a later cut that includes it re-runs from: the final cuts at 64,
/// 72, 80 and 88 leave the author's push at 60 out (its chain's head stays at 64's) while the horizon rises with them.
/// Before this the tail passed 60, the source could drop the frame, and the cut that included the push started no
/// re-run: pe-app's dark row (2026-12-01), where a member back from 8 s dark stopped finalizing at 654.
#[test]
fn a_held_over_push_holds_the_tail_at_or_below_its_frame() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 56, Some(0), None);
    let c64 = cut_at(&s, 8, 64);
    let push = late.expect("held back");
    let chain = push.entry.chain;
    let before = c64.heads.iter().find(|h| h.chain == chain).copied();
    s.add(push);
    live.advance(Frame(64), &mut s);
    let r64 = live.root_at_cut(&c64, &mut s).expect("a root without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    for (height, f) in [(9, 72), (10, 80), (11, 88)] {
        s.horizon = Some(Frame(f));
        live.advance(Frame(f), &mut s);
        let mut cut = cut_at(&s, height, f);
        cut.heads.retain(|h| h.chain != chain);
        cut.heads.extend(before);
        cut.heads.sort_by_key(|h| h.chain);
        let root = live.root_at_cut(&cut, &mut s).expect("a root without the push");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
    live.advance(Frame(90), &mut s);
    assert_eq!(live.floor_frame(), Frame(88));
    assert!(!s.tails.is_empty() && s.tails.iter().all(|t| t.0 <= 60), "the tails: {:?}", s.tails);
    assert_eq!(live.faults(), 0);
}

/// The fold's restart at a risen tail (v0.1.3's cliff, the 40 s dark row's member 2): the author's push at 60 is held
/// over through the final cuts at 64 to 88, which leave it out, so the kept state at 88 lacks it. The cut at 136 holds
/// it; its re-run swaps in at T while the horizon is still 0, and the swap winds the fold back below the states it
/// hands over. A cut below T then moves the floor to 96, which the fold hasn't marked, and the horizon to 96. The tail
/// rose to 88, above the fold, the fold started again from 88's state, and every set it marked from there lacked the
/// push: no cut at or above T matched T's held state (C1), and each stayed `Pending` for good. The fold's own mark at
/// 88 holds it; and since the tail rests only on a valid base, it no longer rises onto 88's state at all.
#[test]
fn after_the_tail_passes_a_held_over_push_the_cuts_at_or_above_t_still_root() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 56, Some(0), None);
    let c64 = cut_at(&s, 8, 64);
    let push = late.expect("held back");
    let chain = push.entry.chain;
    let before = c64.heads.iter().find(|h| h.chain == chain).copied();
    s.add(push);
    live.advance(Frame(64), &mut s);
    let r64 = live.root_at_cut(&c64, &mut s).expect("a root without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    for (height, f) in [(9, 72), (10, 80), (11, 88)] {
        live.advance(Frame(f), &mut s);
        let mut cut = cut_at(&s, height, f);
        cut.heads.retain(|h| h.chain != chain);
        cut.heads.extend(before);
        cut.heads.sort_by_key(|h| h.chain);
        let root = live.root_at_cut(&cut, &mut s).expect("a root without the push");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
    // The present runs on to 136; the cut there holds the push, so its re-run starts. The horizon stays at 0 through
    // the swap, so the tail is the first state, and the swap hands its states over from below the fold's floor mark.
    let mut present = 136;
    live.advance(Frame(present), &mut s);
    let _ = live.root_at_cut(&cut_at(&s, present / 8, present), &mut s);
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if present % 8 == 0 {
            let _ = live.root_at_cut(&cut_at(&s, present / 8, present), &mut s);
        }
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    let t = live.rerun_floor().expect("a swap frame");
    assert!(t.0 > 96, "T above the cut below it: {t:?}");
    // A cut below T goes final (C2): the floor moves to 96, which the fold hasn't marked.
    let c96 = cut_at(&s, 12, 96);
    let r96 = live.root_at_cut(&c96, &mut s).expect("the copy's root below T");
    assert_eq!(live.finalize(&FinalCut { cut: c96, root: r96, voters: vec![] }, &mut s), Finalized::Agreed);
    s.horizon = Some(Frame(96));
    // A cut at or above T roots from T's held state within a few advances.
    let above = (t.0 / 8 + 1) * 8;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(above + 2), &mut all);
    let cut = cut_at(&s, above / 8, above);
    let mut root = Err(RootError::Pending);
    for p in (present + 2..=present + 40).step_by(2) {
        live.advance(Frame(p.max(above + 2)), &mut s);
        root = live.root_at_cut(&cut, &mut s);
        if root != Err(RootError::Pending) {
            break;
        }
    }
    // 88's state left the push out: no base for it, so the tail stays at or below the push.
    assert!(s.tails.last().is_some_and(|t| t.0 <= 60), "the tails: {:?}", s.tails);
    assert_eq!(root, Ok(oracle.grid_root(Frame(above)).expect("the oracle's")));
    let counts = live.reruns();
    assert_eq!((counts.stranded, counts.fold_fallback_after_swap), (0, 0), "{counts:?}");
    assert_eq!(live.faults(), 0);
}

/// The C1/C2 backstop's grace, in asks of one per advance of 2 frames: 10 cut intervals of [`K`] frames.
const STRANDED_ASKS: u64 = 10 * K / 2;
/// The backstop's forced rows ask each stranded cut for a "view" of this many advances before the next one, as
/// pe-agree asks for one candidate at a time until its view times out.
const VIEW_ASKS: u64 = 10;

/// The backstop's forced setup: the late push at 60 re-runs from below the floor (64) and swaps in at T, well above
/// it. Each row then has the source's `entries_for_cut` leave out a push that some cuts include, a source breaking its
/// promise silently (not a path found in the replica), so those cuts can't root from the swap's line and nothing that
/// runs can change that. Returns the replica, the source, the present and T.
fn swapped_above_the_floor() -> (ReplicaImpl<PeWorld>, Source, u64, Frame) {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 64, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 136;
    live.advance(Frame(present), &mut s);
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if present % 8 == 0 {
            let _ = live.root_at_cut(&cut_at(&s, present / 8, present), &mut s);
        }
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    let t = live.rerun_floor().expect("a swap frame");
    assert!(t.0 > 128 && live.floor_frame() < Frame(84), "T {t:?}, floor {:?}", live.floor_frame());
    (live, s, present, t)
}

/// The push stamped at `f`.
fn push_at(s: &Source, f: u64) -> pe_seams::EntryRef {
    s.entries.get(&Frame(f)).and_then(|es| es.first()).expect("a push").id()
}

/// Asks `cut` once per advance of 2 frames, `n` times or until it answers other than `Pending`: the answers.
fn ask(
    live: &mut ReplicaImpl<PeWorld>,
    s: &mut Source,
    p: &mut u64,
    cut: &Cut,
    n: u64,
) -> Vec<Result<Hash, RootError>> {
    let mut answers = Vec::new();
    for _ in 0..n {
        *p += 2;
        live.advance(Frame(*p), s);
        let root = live.root_at_cut(cut, s);
        answers.push(root);
        if root != Err(RootError::Pending) {
            break;
        }
    }
    answers
}

/// The cuts at or above T from `above` on, every 8 frames, which hold the push stamped at 102 the source hides from
/// them; the push is no chain's head in them (its author's next one is at 126), so the fold's L1 check passes and C1
/// is what fails.
fn hidden_above_t(s: &mut Source, t: Frame, n: u64) -> (u64, Vec<Cut>) {
    let above = ((t.0 / 8 + 1) * 8).max(128);
    s.hidden = Some((Frame(above), push_at(s, 102)));
    (above, (0..n).map(|i| cut_at(s, above / 8 + i, above + 8 * i)).collect())
}

/// The C1/C2 backstop (forced, [`swapped_above_the_floor`]): a run of three covered cuts stranded at C1, each asked
/// for a view in turn with none rooting between them, goes to rung 2 once its oldest has waited ten cut intervals.
/// Before the backstop each stayed `Pending` for good: the replica's final frame stopped with no fault and no repair
/// (the cliff's 40 s row's shape). Every cut of the run then answers `Damaged`, and the run counts once.
#[test]
fn a_run_of_three_cuts_stranded_at_c1_goes_to_rung_2() {
    let (mut live, mut s, present, t) = swapped_above_the_floor();
    let (above, cuts) = hidden_above_t(&mut s, t, 3);
    let mut p = present.max(above + 16);
    for cut in &cuts[..2] {
        let answers = ask(&mut live, &mut s, &mut p, cut, VIEW_ASKS);
        assert_eq!(answers, vec![Err(RootError::Pending); VIEW_ASKS as usize]);
    }
    let answers = ask(&mut live, &mut s, &mut p, &cuts[2], 4 * STRANDED_ASKS);
    assert_eq!(answers.last(), Some(&Err(RootError::Damaged)), "{answers:?}");
    assert!(2 * VIEW_ASKS + answers.len() as u64 > STRANDED_ASKS, "not before the run's oldest waited: {answers:?}");
    for cut in &cuts[..2] {
        assert_eq!(live.root_at_cut(cut, &mut s), Err(RootError::Damaged), "the whole run");
    }
    assert_eq!(live.reruns().stranded, 1, "the run counts once");
    assert_eq!(
        (STRANDED_ASKS, 3),
        (pe_replica::replica::STRANDED_INTERVALS * K / 2, pe_replica::replica::STRANDED_RUN)
    );
}

/// The C1/C2 backstop (forced): one stranded cut asked alone, as for one long view, never fires. A cut built before
/// its proposer held an entry this member holds below T names a smaller set, and agreement may ask for it alone for
/// seconds on a slow link; a later one roots (@fable-reviewer).
#[test]
fn one_stranded_cut_asked_alone_for_a_long_view_stays_pending() {
    let (mut live, mut s, present, t) = swapped_above_the_floor();
    let (above, cuts) = hidden_above_t(&mut s, t, 1);
    let mut p = present.max(above);
    let answers = ask(&mut live, &mut s, &mut p, &cuts[0], 4 * STRANDED_ASKS);
    assert_eq!(answers, vec![Err(RootError::Pending); 4 * STRANDED_ASKS as usize]);
    assert_eq!((live.reruns().stranded, live.reruns().stranded_alone), (0, 0));
    // Past four times the grace it is the backstop's known limit (a hang re-proposing the same cut): counted once,
    // never repaired (@engine-architect's L2).
    let answers = ask(&mut live, &mut s, &mut p, &cuts[0], STRANDED_ASKS);
    assert_eq!(answers, vec![Err(RootError::Pending); STRANDED_ASKS as usize]);
    assert_eq!((live.reruns().stranded, live.reruns().stranded_alone), (0, 1));
}

/// The C1/C2 backstop (forced): a covered cut that roots ends the run (@fable-reviewer's M1, @engine-architect's N2).
/// Two cuts are stranded a view each; another covered cut, below the frame from which the source hides the push,
/// roots; the next stranded cut starts a new run, so nothing fires at the old run's deadline, and the new run goes to
/// rung 2 only once it holds three cuts and its oldest has waited ten cut intervals. A counted cut stays `Damaged`
/// across a later root (N1).
#[test]
fn a_root_ends_the_run_of_stranded_cuts_and_a_counted_cut_stays_damaged() {
    let (mut live, mut s, present, t) = swapped_above_the_floor();
    let (above, cuts) = hidden_above_t(&mut s, t, 5);
    let other = cut_at(&s, above / 8 + 500, above - 8);
    let mut p = present.max(above + 32);
    for cut in &cuts[..2] {
        assert_eq!(ask(&mut live, &mut s, &mut p, cut, VIEW_ASKS), vec![Err(RootError::Pending); VIEW_ASKS as usize]);
    }
    assert!(live.root_at_cut(&other, &mut s).is_ok(), "the other covered cut roots");
    let mut since_root = 0;
    for cut in &cuts[2..4] {
        let answers = ask(&mut live, &mut s, &mut p, cut, VIEW_ASKS);
        assert_eq!(answers, vec![Err(RootError::Pending); VIEW_ASKS as usize]);
        since_root += VIEW_ASKS;
    }
    // Without the root, the first run would have fired here (three cuts, its oldest 2 views + 20 asks old).
    let answers = ask(&mut live, &mut s, &mut p, &cuts[4], 4 * STRANDED_ASKS);
    since_root += answers.len() as u64;
    assert_eq!(answers.last(), Some(&Err(RootError::Damaged)), "{answers:?}");
    assert!(since_root > STRANDED_ASKS, "not before the new run's oldest waited: {since_root}");
    assert!(live.root_at_cut(&other, &mut s).is_ok(), "a later root");
    assert_eq!(ask(&mut live, &mut s, &mut p, &cuts[4], 2), vec![Err(RootError::Damaged)], "stays Damaged");
    assert_eq!(live.root_at_cut(&cuts[0], &mut s), Err(RootError::Pending), "the ended run's cuts start over");
    assert_eq!(live.reruns().stranded, 1, "counted once");
}

/// The C1/C2 backstop (forced) below T: the source hides the push stamped at 84 from the cuts at or above 112, which
/// include it (its author's next push is at 108, so it is no head). The copy passed 112, 120 and 128 with it, so
/// those cuts' sets never match what it passed (C2), and the copy is gone. A run of the three goes to rung 2.
#[test]
fn a_run_of_three_cuts_stranded_below_t_goes_to_rung_2() {
    let (mut live, mut s, present, t) = swapped_above_the_floor();
    s.hidden = Some((Frame(112), push_at(&s, 84)));
    let cuts: Vec<Cut> = [112, 120, 128].iter().map(|&f| cut_at(&s, f / 8 + 900, f)).collect();
    assert!(cuts.iter().all(|c| c.at.frame < t), "below T {t:?}");
    let mut p = present;
    for cut in &cuts[..2] {
        assert_eq!(ask(&mut live, &mut s, &mut p, cut, VIEW_ASKS), vec![Err(RootError::Pending); VIEW_ASKS as usize]);
    }
    let answers = ask(&mut live, &mut s, &mut p, &cuts[2], 4 * STRANDED_ASKS);
    assert_eq!(answers.last(), Some(&Err(RootError::Damaged)), "{answers:?}");
    assert_eq!(live.reruns().stranded, 1);
}

/// The tail rests only on a valid base (v0.1.3's cliff, the 40 s dark row's member 1, which was never dark). One
/// member's chain goes dark from 54 while the others' cuts go final without it, then its backlog arrives in two
/// chunks: 54 to 100, then 102 on, the horizon rising to the chain's contiguous prefix with each, as pe-agree's does.
/// The first chunk re-runs from below 54 and swaps in. The kept final cuts above 54 left the first chunk out, so they
/// are no base for the second. Before this the tail rose onto them: the second chunk's change at 102 found no valid
/// base at or above the tail (the state below 54 was under it), its re-run was lost, and the cuts holding it went to
/// rung 2. Now the tail stays on a state that holds everything below it, and the second chunk re-runs from there.
/// [`a_backlog_s_second_chunk_after_a_swap_finds_a_base`]'s run: a chain dark from 54 while the others' cuts go
/// final to 192, then its backlog's first chunk (54 to 100) until its re-run has swapped in. With `gone`, the source
/// then drops every frame below it, as pe-agree's time cap does past `keep_s`. Then the second chunk (102 on), until a
/// second swap or the present reaches 1200. Returns the replica, the source, the present and the last cut's height.
fn backlog_in_chunks(gone: Option<u64>) -> (ReplicaImpl<PeWorld>, Source, u64, u64) {
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(30), None);
    let mut live = live.with_reruns().with_swaps(15);
    let dark = s.entries.get(&Frame(54)).and_then(|es| es.first()).expect("a push at 54").entry.chain;
    let mut held: Vec<SignedEntry> = Vec::new();
    for es in s.entries.range_mut(Frame(54)..).map(|(_, es)| es) {
        held.extend(es.iter().filter(|e| e.entry.chain == dark).cloned());
        es.retain(|e| e.entry.chain != dark);
    }
    let second = held.iter().position(|e| e.entry.stamp >= Frame(102)).expect("a second chunk");
    let chunk2 = held.split_off(second);
    // The others' cuts go final to 192 without the dark chain past 30.
    drive(&mut live, &mut s, 200, Some(1), None);
    assert_eq!(live.floor_frame(), Frame(192));
    let mut present = 200;
    let mut height = 1000;
    // One chunk arrives: the horizon reaches the chain's newest stamp in it, and the present runs on, the cuts holding
    // it rooting and going final, until its re-run has swapped in.
    let mut chunk = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, entries: Vec<SignedEntry>, swaps: u64| {
        let newest = entries.iter().map(|e| e.entry.stamp).max().expect("entries");
        for e in entries {
            s.add(e);
        }
        s.horizon = Some(newest);
        while live.reruns().swaps < swaps && present < 1200 {
            present += 2;
            live.advance(Frame(present), s);
            if present % 8 == 0 {
                height += 1;
                let cut = cut_at(s, height, present - 8);
                if let Ok(root) = live.root_at_cut(&cut, s) {
                    let _ = live.finalize(&FinalCut { cut, root, voters: vec![] }, s);
                }
            }
        }
    };
    chunk(&mut live, &mut s, held, 1);
    let first = live.reruns();
    assert_eq!((first.swaps, first.no_base, first.failed), (1, 0, 0), "the first chunk: {first:?}");
    if let Some(g) = gone {
        s.gone = Frame(g);
    }
    chunk(&mut live, &mut s, chunk2, 2);
    (live, s, present, height)
}

#[test]
fn a_backlog_s_second_chunk_after_a_swap_finds_a_base() {
    let (mut live, mut s, present, height) = backlog_in_chunks(None);
    let counts = live.reruns();
    assert_eq!(counts.no_base, 0, "the second chunk found a base: {counts:?}, tails {:?}", s.tails);
    assert_eq!((counts.swaps, counts.failed, counts.stranded), (2, 0, 0), "{counts:?}");
    // A cut holding both chunks roots as the oracle's, with every entry on time.
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    let above = (present / 8 + 1) * 8;
    oracle.advance(Frame(above + 2), &mut all);
    let cut = cut_at(&s, height + 1, above);
    let mut root = Err(RootError::Pending);
    for p in (present + 2..=present + 80).step_by(2) {
        live.advance(Frame(p.max(above + 2)), &mut s);
        root = live.root_at_cut(&cut, &mut s);
        if root != Err(RootError::Pending) {
            break;
        }
    }
    assert_eq!(root, Ok(oracle.grid_root(Frame(above)).expect("the oracle's")));
}

/// The finality stop at 9 ms a frame (@ticket:primordial-engine/finality-stops-for-good-after-an-8-s-dark-member): a
/// driver may withhold a change at or past the replica's frame, as pe-app's coalescer does (the live line steps those
/// frames with it anyway). The re-run job read frames up to the present, past the frame a slow live line had stepped;
/// a push landing there afterwards never reached the copy, the swap installed a line without it, and every cut holding
/// it stayed `Pending` at C1 for good. The job now reads no frame the live line hasn't stepped, so the push reaches the
/// copy, the swap lands at or below the live frame, and a cut holding the push roots as the oracle's.
#[test]
fn a_push_landing_where_the_live_line_hasn_t_stepped_reaches_the_re_run_s_copy() {
    const H: u64 = 198;
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(H));
    let mut live = live.with_reruns().with_swaps(15);
    let early = s.entries.remove(&Frame(60)).expect("a push at 60");
    drive(&mut live, &mut s, 160, Some(0), None);
    let faults = live.faults();
    // The backlog below the floor starts a job. The live line then steps 2 frames an advance while the present moves
    // 3, so it ends each advance below the present, as at 9 ms a frame in pe-app.
    for e in early {
        s.add(e);
    }
    live.set_budget(Duration::from_millis(1));
    let (mut late, mut present, mut swap) = (late, 160, None);
    for _ in 0..400 {
        present += if late.is_some() { 3 } else { 2 };
        // The held push lands in a frame the live line hasn't stepped, once the present has passed it.
        if late.is_some() && present > H + 2 && live.frame().0 <= H {
            s.add(late.take().expect("checked"));
            live.set_budget(Duration::from_secs(10));
        }
        let before = live.frame();
        s.withhold = Some(before);
        live.advance(Frame(present), &mut s);
        if swap.is_none() && live.reruns().swaps > 0 {
            swap = Some((live.rerun_floor().expect("the swap's T"), before));
        }
        if late.is_none() && swap.is_some() && live.rerun_idle() && present > 280 {
            break;
        }
    }
    assert!(late.is_none(), "the push landed");
    let (t, at) = swap.expect("a swap");
    assert!(t <= at, "the swap at or below the live frame: T {t:?}, live {at:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the push");
    let above = (present / 8) * 8 - 8;
    let cut = cut_at(&s, 1000, above);
    assert_eq!(live.root_at_cut(&cut, &mut s), Ok(oracle.grid_root(Frame(above)).expect("the oracle's")));
    let counts = live.reruns();
    assert_eq!((counts.stranded, counts.failed, counts.install_failed), (0, 0, 0), "{counts:?}");
    assert_eq!(live.faults(), faults);
    assert_eq!(live.horizon_seen().2, 0, "no change below the tail");
}

/// The valid tail costs a quiet session nothing (@fable-reviewer): with no late entry, every kept final cut is born
/// valid (the live line stepped exactly its entries), so the tail follows the horizon onto the newest kept state at or
/// below it, as before. The pit's cuts go final to 192 with a kept state every 16 frames from 8; with the horizon at
/// 150 the tail is the kept state at 136, having followed every kept state on the way.
#[test]
fn in_a_quiet_session_the_tail_follows_the_horizon() {
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(150), None);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 200, Some(1), None);
    assert_eq!(live.floor_frame(), Frame(192));
    let mut tails = s.tails.clone();
    tails.dedup();
    let kept: Vec<Frame> = [0].into_iter().chain((8..=136).step_by(16)).map(Frame).collect();
    assert_eq!(tails, kept, "the tails: {:?}", s.tails);
    assert_eq!((live.reruns().started, live.faults()), (0, 0));
}

/// The tail doesn't rest on a cut that went final while a re-run of late entries was under way (@fable-reviewer's
/// gap, @engine-architect): such a cut can lack the late entries though the live line stepped exactly its set, and the
/// job's feed rises past the floor before the copy catches up, so nothing else holds the tail below it until the fold
/// marks it. One chain goes dark from 54 while the others' cuts go final to 192; a cut at 200 is built then, without
/// it. The backlog arrives with the horizon well above the floor; once the job feeds past 200, the cut at 200 goes
/// final (a kept slot). The tail must stay below the backlog, and must rise past 200 once the cuts holding it are
/// final, so the rule never stalls the tail for good.
#[test]
fn a_cut_final_during_a_re_run_lacking_its_entries_is_not_the_tail() {
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(30), None);
    let mut live = live.with_reruns().with_swaps(15);
    let dark = s.entries.get(&Frame(54)).and_then(|es| es.first()).expect("a push at 54").entry.chain;
    let mut held: Vec<SignedEntry> = Vec::new();
    for es in s.entries.range_mut(Frame(54)..).map(|(_, es)| es) {
        held.extend(es.iter().filter(|e| e.entry.chain == dark).cloned());
        es.retain(|e| e.entry.chain != dark);
    }
    held.retain(|e| e.entry.stamp <= Frame(100));
    drive(&mut live, &mut s, 200, Some(1), None);
    assert_eq!(live.floor_frame(), Frame(192));
    let lacking = cut_at(&s, 1000, 200);
    for e in held {
        s.add(e);
    }
    s.horizon = Some(Frame(260));
    let mut present = 200;
    while present < 216 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.swaps, counts.failed, counts.no_base), (1, 0, 0, 0), "a job runs: {counts:?}");
    let root = live.root_at_cut(&lacking, &mut s).expect("the live line roots the cut without the backlog");
    let _ = live.finalize(&FinalCut { cut: lacking, root, voters: vec![] }, &mut s);
    present += 2;
    live.advance(Frame(present), &mut s);
    assert!(s.tails.last().is_some_and(|t| *t < Frame(54)), "the tail rests below the backlog: {:?}", s.tails);
    // The cuts holding the backlog go final; the tail then rises past 200.
    let mut height = 1000;
    while s.tails.last().is_none_or(|t| *t <= Frame(200)) && present < 1200 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if present % 8 == 0 {
            height += 1;
            let cut = cut_at(&s, height, present - 8);
            if let Ok(root) = live.root_at_cut(&cut, &mut s) {
                let _ = live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s);
            }
        }
    }
    let counts = live.reruns();
    assert!(s.tails.last().is_some_and(|t| *t > Frame(200)), "the tail rose past 200: {:?}, {counts:?}", s.tails);
    assert_eq!((counts.swaps, counts.no_base, counts.failed, live.faults()), (1, 0, 0, 0), "{counts:?}");
}

/// The valid tail can stand still for long (@engine-architect): while a backlog arrives, the source keeps entries
/// from it, but only down to its time cap (`keep_s`). Past that, the second chunk's re-run can't be fed from the
/// tail's base: it ends as the lost path did before, and the cut holding the chunk answers `Damaged` (rung 2), never
/// `Pending` for good. Here the source drops every frame below 150 before the second chunk arrives.
#[test]
fn a_tail_held_past_the_time_cap_ends_in_rung_2_not_a_hang() {
    let (mut live, mut s, present, height) = backlog_in_chunks(Some(150));
    let above = (present / 8 + 1) * 8;
    let cut = cut_at(&s, height + 1, above);
    let mut answers = Vec::new();
    for p in (present + 2..=present + 240).step_by(2) {
        live.advance(Frame(p.max(above + 2)), &mut s);
        let root = live.root_at_cut(&cut, &mut s);
        answers.push(root);
        if root != Err(RootError::Pending) {
            break;
        }
    }
    assert_eq!(answers.last(), Some(&Err(RootError::Damaged)), "{answers:?}");
}

/// P4 (@engine-architect's L1): a held-over push whose frame S3 no longer keeps reads `Unknown` at the next final cut
/// (no cut includes it now, and no void of it will be told), counted, and is held over no more.
#[test]
fn a_held_over_push_below_s3_s_kept_frames_reads_unknown() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 56, Some(0), None);
    let (c64, c72) = (cut_at(&s, 8, 64), cut_at(&s, 9, 72));
    let push = late.expect("held back");
    let id = push.id();
    s.add(push);
    live.advance(Frame(64), &mut s);
    let r64 = live.root_at_cut(&c64, &mut s).expect("a root without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    live.advance(Frame(72), &mut s);
    assert!(live.view().changes.iter().all(|c| c.entry != id), "held over");
    s.kept = Frame(64);
    let r72 = live.root_at_cut(&c72, &mut s).expect("a root without the push");
    let at = c72.at;
    assert_eq!(live.finalize(&FinalCut { cut: c72, root: r72, voters: vec![] }, &mut s), Finalized::Agreed);
    live.advance(Frame(74), &mut s);
    let told: Vec<_> = live.view().changes.iter().filter(|c| c.entry == id).map(|c| c.outcome.clone()).collect();
    assert_eq!(told, [pe_seams::Outcome::Unknown { repaired_at: at }]);
    assert_eq!(live.reruns().held_over_unknown, 1);
}

/// P4 (@engine-architect's L1, L3): past the cap on held-over entries, the oldest goes as `Unknown`, counted. The
/// pushes stamped at 54 and 60 are stepped on time and left out by the final cut at 64; with a cap of one, the push at
/// 54 reads `Unknown` and the one at 60 stays held over.
#[test]
fn past_the_cap_the_oldest_held_over_push_reads_unknown() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15).with_held_over_cap(1);
    drive(&mut live, &mut s, 48, Some(0), None);
    let e54 = s.entries.remove(&Frame(54)).expect("a push at 54").remove(0);
    let c64 = cut_at(&s, 7, 64);
    let e60 = late.expect("held back");
    let (id54, id60) = (e54.id(), e60.id());
    s.add(e54);
    s.add(e60);
    live.advance(Frame(64), &mut s);
    let r64 = live.root_at_cut(&c64, &mut s).expect("a root without them");
    let at = c64.at;
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    live.advance(Frame(66), &mut s);
    let told =
        |id| -> Vec<_> { live.view().changes.iter().filter(|c| c.entry == id).map(|c| c.outcome.clone()).collect() };
    assert_eq!(told(id54), [pe_seams::Outcome::Unknown { repaired_at: at }]);
    assert_eq!(told(id60), []);
    assert_eq!(live.reruns().held_over_unknown, 1);
}

/// L1 (P6): a covered cut whose set, folded from the fold's mark, doesn't end at its heads (here a head one past
/// anything the source holds: a source that broke a promise) is `Pending` and counted, never rooted from a wrong set.
#[test]
fn a_cut_whose_folded_set_misses_its_heads_is_pending_and_counted() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut cut = cut_at(&s, 21, 168);
    cut.heads[0].seq += 1;
    let mut present = 160;
    while live.reruns().set_mismatch == 0 && present < 200 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if present >= 168 {
            assert_eq!(live.root_at_cut(&cut, &mut s), Err(RootError::Pending));
        }
    }
    assert_eq!(live.reruns().set_mismatch, 1, "{:?}", live.reruns());
}

/// A job whose first report is stale: parked at its base with nothing stepped, as a threaded job's thread publishes
/// when it takes its first inbox before the live thread's feeds reach it (Tier 2's red lamp test, run 46434448756).
/// A test job: its first report a stale parked one (`stale`), or its steps throttled (`throttle`: 2 frames a step
/// call, 3 every eighth, against the 2 frames the live present moves per advance: ~1.06x real time), or never parking
/// for a swap (`no_swap`: no swap window), so it follows its present and, as the replica wants swaps, never ends.
struct StaleFirst {
    job: Box<dyn pe_replica::rerun::Job>,
    stale: bool,
    throttle: Option<u64>,
    no_swap: bool,
}

fn stale_first(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: true, throttle: None, no_swap: false })
}

fn throttled(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: false, throttle: Some(0), no_swap: false })
}

fn never_swaps(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: false, throttle: None, no_swap: true })
}

impl pe_replica::rerun::Job for StaleFirst {
    fn feed(
        &mut self,
        frame: Frame,
        set: Vec<SignedEntry>,
        present: Frame,
    ) -> Result<pe_replica::rerun::Fed, pe_replica::offloop::OffLoopError> {
        self.job.feed(frame, set, present)
    }
    fn set_present(&mut self, present: Frame) {
        self.job.set_present(present);
    }
    fn set_hold(&mut self, hold: Option<Frame>) {
        self.job.set_hold(hold);
    }
    fn want(&mut self, cut: pe_seams::CutRef, set: Vector) {
        self.job.want(cut, set);
    }
    fn take_roots(&mut self) -> Vec<(pe_seams::CutRef, pe_seams::Hash)> {
        self.job.take_roots()
    }
    fn step(&mut self, budget: u64) -> Result<pe_replica::rerun::Report, pe_replica::offloop::OffLoopError> {
        if std::mem::take(&mut self.stale) {
            return Ok(pe_replica::rerun::Report { frame: self.job.frame(), stepped: 0, parked: true });
        }
        if let Some(n) = self.throttle.as_mut() {
            *n += 1;
            return self.job.step(budget.min(if *n % 8 == 0 { 3 } else { 2 }));
        }
        self.job.step(budget)
    }
    fn frame(&self) -> Frame {
        self.job.frame()
    }
    fn vector(&self) -> Vector {
        self.job.vector()
    }
    fn root(&self) -> Option<(Frame, pe_seams::Hash)> {
        self.job.root()
    }
    fn counts(&self) -> (u64, u64, u64) {
        self.job.counts()
    }
    fn take_missed(&mut self) -> Option<Frame> {
        self.job.take_missed()
    }
    fn set_swap_within(&mut self, within: Option<u64>) {
        self.job.set_swap_within(if self.no_swap { None } else { within });
    }
    fn set_swap_floor(&mut self, floor: Frame) {
        self.job.set_swap_floor(floor);
    }
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.job.take_swap()
    }
    fn parked_swap(&self) -> Option<Frame> {
        self.job.parked_swap()
    }
    fn pin(&mut self, pin: Option<Frame>) {
        self.job.pin(pin);
    }
    fn rewind_feed(&mut self, k: Frame) -> bool {
        self.job.rewind_feed(k)
    }
}

/// The raise check (@ticket:primordial-engine/finality-stops-for-good-after-an-8-s-dark-member; @engine-architect,
/// @fable-reviewer): pe-app's coalescer lets a held pose change go raised to the final cut's frame when that cut
/// includes every entry from the change up to its frame (coalesce.rs, "raise only when"), since the floor's state then
/// holds them. A re-run job whose copy had already read the change's frame heard only of the raised frame, and the copy,
/// and so the live line after the swap, lacked the entry for good (red at 6ca0905b6: one chain at seq 14, count 13).
/// The replica now says a re-run is under way (S2 v1.21's `RerunStatus::under_way`), and the coalescer raises only
/// while it isn't. Here: a backlog below the floor runs a job; once its copy has passed 254, a push stamped at 246
/// lands, and the test driver acts as the coalescer: raised to a final cut at the present's grid frame that includes
/// it, unless a re-run is under way, when it reports the push's own frame.
#[test]
fn a_held_change_raised_to_the_final_cut_s_frame_still_reaches_a_running_copy() {
    const H: u64 = 246;
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(H));
    let mut live = live.with_reruns().with_swaps(15);
    let early = s.entries.remove(&Frame(60)).expect("a push at 60");
    drive(&mut live, &mut s, 240, Some(0), None);
    let faults = live.faults();
    for e in early {
        s.add(e);
    }
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    let (mut late, mut present, mut height) = (late, 240, 1000);
    for _ in 0..400 {
        present += 2;
        // The copy has read past the push's frame: the push lands, and its change is let go raised to a final cut at
        // the present's grid frame, which includes it and everything up to that frame (as the coalescer's raise wants).
        if late.is_some() && live.rerun_frame().is_some_and(|f| f.0 > H + 8) {
            s.add(late.take().expect("checked"));
            let r = present / K * K;
            let under_way = live.rerun_status().under_way;
            assert!(under_way, "a job runs, so a re-run is under way");
            if !under_way {
                s.changed = Some(Frame(r));
            }
            live.advance(Frame(present), &mut s);
            oracle.advance(Frame(present), &mut all);
            height += 1;
            let cut = cut_at(&s, height, r);
            let root = oracle.grid_root(Frame(r)).expect("the oracle's root");
            let fc = FinalCut { cut, root, voters: vec![] };
            let verdict = live.finalize(&fc, &mut s);
            println!("raised to {r}: present {present}, copy {:?}, finalize {verdict:?}", live.rerun_frame());
            continue;
        }
        live.advance(Frame(present), &mut s);
        if late.is_none() && live.rerun_idle() && live.reruns().swaps > 0 && present > 340 {
            break;
        }
    }
    assert!(late.is_none(), "the push landed");
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the push");
    let above = (present / 8) * 8 - 8;
    let cut = cut_at(&s, height + 1, above);
    assert_eq!(live.root_at_cut(&cut, &mut s), Ok(oracle.grid_root(Frame(above)).expect("the oracle's")));
    let counts = live.reruns();
    assert_eq!((counts.stranded, counts.failed, counts.install_failed), (0, 0, 0), "{counts:?}");
    assert_eq!(live.faults(), faults);
    assert_eq!(live.horizon_seen().2, 0, "no change below the tail");
}

/// The cap kept at a roll-back (@fable-reviewer's finding on the cap): the job reads no frame the live line hasn't
/// stepped, but a roll-back with no reported change moves the live frame back below what it has read (a final cut that
/// differs from the live line re-bases it on the floor; a preview's end and late modules replay too). The driver then
/// withholds the changes at or past the lowered frame that the copy needs. Here a job runs with its copy past 256, and
/// a final cut at 256 that leaves out the push the live line stepped at 252 re-bases the live line to 256: straight
/// after, what the job has read must be at or below the live frame, or a follow-up at or below it must be queued.
#[test]
fn a_roll_back_below_what_the_job_has_read_keeps_the_cap() {
    const C: u64 = 256;
    // Member 3's entries from 60 on are the backlog, so a cut proposed before it came holds a prefix of its chain.
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 240, Some(0), None);
    // The cut at 256 as proposed before the backlog came (its set below the floor is the live line's), leaving out
    // member 1's push at 252: its chain's head goes back one entry.
    let mut cut = cut_at(&s, 1000, C);
    let left_out = s.entries[&Frame(252)][0].clone();
    let i = cut.heads.iter().position(|h| h.chain == left_out.entry.chain).expect("its chain");
    let before = s.entries.range(..Frame(252)).flat_map(|(_, es)| es).filter(|e| e.entry.chain == left_out.entry.chain);
    match before.max_by_key(|e| e.entry.seq) {
        Some(e) => {
            cut.heads[i] = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() }
        }
        None => {
            cut.heads.remove(i);
        }
    }
    for e in backlog {
        s.add(e);
    }
    let mut present = 240;
    while live.rerun_frame().is_none_or(|f| f.0 <= C + 2) && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let (fed, _) = live.rerun_reads().expect("the job runs, its copy past 256");
    assert!(fed.0 > C && live.frame().0 > C, "read past the cut: fed {fed:?}, live {:?}", live.frame());
    let root = live.root_at_cut(&cut, &mut s).expect("the cut's root, re-stepped from the live line");
    assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(live.frame(), Frame(C), "re-based on the floor");
    let (fed, followup) = live.rerun_reads().expect("the job runs on");
    assert!(
        fed <= live.frame() || followup.is_some_and(|f| f <= live.frame()),
        "the job read up to {fed:?} with the live line at {:?} and no follow-up below it ({followup:?})",
        live.frame()
    );
}

/// The cap kept at a roll-back above the copy's frame (@neon-reviewer's High on 96068a5e2): there the replica re-feeds
/// the job from k, but the job still held the sets it was fed at or past k and its present above the cap, so it could
/// step those frames on what it was fed before the roll-back (a withheld entry missing) and park a stale swap. Here a
/// job runs with its copy just below a grid frame c; a final cut at c that leaves out a push the live line stepped
/// re-bases the live line to c (at or above the copy's frame); from there the live line steps 2 frames an advance, and
/// member 0's push at 270 lands, withheld. After the next advance the copy is at or below the live frame, or a
/// follow-up at or below it is queued.
#[test]
fn a_roll_back_above_the_copy_s_frame_drops_what_the_job_was_fed_past_it() {
    const H: u64 = 270;
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns().with_swaps(15);
    let late = s.entries.remove(&Frame(H)).expect("member 0's push at 270");
    drive(&mut live, &mut s, 240, Some(0), None);
    // The entries before the backlog came, for a cut proposed then.
    let before_backlog = Source { entries: s.entries.clone(), ..Source::default() };
    for e in backlog {
        s.add(e);
    }
    let mut present = 240;
    while live.rerun_frame().is_none_or(|f| f.0 < 251) && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let copy = live.rerun_frame().expect("the job runs");
    let c = copy.0.div_ceil(K) * K;
    let (fed, _) = live.rerun_reads().expect("the job runs");
    assert!(
        c < H && fed.0 > H + 2 && live.frame().0 >= c,
        "copy {copy:?}, c {c}, fed {fed:?}, live {:?}",
        live.frame()
    );
    // The cut at c as proposed before the backlog came, leaving out the newest push below it that isn't member 3's.
    let mut cut = cut_at(&before_backlog, 1000, c);
    let m3 = keys().key(3);
    let left_out = (s.entries.range(Frame(240)..Frame(c)).rev().flat_map(|(_, es)| es))
        .find(|e| e.entry.author != m3)
        .expect("a push above the floor")
        .clone();
    let i = cut.heads.iter().position(|h| h.chain == left_out.entry.chain).expect("its chain");
    let before = (s.entries.range(..left_out.entry.stamp).flat_map(|(_, es)| es))
        .filter(|e| e.entry.chain == left_out.entry.chain)
        .max_by_key(|e| e.entry.seq);
    match before {
        Some(e) => {
            cut.heads[i] = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() }
        }
        None => {
            cut.heads.remove(i);
        }
    }
    let root = live.root_at_cut(&cut, &mut s).expect("the cut's root, re-stepped from the live line");
    assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(live.frame(), Frame(c), "re-based on the floor, at or above the copy's frame");
    // A slow live line from here; the push at 270 lands, withheld (at or past the replica's frame).
    live.set_budget(Duration::from_millis(1));
    for e in late {
        s.add(e);
    }
    s.withhold = Some(live.frame());
    live.advance(Frame(present + 2), &mut s);
    let (frame, copy) = (live.frame(), live.rerun_frame().expect("the job runs on"));
    let followup = live.rerun_reads().and_then(|(_, f)| f);
    assert!(
        copy <= frame || followup.is_some_and(|f| f <= frame),
        "the copy at {copy:?} stepped past the live line at {frame:?} on what it was fed before the roll-back, no follow-up below it ({followup:?})"
    );
}

/// P5 at the cap (@engine-architect, @fable-reviewer; ruled by @coordinator-opus): a live line that steps 2 frames an
/// advance while the present moves 3 trails the present further each advance, and the job, capped at the live frame
/// (here it never parks for a swap), sits within a grid step of it. Its gap to the real present grows, but it can go
/// no faster than the live line there: its samples are counted as capped, never as a stall, and the gap it reports is
/// the real one, so the lag still shows. Before the cap's sample rule this counted a stall.
#[test]
fn a_copy_held_at_a_trailing_live_line_is_capped_not_stalled() {
    let (live, mut s, late) = small_pit(1200, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15).with_job_wrapper(never_swaps);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    live.set_budget(Duration::from_millis(1));
    let mut present = 160;
    for _ in 0..200 {
        present += 3;
        live.advance(Frame(present), &mut s);
    }
    let (frame, copy) = (live.frame(), live.rerun_frame().expect("the job runs on"));
    assert!(frame.0 < present && frame.0 - copy.0 <= K, "the copy at the cap: live {frame:?}, copy {copy:?}");
    let status = live.rerun_status();
    let job = status.job.expect("the job runs on");
    assert!(job.gap >= present - frame.0 && !job.stalled, "the real gap, no stall: {job:?}");
    assert_eq!(status.stalls, 0, "{status:?}");
    assert!(status.capped >= 3, "{status:?}");
    assert_eq!(live.reruns().catchup_capped, status.capped);
}

/// A stale parked report doesn't end a job: with swaps, a job ends only in its swap, so the late entry reaches the
/// live line (Tier 2's lamp test dropped the job, `done` 1 with 0 frames and 0 swaps, and the live line lacked it).
#[test]
fn a_stale_parked_report_does_not_drop_the_job() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15).with_job_wrapper(stale_first);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    let mut out = None;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        out = Some(live.advance(Frame(present), &mut s));
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.done, counts.swaps), (1, 1, 1), "{counts:?}");
    // The advance that swapped says so (P6): back to T, and corrected from the late push's frame up.
    let out = out.expect("advanced");
    assert_eq!((out.rolled_back_to, out.corrected_from), (live.rerun_floor(), Some(Frame(60))), "{out:?}");
    live.advance(Frame(present + 2), &mut s);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector());
}

/// P5's check (the design note's test 7): a copy throttled to ~1.06x real time gains on the present less than a
/// quarter of the live frames that pass (at most 1.25x), so the job counts one stall. It keeps chasing (option (B): no import is built), swaps in once it reaches the
/// window, and the live line ends at the oracle's state. Unthrottled (4x here) the same job counts none.
#[test]
fn a_copy_that_cannot_catch_up_is_counted_as_a_stall_and_keeps_chasing() {
    type Wrap = fn(Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job>;
    for (wrap, stalls) in [(Some(throttled as Wrap), 1), (None, 0)] {
        let (live, mut s, late) = small_pit(2400, 16, 10_000, Some(0), Some(60));
        let live = live.with_reruns().with_swaps(15);
        let mut live = match wrap {
            Some(w) => live.with_job_wrapper(w),
            None => live,
        };
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late.expect("held back"));
        let mut present = 160;
        let mut shown = None;
        while live.reruns().swaps == 0 && present < 2400 {
            present += 2;
            live.advance(Frame(present), &mut s);
            // What pe-app's status line reads: the job's age and gap once it stalls.
            if let Some(job) = live.rerun_status().job.filter(|j| j.stalled) {
                shown.get_or_insert(job);
            }
        }
        let counts = live.reruns();
        assert_eq!((counts.started, counts.swaps, counts.catchup_stalls), (1, 1, stalls), "{counts:?}");
        assert_eq!(live.rerun_status().stalls, stalls);
        assert!(live.rerun_status().job.is_none(), "the job ended in its swap");
        if stalls > 0 {
            let job = shown.expect("the stall was readable while the job ran");
            assert!(job.age >= 300 && job.gap > 15, "{job:?}");
        }
        live.advance(Frame(present + 2), &mut s);
        let (mut oracle, mut all, _) = small_pit(2400, 16, 10_000, None, None);
        oracle.advance(Frame(present + 2), &mut all);
        assert_eq!(live.vector(), oracle.vector());
    }
}

/// v0.1.3's rung-1 base rule (the design note's 4): a cut that includes a push stamped at 60, which came after `Cv`
/// (160) went final, can't be replayed from `Cv`, whose state lacks it: `replay_to` answers `NotKept` (rung 2 imports
/// instead) and counts it, never replaying a line that would diverge again. A cut without it replays from `Cv` as
/// before.
#[test]
fn rung_1_refuses_cv_when_the_cut_holds_an_entry_stamped_below_it_that_cv_lacks() {
    let (mut live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let (mut clean, mut cs, _) = small_pit(400, 16, 10_000, Some(0), Some(60));
    drive(&mut live, &mut s, 160, Some(0), None);
    drive(&mut clean, &mut cs, 160, Some(0), None);
    live.advance(Frame(170), &mut s);
    clean.advance(Frame(170), &mut cs);
    s.add(late.expect("held back"));
    let with_late = cut_at(&s, 21, 168);
    assert_eq!(live.replay_to(&with_late, &mut s), Err(RootError::NotKept));
    assert_eq!(live.reruns().rung1_no_base, 1);
    let without = cut_at(&cs, 21, 168);
    assert_ne!(clean.replay_to(&without, &mut cs), Err(RootError::NotKept), "Cv holds everything the cut has below it");
    assert_eq!(clean.reruns().rung1_no_base, 0);
}

/// P6 (step 4): the follow-up starts from the swapped-in copy's own saved state. A push at 60 is re-run; a second one,
/// stamped at 138, lands once that job has passed it, so it waits for the follow-up. After the swap the follow-up's
/// base is the copy's state at 120, which holds the first push: the live line's states there lack it, so without the
/// hand-over it would start at 60 or below and re-run the first job's span too. It ends at the oracle's state.
#[test]
fn the_follow_up_starts_from_the_swapped_copy_s_saved_state() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    let second = s.entries.remove(&Frame(138)).expect("a push at 138");
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    for _ in 0..12 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!((live.reruns().started, live.reruns().swaps), (1, 0), "the first job runs: {:?}", live.reruns());
    for e in second {
        s.add(e);
    }
    while live.reruns().swaps < 2 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.started, counts.swaps, counts.restarts, counts.missed), (2, 2, 0, 0), "{counts:?}");
    assert_eq!(live.last_rerun().map(|d| d.base), Some(Frame(120)), "from the copy's state at 120");
    live.advance(Frame(present + 2), &mut s);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector());
    let next = (present + 2) / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)));
}

/// P6 (step 6, the user's never-rewind rule): a member whose every action arrives `L` frames late, deeper than the
/// swap window and the finality lag, so each lands below the floor while a job may be running. No job is ever
/// rewound; the actions that land behind a job wait for one follow-up, and the follow-ups chain. Each re-run's span
/// stays within the bound `L r / (r - 1)` plus the cut grid and the copy's state spacing (r: the job's speed over the
/// live line's, 4 here), and the live line ends at the oracle's state.
#[test]
fn a_steadily_late_member_is_re_run_in_chained_follow_ups_never_rewound() {
    const L: u64 = 40;
    const LAG: u64 = 16;
    const END: u64 = 560;
    let (live, mut s, _) = small_pit(END + 200, 16, 10_000, Some(0), None);
    let mut live = live.with_reruns().with_swaps(15);
    // Member 3's pushes (stamps 24, 48, ...) arrive L frames after their stamps.
    let mut withheld: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for f in (24..END).step_by(24) {
        withheld.insert(f, s.entries.remove(&Frame(f)).expect("member 3's push"));
    }
    let (mut height, mut present) = (1, 0);
    let (mut arrivals, mut starts, mut spans) = (Vec::new(), Vec::new(), Vec::new());
    let (mut first_swap, mut unseen, mut swaps, mut started) = (None, 0, 0, 0);
    let mut done = None;
    let mut proposed: BTreeMap<u64, Cut> = BTreeMap::new();
    while present < END + 400 {
        present += 2;
        let due: Vec<u64> = withheld.range(..=present.saturating_sub(L)).map(|(f, _)| *f).collect();
        for f in due {
            for e in withheld.remove(&f).expect("due") {
                s.add(e);
            }
            arrivals.push(present);
        }
        live.advance(Frame(present), &mut s);
        let counts = live.reruns();
        if counts.started > started {
            started = counts.started;
            starts.push(present);
        }
        if counts.swaps > swaps {
            swaps = counts.swaps;
            first_swap.get_or_insert(present);
            let d = live.last_rerun().cloned().expect("swapped");
            spans.push(d.frame.0 - d.base.0);
            // The actions this job covers: those that arrived before it started.
            let start = starts[starts.len() - 1];
            for &a in arrivals.iter().filter(|&&a| a <= start) {
                unseen = unseen.max(present - a);
            }
            arrivals.retain(|&a| a > start);
        }
        // Cuts go final LAG frames behind the present, each once my root is there (a vote waits on a running job).
        while height * K + LAG <= present.min(END) {
            // Each cut is proposed once, with the heads held then (pe-agree's cut is fixed once made).
            let cut = proposed.entry(height).or_insert_with(|| cut_at(&s, height, height * K)).clone();
            match live.root_at_cut(&cut, &mut s) {
                // A cut the job rooted before its swap goes final only from the swap's state (P4): until then
                // `NotReady`, and the caller asks again, as pe-agree does.
                Ok(root) => match live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s) {
                    Finalized::Agreed => height += 1,
                    Finalized::NotReady => break,
                    other => panic!("cut {height}: {other:?}"),
                },
                Err(RootError::Pending) => break,
                Err(e) => panic!("cut {height}: {e:?}"),
            }
        }
        if present >= END && withheld.is_empty() && live.rerun_idle() && done.is_none() {
            done = Some(present);
            break;
        }
    }
    let counts = live.reruns();
    eprintln!(
        "MEASURED steady late L={L}: {counts:?}; first swap at {first_swap:?} (first arrival {}), spans {spans:?},          longest unseen {unseen} frames, idle at {done:?}",
        24 + L
    );
    assert!(done.is_some(), "the re-runs end: {counts:?}");
    assert_eq!(
        (counts.restarts, counts.missed, counts.failed, counts.no_base, counts.set_mismatch, counts.catchup_stalls),
        (0, 0, 0, 0, 0, 0),
        "{counts:?}"
    );
    assert!(counts.started > 2 && counts.swaps == counts.started, "chained follow-ups, each swapped: {counts:?}");
    // The base is the newest valid state at or below the change: the copy keeps one a second (60 frames).
    let bound = L * 4 / 3 + K + 60;
    assert!(spans.iter().all(|&d| d <= bound), "each span within {bound}: {spans:?}");
    // The last swap left the live line at T: the next advance re-steps it to the present.
    present += 2;
    live.advance(Frame(present), &mut s);
    let (mut oracle, mut all, _) = small_pit(END + 200, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector());
    let g = present / K * K;
    assert_eq!(live.grid_root(Frame(g)), oracle.grid_root(Frame(g)));
}

/// P3: with no horizon, re-runs on change nothing: the late push is today's protocol fault, and no job starts.
#[test]
fn without_a_horizon_a_late_push_below_the_floor_is_still_a_fault() {
    let (live, mut s, late) = small_pit(200, 16, 10_000, None, Some(60));
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    let faults = live.faults();
    s.add(late.expect("held back"));
    live.advance(Frame(162), &mut s);
    assert_eq!(live.faults(), faults + 1);
    assert_eq!(live.reruns().started, 0);
}

/// P1: a rollback restores the vector of the keyframe it goes back to, so the re-step folds each frame once. A push
/// stamped at 42 arrives after the replica reached 60; the rollback re-steps from 42, and the live vector is then that
/// of every entry below 60, the late one included. The ring's keyframe at 56 is a base for that set, not the old one.
#[test]
fn a_rollback_restores_the_vector_and_the_re_step_folds_each_frame_once() {
    let world = pit();
    let (mut s, late) = pushes_holding(&world, 80, Some(42));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    live.advance(Frame(60), &mut s);
    let before = vector_below(&s, 60);
    assert_eq!(live.vector(), &before);
    assert!(live.valid_base(Frame(56), &vector_below(&s, 56)), "the ring's keyframe at 56");
    let old_56 = vector_below(&s, 56);
    s.add(late.expect("held back"));
    let out = live.advance(Frame(60), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k.0 <= 42), "rolled back to 42 or below: {out:?}");
    assert_eq!(live.vector(), &vector_below(&s, 60), "every entry below 60, once");
    assert_ne!(live.vector(), &before);
    assert!(live.valid_base(Frame(56), &vector_below(&s, 56)), "the re-stepped keyframe at 56");
    assert!(!live.valid_base(Frame(56), &old_56), "no base for the set without the late push");
    assert_eq!(live.faults(), 0);
}

/// S7 row 4b, piece 2: a restore at an old final cut `Cb` gives the final root at `Cb`, both for a `Cb` the replica
/// kept and for one between two kept cuts. It starts from the newest kept cut at or below `Cb` and replays the final
/// entries from there.
#[test]
fn a_restore_at_an_old_final_cut_has_its_final_root() {
    let (live, s, roots) = finalized_pit(112, 10_000);
    assert_eq!(live.kept_cuts(), [8, 24, 40, 56, 72, 88, 104].map(Frame), "one every 16 frames as the floor moves");
    let mut entries = |f: Frame| s.entries_at(f).map(<[SignedEntry]>::to_vec);
    for (fb, k) in [(56, 56), (48, 40), (8, 8), (64, 56), (112, 104)] {
        let (copy, from) = live.restore_final(Frame(fb), None).expect("kept");
        assert_eq!(from, Frame(k), "Cb {fb} restores from the newest kept cut at or below it");
        assert_eq!(copy.frame(), Frame(k));
        let copy = copy.replay_to(&mut entries, Frame(fb), roots[&fb], &mut || true).expect("the final root at Cb");
        assert_eq!((copy.frame(), copy.root()), (Frame(fb), Some((Frame(fb), roots[&fb]))));
        assert_eq!(copy.faults(), 0);
    }
}

/// A restore's failures are errors and never a copy short of `Cb`: a `Cb` older than the window kept, a wrong `Rb`, a
/// cancel, and missing entries.
#[test]
fn a_restore_fails_with_its_reason() {
    let (live, s, roots) = finalized_pit(112, 48);
    assert_eq!(live.kept_cuts(), [72, 88, 104].map(Frame), "nothing older than 48 frames behind the floor at 112");
    assert!(matches!(live.restore_final(Frame(48), None), Err(RestoreError::TooOld { oldest: Some(Frame(72)) })));
    let mut entries = |f: Frame| s.entries_at(f).map(<[SignedEntry]>::to_vec);
    let (copy, _) = live.restore_final(Frame(80), None).expect("kept");
    let wrong = roots[&72];
    match copy.replay_to(&mut entries, Frame(80), wrong, &mut || true) {
        Err(RestoreError::RootMismatch { frame, got, want }) => {
            assert_eq!((frame, got, want), (Frame(80), Some(roots[&80]), wrong));
        }
        other => panic!("a root mismatch: {:?}", other.map(|c| c.frame())),
    }
    let (copy, _) = live.restore_final(Frame(80), None).expect("kept");
    let mut n = 0;
    let cancelled = copy.replay_to(&mut entries, Frame(80), roots[&80], &mut || {
        n += 1;
        n < 4
    });
    assert!(matches!(cancelled, Err(RestoreError::Cancelled)), "cancelled at the 4th frame");
    let (copy, _) = live.restore_final(Frame(80), None).expect("kept");
    let mut gappy = |f: Frame| (f != Frame(75)).then(|| s.entries_at(f).map(<[SignedEntry]>::to_vec)).flatten();
    assert!(matches!(
        copy.replay_to(&mut gappy, Frame(80), roots[&80], &mut || true),
        Err(RestoreError::Missing(Frame(75)))
    ));
}

/// L1's switch (re-solve step 4 track Q, part 2; replica.md 5.1): a root's `physics_global` is the id-free
/// `physics_hash` of the physics world it was taken from, not the whole-image check hash, and a cut import's physics
/// image carries the same value.
#[test]
fn a_root_s_physics_global_is_the_id_free_physics_hash() {
    let (live, _, roots) = finalized_pit(6 * K, 64);
    assert_eq!(roots.len(), 6);
    let global = live.world().world().physics_global();
    assert_eq!(global, Hash(live.physics().physics_hash().expect("hashed")), "the id-free hash");
    assert_ne!(global, Hash(live.physics().check_hash().expect("hashed").0), "not the whole image's");
}

/// M2 F1, design note 2.3's signing rules 2 and 3 over a real re-run (signatures every 8 frames, so 10 x N = 80): the
/// frames signed below `sign_below` before a late push stamped 60 arrives; after the swap, which of them are signed
/// again (their digest changed), with `settled` saying whether they lie below the horizon. Each re-signed root is the
/// oracle's at that frame.
fn re_signed_after_a_re_run(sign_below: u64, settled: bool) -> Vec<u64> {
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
    // As pe-agree holds them (rule 1: an entry applies only with every earlier one of its chain), the late push's
    // author's later pushes wait above the hole, and arrive with it.
    let late = late.expect("held back");
    let above = |e: &SignedEntry| e.entry.chain == late.entry.chain && e.entry.seq > late.entry.seq;
    let mut held: Vec<SignedEntry> = s.entries.values().flatten().filter(|e| above(e)).cloned().collect();
    s.entries.values_mut().for_each(|es| es.retain(|e| !above(e)));
    held.push(late);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let mut signed = BTreeMap::new();
    loop {
        let points = live.sig_points(Frame(sign_below), None, 100, &s);
        if points.is_empty() {
            break;
        }
        signed.extend(points.iter().map(|p| (p.frame.0, p.digest)));
    }
    let expected: Vec<u64> = (1..sign_below.div_ceil(K)).map(|i| i * K).collect();
    assert_eq!(signed.keys().copied().collect::<Vec<_>>(), expected, "every frame below {sign_below}, once");
    held.into_iter().for_each(|e| s.add(e));
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 1);
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, K);
    oracle.advance(Frame(present), &mut all);
    let horizon = settled.then_some(Frame(present));
    let mut again = Vec::new();
    loop {
        let points = live.sig_points(Frame(present - 2), horizon, 100, &s);
        if points.is_empty() {
            break;
        }
        for p in points {
            if let Some(before) = signed.get(&p.frame.0) {
                assert_ne!(*before, p.digest, "{:?} is signed again only with a new digest", p.frame);
                assert_eq!(Some(p.root), oracle.grid_root(p.frame), "the copy's root at {:?} is the oracle's", p.frame);
                again.push(p.frame.0);
            }
        }
    }
    again
}

// Rule 2: after a re-run, a changed frame that isn't settled is signed again only at multiples of 10 x N.
#[test]
fn after_a_re_run_only_every_tenth_signature_frame_is_signed_again() {
    assert_eq!(re_signed_after_a_re_run(100, false), vec![80]);
}

// Rule 3: once settled, every changed frame is signed again; but when more than 10 are due at once, only the
// multiples of 10 x N.
#[test]
fn settled_frames_are_signed_again_unless_more_than_ten_are_due() {
    assert_eq!(re_signed_after_a_re_run(100, true), vec![64, 72, 80, 88, 96]);
    assert_eq!(re_signed_after_a_re_run(150, true), vec![80]);
}

/// M3 (@fable-reviewer on F1b): a chain whose entries only a re-run's copy stepped still has its author here, so the
/// swap's records include it and no signature frame is passed without a record. The late push's author's whole chain
/// arrives late (everything it stamped below 100, the late push at 60 among it, and nothing after), so this replica
/// never steps one of its entries itself.
#[test]
fn a_chain_only_a_re_run_stepped_is_recorded_after_the_swap() {
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
    let late = late.expect("held back");
    let mine = |e: &SignedEntry| e.entry.chain == late.entry.chain;
    let mut held: Vec<SignedEntry> =
        s.entries.values().flatten().filter(|e| mine(e) && e.entry.stamp.0 < 100).cloned().collect();
    s.entries.values_mut().for_each(|es| es.retain(|e| !mine(e)));
    held.push(late.clone());
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 150, Some(0), None);
    held.into_iter().for_each(|e| s.add(e));
    let mut present = 150;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 1);
    live.advance(Frame(present + 2 * K), &mut s);
    assert_eq!(live.sig_counts().unrecorded, 0, "every signature frame has its record");
    let (heads, _) = live.heads_at(Frame(80)).expect("the swap's record at 80");
    assert!(heads.iter().any(|h| h.chain == late.entry.chain), "the late author's chain is in it: {heads:?}");
    let next = Frame((present / K + 1) * K);
    let (heads, _) = live.heads_at(next).expect("the live record after the swap");
    assert!(heads.iter().any(|h| h.chain == late.entry.chain), "and in the live one at {next:?}: {heads:?}");
}

/// M4 (@fable-reviewer on F1b): a set root taken between a vote's re-step and the finalize that reads its records
/// changes nothing that finalize does. At or above a swap's T the vote re-steps from T's held state and the finalize
/// takes its cached root, then re-bases on the floor from the vote's records; the set root here re-steps a set with
/// one chain an entry short. Two runs, one with the call, end alike, every entry's outcome included.
#[test]
fn a_set_root_between_a_vote_and_its_finalize_changes_nothing() {
    let run = |between: bool| {
        let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late.expect("held back"));
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let t = live.rerun_floor().expect("a swap frame");
        // Entries the cut includes are stamped above the left-out one, so the vote's re-step has records to keep.
        let at = t.0.div_ceil(K) * K + 4 * K;
        present = present.max(at + 2);
        live.advance(Frame(present), &mut s);
        // The cut leaves out an entry the live line stepped at or above T (one the vote voids), so the finalize
        // re-bases on the floor from the vote's records.
        let mut c = cut_at(&s, at / K + 1000, at);
        let left_out = (s.entries.values().flatten())
            .filter(|e| e.entry.stamp >= t && e.entry.stamp.0 < at && e.entry.seq > 1)
            .min_by_key(|e| (e.entry.stamp, e.entry.chain))
            .expect("an entry stepped at or above T")
            .clone();
        let before = (s.entries.values().flatten())
            .find(|e| e.entry.chain == left_out.entry.chain && e.entry.seq + 1 == left_out.entry.seq)
            .expect("its chain's entry before it");
        let i = c.heads.iter().position(|h| h.chain == left_out.entry.chain).expect("its head");
        c.heads[i] = ChainHead {
            chain: before.entry.chain,
            author: before.entry.author,
            seq: before.entry.seq,
            entry: before.id(),
        };
        let root = live.root_at_cut(&c, &mut s).expect("the vote's root");
        if between {
            let k = Frame(live.floor_frame().0.div_ceil(K) * K + K);
            assert!(k.0 <= present, "{k:?} is stepped");
            let mut heads = live.heads_at(k).expect("recorded").0.to_vec();
            let floor = live.floor_frame();
            let short = (s.entries.values().flatten())
                .filter(|e| e.entry.stamp >= floor && e.entry.stamp < k && e.entry.seq > 1)
                .find(|e| heads.iter().any(|h| h.chain == e.entry.chain && h.seq == e.entry.seq))
                .expect("an entry stepped between the floor and k");
            let before = (s.entries.values().flatten())
                .find(|e| e.entry.chain == short.entry.chain && e.entry.seq + 1 == short.entry.seq)
                .expect("its chain's entry before it");
            let i = heads.iter().position(|h| h.chain == short.entry.chain).expect("its head");
            heads[i] = ChainHead {
                chain: before.entry.chain,
                author: before.entry.author,
                seq: before.entry.seq,
                entry: before.id(),
            };
            let _ = live.root_of_set(k, &heads, &s);
        }
        let verdict = live.finalize(&FinalCut { cut: c, root, voters: vec![] }, &mut s);
        live.advance(Frame(present + 8), &mut s);
        let outcomes: Vec<_> = s.entries.values().flatten().map(|e| live.outcome(&e.id())).collect();
        (verdict, live.floor_frame(), live.vector().clone(), outcomes, live.grid_root(Frame((present + 8) / 8 * 8)))
    };
    assert_eq!(run(true), run(false));
}

/// (M2 F1c; @fable-reviewer's timing ask on F1b's fixes) What frame signatures cost a replica, measured, not asserted:
/// a 200-ball pit for 10 s with four authors pushing, where each cut the pushes stamped in the 8 frames below its last
/// two arrive late, so the live history rolls back through the signature frame below and re-steps it, taking its root
/// there (a re-step owes no root at a signature frame). Cuts finalize two cuts behind. The same run with no
/// signature frame in it is the baseline; after a warm-up run, each runs twice, alternating. Prints the whole run's
/// time and finalize's, and the time per signature point. Run in release: `cargo test -p pe-replica --release --test restore measure_frame_signature_costs --
/// --ignored --nocapture`.
#[test]
#[ignore = "a measurement (release)"]
fn measure_frame_signature_costs() {
    const TO: u64 = 600;
    let run = |sig_every: u64| {
        let keys = keys();
        let session = Session {
            seed: 11,
            origin: Pos::ORIGIN,
            preset: Preset::BallPit { balls: 200 },
            line: LINE,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"pe-agree's settings".to_vec(),
            members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
        };
        let world = m1_session(&session, BlobStore::default()).expect("the pit");
        let (all, _) = pushes_holding(&world, TO + 16, None);
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.sig_every = sig_every;
        let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        let mut s = Source::default();
        let mut pending: Vec<SignedEntry> = all.entries.values().flatten().cloned().collect();
        pending.sort_by_key(|e| e.entry.stamp);
        let mut next = 0;
        let mut add_below = |s: &mut Source, below: u64| {
            while next < pending.len() && pending[next].entry.stamp.0 < below {
                s.add(pending[next].clone());
                next += 1;
            }
        };
        let (mut fin_ns, mut sig_ns, mut points, mut rollbacks) = (0u128, 0u128, 0usize, 0usize);
        let mut voted = std::collections::VecDeque::new();
        let start = Instant::now();
        for (height, f) in (K..=TO).step_by(K as usize).enumerate() {
            add_below(&mut s, f.saturating_sub(10));
            live.advance(Frame(f - 2), &mut s);
            add_below(&mut s, f);
            if live.advance(Frame(f), &mut s).rolled_back_to.is_some() {
                rollbacks += 1;
            }
            let cut = cut_at(&s, height as u64 + 1, f);
            let root = live.root_at_cut(&cut, &mut s).expect("a root");
            voted.push_back(FinalCut { cut, root, voters: vec![] });
            if voted.len() > 2 {
                let fc = voted.pop_front().expect("one");
                let t = Instant::now();
                assert_eq!(live.finalize(&fc, &mut s), Finalized::Agreed);
                fin_ns += t.elapsed().as_nanos();
                let t = Instant::now();
                let p = live.sig_points(live.floor_frame(), None, 1, &s);
                sig_ns += t.elapsed().as_nanos();
                points += p.len();
            }
        }
        let total = start.elapsed();
        (total, fin_ns, sig_ns, points, rollbacks, live.sig_counts())
    };
    // A warm-up run first (the first run of the process is the slowest), then each variant twice, alternating.
    let _ = run(1_000_000);
    let rows = [
        ("no signatures, a", run(1_000_000)),
        ("sig_every 120, a", run(120)),
        ("no signatures, b", run(1_000_000)),
        ("sig_every 120, b", run(120)),
    ];
    let signed = rows[1].1;
    for (label, (total, fin, sig, points, rollbacks, counts)) in rows {
        println!(
            "MEASURED frame_signature_costs {label}: 200 balls, {TO} frames, {rollbacks} rollbacks: whole run {:.1} ms, \
             finalize {:.2} ms, sig_points {:.2} ms for {points} points ({:.3} ms each), counts {counts:?}",
            total.as_secs_f64() * 1e3,
            fin as f64 / 1e6,
            sig as f64 / 1e6,
            if points > 0 { sig as f64 / 1e6 / points as f64 } else { 0.0 },
        );
    }
    assert!(signed.3 > 0, "frames were signed");
}

/// A1's scene (the told row's member 1 at 4 ms, 2026-12-03,
/// @ticket:primordial-engine/v0-1-3-a-member-returning-from-40-s-dark-freezes): member 3's backlog from 60 lands with
/// the floor at 240, and a job re-runs it with swaps. Once its copy is within 24 frames of the present, a push of
/// another member stamped below the floor lands too: it rolls the live line back to the floor, and from there the
/// live line steps 2 frames an advance (as the present moves), so it stays below the swap the copy then parks. Returns
/// the replica, its source, the present, and the other members' pushes stamped from 144 to below the floor, held back
/// for the test to land.
fn a_swap_parked_above_the_live_line() -> (ReplicaImpl<PeWorld>, Source, u64, Vec<Vec<SignedEntry>>) {
    let (live, mut s, backlog, _) = backlog_pit(600, 3, 60);
    let m3 = keys().key(3);
    let others = |es: &Vec<SignedEntry>| es.iter().all(|e| e.entry.author != m3);
    let at = (s.entries.range(Frame(96)..Frame(140)).find(|(_, es)| others(es))).map(|(f, _)| *f);
    let late = s.entries.remove(&at.expect("another member's push near 100")).expect("checked");
    let more: Vec<Frame> =
        s.entries.range(Frame(144)..Frame(236)).filter(|(_, es)| others(es)).map(|(f, _)| *f).collect();
    let more: Vec<Vec<SignedEntry>> = more.iter().map(|f| s.entries.remove(f).expect("checked")).collect();
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 240, Some(0), None);
    for e in backlog {
        s.add(e);
    }
    let mut present = 240;
    while live.rerun_frame().is_none_or(|f| f.0 + 24 < present) && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 0, "the copy hasn't parked yet");
    for e in late {
        s.add(e);
    }
    live.set_budget(Duration::from_millis(1));
    present += 2;
    live.advance(Frame(present), &mut s);
    assert!(live.frame().0 < present - 20, "rolled back to the floor: live {:?}, present {present}", live.frame());
    (live, s, present, more)
}

/// A1, the control (@engine-architect): while the live line stays below the swap the copy parked, the swap is not
/// installed and the job is not thrown away: no stale install, no new job, and the push that landed below the copy
/// waits as the follow-up. Before A1 the swap was taken at once, `Stale` (its frame above the live frame), and a new
/// job re-ran the whole backlog from its base.
#[test]
fn a_swap_parked_above_the_live_line_is_not_installed_while_the_line_stays_below_it() {
    let (mut live, mut s, mut present, mut more) = a_swap_parked_above_the_live_line();
    more.reverse();
    // A further push below the floor every other advance rolls the live line back to the floor again before it
    // reaches the parked swap's frame.
    for i in 0..2 * more.len() {
        if i % 2 == 0 {
            for e in more.pop().expect("one left") {
                s.add(e);
            }
        }
        present += 2;
        live.advance(Frame(present), &mut s);
        let counts = live.reruns();
        assert_eq!(
            (counts.started, counts.swaps, counts.install_failed),
            (1, 0, 0),
            "present {present}, live {:?}, copy {:?}: {counts:?}",
            live.frame(),
            live.rerun_frame()
        );
        let followup = live.rerun_reads().and_then(|(_, f)| f);
        assert!(followup.is_some(), "the push below the copy waits as the follow-up: {:?}", live.rerun_reads());
    }
    assert!(live.rerun_frame().is_some_and(|f| f > live.frame()), "the copy parked above the live line");
}

/// A1 (the told row's member 1 at 4 ms): a swap the copy parked above a live line that a change rolled back is
/// installed once the live line has stepped back up to it: one job, one swap, nothing stale, and the follow-up then
/// brings in the push that rolled the live line back. The live line ends at the oracle's state.
#[test]
fn a_swap_parked_above_a_rolled_back_live_line_is_installed_once_the_line_reaches_it() {
    let (mut live, mut s, mut present, more) = a_swap_parked_above_the_live_line();
    for e in more.into_iter().flatten() {
        s.add(e);
    }
    for _ in 0..10 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    // The live line catches up: 8 frames an advance.
    live.set_budget(Duration::from_millis(133));
    while live.reruns().swaps == 0 && present < 800 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.started), (1, 0, 1), "{counts:?}");
    while !live.rerun_idle() && present < 1200 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    for _ in 0..200 {
        if live.frame().0 >= present {
            break;
        }
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.frame().0, present, "the live line caught up");
    let counts = live.reruns();
    assert!(live.rerun_idle(), "the follow-up ran: {counts:?}");
    assert_eq!((counts.install_failed, counts.failed, counts.missed), (0, 0, 0), "{counts:?}");
    let (mut oracle, mut all, _) = small_pit(600, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the backlog and the push");
    let g = present / K * K;
    assert_eq!(live.grid_root(Frame(g)), oracle.grid_root(Frame(g)));
}

/// B1's scene (the told row, 2026-12-03): member 3's backlog from 60 arrives oldest first, as pe-agree relays it, with
/// the floor at 800: up to 400 at once, then 2 frames of stamps an advance (the present moves 2), the source's horizon
/// at the arrival edge. The copy (8 frames an advance) passes the edge near 510, so what arrives after lands below it
/// and waits for the follow-up. `far`: a push of another member stamped at 150 is held back, and lands once the copy
/// is more than 8 of its states (480 frames) past it. Returns, after the first follow-up's swap, the replica, the
/// first follow-up's change, its base, and the oracle's agreement at the end.
fn a_backlog_arriving_behind_the_copy(far: bool) -> (ReplicaImpl<PeWorld>, Frame, Frame) {
    const TO: u64 = 1100;
    let (live, mut s, backlog, _) = backlog_pit(TO, 3, 60);
    let m3 = keys().key(3);
    let at = (s.entries.range(Frame(144)..Frame(160)).find(|(_, es)| es.iter().all(|e| e.entry.author != m3)))
        .map(|(f, _)| *f)
        .expect("another member's push near 150");
    let mut held = far.then(|| s.entries.remove(&at).expect("checked"));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 800, Some(0), None);
    let mut backlog: std::collections::VecDeque<SignedEntry> = backlog.into();
    let (mut present, mut edge) = (800, 400);
    let (mut followup, mut base) = (None, None);
    let mut swaps = 0;
    while present < 3000 {
        while backlog.front().is_some_and(|e| e.entry.stamp.0 < edge) {
            s.add(backlog.pop_front().expect("checked"));
        }
        s.horizon = Some(Frame(edge));
        if far && live.rerun_frame().is_some_and(|f| f.0 > at.0 + 8 * 60 + 60) {
            for e in held.take().into_iter().flatten() {
                s.add(e);
            }
        }
        present += 2;
        edge += 2;
        live.advance(Frame(present), &mut s);
        if followup.is_none() {
            followup = live.rerun_reads().and_then(|(_, f)| f);
        }
        let counts = live.reruns();
        if counts.swaps > swaps {
            swaps = counts.swaps;
            if swaps == 2 {
                base = live.last_rerun().map(|d| d.base);
            }
        }
        if backlog.is_empty() && held.is_none() && live.rerun_idle() && swaps >= 2 {
            break;
        }
    }
    let (followup, base) = (followup.expect("a follow-up queued"), base.expect("the follow-up swapped"));
    for _ in 0..400 {
        if live.frame().0 >= present {
            break;
        }
        live.advance(Frame(present), &mut s);
    }
    let (mut oracle, mut all, _) = small_pit(TO, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the whole backlog: {:?}", live.reruns());
    let g = present / K * K;
    assert_eq!(live.grid_root(Frame(g)), oracle.grid_root(Frame(g)));
    (live, followup, base)
}

/// B1 (the told row's chain of follow-ups, each from base 6): the copy outruns a backlog that arrives oldest first,
/// so the rest of it waits for a follow-up, whose change is near the arrival edge. The follow-up starts from the
/// copy's state kept at or below its change (one a second), not from the first job's base, which a swap that hands
/// over only the copy's newest 8 states left it before.
#[test]
fn a_follow_up_behind_a_copy_that_outran_the_backlog_starts_near_its_change() {
    let (live, followup, base) = a_backlog_arriving_behind_the_copy(false);
    println!("follow-up from {followup:?}, base {base:?}: {:?}", live.reruns());
    assert!(followup.0 > 400, "the copy passed the arrival edge: {followup:?}");
    assert!(
        base.0 + 60 >= followup.0 && base <= followup,
        "the follow-up's base {base:?} for its change at {followup:?}"
    );
}

/// B1's fallback (@engine-architect): a change that lands far below the pinned state, more than the copy's 8 states
/// behind it, has no handed-over state at or below it. Its follow-up starts from the base search's choice, counted in
/// `followup_unpinned`, and the live line still ends at the oracle's state.
#[test]
fn a_change_far_below_the_pinned_state_falls_back_to_the_base_search_counted() {
    let (live, followup, base) = a_backlog_arriving_behind_the_copy(true);
    let counts = live.reruns();
    println!("follow-up from {followup:?}, base {base:?}: {counts:?}");
    assert!(counts.followup_unpinned >= 1, "the fallback is counted: {counts:?}");
    assert_eq!((counts.failed, counts.no_base, counts.install_failed), (0, 0, 0), "{counts:?}");
}

/// What [`a_late_push_below_t_after_the_swap`] saw: the last frame that went final, each change of a cut's verdict as
/// (height, frame, verdict), and the present.
struct Finalizing {
    last: u64,
    verdicts: Vec<(u64, u64, Finalized)>,
    present: u64,
}

/// How [`a_late_push_below_t_after_the_swap`] asks for my roots, as pe-agree would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asks {
    /// Only the cut agreement waits on, again each advance (my vote is the one it needs).
    One,
    /// That cut, and the next two voted on while it waits (pipelining).
    Pipelined,
    /// That cut, re-proposed at a later frame each 120 frames it waits (a new view at the same height).
    Views,
}

/// C's scene (the told row's member 1 at 4 ms, final 3324 for good, 2026-12-03): member 3's backlog from 60 lands with
/// the floor at `floor` (1000 or 3000) and is re-run and swapped in at T, about a third of the floor above it. Then
/// another member's push stamped just above the floor lands: below T, so a job re-runs it, and until that job's swap
/// only its copy can root a cut that holds the push, below T or at or above it. Cuts are proposed `lag` frames behind
/// the present (each holding every entry) and finalized as my root comes, as pe-agree asks again after `NotReady`;
/// `asks` says what else is asked meanwhile. Once a cut the copy rooted went final, one more push lands just above
/// that floor (@fable-reviewer: a change at a floor with no state).
fn a_late_push_below_t_after_the_swap(
    floor: u64,
    lag: u64,
    asks: Asks,
    live: impl FnOnce(ReplicaImpl<PeWorld>) -> ReplicaImpl<PeWorld>,
) -> (ReplicaImpl<PeWorld>, Source, Finalizing) {
    let (fresh, mut s, backlog, _) = backlog_pit(floor + 1400, 3, 60);
    let m3 = keys().key(3);
    let other = |s: &Source, from: u64, to: u64| {
        (s.entries.range(Frame(from)..Frame(to)).find(|(_, es)| es.iter().all(|e| e.entry.author != m3)))
            .map(|(f, _)| *f)
            .expect("another member's push")
    };
    let q = other(&s, floor + 4, floor + 40);
    let late = s.entries.remove(&q).expect("checked");
    let r = other(&s, floor + 60, floor + 100);
    let mut more = Some(s.entries.remove(&r).expect("checked"));
    let mut live = live(fresh.with_reruns().with_swaps(15));
    drive(&mut live, &mut s, floor, Some(0), None);
    for e in backlog {
        s.add(e);
    }
    let mut present = floor;
    while live.reruns().swaps == 0 && present < 2 * floor {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("swapped");
    assert!(q < t && q.0 > floor, "the push at {q:?} is below T {t:?}, above the floor");
    for e in late {
        s.add(e);
    }
    let (mut last, mut height) = (floor, floor / K);
    let mut waiting: Option<(Cut, u64)> = None;
    let mut verdicts = Vec::new();
    while present < 2 * floor + 1400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        while last + K + lag <= present {
            let h = height + 1;
            let (cut, since) = waiting.get_or_insert_with(|| (cut_at(&s, h, last + K), present)).clone();
            let f = cut.at.frame.0;
            let verdict = match live.root_at_cut(&cut, &mut s) {
                Ok(root) => live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s),
                Err(RootError::Pending) => {
                    match asks {
                        Asks::One => {}
                        Asks::Pipelined => {
                            for g in 1..=2 {
                                if f + g * K + lag <= present {
                                    let next = cut_at(&s, h + g, f + g * K);
                                    let _ = live.root_at_cut(&next, &mut s);
                                }
                            }
                        }
                        Asks::Views => {
                            let newer = (present - lag) / K * K;
                            if present > since + 120 && newer > f {
                                waiting = Some((cut_at(&s, h, newer), present));
                            }
                        }
                    }
                    break;
                }
                // The backstop's answer: rung 2 repairs it (no ladder here, so the run stops).
                Err(RootError::Damaged) => Finalized::Damaged,
                Err(e) => panic!("cut {h} at {f}: {e:?}"),
            };
            if verdicts.last().is_none_or(|(g, _, v)| *g != h || *v != verdict) {
                verdicts.push((h, f, verdict));
            }
            match verdict {
                Finalized::Agreed => (last, height, waiting) = (f, h, None),
                _ => break,
            }
        }
        if verdicts.iter().any(|(_, _, v)| *v == Finalized::NotReady)
            && last > floor
            && let Some(es) = more.take()
        {
            for e in es {
                s.add(e);
            }
        }
        if verdicts.last().is_some_and(|(_, _, v)| *v == Finalized::Damaged) {
            break;
        }
        if live.rerun_idle() && live.rerun_floor().is_none() && last + lag + 64 >= present && present > floor + 1000 {
            break;
        }
    }
    (live, s, Finalizing { last, verdicts, present })
}

/// C(1) (the told row's member 1 at 4 ms, 2026-12-03): a cut rooted by a follow-up's copy before that follow-up's
/// swap went final from what the last swap left: below T with the last copy's vector, which lacks the late push; at or
/// above T with no state for its floor at all, and the clear at or above T left no re-run to give one. With agreement
/// waiting on this member's vote for that one cut, every later covered cut stayed `Pending` for good, unseen by the
/// backstop (red at floor 3000: final 3960 with the present at 7400, stranded 0). Such a cut now waits for that job's
/// swap, then goes final below its T. Under each way of asking, every cut goes final to the present, none damaged or
/// stranded, and the live line ends at the oracle's state.
#[test]
fn a_cut_a_follow_up_s_copy_rooted_goes_final_only_after_its_swap() {
    for (floor, lag, asks) in [
        (1000, 16, Asks::One),
        (1000, 240, Asks::One),
        (3000, 16, Asks::One),
        (3000, 16, Asks::Pipelined),
        (3000, 16, Asks::Views),
    ] {
        let (mut live, mut s, seen) = a_late_push_below_t_after_the_swap(floor, lag, asks, |r| r);
        let counts = live.reruns();
        let at = format!("floor {floor} lag {lag} {asks:?}");
        println!("{at}: final to {} at present {}: {counts:?}", seen.last, seen.present);
        for v in seen.verdicts.iter().filter(|(_, _, v)| *v != Finalized::Agreed) {
            println!("  {v:?}");
        }
        assert!(seen.last + lag + 64 >= seen.present, "{at}: finality reached the present: {counts:?}");
        let ok = |v: &Finalized| matches!(v, Finalized::Agreed | Finalized::NotReady);
        assert!(seen.verdicts.iter().all(|(_, _, v)| ok(v)), "{at}: {:?}", seen.verdicts);
        assert_eq!((counts.stranded, counts.stranded_alone, counts.failed), (0, 0, 0), "{at}: {counts:?}");
        let present = seen.present + 2;
        for _ in 0..400 {
            if live.frame().0 >= present {
                break;
            }
            live.advance(Frame(present), &mut s);
        }
        let (mut oracle, mut all, _) = small_pit(floor + 1400, 16, 10_000, None, None);
        oracle.advance(Frame(present), &mut all);
        assert_eq!(live.vector(), oracle.vector(), "{at}: the live line holds the backlog and both pushes");
    }
}

/// C(2), the backstop on its own (@engine-architect, @fable-reviewer): with C(1) off, C(1)'s scene reaches the told
/// row's terminal state, a covered cut over a floor with no state, while agreement re-proposes the waiting height in
/// new views. Those cuts are counted stranded and answered `Damaged` for rung 2, never `Pending` for good with
/// stranded 0. Nothing that runs brings back a floor's state, and a running job counts as able to change a cut only if
/// its base is at or below the cut.
#[test]
fn a_cut_over_a_floor_with_no_state_is_counted_stranded_not_pending_for_good() {
    let (live, _, seen) = a_late_push_below_t_after_the_swap(3000, 16, Asks::Views, |r| r.without_final_waits());
    let counts = live.reruns();
    println!("final to {} at present {}: {counts:?}", seen.last, seen.present);
    for v in seen.verdicts.iter().filter(|(_, _, v)| *v != Finalized::Agreed) {
        println!("  {v:?}");
    }
    assert!(counts.stranded >= 1, "the stranded run was counted: {counts:?}");
    assert!(seen.verdicts.iter().any(|(_, _, v)| *v == Finalized::Damaged), "and sent to rung 2: {:?}", seen.verdicts);
}
