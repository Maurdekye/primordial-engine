//! Players with an action every second, a log that knows all of it, and notes made by hand.

use pe_seams::acting::ActAt;
use pe_seams::agree::ChainHead;
use pe_seams::noted::Span;
use pe_seams::{EntryRef, Hash, SignedEntry};

use super::*;

use std::cell::Cell;

const HZ: u64 = 60;
const A: MemberKey = MemberKey([1; 32]);
const B: MemberKey = MemberKey([2; 32]);
const C: MemberKey = MemberKey([3; 32]);
const D: MemberKey = MemberKey([4; 32]);

fn s(secs: f64) -> Frame {
    Frame((secs * HZ as f64) as u64)
}

fn at(secs: f64) -> HostTime {
    HostTime((secs * 1e9) as i64)
}

fn cell(x: i128) -> CellKey {
    CellKey { level: 0, c: [x, 0, 0] }
}

/// The chain of somebody's game: 0 for the first.
fn chain(who: MemberKey, game: u8) -> ChainId {
    ChainId(Hash([who.0[0] + 16 * game; 32]))
}

fn now_of(who: MemberKey) -> Whose {
    Whose { old: None, who }
}

/// Somebody whose actions of their first game from `from` on until `to` a history hasn't got.
#[derive(Clone, Copy, Debug)]
struct Away {
    who: MemberKey,
    from: Frame,
    /// When they were heard again.
    to: Option<Frame>,
}

fn away(who: MemberKey, from: f64, to: impl Into<Option<f64>>) -> Away {
    Away { who, from: s(from), to: to.into().map(s) }
}

/// One machine: everybody's actions, and which of them have no effect here.
#[derive(Clone)]
struct Pc {
    chains: BTreeMap<ChainId, (MemberKey, Vec<Frame>)>,
    /// How many of a chain are here, if not all.
    here: BTreeMap<ChainId, u64>,
    away: Vec<Away>,
    /// Whose first game had ended, by when they were let in anew.
    anew: BTreeMap<MemberKey, Frame>,
    present: Frame,
    settled: Frame,
    noted: Noted,
    /// Others work these out.
    not_mine: BTreeSet<CellKey>,
    /// Whose actions are all in, until a statement of theirs fits.
    joined: BTreeMap<MemberKey, Frame>,
    /// Up to where all is here that those did who are heard.
    heard: Frame,
    agreed: BTreeMap<Whose, (Answer, Frame)>,
    /// Who had which cell last, and when.
    had: BTreeMap<(MemberKey, CellKey), Frame>,
    left: BTreeMap<MemberKey, Frame>,
}

/// `many` players with an action a second, each a bit after the one before.
fn pc(many: u8, away: &[Away], present: f64) -> Pc {
    let acts = |i: u8| (0..present as u64).map(|sec| Frame(sec * HZ + u64::from(i))).collect();
    let chains = (1..=many).map(|i| (chain(MemberKey([i; 32]), 0), (MemberKey([i; 32]), acts(i)))).collect();
    Pc {
        chains,
        here: BTreeMap::new(),
        away: away.to_vec(),
        anew: BTreeMap::new(),
        present: s(present),
        settled: s(present - 1.0),
        noted: Noted::default(),
        not_mine: BTreeSet::new(),
        joined: BTreeMap::new(),
        heard: s(present),
        agreed: BTreeMap::new(),
        had: BTreeMap::new(),
        left: BTreeMap::new(),
    }
}

impl Pc {
    /// `who`'s game ended at `ended`, and they were let in anew at `anew`, with a new chain.
    fn comes_anew(mut self, who: MemberKey, ended: f64, anew: f64) -> Pc {
        let (_, acts) = self.chains.get_mut(&chain(who, 0)).unwrap();
        let new = acts.iter().copied().filter(|f| *f >= s(anew)).collect();
        acts.retain(|f| *f < s(ended));
        self.chains.insert(chain(who, 1), (who, new));
        self.anew.insert(who, s(anew));
        self
    }

    fn count(&self, c: &ChainId) -> u64 {
        self.here.get(c).copied().unwrap_or(self.chains[c].1.len() as u64)
    }

    /// The places of a chain that are here without effect, by those who are away.
    fn held(&self, c: &ChainId, away: &[Away]) -> Vec<u64> {
        let (who, acts) = &self.chains[c];
        let of = away.iter().filter(|a| a.who == *who && *c == chain(*who, 0));
        let held = |f: &Frame| of.clone().any(|a| *f >= a.from && a.to.is_none_or(|to| *f < to));
        (1..=self.count(c)).zip(acts).filter(|(_, f)| held(f)).map(|(seq, _)| seq).collect()
    }

    fn holds_until(&self, until: Option<Frame>) -> Holds {
        let mut out = Holds { until, ..Holds::default() };
        for (c, (who, acts)) in &self.chains {
            let held = self.held(c, &self.away);
            let below = |seq: &u64| until.is_none_or(|u| acts[*seq as usize - 1] < u);
            let Some(last) = (1..=self.count(c)).rev().find(|q| below(q) && !held.contains(q)) else { continue };
            out.heads.push(ChainHead { chain: *c, author: *who, seq: last, entry: EntryRef(Hash([9; 32])) });
            out.but.extend(held.iter().filter(|q| **q < last).map(|q| (*c, *q, *q)));
        }
        out
    }

    /// What it gives of its own history.
    fn gives(&self) -> Option<(Holds, Noted)> {
        Some((self.holds()?, self.noted.clone()))
    }
}

impl HoldsBack for Pc {
    fn held_back(&self) -> Vec<HeldBack> {
        let whose: BTreeSet<MemberKey> = self.away.iter().map(|a| a.who).collect();
        let one = |who: MemberKey| {
            let c = chain(who, 0);
            let held = self.held(&c, &self.away);
            let at = |q: &u64| self.chains[&c].1[*q as usize - 1];
            let anew = self.anew.get(&who).copied();
            // The last time away is the one that counts.
            let last = self.away.iter().rfind(|a| a.who == who).map(|a| a.to);
            HeldBack {
                who,
                again: last.filter(|_| anew.is_none()),
                anew,
                old: anew.and(held.first().map(at).zip(held.last().map(at))),
                count: held.len() as u64,
                first: held.first().map(at),
            }
        };
        let joined = self.joined.iter().filter(|(who, _)| !whose.contains(*who));
        let joined = joined.map(|(who, f)| HeldBack {
            who: *who,
            again: Some(Some(*f)),
            anew: None,
            old: None,
            count: 0,
            first: None,
        });
        let mut out: Vec<HeldBack> = joined.collect();
        out.extend(whose.iter().copied().map(one));
        out.sort_by_key(|h| h.who);
        out
    }

    fn is_held_back(&self, _: &ActAt) -> bool {
        unreachable!()
    }

    fn holds(&self) -> Option<Holds> {
        let now = self.away.iter().filter(|a| !self.anew.contains_key(&a.who));
        Some(self.holds_until(now.filter_map(|a| a.to).min()))
    }

    fn holds_below(&self, below: Frame) -> Holds {
        self.holds_until(Some(below))
    }

    fn take_over(&mut self, _: &MemberKey, _: &[ActAt]) -> bool {
        unreachable!()
    }

    fn take_in(&mut self, whole: &[MemberKey], runs: &[(ChainId, u64, u64)], _: Option<Frame>) {
        for a in std::mem::take(&mut self.away) {
            let c = chain(a.who, 0);
            let named = |q: &u64| runs.iter().any(|(of, from, to)| *of == c && (from..=to).contains(&q));
            let is_in = whole.contains(&a.who) || self.held(&c, &[a]).iter().all(named);
            match a.to {
                _ if !is_in => self.away.push(a),
                Some(to) if whole.contains(&a.who) => drop(self.joined.insert(a.who, to)),
                _ => {}
            }
        }
    }

