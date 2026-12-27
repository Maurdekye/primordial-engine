//! S7 row 4b, piece 2: restore at an old final cut. First, the measurement its store's spacing comes from: what one
//! kept cut costs on the M1 ball pit (the canonical transfer, plus the world bytes it doesn't share with the previous
//! kept cut, since a world save is copy-on-write), and how long a copy takes to replay one spacing of final entries.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_replica::l4dry::Decided;
use pe_replica::mock::MockClock;
use pe_replica::offloop::OffLoop;
use pe_replica::rerun::RerunDone;
use pe_replica::vector::Vector;
use pe_replica::world::{WorldModel, apply_order};
use pe_replica::{KeptPolicy, PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutImport, CutRef, DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Pos,
    Replica, RootError, SignedEntry,
};
use pe_world::components::{RigidBody, body_kind};
use pe_world::edit::{Actor, Op, Target, Transaction};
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
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    m1_session(&s, BlobStore::default()).expect("the pit")
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    /// Reads by chain (`entries_past_from`, pe-agree's walk over these entries); off: a source that can't tell.
    by_chain: bool,
    /// (M3 A8, 1c-1) Lists what an import lacks of what came before it (`entries_past`, pe-agree's answer over these
    /// entries); off: it can't tell.
    lists_past: bool,
    changed: Option<Frame>,
    /// The history horizon it gives (P2), and the tail the replica last asked it to keep entries from.
    horizon: Option<Frame>,
    tail: Option<Frame>,
    /// Every tail it was told, in order.
    tails: Vec<Frame>,
    /// The entries S3 voided, with its reason.
    voids: BTreeMap<pe_seams::EntryRef, pe_seams::agree::VoidReason>,
    /// (M2 F6 E) A frame it dropped in the middle of what it keeps: `entries_at` there is `None` (a re-run's feed fails).
    missing: Option<Frame>,
    /// (M2 F6 E) The (chain, seq) of each voided entry it never serves, for `voided_on`.
    voided_seqs: std::collections::BTreeSet<(pe_seams::ChainId, u64)>,
    /// (Recovery finding 1) The (chain, seq) of each entry its member filter holds and doesn't serve, for `held_on`.
    held_seqs: std::collections::BTreeSet<(pe_seams::ChainId, u64)>,
    /// (M3 A8, 1c-1) Whether it says what lies on its chains' paths (`path_id`), as pe-agree does; off: it can't tell.
    tells_path: bool,
    /// (M3 A8, 1c-1) The frame a late membership entry changed who is a member from, until read (`take_members_from`).
    members_from: Option<Frame>,
    /// (M3 A8, 1c-1) The (chain, seq) a test calls a change of who is a member, beside the membership entries it holds, for
    /// `member_changes`.
    member_seqs: std::collections::BTreeSet<(pe_seams::ChainId, u64)>,
    /// Below this stamp it no longer names a path's entry by id (`PathAt::Pruned`), as pe-agree past its trim.
    pruned_below: Frame,
    /// The first frame it keeps (S3 v1.2): 0 unless a test trims.
    kept: Frame,
    /// What a re-run still reads, as last told (`rerun_reads_from`).
    rerun_reads: Option<Frame>,
    /// Below this it has no entries at all, whatever it promised (`keep_from`): a source that broke its promise, as
    /// pe-agree's time cap on kept entries (keep_s) does for a member dark longer than it. 0 unless a test drops.
    gone: Frame,
    /// For the cuts at or above this frame, `entries_of_set` leaves this entry out though the cut includes it: a
    /// source that broke its promise silently (the C1 backstop's forced row). `None` unless a test sets it.
    hidden: Option<(Frame, pe_seams::EntryRef)>,
    /// A change at or past this frame is dropped, never reported: a driver that withholds changes the live line steps
    /// anyway, as pe-app's coalescer does at or past the replica's frame (the seam allows it). `None` unless a test
    /// sets it, before each advance, to the replica's frame.
    withhold: Option<Frame>,
    /// How many frames `entries_of_set` gave (C's fold row).
    reads: std::cell::Cell<u64>,
    /// At a chain's head, `entries_of_set` gives only the entry the cut names (C's fork rows: an equivocating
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

    /// Stops serving `id`, reporting the change from its frame: a fork's losing branch, or an entry a late kick holds.
    fn take_out(&mut self, id: pe_seams::EntryRef) {
        let f = *self.entries.iter().find(|(_, v)| v.iter().any(|e| e.id() == id)).expect("served").0;
        self.entries.get_mut(&f).expect("found").retain(|e| e.id() != id);
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn path_id(&self, chain: &pe_seams::ChainId, _: &pe_seams::MemberKey, seq: u64) -> pe_seams::PathAt {
        if !self.tells_path {
            return pe_seams::PathAt::Unknown;
        }
        let at = self.entries.values().flatten().find(|e| e.entry.chain == *chain && e.entry.seq == seq);
        match at {
            None => pe_seams::PathAt::Beyond,
            Some(e) if e.entry.stamp < self.pruned_below => pe_seams::PathAt::Pruned,
            Some(e) => pe_seams::PathAt::Entry(e.id()),
        }
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame < self.gone || self.missing == Some(frame) {
            return None;
        }
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn entries_of_set(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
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
    fn take_changed_from(&mut self) -> Option<Frame> {
        let withhold = self.withhold;
        self.changed.take().filter(|f| withhold.is_none_or(|w| *f < w))
    }
    fn take_members_from(&mut self) -> Option<Frame> {
        self.members_from.take()
    }
    fn member_changes(&self) -> Option<std::collections::BTreeSet<(pe_seams::ChainId, u64)>> {
        let real = self.entries.values().flatten().filter(|e| pe_seams::GovOp::of(e).is_some());
        Some(real.map(|e| (e.entry.chain, e.entry.seq)).chain(self.member_seqs.iter().copied()).collect())
    }
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
    fn keep_from(&mut self, tail: Frame) {
        self.tail = Some(tail);
        self.tails.push(tail);
    }
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
        let past =
            |e: &&SignedEntry| heads.iter().find(|h| h.chain == e.entry.chain).is_none_or(|h| e.entry.seq > h.seq);
        let below = self.entries.range(..below).flat_map(|(_, es)| es);
        self.lists_past.then(|| below.filter(past).map(|e| (e.entry.chain, e.entry.seq, e.entry.stamp)).collect())
    }
    fn rerun_reads_from(&mut self, from: Option<Frame>) {
        self.rerun_reads = from;
    }
    fn entries_past_from(
        &self,
        reads: &[pe_seams::ChainRead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::MemberKey, pe_seams::ChainId, u64, Frame)>> {
        if !self.by_chain {
            return None;
        }
        type BySeq<'a> = BTreeMap<u64, Vec<&'a SignedEntry>>;
        let mut chains: BTreeMap<(pe_seams::ChainId, pe_seams::MemberKey), BySeq> = BTreeMap::new();
        for e in self.entries.values().flatten() {
            chains.entry((e.entry.chain, e.entry.author)).or_default().entry(e.entry.seq).or_default().push(e);
        }
        let mut out = Vec::new();
        for ((chain, author), by_seq) in &chains {
            let named = reads.iter().find(|r| r.chain == *chain && r.author == *author);
            if named.is_none() && reads.iter().any(|r| r.chain == *chain) {
                continue;
            }
            let mut groups = Vec::new();
            for &(from, to) in named.map_or(&[][..], |r| &r.holes[..]) {
                groups.extend(by_seq.range(from..to).map(|(_, es)| es));
            }
            for (_, es) in by_seq.range(named.map_or(0, |r| r.after) + 1..) {
                groups.push(es);
                if es.iter().all(|e| e.entry.stamp >= below) {
                    break;
                }
            }
            for es in groups {
                out.extend(
                    es.iter().filter(|e| e.entry.stamp < below).map(|e| (*author, *chain, e.entry.seq, e.entry.stamp)),
                );
            }
        }
        out.sort();
        out.dedup();
        Some(out)
    }
    fn void_reason(&self, entry: &pe_seams::EntryRef) -> Option<pe_seams::agree::VoidReason> {
        self.voids.get(entry).copied()
    }
    fn voided_on(&self, chain: &pe_seams::ChainId, after: u64, through: u64) -> u64 {
        self.voided_seqs.range((*chain, after + 1)..=(*chain, through)).count() as u64
    }
    fn held_on(&self, chain: &pe_seams::ChainId, after: u64, through: u64) -> u64 {
        if through <= after {
            return 0;
        }
        self.held_seqs.range((*chain, after + 1)..=(*chain, through)).count() as u64
    }
}

/// Every 6 frames (100 ms at 60 Hz) one member, in turn, pushes a ball picked by a fixed LCG: the pit kept in motion.
fn pushes(world: &World, to: u64) -> Source {
    pushes_holding(world, to, None).0
}

/// [`pushes`], holding back the push stamped at `held` (a multiple of 6): it arrives late, when the test adds it.
fn pushes_holding(world: &World, to: u64, held: Option<u64>) -> (Source, Option<SignedEntry>) {
    let balls: Vec<ObjectId> =
        world.store().iter::<RigidBody>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let keys = keys();
    let mut builders: Vec<EntryBuilder> = (0..4).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let mut s = Source::default();
    let mut late = None;
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    let deletes = PIT_DELETES.with(std::cell::Cell::get);
    let (d1, d2) = PIT_DELETES_AT.with(std::cell::Cell::get);
    for (n, f) in (6..to).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        let e = if deletes && (f == d1 || f == d2) {
            let ops = vec![Op::Delete { id: Target::Existing(balls[0]) }];
            let t = Transaction {
                inline: vec![],
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops,
                blobs: vec![],
            };
            builders[n % 4].next(Class::Edit, Frame(f), Bytes::from(t.encode()))
        } else {
            builders[n % 4].next(Class::Input, Frame(f), Bytes::from(input.encode()))
        };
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

/// The bytes of `b`'s rows that it doesn't share with `a`'s: those that lie elsewhere (their block was copied since), with
/// their ids. Row versions and the hash cache are not visible through the store's API and are left out.
fn unshared(a: &World, b: &World) -> usize {
    let (sa, sb) = (a.store(), b.store());
    let mut n = 0;
    for desc in sb.registry().iter() {
        let mut old = sa.rows(desc.id());
        for (id, row) in sb.rows(desc.id()) {
            if old.seek(id).is_none_or(|was| was.as_ptr() != row.as_ptr()) {
                n += size_of::<ObjectId>() + row.len();
            }
        }
    }
    n
}

fn total(w: &World) -> usize {
    let s = w.store();
    s.registry().iter().map(|d| s.count(d.id()) * (size_of::<ObjectId>() + d.size())).sum()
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
            members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
        };
        let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
        // The preset clamps at 500: the rest fall from a grid above the pit, awake.
        for i in 0..n.saturating_sub(pe_world::preset::MAX_BALLS) {
            use pe_world::components::{Collider, shape_kind};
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
            world
                .insert(id, RigidBody { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT })
                .expect("a body");
            let shape = Collider {
                kind: shape_kind::SPHERE,
                density: 800.0,
                own_density: 1,
                size: [0.1, 0.0, 0.0],
                ..Collider::default()
            };
            world.insert(id, shape).expect("a shape");
        }
        let mut s = Source::default();
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
        config.on_loop_cap = u64::MAX;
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
/// stepped one at a time: the ordinary frame's cost and a grid frame's (it takes the root); (2) a change reported D
/// frames back, as M2 handles it (F6 E): within the time floor's window (`on_loop_cap`, the default) an inline
/// rollback re-stepped on this thread, its cost; past it a threaded re-run, the live thread's cost of the report and
/// the wait for its swap; (3) a copy of the present built and stepped 300 frames off the live replica: its build and
/// its replay speed.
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
            members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
        };
        let world = m1_session(&session, BlobStore::default()).expect("the pit");
        let mut s = pushes(&world, 2400);
        // Re-runs need the source's horizon and kept states to base on, as the re-run rows' pit has (`small_pit`).
        s.horizon = Some(Frame(0));
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        config.kept = KeptPolicy { every: 16, window: 10_000, max_bytes: usize::MAX };
        let window = config.on_loop_cap;
        let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
        let mut live = live.with_threaded_reruns(None).with_swaps(15);
        live.set_budget(Duration::from_secs(600));
        live.advance(Frame(300), &mut s);
        // (1) Ordinary frames and grid frames.
        // A grid frame's step takes its live root, so grid frames and ordinary frames are kept apart: the threshold's
        // two terms.
        let (mut steps, mut cut_steps) = (Vec::new(), Vec::new());
        for f in 301..=900u64 {
            let t = Instant::now();
            live.advance(Frame(f), &mut s);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            if f.is_multiple_of(K) { cut_steps.push(ms) } else { steps.push(ms) }
        }
        let hz = pe_seams::SimRate::DEFAULT.hz();
        println!("MEASURED {n} balls at {hz} Hz: an ordinary live frame {}", stats(&mut steps));
        println!("MEASURED {n} balls: a live grid frame (it takes the root) {}", stats(&mut cut_steps));
        // (2) A change D frames deep, three of each: inline within the floor's window, a re-run past it (M2 F6 E).
        for d in [2u64, 5, 10, 30, 60, 120] {
            let inline = d <= window;
            let (mut times, mut waits) = (Vec::new(), Vec::new());
            for _ in 0..3 {
                let swaps = live.reruns().swaps;
                s.changed = Some(Frame(900 - d));
                let t = Instant::now();
                let out = live.advance(Frame(900), &mut s);
                times.push(t.elapsed().as_secs_f64() * 1e3);
                if inline {
                    assert!(out.rolled_back_to.is_some_and(|k| k.0 <= 900 - d), "{d}: inline, {out:?}");
                    continue;
                }
                assert_eq!(out.rolled_back_to, None, "{d}: past the window, to a re-run: {out:?}");
                let t = Instant::now();
                while live.reruns().swaps == swaps || live.rerun_reads().is_some() {
                    assert!(t.elapsed() < Duration::from_secs(60), "{d}: the re-run swaps in: {:?}", live.reruns());
                    std::thread::sleep(Duration::from_millis(1));
                    live.advance(Frame(900), &mut s);
                }
                waits.push(t.elapsed().as_secs_f64() * 1e3);
            }
            if inline {
                println!("MEASURED {n} balls: an inline rollback {d:>3} frames deep {}", stats(&mut times));
            } else {
                println!(
                    "MEASURED {n} balls: a change {d:>3} frames deep, past the {window}-frame window: the report \
                     on the live thread {}; until its re-run swapped in {}",
                    stats(&mut times),
                    stats(&mut waits)
                );
            }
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    let world = m1_session(&s, BlobStore::default()).expect("the pit");
    let (mut s, late) = pushes_holding(&world, to + 16, held);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.kept = KeptPolicy { every: 16, window, max_bytes: usize::MAX };
    let mut live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let mut roots = BTreeMap::new();
    for (height, f) in (K..=to).step_by(K as usize).enumerate() {
        live.advance(Frame(f), &mut s);
        let cut = cut_at(&s, height as u64 + 1, f);
        let root = live.root_of_cut(&cut, &s).expect("a root");
        assert_eq!(live.root_of_cut(&cut, &s), Ok(root));
        roots.insert(f, root);
    }
    assert_eq!(live.faults(), 0);
    (live, s, roots, late)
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

thread_local! {
    /// For the [`pushes_holding`] calls on this thread while set: the entries at 60 and 102 are edits deleting the
    /// first ball instead of pushes (the spread-notes rows), so one at 60 that comes late changes the verdict of the
    /// one at 102 and of the pushes on that ball between: a swap with records that really change.
    static PIT_DELETES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `ReplicaConfig::on_loop_cap` for the next [`small_pit_with`] built on this thread (`None`: the default). The
    /// test source gives no D_on, so the floor trails the present by this many frames (M2 F6, replica.md 14.2).
    static PIT_ON_LOOP_CAP: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// The kept policy's byte cap for each [`small_pit_with`] built on this thread.
    static PIT_KEPT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    /// The frames of the two deletes [`PIT_DELETES`] puts in place of pushes (multiples of 6; 60 and 102 by default).
    static PIT_DELETES_AT: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((60, 102)) };
    /// `ReplicaConfig::outcomes_window` for the next [`small_pit_with`] built on this thread (`None`: the default).
    static PIT_OUTCOMES_WINDOW: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// `ReplicaConfig::skip_unsigned_roots` for each [`small_pit_with`] built on this thread while set, as a session
    /// has it ([`with_unsigned_skipped`]).
    static PIT_SKIP_UNSIGNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`ReplicaImpl::with_sig_thread_inline`] on each [`small_pit_with`] built on this thread while set.
    static PIT_SIG_INLINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Each [`small_pit_with`] built on this thread while set has its root by cell (world-model.md 6.2), as the game has.
    static PIT_BY_CELL: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Every [`small_pit_with`] built on this thread has its root by id while this is held: masked jobs have none by cell, and
/// what such a test compares them with has to have the same.
fn by_id() -> impl Drop {
    struct Until;
    impl Drop for Until {
        fn drop(&mut self) {
            PIT_BY_CELL.with(|c| c.set(true));
        }
    }
    PIT_BY_CELL.with(|c| c.set(false));
    Until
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
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
    world.go_by_cell(PIT_BY_CELL.with(std::cell::Cell::get));
    let (mut s, late) = pushes_holding(&world, to + 16, held);
    s.horizon = horizon.map(Frame);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.kept = KeptPolicy { every, window, max_bytes: PIT_KEPT_BYTES.with(std::cell::Cell::get) };
    config.masked_jobs = masked;
    config.masked_check = masked;
    config.keyframe_min_resting = min_resting;
    config.sig_every = sig_every;
    if let Some(cap) = PIT_ON_LOOP_CAP.with(std::cell::Cell::get) {
        config.on_loop_cap = cap;
    }
    if let Some(window) = PIT_OUTCOMES_WINDOW.with(std::cell::Cell::get) {
        config.outcomes_window = window;
    }
    config.skip_unsigned_roots = PIT_SKIP_UNSIGNED.with(std::cell::Cell::get);
    // The set fold's 2 ms budget is wall time: in a loaded debug run a fold can spread over one more tick and start a
    // job later (a dry-run row once ended its job at 196 against 200). Rows here compare runs and frames, so the pits
    // fold with no budget; `a_long_fold_spreads_over_ticks_within_its_budget` sets its own.
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config)
        .expect("a replica")
        .with_fold_budget(Duration::from_secs(3_600));
    let live = if PIT_SIG_INLINE.with(std::cell::Cell::get) { live.with_sig_thread_inline() } else { live };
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
    // M2 F6 E: the floor trails the present by `lag` cuts by time, as finalizing `lag` cuts late moved it (D2).
    if let Some(lag) = lag {
        live.set_on_loop_cap(lag as u64 * K);
    }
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
        let root = live.root_of_cut(&cut, s).expect("a root");
        steps.push((f, out.rolled_back_to, out.changed_from, root, live.view().frame));
        let Some(lag) = lag else { continue };
        voted.push_back((cut, root));
        if voted.len() > lag {
            let (cut, root) = voted.pop_front().expect("one");
            assert_eq!(live.root_of_cut(&cut, s), Ok(root));
        }
    }
    // ... and stays where the last finalize left it once the drive stops finalizing.
    live.set_on_loop_cap(u64::MAX);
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
        (steps, live.faults(), live.vector().clone())
    };
    let (none, some) = (run(None), run(Some(0)));
    assert!(none.0.iter().any(|s| s.1.is_some()), "the late push rolls back");
    assert_eq!(none, some);
}

/// P2: with the horizon at 0, the ring keeps a log-thinned tail of keyframes below the floor, down to frame 0, and the
/// source is told to keep entries from there. A push stamped at 300 that arrives once the floor is at 400, on this
/// replica with no re-runs, is lost knowingly (M2 F6, @engine-architect's ruling on the twin flood: `unapplied_from`
/// 300, no fault counted; before, a protocol fault), with no rollback below the floor (the tail is for P3's re-run
/// only, @engine-architect), and the tail above 300 goes.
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
    assert_eq!(live.faults(), faults, "below the floor and above the tail: never a protocol fault");
    let status = pe_seams::Replica::rerun_status(&live);
    assert_eq!(status.unapplied_from, Some(Frame(300)), "lost, knowingly");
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
        let root = live.root_of_cut(&cut, &s).expect("a root");
        assert_eq!(live.root_of_cut(&cut, &s), Ok(root));
        live.advance(Frame(200), &mut s);
    }
    assert!(s.tails.windows(2).all(|w| w[0] <= w[1]), "the tails: {:?}", s.tails);
    assert!((0..=36).any(|k| live.valid_base(Frame(k), &vector_below(&s, k))), "a base at or below the horizon");
    assert_eq!(live.horizon_seen(), (Some(Frame(36)), 0, 0));
    assert_eq!(live.faults(), 0);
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
    // The base is the newest state at or below 60 (a ring tail key, a derived state or the first state).
    let newest = (live.ring_frames().into_iter().chain(live.derived_states()))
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
    let kinds = [counts.base_swapped, counts.base_derived, counts.base_first, counts.base_ring, counts.base_unknown];
    assert_eq!(kinds.iter().sum::<u64>(), 1, "{counts:?}");
    assert_eq!(counts.base_unknown, 0);
    assert_eq!(live.faults(), faults, "a re-run, not a protocol fault");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(done.frame, &mut all);
    assert_eq!(&done.vector, oracle.vector(), "the copy holds what the oracle stepped");
    let (at, root) = done.root.expect("a cut frame reached");
    assert_eq!(oracle.grid_root(at), Some(root), "the root at {at:?}");
}

/// M2 F6, piece E, the time floor's row 1 (replica.md 14.2): with no finalize, the floor trails the present by W =
/// min(D_on, D_cap). The source gives no D_on, so W is D_cap, 12 frames here: stepped to 172, the floor is the grid
/// frame at or below 160. A push stamped at 60 that arrives then rolls nothing back inline below the floor. It goes to
/// a re-run from the newest state at or below 60, whose copy reaches the state of a replica that held the push from
/// the start. Red before the time floor: without a finalize the floor stayed at 0.
#[test]
fn the_floor_trails_the_present_by_the_on_loop_window_and_a_push_below_it_is_re_run() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns();
    for f in (2..=172).step_by(2) {
        live.advance(Frame(f), &mut s);
    }
    assert_eq!(live.floor_frame(), Frame(160), "the grid frame at or below 172 - 12");
    let faults = live.faults();
    s.add(late.expect("held back"));
    let out = live.advance(Frame(174), &mut s);
    assert!(out.rolled_back_to.is_none_or(|f| f >= Frame(160)), "no inline rollback below the floor: {out:?}");
    let mut present = 174;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let done = live.last_rerun().cloned().expect("the job reached the present");
    let counts = live.reruns();
    assert_eq!((counts.started, counts.done, counts.failed, counts.no_base), (1, 1, 0, 0), "{counts:?}");
    assert!(done.base <= Frame(60), "a base at or below the push: {done:?}");
    assert_eq!(live.faults(), faults, "a re-run, not a protocol fault");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(done.frame, &mut all);
    assert_eq!(&done.vector, oracle.vector(), "the copy holds what the oracle stepped");
    let (at, root) = done.root.expect("a cut frame reached");
    assert_eq!(oracle.grid_root(at), Some(root), "the root at {at:?}");
}

/// M2 F6, piece E, the time floor's row 2 (@engine-architect): many replays leave stale keys near the floor, and the
/// floor still sits at the grid frame at or below present - W, never at an older unstale key. Every push stamped from
/// 120 up arrives 4 frames late, so the live line rolls back and re-steps every few frames, leaving its cut frames'
/// rows unwritten (E3). One more push, stamped at 228, arrives at 240, above the floor at 224: it rolls back inline
/// from a stale key, and the live line then has a full replay's root. Red before the time floor.
#[test]
fn with_stale_keys_near_the_floor_it_stays_at_the_window_and_rolls_back_inline_from_one() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(228));
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns();
    let mut later: Vec<SignedEntry> = Vec::new();
    for f in (120..240).step_by(6) {
        later.extend(s.entries.remove(&Frame(f)).unwrap_or_default());
    }
    s.changed = None;
    for p in (2..=240).step_by(2) {
        for e in later.extract_if(.., |e| e.entry.stamp.0 + 4 <= p) {
            s.add(e);
        }
        live.advance(Frame(p), &mut s);
    }
    assert!(later.is_empty());
    assert_eq!(live.floor_frame(), Frame(224), "the grid frame at or below 240 - 12, stale keys or not");
    let stale = live.ring_without_rows();
    assert!(stale.iter().any(|f| *f >= Frame(224)), "the replays left stale keys above the floor: {stale:?}");
    s.add(late.expect("held back"));
    let out = live.advance(Frame(242), &mut s);
    let back = out.rolled_back_to.expect("an inline rollback");
    assert!(back >= Frame(224) && back <= Frame(228), "inline, above the floor: {out:?}");
    assert!(stale.contains(&back), "from a stale key: {back:?} of {stale:?}");
    for p in (244..=264).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(264), &mut all);
    assert_eq!(live.vector(), oracle.vector());
    assert_eq!(live.grid_root(Frame(256)), oracle.grid_root(Frame(256)), "a full replay's root at 256");
    assert_eq!(live.reruns().started, 0, "no re-run: every late push was above the floor");
    assert_eq!(live.faults(), 0);
}

/// M2 F6, piece E, step 3 (replica.md 14.1): `root_at` gives the root of my kept history at a signature frame (48 at
/// `sig_every` 48), the root a replica given every entry on time has there, with no finalize and the floor moving by
/// time. Off the signature grid it is `NotKept`, above the present `NotYetSimulated`.
#[test]
fn root_at_gives_a_signature_frame_s_root_and_refuses_other_frames() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (mut live, mut s, _) = small_pit_signing(400, 16, 10_000, Some(0), None, 48);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    for p in (2..=120).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, 48);
    oracle.advance(Frame(120), &mut all);
    assert_eq!(live.root_at(Frame(48), &mut s), Ok(oracle.grid_root(Frame(48)).expect("the oracle's root at 48")));
    assert_eq!(live.root_at(Frame(96), &mut s), Ok(oracle.grid_root(Frame(96)).expect("the oracle's root at 96")));
    assert_eq!(live.root_at(Frame(56), &mut s), Err(RootError::NotKept), "56 is no signature frame");
    assert_eq!(live.root_at(Frame(144), &mut s), Err(RootError::NotYetSimulated));
    assert_eq!(live.faults(), 0);
}

/// M2 F6, piece E, step 3 (the note's 2.3 rule 1, with the time floor): a signature frame is signed once it leaves
/// the on-loop window, the time floor, and not before. At `sig_every` 48 and W = 12, frame 48 is due once the floor
/// passes it (the present at 68, the floor at 56), and only once.
#[test]
fn a_signature_frame_is_due_once_the_time_floor_passes_it() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (mut live, mut s, _) = small_pit_signing(400, 16, 10_000, Some(0), None, 48);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut due = Vec::new();
    for p in 1..=120 {
        live.advance(Frame(p), &mut s);
        for point in live.sig_points_due(None, 4, &s) {
            assert!(point.frame < live.floor_frame(), "{:?} below the floor {:?}", point.frame, live.floor_frame());
            due.push((p, point.frame));
        }
    }
    let at48: Vec<u64> = due.iter().filter(|(_, f)| *f == Frame(48)).map(|(p, _)| *p).collect();
    assert_eq!(at48.len(), 1, "48 is signed once: {due:?}");
    assert_eq!(at48[0], 68, "once the floor passes 48: {due:?}");
    assert!(due.iter().all(|(_, f)| f.0 % 48 == 0), "{due:?}");
}

/// M2 F6, piece E, step 4 (@engine-architect's row before `held` changes): a donor's state `hold_at` holds for a
/// signed-frame join serves its tree and physics image by root (`tree`, `physics_image`) until the serve that names
/// it ends, and the floor moving by time on every advance in between doesn't release it. Red: `release` on a floor
/// move dropped it, so the joiner would get nothing to import.
#[test]
fn a_state_hold_at_holds_serves_its_tree_and_image_across_floor_moves() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (mut live, mut s, _) = small_pit(400, 16, 10_000, Some(0), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    for p in (2..=120).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    let (_, root, _) = live.hold_at(Frame(120), &s).expect("a state to serve");
    assert!(live.tree(&root).is_some() && live.physics_image(&root).is_some(), "held at once");
    let floor = live.floor_frame();
    for p in (122..=200).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    assert!(live.floor_frame() > floor, "the floor moved: {floor:?} to {:?}", live.floor_frame());
    assert!(live.tree(&root).is_some(), "the tree still served after the floor's moves");
    assert!(live.physics_image(&root).is_some(), "the physics image still served after the floor's moves");
    live.set_served(&[root]);
    live.advance(Frame(202), &mut s);
    assert!(live.physics_image(&root).is_some(), "named by the serve, it stays");
    live.set_served(&[]);
    assert!(live.physics_image(&root).is_none(), "released once no serve names it");
}

/// M2 F6, piece E, step 4c (replica.md 14.1; @engine-architect): the settled state is the newest kept state at or
/// below h whose vector is the set's there. The pushed pit at W = 12 and h = 50 keeps derived states above 60; a push
/// stamped at 60 then arrives late and h rises to 150. While its re-run runs, the settled state is below the push (the
/// kept states above it went). Once the re-run has swapped in and h passes the present, it is a state of the
/// swapped-in line above the push, and no key of the replaced line is left below T. Each time, a fork at the settled state, fed every entry, has at each grid frame the
/// root of a replica that held the push from the start. Red: a settled state above the push before its re-run forks
/// a history without it; a T release that drops the replaced keys only from the last floor leaves those at 160 to 200
/// in the ring; before 4c, no fork at all.
#[test]
fn a_fork_after_a_late_entry_below_a_kept_state_steps_as_the_full_replay() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(50), Some(60));
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    for p in (2..=172).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    let above: Vec<Frame> = live.derived_states().into_iter().filter(|f| f.0 > 60).collect();
    assert!(!above.is_empty(), "kept states above the push: {:?}", live.derived_states());
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(400), &mut all);
    // A fork at the settled state, stepped to `to` with every entry: its roots are the oracle's.
    let fork_steps_as_the_oracle =
        |live: &ReplicaImpl<PeWorld>, s: &mut Source, oracle: &mut ReplicaImpl<PeWorld>, to| {
            let (c, _) = live.agreed_state().expect("a settled state");
            let mut config =
                ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
            config.on_loop_cap = u64::MAX;
            config.cut_every = K;
            let mut fork = live.fork_at_agreed(config, s).expect("a fork at the settled state");
            assert_eq!((fork.frame(), fork.faults()), (c, 0));
            fork.advance(Frame(to), s);
            assert_eq!(fork.faults(), 0);
            for f in (c.0.div_ceil(K) * K..=to).step_by(K as usize).map(Frame) {
                assert_eq!(fork.grid_root(f), oracle.grid_root(f), "the root at {f:?}, forked at {c:?}");
            }
            c
        };
    s.add(late.expect("held back"));
    s.horizon = Some(Frame(150));
    live.advance(Frame(174), &mut s);
    assert_eq!(live.reruns().swaps, 0, "the re-run is still running");
    let c = fork_steps_as_the_oracle(&live, &mut s, &mut oracle, 240);
    assert!(c <= Frame(60), "below the push while its re-run runs: {c:?}");
    let mut present = 174;
    while live.reruns().swaps == 0 && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    assert!(live.last_rerun().is_some_and(|d| d.base <= Frame(60)), "re-run from at or below 60");
    // The replaced line's keys go with T: once it is released, every kept state below the present holds the push.
    let t = live.rerun_floor().expect("T stands");
    while live.rerun_floor().is_some() && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert!(live.rerun_floor().is_none(), "T released by {present}");
    for k in live.ring_frames().into_iter().chain(live.derived_states()).filter(|k| *k < t) {
        assert!(live.valid_base(k, &vector_below(&s, k.0)), "the kept state at {k:?} lacks the push");
    }
    s.horizon = Some(Frame(present));
    for p in (present + 2..=present + 60).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    let c = fork_steps_as_the_oracle(&live, &mut s, &mut oracle, 400);
    assert!(
        c > Frame(60) && c <= Frame(present),
        "a state of the swapped-in line: {c:?}, derived {:?}",
        live.derived_states()
    );
}

/// M2 F6 E (@engine-architect, from @diverge-eng's v0.1.4 patch 1 swaps): two back-to-back swaps, the second job based
/// above the first's T1. A push stamped at 60 arrives once the floor is at 160 and swaps in at T1; a push stamped at
/// 246 arrives once the floor has passed it, and its job is based above T1. At every advance from then on, `root_at`
/// at each signature frame (every 16) between T1 and the second base is the root a replica that held both pushes from
/// the start has there, or not ready (`Pending`, `NotKept`), never a wrong root; once the second swap is in, each is
/// the full replica's. On the vote path those cuts stranded; here they go through `root_of_set` from a kept state.
/// Measured: T1 at 208, the second base at 244, so 224 and 240; T1 is released before the second push arrives.
#[test]
fn after_back_to_back_swaps_root_at_between_t1_and_the_second_base_is_never_a_wrong_root() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), 16);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let second = s.entries.get_mut(&Frame(246)).expect("a push at 246").remove(0);
    let mut live = live.with_reruns().with_swaps(8);
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, 16);
    oracle.advance(Frame(400), &mut all);
    let mut present = 0;
    while present < 172 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    s.add(late.expect("held back"));
    while live.reruns().swaps == 0 && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t1 = live.rerun_floor().expect("T1");
    assert!(t1 < Frame(246), "T1 {t1:?} below the second push");
    while live.floor_frame() <= Frame(246) {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    // With the time floor, T1 is released once the floor passes it with no job left, before a change above it can
    // need one: the second job is based above a released T1 (M2 F6 E).
    assert!(live.rerun_floor().is_none(), "T1 released before the second push arrives");
    s.add(second);
    let mut checked = 0;
    while live.reruns().swaps < 2 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        for f in (t1.0 + 1..246).filter(|f| f % 16 == 0).map(Frame) {
            match live.root_at(f, &mut s) {
                Ok(root) => {
                    assert_eq!(Some(root), oracle.grid_root(f), "the root at {f:?}, present {present}");
                    checked += 1;
                }
                Err(e) => assert!(matches!(e, RootError::Pending | RootError::NotKept), "{e:?} at {f:?}"),
            }
        }
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (2, 0, 0), "{counts:?}");
    let base2 = live.last_rerun().expect("the second job").base;
    assert!(base2 > t1, "the second job is based above T1: {base2:?}, T1 {t1:?}");
    let between: Vec<Frame> = (t1.0 + 1..base2.0).filter(|f| f % 16 == 0).map(Frame).collect();
    assert!(!between.is_empty(), "a signature frame between T1 {t1:?} and {base2:?}");
    for &f in &between {
        assert_eq!(live.root_at(f, &mut s).ok(), oracle.grid_root(f), "the root at {f:?} after both swaps");
    }
    assert!(checked > 0, "root_at answered while the second job ran");
}

/// (M2 F6, @engine-architect's M1 on the rekey) A recheck joined by a real late entry, with nothing damaged. The pushed
/// pit signing every 16 frames, the push stamped at 60 held back; at 172 (the floor at 160) the member signs what is
/// due, asks a recheck from 32, and the push arrives on the same advance, riding on the recheck's job. The swap's roots
/// at 64 and above move for the push, not for a fault, so the recheck reports no change; the roots below 60 it compares
/// are the live line's. Red when every passed frame is compared.
#[test]
fn a_recheck_joined_by_a_late_entry_reports_no_change() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), 16);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    let mut present = 0;
    let mut signed: BTreeMap<Frame, Hash> = BTreeMap::new();
    fn sign(live: &mut ReplicaImpl<PeWorld>, s: &Source, present: u64, signed: &mut BTreeMap<Frame, Hash>) {
        for pt in pe_seams::Replica::sig_points_due(live, Some(Frame(present)), 64, s) {
            signed.insert(pt.frame, pt.root);
        }
    }
    while present < 172 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sign(&mut live, &s, present, &mut signed);
    }
    let before: BTreeMap<Frame, Hash> = signed.clone();
    assert!(before.keys().any(|f| f.0 >= 64), "frames at or above the push signed: {before:?}");
    live.recheck(Frame(32), &s).expect("a base at or below 32");
    s.add(late.expect("held back"));
    while live.reruns().swaps == 0 && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sign(&mut live, &s, present, &mut signed);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.failed), (1, 0), "{counts:?}");
    let r = pe_seams::Replica::rerun_status(&live).recheck.expect("the recheck");
    assert!(r.done && !r.changed && !r.failed, "a late entry's roots are no fault: {r:?}");
    // The control: the push did move the signed roots at and above it, and none below.
    let moved: Vec<Frame> = (before.iter()).filter(|(f, root)| signed.get(f) != Some(root)).map(|(f, _)| *f).collect();
    assert!(!moved.is_empty() && moved.iter().all(|f| f.0 >= 60), "re-signed at and above the push only: {moved:?}");
}

