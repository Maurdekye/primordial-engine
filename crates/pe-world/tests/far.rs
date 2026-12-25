//! What others say of the places they are in goes in, and the edits since are judged again on it (`pe_world::far`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;
use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Held, Membership, Outcome, SetStanding, SignedEntry, gov_place};
use pe_sim::Transform;
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::far::{Again, Edit, Edits};
use pe_world::here::{CellState, Here, Known};
use pe_world::stage_part::Others;
use pe_world::test_util::give_range;
use pe_world::{BlobStore, Claim, GENESIS, Input, World, perm};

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
struct TheCart {
    cell: CellKey,
    /// Somebody who was there still owes their word on it, since this frame.
    owes: Option<Frame>,
}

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
        *cell == self.cell
    }
    fn around(&self, _: Pos, _: f32) -> bool {
        false
    }
    fn right(&self, cell: &CellKey, since: Frame, all: Frame, _: &BTreeMap<MemberKey, Frame>) -> Frame {
        self.owes.filter(|_| *cell == self.cell).map_or(all, |f| f.min(all)).max(since)
    }
    fn owed(&self, _: Frame, _: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
        self.owes
    }
}

/// Everything is right as of `all`, but for the cart's place: somebody was there after their last word, which is as of `word`.
fn is_owed(w: &mut World, word: u64, all: u64) {
    let [cell, of_table] = [CART, TABLE].map(|x| w.places().cell(oid(x)).expect("a cell"));
    let mut here = w.here().clone();
    here.set(of_table, Known { state: CellState::Whole { since: Frame(10) }, within: true });
    w.set_here(here);
    w.set_others(Some(Arc::new(TheCart { cell, owes: Some(Frame(word)) })));
    w.all_right_as_of(Frame(all));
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
    w.set_others(Some(Arc::new(TheCart { cell, owes: None })));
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
    let newer: Vec<u128> = ids.iter().copied().filter(|&x| w.counts_instead(oid(x), &who, Frame(f), false)).collect();
    let a = of(w, came, &newer, f, &[]);
    w.put_in(&a.world, &a.ids).expect("the same registry");
    w.has_edits(Arc::clone(&a.edits));
    w.rows_are_as_of(newer.iter().map(|&x| oid(x)), who, Frame(f));
    a
}

fn hangs(id: u128, on: u128) -> Op {
    Op::Reparent { id: Target::Existing(oid(id)), parent: Target::Existing(oid(on)), index: None, keep_world: true }
}