    fn members_with_all(&self) -> Vec<MemberKey> {
        unreachable!()
    }

    fn held_of(&self, _: &MemberKey, _: Option<Frame>) -> Vec<SignedEntry> {
        unreachable!()
    }

    fn both_sides(&self, _: Frame, _: Frame, _: &[(ChainId, u64, u64)]) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
        unreachable!()
    }

    fn all_here(&self, below: Frame) -> bool {
        below <= self.heard
    }

    fn chains_of(&self, who: &MemberKey) -> Vec<(ChainId, u64)> {
        self.chains.iter().filter(|(_, (of, _))| of == who).map(|(c, _)| (*c, self.count(c))).collect()
    }

    fn last_place(&self, c: &ChainId, to: u64, below: Frame) -> Option<u64> {
        let here = self.chains[c].1.get(..to as usize).filter(|_| to <= self.count(c))?;
        Some(here.iter().filter(|f| **f < below).count() as u64)
    }

    fn stamp_from(&self, c: &ChainId, seq: u64) -> Option<Frame> {
        self.chains[c].1.get(seq as usize - 1).copied()
    }
}

impl Here for Pc {
    fn log(&self) -> &dyn HoldsBack {
        self
    }

    fn present(&self) -> Frame {
        self.present
    }

    fn settled(&self) -> Frame {
        self.settled
    }

    fn shared_to(&self) -> Frame {
        Frame(0)
    }

    fn noted(&self, _: Frame) -> Noted {
        self.noted.clone()
    }

    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted {
        // Everybody is in the cell of their number.
        was_in(i128::from(whose.who.0[0]), from, whose.who.0[0])
    }

    fn has(&self, _: &CellKey) -> bool {
        true
    }

    fn had(&self, who: &MemberKey, cell: &CellKey, _: Frame) -> Option<Frame> {
        self.had.get(&(*who, *cell)).copied()
    }

    fn known_before(&self, _: Frame) -> KnownBefore {
        let had = self.had.iter().map(|((who, c), f)| ((*who, Frame(c.c[0] as u64)), *f));
        KnownBefore { gaps: had.collect(), ..KnownBefore::default() }
    }

    fn left(&self, who: &MemberKey) -> Option<Frame> {
        self.left.get(who).copied()
    }

    fn steps_before(&self) -> u64 {
        1_000_000
    }

    fn works_out(&self, c: &CellKey) -> bool {
        !self.not_mine.contains(c)
    }

    fn agreed(&self, whose: &Whose) -> Option<(Answer, Frame)> {
        self.agreed.get(whose).copied()
    }
}

/// Somebody was in cell `x` from `from` on and did something there.
fn was_in(x: i128, from: Frame, by: u8) -> Noted {
    let mut n = Noted::default();
    n.present.push((cell(x), Span::new(from, None)));
    n.happened.push((cell(x), from, Hash([by; 32])));
    n.now.insert(cell(x), Hash([by; 32]));
    n
}

fn all_of(notes: impl IntoIterator<Item = Noted>) -> Noted {
    notes.into_iter().fold(Noted::default(), |mut all, n| {
        all.with(n);
        all
    })
}

fn course(me: MemberKey) -> Course {
    Course::new(Config { me, hz: HZ as f64, strip: 1.0 })
}

type Answers<'a> = dyn Fn(&ApartOf) -> Option<(Holds, Noted)> + 'a;

/// Ticks from `from` to `to`, in seconds, four times in each, with whatever is asked answered at once. What there was to do but asking.
fn go(c: &mut Course, here: &Pc, with: &[MemberKey], (from, to): (f64, f64), answers: &Answers<'_>) -> Vec<Do> {
    let mut out = Vec::new();
    for n in 0..((to - from) * 4.0) as u32 {
        let now = at(from + f64::from(n) / 4.0);
        for d in c.tick(now, with, here) {
            match d {
                Do::Ask { to, what } => c.noted(to, &what, answers(&what), false, now),
                // Nothing of the others' went anywhere.
                Do::Say { to, of, went: Some(_) } => c.heard(to, of, Some(vec![]), now),
                Do::Say { .. } => {}
                other => out.push(other),
            }
        }
    }
    out
}

fn job(dos: &[Do]) -> Job {
    match dos {
        [Do::Work(job) | Do::PutIn(job)] => (**job).clone(),
        other => panic!("one job: {other:?}"),
    }
}

fn job_to_put_in(dos: &[Do]) -> Job {
    match dos {
        [Do::PutIn(job)] => (**job).clone(),
        other => panic!("one to put in: {other:?}"),
    }
}

/// One in which no cell has to be worked out: only what belongs to no place.
fn job_without_cells(dos: &[Do]) -> Job {
    match dos {
        [Do::Work(job)] if job.work.is_empty() => (**job).clone(),
        other => panic!("one without cells: {other:?}"),
    }
}

/// How many of `who`'s first game stamped in a time are among the places taken in.
fn taken(pc: &Pc, take: &Take, who: MemberKey, (from, to): (f64, f64)) -> usize {
    let c = chain(who, 0);
    let places = take.runs.iter().filter(|r| r.0 == c).flat_map(|r| r.1..=r.2);
    let stamps = places.map(|q| pc.chains[&c].1[q as usize - 1]);
    stamps.filter(|f| (s(from)..s(to)).contains(f)).count()
}

/// A and B were apart for a minute, B in cells 2 and 5, A in 1 and 5, and each heard the other again at another frame.
fn a_minute_apart() -> (Pc, Pc) {
    let mut a = pc(2, &[away(B, 100.0, 160.0)], 165.0);
    a.noted = all_of([was_in(1, s(100.0), 1), was_in(5, s(102.0), 1)]);
    let mut b = pc(2, &[away(A, 100.0, 158.0)], 165.0);
    b.noted = all_of([was_in(2, s(100.0), 2), was_in(5, s(101.0), 2)]);
    (a, b)
}

/// What each has right is taken from them. What both did something in is worked out from the first frame on that counts, up to where the
/// first of the two became a mixture, on both alike. It goes in once it is worked out, and then nothing is left to do. Red if each works
/// up to its own end.
#[test]
fn two_sides_become_one_up_to_the_first_end() {
    let (a, b) = a_minute_apart();
    for (me, other, theirs, mut here, there) in [(A, B, 2, a.clone(), b.clone()), (B, A, 1, b, a)] {
        let mut c = course(me);
        let is_in = Cell::new(false);
        let given = |what: &ApartOf| {
            // Once it is in, only from where they were heard again.
            let from = if is_in.get() { s(155.0) } else { s(100.0) };
            assert!(what.of == other && what.old.is_none() && what.from <= from, "{what:?}");
            there.gives()
        };
        let dos = go(&mut c, &here, &[A, B], (0.0, 2.0), &given);
        assert!(matches!(dos[..], [Do::Work(_)]), "{dos:?}");
        let j = job(&dos);
        assert_eq!((j.apart, j.as_of), (Frame(100 * HZ + 1), Some(s(158.0))));
        assert_eq!(j.work, [(cell(5), (s(101.0), Base::Common))].into());
        assert_eq!(j.fetch, [cell(theirs)].into());
        assert_eq!((j.from, j.keep, j.ended), (vec![other], false, None));
        assert_eq!(j.take.whole, [other]);
        assert_eq!(taken(&here, &j.take, other, (100.0, 158.0)), 58);
        assert_eq!(taken(&here, &j.take, other, (0.0, 200.0)), 58, "nothing twice, and the rest with the whole");
        assert_eq!(go(&mut c, &here, &[A, B], (2.0, 30.0), &given), [], "it takes its time");
        c.did(j.id, Did::Worked, at(30.0));
        let j = job_to_put_in(&go(&mut c, &here, &[A, B], (30.0, 31.0), &given));
        here.take_in(&j.take.whole, &j.take.runs, j.as_of);
        is_in.set(true);
        c.did(j.id, Did::Swapped, at(31.0));
        // Nothing is held back now, so it asks only from shortly before the other one was heard again.
        assert_eq!(go(&mut c, &here, &[A, B], (31.0, 60.0), &|_| there.gives()), []);
        // Once more, as they are still held to be apart until a statement fits: there is nothing left.
        assert_eq!((c.counts.gathered, c.counts.worked, c.counts.blind), (2, 1, 0));
    }
}

