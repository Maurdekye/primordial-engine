//! v0.1.3 part (1), P3: the re-run job ([`pe_replica::rerun::RerunJob`]), driven synchronously: it steps the fed
//! entries to the state a replica that held them all from the start has, roots wanted cuts only where its vector
//! matches theirs, restarts from its own kept state for a frame fed after it passed it, and holds at the horizon.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::offloop::OffLoop;
use pe_replica::rerun::{Fed, RerunJob};
use pe_replica::vector::Vector;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, CutRef, DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Pos, Replica, SignedEntry,
};
use pe_world::components::{RigidBody, body_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

#[derive(Default, Clone)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }

    fn set(&self, f: u64) -> Vec<SignedEntry> {
        self.entries.get(&Frame(f)).cloned().unwrap_or_default()
    }

    /// The vector of everything stamped below `k`, each stepped at its stamp.
    fn vector_below(&self, k: u64) -> Vector {
        let mut v = Vector::default();
        for (&f, es) in self.entries.range(..Frame(k)) {
            v.fold_entries(f, es);
        }
        v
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
}

/// The 24-ball pit with four members.
fn pit() -> World {
    let keys = TestKeys::new(9, 4);
    let s = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 24 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    m1_session(&s, BlobStore::default()).expect("the pit")
}

/// Every 6 frames a member, in turn, pushes a ball: all of them (the oracle's), and the same without the push stamped
/// at `late` (the live line's until it arrives), with that push.
fn pushes(world: &World, to: u64, late: u64) -> (Source, Source, SignedEntry) {
    let balls: Vec<ObjectId> =
        world.store().iter::<RigidBody>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let keys = TestKeys::new(9, 4);
    let mut builders: Vec<EntryBuilder> = (0..4).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let (mut all, mut without, mut held) = (Source::default(), Source::default(), None);
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for (n, f) in (6..to).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        let e = builders[n % 4].next(Class::Input, Frame(f), Bytes::from(input.encode()));
        all.add(e.clone());
        if f == late {
            held = Some(e);
        } else {
            without.add(e);
        }
    }
    (all, without, held.expect("a push at the late frame"))
}

fn replica(world: World) -> ReplicaImpl<PeWorld> {
    replica_with(world, |_| {})
}

fn replica_with(world: World, set: impl FnOnce(&mut ReplicaConfig)) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    set(&mut config);
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

/// A replica that held `s` from the start, at `to`.
fn oracle(world: &World, s: &Source, to: u64) -> ReplicaImpl<PeWorld> {
    let mut r = replica(world.clone());
    let mut s = s.clone();
    r.advance(Frame(to), &mut s);
    r
}

/// A job on a copy at frame 0, keeping a state every 16 frames.
fn job(world: &World) -> RerunJob<PeWorld> {
    let live = replica(world.clone());
    RerunJob::new(OffLoop::of_present(&live, None).expect("a copy"), 16, 64)
}

fn feed(job: &mut RerunJob<PeWorld>, s: &Source, from: u64, to: u64) -> Vec<Fed> {
    (from..to).map(|f| job.feed(Frame(f), s.set(f), Frame(to)).expect("fed")).collect()
}

fn cut(f: u64) -> CutRef {
    CutRef { line: LINE, height: f / K, frame: Frame(f) }
}

/// The job steps the fed entries, the late push among them, to the state a replica that held them all from the start
/// has: the same root at 120 and the same vector. Before the push (its cut at 24) the copy's root is also the live
/// line's (@engine-architect: the copy reproduces the live line before it diverges).
#[test]
fn the_job_steps_the_fed_entries_to_the_oracle_s_state() {
    let world = pit();
    let (all, without, _) = pushes(&world, 140, 30);
    let mut want = oracle(&world, &all, 120);
    let mut live = oracle(&world, &without, 120);
    let mut job = job(&world);
    assert!(feed(&mut job, &all, 0, 120).iter().all(|f| *f == Fed::Queued));
    job.want(cut(24), without.vector_below(24));
    let report = job.step(1_000).expect("stepped");
    assert_eq!((report.frame, report.stepped, report.parked), (Frame(120), 120, true));
    assert_eq!(job.copy().root(), Some((Frame(120), want.grid_root(Frame(120)).expect("a root"))));
    assert_eq!(job.vector(), want.vector());
    assert_eq!(job.take_roots(), [(cut(24), live.grid_root(Frame(24)).expect("the live line's root"))]);
    assert_eq!(job.copy().faults(), 0);
}

