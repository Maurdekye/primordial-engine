//! Membership by stamp (M2 F4a; the M2 design note 5.1; pe-seams membership.rs): the world's replay decides who may
//! act, at each entry's place in the apply order, and pe-seams' `Membership` fold says the same without a world.
//!
//! - P2-7's two rows (moved to M2 by the coordinator): a kick recorded after a late entry its target
//!   stamped before it, and a late kick recorded after entries its target stamped later were applied. Each ends at
//!   the roots of a replica that replayed the whole list from genesis at once.
//! - A kicked key's entries in the kick's own frame: its hand input applies (phase `First`), and its other entries
//!   apply only if they sort before the kick.
//! - The cross-check: the world's member table and the fold's agree before every frame and before every
//!   second-phase entry, over random streams of admits, leaves, kicks and departures.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::world::{Phase, WorldModel};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, FinalCut, Frame, Hash, HostTime, MemberKey, Membership, ObjectId, Offset, Outcome,
    Pos, Replica, SignedEntry, gov_place,
};
use pe_sim::Transform;
use pe_world::components::{Body, Hand, Shape, body_kind, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, GENESIS, HandPose, Input, World, input_phase, perm};

const K: u64 = 8;
const B_HAND: u128 = 30;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn keys() -> TestKeys {
    TestKeys::new(5, 5)
}

/// Genesis: a floor; A (key 0) an admin and editor; B (key 1) an editor with one hand.
fn genesis() -> World {
    let keys = keys();
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::ADMIN | perm::EDIT);
    w.set_member(keys.key(1), perm::EDIT);
    w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(oid(1), Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(oid(1), Body { friction: 0.6, ..Body::default() }).expect("floor body");
    w.insert(oid(1), Shape { kind: shape_kind::BOX, size: [10.0, 0.5, 10.0], ..Shape::default() }).expect("shape");
    let b = keys.key(1);
    w.create(oid(B_HAND), None, b, GENESIS).expect("B's hand");
    w.insert(oid(B_HAND), Transform::at(pos(2.0, 0.1, 0.0))).expect("its transform");
    w.insert(oid(B_HAND), Hand { owner: b, ..Hand::default() }).expect("its row");
    w
}

/// An edit that drops a ball at x: it applies only while its author may edit.
fn drop_ball(b: &mut EntryBuilder, at: u64, x: f64) -> SignedEntry {
    let rows = vec![
        row(Transform::at(pos(x, 1.0, 0.0))),
        row(Body { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..Body::default() }),
        row(Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.2, 0.0, 0.0], ..Shape::default() }),
    ];
    let ops = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    b.next(Class::Edit, Frame(at), Bytes::from(tx.encode()))
}

fn kick(b: &mut EntryBuilder, at: u64, key: MemberKey) -> SignedEntry {
    b.next(Class::Protocol, Frame(at), pe_seams::Remove { key, reason: pe_seams::RemoveReason::Admin }.encode())
}

/// Entries at their stamps in the agreed order (stamp, tie rank, author, chain, seq), as pe-agree serves them.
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
        at.sort_by_key(gov_place);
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

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn replica() -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    ReplicaImpl::new(PeWorld::new(genesis(), DomainId(0)), config).expect("a replica")
}

fn roots(r: &mut ReplicaImpl<PeWorld>, to: u64) -> Vec<(u64, Hash)> {
    (0..=to).step_by(K as usize).filter_map(|f| r.grid_root(Frame(f)).map(|h| (f, h))).collect()
}

/// A replica that took every entry at once, from genesis: the oracle.
fn replayed(entries: &[SignedEntry], to: u64) -> ReplicaImpl<PeWorld> {
    let mut s = Source::default();
    entries.iter().cloned().for_each(|e| s.add(e));
    let mut r = replica();
    r.advance(Frame(to), &mut s);
    r
}

/// The world's member table with each member's permission bits.
fn members_of(w: &World) -> BTreeMap<MemberKey, u32> {
    w.snapshot(w.frame()).members().collect()
}

fn applied(r: &ReplicaImpl<PeWorld>, e: &SignedEntry) -> bool {
    matches!(r.outcome(&e.id()).map(|o| o.1), Some(Outcome::Applied { .. }))
}

fn refused(r: &ReplicaImpl<PeWorld>, e: &SignedEntry) -> bool {
    matches!(r.outcome(&e.id()).map(|o| o.1), Some(Outcome::Refused { .. }))
}