/// Two were apart, and neither was near the table or the cart. Each moved the table, and one of them took the box off the cart, which somebody else had moved who is gone: only A was told how.
/// Afterwards both sides' edits are done again on each one's copy, in the order they count in. The table is right for both and alike. The box is off the cart for both, a guess where each has the cart;
/// and the answer that says where the cart was puts it right for both, also for the one who never had that edit. Red with only one's own edits, and with those of the others not kept.
#[test]
fn what_both_sides_edited_where_nobody_was_is_there_for_both() {
    let keys = TestKeys::new(3, 3);
    let (mut a, mut b) = (EntryBuilder::new(&keys, 0), EntryBuilder::new(&keys, 1));
    let mut start = world(&keys);
    start.set_member(keys.key(1), perm::EDITOR);
    let as_a = [(100, edit(&mut a, 100, moves(TABLE, 3.0))), (105, edit(&mut a, 105, moves(TABLE, 4.0)))];
    let as_b = [(103, edit(&mut b, 103, moves(TABLE, 5.0))), (120, edit(&mut b, 120, off(BOX)))];
    let mut log: Vec<(Frame, &SignedEntry)> = as_a.iter().chain(&as_b).map(|(f, e)| (Frame(*f), e)).collect();
    log.sort_by_key(|(f, _)| *f);
    let mut ends = Vec::new();
    for (own, cart) in [(&as_a, 1_010.0), (&as_b, 1_000.0)] {
        let parted = cart_at(&start, cart);
        let (mut w, mut states) = (parted.clone(), BTreeMap::from([(Frame(90), parted.clone())]));
        for (f, e) in own {
            let _ = happens(&mut w, *f, e);
            states.insert(Frame(f + 1), w.clone());
        }
        let own: BTreeMap<Frame, &World> = states.iter().map(|(f, w)| (*f, w)).collect();
        let until = [Frame(104), Frame(200)].into();
        let done = World::edited_apart(&own, &BTreeMap::new(), log.iter().copied(), &BTreeSet::new(), &until);
        let done = done.expect("the same registry");
        let then = done[&Frame(104)].world.as_ref().expect("something was done by then");
        assert_eq!(x_of(then, TABLE), 5.0, "as of a frame on the way");
        // Only somebody at the cart knows more of that; the table's place is right.
        let last = done[&Frame(200)].world.as_ref().expect("something was done");
        let right = [&parted, &w, last].iter().filter_map(|w| w.places().cell(oid(TABLE))).collect();
        w.put_edited(&done[&Frame(200)], &right, Frame(200)).expect("the same registry");
        assert_eq!((x_of(&w, TABLE), x_of(&w, BOX)), (4.0, cart), "in the order they count in, on this copy");
        assert!(!w.open().things.contains_key(&oid(TABLE)), "nobody was there: it is certain");
        assert_eq!(w.open().things.get(&oid(BOX)), Some(&Frame(120)), "it went by an old cart");
        let table = w.places().cell(oid(TABLE)).expect("a cell");
        assert_eq!(w.as_of(&table), Some(Frame(200)));
        assert_eq!(w.edits_from(Frame(0)).count(), 4, "each once");
        ends.push(w);
    }
    for w in &mut ends {
        let came = cart_at(&start, 1_070.0);
        assert_eq!(goes_in(w, &came, &[CART], keys.key(1), 110).judged, 1);
        assert_eq!((x_of(w, CART), x_of(w, BOX), x_of(w, TABLE)), (1_070.0, 1_070.0, 4.0));
    }
}

/// An admin clears away what key 0 made: the table, and the cart with the box. It is kept like an edit.
fn clears(w: &mut World, by: &mut EntryBuilder, keys: &TestKeys, f: u64) {
    let e = by.next(Class::Input, Frame(f), Bytes::from(Input::Clear { maker: keys.key(0) }.encode()));
    w.begin_edit();
    let before = w.clone();
    let said = w.apply_input(Frame(f), &e).0;
    assert!(matches!(said, Outcome::Applied { .. }), "{said:?}");
    w.keep_edit(Frame(f), &e, before);
}

