//! An admin puts a place back to how a saved version has it (world-model.md 7.8c): the entries that takes, and what comes of them for
//! whoever has the place, has a far one, or finds one again in which time stood still.

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, LineId, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome, Reason};
use pe_sim::{Component, ComponentId, Transform};
use pe_world::back::{Back, Place};
use pe_world::called::Calls;
use pe_world::components::{Folder, Name, Protection, RigidBody, body_kind};
use pe_world::content::Content;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::preset::home::{home_on, scenery_ids};

use pe_world::{BlobStore, Claim, Input, World, perm};

const LINE: LineId = LineId(Hash([4; 32]));
/// When the two parted, and when the place is put back.
const PARTED: u64 = 1_000;
const NOW: u64 = 5_000;
const FAR: f64 = 900.0;

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

fn at(x: f64) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range"))
}

fn on(id: ObjectId) -> Target {
    Target::Existing(id)
}

struct Run {
    w: World,
    who: Vec<EntryBuilder>,
    keys: TestKeys,
    /// The last edit.
    last: EntryRef,
}

impl Run {
    fn new(w: World) -> Run {
        let keys = TestKeys::new(1, 3);
        let mut r =
            Run { w, who: (0..3).map(|k| EntryBuilder::new(&keys, k)).collect(), keys, last: EntryRef(Hash([0; 32])) };
        r.w.set_member(r.keys.key(0), perm::ADMIN);
        r.w.set_member(r.keys.key(1), perm::EDITOR);
        r
    }

    fn tx(&mut self, by: usize, frame: u64, tx: &Transaction) -> Result<Vec<ObjectId>, Reason> {
        self.w.set_frame(Frame(frame));
        let e = self.who[by].next(Class::Edit, Frame(frame), Bytes::from(tx.encode()));
        self.last = e.id();
        match self.w.apply_edit(Frame(frame), &e).0 {
            Outcome::Applied { created, .. } => Ok(created),
            Outcome::Refused { reason, .. } => Err(reason),
            other => panic!("{other:?}"),
        }
    }

    fn ops(&mut self, by: usize, frame: u64, ops: Vec<Op>) -> Result<Vec<ObjectId>, Reason> {
        let (actor, label, preconditions, blobs, inline) = (Actor::Person, None, vec![], vec![], vec![]);
        self.tx(by, frame, &Transaction { actor, label, preconditions, ops, blobs, inline })
    }

    /// A call of `ids`, but for what the last edit brought.
    fn calls(&mut self, by: usize, frame: u64, mut ids: Vec<ObjectId>) -> Result<(), Reason> {
        self.w.set_frame(Frame(frame));
        ids.sort_unstable();
        let ids = Calls { by: self.last, cells: vec![], ids };
        let e = self.who[by].next(Class::Input, Frame(frame), Bytes::from(Input::Calls(ids).encode()));
        match self.w.apply_input(Frame(frame), &e).0 {
            Outcome::Applied { .. } => Ok(()),
            Outcome::Refused { reason, .. } => Err(reason),
            other => panic!("{other:?}"),
        }
    }

    /// A box at `x` that player 1 makes at `frame`.
    fn makes(&mut self, frame: u64, x: f64) -> ObjectId {
        let like = pe_world::test_util::big_home(1, 0, 0).items[0].clone();
        let mut rows: Vec<Row> =
            like.rows.into_iter().map(|(component, bytes)| Row { component, instance: 0, bytes }).collect();
        rows.retain(|r| r.component != Name::ID && r.component != ComponentId::TRANSFORM);
        rows.push(row(at(x)));
        self.ops(1, frame, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }]).unwrap()[0]
    }

    fn goes_to(&mut self, by: usize, frame: u64, id: ObjectId, x: f64) {
        self.ops(by, frame, vec![Op::SetRow { id: on(id), row: row(at(x)) }]).unwrap();
    }

    /// All that differs, as the admin's machine does it: a portion with its call, then anew, and what goes at the end.
    fn puts_back(&mut self, was: &World, of: &Place<'_>, frame: u64) -> usize {
        for k in 0..100 {
            let back = Back::of(&self.w, was, of);
            let Some(p) = back.portions.first() else {
                back.goes.iter().for_each(|tx| drop(self.tx(0, frame + k, tx).unwrap()));
                return k as usize;
            };
            self.tx(0, frame + k, &p.edit).unwrap();
            self.calls(0, frame + k, p.ids.clone()).unwrap();
        }
        panic!("it never ends");
    }

    fn x(&self, id: ObjectId) -> Option<f64> {
        let s = self.w.store();
        s.exists(id).then(|| (s.world_transform(id).expect("it has a place").pos - Pos::ORIGIN).0[0].round())
    }
}

