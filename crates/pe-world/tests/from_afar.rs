//! Every player holds the whole domain (world-model.md 3.5c): an edit counts from any distance, everybody gets it, and what it moves,
//! copies or deletes takes along all that hangs below, wherever that lies. Only hands are bound to where their player is.

use bytes::Bytes;
use pe_core::{Frame, ObjectId, Offset, Pos};
use pe_seams::presence::ORDINARY;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome, Reason, SignedEntry};
use pe_sim::{Component as _, Transform};
use pe_world::components::{
    Active, Collider, Folder, Hand, OneThing, RigidBody, Separate, SimSize, body_kind, shape_kind,
};
use pe_world::edit::{Actor, Op, Row, Target, Transaction, copied_mark};
use pe_world::here::{CellState, Here, Known};
use pe_world::leans::Since;
use pe_world::script::LogicReport;
use pe_world::stage_part::{StagePart, Sure};
use pe_world::test_util::{give_range, stand_at};
use pe_world::{BlobStore, Draft, GENESIS, Input, World, perm};
use std::collections::BTreeSet;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn at(x: f64) -> Transform {
    Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, 5.0])).expect("in range"))
}

fn by(x: f64) -> Transform {
    Transform::local([x, 0.0, 0.0])
}

fn row<T: pe_sim::Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

const HOUSE: u128 = 10;
const SHELF: u128 = 11;
const BOX: u128 = 12;
const FAR_BOX: u128 = 13;
const LABEL: u128 = 14;
const GROUP: u128 = 20;
const HAND: u128 = 900;

