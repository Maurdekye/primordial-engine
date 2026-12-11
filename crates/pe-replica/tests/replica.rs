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
    FrameView, Hash, Health, Hit, ImportError, LeafKey, LineId, ObjectId, Offset, Outcome, Pos, Replica, RootError,
    SignedEntry, SimRate, StepRecord, VoidReason,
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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

/// A late entry above the floor that S3 voids (@chunks-reviewer's M1 on 40f9cca4, from its probe): the change S3
/// reports rolls the live line back inline and re-steps it without the entry, with no fault. Its outcome goes, and the
/// live roots are the clean replica's. M2 F6 E: under the vote the cut going final voided it and `finalize` re-based
/// the live state on the cut-exact floor, the report then excused once; with the time floor it is an ordinary change.
#[test]
fn a_late_entry_voided_above_the_floor_is_no_fault_and_leaves_no_wrong_state() {
    let (mut clean, _) = reference(48);
    let (mut a, mut s, late) = with_late_entry_at_20();
    let f0 = a.faults();
    void(&mut s, &late, Frame(20));
    let adv = a.advance(Frame(48), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|k| k <= Frame(20)), "{adv:?}");
    assert_eq!(a.faults(), f0, "an ordinary change, no fault");
    assert_eq!(a.outcome(&late.id()), None);
    let teleport = scene()[5].id();
    assert_eq!(a.outcome(&teleport), clean.outcome(&teleport));
    for f in [24, 32, 40, 48] {
        assert_eq!(a.grid_root(Frame(f)), clean.grid_root(Frame(f)), "frame {f}");
    }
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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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

/// A frame at or above the floor that `advance` must re-simulate and S3 no longer keeps (its time cap) is never
/// stepped empty (S3 v1.2 round 2): the live history stops there, with one fault however many calls follow, and the
/// view keeps the last state it published. M2 F6 E: the floor is the time floor (frozen at 0 here); the cut-root and
/// finalize halves went with the cut path.
#[test]
fn a_frame_at_or_above_the_floor_no_longer_kept_stops_advance() {
    let (mut a, mut s) = reference(48);
    let (f0, shown) = (a.faults(), a.view().frame);
    s.trim_below(Frame(30));
    s.changed = Some(Frame(26));
    let adv = a.advance(Frame(48), &mut s);
    let from = adv.rolled_back_to.expect("rolled back");
    assert!(from < Frame(30), "{from:?}");
    assert_eq!((a.frame(), adv.resimulated, adv.caught_up), (from, 0, false), "stopped at the first frame");
    for _ in 0..3 {
        a.advance(Frame(48), &mut s);
    }
    assert_eq!((a.frame(), a.faults() - f0), (from, 1), "one fault per stop, not one per call");
    assert_eq!(a.view().frame, shown, "the view keeps the last state published");
}

/// C (@neon-reviewer's pre-landing review, H2), on the live path: a frame below S3's memory cap that its entry log on
/// disk answered once and doesn't any more (the log shed its oldest segment past its byte cap, or broke). A roll-back
/// into the gap stops the live history there, never stepping the frame empty, with one live fault, counted once
/// however many calls follow. M2 F6 E: the cut-root halves of the spill rows went with the sliced root work.
#[test]
fn a_spilled_frame_the_log_shed_stops_a_live_re_step_with_one_fault() {
    let (mut a, mut s) = reference(48);
    s.spill_below(Frame(30));
    s.changed = Some(Frame(26));
    let adv = a.advance(Frame(48), &mut s);
    assert!(adv.rolled_back_to.is_some(), "read through the entry log on disk: {adv:?}");
    assert_eq!(a.frame(), Frame(48), "every frame read back from disk");
    let f0 = a.faults();
    // The log sheds its oldest frames, and a change below them comes.
    s.spill_from = Some(Frame(28));
    s.changed = Some(Frame(26));
    let adv = a.advance(Frame(48), &mut s);
    let from = adv.rolled_back_to.expect("rolled back");
    assert!(a.frame() < Frame(28) && a.frame() >= from, "stopped in the gap: {:?}", a.frame());
    for _ in 0..3 {
        a.advance(Frame(48), &mut s);
    }
    assert_eq!(a.faults() - f0, 1, "the lost frame is a live fault, counted once");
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
    // M2 F6 E (F5): the donor holds its state at the frame (`hold_at`), and the joiner imports it by signed frame.
    let (frame, root, heads) = donor.hold_at(cut.at.frame, ds).expect("the donor's state");
    assert_eq!(frame, cut.at.frame, "the donor keeps a state at the frame");
    let records = donor.tree(&root).expect("held").export(&donor.world().leaves());
    CutImport {
        blobs: vec![],
        cut: Cut { at: cut.at, heads },
        target_root: root,
        records,
        absent: Vec::new(),
        physics: donor.physics_image(&root),
    }
}