/// (M2 F6, @engine-architect's rows (a) and (b) on the rekey, @vdw-physics' M1 and M2) A recheck alone, nothing
/// damaged: the pushed pit signing every 16 frames, the floor trailing by 12; at 172 a recheck from 32. (a) Its fold
/// runs once a tick: the advance that starts its job calls the fold once. (b) No vouching gap: while it runs the
/// member goes on signing, and a donor's hold at the present serves a state above 32; the late-entry terms stay as
/// they were. It ends `Twin`: done, unchanged, no swap.
#[test]
fn a_recheck_alone_folds_once_a_tick_and_leaves_no_vouching_gap() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, _) = small_pit_signing(400, 16, 10_000, Some(0), None, 16);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    let mut present = 0;
    let mut signed = 0usize;
    while present < 172 {
        present += 2;
        live.advance(Frame(present), &mut s);
        signed += pe_seams::Replica::sig_points_due(&mut live, Some(Frame(present)), 64, &s).len();
    }
    let terms = live.late_terms();
    live.recheck(Frame(32), &s).expect("a base at or below 32");
    assert_eq!(live.late_terms(), terms, "a recheck alone leaves the late-entry terms as they were");
    let calls = live.reruns().fold_calls;
    present += 2;
    live.advance(Frame(present), &mut s);
    assert_eq!(live.reruns().fold_calls, calls + 1, "(a) one fold a tick");
    let before = signed;
    let mut served_above = 0;
    while pe_seams::Replica::rerun_status(&live).recheck.is_some_and(|r| !r.done) && present < 300 {
        signed += pe_seams::Replica::sig_points_due(&mut live, Some(Frame(present)), 64, &s).len();
        if let pe_seams::HoldAt::Held(f, _, _) = pe_seams::Replica::hold_at(&mut live, Frame(present), None, &s) {
            assert!(f > Frame(32), "(b) a donor serves above the recheck's frame: {f:?}");
            served_above += 1;
        }
        assert_eq!(live.late_terms(), terms, "(b) the terms stay while it runs");
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let r = pe_seams::Replica::rerun_status(&live).recheck.expect("the recheck");
    assert!(r.done && !r.changed && !r.failed, "it ends Twin: {r:?}");
    assert_eq!(live.reruns().swaps, 0, "Twin installs nothing");
    assert!(
        signed > before && served_above > 0,
        "(b) signing and serving went on: {signed} > {before}, {served_above}"
    );
}

/// (M2 F6, @engine-architect's row (c)) `Twin` leaves nothing behind: with an earlier swap's T standing (the push held
/// at 60 arrives at 172, below the floor, and swaps in), a recheck alone from 32 ends `Twin`, and the late-entry terms
/// are what they were before it, T still standing.
#[test]
fn a_recheck_s_twin_leaves_the_late_entry_terms_as_they_were() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), 16);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    let mut present = 0;
    while present < 172 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    s.add(late.expect("held back"));
    while live.reruns().swaps == 0 && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let t = live.rerun_floor().expect("the earlier swap's T stands");
    let terms = live.late_terms();
    live.recheck(Frame(32), &s).expect("a base at or below 32");
    while pe_seams::Replica::rerun_status(&live).recheck.is_some_and(|r| !r.done) && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let r = pe_seams::Replica::rerun_status(&live).recheck.expect("the recheck");
    assert!(r.done && !r.changed && !r.failed, "it ends Twin: {r:?}");
    assert_eq!(live.rerun_floor(), Some(t), "T still stands");
    assert_eq!(live.late_terms(), terms, "with T standing, the terms are as before the recheck");
    assert_eq!(live.reruns().swaps, 1, "Twin installs nothing");
}

/// (M2 F6, @engine-architect's Medium on 73810699a) A recheck alone whose copy differs from my live line, joined
/// mid-job by a late entry above its frame. The live line stepped one chain's pushes from 42 on, which the source then
/// drops (its chain ends earlier: no hole), so a re-run from 32 differs from 42 up; the push held at 60 arrives once
/// the job runs. After the swap the recheck reports a change, and the live roots between the recheck's frame and the
/// late entry are the copy's (the oracle's, never fed those pushes), re-signed with the copy's root. Red while the
/// job's low follows the late entry.
#[test]
fn a_lone_recheck_joined_by_a_late_entry_takes_the_copy_s_roots_below_it() {
    let dropped = |s: &mut Source| {
        let chain = s.entries.get(&Frame(42)).expect("a push at 42")[0].entry.chain;
        for es in s.entries.range_mut(Frame(42)..).map(|(_, es)| es) {
            es.retain(|e| e.entry.chain != chain);
        }
    };
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), 16);
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, 16);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    dropped(&mut all);
    oracle.advance(Frame(56), &mut all);
    let want = Some(oracle.grid_root(Frame(48)).expect("the oracle's root at 48"));
    let mut live = live.with_reruns().with_swaps(8);
    let mut present = 0;
    let mut signed: BTreeMap<Frame, Hash> = BTreeMap::new();
    fn sign(live: &mut ReplicaImpl<PeWorld>, s: &Source, present: u64, signed: &mut BTreeMap<Frame, Hash>) {
        for pt in pe_seams::Replica::sig_points_due(live, Some(Frame(present)), 64, s) {
            signed.insert(pt.frame, pt.root);
        }
    }
    while present < 172 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sign(&mut live, &s, present, &mut signed);
    }
    assert!(signed.contains_key(&Frame(48)) && signed.get(&Frame(48)).copied() != want, "the live line differs at 48");
    dropped(&mut s);
    live.recheck(Frame(32), &s).expect("a base at or below 32");
    present += 2;
    live.advance(Frame(present), &mut s);
    s.add(late.expect("held back"));
    while live.reruns().swaps == 0 && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sign(&mut live, &s, present, &mut signed);
    }
    let r = pe_seams::Replica::rerun_status(&live).recheck.expect("the recheck");
    assert!(r.done && r.changed, "my state was wrong below the late entry: {r:?}");
    assert_eq!(live.grid_root(Frame(48)), want, "the live root at 48 is the copy's");
    for _ in 0..8 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sign(&mut live, &s, present, &mut signed);
    }
    assert_eq!(signed.get(&Frame(48)).copied(), want, "48 re-signed with the copy's root");
}

/// (M2 F6, @neon-reviewer's High) A recheck ends with whatever drops its job: here its copy's swap is refused (C3,
/// `cancel_rerun`), alone and joined by a late entry above its frame. The live line stepped one chain's pushes from 42
/// on, which the source then drops, so the copy differs from the live line (no `Twin`); every swap's root is changed
/// before it is installed, so C3 refuses it. Either way the recheck ends failed, never left waiting (red before:
/// `cancel_rerun` left it open).
#[test]
fn a_recheck_whose_swap_is_refused_ends_failed_alone_or_joined() {
    for joined in [false, true] {
        let dropped = |s: &mut Source| {
            let chain = s.entries.get(&Frame(42)).expect("a push at 42")[0].entry.chain;
            for es in s.entries.range_mut(Frame(42)..).map(|(_, es)| es) {
                es.retain(|e| e.entry.chain != chain);
            }
        };
        PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
        let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), 16);
        PIT_ON_LOOP_CAP.with(|c| c.set(None));
        let mut live = live.with_reruns().with_wrong_swap_roots(8);
        let mut present = 0;
        while present < 172 {
            present += 2;
            live.advance(Frame(present), &mut s);
            let _ = pe_seams::Replica::sig_points_due(&mut live, Some(Frame(present)), 64, &s);
        }
        dropped(&mut s);
        live.recheck(Frame(32), &s).expect("a base at or below 32");
        present += 2;
        live.advance(Frame(present), &mut s);
        if joined {
            s.add(late.clone().expect("held back"));
        }
        while pe_seams::Replica::rerun_status(&live).recheck.is_some_and(|r| !r.done) && present < 400 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let r = pe_seams::Replica::rerun_status(&live).recheck.expect("the recheck");
        assert!(r.done && r.failed && !r.changed, "joined {joined}: {r:?}, {:?}", live.reruns());
        assert!(live.reruns().install_failed >= 1, "joined {joined}: C3 refused the swap");
    }
}

/// M2 F6 E (@engine-architect's settle-at-h row, today's behaviour pinned): records settle below h, and an entry that
/// arrives stamped below an h already settled breaks the source's promise. The pushed pit at W = 12 with h at 100,
/// stepped to 172; then a stranger's new chain sends a push back-stamped at 30. It is counted as a horizon violation,
/// the view's final frame stays at 100, and every entry stamped below 100 keeps the outcome it settled with.
#[test]
fn an_entry_stamped_below_a_settled_h_is_a_violation_and_changes_no_settled_record() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(100), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    for p in (2..=172).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    assert_eq!(live.view().final_frame, Some(Frame(100)));
    let settled: Vec<(pe_seams::EntryRef, Option<(Frame, pe_seams::Outcome)>)> = (s.entries.range(..Frame(100)))
        .flat_map(|(_, es)| es.iter().map(|e| (e.id(), live.outcome(&e.id()))))
        .collect();
    assert!(settled.iter().all(|(_, o)| o.is_some()), "every entry below h has its outcome");
    let (_, _, violations) = live.horizon_seen();
    let stranger = TestKeys::new(10, 1);
    let mut b = EntryBuilder::on_line(&stranger, 0, LINE);
    let input = Input::Push { object: ObjectId::from_u128(1), impulse: [0.3, 0.4, 0.2], at: None };
    s.add(b.next(Class::Input, Frame(30), Bytes::from(input.encode())));
    for p in (174..=240).step_by(2) {
        live.advance(Frame(p), &mut s);
        assert_eq!(live.view().final_frame, Some(Frame(100)), "the final frame never goes back (at {p})");
    }
    assert_eq!(live.horizon_seen().2, violations + 1, "a horizon violation, counted once");
    for (id, outcome) in settled {
        assert_eq!(live.outcome(&id), outcome, "a settled record");
    }
}

/// M2 F6 E (@api-eng's e2e panic, `ring.rs:136`): the time floor is a grid frame with no state of its own, and the
/// ring's thinning keeps only multiples of 16 frames past its young band, so at W = 60 a floor at 680 has no key. A push
/// stamped at 684 that arrives with the floor at 680 rolls back inline to the newest key at or before 684, 672, below
/// the floor. That is a valid base (the source keeps every frame from the tail), so the roll-back must not trip on a
/// pin at the floor's own frame. Red: the floor's frame pinned, the debug build panics "a rollback to Frame(672) below
/// a pinned frame". The live line then has the root of a replica that held the push from the start.
#[test]
fn a_late_push_just_above_a_floor_with_no_key_rolls_back_below_it() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
    let (live, mut s, late) = small_pit(800, 16, 10_000, Some(0), Some(684));
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns();
    for p in (2..=742).step_by(2) {
        live.advance(Frame(p), &mut s);
    }
    assert_eq!(live.floor_frame(), Frame(680));
    assert!(live.key_vector(Frame(680)).is_none(), "no key at the floor: {:?}", live.ring_frames());
    s.add(late.expect("held back"));
    let out = live.advance(Frame(744), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k < Frame(680)), "below the floor, to a kept key: {out:?}");
    let (mut oracle, mut all, _) = small_pit(800, 16, 10_000, None, None);
    oracle.advance(Frame(744), &mut all);
    assert_eq!(live.grid_root(Frame(744)), oracle.grid_root(Frame(744)));
    assert_eq!(live.faults(), 0);
}

/// M2 F6 E (@api-eng's row 5 at 180 s: A counted 1499 re-runs with no base while h stayed at 599): with h held at 599
/// by a member whose entries stamped from 600 on are held back, the floor moves on by time and the kept states follow
/// the production policy (one per 10 s). When the held entries arrive, 40 s of them, below the floor, one re-run
/// starts from a base at or below 600, swaps in, and the live line is a replica's that held them all along.
#[test]
fn a_long_held_lane_arriving_below_the_floor_is_re_run_from_the_held_horizon() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
    let (live, mut s, _) = small_pit(3200, 600, 36_000, Some(599), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(15);
    let m3 = keys().key(3);
    let mut held = Vec::new();
    for (_, es) in s.entries.range_mut(Frame(600)..Frame(3000)) {
        held.extend(es.iter().filter(|e| e.entry.author == m3).cloned());
        es.retain(|e| e.entry.author != m3);
    }
    assert!(held.len() > 50, "{}", held.len());
    let mut present = 0;
    while present < 3060 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.floor_frame(), Frame(3000));
    for e in held {
        s.add(e);
    }
    while live.reruns().swaps == 0 && present < 6000 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    eprintln!("MEASURED held lane: {counts:?} at {present}");
    assert_eq!((counts.no_base, counts.failed, counts.swaps), (0, 0, 1), "{counts:?}");
    assert!(live.last_rerun().is_some_and(|d| d.base <= Frame(600)), "{:?}", live.last_rerun());
    present += 2;
    live.advance(Frame(present), &mut s);
    let (mut oracle, mut all, _) = small_pit(3200, 600, 36_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector());
    assert_eq!(live.faults(), 0);
}

/// While a player can't be heard, nothing settles, and what they did meanwhile may still come. So a state from before that
/// stays however long it takes, past the kept states' window and their byte cap, and the others thin out as they age. Here one
/// goes silent at 1200, 20 s in, for 80 s with a window of 20 s or room for no state at all. What they did then is worked in
/// from a state of the 20 s before it, not from the start. Red with the window or the cap applied to that state too.
#[test]
fn however_long_nothing_settles_a_state_from_before_stays() {
    let (silent, back) = (1_200, 6_000);
    for (window, bytes) in [(1_200, usize::MAX), (36_000, 0)] {
        PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
        PIT_KEPT_BYTES.with(|c| c.set(bytes));
        let (live, mut s, _) = small_pit(9_000, 120, window, Some(0), None);
        PIT_ON_LOOP_CAP.with(|c| c.set(None));
        PIT_KEPT_BYTES.with(|c| c.set(usize::MAX));
        let mut live = live.with_reruns().with_swaps(15);
        let m3 = keys().key(3);
        let mut held = Vec::new();
        for (_, es) in s.entries.range_mut(Frame(silent)..Frame(back)) {
            held.extend(es.iter().filter(|e| e.entry.author == m3).cloned());
            es.retain(|e| e.entry.author != m3);
        }
        let mut present = 0;
        while present < back {
            present += 2;
            s.horizon = Some(Frame(present.saturating_sub(100).min(silent - 1)));
            live.advance(Frame(present), &mut s);
        }
        let (kept, derived) = (live.ring_frames(), live.derived_states());
        let before = |f: &&Frame| (silent - 600..silent).contains(&f.0);
        assert!(kept.iter().chain(&derived).any(|f| before(&f)), "{kept:?}, {derived:?}");
        assert!(kept.len() < 40, "two for each doubling of the age, not one a frame: {kept:?}");
        held.into_iter().for_each(|e| s.add(e));
        while live.reruns().swaps == 0 && present < 9_000 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let counts = live.reruns();
        assert_eq!((counts.no_base, counts.failed, counts.swaps), (0, 0, 1), "{counts:?}");
        let base = live.last_rerun().expect("one").base;
        assert!(before(&&base), "from {base:?}");
        // A swap leaves the live line at its own frame, and the next advance steps on from there.
        present += 2;
        live.advance(Frame(present), &mut s);
        let (mut oracle, mut all, _) = small_pit(9_000, 120, 36_000, None, None);
        oracle.advance(Frame(present), &mut all);
        assert_eq!(live.vector(), oracle.vector());
        assert_eq!(live.grid_root(Frame(present / K * K)), oracle.grid_root(Frame(present / K * K)));
        assert_eq!(live.faults(), 0);
    }
}

/// M2 F6 E, @engine-architect's two counterparts of the D5 rows (no final cut ends a re-run now), for a member with no
/// history left: its source has nothing below 100 any more (no disk log, a time cap past it). A push stamped at 60
/// then arrives below the floor (W = 12):
/// 1. it is never silently missing: its re-run can't start, and that is counted (`no_base`) with a fault;
/// 2. nothing waits for it: the re-runs are idle within a bounded number of advances and the live line steps on to
///    the present;
/// 3. what this machine signs from then on is pinned: its roots at signature frames past the push are those of the
///    line without it, never the full replica's, so its pairs show Desynced, the true state, until an import by
///    signed frame repairs it.
#[test]
fn a_late_push_whose_re_run_cannot_start_is_counted_and_nothing_waits_for_it() {
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), 48);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    let mut present = 0;
    while present < 172 {
        present += 2;
        live.advance(Frame(present), &mut s);
        let _ = live.sig_points_due(None, 64, &s);
    }
    let faults = live.faults();
    s.gone = Frame(100);
    s.add(late.expect("held back"));
    let start = present;
    let mut signed = BTreeMap::new();
    while present < 360 {
        present += 2;
        live.advance(Frame(present), &mut s);
        signed.extend(live.sig_points_due(None, 64, &s).into_iter().map(|q| (q.frame, q.root)));
    }
    let counts = live.reruns();
    assert_eq!((counts.no_base, counts.swaps), (1, 0), "counted, never swapped: {counts:?}");
    assert_eq!(live.faults(), faults + 1, "the lost change is a fault, counted once");
    assert!(live.rerun_idle(), "nothing waits for it ({} advances on)", (present - start) / 2);
    assert_eq!(live.frame(), Frame(present), "the live line steps on");
    let (mut full, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, 48);
    full.advance(Frame(present), &mut all);
    assert!(!signed.is_empty(), "it goes on signing");
    for (f, root) in &signed {
        assert!(*f > Frame(60), "{f:?}");
        assert_ne!(full.grid_root(*f), Some(*root), "the line without the push at {f:?}: Desynced, not a wrong match");
    }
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
    let _by_id = by_id();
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
    let _by_id = by_id();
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
    let _by_id = by_id();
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
    let _by_id = by_id();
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
    // M2 F6 E: K is a kept state's frame, a ring key's (derived), which is a grid frame only by chance; where it is
    // one, the live history's root record there stays (under the vote K was always a kept cut's grid frame).
    if k.0.is_multiple_of(K) {
        assert_eq!(live.root_log_has(k), Some(true), "the live record at the swapped job's base K stays");
    }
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
    // M2 F6 E: the base is a derived state, whose key may be whole (no kept cut's grouped image): then the dry run is
    // whole for that alone, never for the log.
    assert!(
        !matches!(d.b, Decided::Whole(r) if r != "no_grouped_key_at_k"),
        "the live log covers the second job's base: {d:?}"
    );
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
    use pe_world::components::{Collider, shape_kind};
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    fn row<T: pe_sim::Component>(v: T) -> Row {
        Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
    }
    let keys = keys();
    let rows = vec![
        row(pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([5.0, 1.0, 5.0])).expect("in range"))),
        row(RigidBody { kind: body_kind::STATIC, friction: 0.6, ..RigidBody::STATIC_DEFAULT }),
        row(Collider {
            kind: shape_kind::BOX,
            density: 500.0,
            own_density: 1,
            size: [0.2, 0.2, 0.2],
            ..Collider::default()
        }),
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
    let _by_id = by_id();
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
    let _by_id = by_id();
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
    use pe_world::components::{Collider, shape_kind};
    let keys = keys();
    let session = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 2 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: [0.0; 3],
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
    let mut balls: Vec<ObjectId> =
        world.store().iter::<RigidBody>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    balls.sort();
    let [a, b] = balls[..] else { panic!("two balls: {balls:?}") };
    for (id, x, z) in [(a, 0.0, -0.8), (b, 0.65, 0.0)] {
        // The pit's balls are its root's children, placed in its frame (the root sits at the origin).
        world.insert(id, pe_sim::Transform::local([x, 0.5, z])).expect("a transform");
        let shape = Collider {
            kind: shape_kind::SPHERE,
            density: 1.0,
            own_density: 1,
            size: [0.3, 0.0, 0.0],
            ..Collider::default()
        };
        world.insert(id, shape).expect("a shape");
    }
    // The masked job is compared with a whole one, and only by id has it a root.
    world.go_by_cell(false);
    let push = Input::Push { object: a, impulse: [0.0, 0.0, 0.2], at: None };
    let late = EntryBuilder::on_line(&keys, 0, LINE).next(Class::Input, Frame(held), Bytes::from(push.encode()));
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
    let _by_id = by_id();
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

/// A masked job's root can't go by cell, so a replica with both is refused as it is made, instead of every job running
/// whole without a word.
#[test]
#[should_panic(expected = "masked jobs have no root by cell")]
fn masked_jobs_and_a_root_by_cell_are_refused_together() {
    let config = |masked| {
        let mut c = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        c.masked_jobs = masked;
        c
    };
    let mut world = pe_world::World::new(1, BlobStore::default());
    world.go_by_cell(false);
    ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config(true)).expect("by id");
    world.go_by_cell(true);
    ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config(false)).expect("not masked");
    let _ = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config(true));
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
    let _by_id = by_id();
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
    let _by_id = by_id();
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
    // Steps 3 and 4, M2 F6 E: the live root above T is the oracle's, and T goes once the time floor passes it with no
    // job left (the swap's line released; under the vote a final cut at or above T did it).
    let above = Frame(t.0 + 8);
    live.advance(Frame(above.0 + 2), &mut s);
    assert_eq!(live.grid_root(above), oracle.grid_root(above), "the live root above T");
    live.set_on_loop_cap(12);
    let mut present = above.0 + 2;
    while live.rerun_floor().is_some() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.rerun_floor(), None, "T released once the floor passed it");
    assert!(live.floor_frame() > t);
    oracle.advance(Frame(present + 2), &mut all);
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
    present += 2;
    for _ in 0..200 {
        if live.frame() >= Frame(present) {
            break;
        }
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.vector(), &vector_below(&s, present), "the live line holds every push");
    // M2 F6 E: the live roots from 64 to past T are the oracle's (under the vote, cuts there went final at them).
    oracle.advance(Frame(present), &mut all);
    for g in (64..=t.0 + 3 * K).step_by(K as usize).map(Frame) {
        assert_eq!(live.grid_root(g), oracle.grid_root(g), "the root at {g:?} (T {t:?})");
    }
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
    assert!(live.import_signed(c.at.frame, import.target_root, import, &s).is_ok(), "the import");
    assert_eq!(live.rerun_floor(), None, "the re-run ended");
    let pins = live.pinned_frames();
    assert!(!pins.contains(&t2) && !pins.contains(&t1), "T unpinned with the re-run: {pins:?}");
}

/// The donor's whole state at `cut`, as rung 2 fetches it (peworld.rs's `full_import`): no object is created or
/// removed in the pit.
fn full_import(donor: &mut ReplicaImpl<PeWorld>, s: &mut Source, cut: &Cut) -> CutImport {
    // M2 F6 E (F5): the donor holds its newest state at or below the frame (`hold_at`); the import goes by that
    // signed frame (`import.cut.at.frame`).
    let (frame, root, heads) = donor.hold_at(cut.at.frame, s).expect("the donor's state");
    let cut = &Cut { at: CutRef { frame, ..cut.at }, heads };
    let tree = donor.tree(&root).expect("held");
    let records = tree.export(&pe_seams::all_keys(&*tree).expect("whole"));
    CutImport {
        blobs: vec![],
        cut: cut.clone(),
        target_root: root,
        records,
        absent: Vec::new(),
        physics: donor.physics_image(&root),
    }
}

/// (Isolation Invariance, step 18) A signed world is put together and checked beside the driver's thread, for a player who
/// joins and for a slow one who jumps ahead while playing: the driver is told `Pending`, its line steps on meanwhile, and
/// the call that takes the world over goes over none of it. Afterwards it is the replica that built it on this thread. Red
/// when the driver's thread builds it: `Pending` is never answered, and that call goes over the world several times.
#[test]
fn an_imported_world_is_made_beside_the_driver_s_thread_and_only_taken_over_on_it() {
    let (mut donor, mut d, _) = small_pit_signing(400, 16, 10_000, None, None, K);
    donor.advance(Frame(100), &mut d);
    let c = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &c);
    let (e, root) = (import.cut.at.frame, import.target_root);
    let slow = || {
        let (live, mut s, _) = small_pit_signing(400, 16, 10_000, Some(0), None, K);
        let mut live = live.with_threaded_reruns(None);
        live.advance(Frame(40), &mut s);
        (live, s)
    };
    let (mut here, mut s) = slow();
    assert_eq!(ReplicaImpl::import_signed(&mut here, e, root, import.clone(), &s), Ok(root), "on this thread");
    let (mut live, mut t) = slow();
    let (mut present, mut waited, mut walks) = (40, 0, 0);
    let nothing = pe_seams::Replica::import_again(&mut live, e, root, &mut t);
    assert_eq!(nothing, Err(pe_seams::ImportError::NotKept), "none is under way");
    let mut given = Some(import.clone());
    let got = loop {
        let before = pe_physics::count::whole_walks();
        // The import is given once, and after that only asked for.
        let got = match given.take() {
            Some(import) => pe_seams::Replica::import_signed(&mut live, e, root, import, &mut t),
            None => pe_seams::Replica::import_again(&mut live, e, root, &mut t),
        };
        walks = walks.max(pe_physics::count::whole_walks() - before);
        if got != Err(pe_seams::ImportError::Pending) {
            break got;
        }
        waited += 1;
        assert!(waited < 20_000, "the world is never ready");
        if present < 90 {
            present += 2;
            live.advance(Frame(present), &mut t);
            assert_eq!(live.frame(), Frame(present), "its own line steps on");
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(got, Ok(root));
    assert!(waited > 0, "the driver doesn't wait for it");
    if !cfg!(debug_assertions) {
        assert_eq!(walks, 0, "passes over the whole world on this thread");
    }
    assert_eq!((live.frame(), live.floor_frame()), (here.frame(), here.floor_frame()));
    let again = pe_seams::Replica::import_signed(&mut live, e, root, import.clone(), &mut t);
    assert_eq!(again, Ok(root), "the same import again");
    for f in (e.0 + 2..=200).step_by(2) {
        live.advance(Frame(f), &mut t);
        here.advance(Frame(f), &mut s);
    }
    donor.advance(Frame(200), &mut d);
    for f in (e.0..=200).step_by(K as usize).map(Frame) {
        assert_eq!(live.grid_root(f), donor.grid_root(f), "as the donor at {f:?}");
        assert_eq!(live.grid_root(f), here.grid_root(f), "as the one made on this thread at {f:?}");
    }
    assert_eq!((live.faults(), here.faults()), (0, 0));
    // A world that isn't the signed one is refused, and nothing changes.
    let mut wrong = root;
    wrong.0[0] ^= 1;
    let (mut live, mut t) = slow();
    let at = live.grid_root(Frame(40));
    let refused = loop {
        match pe_seams::Replica::import_signed(&mut live, e, wrong, import.clone(), &mut t) {
            Err(pe_seams::ImportError::Pending) => std::thread::sleep(Duration::from_millis(1)),
            other => break other,
        }
    };
    let told = matches!(&refused, Err(pe_seams::ImportError::RootMismatch { got }) if *got == root)
        || matches!(&refused, Err(pe_seams::ImportError::BadProof(_)));
    assert!(told, "{refused:?}");
    assert_eq!((live.frame(), live.grid_root(Frame(40))), (Frame(40), at), "its own line stands");
}

/// P4 C3: a swap whose installed state doesn't have the copy's root is refused. The backup goes back, so the live line
/// is the one without the late push, unchanged; one fault is counted, and no new job starts (it would repeat it). The
/// frames holding the push are the live line's again (@engine-architect's M1): its root there isn't the others', and
/// (M2 F6 E) the repair's import of their state at a signed frame takes this replica's history past it.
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
    // M1, M2 F6 E: the repair imports the others' state at a signed frame holding the push.
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let c = cut_at(&s, 5000, 168);
    let import = full_import(&mut oracle, &mut all, &c);
    let (f, theirs) = (import.cut.at.frame.0, import.target_root);
    assert!(f > 60, "a frame holding the push: {f}");
    assert_ne!(live.grid_root(Frame(f)), Some(theirs), "mine lacks the push");
    assert_eq!(live.import_signed(Frame(f), theirs, import, &s), Ok(theirs), "the repair");
    assert_eq!(live.floor_frame(), Frame(f));
    present += 8;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the others' line from there, at {next}");
}

/// `f` with every pit built inside it rooting only its signature frames ([`PIT_SKIP_UNSIGNED`]).
fn with_unsigned_skipped<T>(f: impl FnOnce() -> T) -> T {
    PIT_SKIP_UNSIGNED.with(|c| c.set(true));
    let out = f();
    PIT_SKIP_UNSIGNED.with(|c| c.set(false));
    out
}

/// (12-21 points 12 and 14; `ReplicaConfig::skip_unsigned_roots`) A session's live line takes a root only at its
/// signature frames, though it steps every cut frame, and it signs what a line that roots every cut signs: the same
/// frames, digests and roots, across an ordinary rollback (the push at 60 arrives at 74) and a re-run's swap (the
/// second run's push arrives below the floor, at 64 by then), and ends in the same state. The re-run starts at the cut
/// at 56, not at the nearer key at 60, which holds no cut's rows. Red with the skip off: a root at every cut frame.
#[test]
fn a_line_rooting_only_its_signature_frames_signs_what_one_rooting_every_cut_signs() {
    const SIG: u64 = 5 * K;
    const TO: u64 = 16 * SIG;
    // What a run signed, the cut frames it rooted when it first passed them, and its state at the end.
    let run = |cap: u64| {
        PIT_ON_LOOP_CAP.with(|c| c.set(Some(cap)));
        let (live, mut s, held) = small_pit_signing(TO, 16, 10_000, Some(0), Some(60), SIG);
        PIT_ON_LOOP_CAP.with(|c| c.set(None));
        let mut live = live.with_reruns().with_swaps(15);
        let (mut signed, mut rooted, mut held) = (BTreeMap::new(), BTreeSet::new(), held);
        for f in 1..=TO {
            if f == 74 {
                s.add(held.take().expect("held back"));
            }
            live.advance(Frame(f), &mut s);
            if f % K == 0 && live.live_root(Frame(f)).is_some() {
                rooted.insert(f);
            }
            for q in pe_seams::Replica::sig_points_due(&mut live, None, 64, &s) {
                signed.insert(q.frame, (q.digest, q.root));
            }
        }
        let end =
            (live.physics().physics_hash().expect("a hash"), live.live_root(Frame(TO)).expect("a signature frame"));
        (signed, rooted, end, live.reruns().swaps, live.faults(), live.last_rerun().map(|r| r.base))
    };
    for (cap, swaps) in [(60, 0), (K, 1)] {
        let every = run(cap);
        let only = with_unsigned_skipped(|| run(cap));
        assert_eq!((every.3, only.3), (swaps, swaps), "cap {cap}: the push came in by a rollback, or by a swap");
        assert_eq!(every.1, (K..=TO).step_by(K as usize).collect::<BTreeSet<u64>>(), "cap {cap}: a root at every cut");
        assert_eq!(only.1, (SIG..=TO).step_by(SIG as usize).collect::<BTreeSet<u64>>(), "cap {cap}: the signed ones");
        assert!(only.0.len() > 10, "cap {cap}: {} frames signed", only.0.len());
        assert_eq!(only.0, every.0, "cap {cap}: the same frames, digests and roots signed");
        assert_eq!(only.2, every.2, "cap {cap}: the same state at the end");
        assert_eq!((every.4, only.4), (0, 0), "cap {cap}: no fault");
        if swaps == 1 {
            assert_eq!((every.5, only.5), (Some(Frame(60)), Some(Frame(56))), "the re-runs' bases");
        }
    }
}

/// ([`ReplicaImpl::with_sig_thread`]) A line whose signature frames' roots are taken off the step, from the state kept
/// there, signs what one that takes them in the step signs: the same frames, digests and roots, across an ordinary
/// rollback and a re-run's swap, and ends in the same state. Its step takes no root at all, and the check finds no
/// difference. Taken where the job starts, and on a thread. Red with the state of the cut before given to the job.
#[test]
fn a_line_whose_signature_roots_are_taken_off_the_step_signs_what_the_step_signs() {
    const SIG: u64 = 5 * K;
    const TO: u64 = 16 * SIG;
    type Wire = fn(ReplicaImpl<PeWorld>) -> ReplicaImpl<PeWorld>;
    let run = |cap: u64, wire: Wire| {
        PIT_ON_LOOP_CAP.with(|c| c.set(Some(cap)));
        let (live, mut s, held) = with_unsigned_skipped(|| small_pit_signing(TO, 16, 10_000, Some(0), Some(60), SIG));
        PIT_ON_LOOP_CAP.with(|c| c.set(None));
        let mut live = wire(live.with_reruns().with_swaps(15));
        let (mut signed, mut rooted, mut held) = (BTreeMap::new(), BTreeSet::new(), held);
        for f in 1..=TO {
            if f == 74 {
                s.add(held.take().expect("held back"));
            }
            let rolled = live.advance(Frame(f), &mut s).rolled_back_to.is_some();
            assert!(!rolled || f >= 74, "the late push is the only change");
            live.finish_sig_roots();
            if f % K == 0 && live.live_root(Frame(f)).is_some() {
                rooted.insert(f);
            }
            for q in pe_seams::Replica::sig_points_due(&mut live, None, 64, &s) {
                signed.insert(q.frame, (f, q.digest, q.root));
            }
        }
        let end =
            (live.physics().physics_hash().expect("a hash"), live.grid_root(Frame(TO)).expect("its state is kept"));
        (signed, rooted, end, (live.reruns().swaps, live.faults()), live.sig_counts())
    };
    for (cap, swaps, by_cell) in [(60, 0, false), (K, 1, false), (60, 0, true), (K, 1, true)] {
        PIT_BY_CELL.with(|c| c.set(by_cell));
        let step = run(cap, |r| r);
        assert!(step.0.len() > 10 && !step.1.is_empty(), "cap {cap}: {} frames signed", step.0.len());
        let inline: Wire = |r| r.with_sig_check(true).with_sig_thread_inline();
        let thread: Wire = |r| r.with_sig_check(true).with_sig_thread(None);
        for (how, wire) in [("inline", inline), ("on a thread", thread)] {
            let off = run(cap, wire);
            assert_eq!(off.0, step.0, "cap {cap}, {how}: signed at the same ticks, with the same digests and roots");
            assert_eq!(off.1, BTreeSet::new(), "cap {cap}, {how}: the step takes no root");
            assert_eq!(off.2, step.2, "cap {cap}, {how}: the same state at the end");
            assert_eq!((off.3, step.3), ((swaps, 0), (swaps, 0)), "cap {cap}, {how}: swaps and faults");
            let counts = off.4;
            assert!(counts.checked > 10 && counts.check_failed == 0 && counts.dropped == 0, "{how}: {counts:?}");
        }
        PIT_BY_CELL.with(|c| c.set(true));
    }
}

/// (The bundle-only diff) A history job's base at a signature frame is known on a line whose signature roots are taken
/// off the step: the live line rolls back over the base after the pin, steps through it again without its rows, and the
/// compare writes them. Red when it compares the state as it was saved, with an older cut's rows: balls are named.
#[test]
fn a_take_s_diff_is_known_at_a_signature_frame_whose_root_is_taken_off_the_step() {
    let (diff, counts) = with_unsigned_skipped(|| {
        PIT_SIG_INLINE.with(|c| c.set(true));
        let out = history_take_diff(true, true);
        PIT_SIG_INLINE.with(|c| c.set(false));
        out
    });
    let (want, _) = history_take_diff(true, true);
    assert_eq!(diff, want, "{counts:?}");
    assert_eq!((counts.diff_pins, counts.diff_pins_known, counts.diff_unknown), (1, 1, 0), "{counts:?}");
}

/// (`ReplicaConfig::skip_unsigned_roots`, @design-reviewer's High) The settled state (who may join, the API's settled
/// reads), a donor's hold and a fork's start stay as near as on a line that roots every cut, though this line's only
/// fresh rows are a signature frame's, 240 frames apart: at most a cut interval older. The settled frame is 14 frames
/// back, where the ring keeps every keyframe, then stands until it is 60 back, where the ring has thinned them. The held
/// state's root and the fork's roots are a replica's that roots every cut. Red when only keys with fresh rows count: the
/// settled state is the last signature frame's.
#[test]
fn a_line_rooting_only_signature_frames_settles_holds_and_forks_as_near() {
    const SIG: u64 = 30 * K;
    const TO: u64 = 700;
    let (mut oracle, mut all, _) = small_pit_signing(TO, 16, 10_000, None, None, SIG);
    oracle.advance(Frame(TO), &mut all);
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    // Per present: the settled state's frame, and a hold's frame and root 60 frames back.
    let mut run = || {
        PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
        // A derived state every 600 frames, as in a session: the ring alone keeps states this near.
        let (live, mut s, _) = small_pit_signing(TO, 600, 10_000, Some(0), None, SIG);
        PIT_ON_LOOP_CAP.with(|c| c.set(None));
        let mut live = live.with_reruns().with_swaps(8);
        let mut out = Vec::new();
        for f in (2..=600u64).step_by(2) {
            s.horizon = Some(Frame(f.saturating_sub(14).min(386.max(f.saturating_sub(60)))));
            live.advance(Frame(f), &mut s);
            if f < 200 || f % 50 != 0 {
                continue;
            }
            let (settled, _) = live.agreed_state().expect("a settled state");
            let (g, root, _) = live.hold_at(Frame(f - 60), &s).expect("a held state");
            // Off the cut grid (a line that roots every cut may hold there) the oracle has no root to compare.
            if g.0.is_multiple_of(K) {
                assert_eq!(Some(root), oracle.grid_root(g), "the held root at {g:?}, present {f}");
            }
            let mut fork = live.fork_at_agreed(config.clone(), &s).expect("a fork");
            assert_eq!((fork.frame(), fork.faults()), (settled, 0));
            fork.advance(Frame(f + 40), &mut s);
            for c in (settled.0.div_ceil(K) * K..=f + 40).step_by(K as usize).map(Frame) {
                assert_eq!(fork.grid_root(c), oracle.grid_root(c), "the fork's root at {c:?}, from {settled:?}");
            }
            out.push((f, settled, g));
        }
        assert_eq!(live.faults(), 0);
        out
    };
    let every = run();
    let only = with_unsigned_skipped(&mut run);
    assert!(every.len() > 5 && only.iter().all(|(_, _, g)| g.0.is_multiple_of(K)), "{every:?}, {only:?}");
    for ((f, settled, g), (_, near, held)) in every.iter().zip(&only) {
        assert!(
            near.0 + K >= settled.0 && held.0 + K >= g.0,
            "at {f}: {near:?} and {held:?}, of {settled:?} and {g:?}"
        );
    }
}