/// (@engine-architect, @world-model) An admin clears away what a guest made. Ben is at the cart and holds the box on it, or somebody else's lamp hangs there that only he knows of: so the cart stays
/// for him. Where it is only a copy it goes, and with it the box; but that is a guess, and the newest state of the place is wanted. The answer from before the clear puts it right, and so does one from
/// after it. Without any of this it is gone for good, whatever is said of it. What went here is certain all the while. Red with the clear not kept, with its things not noted, and with all of it a guess.
#[test]
fn what_somebody_holds_far_away_stays_when_its_maker_s_things_are_cleared() {
    const LAMP: u128 = 12;
    let keys = TestKeys::new(3, 3);
    let of_ben = |held: bool, lamp: bool| {
        let mut w = world(&keys);
        w.set_member(keys.key(1), perm::EDITOR | perm::ADMIN);
        if held {
            let claim = Claim { hand: oid(900), member: keys.key(2), since: Frame(40), until: Frame(9_000) };
            w.set_claim(oid(BOX), claim).expect("held");
        }
        if lamp {
            w.create(oid(LAMP), Some(oid(BOX)), keys.key(2), GENESIS).expect("made");
            w.insert(oid(LAMP), Transform::local([0.0, 1.0, 0.0])).expect("placed");
        }
        w
    };
    for (held, lamp) in [(true, false), (false, true), (false, false)] {
        let stays = held || lamp;
        let mut admin = EntryBuilder::new(&keys, 1);
        let mut w = of_ben(false, false);
        let cell = w.places().cell(oid(CART)).expect("a cell");
        clears(&mut w, &mut admin, &keys, 50);
        assert!([CART, BOX, TABLE].iter().all(|x| !w.store().exists(oid(*x))), "by this copy nobody holds any of it");
        assert_eq!(w.wants_newest().get(&cell), Some(&Frame(50)));
        let things = &w.open().things;
        assert!(things.contains_key(&oid(BOX)) && !things.contains_key(&oid(TABLE)), "{things:?}");

        let is_right = |w: &World, what: &str| {
            for x in [CART, BOX] {
                assert_eq!(w.store().exists(oid(x)), stays, "{what}, held {held}, lamp {lamp}: {x}");
            }
            assert!(!w.store().exists(oid(TABLE)), "{what}: that was here");
            assert_eq!(w.store().exists(oid(LAMP)), lamp, "{what}");
            assert_eq!(w.claims().any(|(x, _)| x == oid(BOX)), held, "{what}");
        };
        // How it is for Ben, who had it right all along.
        let before = of_ben(held, lamp);
        let mut after = before.clone();
        clears(&mut after, &mut EntryBuilder::new(&keys, 1), &keys, 50);
        let named: &[u128] = if lamp { &[CART, BOX, LAMP] } else { &[CART, BOX] };
        let mut early = w.clone();
        assert_eq!(goes_in(&mut early, &before, named, keys.key(2), 45).judged, 1);
        is_right(&early, "from before it");
        if stays {
            // An answer from after it has nothing of it judged again.
            let mut late = w.clone();
            assert_eq!(goes_in(&mut late, &after, named, keys.key(2), 55).judged, 0);
            is_right(&late, "from after it");
        }
    }
}

/// The guest had made something at the far place that this machine never heard of. The answer from before the clear brings it, and it goes all the same. Red with a clear judged again only for what it
/// found here.
#[test]
fn what_a_guest_made_unheard_goes_too_when_the_answer_brings_it() {
    const VASE: u128 = 13;
    let keys = TestKeys::new(3, 3);
    let mut w = world(&keys);
    w.set_member(keys.key(1), perm::EDITOR | perm::ADMIN);
    let mut before = w.clone();
    before.create(oid(VASE), None, keys.key(0), GENESIS).expect("made");
    before.insert(oid(VASE), Transform::at(at(1_002.0))).expect("placed");
    clears(&mut w, &mut EntryBuilder::new(&keys, 1), &keys, 50);
    assert_eq!(goes_in(&mut w, &before, &[VASE], keys.key(2), 45).judged, 1);
    assert!(!w.store().exists(oid(VASE)));
}

/// While they are apart one of them is told that the cart was moved. That counts for an edit after it, and what an edit of the other side did before stays, though none of one's own states has that.
/// What an edit did where somebody was isn't done again, though the edit is kept for a later answer. Red with all of it done on the state from the parting, and with each on one's own state alone.
#[test]
fn what_came_meanwhile_counts_for_the_edits_after_it() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let start = world(&keys);
    let told = cart_at(&start, 1_015.0);
    let own = BTreeMap::from([(Frame(50), &start), (Frame(90), &told)]);
    let entries =
        [(80, edit(&mut b, 80, moves(TABLE, 2.0))), (90, edit(&mut b, 90, off(BOX)))].map(|(f, e)| (Frame(f), e));
    let log = || entries.iter().map(|(f, e)| (*f, e));
    let at = [Frame(200)].into();
    let done = World::edited_apart(&own, &BTreeMap::new(), log(), &BTreeSet::new(), &at).expect("the same registry");
    let w = done[&Frame(200)].world.as_ref().expect("something was done");
    assert_eq!((x_of(w, TABLE), x_of(w, BOX)), (2.0, 1_015.0));
    let busy =
        [CART, BOX].iter().flat_map(|&x| [&start, &told, w].map(|w| w.places().cell(oid(x)))).flatten().collect();
    let done = World::edited_apart(&own, &BTreeMap::new(), log(), &busy, &at).expect("the same registry");
    assert_eq!(done[&Frame(200)].ids, [oid(TABLE)].into());
    assert_eq!(done[&Frame(200)].edits.values().flatten().count(), 2);
}

