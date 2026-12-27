//! A domain of which only a part is loaded is saved into a file that has all of it (regions, `42-opening-a-part.md`): what isn't
//! here isn't gone, a link to it stays, and what comes back has the number it had.

use std::collections::BTreeSet;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{CellIs, Class, Hash, Outcome};
use pe_sim::{Component, ComponentId, Transform};
use pe_world::components::{Folder, Light, Material, Name, Renderer, RigidBody, SimSize, body_kind};
use pe_world::content::{Content, ContentError};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::freed::Whose;
use pe_world::here::{CellState, Found, Here, Known};
use pe_world::open::Open;
use pe_world::places::Places;
use pe_world::preset::ARRIVAL;
use pe_world::preset::home::{home_on, scenery_ids};
use pe_world::savelog::by_place::{ByPlace, Since};
use pe_world::savelog::{
    Age, At, Begin, Contents, Entry, Note, Past, State, Stood, Told, Tracker, Until, Wide, clear, encode, encode_base,
    read,
};
use pe_world::script::{Author, Kind, LogicReport, pack_source, tag_desc};
use pe_world::test_util::give_range;
use pe_world::{BlobStore, GENESIS, Input, World, perm};

/// An object's id is a hash: far above any number.
fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128((1 << 100) + n)
}

fn at(slot: u128, z: f64) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset([40.0 * slot as f64 + 5.0, 0.0, 5.0 + z])).expect("in range"))
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// Every object has one ([`SimSize`]), which an edit gives it: without it a thing counts as 1 m large, and lies in cells of 32 m.
const SMALL: SimSize = SimSize { metres: 0.1 };

/// Something that is seen, 10 cm large. Without a mesh nothing is drawn, and its size counts for nothing.
fn drawn() -> Renderer {
    Renderer { mesh: pe_world::BlobRef::of(MESH), size: [0.05; 3], ..Renderer::default() }
}

const MESH: &[u8] = b"a mesh";

/// Always the same numbers, without a pattern.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n.max(1)
    }

    fn one<T: Copy>(&mut self, of: &[T]) -> Option<T> {
        of.get(self.below(of.len())).copied()
    }
}

/// Every cell from this level on is always here; those of 32 m come and go, each with everything in it.
const ALL_FROM: i32 = 0;
const SITE: i32 = -5;

fn site(places: &Places, x: ObjectId) -> Option<CellKey> {
    let up = |c: CellKey| CellKey { level: SITE, c: c.c.map(|v| v >> (SITE - c.level)) };
    places.cell(x).filter(|c| c.level <= SITE).map(up)
}

/// Whether `inner` is `outer` or lies in it.
fn lies_in(inner: &CellKey, outer: &CellKey) -> bool {
    let up = outer.level - inner.level;
    up >= 0 && (0..3).all(|a| inner.c[a] >> up == outer.c[a])
}

fn site_of(slot: u128) -> CellKey {
    at(slot, 0.0).at_pos().cell(SITE).expect("in range")
}

/// Where a transform of a top-level object stands.
trait AtPos {
    fn at_pos(&self) -> Pos;
}

impl AtPos for Transform {
    fn at_pos(&self) -> Pos {
        Pos::ORIGIN.checked_add(Offset(self.pos)).expect("in range")
    }
}

/// The part of `w` in the cells of `slots`, their marks of what is gone with them.
fn part(w: &World, slots: &BTreeSet<u128>) -> World {
    let sites: BTreeSet<CellKey> = slots.iter().map(|&s| site_of(s)).collect();
    let places = Places::new(w);
    let mut of: BTreeSet<ObjectId> =
        w.store().objects().filter(|&x| site(&places, x).is_some_and(|c| sites.contains(&c))).collect();
    of.extend(w.gone_in(&sites.iter().map(|c| (*c, true)).collect::<Vec<_>>()));
    let mut p = w.part(of).expect("the same registry");
    let mut here = Here::only_from(ALL_FROM);
    for s in sites {
        here.set(s, Known { state: CellState::Whole { since: Frame(1) }, within: true });
    }
    p.set_here(here);
    p
}

/// The domain as it is, and a machine that has a part of it and saves it.
struct Domain {
    w: World,
    keys: TestKeys,
    by: EntryBuilder,
    made: u128,
    /// Which boxes there are, each with the slot it stands in.
    boxes: Vec<(u128, u128)>,
    frame: u64,
    t: Tracker,
    /// With tables of contents.
    file: Vec<u8>,
    at: At,
    contents: Contents,
    here: BTreeSet<u128>,
    /// Everybody has only a part of it. Its settings don't say so, and a frame's end goes by those.
    ranged: bool,
}

const SLOTS: u128 = 24;

impl Domain {
    fn new() -> Domain {
        let keys = TestKeys::new(1, 1);
        let mut w = World::new(1, BlobStore::default());
        w.go_by_cell(true);
        w.blobs().put(MESH);
        w.set_member(keys.key(0), perm::EDITOR);
        let by = EntryBuilder::new(&keys, 0);
        let mut d = Domain {
            w,
            keys,
            by,
            made: 0,
            boxes: Vec::new(),
            frame: 1,
            t: Tracker::open(&State::default(), &[], &[], Vec::new()),
            file: Vec::new(),
            at: At::of([3; 16]).with_tables(),
            contents: Contents::default(),
            here: (0..SLOTS).collect(),
            ranged: false,
        };
        d.file = d.at.header();
        d.t.keep_wide(&State::default(), [0.5, 0.25]);
        for slot in 0..SLOTS {
            d.make(slot);
        }
        assert!(d.save(true));
        d
    }

    fn key(&self) -> MemberKey {
        self.keys.key(0)
    }

    fn make(&mut self, slot: u128) {
        self.made += 1;
        let (n, key) = (self.made, self.key());
        self.w.create(oid(n), None, key, GENESIS).expect("made");
        self.w.insert(oid(n), at(slot, n as f64 % 7.0)).expect("placed");
        self.w.insert(oid(n), Material::default()).expect("a material");
        self.w.insert(oid(n), drawn()).expect("drawn");
        self.w.insert(oid(n), SMALL).expect("a size");
        self.boxes.push((n, slot));
    }

    fn edit(&mut self, op: Op) {
        // What an edit's row points to comes with it.
        let points = matches!(&op, Op::SetRow { row, .. } if row.component == Renderer::ID);
        let t = Transaction {
            inline: if points { vec![MESH.to_vec()] } else { vec![] },
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![op],
            blobs: vec![],
        };
        let e = self.by.next(Class::Edit, Frame(self.frame), Bytes::from(t.encode()));
        let done = self.w.apply_edit(Frame(self.frame), &e).0;
        assert!(matches!(done, Outcome::Applied { .. }), "{done:?}");
    }

    fn move_box(&mut self, n: u128, slot: u128, z: f64) {
        self.edit(Op::SetRow { id: Target::Existing(oid(n)), row: row(at(slot, z)) });
        self.boxes.iter_mut().find(|b| b.0 == n).expect("a box").1 = slot;
    }

    fn link(&mut self, from: u128, to: u128) {
        let r = Renderer { material: oid(to), ..drawn() };
        self.edit(Op::SetRow { id: Target::Existing(oid(from)), row: row(r) });
    }

    fn delete(&mut self, n: u128) {
        self.edit(Op::Delete { id: Target::Existing(oid(n)) });
        self.boxes.retain(|b| b.0 != n);
    }

    fn pass(&mut self, seconds: u64) {
        self.frame += seconds * 60;
        self.w.set_frame(Frame(self.frame));
        self.w.end_frame(Frame(self.frame));
        if self.ranged {
            give_range(&mut self.w);
        }
    }

    /// The machine looks at its part, and saves it if the disk takes it.
    fn save(&mut self, disk: bool) -> bool {
        let p = if self.here.len() as u128 == SLOTS { self.w.clone() } else { part(&self.w, &self.here) };
        self.save_of(&p, p.snapshot(Frame(self.frame)), disk)
    }

    /// Saves `snap`, which is of `p`.
    fn save_of(&mut self, p: &World, snap: std::sync::Arc<pe_world::WorldSnapshot>, disk: bool) -> bool {
        let unknown = self.t.unknown(&snap);
        if !unknown.is_empty() {
            let known = self.by_place().those(&unknown).expect("a table");
            self.t.learn(&known);
        }
        self.t.look(&snap);
        let whole = self.file.len() == self.at.header().len();
        let mut next = self.t.next(&snap, whole).expect("a save");
        let missed: Vec<_> =
            next.missed.iter().map(|x| (x, p.store().get::<Renderer>(*x).map(|r| p.find(r.material)))).collect();
        assert!(missed.is_empty(), "nothing said that these had changed: {missed:?}");
        self.contents.prepare(&snap, &self.t, &mut next);
        if disk {
            let from = self.file.len() as u64;
            let b = if whole {
                encode_base(&mut self.at, &next.change, next.next, 0, &self.contents.order(&next))
            } else {
                encode(&mut self.at, &next.change, next.next, 0, false)
            };
            self.t.saved(next);
            self.file.extend(&b);
            if whole {
                self.contents.new_file(Since::of(&self.file, self.file.len() as u64, &self.at).expect("what is in it"));
            } else {
                self.contents.written();
                self.contents.saved(&b, from).expect("a save");
            }
            if self.contents.due() {
                self.table();
            }
        }
        disk
    }

    fn table(&mut self) {
        let len = self.file.len() as u64;
        let table = self.contents.table(&self.file, len, &mut self.at, &self.t, 0).expect("a table");
        self.file.extend(table.0);
        self.contents.tabled();
    }

