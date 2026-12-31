//! The cases by hand. The random worlds are in [`line`].

mod line;

use pe_seams::MemberKey;

use super::*;

const LEVEL: i32 = -6;
/// A cell's width, m.
const WIDE: i64 = 16;
/// A touch, and twice the farthest that a ball moves in a frame.
const STRIP: f64 = 3.0;

fn cell(n: i64) -> CellKey {
    CellKey { level: LEVEL, c: [i128::from(n), 0, 0] }
}

fn pos(x: i64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x as f64, 1.0, 1.0])).expect("in range")
}

fn oid(n: u64) -> ObjectId {
    ObjectId::from_u128(u128::from(n) + 1)
}

fn key(m: u8) -> MemberKey {
    MemberKey([m; 32])
}

fn span(from: u64, to: impl Into<Option<u64>>) -> Span {
    Span::new(Frame(from), to.into().map(Frame))
}

/// What two sides noted by hand, each with all it has in the cells it names: the same on both where nothing else is said.
fn sort_by_hand(without: Option<Rule>, sides: [&Noted; 2]) -> BTreeMap<CellKey, Verdict> {
    let said = sides.map(|n| {
        let of = n.present.iter().map(|(c, _)| *c).chain(n.groups.iter().flat_map(|(cells, _)| cells.iter().copied()));
        let mut n = n.clone();
        for c in of.chain(n.happened.iter().map(|h| h.0)).collect::<Vec<_>>() {
            n.now.entry(c).or_insert(Hash([0; 32]));
        }
        n
    });
    sort_without(without, Frame(10), STRIP, [&said[0], &said[1]])
}

fn sorted(a: &Noted, b: &Noted) -> BTreeMap<i64, Verdict> {
    sort_by_hand(None, [a, b]).into_iter().map(|(c, v)| (c.c[0] as i64, v)).collect()
}

/// From which frame on something the other side did counts, left aside that one side alone was there before that: these cells are
/// then worked out from there in any case ([`where_both_were_from_the_first_thing_one_lacks`]).
fn by_what_they_did(a: &Noted, b: &Noted) -> BTreeMap<i64, Verdict> {
    sort_by_hand(Some(Rule::Presence), [a, b]).into_iter().map(|(c, v)| (c.c[0] as i64, v)).collect()
}

fn again(from: u64) -> Verdict {
    Verdict::Again { from: Frame(from), base: Base::Common }
}

fn wall(id: u64, x: i64, at: u64) -> Change {
    Change { id: oid(id), from: Frame(at), lo: pos(x), hi: pos(x) }
}

#[test]
fn where_only_one_side_was_it_is_right() {
    let a = Noted { present: vec![(cell(1), span(10, None)), (cell(3), span(20, 30))], ..Noted::default() };
    let b = Noted { present: vec![(cell(2), span(12, None)), (cell(3), span(25, 40))], ..Noted::default() };
    let want = [(1, Verdict::From(Side::A)), (2, Verdict::From(Side::B)), (3, again(20))];
    assert_eq!(sorted(&a, &b), want.into());
    let want = [(1, Verdict::From(Side::B)), (2, Verdict::From(Side::A)), (3, again(20))];
    assert_eq!(sorted(&b, &a), want.into(), "the other way round, the same");
}

/// Both were there all the time: right up to the first thing that only one of them did, and if there's none, the same.
#[test]
fn where_both_were_from_the_first_thing_one_lacks() {
    let both = |happened| Noted { present: vec![(cell(1), span(10, None))], happened, ..Noted::default() };
    let seen = (cell(1), Frame(12), Hash([1; 32]));
    let (a, b) = (both(vec![seen]), both(vec![seen, (cell(1), Frame(33), Hash([2; 32]))]));
    assert_eq!(sorted(&a, &b), [(1, again(33))].into());
    assert_eq!(sorted(&a, &a), [(1, Verdict::Same)].into());
    // They differ, and nothing says why: from the start.
    let other = Noted { now: [(cell(1), Hash([9; 32]))].into(), ..a.clone() };
    assert_eq!(sorted(&a, &other), [(1, again(10))].into());
}

