//! [`crate::statements`]: what settles a frame, what doesn't, and what is kept.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::statement::{
    BodyOf, Ends, Gap, Guessed, Heard, Lack, OwnBody, Ranges, Short, Stated, Undecided, With, outermost,
};
use pe_seams::{CellKey, Frame, Hash, MemberKey, ObjectId, Signature};

use crate::statements::{
    AHEAD, FITS_AGAIN, MAX_LACKS_KEPT, OLDEST, Round, Statement, Statements, THIN, Taken, WINDOW, Wait,
};

/// Stated frames are its multiples.
const G: u64 = 18;
const A: MemberKey = MemberKey([1; 32]);
const B: MemberKey = MemberKey([2; 32]);
const C: MemberKey = MemberKey([3; 32]);
const ALL: [MemberKey; 3] = [A, B, C];

/// Everybody is everywhere, but for those named.
#[derive(Default)]
struct Away(Vec<MemberKey>);

impl Ranges for Away {
    fn has_all(&self, by: &MemberKey, _: &MemberKey, _: Frame, _: &Lack) -> bool {
        !self.0.contains(by)
    }
}

fn short(parts: &[&[u8]]) -> Short {
    Hash::of("t", &parts.concat()).into()
}

/// What `m` states at `frame` when all is well: with everybody else, the same as they do.
fn fine(m: MemberKey, frame: u64) -> Stated {
    let f = frame.to_le_bytes();
    let with = |o: &MemberKey| {
        let (lo, hi) = (m.min(*o), m.max(*o));
        With {
            member: *o,
            both: short(&[b"both", &lo.0, &hi.0, &f]),
            left: short(&[b"left", &lo.0, &hi.0, &f]),
            told: short(&[b"told", &m.0, &o.0, &f]),
            got: short(&[b"told", &o.0, &m.0, &f]),
            acts: short(&[b"acts", &lo.0, &hi.0, &f]),
            since: Frame(0),
        }
    };
    Stated {
        frame: Frame(frame),
        settled: Frame(0),
        from: Frame(0),
        actions: Hash::of("actions", &f),
        common: short(&[b"common", &f]),
        with: ALL.iter().filter(|o| **o != m).map(with).collect(),
        lacks: vec![],
        open: vec![],
        more: false,
        vouched: vec![],
        copies: vec![],
    }
}

fn said(signer: MemberKey, number: u64, stated: Stated) -> Statement {
    Statement { signer, number, stated, sig: Signature([number as u8; 64]) }
}

fn lack(x: i128, within: bool) -> Lack {
    Lack { cell: CellKey { level: -5, c: [x, 0, 0] }, within }
}

/// Nobody is silent.
fn none() -> BTreeSet<MemberKey> {
    BTreeSet::new()
}

/// Nothing is anybody's body.
fn nobodys(_: &ObjectId, _: Frame) -> OwnBody {
    OwnBody::No
}

/// `A`'s, with everybody's statement at each of `frames`.
fn all_at(frames: &[u64]) -> Statements {
    let mut s = Statements::new(A, G);
    for (n, &f) in (1..).zip(frames) {
        assert!(s.own(fine(A, f), Heard::default(), Frame(f)).is_some());
        for m in [B, C] {
            assert_eq!(s.take(&said(m, n, fine(m, f)), Frame(f)), Taken::Kept);
        }
    }
    s
}

fn settle(s: &mut Statements, complete: u64) -> Option<u64> {
    s.settle(Frame(complete), |_| ALL.to_vec(), &none(), &Away::default()).map(|f| f.0)
}

fn waits(s: &Statements, f: u64) -> Vec<Wait> {
    s.waits(Frame(f), Frame(f), &ALL, &none(), &Away::default())
}

#[test]
fn a_frame_settles_once_all_have_stated_it_and_all_fits() {
    let mut s = Statements::new(A, G);
    assert_eq!(settle(&mut s, 100), None);
    s.own(fine(A, 2 * G), Heard::default(), Frame(40));
    s.take(&said(B, 1, fine(B, 2 * G)), Frame(40));
    assert_eq!(settle(&mut s, 2 * G), None);
    assert_eq!(waits(&s, 2 * G), [Wait::Unstated(C)]);
    s.take(&said(C, 1, fine(C, 2 * G)), Frame(40));
    // Something stamped below it can still come.
    assert_eq!(settle(&mut s, 2 * G - 1), None);
    // It is looked at once nothing can, though nothing else has changed.
    assert_eq!(settle(&mut s, 2 * G), Some(2 * G));
    assert_eq!((s.settled(), settle(&mut s, 3 * G)), (Some(Frame(2 * G)), None));
}

/// The newest frame that fits settles those before it, stated or not, and nothing older is kept or taken.
#[test]
fn one_frame_that_fits_settles_all_before_it() {
    let mut s = all_at(&[G, 2 * G, 4 * G]);
    let mut odd = fine(C, 4 * G);
    odd.with[0].got = Short([0; 16]);
    s.take(&said(C, 9, odd), Frame(4 * G));
    s.take(&said(B, 9, fine(B, 3 * G)), Frame(4 * G));
    assert_eq!(settle(&mut s, 9 * G), Some(2 * G));
    assert_eq!(s.take(&said(B, 10, fine(B, 2 * G)), Frame(4 * G)), Taken::OutOfWindow);
    assert_eq!(s.of(&B).map(|x| x.stated.frame.0 / G).collect::<Vec<_>>(), [2, 3, 4]);
    s.take(&said(C, 11, fine(C, 4 * G)), Frame(4 * G));
    assert_eq!(settle(&mut s, 9 * G), Some(4 * G));
}

/// Each reason to wait, one at a time (agreement.md 3b). Red for each with its rule left out of `waits`.
#[test]
fn whatever_doesn_t_fit_waits() {
    type Change = fn(&mut Stated);
    let thing = ObjectId::from_u128(7);
    let cases: [(&str, Change, Vec<Wait>); 11] = [
        (
            "an action is missing",
            |x| x.actions = Hash([0; 32]),
            vec![Wait::OtherActions(A, B), Wait::OtherActions(B, C)],
        ),
        ("one in a place two have", |x| x.with[1].acts = Short([0; 16]), vec![Wait::OtherActions(B, C)]),
        ("rights differ", |x| x.common = Short([0; 16]), vec![Wait::OtherCommon(A, B), Wait::OtherCommon(B, C)]),
        ("told, not come", |x| x.with[1].got = Short([0; 16]), vec![Wait::Told { by: C, to: B }]),
        ("come, not told", |x| x.with[0].told = Short([0; 16]), vec![Wait::Told { by: B, to: A }]),
        ("another result", |x| x.with[1].both = Short([0; 16]), vec![Wait::Differ(B, C)]),
        (
            "one isn't reckoned with",
            |x| {
                x.with.remove(0);
            },
            vec![Wait::NotNamed(A, B)],
        ),
        (
            "one who doesn't count is",
            |x| x.with.push(With { member: MemberKey([9; 32]), ..x.with[1] }),
            vec![Wait::Reckons(B)],
        ),
        (
            "what one told counts from another frame on",
            |x| (x.with[1].since, x.with[1].told, x.with[1].acts) = (Frame(1), Short([0; 16]), Short([0; 16])),
            vec![Wait::BeginsAnew(B, C)],
        ),
        ("a guess", |x| x.open = vec![ObjectId::from_u128(7)], vec![Wait::Guesses(B)]),
        ("more than it names", |x| x.more = true, vec![Wait::Lacks(B)]),
    ];
    for (what, change, want) in cases {
        let mut s = all_at(&[G]);
        let mut odd = fine(B, G);
        change(&mut odd);
        s.take(&said(B, 5, odd.clone()), Frame(G));
        assert_eq!(waits(&s, G), want, "{what}");
        assert_eq!(settle(&mut s, G), None, "{what}");
        // Corrected, it settles.
        s.take(&said(B, 6, fine(B, G)), Frame(G));
        assert_eq!(settle(&mut s, G), Some(G), "{what}");
    }
    // Somebody has for real what another only guesses.
    let mut s = all_at(&[G]);
    s.take(&said(B, 5, Stated { open: vec![thing], ..fine(B, G) }), Frame(G));
    s.take(&said(C, 5, Stated { vouched: vec![thing], ..fine(C, G) }), Frame(G));
    assert_eq!(settle(&mut s, G), Some(G));
}

/// `A` guesses a thing. That nobody has it is known only once all have answered with that in mind, and somebody of them has all of theirs.
#[test]
fn what_nobody_has_is_known_once_all_have_said_so() {
    let thing = ObjectId::from_u128(7);
    let guesses = || Stated { open: vec![thing], ..fine(A, G) };
    // What the two are compared by has the guess in it: another hash once it was heard.
    let heard = |m: MemberKey, change: &dyn Fn(&mut Stated)| {
        let mut s = fine(m, G);
        s.with.iter_mut().filter(|w| w.member == A).for_each(|w| w.both = short(&[b"with the guess", &m.0]));
        change(&mut s);
        s
    };
    let of = |b: Stated, c: Option<Stated>, silent: &[MemberKey]| {
        let mut s = Statements::new(A, G);
        let mut mine = guesses();
        mine.with.iter_mut().for_each(|w| w.both = short(&[b"with the guess", &w.member.0]));
        assert!(s.own(mine, Heard::default(), Frame(G)).is_some());
        s.take(&said(B, 1, b), Frame(G));
        c.into_iter().for_each(|c| _ = s.take(&said(C, 1, c), Frame(G)));
        s.not_known(Frame(G), |_| ALL.to_vec(), &silent.iter().copied().collect())
    };
    let lacks = |s: &mut Stated| s.lacks = vec![lack(3, true)];
    let same = |_: &mut Stated| {};
    let has = |s: &mut Stated| s.vouched = vec![thing];
    let known = |by: &[MemberKey]| vec![(Frame(G), thing, by.to_vec())];
    assert_eq!(of(heard(B, &same), Some(heard(C, &same)), &[]), known(&[B, C]));
    assert_eq!(of(heard(B, &same), Some(heard(C, &lacks)), &[]), known(&[B]), "who still loads doesn't have it either");
    assert_eq!(of(heard(B, &lacks), Some(heard(C, &lacks)), &[]), [], "nobody has all of theirs");
    assert_eq!(of(heard(B, &same), Some(heard(C, &has)), &[]), [], "one has it");
    assert_eq!(of(heard(B, &same), Some(fine(C, G)), &[]), [], "one hasn't heard of the guess");
    assert_eq!(of(heard(B, &same), None, &[]), [], "one has yet to answer");
    assert_eq!(of(heard(B, &same), None, &[C]), known(&[B]), "nobody waits for who is silent");
}

/// A statement says up to where all was settled for its author, and that alone is no reason to state a frame again.
#[test]
fn a_statement_says_how_far_all_is_settled() {
    let mut s = all_at(&[G]);
    assert_eq!(settle(&mut s, G), Some(G));
    let own = |s: &mut Statements, f| s.own(fine(A, f), Heard::default(), Frame(9 * G)).map(|x| x.stated.settled.0);
    assert_eq!(own(&mut s, 2 * G), Some(G));
    assert_eq!(own(&mut s, 3 * G), Some(G));
    for m in [B, C] {
        s.take(&said(m, 2, fine(m, 2 * G)), Frame(9 * G));
    }
    assert_eq!(settle(&mut s, 2 * G), Some(2 * G));
    assert_eq!((own(&mut s, 3 * G), own(&mut s, 4 * G)), (None, Some(2 * G)));
}

/// A place that somebody misses holds nobody up as long as another has it whole; but everybody, wherever they are, if
/// nobody does. Red with the look for others left out, and with one that asks only whether they lack it.
#[test]
fn a_missing_place_waits_only_if_nobody_else_has_it() {
    let at = |m, n, lacks: Vec<Lack>| said(m, n, Stated { lacks: outermost(lacks), ..fine(m, G) });
    let with = |b: Vec<Lack>, c: Vec<Lack>, away: Vec<MemberKey>| {
        let mut s = all_at(&[G]);
        s.take(&at(B, 5, b), Frame(G));
        s.take(&at(C, 5, c), Frame(G));
        s.waits(Frame(G), Frame(G), &ALL, &none(), &Away(away))
    };
    assert_eq!(with(vec![lack(1, false)], vec![], vec![]), []);
    assert_eq!(with(vec![lack(1, false)], vec![], vec![A]), [], "one other is enough");
    assert_eq!(with(vec![lack(1, false)], vec![], vec![A, C]), [Wait::Lacks(B)], "nobody else should have it");
    assert_eq!(with(vec![lack(1, false)], vec![lack(1, false)], vec![A]), [Wait::Lacks(B), Wait::Lacks(C)]);
    assert_eq!(with(vec![lack(1, false)], vec![lack(1, false)], vec![]), [], "`A` has it");
    assert_eq!(with(vec![lack(1, false)], vec![lack(2, true)], vec![A]), [], "each has the other's");
    assert_eq!(with(vec![lack(1, false)], vec![lack(1, true)], vec![A]).len(), 2);
}

/// Two who differ although nothing is left to wait for: one computes wrongly. Not said while anything is under way.
#[test]
fn a_wrong_result_shows_only_when_nothing_else_is_left() {
    let mut s = all_at(&[G]);
    let mut odd = fine(B, G);
    odd.with[0].both = Short([0; 16]);
    odd.with[1].both = Short([1; 16]);
    s.take(&said(B, 5, odd.clone()), Frame(G));
    let apart = |s: &Statements| s.apart(Frame(G), &ALL);
    assert_eq!(apart(&s), [(A, B), (B, C)]);
    odd.with[1].got = Short([0; 16]);
    s.take(&said(B, 6, odd), Frame(G));
    assert_eq!(apart(&s), [(A, B)], "what C told is still on its way to B");
    s.take(&said(B, 7, fine(B, G)), Frame(G));
    assert_eq!(apart(&s), []);
}

/// Two who were away from each other have put their worlds together, and each lacks a place that the other one has. One place came out otherwise. They count the same actions, so
/// they ask each other. Red where that is asked only of whom nothing is missing: then neither asks, neither ever gets it, and the two are never one again. And red with what they stated before
/// they were apart counted.
#[test]
fn two_who_count_the_same_actions_ask_each_other_though_they_lack_places() {
    let with = |change: &dyn Fn(&mut Stated)| {
        let mut s = all_at(&[G]);
        s.own(Stated { lacks: vec![lack(1, false)], ..fine(A, G) }, Heard::default(), Frame(G));
        let mut theirs = Stated { lacks: vec![lack(2, false)], ..fine(B, G) };
        theirs.with[0].both = Short([0; 16]);
        change(&mut theirs);
        s.take(&said(B, 5, theirs), Frame(G));
        assert!(!s.differ_at_last(&A, &B, Frame(G)), "it tests nothing");
        s.count_the_same(&A, &B, Frame(G), Frame(G))
    };
    assert!(with(&|_| ()));
    // They haven't got all of it in yet, what was told is on its way, or it is another world.
    assert!(!with(&|s| s.with[0].got = Short([0; 16])));
    assert!(!with(&|s| s.with[0].acts = Short([0; 16])));
    assert!(!with(&|s| s.with[0].since = Frame(G)));
    assert!(!with(&|s| s.common = Short([0; 16])));
    assert!(!with(&|s| s.with[0].acts = With::not_in_yet(&B)), "what this one did apart isn't in there yet");
    // What both stated before they were apart says nothing.
    let s = all_at(&[G]);
    assert!(s.count_the_same(&A, &B, Frame(G), Frame(9 * G)) && !s.count_the_same(&A, &B, Frame(2 * G), Frame(9 * G)));
}

/// A statement comes a while after its frame. Until then the two are compared by the last one that both have made, and a third one who says
/// nothing for long, or has other actions, holds nothing up between them. Red with the newest frame alone looked at, and with one that all
/// have stated asked for.
#[test]
fn two_who_differ_are_compared_by_what_both_have_stated() {
    let mut s = all_at(&[G]);
    let odd = |f: u64| {
        let mut odd = fine(B, f);
        odd.with[0].both = Short([0; 16]);
        odd
    };
    // C stops after the first frame. B's come one frame later than A's own.
    for n in 2..=20 {
        s.own(fine(A, n * G), Heard::default(), Frame(n * G));
        let of_a = if n == 2 { vec![] } else { vec![(A, B)] };
        assert_eq!(s.apart(Frame(n * G), &ALL), of_a, "before B's comes, {n}");
        assert_eq!(s.compared(&A, &B, Frame(n * G)), Some(Frame((n - 1) * G)));
        s.take(&said(B, 4 + n, odd(n * G)), Frame(n * G));
        assert_eq!(s.apart(Frame(n * G), &ALL), [(A, B)], "{n}");
        assert_eq!(s.compared(&A, &B, Frame(n * G)), Some(Frame(n * G)));
        assert_eq!(s.apart(Frame(n * G), &[A, C]), []);
    }
    // They are alike again, and that shows at once.
    s.own(fine(A, 21 * G), Heard::default(), Frame(21 * G));
    s.take(&said(B, 90, fine(B, 21 * G)), Frame(21 * G));
    assert_eq!(s.apart(Frame(21 * G), &ALL), []);
}

/// What the others miss and guess goes into this member's own statement, and when that changes, the frame is stated again.
#[test]
fn a_frame_is_stated_again_when_the_others_miss_something_else() {
    let mut s = all_at(&[G]);
    assert_eq!(s.outdated(), []);
    let odd = Stated { lacks: vec![lack(4, false)], open: vec![ObjectId::from_u128(3)], ..fine(B, G) };
    s.take(&said(B, 5, odd), Frame(G));
    assert_eq!(s.outdated(), [Frame(G)]);
    let heard = s.heard(Frame(G));
    assert_eq!(heard.lacks, BTreeMap::from([(B, vec![lack(4, false)])]));
    assert_eq!(heard.open, BTreeMap::from([(B, vec![ObjectId::from_u128(3)])]));
    assert_eq!(heard.left_out(&[lack(9, true)], &B), [lack(4, false), lack(9, true)]);
    assert_eq!(heard.left_out(&[lack(9, true)], &C), [lack(9, true)]);
    let id = ObjectId::from_u128;
    assert_eq!((heard.guessed(&[id(1), id(3)], &B), heard.guessed(&[id(1)], &C)), (vec![id(1), id(3)], vec![id(1)]));
    let first = s.of(&A).next().expect("stated").number;
    let again = s.own(Stated { vouched: vec![ObjectId::from_u128(3)], ..fine(A, G) }, heard.clone(), Frame(G));
    assert_eq!(again.map(|x| x.number), Some(first + 1));
    assert_eq!(s.outdated(), []);
    // The place came, and nothing of mine is another for it: nothing to say again, and it isn't asked for twice.
    s.take(&said(B, 6, Stated { open: vec![ObjectId::from_u128(3)], ..fine(B, G) }), Frame(G));
    assert_eq!(s.outdated(), [Frame(G)]);
    let same = Stated { vouched: vec![ObjectId::from_u128(3)], ..fine(A, G) };
    assert_eq!(s.own(same, s.heard(Frame(G)), Frame(G)), None);
    assert_eq!(s.outdated(), []);
}

