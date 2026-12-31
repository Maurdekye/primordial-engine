//! What others say of the places they are in goes in, and the edits since are judged again on it (`pe_world::far`).

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, SignedEntry};
use pe_sim::Transform;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::far::{Again, Edit, Edits};
use pe_world::here::{CellState, Here, Known};
use pe_world::stage_part::Others;
use pe_world::test_util::give_range;
use pe_world::{BlobStore, GENESIS, World, perm};

const D: DomainId = DomainId(0);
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
    // Before anybody belongs to it, so that nobody counts as being everywhere. Without a range nobody needs to know what an edit did, and it isn't noted.
    give_range(&mut w);
    w.set_member(keys.key(0), perm::EDITOR);
    for (id, on, t) in [
        (CART, None, Transform::at(at(1_000.0))),
        (BOX, Some(oid(CART)), Transform::local([0.0, 1.0, 0.0])),
        (TABLE, None, Transform::at(at(0.0))),
    ] {
        w.create(oid(id), on, keys.key(0), GENESIS).expect("made");
        w.insert(oid(id), t).expect("placed");
    }
    // As everybody has it: what is known of no place is here all the same, and an edit isn't refused for want of it.
    w.hold_all(Frame(0));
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

/// Applies it to the running world, and gives what that keeps of it.
fn happens(w: &mut World, f: u64, e: &SignedEntry) -> Edit {
    w.begin_edit();
    let before = w.clone();
    let _ = w.apply_edit(Frame(f), e);
    w.keep_edit(Frame(f), e, before);
    w.edits_from(Frame(f)).last().expect("it is kept").clone()
}

fn off(id: u128) -> Op {
    Op::Reparent { id: Target::Existing(oid(id)), parent: Target::Root, index: None, keep_world: true }
}

fn moves(id: u128, x: f64) -> Op {
    let t = Transform::at(at(x));
    let row = Row { component: pe_sim::ComponentId::TRANSFORM, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
    Op::SetRow { id: Target::Existing(oid(id)), row }
}

/// Where it lies, also if it hangs on something. Nothing here is turned.
fn x_of(w: &World, id: u128) -> f64 {
    let t = w.store().get::<Transform>(oid(id)).copied().expect("it is here");
    match w.store().parent(oid(id)) {
        Some(on) => x_of(w, on.to_u128()) + t.pos[0],
        None => (t.root_pos().expect("in range") - Pos::ORIGIN).0[0],
    }
}

/// What becomes of these things of an answer as of `f`.
fn of(w: &World, came: &World, ids: &[u128], f: u64, runs: &[u128]) -> Again {
    let is = |x: ObjectId| runs.iter().any(|&r| oid(r) == x);
    let ids = ids.iter().map(|&x| oid(x)).collect();
    w.judge_again(came, ids, Frame(f), &Edits::new(), &is).expect("the same registry")
}

fn again(w: &World, came: &World, f: u64, runs: &[u128]) -> Again {
    of(w, came, &[CART], f, runs)
}

/// An answer of `who` as of `f` with these things of `came` goes in, those that are newer here left out.
fn goes_in(w: &mut World, came: &World, ids: &[u128], who: MemberKey, f: u64) -> Again {
    let newer: Vec<u128> = ids.iter().copied().filter(|&x| w.counts_instead(oid(x), &who, Frame(f), came)).collect();
    let a = of(w, came, &newer, f, &[]);
    w.put_in(&a.world, &a.ids).expect("the same registry");
    w.has_edits(Arc::clone(&a.edits));
    w.rows_are_as_of(newer.iter().map(|&x| oid(x)), who, Frame(f), came);
    a
}

fn hangs(id: u128, on: u128) -> Op {
    Op::Reparent { id: Target::Existing(oid(id)), parent: Target::Existing(oid(on)), index: None, keep_world: true }
}

/// Somebody takes the box off a cart that others move. This machine has the cart only as it was, so the box lies in the wrong place, and no answer
/// names it. With the cart's right place the edit is judged again, and the box is where it is for everybody. Red with only the named rows put in.
#[test]
fn what_was_taken_off_something_that_moved_is_where_it_was() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let taken = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    assert!(taken.went_by_old(), "the cart is a copy");
    assert_eq!(x_of(&w, BOX), 1_000.0);
    let came = cart_at(&world(&keys), 1_070.0);
    let a = again(&w, &came, 90, &[]);
    assert_eq!((a.judged, a.differed, a.back_to), (1, 1, None));
    assert_eq!(a.ids, [oid(CART), oid(BOX)].into());
    assert_eq!(a.edited, [oid(BOX)].into(), "the cart's body is as the answer has it");
    w.put_in(&a.world, &a.ids).expect("the same registry");
    assert_eq!((x_of(&w, CART), x_of(&w, BOX)), (1_070.0, 1_070.0));
}

/// An edit stamped with the very frame of the answer isn't in it yet, and goes on top. One from before is in it.
#[test]
fn an_edit_of_the_answer_s_own_frame_goes_on_top() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 90, &edit(&mut b, 90, moves(CART, 500.0)));
    let later = again(&w, &cart_at(&world(&keys), 1_070.0), 91, &[]);
    assert_eq!((later.judged, x_of(&later.world, CART)), (0, 1_070.0));
    let a = again(&w, &cart_at(&world(&keys), 1_070.0), 90, &[]);
    w.put_in(&a.world, &a.ids).expect("the same registry");
    assert_eq!(x_of(&w, CART), 500.0);
    assert!(a.edited.contains(&oid(CART)));
}

/// The box is taken off the cart and runs here, near this machine's player. That it lies elsewhere can't simply be put in: the running world has to go back to
/// the edit. If it comes out alike, nothing has to be done. And an edit on the table alone isn't judged again at all.
#[test]
fn what_runs_here_and_comes_out_differently_goes_back() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 95, &edit(&mut b, 95, moves(TABLE, 3.0)));
    let _ = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    for (x, back) in [(1_070.0, Some(Frame(100))), (1_000.0, None)] {
        let a = again(&w, &cart_at(&world(&keys), x), 90, &[BOX]);
        assert_eq!((a.judged, a.back_to), (1, back), "the cart at {x}");
        assert!(!a.ids.contains(&oid(BOX)) && !a.ids.contains(&oid(TABLE)));
    }
}