#[test]
fn a_place_into_which_both_threw_something_is_worked_out() {
    let thrown = |n: u8, at: u64| {
        let hash = Hash([n; 32]);
        Noted { happened: vec![(cell(4), Frame(at), hash)], now: [(cell(4), hash)].into(), ..Noted::default() }
    };
    let (ball, later) = (|n: u8| thrown(n, 20), thrown(2, 35));
    assert_eq!(sorted(&ball(1), &ball(2)), [(4, again(20))].into());
    assert_eq!(
        [sorted(&ball(1), &later), sorted(&later, &ball(1))],
        [[(4, again(20))].into(), [(4, again(20))].into()]
    );
    // It came into it before they parted, and both have the same: nothing to work out.
    let has = |n: u8, now: u8| Noted { now: [(cell(4), Hash([now; 32]))].into(), ..ball(n) };
    assert_eq!(sorted(&has(1, 9), &has(1, 9)), [(4, Verdict::Same)].into());
    assert!(matches!(sorted(&has(1, 9), &has(1, 8))[&4], Verdict::Again { .. }), "they differ, and nothing says why");
    assert_eq!(sorted(&ball(1), &Noted::default()), [(4, Verdict::From(Side::A))].into());
    // Time ran there on the other side: from the frame the ball came in.
    let there = Noted { present: vec![(cell(4), span(10, None))], ..Noted::default() };
    assert_eq!(sorted(&ball(1), &there), [(4, again(10))].into(), "time stood on the one side from the start");
    let too = Noted { present: vec![(cell(4), span(10, None))], ..ball(1) };
    assert_eq!(sorted(&too, &there), [(4, again(20))].into());
}

/// (797) A pushed something from afar, where neither side ever was. It was refused and left its mark, which B gets by working the place out too: nobody can be asked for it. Not if somebody was there, who can give it, nor if A threw something in
/// besides, which only A has, or has it only from there. Red with A's taken for right all the same.
#[test]
fn a_place_that_somebody_only_acted_in_from_afar_is_worked_out_on_both() {
    let act = |at| (cell(4), Frame(at), Hash([1; 32]));
    let acted = |at| (cell(4), key(1), span(at, at + 1));
    let a = Noted { happened: vec![act(20), act(33)], acted: vec![acted(20), acted(33)], ..Noted::default() };
    let nothing = Noted::default();
    let marked = |a: &Noted, b: &Noted| sort(Frame(10), STRIP, [a, b])[&cell(4)];
    assert_eq!([marked(&a, &nothing), marked(&nothing, &a)], [again(20); 2]);
    assert_eq!(sort_without(Some(Rule::Marks), Frame(10), STRIP, [&a, &nothing])[&cell(4)], Verdict::From(Side::A));

    let there = Noted { present: vec![(cell(4), span(10, 15))], ..a.clone() };
    assert_eq!(marked(&there, &nothing), Verdict::From(Side::A), "who was there can give it");
    let threw = Noted { happened: vec![act(20), act(33), (cell(4), Frame(25), Hash([2; 32]))], ..a.clone() };
    assert_eq!(marked(&threw, &nothing), Verdict::From(Side::A), "a ball came in as well");
    let came = Noted { lay: [(oid(7), vec![(Frame(20), Some(cell(4)))])].into(), ..a.clone() };
    assert_eq!(marked(&came, &nothing), Verdict::From(Side::A), "in the same frame");
    let left = Noted { lay_first: [(oid(7), (Frame(20), cell(4)))].into(), ..a };
    assert_eq!(marked(&nothing, &left), Verdict::From(Side::B), "something left");
}

