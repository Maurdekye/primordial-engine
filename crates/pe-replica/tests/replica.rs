//! ReplicaImpl over the mock world and the real pe-physics: the properties of replica.md 4.3 that need no hands or
//! logic yet, the budget, roots at cuts, finalize and rung 1.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::{MockClock, MockOp, MockWorld, encode};
use pe_replica::world::{BodyKind, ShapeRow};
use pe_replica::{Phase, ReplicaConfig, ReplicaImpl, WorldModel, apply_order};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutImport, CutRef, DomainId, EntryRef, EntrySource, FinalCut, Finalized, Frame, FrameClock,
    FrameView, GroupSel, Hash, Health, Hit, ImportError, LeafKey, LineId, ObjectId, Offset, Outcome, Pos, Replica,
    RootDrops, RootError, SignedEntry, SimRate, StepRecord, VoidReason,
};

/// Agreement's stand-in: entries by frame, in a fixed order (chain, then seq), whatever order they arrive in.
#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    /// Frames below this are trimmed (S3 v1.2's caps).
    kept: Frame,
    /// A frame at or above `kept` that answers `None` anyway: an S3 fault.
    withheld: Option<Frame>,
    /// What the replica last said it needs, `(cv, floor)`, each forward only.
    asked: Option<(Frame, Frame)>,
    /// S3's verdicts on the entries final cuts voided (S2 v1.5's `void_reason`).
    voided: BTreeMap<EntryRef, VoidReason>,
    /// S3's answer for any cut below its frame, when set (S3 v1.4's `entries_for_cut`), as a pipelining S3 gives it.
    for_cut: Option<BTreeMap<Frame, Vec<SignedEntry>>>,
    /// The history horizon it gives (v0.1.3 P2).
    horizon: Option<Frame>,
    /// While set, the next `entries_for_cut` read costs `slow_read` and clears it: pe-agree rebuilding a cut's entry
    /// set after an insert, on the tick's first read (C's walk floor, 2026-12-04).
    slow_next: std::cell::Cell<bool>,
    slow_read: Duration,
    /// What every `entries_for_cut` read costs (C's slice time cap): a frame of re-step far dearer than its cost says.
    slow_each: Duration,
    /// `entries_held` answers `None` (a source without S2 v1.28's read): the refresh's miss row.
    holds_nothing: bool,
    /// The entry log on disk (P2-8's spill), once [`Source::spill_below`] keeps one: the entries of the frames below
    /// `kept`, each frame from `spill_from` up answered (an empty one too), the ones below no more (the log shed them).
    /// `None`: no log, so a frame below `kept` is gone.
    spilled: BTreeMap<Frame, Vec<SignedEntry>>,
    spill_from: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }

    /// S3's cap moves everything below `frame` from memory to its entry log on disk.
    fn spill_below(&mut self, frame: Frame) {
        let kept = self.kept.max(frame);
        let rest = self.entries.split_off(&kept);
        self.spilled.extend(std::mem::replace(&mut self.entries, rest));
        self.kept = kept;
        self.spill_from.get_or_insert(Frame(0));
    }

    /// S3's cap trims everything below `frame`.
    fn trim_below(&mut self, frame: Frame) {
        let kept = self.kept.max(frame);
        self.kept = kept;
        self.entries.retain(|f, _| *f >= kept);
    }
}

impl EntrySource for Source {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        (frame >= self.kept && self.withheld != Some(frame))
            .then(|| self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        self.kept
    }
    fn keep_final_from(&mut self, cv: Frame, floor: Frame) {
        self.asked = Some(self.asked.map_or((cv, floor), |(c, f)| (c.max(cv), f.max(floor))));
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
    fn void_reason(&self, entry: &EntryRef) -> Option<VoidReason> {
        self.voided.get(entry).copied()
    }
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
    /// Per chain, the entries past `heads` and stamped below `below` (S2 v1.29): every entry it was given.
    fn entries_past(
        &self,
        heads: &[pe_seams::ChainHead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::ChainId, u64, Frame)>> {
        let past = |e: &&SignedEntry| {
            e.entry.stamp < below && heads.iter().find(|h| h.chain == e.entry.chain).is_none_or(|h| e.entry.seq > h.seq)
        };
        let mut v: Vec<_> =
            self.entries.values().flatten().filter(past).map(|e| (e.entry.chain, e.entry.seq, e.entry.stamp)).collect();
        v.sort();
        v.dedup();
        Some(v)
    }
    /// Below `kept`, what it still holds there (S2 v1.28): every entry it was given, as the joiner refresh's rows
    /// need (pe-agree's own read is row-tested in pe-agree).
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        (frame < self.kept && !self.holds_nothing).then(|| self.entries.get(&frame).cloned().unwrap_or_default())
    }
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        let logged = self.spill_from.is_some_and(|from| frame >= from);
        (frame < self.kept && logged).then(|| self.spilled.get(&frame).cloned().unwrap_or_default())
    }
    fn entries_for_cut(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        if self.slow_next.replace(false) {
            std::thread::sleep(self.slow_read);
        }
        if !self.slow_each.is_zero() {
            std::thread::sleep(self.slow_each);
        }
        let all = if frame < self.kept && self.spill_from.is_some() {
            let logged = self.spill_from.is_some_and(|from| frame >= from);
            logged.then(|| self.spilled.get(&frame).map_or(&[][..], Vec::as_slice))?
        } else {
            self.entries_at(frame)?
        };
        Some(match &self.for_cut {
            Some(answer) if frame < cut.at.frame => answer.get(&frame).cloned().unwrap_or_default(),
            _ if frame < cut.at.frame => {
                all.iter().filter(|e| cut.includes(&e.entry.chain, e.entry.seq)).cloned().collect()
            }
            _ => all.to_vec(),
        })
    }
}

const K: u64 = 8;