/// Two say something else of the cart as of the same frame. Whichever comes first, the same one counts in the end; what is certain counts before a guess; and whoever
/// says something else once more has corrected themselves. Whoever only says the same again hasn't: what became of it here since stays. Red with the first one that comes, and
/// with everything that is said again taken for a correction.
#[test]
fn which_of_two_answers_counts_goes_by_neither_s_coming_first() {
    let keys = TestKeys::new(3, 4);
    let [a, c] = [keys.key(1), keys.key(2)];
    let x = oid(CART);
    let at = Frame(50);
    let [said, other] = [1_070.0, 1_080.0].map(|x| cart_at(&world(&keys), x));
    let guessed = |w: &World| {
        let mut w = w.clone();
        w.mark_open([x], at);
        w
    };
    let after = |first| {
        let mut w = world(&keys);
        w.rows_are_as_of([x], first, at, &said);
        w
    };
    let [of_a, of_c] = [after(a), after(c)];
    let (c_counts, a_counts) = (of_a.counts_instead(x, &c, at, &other), of_c.counts_instead(x, &a, at, &other));
    assert_ne!(c_counts, a_counts);
    assert!(of_a.counts_instead(x, &a, at, &other), "a correction");
    assert!(!of_a.counts_instead(x, &a, at, &said), "nothing new");
    // Whoever says it, and also if it has become a guess here since.
    for (w, who) in [(&of_a, &c), (&of_c, &a)] {
        assert!(!w.counts_instead(x, who, at, &said) && !guessed(w).counts_instead(x, who, at, &said), "{who:?}");
        assert!(!guessed(w).counts_instead(x, who, at, &guessed(&said)), "{who:?} is no surer");
    }
    assert!(!of_a.counts_instead(x, &c, at, &guessed(&said)) && !of_c.counts_instead(x, &a, at, &guessed(&said)));
    assert!(guessed(&of_a).counts_instead(x, &c, at, &other));
    assert!(of_a.counts_instead(x, &c, Frame(51), &guessed(&said)) && !of_a.counts_instead(x, &c, Frame(49), &said));
    // Somebody guessed it and is certain by now, though it is where it was: that is news once, also if it is a guess here again by the next time.
    let mut w = world(&keys);
    w.rows_are_as_of([x], a, at, &guessed(&said));
    let mut w = guessed(&w);
    assert!(!w.counts_instead(x, &a, at, &guessed(&said)) && w.counts_instead(x, &a, at, &said));
    w.rows_are_as_of([x], a, at, &said);
    assert!(!w.counts_instead(x, &a, at, &said));
}

/// The cart isn't where it is here any more, as of a frame up to which that place is right. Whoever says where else it was at that frame counts, also of an earlier one if it was last right here
/// before that (@chunks-reviewer), and nobody who has it from no later than that, or in that same place. Nor if it is known here how the other place was later: it has gone on from there too, and mustn't come back. Red with it taken for as right as the place it lay in, and with
/// every word on it taken, and with only words from after it was gone.
#[test]
fn where_something_went_counts_as_of_the_frame_at_which_it_was_gone() {
    let keys = TestKeys::new(3, 2);
    let (x, who) = (oid(CART), keys.key(1));
    let mut w = world(&keys);
    let [stays, other] = [1_000.0, 1_070.0].map(|x| cart_at(&w, x));
    let [was, is] = [&stays, &other].map(|w| w.places().cell(x).expect("a cell"));
    assert_ne!(was, is, "it tests nothing");
    let right = |w: &mut World, c: CellKey, since: u64| {
        let mut here = w.here().clone();
        here.set(c, Known { state: CellState::Whole { since: Frame(since) }, within: false });
        w.set_here(here);
    };
    right(&mut w, was, 50);
    assert!(!w.counts_instead(x, &who, Frame(50), &other), "it is there for all that is known");
    let early = |had: u64| {
        let mut w = w.clone();
        w.are_astray([(x, Some(Frame(had)))], Frame(50));
        // Said again of a later frame: that is no news of when it was right here.
        w.are_astray([(x, Some(Frame(50)))], Frame(51));
        w.counts_instead(x, &who, Frame(49), &other)
    };
    assert!(early(40) && !early(49));
    w.are_astray([(x, Some(Frame(49)))], Frame(50));
    assert!(w.counts_instead(x, &who, Frame(50), &other) && !w.counts_instead(x, &who, Frame(49), &other));
    assert!(!w.counts_instead(x, &who, Frame(50), &stays), "it isn't there");
    // The place it lay in is right up to later, still without it.
    right(&mut w, was, 55);
    assert!(w.counts_instead(x, &who, Frame(50), &other));
    right(&mut w, is, 50);
    assert!(w.counts_instead(x, &who, Frame(50), &other), "that place came without it");
    right(&mut w, is, 52);
    assert!(!w.counts_instead(x, &who, Frame(50), &other), "it was gone from there too");
    assert!(w.counts_instead(x, &who, Frame(52), &other));
}

/// The table is deleted, and with it the cup on it, which the edit doesn't name. An answer from before that has the cup: it doesn't come back (@physics-2). Red with only
/// what an edit names noted.
#[test]
fn what_went_with_something_deleted_stays_gone() {
    const CUP: u128 = 21;
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    w.create(oid(CUP), Some(oid(TABLE)), keys.key(0), GENESIS).expect("made");
    w.insert(oid(CUP), Transform::local([0.0, 1.0, 0.0])).expect("placed");
    let came = w.clone();
    let e = happens(&mut w, 100, &edit(&mut b, 100, Op::Delete { id: Target::Existing(oid(TABLE)) }));
    assert!(!e.went_by_old() && e.wrote().contains(&oid(CUP)));
    // Also an answer that has only the cup: the edit still knows the table.
    for ids in [&[CUP, TABLE][..], &[CUP]] {
        let a = of(&w, &came, ids, 90, &[]);
        assert_eq!(a.judged, 1);
        let mut w = w.clone();
        w.put_in(&a.world, &a.ids).expect("the same registry");
        assert!(!w.store().exists(oid(CUP)) && !w.store().exists(oid(TABLE)), "{ids:?}");
    }
}

/// What an edit made of something old is right once whoever moved that has had their say up to then. Red with any later answer enough for it.
#[test]
fn an_edit_is_settled_once_its_places_are_known_up_to_then() {
    let keys = TestKeys::new(3, 2);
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

/// (@design-reviewer) The answer with the cart is in, and the box lies where it is. Then comes one that brings nothing, and one about something else that the same edit
/// asked for, both as of the same frame: the box stays where it is. Red with an edit judged again on what was here before any answer.
#[test]
fn the_next_answer_undoes_nothing_that_the_one_before_put_right() {
    let keys = TestKeys::new(3, 3);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 100, &edit(&mut b, 100, hangs(BOX, TABLE)));
    assert_eq!(x_of(&w, BOX), 1_000.0);
    let came = cart_at(&world(&keys), 1_070.0);
    let first = goes_in(&mut w, &came, &[CART], keys.key(1), 90);
    assert_eq!((first.differed, x_of(&w, BOX)), (1, 1_070.0));
    let nothing = goes_in(&mut w, &came, &[], keys.key(1), 90);
    assert_eq!((nothing.judged, x_of(&w, BOX)), (0, 1_070.0));
    let table = goes_in(&mut w, &world(&keys), &[TABLE], keys.key(2), 90);
    assert_eq!((table.judged, x_of(&w, BOX)), (1, 1_070.0));
}

/// (@chunks-reviewer) Ben has the cart, Carl the table, and somebody takes the box from the one to the other. Both answer as of the same frame from before it. In either order
/// the box ends where it is for everybody. Red with an edit judged again on what was here before any answer: the last one alone counts.
#[test]
fn two_answers_as_of_one_frame_both_count_in_either_order() {
    let keys = TestKeys::new(3, 3);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    let _ = happens(&mut start, 100, &edit(&mut b, 100, hangs(BOX, TABLE)));
    let cart = cart_at(&world(&keys), 1_070.0);
    let mut table = world(&keys);
    table.insert(oid(TABLE), Transform::at(at(5.0))).expect("placed");
    let both = [(&cart, CART, keys.key(1)), (&table, TABLE, keys.key(2))];
    for order in [[0, 1], [1, 0]] {
        let mut w = start.clone();
        for (came, x, who) in order.map(|n| both[n]) {
            goes_in(&mut w, came, &[x], who, 90);
        }
        assert_eq!((x_of(&w, CART), x_of(&w, TABLE), x_of(&w, BOX)), (1_070.0, 5.0, 1_070.0), "{order:?}");
        assert_eq!(w.store().parent(oid(BOX)), Some(oid(TABLE)));
    }
}

