//! v0.1.3 part (1), row B: the joiner's refresh (divergence.md 4.5b; the design note's 4). A member joins at a final
//! cut `E`; one author's entries stamped below `E` reach everyone only afterwards, so the joiner's imported state lacks
//! them. That is no divergence. At `n = 3` the cuts that hold them go final without the joiner, which imports at one
//! against its agreed root. At `n = 2` none goes final without it, so it asks the other member for its own root at
//! the cut and imports against that on trust (counted, and named in its bundles). Either way: no divergence, damage,
//! root split, bundle or stop-rule count, and the members end alike. Real replicas (pe-replica over a pushed 24-ball
//! pit) with re-runs and swaps on, and a stand-in for agreement that finalises the oldest proposed cut once a quorum
//! of members roots it alike.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::{Action, Config, Diverge, Join};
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
/// The late author's chain: its entries stamped in `HELD_FROM..ARRIVES` reach everyone together at `ARRIVES`.
const LATE_CHAIN: usize = 1;
const HELD_FROM: u64 = 40;
const ARRIVES: u64 = 120;
/// The joiner joins at the first final cut at or past this frame.
const JOIN_AT: u64 = 64;
const END: u64 = 360;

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

/// The cut at `frame`: every delivered entry stamped below it (each chain a prefix).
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

struct Peer {
    key: MemberKey,
    d: Diverge,
    r: ReplicaImpl<PeWorld>,
    s: Source,
    actions: Vec<Action>,
    events: usize,
    notes: Vec<String>,
    /// In the session (a voter): the honest members from the start, the joiner once joined.
    member: bool,
    /// Silent from the join on: a member still (the quorum counts it), but it neither steps, votes nor answers.
    silent: bool,
}

/// A job whose copy steps at most 2 frames an advance: the donor's copy passes the asked cut well before its swap.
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

/// How a run goes: `honest` members from frame 0, one of them silent from the join on, and the first's re-run copy
/// slowed.
#[derive(Clone, Copy, Default)]
struct Opts {
    honest: usize,
    silent: Option<usize>,
    slow_donor: bool,
    /// Frames before a stuck cut is proposed again ([`REPROPOSE`] if 0).
    repropose: u64,
}

/// A proposed cut not final this many frames later is proposed again, fresh at the present's grid frame, at the same
/// height: as pe-agree's view change does [I].
const REPROPOSE: u64 = 48;

struct Run {
    peers: Vec<Peer>,
    final_frame: u64,
}