/// (`ReplicaConfig::skip_unsigned_roots`) A recheck alone still sees that my line is wrong when only its root at T can
/// tell, and takes that root beside the game's thread. The pushed pit signs at 160 and 320; my line stepped one chain's pushes from 168 on, which the source then
/// drops, so the copy agrees with it at 160, the one signed frame passed, and differs from 168 up. My line took no root
/// at T, so the recheck takes it from my keyframe there. Red when it compares only the root taken: `Twin`, no change.
/// Red too when the swap doesn't wait for it: a root is taken on this thread.
#[test]
fn a_recheck_compares_the_root_at_its_swap_though_the_line_took_none_there() {
    let dropped = |s: &mut Source| {
        let chain = s.entries.range(Frame(168)..).next().expect("a push above 168").1[0].entry.chain;
        for es in s.entries.range_mut(Frame(168)..).map(|(_, es)| es) {
            es.retain(|e| e.entry.chain != chain);
        }
    };
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(12)));
    let (live, mut s, _) = with_unsigned_skipped(|| small_pit_signing(400, 16, 10_000, Some(0), None, 160));
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(8);
    let mut present = 0;
    while present < 204 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    dropped(&mut s);
    live.recheck(Frame(160), &s).expect("a base at or below 160");
    while pe_seams::Replica::rerun_status(&live).recheck.is_some_and(|r| !r.done) && present < 300 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let r = pe_seams::Replica::rerun_status(&live).recheck.expect("the recheck");
    assert!(r.done && r.changed && !r.failed, "my state from 168 up was wrong: {r:?}, {:?}", live.reruns());
    let t = live.rerun_floor().expect("its swap");
    assert!(t > Frame(160) && t < Frame(320), "T passes no other signature frame: {t:?}");
    assert_eq!(live.reruns().key_roots, 0, "no root of the whole world on this thread");
}

/// (`ReplicaConfig::skip_unsigned_roots`) A take's diff still names what differs, though the line rooted no cut near the
/// image's frame, so its keyframe there holds an older cut's rows: the compare writes that keyframe's own, beside the
/// game's thread. An image equal to my state differs in nothing, and one holding a push I lacked says the sets differ.
/// Red without those rows: balls are named.
#[test]
fn a_take_s_diff_is_known_though_the_line_roots_only_signature_frames() {
    let (same, counts) = with_unsigned_skipped(|| history_take_diff_signing(false, false, 100 * K));
    assert_eq!(same, pe_seams::DiffAt::Leaves(Vec::new()), "{counts:?}");
    assert_eq!((counts.diff_pins, counts.diff_pins_known, counts.diff_unknown), (1, 1, 0), "{counts:?}");
    let (lacked, _) = with_unsigned_skipped(|| history_take_diff_signing(true, false, 100 * K));
    assert_eq!(lacked, pe_seams::DiffAt::SetsDiffer);
}

/// (S2 v1.35, the bundle-only diff) A take fetched as history, its image at g (the others' state with the push at 60),
/// on a pit signing at every cut. This member's live line lacks the push (`late`: held back, then given with no change
/// report, so it never rolls back for it) or holds it. Its state at g is pinned at the pull's start
/// (`keep_diff_base`), while its line is a few frames past g; before the job swaps in, the diff isn't taken
/// (`NotYet`); at the swap the replica compares the pinned state with the job's base. `restep`: the push arrives
/// after the pin, with its change report, so the live line rolls back and steps through g again before the image
/// comes, and the pin follows it. Returns the answer, and the replica's re-run counts.
fn history_take_diff(late: bool, restep: bool) -> (pe_seams::DiffAt, pe_replica::rerun::RerunCounts) {
    history_take_diff_signing(late, restep, K)
}

/// [`history_take_diff`], this member's pit signing every `sig` frames.
fn history_take_diff_signing(late: bool, restep: bool, sig: u64) -> (pe_seams::DiffAt, pe_replica::rerun::RerunCounts) {
    let (live, mut s, held) = small_pit_signing(400, 16, 10_000, Some(0), late.then_some(60), sig);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 76, (!restep).then_some(0), None);
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, K);
    oracle.advance(Frame(160), &mut all);
    let c72 = cut_at(&all, 5000, 72);
    let import = full_import(&mut oracle, &mut all, &c72);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert!(g > Frame(60) && g <= Frame(76), "the image is above the push, at or below my line: {g:?}");
    assert_eq!(pe_seams::Replica::differing_at(&live, g), pe_seams::DiffAt::Gone, "no take yet");
    pe_seams::Replica::keep_diff_base(&mut live, Some(g));
    if let Some(e) = held {
        s.add(e);
    }
    s.changed = restep.then_some(Frame(60));
    let mut present = 76;
    if restep {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    s.changed = None;
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs), "the job is based");
    assert_eq!(pe_seams::Replica::differing_at(&live, g), pe_seams::DiffAt::NotYet, "not before the swap");
    while live.reruns().history_swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().history_swaps, 1, "{:?}", live.reruns());
    assert_eq!(live.reruns().key_roots, 0, "no root of the whole world on this thread");
    (pe_seams::Replica::differing_at(&live, g), live.reruns())
}

/// (The bundle-only diff) A take whose image holds an entry my state at its frame lacked: the bundle says the sets
/// differ and names no leaf (@fable-reviewer's set check), where the tree compare alone would blame the pushed balls.
/// With the push held by both, nothing differs. Red without the set check: the pushed objects named.
#[test]
fn a_take_whose_image_holds_an_entry_my_state_lacked_says_the_sets_differ() {
    let (lacked, counts) = history_take_diff(true, false);
    assert_eq!(lacked, pe_seams::DiffAt::SetsDiffer, "{counts:?}");
    assert_eq!((counts.diff_pins, counts.diff_pins_known, counts.diff_unknown), (1, 1, 0), "{counts:?}");
    let (same, _) = history_take_diff(false, false);
    assert_eq!(same, pe_seams::DiffAt::Leaves(Vec::new()), "an image equal to my own state differs in nothing");
}

/// (The bundle-only diff, @design-reviewer's re-step condition) The push my line lacked arrives after the pull's pin,
/// below g, and my line steps through g again with it: the pin takes the state as it now stands, so the swap finds my
/// state at g equal to the image's. Red when the pin keeps the state from the pull's start: the sets differ.
#[test]
fn a_late_entry_below_a_pinned_frame_re_steps_it_and_the_diff_compares_the_line_as_it_stands() {
    let (answer, counts) = history_take_diff(true, true);
    assert_eq!(answer, pe_seams::DiffAt::Leaves(Vec::new()), "the re-stepped state is the image's: {counts:?}");
}

/// (M2 A4) A history fetch: the pushed pit's push at 60 reaches this member below anything it would re-run from, so
/// its only way in is the others' image at a signed frame g below it (here the change report is taken away, as for an
/// entry below the member's base). The image becomes a re-run job's base; the job steps g up with the push and swaps
/// in near the present. The live line then ends as the never-late oracle's, with nothing below T left of the old line.
/// With `hold`, the push stamped there is kept back from the live source too, and returned. Returns the live replica
/// (after the swap), its source, the oracle and its source, g, the present, and the push held.
#[allow(clippy::type_complexity)]
fn history_fetched(
    hold: Option<u64>,
) -> (ReplicaImpl<PeWorld>, Source, ReplicaImpl<PeWorld>, Source, Frame, u64, Option<SignedEntry>) {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    let held = hold.map(|f| {
        let at = s.entries.get_mut(&Frame(f)).expect("a push there");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(f));
        }
        e
    });
    drive(&mut live, &mut s, 160, Some(0), None);
    // The old line's state at 160, held to serve: the swap lets it go.
    let (_, old, _) = live.hold_at(Frame(160), &s).expect("an old-line state");
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert!(g < Frame(60), "the image is below the push: {g:?}");
    // The live line lacks the push at 60 while its chain's later entries step: frames above it with that hole go
    // unrecorded until a swap brings it in (@vdw-physics' hole rule, 964c41387).
    let before = live.sig_counts().unrecorded;
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs), "the job is based");
    let status = |live: &ReplicaImpl<PeWorld>| pe_seams::Replica::rerun_status(live).history;
    assert!(status(&live).is_some_and(|h| h.base == g), "the history job: {:?}", status(&live));
    let mut present = 160;
    let mut checked_seen = false;
    while live.reruns().history_swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        checked_seen |= status(&live).is_some_and(|h| h.checked);
        if checked_seen {
            assert!(
                pe_seams::Replica::history_base_snapshot(&live).is_some_and(|(f, _)| f == g) || status(&live).is_none()
            );
        }
    }
    let counts = live.reruns();
    assert_eq!(
        (counts.history_started, counts.history_swaps, counts.history_mismatches, counts.history_failed),
        (1, 1, 0, 0),
        "{counts:?}"
    );
    assert!(checked_seen, "the check was seen before the swap");
    assert_eq!(status(&live), None, "no history job after its swap");
    assert!(pe_seams::Replica::tree(&live, &old).is_none(), "no held state of the old line after the swap");
    // The copy's signature records at the frames it passed (120 among them) build on the image's heads, the new
    // history's base: every one recorded.
    assert_eq!(live.sig_counts().unrecorded, before, "{:?}", live.sig_counts());
    (live, s, oracle, all, g, present, held)
}

/// (S2 v1.38; M3 A8 1f, @diverge-eng's High) A history job reads up from its image, below the tail the source was told:
/// the source hears that lower frame while the job runs, and that nothing reads any more once it has swapped in. Red
/// when only the tail is told.
#[test]
fn a_history_job_says_what_it_reads_below_the_tail() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.horizon = Some(Frame(150));
    live.advance(Frame(162), &mut s);
    assert_eq!(s.rerun_reads, None, "no re-run");
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    let tail = s.tail.expect("told");
    assert!(g < tail, "the row needs the tail above the image: {tail:?}, {g:?}");
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs), "the job is based");
    let (mut present, mut told) = (162, Vec::new());
    while live.reruns().history_swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        told.extend(s.rerun_reads);
    }
    assert_eq!(live.reruns().history_swaps, 1, "{:?}", live.reruns());
    assert!(told.first().is_some_and(|f| *f >= g && *f < tail), "told {told:?}, the image at {g:?}, the tail {tail:?}");
    live.advance(Frame(present + 2), &mut s);
    assert_eq!(s.rerun_reads, None, "the job is done");
}

#[test]
fn a_history_fetch_s_image_is_a_re_run_base_and_its_swap_ends_on_the_oracle_s_line() {
    let (mut live, mut s, mut oracle, mut all, _, mut present, _) = history_fetched(None);
    let faults = live.faults();
    present += 16;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
    // The same heads: the live vector is based on the image's root (its counts start at g), the oracle's from the start.
    let heads = |v: &Vector| v.chains().map(|(c, m)| (*c, m.seq, m.entry)).collect::<Vec<_>>();
    assert_eq!(heads(live.vector()), heads(oracle.vector()));
    assert_eq!(live.faults(), faults);
}

/// (M2 A4, @api-eng's e2e run) A history job whose first frames the source doesn't hold yet (agreement still fetching
/// below the member's old base after its re-base, the source's kept start at or below them) waits for them, with no
/// fault and no failure, and swaps in once they come: the live line ends on the oracle's.
#[test]
fn a_history_job_waits_for_frames_the_source_is_still_fetching() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
    // Nothing below 120 is there yet, though the source keeps from g on.
    s.gone = Frame(120);
    let faults = live.faults();
    let mut present = 160;
    for _ in 0..30 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().history_failed, 0, "{:?}", live.reruns());
    assert!(pe_seams::Replica::rerun_status(&live).history.is_some(), "the job waits");
    s.gone = Frame(0);
    while live.reruns().history_swaps == 0 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!((live.reruns().history_swaps, live.faults()), (1, faults), "{:?}", live.reruns());
    present += 16;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
}

/// (M2 A4, @world-chunks) A history job's gap frames at or above the source's h aren't complete yet (agreement relinking
/// below the member's old base after its re-base): the job waits on them, no fault, and doesn't swap while h stays
/// low; once h climbs past the gap it goes on and swaps in on the oracle's line.
#[test]
fn a_history_job_waits_on_h_inside_the_gap() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    // The member's old base, 160: the gap is [g, 160).
    s.kept = Frame(160);
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
    // The re-base: kept from g, h low while the gap relinks.
    s.kept = g;
    s.horizon = Some(g);
    let faults = live.faults();
    let mut present = 160;
    for _ in 0..30 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.history_swaps, counts.history_failed), (0, 0), "it waits while h is low: {counts:?}");
    s.horizon = Some(Frame(160));
    while live.reruns().history_swaps == 0 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!((live.reruns().history_swaps, live.faults()), (1, faults), "{:?}", live.reruns());
    present += 16;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
}

/// A history job based at 48 with the member's old base at 160 and h at `h`: this member, its source, the present, and the
/// fault count.
fn in_a_gap(h: u64) -> (ReplicaImpl<PeWorld>, Source, u64, u64) {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    s.kept = Frame(160);
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
    s.horizon = Some(Frame(h));
    let faults = live.faults();
    (live, s, 160, faults)
}

/// Seen in a session: a player that hadn't settled for longer than its memory reaches back took a world. Agreement starts
/// again from that only once it is live, so h stood below the source's kept start, the job waited for h at each frame
/// above it, 30 s a frame, and nothing settled any more. A world taken waits for no h: it goes live at once, on the oracle's
/// line. Red with the job not told so.
#[test]
fn a_world_taken_is_not_held_up_by_an_h_that_waits_for_it() {
    let (mut live, mut s, mut present, faults) = in_a_gap(100);
    pe_seams::Replica::history_is_taken(&mut live);
    while live.reruns().history_swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!((live.reruns().history_swaps, live.faults()), (1, faults), "at {present}: {:?}", live.reruns());
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    present += 16;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
}

/// A gap that fills slowly is waited for as long as h moves, whatever the time in all; one nobody fills any more is waited for
/// 30 s once, not at each of its frames. Red with the wait never starting again as h moves: frames above h are read too
/// early. Red with it starting again at each frame: the job never gets through.
#[test]
fn a_history_job_waits_for_a_gap_once_and_as_long_as_h_moves() {
    let (mut live, mut s, mut present, faults) = in_a_gap(50);
    let hz = u64::from(pe_seams::SimRate::DEFAULT.hz());
    let copy = |live: &ReplicaImpl<PeWorld>, present: u64| {
        let job = pe_seams::Replica::rerun_status(live).job.expect("the job runs");
        present - job.gap
    };
    for h in [50, 60, 70] {
        s.horizon = Some(Frame(h));
        for _ in 0..10 * hz {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert!(copy(&live, present) <= h, "h at {h}, the copy at {}", copy(&live, present));
    }
    let from = present;
    while live.reruns().history_swaps == 0 && present < from + 60 * hz {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let took = (present - from) / hz;
    assert_eq!((live.reruns().history_swaps, live.faults()), (1, faults), "after {took} s: {:?}", live.reruns());
}

/// (M2 A4, @engine-architect's condition 4) A change below g reported while a history job runs: the job can't take it
/// (its base is g) and the new history holds no state below g. It is never silent, and no loss either: what the image
/// lacks of it is noted, and the rest is in the image. Red before: a re-run with no base after the swap, counted as a
/// fault and kept as lost, so the player took a second world for nothing.
fn a_change_below_a_history_job_s_base(image_has_it: bool) {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    // A push at 30, below g, kept back from the start.
    let below = {
        let at = s.entries.get_mut(&Frame(30)).expect("a push at 30");
        let e = at.remove(0);
        if at.is_empty() {
            s.entries.remove(&Frame(30));
        }
        e
    };
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    s.changed = None;
    // The donor's image from its young ring, at 48: between 30 and the push at 60 (its kept states further back are
    // sparse today, @vdw-physics' `hold_at` item).
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    if !image_has_it {
        // Nor any later one of that chain below 48.
        for es in all.entries.range_mut(Frame(30)..Frame(48)).map(|(_, es)| es) {
            es.retain(|e| e.entry.chain != below.entry.chain);
        }
    }
    oracle.advance(Frame(56), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert!(g > Frame(30), "{g:?}");
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
    s.add(below);
    s.changed = Some(Frame(30));
    let (no_base, faults) = (live.reruns().no_base, live.faults());
    let mut present = 160;
    while live.reruns().history_swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    for _ in 0..16 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let (counts, status) = (live.reruns(), pe_seams::Replica::rerun_status(&live));
    assert_eq!((counts.history_swaps, counts.no_base, live.faults()), (1, no_base, faults), "{counts:?}");
    assert_eq!(status.lost, None, "nothing is lost");
    assert_eq!(status.lacked_from, (!image_has_it).then_some(Frame(30)), "what the image lacks");
    if image_has_it {
        oracle.advance(Frame(present), &mut all);
        let next = present / 8 * 8;
        assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
    }
}

#[test]
fn a_change_below_a_history_job_s_base_that_its_image_has_is_no_loss() {
    a_change_below_a_history_job_s_base(true);
}

#[test]
fn a_change_below_a_history_job_s_base_that_its_image_lacks_is_noted() {
    a_change_below_a_history_job_s_base(false);
}

/// (M2 A4, @engine-architect's M1) A late change taken before a history job starts (the push at 60, its change
/// reported) goes back pending when that job ends without its swap: its image's root is wrong, or the job is cancelled
/// once checked. Its own job then runs and swaps in, and the live line ends on the oracle's: the change is neither lost
/// nor uncounted.
fn a_superseded_change_comes_back(cancel: bool) {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    live.advance(Frame(162), &mut s);
    assert!(pe_seams::Replica::rerun_status(&live).under_way, "the push's re-run is under way");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(162), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    let mut present = 162;
    if cancel {
        assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
        present += 2;
        live.advance(Frame(present), &mut s);
        pe_seams::Replica::cancel_history(&mut live);
    } else {
        let got = live.rerun_from_signed(g, pe_seams::Hash([1; 32]), import, &s);
        assert!(matches!(got, Err(pe_seams::ImportError::RootMismatch { .. })), "{got:?}");
    }
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    for _ in 0..8 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    oracle.advance(Frame(present), &mut all);
    let counts = live.reruns();
    assert_eq!((counts.history_swaps, counts.swaps, counts.no_base), (0, 1, 0), "{counts:?}");
    // The job under way when the history job started was dropped, counted, never done.
    assert_eq!(counts.started, counts.done + counts.history_superseded + counts.history_started, "{counts:?}");
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
}

#[test]
fn a_late_change_a_history_job_superseded_comes_back_when_its_image_is_wrong() {
    a_superseded_change_comes_back(false);
}

#[test]
fn a_late_change_a_history_job_superseded_comes_back_when_it_is_cancelled() {
    a_superseded_change_comes_back(true);
}

/// (M2 A4, @engine-architect's L1) After a history swap, a donor's `hold_at` in [g, T) never serves the old line: while
/// the swap's T stands it answers nothing between the swap's lowest late entry and T (the replaced line's; M2 F6 E,
/// @engine-architect's ruling on row 2: at or below that entry, the state served is the new history's, as the oracle
/// computes it), and at or above T it serves the new history's state, the set's as the oracle computes it. [I] Under
/// E the swap's T doesn't end yet (`end_swap` waits on a final cut), so the new first state at g is not served below
/// T in this row.
#[test]
fn after_a_history_swap_hold_at_serves_the_new_history() {
    let (mut live, mut s, mut oracle, mut all, _, mut present, _) = history_fetched(None);
    let t = live.rerun_floor().expect("the history swap's T");
    let low = live.t_line_from();
    eprintln!("MEASURED T {t:?}, late low {low:?}");
    if let Some((f, root, heads)) = live.hold_at(Frame(100), &s) {
        assert!(low.is_some_and(|l| f <= l), "nothing in (L {low:?}, T {t:?}) while it stands: {f:?}");
        assert_eq!(oracle.root_of_set(f, &heads, &all), Ok(root), "the new history's state at {f:?}");
    }
    present += 16;
    live.advance(Frame(present), &mut s);
    oracle.advance(Frame(present), &mut all);
    let (f, root, heads) = live.hold_at(Frame(present - 8), &s).expect("a state at or above T");
    assert!(f >= t, "{f:?}, T {t:?}");
    assert_eq!(oracle.root_of_set(f, &heads, &all), Ok(root), "the new history's state at {f:?}");
}

/// (@world-chunks' keeper row, pe-app) Well after a history swap, a hold the swap's own held root can't answer (its
/// lower bound above T) is served from the new history's kept states. Before the fix the set cursor and its marks
/// still counted from the old line's base, so every kept state's vector (based on the image's root) failed the set
/// check, and the member served no image again.
#[test]
fn well_after_a_history_swap_a_kept_state_of_the_new_history_is_served() {
    let (mut live, mut s, mut oracle, mut all, g, mut present, _) = history_fetched(None);
    let t = live.rerun_floor().expect("the history swap's T");
    let end = present + 400;
    let mut answer = pe_seams::HoldAt::Pending;
    while present < end {
        present += 8;
        live.advance(Frame(present), &mut s);
        oracle.advance(Frame(present), &mut all);
        if present >= t.0 + 240 {
            answer = live.hold_within(Frame(present - 8), Some(Frame(present - 64)), &s);
            if !matches!(answer, pe_seams::HoldAt::Pending) {
                break;
            }
        }
    }
    let pe_seams::HoldAt::Held(f, root, heads) = answer else {
        panic!("no state served {present} frames on (T {t:?}, g {g:?}): {answer:?}");
    };
    assert!(f >= Frame(present - 64) && f <= Frame(present - 8), "{f:?} at present {present}");
    assert_eq!(oracle.root_of_set(f, &heads, &all), Ok(root), "the new history's state at {f:?}");
}

/// (M2 A4, @api-eng; @engine-architect's list) A history fetch's job cancelled once checked (the driver couldn't
/// re-base), before its swap: no swap, nothing counted, no history job after, the live state, frame and vector
/// untouched at the cancel, no held state of the image left, and the live line's root as it was. A cancel with no job
/// running does nothing.
#[test]
fn a_history_fetch_s_job_cancelled_after_its_check_changes_nothing() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    // With no job running, a cancel does nothing.
    let (vector, frame) = (live.vector().clone(), live.frame());
    pe_seams::Replica::cancel_history(&mut live);
    assert_eq!((live.vector(), live.frame(), live.reruns().history_failed), (&vector, frame, 0));
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
    live.advance(Frame(162), &mut s);
    let status = pe_seams::Replica::rerun_status(&live).history;
    assert!(status.is_some_and(|h| h.checked), "checked: {status:?}");
    let (vector, frame, faults) = (live.vector().clone(), live.frame(), live.faults());
    pe_seams::Replica::cancel_history(&mut live);
    assert_eq!(pe_seams::Replica::rerun_status(&live).history, None);
    assert_eq!((live.vector(), live.frame(), live.faults()), (&vector, frame, faults), "untouched at the cancel");
    assert!(pe_seams::Replica::tree(&live, &theirs).is_none(), "no held state of the image");
    assert!(pe_seams::Replica::history_base_snapshot(&live).is_none());
    let mut present = 162;
    for _ in 0..40 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.history_swaps, counts.history_mismatches, counts.history_failed), (0, 0, 0), "{counts:?}");
    assert_eq!(counts.history_cancelled, 1, "the running job, not the cancel with none: {counts:?}");
    let (mut without, mut s2, _) = small_pit(400, 16, 10_000, None, Some(60));
    without.advance(Frame(present), &mut s2);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), without.grid_root(Frame(next)), "the live line as it was, at {next}");
}

/// (M2 A4, @engine-architect's condition 1) A history fetch's image whose root isn't the signed one: the job's check
/// refuses it (here on this thread, jobs not threaded), `RootMismatch` with the root got, counted as a mismatch and not
/// a fault, and the live line, its job state and its frame unchanged.
#[test]
fn a_history_fetch_s_image_with_a_wrong_root_changes_nothing() {
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let g = import.cut.at.frame;
    let (vector, frame, faults) = (live.vector().clone(), live.frame(), live.faults());
    let wrong = pe_seams::Hash([1; 32]);
    let got = live.rerun_from_signed(g, wrong, import, &s);
    assert!(matches!(got, Err(pe_seams::ImportError::RootMismatch { .. })), "{got:?}");
    let counts = live.reruns();
    assert_eq!((counts.history_mismatches, counts.history_failed, counts.history_swaps), (1, 0, 0), "{counts:?}");
    assert_eq!((live.vector(), live.frame(), live.faults()), (&vector, frame, faults));
    assert_eq!(pe_seams::Replica::rerun_status(&live).history, None);
    assert!(pe_seams::Replica::history_base_snapshot(&live).is_none());
}

/// (M2 A4) A history fetch's job whose feed meets a frame the source no longer keeps fails: counted once as
/// `history_failed` (and the protocol fault a lost feed is), and the live line is as it was.
#[test]
fn a_history_fetch_s_job_whose_feed_is_dropped_fails_and_leaves_the_live_line() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs));
    // The source drops everything below 100 before the job's feed reaches it: below its kept start, so gone.
    s.gone = Frame(100);
    s.kept = Frame(100);
    let (vector, faults) = (live.vector().clone(), live.faults());
    let mut present = 160;
    while live.reruns().history_failed == 0 && present < 240 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.history_failed, counts.history_swaps, counts.history_mismatches), (1, 0, 0), "{counts:?}");
    assert_eq!(pe_seams::Replica::rerun_status(&live).history, None);
    assert_eq!(live.faults(), faults + 1, "a lost feed is a fault");
    let (mut without, mut s2, _) = small_pit(400, 16, 10_000, None, Some(60));
    without.advance(Frame(present), &mut s2);
    assert_eq!(live.vector(), without.vector(), "the live line, without the push, as it was");
    let _ = vector;
}

/// (M2 A4, @engine-architect's condition 2) After a history swap based at g, a late push in [g, T), below the floor,
/// re-runs from the new history's states (the image's at g, or the copy's) and swaps in: the live line ends as the
/// oracle's, with no base lost.
#[test]
fn a_late_push_between_a_history_job_s_base_and_its_swap_re_runs_from_the_new_history() {
    // The push at 54 (just above g, below the floor once the swap is in) is kept back from this member until after it.
    let (mut live, mut s, mut oracle, mut all, g, mut present, late) = history_fetched(Some(54));
    assert!(
        g < Frame(54) && live.floor_frame() > Frame(54),
        "the push is in (g, floor): {g:?}, {:?}",
        live.floor_frame()
    );
    let (swaps, faults) = (live.reruns().swaps, live.faults());
    s.add(late.expect("the push at 54"));
    while live.reruns().swaps < swaps + 1 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    for _ in 0..8 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    oracle.advance(Frame(present), &mut all);
    let counts = live.reruns();
    assert_eq!((counts.no_base, counts.failed, counts.swaps), (0, 0, swaps + 1), "{counts:?}");
    // Its base is the new history's (the copy's state at its base, or the first state), never the old line's.
    assert_eq!((counts.base_derived, counts.base_ring), (0, 0), "{counts:?}");
    assert!(counts.base_swapped + counts.base_first > 0, "{counts:?}");
    assert_eq!(live.faults(), faults);
    let next = present / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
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

/// M2 F5 (@fable-reviewer's (c), @neon-reviewer's 1): a late push below the floor, waiting for its job, and again
/// with its swap standing. While it waits, `hold_at` answers no frame above it (the live line lacks it); with the swap
/// standing, none between it and the swap's frame (the replaced line's states lack it): asked there, a state at or
/// below the late entry (M2 F6 E, @engine-architect's ruling on row 2; none at all before it).
#[test]
fn hold_at_answers_below_a_waiting_late_entry_and_at_or_above_a_standing_swap() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(150));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    let late = late.expect("held back");
    let stamp = late.entry.stamp;
    s.add(late);
    let mut present = 160;
    let (mut waiting, mut standing, mut below) = (Vec::new(), Vec::new(), Vec::new());
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        if live.rerun_floor().is_none() {
            waiting.push(live.hold_at(Frame(present), &s).map(|h| h.0));
        }
    }
    let t = live.rerun_floor().expect("the swap stands");
    for _ in 0..4 {
        present += 2;
        live.advance(Frame(present), &mut s);
        standing.push(live.hold_at(Frame(present), &s).map(|h| h.0));
        // Asked below T: only the replaced line's states are between the late entry and T, so one at or below it.
        below.push(live.hold_at(Frame(t.0 - 1), &s).map(|h| h.0));
    }
    eprintln!("MEASURED late at {stamp:?}, T {t:?}: waiting {waiting:?}, standing {standing:?}, below T {below:?}");
    assert!(!waiting.is_empty() && waiting.iter().flatten().all(|f| *f <= stamp), "{waiting:?}");
    assert!(standing.iter().all(|f| f.is_none_or(|f| f >= t)), "{standing:?}");
    assert_eq!(live.t_line_from(), Some(stamp), "L, the late entry's frame");
    assert!(below.iter().all(|f| f.is_some_and(|f| f <= stamp)), "{below:?}");
}

/// An image join cannot use the old line between a late entry and the swap that applied it.
/// Its entire ask window may be in that gap. The joiner must not lose this donor permanently.
/// (S2 v1.37, the swapped hold) With the hold thread, the window's grid frame is re-stepped there from a swapped-in
/// copy's state instead of waiting for T's release: `Pending`, then held at the bound with the state of a replica that
/// received the push on time. Without the thread (`hold_within`) the ask still waits, as before.
#[test]
fn a_join_window_inside_a_standing_swap_does_not_permanently_lose_the_donor() {
    use pe_seams::HoldAt;
    let (live, mut source, late) = small_pit(600, 16, 10_000, Some(0), Some(150));
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(60);
    // No time budget for the set cursor: one left behind on a loaded machine makes the asks below wait for an advance,
    // and none comes while they are polled.
    live.set_cursor_fold_budget(Duration::MAX);
    for f in (2..=240).step_by(2) {
        live.advance(Frame(f), &mut source);
    }
    let late = late.expect("held back");
    let stamp = late.entry.stamp;
    source.add(late);
    let mut present = 240;
    while live.reruns().swaps == 0 && present < 480 {
        present += 2;
        live.advance(Frame(present), &mut source);
    }
    let t = live.rerun_floor().expect("swap stands");
    let (admit, bound) = (Frame(160), Frame(224));
    assert_eq!(live.t_line_from(), Some(stamp));
    assert!(stamp < admit && admit < bound && bound < t);
    let (safe, ..) = live.hold_at(bound, &source).expect("an earlier state");
    assert!(safe <= stamp);
    assert!(matches!(live.hold_within(bound, Some(safe), &source), HoldAt::Held(f, ..) if f == safe));
    source.horizon = Some(admit);
    let first = live.hold_within(bound, Some(admit), &source);
    let mut live = live.with_hold_thread(None);
    let expected = HoldAt::NotYet { retry_after_frames: t.0 + K + 60 - live.frame().0 };
    assert_eq!(first, expected);
    let (mut oracle, mut all, _) = small_pit(600, 16, 10_000, None, None);
    oracle.advance(bound, &mut all);
    let want = oracle.hold_at(bound, &all).expect("a replica that received the push on time");
    let swapped = |live: &mut ReplicaImpl<PeWorld>, least: Frame| {
        assert_eq!(live.hold_at_async(bound, Some(least), &source), HoldAt::Pending, "re-stepped on the hold thread");
        for _ in 0..6000 {
            live.poll_hold(&source);
            if let Some(answer) = live.hold_done() {
                return answer;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the hold job never answered");
    };
    assert_eq!(swapped(&mut live, admit), HoldAt::Held(want.0, want.1, want.2.clone()), "the swapped hold");
    // The last safe grid frame is 144. Admission can precede the late push but still miss that grid.
    assert_eq!(live.hold_within(bound, Some(Frame(149)), &source), expected);
    assert_eq!(swapped(&mut live, stamp), HoldAt::Held(want.0, want.1, want.2.clone()), "the swapped hold");
    assert_eq!(live.rerun_status().swapped_holds, 2);
    // An in-range safe grid frame does not guarantee a usable base. Keep the usual hold result.
    assert!(!matches!(live.hold_within(bound, Some(Frame(144)), &source), HoldAt::NotYet { .. }));
    assert!(matches!(live.hold_within(t, Some(admit), &source), HoldAt::Held(f, ..) if f == t));
    // Keep the horizon fixed at admission while the time floor advances.
    for _ in 0..48 {
        present += 2;
        live.advance(Frame(present), &mut source);
    }
    assert!(live.floor_frame() > t && live.rerun_floor().is_none());
    assert_eq!(source.horizon, Some(admit));
    let HoldAt::Held(f, root, heads) = live.hold_within(bound, Some(admit), &source) else {
        panic!("the same window can be served once the swap clears");
    };
    assert_eq!(f, bound);
    assert_eq!((f, root, heads), want);
}

/// (@engine-architect, for the review of serving cut frames alone, [`ReplicaImpl::hold_at`]) How often a joiner has to ask
/// again when whoever it asks has just had a long roll-back: an action 80 frames late, stamped at each place of a cut
/// interval, and joiners admitted from 12 frames before it to 12 after. Each asks for a state from its own admission on,
/// while the re-run is under way, right after its swap, and a second later, without the hold thread and with it. Run it on
/// the failing version too, which serves the states between two cuts as before.
#[test]
#[ignore = "a measurement: prints its numbers"]
fn how_often_a_joiner_asks_again_after_a_long_roll_back() {
    use pe_seams::HoldAt;
    /// Served at once; asked again, and in how many frames; anything else.
    #[derive(Default, Debug)]
    struct Told {
        served: u32,
        again: Vec<u64>,
        other: Vec<String>,
    }
    impl Told {
        fn note(&mut self, answer: HoldAt) {
            match answer {
                HoldAt::Held(..) => self.served += 1,
                HoldAt::NotYet { retry_after_frames } => self.again.push(retry_after_frames),
                other => self.other.push(format!("{other:?}")),
            }
        }
    }
    let mut told: BTreeMap<(&str, &str), Told> = BTreeMap::new();
    let mut ask = |when: &'static str, live: &mut ReplicaImpl<PeWorld>, s: &Source, stamp: u64| {
        for admit in stamp - 12..=stamp + 12 {
            let (bound, least) = (Frame((admit + 60).min(live.frame().0)), Some(Frame(admit)));
            told.entry((when, "no thread")).or_default().note(live.hold_within(bound, least, s));
            let mut answer = live.hold_at_async(bound, least, s);
            for _ in 0..6_000 {
                if answer != HoldAt::Pending {
                    break;
                }
                live.poll_hold(s);
                answer = live.hold_done().unwrap_or(HoldAt::Pending);
                if answer == HoldAt::Pending {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            told.entry((when, "hold thread")).or_default().note(answer);
        }
    };
    for stamp in 152..152 + K {
        let (live, mut s, _) = small_pit(600, 16, 10_000, Some(0), None);
        let mut live = live.with_reruns().with_swaps(15).with_hold_thread(None);
        live.set_on_loop_cap(60);
        live.set_cursor_fold_budget(Duration::MAX);
        let mut present = stamp / 2 * 2 + 80;
        for f in (2..=present).step_by(2) {
            live.advance(Frame(f), &mut s);
        }
        let late = chain_of(&s, 2, &[stamp], &[66]).remove(0);
        s.add(late);
        present += 2;
        live.advance(Frame(present), &mut s);
        assert_eq!(live.reruns().swaps, 0, "{stamp}: the re-run is under way");
        ask("while it re-runs", &mut live, &s, stamp);
        while live.reruns().swaps == 0 {
            present += 2;
            assert!(present < 480, "{stamp}: no swap: {:?}", live.reruns());
            live.advance(Frame(present), &mut s);
        }
        ask("at its swap", &mut live, &s, stamp);
        for _ in 0..30 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        ask("a second later", &mut live, &s, stamp);
    }
    for ((when, how), t) in &told {
        let mean = t.again.iter().sum::<u64>() as f64 / t.again.len().max(1) as f64;
        println!(
            "MEASURED {when}, {how}: {} served, {} ask again (in {mean:.0} frames on average, {:?} at most), others {:?}",
            t.served,
            t.again.len(),
            t.again.iter().max(),
            t.other
        );
    }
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
    // M2 F6 E: the floor goes on trailing the present by a cut, by time, as the cuts going final moved it.
    live.set_on_loop_cap(K);
    let mut present = 200;
    let height = 1000;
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
    // M2 F6 E: the live line's root there (no cut roots).
    let _ = height;
    live.advance(Frame(above + 2), &mut s);
    assert_eq!(live.grid_root(Frame(above)), oracle.grid_root(Frame(above)), "the oracle's root at {above}");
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
    assert_eq!(live.root_of_cut(&cut, &s), Ok(oracle.grid_root(Frame(above)).expect("the oracle's")));
    let counts = live.reruns();
    assert_eq!((counts.stranded, counts.failed, counts.install_failed), (0, 0, 0), "{counts:?}");
    assert_eq!(live.faults(), faults);
    assert_eq!(live.horizon_seen().2, 0, "no change below the tail");
}

/// The valid tail costs a quiet session nothing (@fable-reviewer): with no late entry, every kept final cut is born
/// valid (the live line stepped exactly its entries), so the tail follows the horizon onto the newest kept state at or
/// below it, as before. M2 F6 E: the floor moves by time to 192, and the kept states are the derived ones the trim
/// leaves, one per 16-frame slot, at the ring's keys from 4; with the horizon at 150 the tail is the kept state at
/// 148, having followed every kept state on the way. (Under the vote: kept final cuts from 8, the tail at 136.)
#[test]
fn in_a_quiet_session_the_tail_follows_the_horizon() {
    let (live, mut s, _) = small_pit(400, 16, 10_000, Some(150), None);
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 200, Some(1), None);
    assert_eq!(live.floor_frame(), Frame(192));
    let mut tails = s.tails.clone();
    tails.dedup();
    let kept: Vec<Frame> = [0].into_iter().chain((4..=148).step_by(16)).map(Frame).collect();
    assert_eq!(tails, kept, "the tails: {:?}", s.tails);
    assert!(kept.iter().skip(1).all(|k| live.derived_states().contains(k)), "{:?}", live.derived_states());
    assert_eq!((live.reruns().started, live.faults()), (0, 0));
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
    /// `read_past`: it can't forget what it was fed, as a threaded job can't.
    keeps_feed: bool,
}

/// Set once a [`racy`] job's frame has read low for its tick: one flag for the process, so one row may use `racy`.
static RACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn plain(job: Box<dyn pe_replica::rerun::Job>) -> StaleFirst {
    StaleFirst { job, stale: false, throttle: None, no_swap: false, race: None, fail: false, keeps_feed: false }
}

fn read_past(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { keeps_feed: true, ..plain(job) })
}

fn stale_first(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { stale: true, ..plain(job) })
}