/// A was cut off beside a place that they had never loaded, and threw a ball into it. The others have that place, and something may lie there.
/// So it is worked out from theirs with the ball, whether they noted anything of it or not, and nobody takes A's version of it for the right
/// one. Red with the place's being missing not looked at: then A's counts, with nothing in it but the ball.
#[test]
fn a_place_that_whoever_threw_something_into_it_never_had_is_worked_out_from_the_others() {
    let ball = Noted { happened: vec![(cell(4), Frame(20), Hash([1; 32]))], ..Noted::default() };
    let a = Noted { lacks: [cell(4)].into(), ..ball.clone() };
    let from = |base| Verdict::Again { from: Frame(20), base };
    let sorted = |a: &Noted, b: &Noted| sort(Frame(10), STRIP, [a, b])[&cell(4)];
    let nothing = Noted::default();
    assert_eq!(sorted(&ball, &nothing), Verdict::From(Side::A), "they have it");
    assert_eq!([sorted(&a, &nothing), sorted(&nothing, &a)], [from(Base::Real(Side::B)), from(Base::Real(Side::A))]);
    // Each threw one, and the others have the place.
    let theirs = Noted { happened: vec![(cell(4), Frame(35), Hash([2; 32]))], ..Noted::default() };
    assert_eq!(sorted(&a, &theirs), from(Base::Real(Side::B)));
    // Neither has it: there is nothing to work it out from but what the two threw.
    let neither = Noted { lacks: [cell(4)].into(), ..theirs };
    assert_eq!(sorted(&a, &neither), from(Base::Nobody));
}

/// A heap over a border, one side at each half: they were in both cells.
#[test]
fn a_group_brings_both_sides_together() {
    let lay = |n: i64| Noted {
        present: vec![(cell(n), span(10, None))],
        groups: vec![(vec![cell(1), cell(2)], span(15, 40))],
        happened: vec![(cell(n), Frame(18 + n as u64), Hash([n as u8; 32]))],
        ..Noted::default()
    };
    // Each cell ran on one side alone until the heap lay in both.
    assert_eq!(sorted(&lay(1), &lay(2)), [(1, again(10)), (2, again(10))].into());
    let lay = |n| Noted { groups: vec![(vec![cell(1), cell(2)], span(10, None))], ..lay(n) };
    assert_eq!(sorted(&lay(1), &lay(2)), [(1, again(19)), (2, again(19))].into(), "it lay so all the time");
}

/// (@chunks-reviewer) The same heap on both sides, whose players are at its one end. Nothing says what lies in the cell of the other
/// end, so nobody knows whether that's the same. Red where a cell that neither side names is taken for equal.
#[test]
fn what_neither_side_says_is_not_the_same() {
    let heap = |now: &[(i64, u8)]| Noted {
        present: vec![(cell(1), span(10, None))],
        groups: vec![(vec![cell(1), cell(2)], span(10, None))],
        now: now.iter().map(|(n, h)| (cell(*n), Hash([*h; 32]))).collect(),
        ..Noted::default()
    };
    let of = |a: &Noted, b: &Noted| sort(Frame(10), STRIP, [a, b]);
    let (whole, half) = (heap(&[(1, 1), (2, 2)]), heap(&[(1, 1)]));
    assert_eq!(of(&whole, &whole), [(cell(1), Verdict::Same), (cell(2), Verdict::Same)].into());
    assert_eq!(of(&half, &half), [(cell(1), Verdict::Same), (cell(2), again(10))].into());
    assert_eq!(of(&whole, &heap(&[(1, 1), (2, 3)])), [(cell(1), Verdict::Same), (cell(2), again(10))].into());
}

#[test]
fn a_wall_across_the_border_counts_where_time_ran() {
    let b = Noted { present: vec![(cell(2), span(10, None))], changed: vec![wall(7, 33, 20)], ..Noted::default() };
    let there = |s: Span| Noted { present: vec![(cell(1), s)], ..Noted::default() };
    assert_eq!(by_what_they_did(&there(span(10, None)), &b)[&1], again(20));
    assert_eq!(sorted(&there(span(10, None)), &b)[&1], again(10), "from the last state both had: only one was there");
    assert_eq!(sorted(&there(span(25, None)), &b)[&1], again(25));
    assert_eq!(sorted(&there(span(12, 20)), &b)[&1], Verdict::From(Side::A), "time stood when it was built");
    let far = Noted { changed: vec![wall(7, 40, 20)], ..b };
    assert_eq!(sorted(&there(span(10, None)), &far)[&1], Verdict::From(Side::A));
}

