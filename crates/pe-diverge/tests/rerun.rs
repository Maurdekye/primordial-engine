//! v0.1.3 part (1), the design note's 3.1 (row C): while a late entry's re-run job runs, a member's votes wait for
//! its copy, and pe-diverge counts nothing against it: no divergence, damage, root split, bundle or stop-rule count,
//! and its `Cv` advances again once the copy roots the cuts. At `n = 3` the others finalise without it; at `n = 2`
//! finality waits for both copies and resumes after the swaps. Real replicas (pe-replica over a pushed 24-ball pit)
//! with re-runs and swaps on, and a stand-in for agreement that finalises a cut once a quorum of members roots it
//! alike, trying the oldest proposed cut each frame, as pe-agree retries a vote.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::{Action, Config, Diverge};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, FinalCut, Frame, FrameClock, Hash, HostTime, LineId,
    MemberKey, ObjectId, Pos, Replica, RootError, Signature, SignedEntry,
};
use pe_world::components::{Body, body_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
/// The late author's chain: its entries stamped from `HELD_FROM` arrive together at `ARRIVES`.
const LATE_CHAIN: usize = 1;
const HELD_FROM: u64 = 60;
const ARRIVES: u64 = 200;
const END: u64 = 560;

fn keys() -> TestKeys {
    TestKeys::new(9, 4)
}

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
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(0))
    }
}

fn world() -> World {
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
    m1_session(&session, BlobStore::default()).expect("the pit")
}

/// Every 6 frames one of four authors, in turn, pushes a ball: (on time, the late chain's held entries).
fn pushes(world: &World) -> (Vec<SignedEntry>, Vec<SignedEntry>) {
    let balls: Vec<ObjectId> =
        world.store().iter::<Body>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let keys = keys();
    let mut builders: Vec<EntryBuilder> = (0..4).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let (mut on_time, mut held) = (Vec::new(), Vec::new());
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for (n, f) in (6..END + 16).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        let e = builders[n % 4].next(Class::Input, Frame(f), Bytes::from(input.encode()));
        if n % 4 == LATE_CHAIN && (HELD_FROM..ARRIVES).contains(&f) {
            held.push(e);
        } else {
            on_time.push(e);
        }
    }
    (on_time, held)
}

/// The cut at `frame`: every delivered entry stamped below it (each chain a prefix: the late chain's held entries are
/// all undelivered until they all arrive).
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

/// A job whose copy steps at most 2 frames an advance (2x real time here), so this member's copy roots later cuts
/// after the others' copies do.
struct Slow(Box<dyn pe_replica::rerun::Job>);

fn slow(job: Box<dyn pe_replica::rerun::Job>) -> Box<dyn pe_replica::rerun::Job> {
    Box::new(Slow(job))
}

impl pe_replica::rerun::Job for Slow {
    fn feed(
        &mut self,
        frame: Frame,
        set: Vec<SignedEntry>,
        present: Frame,
    ) -> Result<pe_replica::rerun::Fed, pe_replica::offloop::OffLoopError> {
        self.0.feed(frame, set, present)
    }
    fn set_present(&mut self, present: Frame) {
        self.0.set_present(present);
    }
    fn set_hold(&mut self, hold: Option<Frame>) {
        self.0.set_hold(hold);
    }
    fn want(&mut self, cut: CutRef, set: pe_replica::vector::Vector) {
        self.0.want(cut, set);
    }
    fn take_roots(&mut self) -> Vec<(CutRef, Hash)> {
        self.0.take_roots()
    }
    fn step(&mut self, budget: u64) -> Result<pe_replica::rerun::Report, pe_replica::offloop::OffLoopError> {
        self.0.step(budget.min(2))
    }
    fn frame(&self) -> Frame {
        self.0.frame()
    }
    fn vector(&self) -> pe_replica::vector::Vector {
        self.0.vector()
    }
    fn root(&self) -> Option<(Frame, Hash)> {
        self.0.root()
    }
    fn counts(&self) -> (u64, u64, u64) {
        self.0.counts()
    }
    fn take_missed(&mut self) -> Option<Frame> {
        self.0.take_missed()
    }
    fn set_swap_within(&mut self, within: Option<u64>) {
        self.0.set_swap_within(within);
    }
    fn set_swap_floor(&mut self, floor: Frame) {
        self.0.set_swap_floor(floor);
    }
    fn take_swap(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.0.take_swap()
    }
    fn parked_swap(&self) -> Option<Frame> {
        self.0.parked_swap()
    }
    fn take_swap_at_or_below(&mut self, max: Frame) -> Option<Box<dyn std::any::Any + Send>> {
        self.0.take_swap_at_or_below(max)
    }
    fn pin(&mut self, pin: Option<Frame>) {
        self.0.pin(pin);
    }
}

struct Peer {
    key: MemberKey,
    d: Diverge,
    r: ReplicaImpl<PeWorld>,
    s: Source,
    actions: Vec<Action>,
    events: usize,
    /// Frames this member's finalize answered `NotReady`.
    not_ready: u64,
}

/// What the run saw: each member, and the newest final cut's frame at each frame.
struct Run {
    peers: Vec<Peer>,
    final_at: Vec<(u64, u64)>,
}

