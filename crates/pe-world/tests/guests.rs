//! What a guest may change and how much they may make (world-model.md 7.8a).

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::{Frame, Hash, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, GuestLimit, Outcome, Reason};
use pe_sim::{Component, ComponentId, Transform};
use pe_world::cleared::MadeBy;
use pe_world::components::{Active, Folder, Light, Made, Name, Playback, RigidBody, ids};
use pe_world::content::Content;
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::guests::{Count, Limits};
use pe_world::preset::home::{home_on, scenery_ids, starter};
use pe_world::savelog::{At, State, Tracker, encode, header, read};
use pe_world::script::{Author, LogicReport, Ran, pack_source, tag_desc};
use pe_world::{BlobRef, BlobStore, GENESIS, Input, Read, World, perm};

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
        self.run_tx(who, tx(ops))
    }

    fn run_tx(&mut self, who: usize, t: Transaction) -> Result<Vec<ObjectId>, Reason> {
        let e = self.who[who].next(Class::Edit, Frame(1), Bytes::from(t.encode()));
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

/// Source `src`'s archive.
fn archive(src: u8) -> Vec<u8> {
    pack_source(&[("src/lib.rs", format!("// {src}\n").as_bytes())]).unwrap()
}

/// The ops that commit source `src` to `script`, whose version now is `base`.
fn commit(script: AssetTarget, base: Option<pe_seams::Version>, src: u8) -> Vec<Op> {
    let archive = archive(src);
    let v = Hash(BlobRef::of(&archive).hash);
    let hash = |b| Hash([b; 32]);
    vec![
        Op::Register { components: vec![tag_desc(&v)], modes: vec![] },
        Op::commit_script(script, base, archive.into(), hash(1), hash(2), hash(3), 1),
    ]
}

/// Script `a`'s waiting version, attested by everyone, runs.
fn activate(f: &mut Fx, a: [u8; 32]) {
    let version = f.w.pending()[&a].v();
    for who in 0..8 {
        let done = f.w.pending()[&a].attested.iter().any(|(k, _)| *k == f.keys[who]);
        if !done {
            f.run(who, vec![Op::AttestBuild { script: a, version, module: Hash([3; 32]) }]).unwrap();
        }
    }
    f.w.end_frame(Frame(1));
    assert_eq!(f.w.modules()[&a].v(), version);
}

/// A guest adds a script, changes it and takes it out; another guest does none of that to it, and an admin all of it. A new
/// version is whose its author is, but the same source again stays the guest's, whoever commits it.
#[test]
fn a_guest_s_script_is_theirs() {
    let mut f = fx();
    f.run(1, commit(AssetTarget::New(0), None, 1)).unwrap();
    let a = *f.w.pending().keys().next().unwrap();
    let theirs = Author { key: f.keys[1], guest: true };
    assert_eq!((f.w.pending()[&a].by, f.w.idle_scripts()[&a].by), (theirs, theirs));
    let remove = |base| vec![Op::RemoveScript { script: a, base }];
    let first = f.w.pending()[&a].version;
    assert_eq!(f.run(2, remove(first)), Err(Reason::NoPermission), "before it runs, too");
    activate(&mut f, a);
    assert_eq!(f.w.modules()[&a].by, theirs);
    assert_eq!(f.run(2, commit(AssetTarget::Existing(a), Some(first), 2)), Err(Reason::NoPermission));
    assert_eq!(f.run(2, remove(first)), Err(Reason::NoPermission));
    // The same source, by an admin.
    f.run(0, commit(AssetTarget::Existing(a), Some(first), 1)).unwrap();
    activate(&mut f, a);
    assert_eq!(f.w.modules()[&a].by, theirs);
    let now = f.w.modules()[&a].version;
    f.run(1, commit(AssetTarget::Existing(a), Some(now), 2)).unwrap();
    activate(&mut f, a);
    let now = f.w.modules()[&a].version;
    let mut out = Fx { w: f.w.clone(), who: f.who.clone(), keys: f.keys.clone() };
    out.run(1, remove(now)).unwrap();
    assert!(!out.w.snapshot(Frame(1)).has_script(&a));
    // An admin's new version is the admin's, and then no longer the guest's to change.
    f.run(0, commit(AssetTarget::Existing(a), Some(now), 3)).unwrap();
    activate(&mut f, a);
    assert_eq!(f.w.modules()[&a].by, Author { key: f.keys[0], guest: false });
    let now = f.w.modules()[&a].version;
    assert_eq!(f.run(1, commit(AssetTarget::Existing(a), Some(now), 1)), Err(Reason::NoPermission));
}

/// A guest may have added 16 scripts, whether they run or not. Another's version of one of them, a new version and one
/// they took out don't count, and neither does anything of an admin's.
#[test]
fn a_guest_adds_so_many_scripts() {
    let mut f = fx();
    for src in 0..16 {
        f.run(1, commit(AssetTarget::New(0), None, src)).unwrap();
    }
    let full = Err(Reason::GuestLimit { which: GuestLimit::Scripts, limit: 16 });
    assert_eq!(f.run(1, commit(AssetTarget::New(0), None, 16)), full);
    f.run(2, commit(AssetTarget::New(0), None, 16)).unwrap();
    (17..40).for_each(|src| drop(f.run(0, commit(AssetTarget::New(0), None, src)).unwrap()));
    let a = *f.w.idle_scripts().iter().find(|(_, i)| i.by.key == f.keys[1]).unwrap().0;
    activate(&mut f, a);
    let base = f.w.modules()[&a].version;
    assert_eq!(f.run(1, commit(AssetTarget::New(0), None, 40)), full, "one that runs counts too");
    f.run(1, commit(AssetTarget::Existing(a), Some(base), 41)).unwrap();
    f.run(1, vec![Op::RemoveScript { script: a, base }]).unwrap();
    f.run(1, commit(AssetTarget::New(0), None, 42)).unwrap();
    assert_eq!(f.run(1, commit(AssetTarget::New(0), None, 43)), full);
}

/// Taking out their own script, a guest doesn't take an admin's object with it that has nothing else.
#[test]
fn a_guest_s_removal_deletes_nothing_someone_else_made() {
    let mut f = fx();
    let v = Hash(BlobRef::of(&archive(1)).hash);
    let field = pe_sim::FieldDesc::new("on", pe_sim::FieldKind::F32, 0, 1);
    let c = pe_world::script::script_component_id(&v, "Door", vec![field.clone()]).unwrap();
    let door = pe_sim::ComponentDesc::new(c, "Door", vec![field]).unwrap();
    let mut ops = commit(AssetTarget::New(0), None, 1);
    ops[0] = Op::Register { components: vec![tag_desc(&v), door], modes: vec![] };
    f.run(1, ops).unwrap();
    let (a, base) = f.w.pending().iter().next().map(|(a, p)| (*a, p.version)).unwrap();
    let holder = |parent| Op::Create {
        new: 0,
        parent,
        index: None,
        rows: vec![Row { component: c, instance: 0, bytes: vec![0; 4] }],
    };
    let (mine, lamp) = (f.run(1, vec![holder(Target::Root)]).unwrap(), f.run(0, vec![holder(Target::Root)]).unwrap());
    let plan = f.w.snapshot(Frame(1)).removal(&a, f.keys[1]).unwrap();
    assert_eq!((plan.gone.len(), &plan.protected), (2, &lamp));
    let remove = Op::RemoveScript { script: a, base };
    assert!(matches!(f.run(1, vec![remove.clone()]), Err(Reason::RekeyBlocked { .. })));
    assert!(f.w.snapshot(Frame(1)).removal(&a, f.keys[0]).unwrap().protected.is_empty());
    f.run(0, vec![remove]).unwrap();
    assert!(!f.w.store().exists(mine[0]) && !f.w.store().exists(lamp[0]));
}

/// What a script makes for a guest's object is counted as theirs once the stage is over, and is theirs to delete.
#[test]
fn what_a_script_made_for_a_guest_counts() {
    let mut f = fx();
    let (mine, lamp) = (f.one(1), f.one(0));
    let made = [(oid(50), mine), (oid(51), lamp), (oid(52), oid(1))];
    f.w.logic_stage(|store, _, _, _, acts| {
        let mut now = pe_world::acts::Guests::default();
        for (new, spawner) in made {
            let by = acts.giver(store, spawner);
            store.create(new).unwrap();
            acts.give(store, by, &[new], &mut now);
        }
        assert_eq!(now.of(&f.keys[1]), Count { things: 1, parts: 1 });
    });
    f.w.after_logic(Frame(1), &LogicReport { created: made.to_vec(), ..Default::default() });
    assert_eq!(*f.w.guests(), f.w.guests_anew());
    assert_eq!((f.count(1), f.count(0)), (Count { things: 2, parts: 2 }, Count::default()));
    let maker = |f: &Fx, x| f.w.store().node(x).creator;
    assert_eq!([50, 51, 52].map(|x| maker(&f, oid(x))), [f.keys[1], f.keys[0], MemberKey::LOGIC]);
    f.run(1, vec![Op::Delete { id: on(oid(50)) }]).unwrap();
    assert_eq!(f.count(1), Count { things: 1, parts: 1 });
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
        let copy = Op::Copy {
            source: on(mine),
            new: 0,
            parent: on(x),
            index: None,
            size: 1,
            of: pe_world::edit::copied_mark(&[mine]),
        };
        let hang = Op::Reparent { id: on(mine), parent: on(x), index: None, keep_world: true };
        for op in [under(on(x)), copy, hang] {
            assert_eq!(f.run(1, vec![op]), Err(Reason::NotYours { object: x, maker: f.keys[whose] }));
        }
        let tag = f.w.snapshot(Frame(1)).row_tag(x, "Light").unwrap();
        let off = Op::RemoveRow { id: on(x), component: ids::LIGHT, instance: 0, tag };
        assert_eq!(f.run(1, vec![off]), Err(Reason::NotYours { object: x, maker: f.keys[whose] }));
        // A copy of it is the guest's own.
        let copy = Op::Copy {
            source: on(x),
            new: 0,
            parent: Target::Root,
            index: None,
            size: 1,
            of: pe_world::edit::copied_mark(&[x]),
        };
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

/// Nor is it the guest's to switch off, by itself or by a move below something that is off. What is off already stays off,
/// an admin may do both, and what is all the guest's own is theirs to switch.
#[test]
fn a_guest_switches_off_nothing_that_holds_someone_else_s() {
    let mut f = fx();
    let (mine, part, lamp, off_box) = (f.one(1), f.one(1), f.one(0), f.one(1));
    let switch = |id, on_: u8| Op::SetRow { id: on(id), row: row(Active { on: on_, ..Active::default() }) };
    let hang = |id, parent| Op::Reparent { id: on(id), parent, index: None, keep_world: true };
    f.run(1, vec![switch(off_box, 0), hang(part, on(mine))]).unwrap();
    f.run(0, vec![hang(lamp, on(part))]).unwrap();
    let theirs = Err(Reason::NotYours { object: lamp, maker: f.keys[0] });
    for ops in [vec![switch(mine, 0)], vec![switch(part, 0)], vec![hang(mine, on(off_box))]] {
        assert_eq!(f.run(1, ops), theirs);
    }
    assert!(!f.w.off(lamp));
    // An admin may, and what they switched off is no longer made to go off by the guest.
    f.run(0, vec![switch(mine, 0)]).unwrap();
    f.run(1, vec![hang(mine, on(off_box))]).unwrap();
    assert!(f.w.off(lamp));
    f.run(0, vec![hang(mine, Target::Root), switch(mine, 1)]).unwrap();
    f.run(0, vec![hang(mine, on(off_box))]).unwrap();
    f.run(0, vec![hang(mine, Target::Root), hang(lamp, Target::Root)]).unwrap();
    f.run(1, vec![switch(mine, 0)]).unwrap();
    assert!(f.w.off(part) && !f.w.off(lamp));
}

/// Nor does the guest make it a folder's content, which nobody can grab: by a `Folder`, by the template folder's name, by
/// a move into a folder, or by switching a folder on again. Taking the folder off is allowed, and so is moving the box
/// with the lamp on it.
#[test]
fn a_guest_puts_nothing_of_someone_else_s_in_a_folder() {
    let mut f = fx();
    f.w.register_folders();
    let (mine, lamp, folder) = (f.one(1), f.one(0), f.one(1));
    let set = |id, r| Op::SetRow { id: on(id), row: r };
    let hang = |id, parent| Op::Reparent { id: on(id), parent, index: None, keep_world: true };
    let text = f.w.blobs().put(pe_world::templates::FOLDER.as_bytes());
    let unlisted = row(Active::default());
    let listed = row(Active::default().listing([ids::FOLDER]).unwrap());
    f.run(1, vec![set(folder, row(Folder::default()))]).unwrap();
    f.run(0, vec![hang(lamp, on(mine))]).unwrap();
    let theirs = Err(Reason::NotYours { object: lamp, maker: f.keys[0] });
    let mut named = tx(vec![set(mine, row(Name { text }))]);
    named.inline = vec![pe_world::templates::FOLDER.as_bytes().to_vec()];
    for t in [tx(vec![set(mine, row(Folder::default()))]), named, tx(vec![hang(mine, on(folder))])] {
        assert_eq!(f.run_tx(1, t), theirs);
    }
    f.run(1, vec![set(mine, listed.clone()), set(mine, row(Folder::default()))]).unwrap();
    assert_eq!(f.run(1, vec![set(mine, unlisted.clone())]), theirs);
    assert!(!f.w.inert(lamp));
    // An admin's folder it may be, and the guest may end that.
    f.run(0, vec![set(mine, unlisted)]).unwrap();
    assert!(f.w.inert(lamp));
    f.run(1, vec![set(mine, listed)]).unwrap();
    assert!(!f.w.inert(lamp));
    f.run(1, vec![set(mine, row(at(5.0)))]).unwrap();
}

/// The world after an admin's `Clear` of what `maker` made, at frame `f`.
fn cleared(f: &Fx, by: usize, maker: MemberKey, at: u64) -> (World, Result<pe_world::Footprint, Reason>) {
    let mut w = f.w.clone();
    let e = f.who[by].clone().next(Class::Input, Frame(at), Bytes::from(Input::Clear { maker }.encode()));
    w.set_frame(Frame(at));
    let out = match w.apply_input(Frame(at), &e) {
        (Outcome::Applied { created, overwrote, notes, inverse }, fp) => {
            assert!(
                created.is_empty() && overwrote.is_empty() && notes.is_empty() && inverse.is_none(),
                "it says nothing"
            );
            Ok(fp)
        }
        (Outcome::Refused { reason, .. }, _) => {
            assert_eq!(w.root(), f.w.root(), "a refused one changes nothing");
            Err(reason)
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(*w.guests(), w.guests_anew(), "the counts are what the rows say");
    (w, out)
}

/// An admin takes away everything one player made, wherever it is, in one press (7.8b): on other people's things too, and
/// with what a script made in it. A thing with something of somebody else's in it stays whole, and so does one that somebody
/// holds. Nobody else may, and only a player's can go.
#[test]
fn everything_one_player_made_goes_at_once() {
    let mut f = fx();
    f.w.set_frame(Frame(1));
    let hang = |id, parent| Op::Reparent { id: on(id), parent: on(parent), index: None, keep_world: true };
    let alone = f.make(1, 3, 2, 0.0).unwrap();
    let admins = f.one(0);
    let stuck = f.one(1);
    f.run(0, vec![hang(stuck, admins)]).unwrap();
    // World logic's part in it, with the player's own below that: one thing.
    let with_logic = f.one(1);
    f.w.create(oid(50), Some(with_logic), MemberKey::LOGIC, GENESIS).unwrap();
    let below = f.one(1);
    f.run(0, vec![hang(below, oid(50))]).unwrap();
    // Somebody else's in it, with the player's own on that one, which is a thing of its own.
    let mixed = f.make(1, 1, 1, 5.0).unwrap();
    let lamp = f.one(2);
    let on_lamp = f.one(1);
    f.run(0, vec![hang(lamp, mixed[1]), hang(on_lamp, lamp)]).unwrap();
    // Held, by its part.
    let held = f.make(1, 1, 1, 9.0).unwrap();
    f.run(0, vec![Op::SetRow { id: on(held[1]), row: row(RigidBody { grabbable: 1, ..RigidBody::STATIC_DEFAULT }) }])
        .unwrap();
    let grab = Input::Grab { object: held[1], hand: None }.encode();
    let e = f.who[2].next(Class::Input, Frame(1), Bytes::from(grab));
    assert!(matches!(f.w.apply_input(Frame(1), &e).0, Outcome::Applied { .. }));

    let maker = f.keys[1];
    let mut go = vec![alone[0], alone[3], alone[6], stuck, with_logic, on_lamp];
    go.sort();
    let mut stay = vec![mixed[0], held[0]];
    stay.sort();
    assert_eq!(f.w.made_by(maker), MadeBy { go: go.clone(), stay: stay.clone(), ..MadeBy::default() });
    assert_eq!(cleared(&f, 2, maker, 1).1, Err(Reason::NoPermission));
    assert_eq!(cleared(&f, 0, MemberKey::LOGIC, 1).1, Err(Reason::Invalid { field: None }));

    let (w, out) = cleared(&f, 0, maker, 1);
    let removed: BTreeSet<ObjectId> = out.unwrap().removed.into_iter().collect();
    let want: BTreeSet<ObjectId> = alone.iter().chain(&[stuck, with_logic, oid(50), below, on_lamp]).copied().collect();
    assert_eq!(removed, want);
    let left: BTreeSet<ObjectId> = w.store().objects().collect();
    let had: BTreeSet<ObjectId> = f.w.store().objects().collect();
    assert_eq!(left, had.difference(&want).copied().collect());
    assert_eq!(w.cleared().get(&maker), Some(&1));
    assert_eq!(w.made_by(maker), MadeBy { stay, ..MadeBy::default() });
    assert_eq!(w.guests().members[&maker], Count { things: 2, parts: 4 });

    // As after any delete, an admin brings one back, and what comes too late for its place becomes one of its own.
    f.w = w;
    f.run(0, vec![Op::Undelete { id: alone[0] }]).unwrap();
    assert_eq!(f.w.store().children(alone[0]).count(), 2);
    let late = Op::Create { new: 0, parent: on(alone[3]), index: None, rows: vec![] };
    let late = f.run(0, vec![late]).unwrap()[0];
    assert_eq!(f.w.store().parent(late), None);
}

/// Where the tombstones' record has no room for a whole thing, it goes all the same and leaves nothing to bring it back.
#[test]
fn a_clear_past_the_limit_leaves_whole_marks_or_none() {
    let mut f = fx();
    let things = f.make(1, 2, 1, 0.0).unwrap();
    let mut tops = [things[0], things[2]];
    tops.sort();
    let maker = f.keys[1];
    let (all, _) = cleared(&f, 0, maker, 1);
    assert!(tops.iter().all(|&t| all.tombstone(t).is_some()));
    pe_world::test_util::set_record_limit(pe_world::tree::tombstones_record_len(&all) - 1);
    let (w, out) = cleared(&f, 0, maker, 1);
    assert_eq!(out.unwrap().removed.len(), 4);
    assert!(things.iter().all(|&x| !w.store().exists(x)));
    let marked = things.iter().filter(|&&x| w.tombstone(x).is_some()).count();
    assert_eq!((marked, w.tombstone(tops[0]).is_some(), w.tombstone(tops[1])), (2, true, None));
    f.w = w;
    assert_eq!(f.run(0, vec![Op::Undelete { id: tops[1] }]), Err(Reason::Unknown(tops[1])));
    f.run(0, vec![Op::Undelete { id: tops[0] }]).unwrap();
    assert_eq!(f.w.store().children(tops[0]).count(), 1);
}

/// What a press costs, which a rollback past it does again: of one who made nothing here, a hundred things or all of them,
/// with a part each. Prints only.
#[test]
#[ignore = "a measurement: run it alone, in release"]
fn cost_of_a_clear() {
    use std::time::Instant;
    for things in [500u128, 2_000, 50_000] {
        for theirs in [0, 50, things] {
            let mut f = fx();
            for n in 0..things {
                let by = f.keys[if n * theirs / things != (n + 1) * theirs / things { 1 } else { 2 }];
                let top = oid(1_000 + 2 * n);
                f.w.create(top, None, by, GENESIS).unwrap();
                f.w.insert(top, at(n as f64)).unwrap();
                f.w.insert(top, RigidBody::STATIC_DEFAULT).unwrap();
                f.w.create(oid(1_001 + 2 * n), Some(top), by, GENESIS).unwrap();
            }
            f.w.root();
            let e = f.who[0].next(Class::Input, Frame(1), Bytes::from(Input::Clear { maker: f.keys[1] }.encode()));
            let mut took = Vec::new();
            for _ in 0..9 {
                let mut w = f.w.clone();
                let t = Instant::now();
                let r = w.apply_input(Frame(1), &e);
                let applied = t.elapsed();
                assert_eq!(r.1.removed.len() as u128, 2 * theirs);
                let t = Instant::now();
                w.root();
                took.push((applied, t.elapsed()));
            }
            took.sort();
            println!("{} objects, {} go: (apply, hashes) {:?}, slowest {:?}", 2 * things, 2 * theirs, took[4], took[8]);
        }
    }
}

/// What an admin's `Clear` consulted is only their own right to it, though it looks at everything: a merge that finds the
/// two copies' objects different has nothing to put back for it (divergence.md 9.3).
#[test]
fn a_clear_depends_on_nothing_but_the_right_to_it() {
    let mut f = fx();
    f.make(1, 3, 2, 0.0).unwrap();
    f.w.record_reads(true);
    let e = f.who[0].next(Class::Input, Frame(1), Bytes::from(Input::Clear { maker: f.keys[1] }.encode()));
    assert!(matches!(f.w.apply_input(Frame(1), &e).0, Outcome::Applied { .. }));
    assert_eq!(f.w.take_reads(), [Read::Member(f.keys[0])]);
}

/// Objects that stood still when it was pressed, or weren't here, lose the same when they go on: what several presses said
/// since then, the oldest first. One that took part in the step of the press has been asked already.
#[test]
fn what_stood_still_loses_the_same_when_it_goes_on() {
    let (thing, part, lamp, alone) = (oid(10), oid(11), oid(12), oid(13));
    for lamp_first in [false, true] {
        let mut f = fx();
        let (sam, ann) = (f.keys[1], f.keys[2]);
        let order = if lamp_first { [ann, sam] } else { [sam, ann] };
        for (maker, at) in order.into_iter().zip([10, 12]) {
            f.w = cleared(&f, 0, maker, at).0;
        }
        for (id, parent, maker) in
            [(thing, None, sam), (part, Some(thing), sam), (lamp, Some(part), ann), (alone, None, sam)]
        {
            f.w.create(id, parent, maker, GENESIS).unwrap();
        }
        let ids = [thing, part, lamp, alone];
        let gone = |stood| {
            let mut w = f.w.clone();
            let out = w.clear_late(&ids, |_| stood, Frame(20)).removed;
            assert!(out.iter().all(|&id| !w.store().exists(id) && w.tombstone(id).is_some()));
            out.into_iter().collect::<BTreeSet<_>>()
        };
        // The lamp keeps Sam's thing here for as long as it is in it.
        let all = if lamp_first { ids.to_vec() } else { vec![lamp, alone] };
        assert_eq!(gone(9), all.into_iter().collect());
        let second = if lamp_first { vec![alone] } else { vec![lamp] };
        assert_eq!((gone(11), gone(12)), (second.into_iter().collect(), BTreeSet::new()));
    }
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
    let source = w.blobs().put(&archive(1));
    let tag = tag_desc(&Hash(source.hash));
    let by = Author { key: keys.key(1), guest: true };
    w.add_idle_script(
        [5; 32],
        source,
        pe_world::script::Kind::Shared,
        &[tag],
        &[],
        Some(Ran { born: 1, changed: 1 }),
        by,
    )
    .unwrap();
    let exclude = scenery_ids().to_vec();
    let snap = w.snapshot(Frame(1));
    let next = Tracker::open(&State::default(), &[], &[], exclude.clone()).next(&snap, true).unwrap();
    let mut file = header();
    file.extend(encode(&mut At::first([7; 8]), &next.change, next.next, 0, true));
    let c = read(&file).unwrap().state.content().0;
    assert_eq!(c.makers.values().filter(|m| m.guest.is_some()).count(), 2);

    let again = open(&c);
    assert_eq!(again.idle_scripts()[&[5; 32]].by, by, "their script doesn't come back as an admin's");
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
    let all = Content::whole(&again, &[top], Pos::ORIGIN, None).unwrap();
    assert!(!all.scripts.is_empty() && !all.encode().windows(32).any(|b| b == keys.key(1).0), "nor whose a script is");
    assert!(one.makers.is_empty() && one.items.iter().flat_map(|i| &i.rows).all(|r| r.0 != Made::ID));
    let key = keys.key(1).0;
    assert!(!one.encode().windows(32).any(|b| b == key), "nor anywhere in its bytes");
    assert!(again.store().get_raw(ComponentId::TRANSFORM, top).is_some());
}
