//! [`crate::statements`]: what settles a frame, what doesn't, and what is kept.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::statement::{Ends, Gap, Heard, Lack, Ranges, Short, Stated, With, outermost};
use pe_seams::{CellKey, Frame, Hash, MemberKey, ObjectId, Signature};

use crate::statements::{AHEAD, FITS_AGAIN, MAX_LACKS_KEPT, OLDEST, Statement, Statements, THIN, Taken, WINDOW, Wait};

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
        ("rights differ", |x| x.common = Short([0; 16]), vec![Wait::OtherActions(A, B), Wait::OtherActions(B, C)]),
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
        s.take(&said(B, 4 + n, odd(n * G)), Frame(n * G));
        assert_eq!(s.apart(Frame(n * G), &ALL), [(A, B)], "{n}");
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
            assert!(s.is_ours_to_say(3 * G, f, |_| ALL.to_vec(), &none()).is_empty(), "frame {n}");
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
        let alone = s.is_ours_to_say(2 * G, Frame(9 * G), |_| ALL.to_vec(), &none());
        let versions = copies.iter().map(|(who, _)| who).collect::<std::collections::BTreeSet<_>>().len();
        let is_alone = versions == 1 && guess == [me] && has.is_empty();
        assert_eq!(alone.len(), usize::from(is_alone), "{me:?}: {copies:?}");
        s.newest_copies(2 * G, Frame(9 * G), |_| ALL.to_vec(), &none())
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
        let ours = s.newest_copies(2 * G, Frame(last * G), there, &none());
        ours.into_iter().map(|c| c.what.to_u128()).collect::<Vec<_>>()
    };
    (0..rounds).map(|r| ALL.map(|me| view(me, 2 * r + 1))).collect()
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

/// (Case 44) C comes and leaves while B lacks a place, or only guesses something. B gets it later, and states what came before that no more. What B lacked there says nothing of C, so it holds nothing up; what C told B still
/// has to have come. The same for what was between A and B there, who are both still here: that B hadn't put in all of A's yet, or that the two counted from different frames. Red with what B lacked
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
    for (what, change, goes_on) in [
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
            }
            assert_eq!(settle(&mut s, 12), goes_on.then_some(12), "{what}, twice {twice}");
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
        s.is_ours_to_say(ROUND, now, |_| ALL.to_vec(), &none())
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
    // One has settled past the first guess of a round and let go of that frame, the other hasn't: only the one who has all of it says anything.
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
        s.is_ours_to_say(ROUND, Frame(9 * G), |_| ALL.to_vec(), &none()).len()
    };
    assert_eq!((all(first, false), all(other, false)), (0, 1));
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