/// M2 F6 E (F5): `import` by its signed frame and root ([`ReplicaImpl::import_signed`]), the join path that replaces
/// `import_at_cut`.
fn signed_import(r: &mut ReplicaImpl<MockWorld>, import: CutImport, s: &mut Source) -> Result<Hash, ImportError> {
    r.import_signed(import.cut.at.frame, import.target_root, import, s)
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
    let got = signed_import(&mut bad, wrong_root, &mut s);
    assert!(matches!(got, Err(ImportError::RootMismatch { .. })), "a wrong target: {got:?}");
    let mut bad_bytes = import.clone();
    let image = bad_bytes.physics.as_mut().expect("an image");
    let mut bytes = image.bytes.to_vec();
    let at = bytes.len() / 2;
    bytes[at] ^= 0x5a;
    image.bytes = Bytes::from(bytes);
    assert_eq!(signed_import(&mut bad, bad_bytes, &mut s), Err(ImportError::PhysicsCheck));
    assert_eq!((bad.frame(), roots(&mut bad, 48), bad.world().root()), live, "the live state is unchanged");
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
    assert_eq!(signed_import(&mut joiner, import.clone(), &mut s), Ok(import.target_root));
    assert_eq!(joiner.frame(), Frame(32));
    let fc32 = FinalCut { cut: c32, root: import.target_root, voters: vec![] };
    assert_eq!(joiner.finalize(&fc32, &mut s), Finalized::Agreed);
    joiner.advance(Frame(48), &mut s);
    let from_32 = |r: &mut ReplicaImpl<MockWorld>| roots(r, 48).into_iter().filter(|r| r.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut joiner), from_32(&mut good));
    assert_eq!(joiner.faults(), 0);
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

/// M2 F6 E, the shims until their last callers go (@engine-architect): `finalize` only compares. A final cut whose
/// root isn't mine answers `Diverged` with my root, one whose root is mine `Agreed`, and neither moves the floor (it
/// moves by time) or anything else: the live roots, the frame, the settled state. `replay_to` answers `NotKept` and
/// restores nothing.
#[test]
fn the_finalize_shim_only_compares_and_replay_to_restores_nothing() {
    let (mut r, mut s) = reference(48);
    r.set_on_loop_cap(16);
    r.advance(Frame(56), &mut s);
    let floor = r.floor_frame();
    assert_eq!(floor, Frame(40), "the time floor at 56 - 16");
    let before = (roots(&mut r, 56), r.frame(), r.agreed_state().map(|a| a.0));
    let c48 = cut(&scene(), 6, 48);
    let mine = r.grid_root(Frame(48)).expect("my root at 48");
    let wrong = FinalCut { cut: c48.clone(), root: Hash([1; 32]), voters: vec![] };
    assert_eq!(r.finalize(&wrong, &mut s), Finalized::Diverged { mine });
    assert_eq!(r.floor_frame(), floor, "a divergence moves no floor");
    let right = FinalCut { cut: c48.clone(), root: mine, voters: vec![] };
    assert_eq!(r.finalize(&right, &mut s), Finalized::Agreed);
    assert_eq!(r.floor_frame(), floor, "nor does an agreement");
    assert_eq!(r.replay_to(&c48, &mut s), Err(RootError::NotKept));
    assert_eq!((roots(&mut r, 56), r.frame(), r.agreed_state().map(|a| a.0)), before, "nothing restored or moved");
    assert_eq!(r.faults(), 0);
}