fn throttled(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { throttle: Some(0), ..plain(job) })
}

fn fails(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { fail: true, ..plain(job) })
}

fn never_swaps(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(StaleFirst { no_swap: true, ..plain(job) })
}

fn racy(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    let base = job.frame();
    Box::new(StaleFirst { race: Some((base, 0)), ..plain(job) })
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
        !self.keeps_feed && self.job.rewind_feed(k)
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
            let verdict = live.root_of_cut(&cut, &s).map(|mine| mine == root);
            println!("raised to {r}: present {present}, copy {:?}, agreed {verdict:?}", live.rerun_frame());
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
    assert_eq!(live.root_of_cut(&cut, &s), Ok(oracle.grid_root(Frame(above)).expect("the oracle's")));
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
    // Member 3's entries from 60 on are the backlog. M2 F6 E: the roll-back comes from member 1's push at 252 arriving
    // late, above the floor, once the job has read past 256 (under the vote a final cut leaving it out re-based the
    // live line there).
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns().with_swaps(15);
    let left_out = s.entries.remove(&Frame(252)).expect("member 1's push at 252");
    drive(&mut live, &mut s, 240, Some(0), None);
    for e in backlog {
        s.add(e);
    }
    let mut present = 240;
    while live.rerun_frame().is_none_or(|f| f.0 <= C + 2) && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let (fed, _) = live.rerun_reads().expect("the job runs, its copy past 256");
    assert!(fed.0 > C && live.frame().0 > C, "read past 256: fed {fed:?}, live {:?}", live.frame());
    // A slow live line from here, so the roll-back's re-step stays below what the job read.
    live.set_budget(Duration::from_millis(1));
    for e in left_out {
        s.add(e);
    }
    let out = live.advance(Frame(present + 2), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k <= Frame(252)), "rolled back below 256: {out:?}");
    assert!(live.frame() < Frame(C), "the live line is below what the job read: {:?}", live.frame());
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
    // M2 F6 E: the roll-back at or above the copy's frame comes from member 2's push at 258 arriving late, above the
    // floor (under the vote a final cut leaving out a push re-based the live line there).
    let (live, mut s, backlog, _) = backlog_pit(400, 3, 60);
    let mut live = live.with_reruns().with_swaps(15);
    let late = s.entries.remove(&Frame(H)).expect("member 0's push at 270");
    let left_out = s.entries.remove(&Frame(258)).expect("member 2's push at 258");
    drive(&mut live, &mut s, 240, Some(0), None);
    for e in backlog {
        s.add(e);
    }
    let mut present = 240;
    while live.rerun_frame().is_none_or(|f| f.0 < 251) && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let copy = live.rerun_frame().expect("the job runs");
    let (fed, _) = live.rerun_reads().expect("the job runs");
    assert!(copy.0 <= 258 && fed.0 > H + 2, "copy {copy:?}, fed {fed:?}, live {:?}", live.frame());
    // A slow live line from here; the push at 258 lands and rolls the live line back at or above the copy's frame.
    live.set_budget(Duration::from_millis(1));
    for e in left_out {
        s.add(e);
    }
    let out = live.advance(Frame(present + 2), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k >= copy && k <= Frame(258)), "rolled back above the copy: {out:?}");
    // The push at 270 lands, withheld (at or past the replica's frame).
    for e in late {
        s.add(e);
    }
    s.withhold = Some(live.frame());
    live.advance(Frame(present + 4), &mut s);
    if let Some(copy) = live.rerun_frame() {
        let frame = live.frame();
        let followup = live.rerun_reads().and_then(|(_, f)| f);
        assert!(
            copy <= frame || followup.is_some_and(|f| f <= frame),
            "the copy at {copy:?} stepped past the live line at {frame:?} on what it was fed before the roll-back, no follow-up below it ({followup:?})"
        );
    }
    // Whatever the job was fed before the roll-back, none of it outlives it: once the re-runs are done, the live line
    // is a replica's that had every entry from the start.
    s.withhold = None;
    live.set_budget(Duration::from_secs(1));
    let mut present = present + 4;
    while !live.rerun_idle() && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    present += 2;
    live.advance(Frame(present), &mut s);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds every entry");
    let g = present / K * K;
    assert_eq!(live.grid_root(Frame(g)), oracle.grid_root(Frame(g)), "the oracle's root at {g}");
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
    // M2 F6 E: the floor trails the present by LAG by time, as the cuts going final LAG frames behind it moved it.
    live.set_on_loop_cap(LAG);
    // Member 3's pushes (stamps 24, 48, ...) arrive L frames after their stamps.
    let mut withheld: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for f in (24..END).step_by(24) {
        withheld.insert(f, s.entries.remove(&Frame(f)).expect("member 3's push"));
    }
    let mut present = 0;
    let (mut arrivals, mut starts, mut spans) = (Vec::new(), Vec::new(), Vec::new());
    let (mut first_swap, mut unseen, mut swaps, mut started) = (None, 0, 0, 0);
    let mut done = None;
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
    // Signed as a live member signs them, one signature frame at a time (S1: more than ten first-time records owed
    // at once would be thinned to the multiples of 10 x N).
    let mut signed = BTreeMap::new();
    for below in (K + 1..=sign_below).step_by(K as usize) {
        loop {
            let points = live.sig_points(Frame(below), None, 100, &s);
            if points.is_empty() {
                break;
            }
            signed.extend(points.iter().map(|p| (p.frame.0, p.digest)));
        }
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
        let root = live.root_of_cut(&c, &s).expect("the vote's root");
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
        // `finalize`'s verdict, from the root at the cut: Ok(None) agreed, Ok(Some(mine)) diverged, Err(true) damaged.
        let verdict =
            live.root_of_cut(&c, &s).map(|mine| (mine != root).then_some(mine)).map_err(|e| e == RootError::Damaged);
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
    /// `late_commit`'s script is a local one (logic.md 7.5): current in the commit's own entry.
    late_local: bool,
    /// Members whose hands move throughout, on time: each sends a `Hand` input every 4 frames from 4 on, each hand
    /// bobbing 1 cm about where it began.
    hands_moving: Vec<usize>,
}