/// This member's own statement counts only while it is what it holds. Red with `withdraw` doing nothing: it settles what is
/// being worked out again.
#[test]
fn what_is_worked_out_again_isn_t_stated_until_it_is() {
    let mut s = all_at(&[G, 2 * G]);
    s.withdraw(Frame(G + 1));
    assert_eq!(settle(&mut s, 2 * G), Some(G));
    assert_eq!(waits(&s, 2 * G), [Wait::Unstated(A)]);
    assert_eq!(s.outdated(), []);
    let again = s.own(fine(A, 2 * G), Heard::default(), Frame(2 * G)).expect("said again");
    assert!(again.number > 2, "under a number of its own");
    assert_eq!(settle(&mut s, 2 * G), Some(2 * G));
    // Somebody came back, and what was settled is open again.
    s.reopen(Frame(G + 5));
    assert_eq!((s.settled(), settle(&mut s, 2 * G)), (Some(Frame(G)), Some(2 * G)));
    s.reopen(Frame(0));
    assert_eq!(s.settled(), None);
}

/// Two statements under one number prove that their signer says different things to different people, also for two frames. One
/// corrected under the next number, or one sent twice, doesn't.
#[test]
fn two_statements_under_one_number_are_proof() {
    let mut s = all_at(&[G]);
    let (first, again) = (said(B, 1, fine(B, G)), said(B, 1, Stated { common: Short([0; 16]), ..fine(B, G) }));
    assert_eq!(s.take(&first, Frame(G)), Taken::Old);
    assert_eq!(s.take(&again, Frame(G)), Taken::Twice(Box::new([first.clone(), again.clone()])));
    let other = said(B, 1, fine(B, 2 * G));
    assert_eq!(s.take(&other, Frame(G)), Taken::Twice(Box::new([first, other])));
    assert_eq!(waits(&s, G), [], "the first stays");
    assert_eq!(s.take(&said(B, 3, again.stated.clone()), Frame(G)), Taken::Kept);
    assert_eq!(s.take(&said(B, 2, fine(B, G)), Frame(G)), Taken::Old, "a lower number, late");
    assert_eq!(s.take(&said(A, 99, fine(A, G)), Frame(G)), Taken::Old, "somebody else says what I state");
}

#[test]
fn the_numbers_go_on_after_a_restart() {
    let mut s = Statements::new(A, G);
    s.set_boot(4);
    let n = |s: &mut Statements, f| s.own(fine(A, f), Heard::default(), Frame(f)).map(|x| x.number);
    assert_eq!(n(&mut s, G), Some((4 << 32) | 1));
    assert_eq!(n(&mut s, G), None, "said just that already");
    assert_eq!(n(&mut s, 2 * G), Some((4 << 32) | 2));
    assert_eq!(n(&mut s, 2 * G + 1), None, "off the grid");
}

/// Two who go on without a third settle nothing, and what they keep of it stays small, with frames that all of them keep.
#[test]
fn while_somebody_is_silent_what_is_kept_thins_out() {
    let mut s = Statements::new(A, G);
    let steps = 2_000;
    for n in 1..=steps {
        let f = Frame(n * G);
        s.own(fine(A, f.0), Heard::default(), f);
        assert_eq!(s.take(&said(B, n, fine(B, f.0)), f), Taken::Kept);
        s.prune(f);
    }
    assert_eq!(settle(&mut s, steps * G), None);
    let want = 2 * (WINDOW + 1 + (steps - WINDOW - 1) / THIN) as usize;
    assert_eq!(s.len(), want);
    let present = Frame(steps * G);
    assert!(s.keeps(Frame(THIN * G), present) && !s.keeps(Frame((THIN + 1) * G), present));
    assert!(s.keeps(Frame((steps + AHEAD) * G), present) && !s.keeps(Frame((steps + AHEAD + 1) * G), present));
    assert!(!s.keeps(Frame(THIN * G), Frame((OLDEST + THIN + 1) * G)));
    // The third comes back and states one of the old ones and the newest.
    s.take(&said(C, 1, fine(C, THIN * G)), present);
    assert_eq!(settle(&mut s, THIN * G), Some(THIN * G));
    s.take(&said(C, 2, fine(C, steps * G)), present);
    assert_eq!(settle(&mut s, steps * G), Some(steps * G));
    assert_eq!(s.len(), 3);
}

/// Everything is everywhere from this frame on, and nobody has anything before.
struct HadFrom(Frame);

impl Ranges for HadFrom {
    fn has_all(&self, _: &MemberKey, _: &MemberKey, frame: Frame, _: &Lack) -> bool {
        frame >= self.0
    }
}

/// What somebody else guessed in the round before a frame still counts there, though by then they have it for real; not longer than that, and not what this member guessed itself.
/// And whoever names things without end is kept within the same limit as with places. Red without either.
#[test]
fn what_others_guessed_counts_for_a_round() {
    let thing = ObjectId::from_u128(7);
    let mut s = Statements::new(A, G);
    let guesses = |m, f, all: Vec<ObjectId>| Stated { open: all, ..fine(m, f) };
    s.take(&said(B, 1, guesses(B, G, vec![thing])), Frame(9 * G));
    s.own(guesses(A, G, vec![ObjectId::from_u128(8)]), Heard::default(), Frame(9 * G));
    let still = |s: &Statements, n: u64| s.heard(Frame(n * G)).still.into_iter().collect::<Vec<_>>();
    assert_eq!([1, 2, 6, 7].map(|n| still(&s, n)), [vec![], vec![thing], vec![thing], vec![]]);
    assert_eq!(s.heard(Frame(G)).open.get(&B), Some(&vec![thing]));

    let many: Vec<ObjectId> = (0..pe_seams::statement::MAX_THINGS as u128).map(ObjectId::from_u128).collect();
    for n in 2..=60 {
        assert_eq!(s.take(&said(B, n, guesses(B, n * G, many.clone())), Frame(n * G)), Taken::Kept, "{n}");
    }
    let kept: usize = s.of(&B).map(|s| s.stated.open.len()).sum();
    // The one name of the first statement takes no room.
    assert!((many.len() * 5..=MAX_LACKS_KEPT * 4 + 1).contains(&kept), "{kept}");
}

/// (@chunks-reviewer) B guesses a thing, and A and C have only an old copy of it. While B does, and for a round after, they say so, and nothing settles. Then B is gone, and has it for real no more than anybody:
/// neither goes by the other's copy, so nobody names it any more and it settles. Nobody states anything again only because another frame changed. And it is never a copy's turn to say how the thing is. Red with
/// what is only a copy named like a guess.
#[test]
fn two_who_have_only_a_copy_don_t_keep_each_other_asking() {
    let thing = ObjectId::from_u128(7);
    let mut all = [A, C].map(|m| Statements::new(m, G));
    let mut named = Vec::new();
    for n in 1..=10u64 {
        let f = Frame(n * G);
        let theirs = Stated { open: if n <= 2 { vec![thing] } else { vec![] }, ..fine(B, n * G) };
        all.iter_mut().for_each(|s| assert_eq!(s.take(&said(B, n, theirs.clone()), f), Taken::Kept));
        // As `state` does for whoever has only a copy: it goes by what the others guess, not by their copies.
        let own = |s: &mut Statements, m| {
            let heard = s.heard(f);
            let asks = heard.open.values().flatten().chain(&heard.still).any(|x| *x == thing);
            let copies = if asks { vec![(thing, Frame(0))] } else { vec![] };
            s.own(Stated { copies, ..fine(m, n * G) }, heard, f).map(|x| x.stated)
        };
        let [a, c] = [own(&mut all[0], A), own(&mut all[1], C)].map(|x| x.expect("it is new"));
        named.push(!a.copies.is_empty());
        assert_eq!(a.copies, c.copies);
        assert_eq!(all[0].take(&said(C, n, c), f), Taken::Kept);
        assert_eq!(all[1].take(&said(A, n, a), f), Taken::Kept);
        for s in &all {
            assert!(
                s.is_ours_to_say(Round::of(f, 3 * G), f, |_| ALL.to_vec(), &none(), &nobodys).is_empty(),
                "frame {n}"
            );
        }
    }
    let round = 2 + 5;
    assert_eq!(named, (1..=10).map(|n| n <= round).collect::<Vec<_>>());
    // Each knows of the other's copies by now, which is news of the very frame, and of nothing else.
    let news: Vec<Frame> = (1..=round).map(|n| Frame(n * G)).collect();
    assert_eq!(all[0].outdated(), news);
    assert_eq!(settle(&mut all[0], 10 * G), Some(10 * G));
}

/// (@chunks-reviewer, @engine-architect) B guesses something, and nobody has it for real. Of all versions the one counts that was last known to be right latest: C may have moved it after B last had it,
/// told only A, and left. All work out the same. Of two from one frame it is B's, who has worked it out. Of two who guess it as well. Nobody's counts if somebody vouches for it, or here if nobody but B has any: then
/// it is B's by the other rule, and only then. Red with the guess always taken, with an earlier copy taken, and with both rules for the same thing.
#[test]
fn of_what_somebody_guesses_the_latest_version_counts() {
    let thing = ObjectId::from_u128(7);
    // At each: who names it as a copy, up to when it is right there; who guesses it; and who vouches for it.
    type Says<'a> = (&'a [(MemberKey, u64)], &'a [MemberKey], &'a [MemberKey]);
    let of = |me: MemberKey, (copies, guess, has): Says<'_>| {
        let mut s = Statements::new(me, G);
        for m in ALL {
            let mut x = fine(m, 2 * G);
            x.open = guess.contains(&m).then_some(thing).into_iter().collect();
            x.vouched = has.contains(&m).then_some(thing).into_iter().collect();
            x.copies = copies.iter().filter(|(who, _)| *who == m).map(|(_, f)| (thing, Frame(*f))).collect();
            if m == me {
                assert!(s.own(x, Heard::default(), Frame(9 * G)).is_some());
            } else {
                assert_eq!(s.take(&said(m, 1, x), Frame(9 * G)), Taken::Kept);
            }
        }
        // It began with this frame, and so did the round.
        let round = Round::of(Frame(2 * G), 2 * G);
        let alone = s.is_ours_to_say(round, Frame(9 * G), |_| ALL.to_vec(), &none(), &nobodys);
        let versions = copies.iter().map(|(who, _)| who).collect::<std::collections::BTreeSet<_>>().len();
        let is_alone = versions == 1 && guess == [me] && has.is_empty();
        assert_eq!(alone.len(), usize::from(is_alone), "{me:?}: {copies:?}");
        s.newest_copies(round, Frame(9 * G), |_| ALL.to_vec(), &none(), &nobodys)
    };
    let whose = |says: Says<'_>| ALL.into_iter().filter(|m| !of(*m, says).is_empty()).collect::<Vec<_>>();
    assert_eq!(whose((&[(A, 20), (B, 10)], &[B], &[])), [A], "moved after B had it");
    assert_eq!(whose((&[(A, 10), (B, 20)], &[B], &[])), [B]);
    assert_eq!(whose((&[(A, 10), (B, 10)], &[B], &[])), [B]);
    assert_eq!(whose((&[(A, 30), (B, 5), (C, 20)], &[B], &[])), [A], "the later one of two copies");
    assert_eq!(whose((&[(A, 30), (B, 5), (C, 30)], &[B], &[])).len(), 1, "one of the two, the same for all");
    assert_eq!(whose((&[(A, 20), (B, 10)], &[B], &[C])), [], "somebody has it for real");
    assert_eq!(whose((&[(B, 10)], &[B], &[])), [], "by the other rule");
    assert_eq!(whose((&[(B, 10), (C, 12)], &[B, C], &[])), [C], "both guess it");
    assert_eq!(whose((&[(B, 10), (C, 10)], &[B, C], &[])).len(), 1, "one of the two");
    assert_eq!(whose((&[(A, 20), (B, 10), (C, 2 * G)], &[B, C], &[])), [C], "C was there all the while");
    assert_eq!(whose((&[(A, 2 * G), (B, 2 * G)], &[B], &[])), [B], "a copy that is said to be as new isn't worked out");
    let ours = of(A, (&[(A, 30), (B, 5), (C, 20)], &[B], &[]));
    let until = Frame(4 * G);
    let others = vec![(B, Frame(5)), (C, Frame(20))];
    let one = pe_seams::statement::NewestCopy { what: thing, at: Frame(2 * G), until, of: Frame(30), others };
    assert_eq!(ours, [one]);
}

/// What one says of the things at a frame: which they guess, and up to when what they have of each is right, as a guess or a copy. `None`: they aren't there yet.
type Says<'a> = &'a dyn Fn(MemberKey, u64) -> Option<(Vec<u128>, Vec<(u128, u64)>)>;

/// Whose turn is what, by round of two frames: each member's own view at the last frame of it, of what all have said by then. `lost`: whose statement never came to whom, and of which frame.
fn turns(says: Says<'_>, rounds: u64, lost: Option<(MemberKey, MemberKey, u64)>) -> Vec<[Vec<u128>; 3]> {
    turns_with(says, rounds, lost, &nobodys)
}

/// The same, where some are somebody's body. Whose turn it is by either of the two rules.
fn turns_with(
    says: Says<'_>,
    rounds: u64,
    lost: Option<(MemberKey, MemberKey, u64)>,
    body_of: BodyOf<'_>,
) -> Vec<[Vec<u128>; 3]> {
    let id = ObjectId::from_u128;
    let there = |f: Frame| ALL.into_iter().filter(|m| says(*m, f.0 / G).is_some()).collect::<Vec<_>>();
    let view = |me: MemberKey, last: u64| {
        let mut s = Statements::new(me, G);
        for n in (1..=last).filter(|n| says(me, *n).is_some()) {
            for m in there(Frame(n * G)) {
                let (open, copies) = says(m, n).expect("they are there");
                let mut x = fine(m, n * G);
                x.open = open.into_iter().map(id).collect();
                x.copies = copies.into_iter().map(|(y, f)| (id(y), Frame(f))).collect();
                if m == me {
                    assert!(s.own(x, Heard::default(), Frame(n * G)).is_some());
                } else if lost != Some((m, me, n)) {
                    assert_eq!(s.take(&said(m, n, x), Frame(n * G)), Taken::Kept);
                }
            }
        }
        let ours = s.newest_copies(Round::of(Frame(last * G), 2 * G), Frame(last * G), there, &none(), body_of);
        ours.into_iter().map(|c| c.what.to_u128()).collect::<Vec<_>>()
    };
    (0..rounds).map(|r| ALL.map(|me| view(me, 2 * r + 1))).collect()
}

/// B went away from the others, who still have B's body where it was then, and all three guess it. Theirs is said to be newer, and it goes on for longer than the three rounds after which it is drawn: in every
/// round it is B's all the same, and that of nobody else. The box beside it goes by the rules for all things. If B doesn't guess it, or has gone, one of the others has it. Red without the rule for bodies, and with it
/// also for a player who doesn't guess it: then nobody ends it.
#[test]
fn of_a_player_s_own_body_theirs_counts() {
    let (body, box_) = (7, 8);
    let is = |is: OwnBody| move |x: &ObjectId, _: Frame| if x.to_u128() == body { is } else { OwnBody::No };
    let whose = is(OwnBody::Of(B));
    let all = |m: MemberKey, n: u64| {
        let right = if m == B { 1 } else { n * G };
        Some((vec![body, box_], vec![(body, right), (box_, right)]))
    };
    let own = turns_with(&all, 8, None, &whose);
    once_each(&own);
    // They hold nothing yet from where the first round begins.
    assert!(own[1..].iter().all(|[a, b, c]| b.contains(&body) && !a.contains(&body) && !c.contains(&body)), "{own:?}");
    assert!(own.iter().any(|[a, _, c]| a.contains(&box_) || c.contains(&box_)), "{own:?}");
    let without = |m: MemberKey, n: u64| {
        let of = all(m, n)?;
        Some(if m == B { (vec![box_], vec![(box_, 1)]) } else { of })
    };
    let gone = |m: MemberKey, n: u64| all(m, n).filter(|_| m != B);
    for says in [&without as Says<'_>, &gone] {
        let other = turns_with(says, 8, None, &whose);
        once_each(&other);
        assert!(other[1..].iter().all(|[a, _, c]| a.contains(&body) || c.contains(&body)), "{other:?}");
    }
    // With somebody else there it goes round like the box, and all of it is one player's in each round: whoever was pushed doesn't decide by themselves that they weren't (@chunks-reviewer).
    let beside = turns_with(&all, 24, None, &is(OwnBody::No));
    once_each(&beside);
    assert!(beside[4..].iter().flatten().all(|of| of.is_empty() || of.len() == 2), "{beside:?}");
    assert!([0, 2].into_iter().any(|i: usize| beside.iter().any(|of| of[i].contains(&body))), "{beside:?}");
    // Whoever can't tell says nothing of it.
    assert!(turns_with(&all, 8, None, &is(OwnBody::Unknown)).iter().flatten().all(|of| !of.contains(&body)));
    // Somebody has it for certain: then it is nobody's turn.
    let mut s = Statements::new(B, G);
    for m in ALL {
        let mut x = fine(m, G);
        let of = vec![ObjectId::from_u128(body)];
        if m == C {
            x.vouched = of
        } else {
            x.open = of
        }
        if m == B {
            assert!(s.own(x, Heard::default(), Frame(G)).is_some());
        } else {
            assert_eq!(s.take(&said(m, 1, x), Frame(G)), Taken::Kept);
        }
    }
    let round = Round::of(Frame(G), 2 * G);
    assert!(s.is_ours_to_say(round, Frame(G), |_| ALL.to_vec(), &none(), &whose).is_empty());
    // Nobody has a version that is known to be right up to some frame: by the other rule it's theirs too, in every round.
    let of = |me: MemberKey, last: u64| {
        let mut s = Statements::new(me, G);
        for (n, m) in (1..=last).flat_map(|n| ALL.map(|m| (n, m))) {
            let mut x = fine(m, n * G);
            x.open = vec![ObjectId::from_u128(body)];
            if m == me {
                assert!(s.own(x, Heard::default(), Frame(n * G)).is_some());
            } else {
                assert_eq!(s.take(&said(m, n, x), Frame(n * G)), Taken::Kept);
            }
        }
        let round = Round::of(Frame(last * G), 2 * G);
        s.is_ours_to_say(round, Frame(last * G), |_| ALL.to_vec(), &none(), &whose).len()
    };
    assert!((1..8).all(|r| ALL.map(|m| of(m, 2 * r + 1)) == [0, 1, 0]));
}