// ---- the world's settings on import (world-model.md 6.6; @coordinator-opus) --------------------------

/// A replica of `world`, at its rate, that had every entry from the start, run to `to`.
fn reference_in(world: MockWorld, to: u64) -> (ReplicaImpl<MockWorld>, Source) {
    let rate = world.settings().rate;
    let mut config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock::new(rate)));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
/// construction, so the import checks and the joiner steps on with the host's roots. An import without the config
/// record keeps the joiner's own settings, and the root check refuses it. (M2 F6 E: imported by signed frame; rung 1's
/// half goes with rung 1.)
#[test]
fn a_joiner_takes_gravity_and_origin_from_the_world_it_imports() {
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
    let got = signed_import(&mut joiner, no_config, &mut s);
    assert!(matches!(got, Err(ImportError::RootMismatch { .. })), "my own settings are not the world's: {got:?}");
    assert_eq!((joiner.frame(), joiner.world().root()), before, "the live state is unchanged");
    assert_eq!(signed_import(&mut joiner, import.clone(), &mut s), Ok(import.target_root));
    assert_eq!(joiner.world().settings(), host.world().settings(), "the host's gravity and origin");
    assert_eq!(c32.at.frame, Frame(32));
    joiner.advance(Frame(64), &mut s);
    let from_32 = |r: &mut ReplicaImpl<MockWorld>| roots(r, 64).into_iter().filter(|r| r.0 >= 32).collect::<Vec<_>>();
    assert_eq!(from_32(&mut joiner), from_32(&mut host), "the host's roots from the import on");
    assert_eq!(joiner.faults(), 0);
}