/// (@chunks-reviewer) Ben says as of long after the edit where the box is by now. Then Carl's late word on the cart comes, as of before the edit: the box stays where Ben has it. Red
/// with what is newer than the edit overwritten.
#[test]
fn what_is_newer_than_the_edit_stays_when_that_is_judged_again() {
    let keys = TestKeys::new(3, 3);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    let mut ben = w.clone();
    ben.insert(oid(BOX), Transform::at(at(1_200.0))).expect("placed");
    goes_in(&mut w, &ben, &[BOX], keys.key(1), 300);
    let late = goes_in(&mut w, &cart_at(&world(&keys), 1_020.0), &[CART], keys.key(2), 90);
    assert_eq!((late.judged, x_of(&w, CART), x_of(&w, BOX)), (1, 1_020.0, 1_200.0));
}

/// (@chunks-reviewer) An edit makes a group and hangs the box into it, and a later one moves the box in it. An answer from before both has the box where it was: it is in the group all the
/// same, and moved. Red with an edit judged on the running world, in which the group is there already: it is refused as a whole.
#[test]
fn what_an_edit_made_is_made_again_when_it_is_judged_again() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let row = |t: Transform| Row {
        component: pe_sim::ComponentId::TRANSFORM,
        instance: 0,
        bytes: bytemuck::bytes_of(&t).to_vec(),
    };
    let t = Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops: vec![
            Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(Transform::at(at(2.0)))] },
            Op::Reparent { id: Target::Existing(oid(TABLE)), parent: Target::New(0), index: None, keep_world: true },
        ],
        blobs: vec![],
    };
    let made = happens(&mut w, 100, &b.next(Class::Edit, Frame(100), Bytes::from(t.encode())));
    let group = w.store().parent(oid(TABLE)).expect("it hangs in the group");
    assert!(made.wrote().contains(&group));
    let set = Op::SetRow { id: Target::Existing(oid(TABLE)), row: row(Transform::local([1.0, 0.0, 0.0])) };
    let _ = happens(&mut w, 110, &edit(&mut b, 110, set));
    let a = goes_in(&mut w, &world(&keys), &[TABLE], keys.key(1), 90);
    assert_eq!((a.judged, a.differed), (2, 0));
    assert_eq!((w.store().parent(oid(TABLE)), x_of(&w, TABLE)), (Some(group), 3.0));
}

/// (@design-reviewer) A copy is made of the box after it was taken off the cart, which is elsewhere. Neither edit names what the other did. With the cart's right place both are put
/// right. Red with only those edits judged again that went by something old, or that wrote what came.
#[test]
fn what_was_made_of_something_put_right_is_put_right_too() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    let mark = pe_world::edit::copied_mark(&[oid(BOX)]);
    let copy =
        Op::Copy { source: Target::Existing(oid(BOX)), new: 0, parent: Target::Root, index: None, size: 1, of: mark };
    let made = happens(&mut w, 101, &edit(&mut b, 101, copy));
    let old = world(&keys);
    let new: Vec<ObjectId> = made.wrote().iter().copied().filter(|x| !old.store().exists(*x)).collect();
    let [copy] = new[..] else { panic!("one copy: {new:?}") };
    assert_eq!(x_of(&w, copy.to_u128()), 1_000.0);
    goes_in(&mut w, &cart_at(&old, 1_070.0), &[CART], keys.key(1), 90);
    assert_eq!((x_of(&w, BOX), x_of(&w, copy.to_u128())), (1_070.0, 1_070.0));
}

