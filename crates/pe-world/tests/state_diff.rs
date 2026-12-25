//! The two-merge state diff (pe-world `World::changed_since`, @coordinator-opus): what differs between
//! two states of a world, found by the hash tree, and put back so the first becomes the second.

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome};
use pe_sim::Transform;
use pe_world::components::Name;
use pe_world::edit::{Actor, Op, Target, Transaction};
use pe_world::tree::table;
use pe_world::{BlobStore, Claim, GENESIS, Read, World, perm};

fn oid(k: u128) -> ObjectId {
    ObjectId::from_u128(k)
}

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn edit(w: &mut World, b: &mut EntryBuilder, ops: Vec<Op>) {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let e = b.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let (o, _) = w.apply_edit(Frame(1), &e);
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
}

fn rename(w: &mut World, id: ObjectId, to: &str) {
    let text = w.blobs().put(to.as_bytes());
    w.insert(id, Name { text }).expect("name");
}

/// Ids spread over the whole id space (a multiplicative hash), so the tries have inner nodes at many depths.
fn spread(k: u128) -> ObjectId {
    oid(k.wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835) | 1)
}

/// A world of `n` objects: every eighth a root, the rest under the nearest root before them, each with a transform
/// and a name.
fn world(n: u128) -> World {
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys().key(0), perm::EDITOR);
    let owner = MemberKey([1; 32]);
    let mut root = None;
    for k in 0..n {
        let id = spread(k);
        let parent = if k % 8 == 0 { None } else { root };
        w.create(id, parent, owner, GENESIS).expect("created");
        let at = match parent {
            Some(_) => Transform::local([0.0, 0.5, k as f64]),
            None => Transform::at(Pos::ORIGIN.checked_add(Offset([k as f64, 0.0, 0.0])).unwrap()),
        };
        w.insert(id, at).expect("transform");
        rename(&mut w, id, &format!("o{k}"));
        if parent.is_none() {
            root = Some(id);
        }
    }
    w
}

/// The full comparison: every id either state has, or that the tests make (`spread` below 1,000), whose leaf or
/// tombstone differs.
fn brute(a: &World, b: &World) -> Vec<ObjectId> {
    let ids: BTreeSet<ObjectId> = a.store().objects().chain(b.store().objects()).chain((0..1000).map(spread)).collect();
    ids.into_iter().filter(|&id| a.object_hash(id) != b.object_hash(id) || a.tombstone(id) != b.tombstone(id)).collect()
}

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// `count` random changes to `w` (of `n` objects at first): renames, new objects (roots and children), deletes, moves.
fn churn(w: &mut World, n: u128, count: usize, seed: u64) {
    let mut r = Lcg(seed);
    let mut b = EntryBuilder::new(&keys(), 0);
    let mut fresh = 0;
    for _ in 0..count {
        let live = w.store().objects().collect::<Vec<_>>();
        let pick = |r: &mut Lcg| live[r.below(live.len() as u64) as usize];
        match r.below(4) {
            0 => {
                let x = pick(&mut r);
                rename(w, x, &format!("churned {}", r.below(1000)));
            }
            1 => {
                fresh += 1;
                let id = spread(n + fresh);
                let parent = (r.below(2) == 0).then(|| pick(&mut r));
                w.create(id, parent, MemberKey([1; 32]), GENESIS).expect("created");
                w.insert(id, Transform::local([0.0, 1.0, 0.0])).expect("transform");
            }
            2 if live.len() > 4 => {
                let x = pick(&mut r);
                edit(w, &mut b, vec![Op::Delete { id: Target::Existing(x) }]);
            }
            _ => {
                let (x, p) = (pick(&mut r), pick(&mut r));
                let mut ancestors = std::iter::successors(Some(p), |&a| w.store().parent(a));
                if ancestors.any(|a| a == x) {
                    continue;
                }
                let op = Op::Reparent {
                    id: Target::Existing(x),
                    parent: Target::Existing(p),
                    index: None,
                    keep_world: true,
                };
                edit(w, &mut b, vec![op]);
            }
        }
    }
}