    fn by_place(&self) -> ByPlace<'_> {
        ByPlace::open(&self.file, self.file.len() as u64).expect("a table")
    }

    /// Each place that `slots` stand for, read from the file by itself, has what is there and nothing that is elsewhere, but for
    /// what was saved since the table, which comes with any place.
    fn check_places(&self, slots: impl Iterator<Item = u128>, what: &str) {
        let mut f = self.by_place();
        let tabled = f.is_tabled();
        for slot in slots {
            let part = f.near(&[site_of(slot)]).expect("a place");
            let there: BTreeSet<ObjectId> = part.things.iter().map(|n| part.state.objects[n].id).collect();
            let want: BTreeSet<ObjectId> = self.boxes.iter().filter(|b| b.1 == slot).map(|b| oid(b.0)).collect();
            if tabled {
                assert_eq!(there, want, "{what}, slot {slot}");
            }
            let came: BTreeSet<ObjectId> = part.state.objects.values().map(|e| e.id).collect();
            assert!(came.is_superset(&want), "{what}, slot {slot}: {came:?}, {want:?}");
        }
    }

    fn saved(&self) -> Content {
        let r = read(&self.file).expect("a file");
        assert!(!r.damaged);
        r.state.content().0
    }

    /// Whether the file, read whole, has what the whole world has.
    fn check(&self, what: &str) {
        let (c, w) =
            (self.saved(), Content::from_world(&self.w, &self.w.content_roots(&[]), Pos::ORIGIN, None).unwrap());
        assert_eq!(shown(&c), shown(&w), "{what}");
        let ids: BTreeSet<ObjectId> = c.ids.iter().copied().collect();
        assert_eq!(ids.len(), c.items.len(), "{what}: nothing is in it twice");
        assert_eq!(ids, self.w.store().objects().collect(), "{what}");
    }
}

/// Each box by its place and what its link leads to, by that one's place.
fn shown(c: &Content) -> Vec<([u64; 3], Option<[u64; 3]>)> {
    let get = |i: usize, id: ComponentId| c.items[i].rows.iter().find(|r| r.0 == id).map(|r| r.1.clone());
    let place = |i: usize| {
        let t: Transform = bytemuck::pod_read_unaligned(&get(i, ComponentId::TRANSFORM).expect("a place"));
        t.pos.map(f64::to_bits)
    };
    let mut all: Vec<_> = (0..c.items.len())
        .map(|i| {
            let r: Renderer =
                bytemuck::pod_read_unaligned(&get(i, <Renderer as pe_sim::Component>::ID).expect("drawn"));
            (place(i), r.material.some().map(|m| place(m.to_u128() as usize - 1)))
        })
        .collect();
    all.sort_unstable();
    all
}

/// Whatever comes, goes, changes, is linked and removed, with a save that fails now and then: once all of it is here again,
/// the file has exactly what the domain has, and all the while it has everything that isn't here.
#[test]
fn a_part_saves_into_the_whole_file() {
    for seed in 0..8 {
        let (mut d, mut dice) = (Domain::new(), Dice(seed));
        d.check("all of it");
        let mut on_disk = true;
        for round in 0..120 {
            if on_disk {
                // What goes is on the disk.
                d.here = (0..SLOTS).filter(|_| dice.below(3) == 0).collect();
                d.save(true);
            }
            for _ in 0..dice.below(5) {
                let mine: Vec<u128> = d.boxes.iter().filter(|b| d.here.contains(&b.1)).map(|b| b.0).collect();
                let any: Vec<u128> = d.boxes.iter().map(|b| b.0).collect();
                let slots: Vec<u128> = d.here.iter().copied().collect();
                let z = dice.below(90) as f64 / 10.0;
                match (dice.below(6), dice.one(&mine), dice.one(&slots)) {
                    (0, Some(n), Some(_)) if d.boxes.len() > 12 => d.delete(n),
                    (1 | 2, Some(n), _) => d.link(n, dice.one(&any).expect("one")),
                    (3, _, Some(s)) => d.make(s),
                    // Somebody else, elsewhere.
                    (4, _, _) => d.make(dice.below(SLOTS as usize) as u128),
                    (_, Some(n), Some(s)) => d.move_box(n, s, z),
                    _ => {}
                }
            }
            d.pass(5 + dice.below(30) as u64);
            on_disk = d.save(dice.below(4) > 0);
            if on_disk {
                if dice.below(3) == 0 {
                    d.table();
                }
                let had: BTreeSet<ObjectId> = d.saved().ids.into_iter().collect();
                let mine = d.boxes.iter().filter(|b| d.here.contains(&b.1));
                assert!(mine.clone().all(|b| had.contains(&oid(b.0))), "seed {seed}, round {round}");
                d.check_places(d.here.iter().copied(), &format!("seed {seed}, round {round}"));
            }
        }
        d.save(true);
        d.here = (0..SLOTS).collect();
        d.save(true);
        d.check(&format!("seed {seed}"));
        d.check_places(0..SLOTS, &format!("seed {seed}"));
        d.table();
        d.check_places(0..SLOTS, &format!("seed {seed}, with a table"));
    }
}

/// What lies in no object: whose things were taken away, what guests have, where members arrive, and until when time ran in each
/// place. It is read with any place, and a session that has only a part goes on from it.
#[test]
fn the_domain_s_own_facts_are_read_with_any_place() {
    let mut d = Domain::new();
    let wide = d.by_place().wide().unwrap().expect("a file with tables says it");
    assert_eq!((wide.ground, wide.arrival, wide.rest, wide.cleared.len()), ([0.5, 0.25], None, None, 0));

    // A box is where members arrive from now on, and an admin takes away all that somebody made.
    let sam = MemberKey([9; 32]);
    let name = pe_world::BlobRef::of(ARRIVAL.as_bytes());
    d.w.blobs().put(ARRIVAL.as_bytes());
    d.w.insert(oid(5), Name { text: name }).expect("named");
    d.w.set_member(d.key(), perm::ADMIN | perm::EDITOR);
    d.pass(10);
    let clear = Input::Clear { maker: sam };
    let e = d.by.next(Class::Input, Frame(d.frame), Bytes::from(clear.encode()));
    assert!(matches!(d.w.apply_input(Frame(d.frame), &e).0, Outcome::Applied { .. }));
    d.save(true);
    let mut f = d.by_place();
    let wide = f.wide().unwrap().expect("said");
    assert_eq!((wide.arrival, wide.cleared.get(&sam)), (Some(oid(5)), Some(&d.w.steps())));
    assert_eq!(
        f.cell_of(oid(5)).unwrap().map(|c| CellKey { level: SITE, c: c.c.map(|v| v >> (SITE - c.level)) }),
        Some(site_of(4))
    );
    let part = f.near(&[site_of(7)]).unwrap();
    assert_eq!((part.state.wide.as_ref(), part.state.steps), (Some(&wide), d.w.steps()));
    let (c, _) = part.state.part_content();
    assert_eq!((c.steps, &c.cleared), (d.w.steps(), &wide.cleared));
    drop(f);
    assert_eq!(read(&d.file).unwrap().state.wide.as_ref(), Some(&wide));

    // The next session has a part only.
    let steps = d.w.steps();
    d.t.keep_part(wide.clone(), &Stood::default(), steps);
    let note = |slot: u128, until| Note::new(site_of(slot), until, true);
    d.t.note(note(3, Until::Last));
    d.save(true);
    d.pass(60);
    d.t.note(note(3, Until::Step(steps + 60)));
    d.t.note(note(4, Until::Last));
    d.save(true);
    let mut f = d.by_place();
    let rest = f.wide().unwrap().expect("said").rest;
    assert_eq!(rest, Some(steps), "where nobody was, time stands as the last whole session left it");
    let inner = |slot| CellKey { level: SITE - 1, c: site_of(slot).c.map(|v| v * 2 + 1) };
    let mut until = |slot: u128| f.near(&[site_of(slot)]).unwrap().state.stood.until(&inner(slot));
    assert_eq!([3, 4, 5].map(&mut until), [Some(Until::Step(steps + 60)), Some(Until::Last), None]);
    let ended = read(&d.file).unwrap().state.stood.ended(777);
    assert_eq!(ended, [note(4, Until::Step(777))], "that session is over");

    // And one that has all of it again says that of every place.
    let state = read(&d.file).unwrap().state;
    d.t.keep_wide(&state, [0.0; 2]);
    d.save(true);
    let state = read(&d.file).unwrap().state;
    assert_eq!((state.wide.unwrap().rest, state.stood.until(&inner(3))), (None, Some(Until::Last)));
    assert_eq!(Wide::default().rest, None);
}

/// A house with a wall in one place, and a box on the wall that comes by itself in another. The house is deleted while only its own
/// place is loaded. The file knows no house any more, but the box stands where it was, read by its place or with everything, before
/// a table and after it, and also once the house was brought back. Red with the house simply gone from the file: the box can't
/// be read by its place, and lands near the middle of the domain otherwise.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn what_hung_on_a_deleted_thing_stands_where_it_was() {
    let mut d = Domain::new();
    let (house, wall, crate_) = with_a_house(&mut d);
    let stood = d.w.store().world_transform(crate_).expect("a place");
    let check = |d: &Domain, there: bool, what: &str| {
        d.check(what);
        let mut f = d.by_place();
        let part = f.near(&[site_of(10)]).expect(what).state;
        let e = part.objects.values().find(|e| e.id == crate_).expect(what);
        let row = e.rows.iter().find(|r| r.0 == ComponentId::TRANSFORM).expect("a place");
        let t: Transform = bytemuck::pod_read_unaligned(&row.1);
        assert_eq!((e.parent, pe_sim::WorldTransform::root(&t)), (None, Some(stood)), "{what}");
        // What was saved since the table comes with any place, the wall too once it is back.
        let comes = |e: &Entry| e.only_place || e.id == wall && (f.is_tabled() || !there);
        assert!(part.left.is_empty() && !part.objects.values().any(comes), "{what}");
        let found = d.by_place().find(house).expect(what);
        assert_eq!(found.map(|n| n.is_some()), Some(there), "{what}");
        let read = read(&d.file).expect(what).state;
        assert_eq!(read.freed, *d.w.freed(), "{what}");
        assert_eq!(d.by_place().freed().expect(what), read.freed, "{what}");
    };
    d.here = [3].into();
    d.delete(600);
    d.pass(1);
    assert!(d.w.store().exists(crate_) && !d.w.store().exists(wall) && d.w.freed().contains_key(&house));
    d.save(true);
    check(&d, false, "a save");
    // The beginning of the file can go, and what is left still says it.
    let (len, begin) = (d.file.len() as u64, Begin { at: At::of([3; 16]).header().len() as u64, seq: 0 });
    let again = clear::still_counts(&d.file, begin, len, len).expect("sound").again;
    assert!(again.put.values().any(|e| e.only_place) && again.freed.contains_key(&house));
    d.table();
    check(&d, false, "a table");
    d.edit(Op::Undelete { id: house });
    d.pass(1);
    assert!(d.w.store().parent(wall) == Some(house) && d.w.store().parent(crate_).is_none());
    d.save(true);
    check(&d, true, "the house is back");
    d.table();
    check(&d, true, "back, and a table");
}