/// Several players' carts, edits that take the box from one to the other, and answers in any order, some of them late and of older frames: once each has said how it is as of after
/// the last edit's reach, everything is as in a world that had it right all along. Red with the states before the edits not renewed, and with newer rows overwritten.
#[test]
fn answers_in_any_order_come_to_what_really_happened() {
    const CARTS: [u128; 3] = [CART, TABLE, 30];
    let keys = TestKeys::new(3, 4);
    let mut seed = 7u64;
    let mut roll = move |n: u64| {
        // xorshift: the same numbers on every machine.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut wrong_first = 0;
    for round in 0..60 {
        let mut b = EntryBuilder::new(&keys, 0);
        let mut copy = world(&keys);
        copy.create(oid(CARTS[2]), None, keys.key(0), GENESIS).expect("made");
        copy.insert(oid(CARTS[2]), Transform::at(at(2_000.0))).expect("placed");
        let mut real = copy.clone();
        // What each player said of their cart at some frame, with all edits before it: what they have is right.
        let mut said: Vec<(usize, u64, World)> = Vec::new();
        for f in (10u64..100).step_by(10) {
            for (n, cart) in CARTS.into_iter().enumerate() {
                real.insert(oid(cart), Transform::at(at(1_000.0 * n as f64 + roll(500) as f64))).expect("placed");
                if roll(2) == 0 {
                    said.push((n, f, real.clone()));
                }
            }
            let onto = CARTS[roll(3) as usize];
            let e = edit(&mut b, f, if roll(3) == 0 { off(BOX) } else { hangs(BOX, onto) });
            let _ = real.apply_edit(Frame(f), &e);
            let _ = happens(&mut copy, f, &e);
        }
        said.extend((0..3).map(|n| (n, 100, real.clone())));
        wrong_first += u32::from(x_of(&copy, BOX) != x_of(&real, BOX));
        for n in (1..said.len()).rev() {
            let other = roll(n as u64 + 1) as usize;
            said.swap(n, other);
        }
        for (n, f, came) in &said {
            // Whoever has the cart has the box on it as well.
            let has_box = came.store().parent(oid(BOX)) == Some(oid(CARTS[*n]));
            let ids: &[u128] = if has_box { &[CARTS[*n], BOX] } else { &[CARTS[*n]] };
            goes_in(&mut copy, came, ids, keys.key(1 + *n), *f);
        }
        for x in CARTS.into_iter().chain([BOX]) {
            if x == BOX && copy.store().parent(oid(BOX)).is_none() {
                continue;
            }
            assert_eq!(x_of(&copy, x), x_of(&real, x), "round {round}: {x}");
        }
    }
    assert!(wrong_first > 20, "it tests nothing: {wrong_first}");
}

/// (@chunks-reviewer) A cart was deleted and brought back with its box. The answer about the box's place comes first, and with it the cart, for which nobody vouched. Then an older answer about
/// the cart's own place comes, which still has it as deleted: that is from before it was back, so it doesn't count. One as of later than what is known of the box does, and so does any if the box is
/// only known to be gone from its place. Red with only what is known of the cart itself asked.
#[test]
fn a_mark_from_before_it_was_brought_back_takes_nothing_out() {
    let keys = TestKeys::new(1, 2);
    let who = keys.key(1);
    let mut w = world(&keys);
    let came = w.clone();
    w.rows_are_as_of([oid(BOX)], who, Frame(100), &came);
    assert_eq!(w.row_as_of(oid(BOX)), Some(Frame(100)));
    assert!(w.row_as_of(oid(CART)) < Some(Frame(60)), "it tests nothing");
    assert!(w.has_newer_below(&w.places(), oid(CART), Frame(60)));
    assert!(
        !w.has_newer_below(&w.places(), oid(CART), Frame(100)) && !w.has_newer_below(&w.places(), oid(BOX), Frame(60))
    );
    w.are_astray([(oid(BOX), Some(Frame(100)))], Frame(110));
    assert!(!w.has_newer_below(&w.places(), oid(CART), Frame(60)));
}

/// (Isolation Invariance) Somebody deletes many things in many edits, and a word on their place from before that comes: it still has all of them, and all of it is judged again. Looking up where
/// things lie costs what each edit changes, not all of them again for each. Red with one table of places for the running world and those of the edits: it went back and forth between them, and with
/// 1,000 things in 100 edits everybody stood still for seconds (the user's test version, 2026-12-30).
#[test]
fn a_word_from_before_many_were_deleted_looks_each_up_a_few_times() {
    const FIRST: u128 = 1_000;
    let keys = TestKeys::new(3, 2);
    let mut costs = Vec::new();
    for (things, per) in [(100, 10), (400, 10), (400, 400), (1_000, 10)] {
        let mut b = EntryBuilder::new(&keys, 0);
        let mut w = world(&keys);
        let all: Vec<u128> = (FIRST..FIRST + things as u128).collect();
        for &x in &all {
            w.create(oid(x), None, keys.key(0), GENESIS).expect("made");
            w.insert(oid(x), Transform::at(at(1_000.0 + 0.02 * (x - FIRST) as f64))).expect("placed");
        }
        let came = w.part(all.iter().map(|&x| oid(x))).expect("a part");
        for (k, some) in all.chunks(per).enumerate() {
            let f = 60 + k as u64;
            let ops = some.iter().map(|&x| Op::Delete { id: Target::Existing(oid(x)) }).collect();
            let actor = Actor::Person;
            let t = Transaction { inline: vec![], actor, label: None, preconditions: vec![], ops, blobs: vec![] };
            let e = b.next(Class::Edit, Frame(f), Bytes::from(t.encode()));
            happens(&mut w, f, &e);
        }
        assert!(all.iter().all(|&x| !w.store().exists(oid(x))));
        let who = keys.key(1);
        let (from, began) = (pe_world::places::looked(), std::time::Instant::now());
        let (ours, theirs) = (w.places(), came.places());
        let newer = |x: &ObjectId| w.counts_instead_in(&ours, *x, &who, Frame(50), (&came, &theirs));
        let ids: std::collections::BTreeSet<ObjectId> = all.iter().map(|&x| oid(x)).filter(newer).collect();
        let a = w.judge_again(&came, ids, Frame(50), &Edits::new(), &|_| false).expect("the same registry");
        let (looked, took) = (pe_world::places::looked() - from, began.elapsed());
        assert_eq!((a.judged, a.differed), (things / per, 0), "each is judged, and comes out as it did");
        assert!(all.iter().all(|&x| a.ids.contains(&oid(x)) && !a.world.store().exists(oid(x))));
        let kept = a.edits.values().flatten().map(|e| e.after().expect("kept").store().state_hash());
        // The same with one table for both, to compare by hand.
        let mut is = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&format!("{:?} {:?}", a.world.store().state_hash(), kept.collect::<Vec<_>>()), &mut is);
        let is = std::hash::Hasher::finish(&is);
        println!("{things} deleted, {per} in each edit: {looked} looked up, {took:?}, {is:016x}");
        costs.push((things, looked));
    }
    for (things, looked) in costs {
        assert!(looked <= 20 * things as u64, "{things} things: {looked} looked up");
    }
}

/// The same world twice: in one each edit that is judged again gets only what concerns it, in the other all edits since a word are judged, each with everything.
struct Two([World; 2]);

impl Two {
    fn happens(&mut self, f: u64, e: &SignedEntry) {
        self.0.iter_mut().for_each(|w| _ = happens(w, f, e));
        // As each step does it.
        self.0.iter_mut().for_each(World::follow_open);
        self.is_one(&format!("after the edit at {f}"));
    }

    fn is_one(&self, when: &str) {
        let [a, b] = &self.0;
        // Everybody has everything here, so nothing can be missing from anything. Red with what an edit made and judged again didn't taken for missing.
        assert_eq!([a, b].map(|w| w.alone().len()), [0, 0], "{when}: {:?} {:?}", a.alone(), b.alone());
        assert_eq!(a.store().state_hash(), b.store().state_hash(), "{when}: what is there");
        assert_eq!(a.root_hash(D), b.root_hash(D), "{when}: all of it");
    }

    /// `who` says how these are as of `f`. What becomes of it in the first world.
    fn hears(&mut self, came: &World, ids: &[u128], who: MemberKey, f: u64) -> Again {
        self.hears_with(came, ids, who, f, &[]).0
    }

    /// The same where these run here. And how many things each world put into those of its edits and back.
    fn hears_with(&mut self, came: &World, ids: &[u128], who: MemberKey, f: u64, runs: &[u128]) -> (Again, [u64; 2]) {
        let when = format!("the word as of {f}");
        let runs = |x: ObjectId| runs.iter().any(|&r| oid(r) == x);
        let mut given = [0; 2];
        let mut stay = BTreeSet::new();
        let mut all = self.0.iter_mut().enumerate().map(|(n, w)| {
            let newer = |x: &ObjectId| !runs(*x) && w.counts_instead(*x, &who, Frame(f), came);
            let newer: BTreeSet<ObjectId> = ids.iter().map(|&x| oid(x)).filter(newer).collect();
            let from = pe_world::far::given();
            let a = match n {
                0 => w.judge_again(came, newer.clone(), Frame(f), &Edits::new(), &runs),
                _ => w.judge_again_on_everything(came, newer.clone(), Frame(f), &runs),
            };
            given[n] = pe_world::far::given() - from;
            let a = a.expect("the same registry");
            let rings = w.rings_with(&a.world, &a.ids);
            let ids = a.ids.iter().copied().filter(|x| !rings.contains_key(x)).collect();
            w.put_in(&a.world, &ids).expect("the same registry");
            w.has_edits(Arc::clone(&a.edits));
            w.rows_are_as_of(newer.into_iter().filter(|x| !rings.contains_key(x)), who, Frame(f), came);
            stay.extend(rings.keys().copied());
            rings.into_iter().for_each(|(x, since)| w.mark_open(w.with_all_below([x]), since));
            w.follow_open();
            a
        });
        let (a, b) = (all.next().expect("one"), all.next().expect("two"));
        drop(all);
        assert_eq!((&a.ids, &a.edited, a.differed), (&b.ids, &b.edited, b.differed), "{when}");
        assert_eq!((a.back_to, &a.ours), (b.back_to, &b.ours), "{when}: what runs here");
        // What would hang on itself stays, whatever became of it.
        for x in a.ids.difference(&stay) {
            assert!(a.world.same_object(&b.world, *x), "{when}: {x:?}");
        }
        self.is_one(&when);
        (a, given)
    }
}