/// A wanted cut gets the copy's root only where its set's vector is the copy's at its frame (engine-architect, fable):
/// the cut at 64 holding the late push gets it, also asked after the copy passed it; one at 48 whose set lacks the
/// push is the live line's, never the job's, and counts as unmatched here.
#[test]
fn wanted_cuts_get_the_copy_s_root_only_where_its_vector_matches() {
    let world = pit();
    let (all, without, _) = pushes(&world, 140, 30);
    let mut want = oracle(&world, &all, 120);
    let mut job = job(&world);
    feed(&mut job, &all, 0, 120);
    job.want(cut(64), all.vector_below(64));
    job.want(cut(48), without.vector_below(48));
    job.step(1_000).expect("stepped");
    job.want(cut(96), all.vector_below(96));
    let roots: BTreeMap<CutRef, Hash> = job.take_roots().into_iter().collect();
    assert_eq!(roots.len(), 2, "{roots:?}");
    assert_eq!(roots[&cut(64)], want.grid_root(Frame(64)).expect("a root"));
    assert_eq!(roots[&cut(96)], want.grid_root(Frame(96)).expect("a root"));
    assert_eq!(job.unmatched, 1, "the cut without the push");
}

/// A cut asked for after the copy passed its frame without the late push the cut's set holds (the push not fed yet)
/// is kept, not dropped: once the push is fed, the copy restarts below it, passes it with the set's vector and roots
/// it. The live thread asks for a cut once per job, so a dropped one stayed `Pending` for good: pe-app's dark row
/// stalled at 654 about one run in four (2026-12-01), on whether a cut's ask or the late frame reached the job first.
#[test]
fn a_cut_asked_for_before_its_late_entry_is_fed_is_rooted_after_the_restart() {
    let world = pit();
    let (all, without, _) = pushes(&world, 140, 30);
    let mut want = oracle(&world, &all, 120);
    let mut job = job(&world);
    feed(&mut job, &without, 0, 120);
    job.step(1_000).expect("stepped");
    job.want(cut(64), all.vector_below(64));
    assert_eq!((job.take_roots(), job.unmatched), (vec![], 1), "passed without the push");
    assert_eq!(job.feed(Frame(30), all.set(30), Frame(120)).expect("fed"), Fed::Restarted(Frame(16)));
    job.step(1_000).expect("stepped");
    assert_eq!(job.take_roots(), [(cut(64), want.grid_root(Frame(64)).expect("a root"))]);
    assert_eq!(job.vector(), want.vector());
}

/// A frame fed after the copy passed it restarts the copy from its own newest kept state at or below it (fable's
/// point 3), and the job then reaches the oracle's state. The same set fed again restarts nothing.
#[test]
fn a_frame_fed_after_the_copy_passed_it_restarts_from_its_own_kept_state() {
    let world = pit();
    let (all, without, _) = pushes(&world, 140, 30);
    let mut want = oracle(&world, &all, 120);
    let mut job = job(&world);
    feed(&mut job, &without, 0, 120);
    // Only to 80 before the push arrives.
    assert_eq!(job.step(80).expect("stepped").frame, Frame(80));
    assert_eq!(job.feed(Frame(24), without.set(24), Frame(120)).expect("fed"), Fed::Queued, "the same set");
    assert_eq!(job.feed(Frame(30), all.set(30), Frame(120)).expect("fed"), Fed::Restarted(Frame(16)));
    assert_eq!(job.frame(), Frame(16));
    let report = job.step(1_000).expect("stepped");
    assert_eq!(report.frame, Frame(120));
    assert_eq!(job.copy().root(), Some((Frame(120), want.grid_root(Frame(120)).expect("a root"))));
    assert_eq!(job.vector(), want.vector());
    assert_eq!(job.restarts, 1);
}

/// With no kept state of its own at or below the change, the job answers `Missed` and steps on unchanged: the live
/// thread starts a new job from a base of its own.
#[test]
fn a_change_below_every_kept_state_of_the_copy_is_missed() {
    let world = pit();
    let (all, without, _) = pushes(&world, 140, 30);
    let mut live = replica(world.clone());
    let mut s = without.clone();
    live.advance(Frame(40), &mut s);
    let mut job = RerunJob::new(OffLoop::of_present(&live, None).expect("a copy"), 16, 64);
    assert_eq!(job.kept_states(), [Frame(40)]);
    assert_eq!(job.feed(Frame(30), all.set(30), Frame(80)).expect("fed"), Fed::Missed(Frame(30)));
    assert_eq!(job.frame(), Frame(40));
}