/// A group without a place of its own hangs in another that is turned around, and a box far away below it. The outer group goes while the
/// box isn't loaded. The inner one gets the place where the outer one stood, so the box, which nobody saved again, stands where it was.
/// Red with the inner one left without a place.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_group_without_a_place_keeps_what_is_below_it_where_it_was() {
    let mut d = Domain::new();
    with_a_house(&mut d);
    let turned = Transform { rot: [0.0, 0.0, 1.0, 0.0], ..at(3, 2.0) };
    for (n, parent, t) in [
        (620, None, Some(turned)),
        (621, Some(620), None),
        (622, Some(621), Some(Transform::local([-280.0, 0.0, 0.0]))),
    ] {
        let key = d.key();
        d.w.create(oid(n), parent.map(oid), key, GENESIS).expect("made");
        if let Some(t) = t {
            d.w.insert(oid(n), t).expect("placed");
        }
    }
    let (group, box_) = (oid(621), oid(622));
    d.w.insert(box_, RigidBody { kind: body_kind::DYNAMIC, active: 1, ..RigidBody::default() }).expect("a body");
    d.w.settle_apart_anew();
    d.pass(1);
    d.save(true);
    d.table();
    let stood = d.w.store().world_transform(box_).expect("a place");
    d.here = [3].into();
    d.delete(620);
    d.pass(1);
    d.save(true);
    assert_eq!((d.w.store().parent(group), d.w.store().parent(box_)), (None, Some(group)));
    for what in ["a save", "a table"] {
        let part = d.by_place().those(&[box_]).expect(what);
        let place = |id: ObjectId| {
            let e = part.objects.values().find(|e| e.id == id).expect(what);
            let row = e.rows.iter().find(|r| r.0 == ComponentId::TRANSFORM).expect(what);
            bytemuck::pod_read_unaligned::<Transform>(&row.1)
        };
        let of = pe_sim::WorldTransform::root(&place(group)).expect(what);
        assert_eq!(of.compose(&place(box_)), Some(stood), "{what}");
        d.table();
    }
}

/// The same house was deleted somewhere else, and the file has both as they were before. Where time stood still since, they are
/// taken apart as the domain is opened whole. If only the box's place did, the house is a later one, and stays. (@chunks-reviewer) Red with
/// all of them judged by the box's step.
#[test]
fn a_domain_opened_whole_takes_apart_what_was_deleted_meanwhile() {
    let mut d = Domain::new();
    let (house, wall, crate_) = with_a_house(&mut d);
    let state = read(&d.file).unwrap().state;
    let now = state.steps;
    for (places, stays) in [(&[3, 10][..], false), (&[10], true)] {
        let mut state = state.clone();
        state.freed.insert(house, (now - 50, Whose::Anybodys));
        for &slot in places {
            state.stood.set(Note::new(site_of(slot), Until::Step(now - 100), true));
        }
        let line = pe_world::preset::genesis_line(b"a home's record");
        let w = home_on(line, 1, BlobStore::default(), Pos::ORIGIN, &state.content().0).expect("a home").world;
        let s = w.store();
        assert_eq!((s.exists(house), s.exists(wall)), (stays, stays));
        assert!(s.exists(crate_) && s.parent(crate_).is_none());
        assert_eq!(s.world_transform(crate_), d.w.store().world_transform(crate_));
        assert_eq!(*w.freed(), state.freed);
    }
}

/// Adds a house in slot 3, turned around, with a wall, and on the wall a box that comes by itself, in slot 10. The domain has a range from
/// then on, so everybody has only a part of it.
fn with_a_house(d: &mut Domain) -> (ObjectId, ObjectId, ObjectId) {
    let key = d.key();
    let away = d.w.store().get::<Transform>(oid(11)).expect("the box in slot 10").root_pos().expect("a place")
        - at(3, 1.0).root_pos().expect("a place");
    let turned = Transform { rot: [0.0, 0.0, 1.0, 0.0], ..at(3, 1.0) };
    let far = Transform::local([-away.0[0] - 0.2, -away.0[1], away.0[2] + 2.0]);
    for (n, parent, t) in
        [(600, None, turned), (601, Some(600), Transform::local([0.2, 0.0, 0.0])), (602, Some(601), far)]
    {
        d.w.create(oid(n), parent.map(oid), key, GENESIS).expect("made");
        d.w.insert(oid(n), t).expect("placed");
        d.w.insert(oid(n), Material::default()).expect("a material");
        d.w.insert(oid(n), drawn()).expect("drawn");
        d.w.insert(oid(n), SMALL).expect("a size");
    }
    d.w.insert(oid(602), RigidBody { kind: body_kind::DYNAMIC, active: 1, ..RigidBody::default() }).expect("a body");
    give_range(&mut d.w);
    d.ranged = true;
    d.w.settle_apart_anew();
    d.pass(10);
    d.save(true);
    d.table();
    assert!(d.w.may_have_more(oid(600)) && Places::new(&d.w).cell(oid(602)) != Places::new(&d.w).cell(oid(600)));
    (oid(600), oid(601), oid(602))
}

/// A place wasn't loaded while things were called back or taken away. Whoever opens the domain whole then has them no more there, and still
/// knows of both, for somebody who brings an older copy. What time ran on for stays. Red with the rows left in the file.
#[test]
fn a_domain_opened_whole_loses_what_went_while_a_place_was_not_there() {
    let mut d = Domain::new();
    d.pass(10);
    // A visit in which nothing happens writes nothing, not even how long it was.
    d.move_box(1, 0, 3.0);
    d.save(true);
    let state = read(&d.file).unwrap().state;
    let (now, sam) = (state.steps, d.key());
    assert!(now > 200, "{now}");
    let of = |slot: u128| oid(d.boxes.iter().find(|b| b.1 == slot).expect("a box").0);
    let open = |change: &dyn Fn(&mut Wide)| {
        let mut state = state.clone();
        change(state.wide.as_mut().expect("a file with tables says it"));
        state.stood.set(Note::new(site_of(4), Until::Step(now - 100), true));
        let (content, _) = state.content();
        let w =
            home_on(pe_world::preset::genesis_line(b"a home's record"), 1, BlobStore::default(), Pos::ORIGIN, &content)
                .expect("a home")
                .world;
        let there: Vec<bool> = (0..SLOTS).map(|s| w.store().exists(of(s))).collect();
        (there, w.called().clone(), w.cleared().clone())
    };
    let all_but_4: Vec<bool> = (0..SLOTS).map(|s| s != 4).collect();
    assert!(open(&|_| {}).0.iter().all(|there| *there));
    let (there, called, _) = open(&|w| w.called = [4, 7].map(|s| (of(s), (now - 50, ()))).into());
    assert_eq!((there, called), (all_but_4.clone(), [4, 7].map(|s| (of(s), (now - 50, ()))).into()));
    let (there, _, cleared) = open(&|w| w.cleared = [(sam, now - 50)].into());
    assert_eq!((there, cleared), (all_but_4, [(sam, now - 50)].into()));
}

/// Letting go removes nothing, whatever the machine does then; and a thing that comes back is the one it was.
#[test]
fn what_is_let_go_stays_in_the_file() {
    let mut d = Domain::new();
    let before = shown(&d.saved());
    let size = d.file.len();
    d.here = [3, 4].into();
    assert!(d.save(true));
    assert_eq!((shown(&d.saved()), d.file.len()), (before, size), "nothing to save");
    // A file can't be written anew from a part.
    let snap = part(&d.w, &d.here).snapshot(Frame(1));
    assert!(matches!(d.t.next(&snap, true), Err(ContentError::Part)));
    d.move_box(4, 3, 1.5);
    d.save(true);
    assert!(d.file.len() - size < size / 8, "one box: {} on top of {size}", d.file.len() - size);
    d.here = (0..SLOTS).collect();
    let size = d.file.len();
    d.save(true);
    assert_eq!(d.file.len(), size, "what came back is as the file has it");
    d.check("all back");
}