/// A domain with six boxes a metre apart from 0 on and one far away, as it was saved, and their ids.
fn start() -> (Content, Vec<ObjectId>) {
    let mut c = pe_world::test_util::big_home(7, 0, 0);
    assert!(c.move_top(6, FAR, 0.0));
    let w = home_on(LINE, 5, BlobStore::default(), Pos::ORIGIN, &c).unwrap().world;
    let roots = w.content_roots(&scenery_ids());
    let c = Content::whole(&w, &roots, Pos::ORIGIN, None).unwrap();
    let ids = by_place(&w, &c);
    (c, ids)
}

/// The ids of `c`, whose things `w` has: row by row, and in each along x.
fn by_place(w: &World, c: &Content) -> Vec<ObjectId> {
    let at = |x: ObjectId| (w.store().world_transform(x).expect("it has a place").pos - Pos::ORIGIN).0;
    let mut ids = c.ids.clone();
    ids.sort_by(|a, b| [at(*a)[2], at(*a)[0]].partial_cmp(&[at(*b)[2], at(*b)[0]]).expect("numbers"));
    ids
}

fn open(c: &Content) -> World {
    home_on(LINE, 5, BlobStore::default(), Pos::ORIGIN, c).unwrap().world
}

/// The cells of the six boxes.
fn cells(w: &World, ids: &[ObjectId]) -> Vec<CellKey> {
    let places = w.places();
    ids[..6].iter().map(|x| places.cell(*x).expect("a place")).collect::<BTreeSet<_>>().into_iter().collect()
}