/// (@physics-2, @engine-architect) C has gone, and their body and a hand of theirs are a guess for A and B: A has the newer version of the one, B that of the other. In each round one of the two gets both, from the first one on
/// and also if a statement of the rounds before is missing. That goes for a body that they were alone with as well. Red with it going by the rules for all things: each had one for three rounds, and whoever lacked a
/// statement could say nothing for as long. While C has a say it does go by those.
#[test]
fn what_is_left_of_somebody_who_has_no_say_is_drawn_at_once() {
    let [body, hand] = [7, 8];
    let says = |m: MemberKey, n: u64| {
        let (x, y) = if m == A { (12, 5) } else { (5, 12) };
        (m != C)
            .then(|| (vec![body, hand], vec![(body, x), (hand, y)]))
            .map(|of| if n < 4 { (vec![], vec![]) } else { of })
    };
    for is in [OwnBody::Among(C), OwnBody::Of(C)] {
        for lost in [None, Some((A, B, 3)), Some((B, A, 6))] {
            let all = turns_with(&says, 14, lost, &|_, _| is);
            once_each(&all);
            // The one statement that is missing is the last of its round, so for that round both take the first.
            for (r, of) in all.iter().enumerate().skip(2) {
                let both = of.iter().any(|x| *x == [body, hand]);
                let is_first = lost.is_some_and(|(_, _, n)| n / 2 == r as u64);
                assert!(both || is_first, "round {r}, {is:?}, without {lost:?}: {all:?}");
            }
            assert!((0..2).all(|m| all.iter().any(|of| !of[m].is_empty())), "each now and then: {all:?}");
        }
    }
    let there = |m: MemberKey, n: u64| Some(says(m, n).unwrap_or_default());
    let all = turns_with(&there, 14, None, &|_, _| OwnBody::Among(C));
    assert!(all[2..5].iter().all(|of| *of == [vec![body], vec![hand], vec![]]), "{all:?}");
}

/// No thing is the turn of two.
fn once_each(all: &[[Vec<u128>; 3]]) {
    for (r, of) in all.iter().enumerate() {
        let every: Vec<u128> = of.iter().flatten().copied().collect();
        let once: BTreeSet<u128> = every.iter().copied().collect();
        assert_eq!(every.len(), once.len(), "round {r}: {of:?}");
    }
}

/// (@vdw-physics, @engine-architect, @chunks-reviewer) A box lies on a crate, and A and B guess both. A has the newer version of the one, B that of the other. For three rounds each version counts by itself, so neither
/// can end the two together. From then on it is drawn, and in each round one of them gets both. Red with the newest version counting for good.
#[test]
fn what_nobody_can_decide_is_drawn_after_three_rounds() {
    let says = |m: MemberKey, n: u64| {
        let (x, y) = if m == A { (12, 5) } else { (5, 12) };
        Some(if m == C || n < 4 { (vec![], vec![]) } else { (vec![7, 8], vec![(7, x), (8, y)]) })
    };
    let all = turns(&says, 14, None);
    once_each(&all);
    // It is a guess from the first frame of round 2 on.
    assert!(all[..2].iter().all(|of| of.iter().all(Vec::is_empty)), "{all:?}");
    assert!(all[2..5].iter().all(|of| *of == [vec![7], vec![8], vec![]]), "{all:?}");
    for of in &all[5..] {
        assert!(*of == [vec![7, 8], vec![], vec![]] || *of == [vec![], vec![7, 8], vec![]], "{all:?}");
    }
    assert!((0..2).all(|m| all[5..].iter().any(|of| !of[m].is_empty())), "each now and then: {all:?}");
}

/// The same, and C comes in later and guesses both as well, with the newest version of the one. They haven't heard of the rounds before, so they can't tell how long it has been so, and leave it to the others until
/// they have been there for three rounds. It is never the turn of two. Red with C going by the newest version meanwhile.
#[test]
fn whoever_came_in_later_leaves_it_to_the_others() {
    let says = |m: MemberKey, n: u64| {
        let (x, y) = if m == A { (12, 5) } else { (5, 12) };
        let (x, y) = if m == C { (14, 6) } else { (x, y) };
        match n {
            ..4 if m != C => Some((vec![], vec![])),
            ..7 if m == C => None,
            _ => Some((vec![7, 8], vec![(7, x), (8, y)])),
        }
    };
    let all = turns(&says, 16, None);
    once_each(&all);
    // C comes in the middle of round 3, so round 7 is the first one of which they know the three before it.
    assert!(all[5..7].iter().all(|of| of[2].is_empty()), "{all:?}");
    assert!(all[7..].iter().all(|of| of.iter().any(|x| x.len() == 2)), "somebody gets both: {all:?}");
    assert!(all[7..].iter().any(|of| of[2].len() == 2), "C's, too: {all:?}");
}

/// The same with a statement of A's that never came to B. As long as it would have to say how long it has been so, B leaves it to A. Red with a missing one taken for one that says nothing of it.
#[test]
fn whoever_lacks_a_statement_leaves_it_to_the_others() {
    let says = |m: MemberKey, n: u64| {
        let (x, y) = if m == A { (12, 5) } else { (5, 12) };
        Some(if m == C || n < 4 { (vec![], vec![]) } else { (vec![7, 8], vec![(7, x), (8, y)]) })
    };
    // Of round 3.
    let all = turns(&says, 14, Some((A, B, 6)));
    once_each(&all);
    assert!(all[5..7].iter().all(|of| of[1].is_empty()), "{all:?}");
    assert!(all[7..].iter().all(|of| of[0].len() + of[1].len() == 2), "{all:?}");
}

/// (`l45-1221c`, @chunks-reviewer, @engine-architect) A and B guess something for longer than three rounds, and one of them has settled further than the other, as whoever only waits for somebody silent does. In each round
/// both name the same one: whoever has the newer version, for it isn't "for long" for anybody then. So it is ended once and never by both, also if the draw would say the other one. Without anybody settled so far it
/// is drawn, the same for both. Red with each going by how far they have settled themselves: then both left it to the other in some rounds, and in others each ended it with their own.
#[test]
fn how_far_one_has_settled_oneself_decides_nothing() {
    let thing = ObjectId::from_u128(7);
    // `settles`: up to the last frame before the round, which only they know themselves and have stated from there on.
    let ends_from = |r: u64, newer: MemberKey, settles: &[MemberKey], upto: u64| -> Vec<MemberKey> {
        let (first, last) = (2 * r, 2 * r + 1);
        let ours = |me: &MemberKey| {
            let mut s = Statements::new(*me, G);
            for (n, m) in (1..=last).flat_map(|n| ALL.map(|m| (n, m))) {
                let mut x = fine(m, n * G);
                if m != C {
                    x.open = vec![thing];
                    x.copies = vec![(thing, Frame(if m == newer { 12 } else { 5 }))];
                }
                if n >= first && settles.contains(&m) {
                    x.settled = Frame(upto * G);
                }
                // It goes into what they state from then on.
                if n == first && m == *me && settles.contains(me) {
                    s.has_settled(Frame(upto * G));
                }
                if m == *me {
                    assert!(s.own(x, Heard::default(), Frame(n * G)).is_some());
                } else {
                    assert_eq!(s.take(&said(m, n, x), Frame(n * G)), Taken::Kept);
                }
            }
            let round = Round::of(Frame(first * G), 2 * G);
            !s.newest_copies(round, Frame(last * G), |_| ALL.to_vec(), &none(), &nobodys).is_empty()
        };
        ALL.into_iter().filter(ours).collect()
    };
    let ends = |r: u64, newer, settles: &[MemberKey]| ends_from(r, newer, settles, 2 * r - 1);
    // Whoever has just come in begins with something settled. That is over by itself once it lies before the three rounds, and then it is drawn again.
    let since_they_came: Vec<_> = (6..30).map(|r| ends_from(r, A, &[B], 10)).collect();
    assert!(since_they_came.iter().all(|all| all.len() == 1), "{since_they_came:?}");
    assert!(since_they_came[..3].iter().all(|all| *all == [A]), "from the fifth frame on: {since_they_came:?}");
    assert!(since_they_came[3..].iter().any(|all| *all == [B]), "drawn once more: {since_they_came:?}");
    let mut drawn = BTreeSet::new();
    for r in 4..20 {
        for newer in [A, B] {
            for settles in [&[A][..], &[B], &[A, B]] {
                assert_eq!(ends(r, newer, settles), [newer], "round {r}, settled further: {settles:?}");
            }
            let all = ends(r, newer, &[]);
            assert_eq!(all.len(), 1, "round {r}: {all:?}");
            drawn.insert((newer, all[0]));
        }
    }
    assert_eq!(drawn.len(), 4, "the draw says either of them, whoever has the newer one: {drawn:?}");
}

/// (@chunks-reviewer) A and B guess something for long, and A has the newer version. A states the first frame of the round, settles into the three rounds before it only then, and lets go of what was said there: at that
/// frame A can't tell how long it has been so. By the next one A says how far they have settled, and B guesses one thing more. A still can't tell in this round, so at most one of the two ends it. Red with it asked at
/// each frame of the round anew: then A went by the newest there, and B by the draw at the first.
#[test]
fn who_can_t_tell_at_the_first_frame_doesn_t_at_a_later_one() {
    let [thing, other] = [7, 8].map(ObjectId::from_u128);
    let mut by_b = 0;
    for r in 4..20 {
        let (first, last) = (2 * r, 2 * r + 1);
        let ours = |me: &MemberKey| {
            let mut s = Statements::new(*me, G);
            // Of what was said before A has nothing any more.
            let from = if *me == A { first } else { 1 };
            for (n, m) in (from..=last).flat_map(|n| ALL.map(|m| (n, m))) {
                let mut x = fine(m, n * G);
                if m != C {
                    x.open = vec![thing];
                    x.copies = vec![(thing, Frame(if m == A { 12 } else { 5 }))];
                }
                if m == B && n == last {
                    x.open.push(other);
                }
                if m == A && n == last {
                    x.settled = Frame((first - 1) * G);
                    if *me == A {
                        s.has_settled(x.settled);
                    }
                }
                if m == *me {
                    assert!(s.own(x, Heard::default(), Frame(n * G)).is_some());
                } else {
                    assert_eq!(s.take(&said(m, n, x), Frame(n * G)), Taken::Kept);
                }
            }
            let round = Round::of(Frame(first * G), 2 * G);
            let all = s.newest_copies(round, Frame(last * G), |_| ALL.to_vec(), &none(), &nobodys);
            all.iter().any(|c| c.what == thing)
        };
        let all: Vec<MemberKey> = ALL.into_iter().filter(ours).collect();
        assert!(all.is_empty() || all == [B], "round {r}: {all:?}");
        by_b += all.len();
    }
    assert!(by_b > 0, "it tests nothing: the draw never says B");
}

/// Up to a number, always the same ones after each other.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// In what two can go by different statements for a while. How often each then ends the same thing is only counted.
#[derive(Clone, Copy, Debug)]
enum Apart {
    /// What somebody says anew of a frame may be something else of the thing itself.
    SaidOtherwise,
    /// Somebody takes the owner for silent, and others still have what the owner stated in that round.
    OneIsSilent,
}

/// Who ended the thing in each round of one world made up by `dice`, by either of the two rules. `apart`: what else happens in which two may go by different statements.
fn ended(dice: &mut Dice, apart: Option<Apart>) -> Vec<BTreeSet<MemberKey>> {
    let [thing, other] = [7, 8].map(ObjectId::from_u128);
    let there: Vec<MemberKey> = ALL.into_iter().take(2 + dice.below(2) as usize).collect();
    let mut all: Vec<Statements> = there.iter().map(|m| Statements::new(*m, G)).collect();
    // What each says of it: whether they guess it, and up to when what they have of it is right, if they have any.
    let says = |dice: &mut Dice| (!dice.one_in(4), dice.below(4).checked_sub(1));
    let mut has: Vec<(bool, Option<u64>)> = there.iter().map(|_| says(dice)).collect();
    // In half of the worlds it is on somebody's body. They are gone for a while in some, and alone at some frames; not everybody knows of each frame at once whether they were, and some never do.
    let owner = dice.one_in(2).then(|| dice.below(there.len() as u64) as usize);
    let from = if owner.is_some() && dice.one_in(2) { 2 + dice.below(10) } else { u64::MAX };
    let back = from.saturating_add(1 + dice.below(6));
    let is_there = |i: usize, n: u64| owner != Some(i) || !(from..back).contains(&n);
    // Who learns only later that the owner's part has ended, and whether they take them for silent until then: else they wait for their statements.
    let ends_known: Vec<(u64, bool)> =
        there.iter().map(|_| (from.saturating_add(dice.below(4)), dice.one_in(2))).collect();
    let mut alone = dice.one_in(2);
    let bodies: Vec<(bool, Vec<u64>)> = (0..18)
        .map(|n| {
            alone ^= dice.one_in(5);
            let known = there.iter().map(|_| match dice.below(12) {
                0 => u64::MAX,
                1 | 2 => n + 1 + dice.below(3),
                _ => 0,
            });
            (alone, known.collect())
        })
        .collect();
    let body_of = |i: usize, now: u64, x: &ObjectId, f: Frame| {
        let n = f.0 / G;
        let (alone, known) = &bodies[n as usize];
        match owner {
            Some(_) if *x == thing && known[i] > now => OwnBody::Unknown,
            // Whoever doesn't know of the end yet takes them to be where they were.
            Some(o) if *x == thing && *alone && (is_there(o, n) || now < ends_known[i].0) => OwnBody::Of(there[o]),
            Some(o) if *x == thing => OwnBody::Among(there[o]),
            _ => OwnBody::No,
        }
    };
    // From whom one is on their way to whom, and which.
    let mut late: Vec<(usize, Statement)> = Vec::new();
    let mut out = Vec::new();
    for r in 0..9 {
        let mut by = BTreeSet::new();
        for n in [2 * r, 2 * r + 1].into_iter().filter(|n| *n > 0) {
            for i in (0..there.len()).filter(|i| is_there(*i, n)) {
                if dice.one_in(8) {
                    has[i] = says(dice);
                }
                if dice.one_in(8) {
                    let upto = Frame(dice.below(n) * G);
                    if all[i].settled().is_none_or(|s| s < upto) {
                        all[i].has_settled(upto);
                    }
                }
                let says = |n: u64, more: bool| {
                    let mut x = fine(there[i], n * G);
                    x.open = [(has[i].0, thing), (more, other)].into_iter().filter(|o| o.0).map(|o| o.1).collect();
                    x.copies = has[i].1.map(|v| (thing, Frame(v))).into_iter().collect();
                    x
                };
                let mut new = Vec::new();
                // The one before once more, with one thing more, after they may have settled further.
                if n > 1 && is_there(i, n - 1) && dice.one_in(3) {
                    let f = Frame((n - 1) * G);
                    let was = all[i].of(&there[i]).find(|s| s.stated.frame == f).map(|s| s.stated);
                    if let Some(mut was) = was {
                        // The world was another one there, as after a late action, or only what is said of it.
                        if dice.one_in(2) {
                            all[i].withdraw(f);
                        }
                        if !was.open.contains(&other) {
                            was.open.push(other);
                        }
                        if matches!(apart, Some(Apart::SaidOtherwise)) {
                            was.copies = vec![(thing, Frame(dice.below(3)))];
                        }
                        new.push(all[i].own(was, Heard::default(), Frame(n * G)));
                    }
                }
                new.push(all[i].own(says(n, dice.one_in(3)), Heard::default(), Frame(n * G)));
                for s in new.into_iter().flatten() {
                    late.extend((0..there.len()).filter(|j| *j != i).map(|j| (j, s.clone())));
                }
            }
            // Some never come, and some only later.
            late.retain(|_| !dice.one_in(40));
            for (j, s) in std::mem::take(&mut late) {
                if dice.one_in(12) {
                    late.push((j, s));
                } else {
                    all[j].take(&s, Frame(n * G));
                }
            }
            let round = Round::of(Frame(2 * r * G), 2 * G);
            for (i, s) in all.iter().enumerate().filter(|(i, _)| is_there(*i, n)) {
                let body_of = |x: &ObjectId, f: Frame| body_of(i, n, x, f);
                let knows = n >= ends_known[i].0;
                let counts = |f: Frame| {
                    let of = there.iter().enumerate().filter(|(j, _)| is_there(*j, f.0 / G) || !knows);
                    of.map(|(_, m)| *m).collect::<Vec<_>>()
                };
                // They take the owner for silent as long as they don't know better. While others still go by what the owner stated in this round, that is another matter ([`Apart::OneIsSilent`]).
                let is_silent = !knows && ends_known[i].1 && (from..back).contains(&n);
                let is_silent = is_silent && (2 * r >= from || matches!(apart, Some(Apart::OneIsSilent)));
                let silent = owner.filter(|_| is_silent).map(|o| there[o]).into_iter().collect();
                let ours = s.newest_copies(round, Frame(n * G), counts, &silent, &body_of);
                by.extend(ours.iter().filter(|c| c.what == thing).map(|_| there[i]));
                let ours = s.is_ours_to_say(round, Frame(n * G), counts, &silent, &body_of);
                by.extend(ours.iter().filter(|c| c.1 == thing).map(|_| there[i]));
            }
        }
        out.push(by);
    }
    out
}

/// (@engine-architect) Two or three players guess the same thing, in thousands of worlds of which each is another one: how far each has settled and when, who guesses it and who only has a copy, who has the newer version,
/// what is said once more, which statements come late or never, and whether it is on the body of one of them, who may be gone for a while and of whose end some learn later than others. In no round do two end it, each with their own. Red with each going by how far
/// they have settled themselves, with it asked at each frame anew, with somebody's first frame said once more with more settled, also after it was withdrawn, and with whoever couldn't say at one frame whose it is asked again at a later one.
///
/// In what [`Apart`] says it does come to two now and then. That is only counted.
#[test]
fn whatever_each_has_settled_and_lacks_two_never_end_the_same_thing() {
    let (mut dice, mut once, mut twice) = (Dice(1), 0, Vec::new());
    for world in 0..4_000 {
        for (r, by) in ended(&mut dice, None).into_iter().enumerate() {
            once += usize::from(by.len() == 1);
            if by.len() > 1 {
                twice.push((world, r, by.iter().map(|m| m.0[0]).collect::<Vec<_>>()));
            }
        }
    }
    println!("ended once in {once} rounds, by two in {}", twice.len());
    for apart in [Apart::SaidOtherwise, Apart::OneIsSilent] {
        let all: Vec<usize> = (0..4_000).flat_map(|_| ended(&mut dice, Some(apart))).map(|by| by.len()).collect();
        let of = |n: usize| all.iter().filter(|k| **k == n).count();
        println!("{apart:?}: ended once in {}, by two in {}", of(1), of(2) + of(3));
    }
    assert!(once > 10_000, "it tests little: {once}");
    assert!(twice.is_empty(), "{} of {once}: {:?}", twice.len(), &twice[..twice.len().min(5)]);
}

/// (@engine-architect) Three things that touch, of which each guesses two, and has a copy of the third. Whoever comes first in a round gets both that they guess. Red with the newest version counting for good, and with
/// a copy among those it is drawn from.
#[test]
fn whoever_comes_first_gets_all_that_they_guess() {
    let says = |m: MemberKey, n: u64| {
        let (guess, versions) = match m {
            A => (vec![7, 8], [12, 5, 14]),
            B => (vec![8, 9], [14, 12, 5]),
            _ => (vec![7, 9], [5, 14, 12]),
        };
        Some(if n < 4 { (vec![], vec![]) } else { (guess, (7..10).zip(versions).collect()) })
    };
    let all = turns(&says, 14, None);
    once_each(&all);
    assert!(all[2..5].iter().all(|of| of.iter().all(|x| x.len() < 2)), "{all:?}");
    let theirs = [vec![7, 8], vec![8, 9], vec![7, 9]];
    assert!(all[5..].iter().all(|of| (0..3).any(|m| of[m] == theirs[m])), "{all:?}");
}

