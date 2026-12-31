//! The edit path (world-model.md 7; acceptance 11 items 1-7 and 14).

use bytes::Bytes;
use pe_core::{Frame, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Note, Outcome, Reason, SignedEntry, Version};
use pe_sim::{ComponentId, Transform};
use pe_world::components::{BodyState, Light, Protection, RigidBody, SimSize, Standard, ids, light_kind};
use pe_world::edit::{Actor, Op, Precondition, Row, Target, Transaction, content_hash};
use pe_world::{BlobStore, Claim, Footprint, World, perm};

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn at(x: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap()
}

struct Fx {
    keys: TestKeys,
    a: EntryBuilder,
    b: EntryBuilder,
    w: World,
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 3);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR);
    w.set_member(keys.key(1), perm::EDITOR);
    Fx { a: EntryBuilder::new(&keys, 0), b: EntryBuilder::new(&keys, 1), keys, w }
}

fn entry(b: &mut EntryBuilder, t: &Transaction) -> SignedEntry {
    b.next(Class::Edit, Frame(1), Bytes::from(t.encode()))
}

fn apply(w: &mut World, e: &SignedEntry) -> (Outcome, Footprint) {
    w.apply_edit(Frame(1), e)
}

fn created(o: &Outcome) -> Vec<ObjectId> {
    match o {
        Outcome::Applied { created, .. } => created.clone(),
        r => panic!("refused: {r:?}"),
    }
}

fn refused(o: &Outcome) -> (Option<u32>, Reason) {
    match o {
        Outcome::Refused { op, reason } => (*op, reason.clone()),
        a => panic!("applied: {a:?}"),
    }
}

/// A root table at x = 5 and a ball on it, by member A.
fn table_and_ball(f: &mut Fx) -> (ObjectId, ObjectId, SignedEntry) {
    let t = tx(vec![
        Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(Transform::at(at(5.0)))] },
        Op::Create {
            new: 1,
            parent: Target::New(0),
            index: None,
            rows: vec![row(Transform::local([0.0, 1.0, 0.0])), row(RigidBody::STATIC_DEFAULT)],
        },
    ]);
    let e = entry(&mut f.a, &t);
    let ids = created(&apply(&mut f.w, &e).0);
    (ids[0], ids[1], e)
}

/// L4 (b): an edit lists in `Footprint::touched` every object whose `Node` record it wrote: the parent whose versions
/// an op stamped and the neighbours whose links it rewrote. An object it left alone isn't listed.
#[test]
fn touched_lists_the_records_an_edit_writes_beyond_its_rows() {
    let mut f = fx();
    let local = |x: f64| row(Transform::local([x, 0.0, 0.0]));
    let t = tx(vec![
        Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(Transform::at(at(0.0)))] },
        Op::Create { new: 1, parent: Target::New(0), index: None, rows: vec![local(1.0)] },
        Op::Create { new: 2, parent: Target::New(0), index: None, rows: vec![local(2.0)] },
        Op::Create { new: 3, parent: Target::New(0), index: None, rows: vec![local(3.0)] },
        Op::Create { new: 4, parent: Target::Root, index: None, rows: vec![row(Transform::at(at(9.0)))] },
    ]);
    let ids = created(&apply(&mut f.w, &entry(&mut f.a, &t)).0);
    let [g, a, b, c, q] = [ids[0], ids[1], ids[2], ids[3], ids[4]];

    // A create between a and b writes no other object; the new one is in `created` only.
    let between = f.w.store().place_at(g, ObjectId::NONE, 1).0;
    let t = tx(vec![Op::Create { new: 0, parent: Target::Existing(g), index: Some(between), rows: vec![local(1.5)] }]);
    let (o, fp) = apply(&mut f.w, &entry(&mut f.a, &t));
    let d = created(&o)[0];
    assert_eq!(f.w.store().children(g).collect::<Vec<_>>(), [a, d, b, c]);
    assert_eq!(fp.touched, [], "neither the parent nor a neighbour");

    // Nor does a delete of b.
    let (_, fp) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(b) }])));
    assert_eq!(fp.removed, [b]);
    assert_eq!(fp.touched, []);

    // A reparent of c to q writes c, and q, which had nothing below it until then: that has the mark from now on
    // (world-model.md 3.5a).
    let t =
        tx(vec![Op::Reparent { id: Target::Existing(c), parent: Target::Existing(q), index: None, keep_world: false }]);
    let (_, fp) = apply(&mut f.w, &entry(&mut f.a, &t));
    assert_eq!(fp.reparented, [(c, false)]);
    assert_eq!(fp.touched.iter().copied().collect::<std::collections::BTreeSet<_>>(), [c, q].into());

    // A row write stamps only its own object's version.
    let t = tx(vec![Op::SetRow { id: Target::Existing(a), row: local(1.25) }]);
    let (_, fp) = apply(&mut f.w, &entry(&mut f.a, &t));
    assert_eq!(fp.touched, [a]);

    // A refused edit lists nothing.
    let t = tx(vec![Op::Delete { id: Target::Existing(d) }, Op::SetRow { id: Target::Existing(b), row: local(0.0) }]);
    let (o, fp) = apply(&mut f.w, &entry(&mut f.a, &t));
    assert!(matches!(o, Outcome::Refused { .. }), "{o:?}");
    assert!(fp.touched.is_empty());
}

fn ver(e: &SignedEntry, op: u32) -> Version {
    Version { entry: e.id(), op }
}

fn state(w: &World) -> u64 {
    w.store().state_hash()
}

#[test]
fn edits_alone_and_combined() {
    let mut f = fx();
    let (table, ball, e0) = table_and_ball(&mut f);
    let s = f.w.snapshot(Frame(0));
    assert_eq!(s.children(table), [ball]);
    assert_eq!(s.info(ball).unwrap().creator, f.keys.key(0));
    assert_eq!(s.info(ball).unwrap().version, ver(&e0, 1));
    assert_eq!(s.info(table).unwrap().version, ver(&e0, 0), "a child's creation says nothing about its parent");
    assert!(s.info(ball).unwrap().types.contains(&"SimSize".to_string()), "every object gets a SimSize");
    // SetRow, SetField, RemoveRow and Reparent in one transaction.
    let red = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Default::default() };
    let t = tx(vec![
        Op::SetRow { id: Target::Existing(ball), row: row(red) },
        Op::SetField {
            id: Target::Existing(ball),
            component: ids::STANDARD,
            instance: 0,
            field: 8, // roughness (fields sorted by offset: the six maps, color, emissive, roughness, ...)
            value: 0.25f32.to_le_bytes().to_vec(),
        },
        Op::RemoveRow {
            id: Target::Existing(ball),
            component: ids::RIGID_BODY,
            instance: 0,
            tag: s.row_tag(ball, "Body").unwrap(),
        },
        Op::Reparent { id: Target::Existing(ball), parent: Target::Root, index: None, keep_world: true },
    ]);
    let e1 = entry(&mut f.a, &t);
    let (o, fp) = apply(&mut f.w, &e1);
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
    let s = f.w.snapshot(Frame(0));
    let a = s.fields(ball, "Standard").unwrap();
    assert_eq!(a.iter().find(|(k, _)| k == "roughness").unwrap().1, pe_world::Value::F(0.25));
    assert!(s.fields(ball, "Body").is_none());
    assert_eq!(s.parent(ball), None);
    assert_eq!(s.world_transform(ball).unwrap().pos, Pos::ORIGIN.checked_add(Offset([5.0, 1.0, 0.0])).unwrap());
    assert_eq!(s.info(ball).unwrap().version, ver(&e1, 3));
    assert_eq!(fp.rows, [(ball, ids::STANDARD), (ball, ids::STANDARD), (ball, ids::RIGID_BODY)]);
    assert_eq!(fp.reparented, [(ball, true)]);
    // Delete.
    let e2 = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(table) }]));
    let (_, fp) = apply(&mut f.w, &e2);
    assert_eq!(fp.removed, [table]);
    assert!(!f.w.store().exists(table) && f.w.store().exists(ball));
}

#[test]
fn all_or_nothing_and_dry_run() {
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let before = state(&f.w);
    let t = tx(vec![
        Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) },
        Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] },
        Op::Delete { id: Target::Existing(ObjectId::from_u128(999)) },
    ]);
    let e = entry(&mut f.a, &t);
    let dry = f.w.dry_run(Frame(1), &e);
    assert_eq!(state(&f.w), before, "a dry run changes nothing");
    let (o, fp) = apply(&mut f.w, &e);
    assert_eq!(o, dry, "a dry run gives the live outcome");
    assert_eq!(refused(&o), (Some(2), Reason::Unknown(ObjectId::from_u128(999))));
    assert_eq!(fp, Footprint::default());
    assert_eq!(state(&f.w), before, "the failed last op undid the first two");
}

#[test]
fn rule_2_stale_preconditions() {
    let mut f = fx();
    let (_, ball, e0) = table_and_ball(&mut f);
    let read = ver(&e0, 1);
    let guarded = |is: Version| Transaction {
        preconditions: vec![Precondition::Version { id: ball, component: ComponentId::TRANSFORM, instance: 0, is }],
        ..tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Transform::local([0.0, 2.0, 0.0])) }])
    };
    // B edits the ball first; A's edit, based on the earlier read, is stale and names B's entry.
    let eb = entry(
        &mut f.b,
        &tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Transform::local([1.0, 1.0, 0.0])) }]),
    );
    created(&apply(&mut f.w, &eb).0);
    let ea = entry(&mut f.a, &guarded(read));
    let (op, reason) = refused(&apply(&mut f.w, &ea).0);
    assert_eq!(op, None);
    assert_eq!(reason, Reason::Stale { precondition: 0, current: ver(&eb, 0), winner: eb.id() });
    // With no intervening edit it applies.
    let ea2 = entry(&mut f.a, &guarded(ver(&eb, 0)));
    created(&apply(&mut f.w, &ea2).0);
    // A Content precondition covers every writer; an ObjectVersion one covers the whole object.
    let bytes = f.w.store().get_raw(ComponentId::TRANSFORM, ball).unwrap().to_vec();
    let content = Transaction {
        preconditions: vec![Precondition::Content {
            id: ball,
            component: ComponentId::TRANSFORM,
            instance: 0,
            hash: content_hash(&bytes),
        }],
        ..tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }])
    };
    let mut w2 = f.w.clone();
    assert!(matches!(apply(&mut w2, &entry(&mut f.a.clone(), &content)).0, Outcome::Applied { .. }));
    let obj =
        Transaction { preconditions: vec![Precondition::ObjectVersion { id: ball, is: ver(&eb, 0) }], ..tx(vec![]) };
    assert!(matches!(refused(&apply(&mut f.w.clone(), &entry(&mut f.a.clone(), &obj)).0).1, Reason::Stale { .. }));
}

#[test]
fn trusted_writes_never_make_a_version_stale() {
    let mut f = fx();
    let (_, ball, e0) = table_and_ball(&mut f);
    // A trusted write stands in for the physics write-back: the row changes, its version does not.
    let mut w = f.w.clone();
    let mut t = *w.store().get::<Transform>(ball).unwrap();
    t.pos[0] = 0.5;
    w.insert(ball, t).unwrap();
    let guarded = Transaction {
        preconditions: vec![Precondition::Version {
            id: ball,
            component: ComponentId::TRANSFORM,
            instance: 0,
            is: ver(&e0, 1),
        }],
        ..tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }])
    };
    assert!(matches!(apply(&mut w, &entry(&mut f.a, &guarded)).0, Outcome::Applied { .. }));
}

#[test]
fn rule_3_the_later_plain_write_stands() {
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let paint = |c: f32| {
        tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard { color: [c; 4], ..Default::default() }) }])
    };
    let ea = entry(&mut f.a, &paint(0.25));
    let eb = entry(&mut f.b, &paint(0.75));
    created(&apply(&mut f.w, &ea).0);
    let (o, _) = apply(&mut f.w, &eb);
    let Outcome::Applied { overwrote, .. } = o else { panic!() };
    assert_eq!(overwrote, [ver(&ea, 0)], "the overwritten author is named");
    let a: &Standard = f.w.store().get(ball).unwrap();
    assert_eq!(a.color, [0.75; 4]);
}