/// P4 step 1: with a swap window of 15 frames, the job parks at the first cut-grid frame within 15 frames of the present
/// (112 for a present of 120) and hands over the swap: the oracle's root there, its vector, every cut-grid frame it
/// passed (from 8 to 112), and the records of the entries it stepped. It steps no more after.
#[test]
fn the_job_parks_at_the_swap_frame_and_hands_over_its_state() {
    let world = pit();
    let (all, _, _) = pushes(&world, 140, 30);
    let mut want = oracle(&world, &all, 120);
    let mut job = job(&world);
    job.set_swap_within(Some(15));
    feed(&mut job, &all, 0, 120);
    let report = job.step(1_000).expect("stepped");
    assert_eq!((report.frame, report.parked), (Frame(112), true));
    let swap = job.take_swap().expect("the swap");
    assert_eq!(swap.frame(), Frame(112));
    assert_eq!(Some(swap.root()), want.grid_root(Frame(112)));
    assert_eq!(swap.vector(), &all.vector_below(112));
    let passed: Vec<u64> = swap.passed().iter().map(|(f, ..)| f.0).collect();
    assert_eq!(passed, (8..=112).step_by(8).collect::<Vec<u64>>());
    let late = all.set(30)[0].id();
    assert!(swap.record_entries().contains(&(Frame(30), late)), "the late push's record");
    assert_eq!(job.step(1_000).expect("stepped").stepped, 0, "parked for good");
}

/// With a session's settings (`ReplicaConfig::skip_unsigned_roots`) the copy takes a root only where one is read: at the
/// signature frames (every 40), at the states it keeps (every 16) and where it may swap (from 105 on); also at a cut
/// asked for. Each is the root of a line that takes one at every cut, and the swap hands over the same state. Red with a
/// root at every cut: 24, 56, 72, 88 and 104 have one too.
#[test]
fn the_copy_takes_a_root_only_where_one_is_read() {
    let world = pit();
    let (all, _, _) = pushes(&world, 140, 30);
    let mut every = oracle(&world, &all, 120);
    let mut run = |skip: bool, asked: Option<u64>| {
        let live = replica_with(world.clone(), |c| (c.skip_unsigned_roots, c.sig_every) = (skip, 40));
        let mut job = RerunJob::new(OffLoop::of_present(&live, None).expect("a copy"), 16, 64);
        job.set_swap_within(Some(15));
        if let Some(f) = asked {
            job.want(cut(f), all.vector_below(f));
        }
        feed(&mut job, &all, 0, 120);
        assert_eq!(job.step(1_000).expect("stepped").frame, Frame(112));
        let roots = job.take_roots();
        let swap = job.take_swap().expect("the swap");
        assert_eq!(swap.vector(), &all.vector_below(112));
        let passed: BTreeMap<u64, Hash> = swap.passed().iter().map(|(f, _, root)| (f.0, *root)).collect();
        assert!(passed.iter().all(|(f, root)| every.grid_root(Frame(*f)) == Some(*root)), "skip {skip}: {passed:?}");
        (passed.into_keys().collect::<Vec<u64>>(), swap.root(), roots)
    };
    let (whole, root, _) = run(false, None);
    assert_eq!(whole, (8..=112).step_by(8).collect::<Vec<u64>>(), "a root at every cut");
    assert_eq!(run(true, None), (vec![16, 32, 40, 48, 64, 80, 96, 112], root, vec![]));
    let (passed, _, roots) = run(true, Some(56));
    assert_eq!(passed, [16, 32, 40, 48, 56, 64, 80, 96, 112], "and the cut asked for");
    assert_eq!(roots, [(cut(56), every.grid_root(Frame(56)).expect("a root"))]);
}

/// The hold: the copy never steps at or past the horizon while a backlog may still arrive below it (fable's point 4).
#[test]
fn the_copy_holds_at_the_horizon_until_it_is_lifted() {
    let world = pit();
    let (all, _, _) = pushes(&world, 140, 30);
    let mut job = job(&world);
    feed(&mut job, &all, 0, 120);
    job.set_hold(Some(Frame(40)));
    let r = job.step(1_000).expect("stepped");
    assert_eq!((r.frame, r.parked), (Frame(40), false));
    job.set_hold(None);
    assert_eq!(job.step(1_000).expect("stepped").frame, Frame(120));
}