/// A fixed house at 5 m with a shelf, a loose box on that, another one 300 m away that hangs on the house too, with a label on it; a
/// mere group, 40 m from there. Its members have a range of two cells of 32 m: the first stands at the house and the other one 1,000 m away.
fn domain(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    w.register_folders();
    let me = keys.key(0);
    let body = |kind| RigidBody { kind, ..RigidBody::default() };
    let solid = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
    for (id, parent, t) in [
        (HOUSE, None, at(5.0)),
        (SHELF, Some(HOUSE), by(1.0)),
        (BOX, Some(SHELF), by(0.5)),
        (FAR_BOX, Some(HOUSE), by(300.0)),
        (LABEL, Some(FAR_BOX), by(0.1)),
        (GROUP, None, at(45.0)),
        (HAND, None, at(5.4)),
        (HAND + 1, None, at(1_000.0)),
    ] {
        w.create(oid(id), parent.map(oid), me, GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
    }
    w.insert(oid(HOUSE), body(body_kind::STATIC)).expect("a body");
    for x in [HOUSE, SHELF, BOX, FAR_BOX, LABEL] {
        w.insert(oid(x), solid).expect("a shape");
    }
    for x in [BOX, FAR_BOX] {
        w.insert(oid(x), body(body_kind::DYNAMIC)).expect("a body");
    }
    for (k, owner) in [(0, me), (1, keys.key(1))] {
        w.set_member(owner, perm::EDITOR);
        w.insert(oid(HAND + k), Hand { owner, ..Hand::default() }).expect("a hand");
    }
    w.settle_apart_anew();
    w
}

fn with_range(mut w: World, keys: &TestKeys) -> World {
    give_range(&mut w);
    let place = |x: f64| at(x).root_pos().expect("a root");
    stand_at(&mut w, 2, &[(keys.key(0), place(5.0)), (keys.key(1), place(1_000.0))], Frame(1));
    w
}

/// The same as a machine has it in a game: all of it is here, and beside it a map that says what is right by now, which isn't everything.
fn with_map(w: &World) -> World {
    let mut here = Here::only_from(ORDINARY + 4);
    for c in w.store().objects().filter_map(|x| w.places().cell(x)) {
        here.set(c, Known { state: CellState::Whole { since: Frame(1) }, within: true });
    }
    let mut w = w.clone();
    w.set_here(here);
    w.hold_all(Frame(1));
    w
}

fn edit(b: &mut EntryBuilder, ops: Vec<Op>) -> SignedEntry {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    b.next(Class::Edit, Frame(1), Bytes::from(t.encode()))
}

fn set<T: pe_sim::Component>(x: u128, v: T) -> Op {
    Op::SetRow { id: Target::Existing(oid(x)), row: row(v) }
}

fn away(x: u128, parent: Target) -> Op {
    Op::Reparent { id: Target::Existing(oid(x)), parent, index: None, keep_world: true }
}

fn same(a: &World, b: &World) {
    let ids = |w: &World| w.store().objects().collect::<Vec<_>>();
    assert_eq!(ids(a), ids(b));
    // Without the traces of what was done, which only a domain with a range keeps.
    assert!(ids(a).into_iter().all(|x| a.object_record(x) == b.object_record(x)));
}

/// Somebody 1,000 m away moves, turns, scales, switches and regroups a house with loose boxes on it, one of them far from the house, makes
/// it something that moves, copies and deletes it: each comes out as in a domain that has no range, and nothing of it is a guess. Red with
/// [`pe_world::here::SOME_LACK_PARTS`], for each of the three it takes away: refused for what may be below, refused as too far, and
/// with the loose boxes left out of a copy and a delete. And red with a map taken for something missing: then there is no verdict.
#[test]
fn an_edit_from_afar_does_what_it_does_without_a_range() {
    let keys = TestKeys::new(1, 2);
    let free = domain(&keys);
    let ranged = with_range(free.clone(), &keys);
    let mapped = with_map(&ranged);
    let all = free.copied_with(oid(HOUSE), usize::MAX);
    assert_eq!(all, [HOUSE, SHELF, BOX, FAR_BOX, LABEL].map(oid), "with all below it");
    assert_eq!(ranged.copied_with(oid(HOUSE), usize::MAX), all);
    let copy = Op::Copy {
        source: Target::Existing(oid(HOUSE)),
        new: 0,
        parent: Target::Root,
        index: None,
        size: 5,
        of: copied_mark(&all),
    };
    let quarter = [0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2];
    for ops in [
        vec![set(HOUSE, at(2_000.0))],
        vec![set(HOUSE, at(5.0).with_rot(quarter))],
        vec![set(HOUSE, at(5.0).with_scale([0.5; 3]))],
        vec![set(HOUSE, Active { on: 0, ..Active::default() })],
        vec![set(HOUSE, RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() })],
        vec![set(HOUSE, Folder::default())],
        vec![set(SHELF, by(9.0))],
        vec![away(SHELF, Target::Root)],
        vec![away(HOUSE, Target::Existing(oid(GROUP)))],
        vec![set(GROUP, OneThing::default())],
        vec![set(HOUSE, Separate::default())],
        vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(at(3_000.0))] }],
        vec![copy.clone()],
        vec![copy, set(HOUSE, at(2_000.0))],
        vec![Op::Delete { id: Target::Existing(oid(HOUSE)) }],
        vec![Op::Delete { id: Target::Existing(oid(SHELF)) }],
    ] {
        for (who, ranged) in [(0, &ranged), (1, &ranged), (0, &mapped), (1, &mapped)] {
            let mut author = EntryBuilder::new(&keys, who);
            let e = edit(&mut author, ops.clone());
            let (mut a, mut b) = (free.clone(), ranged.clone());
            let (want, said) = (a.apply_edit(Frame(1), &e).0, b.apply_edit(Frame(1), &e).0);
            assert!(matches!(want, Outcome::Applied { .. }), "{ops:?}: {want:?}");
            assert_eq!(said, want, "{who}: {ops:?}");
            same(&a, &b);
            assert!(b.open().is_empty() && b.freed().is_empty(), "{ops:?}");
            // And back again.
            let Outcome::Applied { inverse: Some(undo), .. } = said else { continue };
            let e = author.next(Class::Edit, Frame(2), undo);
            let (want, said) = (a.apply_edit(Frame(2), &e).0, b.apply_edit(Frame(2), &e).0);
            assert!(matches!(want, Outcome::Applied { .. }) && said == want, "{ops:?}: {want:?}, {said:?}");
            same(&a, &b);
            assert!([HOUSE, SHELF, BOX, FAR_BOX, LABEL].iter().all(|x| b.store().exists(oid(*x))), "{ops:?}");
        }
    }
}