#[test]
fn delete_against_add_on_both_orders() {
    // world-model.md 7.5, the user's rule: delete first orphans the add-on; delete second destroys it.
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let add_on = |p: ObjectId| {
        tx(vec![Op::Create {
            new: 0,
            parent: Target::Existing(p),
            index: None,
            rows: vec![row(Transform::local([0.0, 0.0, 2.0]))],
        }])
    };
    let delete = tx(vec![Op::Delete { id: Target::Existing(table) }]);
    let base = f.w.clone();
    let (a0, b0) = (f.a.clone(), f.b.clone());
    let del = entry(&mut f.a, &delete);
    let add = entry(&mut f.b, &add_on(ball)); // under the table's child: a depth-2 descendant of the deleted table

    // Delete first: the add-on becomes a root at its parent's last place, with a note.
    let mut w1 = base.clone();
    apply(&mut w1, &del);
    let (o, _) = apply(&mut w1, &add);
    let Outcome::Applied { created, notes, .. } = o else { panic!("{o:?}") };
    assert_eq!(notes, [Note::Orphaned { object: created[0], deleted_by: del.id() }]);
    let s = w1.snapshot(Frame(0));
    assert_eq!(s.parent(created[0]), None);
    // The ball was at (5, 1, 0); the add-on's local (0, 0, 2) puts it at (5, 1, 2).
    assert_eq!(s.world_transform(created[0]).unwrap().pos, Pos::ORIGIN.checked_add(Offset([5.0, 1.0, 2.0])).unwrap());

    // Delete second: everything is destroyed.
    let mut w2 = base.clone();
    created_ok(&apply(&mut w2, &add).0);
    apply(&mut w2, &del);
    assert_eq!(w2.store().objects().len(), 0);

    // Both sides delete the table: the later transaction's other ops still apply.
    let mut w3 = base;
    let (mut a, mut b) = (a0, b0);
    apply(&mut w3, &entry(&mut a, &delete));
    let both = tx(vec![
        Op::Delete { id: Target::Existing(table) },
        Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] },
    ]);
    let e = entry(&mut b, &both);
    let (o, _) = apply(&mut w3, &e);
    let Outcome::Applied { created, notes, .. } = o else { panic!("{o:?}") };
    assert_eq!(created.len(), 1);
    assert!(matches!(notes[0], Note::AlreadyDeleted { object, .. } if object == table));
    // Other ops on a deleted object refuse the transaction.
    let set = tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }]);
    assert!(
        matches!(refused(&apply(&mut w3, &entry(&mut b, &set)).0).1, Reason::Deleted { object, .. } if object == ball)
    );
}

fn created_ok(o: &Outcome) {
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
}

#[test]
fn ids_do_not_depend_on_order() {
    let mut f = fx();
    let make = tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }]);
    let ea = entry(&mut f.a, &make);
    let eb = entry(&mut f.b, &make);
    let (mut w1, mut w2) = (f.w.clone(), f.w.clone());
    let x = [created(&apply(&mut w1, &ea).0), created(&apply(&mut w1, &eb).0)];
    let y = [created(&apply(&mut w2, &eb).0), created(&apply(&mut w2, &ea).0)];
    assert_eq!((x[0][0], x[1][0]), (y[1][0], y[0][0]));
    assert!(w1.store().objects().eq(w2.store().objects()));
    // Whoever really makes an id gets it (2.1): an entry applied once more makes the same object again, and there is one.
    let (again, fp) = apply(&mut w1, &ea);
    assert_eq!((created(&again), fp.pushed_out), (x[0].clone(), x[0].clone()));
    assert!(w1.store().objects().eq(w2.store().objects()));
    // Two ops with one New index overlap.
    let dup = tx(vec![
        Op::Create { new: 3, parent: Target::Root, index: None, rows: vec![] },
        Op::Create { new: 3, parent: Target::Root, index: None, rows: vec![] },
    ]);
    assert_eq!(refused(&apply(&mut w1, &entry(&mut f.a, &dup)).0), (Some(1), Reason::NewIndexOverlap));
}

#[test]
fn holds_permissions_and_protections() {
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let (ka, kb) = (f.keys.key(0), f.keys.key(1));
    f.w.set_claim(ball, Claim { hand: table, member: kb, since: Frame(0), until: Frame(u64::MAX) }).unwrap();
    // While held: delete of it or an ancestor, and pose edits, are refused; a recolour passes.
    let del = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(table) }]));
    assert_eq!(refused(&apply(&mut f.w, &del).0).1, Reason::Held { by: kb });
    let pose = entry(&mut f.a, &tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Transform::IDENTITY) }]));
    assert_eq!(refused(&apply(&mut f.w, &pose).0).1, Reason::Held { by: kb });
    let paint = entry(&mut f.a, &tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }]));
    created_ok(&apply(&mut f.w, &paint).0);
    f.w.clear_claim(ball);
    // No EDIT, no edit.
    let mut c = EntryBuilder::new(&f.keys, 2);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut c, &tx(vec![]))).0).1, Reason::NoPermission);
    // Only the creator may protect, and only as themselves.
    let protect = |k| tx(vec![Op::SetRow { id: Target::Existing(table), row: row(Protection { owner: k }) }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &protect(kb))).0).1, Reason::Protected { owner: ka });
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &protect(kb))).0).1, Reason::Protected { owner: ka });
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &protect(ka))).0);
    // Nobody else may remove it, or add one inside the protected subtree.
    let tag = f.w.snapshot(Frame(0)).row_tag(table, "Protection").unwrap();
    let unprotect =
        tx(vec![Op::RemoveRow { id: Target::Existing(table), component: ids::PROTECTION, instance: 0, tag }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &unprotect)).0).1, Reason::Protected { owner: ka });
    let inner = tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Protection { owner: kb }) }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &inner)).0).1, Reason::Protected { owner: ka });
    // Other edits stay under the ordinary permissions.
    created_ok(
        &apply(
            &mut f.w,
            &entry(&mut f.b, &tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }])),
        )
        .0,
    );
    // An agent acts as its principal only.
    let agent = |p| Transaction {
        actor: Actor::Agent { harness: "Claude Code".into(), principal: p, requested_by: None },
        ..tx(vec![])
    };
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &agent(ka))).0);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &agent(kb))).0).1, Reason::Invalid { field: None });
}

#[test]
fn edits_may_not_write_engine_rows_or_cycles() {
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    for c in [ComponentId::NODE, ids::BODY_STATE, ids::HAND] {
        let t = tx(vec![Op::SetRow {
            id: Target::Existing(ball),
            row: Row { component: c, instance: 0, bytes: vec![0; 8] },
        }]);
        assert!(matches!(refused(&apply(&mut f.w, &entry(&mut f.a, &t)).0).1, Reason::Invalid { .. }));
    }
    let cycle = tx(vec![Op::Reparent {
        id: Target::Existing(table),
        parent: Target::Existing(ball),
        index: None,
        keep_world: false,
    }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &cycle)).0).1, Reason::Cycle);
    let nan = tx(vec![Op::SetRow {
        id: Target::Existing(ball),
        row: row(Standard { roughness: f32::NAN, ..Default::default() }),
    }]);
    assert!(matches!(refused(&apply(&mut f.w, &entry(&mut f.a, &nan)).0).1, Reason::Invalid { field: Some(_) }));
}

#[test]
fn codec_is_canonical_and_total() {
    let place = |n| Some(pe_sim::Place::from_u128(n));
    let t = Transaction {
        inline: vec![],
        actor: Actor::Agent { harness: "h".into(), principal: pe_core::MemberKey([3; 32]), requested_by: None },
        label: Some("make the balls blue".into()),
        preconditions: vec![
            Precondition::Exists(ObjectId::from_u128(5)),
            Precondition::Absent(ObjectId::from_u128(6)),
            Precondition::Children { id: ObjectId::from_u128(5), is: 1 << 100 },
        ],
        ops: vec![
            Op::Create { new: 0, parent: Target::Root, index: place(2), rows: vec![row(Standard::default())] },
            Op::Reparent {
                id: Target::New(0),
                parent: Target::Existing(ObjectId::from_u128(5)),
                index: None,
                keep_world: true,
            },
            Op::SetField { id: Target::New(0), component: ids::STANDARD, instance: 0, field: 7, value: vec![0; 12] },
            Op::RemoveRow { id: Target::New(0), component: ids::LIGHT, instance: 0, tag: 0x1234 },
            Op::Copy { source: Target::New(0), new: 1, parent: Target::Root, index: place(u128::MAX), size: 1, of: 7 },
            Op::Delete { id: Target::New(0) },
        ],
        blobs: vec![pe_world::BlobRef::of(b"x")],
    };
    let b = t.encode();
    assert_eq!(Transaction::decode(&b), Some(t.clone()));
    // Every truncation and every one-byte extension is refused; nothing panics.
    for n in 0..b.len() {
        assert_eq!(Transaction::decode(&b[..n]), None, "prefix {n}");
    }
    let mut long = b.clone();
    long.push(0);
    assert_eq!(Transaction::decode(&long), None);
    // Arbitrary bytes, and single-byte corruptions of a valid encoding: decode or refuse, and anything that decodes
    // re-encodes to the same bytes.
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..20_000 {
        let n = (next() % 200) as usize;
        let junk: Vec<u8> = (0..n).map(|_| next() as u8).collect();
        if let Some(t) = Transaction::decode(&junk) {
            assert_eq!(t.encode(), junk);
        }
        let mut c = b.clone();
        let i = (next() as usize) % c.len();
        c[i] ^= 1 << (next() % 8);
        if let Some(t) = Transaction::decode(&c) {
            assert_eq!(t.encode(), c);
        }
    }
    // And an applier fed garbage refuses it as malformed.
    let mut f = fx();
    let e = f.a.next(Class::Edit, Frame(1), Bytes::from_static(b"\x07garbage"));
    assert_eq!(refused(&f.w.apply_edit(Frame(1), &e).0), (None, Reason::Malformed));
}

fn inverse(o: &Outcome) -> Transaction {
    match o {
        Outcome::Applied { inverse: Some(b), .. } => Transaction::decode(b).expect("the inverse decodes"),
        o => panic!("no inverse: {o:?}"),
    }
}

#[test]
fn copy_takes_derived_ids_in_depth_first_order() {
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let t = tx(vec![
        Op::Copy {
            source: Target::Existing(table),
            new: 0,
            parent: Target::Root,
            index: None,
            size: 2,
            of: pe_world::edit::copied_mark(&[table, ball]),
        },
        // The copy's indices are 0 (the table) and 1 (the ball): a Create at 1 overlaps.
        Op::Create { new: 1, parent: Target::Root, index: None, rows: vec![] },
    ]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &t)).0), (Some(1), Reason::NewIndexOverlap));
    let t = tx(vec![Op::Copy {
        source: Target::Existing(table),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 2,
        of: pe_world::edit::copied_mark(&[table, ball]),
    }]);
    let ids = created(&apply(&mut f.w, &entry(&mut f.a, &t)).0);
    assert_eq!(ids.len(), 2);
    let s = f.w.snapshot(Frame(0));
    assert_eq!(s.children(ids[0]), [ids[1]]);
    assert_eq!(s.world_transform(ids[1]).unwrap().pos, s.world_transform(ball).unwrap().pos);
    assert!(s.fields(ids[1], "Body").is_some(), "rows and all");
    // Only the owner copies a protected object.
    let protect = tx(vec![Op::SetRow { id: Target::Existing(table), row: row(Protection { owner: f.keys.key(0) }) }]);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &protect)).0);
    let t = tx(vec![Op::Copy {
        source: Target::Existing(ball),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[ball]),
    }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &t)).0).1, Reason::Protected { owner: f.keys.key(0) });
}