/// A push from afar goes to where its ball lay then, which the other side had brought elsewhere.
#[test]
fn what_comes_from_afar_follows_its_object() {
    let push = |n: u8| (oid(7), Frame(30), Hash([n; 32]));
    let a = Noted { happened: vec![(cell(1), Frame(30), Hash([1; 32]))], aimed: vec![push(1)], ..Noted::default() };
    let went = |f: u64, c: i64| (Frame(f), Some(cell(c)));
    let lay: BTreeMap<_, _> = [(oid(7), vec![went(20, 6), went(31, 7), (Frame(40), None)])].into();
    let b = Noted { present: vec![(cell(6), span(10, None))], lay: lay.clone(), ..Noted::default() };
    assert_eq!(sorted(&a, &b), [(1, Verdict::From(Side::A)), (6, again(10))].into());
    let too = Noted { present: vec![(cell(6), span(10, None))], ..a.clone() };
    assert_eq!(sorted(&too, &b)[&6], again(30), "both were there");
    let knew = Noted { aimed: vec![push(1)], ..b.clone() };
    assert_eq!(sorted(&too, &knew)[&6], Verdict::Same, "it had the push too");
    let within = Noted { lay: [(oid(7), vec![went(20, 6), went(30, 7)])].into(), ..b.clone() };
    assert_eq!(sorted(&too, &within)[&7], Verdict::From(Side::A), "it may have been moved first");
    let gone = Noted { lay: [(oid(7), vec![went(20, 6), (Frame(29), None)])].into(), ..b.clone() };
    assert_eq!(sorted(&too, &gone)[&6], Verdict::Same, "it met nothing");
    let left_out = sort_by_hand(Some(Rule::Aimed), [&too, &b]);
    assert_eq!(left_out[&cell(6)], Verdict::Same);
}

#[test]
fn what_was_read_searched_or_counted_elsewhere_counts() {
    let b = Noted { changed: vec![wall(7, 500, 20)], counts: vec![(key(9), Frame(22))], ..Noted::default() };
    let a = Noted {
        present: (1..=6).map(|n| (cell(n), span(10, None))).collect(),
        reads: vec![
            (cell(1), oid(7), span(12, None)),
            (cell(2), oid(7), span(12, 20)),
            (cell(2), oid(8), span(12, None)),
        ],
        searched: vec![(cell(3), pos(400), pos(600), span(30, None)), (cell(4), pos(400), pos(499), span(30, None))],
        counted: vec![(cell(5), key(9), Frame(25)), (cell(6), key(9), Frame(21)), (cell(6), key(8), Frame(25))],
        ..Noted::default()
    };
    let mine = Verdict::From(Side::A);
    let want = [(1, again(20)), (2, mine), (3, again(30)), (4, mine), (5, again(25)), (6, mine)];
    assert_eq!(by_what_they_did(&a, &b), want.into());
}

/// What was done to something counts where anything hangs on it, though it left no way where it was done. Red with only what moved looked at.
#[test]
fn what_hangs_on_something_elsewhere_counts() {
    let b = Noted {
        happened: vec![(cell(9), Frame(20), Hash([1; 32]))],
        aimed: vec![(oid(7), Frame(20), Hash([1; 32]))],
        ..Noted::default()
    };
    let a = Noted {
        present: vec![(cell(1), span(10, None)), (cell(2), span(10, None))],
        reads: vec![(cell(1), oid(7), span(10, None)), (cell(2), oid(8), span(10, None))],
        ..Noted::default()
    };
    let other = Verdict::From(Side::B);
    assert_eq!(by_what_they_did(&a, &b), [(1, again(20)), (2, Verdict::From(Side::A)), (9, other)].into());
    let knew = Noted { aimed: b.aimed.clone(), ..a };
    assert_eq!(by_what_they_did(&knew, &b)[&1], Verdict::From(Side::A), "it had that too");
}

#[test]
fn a_common_entry_counts_where_it_can_change_something() {
    let all = |what| Noted { common: vec![(what, Frame(20))], ..Noted::default() };
    let a = Noted {
        present: (1..=5).map(|n| (cell(n), span(10, None))).collect(),
        acted: vec![(cell(1), key(3), span(12, 40))],
        moving: vec![(cell(2), span(25, 30))],
        scripts: vec![(cell(3), [5; 32], span(10, None))],
        made: vec![(cell(4), key(3), span(10, None)), (cell(5), key(3), span(10, 15))],
        ..Noted::default()
    };
    let which = |what| -> Vec<(i64, Verdict)> {
        by_what_they_did(&a, &all(what)).into_iter().filter(|(_, v)| *v != Verdict::From(Side::A)).collect()
    };
    assert_eq!(which(Common::Of(key(3))), [(1, again(20)), (4, again(20))], "where they acted, and where theirs lies");
    assert_eq!(which(Common::Of(key(4))), []);
    assert_eq!(which(Common::Moving), [(2, again(25))]);
    assert_eq!(which(Common::Script([5; 32])), [(3, again(20))]);
    assert_eq!(which(Common::MadeBy(key(3))), [(4, again(20))]);
    assert_eq!(which(Common::Anywhere).len(), 5);
    // Both have it: nothing.
    let both = Noted { common: vec![(Common::Anywhere, Frame(20))], ..a.clone() };
    assert!(sorted(&both, &all(Common::Anywhere)).values().all(|v| *v == Verdict::From(Side::A)));
}