/// Up to ten seconds back all of it goes in as late actions; not where a place was begun without its latest state, nor after longer. Red
/// if a start from an old copy is overlooked.
#[test]
fn a_short_time_apart_goes_in_as_late_actions() {
    for (parted, started, short) in [(92.0, false, true), (92.0, true, false), (88.0, false, false)] {
        let mut a = pc(2, &[away(B, parted, 98.0)], 100.0);
        a.noted = was_in(1, s(parted), 1);
        let mut b = pc(2, &[away(A, parted, 98.0)], 100.0);
        b.noted = was_in(1, s(parted), 2);
        if started {
            b.noted.started.insert(cell(7), HowNew::Empty);
        }
        let mut c = course(A);
        let dos = go(&mut c, &a, &[A, B], (0.0, 1.0), &|_| b.gives());
        let j = job(&dos);
        assert_eq!((j.as_of.is_none(), matches!(dos[0], Do::PutIn(_))), (short, short), "{parted}, {started}: {j:?}");
        assert_eq!((j.take.whole, c.counts.short), (vec![B], u64::from(short)));
    }
}

/// (@chunks-reviewer) A was cut off, and had been in cell 7 before, which is still in their memory. B went there meanwhile, found nobody
/// who had it, and began it from an older copy. Cell 7 is worked out from A's state, on both machines, and also if it's a third one who has it
/// for A's side. If the copy was the newer one, B's stays. Red with nobody asked who had it last.
#[test]
fn a_place_in_somebody_s_memory_counts_before_an_older_copy() {
    let place = cell(7);
    for (left, began_from, real) in [(5_000, 1_004_000, true), (5_000, 1_006_000, false)] {
        for with_c in [false, true] {
            // C heard A all the time, and B just as late.
            let all = if with_c { vec![A, B, C] } else { vec![A, B] };
            let many = all.len() as u8;
            let had: BTreeMap<_, _> = [((if with_c { C } else { A }, place), Frame(left))].into();
            let of = |apart: &[Away], noted: Noted| Pc { noted, had: had.clone(), ..pc(many, apart, 165.0) };
            let a = of(&[away(B, 100.0, 160.0)], was_in(1, s(100.0), 1));
            let mut b = of(&[away(A, 100.0, 160.0), away(C, 100.0, 160.0)][..all.len() - 1], was_in(7, s(120.0), 2));
            let third = of(&[away(B, 100.0, 160.0)], was_in(1, s(100.0), 1));
            b.noted.started.insert(place, HowNew::of(began_from, Hash([5; 32])));
            let given = |what: &ApartOf| [&a, &b, &third][usize::from(what.of.0[0]) - 1].gives();
            for (me, here, theirs) in [(A, &a, Side::A), (B, &b, Side::B)] {
                let j = job(&go(&mut course(me), here, &all, (0.0, 2.0), &given));
                let what = format!("{me:?}, left at {left}, began from {began_from}, with C: {with_c}");
                if real {
                    assert_eq!(j.disputed.get(&place), Some(&(s(120.0), Base::Real(theirs))), "{what}");
                } else {
                    let of_b = if me == A { Side::B } else { Side::A };
                    assert_eq!((j.disputed.get(&place), j.right.get(&place)), (None, Some(&of_b)), "{what}");
                }
            }
        }
    }
}

/// A return has gone in, and only then comes a word of where somebody was. It says that place 7 should have begun from another state: A had it
/// later than the copy B began from, or not as late as was thought. Both machines work the return out once more, from the histories
/// of before and as of the same frame, and then each has the right one. Nothing more comes of it, until another word comes. Two
/// minutes later it's too late for that. Red if it isn't looked at again, or only once.
#[test]
fn a_late_word_on_who_had_a_place_last_puts_a_return_right() {
    let place = cell(7);
    // The copy is from frame 4,000 of this session.
    let (older, newer) = (Frame(3_000), Frame(5_000));
    // What A had, and what B began, by the side it is on there: one's own is always the first.
    for (me, of_a, of_b) in [(A, Side::A, Side::B), (B, Side::B, Side::A)] {
        let begins = |j: &Job, had: Frame, what: &str| {
            if had == newer {
                assert_eq!(j.disputed.get(&place), Some(&(s(120.0), Base::Real(of_a))), "{me:?}, {what}");
            } else {
                assert_eq!((j.disputed.get(&place), j.right.get(&place)), (None, Some(&of_b)), "{me:?}, {what}");
            }
        };
        for first in [older, newer] {
            let second = if first == older { newer } else { older };
            let a = Pc { noted: was_in(1, s(100.0), 1), ..pc(2, &[away(B, 100.0, 160.0)], 165.0) };
            let mut b = Pc { noted: was_in(7, s(120.0), 2), ..pc(2, &[away(A, 100.0, 160.0)], 165.0) };
            b.noted.started.insert(place, HowNew::of(1_004_000, Hash([5; 32])));
            let mut here = if me == A { a.clone() } else { b.clone() };
            let given = |what: &ApartOf| if what.of == A { a.gives() } else { b.gives() };
            here.had.insert((A, place), first);
            let mut c = course(me);
            let mut now = 0.0;
            // The job that comes of what is known now, worked out and put in.
            let mut next = |c: &mut Course, here: &mut Pc, many: u64| {
                let j = job(&go(c, here, &[A, B], (now, now + 2.0), &given));
                c.did(j.id, Did::Worked, at(now + 2.0));
                let in_it = job_to_put_in(&go(c, here, &[A, B], (now + 2.0, now + 4.0), &given));
                here.take_in(&in_it.take.whole, &in_it.take.runs, None);
                c.did(in_it.id, Did::Swapped, at(now + 4.0));
                assert_eq!(go(c, here, &[A, B], (now + 4.0, now + 14.0), &given), [], "{me:?}: nothing new");
                assert_eq!(c.counts.begun_again, many);
                now += 14.0;
                j
            };
            let j = next(&mut c, &mut here, 0);
            begins(&j, first, "first");
            assert!(!j.anew);
            for (n, had) in [(1, second), (2, first)] {
                here.had.insert((A, place), had);
                let again = next(&mut c, &mut here, n);
                begins(&again, had, "again");
                assert!(again.anew && again.as_of == j.as_of && again.take == Take::default());
            }
            here.had.insert((A, place), second);
            assert_eq!(go(&mut c, &here, &[A, B], (now + 120.0, now + 125.0), &given), [], "too late");
            let [starts] = &mut c.take_over()[..] else { panic!("it is counted, once") };
            assert!(is_late(starts, &here));
            starts.is_counted();
            assert!(!is_late(starts, &here));
        }
    }
}

/// Whether a return's places began from others than they should have, as this machine knows by now.
fn is_late(starts: &mut Starts, here: &Pc) -> bool {
    starts.look(here.known_before(starts.as_of()), &|who, c, r| here.had(who, c, r))
}