/// `opts.honest` members from frame 0, and one joiner that joins at the first final cut at or past `JOIN_AT`.
fn run(opts: Opts) -> Run {
    let honest = opts.honest;
    let world = world();
    let (on_time, held) = pushes(&world);
    let mut source = Source::default();
    on_time.into_iter().for_each(|e| source.add(e));
    let keys = keys();
    let mut peers: Vec<Peer> = (0..=honest)
        .map(|i| {
            let mut config =
                ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
            config.cut_every = K;
            let r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config).expect("a replica");
            let r = r.with_reruns().with_swaps(15);
            let r = if opts.slow_donor && i == 0 { r.with_job_wrapper(slow) } else { r };
            let mut s = source.clone();
            // The joiner's agreement already holds the session's entries when it joins: none is a change.
            s.take_changed_from();
            Peer {
                key: keys.key(i),
                d: Diverge::new(keys.key(i), Config::default()),
                r,
                s,
                actions: Vec::new(),
                events: 0,
                notes: Vec::new(),
                member: i < honest,
                silent: false,
            }
        })
        .collect();
    let joiner = honest;
    let mut proposed: VecDeque<Cut> = VecDeque::new();
    let (mut height, mut final_frame, mut front_since) = (0, 0, 0);
    for f in 1..=END + 400 {
        let now = CLOCK.host_time_of(Frame(f));
        if f == ARRIVES {
            for p in &mut peers {
                held.iter().cloned().for_each(|e| p.s.add(e));
            }
        }
        let joined = matches!(peers[joiner].d.join_state(), Some(Join::Joined { .. }));
        if joined && !peers[joiner].member {
            peers[joiner].member = true;
            if let Some(i) = opts.silent {
                peers[i].silent = true;
            }
        }
        let members: Vec<MemberKey> = peers.iter().filter(|p| p.member).map(|p| p.key).collect();
        for p in &mut peers {
            p.d.set_members(&members);
            // A joiner steps only once joined (divergence.md 4.5).
            if p.member && !p.silent {
                p.r.advance(Frame(f), &mut p.s);
            }
        }
        if f.is_multiple_of(K) && f <= END {
            height += 1;
            proposed.push_back(cut_at(&peers[0].s, height, f));
        }
        // The oldest proposed cut, stuck for REPROPOSE frames, is proposed again fresh (and the later ones with it).
        if let Some(front) = proposed.front()
            && f >= front_since + if opts.repropose == 0 { REPROPOSE } else { opts.repropose }
            && f.is_multiple_of(K)
            && f > front.at.frame.0
        {
            height = front.at.height;
            proposed.clear();
            proposed.push_back(cut_at(&peers[0].s, height, f));
            front_since = f;
        }
        let q = pe_seams::quorum(members.len());
        while let Some(cut) = proposed.front().cloned() {
            let mut groups: BTreeMap<Hash, Vec<MemberKey>> = BTreeMap::new();
            for p in peers.iter_mut().filter(|p| p.member && !p.silent) {
                match p.r.root_at_cut(&cut, &mut p.s) {
                    Ok(r) => groups.entry(r).or_default().push(p.key),
                    Err(RootError::Pending) => {}
                    Err(e) => panic!("{:?} at {cut:?}: {e:?}", p.key),
                }
            }
            let Some((root, voters)) = groups.into_iter().find(|(_, v)| v.len() >= q) else { break };
            proposed.pop_front();
            front_since = f;
            let fc = FinalCut { cut, root, voters: voters.iter().map(|k| (*k, Signature([0; 64]))).collect() };
            final_frame = fc.cut.at.frame.0;
            for p in peers.iter_mut().filter(|p| p.member && !p.silent) {
                let fin = p.r.finalize(&fc, &mut p.s);
                p.d.on_final(&fc, fin, &mut p.r, &mut p.s, now, &CLOCK);
            }
            if final_frame >= JOIN_AT && peers[joiner].d.join_state().is_none() {
                let inviter = peers[0].key;
                let j = &mut peers[joiner];
                j.d.join(&fc, inviter, &mut j.r, now);
            }
        }
        deliver(&mut peers, now);
    }
    Run { peers, final_frame }
}

/// Each member's tick, and its repair-lane messages delivered until none is left.
fn deliver(peers: &mut [Peer], now: HostTime) {
    for _ in 0..64 {
        let mut batch = Vec::new();
        for p in peers.iter_mut().filter(|p| !p.silent) {
            for o in p.d.tick(now, &CLOCK, &mut p.r, &mut p.s) {
                batch.push((p.key, o));
            }
            p.events += p.d.events().len();
            p.notes.extend(p.d.notes());
            p.actions.extend(p.d.actions());
        }
        if batch.is_empty() {
            return;
        }
        for (from, o) in batch {
            let p = peers.iter_mut().find(|p| p.key == o.to).expect("a peer");
            if p.silent {
                continue;
            }
            let _ = p.d.receive(from, &o.bytes, &mut p.r, &mut p.s, now, &CLOCK);
        }
    }
}