#[test]
fn revert_of_a_delete_restores_the_same_ids() {
    // Acceptance 6: delete a referenced object, apply the outcome's inverse, and the reference resolves again.
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let before = f.w.snapshot(Frame(0));
    let t = ComponentId::TRANSFORM;
    let row_version = f.w.store().row_version(t, ball);
    assert!(row_version.is_some_and(|v| v.op == 1), "written by the creating entry's op 1");
    let del = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(table) }]));
    let (o, _) = apply(&mut f.w, &del);
    assert!(!f.w.store().exists(ball));
    let undo = entry(&mut f.a, &inverse(&o));
    let (o2, fp) = apply(&mut f.w, &undo);
    created_ok(&o2);
    assert_eq!(fp.created, [table, ball]);
    let s = f.w.snapshot(Frame(0));
    assert_eq!(s.children(table), [ball]);
    assert_eq!(s.world_transform(ball), before.world_transform(ball));
    assert_eq!(s.fields(ball, "Body"), before.fields(ball, "Body"));
    // Row versions come back as they were; object versions move to the Undelete.
    assert_eq!(f.w.store().row_version(t, ball), row_version);
    assert_eq!(s.info(ball).unwrap().version, ver(&undo, 0));
    assert!(f.w.tombstone(ball).is_none());
    // Undelete of a live object, or of one never deleted, is refused.
    let again = entry(&mut f.a, &tx(vec![Op::Undelete { id: ball }]));
    assert_eq!(refused(&apply(&mut f.w, &again).0).1, Reason::Exists(ball));
}

/// Two machines hold one world, and one of them wrote the bodies' `BodyState` rows at a cut the other passed over. A
/// deleted body leaves the same tombstone on both, and undeleted it has no such row on either until the next cut.
#[test]
fn a_tombstone_is_the_same_whichever_cuts_wrote_the_bodies_rows() {
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let mut other = f.w.clone();
    let falling = BodyState { linear: [0.0, -3.0, 0.0], awake: 1, digest: [7; 32], ..BodyState::default() };
    f.w.write_physics(&[(ball, falling)], pe_core::Hash([1; 32]));
    assert!(f.w.store().get::<BodyState>(ball).is_some() && other.store().get::<BodyState>(ball).is_none());
    let del = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(ball) }]));
    let undo = entry(&mut f.a, &tx(vec![Op::Undelete { id: ball }]));
    for w in [&mut f.w, &mut other] {
        created_ok(&apply(w, &del).0);
    }
    assert!(f.w.tombstone(ball).is_some_and(|t| t.rows.iter().any(|r| r.0 == ids::RIGID_BODY)), "it keeps the others");
    assert_eq!(f.w.tombstone(ball), other.tombstone(ball));
    for w in [&mut f.w, &mut other] {
        created_ok(&apply(w, &undo).0);
        assert!(w.store().get::<RigidBody>(ball).is_some() && w.store().get::<BodyState>(ball).is_none());
    }
}

/// An edit that names a `BodyState` row's content is refused with one reason, whether the machine's row is the one the
/// author read, another cut's or none yet.
#[test]
fn a_content_precondition_on_a_body_state_is_refused_whatever_the_row_holds() {
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let falling = |v: f32| BodyState { linear: [0.0, v, 0.0], awake: 1, ..BodyState::default() };
    let (none, mut other) = (f.w.clone(), f.w.clone());
    f.w.write_physics(&[(ball, falling(-3.0))], pe_core::Hash([1; 32]));
    other.write_physics(&[(ball, falling(-2.0))], pe_core::Hash([2; 32]));
    let hash = content_hash(f.w.store().get_raw(ids::BODY_STATE, ball).unwrap());
    let t = Transaction {
        preconditions: vec![Precondition::Content { id: ball, component: ids::BODY_STATE, instance: 0, hash }],
        ..tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }])
    };
    let e = entry(&mut f.a, &t);
    for (which, mut w) in [("as read", f.w), ("another cut's", other), ("none", none)] {
        assert_eq!(refused(&apply(&mut w, &e).0), (None, Reason::Invalid { field: None }), "{which}");
    }
}

#[test]
fn revert_of_edits_restores_rows_and_is_stale_after_another_edit() {
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let t = tx(vec![
        Op::SetRow { id: Target::Existing(ball), row: row(Standard { color: [0.5; 4], ..Default::default() }) },
        Op::SetRow { id: Target::Existing(ball), row: row(Transform::local([3.0, 0.0, 0.0])) },
        Op::Reparent { id: Target::Existing(ball), parent: Target::Root, index: None, keep_world: true },
        Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] },
    ]);
    let (o, _) = apply(&mut f.w, &entry(&mut f.a, &t));
    let inv = inverse(&o);
    // Reverting at once restores every row and link (versions aside, which move to the revert).
    let mut w = f.w.clone();
    created_ok(&apply(&mut w, &entry(&mut f.a.clone(), &inv)).0);
    let s = w.snapshot(Frame(0));
    assert_eq!(s.parent(ball), Some(table));
    assert_eq!(s.children(table), [ball]);
    assert!(s.fields(ball, "Standard").is_none());
    assert_eq!(w.store().get::<Transform>(ball), Some(&Transform::local([0.0, 1.0, 0.0])));
    // After someone else's edit to a row it set, the revert is stale rather than undoing their work.
    let other = tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) }]);
    created_ok(&apply(&mut f.w, &entry(&mut f.b, &other)).0);
    assert!(matches!(refused(&apply(&mut f.w, &entry(&mut f.a, &inv)).0).1, Reason::Stale { .. }));
}

#[test]
fn tombstones_expire_after_a_minute() {
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(table) }])));
    let expires = f.w.tombstone(table).unwrap().expires;
    assert_eq!(expires, Frame(1 + 60 * 60), "one minute at 60 Hz from the delete's frame");
    f.w.end_frame(Frame(expires.0 - 1));
    assert!(f.w.tombstone(table).is_some());
    f.w.end_frame(expires);
    assert!(f.w.tombstone(table).is_none());
    // After expiry an op naming the id is refused as unknown, and an add-on no longer orphans.
    let add = tx(vec![Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &add)).0).1, Reason::Unknown(table));
}

fn notes(o: &Outcome) -> Vec<Note> {
    match o {
        Outcome::Applied { notes, .. } => notes.clone(),
        r => panic!("refused: {r:?}"),
    }
}

#[test]
fn the_holder_may_delete_what_it_holds() {
    // @coordinator-opus, option (b): a hold by anyone but the author refuses a delete; the author's own
    // holds end with it, so a VR player can delete what they hold without letting go first.
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let (ka, kb) = (f.keys.key(0), f.keys.key(1));
    let hand = created(
        &apply(
            &mut f.w,
            &entry(&mut f.a, &tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] }])),
        )
        .0,
    )[0];
    f.w.set_claim(ball, Claim { hand, member: kb, since: Frame(0), until: Frame(u64::MAX) }).unwrap();
    let del = tx(vec![Op::Delete { id: Target::Existing(table) }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &del)).0).1, Reason::Held { by: kb }, "B holds it");
    f.w.set_claim(ball, Claim { hand, member: ka, since: Frame(0), until: Frame(u64::MAX) }).unwrap();
    let (o, fp) = apply(&mut f.w, &entry(&mut f.a, &del));
    created_ok(&o);
    assert_eq!(fp.removed, [table, ball]);
    assert!(f.w.snapshot(Frame(0)).claim(ball).is_none(), "the holder's claim ends with the object");
    // Pose edits stay refused for everyone while held, the holder included (7.2).
    let (_, ball2, _) = table_and_ball(&mut f);
    f.w.set_claim(ball2, Claim { hand, member: ka, since: Frame(0), until: Frame(u64::MAX) }).unwrap();
    let pose = tx(vec![Op::SetRow { id: Target::Existing(ball2), row: row(Transform::IDENTITY) }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &pose)).0).1, Reason::Held { by: ka });
}

#[test]
fn a_stale_remove_cannot_take_out_a_later_instance() {
    // @coordinator-opus, (a): a remove names the instance (its tag), and one already gone notes
    // "no effect" instead of refusing.
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let read = f.w.snapshot(Frame(0)).row_tag(ball, "Body").unwrap();
    // By component id, the same tag (for components whose name doesn't single them out, like scripts' `pe.tag`).
    assert_eq!(f.w.snapshot(Frame(0)).row_tag_of(ball, ids::RIGID_BODY), Some(read));
    assert_eq!(f.w.snapshot(Frame(0)).row_tag_of(ball, ComponentId(u128::MAX)), None);
    let remove =
        tx(vec![Op::RemoveRow { id: Target::Existing(ball), component: ids::RIGID_BODY, instance: 0, tag: read }]);
    // B removes the body, then adds a new one.
    created_ok(&apply(&mut f.w, &entry(&mut f.b, &remove)).0);
    let add = tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(RigidBody::STATIC_DEFAULT) }]);
    created_ok(&apply(&mut f.w, &entry(&mut f.b, &add)).0);
    let later = f.w.snapshot(Frame(0)).row_tag(ball, "Body").unwrap();
    assert_ne!(later, read, "a new addition, a new tag");
    // A's remove, built on the old read, arrives late: it changes nothing and says so.
    let before = state(&f.w);
    let (o, fp) = apply(&mut f.w, &entry(&mut f.a, &remove));
    assert_eq!(notes(&o), [Note::NoEffect { op: 0 }]);
    assert!(fp.rows.is_empty());
    assert_eq!(state(&f.w), before);
    assert!(f.w.store().get::<RigidBody>(ball).is_some());
    // An overwrite keeps the tag, so a remove read before it still applies.
    let red = tx(vec![Op::SetRow {
        id: Target::Existing(ball),
        row: row(RigidBody { friction: 0.25, ..RigidBody::STATIC_DEFAULT }),
    }]);
    created_ok(&apply(&mut f.w, &entry(&mut f.b, &red)).0);
    assert_eq!(f.w.snapshot(Frame(0)).row_tag(ball, "Body"), Some(later));
    let current =
        tx(vec![Op::RemoveRow { id: Target::Existing(ball), component: ids::RIGID_BODY, instance: 0, tag: later }]);
    assert!(notes(&apply(&mut f.w, &entry(&mut f.a, &current)).0).is_empty());
    assert!(f.w.store().get::<RigidBody>(ball).is_none());
    // A remove of a row that is not there is "no effect" too, even on a held object.
    f.w.set_claim(ball, Claim { hand: ball, member: f.keys.key(1), since: Frame(0), until: Frame(u64::MAX) }).unwrap();
    assert_eq!(notes(&apply(&mut f.w, &entry(&mut f.a, &current)).0), [Note::NoEffect { op: 0 }]);
}

#[test]
fn protections_are_checked_per_op_and_the_first_failure_is_reported() {
    // @coordinator-opus, (a): all or nothing; the reason is the first failing op's. A transaction that
    // lifts a protection in one op and relies on it in a later op passes only if its author may lift it.
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    let ka = f.keys.key(0);
    let protect = tx(vec![Op::SetRow { id: Target::Existing(table), row: row(Protection { owner: ka }) }]);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &protect)).0);
    let tag = f.w.snapshot(Frame(0)).row_tag(table, "Protection").unwrap();
    let lift_and_copy = tx(vec![
        Op::RemoveRow { id: Target::Existing(table), component: ids::PROTECTION, instance: 0, tag },
        Op::Copy {
            source: Target::Existing(table),
            new: 0,
            parent: Target::Root,
            index: None,
            size: 2,
            of: pe_world::edit::copied_mark(&f.w.copied_with(table, 2)),
        },
    ]);
    let before = state(&f.w);
    assert_eq!(
        refused(&apply(&mut f.w, &entry(&mut f.b, &lift_and_copy)).0),
        (Some(0), Reason::Protected { owner: ka })
    );
    assert_eq!(state(&f.w), before, "nothing applied");
    assert_eq!(f.w.snapshot(Frame(0)).protected_by(table), Some(ka));
    // Two faults: the first op's is reported.
    let two = tx(vec![
        Op::Copy {
            source: Target::Existing(table),
            new: 0,
            parent: Target::Root,
            index: None,
            size: 2,
            of: pe_world::edit::copied_mark(&f.w.copied_with(table, 2)),
        },
        Op::Delete { id: Target::Existing(ObjectId::from_u128(999)) },
    ]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &two)).0), (Some(0), Reason::Protected { owner: ka }));
    // The owner may lift it, so the same transaction applies.
    let ids = created(&apply(&mut f.w, &entry(&mut f.a, &lift_and_copy)).0);
    assert_eq!(ids.len(), 2);
    assert_eq!(f.w.snapshot(Frame(0)).protected_by(table), None);
}