/// (@chunks-reviewer) A return is worked out once more for a late word, and that comes to nothing: it fails, or can't be put in. Half a minute later it
/// is tried again, until it is in. If somebody comes back while it runs, they go first, and what never went in is counted as
/// too late. Red with what should be in taken for what is.
#[test]
fn what_comes_to_nothing_the_second_time_is_tried_again() {
    let place = cell(7);
    let a = Pc { noted: was_in(1, s(100.0), 1), ..pc(2, &[away(B, 100.0, 160.0)], 200.0) };
    let mut b = Pc { noted: was_in(7, s(120.0), 2), ..pc(2, &[away(A, 100.0, 160.0)], 200.0) };
    b.noted.started.insert(place, HowNew::of(1_004_000, Hash([5; 32])));
    let given = |_: &ApartOf| b.gives();
    for comes_back in [false, true] {
        let mut here = a.clone();
        here.had.insert((A, place), Frame(3_000));
        let mut c = course(A);
        let j = job(&go(&mut c, &here, &[A, B], (0.0, 2.0), &given));
        c.did(j.id, Did::Worked, at(2.0));
        let j = job_to_put_in(&go(&mut c, &here, &[A, B], (2.0, 4.0), &given));
        here.take_in(&j.take.whole, &j.take.runs, None);
        c.did(j.id, Did::Swapped, at(4.0));
        here.had.insert((A, place), Frame(5_000));
        let again = job(&go(&mut c, &here, &[A, B], (4.0, 8.0), &given));
        assert!(again.anew);
        if comes_back {
            here.away.push(away(B, 170.0, 175.0));
            here.joined.clear();
            let later = Pc { noted: was_in(9, s(171.0), 2), ..pc(2, &[away(A, 170.0, 175.0)], 200.0) };
            let given = |_: &ApartOf| later.gives();
            let dos = go(&mut c, &here, &[A, B], (8.0, 12.0), &given);
            assert!(matches!(dos[..], [Do::Drop(id), ..] if id == again.id), "{dos:?}");
            let more = dos.iter().find_map(|d| match d {
                Do::Work(job) | Do::PutIn(job) => Some((**job).clone()),
                _ => None,
            });
            let more = more.expect("they go in first");
            assert!(!more.anew);
            c.did(more.id, Did::Worked, at(12.0));
            go(&mut c, &here, &[A, B], (12.0, 14.0), &given);
            here.take_in(&more.take.whole, &more.take.runs, None);
            c.did(more.id, Did::Swapped, at(14.0));
            let mut over = c.take_over();
            assert_eq!(over.len(), 1, "of the first one nothing is kept any more");
            assert!(is_late(&mut over[0], &here), "it never went in");
            assert_eq!(c.counts.begun_again, 0);
            continue;
        }
        c.did(again.id, Did::Gone, at(8.0));
        assert_eq!(go(&mut c, &here, &[A, B], (8.0, 37.0), &given), [], "not at once");
        let again = job(&go(&mut c, &here, &[A, B], (37.0, 41.0), &given));
        c.did(again.id, Did::Worked, at(41.0));
        assert!(matches!(go(&mut c, &here, &[A, B], (41.0, 43.0), &given)[..], [Do::PutIn(_)]));
        c.begin_again(at(43.0));
        assert_eq!((go(&mut c, &here, &[A, B], (43.0, 72.0), &given), c.counts.begun_again), (vec![], 0));
        let again = job(&go(&mut c, &here, &[A, B], (72.0, 76.0), &given));
        c.did(again.id, Did::Worked, at(76.0));
        let j = job_to_put_in(&go(&mut c, &here, &[A, B], (76.0, 78.0), &given));
        c.did(j.id, Did::Swapped, at(78.0));
        assert_eq!((go(&mut c, &here, &[A, B], (78.0, 90.0), &given), c.counts.begun_again), (vec![], 1));
        assert!(!is_late(&mut c.over()[0], &here), "it is in");
    }
}

/// B was away, and C too, each on their own. One after the other is joined with A, and what the second one did stays held back until it
/// is its turn, though it is heard as well. Red if whoever is heard goes in with the first.
#[test]
fn several_who_come_back_are_joined_one_after_the_other() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 90.0, 161.0)], 165.0);
    a.noted = was_in(5, s(90.0), 1);
    let mut b = pc(3, &[away(A, 100.0, 160.0), away(C, 90.0, 162.0)], 165.0);
    b.noted = was_in(5, s(100.0), 2);
    let mut other = pc(3, &[away(A, 90.0, 161.0), away(B, 90.0, 162.0)], 165.0);
    other.noted = was_in(5, s(90.0), 3);
    let given = |what: &ApartOf| if what.of == B { b.gives() } else { other.gives() };
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B, C], (0.0, 2.0), &given));
    assert_eq!((j.as_of, j.theirs, j.keep), (Some(s(160.0)), vec![now_of(B)], true));
    assert_eq!(j.take.whole, [B]);
    assert_eq!(taken(&a, &j.take, C, (0.0, 200.0)), 0);
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B, C], (2.0, 3.0), &given));
    a.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(3.0));
    let j = job(&go(&mut c, &a, &[A, B, C], (3.0, 4.0), &given));
    // B is named once more, until a statement of theirs fits, though all of theirs is in.
    assert_eq!((j.take.whole.clone(), j.theirs, j.keep), (vec![B, C], vec![now_of(C)], false));
    assert_eq!((taken(&a, &j.take, B, (0.0, 200.0)), taken(&a, &j.take, C, (90.0, 160.0))), (0, 70));
}

/// Of one side is whoever holds the same, whomever they heard, and their notes count with mine. Somebody who has more of a player who is
/// still away is joined too, and that player stays away. Red if a side is only myself.
#[test]
fn a_side_is_whoever_holds_the_same() {
    let mut a = pc(3, &[away(C, 100.0, 160.0)], 165.0);
    a.noted = was_in(1, s(100.0), 1);
    let mut b = a.clone();
    b.noted = was_in(5, s(100.0), 2);
    let mut other = pc(3, &[away(A, 100.0, 160.0), away(B, 100.0, 160.0)], 165.0);
    other.noted = was_in(5, s(100.0), 3);
    let given = |what: &ApartOf| if what.of == B { b.gives() } else { other.gives() };
    let j = job(&go(&mut course(A), &a, &[A, B, C], (0.0, 2.0), &given));
    assert_eq!((j.ours, j.theirs), (vec![now_of(A), now_of(B)], vec![now_of(C)]));
    assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(5)], "B was there, for our side");
    assert!(!j.back && j.stays == Side::A);

    let a = pc(4, &[away(D, 100.0, None)], 165.0);
    let mut b = pc(4, &[away(D, 102.0, None)], 165.0);
    b.noted = was_in(4, s(100.0), 4);
    let j = job(&go(&mut course(A), &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
    assert_eq!((j.take.whole.clone(), j.keep), (vec![], true));
    assert_eq!((taken(&a, &j.take, D, (0.0, 200.0)), taken(&a, &j.take, D, (100.0, 102.0))), (2, 2));
}

/// Whoever says nothing for ten seconds is waited for no longer: all where they were counts as noted, and as nobody has their places, what
/// they did there is worked out. "Not yet" is asked again. Red if one who never answers holds it up.
#[test]
fn notes_that_don_t_come_are_waited_for_ten_seconds() {
    let (a, b) = a_minute_apart();
    let mut c = course(A);
    let (mut asked, mut dos) = (0, Vec::new());
    let mut last = None;
    for n in 0..48 {
        let now = at(f64::from(n) / 4.0);
        for d in c.tick(now, &[A, B], &a) {
            match d {
                Do::Ask { to, what } => {
                    asked += 1;
                    if asked < 4 {
                        c.noted(to, &what, None, true, now);
                    }
                    last = Some(what);
                }
                // That it is at it.
                Do::Say { .. } => {}
                d => dos.push((n, d)),
            }
        }
    }
    let [(n, Do::Work(j))] = &dos[..] else { panic!("{dos:?}") };
    assert!((40..=42).contains(n) && asked == 4, "{n}, {asked}");
    assert_eq!((j.as_of, c.counts.blind), (Some(s(160.0)), 1), "up to my own end");
    assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(2)]);
    assert_eq!(j.take.whole, [B]);
    // An answer that comes later changes nothing.
    c.noted(B, &last.expect("it was asked"), b.gives(), false, at(12.0));
    assert_eq!(go(&mut c, &a, &[A, B], (12.0, 20.0), &|_| None), []);
}