/// Somebody lacks 512 places that nobody else has, in every statement for 100 s. Then they still lack one, which somebody else has whole, and
/// after that nothing. Both settle all. Until then this member doesn't say anything anew because of what it no longer keeps of them. Red with
/// the newest one refused once there are too many places: with the first of the two frames nothing settled.
#[test]
fn whoever_lacks_many_places_for_long_is_still_heard() {
    let mut s = Statements::new(A, G);
    let lacking = |f, n| Stated { lacks: (0..n).map(|x| lack(x, false)).collect(), ..fine(B, f) };
    let ranges = HadFrom(Frame(51 * G));
    let settle = |s: &mut Statements, f: u64| s.settle(Frame(f), |_| ALL.to_vec(), &none(), &ranges).map(|f| f.0);
    for (n, lacks) in (1..=50).map(|n| (n, 512)).chain([(51, 1), (52, 0)]) {
        let f = n * G;
        assert_eq!(s.take(&said(B, n, lacking(f, lacks)), Frame(f)), Taken::Kept, "statement {n}");
        assert_eq!(s.take(&said(C, n, fine(C, f)), Frame(f)), Taken::Kept);
        let heard = s.heard(Frame(f));
        assert!(s.own(fine(A, f), heard, Frame(f)).is_some());
        assert_eq!(settle(&mut s, f), (n > 50).then_some(f), "statement {n}");
        assert_eq!(s.outdated(), []);
        let named: usize = s.of(&B).map(|s| s.stated.lacks.len()).sum();
        assert!(named <= MAX_LACKS_KEPT, "statement {n}: {named}");
    }
    assert_eq!(s.went().get(&B), Some(&(51 - MAX_LACKS_KEPT as u64 / 512)));
}

/// One who names places without end is kept within a limit: the oldest go, and one older than all that take up the room isn't taken. What went
/// isn't taken again from somebody who passes it on late, but what its signer says of that frame later is.
#[test]
fn one_member_can_t_fill_the_memory_with_places() {
    let mut s = Statements::new(A, G);
    let many = |f| Stated { lacks: (0..512).map(|x| lack(x, false)).collect(), ..fine(B, f) };
    let taken = (1..=40).filter(|&n| s.take(&said(B, n, many(n * G)), Frame(20 * G)) == Taken::Kept).count();
    assert_eq!(taken, 40);
    let kept = |s: &Statements| s.of(&B).map(|s| s.stated.frame.0 / G).collect::<Vec<_>>();
    let most = MAX_LACKS_KEPT as u64 / 512;
    assert_eq!(kept(&s), (41 - most..=40).collect::<Vec<_>>());
    assert_eq!(s.take(&said(B, 1, many(G)), Frame(20 * G)), Taken::Old, "it went");
    assert_eq!(s.take(&said(B, 41, many(G)), Frame(20 * G)), Taken::TooMuch, "all the others are newer");
    assert_eq!(s.take(&said(B, 42, fine(B, G)), Frame(20 * G)), Taken::Kept);
    let after = said(B, 50, fine(B, 50 * G));
    assert_eq!(s.take(&after, Frame(50 * G)), Taken::Kept, "one that names none is taken always");
    // A new one for the same frame takes the place of the old.
    assert_eq!(s.take(&said(B, 51, many(30 * G)), Frame(50 * G)), Taken::Kept);
    assert_eq!(kept(&s).len() as u64, most + 2);
    s.own(fine(A, 50 * G), Heard::default(), Frame(50 * G));
    s.take(&said(C, 1, fine(C, 50 * G)), Frame(50 * G));
    assert_eq!(settle(&mut s, 50 * G), Some(50 * G));
    assert_eq!(s.take(&said(B, 60, many(51 * G)), Frame(51 * G)), Taken::Kept);
}

/// An earlier frame at which two who miss nothing differ holds up what comes after it, also once they are alike again: what it was
/// about may be gone. Until one of the two states it otherwise, or is gone from before it, or they have been alike for long
/// ([`FITS_AGAIN`]). Red with only the newest frame looked at.
#[test]
fn nothing_settles_past_a_frame_that_is_known_not_to_fit() {
    let odd = |f| {
        let mut odd = fine(B, f);
        odd.with[0].both = Short([0; 16]);
        odd
    };
    let mut s = all_at(&[G, 2 * G, 3 * G]);
    s.take(&said(B, 5, odd(2 * G)), Frame(3 * G));
    // Somebody else is silent there: the difference is known all the same.
    let of_two = |f: Frame| if f.0 == 2 * G { vec![A, B, C, MemberKey([9; 32])] } else { ALL.to_vec() };
    assert_eq!(s.settle(Frame(3 * G), of_two, &none(), &Away::default()), Some(Frame(G)));
    s.look_again();
    assert_eq!(settle(&mut s, 3 * G), None);
    assert_eq!(waits(&s, 3 * G), [], "the last one fits");
    s.take(&said(B, 6, fine(B, 2 * G)), Frame(3 * G));
    assert_eq!(settle(&mut s, 3 * G), Some(3 * G), "stated otherwise");

    // While one of the two misses something, they may only have left out other places so far.
    let mut s = all_at(&[G, 2 * G, 3 * G]);
    s.take(&said(B, 5, Stated { lacks: vec![lack(1, false)], ..odd(2 * G) }), Frame(3 * G));
    assert_eq!(settle(&mut s, 3 * G), Some(3 * G));

    // B is gone, its time at an end before that.
    let mut s = all_at(&[G, 2 * G]);
    s.take(&said(B, 5, odd(2 * G)), Frame(3 * G));
    let two = |m, n| {
        let mut x = fine(m, 3 * G);
        x.with.retain(|w| w.member != B);
        said(m, n, x)
    };
    s.own(two(A, 0).stated, Heard::default(), Frame(3 * G));
    s.take(&two(C, 8), Frame(3 * G));
    let counts = |end: u64| move |f: Frame| if f.0 > end { vec![A, C] } else { ALL.to_vec() };
    assert_eq!(s.settle(Frame(3 * G), counts(2 * G), &none(), &Away::default()), Some(Frame(G)));
    s.look_again();
    assert_eq!(s.settle(Frame(3 * G), counts(G), &none(), &Away::default()), Some(Frame(3 * G)));
}

/// (@engine-architect, batches 499 and 502) B differed and took A's version as of a later frame, or what differed ended by itself. Nobody ever states the old frames anew. Once everything has fitted
/// at five frames in a row, they hold nothing up any more; one among those five that doesn't fit begins it anew, whatever it waits for. Red without that: nothing ever settled again, though all
/// had the same.
#[test]
fn what_differed_once_holds_nobody_up_for_good() {
    let odd = |f| {
        let mut odd = fine(B, f);
        odd.with[0].both = Short([0; 16]);
        odd
    };
    let upto = |n: u64| (1..=n).map(|f| f * G).collect::<Vec<_>>();
    // At 2 G and 3 G they differ.
    let of = |n: u64| {
        let mut s = all_at(&upto(n));
        s.take(&said(B, 50, odd(2 * G)), Frame(n * G));
        s.take(&said(B, 51, odd(3 * G)), Frame(n * G));
        s
    };
    let last = 3 + FITS_AGAIN as u64;
    assert_eq!(settle(&mut of(last - 1), 99 * G), Some(G), "for four");
    assert_eq!(settle(&mut of(last), 99 * G), Some(last * G));
    // As they come in, one after the other.
    let mut s = of(3);
    assert_eq!(settle(&mut s, 99 * G), Some(G));
    for n in 4..=last {
        s.own(fine(A, n * G), Heard::default(), Frame(n * G));
        for m in [B, C] {
            s.take(&said(m, 60 + n, fine(m, n * G)), Frame(n * G));
        }
        assert_eq!(settle(&mut s, 99 * G), (n == last).then_some(last * G), "{n}");
    }
    // Something else is missing in between.
    let late = |n| {
        let mut s = of(n);
        let mut told = fine(C, 5 * G);
        told.with[0].got = Short([0; 16]);
        s.take(&said(C, 50, told), Frame(n * G));
        s
    };
    assert_eq!(settle(&mut late(last), 99 * G), Some(G));
    assert_eq!(settle(&mut late(5 + FITS_AGAIN as u64), 99 * G), Some((5 + FITS_AGAIN as u64) * G));
}

/// (Case 4, `l4-793a`) B left right after 2 G. A gets something of that frame late and states it anew, otherwise than C, who has settled it, and than B, who states nothing any more. Once A and C have fitted at five
/// frames in a row it holds nobody up any more, B's word on it neither. The same goes for another action, for what B told and A never got, and for where the two begin to count anew: until then it may still be on its
/// way. What A told B says nothing from the start, since B is gone (case 45, `l45-923c`). If B comes back it does, for as long. Red with B's last word held against A for good, with all of it passed over at once, and
/// with what was told to B passed over though they are back.
#[test]
fn what_somebody_who_is_gone_had_otherwise_holds_nobody_up_for_good() {
    let counts = |f: Frame| if f.0 > 2 * G { vec![A, C] } else { ALL.to_vec() };
    let two = |m, f| {
        let mut x = fine(m, f);
        x.with.retain(|w| w.member != B);
        x
    };
    let last = 2 + FITS_AGAIN as u64;
    let at = |me: MemberKey, n: u64, from: &[MemberKey], also: fn(&mut With)| {
        let mut s = Statements::new(me, G);
        let mut says = |x: Stated, m: MemberKey, n: u64| {
            let at = x.frame;
            if m == me {
                s.own(x, Heard::default(), at);
            } else {
                s.take(&said(m, n, x), at);
            }
        };
        for (n, f) in [(1, G), (2, 2 * G)] {
            ALL.into_iter().for_each(|m| says(fine(m, f), m, n));
        }
        let mut odd = fine(A, 2 * G);
        odd.with.iter_mut().filter(|w| from.contains(&w.member)).for_each(|w| w.both = Short([0; 16]));
        odd.with.iter_mut().filter(|w| w.member == B).for_each(also);
        says(odd, A, 50);
        for f in 3..=n {
            [A, C].into_iter().for_each(|m| says(two(m, f * G), m, 60 + f));
        }
        let settled = s.settle(Frame(99 * G), counts, &none(), &Away::default());
        (settled, s.take_passed_over())
    };
    // Both who are left come to the same.
    let of = |n: u64, from: &[MemberKey], also: fn(&mut With)| {
        let [a, c] = [A, C].map(|me| at(me, n, from, also));
        assert_eq!(a, c);
        a.0
    };
    // Otherwise than both, and than B alone.
    for from in [&[B, C][..], &[B]] {
        assert_eq!(of(last - 1, from, |_| ()), Some(Frame(G)), "for four, {from:?}");
        assert_eq!(of(last, from, |_| ()), Some(Frame(last * G)), "for five, {from:?}");
    }
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    let odd: [(&str, fn(&mut With)); 3] = [
        ("what never came", |w| w.got = Short([0; 16])),
        ("another action", |w| w.acts = Short([0; 16])),
        ("begun anew", |w| w.since = Frame(G)),
    ];
    for (what, also) in odd {
        assert_eq!(of(last - 1, &[], also), Some(Frame(G)), "for four, {what}");
        assert_eq!(of(last, &[], also), Some(Frame(last * G)), "for five, {what}");
        assert_eq!(at(A, last, &[], also).1, [(Frame(2 * G), vec![B])], "and it is said, {what}");
    }
    assert_eq!(at(A, 3, &[], |w| w.told = Short([0; 16])), (Some(Frame(3 * G)), vec![]), "nobody goes by it any more");
    assert_eq!(of(3, &[], |w| w.told = Short([0; 16])), Some(Frame(3 * G)));

    // B's part ended there, and they went on with the next one.
    let back = |n: u64, also: fn(&mut With)| {
        let mut s = all_at(&(1..=n).map(|f| f * G).collect::<Vec<_>>());
        let mut odd = fine(A, 2 * G);
        odd.with.iter_mut().for_each(also);
        s.own(odd, Heard::default(), Frame(n * G));
        let gap = Gap { begun: Frame(2 * G), last: Frame(2 * G), again: Some(Frame(3 * G)) };
        s.set_ends([(B, gap)].into_iter().collect());
        settle(&mut s, 99 * G)
    };
    let odd: [fn(&mut With); 3] =
        [|w| w.both = Short([0; 16]), |w| w.got = Short([0; 16]), |w| w.told = Short([0; 16])];
    for also in odd {
        assert_eq!([back(last - 1, also), back(last, also)], [Some(G), Some(last * G)]);
    }
    // As long as they are there, both ways.
    for also in &odd[1..] {
        let mut s = all_at(&[G, 2 * G]);
        let mut x = fine(A, 2 * G);
        x.with.iter_mut().filter(|w| w.member == B).for_each(also);
        s.own(x, Heard::default(), Frame(2 * G));
        assert_eq!(settle(&mut s, 99 * G), Some(G));
    }
}

/// B is far behind, though not silent. C got something of an earlier frame late and states it anew; B can't any more. As soon as B says so,
/// their old word on it holds nobody up. Red without B's saying so counted, and with what they say of it afterwards passed over as well.
#[test]
fn what_somebody_can_t_say_anew_any_more_holds_nobody_up() {
    let odd = |f| {
        let mut odd = fine(B, f);
        odd.with.iter_mut().for_each(|w| w.both = Short([0; 16]));
        odd
    };
    let from = |f, x: Stated| Stated { from: Frame(f), ..x };
    let old = |of: u64| {
        let mut s = all_at(&[G, 2 * G, 3 * G]);
        s.take(&said(B, 5, odd(2 * G)), Frame(3 * G));
        assert_eq!(settle(&mut s, 3 * G), Some(G));
        for m in [B, C] {
            s.take(&said(m, 6, from(if m == B { of } else { 0 }, fine(m, 4 * G))), Frame(4 * G));
        }
        s.own(fine(A, 4 * G), Heard::default(), Frame(4 * G));
        s
    };
    assert_eq!(settle(&mut old(2 * G), 4 * G), None, "they can still state it otherwise");
    assert_eq!(settle(&mut old(3 * G), 4 * G), Some(4 * G));
    // What they state of it after that is meant as it is.
    let mut s = old(3 * G);
    s.take(&said(B, 7, odd(2 * G)), Frame(4 * G));
    assert_eq!(settle(&mut s, 4 * G), None);
    // The same for how far their part goes, should they be gone now: up to the last that fits, and not only to before the old one.
    let gone = |s: &Statements| {
        let p = s.parted(&B, None, &[], &none(), &Ends::default(), &Away::default());
        p.expect("all of mine is stated").fits
    };
    assert_eq!([gone(&old(2 * G)), gone(&old(3 * G))], [Frame(G), Frame(4 * G)]);
    // Until they have forgotten more; and it is the statement with the higher number that says it, whichever comes first.
    let mut s = old(3 * G);
    s.take(&said(B, 9, from(4 * G, fine(B, 5 * G))), Frame(5 * G));
    s.take(&said(B, 8, odd(2 * G)), Frame(5 * G));
    assert_eq!(settle(&mut s, 4 * G), Some(4 * G));
}

/// B was there first, and A comes in. While A still lacked a place, the two fitted at 2 G, and that settled it for B. Then A gets the
/// place and states 2 G with it. B doesn't state anew what is settled, so their word leaves the place out for good. It holds A up only until B
/// has said how far it is settled for them. Not if B states it once more after that. Red without what is settled for the others looked at.
#[test]
fn what_is_settled_for_the_others_holds_nobody_up_who_came_later() {
    let left_out = |f| {
        let mut old = fine(B, f);
        old.with.iter_mut().for_each(|w| w.both = Short([0; 16]));
        old
    };
    let has_settled = |f, x: Stated| Stated { settled: Frame(f), ..x };
    let of = |settled: u64| {
        let mut s = all_at(&[G, 2 * G, 3 * G]);
        s.take(&said(B, 5, left_out(2 * G)), Frame(3 * G));
        s.own(fine(A, 4 * G), Heard::default(), Frame(4 * G));
        s.take(&said(B, 6, has_settled(settled, fine(B, 4 * G))), Frame(4 * G));
        s.take(&said(C, 6, fine(C, 4 * G)), Frame(4 * G));
        s
    };
    assert_eq!(settle(&mut of(G), 4 * G), Some(G), "B may still put it right");
    assert_eq!(settle(&mut of(2 * G), 4 * G), Some(4 * G));
    // Something late opened it again for B, and this is what they have there now.
    let mut s = of(2 * G);
    s.take(&said(B, 8, left_out(2 * G)), Frame(4 * G));
    assert_eq!(settle(&mut s, 4 * G), Some(G));
    s.take(&said(B, 7, has_settled(3 * G, fine(B, 5 * G))), Frame(5 * G));
    assert_eq!(settle(&mut s, 4 * G), None, "said before that");
    s.take(&said(B, 9, has_settled(2 * G, fine(B, 6 * G))), Frame(6 * G));
    assert_eq!(settle(&mut s, 4 * G), Some(4 * G));
    // (@chunks-reviewer) What B's next game has settled says nothing of what the one before stated, and takes nothing back that this one said.
    // Red with the numbers of all games compared.
    let next = |n: u64| (1 << 32) | n;
    let after_a_crash = |settled| {
        let mut s = of(settled);
        s.take(&said(B, next(1), has_settled(4 * G, fine(B, 5 * G))), Frame(5 * G));
        s
    };
    assert_eq!(settle(&mut after_a_crash(G), 4 * G), Some(G));
    assert_eq!(settle(&mut after_a_crash(2 * G), 4 * G), Some(4 * G));
}

/// The same with C gone after 2 G. What A and C had there still has to fit, whatever B has settled: nobody else would notice.
#[test]
fn an_old_word_of_another_s_doesn_t_hide_what_one_who_is_gone_told() {
    for told in [true, false] {
        let mut s = all_at(&[G, 2 * G]);
        let mut old = fine(B, 2 * G);
        old.with.iter_mut().for_each(|w| w.both = Short([0; 16]));
        s.take(&said(B, 5, old), Frame(3 * G));
        let mut of_c = fine(C, 2 * G);
        if !told {
            of_c.with[0].told = Short([7; 16]);
        }
        s.take(&said(C, 5, of_c), Frame(3 * G));
        let two = |m| {
            let mut x = fine(m, 3 * G);
            x.with.retain(|w| w.member != C);
            x
        };
        s.own(two(A), Heard::default(), Frame(3 * G));
        s.take(&said(B, 6, Stated { settled: Frame(2 * G), ..two(B) }), Frame(3 * G));
        let counts = |f: Frame| if f.0 > 2 * G { vec![A, B] } else { ALL.to_vec() };
        let want = if told { 3 * G } else { G };
        assert_eq!(s.settle(Frame(3 * G), counts, &none(), &Away::default()), Some(Frame(want)), "{told}");
    }
}