/// M2 F6 E (`import_signed`, the repair's import): a signed frame is below the signer's time floor, so a member
/// repairing from it imports below its own. A member glitched at 36, its floor at 40 (W = 8), imports a donor's state
/// at 32: the import checks, its history starts again at 32 (floor and frame), and it steps on to the donor's roots.
/// Red: an import refused below the floor (the cut path's rule) leaves no repair for any signed frame.
#[test]
fn a_signed_import_below_my_time_floor_repairs_from_the_signed_frame() {
    let (mut r, mut s) = reference(24);
    r.set_on_loop_cap(8);
    r.world().glitch_at(Frame(36));
    r.advance(Frame(48), &mut s);
    assert_eq!(r.floor_frame(), Frame(40));
    let (mut donor, mut ds) = reference(64);
    assert_ne!(r.grid_root(Frame(40)), donor.grid_root(Frame(40)), "the glitch shows at 40");
    let import = import_from(&mut donor, &mut ds, &cut(&scene(), 4, 32));
    assert_eq!(signed_import(&mut r, import.clone(), &mut s), Ok(import.target_root));
    assert_eq!((r.frame(), r.floor_frame()), (Frame(32), Frame(32)), "a new history from the signed frame");
    assert_eq!(signed_import(&mut r, import.clone(), &mut s), Ok(import.target_root), "asked again, at once");
    r.advance(Frame(64), &mut s);
    // The live roots kept: from the floor, which moved on from 32 by time.
    let floor = r.floor_frame().0;
    let from = |r: &mut ReplicaImpl<MockWorld>| roots(r, 64).into_iter().filter(|r| r.0 >= floor).collect::<Vec<_>>();
    assert_eq!(from(&mut r), from(&mut donor), "the donor's roots from the floor on");
    assert!(!from(&mut r).is_empty());
    assert_eq!(r.faults(), 0);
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
    let got = signed_import(&mut joiner, import, &mut s);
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

/// A late entry stepped live and then voided (S5 v1.5; @coordinator-opus): the reader has its `Dropped` record by the
/// time `final_frame` passes its frame, and never a verdict for it. Every entry below `final_frame` is told the clean
/// replica's verdict, once `final_frame` passes it and not before. M2 F6 E: `final_frame` is h (24 here), passed by
/// `settle_at`, where under the vote it was the final cut's.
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
    s.horizon = Some(Frame(24));
    // Two advances: the first's change at 20 holds h there, the next raises it to 24.
    a.advance(Frame(49), &mut s);
    a.advance(Frame(50), &mut s);
    reader.read(&a);
    assert_eq!(a.grid_root(Frame(24)), Some(quorum), "the live line without it");
    assert_eq!(reader.final_frame, Some(Frame(24)));
    // The source names no reason, so the record reads `Unserved` (no action is late since F6).
    assert_eq!(reader.told.get(&late.id()), Some(&Outcome::Dropped { reason: VoidReason::Unserved }));
    for e in scene() {
        let want = (e.entry.stamp < Frame(24)).then(|| verdict(&clean, &e)).flatten();
        assert_eq!(reader.told.get(&e.id()), want.as_ref(), "the entry at {:?}", e.entry.stamp);
    }
    assert_eq!(reader.health, vec![Health::Agreed]);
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

/// A dropped entry reads S3's reason (@design-reviewer's Medium on f13cd045): a back-stamped entry (seq 2 stamped 16,
/// after seq 1 stamped 18) is stepped live, S3 voids it as `BackStamped`, and the record copies that. M2 F6 E: the
/// record comes as h passes its frame (`settle_at`: the source's order there leaves it out), not with a final cut. Red
/// without `settle_at`: no record but the applied one.
#[test]
fn a_dropped_entry_reads_the_reason_s3_voided_it_for() {
    let keys = TestKeys::new(7, 3);
    let mut x = EntryBuilder::new(&keys, 2);
    let first = x.next(Class::Edit, Frame(18), Bytes::from(encode(&[ball(14, 2.0, 1.0)])));
    let back = x.next(Class::Edit, Frame(16), Bytes::from(encode(&[ball(15, -2.0, 1.0)])));
    let quorum = clean_with(std::slice::from_ref(&first), 48).grid_root(Frame(24)).expect("live");
    let (mut a, mut s, mut reader) = stepped_with(&[first.clone(), back.clone()]);
    assert!(matches!(reader.newest[&back.id()].outcome, Outcome::Applied { .. }), "stepped live");
    s3_voids(&mut s, &back, Some(VoidReason::BackStamped));
    s.horizon = Some(Frame(24));
    // Two advances: the first's change at 16 holds h there, the next raises it to 24.
    a.advance(Frame(49), &mut s);
    a.advance(Frame(50), &mut s);
    reader.read(&a);
    assert_eq!(a.grid_root(Frame(24)), Some(quorum), "the live line without it");
    assert_eq!(reader.final_frame, Some(Frame(24)));
    assert_eq!(reader.told.get(&back.id()), Some(&Outcome::Dropped { reason: VoidReason::BackStamped }));
    assert!(matches!(reader.told.get(&first.id()), Some(Outcome::Applied { .. })), "its chain's first entry applies");
}

/// A pending entry reads one drop whatever this replica saw of its chain (@design-reviewer's e1/e2 case on f13cd045):
/// seq 2 is stamped 20 after seq 1 at 28, so the cut at 24 can't include seq 1, nor seq 2. S3 voids seq 2 without
/// naming a reason, so the record reads `Unserved` (under the vote it read `Late`; M2 F6 makes nothing late). Every
/// honest replica says the same, whether or not its present had reached 28 and stepped seq 1. M2 F6 E: h at 24.
#[test]
fn a_pending_entry_reads_one_drop_whatever_this_replica_saw_of_its_chain() {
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
    s.horizon = Some(Frame(24));
    a.advance(Frame(49), &mut s);
    a.advance(Frame(50), &mut s);
    reader.read(&a);
    let _ = quorum;
    assert_eq!(reader.told.get(&e2.id()), Some(&Outcome::Dropped { reason: VoidReason::Unserved }));
    assert_eq!(reader.told.get(&e1.id()), None, "28 is past final_frame");
}

// ---- a root steps exactly S3's answer for its cut (S3 v1.4) --------------------------------------------------------

// ---- a vote's re-step resumes from a held root (replica.md 5.3; was O13) -------------------------------------------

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
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