/// A guest has something at the house and builds 500 m and 3,000 m away from everybody, where nobody ever was. An admin clears it away: all of it is gone at once, in a
/// domain with a range as in one without, and nothing of it is a guess. What the guest builds out there afterwards stays. Red with what stands still left for whoever comes there: nobody would
/// ever take it away where nobody was before.
#[test]
fn a_clear_takes_what_lies_where_nobody_ever_was() {
    let keys = TestKeys::new(1, 3);
    let mut free = domain(&keys);
    free.set_member(keys.key(0), perm::EDITOR | perm::ADMIN);
    let ranged = with_range(free.clone(), &keys);
    let mapped = with_map(&ranged);
    let mut worlds = [free, ranged, mapped];
    // After there is a range, or they would count as being everywhere.
    worlds.iter_mut().for_each(|w| w.set_member(keys.key(2), perm::EDITOR));
    let (mut guest, mut admin) = (EntryBuilder::new(&keys, 2), EntryBuilder::new(&keys, 0));
    let mut makes = |worlds: &mut [World; 3], x: f64| -> ObjectId {
        let op = Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(at(x))] };
        let e = edit(&mut guest, vec![op]);
        let made = worlds.each_mut().map(|w| match w.apply_edit(Frame(1), &e).0 {
            Outcome::Applied { created, .. } => created[0],
            other => panic!("{other:?}"),
        });
        assert!(made.iter().all(|x| *x == made[0]));
        made[0]
    };
    let made = [6.0, 500.0, 3_000.0].map(|x| makes(&mut worlds, x));
    let far = worlds[1].places().cell(made[2]).expect("a cell");
    assert!(!worlds[1].time_runs(&worlds[1].presences(), &far), "it tests nothing: somebody is there");
    assert_eq!(worlds[1].cell_stands(&far), None, "it tests nothing: somebody was there");
    let clear = Input::Clear { maker: keys.key(2) };
    let clear = admin.next(Class::Input, Frame(1), Bytes::from(clear.encode()));
    for w in &mut worlds {
        assert!(matches!(w.apply_input(Frame(1), &clear).0, Outcome::Applied { .. }));
        assert!(made.iter().all(|x| !w.store().exists(*x)), "something is left");
        assert!(w.store().exists(oid(HOUSE)) && w.open().is_empty() && w.wants_newest().is_empty());
    }
    let later = makes(&mut worlds, 3_000.0);
    let [free, ranged, mapped] = &worlds;
    assert!(free.store().exists(later));
    same(free, ranged);
    same(free, mapped);
}

/// A script that asks for all that hangs on a house with loose boxes is told, though there is a map: nothing is missing. It is a guess if some of it is
/// old. Red with the map asked, and with what is old never asked for.
#[test]
fn a_script_knows_all_that_hangs_on_something() {
    let keys = TestKeys::new(1, 2);
    let w = with_map(&with_range(domain(&keys), &keys));
    assert!(w.has_everything() && !w.here().is_all() && w.may_have_more(oid(HOUSE)));
    let part = StagePart::of(&w).expect("it has a map");
    assert_eq!([HOUSE, SHELF, GROUP].map(|x| part.whole(oid(x), true)), [Sure::Yes; 3]);
    // Somebody else is at the box far away: whether it still hangs there they know.
    let mut w = w;
    w.set_others(Some(std::sync::Arc::new(At(&[FAR_BOX]))));
    let part = StagePart::of(&w).expect("it has a map");
    assert_eq!([HOUSE, SHELF, GROUP].map(|x| part.whole(oid(x), true)), [Sure::Guess, Sure::Yes, Sure::Yes]);
    assert_eq!([HOUSE, SHELF].map(|x| part.old_below(oid(x))), [vec![oid(FAR_BOX)], vec![]]);
    // Of two that are old both are asked for at once.
    w.set_others(Some(std::sync::Arc::new(At(&[BOX, FAR_BOX]))));
    let old: BTreeSet<ObjectId> = StagePart::of(&w).expect("it has a map").old_below(oid(HOUSE)).into_iter().collect();
    assert_eq!(old, [BOX, FAR_BOX].map(oid).into());
}