/// C is gone after 2 G, and B lacks so many places from there on that its statement of 2 G isn't kept any more. What A and C had there still has to
/// fit: nobody else would notice. If C lacked something there that only B had, it holds nothing up. Red with that looked at: nothing would ever settle again.
#[test]
fn what_isn_t_kept_of_another_doesn_t_hide_what_one_who_is_gone_told() {
    for (told, lacked) in [(true, false), (false, false), (true, true)] {
        let mut s = all_at(&[G]);
        assert_eq!(settle(&mut s, G), Some(G));
        let many = |x: Stated| Stated { lacks: (0..512).map(|x| lack(x, false)).collect(), ..x };
        let two = |m, f| {
            let mut x = fine(m, f);
            x.with.retain(|w| w.member != C);
            x
        };
        let mut of_c = fine(C, 2 * G);
        if !told {
            of_c.with[0].told = Short([7; 16]);
        }
        if lacked {
            of_c.lacks = vec![lack(1_000, false)];
        }
        s.own(fine(A, 2 * G), Heard::default(), Frame(2 * G));
        assert_eq!(s.take(&said(C, 2, of_c), Frame(2 * G)), Taken::Kept);
        assert_eq!(s.take(&said(B, 2, many(fine(B, 2 * G))), Frame(2 * G)), Taken::Kept);
        for n in 3..=40 {
            s.own(two(A, n * G), Heard::default(), Frame(n * G));
            s.take(&said(B, n, many(two(B, n * G))), Frame(n * G));
        }
        s.own(two(A, 41 * G), Heard::default(), Frame(41 * G));
        assert_eq!(s.take(&said(B, 41, two(B, 41 * G)), Frame(41 * G)), Taken::Kept);
        let counts = |f: Frame| if f.0 > 2 * G { vec![A, B] } else { ALL.to_vec() };
        let settled = s.settle(Frame(41 * G), counts, &none(), &Away(vec![A, C]));
        println!("told {told}, lacked {lacked}: settled {settled:?}, B's kept: {}", s.of(&B).count());
        assert_eq!(settled, told.then_some(Frame(41 * G)), "{told}, {lacked}");
    }
}

/// Whoever is gone is compared up to their end before anything after it settles. Red with the frames after it looked at
/// alone: what they told only one of the others would never show.
#[test]
fn a_frame_after_somebody_s_end_waits_for_the_last_one_with_them() {
    let mut s = all_at(&[G, 2 * G]);
    // C told something that B never got, and is gone.
    let mut odd = fine(B, 2 * G);
    odd.with[1].got = Short([0; 16]);
    s.take(&said(B, 5, odd), Frame(3 * G));
    let two = |m| {
        let mut x = fine(m, 3 * G);
        x.with.retain(|w| w.member != C);
        x
    };
    s.own(two(A), Heard::default(), Frame(3 * G));
    s.take(&said(B, 6, two(B)), Frame(3 * G));
    let counts = |f: Frame| if f.0 > 2 * G { vec![A, B] } else { ALL.to_vec() };
    assert_eq!(s.settle(Frame(3 * G), counts, &none(), &Away::default()), Some(Frame(G)));
    assert_eq!(s.waits(Frame(3 * G), Frame(3 * G), &[A, B], &none(), &Away::default()), [], "it fits by itself");
    // It came after all.
    s.take(&said(B, 7, fine(B, 2 * G)), Frame(3 * G));
    assert_eq!(s.settle(Frame(3 * G), counts, &none(), &Away::default()), Some(Frame(3 * G)));
}

/// (842) B says that C's part isn't in yet, until a newer statement of theirs no longer does.
#[test]
fn whose_part_somebody_lacks_is_what_they_said_last() {
    let mut s = all_at(&[G]);
    assert_eq!(s.lack_a_part(&B), []);
    let mut without = fine(B, 2 * G);
    without.with.iter_mut().filter(|w| w.member == C).for_each(|w| w.acts = With::not_in_yet(&B));
    s.take(&said(B, 5, without), Frame(2 * G));
    assert_eq!([s.lack_a_part(&B), s.lack_a_part(&A)], [vec![C], vec![]]);
    s.take(&said(B, 6, fine(B, 3 * G)), Frame(3 * G));
    assert_eq!(s.lack_a_part(&B), []);
}

/// (Case 44) C comes and leaves while B lacks a place, or only guesses something. B gets it later, and states what came before that no more. What B lacked there says nothing of C, so it holds nothing up; what C told B and
/// never came does until A and B have fitted at [`FITS_AGAIN`] frames in a row. The same for what was between A and B there, who are both still here: that B hadn't put in all of A's yet, or that the two counted from different frames.
/// That B and C had other things there though neither lacked any holds nothing up either once A and B have fitted at [`FITS_AGAIN`] frames in a row, and that is meant so: see
/// [`what_somebody_who_is_gone_had_otherwise_holds_nobody_up_for_good`]. Red with what B lacked
/// counted (nothing would ever settle again), with A and B compared there, with what B and C both have compared all the same, and with nothing compared at all.
#[test]
fn what_somebody_lacked_as_another_one_left_holds_nothing_up_once_they_have_it() {
    type Change = fn(&mut Stated);
    let nothing: Change = |_| {};
    let lacks: Change = |x| x.lacks = vec![lack(1, false)];
    let guesses: Change = |x| x.open = vec![ObjectId::from_u128(7)];
    // C had gone before they had heard that B lacks it, and left out nothing.
    let not_heard: Change = |x| (x.lacks, x.with[1].both) = (vec![lack(1, false)], Short([0; 16]));
    let not_come: Change = |x| (x.lacks, x.with[1].got) = (vec![lack(1, false)], Short([0; 16]));
    let otherwise: Change = |x| x.with[1].both = Short([0; 16]);
    let other_actions: Change = |x| x.with[0].acts = Short([0; 16]);
    let anew: Change = |x| x.with[0].since = Frame(7);
    // Each with whether it goes on at once.
    for (what, change, at_once) in [
        ("nothing", nothing, true),
        ("lacks", lacks, true),
        ("guesses", guesses, true),
        ("not heard", not_heard, true),
        ("not come", not_come, false),
        ("otherwise", otherwise, false),
        ("other actions", other_actions, true),
        ("anew", anew, true),
    ] {
        // C leaves after 2 G, or is back at 4 G and leaves again after 5 G, as in that game.
        for twice in [false, true] {
            let with_c = |f: u64| f <= 2 || twice && (4..=5).contains(&f);
            let counts = |f: Frame| if with_c(f.0 / G) { ALL.to_vec() } else { vec![A, B] };
            let settle =
                |s: &mut Statements, f| s.settle(Frame(f * G), counts, &none(), &Away(vec![A, C])).map(|f| f.0 / G);
            let of = |m, f: u64| {
                let mut x = fine(m, f * G);
                x.with.retain(|w| w.member != C || with_c(f));
                x
            };
            let (mut s, back) = (all_at(&[G, 2 * G]), if twice { 6 } else { 3 });
            for f in 2..=12 {
                let mut of_b = of(B, f);
                if with_c(f) {
                    change(&mut of_b);
                } else if f <= back {
                    // B still lacks it there: whatever C did, that waits.
                    of_b.lacks = vec![lack(1, false)];
                }
                s.own(of(A, f), Heard::default(), Frame(f * G));
                s.take(&said(B, 10 + f, of_b), Frame(f * G));
                if with_c(f) {
                    s.take(&said(C, 10 + f, of(C, f)), Frame(f * G));
                }
                if f == back {
                    let last = if what != "nothing" {
                        1
                    } else if twice {
                        5
                    } else {
                        2
                    };
                    assert_eq!(settle(&mut s, f), Some(last), "{what}, twice {twice}");
                }
                if f == back + FITS_AGAIN as u64 - 1 {
                    assert_eq!(settle(&mut s, f), at_once.then_some(f), "{what}, twice {twice}: one too few");
                }
            }
            assert_eq!(settle(&mut s, 12), Some(12), "{what}, twice {twice}");
        }
    }
}

/// When it becomes known where the time of somebody gone ended, everybody has stated later frames already, with them in it, and all of
/// that fits together. None of it counts any more: each has to be stated again without them. Found in the model of settling (seed 85).
/// Red without a look at whom a statement reckons with.
#[test]
fn what_was_stated_before_an_end_was_known_doesn_t_count_after_it() {
    let mut s = all_at(&[G, 2 * G]);
    let gap = Gap { begun: Frame(2 * G), last: Frame(G), again: None };
    s.set_ends([(C, gap)].into_iter().collect());
    let counts = |f: Frame| if f.0 > G { vec![A, B] } else { ALL.to_vec() };
    let now = Frame(2 * G);
    assert_eq!(s.settle(now, counts, &none(), &Away::default()), Some(Frame(G)));
    assert_eq!(s.waits(now, now, &[A, B], &none(), &Away::default()), [Wait::Reckons(A), Wait::Reckons(B)]);
    for m in [A, B] {
        let mut x = fine(m, 2 * G);
        x.with.retain(|w| w.member != C);
        if m == A { drop(s.own(x, Heard::default(), now)) } else { drop(s.take(&said(m, 6, x), now)) }
    }
    assert_eq!(s.settle(now, counts, &none(), &Away::default()), Some(now));
}

/// The same for somebody who counts again since: what was told them before that is in no later statement. Red with only those
/// looked at who don't count at the newest frame.
#[test]
fn a_frame_after_somebody_went_on_waits_for_the_last_one_before() {
    let mut s = all_at(&[G, 2 * G, 3 * G]);
    let mut odd = fine(B, G);
    odd.with[1].got = Short([0; 16]);
    s.take(&said(B, 5, odd), Frame(3 * G));
    let gap = Gap { begun: Frame(2 * G), last: Frame(G), again: Some(Frame(2 * G + 1)) };
    s.set_ends([(C, gap)].into_iter().collect());
    let counts = |f: Frame| if f.0 == 2 * G { vec![A, B] } else { ALL.to_vec() };
    for (m, n) in [(A, 0), (B, 6)] {
        let mut x = fine(m, 2 * G);
        x.with.retain(|w| w.member != C);
        if m == A { drop(s.own(x, Heard::default(), Frame(3 * G))) } else { drop(s.take(&said(m, n, x), Frame(3 * G))) }
    }
    assert_eq!(s.settle(Frame(3 * G), counts, &none(), &Away::default()), None);
    assert_eq!(s.waits(Frame(3 * G), Frame(3 * G), &ALL, &none(), &Away::default()), [], "it fits by itself");
    s.take(&said(B, 7, fine(B, G)), Frame(3 * G));
    assert_eq!(s.settle(Frame(3 * G), counts, &none(), &Away::default()), Some(Frame(3 * G)));
}

/// Somebody whom nobody hears isn't waited for, but what they stated before still counts. Red with them left out, or waited for.
#[test]
fn what_is_said_of_one_who_is_gone_goes_by_what_a_silent_one_stated() {
    let of_c = |s: &Statements| {
        let p = s.parted(&C, None, &[], &BTreeSet::from([B]), &Ends::default(), &Away::default());
        p.expect("all of mine is stated").fits
    };
    let mut s = all_at(&[G, 2 * G]);
    s.own(fine(A, 3 * G), Heard::default(), Frame(3 * G));
    s.take(&said(C, 8, fine(C, 3 * G)), Frame(3 * G));
    assert_eq!(of_c(&s), Frame(3 * G), "B hasn't stated that");
    let mut odd = fine(B, 2 * G);
    odd.with[1].both = Short([0; 16]);
    s.take(&said(B, 9, odd.clone()), Frame(3 * G));
    assert_eq!(of_c(&s), Frame(G));
    // It says itself that all was settled up to a later frame: then C's part fitted with it there, whatever this one knows.
    s.take(&said(B, 10, Stated { settled: Frame(2 * G), ..odd }), Frame(3 * G));
    assert_eq!(of_c(&s), Frame(3 * G));
}

/// Who doesn't fit with me, since when, and whether it is about the actions. Not while something is on its way by itself: told and
/// not come, or named as missing. Red with only the newest frame looked at (`fitted`), and with any reason to wait taken for it.
#[test]
fn whom_mine_dont_fit_with() {
    let mut s = all_at(&[G, 2 * G, 3 * G, 4 * G]);
    let unlike = |s: &Statements, before| {
        let all = s.unlike(Frame(before)).into_iter();
        all.map(|u| (u.with, u.fitted.map(|f| f.0 / G), u.now.0 / G, u.acts)).collect::<Vec<_>>()
    };
    assert_eq!(unlike(&s, 9 * G), []);
    let state = |s: &mut Statements, m, n, f, change: fn(&mut Stated)| {
        let mut x = fine(m, f);
        change(&mut x);
        s.take(&said(m, n, x), Frame(4 * G));
    };
    for (n, f) in [(20, 3 * G), (21, 4 * G)] {
        state(&mut s, B, n, f, |x| x.with[0].acts = Short([0; 16]));
    }
    state(&mut s, C, 20, 4 * G, |x| x.with[0].both = Short([0; 16]));
    assert_eq!(unlike(&s, 9 * G), [(B, Some(2), 4, true), (C, Some(3), 4, false)]);
    assert_eq!(unlike(&s, 4 * G), [(B, Some(2), 3, true)], "the newest may still come");
    state(&mut s, C, 21, 4 * G, |x| (x.with[0].both, x.more) = (Short([0; 16]), true));
    state(&mut s, B, 22, 4 * G, |x| x.with[0].got = Short([0; 16]));
    assert_eq!(unlike(&s, 9 * G), []);
}

/// Up to where somebody states to have got just what they were told: the newest such frame, whatever is on its way after it and whatever else
/// differs. Red with the newest frame that is settled, or with what I got from them.
#[test]
fn up_to_where_somebody_got_all_they_were_told() {
    let mut s = all_at(&[G, 2 * G, 3 * G, 4 * G]);
    let to = |s: &Statements, m| s.told_right_to(&m).map(|f| f.0 / G);
    assert_eq!((to(&s, B), to(&s, C)), (Some(4), Some(4)));
    let state = |s: &mut Statements, n, f, change: fn(&mut Stated)| {
        let mut x = fine(B, f);
        change(&mut x);
        s.take(&said(B, n, x), Frame(4 * G));
    };
    state(&mut s, 20, 4 * G, |x| x.with[0].got = Short([0; 16]));
    assert_eq!((to(&s, B), to(&s, C)), (Some(3), Some(4)));
    state(&mut s, 21, 3 * G, |x| (x.with[0].got, x.with[0].both) = (Short([0; 16]), Short([0; 16])));
    state(&mut s, 22, 2 * G, |x| (x.with[0].told, x.with[0].both) = (Short([0; 16]), Short([0; 16])));
    assert_eq!((to(&s, B), to(&s, C)), (Some(2), Some(4)));
    // Told anew since they came back: until both count from the same frame on, nothing is known to be there.
    for (n, f) in [(23, G), (24, 2 * G)] {
        state(&mut s, n, f, |x| x.with[0].since = Frame(7));
    }
    assert_eq!((to(&s, B), to(&s, C)), (None, Some(4)));
}

/// Who has something else of what the two told each other now, and up to where they had the same: both ways, by the newest frame that both have stated. Nobody who counts it from another
/// frame. Red with one of the two ways left out, and with those who count from another frame named.
#[test]
fn whoever_has_something_else_of_what_was_told_is_named_with_the_last_frame_that_fits() {
    let mut s = all_at(&[G, 2 * G, 3 * G, 4 * G]);
    let to = |s: &Statements| -> Vec<_> {
        s.told_unlike(99 * G).iter().map(|u| (u.who, u.at.0 / G, u.told, u.got, u.fits.map(|f| f.0 / G))).collect()
    };
    assert_eq!(to(&s), []);
    let state = |s: &mut Statements, n, f, change: fn(&mut Stated)| {
        let mut x = fine(B, f);
        change(&mut x);
        s.take(&said(B, n, x), Frame(4 * G));
    };
    // What isn't so any more at the newest frame isn't named.
    state(&mut s, 20, 3 * G, |x| x.with[0].got = Short([0; 16]));
    assert_eq!(to(&s), []);
    state(&mut s, 21, 4 * G, |x| x.with[0].got = Short([0; 16]));
    assert_eq!(to(&s), [(B, 4, true, false, Some(2))]);
    state(&mut s, 22, 2 * G, |x| x.with[0].told = Short([0; 16]));
    assert_eq!(to(&s), [(B, 4, true, false, Some(1))]);
    state(&mut s, 23, G, |x| x.with[0].since = Frame(7));
    assert_eq!(to(&s), [(B, 4, true, false, None)]);
    state(&mut s, 24, 4 * G, |x| (x.with[0].told, x.with[0].since) = (Short([0; 16]), Frame(7)));
    assert_eq!(to(&s), []);
    // The actions that both were to have are among it (friend's game of batch 700). Red without them.
    state(&mut s, 25, 3 * G, |_| {});
    state(&mut s, 26, 4 * G, |x| x.with[0].acts = Short([0; 16]));
    assert_eq!(to(&s), [(B, 4, false, false, Some(3))]);
    assert!(s.told_unlike(99 * G)[0].acts);
}

/// (@chunks-reviewer, @engine-architect) Words that are 20 seconds behind on a slow line have only parted what comes after that, and whoever is as far behind with stating is found all the same,
/// as long as it is looked back for half a minute: however often is stated, and however far ahead somebody else has stated. Red with a number of stated frames looked at, and with the half
/// minute reckoned from the newest frame that anybody has stated.
#[test]
fn what_was_told_is_compared_as_far_back_in_time_as_a_slow_line_is_behind() {
    const S: u64 = 60;
    // Twice a second, or once in two of them.
    for every in [S / 2, 2 * S] {
        let (late, last) = (40 * S, 60 * S);
        let frames = |to: u64| (1..=to / every).map(|n| n * every).collect::<Vec<_>>();
        let all = |to: u64| {
            let mut s = Statements::new(A, every);
            for f in frames(to) {
                s.own(fine(A, f), Heard::default(), Frame(f)).expect("stated");
                s.take(&said(B, f, fine(B, f)), Frame(f));
            }
            s
        };
        let without = |s: &mut Statements, f: u64| {
            let mut x = fine(B, f);
            x.with[0].got = Short([0; 16]);
            s.take(&said(B, 10_000 + f, x), Frame(last));
        };
        let to = |s: &Statements, back: u64| -> Vec<_> {
            s.told_unlike(back * S).iter().map(|u| (u.who, u.at.0, u.fits.map(|f| f.0))).collect()
        };
        let mut s = all(last);
        frames(last).into_iter().filter(|f| *f > late).for_each(|f| without(&mut s, f));
        // Whoever states far ahead moves nothing.
        let ahead = last + AHEAD * every;
        assert_eq!(s.take(&said(C, 1, fine(C, ahead)), Frame(last)), Taken::Kept);
        assert_eq!((to(&s, 30), to(&s, 10)), (vec![(B, last, Some(late))], vec![(B, last, None)]), "{every}");
        // B has stated only up to there, and it isn't the same there.
        let mut s = all(late);
        without(&mut s, late);
        for f in frames(last).into_iter().filter(|f| *f > late) {
            s.own(fine(A, f), Heard::default(), Frame(f)).expect("stated");
        }
        assert_eq!((to(&s, 30), to(&s, 10)), (vec![(B, late, Some(late - every))], vec![]), "{every}");
    }
}

