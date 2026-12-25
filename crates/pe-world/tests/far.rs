//! What others say of the places they are in goes in, and the edits since are judged again on it (`pe_world::far`).

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, SignedEntry};
use pe_sim::Transform;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::far::{Again, Edit};
use pe_world::here::{CellState, Here, Known};
use pe_world::stage_part::Others;
use pe_world::{BlobStore, GENESIS, World, perm};

const CART: u128 = 10;
const BOX: u128 = 11;
const TABLE: u128 = 20;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn at(x: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).expect("in range")
}

/// The cart, and whatever lies in its place, is elsewhere worked out.
struct TheCart(CellKey);

impl Others for TheCart {
    fn thing(&self, id: ObjectId) -> bool {
        id == oid(CART)
    }
    fn followed_since(&self, id: ObjectId, _: Frame) -> bool {
        !self.thing(id)
    }
    fn runs_elsewhere(&self, id: ObjectId) -> bool {
        self.thing(id)
    }
    fn place(&self, cell: &CellKey) -> bool {
        *cell == self.0
    }
    fn around(&self, _: Pos, _: f32) -> bool {
        false
    }
}

/// A cart 1 km away with a box on it, and a table here. The cart is a copy.
fn world(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    w.register_folders();
    w.set_member(keys.key(0), perm::EDITOR);
    for (id, on, t) in [
        (CART, None, Transform::at(at(1_000.0))),
        (BOX, Some(oid(CART)), Transform::local([0.0, 1.0, 0.0])),
        (TABLE, None, Transform::at(at(0.0))),
    ] {
        w.create(oid(id), on, keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
    }
    let mut here = Here::only_from(MAX_LEVEL + 1);
    let cell = w.places().cell(oid(CART)).expect("a cell");
    here.set(cell, Known { state: CellState::Whole { since: Frame(10) }, within: true });
    w.set_here(here);
    w.set_others(Some(Arc::new(TheCart(cell))));
    w
}

/// The answer as of a frame: there the cart is at `x`.
fn cart_at(w: &World, x: f64) -> World {
    let mut w = w.clone();
    w.insert(oid(CART), Transform::at(at(x))).expect("placed");
    w
}

fn edit(b: &mut EntryBuilder, f: u64, op: Op) -> SignedEntry {
    let t = Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops: vec![op],
        blobs: vec![],
    };
    b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
}

/// Applies it to the running world, and gives what is kept of it.
fn happens(w: &mut World, f: u64, e: &SignedEntry) -> Edit {
    let before = w.clone();
    w.begin_edit();
    let _ = w.apply_edit(Frame(f), e);
    Edit::new(Frame(f), e, before, w)
}

fn off(id: u128) -> Op {
    Op::Reparent { id: Target::Existing(oid(id)), parent: Target::Root, index: None, keep_world: true }
}