/// Everything a place can have become since: what was moved, deleted, carried away or taken into a hand stands as it stood; what was made
/// since is gone, also what was brought here; what is older and was carried in stays, and so does what somebody holds. What hangs on a
/// thing that was carried away stays there. Afterwards there is nothing left to put back. Red with the ids of the version left out of
/// the call, with a hand's new thing taken, and with the far things going along.
#[test]
fn a_place_goes_back_to_how_a_version_has_it() {
    let (c, ids) = start();
    let was = open(&c);
    let mut r = Run::new(open(&c));
    let place = cells(&was, &ids);
    let made_before = r.makes(PARTED - 200, 3.5);
    r.goes_to(1, NOW - 900, ids[0], 4.5);
    r.ops(1, NOW - 800, vec![Op::Delete { id: on(ids[1]) }]).unwrap();
    r.goes_to(1, NOW - 700, ids[2], FAR + 5.0);
    let hung = r.makes(NOW - 600, FAR + 6.0);
    r.ops(1, NOW - 600, vec![Op::Reparent { id: on(hung), parent: on(ids[2]), index: None, keep_world: true }])
        .unwrap();
    let new = r.makes(NOW - 500, 2.5);
    let elsewhere = r.makes(NOW - 500, FAR + 9.0);
    r.goes_to(1, NOW - 450, elsewhere, 1.5);
    r.goes_to(1, NOW - 400, ids[6], 0.5);
    let hammer = r.makes(NOW - 300, 2.0);
    for (id, hand) in [(hammer, 1), (ids[4], 2)] {
        let member = r.keys.key(1);
        let hand = ObjectId::from_u128((1 << 90) + hand);
        r.w.set_claim(id, Claim { hand, member, since: Frame(NOW - 100), until: Frame(NOW + 900) }).unwrap();
    }
    r.w.set_frame(Frame(NOW));

    let of = Place { cells: &place, parted: PARTED, removed: &[], piles: &[] };
    let back = Back::of(&r.w, &was, &of);
    assert_eq!((back.back, back.gone, back.skipped), (4, 2, 0), "3 and 5 are as they were");
    let [one] = &back.portions[..] else { panic!("{} portions", back.portions.len()) };
    assert_eq!(one.ids, BTreeSet::from([ids[0], ids[1], ids[2], ids[4]]).into_iter().collect::<Vec<_>>());
    assert_eq!(one.cells, place);
    assert_eq!(r.puts_back(&was, &of, NOW), 1);
    for (k, &id) in ids.iter().enumerate().take(6) {
        assert_eq!(r.x(id), Some(k as f64), "box {k}");
        assert_eq!(r.w.store().node(id).creator, was.store().node(id).creator);
        assert_eq!(r.w.store().node(id).made, 0, "it is as old as it was");
    }
    assert_eq!([r.x(new), r.x(elsewhere)], [None; 2]);
    assert_eq!([r.x(made_before), r.x(ids[6]), r.x(hammer)], [Some(4.0), Some(1.0), Some(2.0)]);
    assert_eq!((r.x(hung), r.w.store().parent(hung)), (Some(FAR + 6.0), None));
    let again = Back::of(&r.w, &was, &of);
    assert!(again.is_empty(), "{again:?}");

    // That side had removed the older one: then it goes as well.
    let gone = [made_before];
    let of = Place { removed: &gone, ..of };
    let back = Back::of(&r.w, &was, &of);
    assert_eq!((back.back, back.gone), (0, 1));
    r.puts_back(&was, &of, NOW + 5);
    assert_eq!(r.x(made_before), None);
}

/// A folder comes back with what was in it, whether it was moved or deleted since or something was taken out of it, and what is in it is
/// kept with the place before it is put back. Red with what lies in a folder left out: a moved one would come back empty, and its things lie loose.
#[test]
fn a_folder_comes_back_with_what_is_in_it() {
    let (c, ids) = start();
    let into = |r: &mut Run, frame, id, parent| {
        r.ops(1, frame, vec![Op::Reparent { id: on(id), parent, index: None, keep_world: true }]).unwrap();
    };
    let since: [&dyn Fn(&mut Run); 3] = [
        &|r| r.goes_to(1, NOW - 900, ids[0], 4.5),
        &|r| drop(r.ops(1, NOW - 900, vec![Op::Delete { id: on(ids[0]) }]).unwrap()),
        &|r| into(r, NOW - 900, ids[1], Target::Root),
    ];
    for (k, change) in since.into_iter().enumerate() {
        let mut r = Run::new(open(&c));
        r.ops(1, PARTED - 200, vec![Op::SetRow { id: on(ids[0]), row: row(Folder::default()) }]).unwrap();
        into(&mut r, PARTED - 100, ids[1], on(ids[0]));
        assert!(r.w.inert(ids[1]));
        // A folder is as large as what lies in it, and so it lies in another cell than the box alone.
        let place = cells(&r.w, &ids);
        let was = r.w.clone();
        let of = Place { cells: &place, parted: PARTED, removed: &[], piles: &[] };
        let kept = r.w.snapshot(Frame(PARTED)).as_it_is(&of).unwrap();
        assert_eq!(kept.store().parent(ids[1]), Some(ids[0]), "it is kept too");
        change(&mut r);
        r.w.set_frame(Frame(NOW));
        r.puts_back(&was, &of, NOW);
        assert_eq!([r.x(ids[0]), r.x(ids[1])], [Some(0.0), Some(1.0)], "case {k}");
        assert_eq!(r.w.store().parent(ids[1]), Some(ids[0]), "case {k}: it is in the folder");
        assert!(r.w.is_folder(ids[0]) && Back::of(&r.w, &was, &of).is_empty(), "case {k}");
    }
}