/// The first two kilometres are here, not only the cart: something deleted there can be brought back.
fn all_is_here(w: &mut World) {
    let of = w.places().cell(oid(CART)).expect("a cell");
    let mut here = Here::only_from(MAX_LEVEL + 1);
    for level in of.level..of.level + 6 {
        for x in 0..64 {
            let known = Known { state: CellState::Whole { since: Frame(10) }, within: true };
            here.set(CellKey { level, c: [x, 0, 0] }, known);
        }
    }
    w.set_here(here);
}

fn is_there(w: &World, id: u128) -> bool {
    w.store().exists(oid(id))
}

/// These and all that hangs below them in one of the two, or did when it was deleted there.
fn all_of(worlds: &[&World], tops: &[u128]) -> Vec<u128> {
    let mut out: BTreeSet<ObjectId> = tops.iter().map(|&x| oid(x)).collect();
    loop {
        let had = out.len();
        for w in worlds {
            out.extend(w.with_all_below(out.iter().copied()));
            let went = |x: &u128| w.tombstone(oid(*x)).and_then(|t| t.parent).is_some_and(|p| out.contains(&p));
            let went: Vec<u128> = (1..100).filter(went).collect();
            out.extend(went.into_iter().map(oid));
        }
        if out.len() == had {
            return out.into_iter().map(|x| x.to_u128()).collect();
        }
    }
}

fn makes(w: &mut World, keys: &TestKeys, id: u128, on: Option<u128>, x: f64) {
    w.create(oid(id), on.map(oid), keys.key(0), GENESIS).expect("made");
    let t = match on {
        Some(_) => Transform::local([x, 0.0, 0.0]),
        None => Transform::at(at(x)),
    };
    w.insert(oid(id), t).expect("placed");
}

fn does(b: &mut EntryBuilder, f: u64, ops: Vec<Op>) -> SignedEntry {
    let actor = Actor::Person;
    let t = Transaction { inline: vec![], actor, label: None, preconditions: vec![], ops, blobs: vec![] };
    b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
}

/// (Isolation Invariance) 40 towers fall far away, each by an edit on two of its boxes, and somebody's word on all of the boxes comes. Each edit gets what concerns it and not all that is news, so
/// four times the boxes cost no more for each edit. Nor if it makes, copies or hangs something on the group that all of a home hangs on, also not as a guess, which marks all that hangs there. It comes
/// to the same as with everything in each. Red with everything in each: things times edits, which was a second of standing still.
#[test]
fn an_edit_gets_only_the_news_that_concern_it() {
    const EDITS: u64 = 40;
    const HOME: u128 = 50;
    let keys = TestKeys::new(3, 2);
    for what in ["deletes and moves", "makes", "copies", "hangs"] {
        for guess in [false, true] {
            let mut costs = Vec::new();
            for things in [100u128, 400] {
                let mut b = EntryBuilder::new(&keys, 0);
                let mut w = world(&keys);
                makes(&mut w, &keys, HOME, None, 0.0);
                let all: Vec<u128> = (1_000..1_000 + things).collect();
                // As many again that nobody touches.
                let on_it = all.iter().copied().chain(5_000..5_000 + things);
                on_it.for_each(|x| makes(&mut w, &keys, x, Some(HOME), 900.0 + 0.01 * (x - 1_000) as f64));
                let mut came = w.clone();
                for &x in &all {
                    let t = Transform::local([700.0 + 0.01 * (x - 1_000) as f64, 0.0, 0.0]);
                    came.insert(oid(x), t).expect("it fell");
                }
                w.settle_apart_anew();
                let mut two = Two([w.clone(), w]);
                for k in 0..EDITS {
                    let id = |n: u128| Target::Existing(oid(1_000 + 2 * u128::from(k) + n));
                    let home = Target::Existing(oid(HOME));
                    let t = Transform::local([800.0, 0.0, 0.0]);
                    let bytes = bytemuck::bytes_of(&t).to_vec();
                    let row = Row { component: pe_sim::ComponentId::TRANSFORM, instance: 0, bytes };
                    let mut ops = match what {
                        "makes" => vec![Op::Create { new: 0, parent: home, index: None, rows: vec![row] }],
                        "copies" => {
                            let of = pe_world::edit::copied_mark(&[oid(1_000 + 2 * u128::from(k))]);
                            vec![Op::Copy { source: id(0), new: 0, parent: home, index: None, size: 1, of }]
                        }
                        "hangs" => vec![Op::Reparent { id: id(0), parent: home, index: None, keep_world: true }],
                        _ => vec![Op::Delete { id: id(0) }, Op::SetRow { id: id(1), row }],
                    };
                    if guess {
                        // The cart is an old copy.
                        ops.push(hangs(TABLE, CART));
                    }
                    two.happens(60 + k, &does(&mut b, 60 + k, ops));
                }
                assert_eq!(two.0[0].open().things.contains_key(&oid(TABLE)), guess, "{what}");
                let (_, given) = two.hears_with(&came, &all, keys.key(1), 50, &[]);
                println!("{what}, a guess: {guess}, {things} things: {given:?} put in and back");
                costs.push(given[0]);
            }
            assert_eq!(costs[0], costs[1], "{what}, a guess: {guess}");
            assert!(costs[0] <= 16 * EDITS, "{what}, a guess: {guess}: {costs:?}");
        }
    }
}

/// What had nothing to do with an edit when it came does once somebody else says more: the first says where a box lies, the second that it hangs on the cart which the edit moved. Red with what
/// an edit didn't get forgotten.
#[test]
fn what_an_edit_didn_t_get_goes_in_once_it_matters() {
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 5.0);
    let mut two = Two([start.clone(), start.clone()]);
    // The edit hangs the box on 30.
    two.happens(100, &edit(&mut b, 100, hangs(BOX, 30)));
    let mut first = start.clone();
    first.insert(oid(TABLE), Transform::at(at(3.0))).expect("moved");
    let a = two.hears(&first, &[TABLE], keys.key(1), 90);
    assert_eq!(a.judged, 0, "it has nothing to do with the table");
    // Somebody else has 30 on the table.
    let mut second = start.clone();
    assert!(second.reparent_for_test(oid(30), Some(oid(TABLE))), "hung");
    second.insert(oid(30), Transform::local([2.0, 0.0, 0.0])).expect("placed");
    let a = two.hears(&second, &[30], keys.key(2), 95);
    assert_eq!(a.judged, 1);
    assert_eq!(x_of(&two.0[0], BOX), 1_000.0, "it stays where it was in the world");
    let t = two.0[0].store().get::<Transform>(oid(BOX)).copied().expect("it is here");
    assert_eq!(t.pos[0], 995.0, "by where the table is as the first one said");
}

/// Words as of 100 and 120, and edits at 90, 110 and 130 on the same box: the edit at 90 gets neither, that at 110 the first, and that at 130 both, each as the edits before it left it. Red with
/// one list for all edits.
#[test]
fn each_edit_gets_what_was_said_as_of_its_frame_or_before() {
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let start = world(&keys);
    let mut two = Two([start.clone(), start.clone()]);
    for (f, op) in [(90, moves(TABLE, 1.0)), (110, hangs(TABLE, CART)), (130, off(TABLE))] {
        two.happens(f, &edit(&mut b, f, op));
    }
    let mut real = start;
    real.insert(oid(TABLE), Transform::at(at(1.0))).expect("moved");
    real.insert(oid(CART), Transform::at(at(1_100.0))).expect("moved");
    let a = two.hears(&real, &[CART, BOX], keys.key(1), 100);
    assert_eq!(a.judged, 2, "not the one at 90");
    assert!(real.reparent_for_test(oid(TABLE), Some(oid(CART))), "hung");
    real.insert(oid(TABLE), Transform::local([-1_099.0, 0.0, 0.0])).expect("placed");
    real.insert(oid(CART), Transform::at(at(1_200.0))).expect("moved");
    let a = two.hears(&real, &[CART, BOX, TABLE], keys.key(1), 120);
    assert_eq!(a.judged, 1);
    assert_eq!(x_of(&two.0[0], TABLE), 101.0);
}