fn lane_pit(masked: bool, lane: &Lane) -> (ReplicaImpl<PeWorld>, Source, SignedEntry, Vec<ObjectId>) {
    use pe_world::components::{Collider, shape_kind};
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
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the pit");
    // The masked job is compared with a whole one, and only by id has it a root.
    world.go_by_cell(false);
    let mut balls: Vec<ObjectId> =
        world.store().iter::<RigidBody>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    balls.sort();
    assert_eq!(balls.len(), lane.balls.len());
    for (&id, &[x, z]) in balls.iter().zip(&lane.balls) {
        let (y, shape) = if lane.boxes {
            (
                0.08,
                Collider {
                    kind: shape_kind::BOX,
                    density: 10.0,
                    own_density: 1,
                    size: [0.08; 3],
                    ..Collider::default()
                },
            )
        } else {
            (
                0.5,
                Collider {
                    kind: shape_kind::SPHERE,
                    density: 1.0,
                    own_density: 1,
                    size: [0.1, 0.0, 0.0],
                    ..Collider::default()
                },
            )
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
        use pe_world::components::Standard;
        use pe_world::edit::{Precondition, Row};
        let read = world.store().get::<Standard>(balls[guard]).copied();
        let read = read.unwrap_or_else(|| {
            world.insert(balls[guard], Standard::default()).expect("an appearance");
            Standard::default()
        });
        let mut to = *world.store().get::<pe_sim::Transform>(balls[moved]).expect("the moved ball's transform");
        to.pos[0] += 0.05;
        let preconditions = vec![Precondition::Content {
            id: balls[guard],
            component: <Standard as pe_sim::Component>::ID,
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
        let commit =
            Op::commit_script(AssetTarget::New(0), None, archive, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), f);
        let ops = vec![
            Op::Register { components: vec![pe_world::script::tag_desc(&version)], modes: vec![] },
            if lane.late_local { commit.as_local() } else { commit },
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
        use pe_world::components::Standard;
        use pe_world::edit::Row;
        let paint = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Standard::default() };
        let row = Row {
            component: <Standard as pe_sim::Component>::ID,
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.kept = KeptPolicy { every: lane.kept_every, window: 10_000, max_bytes: usize::MAX };
    config.masked_jobs = masked;
    config.masked_check = masked;
    config.keyframe_min_resting = pe_physics::GROUPED_MIN_RESTING;
    if let Some(dense) = lane.dense {
        config.policy.dense = dense;
    }
    config.masked_tail_keys = lane.tail_keys;
    // No time budget on the fold: it goes its 600 frames a call, more than any lane's base search needs, whatever the
    // runner's load, so a job's start, and with it its P0, is the same on every run. With the 2 ms budget a loaded
    // runner's fold goes 16 frames a tick (a_join_on_the_last_masked_step_rewinds_before_the_handover's P0 moved from
    // 160 to 172). A row that wants the slow fold sets its own budget.
    let live = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    let live = live.with_fold_budget(Duration::MAX);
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
        late_local: false,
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
        late_local: false,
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
/// there (a re-step owes no root at a signature frame). The time floor trails the present by three cuts, where
/// finalizing two cuts behind left it before F6 (M2 F6 E: no vote or finalize; the floor is time's), and each cut asks
/// for the signatures due below it, as `sig_points_due` does. The same run with no signature frame in it is the
/// baseline; after a warm-up run, each runs twice, alternating. Prints the whole run's time and the time per signature
/// point. Run in release: `cargo test -p pe-replica --release --test restore measure_frame_signature_costs --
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
            members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
        };
        let world = m1_session(&session, BlobStore::default()).expect("the pit");
        let (all, _) = pushes_holding(&world, TO + 16, None);
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        // M2 F6 E: the time floor three cuts back (finalizing two cuts behind put it there before F6). A frozen floor
        // (the old `u64::MAX`) leaves nothing below the signing window, so nothing is ever due.
        config.on_loop_cap = 3 * K;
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
        let (mut sig_ns, mut points, mut rollbacks) = (0u128, 0usize, 0usize);
        let start = Instant::now();
        for f in (K..=TO).step_by(K as usize) {
            add_below(&mut s, f.saturating_sub(10));
            live.advance(Frame(f - 2), &mut s);
            add_below(&mut s, f);
            if live.advance(Frame(f), &mut s).rolled_back_to.is_some() {
                rollbacks += 1;
            }
            // What `sig_points_due` asks: the signatures due below the floor (no swap here).
            let t = Instant::now();
            let p = live.sig_points(live.floor_frame(), None, 1, &s);
            sig_ns += t.elapsed().as_nanos();
            points += p.len();
        }
        let total = start.elapsed();
        assert_eq!(live.faults(), 0);
        (total, sig_ns, points, rollbacks, live.sig_counts())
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
    for (label, (total, sig, points, rollbacks, counts)) in rows {
        println!(
            "MEASURED frame_signature_costs {label}: 200 balls, {TO} frames, {rollbacks} rollbacks: whole run {:.1} ms, \
             sig_points {:.2} ms for {points} points ({:.3} ms each), counts {counts:?}",
            total.as_secs_f64() * 1e3,
            sig as f64 / 1e6,
            if points > 0 { sig as f64 / 1e6 / points as f64 } else { 0.0 },
        );
    }
    assert!(signed.2 > 0, "frames were signed");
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
/// `no_grouped_key_at_k`), so it runs whole, handed nothing, with the root of the run with masked jobs off. Each run
/// goes twice: with the lanes' untimed fold, and with no time at all (each fold call stops at its first check, 16
/// frames), as on a loaded runner, where the shoves' base search takes several ticks (the hosted flake, run
/// 49684259780).
#[test]
fn a_follow_up_job_across_a_swap_runs_whole() {
    let run = |masked: bool, slow_fold: bool| {
        let mut lane = graze(true, true);
        lane.late.1 = 98;
        let (live, mut s, late, balls) = lane_pit(masked, &lane);
        let live = if slow_fold { live.with_fold_budget(Duration::ZERO) } else { live };
        let mut live = live.with_reruns().with_swaps(15);
        drive(&mut live, &mut s, lane.late_at, Some(lane.lag), None);
        let keys = keys();
        let mut b3 = EntryBuilder::on_line(&keys, 3, LINE);
        let shove = 0.16f32.powi(3) * 10.0 * 0.5;
        for i in [2, 3] {
            let push = Input::Push { object: balls[i], impulse: [0.0, 0.0, shove], at: None };
            s.add(b3.next(Class::Input, Frame(102), Bytes::from(push.encode())));
        }
        // The shoves' job starts once the fold has found its base: one call, or several when the fold's time budget
        // runs out (16 frames a call on a loaded runner). The late push must come while that job runs: before it
        // starts, the push joins the pending change, and one job takes both, with no follow-up.
        let mut present = lane.late_at + 2;
        live.advance(Frame(present), &mut s);
        while live.rerun_frame().is_none() && present < lane.late_at + 100 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert!(live.rerun_frame().is_some(), "the first job started: {:?}", live.reruns());
        assert_eq!(live.reruns().swaps, 0, "the first job still runs");
        s.add(late);
        let arrived = present;
        while live.reruns().swaps < 2 && present < arrived + 200 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        assert_eq!(live.reruns().swaps, 2, "the first job and its follow-up swapped in: {:?}", live.reruns());
        // A fixed end, so every run compares the same cut whatever its fold's pace.
        let end = lane.late_at + 340;
        assert!(present + 40 <= end, "the follow-up swapped in by {present}");
        live.advance(Frame(end), &mut s);
        (live.live_root(Frame(end / K * K - K)), masked_runs(&live), live.faults())
    };
    let (whole, _, faults_off) = run(false, false);
    for slow_fold in [false, true] {
        let (masked, reports, faults_on) = run(true, slow_fold);
        if std::env::var_os("PE_MASK_TRACE").is_some() {
            eprintln!("{reports:#?}");
        }
        let [first, r] = reports.as_slice() else { panic!("two jobs (slow fold {slow_fold}): {reports:?}") };
        assert_eq!(first.refused, Some("too_large"), "the first job runs whole: {first:?}");
        assert_eq!((r.base, r.refused), (Frame(96), Some("old_line_keys")), "the follow-up runs whole: {r:?}");
        assert_eq!(r.tail_keys, (0, 0), "no tail key: {r:?}");
        assert!(whole.is_some());
        assert_eq!(masked, whole, "the same root as with masked jobs off (slow fold {slow_fold})");
        assert_eq!(faults_on, faults_off);
        if slow_fold {
            let (slow_whole, _, slow_faults) = run(false, true);
            assert_eq!((slow_whole, slow_faults), (whole, faults_off), "masked off, slow fold");
        }
    }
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
        // M2 F6 E: the late pushes below the floor roll the live line back to it, as these rows were built on (the
        // finality below re-roots each cut on the line that re-step left).
        live.set_floor_rollback(true);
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
        // M2 F6 E: the floor moves by time; two cuts behind from here, as the finality this helper drove.
        live.set_on_loop_cap(2 * K);
        let (mut height, mut g, mut last) = (1000, live.floor_frame().0 + K, None);
        while present < at + 64 {
            present += 2;
            live.advance(Frame(present), &mut s);
            oracle.advance(Frame(present), &mut all);
            while g + 2 * K <= present {
                height += 1;
                let cut = cut_at(&s, height, g);
                let root = oracle.grid_root(Frame(g)).expect("the oracle's root");
                let verdict = live.root_of_cut(&cut, &s);
                last = Some(verdict);
                if verdict.is_err_and(|e| e != RootError::Damaged) {
                    break;
                }
                assert_eq!(verdict, Ok(root), "the cut at {g}");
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
    // M2 F6 E: K is the newest kept state at or below the push, 100 with the time floor's kept states (96 before).
    assert_eq!(r.joins, vec![(Frame(106), r.base, 1)], "C joins at 106 and the job rewinds to K: {r:?}");
    assert!(r.base <= Frame(100), "{r:?}");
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
    use pe_world::components::{Collider, shape_kind};
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    fn row<T: pe_sim::Component>(v: T) -> Row {
        Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
    }
    let keys = keys();
    let rows = vec![
        row(pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([5.0, 1.0, 5.0])).expect("in range"))),
        row(RigidBody { kind, friction: 0.6, ..RigidBody::STATIC_DEFAULT }),
        row(Collider {
            kind: shape_kind::BOX,
            density: 500.0,
            own_density: 1,
            size: [0.2, 0.2, 0.2],
            ..Collider::default()
        }),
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
    let _by_id = by_id();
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
    // M2 F6 E: a change below the floor no longer rolls back a live line that stepped exactly what the source holds
    // above it; the hook restores that roll-back, the way these rows put the live line behind the parked copy.
    live.set_floor_rollback(true);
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
/// With `freed`, it takes that long to drop (a large copy's freeing) and then sets the flag.
struct ParksAt120 {
    frame: Frame,
    swap: Option<u32>,
    freed: Option<(Arc<std::sync::atomic::AtomicBool>, Duration)>,
}

impl Drop for ParksAt120 {
    fn drop(&mut self) {
        if let Some((freed, takes)) = &self.freed {
            std::thread::sleep(*takes);
            freed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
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
    let seed: pe_replica::rerun::Seed = Box::new(|_| {
        Some(Box::new(ParksAt120 { frame: Frame(100), swap: None, freed: None }) as Box<dyn pe_replica::rerun::Job>)
    });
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

/// A [`ThreadedJob`] of [`ParksAt120`] that takes `takes` to drop, with `reaper` if given, once its thread has stepped
/// it; and the flag its drop sets.
///
/// [`ThreadedJob`]: pe_replica::rerun::ThreadedJob
fn slow_to_free(
    reaper: Option<&pe_replica::rerun::Reaper>,
    takes: Duration,
) -> (pe_replica::rerun::ThreadedJob, Arc<std::sync::atomic::AtomicBool>) {
    use pe_replica::rerun::Job as _;
    let freed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = freed.clone();
    let seed: pe_replica::rerun::Seed = Box::new(move |_| {
        Some(Box::new(ParksAt120 { frame: Frame(100), swap: None, freed: Some((flag, takes)) })
            as Box<dyn pe_replica::rerun::Job>)
    });
    let mut job = pe_replica::rerun::ThreadedJob::spawn(seed, Frame(100), None, None).expect("spawned");
    if let Some(r) = reaper {
        job = job.with_reaper(r.clone());
    }
    let t0 = Instant::now();
    while job.parked_swap().is_none() {
        assert!(t0.elapsed() < Duration::from_secs(30), "the thread builds and steps its job");
        std::thread::sleep(Duration::from_millis(1));
    }
    (job, freed)
}

fn wait_for(flag: &std::sync::atomic::AtomicBool, what: &str) {
    let t0 = Instant::now();
    while !flag.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// (M2 A4, @engine-architect's (c)) Dropping a [`ThreadedJob`] with a reaper doesn't wait for its thread: the thread
/// frees the job itself. Here the job takes a second to drop; when `drop` returns it isn't freed yet, the reaper
/// counts its thread, and the thread frees it after. Without a reaper the drop joins, as before (its job is freed when
/// `drop` returns). Red with the join: freed already. Row 5's 180 s swap tick spent 9.5 ms in that join.
///
/// [`ThreadedJob`]: pe_replica::rerun::ThreadedJob
#[test]
fn dropping_a_threaded_job_leaves_freeing_its_copy_to_its_thread() {
    use std::sync::atomic::Ordering;
    let reaper = pe_replica::rerun::Reaper::default();
    let (job, freed) = slow_to_free(Some(&reaper), Duration::from_secs(1));
    drop(job);
    assert!(!freed.load(Ordering::SeqCst), "drop returned before the job was freed: it didn't wait for the thread");
    assert_eq!(reaper.outstanding(), 1, "the reaper holds its thread");
    wait_for(&freed, "the thread frees the job itself");
    reaper.join_all();
    assert_eq!(reaper.outstanding(), 0);
    let (job, freed) = slow_to_free(None, Duration::from_secs(1));
    drop(job);
    assert!(freed.load(Ordering::SeqCst), "without a reaper the drop joins: the job is freed when it returns");
}

/// (M2 A4, @engine-architect's bound on (c)) At most [`MAX_DETACHED`] (2) dropped jobs' threads are outstanding: three
/// quick drops, the first job a second to free and the others 5 s; the first two return at once, the third joins the
/// oldest first, so when it returns the first job is freed and the others not yet, and the count never exceeds 2. Red
/// unbounded: three outstanding, the first not freed.
///
/// [`MAX_DETACHED`]: pe_replica::rerun::MAX_DETACHED
#[test]
fn at_most_two_dropped_jobs_free_their_copies_at_once() {
    use std::sync::atomic::Ordering;
    assert_eq!(pe_replica::rerun::MAX_DETACHED, 2);
    let reaper = pe_replica::rerun::Reaper::default();
    let jobs: Vec<_> = [1, 5, 5].into_iter().map(|s| slow_to_free(Some(&reaper), Duration::from_secs(s))).collect();
    let freed: Vec<_> = jobs.iter().map(|(_, f)| f.clone()).collect();
    for (i, (job, _)) in jobs.into_iter().enumerate() {
        drop(job);
        assert!(reaper.outstanding() <= 2, "after drop {i}: {} outstanding", reaper.outstanding());
    }
    assert!(freed[0].load(Ordering::SeqCst), "the third drop joined the oldest first");
    assert!(
        !freed[1].load(Ordering::SeqCst) && !freed[2].load(Ordering::SeqCst),
        "the others' threads still free them"
    );
    reaper.join_all();
    assert!(freed.iter().all(|f| f.load(Ordering::SeqCst)), "join_all ends them all");
    assert_eq!(reaper.outstanding(), 0);
}

/// (M2 A4, @engine-architect's (c)) A replica's teardown leaves no job thread running: a threaded replica whose job
/// swapped (its drop handed the thread to the reaper) drops, and its reaper then holds no thread, every one joined.
/// Red without the teardown's join: the swapped job's thread is still held.
#[test]
fn a_replica_s_teardown_joins_its_job_threads() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_threaded_reruns(None).with_swaps(15);
    drive(&mut live, &mut s, 160, Some(0), None);
    s.add(late.expect("held back"));
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 2_000 {
        present += 2;
        live.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(live.reruns().swaps, 1, "{:?}", live.reruns());
    let reaper = live.reaper();
    assert!(reaper.held() >= 1, "the swapped job's thread went to the reaper");
    drop(live);
    assert_eq!(reaper.held(), 0, "every job thread joined with the replica");
}

/// A change above a threaded job's feed is the job's own, not a follow-up's (the history fetch's post-swap hitch: each
/// entry the fetch brought in ahead of its job queued a follow-up from the history's base, which re-ran the whole span
/// and noted ~99,000 records on the live thread at its swap). A late push at 60 starts a threaded job; while its feed
/// is still below 402, the push at 402 arrives late too. The job hasn't been fed 402, so it reads the push when its
/// feed gets there: no follow-up, one swap, and the root a replica given both pushes on time has. Red without the
/// unfed-change return in `rerun_queue`: a threaded job can't rewind, so the push at 402 waits as a follow-up.
#[test]
fn a_change_above_a_threaded_job_s_feed_is_the_job_s_own_not_a_follow_up() {
    const END: u64 = 1_000;
    let (live, mut s, late) = small_pit(END, 16, 10_000, Some(0), Some(60));
    let second = s.entries.remove(&Frame(402)).expect("a push at 402");
    let mut live = live.with_threaded_reruns(None).with_swaps(15);
    drive(&mut live, &mut s, 600, Some(0), None);
    s.add(late.expect("the push at 60, held back"));
    let mut present = 600;
    while live.rerun_reads().is_none() && present < 700 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let (fed, _) = live.rerun_reads().expect("the push at 60 started a job");
    assert!(fed <= Frame(402), "the job's feed is still at or below 402: {fed:?}");
    for e in second {
        s.add(e);
    }
    present += 2;
    live.advance(Frame(present), &mut s);
    let (_, followup) = live.rerun_reads().expect("the job still runs");
    assert_eq!(followup, None, "the push at 402, above the feed, is the job's own");
    // At 3,000 the present waits for the job: on a loaded PC the job is slower than these frames go by.
    let give_up = Instant::now() + Duration::from_secs(120);
    while (live.reruns().swaps == 0 || live.rerun_reads().is_some()) && Instant::now() < give_up {
        present = (present + 2).min(3_000);
        live.advance(Frame(present), &mut s);
        std::thread::sleep(Duration::from_millis(1));
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.followups, counts.failed), (1, 0, 0), "one job, one swap: {counts:?}");
    // The floor sat at the present (no window): it gets one, on both, so the roots stepped from here on are kept.
    let (mut oracle, mut all, _) = small_pit(END, 16, 10_000, Some(0), None);
    drive(&mut oracle, &mut all, present, Some(0), None);
    let end = (present.max(END) + 4 * K) / K * K;
    for r in [&mut live, &mut oracle] {
        r.set_on_loop_cap(8 * K);
    }
    live.advance(Frame(end), &mut s);
    oracle.advance(Frame(end), &mut all);
    let at = Frame(end - 2 * K);
    let want = oracle.live_root(at);
    assert!(want.is_some(), "the oracle's root at {at:?}");
    assert_eq!(live.live_root(at), want, "the root with both pushes on time, at {at:?}");
    assert_eq!(live.faults(), 0);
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

/// Seen in a session: a player came back after two minutes, nothing settled (the horizon stands at 0), and the others' actions
/// kept arriving 20 s late, one after the other. A swap handed over only the copy's newest 8 states, one a second, so each of
/// them was re-run from the horizon, a little further back every time. Each is re-run from a state of about its own age now,
/// and the live line ends at the oracle's state. Red with the newest 8 alone in the copy, and with the newest 16 alone
/// where the swap puts them.
#[test]
fn a_late_change_is_re_run_from_near_it_though_nothing_has_settled_for_long() {
    const LATE: u64 = 1200;
    const TO: u64 = 4800;
    let (live, mut s, first) = small_pit(TO, 600, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    let mut pieces: Vec<(u64, Vec<SignedEntry>)> = (0..10)
        .map(|n| 1500 + 120 * n)
        .map(|f| (f, s.entries.remove(&Frame(f)).expect("a push every 6 frames")))
        .collect();
    drive(&mut live, &mut s, 2400, Some(0), None);
    live.set_on_loop_cap(16);
    // The re-run of `late`, brought now, with the present moving on 2 frames each fourth advance. The present after it.
    let bring = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, late: Vec<SignedEntry>, mut at: u64| {
        let swaps = live.reruns().swaps;
        late.into_iter().for_each(|e| s.add(e));
        for n in 0..4_000 {
            at += if n % 4 == 0 { 2 } else { 0 };
            live.advance(Frame(at), s);
            if live.reruns().swaps > swaps && live.rerun_idle() {
                return at;
            }
        }
        panic!("no swap by {at}: {:?}", live.reruns());
    };
    let mut at = bring(&mut live, &mut s, vec![first.expect("held back")], 2400);
    let mut runs = Vec::new();
    for (f, late) in pieces.drain(..) {
        while at < f + LATE {
            at += 2;
            live.advance(Frame(at), &mut s);
        }
        let age = at - f;
        at = bring(&mut live, &mut s, late, at);
        runs.push((f, age, live.last_rerun().expect("swapped").base.0));
    }
    println!("changes, their ages and where their re-runs began: {runs:?}; {:?}", live.reruns());
    for (f, age, base) in &runs {
        assert!(base <= f && f - base <= age / 2 + 60, "the change at {f}, {age} old, re-ran from {base}: {runs:?}");
    }
    assert_eq!((live.faults(), live.reruns().no_base), (0, 0), "{:?}", live.reruns());
    let (mut oracle, mut all, _) = small_pit(TO, 600, 10_000, None, None);
    let end = (at / K + 2) * K;
    live.advance(Frame(end), &mut s);
    oracle.advance(Frame(end), &mut all);
    assert_eq!(live.vector(), oracle.vector());
    assert_eq!(live.grid_root(Frame(end)), oracle.grid_root(Frame(end)), "the oracle's line at {end}");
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

/// The same with a local script (logic.md 7.5; world-model.md 7.9), whose version is current in the commit's own entry.
/// Such an entry can re-key rows, which writes tables no masked record names; this one, a first version, re-keys none,
/// but it is what makes the world scripted. The job notes it at the commit's frame, before the attestations that would
/// activate a shared one, and starts again whole. Red: `PeWorld::scripted` counting shared modules only.
#[test]
fn a_late_local_commit_ends_its_masked_job_at_its_own_frame() {
    let mut lane = lanes(true);
    (lane.late_commit, lane.late_local) = (true, true);
    let (whole, _, faults_off) = run_lane(false, &lane);
    let (masked, reports, faults_on) = run_lane(true, &lane);
    let [r] = reports.as_slice() else { panic!("one masked job: {reports:?}") };
    assert_eq!(r.refused, None, "it started masked: {r:?}");
    let at = r.violation.and_then(|(v, f)| (v == pe_replica::l4mask::Violation::Scripted).then_some(f));
    assert!(at.is_some_and(|f| f >= Frame(100) && f <= Frame(101)), "noted at the commit's frame: {r:?}");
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
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
    };
    let mut world = m1_session(&session, BlobStore::default()).expect("the plane");
    // The masked job is compared with a whole one, and only by id has it a root.
    world.go_by_cell(false);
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
        let body = RigidBody {
            kind: body_kind::DYNAMIC,
            friction: 0.8,
            gravity_scale: 1.0,
            may_sleep: 1,
            ..RigidBody::STATIC_DEFAULT
        };
        world.insert(id, body).expect("its body");
        let shape = pe_world::components::Collider {
            kind: pe_world::components::shape_kind::BOX,
            // Heavy enough to stand on (pe-physics' `heavy_mass`, 40 kg): 144 kg.
            density: 500.0,
            own_density: 1,
            size: [0.6, 0.1, 0.6],
            ..pe_world::components::Collider::default()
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
        let body = RigidBody {
            kind: body_kind::DYNAMIC,
            friction: 0.6,
            gravity_scale,
            may_sleep: 1,
            grabbable: 1,
            ..RigidBody::STATIC_DEFAULT
        };
        world.insert(id, body).expect("a body");
        let shape = pe_world::components::Collider {
            kind: pe_world::components::shape_kind::BOX,
            density: 10.0,
            own_density: 1,
            size: [0.2; 3],
            ..pe_world::components::Collider::default()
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
/// afterwards (`grid_root`) leaves the log's record there the copy's. M2 F6 E: the swap now puts the copy's roots in
/// the live map between the late entry and T (5df441958), so no cut there is owed any more: each answers the copy's
/// root, and asking leaves the record as it was. Red: the record written as any owed root's is (the old line's in the
/// new line's log). Since piece B (main), a masked copy roots only signature frames: a frame it passed without one
/// answers none.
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
    let mut asked = Vec::new();
    for c in (1..=t.0.div_ceil(K)).map(|n| Frame(n * K)).filter(|&c| c > Frame(100) && c < t) {
        let before = live.root_log_record(c);
        // The copy's root where it passed one; since F6 piece B a masked copy roots only signature frames, and a frame
        // without one answers none, never an owed root from the replaced line's keys.
        let root = live.live_root(c);
        assert_eq!(live.grid_root(c), root, "at {c:?}, below T {t:?}");
        assert_eq!(live.root_log_record(c), before, "the record at {c:?}, below T {t:?}, stays the copy's");
        asked.push(c);
    }
    assert!(asked.contains(&Frame(168)), "the cut at 168 was asked: {asked:?}");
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
    use pe_world::components::Standard;
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    let run = |masked: bool| {
        let (live, mut s, late, boxes) = plane_pit(masked, &[0, 3], None, None, &[0, 3], None);
        let paint = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Standard::default() };
        let row = Row {
            component: <Standard as pe_sim::Component>::ID,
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
    use pe_world::components::Standard;
    use pe_world::edit::{Actor, Op, Row, Target, Transaction};
    let run = |masked: bool| {
        let (live, mut s, late, _) = plane_pit(masked, &[3], None, None, &[3], None);
        let hand = PLANE_HAND.with(|h| h.get()).expect("member 3's hand");
        let paint = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Standard::default() };
        let row = Row {
            component: <Standard as pe_sim::Component>::ID,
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
    use pe_world::components::Standard;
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
                component: <Standard as pe_sim::Component>::ID,
                instance: 0,
                bytes: bytemuck::bytes_of(&Standard::default()).to_vec(),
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

/// Resting ball 6 (parked) sits under a bodiless group (copy-side: no body owns it), made on time by member 2 at 1 and 2.
/// The late entry is member 1's Create of a bodiless node as the group's last child, at 100. No record names a sibling
/// (world-model.md 3.3), so ball 6 has nothing to do with it and stays where it is: nothing joins. Until 2026-12-24 its record
/// named the one after it, and it was stepped again. Every root and the end equal the whole run's.
#[test]
fn a_late_create_beside_a_parked_ball_under_a_group_leaves_the_ball_alone() {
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
    assert!(r.joins.is_empty(), "ball 6 stays parked: {r:?}");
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

/// (M2 F6, @engine-architect's question on row 5's C-Desynced window) A late lane released while frames above it get
/// signed: this member (the push at 60 late, released at 160, its re-run swapped in) and a never-late one sign every cut
/// frame with the floor moving by time. Wherever the two signed the same set at a frame (the same heads digest), their
/// roots are the same, before the swap and after it: the pair reads `CatchingUp` where the sets differ, never
/// `Desynced`.
#[test]
fn a_late_lane_signed_over_never_pairs_one_set_with_two_roots() {
    let (live, mut s, late) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
    let mut live = live.with_reruns().with_swaps(15);
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, Some(0), None, K);
    live.set_on_loop_cap(K);
    oracle.set_on_loop_cap(K);
    let mut late = late;
    let (mut mine, mut theirs): (Vec<pe_seams::SigPoint>, Vec<pe_seams::SigPoint>) = (Vec::new(), Vec::new());
    for f in (2..=360).step_by(2) {
        if f == 160 {
            s.add(late.take().expect("held back"));
        }
        live.advance(Frame(f), &mut s);
        oracle.advance(Frame(f), &mut all);
        mine.extend(pe_seams::Replica::sig_points_due(&mut live, None, 64, &s));
        theirs.extend(pe_seams::Replica::sig_points_due(&mut oracle, None, 64, &all));
    }
    assert!(live.reruns().swaps >= 1, "the late lane's job swapped in: {:?}", live.reruns());
    let mut same = 0;
    for q in &mine {
        for o in theirs.iter().filter(|o| o.frame == q.frame && o.digest == q.digest) {
            same += 1;
            assert_eq!(q.root, o.root, "frame {:?}: one set, two roots", q.frame);
        }
    }
    let differ = mine.iter().filter(|q| theirs.iter().any(|o| o.frame == q.frame && o.digest != q.digest)).count();
    eprintln!(
        "MEASURED {} signed here, {same} frames with the same set (roots equal), {differ} with another set",
        mine.len()
    );
    assert!(same > 0, "some frames compared: {} here, {} there", mine.len(), theirs.len());
}

/// Signs every cut frame with the floor `K` frames behind, advancing 2 frames at a time from `from` to `to`, adding
/// `arrive` to the source at its frame: what it signed, by frame.
fn sign_through(
    live: &mut ReplicaImpl<PeWorld>,
    s: &mut Source,
    from: u64,
    to: u64,
    mut arrive: Option<(u64, SignedEntry)>,
) -> BTreeMap<Frame, pe_seams::SigPoint> {
    let mut signed = BTreeMap::new();
    for f in (from..=to).step_by(2) {
        if let Some((at, e)) = arrive.take_if(|(at, _)| *at <= f) {
            let _ = at;
            s.add(e);
        }
        live.advance(Frame(f), s);
        signed.extend(pe_seams::Replica::sig_points_due(live, None, 64, &*s).into_iter().map(|q| (q.frame, q)));
    }
    signed
}

/// M2 F6 E (@engine-architect's condition 1 on the hole rule): an entry the source declares void and never serves
/// (back-stamped, say) while its chain goes on is a filled place, not a hole: signing goes on above it, with the
/// roots of the set without it. The same source without the declaration leaves the frames above it unsigned (a hole,
/// waiting for the entry). Red without `voided_on`: nothing signed past the void.
#[test]
fn a_voided_entry_below_a_chain_s_head_is_no_hole_and_signing_goes_on() {
    let (live, mut s, held) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
    let held = held.expect("the entry at 60");
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(K);
    let (blind, mut b, _) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
    let mut blind = blind.with_reruns().with_swaps(15);
    blind.set_on_loop_cap(K);
    s.voids.insert(held.id(), pe_seams::agree::VoidReason::BackStamped);
    s.voided_seqs.insert((held.entry.chain, held.entry.seq));
    let signed = sign_through(&mut live, &mut s, 2, 360, None);
    let unsigned = sign_through(&mut blind, &mut b, 2, 360, None);
    let (mut oracle, mut all, _) = small_pit_signing(400, 16, 10_000, None, Some(60), K);
    oracle.advance(Frame(360), &mut all);
    // The hole opens where its chain steps on: the same member's next push, at 84.
    let past: Vec<&pe_seams::SigPoint> = signed.values().filter(|q| q.frame > Frame(84)).collect();
    assert!(past.len() > 20, "signing goes on past the void: {} frames", past.len());
    for q in past {
        assert_eq!(oracle.grid_root(q.frame), Some(q.root), "the set without it at {:?}", q.frame);
    }
    assert!(unsigned.keys().all(|f| *f <= Frame(84)), "undeclared, a hole: {:?}", unsigned.keys().last());
    assert_eq!((live.sig_counts().stale_holes, blind.sig_counts().stale_holes), (0, 0), "6 s: none stale");
}

/// (The full review's recovery finding 1, the readmission gap) An entry the source's member filter holds and never
/// serves (written by a member while it was removed) under its chain's later served entries (the member readmitted, writing
/// on) is a filled place, not a hole: signing goes on above it, with the roots of the set without it, and no hole goes
/// stale past `T_join` (30 s). The same source without the hold declared leaves the frames above it unsigned and counts
/// a stale hole: the bug, where pairs stop comparing for the rest of the chain's history. Red on main (no `held_on`):
/// nothing signed past the held place. The hold is checked place by place: a hold declared on another seq of the chain
/// (one the state stepped) fills nothing (a count would trade it for the missing one).
#[test]
fn a_held_entry_below_a_readmitted_member_s_head_is_no_hole_and_signing_goes_on() {
    let to = 2300;
    let (live, mut s, held) = small_pit_signing(to, 16, 10_000, Some(0), Some(60), K);
    let held = held.expect("the entry at 60");
    let (chain, seq) = (held.entry.chain, held.entry.seq);
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(K);
    s.held_seqs.insert((chain, seq));
    let (blind, mut b, _) = small_pit_signing(to, 16, 10_000, Some(0), Some(60), K);
    let mut blind = blind.with_reruns().with_swaps(15);
    blind.set_on_loop_cap(K);
    // The hold declared on the chain's next seq, which the state steps (the member's push at 84): no place filled.
    let (other, mut o, _) = small_pit_signing(to, 16, 10_000, Some(0), Some(60), K);
    let mut other = other.with_reruns().with_swaps(15);
    other.set_on_loop_cap(K);
    o.held_seqs.insert((chain, seq + 1));
    let signed = sign_through(&mut live, &mut s, 2, to, None);
    let unsigned = sign_through(&mut blind, &mut b, 2, to, None);
    let traded = sign_through(&mut other, &mut o, 2, to, None);
    let (mut oracle, mut all, _) = small_pit_signing(to, 16, 10_000, None, Some(60), K);
    oracle.advance(Frame(360), &mut all);
    // The hole opens where its chain steps on: the same member's next push, at 84.
    let past: Vec<&pe_seams::SigPoint> = signed.values().filter(|q| q.frame > Frame(84)).collect();
    assert!(past.len() > 100, "signing goes on past the held place: {} frames", past.len());
    assert!(signed.keys().any(|f| *f > Frame(2160)), "still signing past T_join: {:?}", signed.keys().last());
    for q in past.iter().filter(|q| q.frame <= Frame(360)) {
        assert_eq!(oracle.grid_root(q.frame), Some(q.root), "the set without it at {:?}", q.frame);
    }
    assert_eq!(live.sig_counts().stale_holes, 0, "no false stale hole past T_join");
    assert!(unsigned.keys().all(|f| *f <= Frame(84)), "undeclared, a hole: {:?}", unsigned.keys().last());
    assert_eq!(blind.sig_counts().stale_holes, 1, "undeclared, it goes stale once");
    assert!(
        traded.keys().all(|f| *f <= Frame(84)),
        "a hold on another place fills nothing: {:?}",
        traded.keys().last()
    );
}

/// (Recovery finding 1's control: an earlier `Admit` arrives later, so the held entry is served after all) The source
/// stops holding it and serves it, reporting the change from its stamp: the records over the place wait for the
/// re-run (no hold declared there any more), whose swap records the frames again with the entry in, and signing goes
/// on with the roots of a replica that always had it.
#[test]
fn a_held_entry_served_after_all_is_stepped_and_signing_goes_on_with_it() {
    let (live, mut s, held) = small_pit_signing(1400, 16, 10_000, Some(0), Some(60), K);
    let held = held.expect("the entry at 60");
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(K);
    s.held_seqs.insert((held.entry.chain, held.entry.seq));
    let before = sign_through(&mut live, &mut s, 2, 600, None);
    assert!(before.keys().any(|f| *f > Frame(400)), "held: signing goes on: {:?}", before.keys().last());
    // Served after all: no longer held, and in the source at its stamp (the change reported from there).
    s.held_seqs.clear();
    let after = sign_through(&mut live, &mut s, 602, 1400, Some((602, held)));
    assert!(live.reruns().swaps >= 1, "its re-run swapped in: {:?}", live.reruns());
    let (mut oracle, mut all, _) = small_pit_signing(1400, 16, 10_000, Some(0), None, K);
    oracle.set_on_loop_cap(K);
    let theirs = sign_through(&mut oracle, &mut all, 2, 1400, None);
    let late: Vec<&pe_seams::SigPoint> = after.values().filter(|q| q.frame > Frame(84)).collect();
    assert!(!late.is_empty(), "signing goes on with it");
    let mut same = 0;
    for q in late {
        if let Some(t) = theirs.get(&q.frame).filter(|t| t.digest == q.digest) {
            assert_eq!(t.root, q.root, "the root of the set with it at {:?}", q.frame);
            same += 1;
        }
    }
    assert!(same > 0, "some frames compared with a replica that always had it");
    assert_eq!(live.sig_counts().stale_holes, 0);
}

/// The frame the 1c-1 rows' late change arrives at, long after the 60 and 66 it is stamped at.
const CAME: u64 = 800;

/// A chain of member 1's beside its usual one, as a return after a long absence leaves it (M3 A8): entry `n` pushes the
/// ball the pit's push at `like[n]` does, stamped at `at[n]`.
fn side_chain(s: &Source, at: &[u64], like: &[u64]) -> Vec<SignedEntry> {
    chain_of(s, 1, at, like)
}

/// [`side_chain`] as member 1's chain number `n`.
fn chain_of(s: &Source, n: u32, at: &[u64], like: &[u64]) -> Vec<SignedEntry> {
    let mut b = EntryBuilder::on_chain(&keys(), 1, LINE, n);
    let push = |f: &u64| s.entries[&Frame(*f)][0].entry.payload.clone();
    at.iter().zip(like).map(|(at, like)| b.next(Class::Input, Frame(*at), push(like))).collect()
}

/// The pushed pit whose source tells its paths, with `first` served from the start.
fn path_pit(to: u64, first: &dyn Fn(&Source) -> Vec<SignedEntry>) -> (ReplicaImpl<PeWorld>, Source) {
    let (live, mut s, _) = small_pit_signing(to, 16, 10_000, Some(0), None, K);
    s.tells_path = true;
    for e in first(&s) {
        s.add(e);
    }
    s.changed = None;
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(K);
    (live, s)
}

type Signed = BTreeMap<Frame, pe_seams::SigPoint>;

/// Signs through to `CAME`, makes the late change, and goes on to `to`: what was signed while its re-run ran, and what
/// was signed after its swap.
fn sign_over_a_re_run(
    live: &mut ReplicaImpl<PeWorld>,
    s: &mut Source,
    to: u64,
    change: impl FnOnce(&mut Source),
) -> (Signed, Signed) {
    sign_over_from(live, s, 2, CAME, to, change)
}

/// [`sign_over_a_re_run`] going on from `from`, the change made at `came`.
fn sign_over_from(
    live: &mut ReplicaImpl<PeWorld>,
    s: &mut Source,
    from: u64,
    came: u64,
    to: u64,
    change: impl FnOnce(&mut Source),
) -> (Signed, Signed) {
    sign_through(live, s, from, came, None);
    let swaps = live.reruns().swaps;
    change(s);
    let (mut during, mut after) = (Signed::new(), Signed::new());
    for f in (came + 2..=to).step_by(2) {
        let points = live_points(live, s, f);
        if live.reruns().swaps == swaps { during.extend(points) } else { after.extend(points) }
    }
    assert!(live.reruns().swaps > swaps, "the late change's re-run swapped in: {:?}", live.reruns());
    assert_eq!(live.sig_counts().stale_holes, 0, "nothing the re-run brings in counts as a stale hole");
    (during, after)
}

/// Each of `signed` above frame 100 is what `with`, signing the same frames, signed: the same set and root. How many.
fn assert_signed_as(signed: &Signed, with: &Signed, why: &str) -> usize {
    let above: Vec<_> = signed.values().filter(|q| q.frame > Frame(100)).collect();
    for q in &above {
        let t = with.get(&q.frame).unwrap_or_else(|| panic!("{why}: {:?} not signed by the other", q.frame));
        assert_eq!((q.digest, q.root), (t.digest, t.root), "{why}: at {:?}", q.frame);
    }
    above.len()
}

/// M3 A8, 1c-1: a late change that only adds entries past the end of a chain the live line applied nothing more of (a
/// returner's work while away, on a chain of its own) doesn't stop the signing while its re-run runs. The live line's
/// heads say what it lacks, so it signs the smaller set with that set's roots, as a replica that never heard of the
/// entries does: two members that both wait for the re-run go on comparing. After the swap it signs the set with
/// them. Red before the hold was narrowed: nothing signed above frame 60 until the swap.
#[test]
fn a_late_chain_of_its_own_doesn_t_stop_signing_while_its_re_run_runs() {
    let to = 1_400;
    let away = |s: &Source| side_chain(s, &[60, 66], &[66, 72]);
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    let (during, after) = sign_over_a_re_run(&mut live, &mut s, to, |s| {
        for e in away(s) {
            s.add(e);
        }
    });
    let (mut without, mut w) = path_pit(to, &|_| Vec::new());
    let without = sign_through(&mut without, &mut w, 2, to, None);
    let (mut with, mut w) = path_pit(to, &away);
    let with = sign_through(&mut with, &mut w, 2, to, None);
    let n = assert_signed_as(&during, &without, "while the re-run runs");
    assert!(n > 10 && during.keys().any(|f| *f > Frame(CAME)), "signing goes on meanwhile: {n} points");
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
    let differ = during.values().filter(|q| with.get(&q.frame).is_some_and(|t| t.digest == q.digest)).count();
    assert_eq!(differ, 0, "the smaller set never reads as the whole one");
}

/// Whoever takes in a whole signed world was there already, so their rounds wait for nothing that is still coming. Red with every world that comes from somebody else waiting.
#[test]
fn after_an_import_nothing_waits_for_what_was_done_before() {
    let to = 1_400;
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    sign_through(&mut live, &mut s, 2, 100, None);
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    donor.advance(Frame(100), &mut d);
    let c = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &c);
    let (e, root) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
    assert_eq!(live.loads(), (false, None));
}

/// The same on a state that didn't step all of its own entries (@fable-reviewer's ask): what each chain's next entry
/// links to has to come with it. After an import, the first live entry of each of the pit's chains links to the
/// import's head. A late chain's re-run doesn't stop the signing then either. Red if the import's heads aren't linked:
/// nothing signed while the re-run runs.
#[test]
fn after_an_import_a_late_chain_doesn_t_stop_signing_while_its_re_run_runs() {
    let to = 1_400;
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    sign_through(&mut live, &mut s, 2, 100, None);
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    donor.advance(Frame(100), &mut d);
    let c = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &c);
    let (e, root) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
    let late = |s: &Source| side_chain(s, &[120, 126], &[66, 72]);
    let (during, after) = sign_over_from(&mut live, &mut s, e.0 + 2, CAME, to, |s| {
        for e in late(s) {
            s.add(e);
        }
    });
    let (mut without, mut w) = path_pit(to, &|_| Vec::new());
    let without = sign_through(&mut without, &mut w, 2, to, None);
    let (mut with, mut w) = path_pit(to, &late);
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(during.keys().any(|f| *f > Frame(CAME)), "signing goes on meanwhile: {:?}", during.keys().last());
    assert!(assert_signed_as(&during, &without, "while the re-run runs") > 10);
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
}

/// And after a world taken from another player: a history job from the donor's image at 48 swaps in, its copy's links
/// with it, then the late chain comes.
#[test]
fn after_a_world_taken_a_late_chain_doesn_t_stop_signing_while_its_re_run_runs() {
    let to = 1_400;
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    sign_through(&mut live, &mut s, 2, 160, None);
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    donor.advance(Frame(160), &mut d);
    let c48 = cut_at(&d, 5_000, 48);
    let import = full_import(&mut donor, &mut d, &c48);
    let (g, root) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.rerun_from_signed(g, root, import, &s), Ok(root), "the job is based");
    let mut present = 160;
    while live.reruns().history_swaps == 0 && present < 600 {
        present += 2;
        live_points(&mut live, &mut s, present);
    }
    assert_eq!(live.reruns().history_swaps, 1, "the world is taken: {:?}", live.reruns());
    let late = |s: &Source| side_chain(s, &[120, 126], &[66, 72]);
    let (during, after) = sign_over_from(&mut live, &mut s, present + 2, CAME, to, |s| {
        for e in late(s) {
            s.add(e);
        }
    });
    let (mut without, mut w) = path_pit(to, &|_| Vec::new());
    let without = sign_through(&mut without, &mut w, 2, to, None);
    let (mut with, mut w) = path_pit(to, &late);
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(during.keys().any(|f| *f > Frame(CAME)), "signing goes on meanwhile: {:?}", during.keys().last());
    assert!(assert_signed_as(&during, &without, "while the re-run runs") > 10);
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
}

/// And after an ordinary re-run's swap: a second return's chain comes once the first one's work is in. The swapped
/// copy brought its links, so the live line signs the set with the first and without the second meanwhile.
#[test]
fn after_a_swap_a_second_late_chain_doesn_t_stop_signing_while_its_re_run_runs() {
    let (mid, came, to) = (1_400, 1_500, 2_200);
    let first = |s: &Source| side_chain(s, &[60, 66], &[66, 72]);
    let second = |s: &Source| chain_of(s, 2, &[1_000, 1_006], &[78, 84]);
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    sign_over_a_re_run(&mut live, &mut s, mid, |s| {
        for e in first(s) {
            s.add(e);
        }
    });
    let (during, after) = sign_over_from(&mut live, &mut s, mid + 2, came, to, |s| {
        for e in second(s) {
            s.add(e);
        }
    });
    let (mut without, mut w) = path_pit(to, &first);
    let without = sign_through(&mut without, &mut w, 2, to, None);
    let (mut with, mut w) = path_pit(to, &|s| [first(s), second(s)].concat());
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(during.keys().any(|f| *f > Frame(came)), "signing goes on meanwhile: {:?}", during.keys().last());
    assert!(assert_signed_as(&during, &without, "while the re-run runs") > 10);
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
}

/// M3 A8, 1c-1: a donor serves its live line over such a late change while the re-run runs, so nobody waits for the
/// long re-run to join: a state after the change arrived, with the heads and root of the set without it. One whose
/// head names a late entry (the chain goes on at 820) is never served above the entry. Red before: every state offered
/// lay below frame 61 until the swap. With the offering half switched off (`SERVE_OVER_LATE`), that is what it must do.
#[test]
fn a_donor_serves_its_live_line_while_a_late_chain_s_re_run_runs() {
    use pe_seams::HoldAt;
    let to = 1_000;
    // What a donor offers at or above `CAME + 16` on each cut while the re-run runs.
    let offers = |late: &dyn Fn(&Source) -> Vec<SignedEntry>| {
        let (mut live, mut s) = path_pit(to, &|_| Vec::new());
        sign_through(&mut live, &mut s, 2, CAME, None);
        for e in late(&s) {
            s.add(e);
        }
        let mut held = Vec::new();
        for f in (CAME + 8..=CAME + 80).step_by(K as usize) {
            live.advance(Frame(f), &mut s);
            assert_eq!(live.reruns().swaps, 0, "the re-run is still running at {f}");
            if let HoldAt::Held(at, root, heads) = live.hold_within(Frame(f), Some(Frame(CAME + 16)), &s) {
                held.push((at, root, heads));
            }
        }
        (held, late(&s)[0].entry.chain)
    };
    let (held, chain) = offers(&|s| side_chain(s, &[60, 66], &[66, 72]));
    let at: Vec<Frame> = held.iter().map(|h| h.0).collect();
    if !pe_replica::SERVE_OVER_LATE {
        assert_eq!(at, vec![], "switched off, and offered all the same");
        return;
    }
    assert!(at.len() >= 5, "served meanwhile: {at:?}");
    let (mut without, mut w) = path_pit(to, &|_| Vec::new());
    without.advance(Frame(to), &mut w);
    for (at, root, heads) in &held {
        assert!(heads.iter().all(|h| h.chain != chain), "the heads leave the late chain out at {at:?}");
        assert_eq!(without.root_of_set(*at, heads, &w), Ok(*root), "the set without it at {at:?}");
    }
    let (held, _) = offers(&|s| side_chain(s, &[60, 66, 820], &[66, 72, 78]));
    assert!(held.iter().all(|(at, ..)| *at <= Frame(820)), "served over a hole: {:?}", held.last().map(|h| h.0));
}

/// (M3 A8, 1c-4) What a member tells the others of its merge: while a late chain's re-run runs, the live line has none of that
/// chain, and names the frames still to go; once it is in, it has it all.
#[test]
fn the_live_line_says_what_a_re_run_has_yet_to_bring_in() {
    let to = 1_400;
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    sign_through(&mut live, &mut s, 2, CAME, None);
    let late = side_chain(&s, &[60, 66], &[66, 72]);
    let chain = late[0].entry.chain;
    let head = |l: &pe_seams::LiveLine| l.heads.iter().find(|(c, _)| *c == chain).map(|(_, seq)| *seq);
    let before = live.live_line(&s).expect("it can tell");
    assert_eq!((head(&before), before.pending, before.left, before.lost), (None, false, 0, false));
    assert!(!before.heads.is_empty(), "the pit's own chains");
    for e in late {
        s.add(e);
    }
    let mut f = CAME + K;
    live.advance(Frame(f), &mut s);
    let during = live.live_line(&s).expect("it can tell");
    assert!(head(&during).is_none() && during.pending && during.left > 0, "{during:?}");
    assert!(during.restarts > before.restarts && during.lacked.is_empty(), "{during:?}");
    // Two frames at a time: the re-run steps 8 an advance, so at 8 it would never come closer.
    while f < to && live.live_line(&s).is_some_and(|l| l.pending) {
        f += 2;
        live.advance(Frame(f), &mut s);
    }
    let after = live.live_line(&s).expect("it can tell");
    assert_eq!((head(&after), after.pending, after.left), (Some(2), false, 0), "at {f}");
}

/// (M3 A8, 1c-4) The driver knows from another member's report of a kick at 200 that this world lacks: nothing is signed or
/// served from there up, until the driver says it is settled. Red with the driver's word left out.
#[test]
fn a_kick_known_from_a_report_stops_signing_and_serving_from_its_frame() {
    use pe_seams::HoldAt;
    let to = 1_000;
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    live.hold_members_from(Some(Frame(200)));
    let held = sign_through(&mut live, &mut s, 2, CAME, None);
    assert!(!held.is_empty() && held.keys().all(|f| *f < Frame(200)), "signed over it: {:?}", held.keys().last());
    let offer = live.hold_within(Frame(CAME), Some(Frame(200)), &s);
    assert!(!matches!(offer, HoldAt::Held(..)), "served over it");
    live.hold_members_from(None);
    let after = sign_through(&mut live, &mut s, CAME + 2, to, None);
    assert!(after.keys().any(|f| *f > Frame(CAME)), "signs again: {:?}", after.keys().last());
    assert!(matches!(live.hold_within(Frame(to), Some(Frame(200)), &s), HoldAt::Held(..)), "serves again");
}

/// The control: the same late entries on a chain that goes on with an entry applied on time (820). Above it the live
/// line's head names them, so nothing is signed there until the swap.
#[test]
fn a_late_entry_under_its_chain_s_applied_head_stops_signing_until_its_swap() {
    let to = 1_400;
    let late = |s: &Source| side_chain(s, &[60, 66, 820], &[66, 72, 78]);
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    let (during, after) = sign_over_a_re_run(&mut live, &mut s, to, |s| {
        for e in late(s) {
            s.add(e);
        }
    });
    let (mut with, mut w) = path_pit(to, &late);
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(during.keys().all(|f| *f <= Frame(820)), "signed over the hole: {:?}", during.keys().last());
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
}

/// The control @engine-architect asked for: a fork's choice below the floor. The source drops the branch the live line
/// applied (seq 1 at 60) for the winning one, whose next entry (seq 2 at 820) is then applied live: head and count
/// agree there, and the set is wrong. Nothing above the change is signed until the swap.
#[test]
fn a_branch_switched_below_the_floor_stops_signing_until_its_swap() {
    let to = 1_400;
    let losing = |s: &Source| side_chain(s, &[60], &[66]);
    let winning = |s: &Source| side_chain(s, &[60, 820], &[72, 78]);
    let (mut live, mut s) = path_pit(to, &losing);
    let (during, after) = sign_over_a_re_run(&mut live, &mut s, to, |s| {
        let (old, new) = (losing(s), winning(s));
        s.take_out(old[0].id());
        for e in new {
            s.add(e);
        }
    });
    let (mut with, mut w) = path_pit(to, &winning);
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(during.keys().all(|f| *f <= Frame(60)), "signed a switched branch: {:?}", during.keys());
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
}

/// The same switch once the source has pruned the place (@engine-architect's point on 1c-1: what it can't answer must never
/// pass by default): the winning branch is seq 1 alone, so nothing tells but the change itself, and the source names no
/// entry there any more by the next signature. A long re-run outlasts the trim, so this is the ordinary case for a long
/// absence. Red without `left_path`'s note: signed as if the losing branch were the set.
#[test]
fn a_switched_branch_the_source_then_prunes_stops_signing_until_its_swap() {
    let to = 1_400;
    let losing = |s: &Source| side_chain(s, &[60], &[66]);
    let winning = |s: &Source| side_chain(s, &[60], &[72]);
    let (mut live, mut s) = path_pit(to, &losing);
    sign_through(&mut live, &mut s, 2, CAME, None);
    let (old, new) = (losing(&s), winning(&s));
    s.take_out(old[0].id());
    s.add(new[0].clone());
    let mut during = live_points(&mut live, &mut s, CAME + 2);
    s.pruned_below = Frame(CAME - 60);
    for f in (CAME + 4..=CAME + 80).step_by(2) {
        during.extend(live_points(&mut live, &mut s, f));
    }
    assert_eq!(live.reruns().swaps, 0, "the re-run is still running");
    assert!(during.keys().all(|f| *f <= Frame(60)), "signed a switched branch: {:?}", during.keys());
}

/// The same where the winning branch is shorter at first (@neon-reviewer): the live line applied 1 to 3 of the losing one,
/// and the winning one's 1 arrives alone, so the place of 3 lies past the path's end. Its 2 to 4 come once the source has
/// pruned those places. Red with only another entry there taken for a switch: signed as if the losing branch were the set.
#[test]
fn a_switch_to_a_shorter_branch_pruned_as_it_grows_stops_signing_until_its_swap() {
    let to = 1_400;
    let losing = |s: &Source| side_chain(s, &[60, 66, 72], &[66, 72, 78]);
    let winning = |s: &Source| side_chain(s, &[60, 68, 74, 80], &[72, 78, 84, 90]);
    let (mut live, mut s) = path_pit(to, &losing);
    sign_through(&mut live, &mut s, 2, CAME, None);
    let (old, new) = (losing(&s), winning(&s));
    for e in &old {
        s.take_out(e.id());
    }
    s.add(new[0].clone());
    let mut during = live_points(&mut live, &mut s, CAME + 2);
    for e in &new[1..] {
        s.add(e.clone());
    }
    s.pruned_below = Frame(CAME - 60);
    for f in (CAME + 4..=CAME + 80).step_by(2) {
        during.extend(live_points(&mut live, &mut s, f));
    }
    assert_eq!(live.reruns().swaps, 0, "the re-run is still running");
    assert!(during.keys().all(|f| *f <= Frame(60)), "signed a switched branch: {:?}", during.keys());
}

/// Who is a member changes near the present while a late chain's re-run runs (a player joins during a long merge): an
/// inline roll-back takes that change, so it holds nothing, and signing goes on with it. Red if any change of membership
/// holds.
#[test]
fn a_membership_change_taken_inline_doesn_t_stop_signing_over_a_re_run() {
    let to = 1_400;
    let away = |s: &Source| side_chain(s, &[60, 66], &[66, 72]);
    let near = |s: &Source| chain_of(s, 2, &[CAME + 8], &[78]);
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    sign_through(&mut live, &mut s, 2, CAME, None);
    for e in away(&s) {
        s.add(e);
    }
    let mut during = Signed::new();
    for f in (CAME + 2..=CAME + 120).step_by(2) {
        if f == CAME + 10 {
            s.add(near(&s).remove(0));
            s.members_from = Some(Frame(CAME + 8));
        }
        during.extend(live_points(&mut live, &mut s, f));
    }
    assert_eq!(live.reruns().swaps, 0, "the re-run is still running");
    let (mut without, mut w) = path_pit(to, &near);
    let without = sign_through(&mut without, &mut w, 2, to, None);
    during.retain(|f, _| *f > Frame(CAME + 10));
    assert!(assert_signed_as(&during, &without, "with the near change, without the late chain") > 5);
}

/// One advance to `f`, and what it signed.
fn live_points(live: &mut ReplicaImpl<PeWorld>, s: &mut Source, f: u64) -> Signed {
    live.advance(Frame(f), s);
    pe_seams::Replica::sig_points_due(live, None, 64, &*s).into_iter().map(|q| (q.frame, q)).collect()
}

/// And a chain that ended long ago (a player who left, or an earlier absence) is pruned the same way without holding
/// anything: the path there can't have changed since, so signing goes on over a later chain's re-run.
#[test]
fn an_old_chain_the_source_pruned_doesn_t_stop_signing_over_a_re_run() {
    let to = 1_400;
    let old = |s: &Source| chain_of(s, 2, &[30, 36], &[66, 72]);
    let (mut live, mut s) = path_pit(to, &old);
    s.pruned_below = Frame(CAME - 60);
    let (during, _) = sign_over_a_re_run(&mut live, &mut s, to, |s| {
        for e in side_chain(s, &[60, 66], &[66, 72]) {
            s.add(e);
        }
    });
    let (mut without, mut w) = path_pit(to, &old);
    let without = sign_through(&mut without, &mut w, 2, to, None);
    assert!(assert_signed_as(&during, &without, "while the re-run runs") > 10);
}

/// The other control: an entry the live line applied that a late kick then holds (seq 1 at 60, under seq 2 at 66). It
/// is no hole, and the head is on the path, but the state holds one entry too many. Nothing above it is signed until the
/// swap, and what is signed after lacks it.
#[test]
fn an_applied_entry_a_late_kick_holds_stops_signing_until_its_swap() {
    let to = 1_400;
    let both = |s: &Source| side_chain(s, &[60, 66], &[66, 72]);
    let (mut live, mut s) = path_pit(to, &both);
    let hold = |s: &mut Source| {
        let e = both(s).remove(0);
        s.take_out(e.id());
        s.held_seqs.insert((e.entry.chain, e.entry.seq));
    };
    let (during, after) = sign_over_a_re_run(&mut live, &mut s, to, hold);
    let (mut with, mut w) = path_pit(to, &both);
    hold(&mut w);
    w.changed = None;
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(during.keys().all(|f| *f <= Frame(60)), "signed a held entry: {:?}", during.keys());
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
}

/// The control for a late change of who is a member (@engine-architect): a kick from 60 arrives at 800, and its re-run
/// waits. It keeps out member 1's entries 2 and 3 (held, never applied here); then another admin lets member 1 in again,
/// and entry 4 of the same chain is applied. Every place below that head is applied or held, so the count agrees, and a
/// member that hasn't heard the kick, with 2 and 3 applied, names the same heads: one set digest, two roots. The source
/// says the membership changed, so nothing from the kick on is signed or served until the swap. Red with that ignored:
/// the wrong root is signed. The kick is stood in for by a push of member 2's, as the source here judges no membership.
#[test]
fn a_late_kick_that_keeps_entries_out_stops_signing_until_its_swap() {
    use pe_seams::HoldAt;
    let to = 1_400;
    let x = |s: &Source| side_chain(s, &[30, 812, 818, 824], &[66, 72, 78, 84]);
    let first = |s: &Source| vec![x(s).remove(0)];
    let kicked = |s: &mut Source| {
        let push = s.entries[&Frame(90)][0].entry.payload.clone();
        s.add(EntryBuilder::on_chain(&keys(), 2, LINE, 1).next(Class::Input, Frame(60), push));
        s.members_from = Some(Frame(60));
        let x = x(s);
        s.held_seqs.extend(x[1..3].iter().map(|e| (e.entry.chain, e.entry.seq)));
        s.add(x[3].clone());
    };
    let (mut live, mut s) = path_pit(to, &first);
    let (during, after) = sign_over_a_re_run(&mut live, &mut s, to, kicked);
    let (mut unaware, mut u) = path_pit(to, &x);
    let unaware = sign_through(&mut unaware, &mut u, 2, to, None);
    let split =
        during.values().filter(|q| unaware.get(&q.frame).is_some_and(|t| t.digest == q.digest && t.root != q.root));
    let split: Vec<Frame> = split.map(|q| q.frame).collect();
    assert!(split.is_empty(), "one set digest, two roots at {split:?}");
    assert!(during.keys().all(|f| *f <= Frame(60)), "signed over a late kick: {:?}", during.keys());
    let (mut with, mut w) = path_pit(to, &first);
    kicked(&mut w);
    (w.changed, w.members_from) = (None, None);
    let with = sign_through(&mut with, &mut w, 2, to, None);
    assert!(assert_signed_as(&after, &with, "after the swap") > 10);
    // Nor served: a donor asked meanwhile offers no state from the kick on.
    let (mut donor, mut d) = path_pit(to, &first);
    sign_through(&mut donor, &mut d, 2, CAME, None);
    kicked(&mut d);
    for f in (CAME + 8..=CAME + 80).step_by(K as usize) {
        donor.advance(Frame(f), &mut d);
        assert_eq!(donor.reruns().swaps, 0, "the re-run is still running at {f}");
        let answer = donor.hold_within(Frame(f), Some(Frame(CAME + 16)), &d);
        assert!(!matches!(answer, HoldAt::Held(..)), "served over a late kick at {f}: {answer:?}");
    }
}

/// (@neon-reviewer) A late kick near the present while a long re-run runs that has read past it: the live line takes it
/// inline and signs on, but the job's copy lacks it, and a follow-up is queued. From the job's swap to the follow-up's the
/// live line lacks the kick, though it lacks none of the entries its heads name: 2 and 3 are held and 4 applied, as in
/// the row above. Nothing is signed in between. Red with the running job's gap forgotten at its swap: one set digest,
/// two roots.
#[test]
fn a_late_kick_a_running_job_read_past_stops_signing_until_the_follow_up_s_swap() {
    const M: u64 = 1_000;
    let to = 1_500;
    let x = |s: &Source| side_chain(s, &[30, M + 12, M + 18, M + 24], &[66, 72, 78, 84]);
    let first = |s: &Source| vec![x(s).remove(0)];
    let late = |s: &mut Source| {
        for e in chain_of(s, 2, &[60, 66], &[66, 72]) {
            s.add(e);
        }
    };
    let (live, mut s) = path_pit(to, &first);
    let mut live = live.with_job_wrapper(read_past);
    sign_through(&mut live, &mut s, 2, CAME, None);
    late(&mut s);
    let (mut before, mut between, mut after, mut ticks) = (Signed::new(), Signed::new(), Signed::new(), 0);
    for f in (CAME + 2..=to).step_by(2) {
        if f == M + 8 {
            let (fed, _) = live.rerun_reads().expect("the long re-run runs");
            assert!(fed > Frame(M), "the job has read past the kick: {fed:?}");
            let push = s.entries[&Frame(90)][0].entry.payload.clone();
            s.add(EntryBuilder::on_chain(&keys(), 2, LINE, 1).next(Class::Input, Frame(M), push));
            s.members_from = Some(Frame(M));
            let x = x(&s);
            s.held_seqs.extend(x[1..3].iter().map(|e| (e.entry.chain, e.entry.seq)));
            s.add(x[3].clone());
            assert_eq!(s.changed, Some(Frame(M)));
        }
        let points = live_points(&mut live, &mut s, f);
        match live.reruns().swaps {
            0 => before.extend(points),
            1 => {
                ticks += 1;
                between.extend(points);
            }
            _ => after.extend(points),
        }
        if f == M + 8 {
            assert_eq!(live.rerun_reads().expect("it runs").1, Some(Frame(M)), "the follow-up has the kick");
        }
    }
    assert!(ticks > 5, "the follow-up ran a while: {ticks} ticks; {:?}", live.reruns());
    assert!(before.keys().any(|f| *f > Frame(M + 24)), "the live line has the kick, and signs on until the swap");
    let (mut unaware, mut u) = path_pit(to, &x);
    late(&mut u);
    u.changed = None;
    let unaware = sign_through(&mut unaware, &mut u, 2, to, None);
    let split =
        between.values().filter(|q| unaware.get(&q.frame).is_some_and(|t| t.digest == q.digest && t.root != q.root));
    let split: Vec<Frame> = split.map(|q| q.frame).collect();
    assert!(split.is_empty(), "one set digest, two roots at {split:?}");
    assert!(between.keys().all(|f| *f <= Frame(M)), "signed without the kick: {:?}", between.keys());
    assert!(after.keys().any(|f| *f > Frame(M + 24)), "signing goes on after the follow-up: {:?}", after.keys().last());
}

/// The same kick stamped below this member's import (@engine-architect): it is noted as lacked and starts no re-run, so
/// nothing waits on it until the history fetch that brings it in. From its arrival to that fetch's swap nothing is signed
/// (@neon-reviewer: not only once the fetch's job runs). Red with the note not read when signing.
#[test]
fn a_late_kick_below_the_import_stops_signing_until_its_history_is_in() {
    kicks_below_the_import(&[60]);
}

/// (@neon-reviewer) With another kick from before the image the fetch brought: that one is still lacked after the swap,
/// so nothing is signed until a fetch reaches further back. Red with every note dropped at the swap.
#[test]
fn a_late_kick_below_a_history_fetch_s_image_goes_on_stopping_signing() {
    kicks_below_the_import(&[60, 30]);
}

/// (@engine-architect's Low 1) Two kicks below the import in one report, which names only the lower, and a fetched image
/// from above both that holds only the lower: the higher is still lacked, so nothing is signed after the swap. With both in
/// the image signing goes on. Red with the notes only thinned at the swap: the higher was never noted.
#[test]
fn a_second_kick_of_one_report_stops_signing_until_its_history_is_in() {
    for has_both in [false, true] {
        let to = 1_600;
        let (mut live, mut s) = path_pit(to, &|_| Vec::new());
        s.by_chain = true;
        sign_through(&mut live, &mut s, 2, 160, None);
        let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
        donor.advance(Frame(160), &mut d);
        let import = |donor: &mut _, d: &mut Source| {
            let c = cut_at(d, 900, 96);
            full_import(donor, d, &c)
        };
        let i = import(&mut donor, &mut d);
        let (e, root) = (i.cut.at.frame, i.target_root);
        assert_eq!(live.import_signed(e, root, i, &s), Ok(root), "the import");
        sign_through(&mut live, &mut s, e.0 + 2, CAME, None);
        let push = s.entries[&Frame(90)][0].entry.payload.clone();
        let kick = |i: u32, at| EntryBuilder::on_chain(&keys(), 2, LINE, i).next(Class::Input, Frame(at), push.clone());
        let (low, high) = (kick(1, 60), kick(2, 70));
        for k in [&low, &high] {
            s.add(k.clone());
            s.member_seqs.insert((k.entry.chain, k.entry.seq));
        }
        s.members_from = Some(Frame(60));
        assert!(live_points(&mut live, &mut s, CAME + 2).is_empty(), "nothing over them");
        let (mut other, mut o, _) = small_pit_signing(to, 16, 10_000, None, None, K);
        o.add(low.clone());
        if has_both {
            o.add(high.clone());
        }
        o.changed = None;
        other.advance(Frame(160), &mut o);
        let i = import(&mut other, &mut o);
        let (g, root) = (i.cut.at.frame, i.target_root);
        assert!(g > Frame(70), "the image is above both: {g:?}");
        assert_eq!(live.rerun_from_signed(g, root, i, &s), Ok(root), "the history job runs");
        let mut f = CAME + 2;
        while live.reruns().history_swaps == 0 && f < to {
            f += 2;
            live_points(&mut live, &mut s, f);
        }
        assert_eq!(live.reruns().history_swaps, 1, "swapped: {:?}", live.reruns());
        let after = sign_through(&mut live, &mut s, f + 2, f + 120, None);
        assert_eq!(after.keys().any(|k| k.0 > f), has_both, "both in the image {has_both}: {:?}", after.keys().last());
    }
}

/// (@engine-architect's Low 2) A fork's choice takes a membership entry out below the import. My world lacks no entry for
/// it, no fetch starts, and nothing would end a wait: signing goes on, and the heads, which are the import's own, say what
/// my world holds.
#[test]
fn a_kick_taken_out_below_the_import_holds_nothing() {
    let to = 1_000;
    let kick = EntryBuilder::on_chain(&keys(), 2, LINE, 1).next(
        Class::Protocol,
        Frame(60),
        pe_seams::Remove { key: keys().key(1), reason: pe_seams::RemoveReason::Admin }.encode(),
    );
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    s.add(kick.clone());
    s.changed = None;
    s.by_chain = true;
    sign_through(&mut live, &mut s, 2, 160, None);
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    d.add(kick.clone());
    d.changed = None;
    donor.advance(Frame(160), &mut d);
    let c = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &c);
    let (e, root) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
    sign_through(&mut live, &mut s, e.0 + 2, 300, None);
    s.take_out(kick.id());
    s.members_from = Some(Frame(60));
    let signed = sign_through(&mut live, &mut s, 302, 600, None);
    assert!(signed.keys().filter(|f| **f > Frame(302)).count() > 10, "signing goes on: {:?}", signed.keys().last());
}

/// (@neon-reviewer) A kick that came before an import from someone who hadn't heard of it: the import lacks it, and no
/// change is reported for it any more. Nothing is signed on the import. With an ordinary entry in its place signing goes
/// on: the heads say what is lacked. Red with what the import lacks not looked at.
#[test]
fn an_import_that_lacks_a_kick_signs_nothing() {
    for kick in [true, false] {
        let to = 1_000;
        let (mut live, mut s) = path_pit(to, &|_| Vec::new());
        s.lists_past = true;
        sign_through(&mut live, &mut s, 2, 160, None);
        let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
        donor.advance(Frame(160), &mut d);
        let c = cut_at(&d, 900, 96);
        let import = full_import(&mut donor, &mut d, &c);
        let mut b = EntryBuilder::on_chain(&keys(), 2, LINE, 1);
        s.add(if kick {
            let gone = pe_seams::Remove { key: keys().key(1), reason: pe_seams::RemoveReason::Admin };
            b.next(Class::Protocol, Frame(60), gone.encode())
        } else {
            b.next(Class::Input, Frame(60), d.entries[&Frame(90)][0].entry.payload.clone())
        });
        s.changed = None;
        let (e, root) = (import.cut.at.frame, import.target_root);
        assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
        let signed = sign_through(&mut live, &mut s, e.0 + 2, e.0 + 400, None);
        let on = signed.keys().filter(|f| **f > Frame(e.0 + 8)).count();
        assert_eq!(on > 10, !kick, "kick {kick}: {on} frames signed on the import");
    }
}

/// Imports at 96 from a member that never heard of the kicks, then takes the kicks in, then the history from 48.
fn kicks_below_the_import(kicks: &[u64]) {
    let to = 1_600;
    let x = |s: &Source| side_chain(s, &[30, 812, 818, 824], &[66, 72, 78, 84]);
    let first = |s: &Source| vec![x(s).remove(0)];
    let (mut live, mut s) = path_pit(to, &first);
    s.by_chain = true;
    sign_through(&mut live, &mut s, 2, 160, None);
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    d.add(x(&d).remove(0));
    d.changed = None;
    donor.advance(Frame(160), &mut d);
    let c = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &c);
    let (e, root) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
    sign_through(&mut live, &mut s, e.0 + 2, CAME, None);
    // The kick from 60, and what it keeps out; entry 4 is applied.
    let push = s.entries[&Frame(90)][0].entry.payload.clone();
    for (i, at) in kicks.iter().enumerate() {
        let k = EntryBuilder::on_chain(&keys(), 2, LINE, 1 + i as u32).next(Class::Input, Frame(*at), push.clone());
        s.member_seqs.insert((k.entry.chain, k.entry.seq));
        s.add(k);
        s.members_from = Some(Frame(*at));
        if i + 1 < kicks.len() {
            assert!(live_points(&mut live, &mut s, CAME).is_empty(), "nothing over the first");
        }
    }
    let x = x(&s);
    s.held_seqs.extend(x[1..3].iter().map(|e| (e.entry.chain, e.entry.seq)));
    s.add(x[3].clone());
    let started = live.reruns().started;
    let mut during = Signed::new();
    for f in (CAME + 2..=CAME + 60).step_by(2) {
        during.extend(live_points(&mut live, &mut s, f));
    }
    assert!(during.is_empty(), "signed before the history job starts: {:?}", during.keys());
    assert_eq!(live.reruns().started, started, "only noted as lacked");
    let c48 = cut_at(&d, 5_000, 48);
    let import = full_import(&mut donor, &mut d, &c48);
    let (g, root) = (import.cut.at.frame, import.target_root);
    assert!(g < Frame(60), "the image is below the kick: {g:?}");
    assert_eq!(live.rerun_from_signed(g, root, import, &s), Ok(root), "the history job runs");
    let mut f = CAME + 60;
    while live.reruns().history_swaps == 0 && f < to {
        f += 2;
        let points = live_points(&mut live, &mut s, f);
        if live.reruns().history_swaps == 0 {
            during.extend(points);
        }
    }
    assert_eq!(live.reruns().history_swaps, 1, "swapped: {:?}", live.reruns());
    assert!(during.is_empty(), "signed while the kick's history came in: {:?}", during.keys());
    let after = sign_through(&mut live, &mut s, f + 2, f + 120, None);
    let still = kicks.iter().any(|at| *at < g.0);
    assert_eq!(after.keys().any(|k| k.0 > f), !still, "signing goes on after it: {:?}", after.keys().last());
}

/// M2 F6 E (@engine-architect's condition 2 on the hole rule): a hole that keeps signatures waiting 30 s (`T_join`)
/// counts once, as a fault naming its chain; nothing is signed above it meanwhile. When the entry arrives, its re-run
/// swaps in and signing resumes above it, with the roots of a never-late replica wherever both signed one set.
#[test]
fn a_hole_held_past_t_join_counts_once_and_signing_resumes_when_it_fills() {
    let (live, mut s, held) = small_pit_signing(3200, 16, 10_000, Some(0), Some(60), K);
    let held = held.expect("the entry at 60");
    let chain = held.entry.chain;
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(K);
    let before = sign_through(&mut live, &mut s, 2, 1950, None);
    // The hole opens where its chain steps on: the same member's next push, at 84.
    assert!(before.keys().all(|f| *f <= Frame(84)), "nothing above the hole: {:?}", before.keys().last());
    assert_eq!(live.sig_counts().stale_holes, 1, "counted once");
    assert_eq!(live.faults(), 1, "one fault");
    let stale = live.stale_holes().to_vec();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].0, chain, "it names the chain");
    assert!(stale[0].3 > Frame(84) && stale[0].3 <= Frame(100), "since the first frame it held: {:?}", stale[0].3);
    // For the log: whose it is and which one, once.
    let gap = pe_seams::LastingGap {
        author: Some(held.entry.author),
        chain,
        lacks: (held.entry.seq, held.entry.seq),
        since: stale[0].3,
        is_here: false,
    };
    assert_eq!(live.take_lasting_gaps(), [gap]);
    assert_eq!(live.take_lasting_gaps(), []);
    // Its re-run steps from below 60 at a few frames per advance more than the live line: it catches up in ~330.
    let after = sign_through(&mut live, &mut s, 1952, 2950, Some((1952, held)));
    assert!(live.reruns().swaps >= 1, "the entry's re-run swapped in: {:?}", live.reruns());
    assert_eq!(live.sig_counts().stale_holes, 1, "still once");
    let (mut oracle, mut all, _) = small_pit_signing(3200, 16, 10_000, Some(0), None, K);
    oracle.set_on_loop_cap(K);
    let theirs = sign_through(&mut oracle, &mut all, 2, 2950, None);
    let resumed: Vec<&pe_seams::SigPoint> = after.values().filter(|q| q.frame > Frame(84)).collect();
    assert!(!resumed.is_empty(), "signing resumes above the filled hole");
    let mut same = 0;
    for q in resumed {
        if let Some(o) = theirs.get(&q.frame).filter(|o| o.digest == q.digest) {
            same += 1;
            assert_eq!(q.root, o.root, "frame {:?}: one set, two roots", q.frame);
        }
    }
    assert!(same > 0, "some frames compared");
}

/// M2 F6 E (@engine-architect's row 2 on the signature hold): a late entry whose re-run starts, then fails (the source
/// dropped a frame above the job's base that it still has to feed), is lost: the hold lifts, and from then on this
/// machine signs the line without it, Desynced against a replica that has it, rather than staying silent.
#[test]
fn a_late_entry_whose_re_run_fails_mid_run_lifts_the_hold_and_signs_its_own_line() {
    let (live, mut s, held) = small_pit_signing(400, 16, 10_000, Some(0), Some(60), K);
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(K);
    let _ = sign_through(&mut live, &mut s, 2, 158, None);
    s.missing = Some(Frame(100));
    s.add(held.expect("the entry at 60"));
    let signed = sign_through(&mut live, &mut s, 160, 360, None);
    let counts = live.reruns();
    assert_eq!((counts.started, counts.swaps), (1, 0), "started, never swapped: {counts:?}");
    assert_eq!(counts.no_base, 0, "a base: it ran: {counts:?}");
    assert!(live.rerun_idle(), "nothing waits for it");
    let (mut full, mut all, _) = small_pit_signing(400, 16, 10_000, None, None, K);
    full.advance(Frame(360), &mut all);
    let past: Vec<&pe_seams::SigPoint> = signed.values().filter(|q| q.frame > Frame(60)).collect();
    assert!(!past.is_empty(), "the hold lifted: it signs again");
    for q in past {
        assert_ne!(full.grid_root(q.frame), Some(q.root), "the line without it at {:?}: Desynced", q.frame);
    }
}

/// (M2 A4, @engine-architect's bound on the swap tick) A history swap notes records only from where this member's views
/// began, its import, not from the image's frame g far below it: below the import it never told anything, so its
/// outcomes there answer `None` (the late push's included), and at or above it they are the never-late oracle's. The
/// records noted are the entries from the import to T, not from g (row 5's 180 s case noted 103,469 from frame 4).
#[test]
fn a_history_swap_notes_records_only_from_where_the_member_s_views_began() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 100, Some(0), None);
    // The member's views begin at its import, from a donor lacking the push as it does.
    let (mut without, mut s2, _) = small_pit(400, 16, 10_000, None, Some(60));
    without.advance(Frame(100), &mut s2);
    let c = cut_at(&s2, 900, 96);
    let import = full_import(&mut without, &mut s2, &c);
    let (e, theirs) = (import.cut.at.frame, import.target_root);
    assert!(e > Frame(60), "an import above the push: {e:?}");
    assert_eq!(live.import_signed(e, theirs, import, &s), Ok(theirs), "the import");
    for f in (e.0 + 2..=160).step_by(2) {
        live.advance(Frame(f), &mut s);
    }
    let push = late.expect("held back");
    let push_id = push.id();
    s.add(push);
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, root) = (import.cut.at.frame, import.target_root);
    assert!(g < Frame(60), "the image is below the push: {g:?}");
    assert_eq!(live.rerun_from_signed(g, root, import, &s), Ok(root));
    let mut present = 160;
    while live.reruns().history_swaps == 0 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().history_swaps, 1, "{:?}", live.reruns());
    let t = live.rerun_floor().expect("the swap's T");
    oracle.advance(Frame(present), &mut all);
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    assert_eq!(outcome(&live, &push_id), None, "the push, below the import: never told here");
    let mut at_or_above = 0;
    for (f, es) in s.entries.range(..t) {
        for en in es {
            let id = en.id();
            if *f < e {
                assert_eq!(outcome(&live, &id), None, "below the import, at {f:?}");
            } else {
                at_or_above += 1;
                assert_eq!(outcome(&live, &id), outcome(&oracle, &id), "the oracle's outcome at {f:?}");
            }
        }
    }
    assert!(at_or_above > 0, "some entries from the import to T");
    let (noted, unchanged) = (live.reruns().history_noted, live.reruns().history_unchanged);
    assert_eq!(noted + unchanged, at_or_above, "the records swapped are the import's to T, not g's ({g:?} to {t:?})");
    // (@engine-architect's (a)) The copy dropped its records below the import on its own thread: its swap got none.
    assert_eq!(live.reruns().history_handed_below, 0, "{:?}", live.reruns());
}

/// (M2 A4, @engine-architect's (b) on the swap tick) A history swap re-steps the whole span from the import to T, and
/// most of its records say what the views were already told. It notes only the changed ones: the swap's view carries no
/// record from the import to T that the views already held (same entry, frame and outcome), and the views' records
/// folded by entry (as pe-api's `ChangeLog` takes the newest) and the outcomes WorldApi reads are the never-late
/// oracle's, as with every record re-noted. Red without the skip: every swapped record is re-sent, none counted
/// unchanged.
#[test]
fn a_history_swap_notes_only_the_records_it_changes() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 100, Some(0), None);
    let (mut without, mut s2, _) = small_pit(400, 16, 10_000, None, Some(60));
    without.advance(Frame(100), &mut s2);
    let c = cut_at(&s2, 900, 96);
    let import = full_import(&mut without, &mut s2, &c);
    let (e, theirs) = (import.cut.at.frame, import.target_root);
    assert!(e > Frame(60), "an import above the push: {e:?}");
    assert_eq!(live.import_signed(e, theirs, import, &s), Ok(theirs), "the import");
    // What the views were told from the import on, folded by entry: the newest record wins.
    let mut told: BTreeMap<pe_seams::EntryRef, (Frame, pe_seams::Outcome)> = BTreeMap::new();
    // Each view once: an advance that steps nothing publishes none, and `view` gives the last one again.
    let mut last: Option<Arc<pe_seams::FrameView>> = None;
    let mut fold = |told: &mut BTreeMap<_, _>, live: &ReplicaImpl<PeWorld>| {
        let mut sent = Vec::new();
        let view = live.view();
        if last.as_ref().is_some_and(|l| Arc::ptr_eq(l, &view)) {
            return sent;
        }
        last = Some(view.clone());
        for r in &view.changes {
            sent.push((r.entry, r.frame, r.outcome.clone(), told.get(&r.entry).cloned()));
            told.insert(r.entry, (r.frame, r.outcome.clone()));
        }
        sent
    };
    fold(&mut told, &live);
    for f in (e.0 + 2..=160).step_by(2) {
        live.advance(Frame(f), &mut s);
        fold(&mut told, &live);
    }
    let push = late.expect("held back");
    s.add(push);
    s.changed = None;
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, root) = (import.cut.at.frame, import.target_root);
    assert!(g < Frame(60), "the image is below the push: {g:?}");
    assert_eq!(live.rerun_from_signed(g, root, import, &s), Ok(root));
    let mut present = 160;
    // Every view from the job's start to two advances past its swap: the swap's records go out in one of them.
    let mut since = Vec::new();
    while live.reruns().history_swaps == 0 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
        since.extend(fold(&mut told, &live));
    }
    assert_eq!(live.reruns().history_swaps, 1, "{:?}", live.reruns());
    for _ in 0..2 {
        present += 2;
        live.advance(Frame(present), &mut s);
        since.extend(fold(&mut told, &live));
    }
    let t = live.rerun_floor().expect("the swap's T");
    let resent: Vec<_> = since
        .iter()
        .filter(|(_, f, o, before)| *f >= e && *f < t && before.as_ref() == Some(&(*f, o.clone())))
        .collect();
    assert_eq!(resent, Vec::<&(_, _, _, _)>::new(), "the swap re-sent unchanged records");
    let counts = live.reruns();
    assert!(
        counts.history_unchanged > counts.history_noted,
        "most records unchanged, only those changed noted: {counts:?}"
    );
    oracle.advance(Frame(present), &mut all);
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    let mut checked = 0;
    for (f, es) in s.entries.range(e..t) {
        for en in es {
            let id = en.id();
            let theirs = outcome(&oracle, &id);
            assert_eq!(outcome(&live, &id), theirs, "WorldApi's outcome at {f:?}");
            assert_eq!(told.get(&id).cloned(), theirs, "the views' newest record at {f:?}");
            checked += 1;
        }
    }
    assert!(checked > 0, "some entries from the import to T");
}

/// One history swap over a span from the import to `upto` (the rows below): the push held back to 60, a member that
/// imported at 96 from a donor lacking it and stepped to `upto`, then a history job from a signed image at 48. With
/// `take_from`, the first entry the source holds at or above that frame is taken out before the job, so neither the
/// job's line nor the live one has it, and handed back. The replica once the swap is in, the source, the import's
/// frame, the frame it stepped to, and the taken entry.
fn history_swapped(
    upto: u64,
    take_from: Option<u64>,
) -> (ReplicaImpl<PeWorld>, Source, Frame, u64, Option<SignedEntry>) {
    let (live, mut s, late) = small_pit(upto + 600, 4, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 100, Some(0), None);
    let (mut without, mut s2, _) = small_pit(upto + 600, 4, 10_000, None, Some(60));
    without.advance(Frame(100), &mut s2);
    let c = cut_at(&s2, 900, 96);
    let import = full_import(&mut without, &mut s2, &c);
    let (e, theirs) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.import_signed(e, theirs, import, &s), Ok(theirs), "the import");
    for f in (e.0 + 2..=upto).step_by(2) {
        live.advance(Frame(f), &mut s);
    }
    s.add(late.expect("held back"));
    s.changed = None;
    let taken = take_from.map(|f| {
        let (at, es) = s.entries.range_mut(Frame(f)..).next().expect("an entry there");
        let (at, taken) = (*at, es.remove(0));
        if es.is_empty() {
            s.entries.remove(&at);
        }
        taken
    });
    let (mut oracle, mut all, _) = small_pit(upto + 600, 4, 10_000, None, None);
    oracle.advance(Frame(upto), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, root) = (import.cut.at.frame, import.target_root);
    assert_eq!(live.rerun_from_signed(g, root, import, &s), Ok(root));
    let mut present = upto;
    while live.reruns().history_swaps == 0 && present < upto + 500 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().history_swaps, 1, "{:?}", live.reruns());
    (live, s, e, present, taken)
}

