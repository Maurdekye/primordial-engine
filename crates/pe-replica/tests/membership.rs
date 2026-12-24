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
    Class, DomainId, EntrySource, Frame, Hash, HostTime, MemberKey, Membership, ObjectId, Offset, Outcome, Pos,
    Replica, SignedEntry, gov_place,
};
use pe_sim::Transform;
use pe_world::components::{Collider, Hand, RigidBody, body_kind, shape_kind};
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
    w.set_member(keys.key(0), perm::ADMIN | perm::EDITOR);
    w.set_member(keys.key(1), perm::EDITOR);
    w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("floor");
    w.insert(oid(1), Transform::at(pos(0.0, -0.5, 0.0))).expect("floor transform");
    w.insert(oid(1), RigidBody { friction: 0.6, ..RigidBody::STATIC_DEFAULT }).expect("floor body");
    w.insert(oid(1), Collider { kind: shape_kind::BOX, size: [10.0, 0.5, 10.0], ..Collider::default() })
        .expect("shape");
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
        row(RigidBody { kind: body_kind::DYNAMIC, gravity_scale: 1.0, ..RigidBody::STATIC_DEFAULT }),
        row(Collider {
            kind: shape_kind::SPHERE,
            density: 800.0,
            own_density: 1,
            size: [0.2, 0.0, 0.0],
            ..Collider::default()
        }),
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
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn replica() -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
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
    let roles = [perm::ADMIN | perm::EDITOR, perm::EDITOR];
    let mut returns = [0; 2];
    // Few returns find their player and an admin still in, so many streams.
    for seed in 1..=200u64 {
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
            let payload = match rnd(5) {
                0 => Bytes::from_static(pe_seams::LEAVE),
                4 => pe_seams::Return::of_member(target).encode(),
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
        let hands =
            |pw: &PeWorld, k| pw.hands().into_iter().filter(|h| h.owner == k).map(|h| h.hand).collect::<Vec<_>>();
        for f in 0..30 {
            assert_eq!(table(&pw), fold.table_at(Frame(f)), "seed {seed}: the table at frame {f}");
            let mut es = by_frame.remove(&f).unwrap_or_default();
            es.sort_by_key(gov_place);
            for e in &es {
                assert_eq!(PeWorld::phase(e), Phase::Second);
                assert_eq!(table(&pw), fold.table_before(&gov_place(e)), "seed {seed}: before {:?}", gov_place(e));
                let back = pe_seams::Return::of(e).flatten().map(|r| r.key);
                let before = back.map(|k| hands(&pw, k));
                let (outcome, _) = pw.apply(Frame(f), e);
                let changed = fold.takes_effect(e).expect("held");
                if changed {
                    assert!(matches!(outcome, Outcome::Applied { .. }), "seed {seed}: {outcome:?}");
                }
                // (M3 A8, 1i) A return by an admin gives the member new hands, one that does nothing leaves it as it was.
                if let (Some(k), Some(before)) = (back, before) {
                    let opened =
                        fold.table_before(&gov_place(e)).get(&e.entry.author).is_some_and(|r| r & perm::ADMIN != 0)
                            && changed;
                    let old = hands(&pw, k).iter().any(|h| before.contains(h));
                    assert!(
                        before.is_empty() || old != opened,
                        "seed {seed}: old hands {old}, a return in effect {opened}"
                    );
                    returns[usize::from(opened)] += 1;
                }
            }
        }
        assert_eq!(table(&pw), fold.table_at(Frame(30)), "seed {seed}: at the end");
    }
    assert!(returns.iter().all(|n| *n > 10), "returns with no effect, and in effect: {returns:?}");
}