/// A model was deleted, and only the news say that a lamp had been hung on it before and went as well. Then somebody brings it back: the lamp comes with it. Red with only what is noted as asked for.
#[test]
fn what_went_with_it_by_the_news_comes_back_with_it() {
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 5.0);
    makes(&mut start, &keys, 31, None, 6.0);
    all_is_here(&mut start);
    let gone = edit(&mut b, 100, Op::Delete { id: Target::Existing(oid(30)) });
    let mut two = Two([start.clone(), start.clone()]);
    two.happens(100, &gone);
    two.happens(140, &edit(&mut b, 140, Op::Undelete { id: oid(30) }));
    let mut real = start;
    assert!(real.reparent_for_test(oid(31), Some(oid(30))), "hung");
    real.insert(oid(31), Transform::local([1.0, 0.0, 0.0])).expect("placed");
    let _ = real.apply_edit(Frame(100), &gone);
    assert!(!is_there(&real, 30) && !is_there(&real, 31));
    let a = two.hears(&real, &[31], keys.key(1), 120);
    assert_eq!(a.judged, 1);
    assert!(is_there(&two.0[0], 30) && is_there(&two.0[0], 31));
}

/// Somebody takes the cart, a copy here, off what it hung on, so what they made of it is a guess. By the news alone a lamp hangs on it: that is one as well. Red with only what the edit wrote taken from
/// its world.
#[test]
fn what_hangs_by_the_news_on_what_became_a_guess_is_one() {
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    makes(&mut start, &keys, 31, None, 6.0);
    let mut two = Two([start.clone(), start.clone()]);
    two.happens(100, &edit(&mut b, 100, hangs(TABLE, CART)));
    two.happens(110, &edit(&mut b, 110, moves(TABLE, 4.0)));
    let mut came = start;
    assert!(came.reparent_for_test(oid(31), Some(oid(TABLE))), "hung");
    came.insert(oid(31), Transform::local([1.0, 0.0, 0.0])).expect("placed");
    let a = two.hears(&came, &[31], keys.key(1), 90);
    assert_eq!(a.judged, 2);
    let open = &two.0[0].open().things;
    assert!(open.contains_key(&oid(TABLE)) && open.contains_key(&oid(31)), "{open:?}");
}

/// A script gets a new version, and one thing with its data is only in the news: its data goes on under that version as well. Red with a script's edit judged only if something it named is news.
#[test]
fn a_script_s_new_version_takes_over_what_only_the_news_have() {
    use pe_sim::{ComponentDesc, FieldDesc, FieldKind};
    use pe_world::edit::AssetTarget;
    use pe_world::script::{pack_source, script_component_id, tag_desc};
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let source = |n: u8| -> Bytes { pack_source(&[("src/lib.rs", &[b'/', b'/', n][..])]).expect("packs").into() };
    let v = |s: &Bytes| pe_core::Hash(pe_world::BlobRef::of(s).hash);
    let lamp = |s: &Bytes| {
        let on = vec![FieldDesc::new("on", FieldKind::U32, 0, 1)];
        ComponentDesc::new(script_component_id(&v(s), "Lamp", on.clone()).expect("an id"), "Lamp", on).expect("fits")
    };
    let commit = |b: &mut EntryBuilder, f, to, base, s: &Bytes| {
        let h = pe_core::Hash([1; 32]);
        let op = Op::commit_script(to, base, s.clone(), h, h, h, f).as_local();
        does(b, f, vec![Op::Register { components: vec![tag_desc(&v(s)), lamp(s)], modes: vec![] }, op])
    };
    let (one, two_) = (source(b'1'), source(b'2'));
    let mut start = world(&keys);
    makes(&mut start, &keys, 31, None, 6.0);
    let done = start.apply_edit(Frame(1), &commit(&mut b, 1, AssetTarget::New(0), None, &one));
    let (asset, version) =
        start.modules().iter().next().map(|(a, m)| (*a, m.version)).unwrap_or_else(|| panic!("{done:?}"));
    let mut two = Two([start.clone(), start.clone()]);
    two.happens(100, &commit(&mut b, 100, AssetTarget::Existing(asset), Some(version), &two_));
    let mut came = start;
    let row = Row { component: lamp(&one).id(), instance: 0, bytes: 1u32.to_le_bytes().to_vec() };
    let done = came.apply_edit(Frame(80), &does(&mut b, 80, vec![Op::SetRow { id: Target::Existing(oid(31)), row }]));
    assert!(came.store().get_raw(lamp(&one).id(), oid(31)).is_some(), "{done:?}");
    let a = two.hears(&came, &[31], keys.key(1), 90);
    assert_eq!(a.judged, 1);
    assert_eq!(two.0[0].store().get_raw(lamp(&two_).id(), oid(31)), Some(&1u32.to_le_bytes()[..]));
}

/// The table hangs on a lamp here, and by what somebody says of the lamp alone, that hangs on the table. Both can't be: whoever puts it in hears which one, and it isn't put in. With both of them, it goes
/// in. Red if it goes in alone: then each hangs on the other, and whoever goes up from one of them never comes to an end.
#[test]
fn nothing_comes_to_hang_on_itself() {
    let keys = TestKeys::new(3, 4);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 5.0);
    let (mut w, mut came) = (start.clone(), start);
    assert!(w.reparent_for_test(oid(TABLE), Some(oid(30))) && came.reparent_for_test(oid(30), Some(oid(TABLE))));
    let up = |w: &World| [TABLE, 30].map(|x| w.store().parent(oid(x)));
    assert_eq!(w.rings_with(&came, &[oid(30)].into()).into_keys().collect::<Vec<_>>(), [oid(30)]);
    assert!(w.put_in(&came, &[oid(30)].into()).is_err());
    assert_eq!(up(&w), [Some(oid(30)), None]);
    assert!(w.rings_with(&came, &[oid(30), oid(TABLE)].into()).is_empty());
    w.put_in(&came, &[oid(30), oid(TABLE)].into()).expect("the same registry");
    assert_eq!(up(&w), [None, Some(oid(TABLE))]);
}

/// A place is a guess only for two things that were in it, and one of them goes in anew. Whoever knows the other as well still knows all that the place waits for; whoever doesn't, no more. Red with that
/// asked only of where it comes from.
#[test]
fn a_place_goes_on_waiting_for_what_is_known_to_have_lain_there() {
    let keys = TestKeys::new(3, 4);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 5.0);
    let cell = start.places().cell(oid(30)).expect("a cell");
    assert_eq!(start.places().cell(oid(TABLE)), Some(cell));
    let mut both = start.clone();
    both.mark_open([oid(30), oid(TABLE)], Frame(50));
    assert!(both.open().visited.contains(&cell));
    let is_only_for_them = |mut w: World| {
        w.put_in(&both, &[oid(TABLE)].into()).expect("the same registry");
        assert!(w.open().cells.contains_key(&cell));
        w.open().visited.contains(&cell)
    };
    assert!(is_only_for_them(both.clone()));
    assert!(!is_only_for_them(start));
}