fn id(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn ball(n: u128, x: f64, y: f64) -> MockOp {
    MockOp::Spawn {
        id: id(n),
        kind: BodyKind::Dynamic,
        shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
        pos: [x, y, 0.0],
    }
}

/// The scene's entries: a ground, three balls that fall and touch, a push and a teleport, from two authors.
fn scene() -> Vec<SignedEntry> {
    let keys = TestKeys::new(7, 2);
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let edit = |ops: &[MockOp]| Bytes::from(encode(ops));
    let ground = MockOp::Spawn {
        id: id(1),
        kind: BodyKind::Static,
        shape: ShapeRow::Box { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half_extents: [10.0, 0.5, 10.0] },
        pos: [0.0, -0.5, 0.0],
    };
    vec![
        a.next(Class::Edit, Frame(0), edit(&[ground])),
        a.next(Class::Edit, Frame(2), edit(&[ball(10, 0.0, 1.0)])),
        b.next(Class::Edit, Frame(3), edit(&[ball(11, 0.3, 2.0)])),
        a.next(Class::Edit, Frame(9), edit(&[MockOp::Push { id: id(10), impulse: [0.4, 0.0, 0.0] }])),
        b.next(Class::Edit, Frame(14), edit(&[ball(12, -0.2, 3.0)])),
        b.next(Class::Edit, Frame(21), edit(&[MockOp::Teleport { id: id(11), pos: [1.0, 1.5, 0.5] }])),
        a.next(Class::Edit, Frame(27), edit(&[MockOp::Push { id: id(12), impulse: [0.0, 0.0, -0.3] }])),
    ]
}

fn replica() -> ReplicaImpl<MockWorld> {
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    ReplicaImpl::new(world, config).expect("a replica")
}

/// The cut at `frame`: per author, the last entry stamped below it.
fn cut(entries: &[SignedEntry], height: u64, frame: u64) -> Cut {
    let mut heads: BTreeMap<_, ChainHead> = BTreeMap::new();
    for e in entries.iter().filter(|e| e.entry.stamp.0 < frame) {
        let h = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    Cut { at: CutRef { line: LineId::origin(), height, frame: Frame(frame) }, heads: heads.into_values().collect() }
}

/// The live history's roots at every cut frame up to `to` (`grid_root`: a re-step's left to the keyframe, E3).
fn roots(r: &mut ReplicaImpl<MockWorld>, to: u64) -> Vec<(u64, Hash)> {
    (0..=to).step_by(K as usize).filter_map(|f| r.grid_root(Frame(f)).map(|h| (f, h))).collect()
}

/// A replica that had every entry from the start, run to `to`.
fn reference(to: u64) -> (ReplicaImpl<MockWorld>, Source) {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut r = replica();
    r.advance(Frame(to), &mut s);
    (r, s)
}

/// P1: equal entries give equal roots, and the scene moves (the roots change between cuts).
#[test]
fn equal_entries_give_equal_roots() {
    let (mut a, _) = reference(64);
    let (mut b, _) = reference(64);
    let ra = roots(&mut a, 64);
    assert_eq!(ra.len(), 9);
    assert_eq!(ra, roots(&mut b, 64));
    assert!(ra.windows(2).all(|w| w[0].1 != w[1].1), "every cut's root differs: {ra:?}");
    assert_eq!(a.faults(), 0);
    let ball = a.world().position(id(10)).expect("ball 10");
    assert!(ball[1] < 1.0 && ball[0] > 0.0, "ball 10 fell and was pushed: {ball:?}");
}

/// P2: entries that arrive late roll the replica back, and it reaches the same roots.
#[test]
fn late_entries_roll_back_to_the_same_roots() {
    let (mut a, _) = reference(64);
    let mut s = Source::default();
    let mut b = replica();
    let mut late = scene();
    let held_back = late.split_off(3); // the push at 9 and everything after it
    late.into_iter().for_each(|e| s.add(e));
    b.advance(Frame(40), &mut s);
    held_back.into_iter().rev().for_each(|e| s.add(e));
    let adv = b.advance(Frame(64), &mut s);
    // The newest keyframe the ring kept at or before frame 9, then everything from it to the old present again.
    let k = adv.rolled_back_to.expect("rolled back").0;
    assert!(k <= 9, "rolled back to {k}");
    // S2 v1.11: the frame that changed, beside the keyframe restored; no prediction ended.
    assert_eq!((adv.changed_from, adv.replay_from), (Some(Frame(9)), None), "{adv:?}");
    assert_eq!((adv.resimulated, adv.stepped), (40 - k, 24));
    assert!(adv.caught_up);
    assert_eq!(roots(&mut b, 64), roots(&mut a, 64));
}

/// S2 v1.1: the work split by the budget never changes what is computed.
#[test]
fn the_budget_never_changes_the_result() {
    let (mut a, _) = reference(64);
    let mut s = Source::default();
    let mut c = replica();
    c.set_budget(Duration::from_millis(1)); // below two frames: raised to two
    let mut late = scene();
    let held_back = late.split_off(3);
    late.into_iter().for_each(|e| s.add(e));
    let mut calls = 0;
    for present in 1..=40 {
        c.advance(Frame(present), &mut s);
        calls += 1;
    }
    held_back.into_iter().for_each(|e| s.add(e));
    let mut adv = c.advance(Frame(41), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|k| k <= Frame(9)));
    assert!(!adv.caught_up, "two frames of a re-simulation of more than 30");
    let mut present = 41;
    while !adv.caught_up {
        present = (present + 1).min(64);
        adv = c.advance(Frame(present), &mut s);
        calls += 1;
        assert!(adv.resimulated + adv.stepped <= 2);
        assert!(calls < 200);
    }
    while c.frame() < Frame(64) {
        c.advance(Frame(64), &mut s);
    }
    assert_eq!(roots(&mut c, 64), roots(&mut a, 64));
}

/// A cut's root has exactly the cut's entries, even when the prediction holds more; the live state is untouched.
#[test]
fn a_cuts_root_takes_exactly_its_entries() {
    let (mut a, mut s) = reference(48);
    let all = scene();
    // The cut at 32 excludes author b's teleport at 21: its root is that of a replica that never had it.
    let mut c32 = cut(&all, 4, 32);
    let b_chain = all[2].entry.chain;
    c32.heads.iter_mut().filter(|h| h.chain == b_chain).for_each(|h| {
        h.seq = all[4].entry.seq;
        h.entry = all[4].id();
    });
    let live_48 = a.grid_root(Frame(48));
    let root = a.root_at_cut(&c32, &mut s).expect("a root");
    assert_ne!(Some(root), a.grid_root(Frame(32)), "the live history has the teleport");
    let mut without = Source::default();
    all.iter().filter(|e| e.id() != all[5].id()).cloned().for_each(|e| without.add(e));
    let mut w = replica();
    w.advance(Frame(48), &mut without);
    assert_eq!(Some(root), w.grid_root(Frame(32)));
    assert_eq!(a.grid_root(Frame(48)), live_48, "the live state is unchanged");
    assert_eq!(a.frame(), Frame(48));
    // A cut whose entries the live history stepped exactly: the live root. Not yet simulated: no root.
    let c40 = cut(&all, 5, 40);
    assert_eq!(a.root_at_cut(&c40, &mut s), Ok(a.grid_root(Frame(40)).expect("live")));
    assert_eq!(a.root_at_cut(&cut(&all, 9, 56), &mut s), Err(RootError::NotYetSimulated));
    // A cut that covers an entry the source leaves out (void, @harness-eng's) has a root, without it:
    // that of a replica that never had the entry. The d1 rule is S3's, so the replica never refuses for this.
    let mut voided = Source::default();
    all.iter().filter(|e| e.id() != all[3].id()).cloned().for_each(|e| voided.add(e));
    let mut v = replica();
    v.advance(Frame(48), &mut voided);
    assert_eq!(a.root_at_cut(&cut(&all, 6, 48), &mut voided), Ok(v.grid_root(Frame(48)).expect("live")));
    // The roots given out are held: the tree and the physics image serve them.
    assert_eq!(a.tree(&root).map(|t| t.root()), Some(root));
    let image = a.physics_image(&root).expect("an image");
    assert_eq!(image.frame, Frame(32));
}

/// P4: finalize moves the floor, and nothing below it changes again; a change below it is a reported fault.
#[test]
fn finalize_moves_the_floor_and_nothing_below_it_changes() {
    let (mut a, mut s) = reference(48);
    let all = scene();
    let c16 = cut(&all, 2, 16);
    let quorum = a.grid_root(Frame(16)).expect("live");
    assert_eq!(a.finalize(&FinalCut { cut: c16.clone(), root: quorum, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(a.floor_frame(), Frame(16));
    assert_eq!(a.finalize(&FinalCut { cut: c16, root: quorum, voters: vec![] }, &mut s), Finalized::Agreed);
    let before = roots(&mut a, 48);
    s.changed = Some(Frame(5));
    let adv = a.advance(Frame(48), &mut s);
    assert_eq!(adv.rolled_back_to, Some(Frame(16)), "clamped to the floor");
    assert_eq!(a.faults(), 1);
    assert_eq!(roots(&mut a, 48), before);
    // Not yet simulated: not ready, and the floor stays.
    let c56 = cut(&all, 7, 56);
    assert_eq!(a.finalize(&FinalCut { cut: c56, root: quorum, voters: vec![] }, &mut s), Finalized::NotReady);
    assert_eq!(a.floor_frame(), Frame(16));
}

/// v0.1.3 P3 (fable's point 5): a rung-1 replay replaces the history a re-run job was re-running, so it cancels
/// the job. A replica with re-runs on and a horizon at 0 agrees at 16, then diverges at 24 (a transient fault at 20),
/// which moves its floor but not `Cv`; an entry stamped at 21 then arrives below the floor, which starts a job. `Cv`
/// (16) is a valid base for a cut holding it (v0.1.3's base rule), so the replay from `Cv` runs, and cancels the job.
#[test]
fn a_rung_one_replay_cancels_a_running_re_run() {
    let mut all = scene();
    let late = all.iter().position(|e| e.entry.stamp == Frame(21)).map(|i| all.remove(i)).expect("an entry at 21");
    let (mut good, _) = reference(48);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    all.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    world.glitch_at(Frame(20));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    let mut bad = ReplicaImpl::new(world, config).expect("a replica").with_reruns();
    bad.advance(Frame(48), &mut s);
    let r16 = bad.grid_root(Frame(16)).expect("live");
    assert_eq!(bad.finalize(&FinalCut { cut: cut(&all, 2, 16), root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    let r24 = good.grid_root(Frame(24)).expect("live");
    let f24 = bad.finalize(&FinalCut { cut: cut(&all, 3, 24), root: r24, voters: vec![] }, &mut s);
    assert!(matches!(f24, Finalized::Diverged { .. }), "{f24:?}");
    assert!(bad.floor_frame() > Frame(21), "the floor passed 21: {:?}", bad.floor_frame());
    s.add(late.clone());
    bad.advance(Frame(48), &mut s);
    assert_eq!(bad.reruns().started, 1, "{:?}", bad.reruns());
    assert!(bad.rerun_frame().is_some(), "running");
    all.push(late);
    let c32 = cut(&all, 4, 32);
    let _ = bad.replay_to(&c32, &mut s);
    assert_eq!(bad.rerun_frame(), None, "the replay cancelled the job");
    assert_eq!((bad.reruns().done, bad.reruns().rung1_no_base), (0, 0));
}

/// @engine-architect's M1 on the base rule: `Cv` stays at 16 while cuts go `Diverged` and the floor moves to 32, and
/// with the horizon at 24 the tail's state (24) is above `Cv`, while the source still keeps every frame. A late entry
/// at 27, between the tail and the floor, starts a job whose fold leaves marks. Rung 1 answers `NotKept` for rung 2, counted, and never panics (the fold's range from the tail to
/// `Cv` would be backwards).
#[test]
fn rung_1_with_cv_below_the_tail_is_refused_not_a_panic() {
    let mut all = scene();
    let late = all.iter().position(|e| e.entry.stamp == Frame(27)).map(|i| all.remove(i)).expect("an entry at 27");
    let (mut good, _) = reference(56);
    let mut s = Source { horizon: Some(Frame(24)), ..Source::default() };
    all.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    world.glitch_at(Frame(20));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    config.kept = pe_replica::KeptPolicy { every: K, window: 10_000, max_bytes: usize::MAX };
    let mut bad = ReplicaImpl::new(world, config).expect("a replica").with_reruns();
    bad.advance(Frame(56), &mut s);
    let r16 = bad.grid_root(Frame(16)).expect("live");
    assert_eq!(bad.finalize(&FinalCut { cut: cut(&all, 2, 16), root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    for (h, f) in [(3, 24), (4, 32)] {
        let root = good.grid_root(Frame(f)).expect("live");
        let out = bad.finalize(&FinalCut { cut: cut(&all, h, f), root, voters: vec![] }, &mut s);
        assert!(matches!(out, Finalized::Diverged { .. }), "{f}: {out:?}");
    }
    // An entry stamped at 27 arrives below the floor: its job folds the set's vector, leaving marks.
    s.add(late.clone());
    all.push(late);
    for f in 57..=120 {
        bad.advance(Frame(f), &mut s);
    }
    assert_eq!(bad.replay_to(&cut(&all, 6, 48), &mut s), Err(RootError::NotKept));
    assert_eq!(bad.reruns().rung1_no_base, 1);
}

/// v0.1.3's base rule: an entry stamped at 9 arrives after `Cv` (16) went final, so a cut holding it can't be
/// replayed from `Cv`, which lacks it: `replay_to` answers `NotKept` for rung 2, counted, and the job runs on.
#[test]
fn rung_1_at_a_cut_holding_an_entry_stamped_below_cv_is_refused_while_its_job_runs() {
    let mut all = scene();
    let late = all.iter().position(|e| e.entry.stamp == Frame(9)).map(|i| all.remove(i)).expect("an entry at 9");
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    all.iter().cloned().for_each(|e| s.add(e));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    let mut r = ReplicaImpl::new(world, config).expect("a replica").with_reruns();
    r.advance(Frame(48), &mut s);
    let r16 = r.grid_root(Frame(16)).expect("live");
    assert_eq!(r.finalize(&FinalCut { cut: cut(&all, 2, 16), root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    s.add(late.clone());
    r.advance(Frame(48), &mut s);
    assert!(r.rerun_frame().is_some(), "running");
    all.push(late);
    assert_eq!(r.replay_to(&cut(&all, 4, 32), &mut s), Err(RootError::NotKept));
    assert_eq!(r.reruns().rung1_no_base, 1);
    assert!(r.rerun_frame().is_some(), "the job runs on");
}

/// Rung 1: a transient fault after `Cv` makes my root differ at the next final cut; replaying from `Cv` with the
/// cut's entries repairs it, and finalize then agrees.
#[test]
fn rung_one_repairs_a_transient_fault() {
    let all = scene();
    let (mut good, _) = reference(48);
    let mut s = Source::default();
    all.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    world.glitch_at(Frame(20));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    let mut bad = ReplicaImpl::new(world, config).expect("a replica");
    bad.advance(Frame(48), &mut s);
    let c16 = cut(&all, 2, 16);
    let r16 = good.grid_root(Frame(16)).expect("live");
    assert_eq!(bad.finalize(&FinalCut { cut: c16, root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    let c32 = cut(&all, 4, 32);
    let r32 = good.grid_root(Frame(32)).expect("live");
    let fc32 = FinalCut { cut: c32.clone(), root: r32, voters: vec![] };
    let Finalized::Diverged { mine } = bad.finalize(&fc32, &mut s) else { panic!("the glitch shows at 32") };
    assert_ne!(mine, r32);
    assert_eq!(bad.tree(&mine).map(|t| t.root()), Some(mine), "my diverged root stays held");
    assert_eq!(bad.replay_to(&c32, &mut s), Ok(r32));
    assert_eq!(bad.replay_to(&c32, &mut s), Ok(r32), "asked again, at once");
    assert_eq!(bad.frame(), Frame(48));
    assert_eq!(bad.vector(), good.vector(), "rung 1's replay from Cv holds the good replica's entries (P1)");
    assert_eq!(bad.finalize(&fc32, &mut s), Finalized::Agreed);
    let kept: Vec<_> = roots(&mut good, 48).into_iter().filter(|r| r.0 >= 32).collect();
    assert_eq!(roots(&mut bad, 48), kept, "from the floor on, the roots are the good replica's");
    assert!(bad.tree(&mine).is_none(), "released once agreed");
}

/// A cut that covers only void entries stamped below the floor (@coordinator-opus): the source never
/// shows them, and the cut still has its root, the one without them. A count of the entries it sees would refuse it.
#[test]
fn a_cut_covering_only_void_entries_below_the_floor_has_a_root() {
    let (mut a, mut s) = reference(48);
    let all = scene();
    let root16 = a.grid_root(Frame(16)).expect("live");
    let c16 = cut(&all, 2, 16);
    assert_eq!(a.finalize(&FinalCut { cut: c16, root: root16, voters: vec![] }, &mut s), Finalized::Agreed);
    // A third author's entries stamped at 10 and 12, below the floor: void, so the source leaves them out.
    let keys = TestKeys::new(7, 3);
    let mut late = EntryBuilder::new(&keys, 2);
    let push = Bytes::from(encode(&[MockOp::Push { id: id(10), impulse: [1.0, 0.0, 0.0] }]));
    let (_, last) = (late.next(Class::Edit, Frame(10), push.clone()), late.next(Class::Edit, Frame(12), push));
    // The cut at 20 covers nothing new but them: no entry of the scene is stamped in 16..20.
    let mut c20 = cut(&all, 3, 20);
    c20.heads.push(ChainHead {
        chain: last.entry.chain,
        author: last.entry.author,
        seq: last.entry.seq,
        entry: last.id(),
    });
    c20.heads.sort();
    let (mut w, mut ws) = reference(48);
    let want = w.root_at_cut(&cut(&all, 3, 20), &mut ws).expect("the reference's root");
    assert_eq!(a.root_at_cut(&c20, &mut s), Ok(want));
}

/// The reference replica at 48, with a third author's entry stamped at 20 that the cut at 24 does not cover.
fn with_late_entry_at_20() -> (ReplicaImpl<MockWorld>, Source, SignedEntry) {
    let (mut a, mut s) = reference(48);
    let keys = TestKeys::new(7, 3);
    let late = EntryBuilder::new(&keys, 2).next(Class::Edit, Frame(20), Bytes::from(encode(&[ball(13, 2.0, 1.0)])));
    s.add(late.clone());
    a.advance(Frame(48), &mut s);
    (a, s, late)
}

/// S3 voids the late entry as the cut at 24 goes final, and reports a change from `reported`.
fn void(s: &mut Source, late: &SignedEntry, reported: Frame) {
    s.entries.get_mut(&late.entry.stamp).expect("stamped").retain(|e| e.id() != late.id());
    s.changed = Some(reported);
}

/// A late entry above the floor that the cut does not cover is voided as the cut goes final (often by the vote that
/// completes the quorum, inside `drive`), and S3 reports the change below the new floor (@chunks-reviewer's M1 on
/// 40f9cca4, from its probe). `finalize` re-bases the live state on the cut-exact floor at once (option (a),
/// @coordinator-opus), and the report inside [g, floor) is excused, once.
#[test]
fn a_late_entry_voided_as_the_cut_goes_final_is_no_fault_and_leaves_no_wrong_state() {
    let (mut clean, _) = reference(48);
    let quorum = clean.grid_root(Frame(24)).expect("live");
    let (mut a, mut s, late) = with_late_entry_at_20();
    let f0 = a.faults();
    void(&mut s, &late, Frame(20));
    assert_eq!(
        a.finalize(&FinalCut { cut: cut(&scene(), 3, 24), root: quorum, voters: vec![] }, &mut s),
        Finalized::Agreed
    );
    // Straight after finalize the live state is the cut-exact floor: the roots and the outcome that held the void
    // entry are gone, and the cut's entries in [g, floor) have the cut-exact history's outcomes.
    assert_eq!((a.frame(), a.grid_root(Frame(24)), a.grid_root(Frame(32))), (Frame(24), Some(quorum), None));
    assert_eq!(a.outcome(&late.id()), None);
    let teleport = scene()[5].id();
    assert_eq!(a.outcome(&teleport).map(|o| o.0), Some(Frame(21)));
    assert_eq!(a.outcome(&teleport), clean.outcome(&teleport));
    // The next call re-simulates to the present, and S3's report inside [g, floor) is no fault.
    let adv = a.advance(Frame(48), &mut s);
    assert_eq!(a.faults(), f0, "a report inside [g, floor) is expected");
    assert_eq!((adv.rolled_back_to, adv.resimulated), (None, 24));
    for f in [24, 32, 40, 48] {
        assert_eq!(a.grid_root(Frame(f)), clean.grid_root(Frame(f)), "frame {f}");
    }
    // Once: the same report again is a fault.
    s.changed = Some(Frame(20));
    a.advance(Frame(48), &mut s);
    assert_eq!(a.faults(), f0 + 1);
}

/// The excuse covers only the span the finalize re-based: a change report below the floor outside [g, floor) is
/// still a protocol fault, and is not acted on (@design-reviewer).
#[test]
fn a_change_below_the_floor_outside_the_rebased_span_is_still_a_fault() {
    let (mut clean, _) = reference(48);
    let quorum = clean.grid_root(Frame(24)).expect("live");
    let (mut a, mut s, late) = with_late_entry_at_20();
    let f0 = a.faults();
    void(&mut s, &late, Frame(5));
    assert_eq!(
        a.finalize(&FinalCut { cut: cut(&scene(), 3, 24), root: quorum, voters: vec![] }, &mut s),
        Finalized::Agreed
    );
    a.advance(Frame(48), &mut s);
    assert_eq!(a.faults(), f0 + 1);
    assert_eq!(a.grid_root(Frame(48)), clean.grid_root(Frame(48)));
}

/// A fault in a frame that both the live history and a re-step off it step counts once against the live history; the
/// re-step's count is the scratch's (@chunks-reviewer's L1 on 40f9cca4).
#[test]
fn a_re_step_off_the_live_history_counts_only_against_the_scratch() {
    let mut world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    world.fault_transforms_at(Frame(12));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    let mut a = ReplicaImpl::new(world, config).expect("a replica");
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    // A third author's push at 10, which the cut at 24 does not cover: the cut's root is re-stepped from before 10.
    let keys = TestKeys::new(7, 3);
    let push = Bytes::from(encode(&[MockOp::Push { id: id(10), impulse: [0.2, 0.0, 0.0] }]));
    s.add(EntryBuilder::new(&keys, 2).next(Class::Edit, Frame(10), push));
    a.advance(Frame(32), &mut s);
    assert_eq!(a.faults(), 1, "frame 12 stepped once, live");
    a.root_at_cut(&cut(&scene(), 3, 24), &mut s).expect("a root");
    assert_eq!(a.faults(), 1, "the re-step's fault is the scratch's");
    assert_eq!(a.scratch().faults, 1);
}

/// The replica of `rung_one_repairs_a_transient_fault`: `Cv` at 16, a transient fault at 20, diverged at the final cut
/// at 32. Returns it, its source, the cut at 32 and the quorum's root there, and its own diverged root.
fn diverged_at_32() -> (ReplicaImpl<MockWorld>, Source, Cut, Hash, Hash) {
    let all = scene();
    let (mut good, _) = reference(48);
    let mut s = Source::default();
    all.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    world.glitch_at(Frame(20));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    let mut bad = ReplicaImpl::new(world, config).expect("a replica");
    bad.advance(Frame(48), &mut s);
    let r16 = good.grid_root(Frame(16)).expect("live");
    assert_eq!(bad.finalize(&FinalCut { cut: cut(&all, 2, 16), root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    let (c32, r32) = (cut(&all, 4, 32), good.grid_root(Frame(32)).expect("live"));
    let Finalized::Diverged { mine } = bad.finalize(&FinalCut { cut: c32.clone(), root: r32, voters: vec![] }, &mut s)
    else {
        panic!("the glitch shows at 32")
    };
    (bad, s, c32, r32, mine)
}

/// Rung 1's retention (S3 v1.2, @coordinator-opus): `finalize` tells S3 what it still needs, `Cv`'s
/// frame and the floor's. When a cap has trimmed past `Cv` anyway, `replay_to` answers `NotKept` before restoring
/// anything, never a root from empty frames: the live state is unchanged, and the diverged root rung 2 diffs against
/// (through `tree` and `physics_image`) stays held. The ladder goes on to rung 2 (pe-diverge, ladder.rs).
#[test]
fn a_replay_from_below_what_s3_keeps_is_not_kept_and_leaves_rung_2_its_root() {
    let (mut bad, mut s, c32, _, mine) = diverged_at_32();
    assert_eq!(s.asked, Some((Frame(16), Frame(32))), "Cv's frame, and the floor's, which the divergence moved");
    let live: Vec<_> = roots(&mut bad, 48);
    s.trim_below(Frame(24));
    assert_eq!(bad.replay_to(&c32, &mut s), Err(RootError::NotKept));
    assert_eq!(bad.replay_to(&c32, &mut s), Err(RootError::NotKept), "asked again, still no root");
    assert_eq!((bad.frame(), roots(&mut bad, 48)), (Frame(48), live), "the live state is unchanged");
    assert_eq!(bad.tree(&mine).map(|t| t.root()), Some(mine), "rung 2 diffs against my diverged root");
    assert!(bad.physics_image(&mine).is_some());
    // Control: with the entries since Cv kept, rung 1 cures it (rung_one_repairs_a_transient_fault).
    let (mut kept, mut ks, c32, r32, _) = diverged_at_32();
    assert_eq!(kept.replay_to(&c32, &mut ks), Ok(r32));
}

/// A frame at or above the floor that `advance` must re-simulate and S3 no longer keeps (its time cap, for a replica
/// far behind its final cut) is never stepped empty (S3 v1.2 round 2): the live history stops there, with one fault
/// however many calls follow, and the view keeps the last state it published. `root_at_cut` answers `Damaged` for any
/// cut past the stop, even one it gave a root for before, and so does `finalize`, so rung 2 is due at once.
#[test]
fn a_frame_at_or_above_the_floor_no_longer_kept_stops_advance() {
    let (mut a, mut s) = reference(48);
    let (c32, c40) = (cut(&scene(), 4, 32), cut(&scene(), 5, 40));
    let r32 = a.grid_root(Frame(32)).expect("live");
    assert!(a.root_at_cut(&c40, &mut s).is_ok(), "a root at 40, before the trim");
    let root16 = a.grid_root(Frame(16)).expect("live");
    let fc16 = FinalCut { cut: cut(&scene(), 2, 16), root: root16, voters: vec![] };
    assert_eq!(a.finalize(&fc16, &mut s), Finalized::Agreed);
    assert_eq!(s.asked, Some((Frame(16), Frame(16))));
    let (f0, shown) = (a.faults(), a.view().frame);
    s.trim_below(Frame(30));
    s.changed = Some(Frame(26));
    let adv = a.advance(Frame(48), &mut s);
    let from = adv.rolled_back_to.expect("rolled back");
    assert!((Frame(16)..Frame(30)).contains(&from));
    assert_eq!((a.frame(), adv.resimulated, adv.caught_up), (from, 0, false), "stopped at the first frame");
    for _ in 0..3 {
        a.advance(Frame(48), &mut s);
    }
    assert_eq!((a.frame(), a.faults() - f0), (from, 1), "one fault per stop, not one per call");
    assert_eq!(a.view().frame, shown, "the view keeps the last state published");
    assert_eq!(a.root_at_cut(&c40, &mut s), Err(RootError::Damaged), "no root past the stop, not even the one given");
    assert_eq!(a.finalize(&FinalCut { cut: c32, root: r32, voters: vec![] }, &mut s), Finalized::Damaged);
    assert_eq!((a.floor_frame(), a.faults() - f0), (Frame(16), 1));
}

/// An S3 fault: a frame at or above `kept_from` answers `None`. The live history stops there, as for a trim. When S3
/// answers for it again, the replica steps on with no further fault and gives roots past it again.
#[test]
fn a_stop_ends_when_s3_answers_for_the_frame_again() {
    let (mut clean, _) = reference(48);
    let (mut a, mut s) = reference(48);
    let f0 = a.faults();
    s.withheld = Some(Frame(28));
    s.changed = Some(Frame(26));
    a.advance(Frame(48), &mut s);
    assert_eq!((a.frame(), a.faults() - f0), (Frame(28), 1));
    let c32 = cut(&scene(), 4, 32);
    assert_eq!(a.root_at_cut(&c32, &mut s), Err(RootError::Damaged));
    s.withheld = None;
    assert!(a.advance(Frame(48), &mut s).caught_up);
    assert_eq!((roots(&mut a, 48), a.faults() - f0), (roots(&mut clean, 48), 1));
    assert_eq!(a.root_at_cut(&c32, &mut s).ok(), clean.grid_root(Frame(32)));
}

/// A running replay meets a frame below the floor that S3's byte cap trimmed after the replay began (S3 may trim
/// there at any time). The replay is abandoned, with no fault, and asked again it answers `NotKept`, so the ladder
/// goes to rung 2. The member does not freeze below its floor: the live state goes back to the floor, which is still
/// kept, and simulates on from there (@design-reviewer's Medium on b3c2d18f and 3d8e9442).
#[test]
fn a_trim_below_the_floor_during_a_replay_abandons_it_and_the_member_simulates_on() {
    let (mut bad, mut s, c32, _, mine) = diverged_at_32();
    let before = roots(&mut bad, 48);
    bad.set_budget(Duration::from_millis(1));
    assert_eq!(bad.replay_to(&c32, &mut s), Err(RootError::Pending), "two frames from Cv at 16");
    s.trim_below(Frame(20));
    let f0 = bad.faults();
    let adv = bad.advance(Frame(48), &mut s);
    assert_eq!((bad.frame(), adv.caught_up, bad.faults() - f0), (Frame(32), false, 0), "back on the floor");
    assert_eq!(bad.replay_to(&c32, &mut s), Err(RootError::NotKept));
    bad.set_budget(Duration::from_secs(1));
    assert!(bad.advance(Frame(48), &mut s).caught_up);
    assert_eq!(roots(&mut bad, 48), before, "re-simulated from the floor: the history it had before the replay");
    assert_eq!(bad.faults() - f0, 0);
    assert_eq!(bad.tree(&mine).map(|t| t.root()), Some(mine), "rung 2 still diffs against my diverged root");
    assert_eq!(bad.root_at_cut(&cut(&scene(), 5, 40), &mut s).ok(), bad.grid_root(Frame(40)), "it votes again");
}

/// A replay at a cut above the floor (a root split's, with `Cv` at the floor) meets a frame at or above the floor that
/// S3's time cap trimmed while it ran. The frame stops it as it stops `advance`, with one fault. Asked again,
/// `replay_to` answers `Damaged` when the cut's root needs that frame, and the root it took when the frame is past the
/// cut's (S2 v1.2 round 3, @engine-architect).
#[test]
fn a_trim_at_or_above_the_floor_during_a_replay_stops_it() {
    let agreed_at_16 = || {
        let (mut a, mut s) = reference(48);
        let fc16 = FinalCut { cut: cut(&scene(), 2, 16), root: a.grid_root(Frame(16)).expect("live"), voters: vec![] };
        assert_eq!(a.finalize(&fc16, &mut s), Finalized::Agreed);
        (a, s)
    };
    let (c24, c32) = (cut(&scene(), 3, 24), cut(&scene(), 4, 32));
    // The cut's root needs the frame: the replay to 32 is at 18 when the cap trims below 20.
    let (mut a, mut s) = agreed_at_16();
    a.set_budget(Duration::from_millis(1));
    assert_eq!(a.replay_to(&c32, &mut s), Err(RootError::Pending), "two frames from Cv at 16");
    s.trim_below(Frame(20));
    let f0 = a.faults();
    a.advance(Frame(48), &mut s);
    assert_eq!((a.frame(), a.faults() - f0), (Frame(18), 1), "stopped, one fault");
    assert_eq!(a.replay_to(&c32, &mut s), Err(RootError::Damaged));
    assert_eq!(a.root_at_cut(&c24, &mut s), Err(RootError::Damaged));
    // The frame is past the cut's: the replay to 24 took its root there and is at 26 when the cap trims below 30.
    let (mut clean, _) = reference(48);
    let (mut b, mut s) = agreed_at_16();
    b.set_budget(Duration::from_millis(167));
    assert_eq!(b.replay_to(&c24, &mut s).ok(), clean.grid_root(Frame(24)), "ten frames from 16, past 24");
    s.trim_below(Frame(30));
    b.advance(Frame(48), &mut s);
    assert_eq!(b.frame(), Frame(26));
    assert_eq!(b.replay_to(&c24, &mut s).ok(), clean.grid_root(Frame(24)), "the root it took stands");
    assert_eq!(b.root_at_cut(&c32, &mut s), Err(RootError::Damaged));
}

/// S3's time cap trimmed frames above my floor before I finalized a cut over them (a member far behind). No root
/// there will ever come, so `finalize` answers `Damaged` instead of `NotReady` for ever, with one fault however often
/// it is asked. The floor stays, and `root_at_cut` answers `Damaged` too, so rung 2 is due at once (@chunks-reviewer's
/// probe on 3d8e9442, zz_probe_cap_trim.rs; option (a) by @coordinator-opus).
#[test]
fn a_cut_over_frames_trimmed_above_the_floor_is_damaged_not_a_silent_stall() {
    let (mut clean, _) = reference(48);
    let quorum = clean.grid_root(Frame(24)).expect("live");
    let (mut a, mut s) = reference(48);
    s.trim_below(Frame(5));
    let f0 = a.faults();
    let fc = FinalCut { cut: cut(&scene(), 3, 24), root: quorum, voters: vec![] };
    for _ in 0..3 {
        assert_eq!(a.finalize(&fc, &mut s), Finalized::Damaged);
        a.advance(Frame(48), &mut s);
    }
    assert_eq!((a.floor_frame(), a.faults() - f0), (Frame(0), 1), "the floor stays; one fault, not one per call");
    assert_eq!(a.root_at_cut(&cut(&scene(), 3, 24), &mut s), Err(RootError::Damaged));
    assert_eq!((a.faults() - f0, s.asked), (1, None), "nothing finalized, nothing asked");
}

/// The donor's import at its cut: every leaf as a record (nothing absent), its physics image, its root as the target.
fn import_from(donor: &mut ReplicaImpl<MockWorld>, ds: &mut Source, cut: &Cut) -> CutImport {
    let root = donor.root_at_cut(cut, ds).expect("the donor's root");
    let records = donor.tree(&root).expect("held").export(&donor.world().leaves());
    CutImport {
        blobs: vec![],
        cut: cut.clone(),
        target_root: root,
        records,
        absent: Vec::new(),
        physics: donor.physics_image(&root),
    }
}

/// Ask until the import has re-simulated to the present, advancing between asks; how many times it was `Pending`.
fn import_until_done(r: &mut ReplicaImpl<MockWorld>, s: &mut Source, import: &CutImport, present: u64) -> (Hash, u32) {
    let mut pending = 0;
    for _ in 0..100 {
        match r.import_at_cut(&GroupSel::Domain, import.clone(), s) {
            Err(ImportError::Pending) => {
                pending += 1;
                r.advance(Frame(present), s);
            }
            done => return (done.expect("the import"), pending),
        }
    }
    panic!("the import never finished")
}

/// Rung 2 (S2 v1.2 round 3): a replica that diverged at 32 cannot replay from `Cv` (the entries since are trimmed),
/// so it imports the quorum's state at 32 from a donor: checked, then re-simulated to the present in budget-sized
/// steps (`Pending` meanwhile). Its root at 32 is then the imported one with no re-step below it, finalize agrees,
/// and it goes on with the good replica's roots.
#[test]
fn rung_2_imports_the_quorum_s_state_and_finalize_agrees() {
    let (mut bad, mut s, c32, r32, _) = diverged_at_32();
    s.trim_below(Frame(24));
    assert_eq!(bad.replay_to(&c32, &mut s), Err(RootError::NotKept), "rung 1 cannot: rung 2 is due");
    let (mut good, mut gs) = reference(48);
    let import = import_from(&mut good, &mut gs, &c32);
    assert_eq!(import.target_root, r32);
    bad.set_budget(Duration::from_millis(50));
    let (root, pending) = import_until_done(&mut bad, &mut s, &import, 48);
    assert_eq!(root, r32);
    assert!(pending > 0, "16 frames to re-simulate at 3 a call");
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, import, &mut s), Ok(r32), "asked again, at once");
    assert_eq!(bad.frame(), Frame(48));
    // P1: the import's state is a new base, and the vector counts what was stepped from it.
    let mut want = pe_replica::vector::Vector::based_on(r32);
    for f in 32..48 {
        want.fold_entries(Frame(f), s.entries_at(Frame(f)).unwrap_or_default());
    }
    assert_eq!(bad.vector(), &want, "the import's base, then the entries stepped from 32");
    assert_eq!(bad.root_at_cut(&c32, &mut s), Ok(r32));
    assert_eq!(bad.finalize(&FinalCut { cut: c32, root: r32, voters: vec![] }, &mut s), Finalized::Agreed);
    let from_32 =
        |r: &mut ReplicaImpl<MockWorld>, to| roots(r, to).into_iter().filter(|r| r.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut bad, 48), from_32(&mut good, 48));
    bad.set_budget(Duration::from_secs(1));
    bad.advance(Frame(64), &mut s);
    good.advance(Frame(64), &mut gs);
    assert_eq!(from_32(&mut bad, 64), from_32(&mut good, 64), "and it goes on with the good replica");
}

/// An import that does not check changes nothing: a wrong target root, and an image whose bytes are not its check
/// hash's, are refused before the live state is touched.
#[test]
fn an_import_that_does_not_check_changes_nothing() {
    let (mut bad, mut s, c32, _, _) = diverged_at_32();
    let (mut good, mut gs) = reference(48);
    let import = import_from(&mut good, &mut gs, &c32);
    let live = (bad.frame(), roots(&mut bad, 48), bad.world().root());
    let mut wrong_root = import.clone();
    wrong_root.target_root = Hash([7; 32]);
    let got = bad.import_at_cut(&GroupSel::Domain, wrong_root, &mut s);
    assert!(matches!(got, Err(ImportError::RootMismatch { .. })), "a wrong target: {got:?}");
    let mut bad_bytes = import.clone();
    let image = bad_bytes.physics.as_mut().expect("an image");
    let mut bytes = image.bytes.to_vec();
    let at = bytes.len() / 2;
    bytes[at] ^= 0x5a;
    image.bytes = Bytes::from(bytes);
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, bad_bytes, &mut s), Err(ImportError::PhysicsCheck));
    assert_eq!((bad.frame(), roots(&mut bad, 48), bad.world().root()), live, "the live state is unchanged");
}

/// An import below my floor is refused before anything changes: nothing there changes again (@chunks-reviewer's L1
/// on 05903341).
#[test]
fn an_import_below_the_floor_is_not_kept() {
    let (mut bad, mut s, _, _, _) = diverged_at_32();
    let (mut good, mut gs) = reference(48);
    let import = import_from(&mut good, &mut gs, &cut(&scene(), 2, 16));
    let live = (bad.frame(), roots(&mut bad, 48), bad.world().root());
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, import, &mut s), Err(ImportError::NotKept));
    assert_eq!((bad.frame(), roots(&mut bad, 48), bad.world().root()), live, "the live state is unchanged");
}

/// A snapshot held from before an import has the old physics world's image, which never restores into the new one
/// (@chunks-reviewer's L2 on 05903341). Here the replica imports at 32 before that cut is final, and the cut then goes
/// final with another root (the import was a superseded root's): the import ends, and `Cv` is still the one at 16,
/// held from before it. Rung 1 from that `Cv` answers `NotKept` up front, not `Damaged` from a refused restore.
#[test]
fn a_cv_held_from_before_an_import_is_not_kept() {
    let all = scene();
    let (mut r, mut s) = reference(48);
    let r16 = r.grid_root(Frame(16)).expect("live");
    assert_eq!(r.finalize(&FinalCut { cut: cut(&all, 2, 16), root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    let (mut donor, mut ds) = reference(48);
    let c32 = cut(&all, 4, 32);
    let import = import_from(&mut donor, &mut ds, &c32);
    let (mine, _) = import_until_done(&mut r, &mut s, &import, 48);
    let superseding = FinalCut { cut: c32, root: Hash([9; 32]), voters: vec![] };
    assert_eq!(r.finalize(&superseding, &mut s), Finalized::Diverged { mine });
    let before = (r.faults(), r.frame(), roots(&mut r, 48), r.world().root());
    assert_eq!(r.replay_to(&cut(&all, 6, 48), &mut s), Err(RootError::NotKept));
    assert_eq!((r.faults(), r.frame(), roots(&mut r, 48), r.world().root()), before, "nothing changed or counted");
}

/// A root of mine held from before an import, and taken again after it, is held again with the new physics world's
/// image (@chunks-reviewer's L2 on 05903341). Here the replica gave its root at 40, then imported its own state at 32
/// (nothing to repair, so the same root at 40 comes again). Finalizing at 40 makes that snapshot the floor's keyframe:
/// a late entry above it rolls back there with no fault, and rung 1 replays from it.
#[test]
fn a_root_taken_again_after_an_import_holds_the_new_world_s_image() {
    let all = scene();
    let (mut r, mut s) = reference(48);
    let c40 = cut(&all, 5, 40);
    let r40 = r.root_at_cut(&c40, &mut s).expect("my root at 40");
    let (mut donor, mut ds) = reference(48);
    let import = import_from(&mut donor, &mut ds, &cut(&all, 4, 32));
    import_until_done(&mut r, &mut s, &import, 48);
    assert_eq!(r.root_at_cut(&c40, &mut s), Ok(r40), "the same state again");
    assert_eq!(r.finalize(&FinalCut { cut: c40, root: r40, voters: vec![] }, &mut s), Finalized::Agreed);
    let keys = TestKeys::new(7, 3);
    let late = EntryBuilder::new(&keys, 2).next(Class::Edit, Frame(42), Bytes::from(encode(&[ball(13, 2.0, 1.0)])));
    s.add(late.clone());
    let f0 = r.faults();
    let adv = r.advance(Frame(48), &mut s);
    assert_eq!((adv.rolled_back_to, r.faults()), (Some(Frame(40)), f0), "the floor's keyframe restores");
    let mut ws = Source::default();
    all.iter().cloned().chain([late]).for_each(|e| ws.add(e));
    let mut w = replica();
    w.advance(Frame(48), &mut ws);
    assert_eq!(r.grid_root(Frame(48)), w.grid_root(Frame(48)), "with the late entry");
    let clean = donor.grid_root(Frame(48)).expect("live");
    assert_eq!(r.replay_to(&cut(&all, 6, 48), &mut s), Ok(clean), "rung 1 from Cv at 40, without the late entry");
}

/// Joining: a replica with no root of its own at the cut imports the group's whole state from empty, at once (it is
/// behind the cut, so nothing to re-simulate), then simulates on with the good replica's roots.
#[test]
fn a_joiner_imports_the_whole_state_from_empty() {
    let (mut good, mut gs) = reference(48);
    let c32 = cut(&scene(), 4, 32);
    let import = import_from(&mut good, &mut gs, &c32);
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    // The joiner's S3 held these entries before it joined: no change to report below its floor.
    s.take_changed_from();
    let mut joiner = replica();
    assert_eq!(joiner.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    assert_eq!(joiner.frame(), Frame(32));
    let fc32 = FinalCut { cut: c32, root: import.target_root, voters: vec![] };
    assert_eq!(joiner.finalize(&fc32, &mut s), Finalized::Agreed);
    joiner.advance(Frame(48), &mut s);
    let from_32 = |r: &mut ReplicaImpl<MockWorld>| roots(r, 48).into_iter().filter(|r| r.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut joiner), from_32(&mut good));
    assert_eq!(joiner.faults(), 0);
}

/// [`a_joiner_lacking_an_entry_stamped_below_its_import_wants_a_refresh_not_a_fault`] with the joiner's source as
/// pe-agree's joiner node keeps it: entries only from its join cut, 32, up (`kept_from` is the join cut's frame;
/// `entries_at` answers `None` below it). The entry at 27 still arrives after the import, as row B's case has it; the
/// refresh must still be wanted, and no fault counted (the joiner refresh item: does v0.1.3's refresh fire with a real
/// agreement's source?).
#[test]
fn a_joiner_whose_source_keeps_nothing_below_its_import_still_wants_a_refresh_not_a_fault() {
    let mut early = scene();
    let late = early.iter().position(|e| e.entry.stamp == Frame(27)).map(|i| early.remove(i)).expect("27");
    let mut ds = Source::default();
    early.iter().cloned().for_each(|e| ds.add(e));
    let mut donor = replica();
    donor.advance(Frame(48), &mut ds);
    let c32 = cut(&early, 4, 32);
    let import = import_from(&mut donor, &mut ds, &c32);
    let mut s = Source { horizon: Some(Frame(0)), kept: Frame(32), ..Source::default() };
    early.iter().cloned().for_each(|e| s.add(e));
    s.take_changed_from();
    let mut joiner = replica().with_reruns();
    assert_eq!(joiner.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    let fc32 = FinalCut { cut: c32, root: import.target_root, voters: vec![] };
    assert_eq!(joiner.finalize(&fc32, &mut s), Finalized::Agreed);
    joiner.advance(Frame(44), &mut s);
    // The entry at 27 arrives: the import lacks it, and the source keeps nothing below 32.
    s.add(late.clone());
    let f0 = joiner.faults();
    joiner.advance(Frame(48), &mut s);
    let all: Vec<SignedEntry> = early.iter().cloned().chain([late.clone()]).collect();
    let c40 = cut(&all, 5, 40);
    let asked = joiner.root_at_cut(&c40, &mut s);
    let (faults, wanted) = (joiner.faults() - f0, joiner.refresh_wanted());
    println!(
        "REFRESH kept_from 32: faults +{faults}, root at c40 {asked:?}, refresh_wanted {:?}",
        wanted.as_ref().map(|c| c.at)
    );
    assert_eq!(faults, 0, "no protocol fault");
    assert_eq!(asked, Err(RootError::Pending), "the cut holding the late entry waits for the refresh");
    assert_eq!(wanted, Some(c40), "the refresh is wanted");
    assert_eq!(joiner.reruns().refresh_misses, 0, "no refresh missed");
}

/// The refresh's other import (row 4 of the joiner refresh item): a member with its own history imports at rung 2, at
/// 32, above its floor, and its source keeps nothing below 32 any more (`kept_from` past the frame, no spill there).
/// The entry stamped at 27 arrives late: with S2 v1.28's read the import's lack is noted and the refresh wanted, as for
/// a joiner. With a source that holds nothing below `kept_from` (`holds_nothing`), the note misses: counted in
/// `refresh_misses` and as a fault, the miss the counter is for.
#[test]
fn a_rung_2_import_whose_source_keeps_nothing_below_it_wants_a_refresh_and_a_miss_is_counted() {
    for holds_nothing in [false, true] {
        let mut early = scene();
        let late = early.iter().position(|e| e.entry.stamp == Frame(27)).map(|i| early.remove(i)).expect("27");
        let mut ds = Source::default();
        early.iter().cloned().for_each(|e| ds.add(e));
        let mut donor = replica();
        donor.advance(Frame(48), &mut ds);
        let c32 = cut(&early, 4, 32);
        let import = import_from(&mut donor, &mut ds, &c32);
        let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
        early.iter().cloned().for_each(|e| s.add(e));
        // The member's own history to 30, then rung 2 at 32 (its floor 0, below).
        let mut member = replica().with_reruns();
        member.advance(Frame(30), &mut s);
        s.take_changed_from();
        assert_eq!(member.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
        member.advance(Frame(44), &mut s);
        // Its source lets frames below 32 go (kept_from past them, no spill there).
        s.kept = Frame(32);
        s.holds_nothing = holds_nothing;
        s.add(late.clone());
        let f0 = member.faults();
        member.advance(Frame(48), &mut s);
        let all: Vec<SignedEntry> = early.iter().cloned().chain([late.clone()]).collect();
        let c40 = cut(&all, 5, 40);
        let asked = member.root_at_cut(&c40, &mut s);
        let (faults, misses, wanted) = (member.faults() - f0, member.reruns().refresh_misses, member.refresh_wanted());
        println!(
            "RUNG2 holds_nothing {holds_nothing}: faults +{faults}, misses {misses}, root {asked:?}, wanted {wanted:?}"
        );
        if holds_nothing {
            assert_eq!((faults, misses), (1, 1), "the miss counted, as a fault too");
        } else {
            assert_eq!((faults, misses), (0, 0), "no fault, no miss");
            assert_eq!(asked, Err(RootError::Pending), "the cut holding the late entry waits for the refresh");
            assert_eq!(wanted, Some(c40), "the refresh is wanted");
        }
    }
}

/// A late entry below a rung-2 import's frame that arrives BEFORE the import lands (the rung-2 item, row 1;
/// @fable-reviewer's question on the joiner refresh fix): a member steps the entry at 27 into its live line (rolled
/// back and re-stepped), then imports at 32 a state that lacks it, a cut made before it came. Nothing notes the entry
/// afterwards: the import only filters what was noted. A cut that includes it must then get no root of mine
/// (`Pending`) and be the refresh wanted, never a root from the imported state that lacks it.
#[test]
fn a_late_entry_below_a_rung_2_import_that_arrived_before_the_import_is_still_noted() {
    let mut early = scene();
    let late = early.iter().position(|e| e.entry.stamp == Frame(27)).map(|i| early.remove(i)).expect("27");
    let mut ds = Source::default();
    early.iter().cloned().for_each(|e| ds.add(e));
    let mut donor = replica();
    donor.advance(Frame(48), &mut ds);
    let c32 = cut(&early, 4, 32);
    let import = import_from(&mut donor, &mut ds, &c32);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    early.iter().cloned().for_each(|e| s.add(e));
    let mut member = replica().with_reruns();
    member.advance(Frame(30), &mut s);
    // The entry at 27 arrives first: the live line steps it.
    s.add(late.clone());
    member.advance(Frame(36), &mut s);
    let f0 = member.faults();
    // Then rung 2 imports at 32 a state that lacks it.
    assert_eq!(member.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    member.advance(Frame(48), &mut s);
    let all: Vec<SignedEntry> = early.iter().cloned().chain([late.clone()]).collect();
    let c40 = cut(&all, 5, 40);
    let asked = member.root_at_cut(&c40, &mut s);
    let wanted = member.refresh_wanted();
    println!(
        "RUNG2-BEFORE: faults +{}, root at c40 {asked:?}, refresh_wanted {:?}",
        member.faults() - f0,
        wanted.as_ref().map(|c| c.at)
    );
    assert_eq!(asked, Err(RootError::Pending), "the cut holding the entry waits for a refresh");
    assert_eq!(wanted, Some(c40), "the refresh is wanted");
}

/// The rung-2 item's fix, with a newer final cut next (@fable-reviewer's row): the entry at 27 is stepped live, rung 2
/// imports at 32 a state that lacks it, and the import notes it by chain (S2 v1.29). A newer final cut that includes
/// it comes next: `finalize` waits (`NotReady`), the refresh is wanted at that cut, and the refresh import there
/// settles it: the cut's root, `Agreed`, and nothing wanted any more.
#[test]
fn a_rung_2_import_notes_an_earlier_late_entry_and_the_newer_final_cut_waits_for_the_refresh() {
    let mut early = scene();
    let late = early.iter().position(|e| e.entry.stamp == Frame(27)).map(|i| early.remove(i)).expect("27");
    let mut ds = Source::default();
    early.iter().cloned().for_each(|e| ds.add(e));
    let mut donor = replica();
    donor.advance(Frame(48), &mut ds);
    let c32 = cut(&early, 4, 32);
    let import = import_from(&mut donor, &mut ds, &c32);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    early.iter().cloned().for_each(|e| s.add(e));
    let mut member = replica().with_reruns();
    member.advance(Frame(30), &mut s);
    s.add(late.clone());
    member.advance(Frame(36), &mut s);
    assert_eq!(member.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    member.advance(Frame(48), &mut s);
    let all: Vec<SignedEntry> = early.iter().cloned().chain([late.clone()]).collect();
    let c40 = cut(&all, 5, 40);
    let (mut good, mut gs) = reference(48);
    let r40 = good.root_at_cut(&c40, &mut gs).expect("the reference's root");
    let fc40 = FinalCut { cut: c40.clone(), root: r40, voters: vec![] };
    assert_eq!(member.finalize(&fc40, &mut s), Finalized::NotReady, "the newer final cut waits");
    assert_eq!(member.refresh_wanted(), Some(c40.clone()), "the refresh is wanted at it");
    let refresh = import_from(&mut good, &mut gs, &c40);
    import_until_done(&mut member, &mut s, &refresh, 48);
    assert_eq!(member.refresh_wanted(), None, "the refresh import settled it");
    assert_eq!(member.root_at_cut(&c40, &mut s), Ok(r40));
    assert_eq!(member.finalize(&fc40, &mut s), Finalized::Agreed);
    assert_eq!(member.reruns().refresh_misses, 0);
}

/// v0.1.3 row B, the joiner's refresh (the design note's 4): a joiner imports at 32 a state without the entry stamped
/// at 27, which reaches it only afterwards. That is no fault: a cut that includes it gets no root of mine (`Pending`,
/// and `finalize` waits) and is the refresh wanted. A cut that doesn't include it is rooted as before. An import at
/// the wanted cut brings the entry, and the joiner roots that cut and goes on.
#[test]
fn a_joiner_lacking_an_entry_stamped_below_its_import_wants_a_refresh_not_a_fault() {
    let mut early = scene();
    let late = early.iter().position(|e| e.entry.stamp == Frame(27)).map(|i| early.remove(i)).expect("27");
    let mut ds = Source::default();
    early.iter().cloned().for_each(|e| ds.add(e));
    let mut donor = replica();
    donor.advance(Frame(48), &mut ds);
    let c32 = cut(&early, 4, 32);
    let import = import_from(&mut donor, &mut ds, &c32);
    let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
    early.iter().cloned().for_each(|e| s.add(e));
    s.take_changed_from();
    let mut joiner = replica().with_reruns();
    assert_eq!(joiner.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    let fc32 = FinalCut { cut: c32, root: import.target_root, voters: vec![] };
    assert_eq!(joiner.finalize(&fc32, &mut s), Finalized::Agreed);
    joiner.advance(Frame(44), &mut s);
    // The entry at 27 arrives: the import lacks it.
    s.add(late.clone());
    let f0 = joiner.faults();
    joiner.advance(Frame(48), &mut s);
    assert_eq!(joiner.faults(), f0, "no protocol fault");
    let without = cut(&early, 5, 40);
    assert!(joiner.root_at_cut(&without, &mut s).is_ok(), "a cut without it is rooted as before");
    let all: Vec<SignedEntry> = early.iter().cloned().chain([late.clone()]).collect();
    let c40 = cut(&all, 5, 40);
    assert_eq!(joiner.root_at_cut(&c40, &mut s), Err(RootError::Pending));
    assert_eq!(joiner.refresh_wanted(), Some(c40.clone()));
    let (mut good, mut gs) = reference(48);
    let r40 = good.root_at_cut(&c40, &mut gs).expect("the donor's root");
    assert_eq!(joiner.finalize(&FinalCut { cut: c40.clone(), root: r40, voters: vec![] }, &mut s), Finalized::NotReady);
    // The refresh: an import at the wanted cut.
    let refresh = import_from(&mut good, &mut gs, &c40);
    import_until_done(&mut joiner, &mut s, &refresh, 48);
    assert_eq!(joiner.refresh_wanted(), None);
    assert_eq!(joiner.root_at_cut(&c40, &mut s), Ok(r40));
    assert_eq!(joiner.finalize(&FinalCut { cut: c40, root: r40, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(joiner.faults(), f0);
}

// ---- the apply order within a frame (world-model.md 8.1; @coordinator-opus's ruling) ----------------

/// By phase, then in agreed order within a phase, and nothing dropped. There are enough entries that a sort that is
/// not stable would reorder those of one phase (@engine-architect).
#[test]
fn apply_order_is_by_phase_then_agreed_order() {
    let keys = TestKeys::new(9, 1);
    let mut author = EntryBuilder::new(&keys, 0);
    let entries: Vec<SignedEntry> = (0..256u32)
        .map(|i| {
            let class = if i % 3 == 0 || i % 7 == 0 { Class::Input } else { Class::Edit };
            author.next(class, Frame(1), Bytes::from(i.to_le_bytes().to_vec()))
        })
        .collect();
    let seqs = |order: Vec<&SignedEntry>| order.iter().map(|e| e.entry.seq).collect::<Vec<_>>();
    let (inputs, edits): (Vec<&SignedEntry>, Vec<&SignedEntry>) =
        entries.iter().partition(|e| e.entry.class == Class::Input);
    let want = seqs(inputs.into_iter().chain(edits).collect());
    assert_eq!(seqs(apply_order(&entries, MockWorld::phase)), want);
    assert_eq!(seqs(apply_order(&entries, |_| Phase::First)), seqs(entries.iter().collect()), "one phase: agreed");
}

/// Within a frame the mock's inputs apply before its edits, whatever their agreed order. An edit and an input stamped
/// in the same frame teleport one ball to two places, and in either agreed order the edit's place stands. A cut's root
/// over the frame is the live one, and finalize finds that the frame stepped exactly the cut's entries, so it does
/// not re-base the live state on the floor.
#[test]
fn a_frame_applies_its_inputs_before_its_edits() {
    let (by_edit, by_input) = ([2.0, 3.0, 0.0], [-2.0, 3.0, 0.0]);
    let run = |input_author: usize| {
        let keys = TestKeys::new(9, 2);
        let mut authors = [EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1)];
        let ops = |ops: &[MockOp]| Bytes::from(encode(ops));
        let teleport = |pos| ops(&[MockOp::Teleport { id: id(10), pos }]);
        let entries = vec![
            authors[0].next(Class::Edit, Frame(0), ops(&[ball(10, 0.0, 3.0)])),
            authors[input_author].next(Class::Input, Frame(3), teleport(by_input)),
            authors[1 - input_author].next(Class::Edit, Frame(3), teleport(by_edit)),
        ];
        let mut s = Source::default();
        entries.iter().cloned().for_each(|e| s.add(e));
        let mut r = replica();
        r.advance(Frame(16), &mut s);
        let c8 = cut(&entries, 1, 8);
        let live = r.grid_root(Frame(8)).expect("live");
        assert_eq!(r.root_at_cut(&c8, &mut s), Ok(live));
        assert_eq!(r.finalize(&FinalCut { cut: c8, root: live, voters: vec![] }, &mut s), Finalized::Agreed);
        assert_eq!((r.frame(), r.faults()), (Frame(16), 0), "no re-base on the floor");
        r.world().position(id(10)).expect("the ball")
    };
    let (a, b) = (run(0), run(1));
    assert_eq!(a, b, "either agreed order");
    assert!((a[0] - by_edit[0]).abs() < 0.01 && a[2].abs() < 0.01, "the edit's place stands: {a:?}");
}

/// `agreed_state` is the world model's state at `Cv` (@engine-architect, for pe-api's
/// `WorldSource::final_`). There is none before the first agreed finalize. A finalize that diverges leaves it at the
/// last agreed cut, though the floor moves on, and the finalize that agrees after rung 1's repair moves it.
#[test]
fn the_agreed_state_is_cv_s() {
    assert!(replica().agreed_state().is_none());
    let (mut good, _) = reference(48);
    let (mut bad, mut s, c32, r32, _) = diverged_at_32();
    let (frame, state) = bad.agreed_state().expect("Cv at 16");
    assert_eq!((frame, bad.floor_frame()), (Frame(16), Frame(32)), "not the floor's");
    assert_eq!(Some(state.root()), good.grid_root(Frame(16)));
    assert_eq!(bad.replay_to(&c32, &mut s), Ok(r32));
    assert_eq!(bad.finalize(&FinalCut { cut: c32, root: r32, voters: vec![] }, &mut s), Finalized::Agreed);
    let (frame, state) = bad.agreed_state().expect("Cv at 32");
    assert_eq!((frame, state.root()), (Frame(32), r32));
}

/// `saved_at_cut` (S2 v1.13; the S7 merge job's diff base) is my own state at a cut where I hold a root: none before
/// I take one, then the state I voted, and once the cut is final, the one `agreed_state` reports. Another cut at the
/// same frame isn't one I hold, and below the floor there is none.
#[test]
fn saved_at_cut_is_my_own_state_at_a_cut_i_hold() {
    let all = scene();
    let (mut r, mut s) = reference(48);
    let root = |a: &Arc<dyn std::any::Any + Send + Sync>| a.downcast_ref::<MockWorld>().expect("the mock's").root();
    let c16 = cut(&all, 2, 16);
    assert!(r.saved_at_cut(&c16).is_none(), "no root of mine at 16 yet");
    let r16 = r.root_at_cut(&c16, &mut s).expect("my root at 16");
    assert_eq!(r.saved_at_cut(&c16).map(|a| root(&a)), Some(r16), "the state I voted");
    assert_eq!(r.finalize(&FinalCut { cut: c16.clone(), root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    let (frame, agreed) = r.agreed_state().expect("Cv at 16");
    assert_eq!((frame, r.saved_at_cut(&c16).map(|a| root(&a))), (Frame(16), Some(agreed.root())));
    let other = Cut { at: CutRef { height: 3, ..c16.at }, heads: c16.heads.clone() };
    assert!(r.saved_at_cut(&other).is_none(), "a cut at 16 I hold no root for");
    let c32 = cut(&all, 4, 32);
    let r32 = r.root_at_cut(&c32, &mut s).expect("my root at 32");
    assert_eq!(r.finalize(&FinalCut { cut: c32.clone(), root: r32, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(r.floor_frame(), Frame(32));
    assert!(r.saved_at_cut(&c16).is_none(), "below the floor");
    assert_eq!(r.saved_at_cut(&c32).map(|a| root(&a)), Some(r32));
}

/// At a cut where my finalize diverged, `saved_at_cut` is my own diverged state, not the agreed one: the base
/// `import_at_cut` patches a repair onto there. So a diff taken against it and imported reaches the target, and the
/// import's root check holds.
#[test]
fn saved_at_cut_at_a_diverged_cut_is_my_state_the_import_patches_onto() {
    let (mut bad, mut s, c32, r32, mine) = diverged_at_32();
    assert_ne!(mine, r32);
    let saved = bad.saved_at_cut(&c32).expect("my diverged state at 32");
    assert_eq!(saved.downcast_ref::<MockWorld>().expect("the mock's").root(), mine, "mine, not the agreed root");
    let (mut good, mut gs) = reference(48);
    let import = import_from(&mut good, &mut gs, &c32);
    assert_eq!(import_until_done(&mut bad, &mut s, &import, 48).0, r32, "the repair checks onto that base");
}

/// A fork (logic.md 10.4.1) at `Cv` steps exactly as the live replica did from there: fed the entries stamped at or
/// after `Cv`'s frame, it reaches the live roots at every later cut frame, bit for bit, because its physics is rebuilt
/// from `Cv`'s canonical transfer, contacts and velocities included (@vdw-physics). Forking leaves the
/// live replica as it was, and there is no fork before the first agreed finalize.
#[test]
fn a_fork_at_cv_steps_exactly_as_the_live_replica_did() {
    let config = || {
        let clock = Arc::new(MockClock::new(SimRate::DEFAULT));
        let mut c = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), clock);
        c.cut_every = K;
        c
    };
    let (mut live, mut s) = reference(48);
    assert!(live.fork_at_agreed(config()).is_none(), "no Cv yet");
    let all = scene();
    let c16 = cut(&all, 2, 16);
    let r16 = live.live_root(Frame(16)).expect("live");
    assert_eq!(live.root_at_cut(&c16, &mut s), Ok(r16));
    assert_eq!(live.finalize(&FinalCut { cut: c16, root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    let before = roots(&mut live, 48);
    let mut fork = live.fork_at_agreed(config()).expect("a fork at Cv");
    assert_eq!(fork.frame(), Frame(16));
    let agreed = |r: &ReplicaImpl<MockWorld>| r.agreed_state().map(|(f, w)| (f, w.root()));
    assert_eq!((fork.faults(), agreed(&fork)), (0, agreed(&live)), "no faults, and the parent's agreed state");
    let mut later = Source::default();
    all.iter().filter(|e| e.entry.stamp.0 >= 16).cloned().for_each(|e| later.add(e));
    fork.advance(Frame(48), &mut later);
    assert_eq!(fork.faults(), 0);
    let expected: Vec<(u64, Hash)> = before.iter().filter(|(f, _)| *f >= 16).copied().collect();
    assert_eq!(roots(&mut fork, 48), expected, "the fork's roots are the live ones");
    assert_eq!(roots(&mut live, 48), before, "forking leaves the live replica as it was");
}

// ---- the world's settings on import (world-model.md 6.6; @coordinator-opus) --------------------------

/// A replica of `world`, at its rate, that had every entry from the start, run to `to`.
fn reference_in(world: MockWorld, to: u64) -> (ReplicaImpl<MockWorld>, Source) {
    let rate = world.settings().rate;
    let mut config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock::new(rate)));
    config.cut_every = K;
    let mut r = ReplicaImpl::new(world, config).expect("a replica");
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    r.advance(Frame(to), &mut s);
    (r, s)
}

/// A world whose gravity and origin are not the defaults, imported by a default joiner (@coordinator-opus, item 6). Besides the rate, which a joiner never adopts (the next test), gravity and origin are every
/// simulation setting an M1 world may choose (world-model.md 6.6), so this is item 6's "every setting non-default"
/// test for the replica. The joiner's new physics world takes them from the imported world, not from its own
/// construction, so the import checks and the joiner steps on with the host's roots. When a transient fault then
/// diverges the joiner, rung 1's replay re-simulates with the imported settings and agrees with the host again. An
/// import without the config record keeps the joiner's own settings, and the root check refuses it.
#[test]
fn a_joiner_takes_gravity_and_origin_from_the_world_it_imports_and_rung_one_agrees_with_the_host() {
    let origin = Pos::ORIGIN.checked_add(Offset([40.0, 0.0, -25.0])).expect("an origin");
    let host_world = MockWorld::new(DomainId(0), SimRate::DEFAULT).with_settings([0.0, -3.0, 0.0], origin);
    let (mut host, mut hs) = reference_in(host_world, 64);
    let c32 = cut(&scene(), 4, 32);
    let import = import_from(&mut host, &mut hs, &c32);
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    // The joiner's S3 held these entries before it joined: no change to report below its floor.
    s.take_changed_from();
    let mut joiner = replica();
    let before = (joiner.frame(), joiner.world().root());
    let mut no_config = import.clone();
    no_config.records.retain(|r| r.key != LeafKey::Config);
    let got = joiner.import_at_cut(&GroupSel::Domain, no_config, &mut s);
    assert!(matches!(got, Err(ImportError::RootMismatch { .. })), "my own settings are not the world's: {got:?}");
    assert_eq!((joiner.frame(), joiner.world().root()), before, "the live state is unchanged");
    assert_eq!(joiner.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(import.target_root));
    assert_eq!(joiner.world().settings(), host.world().settings(), "the host's gravity and origin");
    let fc32 = FinalCut { cut: c32, root: import.target_root, voters: vec![] };
    assert_eq!(joiner.finalize(&fc32, &mut s), Finalized::Agreed);
    joiner.world().glitch_at(Frame(36));
    joiner.advance(Frame(48), &mut s);
    let (c40, r40) = (cut(&scene(), 5, 40), host.grid_root(Frame(40)).expect("live"));
    let fc40 = FinalCut { cut: c40.clone(), root: r40, voters: vec![] };
    let Finalized::Diverged { mine } = joiner.finalize(&fc40, &mut s) else { panic!("the glitch shows at 40") };
    assert_ne!(mine, r40);
    assert_eq!(joiner.replay_to(&c40, &mut s), Ok(r40), "rung 1 re-simulates with the imported settings");
    assert_eq!(joiner.finalize(&fc40, &mut s), Finalized::Agreed);
    joiner.advance(Frame(64), &mut s);
    let from_40 = |r: &mut ReplicaImpl<MockWorld>| roots(r, 64).into_iter().filter(|r| r.0 >= 40).collect::<Vec<_>>();
    assert_eq!(from_40(&mut joiner), from_40(&mut host), "the host's roots from the repaired cut on");
    assert_eq!(joiner.faults(), 0);
}

/// A world runs at one rate (@coordinator-opus, item 3): a 30 Hz world's state imported by a 60 Hz
/// joiner is `RateMismatch`, a fault to report and never a rate to adopt, and the joiner's live state is unchanged.
#[test]
fn an_import_of_a_world_at_another_rate_is_refused_and_changes_nothing() {
    let thirty = SimRate::new(30).expect("30 Hz");
    let (mut host, mut hs) = reference_in(MockWorld::new(DomainId(0), thirty), 48);
    let c32 = cut(&scene(), 4, 32);
    let import = import_from(&mut host, &mut hs, &c32);
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut joiner = replica();
    joiner.advance(Frame(8), &mut s);
    let live = (joiner.frame(), roots(&mut joiner, 8), joiner.world().root());
    let got = joiner.import_at_cut(&GroupSel::Domain, import, &mut s);
    assert_eq!(got, Err(ImportError::RateMismatch { world: thirty, mine: SimRate::DEFAULT }));
    assert_eq!((joiner.frame(), roots(&mut joiner, 8), joiner.world().root()), live, "the live state is unchanged");
    assert_eq!(joiner.world().settings().rate, SimRate::DEFAULT);
}

// ---- the change records (S5 v1.5) ------------------------------------------------------------------------------

/// A reader of the frame views, as pe-render's notices and WorldApi's `watch` read them (S5 v1.5): each entry's
/// newest record, told once `final_frame` passes its frame. View by view, it checks that `final_frame` never goes
/// back and that no record of an entry arrives after its verdict was told.
#[derive(Default)]
struct Reader {
    last: Option<Arc<FrameView>>,
    final_frame: Option<Frame>,
    newest: BTreeMap<EntryRef, StepRecord>,
    told: BTreeMap<EntryRef, Outcome>,
    /// How many records of each entry arrived, and how many of them were `Unknown`.
    records: BTreeMap<EntryRef, u32>,
    unknowns: BTreeMap<EntryRef, u32>,
    /// Each health the views showed, in order, repeats dropped.
    health: Vec<Health>,
}

impl Reader {
    /// Read the replica's view, if it published one since the last read.
    fn read(&mut self, r: &ReplicaImpl<MockWorld>) {
        let v = r.view();
        if self.last.as_ref().is_some_and(|l| Arc::ptr_eq(l, &v)) {
            return;
        }
        assert!(
            v.final_frame >= self.final_frame,
            "final_frame went back: {:?} to {:?}",
            self.final_frame,
            v.final_frame
        );
        for c in &v.changes {
            assert!(!self.told.contains_key(&c.entry), "a record after its verdict was told: {c:?}");
            *self.records.entry(c.entry).or_default() += 1;
            if matches!(c.outcome, Outcome::Unknown { .. }) {
                *self.unknowns.entry(c.entry).or_default() += 1;
            }
            self.newest.insert(c.entry, c.clone());
        }
        self.final_frame = v.final_frame;
        if let Some(ff) = v.final_frame {
            for (id, c) in self.newest.iter().filter(|(_, c)| c.frame < ff) {
                self.told.entry(*id).or_insert_with(|| c.outcome.clone());
            }
        }
        if self.health.last() != Some(&v.health) {
            self.health.push(v.health);
        }
        self.last = Some(v);
    }
}

/// The verdict the good replica gave `e`.
fn verdict(good: &ReplicaImpl<MockWorld>, e: &SignedEntry) -> Option<Outcome> {
    good.outcome(&e.id()).map(|o| o.1)
}

/// A late entry stepped live and then left out by the final cut (S5 v1.5; @coordinator-opus): the
/// reader has its `Dropped` record before `final_frame` passes its frame, and never a verdict for it. Every entry of
/// the cut is told the clean replica's verdict, once `final_frame` passes it and not before.
#[test]
fn a_late_entry_the_final_cut_leaves_out_reads_dropped_before_final_frame_passes() {
    let (mut clean, _) = reference(48);
    let quorum = clean.grid_root(Frame(24)).expect("live");
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut a = replica();
    let mut reader = Reader::default();
    a.advance(Frame(48), &mut s);
    reader.read(&a);
    assert_eq!((reader.final_frame, &reader.health[..]), (None, &[Health::Agreed][..]), "nothing final yet");
    let keys = TestKeys::new(7, 3);
    let late = EntryBuilder::new(&keys, 2).next(Class::Edit, Frame(20), Bytes::from(encode(&[ball(13, 2.0, 1.0)])));
    s.add(late.clone());
    a.advance(Frame(48), &mut s);
    reader.read(&a);
    assert!(matches!(reader.newest[&late.id()].outcome, Outcome::Applied { .. }), "stepped live");
    void(&mut s, &late, Frame(20));
    let fc24 = FinalCut { cut: cut(&scene(), 3, 24), root: quorum, voters: vec![] };
    assert_eq!(a.finalize(&fc24, &mut s), Finalized::Agreed);
    a.advance(Frame(49), &mut s);
    reader.read(&a);
    assert_eq!(reader.final_frame, Some(Frame(24)));
    assert_eq!(reader.told.get(&late.id()), Some(&Outcome::Dropped { reason: VoidReason::Late }));
    for e in scene() {
        let want = (e.entry.stamp < Frame(24)).then(|| verdict(&clean, &e)).flatten();
        assert_eq!(reader.told.get(&e.id()), want.as_ref(), "the entry at {:?}", e.entry.stamp);
    }
    assert_eq!(reader.health, vec![Health::Agreed]);
}

/// A replica whose world glitches at 20, so its root differs from the quorum's at 32, read from its first view.
fn diverged_at_32_read() -> (ReplicaImpl<MockWorld>, Source, FinalCut, Reader) {
    let all = scene();
    let (mut good, _) = reference(48);
    let mut s = Source::default();
    all.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    world.glitch_at(Frame(20));
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    let mut bad = ReplicaImpl::new(world, config).expect("a replica");
    bad.set_budget(Duration::from_secs(10));
    let mut reader = Reader::default();
    bad.advance(Frame(48), &mut s);
    reader.read(&bad);
    let fc16 = FinalCut { cut: cut(&all, 2, 16), root: good.grid_root(Frame(16)).expect("live"), voters: vec![] };
    assert_eq!(bad.finalize(&fc16, &mut s), Finalized::Agreed);
    let fc32 = FinalCut { cut: cut(&all, 4, 32), root: good.grid_root(Frame(32)).expect("live"), voters: vec![] };
    assert!(matches!(bad.finalize(&fc32, &mut s), Finalized::Diverged { .. }), "the glitch shows at 32");
    bad.advance(Frame(49), &mut s);
    reader.read(&bad);
    // While it repairs, final_frame waits at the last agreed cut, and the view says so.
    assert_eq!(reader.final_frame, Some(Frame(16)), "it waits at the last agreed cut");
    assert_eq!(reader.health, vec![Health::Agreed, Health::Repairing { since: Frame(32) }]);
    let repairing: Vec<_> = all.iter().filter(|e| (16..32).contains(&e.entry.stamp.0)).collect();
    assert!(!repairing.is_empty() && repairing.iter().all(|e| !reader.told.contains_key(&e.id())));
    (bad, s, fc32, reader)
}

/// Rung 1 on a deliberately diverged replica (S5 v1.5; @coordinator-opus): the replay from my last
/// agreed cut re-steps the entries above it, and their records come before `final_frame` passes them, so no reader
/// ever had a verdict below `final_frame` other than the good replica's.
#[test]
fn after_rung_one_no_reader_ever_had_a_wrong_verdict_below_final_frame() {
    let (good, _) = reference(48);
    let (mut bad, mut s, fc32, mut reader) = diverged_at_32_read();
    let above: Vec<_> = scene().into_iter().filter(|e| (16..32).contains(&e.entry.stamp.0)).collect();
    let before: Vec<u32> = above.iter().map(|e| reader.records[&e.id()]).collect();
    assert_eq!(bad.replay_to(&fc32.cut, &mut s), Ok(fc32.root));
    assert_eq!(bad.finalize(&fc32, &mut s), Finalized::Agreed);
    bad.advance(Frame(50), &mut s);
    reader.read(&bad);
    assert_eq!(reader.final_frame, Some(Frame(32)));
    assert_eq!(reader.health.last(), Some(&Health::Agreed));
    for (e, n) in above.iter().zip(before) {
        assert!(reader.records[&e.id()] > n, "the replay re-recorded the entry at {:?}", e.entry.stamp);
    }
    for e in scene().iter().filter(|e| e.entry.stamp < Frame(32)) {
        assert_eq!(reader.told.get(&e.id()), verdict(&good, e).as_ref(), "the entry at {:?}", e.entry.stamp);
    }
}

/// Rung 2 on a deliberately diverged replica (S5 v1.5; @coordinator-opus): the import replaces the
/// state the entries above my last agreed cut were stepped on, so each of them reads `Unknown`, repaired at the cut,
/// exactly once, before `final_frame` passes it. S3 had trimmed the frame of one of them (21), and the cut's heads
/// still name it. The entries below my last agreed cut keep their verdicts.
#[test]
fn after_rung_two_each_affected_entry_reads_unknown_exactly_once() {
    let (mut good, mut gs) = reference(48);
    let (mut bad, mut s, fc32, mut reader) = diverged_at_32_read();
    s.trim_below(Frame(24));
    assert_eq!(bad.replay_to(&fc32.cut, &mut s), Err(RootError::NotKept), "rung 1 cannot: rung 2 is due");
    let import = import_from(&mut good, &mut gs, &fc32.cut);
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, import.clone(), &mut s), Ok(fc32.root));
    assert_eq!(bad.import_at_cut(&GroupSel::Domain, import, &mut s), Ok(fc32.root), "asked again, at once");
    assert_eq!(bad.finalize(&fc32, &mut s), Finalized::Agreed);
    bad.advance(Frame(50), &mut s);
    reader.read(&bad);
    assert_eq!(reader.final_frame, Some(Frame(32)));
    assert_eq!(reader.health.last(), Some(&Health::Agreed));
    let repaired = Outcome::Unknown { repaired_at: fc32.cut.at };
    for e in scene() {
        let (id, f) = (e.id(), e.entry.stamp.0);
        match f {
            0..16 => assert_eq!(reader.told.get(&id), verdict(&good, &e).as_ref(), "the entry at {f}"),
            16..32 => {
                assert_eq!(reader.told.get(&id), Some(&repaired), "the entry at {f}");
                assert_eq!(reader.unknowns.get(&id), Some(&1), "the entry at {f}: once");
            }
            _ => assert_eq!(reader.told.get(&id), None, "the entry at {f} is past final_frame"),
        }
    }
}

/// A replica that had the scene and `extra` from the start, run to `to`: the quorum's roots for a cut over them.
fn clean_with(extra: &[SignedEntry], to: u64) -> ReplicaImpl<MockWorld> {
    let mut s = Source::default();
    scene().into_iter().chain(extra.iter().cloned()).for_each(|e| s.add(e));
    let mut r = replica();
    r.advance(Frame(to), &mut s);
    r
}

/// A replica over the scene and `extra`, run to 48 and read from its first view.
fn stepped_with(extra: &[SignedEntry]) -> (ReplicaImpl<MockWorld>, Source, Reader) {
    let mut s = Source::default();
    scene().into_iter().chain(extra.iter().cloned()).for_each(|e| s.add(e));
    let mut a = replica();
    let mut reader = Reader::default();
    a.advance(Frame(48), &mut s);
    reader.read(&a);
    (a, s, reader)
}

/// S3 voids `e` at the cut going final: absent from `entries_at` from then on, with `reason` if the cut includes it.
fn s3_voids(s: &mut Source, e: &SignedEntry, reason: Option<VoidReason>) {
    s.entries.get_mut(&e.entry.stamp).expect("stamped").retain(|x| x.id() != e.id());
    if let Some(r) = reason {
        s.voided.insert(e.id(), r);
    }
    s.changed = Some(e.entry.stamp);
}

/// A dropped entry reads S3's reason (@design-reviewer's Medium on f13cd045): the cut at 24 includes a back-stamped
/// entry (seq 2 stamped 16, after seq 1 stamped 18), S3 voids it as `BackStamped`, and the record copies that.
#[test]
fn a_dropped_entry_reads_the_reason_s3_voided_it_for() {
    let keys = TestKeys::new(7, 3);
    let mut x = EntryBuilder::new(&keys, 2);
    let first = x.next(Class::Edit, Frame(18), Bytes::from(encode(&[ball(14, 2.0, 1.0)])));
    let back = x.next(Class::Edit, Frame(16), Bytes::from(encode(&[ball(15, -2.0, 1.0)])));
    let quorum = clean_with(std::slice::from_ref(&first), 48).grid_root(Frame(24)).expect("live");
    let (mut a, mut s, mut reader) = stepped_with(&[first.clone(), back.clone()]);
    assert!(matches!(reader.newest[&back.id()].outcome, Outcome::Applied { .. }), "stepped live");
    let mut all = scene();
    all.extend([first.clone(), back.clone()]);
    let c24 = cut(&all, 3, 24);
    assert!(c24.includes(&back.entry.chain, back.entry.seq), "the cut includes the back-stamped entry");
    s3_voids(&mut s, &back, Some(VoidReason::BackStamped));
    assert_eq!(a.finalize(&FinalCut { cut: c24, root: quorum, voters: vec![] }, &mut s), Finalized::Agreed);
    a.advance(Frame(49), &mut s);
    reader.read(&a);
    assert_eq!(reader.final_frame, Some(Frame(24)));
    assert_eq!(reader.told.get(&back.id()), Some(&Outcome::Dropped { reason: VoidReason::BackStamped }));
    assert!(matches!(reader.told.get(&first.id()), Some(Outcome::Applied { .. })), "its chain's first entry applies");
}

/// A pending entry reads `Late` whatever this replica saw of its chain (@design-reviewer's e1/e2 case on f13cd045):
/// seq 2 is stamped 20 after seq 1 at 28, so the cut at 24 can't include seq 1, nor seq 2. S3 holds seq 2 pending,
/// and voids it as `Late` once a later cut includes both, since judge tests late first. Every honest replica says
/// `Late`, whether or not its present had reached 28 and stepped seq 1.
#[test]
fn a_pending_entry_reads_late_whatever_this_replica_saw_of_its_chain() {
    let keys = TestKeys::new(7, 3);
    let mut y = EntryBuilder::new(&keys, 2);
    let e1 = y.next(Class::Edit, Frame(28), Bytes::from(encode(&[ball(14, 2.0, 1.0)])));
    let e2 = y.next(Class::Edit, Frame(20), Bytes::from(encode(&[ball(15, -2.0, 1.0)])));
    let quorum = reference(48).0.grid_root(Frame(24)).expect("live");
    let (mut a, mut s, mut reader) = stepped_with(&[e1.clone(), e2.clone()]);
    assert!(reader.newest.contains_key(&e1.id()) && reader.newest.contains_key(&e2.id()), "both stepped live");
    let c24 = cut(&scene(), 3, 24);
    assert!(!c24.includes(&e2.entry.chain, e2.entry.seq), "pending: the cut can't include it");
    s3_voids(&mut s, &e2, None);
    assert_eq!(a.finalize(&FinalCut { cut: c24, root: quorum, voters: vec![] }, &mut s), Finalized::Agreed);
    a.advance(Frame(49), &mut s);
    reader.read(&a);
    assert_eq!(reader.told.get(&e2.id()), Some(&Outcome::Dropped { reason: VoidReason::Late }));
    assert_eq!(reader.told.get(&e1.id()), None, "28 is past final_frame");
}

// ---- a root steps exactly S3's answer for its cut (S3 v1.4) --------------------------------------------------------

/// S3 v1.4 (@coordinator-opus, after @harness-eng's pipelined-void repro): a root at a cut, and rung 1's
/// replay to it, step exactly what `entries_for_cut` answers for that cut, frame by frame and in its order, where
/// `entries_at` holds more (a ball the cut includes but its ancestry voids), less (a push only the answer holds) or the
/// same entries in another order (two teleports of one ball in one frame, so the last one decides where it ends).
#[test]
fn a_root_at_a_cut_steps_exactly_what_s3_answers_for_that_cut() {
    let keys = TestKeys::new(7, 2);
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let edit = |ops: &[MockOp]| Bytes::from(encode(ops));
    let ground = MockOp::Spawn {
        id: id(1),
        kind: BodyKind::Static,
        shape: ShapeRow::Box { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half_extents: [10.0, 0.5, 10.0] },
        pos: [0.0, -0.5, 0.0],
    };
    let g = a.next(Class::Edit, Frame(0), edit(&[ground]));
    let b10 = a.next(Class::Edit, Frame(2), edit(&[ball(10, 0.0, 1.0)]));
    let b11 = b.next(Class::Edit, Frame(3), edit(&[ball(11, 0.3, 2.0)]));
    let push = a.next(Class::Edit, Frame(6), edit(&[MockOp::Push { id: id(10), impulse: [0.4, 0.0, 0.0] }]));
    let to_p = b.next(Class::Edit, Frame(12), edit(&[MockOp::Teleport { id: id(10), pos: [1.0, 1.5, 0.0] }]));
    let to_q = a.next(Class::Edit, Frame(12), edit(&[MockOp::Teleport { id: id(10), pos: [-1.0, 2.5, 0.0] }]));
    let all = [g.clone(), b10.clone(), b11.clone(), push.clone(), to_p.clone(), to_q.clone()];
    let (c8, c16) = (cut(&all, 1, 8), cut(&all, 2, 16));
    // This member's prediction: every entry but the push, which its S3 holds without predicting it.
    let mut s = Source::default();
    for e in [&g, &b10, &b11, &to_p, &to_q] {
        s.add(e.clone());
    }
    let reversed: Vec<SignedEntry> = s.entries_at(Frame(12)).expect("kept").iter().rev().cloned().collect();
    let answer =
        BTreeMap::from([(Frame(0), vec![g]), (Frame(2), vec![b10]), (Frame(6), vec![push]), (Frame(12), reversed)]);
    s.for_cut = Some(answer.clone());
    let mut r = replica();
    r.advance(Frame(17), &mut s);
    let root = r.root_at_cut(&c16, &mut s).expect("a root");
    // The reference steps the answer live: a source whose `entries_at` holds exactly it, in its order.
    let mut want = Source { entries: answer, ..Source::default() };
    let mut w = replica();
    w.advance(Frame(17), &mut want);
    assert_eq!(Some(root), w.grid_root(Frame(16)), "the root is the answer's");
    assert_ne!(Some(root), r.grid_root(Frame(16)), "the live history, from entries_at, differs");
    // Rung 1 replays from `Cv` with the answer too: the answer's state at 8 becomes `Cv`, then the replay to 16.
    let r8 = r.root_at_cut(&c8, &mut s).expect("a root at 8");
    assert_eq!(r.finalize(&FinalCut { cut: c8, root: r8, voters: vec![] }, &mut s), Finalized::Agreed);
    assert_eq!(r.replay_to(&c16, &mut s), Ok(root), "rung 1's replay steps the answer too");
}

// ---- a vote's re-step resumes from a held root (replica.md 5.3; was O13) -------------------------------------------

/// The scene with a third author's push at 10 that no cut covers, run to `to`. The push stays in S3's live view, so
/// every cut's first difference is frame 10: the shape of the finality stall, where entries void in every cut's
/// history stayed in the live view until a final cut voided them.
fn with_push_at_10(to: u64) -> (ReplicaImpl<MockWorld>, Source, SignedEntry) {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let keys = TestKeys::new(7, 3);
    let push = Bytes::from(encode(&[MockOp::Push { id: id(10), impulse: [0.2, 0.0, 0.0] }]));
    let late = EntryBuilder::new(&keys, 2).next(Class::Edit, Frame(10), push);
    s.add(late.clone());
    let mut r = replica();
    r.advance(Frame(to), &mut s);
    (r, s, late)
}

/// The frames `root_at_cut` re-stepped for one vote, and its root.
fn vote(r: &mut ReplicaImpl<MockWorld>, s: &mut Source, cut: &Cut) -> (u64, Hash) {
    let before = r.scratch().frames;
    let root = r.root_at_cut(cut, s).expect("a root");
    (r.scratch().frames - before, root)
}

/// In the stall's shape, each vote after the first resumes from my root held at the previous voted cut and re-steps
/// one cut interval, not the distance from the first difference, which grows with each cut. Every root is the full
/// re-step's: that of a replica that never had the push. A final cut that voids the push then moves the floor, and
/// a vote after it starts from the new floor (5.3).
#[test]
fn a_vote_resumes_from_the_root_held_at_the_previous_cut() {
    let (mut clean, _) = reference(112);
    let (mut a, mut s, late) = with_push_at_10(112);
    assert_ne!(a.grid_root(Frame(96)), clean.grid_root(Frame(96)), "the push moves the scene");
    let all = scene();
    let mut costs = Vec::new();
    for (h, f) in (16..=96).step_by(K as usize).enumerate() {
        let (cost, root) = vote(&mut a, &mut s, &cut(&all, h as u64 + 2, f));
        assert_eq!(Some(root), clean.grid_root(Frame(f)), "the root at {f}");
        costs.push(cost);
    }
    assert!((6..=16).contains(&costs[0]), "the first re-steps from a keyframe at or before 10: {costs:?}");
    assert!(costs[1..].iter().all(|&c| c == K), "the others one cut interval each: {costs:?}");
    // S3 voids the push as the cut at 24 goes final: the floor moves there, and the live history is re-based on it.
    void(&mut s, &late, Frame(10));
    let quorum = clean.grid_root(Frame(24)).expect("live");
    let fin = FinalCut { cut: cut(&all, 3, 24), root: quorum, voters: vec![] };
    assert_eq!(a.finalize(&fin, &mut s), Finalized::Agreed);
    a.advance(Frame(112), &mut s);
    let (_, root) = vote(&mut a, &mut s, &cut(&all, 13, 104));
    assert_eq!(Some(root), clean.grid_root(Frame(104)));
    assert_eq!(a.grid_root(Frame(112)), clean.grid_root(Frame(112)));
}

/// A vote resumes only from a held root whose cut's entries up to its frame are the new cut's (5.3). The cut at 24
/// covers the push at 10 and the cuts at 16 and 32 do not, so the root at 32 resumes from the one held at 16, not
/// from the newer one at 24, and it is the full re-step's.
#[test]
fn a_vote_never_resumes_from_a_held_root_with_other_entries() {
    let (mut clean, _) = reference(48);
    let (mut a, mut s, late) = with_push_at_10(48);
    let all = scene();
    let (_, at_16) = vote(&mut a, &mut s, &cut(&all, 2, 16));
    assert_eq!(Some(at_16), clean.grid_root(Frame(16)));
    let mut covered = all.clone();
    covered.push(late);
    let (cost, at_24) = vote(&mut a, &mut s, &cut(&covered, 3, 24));
    assert_eq!((cost, Some(at_24)), (0, a.grid_root(Frame(24))), "the live history is exactly the cut at 24's");
    let (cost, at_32) = vote(&mut a, &mut s, &cut(&all, 4, 32));
    assert_eq!(Some(at_32), clean.grid_root(Frame(32)));
    assert_eq!(cost, 16, "from the root held at 16");
}

/// A vote resumes only from a root held at a grid frame (5.3; @chunks-reviewer's L2 on 3aa8180d): one held off the
/// grid was saved after its rows were written, which a step through that frame never writes. The vote at 24 resumes
/// from the root held at 16, not from the newer one at 20, off the grid, and it is the full re-step's.
#[test]
fn a_vote_never_resumes_from_a_root_held_off_the_grid() {
    let (mut clean, _) = reference(32);
    let (mut a, mut s, _) = with_push_at_10(32);
    let all = scene();
    let (_, at_16) = vote(&mut a, &mut s, &cut(&all, 2, 16));
    assert_eq!(Some(at_16), clean.grid_root(Frame(16)));
    let (cost, _) = vote(&mut a, &mut s, &cut(&all, 3, 20));
    assert_eq!(cost, 4, "the vote off the grid resumes from the root held at 16");
    let (cost, at_24) = vote(&mut a, &mut s, &cut(&all, 4, 24));
    assert_eq!(Some(at_24), clean.grid_root(Frame(24)));
    assert_eq!(cost, K, "from the root held at 16, not the one at 20");
}

/// In a long stall the replica keeps every voted root but only some snapshots (4.1, was O19): every voted cut of the
/// newest four cut intervals, then two per doubling of age, by the ring's policy over the cut grid. Over 124 votes it
/// never holds more than that bound, each vote still re-steps one cut interval from the previous one, and every root
/// is the full re-step's.
#[test]
fn a_long_stall_holds_logarithmically_many_snapshots() {
    let to = 1000;
    let (mut clean, _) = reference(to);
    let (mut a, mut s, _) = with_push_at_10(to);
    let all = scene();
    let before = a.held_count();
    let young = 4 * K;
    for (h, f) in (16..=to).step_by(K as usize).enumerate() {
        let (cost, root) = vote(&mut a, &mut s, &cut(&all, h as u64 + 2, f));
        assert_eq!(Some(root), clean.grid_root(Frame(f)), "the root at {f}");
        if h > 0 {
            assert_eq!(cost, K, "the vote at {f} resumes from the previous one");
        }
        // The newest five cuts (ages 0 to 4K), then at most two per band of age past them.
        let age = f - 16;
        let bands = if age < young { 0 } else { (age / young).ilog2() as usize + 1 };
        assert!(a.held_count() <= before + 5 + 2 * bands, "{} held at {f}, {bands} bands", a.held_count());
    }
    assert!(a.held_count() <= before + 15, "15 snapshots at most for 124 votes: {}", a.held_count());
}

/// A voted cut whose snapshot was thinned (4.1) has no tree to diff against, so rung 2 fetches every leaf
/// (pe-diverge's ladder), and an import at that cut takes the empty state as its base (6.2): a patch with no records
/// fails there, and the full transfer lands; its root keeps its snapshot through the next vote's thinning. Where the
/// snapshot stays, the same empty patch lands on it.
#[test]
fn an_import_at_a_cut_whose_snapshot_was_thinned_takes_the_full_transfer() {
    let (mut good, mut gs) = reference(112);
    let stalled = || {
        let (mut r, mut s, _) = with_push_at_10(112);
        let all = scene();
        let mut roots = BTreeMap::new();
        for (h, f) in (16..=112).step_by(K as usize).enumerate() {
            let c = cut(&all, h as u64 + 2, f);
            let root = r.root_at_cut(&c, &mut s).expect("a root");
            roots.insert(f, (c, root));
        }
        (r, s, roots)
    };
    let empty = |mut i: CutImport| {
        i.records.clear();
        i.physics = None;
        i
    };
    let (mut a, mut s, roots) = stalled();
    let (c24, r24) = roots[&24].clone();
    assert!(a.tree(&r24).is_none() && a.physics_image(&r24).is_none(), "the snapshot at 24 is thinned");
    assert!(a.tree(&roots[&112].1).is_some(), "the newest stays");
    let full = import_from(&mut good, &mut gs, &c24);
    assert_eq!(full.target_root, r24, "my root at 24 is the donor's");
    let got = a.import_at_cut(&GroupSel::Domain, empty(full.clone()), &mut s);
    assert!(matches!(got, Err(ImportError::RootMismatch { .. })), "no base to patch: {got:?}");
    assert_eq!(import_until_done(&mut a, &mut s, &full, 112).0, r24);
    // The next vote thins the snapshots again, and my import's root keeps its own: an import clears my votes, and its
    // root is kept as my last import's.
    a.advance(Frame(120), &mut s);
    vote(&mut a, &mut s, &cut(&scene(), 15, 120));
    assert!(a.tree(&r24).is_some(), "the imported root keeps its snapshot");
    let (mut b, mut bs, roots) = stalled();
    let (c112, r112) = roots[&112].clone();
    let patch = empty(import_from(&mut good, &mut gs, &c112));
    assert_eq!(patch.target_root, r112);
    assert_eq!(import_until_done(&mut b, &mut bs, &patch, 112).0, r112, "my own snapshot is the base");
}

/// A root split's reference member serves its root at the split's cut while the episode lasts (divergence.md 5,
/// 11.1), so a cut a rung-1 replay was asked for keeps its snapshot as the stall thins the others (4.1). Here the
/// replay at 40 runs from `Cv` at 8 and repairs the live history, and the votes go on to 112.
#[test]
fn a_root_split_s_cut_keeps_its_snapshot_while_the_stall_thins_the_rest() {
    let (mut clean, _) = reference(112);
    let (mut a, mut s, _) = with_push_at_10(112);
    let all = scene();
    let at_8 = clean.grid_root(Frame(8)).expect("live");
    assert_eq!(a.finalize(&FinalCut { cut: cut(&all, 1, 8), root: at_8, voters: vec![] }, &mut s), Finalized::Agreed);
    let mut roots = BTreeMap::new();
    for (h, f) in (16..=112).step_by(K as usize).enumerate() {
        let c = cut(&all, h as u64 + 2, f);
        if f == 40 {
            assert_eq!(a.replay_to(&c, &mut s), clean.grid_root(Frame(40)).ok_or(RootError::NotKept), "rung 1");
        }
        let (_, root) = vote(&mut a, &mut s, &c);
        assert_eq!(Some(root), clean.grid_root(Frame(f)), "the root at {f}");
        roots.insert(f, root);
    }
    assert!(a.tree(&roots[&40]).is_some() && a.physics_image(&roots[&40]).is_some(), "the split's cut is served");
    assert!(a.tree(&roots[&56]).is_none(), "a cut off the alignment is thinned");
}

/// Finalize the cut at `f` with my live root there, which is the cut's when every entry is in: the verdict and the
/// root.
fn finalize_live(r: &mut ReplicaImpl<MockWorld>, s: &mut Source, f: u64) -> (Finalized, Hash) {
    let root = r.grid_root(Frame(f)).expect("live");
    (r.finalize(&FinalCut { cut: cut(&scene(), f / K, f), root, voters: vec![] }, s), root)
}

/// A donor serving a resync or a join from a final cut (S2 v1.9; F3, @diverge-eng's slow-member design v2 S4) keeps
/// that cut's snapshot while it names the root, though finality goes on past `T_keep` (90 frames at 60 Hz) and releases
/// the other finals of that time. The snapshot still answers with the cut's own tree and transfer. Left out, the root
/// goes at the next finalize (a call only records the list) and is never held again. Serving changes no result: a twin
/// that serves nothing gives the same verdicts and roots, and holds exactly one snapshot fewer.
#[test]
fn a_served_final_root_stays_held_past_t_keep_until_it_is_left_out() {
    let (mut a, mut s) = reference(200);
    let (mut b, mut bs) = reference(200);
    let (_, r16) = finalize_live(&mut a, &mut s, 16);
    assert_eq!(finalize_live(&mut b, &mut bs, 16).1, r16);
    let image = a.physics_image(&r16).expect("the floor's image");
    a.set_served(&[r16]);
    assert_eq!(a.served(), [r16]);
    let mut roots = BTreeMap::new();
    for f in (24..=168).step_by(K as usize) {
        let (verdict, root) = finalize_live(&mut a, &mut s, f);
        assert_eq!((verdict, root), finalize_live(&mut b, &mut bs, f), "the cut at {f}");
        roots.insert(f, root);
    }
    assert!(a.tree(&roots[&24]).is_none(), "the final at 24, not served, is released");
    assert!(b.tree(&r16).is_none(), "the twin released the final at 16");
    assert_eq!(a.tree(&r16).map(|t| (t.root(), t.frame())), Some((r16, Frame(16))), "the served cut's own tree");
    assert_eq!(a.physics_image(&r16), Some(image), "and its own transfer");
    assert_eq!(a.held_count(), b.held_count() + 1, "one snapshot more: the served root's");
    a.set_served(&[]);
    assert!(a.tree(&r16).is_some(), "only recorded: kept until the next release");
    assert_eq!(finalize_live(&mut a, &mut s, 176), finalize_live(&mut b, &mut bs, 176));
    assert!(a.tree(&r16).is_none() && a.physics_image(&r16).is_none(), "left out, it is released");
    assert_eq!(a.held_count(), b.held_count());
    a.set_served(&[r16]);
    assert_eq!(finalize_live(&mut a, &mut s, 184), finalize_live(&mut b, &mut bs, 184));
    assert!(a.tree(&r16).is_none(), "a root no longer held is never held again");
}

/// In a finality stall, each vote thins the snapshots of my roots at cuts not final yet (4.1), but a served one stays,
/// and goes at the first vote after a call leaves it out. Every vote's root is the full re-step's, the same as a twin's
/// that serves nothing.
#[test]
fn a_served_root_at_a_cut_not_final_keeps_its_snapshot_through_a_stall() {
    let (mut clean, _) = reference(128);
    let (mut a, mut s, _) = with_push_at_10(128);
    let (mut b, mut bs, _) = with_push_at_10(128);
    let all = scene();
    let mut roots = BTreeMap::new();
    for (h, f) in (16..=112).step_by(K as usize).enumerate() {
        let c = cut(&all, h as u64 + 2, f);
        let (_, root) = vote(&mut a, &mut s, &c);
        assert_eq!(Some(root), clean.grid_root(Frame(f)), "the root at {f}");
        assert_eq!(vote(&mut b, &mut bs, &c).1, root, "the twin's root at {f}");
        if f == 24 {
            a.set_served(&[root]);
        }
        roots.insert(f, root);
    }
    let r24 = roots[&24];
    assert!(b.tree(&r24).is_none(), "the twin's stall thinned the snapshot at 24");
    assert!(a.tree(&r24).is_some() && a.physics_image(&r24).is_some(), "the served one is held");
    assert!(a.tree(&roots[&56]).is_none(), "a cut off the alignment, not served, is thinned");
    a.set_served(&[]);
    let c120 = cut(&all, 15, 120);
    assert_eq!(vote(&mut a, &mut s, &c120).1, vote(&mut b, &mut bs, &c120).1);
    assert!(a.tree(&r24).is_none(), "left out, it goes at the next vote");
}

// ---- collision hits (S5 v1.11) ---------------------------------------------------------------------------------------

/// One published view's hits: the frames they cover (`hits_from` to the view's frame) and the hits.
struct ViewHits {
    from: Option<Frame>,
    frame: Frame,
    hits: Vec<Hit>,
}

/// The hits of `views`, by frame, as a reader that keeps them by frame has them: each view's range is dropped first
/// (a re-step's frames, with or without hits now), then its hits taken, with the re-simulation flag set aside.
fn latest_hits(views: &[ViewHits]) -> BTreeMap<Frame, Vec<Hit>> {
    let mut by_frame: BTreeMap<Frame, Vec<Hit>> = BTreeMap::new();
    for v in views {
        if let Some(from) = v.from {
            by_frame.retain(|f, _| *f < from || *f >= v.frame);
        }
        for h in &v.hits {
            assert!(v.from.is_some_and(|from| (from.0..v.frame.0).contains(&h.frame.0)), "within its range: {h:?}");
            by_frame.entry(h.frame).or_default().push(Hit { resimulated: false, ..*h });
        }
    }
    by_frame
}

/// Advances `r` to each of `presents` in turn, and the hits of each view it published.
fn views_over(r: &mut ReplicaImpl<MockWorld>, s: &mut Source, presents: impl Iterator<Item = u64>) -> Vec<ViewHits> {
    let mut views = Vec::new();
    for n in presents {
        let shown = r.view();
        r.advance(Frame(n), s);
        let v = r.view();
        if !Arc::ptr_eq(&v, &shown) {
            assert!(v.hits.windows(2).all(|w| w[0].frame <= w[1].frame), "in frame order: {:?}", v.hits);
            views.push(ViewHits { from: v.hits_from, frame: v.frame, hits: v.hits.clone() });
        }
    }
    views
}

/// S5 v1.11: each collision hit reaches the view after the step that made it, once, with its frame's time, where the
/// bodies met and the objects that touched. Ball 10 (radius 0.25, from 1 m) lands on the ground first, at about
/// 3.8 m/s; the other balls land after it.
#[test]
fn each_hit_reaches_the_view_after_the_step_that_made_it_once() {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut r = replica();
    let mut all = Vec::new();
    for n in 1..=64u64 {
        r.advance(Frame(n), &mut s);
        let v = r.view();
        assert_eq!(v.frame, Frame(n));
        // Only frame n - 1 was stepped since the last view, for the first time.
        assert_eq!(v.hits_from, Some(Frame(n - 1)));
        assert!(v.hits.iter().all(|h| h.frame == Frame(n - 1) && !h.resimulated), "{:?}", v.hits);
        all.extend(v.hits.iter().copied());
    }
    let first = all.first().copied().expect("a hit");
    assert_eq!(BTreeSet::from([first.a, first.b]), BTreeSet::from([id(1), id(10)]), "{first:?}");
    assert_eq!((first.part_a, first.part_b), (first.a, first.b), "a body of one shape is its own part");
    assert!((1.0f32..5.0).contains(&first.speed), "{first:?}");
    assert!((first.at - Pos::ORIGIN).0[1].abs() < 0.05, "on the ground's top: {first:?}");
    assert!((first.normal[1].abs() - 1.0).abs() < 1e-3, "an upright normal: {first:?}");
    assert_eq!(first.sim_time, MockClock::new(SimRate::DEFAULT).host_time_of(first.frame));
    let bodies: BTreeSet<ObjectId> = all.iter().flat_map(|h| [h.a, h.b]).collect();
    assert!(bodies.contains(&id(11)) && bodies.contains(&id(12)), "the other balls land too: {all:?}");
}

/// S5 v1.11 across a rollback: the frames stepped again after views showed them carry their hits again in the next
/// view, flagged `resimulated`, and a late entry that changes nothing (a spawn of a ball that exists, refused) gives
/// them exactly as before. The frame stepped for the first time in that advance is not flagged.
#[test]
fn a_rollback_carries_the_re_stepped_frames_hits_again_flagged() {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut r = replica();
    let first: Vec<Hit> = views_over(&mut r, &mut s, 1..=40).into_iter().flat_map(|v| v.hits).collect();
    let keys = TestKeys::new(7, 3);
    s.add(EntryBuilder::new(&keys, 2).next(Class::Edit, Frame(5), Bytes::from(encode(&[ball(10, 5.0, 5.0)]))));
    let adv = r.advance(Frame(41), &mut s);
    let k = adv.rolled_back_to.expect("rolled back").0;
    assert!(k <= 5, "{adv:?}");
    let v = r.view();
    assert_eq!(v.hits_from, Some(Frame(k)), "the view covers every frame stepped again");
    let (again, new): (Vec<Hit>, Vec<Hit>) = v.hits.iter().partition(|h| h.frame.0 < 40);
    assert!(again.iter().all(|h| h.resimulated) && new.iter().all(|h| !h.resimulated), "{:?}", v.hits);
    let expected: Vec<Hit> = first.iter().filter(|h| h.frame.0 >= k).map(|h| Hit { resimulated: true, ..*h }).collect();
    assert!(!expected.is_empty(), "the balls land after frame {k}");
    assert_eq!(again, expected);
}

/// S5 v1.11: equal frames give equal hits on every replica. One had every entry from the start; one got the push at
/// 9 and everything after it late, at 40, and rolled back; and one got them late too, at 30, but steps two frames an
/// advance, so it shows no view until it catches up, and the frames it stepped twice meanwhile reach that view once,
/// as their latest step had them. The late replica's first pass has a hit its re-step no longer has (balls 10 and 11
/// at frame 34, before the push moved them): the view after the rollback covers that frame (`hits_from`), so a reader
/// drops it.
#[test]
fn equal_frames_give_equal_hits_on_every_replica() {
    let (mut a, mut sa) = (replica(), Source::default());
    scene().into_iter().for_each(|e| sa.add(e));
    let reference = latest_hits(&views_over(&mut a, &mut sa, 1..=64));
    assert!(reference.len() >= 3, "{reference:?}");

    let (mut b, mut sb) = (replica(), Source::default());
    let mut early = scene();
    let late = early.split_off(3);
    early.into_iter().for_each(|e| sb.add(e));
    let mut views = views_over(&mut b, &mut sb, 1..=40);
    let before = latest_hits(&views);
    assert!(before.iter().any(|(f, h)| reference.get(f) != Some(h)), "without the late entries a frame's differ");
    late.into_iter().for_each(|e| sb.add(e));
    views.extend(views_over(&mut b, &mut sb, 41..=64));
    assert_eq!(latest_hits(&views), reference);

    let (mut c, mut sc) = (replica(), Source::default());
    c.set_budget(Duration::from_millis(1)); // two frames an advance
    let mut early = scene();
    let late = early.split_off(3);
    early.into_iter().for_each(|e| sc.add(e));
    // Behind the present it still shows its world, a view an advance (S2 v1.10, F3's S5 views), two frames each.
    let mut views = views_over(&mut c, &mut sc, std::iter::repeat_n(40, 15)); // to frame 30
    assert_eq!((views.len(), c.view().frame), (15, Frame(30)), "behind: a view an advance");
    late.into_iter().for_each(|e| sc.add(e)); // from frame 9: frames 9 to 29 are stepped again, ball 10 landing
    let resumed = views.len();
    views.extend(views_over(&mut c, &mut sc, std::iter::repeat_n(40, 30)));
    views.extend(views_over(&mut c, &mut sc, 41..=64));
    // A re-simulation publishes nothing until it is back where it was, so the next view covers the frames stepped
    // twice, with their latest steps' hits.
    let back = &views[resumed];
    assert!(
        back.from.is_some_and(|f| f <= Frame(9)),
        "the first view back covers the re-stepped frames: {:?}",
        back.from
    );
    let frames: Vec<Frame> = back.hits.iter().map(|h| h.frame).collect();
    assert!(
        frames.iter().any(|f| (9..30).contains(&f.0)),
        "the first view back has hits of frames stepped twice: {frames:?}"
    );
    assert_eq!(latest_hits(&views), reference, "each frame's hits once, as its latest step had them");
}

/// The scene, a third author's pushes every 100 frames from 10 to `to`, and the replica that stepped them all live to
/// `live` within `budget`; its source; the third author's entries.
fn far_unseen(to: u64, live: u64, budget: Duration) -> (ReplicaImpl<MockWorld>, Source, Vec<SignedEntry>) {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let keys = TestKeys::new(7, 3);
    let mut c = EntryBuilder::new(&keys, 2);
    let theirs: Vec<SignedEntry> = (10..to)
        .step_by(100)
        .map(|f| {
            c.next(
                Class::Edit,
                Frame(f),
                Bytes::from(encode(&[MockOp::Push { id: id(11), impulse: [0.05, 0.0, 0.0] }])),
            )
        })
        .collect();
    theirs.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    // A fixed pause (none), so the slices are deterministic.
    config.root_pause_frames = Some(0);
    // A fixed root cost, so its reserve is 2 frames a tick, deterministic.
    config.root_frame_cost = Some(config.root_time / 2);
    let mut r = ReplicaImpl::new(world, config).expect("a replica");
    r.set_budget(Duration::from_secs(3_600));
    while r.frame() < Frame(live) {
        r.advance(Frame(live), &mut s);
    }
    r.set_budget(budget);
    (r, s, theirs)
}

/// C of the 5-minute absence (v0.1.3): a member back from a long absence stepped live its own entries that a final cut
/// far above leaves out, so its root there is a re-step from the floor of a history it never simulated (17,568 frames
/// at five minutes, 1.65 s in one call; @diverge-eng's diagnostics, 2026-12-04). The re-step is bounded per call:
/// `root_at_cut` answers `Pending` while it runs, no call steps more than the budget's frames, and the root it gives
/// is that of a replica that never had those entries.
#[test]
fn a_root_far_above_the_first_difference_is_re_stepped_within_the_budget() {
    const AT: u64 = 2_000;
    // 4 frames a call at 60 Hz (set_budget takes simulated time).
    let budget = Duration::from_millis(67);
    let (mut a, mut s, theirs) = far_unseen(AT, AT + 16, budget);
    // The cut leaves out the third author's chain entirely.
    let c = cut(&scene(), 7, AT);
    assert!(theirs.iter().all(|e| !c.includes(&e.entry.chain, e.entry.seq)));
    let mut without = Source::default();
    scene().into_iter().for_each(|e| without.add(e));
    let mut w = replica();
    w.set_budget(Duration::from_secs(3_600));
    while w.frame() < Frame(AT + 16) {
        w.advance(Frame(AT + 16), &mut without);
    }
    let want = w.grid_root(Frame(AT)).expect("the twin's root");
    let (mut calls, mut root) = (0u64, None);
    while root.is_none() {
        // As the driver calls it: advance, then the roots.
        a.advance(Frame(AT + 16), &mut s);
        let before = a.scratch().frames;
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => root = Some(h),
            Err(RootError::Pending) => {}
            Err(e) => panic!("call {calls}: {e:?}"),
        }
        let stepped = a.scratch().frames - before;
        // At most the tick's budget (4) and the root's reserve (2): the tick a root starts on, advance keeps its
        // whole budget and the root has its reserve and what advance left (@fable-reviewer's shape).
        assert!(stepped <= 6, "call {calls} stepped {stepped} frames of the re-step, past the budget's 4 and R's 2");
        calls += 1;
        assert!(calls < 2 * AT, "no root after {calls} calls");
    }
    assert_eq!(root, Some(want), "the bounded re-step gives the unbounded root");
    assert!(calls > AT / 6, "a {AT}-frame re-step in {calls} calls of at most 6 frames");
    assert_eq!(a.frame(), Frame(AT + 16), "the live state is untouched");
}

/// C's walk floor: a root's walk moves on by at least its frames of allowance (16 a frame) whatever a read costs. At
/// n = 2 with nothing final for 5 minutes, pe-agree rebuilt a cut's whole entry set on each tick's first read, which
/// took longer than the walk's time (its allowance at the cost a frame), so a time-only walk read about a frame a
/// tick and never ended within its proposal's life: finality never came back (c9, 2026-12-04). Here the first read
/// of every call costs 10 ms against a time of about 4 ms; the walk ends in a few calls, and the root is the twin's.
/// Only the walk's calls are bounded: the re-step after it is sliced by wall time (the slice ceiling), so its calls
/// depend on the build's speed (a debug build's frames are slower; @integrator-1's hosted Tier 1, 2026-12-05).
#[test]
fn a_root_s_walk_moves_on_by_its_frames_when_a_read_costs_more_than_its_time() {
    const AT: u64 = 2_000;
    // A frame of re-step at about 1 us: the reserve is ~4,000 frames, its time ~4 ms.
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 4_000);
    s.slow_read = Duration::from_millis(10);
    let c = cut(&scene(), 7, AT);
    let mut without = Source::default();
    scene().into_iter().for_each(|e| without.add(e));
    let mut w = replica();
    w.set_budget(Duration::from_secs(3_600));
    while w.frame() < Frame(AT + 16) {
        w.advance(Frame(AT + 16), &mut without);
    }
    let want = w.grid_root(Frame(AT)).expect("the twin's root");
    let (mut calls, mut walked, mut root) = (0u64, None, None);
    while root.is_none() {
        a.advance(Frame(AT + 16), &mut s);
        // An insert since the last tick: the first read rebuilds.
        s.slow_next.set(true);
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => root = Some(h),
            Err(RootError::Pending) => {}
            Err(e) => panic!("call {calls}: {e:?}"),
        }
        calls += 1;
        // The walk is done once the re-step has begun (or the root came).
        if walked.is_none() && (root.is_some() || a.rerun_status().root_slices > 0) {
            walked = Some(calls);
        }
        assert!(walked.is_some() || calls <= 10, "the walk isn't done after {calls} calls: stuck behind the slow read");
        assert!(calls <= AT, "no root after {calls} calls");
    }
    assert_eq!(root, Some(want), "the walked and re-stepped root is the twin's");
    assert_eq!(a.frame(), Frame(AT + 16), "the live state is untouched");
}

/// C's slice ceiling (@coordinator-opus, 2026-12-04): a slice still steps whatever advance leaves it, not only the
/// root's reserve. Capping slices at the credit's cap (2R, 4 frames at a 4 ms frame) halved the returner's pace on the
/// 5-minute row (back 13,951 frames against 7,627). Here advance leaves 240 frames a call against a cap of 4; the slices
/// take more than that, and the root is still the twin's.
#[test]
fn a_slice_steps_what_advance_leaves_not_only_the_reserve() {
    const AT: u64 = 600;
    // 240 frames a call (4 s simulated), the reserve R 2 frames, no pause: the credit's cap 2R is 4 frames.
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_secs(4)), 0, 2);
    let c = cut(&scene(), 7, AT);
    let want = twin_root(AT);
    let (mut calls, mut root) = (0u64, None);
    let mut most = 0;
    while root.is_none() {
        a.advance(Frame(AT + 16), &mut s);
        let before = a.scratch().frames;
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => root = Some(h),
            Err(RootError::Pending) => {}
            Err(e) => panic!("call {calls}: {e:?}"),
        }
        most = most.max(a.scratch().frames - before);
        calls += 1;
        assert!(calls < 4 * AT, "no root after {calls} calls");
    }
    assert!(most > 4, "the longest slice stepped {most} frames, no more than the reserve's cap of 4 (2R)");
    assert_eq!(root, Some(want), "the re-step gives the twin's root");
}

/// C's slice ceiling (same ruling): a slice stops at a wall-time ceiling ([`ReplicaConfig::root_slice_wall`]) whatever
/// its frames allow, so a re-step far dearer than its cost says (each read here 2 ms against ~1 us) can't hold a tick:
/// on the measured 5-minute row a catching-up budget's leftover ran 219 frames in 231 ms in one slice. The cut is above
/// the inline distance (360 frames), so its root is worked across calls. Each call after the walk steps at least a
/// frame, no call reaches 100 ms, and the root is still the twin's. The 100 ms bound is a wall-clock assertion, so it
/// holds in release only (integration-queue.md): a debug build under CI's parallel load once took 376 ms in one call on
/// the macOS runner (run 48407844356) where its calls take about 22 ms here, before and after 10ad19b54 alike. The
/// split into calls and the twin's root hold in both profiles.
#[test]
fn a_slice_stops_at_its_wall_ceiling_when_its_frames_cost_more_than_said() {
    const AT: u64 = 600;
    // A frame of re-step at about 1 us: R about 4,000 frames, so the frames alone allow the whole re-step at once.
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 4_000);
    let c = cut(&scene(), 7, AT);
    let want = twin_root(AT);
    s.slow_each = Duration::from_millis(2);
    // The first call walks the whole history (its floor, 16 frames a frame of allowance) and starts the re-step; it
    // isn't timed. Without a ceiling its slice runs the whole re-step at once (~1.2 s), and the root comes here.
    a.advance(Frame(AT + 16), &mut s);
    let mut root = a.root_at_cut(&c, &mut s).ok();
    let (mut calls, mut longest) = (0u64, Duration::ZERO);
    while root.is_none() {
        a.advance(Frame(AT + 16), &mut s);
        let (before, t) = (a.scratch().frames, std::time::Instant::now());
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => root = Some(h),
            Err(RootError::Pending) => assert!(a.scratch().frames > before, "call {calls} stepped nothing"),
            Err(e) => panic!("call {calls}: {e:?}"),
        }
        longest = longest.max(t.elapsed());
        calls += 1;
        assert!(calls < 4 * AT, "no root after {calls} calls");
    }
    if !cfg!(debug_assertions) {
        assert!(longest < Duration::from_millis(100), "a call took {longest:?}, past 100 ms");
    }
    assert!(calls > 4, "the {AT}-frame re-step at 2 ms a frame came in {calls} calls");
    assert_eq!(root, Some(want), "the ceiling's re-step gives the twin's root");
}

/// `far_unseen`'s replica with `budget` (none: never budgeted, the unbounded path) and a fixed pause of `pause` frames.
/// `per_tick` frames of root reserve a tick (its fixed cost a frame is a `per_tick`th of the reserve's time).
fn far_unseen_with(
    to: u64,
    live: u64,
    budget: Option<Duration>,
    pause: u64,
    per_tick: u32,
) -> (ReplicaImpl<MockWorld>, Source) {
    far_unseen_from(10, to, live, budget, pause, per_tick)
}

/// [`far_unseen_with`] with the third author's pushes from `first` (its first difference with the cut there).
fn far_unseen_from(
    first: u64,
    to: u64,
    live: u64,
    budget: Option<Duration>,
    pause: u64,
    per_tick: u32,
) -> (ReplicaImpl<MockWorld>, Source) {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let keys = TestKeys::new(7, 3);
    let mut c = EntryBuilder::new(&keys, 2);
    for f in (first..to).step_by(100) {
        let push = Bytes::from(encode(&[MockOp::Push { id: id(11), impulse: [0.05, 0.0, 0.0] }]));
        s.add(c.next(Class::Edit, Frame(f), push));
    }
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    config.root_pause_frames = Some(pause);
    config.root_frame_cost = Some(config.root_time / per_tick);
    let mut r = ReplicaImpl::new(world, config).expect("a replica");
    while r.frame() < Frame(live) {
        r.advance(Frame(live), &mut s);
    }
    if let Some(b) = budget {
        r.set_budget(b);
    }
    (r, s)
}

/// The root at the cut at `at` of a replica that never had the third author's entries.
fn twin_root(at: u64) -> Hash {
    let mut without = Source::default();
    scene().into_iter().for_each(|e| without.add(e));
    let mut w = replica();
    while w.frame() < Frame(at + 8) {
        w.advance(Frame(at + 8), &mut without);
    }
    w.grid_root(Frame(at)).expect("the twin's root")
}

/// Each entry's last record over every view published until the replica has caught up to `to` (under a budget, a
/// re-simulation from the floor takes several advances, and each view carries the changes since the last).
fn changes_after(r: &mut ReplicaImpl<MockWorld>, s: &mut Source, to: u64) -> Vec<String> {
    // A new view is a new publication, which can repeat the last one's frame (a re-simulation reaching it again).
    let mut prev = r.view();
    // Each entry's last record, in the order the views carried them (a later view's correction replaces it).
    let mut last: BTreeMap<String, String> = BTreeMap::new();
    for _ in 0..10_000 {
        let caught_up = r.advance(Frame(to), s).caught_up;
        let view = r.view();
        if !Arc::ptr_eq(&view, &prev) {
            prev = view.clone();
            for c in &view.changes {
                last.insert(format!("{:?}", c.entry), format!("{c:?}"));
            }
        }
        if caught_up && prev.frame >= Frame(to) {
            break;
        }
    }
    assert!(prev.frame >= Frame(to), "caught up to {to}");
    last.into_values().collect()
}

/// C (fable's rows): finalize at a cut far above the first difference, sliced, takes the same floor, the same
/// records for `rebase_on_floor` (the next view's changes) and the same roots after it as the unbounded path.
#[test]
fn a_sliced_finalize_rebases_on_the_floor_as_the_unbounded_one_does() {
    const AT: u64 = 1_200;
    let quorum = twin_root(AT);
    let c = cut(&scene(), 7, AT);
    let fc = FinalCut { cut: c, root: quorum, voters: vec![] };
    let (mut b, mut sb) = far_unseen_with(AT, AT + 16, None, 0, 2);
    assert_eq!(b.finalize(&fc, &mut sb), Finalized::Agreed, "unbounded: in one call");
    let (mut a, mut sa) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    let mut calls = 0;
    loop {
        a.advance(Frame(AT + 16), &mut sa);
        match a.finalize(&fc, &mut sa) {
            Finalized::Agreed => break,
            Finalized::NotReady => {}
            other => panic!("call {calls}: {other:?}"),
        }
        calls += 1;
        assert!(calls < 4 * AT, "no verdict after {calls} calls");
    }
    assert!(calls > 10, "sliced: {calls} calls");
    assert!(a.rerun_status().root_slices > 10);
    assert_eq!(a.floor_frame(), b.floor_frame());
    // The same scenario at another root cost (8 frames a tick, not 2): only the scheduling differs, never the
    // result (@coordinator-opus's condition 1 on the wall-time reserve).
    let (mut c, mut sc) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 8);
    let mut c_calls = 0;
    loop {
        c.advance(Frame(AT + 16), &mut sc);
        if c.finalize(&fc, &mut sc) == Finalized::Agreed {
            break;
        }
        c_calls += 1;
        assert!(c_calls < 4 * AT);
    }
    assert!(c_calls < calls, "a larger reserve takes fewer calls: {c_calls} against {calls}");
    let want = changes_after(&mut b, &mut sb, AT + 24);
    assert_eq!(changes_after(&mut a, &mut sa, AT + 24), want);
    assert_eq!(changes_after(&mut c, &mut sc, AT + 24), want);
    let roots_b = roots(&mut b, AT + 24);
    assert_eq!(roots(&mut a, AT + 24), roots_b);
    assert_eq!(roots(&mut c, AT + 24), roots_b);
}

/// C: a member steadily late (an entry stamped below the present every tick, as a slow link brings) never stops a
/// sliced root: the cut's entries are fixed, so the work is kept across the changes (@fable-reviewer's livelock).
#[test]
fn a_steady_late_member_does_not_restart_a_sliced_root() {
    const AT: u64 = 1_200;
    let want = twin_root(AT);
    let c = cut(&scene(), 7, AT);
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    let keys = TestKeys::new(9, 4);
    let mut late = EntryBuilder::new(&keys, 3);
    let mut present = AT + 16;
    let mut root = None;
    for tick in 0..4 * AT {
        present += 1;
        let push = Bytes::from(encode(&[MockOp::Push { id: id(10), impulse: [0.0, 0.0, 0.01] }]));
        s.add(late.next(Class::Edit, Frame(present - 30), push));
        a.advance(Frame(present), &mut s);
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => {
                root = Some(h);
                break;
            }
            Err(RootError::Pending) => {}
            Err(e) => panic!("tick {tick}: {e:?}"),
        }
    }
    assert_eq!(root, Some(want));
    assert_eq!(a.rerun_status().root_dropped, 0, "kept across every change");
}

/// C: a live line that takes its whole share every tick (it trails the present) leaves the root its reserve, so
/// the root still ends, within the walk's and re-step's frames at R a tick.
#[test]
fn a_live_line_behind_the_present_still_leaves_the_root_its_reserve() {
    const AT: u64 = 1_200;
    let want = twin_root(AT);
    let c = cut(&scene(), 7, AT);
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    let (mut present, mut root, mut ticks) = (AT + 16, None, 0u64);
    while root.is_none() {
        // 8 frames a tick against a budget of 4: the live line never catches up.
        present += 8;
        a.advance(Frame(present), &mut s);
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => root = Some(h),
            Err(RootError::Pending) => {}
            Err(e) => panic!("tick {ticks}: {e:?}"),
        }
        ticks += 1;
        // R = 2 a tick: the walk (AT / 32 ticks) and the re-step (AT / 2), with room.
        assert!(ticks < AT, "no root after {ticks} ticks");
    }
    assert_eq!(root, Some(want));
    assert!(a.frame() < Frame(present), "the live line stayed behind");
}

/// C: at the floor of the budget with a large pause, the credit's cap is at least the run threshold, so slices
/// still come (every few ticks, four pauses' worth at most), and the root ends (@fable-reviewer's condition 1).
#[test]
fn at_the_floor_budget_with_a_large_pause_slices_still_come() {
    const AT: u64 = 600;
    let want = twin_root(AT);
    let c = cut(&scene(), 7, AT);
    // A budget of 2 frames (R = 2), a pause of 10 frames: the threshold, 40, is above 2R.
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(1)), 10, 2);
    let (mut root, mut ticks) = (None, 0u64);
    while root.is_none() {
        a.advance(Frame(AT + 16), &mut s);
        let before = a.scratch().frames;
        match a.root_at_cut(&c, &mut s) {
            Ok(h) => root = Some(h),
            Err(RootError::Pending) => {}
            Err(e) => panic!("tick {ticks}: {e:?}"),
        }
        let stepped = a.scratch().frames - before;
        assert!(stepped <= 40 + 2, "tick {ticks} stepped {stepped}, past the credit's cap");
        ticks += 1;
        assert!(ticks < 40 * AT, "no root after {ticks} ticks");
    }
    assert_eq!(root, Some(want));
    assert!(a.rerun_status().root_longest_slice_frames >= 40, "slices of four pauses' worth");
}

/// C: one root at a time. A final cut's work displaces a vote's, and while it runs a vote at another cut waits; a
/// vote's work for a cut nobody asks for any more is dropped after two ticks.
#[test]
fn a_final_cut_displaces_a_vote_and_an_unasked_cut_is_dropped() {
    const AT: u64 = 1_200;
    let all = scene();
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    let vote = cut(&all, 8, AT + 8);
    a.advance(Frame(AT + 16), &mut s);
    assert_eq!(a.root_at_cut(&vote, &mut s), Err(RootError::Pending));
    assert_eq!(a.rerun_status().root_working, Some(Frame(AT + 8)));
    let fc = FinalCut { cut: cut(&all, 7, AT), root: twin_root(AT), voters: vec![] };
    a.advance(Frame(AT + 16), &mut s);
    assert_eq!(a.finalize(&fc, &mut s), Finalized::NotReady);
    assert_eq!(a.rerun_status().root_working, Some(Frame(AT)), "the final cut's work displaced the vote's");
    assert_eq!(a.rerun_status().root_dropped, 1);
    assert_eq!(a.rerun_status().root_drops, RootDrops { displaced: 1, ..Default::default() }, "named");
    assert_eq!(a.root_at_cut(&vote, &mut s), Err(RootError::Pending), "the vote waits");
    assert_eq!(a.rerun_status().root_working, Some(Frame(AT)));
    // Nobody asks for the final cut's root for three ticks: dropped.
    for _ in 0..3 {
        a.advance(Frame(AT + 16), &mut s);
    }
    assert_eq!(a.rerun_status().root_working, None);
    assert_eq!(a.rerun_status().root_dropped, 2);
    assert_eq!(a.rerun_status().root_drops, RootDrops { displaced: 1, unasked: 1, ..Default::default() }, "named");
}

/// C: a final cut's work is kept while a late entry below the cut re-simulates the live line under it. At the
/// 5-minute return the returner's live line went back below the final cut it was re-stepping toward (its frame 18,011
/// under the cut's 18,162), `root_at_cut` answered `Pending` there before reaching the work, and the work, unasked
/// for two ticks, was dropped with up to 10,280 frames of re-step (c14-c16, 2026-12-04). Here the late entry is
/// another author's, which the cut leaves out, so the root is the twin's either way.
#[test]
fn a_root_s_work_is_kept_while_a_late_entry_re_simulates_the_live_line_below_its_cut() {
    const AT: u64 = 1_200;
    let all = scene();
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    let fc = FinalCut { cut: cut(&all, 7, AT), root: twin_root(AT), voters: vec![] };
    a.advance(Frame(AT + 16), &mut s);
    assert_eq!(a.finalize(&fc, &mut s), Finalized::NotReady);
    assert_eq!(a.rerun_status().root_working, Some(Frame(AT)));
    // A fourth author's push, late, 40 frames below the cut.
    let keys = TestKeys::new(9, 1);
    let mut late = EntryBuilder::new(&keys, 0);
    let push = Bytes::from(encode(&[MockOp::Push { id: id(10), impulse: [0.1, 0.0, 0.0] }]));
    s.add(late.next(Class::Edit, Frame(AT - 40), push));
    let (mut ticks, mut below, mut verdict) = (0u64, 0u64, Finalized::NotReady);
    while verdict == Finalized::NotReady {
        a.advance(Frame(AT + 16), &mut s);
        if a.frame() < Frame(AT) {
            below += 1;
        }
        verdict = a.finalize(&fc, &mut s);
        assert_eq!(a.rerun_status().root_dropped, 0, "tick {ticks} (live frame {:?}): the work was dropped", a.frame());
        ticks += 1;
        assert!(ticks < 40 * AT, "no verdict after {ticks} ticks");
    }
    assert!(below > 2, "the live line re-simulated below the cut for {below} ticks, more than the two unasked ones");
    assert_eq!(verdict, Finalized::Agreed, "the kept work gives the twin's root");
}

/// A fourth author's push stamped at `at`, which every cut here leaves out.
fn late_push(at: u64) -> SignedEntry {
    let keys = TestKeys::new(9, 1);
    let mut late = EntryBuilder::new(&keys, 0);
    late.next(Class::Edit, Frame(at), Bytes::from(encode(&[MockOp::Push { id: id(10), impulse: [0.1, 0.0, 0.0] }])))
}

/// Asks `c`'s root as the driver does (advance, then the vote) until it comes, within `most` ticks.
fn vote_until_root(a: &mut ReplicaImpl<MockWorld>, s: &mut Source, c: &Cut, present: u64, most: u64) -> Hash {
    for tick in 0..most {
        a.advance(Frame(present), s);
        match a.root_at_cut(c, s) {
            Ok(h) => return h,
            Err(RootError::Pending) => {}
            Err(e) => panic!("tick {tick}: {e:?}"),
        }
    }
    panic!("no root after {most} ticks")
}

/// C (@fable-reviewer's review 1, finding 1a): a late entry below a walk in progress. The walk compares the live
/// history with the cut's entries frame by frame, across calls; an entry the cut leaves out that arrives stamped below
/// where the walk got to changes the live history after the walk passed it. Here the live line stepped exactly the
/// cut's entries, so the walk finds no difference and the root would be the live one, which now has the late push.
#[test]
fn a_late_entry_below_a_walk_in_progress_is_a_difference_there() {
    const AT: u64 = 600;
    let (mut a, mut s, theirs) = far_unseen(AT, AT + 16, Duration::from_millis(67));
    let all: Vec<SignedEntry> = scene().into_iter().chain(theirs).collect();
    let c = cut(&all, 7, AT);
    let want = a.grid_root(Frame(AT)).expect("the live root, which is the cut's");
    // Reads of 1 ms: the walk moves on by its floor (16 frames a frame of allowance) a call, so it spans calls.
    s.slow_each = Duration::from_millis(1);
    a.advance(Frame(AT + 16), &mut s);
    assert_eq!(a.root_at_cut(&c, &mut s), Err(RootError::Pending), "the walk spans calls");
    s.slow_each = Duration::ZERO;
    s.add(late_push(50));
    let root = vote_until_root(&mut a, &mut s, &c, AT + 16, 4 * AT);
    assert_eq!(root, want, "the cut's root, not the live line's with the late push");
}

/// C (@fable-reviewer's review 1, finding 1b): a late entry below the first difference between the plan and the first
/// slice. The plan's start is a ring keyframe near the first difference (600), which the re-simulation from the late
/// entry (50) rewrites with the push in it, so a slice started from it would step the cut's entries on a state that
/// isn't the cut's. A pause of 10 frames makes the first slice wait for its credit.
#[test]
fn a_late_entry_below_a_planned_re_step_is_its_new_start() {
    const AT: u64 = 1_200;
    let c = cut(&scene(), 7, AT);
    let want = twin_root(AT);
    let (mut a, mut s) = far_unseen_from(600, AT, AT + 16, Some(Duration::from_millis(67)), 10, 2);
    a.advance(Frame(AT + 16), &mut s);
    assert_eq!(a.root_at_cut(&c, &mut s), Err(RootError::Pending));
    assert_eq!(a.rerun_status().root_working, Some(Frame(AT)));
    assert_eq!(a.rerun_status().root_slices, 0, "the first slice waits for its credit");
    s.add(late_push(50));
    let root = vote_until_root(&mut a, &mut s, &c, AT + 16, 40 * AT);
    assert_eq!(root, want, "the cut's root, re-stepped from below the late entry");
}

/// C (@fable-reviewer's review 1, finding 2): finalize after a late entry below a re-step already begun. The root
/// stands (the re-step steps the cut's entries from a state both histories share), but finalize asks the first
/// difference again, gets the late entry's frame, and `rebase_on_floor` needs the records from there, which a
/// re-step begun near 1,100 doesn't have (with the first difference at 600, the ring's thinned keyframes put the
/// start at or below the late entry, so it had them). The next views' changes and the roots after it must be the one-call
/// finalize's.
#[test]
fn a_late_entry_below_a_begun_final_re_step_leaves_finalize_the_one_call_records() {
    const AT: u64 = 1_200;
    let fc = FinalCut { cut: cut(&scene(), 7, AT), root: twin_root(AT), voters: vec![] };
    let push = late_push(50);
    let (mut b, mut sb) = far_unseen_from(1_100, AT, AT + 16, None, 0, 2);
    sb.add(push.clone());
    // The twin re-simulates from below the push before its finalize, as the sliced one does.
    let mut caught_up = false;
    for _ in 0..10_000 {
        if b.advance(Frame(AT + 16), &mut sb).caught_up {
            caught_up = true;
            break;
        }
    }
    assert!(caught_up && b.frame() == Frame(AT + 16), "the twin stepped the push");
    assert_eq!(b.finalize(&fc, &mut sb), Finalized::Agreed, "unbounded: in one call");
    let (mut a, mut sa) = far_unseen_from(1_100, AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    let mut calls = 0;
    while a.rerun_status().root_slices < 3 {
        a.advance(Frame(AT + 16), &mut sa);
        assert_eq!(a.finalize(&fc, &mut sa), Finalized::NotReady, "call {calls}");
        calls += 1;
        assert!(calls < 4 * AT, "no slices after {calls} calls");
    }
    sa.add(push);
    loop {
        a.advance(Frame(AT + 16), &mut sa);
        match a.finalize(&fc, &mut sa) {
            Finalized::Agreed => break,
            Finalized::NotReady => {}
            other => panic!("call {calls}: {other:?}"),
        }
        calls += 1;
        assert!(calls < 40 * AT, "no verdict after {calls} calls");
    }
    assert_eq!(a.rerun_status().root_drops.changed_below, 1, "the begun re-step restarted below its start");
    assert_eq!(a.floor_frame(), b.floor_frame());
    // The next views: `rebase_on_floor` notes the re-step's hits from the first difference up, and a view publishes
    // only what differs from what it carried, so the hits show what the changes may not (the mock's outcomes don't
    // depend on the state).
    let (ha, hb) = (
        latest_hits(&views_over(&mut a, &mut sa, AT + 17..=AT + 40)),
        latest_hits(&views_over(&mut b, &mut sb, AT + 17..=AT + 40)),
    );
    assert!(hb.keys().any(|f| (50..1_000).contains(&f.0)), "the twin noted hits below the re-step's start");
    assert_eq!(ha, hb, "the hits the finalize noted are the one-call twin's");
    assert_eq!(changes_after(&mut a, &mut sa, AT + 48), changes_after(&mut b, &mut sb, AT + 48));
    assert_eq!(roots(&mut a, AT + 48), roots(&mut b, AT + 48));
}

/// C (@fable-reviewer's review 1, finding 3): a vote's work carried to completion while a newer cut is asked keeps
/// its root for its own cut's vote, never for finalize, which re-steps from the first difference so that
/// `rebase_on_floor` has its records. The next views' changes and the roots after it are the one-call finalize's.
#[test]
fn a_carried_vote_s_root_is_not_served_to_finalize() {
    const AT: u64 = 1_200;
    let all = scene();
    let a_cut = cut(&all, 7, AT);
    let fc = FinalCut { cut: a_cut.clone(), root: twin_root(AT), voters: vec![] };
    let (mut b, mut sb) = far_unseen_with(AT, AT + 16, None, 0, 2);
    assert_eq!(b.finalize(&fc, &mut sb), Finalized::Agreed, "unbounded: in one call");
    let (mut a, mut sa) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    a.advance(Frame(AT + 16), &mut sa);
    assert_eq!(a.root_at_cut(&a_cut, &mut sa), Err(RootError::Pending));
    // The next proposal: the work for the first goes on with each call's allowance until it ends (carried).
    let newer = cut(&all, 8, AT + 8);
    let mut calls = 0;
    while a.rerun_status().root_carried == 0 {
        a.advance(Frame(AT + 16), &mut sa);
        assert_eq!(a.root_at_cut(&newer, &mut sa), Err(RootError::Pending), "call {calls}");
        calls += 1;
        assert!(calls < 4 * AT, "not carried after {calls} calls");
    }
    a.advance(Frame(AT + 16), &mut sa);
    assert_eq!(a.finalize(&fc, &mut sa), Finalized::NotReady, "finalize re-steps; the carried vote's root isn't its");
    loop {
        a.advance(Frame(AT + 16), &mut sa);
        match a.finalize(&fc, &mut sa) {
            Finalized::Agreed => break,
            Finalized::NotReady => {}
            other => panic!("call {calls}: {other:?}"),
        }
        calls += 1;
        assert!(calls < 8 * AT, "no verdict after {calls} calls");
    }
    assert_eq!(a.floor_frame(), b.floor_frame());
    assert_eq!(changes_after(&mut a, &mut sa, AT + 24), changes_after(&mut b, &mut sb, AT + 24));
    assert_eq!(roots(&mut a, AT + 24), roots(&mut b, AT + 24));
}

/// C (@neon-reviewer's pre-landing review, H2): a frame below S3's memory cap that its entry log on disk answered
/// once, and doesn't any more (the log shed its oldest segment past its byte cap, or broke). The replica remembered
/// how far it had checked the log and skipped the frame after, so finalize re-stepped into the gap and answered
/// `NotReady` every time: no rung 2, a stall for good. It must answer `Damaged`.
#[test]
fn a_spilled_frame_that_reads_none_later_is_damaged_not_a_stall() {
    const AT: u64 = 600;
    let want = twin_root(AT);
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, None, 0, 2);
    s.spill_below(Frame(300));
    let c = cut(&scene(), 7, AT);
    assert_eq!(a.root_at_cut(&c, &mut s), Ok(want), "read through the entry log on disk");
    let f0 = a.faults();
    // The log sheds its oldest frames.
    s.spill_from = Some(Frame(200));
    let fc = FinalCut { cut: c, root: want, voters: vec![] };
    let mut verdicts = Vec::new();
    for _ in 0..8 {
        a.advance(Frame(AT + 16), &mut s);
        let v = a.finalize(&fc, &mut s);
        verdicts.push(v);
        if v != Finalized::NotReady {
            break;
        }
    }
    assert_eq!(verdicts.last(), Some(&Finalized::Damaged), "rung 2 is due, not a wait: {verdicts:?}");
    // The live history lost a frame, not the re-step: the live count shows it (@neon-reviewer's Low on bd2e3cb9b).
    assert_eq!(a.faults(), f0 + 1, "the lost frame is a live fault, counted once");
}

/// [`a_spilled_frame_that_reads_none_later_is_damaged_not_a_stall`] on the bounded path: the root far above the base
/// is worked on across calls (@fable-reviewer's Low on bd2e3cb9b). Shed before finalize asks, the gap is met by the
/// work's walk, on the live history.
#[test]
fn a_spilled_frame_that_reads_none_later_is_damaged_not_a_stall_when_worked_across_calls() {
    spilled_frame_lost_across_calls(false);
}

/// [`a_spilled_frame_that_reads_none_later_is_damaged_not_a_stall_when_worked_across_calls`], with the log shedding
/// once finalize's re-step has begun, so a slice meets the gap off the live history: its fault is still the live
/// count's (@neon-reviewer's Low on the follow-up).
#[test]
fn a_spilled_frame_lost_under_a_begun_re_step_is_damaged_and_a_live_fault() {
    spilled_frame_lost_across_calls(true);
}

fn spilled_frame_lost_across_calls(when_begun: bool) {
    const AT: u64 = 1_200;
    let want = twin_root(AT);
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    s.spill_below(Frame(300));
    let c = cut(&scene(), 7, AT);
    let mut calls = 0;
    loop {
        a.advance(Frame(AT + 16), &mut s);
        match a.root_at_cut(&c, &mut s) {
            Ok(root) => {
                assert_eq!(root, want, "read through the entry log on disk");
                break;
            }
            Err(RootError::Pending) => {}
            Err(e) => panic!("call {calls}: {e:?}"),
        }
        calls += 1;
        assert!(calls < 4 * AT, "no root after {calls} calls");
    }
    let slices = a.rerun_status().root_slices;
    assert!(slices > 0, "worked on across calls: {:?}", a.rerun_status());
    let f0 = a.faults();
    // The log sheds its oldest frames: at once, or once finalize's re-step has stepped its first slice (a few frames a
    // slice here, so it is still far below the gap's top).
    let mut shed = false;
    if !when_begun {
        s.spill_from = Some(Frame(200));
        shed = true;
    }
    let fc = FinalCut { cut: c, root: want, voters: vec![] };
    let mut verdicts = Vec::new();
    for _ in 0..4 * AT {
        a.advance(Frame(AT + 16), &mut s);
        let v = a.finalize(&fc, &mut s);
        verdicts.push(v);
        if v != Finalized::NotReady {
            break;
        }
        // Above the scratch's frame, so the next slice meets the gap (@fable-reviewer).
        if !shed && a.rerun_status().root_slices > slices {
            s.spill_from = Some(Frame(299));
            shed = true;
        }
    }
    assert!(shed, "finalize's re-step never began: {verdicts:?}");
    assert_eq!(verdicts.last(), Some(&Finalized::Damaged), "rung 2 is due, not a wait: {} verdicts", verdicts.len());
    assert_eq!(a.faults(), f0 + 1, "the lost frame is a live fault, counted once");
}

/// C (@fable-reviewer's Low on bd2e3cb9b): while a replay (rung 1) runs, a root far above the base waits for it and
/// starts no work. The bounded path began the work, the next advance dropped it as stale (the replay rewrites the live
/// history its walk compares), and the next call began it again: work thrown away on every tick of the replay. Once
/// the replay ends, the root comes, the same as a replica that never replayed.
#[test]
fn a_far_root_asked_while_a_replay_runs_starts_no_work_until_it_ends() {
    const AT: u64 = 800;
    const LIVE: u64 = 1_600;
    let all = scene();
    let (mut twin, mut ts) = reference(LIVE);
    let c = cut(&all, 50, 700);
    let want = twin.root_at_cut(&c, &mut ts).expect("the twin's root, inline");
    let mut s = Source::default();
    all.iter().cloned().for_each(|e| s.add(e));
    let world = MockWorld::new(DomainId(0), SimRate::DEFAULT);
    let mut config =
        ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(MockClock::new(SimRate::DEFAULT)));
    config.cut_every = K;
    config.root_pause_frames = Some(0);
    config.root_frame_cost = Some(config.root_time / 2);
    let mut a = ReplicaImpl::new(world, config).expect("a replica");
    while a.frame() < Frame(LIVE) {
        a.advance(Frame(LIVE), &mut s);
    }
    let c16 = cut(&all, 2, 16);
    let r16 = twin.grid_root(Frame(16)).expect("live");
    assert_eq!(a.finalize(&FinalCut { cut: c16, root: r16, voters: vec![] }, &mut s), Finalized::Agreed);
    a.set_budget(Duration::from_millis(67));
    // Rung 1 from Cv (16) to a cut at AT: under the budget it runs on across advances, past AT to the present.
    let split = cut(&all, 60, AT);
    let mut ticks = 0;
    let mut replayed = a.replay_to(&split, &mut s);
    while replayed == Err(RootError::Pending) {
        a.advance(Frame(LIVE), &mut s);
        ticks += 1;
        assert!(ticks < 4 * LIVE, "the replay didn't reach its cut");
        replayed = a.replay_to(&split, &mut s);
    }
    assert!(replayed.is_ok(), "the replay's root at its cut: {replayed:?}");
    assert!(a.frame() < Frame(LIVE), "the replay is still running: {:?}", a.frame());
    // A root far above the base and below the replay's cut, asked while it runs.
    let mut asked = 0;
    let root = loop {
        let running = a.frame() < Frame(LIVE);
        match a.root_at_cut(&c, &mut s) {
            Ok(root) => break root,
            Err(RootError::Pending) => {}
            Err(e) => panic!("call {asked}: {e:?}"),
        }
        if running {
            assert_eq!(a.rerun_status().root_working, None, "call {asked}: work begun while the replay runs");
        }
        a.advance(Frame(LIVE), &mut s);
        asked += 1;
        assert!(asked < 4 * LIVE, "no root after {asked} calls");
    };
    assert_eq!(root, want, "the same root as a replica that never replayed");
    assert_eq!(a.rerun_status().root_drops.replay, 0, "nothing begun, so nothing dropped: {:?}", a.rerun_status());
}

/// C (@neon-reviewer's pre-landing review, M3): a vote's work that a floor move made stale (its lineage) in the same
/// tick is dropped as such before another cut's call can carry it: carried, it would re-step from a start below the
/// new floor and its root would be stamped with the new lineage.
#[test]
fn a_vote_s_work_a_floor_move_made_stale_is_dropped_not_carried() {
    const AT: u64 = 1_200;
    let all = scene();
    let (mut a, mut s) = far_unseen_with(AT, AT + 16, Some(Duration::from_millis(67)), 0, 2);
    a.advance(Frame(AT + 16), &mut s);
    assert_eq!(a.root_at_cut(&cut(&all, 7, AT), &mut s), Err(RootError::Pending));
    assert_eq!(a.rerun_status().root_working, Some(Frame(AT)));
    // A cut near the base goes final at once (inline): the floor moves, the lineage with it.
    let early = FinalCut { cut: cut(&all, 1, 8), root: twin_root(8), voters: vec![] };
    assert_eq!(a.finalize(&early, &mut s), Finalized::Agreed);
    // The next proposal's vote, in the same tick.
    assert_eq!(a.root_at_cut(&cut(&all, 8, AT + 8), &mut s), Err(RootError::Pending));
    let st = a.rerun_status();
    assert_eq!(st.root_drops.lineage, 1, "dropped as stale: {:?}", st.root_drops);
    assert_eq!((st.root_carried, st.root_working), (0, Some(Frame(AT + 8))), "the new cut's work, not the stale one");
}