/// Where an edit puts something follows from the entry alone: behind all there is without a place, or at the author's own.
/// An undo and an undelete bring the old place back, whatever came or went meanwhile. One of a later step is refused.
#[test]
fn an_edit_s_place_needs_no_list_and_an_undo_brings_it_back() {
    let mut f = fx();
    let (table, first, _) = table_and_ball(&mut f);
    let under = |new, index| Op::Create { new, parent: Target::Existing(table), index, rows: vec![] };
    let kids = |w: &World| w.store().children(table).collect::<Vec<_>>();
    let two = created(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![under(0, None), under(1, None)]))).0);
    let (a, b) = (two[0], two[1]);
    // Another member's, of the same frame, comes behind or before them as a whole, never between.
    let other = created(&apply(&mut f.w, &entry(&mut f.b, &tx(vec![under(0, None)]))).0)[0];
    let at = kids(&f.w).iter().position(|&x| x == other).unwrap();
    assert!([0, 3].contains(&at), "{first:?}, {:?}", kids(&f.w));
    let was = kids(&f.w);
    let parent_was = f.w.store().node(table);

    // Out and back by its undo, though a sibling went and another came between.
    let out = Op::Reparent { id: Target::Existing(b), parent: Target::Root, index: None, keep_world: true };
    let (o, _) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![out])));
    let undo = inverse(&o);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(a) }]))).0);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &undo)).0);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Undelete { id: a }]))).0);
    assert_eq!(kids(&f.w), was);
    assert_eq!(f.w.store().node(table), parent_was, "and nothing of it is in the parent's record");

    // The author's own place, and the same one again: by their ids.
    let place = f.w.store().place_at(table, ObjectId::NONE, 1).0;
    let ones = created(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![under(0, Some(place)), under(1, Some(place))]))).0);
    assert_eq!(kids(&f.w)[1..3], [ones[0].min(ones[1]), ones[0].max(ones[1])]);
    // Later than now, or none at all, isn't a place.
    for bad in [pe_sim::Place::last(2, 0, 0, 0), pe_sim::Place::from_u128(u128::MAX), pe_sim::Place::NONE] {
        let (o, _) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![under(0, Some(bad))])));
        assert_eq!(refused(&o), (Some(0), Reason::Invalid { field: None }));
    }
}

/// An object says when it was made, by the domain's steps. That stays through a move and through a delete and its undelete;
/// a copy is made when it was copied.
#[test]
fn an_object_says_when_it_was_made() {
    let mut f = fx();
    f.w.set_steps_before(6_400);
    let (table, ball, _) = table_and_ball(&mut f);
    f.w.set_steps_before(12_800);
    let made = |w: &World, ids: &[ObjectId]| ids.iter().map(|&x| w.store().node(x).made).collect::<Vec<_>>();
    let copy = Op::Copy {
        source: Target::Existing(table),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 2,
        of: pe_world::edit::copied_mark(&[table, ball]),
    };
    let copies = created(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![copy]))).0);
    let out = Op::Reparent { id: Target::Existing(ball), parent: Target::Root, index: None, keep_world: true };
    let back =
        Op::Reparent { id: Target::Existing(ball), parent: Target::Existing(table), index: None, keep_world: true };
    for op in [out, back, Op::Delete { id: Target::Existing(table) }, Op::Undelete { id: table }] {
        created_ok(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![op]))).0);
    }
    assert_eq!((made(&f.w, &[table, ball]), made(&f.w, &copies)), (vec![100, 100], vec![200, 200]));
}

/// A copy's children keep the order of the source's, which isn't that of the ids.
#[test]
fn a_copy_keeps_the_order_of_the_children() {
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    let size = |n: usize| Row::of(&SimSize { metres: 1.0 + n as f64 });
    for n in 0..12 {
        let at = f.w.store().place_at(table, ObjectId::NONE, (n * 5) % (n + 1)).0;
        let op = Op::Create { new: 0, parent: Target::Existing(table), index: Some(at), rows: vec![size(n)] };
        created_ok(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![op]))).0);
    }
    let sizes = |w: &World, p| -> Vec<f64> {
        w.store().children(p).map(|c| w.store().get::<SimSize>(c).unwrap().metres).collect()
    };
    assert!(!f.w.store().children(table).is_sorted());
    let copy = Op::Copy {
        source: Target::Existing(table),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 14,
        of: pe_world::edit::copied_mark(&f.w.copied_with(table, 14)),
    };
    let new = created(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![copy]))).0)[0];
    assert_eq!(sizes(&f.w, new), sizes(&f.w, table));
}

/// A delete names the children its author saw: one put there since, or changed for another, makes it stale. Its order may
/// change, and so may the children's own rows.
#[test]
fn a_delete_takes_nothing_its_author_didn_t_see() {
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let is = f.w.snapshot(Frame(0)).children_mark(table);
    let go = Transaction {
        preconditions: vec![Precondition::Children { id: table, is }],
        ..tx(vec![Op::Delete { id: Target::Existing(table) }])
    };
    let under = Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] };
    let mut w = f.w.clone();
    let cup = created(&apply(&mut w, &entry(&mut f.b.clone(), &tx(vec![under]))).0)[0];
    let stale = |w: &mut World, a: &EntryBuilder| {
        let (o, _) = apply(w, &entry(&mut a.clone(), &go));
        assert!(matches!(refused(&o).1, Reason::Stale { precondition: 0, .. }), "{o:?}");
    };
    stale(&mut w, &f.a);
    // The ball gone and the cup there: as many as before.
    let mut b = f.b.clone();
    let _ = b.next(Class::Edit, Frame(1), Bytes::new());
    created_ok(&apply(&mut w, &entry(&mut b, &tx(vec![Op::Delete { id: Target::Existing(ball) }]))).0);
    stale(&mut w, &f.a);
    created_ok(&apply(&mut w, &entry(&mut b, &tx(vec![Op::Delete { id: Target::Existing(cup) }]))).0);
    created_ok(&apply(&mut w, &entry(&mut b, &tx(vec![Op::Undelete { id: ball }]))).0);
    created_ok(&apply(&mut w, &entry(&mut f.a.clone(), &go)).0);
    assert!(!w.store().exists(table));
}

#[test]
fn undelete_after_a_child_was_undeleted_restores_the_other_siblings() {
    // @design-reviewer's Medium 1 on 40789d71.
    let mut f = fx();
    let (table, b1, _) = table_and_ball(&mut f);
    let more = tx(vec![
        Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] },
        Op::Create { new: 1, parent: Target::Existing(table), index: None, rows: vec![] },
    ]);
    let ids = created(&apply(&mut f.w, &entry(&mut f.a, &more)).0);
    let (b2, b3) = (ids[0], ids[1]);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(table) }]))).0);
    created_ok(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Undelete { id: b1 }]))).0);
    assert_eq!(f.w.snapshot(Frame(0)).parent(b1), None, "back as a root, its parent still gone");
    let (_, fp) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![Op::Undelete { id: table }])));
    assert_eq!(fp.created, [table, b2, b3]);
    assert_eq!(f.w.snapshot(Frame(0)).children(table), [b2, b3]);
    assert!(f.w.tombstone(b2).is_none() && f.w.tombstone(b3).is_none());
}

#[test]
fn reverting_a_remove_never_overwrites_a_later_row() {
    // @design-reviewer's Medium 2 on 40789d71.
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let tag = f.w.snapshot(Frame(0)).row_tag(ball, "Body").unwrap();
    let remove = tx(vec![Op::RemoveRow { id: Target::Existing(ball), component: ids::RIGID_BODY, instance: 0, tag }]);
    let (o, _) = apply(&mut f.w, &entry(&mut f.a, &remove));
    let inv = inverse(&o);
    assert!(inv.preconditions.iter().any(|p| matches!(p,
        Precondition::Version { id, component, is, .. } if *id == ball && *component == ids::RIGID_BODY && *is == pe_world::GENESIS)));
    // At once, the revert re-adds the body.
    let mut w = f.w.clone();
    created_ok(&apply(&mut w, &entry(&mut f.a.clone(), &inv)).0);
    assert!(w.store().get::<RigidBody>(ball).is_some());
    // After B adds one, the revert is stale instead of replacing B's.
    let heavy = RigidBody { friction: 0.75, ..RigidBody::STATIC_DEFAULT };
    created_ok(
        &apply(&mut f.w, &entry(&mut f.b, &tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(heavy) }]))).0,
    );
    assert!(matches!(refused(&apply(&mut f.w, &entry(&mut f.a, &inv)).0).1, Reason::Stale { .. }));
    assert_eq!(f.w.store().get::<RigidBody>(ball), Some(&heavy));
    // Add then remove in one transaction: its inverse has nothing to do for that row.
    let light = pe_world::components::Light::default();
    let t = tx(vec![
        Op::SetRow { id: Target::Existing(ball), row: row(light) },
        Op::RemoveRow { id: Target::Existing(ball), component: ids::LIGHT, instance: 0, tag: row_tag_of(&f, 0) },
    ]);
    let e = entry(&mut f.a, &t);
    let (o, _) = apply(&mut f.w, &e);
    assert!(notes(&o).is_empty(), "the remove found the row its own transaction added");
    assert!(f.w.store().get_raw(ids::LIGHT, ball).is_none());
    let inv = inverse(&o);
    assert!(inv.ops.is_empty() && inv.preconditions.is_empty(), "{inv:?}");
}

/// The tag a row added by op `op` of member A's next entry gets: computable before signing (7.6).
fn row_tag_of(f: &Fx, op: u32) -> u128 {
    let next = f.a.clone().next(Class::Edit, Frame(1), Bytes::new());
    pe_world::edit::row_tag(next.entry.line, next.entry.author, next.entry.chain, next.entry.seq, op)
}

#[test]
fn too_deep_is_its_own_reason() {
    let mut f = fx();
    f.w.set_depth_limit(1);
    let (_, ball, _) = table_and_ball(&mut f);
    let t = tx(vec![Op::Create { new: 0, parent: Target::Existing(ball), index: None, rows: vec![] }]);
    let (op, reason) = refused(&apply(&mut f.w, &entry(&mut f.a, &t)).0);
    assert_eq!(op, Some(0));
    assert!(matches!(reason, Reason::TooDeep { limit: 1, .. }), "{reason:?}");
}

#[test]
fn a_copy_of_a_subtree_that_changed_size_is_stale() {
    // @coordinator-opus: `Copy` carries the size its author read; another size would shift the copies'
    // `New` indices, so it is refused as stale by the op's own check.
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let copy = tx(vec![Op::Copy {
        source: Target::Existing(table),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 2,
        of: pe_world::edit::copied_mark(&[table, ball]),
    }]);
    let e = entry(&mut f.a, &copy);
    let mut w = f.w.clone();
    // B adds a grandchild between A's read and A's place in the order.
    let grandchild = tx(vec![Op::Create { new: 0, parent: Target::Existing(ball), index: None, rows: vec![] }]);
    created_ok(&apply(&mut f.w, &entry(&mut f.b, &grandchild)).0);
    let before = state(&f.w);
    let stale = Reason::Stale {
        precondition: pe_world::edit::OWN_CHECK,
        current: pe_world::GENESIS,
        winner: pe_world::GENESIS.entry,
    };
    assert_eq!(refused(&apply(&mut f.w, &e).0), (Some(0), stale));
    assert_eq!(state(&f.w), before);
    // Without the change, the same entry applies.
    assert_eq!(created(&apply(&mut w, &e).0).len(), 2);
}