/// Only an admin brings things and calls them back. What the edit brought stays at the call behind it, and anything else that is
/// called goes: so nothing is there twice, whichever of its places a machine has. Red with the brought ones taken as well.
#[test]
fn the_call_spares_what_the_edit_brought() {
    let (c, ids) = start();
    let mut r = Run::new(open(&c));
    let bring = |id, creator| {
        let rows = vec![row(at(7.0))];
        vec![Op::Bring { id, parent: Target::Root, index: None, creator, made: 3, rows }]
    };
    let maker = r.keys.key(1);
    assert_eq!(r.calls(1, 10, vec![ids[2]]), Err(Reason::NoPermission));
    assert_eq!(r.ops(1, 10, bring(ids[2], maker)), Err(Reason::NoPermission));
    r.ops(0, 10, bring(ids[2], maker)).unwrap();
    let n = r.w.store().node(ids[2]);
    assert_eq!((r.x(ids[2]), n.creator, n.made), (Some(7.0), maker, 3));
    r.calls(0, 10, vec![ids[2], ids[3]]).unwrap();
    assert_eq!((r.x(ids[2]), r.x(ids[3])), (Some(7.0), None));
    assert!(r.w.tombstone(ids[3]).is_none(), "it isn't gone, only elsewhere");
    // By another edit it is another one.
    r.goes_to(0, 11, ids[4], 4.0);
    r.calls(0, 11, vec![ids[2]]).unwrap();
    assert_eq!(r.x(ids[2]), None);
    // One that was deleted comes back without its mark.
    r.ops(0, 13, vec![Op::Delete { id: on(ids[5]) }]).unwrap();
    r.ops(0, 14, bring(ids[5], maker)).unwrap();
    assert!(r.x(ids[5]).is_some() && r.w.tombstone(ids[5]).is_none());
}

/// Many things come back in several portions, and whatever ends it after some of them, each thing is as it was before or as the version
/// has it, and pressing again does the rest. A pile is never in two portions, and what stands in the way of a portion goes with it, all
/// else at the end.
#[test]
fn many_things_come_back_in_portions() {
    let mut c = pe_world::test_util::big_home(1_000, 0, 0);
    (0..1_000).for_each(|k| assert!(c.move_top(k, f64::from(k % 100) * 2.0, f64::from(k / 100) * 2.0)));
    let w = open(&c);
    let c = Content::whole(&w, &w.content_roots(&scenery_ids()), Pos::ORIGIN, None).unwrap();
    let ids = by_place(&w, &c);
    let was = open(&c);
    let mut r = Run::new(open(&c));
    let places = was.places();
    let cells: BTreeSet<CellKey> = ids.iter().filter_map(|x| places.cell(*x)).collect();
    let cells: Vec<CellKey> = cells.into_iter().collect();
    for (k, some) in ids.chunks(500).enumerate() {
        let ops = some.iter().map(|&id| Op::Delete { id: on(id) }).collect();
        r.ops(1, NOW - 100 + k as u64, ops).unwrap();
    }
    let (in_the_way, beside) = (r.makes(NOW - 50, 10.1), r.makes(NOW - 50, 11.0));
    // One pile across all rows.
    let pile: Vec<ObjectId> = ids.iter().copied().step_by(97).collect();
    let of = Place { cells: &cells, parted: PARTED, removed: &[], piles: std::slice::from_ref(&pile) };
    let back = Back::of(&r.w, &was, &of);
    assert!(back.portions.len() > 2 && back.back == 1_000, "{} portions", back.portions.len());
    let with = back.portions.iter().filter(|p| p.ids.iter().any(|x| pile.contains(x))).count();
    assert_eq!(with, 1, "the pile comes back at once");
    let deletes = |tx: &Transaction, id| tx.ops.iter().any(|op| matches!(op, Op::Delete { id: x } if *x == on(id)));
    let its = back.portions.iter().find(|p| deletes(&p.edit, in_the_way)).expect("it goes first");
    assert!(its.ids.contains(&ids[5]), "with what it stands in the way of");
    assert!(back.goes.iter().any(|tx| deletes(tx, beside)));
    for p in &back.portions {
        assert!(p.edit.encode().len() < 80 << 10, "{} bytes", p.edit.encode().len());
    }
    // It ends after two: the rest is still gone, and it goes on from there.
    for (k, p) in back.portions[..2].iter().enumerate() {
        r.tx(0, NOW + k as u64, &p.edit).unwrap();
        r.calls(0, NOW + k as u64, p.ids.clone()).unwrap();
    }
    let there = ids.iter().filter(|x| r.x(**x).is_some()).count();
    assert_eq!(there, back.portions[..2].iter().map(|p| p.ids.len()).sum::<usize>());
    assert_eq!(r.puts_back(&was, &of, NOW + 10), back.portions.len() - 2);
    assert!(Back::of(&r.w, &was, &of).is_empty());
    assert_eq!([r.x(in_the_way), r.x(beside)], [None; 2]);
}

