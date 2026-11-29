//! S7 row 4b, piece 1: the off-loop copy ([`pe_replica::offloop::OffLoop`]) steps exactly as the live replica does
//! (@design-reviewer's P1 on plan v1). A copy forked at frame f, fed the same entries in apply order, must have the
//! live replica's root at every cut frame from f on. Two copies agreeing with each other is not enough: both could
//! drift from live in the same way, if the copy missed any solver state (warm starts, contacts, islands, sleep).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::offloop::OffLoop;
use pe_replica::world::{WorldModel, apply_order};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, FinalCut, Frame, HostTime, MemberKey, ObjectId, Pos, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::{Body, Shape, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, World, perm};

const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(pe_seams::Offset([x, y, z])).expect("in range")
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

/// Genesis: a static floor (1), and an editor (key 0).
fn genesis() -> World {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys().key(0), perm::EDIT);
    w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(oid(1), Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(oid(1), Body { friction: 0.6, ..Body::default() }).expect("floor body");
    w.insert(oid(1), Shape { kind: shape_kind::BOX, density: 500.0, size: [10.0, 0.5, 10.0], ..Shape::default() })
        .expect("floor shape");
    w
}

/// Balls dropped by edits: two that settle on the floor before the fork, then three onto them and each other after
/// it, so the copy steps resting contacts, warm-started impulses and new collisions.
fn scene() -> Vec<SignedEntry> {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let mut drop = |at: u64, x: f64, y: f64, r: f32| {
        let ball = vec![
            row(Transform::at(pos(x, y, 0.0))),
            row(Body {
                kind: body_kind::DYNAMIC,
                friction: 0.6,
                gravity_scale: 1.0,
                may_sleep: 1,
                grabbable: 1,
                ..Body::default()
            }),
            row(Shape { kind: shape_kind::SPHERE, density: 800.0, size: [r, 0.0, 0.0], ..Shape::default() }),
        ];
        let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: ball }];
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        b.next(Class::Edit, Frame(at), Bytes::from(tx.encode()))
    };
    vec![
        drop(2, 0.0, 1.0, 0.25),
        drop(5, 0.6, 2.0, 0.25),
        drop(40, 0.1, 2.5, 0.2),
        drop(41, 0.5, 3.0, 0.3),
        drop(60, 0.3, 4.0, 0.25),
    ]
}

/// Agreement's stand-in: entries by frame, in a fixed order; nothing is trimmed.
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

fn replica() -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    ReplicaImpl::new(PeWorld::new(genesis(), DomainId(0)), config).expect("a replica")
}

/// Steps `copy` from its frame to `to` with `s`'s entries, in apply order, and returns its root at each cut frame.
fn step_copy(copy: &mut OffLoop<PeWorld>, s: &Source, to: u64) -> Vec<(u64, pe_seams::Hash)> {
    let mut roots = Vec::new();
    while copy.frame().0 < to {
        let f = copy.frame();
        let entries = s.entries_at(f).unwrap_or_default();
        for e in apply_order(entries.iter(), <PeWorld as WorldModel>::phase) {
            copy.apply(e).expect("applied");
        }
        if let Some(root) = copy.end_frame().expect("stepped") {
            roots.push((copy.frame().0, root));
        }
    }
    roots
}

/// The merge moves each copy to its own thread (pe-diverge's `Line: Send`): checked here, at compile time.
#[test]
fn an_off_loop_copy_is_send() {
    fn send<T: Send + 'static>() {}
    send::<OffLoop<PeWorld>>();
    send::<pe_replica::offloop::Snapshot>();
}

#[test]
fn a_copy_forked_mid_session_has_the_live_root_at_every_cut() {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut live = replica();
    live.advance(Frame(24), &mut s);
    assert_eq!(live.faults(), 0);
    // Forked at 24, with the first two balls at rest on the floor.
    let mut copy = OffLoop::of_present(&live, None).expect("a copy");
    assert_eq!(copy.frame(), Frame(24));
    live.advance(Frame(96), &mut s);
    let want: Vec<(u64, pe_seams::Hash)> =
        (32..=96).step_by(K as usize).map(|f| (f, live.grid_root(Frame(f)).expect("a live root"))).collect();
    assert!(want.windows(2).all(|w| w[0].1 != w[1].1), "the roots move: {want:?}");
    let got = step_copy(&mut copy, &s, 96);
    assert_eq!(got, want, "the copy's roots are live's at every cut from the fork on");
    assert_eq!(copy.faults(), 0);
    assert_eq!(live.faults(), 0);
}