/// As many are there as the copy's author saw, but in another order, or others: then the numbers of the copies would mean other
/// objects than what else the change says of them. Red with only how many compared.
#[test]
fn a_copy_of_the_same_number_in_another_order_is_stale() {
    let mut f = fx();
    let make = |new, parent| Op::Create { new, parent, index: None, rows: vec![] };
    let ops = vec![make(0, Target::Root), make(1, Target::New(0)), make(2, Target::New(0)), make(3, Target::New(2))];
    let made = created(&apply(&mut f.w, &entry(&mut f.a, &tx(ops))).0);
    let [group, button, shelf, cup] = made[..] else { panic!("{made:?}") };
    let seen = f.w.copied_with(group, 100);
    assert_eq!(seen, [group, button, shelf, cup]);
    let copy =
        |of| Op::Copy { source: Target::Existing(group), new: 0, parent: Target::Root, index: None, size: 4, of };
    let of = pe_world::edit::copied_mark(&seen);
    let e = entry(&mut f.a, &tx(vec![copy(of)]));
    assert_eq!(created(&apply(&mut f.w.clone(), &e).0).len(), 4);
    let stale = Reason::Stale {
        precondition: pe_world::edit::OWN_CHECK,
        current: pe_world::GENESIS,
        winner: pe_world::GENESIS.entry,
    };
    // The button goes behind the shelf. In the other world it goes, and something else comes.
    let mut other = f.w.clone();
    let behind =
        Op::Reparent { id: Target::Existing(button), parent: Target::Existing(group), index: None, keep_world: true };
    created_ok(&apply(&mut f.w, &entry(&mut f.b, &tx(vec![behind]))).0);
    assert_eq!(f.w.copied_with(group, 100), [group, shelf, cup, button]);
    let swap = vec![Op::Delete { id: Target::Existing(button) }, make(0, Target::Existing(group))];
    created_ok(&apply(&mut other, &entry(&mut f.b, &tx(swap))).0);
    for w in [&mut f.w, &mut other] {
        let before = state(w);
        assert_eq!(refused(&apply(w, &e).0), (Some(0), stale.clone()));
        assert_eq!(state(w), before);
    }
    // Whoever says nothing of what they saw has it refused.
    let nothing = entry(&mut f.a, &tx(vec![copy(0)]));
    assert_eq!(refused(&apply(&mut f.w, &nothing).0), (Some(0), Reason::Invalid { field: None }));
}

/// A change makes a group and copies it, which nobody else can have changed, so it says nothing of what is in it. With something older
/// in it, that may be another by now. Red with nothing asked of any new object.
#[test]
fn a_new_object_is_copied_unseen_only_if_all_in_it_is_new() {
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    let make = |new, parent| Op::Create { new, parent, index: None, rows: vec![] };
    let copy = |new, size| Op::Copy { source: Target::New(0), new, parent: Target::Root, index: None, size, of: 0 };
    let all_new = tx(vec![make(0, Target::Root), make(1, Target::New(0)), copy(2, 2)]);
    assert_eq!(created(&apply(&mut f.w, &entry(&mut f.a, &all_new)).0).len(), 4);
    let hang = Op::Reparent { id: Target::Existing(table), parent: Target::New(0), index: None, keep_world: true };
    let older = tx(vec![make(0, Target::Root), hang, copy(1, 3)]);
    let (op, reason) = refused(&apply(&mut f.w, &entry(&mut f.a, &older)).0);
    assert!(op == Some(2) && matches!(reason, Reason::Stale { .. }), "{op:?}: {reason:?}");
}

/// One edit makes very many things and then copies another new one very often. What each copy costs goes by what it copies, not by all
/// that the edit has made so far, or one edit could hold everybody up for many seconds (@chunks-reviewer). Red with the ids of the new
/// ones gathered anew for each copy.
#[test]
fn many_copies_after_many_new_things_cost_what_they_copy() {
    let mut f = fx();
    let make = |new| Op::Create { new, parent: Target::Root, index: None, rows: vec![] };
    let copy = |new| Op::Copy { source: Target::New(0), new, parent: Target::Root, index: None, size: 1, of: 0 };
    let ops: Vec<Op> = (0..1_000).map(make).chain((1_000..1_300).map(copy)).collect();
    let before = pe_world::gathered();
    assert_eq!(created(&apply(&mut f.w, &entry(&mut f.a, &tx(ops))).0).len(), 1_300);
    assert_eq!(pe_world::gathered() - before, 1_300);
}

#[test]
fn one_transaction_creates_at_most_max_new_objects() {
    // @coordinator-opus: 65,536 per transaction, a Copy counted by its subtree, checked on the declared
    // size before the subtree is walked.
    use pe_world::edit::MAX_NEW_OBJECTS;
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    let n = MAX_NEW_OBJECTS as u32;
    let over = tx(vec![
        Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![] },
        Op::Copy { source: Target::Existing(table), new: 1, parent: Target::Root, index: None, size: n, of: 1 },
    ]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &over)).0), (Some(1), Reason::TooLarge { limit: n }));
    let at = tx(vec![Op::Copy {
        source: Target::Existing(table),
        new: 1,
        parent: Target::Root,
        index: None,
        size: n,
        of: 1,
    }]);
    assert!(
        matches!(refused(&apply(&mut f.w, &entry(&mut f.a, &at)).0).1, Reason::Stale { .. }),
        "at the cap, the size check runs"
    );
}

/// A part that takes its body's density keeps it when it is copied out of that body, under no body or one of another
/// density, and stays as it is on a copy beside it. A part with a body of its own, or a density of its own, is left alone.
#[test]
fn a_part_copied_out_of_its_body_weighs_what_it_did() {
    use pe_world::components::{Collider, RigidBody};
    let mut f = fx();
    let body = |density| row(RigidBody { density, ..RigidBody::default() });
    let part = |new, parent, more: Vec<Row>| {
        let mut rows = vec![row(Transform::IDENTITY), row(Collider::default())];
        rows.extend(more);
        rows.sort_by_key(|r| r.component);
        Op::Create { new, parent: Target::New(parent), index: None, rows }
    };
    let top = |new, density| Op::Create {
        new,
        parent: Target::Root,
        index: None,
        rows: vec![row(Transform::at(at(f64::from(new)))), body(density)],
    };
    // Lead 0 with a leg 1, on it a foot 2 and a wheel 3 with a body of its own; and cork 4.
    let make =
        tx(vec![top(0, 11_000.0), part(1, 0, vec![]), part(2, 1, vec![]), part(3, 1, vec![body(50.0)]), top(4, 200.0)]);
    let made = created(&apply(&mut f.w, &entry(&mut f.a, &make)).0);
    let weights = |f: &mut Fx, parent: Target| {
        let copy = Op::Copy {
            source: Target::Existing(made[1]),
            new: 0,
            parent,
            index: None,
            size: 3,
            of: pe_world::edit::copied_mark(&f.w.copied_with(made[1], 3)),
        };
        let new = created(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![copy]))).0);
        new.iter()
            .map(|&x| f.w.store().get::<Collider>(x).map(|c| (c.own_density, c.density)).expect("a part"))
            .collect::<Vec<_>>()
    };
    let (lead, plain) = ((1, 11_000.0), (0, RigidBody::DEFAULT_DENSITY));
    assert_eq!(weights(&mut f, Target::Root), [lead, lead, plain]);
    assert_eq!(weights(&mut f, Target::Existing(made[4])), [lead, lead, plain]);
    assert_eq!(weights(&mut f, Target::Existing(made[0])), [plain; 3], "the same body");
}

fn sphere(r: f32) -> pe_world::components::Collider {
    use pe_world::components::{Collider, shape_kind};
    Collider { kind: shape_kind::SPHERE, density: 20.0, size: [r, 0.0, 0.0], ..Collider::default() }
}

/// `n` root objects with a `Collider` each at x, by member A in one edit: their ids.
fn shaped(f: &mut Fx, n: usize, x: f64) -> Vec<ObjectId> {
    let rows = || vec![row(Transform::at(at(x))), row(sphere(0.06))];
    let ops = (0..n).map(|i| Op::Create { new: i as u32, parent: Target::Root, index: None, rows: rows() }).collect();
    let e = entry(&mut f.a, &tx(ops));
    created(&apply(&mut f.w, &e).0)
}

fn shapes_in(w: &World) -> usize {
    w.store().count(ids::COLLIDER)
}

fn too_many(count: usize) -> (Option<u32>, Reason) {
    (None, Reason::TooManyShapes { limit: LIMIT as u32, count: count as u32 })
}

/// The shape limit these tests set as the world's `Limits` row (7.1): the build's `MAX_SHAPES` (52,000) is past what
/// one edit may create (`MAX_OPS`), and the row is how a world says its limit.
const LIMIT: usize = 520;

/// `f`'s world with its shape limit at [`LIMIT`], on an object of its own.
fn limited(f: &mut Fx) {
    let id = ObjectId::from_u128(9_999);
    f.w.create(id, None, f.keys.key(0), pe_world::GENESIS).expect("the settings object");
    f.w.set_limits(id, pe_world::components::Limits { max_shapes: LIMIT as u32 }).expect("its limits");
}

/// The world's shape limit (world-model.md 7.1, 7.6 step 5; @coordinator-opus): an edit that would
/// leave more than `MAX_SHAPES` shapes is refused whole, live and in a dry run alike, with the count it would leave.
/// One that reaches the limit exactly applies, and at the limit every way of adding a shape is refused while a
/// change to a shape in place, or a swap of one for another, applies.
#[test]
fn an_edit_past_the_shape_limit_is_refused_whole() {
    let max = LIMIT;
    let mut f = fx();
    limited(&mut f);
    let (_, ball, _) = table_and_ball(&mut f);
    let first = shaped(&mut f, max - 2, 1.0);
    assert_eq!(shapes_in(&f.w), max - 2);
    // A colour, then three new shapes: the whole edit is refused at max + 1, and nothing changes.
    let red = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Default::default() };
    let mut ops = vec![Op::SetRow { id: Target::Existing(first[0]), row: row(red) }];
    let rows = || vec![row(Transform::at(at(2.0))), row(sphere(0.06))];
    ops.extend((0..3).map(|i| Op::Create { new: i, parent: Target::Root, index: None, rows: rows() }));
    let e = entry(&mut f.a, &tx(ops));
    let before = state(&f.w);
    let (op, reason) = too_many(max + 1);
    assert_eq!(f.w.dry_run(Frame(1), &e), Outcome::Refused { op, reason });
    assert_eq!(refused(&apply(&mut f.w, &e).0), too_many(max + 1));
    assert_eq!(state(&f.w), before, "a refused edit changes nothing, the colour included");
    // Two reach the limit exactly.
    let two = shaped(&mut f, 2, 3.0);
    assert_eq!(shapes_in(&f.w), max);
    // At the limit, a shape added to a shapeless object, a copy of a shaped one and an undelete of one are refused.
    let add = tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(sphere(0.1)) }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &add)).0), too_many(max + 1));
    let copy = tx(vec![Op::Copy {
        source: Target::Existing(two[0]),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[two[0]]),
    }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &copy)).0), too_many(max + 1));
    let gone = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(two[1]) }]));
    assert!(matches!(apply(&mut f.w, &gone).0, Outcome::Applied { .. }), "a delete always applies");
    assert_eq!(shapes_in(&f.w), max - 1);
    let refill = shaped(&mut f, 1, 4.0);
    let back = entry(&mut f.a, &tx(vec![Op::Undelete { id: two[1] }]));
    assert_eq!(refused(&apply(&mut f.w, &back).0), too_many(max + 1));
    // A shape changed in place, or one deleted and another created in the same edit, leaves the count: it applies.
    let bigger = tx(vec![Op::SetRow { id: Target::Existing(two[0]), row: row(sphere(0.08)) }]);
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &bigger)).0, Outcome::Applied { .. }));
    let swap = tx(vec![
        Op::Delete { id: Target::Existing(refill[0]) },
        Op::Create { new: 0, parent: Target::Root, index: None, rows: rows() },
    ]);
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &swap)).0, Outcome::Applied { .. }));
    assert_eq!(shapes_in(&f.w), max);
}

/// Where the limit goes by cell, an edit is refused for the cell it fills, with how many that had and how many more it would have,
/// and shapes elsewhere count for nothing. Red if the refusal goes by all that is here.
#[test]
fn an_edit_past_a_cell_s_shape_limit_says_what_that_cell_has() {
    let mut f = fx();
    limited(&mut f);
    assert!(!f.w.limits_by_cell(), "where everybody has everything");
    pe_world::test_util::give_range(&mut f.w);
    assert!(f.w.limits_by_cell());
    shaped(&mut f, LIMIT - 1, 1.0);
    shaped(&mut f, 5, 3_000.0);
    let new = |i: u32, x: f64| Op::Create {
        new: i,
        parent: Target::Root,
        index: None,
        rows: vec![row(Transform::at(at(x))), row(sphere(0.06))],
    };
    let e = entry(&mut f.a, &tx(vec![new(0, 1.0), new(1, 1.0), new(2, 1.0), new(3, 3_000.0)]));
    let before = state(&f.w);
    let reason = Reason::TooManyShapesHere { limit: LIMIT as u32, had: LIMIT as u32 - 1, adds: 3 };
    assert_eq!(f.w.dry_run(Frame(1), &e), Outcome::Refused { op: None, reason: reason.clone() });
    assert_eq!(refused(&apply(&mut f.w, &e).0), (None, reason));
    assert_eq!(state(&f.w), before);
    let far = entry(&mut f.a, &tx(vec![new(0, 3_000.0), new(1, 1.0)]));
    let made = created(&apply(&mut f.w, &far).0);
    assert_eq!(made.len(), 2, "one here fits, and any there");
    // Past a lowered limit, one shape for another still goes, with one more far away.
    let id = ObjectId::from_u128(9_999);
    f.w.set_limits(id, pe_world::components::Limits { max_shapes: 100 }).expect("its limits");
    let swap = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(made[1]) }, new(0, 1.0), new(1, 3_000.0)]));
    assert!(matches!(apply(&mut f.w, &swap).0, Outcome::Applied { .. }), "no more here than there were");
}