/// (Everybody holds the whole domain) Something far away that hangs on a house is old. A script or an edit deletes the house with it, or a script makes the house smaller.
/// What came of that is a guess for the place where the old thing lay before, and leans on that alone. It is wanted, though nothing lies there now. Red with the place looked
/// up afterwards: then the guess is one for good, and nobody asks.
#[test]
fn what_goes_with_a_house_is_wanted_from_where_it_was() {
    let keys = TestKeys::new(1, 2);
    let mut w = with_map(&with_range(domain(&keys), &keys));
    w.set_others(Some(std::sync::Arc::new(At(&[FAR_BOX]))));
    let lay = w.places().cell(oid(FAR_BOX)).expect("a place");
    let is_wanted = |w: &World| w.wants_newest().keys().eq([&lay]);

    let mut by_edit = w.clone();
    let gone = vec![Op::Delete { id: Target::Existing(oid(HOUSE)) }];
    let r = by_edit.apply_edit(Frame(1), &edit(&mut EntryBuilder::new(&keys, 0), gone)).0;
    assert!(matches!(r, Outcome::Applied { .. }) && !by_edit.store().exists(oid(FAR_BOX)), "{r:?}");
    assert!(is_wanted(&by_edit) && by_edit.leans(oid(HOUSE)).is_some(), "{:?}", by_edit.wants_newest());

    // The script stands on the group.
    let since = |x: u128| Since { things: [oid(x)].into(), ..Since::default() };
    let mut by_script = w.clone();
    by_script.logic_stage(|s, _, _, _, _| s.destroy(oid(HOUSE)).expect("it was there"));
    let report = LogicReport {
        removed: [LABEL, FAR_BOX, BOX, SHELF, HOUSE].map(oid).to_vec(),
        open: vec![oid(HOUSE), oid(GROUP)],
        open_by: [(oid(HOUSE), since(GROUP)), (oid(GROUP), since(FAR_BOX))].into(),
        wants: [(oid(GROUP), oid(FAR_BOX))].into(),
        ..LogicReport::default()
    };
    by_script.after_logic(Frame(2), &report);
    assert!(is_wanted(&by_script) && by_script.open().wants.is_empty(), "{:?}", by_script.wants_newest());
    assert!(by_script.leaning().eq([HOUSE, GROUP].map(oid)), "{:?}", by_script.open());

    let mut scaled = w.clone();
    scaled.logic_stage(|s, _, _, _, _| s.insert(oid(HOUSE), at(5.0).with_scale([0.5; 3])).expect("scaled"));
    let report = LogicReport { written: vec![(Transform::ID, oid(HOUSE))], ..LogicReport::default() };
    scaled.after_logic(Frame(2), &report);
    assert_ne!(scaled.places().cell(oid(FAR_BOX)), Some(lay), "it tests nothing");
    assert!(is_wanted(&scaled) && scaled.leans(oid(HOUSE)).is_some(), "{:?}", scaled.wants_newest());
    let open = scaled.open();
    assert!(open.things.keys().all(|x| scaled.leans(*x).is_some()), "{open:?}");
    assert!(open.cells.keys().all(|c| open.visited.contains(c)), "a cell is a guess by itself: {open:?}");
}