/// (@chunks-reviewer) A car with a wheel, and on a pole far out of it a crate that is a thing of its own in another cell. Whichever
/// place is asked for, all of it comes, or what is taken in would be a car without wheels. The same for one of which only the
/// wheel was saved since the table. Red with the crate not listed below the car.
#[test]
fn what_moves_as_one_comes_as_one() {
    let mut d = Domain::new();
    let body = |kind| RigidBody { kind, active: 1, ..RigidBody::default() };
    let made = |d: &mut Domain, n: u128, parent: Option<u128>, t: Transform| {
        let key = d.key();
        d.w.create(oid(n), parent.map(oid), key, GENESIS).expect("made");
        d.w.insert(oid(n), t).expect("placed");
        d.w.insert(oid(n), Material::default()).expect("a material");
        d.w.insert(oid(n), drawn()).expect("drawn");
        d.w.insert(oid(n), SMALL).expect("a size");
    };
    let (car, wheel, pole, load) = (500, 501, 502, 503);
    made(&mut d, car, None, at(3, 1.0));
    d.w.insert(oid(car), body(body_kind::DYNAMIC)).expect("a body");
    made(&mut d, wheel, Some(car), Transform::local([0.5, 0.0, 0.0]));
    made(&mut d, pole, Some(car), Transform::local([80.0, 0.0, 0.0]));
    made(&mut d, load, Some(pole), Transform::local([0.0, 0.5, 0.0]));
    d.w.insert(oid(load), body(body_kind::DYNAMIC)).expect("a body");
    d.pass(1);
    d.save(true);
    let of = |d: &Domain, x: u128| Places::new(&d.w).cell(oid(x)).expect("a place");
    assert_ne!(of(&d, car), of(&d, load));
    let check = |d: &Domain, what: &str| {
        for x in [car, load] {
            let mut f = d.by_place();
            for part in [f.near(&[of(d, x)]).unwrap(), f.near_in(&[(of(d, x), false)], &|_| false).unwrap()] {
                let ids: BTreeSet<ObjectId> = part.state.objects.values().map(|e| e.id).collect();
                assert!(d.w.units([oid(x)]).is_subset(&ids), "{what}, from {x}: {ids:?}");
            }
        }
        // Whatever comes from elsewhere is whole too, wherever it lies.
        let far = d.by_place().near(&[site_of(20)]).unwrap().state;
        let ids: BTreeSet<ObjectId> = far.objects.values().map(|e| e.id).collect();
        for x in &ids {
            assert!(d.w.units([*x]).is_subset(&ids), "{what}: {x:?} is only half there");
        }
    };
    check(&d, "in the table");
    d.edit(Op::SetRow { id: Target::Existing(oid(wheel)), row: row(Transform::local([0.6, 0.0, 0.0])) });
    d.pass(1);
    d.save(true);
    check(&d, "the wheel saved since");
    // The crate is taken off.
    d.edit(Op::Reparent { id: Target::Existing(oid(load)), parent: Target::Root, index: None, keep_world: true });
    d.pass(1);
    d.save(true);
    check(&d, "without its load");
    let alone = d.by_place().near(&[of(&d, load)]).unwrap().state;
    assert!(alone.objects.values().any(|e| e.id == oid(load)));
}

/// Of everything hung below everything else, three deep, a cell of the file brings just what the running world has for what lies in it: a
/// floor comes with its statue and with the ball in its lift, and not with the loose boxes on it. Red with all that hangs below a
/// thing brought along, with only its parts, and with nothing said of what came without its parts.
#[test]
fn the_file_brings_what_the_running_world_does() {
    const KINDS: u128 = 6;
    let mut d = Domain::new();
    d.w.register_folders();
    let (mut above, mut n) = (vec![None], 1000);
    for deep in 0..3 {
        let mut made = Vec::new();
        for p in above {
            for kind in 0..KINDS {
                let place = match p {
                    None => at(kind * 3, 1.0),
                    // Some of them lie in another cell than what they hang on.
                    Some(_) => Transform::local([0.5 + 45.0 * (n % 3) as f64, 0.5, deep as f64]),
                };
                let key = d.key();
                d.w.create(oid(n), p, key, GENESIS).expect("made");
                d.w.insert(oid(n), place).expect("placed");
                let body = |kind| RigidBody { kind, active: 1, ..RigidBody::default() };
                match kind {
                    0 => Ok(()),
                    1 => d.w.insert(oid(n), drawn()),
                    2 => d.w.insert(oid(n), body(body_kind::STATIC)),
                    3 => d.w.insert(oid(n), body(body_kind::KINEMATIC)),
                    4 => d.w.insert(oid(n), body(body_kind::DYNAMIC)),
                    _ => d.w.insert(oid(n), Folder::default()),
                }
                .expect("a row");
                made.push(Some(oid(n)));
                n += 1;
            }
        }
        above = made;
    }
    d.pass(1);
    d.save(true);
    d.table();
    let places = Places::new(&d.w);
    let cells: BTreeSet<CellKey> = d.w.store().objects().filter_map(|x| places.cell(x)).collect();
    let (mut left, mut alone) = (0, 0);
    let mine = self::part(&d.w, &[0].into());
    for c in cells {
        let part = d.by_place().near_in(&[(c, false)], &|_| false).expect("a cell");
        // What is there only for its place lies where it does with all its parts, which aren't here.
        let running = d.w.part(d.w.things_in(&[(c, false)])).expect("a part");
        assert_eq!(&part.alone, running.alone(), "{c:?}");
        let place = part.as_world_in(&mine, &[(c, false)], &|_| false).expect("it fits");
        let in_file = place.world.places();
        for e in part.state.objects.values() {
            assert_eq!(in_file.cell(e.id), places.cell(e.id), "{c:?}: {:?}", e.id);
        }
        alone += part.alone.len();
        let part = part.state;
        let came: BTreeSet<ObjectId> = part.objects.values().map(|e| e.id).collect();
        assert_eq!(came, d.w.units(d.w.things_in(&[(c, false)])), "{c:?}");
        let below = |x: &ObjectId| d.w.store().children(*x).filter(|k| !came.contains(k)).count();
        left += came.iter().map(below).sum::<usize>();
    }
    assert!(left > 20 && alone > 5, "{left} came by themselves, {alone} without all their parts");
}

/// (Case 43, @provenance-eng, @engine-architect) In one session, things are hung on a box one after another, and each time the domain is saved. Every place of the file can be read at any time, that one with all that hangs
/// there. And the file opens whole with all of it, of which the next save takes nothing out. Red with a place that is put together at the step at which this session began: each thing hung on something since is
/// refused, and with it every place.
#[test]
fn what_this_session_hung_on_something_is_read_with_its_place() {
    const HUNG: usize = 10;
    let mut d = Domain::new();
    d.save(true);
    d.table();
    let (on, other) = (oid(d.boxes[0].0), oid(d.boxes[5].0));
    let places = |d: &Domain, hung: usize, what: &str| {
        // The lights are parts of the box. The fifth reaches a metre far, so from then on the box with all of them lies in a larger cell.
        let cells = Places::new(&d.w);
        let there: Vec<ObjectId> = d.w.store().children(on).chain([on]).collect();
        for of in [there, vec![other]] {
            let asks: BTreeSet<CellKey> = of.iter().map(|x| cells.cell(*x).expect("a cell")).collect();
            let asks: Vec<(CellKey, bool)> = asks.into_iter().map(|c| (c, false)).collect();
            let mut f = d.by_place();
            // Each of the cells read by itself has every object that lies there in the world with all of its rows, hung on the same and in the same order, and none more.
            for &(c, _) in &asks {
                let part = f.near_in(&[(c, false)], &|_| false).expect("a cell");
                let read = part.as_world_in(&d.w, &[(c, false)], &|_| false);
                let read = read.unwrap_or_else(|e| panic!("{what}, {hung} hung there, {c:?}: {e:?}")).world;
                // The cell's hash wouldn't do: it has who wrote each row last, and with which action, and no file keeps that.
                let lie = |w: &World| -> Vec<_> {
                    let (cells, s) = (Places::new(w), w.store());
                    let of = |x: ObjectId| {
                        let n = s.node(x);
                        let rows: Vec<_> = s.object_rows(x).into_iter().map(|(c, row, _)| (c, row.to_vec())).collect();
                        (x, s.parent(x).map(|p| (p, n.place)), n.made, rows)
                    };
                    let mut all: Vec<_> = s.objects().filter(|x| cells.cell(*x) == Some(c)).map(of).collect();
                    all.sort_by_key(|x| x.0);
                    all
                };
                let (by_file, in_world) = (lie(&read), lie(&d.w));
                let tabled = f.is_tabled();
                println!(
                    "{what}, {hung} hung there, tabled {tabled}, {c:?}: {} read, {} in the world",
                    by_file.len(),
                    in_world.len()
                );
                assert_eq!(by_file, in_world, "{what}, {hung} hung there, tabled {tabled}, {c:?}");
            }
            let part = f.near_in(&asks, &|_| false).expect("a cell");
            let place = part.as_world_in(&d.w, &asks, &|_| false);
            let place = place.unwrap_or_else(|e| panic!("{what}, {hung} hung there, {asks:?}: {e:?}")).world;
            assert!(of.iter().all(|x| place.store().exists(*x)), "{what}, {hung} hung there, {asks:?}");
        }
        assert_eq!(d.w.store().children(on).count(), hung);
    };
    for n in 1..=HUNG {
        d.pass(1);
        let rows = vec![row(Transform::local([0.2 * n as f64, 0.5, 0.0])), row(Light::default())];
        d.edit(Op::Create { new: 0, parent: Target::Existing(on), index: None, rows });
        d.pass(1);
        d.save(true);
        places(&d, n, "saved since the table");
    }
    d.table();
    places(&d, HUNG, "in the table");

    let (saved, line) = (read(&d.file).expect("a file").state, pe_world::preset::genesis_line(b"a home's record"));
    let (c, numbers) = saved.content();
    let home = home_on(line, 5, BlobStore::default(), Pos::ORIGIN, &c).expect("it opens");
    assert!(home.left.whole(), "{:?}", home.left);
    assert_eq!(home.world.store().children(on).count(), HUNG, "opened whole");
    let t = Tracker::open(&saved, &c.ids, &numbers, scenery_ids().to_vec());
    let next = t.next(&home.world.snapshot(Frame(1)), false).expect("a save");
    assert!(next.change.gone.is_empty(), "the next save takes out {:?}", next.change.gone);
}