/// Two didn't fit for some frames, as while a push counts, and fit again since. Nothing settles past the first of them, so it is named
/// until it fits. Not if something is on its way there by itself. Red with only the newest frames looked at.
#[test]
fn whoever_fits_again_and_did_not_before_is_named_for_that_frame() {
    let all: Vec<u64> = (1..=12).map(|n| n * G).collect();
    let mut s = all_at(&all);
    let unlike = |s: &Statements| {
        let all = s.unlike(Frame(99 * G)).into_iter();
        all.map(|u| (u.with, u.fitted.map(|f| f.0 / G), u.now.0 / G, u.acts)).collect::<Vec<_>>()
    };
    let state = |s: &mut Statements, n, f, change: fn(&mut Stated)| {
        let mut x = fine(B, f * G);
        change(&mut x);
        s.take(&said(B, n, x), Frame(12 * G));
    };
    state(&mut s, 20, 3, |x| x.with[0].acts = Short([0; 16]));
    state(&mut s, 21, 4, |x| x.with[0].acts = Short([0; 16]));
    assert_eq!(unlike(&s), [(B, Some(2), 3, true)]);
    state(&mut s, 22, 3, |_| {});
    assert_eq!(unlike(&s), [(B, Some(3), 4, true)]);
    state(&mut s, 23, 2, |x| x.with[0].got = Short([0; 16]));
    assert_eq!(unlike(&s), []);
    state(&mut s, 24, 2, |_| {});
    state(&mut s, 25, 4, |_| {});
    assert_eq!(unlike(&s), []);
}

/// For the log: the newest frame that has had time, and an older one only if that fits and is held up by it.
#[test]
fn what_holds_it_up_is_named() {
    let mut s = all_at(&[G, 2 * G]);
    let held_up = |s: &Statements, before| {
        let w = s.held_up(Frame(before), Frame(9 * G), |_| ALL.to_vec(), &none(), &Away::default())?;
        Some((w.0.0 / G, w.1.iter().map(Wait::about).collect::<Vec<_>>()))
    };
    assert_eq!(held_up(&s, 9 * G), None);
    let mut odd = fine(B, G);
    odd.with[0].both = Short([0; 16]);
    s.take(&said(B, 9, odd), Frame(3 * G));
    assert_eq!(held_up(&s, 9 * G), Some((1, vec![(vec![A, B], "differ")])));
    s.own(fine(A, 3 * G), Heard::default(), Frame(3 * G));
    s.take(&said(C, 9, fine(C, 3 * G)), Frame(3 * G));
    assert_eq!(held_up(&s, 9 * G), Some((3, vec![(vec![B], "unstated")])));
    assert_eq!(held_up(&s, 3 * G), Some((1, vec![(vec![A, B], "differ")])), "it may still be on its way");
    s.take(&said(B, 10, fine(B, 3 * G)), Frame(3 * G));
    assert_eq!(s.settle(Frame(3 * G), |_| ALL.to_vec(), &none(), &Away::default()), None);
    s.take(&said(B, 11, fine(B, G)), Frame(3 * G));
    assert_eq!(settle(&mut s, 3 * G), Some(3 * G));
    assert_eq!(held_up(&s, 9 * G), None);
}

/// Of one who is gone: up to where my own statement fits with theirs, never below what I have settled.
#[test]
fn what_is_said_of_one_who_is_gone() {
    let mut s = all_at(&[G, 2 * G, 3 * G, 4 * G]);
    let mut odd = fine(C, 4 * G);
    odd.with[0].got = Short([0; 16]);
    s.take(&said(C, 9, odd), Frame(4 * G));
    let no_ends = Ends::default();
    let of_c = |s: &Statements, others: &[MemberKey], ends: &Ends| {
        s.parted(&C, None, others, &none(), ends, &Away::default()).expect("all of mine is stated")
    };
    let p = of_c(&s, &[], &no_ends);
    assert_eq!((p.fits, p.settled, p.last), (Frame(3 * G), Frame(0), 9));
    // What C guessed at 3 G nobody has for real, and nobody will.
    let guess = |n, x: Stated| said(C, n, Stated { open: vec![ObjectId::from_u128(7)], ..x });
    s.take(&guess(10, fine(C, 3 * G)), Frame(4 * G));
    assert_eq!(of_c(&s, &[], &no_ends).fits, Frame(2 * G));
    s.take(&said(C, 11, fine(C, 3 * G)), Frame(4 * G));
    let mut late = fine(B, 3 * G);
    late.actions = Hash([0; 32]);
    s.take(&said(B, 9, late), Frame(4 * G));
    assert_eq!(settle(&mut s, 3 * G), Some(2 * G));
    let p = of_c(&s, &[], &no_ends);
    assert_eq!((p.fits, p.settled), (Frame(3 * G), Frame(2 * G)), "what doesn't fit with B is another matter");
    // Unless B is gone too. Red with only this member's own statement compared: what C told rests on a part of B's that C
    // never got.
    assert_eq!(of_c(&s, &[B, C], &no_ends).fits, Frame(2 * G));
    // B's time ended at 2 G, and C never heard of it: C's statement past that was computed with B's part. Red with `with` not
    // looked at.
    let ends: Ends = [(B, Gap { begun: Frame(5 * G), last: Frame(2 * G), again: None })].into_iter().collect();
    let p = of_c(&s, &[B], &ends);
    assert_eq!((p.fits, p.reckons_with), (Frame(2 * G), BTreeMap::from([(B, Frame(5 * G))])));
    // Had C heard of it, it would count.
    let mut knew = fine(C, 3 * G);
    knew.with.retain(|w| w.member != B);
    s.take(&said(C, 12, knew), Frame(4 * G));
    assert_eq!(of_c(&s, &[B], &ends).fits, Frame(3 * G));
    // Of somebody who named their last statement themselves, later ones don't count. Red with all of them looked at.
    let until = |n| s.parted(&C, Some(n), &[], &none(), &no_ends, &Away::default()).map(|p| (p.fits, p.last));
    assert_eq!((until(12), until(11)), (Some((Frame(3 * G), 12)), Some((Frame(2 * G), 11))));
    // Nothing is said while what I hold is being worked out again.
    s.withdraw(Frame(3 * G));
    assert_eq!(s.parted(&C, None, &[B], &none(), &ends, &Away::default()), None);
}

/// Two go on without a third who is silent, also past what the third said last though it doesn't fit: something of it was lost.
/// They still name it, as one who counts. Red with the silent one waited for, or its last statement compared. Once it is back
/// it counts like anybody, and what was settled without it can be opened again.
#[test]
fn nobody_waits_for_one_who_is_silent() {
    let mut s = all_at(&[G, 2 * G]);
    let mut odd = fine(C, 2 * G);
    odd.with[0].got = Short([0; 16]);
    s.take(&said(C, 9, odd), Frame(3 * G));
    s.own(fine(A, 3 * G), Heard::default(), Frame(3 * G));
    s.take(&said(B, 9, fine(B, 3 * G)), Frame(3 * G));
    let settle = |s: &mut Statements, silent: &[MemberKey]| {
        s.look_again();
        let silent = silent.iter().copied().collect();
        s.settle(Frame(3 * G), |_| ALL.to_vec(), &silent, &Away::default()).map(|f| f.0 / G)
    };
    assert_eq!(settle(&mut s, &[]), Some(1));
    assert_eq!(settle(&mut s, &[C]), Some(3));
    // The two who are here still have to fit with each other.
    let mut other = all_at(&[G]);
    let mut odd = fine(B, G);
    odd.with[0].both = Short([0; 16]);
    other.take(&said(B, 9, odd), Frame(G));
    assert_eq!(settle(&mut other, &[C]), None);
    // It is back, with something it did after 1 G.
    s.reopen(Frame(G + 1));
    s.withdraw(Frame(G + 1));
    assert_eq!((s.settled(), settle(&mut s, &[])), (Some(Frame(G)), None));
}

/// C was away and is back, and B settles without them as fast as A does. What A said of a settled frame stays for C to find, whatever is
/// worked out again, and is said anew when something was told of it since, under a number of its own. C takes that. B, who looks for
/// nobody, doesn't, and what is settled stays so. Red with what is settled taken back, and with nothing said of it any more.
#[test]
fn what_is_settled_is_still_said_to_whoever_is_back() {
    let mut s = all_at(&[G, 2 * G]);
    assert_eq!(settle(&mut s, 2 * G), Some(2 * G));
    let mut told = fine(A, 2 * G);
    told.with[1].got = Short([7; 16]);
    assert!(!s.states(Frame(2 * G), Frame(3 * G)));
    assert_eq!(s.own(told.clone(), Heard::default(), Frame(3 * G)), None, "nobody is looked for");
    s.look_for(BTreeSet::from([C]));
    s.withdraw(Frame(0));
    assert!(s.fits_from(&C, Frame(2 * G)), "it stays as it was said");
    assert!(s.states(Frame(2 * G), Frame(3 * G)) && !s.states(Frame(2 * G + 1), Frame(3 * G)));
    let again = s.own(told, Heard::default(), Frame(3 * G)).expect("said anew");
    assert!(again.number > 2 && !s.fits_from(&C, Frame(2 * G)));
    assert_eq!((s.settled(), settle(&mut s, 3 * G)), (Some(Frame(2 * G)), None));
    // C has settled it alone, and looks for the two.
    let mut theirs = Statements::new(C, G);
    theirs.look_for(BTreeSet::from([A, B]));
    let mut mine = fine(C, 2 * G);
    mine.with[0].told = Short([7; 16]);
    assert!(theirs.own(mine, Heard::default(), Frame(3 * G)).is_some());
    let alone = |s: &mut Statements| {
        s.settle(Frame(2 * G), |_| ALL.to_vec(), &BTreeSet::from([A, B]), &Away::default()).map(|f| f.0)
    };
    assert_eq!(alone(&mut theirs), Some(2 * G));
    assert_eq!(theirs.take(&said(A, again.number, again.stated.clone()), Frame(3 * G)), Taken::Kept);
    assert!(theirs.fits_from(&A, Frame(2 * G)));
    // B.
    let mut other = Statements::new(B, G);
    assert!(other.own(fine(B, 2 * G), Heard::default(), Frame(2 * G)).is_some());
    for (n, m) in [(1, A), (2, C)] {
        assert_eq!(other.take(&said(m, n, fine(m, 2 * G)), Frame(2 * G)), Taken::Kept);
    }
    assert_eq!(settle(&mut other, 2 * G), Some(2 * G));
    assert_eq!(other.take(&said(A, again.number, again.stated), Frame(3 * G)), Taken::OutOfWindow);
    assert!(other.fits_from(&A, Frame(2 * G)) && other.settled() == Some(Frame(2 * G)));
}

/// (Case 46, `l46-905`; @chunks-reviewer, @engine-architect) `B` guesses a thing, and two of the three have some other place otherwise. That is put right only once nobody guesses anything, so it holds up no guess: it ends
/// for exactly one, by either rule. But not as long as somebody may not have heard of the guess, who could have the thing for certain, nor with anything told on its way, with other actions, or with somebody who
/// vouches for it. Red with any difference holding it up, and with none.
#[test]
fn what_differs_elsewhere_holds_up_no_guess() {
    let thing = ObjectId::from_u128(7);
    type Change = fn(&mut Stated);
    let whose = |by: MemberKey, change: Change, copies: bool| -> Vec<MemberKey> {
        let ours = |me: MemberKey| {
            let mut s = Statements::new(me, G);
            for m in ALL {
                let mut x = fine(m, 2 * G);
                x.open = (m == B).then_some(thing).into_iter().collect();
                if copies {
                    x.copies = [(A, 10), (B, 20)].iter().filter(|c| c.0 == m).map(|c| (thing, Frame(c.1))).collect();
                }
                if m == by {
                    change(&mut x);
                }
                if m == me {
                    assert!(s.own(x, Heard::default(), Frame(9 * G)).is_some());
                } else {
                    assert_eq!(s.take(&said(m, 1, x), Frame(9 * G)), Taken::Kept);
                }
            }
            match copies {
                false => s
                    .is_ours_to_say(Round::of(Frame(2 * G), 2 * G), Frame(9 * G), |_| ALL.to_vec(), &none(), &nobodys)
                    .len(),
                true => s
                    .newest_copies(Round::of(Frame(2 * G), 2 * G), Frame(9 * G), |_| ALL.to_vec(), &none(), &nobodys)
                    .len(),
            }
        };
        ALL.into_iter().filter(|m| ours(*m) > 0).collect()
    };
    let otherwise: Change = |x| x.with.iter_mut().for_each(|w| w.both = Short([0; 16]));
    let not_heard: Change = |x| x.with.iter_mut().for_each(|w| (w.both, w.left) = (Short([0; 16]), Short([0; 16])));
    let untold: Change = |x| x.with.iter_mut().for_each(|w| (w.both, w.got) = (Short([0; 16]), Short([0; 16])));
    let acted: Change = |x| x.with.iter_mut().for_each(|w| (w.both, w.acts) = (Short([0; 16]), Short([0; 16])));
    let anew: Change = |x| x.with.iter_mut().for_each(|w| (w.both, w.since) = (Short([0; 16]), Frame(1)));
    let vouches: Change = |x| {
        x.with.iter_mut().for_each(|w| w.both = Short([0; 16]));
        x.vouched = vec![ObjectId::from_u128(7)];
    };
    for copies in [false, true] {
        for by in ALL {
            assert_eq!(whose(by, |_| {}, copies), [B], "all is the same");
            assert_eq!(whose(by, otherwise, copies), [B], "{by:?} has something else otherwise, copies {copies}");
            for (what, change) in [("not heard", not_heard), ("untold", untold), ("acted", acted), ("anew", anew)] {
                assert_eq!(whose(by, change, copies), [], "{what} at {by:?}, copies {copies}");
            }
        }
        for by in [A, C] {
            assert_eq!(whose(by, vouches, copies), [], "{by:?} has it for certain");
        }
    }
}