/// The whole table of roles, over random streams of every entry that changes it: the world's is the fold's before every
/// entry and after every frame, and so is that of a fold that starts in the middle from the world's table there, as a
/// joiner's does. Whoever comes in has two new hands, whoever goes has none.
#[test]
fn the_world_s_table_of_roles_is_the_fold_s_and_a_joiner_s() {
    let keys = keys();
    let mut seen: BTreeMap<String, u32> = BTreeMap::new();
    for seed in 1..=300u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rnd = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut builders: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
        let line = builders[0].next_unsigned(Class::Protocol, Frame(0), Bytes::new()).line;
        let mut before = Vec::new();
        let mut by_frame: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
        for _ in 0..60 {
            let (author, stamp) = (rnd(5) as usize, Frame(rnd(30)));
            let payload = pe_seams::test_util::gov_payload(&keys, 5, author, line, stamp, &before, &mut rnd);
            before.push(builders[author].next(Class::Protocol, stamp, payload));
            by_frame.entry(stamp.0).or_default().extend(before.last().cloned());
        }
        // Chance hardly ever makes a claim that is proven: B, in from the start, shows that A gave them a right, in an entry
        // that never got here.
        if seed % 3 == 0 {
            let at = Frame(rnd(6));
            let given = pe_seams::SetStanding {
                chosen: Some(pe_seams::Held::ADMIN),
                ..pe_seams::SetStanding::about(keys.key(1))
            };
            let given = EntryBuilder::new(&keys, 0).next(Class::Protocol, at, given.encode());
            let kick = pe_seams::Remove { key: keys.key(2 + rnd(3) as usize), reason: pe_seams::RemoveReason::Admin };
            let claim = pe_seams::gov::with_proof(&kick.encode(), &given).expect("it fits");
            by_frame.entry(at.0).or_default().push(builders[1].next(Class::Protocol, at, claim));
        }
        let world = genesis();
        let gov = |w: &World| w.snapshot(w.frame()).gov().clone();
        let fold_from = |base: Frame, table: pe_seams::GovTable| {
            let mut fold = Membership::on(base, table);
            by_frame.values().flatten().for_each(|e| {
                fold.insert(e);
            });
            fold
        };
        let fold = fold_from(Frame(0), gov(&world));
        let mut pw = PeWorld::new(world, DomainId(0));
        let hands =
            |pw: &PeWorld, k| pw.hands().into_iter().filter(|h| h.owner == k).map(|h| h.hand).collect::<Vec<_>>();
        let joins_at = rnd(30);
        let mut joiner = None;
        for f in 0..30 {
            if f == joins_at {
                joiner = Some(fold_from(Frame(f), gov(pw.world())));
            }
            let mut es = by_frame.get(&f).cloned().unwrap_or_default();
            es.sort_by_key(gov_place);
            for e in &es {
                let place = gov_place(e);
                let before = fold.gov_before(&place).into_owned();
                assert_eq!(gov(pw.world()), before, "seed {seed}: before {place:?}");
                let had: BTreeMap<_, _> = (0..5).map(|i| keys.key(i)).map(|k| (k, hands(&pw, k))).collect();
                let act = fold.action_at(&place);
                let (outcome, _) = pw.apply(Frame(f), e);
                let Some((_, does)) = act else {
                    // Only a `Leave` with a proof, which is none: the author stays.
                    assert!(
                        e.entry.payload.len() > pe_seams::LEAVE.len() && e.entry.payload.ends_with(pe_seams::LEAVE)
                    );
                    assert_eq!(gov(pw.world()), before, "seed {seed}: {outcome:?}");
                    *seen.entry("a leave with a proof".into()).or_default() += 1;
                    continue;
                };
                let done = matches!(outcome, Outcome::Applied { .. });
                assert!(done || !does.has_effect(), "seed {seed}: {does:?}, yet {outcome:?}");
                let after = gov(pw.world());
                for (k, had) in had {
                    let has = hands(&pw, k);
                    // Hands are named by the frame they came at: twice in one frame, they are the same.
                    let same = before.members().get(&k).is_some_and(|m| m.since == Frame(f));
                    match (does.opens() == Some(k), after.contains(&k)) {
                        (true, _) => {
                            assert!(
                                has.len() == 2 && (same || !has.iter().any(|h| had.contains(h))),
                                "seed {seed}: {does:?}"
                            );
                        }
                        (_, true) => assert!(had.iter().all(|h| has.contains(h)), "seed {seed}: {does:?}"),
                        (_, false) => assert!(has.is_empty(), "seed {seed}: {does:?}"),
                    }
                }
                let kind = format!("{does:?}");
                let kind = kind.split(" {").next().unwrap_or_default().to_owned();
                *seen.entry(kind).or_default() += 1;
            }
            let table = gov(pw.world());
            assert_eq!(table, *fold.gov_at(Frame(f + 1)), "seed {seed}: after frame {f}");
            if let Some(j) = &joiner {
                assert_eq!(table, *j.gov_at(Frame(f + 1)), "seed {seed}: a joiner from {joins_at}, after frame {f}");
            }
            let rights: BTreeMap<_, _> = table.all_rights().collect();
            assert_eq!(members_of(pw.world()), rights, "seed {seed}: the rights every check reads");
        }
    }
    println!("what the entries did: {seen:?}");
    let all = ["Opens", "Reopens", "Closes", "Forged", "Role", "Row", "Rules", "Present", "Proven"];
    let nothing = ["NotAllowed", "NoRight", "KeptOut", "Stale", "NoRole", "NoMember", "GoneAlready", "LastAdmin"];
    let more = ["InUse", "Chosen", "NoChange"];
    let nothing = nothing.iter().chain(&more).map(|w| format!("Nothing({w})"));
    let kinds = all.iter().map(|k| k.to_string()).chain(nothing).chain(["a leave with a proof".into()]);
    for kind in kinds {
        assert!(seen.get(&kind).is_some_and(|n| *n >= 10), "{kind} is hardly ever seen: {seen:?}");
    }
}