/// A group that has nothing of its own but a script takes along what is below it, so it has no mark. Neither has it after a save,
/// opened whole or in part: its script's row comes after everything else. Red with the marks set before that.
#[test]
fn opening_a_home_marks_nothing_that_had_no_mark() {
    let mut d = Domain::new();
    let (key, group) = (d.key(), oid(500));
    let source = d.w.blobs().put(&pack_source(&[("src/lib.rs", b"// 1")]).expect("small"));
    let tag = tag_desc(&Hash(source.hash));
    d.w.add_idle_script([5; 32], source, Kind::Shared, std::slice::from_ref(&tag), &[], None, Author::LOGIC)
        .expect("taken");
    for (n, parent, t) in [
        (500, None, at(3, 1.0)),
        (501, Some(group), Transform::local([1.0; 3])),
        (502, Some(group), Transform::IDENTITY),
    ] {
        d.w.create(oid(n), parent, key, GENESIS).expect("made");
        d.w.insert(oid(n), t).expect("placed");
        d.w.insert(oid(n), SimSize { metres: 1.0 }).expect("a size");
    }
    for n in [501, 502] {
        d.w.insert(oid(n), Light::default()).expect("a lamp");
    }
    d.w.logic_stage(|s, _, _, _, _| s.insert_raw(tag.id(), group, &[]).expect("a script on it"));
    d.w.after_logic(Frame(d.frame), &LogicReport::default());
    assert!(!d.w.may_have_more(group) && d.w.apart_holds() && d.w.units([group]).len() == 3);
    d.pass(1);
    d.save(true);
    d.table();

    let cell = Places::new(&d.w).cell(group).expect("a cell");
    let near = d.by_place().near_in(&[(cell, false)], &|_| false).expect("a cell");
    let mine = self::part(&d.w, &[0].into());
    let place = near.as_world_in(&mine, &[(cell, false)], &|_| false).expect("it fits").world;
    assert!(place.store().exists(oid(502)) && !place.may_have_more(group) && place.apart_holds());

    let (saved, line) = (read(&d.file).expect("a file").state, pe_world::preset::genesis_line(b"a home's record"));
    let (c, numbers) = saved.content();
    let home = home_on(line, 5, BlobStore::default(), Pos::ORIGIN, &c).expect("it opens");
    assert!(home.left.whole() && home.world.store().get_raw(tag.id(), group).is_some());
    assert!(!home.world.may_have_more(group) && home.world.apart_holds());
    let t = Tracker::open(&saved, &c.ids, &numbers, scenery_ids().to_vec());
    let next = t.next(&home.world.snapshot(Frame(1)), false).expect("a save");
    let had = saved.objects.values().find(|e| e.id == group);
    let new = next.change.put.values().find(|e| e.id == group);
    assert!(new.is_none(), "nothing of it is new: {new:?}, and it had {had:?}");
}

/// Cells asked for down to the smallest a player has come as a world whose map says of each whether anything smaller lies in it,
/// here or not: that is what they may count on. Red with what is in the file and too far off left out of that.
#[test]
fn cells_come_from_the_file_with_a_map_that_is_right() {
    let mut d = Domain::new();
    for slot in 0..SLOTS {
        d.make(slot);
    }
    d.save(true);
    let mut dice = Dice(3);
    let mut met = [0; 3];
    for round in 0..60 {
        if round % 4 == 0 {
            let any: Vec<u128> = d.boxes.iter().map(|b| b.0).collect();
            d.move_box(dice.one(&any).expect("one"), dice.below(SLOTS as usize) as u128, dice.below(90) as f64 / 10.0);
            d.pass(1);
            d.save(true);
        }
        let middle = at(dice.below(SLOTS as usize) as u128, 0.0).at_pos();
        let floor = SITE - 1 - dice.below(3) as i32;
        let holds = |c: &CellKey| {
            let m = middle.cell(c.level).expect("in range");
            c.level >= floor && (0..3).all(|a| (c.c[a] - m.c[a]).abs() <= 1)
        };
        let asks = [(middle.cell(SITE + 1 + dice.below(4) as i32).expect("in range"), true)];
        let part = d.by_place().near_in(&asks, &holds).expect("cells");
        let mine = self::part(&d.w, &[0].into());
        let place = part.as_world_in(&mine, &asks, &holds).expect("it fits");
        let (all, came) = (Places::new(&d.w), Places::new(&place.world));
        let cells = |p: &Places, w: &World| -> Vec<(ObjectId, CellKey)> {
            w.store().objects().filter_map(|x| Some((x, p.cell(x)?))).collect()
        };
        let (all, came) = (cells(&all, &d.w), cells(&came, &place.world));
        let lies_in = |c: &CellKey, outer: &CellKey| {
            let up = outer.level - c.level;
            up > 0 && (0..3).all(|a| c.c[a] >> up == outer.c[a])
        };
        for (c, known) in &place.cells {
            let of = |of: &[(ObjectId, CellKey)]| -> Vec<ObjectId> {
                of.iter().filter(|x| x.1 == *c).map(|x| x.0).collect()
            };
            assert_eq!(of(&came), of(&all), "round {round}: {c:?}");
            let smaller = all.iter().any(|x| lies_in(&x.1, c));
            assert!(!(known.within && smaller), "round {round}: {c:?} isn't all");
            met[usize::from(smaller)] += 1;
            met[2] += u32::from(smaller && !came.iter().any(|x| lies_in(&x.1, c)));
        }
    }
    assert!(met.iter().all(|n| *n > 10), "{met:?}");
}

/// A link to what isn't here stays, to something the file knows and to something it doesn't. One to a removed thing is empty.
#[test]
fn a_link_out_of_the_part_stays() {
    let mut d = Domain::new();
    d.here = [0, 1].into();
    d.save(true);
    d.make(9);
    let new = d.made;
    d.link(1, 20);
    d.link(2, new);
    d.save(true);
    let to = |d: &Domain, of: u128| {
        let (c, _) = read(&d.file).unwrap().state.part_content();
        let i = c.ids.iter().position(|x| *x == oid(of)).expect("it's in the file");
        let r = c.items[i].rows.iter().find(|r| r.0 == <Renderer as pe_sim::Component>::ID).expect("drawn");
        let r: Renderer = bytemuck::pod_read_unaligned(&r.1);
        r.material.some().map(|m| c.ids.get((m.to_u128() as usize).wrapping_sub(1)).copied().unwrap_or(m))
    };
    assert_eq!((to(&d, 1), to(&d, 2)), (Some(oid(20)), Some(oid(new))));
    // The box it leads to comes, and goes for good.
    d.here = [0, 1, 9].into();
    d.save(true);
    assert_eq!(to(&d, 2), Some(oid(new)));
    d.delete(new);
    d.save(true);
    assert_eq!((to(&d, 1), to(&d, 2)), (Some(oid(20)), None));
}

/// The disk is full for half an hour. A box is removed meanwhile, and nothing in the world says so any more by the time it can be
/// saved again; one that was removed and brought back is there. Red without [`Tracker::look`].
#[test]
fn a_removal_isnt_forgotten_while_the_disk_is_full() {
    let mut d = Domain::new();
    d.here = [0, 1, 2].into();
    d.save(true);
    d.delete(2);
    d.delete(3);
    d.pass(30);
    assert!(!d.save(false));
    d.edit(Op::Undelete { id: oid(3) });
    d.boxes.push((3, 2));
    for seconds in [30, 30, 30, 30, 30 * 60] {
        d.pass(seconds);
        d.save(false);
    }
    assert!(d.w.find(oid(2)) == pe_world::here::Found::Never, "its mark and its trace are gone");
    d.save(true);
    let ids = d.saved().ids;
    assert!(!ids.contains(&oid(2)) && ids.contains(&oid(3)));
    assert_eq!(ids.len(), SLOTS as usize - 1);
}

/// Cells may go once the file has what is in them.
#[test]
fn a_cell_may_go_once_it_is_on_the_disk() {
    let mut d = Domain::new();
    d.here = [0, 1, 2].into();
    d.save(true);
    let has = |d: &Domain, slot: u128| {
        let snap = part(&d.w, &d.here).snapshot(Frame(d.frame));
        d.t.has_all_in(&snap, &[(site_of(slot), true)])
    };
    assert!([0, 1, 2].iter().all(|s| has(&d, *s)));
    d.move_box(1, 0, 3.0);
    d.delete(3);
    assert_eq!([0, 1, 2].map(|s| has(&d, s)), [false, true, false]);
    d.save(true);
    assert_eq!([0, 1, 2].map(|s| has(&d, s)), [true; 3]);
}

/// What is only a guess is saved all the same, and marked as one: a crash while somebody is silent costs no more than any other.
/// The mark goes once it is sure, stays while its thing isn't here, and goes with the thing.
#[test]
fn a_guess_is_saved_as_one() {
    let mut d = Domain::new();
    d.here = [0, 1, 2].into();
    d.save(true);
    let clean = d.w.clone();
    let since = d.frame;
    let things = [(oid(2), Frame(d.frame)), (oid(3), Frame(d.frame))].into();
    // A part takes along what is a guess of the cells in which its things lie.
    let cell = d.w.places().cell(oid(2)).expect("a place");
    let open = Open { things, cells: [(cell, Frame(d.frame))].into(), ..Open::default() };
    d.w.open_too(&open);
    d.pass(120);
    d.move_box(2, 1, 2.5);
    d.save(true);
    // What was saved since the table would come with any place.
    d.table();
    let of = |d: &Domain, slot: u128| {
        let u = d.by_place().near(&[site_of(slot)]).expect("a place").state.unsure;
        (u.things.values().copied().collect::<Vec<_>>(), u.cells)
    };
    assert_eq!(of(&d, 1), (vec![since], [(cell, since)].into()));
    assert_eq!(of(&d, 2), (vec![since], [].into()));
    assert_eq!(of(&d, 5), (vec![], [].into()));
    let whole = read(&d.file).unwrap().state.unsure;
    assert_eq!((whole.things.len(), whole.cells.len()), (2, 1));

    // Slot 2 goes, still unsure. The rest is settled meanwhile.
    d.here = [0, 1].into();
    d.w.guesses_of(&clean);
    d.save(true);
    d.table();
    assert_eq!((of(&d, 1), of(&d, 2)), ((vec![], [].into()), (vec![since], [].into())));
    d.here = [2].into();
    d.w.open_too(&Open { things: [(oid(3), Frame(d.frame))].into(), ..Open::default() });
    d.delete(3);
    d.save(true);
    assert_eq!(read(&d.file).unwrap().state.unsure, Default::default());
}