/// Players say where things are again and again, and the edits since don't keep every such answer: only what no newer one has. Red if they all stay.
#[test]
fn what_an_edit_didn_t_get_doesn_t_pile_up() {
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 5.0);
    makes(&mut start, &keys, 31, None, 6.0);
    let mut two = Two([start.clone(), start.clone()]);
    two.happens(100, &edit(&mut b, 100, moves(TABLE, 1.0)));
    two.happens(110, &edit(&mut b, 110, moves(30, 7.0)));
    let left = |w: &World| -> Vec<usize> { w.edits_from(Frame(0)).map(Edit::left_out).collect() };
    let mut came = start;
    for n in 0..20u64 {
        for x in [30, 31] {
            came.insert(oid(x), Transform::at(at(10.0 + (n + x as u64) as f64))).expect("moved");
        }
        two.hears(&came, &[30, 31], keys.key(1), 60 + n);
        assert_eq!(left(&two.0[0]), [1, 1], "after {} answers", n + 1);
    }
    // This one has only 31, so what the last one said of 30 stays.
    two.hears(&came, &[31], keys.key(1), 90);
    assert_eq!(left(&two.0[0])[0], 2);
}

/// Two things with a shape come with the news, and with them an edit's own is one too many for that place: it is refused, though they have nothing to do with it. Red with each edit getting only what
/// concerns it also close to a limit.
#[test]
fn close_to_a_limit_an_edit_gets_everything() {
    use pe_world::components::{Collider, Limits, ids, shape_kind};
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 5.0);
    start.set_limits(oid(30), Limits { max_shapes: 2 }).expect("its limits");
    let t = Transform::at(at(5.0));
    let place = Row { component: pe_sim::ComponentId::TRANSFORM, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
    let solid = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
    let solid = Row { component: ids::COLLIDER, instance: 0, bytes: bytemuck::bytes_of(&solid).to_vec() };
    let make = |b: &mut EntryBuilder, f| {
        let rows = vec![place.clone(), solid.clone()];
        does(b, f, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows }])
    };
    let shapes = |w: &World| w.store().count(ids::COLLIDER);
    let mut came = start.clone();
    for f in [70, 80] {
        let done = came.apply_edit(Frame(f), &make(&mut b, f));
        assert_eq!(shapes(&came) as u64, (f - 60) / 10, "{done:?}");
    }
    let mut two = Two([start.clone(), start]);
    two.happens(100, &make(&mut b, 100));
    assert_eq!(shapes(&two.0[0]), 1);
    let news: Vec<u128> = came.made_since(&two.0[0]).iter().map(|x| x.to_u128()).collect();
    assert_eq!(news.len(), 2);
    two.hears(&came, &news, keys.key(1), 90);
    assert_eq!(shapes(&two.0[0]), 2, "the third is refused");
}

/// Somebody deletes a thing, and somebody else hangs the table on it: that fails, as it is gone. By the news its place is a guess, since something else there is, so nobody knows whether it was gone, and what
/// became of the table is a guess as well. Red without the marks of the places in which an edit's things lie or lay.
#[test]
fn whether_a_place_is_a_guess_comes_with_the_news_too() {
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    makes(&mut start, &keys, 30, None, 100.0);
    makes(&mut start, &keys, 31, None, 100.0);
    let cell = start.places().cell(oid(30)).expect("a cell");
    assert_eq!(start.places().cell(oid(31)), Some(cell));
    let mut two = Two([start.clone(), start.clone()]);
    two.happens(100, &edit(&mut b, 100, Op::Delete { id: Target::Existing(oid(30)) }));
    two.happens(110, &edit(&mut b, 110, hangs(TABLE, 30)));
    assert!(!two.0[0].open().things.contains_key(&oid(TABLE)));
    let mut came = start;
    came.insert(oid(TABLE), Transform::at(at(1.0))).expect("moved");
    came.open_cells([cell].into(), Frame(80));
    two.hears(&came, &[31, TABLE], keys.key(1), 90);
    assert!(two.0[0].open().things.contains_key(&oid(TABLE)), "{:?}", two.0[0].open());
}

/// Somebody copies a large wall onto a house, and then it turns out that the wall was deleted before, so there was nothing to copy. The house itself is no news. It is as small as for everybody else then: in a
/// world in which that copy was never made. Red with a part that the news say doesn't exist taken for one that isn't here.
#[test]
fn a_house_is_small_again_without_the_wall_that_was_never_copied() {
    use pe_world::components::{Collider, shape_kind};
    const WALL: u128 = 31;
    let keys = TestKeys::new(3, 4);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut start = world(&keys);
    for (id, x, size) in [(30, 100.0, 0.25), (WALL, 300.0, 64.0)] {
        makes(&mut start, &keys, id, None, x);
        let shape = Collider { kind: shape_kind::BOX, size: [size; 3], ..Collider::default() };
        start.insert(oid(id), shape).expect("a shape");
    }
    let small = start.places().cell(oid(30)).expect("a cell");
    let mut two = Two([start.clone(), start.clone()]);
    let (of, id) = (pe_world::edit::copied_mark(&[oid(WALL)]), |x| Target::Existing(oid(x)));
    two.happens(
        100,
        &edit(&mut b, 100, Op::Copy { source: id(WALL), new: 0, parent: id(30), index: None, size: 1, of }),
    );
    assert_ne!(two.0[0].places().cell(oid(30)), Some(small), "it tests nothing");
    let mut came = start;
    let mut other = EntryBuilder::new(&keys, 0);
    happens(&mut came, 80, &edit(&mut other, 80, Op::Delete { id: id(WALL) }));
    assert!(!came.store().exists(oid(WALL)));
    // How the house was later, so that nobody says it again for the edit.
    two.hears(&came, &[30], keys.key(1), 110);
    let a = two.hears(&came, &[WALL], keys.key(1), 90);
    assert!(a.differed == 1 && !a.ids.contains(&oid(30)), "it tests nothing: {:?}", a.ids);
    for w in &two.0 {
        assert_eq!((w.alone().len(), w.places().cell(oid(30))), (0, Some(small)));
        assert_eq!(w.root_hash(D), came.root_hash(D));
    }
}