/// A merge's re-apply in W takes O's verdict on the shape limit (`Caps`; @coordinator-opus's ruling A, 11-28): an
/// entry O applied isn't refused by the cap in W, even at the limit, and one O refused on it is refused in W with O's
/// reason, even under the limit. Only that one entry: the next is judged by the world again.
#[test]
fn a_merge_re_apply_takes_o_s_verdict_on_the_shape_limit() {
    let mut f = fx();
    limited(&mut f);
    let (_, ball, _) = table_and_ball(&mut f);
    shaped(&mut f, LIMIT, 1.0);
    let add = tx(vec![Op::SetRow { id: Target::Existing(ball), row: row(sphere(0.1)) }]);
    let e = entry(&mut f.a, &add);
    let mut judged = f.w.clone();
    assert_eq!(refused(&apply(&mut judged, &e).0), too_many(LIMIT + 1));
    let (o, _) = f.w.apply_edit_with(Frame(1), &e, pe_world::Caps::Exempt);
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
    assert_eq!(shapes_in(&f.w), LIMIT + 1);
    // Back under the limit, an entry O refused on the cap is refused with O's reason.
    let gone = entry(&mut f.a, &tx(vec![Op::Delete { id: Target::Existing(ball) }]));
    assert!(matches!(apply(&mut f.w, &gone).0, Outcome::Applied { .. }));
    let red = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Default::default() };
    let first = f.w.store().iter::<pe_world::components::Collider>().next().expect("a shape").0;
    let colour = entry(&mut f.a, &tx(vec![Op::SetRow { id: Target::Existing(first), row: row(red) }]));
    let theirs = Reason::TooManyShapes { limit: LIMIT as u32, count: LIMIT as u32 + 7 };
    let before = state(&f.w);
    let (o, _) = f.w.apply_edit_with(Frame(1), &colour, pe_world::Caps::Refuse(theirs.clone()));
    assert_eq!(o, Outcome::Refused { op: None, reason: theirs });
    assert_eq!(state(&f.w), before);
    assert!(matches!(apply(&mut f.w, &colour).0, Outcome::Applied { .. }), "judged by the world again");
}

/// Past the limit (a world built so, not by edits: M1's has 505), an edit that adds no shape applies, a delete
/// always does, and only an edit that leaves more shapes than the world had is refused.
#[test]
fn past_the_shape_limit_only_an_edit_that_adds_shapes_is_refused() {
    let max = LIMIT;
    let mut f = fx();
    limited(&mut f);
    for n in 0..(max + 5) as u128 {
        let id = ObjectId::from_u128(10_000 + n);
        f.w.create(id, None, f.keys.key(0), pe_world::GENESIS).expect("an object");
        f.w.insert(id, Transform::at(at(1.0))).expect("its transform");
        f.w.insert(id, sphere(0.06)).expect("its shape");
    }
    assert_eq!(shapes_in(&f.w), max + 5);
    let some = ObjectId::from_u128(10_000);
    let red = Standard { color: [1.0, 0.0, 0.0, 1.0], ..Default::default() };
    let colour = tx(vec![Op::SetRow { id: Target::Existing(some), row: row(red) }]);
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &colour)).0, Outcome::Applied { .. }));
    let delete = tx(vec![Op::Delete { id: Target::Existing(some) }]);
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &delete)).0, Outcome::Applied { .. }));
    assert_eq!(shapes_in(&f.w), max + 4, "still past the limit");
    let rows = vec![row(Transform::at(at(2.0))), row(sphere(0.06))];
    let one = tx(vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &one)).0), too_many(max + 5));
}

#[test]
fn a_copy_of_size_zero_is_invalid() {
    // @chunks-reviewer's note on f1a720b2: a subtree always has its root.
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    let t = tx(vec![Op::Copy {
        source: Target::Existing(table),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 0,
        of: 1,
    }]);
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &t)).0), (Some(0), Reason::Invalid { field: None }));
}

#[test]
fn a_dry_run_on_a_snapshot_matches_the_live_path() {
    // api-eng: WorldApi checks a change on the published snapshot before anything is signed.
    let mut f = fx();
    let (table, ball, _) = table_and_ball(&mut f);
    let snap = f.w.snapshot(Frame(0));
    let t = tx(vec![
        Op::SetRow { id: Target::Existing(ball), row: row(Standard::default()) },
        Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] },
    ]);
    // The draft carries the coordinates the signer will use, so created ids are exact.
    let e = f.a.clone().next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let d = pe_world::Draft { author: e.entry.author, line: e.entry.line, chain: e.entry.chain, seq: e.entry.seq };
    let before = state(&f.w);
    let dry = snap.dry_run(Frame(1), &d, &t);
    assert_eq!(state(&f.w), before, "a dry run changes nothing");
    let (live, _) = apply(&mut f.w, &entry(&mut f.a, &t));
    assert_eq!(created(&dry), created(&live), "the same ids");
    // Refusals agree too, from the snapshot even after the world moved on.
    let bad = tx(vec![Op::Delete { id: Target::Existing(ObjectId::from_u128(999)) }]);
    assert_eq!(
        snap.dry_run(Frame(1), &d, &bad),
        Outcome::Refused { op: Some(0), reason: Reason::Unknown(ObjectId::from_u128(999)) }
    );
    // Over a limit, a draft is Malformed exactly as an encoded entry is.
    let label = Transaction { label: Some("x".repeat(pe_world::edit::MAX_LABEL + 1)), ..tx(vec![]) };
    assert_eq!(snap.dry_run(Frame(1), &d, &label), Outcome::Refused { op: None, reason: Reason::Malformed });
}

#[test]
fn a_dry_run_state_reports_created_versions_from_pe_world() {
    // api-eng: versions of created objects come from pe-world's own touch rules.
    let mut f = fx();
    let (table, _, _) = table_and_ball(&mut f);
    let snap = f.w.snapshot(Frame(0));
    let t = tx(vec![Op::Create { new: 0, parent: Target::Existing(table), index: None, rows: vec![] }]);
    let e = f.a.clone().next(Class::Edit, Frame(1), Bytes::from(t.encode()));
    let d = pe_world::Draft { author: e.entry.author, line: e.entry.line, chain: e.entry.chain, seq: e.entry.seq };
    let (o, after) = snap.dry_run_state(Frame(1), &d, &t);
    let id = created(&o)[0];
    let stand_in = Version { entry: d.entry(&t.encode()), op: 0 };
    assert_eq!(after.info(id).unwrap().version, stand_in);
    assert_eq!(after.info(table), snap.info(table), "the parent is as it was");
    assert!(snap.info(id).is_none(), "the snapshot it ran on is unchanged");
    // Live, the same object gets the real entry's version, read the same way.
    let live = entry(&mut f.a, &t);
    apply(&mut f.w, &live);
    assert_eq!(f.w.snapshot(Frame(0)).info(id).unwrap().version, ver(&live, 0));
}

/// 3.2's `Light`: a spot light's angles within 0 <= inner <= outer <= pi/2; other kinds' angles exactly 0.
#[test]
fn light_angles_are_checked_on_edit() {
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let spot = Light {
        kind: light_kind::SPOT,
        intensity: 1.0,
        range: 5.0,
        color: [1.0; 3],
        inner_angle: 0.2,
        outer_angle: 0.5,
    };
    let point = Light { kind: light_kind::POINT, inner_angle: 0.0, outer_angle: 0.0, ..spot };
    for (l, field) in [
        (spot, None),
        (point, None),
        (Light { inner_angle: 0.6, ..spot }, Some(5)),
        (Light { outer_angle: 1.6, ..spot }, Some(5)),
        (Light { inner_angle: -0.1, ..spot }, Some(4)),
        (Light { inner_angle: f32::NAN, ..spot }, Some(4)),
        (Light { outer_angle: 0.3, ..point }, Some(5)),
        (Light { inner_angle: -0.0, ..point }, Some(4)),
    ] {
        let e = entry(&mut f.a, &tx(vec![Op::SetRow { id: pe_world::edit::Target::Existing(ball), row: row(l) }]));
        let (o, _) = apply(&mut f.w, &e);
        match field {
            None => assert!(matches!(o, Outcome::Applied { .. }), "{l:?}: {o:?}"),
            Some(i) => {
                let (_, r) = refused(&o);
                assert_eq!(
                    r,
                    Reason::Invalid { field: Some(pe_seams::FieldPath { component: ids::LIGHT.0, field: i }) },
                    "{l:?}"
                );
            }
        }
    }
}

/// 3.2's `Sound`: an edit writing a sound its kind or generator doesn't allow is refused, naming the field; a valid
/// one applies, and the row is world state like any other.
#[test]
fn sound_fields_are_checked_on_edit() {
    use pe_world::components::{BlobRef, Sound, sound_flags, sound_gen, sound_kind};
    let mut f = fx();
    let (_, ball, _) = table_and_ball(&mut f);
    let dawn = Sound {
        kind: sound_kind::GENERATOR,
        generator: sound_gen::DAWN_V8,
        flags: sound_flags::ENABLED,
        seed: 0,
        gain: 1.0,
        radius: 40.0,
        params: [1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        asset: BlobRef::NONE,
    };
    let mut unused = dawn;
    unused.params[5] = -0.0;
    for (s, field) in [
        (dawn, None),
        (Sound { kind: sound_kind::SCRIPT, ..dawn }, Some(0)),
        (Sound { generator: 9, ..dawn }, Some(1)),
        (Sound { flags: 8, ..dawn }, Some(2)),
        (Sound { gain: -1.0, ..dawn }, Some(4)),
        (Sound { radius: 0.0, ..dawn }, Some(5)),
        (unused, Some(6)),
        (Sound { asset: BlobRef::of(b"clip"), ..dawn }, Some(7)),
    ] {
        let e = entry(&mut f.a, &tx(vec![Op::SetRow { id: pe_world::edit::Target::Existing(ball), row: row(s) }]));
        let (o, _) = apply(&mut f.w, &e);
        match field {
            None => assert!(matches!(o, Outcome::Applied { .. }), "{s:?}: {o:?}"),
            Some(i) => {
                let (_, r) = refused(&o);
                assert_eq!(
                    r,
                    Reason::Invalid { field: Some(pe_seams::FieldPath { component: ids::SOUND.0, field: i }) },
                    "{s:?}"
                );
            }
        }
    }
    assert_eq!(f.w.store().get::<Sound>(ball), Some(&dawn), "only the valid row was written");
}

/// The world's limits as a row (7.1; the friend test 11-27, @coordinator-opus): an admin's edit changes
/// the shape limit, and one edit may raise it and add shapes together; a non-admin's change is refused, and so is a
/// limit of 0 or past the ceiling. Without a row, the build's `MAX_SHAPES` counts.
#[test]
fn an_admin_changes_the_shape_limit_with_an_edit_and_no_one_else_may() {
    use pe_world::components::{Limits, SHAPES_CEILING};
    let mut f = fx();
    assert_eq!(f.w.shape_limit(), pe_world::edit::MAX_SHAPES, "no row: the build's");
    f.w.set_member(f.keys.key(0), perm::EDITOR | perm::ADMIN);
    limited(&mut f);
    assert_eq!(f.w.shape_limit(), LIMIT);
    shaped(&mut f, LIMIT, 1.0);
    let settings = Target::Existing(ObjectId::from_u128(9_999));
    let set = |n: u32| Op::SetRow { id: settings, row: row(Limits { max_shapes: n }) };
    let one = || Op::Create {
        new: 0,
        parent: Target::Root,
        index: None,
        rows: vec![row(Transform::at(at(5.0))), row(sphere(0.06))],
    };
    // At the limit, a new shape is refused.
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![one()]))).0), too_many(LIMIT + 1));
    // A member without admin may not change the limit.
    let theirs = apply(&mut f.w, &entry(&mut f.b, &tx(vec![set(600)]))).0;
    assert_eq!(refused(&theirs), (None, Reason::NoPermission));
    // Neither 0 nor past the ceiling, even for an admin.
    for bad in [0, SHAPES_CEILING + 1] {
        assert_eq!(
            refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(bad)]))).0),
            (None, Reason::Invalid { field: None })
        );
    }
    assert_eq!(f.w.shape_limit(), LIMIT, "nothing changed");
    // An admin raises it and adds a shape in the same edit.
    let both = apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(600), one()]))).0;
    assert!(matches!(both, Outcome::Applied { .. }), "{both:?}");
    assert_eq!((f.w.shape_limit(), shapes_in(&f.w)), (600, LIMIT + 1));
    // Lowered below the count: nothing is removed, and only edits that add shapes are refused.
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(10)]))).0, Outcome::Applied { .. }));
    assert_eq!(
        refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![one()]))).0).1,
        Reason::TooManyShapes { limit: 10, count: LIMIT as u32 + 2 }
    );
    // (12-17) A second Limits row, even an admin's, is refused, as a second Access row is: the first in id order is
    // the one read, so a second could override the settings root's.
    let second = Op::Create {
        new: 0,
        parent: Target::Root,
        index: None,
        rows: vec![row(Transform::at(at(1.0))), row(Limits { max_shapes: 900 })],
    };
    assert_eq!(
        refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![second]))).0),
        (None, Reason::Invalid { field: None })
    );
    assert_eq!(f.w.shape_limit(), 10, "the settings root's limit still counts");
}