/// B itself falling away starts nothing over. But what it did in a second time away isn't worked out by that job, so B stays apart: only
/// what the job was about goes in. Red if all of B goes in then.
#[test]
fn whoever_drops_out_meanwhile_starts_nothing_over() {
    let (mut a, b) = a_minute_apart();
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    let id = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given)).id;
    a.away.push(away(B, 162.0, 164.0));
    assert_eq!(go(&mut c, &a, &[A], (2.0, 10.0), &given), []);
    c.did(id, Did::Worked, at(10.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B], (10.0, 11.0), &given));
    assert_eq!((j.id, j.take.whole.clone()), (id, vec![]));
    assert_eq!(taken(&a, &j.take, B, (100.0, 158.0)), 58);
}

/// A's machine, which didn't hear C from 100 s on: it crashed at `ended` and was let in anew at `anew`. And C's old history.
fn after_a_crash(ended: f64, anew: f64) -> (Pc, (Holds, Noted)) {
    let mut a = pc(3, &[away(C, 100.0, anew)], 400.0).comes_anew(C, ended, anew);
    a.noted = was_in(5, s(100.0), 1);
    let theirs = pc(3, &[away(A, 100.0, None), away(B, 100.0, None)], 400.0).comes_anew(C, ended, anew);
    let holds = Holds { stopped: true, ..theirs.holds_until(Some(s(ended))) };
    (a, (holds, was_in(5, s(100.0), 3)))
}

/// C crashed, plays along as a newcomer, and has its old game's history. That waits for an admin's word, which has to be settled, and goes
/// up to its frame. Nobody is asked about the last two seconds before a crash, however long the player was away, nor about somebody who is
/// back within a minute. Red if the word counts before it is settled, and if it goes by how long the old game went on.
#[test]
fn an_old_game_waits_for_an_admin_s_word() {
    let old = Whose { old: Some(s(300.0)), who: C };
    let (mut a, theirs) = after_a_crash(200.0, 300.0);
    // What everybody did gets here two seconds late, as from a slow machine.
    (a.present, a.heard) = (s(402.0), s(400.0));
    let now = a.holds();
    let given =
        |what: &ApartOf| if what.old.is_some() { Some(theirs.clone()) } else { Some((now.clone()?, Noted::default())) };
    let mut c = course(A);
    assert_eq!(go(&mut c, &a, &[A, B, C], (0.0, 3.0), &given), []);
    let asks = Asks {
        theirs: vec![old],
        apart: Frame(100 * HZ + 1),
        until: Frame(199 * HZ + 4),
        cells: vec![cell(5)],
        places: vec![BTreeSet::from([cell(5)])],
        ours: vec![],
        cant: false,
        agreed: false,
    };
    assert_eq!(c.asking(), std::slice::from_ref(&asks));
    a.agreed.insert(old, (Answer::Join, s(410.0)));
    (a.present, a.heard) = (s(412.0), s(410.0));
    assert_eq!(go(&mut c, &a, &[A, B, C], (3.0, 6.0), &given), []);
    assert_eq!(c.asking(), [Asks { agreed: true, ..asks.clone() }]);
    (a.settled, a.present, a.heard) = (s(412.0), s(414.0), s(412.0));
    let j = job(&go(&mut c, &a, &[A, B, C], (6.0, 9.0), &given));
    assert_eq!((j.as_of, j.ended, j.theirs), (Some(s(410.0)), Some(s(200.0)), vec![old]));
    assert_eq!((taken(&a, &j.take, C, (100.0, 200.0)), j.take.whole.len()), (100, 0));
    assert!(c.asking().is_empty());

    // It can't be worked out: then an admin has to say which one stays.
    c.did(j.id, Did::Cant, at(9.0));
    assert_eq!(go(&mut c, &a, &[A, B, C], (9.0, 12.0), &given), []);
    assert_eq!(c.asking(), [Asks { cant: true, ..asks }]);
    for (answer, fetched) in [(Answer::KeepTheirs, true), (Answer::KeepOurs, false)] {
        let (mut c, mut a) = (c.clone(), a.clone());
        a.agreed.insert(old, (answer, s(411.0)));
        let j = job_without_cells(&go(&mut c, &a, &[A, B, C], (12.0, 14.0), &given));
        assert_eq!((j.fetch.contains(&cell(5)), c.counts.one_stays), (fetched, 1));
        assert_eq!(taken(&a, &j.take, C, (100.0, 200.0)), 100, "the actions go in either way");
    }

    // How long the old game went on, when its player was let in anew, and whether an admin is asked.
    for (ended, anew, asks) in [(102.0, 300.0, false), (130.0, 300.0, true), (130.0, 155.0, false)] {
        let (a, theirs) = after_a_crash(ended, anew);
        let given = |what: &ApartOf| {
            if what.old.is_some() { Some(theirs.clone()) } else { Some((a.holds()?, Noted::default())) }
        };
        let mut c = course(A);
        let dos = go(&mut c, &a, &[A, B, C], (0.0, 3.0), &given);
        assert_eq!((dos.is_empty(), c.asking().len()), (asks, usize::from(asks)), "{ended}, {anew}");
        assert_eq!(c.counts.unasked, u64::from(!asks && anew > 200.0));
        if !asks {
            assert_eq!((job(&dos).ended, job(&dos).as_of), (Some(s(ended)), Some(s(400.0))));
        }
    }
}

