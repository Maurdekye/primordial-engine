//! S7 row 4b, piece 2: restore at an old final cut. First, the measurement its store's spacing comes from: what one
//! kept cut costs on the M1 ball pit (the canonical transfer, plus the world bytes it doesn't share with the previous
//! kept cut, since a world save is copy-on-write), and how long a copy takes to replay one spacing of final entries.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_replica::l4dry::Decided;
use pe_replica::mock::MockClock;
use pe_replica::offloop::{OffLoop, RestoreError};
use pe_replica::rerun::RerunDone;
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
    /// How many frames `entries_for_cut` gave (C's fold row).
    reads: std::cell::Cell<u64>,
    /// At a chain's head, `entries_for_cut` gives only the entry the cut names (C's fork rows: an equivocating
    /// author's two entries at one seq). Off unless a test sets it.
    named_heads: bool,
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
        self.reads.set(self.reads.get() + 1);
        let all = self.entries_at(frame)?;
        if frame >= cut.at.frame {
            return Some(all.to_vec());
        }
        let hidden = self.hidden.filter(|(from, _)| cut.at.frame >= *from).map(|(_, e)| e);
        // At a chain's head the cut names its entry: of an equivocating author's two at that seq, the cut's own.
        let named = |e: &SignedEntry| {
            !self.named_heads
                || cut
                    .heads
                    .iter()
                    .find(|h| h.chain == e.entry.chain)
                    .is_none_or(|h| h.seq != e.entry.seq || h.entry == e.id())
        };
        let inc = |e: &&SignedEntry| cut.includes(&e.entry.chain, e.entry.seq) && Some(e.id()) != hidden && named(e);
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

/// The re-sim frame budget item's costs (@ticket:primordial-engine/re-simulation-frame-budget-a-long-re-simulation-o;
/// run alone, release: `cargo test -p pe-replica --release --locked --test restore -- --ignored --nocapture
/// measure_resim_costs`). For each pit size (`PE_RESIM_BALLS`, default 200,500), the pushed pit: (1) 600 live frames
/// stepped one at a time, voting at every cut and finalizing 20 cuts back: the ordinary frame's and the cut root's
/// cost; (2) inline rollbacks D frames deep (a change reported D frames back, re-stepped on this thread): their cost;
/// (3) a copy of the present built and stepped 300 frames off the live replica: its build and its replay speed.
#[test]
#[ignore = "a measurement: run alone, in release"]
fn measure_resim_costs_on_the_ball_pit() {
    fn stats(v: &mut [f64]) -> String {
        v.sort_by(f64::total_cmp);
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        format!("mean {mean:.3} p50 {:.3} p95 {:.3} max {:.3} ms (n {})", at(0.5), at(0.95), at(1.0), v.len())
    }
    let sizes = std::env::var("PE_RESIM_BALLS").unwrap_or_else(|_| "200,500".into());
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
        let world = m1_session(&session, BlobStore::default()).expect("the pit");
        let mut s = pushes(&world, 2400);
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        live.set_budget(Duration::from_secs(600));
        live.advance(Frame(300), &mut s);
        // (1) Ordinary frames and cut roots.
        // A cut frame's step takes the cut's root (the live root, later reused by `root_at_cut`), so cut frames and
        // ordinary frames are kept apart: the threshold's two terms.
        let (mut steps, mut cut_steps, mut roots) = (Vec::new(), Vec::new(), Vec::new());
        let mut voted = std::collections::VecDeque::new();
        for f in 301..=900u64 {
            let t = Instant::now();
            live.advance(Frame(f), &mut s);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            if f.is_multiple_of(K) {
                cut_steps.push(ms)
            } else {
                steps.push(ms)
            }
            if f.is_multiple_of(K) {
                let cut = cut_at(&s, f / K, f);
                let t = Instant::now();
                let root = live.root_at_cut(&cut, &mut s).expect("a root");
                roots.push(t.elapsed().as_secs_f64() * 1e3);
                voted.push_back(FinalCut { cut, root, voters: vec![] });
                if voted.len() > 20 {
                    let fc = voted.pop_front().expect("one");
                    assert_eq!(live.finalize(&fc, &mut s), Finalized::Agreed);
                }
            }
        }
        let hz = pe_seams::SimRate::DEFAULT.hz();
        println!("MEASURED {n} balls at {hz} Hz: an ordinary live frame {}", stats(&mut steps));
        println!("MEASURED {n} balls: a live cut frame (it takes the root) {}", stats(&mut cut_steps));
        println!("MEASURED {n} balls: a cut's root asked after its frame (a lookup) {}", stats(&mut roots));
        // (2) Inline rollbacks, D frames deep, three of each.
        for d in [2u64, 5, 10, 30, 60, 120] {
            let mut times = Vec::new();
            for _ in 0..3 {
                s.changed = Some(Frame(900 - d));
                let t = Instant::now();
                let out = live.advance(Frame(900), &mut s);
                times.push(t.elapsed().as_secs_f64() * 1e3);
                assert!(out.rolled_back_to.is_some_and(|k| k.0 <= 900 - d), "{d}: {out:?}");
            }
            println!("MEASURED {n} balls: an inline rollback {d:>3} frames deep {}", stats(&mut times));
        }
        // (4) R3's split (@engine-architect): a root's parts at the live frame, and what a check off the live thread
        // would cost this thread instead (an image with its registry snapshot, a world save).
        let mut parts: [Vec<f64>; 5] = Default::default();
        for f in 901..=940u64 {
            live.advance(Frame(f), &mut s);
            let p = live.measure_root_parts().expect("the parts");
            for (v, d) in parts.iter_mut().zip(p) {
                v.push(d.as_secs_f64() * 1e3);
            }
        }
        let names = ["rows", "write_physics", "tree hash", "image + registry", "world save"];
        for (name, v) in names.iter().zip(parts.iter_mut()) {
            println!("MEASURED {n} balls: a root's {name} {}", stats(v));
        }
        // (3) A copy of the present, built and stepped 300 frames off the live replica.
        let t = Instant::now();
        let mut copy = OffLoop::of_present(&live, None).expect("a copy");
        let built = t.elapsed().as_secs_f64() * 1e3;
        let start = copy.frame().0;
        let t = Instant::now();
        while copy.frame().0 < start + 300 {
            let entries = s.entries_at(copy.frame()).unwrap_or_default();
            for e in apply_order(entries.iter(), <PeWorld as WorldModel>::phase) {
                copy.apply(e).expect("applied");
            }
            copy.end_frame().expect("stepped");
        }
        let replay = t.elapsed().as_secs_f64() * 1e3;
        let per = replay / 300.0;
        println!(
            "MEASURED {n} balls: a copy built in {built:.1} ms; 300 frames replayed in {replay:.0} ms ({per:.3} ms a frame,              {:.1}x real time)",
            (1000.0 / f64::from(hz)) / per
        );
        assert_eq!(live.faults(), 0);
    }
}

/// The re-sim records (replica.md 4.4, R4; @ticket:primordial-engine/re-simulation-frame-budget-a-long-re-simulation-o):
/// a late change 40 frames back, re-stepped on the driver's thread under a call budget of 8 frames, is one inline
/// re-simulation from its keyframe. It yields each call it isn't back where it was, ends finished once it is, and the
/// late change it came from is reported with how far behind the present it landed. A replay or import ending one early
/// is `resim.rs`'s rows.
#[test]
fn an_inline_rollback_is_one_record_that_yields_each_call_until_it_is_back() {
    let world = pit();
    let mut s = pushes(&world, 600);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    live.set_budget(Duration::from_secs(60));
    live.advance(Frame(300), &mut s);
    // What the run up to here left (the source's own first change report, if any) is drained first.
    let before = live.resim_report();
    assert!(before.running.is_empty(), "nothing under way at the present: {before:?}");
    // 8 frames a call (60 Hz).
    live.set_budget(Duration::from_millis(134));
    s.changed = Some(Frame(260));
    let (mut calls, mut late) = (0, Vec::new());
    loop {
        calls += 1;
        let out = live.advance(Frame(300), &mut s);
        if out.caught_up || calls > 20 {
            break;
        }
        let r = live.resim_report();
        late.extend(r.late.iter().map(|l| (l.frame, l.behind)));
        assert!(r.ended.is_empty(), "under way, not ended: {r:?}");
        assert_eq!(r.running.len(), 1, "{r:?}");
        assert!(!r.running[0].on_thread);
    }
    assert!(calls > 1, "the rollback took more than one call");
    let r = live.resim_report();
    late.extend(r.late.iter().map(|l| (l.frame, l.behind)));
    assert_eq!(late, vec![(Frame(260), 40)], "the late change, reported once: {r:?}");
    assert_eq!(r.ended.len(), 1, "one re-simulation: {r:?}");
    let e = &r.ended[0];
    assert!(e.finished && !e.on_thread, "{e:?}");
    assert!(e.from <= Frame(260) && e.frames == 300 - e.from.0, "from its keyframe back to 300: {e:?}");
    assert_eq!(e.yields.len(), calls - 1, "a yield each call it wasn't back: {e:?}");
    assert!(e.yields.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1), "{e:?}");
    assert!(r.restore_ns.is_some() && r.step_ns.is_some(), "the predictor's means: {r:?}");
    assert!(live.resim_report().ended.is_empty(), "a report drains");
    assert_eq!(live.faults(), 0);
}

/// A change at or past the live frame is stepped anyway and rolls nothing back, so the re-sim records name no late
/// change for it (@neon-reviewer: without the coalescer, every on-time input would show as late).
#[test]
fn a_change_at_the_live_frame_is_no_late_change() {
    let world = pit();
    let mut s = pushes(&world, 600);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    live.set_budget(Duration::from_secs(60));
    live.advance(Frame(300), &mut s);
    live.resim_report();
    s.changed = Some(Frame(300));
    let out = live.advance(Frame(301), &mut s);
    assert_eq!(out.rolled_back_to, None);
    let r = live.resim_report();
    assert!(r.late.is_empty() && r.ended.is_empty(), "{r:?}");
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

/// The masked jobs' reports (L4 piece 4), once each row has checked that the replica counted every one of them by
/// how it went (`RerunCounts::mask`, L4's default-on piece 1): the counts are the reports', one for one.
fn masked_runs<W: WorldModel>(live: &ReplicaImpl<W>) -> Vec<pe_replica::rerun::MaskReport> {
    let reports = live.l4_masked_runs().to_vec();
    let mut counted = pe_replica::rerun::MaskCounts::default();
    for r in &reports {
        counted.count(r);
    }
    assert_eq!(live.reruns().mask, counted, "every masked report counted once, by how it went: {reports:?}");
    // L4's default-on piece 3, @engine-architect's ruling (i): with the check on, what `end_frame` wrote with clean
    // inputs to a leaf-sourced record differs from the whole copy's only in the stale-derived parts
    // (`pe_replica::rerun::END_FRAME_STALE`, and a hand's local `Transform` with its world pose the whole copy's).
    for r in &reports {
        println!(
            "ENDFRAME {}: leaf writes {} compared {} stale {}",
            std::thread::current().name().unwrap_or("?"),
            r.end_frame_leaf_writes,
            r.end_frame_compared,
            r.end_frame_stale
        );
        assert!(
            r.end_frame_differs.is_empty(),
            "end_frame's writes differ only where stale: {:#?}",
            r.end_frame_differs
        );
    }
    reports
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
    small_pit_with(to, every, window, horizon, held, false, pe_physics::GROUPED_MIN_RESTING, 120)
}

/// [`small_pit`] with `ReplicaConfig::masked_jobs` as given (L4).
fn small_pit_masked(
    to: u64,
    every: u64,
    window: u64,
    horizon: Option<u64>,
    held: Option<u64>,
    masked: bool,
    min_resting: f64,
) -> (ReplicaImpl<PeWorld>, Source, Option<SignedEntry>) {
    small_pit_with(to, every, window, horizon, held, masked, min_resting, 120)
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
    small_pit_with(to, every, window, horizon, held, false, pe_physics::GROUPED_MIN_RESTING, sig_every)
}

/// The small pit with every option: L4's masked jobs and keyframe threshold, M2 F1's signatures.
#[allow(clippy::too_many_arguments)]
fn small_pit_with(
    to: u64,
    every: u64,
    window: u64,
    horizon: Option<u64>,
    held: Option<u64>,
    masked: bool,
    min_resting: f64,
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
    config.masked_jobs = masked;
    config.masked_check = masked;
    config.keyframe_min_resting = min_resting;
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
    // Piece 2 (L4 design 1.6): the job's base kind is counted once, as the kind of state it started from.
    let kinds = [
        counts.base_kept_grouped,
        counts.base_kept_whole,
        counts.base_swapped,
        counts.base_derived,
        counts.base_first,
        counts.base_ring,
        counts.base_unknown,
    ];
    assert_eq!(kinds.iter().sum::<u64>(), 1, "{counts:?}");
    assert_eq!(counts.base_unknown, 0);
    if live.kept_cuts().contains(&newest) {
        assert_eq!(counts.base_kept_grouped + counts.base_kept_whole, 1, "a kept base: {counts:?}");
    }
    assert_eq!(live.faults(), faults, "a re-run, not a protocol fault");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(done.frame, &mut all);
    assert_eq!(&done.vector, oracle.vector(), "the copy holds what the oracle stepped");
    let (at, root) = done.root.expect("a cut frame reached");
    assert_eq!(oracle.grid_root(at), Some(root), "the root at {at:?}");
}

/// L4 piece 3: run the late push's job (held back from 60, arriving once the floor is at 160) with masked jobs as
/// given and keyframes grouped from `min_resting`, `change` applied to the source in place of the push when given;
/// returns the job's end, the dry runs, the entry log's bytes and the faults.
fn dry_job(
    masked: bool,
    min_resting: f64,
    change: Option<&dyn Fn(&mut Source) -> Frame>,
) -> (RerunDone, Vec<pe_replica::l4dry::DryReport>, Option<(usize, Frame)>, u64) {
    let (live, mut s, late) = small_pit_masked(400, 16, 10_000, Some(0), Some(60), masked, min_resting);
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    match change {
        Some(change) => {
            let f = change(&mut s);
            s.changed = Some(s.changed.map_or(f, |c| c.min(f)));
        }
        None => s.add(late.expect("held back")),
    }
    let mut present = 160;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let done = live.last_rerun().cloned().expect("the job reached the present");
    (done, live.l4_dry_runs().to_vec(), live.entry_log_bytes(), live.faults())
}

/// L4's default-on piece 4: every ended job leaves one record (`l4_job_costs`), with its base, how it ended, its masked
/// report, and its costs timed on the job's own steps. The pushed pit's late push re-runs masked and swaps in: one
/// record, ended `done`, the same report `l4_masked_runs` holds, a setup time, and the masked chase's and the rest's
/// frames, which sum to what the job stepped. Red: a job's end keeps no record.
#[test]
fn an_ended_job_leaves_its_record_with_its_costs() {
    let (live, mut s, late) =
        small_pit_masked(400, 16, 10_000, Some(0), Some(60), true, pe_physics::GROUPED_MIN_RESTING);
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let reports = masked_runs(&live);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    let [j] = live.l4_job_costs() else { panic!("one job record: {:?}", live.l4_job_costs()) };
    println!("job record: {j:?}");
    assert_eq!((j.base, j.end), (r.base, "done"), "{j:?}");
    assert_eq!(j.mask.as_ref(), Some(r), "the record carries the job's masked report");
    assert_eq!(r.violation, None, "it chased masked to P0: {r:?}");
    assert!(r.reach_k.0 > 0 && r.reach_k.1 > 0, "reach and leaf-sourced bodies at K: {r:?}");
    let c = j.cost;
    assert!(c.setup_ns > 0 && c.wall_ns >= c.setup_ns, "{c:?}");
    assert!(c.masked_frames > 0 && c.whole_frames > 0, "masked to P0, whole after: {c:?}");
    assert!(c.masked_ns > 0 && c.whole_ns > 0 && c.windows_ns[0] > 0 && c.windows_ns[1] > 0, "{c:?}");
    assert_eq!(c.masked_frames + c.whole_frames, live.reruns().frames, "every stepped frame timed once: {c:?}");
}

/// L4 piece 4 (the masked chase): with masked jobs on, the pushed pit's late push re-runs masked. Its copy is built
/// at P0 with the push's reach restored to K and the rest parked, chases K..P0 stepping the reach alone, takes the
/// unreached objects' records from P0 and unparks. A whole copy beside it (the check) has every root and P0's state
/// equal, and the job ends exactly as with masked jobs off.
#[test]
fn a_masked_job_chases_the_reach_and_ends_as_the_whole_job() {
    let run = |masked: bool| {
        let (live, mut s, late) =
            small_pit_masked(400, 16, 10_000, Some(0), Some(60), masked, pe_physics::GROUPED_MIN_RESTING);
        let mut live = live.with_reruns();
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late.expect("held back"));
        let mut present = 160;
        while live.last_rerun().is_none() && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let done = live.last_rerun().cloned().expect("the job reached the present");
        (done, masked_runs(&live), live.faults())
    };
    let (whole, none, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    assert!(none.is_empty(), "masked jobs off: no masked chase");
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    if std::env::var_os("PE_MASK_TRACE").is_some() {
        eprintln!("{r:#?}");
    }
    assert_eq!(r.violation, None, "the chase ended at P0: {r:?}");
    let end = r.end.expect("handed over at P0");
    assert!(end.reach > 0 && end.leafed > end.reach, "a small reach, the rest parked: {end:?}");
    assert!(end.skipped + end.applied > 0, "entries stepped: {end:?}");
    assert!(r.compared > 0, "roots compared with the whole copy's");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's");
    assert_eq!(r.p0_equal, Some(true), "P0's state is the whole copy's");
    assert_eq!((r.digest_seeds, r.leaf_seeds), (0, 0), "the base is the live history's state at K");
    assert_eq!(masked, whole, "the job ends as the whole job");
    assert_eq!(faults_on, faults_off);
}

/// L4 piece 3 (the dry run): with masked jobs on, the late push's job runs whole to exactly the state it reaches with
/// them off (the dry run changes nothing), and reports once what a masked job would have decided at its base. The
/// push's ball sits in a resting group at K: by its declared targets (b) the reach is that group alone, none of K's
/// awake bodies, which is exactly the hindsight reach; without them (a) nothing is seeded, the reach (b) exists to
/// find.
#[test]
fn a_masked_jobs_dry_run_changes_nothing_and_reports_its_decisions() {
    let (whole, none, no_log, faults_off) = dry_job(false, pe_physics::GROUPED_MIN_RESTING, None);
    let (masked, dry, log, faults_on) = dry_job(true, pe_physics::GROUPED_MIN_RESTING, None);
    assert_eq!(masked, whole, "the dry run changes nothing the job computes");
    assert_eq!(faults_on, faults_off);
    assert!(none.is_empty() && no_log.is_none(), "masked jobs off: no dry run, no entry log");
    assert!(log.is_some_and(|(bytes, _)| bytes > 0), "masked jobs on: the live loop logs its entries");
    let [d] = dry.as_slice() else { panic!("one dry run: {dry:?}") };
    if std::env::var_os("PE_DRY_TRACE").is_some() {
        eprintln!("{d:#?}");
    }
    assert_eq!(d.k, whole.base, "the dry run's K is the job's base");
    assert!(d.p0 >= d.k);
    let Decided::Reach { groups, bodies, awake_reached, .. } = d.b else { panic!("(b) decides a reach: {d:?}") };
    assert!(groups >= 1 && bodies >= 1 && awake_reached == 0, "the push's resting group: {d:?}");
    assert_eq!(d.hindsight.as_ref(), Some(&d.b), "(b) is the hindsight reach: {d:?}");
    assert!(d.missed.is_empty(), "nothing in hindsight that (b) missed: {d:?}");
    assert!(d.declared_seeds > 0, "the push declares its ball and its author's hand and player");
    assert!(matches!(d.a, Decided::Reach { bodies: 0, .. }), "(a) alone seeds nothing here: {d:?}");
}

/// L4 piece 3's C1 (@engine-architect): an entry the live history never stepped itself, only a swapped copy did, is
/// in the live entry log all the same (the swap splices the copy's log over its re-stepped frames), so when it then
/// goes from the set, the next job's dry run names the bodies it touched as removed seeds. Here the late push at 60
/// is re-run in and swapped, and then leaves the source: the second job's log covers its base and seeds the push's
/// touches.
#[test]
fn a_swapped_in_entry_that_then_goes_seeds_its_touches() {
    let (live, mut s, late) =
        small_pit_masked(400, 16, 10_000, Some(0), Some(60), true, pe_physics::GROUPED_MIN_RESTING);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let late = late.expect("held back");
    let id = late.id();
    s.add(late);
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
    // @neon-reviewer's Medium 4: the swap splices the copy's root records over (K, T] only. The copy took none at its
    // base K, where the live history's record (its leaves since the cut before) still holds.
    let k = live.l4_dry_runs()[0].k;
    assert!(k > Frame(0), "the first job's base: {k:?}");
    assert_eq!(live.root_log_has(k), Some(true), "the live record at the swapped job's base K stays");
    let before = live.l4_dry_runs().len();
    s.entries.get_mut(&Frame(60)).expect("the push's frame").retain(|e| e.id() != id);
    s.changed = Some(Frame(60));
    while live.l4_dry_runs().len() == before && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let d = live.l4_dry_runs().last().expect("the second job's dry run");
    assert_eq!(live.l4_dry_runs().len(), before + 1, "the push's leaving ran a second job");
    assert!(d.k <= Frame(60), "the second job's base is at or below the push: {d:?}");
    assert!(!matches!(d.b, Decided::Whole(_)), "the live log covers the second job's base: {d:?}");
    assert!(d.removed_seeds > 0, "the swapped-in push's touches are removed seeds: {d:?}");
    // L4 piece 5's F3 (i): the first job chased masked, so its swap handed no physics log, and the second job, based
    // below the swap, runs whole (its dry run, which reads the entry log alone, still ran). Based below the standing
    // swap's T, it is refused first for reading the replaced line's keys (old_line_keys, @engine-architect's L1),
    // before its short physics log.
    assert_eq!(live.phys_log_unspliced(), 1, "the masked copy's swap handed no physics log");
    let [.., last] = live.l4_masked_runs() else { panic!("the masked jobs' reports") };
    assert_eq!(last.refused, Some("old_line_keys"), "the second job runs whole: {last:?}");
    assert_eq!(live.faults(), 0);
}

/// A static box created at `at` far from the pit, by member 0 on a chain started again (its first chain carries the
/// pit's pushes).
fn static_box(at: u64) -> SignedEntry {
    use pe_world::components::{Shape, shape_kind};
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    fn row<T: pe_sim::Component>(v: T) -> Row {
        Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
    }
    let keys = keys();
    let rows = vec![
        row(pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([5.0, 1.0, 5.0])).expect("in range"))),
        row(Body { kind: body_kind::STATIC, friction: 0.6, ..Body::default() }),
        row(Shape { kind: shape_kind::BOX, density: 500.0, size: [0.2, 0.2, 0.2], ..Shape::default() }),
    ];
    let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let b = EntryBuilder::on_line(&keys, 0, LINE);
    let mut e = b.clone().next_unsigned(Class::Edit, Frame(at), Bytes::from(tx.encode()));
    let nonce = keys.nonce(0, 1);
    e.chain = pe_seams::ChainId::new(LINE, keys.key(0), nonce);
    e.nonce = Some(nonce);
    b.sign(e)
}

/// L4 piece 4 (@engine-architect, on the grouped-keyframe fix): a masked copy is P0's physics with its reach restored to
/// K's groups, and that restore checks no statics generation. A static created between K and P0 (at 100, the late
/// push's job based at 56) would leave the copy's statics out of K's, so the job runs whole, counted `statics_changed`,
/// and ends as with masked jobs off.
#[test]
fn a_static_made_between_k_and_p0_runs_the_job_whole() {
    let run = |masked: bool| {
        let (live, mut s, late) =
            small_pit_masked(400, 16, 10_000, Some(0), Some(60), masked, pe_physics::GROUPED_MIN_RESTING);
        s.add(static_box(100));
        let mut live = live.with_reruns();
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late.expect("held back"));
        let mut present = 160;
        while live.last_rerun().is_none() && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let done = live.last_rerun().cloned().expect("the job reached the present");
        (done, masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one job's report: {reports:?}") };
    assert!(r.base < Frame(100), "the job's base is below the static: {r:?}");
    assert_eq!(r.refused, Some("statics_changed"), "{r:?}");
    assert_eq!(masked, whole, "the job ends as the whole job");
    assert_eq!(faults_on, faults_off);
}

/// [`a_dropped_job_s_refusal_is_still_counted`]'s job: it withholds its masked report until the first job reports
/// itself missed, which it does at its first feed (once in the test binary): a job dropped while holding a report, as
/// a threaded job whose thread posted it after the live side's last take is.
struct MissesOnce {
    job: Box<dyn pe_replica::rerun::Job>,
}

static MISSED_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn misses_once(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(MissesOnce { job })
}

impl pe_replica::rerun::Job for MissesOnce {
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
        if !MISSED_ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return Some(self.job.frame());
        }
        self.job.take_missed()
    }
    fn take_dry(&mut self) -> Option<pe_replica::l4dry::DryReport> {
        self.job.take_dry()
    }
    fn take_masked(&mut self) -> Option<pe_replica::rerun::MaskReport> {
        if MISSED_ONCE.load(std::sync::atomic::Ordering::Relaxed) { self.job.take_masked() } else { None }
    }
    fn set_swap_within(&mut self, within: Option<u64>) {
        self.job.set_swap_within(within);
    }
    fn set_swap_floor(&mut self, floor: Frame) {
        self.job.set_swap_floor(floor);
    }
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.job.take_swap()
    }
    fn rewind_feed(&mut self, k: Frame) -> bool {
        self.job.rewind_feed(k)
    }
    fn parked_swap(&self) -> Option<Frame> {
        self.job.parked_swap()
    }
    fn take_swap_at_or_below(&mut self, max: Frame) -> Option<Box<dyn std::any::Any + Send>> {
        self.job.take_swap_at_or_below(max)
    }
    fn pin(&mut self, pin: Option<Frame>) {
        self.job.pin(pin);
    }
}

/// L4's default-on piece 1: a job's masked report is counted even when the job is dropped with no swap and no
/// present reached (missed, lost or cancelled; `drop_rerun`). The late push's job is based below a static made at 100,
/// so it is refused `statics_changed` at its start (as in [`a_static_made_between_k_and_p0_runs_the_job_whole`]); its
/// wrapper ([`MissesOnce`]) holds the report back and reports the job missed at its first feed. The replica drops it,
/// takes its report there, and starts the next job, which is refused as well: both refusals count.
#[test]
fn a_dropped_job_s_refusal_is_still_counted() {
    let (live, mut s, late) =
        small_pit_masked(400, 16, 10_000, Some(0), Some(60), true, pe_physics::GROUPED_MIN_RESTING);
    s.add(static_box(100));
    let mut live = live.with_reruns().with_job_wrapper(misses_once);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert!(MISSED_ONCE.load(std::sync::atomic::Ordering::Relaxed), "the first job was reported missed");
    assert_eq!((counts.started, counts.missed, counts.done), (2, 1, 1), "{counts:?}");
    let reports = masked_runs(&live);
    let m = counts.mask;
    assert_eq!((m.reports, m.refused_for("statics_changed")), (2, 2), "both jobs' refusals: {reports:?}");
}

/// The pit with two balls 0.3 m in radius and no gravity: A floating at z = -0.8 on x = 0, B at z = 0 on x = 0.65, so
/// 0.05 m clear of A's line along +z: beyond Box3D's speculative distance (0.02 m), but the two fat boxes (a margin of
/// min(0.05, 0.125 r) = 0.0375 m each) overlap by 0.025 m. Each rests alone, its own group. A's push along +z, stamped
/// at `held`, is held back.
fn near_miss_pit(masked: bool, held: u64) -> (ReplicaImpl<PeWorld>, Source, SignedEntry, [ObjectId; 2]) {
    use pe_world::components::{Shape, shape_kind};
    let keys = keys();
    let session = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 2 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: [0.0; 3],
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
    let mut balls: Vec<ObjectId> =
        world.store().iter::<Body>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    balls.sort();
    let [a, b] = balls[..] else { panic!("two balls: {balls:?}") };
    for (id, x, z) in [(a, 0.0, -0.8), (b, 0.65, 0.0)] {
        // The pit's balls are its root's children, placed in its frame (the root sits at the origin).
        world.insert(id, pe_sim::Transform::local([x, 0.5, z])).expect("a transform");
        let shape = Shape { kind: shape_kind::SPHERE, density: 1.0, size: [0.3, 0.0, 0.0], ..Shape::default() };
        world.insert(id, shape).expect("a shape");
    }
    let push = Input::Push { object: a, impulse: [0.0, 0.0, 0.2], at: None };
    let late = EntryBuilder::on_line(&keys, 0, LINE).next(Class::Input, Frame(held), Bytes::from(push.encode()));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every: 16, window: 10_000, max_bytes: usize::MAX };
    config.masked_jobs = masked;
    config.masked_check = masked;
    config.keyframe_min_resting = pe_physics::GROUPED_MIN_RESTING;
    let s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    (live, s, late, [a, b])
}