/// Who may join by address (M2, the user's C12): an admin's edit changes the world's `Access` row and every member
/// reads the new level; a non-admin's change is refused, and so is a value no level names. Without a row, and in a
/// new plane, Closed.
#[test]
fn an_admin_opens_the_world_to_the_lan_with_an_edit_and_no_one_else_may() {
    use pe_world::components::{Access, Reach, Visibility};
    let mut f = fx();
    assert_eq!((f.w.visibility(), f.w.reach(), f.w.browsable()), (Visibility::Closed, Reach::Lan, false), "no row");
    f.w.set_member(f.keys.key(0), perm::EDITOR | perm::ADMIN);
    let id = ObjectId::from_u128(9_998);
    f.w.create(id, None, f.keys.key(0), pe_world::GENESIS).expect("the settings object");
    let shut = Access { joinable: 0, ..Access::default() };
    f.w.set_access(id, shut).expect("its access row");
    assert_eq!(f.w.visibility(), Visibility::Closed, "not joinable");
    let set = |a: Access| Op::SetRow { id: Target::Existing(id), row: row(a) };
    let open = Access { reach: Reach::Anyone.code(), ..Access::default() };
    let theirs = apply(&mut f.w, &entry(&mut f.b, &tx(vec![set(open)]))).0;
    assert_eq!(refused(&theirs), (None, Reason::NoPermission), "a guest can't open the world");
    // Each field holds only the values it names: a reach of 0 or 3, a joinable or browsable of 2.
    for bad in [
        Access { reach: 0, ..Access::default() },
        Access { reach: 3, ..Access::default() },
        Access { joinable: 2, ..Access::default() },
        Access { browsable: 2, ..Access::default() },
        Access { private: 3, ..Access::default() },
    ] {
        assert_eq!(
            refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(bad)]))).0),
            (None, Reason::Invalid { field: None }),
            "{bad:?}"
        );
    }
    assert_eq!(f.w.visibility(), Visibility::Closed, "nothing changed");
    let lan = apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(Access::default())]))).0;
    assert!(matches!(lan, Outcome::Applied { .. }), "{lan:?}");
    assert_eq!(f.w.visibility(), Visibility::Lan);
    // A second Access row, even an admin's, is refused: the settings root's is the world's only one.
    let second =
        Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(Transform::at(at(1.0))), row(shut)] };
    assert_eq!(
        refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![second]))).0),
        (None, Reason::Invalid { field: None })
    );
    assert_eq!(f.w.visibility(), Visibility::Lan);
    // (Q6) The three settings are independent: browsable while not joinable, at Anyone.
    let browse = Access { reach: Reach::Anyone.code(), joinable: 0, browsable: 1, private: 0 };
    let theirs = apply(&mut f.w, &entry(&mut f.b, &tx(vec![set(browse)]))).0;
    assert_eq!(refused(&theirs), (None, Reason::NoPermission), "a guest can't make it browsable");
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(browse)]))).0, Outcome::Applied { .. }));
    assert_eq!((f.w.visibility(), f.w.reach(), f.w.browsable()), (Visibility::Closed, Reach::Anyone, true));
    // Private is carried, an admin's to set, and changes nothing else here (the Private item gives it meaning).
    let private = Access { private: 1, ..browse };
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &tx(vec![set(private)]))).0, Outcome::Applied { .. }));
    assert_eq!(f.w.access().map(|a| a.private), Some(1));
    assert_eq!((f.w.visibility(), f.w.reach(), f.w.browsable()), (Visibility::Closed, Reach::Anyone, true));
    // The old text forms (the carried choice, the console) split into a reach and joinable.
    for v in [Visibility::Closed, Visibility::Lan, Visibility::Internet] {
        assert_eq!((Visibility::of_code(v.code()), Visibility::parse(v.as_str())), (Some(v), Some(v)));
        let (r, j) = v.split();
        assert_eq!(Visibility::of(r, j), v);
    }
    assert_eq!(Visibility::parse(" LAN "), Some(Visibility::Lan));
    assert_eq!(Visibility::parse("friends"), None);
    assert_eq!(
        (Reach::parse("Internet"), Reach::parse("anyone"), Reach::parse("x")),
        (Some(Reach::Anyone), Some(Reach::Anyone), None)
    );
}

/// Everybody has the domain's settings, whatever part of it is there for them, so they lie in no cell (world-model.md 3.5): no
/// edit puts them on something with a body, or a body on them, and none hangs them below anything. Something may hang below
/// them. Red without `keeps_settings_apart`.
#[test]
fn a_domain_s_settings_have_no_body_and_hang_nowhere() {
    use pe_world::components::{Access, body_kind};
    let (mut f, set) = with_settings();
    let mut act = |ops: Vec<Op>| apply(&mut f.w, &entry(&mut f.a, &tx(ops))).0;
    let no = |c: ComponentId| {
        let field = pe_seams::FieldPath { component: c.0, field: u32::MAX };
        (Some(0), Reason::Invalid { field: Some(field) })
    };
    let place = || row(Transform::at(at(1.0)));
    let body = || row(RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() });
    let settings = || row(Access::default());
    let made = |parent, rows| Op::Create { new: 0, parent, index: None, rows };
    let group = created(&act(vec![made(Target::Root, vec![place()])]))[0];
    let on = Target::Existing;
    // Below something, or with a body, whichever comes first.
    assert_eq!(refused(&act(vec![made(on(group), vec![place(), settings()])])), no(ids::ACCESS));
    assert_eq!(refused(&act(vec![made(Target::Root, vec![place(), body(), settings()])])), no(ids::ACCESS));
    assert_eq!(refused(&act(vec![made(Target::Root, vec![place(), settings(), body()])])), no(ids::RIGID_BODY));
    assert_eq!(refused(&act(vec![Op::SetRow { id: on(set), row: body() }])), no(ids::RIGID_BODY));
    let hang = |id, parent| Op::Reparent { id: on(id), parent: on(parent), index: None, keep_world: true };
    assert_eq!(refused(&act(vec![hang(set, group)])), no(ids::ACCESS));
    let below = act(vec![hang(group, set)]);
    assert!(matches!(below, Outcome::Applied { .. }), "{below:?}");
}

/// An input entry's apply at frame 1 (the Private item's `Invite` and `Uninvite`).
fn input(w: &mut World, b: &mut EntryBuilder, i: &pe_world::input::Input) -> (Outcome, Footprint) {
    let e = b.next(Class::Input, Frame(1), Bytes::from(i.encode()));
    w.apply_input(Frame(1), &e)
}

/// A world whose admin is key 0, with a settings object (9 998) carrying the default `Access` row.
fn with_settings() -> (Fx, ObjectId) {
    let mut f = fx();
    f.w.set_member(f.keys.key(0), perm::EDITOR | perm::ADMIN);
    let id = ObjectId::from_u128(9_998);
    f.w.create(id, None, f.keys.key(0), pe_world::GENESIS).expect("the settings object");
    f.w.set_access(id, pe_world::components::Access::default()).expect("its access row");
    (f, id)
}

/// (Regions) An admin sets how small something may look, up to 15 degrees and down to no limit, also where nothing said so before; nobody else. A domain with ranges never goes
/// back to having none, by whatever edit: no limit is something else, everybody everywhere. Red with the setting checked as any other number.
#[test]
fn a_range_is_an_admin_s_and_never_goes_back_to_all_of_it() {
    use pe_seams::presence::Reach;
    use pe_world::components::{SimRange, ids};
    let (mut f, id) = with_settings();
    let set = |angle| Op::SetRow { id: Target::Existing(id), row: row(SimRange::of_angle(angle)) };
    let no = (None, Reason::Invalid { field: None });
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &tx(vec![set(2)]))).0), (None, Reason::NoPermission));
    let mut act = |w: &mut World, ops| apply(w, &entry(&mut f.a, &tx(ops))).0;
    assert_eq!((f.w.sim_range(), f.w.home_access().angle), (Reach::Everything, None));
    let all = [
        (1_000, Reach::Cells(4)),
        (500, Reach::Cells(8)),
        (460, Reach::Cells(8)),
        (450, Reach::All),
        (0, Reach::All),
        (15_000, Reach::Cells(1)),
        (2_000, Reach::Cells(2)),
    ];
    for (n, reach) in all {
        assert!(matches!(act(&mut f.w, vec![set(n)]), Outcome::Applied { .. }), "{n}");
        assert_eq!((f.w.sim_range(), f.w.home_access().angle), (reach, Some(n)));
        assert_eq!(f.w.drawn_from(), Some(n).filter(|n| *n > 0));
        // Before the frame is over, and after it.
        for over in [false, true] {
            if over {
                f.w.end_frame(Frame(1));
                assert!(f.w.in_parts());
            }
            let field = |field, n: u32| Op::SetField {
                id: Target::Existing(id),
                component: ids::SIM_RANGE,
                instance: 0,
                field,
                value: n.to_le_bytes().to_vec(),
            };
            // With another tag it names a row that isn't there, and does nothing.
            let tag = f.w.snapshot(Frame(1)).row_tag_of(id, ids::SIM_RANGE).expect("a row");
            let away = Op::RemoveRow { id: Target::Existing(id), component: ids::SIM_RANGE, instance: 0, tag };
            for bad in [set(15_001), field(0, u32::MAX), field(1, 15_001), away] {
                assert_eq!(refused(&act(&mut f.w, vec![bad.clone()])), no, "{n}, {over}: {bad:?}");
            }
            assert_eq!(f.w.sim_range(), reach);
        }
    }
}

