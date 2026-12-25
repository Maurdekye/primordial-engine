//! Nobody but its owner takes a thing out from under a protection, by a move or by bringing it back without what
//! protected it (world-model.md 7.8).

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome, Reason};
use pe_sim::Component;
use pe_world::components::{Protection, ids};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::{BlobStore, World, perm};

const ALICE: usize = 0;
const BOB: usize = 1;
const CAROL: usize = 2;

struct Fx {
    w: World,
    who: Vec<EntryBuilder>,
    keys: Vec<MemberKey>,
}

/// Alice's protected folder with a shelf in it, and on the shelf a lamp of hers without a protection of its own.
struct Folder {
    folder: ObjectId,
    shelf: ObjectId,
    lamp: ObjectId,
}

fn on(id: ObjectId) -> Target {
    Target::Existing(id)
}

fn protection(owner: MemberKey) -> Row {
    Row { component: Protection::ID, instance: 0, bytes: bytemuck::bytes_of(&Protection { owner }).to_vec() }
}

fn create(new: u32, parent: Target) -> Op {
    Op::Create { new, parent, index: None, rows: vec![] }
}

fn put(id: ObjectId, parent: Target) -> Op {
    Op::Reparent { id: on(id), parent, index: None, keep_world: true }
}

/// A copy of the first of `ids`, which has the others below it.
fn copy(ids: &[ObjectId]) -> Op {
    let (size, of) = (ids.len() as u32, pe_world::edit::copied_mark(ids));
    Op::Copy { source: on(ids[0]), new: 0, parent: Target::Root, index: None, size, of }
}

fn fx() -> Fx {
    let keys = TestKeys::new(1, 3);
    let mut w = World::new(1, BlobStore::default());
    // Bob is even an admin: that gives nobody a right to take.
    [perm::EDITOR, perm::ADMIN, perm::EDITOR].iter().enumerate().for_each(|(k, &p)| w.set_member(keys.key(k), p));
    let who = (0..3).map(|k| EntryBuilder::new(&keys, k)).collect();
    Fx { w, who, keys: (0..3).map(|k| keys.key(k)).collect() }
}

impl Fx {
    /// `who`'s transaction, and what takes it back.
    fn run(&mut self, who: usize, ops: Vec<Op>) -> Result<(Vec<ObjectId>, Vec<Op>), Reason> {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let e = self.who[who].next(Class::Edit, Frame(1), Bytes::from(t.encode()));
        let before = self.w.root();
        match self.w.apply_edit(Frame(1), &e).0 {
            Outcome::Applied { created, inverse, .. } => {
                Ok((created, Transaction::decode(&inverse.expect("an edit's")).unwrap().ops))
            }
            Outcome::Refused { reason, .. } => {
                assert_eq!(self.w.root(), before, "a refused edit changes nothing");
                Err(reason)
            }
            other => panic!("{other:?}"),
        }
    }

    fn one(&mut self, who: usize, parent: Target) -> ObjectId {
        self.run(who, vec![create(0, parent)]).unwrap().0[0]
    }

    fn protect(&mut self, who: usize, id: ObjectId) {
        let row = protection(self.keys[who]);
        self.run(who, vec![Op::SetRow { id: on(id), row }]).unwrap();
    }

    fn folder(&mut self) -> Folder {
        let folder = self.one(ALICE, Target::Root);
        let shelf = self.one(ALICE, on(folder));
        let lamp = self.one(ALICE, on(shelf));
        self.protect(ALICE, folder);
        Folder { folder, shelf, lamp }
    }

    fn protected_by(&self, id: ObjectId) -> Option<MemberKey> {
        self.w.snapshot(Frame(1)).protected_by(id)
    }

    /// That `who` can't do `ops`, because it's protected by `owner`.
    fn refuses(&mut self, who: usize, ops: Vec<Op>, owner: usize) {
        let owner = self.keys[owner];
        assert_eq!(self.run(who, ops).err(), Some(Reason::Protected { owner }));
    }
}