/// L4 piece 4, the near miss (@engine-architect, on @vdw-physics's case 2): a reached ball that passes a parked ball of
/// another group inside their fat boxes' margins, never touching it, makes a broad-phase pair, which the unmasked world
/// keeps as a non-touching contact in one group's records. The masked copy's would-link reports the pair itself, and
/// (piece 5) the parked ball joins: the job rewinds to a kept state at or below the would-link's step, reaches B there
/// and chases on masked to P0, every root the whole copy's, and ends as the whole job; A's line and B's place show
/// nothing ever touched. Without the check the masked roots would compose B's group without the contact.
#[test]
fn a_near_miss_with_a_parked_ball_joins_it_and_rewinds() {
    let run = |masked: bool| {
        let (live, mut s, late, [a, b]) = near_miss_pit(masked, 100);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        // Both lives on to the same frame: the job's end, however long it took, is the same history.
        live.advance(Frame(420), &mut s);
        let at = |id| {
            let p = live.world().world().store().world_transform(id).expect("the ball").pos;
            (p - Pos::ORIGIN).0
        };
        let root = live.live_root(Frame(416));
        (root, masked_runs(&live), live.faults(), at(a), at(b))
    };
    let (whole, _, faults_off, a_off, b_off) = run(false);
    let (masked, reports, faults_on, a_on, b_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    if std::env::var_os("PE_MASK_TRACE").is_some() {
        eprintln!("{r:#?} a {a_on:?} b {b_on:?}");
    }
    assert_eq!(r.refused, None, "it chased masked: {r:?}");
    assert_eq!(r.violation, None, "no violation: the would-link is a join: {r:?}");
    let [(j, g, n)] = r.joins.as_slice() else { panic!("one join: {r:?}") };
    assert!(*j > Frame(100) && *j < Frame(160) && g <= j && *n >= 1, "B joins at the would-link's step: {r:?}");
    assert_eq!(r.whole_from, None, "masked on from g: {r:?}");
    let end = r.end.expect("handed over at P0");
    assert_eq!(end.reach, 2, "A and B reached: {r:?}");
    assert!(r.compared > 0, "roots compared");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert_eq!(r.p0_equal, Some(true), "P0's state is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root at 416 as with masked jobs off");
    assert_eq!(faults_on, faults_off);
    assert_eq!((a_on, b_on), (a_off, b_off));
    // (Its stop at the +z wall moves it a few nanometres off its line.)
    assert!(a_on[0].abs() < 1e-6 && a_on[2] > 0.5, "A went straight along +z past B: {a_on:?}");
    assert!((b_on[0] - 0.65).abs() < 1e-9 && b_on[2].abs() < 1e-9, "B never moved: {b_on:?}");
}

/// M2 F6, step 4's fix 1 (@engine-architect's row): the live history steps 160..212 again (a change at 170, the floor
/// at 160) and, unscripted, roots only the signature frame 192 of 168..200: E3 leaves the cuts between to votes no
/// one takes, so they have no record. The late push's masked job (base 56, P0 past them) roots only the signature
/// frames (96, 144 and 192) and the last cut at or below P0, finds 192's record, the one the re-step wrote, and hands
/// over masked at P0. Every root it took is the whole copy's, P0's state is too, and the job ends as with masked jobs
/// off. Before fix 1 the chase rooted every cut and went whole on `row_missing` at 168.
#[test]
fn a_masked_chase_roots_only_signature_frames_and_finds_a_re_step_s_record() {
    const SIG: u64 = 48;
    let run = |masked: bool| {
        let (live, mut s, late) =
            small_pit_with(400, 16, 10_000, Some(0), Some(60), masked, pe_physics::GROUPED_MIN_RESTING, SIG);
        let mut live = live.with_reruns();
        drive(&mut live, &mut s, 160, Some(0), None);
        live.advance(Frame(200), &mut s);
        s.changed = Some(Frame(170));
        let adv = live.advance(Frame(212), &mut s);
        assert_eq!(adv.rolled_back_to, Some(Frame(160)), "the live history steps again from the floor's keyframe");
        // The rollback dropped the forward step's records above 160. The re-step to 200, the frame reached before,
        // recorded 192 and left the cuts between with none (E3's owed ones: their keys are stale, never a P0 or a
        // rewind point); from 200 on it stepped forward, rooting every cut.
        let between: Vec<u64> = (168..=200).step_by(K as usize).filter(|c| c % SIG != 0).collect();
        let stale = live.ring_without_rows();
        if masked {
            assert_eq!(live.root_log_has(Frame(192)), Some(true), "the re-step recorded the signature frame");
            for &c in &between {
                assert_eq!(live.root_log_has(Frame(c)), Some(false), "no record at cut {c}");
            }
        }
        live.advance(Frame(230), &mut s);
        s.add(late.expect("held back"));
        let mut present = 230;
        while live.last_rerun().is_none() && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let done = live.last_rerun().cloned().expect("the job reached the present");
        (done, masked_runs(&live), live.faults(), stale)
    };
    let (whole, _, faults_off, _) = run(false);
    let (masked, reports, faults_on, stale) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    if std::env::var_os("PE_MASK_TRACE").is_some() {
        eprintln!("{r:#?}");
    }
    assert_eq!((r.refused, r.violation), (None, None), "the chase ended at P0: {r:?}");
    let end = r.end.expect("handed over at P0");
    assert!(end.at > Frame(200), "P0 past the re-stepped cuts: {end:?}");
    // Every cut in (K, P0] went unrooted but the signature frames and the last one.
    let last = end.at.0 / K * K;
    let cuts = (r.base.0 + 1..=end.at.0).filter(|c| c % K == 0);
    let unrooted = cuts.filter(|c| c % SIG != 0 && *c != last).count() as u64;
    assert!(unrooted > 0);
    assert_eq!(end.unrooted, unrooted, "only signature frames and the last cut rooted: {end:?}");
    assert!(r.compared >= 4, "roots compared with the whole copy's at 96, 144, 192 and the last cut: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert_eq!(r.p0_equal, Some(true), "P0's state is the whole copy's");
    // No rewind went to a stale key (none was handed to the job).
    assert!(r.joins.iter().all(|(_, g, _)| !stale.contains(g)), "{:?} {stale:?}", r.joins);
    assert_eq!(masked, whole, "the job ends as the whole job");
    assert_eq!(faults_on, faults_off);
}

/// M2 F6 piece B's no-op row (@engine-architect): with masked jobs off (pe-app's default; genesis never sets them),
/// the signature interval changes no root, rollback or view at any cut, the non-signature ones included, while a late
/// push stamped at 60 arrives at 64 (above the floor at 56) and rolls the history back.
#[test]
fn with_masked_jobs_off_the_signature_interval_changes_no_root() {
    let run = |sig_every| {
        let (live, mut s, late) =
            small_pit_with(240, 16, 10_000, Some(0), Some(60), false, pe_physics::GROUPED_MIN_RESTING, sig_every);
        let mut live = live.with_reruns();
        let steps = drive(&mut live, &mut s, 240, Some(0), late.map(|e| (64, e)));
        (steps, live.faults(), live.vector().clone())
    };
    let (a, b) = (run(48), run(120));
    assert!(a.0.iter().any(|s| s.1.is_some()), "the late push rolls back");
    assert_eq!(a, b);
}

/// L4 piece 3: with every keyframe whole (min_resting above 1), the job's base at K has no grouped image, and the dry
/// run says so: a masked job would run whole.
#[test]
fn a_dry_run_on_a_whole_key_runs_whole() {
    let (_, dry, ..) = dry_job(true, 2.0, None);
    let [d] = dry.as_slice() else { panic!("one dry run: {dry:?}") };
    assert_eq!(d.b, Decided::Whole("no_grouped_key_at_k"), "{d:?}");
    assert_eq!(d.a, d.b);
}

/// L4 piece 3 (@engine-architect's extra test): an entry the replaced history applied and the held set no longer
/// has (here pe-agree drops the push stamped at 72 from the set) seeds the bodies it touched in the replaced history,
/// from the live entry log; and the hindsight reach holds nothing (b) missed.
#[test]
fn a_removed_entry_seeds_the_bodies_it_touched_in_the_replaced_history() {
    let remove = |s: &mut Source| {
        s.entries.get_mut(&Frame(72)).expect("a push at 72").clear();
        Frame(72)
    };
    let (_, dry, ..) = dry_job(true, pe_physics::GROUPED_MIN_RESTING, Some(&remove));
    let [d] = dry.as_slice() else { panic!("one dry run: {dry:?}") };
    assert!(d.removed_seeds > 0, "the removed push's touches seed: {d:?}");
    assert!(d.missed.is_empty(), "nothing in hindsight that (b) missed: {d:?}");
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

/// C (the 5-minute returner, @shader-lang's counter run, 2026-12-04): while a backlog stamped below the floor is
/// re-run, each new covered cut's vote folds that cut's set vector. It went from the fold's start below the floor every
/// time, so a returner far behind read ~10k frames from S3's entry log every 6th frame (0.6-1.6 s a tick). Each new cut
/// now goes on from the last one's vector, reading only the frames between the two, and the vectors are still the
/// cuts' sets: the copy's root at the newest cut is the oracle's.
#[test]
fn each_new_covered_cut_s_set_is_folded_on_from_the_last_cut_s() {
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    live.advance(Frame(330), &mut s);
    for e in &backlog {
        s.add(e.clone());
    }
    live.advance(Frame(332), &mut s);
    assert_eq!(live.reruns().started, 1);
    // A cut every 8 frames above the floor (160), each asked once, as each new proposal's vote is; the job's copy is
    // far below them, so each is `Pending`.
    let mut reads = Vec::new();
    for f in (176..=328).step_by(K as usize) {
        let cut = cut_at(&s, f / K, f);
        let before = s.reads.get();
        assert_eq!(live.root_at_cut(&cut, &mut s), Err(RootError::Pending), "the copy hasn't reached {f}");
        reads.push((f, s.reads.get() - before));
    }
    // The first cut folds from the fold's start, at or below the floor; every later one only the 8 frames on.
    assert!(reads[0].1 >= 176 - 160, "the first cut's fold ran: {reads:?}");
    assert!(reads[1..].iter().all(|&(_, n)| n <= 2 * K), "each later cut reads only the frames on: {reads:?}");
    let newest = cut_at(&s, 328 / K, 328);
    let mut present = 332;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let root = live.root_at_cut(&newest, &mut s).expect("the copy's root");
    assert_eq!(Some(root), oracle.grid_root(Frame(328)), "the copy's root is the oracle's");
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
    // The present waits at the floor while the job reaches it (as in pe-app, whose floor runs within the swap window
    // of the present). Before fault 3's cure the swap's T was then the floor, its state replacing the floor's key;
    // now no swap lands there, and it comes at the first grid frame above the floor once the present moves on.
    let mut present = 160;
    for _ in 0..200 {
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 0, "no swap on the floor");
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("a swap frame");
    assert_eq!(t, Frame(live.floor_frame().0 + K), "the swap at the first grid frame above the floor");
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

/// A cut below a swap's T that lacks the late pushes goes final after the swap (glue item, fault 1: the returner of
/// pe-app's dark row with every member reading cuts out 32 entries a tick, 2026-12-05). One author's pushes at 36 and
/// 60 come late, after the floor reached 56: the one below the floor re-runs and swaps in at T, the one above it rolls
/// the live line back. The cut at 64, made before they came, lacks both. Its finalize found the live history different
/// at 60 and re-based the live line on the cut's state, which lacks the push at 36: the swap's line was gone above the
/// floor, and the re-base's change at 60 started a second job. The cuts holding the pushes went final from the copy up
/// to T (its passed roots, then T's held state), the floor moving onto that held state with nothing to re-base. The
/// next cut was rooted from live keys stepped without the push at 36: a wrong root, `Diverged`. Every cut must go final
/// `Agreed`, each at its own set's root. With `skip_t` no cut goes final at T (it is on the cut grid here), so the first
/// at or above T is above it; with `second_first` the second job swaps in before the next cut is finalized (pe-app's
/// order), else that cut comes while it runs.
/// [`rebased_below_t`]'s order: `report` has the source report the re-base's change at the late push's frame on the
/// next advance, as pe-agree does (the unit source reports only on `add`); `skip_t` finalizes no cut at T;
/// `second_first` lets the second job swap in before the next cut (only with `old_rebase`: since (ii) there is no
/// second job); `old_rebase` rolls the live line back to the floor as before (ii) (fix (i)'s backstop);
/// `two_lacking` finalizes a second cut made before the pushes, at 72.
#[derive(Clone, Copy, Default)]
struct Rebased {
    report: bool,
    skip_t: bool,
    second_first: bool,
    old_rebase: bool,
    two_lacking: bool,
}

fn rebased_below_t(o: Rebased) {
    let Rebased { report, skip_t, second_first, old_rebase, two_lacking } = o;
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(0), None);
    let mut live = live.with_reruns().with_swaps(15);
    if old_rebase {
        live = live.with_rebase_below_t();
    }
    let mut take = |f: u64| {
        let at = s.entries.get_mut(&Frame(f)).expect("a push");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(f));
        }
        e
    };
    let (early, late) = (take(36), take(60));
    assert_eq!(early.entry.chain, late.entry.chain, "one author's pushes");
    // The sets made before they came: the author's chain stops below them.
    let (mut without, mut ws, _) = small_pit(400, 16, 10_000, None, None);
    for es in ws.entries.values_mut() {
        es.retain(|e| e.entry.chain != early.entry.chain || e.entry.seq < early.entry.seq);
    }
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    drive(&mut live, &mut s, 56, Some(0), None);
    assert_eq!(live.floor_frame(), Frame(56));
    s.add(early);
    s.add(late);
    let mut present = 136;
    live.advance(Frame(present), &mut s);
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("a swap");
    assert!(t.0 >= 80 && t.0 % K == 0, "T {t:?} above 72, on the cut grid");
    without.advance(Frame(present), &mut ws);
    oracle.advance(Frame(present + 96), &mut all);
    let mut height = 1000;
    // The cut at 64 made before the pushes came: without them.
    height += 1;
    let lacking = cut_at(&ws, height, 64);
    let root = without.grid_root(Frame(64)).expect("the set without the pushes");
    if report {
        // The live line back at the present first, as in the app, so a report has a line above T to roll back.
        for _ in 0..200 {
            if live.frame() >= Frame(present) {
                break;
            }
            live.advance(Frame(present), &mut s);
        }
        assert!(live.frame() > t, "the live line above T {t:?}: {:?}", live.frame());
    }
    let before = live.frame();
    assert_eq!(live.finalize(&FinalCut { cut: lacking, root, voters: vec![] }, &mut s), Finalized::Agreed);
    // The first lacking cut differs at the late push at 60 (the one at 36 is below the old floor): excused from there.
    assert_eq!(live.excused_spans(), vec![(Frame(60), Frame(64))], "the first lacking cut's excuse");
    let started = live.reruns().started;
    if !old_rebase {
        // (ii): the live line wasn't rolled back below T, so the late pushes never vanish from it.
        assert_eq!(live.frame(), before, "(ii): no roll-back");
        assert_eq!(live.vector(), &vector_below(&s, before.0), "(ii): the live line still holds the late pushes");
        if report {
            // The re-base's own report, below the floor and excused: it rolls the live line back to T, not below, and
            // the line steps to the present again with the same state (@fable-reviewer's needed 2 on (ii)).
            // At g, the re-base's first difference (the late push at 60; the one at 36 is below the old floor).
            s.changed = Some(Frame(60));
            present += 2;
            let out = live.advance(Frame(present), &mut s);
            assert_eq!(out.rolled_back_to, Some(t), "(ii): the re-base's report rolls back to T only");
            assert_eq!(out.changed_from, Some(Frame(60)));
            for _ in 0..200 {
                if live.frame() >= Frame(present) {
                    break;
                }
                live.advance(Frame(present), &mut s);
            }
            assert_eq!(live.frame(), Frame(present), "back at the present");
            assert_eq!(live.vector(), &vector_below(&s, present), "(ii): the live line still holds the late pushes");
            assert_eq!(live.reruns().excuse_lapsed, 0, "the report came while excused");
        }
        // And the re-base starts no job: the next advances run no re-run (a later cut that holds the pushes the lacking
        // cut left out starts one by the held-over rule, which is the author's case, not the re-base's).
        for _ in 0..4 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().started, started, "(ii): no second job from the re-base: {:?}", live.reruns());
        // A frame signature's set root at T for the live line's heads, with the kept line's span standing: the live
        // root, as the oracle's, not a re-step from the floor's key refused as the wrong set (@fable-reviewer's finding
        // on 3c955001f).
        assert!(live.frame() >= t, "the live line at or above T");
        let heads = cut_at(&s, 0, t.0).heads;
        let want = oracle.grid_root(t).expect("the oracle's root at T");
        assert_eq!(live.root_of_set(t, &heads, &s), Ok(want), "(ii): the set root at T");
        assert_eq!(live.sig_counts().wrong_set, 0, "(ii): no set refused as wrong");
    }
    let mut g = 72;
    if two_lacking {
        // A second cut made before the pushes came, below T: it re-steps from the floor's cut-exact key, not from the
        // old line's keys in (floor, T), which (ii) dropped (@fable-reviewer's B.1).
        height += 1;
        let lacking = cut_at(&ws, height, 72);
        let root = without.grid_root(Frame(72)).expect("the set without the pushes");
        let verdict = live.finalize(&FinalCut { cut: lacking, root, voters: vec![] }, &mut s);
        assert_eq!(verdict, Finalized::Agreed, "the second lacking cut at its own set's root");
        // Only the kept line's span differed: no report is coming, so no excuse is armed (@fable-reviewer's Low).
        assert_eq!(live.excused_spans(), vec![], "(ii): the second lacking cut arms no excuse");
        g = 80;
    }
    let mut finalize = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: &mut u64, g: u64| {
        height += 1;
        let cut = cut_at(s, height, g);
        let want = oracle.grid_root(Frame(g)).expect("the oracle's");
        let fc = FinalCut { cut, root: want, voters: vec![] };
        let mut verdict = live.finalize(&fc, s);
        while verdict == Finalized::NotReady && *present < 600 {
            *present += 2;
            live.advance(Frame(*present), s);
            verdict = live.finalize(&fc, s);
        }
        verdict
    };
    // The cuts holding them, from 72 (or 80) to the first at or above T.
    while g < t.0 + K {
        if skip_t && g == t.0 {
            // The live line steps on past the cut above T first (one advance to the present, the second job not
            // swapped yet): its records over [T, at) then match that cut's set, from the line without the pushes, so
            // only the mark re-bases it (@neon-reviewer's M2).
            let swaps = live.reruns().swaps;
            live.advance(Frame(present), &mut s);
            assert!(live.frame() > Frame(t.0 + K), "the live line past the cut above T: {:?}", live.frame());
            assert_eq!(live.reruns().swaps, swaps, "the second job not swapped yet");
            g += K;
            continue;
        }
        let verdict = finalize(&mut live, &mut s, &mut present, g);
        assert_eq!(verdict, Finalized::Agreed, "the cut at {g} (T {t:?}) at the oracle's root");
        g += K;
    }
    if second_first {
        let swaps = live.reruns().swaps;
        while live.reruns().swaps == swaps && present < 600 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let t2 = live.rerun_floor();
        assert!(t2.is_some_and(|t2| Frame(g) < t2), "the second swap above the next cut at {g}: {t2:?}");
    }
    // The next cuts, above T.
    for _ in 0..3 {
        let verdict = finalize(&mut live, &mut s, &mut present, g);
        assert_eq!(verdict, Finalized::Agreed, "the cut at {g} above T {t:?} at the oracle's root");
        g += K;
    }
    // And the live line itself holds the late pushes, once it is back at the present (@fable-reviewer's Low 1).
    present += 2;
    for _ in 0..200 {
        if live.frame() >= Frame(present) {
            break;
        }
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.frame(), Frame(present), "the live line caught up");
    assert_eq!(live.vector(), &vector_below(&s, present), "the live line holds the late pushes");
    let top = (present - 1) / K * K;
    assert_eq!(live.grid_root(Frame(top)), oracle.grid_root(Frame(top)), "the live root at {top}");
    let counts = live.reruns();
    if old_rebase {
        assert!(counts.live_rebased > 0, "fix (i)'s backstop fired: {counts:?}");
    } else {
        assert_eq!(counts.live_rebased, 0, "(ii): the live line never went below T: {counts:?}");
        // Each lacking cut re-based, the second too: the ids stepped in [64, T) went with the first re-base, so the
        // second finds its difference (@neon-reviewer's 2 on (ii)).
        let want = if two_lacking { 2 } else { 1 };
        assert_eq!(counts.kept_rebases, want, "(ii): a kept re-base per lacking cut: {counts:?}");
    }
}

/// A roll-back that landed below a standing T by itself (@neon-reviewer's M1 on fix (i)): the ring's trim dropped T's
/// keyframe as the live line moved on (T off its age band's spacing), and an ordinary late push just above T then rolled
/// the live line back to the keyframe below T, from the line without the late pushes. Since (ii) T's key is pinned
/// from the swap on: the roll-back lands at T, on the swap's line. Every cut must go final `Agreed`, and the live line
/// hold every push.
#[test]
fn a_roll_back_below_t_after_its_key_is_trimmed_keeps_the_swap_s_line() {
    const P: u64 = 156;
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(0), None);
    let mut live = live.with_reruns().with_swaps(15);
    let mut take = |f: u64| {
        let at = s.entries.get_mut(&Frame(f)).expect("a push");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(f));
        }
        e
    };
    let (early, above) = (take(36), take(P));
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    drive(&mut live, &mut s, 56, Some(0), None);
    s.add(early);
    let mut present = 136;
    live.advance(Frame(present), &mut s);
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("a swap");
    assert!(t.0 < P && P < t.0 + K, "the push at {P} just above T {t:?}");
    // The live line moves on: the trim drops T's keyframe once it ages past its band's spacing.
    while present < 240 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    // The push just above T comes late: a roll-back to the keyframe at or before it, T's (pinned) and not below.
    assert!(live.key_vector(t).is_some(), "(ii): T's key kept through the trim");
    s.add(above);
    present += 2;
    let out = live.advance(Frame(present), &mut s);
    assert_eq!(out.rolled_back_to, Some(t), "(ii): the roll-back lands at T, on the swap's line");
    oracle.advance(Frame(present + 64), &mut all);
    let mut height = 1000;
    let mut g = 64;
    while g <= t.0 + 3 * K {
        height += 1;
        let cut = cut_at(&s, height, g);
        let want = oracle.grid_root(Frame(g)).expect("the oracle's");
        let fc = FinalCut { cut, root: want, voters: vec![] };
        let mut verdict = live.finalize(&fc, &mut s);
        while verdict == Finalized::NotReady && present < 600 {
            present += 2;
            live.advance(Frame(present), &mut s);
            verdict = live.finalize(&fc, &mut s);
        }
        assert_eq!(verdict, Finalized::Agreed, "the cut at {g} (T {t:?}) at the oracle's root");
        g += K;
    }
    present += 2;
    for _ in 0..200 {
        if live.frame() >= Frame(present) {
            break;
        }
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.vector(), &vector_below(&s, present), "the live line holds every push");
}

/// (ii)'s pins: T's key is pinned from the swap on, a back-to-back swap moves the pin to its own T, and the re-run's end
/// by an import (`cancel_rerun`) unpins it (the import pins its own cut).
#[test]
fn t_is_pinned_from_the_swap_and_unpinned_with_the_re_run() {
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(0), None);
    let mut live = live.with_reruns().with_swaps(15);
    let mut take = |f: u64| {
        let at = s.entries.get_mut(&Frame(f)).expect("a push");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(f));
        }
        e
    };
    let (first, second) = (take(36), take(30));
    drive(&mut live, &mut s, 56, Some(0), None);
    s.add(first);
    let mut present = 136;
    live.advance(Frame(present), &mut s);
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t1 = live.rerun_floor().expect("the first swap");
    assert!(live.pinned_frames().contains(&t1), "T pinned from the swap on: {:?}", live.pinned_frames());
    // A second late push below the floor: a back-to-back swap at a later T.
    while present < 200 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    s.add(second);
    while live.reruns().swaps < 2 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t2 = live.rerun_floor().expect("the second swap");
    assert!(t2 > t1, "a later T: {t1:?} then {t2:?}");
    let pins = live.pinned_frames();
    assert!(pins.contains(&t2) && !pins.contains(&t1), "the pin moves to the new T: {pins:?}");
    // An import at a cut ends the re-run: nothing above the floor stays pinned.
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let c = cut_at(&s, 900, 64);
    let import = full_import(&mut oracle, &mut all, &c);
    assert!(live.import_at_cut(&GroupSel::Domain, import, &mut s).is_ok(), "the import");
    assert_eq!(live.rerun_floor(), None, "the re-run ended");
    let pins = live.pinned_frames();
    assert!(!pins.contains(&t2) && !pins.contains(&t1), "T unpinned with the re-run: {pins:?}");
}

/// Back-to-back swaps: the pushed pit with the push at 36 and each push in `later` taken out at the start. The one at
/// 36 arrives after the floor (56), a late push below it: a job, swapped in at T1, with every cut voted while it runs
/// (so its copy roots them). Each push in `later` arrives 16 frames after its stamp, above the standing T, and goes to
/// a job of its own (the re-sim budget's routing, R2) that starts above that T and swaps at a later T. Returns the
/// replica, its source, the never-late oracle stepped to the present, its source, and each swap's T in order.
fn back_to_back(later: &[u64]) -> (ReplicaImpl<PeWorld>, Source, ReplicaImpl<PeWorld>, Source, Vec<Frame>) {
    let (live, mut s, _) = small_pit(500, 16, 10_000, Some(0), None);
    let mut live = live.with_reruns().with_swaps(15);
    let mut take = |f: u64| {
        let at = s.entries.get_mut(&Frame(f)).expect("a push");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(f));
        }
        e
    };
    let first = take(36);
    let mut held: Vec<SignedEntry> = later.iter().map(|&f| take(f)).collect();
    drive(&mut live, &mut s, 56, Some(0), None);
    s.add(first);
    let vote = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: u64| {
        for f in (64..=present).step_by(K as usize) {
            let _ = live.root_at_cut(&cut_at(s, 1000 + f, f), s);
        }
    };
    let mut present = 136;
    live.advance(Frame(present), &mut s);
    while live.reruns().swaps == 0 && present < 500 {
        present += 2;
        live.advance(Frame(present), &mut s);
        vote(&mut live, &mut s, present);
    }
    let mut ts = vec![live.rerun_floor().expect("the first swap")];
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    for (i, &g) in later.iter().enumerate() {
        assert!(Frame(g) > *ts.last().expect("a T"), "the push at {g} lands above the standing T: {ts:?}");
        while present < g + 16 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        live.set_inline_budget(Some(Duration::from_millis(1)));
        s.add(held.remove(0));
        while live.reruns().swaps < i as u64 + 2 && present < 500 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let t = live.rerun_floor().expect("a later swap");
        assert!(t > Frame(g), "a later T above the push at {g}: {t:?} after {ts:?}");
        ts.push(t);
    }
    let (mut oracle, mut all, _) = small_pit(500, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    (live, s, oracle, all, ts)
}

/// Each cut from `from` to `to` going final in order with the others' root: the verdicts.
fn finalize_each(
    live: &mut ReplicaImpl<PeWorld>,
    s: &mut Source,
    oracle: &mut ReplicaImpl<PeWorld>,
    all: &mut Source,
    from: u64,
    to: u64,
) -> Vec<(u64, Finalized)> {
    let mut seen = Vec::new();
    for f in (from..=to).step_by(K as usize) {
        // The live line steps on between, as it does while finality catches up (the fold marks its states).
        let present = live.frame();
        live.advance(Frame(present.0 + 2), s);
        let cut = cut_at(s, 1000 + f, f);
        let theirs = oracle.root_at_cut(&cut, all).expect("the others' root");
        seen.push((f, live.finalize(&FinalCut { cut, root: theirs, voters: vec![] }, s)));
    }
    seen
}