/// (@chunks-reviewer) The cart lies in different places for the two, since only one was told where somebody had brought it who is gone. Taking the box off it is done again wherever it lies here. Red
/// with only what lies in the places that its author named.
#[test]
fn an_edit_is_done_again_wherever_its_thing_lies_here() {
    let keys = TestKeys::new(3, 2);
    let e = edit(&mut EntryBuilder::new(&keys, 0), 100, off(BOX));
    let start = world(&keys);
    let mut w = cart_at(&start, 9_000.0);
    let cell = |w: &World| w.places().cell(oid(CART));
    assert_ne!(cell(&start), cell(&w), "it tests nothing");
    let own = BTreeMap::from([(Frame(90), &w)]);
    let at = [Frame(200)].into();
    let done = World::edited_apart(&own, &BTreeMap::new(), [(Frame(100), &e)], &BTreeSet::new(), &at);
    let done = done.expect("the same registry").remove(&Frame(200)).expect("asked for");
    w.put_edited(&done, &BTreeSet::new(), Frame(200)).expect("the same registry");
    assert_eq!((w.store().parent(oid(BOX)), x_of(&w, BOX)), (None, 9_000.0));
    assert_eq!(w.edits_from(Frame(0)).count(), 1);
}

/// (@chunks-reviewer) Something new put down in a place that is old read nothing of it: it is right from the start, and no guess that nobody would ever end. And the box off the old cart is a guess even
/// if it comes to lie in a place that is right. Red with a guess made of all that lies in an old place, and of nothing else.
#[test]
fn what_an_edit_made_is_a_guess_only_if_it_went_by_something_old() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let put = Row {
        component: pe_sim::ComponentId::TRANSFORM,
        instance: 0,
        bytes: bytemuck::bytes_of(&Transform::at(at(1_000.0))).to_vec(),
    };
    let new = edit(&mut b, 100, Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![put] });
    let taken = edit(&mut b, 110, off(BOX));
    let mut w = world(&keys);
    let own = BTreeMap::from([(Frame(90), &w)]);
    let log = [(Frame(100), &new), (Frame(110), &taken)];
    let until = [Frame(200)].into();
    let done = World::edited_apart(&own, &BTreeMap::new(), log, &BTreeSet::new(), &until);
    let done = done.expect("the same registry").remove(&Frame(200)).expect("asked for");
    let last = done.world.as_ref().expect("something was done");
    let right = last.places().cell(oid(BOX)).into_iter().collect();
    let made: Vec<ObjectId> = done.ids.iter().copied().filter(|x| !w.store().exists(*x)).collect();
    w.put_edited(&done, &right, Frame(200)).expect("the same registry");
    assert_eq!(made.len(), 1);
    assert!(w.store().exists(made[0]));
    assert_eq!(w.open().things.keys().copied().collect::<Vec<_>>(), [oid(BOX)]);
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
/// says it once more has corrected themselves. Red with the first one that comes.
#[test]
fn which_of_two_answers_counts_goes_by_neither_s_coming_first() {
    let keys = TestKeys::new(3, 4);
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

/// (@chunks-reviewer) Somebody goes over to a world that began later, and the edits up to then are judged again on what they had alone. A guest's edit was refused; then an
/// admin gave them the right, and their next one counts. It is the same the other way round. The world that they are in now has the roles of today alone. Red with
/// every edit judged by those, and with the roles left as they were at the end of that player's part.
#[test]
fn an_edit_from_the_log_goes_by_what_its_author_was_allowed_then() {
    for (first, then, counts) in
        [(perm::SCRIPT, perm::EDITOR, [false, true]), (perm::EDITOR, perm::SCRIPT, [true, false])]
    {
        let keys = TestKeys::new(3, 3);
        let mut b = [0, 1].map(|m| EntryBuilder::new(&keys, m));
        let mut was = world(&keys);
        was.set_others(None);
        was.set_member(keys.key(0), perm::ADMIN | perm::EDITOR);
        was.set_member(keys.key(1), first);
        let (came, mut now) = (was.clone(), was.clone());
        now.set_member(keys.key(1), then);
        let changes = SetStanding { chosen: Some(Held::of_rights(then)), ..SetStanding::about(keys.key(1)) };
        let entries = [
            edit(&mut b[1], 20, moves(TABLE, 5.0)),
            b[0].next(Class::Protocol, Frame(30), changes.encode()),
            edit(&mut b[1], 40, moves(CART, 1_001.0)),
        ];
        let mut roles = Membership::on(Frame(0), was.gov_for(keys.key(0), None).clone());
        entries.iter().for_each(|e| _ = roles.insert(e));
        let mut log = Edits::new();
        for e in &entries {
            let of =
                was.log_goes_by(e.entry.stamp, std::slice::from_ref(e), &|e| Some(roles.gov_before(&gov_place(e))));
            log.insert(e.entry.stamp, of);
        }
        let is = |w: &World| [x_of(w, TABLE) == 5.0, x_of(w, CART) == 1_001.0];
        assert_eq!(is(&was), counts, "from {first} to {then}");
        let ids = [TABLE, CART].map(oid).into();
        let out = now.judge_again(&came, ids, Frame(10), &log, &|_| false).expect("the same registry");
        assert_eq!(is(&out.world), counts, "from {first} to {then}, with the roles of today");
    }
}

/// Everybody holds the whole domain, so an edit counts from anywhere, also one from the log: of a cart 1 km away from its author, and again once they have gone there. Red with the distance looked
/// at again for the edits of the log.
#[test]
fn an_edit_from_the_log_counts_wherever_its_author_was() {
    let keys = TestKeys::new(3, 3);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut was = world(&keys);
    was.set_others(None);
    was.set_member(keys.key(1), perm::EDITOR);
    pe_world::test_util::stand_at(&mut was, 1, &[(keys.key(0), at(1_000.0)), (keys.key(1), at(0.0))], Frame(0));
    let goes = Input::Present { centres: Centres::of(at(1_000.0), ORDINARY).expect("a place"), jumps: true };
    let entries = [
        edit(&mut b, 100, moves(CART, 1_001.0)),
        b.next(Class::Input, Frame(200), Bytes::from(goes.encode())),
        edit(&mut b, 300, moves(CART, 1_002.0)),
    ];
    let mut lies = Vec::new();
    for e in &entries {
        let of = was.log_goes_by(e.entry.stamp, std::slice::from_ref(e), &|_| None);
        assert_eq!(of.len(), usize::from(e.entry.class == Class::Edit));
        lies.push(x_of(&was, CART));
    }
    assert_eq!(lies, [1_001.0, 1_001.0, 1_002.0]);
}

/// (@design-reviewer) Gus moves his cart, Ana takes the box off it and hangs it below the table, where Gus never was. He leaves, and by the others' words everything is right as of later than
/// that, but for his place. Then his last answer comes, of the cart from before the edit, or of the box from after it: the box is where that says, though the place it lies in is right as of
/// later. Red with the place's frame counted for a guess in it.
#[test]
fn a_guess_that_lies_in_a_right_place_is_put_right_all_the_same() {
    let keys = TestKeys::new(3, 2);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 100, &edit(&mut b, 100, hangs(BOX, TABLE)));
    is_owed(&mut w, 80, 300);
    assert!(w.open().things.contains_key(&oid(BOX)));
    assert_eq!(w.places().cell(oid(BOX)).and_then(|c| w.as_of(&c)), Some(Frame(300)), "it tests nothing");
    let mut of_cart = w.clone();
    goes_in(&mut of_cart, &cart_at(&world(&keys), 1_070.0), &[CART], keys.key(1), 90);
    assert_eq!((x_of(&of_cart, CART), x_of(&of_cart, BOX)), (1_070.0, 1_070.0));
    let mut said = w.clone();
    said.insert(oid(BOX), Transform::local([1_080.0, 1.0, 0.0])).expect("placed");
    goes_in(&mut w, &said, &[BOX], keys.key(1), 200);
    assert_eq!(x_of(&w, BOX), 1_080.0);
}