/// The first way round it: Bob moves the lamp out, or the shelf it stands on, and copies it.
#[test]
fn nobody_else_moves_a_thing_out_from_under_a_protection() {
    let mut f = fx();
    let Folder { folder, shelf, lamp } = f.folder();
    let bobs = f.one(BOB, Target::Root);
    f.protect(BOB, bobs);
    f.refuses(BOB, vec![put(lamp, Target::Root)], ALICE);
    f.refuses(BOB, vec![put(shelf, Target::Root)], ALICE);
    f.refuses(BOB, vec![put(lamp, on(bobs))], ALICE);
    f.refuses(BOB, vec![put(lamp, Target::Root), copy(&[lamp]), put(lamp, on(shelf))], ALICE);
    // Under it he moves it as before, and the folder itself too, which stays protected wherever it is.
    f.run(BOB, vec![put(lamp, on(folder))]).unwrap();
    f.run(BOB, vec![put(folder, on(bobs))]).unwrap();
    assert_eq!(f.protected_by(lamp), Some(f.keys[ALICE]));
    f.refuses(BOB, vec![put(lamp, on(bobs))], ALICE);
    // Alice takes it out.
    f.run(ALICE, vec![put(lamp, Target::Root)]).unwrap();
    assert_eq!(f.protected_by(lamp), None);
}

/// A move to a place that was deleted meanwhile puts a thing at the top (7.5), so that takes it out as well.
#[test]
fn a_move_to_a_deleted_place_takes_nothing_out_either() {
    let mut f = fx();
    let Folder { folder, lamp, .. } = f.folder();
    let other = f.one(ALICE, on(folder));
    f.run(ALICE, vec![Op::Delete { id: on(other) }]).unwrap();
    f.refuses(BOB, vec![put(lamp, on(other))], ALICE);
}

/// The other way round it: Bob deletes the folder, which he may, and brings back only the lamp.
#[test]
fn nobody_else_brings_a_thing_back_without_its_protection() {
    let mut f = fx();
    let Folder { folder, shelf, lamp } = f.folder();
    f.run(BOB, vec![Op::Delete { id: on(folder) }]).unwrap();
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    f.refuses(BOB, vec![Op::Undelete { id: shelf }], ALICE);
    // With the folder it all comes back.
    f.run(BOB, vec![Op::Undelete { id: folder }]).unwrap();
    assert_eq!(f.protected_by(lamp), Some(f.keys[ALICE]));
    // Deleted one after the other, it's the same.
    f.run(BOB, vec![Op::Delete { id: on(lamp) }]).unwrap();
    f.run(BOB, vec![Op::Undelete { id: lamp }]).unwrap();
    f.run(BOB, vec![Op::Delete { id: on(lamp) }]).unwrap();
    f.run(BOB, vec![Op::Delete { id: on(folder) }]).unwrap();
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    // Alice brings it back alone.
    f.run(ALICE, vec![Op::Undelete { id: lamp }]).unwrap();
    assert_eq!((f.protected_by(lamp), f.w.store().parent(lamp)), (None, None));
}

/// The third way round it (@design-reviewer): Bob deletes the lamp in a box of his own, takes the box out, and brings the
/// lamp back into it. What it was under at its delete counts, not what is above it now.
#[test]
fn nobody_else_brings_a_thing_back_to_where_its_protection_isn_t() {
    let del = |id| Op::Delete { id: on(id) };
    // Alice's lamp in Bob's box, both in her folder.
    let boxed = || {
        let mut f = fx();
        let g = f.folder();
        let mine = f.one(BOB, on(g.folder));
        f.run(BOB, vec![put(g.lamp, on(mine))]).unwrap();
        (f, g.lamp, mine)
    };
    let (mut f, lamp, mine) = boxed();
    f.refuses(BOB, vec![put(mine, Target::Root)], ALICE);
    f.refuses(BOB, vec![del(lamp), put(mine, Target::Root), Op::Undelete { id: lamp }, copy(&[lamp])], ALICE);
    f.run(BOB, vec![del(lamp)]).unwrap();
    f.run(BOB, vec![put(mine, Target::Root)]).unwrap();
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    // Not under a protection of his own either, but in any folder of hers.
    let his = protection(f.keys[BOB]);
    let off = f.run(BOB, vec![Op::SetRow { id: on(mine), row: his }]).unwrap().1;
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    let hers = f.folder().folder;
    f.run(BOB, vec![put(mine, on(hers))]).unwrap();
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    f.run(BOB, off).unwrap();
    f.run(BOB, vec![Op::Undelete { id: lamp }]).unwrap();
    assert_eq!(f.protected_by(lamp), Some(f.keys[ALICE]));

    // Nor with the box gone again: the lamp would come to the top.
    let (mut f, lamp, mine) = boxed();
    f.run(BOB, vec![del(lamp), put(mine, Target::Root), del(mine)]).unwrap();
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    // Deleted in one transaction, the two come back together: not to the top.
    f.refuses(BOB, vec![Op::Undelete { id: mine }], ALICE);
    f.run(ALICE, vec![Op::Undelete { id: mine }]).unwrap();
    assert_eq!((f.w.store().parent(lamp), f.protected_by(lamp)), (Some(mine), None), "Alice may");
}