/// What somebody else has of places this machine isn't in.
impl Domain {
    fn age(&self) -> Age {
        Age { past: Past::new(), real: true, step: self.w.steps(), sure: true }
    }

    /// Writes what `w` has in `slots`, as old as `age` says. What stays where the file has it; `None` if nothing of it is newer.
    fn far(&mut self, w: &World, slots: &[u128], age: &Age) -> Option<BTreeSet<ObjectId>> {
        let given = part(w, &slots.iter().copied().collect());
        let told: Vec<Told> =
            slots.iter().map(|&s| Told { cell: site_of(s), within: true, age: age.clone() }).collect();
        self.far_told(&given, &told)
    }

    fn far_told(&mut self, given: &World, told: &[Told]) -> Option<BTreeSet<ObjectId>> {
        if !self.by_place().is_tabled() {
            self.table();
        }
        let mut f = ByPlace::open(&self.file, self.file.len() as u64).expect("a table");
        let far = self.t.far(&mut f, given, &[], told).expect("it can be written")?;
        let from = self.file.len() as u64;
        let b = encode(&mut self.at, &far.next.change, far.next.next, 0, false);
        self.file.extend(&b);
        self.contents.far_saved(&far);
        self.contents.saved(&b, from).expect("a save");
        let out = far.kept_out.clone();
        self.t.far_saved(far);
        assert!(self.contents.due(), "where it lies, only a table says");
        self.table();
        Some(out)
    }

    /// The slot in which the file has box `n`, by its table; it is in no more than one, and the whole file says the same of it.
    fn slot_of(&self, n: u128) -> Option<u128> {
        let cell = self.by_place().cell_of(oid(n)).expect("a table")?;
        let in_file = read(&self.file).unwrap().state.objects.values().filter(|e| e.id == oid(n)).count();
        assert_eq!(in_file, 1);
        (0..SLOTS).find(|s| site_of(*s) == CellKey { level: SITE, c: cell.c.map(|v| v >> (SITE - cell.level)) })
    }
}

/// A domain of which this machine has slot 3 alone, saved.
fn from_afar() -> Domain {
    let mut d = Domain::new();
    d.here = [3].into();
    d.pass(5);
    d.save(true);
    d
}

/// Somebody builds, moves and deletes far away. The file has it, and the world here knows nothing of it. Told once more, nothing is
/// written.
#[test]
fn a_far_place_is_saved_without_being_here() {
    let mut d = from_afar();
    d.make(7);
    d.move_box(8, 7, 4.5);
    d.delete(10);
    d.link(9, 11);
    d.pass(5);
    let (w, age) = (d.w.clone(), d.age());
    assert_eq!(d.far(&w, &[7, 8, 9], &age), Some(BTreeSet::new()));
    d.check("all that changed was told");
    d.check_places(0..SLOTS, "all that changed was told");
    let len = d.file.len();
    assert_eq!((d.far(&w, &[7, 8, 9], &age), d.file.len()), (None, len));
    // It goes there itself, and saves what it changes under the numbers the file has by now.
    d.here = [3, 7].into();
    d.move_box(8, 3, 1.0);
    d.make(7);
    d.pass(5);
    d.save(true);
    d.here = (0..SLOTS - 1).collect();
    d.save(true);
    d.check("here again");
    d.check_places(0..SLOTS, "here again");
}

/// Somebody draws a box far away with a mesh whose bytes aren't here when the place is written, so the file doesn't have the place as it is.
/// Once they are here, the same state of it goes in again with them; and if nobody gives it again, the next save has them. Red with the
/// place counted as stored without them, with the same state taken for nothing new, and with what is missing forgotten.
#[test]
fn a_file_that_comes_after_its_far_place_is_saved() {
    for again in [true, false] {
        let mut d = from_afar();
        let bytes = [7u8; 1_000];
        let mesh = pe_world::BlobRef::of(&bytes);
        d.w.insert(oid(8), Renderer { mesh, ..drawn() }).expect("drawn");
        d.pass(5);
        let cell = d.w.places().cell(oid(8)).expect("a place");
        let is = CellIs { cell, hash: d.w.hash_of_each(&[cell].into())[&cell], sure: true };
        let differs = |d: &Domain| d.by_place().differs(&[is]).expect("a table")[0];
        let (given, told) = (part(&d.w, &(6..10).collect()), [Told { cell, within: false, age: d.age() }]);
        let has = |d: &Domain| read(&d.file).unwrap().state.blobs.contains_key(&mesh.hash);
        assert_eq!(d.far_told(&given, &told), Some(BTreeSet::new()));
        assert!(!has(&d) && differs(&d), "it isn't stored without its mesh");
        d.w.blobs().put(&bytes);
        if !again {
            d.save(true);
            assert!(has(&d), "nobody gave the place again");
            d.table();
        }
        assert_eq!(d.far_told(&given, &told), Some(BTreeSet::new()));
        assert!(has(&d) && !differs(&d), "saved first: {}", !again);
        assert_eq!(d.far_told(&given, &told), None, "and no more");
        d.check_places(0..SLOTS, "with its mesh");
    }
}

/// Somebody moves a box far away that is in a group, and the group itself lies where this machine's player is. There are templates too, which
/// every machine has. The box is written, and nothing that was seen there counts as kept out. Red with whatever this machine has too keeping
/// out all below the same root, and with a template counted: then nothing in a domain with templates ever counts as stored. A template that the
/// domain has deleted since stays deleted (@chunks-reviewer), and a material that is new to this machine goes along with the box that has it. Red
/// with whatever lies in no cell written, and with none of it.
#[test]
fn a_box_in_a_group_is_saved_wherever_the_group_lies() {
    let mut d = Domain::new();
    let (group, boxed, templates, template) = (oid(201), oid(202), oid(203), oid(204));
    let made = |w: &mut World, x, under, t| {
        w.create(x, under, MemberKey::LOGIC, GENESIS).expect("made");
        w.insert(x, t).expect("placed");
        w.insert(x, SMALL).expect("a size");
    };
    made(&mut d.w, group, None, at(3, 0.0));
    made(&mut d.w, boxed, Some(group), Transform::local([200.0, 0.0, 0.0]));
    d.w.insert(boxed, drawn()).expect("drawn");
    made(&mut d.w, templates, None, at(0, 0.0));
    let name = pe_world::templates::FOLDER.as_bytes();
    d.w.blobs().put(name);
    d.w.insert(templates, Name { text: pe_world::BlobRef::of(name) }).expect("named");
    made(&mut d.w, template, Some(templates), Transform::local([1.0, 0.0, 0.0]));
    d.w.insert(template, drawn()).expect("drawn");
    let places = Places::new(&d.w);
    assert_eq!((site(&places, group), site(&places, boxed)), (Some(site_of(3)), Some(site_of(8))));
    assert_eq!((places.cell(template), d.w.unit_of(boxed)), (None, boxed));
    d.save(true);
    d.here = [3].into();
    d.pass(5);
    d.save(true);

    d.edit(Op::SetRow { id: Target::Existing(boxed), row: row(Transform::local([200.0, 0.0, 4.0])) });
    d.pass(5);
    let (w, age) = (d.w.clone(), d.age());
    assert_eq!(d.far(&w, &[8], &age), Some(BTreeSet::new()));
    let saved = d.saved();
    let i = saved.ids.iter().position(|x| *x == boxed).expect("in the file");
    let t = &saved.items[i].rows.iter().find(|r| r.0 == ComponentId::TRANSFORM).expect("a place").1;
    assert_eq!(bytemuck::pod_read_unaligned::<Transform>(t).pos[2], 4.0);
    let all: BTreeSet<ObjectId> = saved.ids.iter().copied().collect();
    assert_eq!((all.len(), all), (saved.ids.len(), d.w.store().objects().collect()));

    // Whoever is there gave the box a material that lies nowhere, of which this machine hasn't heard yet. And they haven't heard yet that the
    // template is deleted.
    d.pass(5);
    let (mut w, age) = (d.w.clone(), d.age());
    let material = oid(205);
    w.create(material, None, MemberKey::LOGIC, GENESIS).expect("made");
    w.insert(material, Material::default()).expect("a material");
    w.insert(material, SMALL).expect("a size");
    w.insert(boxed, Renderer { material, ..drawn() }).expect("drawn with it");
    assert_eq!(Places::new(&w).cell(material), None);
    d.edit(Op::Delete { id: Target::Existing(template) });
    d.pass(5);
    d.save(true);
    assert_eq!(d.far(&w, &[8], &age), Some(BTreeSet::new()));
    let saved = d.saved();
    assert!(!saved.ids.contains(&template), "it stays deleted");
    let at = |x| saved.ids.iter().position(|y| *y == x).expect("in the file");
    let r = &saved.items[at(boxed)].rows.iter().find(|r| r.0 == <Renderer as Component>::ID).expect("drawn").1;
    let linked = bytemuck::pod_read_unaligned::<Renderer>(r).material;
    assert_eq!(linked.to_u128(), at(material) as u128 + 1, "the box has its material");
}