/// Something made since lies in things of two portions: they come back as one, which takes it out. Had the first alone taken it out and been
/// refused after the second was there, the second would stand in it. Red with the first alone taking it out.
#[test]
fn what_lies_in_two_portions_makes_them_one() {
    let mut c = pe_world::test_util::big_home(1_000, 0, 0);
    (0..1_000).for_each(|k| assert!(c.move_top(k, f64::from(k % 100) * 2.0, f64::from(k / 100) * 2.0)));
    let w = open(&c);
    let c = Content::whole(&w, &w.content_roots(&scenery_ids()), Pos::ORIGIN, None).unwrap();
    let (was, ids) = (open(&c), by_place(&w, &c));
    let places = was.places();
    let cells: BTreeSet<CellKey> = ids.iter().filter_map(|x| places.cell(*x)).collect();
    let cells: Vec<CellKey> = cells.into_iter().collect();
    let of = Place { cells: &cells, parted: PARTED, removed: &[], piles: &[] };
    let mut r = Run::new(open(&c));
    for (k, some) in ids.chunks(500).enumerate() {
        let ops = some.iter().map(|&id| Op::Delete { id: on(id) }).collect();
        r.ops(1, NOW - 100 + k as u64, ops).unwrap();
    }
    let its = |b: &Back, id: ObjectId| b.portions.iter().position(|p| p.ids.contains(&id)).expect("it comes back");
    let before = Back::of(&r.w, &was, &of);
    // Two side by side in the first row, in two portions.
    let k = (0..99).find(|&k| its(&before, ids[k]) != its(&before, ids[k + 1])).expect("two portions");
    let ball = r.makes(NOW - 50, k as f64 * 2.0 + 1.0);
    let wide = pe_world::components::Collider {
        kind: pe_world::components::shape_kind::SPHERE,
        size: [0.8, 0.0, 0.0],
        ..Default::default()
    };
    r.ops(1, NOW - 49, vec![Op::SetRow { id: on(ball), row: row(wide) }]).unwrap();
    let back = Back::of(&r.w, &was, &of);
    assert_eq!(its(&back, ids[k]), its(&back, ids[k + 1]));
    let takes_out = |tx: &Transaction| tx.ops.iter().any(|op| matches!(op, Op::Delete { id: x } if *x == on(ball)));
    assert!(takes_out(&back.portions[its(&back, ids[k])].edit));
    assert_eq!(back.portions.iter().filter(|p| takes_out(&p.edit)).count(), 1);
    r.puts_back(&was, &of, NOW);
    assert_eq!((r.x(ball), Back::of(&r.w, &was, &of).is_empty()), (None, true));
}

