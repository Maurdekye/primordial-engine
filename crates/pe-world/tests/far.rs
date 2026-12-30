//! What others say of the places they are in goes in, and the edits since are judged again on it (`pe_world::far`).

use std::sync::Arc;

use bytes::Bytes;
use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, SignedEntry};
use pe_sim::Transform;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::far::{Again, Edit, Edits};
use pe_world::here::{CellState, Here, Known};
use pe_world::stage_part::Others;
use pe_world::test_util::give_range;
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