/// The v0.1.4 point release [V: found as pe-app's dark-member row with each job on its own thread, reproduced here on
/// the live thread], and (ii) (the re-run threading item, @engine-architect's design review): back-to-back swaps whose
/// later job starts above the earlier T. A swap leaves its own T out of the frames it passed (a cut there roots from
/// T's held state), and the later swap replaces that state as the base. A copy-rooted cut at the earlier T going final
/// after that finalized `Damaged` until the later swap carried the earlier T over into its passed frames; the cuts
/// between T1 and the later job's base, in neither swap's passed frames, stayed `NotReady` (a run of them went to
/// rung 2) until T1's held state was kept: T1's cut, rooted from the carried record, puts it at the floor. Every cut
/// from T1 to T2 goes final `Agreed`, with the others' root.
#[test]
fn a_cut_at_an_earlier_swap_s_t_going_final_after_a_later_swap_agrees() {
    let (mut live, mut s, mut oracle, mut all, ts) = back_to_back(&[204]);
    let (t1, t2) = (ts[0], ts[1]);
    // A cut below T1 goes final: the floor moves, and T1 is no longer the standing swap's base.
    let low = cut_at(&s, 1064, 64);
    let theirs = oracle.root_at_cut(&low, &mut all).expect("the others' root");
    assert_eq!(live.finalize(&FinalCut { cut: low, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    let seen = finalize_each(&mut live, &mut s, &mut oracle, &mut all, t1.0, t2.0);
    assert!(seen.iter().all(|(_, v)| *v == Finalized::Agreed), "T1 {t1:?}, T2 {t2:?}: {seen:?}");
}

/// (ii), @engine-architect's condition: a long gap (the later push at 300, T1 about 150) whose every cut goes final in
/// order re-steps about the gap once, not from T1 for each cut: at most the gap plus one cut interval per cut, by the
/// replica's own scratch count (each cut's re-step resumes from the one before it, or T1's held state). Once the floor
/// passes the later job's base, T1's held state is let go.
#[test]
fn the_cuts_in_a_long_gap_between_swaps_root_from_the_earlier_t_once_over() {
    let (mut live, mut s, mut oracle, mut all, ts) = back_to_back(&[300]);
    let (t1, t2) = (ts[0], ts[1]);
    assert!(t2.0 - t1.0 >= 120, "a gap of at least 120 frames: {ts:?}");
    let low = cut_at(&s, 1064, 64);
    let theirs = oracle.root_at_cut(&low, &mut all).expect("the others' root");
    assert_eq!(live.finalize(&FinalCut { cut: low, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    let at_t1 = cut_at(&s, 1000 + t1.0, t1.0);
    let root_t1 = oracle.root_at_cut(&at_t1, &mut all).expect("the others' root");
    assert!(pe_seams::Replica::tree(&live, &root_t1).is_some(), "T1's state held while its gap can go final");
    let before = live.scratch().frames;
    let seen = finalize_each(&mut live, &mut s, &mut oracle, &mut all, t1.0, t2.0 - K);
    assert!(seen.iter().all(|(_, v)| *v == Finalized::Agreed), "T1 {t1:?}, T2 {t2:?}: {seen:?}");
    let (cuts, frames) = (seen.len() as u64, live.scratch().frames - before);
    eprintln!("MEASURED gap {t1:?}..{t2:?}: {cuts} cuts, {frames} frames re-stepped");
    assert!(frames <= (t2.0 - t1.0) + K * cuts, "about the gap once: {frames} frames for {cuts} cuts");
    // The floor is below T2 and past the later job's base (a keyframe below the push at 300): the ordinary path moved
    // it there, and T1's state goes with it, not only at T2's `end_swap` (@neon-reviewer's Medium).
    assert!(pe_seams::Replica::tree(&live, &root_t1).is_none(), "T1's state let go once the floor passed its gap");
    let last = finalize_each(&mut live, &mut s, &mut oracle, &mut all, t2.0, t2.0);
    assert_eq!(last, vec![(t2.0, Finalized::Agreed)]);
}

/// (ii), @neon-reviewer's High: every cut in a long gap voted in order before any goes final roots by C2' from the
/// gap's cursor, about the gap once, each the others' root. The low cut going final then thins the votes' snapshots
/// (`release`), and each gap cut from T1 + K going final with T1's skipped re-steps a thinned vote's root rather than
/// going to rung 2: all `Agreed`.
#[test]
fn votes_across_a_long_gap_then_its_cuts_going_final_with_t1_s_skipped_agree() {
    let (mut live, mut s, mut oracle, mut all, ts) = back_to_back(&[300]);
    let (t1, t2) = (ts[0], ts[1]);
    let before = live.reruns();
    let mut votes = 0u64;
    for f in (t1.0 + K..t2.0).step_by(K as usize) {
        let cut = cut_at(&s, 1000 + f, f);
        let theirs = oracle.root_at_cut(&cut, &mut all).expect("the others' root");
        assert_eq!(live.root_at_cut(&cut, &mut s), Ok(theirs), "the vote at {f}, T1 {t1:?}, T2 {t2:?}");
        votes += 1;
    }
    let counts = live.reruns();
    let (roots, frames) = (counts.gap_roots - before.gap_roots, counts.gap_frames - before.gap_frames);
    eprintln!("MEASURED {votes} votes in the gap {t1:?}..{t2:?}: {roots} by C2', {frames} frames re-stepped");
    assert!(roots > 0, "{counts:?}");
    assert!(frames <= (t2.0 - t1.0) + K * votes, "about the gap once: {frames} frames for {votes} votes");
    let low = cut_at(&s, 1064, 64);
    let theirs = oracle.root_at_cut(&low, &mut all).expect("the others' root");
    assert_eq!(live.finalize(&FinalCut { cut: low, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    let seen = finalize_each(&mut live, &mut s, &mut oracle, &mut all, t1.0 + K, t2.0);
    assert!(seen.iter().all(|(_, v)| *v == Finalized::Agreed), "T1 {t1:?}, T2 {t2:?}: {seen:?}");
}

/// (ii): finality skips T1's cut (the first cut final above the low one is in the gap): every cut from T1 + K to T2
/// still goes final `Agreed`, with the others' root.
#[test]
fn a_gap_cut_going_final_with_t1_s_cut_skipped_agrees() {
    let (mut live, mut s, mut oracle, mut all, ts) = back_to_back(&[204]);
    let (t1, t2) = (ts[0], ts[1]);
    let low = cut_at(&s, 1064, 64);
    let theirs = oracle.root_at_cut(&low, &mut all).expect("the others' root");
    assert_eq!(live.finalize(&FinalCut { cut: low, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    let seen = finalize_each(&mut live, &mut s, &mut oracle, &mut all, t1.0 + K, t2.0);
    assert!(seen.iter().all(|(_, v)| *v == Finalized::Agreed), "T1 {t1:?}, T2 {t2:?}: {seen:?}");
    let counts = live.reruns();
    assert!(counts.gap_roots > 0, "C2' rooted the first gap cut: {counts:?}");
}

/// (ii), @engine-architect's base check: a cut in the gap whose set at T1 isn't T1's held state's vector (it leaves
/// out one chain's entries from a frame below T1) never roots from that state: `NotReady`, the base declined, with T1's
/// cut skipped so nothing else roots the gap. The same cut with its full set then goes final `Agreed`.
#[test]
fn a_gap_cut_whose_set_at_t1_differs_never_roots_from_t1_s_state() {
    let (mut live, mut s, mut oracle, mut all, ts) = back_to_back(&[204]);
    let (t1, t2) = (ts[0], ts[1]);
    let low = cut_at(&s, 1064, 64);
    let theirs = oracle.root_at_cut(&low, &mut all).expect("the others' root");
    assert_eq!(live.finalize(&FinalCut { cut: low, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    let at = t1.0 + K;
    // The newest entry stamped in (64, T1): the short cut names its chain only up to the entry before it.
    let (&f, e) = (s.entries.range(Frame(65)..t1).flat_map(|(f, es)| es.iter().map(move |e| (f, e))))
        .next_back()
        .expect("an entry between the floor and T1");
    let (chain, seq) = (e.entry.chain, e.entry.seq);
    let mut short = cut_at(&s, 5000 + at, at);
    short.heads.retain(|h| h.chain != chain);
    let before = (s.entries.values().flatten())
        .filter(|x| x.entry.chain == chain && x.entry.seq < seq)
        .max_by_key(|x| x.entry.seq);
    if let Some(x) = before {
        short.heads.push(ChainHead { chain, author: x.entry.author, seq: x.entry.seq, entry: x.id() });
        short.heads.sort_by_key(|a| a.chain);
    }
    let theirs = oracle.root_at_cut(&short, &mut all).expect("the others' root at the short cut");
    let verdict = live.finalize(&FinalCut { cut: short, root: theirs, voters: vec![] }, &mut s);
    let counts = live.reruns();
    assert_eq!(verdict, Finalized::NotReady, "the entry at {f:?} left out, T1 {t1:?}: {counts:?}");
    assert!(counts.gap_declined > 0 && counts.gap_roots == 0, "the base declined: {counts:?}");
    let seen = finalize_each(&mut live, &mut s, &mut oracle, &mut all, at, t2.0);
    assert!(seen.iter().all(|(_, v)| *v == Finalized::Agreed), "T1 {t1:?}, T2 {t2:?}: {seen:?}");
}

/// (ii): a chain of three swaps, each later job starting above the T before it: two gaps, each rooted from its own T's
/// held state, and every cut from T1 to T3 goes final `Agreed`.
#[test]
fn a_chain_of_three_swaps_roots_every_cut_from_t1_to_t3() {
    let (mut live, mut s, mut oracle, mut all, ts) = back_to_back(&[204, 300]);
    let low = cut_at(&s, 1064, 64);
    let theirs = oracle.root_at_cut(&low, &mut all).expect("the others' root");
    assert_eq!(live.finalize(&FinalCut { cut: low, root: theirs, voters: vec![] }, &mut s), Finalized::Agreed);
    let seen = finalize_each(&mut live, &mut s, &mut oracle, &mut all, ts[0].0, ts[2].0);
    assert!(seen.iter().all(|(_, v)| *v == Finalized::Agreed), "Ts {ts:?}: {seen:?}");
}

/// [`rebased_below_t`]: a cut final at T, the next cuts while the live line keeps the swap's ((ii)).
#[test]
fn a_cut_below_t_lacking_the_late_pushes_going_final_after_the_swap_keeps_the_swap_s_line() {
    rebased_below_t(Rebased::default());
}

/// [`rebased_below_t`] with the re-base's own change report on the next advance, as pe-agree sends it: a roll-back to
/// T, no lower, and no job (@fable-reviewer's needed 2 on (ii)).
#[test]
fn a_re_base_s_own_report_below_t_rolls_the_live_line_back_to_t_and_starts_no_job() {
    rebased_below_t(Rebased { report: true, ..Rebased::default() });
}

/// [`rebased_below_t`] with two cuts made before the pushes going final in a row (@fable-reviewer's B.1).
#[test]
fn two_cuts_lacking_late_pushes_going_final_after_the_swap_each_root_their_own_set() {
    rebased_below_t(Rebased { two_lacking: true, ..Rebased::default() });
}

/// [`rebased_below_t`] with no cut final at T: the first at or above T is above it.
#[test]
fn a_cut_lacking_late_pushes_re_based_below_t_with_none_final_at_t_keeps_the_next_cut_right() {
    rebased_below_t(Rebased { skip_t: true, ..Rebased::default() });
}

/// Fix (i)'s backstop, kept tested since (ii) took its path away ([`ReplicaImpl::with_rebase_below_t`]): the re-base
/// rolls the live line back to the floor as before, in pe-app's order (the second job swaps first), and the floor's
/// move to T re-bases it: every cut `Agreed`, the mark counted.
#[test]
fn a_cut_lacking_late_pushes_re_based_below_t_then_a_second_swap_keeps_the_next_cut_right() {
    rebased_below_t(Rebased { second_first: true, old_rebase: true, ..Rebased::default() });
}

/// Fix (i)'s backstop without the second swap first.
#[test]
fn with_the_old_re_base_below_t_fix_i_s_mark_keeps_the_next_cut_right() {
    rebased_below_t(Rebased { old_rebase: true, ..Rebased::default() });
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

/// The re-sim frame budget's R2 (replica.md 4.4; @engine-architect's rows of 2026-12-01): the floor at 40, the live line
/// at 100, and a push stamped at 60 arrives, 40 frames deep, predicted at 5 ms + 40 x 1 ms against a 1 ms inline
/// budget. It goes to the job: the live line doesn't roll back. A cut holding it is `Pending` with no inline re-step,
/// and finalized it is `NotReady`, never `Diverged`. A cut below the push is the live line's, rooted at once. After the
/// swap the cut holding it has the oracle's root and goes final as `Agreed`, and the live line is the oracle's.
#[test]
fn a_deep_change_above_the_floor_goes_to_the_job_and_its_cuts_wait_for_the_swap() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 40, Some(0), None);
    assert_eq!(live.floor_frame(), Frame(40));
    live.advance(Frame(100), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    let faults = live.faults();
    s.add(late.expect("held back"));
    let out = live.advance(Frame(102), &mut s);
    assert_eq!(out.rolled_back_to, None, "no rollback: {out:?}");
    assert_eq!(live.reruns().deferred, 1);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(102), &mut all);
    // Below the push: the live line's, as it stepped exactly the cut's entries.
    let c56 = cut_at(&s, 7, 56);
    assert_eq!(live.root_at_cut(&c56, &mut s).ok(), oracle.grid_root(Frame(56)), "below the push");
    let c64 = cut_at(&s, 8, 64);
    let scratch = live.scratch().frames;
    assert_eq!(live.root_at_cut(&c64, &mut s), Err(RootError::Pending), "the job's to root");
    assert_eq!(live.scratch().frames, scratch, "no inline re-step for it");
    let want = oracle.grid_root(Frame(64)).expect("the oracle's root");
    let fc = FinalCut { cut: c64.clone(), root: want, voters: vec![] };
    assert_eq!(live.finalize(&fc, &mut s), Finalized::NotReady);
    let mut present = 102;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if live.reruns().swaps == 0 {
            assert_eq!(live.finalize(&fc, &mut s), Finalized::NotReady, "before the swap, at {present}");
        }
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    assert!(counts.deferred_cuts >= 1, "{counts:?}");
    // (b), @fable-reviewer's condition 2: the copy's root, with no re-step from the push on the live thread.
    let scratch = live.scratch().frames;
    assert_eq!(live.root_at_cut(&c64, &mut s), Ok(want), "the copy's root, the oracle's");
    assert_eq!(live.scratch().frames, scratch, "no inline re-step for it after the swap");
    assert_eq!(live.finalize(&fc, &mut s), Finalized::Agreed);
    live.advance(Frame(present + 2), &mut s);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the late push");
    let next = (present + 2) / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the live root at {next}");
    assert_eq!(live.faults(), faults);
}

/// R2 (@engine-architect's row): a deferred push at 60, and before its job's swap a final cut at 64 that leaves it out
/// moves the floor past it. The marker is moot from there and P3's path owns the push: the live line lacks it below the
/// floor. A later cut that holds it roots from the swap (the oracle's root), goes final as `Agreed`, and nothing counts a
/// fault; the live line ends at the oracle's state.
#[test]
fn a_deferred_change_the_floor_passes_before_its_swap_roots_from_the_swap() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(100), &mut s);
    // Taken before the push arrives: the cut at 64 leaves it out.
    let c64 = cut_at(&s, 8, 64);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    let faults = live.faults();
    s.add(late.expect("held back"));
    live.advance(Frame(102), &mut s);
    assert_eq!(live.reruns().deferred, 1);
    let r64 = live.root_at_cut(&c64, &mut s).expect("the live line's root, without the push");
    assert_eq!(live.finalize(&FinalCut { cut: c64, root: r64, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(live.floor_frame(), Frame(64), "the floor passed the deferred push");
    let mut present = 102;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    let c72 = cut_at(&s, 9, 72);
    let want = oracle.grid_root(Frame(72)).expect("the oracle's root");
    assert_eq!(live.root_at_cut(&c72, &mut s), Ok(want), "the swap's root at 72");
    assert_eq!(live.finalize(&FinalCut { cut: c72, root: want, voters: vec![] }, &mut s), Finalized::Agreed);
    live.advance(Frame(present + 2), &mut s);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the push");
    assert_eq!(live.faults(), faults);
}

/// R2 (@fable-reviewer's case): a cut that holds a deferred push but leaves out an entry the copy stepped (the push's
/// chain's next entry, at 84, stepped on time) differs from the live line at the push, so the marker puts it on the
/// job's line; but the copy passed its frame with a larger set, so no root of the copy's is its. Before the swap it
/// waits (`Pending`). After the swap it goes back to the ordinary path, re-stepped from its first difference, and has
/// the root a replica that never deferred gives it: never stranded, and no fault.
#[test]
fn a_cut_holding_part_of_what_the_copy_stepped_roots_on_the_ordinary_path() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    let (inline, mut s2, late2) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut inline = inline.with_reruns().with_swaps(15);
    for (r, src) in [(&mut live, &mut s), (&mut inline, &mut s2)] {
        drive(r, src, 40, Some(0), None);
        r.advance(Frame(100), src);
    }
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    let push = late.expect("held back");
    let (chain, author, seq, id) = (push.entry.chain, push.entry.author, push.entry.seq, push.id());
    s.add(push);
    s2.add(late2.expect("held back"));
    live.advance(Frame(102), &mut s);
    inline.advance(Frame(102), &mut s2);
    assert_eq!((live.reruns().deferred, inline.reruns().deferred), (1, 0));
    // The cut at 88 names the push as its chain's head, leaving out the chain's next entry (at 84).
    let mut c88 = cut_at(&s, 11, 88);
    let i = c88.heads.iter().position(|h| h.chain == chain).expect("the push's chain");
    assert!(c88.heads[i].seq > seq, "the chain has an entry past the push below 88: {:?}", c88.heads[i]);
    c88.heads[i] = ChainHead { chain, author, seq, entry: id };
    let faults = live.faults();
    assert_eq!(live.root_at_cut(&c88, &mut s), Err(RootError::Pending), "the job's to answer before the swap");
    let mut present = 102;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        inline.advance(Frame(present), &mut s2);
    }
    assert_eq!(live.reruns().swaps, 1, "{:?}", live.reruns());
    let want = inline.root_at_cut(&c88, &mut s2).expect("the root without a deferral");
    assert_eq!(live.root_at_cut(&c88, &mut s), Ok(want), "re-stepped on the ordinary path");
    assert_eq!(live.rerun_status().stranded, 0);
    assert_eq!(live.faults(), faults);
}

/// The same push within the inline budget: an ordinary rollback, nothing deferred, and its record says inline.
#[test]
fn a_change_within_the_inline_budget_rolls_back_as_before() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(100), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(100)));
    let _ = live.resim_report();
    s.add(late.expect("held back"));
    let out = live.advance(Frame(102), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k <= Frame(60)), "{out:?}");
    assert_eq!(live.reruns().deferred, 0);
    let ended = live.resim_report().ended;
    assert!(ended.iter().any(|r| !r.on_thread && r.finished && r.frames >= 40), "{ended:?}");
}

/// R2's fallback: the job a deferred push went to fails (its copy can't step), so the live line goes back to the push
/// and steps it itself, as an inline rollback would have. Nothing is lost: no cut goes to rung 2, and the live line
/// ends at the oracle's state. The failed job counts its fault, as any does.
#[test]
fn a_deferred_change_whose_job_fails_is_put_back_on_the_live_line() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15).with_job_wrapper(fails);
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(100), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    s.add(late.expect("held back"));
    let mut present = 100;
    let mut back = None;
    while live.reruns().deferred_put_back == 0 && present < 200 {
        present += 2;
        let out = live.advance(Frame(present), &mut s);
        back = back.or(out.rolled_back_to);
    }
    let counts = live.reruns();
    assert_eq!((counts.deferred, counts.deferred_put_back, counts.failed), (1, 1, 1), "{counts:?}");
    assert!(back.is_some_and(|k| k <= Frame(60)), "the advance says the live line went back: {back:?}");
    live.advance(Frame(present + 2), &mut s);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the late push");
    let c64 = cut_at(&s, 8, 64);
    assert_eq!(live.root_at_cut(&c64, &mut s).ok(), oracle.grid_root(Frame(64)), "rooted on the live line, not rung 2");
}

/// R2: while the job for a deferred push at 60 runs, a change at 50 is reported and goes inline (the budget is lifted,
/// so it fits): the live line rolls back below the push and steps it inline, and the job, which had only the push to bring,
/// is dropped rather than swapping in what the live line now holds.
#[test]
fn an_inline_rollback_below_a_deferred_change_drops_its_job() {
    let (live, mut s, held) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15).with_job_wrapper(never_swaps);
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(120), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    s.add(held.expect("held back"));
    live.advance(Frame(122), &mut s);
    assert_eq!(live.reruns().deferred, 1);
    assert!(live.rerun_frame().is_some() || live.rerun_reads().is_some(), "the push's job runs");
    live.set_inline_budget(None);
    // A change reported at 50 (the source's report alone: the live line re-steps from there).
    s.changed = Some(Frame(50));
    let out = live.advance(Frame(124), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k <= Frame(50)), "{out:?}");
    let counts = live.reruns();
    assert_eq!(counts.deferred_dropped, 1, "{counts:?}");
    assert!(live.rerun_frame().is_none(), "no job left");
    live.advance(Frame(126), &mut s);
    // The dropped job's record ends unfinished (@engine-architect's L1 on Part 1); the inline rollback's finished.
    let rep = pe_seams::Replica::resim_report(&mut live);
    let unfinished: Vec<_> = rep.ended.iter().filter(|e| !e.finished).collect();
    assert_eq!(unfinished.len(), 1, "{:?}", rep.ended);
    assert!(unfinished[0].from <= Frame(60), "the job's, from its base: {:?}", unfinished[0]);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(126), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the push");
}

/// (b)'s rows (@engine-architect, @fable-reviewer): the pushed pit twice over the same entries, the pushes stamped at
/// `held` taken out of both sources. `routed` sends every rollback whose cost is known to a job (seeded costs, a 1 ms
/// budget); `inline` never defers (no budget: every rollback inline, re-runs and swaps as before R2), the never-deferred
/// replica the rows compare with. Both are driven to 40 (the floor, the cuts final) and stepped to 100.
struct Pair {
    routed: ReplicaImpl<PeWorld>,
    s: Source,
    inline: ReplicaImpl<PeWorld>,
    s2: Source,
    held: BTreeMap<u64, SignedEntry>,
    present: u64,
}

impl Pair {
    fn new(held: &[u64]) -> Pair {
        Pair::with_ring(held, None)
    }

    /// As [`Pair::new`], both replicas keeping the keyframe ring's `policy` (`None`: the default).
    fn with_ring(held: &[u64], policy: Option<pe_replica::ring::Policy>) -> Pair {
        let pit = || match policy {
            None => small_pit(600, 16, 10_000, Some(0), None),
            Some(policy) => dense_pit(policy),
        };
        let (routed, mut s, _) = pit();
        let (inline, mut s2, _) = pit();
        let mut taken = BTreeMap::new();
        for &f in held {
            let e = s.entries.remove(&Frame(f)).expect("a push there").remove(0);
            s2.entries.remove(&Frame(f));
            taken.insert(f, e);
        }
        let (mut routed, mut inline) = (routed.with_reruns().with_swaps(15), inline.with_reruns().with_swaps(15));
        drive(&mut routed, &mut s, 40, Some(0), None);
        drive(&mut inline, &mut s2, 40, Some(0), None);
        routed.advance(Frame(100), &mut s);
        inline.advance(Frame(100), &mut s2);
        routed.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
        routed.set_inline_budget(Some(Duration::from_millis(1)));
        Pair { routed, s, inline, s2, held: taken, present: 100 }
    }

    /// The held push at `f` arrives at both.
    fn arrive(&mut self, f: u64) {
        let e = self.held.remove(&f).expect("held");
        self.s.add(e.clone());
        self.s2.add(e);
    }

    fn advance_to(&mut self, present: u64) {
        while self.present < present {
            self.present += 2;
            self.routed.advance(Frame(self.present), &mut self.s);
            self.inline.advance(Frame(self.present), &mut self.s2);
        }
    }

    /// Both stepped on until the routed replica has `swaps` swaps; its last swap's T.
    fn run_to_swap(&mut self, swaps: u64) -> Frame {
        while self.routed.reruns().swaps < swaps && self.present < 560 {
            let p = self.present + 2;
            self.advance_to(p);
        }
        assert_eq!(self.routed.reruns().swaps, swaps, "{:?}", self.routed.reruns());
        self.routed.rerun_floor().expect("a swap stands")
    }

    /// The cut at grid frame `at` from the source, then with each entry of `out` left out (its chain's head moved
    /// below it).
    fn cut_leaving_out(&self, at: u64, out: &[&SignedEntry]) -> Cut {
        let tag: u64 = out.iter().map(|e| e.entry.stamp.0 + 1).sum();
        let mut cut = cut_at(&self.s, at / K + 1000 * tag, at);
        for e in out {
            let i = cut.heads.iter().position(|h| h.chain == e.entry.chain).expect("its chain");
            let below = (self.s.entries.values().flatten())
                .filter(|x| x.entry.chain == e.entry.chain && x.entry.seq < e.entry.seq)
                .max_by_key(|x| x.entry.seq);
            match below {
                Some(b) => {
                    cut.heads[i] =
                        ChainHead { chain: b.entry.chain, author: b.entry.author, seq: b.entry.seq, entry: b.id() }
                }
                None => {
                    cut.heads.remove(i);
                }
            }
        }
        cut
    }

    /// The routed replica's root at `cut` is the never-deferred one's, and both have one.
    fn same_root(&mut self, cut: &Cut, what: &str) {
        let want = self.inline.root_at_cut(cut, &mut self.s2);
        let first = self.inline.first_difference_at(cut, &self.s2);
        let mine = self.routed.first_difference_at(cut, &self.s);
        println!(
            "{what}: cut at {:?} (height {}), present {}, routed T {:?}, copy line {:?}, first difference inline {first:?}, routed {mine:?}",
            cut.at.frame,
            cut.at.height,
            self.present,
            self.routed.rerun_floor(),
            self.routed.copy_line()
        );
        assert!(want.is_ok(), "{what}: the never-deferred root: {want:?}");
        let got = self.routed.root_at_cut(cut, &mut self.s);
        let (exact, counts, status) = (self.routed.swap_exact(), self.routed.reruns(), self.routed.rerun_status());
        let frames = (self.routed.frame(), self.inline.frame());
        assert_eq!(got, want, "{what}: frames {frames:?}, exact {exact}, {counts:?}, {status:?}");
    }

    fn entry_at(&self, f: u64) -> SignedEntry {
        self.s.entries.get(&Frame(f)).and_then(|es| es.first()).cloned().expect("a push there")
    }
}

/// The pushed pit as [`small_pit`] gives it (600 frames, a kept state every 16, horizon 0), with the keyframe ring's
/// `policy` in place of the default.
fn dense_pit(policy: pe_replica::ring::Policy) -> (ReplicaImpl<PeWorld>, Source, Option<SignedEntry>) {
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
    let (mut s, late) = pushes_holding(&world, 616, None);
    s.horizon = Some(Frame(0));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every: 16, window: 10_000, max_bytes: usize::MAX };
    config.policy = policy;
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    (live, s, late)
}

/// @neon-reviewer's 1: after an exact swap (R2 only), a cut at or above T goes final on the ordinary path, not
/// through `finalize_rerun`, and the swap's state ends there too: no swap stands, nothing is under way (so a late pose's
/// preview can run again), no replaced span or exactness is left, and the cut's root is the never-deferring one's.
#[test]
fn a_cut_above_an_exact_swap_going_final_ends_the_swap_s_state() {
    let mut p = Pair::new(&[60]);
    let faults = p.routed.faults();
    p.arrive(60);
    p.advance_to(102);
    let t = p.run_to_swap(1);
    assert!(p.routed.swap_exact(), "an exact swap");
    let at = (t.0 / K + 1) * K;
    p.advance_to(at + 8);
    let cut = cut_at(&p.s, at / K, at);
    let want = p.inline.root_at_cut(&cut, &mut p.s2).expect("the never-deferred root");
    let fc = FinalCut { cut, root: want, voters: vec![] };
    assert_eq!(p.routed.finalize(&fc, &mut p.s), Finalized::Agreed);
    assert_eq!(p.routed.rerun_floor(), None, "the swap's state ended");
    let status = p.routed.rerun_status();
    assert!(!status.under_way, "{status:?}");
    assert_eq!((p.routed.copy_line(), p.routed.swap_exact()), (None, false));
    assert_eq!(p.routed.faults(), faults);
}

/// @neon-reviewer's 3: two deferred pushes, at 84 and then at 54, the second arriving while the first's job runs past
/// it (its copy already above 54), so it waits for the follow-up. The first job's swap brings 84 only: the marker stays on 54, so before the
/// follow-up's swap a cut holding 54 is the job's (`Pending`, no inline re-step), and after it the cut has the
/// never-deferring root.
#[test]
fn a_deferred_change_left_to_the_follow_up_keeps_its_marker_through_the_first_swap() {
    let mut p = Pair::new(&[54, 84]);
    let faults = p.routed.faults();
    // Far enough behind (76 frames) that the first job, 8 frames a tick against the present's 2, still runs when the
    // second push arrives.
    p.advance_to(160);
    p.arrive(84);
    p.advance_to(162);
    p.arrive(54);
    p.advance_to(164);
    let counts = p.routed.reruns();
    assert_eq!((counts.deferred, counts.swaps), (2, 0), "both deferred before the first swap: {counts:?}");
    let t1 = p.run_to_swap(1);
    // Right after the first swap, before the follow-up's (`run_to_swap` stops at it): the cut at T1 holds 54, which the
    // live line (now the first copy's) lacks. With the marker it is the follow-up's to root; without it the exact swap
    // sends it to the ordinary path, an inline re-step from 54 (@fable-reviewer: the window must be asserted, not
    // assumed).
    assert_eq!(p.routed.reruns().swaps, 1, "between the two swaps");
    let cut = cut_at(&p.s, t1.0 / K, t1.0);
    let scratch = p.routed.scratch().frames;
    assert_eq!(p.routed.root_at_cut(&cut, &mut p.s), Err(RootError::Pending), "the follow-up's to root");
    assert_eq!(p.routed.scratch().frames, scratch, "no inline re-step for it");
    let t2 = p.run_to_swap(2);
    p.advance_to(t2.0 + 16);
    let at = (t2.0 / K + 1) * K;
    p.same_root(&p.cut_leaving_out(at, &[]), "holding both, after the follow-up's swap");
    assert_eq!(p.routed.vector(), p.inline.vector(), "both pushes in");
    assert_eq!(p.routed.faults(), faults);
}

/// (b)'s boundary (@engine-architect): the deferred push is stamped at 48, a frame that is both a ring key and a grid
/// cut, and a ring that keeps every key until the swap. What (b) keeps at d is the state before d's entries apply, on
/// both lines: after the swap the routed replica still holds its key and its live root at 48, its live root there is
/// the never-deferring replica's, and a cut at 48 has the same root on both (the oracle's).
#[test]
fn a_swap_keeps_the_key_and_live_root_at_the_deferred_frame() {
    let dense = pe_replica::ring::Policy { spacing: 4, dense: 1_000 };
    let mut p = Pair::with_ring(&[48], Some(dense));
    let faults = p.routed.faults();
    assert!(p.routed.ring_frames().contains(&Frame(48)), "a key at 48: {:?}", p.routed.ring_frames());
    let before = p.routed.live_root(Frame(48)).expect("a live root at 48");
    p.arrive(48);
    p.advance_to(102);
    assert_eq!(p.routed.reruns().deferred, 1);
    let t = p.run_to_swap(1);
    assert_eq!(p.routed.copy_line(), Some((Frame(48), t)), "(b) from the push's frame");
    assert!(p.routed.ring_frames().contains(&Frame(48)), "the key at 48 stayed: {:?}", p.routed.ring_frames());
    let (mine, theirs) = (p.routed.live_root(Frame(48)), p.inline.live_root(Frame(48)));
    assert_eq!(mine, Some(before), "the live root at 48 is the state before 48's entries, as before the push");
    assert_eq!(mine, theirs, "and the never-deferring replica's");
    let keys: Vec<Frame> = p.routed.ring_frames().into_iter().filter(|k| k.0 > 48 && k.0 < t.0).collect();
    assert!(keys.is_empty(), "no key of the old line inside (48, T): {keys:?}");
    let c48 = cut_at(&p.s, 6, 48);
    p.same_root(&c48, "the cut at 48");
    let push = p.s.entries.get(&Frame(48)).and_then(|es| es.first()).cloned().expect("the push, arrived");
    p.same_root(&p.cut_leaving_out(56, &[&push]), "a cut at 56 leaving the push out, from the state kept at 48");
    let (mut oracle, mut all, _) = dense_pit(dense);
    oracle.advance(Frame(p.present), &mut all);
    assert_eq!(p.routed.root_at_cut(&c48, &mut p.s).ok(), oracle.grid_root(Frame(48)), "the oracle's root at 48");
    assert_eq!(p.routed.faults(), faults);
}

/// (b) is an inline roll-back done elsewhere (@engine-architect's row): a push stamped at 48, a cut frame whose key
/// is the state before 48's entries, arrives 52 frames late and goes to the job. After the swap, the routed replica's
/// ids from the floor to T are the never-deferred one's (so the copy recorded them), its keys at or above the floor
/// are among the never-deferred one's, with the same live root wherever both have one, and
/// every later cut's root is the same.
#[test]
fn a_swap_of_a_deferred_change_leaves_the_history_an_inline_rollback_would() {
    let mut p = Pair::new(&[48]);
    let faults = p.routed.faults();
    assert!(p.routed.ring_frames().contains(&Frame(48)), "a key at the push's frame: {:?}", p.routed.ring_frames());
    p.arrive(48);
    p.advance_to(102);
    assert_eq!((p.routed.reruns().deferred, p.inline.reruns().deferred), (1, 0));
    let t = p.run_to_swap(1);
    let counts = p.routed.reruns();
    assert_eq!((counts.copy_lines, counts.swap_stepped_gap), (1, 0), "{counts:?}");
    for g in 40..t.0 {
        assert_eq!(p.routed.stepped_at(Frame(g)), p.inline.stepped_at(Frame(g)), "the ids at {g}");
    }
    let theirs = p.inline.ring_frames();
    let mine: Vec<Frame> = p.routed.ring_frames().into_iter().filter(|k| k.0 >= 40).collect();
    // The key at 48 (the push's frame) is the state before its entries, the same on both lines: where the ring kept it
    // (its age policy may thin it), its live root is the never-deferred one's (the loop below).
    println!("keys at or above the floor: {mine:?}; the never-deferred replica's: {theirs:?}; T {t:?}");
    for k in &mine {
        assert!(theirs.contains(k), "the key at {k:?} is one the inline roll-back keeps too: {mine:?} {theirs:?}");
        if let (Some(a), Some(b)) = (p.routed.live_root(*k), p.inline.live_root(*k)) {
            assert_eq!(a, b, "the live root at {k:?}");
        }
    }
    for k in 40..t.0 {
        if let (Some(a), Some(b)) = (p.routed.live_root(Frame(k)), p.inline.live_root(Frame(k))) {
            assert_eq!(a, b, "the live root at {k}");
        }
    }
    let end = p.present + 24;
    p.advance_to(end);
    for c in (t.0 / K + 1)..=(end / K) {
        assert_eq!(p.routed.grid_root(Frame(c * K)), p.inline.grid_root(Frame(c * K)), "the live root at {}", c * K);
    }
    assert_eq!(p.routed.vector(), p.inline.vector());
    assert_eq!(p.routed.faults(), faults);
}

/// @fable-reviewer's case 1 against (b): after the swap, a cut above T that leaves the deferred push out, and an
/// on-time entry stamped at or above T too, has the never-deferred replica's root (from the old line's key at or below
/// the push), never one from a key holding the push.
#[test]
fn a_cut_above_the_swap_leaving_the_deferred_push_out_roots_as_without_deferral() {
    let mut p = Pair::new(&[60]);
    let faults = p.routed.faults();
    let push = p.held.get(&60).cloned().expect("held");
    p.arrive(60);
    p.advance_to(102);
    let t = p.run_to_swap(1);
    let on_time = p.entry_at(t.0.div_ceil(6) * 6);
    let at = (t.0 / K + 2) * K;
    p.advance_to(at + 4);
    p.same_root(&p.cut_leaving_out(at, &[&push]), "leaving the push out");
    p.same_root(&p.cut_leaving_out(at, &[&push, &on_time]), "leaving the push and an entry above T out");
    p.same_root(&p.cut_leaving_out(at, &[]), "the whole cut");
    assert_eq!(p.routed.faults(), faults);
}

/// @fable-reviewer's case 2 against (b): two deferred pushes, at 60 and at 120, each swapped in (T0, then T). A cut in
/// [T0, T) that leaves the first push out, once identical to the live line otherwise and once leaving the second out
/// too, has the never-deferred root.
#[test]
fn after_two_swaps_a_cut_leaving_the_first_push_out_roots_as_without_deferral() {
    let mut p = Pair::new(&[60, 120]);
    let faults = p.routed.faults();
    let first = p.held.get(&60).cloned().expect("held");
    let second = p.held.get(&120).cloned().expect("held");
    p.arrive(60);
    p.advance_to(102);
    let t0 = p.run_to_swap(1);
    assert!(t0.0 <= 120, "the first swap's T {t0:?} is at or below the second push");
    p.advance_to(150);
    p.arrive(120);
    p.advance_to(152);
    assert_eq!(p.routed.reruns().deferred, 2, "{:?}", p.routed.reruns());
    let t = p.run_to_swap(2);
    let at = (t0.0 / K + 1) * K;
    assert!(at < t.0, "a grid frame {at} in [T0 {t0:?}, T {t:?})");
    p.same_root(&p.cut_leaving_out(at.max(128), &[&first]), "leaving the first push out");
    p.same_root(&p.cut_leaving_out(at.max(128), &[&first, &second]), "leaving both out");
    p.same_root(&p.cut_leaving_out(at, &[&first]), "leaving the first push out, just above T0");
    assert_eq!(p.routed.faults(), faults);
}

/// @fable-reviewer's third row: after a swap at T0, a change reported below T0 (the routing's known limit: the live
/// line rolls back to T0 only, and the job brings it), then that job's swap. A cut that leaves the change out has the
/// never-deferred root, and so does one that holds it.
#[test]
fn a_change_below_a_standing_swap_then_its_swap_roots_cuts_as_without_deferral() {
    let mut p = Pair::new(&[60, 90]);
    let faults = p.routed.faults();
    let below = p.held.get(&90).cloned().expect("held");
    p.arrive(60);
    p.advance_to(102);
    let t0 = p.run_to_swap(1);
    assert!(t0.0 > 90, "the first swap's T {t0:?} is above the second push");
    p.arrive(90);
    p.advance_to(p.present + 2);
    let t = p.run_to_swap(2);
    // The unmarked case of (b)'s equivalence (@engine-architect): the ids from the floor to T are the never-deferred
    // replica's, and so are the live roots wherever both have one.
    for g in 40..t.0 {
        assert_eq!(p.routed.stepped_at(Frame(g)), p.inline.stepped_at(Frame(g)), "the ids at {g}");
        if let (Some(a), Some(b)) = (p.routed.live_root(Frame(g)), p.inline.live_root(Frame(g))) {
            assert_eq!(a, b, "the live root at {g}");
        }
    }
    let at = (t.0 / K) * K - K;
    p.advance_to(t.0 + 8);
    p.same_root(&p.cut_leaving_out(at, &[&below]), "leaving the change below T0 out");
    p.same_root(&p.cut_leaving_out(at, &[]), "holding it");
    p.advance_to(t.0 + 24);
    p.same_root(&p.cut_leaving_out((t.0 / K + 1) * K, &[&below]), "above T, leaving it out");
    assert_eq!(p.routed.faults(), faults);
}

/// (b) with P3 (@engine-architect's condition 4): a push below the floor (at 30, which the floor's cut left out) and a
/// deferred one above it (at 60). The job brings both; P3's entry below the floor keeps its floor vectors. The routed
/// replica ends at the never-deferred one's state, a cut holding both has its root, and so do the live roots. (A cut
/// above a P3 swap that leaves a late entry out is stranded on both replicas, as before R2: P3's own rule.)
#[test]
fn a_late_push_below_the_floor_and_a_deferred_one_above_it_end_as_without_deferral() {
    let mut p = Pair::new(&[30, 60]);
    let faults = p.routed.faults();
    p.arrive(30);
    p.advance_to(102);
    p.arrive(60);
    p.advance_to(104);
    let end = p.run_to_swap(p.routed.reruns().swaps.max(1)).0 + 40;
    while !(p.routed.rerun_idle() && p.routed.reruns().swaps >= 1) && p.present < 500 {
        let q = p.present + 2;
        p.advance_to(q);
    }
    p.advance_to(end.max(p.present));
    assert_eq!(p.routed.vector(), p.inline.vector(), "both pushes in");
    let at = (p.present / K - 2) * K;
    p.same_root(&p.cut_leaving_out(at, &[]), "both");
    assert_eq!(p.routed.grid_root(Frame(at)), p.inline.grid_root(Frame(at)));
    assert_eq!(p.routed.faults(), faults);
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

/// A swap at the floor installed a state holding the author's own held-over push over the floor's key (glue item,
/// fault 3: the returner of pe-app's loaded-machine dark row with every member reading cuts out 32 entries a tick,
/// 2026-12-05, whose floor state held 206 of its own entries its floor's cut left out). The push at 48 is stepped on
/// time, and the final cuts to 56 leave it out (its chain's head stays below it), so it is held over. Another
/// author's push at 36 comes late, below the floor: a job, and with the present waiting at the floor, the swap's T was
/// the floor, its state the copy's, which holds both. The floor's key must stay its cut's: a later cut that still
/// leaves the push out was rooted from that key, `Diverged` where the fold's mark agreed with it (the app's row) and
/// `Pending` for good where it didn't (this order on main). Now no swap lands on the floor; it comes once the present
/// moves on, and a cut holding both pushes goes final at the oracle's root.
#[test]
fn a_swap_never_replaces_the_floor_s_key_with_a_state_its_cut_leaves_out() {
    const OWN: u64 = 48;
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(36));
    let late = late.expect("held back");
    let mut live = live.with_reruns().with_swaps(15);
    let own = s.entries[&Frame(OWN)][0].entry.clone();
    assert_ne!(own.chain, late.entry.chain, "two authors");
    // The sets made before the late push came, which leave the own push out: its chain stops below it.
    let (mut before, mut ws_before, _) = small_pit(400, 16, 10_000, None, Some(36));
    for es in ws_before.entries.values_mut() {
        es.retain(|e| e.entry.chain != own.chain || e.entry.seq < own.seq);
    }
    let mut height = 0;
    for f in (K..=56).step_by(K as usize) {
        live.advance(Frame(f), &mut s);
        before.advance(Frame(f), &mut ws_before);
        height += 1;
        let cut = cut_at(&ws_before, height, f);
        let root = live.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(Some(root), before.grid_root(Frame(f)), "the set without the own push at {f}");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
    assert_eq!(live.floor_frame(), Frame(56));
    let floor_set = vector_below(&ws_before, 56);
    assert_eq!(live.key_vector(Frame(56)), Some(&floor_set), "the floor's key is its cut's");
    s.add(late);
    // The present waits at the floor while the job reaches it.
    for _ in 0..200 {
        live.advance(Frame(56), &mut s);
    }
    assert_eq!(live.key_vector(Frame(56)), Some(&floor_set), "the floor's key is still its cut's: {:?}", live.reruns());
    // The present moves on: the swap lands above the floor, and a cut holding both pushes goes final.
    let mut present = 56;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("the swap");
    assert!(t > Frame(56), "above the floor: T {t:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    let g = t.0 + K;
    while present < g + 2 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    oracle.advance(Frame(present), &mut all);
    let cut = cut_at(&s, height + 1, g);
    let fc = FinalCut { cut, root: oracle.grid_root(Frame(g)).expect("the oracle's"), voters: vec![] };
    let mut verdict = live.finalize(&fc, &mut s);
    for _ in 0..100 {
        if verdict != Finalized::NotReady {
            break;
        }
        present += 2;
        live.advance(Frame(present), &mut s);
        verdict = live.finalize(&fc, &mut s);
    }
    assert_eq!(verdict, Finalized::Agreed, "the cut at {g} holding both pushes, at the oracle's root");
    assert_eq!(live.reruns().install_failed, 0, "the wait cost no failed install (@fable-reviewer's Low 3)");
}

/// Fault 3's guard (glue item): a floor state made wrong by hand, as the swap on the floor made it before the cure
/// ([`ReplicaImpl::with_swap_at_the_floor`]), in the row's order. A later cut that leaves the held-over push out has its
/// head below the floor's vector on that chain: it goes to rung 2, `Damaged` and counted, whichever answer the
/// live-or-held choice would have given. With `marked`, as in the loaded-machine row, a second late push (at 30, below
/// the floor) re-runs and swaps in above the cut, and the fold's mark at the floor agrees with the floor's key: the cut
/// takes the live path from that key (a wrong root, `Diverged`). Without, it doesn't (`Pending` for good).
fn floor_past_the_cut(marked: bool) {
    const OWN: u64 = 48;
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(36));
    let late = late.expect("held back");
    let second = marked.then(|| {
        let at = s.entries.get_mut(&Frame(30)).expect("a push at 30");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(30));
        }
        e
    });
    let mut live = live.with_reruns().with_swaps(15).with_swap_at_the_floor();
    let own = s.entries[&Frame(OWN)][0].entry.clone();
    let (_, mut ws, _) = small_pit(400, 16, 10_000, None, None);
    for es in ws.entries.values_mut() {
        es.retain(|e| e.entry.chain != own.chain || e.entry.seq < own.seq);
    }
    let (mut before, mut ws_before, _) = small_pit(400, 16, 10_000, None, Some(36));
    for es in ws_before.entries.values_mut() {
        es.retain(|e| e.entry.chain != own.chain || e.entry.seq < own.seq);
    }
    let mut height = 0;
    for f in (K..=56).step_by(K as usize) {
        live.advance(Frame(f), &mut s);
        before.advance(Frame(f), &mut ws_before);
        height += 1;
        let cut = cut_at(&ws_before, height, f);
        let root = live.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
    s.add(late);
    for _ in 0..200 {
        if live.reruns().swaps > 0 {
            break;
        }
        live.advance(Frame(56), &mut s);
    }
    assert_eq!(live.rerun_floor(), Some(Frame(56)), "the swap on the floor (the hook)");
    let mut present = 56;
    if let Some(e) = second {
        while present < 100 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        s.add(e);
        while live.reruns().swaps < 2 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let t2 = live.rerun_floor().expect("the second swap");
        assert!(t2 > Frame(64), "the second swap above the cut: {t2:?}");
        live.mark_the_floor_as_its_key();
    }
    present = present.max(66);
    live.advance(Frame(present), &mut s);
    let cut = cut_at(&ws, height + 1, 64);
    let fc = FinalCut { cut, root: Hash([7; 32]), voters: vec![] };
    let mut verdict = live.finalize(&fc, &mut s);
    for _ in 0..20 {
        if verdict != Finalized::NotReady {
            break;
        }
        present += 2;
        live.advance(Frame(present), &mut s);
        verdict = live.finalize(&fc, &mut s);
    }
    assert_eq!(verdict, Finalized::Damaged, "to rung 2, never a root from a wrong floor");
    assert!(live.reruns().floor_past_cut > 0, "counted: {:?}", live.reruns());
}

#[test]
fn a_floor_state_past_a_later_cut_s_head_sends_it_to_rung_2_not_a_wait() {
    floor_past_the_cut(false);
}

#[test]
fn a_floor_state_past_a_later_cut_s_head_sends_it_to_rung_2_not_a_wrong_root() {
    floor_past_the_cut(true);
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
    // The job's record ends unfinished: its swap wasn't installed (@neon-reviewer's Low on the Part 1 Lows).
    let rep = pe_seams::Replica::resim_report(&mut live);
    let unfinished: Vec<_> = rep.ended.iter().filter(|e| !e.finished).collect();
    assert_eq!(unfinished.len(), 1, "{:?}", rep.ended);
    assert!(unfinished[0].from <= Frame(60), "the job's, from its base: {:?}", unfinished[0]);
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

/// The held-over item's run (pe-replica-a-held-over-re-run-job-seeded-from-a-b; @shader-lang's app trace i2r-trace3,
/// @fable-reviewer's reading): a chain dark from 54 while the others' cuts go final to 288, then finality stalls while
/// the present runs on to 1000. The dark chain's backlog arrives, and its job re-runs from below 54 and swaps in at T,
/// more than eight seconds of frames above the floor, so the job's kept states (its newest eight, one a second) are
/// all above the floor. Then a cut made before the backlog came, lacking it, goes final eight grid steps above the
/// floor (a kept re-base, (ii)), and the cuts holding it go final after, up past T: from the next grid frame, or with
/// `from_t` from T. Before (A) the held-over rule started a job for the backlog's part in the lacking cut's span, from
/// below every kept state of the first job's. `gone`: the source drops its frames below it after the swap, as
/// pe-agree's time cap does. `second`: another chain is dark from that frame to 1000 too (in the lacking cut's source
/// as well), and its backlog arrives after the lacking cut goes final, so a second job swaps in before the cuts holding
/// the first backlog go final, from above the kept re-base's span or from below it. `old_rebase`: the lacking cut's
/// re-base rolls the live line back below T, as before (ii).
fn held_over_run(o: HeldRun) -> HeldOver {
    let HeldRun { gone, from_t, second, old_rebase } = o;
    let (live, mut s, _) = small_pit(1200, 16, 10_000, Some(30), None);
    let mut live = live.with_reruns().with_swaps(15);
    if old_rebase {
        live = live.with_rebase_below_t();
    }
    let dark = s.entries.get(&Frame(54)).and_then(|es| es.first()).expect("a push at 54").entry.chain;
    let mut held: Vec<SignedEntry> = Vec::new();
    // Its entries from 54 up to 1000 are its backlog; from 1000 on it sends on time, as in the oracle's source.
    for es in s.entries.range_mut(Frame(54)..Frame(1000)).map(|(_, es)| es) {
        held.extend(es.iter().filter(|e| e.entry.chain == dark).cloned());
        es.retain(|e| e.entry.chain != dark);
    }
    let other = second.map(|x| {
        let found = s.entries.range(Frame(x)..).flat_map(|(_, es)| es).find(|e| e.entry.chain != dark);
        (x, found.expect("another chain's push").entry.chain)
    });
    let mut held2: Vec<SignedEntry> = Vec::new();
    if let Some((x, b)) = other {
        for es in s.entries.range_mut(Frame(x)..Frame(1000)).map(|(_, es)| es) {
            held2.extend(es.iter().filter(|e| e.entry.chain == b).cloned());
            es.retain(|e| e.entry.chain != b);
        }
    }
    // The source without the backlogs, for the cut made before they came.
    let (mut without, mut ws, _) = small_pit(1200, 16, 10_000, None, None);
    for es in ws.entries.range_mut(Frame(54)..).map(|(_, es)| es) {
        es.retain(|e| e.entry.chain != dark || e.entry.stamp >= Frame(1000));
        if let Some((x, b)) = other {
            es.retain(|e| e.entry.chain != b || e.entry.stamp < Frame(x) || e.entry.stamp >= Frame(1000));
        }
    }
    let (mut oracle, mut all, _) = small_pit(1200, 16, 10_000, None, None);
    drive(&mut live, &mut s, 300, Some(1), None);
    let floor = live.floor_frame();
    assert!(floor >= Frame(288) && floor < Frame(300), "the others' cuts final to about 296: {floor:?}");
    let span = |src: &Source, to: u64| -> Vec<pe_seams::EntryRef> {
        src.entries.range(floor..Frame(to)).flat_map(|(_, es)| es.iter().map(SignedEntry::id)).collect()
    };
    // Finality stalls; the present runs on.
    let mut present = 300;
    while present < 1000 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let faults = live.faults();
    let newest = held.iter().map(|e| e.entry.stamp).max().expect("held");
    for e in held {
        s.add(e);
    }
    s.horizon = Some(newest);
    while live.reruns().swaps == 0 && present < 1400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("the backlog's job swapped in");
    let hz = u64::from(pe_seams::SimRate::DEFAULT.hz());
    assert!(t.0 > floor.0 + 8 * hz, "T {t:?} more than eight seconds above the floor {floor:?}");
    let first = live.reruns();
    assert_eq!((first.started, first.swaps, first.failed), (1, 1, 0), "the backlog's job: {first:?}");
    if let Some(g) = gone {
        s.gone = Frame(g);
    }
    // The cut made before the backlog came, eight grid steps above the floor: it lacks the backlog there.
    let lacking_at = floor.0 + 8 * K;
    without.advance(Frame(lacking_at + 2), &mut ws);
    let lacking = cut_at(&ws, 2001, lacking_at);
    let root = without.grid_root(Frame(lacking_at)).expect("the set without the backlog");
    assert_eq!(live.finalize(&FinalCut { cut: lacking, root, voters: vec![] }, &mut s), Finalized::Agreed);
    present += 2;
    live.advance(Frame(present), &mut s);
    // The second backlog: its job swaps in at a later T before the cuts holding the first go final.
    let t = if held2.is_empty() {
        t
    } else {
        for e in held2 {
            s.add(e);
        }
        while (live.reruns().swaps < 2 || live.rerun_status().job.is_some()) && present < 3000 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 2, "the second backlog's job swapped in: {:?}", live.reruns());
        live.rerun_floor().expect("a swap stands")
    };
    // The cuts holding it, from the next one up past T, each at the oracle's root.
    oracle.advance(Frame(t.0 + 4 * K + 2), &mut all);
    let mut height = 2001;
    let mut g = if from_t { t.0 } else { lacking_at + K };
    let mut roots = Vec::new();
    let mut outcomes_differ = None;
    let mut corrected = None;
    while g <= t.0 + 2 * K {
        height += 1;
        let cut = cut_at(&s, height, g);
        let want = oracle.grid_root(Frame(g)).expect("the oracle's");
        let fc = FinalCut { cut, root: want, voters: vec![] };
        let mut verdict = live.finalize(&fc, &mut s);
        while verdict == Finalized::NotReady && present < 2000 {
            present += 2;
            live.advance(Frame(present), &mut s);
            verdict = live.finalize(&fc, &mut s);
        }
        roots.push((g, verdict));
        present += 2;
        let out = live.advance(Frame(present), &mut s);
        // Right after the first cut holding the backlog: the outcomes in the kept re-base's span are the history's
        // that holds it, the reference's, not the lacking cut's.
        if outcomes_differ.is_none() {
            corrected = out.corrected_from;
            let ids = span(&s, lacking_at);
            outcomes_differ = Some(ids.into_iter().filter(|e| live.outcome(e) != oracle.outcome(e)).collect());
        }
        g += if g < t.0 { (t.0 - g).min(8 * K) / K * K } else { K }.max(K);
    }
    let r = live.reruns();
    eprintln!(
        "held (a) gone {gone:?} from_t {from_t} second {second:?}: floor {floor:?}, T {t:?}, verdicts {roots:?}; \
         {r:?}; faults {faults} -> {}, tail {:?}",
        live.faults(),
        s.tails.last()
    );
    let tail = s.tails.last().copied();
    let outcomes_differ = outcomes_differ.unwrap_or_default();
    let span = (floor, Frame(lacking_at));
    HeldOver { live, faults, verdicts: roots, tail, outcomes_differ, corrected, span }
}

/// [`held_over_run`]'s choices (see there).
#[derive(Clone, Copy, Default)]
struct HeldRun {
    gone: Option<u64>,
    from_t: bool,
    second: Option<u64>,
    old_rebase: bool,
}

/// [`held_over_run`]'s result: the replica, its faults before the lacking cut, each cut after it with its verdict, the
/// last tail the source was told, and the entries in the kept re-base's span (floor to the lacking cut) whose outcome
/// differed from the reference's right after the first cut holding the backlog went final.
struct HeldOver {
    live: ReplicaImpl<PeWorld>,
    faults: u64,
    verdicts: Vec<(u64, Finalized)>,
    tail: Option<Frame>,
    outcomes_differ: Vec<pe_seams::EntryRef>,
    /// The `corrected_from` the advance right after the first cut holding the backlog reported.
    corrected: Option<Frame>,
    /// The kept re-base's span as far as it can reach: the floor before the lacking cut to the lacking cut's frame.
    span: (Frame, Frame),
}

/// [`held_over_run`] with the source capped at 200 after the swap, by the job the held-over rule starts
/// (@fable-reviewer's question 2, fix (B)): its base frame is below the cap, which was knowable before it started. So
/// no job starts to fail; the change takes the no-base path (counted, with its fault), and the cuts answer `Damaged`
/// for rung 2. The cuts holding the backlog start at T, and the lacking cut's re-base rolls the live line back below T
/// (`old_rebase`), where (A) leaves the held-over rule as it was: the live line no longer holds the swap's line.
#[test]
fn a_held_over_job_whose_base_frame_the_source_dropped_is_never_started() {
    let run = HeldRun { gone: Some(200), from_t: true, old_rebase: true, ..HeldRun::default() };
    let HeldOver { live, faults, verdicts, .. } = held_over_run(run);
    let r = live.reruns();
    assert_eq!(
        (r.started, r.failed, r.no_base, r.base_gone),
        (1, 0, 1, 1),
        "no second job, none failed, one no-base for a dropped base frame: {r:?}"
    );
    assert_eq!(live.faults(), faults + 1, "the no-base path's one fault, and nothing else faulted");
    assert!(!verdicts.is_empty(), "the cuts holding the backlog went final");
    assert!(
        verdicts.iter().all(|(_, v)| *v == Finalized::Damaged),
        "none left NotReady; the cuts holding the backlog answer Damaged, for rung 2: {verdicts:?}"
    );
}

/// (A) on the held-over item (pe-replica-a-held-over-entry-already-in-the-swap), below T: the cuts holding the
/// backlog go final below T, and the swap's copy passed each of their frames with exactly their set. The swap's line
/// already holds what they include, so no second job starts; each roots from the copy (C2), and the kept re-base's
/// span gets the swap's records back. With the source capped at 200 too, as nothing needs the dropped frames. The
/// tail rests on the kept cut at 40, above the first state: the horizon (the backlog's newest stamp) keeps it below
/// 1000.
#[test]
fn a_held_over_entry_the_swap_already_stepped_starts_no_second_job() {
    for gone in [None, Some(200)] {
        let HeldOver { live, faults, verdicts, tail, outcomes_differ, corrected, span } =
            held_over_run(HeldRun { gone, ..HeldRun::default() });
        let r = live.reruns();
        assert_eq!(
            (r.started, r.failed, r.no_base, r.feed_gone, r.kept_restores, r.held_in_swap),
            (1, 0, 0, 0, 1, 1),
            "gone {gone:?}: the backlog's job only, none failed, no no-base, the span restored once: {r:?}"
        );
        assert_eq!(live.faults(), faults, "gone {gone:?}: no fault");
        assert!(
            !verdicts.is_empty() && verdicts.iter().all(|(_, v)| *v == Finalized::Agreed),
            "gone {gone:?}: every cut holding the backlog agreed with the reference, up past T: {verdicts:?}"
        );
        assert!(tail.is_some_and(|t| t > Frame(6)), "gone {gone:?}: the tail left the first state: {tail:?}");
        assert!(outcomes_differ.is_empty(), "gone {gone:?}: outcomes in the re-based span: {outcomes_differ:?}");
        let inside = corrected.is_some_and(|c| c > span.0 && c < span.1);
        assert!(inside, "gone {gone:?}: the driver told of the restore from the span's start: {corrected:?} {span:?}");
    }
}

/// (A) at and above T (pe-app's join-wait row in debug, 2026-12-07: the dark member's held-over job started at a cut
/// above T and re-ran ~4,900 frames from frame 6, though T's held state held all 4,096 due entries): the cuts holding
/// the backlog go final from T up, rooted from T's held state (C1), with no second job; uncapped and capped at 200.
#[test]
fn a_held_over_entry_t_s_held_state_holds_starts_no_job_at_or_above_t() {
    for gone in [None, Some(200)] {
        let run = HeldRun { gone, from_t: true, ..HeldRun::default() };
        let HeldOver { live, faults, verdicts, outcomes_differ, corrected, span, .. } = held_over_run(run);
        let r = live.reruns();
        assert_eq!(
            (r.started, r.failed, r.no_base, r.feed_gone, r.kept_restores, r.held_in_swap),
            (1, 0, 0, 0, 1, 1),
            "gone {gone:?}: the backlog's job only, none failed, no no-base, the span restored once: {r:?}"
        );
        assert_eq!(live.faults(), faults, "gone {gone:?}: no fault");
        assert!(
            !verdicts.is_empty() && verdicts.iter().all(|(_, v)| *v == Finalized::Agreed),
            "gone {gone:?}: every cut from T agreed with the reference: {verdicts:?}"
        );
        assert!(outcomes_differ.is_empty(), "gone {gone:?}: outcomes in the re-based span: {outcomes_differ:?}");
        let inside = corrected.is_some_and(|c| c > span.0 && c < span.1);
        assert!(inside, "gone {gone:?}: the driver told of the restore from the span's start: {corrected:?} {span:?}");
    }
}

/// (A) with a second swap between the lacking cut and the cuts holding the first backlog (@fable-reviewer's rows for
/// the kept records' rules): another chain's backlog arrives after the lacking cut, and its job swaps in at a later T.
/// From 600, above the kept re-base's span, the span still gets the first copy's records back (the second swap's
/// replace them only from its own late entry up). From 324, inside the span (about 294 to 352), the span ends there:
/// below it the first copy's records come back, above it the second swap's install re-noted it, and its signature
/// records above 324 are the second's (@neon-reviewer). From 200, below the span, the second swap's install re-noted
/// the span itself, so nothing is restored. Either way no job starts for the first backlog again, and every cut agrees
/// with the reference.
#[test]
fn a_second_swap_between_the_lacking_cut_and_the_cuts_holding_the_backlog_keeps_the_right_records() {
    for (x, restores) in [(600, 1), (324, 1), (200, 0)] {
        let run = HeldRun { second: Some(x), ..HeldRun::default() };
        let HeldOver { live, faults, verdicts, outcomes_differ, corrected, span, .. } = held_over_run(run);
        let r = live.reruns();
        assert_eq!(
            (r.started, r.failed, r.no_base, r.feed_gone, r.swaps, r.kept_restores),
            (2, 0, 0, 0, 2, restores),
            "second from {x}: the two backlogs' jobs only: {r:?}"
        );
        assert_eq!(live.faults(), faults, "second from {x}: no fault");
        assert!(
            !verdicts.is_empty() && verdicts.iter().all(|(_, v)| *v == Finalized::Agreed),
            "second from {x}: every cut agreed with the reference, up past T: {verdicts:?}"
        );
        assert!(outcomes_differ.is_empty(), "second from {x}: outcomes in the re-based span: {outcomes_differ:?}");
        // The driver is told of a restore (from the span's start), and of nothing when the second swap took the span.
        let told = corrected.filter(|c| *c > span.0 && *c < span.1);
        assert_eq!(told.is_some(), restores == 1, "second from {x}: corrected_from {corrected:?}, span {span:?}");
    }
}

/// (B2) on the held-over item (pe-replica-a-held-over-re-run-job-seeded-from-a-b; pe-app's join-wait row in debug,
/// "feed has no set at Frame(246)"): a job starts from a base the source still feeds, and the source's time cap passes
/// the job's feed while it runs, as pe-agree's trim does a few ticks after a dark member's backlog goes final (budgeted
/// per tick, so no check at the start sees it). Here the backlog's job starts from below 54 and the source drops every
/// frame below 200 once it has. The feed meets that frame: the same cause as fix (B)'s dropped base, met later, so the
/// job is dropped as a failed one is and the change counts its fault, but as `feed_gone`, never as a failed job, and
/// the seam's `jobs_no_base` carries it.
#[test]
fn a_job_whose_feed_meets_a_frame_the_source_dropped_after_it_started_counts_feed_gone_not_a_failed_job() {
    let (live, mut s, _) = small_pit(1200, 16, 10_000, Some(30), None);
    let mut live = live.with_reruns().with_swaps(15);
    let dark = s.entries.get(&Frame(54)).and_then(|es| es.first()).expect("a push at 54").entry.chain;
    let mut held: Vec<SignedEntry> = Vec::new();
    for es in s.entries.range_mut(Frame(54)..Frame(1000)).map(|(_, es)| es) {
        held.extend(es.iter().filter(|e| e.entry.chain == dark).cloned());
        es.retain(|e| e.entry.chain != dark);
    }
    drive(&mut live, &mut s, 300, Some(1), None);
    let mut present = 300;
    while present < 1000 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let faults = live.faults();
    let newest = held.iter().map(|e| e.entry.stamp).max().expect("held");
    for e in held {
        s.add(e);
    }
    s.horizon = Some(newest);
    while live.reruns().started == 0 && present < 1100 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert!(live.rerun_status().job.is_some(), "the backlog's job runs: {:?}", live.reruns());
    // Its first advance fed at most RERUN_FEED_FRAMES (120) from its base below 54, so 200 is still ahead of it.
    s.gone = Frame(200);
    while live.rerun_status().job.is_some() && present < 1400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let r = live.reruns();
    assert_eq!(
        (r.started, r.done, r.failed, r.feed_gone, live.rerun_status().jobs_no_base),
        (1, 0, 0, 1, 1),
        "the job ended at the dropped frame, not as a failed job: {r:?}"
    );
    assert_eq!(live.faults(), faults + 1, "one fault for the change, as the no-base path counts");
}

/// (A)'s records gap (@fable-reviewer's reading, the coordinator's ruling of 2026-12-08): a chain's pushes from D
/// arrive on time and the live line steps them; then a cut made without them goes final with no swap standing (an
/// ordinary re-base, which gives [D, the cut) the lacking history's outcomes and holds the pushes over). Another
/// chain's backlog from X, above D, then starts a job whose install notes records from X up only, and the cuts holding
/// both go final after its swap, from T or from the next grid frame. Before (A) the held-over rule re-ran from D and
/// noted [D, X) again; a decline must not leave the lacking history's outcomes there. Returns the replica, the
/// verdicts, and the entries in [D, X) whose outcome differs from the reference's once every cut went final
/// ([`GapRun`]).
fn rebase_then_late_run(x: u64, from_t: bool) -> GapRun {
    let (live, mut s, _) = small_pit(1200, 16, 10_000, Some(30), None);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 300, Some(1), None);
    let floor = live.floor_frame();
    assert!(floor >= Frame(288) && floor < Frame(300), "the cuts final to about 296: {floor:?}");
    let lacking_at = floor.0 + 8 * K;
    // The first push stamped above the floor (and above the newest cut voted, 300): its chain's pushes from there are
    // the ones the lacking cut leaves out.
    let first = s.entries.range(Frame(floor.0 + 8)..).flat_map(|(_, es)| es).next().expect("a push above the floor");
    let (d, dark) = (first.entry.stamp.0, first.entry.chain);
    let later = s.entries.range(Frame(x)..).flat_map(|(_, es)| es).find(|e| e.entry.chain != dark);
    let later = later.expect("another chain's push");
    let (x, b) = (later.entry.stamp.0, later.entry.chain);
    assert!(d < x && x < lacking_at, "D {d} < X {x} < the lacking cut's frame {lacking_at}");
    let mut held: Vec<SignedEntry> = Vec::new();
    for es in s.entries.range_mut(Frame(x)..Frame(1000)).map(|(_, es)| es) {
        held.extend(es.iter().filter(|e| e.entry.chain == b).cloned());
        es.retain(|e| e.entry.chain != b);
    }
    let (mut without, mut ws, _) = small_pit(1200, 16, 10_000, None, None);
    for es in ws.entries.range_mut(Frame(d)..).map(|(_, es)| es) {
        es.retain(|e| e.entry.chain != dark || e.entry.stamp >= Frame(1000));
        es.retain(|e| e.entry.chain != b || e.entry.stamp < Frame(x) || e.entry.stamp >= Frame(1000));
    }
    let (mut oracle, mut all, _) = small_pit(1200, 16, 10_000, None, None);
    // Finality stalls; the present runs on, the live line stepping the dark chain's pushes on time.
    let mut present = 300;
    while present < 1000 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().started, 0, "no job yet: {:?}", live.reruns());
    without.advance(Frame(lacking_at + 2), &mut ws);
    let lacking = cut_at(&ws, 2001, lacking_at);
    let root = without.grid_root(Frame(lacking_at)).expect("the set without the pushes");
    let rebased = live.finalize(&FinalCut { cut: lacking, root, voters: vec![] }, &mut s);
    assert_eq!(rebased, Finalized::Agreed, "the lacking cut re-bases the live line");
    assert!(live.rerun_floor().is_none(), "no swap stands at the ordinary re-base");
    present += 2;
    live.advance(Frame(present), &mut s);
    // The other chain's backlog from X: its job swaps in.
    let newest = held.iter().map(|e| e.entry.stamp).max().expect("held");
    for e in held {
        s.add(e);
    }
    s.horizon = Some(newest);
    while (live.reruns().swaps == 0 || live.rerun_status().job.is_some()) && present < 3000 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("the backlog's job swapped in");
    oracle.advance(Frame(t.0 + 4 * K + 2), &mut all);
    let mut height = 2001;
    let mut g = if from_t { t.0 } else { lacking_at + K };
    let mut verdicts = Vec::new();
    while g <= t.0 + 2 * K {
        height += 1;
        let cut = cut_at(&s, height, g);
        let want = oracle.grid_root(Frame(g)).expect("the oracle's");
        let fc = FinalCut { cut, root: want, voters: vec![] };
        let mut verdict = live.finalize(&fc, &mut s);
        while verdict == Finalized::NotReady && present < 4000 {
            present += 2;
            live.advance(Frame(present), &mut s);
            verdict = live.finalize(&fc, &mut s);
        }
        verdicts.push((g, verdict));
        present += 2;
        live.advance(Frame(present), &mut s);
        g += if g < t.0 { (t.0 - g).min(8 * K) / K * K } else { K }.max(K);
    }
    // Any job the cuts started runs out.
    while live.rerun_status().job.is_some() && present < 5000 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let ids: Vec<_> = s.entries.range(Frame(d)..Frame(x)).flat_map(|(_, es)| es.iter().map(SignedEntry::id)).collect();
    let differ: Vec<_> = ids.into_iter().filter(|e| live.outcome(e) != oracle.outcome(e)).collect();
    eprintln!(
        "rebase then late (X {x}, from_t {from_t}): floor {floor:?}, D {d}, lacking {lacking_at}, T {t:?}; \
         verdicts {verdicts:?}; {:?}; faults {}; {} of [D, X) differ",
        live.reruns(),
        live.faults(),
        differ.len()
    );
    GapRun { live, verdicts, differ, d, x }
}

/// [`rebase_then_late_run`]'s result: the replica, each cut holding the pushes with its verdict, the entries in
/// [D, X) whose outcome differs from the reference's, and D and X.
struct GapRun {
    live: ReplicaImpl<PeWorld>,
    verdicts: Vec<(u64, Finalized)>,
    differ: Vec<pe_seams::EntryRef>,
    d: u64,
    x: u64,
}

/// (A)'s records gap, red first: after an ordinary re-base held a chain's pushes over, and a later job's install
/// noted records from X up only, the cuts holding the pushes go final; the outcomes in [D, X) must be the reference's,
/// whether the cuts go final from T (C1's side) or below it (C2's), and every cut agrees with the reference.
#[test]
fn a_held_over_decline_after_an_ordinary_re_base_leaves_no_lacking_outcomes_below_the_install() {
    for from_t in [true, false] {
        let GapRun { live, verdicts, differ, d, x } = rebase_then_late_run(312, from_t);
        assert!(
            !verdicts.is_empty() && verdicts.iter().all(|(_, v)| *v == Finalized::Agreed),
            "from_t {from_t}: every cut agreed with the reference: {verdicts:?}"
        );
        let r = live.reruns();
        assert_eq!(
            (r.started, r.failed, r.no_base, r.held_in_swap),
            (2, 0, 0, 0),
            "from_t {from_t}: the held-over pushes' job starts, as before (A): {r:?}"
        );
        assert_eq!(live.faults(), 0, "from_t {from_t}: no fault");
        assert!(
            differ.is_empty(),
            "from_t {from_t}: outcomes in [D {d}, X {x}) differ from the reference's: {differ:?}; {:?}",
            live.reruns()
        );
    }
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
    /// `racy`: a threaded job's take race on cue (@neon-reviewer's Low 3 on e3d5f5c16). For the one live tick after
    /// the copy parks its swap, the job's frame reads as its base, as a threaded job's outbox reads when its thread
    /// publishes a swap above the live line between the replica's frame check and its take. 0: not parked yet, 1: that
    /// tick, 2: done.
    race: Option<(Frame, u8)>,
    /// `fails`: every step fails (a copy whose physics refused), so the replica drops the job as failed.
    fail: bool,
}

/// Set once a [`racy`] job's frame has read low for its tick: one flag for the process, so one row may use `racy`.
static RACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn stale_first(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: true, throttle: None, no_swap: false, race: None, fail: false })
}