/// Of two protections the nearest decides: a thing leaves with its own, whoever moves it, and a move from under one owner's
/// to under another's takes it from the first.
#[test]
fn the_nearest_protection_decides_on_a_move_too() {
    let mut f = fx();
    let Folder { folder, lamp, .. } = f.folder();
    // Carol's box, protected before it came into Alice's folder.
    let carols = f.one(CAROL, Target::Root);
    f.protect(CAROL, carols);
    let inside = f.one(CAROL, on(carols));
    f.run(CAROL, vec![put(carols, on(folder))]).unwrap();
    f.refuses(BOB, vec![put(inside, on(folder))], CAROL);
    f.refuses(CAROL, vec![put(lamp, on(carols))], ALICE);
    f.run(BOB, vec![put(carols, Target::Root)]).unwrap();
    f.run(CAROL, vec![put(carols, on(folder))]).unwrap();
    f.run(BOB, vec![Op::Delete { id: on(folder) }]).unwrap();
    f.run(BOB, vec![Op::Undelete { id: carols }]).unwrap();
    assert_eq!(f.protected_by(inside), Some(f.keys[CAROL]));
    // Between two folders of the same owner anybody moves it.
    let g = f.folder();
    let h = f.folder();
    f.run(BOB, vec![put(g.lamp, on(h.folder))]).unwrap();
    assert_eq!(f.protected_by(g.lamp), Some(f.keys[ALICE]));
}

/// Whoever made a thing takes it out again, also when somebody else put it there: only what is theirs, though, and not
/// what somebody else set on it.
#[test]
fn whoever_made_a_thing_takes_it_out_again() {
    let mut f = fx();
    let Folder { folder, .. } = f.folder();
    let lamp = f.one(BOB, Target::Root);
    let shade = f.one(BOB, on(lamp));
    let back = f.run(BOB, vec![put(lamp, on(folder))]).unwrap().1;
    f.run(BOB, back).unwrap();
    assert_eq!(f.w.store().parent(lamp), None, "his undo");
    f.run(ALICE, vec![put(lamp, on(folder))]).unwrap();
    f.refuses(BOB, vec![copy(&[lamp, shade])], ALICE);
    f.refuses(CAROL, vec![put(lamp, Target::Root)], ALICE);
    f.run(BOB, vec![put(lamp, Target::Root)]).unwrap();
    // With something of Alice's on it, it stays, however far down that is.
    f.run(ALICE, vec![put(lamp, on(folder))]).unwrap();
    let ribbon = f.one(ALICE, on(shade));
    f.refuses(BOB, vec![put(lamp, Target::Root)], ALICE);
    f.run(BOB, vec![Op::Delete { id: on(folder) }]).unwrap();
    f.refuses(BOB, vec![Op::Undelete { id: lamp }], ALICE);
    f.run(BOB, vec![Op::Undelete { id: folder }]).unwrap();
    // Unless that has a protection of its own, which it keeps.
    f.protect(ALICE, ribbon);
    f.run(BOB, vec![put(lamp, Target::Root)]).unwrap();
    assert_eq!((f.protected_by(shade), f.protected_by(ribbon)), (None, Some(f.keys[ALICE])));
    f.run(BOB, vec![put(lamp, on(folder)), Op::Delete { id: on(folder) }]).unwrap();
    f.run(BOB, vec![Op::Undelete { id: lamp }]).unwrap();
    assert_eq!((f.protected_by(shade), f.protected_by(ribbon)), (None, Some(f.keys[ALICE])));
    assert!(f.w.store().get_raw(ids::PROTECTION, ribbon).is_some());
}