fn moves(id: u128, x: f64) -> Op {
    let t = Transform::at(at(x));
    let row = Row { component: pe_sim::ComponentId::TRANSFORM, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
    Op::SetRow { id: Target::Existing(oid(id)), row }
}

fn x_of(w: &World, id: u128) -> f64 {
    let p = w.places().thing(oid(id)).and_then(|t| t.at.map(|a| a.pos)).expect("it lies somewhere");
    (p - Pos::ORIGIN).0[0]
}

fn again(w: &World, came: &World, edits: &[Edit], runs: &[u128]) -> Again {
    let is = |x: ObjectId| runs.iter().any(|&r| oid(r) == x);
    w.judge_again(came, BTreeSet::from([oid(CART)]), edits, &is).expect("the same registry")
}

/// Somebody takes the box off a cart that others move. This machine has the cart only as it was, so the box lies in the wrong place, and no answer
/// names it. With the cart's right place the edit is judged again, and the box is where it is for everybody. Red with only the named rows put in.
#[test]
fn what_was_taken_off_something_that_moved_is_where_it_was() {
    let keys = TestKeys::new(3, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let taken = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    assert!(taken.went_by_old(), "the cart is a copy");
    assert_eq!(x_of(&w, BOX), 1_000.0);
    let came = cart_at(&world(&keys), 1_070.0);
    let a = again(&w, &came, &[taken], &[]);
    assert_eq!((a.judged, a.differed, a.back_to), (1, 1, None));
    assert_eq!(a.ids, [oid(CART), oid(BOX)].into());
    assert_eq!(a.edited, [oid(BOX)].into(), "the cart's body is as the answer has it");
    w.put_in(&a.world, &a.ids).expect("the same registry");
    assert_eq!((x_of(&w, CART), x_of(&w, BOX)), (1_070.0, 1_070.0));
}

/// An edit stamped with the very frame of the answer isn't in it yet, and goes on top. One from before isn't among those that the caller gives.
#[test]
fn an_edit_of_the_answer_s_own_frame_goes_on_top() {
    let keys = TestKeys::new(3, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let e = happens(&mut w, 90, &edit(&mut b, 90, moves(CART, 500.0)));
    let a = again(&w, &cart_at(&world(&keys), 1_070.0), &[e], &[]);
    w.put_in(&a.world, &a.ids).expect("the same registry");
    assert_eq!(x_of(&w, CART), 500.0);
    assert!(a.edited.contains(&oid(CART)));
}

/// The box is taken off the cart and runs here, near this machine's player. That it lies elsewhere can't simply be put in: the running world has to go back to
/// the edit. If it comes out alike, nothing has to be done. And an edit on the table alone isn't judged again at all.
#[test]
fn what_runs_here_and_comes_out_differently_goes_back() {
    let keys = TestKeys::new(3, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let edits =
        [happens(&mut w, 95, &edit(&mut b, 95, moves(TABLE, 3.0))), happens(&mut w, 100, &edit(&mut b, 100, off(BOX)))];
    for (x, back) in [(1_070.0, Some(Frame(100))), (1_000.0, None)] {
        let a = again(&w, &cart_at(&world(&keys), x), &edits, &[BOX]);
        assert_eq!((a.judged, a.back_to), (1, back), "the cart at {x}");
        assert!(!a.ids.contains(&oid(BOX)) && !a.ids.contains(&oid(TABLE)));
    }
}

/// Two say something else of the cart as of the same frame. Whichever comes first, the same one counts in the end; what is certain counts before a guess; and whoever
/// says it once more has corrected themselves. Red with the first one that comes.
#[test]
fn which_of_two_answers_counts_goes_by_neither_s_coming_first() {
    let keys = TestKeys::new(3, 3);
    let [a, c] = [keys.key(1), keys.key(2)];
    let x = oid(CART);
    let at = Frame(50);
    let after = |first| {
        let mut w = world(&keys);
        w.rows_are_as_of([x], first, at);
        w
    };
    let [of_a, of_c] = [after(a), after(c)];
    let (c_counts, a_counts) = (of_a.counts_instead(x, &c, at, false), of_c.counts_instead(x, &a, at, false));
    assert_ne!(c_counts, a_counts);
    assert!(of_a.counts_instead(x, &a, at, false), "a correction");
    assert!(!of_a.counts_instead(x, &c, at, true) && !of_c.counts_instead(x, &a, at, true));
    let mut guess = after(a);
    guess.mark_open([x], at);
    assert!(guess.counts_instead(x, &c, at, false));
    assert!(of_a.counts_instead(x, &c, Frame(51), true) && !of_a.counts_instead(x, &c, Frame(49), false));
}

/// The table is deleted, and with it the cup on it, which the edit doesn't name. An answer from before that has the cup: it doesn't come back (@physics-2). Red with only
/// what an edit names noted.
#[test]
fn what_went_with_something_deleted_stays_gone() {
    const CUP: u128 = 21;
    let keys = TestKeys::new(3, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    w.create(oid(CUP), Some(oid(TABLE)), keys.key(0), GENESIS).expect("made");
    w.insert(oid(CUP), Transform::local([0.0, 1.0, 0.0])).expect("placed");
    let came = w.clone();
    let e = happens(&mut w, 100, &edit(&mut b, 100, Op::Delete { id: Target::Existing(oid(TABLE)) }));
    assert!(!e.went_by_old() && e.wrote().contains(&oid(CUP)));
    let a = w.judge_again(&came, [oid(CUP), oid(TABLE)].into(), &[e], &|_| false).expect("the same registry");
    w.put_in(&a.world, &a.ids).expect("the same registry");
    assert!(!w.store().exists(oid(CUP)) && !w.store().exists(oid(TABLE)));
}

/// What an edit made of something old is right once whoever moved that has had their say up to then. Red with any later answer enough for it.
#[test]
fn an_edit_is_settled_once_its_places_are_known_up_to_then() {
    let keys = TestKeys::new(3, 1);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let e = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    assert!(!e.is_settled(&w));
    let cell = w.places().cell(oid(CART)).expect("a cell");
    for (since, settled) in [(99, false), (100, true)] {
        let mut here = w.here().clone();
        here.set(cell, Known { state: CellState::Whole { since: Frame(since) }, within: true });
        let mut w = w.clone();
        w.set_here(here);
        assert_eq!(e.is_settled(&w), settled, "right as of {since}");
    }
}