/// P2-7 (a): A kicks B at 10. B's edit stamped 8 is recorded only after the replica is past the kick: it applies at
/// 8, as B was a member there. B's edit stamped 12 is refused. The roots equal a replay of the whole list.
#[test]
fn a_kick_recorded_after_a_late_entry_its_target_stamped_before_it_lets_that_entry_apply() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let before = drop_ball(&mut b, 8, 0.0);
    let after = drop_ball(&mut b, 12, 1.0);
    let k = kick(&mut a, 10, keys.key(1));
    let mut s = Source::default();
    s.add(k.clone());
    s.add(after.clone());
    let mut r = replica();
    r.advance(Frame(16), &mut s);
    assert!(applied(&r, &k) && refused(&r, &after), "the kick applies and B's later edit is refused");
    s.add(before.clone());
    r.advance(Frame(32), &mut s);
    assert!(applied(&r, &before), "B's late edit stamped before the kick applies");
    assert!(applied(&r, &k) && refused(&r, &after));
    let mut oracle = replayed(&[k, before, after], 32);
    assert_eq!(roots(&mut r, 32), roots(&mut oracle, 32));
}

/// P2-7 (b): B's edits at 12 and 14 apply. A's kick stamped 10 arrives late: every replica re-runs from 10, and both
/// edits lose their effect. The roots equal a replay of the whole list.
#[test]
fn a_late_kick_takes_the_effect_of_its_targets_later_stamped_entries_away() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let first = drop_ball(&mut b, 12, 0.0);
    let second = drop_ball(&mut b, 14, 1.0);
    let k = kick(&mut a, 10, keys.key(1));
    let mut s = Source::default();
    s.add(first.clone());
    s.add(second.clone());
    let mut r = replica();
    r.advance(Frame(20), &mut s);
    assert!(applied(&r, &first) && applied(&r, &second), "applied before the kick is known");
    s.add(k.clone());
    r.advance(Frame(32), &mut s);
    assert!(applied(&r, &k), "the late kick");
    assert!(refused(&r, &first) && refused(&r, &second), "B's edits after the kick have no effect");
    let mut oracle = replayed(&[first, second, k], 32);
    assert_eq!(roots(&mut r, 32), roots(&mut oracle, 32));
}

/// In the kick's own frame: B's hand input applies (phase `First`, before every other entry of the frame), and B's
/// edits there apply only if they sort before the kick (fable-reviewer's condition 1 on the F4 plan).
#[test]
fn a_kicked_keys_entries_in_the_kicks_frame_apply_by_their_place() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let pose = HandPose { pos: pos(2.5, 0.1, 0.0), rot: [0.0, 0.0, 0.0, 1.0], grip: 0.5, engaged: true, fingers: None };
    let hand = b.next(
        Class::Input,
        Frame(10),
        Bytes::from(Input::Hand { hand: oid(B_HAND), poses: vec![pose], hold: 0 }.encode()),
    );
    assert_eq!(input_phase(&hand), 0, "a hand input");
    let k = kick(&mut a, 10, keys.key(1));
    let edits: Vec<SignedEntry> = (0..6).map(|i| drop_ball(&mut b, 10, i as f64)).collect();
    let mut all = vec![hand.clone(), k.clone()];
    all.extend(edits.iter().cloned());
    let r = replayed(&all, 16);
    assert!(applied(&r, &hand), "the hand input in the kick's frame");
    assert!(applied(&r, &k));
    // B's chain is one author, so its edits share one tie rank: they sort before the kick or after it together.
    let before = gov_place(&edits[0]) < gov_place(&k);
    for e in &edits {
        assert_eq!(applied(&r, e), before, "B's edit sorts {} the kick", if before { "before" } else { "after" });
        assert_eq!(refused(&r, e), !before);
    }
}