/// Option A, row 1 (the user's rulings of 2026-12-08; M2 F4b): a forged admin claim, an `Admit` or a kick by an author
/// with a row but without ADMIN at its place, applies as its author's leave with the note `ForgedAdmin`, and the claimed
/// action does nothing. B, an editor, kicks A at 7: A stays, and B has no row from that place on. B's hand input at 7
/// applies (first phase). B's edits at 7 apply only if they sort before the claim, and its edit at 8 is refused.
/// Delivered late, the claim ends at a full replay's roots. Twin: B admits C as an admin, and C gets no row while B is
/// out. Pin: C, with no row, kicking A is refused, and nobody goes.
#[test]
fn a_forged_admin_claim_applies_as_its_authors_leave_at_its_place() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let pose = HandPose { pos: pos(2.5, 0.1, 0.0), rot: [0.0, 0.0, 0.0, 1.0], grip: 0.5, engaged: true, fingers: None };
    let hand = b.next(
        Class::Input,
        Frame(7),
        Bytes::from(Input::Hand { hand: oid(B_HAND), poses: vec![pose], hold: 0 }.encode()),
    );
    let claim = kick(&mut b, 7, keys.key(0));
    let at7: Vec<SignedEntry> = (0..4).map(|i| drop_ball(&mut b, 7, i as f64)).collect();
    let at8 = drop_ball(&mut b, 8, 4.0);
    let by_a = drop_ball(&mut a, 9, 0.0);
    let mut all = vec![hand.clone(), claim.clone(), at8.clone(), by_a.clone()];
    all.extend(at7.iter().cloned());
    let mut r = replayed(&all, 24);
    assert!(forged(&r, &claim, keys.key(1)), "the claim: {:?}", r.outcome(&claim.id()));
    assert!(applied(&r, &hand), "B's hand input at the claim's frame");
    let before = gov_place(&at7[0]) < gov_place(&claim);
    for e in &at7 {
        assert_eq!(applied(&r, e), before, "B's edit at 7 sorts {} the claim", if before { "before" } else { "after" });
    }
    assert!(refused(&r, &at8), "B's edit at 8, after it left");
    assert!(applied(&r, &by_a), "A stays and edits");
    assert_eq!(members_of(r.world().world()).into_keys().collect::<Vec<_>>(), vec![keys.key(0)], "A alone");
    // Delivered late: the same roots as the full replay.
    let mut s = Source::default();
    all.iter().filter(|e| e.id() != claim.id()).cloned().for_each(|e| s.add(e));
    let mut late = replica();
    late.advance(Frame(24), &mut s);
    s.add(claim.clone());
    late.advance(Frame(24), &mut s);
    assert_eq!(roots(&mut late, 24), roots(&mut r, 24), "the late claim ends at the full replay's roots");
    // Twin: B admits C as an admin. C gets no row, and B is out.
    let mut b2 = EntryBuilder::new(&keys, 1);
    let grant =
        b2.next(Class::Protocol, Frame(4), pe_seams::Admit::new(keys.key(2), perm::ADMIN | perm::EDITOR).encode());
    let r = replayed(std::slice::from_ref(&grant), 12);
    assert!(forged(&r, &grant, keys.key(1)), "the forged Admit: {:?}", r.outcome(&grant.id()));
    assert_eq!(members_of(r.world().world()).into_keys().collect::<Vec<_>>(), vec![keys.key(0)], "no C, no B");
    // Pin: a key with no row is no claimant. Its kick is refused, and nobody goes.
    let mut c = EntryBuilder::new(&keys, 2);
    let by_c = kick(&mut c, 6, keys.key(0));
    let r = replayed(std::slice::from_ref(&by_c), 12);
    assert!(refused(&r, &by_c));
    let mut want = vec![keys.key(0), keys.key(1)];
    want.sort();
    assert_eq!(members_of(r.world().world()).into_keys().collect::<Vec<_>>(), want, "A and B stay");
}