/// (The Private item; the user's 12-16 rulings) An admin's edit turns Private on, and its apply puts every member of
/// that frame on the invited list (@engine-architect's 1). From then a key that isn't on it is refused by
/// `admits_key`. Only an admin's `Invite` and `Uninvite` apply, each on the list as it stands (a repeat notes no
/// effect); no edit writes the list itself, an admin's included; the list holds at most 64. Turning Private off keeps
/// the list, and on again adds whoever joined meanwhile (the first-friend path). Friends in place of anyone puts
/// only the admin who chose it on the list, which goes on counting; from friends to invite only adds the members, as from
/// anyone.
#[test]
fn turning_private_on_invites_the_members_and_only_an_admin_s_invites_change_the_list() {
    use bytemuck::Zeroable;
    use pe_world::components::{Access, Invited, MAX_INVITED, Who, ids};
    use pe_world::input::Input;
    let (mut f, id) = with_settings();
    let (k0, k1, k2) = (f.keys.key(0), f.keys.key(1), f.keys.key(2));
    assert!(f.w.who() == Who::Anyone && f.w.admits_key(k2) && f.w.invited().is_empty(), "not Private: anyone");
    let set = |a: Access| Op::SetRow { id: Target::Existing(id), row: row(a) };
    let private = |on: u32| set(Access { private: on, ..Access::default() });
    assert_eq!(refused(&apply(&mut f.w, &entry(&mut f.b, &tx(vec![private(1)]))).0), (None, Reason::NoPermission));
    let (on, fp) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![private(1)])));
    assert!(matches!(on, Outcome::Applied { .. }), "{on:?}");
    assert!(fp.rows.contains(&(id, ids::INVITED)), "the seeding is in the edit's footprint: {:?}", fp.rows);
    assert_eq!(f.w.who(), Who::Invited);
    let mut members = vec![k0, k1];
    members.sort();
    assert_eq!(f.w.invited(), members, "every member of the frame, in key order");
    assert_eq!((f.w.admits_key(k0), f.w.admits_key(k1), f.w.admits_key(k2)), (true, true, false));
    // A guest's invite is refused; an admin's applies, and a repeat notes no effect.
    let invite = Input::Invite { key: k2 };
    assert_eq!(refused(&input(&mut f.w, &mut f.b, &invite).0), (None, Reason::NoPermission));
    let (ok, fp) = input(&mut f.w, &mut f.a, &invite);
    assert!(matches!(ok, Outcome::Applied { .. }) && fp.rows == [(id, ids::INVITED)], "{ok:?} {fp:?}");
    assert!(f.w.admits_key(k2));
    assert_eq!(notes(&input(&mut f.w, &mut f.a, &invite).0), [Note::NoEffect { op: 0 }]);
    // World logic's all-zero key is no player's, and the list's padding: refused (@world-model's L3).
    let zero = Input::Invite { key: pe_core::MemberKey::LOGIC };
    assert_eq!(refused(&input(&mut f.w, &mut f.a, &zero).0), (None, Reason::Invalid { field: None }));
    // No edit writes the list, an admin's included: only its operations change it.
    let mut whole = Invited::zeroed();
    whole.count = 1;
    whole.keys[0] = k0;
    let write = Op::SetRow { id: Target::Existing(id), row: row(whole) };
    assert_eq!(
        refused(&apply(&mut f.w, &entry(&mut f.a, &tx(vec![write]))).0),
        (None, Reason::Invalid { field: None })
    );
    // Taking a key off: a guest can't; an admin's applies once, then notes no effect. It removes nobody.
    let uninvite = Input::Uninvite { key: k1 };
    assert_eq!(refused(&input(&mut f.w, &mut f.b, &uninvite).0), (None, Reason::NoPermission));
    assert!(matches!(input(&mut f.w, &mut f.a, &uninvite).0, Outcome::Applied { .. }));
    assert_eq!(notes(&input(&mut f.w, &mut f.a, &uninvite).0), [Note::NoEffect { op: 0 }]);
    assert!(!f.w.admits_key(k1) && f.w.permits(k1, 0), "off the list, still a member");
    // Off: everyone again, the list kept. On again: the members of that frame are added back (k1 is still one).
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &tx(vec![private(0)]))).0, Outcome::Applied { .. }));
    assert!(f.w.admits_key(k1) && f.w.invited().len() == 2);
    // Friends: k1, a member who was taken off the list, isn't put back on it, and who chose it is on it already.
    let (friends, fp) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![private(2)])));
    assert!(matches!(friends, Outcome::Applied { .. }) && !fp.rows.contains(&(id, ids::INVITED)), "{friends:?} {fp:?}");
    assert_eq!((f.w.who(), f.w.invited().len()), (Who::Friends, 2));
    assert!(f.w.admits_key(k2) && !f.w.admits_key(k1), "the list still counts");
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &tx(vec![private(1)]))).0, Outcome::Applied { .. }));
    assert!(f.w.admits_key(k1) && f.w.invited().len() == 3);
    // At most 64: the 65th invite is refused and changes nothing.
    for n in 3..MAX_INVITED as u128 {
        let mut key = [0x55; 32];
        key[..16].copy_from_slice(&n.to_le_bytes());
        let key = pe_core::MemberKey(key);
        assert!(matches!(input(&mut f.w, &mut f.a, &Input::Invite { key }).0, Outcome::Applied { .. }), "{n}");
    }
    assert_eq!(f.w.invited().len(), MAX_INVITED);
    let over = Input::Invite { key: pe_core::MemberKey([0xee; 32]) };
    assert_eq!(refused(&input(&mut f.w, &mut f.a, &over).0), (None, Reason::Full { limit: MAX_INVITED as u32 }));
    assert_eq!(f.w.invited().len(), MAX_INVITED);
}

/// (Friends; @design-reviewer) The admin who makes a domain one for friends gets back into it whoever stays there: they go
/// on the invited list, in the edit itself, and no other member does. Opening it to anyone again adds nobody. A home for
/// friends has its owner on the list from its start.
#[test]
fn making_a_domain_one_for_friends_invites_only_who_chose_it() {
    use pe_world::components::{Access, Who, ids};
    let (mut f, id) = with_settings();
    let (k0, k1) = (f.keys.key(0), f.keys.key(1));
    let who =
        |w: Who| Op::SetRow { id: Target::Existing(id), row: row(Access { private: w.code(), ..Access::default() }) };
    let (to, fp) = apply(&mut f.w, &entry(&mut f.a, &tx(vec![who(Who::Friends)])));
    assert!(matches!(to, Outcome::Applied { .. }) && fp.rows.contains(&(id, ids::INVITED)), "{to:?} {fp:?}");
    assert_eq!((f.w.who(), f.w.invited()), (Who::Friends, vec![k0]));
    assert!(f.w.permits(k1, 0) && !f.w.admits_key(k1), "a member still, and not invited");
    assert!(matches!(apply(&mut f.w, &entry(&mut f.a, &tx(vec![who(Who::Anyone)]))).0, Outcome::Applied { .. }));
    assert_eq!(f.w.invited(), [k0]);
    let (mut home, _) = with_settings();
    home.w
        .set_home_access(&pe_world::preset::HomeAccess { who: Who::Friends, ..Default::default() })
        .expect("it opens");
    assert!(home.w.invited().contains(&k0), "the owner");
}

/// (The Private item; @design-reviewer's M1 on 53d06cdfe) A home's genesis sets Private and its saved list after its
/// members are admitted, the members first: a saved list already full without the owner leaves the last saved keys
/// off, and the home still opens with its owner on.
#[test]
fn a_home_s_saved_list_past_the_most_keeps_its_members_on_and_never_fails() {
    use pe_world::components::{MAX_INVITED, Who};
    let (mut f, _) = with_settings();
    let (k0, k1) = (f.keys.key(0), f.keys.key(1));
    let saved: Vec<pe_core::MemberKey> = (0..MAX_INVITED as u8).map(|n| pe_core::MemberKey([n + 1; 32])).collect();
    let by_name = vec![saved[1], *saved.last().unwrap()];
    let access =
        pe_world::preset::HomeAccess { who: Who::Invited, invited: saved.clone(), by_name, ..Default::default() };
    f.w.set_home_access(&access).expect("it opens");
    let list = f.w.invited();
    let mut members = [k0, k1];
    members.sort();
    assert_eq!((f.w.who(), list.len()), (Who::Invited, MAX_INVITED));
    assert_eq!(list[..2], members[..], "the members first");
    assert_eq!(list[2..], saved[..MAX_INVITED - 2], "then the saved keys that fit");
    assert_eq!(f.w.invited_by_name(), [saved[1]], "and only one of them was invited by name");
}

/// Only an admin's `Invite` puts a player on the list by name, which is what gives a friend's role. Turning Private on
/// adds whoever is there without it, and takes it from nobody, in whichever order the two come.
#[test]
fn only_an_invite_puts_a_player_on_the_list_by_name() {
    use pe_world::components::Access;
    use pe_world::input::Input;
    let (mut f, id) = with_settings();
    f.w.set_member(f.keys.key(1), perm::ADMIN);
    let k2 = f.keys.key(2);
    f.w.set_member(k2, perm::EDIT);
    let private =
        |on| tx(vec![Op::SetRow { id: Target::Existing(id), row: row(Access { private: on, ..Access::default() }) }]);
    let ok = |o: Outcome| assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
    let mut both = Vec::new();
    for invite_first in [true, false] {
        let mut w = f.w.clone();
        let (mut a, mut b) = (EntryBuilder::new(&f.keys, 0), EntryBuilder::new(&f.keys, 1));
        if invite_first {
            ok(input(&mut w, &mut b, &Input::Invite { key: k2 }).0);
        }
        ok(apply(&mut w, &entry(&mut a, &private(1))).0);
        if !invite_first {
            assert!(w.invited().contains(&k2) && w.invited_by_name().is_empty(), "the switch names nobody");
            let (o, fp) = input(&mut w, &mut b, &Input::Invite { key: k2 });
            ok(o);
            assert_eq!(fp.rows, [(id, pe_world::components::ids::INVITED)], "on the list already, and named now");
        }
        both.push((w.invited().len(), w.invited_by_name()));
        assert_eq!(notes(&input(&mut w, &mut b, &Input::Invite { key: k2 }).0), [Note::NoEffect { op: 0 }]);
        ok(apply(&mut w, &entry(&mut a, &private(0))).0);
        ok(apply(&mut w, &entry(&mut a, &private(1))).0);
        assert_eq!(w.invited_by_name(), [k2], "off and on again");
        // Each keeps its own mark when one before it goes, and it goes with the key.
        let other = w.invited().into_iter().find(|&k| k != k2).unwrap();
        ok(input(&mut w, &mut b, &Input::Uninvite { key: other }).0);
        assert_eq!((w.invited().len(), w.invited_by_name()), (2, vec![k2]));
        ok(input(&mut w, &mut b, &Input::Uninvite { key: k2 }).0);
        w.add_invited([k2]).unwrap();
        assert!(w.invited().contains(&k2) && w.invited_by_name().is_empty(), "back by the switch alone");
    }
    assert_eq!(both, [(3, vec![k2]), (3, vec![k2])], "in either order");
}

/// (The Private item, @fable-reviewer's condition 1) Invites and removals are operations, each applied to the list as
/// it stands at its place in the agreed order, so several admins acting at once lose nothing: two admins' invites of
/// different players in one frame both stand, in either order; and a removal crossing another admin's unrelated
/// invite leaves the removed key off and the invited one on.
#[test]
fn two_admins_invites_in_one_frame_both_stand_and_a_crossing_removal_stays_removed() {
    use pe_world::input::Input;
    let (mut f, id) = with_settings();
    f.w.set_member(f.keys.key(1), perm::EDITOR | perm::ADMIN);
    f.w.insert(id, pe_world::components::Access { private: 1, ..Default::default() }).expect("Private");
    let (k2, x, y) = (f.keys.key(2), pe_core::MemberKey([7; 32]), pe_core::MemberKey([8; 32]));
    let mut sets = Vec::new();
    for first_a in [true, false] {
        let mut w = f.w.clone();
        let (mut a, mut b) = (EntryBuilder::new(&f.keys, 0), EntryBuilder::new(&f.keys, 1));
        let (ia, ib) = (Input::Invite { key: k2 }, Input::Invite { key: x });
        if first_a {
            assert!(matches!(input(&mut w, &mut a, &ia).0, Outcome::Applied { .. }));
            assert!(matches!(input(&mut w, &mut b, &ib).0, Outcome::Applied { .. }));
        } else {
            assert!(matches!(input(&mut w, &mut b, &ib).0, Outcome::Applied { .. }));
            assert!(matches!(input(&mut w, &mut a, &ia).0, Outcome::Applied { .. }));
        }
        // Admin A takes k2 off while admin B invites y, crossing.
        assert!(matches!(input(&mut w, &mut a, &Input::Uninvite { key: k2 }).0, Outcome::Applied { .. }));
        assert!(matches!(input(&mut w, &mut b, &Input::Invite { key: y }).0, Outcome::Applied { .. }));
        let mut set = w.invited();
        set.sort();
        sets.push(set);
    }
    let mut want = vec![x, y];
    want.sort();
    assert_eq!(sets, [want.clone(), want], "x and y on, k2 off, in either order");
}