/// The machine still has slots 7 to 11 as they were before somebody else built, moved and deleted there. What that one has is in the file, and
/// stays: whether it is written before the machine's own save or after it, and also when the machine goes there and saves again. A save that was
/// begun before counts as old there too. Red with what is here taken for right, and with the machine's own copy left in its saves.
#[test]
fn an_old_copy_never_goes_over_a_newer_one() {
    for (far_first, noted) in [(true, false), (true, true), (false, true)] {
        let what = format!("far first: {far_first}, noted: {noted}");
        let mut d = Domain::new();
        d.here = (0..SLOTS - 1).collect();
        d.save(true);
        d.pass(5);
        d.save(true);
        let own = part(&d.w, &d.here);
        let before = own.steps();
        d.pass(5);
        d.make(7);
        d.move_box(8, 7, 4.5);
        d.delete(10);
        d.move_box(11, 9, 3.0);
        d.pass(5);
        let (places, had) = (d.w.places(), own.places());
        let ids = own.store().objects().chain(d.w.store().objects());
        let cells: BTreeSet<CellKey> = ids.flat_map(|x| [places.cell(x), had.cell(x)]).flatten().collect();
        let cells: BTreeSet<CellKey> = cells.into_iter().filter(|c| (7..12).any(|s| lies_in(c, &site_of(s)))).collect();
        let far = |d: &mut Domain| {
            let given = part(&d.w, &(7..12).collect());
            let age = d.age();
            let told: Vec<Told> = cells.iter().map(|&cell| Told { cell, within: false, age: age.clone() }).collect();
            d.t.take_out(&cells).expect("taken out");
            assert_eq!(d.far_told(&given, &told), Some(BTreeSet::new()), "{what}");
        };
        let saves = |d: &mut Domain| {
            // It has gone on meanwhile, and nothing happened that it knows of.
            let mut own = own.clone();
            own.set_frame(Frame(d.frame));
            let snap = own.snapshot(Frame(d.frame)).without(&cells).expect("a part");
            d.save_of(&own, snap, true);
        };
        if noted {
            let since = |c: &CellKey| Note::new(*c, Until::Step(before), false);
            cells.iter().map(since).for_each(|n| d.t.note(n));
        }
        if far_first {
            far(&mut d);
            saves(&mut d);
        } else {
            saves(&mut d);
            far(&mut d);
        }
        d.table();
        d.check(&what);
        saves(&mut d);
        d.check(&what);
        // It goes there, and has all as it is.
        d.move_box(12, 11, 2.0);
        d.pass(5);
        d.save(true);
        d.table();
        d.check(&what);
        d.check_places(0..SLOTS, &what);
    }
}

/// Somebody names a cell of the largest levels among those they have newer. Everybody always has it, so it stays as it is here, in the state that
/// was saved last and in the next one, and the others go as ever. Red with it taken out: the thread that reads a home and writes others' places
/// ended there, and from then on nothing was read or written of what is far away (case 26).
#[test]
fn a_cell_that_everybody_always_has_is_never_taken_out() {
    let mut d = from_afar();
    let big = oid(300);
    d.w.create(big, None, d.key(), GENESIS).expect("made");
    d.w.insert(big, at(12, 0.0)).expect("placed");
    d.w.insert(big, Material::default()).expect("a material");
    d.w.insert(big, drawn()).expect("drawn");
    d.w.insert(big, SimSize { metres: 100.0 }).expect("a size");
    let own = |d: &Domain| {
        let mut p = part(&d.w, &d.here);
        p.put_in(&d.w, &[big].into()).expect("the same registry");
        p
    };
    d.pass(5);
    let p = own(&d);
    d.save_of(&p, p.snapshot(Frame(d.frame)), true);
    let large = d.w.places().cell(big).expect("a place");
    assert!(large.level >= ALL_FROM, "{large:?}");

    let mut cells: BTreeSet<CellKey> = [large].into();
    cells.extend(d.w.places().cell(oid(8)));
    d.move_box(8, 7, 4.5);
    d.pass(5);
    cells.extend(d.w.places().cell(oid(8)));
    d.t.take_out(&cells).expect("taken out");
    let told: Vec<Told> = cells.iter().map(|&cell| Told { cell, within: false, age: d.age() }).collect();
    let given = part(&d.w, &[7].into());
    assert_eq!(d.far_told(&given, &told), Some(BTreeSet::new()));
    let p = own(&d);
    let snap = p.snapshot(Frame(d.frame)).without(&cells).expect("a part");
    assert!(snap.has_cell(&large) && snap.store().exists(big));
    // Nor is anybody asked for it: it is here, though nothing says since when.
    assert!(snap.holds_cell(&large) && snap.cell_since(&large).is_none());
    d.save_of(&p, snap, true);
    d.check("the large one is as it was, and box 8 where it went");
}

/// Whoever stores is told a cell's hash and fetches the cell only if the file has it otherwise: not once it is written as it was told, again
/// once it has changed or is empty, and when a guess has settled with what was guessed. What the file has in a place is found though
/// nobody named it. Red with the hash alone, with an empty cell taken for one that couldn't be stored, and with the guess left out.
#[test]
fn the_file_knows_which_far_cells_it_has_as_they_are() {
    let mut d = from_afar();
    d.pass(5);
    // Box n was made in slot n - 1.
    let cell_of = |d: &Domain, n: u128| d.w.places().cell(oid(n)).expect("a place");
    let is = |d: &Domain, cell: CellKey, sure| CellIs {
        cell,
        hash: d.w.hash_of_each(&[cell].into()).get(&cell).copied().unwrap_or(Hash::ZERO),
        sure,
    };
    let differs = |d: &Domain, all: &[CellIs]| d.by_place().differs(all).expect("a table");
    let far = |d: &mut Domain, cells: &[CellKey], sure| {
        let given = part(&d.w, &(6..10).collect());
        let age = Age { sure, ..d.age() };
        let told: Vec<Told> = cells.iter().map(|&cell| Told { cell, within: false, age: age.clone() }).collect();
        d.far_told(&given, &told)
    };
    let (a, b) = (cell_of(&d, 8), cell_of(&d, 9));
    let both = [is(&d, a, true), is(&d, b, true)];
    assert_eq!(differs(&d, &both), [true, true], "nothing was noted of them");
    assert_eq!(far(&mut d, &[a, b], true), Some(BTreeSet::new()));
    assert_eq!(differs(&d, &both), [false, false]);
    d.move_box(8, 7, 4.5);
    d.pass(5);
    let c = cell_of(&d, 8);
    assert_ne!(a, c);
    let now = [is(&d, a, true), is(&d, b, true), is(&d, c, true)];
    assert_eq!(now[0].hash, Hash::ZERO);
    assert_eq!(differs(&d, &now), [true, false, true]);
    let held = |d: &Domain| d.by_place().held_in(&|x| [a, b, c].iter().any(|y| lies_in(y, x))).expect("a table");
    assert_eq!(held(&d), [a, b].iter().copied().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>());
    far(&mut d, &[a, c], false).expect("written");
    let guess = now.map(|c| CellIs { sure: false, ..c });
    assert_eq!((differs(&d, &guess), differs(&d, &now)), (vec![false, true, false], vec![true, false, true]));
    d.pass(1);
    far(&mut d, &[a, c], true).expect("it has settled");
    assert_eq!(differs(&d, &now), [false; 3]);
    assert_eq!(held(&d), [b, c].iter().copied().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>());
    d.check("all that changed was told");
}

/// (@design-reviewer) A crate lies in slot 9, where nothing happens. Somebody alone in slot 12 says that they have it. It stays where it is,
/// until a state of slot 9 is without it. Red if it goes where it was seen last.
#[test]
fn a_thing_leaves_a_place_only_by_that_place_s_state() {
    let mut d = from_afar();
    let honest = d.w.clone();
    d.move_box(10, 12, 0.0);
    d.pass(5);
    let (lie, age) = (d.w.clone(), d.age());
    assert_eq!(d.far(&lie, &[12], &age), Some([oid(10)].into()));
    assert_eq!(d.slot_of(10), Some(9));
    // Those in slot 9 have it.
    assert_eq!(d.far(&honest, &[9], &age), Some(BTreeSet::new()));
    assert_eq!(d.slot_of(10), Some(9));

    // It really went: slot 9 is without it first, and then it is where it was seen.
    let age = Age { step: age.step + 60, ..age };
    assert_eq!(d.far(&lie, &[9], &age), Some(BTreeSet::new()));
    assert_eq!(d.slot_of(10), Some(9), "nobody has said yet where it is");
    let absent = read(&d.file).unwrap().state.unsure.absent;
    assert_eq!(absent.values().copied().collect::<Vec<_>>(), [age.step]);
    assert_eq!(d.far(&lie, &[12], &age), Some(BTreeSet::new()));
    assert_eq!((d.slot_of(10), read(&d.file).unwrap().state.unsure), (Some(12), Default::default()));
    d.check("it went");
}

/// This machine's player pushes crate 10 out of slot 9, to where they aren't, and the place it left is saved without it. The file has it in
/// slot 9 until somebody tells of slot 12, by a state from before that save. They needn't tell of slot 9 again, though the player has let go of
/// that by then, and the session is over. If the crate comes back instead, or slot 9 was only a guess, nothing says that it went. Red without the
/// mark: it stayed in slot 9 for good, and the one in slot 12 wasn't taken in.
#[test]
fn what_went_out_of_a_place_here_goes_over_to_where_somebody_has_it() {
    let absent = |d: &Domain| read(&d.file).unwrap().state.unsure.absent.into_values().collect::<Vec<_>>();
    let start = |guess: bool| {
        let mut d = Domain::new();
        d.here = [9].into();
        d.pass(5);
        // Nobody is in slot 12 so far.
        d.t.note(Note::new(site_of(12), Until::Step(d.w.steps()), true));
        d.save(true);
        let since = d.w.steps() + 1;
        let cell = d.w.places().cell(oid(10)).expect("a place");
        d.move_box(10, 12, 0.0);
        d.pass(5);
        let there = (d.w.clone(), d.age());
        d.pass(5);
        let mut own = part(&d.w, &d.here);
        if guess {
            own.open_too(&Open { cells: [(cell, Frame(d.frame))].into(), ..Open::default() });
        }
        d.save_of(&own, own.snapshot(Frame(d.frame)), true);
        d.table();
        assert_eq!(d.slot_of(10), Some(9), "nobody has said yet where it is");
        (d, there, since)
    };

    let (mut d, (w, age), since) = start(false);
    assert_eq!(absent(&d), [since]);
    // Said once.
    d.pass(5);
    d.save(true);
    d.here = [3].into();
    d.pass(5);
    d.save(true);
    assert_eq!((absent(&d), d.slot_of(10)), (vec![since], Some(9)));
    assert_eq!(d.far(&w, &[12], &age), Some(BTreeSet::new()));
    assert_eq!((absent(&d), d.slot_of(10)), (vec![], Some(12)));
    d.check("it went over");

    let (mut d, ..) = start(false);
    d.move_box(10, 9, 1.0);
    d.pass(5);
    d.save(true);
    d.table();
    assert_eq!((absent(&d), d.slot_of(10)), (vec![], Some(9)));
    d.check("it came back");

    let (mut d, (w, age), since) = start(true);
    assert!(absent(&d).is_empty(), "slot 9 was a guess");
    d.pass(5);
    d.save(true);
    assert_eq!(absent(&d), [since], "and is sure now");
    d.here = [3].into();
    d.pass(5);
    d.save(true);
    assert_eq!(d.far(&w, &[12], &age), Some(BTreeSet::new()));
    d.check("it went over, as soon as it was sure");
}