#[test]
fn a_clone_differs_in_nothing() {
    let a = world(40);
    let d = a.clone().changed_since(&a);
    assert!(d.is_empty(), "{d:?}");
    assert!(World::new(1, BlobStore::default()).changed_since(&World::new(1, BlobStore::default())).is_empty());
}

#[test]
fn a_row_write_is_its_object_alone() {
    let a = world(40);
    let mut s = a.clone();
    rename(&mut s, spread(13), "renamed");
    let d = s.changed_since(&a);
    assert_eq!(d.objects, [spread(13)]);
    assert!(d.tables.is_empty() && !d.config && !d.physics_global);
}

#[test]
fn a_delete_names_the_object_and_nobody_beside_it() {
    let a = world(16);
    let mut s = a.clone();
    let mut b = EntryBuilder::new(&keys(), 0);
    // 2 is under root 0, between 1 and 3.
    edit(&mut s, &mut b, vec![Op::Delete { id: Target::Existing(spread(2)) }]);
    let d = s.changed_since(&a);
    assert!(s.tombstone(spread(2)).is_some());
    assert_eq!(d.objects, [spread(2)]);
    assert_eq!(d.objects, brute(&a, &s));
    assert!(d.tables.is_empty(), "the tombstone is keyed by its object: {:?}", d.tables);
}

#[test]
fn a_table_change_is_its_keyed_row() {
    let a = world(8);
    let mut s = a.clone();
    s.set_member(keys().key(1), perm::EDITOR);
    let d = s.changed_since(&a);
    assert_eq!(d.reads, [Read::Member(keys().key(1))]);
    assert!(d.tables.is_empty() && d.objects.is_empty(), "{d:?}");
    let _ = table::GOVERNANCE;
}

/// The two-merge case (@coordinator-opus): merge 1's change set holds the table rows that differ, W2
/// gets exactly those, and B2's other rows stay: a role merge 1 changed and one B2 changed, a claim of each.
#[test]
fn a_put_back_of_table_rows_keeps_the_others_rows() {
    let pre = world(8);
    let hold =
        |m: u8, hand: u128| Claim { hand: oid(hand), member: MemberKey([m; 32]), since: Frame(0), until: Frame(100) };
    let mut s = pre.clone();
    s.set_member(MemberKey([0x41; 32]), perm::EDITOR);
    s.set_claim(spread(1), hold(7, 900)).expect("claim");
    let d = s.changed_since(&pre);
    assert!(
        d.reads.contains(&Read::Member(MemberKey([0x41; 32]))) && d.reads.contains(&Read::Claim(spread(1))),
        "{d:?}"
    );
    let mut w = pre.clone();
    w.set_member(MemberKey([0x42; 32]), perm::EDITOR);
    w.set_claim(spread(2), hold(8, 901)).expect("claim");
    let got = w.put_back(&s, &d.reads, &[]).expect("put back");
    assert!(w.permits(MemberKey([0x41; 32]), perm::EDITOR) && w.permits(MemberKey([0x42; 32]), perm::EDITOR));
    assert_eq!(w.claims().find(|c| c.0 == spread(1)), Some((spread(1), hold(7, 900))));
    assert_eq!(w.claims().find(|c| c.0 == spread(2)), Some((spread(2), hold(8, 901))), "B2's own hold stays");
    assert_eq!(got.tables, [Read::Member(MemberKey([0x41; 32]))]);
    assert!(got.released.is_empty());
}