fn throttled(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: false, throttle: Some(0), no_swap: false, race: None, fail: false })
}

fn fails(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: false, throttle: None, no_swap: false, race: None, fail: true })
}

fn never_swaps(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { job, stale: false, throttle: None, no_swap: true, race: None, fail: false })
}

fn racy(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    let base = job.frame();
    Box::new(StaleFirst { job, stale: false, throttle: None, no_swap: false, race: Some((base, 0)), fail: false })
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
        if self.fail {
            return Err(pe_replica::offloop::OffLoopError::NotStepped(self.job.frame()));
        }
        if std::mem::take(&mut self.stale) {
            return Ok(pe_replica::rerun::Report { frame: self.job.frame(), stepped: 0, parked: true });
        }
        if let Some(n) = self.throttle.as_mut() {
            *n += 1;
            return self.job.step(budget.min(if *n % 8 == 0 { 3 } else { 2 }));
        }
        if let Some((_, state @ 1)) = self.race.as_mut() {
            *state = 2;
        }
        let report = self.job.step(budget);
        if let Some((_, state @ 0)) = self.race.as_mut()
            && self.job.parked_swap().is_some()
        {
            *state = 1;
            RACED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        report
    }
    fn frame(&self) -> Frame {
        match self.race {
            Some((base, 1)) => base,
            _ => self.job.frame(),
        }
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
    fn take_swap_at_or_below(&mut self, max: Frame) -> Option<Box<dyn std::any::Any + Send>> {
        self.job.take_swap_at_or_below(max)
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

/// L4 piece 5's scenes: a zero-gravity pit of 0.1 m balls placed at `balls` (x, z), in id order; on-time pushes
/// (ball, frame, impulse) by member 0; a late push held back (member 1); and optionally an unreached ball deleted at a
/// frame by an Edit entry (member 2, on a chain of its own).
struct Lane {
    balls: Vec<[f64; 2]>,
    pushes: Vec<(usize, u64, [f32; 3])>,
    late: (usize, u64, [f32; 3]),
    delete: Option<(usize, u64)>,
    /// Gravity on, with 0.16 m boxes resting on the floor (they slide, stop and sleep), instead of floating balls.
    boxes: bool,
    /// The present at which the late push arrives (P0 is the ring's newest key below it).
    late_at: u64,
    /// How many cuts finalization trails the present by (the floor).
    lag: usize,
    /// The ring's young spacings, when not Log(4)'s: more keeps every key back that far, as rewind points.
    dense: Option<u64>,
    /// Whether the ring's tail keys the late push drops go to its job ([`ReplicaConfig::masked_tail_keys`]).
    tail_keys: bool,
    /// An on-time edit (by member 2) at a frame that moves one ball 0.05 m along +x, on the precondition that another
    /// ball's appearance row is as the world began: (the guard ball, the frame, the moved ball).
    guarded_move: Option<(usize, u64, usize)>,
    /// The late entry repaints its ball (its appearance row) instead of pushing it.
    late_paint: bool,
    /// The kept cuts' spacing (16: every grid-aligned 16 frames).
    kept_every: u64,
    /// An on-time edit (by member 2) at frame 1 that puts one ball under another, its world pose kept: (child,
    /// parent). Two bodies with no link between them, the child's record a local transform in the parent's frame.
    nest: Option<(usize, usize)>,
    /// The late entry commits a script module instead of pushing (its quorum: two attestations at 104).
    late_commit: bool,
    /// Members whose hands move throughout, on time: each sends a `Hand` input every 4 frames from 4 on, each hand
    /// bobbing 1 cm about where it began.
    hands_moving: Vec<usize>,
}

fn lane_pit(masked: bool, lane: &Lane) -> (ReplicaImpl<PeWorld>, Source, SignedEntry, Vec<ObjectId>) {
    use pe_world::components::{Shape, shape_kind};
    use pe_world::edit::{Actor, Op, Target, Transaction};
    let keys = keys();
    let session = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: lane.balls.len() },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: if lane.boxes { [0.0, -9.81, 0.0] } else { [0.0; 3] },
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
    let mut balls: Vec<ObjectId> =
        world.store().iter::<Body>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    balls.sort();
    assert_eq!(balls.len(), lane.balls.len());
    for (&id, &[x, z]) in balls.iter().zip(&lane.balls) {
        let (y, shape) = if lane.boxes {
            (0.08, Shape { kind: shape_kind::BOX, density: 10.0, size: [0.08; 3], ..Shape::default() })
        } else {
            (0.5, Shape { kind: shape_kind::SPHERE, density: 1.0, size: [0.1, 0.0, 0.0], ..Shape::default() })
        };
        world.insert(id, pe_sim::Transform::local([x, y, z])).expect("a transform");
        world.insert(id, shape).expect("a shape");
    }
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    let mut b0 = EntryBuilder::on_line(&keys, 0, LINE);
    for &(i, f, impulse) in &lane.pushes {
        let push = Input::Push { object: balls[i], impulse, at: None };
        s.add(b0.next(Class::Input, Frame(f), Bytes::from(push.encode())));
    }
    if let Some((i, f)) = lane.delete {
        let ops = vec![Op::Delete { id: Target::Existing(balls[i]) }];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let b = EntryBuilder::on_line(&keys, 2, LINE);
        let mut e = b.clone().next_unsigned(Class::Edit, Frame(f), Bytes::from(tx.encode()));
        let nonce = keys.nonce(2, 1);
        e.chain = pe_seams::ChainId::new(LINE, keys.key(2), nonce);
        e.nonce = Some(nonce);
        s.add(b.sign(e));
    }
    if let Some((guard, f, moved)) = lane.guarded_move {
        use pe_world::components::Appearance;
        use pe_world::edit::{Precondition, Row};
        let read = world.store().get::<Appearance>(balls[guard]).copied();
        let read = read.unwrap_or_else(|| {
            world.insert(balls[guard], Appearance::default()).expect("an appearance");
            Appearance::default()
        });
        let mut to = *world.store().get::<pe_sim::Transform>(balls[moved]).expect("the moved ball's transform");
        to.pos[0] += 0.05;
        let preconditions = vec![Precondition::Content {
            id: balls[guard],
            component: <Appearance as pe_sim::Component>::ID,
            instance: 0,
            hash: pe_world::edit::content_hash(bytemuck::bytes_of(&read)),
        }];
        let row = Row {
            component: <pe_sim::Transform as pe_sim::Component>::ID,
            instance: 0,
            bytes: bytemuck::bytes_of(&to).to_vec(),
        };
        let ops = vec![Op::SetRow { id: Target::Existing(balls[moved]), row }];
        let tx = Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions, ops, blobs: vec![] };
        let b = EntryBuilder::on_line(&keys, 2, LINE);
        let mut e = b.clone().next_unsigned(Class::Edit, Frame(f), Bytes::from(tx.encode()));
        let nonce = keys.nonce(2, 2);
        e.chain = pe_seams::ChainId::new(LINE, keys.key(2), nonce);
        e.nonce = Some(nonce);
        s.add(b.sign(e));
    }
    for &m in &lane.hands_moving {
        let mut b = EntryBuilder::on_line(&keys, m, LINE);
        let mut hands: Vec<(ObjectId, Pos)> = (world.store().iter::<pe_world::components::Hand>())
            .filter(|(_, h)| h.owner == keys.key(m))
            .filter_map(|(id, _)| world.store().world_transform(id).map(|t| (id, t.pos)))
            .collect();
        hands.sort_by_key(|&(id, _)| id);
        let mut inputs = Vec::new();
        for f in (4..600).step_by(4) {
            for &(hand, at) in &hands {
                let poses = (0..4)
                    .map(|k| {
                        let dy = 0.01 * (((f + k) as f64) * 0.2).sin();
                        pe_world::input::HandPose {
                            pos: at.checked_add(pe_seams::Offset([0.0, dy, 0.0])).expect("in range"),
                            rot: [0.0, 0.0, 0.0, 1.0],
                            grip: 0.0,
                            engaged: false,
                            fingers: None,
                        }
                    })
                    .collect();
                inputs.push((f, Input::Hand { hand, poses, hold: 0 }));
            }
        }
        for (f, i) in inputs {
            s.add(b.next(Class::Input, Frame(f), Bytes::from(i.encode())));
        }
    }
    if let Some((child, parent)) = lane.nest {
        let ops = vec![Op::Reparent {
            id: Target::Existing(balls[child]),
            parent: Target::Existing(balls[parent]),
            index: None,
            keep_world: true,
        }];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let b = EntryBuilder::on_line(&keys, 2, LINE);
        let mut e = b.clone().next_unsigned(Class::Edit, Frame(1), Bytes::from(tx.encode()));
        let nonce = keys.nonce(2, 3);
        e.chain = pe_seams::ChainId::new(LINE, keys.key(2), nonce);
        e.nonce = Some(nonce);
        s.add(b.sign(e));
    }
    let (i, f, impulse) = lane.late;
    let late = if lane.late_commit {
        use pe_world::edit::AssetTarget;
        let archive: Bytes = pe_world::script::pack_source(&[(
            "src/lib.rs",
            b"// a module
"
            .as_slice(),
        )])
        .expect("an archive")
        .into();
        let version = Hash(pe_world::BlobRef::of(&archive).hash);
        let ops = vec![
            Op::Register { components: vec![pe_world::script::tag_desc(&version)], modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, archive, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), f),
        ];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let late = EntryBuilder::on_line(&keys, 1, LINE).next(Class::Edit, Frame(f), Bytes::from(tx.encode()));
        // Two more attestations make the quorum of four voters (3, the author's commit among them): members 0 and 3
        // attest at 104, on time, so the module activates at 104's end in the copy alone. In the replaced history
        // they name no asset and are refused.
        let e = &late.entry;
        let script = pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0);
        let attest = vec![Op::AttestBuild { script, version, module: Hash([3; 32]) }];
        let attest = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: attest,
            blobs: vec![],
        };
        s.add(b0.next(Class::Edit, Frame(104), Bytes::from(attest.encode())));
        s.add(EntryBuilder::on_line(&keys, 3, LINE).next(Class::Edit, Frame(104), Bytes::from(attest.encode())));
        late
    } else if lane.late_paint {
        use pe_world::components::Appearance;
        use pe_world::edit::Row;
        let paint = Appearance { base: [1.0, 0.0, 0.0, 1.0], ..Appearance::default() };
        let row = Row {
            component: <Appearance as pe_sim::Component>::ID,
            instance: 0,
            bytes: bytemuck::bytes_of(&paint).to_vec(),
        };
        let ops = vec![Op::SetRow { id: Target::Existing(balls[i]), row }];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        EntryBuilder::on_line(&keys, 1, LINE).next(Class::Edit, Frame(f), Bytes::from(tx.encode()))
    } else {
        let push = Input::Push { object: balls[i], impulse, at: None };
        EntryBuilder::on_line(&keys, 1, LINE).next(Class::Input, Frame(f), Bytes::from(push.encode()))
    };
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every: lane.kept_every, window: 10_000, max_bytes: usize::MAX };
    config.masked_jobs = masked;
    config.masked_check = masked;
    config.keyframe_min_resting = pe_physics::GROUPED_MIN_RESTING;
    if let Some(dense) = lane.dense {
        config.policy.dense = dense;
    }
    config.masked_tail_keys = lane.tail_keys;
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let live = if lane.late_commit { live.with_runner(Box::new(Idle)) } else { live };
    (live, s, late, balls)
}