#[test]
fn a_fork_of_a_copy_has_the_live_root_at_every_cut() {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut live = replica();
    live.advance(Frame(16), &mut s);
    let mut copy = OffLoop::of_present(&live, None).expect("a copy");
    // The copy steps to 43, between the two drops at 40 and 41 and the one at 60, then forks.
    step_copy(&mut copy, &s, 43);
    let mut fork = copy.fork(None).expect("a fork");
    assert_eq!(fork.frame(), Frame(43));
    live.advance(Frame(104), &mut s);
    let want: Vec<(u64, pe_seams::Hash)> =
        (48..=104).step_by(K as usize).map(|f| (f, live.grid_root(Frame(f)).expect("a live root"))).collect();
    assert_eq!(step_copy(&mut fork, &s, 104), want, "the fork's roots are live's");
    assert_eq!(step_copy(&mut copy, &s, 104), want, "and so are the copy's it was forked from");
}

/// The minimal recorded apply (`O`'s, pe-diverge's `Line::apply_recorded`): it steps exactly as the plain apply does,
/// so a copy applying every entry recorded keeps the live root at every cut. Its snapshot is the world just before the
/// entry, and its reads are not empty for an edit.
#[test]
fn a_recorded_apply_steps_as_the_plain_one_and_snapshots_the_world_before_the_entry() {
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut live = replica();
    live.advance(Frame(24), &mut s);
    let mut copy = OffLoop::of_present(&live, None).expect("a copy");
    live.advance(Frame(96), &mut s);
    let want: Vec<(u64, pe_seams::Hash)> =
        (32..=96).step_by(K as usize).map(|f| (f, live.grid_root(Frame(f)).expect("a live root"))).collect();
    let (mut got, mut recorded) = (Vec::new(), 0);
    while copy.frame().0 < 96 {
        let f = copy.frame();
        let entries = s.entries_at(f).unwrap_or_default();
        for e in apply_order(entries.iter(), <PeWorld as WorldModel>::phase) {
            let before = copy.replica().world().world().root();
            let (outcome, reads, snap) = copy.apply_recorded(e).expect("applied");
            assert!(matches!(outcome, pe_seams::Outcome::Applied { .. }), "{outcome:?}");
            assert_eq!(snap.world.root(), before, "the snapshot is the world before the entry");
            assert_ne!(copy.replica().world().world().root(), before, "the entry changed the world");
            assert!(!reads.is_empty(), "an edit reads the store");
            assert!(snap.motion.keys().all(|id| copy.replica().physics().has_body(*id)));
            recorded += 1;
        }
        if let Some(root) = copy.end_frame().expect("stepped") {
            got.push((copy.frame().0, root));
        }
    }
    assert_eq!(recorded, 3, "the drops at 40, 41 and 60");
    assert_eq!(got, want, "recording changes nothing the copy computes");
    assert_eq!(copy.faults(), 0);
}

