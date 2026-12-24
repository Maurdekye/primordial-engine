//! What a guest may change and how much they may make (world-model.md 7.8a).

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, GuestLimit, Outcome, Reason};
use pe_sim::{Component, ComponentId, Transform};
use pe_world::components::{Light, Made, Playback, ids};
use pe_world::content::Content;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::guests::{Count, Limits};
use pe_world::preset::home::{home_on, scenery_ids, starter};
use pe_world::savelog::{At, State, Tracker, encode, header, read};
use pe_world::{BlobStore, GENESIS, World, perm};

/// What a guest holds.
const GUEST: u32 = perm::EDIT | perm::SCRIPT;

struct Fx {
    w: World,
    /// An admin, and two guests.
    who: Vec<EntryBuilder>,
    keys: Vec<MemberKey>,
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 8);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::ADMIN);
    (1..8).for_each(|k| w.set_member(keys.key(k), GUEST));
    w.create(oid(1), None, MemberKey::LOGIC, GENESIS).unwrap();
    let who = (0..8).map(|k| EntryBuilder::new(&keys, k)).collect();
    Fx { w, who, keys: (0..8).map(|k| keys.key(k)).collect() }
}

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn at(x: f64) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).unwrap())
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn on(id: ObjectId) -> Target {
    Target::Existing(id)
}