/// All kinds of edits on things that hang on each other, and words on some of them, as of any frame and in any order, with edits in between: each edit with only what concerns it comes to the same
/// as all of them with everything. Red with any of the ways to find what concerns an edit left out.
#[test]
fn only_what_concerns_each_edit_comes_to_the_same_as_everything() {
    let keys = TestKeys::new(3, 4);
    let mut seed = 11u64;
    let mut roll = move |n: u64| {
        // xorshift: the same numbers on every machine.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    use pe_world::components::{Collider, ids, shape_kind};
    const THINGS: [u128; 9] = [CART, BOX, TABLE, 30, 31, 32, 33, 34, 35];
    let shape = |n: u64| Collider { kind: shape_kind::BOX, size: [0.25 * (1 << n) as f32; 3], ..Collider::default() };
    let (mut judged, mut differed, mut words, mut again) = (0, 0, 0, 0);
    // Things that are certain only in the one, and only in the other, after each word.
    let mut certain = [0; 2];
    for _ in 0..400 {
        let mut b = EntryBuilder::new(&keys, 0);
        let mut start = world(&keys);
        if roll(2) == 0 {
            all_is_here(&mut start);
        }
        for id in 30..36 {
            let on = (roll(2) == 0).then(|| THINGS[roll(u64::try_from(id - 27).expect("few")) as usize]);
            makes(&mut start, &keys, id, on, roll(50) as f64);
            // What has a shape is one thing with all that hangs below it.
            if roll(2) == 0 {
                start.insert(oid(id), shape(roll(6))).expect("a shape");
            }
        }
        // What this machine works out itself: no word counts for it, and if an edit comes out differently for one of them, all of it has to be stepped again.
        let runs: Vec<u128> = (0..roll(3)).map(|_| THINGS[roll(9) as usize]).collect();
        let mut two = Two([start.clone(), start.clone()]);
        let mut real = start;
        let mut said: Vec<(u64, World)> = Vec::new();
        for f in (10u64..150).step_by(5) {
            // Others move, hang and take off things, and this world doesn't know of it.
            for _ in 0..roll(3) {
                let x = oid(THINGS[roll(9) as usize]);
                if !real.store().exists(x) {
                    continue;
                }
                let on = oid(THINGS[roll(9) as usize]);
                if roll(3) == 0 && real.store().exists(on) && !real.with_all_below([x]).contains(&on) {
                    // What lies a kilometre out can't hang on anything without being moved.
                    let _ = real.reparent_for_test(x, Some(on));
                }
                let to = roll(400) as f64;
                let t = match real.store().parent(x) {
                    Some(_) => Transform::local([to, 0.0, 0.0]),
                    None => Transform::at(at(to)),
                };
                real.insert(x, t).expect("moved");
                if roll(6) == 0 {
                    real.insert(x, shape(roll(6))).expect("another shape");
                }
            }
            said.push((f, real.clone()));
            let [x, on] = [(); 2].map(|()| THINGS[roll(9) as usize]);
            let some = Target::Existing(oid(x));
            let t = Transform::local([roll(9) as f64, 0.0, 0.0]);
            let local =
                Row { component: pe_sim::ComponentId::TRANSFORM, instance: 0, bytes: bytemuck::bytes_of(&t).to_vec() };
            let op = match roll(11) {
                0 | 1 => off(x),
                2 | 3 => hangs(x, on),
                4 => Op::Delete { id: some },
                5 | 6 => Op::Undelete { id: oid(x) },
                7 => Op::Create { new: 0, parent: some, index: None, rows: vec![local] },
                8 => {
                    let of = two.0[0].copied_with(oid(x), 100);
                    let (size, of) = (of.len() as u32, pe_world::edit::copied_mark(&of));
                    Op::Copy { source: some, new: 0, parent: Target::Existing(oid(on)), index: None, size, of }
                }
                9 => {
                    let bytes = bytemuck::bytes_of(&shape(roll(6))).to_vec();
                    Op::SetRow { id: some, row: Row { component: ids::COLLIDER, instance: 0, bytes } }
                }
                _ => Op::SetRow { id: some, row: local },
            };
            let e = edit(&mut b, f, op);
            let _ = real.apply_edit(Frame(f), &e);
            two.happens(f, &e);
            for _ in 0..roll(3) {
                let (at, came) = &said[roll(said.len() as u64) as usize];
                // All of one thing: what hangs together lies in one place, and whoever says something of that says all of it.
                let mut top = oid(THINGS[roll(9) as usize]);
                while let Some(up) = came.store().parent(top) {
                    top = up;
                }
                let of_it = all_of(&[came], &[top.to_u128()]);
                let who = keys.key(1 + roll(3) as usize);
                let (a, _) = two.hears_with(came, &of_it, who, *at, &runs);
                (judged, differed, words) = (judged + a.judged, differed + a.differed, words + 1);
                again += usize::from(a.back_to.is_some());
                let [one, all] = [0, 1].map(|n| &two.0[n].open().things);
                certain[0] += all.keys().filter(|x| !one.contains_key(x)).count();
                certain[1] += one.keys().filter(|x| !all.contains_key(x)).count();
            }
        }
    }
    println!(
        "{words} words, {judged} edits judged again, {differed} came out differently, {again} for what runs here; certain in one of the two alone: {certain:?}"
    );
    // The numbers are always the same. The one thing that is certain only where each edit gets what concerns it (7 words long) was known before the word, too, and the word leaves nothing open: the other
    // world brings back from an old state of an edit that it lay elsewhere then. What is a guess only there is asked for once more. Red with 23 there: what would hang on itself in an edit's world and
    // stayed out came back from it as it was before the word.
    assert!(certain[0] <= 7 && certain[1] <= 9, "{certain:?}");
    assert!(differed > 2_000 && again > 50, "it tests little: {words} words, {judged}, {differed}, {again}");
}

/// (Point 30, @chunks-reviewer) What a first list costs that says "the same" of all there is, at 1,000 and at 4,000 crates at rest: the first hash of each named place is taken on the game's own thread, and the world is kept.
/// All are compared only if every one has another digest as its frame is stepped again.
#[test]
#[ignore = "a measurement: cargo test --release -p pe-world --test far what_a_list_costs -- --ignored --nocapture"]
fn what_a_list_costs_that_says_the_same_of_everything() {
    use pe_world::components::{BodyState, Collider, RigidBody};
    for (n, apart) in [(1_000, 1.0), (4_000, 1.0), (4_000, 20.0)] {
        let keys = TestKeys::new(3, 1);
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        give_range(&mut w);
        for i in 0..n {
            let id = oid(1_000 + i);
            let spot = Offset([(i % 64) as f64 * apart, 0.5, (i / 64) as f64 * apart]);
            w.create(id, None, keys.key(0), GENESIS).expect("made");
            w.insert(id, Transform::at(Pos::ORIGIN.checked_add(spot).expect("in range"))).expect("placed");
            w.insert(id, RigidBody::DYNAMIC_DEFAULT).expect("a body");
            w.insert(id, Collider::default()).expect("a shape");
            w.insert(id, BodyState::default()).expect("a state");
        }
        w.refresh_tree_cache();
        let places = w.places();
        let cells: BTreeSet<CellKey> = (0..n).filter_map(|i| places.cell(oid(1_000 + i))).collect();
        let time = |f: &dyn Fn()| {
            let mut all: Vec<f64> = (0..21)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            all.sort_by(f64::total_cmp);
            (all[10], all[20])
        };
        let first = time(&|| drop(std::hint::black_box(w.hash_of_each(&cells))));
        let was = w.clone();
        let second = time(&|| drop(std::hint::black_box(w.places_that_differ(&was, cells.iter().copied()))));
        let cloned = time(&|| drop(std::hint::black_box(w.clone())));
        println!(
            "{n} crates {apart} m apart in {} places: the first hash {:.2} ms (most {:.2}), all compared {:.2} ms (most {:.2}), kept in {:.3} ms",
            cells.len(),
            first.0,
            first.1,
            second.0,
            second.1,
            cloned.0
        );
    }
}