/// S7 row 4b, piece 5: a `Branch` main took inside the gap, applied to an off-loop copy at the top of a frame. The copy
/// switches to the new line and records the branch. Its rows read back, a sealed original is used up once, and two
/// copies that take the same record step to the same roots, which differ from the unbranched line's (the root hashes
/// the line). A record naming another parent, or one pe-world refuses, leaves the copy as it was.
#[test]
fn a_branch_applied_to_a_copy_switches_its_line_and_records_the_branch() {
    use pe_replica::offloop::{ApplyBranchError, BranchRecord};
    use pe_world::branch::{BranchError, Sealed, Tail};
    let mut s = Source::default();
    let entries = scene();
    entries.iter().cloned().for_each(|e| s.add(e));
    let mut live = replica();
    live.advance(Frame(24), &mut s);
    let mut copy = OffLoop::of_present(&live, None).expect("a copy");
    // For the mid-frame check below: a copy at 24, whose next entries are the drops at 40.
    let mut mid = OffLoop::of_present(&live, None).expect("a copy");
    let line = copy.replica().world().world().line();
    let (first, second) = (&entries[0].entry, &entries[1]);
    let tail = Tail { chain: first.chain, member: first.author, head: first.seq };
    let sealed =
        Sealed { chain: first.chain, seq: first.seq + 1, entry: second.id(), payload: pe_seams::Hash([9; 32]) };
    let to = pe_seams::LineId(pe_seams::Hash([0x42; 32]));
    let record = BranchRecord { line: to, parent: line, tails: vec![tail], sealed: vec![sealed] };
    let before = copy.replica().world().world().root();
    // Refusals leave the copy as it was.
    let other = BranchRecord { parent: to, ..record.clone() };
    assert_eq!(copy.apply_branch(&other), Err(ApplyBranchError::WrongLine { at: line }));
    let twice = BranchRecord { tails: vec![tail, tail], ..record.clone() };
    assert_eq!(copy.apply_branch(&twice), Err(ApplyBranchError::Refused(BranchError::DuplicateChain(first.chain))));
    assert_eq!((copy.replica().world().world().line(), copy.replica().world().world().root()), (line, before));
    assert_eq!(copy.branch_row(), Ok(None), "never branched");
    // The branch.
    let mut fork = copy.fork(None).expect("a fork");
    copy.apply_branch(&record).expect("applied");
    fork.apply_branch(&record).expect("applied");
    assert_eq!(copy.replica().world().world().line(), to);
    assert!(copy.branch_row().expect("rows").is_some(), "the key-1 row");
    assert_eq!(copy.sealed(), Ok(vec![sealed]));
    let want = live_roots(&mut live, &mut s, 32, 64);
    let (got, forked) = (step_copy(&mut copy, &s, 64), step_copy(&mut fork, &s, 64));
    assert_eq!(got, forked, "two copies that take the same branch agree");
    assert!(got.iter().zip(&want).all(|(a, b)| a.0 == b.0 && a.1 != b.1), "the new line's roots: {got:?}");
    assert_eq!(copy.remove_sealed(sealed.chain, sealed.seq), Ok(true));
    assert_eq!(copy.remove_sealed(sealed.chain, sealed.seq), Ok(false), "used up once");
    assert_eq!(copy.sealed(), Ok(vec![]));
    // Mid-frame: a `Branch` takes effect at the top of its frame only.
    while mid.frame().0 < 64 && s.entries_at(mid.frame()).unwrap_or_default().is_empty() {
        mid.end_frame().expect("stepped");
    }
    let e = s.entries_at(mid.frame()).unwrap_or_default()[0].clone();
    mid.apply(&e).expect("applied");
    let at = mid.replica().world().world().line();
    assert_eq!(mid.apply_branch(&BranchRecord { parent: at, ..record }), Err(ApplyBranchError::MidFrame));
    assert_eq!((copy.faults(), fork.faults()), (0, 0));
}

/// The live replica's roots at the cut frames in `from..=to`.
fn live_roots(live: &mut ReplicaImpl<PeWorld>, s: &mut Source, from: u64, to: u64) -> Vec<(u64, pe_seams::Hash)> {
    live.advance(Frame(to), s);
    (from..=to).step_by(K as usize).map(|f| (f, live.grid_root(Frame(f)).expect("a live root"))).collect()
}

/// One ball dropped at `at`, by `b`'s member.
fn ball_drop(b: &mut EntryBuilder, at: u64, x: f64, y: f64) -> SignedEntry {
    let rows = vec![
        row(Transform::at(pos(x, y, 0.0))),
        row(Body {
            kind: body_kind::DYNAMIC,
            friction: 0.6,
            gravity_scale: 1.0,
            may_sleep: 1,
            grabbable: 1,
            ..Body::default()
        }),
        row(Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.2, 0.0, 0.0], ..Shape::default() }),
    ];
    let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    b.next(Class::Edit, Frame(at), Bytes::from(tx.encode()))
}