/// [`history_swapped`]'s counts once the swap is in, and how many of the source's entries lie from the import to T.
fn history_swap_over(upto: u64) -> (pe_replica::rerun::RerunCounts, u64) {
    let (live, s, e, _, _) = history_swapped(upto, None);
    let t = live.rerun_floor().expect("the swap's T");
    let span = s.entries.range(e..t).map(|(_, es)| es.len() as u64).sum();
    (live.reruns(), span)
}

/// The records of the views `live` publishes from here on, each view once (an advance that steps nothing publishes
/// none, and `view` gives the last one again).
struct Views(Option<Arc<pe_seams::FrameView>>);

impl Views {
    fn take(&mut self, live: &ReplicaImpl<PeWorld>) -> Vec<pe_seams::StepRecord> {
        let view = live.view();
        if self.0.as_ref().is_some_and(|l| Arc::ptr_eq(l, &view)) {
            return Vec::new();
        }
        self.0 = Some(view.clone());
        view.changes.clone()
    }
}

/// (M2 A4, @engine-architect's row A on the install's cost, 2026-12-10) After a history fetch put this member's base
/// below its import, an ordinary job re-runs from below the import (a change there: @vdw-physics's trace, a job from
/// the fetch's g that noted 99,473 records). Its copy keeps no record below the import and its install notes none
/// there: this member's views were never told anything below it. Its install walks only the frames whose records
/// changed. Red with the bound on history swaps only: the job noted from its change up.
#[test]
fn an_ordinary_swap_below_the_import_notes_nothing_there() {
    let (mut live, mut s, e, mut present, taken) = history_swapped(160, Some(64));
    let taken = taken.expect("taken");
    let (f, id) = (taken.entry.stamp, taken.id());
    assert!(f < e, "a change below the import: {f:?}, {e:?}");
    let before = live.reruns();
    let mut views = Views(None);
    views.take(&live);
    s.add(taken);
    let mut sent = Vec::new();
    while live.reruns().swaps == before.swaps && present < 1000 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    let after = live.reruns();
    assert_eq!((after.swaps, after.history_swaps), (before.swaps + 1, 1), "one ordinary swap: {after:?}");
    for _ in 0..2 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    assert_eq!(outcome(&live, &id), None, "the change, below the import: never told here");
    for (f, es) in s.entries.range(..e) {
        for en in es {
            assert_eq!(outcome(&live, &en.id()), None, "below the import, at {f:?}");
        }
    }
    let below: Vec<_> = sent.iter().filter(|r| r.frame < e).map(|r| (r.frame, r.entry)).collect();
    assert_eq!(below, vec![], "no record below the import reached the views");
    assert_eq!(after.swap_handed_below, before.swap_handed_below, "the copy kept none below it: {after:?}");
    let records = (after.swap_noted + after.swap_unchanged) - (before.swap_noted + before.swap_unchanged);
    let walked = after.swap_walked - before.swap_walked;
    eprintln!("ordinary swap below the import: records {records}, walked {walked}, {after:?}");
    assert!(walked * 4 < records, "most records moved unread: {walked} of {records}");
}