/// Whether `e` applied as a forged admin claim of `author` (`Note::ForgedAdmin`).
fn forged(r: &ReplicaImpl<PeWorld>, e: &SignedEntry, author: MemberKey) -> bool {
    matches!(r.outcome(&e.id()).map(|o| o.1),
        Some(Outcome::Applied { notes, .. }) if notes.contains(&pe_seams::Note::ForgedAdmin { author }))
}

/// An admin's `Admit` whose spawn fails still records the member, as the fold counts it (M2 F4b; pe-world's
/// `World::admission`). Here the joiner's first hand id is taken already. F4a pinned this as a known limit (the world
/// wrote no row); now the entry applies with `Note::SpawnFailed`, the joiner is a member with no hands, and the fold
/// and the world agree.
#[test]
fn an_admit_whose_spawn_fails_still_records_the_member_as_the_fold_does() {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let d = keys.key(3);
    let admit = a.next(Class::Protocol, Frame(4), pe_seams::Admit::new(d, perm::EDITOR).encode());
    let mut world = genesis();
    let taken = ObjectId::hand(admit.entry.line, d, 0, Frame(4));
    world.create(taken, None, MemberKey([1; 32]), GENESIS).expect("an object at the joiner's first hand id");
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    let mut r = ReplicaImpl::new(PeWorld::new(world.clone(), DomainId(0)), config).expect("a replica");
    let mut s = Source::default();
    s.add(admit.clone());
    r.advance(Frame(8), &mut s);
    assert!(
        matches!(r.outcome(&admit.id()).map(|o| o.1),
            Some(Outcome::Applied { notes, .. }) if notes == [pe_seams::Note::SpawnFailed { key: d }]),
        "applied, without hands: {:?}",
        r.outcome(&admit.id())
    );
    assert_eq!(members_of(r.world().world()).get(&d), Some(&perm::EDITOR), "the member is recorded");
    let mut fold = Membership::at(Frame(0), members_of(&world));
    fold.insert(&admit);
    assert_eq!(fold.takes_effect(&admit), Some(true), "the fold counts an admin's Admit of a non-member");
    assert_eq!(fold.table_at(Frame(8)), members_of(r.world().world()), "the fold and the world agree");
}

/// (M2, join alignment C1, the user's choice (a)) The cap in the world: A fills the session to
/// [`pe_seams::MAX_MEMBERS`] at frame 2, and its `Admit` of one more key at frame 3 is refused `Full`, with no row and
/// no hands, as the fold voids it. After a member's `Leave` at 4, the same key admitted again at 5 is recorded. The
/// world's table and the fold's agree at every frame.
#[test]
fn an_admit_past_the_cap_is_refused_full_as_the_fold_voids_it() {
    let keys = keys();
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let world = genesis();
    let start = members_of(&world).len();
    let fill: Vec<SignedEntry> = (0..pe_seams::MAX_MEMBERS - start)
        .map(|i| {
            a.next(
                Class::Protocol,
                Frame(2),
                pe_seams::Admit::new(MemberKey([0x40 + i as u8; 32]), perm::EDITOR).encode(),
            )
        })
        .collect();
    let extra = MemberKey([0x7f; 32]);
    let over = a.next(Class::Protocol, Frame(3), pe_seams::Admit::new(extra, perm::EDITOR).encode());
    let left = b.next(Class::Protocol, Frame(4), Bytes::from_static(pe_seams::LEAVE));
    let again = a.next(Class::Protocol, Frame(5), pe_seams::Admit::new(extra, perm::EDITOR).encode());
    let mut fold = Membership::at(Frame(0), members_of(&world));
    let mut pw = PeWorld::new(world, DomainId(0));
    let mut by_frame: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for e in fill.iter().chain([&over, &left, &again]) {
        fold.insert(e);
        by_frame.entry(e.entry.stamp.0).or_default().push(e.clone());
    }
    for f in 0..8u64 {
        assert_eq!(members_of(pw.world()), fold.table_at(Frame(f)), "the table at frame {f}");
        let mut es = by_frame.remove(&f).unwrap_or_default();
        es.sort_by_key(gov_place);
        for e in &es {
            let (outcome, _) = pw.apply(Frame(f), e);
            if e.id() == over.id() {
                assert!(
                    matches!(outcome, Outcome::Refused { reason: pe_seams::Reason::Full { limit }, .. }
                        if limit as usize == pe_seams::MAX_MEMBERS),
                    "the Admit past the cap: {outcome:?}"
                );
                assert_eq!(fold.takes_effect(e), Some(false), "the fold voids it too");
            }
        }
    }
    assert_eq!(members_of(pw.world()).len(), pe_seams::MAX_MEMBERS);
    assert!(members_of(pw.world()).contains_key(&extra), "admitted again once a place was free");
}