/// (@design-reviewer) The box had slid on Gus's cart before Ana took it off. His last answer, from before that, has both, and he leaves: nobody says anything of the box again, so it has to come
/// right by that one. Of two that say so as of the same frame the same one counts in either order. Red with a guess taken for right up to the edit that made it one.
#[test]
fn what_moved_before_an_edit_made_it_a_guess_is_put_right_by_an_answer_from_before() {
    let keys = TestKeys::new(3, 3);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let _ = happens(&mut w, 100, &edit(&mut b, 100, hangs(BOX, TABLE)));
    is_owed(&mut w, 80, 300);
    let says = |on: f64| {
        let mut said = cart_at(&world(&keys), 1_070.0);
        said.insert(oid(BOX), Transform::local([on, 1.0, 0.0])).expect("placed");
        said
    };
    let in_order = |all: [(f64, usize); 2]| {
        let mut w = w.clone();
        for (on, who) in all {
            goes_in(&mut w, &says(on), &[CART, BOX], keys.key(who), 90);
        }
        x_of(&w, BOX)
    };
    let mut one = w.clone();
    goes_in(&mut one, &says(0.5), &[CART, BOX], keys.key(1), 90);
    assert_eq!(x_of(&one, BOX), 1_070.5);
    assert!(one.open().things.contains_key(&oid(BOX)), "it tests nothing");
    goes_in(&mut one, &says(0.25), &[CART, BOX], keys.key(1), 85);
    assert_eq!(x_of(&one, BOX), 1_070.5, "an older answer comes later");
    assert_eq!(in_order([(0.5, 1), (0.25, 2)]), in_order([(0.25, 2), (0.5, 1)]));
}

