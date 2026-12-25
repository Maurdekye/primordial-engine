//! Switched off means it isn't there (world-model.md 3.2c, `pe_world::switch`): an object with everything under it, or one
//! component, is out of play while it is off and comes back as it was.

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome, Reason};
use pe_sim::{Component, ComponentId, Transform};
use pe_world::components::{
    Active, Collider, Folder, Hand, Light, Name, Playback, Protection, RigidBody, body_kind, ids, shape_kind,
};
use pe_world::content::Content;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::script::LogicReport;
use pe_world::switch::get_on;
use pe_world::{BlobStore, Claim, Footprint, GENESIS, Read, World, perm};

const S: u64 = 1_000_000;

fn oid(k: u128) -> ObjectId {
    ObjectId::from_u128(k)
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn off() -> Active {
    Active { on: 0, ..Active::default() }
}

fn without(c: &[ComponentId]) -> Active {
    Active::default().listing(c.iter().copied()).expect("a list")
}

/// A tray 1 with a cup 2 on it, a plain group 3 on the tray with a ball 4 in it, and a lamp 5 beside them. All but the
/// group are bodies; the cup sings and the lamp shines.
struct Fx {
    w: World,
    b: EntryBuilder,
}

fn fx() -> Fx {
    let mut w = World::new(1, BlobStore::default());
    w.register_folders();
    for k in 0..2 {
        w.set_member(keys().key(k), perm::EDITOR);
    }
    let me = keys().key(0);
    for (id, parent, body) in
        [(1, None, true), (2, Some(1), true), (3, Some(1), false), (4, Some(3), true), (5, None, true)]
    {
        w.create(oid(id), parent.map(oid), me, GENESIS).unwrap();
        let at = match parent {
            Some(_) => Transform::local([0.0, 0.5, 0.0]),
            None => Transform::at(Pos::ORIGIN.checked_add(Offset([id as f64, 0.0, 0.0])).unwrap()),
        };
        w.insert(oid(id), at).unwrap();
        if body {
            w.insert(oid(id), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).unwrap();
            w.insert(oid(id), Collider { kind: shape_kind::SPHERE, size: [0.1, 0.0, 0.0], ..Collider::default() })
                .unwrap();
        }
    }
    w.insert(oid(2), Playback { duration: 240 * S, playing: 1, ..Playback::default() }).unwrap();
    w.insert(oid(5), Light { intensity: 5.0, range: 3.0, ..Light::default() }).unwrap();
    Fx { w, b: EntryBuilder::new(&keys(), 0) }
}

impl Fx {
    fn edit(&mut self, frame: u64, ops: Vec<Op>) -> (Outcome, Footprint) {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let e = self.b.next(Class::Edit, Frame(frame), Bytes::from(t.encode()));
        self.w.apply_edit(Frame(frame), &e)
    }

    fn set<T: Component>(&mut self, frame: u64, id: u128, v: T) -> Footprint {
        let (o, fp) = self.edit(frame, vec![Op::SetRow { id: Target::Existing(oid(id)), row: row(v) }]);
        assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
        fp
    }

    fn refused<T: Component>(&mut self, id: u128, v: T) -> Reason {
        let before = self.w.store().state_hash();
        let (o, _) = self.edit(1, vec![Op::SetRow { id: Target::Existing(oid(id)), row: row(v) }]);
        assert_eq!(self.w.store().state_hash(), before);
        let Outcome::Refused { reason, .. } = o else { panic!("{o:?}") };
        reason
    }

    fn position(&self, id: u128) -> (u64, u64) {
        let p = self.w.store().get::<Playback>(oid(id)).unwrap();
        (p.position, p.anchor)
    }
}

#[test]
fn an_object_that_is_off_takes_everything_under_it_out_of_play_and_brings_it_back() {
    let mut f = fx();
    let all = f.w.physical();
    assert_eq!(all, [1, 2, 4, 5].map(oid));
    let key = f.w.physical_key();
    let fp = f.set(1, 1, off());
    assert_eq!(fp.regrouped, [oid(1)], "every body under it is affected");
    assert_ne!(f.w.physical_key(), key);
    assert_eq!(f.w.physical(), [oid(5)]);
    for k in [1, 2, 3, 4] {
        assert!(f.w.off(oid(k)) && f.w.solid(oid(k)).is_none(), "{k}");
        assert!(f.w.store().exists(oid(k)), "it is still there for what lists objects");
    }
    // One of its parts can't be on by itself.
    f.set(2, 4, Active::default());
    assert!(f.w.off(oid(4)));
    f.set(3, 1, Active::default());
    assert_eq!(f.w.physical(), all);
    // A move into something that is off is a switch too, and so is a move out.
    f.set(4, 5, off());
    let to = |p| Op::Reparent { id: Target::Existing(oid(2)), parent: p, index: None, keep_world: true };
    f.edit(5, vec![to(Target::Existing(oid(5)))]);
    assert_eq!(f.w.physical(), [1, 4].map(oid));
    f.edit(6, vec![to(Target::Root)]);
    assert_eq!(f.w.physical(), [1, 2, 4].map(oid));
}

/// One component is off by the object's list, or by its own switch, and the rest of the object stays.
#[test]
fn a_component_that_is_off_is_as_if_removed() {
    let mut f = fx();
    let light = |f: &Fx| get_on::<Light>(f.w.store(), oid(5)).is_some();
    assert!(light(&f));
    let fp = f.set(1, 5, without(&[ids::LIGHT]));
    assert_eq!(fp.regrouped, []);
    assert!(!light(&f) && f.w.store().has::<Light>(oid(5)) && f.w.there(oid(5), ids::RIGID_BODY));
    f.set(2, 5, Active::default());
    assert!(light(&f));
    // A folder that is off stores nothing: what is in it is in play again.
    f.set(3, 1, Folder::default());
    assert_eq!(f.w.physical(), [1, 5].map(oid));
    let fp = f.set(4, 1, without(&[ids::FOLDER]));
    assert_eq!(fp.regrouped, [oid(1)]);
    assert_eq!(f.w.physical(), [1, 2, 4, 5].map(oid));
    // A cup whose body is off is part of the tray.
    let cup = *f.w.store().get::<RigidBody>(oid(2)).unwrap();
    f.set(5, 2, RigidBody { active: 0, ..cup });
    assert_eq!(f.w.physical(), [1, 4, 5].map(oid));
    assert!(f.w.solid(oid(2)).is_some());
}

/// A list has one form, and holds only what can be taken off an object and has no switch of its own.
#[test]
fn a_list_has_one_form() {
    let two = without(&[ComponentId(u128::MAX), ids::LIGHT]);
    assert_eq!(two.listed().collect::<Vec<_>>(), [ids::LIGHT, ComponentId(u128::MAX)]);
    assert_eq!((two.lists(ids::LIGHT), two.lists(ids::SOUND)), (true, false));
    assert_eq!(two.invalid_field(), None);
    let many = |n: u128| Active::default().listing((0..n).map(|k| ComponentId(5_000 + k)));
    assert!(many(16).is_some_and(|a| a.listed().count() == 16) && many(17).is_none());
    let mut f = fx();
    let never = [ids::RENDERER, ids::PROTECTION, ComponentId::TRANSFORM, ids::ACTIVE, ids::LIMITS];
    for c in never.into_iter().chain([ids::MADE, ids::SCRIPTS_HELD]) {
        assert!(Active::default().listing([c]).is_none(), "{c:?}");
        let mut a = Active::default();
        a.off[0] = c.0 as u64;
        assert!(matches!(f.refused(5, a), Reason::Invalid { .. }), "{c:?}");
    }
    for off in [[ids::SOUND.0 as u64, 0, ids::LIGHT.0 as u64, 0], [0, 0, ids::LIGHT.0 as u64, 0]] {
        let mut a = Active::default();
        a.off[..4].copy_from_slice(&off);
        assert!(matches!(f.refused(5, a), Reason::Invalid { .. }), "{off:?}");
    }
}

/// What someone else holds isn't switched off under their hands, nor what it is part of; what the author holds leaves
/// their hand. Hands and the domain's settings can't be switched off at all.
#[test]
fn holds_and_what_can_t_be_switched_off() {
    let mut f = fx();
    f.w.create(oid(9), None, MemberKey::LOGIC, GENESIS).unwrap();
    f.w.insert(oid(9), Hand { owner: keys().key(0), ..bytemuck::Zeroable::zeroed() }).unwrap();
    let hold = |f: &mut Fx, member| {
        f.w.set_claim(oid(2), Claim { hand: oid(9), member, since: Frame(0), until: Frame(1_000) }).unwrap();
    };
    hold(&mut f, keys().key(1));
    assert_eq!(f.refused(1, off()), Reason::Held { by: keys().key(1) });
    f.set(1, 5, off());
    hold(&mut f, keys().key(0));
    f.set(1, 1, off());
    assert_eq!(f.w.claims().count(), 0);
    assert!(matches!(f.refused(9, off()), Reason::Invalid { .. }));
    f.w.create(oid(10), None, MemberKey::LOGIC, GENESIS).unwrap();
    f.w.set_limits(oid(10), pe_world::components::Limits { max_shapes: 100 }).unwrap();
    assert!(matches!(f.refused(10, off()), Reason::Invalid { .. }));
    // Nor by what they hang under, or by a move below something that is off (5 is).
    f.w.create(oid(11), None, keys().key(0), GENESIS).unwrap();
    f.w.create(oid(12), Some(oid(11)), keys().key(0), GENESIS).unwrap();
    f.w.create(oid(13), Some(oid(12)), MemberKey::LOGIC, GENESIS).unwrap();
    f.w.insert(oid(13), Hand { owner: keys().key(1), ..bytemuck::Zeroable::zeroed() }).unwrap();
    for id in [11, 12] {
        assert!(matches!(f.refused(id, off()), Reason::Invalid { .. }), "{id}");
    }
    let under = Op::Reparent {
        id: Target::Existing(oid(11)),
        parent: Target::Existing(oid(5)),
        index: None,
        keep_world: false,
    };
    assert!(matches!(f.edit(1, vec![under]).0, Outcome::Refused { reason: Reason::Invalid { .. }, .. }));
    // Someone else's protection stops a copy, not this, as it stops no delete (7.8); and it holds while the object is off.
    f.w.insert(oid(5), Protection { owner: keys().key(1) }).unwrap();
    let copy = |new| Op::Copy {
        source: Target::Existing(oid(5)),
        new,
        parent: Target::Root,
        index: None,
        size: 1,
        of: pe_world::edit::copied_mark(&[oid(5)]),
    };
    for v in [Active::default(), off()] {
        f.set(1, 5, v);
        assert!(matches!(f.edit(1, vec![copy(0)]).0, Outcome::Refused { reason: Reason::Protected { .. }, .. }));
    }
}

/// Only an edit that switches something or moves it reads the hands and players for that: the read set of any other holds
/// none, so putting it back in a merge can't bring one back.
#[test]
fn an_edit_that_switches_nothing_off_reads_no_hand() {
    let mut f = fx();
    f.w.create(oid(12), None, keys().key(1), GENESIS).unwrap();
    f.w.create(oid(13), Some(oid(12)), MemberKey::LOGIC, GENESIS).unwrap();
    f.w.insert(oid(13), Hand { owner: keys().key(1), ..bytemuck::Zeroable::zeroed() }).unwrap();
    let mut reads_hand = |op| {
        f.w.record_reads(true);
        let (o, _) = f.edit(1, vec![op]);
        let reads = f.w.take_reads();
        f.w.record_reads(false);
        assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
        reads.iter().filter_map(Read::object).any(|x| x == oid(12) || x == oid(13))
    };
    let on = |id| Target::Existing(oid(id));
    assert!(!reads_hand(Op::Create {
        new: 0,
        parent: Target::Root,
        index: None,
        rows: vec![row(Transform::IDENTITY)]
    }));
    assert!(!reads_hand(Op::Delete { id: on(4) }));
    assert!(reads_hand(Op::Reparent { id: on(5), parent: on(1), index: None, keep_world: true }));
    assert!(reads_hand(Op::SetRow { id: on(2), row: row(off()) }));
}

/// A song stops while it, its object or anything above it is off, and goes on from there; also through an undo, a save
/// and a delete.
#[test]
fn a_song_goes_on_from_where_it_was_switched_off() {
    let at = |s: u64| s * 60;
    for (switched, a) in [(1, off()), (2, off()), (2, without(&[ids::PLAYBACK]))] {
        let mut f = fx();
        let fp = f.set(at(20), switched, a);
        assert!(fp.rows.contains(&(oid(2), ids::PLAYBACK)));
        assert_eq!(f.position(2), (20 * S, at(20)));
        // Another edit while it is off settles nothing.
        f.set(at(30), 5, Light { intensity: 1.0, range: 3.0, ..Light::default() });
        f.w.set_frame(Frame(at(40)));
        let saved = Content::from_world(&f.w, &[oid(1)], Pos::ORIGIN, None).unwrap();
        let song = saved.items[1].rows.iter().find(|r| r.0 == ids::PLAYBACK).unwrap();
        assert_eq!(bytemuck::pod_read_unaligned::<Playback>(&song.1).position, 20 * S);
        let mut g = Fx { w: f.w.clone(), b: f.b.clone() };
        g.edit(at(50), vec![Op::Delete { id: Target::Existing(oid(1)) }]);
        g.edit(at(60), vec![Op::Undelete { id: oid(1) }]);
        assert_eq!(g.position(2), (20 * S, at(60)));
        f.set(at(50), switched, Active::default());
        assert_eq!(f.position(2), (20 * S, at(50)), "{switched}");
        assert_eq!(f.w.store().get::<Playback>(oid(2)).unwrap().at(at(55), 60), 25 * S);
    }
}

/// The same when a script destroys what is off above a song and leaves the song behind: it is on again, and goes on from
/// where it was.
#[test]
fn a_song_that_a_script_leaves_behind_goes_on_from_there_too() {
    let at = |s: u64| s * 60;
    let mut f = fx();
    f.set(at(20), 1, off());
    let left = [oid(2), oid(3)];
    f.w.logic_stage(|store, _, _, _, _| {
        left.iter().for_each(|&x| store.set_parent_keep_world(x, None, None).unwrap());
        store.destroy(oid(1)).unwrap();
    });
    let report = LogicReport { removed: vec![oid(1)], orphaned: left.to_vec(), ..LogicReport::default() };
    let fp = f.w.after_logic(Frame(at(40)), &report);
    assert!(!f.w.off(oid(2)) && fp.rows.contains(&(oid(2), ids::PLAYBACK)));
    assert_eq!(f.position(2), (20 * S, at(40)));
}

/// An object keeps its name, its colliders count and it is saved while it is off, still off.
#[test]
fn what_is_off_is_saved_and_copied_off() {
    let mut f = fx();
    let text = f.w.blobs().put(b"Tray");
    f.w.insert(oid(1), Name { text }).unwrap();
    f.set(1, 1, off());
    let c = Content::from_world(&f.w, &[oid(1)], Pos::ORIGIN, None).unwrap();
    assert_eq!(Content::decode(&c.encode()).unwrap(), c);
    let line = pe_world::preset::genesis_line(b"a home's record");
    let h = pe_world::preset::home::home_on(line, 1, BlobStore::default(), Pos::ORIGIN, &c).unwrap();
    let tray = pe_world::preset::find(&h.world, "Tray").unwrap();
    assert!(h.left.whole() && h.world.off(tray));
    let copy = Op::Copy {
        source: Target::Existing(oid(1)),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 4,
        of: pe_world::edit::copied_mark(&f.w.copied_with(oid(1), 4)),
    };
    let (o, fp) = f.edit(2, vec![copy]);
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
    assert!(f.w.off(fp.created[0]));
}