/// The agreed table's rows are put back together: a change of a role's rights, and a new role that somebody holds, come over
/// as they are, and no player is left with rights of their own for it. A role only the target has goes, and whoever has it
/// there keeps what they could do. Red with each row put back by itself, the players before the roles.
#[test]
fn putting_back_a_change_of_the_roles_gives_the_table_it_came_from() {
    use pe_seams::{Act, GUEST_ROLE, GovOp, Held, Relation, Row, SetMatrix, SetStanding};
    let [ana, gus, kim] = [0x51, 0x52, 0x53].map(|k| MemberKey([k; 32]));
    let step = |w: &mut World, op: GovOp| {
        let mut gov = w.gov_for(ana, None).clone();
        let does = gov.step(&Act { by: ana, at: Frame(2), op: op.clone(), proof: Vec::new() });
        assert!(does.has_effect(), "{op:?}: {does:?}");
        w.set_gov(gov);
    };
    let matrix = GovOp::Matrix;
    let choose = |key, role| {
        let chosen = Some(Held { role, own: None });
        GovOp::Standing(SetStanding { chosen, ..SetStanding::about(key) })
    };
    let new = |role| matrix(SetMatrix::New { role, name: "Builder".into(), rights: perm::EDIT });
    let mut pre = world(8);
    pre.set_member(ana, perm::ADMIN);
    step(&mut pre, matrix(SetMatrix::Cell { row: Row::Stranger, role: GUEST_ROLE }));
    for key in [gus, kim] {
        step(&mut pre, GovOp::Admit { key, held: None, relation: Relation::Stranger });
    }
    let rights = matrix(SetMatrix::Rights { role: GUEST_ROLE, rights: perm::EDIT });
    let cell = matrix(SetMatrix::Cell { row: Row::FriendOfPlayer, role: GUEST_ROLE });
    let changes = [
        vec![rights.clone()],
        vec![new(9), choose(gus, 9)],
        vec![rights, new(9), choose(kim, 9)],
        // Nobody's own row: whoever has the target's role isn't named.
        vec![cell],
    ];
    for change in changes {
        let mut s = pre.clone();
        change.iter().for_each(|op| step(&mut s, op.clone()));
        let mut w = pre.clone();
        w.put_back(&s, &s.changed_since(&pre).reads, &[]).expect("put back");
        assert!(w.changed_since(&s).is_empty(), "{change:?}");
        // The target has a role of its own.
        let mut w = pre.clone();
        step(&mut w, new(12));
        step(&mut w, choose(gus, 12));
        let d = s.changed_since(&pre);
        let named = d.reads.contains(&Read::Member(gus));
        let could = w.snapshot(Frame(2)).gov().rights(&gus);
        w.put_back(&s, &d.reads, &[]).expect("put back");
        let now = w.snapshot(Frame(2)).gov().clone();
        assert!(now.place(12).is_none() && now.rights(&kim) == s.snapshot(Frame(2)).gov().rights(&kim), "{change:?}");
        let want = if named { s.snapshot(Frame(2)).gov().rights(&gus) } else { could };
        assert_eq!(now.rights(&gus), want, "{change:?}");
    }
}

#[test]
fn the_difference_is_what_a_full_compare_finds() {
    for seed in 1..=12 {
        let a = world(300);
        let mut s = a.clone();
        churn(&mut s, 300, 1 + 6 * seed as usize, seed);
        let d = s.changed_since(&a);
        assert_eq!(d.objects, brute(&a, &s), "seed {seed}");
        // And the other way round.
        assert_eq!(a.changed_since(&s).objects, d.objects, "seed {seed}");
        // Nor does it matter which way the root goes.
        let (mut before, mut after) = (a.clone(), s.clone());
        before.go_by_cell(true);
        after.go_by_cell(true);
        let by_cell = after.changed_since(&before);
        assert_eq!((by_cell.objects, by_cell.reads, by_cell.tables), (d.objects, d.reads, d.tables), "seed {seed}");
    }
}

#[test]
fn putting_back_the_diff_makes_the_first_state_the_second() {
    for seed in 1..=12 {
        let pre = world(200);
        let mut s = pre.clone();
        churn(&mut s, 200, 2 + 4 * seed as usize, seed);
        let d = s.changed_since(&pre);
        let mut w = pre.clone();
        w.put_back(&s, &d.reads, &[]).expect("put back");
        // What was hung somewhere without an entry left no mark; what is put back does.
        [&mut w, &mut s].into_iter().for_each(World::settle_apart_anew);
        let left = w.changed_since(&s);
        assert!(left.is_empty(), "seed {seed}: {left:?}");
    }
}