impl Fx {
    fn run(&mut self, who: usize, ops: Vec<Op>) -> Result<Vec<ObjectId>, Reason> {
        let e = self.who[who].next(Class::Edit, Frame(1), Bytes::from(tx(ops).encode()));
        let before = self.w.root();
        let out = match self.w.apply_edit(Frame(1), &e).0 {
            Outcome::Applied { created, .. } => Ok(created),
            Outcome::Refused { reason, .. } => {
                assert_eq!(self.w.root(), before, "a refused edit changes nothing");
                Err(reason)
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(*self.w.guests(), self.w.guests_anew(), "the counts are what the rows say");
        out
    }

    /// `n` things in a row at `x`, each with `parts` more under it.
    fn make(&mut self, who: usize, n: u32, parts: u32, x: f64) -> Result<Vec<ObjectId>, Reason> {
        let mut ops = Vec::new();
        for k in 0..n {
            let new = k * (parts + 1);
            ops.push(Op::Create { new, parent: Target::Root, index: None, rows: vec![row(at(x))] });
            for p in 1..=parts {
                ops.push(Op::Create { new: new + p, parent: Target::New(new), index: None, rows: vec![] });
            }
        }
        self.run(who, ops)
    }

    fn one(&mut self, who: usize) -> ObjectId {
        self.make(who, 1, 0, 0.0).unwrap()[0]
    }

    fn count(&self, who: usize) -> Count {
        self.w.guests().members.get(&self.keys[who]).copied().unwrap_or_default()
    }
}

/// Every kind of edit on an admin's lamp, on another guest's box and on world logic's folder is refused to a guest, with
/// the object and whose it is; on their own box each is taken. An admin may do all of them.
#[test]
fn a_guest_changes_only_what_is_theirs() {
    let mut f = fx();
    let (lamp, theirs, mine) = (f.one(0), f.one(2), f.one(1));
    let mode = pe_world::per_player::ModeRow {
        mode: pe_world::per_player::Mode::Decoupled,
        selector: pe_world::per_player::Selector::Latest,
    };
    let field = Light::desc().fields().iter().position(|f| f.name == "intensity").unwrap() as u16;
    let edits = |x: ObjectId| -> Vec<(&str, Op)> {
        let id = on(x);
        vec![
            ("a new row", Op::SetRow { id, row: row(Light::default()) }),
            (
                "a field",
                Op::SetField {
                    id,
                    component: ids::LIGHT,
                    instance: 0,
                    field,
                    value: bytemuck::bytes_of(&2.0f32).to_vec(),
                },
            ),
            ("a mode", Op::SetFieldMode { id, component: ids::LIGHT, field, mode: Some(mode) }),
            ("a move", Op::Reparent { id, parent: Target::Root, index: None, keep_world: true }),
            ("a delete", Op::Delete { id }),
        ]
    };
    for (x, whose) in [(lamp, 0), (theirs, 2)] {
        f.run(whose, vec![Op::SetRow { id: on(x), row: row(Light::default()) }]).unwrap();
        for (what, op) in edits(x) {
            assert_eq!(f.run(1, vec![op]), Err(Reason::NotYours { object: x, maker: f.keys[whose] }), "{what}");
        }
        let under = |parent| Op::Create { new: 0, parent, index: None, rows: vec![] };
        let copy = Op::Copy { source: on(mine), new: 0, parent: on(x), index: None, size: 1 };
        let hang = Op::Reparent { id: on(mine), parent: on(x), index: None, keep_world: true };
        for op in [under(on(x)), copy, hang] {
            assert_eq!(f.run(1, vec![op]), Err(Reason::NotYours { object: x, maker: f.keys[whose] }));
        }
        let tag = f.w.snapshot(Frame(1)).row_tag(x, "Light").unwrap();
        let off = Op::RemoveRow { id: on(x), component: ids::LIGHT, instance: 0, tag };
        assert_eq!(f.run(1, vec![off]), Err(Reason::NotYours { object: x, maker: f.keys[whose] }));
        // A copy of it is the guest's own.
        let copy = Op::Copy { source: on(x), new: 0, parent: Target::Root, index: None, size: 1 };
        let copied = f.run(1, vec![copy]).unwrap()[0];
        f.run(1, vec![Op::Delete { id: on(copied) }]).unwrap();
    }
    let logic = Err(Reason::NotYours { object: oid(1), maker: MemberKey::LOGIC });
    assert_eq!(f.run(1, vec![Op::Delete { id: on(oid(1)) }]), logic);
    f.run(1, vec![Op::Reparent { id: on(mine), parent: on(oid(1)), index: None, keep_world: true }]).unwrap();
    for (what, op) in edits(mine) {
        f.run(1, vec![op]).unwrap_or_else(|why| panic!("{what}: {why:?}"));
    }
    f.run(1, vec![Op::Undelete { id: mine }]).unwrap();
    f.run(0, vec![Op::Delete { id: on(mine) }]).unwrap();
    for (what, op) in edits(theirs) {
        f.run(0, vec![op]).unwrap_or_else(|why| panic!("an admin, {what}: {why:?}"));
    }
    assert_eq!(f.run(1, vec![Op::Undelete { id: theirs }]), Err(Reason::NotYours { object: theirs, maker: f.keys[2] }));
}

/// A guest starts, pauses and winds what plays on an admin's radio, as they press any button, also one who may not edit.
/// They don't change what plays there, take it away or put a player on an object that has none.
#[test]
fn a_guest_presses_play_on_anyone_s_radio() {
    let mut f = fx();
    let (radio, lamp) = (f.one(0), f.one(0));
    let id = on(radio);
    let song = Playback { duration: 240_000_000, playing: 1, ..Playback::default() };
    let whole = |id, p: Playback| Op::SetRow { id, row: row(p) };
    f.run(0, vec![whole(id, song)]).unwrap();
    let set = |name: &str, value: &[u8]| {
        let field = Playback::desc().fields().iter().position(|f| f.name == name).unwrap() as u16;
        Op::SetField { id, component: ids::PLAYBACK, instance: 0, field, value: value.to_vec() }
    };
    let at = |f: &Fx| f.w.store().get::<Playback>(radio).map(|p| (p.position, p.playing, p.duration)).unwrap();
    f.run(1, vec![set("playing", &0u32.to_le_bytes())]).unwrap();
    assert_eq!(at(&f), (0, 0, 240_000_000));
    // Restart, as the card sends it.
    f.run(1, vec![set("position", &7_000u64.to_le_bytes()), set("playing", &1u32.to_le_bytes())]).unwrap();
    assert_eq!(at(&f), (7_000, 1, 240_000_000));
    // An undo puts the whole row back.
    f.run(1, vec![whole(id, Playback { playing: 0, ..song })]).unwrap();
    assert_eq!(at(&f), (0, 0, 240_000_000));

    let tag = f.w.snapshot(Frame(1)).row_tag(radio, "Playback").unwrap();
    for (what, op) in [
        ("its length", set("duration", &1_000_000u64.to_le_bytes())),
        ("its round", set("period", &300_000_000u64.to_le_bytes())),
        ("another song's row", whole(id, Playback { duration: 1_000_000, ..song })),
        ("no player", Op::RemoveRow { id, component: ids::PLAYBACK, instance: 0, tag }),
        ("another row", Op::SetRow { id, row: row(Light::default()) }),
    ] {
        assert_eq!(f.run(1, vec![op]), Err(Reason::NotYours { object: radio, maker: f.keys[0] }), "{what}");
    }
    let new = whole(on(lamp), song);
    assert_eq!(f.run(1, vec![new]), Err(Reason::NotYours { object: lamp, maker: f.keys[0] }));
    // Pressing it takes no right to edit. Everything else does, on what they made themselves too.
    let mine = f.one(1);
    f.run(1, vec![whole(on(mine), song)]).unwrap();
    f.w.set_member(f.keys[1], perm::SCRIPT);
    f.run(1, vec![set("position", &0u64.to_le_bytes()), set("playing", &1u32.to_le_bytes())]).unwrap();
    assert_eq!(at(&f), (0, 1, 240_000_000));
    let no = Err(Reason::NoPermission);
    assert_eq!(f.make(1, 1, 0, 0.0), no);
    for op in [
        whole(on(mine), Playback { duration: 1_000_000, ..song }),
        Op::SetRow { id: on(mine), row: row(Light::default()) },
        Op::Delete { id: on(mine) },
        set("duration", &1_000_000u64.to_le_bytes()),
    ] {
        assert_eq!(f.run(1, vec![set("playing", &0u32.to_le_bytes()), op]), no);
    }
    // Whoever is no member presses nothing.
    let stranger = f.who.len();
    f.who.push(EntryBuilder::new(&TestKeys::new(1, 9), 8));
    assert_eq!(f.run(stranger, vec![set("playing", &0u32.to_le_bytes())]), no);
}

/// A guest's box with an admin's lamp in it isn't the guest's to delete: the lamp is named, and nothing changes.
#[test]
fn a_guest_deletes_nothing_that_holds_someone_else_s() {
    let mut f = fx();
    let (mine, lamp) = (f.one(1), f.one(0));
    f.run(0, vec![Op::Reparent { id: on(lamp), parent: on(mine), index: None, keep_world: true }]).unwrap();
    assert_eq!(f.run(1, vec![Op::Delete { id: on(mine) }]), Err(Reason::NotYours { object: lamp, maker: f.keys[0] }));
    f.run(0, vec![Op::Reparent { id: on(lamp), parent: Target::Root, index: None, keep_world: true }]).unwrap();
    f.run(1, vec![Op::Delete { id: on(mine) }]).unwrap();
}

/// Without the right to scripts none is committed; and an edit needs the right to edit.
#[test]
fn a_right_that_is_missing_is_missing() {
    let mut f = fx();
    f.w.set_member(f.keys[1], perm::OTHERS | perm::SCRIPT);
    assert_eq!(f.make(1, 1, 0, 0.0), Err(Reason::NoPermission));
    assert!(f.w.permits(f.keys[0], perm::OTHERS | perm::SCRIPT | perm::ADMIT), "an admin has them all");
}

/// The 101st thing is refused, and deleting one makes room, also in a state put back from before. What is under a thing of
/// one's own is a part of it: the 2,001st is refused. An admin's things count nowhere.
#[test]
fn a_guest_s_things_and_parts_have_limits() {
    let mut f = fx();
    let made = f.make(1, 100, 0, 0.0).unwrap();
    let things = Err(Reason::GuestLimit { which: GuestLimit::Things, limit: 100 });
    let before = f.w.clone();
    assert_eq!(f.make(1, 1, 0, 500.0), things);
    f.run(1, vec![Op::Delete { id: on(made[3]) }]).unwrap();
    f.make(1, 1, 0, 500.0).unwrap();
    assert_eq!(f.run(1, vec![Op::Undelete { id: made[3] }]), things);
    f.w = before;
    assert_eq!(f.make(1, 1, 0, 500.0), things);
    // Two of them put together are one thing, and taking them apart needs room again.
    f.run(1, vec![Op::Reparent { id: on(made[1]), parent: on(made[0]), index: None, keep_world: true }]).unwrap();
    assert_eq!(f.count(1), Count { things: 99, parts: 100 });
    f.make(1, 1, 0, 0.0).unwrap();
    let apart = Op::Reparent { id: on(made[1]), parent: Target::Root, index: None, keep_world: true };
    assert_eq!(f.run(1, vec![apart]), things);

    f.make(2, 1, 1_999, 0.0).unwrap();
    assert_eq!(f.make(2, 1, 0, 0.0), Err(Reason::GuestLimit { which: GuestLimit::Parts, limit: 2_000 }));
    f.make(0, 200, 0, 0.0).unwrap();
    assert_eq!(f.count(0), Count::default());
}

/// Guests with ever new keys can't fill one place: all of them together have a limit in each cube of 64 m. A thing counts
/// where it was made, also once it was carried away, and deleting it from there makes room.
#[test]
fn all_guests_together_have_a_limit_in_each_cube() {
    let mut f = fx();
    let made: Vec<ObjectId> = (1..6).flat_map(|k| f.make(k, 100, 0, 1.0).unwrap()).collect();
    let full = Err(Reason::GuestLimit { which: GuestLimit::AllThings, limit: 500 });
    assert_eq!(f.make(6, 1, 0, 63.0), full);
    f.make(6, 1, 0, 65.0).unwrap();
    f.make(0, 1, 0, 1.0).unwrap();
    let far = row(at(1000.0));
    f.run(1, vec![Op::SetRow { id: on(made[0]), row: far }]).unwrap();
    assert_eq!(f.make(6, 1, 0, 63.0), full, "carrying it away makes no room");
    f.run(0, vec![Op::Delete { id: on(made[0]) }]).unwrap();
    f.make(6, 1, 0, 63.0).unwrap();
    assert_eq!(f.w.guests().cubes.values().map(|c| c.things).collect::<Vec<_>>(), [500, 1]);
    assert_eq!(Limits::DEFAULT.cube.things, 500);
}

/// An edit costs the counts nothing where no guest's object is in it, and only what it touches where one is: the rows that
/// say who made what are never gone over.
#[test]
fn an_admin_s_edit_leaves_the_counts_alone() {
    let mut f = fx();
    f.make(1, 100, 9, 0.0).unwrap();
    let before = f.w.guests() as *const _;
    f.make(0, 1, 0, 0.0).unwrap();
    assert_eq!(f.w.guests() as *const _, before, "the same table");
}

/// The row that counts a thing is no edit's to write or to take off.
#[test]
fn no_edit_writes_how_a_thing_is_counted() {
    let mut f = fx();
    let mine = f.one(1);
    for who in [0, 1] {
        let set = Op::SetRow { id: on(mine), row: row(Made::default()) };
        assert!(matches!(f.run(who, vec![set]), Err(Reason::Invalid { .. })));
        let off = Op::RemoveRow { id: on(mine), component: Made::ID, instance: 0, tag: 0 };
        assert!(matches!(f.run(who, vec![off]), Err(Reason::Invalid { .. })));
    }
}

/// A home that was saved and opened again: a guest's things are still theirs and still count where they were made, and an
/// admin's are the admin's. One of them taken by itself names nobody.
#[test]
fn a_saved_home_knows_who_made_what() {
    let keys = TestKeys::new(1, 2);
    let line = pe_world::preset::genesis_line(b"a home's record");
    let open = |c: &Content| home_on(line, 5, BlobStore::default(), Pos::ORIGIN, c).unwrap().world;
    let mut w = open(&starter());
    w.set_member(keys.key(0), perm::ADMIN);
    w.set_member(keys.key(1), GUEST);
    let make = |x: f64| {
        tx(vec![
            Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(at(x))] },
            Op::Create { new: 1, parent: Target::New(0), index: None, rows: vec![] },
        ])
    };
    for (k, x) in [(0, 10.0), (1, 200.0)] {
        let e = EntryBuilder::new(&keys, k).next(Class::Edit, Frame(1), Bytes::from(make(x).encode()));
        assert!(matches!(w.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
    }
    let exclude = scenery_ids(line, 5).to_vec();
    let snap = w.snapshot(Frame(1));
    let next = Tracker::open(&State::default(), &[], &[], exclude.clone()).next(&snap, true).unwrap();
    let mut file = header();
    file.extend(encode(&mut At::first([7; 8]), &next.change, next.next, 0, true));
    let c = read(&file).unwrap().state.content().0;
    assert_eq!(c.makers.values().filter(|m| m.guest.is_some()).count(), 2);

    let again = open(&c);
    assert_eq!(again.guests(), w.guests());
    assert_eq!(*again.guests(), again.guests_anew());
    type Kept = BTreeSet<(MemberKey, Option<([i64; 3], u8)>)>;
    let made = |w: &World| -> Kept {
        let mine: Vec<ObjectId> = w.store().objects().filter(|&x| !w.store().node(x).creator.is_logic()).collect();
        mine.iter().map(|&x| (w.store().node(x).creator, w.store().get::<Made>(x).map(|m| (m.cube, m.thing)))).collect()
    };
    assert_eq!(
        (made(&again), made(&w).len()),
        (made(&w), 3),
        "one of the admin's kind, and a guest's thing and its part"
    );
    let top = again.content_roots(&exclude).into_iter().find(|&x| again.store().get::<Made>(x).is_some()).unwrap();
    let one = Content::object_from_world(&again, top, Pos::ORIGIN, None).unwrap();
    assert!(one.makers.is_empty() && one.items.iter().flat_map(|i| &i.rows).all(|r| r.0 != Made::ID));
    let key = keys.key(1).0;
    assert!(!one.encode().windows(32).any(|b| b == key), "nor anywhere in its bytes");
    assert!(again.store().get_raw(ComponentId::TRANSFORM, top).is_some());
}