fn assert_quiet_and_alike(run: &Run) {
    for p in &run.peers {
        let c = p.d.counters();
        assert_eq!(
            (c.diverged, c.damaged, c.root_splits, c.repeated_divergence, c.rung_failures, c.repairs_stuck),
            (0, 0, 0, 0, 0, 0),
            "{:?}: {c:?}",
            p.key
        );
        assert_eq!((c.bundles_written, c.refresh_failures, c.join_failures), (0, 0, 0), "{:?}: {c:?}", p.key);
        assert!(!p.actions.iter().any(|a| matches!(a, Action::WriteBundle(_))), "{:?}: no bundle", p.key);
        assert_eq!(p.r.faults(), 0, "{:?}: no protocol fault", p.key);
    }
    // Re-proposed cuts can end past END's grid frame; every live member's Cv is the last final cut.
    let last = END / K * K;
    assert!(run.final_frame >= last, "finality reached the last cut: {}", run.final_frame);
    let live: Vec<&Peer> = run.peers.iter().filter(|p| !p.silent).collect();
    let roots: Vec<Hash> = live.iter().map(|p| p.r.world().world().root()).collect();
    assert!(roots.iter().all(|r| *r == roots[0]), "the members end alike");
    let cvs: Vec<Option<u64>> = live.iter().map(|p| p.d.verified_cut().map(|(c, _)| c.frame.0)).collect();
    assert!(cvs.iter().all(|c| *c == Some(run.final_frame)), "every Cv at the last cut: {cvs:?}");
}

/// n = 3: the cuts holding the late entries go final without the joiner; it refreshes against their agreed root.
#[test]
fn a_joiner_refreshes_against_the_agreed_root_at_three() {
    let run = run(Opts { honest: 2, ..Opts::default() });
    assert_quiet_and_alike(&run);
    let c = run.peers[2].d.counters();
    assert!(c.refreshes >= 1 && c.refresh_trusted == 0, "{c:?}");
    assert!(run.peers[2].d.trusted_votes().is_empty());
}

/// n = 2: no such cut goes final without the joiner; it asks the other member for its root and imports on trust,
/// counted and named.
#[test]
fn a_joiner_refreshes_on_trust_from_the_other_member_at_two() {
    let run = run(Opts { honest: 1, ..Opts::default() });
    assert_quiet_and_alike(&run);
    let c = run.peers[1].d.counters();
    assert!(c.refreshes >= 1 && c.refresh_trusted >= 1, "{c:?}");
    let trusted = run.peers[1].d.trusted_votes();
    assert!(!trusted.is_empty() && trusted.iter().all(|(_, donor)| *donor == run.peers[0].key), "{trusted:?}");
    assert!(run.peers[1].notes.iter().any(|n| n.contains("imported on trust")), "{:?}", run.peers[1].notes);
}

/// @engine-architect's M1: the donor's root at the asked cut comes from its own re-run copy (the late entries are
/// below its floor too, and its copy is slowed), so it holds no state to serve and answers `NotYet` (counted). The
/// joiner asks again; the cut is proposed again fresh (pe-agree's view change [I]), and a root the donor holds is
/// served then.
#[test]
fn a_donor_whose_root_comes_from_its_copy_answers_not_yet_until_it_holds_one() {
    // Proposed again only after 150 frames: the joiner's asks (each t_peer, 60 frames) reach the donor while its root
    // at the stuck cut is its copy's, before the swap and after it (below the swap frame).
    let run = run(Opts { honest: 1, slow_donor: true, repropose: 150, ..Opts::default() });
    let (d, j) = (run.peers[0].d.counters(), run.peers[1].d.counters());
    eprintln!(
        "MEASURED copy case: donor unservable {} not-yet {}, joiner refreshes {} trusted {}, final {}",
        d.refresh_unservable, d.refresh_not_yet, j.refreshes, j.refresh_trusted, run.final_frame
    );
    assert_quiet_and_alike(&run);
    assert!(d.refresh_unservable >= 1, "the copy's root was asked for and not served: {d:?}");
    assert!(j.refresh_trusted >= 1, "{j:?}");
}

/// @engine-architect's M2: n = 3 with one member silent from the join on. The quorum (2) needs the joiner and the
/// other live member, so no cut holding the late entries goes final without the joiner. It asks for a root anyway,
/// rotating past the silent member, and refreshes on trust.
#[test]
fn a_joiner_refreshes_on_trust_at_three_with_a_member_silent() {
    let run = run(Opts { honest: 2, silent: Some(0), ..Opts::default() });
    assert_quiet_and_alike(&run);
    let c = run.peers[2].d.counters();
    assert!(c.refresh_trusted >= 1, "{c:?}");
    assert!(run.peers[2].d.trusted_votes().iter().all(|(_, donor)| *donor == run.peers[1].key));
}