/// (M2 A4, @engine-architect's row B on the install's cost, 2026-12-10) The skip on the path every session takes: a
/// late entry's ordinary swap, for a founder (its views from frame 0), re-steps every entry from the late one up, and
/// the late entry's record is what changed. The views get only the changed records, never one they were told the
/// same, the outcomes are the never-late oracle's, and the install walks only the changed frames. Red with the skip on
/// history swaps only: every record from the late entry to T was re-sent.
#[test]
fn an_ordinary_swap_notes_only_the_records_it_changes() {
    let (live, mut s, late) = small_pit(600, 4, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    let _ = drive(&mut live, &mut s, 160, Some(0), None);
    let mut views = Views(None);
    views.take(&live);
    let late = late.expect("held back");
    let id = late.id();
    s.add(late);
    let mut sent = Vec::new();
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    let c = live.reruns();
    assert_eq!((c.swaps, c.history_swaps), (1, 0), "one ordinary swap: {c:?}");
    for _ in 0..2 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    // The frames the live line stepped before the late entry came: only the swap notes there.
    let below: Vec<&pe_seams::StepRecord> = sent.iter().filter(|r| r.frame < Frame(160)).collect();
    eprintln!("ordinary swap: {} records below 160 sent, {c:?}", below.len());
    assert!(below.iter().any(|r| r.entry == id && r.frame == Frame(60)), "the late entry, at its stamp");
    assert_eq!(below.len() as u64, c.swap_noted, "the views got what the install noted: {c:?}");
    assert!(c.swap_unchanged > c.swap_noted, "most records unchanged, only those changed noted: {c:?}");
    assert!(c.swap_walked < c.swap_noted + c.swap_unchanged, "some frames moved unread: {c:?}");
    let (mut oracle, mut all, _) = small_pit(600, 4, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let t = live.rerun_floor().expect("the swap's T");
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    for (f, es) in s.entries.range(..t) {
        for en in es {
            assert_eq!(outcome(&live, &en.id()), outcome(&oracle, &en.id()), "the oracle's outcome at {f:?}");
        }
    }
}

/// The spread-notes rows' start (@engine-architect's ruling, 2026-12-10): row B's pit with the entries at 60 and 102
/// deleting one ball ([`PIT_DELETES`]), the one at 60 held back, and h at 50. Driven to 160 as row B, then the late
/// delete is added and the replica advanced until its swap is in, with the note queue held (budget 0). Gives the
/// replica, the source, the late entry, the present, the views' reader and the records they got since the late entry.
fn queued_swap() -> (ReplicaImpl<PeWorld>, Source, SignedEntry, u64, Views, Vec<pe_seams::StepRecord>) {
    PIT_DELETES.with(|c| c.set(true));
    let (live, mut s, late) = small_pit(600, 4, 10_000, Some(50), Some(60));
    PIT_DELETES.with(|c| c.set(false));
    let mut live = live.with_reruns().with_swaps(15);
    let _ = drive(&mut live, &mut s, 160, Some(0), None);
    live.set_note_budget(0);
    let mut views = Views(None);
    views.take(&live);
    let late = late.expect("held back");
    s.add(late.clone());
    let mut sent = Vec::new();
    let mut present = 160;
    while live.reruns().swaps == 0 && present < 600 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    assert_eq!(live.reruns().swaps, 1, "one swap: {:?}", live.reruns());
    (live, s, late, present, views, sent)
}

/// The never-late oracle of [`queued_swap`]'s pit at `present`: with the delete at 60 in place, or never there.
fn deletes_oracle(present: u64, with_late: bool) -> ReplicaImpl<PeWorld> {
    PIT_DELETES.with(|c| c.set(true));
    let (mut oracle, mut all, _) = small_pit(600, 4, 10_000, None, (!with_late).then_some(60));
    PIT_DELETES.with(|c| c.set(false));
    oracle.advance(Frame(present), &mut all);
    oracle
}

/// (Spread notes, @engine-architect's rows 1 and amendment B, 2026-12-10) A swap's install notes nothing: it queues
/// the records it changed, and the advances after it note them under a budget, here one an advance, so the queue
/// drains in as many advances as it holds. While they wait, h passes them, and the views' final frame waits at the
/// lowest queued record: none is told after the final frame passed it, so none arrives marked corrected. The outcomes
/// end as the never-late oracle's. Red without the hold: the final frame passed the queued records, and they came
/// corrected.
#[test]
fn a_swap_s_install_notes_nothing_and_its_records_drain_after_it_before_the_final_frame() {
    let (mut live, mut s, late, mut present, mut views, sent) = queued_swap();
    let c = live.reruns();
    let queued = live.notes_queued();
    let t = live.rerun_floor().expect("the swap's T");
    eprintln!("queued {queued}, T {t:?}, {c:?}");
    assert!(queued >= 2, "the late delete and what it changed wait: {c:?}");
    assert_eq!((c.swap_noted, c.swap_queued, c.note_ticks), (0, queued, 0), "the install noted nothing: {c:?}");
    // The live line's own steps from 160 on, before the install, only.
    assert!(sent.iter().all(|r| r.frame >= Frame(160)), "no swap record reached the views: {sent:?}");
    let told = live.view().final_frame.expect("an h");
    let low = live.queued_notes().iter().map(|r| r.frame).min().expect("queued");
    assert!(told <= low, "nothing queued below the final frame told: {told:?}, {low:?}");
    // In a world of cells a change settles by its cells instead, and these hold it back alike (regions, step 4a).
    let withheld = |r: &ReplicaImpl<PeWorld>| pe_seams::Replica::first_withheld(r);
    assert_eq!(withheld(&live), Some(low));
    // h passes the queued records while they wait: the views' final frame waits at the lowest of them.
    for _ in 0..8 {
        present += 2;
        s.horizon = Some(Frame(present - 20));
        live.advance(Frame(present), &mut s);
        let _ = views.take(&live);
        let shown = live.view().final_frame.expect("an h");
        assert!(shown <= low, "the final frame {shown:?} passed the queued {low:?}");
    }
    assert!(s.horizon > Some(low), "h passed them");
    assert_eq!(live.notes_queued(), queued, "held");
    // One record an advance, each told before the final frame passed it.
    live.set_note_budget(1);
    let mut finals = told;
    let mut drained = Vec::new();
    let mut ticks = 0;
    while live.notes_queued() > 0 && ticks <= queued {
        present += 2;
        s.horizon = Some(Frame(present - 20));
        live.advance(Frame(present), &mut s);
        ticks += 1;
        for r in views.take(&live).into_iter().filter(|r| r.frame < t) {
            assert!(!r.corrected && r.frame >= finals, "{r:?} told after the final frame {finals:?} passed it");
            drained.push(r);
        }
        finals = finals.max(live.view().final_frame.expect("an h"));
    }
    for _ in 0..2 {
        present += 2;
        live.advance(Frame(present), &mut s);
        drained.extend(views.take(&live).into_iter().filter(|r| r.frame < t));
    }
    let c = live.reruns();
    eprintln!("drained {} in {ticks} advances, {c:?}", drained.len());
    assert_eq!((live.notes_queued(), ticks), (0, queued), "one record an advance: {c:?}");
    assert_eq!((c.note_tick_max, c.swap_walked, c.swap_superseded), (1, queued, 0), "{c:?}");
    assert_eq!(drained.len() as u64, c.swap_noted, "the views got what the drain noted: {c:?}");
    assert!(drained.iter().any(|r| r.entry == late.id() && r.frame == Frame(60)), "the late delete, at its stamp");
    assert!(live.view().final_frame > Some(low), "the final frame went on once they were told");
    assert_eq!(withheld(&live), None);
    let oracle = deletes_oracle(present, true);
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    for (f, es) in s.entries.range(..t) {
        for en in es {
            assert_eq!(outcome(&live, &en.id()), outcome(&oracle, &en.id()), "the oracle's outcome at {f:?}");
        }
    }
}

/// (Spread notes, @engine-architect's amendment A) A swap re-derives its span: a record an earlier swap still queues
/// there is superseded, even where the later swap queues nothing because it says what the views were told. The late
/// delete's swap waits queued; then the source drops the delete again, and the second swap's line is the one the
/// views were told, so it changes nothing below the first T. The first swap's records never reach the views, and the
/// views and outcomes end as the oracle's that never had the delete. Red with only the per-entry check: the first
/// swap's records were noted after the second's install, and the outcomes were the delete's.
#[test]
fn a_second_swap_supersedes_the_records_an_earlier_one_still_queues_in_its_span() {
    let (mut live, mut s, late, mut present, mut views, mut sent) = queued_swap();
    let queued = live.notes_queued();
    assert!(queued >= 2, "{:?}", live.reruns());
    s.entries.get_mut(&Frame(60)).expect("frame 60").retain(|e| e.id() != late.id());
    s.changed = Some(Frame(60));
    while live.reruns().swaps == 1 && present < 1000 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    assert_eq!(live.reruns().swaps, 2, "the second swap: {:?}", live.reruns());
    live.set_note_budget(1024);
    for _ in 0..4 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    let c = live.reruns();
    eprintln!("second swap: {c:?}");
    assert_eq!(live.notes_queued(), 0, "{c:?}");
    let t = live.rerun_floor().expect("the second swap's T");
    let oracle = deletes_oracle(present, false);
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    assert_eq!(outcome(&live, &late.id()), None, "the dropped delete: never told");
    assert!(sent.iter().all(|r| r.entry != late.id()), "nor sent");
    for (f, es) in s.entries.range(..t) {
        for en in es {
            let want = outcome(&oracle, &en.id());
            assert_eq!(outcome(&live, &en.id()), want, "the oracle's outcome at {f:?}");
            if let Some(r) = sent.iter().rev().find(|r| r.entry == en.id()) {
                assert_eq!(Some((r.frame, r.outcome.clone())), want, "the views' last record at {f:?}");
            }
        }
    }
    assert!(c.swap_superseded >= queued, "the first swap's queued records: {c:?}");
}

/// (Spread notes, @engine-architect's condition 2) A record told by a newer write while its swap record waits keeps
/// that write: here the source drops an entry the late delete's swap changed, and h passes its frame, so settle tells
/// it Dropped while the swap's record of it is still queued. Once the queue drains, the entry is still Dropped, in the
/// outcomes and in the views' last record of it. Red without the per-entry check: the queued record was noted after the
/// Dropped one.
#[test]
fn an_entry_settled_dropped_while_its_swap_record_waits_stays_dropped() {
    let (mut live, mut s, late, mut present, mut views, mut sent) = queued_swap();
    let e = live.queued_notes().into_iter().find(|r| r.entry != late.id()).expect("a record the late delete changed");
    for es in s.entries.values_mut() {
        es.retain(|x| x.id() != e.entry);
    }
    let until = present + 40;
    while present < until {
        present += 2;
        s.horizon = Some(Frame(present - 20));
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    let dropped = |o: Option<(Frame, pe_seams::Outcome)>| matches!(o, Some((_, pe_seams::Outcome::Dropped { .. })));
    assert!(live.settled() > e.frame, "h passed it");
    assert!(dropped(outcome(&live, &e.entry)), "settled Dropped while queued: {e:?}");
    assert!(live.notes_queued() > 0, "still queued");
    live.set_note_budget(1024);
    for _ in 0..4 {
        present += 2;
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    let c = live.reruns();
    assert_eq!(live.notes_queued(), 0, "{c:?}");
    assert!(dropped(outcome(&live, &e.entry)), "still Dropped: {:?}", outcome(&live, &e.entry));
    let last = sent.iter().rev().find(|r| r.entry == e.entry).expect("told");
    assert!(matches!(last.outcome, pe_seams::Outcome::Dropped { .. }), "the views end with it Dropped: {last:?}");
    assert!(c.swap_superseded >= 1, "{c:?}");
}

/// (Spread notes, @neon-reviewer's Medium) An import while a swap's records wait drops them: they are the replaced
/// history's. The late delete's swap waits queued, and the member imports the never-late world at 120, above the queued
/// records: none of them is noted after it, nothing below the import reaches the views, and the views' final frame
/// waits for none of them. Red without the drop: the queued records below the import were noted after it.
#[test]
fn an_import_drops_the_swap_records_still_queued() {
    let (mut live, mut s, _, mut present, mut views, _) = queued_swap();
    let low = live.queued_notes().iter().map(|r| r.frame).min().expect("queued");
    PIT_DELETES.with(|c| c.set(true));
    let (mut donor, mut all, _) = small_pit(600, 4, 10_000, None, None);
    PIT_DELETES.with(|c| c.set(false));
    donor.advance(Frame(present), &mut all);
    let c = cut_at(&all, 5000, 120);
    let import = full_import(&mut donor, &mut all, &c);
    let (e, theirs) = (import.cut.at.frame, import.target_root);
    assert!(e > low, "an import above the queued records: {e:?}, {low:?}");
    assert_eq!(live.import_signed(e, theirs, import, &s), Ok(theirs), "the import");
    live.set_note_budget(1024);
    let noted = live.reruns().swap_noted;
    let mut sent = Vec::new();
    for _ in 0..8 {
        present += 2;
        s.horizon = Some(Frame(present - 20));
        live.advance(Frame(present), &mut s);
        sent.extend(views.take(&live));
    }
    assert_eq!(live.reruns().swap_noted, noted, "none noted after the import: {:?}", live.reruns());
    assert!(sent.iter().all(|r| r.frame >= e), "nothing below the import reached the views: {sent:?}");
    assert!(live.view().final_frame > Some(low), "the final frame waits for none of them");
    assert_eq!(live.notes_queued(), 0, "dropped at the import");
}

/// (M2 A4, @engine-architect's option (a) on the swap tick, 2026-12-10) A history swap's install reads only the frames
/// whose records differ from what the views were told there, by a digest a frame; the rest move unread. So its work
/// follows what the swap changes, not the span it re-stepped: the same push, re-stepped over a span four times as
/// long, has about the same records walked, while the unchanged ones it moves grow with the span. Red before the
/// digest compare: every record from the import to T was walked.
#[test]
fn a_history_swap_s_install_walks_only_the_frames_it_changes() {
    let (short, short_span) = history_swap_over(160);
    let (long, long_span) = history_swap_over(640);
    eprintln!(
        "short {short:?} span {short_span}
long {long:?} span {long_span}"
    );
    for (c, span) in [(short, short_span), (long, long_span)] {
        assert_eq!(c.history_noted + c.history_unchanged, span, "every record from the import to T: {c:?}");
        assert!(c.history_walked >= c.history_noted, "a noted record was walked: {c:?}");
    }
    assert!(long_span >= 3 * short_span, "the span grew: {short_span} to {long_span}");
    assert!(long.history_unchanged > 2 * short.history_unchanged, "the unchanged grow with it: {short:?} {long:?}");
    // What the push changes, it changes near it: the walked records stay at the changed frames' whatever the span.
    assert!(
        long.history_walked
            <= short.history_walked + (long.history_noted - short.history_noted.min(long.history_noted)) + 8,
        "the install's work grew with the span: {short:?} {long:?}"
    );
    assert!(long.history_walked * 4 < long_span, "most records moved unread: {long:?} of {long_span}");
}

/// (M2 A4, @engine-architect's time-budget rule) The set fold stops at its budget and goes on at the next tick: with a
/// budget of zero each call folds at most one 16-frame check step, so the fold for a late push spreads over several
/// calls, and the job still starts, swaps, and ends on the never-late oracle's line. With the pits' own (none) the same
/// fold takes one call.
#[test]
fn a_long_fold_spreads_over_ticks_within_its_budget() {
    let mut most = Vec::new();
    for budget in [None, Some(Duration::ZERO)] {
        let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
        let mut live = live.with_reruns().with_swaps(15);
        if let Some(b) = budget {
            live = live.with_fold_budget(b);
        }
        drive(&mut live, &mut s, 160, Some(0), None);
        let calls = live.reruns().fold_calls;
        s.add(late.expect("held back"));
        let mut present = 160;
        while live.reruns().swaps == 0 && present < 600 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let counts = live.reruns();
        assert_eq!(counts.swaps, 1, "{counts:?}");
        let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
        present += 16;
        live.advance(Frame(present), &mut s);
        oracle.advance(Frame(present), &mut all);
        let next = present / 8 * 8;
        assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the oracle's line at {next}");
        if budget.is_some() {
            assert!(counts.fold_frames_most <= 16, "one check step a call: {counts:?}");
            assert!(counts.fold_calls >= calls + 4, "the fold to 61 spread over calls: {calls} then {counts:?}");
        }
        most.push(counts.fold_frames_most);
    }
    assert!(most[0] > 16, "with the default budget one call folds further: {most:?}");
}

// ---- Re-sim frame budget, part 2 (R2: a deep change above the floor deferred to the re-run job), from main ----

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
        // Fixed: under load a measured re-step can cost more than any swap here, and a lowering then doesn't go ahead.
        routed.fix_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
        routed.set_inline_budget(Some(Duration::from_millis(1)));
        routed.fix_swap_cost(Duration::ZERO);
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
        let want = self.inline.root_of_cut(cut, &self.s2);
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
        let got = self.routed.root_of_cut(cut, &self.s);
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
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect(),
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

/// (Rule (a) on the lowering) After a swap at T0, a change reported below T0, on a replica where a swap costs nothing
/// (the pair's routed replica fixes it at 0): the lowering's rebuild and re-step would be the larger hitch, so it isn't
/// taken (`RerunCounts::lowered_over_swap`), and the change re-runs and swaps, as before the release swap loop's fix.
/// Red (the lowering ungated): it lowers, and no second swap comes.
#[test]
fn a_change_below_a_standing_swap_re_runs_when_a_swap_costs_less_than_the_lowering() {
    let mut p = Pair::new(&[60, 90]);
    let faults = p.routed.faults();
    let below = p.held.get(&90).cloned().expect("held");
    p.arrive(60);
    p.advance_to(102);
    let t0 = p.run_to_swap(1);
    assert!(t0.0 > 90, "the first swap's T {t0:?} is above the second push");
    p.arrive(90);
    p.advance_to(p.present + 2);
    let counts = p.routed.reruns();
    assert_eq!(counts.lowered, 0, "not lowered: {counts:?}");
    assert!(counts.lowered_over_swap >= 1, "the lowering refused for its cost: {counts:?}");
    let t1 = p.run_to_swap(2);
    assert!(t1 > Frame(90), "the second swap brought the change: T {t1:?}");
    // (@fable-reviewer) Either way a cut that leaves the change out has the never-deferred root, and so does one that
    // holds it: the re-run path's equivalence, which the cut row checked before it became the lowering's.
    let at = (90 / K + 1) * K;
    p.advance_to(t1.0.max(at) + 8);
    p.same_root(&p.cut_leaving_out(at, &[&below]), "leaving the change below T0 out");
    p.same_root(&p.cut_leaving_out(at, &[]), "holding it");
    p.advance_to(p.present + K + 8);
    p.same_root(&p.cut_leaving_out(at + K, &[&below]), "above, leaving it out");
    assert_eq!(p.routed.faults(), faults);
}

/// @fable-reviewer's third row: after a swap at T0, a change reported below T0. Before the release swap loop's fix
/// the live line rolled back to T0 only and a second job's swap brought it; now, at or above the floor, the live line
/// goes onto the first copy's own state at or below it, T dropping there, and steps it inline (`RerunCounts::lowered`).
/// Either way a cut that leaves the change out has the never-deferred root, and so does one that holds it.
#[test]
fn a_change_below_a_standing_swap_then_its_swap_roots_cuts_as_without_deferral() {
    let mut p = Pair::new(&[60, 90]);
    let faults = p.routed.faults();
    let below = p.held.get(&90).cloned().expect("held");
    p.arrive(60);
    p.advance_to(102);
    let t0 = p.run_to_swap(1);
    assert!(t0.0 > 90, "the first swap's T {t0:?} is above the second push");
    // Rule (a) on the lowering: a swap here costs more than its re-step (the pair's routed replica fixes it at 0 so its
    // budget alone defers; a second's cost lets the lowering through).
    p.routed.fix_swap_cost(Duration::from_secs(1));
    p.arrive(90);
    p.advance_to(p.present + 2);
    let counts = p.routed.reruns();
    assert_eq!((counts.lowered, counts.swaps), (1, 1), "lowered onto the copy's state, no second swap: {counts:?}");
    let t = p.routed.rerun_floor().expect("T dropped, the line stands");
    assert!(t.0 <= 90, "T {t:?} at or below the change");
    // (@fable-reviewer) Straight after the lowering, a hold at the first grid frame above the change is served and is
    // the never-deferred replica's: the fold's marks above 90 (the first job's) went with it.
    let g = Frame((90 / K + 1) * K);
    let (routed, inline) = (p.routed.hold_at(g, &p.s), p.inline.hold_at(g, &p.s2));
    let ((f, root, _), (wf, wroot, _)) = (routed.expect("held after the lowering"), inline.expect("held inline"));
    assert_eq!((f, root), (wf, wroot), "the state held at {g:?}");
    // The unmarked case of (b)'s equivalence (@engine-architect): the ids from the floor to T are the never-deferred
    // replica's, and so are the live roots wherever both have one.
    for g in 40..t.0 {
        assert_eq!(p.routed.stepped_at(Frame(g)), p.inline.stepped_at(Frame(g)), "the ids at {g}");
        if let (Some(a), Some(b)) = (p.routed.live_root(Frame(g)), p.inline.live_root(Frame(g))) {
            assert_eq!(a, b, "the live root at {g}");
        }
    }
    // The cuts are above the change (at 90), so that leaving it out is a cut a member could make; with T lowered to
    // the copy's state at or below it, that is the first grid frame above 90, and the next one.
    let at = (90 / K + 1) * K;
    p.advance_to(at + 8);
    p.same_root(&p.cut_leaving_out(at, &[&below]), "leaving the change below T0 out");
    p.same_root(&p.cut_leaving_out(at, &[]), "holding it");
    p.advance_to(at + K + 16);
    p.same_root(&p.cut_leaving_out(at + K, &[&below]), "above T, leaving it out");
    assert_eq!(p.routed.faults(), faults);
}

/// (The joiner-over-lossy-links row's chance failure, GitHub run 50929721996) A lowering while a job runs: a swap's
/// line stands at T0, the push at 120 is deferred and its job runs, and then the push at 90, below T0, arrives. The
/// live line goes onto the first copy's state at or below 90 and the running job is dropped, counted as covered
/// (`RerunCounts::jobs_covered`), so every started job is still accounted for. No late entry is lost with it: the live
/// line steps both pushes, and its ids, roots and vector are the never-deferred replica's from there on.
/// Red (the drop not counted, as before): two jobs started, one done, none covered.
#[test]
fn a_lowering_while_a_job_runs_counts_the_job_and_loses_no_late_entry() {
    let mut p = Pair::new(&[60, 90, 120]);
    let faults = p.routed.faults();
    let (below, above) = (p.held[&90].id(), p.held[&120].id());
    p.arrive(60);
    p.advance_to(102);
    let t0 = p.run_to_swap(1);
    assert!(t0.0 > 90 && t0.0 <= 120, "the first swap's T {t0:?} lies between the other two pushes");
    p.advance_to(150);
    p.arrive(120);
    p.advance_to(152);
    let counts = p.routed.reruns();
    assert_eq!((counts.deferred, counts.started, counts.done), (2, 2, 1), "the second push's job runs: {counts:?}");
    assert!(p.routed.rerun_frame().is_some(), "no job runs: nothing tested");
    // Rule (a) on the lowering: a swap here costs more than its re-step.
    p.routed.fix_swap_cost(Duration::from_secs(1));
    p.arrive(90);
    p.advance_to(154);
    let counts = p.routed.reruns();
    assert_eq!((counts.lowered, counts.swaps, counts.jobs_covered), (1, 1, 1), "lowered, the job covered: {counts:?}");
    assert!(p.routed.rerun_frame().is_none(), "no job left");
    assert_eq!(counts.started, counts.done + counts.missed + counts.jobs_covered, "every job accounted: {counts:?}");
    assert!(p.routed.rerun_floor().is_some_and(|t| t.0 <= 90), "T dropped to the change or below");
    let end = (154 / K + 2) * K;
    p.advance_to(end);
    for (f, id) in [(90, below), (120, above)] {
        let ids = p.routed.stepped_at(Frame(f)).unwrap_or_default();
        assert!(ids.contains(&id), "the late push at {f} isn't stepped: {ids:?}");
    }
    for g in 90..end {
        assert_eq!(p.routed.stepped_at(Frame(g)), p.inline.stepped_at(Frame(g)), "the ids at {g}");
    }
    for g in [end - K, end - 2 * K] {
        let root = p.routed.grid_root(Frame(g));
        assert!(root.is_some(), "no root at {g}, above both pushes");
        assert_eq!(root, p.inline.grid_root(Frame(g)), "the live root at {g}");
    }
    assert_eq!(p.routed.vector(), p.inline.vector());
    let (st, counts) = (p.routed.rerun_status(), p.routed.reruns());
    assert_eq!((st.lost, st.unapplied_from), (None, None), "{st:?}");
    assert_eq!((counts.started, p.routed.faults()), (2, faults), "nothing re-ran for them again: {counts:?}");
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
    live.fix_swap_cost(Duration::ZERO);
    let _ = live.resim_report();
    s.add(late.expect("held back"));
    let out = live.advance(Frame(102), &mut s);
    assert!(out.rolled_back_to.is_some_and(|k| k <= Frame(60)), "{out:?}");
    assert_eq!(live.reruns().deferred, 0);
    let ended = live.resim_report().ended;
    assert!(ended.iter().any(|r| !r.on_thread && r.finished && r.frames >= 40), "{ended:?}");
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

/// The re-sim frame budget's R2 (replica.md 4.4; @engine-architect's rows of 2026-12-01): the floor at 40, the live line
/// at 100, and a push stamped at 60 arrives, 40 frames deep, predicted at 5 ms + 40 x 1 ms against a 1 ms inline
/// budget. It goes to the job: the live line doesn't roll back, and steps nothing again for it. M2 F6 E (ported from
/// main's cut verdicts): while the job runs, a donor holds no state at or above the push (the live line lacks it);
/// after the swap the live line is the oracle's, and so is the copy's root at 64.
#[test]
fn a_deep_change_above_the_floor_goes_to_the_job_and_its_cuts_wait_for_the_swap() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 40, Some(0), None);
    assert_eq!(live.floor_frame(), Frame(40));
    live.advance(Frame(100), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    live.fix_swap_cost(Duration::ZERO);
    let faults = live.faults();
    s.add(late.expect("held back"));
    let out = live.advance(Frame(102), &mut s);
    assert_eq!(out.rolled_back_to, None, "no rollback: {out:?}");
    assert_eq!(live.reruns().deferred, 1);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(102), &mut all);
    let scratch = live.scratch().frames;
    let mut present = 102;
    while live.reruns().swaps == 0 && present < 400 {
        if let Some((f, ..)) = live.hold_at(Frame(64), &s) {
            assert!(f < Frame(60), "no state held at or above the deferred push before its swap: {f:?}");
        }
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    assert_eq!(live.scratch().frames, scratch, "no inline re-step for it on the live thread");
    live.advance(Frame(present + 2), &mut s);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the late push");
    // The swap put the copy's roots in the live map between the push and T (a standing T's keys below it are the
    // replaced line's, so no hold is served there until the floor passes T).
    assert_eq!(live.live_root(Frame(64)), oracle.grid_root(Frame(64)), "the copy's root at 64, the oracle's");
    let next = (present + 2) / 8 * 8;
    assert_eq!(live.grid_root(Frame(next)), oracle.grid_root(Frame(next)), "the live root at {next}");
    assert_eq!(live.faults(), faults);
}

/// M2 F6 E (@engine-architect's ruling on row 2): while a swap's T stands, a donor refuses only the states between the
/// lowest late entry L (the push at 60) and T, the replaced line's. An ask exactly at L is served the newest cut's state at
/// or below L (an entry stamped L first shows at L + 1), and one at T the state at T; an ask in (L, T) gets a state at or
/// below L, never the replaced line's. Red before: every state below T was refused, so an ask at L had none. The probe
/// answers no sentinel after the swap either (@api-eng: `first_unvouched` read `Some(Frame(u64::MAX))`).
#[test]
fn a_standing_swap_serves_states_at_or_below_its_late_entry_and_refuses_only_up_to_its_frame() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(100), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    live.fix_swap_cost(Duration::ZERO);
    s.add(late.expect("held back"));
    let mut present = 100;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
        assert_ne!(Replica::first_unvouched(&live), Some(Frame(u64::MAX)), "no sentinel, at {present}");
    }
    assert_eq!(live.reruns().swaps, 1, "{:?}", live.reruns());
    assert_ne!(Replica::first_unvouched(&live), Some(Frame(u64::MAX)), "no sentinel after the swap");
    let t = live.rerun_floor().expect("the swap's T stands");
    assert_eq!(live.t_line_from(), Some(Frame(60)), "L, the push's frame");
    assert!(live.floor_frame() < Frame(60) && t > Frame(64), "the floor below L, T above 64: {t:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present), &mut all);
    let (f, root, _) = live.hold_at(Frame(60), &s).expect("an ask at L is served");
    let want = oracle.hold_at(Frame(60), &all).expect("the oracle's state at 60");
    assert_eq!((f, root), (want.0, want.1), "the newest cut at or below L, the oracle's");
    for ask in [61, 64, t.0 - 1] {
        let (f, root, _) = live.hold_at(Frame(ask), &s).expect("a state at or below L");
        assert!(f <= Frame(60), "an ask at {ask}, in (L, T), never gets the replaced line's: {f:?}");
        assert_eq!((f, root), (want.0, want.1), "the ask at {ask}");
    }
    let (f, root, _) = live.hold_at(t, &s).expect("an ask at T is served");
    let want = oracle.hold_at(t, &all).expect("the oracle's state at T");
    assert_eq!((f, root), (want.0, want.1), "the state at T, the oracle's");
}

/// @neon-reviewer's 3: two deferred pushes, at 84 and then at 54, the second arriving while the first's job runs past
/// it (its copy already above 54), so it waits for the follow-up. The first job's swap brings 84 only: the marker stays on 54, so before the
/// follow-up's swap the live line lacks 54 with no inline re-step for it, and no state at or above it is held (M2 F6 E,
/// ported from main's `Pending` cut); after it the live line is the never-deferring replica's.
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
    assert_ne!(p.routed.vector(), p.inline.vector(), "the live line lacks 54 until the follow-up's swap");
    if let Some((f, ..)) = p.routed.hold_at(t1, &p.s) {
        assert!(f < Frame(54), "no state held at or above 54 before the follow-up's swap: {f:?}");
    }
    let t2 = p.run_to_swap(2);
    p.advance_to(t2.0 + 16);
    let at = (t2.0 / K + 1) * K;
    p.same_root(&p.cut_leaving_out(at, &[]), "holding both, after the follow-up's swap");
    assert_eq!(p.routed.vector(), p.inline.vector(), "both pushes in");
    assert_eq!(p.routed.faults(), faults);
}

/// M2 F6 (@engine-architect's ruling on the twin flood): a replica with no re-runs configured, given a late push at 60
/// below its time floor and at or above its tail, can't bring it in: it is lost, knowingly. `unapplied_from` is 60,
/// final reads are held at or below it, and no protocol fault is counted (under F6 the floor is this machine's own,
/// and the push is legitimate). Red before: it counted a protocol fault and dropped the push silently (the harness's
/// twin-flood split).
#[test]
fn a_replica_with_no_re_runs_takes_a_late_entry_below_its_floor_as_lost_never_a_fault() {
    let (mut live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(100), &mut s);
    live.set_on_loop_cap(K);
    live.advance(Frame(104), &mut s);
    assert!(live.floor_frame() > Frame(60), "the floor passed 60: {:?}", live.floor_frame());
    let faults = live.faults();
    s.add(late.expect("held back"));
    live.advance(Frame(106), &mut s);
    let status = pe_seams::Replica::rerun_status(&live);
    assert_eq!((status.lost_since, status.unapplied_from), (Some(Frame(60)), Some(Frame(60))), "lost, knowingly");
    assert_eq!(live.faults(), faults, "never a protocol fault");
    let unvouched = pe_seams::Replica::first_unvouched(&live);
    assert!(unvouched.is_some_and(|f| f <= Frame(60)), "final reads held at or below it: {unvouched:?}");
}

/// R2 (@engine-architect's row): a deferred push at 60, and before its job's swap the floor passes it (M2 F6 E: by
/// time, the on-loop window cut to one grid step; main's row moved it with a final cut at 64). The marker is moot from
/// there and P3's path owns the push: the live line lacks it below the floor. After the swap the copy's root above it
/// is the oracle's, nothing counts a fault, and the live line ends at the oracle's state.
#[test]
fn a_deferred_change_the_floor_passes_before_its_swap_roots_from_the_swap() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(60));
    let mut live = live.with_reruns().with_swaps(15);
    drive(&mut live, &mut s, 40, Some(0), None);
    live.advance(Frame(100), &mut s);
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(Some(Duration::from_millis(1)));
    live.fix_swap_cost(Duration::ZERO);
    let faults = live.faults();
    s.add(late.expect("held back"));
    live.advance(Frame(102), &mut s);
    assert_eq!(live.reruns().deferred, 1);
    live.set_on_loop_cap(K);
    live.advance(Frame(104), &mut s);
    assert!(live.floor_frame() > Frame(60), "the floor passed the deferred push: {:?}", live.floor_frame());
    let mut present = 104;
    while live.reruns().swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let counts = live.reruns();
    assert_eq!((counts.swaps, counts.install_failed, counts.failed), (1, 0, 0), "{counts:?}");
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, None);
    oracle.advance(Frame(present + 2), &mut all);
    assert_eq!(live.live_root(Frame(72)), oracle.grid_root(Frame(72)), "the swap's root at 72, the oracle's");
    live.advance(Frame(present + 2), &mut s);
    assert_eq!(live.vector(), oracle.vector(), "the live line holds the push");
    assert_eq!(live.faults(), faults);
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
    live.fix_swap_cost(Duration::ZERO);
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
    assert_eq!(live.root_of_cut(&c64, &s).ok(), oracle.grid_root(Frame(64)), "rooted on the live line, not rung 2");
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
    // The oracle is stepped to a fixed frame just past 48, never to the pair's present: its time floor trails its frame
    // by `on_loop_cap`, and the pair's swap takes more ticks under load (its fold budget is wall time), so an oracle
    // advanced to that present had its floor past 48 and its live root there gone (`None`; @vdw-physics, the flake).
    let (mut oracle, mut all, _) = dense_pit(dense);
    oracle.advance(Frame(56), &mut all);
    let want = oracle.grid_root(Frame(48));
    assert!(want.is_some(), "the oracle's live root at 48");
    assert_eq!(p.routed.root_of_cut(&c48, &p.s).ok(), want, "the oracle's root at 48");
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
    live.fix_swap_cost(Duration::ZERO);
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
    assert_eq!((counts.deferred_dropped, counts.jobs_covered), (1, 1), "{counts:?}");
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

/// One run of the outcome-floor rows (@coordinator-opus's ruling on @engine-architect's design, 2026-12-16): the pit
/// with two deletes, the first at `late_at` held back, and an outcome window of `window` frames, stepped to `add_at`
/// two frames an advance with h 100 frames behind the present and the live floor 40 behind it. Then the late delete
/// comes. With `g`, it comes below h, as a divergence repair brings it: only a history job from the never-late
/// oracle's signed state at `g` re-runs it (no ordinary re-run reaches below the history's tail at h). Without, it
/// comes as an ordinary late entry above h. The replica is advanced until the swap is in and its notes drained.
struct FloorSwap {
    live: ReplicaImpl<PeWorld>,
    s: Source,
    late: SignedEntry,
    /// The outcome floor when the late delete came, and when its swap was in.
    floor_at_add: Frame,
    floor_at_install: Frame,
    /// The present when the swap was in, and at the end.
    install_at: u64,
    present: u64,
    /// The records and the unlisted spans of the views from the late delete's arrival on, in view order.
    records: Vec<pe_seams::StepRecord>,
    unlisted: Vec<pe_seams::UnlistedCorrections>,
}

fn floor_swap(window: u64, late_at: u64, add_at: u64, g: Option<u64>) -> FloorSwap {
    PIT_DELETES.with(|c| c.set(true));
    PIT_DELETES_AT.with(|c| c.set((late_at, late_at + 42)));
    PIT_OUTCOMES_WINDOW.with(|c| c.set(Some(window)));
    let (live, mut s, late) = small_pit(add_at + 600, 4, 10_000, Some(0), Some(late_at));
    let (mut oracle, mut all, _) = small_pit(add_at + 600, 4, 10_000, None, None);
    PIT_OUTCOMES_WINDOW.with(|c| c.set(None));
    PIT_DELETES_AT.with(|c| c.set((60, 102)));
    PIT_DELETES.with(|c| c.set(false));
    let late = late.expect("held back");
    let mut live = live.with_reruns().with_swaps(15);
    live.set_on_loop_cap(40);
    let mut views = Views(None);
    let mut present = 0;
    let step = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: &mut u64| {
        *present += 2;
        s.horizon = Some(Frame(present.saturating_sub(100)));
        live.advance(Frame(*present), s);
    };
    while present < add_at {
        step(&mut live, &mut s, &mut present);
        let _ = views.take(&live);
    }
    // The live floor stays where it is from here, so the swap's T is above it.
    live.set_on_loop_cap(u64::MAX);
    let floor_at_add = live.outcomes_floor();
    s.add(late.clone());
    if let Some(g) = g {
        assert!(Frame(late_at) < live.settled(), "the late delete is below h");
        s.changed = None;
        // Stepped only to `g`: an export reads the donor's present object list, and the deletes above `g` take a ball.
        oracle.advance(Frame(g), &mut all);
        let cut = cut_at(&all, 5_000, g);
        let import = full_import(&mut oracle, &mut all, &cut);
        let (g, root) = (import.cut.at.frame, import.target_root);
        assert_eq!(live.rerun_from_signed(g, root, import, &s), Ok(root), "the history job");
    }
    let swapped = |live: &ReplicaImpl<PeWorld>| live.reruns().swaps + live.reruns().history_swaps;
    let (mut records, mut unlisted) = (Vec::new(), Vec::new());
    let mut seen = |views: &mut Views, live: &ReplicaImpl<PeWorld>| {
        records.extend(views.take(live));
        let view = live.view();
        if let Some(u) = &view.unlisted_corrections
            && unlisted.last() != Some(u)
        {
            unlisted.push(u.clone());
        }
    };
    while swapped(&live) == 0 && present < add_at + 500 {
        step(&mut live, &mut s, &mut present);
        seen(&mut views, &live);
    }
    assert!(swapped(&live) >= 1, "the swap: {:?}", live.reruns());
    let (floor_at_install, install_at) = (live.outcomes_floor(), present);
    while live.notes_queued() > 0 && present < install_at + 400 {
        step(&mut live, &mut s, &mut present);
        seen(&mut views, &live);
    }
    for _ in 0..4 {
        step(&mut live, &mut s, &mut present);
        seen(&mut views, &live);
    }
    assert_eq!(live.notes_queued(), 0, "drained: {:?}", live.reruns());
    FloorSwap { live, s, late, floor_at_add, floor_at_install, install_at, present, records, unlisted }
}

/// The records the views got, in order, as `(entry, frame, outcome, corrected)`.
fn told(records: &[pe_seams::StepRecord]) -> Vec<(pe_seams::EntryRef, Frame, pe_seams::Outcome, bool)> {
    records.iter().map(|r| (r.entry, r.frame, r.outcome.clone(), r.corrected)).collect()
}

/// [`floor_swap`]'s run and its control, the same run keeping every outcome, with what the row prints.
fn floor_swap_and_control(window: u64, late_at: u64, add_at: u64, g: Option<u64>) -> (FloorSwap, FloorSwap) {
    let run = floor_swap(window, late_at, add_at, g);
    let control = floor_swap(u64::MAX, late_at, add_at, g);
    eprintln!(
        "outcome floor {:?} when the late delete came, {:?} at the install (present {}); unlisted {:?}; {} records \
         (control {}); {:?}",
        run.floor_at_add,
        run.floor_at_install,
        run.install_at,
        run.unlisted,
        run.records.len(),
        control.records.len(),
        run.live.reruns(),
    );
    assert_eq!(control.live.outcomes_floor(), Frame(0), "the control keeps every outcome");
    assert_eq!(control.live.reruns().swap_below_outcomes_floor, 0);
    assert!(control.unlisted.is_empty());
    (run, control)
}

/// (Outcomes floor) The default window is the refork window plus the margin `keep_s` gets, at the rate: defined from
/// pe-agree's constants, never a second literal (@fable-reviewer's condition 2).
#[test]
fn the_outcome_window_is_the_refork_window_plus_its_margin() {
    let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    let hz = f64::from(pe_seams::SimRate::DEFAULT.hz());
    let want = (pe_seams::agree::REFORK_WINDOW_S + pe_seams::agree::REFORK_MARGIN_S) * hz;
    assert_eq!(config.outcomes_window, want.ceil() as u64);
    assert_eq!(config.outcomes_window, 3_900, "65 s at 60 Hz");
}

/// (Outcomes floor, row (b)) An ordinary late entry's swap, with the floor moving below it, itemises its corrections
/// as it did with no floor: the same records with the same `corrected` marks, nothing told coarsely, and the same
/// outcomes. Window 240 frames; the late delete at 600 arrives at 660, above h (560) and below the live floor (620),
/// so it re-runs from above the history's tail, which here is above the floor.
#[test]
fn a_swap_inside_the_outcome_window_itemises_its_corrections_as_without_the_floor() {
    let (run, control) = floor_swap_and_control(240, 600, 660, None);
    let c = run.live.reruns();
    assert!(run.floor_at_add >= Frame(300), "the floor moved: {:?}", run.floor_at_add);
    assert!(run.floor_at_install <= Frame(600), "the late entry is inside: {:?}", run.floor_at_install);
    assert!(run.unlisted.is_empty(), "nothing told coarsely: {:?}", run.unlisted);
    assert_eq!(c.swap_below_outcomes_floor, 0, "{c:?}");
    assert!(c.swap_noted >= 2, "the swap changed records: {c:?}");
    assert!(run.records.iter().any(|r| r.entry == run.late.id() && r.frame == Frame(600)), "the late delete itself");
    assert_eq!(told(&run.records), told(&control.records), "the same records as without the floor");
    let t = run.live.rerun_floor().expect("the swap's T");
    let outcome = |r: &ReplicaImpl<PeWorld>, id: &pe_seams::EntryRef| pe_seams::Replica::outcome(r, id);
    let mut checked = 0;
    for (_, es) in run.s.entries.range(run.live.outcomes_floor()..t) {
        for en in es {
            assert_eq!(outcome(&run.live, &en.id()), outcome(&control.live, &en.id()));
            checked += 1;
        }
    }
    assert!(checked > 0);
}

/// (Outcomes floor, row (c); @fable-reviewer's condition 2) A re-run from the refork window's edge is itemised in full.
/// The refork window is scaled to 240 frames here, and the outcome window is it plus the real margin
/// ([`pe_seams::agree::REFORK_MARGIN_S`] at the rate, 300 frames), so the floor trails the present by at least 540. A
/// repair's history job re-runs from 576, exactly the scaled window below the present (816), with the floor already
/// past 200; the late delete at 600 is in its span. Its swap is in inside the margin, the floor is still below 576
/// then, and every record is itemised as without the floor. The replica never sees a refork as such: an agreement
/// branch change up to the refork window deep reaches it as a re-run from that frame, below the tail by the history
/// path (or an import, which tells `unknown` anyway). So a history re-run from the present less the refork window is
/// the deepest refork the replica can be asked to itemise (@engine-architect).
#[test]
fn a_re_run_from_the_refork_window_s_edge_is_itemised_in_full() {
    let hz = u64::from(pe_seams::SimRate::DEFAULT.hz());
    let margin = (pe_seams::agree::REFORK_MARGIN_S * hz as f64) as u64;
    let (refork, g) = (240, 576);
    let (run, control) = floor_swap_and_control(refork + margin, 600, g + refork, Some(g));
    let c = run.live.reruns();
    assert!(run.floor_at_add >= Frame(200), "the floor moved: {:?}", run.floor_at_add);
    assert!(run.install_at < g + refork + margin, "the swap is in inside the margin: {}", run.install_at);
    assert!(run.floor_at_install <= Frame(g), "{:?}", run.floor_at_install);
    assert!(run.unlisted.is_empty(), "nothing told coarsely: {:?}", run.unlisted);
    assert_eq!(c.swap_below_outcomes_floor, 0, "{c:?}");
    assert!(c.swap_noted >= 2, "the swap changed records: {c:?}");
    assert!(run.records.iter().any(|r| r.entry == run.late.id() && r.corrected), "the late delete, a correction");
    assert_eq!(told(&run.records), told(&control.records), "itemised in full");
}

/// (Outcomes floor, row (d); @fable-reviewer's condition 3, and the replica's half of row (e)) The floor changes
/// nothing agreed. Window 120 frames; a repair's history job re-runs from 576 at 816, when the floor is past 600: older
/// than the window. With the floor and without it, the swap is in at the same T, and the replica ends with the same
/// root and the same views' objects and final frame; the records from the floor up are the same. Only the notes below
/// the floor differ: none of them reaches the views, the swap's records there are counted, and the view tells the span
/// coarsely, from the job's base to the floor, repaired at T.
#[test]
fn the_outcome_floor_changes_nothing_agreed() {
    let g = 576;
    let (mut run, mut control) = floor_swap_and_control(120, 600, g + 240, Some(g));
    let c = run.live.reruns();
    let floor = run.floor_at_install;
    assert!(floor > Frame(600), "the late entry is below the floor: {floor:?}");
    let t = run.live.rerun_floor().expect("the swap's T");
    assert_eq!(Some(t), control.live.rerun_floor(), "the same T");
    assert_eq!(run.present, control.present);
    let k = run.present / K * K;
    let (cut, cut_c) = (cut_at(&run.s, 9_999, k), cut_at(&control.s, 9_999, k));
    let root = run.live.root_of_cut(&cut, &run.s).expect("a root");
    assert_eq!(Some(root), control.live.root_of_cut(&cut_c, &control.s).ok(), "the same root at {k}");
    let (view, view_c) = (run.live.view(), control.live.view());
    assert_eq!(view.objects, view_c.objects, "the same objects");
    assert_eq!((view.frame, view.final_frame), (view_c.frame, view_c.final_frame));
    // The notes: the control itemises below the floor, the run tells that span coarsely.
    assert!(control.records.iter().any(|r| r.frame < floor && r.corrected), "the control itemised below the floor");
    assert!(run.records.iter().all(|r| r.frame >= floor), "none below the floor reached the views");
    let above =
        |rs: &[pe_seams::StepRecord]| told(&rs.iter().filter(|r| r.frame >= floor).cloned().collect::<Vec<_>>());
    assert_eq!(above(&run.records), above(&control.records), "the same records from the floor up");
    assert_eq!(run.unlisted.len(), 1, "one coarse tell: {:?}", run.unlisted);
    let u = &run.unlisted[0];
    assert_eq!((u.from, u.to, u.repaired_at.frame), (Frame(g), floor, t), "{u:?}");
    let span = run.s.entries.range(Frame(g)..floor).map(|(_, es)| es.len() as u64).sum::<u64>();
    assert!(c.swap_below_outcomes_floor >= span, "{c:?}, {span} entries in the span");
}

/// (The hostile-hole item, row (b) after a world taken; @coordinator-opus's ruling and @fable-reviewer, 2026-12-17) A
/// history job's swap is a world taken's install: it resets the lacked note's by-chain reads to the image's heads. An
/// entry stamped below the swap's base that reaches this member after it (a fill: a desync take's base is bounded by
/// the taker's live frame, not its settled frame, so an honest late entry can land below it) comes with its change
/// report and is noted lacked, exactly it, read from the image's heads. The push at 42 is held back from this member
/// and from the donor, whose image at 48 lacks it too; the source's settled frame is 0, below the base. Red with the
/// swap's reset taken out (diverge/hole-swap-red): the read starts from no heads and notes every entry below the base.
#[test]
fn after_a_history_swap_a_fill_below_its_base_is_noted_from_the_image_s_heads() {
    let (live, mut s, late) = small_pit(400, 16, 10_000, Some(0), Some(42));
    let mut live = live.with_reruns().with_swaps(15);
    s.by_chain = true;
    drive(&mut live, &mut s, 160, Some(0), None);
    let (mut oracle, mut all, _) = small_pit(400, 16, 10_000, None, Some(42));
    oracle.advance(Frame(160), &mut all);
    let c48 = cut_at(&all, 5000, 48);
    let import = full_import(&mut oracle, &mut all, &c48);
    let (g, theirs) = (import.cut.at.frame, import.target_root);
    assert_eq!(g, Frame(48), "the image at 48, above the source's settled frame (0) and the held push at 42");
    assert_eq!(live.rerun_from_signed(g, theirs, import, &s), Ok(theirs), "the job is based");
    let mut present = 160;
    while live.reruns().history_swaps == 0 && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    assert_eq!(live.reruns().history_swaps, 1, "swapped: {:?}", live.reruns());
    let status = |live: &ReplicaImpl<PeWorld>| pe_seams::Replica::rerun_status(live);
    assert_eq!(status(&live).lacked_from, None, "nothing lacked before the fill");
    let (noted, faults) = (live.reruns().lacked_noted, live.faults());
    let push = late.expect("the push at 42");
    s.add(push.clone());
    s.changed = Some(Frame(42));
    for _ in 0..4 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    println!(
        "after the swap at base {g:?}: lacked from {:?}, {} noted, faults {}",
        status(&live).lacked_from,
        live.reruns().lacked_noted - noted,
        live.faults() - faults
    );
    assert_eq!(live.faults(), faults, "a fill below the base is no fault");
    assert_eq!(status(&live).lacked_from, Some(Frame(42)), "the fill is noted lacked at its stamp");
    assert_eq!(live.reruns().lacked_noted - noted, 1, "exactly the fill, read from the image's heads");
}

// ---- Replaced intervals (the shallow-deferral ticket): a line that never ends ----

/// What [`long_line`] saw.
#[derive(Debug)]
struct LongLine {
    /// The largest lag of the tail told to the source behind the horizon given it, after the first `HORIZON` frames.
    tail_lag_max: u64,
    /// The last tail told, and the horizon then.
    tail: u64,
    horizon: u64,
    /// The fold's and the set cursor's marks at the half-way sample and at the end.
    marks_half: (usize, usize),
    marks_end: (usize, usize),
    /// The most replaced intervals standing at once.
    intervals_max: usize,
    swaps: u64,
    /// The agreed state's frame at the end.
    agreed: u64,
    /// Holds at grid frames between intervals checked equal to the oracle's, and forks at the agreed state checked
    /// stepping to the oracle's roots (every 600 frames).
    served: u64,
    forks: u64,
    /// The deep pushes at the end, the recent one first: the faults, horizon violations and jobs started after each.
    deep: Vec<(u64, u64, u64)>,
}

/// The horizon's lag behind the present in [`long_line`]: 20 s (pe-agree's keep_s is 70 s; shorter keeps the row quick).
const HORIZON: u64 = 1_200;