/// The real state of a place counts, from the first who came there on, however much later the other one is.
#[test]
fn a_place_used_without_its_real_state_starts_again_from_that() {
    let began = [(cell(1), HowNew::Empty)].into();
    let a = Noted { present: vec![(cell(1), span(50, None))], started: began, ..Noted::default() };
    let b = Noted { real: [(cell(1), HowNew::kept(7))].into(), ..Noted::default() };
    let want = Verdict::Again { from: Frame(50), base: Base::Real(Side::B) };
    assert_eq!(sorted(&a, &b), [(1, want)].into());
    let left_out = sort_without(Some(Rule::Real), Frame(10), STRIP, [&a, &b]);
    assert_eq!(left_out[&cell(1)], Verdict::From(Side::A), "its later frame would win");
    // Nobody has the real one: it's as good as any place.
    assert_eq!(sorted(&a, &Noted::default()), [(1, Verdict::From(Side::A))].into());
}

/// (@engine-architect, @chunks-reviewer) Of all that both have of a place that began without its real state the newest counts: whoever was
/// there when they parted, then what lies in memory or was begun from, by its step, and nothing at all last. Red with any real state
/// counting however old it is, and with the state both have taken where they have none.
#[test]
fn a_place_begins_from_the_newest_state_there_is() {
    let copy = |step: u64, n: u8| HowNew::of(step, Hash([n; 32]));
    let was_there = |f: u64| vec![(cell(1), span(f, None))];
    let began =
        |new: HowNew, f: u64| Noted { present: was_there(f), started: [(cell(1), new)].into(), ..Noted::default() };
    let of = |a: &Noted, b: &Noted| {
        let (one, other) = (sorted(a, b)[&1], sorted(b, a)[&1]);
        let turn = |s: Side| if s == Side::A { Side::B } else { Side::A };
        let turned = match other {
            Verdict::From(s) => Verdict::From(turn(s)),
            Verdict::Again { from, base: Base::Real(s) } => Verdict::Again { from, base: Base::Real(turn(s)) },
            Verdict::Again { from, base: Base::Begun(s) } => Verdict::Again { from, base: Base::Begun(turn(s)) },
            v => v,
        };
        assert_eq!(one, turned, "the same on both machines");
        one
    };
    let again = |from: u64, base: Base| Verdict::Again { from: Frame(from), base };
    let kept = |step: u64| Noted { real: [(cell(1), HowNew::kept(step))].into(), ..Noted::default() };
    let a = began(copy(500, 3), 50);
    // In memory from later than the copy, or as of the same step; from before it.
    for step in [501, 500] {
        assert_eq!(of(&a, &kept(step)), again(50, Base::Real(Side::B)), "{step}");
    }
    assert_eq!(of(&a, &kept(499)), Verdict::From(Side::A));
    // The other one was there all the time.
    let there = Noted { present: was_there(10), ..kept(900) };
    assert_eq!(of(&a, &there), again(10, Base::Real(Side::B)));
    // Both began it. All of both goes on top, from the first one on.
    assert_eq!(of(&a, &began(copy(400, 1), 30)), again(30, Base::Begun(Side::A)));
    assert_eq!(of(&a, &began(HowNew::Empty, 70)), again(50, Base::Begun(Side::A)));
    assert_eq!(of(&a, &began(copy(500, 2), 70)), again(50, Base::Begun(Side::B)), "the lower hash");
    assert_eq!(of(&began(HowNew::Empty, 50), &began(HowNew::Empty, 70)), again(50, Base::Empty));
}