/// A cut of `s`'s entries stamped below `frame`, at `height`.
fn cut_of(s: &Source, height: u64, frame: u64) -> pe_seams::Cut {
    let mut heads: BTreeMap<_, pe_seams::ChainHead> = BTreeMap::new();
    for e in s.entries.range(..Frame(frame)).flat_map(|(_, es)| es) {
        let h = pe_seams::ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    let at = pe_seams::CutRef { line: pe_seams::LineId::origin(), height, frame: Frame(frame) };
    pe_seams::Cut { at, heads: heads.into_values().collect() }
}

/// S7 row 4b, piece 4, the staged switch: an off-loop copy `W` that differs from main at `A` (main has a ball `W`
/// lacks, and `W` has one main lacks) is installed on the live replica at `A` through `import_at_cut`. The live
/// replica's root at `A` becomes `W`'s, its roots below `A` stay, and its continuation with main's entries is `W`'s
/// continuation at every cut. Both forms: the diff against the live replica's own state at `A` (`saved_at_cut`),
/// and the import from empty that a member with no state of its own at `A` (a joiner) takes.
#[test]
fn a_copy_installed_at_a_gives_its_root_there_and_its_continuation() {
    let keys = keys();
    let mut world = genesis();
    world.set_member(keys.key(1), perm::EDIT);
    let new = |w: World| {
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = K;
        ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica")
    };
    let mut s = Source::default();
    scene().into_iter().for_each(|e| s.add(e));
    let mut b1 = EntryBuilder::new(&keys, 1);
    let mains = ball_drop(&mut b1, 30, -0.8, 1.5);
    let returners = ball_drop(&mut b1, 32, 0.9, 1.8);
    s.add(mains);
    let mut live = new(world.clone());
    live.advance(Frame(24), &mut s);
    let mut w = OffLoop::of_present(&live, None).expect("a copy");
    // W: main's entries but the drop at 30, plus the returner's at 32.
    let mut ws = Source::default();
    s.entries.values().flatten().filter(|e| e.entry.stamp != Frame(30)).cloned().for_each(|e| ws.add(e));
    ws.add(returners);
    step_copy(&mut w, &ws, 40);
    let (a, wroot) = w.root().expect("W's root at 40");
    assert_eq!(a, Frame(40));
    live.advance(Frame(40), &mut s);
    let cut = cut_of(&s, 5, 40);
    let root_a = live.root_at_cut(&cut, &mut s).expect("live's root at 40");
    assert_ne!(root_a, wroot, "W differs from main at A");
    let saved = live.saved_at_cut(&cut).expect("live's own state at A");
    let base = saved.downcast_ref::<World>().expect("a pe-world World");
    let diff = w.diff_from(base);
    assert!(diff.objects.len() >= 2, "both balls differ: {:?}", diff.objects);
    let import = w.cut_import(&cut, Some(base)).expect("an import");
    assert_eq!(import.absent.len(), 1, "main's ball, which W lacks");
    assert_eq!(live.import_at_cut(&pe_seams::GroupSel::Domain, import, &mut s), Ok(wroot), "S_A is W's state");
    // Below A the history is final and stays as it was. As for any rung-2 import, the replica no longer serves
    // live roots below the import's cut.
    assert_eq!(live.grid_root(Frame(32)), None);
    // A member with no state of its own at A: the import from empty.
    let mut joiner = new(world);
    let full = w.cut_import(&cut, None).expect("an import");
    assert!(full.absent.is_empty());
    assert_eq!(joiner.import_at_cut(&pe_seams::GroupSel::Domain, full, &mut s), Ok(wroot), "from empty too");
    // From A on, all three step main's entries alike.
    live.advance(Frame(72), &mut s);
    joiner.advance(Frame(72), &mut s);
    let want = step_copy(&mut w, &s, 72);
    let roots = |r: &mut ReplicaImpl<PeWorld>| {
        (48..=72).step_by(K as usize).map(|f| (f, r.grid_root(Frame(f)).expect("a root"))).collect::<Vec<_>>()
    };
    assert_eq!(roots(&mut live), want, "the live replica continues as W does");
    assert_eq!(roots(&mut joiner), want, "and so does the joiner");
    assert_eq!((live.faults(), joiner.faults(), w.faults()), (0, 0, 0));
}