/// B took all of A's in as late actions already, so its world is no mixture: what both did something in is fetched from B as it is
/// now, and nothing is worked out twice. Red if B's history from before is asked for, which it no longer has.
#[test]
fn whoever_has_all_of_it_already_gives_it() {
    let (a, mut b) = a_minute_apart();
    b.away.clear();
    assert_eq!(b.holds().unwrap().until, None);
    let j = job_without_cells(&go(&mut course(A), &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
    assert_eq!((j.as_of, j.fetch, j.from), (Some(s(160.0)), [cell(2), cell(5)].into(), vec![B]));
}

/// The other side lacks something of mine from long before I missed anything: the notes are asked for once more, from there on. What
/// somebody else works out, and I have, is fetched.
#[test]
fn the_notes_go_back_to_what_either_lacks() {
    let (mut a, mut b) = a_minute_apart();
    a.not_mine.insert(cell(5));
    b.away = vec![away(A, 60.0, 158.0)];
    let from = std::cell::RefCell::new(Vec::new());
    let given = |what: &ApartOf| {
        from.borrow_mut().push(what.from);
        b.gives()
    };
    let j = job_without_cells(&go(&mut course(A), &a, &[A, B], (0.0, 3.0), &given));
    let first = Frame(60 * HZ + 1);
    assert_eq!((j.apart, from.into_inner()), (first, vec![Frame(95 * HZ + 2), first]));
    assert_eq!(j.fetch, [cell(2), cell(5)].into());
}

/// Something B names isn't here: it waits for that, and after ten seconds goes on as if B had given no notes. Red if it waits for good.
#[test]
fn what_nobody_has_is_waited_for_ten_seconds() {
    let (mut a, b) = a_minute_apart();
    a.here.insert(chain(B, 0), 140);
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    assert_eq!(go(&mut c, &a, &[A, B], (0.0, 5.0), &given), []);
    let (mut soon, mut all) = (c.clone(), a.clone());
    all.here.clear();
    let j = job(&go(&mut soon, &all, &[A, B], (5.0, 6.0), &given));
    assert_eq!((j.work.contains_key(&cell(5)), soon.counts.blind), (true, 0));
    // It looks once a second.
    let j = job(&go(&mut c, &a, &[A, B], (5.0, 13.0), &given));
    assert_eq!((j.take.whole, c.counts.blind), (vec![B], 1));
}

/// Two whose games stayed open can't be worked out together: on both machines the same one stays, the larger side's, and of two as large
/// that with the lowest key. What belongs to no place is worked out all the same. If the small world comes out open, or not even that can
/// be worked out, nothing goes in, and it is tried again after half a minute. Red if nothing is worked out then.
#[test]
fn what_can_t_be_worked_out_leaves_the_same_side_on_both() {
    let (a, b) = a_minute_apart();
    for (me, here, there, fetched) in [(A, &a, &b, false), (B, &b, &a, true)] {
        let given = |_: &ApartOf| there.gives();
        let mut c = course(me);
        let id = job(&go(&mut c, here, &[A, B], (0.0, 2.0), &given)).id;
        let mut open = c.clone();
        c.did(id, Did::Cant, at(2.0));
        let j = job_without_cells(&go(&mut c, here, &[A, B], (2.0, 3.0), &given));
        assert_eq!((j.fetch.contains(&cell(5)), j.take.whole.len()), (fetched, 1), "{me:?}");
        let mut none = c.clone();
        none.did(j.id, Did::Cant, at(2.0));
        c.did(j.id, Did::Worked, at(3.0));
        assert_eq!(job_to_put_in(&go(&mut c, here, &[A, B], (3.0, 4.0), &given)), j);
        open.did(id, Did::Open, at(2.0));
        for mut c in [open, none] {
            assert_eq!(go(&mut c, here, &[A, B], (3.0, 31.0), &given), []);
            let again = go(&mut c, here, &[A, B], (31.0, 34.0), &given);
            assert!(matches!(&again[..], [Do::Work(j)] if j.work.len() == 1), "{again:?}");
        }
    }
}

/// Once nothing is held back any more, a job under way is dropped, and what comes of it is nobody's. But not one that is being put in:
/// its actions are in then. Red if that one is dropped too.
#[test]
fn a_job_for_nothing_is_dropped() {
    let (mut a, b) = a_minute_apart();
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    let id = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given)).id;
    a.away.clear();
    assert_eq!(go(&mut c, &a, &[A, B], (2.0, 3.0), &given), [Do::Drop(id)]);
    c.did(id, Did::Worked, at(3.0));
    assert_eq!(go(&mut c, &a, &[A, B], (3.0, 4.0), &given), []);

    let (mut a, _) = a_minute_apart();
    let id = job(&go(&mut c, &a, &[A, B], (4.0, 6.0), &given)).id;
    c.did(id, Did::Worked, at(6.0));
    job_to_put_in(&go(&mut c, &a, &[A, B], (6.0, 7.0), &given));
    a.away.clear();
    assert_eq!(go(&mut c, &a, &[A, B], (7.0, 9.0), &given), []);
    assert_eq!(c.job().map(|j| j.id), Some(id));
    c.did(id, Did::Swapped, at(9.0));
    assert_eq!((go(&mut c, &a, &[A, B], (9.0, 10.0), &given), c.job()), (vec![], None));
}

/// What a history holds, in places: the last one is one that is in it, whatever was held back at its end, and only what lies below the
/// frame counts. So two that hold the same up to there are equal, however much later one of them ends.
#[test]
fn two_histories_that_hold_the_same_are_equal() {
    let early = pc(2, &[away(B, 100.0, 160.0)], 165.0);
    let late = pc(2, &[away(B, 100.0, 163.0)], 165.0);
    let acts = |p: &Pc, r: f64| Acts::of(&p.holds().unwrap(), (Frame(0), s(r)), &early).expect("all here");
    assert_eq!(acts(&early, 160.0), acts(&late, 160.0));
    assert_ne!(acts(&early, 160.0), acts(&early, 150.0));
    let more = pc(2, &[away(B, 101.0, 160.0)], 165.0);
    let lacks = acts(&more, 160.0).without(&acts(&early, 160.0));
    assert_eq!(lacks.runs().collect::<Vec<_>>(), [(chain(B, 0), 101, 101)]);
    assert!(acts(&early, 160.0).is_in(&acts(&more, 160.0)) && !acts(&more, 160.0).is_in(&acts(&early, 160.0)));
    assert_eq!(acts(&early, 160.0).with(&lacks), acts(&more, 160.0));
    assert_eq!((lacks.first(&early), lacks.last(&early)), (Some(Frame(100 * HZ + 2)), Some(Frame(100 * HZ + 2))));
}

/// C is still busy with a return of its own from before A and B parted, and names that one's end. It says nothing of this one, so A and B
/// are joined up to where they heard each other again, and C counts as if it had given no notes. Red if the lowest end of all counts.
#[test]
fn an_end_from_before_the_parting_holds_nobody_up() {
    let mut a = pc(3, &[away(B, 105.0, 110.0)], 165.0);
    a.noted = was_in(5, s(105.0), 1);
    let mut b = pc(3, &[away(A, 105.0, 111.0)], 165.0);
    b.noted = was_in(5, s(105.0), 2);
    let busy = pc(3, &[], 165.0).holds_until(Some(s(100.0)));
    for old in [100.0, 0.0] {
        let busy = Holds { until: Some(s(old)), ..busy.clone() };
        let given = |what: &ApartOf| if what.of == B { b.gives() } else { Some((busy.clone(), Noted::default())) };
        let mut c = course(A);
        let j = job(&go(&mut c, &a, &[A, B, C], (0.0, 2.0), &given));
        assert_eq!((j.as_of, c.counts.old_ends), (Some(s(110.0)), 1), "{old}");
        assert!(j.theirs.contains(&now_of(B)) && j.work.contains_key(&cell(5)));
    }
}

/// Both did something in cells 5 and 7, and a script lies in 7. One version stays there, on both machines alike, though only one of them
/// has work in 7, and 5 is worked out on both. Red if one version stays in all that a machine has to work out.
#[test]
fn a_script_keeps_one_version_only_where_it_lies() {
    let (mut a, mut b) = a_minute_apart();
    a.noted.with(was_in(7, s(103.0), 1));
    b.noted.with(was_in(7, s(104.0), 2));
    b.noted.scripts.push((cell(7), [1; 32], Span::new(s(100.0), None)));
    a.not_mine.insert(cell(7));
    for (me, here, there, fetched) in [(A, &a, &b, false), (B, &b, &a, true)] {
        let j = job(&go(&mut course(me), here, &[A, B], (0.0, 2.0), &|_| there.gives()));
        assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(5)], "{me:?}");
        assert_eq!((j.one_stays, j.fetch.contains(&cell(7))), ([cell(7)].into(), fetched), "{me:?}");
        assert_eq!(j.right[&cell(7)], if me == A { Side::A } else { Side::B });
    }
}

/// An old game that waits for an admin makes nobody else's notes longer: B's are asked for from where B was apart. Red with one start
/// for all.
#[test]
fn each_is_asked_from_where_they_were_apart() {
    let (mut a, theirs) = after_a_crash(200.0, 300.0);
    a.away.push(away(B, 380.0, 395.0));
    let from = std::cell::RefCell::new(BTreeMap::new());
    let given = |what: &ApartOf| {
        from.borrow_mut().entry((what.of, what.old)).or_insert(what.from);
        what.old.is_some().then(|| theirs.clone())
    };
    go(&mut course(A), &a, &[A, B, C], (0.0, 1.0), &given);
    let from = from.into_inner();
    assert_eq!(from[&(B, None)], Frame(375 * HZ + 2));
    assert_eq!(from[&(C, Some(s(300.0)))], Frame(95 * HZ + 3));
}