/// Small cells and large ones are asked at their own level, and a change larger than all there is costs what there is.
#[test]
fn a_change_is_looked_up_at_every_level() {
    let small = CellKey { level: -10, c: [30, 1, 1] };
    let large = CellKey { level: 0, c: [0; 3] };
    let a = Noted { present: vec![(small, span(10, None)), (large, span(10, None))], ..Noted::default() };
    let far = |x: f64| Pos::ORIGIN.checked_add(Offset([x; 3])).expect("in range");
    let of = |lo: f64, hi: f64| {
        let c = Change { id: oid(1), from: Frame(20), lo: far(lo), hi: far(hi) };
        let b = Noted { changed: vec![c], ..Noted::default() };
        sort_without(Some(Rule::Presence), Frame(10), STRIP, [&a, &b])
    };
    let mine = Verdict::From(Side::A);
    assert_eq!(of(100.0, 101.0), [(small, mine), (large, again(20))].into());
    assert_eq!(of(-1e9, 1e9), [(small, again(20)), (large, again(20))].into());
    assert_eq!(of(3e3, 4e3), [(small, mine), (large, mine)].into());
}

/// Every change with every cell it can touch, or a thing in it: as [`touched`] says it, one by one.
fn touched_one_by_one(changed: &[&Change], ran: &BTreeMap<CellKey, Vec<Span>>, strip: f64) -> First {
    let mut first = First::new();
    for c in changed {
        for (k, spans) in ran {
            let edge = cell_size(k.level).expect("a level");
            let out = Offset([strip + edge * REACHES_OUT; 3]);
            let cell = |p: Option<Pos>| p.and_then(|p| p.cell(k.level)).map(|k| k.c);
            let (lo, hi) = (cell(c.lo.checked_sub(out).ok()), cell(c.hi.checked_add(out).ok()));
            let is = |a: usize| lo.is_none_or(|l| l[a] <= k.c[a]) && hi.is_none_or(|h| k.c[a] <= h[a]);
            if (0..3).all(is)
                && let Some(f) = spans.iter().filter_map(|s| s.at_or_after(c.from)).min()
            {
                earlier(&mut first, *k, f);
            }
        }
    }
    first
}

/// Numbers from a seed.
fn numbers(mut seed: u64) -> impl FnMut(u64) -> u64 {
    move |of| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % of
    }
}

/// Every place around somebody who walks `far` metres, on each level from 0.1 m up: that is what counts of them in a domain of which everybody has every place.
fn around(levels: std::ops::RangeInclusive<i32>, far: i64) -> BTreeMap<CellKey, Vec<Span>> {
    let mut ran = BTreeMap::new();
    for at in (0..=far).map(pos) {
        for c in levels.clone().filter_map(|l| at.cell(l)) {
            for n in 0..125 {
                let by = [n / 25 - 2, n / 5 % 5 - 2, n % 5 - 2];
                let k = CellKey { level: c.level, c: [0, 1, 2].map(|a: usize| c.c[a] + by[a]) };
                ran.entry(k).or_insert_with(|| vec![span(10, None)]);
            }
        }
    }
    ran
}

/// What the changes touch is the same as if each place were looked at with each of them.
#[test]
fn what_the_changes_touch_is_the_same_as_one_by_one() {
    let mut some = 0;
    for seed in 1..=300 {
        let mut n = numbers(seed);
        let at = |n: &mut dyn FnMut(u64) -> u64| {
            let far = [3, 30, 300, 100_000][n(4) as usize];
            let v = [0; 3].map(|_| (n(2 * far) as f64 - far as f64) / 3.0);
            Pos::ORIGIN.checked_add(Offset(v)).expect("in range")
        };
        let mut ran: BTreeMap<CellKey, Vec<Span>> = BTreeMap::new();
        for _ in 0..n(150) {
            let Some(c) = at(&mut n).cell(n(30) as i32 - 13) else { continue };
            let spans = ran.entry(c).or_default();
            for _ in 0..=n(2) {
                let from = n(60);
                let to = (n(3) > 0).then(|| from + 1 + n(20));
                add(spans, span(from, to));
            }
        }
        let changes: Vec<Change> = (0..n(40))
            .map(|i| {
                let lo = at(&mut n);
                let wide = [0.0, 0.5, 40.0][n(3) as usize];
                let hi = lo.checked_add(Offset([wide; 3])).expect("in range");
                Change { id: oid(i), from: Frame(n(80)), lo, hi }
            })
            .collect();
        let mut changes: Vec<&Change> = changes.iter().collect();
        changes.sort_by_key(|c| c.from);
        let mut first = First::new();
        touched(&changes, &ran, 0.3, &mut |c, f| assert!(earlier(&mut first, c, f), "each cell once"));
        assert_eq!(first, touched_one_by_one(&changes, &ran, 0.3), "seed {seed}");
        some += first.len();
    }
    assert!(some > 1_000, "it tests nothing: {some}");
}