/// Others are at these, and what is here of them is old.
struct At(&'static [u128]);

impl pe_world::stage_part::Others for At {
    fn thing(&self, id: ObjectId) -> bool {
        self.0.iter().any(|x| id == oid(*x))
    }
    fn runs_elsewhere(&self, id: ObjectId) -> bool {
        self.thing(id)
    }
    fn followed_since(&self, id: ObjectId, _: Frame) -> bool {
        !self.thing(id)
    }
    fn place(&self, _: &pe_core::coords::CellKey) -> bool {
        false
    }
    fn around(&self, _: Pos, _: f32) -> bool {
        false
    }
}

/// What hangs on a house moves along with it however far away it is, and keeps its place in the house. Red as above.
#[test]
fn what_is_far_away_moves_along_with_what_it_hangs_on() {
    let keys = TestKeys::new(1, 2);
    let mut w = with_range(domain(&keys), &keys);
    let place = |w: &World, x: u128| w.store().world_transform(oid(x)).expect("a place").pos;
    let (was, cell) = (place(&w, LABEL), w.places().cell(oid(FAR_BOX)));
    let e = edit(&mut EntryBuilder::new(&keys, 1), vec![set(HOUSE, at(2_005.0))]);
    assert!(matches!(w.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
    assert_eq!((place(&w, LABEL) - was).0, [2_000.0, 0.0, 0.0]);
    assert_ne!(w.places().cell(oid(FAR_BOX)), cell, "it lies elsewhere now");
}

/// Everybody gets an edit, wherever it acts: it names no place. A hand goes only where its player is, and names the place it acts in. Red as above.
#[test]
fn an_edit_is_for_everybody_and_a_hand_for_whoever_is_there() {
    let keys = TestKeys::new(1, 2);
    let w = with_range(domain(&keys), &keys);
    let e = edit(&mut EntryBuilder::new(&keys, 0), vec![set(HOUSE, at(6.0))]);
    let e = &e.entry;
    let draft = Draft { author: e.author, line: e.line, chain: e.chain, seq: e.seq };
    assert_eq!(w.edit_acts_in(&draft, &e.payload), None);
    let grab = Input::Grab { object: oid(BOX), hand: None }.encode();
    let cells = w.acts_in(Class::Input, &grab).expect("it names one");
    assert_eq!(cells.into_iter().collect::<Vec<_>>(), [w.places().cell(oid(BOX)).expect("a place")]);
    for (who, near) in [(0, true), (1, false)] {
        let e = EntryBuilder::new(&keys, who).next(Class::Input, Frame(1), Bytes::from(grab.clone()));
        let said = w.clone().apply_input(Frame(1), &e).0;
        assert_eq!(matches!(said, Outcome::Applied { .. }), near, "{said:?}");
        assert!(near || matches!(said, Outcome::Refused { reason: Reason::TooFar { .. }, .. }), "{said:?}");
    }
}

/// [`Separate`] goes on, off and on again, also with a loose thing below and from afar, and each time everything lies as in a domain that
/// never had it, or always. Red as above: it can't be taken off once something hangs loose there.
#[test]
fn separate_goes_on_and_off_as_often_as_one_likes() {
    let keys = TestKeys::new(1, 2);
    let mut w = with_range(domain(&keys), &keys);
    let mut b = EntryBuilder::new(&keys, 1);
    let thing = |w: &World, x: u128| w.places().home(oid(x)).and_then(|h| h.thing).expect("a thing").to_u128();
    let all = |w: &World| [HOUSE, SHELF, BOX, FAR_BOX, LABEL].map(|x| thing(w, x));
    let one = [HOUSE, HOUSE, BOX, FAR_BOX, FAR_BOX];
    assert_eq!(all(&w), one);
    let off = |w: &World| {
        let tag = w.snapshot(Frame(1)).row_tag(oid(HOUSE), "Separate").expect("it has one");
        Op::RemoveRow {
            id: Target::Existing(oid(HOUSE)),
            component: <Separate as pe_sim::Component>::ID,
            instance: 0,
            tag,
        }
    };
    for _ in 0..3 {
        for (on, is) in [(true, [HOUSE, SHELF, BOX, FAR_BOX, FAR_BOX]), (false, one)] {
            let op = if on { set(HOUSE, Separate::default()) } else { off(&w) };
            let e = edit(&mut b, vec![op]);
            let said = w.apply_edit(Frame(1), &e).0;
            assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
            assert_eq!(all(&w), is);
        }
    }
}

/// What is so small that nobody ever has it in range is made larger again by whoever finds it in a list, and what shrinks out of
/// everybody's range by an edit is there to be found. Red as above: refused as too far, for an admin too.
#[test]
fn what_is_too_small_for_everybody_is_made_larger_from_a_list() {
    let keys = TestKeys::new(1, 2);
    let mut w = with_range(domain(&keys), &keys);
    w.insert(oid(GROUP), SimSize { metres: 1.0e-6 }).expect("tiny");
    let cell = w.places().cell(oid(GROUP)).expect("a place");
    assert!([0, 1].iter().all(|k| !w.presences().may_act(&keys.key(*k), &cell)), "nobody has {cell:?}");
    let mut b = EntryBuilder::new(&keys, 0);
    for size in [1.0, 1.0e-6, 2.0] {
        let said = w.apply_edit(Frame(1), &edit(&mut b, vec![set(GROUP, SimSize { metres: size })])).0;
        assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
    }
}

/// What it costs to make many things of what hangs below something and one again, and to move it with them, each with where all of it lies then
/// and the hash of the world: with 1,000 and 4,000 below, beside 4,000 others that rest. Measured, not gated.
#[test]
#[ignore = "a measurement: cargo test --release -p pe-world --test from_afar what_a_large_group_costs -- --ignored --nocapture"]
fn what_a_large_group_costs() {
    let keys = TestKeys::new(1, 2);
    for below in [1_000u128, 4_000] {
        let mut w = domain(&keys);
        let solid = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        for n in 0..below + 4_000 {
            let (x, parent) = (oid(10_000 + n), (n < below).then_some(oid(HOUSE)));
            let side = [(n % 64) as f64, 0.0, (n / 64) as f64];
            w.create(x, parent, keys.key(0), GENESIS).expect("made");
            let place = Pos::ORIGIN.checked_add(Offset(side.map(|v| 500.0 + 2.0 * v))).expect("in range");
            w.insert(x, if parent.is_some() { Transform::local(side) } else { Transform::at(place) }).expect("placed");
            w.insert(x, solid).expect("a shape");
        }
        w.settle_apart_anew();
        let mut w = with_range(w, &keys);
        let d = pe_seams::DomainId(0);
        w.root_hash(d);
        let mut b = EntryBuilder::new(&keys, 1);
        let mut took: [Vec<std::time::Duration>; 5] = Default::default();
        for round in 0..11 {
            let off = |w: &World| {
                let tag = w.snapshot(Frame(1)).row_tag(oid(HOUSE), "Separate").expect("it has one");
                let component = <Separate as pe_sim::Component>::ID;
                Op::RemoveRow { id: Target::Existing(oid(HOUSE)), component, instance: 0, tag }
            };
            let to = |by: f64| set(HOUSE, at(5.0 + by + 100.0 * f64::from(round)));
            for k in 0..5 {
                let op = match k {
                    0 => set(HOUSE, Separate::default()),
                    1 => to(1.0),
                    2 => to(50.0),
                    3 => off(&w),
                    _ => to(75.0),
                };
                let e = edit(&mut b, vec![op]);
                let start = std::time::Instant::now();
                assert!(matches!(w.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
                w.places();
                w.root_hash(d);
                took[k].push(start.elapsed());
            }
        }
        for (what, mut t) in
            ["separated", "moved by 1 m, separate", "moved far, separate", "one again", "moved far, as one"]
                .iter()
                .zip(took)
        {
            t.sort_unstable();
            println!("{below} below: {what}: {:?} (median), {:?} (longest)", t[5], t[10]);
        }
    }
}