/// What somebody protected comes back protected, with what is below it, though the admin made none of it; but nobody can be made its owner who
/// didn't make it. What lay in a group that somebody protects by now comes back beside it, where it stood. Red with an admin's own
/// rule for a protection asked, and with the group taken as any other.
#[test]
fn what_was_protected_comes_back_protected() {
    let (c, ids) = start();
    let mut w = Run::new(open(&c));
    let maker = w.keys.key(1);
    // As the version has it: one with a thing below it, protected; and one in a group whose own place is elsewhere.
    let (house, wall) = (w.makes(10, 2.2), w.makes(10, 2.6));
    let (group, lamp) = (w.makes(10, FAR), w.makes(10, 4.6));
    // What moves freely is a thing of its own, and lies in a cell of its own, whatever it hangs in.
    let free = RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() };
    w.ops(1, 15, vec![Op::SetRow { id: on(lamp), row: row(free) }]).unwrap();
    for (x, under) in [(wall, house), (lamp, group)] {
        w.ops(1, 20, vec![Op::Reparent { id: on(x), parent: on(under), index: None, keep_world: true }]).unwrap();
    }
    let protected = |id| Op::SetRow { id: on(id), row: row(Protection { owner: maker }) };
    w.ops(1, 30, vec![protected(house)]).unwrap();
    let was = w.w.clone();
    let place: Vec<CellKey> = {
        let places = was.places();
        let all = ids[..6].iter().chain([&house, &wall, &lamp]).map(|x| places.cell(*x).expect("a place"));
        all.collect::<BTreeSet<_>>().into_iter().collect()
    };
    w.ops(1, NOW - 200, vec![Op::Delete { id: on(house) }]).unwrap();
    w.ops(1, NOW - 200, vec![Op::Delete { id: on(lamp) }]).unwrap();
    w.ops(1, NOW - 100, vec![protected(group)]).unwrap();
    w.w.set_frame(Frame(NOW));

    let of = Place { cells: &place, parted: PARTED, removed: &[], piles: &[] };
    w.puts_back(&was, &of, NOW);
    assert_eq!((w.x(house), w.x(wall)), (was_x(&was, house), was_x(&was, wall)));
    assert_eq!(w.w.store().get::<Protection>(house).map(|p| p.owner), Some(maker));
    assert_eq!((w.w.store().parent(wall), w.x(lamp)), (Some(house), was_x(&was, lamp)));
    assert_eq!(w.w.store().parent(lamp), None, "nobody but its owner puts anything into the group");
    let other = Op::Bring {
        id: house,
        parent: Target::Root,
        index: None,
        creator: maker,
        made: 3,
        rows: vec![row(at(1.0)), row(Protection { owner: w.keys.key(0) })],
    };
    assert_eq!(w.ops(0, NOW + 9, vec![other]), Err(Reason::Protected { owner: maker }));
}

fn was_x(w: &World, id: ObjectId) -> Option<f64> {
    Some((w.store().world_transform(id).expect("it has a place").pos - Pos::ORIGIN).0[0].round())
}