/// Two players walk side by side for a minute, and each moves something in every frame: sorting their places takes a moment, though there are ten thousand of them. The game stands still for it. Red with each
/// change looked at with each place it touches: seconds (case 33).
#[test]
#[cfg_attr(debug_assertions, ignore = "release only: it measures (run with --release)")]
fn ten_thousand_places_are_sorted_in_a_moment() {
    let ran = around(-13..=64, 60);
    let side = |id: u64| {
        let change = |f: u64| {
            let x = Offset([f as f64 / 60.0, 1.0, 1.0]);
            let lo = Pos::ORIGIN.checked_add(x).expect("in range");
            let hi = lo.checked_add(Offset([0.5; 3])).expect("in range");
            Change { id: oid(id), from: Frame(10 + f), lo, hi }
        };
        let present: Vec<(CellKey, Span)> = ran.iter().map(|(c, s)| (*c, s[0])).collect();
        Noted {
            now: ran.keys().map(|c| (*c, Hash([id as u8; 32]))).collect(),
            present,
            changed: (0..3_600).map(change).collect(),
            ..Noted::default()
        }
    };
    let (a, b) = (side(1), side(2));
    let begun = std::time::Instant::now();
    let sorted = sort(Frame(10), 0.3, [&a, &b]);
    let took = begun.elapsed();
    println!("{} places and twice 3,600 changes: {took:?}", sorted.len());
    assert!(sorted.len() >= 9_000 && sorted.values().all(|v| matches!(v, Verdict::Again { .. })), "it tests nothing");
    assert!(took < std::time::Duration::from_millis(500), "{took:?}");
}

/// What somebody noted who has a range and was in these cells, or in every one there is, and who noted only what went on.
fn somebody(there: Option<&[i64]>) -> Noted {
    match there {
        Some(cells) => {
            Noted { present: cells.iter().map(|c| (cell(*c), span(10, None))).collect(), ..Noted::default() }
        }
        None => Noted { everywhere: vec![span(10, None)], ..Noted::default() },
    }
}

/// (@chunks-reviewer, @diverge-eng) Somebody takes a floor away from afar, and what lay on it hangs in the air for them. The other one was there, and there it fell, or would have. Both cells are worked out
/// again, the floor's and the one beside it where only the crate lies: with the other one everywhere, who noted nothing at all, as with a range. Where neither was, that one's version counts, as for anybody.
/// Red without the cells beside a change, and with somebody everywhere taken for nowhere.
#[test]
fn a_floor_that_was_taken_from_afar_is_gone_where_the_other_one_was() {
    let floor = Noted { beside: [cell(1), cell(2)].into(), changed: vec![wall(7, 33, 20)], ..somebody(Some(&[40])) };
    // It lies in the cell 2, and the crate in 1.
    let gone = Hash([7; 32]);
    let floor = Noted { happened: vec![(cell(2), Frame(20), gone)], now: [(cell(2), gone)].into(), ..floor };
    for (there, again) in [(Some(&[1, 2][..]), true), (None, true), (Some(&[90][..]), false)] {
        let other = somebody(there);
        let out = [sort(Frame(10), STRIP, [&floor, &other]), sort(Frame(10), STRIP, [&other, &floor])];
        // The same with where each was in boxes. The crate lies where the other one was, who names its place for that alone.
        let boxed = |n: &Noted| Noted { boxes: n.present.iter().copied().collect(), present: Vec::new(), ..n.clone() };
        let lies = Noted { now: [(cell(1), Hash([4; 32]))].into(), ..boxed(&other) };
        let far = boxed(&floor);
        let in_boxes = [sort(Frame(10), STRIP, [&far, &lies]), sort(Frame(10), STRIP, [&lies, &far])];
        for (boxed, list) in in_boxes.iter().zip(&out).filter(|_| there.is_some()) {
            assert_eq!([1, 2].map(|c| boxed.get(&cell(c))), [1, 2].map(|c| list.get(&cell(c))), "{there:?}");
        }
        for (out, x) in out.iter().zip([Side::A, Side::B]) {
            let is = |c: i64| matches!(out.get(&cell(c)), Some(Verdict::Again { .. }));
            assert_eq!((is(1), is(2)), (again, again), "{there:?}: {out:?}");
            if !again {
                assert_eq!(out.get(&cell(2)), Some(&Verdict::From(x)), "{out:?}");
            }
        }
    }
}