/// A lane scene with its late push added at `lane.late_at`, run on 260 frames past it: the root at the cut frame below
/// the end's, the masked chases' reports, the faults.
fn run_lane(masked: bool, lane: &Lane) -> (Option<Hash>, Vec<pe_replica::rerun::MaskReport>, u64) {
    let (live, mut s, late, _) = lane_pit(masked, lane);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
    s.add(late);
    let mut present = lane.late_at;
    let end = lane.late_at + 260;
    while live.reruns().swaps == 0 && present < end - 20 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 1, "the late push's job swapped in");
    live.advance(Frame(end), &mut s);
    (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults())
}

/// The lanes: A at (-0.6, -0.6) with B 0.15 m ahead of it along +z; drifters D1, D2 (pushed up out of the pit at 2,
/// awake throughout, when `drift`); resting fillers elsewhere, so the ring's keys stay grouped.
fn lanes(drift: bool) -> Lane {
    let up = [0.0, 0.002, 0.0];
    Lane {
        balls: vec![
            [-0.6, -0.6],
            [-0.6, -0.25],
            [0.6, -0.6],
            [0.6, 0.6],
            [0.0, -0.6],
            [0.0, 0.0],
            [0.0, 0.6],
            [0.6, 0.0],
        ],
        pushes: if drift { vec![(2, 2, up), (3, 2, up)] } else { Vec::new() },
        late: (0, 100, [0.0, 0.0, 0.0]),
        delete: None,
        boxes: false,
        late_at: 160,
        lag: 0,
        dense: None,
        tail_keys: true,
        guarded_move: None,
        late_paint: false,
        kept_every: 16,
        nest: None,
        late_commit: false,
        hands_moving: Vec::new(),
    }
}

/// The sliding lanes, under gravity: box A at (-0.6, -0.7) with B 0.6 m ahead of it along +z, resting fillers, and
/// (when `drift`) D1, D2 shoved to and fro along x every 6 frames, awake throughout. A's on-time shove at 104 (2.5 m/s
/// along +z) slides it into B after 112 (the ring's keys here are 16 frames apart, so a rewind finds one between the
/// late push and the join), and its shove back at 130 (1.5 m/s along -z) parts them, as with no restitution the two
/// would stay touching. The late push at 100 (4 m/s along -x) sends A toward the -x wall first, so its shove at 104
/// slides it past B's side: the replay never meets B. The late push arrives at 160, while the ring's keys near 100
/// are still dense.
fn sliding_lanes(drift: bool) -> Lane {
    // Impulse for a speed change: a 0.16 m box of density 10 weighs 41 g (light, to keep each member's pushes within
    // the push budget, 2 N s a second).
    let shove = |v: [f32; 3]| v.map(|c| c * 0.16f32.powi(3) * 10.0);
    let mut pushes = vec![(0, 104, shove([0.0, 0.0, 2.5])), (0, 122, shove([0.0, 0.0, -1.5]))];
    if drift {
        for (n, f) in (6..500).step_by(6).enumerate() {
            let side = if n % 2 == 0 { 0.5 } else { -0.5 };
            pushes.push((2, f, shove([side, 0.0, 0.0])));
            pushes.push((3, f, shove([-side, 0.0, 0.0])));
        }
    }
    Lane {
        balls: vec![
            [-0.6, -0.7],
            [-0.6, -0.1],
            [0.6, -0.6],
            [0.6, 0.6],
            [0.0, -0.6],
            [0.0, 0.0],
            [0.0, 0.6],
            [0.6, 0.0],
        ],
        pushes,
        late: (0, 100, shove([-4.0, 0.0, 0.0])),
        delete: None,
        boxes: true,
        late_at: 172,
        lag: 0,
        dense: None,
        tail_keys: true,
        guarded_move: None,
        late_paint: false,
        kept_every: 16,
        nest: None,
        late_commit: false,
        hands_moving: Vec::new(),
    }
}

fn masked_equals_whole(lane: &Lane) -> pe_replica::rerun::MaskReport {
    let (whole, _, faults_off) = run_lane(false, lane);
    let (masked, reports, faults_on) = run_lane(true, lane);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    if std::env::var_os("PE_MASK_TRACE").is_some() {
        eprintln!("{r:#?}");
    }
    assert_eq!(r.refused, None, "it chased masked: {r:?}");
    assert_eq!(r.violation, None, "no violation: {r:?}");
    // The chase roots only signature frames (120 here) and the last cut at or below P0 (M2 F6, step 4's fix 1): only a
    // job that goes whole from a g below the first signature frame above its base compares no masked root, and its end
    // is checked below.
    let every = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK)).sig_every;
    let sig = pe_seams::sig_interval(every, K);
    let first_sig = (r.base.0 / sig + 1) * sig;
    assert!(r.compared > 0 || r.whole_from.is_some_and(|g| g.0 < first_sig), "roots compared: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert_eq!(r.first_phys_diff, None, "the copy's physics log is the whole copy's, frame by frame: {r:?}");
    assert_eq!(r.twin_lost, 0, "the check compared through every rewind: {r:?}");
    assert_eq!(r.k_state, (true, Some(true)), "K's whole state kept, the whole copy's there: {r:?}");
    // L4's default-on piece 3, @engine-architect's ruling (i): what `end_frame` wrote with clean inputs to a
    // leaf-sourced record differs from the whole copy's only in the stale-derived parts (`END_FRAME_STALE`, and a hand's
    // local `Transform` with its world pose the whole copy's).
    assert!(r.end_frame_differs.is_empty(), "end_frame's writes differ only where stale: {:#?}", r.end_frame_differs);
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root at 416 as with masked jobs off");
    assert_eq!(faults_on, faults_off);
    r.clone()
}

/// L4 piece 5, growth from the replaced history (d1 section 3), on the sliding lanes: A, shoved into B at 104 on time,
/// coupled with it in the replaced history; the late push at 100 sends A aside first, so the replay never meets B. The
/// two slept apart before P0, so the restore's closure over P0's couplings doesn't hold B. B's state from
/// the coupling on was the old A's doing: the coupling slice joins B at its frame, and the job rewinds to a kept
/// state at or below it and reaches B there (masked, with the drifters keeping the reach's awake share low). Every
/// root is the whole copy's. Reds: the slice ignored (B keeps the old trajectory), and B joined at its P0 state.
#[test]
fn a_coupling_of_the_replaced_history_joins_its_body_and_rewinds() {
    let r = masked_equals_whole(&sliding_lanes(true));
    let [(j, g, n)] = r.joins.as_slice() else { panic!("one join, B's: {r:?}") };
    assert!(*j > Frame(104) && g <= j && *n == 1, "B joins at the coupling's step: {r:?}");
    assert_eq!(r.whole_from, None, "masked on from g: {r:?}");
    assert_eq!(r.p0_equal, Some(true));
}

/// The graze (L4 piece 5): the sliding lanes with B moved 0.2 m aside to (-0.4, 0.1) and A's on-time shove at 104 at
/// 4 m/s, so in the replaced history A grazes past B at about 115 (4 cm apart, inside their fat boxes' margins: a
/// contact that never touches, so no island joins them, and it is gone by P0) on to the far wall. The late push at 100
/// sends A away from B; it arrives at 144, finalization two cuts behind, with a ring that keeps every key (Log(64)).
/// The late push's change drops the ring's tail keys in (100, floor), which go to its job as rewind points.
fn graze(drift: bool, tail_keys: bool) -> Lane {
    let mut lane = sliding_lanes(drift);
    lane.balls[1] = [-0.4, 0.1];
    let speed = lane.late.2[0] / -4.0;
    lane.pushes.retain(|&(i, ..)| i != 0);
    lane.pushes.push((0, 104, [0.0, 0.0, 4.0 * speed]));
    lane.late_at = 144;
    lane.lag = 2;
    lane.dense = Some(64);
    lane.tail_keys = tail_keys;
    lane
}

/// L4 piece 5, rewind points from the dropped tail (@engine-architect): the graze with the drifters awake, so the
/// grown reach stays masked. B joins at the graze and the job rewinds to a tail key the late push's change dropped,
/// past the late push and below the graze, not to K, and re-steps fewer frames than the control; every root is the
/// whole copy's. Control: the hand-off off, the job rewinds to K.
#[test]
fn a_join_rewinds_to_a_dropped_tail_key() {
    let r = masked_equals_whole(&graze(true, true));
    let [(j, g, n)] = r.joins.as_slice() else { panic!("one join, B's: {r:?}") };
    assert!(*n == 1 && *g > Frame(100) && g <= j, "rewound to a tail key past the late push: {r:?}");
    assert!(r.tail_keys.0 > 0 && r.tail_keys.1 > 0, "tail keys handed and counted: {r:?}");
    assert_eq!(r.whole_from, None, "masked on from g: {r:?}");
    let c = masked_equals_whole(&graze(true, false));
    let [(cj, cg, _)] = c.joins.as_slice() else { panic!("one join in the control: {c:?}") };
    assert_eq!((cj, *cg, c.tail_keys), (j, c.base, (0, 0)), "the control rewinds to K: {c:?}");
    assert!(r.restepped < c.restepped, "fewer frames re-stepped than from K: {} vs {}", r.restepped, c.restepped);
}

/// L4 piece 5, whole from g (@engine-architect's F2 (b), (c)): the graze without the drifters. B joins at the graze,
/// and the job rewinds to a dropped tail key past the late push, where the replay's A is the only awake body: the
/// grown reach holds every awake body and the restore won't take it masked, so the job goes whole from g, the reach's
/// state from its own kept state there, every other group from the ring key. Red: the reach taken from the ring key
/// too (the replaced history's A).
#[test]
fn a_join_past_the_share_goes_whole_from_g() {
    let r = masked_equals_whole(&graze(false, true));
    let [(j, g, _)] = r.joins.as_slice() else { panic!("one join: {r:?}") };
    assert_eq!(r.whole_from, Some(*g), "whole from g: {r:?}");
    assert!(*g > Frame(100) && g <= j, "g is past the late push (A's state there is the replay's): {r:?}");
}

/// L4 piece 5, ghosts (ruling A): C sits in A's lane and leaves it at 130 on time (pushed along +x), so at P0 it is
/// elsewhere. The late push sends A into C's place at about 110, where the replaced history still had C: C's ghost
/// there (its box at K, moved on by the replaced history's rows) makes the would-link, and C joins. Red: no ghosts
/// (C's ghost at its P0 place: A passes through where C was).
#[test]
fn a_ghost_follows_the_replaced_history_not_p0() {
    let mut lane = lanes(true);
    lane.pushes.push((1, 130, [0.004, 0.0, 0.0]));
    lane.late = (0, 100, [0.0, 0.0, 0.004]);
    let r = masked_equals_whole(&lane);
    assert!(r.joins.iter().any(|(j, _, n)| *j < Frame(130) && *n >= 1), "C joins by its ghost before it left: {r:?}");
}