/// Since the parting somebody built a house and protects it, and an older lamp of a third player hangs in it. Nobody but the owner takes the
/// lamp out, so both stay, and that is counted; all else in the place comes back and goes. A protected house with nothing older in it
/// goes. A thing of the version that hangs in one is brought back first, and then the house goes. Red with the lamp taken out: the edit
/// is refused, and with it every other one of the same portion.
#[test]
fn a_protected_house_with_an_older_lamp_in_it_stays() {
    let (c, ids) = start();
    let was = open(&c);
    let mut w = Run::new(open(&c));
    let maker = w.keys.key(1);
    w.w.set_member(w.keys.key(2), perm::EDITOR);
    let lamp = w.makes(10, 2.4);
    let new: Vec<ObjectId> = (0..20).map(|k| w.makes(NOW - 400, 0.1 + f64::from(k) * 0.2)).collect();
    let (house, second, third) = (w.makes(NOW - 400, 2.0), w.makes(NOW - 400, 3.0), w.makes(NOW - 400, 4.0));
    for (x, under) in [(lamp, house), (ids[2], third)] {
        w.ops(0, NOW - 300, vec![Op::Reparent { id: on(x), parent: on(under), index: None, keep_world: true }])
            .unwrap();
    }
    for x in [house, second, third] {
        w.ops(1, NOW - 200, vec![Op::SetRow { id: on(x), row: row(Protection { owner: maker }) }]).unwrap();
    }
    w.ops(1, NOW - 100, ids[3..6].iter().map(|x| Op::Delete { id: on(*x) }).collect()).unwrap();
    w.w.set_frame(Frame(NOW));
    let place: Vec<CellKey> = {
        let places = w.w.places();
        let of = |x: &ObjectId| was.places().cell(*x).or_else(|| places.cell(*x)).expect("a place");
        ids[..6].iter().chain(&new).chain([&lamp, &house, &second, &third]).map(of).collect::<BTreeSet<_>>()
    }
    .into_iter()
    .collect();
    let of = Place { cells: &place, parted: PARTED, removed: &[], piles: &[] };
    let first = Back::of(&w.w, &was, &of);
    assert_eq!((first.back, first.stuck, first.gone), (4, 1, new.len() + 2));
    let apart = Back::of_rest(&w.w, &was, &of, &BTreeSet::new(), true);
    assert!(apart.portions.len() > first.portions.len() || apart.goes.len() > first.goes.len(), "one by one");
    w.puts_back(&was, &of, NOW);
    let s = w.w.store();
    assert!(s.exists(house) && s.parent(lamp) == Some(house) && s.get::<Protection>(house).is_some());
    assert!(!new.iter().chain([&second, &third]).any(|x| s.exists(*x)));
    assert!(ids[..6].iter().all(|x| w.x(*x) == was_x(&was, *x)));
}

/// What came back once and has moved since isn't brought again, and all that comes after it still is. Red with everything compared anew.
#[test]
fn what_was_brought_is_left_as_it_is() {
    let (c, ids) = start();
    let was = open(&c);
    let mut r = Run::new(open(&c));
    let place = cells(&was, &ids);
    r.ops(1, NOW - 100, ids[..3].iter().map(|x| Op::Delete { id: on(*x) }).collect()).unwrap();
    r.w.set_frame(Frame(NOW));
    let of = Place { cells: &place, parted: PARTED, removed: &[], piles: &[] };
    let first = Back::of(&r.w, &was, &of);
    assert_eq!(first.back, 3);
    let deleted = r.w.snapshot(Frame(NOW)).deleted_of(&was, &of);
    assert_eq!(deleted, BTreeSet::from([ids[0], ids[1], ids[2]]).into_iter().collect::<Vec<_>>());
    let brought = BTreeSet::from([ids[0]]);
    let rest = Back::of_rest(&r.w, &was, &of, &brought, false);
    assert_eq!(rest.back, 2);
    assert!(rest.portions.iter().all(|p| !p.ids.contains(&ids[0])));
}

/// Whoever has only a far place loses there what was called back from it, at once, or as its time goes on if it stood still. What came
/// there afterwards stays.
#[test]
fn a_far_place_loses_what_was_called_back() {
    let (c, ids) = start();
    let mut r = Run::new(open(&c));
    r.goes_to(1, 20, ids[2], FAR + 5.0);
    let mut stood = r.w.clone();
    // The admin's edit is about something else.
    r.goes_to(0, 50, ids[4], 4.0);
    r.calls(0, 50, vec![ids[2]]).unwrap();
    assert_eq!(r.x(ids[2]), None);

    // The same place from an older state: only what was called since is taken.
    stood.set_frame(Frame(60));
    assert_eq!(stood.call_late(&ids, 20).removed, [], "nothing was called as far as this state knows");
    let mut late = r.w.clone();
    late.create(ids[2], None, r.keys.key(1), pe_world::GENESIS).unwrap();
    late.insert(ids[2], at(FAR + 5.0)).unwrap();
    assert_eq!(late.clone().call_late(&ids, 50).removed, [], "it came there after the call");
    assert_eq!(late.call_late(&ids, 49).removed, [ids[2]]);
}