/// The world's member table and the fold's agree before every frame (the frame convention: the table at f has stepped
/// the frames below f) and before every second-phase entry, over random streams by five keys, members or not.
#[test]
fn the_worlds_members_and_the_fold_agree_at_every_frame_and_place() {
    let keys = keys();
    let roles = [perm::ADMIN | perm::EDIT, perm::EDIT];
    for seed in 1..=40u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut builders: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
        let mut by_frame: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
        for _ in 0..40 {
            let author = rnd(5) as usize;
            let target = keys.key(rnd(5) as usize);
            let stamp = rnd(30);
            let payload = match rnd(4) {
                0 => Bytes::from_static(pe_seams::LEAVE),
                1 => pe_seams::Admit::new(target, roles[rnd(2) as usize]).encode(),
                2 => pe_seams::Remove { key: target, reason: pe_seams::RemoveReason::Admin }.encode(),
                _ => pe_seams::Remove { key: target, reason: pe_seams::RemoveReason::Departed }.encode(),
            };
            by_frame.entry(stamp).or_default().push(builders[author].next(Class::Protocol, Frame(stamp), payload));
        }
        let world = genesis();
        let mut fold = Membership::at(Frame(0), members_of(&world));
        by_frame.values().flatten().for_each(|e| {
            fold.insert(e);
        });
        let mut pw = PeWorld::new(world, DomainId(0));
        let table = |pw: &PeWorld| members_of(pw.world());
        for f in 0..30 {
            assert_eq!(table(&pw), fold.table_at(Frame(f)), "seed {seed}: the table at frame {f}");
            let mut es = by_frame.remove(&f).unwrap_or_default();
            es.sort_by_key(gov_place);
            for e in &es {
                assert_eq!(PeWorld::phase(e), Phase::Second);
                assert_eq!(table(&pw), fold.table_before(&gov_place(e)), "seed {seed}: before {:?}", gov_place(e));
                let (outcome, _) = pw.apply(Frame(f), e);
                let changed = fold.takes_effect(e).expect("held");
                if changed {
                    assert!(matches!(outcome, Outcome::Applied { .. }), "seed {seed}: {outcome:?}");
                }
            }
        }
        assert_eq!(table(&pw), fold.table_at(Frame(30)), "seed {seed}: at the end");
    }
}

/// A forged admin claim has no effect (the user's ruling of 2026-12-08: an admin action by a key without a valid admin
/// grant is refused by every machine, each checking the grant itself). The grant is the table at the entry's place:
/// admin bits come only from genesis or from an admin's `Admit`. B, an editor, admits C as an admin (refused, so C is
/// no member); C kicks A (refused, no member); B kicks A (refused, no admin). A stays, A's later edit applies, and the
/// roots equal a world where none of the claims was written. (What then happens to B, the claimant, is F4b's: by the
/// user's ruling it is removed at the claim's place on every honest machine.)
#[test]
fn a_forged_admin_claim_is_refused_at_its_place_and_changes_nothing() {
    let keys = keys();
    let (mut a, mut b, mut c) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1), EntryBuilder::new(&keys, 2));
    let grant = b.next(Class::Protocol, Frame(4), pe_seams::Admit::new(keys.key(2), perm::ADMIN | perm::EDIT).encode());
    let by_c = kick(&mut c, 6, keys.key(0));
    let by_b = kick(&mut b, 7, keys.key(0));
    let edit = drop_ball(&mut a, 9, 0.0);
    let mut r = replayed(&[grant.clone(), by_c.clone(), by_b.clone(), edit.clone()], 24);
    for e in [&grant, &by_c, &by_b] {
        assert!(refused(&r, e), "{:?}", pe_seams::GovOp::of(e));
    }
    assert!(applied(&r, &edit));
    let members: Vec<MemberKey> = members_of(r.world().world()).into_keys().collect();
    let mut want = vec![keys.key(0), keys.key(1)];
    want.sort();
    assert_eq!(members, want, "A and B, no C");
    let mut clean = replayed(&[edit], 24);
    assert_eq!(roots(&mut r, 24), roots(&mut clean, 24), "the claims left no trace");
}

/// Known limit (@fable-reviewer's review of F4a): the world can refuse an admin's valid `Admit` for a reason the fold
/// can't see. Here the joiner's first hand id is taken already, so `World::admit` fails (`Duplicate`), the replica
/// refuses the entry and writes no row, and the fold adds the key anyway. Nothing reads the fold in F4a. F4b must
/// close this before pe-agree reads it, by writing the member row in the world even when the hands can't be made
/// (pe-world's call) or by another rule; this row then turns into "the fold and the world agree".
#[test]
fn an_admit_the_world_cant_spawn_leaves_the_fold_and_the_world_apart_known_limit() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let d = keys.key(3);
    let admit = a.next(Class::Protocol, Frame(4), pe_seams::Admit::new(d, perm::EDIT).encode());
    let mut world = genesis();
    let taken = ObjectId::hand(admit.entry.line, d, 0, Frame(4));
    world.create(taken, None, MemberKey([1; 32]), GENESIS).expect("an object at the joiner's first hand id");
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    let mut r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config).expect("a replica");
    let mut s = Source::default();
    s.add(admit.clone());
    r.advance(Frame(8), &mut s);
    assert!(refused(&r, &admit), "the world can't make the hands: {:?}", r.outcome(&admit.id()));
    assert!(!members_of(r.world().world()).contains_key(&d), "so it writes no row");
    let mut fold = Membership::at(Frame(0), members_of(&world));
    fold.insert(&admit);
    assert_eq!(fold.takes_effect(&admit), Some(true), "the fold sees an admin's Admit of a non-member");
    assert!(fold.is_member_at(&d, Frame(5)), "known limit: the fold holds a member the world doesn't");
}