/// L4 piece 5, ghost lifetimes (ruling A): C, in A's lane, is deleted at 130 on time, so the copy (built at P0) has no
/// body for it and no ghost; the late push sends A through C's place before then. The job runs whole, counted
/// `ghost_lifetime`, and ends as the whole job. Red: the lifetime check off (A passes where C still was).
#[test]
fn a_body_gone_before_p0_runs_the_job_whole() {
    let mut lane = lanes(true);
    lane.delete = Some((1, 130));
    lane.late = (0, 100, [0.0, 0.0, 0.004]);
    let (whole, _, faults_off) = run_lane(false, &lane);
    let (masked, reports, faults_on) = run_lane(true, &lane);
    let [r] = reports.as_slice() else { panic!("one job: {reports:?}") };
    assert_eq!(r.refused, Some("ghost_lifetime"), "{r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole);
    assert_eq!(faults_on, faults_off);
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

/// L4 piece 5, F2 (a) (@engine-architect): the graze with B at (-0.4, 0.16), so the coupling begins in step 116, a
/// handed key's frame. A ring key at a frame is the state entering its step, so the coupling isn't in it: the job
/// rewinds to 116 itself (g == j), reaches B there, and steps on masked; no violation (no ReachNotClosed), every root
/// the whole copy's.
#[test]
fn a_coupling_beginning_at_a_key_frame_rewinds_to_that_frame() {
    let mut lane = graze(true, true);
    lane.balls[1] = [-0.4, 0.16];
    let r = masked_equals_whole(&lane);
    assert_eq!(r.joins, vec![(Frame(116), Frame(116), 1)], "B joins at 116 and the job rewinds to 116: {r:?}");
    assert_eq!(r.whole_from, None, "masked on: {r:?}");
}

/// L4 piece 5, the tail stash and a swap (@engine-architect's M1): the graze with the drifters, its late push for 98,
/// and before it two late shoves of the drifters at 102 (member 3) whose job runs whole (the reach is every awake
/// body: too large). The late push arrives while that job runs, below its copy's frame, so it waits as the follow-up;
/// its change dropped the ring's tail keys, of the line the first job then replaces. The swap clears them. Today the
/// follow-up can't chase masked across the swap anyway: the swapped-in physics carries another statics generation
/// than K's key (`statics_changed`; with K at or above the first job's base, the swapped-in keys are whole:
/// `no_grouped_key_at_k`), so it runs whole, handed nothing, with the root of the run with masked jobs off.
#[test]
fn a_follow_up_job_across_a_swap_runs_whole() {
    let run = |masked: bool| {
        let mut lane = graze(true, true);
        lane.late.1 = 98;
        let (live, mut s, late, balls) = lane_pit(masked, &lane);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
        let keys = keys();
        let mut b3 = EntryBuilder::on_line(&keys, 3, LINE);
        let shove = 0.16f32.powi(3) * 10.0 * 0.5;
        for i in [2, 3] {
            let push = Input::Push { object: balls[i], impulse: [0.0, 0.0, shove], at: None };
            s.add(b3.next(Class::Input, Frame(102), Bytes::from(push.encode())));
        }
        live.advance(Frame(lane.late_at + 2), &mut s);
        assert_eq!(live.reruns().swaps, 0, "the first job still runs");
        s.add(late);
        let mut present = lane.late_at + 2;
        while live.reruns().swaps < 2 && present < lane.late_at + 200 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 2, "the first job and its follow-up swapped in");
        let end = present + 40;
        live.advance(Frame(end), &mut s);
        (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    if std::env::var_os("PE_MASK_TRACE").is_some() {
        eprintln!("{reports:#?}");
    }
    let [first, r] = reports.as_slice() else { panic!("two jobs: {reports:?}") };
    assert_eq!(first.refused, Some("too_large"), "the first job runs whole: {first:?}");
    assert_eq!((r.base, r.refused), (Frame(96), Some("old_line_keys")), "the follow-up runs whole: {r:?}");
    assert_eq!(r.tail_keys, (0, 0), "no tail key: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4's default-on piece 2's question (@engine-architect): after a swap, is a job based at or above T
/// still refused as `statics_changed` or `no_grouped_key_at_k`? The graze with the drifters: its late push for 98 chases
/// masked and swaps in at T. Then a second late push (member 3 shoving filler 5, at rest alone at the centre), stamped
/// `above` frames past T, arrives once the floor has passed it, so its job is based at or above T. Returns that job's
/// report, with every root compared against masked jobs off.
fn job_after_a_swap(above: u64) -> (pe_replica::rerun::MaskReport, Frame) {
    let run = |masked: bool| {
        // The lane's pushes are one author's chain, in list order; `graze` appends its push at 104 after the drifters'
        // (to 498), so a cut past 104 would name that one as the chain's head, with every drift push below it in seq:
        // a set no frame holds. Sorted by frame, each cut's heads are the entries below it, as finality needs here.
        let mut lane = graze(true, true);
        lane.pushes.sort_by_key(|&(_, f, _)| f);
        let (live, mut s, late, balls) = lane_pit(masked, &lane);
        // The oracle: the same pit with the late push on time, for the roots of the cuts finalized past T (as
        // `rebased_below_t` finalizes after a swap).
        let (mut oracle, mut all, on_time, _) = lane_pit(false, &lane);
        all.add(on_time);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
        s.add(late);
        let mut present = lane.late_at;
        while live.reruns().swaps == 0 && present < lane.late_at + 200 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the first job swapped in");
        let t = live.rerun_floor().expect("T");
        let at = t.0 + above;
        // Finality goes on past T, two cuts behind the present as `drive`'s lag, each cut at the oracle's root (a cut
        // not ready yet is tried again after the next advance), so the second push lands below the floor and starts a
        // job rather than a rollback.
        let (mut height, mut g, mut last) = (1000, live.floor_frame().0 + K, None);
        while present < at + 64 {
            present += 2;
            live.advance(Frame(present), &mut s);
            oracle.advance(Frame(present), &mut all);
            while g + 2 * K <= present {
                height += 1;
                let cut = cut_at(&s, height, g);
                let root = oracle.grid_root(Frame(g)).expect("the oracle's root");
                let verdict = live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s);
                last = Some(verdict);
                if verdict == Finalized::NotReady {
                    break;
                }
                assert_eq!(verdict, Finalized::Agreed, "the cut at {g}");
                g += K;
            }
        }
        assert!(
            live.floor_frame() > Frame(at),
            "the floor passed the second push's frame (next cut {g}; T {t:?}, floor {:?}, present {present}, live {:?},              job {:?}, last verdict {last:?}): {:?}",
            live.floor_frame(),
            live.frame(),
            live.rerun_status(),
            live.reruns()
        );
        let keys = keys();
        let mut b3 = EntryBuilder::on_line(&keys, 3, LINE);
        let shove = 0.16f32.powi(3) * 10.0 * 0.5;
        let push = Input::Push { object: balls[5], impulse: [shove, 0.0, 0.0], at: None };
        s.add(b3.next(Class::Input, Frame(at), Bytes::from(push.encode())));
        let started = live.reruns().started;
        while live.reruns().swaps < 2 && present < at + 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().started, started + 1, "the second push's job: {:?}", live.reruns());
        assert_eq!(live.reruns().swaps, 2, "its job swapped in");
        let end = present + 40;
        live.advance(Frame(end), &mut s);
        (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults(), t)
    };
    let (whole, _, faults_off, _) = run(false);
    let (masked, reports, faults_on, t) = run(true);
    let [first, r] = reports.as_slice() else { panic!("two jobs: {reports:?}") };
    println!(
        "after a swap (above {above}): T {t:?}; first {:?}/{:?} end {:?}; second base {:?} refused {:?} violation {:?}          whole_from {:?} end {:?} joins {:?}",
        first.refused,
        first.violation,
        first.end.map(|e| e.at),
        r.base,
        r.refused,
        r.violation,
        r.whole_from,
        r.end.map(|e| e.at),
        r.joins
    );
    assert_eq!(first.refused, None, "the first job chased masked: {first:?}");
    assert!(r.base >= t, "the second job based at or above T: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
    (r.clone(), t)
}

/// [`job_after_a_swap`], the second push 2 frames past T: its job is based at T, whose key is whole, so it runs whole as
/// `no_grouped_key_at_k` (not `statics_changed`), with the masked-off run's roots. T's key is whole because the install
/// restores the copy's physics, which gives it a fresh statics generation, and the keyframe it then takes at T can't be
/// grouped on the key below (pe-physics' `save_keyframe_gated` drops a base of another generation). Keys above T group
/// on T's as usual. Kept so (@engine-architect, piece 2's ruling (i)): the window is T to the next key, and a
/// content-derived statics generation would close it if piece 4's counts show it matters; this row is then its red.
#[test]
fn a_job_based_at_t_after_a_swap_runs_whole_for_t_s_whole_key() {
    let (r, t) = job_after_a_swap(2);
    assert_eq!((r.base, r.refused), (t, Some("no_grouped_key_at_k")), "{r:?}");
}

/// [`job_after_a_swap`], the second push 40 frames past T: its job is based on a key the live line took after the
/// install, chases masked through P0 with no violation, and every root is the masked-off run's. A swap leaves no
/// statics generation behind for bases above T (piece 2's question: `statics_changed` doesn't fire).
#[test]
fn a_job_based_above_t_after_a_swap_chases_masked() {
    let (r, t) = job_after_a_swap(40);
    assert!(r.base > t, "{r:?}");
    assert_eq!((r.refused, r.violation, r.whole_from), (None, None, None), "{r:?}");
    assert!(r.end.is_some(), "handed over at P0: {r:?}");
}

/// L4 piece 5, a moving ghost (@engine-architect's L7): C leaves A's lane at 106 on time (0.016 N s along +x, about 4
/// m/s), as the late push sends A at its place, so C's ghost is moving while A meets it. The would-link comes at 106,
/// the frame C's push applies (the check's whole copy has that frame open when the masked copy finds the join: the
/// rewind finishes it first), and the job rewinds to K; every root the whole copy's. The ghost rows taken a step early
/// (the next step's) move the join to 107: the exact join pins the frame convention in that direction. A step late
/// changes nothing a row can see here: the rewind to a kept state at or below the join absorbs a frame either way.
#[test]
fn a_moving_ghost_joins_at_the_step_that_meets_it() {
    let mut lane = lanes(true);
    lane.pushes.push((1, 106, [0.016, 0.0, 0.0]));
    lane.late = (0, 100, [0.0, 0.0, 0.004]);
    let r = masked_equals_whole(&lane);
    assert_eq!(r.joins, vec![(Frame(106), Frame(96), 1)], "C joins at 106 and the job rewinds to K: {r:?}");
}

/// @neon-reviewer's High 1 on L4 pieces 2-5: a join on the masked chase's last step (P0 - 1) must rewind before the
/// handover at P0, which would otherwise take the joiner's P0 record (the replaced history's) unseen. The moving-ghost
/// lanes with C pushed at 140 and the late push arriving at 160 (P0 = 160): C's ghost meets A's line at 106, 146 and
/// 159. Every root is the whole copy's. Red: the handover ignores a pending join.
#[test]
fn a_join_on_the_last_masked_step_rewinds_before_the_handover() {
    let mut lane = lanes(true);
    lane.pushes.push((1, 140, [0.016, 0.0, 0.0]));
    lane.late = (0, 100, [0.0, 0.0, 0.004]);
    let r = masked_equals_whole(&lane);
    let p0 = r.end.map(|e| e.at).expect("a clean handover");
    assert_eq!(p0, Frame(160), "P0: {r:?}");
    assert!(r.joins.iter().any(|&(j, _, n)| j == Frame(159) && n == 1), "C joins at P0 - 1: {r:?}");
}

/// @neon-reviewer's High 2 on L4 pieces 2-5: an entry whose record changes in the replay joins what the replaced
/// history's record touched, not only what the copy's touches. Member 2's edit at 104 moves the far ball F (unreached)
/// on the precondition that A's appearance row is as the world began: true in the replaced history, false in the
/// replay (the late entry at 100 repaints A), so the replay refuses it and leaves F alone. F joins at 104, and every
/// root is the whole copy's. Red: only the copy's record's touches join (F stays at the replaced history's place).
#[test]
fn a_changed_entry_joins_what_the_replaced_history_s_record_touched() {
    let mut lane = lanes(true);
    lane.late = (0, 100, [0.0; 3]);
    lane.late_paint = true;
    lane.guarded_move = Some((0, 104, 6));
    let r = masked_equals_whole(&lane);
    assert!(r.joins.iter().any(|&(j, _, _)| j == Frame(104)), "F joins at 104: {r:?}");
}

/// A box the late entry creates, by member 0 on a chain of its own: static or dynamic.
fn made_box(at: u64, kind: u32) -> SignedEntry {
    use pe_world::components::{Shape, shape_kind};
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    fn row<T: pe_sim::Component>(v: T) -> Row {
        Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
    }
    let keys = keys();
    let rows = vec![
        row(pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([5.0, 1.0, 5.0])).expect("in range"))),
        row(Body { kind, friction: 0.6, ..Body::default() }),
        row(Shape { kind: shape_kind::BOX, density: 500.0, size: [0.2, 0.2, 0.2], ..Shape::default() }),
    ];
    let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let b = EntryBuilder::on_line(&keys, 0, LINE);
    let mut e = b.clone().next_unsigned(Class::Edit, Frame(at), Bytes::from(tx.encode()));
    let nonce = keys.nonce(0, 2);
    e.chain = pe_seams::ChainId::new(LINE, keys.key(0), nonce);
    e.nonce = Some(nonce);
    b.sign(e)
}

/// @neon-reviewer's High 3 on L4 pieces 2-5: a body created in a masked step is in no kept masked state and no
/// rewind's physics (a rewind rebuilds it from P0's), and a static one moves the statics generation under the chase.
/// So the job runs whole from K, counted `Created`, and ends as with masked jobs off. The late entry creates the box
/// at 100, static and dynamic. Red: no violation for a created body.
#[test]
fn a_body_created_in_a_masked_chase_runs_the_job_whole() {
    for kind in [body_kind::STATIC, body_kind::DYNAMIC] {
        let run = |masked: bool| {
            let (live, mut s, _) =
                small_pit_masked(400, 16, 10_000, Some(0), None, masked, pe_physics::GROUPED_MIN_RESTING);
            let mut live = live.with_reruns();
            drive(&mut live, &mut s, 160, Some(0), None);
            s.add(made_box(100, kind));
            let mut present = 160;
            while live.last_rerun().is_none() && present < 400 {
                present += 2;
                live.advance(Frame(present), &mut s);
            }
            assert!(live.last_rerun().is_some(), "the job reached the present");
            live.advance(Frame(400), &mut s);
            (live.live_root(Frame(384)), masked_runs(&live), live.faults())
        };
        let (whole, _, faults_off) = run(false);
        let (masked, reports, faults_on) = run(true);
        let [r] = reports.as_slice() else { panic!("one job's report: {reports:?}") };
        assert!(whole.is_some());
        assert_eq!(r.refused, None, "it started masked (kind {kind}): {r:?}");
        assert_eq!(r.violation, Some((pe_replica::l4mask::Violation::Created, Frame(100))), "kind {kind}: {r:?}");
        assert_eq!(masked, whole, "the same root at 384 as with masked jobs off (kind {kind})");
        assert_eq!(faults_on, faults_off);
    }
}

/// A1's scene (the told row's member 1 at 4 ms, 2026-12-03,
/// @ticket:primordial-engine/v0-1-3-a-member-returning-from-40-s-dark-freezes): member 3's backlog from 60 lands with
/// the floor at 240, and a job re-runs it with swaps. Once its copy is within 24 frames of the present, a push of
/// another member stamped below the floor lands too: it rolls the live line back to the floor, and from there the
/// live line steps 2 frames an advance (as the present moves), so it stays below the swap the copy then parks. Returns
/// the replica, its source, the present, and the other members' pushes stamped from 144 to below the floor, held back
/// for the test to land.
fn a_swap_parked_above_the_live_line() -> (ReplicaImpl<PeWorld>, Source, u64, Vec<Vec<SignedEntry>>) {
    a_swap_parked_above_the_live_line_with(None)
}

/// [`a_swap_parked_above_the_live_line`], each job wrapped by `wrap`.
fn a_swap_parked_above_the_live_line_with(
    wrap: Option<pe_replica::replica::WrapJob>,
) -> (ReplicaImpl<PeWorld>, Source, u64, Vec<Vec<SignedEntry>>) {
    let (live, mut s, backlog, _) = backlog_pit(600, 3, 60);
    let m3 = keys().key(3);
    let others = |es: &Vec<SignedEntry>| es.iter().all(|e| e.entry.author != m3);
    let at = (s.entries.range(Frame(96)..Frame(140)).find(|(_, es)| others(es))).map(|(f, _)| *f);
    let late = s.entries.remove(&at.expect("another member's push near 100")).expect("checked");
    let more: Vec<Frame> =
        s.entries.range(Frame(144)..Frame(236)).filter(|(_, es)| others(es)).map(|(f, _)| *f).collect();
    let more: Vec<Vec<SignedEntry>> = more.iter().map(|f| s.entries.remove(f).expect("checked")).collect();
    let live = live.with_reruns().with_swaps(15);
    let mut live = match wrap {
        Some(w) => live.with_job_wrapper(w),
        None => live,
    };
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

/// @neon-reviewer's Low 3 on e3d5f5c16 (@ticket:primordial-engine/pe-replica-threadedjob-a-swap-published-between-r):
/// a threaded job's thread can publish its swap above the live line between the replica's check of the job's frame
/// and its take. Here the race comes on cue (`racy`: the frame reads as the job's base for the tick the copy parks) in
/// A1's scene. The swap stays parked until the live line reaches it, then goes in: one job, one swap, nothing stale.
/// Red before the take checked the swap's frame (`Job::take_swap_at_or_below`): taken above the live line, `Stale`,
/// and a second job.
#[test]
fn a_swap_published_after_the_frame_check_is_not_taken_above_the_live_line() {
    let (mut live, mut s, mut present, more) = a_swap_parked_above_the_live_line_with(Some(racy));
    for e in more.into_iter().flatten() {
        s.add(e);
    }
    for _ in 0..10 {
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
    }
    assert!(RACED.load(std::sync::atomic::Ordering::Relaxed), "the copy parked, and its frame read low for a tick");
    live.set_budget(Duration::from_millis(133));
    while live.reruns().swaps == 0 && present < 800 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.started), (1, 0, 1), "{counts:?}");
}

/// A scripted job for [`ThreadedJob`]'s face: it parks a swap (the number 7) at 120 on its first step, from base 100.
struct ParksAt120 {
    frame: Frame,
    swap: Option<u32>,
}

impl pe_replica::rerun::Job for ParksAt120 {
    fn feed(
        &mut self,
        _: Frame,
        _: Vec<SignedEntry>,
        _: Frame,
    ) -> Result<pe_replica::rerun::Fed, pe_replica::offloop::OffLoopError> {
        Ok(pe_replica::rerun::Fed::Queued)
    }
    fn set_present(&mut self, _: Frame) {}
    fn set_hold(&mut self, _: Option<Frame>) {}
    fn want(&mut self, _: pe_seams::CutRef, _: Vector) {}
    fn take_roots(&mut self) -> Vec<(pe_seams::CutRef, pe_seams::Hash)> {
        vec![]
    }
    fn step(&mut self, _: u64) -> Result<pe_replica::rerun::Report, pe_replica::offloop::OffLoopError> {
        let first = self.frame == Frame(100);
        if first {
            self.frame = Frame(120);
            self.swap = Some(7);
        }
        Ok(pe_replica::rerun::Report { frame: self.frame, stepped: u64::from(first) * 20, parked: true })
    }
    fn frame(&self) -> Frame {
        self.frame
    }
    fn vector(&self) -> Vector {
        Vector::default()
    }
    fn root(&self) -> Option<(Frame, pe_seams::Hash)> {
        None
    }
    fn counts(&self) -> (u64, u64, u64) {
        (0, 0, 0)
    }
    fn set_swap_within(&mut self, _: Option<u64>) {}
    fn set_swap_floor(&mut self, _: Frame) {}
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.swap.take().map(|n| Box::new(n) as Box<dyn std::any::Any + Send>)
    }
}