/// A line that never ends, as a deferring member has: `frames` frames of the pushed pit, about half of the pushes
/// arriving late, by `late(stamp)` frames (`None`: on time), each deferred to a job and swapped in when `defer` (a 1 ns
/// inline budget), rolled back inline when not (the control). The floor trails the present by 60 frames (W), the horizon
/// by [`HORIZON`], the kept policy is `KeptPolicy::at`'s (a slot every 600 frames), and a cut is rooted every K frames 30
/// behind. Every `K` frames between intervals a hold at that grid frame is checked against `oracle` (every entry in
/// order). At the end a push `HORIZON / 2` old and one `3 * HORIZON` old arrive.
fn long_line(frames: u64, defer: bool, late: impl Fn(u64) -> Option<u64>) -> LongLine {
    let end = frames;
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
    let (live, mut s, _) = small_pit(end + 1_064, 600, 36_000, Some(0), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(15);
    let (mut oracle, mut all, _) = small_pit(end + 1_064, 600, 36_000, None, None);
    let (near, far) = ((end - HORIZON / 2) / 6 * 6, (end - 3 * HORIZON) / 6 * 6);
    let mut arrive: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    let mut deep = Vec::new();
    let stamps: Vec<u64> = s.entries.keys().map(|f| f.0).filter(|f| *f > 200 && *f < end).collect();
    for f in stamps {
        if f == near || f == far {
            // The oracle is the in-order history of what arrives before them.
            all.entries.remove(&Frame(f));
            deep.extend(s.entries.remove(&Frame(f)).expect("a push"));
        } else if let Some(by) = late(f) {
            arrive.entry(f + by).or_default().extend(s.entries.remove(&Frame(f)).expect("a push"));
        }
    }
    let (mut height, mut present) = (0, 0);
    let step = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: u64, height: &mut u64| {
        s.horizon = Some(Frame(present.saturating_sub(HORIZON)));
        live.advance(Frame(present), s);
        if present.is_multiple_of(K) && present >= 30 + K {
            *height += 1;
            let _ = live.root_of_cut(&cut_at(s, *height, (present - 30) / K * K), s);
        }
    };
    while present < 200 {
        present += 1;
        step(&mut live, &mut s, present, &mut height);
    }
    live.seed_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    if defer {
        live.set_inline_budget(Some(Duration::from_nanos(1)));
        live.fix_swap_cost(Duration::ZERO);
    }
    let mut out = LongLine {
        tail_lag_max: 0,
        tail: 0,
        horizon: 0,
        marks_half: (0, 0),
        marks_end: (0, 0),
        intervals_max: 0,
        swaps: 0,
        agreed: 0,
        served: 0,
        forks: 0,
        deep: Vec::new(),
    };
    while present < end {
        present += 1;
        for e in arrive.remove(&present).unwrap_or_default() {
            s.add(e);
        }
        step(&mut live, &mut s, present, &mut height);
        let horizon = present.saturating_sub(HORIZON);
        let tail = s.tail.map_or(0, |t| t.0);
        if present > 2 * HORIZON {
            out.tail_lag_max = out.tail_lag_max.max(horizon.saturating_sub(tail));
        }
        let intervals = live.replaced_intervals();
        out.intervals_max = out.intervals_max.max(intervals.len());
        if present == end / 2 {
            out.marks_half = live.mark_counts();
        }
        // The agreed state through the run, not only at its end (@fable-reviewer): the ring's surviving keys move
        // through the lattice's phases over time, and a stale key counted current would show here.
        if present.is_multiple_of(600) && present >= 2 * HORIZON {
            oracle.advance(Frame(present), &mut all);
            agreed_steps_as_the_oracle(&live, &mut s, &mut oracle);
            out.forks += 1;
        }
        // A hold at a grid frame between two intervals is served, and it is the in-order history's state.
        if defer && present.is_multiple_of(8 * K) && intervals.len() >= 2 {
            let g = (intervals[0].1.0.div_ceil(K) * K..intervals[1].0.0).step_by(K as usize).next();
            // Every entry stamped below it has arrived (lateness is at most 11 frames).
            if let Some(g) = g.filter(|g| *g >= live.floor_frame().0 && g + 12 <= present) {
                oracle.advance(Frame(present), &mut all);
                let want = oracle.hold_at(Frame(g), &all);
                if let (Some((f, root, _)), Some((wf, wroot, _))) = (live.hold_at(Frame(g), &s), want) {
                    let inside = live.replaced_intervals().iter().any(|(a, b)| *a <= f && f < *b);
                    assert!(!inside, "a served state is outside every interval: {f:?}");
                    if f == wf {
                        assert_eq!(root, wroot, "the state at {f:?} between {intervals:?}");
                        out.served += 1;
                    }
                }
            }
        }
    }
    out.marks_end = live.mark_counts();
    out.swaps = live.reruns().swaps;
    out.tail = s.tail.map_or(0, |t| t.0);
    out.horizon = present.saturating_sub(HORIZON);
    oracle.advance(Frame(present), &mut all);
    out.agreed = agreed_steps_as_the_oracle(&live, &mut s, &mut oracle);
    for e in [deep[1].clone(), deep[0].clone()] {
        let (faults, violations, started) =
            (live.faults(), live.rerun_status().horizon_violations, live.reruns().started);
        s.add(e);
        for _ in 0..600 {
            present += 1;
            step(&mut live, &mut s, present, &mut height);
        }
        out.deep.push((
            live.faults() - faults,
            live.rerun_status().horizon_violations - violations,
            live.reruns().started - started,
        ));
    }
    println!("LONGLINE {} {:?}", std::thread::current().name().unwrap_or("?"), out);
    out
}

/// The agreed state is the in-order history's: a fork there steps to `oracle`'s roots for 64 frames. Its frame.
fn agreed_steps_as_the_oracle(live: &ReplicaImpl<PeWorld>, s: &mut Source, oracle: &mut ReplicaImpl<PeWorld>) -> u64 {
    let (agreed, _) = live.agreed_state().expect("an agreed state");
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    let mut fork = live.fork_at_agreed(config, s).expect("a fork at the agreed state");
    let to = agreed.0 + 64;
    fork.advance(Frame(to), s);
    for f in (agreed.0.div_ceil(K) * K..=to).step_by(K as usize).map(Frame) {
        assert_eq!(fork.grid_root(f), oracle.grid_root(f), "the fork's root at {f:?}, from the agreed {agreed:?}");
    }
    assert_eq!(fork.faults(), 0);
    agreed.0
}

/// What a deferring member's never-ending line must look like (@engine-architect's and @fable-reviewer's acceptance):
/// its tail follows the horizon within a kept slot of the inline control's, its marks stay flat, few intervals stand,
/// its agreed state is recent and the in-order history's, and the deep pushes go as the control's: the one past the
/// horizon lost (a fault and a horizon violation, no job), the one within re-run. Red before the intervals: the tail
/// stuck at the first deferral's frame, the fold's marks grew by about 12 a second, and the old agreed state stayed.
fn a_never_ending_line_keeps_up(late: impl Fn(u64) -> Option<u64> + Copy) {
    let frames = 6 * HORIZON;
    let control = long_line(frames, false, late);
    let line = long_line(frames, true, late);
    assert!(line.swaps > frames / 30, "the line kept swapping: {line:?}");
    assert!(line.tail_lag_max <= 600 + 2 * K, "the tail follows the horizon: {line:?}, control {control:?}");
    assert!(line.tail + 600 >= control.tail, "within a slot of the control's: {line:?}, control {control:?}");
    for (half, end, what) in
        [(line.marks_half.0, line.marks_end.0, "fold"), (line.marks_half.1, line.marks_end.1, "set")]
    {
        assert!(end <= half + half / 4 + 16, "the {what} marks stay flat: {line:?}");
    }
    assert!(line.intervals_max <= 16, "{line:?}");
    assert!(line.agreed + 600 + 2 * K >= control.agreed, "the agreed state keeps up: {line:?}, control {control:?}");
    assert_eq!(line.deep[1], control.deep[1], "the push past the horizon goes as the control's: {line:?}");
    assert_eq!(line.deep[1], (1, 1, 0), "lost: a fault, a horizon violation, no job: {line:?}");
    assert_eq!(line.deep[0].0, 0, "the recent push is re-run without a fault: {line:?}");
    assert!(line.deep[0].2 >= 1, "a job started for it: {line:?}");
    assert!(line.served >= 20, "holds between intervals were checked against the oracle: {line:?}");
    assert!(line.forks >= 6, "the agreed state was forked through the run: {line:?}");
}

/// The lattice: every other push (one per 12 frames) 7 frames late, as the long-line diag had it. Every key then sits at
/// an interval's edge or inside one (@fable-reviewer): an off-by-one at either edge flips the result.
#[test]
fn a_never_ending_line_on_the_lattice_keeps_up_with_the_control() {
    a_never_ending_line_keeps_up(|f| ((f / 6) % 2 == 0).then_some(7));
}

/// Spread: about half of the pushes late, by 2 to 11 frames ((C)'s range), chosen by a hash of the stamp, off the
/// 12-frame lattice. Not quite a never-ending line: a run of on-time pushes longer than W lets the line end now and then
/// (@fable-reviewer), so before the intervals its tail lagged only a little past the bound (623); its red is the fold's
/// marks (620 -> 1,283).
#[test]
fn a_never_ending_line_with_spread_lateness_keeps_up_with_the_control() {
    a_never_ending_line_keeps_up(|f| {
        let h = f.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        (h % 2 == 0).then_some(2 + (h / 2) % 10)
    });
}

// ---- The release swap loop (the shallow-deferral ticket, reopened 2026-12-18) ----

/// What [`swap_loop`] saw, one entry per 60 frames after the trigger push arrived.
#[derive(Debug, Default)]
struct SwapLoop {
    /// Swaps installed in each 60 frames.
    swaps: Vec<u64>,
    /// Whether a swap's line stood (`RerunStatus::replaced`) at any frame of each 60.
    standing: Vec<bool>,
    /// Roll-backs refused for want of a current key (`RerunCounts::rollback_replaced`), and faults, over the run.
    refused: u64,
    faults: u64,
    /// At the end: the tail told to the source, and the agreed state's frame (@fable-reviewer: a line that never ends
    /// holds both back).
    tail: u64,
    agreed: u64,
    /// Late entries rolled back onto the copy's own state below T (`RerunCounts::lowered`), and the grid frames near
    /// the end whose live root was checked equal to the in-order history's.
    lowered: u64,
    roots: u64,
    /// Signature points whose root was checked equal to the in-order history's, and roll-backs counted below a
    /// standing T (`RerunCounts::live_rebased`).
    signed: u64,
    rebased: u64,
    /// Holds through the run checked equal to the in-order history's.
    held: u64,
}

/// The release loop's shape (s1runs fz-natural-20261218T124340Z, main d7af15e7b): every push arrives late, by 8 to 52
/// frames, all above the floor, which trails the present by 60 frames (D_cap; nothing gives D_on). In the app the
/// other member's hand inputs come every frame a few frames late, against a T 3-11 frames behind the present; here
/// the pushes come every 6 frames, so a wider lateness keeps several stamped below a swap's T still in flight when it
/// installs. With `trigger`, one push at about frame 1,000 arrives 90 frames late, below the floor: a re-run, whose
/// swap's line stands with T near the present. `budget` is the inline re-sim budget (`None`: every roll-back fits).
fn swap_loop(budget: Option<Duration>, trigger: bool) -> SwapLoop {
    const END: u64 = 3_000;
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
    let (live, mut s, _) = small_pit(END + 1_064, 600, 36_000, Some(0), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(15);
    let (mut oracle, mut all, _) = small_pit(END + 1_064, 600, 36_000, None, None);
    let late = |f: u64| Some(8 + (f.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) % 45);
    let stamps: Vec<u64> = s.entries.keys().map(|f| f.0).filter(|f| *f > 200 && *f < END).collect();
    // Two pushes below the floor, the second long after the first's line ended (@fable-reviewer: a base search after
    // a lowering reads the fold's marks again).
    let at = |from: u64| *stamps.iter().find(|f| **f >= from).expect("a push at the trigger");
    let (trigger_on, trigger, second) = (trigger, at(1_000), at(2_000));
    let mut arrive: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for f in stamps {
        if let Some(by) = if (f == trigger || f == second) && trigger_on { Some(90) } else { late(f) } {
            arrive.entry(f + by).or_default().extend(s.entries.remove(&Frame(f)).expect("a push"));
        }
    }
    let (mut height, mut present) = (0, 0);
    let step = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: u64, height: &mut u64| {
        s.horizon = Some(Frame(present.saturating_sub(HORIZON)));
        live.advance(Frame(present), s);
        if present.is_multiple_of(K) && present >= 30 + K {
            *height += 1;
            let _ = live.root_of_cut(&cut_at(s, *height, (present - 30) / K * K), s);
        }
    };
    while present < 200 {
        present += 1;
        step(&mut live, &mut s, present, &mut height);
    }
    // Fixed costs, so the budget row decides the same way under any load.
    live.fix_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.set_inline_budget(budget);
    // Rule (a) here: a swap costs 100 ms, more than any of these lowerings' re-steps (5 ms and 1 ms a frame), so each
    // lowering goes ahead; the budget row's deferrals are those predicted over 100 ms.
    live.fix_swap_cost(Duration::from_millis(100));
    let mut out = SwapLoop::default();
    let arrived = trigger + 90;
    let (mut swaps, mut standing) = (0, false);
    while present < END {
        present += 1;
        for e in arrive.remove(&present).unwrap_or_default() {
            s.add(e);
        }
        step(&mut live, &mut s, present, &mut height);
        if present == arrived {
            swaps = live.reruns().swaps;
        }
        if present > arrived {
            standing |= live.rerun_status().replaced.is_some();
            // A hold at a grid frame every push below which has arrived (lateness is at most 52 frames, and 90 for
            // the two below the floor) is the in-order history's state where it is served (@fable-reviewer).
            if (present - arrived).is_multiple_of(30) {
                let g = Frame((present - 100) / K * K);
                oracle.advance(Frame(present), &mut all);
                if let (Some((f, root, _)), Some((wf, wroot, _))) = (live.hold_at(g, &s), oracle.hold_at(g, &all))
                    && f == wf
                {
                    assert_eq!(root, wroot, "the state held at {f:?} for {g:?}");
                    out.held += 1;
                }
            }
            if (present - arrived).is_multiple_of(60) {
                let now = live.reruns().swaps;
                out.swaps.push(now - swaps);
                out.standing.push(standing);
                (swaps, standing) = (now, false);
            }
        }
    }
    (out.refused, out.faults) = (live.reruns().rollback_replaced, live.faults());
    out.tail = s.tail.map_or(0, |t| t.0);
    out.lowered = live.reruns().lowered;
    // The live line holds every entry: once every push has arrived (the last is at most 52 frames late), its roots from
    // the floor up (where it keeps them), and the agreed state's fork, are the in-order history's.
    while present < END + 120 {
        present += 1;
        for e in arrive.remove(&present).unwrap_or_default() {
            s.add(e);
        }
        step(&mut live, &mut s, present, &mut height);
    }
    assert!(arrive.is_empty(), "every push arrived");
    oracle.advance(Frame(present), &mut all);
    for g in (live.floor_frame().0..present).filter(|g| g.is_multiple_of(K)).map(Frame) {
        if let Some(root) = live.grid_root(g) {
            assert_eq!(Some(root), oracle.grid_root(g), "the live root at {g:?}: {out:?}");
            out.roots += 1;
        }
    }
    assert!(out.roots >= 4, "live roots compared: {out:?}");
    // And so are the roots it signs (@engine-architect): no signature record of the copy's line, which lacks the late
    // entry, outlives the lowering.
    let want: BTreeMap<Frame, Hash> =
        oracle.sig_points(Frame(present - 2), None, 1_000, &all).into_iter().map(|p| (p.frame, p.root)).collect();
    for p in live.sig_points(Frame(present - 2), None, 1_000, &s) {
        if let Some(root) = want.get(&p.frame) {
            assert_eq!(p.root, *root, "the root signed at {:?}: {out:?}", p.frame);
            out.signed += 1;
        }
    }
    assert!(out.signed >= 2, "signature roots compared: {out:?}");
    out.rebased = live.reruns().live_rebased;
    out.agreed = agreed_steps_as_the_oracle(&live, &mut s, &mut oracle);
    println!("SWAPLOOP {budget:?} {trigger_on} {out:?}");
    out
}

/// The loop's acceptance (@engine-architect, @fable-reviewer, @coordinator-opus): the push below the floor starts a
/// line (with no such push, no line: the control), and it ends; the swaps stop, with no refusal or fault, and the tail
/// and the agreed state keep up with the control's. Red on main d7af15e7b: every later late push below T re-ran and
/// swapped, so the line stood to the end (fz-natural: A swapped in 270 of 274 s, 5-8 a second, 37 ms each).
fn a_line_one_late_push_starts_ends(budget: Option<Duration>) {
    let control = swap_loop(budget, false);
    assert_eq!(control.swaps.iter().sum::<u64>(), 0, "no push below the floor, no line: {control:?}");
    let out = swap_loop(budget, true);
    assert!(out.swaps.iter().take(3).sum::<u64>() >= 1, "the push below the floor started a line: {out:?}");
    let n = out.swaps.len();
    assert!(n >= 25, "{out:?}");
    assert_eq!(out.swaps[n - 10..].iter().sum::<u64>(), 0, "the swaps stopped: {out:?}");
    assert!(out.standing[n - 10..].iter().all(|s| !s), "the line ended: {out:?}");
    assert_eq!((out.refused, out.faults), (0, 0), "{out:?}");
    assert_eq!(out.rebased, 0, "a lowering isn't a roll-back below a standing T: {out:?}");
    assert!(out.lowered >= 2, "both pushes below the floor started lines that went onto a copy's state: {out:?}");
    assert!(out.held >= 20, "holds through the run were checked against the oracle: {out:?}");
    assert!(out.tail + 600 + 2 * K >= control.tail, "the tail keeps up: {out:?}, control {control:?}");
    assert!(out.agreed + 600 + 2 * K >= control.agreed, "the agreed state keeps up: {out:?}, control {control:?}");
}

/// What [`defer_rule`] saw.
#[derive(Debug, Default)]
struct DeferRule {
    deferred: u64,
    swaps: u64,
    /// Whether a swap's line stood at the end, and grid roots checked equal to the in-order history's.
    standing: bool,
    roots: u64,
    /// The swap cost rule (a) read at the end.
    swap_cost: Option<Duration>,
}

/// (The release swap loop, rule (a); s1runs fz-natural3-20261218T150728Z: 944 of the laptop's 2,400 late changes
/// deferred over the budget, each ending in a 20-40 ms swap) Every push arrives 6 frames late, against a 5 ms restore
/// and 1 ms a frame (11 ms predicted) and an 8 ms budget: each is over the budget. `swap` fixes what a swap costs
/// here; `deep`: one push at about frame 1,000 arrives 30 frames late (35 ms predicted), still above the floor.
fn defer_rule(swap: Option<Duration>, deep: bool) -> DeferRule {
    const END: u64 = 2_000;
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
    let (live, mut s, _) = small_pit(END + 1_064, 600, 36_000, Some(0), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(15);
    let (mut oracle, mut all, _) = small_pit(END + 1_064, 600, 36_000, None, None);
    let stamps: Vec<u64> = s.entries.keys().map(|f| f.0).filter(|f| *f > 200 && *f < END).collect();
    let deep_at = *stamps.iter().find(|f| **f >= 1_000).expect("a push");
    let mut arrive: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for f in stamps {
        let by = if deep && f == deep_at { 30 } else { 6 };
        arrive.entry(f + by).or_default().extend(s.entries.remove(&Frame(f)).expect("a push"));
    }
    let (mut height, mut present) = (0, 0);
    let step = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: u64, height: &mut u64| {
        s.horizon = Some(Frame(present.saturating_sub(HORIZON)));
        live.advance(Frame(present), s);
        if present.is_multiple_of(K) && present >= 30 + K {
            *height += 1;
            let _ = live.root_of_cut(&cut_at(s, *height, (present - 30) / K * K), s);
        }
    };
    while present < 200 {
        present += 1;
        step(&mut live, &mut s, present, &mut height);
    }
    live.fix_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    if let Some(swap) = swap {
        live.fix_swap_cost(swap);
    }
    live.set_inline_budget(Some(Duration::from_millis(8)));
    while present < END + 120 {
        present += 1;
        for e in arrive.remove(&present).unwrap_or_default() {
            s.add(e);
        }
        step(&mut live, &mut s, present, &mut height);
    }
    assert!(arrive.is_empty(), "every push arrived");
    let mut out = DeferRule {
        deferred: live.reruns().deferred,
        swaps: live.reruns().swaps,
        standing: live.rerun_status().replaced.is_some(),
        swap_cost: live.swap_cost(),
        ..DeferRule::default()
    };
    oracle.advance(Frame(present), &mut all);
    for g in (live.floor_frame().0..present).filter(|g| g.is_multiple_of(K)).map(Frame) {
        if let Some(root) = live.grid_root(g) {
            assert_eq!(Some(root), oracle.grid_root(g), "the live root at {g:?}: {out:?}");
            out.roots += 1;
        }
    }
    assert!(out.roots >= 4, "live roots compared: {out:?}");
    println!("DEFERRULE {swap:?} {deep} {out:?}");
    out
}

/// Rule (a): with a swap costing 20 ms here, a 6-frame change over the 8 ms budget (11 ms predicted) rolls back inline:
/// no deferral, no swap, no line. Red on b44cf0237 (the budget alone decides): every push defers and swaps.
#[test]
fn a_shallow_change_over_the_budget_rolls_back_inline_when_a_swap_costs_more() {
    let out = defer_rule(Some(Duration::from_millis(20)), false);
    assert_eq!((out.deferred, out.swaps, out.standing), (0, 0, false), "{out:?}");
}

/// Rule (a): a change deep enough to cost more inline than a swap (35 ms against 20) still defers, and swaps; the
/// shallow ones around it stay inline.
#[test]
fn a_deep_change_over_the_budget_still_defers_when_inline_costs_more_than_a_swap() {
    let out = defer_rule(Some(Duration::from_millis(20)), true);
    assert!(out.deferred >= 1 && out.swaps >= 1, "the deep push deferred and swapped: {out:?}");
    assert!(out.deferred <= 2, "the shallow pushes around it stayed inline: {out:?}");
}

/// Rule (a), the warm-up: with no swap measured and none fixed, the budget alone decides, so the first over-budget
/// change defers and its swap is measured. In this small pit a swap (install plus its catch-up at 1 ms a frame) costs
/// less than the 11 ms inline prediction, so deferrals go on: the rule follows what a swap costs on the machine.
#[test]
fn before_a_swap_is_measured_the_budget_alone_decides() {
    let out = defer_rule(None, false);
    assert!(out.deferred >= 1 && out.swaps >= 1, "the first over-budget push deferred: {out:?}");
    assert!(out.swap_cost.is_some(), "its swap was measured, and the rule reads it: {out:?}");
}

/// (@engine-architect's proof row for rule (a) on the lowering; @coordinator-opus's ruling) A standing T, and a swap
/// costing less than a lowering's rebuild and re-step: swaps park within 4 frames of the present, and every push arrives
/// 10 to 15 frames late, so after a swap many land a few frames below its T, for 10 s after one push below the floor
/// started the line. With the session's 8 ms budget, a 5 ms restore and 1 ms a frame (10-15 frames: 15-20 ms), and a
/// 20 ms swap, the pushes above T roll back inline (rule (a)), and those below it are either lowered or re-run. At the
/// end the live roots from the floor up are the in-order history's (@fable-reviewer). Swaps per 60 frames after the trigger, whether a line stood in each, and the
/// lowerings refused for their cost.
fn below_t_stream() -> (Vec<u64>, Vec<bool>, u64, u64) {
    const END: u64 = 1_800;
    PIT_ON_LOOP_CAP.with(|c| c.set(Some(60)));
    let (live, mut s, _) = small_pit(END + 1_064, 600, 36_000, Some(0), None);
    PIT_ON_LOOP_CAP.with(|c| c.set(None));
    let mut live = live.with_reruns().with_swaps(4);
    let (mut oracle, mut all, _) = small_pit(END + 1_064, 600, 36_000, None, None);
    let stamps: Vec<u64> = s.entries.keys().map(|f| f.0).filter(|f| *f > 200 && *f < END).collect();
    let trigger = *stamps.iter().find(|f| **f >= 1_000).expect("a push at the trigger");
    let late = |f: u64| 10 + (f.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) % 6;
    let mut arrive: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for f in stamps {
        let by = if f == trigger { 90 } else { late(f) };
        arrive.entry(f + by).or_default().extend(s.entries.remove(&Frame(f)).expect("a push"));
    }
    let (mut height, mut present) = (0, 0);
    let step = |live: &mut ReplicaImpl<PeWorld>, s: &mut Source, present: u64, height: &mut u64| {
        s.horizon = Some(Frame(present.saturating_sub(HORIZON)));
        live.advance(Frame(present), s);
        if present.is_multiple_of(K) && present >= 30 + K {
            *height += 1;
            let _ = live.root_of_cut(&cut_at(s, *height, (present - 30) / K * K), s);
        }
    };
    while present < 200 {
        present += 1;
        step(&mut live, &mut s, present, &mut height);
    }
    live.fix_resim_costs(Duration::from_millis(5), Duration::from_millis(1));
    live.fix_swap_cost(Duration::from_millis(20));
    live.set_inline_budget(Some(Duration::from_millis(8)));
    let arrived = trigger + 90;
    let (mut swaps, mut standing, mut per, mut stood) = (0, false, Vec::new(), Vec::new());
    while present < END + 120 {
        present += 1;
        for e in arrive.remove(&present).unwrap_or_default() {
            s.add(e);
        }
        step(&mut live, &mut s, present, &mut height);
        if present == arrived {
            swaps = live.reruns().swaps;
        }
        if present > arrived {
            standing |= live.rerun_status().replaced.is_some();
            if (present - arrived).is_multiple_of(60) {
                let now = live.reruns().swaps;
                per.push(now - swaps);
                stood.push(standing);
                (swaps, standing) = (now, false);
            }
        }
    }
    assert!(arrive.is_empty(), "every push arrived");
    oracle.advance(Frame(present), &mut all);
    let mut roots = 0;
    for g in (live.floor_frame().0..present).filter(|g| g.is_multiple_of(K)).map(Frame) {
        if let Some(root) = live.grid_root(g) {
            assert_eq!(Some(root), oracle.grid_root(g), "the live root at {g:?}");
            roots += 1;
        }
    }
    assert!(roots >= 4, "live roots compared: {roots}");
    assert_eq!(live.faults(), 0);
    let c = live.reruns();
    println!(
        "BELOWT swaps/60 {per:?} stood {stood:?} lowered {} over_swap {} deferred {}",
        c.lowered, c.lowered_over_swap, c.deferred
    );
    (per, stood, c.lowered, c.lowered_over_swap)
}

/// The proof: after the push below the floor, the line ends and the swaps stop within 2 s (120 frames), and stay
/// stopped for the rest of the 10 s stream of pushes 6 to 14 frames late.
#[test]
fn a_stream_of_late_pushes_below_a_standing_t_ends_its_line_within_two_seconds() {
    let (per, stood, _, _) = below_t_stream();
    assert!(per.len() >= 10, "{per:?}");
    assert_eq!(per[2..].iter().sum::<u64>(), 0, "the swaps stopped within 2 s: {per:?}");
    assert!(stood[2..].iter().all(|s| !s), "the line ended within 2 s: {stood:?}");
}

/// Every roll-back fits the budget.
#[test]
fn a_line_one_late_push_starts_ends_and_its_swaps_stop() {
    a_line_one_late_push_starts_ends(None);
}

/// The inline budget set (a 5 ms restore and 1 ms a frame: 70 ms fits a roll-back of about 65 frames, so every late push
/// rolls back inline in the control, but not one from below the floor; @engine-architect's point 2): the roll-back that
/// ends the line must not be deferred into a swap that starts it again.
#[test]
fn a_line_one_late_push_starts_ends_under_the_inline_budget() {
    a_line_one_late_push_starts_ends(Some(Duration::from_millis(70)));
}

// ---- A world that goes on without what nobody can give (`Replica::start_over`) ----

/// (Seen in v0.3.0's sessions) A player came in while another was cut off, at 96. At `CAME` they hear of what that one did:
/// two actions from below their world's start, and two from above it, whose re-run is lost. Then nobody is left who has the
/// world those belong in. The world refuses itself to everybody; started over, it is served, with heads that name all four.
///
/// It is the world it was: at every frame the one of a twin who never heard of any of it. Whoever starts from it has the
/// same, also after an action that comes late and is re-run on both. Red with only the heads raised, the states before kept:
/// the re-run finds no state to start from.
#[test]
fn a_world_started_over_is_served_and_steps_as_if_it_had_never_heard_of_what_it_lacks() {
    let to = 1_600;
    let pit = || path_pit(to, &|_| Vec::new());
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    donor.advance(Frame(160), &mut d);
    let c = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &c);
    let (e, root) = (import.cut.at.frame, import.target_root);
    let ((mut live, mut s), (mut twin, mut t)) = (pit(), pit());
    for (r, s) in [(&mut live, &mut s), (&mut twin, &mut t)] {
        (s.by_chain, s.lists_past) = (true, true);
        r.advance(Frame(160), s);
        assert_eq!(r.import_signed(e, root, import.clone(), s), Ok(root), "the import");
        sign_through(r, s, e.0 + 2, CAME, None);
    }
    assert_eq!(live.start_over(&s).map_err(|e| e.later), Err(false), "it lacks nothing");
    let gone = side_chain(&s, &[60, 84, 132, 138], &[66, 72, 78, 84]);
    let faults = live.faults();
    s.missing = Some(Frame(140));
    gone[..2].iter().for_each(|e| s.add(e.clone()));
    live.advance(Frame(CAME + 2), &mut s);
    gone[2..].iter().for_each(|e| s.add(e.clone()));
    live.advance(Frame(CAME + 4), &mut s);
    let mut f = CAME + 4;
    let status = |r: &ReplicaImpl<PeWorld>| pe_seams::Replica::rerun_status(r);
    while status(&live).lost.is_none() {
        f += 2;
        live.advance(Frame(f), &mut s);
        assert!(f < CAME + 200, "the re-run is lost: {:?}", status(&live));
    }
    s.missing = None;
    // The lost re-run counts as one. Starting over and playing on from there add none.
    assert_eq!(live.faults(), faults + 1);
    let ask = |r: &mut ReplicaImpl<PeWorld>, s: &Source, f: u64| r.hold_within(Frame(f), Some(Frame(CAME)), s);
    assert!(matches!(ask(&mut live, &s, f), pe_seams::HoldAt::Lacking { .. }), "refused");
    // An ordinary late action from below the newest cut's state that hasn't gone in yet isn't let go of: it goes in first.
    let push = s.entries[&Frame(90)][0].entry.payload.clone();
    let late = |n, at| EntryBuilder::on_chain(&keys(), 2, LINE, n).next(Class::Input, Frame(at), push.clone());
    let cut = live.ring_frames().into_iter().rev().find(|k| k.0.is_multiple_of(K)).expect("a cut's state");
    let near = late(1, cut.0 - 2);
    s.add(near.clone());
    assert_eq!(live.start_over(&s).map_err(|e| e.later), Err(true), "a late action waits");
    t.add(near.clone());
    // It goes in, and then a cut lies above it.
    for step in [4, K] {
        f += step;
        live.advance(Frame(f), &mut s);
    }
    // The newest state it keeps lies between two cuts, so it has to go by an older one.
    let newest = |r: &ReplicaImpl<PeWorld>| r.ring_frames().last().expect("kept").0;
    for _ in 0..K {
        if newest(&live).is_multiple_of(K) {
            f += 1;
            live.advance(Frame(f), &mut s);
        }
    }
    assert!(!newest(&live).is_multiple_of(K), "the states kept: {:?}", live.ring_frames());
    let over = live.start_over(&s).expect("nothing is left to wait for");
    let last = gone.last().expect("four");
    let head = ChainHead { chain: last.entry.chain, author: last.entry.author, seq: 4, entry: last.id() };
    assert_eq!(over.without, [(0, head)]);
    assert!(over.heads.contains(&head) && over.frame > Frame(CAME) && over.frame <= Frame(f), "{over:?}");
    assert!(over.frame.0.is_multiple_of(K), "a cut's state, with a cut's body rows: {over:?}");
    assert!(over.heads.iter().any(|h| h.entry == near.id()), "the late action is in");
    assert_eq!((status(&live).lost, status(&live).lacked_from), (None, None));
    // Somebody comes in, and all three play on.
    let from = over.frame.0 + 4 * K;
    live.advance(Frame(from + K), &mut s);
    let cut = Cut { at: CutRef { line: LINE, height: 1, frame: Frame(from) }, heads: over.heads.clone() };
    let given = full_import(&mut live, &mut s, &cut);
    assert!(given.cut.at.frame >= over.frame && given.cut.heads.contains(&head), "{:?}", given.cut);
    let (mut new, mut n) = pit();
    (n.by_chain, n.lists_past) = (true, true);
    gone.iter().chain([&near]).for_each(|e| n.add(e.clone()));
    n.changed = None;
    let (e, root) = (given.cut.at.frame, given.target_root);
    assert_eq!(new.import_signed(e, root, given, &n), Ok(root), "the newcomer's import");
    // The action from just after the newcomer's start comes when all three have long passed it.
    let (came, end) = (e.0 + 100, e.0 + 300);
    let action = late(2, e.0 + 6);
    let mut roots = Vec::new();
    for (r, s) in [(&mut live, &mut s), (&mut twin, &mut t), (&mut new, &mut n)] {
        let started = r.reruns().started;
        let from = r.frame().0 + 2;
        sign_through(r, s, from, came, None);
        s.add(action.clone());
        let mut seen = BTreeMap::new();
        for f in (came + 2..=end).step_by(2) {
            r.advance(Frame(f), s);
            if f > came + 100 && f.is_multiple_of(K) {
                seen.insert(f, r.grid_root(Frame(f - K)));
            }
        }
        assert!(r.reruns().started > started && r.reruns().swaps > 0, "re-run: {:?}", r.reruns());
        assert_eq!((status(r).lost, status(r).lacked_from), (None, None));
        assert!(seen.len() > 10 && seen.values().all(Option::is_some), "{seen:?}");
        roots.push(seen);
    }
    assert_eq!(roots[0], roots[1], "as its twin's, who never heard of them");
    assert_eq!(roots[0], roots[2], "as the newcomer's");
    assert_eq!((live.faults(), new.faults()), (faults + 1, 0));
}

/// What a world lacks is mostly from before its own start, and its source keeps nothing of the frames there, as pe-agree's: it
/// names the last action by its place in the chain. (Seen in the whole game: such a world never went on.) Red with that
/// action read at its frame.
#[test]
fn a_world_started_over_names_what_it_lacks_from_before_its_own_start() {
    let to = 1_600;
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    donor.advance(Frame(160), &mut d);
    let cut = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &cut);
    let (e, root) = (import.cut.at.frame, import.target_root);
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    (s.by_chain, s.lists_past) = (true, true);
    live.advance(Frame(160), &mut s);
    assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
    sign_through(&mut live, &mut s, e.0 + 2, CAME, None);
    s.gone = e;
    let gone = side_chain(&s, &[60, 84], &[66, 72]);
    gone.iter().for_each(|e| s.add(e.clone()));
    live.advance(Frame(CAME + 2), &mut s);
    assert_eq!(pe_seams::Replica::rerun_status(&live).lacked_from, Some(Frame(60)));
    let over = live.start_over(&s).expect("nobody can give them any more");
    let last = &gone[1];
    let head = ChainHead { chain: last.entry.chain, author: last.entry.author, seq: 2, entry: last.id() };
    assert_eq!(over.without, [(0, head)]);
    assert!(over.heads.contains(&head) && over.frame > e, "{over:?}");
    assert_eq!(pe_seams::Replica::rerun_status(&live).lacked_from, None);
}

/// While a re-run is under way that may still bring in some of what it lacks, a world isn't started over, and the driver is told
/// to try again. Then it is, and names what the re-run brought in.
#[test]
fn a_world_is_not_started_over_while_a_re_run_may_still_bring_some_in() {
    let to = 1_600;
    let (mut donor, mut d, _) = small_pit_signing(to, 16, 10_000, None, None, K);
    donor.advance(Frame(160), &mut d);
    let cut = cut_at(&d, 900, 96);
    let import = full_import(&mut donor, &mut d, &cut);
    let (e, root) = (import.cut.at.frame, import.target_root);
    let (mut live, mut s) = path_pit(to, &|_| Vec::new());
    (s.by_chain, s.lists_past) = (true, true);
    live.advance(Frame(160), &mut s);
    assert_eq!(live.import_signed(e, root, import, &s), Ok(root), "the import");
    sign_through(&mut live, &mut s, e.0 + 2, CAME, None);
    let gone = side_chain(&s, &[60, 84, 132, 138], &[66, 72, 78, 84]);
    gone[..2].iter().for_each(|e| s.add(e.clone()));
    live.advance(Frame(CAME + 2), &mut s);
    gone[2..].iter().for_each(|e| s.add(e.clone()));
    let mut waited = 0;
    let mut f = CAME + 2;
    let over = loop {
        f += 2;
        live.advance(Frame(f), &mut s);
        let job = pe_seams::Replica::rerun_status(&live).job.is_some();
        match live.start_over(&s) {
            Ok(over) => break over,
            Err(e) => assert!(e.later, "{e:?}"),
        }
        waited += u32::from(job);
        assert!(f < CAME + 400, "the re-run ends");
    };
    assert!(waited > 0 && live.reruns().swaps == 1, "a re-run was waited for: {waited}, {:?}", live.reruns());
    assert!(over.heads.iter().any(|h| h.chain == gone[3].entry.chain && h.seq == 4), "{over:?}");
    assert_eq!(pe_seams::Replica::rerun_status(&live).lacked_from, None);
}

/// Only a world that came from another player's is started over. One that has stepped the domain's whole history has nobody
/// else's part missing below it: a lost re-run there is brought in by its own states.
#[test]
fn a_world_with_its_whole_history_is_not_started_over() {
    let (mut live, mut s) = path_pit(1_000, &|_| Vec::new());
    s.lists_past = true;
    sign_through(&mut live, &mut s, 2, CAME, None);
    s.missing = Some(Frame(140));
    side_chain(&s, &[132], &[66]).into_iter().for_each(|e| s.add(e));
    let mut f = CAME;
    while pe_seams::Replica::rerun_status(&live).lost.is_none() {
        f += 2;
        live.advance(Frame(f), &mut s);
        assert!(f < CAME + 200, "the re-run is lost");
    }
    assert_eq!(live.start_over(&s).map_err(|e| e.later), Err(false));
}
