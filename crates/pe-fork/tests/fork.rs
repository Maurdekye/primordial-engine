//! Forks (logic.md 10.4.1): a fork refuses what the world refuses, its rollback replays to the same roots, its
//! history stays bounded however long it runs, it never changes the live replica, and the crate can't reach the line.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_fork::{Fork, ForkError, KEEP, MAX_STEP};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, FinalCut, Finalized, Frame, Hash, HostTime, LineId,
    MemberKey, ObjectId, Offset, Outcome, Pos, Replica, SignedEntry,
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
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

/// The fork's author: the live editor's key, as the local member's would be.
fn me() -> MemberKey {
    keys().key(0)
}

/// Genesis: a static floor (1), and an editor (key 0).
fn genesis() -> World {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(me(), perm::EDIT);
    w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(oid(1), Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(oid(1), Body { friction: 0.6, ..Body::default() }).expect("floor body");
    let floor = Shape { kind: shape_kind::BOX, density: 500.0, size: [10.0, 0.5, 10.0], ..Shape::default() };
    w.insert(oid(1), floor).expect("floor shape");
    w
}

fn drop_ball(x: f64, y: f64) -> Transaction {
    let ball = Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.25, 0.0, 0.0], ..Shape::default() };
    let body = Body { kind: body_kind::DYNAMIC, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, ..Body::default() };
    let rows = vec![row(Transform::at(pos(x, y, 0.0))), row(body), row(ball)];
    tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }])
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.entries.entry(f).or_default().push(e);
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

fn config() -> ReplicaConfig {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config
}

/// A live replica with one ball dropped at frame 2, stepped to 32 and finalized at 16: its `Cv`.
fn live() -> (ReplicaImpl<PeWorld>, Source) {
    let keys = keys();
    let mut b = EntryBuilder::new(&keys, 0);
    let first = b.next(Class::Edit, Frame(2), Bytes::from(drop_ball(0.0, 1.0).encode()));
    let mut s = Source::default();
    s.add(first.clone());
    let mut r = ReplicaImpl::new(PeWorld::new(genesis(), DomainId(0)), config()).expect("a replica");
    r.advance(Frame(32), &mut s);
    let head = ChainHead { chain: first.entry.chain, author: first.entry.author, seq: 1, entry: first.id() };
    let cut = Cut { at: CutRef { line: LineId::origin(), height: 2, frame: Frame(16) }, heads: vec![head] };
    let root = r.live_root(Frame(16)).expect("live");
    assert_eq!(r.root_at_cut(&cut, &mut s), Ok(root));
    assert_eq!(r.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    (r, s)
}

fn fork(live: &ReplicaImpl<PeWorld>) -> Fork {
    Fork::at_agreed(live, config(), LineId::origin(), me(), None).expect("a fork at Cv")
}

fn roots(f: &mut Fork, from: u64, to: u64) -> Vec<(u64, Hash)> {
    (from..=to).step_by(K as usize).filter_map(|n| f.root_at(Frame(n)).map(|h| (n, h))).collect()
}

/// A fork starts at `Cv` and applies through pe-world's own `apply`: an edit the world takes is applied, one it
/// refuses (a delete of an object that doesn't exist) is refused, each with the world's outcome.
#[test]
fn a_fork_refuses_what_the_world_refuses() {
    let (live, _) = live();
    let mut f = fork(&live);
    assert_eq!((f.start(), f.frame()), (Frame(16), Frame(16)));
    let good = f.apply(&drop_ball(1.0, 2.0));
    let bad = f.apply(&tx(vec![Op::Delete { id: Target::Existing(oid(999)) }]));
    f.step(4).expect("4 frames");
    assert!(matches!(f.outcome(&good), Some((Frame(16), Outcome::Applied { .. }))), "{:?}", f.outcome(&good));
    assert!(matches!(f.outcome(&bad), Some((Frame(16), Outcome::Refused { .. }))), "{:?}", f.outcome(&bad));
    assert_eq!(f.world().physical().len(), 3, "the floor, the live ball and the fork's ball");
    assert_eq!(live.world().world().physical().len(), 2, "the live world has no fork ball");
}

/// A rollback rewinds the fork and replays it from its own history: the roots after are the roots before. Rollbacks
/// to the present, below the start, or past what it keeps are refused.
#[test]
fn a_fork_s_rollback_replays_to_the_same_roots() {
    let (live, _) = live();
    let mut f = fork(&live);
    f.apply(&drop_ball(0.5, 3.0));
    f.step(40).expect("40 frames");
    let before = roots(&mut f, 16, 56);
    assert_eq!(before.len(), 6);
    assert!(before.windows(2).all(|w| w[0].1 != w[1].1), "the world moves: {before:?}");
    f.rollback(Frame(20)).expect("a rollback");
    assert_eq!(f.frame(), Frame(56));
    assert_eq!(roots(&mut f, 16, 56), before);
    assert_eq!(f.replica().faults(), 0);
    assert_eq!(f.rollback(Frame(56)), Err(ForkError::NotPast { asked: Frame(56), frame: Frame(56) }));
    assert_eq!(f.rollback(Frame(15)), Err(ForkError::NotKept { asked: Frame(15), lowest: Frame(16) }));
    assert_eq!(f.step(MAX_STEP + 1), Err(ForkError::TooManyFrames { asked: MAX_STEP + 1, max: MAX_STEP }));
}

/// The fork finalizes its own cuts (@vdw-physics's L3): past its first keep window its floor follows the present
/// within `KEEP` frames, what it holds stays bounded however long it runs, a rollback below the floor is refused, and
/// one within it still replays to the same roots.
#[test]
fn a_fork_s_history_stays_bounded() {
    let (live, _) = live();
    let mut f = fork(&live);
    f.apply(&drop_ball(0.0, 2.0));
    let mut held = Vec::new();
    for _ in 0..4 {
        f.step(MAX_STEP).expect("a full step");
        held.push((f.replica().held_count(), f.replica().live_kept()));
        let floor = f.replica().floor_frame();
        assert!(f.frame().0 - floor.0 <= KEEP + KEEP / 2 + K, "floor {floor:?} at {:?}", f.frame());
    }
    assert!(held.windows(2).all(|w| w[0] == w[1] || w[1].0 <= w[0].0 + 1), "bounded: {held:?}");
    let lowest = f.lowest_rollback();
    assert!(lowest > f.start());
    assert!(matches!(f.rollback(Frame(lowest.0 - 1)), Err(ForkError::NotKept { .. })));
    let now = f.frame().0;
    let before = roots(&mut f, now - 64, now);
    f.rollback(Frame(now - 40)).expect("within the keep");
    assert_eq!(roots(&mut f, now - 64, now), before);
    assert_eq!((f.replica().faults(), f.stuck_finalizes()), (0, 0));
}

/// Isolation by construction (logic.md 10.4.1): pe-fork depends on neither pe-agree nor pe-net, so nothing it holds
/// can reach the line's transport.
#[test]
fn pe_fork_cannot_reach_the_line() {
    let manifest = include_str!("../Cargo.toml");
    for dep in ["pe-agree", "pe-net", "pe-net-crypto", "pe-app", "pe-api"] {
        let line = format!("\n{dep} =");
        assert!(!manifest.contains(&line), "pe-fork must not depend on {dep}");
    }
}