/// The same with both places told at once: it goes over in one save.
#[test]
fn a_thing_goes_over_if_both_places_are_told() {
    let mut d = from_afar();
    d.move_box(10, 12, 0.0);
    d.pass(5);
    let (w, age) = (d.w.clone(), d.age());
    assert_eq!(d.far(&w, &[9, 12], &age), Some(BTreeSet::new()));
    assert_eq!(d.slot_of(10), Some(12));
    d.check("both");
}

/// Somebody says that a crate from elsewhere came to them and was deleted there. It stays, until its own place is without it. Red with
/// every mark believed.
#[test]
fn a_mark_counts_only_where_the_thing_was() {
    let mut d = from_afar();
    let honest = d.w.clone();
    d.move_box(10, 12, 0.0);
    d.pass(1);
    d.delete(10);
    d.pass(1);
    let (lie, age) = (d.w.clone(), d.age());
    assert_eq!(d.far(&lie, &[12], &age), Some([oid(10)].into()));
    assert_eq!(d.slot_of(10), Some(9));
    assert_eq!(d.far(&honest, &[9], &age), Some(BTreeSet::new()));
    assert_eq!(d.slot_of(10), Some(9));
    // A guess that it isn't there proves nothing either.
    let guess = Age { step: age.step + 30, sure: false, ..age.clone() };
    assert_eq!(d.far(&lie, &[9], &guess), Some(BTreeSet::new()));
    assert!(read(&d.file).unwrap().state.unsure.absent.is_empty());
    let age = Age { step: age.step + 60, ..age };
    d.far(&lie, &[9], &age);
    assert_eq!(d.slot_of(10), Some(9), "missing isn't gone");
    d.far(&lie, &[12], &age);
    assert_eq!(d.by_place().find(oid(10)).unwrap(), Some(None));
    d.check("it is gone");
}

/// Something with parts was deleted far away, longer than 90 s ago: by then only the topmost one has a mark. Its parts go from the file with it, whether the place is told of as somebody
/// has it, or came into the world here first. Red with only those counted as gone that have a mark: the parts stay in the file and are things by themselves the next time it is opened.
#[test]
fn what_hung_on_something_deleted_long_ago_goes_from_the_file_too() {
    for came_in in [false, true] {
        let mut d = Domain::new();
        let key = d.key();
        for (n, parent) in [(700, 10), (701, 700)] {
            d.w.create(oid(n), Some(oid(parent)), key, GENESIS).expect("made");
            d.w.insert(oid(n), Transform::local([0.1, 0.0, 0.0])).expect("placed");
            d.w.insert(oid(n), Material::default()).expect("a material");
            d.w.insert(oid(n), drawn()).expect("drawn");
            d.w.insert(oid(n), SMALL).expect("a size");
        }
        d.pass(1);
        d.save(true);
        d.here = if came_in { [3, 9].into() } else { [3].into() };
        d.pass(5);
        d.save(true);
        let mut here = part(&d.w, &d.here);
        d.delete(10);
        d.pass(100);
        assert!(matches!(d.w.find(oid(10)), Found::Gone { .. }) && !matches!(d.w.find(oid(701)), Found::Gone { .. }));
        if came_in {
            let mut ids: BTreeSet<ObjectId> = [oid(10)].into();
            let below = here.below_gone(&d.w, &ids);
            ids.extend(below.keys());
            here.put_in(&d.w, &ids).expect("put in");
            here.went_along(&below, &d.w);
            here.set_frame(Frame(d.frame));
            let snap = here.snapshot(Frame(d.frame));
            assert!(d.save_of(&here, snap, true));
        } else {
            let (w, age) = (d.w.clone(), d.age());
            assert_eq!(d.far(&w, &[9], &age), Some(BTreeSet::new()));
        }
        let left: Vec<ObjectId> = read(&d.file).unwrap().state.objects.values().map(|e| e.id).collect();
        assert!([10, 700, 701].iter().all(|n| !left.contains(&oid(*n))), "came in {came_in}: {left:?}");
        d.check("all of it is gone");
    }
}

/// An older state that comes late changes nothing, and neither does one that began without the real one, however long it went on. One
/// that contains a return counts though its step is lower. Of two that each lack a return of the other's, neither is written.
#[test]
fn an_older_state_never_takes_a_newer_one_s_place() {
    let mut d = from_afar();
    let back = |n: u8| (MemberKey([n; 32]), 7);
    let state = |d: &mut Domain, z: f64| {
        d.move_box(10, 9, z);
        d.pass(5);
        d.w.clone()
    };
    let z = |d: &Domain| {
        let part = d.by_place().near(&[site_of(9)]).unwrap();
        let e = part.state.objects.values().find(|e| e.id == oid(10)).expect("the box");
        let row = e.rows.iter().find(|r| r.0 == ComponentId::TRANSFORM).expect("a place");
        bytemuck::pod_read_unaligned::<Transform>(&row.1).pos[2] - 5.0
    };
    let worlds = [1.0, 2.0, 3.0, 4.0, 5.0].map(|z| state(&mut d, z));
    let first = d.age();
    let later = |by: u64| Age { step: first.step + by, ..first.clone() };
    assert!(d.far(&worlds[0], &[9], &first).is_some());
    assert_eq!((d.far(&worlds[1], &[9], &Age { step: first.step - 10, ..first.clone() }), z(&d)), (None, 1.0));
    assert_eq!((d.far(&worlds[1], &[9], &Age { real: false, ..later(900) }), z(&d)), (None, 1.0));
    let one = Age { past: [back(1)].into(), step: first.step - 20, ..first.clone() };
    assert!(d.far(&worlds[2], &[9], &one).is_some());
    assert_eq!(z(&d), 3.0);
    assert_eq!((d.far(&worlds[3], &[9], &later(900)), z(&d)), (None, 3.0), "it lacks the return");
    let other = Age { past: [back(2)].into(), ..later(900) };
    assert_eq!((d.far(&worlds[3], &[9], &other), z(&d)), (None, 3.0), "each lacks one");
    let both = Age { past: [back(1), back(2)].into(), step: first.step - 30, ..first.clone() };
    assert!(d.far(&worlds[4], &[9], &both).is_some());
    assert_eq!(z(&d), 5.0);
    let pasts = d.by_place().wide().unwrap().expect("said").pasts;
    assert_eq!(pasts, [one.past, both.past]);
}

/// Whatever is built, moved, linked and deleted, each place told now and then and some of it late: nothing is in the file twice, and
/// once every place was told of twice, it has exactly what there is.
#[test]
fn far_places_come_together() {
    for seed in 0..8 {
        let (mut d, mut dice) = (from_afar(), Dice(seed));
        let mut late: Vec<(World, Vec<u128>, Age)> = Vec::new();
        for round in 0..60 {
            for _ in 0..dice.below(5) {
                let any: Vec<u128> = d.boxes.iter().map(|b| b.0).collect();
                let (n, slot) = (dice.one(&any).expect("one"), dice.below(SLOTS as usize) as u128);
                match dice.below(6) {
                    0 if d.boxes.len() > 12 => d.delete(n),
                    1 => d.link(n, dice.one(&any).expect("one")),
                    2 => d.make(slot),
                    _ => d.move_box(n, slot, dice.below(90) as f64 / 10.0),
                }
            }
            d.pass(1 + dice.below(8) as u64);
            d.save(true);
            let slots: Vec<u128> = (0..SLOTS).filter(|s| *s != 3 && dice.below(4) == 0).collect();
            let told = (d.w.clone(), slots, d.age());
            if dice.below(4) == 0 {
                late.push(told);
            } else {
                d.far(&told.0, &told.1, &told.2);
            }
            if dice.below(5) == 0
                && let Some((w, slots, age)) = late.pop()
            {
                d.far(&w, &slots, &age);
            }
            let ids = d.saved().ids;
            assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), ids.len(), "seed {seed}, round {round}");
        }
        let all: Vec<u128> = (0..SLOTS).filter(|s| *s != 3).collect();
        for _ in 0..2 {
            d.pass(1);
            d.save(true);
            let (w, age) = (d.w.clone(), d.age());
            d.far(&w, &all, &age);
        }
        // What was deleted so long ago that no mark is left is noted as nowhere to be found.
        let state = read(&d.file).unwrap().state;
        let lost: BTreeSet<ObjectId> = state.unsure.absent.keys().map(|n| state.objects[n].id).collect();
        let there: BTreeSet<ObjectId> = state.objects.values().map(|e| e.id).collect();
        let now: BTreeSet<ObjectId> = d.w.store().objects().collect();
        assert!(lost.is_disjoint(&now), "seed {seed}");
        assert_eq!(there.difference(&lost).copied().collect::<BTreeSet<_>>(), now, "seed {seed}");
        for b in &d.boxes {
            assert_eq!(d.slot_of(b.0), Some(b.1), "seed {seed}, box {}", b.0);
        }
    }
}