/// (Regions, piece 2b) `A` and `B` guess a thing that `C` doesn't have either: one of the two says how it is, and both know which. Red with the lowest key, with a
/// frame taken that isn't clear yet, with the first frame of a round passed over, and for whoever came in in the middle of one.
#[test]
fn whose_guess_counts_is_the_same_for_all() {
    const ROUND: u64 = 3 * G;
    let thing = ObjectId::from_u128(7);
    // As `me` holds it: at each frame of the first two rounds, who guesses the thing and who has it for real.
    type Says<'a> = (&'a [MemberKey], &'a [MemberKey]);
    let of = |me: MemberKey, frames: &[(u64, Says<'_>)], missing: &[(u64, MemberKey)]| {
        let mut s = Statements::new(me, G);
        // By then everybody's word on all of these frames is in.
        let now = Frame(frames.last().map_or(0, |(f, _)| *f) + 9 * G);
        for (n, (f, (guess, has))) in (1..).zip(frames) {
            for m in ALL {
                let both = |o: &MemberKey| short(&[b"with the guess", &m.min(*o).0, &m.max(*o).0, &f.to_le_bytes()]);
                let mut x = fine(m, *f);
                x.with.iter_mut().for_each(|w| w.both = both(&w.member));
                x.open = guess.contains(&m).then_some(thing).into_iter().collect();
                x.vouched = has.contains(&m).then_some(thing).into_iter().collect();
                if missing.contains(&(*f, m)) {
                } else if m == me {
                    assert!(s.own(x, Heard::default(), now).is_some());
                } else {
                    s.take(&said(m, n, x), now);
                }
            }
        }
        let last = frames.last().map_or(Frame(0), |(f, _)| Frame(*f));
        s.is_ours_to_say(Round::of(last, ROUND), now, |_| ALL.to_vec(), &none(), &nobodys)
    };
    let (ab, nobody): (&[MemberKey], &[MemberKey]) = (&[A, B], &[]);
    let first = pe_seams::tie::whose(Frame(0), None, [A, B]).expect("one");
    let other = if first == A { B } else { A };
    let one = [(0, (ab, nobody)), (G, (ab, nobody))];
    let ours = vec![(Frame(G), thing, Frame(ROUND))];
    assert_eq!((of(first, &one, &[]), of(other, &one, &[]), of(C, &one, &[])), (ours.clone(), vec![], vec![]));
    // Alone with it, it is one's own.
    assert_eq!(of(other, &[(0, (&[other], nobody))], &[]), [(Frame(0), thing, Frame(ROUND))]);
    // Somebody else guesses it too from the next frame on: it stays the first one's for this round.
    let more: [(u64, Says<'_>); 2] = [(0, (&[other], nobody)), (G, (ab, nobody))];
    assert_eq!((of(other, &more, &[]), of(first, &more, &[])), (ours, vec![]));
    // With something of the first frame still on its way that isn't known yet.
    assert_eq!(of(first, &more, &[(0, C)]), []);
    // Also if the missing one is the one who guesses, and nobody does in the rest of that frame: never two of them.
    let theirs: [(u64, Says<'_>); 2] = [(0, (&[other], nobody)), (G, (ab, nobody))];
    assert_eq!((of(first, &theirs, &[(0, other)]), of(other, &theirs, &[]).len()), (vec![], 1));
    // Whoever came in in the middle of the round doesn't have its first frame. In the next one they take part.
    assert_eq!(of(first, &theirs[1..], &[]), []);
    let next = pe_seams::tie::whose(Frame(ROUND), None, [A, B]).expect("one");
    let later: [(u64, Says<'_>); 2] = [(G, (ab, nobody)), (ROUND, (ab, nobody))];
    assert_eq!(of(next, &later, &[]), [(Frame(ROUND), thing, Frame(2 * ROUND))]);
    // One has settled past the first guess of a round and let go of that frame, the other hasn't. The second guess in it is a new one: nobody says anything of it, whichever of the two they are.
    let all = |me: MemberKey, settles: bool| {
        let mut s = Statements::new(me, G);
        for (n, f) in [0, G, 2 * G].into_iter().enumerate() {
            for m in ALL {
                let both = |o: &MemberKey| short(&[b"with", &m.min(*o).0, &m.max(*o).0, &f.to_le_bytes()]);
                let mut x = fine(m, f);
                x.with.iter_mut().for_each(|w| w.both = both(&w.member));
                let guess = [vec![other], vec![], vec![A, B]][n].clone();
                x.open = guess.contains(&m).then_some(thing).into_iter().collect();
                if m == me {
                    assert!(s.own(x, Heard::default(), Frame(9 * G)).is_some());
                } else {
                    s.take(&said(m, 1 + n as u64, x), Frame(9 * G));
                }
            }
        }
        if settles {
            assert_eq!(settle(&mut s, G), Some(G));
        }
        s.is_ours_to_say(Round::of(Frame(0), ROUND), Frame(9 * G), |_| ALL.to_vec(), &none(), &nobodys).len()
    };
    assert_eq!((all(first, false), all(other, false)), (0, 0));
    assert_eq!((all(first, true), all(other, true)), (0, 0));
    // Somebody has it for real, and says so.
    assert_eq!(of(first, &[(0, (ab, &[C]))], &[]), []);
    // Or only from the next frame on: by then it isn't the first one's any more. Red with what was decided at the first frame kept for the round.
    assert_eq!(of(first, &[(0, (ab, nobody)), (G, (&[first], &[other]))], &[]), []);
    assert_eq!(of(first, &[(0, (ab, nobody)), (G, (nobody, nobody))], &[]), [], "nobody guesses it by then");
    // Each round anew.
    let rounds: Vec<bool> = (0..12)
        .map(|n| !of(A, &[(0, (nobody, nobody)), (n * ROUND, (ab, nobody))][usize::from(n == 0)..], &[]).is_empty())
        .collect();
    assert!(rounds.contains(&true) && rounds.contains(&false), "{rounds:?}");
}

/// (Case 45, `l45-916c`) Which round is looked at goes by the frame alone, all of it is still kept with the three before it, and whoever is late by up to half a minute is waited for within a minute and a half.
#[test]
fn the_frame_says_which_round_is_looked_at() {
    // Steps a second, how many between two stated frames, and in a round.
    for (hz, every, len) in [(60, 120, 360), (120, 120, 600), (72, 119, 357), (90, 117, 468), (60, 6, 300)] {
        let mut late = BTreeMap::new();
        for n in 0..256 {
            let (first, last) =
                (Round::at(Frame(n * len), len, every), Round::at(Frame(n * len + len - 1), len, every));
            assert_eq!(first, last, "it is one for the whole round");
            let (from, until) = (first.from().0, first.until().0);
            assert_eq!((from % len, until), (0, (n + 1) * len));
            assert!((until - from) / every + 3 * len / every <= WINDOW, "round {n} looks {} back", n - from / len);
            // Everybody has stated the first frame of it, if none is later than this.
            late.insert(n, n - from / len);
        }
        let waits = |rounds: u64| {
            let of: Vec<u64> = late.iter().filter(|(_, back)| **back >= rounds).map(|(n, _)| *n).collect();
            of.windows(2).map(|w| w[1] - w[0]).max().map(|n| n * len / hz)
        };
        assert_eq!(waits(0), Some(len / hz));
        if every > 6 {
            assert!(
                waits((30 * hz).div_ceil(len)).is_some_and(|s| s <= 100),
                "{hz}: {:?}",
                waits((30 * hz).div_ceil(len))
            );
        }
    }
}

/// (Case 45, `l45-916c`; @chunks-reviewer, @engine-architect) `A` and `B` guess a thing, and one of the three states everything rounds late, or nothing for a while and then all of it at once. Their clocks are up to a
/// third of a stated frame apart, and what is stated reaches one later than another. All the same one of them ends it, and only one, also if the other hears of it late. Red if only the running round is looked at
/// (nobody ends it), and if it is the newest one that is complete at each (two do).
#[test]
fn a_guess_ends_once_however_late_somebody_states() {
    const R: u64 = 3 * G;
    let thing = ObjectId::from_u128(7);
    // Who is late, by how much at least, and in which steps; how long the news that it has ended is on its way; whether the two have versions of their own.
    let game = |late: MemberKey,
                (by, at_once): (u64, u64),
                news: u64,
                start: u64,
                copies: bool|
     -> Vec<(MemberKey, u64)> {
        let mut all = ALL.map(|m| Statements::new(m, G));
        // From which frame on each has it for certain, the next frame to state, and what is on its way.
        let (mut knows, mut next): ([Option<u64>; 3], [u64; 3]) = ([None; 3], [G; 3]);
        #[allow(clippy::type_complexity, reason = "it is only written here")]
        let (mut ways, mut ended): (Vec<(u64, usize, Statement)>, Vec<(MemberKey, u64)>) = (Vec::new(), Vec::new());
        let mut told: Vec<(u64, usize, u64)> = Vec::new();
        for t in (G..90 * R).step_by(3) {
            for (i, m) in ALL.into_iter().enumerate() {
                let now = t + 3 * i as u64;
                told.retain(|(at, to, from)| {
                    let is_here = *at <= t && *to == i;
                    if is_here && knows[i].is_none() {
                        knows[i] = Some(*from);
                    }
                    !is_here
                });
                ways.retain(|(at, to, s)| {
                    let is_here = *at <= t && *to == i;
                    if is_here {
                        all[i].take(s, Frame(now));
                    }
                    !is_here
                });
                // One in each step, also of those that come at once.
                let upto = if m == late { (now / at_once.max(1) * at_once.max(1)).saturating_sub(by) } else { now };
                if next[i] <= upto {
                    let f = next[i];
                    next[i] += G;
                    let has = knows[i].is_some_and(|from| from <= f);
                    let is_guess = m != C && !has && f >= start;
                    let mut x = fine(m, f);
                    x.open = is_guess.then_some(thing).into_iter().collect();
                    x.vouched = has.then_some(thing).into_iter().collect();
                    let version = if m == A { 1 } else { 2 };
                    x.copies = (is_guess && copies).then_some((thing, Frame(version))).into_iter().collect();
                    let s = all[i].own(x, Heard::default(), Frame(now)).expect("it is new");
                    for to in (0..3).filter(|to| *to != i) {
                        ways.push((t + 3 + 9 * to as u64, to, s.clone()));
                    }
                }
                if m == C || knows[i].is_some() || now < start {
                    continue;
                }
                let round = Round::at(Frame(now), R, G);
                let is_mine = match copies {
                    false => !all[i].is_ours_to_say(round, Frame(now), |_| ALL.to_vec(), &none(), &nobodys).is_empty(),
                    true => !all[i].newest_copies(round, Frame(now), |_| ALL.to_vec(), &none(), &nobodys).is_empty(),
                };
                if is_mine {
                    ended.push((m, now));
                    knows[i] = Some(now);
                    told.extend((0..3).filter(|to| *to != i).map(|to| (t + news, to, now)));
                }
            }
        }
        ended
    };
    for late in ALL {
        for how in [(0, 0), (2 * R, 0), (2 * R, 4 * R), (5 * R, 0), (R, 7 * R), (12 * R, 2 * R)] {
            // Whoever ends it and is late with saying so has told the others by then.
            let news = [3, G, R - 3, 4 * R].into_iter().filter(|n| *n < R || late == C);
            for news in news {
                for start in (0..16).map(|n| G + n * (R + G)) {
                    for copies in [false, true] {
                        let ended = game(late, how, news, start, copies);
                        let what =
                            format!("{late:?} late by {how:?}, news after {news}, from {start}, copies {copies}");
                        assert_eq!(ended.len(), 1, "{what}: {ended:?}");
                        assert!(ended[0].1 <= start + 50 * R, "{what}: {ended:?}");
                    }
                }
            }
        }
    }
}

/// (@engine-architect) A thing was a guess rounds ago, then `C` had it for certain, or nobody guessed it, and now it is a guess again: a round from before that says nothing of the new one. The next one that
/// lies after it does. Red with what was decided before that still counting.
#[test]
fn an_old_round_doesn_t_end_a_new_guess() {
    const R: u64 = 3 * G;
    let thing = ObjectId::from_u128(7);
    // The third round is looked at in the 12th by the way back of three. In between it is over for one frame of the 10th.
    let (old, between) = (Round::at(Frame(12 * R), R, G), 10 * R + G);
    assert_eq!(old.from(), Frame(9 * R));
    let ends = |is_known: bool, breaks: bool, round: Round, upto: u64| -> Vec<MemberKey> {
        let ours = |me: MemberKey| {
            let mut s = Statements::new(me, G);
            for (n, f) in (1..).zip((G..=upto).step_by(G as usize)) {
                for m in ALL {
                    let mut x = fine(m, f);
                    let is_over = breaks && f == between;
                    x.open = (m == B && !(is_over && !is_known)).then_some(thing).into_iter().collect();
                    x.vouched = (m == C && is_over && is_known).then_some(thing).into_iter().collect();
                    if m == me {
                        assert!(s.own(x, Heard::default(), Frame(f)).is_some());
                    } else {
                        assert_eq!(s.take(&said(m, n, x), Frame(f)), Taken::Kept);
                    }
                }
            }
            !s.is_ours_to_say(round, Frame(upto), |_| ALL.to_vec(), &none(), &nobodys).is_empty()
        };
        ALL.into_iter().filter(|m| ours(*m)).collect()
    };
    for is_known in [false, true] {
        assert_eq!(ends(is_known, false, old, 12 * R), [B]);
        assert_eq!(ends(is_known, true, old, 12 * R), [], "known {is_known}");
        assert_eq!(ends(is_known, true, Round::at(Frame(13 * R), R, G), 13 * R), [B], "known {is_known}");
    }
}

/// (Case 46, for the log) Why what B guesses doesn't end: for whom the round stopped, or whose version counts, and nothing once B guesses nothing. What the two rules say stays the same with it.
#[test]
fn why_a_guess_doesn_t_end_is_said() {
    let thing = ObjectId::from_u128(7);
    // Who guesses it, who has it as a copy up to when, and who hasn't stated the second frame.
    let of = |guess: &[MemberKey], copies: &[(MemberKey, u64)], late: Option<MemberKey>| {
        let mut s = Statements::new(B, G);
        for (n, f) in [(1, G), (2, 2 * G)] {
            for m in ALL.into_iter().filter(|m| n == 1 || Some(*m) != late) {
                let mut x = fine(m, f);
                x.open = guess.contains(&m).then_some(thing).into_iter().collect();
                x.copies = copies.iter().filter(|(who, _)| *who == m).map(|(_, f)| (thing, Frame(*f))).collect();
                if m == B {
                    assert!(s.own(x, Heard::default(), Frame(9 * G)).is_some());
                } else {
                    assert_eq!(s.take(&said(m, n, x), Frame(9 * G)), Taken::Kept);
                }
            }
        }
        let all = |_| ALL.to_vec();
        let round = Round::of(Frame(G), G);
        let why = s.undecided(round, Frame(2 * G), all, &none(), &nobodys);
        (why, !s.is_ours_to_say(round, Frame(2 * G), all, &none(), &nobodys).is_empty())
    };
    let one = |(why, ours): (Option<Undecided>, bool)| {
        let why = why.expect("it guesses something");
        assert_eq!((why.round, why.things.len(), why.things[0].0), (Frame(G), 1, thing));
        (why.stops, why.things[0].1, why.things[0].2, ours)
    };
    assert_eq!(one(of(&[B], &[], None)), (None, "their version counts", Some(B), true));
    let (stops, _, whose, _) = one(of(&[B], &[], Some(C)));
    assert_eq!((stops, whose), (Some((Frame(2 * G), vec![(C, "unstated")])), Some(B)));
    let common = |late| of(&[B], &[], late).0.and_then(|why| why.common);
    assert_eq!((common(None), common(Some(C))), (Some(Frame(2 * G)), Some(Frame(G))));
    // Of two versions the newest counts, and that is C's.
    let (_, says, whose, ours) = one(of(&[B], &[(B, 10), (C, 20)], None));
    assert_eq!((says, whose, ours), ("their version counts", Some(C), false));
    assert_eq!(of(&[A], &[], None).0, None);
}

/// (532 part 2, @engine-architect) What had settled has to settle again. Once it is stated anew the log says what is otherwise: a place that was lacking and has come, or something two had compared. Stated the same
/// it says so. Red with the first statement forgotten as it is taken back.
#[test]
fn what_is_stated_anew_after_it_had_settled_says_what_is_otherwise() {
    type Change = fn(&mut Stated);
    let cases: [(Change, &str); 6] = [
        (|_| {}, "the same as before"),
        (|x| x.copies = vec![(ObjectId::from_u128(7), Frame(G))], "other old copies"),
        (|x| x.vouched = vec![ObjectId::from_u128(7)], "vouches for other things"),
        (|x| x.open = vec![ObjectId::from_u128(7)], "guesses now 1 things"),
        (|x| x.lacks = vec![lack(1, false)], "lacks now 1 places"),
        (|x| x.with[1].acts = Short([0; 16]), "with player "),
    ];
    for (change, says) in cases {
        let mut s = all_at(&[G, 2 * G]);
        assert_eq!(settle(&mut s, 9 * G), Some(2 * G));
        s.reopen(Frame(2 * G));
        s.withdraw(Frame(2 * G));
        assert!(s.take_said_anew().is_empty());
        let mut anew = fine(A, 2 * G);
        change(&mut anew);
        assert!(s.own(anew, Heard::default(), Frame(2 * G)).is_some(), "{says}");
        let said = s.take_said_anew();
        assert!(said.len() == 1 && said[0].0 == Frame(2 * G) && said[0].1.starts_with(says), "{said:?}");
        assert!(s.take_said_anew().is_empty(), "once");
    }
}

/// These could say how everything really is, and nobody has any of it whole.
struct Know(Vec<MemberKey>);

impl Ranges for Know {
    fn has_all(&self, _: &MemberKey, _: &MemberKey, _: Frame, _: &Lack) -> bool {
        false
    }

    fn waits_for_silent(
        &self,
        _: Guessed,
        unsure: &BTreeSet<MemberKey>,
        _: Frame,
        silent: &BTreeSet<MemberKey>,
    ) -> bool {
        let mut might = self.0.iter().filter(|m| !unsure.contains(m)).peekable();
        might.peek().is_some() && might.all(|m| silent.contains(m))
    }
}

/// (@chunks-reviewer, @engine-architect) What only somebody silent could say more about stays a guess, and holds nobody up. Not if somebody else who is there hasn't said that they don't
/// know it either, nor while nobody is silent. Red with every guess waited for.
#[test]
fn what_only_a_silent_one_could_say_holds_nobody_up() {
    let x = ObjectId::from_u128(7);
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    let unsure: [(&str, fn(MemberKey, ObjectId) -> Stated); 3] = [
        ("a thing", |m, x| Stated { open: vec![x], ..fine(m, G) }),
        ("a copy", |m, x| Stated { copies: vec![(x, Frame(0))], ..fine(m, G) }),
        ("a place", |m, _| Stated { lacks: vec![lack(3, false)], ..fine(m, G) }),
    ];
    for (what, unsure) in unsure {
        let of = |b: Stated, know: &[MemberKey], silent: &[MemberKey]| {
            let mut s = Statements::new(A, G);
            s.own(unsure(A, x), Heard::default(), Frame(G));
            s.take(&said(B, 1, b), Frame(G));
            s.settle(Frame(G), |_| ALL.to_vec(), &silent.iter().copied().collect(), &Know(know.to_vec())).map(|f| f.0)
        };
        assert_eq!(of(fine(B, G), &[C], &[C]), Some(G), "{what}: only C could know it");
        assert_eq!(of(fine(B, G), &[B, C], &[C]), None, "{what}: B may know it, and hasn't said");
        assert_eq!(of(unsure(B, x), &[B, C], &[C]), Some(G), "{what}: B doesn't know it either");
        assert_eq!(of(unsure(B, x), &[], &[C]), None, "{what}: nobody could know it, and that ends otherwise");
        let mut s = Statements::new(A, G);
        s.own(unsure(A, x), Heard::default(), Frame(G));
        s.take(&said(B, 1, fine(B, G)), Frame(G));
        s.take(&said(C, 1, fine(C, G)), Frame(G));
        assert_eq!(s.settle(Frame(G), |_| ALL.to_vec(), &none(), &Know(vec![C])), None, "{what}: C is heard");
    }
}

/// C crashed. A is far from there, and its world can't say that what it guesses waits for C alone. B stands there, guesses the same, and has settled the frame: then it settles for A too, as soon as B says so.
/// Not if B doesn't guess it, or has settled less, nor while C is heard. Red without B's word, and with it looked at only as that frame is stated: B says it with a later one.
#[test]
fn whoever_can_t_tell_whom_a_guess_waits_for_goes_by_who_is_there() {
    let x = ObjectId::from_u128(7);
    let settled = |guesses: bool, by_b: u64, silent: &[MemberKey]| {
        let mut s = Statements::new(A, G);
        let (nobody_knows, silent) = (Know(vec![]), silent.iter().copied().collect());
        let guess = |m, f, is: bool| Stated { open: if is { vec![x] } else { vec![] }, ..fine(m, f) };
        s.own(guess(A, G, true), Heard::default(), Frame(G));
        s.take(&said(B, 1, guess(B, G, guesses)), Frame(G));
        let to = |s: &mut Statements, f: u64| s.settle(Frame(f), |_| ALL.to_vec(), &silent, &nobody_knows).map(|f| f.0);
        assert_eq!(to(&mut s, G), None);
        s.own(guess(A, 2 * G, true), Heard::default(), Frame(2 * G));
        s.take(&said(B, 2, Stated { settled: Frame(by_b), ..guess(B, 2 * G, guesses) }), Frame(2 * G));
        to(&mut s, 2 * G)
    };
    assert_eq!(settled(true, G, &[C]), Some(G));
    assert_eq!(settled(true, 0, &[C]), None, "B hasn't settled it either");
    assert_eq!(settled(false, G, &[C]), None, "B says nothing of it");
    assert_eq!(settled(true, G, &[]), None, "C is heard");
}

/// Nobody's own world says whom a guess waits for. Whether everybody should have all that A should, and where all things lie.
#[derive(Default)]
struct CantTell {
    has_all: bool,
    place: Option<CellKey>,
}

impl Ranges for CantTell {
    fn has_all(&self, _: &MemberKey, _: &MemberKey, _: Frame, _: &Lack) -> bool {
        self.has_all
    }

    fn place_of(&self, _: ObjectId, _: Frame) -> Option<CellKey> {
        self.place
    }
}

/// (@chunks-reviewer) Each other's word is never a circle: what A had settled and took back it settles again only by itself, since B may have settled it by A's word. And only what B signed last counts, whichever frame
/// it is about: they may have taken an earlier word back. Red with either left out.
#[test]
fn nobody_settles_again_by_somebody_else_s_word() {
    let x = ObjectId::from_u128(7);
    let guess = |m, f, settled| Stated { open: vec![x], settled: Frame(settled), ..fine(m, f) };
    let silent = BTreeSet::from([C]);
    let to = |s: &mut Statements, f: u64, ranges: &dyn Ranges| {
        s.settle(Frame(f), |_| ALL.to_vec(), &silent, ranges).map(|f| f.0)
    };
    let mut s = Statements::new(A, G);
    s.own(guess(A, G, 0), Heard::default(), Frame(G));
    s.take(&said(B, 1, guess(B, G, 0)), Frame(G));
    assert_eq!(to(&mut s, G, &Know(vec![C])), Some(G), "A can tell");
    s.reopen(Frame(G));
    s.own(guess(A, 2 * G, 0), Heard::default(), Frame(2 * G));
    s.take(&said(B, 2, guess(B, 2 * G, G)), Frame(2 * G));
    assert_eq!(to(&mut s, 2 * G, &CantTell::default()), None, "A can't tell any more, and B may have it from A");
    s.own(guess(A, 3 * G, 0), Heard::default(), Frame(3 * G));
    s.take(&said(B, 3, guess(B, 3 * G, 2 * G)), Frame(3 * G));
    assert_eq!(to(&mut s, 3 * G, &CantTell::default()), Some(2 * G), "A never had settled that");

    let settled = |again: Option<u64>| {
        let mut s = Statements::new(A, G);
        for f in [G, 2 * G] {
            s.own(guess(A, f, 0), Heard::default(), Frame(f));
            s.take(&said(B, 5 + f, guess(B, f, f - G)), Frame(f));
        }
        if let Some(number) = again {
            s.take(&said(B, number, guess(B, G, 0)), Frame(2 * G));
        }
        to(&mut s, 2 * G, &CantTell::default())
    };
    assert_eq!(settled(None), Some(G));
    assert_eq!(settled(Some(6 + G)), Some(G), "signed before the other one");
    assert_eq!(settled(Some(6 + 2 * G)), None, "B took it back since");
}

/// (@chunks-reviewer) B's word counts for the same place only: if B lacks a part of what A does, B has to have the rest whole. And a thing that A guesses may be one of which B names only the place.
#[test]
fn somebody_else_s_word_counts_for_the_same_place() {
    let settled = |a: Stated, b: Stated, ranges: CantTell| {
        let mut s = Statements::new(A, G);
        s.own(a, Heard::default(), Frame(G));
        s.take(&said(B, 1, b), Frame(G));
        s.own(fine(A, 2 * G), Heard::default(), Frame(2 * G));
        s.take(&said(B, 2, Stated { settled: Frame(G), more: true, ..fine(B, 2 * G) }), Frame(2 * G));
        s.settle(Frame(2 * G), |_| ALL.to_vec(), &BTreeSet::from([C]), &ranges).map(|f| f.0)
    };
    let lacks = |m, x, within| Stated { lacks: vec![lack(x, within)], ..fine(m, G) };
    let (far, near) = (|| CantTell::default(), || CantTell { has_all: true, ..CantTell::default() });
    assert_eq!(settled(lacks(A, 3, false), lacks(B, 3, false), far()), Some(G));
    assert_eq!(settled(lacks(A, 3, false), lacks(B, 3, true), far()), Some(G), "B lacks more");
    assert_eq!(settled(lacks(A, 3, true), lacks(B, 3, false), far()), None, "nobody says how the rest is");
    assert_eq!(settled(lacks(A, 3, true), lacks(B, 3, false), near()), Some(G), "B has the rest");
    assert_eq!(settled(lacks(A, 3, true), Stated { more: true, ..lacks(B, 3, false) }, near()), None, "or maybe not");
    assert_eq!(settled(lacks(A, 3, false), lacks(B, 4, false), far()), None, "another place");
    assert_eq!(settled(Stated { more: true, ..lacks(A, 3, false) }, lacks(B, 3, false), near()), None, "A lacks more");

    let guesses = || Stated { open: vec![ObjectId::from_u128(7)], ..fine(A, G) };
    let lies_in = |x| CantTell { place: Some(lack(x, false).cell), ..CantTell::default() };
    assert_eq!(settled(guesses(), lacks(B, 3, false), lies_in(3)), Some(G));
    assert_eq!(settled(guesses(), lacks(B, 3, false), lies_in(4)), None, "it lies elsewhere");
    assert_eq!(settled(guesses(), lacks(B, 3, false), far()), None, "nobody knows where it lies");
}

/// (@chunks-reviewer) What it costs to look 31 rounds back with as many guesses as a statement can name, for four players. A measurement, no check.
#[test]
#[ignore = "a measurement: run with --release --ignored --nocapture"]
fn what_looking_far_back_costs() {
    const R: u64 = 3 * G;
    let all = [A, B, C, MemberKey([4; 32])];
    // Whether they have versions, and one of them a newer one at each frame, as whoever was there all the while.
    let cases = [(false, false), (true, false), (true, true)];
    for (things, (copies, moves)) in [242, 600, 4_096].into_iter().flat_map(|n| cases.map(|c| (n, c))) {
        let ids: Vec<ObjectId> = (1..=things).map(|n| ObjectId::from_u128(n * 1_000_003)).collect();
        let mut s = Statements::new(A, G);
        let last = 64 * R + 2 * G;
        for (n, f) in (1..).zip((G..=last).step_by(G as usize)) {
            for m in all {
                let mut x = fine(m, f);
                let one = x.with[0];
                let with = |o: &MemberKey| {
                    let pair = |a: &MemberKey, b: &MemberKey| short(&[&a.0, &b.0, &f.to_le_bytes()]);
                    let both = pair(&m.min(*o), &m.max(*o));
                    With { member: *o, both, left: both, told: pair(&m, o), got: pair(o, &m), acts: both, ..one }
                };
                x.with = all.iter().filter(|o| **o != m).map(with).collect();
                x.open = ids.clone();
                x.copies = if copies {
                    ids.iter().map(|i| (*i, Frame(if moves && m == B { f } else { u64::from(m.0[0]) }))).collect()
                } else {
                    vec![]
                };
                if m == A {
                    assert!(s.own(x, Heard::default(), Frame(f)).is_some());
                } else {
                    assert_eq!(s.take(&said(m, n, x), Frame(f)), Taken::Kept);
                }
            }
        }
        let (round, now) = (Round::at(Frame(64 * R), R, G), Frame(last));
        let start = std::time::Instant::now();
        let mut n = 0;
        for _ in 0..5 {
            n += match copies {
                false => s.is_ours_to_say(round, now, |_| all.to_vec(), &none(), &nobodys).len(),
                true => s.newest_copies(round, now, |_| all.to_vec(), &none(), &nobodys).len(),
            };
        }
        println!(
            "{things} things, copies {copies}, newer ones {moves}, from {:?} to {now:?}: {:?} a look, {} ended",
            round.from(),
            start.elapsed() / 5,
            n / 5
        );
    }
}

/// All begin anew: what an old frame waits for holds nothing up any more, and nothing before it is stated. Red without [`Statements::done`].
#[test]
fn once_all_begin_anew_nothing_old_is_waited_for() {
    let mut s = all_at(&[G, 2 * G, 3 * G, 4 * G]);
    // Two frames at which two differ for good, though they miss nothing.
    for f in [2, 3] {
        let mut odd = fine(C, f * G);
        odd.with[0].both = short(&[b"another"]);
        s.take(&said(C, 9 + f, odd), Frame(4 * G));
    }
    assert_eq!(settle(&mut s, 3 * G), Some(G));
    let anew = |f: u64| Ends::default().with_anew(vec![Frame(f)], BTreeMap::new());
    assert_eq!(settle(&mut s, 9 * G), None, "4 fits, and is held up by the two before it");
    s.set_ends(anew(4 * G));
    assert!(!s.states(Frame(3 * G), Frame(5 * G)) && s.states(Frame(5 * G), Frame(5 * G)));
    assert_eq!(settle(&mut s, 9 * G), Some(4 * G));
    // One that is still to come settles nothing before.
    let mut s = all_at(&[G, 2 * G]);
    s.set_ends(anew(3 * G));
    assert_eq!((settle(&mut s, 9 * G), s.settled()), (None, None));
}

/// Whoever has said that nothing settles settles nothing, and says what they could. Once taken back, only what comes a while after that.
#[test]
fn whoever_says_that_nothing_settles_settles_nothing() {
    let mut s = all_at(&[G, 2 * G, 3 * G]);
    let holds = |from: Option<u64>| Ends::default().with_anew(vec![], [(A, from.map(Frame))].into());
    s.set_ends(holds(None));
    assert_eq!((settle(&mut s, 2 * G), s.could_settle()), (None, Some(Frame(2 * G))));
    assert_eq!((settle(&mut s, 2 * G), s.could_settle()), (None, Some(Frame(2 * G))), "it still could");
    s.set_ends(holds(Some(2 * G + 1)));
    assert_eq!((settle(&mut s, 2 * G), s.could_settle()), (None, Some(Frame(2 * G))));
    assert_eq!((settle(&mut s, 3 * G), s.could_settle()), (Some(3 * G), None));
    // Somebody else's word holds only them.
    let mut s = all_at(&[G]);
    s.set_ends(Ends::default().with_anew(vec![], [(B, None)].into()));
    assert_eq!(settle(&mut s, G), Some(G));
}

/// (Case 40, `h40-1024`) Whether settling waits for this member alone: all others have stated the same at one frame, and miss nothing. Not while two of them differ or one of them hasn't stated anything either, nor
/// where nobody else counts. Red if it goes by who hasn't stated.
#[test]
fn it_is_known_whether_all_wait_for_this_member_alone() {
    let but = BTreeSet::from([A]);
    let could = |s: &Statements| s.fits_but_for(&but, |_| ALL.to_vec(), &Away::default());
    let alone = |s: &Statements| could(s).is_some();
    let mut s = Statements::new(A, G);
    let takes = |s: &mut Statements, n: u64, m: MemberKey, stated: Stated| {
        let f = stated.frame;
        assert_eq!(s.take(&said(m, n, stated), f), Taken::Kept);
    };
    assert!(!alone(&s), "nobody has stated anything");
    takes(&mut s, 1, B, fine(B, 2 * G));
    assert!(!alone(&s), "C hasn't either");
    takes(&mut s, 1, C, Stated { common: short(&[b"another"]), ..fine(C, 2 * G) });
    assert!(!alone(&s), "the two differ");
    takes(&mut s, 2, B, fine(B, 3 * G));
    takes(&mut s, 2, C, fine(C, 3 * G));
    assert_eq!(could(&s), Some(Frame(3 * G)));
    // However much either of them states alone after that: they could settle no further.
    takes(&mut s, 3, B, fine(B, 5 * G));
    assert_eq!(could(&s), Some(Frame(3 * G)), "C has more to state");
    takes(&mut s, 3, C, fine(C, 5 * G));
    assert_eq!(could(&s), Some(Frame(5 * G)));
    assert_eq!(s.fits_but_for(&but, |_| vec![A], &Away::default()), None, "nobody else counts");
    let before = |f: Frame| if f < Frame(6 * G) { vec![B, C] } else { ALL.to_vec() };
    assert_eq!(s.fits_but_for(&but, before, &Away::default()), None, "this member wasn't in yet");
}

/// (`who_stands_at…`, @chunks-reviewer, @engine-architect) C and this member differ at some frames, and that is put right. While they do, this member is waited for alone. Once everything fits again nobody is, since it only
/// has to do so for a while yet, and then all settles. But if it still doesn't after that, for whatever reason, it is this member again, so nobody stays for good because of it. Nor does it count what fitted
/// before they differed. Red with only the others looked at: whoever has just come in was sent to the others' world for something that was right by then.
#[test]
fn whoever_fits_again_is_not_waited_for_alone() {
    let state = |s: &mut Statements, n: u64, fits: bool| {
        let f = n * G;
        assert!(s.own(fine(A, f), Heard::default(), Frame(f)).is_some());
        assert_eq!(s.take(&said(B, n, fine(B, f)), Frame(f)), Taken::Kept);
        let mut c = fine(C, f);
        if !fits {
            c.with[0].both = short(&[b"another"]);
        }
        assert_eq!(s.take(&said(C, n, c), Frame(f)), Taken::Kept);
    };
    let me = BTreeSet::from([A]);
    let others = |s: &Statements| s.fits_but_for(&me, |_| ALL.to_vec(), &Away::default()).is_some();
    let soon = |s: &Statements| s.fits_for_a_while(|_| ALL.to_vec(), &none(), &Away::default());
    assert!(!soon(&Statements::new(A, G)), "nobody has stated anything");
    // The first frame settles, at three they differ, and `again` more fit.
    let after = |again: u64| {
        let mut s = Statements::new(A, G);
        state(&mut s, 1, true);
        assert_eq!(settle(&mut s, G), Some(G));
        (2..=4).for_each(|n| state(&mut s, n, false));
        assert_eq!(settle(&mut s, 4 * G), None);
        assert!(others(&s) && !soon(&s), "they differ");
        (5..5 + again).for_each(|n| state(&mut s, n, true));
        s
    };
    let all = FITS_AGAIN as u64;
    for again in 1..=all + 3 {
        let mut s = after(again);
        assert!(others(&s), "{again}");
        // From two after that many on it doesn't end by itself, so this member is waited for after all: here the actions aren't in yet.
        assert_eq!(soon(&s), again <= all + 1, "{again}");
        assert_eq!(settle(&mut s, 4 * G), None, "{again}");
        assert_eq!(settle(&mut s, (4 + again) * G).is_some(), again >= all, "{again}");
        assert!(again < all || !soon(&s), "{again}: nothing is left");
    }
    // B alone has stated more: that says nothing yet. And if they differ again it begins anew.
    let mut s = after(2);
    assert_eq!(s.take(&said(B, 7, fine(B, 9 * G)), Frame(9 * G)), Taken::Kept);
    assert!(soon(&s));
    // Nor does it count any more once the others go on and this member doesn't: they wait for it.
    let mut s = after(2);
    for n in 7..=16 {
        for m in [B, C] {
            assert_eq!(s.take(&said(m, n, fine(m, n * G)), Frame(n * G)), Taken::Kept);
        }
        assert_eq!(soon(&s), n <= 9, "{n}");
        assert!(others(&s), "{n}");
    }
    let mut s = after(2);
    state(&mut s, 7, false);
    assert!(others(&s) && !soon(&s));
}

/// (@chunks-reviewer) A and B are there, and C has loaded the domain and states from the first frame of a round on. B and C guess the same thing. What C states has reached A and not B yet. Whichever round it is
/// and whoever has a version of it, no two say that theirs counts. Red with C left out for as long as nothing of theirs is here, in place of below the frame that they name: then B decides without them.
#[test]
fn whoever_has_not_heard_a_newcomer_yet_ends_no_guess_that_the_newcomer_ends() {
    let thing = ObjectId::from_u128(7);
    let versions: [&[(MemberKey, u64)]; 3] = [&[], &[(B, 5), (C, 5)], &[(A, 5), (B, 5), (C, 5)]];
    let two_end_it = |by_frame: bool| {
        let (mut twice, mut ends) = (0, 0);
        for (copies, round) in versions.iter().flat_map(|v| (1..40u64).map(move |r| (*v, r))) {
            let (first, last) = (2 * round, 2 * round + 1);
            let says = |m: MemberKey, n: u64| {
                let copies = copies.iter().filter(|(who, _)| *who == m).map(|(_, f)| (thing, Frame(*f))).collect();
                Stated { open: (m != A).then_some(thing).into_iter().collect(), copies, ..fine(m, n * G) }
            };
            let ours = |me: MemberKey| {
                let mut s = Statements::new(me, G);
                if by_frame {
                    s.states_from(C, Frame(first * G));
                }
                for (n, m) in (1..=last).flat_map(|n| ALL.map(|m| (n, m))) {
                    let is_said = (m != C || n >= first) && (m, me) != (C, B);
                    match m == me {
                        _ if !is_said => {}
                        true => assert!(s.own(says(m, n), Heard::default(), Frame(n * G)).is_some()),
                        false => assert_eq!(s.take(&said(m, n, says(m, n)), Frame(n * G)), Taken::Kept),
                    }
                }
                let silent = if !by_frame && me == B { [C].into() } else { none() };
                let (round, now) = (Round::of(Frame(first * G), 2 * G), Frame(last * G));
                !s.is_ours_to_say(round, now, |_| ALL.to_vec(), &silent, &nobodys).is_empty()
                    || !s.newest_copies(round, now, |_| ALL.to_vec(), &silent, &nobodys).is_empty()
            };
            let who: Vec<_> = ALL.into_iter().filter(|m| ours(*m)).collect();
            (twice, ends) = (twice + u32::from(who.len() > 1), ends + u32::from(!who.is_empty()));
        }
        (twice, ends)
    };
    let (by_what_came, by_frame) = (two_end_it(false), two_end_it(true));
    println!(
        "two end it, of those in which somebody does: {by_what_came:?} by what has come, {by_frame:?} by the frame"
    );
    assert!(by_what_came.0 > 0, "it tests nothing");
    assert_eq!(by_frame.0, 0);
    assert!(by_frame.1 > 0, "nobody ever ends it");
}

/// Nobody waits for a newcomer's statement of a frame before the one from which on they state, and they are waited for from there on. The newcomer settles nothing without their own. What they name never goes back.
#[test]
fn a_newcomer_is_waited_for_from_the_frame_they_name() {
    let of = |me: MemberKey, from: u64| {
        let mut s = Statements::new(me, G);
        for (n, m) in (1..=6u64).flat_map(|n| [A, B].map(|m| (n, m))) {
            match m == me {
                true => assert!(s.own(fine(m, n * G), Heard::default(), Frame(n * G)).is_some()),
                false => assert_eq!(s.take(&said(m, n, fine(m, n * G)), Frame(n * G)), Taken::Kept),
            }
        }
        assert_eq!(settle(&mut s, 6 * G), None, "nobody knows yet");
        s.states_from(C, Frame(from * G));
        s.states_from(C, Frame(G));
        s
    };
    let mut a = of(A, 4);
    assert_eq!(settle(&mut a, 6 * G), Some(3 * G));
    assert_eq!(waits(&a, 4 * G), [Wait::Unstated(C)]);
    a.states_from(C, Frame(5 * G));
    assert_eq!(settle(&mut a, 6 * G), Some(4 * G));
    assert_eq!(a.take(&said(C, 1, fine(C, 5 * G)), Frame(6 * G)), Taken::Kept);
    assert_eq!(settle(&mut a, 6 * G), Some(5 * G));

    let mut c = of(C, 4);
    assert_eq!(settle(&mut c, 6 * G), None);
    let alone = |s: &Statements| s.fits_but_for(&[C].into(), |_| ALL.to_vec(), &Away::default()).is_some();
    assert!(alone(&c), "from the fourth on the others wait for it");
    c.states_from(C, Frame(7 * G));
    assert!(!alone(&c), "nobody waits for it yet");
}

/// (@chunks-reviewer) Two leave together, and one of them still loaded the domain, so they never stated anything. The other one's part goes on up to where their statements fit. Red with every frame skipped that the one who loaded hasn't stated:
/// then what the other did in their last seconds is lost.
#[test]
fn whoever_leaves_together_with_one_who_loads_keeps_what_they_did() {
    let mut s = Statements::new(A, G);
    for n in 1..=6 {
        assert!(s.own(fine(A, n * G), Heard::default(), Frame(n * G)).is_some());
        assert_eq!(s.take(&said(B, n, fine(B, n * G)), Frame(n * G)), Taken::Kept);
    }
    let fits = |s: &Statements| {
        let p = s.parted(&B, None, &[C], &none(), &Ends::default(), &Away::default());
        p.expect("all of mine is stated").fits
    };
    assert_eq!(fits(&s), Frame(0), "nobody knows yet that C loads");
    // From the frame that C names on they count, and there nothing of theirs is here.
    s.states_from(C, Frame(5 * G));
    assert_eq!(fits(&s), Frame(4 * G));
    s.states_from(C, Frame(7 * G));
    assert_eq!(fits(&s), Frame(6 * G));
}