/// (@chunks-reviewer) Everything is right as of 300, but Sam still owes his word since 80. As of 200 he has a crate that a script of his made. It is nowhere here, and comes in. If nobody owes
/// anything it doesn't: it went since. Red with everything right taken for right also where Sam was.
#[test]
fn what_was_made_where_somebody_owes_their_word_comes_in() {
    const CRATE: u128 = 40;
    let keys = TestKeys::new(3, 2);
    let mut w = world(&keys);
    let counts = |w: &World| w.counts_instead(oid(CRATE), &keys.key(1), Frame(200), false);
    assert!(counts(&w), "nobody has said anything yet");
    let mut all = w.clone();
    all.all_right_as_of(Frame(300));
    assert!(!counts(&all));
    is_owed(&mut w, 80, 300);
    assert!(counts(&w));
}

/// (@chunks-reviewer) Ben's answer has the table in its new place, but the edit only named the box, and had nothing to do with it. A later answer, as of before the edit too, says that the box
/// hung on the table all the while. The box is taken off where the table really is. Red with the first answer forgotten for an edit that it had nothing to do with.
#[test]
fn an_answer_counts_for_an_edit_that_has_to_do_with_it_only_later() {
    let keys = TestKeys::new(3, 3);
    let mut b = EntryBuilder::new(&keys, 0);
    let mut w = world(&keys);
    let onto = Op::Reparent {
        id: Target::Existing(oid(BOX)),
        parent: Target::Existing(oid(TABLE)),
        index: None,
        keep_world: false,
    };
    let mut carl = world(&keys);
    let _ = carl.apply_edit(Frame(85), &edit(&mut b, 85, onto));
    assert_eq!(carl.store().parent(oid(BOX)), Some(oid(TABLE)));
    let _ = happens(&mut w, 100, &edit(&mut b, 100, off(BOX)));
    let mut ben = world(&keys);
    ben.insert(oid(TABLE), Transform::at(at(50.0))).expect("placed");
    let first = goes_in(&mut w, &ben, &[TABLE], keys.key(1), 90);
    assert_eq!(first.judged, 0, "it tests nothing");
    goes_in(&mut w, &carl, &[BOX], keys.key(2), 90);
    assert_eq!((w.store().parent(oid(BOX)), x_of(&w, BOX)), (None, 50.0));
}