/// [`ThreadedJob`]'s face (@neon-reviewer's Low 3 on e3d5f5c16): a swap its thread published at 120 is not taken for a
/// live frame below 120 and stays parked; at 120 it is taken. The check and the take share the outbox lock, but this
/// row calls from one thread and doesn't test that: the trait's default (check, then take) would pass it too. The lock
/// rests on reading `ThreadedJob::take_swap_at_or_below` (@fable-reviewer).
///
/// [`ThreadedJob`]: pe_replica::rerun::ThreadedJob
#[test]
fn a_threaded_job_takes_its_swap_only_at_or_below_the_live_frame() {
    use pe_replica::rerun::Job as _;
    let seed: pe_replica::rerun::Seed =
        Box::new(|_| Some(Box::new(ParksAt120 { frame: Frame(100), swap: None }) as Box<dyn pe_replica::rerun::Job>));
    let mut job = pe_replica::rerun::ThreadedJob::spawn(seed, Frame(100), None, None).expect("spawned");
    let t0 = Instant::now();
    while job.parked_swap().is_none() {
        assert!(t0.elapsed() < Duration::from_secs(30), "the thread parks its swap");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(job.parked_swap(), Some(Frame(120)));
    assert!(job.take_swap_at_or_below(Frame(119)).is_none(), "not taken below its frame");
    assert_eq!(job.parked_swap(), Some(Frame(120)), "still parked");
    let swap = job.take_swap_at_or_below(Frame(120)).expect("taken at its frame");
    assert_eq!(swap.downcast_ref::<u32>(), Some(&7));
    assert_eq!(job.parked_swap(), None);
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

/// The freeze fix's B1 under L4 (@engine-architect's merge review): a follow-up queued while a masked chase runs, with
/// swaps on. The lanes' late push at 100 starts a masked job from K; while its copy is past 104 and still below P0,
/// member 3's push at 104 on a resting ball lands below the copy and waits as the follow-up. A masked copy is parked
/// from its start (restored at K with its reach) and a parked world can't be saved, so it saves no whole state below
/// P0 (@neon-reviewer). L4 piece 7: the job keeps the base's whole state at K, equal to the whole copy's there, and
/// the swap hands it over, so B1's pin holds (no `followup_unpinned`) and the follow-up starts at or above K. The root
/// after both swaps is the one with masked jobs off. Red: the state at K not kept (the pin misses, as before piece 7).
#[test]
fn a_follow_up_queued_during_a_masked_chase_keeps_b1_s_pin_on_k() {
    let lane = lanes(true);
    let second_at = 104;
    let run = |masked: bool| {
        let (live, mut s, late, balls) = lane_pit(masked, &lane);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
        s.add(late);
        let push = Input::Push { object: balls[6], impulse: [0.0, 0.0, 0.004], at: None };
        let second =
            EntryBuilder::on_line(&keys(), 3, LINE).next(Class::Input, Frame(second_at), Bytes::from(push.encode()));
        let mut present = lane.late_at;
        while !live.rerun_frame().is_some_and(|f| f > Frame(second_at + 4)) {
            present += 2;
            assert!(present < lane.late_at + 40, "the job's copy passes {second_at}");
            live.advance(Frame(present), &mut s);
        }
        let copy_at = live.rerun_frame().expect("the job runs");
        assert_eq!(live.reruns().swaps, 0, "the first job still runs");
        s.add(second);
        present += 2;
        live.advance(Frame(present), &mut s);
        let followup = live.rerun_reads().and_then(|(_, f)| f);
        assert_eq!(followup, Some(Frame(second_at)), "the push below the copy waits as the follow-up");
        let end = lane.late_at + 400;
        let mut handed = None;
        while live.reruns().swaps < 2 && present < end - 20 {
            present += 2;
            live.advance(Frame(present), &mut s);
            if live.reruns().swaps == 1 && handed.is_none() {
                handed = Some(live.handed_states());
            }
        }
        let k = live.l4_masked_runs().first().map(|r| r.base);
        let handed = handed.expect("the first swap");
        assert!(k.is_none_or(|k| handed.contains(&k)), "the first swap handed K's state over: K {k:?}, {handed:?}");
        let counts = live.reruns();
        assert_eq!((counts.swaps, counts.followups), (2, 1), "the job and its follow-up swapped in: {counts:?}");
        assert_eq!(
            counts.followup_unpinned, 0,
            "the swap handed a state at or below the follow-up's change: {counts:?}"
        );
        let base = live.last_rerun().expect("the follow-up ran").base;
        live.advance(Frame(end), &mut s);
        let root = live.live_root(Frame(end / K * K - K));
        (root, masked_runs(&live), live.faults(), copy_at, base)
    };
    let (whole, _, faults_off, ..) = run(false);
    let (masked, reports, faults_on, copy_at, base) = run(true);
    let r = reports.first().expect("the first job chased masked");
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    let p0 = r.end.as_ref().expect("handed over at P0").at;
    assert!(
        r.base < Frame(second_at) && copy_at < p0,
        "the follow-up landed mid-chase: K {:?}, copy {copy_at:?}, P0 {p0:?}",
        r.base
    );
    assert_eq!(r.k_state, (true, Some(true)), "the job kept K's whole state, the whole copy's there: {r:?}");
    assert!(r.base <= base && base <= Frame(second_at), "the follow-up's base {base:?} is in [K, {second_at}]");
    println!("K {:?} copy {copy_at:?} P0 {p0:?} follow-up base {base:?}, {} masked chases", r.base, reports.len());
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 piece 7 end to end (@engine-architect's condition): a follow-up based on the state at K that a masked job kept
/// and its swap handed over. With no kept cuts past the start, the lanes' late push at 100 starts a masked job from a
/// ring key K; while its copy is past K and below P0, member 3's push at K itself lands below the copy and waits as the
/// follow-up. Its base search finds K, where the handed state outranks the ring key: the follow-up's copy is built from
/// the adopted image, with the world, vector and registry the swap handed, and steps to the root the whole jobs give
/// with masked jobs off. Red: the image not retagged to the copy's registry (the follow-up's build is refused).
#[test]
fn a_follow_up_at_k_starts_from_the_masked_job_s_handed_state_there() {
    let mut lane = lanes(true);
    lane.kept_every = 100_000;
    let run = |masked: bool| {
        let (live, mut s, late, balls) = lane_pit(masked, &lane);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
        s.add(late);
        let mut present = lane.late_at;
        let k = loop {
            present += 2;
            assert!(present < lane.late_at + 40, "the job starts and its copy passes K");
            live.advance(Frame(present), &mut s);
            if let (Some(k), Some(f)) = (live.rerun_base(), live.rerun_frame())
                && f > k
            {
                break k;
            }
        };
        let copy_at = live.rerun_frame().expect("the job runs");
        let push = Input::Push { object: balls[6], impulse: [0.0, 0.0, 0.004], at: None };
        s.add(EntryBuilder::on_line(&keys(), 3, LINE).next(Class::Input, k, Bytes::from(push.encode())));
        present += 2;
        live.advance(Frame(present), &mut s);
        assert_eq!(live.rerun_reads().and_then(|(_, f)| f), Some(k), "the push at K waits as the follow-up");
        let end = lane.late_at + 400;
        while live.reruns().swaps < 2 && present < end - 20 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let counts = live.reruns();
        assert_eq!((counts.swaps, counts.followups, counts.failed), (2, 1, 0), "both swapped in: {counts:?}");
        assert_eq!(counts.base_swapped, 1, "the follow-up's base is a handed state: {counts:?}");
        assert_eq!(live.last_rerun().expect("the follow-up ran").base, k, "at K");
        live.advance(Frame(end), &mut s);
        (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults(), k, copy_at)
    };
    let (whole, _, faults_off, k_off, _) = run(false);
    let (masked, reports, faults_on, k, copy_at) = run(true);
    let r = reports.first().expect("the first job chased masked");
    assert_eq!((r.refused, r.violation, r.base), (None, None, k), "{r:?}");
    assert_eq!(r.k_state, (true, Some(true)), "K's whole state kept, the whole copy's there: {r:?}");
    let p0 = r.end.as_ref().expect("handed over at P0").at;
    assert!(copy_at < p0, "the follow-up landed mid-chase: K {k:?}, copy {copy_at:?}, P0 {p0:?}");
    println!("K {k:?} (masked off: {k_off:?}) copy {copy_at:?} P0 {p0:?}, {} masked chases", reports.len());
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), the reach closed under body nesting upward (@fable-reviewer's red 4): ball A, nested at 1 under drifter D1
/// (two bodies with no link, A's record a local transform in D1's frame), is reached by the late push; D1, awake and
/// rising, is leaf-sourced. A's write-back converts its pose against its frame's: D1's K-era pose in the copy, unless
/// D1 is reached: the seeds are closed under nesting at K, so it is from the start. Every root is the whole copy's, and the end is the masked-off run's. Red: no nesting join.
#[test]
fn a_reached_ball_nested_under_a_moving_parked_ball_joins_it() {
    let mut lane = lanes(true);
    lane.late = (0, 100, [0.0, 0.0, 0.004]);
    lane.nest = Some((0, 2));
    let r = masked_equals_whole(&lane);
    assert!(r.joins.iter().all(|&(j, _, _)| j > r.base), "D1 reached from K (closed there), no opening join: {r:?}");
}

/// L4 (b), the closure downward (@fable-reviewer's red 4): drifter D1 nested at 1 under ball A, which the late push
/// reaches. D1 stays where its own motion takes it, but its record is its pose in A's frame, and A moves otherwise
/// in the new history: the replaced history's leaf for D1 is wrong though nothing reads it. D1 joins; every root is
/// the whole copy's. Red: no nesting join.
#[test]
fn a_parked_ball_nested_under_a_reached_ball_joins_it() {
    let mut lane = lanes(true);
    lane.late = (0, 100, [0.0, 0.0, 0.004]);
    lane.nest = Some((2, 0));
    let r = masked_equals_whole(&lane);
    assert!(r.joins.iter().all(|&(j, _, _)| j > r.base), "D1 reached from K (closed there), no opening join: {r:?}");
}

/// L4 (b), a module only the copy has (@fable-reviewer's red 6): the late entry commits a script module at 100, and two
/// on-time attestations at 104 make its quorum in the copy (in the replaced history they name no asset). The live world
/// has no module, so the job starts masked; the copy's module activates at 104's end, and from then a logic stage may
/// read any object's pose, parked ones' at K included. The job goes whole there, counted `Scripted`, and ends as with
/// masked jobs off. Red: no check on the copy.
#[test]
fn a_late_module_commit_sends_its_masked_job_whole() {
    let mut lane = lanes(true);
    lane.late_commit = true;
    let (whole, _, faults_off) = run_lane(false, &lane);
    let (masked, reports, faults_on) = run_lane(true, &lane);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    assert_eq!(r.refused, None, "it started masked: {r:?}");
    let at = r.violation.and_then(|(v, f)| (v == pe_replica::l4mask::Violation::Scripted).then_some(f));
    assert!(at.is_some_and(|f| f > Frame(104) && f < Frame(160)), "whole from the activation on: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// A script runner that holds the lanes' late module and runs nothing (L4 (b)'s scripted row): the world may step
/// once the module activates, and a job's copy gets one of its own.
struct Idle;

impl pe_replica::ScriptRunner for Idle {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the idle runner")
    }

    fn holds(&self, module: &Hash) -> bool {
        *module == Hash([3; 32])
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

thread_local! {
    /// Member 3's first hand in the last [`plane_pit`] built on this thread (a row's late edit names it).
    static PLANE_HAND: std::cell::Cell<Option<ObjectId>> = const { std::cell::Cell::new(None) };
    /// `ReplicaConfig::sig_every` for the next [`plane_pit`] built on this thread (`None`: the default).
    static PLANE_SIG_EVERY: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// A plane with four members' player bodies (each with two hand bodies under it), 40 resting boxes on a grid (so the
/// ring's keys stay grouped), member 1's push of box 0 at `late_at` (late, at 100); `moving` members bob their hands
/// with on-time `BodyHand` inputs every 4 frames. With `aim` a member, that member's hands are engaged (each has a
/// body) and box 0 floats, gravity off, 1 m along +x from its first hand, so the push (3 m/s along -x) sends it
/// into the hand. With `on_box` a member, its player body stands on a heavy dynamic platform from the start (its
/// ground row renewed every frame by the physics' `player_ground`). `walking` members walk slowly along -z throughout
/// (a `Move` every 4 frames, a third of the stick). With `grab` a member, box 1 floats, gravity off, 0.15 m along +x
/// from that member's first hand (in its reach). L4 (b)'s player scene.
fn plane_pit(
    masked: bool,
    moving: &[usize],
    aim: Option<usize>,
    on_box: Option<usize>,
    walking: &[usize],
    grab: Option<usize>,
) -> (ReplicaImpl<PeWorld>, Source, SignedEntry, Vec<ObjectId>) {
    let keys = keys();
    let session = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the plane");
    // The player bodies apart (4 m along x): the genesis row stands them side by side, and a reached player's body
    // would otherwise touch its neighbours'.
    for m in 0..4 {
        let body = world.body_of(keys.key(m)).expect("the plane gives each member a body");
        let mut t = *world.store().get::<pe_sim::Transform>(body).expect("the body's transform");
        t.pos[0] += 4.0 * m as f64 - 6.0;
        world.insert(body, t).expect("the body moved");
    }
    let hand_of = |w: &pe_world::World, m: usize| {
        let mut hands: Vec<ObjectId> = (w.store().iter::<pe_world::components::Hand>())
            .filter(|(_, h)| h.owner == keys.key(m))
            .map(|(id, _)| id)
            .collect();
        hands.sort();
        let at = w.store().world_transform(hands[0]).expect("a placed hand").pos;
        (at - Pos::ORIGIN).0
    };
    let aimed = aim.map(|m| hand_of(&world, m));
    let grabbed = grab.map(|m| hand_of(&world, m));
    if let Some(m) = on_box {
        let body = world.body_of(keys.key(m)).expect("the plane gives each member a body");
        let mut t = *world.store().get::<pe_sim::Transform>(body).expect("the body's transform");
        let feet = t.pos;
        t.pos[1] += 0.25;
        world.insert(body, t).expect("the body raised");
        let id = ObjectId::from_u128(0x6000);
        world.create(id, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).expect("a platform");
        let at = [feet[0], feet[1] + 0.1, feet[2]];
        world.insert(id, pe_sim::Transform::local(at)).expect("its place");
        let body =
            Body { kind: body_kind::DYNAMIC, friction: 0.8, gravity_scale: 1.0, may_sleep: 1, ..Body::default() };
        world.insert(id, body).expect("its body");
        let shape = pe_world::components::Shape {
            kind: pe_world::components::shape_kind::BOX,
            // Heavy enough to stand on (pe-physics' `heavy_mass`, 40 kg): 144 kg.
            density: 500.0,
            size: [0.6, 0.1, 0.6],
            ..pe_world::components::Shape::default()
        };
        world.insert(id, shape).expect("its shape");
    }
    let mut boxes = Vec::new();
    for n in 0..40u128 {
        let id = ObjectId::from_u128(0x5000 + n);
        let at = [-6.0 + 1.5 * (n % 8) as f64, 0.2, 4.0 + 1.5 * (n / 8) as f64];
        let (at, gravity_scale) =
            match aimed.filter(|_| n == 0).or(grabbed.filter(|_| n == 1).map(|h| [h[0] - 0.85, h[1], h[2]])) {
                Some(h) => ([h[0] + 1.0, h[1], h[2]], 0.0),
                // With `on_box` or `aim`, boxes 30 to 39 float and drift up from 2 (awake throughout), so the reach stays a small
                // share of what steps.
                None if (on_box.is_some() || aim.is_some() || grab.is_some() || !walking.is_empty()) && n >= 30 => {
                    ([at[0], 1.0, at[2]], 0.0)
                }
                None => (at, 1.0),
            };
        world.create(id, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).expect("a box");
        world
            .insert(id, pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset(at)).unwrap()))
            .expect("a place");
        let body = Body {
            kind: body_kind::DYNAMIC,
            friction: 0.6,
            gravity_scale,
            may_sleep: 1,
            grabbable: 1,
            ..Body::default()
        };
        world.insert(id, body).expect("a body");
        let shape = pe_world::components::Shape {
            kind: pe_world::components::shape_kind::BOX,
            density: 10.0,
            size: [0.2; 3],
            ..pe_world::components::Shape::default()
        };
        world.insert(id, shape).expect("a shape");
        boxes.push(id);
    }
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    for (m, stick) in on_box.map(|m| (m, 0i8)).into_iter().chain(walking.iter().map(|&m| (m, 42i8))) {
        // It stands (its stick centred, so the step moves it each frame and renews its ground row), or walks.
        let body = world.body_of(keys.key(m)).expect("its body");
        let mut b = EntryBuilder::on_line(&keys, m, LINE);
        for f in (4..600).step_by(4) {
            let sample = pe_world::MoveSample {
                stick: [0, stick],
                stick_yaw: 0,
                heading: 0,
                jumps: 0,
                head_pos: [0.0, 1.6, 0.0],
                head_rot: [0.0, 0.0, 0.0, 1.0],
                tracked: true,
            };
            let i = Input::Move { body, samples: vec![sample], hold: 3 };
            s.add(b.next(Class::Input, Frame(f), Bytes::from(i.encode())));
        }
    }
    for &m in moving {
        let mut b = EntryBuilder::on_line(&keys, m, LINE);
        let mut hands: Vec<(ObjectId, [f64; 3], Pos)> = (world.store().iter::<pe_world::components::Hand>())
            .filter(|(_, h)| h.owner == keys.key(m))
            .filter_map(|(id, _)| {
                let local = world.store().get::<pe_sim::Transform>(id)?.pos;
                Some((id, local, world.store().world_transform(id)?.pos))
            })
            .collect();
        hands.sort_by_key(|&(id, ..)| id);
        assert_eq!(hands.len(), 2, "member {m}'s hands");
        for f in (4..600).step_by(4) {
            for &(hand, at, wat) in &hands {
                // A walking member's hands take world-frame `Hand` inputs: each pose is placed against its walking
                // body at every frame's end (a parked body's K-era pose in a masked copy).
                if walking.contains(&m) {
                    let poses = (0..4)
                        .map(|k| {
                            let dy = 0.01 * (((f + k) as f64) * 0.2).sin();
                            pe_world::HandPose {
                                pos: wat.checked_add(pe_seams::Offset([0.0, dy, 0.0])).expect("in range"),
                                rot: [0.0, 0.0, 0.0, 1.0],
                                grip: 0.0,
                                engaged: false,
                                fingers: None,
                            }
                        })
                        .collect();
                    let i = Input::Hand { hand, poses, hold: 0 };
                    s.add(b.next(Class::Input, Frame(f), Bytes::from(i.encode())));
                    continue;
                }
                let poses = (0..4)
                    .map(|k| {
                        let dy = 0.01 * (((f + k) as f64) * 0.2).sin();
                        pe_world::BodyHandPose {
                            offset: pe_seams::Offset([at[0], at[1] + dy, at[2]]),
                            rot: [0.0, 0.0, 0.0, 1.0],
                            grip: 0.0,
                            engaged: aim == Some(m),
                            fingers: None,
                        }
                    })
                    .collect();
                let i = Input::BodyHand { hand, poses, hold: 0 };
                s.add(b.next(Class::Input, Frame(f), Bytes::from(i.encode())));
            }
        }
    }
    if on_box.is_some() || aim.is_some() || grab.is_some() || !walking.is_empty() {
        let mut b = EntryBuilder::on_line(&keys, 2, LINE);
        for &id in &boxes[30..40] {
            let up = Input::Push { object: id, impulse: [0.0, 0.05, 0.0], at: None };
            s.add(b.next(Class::Input, Frame(2), Bytes::from(up.encode())));
        }
    }
    let impulse = if aim.is_some() { [-2.0, 0.0, 0.0] } else { [0.0, 0.0, 0.3] };
    let push = Input::Push { object: boxes[0], impulse, at: None };
    let late = EntryBuilder::on_line(&keys, 1, LINE).next(Class::Input, Frame(100), Bytes::from(push.encode()));
    PLANE_HAND.with(|h| {
        let mut hands: Vec<ObjectId> = (world.store().iter::<pe_world::components::Hand>())
            .filter(|(_, x)| x.owner == keys.key(3))
            .map(|(id, _)| id)
            .collect();
        hands.sort();
        h.set(hands.first().copied());
    });
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config.kept = KeptPolicy { every: 16, window: 10_000, max_bytes: usize::MAX };
    config.masked_jobs = masked;
    config.masked_check = masked;
    config.keyframe_min_resting = pe_physics::GROUPED_MIN_RESTING;
    if let Some(every) = PLANE_SIG_EVERY.with(std::cell::Cell::get) {
        config.sig_every = every;
    }
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    (live, s, late, boxes)
}

/// L4 (b)'s cost row (@fable-reviewer): the plane with four players, three of them unaffected and bobbing their hands
/// throughout (hand bodies under player bodies, all parked), and member 1's late push of a box. Each unaffected hand
/// input reads its player body's pose, a parked body's record at K in the copy (B6: the naive rule would have joined
/// all three players). Under the exemption test (an unchanged entry that wrote only parked records and read nothing
/// the job changed), none of those reads joins, and the masked root is the masked-off one. Red: no exemption test.
#[test]
fn three_unaffected_players_moving_their_hands_join_nothing_by_their_reads() {
    let run = |masked: bool| {
        let (live, mut s, late, _) = plane_pit(masked, &[0, 2, 3], None, None, &[], None);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    let end = r.end.as_ref().expect("handed over at P0");
    println!(
        "cost row: stale reads {:?}, exempt {}, joined {}, joins {:?}",
        end.stale_reads, end.read_exempt, end.read_joined, r.joins
    );
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(end.stale_reads.0 > 0, "the unaffected hands read their parked bodies: {r:?}");
    assert_eq!((end.read_exempt, end.read_joined), (end.stale_reads.0, 0), "every such read let stand: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), a hand reached through physics whose player body is parked (@fable-reviewer's red 5): member 2's hands are
/// engaged (bodies) and bob throughout; the late push sends box 0 into its first hand. The hand joins by the would-link
/// and its player body by the nesting closure: a hand's pose is placed in its body's frame, the body's K-era pose in the
/// copy if parked. Every root is the whole copy's, and the end is the masked-off run's. Red: no nesting closure.
#[test]
fn a_hand_reached_through_physics_brings_its_player_body() {
    let run = |masked: bool| {
        let (live, mut s, late, _) = plane_pit(masked, &[0, 2, 3], Some(2), None, &[], None);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    println!("R5: joins {:?} end {:?} whole_from {:?}", r.joins, r.end, r.whole_from);
    assert!(r.end.is_some() && r.whole_from.is_none(), "masked through P0: {r:?}");
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(!r.joins.is_empty(), "the hand joined: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), ruling E: red C's scene (@world-model's grounds; member 3 stands on a 144 kg platform throughout, member 1's
/// late push hits a box away from it), so the standing player stays parked. Its ground row (`write_grounds`, from the
/// physics), renewed every frame in the replaced history, lapses in the copy, whose physics never moves it; every cut
/// root takes the row from the root log instead, so each equals the whole copy's, and the handover takes it at P0. Red:
/// no table rows in the masked root (8/8 cut roots mismatch from the first cut the row lapses at, as red C's did).
#[test]
fn a_parked_player_s_ground_row_comes_from_the_root_log_at_every_cut() {
    let run = |masked: bool| {
        // A signature frame at every cut, so the chase roots each (M2 F6, step 4's fix 1).
        PLANE_SIG_EVERY.with(|e| e.set(Some(K)));
        let (live, mut s, late, _) = plane_pit(masked, &[], None, Some(3), &[], None);
        PLANE_SIG_EVERY.with(|e| e.set(None));
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        live.advance(Frame(420), &mut s);
        let checked = if masked { rows_chain_checked(&live, false) } else { 0 };
        (live.live_root(Frame(416)), masked_runs(&live), live.faults(), checked)
    };
    let (whole, _, faults_off, _) = run(false);
    let (masked, reports, faults_on, checked) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    println!(
        "ruling E ground: joins {:?} end {:?} whole_from {:?} refused {:?} compared {} row seeds {}",
        r.joins, r.end, r.whole_from, r.refused, r.compared, r.row_seeds
    );
    assert_eq!(r.row_seeds, 0, "the base is the live history's: {r:?}");
    assert!(r.end.is_some() && r.whole_from.is_none() && r.joins.is_empty(), "masked through P0: {r:?}");
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(r.compared >= 4, "cut roots compared: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
    assert!(checked >= 4, "records after the swap checked against their named bases: {checked}");
}

/// L4 (b), ruling E: object-keyed table rows, `(table, key)` to value.
type ObjRows = BTreeMap<(u8, Vec<u8>), Vec<u8>>;

/// L4 (b), ruling E: the object-keyed rows at take `take` of cut `frame`: its ring keyframe's base when that is the
/// take, else the root log's record there with that take laid over the base it names, resolved the same way.
fn rows_at_take(
    live: &ReplicaImpl<PeWorld>,
    log: &BTreeMap<Frame, (Option<u64>, pe_replica::world::RowsBaseRec, Vec<pe_replica::world::TableRowRec>)>,
    frame: Frame,
    take: u64,
) -> Option<ObjRows> {
    use pe_replica::world::RowsBaseRec;
    let key = live.ring_world(frame).and_then(|w| w.cut_base_rows()).filter(|b| (b.frame, b.take) == (frame, take));
    if let Some(b) = key {
        return Some(b.rows.into_iter().filter_map(|r| Some(((r.table, r.key), r.value?))).collect());
    }
    let (t, base, rows) = log.get(&frame)?;
    if *t != Some(take) {
        return None;
    }
    let mut m = match *base {
        RowsBaseRec::Full => BTreeMap::new(),
        RowsBaseRec::Since { frame: f, take: b } if f < frame => rows_at_take(live, log, f, b)?,
        _ => return None,
    };
    for r in rows {
        match &r.value {
            Some(v) => m.insert((r.table, r.key.clone()), v.clone()),
            None => m.remove(&(r.table, r.key.clone())),
        };
    }
    Some(m)
}

/// L4 (b), ruling E: each root-log record with a ring keyframe of its history at its cut, laid over the base it names
/// (that take's rows, resolved through the log's records by the bases they name, [`rows_at_take`]), gives the
/// keyframe's own listing. With `one_line` (no swap: the ring and the log are one history), a take made at a cut is
/// the base its keyframe there carries. After a swap at T the ring keeps the replaced history's keyframes in (K, T),
/// whose own takes differ from the copy's records there, so they're skipped. Returns how many records it checked.
fn rows_chain_checked(live: &ReplicaImpl<PeWorld>, one_line: bool) -> usize {
    use pe_replica::world::RowsBaseRec;
    type Rows = ObjRows;
    let listing = |rows: Vec<pe_world::tree::TableRow>| -> Rows {
        rows.into_iter().filter_map(|r| Some(((r.table, r.key), r.value?))).collect()
    };
    let log: BTreeMap<_, _> = live.root_log_rows().into_iter().map(|(c, t, b, r)| (c, (t, b, r))).collect();
    let mut n = 0;
    for (&c, (take, base, rows)) in &log {
        let Some(at) = live.ring_world(c) else { continue };
        if let Some(b) = at.cut_base_rows().filter(|b| b.frame == c)
            && Some(b.take) != *take
        {
            assert!(!one_line, "the keyframe at {c:?} carries the take recorded there: {} against {take:?}", b.take);
            continue;
        }
        let mut m = match *base {
            RowsBaseRec::Full => Rows::new(),
            RowsBaseRec::Since { frame, take } => {
                let Some(m) = rows_at_take(live, &log, frame, take) else { continue };
                m
            }
            RowsBaseRec::Unknown => panic!("a record with no rows at {c:?}"),
        };
        for r in rows {
            match &r.value {
                Some(v) => m.insert((r.table, r.key.clone()), v.clone()),
                None => m.remove(&(r.table, r.key.clone())),
            };
        }
        assert_eq!(m, listing(at.object_rows()), "the record at {c:?} is its delta from the base it names, {base:?}");
        n += 1;
    }
    n
}

/// L4 (b), ruling E (@fable-reviewer's rows, on the live line): red C's scene, member 3 standing on a platform (its
/// ground row renewed every frame, so every cut's rows differ), and member 1's late push at 100 arriving at 160 with
/// no re-run jobs: the live line rolls back to a cut and re-steps, taking no root at the cuts it re-steps (owed).
/// Its next live record names the take the restored keyframe carried, the cut it rolled back to. Then each owed cut's
/// root is taken late (`grid_root`): its record names its own keyframe's base, below it, and the live record above
/// it, made earlier, still names its own. Every record is the delta from the base it names.
#[test]
fn records_name_the_take_they_diff_against_across_a_rollback_and_late_owed_roots() {
    use pe_replica::world::RowsBaseRec;
    // Signatures rarely (a re-step owes no root at a signature frame), so the re-step leaves its cuts owed.
    PLANE_SIG_EVERY.with(|e| e.set(Some(1_000)));
    let (live, mut s, late, _) = plane_pit(true, &[], None, Some(3), &[], None);
    PLANE_SIG_EVERY.with(|e| e.set(None));
    let mut live = live;
    // No cut finalizes, so the floor stays at genesis and the late push rolls the live line back.
    let steps = drive(&mut live, &mut s, 240, None, Some((160, late)));
    let rolled: Vec<Frame> = steps.iter().filter_map(|st| st.1).collect();
    assert!(!rolled.is_empty(), "the live line rolled back");
    let owed: Vec<Frame> = (13..=19).map(|n| Frame(n * K)).filter(|&c| live.root_log_has(c) == Some(false)).collect();
    assert!(
        !owed.is_empty(),
        "the re-step left owed cuts: {:?}",
        live.root_log_rows().iter().map(|r| r.0).collect::<Vec<_>>()
    );
    for &c in &owed {
        assert!(live.grid_root(c).is_some(), "an owed root at {c:?} taken late");
    }
    let rows = live.root_log_rows();
    let base_of = |c: Frame| rows.iter().find(|r| r.0 == c).map(|r| r.2);
    for &c in &owed {
        let Some(RowsBaseRec::Since { frame, .. }) = base_of(c) else {
            panic!("the late record at {c:?} names a take")
        };
        assert!(frame < c, "a late record's base is below it: {frame:?} at {c:?}");
        let above = rows.iter().find(|r| r.0 > c && r.1.is_some()).expect("a live record above");
        assert!(
            !matches!(above.2, RowsBaseRec::Since { frame, .. } if frame == c),
            "the live record at {:?} names a take made before it, never the late one at {c:?}",
            above.0
        );
    }
    let checked = rows_chain_checked(&live, true);
    println!("ruling E chain: owed {owed:?}, {checked} records checked of {}", rows.len());
    assert!(checked >= owed.len() + 4, "records checked: {checked}");
}

/// L4 (b), @fable-reviewer's Grab row (the coordinator's ruling dropping the interim ground rule): red C's scene,
/// member 3 standing still on the 144 kg platform throughout, and member 1's late push at 100 hitting a box away from
/// it. At 140, past `GROUND_MS` (15 frames) after K, member 3 grabs the platform it stands on: by its hand, and
/// hand-less (an API claim). The whole run refuses it (`Supports`: its own ground). In the masked copy member 3 stays
/// parked and its ground row has lapsed from the copy's own tables (ruling E carries the row into the roots, not the
/// tables), so the grab must still read that row, never take. Every cut root and P0 equal the whole copy's.
#[test]
fn a_parked_player_s_grab_of_its_own_ground_stays_refused_in_the_masked_copy() {
    for by_hand in [true, false] {
        let run = |masked: bool| {
            let (live, mut s, late, _) = plane_pit(masked, &[], None, Some(3), &[], None);
            let hand = PLANE_HAND.with(|h| h.get()).expect("member 3's hand");
            let grab = Input::Grab { object: ObjectId::from_u128(0x6000), hand: by_hand.then_some(hand) };
            // On a chain of its own: member 3's moves hold its line chain.
            let b = EntryBuilder::on_line(&keys(), 3, LINE);
            let mut e = b.clone().next_unsigned(Class::Input, Frame(140), Bytes::from(grab.encode()));
            let nonce = keys().nonce(3, 9);
            e.chain = pe_seams::ChainId::new(LINE, keys().key(3), nonce);
            e.nonce = Some(nonce);
            let grab = b.sign(e);
            let id = grab.id();
            s.add(grab);
            let mut live = live.with_reruns().with_swaps(15);
            drive(&mut live, &mut s, 160, Some(0), None);
            s.add(late);
            let mut present = 160;
            while live.reruns().swaps == 0 && present < 400 {
                present += 2;
                live.advance(Frame(present), &mut s);
            }
            assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
            live.advance(Frame(420), &mut s);
            let refused = matches!(live.outcome(&id), Some((_, pe_seams::Outcome::Refused { .. })));
            let claimed = live.world().world().claims().any(|(o, _)| o == ObjectId::from_u128(0x6000));
            (live.live_root(Frame(416)), masked_runs(&live), live.faults(), refused, claimed)
        };
        let (whole, _, faults_off, refused_off, claimed_off) = run(false);
        assert!(refused_off && !claimed_off, "the whole run refuses the grab of its own ground (by hand {by_hand})");
        let (masked, reports, faults_on, refused_on, claimed_on) = run(true);
        let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
        println!(
            "grab own ground (by hand {by_hand}): joins {:?} end {:?} whole_from {:?} refused {:?} p0 {:?}",
            r.joins, r.end, r.whole_from, r.refused, r.p0_equal
        );
        assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
        assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
        assert_ne!(r.p0_equal, Some(false), "P0's state is the whole copy's: {r:?}");
        assert!(refused_on && !claimed_on, "refused with masked jobs on too (by hand {by_hand})");
        assert!(whole.is_some());
        assert_eq!(masked, whole, "the same root as with masked jobs off");
        assert_eq!(faults_on, faults_off);
    }
}

/// L4 (b), @fable-reviewer's fix (the coordinator's ruling on the replaced line's keys after a swap): red C's scene,
/// member 1's push at 100 arriving with the floor at 160, so a job re-runs it; while it runs, member 3's input at 164
/// arrives at 174, above the floor, and the live line rolls back and re-steps, leaving its cut at 168 owed (signatures
/// rare). The job parks within 6 frames of the present, so its T is above 168. The swap at T splices the copy's
/// records into the root log below T, and the ring keeps the replaced line's keys there. Each owed cut below T asked
/// afterwards (`grid_root`) still gives the old line's root, and the log's record there stays the copy's. Red: the
/// record written as any owed root's is (the old line's in the new line's log).
#[test]
fn an_owed_cut_below_t_asked_after_a_swap_leaves_the_copy_s_record() {
    PLANE_SIG_EVERY.with(|e| e.set(Some(1_000)));
    let (live, mut s, late, _) = plane_pit(true, &[], None, Some(3), &[], None);
    PLANE_SIG_EVERY.with(|e| e.set(None));
    let mut live = live.with_reruns().with_swaps(6);
    let shove = s.entries.remove(&Frame(164)).expect("member 3's input at 164");
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late);
    let mut present = 160;
    while present < 174 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 0, "the job still runs at 174: {:?}", live.reruns());
    for e in shove {
        s.add(e);
    }
    let mut rolled = false;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        rolled |= live.advance(Frame(present), &mut s).rolled_back_to.is_some();
    }
    assert!(rolled, "the live line rolled back for member 3's input");
    assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
    let t = live.rerun_floor().expect("a standing swap");
    assert!(t > Frame(168), "the job parks above the owed cut at 168: T {t:?}");
    let mut owed = Vec::new();
    for c in (1..=t.0.div_ceil(K)).map(|n| Frame(n * K)).filter(|&c| c < t) {
        let before = live.root_log_record(c);
        if live.live_root(c).is_none() && live.grid_root(c).is_some() {
            owed.push(c);
            assert_eq!(live.root_log_record(c), before, "the record at {c:?}, below T {t:?}, stays the copy's");
        }
    }
    println!("owed below T {t:?}: {owed:?}");
    assert!(!owed.is_empty(), "an owed cut below T was asked");
}

/// L4 (b), ruling C's first row (@fable-reviewer): members 0 and 3 walk throughout while bobbing their hands (bodiless
/// hands under walking player bodies), and member 1's late push hits a box away from them. Both players are parked:
/// their hands' records, placed against their bodies, are leaf-side with them, so the copy never composes a hand with
/// its body's K-era pose, and their hand inputs' stale reads are let stand. Every root equals the whole run's, and no
/// read joins.
#[test]
fn unaffected_players_walking_with_their_hands_moving_stay_parked() {
    let run = |masked: bool| {
        let (live, mut s, late, _) = plane_pit(masked, &[0, 3], None, None, &[0, 3], None);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    println!("walking: joins {:?} end {:?} whole_from {:?}", r.joins, r.end, r.whole_from);
    assert!(r.end.is_some() && r.whole_from.is_none(), "masked through P0: {r:?}");
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    let end = r.end.as_ref().expect("checked");
    assert!(end.stale_reads.0 > 0 && end.read_joined == 0, "their stale reads let stand: {r:?}");
    // Window 2 of L4's default-on piece 3: the parked players' rows and their hands' poses `end_frame` writes each
    // frame are counted, and compared with the whole copy's (`masked_runs`); the walkers' differ where stale.
    assert!(r.end_frame_compared > 0 && r.end_frame_leaf_writes >= r.end_frame_compared, "{r:?}");
    assert!(r.end_frame_stale > 0, "the walkers' moved and their hands' local poses are stale-derived: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4's default-on piece 3, window 2's dirty test (@engine-architect's ruling (A)): members 0 and 3 walk with their
/// hands moving (parked: member 1's late push hits box 0 at 100), and member 1's late repaint of box 0 at 110, an edit
/// the replaced history lacks, touches only the reach. A failing edit may write any table, the inputs tables
/// `end_frame` reads for the parked players among them, so their `end_frame` writes from 110 on are dirty: the job goes
/// whole from K at 110 (`NonEntryWrite`). Every root still equals the whole run's. Red: the dirty test dropped (the
/// job stays masked through P0).
#[test]
fn a_failing_edit_sends_a_parked_player_s_end_frame_writes_whole() {
    use pe_world::components::Appearance;
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    let run = |masked: bool| {
        let (live, mut s, late, boxes) = plane_pit(masked, &[0, 3], None, None, &[0, 3], None);
        let paint = Appearance { base: [1.0, 0.0, 0.0, 1.0], ..Appearance::default() };
        let row = Row {
            component: <Appearance as pe_sim::Component>::ID,
            instance: 0,
            bytes: bytemuck::bytes_of(&paint).to_vec(),
        };
        let ops = vec![Op::SetRow { id: Target::Existing(boxes[0]), row }];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let b = EntryBuilder::on_line(&keys(), 1, LINE);
        let mut e = b.clone().next_unsigned(Class::Edit, Frame(110), Bytes::from(tx.encode()));
        let nonce = keys().nonce(1, 4);
        e.chain = pe_seams::ChainId::new(LINE, keys().key(1), nonce);
        e.nonce = Some(nonce);
        let repaint = b.sign(e);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        s.add(repaint);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert!(live.reruns().swaps >= 1, "the job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let r = reports.first().expect("a masked chase");
    println!("dirty end_frame: {} reports; violation {:?} joins {:?}", reports.len(), r.violation, r.joins);
    assert_eq!(r.refused, None, "{r:?}");
    assert_eq!(
        r.violation,
        Some((pe_replica::l4mask::Violation::NonEntryWrite, Frame(110))),
        "the parked players' end_frame writes after the failing edit are dirty: {r:?}"
    );
    assert!(r.end_frame_leaf_writes > 0, "their clean writes before 110 counted: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), ruling C's fourth row (@fable-reviewer): a failing entry writes a parked player's hand. Member 3 walks with
/// its hands moving (parked: the late push hits a box elsewhere at 100), and a second late entry, member 1's repaint of
/// member 3's first hand at 110 (an edit the replaced history lacks), touches that bodiless, leaf-side hand. Its owner,
/// member 3's player body, joins; the rewind takes the hand's record from the keyframe, and the repaint applies on it.
/// Every root equals the whole run's.
#[test]
fn a_failing_entry_writing_a_parked_player_s_hand_joins_the_player() {
    use pe_world::components::Appearance;
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    let run = |masked: bool| {
        let (live, mut s, late, _) = plane_pit(masked, &[3], None, None, &[3], None);
        let hand = PLANE_HAND.with(|h| h.get()).expect("member 3's hand");
        let paint = Appearance { base: [1.0, 0.0, 0.0, 1.0], ..Appearance::default() };
        let row = Row {
            component: <Appearance as pe_sim::Component>::ID,
            instance: 0,
            bytes: bytemuck::bytes_of(&paint).to_vec(),
        };
        let ops = vec![Op::SetRow { id: Target::Existing(hand), row }];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let b = EntryBuilder::on_line(&keys(), 1, LINE);
        let mut e = b.clone().next_unsigned(Class::Edit, Frame(110), Bytes::from(tx.encode()));
        let nonce = keys().nonce(1, 4);
        e.chain = pe_seams::ChainId::new(LINE, keys().key(1), nonce);
        e.nonce = Some(nonce);
        let repaint = b.sign(e);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        s.add(repaint);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert!(live.reruns().swaps >= 1, "the job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let r = reports.first().expect("a masked chase");
    println!("row 4: {} reports; joins {:?} end {:?} whole_from {:?}", reports.len(), r.joins, r.end, r.whole_from);
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(r.joins.iter().any(|&(j, _, _)| j >= Frame(110)), "the hand's owner joined at the repaint: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), ruling C's third row (@fable-reviewer): an exempt Create and Delete of a bodiless child under a parked body.
/// Member 3 walks with its hands moving (parked; the late push hits a box elsewhere). On time, member 2 creates a
/// bodiless child (a transform and an appearance) under member 3's first hand at 110, and deletes it at 130: entries
/// both histories hold alike, touching only leaf-side objects (the hand's Node header, the child's records). The create
/// is let stand, and the child's existence at each cut follows the replaced history's log; the delete's tombstone
/// holds a stale-capable world pose, so the hand's owner joins there (fail-closed, @fable-reviewer). Every root, the
/// end too, equals the whole run's. A guard with no red: the child's own record doesn't depend on a pose, so taking it
/// from the copy or from the log gives the same leaf.
#[test]
fn an_exempt_create_and_delete_under_a_parked_body_follow_the_log() {
    use pe_world::components::Appearance;
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    let edit = |b: &EntryBuilder, f: u64, n: u32, ops: Vec<Op>| {
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let mut e = b.clone().next_unsigned(Class::Edit, Frame(f), Bytes::from(tx.encode()));
        let nonce = keys().nonce(2, n);
        e.chain = pe_seams::ChainId::new(LINE, keys().key(2), nonce);
        e.nonce = Some(nonce);
        b.sign(e)
    };
    let run = |masked: bool| {
        let (live, mut s, late, _) = plane_pit(masked, &[3], None, None, &[3], None);
        let hand = PLANE_HAND.with(|h| h.get()).expect("member 3's hand");
        let b = EntryBuilder::on_line(&keys(), 2, LINE);
        let rows = vec![
            Row {
                component: <pe_sim::Transform as pe_sim::Component>::ID,
                instance: 0,
                bytes: bytemuck::bytes_of(&pe_sim::Transform::local([0.0, 0.1, 0.0])).to_vec(),
            },
            Row {
                component: <Appearance as pe_sim::Component>::ID,
                instance: 0,
                bytes: bytemuck::bytes_of(&Appearance::default()).to_vec(),
            },
        ];
        let create = edit(&b, 110, 5, vec![Op::Create { new: 0, parent: Target::Existing(hand), index: None, rows }]);
        let c = &create.entry;
        let child = ObjectId::created(c.line, c.author, c.chain, c.seq, 0);
        let delete = edit(&b, 130, 6, vec![Op::Delete { id: Target::Existing(child) }]);
        s.add(create);
        s.add(delete);
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked chase: {reports:?}") };
    println!("row 3: joins {:?} end {:?} whole_from {:?}", r.joins, r.end, r.whole_from);
    assert!(r.end.is_some() && r.whole_from.is_none(), "masked through P0: {r:?}");
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    // The create is let stand. The delete is not: its tombstone records the child's world pose, composed with the
    // parked body's K-era pose in the copy (@world-model's purity table: TOMBSTONES), so its owner joins there.
    assert!(r.joins.iter().all(|&(j, _, _)| j == Frame(130)), "only the delete joins: {r:?}");
    assert_eq!(r.joins.len(), 1, "the hand's owner joins at the delete: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), ruling C's second row (@fable-reviewer): an unaffected player grabs and releases a box inside (K, P0].
/// Member 0's first hand has box 1 floating in its reach; member 0 grabs it at 110 and releases it at 130, on time,
/// while member 1's late push at 100 hits box 0 elsewhere. The grab claims box 1 and makes the hand hold it (a hand
/// body, a joint): the row prints how the masked job ended, and every root and the end equal the whole run's.
#[test]
fn an_unaffected_grab_and_release_inside_the_window() {
    let run = |masked: bool| {
        let (live, mut s, late, boxes) = plane_pit(masked, &[], None, None, &[], Some(0));
        let hand = {
            let w = live.world().world();
            let mut hands: Vec<ObjectId> = (w.store().iter::<pe_world::components::Hand>())
                .filter(|(_, h)| h.owner == keys().key(0))
                .map(|(id, _)| id)
                .collect();
            hands.sort();
            hands[0]
        };
        let mut b = EntryBuilder::on_line(&keys(), 0, LINE);
        let grab = Input::Grab { object: boxes[1], hand: Some(hand) };
        s.add(b.next(Class::Input, Frame(110), Bytes::from(grab.encode())));
        let release = Input::Release { object: boxes[1] };
        s.add(b.next(Class::Input, Frame(130), Bytes::from(release.encode())));
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, 160, Some(0), None);
        let claimed = live.world().world().claims().count();
        s.add(late);
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the push's job swapped in");
        live.advance(Frame(420), &mut s);
        (live.live_root(Frame(416)), masked_runs(&live), live.faults(), claimed)
    };
    let (whole, _, faults_off, _) = run(false);
    let (masked, reports, faults_on, claimed) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    println!(
        "row 2: claims at 160 {claimed}; refused {:?} violation {:?} joins {:?} whole_from {:?} end {:?}",
        r.refused, r.violation, r.joins, r.whole_from, r.end
    );
    assert!(whole.is_some());
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), red D (@world-model's sibling links): resting ball 6 (parked) sits under a bodiless group (copy-side: no body
/// owns it), made on time by member 2 at 1 and 2. The late entry is member 1's Create of a bodiless node as the group's
/// last child, at 100: it links the node after ball 6, rewriting ball 6's Node record (its next sibling) with no
/// `touch` of it. That leaf-side record is written by a failing entry, so ball 6 joins (Footprint::touched lists it).
/// Every root and the end equal the whole run's. Red: an entry's writes without `touched`.
#[test]
fn a_late_create_beside_a_parked_ball_under_a_group_joins_the_ball() {
    use pe_world::edit::{Actor, Op, Target, Transaction};
    let tx = |ops: Vec<Op>| Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops,
        blobs: vec![],
    };
    let run = |masked: bool| {
        let lane = lanes(true);
        let (live, mut s, _, balls) = lane_pit(masked, &lane);
        let b2 = EntryBuilder::on_line(&keys(), 2, LINE);
        let edit = |f: u64, n: u32, ops: Vec<Op>| {
            let mut e = b2.clone().next_unsigned(Class::Edit, Frame(f), Bytes::from(tx(ops).encode()));
            let nonce = keys().nonce(2, n);
            e.chain = pe_seams::ChainId::new(LINE, keys().key(2), nonce);
            e.nonce = Some(nonce);
            b2.sign(e)
        };
        let group = edit(1, 7, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }]);
        let g = &group.entry;
        let group_id = ObjectId::created(g.line, g.author, g.chain, g.seq, 0);
        let moved = edit(
            2,
            8,
            vec![Op::Reparent {
                id: Target::Existing(balls[6]),
                parent: Target::Existing(group_id),
                index: None,
                keep_world: true,
            }],
        );
        s.add(group);
        s.add(moved);
        let late = EntryBuilder::on_line(&keys(), 1, LINE).next(
            Class::Edit,
            Frame(100),
            Bytes::from(
                tx(vec![Op::Create { new: 0, parent: Target::Existing(group_id), index: None, rows: vec![] }]).encode(),
            ),
        );
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
        s.add(late);
        let mut present = lane.late_at;
        while live.reruns().swaps == 0 && present < lane.late_at + 240 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the late create's job swapped in");
        live.advance(Frame(lane.late_at + 260), &mut s);
        let end = lane.late_at + 260;
        (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false);
    let (masked, reports, faults_on) = run(true);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    println!(
        "red D: refused {:?} violation {:?} joins {:?} whole_from {:?} end {:?}",
        r.refused, r.violation, r.joins, r.whole_from, r.end
    );
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(!r.joins.is_empty(), "ball 6 joined: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// The lane scene with member 2's on-time edits (`on_time`, each `(frame, ops)`, built against the ball ids and the
/// edits made before it) and member 1's late edit at 100 (`late`), driven past the job's swap. Gives the root near the
/// end, the masked reports, the faults and, for the late edit and then each on-time edit, whether it wasn't refused.
type Edits<'a> = &'a dyn Fn(&[ObjectId], &[SignedEntry]) -> Vec<(u64, Vec<pe_world::edit::Op>)>;
type LateEdit<'a> = &'a dyn Fn(&[ObjectId], &[SignedEntry]) -> Vec<pe_world::edit::Op>;
type EditsRun = (Option<pe_seams::Hash>, Vec<pe_replica::rerun::MaskReport>, u64, Vec<bool>);

fn lane_edits(masked: bool, on_time: Edits, late: LateEdit) -> EditsRun {
    use pe_world::edit::{Actor, Op, Transaction};
    let tx = |ops: Vec<Op>| Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops,
        blobs: vec![],
    };
    let lane = lanes(true);
    let (live, mut s, _, balls) = lane_pit(masked, &lane);
    let b2 = EntryBuilder::on_line(&keys(), 2, LINE);
    let mut made: Vec<SignedEntry> = Vec::new();
    // Each built against the ones before it (a Create's id is its entry's).
    let mut n = 7;
    while let Some((f, ops)) = on_time(&balls, &made).into_iter().nth(made.len()) {
        let mut e = b2.clone().next_unsigned(Class::Edit, Frame(f), Bytes::from(tx(ops).encode()));
        let nonce = keys().nonce(2, n);
        n += 1;
        e.chain = pe_seams::ChainId::new(LINE, keys().key(2), nonce);
        e.nonce = Some(nonce);
        made.push(b2.sign(e));
    }
    let ids: Vec<_> = made.iter().map(|e| e.id()).collect();
    for e in &made {
        s.add(e.clone());
    }
    let late = EntryBuilder::on_line(&keys(), 1, LINE).next(
        Class::Edit,
        Frame(100),
        Bytes::from(tx(late(&balls, &made)).encode()),
    );
    let late_id = late.id();
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
    s.add(late);
    let mut present = lane.late_at;
    while live.reruns().swaps == 0 && present < lane.late_at + 240 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().swaps, 1, "the late edit's job swapped in");
    live.advance(Frame(lane.late_at + 260), &mut s);
    let end = lane.late_at + 260;
    // Not refused (an outcome this old may be trimmed: none).
    let applied = |id| !matches!(live.outcome(id), Some((_, pe_seams::Outcome::Refused { .. })));
    let outcomes = std::iter::once(&late_id).chain(&ids).map(applied).collect();
    (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults(), outcomes)
}

/// L4 (b), beside @neon-reviewer's High 1: member 1's late `SetFieldMode` at 100 decouples a `Light` field on resting
/// ball 6, which the push never reaches (parked). Its record is new in the copy, so what it wrote joins: ball 6, or
/// ruling E's substitution would put the replaced history's rows (no mode row) into every masked root from 100. An
/// edit stamps its target's version, so ball 6 is among its writes with or without its table write (the table-write
/// path itself: tests/peworld.rs, `a_publish_s_feed_row_is_a_write_of_its_object`). Every root and the end equal the
/// whole run's.
#[test]
fn a_late_field_mode_on_a_parked_ball_joins_the_ball() {
    use pe_world::components::Light;
    use pe_world::edit::{Op, Target};
    use pe_world::per_player::{Mode, ModeRow, Selector};
    let none = |_: &[ObjectId], _: &[SignedEntry]| Vec::new();
    let late = |balls: &[ObjectId], _: &[SignedEntry]| {
        let mode = Some(ModeRow { mode: Mode::Decoupled, selector: Selector::Latest });
        vec![Op::SetFieldMode {
            id: Target::Existing(balls[6]),
            component: <Light as pe_sim::Component>::ID,
            field: 1,
            mode,
        }]
    };
    let (whole, _, faults_off, applied_off) = lane_edits(false, &none, &late);
    let (masked, reports, faults_on, applied_on) = lane_edits(true, &none, &late);
    assert_eq!(applied_off, vec![true], "the late SetFieldMode applies");
    assert_eq!(applied_on, applied_off);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    println!(
        "table write: refused {:?} violation {:?} joins {:?} whole_from {:?} end {:?}",
        r.refused, r.violation, r.joins, r.whole_from, r.end
    );
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(!r.joins.is_empty(), "ball 6 joined: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), @neon-reviewer's High 2 on the squash: ownership is walked before and after an entry applies. Member 2
/// makes a bodiless node at the root on time (copy-side: no body owns it). Member 1's late edit at 100 moves it, so it
/// is dirty. Member 2's on-time `Reparent` at 112 puts it under resting ball 6 (parked) with the same record in both
/// histories. It crosses into the leaf side, where ruling C's leaves and E's rows come from the replaced history, which
/// lacks the late move: ball 6 joins at 112. Every root and the end equal the whole run's. Red: owners walked after
/// apply only.
#[test]
fn a_dirty_node_reparented_under_a_parked_ball_joins_the_ball() {
    use pe_world::edit::{Op, Target};
    let row = |v: pe_sim::Transform| pe_world::edit::Row {
        component: <pe_sim::Transform as pe_sim::Component>::ID,
        instance: 0,
        bytes: bytemuck::bytes_of(&v).to_vec(),
    };
    let node = |made: &[SignedEntry]| {
        let g = &made[0].entry;
        ObjectId::created(g.line, g.author, g.chain, g.seq, 0)
    };
    let on_time = |balls: &[ObjectId], made: &[SignedEntry]| {
        let mut v = vec![(1, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }])];
        if !made.is_empty() {
            let (id, parent) = (Target::Existing(node(made)), Target::Existing(balls[6]));
            v.push((112, vec![Op::Reparent { id, parent, index: None, keep_world: false }]));
        }
        v
    };
    let late = |_: &[ObjectId], made: &[SignedEntry]| {
        vec![Op::SetRow { id: Target::Existing(node(made)), row: row(pe_sim::Transform::local([0.25, 0.5, 0.75])) }]
    };
    let (whole, _, faults_off, applied_off) = lane_edits(false, &on_time, &late);
    let (masked, reports, faults_on, applied_on) = lane_edits(true, &on_time, &late);
    assert_eq!(applied_off, vec![true; 3], "the late move, the create and the reparent apply");
    assert_eq!(applied_on, applied_off);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    println!(
        "crossing: refused {:?} violation {:?} joins {:?} whole_from {:?} end {:?}",
        r.refused, r.violation, r.joins, r.whole_from, r.end
    );
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(!r.joins.is_empty(), "ball 6 joined at the reparent: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), @neon-reviewer's High 2, out from under a parked body: member 2 makes a bodiless node under ball 2 at 1
/// (drifting, parked: its pose in the copy stays K's). At 104 it moves it under resting ball 6 keeping its world pose,
/// so the copy derives its local pose from ball 2's stale pose: the same record, on the leaf side both before and
/// after, so let stand (the leaf side's records come from the replaced history). At 112 it moves it to the root with
/// its local pose kept: the node leaves the leaf side carrying the copy's stale pose, so ball 6 (its owner before the
/// apply) joins. Every root and the end equal the whole run's. Red: owners walked after apply only.
#[test]
fn a_node_reparented_out_from_under_a_parked_ball_joins_the_ball() {
    use pe_world::edit::{Op, Target};
    let node = |made: &[SignedEntry]| {
        let g = &made[0].entry;
        ObjectId::created(g.line, g.author, g.chain, g.seq, 0)
    };
    let on_time = |balls: &[ObjectId], made: &[SignedEntry]| {
        let mut v =
            vec![(1, vec![Op::Create { new: 0, parent: Target::Existing(balls[2]), index: None, rows: vec![] }])];
        if !made.is_empty() {
            let id = Target::Existing(node(made));
            v.push((104, vec![Op::Reparent { id, parent: Target::Existing(balls[6]), index: None, keep_world: true }]));
            v.push((112, vec![Op::Reparent { id, parent: Target::Root, index: None, keep_world: false }]));
        }
        v
    };
    let late = |_: &[ObjectId], _: &[SignedEntry]| {
        vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }]
    };
    let (whole, _, faults_off, applied_off) = lane_edits(false, &on_time, &late);
    let (masked, reports, faults_on, applied_on) = lane_edits(true, &on_time, &late);
    assert_eq!(applied_off, vec![true; 4], "the late create, the create and both reparents apply");
    assert_eq!(applied_on, applied_off);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    println!(
        "out: refused {:?} violation {:?} joins {:?} whole_from {:?} end {:?}",
        r.refused, r.violation, r.joins, r.whole_from, r.end
    );
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(!r.joins.is_empty(), "ball 6 joined at the reparent out: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// L4 (b), @neon-reviewer's High 2, a deleted bodiless object: as the row above to 104 (the node under parked ball 6
/// with a local pose the copy derived from ball 2's stale pose), then member 2 deletes it at 112. Gone after the apply,
/// its owner is the one before it: ball 6 joins. Every root and the end equal the whole run's.
#[test]
fn a_deleted_node_under_a_parked_ball_joins_the_ball() {
    use pe_world::edit::{Op, Target};
    let node = |made: &[SignedEntry]| {
        let g = &made[0].entry;
        ObjectId::created(g.line, g.author, g.chain, g.seq, 0)
    };
    let on_time = |balls: &[ObjectId], made: &[SignedEntry]| {
        let mut v =
            vec![(1, vec![Op::Create { new: 0, parent: Target::Existing(balls[2]), index: None, rows: vec![] }])];
        if !made.is_empty() {
            let id = Target::Existing(node(made));
            v.push((104, vec![Op::Reparent { id, parent: Target::Existing(balls[6]), index: None, keep_world: true }]));
            v.push((112, vec![Op::Delete { id }]));
        }
        v
    };
    let late = |_: &[ObjectId], _: &[SignedEntry]| {
        vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }]
    };
    let (whole, _, faults_off, applied_off) = lane_edits(false, &on_time, &late);
    let (masked, reports, faults_on, applied_on) = lane_edits(true, &on_time, &late);
    assert_eq!(applied_off, vec![true; 4], "the late create, the create, the reparent and the delete apply");
    assert_eq!(applied_on, applied_off);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    println!(
        "deleted: refused {:?} violation {:?} joins {:?} whole_from {:?} end {:?}",
        r.refused, r.violation, r.joins, r.whole_from, r.end
    );
    assert_eq!((r.refused, r.violation), (None, None), "{r:?}");
    assert!(!r.joins.is_empty(), "ball 6 joined at the delete: {r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every masked root is the whole copy's: {r:?}");
    assert!(whole.is_some());
    assert_eq!(masked, whole, "the same root as with masked jobs off");
    assert_eq!(faults_on, faults_off);
}

/// Ruling E's size (a measurement, not a check): the live root log's object-keyed table rows per cut in the plane
/// scene at its busiest. All four members move their hands, three walk, one stands on a heavy platform, and member 0
/// has a box in reach. Prints rows and bytes per cut.
#[test]
#[ignore = "a measurement: run on purpose"]
fn ruling_e_s_cut_record_rows_in_the_busy_plane_scene() {
    let (live, mut s, _late, _) = plane_pit(true, &[0, 1, 2, 3], None, Some(3), &[0, 1, 2], Some(0));
    let sink = Arc::new(std::sync::Mutex::new(pe_replica::l4log::L4LogReport::default()));
    let logs = pe_replica::l4log::L4Logs { couplings: true, moves: false, rows: false };
    let mut live = live.with_l4_logs(logs, sink.clone());
    for f in (2..=480).step_by(2) {
        live.advance(Frame(f), &mut s);
    }
    let r = sink.lock().unwrap().clone();
    let n = r.root_rows.len().max(1);
    let mean = |v: &[u32]| v.iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
    println!(
        "cuts {} rows/cut mean {:.1} max {} bytes/cut mean {:.0} max {} us mean {:.1} max {:.1}",
        r.root_rows.len(),
        mean(&r.root_rows),
        r.root_rows.iter().max().unwrap_or(&0),
        mean(&r.root_rows_bytes),
        r.root_rows_bytes.iter().max().unwrap_or(&0),
        mean(&r.root_rows_ns) / 1e3,
        f64::from(*r.root_rows_ns.iter().max().unwrap_or(&0)) / 1e3
    );
}

/// C's fold rows with an equivocating member (@neon-reviewer's pre-landing review, H1): the backlog pit with the re-run
/// running, a covered cut asked at `f` (its set folded from the fold's start, then kept as the last cut folded), member
/// 3's entry A at the head of that cut, a fork B of A (same seq, stamp and prev, another payload) and the builder after
/// B; `f` is a cut frame where member 3 adds nothing before the next cut (8 frames on).
fn forked_fold() -> (ReplicaImpl<PeWorld>, Source, Cut, u64, SignedEntry, SignedEntry, EntryBuilder) {
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns();
    drive(&mut live, &mut s, 160, Some(0), None);
    live.advance(Frame(330), &mut s);
    for e in &backlog {
        s.add(e.clone());
    }
    live.advance(Frame(332), &mut s);
    assert_eq!(live.reruns().started, 1);
    s.named_heads = true;
    let three = keys().key(3);
    let head3 = |c: &Cut| c.heads.iter().find(|h| h.author == three).map(|h| (h.seq, h.entry));
    let f = (176..=312)
        .step_by(K as usize)
        .find(|&f| {
            head3(&cut_at(&s, f / K, f))
                .is_some_and(|(n, _)| n >= 2 && head3(&cut_at(&s, f / K + 1, f + K)).map(|h| h.0) == Some(n))
        })
        .expect("a cut frame where member 3 adds nothing for 8 frames");
    let last = cut_at(&s, f / K, f);
    assert_eq!(live.root_at_cut(&last, &mut s), Err(RootError::Pending), "the copy hasn't reached {f}");
    let (seq, a_id) = head3(&last).expect("member 3's chain");
    let mut mine: Vec<SignedEntry> =
        s.entries.values().flatten().filter(|e| e.entry.author == three).cloned().collect();
    mine.sort_by_key(|e| e.entry.seq);
    let a = mine.iter().find(|e| e.id() == a_id).cloned().expect("A");
    // Member 3's chain again, as it was below A, then B at A's seq: an equivocation.
    let mut b3 = EntryBuilder::on_line(&keys(), 3, LINE);
    for e in mine.iter().filter(|e| e.entry.seq < seq) {
        let again = b3.next(e.entry.class, e.entry.stamp, e.entry.payload.clone());
        assert_eq!(again.id(), e.id(), "the chain rebuilt");
    }
    let other = mine.iter().find(|e| e.entry.seq == seq - 1).expect("A's predecessor").entry.payload.clone();
    let b = b3.next(a.entry.class, a.entry.stamp, other);
    assert_ne!(b.id(), a.id());
    s.add(b.clone());
    (live, s, last, f, a, b, b3)
}

/// H1, the same seq: the newer cut names B where the last one named A. Folding on from the last cut's vector would keep
/// A, so the copy, which stepped A, would vote its root on a cut whose set holds B. The newer cut's set is folded whole.
#[test]
fn a_cut_naming_a_fork_of_the_last_cut_s_head_is_folded_whole() {
    let (mut live, mut s, last, f, _, b, _) = forked_fold();
    let mut newer = cut_at(&s, f / K + 1, f + K);
    for h in &mut newer.heads {
        if h.chain == b.entry.chain {
            assert_eq!(h.seq, b.entry.seq);
            h.entry = b.id();
        }
    }
    assert_ne!(newer.heads, last.heads, "the newer cut names the fork");
    let before = live.reruns().folded_on;
    let _ = live.root_at_cut(&newer, &mut s);
    assert_eq!(live.reruns().folded_on, before, "a forked head isn't the last cut's set plus later entries");
}

/// H1, a higher seq: the newer cut's head extends B, stamped after the last cut's frame, so each entry it adds is
/// stamped at or above that frame and the counts agree; but its chain isn't the last cut's below. Folded whole.
#[test]
fn a_cut_extending_a_fork_of_the_last_cut_s_head_is_folded_whole() {
    let (mut live, mut s, _, f, _, b, mut b3) = forked_fold();
    let next = b3.next(b.entry.class, Frame(f + 2), b.entry.payload.clone());
    assert_eq!(next.entry.prev, Some(b.id()));
    s.add(next.clone());
    let mut newer = cut_at(&s, f / K + 1, f + K);
    for h in &mut newer.heads {
        if h.chain == next.entry.chain {
            *h = ChainHead { chain: h.chain, author: h.author, seq: next.entry.seq, entry: next.id() };
        }
    }
    let before = live.reruns().folded_on;
    let _ = live.root_at_cut(&newer, &mut s);
    assert_eq!(live.reruns().folded_on, before, "a head extending a fork isn't the last cut's set plus later entries");
}

/// The driver at the seam (fault 2 of the glue item): an agreement over [`Source`] whose final cut the row sets, as a
/// read-out that steps one commit's cuts a tick apart does. It wants no roots, so the driver only advances and
/// finalizes.
struct Seam<'a> {
    s: &'a mut Source,
    fc: Option<FinalCut>,
}

impl EntrySource for Seam<'_> {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.fc.as_ref()
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        self.s.entries_at(frame)
    }
    fn entries_for_cut(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.s.entries_for_cut(cut, frame)
    }
    fn kept_from(&self) -> Frame {
        self.s.kept_from()
    }
    fn keep_final_from(&mut self, cv: Frame, floor: Frame) {
        self.s.keep_final_from(cv, floor)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.s.take_changed_from()
    }
    fn horizon(&self) -> Option<Frame> {
        self.s.horizon()
    }
    fn keep_from(&mut self, tail: Frame) {
        self.s.keep_from(tail)
    }
    fn void_reason(&self, entry: &pe_seams::EntryRef) -> Option<pe_seams::agree::VoidReason> {
        self.s.void_reason(entry)
    }
}

impl pe_seams::Agreement for Seam<'_> {
    fn sign_frame(&mut self, _: pe_seams::SigPoint) {}
    fn line(&self) -> LineId {
        LINE
    }
    fn submit(&mut self, entry: pe_seams::Entry) -> Result<SignedEntry, pe_seams::SubmitError> {
        Ok(SignedEntry { entry, sig: pe_seams::Signature([0; 64]) })
    }
    fn receive(
        &mut self,
        _: pe_seams::PeerId,
        _: pe_seams::Lane,
        _: &[u8],
        _: HostTime,
    ) -> Result<(), pe_seams::Fault> {
        Ok(())
    }
    fn tick(&mut self, _: HostTime, _: &dyn pe_seams::FrameClock) -> Vec<pe_seams::Outgoing> {
        Vec::new()
    }
    fn wants_roots(&self) -> Vec<Cut> {
        Vec::new()
    }
    fn vote(&mut self, _: &CutRef, _: Hash, _: pe_seams::SelfTest) -> pe_seams::VoteResult {
        pe_seams::VoteResult::Voted
    }
    fn hold_votes_from(&mut self, _: Frame) {}
    fn release_votes_from(&mut self, _: Frame) {}
    fn final_entries(&self, _: &CutRef, _: &CutRef) -> Option<Vec<SignedEntry>> {
        None
    }
    fn members(&self) -> Vec<pe_seams::MemberKey> {
        Vec::new()
    }
    fn stats(&self) -> pe_seams::AgreeStats {
        pe_seams::AgreeStats::default()
    }
    fn events(&mut self) -> Vec<pe_seams::AgreeEvent> {
        Vec::new()
    }
}

/// Fault 2 of the glue item, at the seam: my replica imported the reference's state at h20 (frame 160), a cut not
/// final yet, and h19, below it, then goes final alone for `alone` ticks before h20 does. Below my last import no
/// history of mine is left to compare: the driver skips h19, as a height `final_cut()` jumps over, and passes h20, which
/// goes final `Agreed` from the imported state. Before the skip, h19 went to `finalize`, which answered `Damaged`: a
/// false damaged line in the cut log and a rung 2 that fails.
fn final_below_my_import(alone: u64) {
    let (mut live, mut s, _) = small_pit(400, 16, 10_000, Some(0), None);
    drive(&mut live, &mut s, 56, Some(0), None);
    assert_eq!(live.floor_frame(), Frame(56));
    live.advance(Frame(170), &mut s);
    // The import at h20: the reference's state at a cut not final yet (a split repair, or a joiner's refresh).
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(170), &mut all);
    let c20 = cut_at(&s, 20, 160);
    let import = full_import(&mut oracle, &mut all, &c20);
    let r20 = import.target_root;
    assert!(live.import_at_cut(&GroupSel::Domain, import, &mut s).is_ok(), "the import at h20");
    // The seam names the import while the floor is below it: the value my root's `Damaged` there tests.
    assert_eq!(live.rerun_status().below_import, Some(Frame(160)), "the import named at the seam");
    let c19 = cut_at(&s, 19, 152);
    let r19 = oracle.grid_root(Frame(152)).expect("the reference's root at h19");
    let mut driver = pe_replica::Driver::new();
    let mut seam = Seam { s: &mut s, fc: Some(FinalCut { cut: c19, root: r19, voters: vec![] }) };
    let mut present = 170;
    for tick in 0..alone {
        present += 2;
        let r = driver.drive(&mut live, &mut seam, Frame(present), pe_seams::SelfTest::NotRun);
        assert!(
            r.finalized.iter().all(|(c, _)| c.height != 19),
            "h19, below my last import, isn't passed to finalize: {:?}",
            r.finalized
        );
        // Named once, on the tick it first is the final cut, as a skip (never a verdict).
        let want = if tick == 0 { vec![CutRef { line: LINE, height: 19, frame: Frame(152) }] } else { vec![] };
        assert_eq!(r.skipped, want, "h19 skipped once");
        assert_eq!(r.passed, None, "nothing passed while h19 is the final cut");
    }
    seam.fc = Some(FinalCut { cut: c20.clone(), root: r20, voters: vec![] });
    present += 2;
    let r = driver.drive(&mut live, &mut seam, Frame(present), pe_seams::SelfTest::NotRun);
    assert_eq!(r.finalized, vec![(c20.at, Finalized::Agreed)], "h20 goes final from the imported state");
    assert!(r.skipped.is_empty(), "h20 isn't skipped: {:?}", r.skipped);
    assert_eq!(live.rerun_status().below_import, None, "the floor reached the import");
}

/// [`final_below_my_import`]'s waiting variant (@fable-reviewer): h19 was passed and answered `NotReady` (the live line
/// not there yet), so the driver keeps it waiting; then my replica imports at h20 and h21 goes final. h19, below the
/// import, is dropped from waiting in the same tick (named as skipped, never passed again), and h21 is passed and goes
/// final `Agreed` from the imported state.
#[test]
fn a_waiting_final_cut_below_a_later_import_is_dropped_and_the_newer_one_passed_in_the_same_tick() {
    let (mut live, mut s, _) = small_pit(400, 16, 10_000, Some(0), None);
    drive(&mut live, &mut s, 56, Some(0), None);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(190), &mut all);
    let c19 = cut_at(&s, 19, 152);
    let r19 = oracle.grid_root(Frame(152)).expect("the reference's root at h19");
    let mut driver = pe_replica::Driver::new();
    // The live line at 100: h19 (frame 152) is not ready, and waits.
    let mut seam = Seam { s: &mut s, fc: Some(FinalCut { cut: c19.clone(), root: r19, voters: vec![] }) };
    let r = driver.drive(&mut live, &mut seam, Frame(100), pe_seams::SelfTest::NotRun);
    assert_eq!(r.finalized, vec![(c19.at, Finalized::NotReady)], "h19 not ready yet");
    // The import at h20 (frame 160), then h21 (frame 168) final.
    let c20 = cut_at(seam.s, 20, 160);
    let import = full_import(&mut oracle, &mut all, &c20);
    assert!(live.import_at_cut(&GroupSel::Domain, import, seam.s).is_ok(), "the import at h20");
    let c21 = cut_at(seam.s, 21, 168);
    let r21 = oracle.grid_root(Frame(168)).expect("the reference's root at h21");
    seam.fc = Some(FinalCut { cut: c21.clone(), root: r21, voters: vec![] });
    let mut present = 170;
    let r = driver.drive(&mut live, &mut seam, Frame(present), pe_seams::SelfTest::NotRun);
    assert_eq!(r.skipped, vec![c19.at], "the waiting h19 dropped as skipped");
    assert!(r.finalized.iter().all(|(c, _)| c.height != 19), "h19 never passed again: {:?}", r.finalized);
    let mut verdict = r.finalized.iter().find(|(c, _)| c.height == 21).map(|(_, f)| *f);
    while verdict == Some(Finalized::NotReady) && present < 400 {
        present += 2;
        let r = driver.drive(&mut live, &mut seam, Frame(present), pe_seams::SelfTest::NotRun);
        assert!(r.skipped.is_empty() && r.finalized.iter().all(|(c, _)| c.height == 21), "{r:?}");
        verdict = r.finalized.first().map(|(_, f)| *f);
    }
    assert_eq!(verdict, Some(Finalized::Agreed), "h21 goes final from the imported state");
}

/// [`final_below_my_import`] in a sliced read-out's order: one commit's h19 a tick before its h20 (the split repair's
/// case, seen in pe-app's both_cut_logs row at pace 32).
#[test]
fn a_final_cut_below_my_last_import_is_skipped_by_the_driver_and_the_next_goes_final() {
    final_below_my_import(1);
}

/// [`final_below_my_import`] in a joiner refresh's order [I, two-chain finality]: at n = 2 the cut before the stuck one
/// goes final only once my vote certifies the stuck one, after my import there, and stays the final cut alone for a
/// while.
#[test]
fn a_final_cut_below_a_refresh_s_import_final_alone_for_a_while_is_skipped_every_tick() {
    final_below_my_import(5);
}
