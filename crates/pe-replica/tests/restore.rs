//! S7 row 4b, piece 2: restore at an old final cut. First, the measurement its store's spacing comes from: what one
//! kept cut costs on the M1 ball pit (the canonical transfer, plus the world bytes it doesn't share with the previous
//! kept cut, since a world save is copy-on-write), and how long a copy takes to replay one spacing of final entries.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::offloop::{OffLoop, RestoreError};
use pe_replica::world::{WorldModel, apply_order};
use pe_replica::{KeptPolicy, PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, FinalCut, Finalized, Frame, Hash, HostTime, LineId, ObjectId,
    Pos, Replica, SignedEntry,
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
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

/// Every 6 frames (100 ms at 60 Hz) one member, in turn, pushes a ball picked by a fixed LCG: the pit kept in motion.
fn pushes(world: &World, to: u64) -> Source {
    let balls: Vec<ObjectId> =
        world.store().iter::<Body>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let keys = keys();
    let mut builders: Vec<EntryBuilder> = (0..4).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let mut s = Source::default();
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for (n, f) in (6..to).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        s.add(builders[n % 4].next(Class::Input, Frame(f), Bytes::from(input.encode())));
    }
    s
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
    let mut s = pushes(&world, to + 16);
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
    (live, s, roots)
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