fn run(n: usize, slow_member: Option<usize>) -> Run {
    let world = world();
    let (on_time, held) = pushes(&world);
    let mut source = Source::default();
    on_time.into_iter().for_each(|e| source.add(e));
    let keys = keys();
    let mut peers: Vec<Peer> = (0..n)
        .map(|i| {
            let mut config =
                ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
            config.cut_every = K;
            let r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config).expect("a replica");
            let r = r.with_reruns().with_swaps(15);
            let r = if slow_member == Some(i) { r.with_job_wrapper(slow) } else { r };
            let key = keys.key(i);
            Peer {
                key,
                d: Diverge::new(key, Config::default()),
                r,
                s: source.clone(),
                actions: Vec::new(),
                events: 0,
                not_ready: 0,
            }
        })
        .collect();
    let q = pe_seams::quorum(n);
    let mut proposed: VecDeque<Cut> = VecDeque::new();
    let (mut height, mut final_frame, mut final_at) = (0, 0, Vec::new());
    for f in 1..=END + 300 {
        if f == ARRIVES {
            for p in &mut peers {
                held.iter().cloned().for_each(|e| p.s.add(e));
            }
        }
        let now = CLOCK.host_time_of(Frame(f));
        for p in &mut peers {
            p.r.advance(Frame(f), &mut p.s);
        }
        // A cut every K frames to END, fixed once proposed, each with what was delivered then.
        if f.is_multiple_of(K) && f <= END {
            height += 1;
            proposed.push_back(cut_at(&peers[0].s, height, f));
        }
        // The oldest proposed cut is final once a quorum roots it alike; until then it is asked again each frame.
        while let Some(cut) = proposed.front().cloned() {
            let mut groups: BTreeMap<Hash, Vec<MemberKey>> = BTreeMap::new();
            for p in &mut peers {
                match p.r.root_at_cut(&cut, &mut p.s) {
                    Ok(r) => groups.entry(r).or_default().push(p.key),
                    Err(RootError::Pending) => {}
                    Err(e) => panic!("{:?} at {cut:?}: {e:?}", p.key),
                }
            }
            let Some((root, voters)) = groups.into_iter().find(|(_, v)| v.len() >= q) else { break };
            proposed.pop_front();
            let fc = FinalCut { cut, root, voters: voters.iter().map(|k| (*k, Signature([0; 64]))).collect() };
            final_frame = fc.cut.at.frame.0;
            for p in &mut peers {
                let fin = p.r.finalize(&fc, &mut p.s);
                p.not_ready += u64::from(fin == pe_seams::Finalized::NotReady);
                p.d.on_final(&fc, fin, &mut p.r, &mut p.s, now, &CLOCK);
            }
        }
        final_at.push((f, final_frame));
        for p in &mut peers {
            let out = p.d.tick(now, &CLOCK, &mut p.r, &mut p.s);
            assert!(out.is_empty(), "{:?} sent repair traffic: no repair runs", p.key);
            p.events += p.d.events().len();
            p.actions.extend(p.d.actions());
        }
    }
    Run { peers, final_at }
}

/// Nothing counted against a member whose votes wait for its job, and its `Cv` reaches the newest final cut.
fn assert_quiet(run: &Run) {
    let last = run.final_at.last().expect("ran").1;
    for p in &run.peers {
        let c = p.d.counters();
        assert_eq!(
            (c.diverged, c.damaged, c.root_splits, c.repeated_divergence, c.rung_failures, c.repairs_stuck),
            (0, 0, 0, 0, 0, 0),
            "{:?}: {c:?}",
            p.key
        );
        assert_eq!((p.events, p.actions.len()), (0, 0), "{:?}: no event, bundle or action", p.key);
        let counts = p.r.reruns();
        assert!(counts.swaps >= 1 && counts.failed == 0 && counts.install_failed == 0, "{:?}: {counts:?}", p.key);
        let cv = p.d.verified_cut().map(|(c, _)| c.frame.0);
        assert_eq!(cv, Some(last), "{:?}: Cv at the newest final cut", p.key);
    }
    let roots: Vec<Hash> = run.peers.iter().map(|p| p.r.world().world().root()).collect();
    assert!(roots.iter().all(|r| *r == roots[0]), "the members end alike");
}

/// n = 3, one member's copy slower: the other two finalise the late cuts without it (its finalize answers NotReady
/// meanwhile), and nothing is counted against it.
#[test]
fn a_member_whose_votes_wait_on_its_re_run_is_never_counted_at_three() {
    let run = run(3, Some(2));
    assert_quiet(&run);
    assert!(run.peers[2].not_ready > 0, "the slow member's finalize waited for its copy at least once");
    assert!(run.peers[0].not_ready <= run.peers[2].not_ready);
}

/// n = 2: every cut needs both votes, so finality waits for both copies, and resumes once they root the cuts.
#[test]
fn finality_waits_for_both_copies_and_resumes_at_two() {
    let run = run(2, Some(1));
    assert_quiet(&run);
    // It stalled while the copies ran, and caught up to the last proposed cut.
    let at_arrival = run.final_at.iter().find(|(f, _)| *f == ARRIVES).expect("ran").1;
    let stalled = run.final_at.iter().filter(|(f, fin)| *f > ARRIVES && *fin == at_arrival).count();
    eprintln!("MEASURED n=2: final frame {at_arrival} at the arrival, unmoved for {stalled} frames after it");
    assert_eq!(run.final_at.last().expect("ran").1, END / K * K);
}