/// A returner whose machine says that its old game ended two seconds after the parting, but names actions of a hundred: that history is none,
/// and an admin is asked all the same. Red if the frame it names is believed.
#[test]
fn an_old_game_can_t_be_said_to_have_ended_early() {
    let (a, (holds, noted)) = after_a_crash(200.0, 300.0);
    let theirs = (Holds { until: Some(s(102.0)), ..holds }, noted);
    let given =
        |what: &ApartOf| if what.old.is_some() { Some(theirs.clone()) } else { Some((a.holds()?, Noted::default())) };
    let mut c = course(A);
    assert_eq!(go(&mut c, &a, &[A, B, C], (0.0, 3.0), &given), []);
    assert_eq!(c.asking().iter().map(|a| a.until).collect::<Vec<_>>(), [Frame(199 * HZ + 4)]);
}

/// Whatever a returner's machine says, no action of the old game goes in without a word: neither if the new game claims to have all of it, and says
/// that the old one had none after the parting, nor if it names only the first three seconds, to name the next ones after that. Red if it is asked
/// only of what somebody calls their old game, and if it counts how much of it would go in now.
#[test]
fn an_old_game_can_t_come_in_by_another_name() {
    for named in [None, Some(102.9)] {
        let mut a = pc(3, &[away(C, 100.0, 300.0)], 400.0).comes_anew(C, 200.0, 300.0);
        a.noted = was_in(5, s(100.0), 1);
        let all = pc(3, &[], 400.0).comes_anew(C, 200.0, 300.0);
        let now = (Holds { until: named.map(s), ..all.holds_until(named.map(s)) }, was_in(5, s(100.0), 3));
        // Of the old one it says that it stopped before any of that.
        let old = a.holds_until(Some(s(named.unwrap_or(100.0))));
        let old = (Holds { stopped: true, ..old }, Noted::default());
        let given = |what: &ApartOf| match (what.of, what.old) {
            (C, None) => Some(now.clone()),
            (C, _) => Some(old.clone()),
            _ => Some((a.holds()?, Noted::default())),
        };
        let mut c = course(A);
        assert_eq!(go(&mut c, &a, &[A, B, C], (0.0, 3.0), &given), [], "{named:?}");
        let asked: Vec<Vec<Whose>> = c.asking().iter().map(|a| a.theirs.clone()).collect();
        assert_eq!(asked, [vec![Whose { old: Some(s(300.0)), who: C }]], "{named:?}");
    }
}

/// Where a script lies in what an old game and this side both did something in, the card asks at once which of the two stays, and "join"
/// doesn't count. Red if the larger side decides that.
#[test]
fn an_admin_says_which_stays_where_a_script_lies() {
    let old = Whose { old: Some(s(300.0)), who: C };
    let (mut a, mut theirs) = after_a_crash(200.0, 300.0);
    theirs.1.scripts.push((cell(5), [1; 32], Span::new(s(100.0), None)));
    let now = a.holds();
    let given =
        |what: &ApartOf| if what.old.is_some() { Some(theirs.clone()) } else { Some((now.clone()?, Noted::default())) };
    let mut c = course(A);
    a.agreed.insert(old, (Answer::Join, s(390.0)));
    assert_eq!(go(&mut c, &a, &[A, B, C], (0.0, 3.0), &given), []);
    assert!(c.asking().iter().all(|a| a.cant && !a.agreed) && c.asking().len() == 1);
    a.agreed.insert(old, (Answer::KeepTheirs, s(390.0)));
    let j = job_without_cells(&go(&mut c, &a, &[A, B, C], (3.0, 6.0), &given));
    assert!(j.fetch.contains(&cell(5)));
}

/// C crashed and is back within seconds, after the last full ten seconds. What it did last is looked for again once that is past. Red if
/// it stays held back until something else changes.
#[test]
fn whoever_is_back_quickly_isn_t_forgotten() {
    let mut a = pc(3, &[away(C, 101.0, 108.0)], 109.0).comes_anew(C, 103.0, 108.0);
    a.noted = was_in(5, s(101.0), 1);
    let given = |what: &ApartOf| if what.old.is_some() { None } else { Some((a.holds()?, Noted::default())) };
    let mut c = course(A);
    assert_eq!(go(&mut c, &a, &[A, B, C], (0.0, 5.0), &given), []);
    let mut later = pc(3, &[away(C, 101.0, 108.0)], 121.0).comes_anew(C, 103.0, 108.0);
    later.noted = a.noted.clone();
    let given = |what: &ApartOf| if what.old.is_some() { None } else { Some((later.holds()?, Noted::default())) };
    let j = job(&go(&mut c, &later, &[A, B, C], (5.0, 15.0), &given));
    assert_eq!((j.as_of, taken(&later, &j.take, C, (101.0, 103.0))), (Some(s(120.0)), 2));
}

/// A place gets its real state while nobody was away: that is worked out and put in like a joining, and asks nobody for anything. Once somebody is
/// heard again it gives way, and has to be handed in anew. Red with the course cleared as soon as nothing is held back, and with
/// the job left as it is when a return begins.
#[test]
fn a_place_s_job_goes_in_alone_and_gives_way_to_a_return() {
    let of_place = || Job {
        as_of: Some(s(50.0)),
        work: [(cell(4), (s(10.0), Base::Real(Side::B)))].into(),
        copies: vec![Real(Copied(Arc::new(4u8)))],
        ..Job::of(s(10.0), None)
    };
    let (alone, (back, _)) = (pc(2, &[], 60.0), a_minute_apart());
    let mut c = course(A);
    assert!(!c.place(Job { copies: vec![], ..of_place() }, at(60.0)), "it is about no place");
    assert!(c.place(of_place(), at(60.0)) && !c.place(of_place(), at(60.0)), "one at a time");
    let work = job(&go(&mut c, &alone, &[B], (60.0, 61.0), &|_| None));
    assert_eq!((work.as_of, work.work.len(), c.take_placed()), (Some(s(50.0)), 1, None));
    c.did(work.id, Did::Worked, at(61.0));
    let put = job_to_put_in(&go(&mut c, &alone, &[B], (61.0, 62.0), &|_| None));
    assert!(c.is_putting_in());
    c.did(put.id, Did::Swapped, at(62.0));
    assert_eq!((c.take_placed(), c.take_placed(), c.job()), (Some(Did::Swapped), None, None));

    assert!(c.place(of_place(), at(62.0)));
    let again = job(&go(&mut c, &alone, &[B], (62.0, 63.0), &|_| None));
    let dos = go(&mut c, &back, &[B], (165.0, 165.25), &|_| None);
    assert_eq!(dos, [Do::Drop(again.id)]);
    assert_eq!(c.take_placed(), Some(Did::Gone));
    assert!(!c.place(of_place(), at(165.0)), "the return goes first");
}

fn reached(disputed: &[i128], reached: &[i128]) -> Reached {
    let of = |all: &[i128]| all.iter().map(|x| cell(*x)).collect();
    Reached { disputed: of(disputed), reached: of(reached) }
}

/// One tick at each quarter of a second, with nobody answering anything.
fn alone(c: &mut Course, here: &Pc, with: &[MemberKey], (from, to): (f64, f64)) -> Vec<Do> {
    let ticks = ((to - from) * 4.0) as u32;
    (0..ticks).flat_map(|n| c.tick(at(from + f64::from(n) / 4.0), with, here)).collect()
}