/// (@engine-architect) Somebody with a range left a place before the other one changed something there, and is in its box all the same: when they were there decides, as in the list. And of two boxes over the
/// same place each counts for its own time. Red with a box that counts for all of the time.
#[test]
fn a_box_counts_for_the_time_that_they_were_there() {
    let there = |to: u64, again: Option<u64>| -> [Noted; 2] {
        let cells = (0..9).map(|c| (cell(c), span(10, to)));
        let all: Vec<(CellKey, Span)> = cells.chain(again.map(|f| (cell(4), span(f, 60)))).collect();
        let boxes = Noted { boxes: all.iter().copied().collect(), ..Noted::default() };
        let now = (0..9).map(|c| (cell(c), Noted::nothing())).collect();
        [boxes, Noted { present: all, now, ..Noted::default() }]
    };
    let threw = Noted {
        happened: vec![(cell(4), Frame(20), Hash([7; 32]))],
        present: vec![(cell(4), span(10, None))],
        now: [(cell(4), Hash([8; 32]))].into(),
        ..Noted::default()
    };
    for (to, back, from) in [(70, None, 20), (15, None, 15), (15, Some(18), 15), (30, Some(50), 20)] {
        let [boxes, list] = there(to, back);
        let [a, b] = [boxes, list].map(|n| sort(Frame(10), STRIP, [&threw, &n]));
        assert!(matches!(a[&cell(4)], Verdict::Again { from: f, .. } if f == Frame(from)), "{to}, {back:?}: {a:?}");
        assert_eq!(a.get(&cell(4)), b.get(&cell(4)));
        assert!(!a.contains_key(&cell(8)) && b[&cell(8)] == Verdict::Same, "nothing went on there, and it's empty");
    }
}

/// Of two who were everywhere each did something far from the other. Only those cells are named, and one in which nothing went on is the same on both, whatever lies in it. Where somebody
/// with a range was, nothing is to be fetched for that alone, unless the other one was everywhere only for a while. Red with all that somebody was near taken over from them.
#[test]
fn where_nothing_went_on_it_is_the_same_for_somebody_everywhere() {
    let moved = |c: i64, by: u8| vec![(cell(c), Frame(20), Hash([by; 32]))];
    let a = Noted { happened: moved(1, 1), ..somebody(None) };
    let b = Noted { happened: moved(500, 2), ..somebody(None) };
    let out = sort(Frame(10), STRIP, [&a, &b]);
    assert_eq!(out.keys().copied().collect::<Vec<_>>(), [cell(1), cell(500)]);
    assert!(out.values().all(|v| matches!(v, Verdict::Again { from: Frame(20), .. })), "{out:?}");

    // Something lies in each of these.
    let near: Vec<i64> = (490..510).collect();
    let now = near.iter().map(|c| (cell(*c), Hash([9; 32]))).collect();
    let b = Noted { happened: moved(500, 2), now, ..somebody(Some(&near)) };
    let keys = |out: BTreeMap<CellKey, Verdict>| out.into_keys().collect::<Vec<_>>();
    assert_eq!(keys(sort(Frame(10), STRIP, [&a, &b])), [cell(1), cell(500)]);
    let a = Noted { everywhere: vec![span(10, 15)], ..a };
    assert_eq!(keys(sort(Frame(10), STRIP, [&a, &b])).len(), 1 + near.len());
}