/// B's player is in places 2 and 6 and doesn't work out 5. At A something went from 5 to 6. B hears of it before anything goes in, works 5 out too and only
/// then puts it in, as of the same frame. Red where each only works out where its own player is, and where it goes in before A has spoken.
#[test]
fn whoever_has_a_place_that_something_came_to_works_it_out_too() {
    let (a, mut b) = a_minute_apart();
    b.not_mine = [cell(5)].into();
    let from_a = |what: &ApartOf| (what.of == A).then(|| (a.holds().expect("known"), a.noted.clone()));
    let mut c = course(B);
    let first = job(&go(&mut c, &b, &[A], (165.0, 166.0), &from_a));
    assert!(first.work.is_empty() && first.disputed.contains_key(&cell(5)));
    let r = first.as_of.expect("a small world");
    c.did(first.id, Did::Worked, at(166.0));
    let waits = alone(&mut c, &b, &[A], (166.0, 170.0));
    assert_eq!(waits, [Do::Say { to: A, of: r, went: Some(vec![]) }], "it waits for A's word");
    // A is still at it: that is waited for too.
    c.heard(A, r, None, at(174.0));
    assert_eq!(alone(&mut c, &b, &[A], (174.0, 183.5)), []);
    c.heard(A, r, Some(vec![reached(&[5], &[6])]), at(183.5));
    let more = alone(&mut c, &b, &[A], (183.5, 184.0));
    let more: Vec<Do> = more.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect();
    let more = job(&more);
    assert_eq!((more.as_of, more.work.keys().copied().collect::<Vec<_>>()), (Some(r), vec![cell(5)]));
    assert!(more.id != first.id && !more.fetch.contains(&cell(5)));
    c.went(more.id, vec![[cell(5), cell(6)].into()]);
    c.did(more.id, Did::Worked, at(185.0));
    let dos = alone(&mut c, &b, &[A], (185.0, 185.5));
    let [Do::PutIn(put), Do::Say { went: Some(said), .. }] = &dos[..] else { panic!("{dos:?}") };
    assert_eq!((said, &put.reached), (&vec![reached(&[5], &[6])], &vec![reached(&[5], &[6])]));
    assert_eq!(c.counts.further, 1);
}

/// An edit doesn't count after all, and it did something at A in place 5, which B's machine has never had: it was no more than told of what went on
/// from there to its own place 6. So B hands in a job with nothing to work out and says so. Once A says where things went it works 5 out too, without
/// the edit, and only then puts it in. If A's word comes after B was through, B does it then, from its own history as it is, since
/// nothing had gone in. Red where only the places are waited for that this machine knows of, and with a history from before taken for that.
#[test]
fn whoever_lacks_the_place_of_an_edit_works_out_what_came_of_it_too() {
    let mut b = pc(2, &[], 60.0);
    b.not_mine = [cell(5)].into();
    let without = || Job { as_of: Some(s(50.0)), without: [EntryRef(Hash([4; 32]))].into(), ..Job::of(s(10.0), None) };
    let others = |dos: Vec<Do>| -> Vec<Do> { dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect() };
    for late in [false, true] {
        let mut c = course(B);
        assert!(c.place(without(), at(60.0)));
        assert_eq!(
            alone(&mut c, &b, &[A], (60.0, 65.0)),
            [Do::Say { to: A, of: s(50.0), went: Some(vec![]) }],
            "nothing went anywhere from here, and A may be at it"
        );
        if late {
            assert_eq!(others(alone(&mut c, &b, &[A], (65.0, 72.0))), []);
            assert_eq!(c.take_placed(), Some(Did::Swapped), "nobody is waited for for good");
        }
        c.heard(A, s(50.0), Some(vec![reached(&[5], &[6])]), at(72.0));
        let work = job(&others(alone(&mut c, &b, &[A], (72.0, 73.0))));
        assert_eq!(work.work, [(cell(5), (s(10.0), Base::Common))].into());
        assert_eq!((work.as_of, work.without.len(), work.anew), (Some(s(50.0)), 1, false));
        c.went(work.id, vec![[cell(5), cell(6)].into()]);
        c.did(work.id, Did::Worked, at(74.0));
        c.heard(A, s(50.0), Some(vec![reached(&[5], &[6])]), at(74.0));
        let put = job_to_put_in(&others(alone(&mut c, &b, &[A], (74.0, 75.0))));
        assert_eq!(put.reached, [reached(&[5], &[6])]);
        assert_eq!(c.edits_needed_from(at(75.0)), Some(s(10.0)));
        c.did(put.id, Did::Swapped, at(76.0));
        assert_eq!([at(77.0), at(400.0)].map(|t| c.edits_needed_from(t)), [Some(s(10.0)), None]);
    }
}

/// Nobody is waited for longer than ten seconds after their last word. What A says only after that is worked out once more, as of the same frame, with
/// nothing to take in. Red with a late word thrown away, and with one waited for for good.
#[test]
fn a_word_that_comes_late_still_counts() {
    let (a, mut b) = a_minute_apart();
    b.not_mine = [cell(5)].into();
    let from_a = |what: &ApartOf| (what.of == A).then(|| (a.holds().expect("known"), a.noted.clone()));
    let mut c = course(B);
    let first = job(&go(&mut c, &b, &[A], (165.0, 166.0), &from_a));
    let r = first.as_of.expect("a small world");
    c.did(first.id, Did::Worked, at(166.0));
    let dos = alone(&mut c, &b, &[A], (166.0, 175.75));
    assert!(dos.iter().all(|d| matches!(d, Do::Say { .. })), "{dos:?}");
    let put = job_to_put_in(&alone(&mut c, &b, &[A], (176.0, 177.0)));
    c.did(put.id, Did::Swapped, at(178.0));
    let mut now = pc(2, &[], 180.0);
    now.not_mine = b.not_mine.clone();
    assert_eq!(alone(&mut c, &now, &[A], (178.0, 190.0)), []);
    assert!(c.is_needed(at(190.0)) && c.edits_needed_from(at(190.0)).is_none(), "no edit was in it");
    c.heard(A, r, Some(vec![reached(&[5], &[6])]), at(190.0));
    let dos = alone(&mut c, &now, &[A], (190.0, 190.25));
    let late = job(&dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect::<Vec<_>>());
    assert!(late.anew && late.as_of == Some(r) && late.take == Take::default() && late.work.contains_key(&cell(5)));
    c.did(late.id, Did::Worked, at(195.0));
    let dos = alone(&mut c, &now, &[A], (195.0, 195.25));
    assert!(dos.iter().any(|d| matches!(d, Do::PutIn(j) if j.id == late.id)), "nobody is waited for again: {dos:?}");
    c.did(late.id, Did::Swapped, at(196.0));
    assert!(!c.is_needed(at(400.0)));
}

/// Whoever keeps naming another place each time makes nobody begin anew over and over: after the third time all is worked out at once.
#[test]
fn after_three_rounds_all_of_it_is_worked_out() {
    let (mut a, mut b) = a_minute_apart();
    let places: Vec<i128> = (10..20).collect();
    for (pc, by, from) in [(&mut a, 1, 103.0), (&mut b, 2, 104.0)] {
        let more = places.iter().map(|x| was_in(*x, s(from), by));
        pc.noted = all_of(more.chain([pc.noted.clone()]));
    }
    b.not_mine = places.iter().map(|x| cell(*x)).collect();
    let from_a = |what: &ApartOf| (what.of == A).then(|| (a.holds().expect("known"), a.noted.clone()));
    let mut c = course(B);
    let mut now = job(&go(&mut c, &b, &[A], (165.0, 166.0), &from_a));
    let r = now.as_of.expect("a small world");
    let mut sizes = vec![now.work.len()];
    for (i, x) in places.iter().take(3).enumerate() {
        let t = 166.0 + i as f64;
        c.did(now.id, Did::Worked, at(t));
        c.heard(A, r, Some(vec![reached(&[*x], &[2])]), at(t));
        let dos = alone(&mut c, &b, &[A], (t, t + 0.25));
        now = job(&dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect::<Vec<_>>());
        sizes.push(now.work.len());
    }
    assert_eq!(sizes, [1, 2, 3, 11]);
}
