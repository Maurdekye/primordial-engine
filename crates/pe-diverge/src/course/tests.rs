//! Players with an action every second, a log that knows all of it, and notes made by hand.

use pe_seams::acting::ActAt;
use pe_seams::agree::ChainHead;
use pe_seams::holding::HeldRun;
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
    /// Whose return never got in, so that they ended it themselves.
    out: BTreeSet<MemberKey>,
    /// Whose leaving is held back.
    has_left: BTreeSet<MemberKey>,
    present: Frame,
    settled: Frame,
    noted: Noted,
    /// It can't say what it noted.
    cant_say: bool,
    /// From there on something is stepped again.
    sure: Option<Frame>,
    /// Nobody was apart from it before that.
    shared: Frame,
    /// Others work these out.
    not_mine: BTreeSet<CellKey>,
    /// Somebody was given these as a guess.
    guessed: BTreeSet<CellKey>,
    /// It has no state of these from when it parted.
    came_later: BTreeSet<CellKey>,
    /// It can't say of any.
    cant_begin: bool,
    /// Who was in the cell of somebody else's number until when, and only then in their own.
    was_in: BTreeMap<MemberKey, (i128, Frame)>,
    /// It hasn't got these.
    hasnt: BTreeSet<CellKey>,
    /// An old copy of these stands here.
    copies: BTreeSet<CellKey>,
    /// Nothing lies in these here.
    empty: BTreeSet<CellKey>,
    /// Whose actions are all in, until a statement of theirs fits.
    joined: BTreeMap<MemberKey, Frame>,
    /// Up to where all is here that those did who are heard.
    heard: Frame,
    agreed: BTreeMap<Whose, (Answer, Frame)>,
    /// Who had which cell last, and when.
    had: BTreeMap<(MemberKey, CellKey), Frame>,
    /// Who has had which cell since when.
    came: BTreeMap<(MemberKey, CellKey), Frame>,
    left: BTreeMap<MemberKey, Frame>,
    /// Who went over to another world, and from when on they are in it.
    went_over: BTreeMap<MemberKey, Frame>,
    /// Who still lacks whose part.
    lack: Vec<(MemberKey, MemberKey)>,
    /// How many of B's at the end were for others only.
    passed: u64,
    /// Of what was done before that nothing says any more when it was.
    unread: Option<Frame>,
    /// Somebody is still asked for what is lacking.
    asks: bool,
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
        out: BTreeSet::new(),
        has_left: BTreeSet::new(),
        present: s(present),
        settled: s(present - 1.0),
        noted: Noted::default(),
        cant_say: false,
        sure: None,
        shared: Frame(0),
        not_mine: BTreeSet::new(),
        guessed: BTreeSet::new(),
        came_later: BTreeSet::new(),
        cant_begin: false,
        was_in: BTreeMap::new(),
        hasnt: BTreeSet::new(),
        copies: BTreeSet::new(),
        empty: BTreeSet::new(),
        joined: BTreeMap::new(),
        heard: s(present),
        agreed: BTreeMap::new(),
        had: BTreeMap::new(),
        came: BTreeMap::new(),
        left: BTreeMap::new(),
        went_over: BTreeMap::new(),
        lack: Vec::new(),
        passed: 0,
        unread: None,
        asks: false,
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
            for seq in &held {
                match out.but.last_mut() {
                    Some(run) if run.chain == *c && run.to + 1 == *seq => run.to = *seq,
                    _ => out.but.push(HeldRun { chain: *c, from: *seq, to: *seq, stamp: acts[*seq as usize - 1] }),
                }
            }
            let Some(last) = (1..=self.count(c)).rev().find(|q| below(q) && !held.contains(q)) else { continue };
            out.heads.push(ChainHead { chain: *c, author: *who, seq: last, entry: EntryRef(Hash([9; 32])) });
            out.passed.extend((self.passed > 0 && *who == B).then_some((*c, last + self.passed)));
        }
        out
    }

    /// What of a chain is still in memory, up to `to`: what is held back, the last one, and what is no older than 70 s. And the last place that isn't.
    fn in_memory(&self, c: &ChainId, to: u64) -> (Vec<(u64, Frame)>, u64) {
        let (acts, held) = (&self.chains[c].1, self.held(c, &self.away));
        let kept =
            |(seq, f): &(u64, Frame)| held.contains(seq) || *seq == self.count(c) || f.0 + 70 * HZ >= self.present.0;
        let (kept, gone): (Vec<_>, Vec<_>) = (1..=self.count(c)).zip(acts.iter().copied()).partition(kept);
        (kept.into_iter().filter(|(seq, _)| *seq <= to).collect(), gone.last().map_or(0, |(seq, _)| *seq))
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
                out: self.out.contains(&who),
                left: self.has_left.contains(&who),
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
            out: false,
            left: false,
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
        if self.unread.is_some_and(|from| below > Frame(0) && below < from) {
            return None;
        }
        let (here, floor) = (to <= self.count(c)).then(|| self.in_memory(c, to))?;
        let last = here.iter().rfind(|(_, f)| *f < below).map(|(seq, _)| *seq);
        last.or_else(|| Some(here.first().map_or(to, |(seq, _)| seq - 1).min(floor).min(to)))
    }

    fn stamp_from(&self, c: &ChainId, seq: u64) -> Option<Frame> {
        self.in_memory(c, u64::MAX).0.into_iter().find(|(s, _)| *s >= seq).map(|(_, f)| f)
    }
}

impl Here for Pc {
    fn log(&self) -> &dyn HoldsBack {
        self
    }

    fn lack_a_part(&self) -> &[(MemberKey, MemberKey)] {
        &self.lack
    }

    fn present(&self) -> Frame {
        self.present
    }

    fn sure_to(&self) -> Frame {
        self.sure.unwrap_or(self.present)
    }

    fn settled(&self) -> Frame {
        self.settled
    }

    fn shared_to(&self) -> Frame {
        self.shared
    }

    fn still_asks(&self, author: &MemberKey, chain: &ChainId) -> bool {
        self.asks && *chain == self::chain(*author, 0)
    }

    fn noted(&self, _: Frame) -> Option<Noted> {
        (!self.cant_say).then(|| self.noted.clone())
    }

    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted {
        // Everybody is in the cell of their number.
        let own = |from: Frame| was_in(i128::from(whose.who.0[0]), from, whose.who.0[0]);
        match self.was_in.get(&whose.who) {
            Some((x, until)) if from < *until => all_of([was_in(*x, from, whose.who.0[0]), own(*until)]),
            _ => own(from),
        }
    }

    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, _: bool) -> Option<BTreeSet<CellKey>> {
        (!self.cant_begin).then(|| cells.keys().filter(|c| !self.came_later.contains(*c)).copied().collect())
    }

    fn has(&self, c: &CellKey) -> bool {
        !self.hasnt.contains(c)
    }

    fn is_awaited(&self, c: &CellKey) -> bool {
        !self.has(c) || self.copies.contains(c)
    }

    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, _: Frame) -> BTreeSet<CellKey> {
        cells.intersection(&self.empty).copied().collect()
    }

    fn had(&self, who: &MemberKey, cell: &CellKey, _: Frame) -> Option<Frame> {
        self.had.get(&(*who, *cell)).copied()
    }

    fn came_to(&self, who: &MemberKey, cells: &BTreeSet<CellKey>, _: Frame) -> BTreeMap<CellKey, Frame> {
        cells.iter().filter_map(|c| Some((*c, *self.came.get(&(*who, *c))?))).collect()
    }

    fn known_before(&self, _: Frame) -> KnownBefore {
        let had = self.had.iter().map(|((who, c), f)| ((*who, Frame(c.c[0] as u64)), *f));
        KnownBefore { gaps: had.collect(), ..KnownBefore::default() }
    }

    fn left(&self, who: &MemberKey) -> Option<Frame> {
        self.left.get(who).copied()
    }

    fn went_over(&self, who: &MemberKey) -> Option<Frame> {
        self.went_over.get(who).copied()
    }

    fn steps_before(&self) -> u64 {
        1_000_000
    }

    fn gave_as_guess(&self, c: &CellKey) -> bool {
        self.guessed.contains(c)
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

/// More places than `pc` takes on ([`FEW`]) in which both did something, none of them up to `pc`: so it leaves all that aren't up to it to the other one.
fn leaves_many(pc: &mut Pc, by: u8, other: &mut Pc) {
    for x in (200..).take(FEW + 1) {
        pc.noted.with(was_in(x, s(103.0), by));
        other.noted.with(was_in(x, s(104.0), 3 - by));
        pc.not_mine.insert(cell(x));
    }
}

fn course(me: MemberKey) -> Course {
    Course::new(Config { me, hz: HZ as f64, strip: 1.0 })
}

type Answers<'a> = dyn Fn(&ApartOf) -> Option<(Holds, Noted)> + 'a;

/// What somebody answers. Unless it says how far its notes reach, that is as far as this machine has come.
fn reaching(got: Option<(Holds, Noted)>, here: &Pc) -> Option<(Holds, Noted)> {
    got.map(|(holds, n)| {
        let reaches = if n.reaches == Frame(0) { here.present } else { n.reaches };
        (holds, Noted { reaches, ..n })
    })
}

/// One tick. A copy plans the same on a thread of its own, with one question answered in each tick: it has to come to the same (@engine-architect).
fn ticks(c: &mut Course, now: HostTime, with: &[MemberKey], here: &Pc) -> Vec<Do> {
    let mut beside = c.clone();
    beside.beside = Some((|plan| drop(std::thread::spawn(plan)), Duration::ZERO));
    let out = c.tick(now, with, here);
    let mut slow = beside.tick(now, with, here);
    let since = std::time::Instant::now();
    while beside.away.is_away() {
        assert!(since.elapsed() < Duration::from_secs(60), "it never came");
        slow.extend(beside.tick(now, with, here));
    }
    let plans = |all: &[Do]| -> Vec<String> {
        all.iter().filter(|d| !matches!(d, Do::Say { .. } | Do::Stays { .. })).map(|d| format!("{d:?}")).collect()
    };
    assert_eq!(plans(&slow), plans(&out), "planned beside, one answer in each tick");
    assert_eq!(format!("{:?}", beside.phase), format!("{:?}", c.phase));
    beside.said.retain(|l| !l.starts_with(PLANNED_BESIDE));
    assert_eq!((&beside.said, beside.counts), (&c.said, c.counts));
    assert_eq!(format!("{:?}", beside.over), format!("{:?}", c.over));
    out
}

/// Ticks from `from` to `to`, in seconds, four times in each, with whatever is asked answered at once. What there was to do but asking.
fn go(c: &mut Course, here: &Pc, with: &[MemberKey], (from, to): (f64, f64), answers: &Answers<'_>) -> Vec<Do> {
    let mut out = Vec::new();
    for n in 0..((to - from) * 4.0) as u32 {
        let now = at(from + f64::from(n) / 4.0);
        for d in ticks(c, now, with, here) {
            match d {
                Do::Ask { to, what } => c.noted(to, &what, reaching(answers(&what), here), false, now),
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

/// (842) C, who was never away from A, says that B's part isn't in yet. Then A keeps its states from before the return, and what B noted with them: if C drops out now, that is where the two begin (@chunks-reviewer). Not for what B or A itself
/// says of it, as they are the ones it is about. Red with only those counted who are away, and with the notes left out.
#[test]
fn what_was_before_a_return_stays_while_somebody_else_lacks_it() {
    let (a, b) = a_minute_apart();
    for (lack, keep) in [(vec![], false), (vec![(C, B)], true), (vec![(B, A), (A, B)], false)] {
        let here = Pc { lack, ..a.clone() };
        let j = job(&go(&mut course(A), &here, &[A, B], (0.0, 2.0), &|_| b.gives()));
        let nothing = format!("{:?}", j.noted.0) == format!("{:?}", Noted::default());
        assert_eq!((j.keep, nothing), (keep, !keep));
    }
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

/// (@chunks-reviewer) Each of the two threw something into cell 7, where nobody was. It's worked out from the first frame on at which
/// something came in, by whoever it is up to, and whoever only has it fetches it; and everybody counts it among the disputed ones. Red
/// with it left as it is on each side.
#[test]
fn a_place_into_which_both_threw_something_is_worked_out() {
    let threw = |from: f64, by: u8| {
        let hash = Hash([by; 32]);
        let mut n = Noted { happened: vec![(cell(7), s(from), hash)], ..Noted::default() };
        n.now.insert(cell(7), hash);
        n
    };
    let (mut a, mut b) = a_minute_apart();
    a.noted.with(threw(110.0, 1));
    b.noted.with(threw(105.0, 2));
    b.not_mine.insert(cell(7));
    leaves_many(&mut b, 2, &mut a);
    let of = (s(105.0), Base::Common);
    for (me, here, there) in [(A, &a, &b), (B, &b, &a)] {
        let j = job(&go(&mut course(me), here, &[A, B], (0.0, 2.0), &|_| there.gives()));
        assert_eq!(j.disputed.get(&cell(7)), Some(&of), "{me:?}");
        assert_eq!(
            (j.work.get(&cell(7)), j.fetch.contains(&cell(7))),
            if me == A { (Some(&of), false) } else { (None, true) }
        );
    }
}

/// (Case 45, @provenance-eng, @engine-architect) Both did something in three places, and here nobody is in one of them, so it is left to B. It is one against two, and A works it out as well, from the start: something of the others goes there nearly
/// always, and then all was stepped once more for it. One that A never had stays with B. Red without that: then it's fetched.
#[test]
fn the_few_places_that_are_left_to_others_are_worked_out_from_the_start() {
    let (mut a, mut b) = a_minute_apart();
    a.noted = all_of([a.noted, was_in(7, s(103.0), 1), was_in(8, s(103.0), 1)]);
    b.noted = all_of([b.noted, was_in(7, s(104.0), 2), was_in(8, s(104.0), 2)]);
    let of = |a: &Pc| {
        let j = job(&go(&mut course(A), a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        [5, 7, 8].map(|x| (j.work.contains_key(&cell(x)), j.fetch.contains(&cell(x))))
    };
    let works = (true, false);
    a.not_mine = [cell(8)].into();
    assert_eq!(of(&a), [works; 3]);
    assert_eq!(of(&Pc { hasnt: [cell(8)].into(), ..a.clone() }), [works, works, (false, false)]);
}

/// (`l45-1061b`, `l46-1061i`; @diverge-eng, @engine-architect) A works out one place, and 256 others are left to B. Something of A's goes into two of those. A has them from the start, so one small world is enough. With 257 they
/// stay with B, and only what something went to comes to them, in a second one: the quarrel of somebody far away doesn't make A's return large. Red with them taken only if they are fewer than A's own.
#[test]
fn up_to_256_places_are_worked_out_in_one_go_and_more_are_left_to_others() {
    let of = |left: i128| {
        let (mut a, mut b) = a_minute_apart();
        let theirs = 101..=100 + left;
        let were = |n: Noted, by: u8| {
            all_of([n].into_iter().chain(theirs.clone().map(|x| was_in(x, s(103.0 + f64::from(by)), by))))
        };
        (a.noted, b.noted) = (were(a.noted.clone(), 1), were(b.noted.clone(), 2));
        a.not_mine = theirs.map(cell).collect();
        let mut c = course(A);
        let first = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        c.went(first.id, vec![[cell(5), cell(101), cell(102)].into()]);
        c.did(first.id, Did::Worked, at(2.0));
        let then = alone(&mut c, &a, &[B], (2.0, 2.5));
        let again = then.iter().find_map(|d| if let Do::Work(j) = d { Some(j.work.len()) } else { None });
        let said = c
            .take_lines()
            .iter()
            .filter(|l| l.contains("worked out once more: something of its own went there. 2 places more"))
            .count();
        (first.work.len(), again, said)
    };
    assert_eq!(of(256), (257, None, 0));
    assert_eq!(of(257), (1, Some(3), 1));
}

/// (@engine-architect) The same where neither ever had that place. There is nobody to give it, so each of the two works out what went there,
/// also the one to whom it isn't up. If only one of them threw something in, only the other one can have the place, and whoever threw
/// it leaves it to them. Red with only those working it out who have the place.
#[test]
fn a_place_that_neither_has_is_worked_out_by_both() {
    let threw = |from: f64, by: u8| {
        let hash = Hash([by; 32]);
        let mut n = Noted { happened: vec![(cell(7), s(from), hash)], lacks: [cell(7)].into(), ..Noted::default() };
        n.now.insert(cell(7), hash);
        n
    };
    for (both, base) in [(true, [Base::Nobody; 2]), (false, [Side::B, Side::A].map(Base::Real))] {
        let (mut a, mut b) = a_minute_apart();
        a.noted.with(threw(105.0, 1));
        if both {
            b.noted.with(threw(110.0, 2));
        }
        [&mut a, &mut b].into_iter().for_each(|pc| {
            pc.not_mine.insert(cell(7));
            pc.hasnt.insert(cell(7));
        });
        for (me, here, there, base) in [(A, &a, &b, base[0]), (B, &b, &a, base[1])] {
            let j = job(&go(&mut course(me), here, &[A, B], (0.0, 2.0), &|_| there.gives()));
            let of = (s(105.0), base);
            assert_eq!(j.disputed.get(&cell(7)), Some(&of), "{me:?}, {both}");
            assert_eq!(j.work.get(&cell(7)), both.then_some(&of), "{me:?}, {both}");
            assert!(!j.fetch.contains(&cell(7)), "{me:?}, {both}: nobody could give it");
        }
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

/// (Case 44) While a return is worked out, the one who is to be joined goes over to another world. It is planned anew at once, by what they say from then on, and doesn't count as a try. One that is worked
/// out once more for a late word rests as ever. Red with half a minute's rest for the first.
#[test]
fn a_return_that_is_out_of_date_is_planned_anew_at_once() {
    let a = Pc { noted: was_in(1, s(100.0), 1), ..pc(2, &[away(B, 100.0, 160.0)], 200.0) };
    let b = Pc { noted: was_in(7, s(120.0), 2), ..pc(2, &[away(A, 100.0, 160.0)], 200.0) };
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    let first = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    c.is_outdated(at(2.0));
    assert!(c.job().is_none());
    let dos = go(&mut c, &a, &[A, B], (2.0, 4.0), &given);
    let second = job(&dos);
    assert!(second.id != first.id && !second.gave_up, "{dos:?}");
    assert!(c.tries.is_empty(), "{:?}", c.tries);
}

/// (@chunks-reviewer) While A gathers what everybody noted, B has said theirs already and C hasn't. Then B goes over to another world. They are asked anew, and what they say then counts; not if their part goes
/// on past the frame up to which all is compared. Red without it: it is planned by what B noted in the world they left.
#[test]
fn whoever_goes_over_while_it_is_gathered_is_asked_anew() {
    let a = Pc { noted: was_in(1, s(100.0), 1), ..pc(3, &[away(B, 100.0, 160.0)], 200.0) };
    for (last, anew) in [(s(150.0), true), (s(200.0), false)] {
        let mut c = course(A);
        let mut asked = Vec::new();
        let mut gather = |c: &mut Course, t: f64| {
            for d in c.tick(at(t), &[A, B, C], &a) {
                let Do::Ask { to, what } = d else { continue };
                asked.push(to);
                if to == B {
                    c.noted(to, &what, pc(3, &[away(A, 100.0, 160.0)], 200.0).gives(), false, at(t));
                }
            }
        };
        gather(&mut c, 0.0);
        c.has_gone_over(&B, last, at(1.0));
        gather(&mut c, 1.0);
        let again = if anew { vec![B, C, B] } else { vec![B, C] };
        assert_eq!(asked, again, "{last:?}");
    }
}

/// B was away, and C too, each on their own. One after the other is joined with A, and what the second one did stays held back until it
/// is its turn, though it is heard as well. Whoever parted from A first is the first (case 44). Red if whoever is heard goes in with the first, and if it goes by their keys alone.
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
    assert_eq!((j.as_of, j.theirs, j.keep), (Some(s(160.0)), vec![now_of(C)], true));
    assert_eq!(j.take.whole, [C]);
    assert_eq!((taken(&a, &j.take, B, (0.0, 200.0)), taken(&a, &j.take, C, (90.0, 160.0))), (0, 70));
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B, C], (2.0, 3.0), &given));
    a.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(3.0));
    let j = job(&go(&mut c, &a, &[A, B, C], (3.0, 4.0), &given));
    // C is named once more, until a statement of theirs fits, though all of theirs is in.
    assert_eq!((j.take.whole.clone(), j.theirs, j.keep), (vec![B, C], vec![now_of(B)], false));
    assert_eq!((taken(&a, &j.take, B, (100.0, 160.0)), taken(&a, &j.take, C, (0.0, 200.0))), (60, 0));
}

/// (Case 45, `l45-1026d`) B and C come back to A. B is heard a quarter of a second before C, so all goes up to that earlier frame, and what C did in between goes in as well: after one return nothing is held back.
#[test]
fn whoever_is_heard_a_moment_later_goes_in_with_the_first() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.25)], 175.0);
    a.noted = was_in(1, s(100.0), 1);
    let mut b = pc(3, &[away(A, 100.0, 160.0)], 175.0);
    b.noted = was_in(5, s(100.0), 2);
    let mut other = b.clone();
    other.noted = was_in(6, s(100.0), 3);
    let given = |what: &ApartOf| if what.of == B { b.gives() } else { other.gives() };
    assert!(a.held(&chain(C, 0), &a.away).len() > b.held(&chain(A, 0), &b.away).len(), "nothing is from in between");
    let j = job(&go(&mut course(A), &a, &[A, B, C], (0.0, 2.0), &given));
    assert_eq!((j.as_of, j.take.whole.clone(), j.keep), (Some(s(160.0)), vec![B, C], false));
    a.take_in(&j.take.whole, &j.take.runs, j.as_of);
    assert!(a.held_back().iter().all(|h| h.count == 0), "{:?}", a.held_back());
}

/// (Case 45, @engine-architect) Something of C's is held back here, though no side has anything that this one lacks, so there is nothing to plan. If it is recent it goes in as late actions, and C is one with
/// this player. If it is older it is looked at again after half a minute, and again after that, and none of it counts as a try. The log says what is held back in both. Red with it left at that: nobody ever looks again.
#[test]
fn what_is_held_back_without_anything_to_plan_isnt_left_there() {
    for (present, goes_in) in [(165.0, true), (200.0, false)] {
        let mut a = pc(3, &[away(C, 159.0, 160.0)], present);
        a.noted = was_in(1, s(100.0), 1);
        let mut other = pc(3, &[], present);
        other.noted = was_in(5, s(100.0), 3);
        let held = a.held(&chain(C, 0), &a.away);
        let [seq] = held[..] else { panic!("one: {held:?}") };
        let first = a.held_back()[0].first.expect("held back");
        let given = |_: &ApartOf| {
            let (mut holds, noted) = other.gives().expect("known");
            holds.but.push(HeldRun { chain: chain(C, 0), from: seq, to: seq, stamp: first });
            Some((holds, noted))
        };
        let mut c = course(A);
        let dos = go(&mut c, &a, &[A, B, C], (0.0, 5.0), &given);
        let says = |c: &mut Course| {
            let of = |l: &String| l.contains("finds nothing to put in") && l.contains("1 actions held back");
            c.take_lines().iter().filter(|l| of(l)).count()
        };
        assert_eq!(says(&mut c), 1, "{present}");
        if goes_in {
            let j = job_to_put_in(&dos);
            assert_eq!((j.as_of, j.apart, j.take.whole.clone()), (None, first, vec![C]));
            a.take_in(&j.take.whole, &j.take.runs, None);
            c.did(j.id, Did::Swapped, at(5.0));
            assert_eq!(go(&mut c, &a, &[A, B, C], (5.0, 60.0), &given), []);
            assert!(c.tries.is_empty(), "{:?}", c.tries);
        } else {
            assert_eq!(dos, []);
            assert_eq!(go(&mut c, &a, &[A, B, C], (5.0, 70.0), &given), []);
            assert_eq!(says(&mut c), 2, "it is looked at again and again");
        }
        assert!(c.tries.is_empty(), "{:?}", c.tries);
    }
}

/// (@light-bounce) The same with D, while an old game of C's waits for an admin's word that B has in its world. D's goes in all the same, and C's goes on waiting. But not if D has it in its world as well. Red with
/// nothing put in as long as anybody is asked.
#[test]
fn what_is_held_back_without_anything_to_plan_goes_in_while_somebody_else_waits_for_a_word() {
    for d_has_it in [false, true] {
        let mut a = pc(4, &[away(C, 100.0, 300.0), away(D, 395.0, 396.0)], 400.0).comes_anew(C, 200.0, 300.0);
        a.noted = was_in(1, s(100.0), 1);
        let all = pc(4, &[], 400.0).comes_anew(C, 200.0, 300.0);
        let without = pc(4, &[away(C, 100.0, 300.0)], 400.0).comes_anew(C, 200.0, 300.0);
        let [seq] = a.held(&chain(D, 0), &a.away)[..] else { panic!("one") };
        let first = a.held_back().iter().find(|h| h.who == D).and_then(|h| h.first).expect("held back");
        let given = |what: &ApartOf| {
            let has = what.of == B || what.of == D && d_has_it;
            let mut holds = if has { &all } else { &without }.holds().expect("known");
            if what.old.is_some() {
                (holds.stopped, holds.until) = (true, Some(s(200.0)));
            }
            holds.but.push(HeldRun { chain: chain(D, 0), from: seq, to: seq, stamp: first });
            Some((holds, was_in(5, s(100.0), 2)))
        };
        let mut c = course(A);
        let dos = go(&mut c, &a, &[A, B, C, D], (0.0, 3.0), &given);
        assert_eq!(c.asking().len(), 1, "nothing waits for a word: it tests nothing");
        if d_has_it {
            assert_eq!(dos, []);
            continue;
        }
        let j = job_to_put_in(&dos);
        assert_eq!((j.as_of, j.apart, j.take.whole, j.take.runs), (None, first, vec![D], vec![]));
    }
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

/// (Case 44, @provenance-eng) A was away from B and C, who are far from each other. So B can't name what C did in the last two seconds, as it didn't concern B, and no later action of C's has said so yet. The two
/// are one side all the same, on A's machine and on C's, and all of it goes in at once. Red without it: A is joined with B alone, and what C did last stays held back until a second return. Not if B holds those
/// back, nor if they are from longer ago, nor if A did something in the moment before the two stopped hearing each other: that isn't in B's world.
#[test]
fn whoever_only_lacks_what_somebody_did_last_is_of_their_side() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut author = pc(3, &[away(A, 100.0, 160.0)], 165.0);
    author.noted = was_in(5, s(100.0), 3);
    let far = |lacks: u64, holds_them_back: bool| {
        let (mut holds, noted) = author.gives().expect("known");
        let head = holds.heads.iter_mut().find(|h| h.author == C).expect("it did something");
        let (chain, last) = (head.chain, head.seq);
        head.seq -= lacks;
        if holds_them_back {
            let from = last - lacks + 1;
            holds.but.push(HeldRun { chain, from, to: last, stamp: author.chains[&chain].1[from as usize - 1] });
        }
        Some((holds, noted))
    };
    let sorted = |mut of: Vec<Whose>| {
        of.sort_unstable();
        of
    };
    for (lacks, held, one) in [(2, false, true), (2, true, false), (5, false, false)] {
        let what = format!("{lacks} are lacking, held back {held}");
        let of_a = |what: &ApartOf| if what.of == C { author.gives() } else { far(lacks, held) };
        let j = job(&go(&mut course(A), &a, &[A, B, C], (0.0, 2.0), &of_a));
        let (theirs, whole) = if one { (vec![now_of(B), now_of(C)], vec![B, C]) } else { (vec![now_of(B)], vec![B]) };
        assert_eq!((sorted(j.theirs), j.take.whole, j.keep), (theirs, whole, !one), "{what}");
        let of_c = |what: &ApartOf| if what.of == A { a.gives() } else { far(lacks, held) };
        let j = job(&go(&mut course(C), &author, &[A, B, C], (0.0, 2.0), &of_c));
        let ours = if one { vec![now_of(B), now_of(C)] } else { vec![now_of(C)] };
        assert_eq!((sorted(j.ours), j.theirs), (ours, vec![now_of(A)]), "{what}");
    }
    // Apart for two seconds only, and what A did in them never got to B.
    let short = pc(2, &[away(B, 158.0, 160.0)], 165.0);
    let mut holds = pc(2, &[away(A, 158.0, 160.0)], 165.0).holds().expect("known");
    holds.but.clear();
    let j = job(&go(&mut course(A), &short, &[A, B], (0.0, 2.0), &|_| Some((holds.clone(), Noted::default()))));
    assert_eq!((j.ours, j.theirs), (vec![now_of(A)], vec![now_of(B)]));
}

/// (@provenance-eng, case 4 in 727) B and C are far from each other, and neither was sent what the other one did in the last twenty seconds, or since A was gone: it was for others only, as each of them says. Then
/// they are one side, however long that was, and A joins them both at once. Red without that word: A takes them for two sides and joins one, and the other one brings a second return from states of before the
/// first, in which what A had deleted was still there. If they don't say it, or one of them holds it back, they are two sides.
#[test]
fn whoever_was_not_meant_by_what_somebody_did_last_is_of_their_side() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut one = pc(3, &[away(A, 100.0, 160.0)], 165.0);
    one.noted = was_in(5, s(100.0), 3);
    // What somebody gives who lacks the last ones of `of`.
    let lacks = |of: MemberKey, lacks: u64, says_it: bool, holds_them_back: bool| {
        let (mut holds, noted) = one.gives().expect("known");
        let head = holds.heads.iter_mut().find(|h| h.author == of).expect("it did something");
        let (chain, last) = (head.chain, head.seq);
        head.seq -= lacks;
        if says_it {
            // Its author has gone on since, and not all of that is here yet.
            holds.passed.push((chain, last + 40));
        }
        if holds_them_back {
            let from = last - lacks + 1;
            holds.but.push(HeldRun { chain, from, to: last, stamp: one.chains[&chain].1[from as usize - 1] });
        }
        Some((holds, noted))
    };
    for (by_b, by_c, says_it, held, is_one) in [
        (20, 20, true, false, true),
        (62, 5, true, false, true),
        (62, 62, true, false, true),
        (20, 20, false, false, false),
        (20, 20, true, true, false),
    ] {
        let what = format!("B lacks {by_b}, C lacks {by_c}, says it {says_it}, held back {held}");
        let given =
            |what: &ApartOf| if what.of == B { lacks(C, by_b, says_it, false) } else { lacks(B, by_c, says_it, held) };
        let j = job(&go(&mut course(A), &a, &[A, B, C], (0.0, 2.0), &given));
        // With all that B says it has, all of C's goes in too.
        assert_eq!((j.theirs.len(), j.keep), (if is_one { 2 } else { 1 }, !says_it), "{what}");
        if says_it {
            assert_eq!(j.take.whole, [B, C], "{what}");
            for who in [B, C] {
                assert_eq!(taken(&a, &j.take, who, (100.0, 160.0)), 60, "{what}: all that they did");
            }
        }
    }
}

/// (Case 44 in 718, `l44-718a`) The same with B and C each lacking what the other one did in the last two seconds: they are one side, and all that either did goes in at once, with nobody kept waiting for a second
/// return. Red without it: A is joined with one of them alone. Not if one of them holds back what it lacks, nor if it is from longer ago.
#[test]
fn two_who_each_lack_what_the_other_did_last_are_one_side() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut one = pc(3, &[away(A, 100.0, 160.0)], 165.0);
    one.noted = was_in(5, s(100.0), 3);
    // What somebody gives who lacks the last ones of `of`.
    let lacks = |of: MemberKey, lacks: u64, holds_them_back: bool| {
        let (mut holds, noted) = one.gives().expect("known");
        let head = holds.heads.iter_mut().find(|h| h.author == of).expect("it did something");
        let (chain, last) = (head.chain, head.seq);
        head.seq -= lacks;
        if holds_them_back {
            let from = last - lacks + 1;
            holds.but.push(HeldRun { chain, from, to: last, stamp: one.chains[&chain].1[from as usize - 1] });
        }
        Some((holds, noted))
    };
    for (by_b, by_c, held, is_one) in
        [(2, 2, false, true), (1, 2, false, true), (2, 2, true, false), (2, 5, false, false), (5, 2, false, false)]
    {
        let what = format!("B lacks {by_b}, C lacks {by_c}, held back {held}");
        let given = |what: &ApartOf| if what.of == B { lacks(C, by_b, false) } else { lacks(B, by_c, held) };
        let j = job(&go(&mut course(A), &a, &[A, B, C], (0.0, 2.0), &given));
        assert_eq!((j.theirs.len(), j.keep), if is_one { (2, false) } else { (1, true) }, "{what}");
        if is_one {
            assert_eq!(j.take.whole, [B, C], "{what}");
            // All that they did until the two are heard again, to the last one.
            for who in [B, C] {
                assert_eq!(taken(&a, &j.take, who, (100.0, 160.0)), 60, "{what}");
            }
        }
    }
}

/// (@diverge-eng) The same once B and C have both joined A's world with theirs, and only one of them has said as of which frame: A does it as of that one, whichever of the two it is. Red if only what one of them
/// said is listened to: then A does it as of its own end, and comes to something else than they did.
#[test]
fn of_two_who_are_one_side_either_says_as_of_which_frame_it_was_joined() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut one = pc(3, &[], 165.0);
    one.noted = was_in(5, s(100.0), 3);
    let lacks_the_last = |of: MemberKey| {
        let (mut holds, noted) = one.gives().expect("known");
        assert!(holds.until.is_none() && holds.but.is_empty(), "it is no mixture");
        holds.heads.iter_mut().find(|h| h.author == of).expect("it did something").seq = 159;
        Some((holds, noted))
    };
    let given = |what: &ApartOf| lacks_the_last(if what.of == B { C } else { B });
    for says in [B, C] {
        let mut c = course(A);
        c.heard(says, s(150.0), Some(vec![reached(&[5], &[6])]), at(0.0));
        let j = job(&go(&mut c, &a, &[A, B, C], (0.0, 2.0), &given));
        assert_eq!((j.as_of, j.theirs.len()), (Some(s(150.0)), 2), "{says:?} says it");
    }
}

/// Whoever is heard and says nothing for a minute is waited for no longer: all where they were counts as noted, and as nobody has their places, what they did there is worked out. "Not yet" is asked again, and after the last one
/// it is thirty seconds if the minute is over by then. Red if one who never answers holds it up, and with ten seconds instead of the thirty.
#[test]
fn notes_that_don_t_come_are_waited_for_a_minute() {
    let (a, b) = a_minute_apart();
    // Until when it says "not yet", and when the return goes on without it, in quarters of a second.
    for (said, goes) in [(0, 241), (10, 241), (200, 320)] {
        let mut c = course(A);
        let (mut last, mut dos) = (None, Vec::new());
        for n in 0..340 {
            let now = at(f64::from(n) / 4.0);
            for d in c.tick(now, &[A, B], &a) {
                match d {
                    Do::Ask { to, what } => {
                        if n < said {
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
        assert!((goes - 6..=goes + 2).contains(n), "{said}: {n}");
        assert_eq!((j.as_of, c.counts.blind), (Some(s(160.0)), 1), "up to my own end");
        assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(2)]);
        assert_eq!(j.take.whole, [B]);
        // An answer that comes later changes nothing.
        c.noted(B, &last.expect("it was asked"), b.gives(), false, at(85.0));
        assert_eq!(go(&mut c, &a, &[A, B], (85.0, 93.0), &|_| None), []);
    }
}

/// (Case 45, `l45-946d`, @engine-architect) B is heard, and its answer comes only after twenty seconds: it lay behind much else on the line. B never said "not yet". The return waits for it and goes by it. If B isn't heard
/// any more nobody waits. Red with ten seconds: then all where B was is worked out.
#[test]
fn whoever_is_heard_is_waited_for_though_they_say_nothing() {
    let (a, b) = a_minute_apart();
    let mut c = course(A);
    let (mut asked, mut dos) = (None, Vec::new());
    for n in 0..90 {
        let now = at(f64::from(n) / 4.0);
        if n == 80 {
            let what: &ApartOf = asked.as_ref().expect("it was asked");
            c.noted(B, what, reaching(b.gives(), &a), false, now);
        }
        for d in c.tick(now, &[A, B], &a) {
            match d {
                Do::Ask { what, .. } => asked = Some(what),
                Do::Say { .. } => {}
                d => dos.push((n, d)),
            }
        }
    }
    let [(n, Do::Work(j))] = &dos[..] else { panic!("{dos:?}") };
    assert!((80..=84).contains(n), "{n}");
    assert_eq!((j.as_of, c.counts.blind), (Some(s(158.0)), 0), "up to B's end");
    assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(5)]);

    let mut c = course(A);
    let ticks = |c: &mut Course, from: u32, with: &[MemberKey]| {
        let all = (from..from + 40).flat_map(|n| c.tick(at(f64::from(n) / 4.0), with, &a));
        all.filter(|d| matches!(d, Do::Work(_))).count()
    };
    assert_eq!([ticks(&mut c, 0, &[A, B]), c.sources.len()], [0, 1]);
    ticks(&mut c, 40, &[A]);
    assert!(c.sources.is_empty(), "nothing of B is waited for");
}

/// (Case 4, @provenance-eng) B still steps what it had again when the two hear each other, for two minutes, and says "not yet" each time. It is waited for, and both join as of the
/// same frame: B's end, which is the earlier one. Said for ever, it holds nobody up for longer than five minutes. Red with B taken for silent after ten seconds, or after one minute (@engine-architect): then A joins as of
/// its own end, B as of its own, and the two come to something else.
#[test]
fn whoever_says_not_yet_is_not_taken_for_silent() {
    let (a, b) = a_minute_apart();
    for comes in [true, false] {
        let mut c = course(A);
        let mut dos = Vec::new();
        for n in 0..1_300 {
            let now = at(f64::from(n) / 4.0);
            for d in c.tick(now, &[A, B], &a) {
                match d {
                    Do::Ask { to, what } => {
                        let later = !comes || n < 480;
                        c.noted(to, &what, if later { None } else { reaching(b.gives(), &a) }, later, now);
                    }
                    Do::Say { .. } => {}
                    d => dos.push((n, d)),
                }
            }
            assert_eq!(c.is_gathering(), dos.is_empty(), "{n}: it is being planned until then");
        }
        let [(n, Do::Work(j))] = &dos[..] else { panic!("{dos:?}") };
        if comes {
            assert!((480..=486).contains(n), "{n}");
            assert_eq!((j.as_of, c.counts.blind), (Some(s(158.0)), 0), "up to B's end");
        } else {
            assert!((1_200..=1_204).contains(n), "{n}");
            assert_eq!((j.as_of, c.counts.blind), (Some(s(160.0)), 1), "up to my own end");
        }
    }
}

/// (Case 4, 709 part 3) A asks B, who says "not yet", and then A itself steps something again for 38 seconds. That is no waiting: B is asked again after it and gives its notes, so both join as of B's end. If B says
/// nothing then, what was left of the minute is waited for, and no more. Red if the time goes on meanwhile: at A's first look B is left out, and A joins as of its own end.
#[test]
fn the_time_in_which_this_machine_steps_again_itself_is_no_waiting() {
    let (a, b) = a_minute_apart();
    for comes in [true, false] {
        let mut c = course(A);
        let mut dos = Vec::new();
        for n in 0..460 {
            let now = at(f64::from(n) / 4.0);
            if (8..160).contains(&n) {
                c.stands_still(now);
                continue;
            }
            for d in c.tick(now, &[A, B], &a) {
                match d {
                    Do::Ask { to, what } if n < 8 => c.noted(to, &what, None, true, now),
                    Do::Ask { to, what } if comes => c.noted(to, &what, reaching(b.gives(), &a), false, now),
                    Do::Ask { .. } | Do::Say { .. } => {}
                    d => dos.push((n, d)),
                }
            }
        }
        let [(n, Do::Work(j))] = &dos[..] else { panic!("{dos:?}") };
        if comes {
            assert!((160..=162).contains(n), "{n}");
            assert_eq!((j.as_of, c.counts.blind), (Some(s(158.0)), 0), "up to B's end");
        } else {
            assert!((390..=396).contains(n), "{n}");
            assert_eq!((j.as_of, c.counts.blind), (Some(s(160.0)), 1), "up to my own end");
        }
    }
}

/// Something that was done before the frame up to which the two are compared never gets here, so the return isn't planned. That is said every 30 seconds, with the reason, and no longer once it is
/// planned. Red without a word: then a game waits for good, and nobody knows of it (five minutes apart).
#[test]
fn a_return_that_isn_t_planned_says_why() {
    let (mut a, b) = a_minute_apart();
    let mut c = course(A);
    let heard = std::mem::replace(&mut a.heard, s(120.0));
    assert_eq!(go(&mut c, &a, &[A, B], (0.0, 29.0), &|_| b.gives()), []);
    assert_eq!(c.take_lines(), Vec::<String>::new());
    assert_eq!(go(&mut c, &a, &[A, B], (29.0, 95.0), &|_| b.gives()), []);
    let said = c.take_lines();
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said[0].contains("for 30 s: not everything is here") && said[2].contains("for 90 s"), "{said:?}");
    a.heard = heard;
    job(&go(&mut c, &a, &[A, B], (95.0, 100.0), &|_| b.gives()));
    assert_eq!(go(&mut c, &a, &[A, B], (100.0, 200.0), &|_| b.gives()), []);
    // Once it is planned they say what it goes by, and nothing of waiting.
    let said = c.take_lines();
    let plans = |l: &String| l.starts_with("a return of ") || l.starts_with("notes that this return goes by");
    assert!(said.len() == 2 && said.iter().all(plans), "{said:?}");
}

/// (@chunks-reviewer) A itself steps something again from a second before the frame up to which the two are compared, so its own notes end too early. Nothing is planned until that is over, however long it takes, and
/// nobody counts as silent for it. Something that is stepped again from after that frame on holds nothing up. Red with the plan made by such notes.
#[test]
fn one_s_own_notes_that_end_too_early_are_waited_for() {
    let (mut a, b) = a_minute_apart();
    let mut c = course(A);
    a.sure = Some(s(157.0));
    assert_eq!(go(&mut c, &a, &[A, B], (0.0, 40.0), &|_| b.gives()), []);
    assert!(c.take_lines()[0].contains("steps something from before that again"));
    a.sure = Some(s(159.0));
    let j = job(&go(&mut c, &a, &[A, B], (40.0, 45.0), &|_| b.gives()));
    assert_eq!((j.as_of, c.counts.blind), (Some(s(158.0)), 0));
}

/// (Case 44, l44-757c) B says "not yet" to everything for a hundred seconds, so nothing is planned. That is said every 30 seconds, with who it is and how often they said so; and so it is if the return goes on
/// without them in the end. Red without a word while notes are missing: then nobody could tell what a game had waited for.
#[test]
fn whose_notes_are_waited_for_is_said() {
    let (a, b) = a_minute_apart();
    for comes in [true, false] {
        let mut c = course(A);
        for n in 0..1_300 {
            let now = at(f64::from(n) / 4.0);
            for d in c.tick(now, &[A, B], &a) {
                if let Do::Ask { to, what } = d {
                    let later = !comes || n < 400;
                    c.noted(to, &what, if later { None } else { reaching(b.gives(), &a) }, later, now);
                }
            }
        }
        let said = c.take_lines();
        let waits: Vec<&String> = said.iter().filter(|l| l.contains("it waits for the notes of player ")).collect();
        assert_eq!(waits.len(), if comes { 3 } else { 10 }, "{said:?}");
        assert!(waits[0].contains("for 30 s") && !waits[0].contains(" 0 times"), "{said:?}");
        let without = said.iter().filter(|l| l.contains("goes on without the notes of player ")).count();
        assert_eq!(without, usize::from(!comes), "{said:?}");
    }
}

/// (@chunks-reviewer, @engine-architect) B's PC is slow: its notes end eight seconds before the frame up to which the two are compared, and in those
/// something of its rolls into A's place. It is asked again each second until they reach that far, and then the place is one in which both
/// did something. If it takes too long, B counts as having given none. Red if notes count as whole however early they end.
#[test]
fn notes_that_end_too_early_are_asked_for_again() {
    let (a, mut b) = a_minute_apart();
    let early = Noted { reaches: s(150.0), ..b.noted.clone() };
    b.noted.with(was_in(1, s(155.0), 2));
    for comes in [true, false] {
        let mut c = course(A);
        let asked = Cell::new(0);
        let given = |what: &ApartOf| {
            asked.set(asked.get() + 1);
            // At first B's own end isn't known, and once it is that counts.
            let upto = if asked.get() == 1 { s(160.0) } else { s(158.0) };
            assert_eq!(what.ask, ApartAsk::Noted { upto }, "{}", asked.get());
            let noted = if comes && asked.get() > 3 { b.noted.clone() } else { early.clone() };
            Some((b.holds()?, noted))
        };
        assert_eq!(go(&mut c, &a, &[A, B], (0.0, 2.5), &given), [], "what is missing isn't known yet");
        let j = job(&go(&mut c, &a, &[A, B], (2.5, 70.0), &given));
        if comes {
            assert_eq!((j.as_of, asked.get(), c.counts.blind), (Some(s(158.0)), 4, 0));
            assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(1), &cell(5)]);
        } else {
            assert_eq!((j.as_of, c.counts.blind), (Some(s(160.0)), 1), "up to my own end");
            assert!(asked.get() > 4 && j.work.contains_key(&cell(2)), "all where B was: {j:?}");
        }
    }
}

/// (Case 45, l45-884, @engine-architect, @chunks-reviewer) Whoever is asked for notes is told how far they have to reach, so that somebody who steps again from after that needn't say "not yet": up to the first end of any
/// history that is known so far, this one's or another's. Each question names it anew. Red with only this one's own end named: B says "not yet" for as long as it steps something of the last minutes again.
#[test]
fn a_question_for_notes_names_the_frame_that_they_have_to_reach() {
    let (_, b) = a_minute_apart();
    let mut a = pc(3, &[away(B, 100.0, 160.0)], 165.0);
    a.noted = all_of([was_in(1, s(100.0), 1), was_in(5, s(102.0), 1)]);
    let b = Pc { noted: b.noted, ..pc(3, &[away(A, 100.0, 158.0)], 165.0) };
    let third = pc(3, &[away(B, 100.0, 155.0)], 165.0);
    let mut c = course(A);
    let (mut named, mut dos) = (Vec::new(), Vec::new());
    for n in 0..24 {
        let now = at(f64::from(n) / 4.0);
        for d in c.tick(now, &[A, B, C], &a) {
            match d {
                Do::Ask { to, what } => {
                    let ApartAsk::Noted { upto } = what.ask else { panic!("only notes are asked for: {what:?}") };
                    // B steps again from 157 s on.
                    let there = to == C || upto <= s(157.0);
                    named.extend((to == B).then_some(upto));
                    let of = if to == B { &b } else { &third };
                    c.noted(to, &what, if there { reaching(of.gives(), &a) } else { None }, !there, now);
                }
                Do::Say { .. } => {}
                d => dos.push(d),
            }
        }
    }
    assert_eq!(named, [s(160.0), s(155.0)], "mine at first, and then the third one's");
    assert_eq!((job(&dos).as_of, c.counts.blind), (Some(s(155.0)), 0));
}

/// Two who are about to hear each other again. B is asked as soon as something of theirs comes, and answers before they have noticed anything: up to there it's all
/// they did. The joining is as of a later frame, and what B did until then is here by then. It has to be in it. Red if the first answer stands: then each of the two leaves out
/// the other one's last actions, and the two come to something else (seen in a trace).
#[test]
fn what_was_said_just_before_they_heard_each_other_is_asked_for_again() {
    let (a, b) = a_minute_apart();
    // Both do it, and both take in all there is of the other one.
    for (me, other, here, there) in [(A, B, &a, &b), (B, A, &b, &a)] {
        let before = Pc { noted: there.noted.clone(), ..pc(2, &[away(me, 100.0, None)], 155.0) };
        let mut c = course(me);
        let asked = Cell::new(0);
        let given = |_: &ApartOf| {
            asked.set(asked.get() + 1);
            let (holds, noted) = if asked.get() == 1 { before.gives()? } else { there.gives()? };
            assert_eq!(holds.until.is_none(), asked.get() == 1, "it tests nothing");
            Some((holds, Noted { reaches: if asked.get() == 1 { s(155.0) } else { s(165.0) }, ..noted }))
        };
        let j = job(&go(&mut c, here, &[A, B], (0.0, 4.0), &given));
        assert_eq!((j.as_of, asked.get(), c.counts.blind), (Some(s(158.0)), 2, 0), "{me:?}");
        assert_eq!((j.take.whole.clone(), taken(here, &j.take, other, (100.0, 158.0))), (vec![other], 58), "{me:?}");
    }
}

/// (@chunks-reviewer) B says that its world became a mixture far in the future. Nobody waits for that frame: it's as if B had said nothing of an end. Red without a limit.
#[test]
fn an_end_far_in_the_future_holds_nobody_up() {
    let (a, b) = a_minute_apart();
    let given = |_: &ApartOf| b.gives().map(|(holds, n)| (Holds { until: Some(Frame(u64::MAX - 1)), ..holds }, n));
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    assert_eq!((j.as_of, c.counts.blind), (Some(s(160.0)), 0), "up to my own end");
}

/// (@chunks-reviewer) The same with a third player who never answers. Only once they have been waited for in vain does it turn out that B's notes end
/// too early, and B is asked again all the same. Red with B's minute counted from the start.
#[test]
fn whoever_was_early_is_asked_again_after_somebody_else_s_silence() {
    let (_, b) = a_minute_apart();
    let mut a = pc(3, &[away(B, 100.0, 160.0)], 165.0);
    a.noted = all_of([was_in(1, s(100.0), 1), was_in(5, s(102.0), 1)]);
    let b = Pc { noted: b.noted, ..pc(3, &[away(A, 100.0, 158.0)], 165.0) };
    let mut c = course(A);
    let (mut asked, mut dos) = (0, Vec::new());
    for n in 0..260 {
        let now = at(f64::from(n) / 4.0);
        for d in c.tick(now, &[A, B, C], &a) {
            match d {
                Do::Ask { to, what } if to == B => {
                    asked += 1;
                    let reaches = if asked == 1 { s(150.0) } else { s(165.0) };
                    let got = b.gives().map(|(holds, n)| (holds, Noted { reaches, ..n }));
                    c.noted(to, &what, got, false, now);
                }
                Do::Ask { .. } | Do::Say { .. } => {}
                d => dos.push(d),
            }
        }
    }
    let j = job(&dos);
    assert_eq!((j.as_of, asked, c.counts.blind), (Some(s(158.0)), 2, 1), "only C gave none");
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

/// (divergence.md 4.5s, @provenance-eng) C was apart for 20 s, less than what needs a word, and its return is worked out when C goes, since it never got in. Then it is dropped, and an admin has to agree. Before C is in again
/// nobody can say that by when they came, so its going counts. What is going in already goes on. And whoever finds later that B has it all in their world, since there it was going in, puts it in without a word: else
/// the two would have other worlds for good. Red if a job goes on, if one that is going in ends, and if A waits for a word though B has it.
#[test]
fn a_return_is_dropped_once_they_go_out() {
    let mut a = pc(3, &[away(C, 100.0, 120.0)], 130.0);
    a.noted = was_in(5, s(100.0), 1);
    let theirs = was_in(5, s(100.0), 3);
    let c_holds = pc(3, &[away(A, 100.0, 120.0), away(B, 100.0, 120.0)], 130.0).holds();
    let mut gone = a.clone().comes_anew(C, 128.0, 128.0);
    gone.out.insert(C);
    let of = |here: &Pc, what: &ApartOf| match (what.of, what.old) {
        (C, None) => Some((c_holds.clone()?, theirs.clone())),
        (_, None) => Some((here.holds()?, Noted::default())),
        _ => None,
    };
    let drops = |dos: &[Do], id: u32| dos.iter().any(|d| matches!(d, Do::Drop(n) if *n == id));
    let old = vec![Whose { old: Some(s(128.0)), who: C }];
    // C has been gone for so long already when B has it.
    for (worked, later) in [(false, 0.0), (true, 0.0), (true, 200.0)] {
        let mut c = course(A);
        let j = job(&go(&mut c, &a, &[A, B, C], (0.0, 3.0), &|what: &ApartOf| of(&a, what)));
        assert_eq!(j.theirs, [now_of(C)]);
        if worked {
            c.did(j.id, Did::Worked, at(3.0));
            // B hasn't said anything yet.
            assert_eq!(c.tick(at(3.0), &[A, B, C], &a).iter().filter(|d| matches!(d, Do::PutIn(_))).count(), 0);
        }
        let dos = go(&mut c, &gone, &[A, B], (3.25, 8.0), &|what: &ApartOf| of(&gone, what));
        assert!(drops(&dos, j.id) && dos.len() == 1, "{worked}: {dos:?}");
        assert_eq!(
            c.asking().iter().map(|a| a.theirs.clone()).collect::<Vec<_>>(),
            std::slice::from_ref(&old),
            "{worked}"
        );

        // B had it going in, and says so a moment later, or minutes later on a slow machine.
        let mut gone = gone.clone();
        (gone.present, gone.heard) = (s(130.0 + later), s(130.0 + later));
        let all = (pc(3, &[], 130.0).comes_anew(C, 128.0, 128.0).holds().expect("known"), Noted::default());
        let b_has = |what: &ApartOf| if what.of == B { Some(all.clone()) } else { of(&gone, what) };
        assert_eq!(go(&mut c, &gone, &[A, B], (8.0, 40.0), &|what: &ApartOf| of(&gone, what)), []);
        let dos = go(&mut c, &gone, &[A, B], (40.0, 75.0), &b_has);
        assert_eq!(dos.len(), 1, "{worked}, {later}: {:?}", c.asking());
        assert_eq!(taken(&gone, &job(&dos).take, C, (100.0, 120.0)), 20, "{worked}: {dos:?}");
        assert!(c.asking().is_empty(), "{worked}");
    }

    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B, C], (0.0, 3.0), &|what: &ApartOf| of(&a, what)));
    c.did(j.id, Did::Worked, at(3.0));
    job_to_put_in(&go(&mut c, &a, &[A, B, C], (3.0, 14.0), &|what: &ApartOf| of(&a, what)));
    let dos = go(&mut c, &gone, &[A, B], (14.0, 16.0), &|what: &ApartOf| of(&gone, what));
    assert!(!drops(&dos, j.id), "what is going in goes on: {dos:?}");
}

/// (Case 45, `l45-1285h`) A's return is with B and C, and C goes before it begins to go in. Then it is planned anew with B: what C did goes in without a word as far as B has it in their world, and the rest waits
/// for an admin's word, as at everybody whose return was with C alone. Before, it went in as it was, and what C did last was in A's world and in nobody else's to the end. That C is still linked at that moment
/// changes nothing. If B goes next, that comes to an end too: all of it waits, and nothing is begun any more. Red with a return that is dropped only once all of them are gone.
#[test]
fn a_return_is_planned_anew_once_one_of_them_goes_out() {
    let mut a = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut apart = pc(3, &[away(A, 100.0, 160.0)], 165.0);
    apart.noted = was_in(5, s(100.0), 3);
    let goes = |pc: &Pc, who: MemberKey| {
        let mut pc = pc.clone().comes_anew(who, 160.5, 163.0);
        pc.out.insert(who);
        pc
    };
    let gone = goes(&a, C);
    let both = goes(&gone, B);
    let dropped = |dos: &[Do], id: u32| dos.iter().filter(|d| matches!(d, Do::Drop(n) if *n == id)).count();
    for (lacks, worked, linked) in
        [(0, false, false), (0, true, false), (2, false, false), (2, true, false), (2, true, true)]
    {
        let what = format!("B lacks {lacks} of C's, worked out {worked}, still linked {linked}");
        // B wasn't sent what C did last, and says nothing of it.
        let of = |here: &Pc, asked: &ApartOf| {
            if asked.old.is_some() {
                return None;
            }
            let (mut holds, noted) = if asked.of == A { here.gives()? } else { apart.gives()? };
            if asked.of == B && lacks > 0 {
                let c = chain(C, 0);
                let last = apart.chains[&c].1.iter().filter(|f| **f < s(160.5)).count() as u64;
                holds.heads.iter_mut().find(|h| h.chain == c)?.seq = last - lacks;
            }
            Some((holds, noted))
        };
        let mut c = course(A);
        let first = job(&go(&mut c, &a, &[A, B, C], (0.0, 2.0), &|w: &ApartOf| of(&a, w)));
        assert_eq!((first.theirs.len(), first.take.whole.clone()), (2, vec![B, C]), "{what}");
        if worked {
            // Nobody has said yet where things went.
            c.did(first.id, Did::Worked, at(2.0));
            assert!(!c.tick(at(2.0), &[A, B, C], &a).iter().any(|d| matches!(d, Do::PutIn(_))), "{what}");
        }
        // It has said that it goes, and nothing goes in from that very tick on.
        let with: &[MemberKey] = if linked { &[A, B, C] } else { &[A, B] };
        let dos = go(&mut c, &gone, with, (13.0, 13.25), &|w: &ApartOf| of(&gone, w));
        assert!(dropped(&dos, first.id) == 1 && dos.len() == 1, "{what}: {dos:?}");
        let next = job(&go(&mut c, &gone, &[A, B], (13.25, 16.0), &|w: &ApartOf| of(&gone, w)));
        assert!(!next.theirs.contains(&now_of(C)) && next.theirs.contains(&now_of(B)), "{what}: {:?}", next.theirs);
        assert_eq!(next.take.whole, [B], "{what}");
        assert_eq!(taken(&gone, &next.take, B, (100.0, 160.0)), 60, "{what}");
        // The first of the two that B lacks is held back here.
        let of_c = taken(&gone, &next.take, C, (100.0, 160.0));
        assert_eq!(of_c, if lacks > 0 { 59 } else { 60 }, "{what}");

        // It goes in, and then only what B lacks waits for a word.
        let mut goes_in = c.clone();
        goes_in.did(next.id, Did::Worked, at(16.0));
        let put = job_to_put_in(&go(&mut goes_in, &gone, &[A, B], (16.0, 28.0), &|w: &ApartOf| of(&gone, w)));
        assert_eq!(taken(&gone, &put.take, C, (100.0, 160.0)), of_c, "{what}");
        let mut after = gone.clone();
        after.take_in(&put.take.whole, &put.take.runs, put.as_of);
        // This model takes in all of somebody's or none.
        after.away = if lacks > 0 { vec![away(C, 159.0, 160.0)] } else { vec![] };
        goes_in.did(put.id, Did::Swapped, at(28.0));
        assert_eq!(go(&mut goes_in, &after, &[A, B], (28.0, 60.0), &|w: &ApartOf| of(&after, w)), [], "{what}");
        let asked: Vec<&Whose> = goes_in.asking().iter().flat_map(|a| &a.theirs).collect();
        let old = Whose { old: Some(s(163.0)), who: C };
        assert_eq!(asked, if lacks > 0 { vec![&old] } else { vec![] }, "{what}");

        // Or B goes too.
        let dos = go(&mut c, &both, &[A], (16.0, 60.0), &|w: &ApartOf| of(&both, w));
        assert!(dropped(&dos, next.id) == 1 && dos.len() == 1, "{what}: {dos:?}");
        let asks: BTreeSet<MemberKey> = c.asking().iter().flat_map(|a| &a.theirs).map(|w| w.who).collect();
        assert_eq!(asks, [B, C].into(), "{what}");
    }
}

/// (`goes3_crashes_late_planned`, @world-model) C comes back and crashes. A was too busy to join them while they were there. B did, and says so: then A takes in what C did from there, with nobody asked, whether C is
/// gone or was let in as a newcomer meanwhile, and however long B's return takes to go in after that word, up to ten minutes. Nobody would have the same world as anybody else for good. If B says nothing of the
/// kind, nothing is looked for once more. What an admin has said of it counts as ever, and nothing is taken in twice. An old game waits for a word as ever, whatever B says that its world holds. Red if A looks only once, and if it waits for a word.
#[test]
fn what_somebody_did_who_crashed_goes_in_once_somebody_else_has_joined_them() {
    let mut away_from = pc(3, &[away(C, 100.0, None)], 170.0);
    away_from.chains.get_mut(&chain(C, 0)).expect("C did something").1.retain(|f| *f < s(165.0));
    away_from.noted = was_in(5, s(100.0), 1);
    let mut let_in = pc(3, &[away(C, 100.0, 164.0)], 170.0).comes_anew(C, 165.0, 168.0);
    let_in.noted = was_in(5, s(100.0), 1);
    let old = Whose { old: Some(s(168.0)), who: C };
    for (a, anew) in [(away_from, false), (let_in, true)] {
        let first_look = |w: &ApartOf| (w.of == B && w.old.is_none()).then(|| Some((a.holds()?, Noted::default())))?;
        let mut b = a.clone();
        b.away.clear();
        b.noted = was_in(5, s(100.0), 3);
        let b_has = |w: &ApartOf| (w.of == B && w.old.is_none()).then(|| b.gives())?;
        for (says, later, finds) in [(true, 1.0, true), (true, 300.0, true), (true, 700.0, false), (false, 1.0, false)]
        {
            let what = format!("let in anew {anew}, B says so {says}, in {later} s after that");
            let mut c = course(A);
            assert_eq!(go(&mut c, &a, &[A, B], (0.0, 20.0), &first_look), [], "{what}");
            if says {
                c.heard(B, s(160.0), Some(vec![]), at(20.0));
            }
            assert_eq!(go(&mut c, &a, &[A, B], (20.0, 20.0 + later), &first_look), [], "{what}");
            let dos = go(&mut c, &a, &[A, B], (20.0 + later, 60.0 + later), &b_has);
            if finds {
                assert_eq!(taken(&a, &job(&dos).take, C, (100.0, 164.0)), 64, "{what}: {dos:?}");
            } else {
                assert_eq!(dos, [], "{what}");
            }
            let asked = c.asking().iter().flat_map(|a| &a.theirs).any(|w| *w == old);
            assert_eq!(asked, anew && !finds, "{what}: {:?}", c.asking());
            if finds {
                // Once it is in, it isn't taken in again, however often it is looked.
                let (mut here, t) = (a.clone(), 60.0 + later);
                c.did(job(&dos).id, Did::Worked, at(t));
                let put = job_to_put_in(&go(&mut c, &here, &[A, B], (t, t + 1.0), &b_has));
                here.take_in(&put.take.whole, &put.take.runs, put.as_of);
                c.did(put.id, Did::Swapped, at(t + 1.0));
                let dos = go(&mut c, &here, &[A, B], (t + 3.0, t + 200.0), &b_has);
                let more = dos.iter().filter(|d| matches!(d, Do::Work(_) | Do::PutIn(_))).count();
                assert_eq!(more, 0, "{what}, once in: {dos:?}");
            }
        }
    }
    // An admin's word that has settled counts, although B says that it joined them.
    let mut a = pc(3, &[away(C, 100.0, 164.0)], 170.0).comes_anew(C, 165.0, 168.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut b = a.clone();
    b.away.clear();
    b.noted = was_in(5, s(100.0), 3);
    a.agreed.insert(old, (Answer::KeepOurs, s(169.0)));
    a.settled = s(169.5);
    let b_has = |w: &ApartOf| (w.of == B && w.old.is_none()).then(|| b.gives())?;
    let mut c = course(A);
    c.heard(B, s(160.0), Some(vec![]), at(0.0));
    let dos = go(&mut c, &a, &[A, B], (0.0, 20.0), &b_has);
    assert_eq!((&job_without_cells(&dos).agreed, c.counts.one_stays), (&vec![old], 1), "{dos:?}");
}

/// A and B were apart, and C is still away, so something of theirs is held back at both. Place 7 began at B from a state that A may have had later.
fn two_back_and_one_away() -> (Pc, Pc) {
    let mut a = Pc { noted: was_in(1, s(100.0), 1), ..pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, None)], 200.0) };
    let mut b = Pc { noted: was_in(7, s(120.0), 2), ..pc(3, &[away(A, 100.0, 160.0), away(C, 100.0, None)], 200.0) };
    b.noted.started.insert(cell(7), HowNew::of(1_004_000, Hash([5; 32])));
    a.had.insert((A, cell(7)), Frame(3_000));
    (a, b)
}

/// (@chunks-reviewer) C is still away, and A's return with B fails. B says that they came to the end of another one. A rests for as long as ever all the same, or all tries would be used up at once, and one
/// version would stay where both can be joined. Red with that word among what a look goes by ([`Seen`]).
#[test]
fn what_others_joined_ends_no_rest() {
    let (a, b) = two_back_and_one_away();
    let given = |w: &ApartOf| (w.of == B && w.old.is_none()).then(|| b.gives())?;
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    c.did(j.id, Did::Open, at(2.0));
    c.heard(B, s(170.0), Some(vec![]), at(4.0));
    assert_eq!(go(&mut c, &a, &[A, B], (4.0, 31.0), &given), [], "it rests");
    job(&go(&mut c, &a, &[A, B], (31.0, 35.0), &given));
    assert_eq!(c.tries.values().max(), Some(&1));
}

/// (@chunks-reviewer) C is still away, and A works out its return with B once more for a late word. B says that they came to the end of another one meanwhile. It goes on all the same and goes in: the late word is
/// used up, and the place would stay another one than at B. Red with that word among what a look goes by ([`Seen`]).
#[test]
fn what_others_joined_drops_nothing() {
    let (mut a, b) = two_back_and_one_away();
    let given = |w: &ApartOf| (w.of == B && w.old.is_none()).then(|| b.gives())?;
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B], (2.0, 4.0), &given));
    a.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(4.0));
    go(&mut c, &a, &[A, B], (4.0, 14.0), &given);
    a.had.insert((A, cell(7)), Frame(5_000));
    let again = job(&go(&mut c, &a, &[A, B], (14.0, 18.0), &given));
    assert!(again.anew);
    c.heard(B, s(180.0), Some(vec![]), at(18.0));
    assert_eq!(go(&mut c, &a, &[A, B], (18.0, 28.0), &given), [], "it goes on");
    c.did(again.id, Did::Worked, at(28.0));
    let put = job_to_put_in(&go(&mut c, &a, &[A, B], (28.0, 30.0), &given));
    assert_eq!((put.id, put.anew), (again.id, true));
    c.did(put.id, Did::Swapped, at(30.0));
    assert_eq!(c.counts.begun_again, 1);
}

/// (`far_e3`, @world-model) B did something in a place while they were apart, where A never was, and A is to fetch it. The return is in, and B goes before the place has come. What B did there is here, so it is worked
/// out once more with that place, and nothing of it goes by an old copy. Not while B is still heard, nor once the place is here, nor if somebody else who has it all in is still there. Red without that look.
#[test]
fn a_place_whose_giver_has_gone_is_worked_out() {
    let far = cell(9);
    let theirs = all_of([was_in(1, s(100.0), 2), was_in(9, s(100.0), 3)]);
    let mut a = Pc { noted: was_in(1, s(100.0), 1), ..pc(2, &[away(B, 100.0, 160.0)], 200.0) };
    let b = Pc { noted: theirs, ..pc(2, &[away(A, 100.0, 160.0)], 200.0) };
    let given = |_: &ApartOf| b.gives();
    a.had.insert((B, far), s(150.0));

    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    assert!(j.fetch.contains(&far) && !j.work.contains_key(&far), "{:?}", (j.fetch, j.work));
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B], (2.0, 4.0), &given));
    a.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(4.0));
    // It is on its way.
    a.hasnt.insert(far);
    assert_eq!(go(&mut c, &a, &[A, B], (4.0, 20.0), &given), [], "B still gives it");

    // An old copy that goes in meanwhile is none.
    let (mut old, mut copy) = (c.clone(), a.clone());
    copy.hasnt.clear();
    copy.copies.insert(far);
    assert_eq!(go(&mut old, &copy, &[A, B], (20.0, 250.0), &given), [], "B still gives it");
    assert!(old.is_needed(at(250.0)), "longer than for a late word");
    // Three times at most, and what isn't had in the end is said.
    let mut fails = old.clone();
    for (n, from) in [185.0, 216.0, 247.0].into_iter().enumerate() {
        let from = from + 5.0;
        let j = job(&go(&mut fails, &copy, &[A], (from, from + 30.0), &given));
        assert!(j.from_the_gone.contains(&far) && j.work.contains_key(&far));
        fails.did(j.id, Did::Open, at(from + 30.0));
        assert_eq!(fails.counts.taken_over, n as u64 + 1);
    }
    let said = |c: &mut Course, what: &str| c.take_lines().iter().filter(|l| l.contains(what)).count();
    said(&mut fails, "");
    assert_eq!(go(&mut fails, &copy, &[A], (283.0, 300.0), &given), []);
    assert_eq!(said(&mut fails, "whose givers have gone"), 1);
    // Not after five minutes.
    said(&mut old, "");
    assert_eq!(go(&mut old, &copy, &[A, B], (250.0, 310.0), &given), []);
    assert_eq!(said(&mut old, "aren't looked after any longer"), 1);
    assert!(!old.is_needed(at(310.0)));
    assert_eq!(go(&mut old, &copy, &[A], (310.0, 330.0), &given), []);
    // Nor once somebody has given it.
    let mut given_since = c.clone();
    assert_eq!(go(&mut given_since, &copy, &[A, B], (20.0, 150.0), &given), []);
    copy.copies.clear();
    assert_eq!(go(&mut given_since, &copy, &[A, B], (150.0, 152.0), &given), []);
    assert!(!given_since.is_needed(at(152.0)), "it has come");

    let (mut came, mut there) = (c.clone(), a.clone());
    there.hasnt.clear();
    assert_eq!(go(&mut came, &there, &[A], (20.0, 40.0), &given), [], "it has come");

    let again = job(&go(&mut c, &a, &[A], (20.0, 21.0), &given));
    assert!(again.anew && again.as_of == j.as_of && again.take == Take::default());
    assert!(again.work.contains_key(&far) && !again.fetch.contains(&far), "{:?}", (again.fetch, again.work));
    c.did(again.id, Did::Worked, at(21.0));
    let put = job_to_put_in(&go(&mut c, &a, &[A], (21.0, 23.0), &given));
    c.did(put.id, Did::Swapped, at(23.0));
    a.hasnt.clear();
    assert_eq!(go(&mut c, &a, &[A], (23.0, 60.0), &given), [], "once");
    assert_eq!(c.counts.taken_over, 1);
}

/// The same with two places, and this machine can't begin one of them (@chunks-reviewer). That one stays what it is, still to come, and the log names it; it isn't tried again, nor does it hold on to the state from
/// before the return. Red with both taken for worked out: the old copy of the second went with it.
#[test]
fn of_what_the_gone_had_only_what_can_begin_is_worked_out() {
    let (far, other) = (cell(9), cell(10));
    let theirs = all_of([was_in(1, s(100.0), 2), was_in(9, s(100.0), 3), was_in(10, s(100.0), 3)]);
    let mut a = Pc { noted: was_in(1, s(100.0), 1), ..pc(2, &[away(B, 100.0, 160.0)], 200.0) };
    let b = Pc { noted: theirs, ..pc(2, &[away(A, 100.0, 160.0)], 200.0) };
    let given = |_: &ApartOf| b.gives();
    a.had.extend([((B, far), s(150.0)), ((B, other), s(150.0))]);
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    assert!(j.fetch.is_superset(&[far, other].into()), "{:?}", j.fetch);
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B], (2.0, 4.0), &given));
    a.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(4.0));

    a.copies.extend([far, other]);
    let both = job(&go(&mut c, &a, &[A], (20.0, 21.0), &given));
    assert_eq!(both.from_the_gone, [far, other].into());
    // Only the small world finds it out.
    c.take_lines();
    c.cant_begin(both.id, [other].into(), at(21.0));
    let again = job(&go(&mut c, &a, &[A], (21.0, 60.0), &given));
    assert_eq!((&again.from_the_gone, again.work.contains_key(&far)), (&[far].into(), true));
    assert!(again.fetch.contains(&other) && again.right.get(&other) == Some(&Side::B), "{again:?}");
    assert!(!again.work.contains_key(&other) && !again.disputed.contains_key(&other));
    let said = c.take_lines();
    let names =
        |l: &&String| l.contains("no state of them") && l.starts_with("1 places") && l.contains(&format!("{other:?}"));
    assert_eq!(said.iter().filter(names).count(), 1, "{said:?}");
    c.did(again.id, Did::Worked, at(60.0));
    let put = job_to_put_in(&go(&mut c, &a, &[A], (60.0, 62.0), &given));
    c.did(put.id, Did::Swapped, at(62.0));
    a.copies.remove(&far);
    assert_eq!(go(&mut c, &a, &[A], (62.0, 200.0), &given), [], "once");
    assert_eq!(c.counts.taken_over, 2);
    assert!(!c.take_lines().iter().any(|l| l.contains("have gone")), "it is said once");
    assert!(!c.is_needed(at(200.0)));
}

/// The five minutes are counted from when the return first went in, however often it was worked out once more (@chunks-reviewer): C's place at 200 s, B's not any more at 310. Red with them counted anew.
#[test]
fn what_is_still_to_come_is_looked_after_from_the_first_time_on() {
    let (of_b, of_c) = (cell(9), cell(10));
    let theirs = all_of([was_in(1, s(100.0), 2), was_in(9, s(100.0), 3), was_in(10, s(100.0), 3)]);
    let away = [away(B, 100.0, 160.0), away(C, 100.0, 160.0)];
    let mut a = Pc { noted: was_in(1, s(100.0), 1), ..pc(3, &away, 200.0) };
    let b = Pc { noted: theirs, ..pc(3, &[self::away(A, 100.0, 160.0)], 200.0) };
    let given = |_: &ApartOf| b.gives();
    a.had.extend([((B, of_b), s(150.0)), ((C, of_c), s(150.0))]);
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B, C], (0.0, 2.0), &given));
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &a, &[A, B, C], (2.0, 4.0), &given));
    a.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(4.0));
    a.copies.extend([of_b, of_c]);
    assert_eq!(go(&mut c, &a, &[A, B, C], (4.0, 200.0), &given), []);
    let again = job(&go(&mut c, &a, &[A, B], (200.0, 201.0), &given));
    assert_eq!(again.from_the_gone, [of_c].into());
    c.did(again.id, Did::Worked, at(201.0));
    let put = job_to_put_in(&go(&mut c, &a, &[A, B], (201.0, 203.0), &given));
    c.did(put.id, Did::Swapped, at(203.0));
    a.copies.remove(&of_c);
    let mut soon = c.clone();
    assert_eq!(job(&go(&mut soon, &a, &[A], (240.0, 241.0), &given)).from_the_gone, [of_b, of_c].into());
    assert_eq!(go(&mut c, &a, &[A, B], (203.0, 310.0), &given), []);
    assert_eq!(go(&mut c, &a, &[A], (310.0, 330.0), &given), []);
}

/// (@chunks-reviewer) C went out and is in again as a newcomer, before A's return with B and C is planned. It has nothing of C's old game to do with, so it goes on when the link to C breaks for a moment. But if C
/// goes out once more, that counts. Red if it goes by the link: the return starts over with every break.
#[test]
fn a_return_goes_on_when_the_link_to_somebody_who_was_out_before_breaks() {
    let mut here = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0).comes_anew(C, 160.5, 163.0);
    here.noted = was_in(5, s(100.0), 1);
    here.out.insert(C);
    let mut apart = pc(3, &[away(A, 100.0, 160.0)], 165.0);
    apart.noted = was_in(5, s(100.0), 3);
    let given = |w: &ApartOf| if w.old.is_none() { apart.gives() } else { None };
    let mut c = course(A);
    let j = job(&go(&mut c, &here, &[A, B, C], (0.0, 2.0), &given));
    assert!(j.theirs.contains(&now_of(C)) && j.theirs.contains(&now_of(B)), "{:?}", j.theirs);
    assert_eq!(go(&mut c, &here, &[A, B], (2.0, 3.0), &given), []);
    let mut worked = c.clone();
    worked.did(j.id, Did::Worked, at(3.0));
    assert_eq!(job_to_put_in(&go(&mut worked, &here, &[A, B], (3.0, 14.0), &given)).id, j.id);

    let mut again = here.clone();
    again.anew.insert(C, s(164.0));
    let dos = go(&mut c, &again, &[A, B], (3.0, 6.0), &given);
    assert!(matches!(dos[..], [Do::Drop(id), Do::Work(_)] if id == j.id), "{dos:?}");
}

/// A's return is with B and C, and C goes once it is going in, or while it is worked out once more for a late word after it was in: that goes on to the end, since C's part is in A's world by then or about to be.
/// Whoever dropped theirs finds it there ([`a_return_is_dropped_once_they_go_out`]). Red if the first is dropped, and if the second is dropped with the return: then the late word never came to anything.
#[test]
fn what_is_going_in_or_was_in_goes_on_once_one_of_them_goes_out() {
    let place = cell(7);
    let mut here = pc(3, &[away(B, 100.0, 160.0), away(C, 100.0, 160.0)], 165.0);
    here.noted = was_in(1, s(100.0), 1);
    here.had.insert((A, place), Frame(3_000));
    let mut apart = pc(3, &[away(A, 100.0, 160.0)], 165.0);
    apart.noted = was_in(7, s(120.0), 3);
    apart.noted.started.insert(place, HowNew::of(1_004_000, Hash([5; 32])));
    let given = |_: &ApartOf| apart.gives();
    let goes = |pc: &Pc| {
        let mut pc = pc.clone().comes_anew(C, 160.5, 163.0);
        pc.out.insert(C);
        pc
    };
    let mut c = course(A);
    let j = job(&go(&mut c, &here, &[A, B, C], (0.0, 2.0), &given));
    assert_eq!(j.take.whole, [B, C]);
    c.did(j.id, Did::Worked, at(2.0));
    let j = job_to_put_in(&go(&mut c, &here, &[A, B, C], (2.0, 14.0), &given));
    assert_eq!(go(&mut c, &goes(&here), &[A, B], (14.0, 16.0), &given), []);
    assert!(c.is_putting_in());
    here.take_in(&j.take.whole, &j.take.runs, None);
    c.did(j.id, Did::Swapped, at(16.0));

    here.had.insert((A, place), Frame(5_000));
    let again = job(&go(&mut c, &here, &[A, B, C], (16.0, 18.0), &given));
    assert!(again.anew && again.theirs.contains(&now_of(C)));
    // Nothing of C's is held back any more.
    here.joined.remove(&C);
    here.away = vec![away(C, 100.0, 100.0)];
    let gone = goes(&here);
    assert!(gone.held_back().iter().any(|h| h.who == C && h.out && h.count == 0));
    // It gives way to whatever has changed, and is worked out anew at once, as ever.
    let dos = go(&mut c, &gone, &[A, B], (18.0, 20.0), &given);
    let [Do::Drop(id), Do::Work(more)] = &dos[..] else { panic!("it goes on: {dos:?}") };
    assert_eq!((*id, more.anew, &more.disputed), (again.id, true, &again.disputed));
    c.did(more.id, Did::Worked, at(20.0));
    assert_eq!(job_to_put_in(&go(&mut c, &gone, &[A, B], (20.0, 32.0), &given)).id, more.id);
}

/// (@chunks-reviewer) C went out, and A looks now and then whether somebody else has it in their world. Between two looks an edit that was refused after all is taken out as at any other time, and after that A still finds what B has.
/// Red if A is busy all the while: the edit stayed in A's world for up to ten minutes.
#[test]
fn a_place_s_job_goes_in_between_two_looks() {
    let mut gone = pc(3, &[away(C, 100.0, 120.0)], 130.0).comes_anew(C, 128.0, 128.0);
    gone.out.insert(C);
    let all = (pc(3, &[], 130.0).comes_anew(C, 128.0, 128.0).holds().expect("known"), Noted::default());
    let b_lacks = |what: &ApartOf| what.old.is_none().then(|| Some((gone.holds()?, Noted::default())))?;
    let b_has = |what: &ApartOf| what.old.is_none().then(|| all.clone());
    let mut c = course(A);
    assert_eq!(go(&mut c, &gone, &[A, B], (0.0, 13.0), &b_lacks), []);
    assert_eq!(c.asking().len(), 1);
    let refused = Job {
        as_of: Some(s(50.0)),
        work: [(cell(4), (s(10.0), Base::Common))].into(),
        without: [EntryRef(Hash([4; 32]))].into(),
        ..Job::of(s(10.0), None)
    };
    assert!(c.place(refused, at(13.0)), "it is taken in between");
    let work = job(&go(&mut c, &gone, &[A, B], (13.0, 25.0), &b_lacks));
    c.did(work.id, Did::Worked, at(25.0));
    let put = job_to_put_in(&go(&mut c, &gone, &[A, B], (25.0, 37.0), &b_lacks));
    c.did(put.id, Did::Swapped, at(37.0));
    assert_eq!(c.take_placed(), Some(Did::Swapped));
    let dos = go(&mut c, &gone, &[A, B], (37.0, 60.0), &b_has);
    assert_eq!(taken(&gone, &job(&dos).take, C, (100.0, 120.0)), 20, "{dos:?}");
}

/// A's machine heard neither B nor C from 100 s on: they were cut off together. C crashed at 200 s and was let in anew at 300 s, and B is back at 350 s,
/// whose game stayed open and who had C's actions up to `lost`. B was away from A from `cut` on. What B has, and where it was asked for.
fn cut_off_together(cut: f64, lost: f64) -> (Pc, Pc) {
    let mut a = pc(3, &[away(C, 100.0, 300.0), away(B, cut, 350.0)], 400.0).comes_anew(C, 200.0, 300.0);
    a.noted = was_in(5, s(100.0), 1);
    let mut b = pc(3, &[away(A, cut, 348.0)], 400.0).comes_anew(C, 200.0, 300.0);
    if lost < 200.0 {
        b.away.push(away(C, lost, 200.0));
    }
    b.noted = was_in(5, s(100.0), 2);
    (a, b)
}

/// (@engine-architect) Nobody waits for an admin because somebody else crashed: what C did goes in with B, who had it all along and whose game stayed
/// open. What C did after B had lost them isn't in B's history: it doesn't hold B up, and waits for a word by itself. But whoever was heard here
/// until long after C wasn't can't bring it along, whatever they say, nor can somebody who was never away. Red if a word is
/// asked for all the same, and if it isn't looked at since when B was away.
#[test]
fn nobody_waits_for_an_admin_because_somebody_else_crashed() {
    let old = Whose { old: Some(s(300.0)), who: C };
    let asked = |c: &Course| c.asking().iter().map(|a| a.theirs.clone()).collect::<Vec<_>>();
    for (cut, lost, goes) in [(100.0, 200.0, 100), (102.0, 200.0, 100), (100.0, 150.0, 50), (170.0, 200.0, 0)] {
        let (mut a, b) = cut_off_together(cut, lost);
        let answers = |a: &Pc, what: &ApartOf| match (what.of, what.old) {
            (B, None) => b.gives(),
            (_, None) => Some((a.holds()?, Noted::default())),
            _ => None,
        };
        let mut c = course(A);
        let dos = go(&mut c, &a, &[A, B, C], (0.0, 3.0), &|what: &ApartOf| answers(&a, what));
        if goes == 0 {
            // B's own go in, without what C did.
            let of_c = |d: &Do| matches!(d, Do::Work(j) if taken(&a, &j.take, C, (100.0, 200.0)) > 0);
            assert!(!dos.iter().any(of_c) && asked(&c).iter().flatten().any(|w| *w == old), "{cut}, {lost}: {dos:?}");
            continue;
        }
        let j = job(&dos);
        assert_eq!((j.as_of, j.agreed.len(), c.counts.unasked), (Some(s(348.0)), 0, 0), "{cut}, {lost}");
        assert_eq!(taken(&a, &j.take, C, (100.0, 200.0)), goes, "{cut}, {lost}");
        assert_eq!((j.take.whole.contains(&B), j.theirs.contains(&now_of(B))), (true, true));
        c.did(j.id, Did::Worked, at(3.0));
        let put = job_to_put_in(&go(&mut c, &a, &[A, B, C], (3.0, 14.0), &|what: &ApartOf| answers(&a, what)));
        c.did(put.id, Did::Swapped, at(14.0));
        // Now B's are in, and of C's what B had.
        a.away = if lost < 200.0 { vec![away(C, lost, 300.0)] } else { vec![] };
        a.joined.insert(B, s(350.0));
        let all = (a.holds().expect("known"), Noted::default());
        let dos = go(&mut c, &a, &[A, B, C], (14.0, 20.0), &|what: &ApartOf| what.old.is_none().then(|| all.clone()));
        assert_eq!(dos, []);
        assert_eq!(asked(&c), if lost < 200.0 { vec![vec![old]] } else { vec![] }, "{cut}, {lost}");
    }

    // B was never away, and says that it has all of it.
    let mut a = pc(3, &[away(C, 100.0, 300.0)], 400.0).comes_anew(C, 200.0, 300.0);
    a.noted = was_in(5, s(100.0), 1);
    let all = pc(3, &[], 400.0).comes_anew(C, 200.0, 300.0);
    let mut c = course(A);
    let given = |what: &ApartOf| match (what.of, what.old) {
        (B, None) => all.gives(),
        (_, None) => Some((a.holds()?, Noted::default())),
        _ => None,
    };
    assert_eq!(go(&mut c, &a, &[A, B, C], (0.0, 3.0), &given), []);
    assert!(asked(&c).iter().flatten().any(|w| *w == old), "{:?}", c.asking());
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

/// (`l45-1221d`, @world-chunks, @engine-architect) B came only while A and C were apart. B began with the world of one of them, and holds what both did, since that comes to everybody; but nothing of what came of it. Whether B
/// noted anything since or not, A is joined with C and not with B, and works out the place where both did something. Nobody else does. B has it all only once they say that they put the two together, and not while they say that
/// they lack C's part. Red if whoever holds the actions of both gives all: then nothing was worked out by anybody.
///
/// The same if B had been there before and was let in once more, or went over to the others' world since, whatever they had said before that (@engine-architect, @chunks-reviewer). If B was there all along, their notes begin
/// only then because they put the two together, and they give all of it. Red with only those counted as new who had never been there, and with a word from before they came in the last time;
/// and, where A parted from both at the same frame, with B as the one to be joined with.
#[test]
fn whoever_came_only_since_they_parted_gives_nothing() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Was {
        New,
        LetInAgain,
        WentOver,
        AllAlong,
    }
    let came = 120.0;
    let of = |was: Was, away: &[Away]| {
        let mut p = pc(3, away, 165.0);
        match was {
            Was::New => p.chains.get_mut(&chain(B, 0)).unwrap().1.retain(|f| *f >= s(came)),
            Was::LetInAgain => {
                p = p.comes_anew(B, 90.0, came);
                // Nobody holds anything of theirs back.
                p.anew.clear();
            }
            Was::WentOver => drop(p.went_over.insert(B, s(came))),
            Was::AllAlong => {}
        }
        p
    };
    let nothing = || Noted { since: Noted::NEVER, ..Noted::default() };
    let since = |t: f64| Noted { since: s(t), ..all_of([1, 2, 5, 9].map(|x| was_in(x, s(t), 3))) };
    let (empty, word) = (|| Some(vec![]), || Some(vec![reached(&[5], &[9])]));
    // Whether B says anything of a joining as of which second, and whose part they lack.
    let cases = [
        ("nothing noted", Was::New, nothing(), None, vec![], false),
        ("noted since they came", Was::New, since(came), None, vec![], false),
        ("they say that nothing went anywhere", Was::New, since(came), Some((155.0, empty())), vec![], false),
        ("they put the two together", Was::New, since(155.0), Some((155.0, word())), vec![], true),
        ("and lack one part all the same", Was::New, since(155.0), Some((155.0, word())), vec![(B, C)], false),
        ("or another one's", Was::New, since(155.0), Some((155.0, word())), vec![(B, D)], true),
        ("let in again", Was::LetInAgain, since(came), None, vec![], false),
        ("with a word from before that", Was::LetInAgain, since(came), Some((110.0, word())), vec![], false),
        ("with one from after it", Was::LetInAgain, since(155.0), Some((155.0, word())), vec![], true),
        ("went over", Was::WentOver, since(came), None, vec![], false),
        ("with a word from before that", Was::WentOver, since(came), Some((110.0, word())), vec![], false),
        ("there all along", Was::AllAlong, since(155.0), None, vec![], true),
    ];
    // From when on C lacks what A did. With the later one the first that isn't shared is C's, so A parted from B and from C at the same frame.
    let both = cases.into_iter().flat_map(|case| [(100.0, case.clone()), (101.0, case)]);
    for (lacks, (what, was, noted, said, lack, gives)) in both {
        let what = format!("{was:?}, {what}, from {lacks}");
        let mut a = of(was, &[away(C, 100.0, 160.0)]);
        (a.noted, a.lack) = (all_of([was_in(1, s(100.0), 1), was_in(5, s(103.0), 1)]), lack);
        let mut c = of(was, &[away(A, lacks, 158.0)]);
        c.noted = all_of([was_in(2, s(100.0), 2), was_in(5, s(101.0), 2)]);
        let mut b = of(was, &[]);
        b.noted = noted;
        let given = |what: &ApartOf| if what.of == B { b.gives() } else { c.gives() };
        let mut course = course(A);
        if let Some((as_of, went)) = said {
            course.heard(B, s(as_of), went, at(0.0));
        }
        let j = job(&go(&mut course, &a, &[A, B, C], (0.0, 2.0), &given));
        assert!(was == Was::AllAlong || j.theirs == [now_of(C)], "{what}: {:?}", j.theirs);
        assert_eq!(j.from.contains(&B), gives, "{what}: {:?}", j.from);
        let work: Vec<CellKey> = j.work.keys().copied().collect();
        assert_eq!(work, if gives { vec![] } else { vec![cell(5)] }, "{what}");
        assert!(j.fetch.contains(&cell(2)) && j.fetch.contains(&cell(5)) == gives, "{what}: {:?}", j.fetch);
    }
}

/// (Case 44, @chunks-reviewer) The same, and somebody who came to A meanwhile was given place 5 as a guess: they don't have it for certain any more, so A works it out. Without a state from when they parted A can't, and
/// fetches it like the rest; nor if the place is for others to work out. Red with it fetched.
#[test]
fn what_was_given_as_a_guess_is_worked_out_here_though_somebody_has_it() {
    let (mut a, mut b) = a_minute_apart();
    b.away.clear();
    a.guessed.insert(cell(5));
    let of = |a: &Pc| {
        let j = job(&go(&mut course(A), a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        (j.work.keys().copied().collect::<Vec<_>>(), j.fetch)
    };
    assert_eq!(of(&a), (vec![cell(5)], [cell(2)].into()));
    let mut cant = a.clone();
    cant.came_later.insert(cell(5));
    assert_eq!(of(&cant), (vec![], [cell(2), cell(5)].into()));
    let mut others = a.clone();
    others.not_mine.insert(cell(5));
    assert_eq!(of(&others), (vec![], [cell(2), cell(5)].into()));
}

/// (@chunks-reviewer) If that comes to nothing again and again, the place is fetched like the rest after three tries. Red with no end to it.
#[test]
fn what_was_given_as_a_guess_and_can_t_be_worked_out_is_fetched_in_the_end() {
    let (mut a, mut b) = a_minute_apart();
    b.away.clear();
    a.guessed.insert(cell(5));
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    let mut j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    let (mut tries, mut t) = (0, 2.0);
    while j.work.contains_key(&cell(5)) {
        assert!(tries < 12 && !j.fetch.contains(&cell(5)), "after {tries} tries: {j:?}");
        c.did(j.id, Did::Open, at(t));
        j = job(&go(&mut c, &a, &[A, B], (t + 1.0, t + 33.0), &given));
        (tries, t) = (tries + 1, t + 34.0);
    }
    assert_eq!((tries, j.gave_up, j.fetch), (3, false, [cell(2), cell(5)].into()));
}

/// (@provenance-eng, case 40; @chunks-reviewer) B has all of it in since 160 s, and its notes begin there. So each place in which B's player was counts, though B says that nothing is in it. A fetches it only
/// if something lies in it here, if A did something there, or if B notes something there. Red with all of them fetched: ten thousand empty places for each player.
#[test]
fn what_is_empty_on_both_sides_isn_t_fetched_from_whoever_has_all_of_it() {
    let (a, mut b) = a_minute_apart();
    b.away.clear();
    let there = Noted {
        since: s(160.0),
        present: vec![(cell(2), Span::new(s(160.0), None))],
        now: [(cell(2), Noted::nothing())].into(),
        ..Noted::default()
    };
    let fetches = |a: &Pc, b: &Pc| {
        let j = job(&go(&mut course(A), a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        assert_eq!((j.as_of, j.from.clone()), (Some(s(160.0)), vec![B]));
        j.fetch.contains(&cell(2))
    };
    b.noted = there.clone();
    assert!(fetches(&a, &b), "something lies there here");
    let mut empty = a.clone();
    empty.empty.insert(cell(2));
    assert!(!fetches(&empty, &b));
    b.noted.now.insert(cell(2), Hash([2; 32]));
    assert!(fetches(&empty, &b), "something is there");
    b.noted = Noted { since: s(161.0), ..there.clone() };
    assert!(fetches(&empty, &b), "nobody says what was there as of 160 s");
    b.noted = there.clone();
    // C has all of it in as well and wasn't there: whatever it takes the place for doesn't count, but what B says does.
    let (mut third, mut c) = (empty.clone(), b.clone());
    third.chains.insert(chain(C, 0), (C, vec![]));
    c.chains = third.chains.clone();
    let from = |b: &Pc| {
        let mut course = course(A);
        let given = |what: &ApartOf| if what.of == B { b.gives() } else { c.gives() };
        job(&go(&mut course, &third, &[A, B, C], (0.0, 2.0), &given)).fetch.contains(&cell(2))
    };
    b.chains = third.chains.clone();
    assert!(!from(&b), "B says that it is empty");
    b.noted.now.insert(cell(2), Hash([2; 32]));
    assert!(from(&b), "only C, who wasn't there, takes it for empty");
    b.noted = there.clone();
    let mut did = empty.clone();
    did.noted.with(was_in(2, s(120.0), 1));
    assert!(fetches(&did, &b), "A did something there");
}

/// B joined the two as of an earlier frame than A would, having heard from somebody else too, and has said where things went. A fetches it as of
/// that frame, with the same groups and what they came to, so that both reckon with the same; also with what went anywhere in a joining of B's
/// before that one. Not as of a frame after A's own history became a mixture. Red with A's own frame, with nothing of the groups, and with
/// the newest joining alone.
#[test]
fn what_somebody_has_joined_already_goes_in_as_they_did_it() {
    let (a, mut b) = a_minute_apart();
    b.away.clear();
    b.noted.now.extend([6, 9].map(|x| (cell(x), Hash([2; 32]))));
    let went = || vec![reached(&[2], &[9]), reached(&[5], &[6])];
    for (theirs, as_of) in [(150.0, 150.0), (170.0, 160.0)] {
        let mut c = course(A);
        // Of one from before the two were apart as well.
        c.heard(B, s(90.0), Some(vec![reached(&[7], &[8])]), at(0.0));
        c.heard(B, s(theirs - 5.0), Some(vec![reached(&[2], &[9])]), at(0.0));
        c.heard(B, s(theirs), Some(vec![reached(&[5], &[6])]), at(0.0));
        let j = job_without_cells(&go(&mut c, &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        assert_eq!(j.as_of, Some(s(as_of)));
        let same = theirs == as_of;
        let fetched = [6, 9].map(|x| j.fetch.contains(&cell(x)));
        assert_eq!((fetched, &j.reached), ([same; 2], &if same { went() } else { vec![] }));
        c.did(j.id, Did::Worked, at(2.0));
        let put = job_to_put_in(&go(&mut c, &a, &[A, B], (2.0, 14.0), &|_| b.gives()));
        assert_eq!((put.work.len(), &put.reached), (0, &j.reached));
    }
}

/// D has all that A and B did and says where things went in a joining as of 152 s. A and B differ in what C did long ago, which has left B's
/// memory, and in what A did from 155 s on. Up to 152 s both hold the same then, as far as B knows, so that joining was about somebody else:
/// this one goes in as of its own frame. Red (it breaks off) if the two are looked for as of 152 s and nobody asks whether they are two there.
#[test]
fn a_joining_from_before_the_two_differed_says_nothing_of_theirs() {
    let of = |away: &[Away]| {
        let mut p = pc(4, away, 175.0).comes_anew(C, 100.0, 105.0);
        // Neither did anything in the first seconds apart.
        for who in [A, B] {
            let quiet = |f: &Frame| !(s(150.0)..s(155.0)).contains(f);
            p.chains.get_mut(&chain(who, 0)).unwrap().1.retain(quiet);
        }
        p
    };
    let mut a = of(&[away(C, 50.0, 60.0), away(B, 150.0, 170.0)]);
    a.noted = was_in(5, s(155.0), 1);
    let mut b = of(&[away(A, 150.0, 168.0)]);
    (b.noted, b.shared) = (was_in(5, s(155.0), 2), s(150.0));
    let mut d = of(&[]);
    d.noted.now.insert(cell(5), Hash([4; 32]));
    let given = |what: &ApartOf| if what.of == A { a.gives() } else { d.gives() };
    let mut c = course(B);
    c.heard(D, s(152.0), Some(vec![reached(&[9], &[8])]), at(174.0));
    let j = job(&go(&mut c, &b, &[A, D], (175.0, 180.0), &given));
    assert_eq!((j.as_of, j.parted, j.reached), (Some(s(168.0)), Frame(50 * HZ + 3), vec![]));
}

/// (@shader-reviewer) In B's small world something came from place 5 to place 6, which B doesn't have: only A was ever there. Nobody can give A
/// that place with the thing in it, so A works out where it came from, and doesn't fetch either of the two. Else the thing would be gone from
/// both worlds, and nothing would show it, since the two are alike where both are. The same if B has joined somebody else as well since, and if B
/// names that place, as it does whenever it knows of something that went there. Red if whatever B names is fetched, or whatever it has a hash of.
#[test]
fn what_came_to_a_place_that_only_this_player_has_is_worked_out_here() {
    let (a, mut b) = a_minute_apart();
    b.away.clear();
    for (later, names) in [(false, false), (true, false), (false, true)] {
        if names {
            b.noted.now.insert(cell(6), Hash([2; 32]));
            b.noted.lacks.insert(cell(6));
        }
        let mut c = course(A);
        c.heard(B, s(150.0), Some(vec![reached(&[5], &[6])]), at(0.0));
        if later {
            c.heard(B, s(155.0), Some(vec![reached(&[2], &[])]), at(0.0));
        }
        let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        assert_eq!(j.as_of, Some(s(if later { 155.0 } else { 150.0 })));
        assert_eq!(j.work.keys().collect::<Vec<_>>(), [&cell(5)]);
        assert!(![5, 6].iter().any(|x| j.fetch.contains(&cell(*x))), "{:?}", j.fetch);
        c.did(j.id, Did::Worked, at(2.0));
        let put = job_to_put_in(&go(&mut c, &a, &[A, B], (2.0, 14.0), &|_| b.gives()));
        assert!(put.work.contains_key(&cell(5)) && !put.fetch.contains(&cell(6)));
    }
}

/// (@api-eng, @engine-architect) Both did something in 5 and in 6, and only A is in 6. In B's small world, with what both did, something went from 5 into 6; in neither one's own did it. B works out both, has them in
/// first and says so, though both places are disputed for A as well. A comes later, can't be given 6, and so works out both, and fetches neither: else it would leave 5 to B and have nothing of it in 6, and since A's 6
/// counts it would be gone from every world. So too if both are at it at once and A is only in 6. Red with only those places named that aren't disputed.
#[test]
fn what_went_from_one_disputed_place_to_another_is_worked_out_in_both() {
    let (mut a, mut b) = a_minute_apart();
    a.noted.with(was_in(6, s(103.0), 1));
    b.noted.with(was_in(6, s(103.0), 2));
    let mut first = course(B);
    let j = job(&go(&mut first, &b, &[A, B], (0.0, 2.0), &|_| a.gives()));
    first.went(j.id, vec![[cell(5), cell(6)].into(), [cell(2)].into()]);
    first.did(j.id, Did::Worked, at(2.0));
    let dos = alone(&mut first, &b, &[A, B], (2.0, 3.0));
    let said = dos.iter().find_map(|d| if let Do::Say { went, .. } = d { went.clone() } else { None });
    let said = said.unwrap_or_else(|| panic!("it says where things went: {dos:?}"));
    assert_eq!(said, [reached(&[5, 6], &[])]);

    let r = j.as_of.expect("a small world");
    let mut late = course(A);
    late.heard(B, r, Some(said.clone()), at(0.0));
    b.away.clear();
    b.noted.lacks.insert(cell(6));
    let of = |j: &Job| [5, 6].map(|x| (j.work.contains_key(&cell(x)), j.fetch.contains(&cell(x))));
    let j = job(&go(&mut late, &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
    assert_eq!((j.as_of, of(&j)), (Some(r), [(true, false); 2]), "{j:?}");

    let mut b = Pc { noted: Noted { lacks: BTreeSet::new(), ..b.noted }, away: vec![away(A, 100.0, 158.0)], ..b };
    a.not_mine = [cell(5)].into();
    leaves_many(&mut a, 1, &mut b);
    let mut beside = course(A);
    let j = job(&go(&mut beside, &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
    assert_eq!(of(&j), [(false, true), (true, false)], "it tests nothing: {j:?}");
    beside.did(j.id, Did::Worked, at(2.0));
    beside.heard(B, r, Some(said), at(2.0));
    let dos = alone(&mut beside, &a, &[A, B], (2.0, 3.0));
    let more = job(&dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect::<Vec<_>>());
    assert_eq!(of(&more), [(true, false); 2], "{more:?}");
}

/// (@shader-reviewer) B has all of it in already, and both had put something into place 5, which B doesn't have: B knows only that. So A, who
/// has it, works it out and doesn't fetch it. Red with whatever B has a hash of fetched: nobody could give it.
#[test]
fn what_whoever_has_all_of_it_lacks_is_worked_out_here() {
    let (a, mut b) = a_minute_apart();
    b.away.clear();
    b.noted.lacks.insert(cell(5));
    let j = job(&go(&mut course(A), &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
    assert_eq!((j.work.keys().collect::<Vec<_>>(), j.fetch), (vec![&cell(5)], [cell(2)].into()));
}

/// B's notes never got to A, who takes all where B was for disputed and names it. B adds that to its own, though nobody else was there: else
/// the two would go on by different places. A place where neither has been, B doesn't work out, whoever names it. Red with only what
/// B knows of added, and with whatever is named.
#[test]
fn a_place_that_only_the_other_one_takes_for_disputed_is_worked_out_too() {
    let (a, b) = a_minute_apart();
    let from_a = |what: &ApartOf| (what.of == A).then(|| (a.holds().expect("known"), a.noted.clone()));
    let mut c = course(B);
    let first = job(&go(&mut c, &b, &[A], (165.0, 166.0), &from_a));
    assert_eq!(first.work.keys().collect::<Vec<_>>(), [&cell(5)]);
    c.did(first.id, Did::Worked, at(166.0));
    c.heard(A, first.as_of.expect("a small world"), Some(vec![reached(&[2, 5, 9], &[6])]), at(166.0));
    let dos = alone(&mut c, &b, &[A], (166.0, 167.0));
    let more = job(&dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect::<Vec<_>>());
    assert_eq!(more.work.keys().collect::<Vec<_>>(), [&cell(2), &cell(5)]);
    assert_eq!(more.disputed.keys().collect::<Vec<_>>(), [&cell(2), &cell(5)]);
    assert_eq!(more.work[&cell(2)], (first.apart, Base::Common));
    assert!(!more.right.contains_key(&cell(2)) && !more.fetch.contains(&cell(2)));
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

/// (@engine-architect) B did something while they weren't heard, and left. All of it came with their leaving, and their game is over. It goes in all the same, without their notes, and nobody asks them. Also if they still are heard:
/// they never have any more to say. Somebody who is only gone again isn't waited for or planned with. Red with B only there while there is a link to them, and with B asked.
#[test]
fn what_somebody_did_who_has_left_goes_in_without_them() {
    let (a, _) = a_minute_apart();
    for with in [&[A][..], &[A, B]] {
        let here = Pc { has_left: [B].into(), ..a.clone() };
        let mut c = course(A);
        let asked = Cell::new(0);
        let none = |_: &ApartOf| {
            asked.set(asked.get() + 1);
            None
        };
        let j = job(&go(&mut c, &here, with, (0.0, 2.0), &none));
        assert_eq!((j.take.whole, c.counts.blind, asked.get()), (vec![B], 1, 0), "{with:?}");
    }
    assert_eq!(go(&mut course(A), &a, &[A], (0.0, 20.0), &|_| None), [], "B is only gone");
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

/// (Case 46, `l46-1052a`) What B names and isn't here is to be asked for, by its numbers and from B, and again with each look. As long as somebody may still give it the return waits, for twenty seconds in all;
/// once it is here, B's notes count, and nothing is to be asked for any more. Red with nothing named, and with ten seconds waited all the same: B's notes are left out just before it comes.
#[test]
fn what_somebody_names_that_isn_t_here_is_asked_for() {
    let (mut a, b) = a_minute_apart();
    a.here.insert(chain(B, 0), 140);
    a.asks = true;
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    // B's history goes up to where it became a mixture.
    let last = b.holds().and_then(|h| h.heads.iter().find(|h| h.author == B).map(|h| h.seq)).expect("it did something");
    let lacks = Lacking { by: B, first: ActAt { author: B, chain: chain(B, 0), seq: 141 }, last };
    assert!(last > 141, "it tests nothing");
    for until in [2.0, 9.0, 16.0] {
        assert_eq!(go(&mut c, &a, &[A, B], (until - 2.0, until), &given), [], "{until}");
        assert_eq!(c.take_lacking(), [lacks], "{until}");
    }
    let (mut soon, all) = (c.clone(), Pc { here: BTreeMap::new(), ..a.clone() });
    let j = job(&go(&mut soon, &all, &[A, B], (16.0, 18.0), &given));
    assert_eq!((j.work.contains_key(&cell(5)), soon.counts.blind, soon.take_lacking()), (true, 0, vec![]));
    // Nobody gives it.
    let j = job(&go(&mut c, &a, &[A, B], (16.0, 24.0), &given));
    assert_eq!((j.take.whole, c.counts.blind), (vec![B], 1));
}

/// (Case 46, `l46-1052a`, `l46-1052c`) All that B names is here, but of what was done before some frame nothing says any more when it was, as that stretch isn't on disk: this machine's own history can't be
/// compared from the parting on either. It waits for ten seconds, and then goes by what was done from that frame on, with everybody's notes. The return is the same as if all could be
/// read, also if they had parted before that frame: B names with its stamp the first action of A's that it lacks. Red without: it waits for good.
#[test]
fn what_can_t_be_read_any_more_holds_no_return_up() {
    let (a, b) = a_minute_apart();
    let given = |_: &ApartOf| b.gives();
    let plan = |unread: Option<f64>| {
        let a = Pc { shared: s(40.0), unread: unread.map(s), ..a.clone() };
        let mut c = course(A);
        let early = go(&mut c, &a, &[A, B], (0.0, 9.0), &given);
        assert_eq!(early.is_empty(), unread.is_some(), "{unread:?}: {early:?}");
        let dos = if early.is_empty() { go(&mut c, &a, &[A, B], (9.0, 14.0), &given) } else { early };
        (job(&dos), c.counts.blind, c.counts.begun_later)
    };
    let (all, ..) = plan(None);
    for unread in [60.0, 99.0, 110.0] {
        let (j, blind, later) = plan(Some(unread));
        assert_eq!((blind, later), (0, 1), "{unread}");
        assert_eq!(j.take.whole, all.take.whole, "{unread}");
        assert_eq!((j.apart, j.as_of, &j.work, &j.fetch), (all.apart, all.as_of, &all.work, &all.fetch), "{unread}");
    }
}

/// (@chunks-reviewer) The same with the old game of somebody who crashed: nothing here says any more what had been done when it ended, so whether it did anything after that can't be said either. After the same ten
/// seconds it goes by no notes of that game. An admin is asked for it all the same, and somebody else's return is planned just as if all could be read. Red without: neither ever comes.
#[test]
fn a_game_whose_end_can_t_be_read_any_more_holds_no_return_up() {
    let old = vec![Whose { old: Some(s(300.0)), who: C }];
    for is_back in [false, true] {
        let plan = |unread: Option<f64>| {
            let (mut a, theirs) = after_a_crash(200.0, 300.0);
            let mut b = a.clone();
            if is_back {
                a.away.push(away(B, 310.0, 360.0));
                a.noted = all_of([a.noted, was_in(6, s(310.0), 1)]);
                b.away.push(away(A, 310.0, 358.0));
                b.noted = all_of([was_in(5, s(100.0), 2), was_in(6, s(311.0), 2)]);
            }
            a.unread = unread.map(s);
            let given = |what: &ApartOf| match (what.old, what.of) {
                (Some(_), _) => Some(theirs.clone()),
                (_, B) => b.gives(),
                _ => Some((a.holds()?, Noted::default())),
            };
            let mut c = course(A);
            let early = go(&mut c, &a, &[A, B, C], (0.0, 9.0), &given);
            let waits = early.is_empty() && c.asking().is_empty();
            assert_eq!(waits, unread.is_some(), "{unread:?}: {early:?}");
            let dos = if waits { go(&mut c, &a, &[A, B, C], (9.0, 14.0), &given) } else { early };
            assert_eq!(
                c.asking().iter().map(|a| a.theirs.clone()).collect::<Vec<_>>(),
                std::slice::from_ref(&old),
                "{unread:?}"
            );
            assert_eq!(c.counts.blind, u64::from(waits), "{unread:?}");
            let said = c.take_lines().iter().any(|l| l.contains("(of a game that has ended)"));
            assert_eq!(said, waits, "{unread:?}");
            if is_back { Some(job(&dos)).map(|j| (j.apart, j.as_of, j.take, j.work, j.fetch)) } else { None }
        };
        let all = plan(None);
        for unread in [250.0, 350.0] {
            assert_eq!(plan(Some(unread)), all, "{unread}");
        }
    }
}

/// The same, and by their numbers it isn't here yet: then nothing can be planned either way, and it is waited for however long that takes. Once it is here B's notes count. Red with B taken for silent after ten seconds:
/// all where B was counted then, and what a friend did whom B had let in wasn't taken in (@provenance-eng, 677).
#[test]
fn what_is_still_on_its_way_is_waited_for_longer_than_ten_seconds() {
    let (mut a, b) = a_minute_apart();
    a.here.insert(chain(B, 0), 140);
    a.heard = s(140.0);
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    assert_eq!(go(&mut c, &a, &[A, B], (0.0, 45.0), &given), []);
    a.here.clear();
    a.heard = s(165.0);
    let j = job(&go(&mut c, &a, &[A, B], (45.0, 47.0), &given));
    assert_eq!((j.work.contains_key(&cell(5)), j.work.contains_key(&cell(2)), c.counts.blind), (true, false, 0));
}

/// Two whose games stayed open can't be worked out together: on both machines the same one stays, that of the side with
/// the first action the two don't share. That side puts its own in, with what belongs to no place, and says where it stays; the other one waits for that, tries it again after half a minute,
/// and then fetches it. If the small world comes out open, or not even what belongs to no place can be worked out, nothing goes in, and it is tried again as well. Red if nothing is
/// worked out then, and if the other side goes on by its own list.
#[test]
fn what_can_t_be_worked_out_leaves_the_same_side_on_both() {
    let (mut a, b) = a_minute_apart();
    let again = |c: &mut Course, here: &Pc, given: &Answers<'_>| {
        assert_eq!(go(c, here, &[A, B], (3.0, 31.0), given), []);
        let again = go(c, here, &[A, B], (31.0, 34.0), given);
        assert!(matches!(&again[..], [Do::Work(j)] if j.work.len() == 1), "{again:?}");
    };
    let mut of_a = course(A);
    let id = job(&go(&mut of_a, &a, &[A, B], (0.0, 2.0), &|_| b.gives())).id;
    let mut open = of_a.clone();
    of_a.did(id, Did::Cant, at(2.0));
    let j = job_without_cells(&go(&mut of_a, &a, &[A, B], (2.0, 3.0), &|_| b.gives()));
    assert_eq!((j.fetch.contains(&cell(5)), j.take.whole.len()), (false, 1));
    let mut none = of_a.clone();
    none.did(j.id, Did::Cant, at(2.0));
    open.did(id, Did::Open, at(2.0));
    [open, none].iter_mut().for_each(|c| again(c, &a, &|_| b.gives()));

    let mut of_b = course(B);
    let id = job(&go(&mut of_b, &b, &[A, B], (0.0, 2.0), &|_| a.gives())).id;
    of_b.did(id, Did::Cant, at(2.0));
    assert_eq!(of_b.counts.left_to_them, 1);
    // A isn't done yet.
    again(&mut of_b.clone(), &b, &|_| a.gives());
    let said = goes_in(&mut of_a, &mut a, &b, &j, 3.0);
    a.away.clear();
    of_b.heard_kept(A, said);
    let j = job(&go(&mut of_b, &b, &[A, B], (3.0, 34.0), &|_| a.gives()));
    assert_eq!((j.work.len(), j.fetch.contains(&cell(5)), &j.one_stays), (0, true, &[cell(5)].into()), "{j:?}");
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

/// Both did something in cells 5 and 7, and a script lies in 7. It runs in the small world like everything else, so both places are worked out, and no version is given up for it. Red with one version kept where a
/// script lies: with all that hangs together with it that was nearly everything two had done apart (case 45).
#[test]
fn a_place_with_a_script_is_worked_out_like_any() {
    let (mut a, mut b) = a_minute_apart();
    a.noted.with(was_in(7, s(103.0), 1));
    b.noted.with(was_in(7, s(104.0), 2));
    b.noted.scripts.push((cell(7), [1; 32], Span::new(s(100.0), None)));
    a.not_mine.insert(cell(7));
    leaves_many(&mut a, 1, &mut b);
    // A doesn't have 7, so there only B works it out.
    for (me, here, there, work) in [(A, &a, &b, [true, false]), (B, &b, &a, [true; 2])] {
        let j = job(&go(&mut course(me), here, &[A, B], (0.0, 2.0), &|_| there.gives()));
        assert_eq!([5, 7].map(|x| j.work.contains_key(&cell(x))), work, "{me:?}");
        assert!(j.one_stays.is_empty() && !j.right.contains_key(&cell(7)), "{me:?}: {j:?}");
    }
}

/// A script lies in 7, where both were. The plan says where somebody of this machine's own side did something, so that they don't lose it without a word if one version is to stay there. A script alone does
/// nothing, and neither did what moved only before the two parted. What a player shoves with their body only moves (@chunks-reviewer). Red with only what somebody acted on, and with the place always named.
#[test]
fn where_only_a_script_ran_nobody_did_anything() {
    type Noting = fn(&mut Noted);
    let moved: Noting = |n| n.moving.push((cell(7), Span::new(s(103.0), Some(s(104.0)))));
    let before: Noting = |n| n.moving.push((cell(7), Span::new(s(96.0), Some(s(98.0)))));
    let acted: Noting = |n| n.acted.push((cell(7), A, Span::new(s(103.0), Some(s(104.0)))));
    for (what, is_named) in [(None, false), (Some(before), false), (Some(moved), true), (Some(acted), true)] {
        let (mut a, mut b) = a_minute_apart();
        a.noted.with(was_in(7, s(103.0), 1));
        b.noted.with(was_in(7, s(104.0), 2));
        a.noted.acted.clear();
        a.noted.moving.clear();
        a.noted.lay.clear();
        b.noted.scripts.push((cell(7), [1; 32], Span::new(s(100.0), None)));
        if let Some(what) = what {
            what(&mut a.noted);
        }
        let j = job(&go(&mut course(A), &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
        assert!(j.disputed.contains_key(&cell(7)) || j.one_stays.contains(&cell(7)), "both were there: {j:?}");
        assert_eq!(j.did.contains(&cell(7)), is_named, "{what:?}");
    }
}

/// (@chunks-reviewer) A has all of it in, but not the place with the script: they never had it. So B's version stays there after all, and B says so. While it waits for A's word that is no
/// standstill ([`Course::waits_for_their_word`]). Red if B leaves the place to A by its own list.
#[test]
fn what_whoever_was_to_say_it_lacks_stays_as_it_is_here() {
    let (_, mut b) = a_minute_apart();
    b.noted.with(was_in(7, s(104.0), 2));
    b.noted.scripts.push((cell(7), [1; 32], Span::new(s(100.0), None)));
    let mut a = a_with_script_place();
    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A, B], (0.0, 2.0), &|_| a.gives()));
    assert!(j.work.contains_key(&cell(7)), "it tests nothing: {j:?}");
    c.did(j.id, Did::Cant, at(2.0));
    assert_eq!(c.waits_for_their_word(), &[A].into());
    a.away.clear();
    a.noted = all_of([a_minute_apart().0.noted, Noted { lacks: [cell(7)].into(), ..Noted::default() }]);
    let j = job(&go(&mut c, &b, &[A, B], (2.0, 40.0), &|_| a.gives()));
    assert!(c.waits_for_their_word().is_empty() && j.fetch.contains(&cell(5)), "{j:?}");
    assert!(!j.fetch.contains(&cell(7)) && j.right.get(&cell(7)) != Some(&Side::B), "{j:?}");
    let says = !j.one_stays.contains(&cell(7)) || j.keeps.contains(&cell(7));
    assert!(
        says && (j.work.contains_key(&cell(7)) || j.keeps.contains(&cell(7))),
        "it is worked out, or whoever keeps it says so: {j:?}"
    );
    // Nor can that be worked out: A has nothing to say of it, so nobody is waited for.
    c.did(j.id, Did::Cant, at(40.0));
    assert!(c.waits_for_their_word().is_empty());
    let j = job(&go(&mut c, &b, &[A, B], (40.0, 42.0), &|_| a.gives()));
    assert_eq!((&j.keeps, j.right.get(&cell(7))), (&[cell(7)].into(), Some(&Side::A)), "{j:?}");
}

/// A in [`a_minute_apart`], which also did something in cell 7, as it was before anything of B's was in.
fn a_with_script_place() -> Pc {
    let mut a = a_minute_apart().0;
    a.noted.with(was_in(7, s(103.0), 1));
    a
}

/// `c`'s job `j` is worked out and goes in at second `t`. What its machine then says stays at it.
fn goes_in(c: &mut Course, here: &mut Pc, there: &Pc, j: &Job, t: f64) -> Kept {
    c.did(j.id, Did::Worked, at(t));
    let put = job_to_put_in(&go(c, here, &[A, B], (t, t + 1.0), &|_| there.gives()));
    here.take_in(&put.take.whole, &put.take.runs, put.as_of);
    c.did(put.id, Did::Swapped, at(t + 1.0));
    let dos = go(c, here, &[A, B], (t + 1.0, t + 3.0), &|_| there.gives());
    let said = dos.iter().find_map(|d| if let Do::Stays { kept, .. } = d { Some(kept.clone()) } else { None });
    said.unwrap_or_else(|| panic!("it says nothing: {dos:?}"))
}

/// (@world-chunks, @engine-architect; case 45) B got no notes of A's, and so takes the place in which A was for disputed, in which B did something and a script lies. A has no quarrel about it: they did
/// nothing there. A's version is the one that stays. B waits, instead of leaving to A what A leaves to B, and in the end only fetches what both did something in. Red if B
/// goes by its own list.
#[test]
fn whoever_got_the_notes_too_late_gives_up_no_more_than_the_other_says() {
    let (mut a, mut b) = a_minute_apart();
    a.noted = was_in(5, s(102.0), 1);
    b.noted.with(was_in(1, s(104.0), 2));
    b.noted.scripts.push((cell(1), [1; 32], Span::new(s(100.0), None)));
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &|_| b.gives()));
    assert_eq!((j.right.get(&cell(1)), j.one_stays.len()), (Some(&Side::B), 0), "A has no quarrel about it: {j:?}");

    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A, B], (0.0, 20.0), &|_| None));
    assert!(j.work.contains_key(&cell(1)) && c.counts.blind == 1, "it tests nothing: {j:?}");
    c.did(j.id, Did::Cant, at(20.0));
    assert_eq!((c.counts.left_to_them, c.waits_for_their_word()), (1, &[A].into()), "it waits for A");
    a.away.clear();
    let j = job(&go(&mut c, &b, &[A, B], (20.0, 70.0), &|_| a.gives()));
    // What B did in the place that A never named is still there: it goes by B's version, for both.
    assert_eq!((j.right.get(&cell(1)), &j.fetch), (Some(&Side::A), &[cell(5)].into()), "{j:?}");
    assert!(j.one_stays.is_empty() && j.work.is_empty(), "{j:?}");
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

/// B's machine can't say what it did. That is waited for, and then it counts as everything where its player was, as for anybody else: nothing is put in
/// as if B had done nothing. Red with nothing noted where it can't say.
#[test]
fn a_machine_that_can_t_say_what_it_did_doesn_t_say_that_it_was_nothing() {
    let (a, mut b) = a_minute_apart();
    b.cant_say = true;
    let from_a = |what: &ApartOf| (what.of == A).then(|| (a.holds().expect("known"), a.noted.clone()));
    let mut c = course(B);
    let waits = go(&mut c, &b, &[A], (165.0, 174.0), &from_a);
    assert!(!waits.iter().any(|d| matches!(d, Do::Work(_) | Do::PutIn(_))), "{waits:?}");
    job(&go(&mut c, &b, &[A], (174.0, 190.0), &from_a));
    assert_eq!(c.counts.blind, 1);
    // It can after all, before that time is over.
    let mut c = course(B);
    go(&mut c, &b, &[A], (165.0, 168.0), &from_a);
    b.cant_say = false;
    let right = job(&go(&mut c, &b, &[A], (168.0, 170.0), &from_a));
    assert_eq!(
        (right.work.keys().collect::<Vec<_>>(), c.counts.blind),
        (vec![&cell(5)], 0),
        "both did something there"
    );
}

/// (@chunks-reviewer) A's notes begin after the parting, since it had put its world together with somebody's, or came only then. What was done on its side
/// before that nobody names, so all counts where A was, and where C was, who did something there and has left. B fetches both places. If A noted all of
/// it, or came later than its notes begin and C is still named by somebody, only what is noted counts. Red with such notes taken for all there was. Where A came only
/// after its notes begin these say what was done, so place 1 doesn't count if A was in place 7 before. Red with all places of A's counted.
#[test]
fn notes_that_begin_after_the_parting_don_t_say_that_nothing_was_done_before() {
    let away = [away(A, 100.0, 158.0), away(C, 100.0, None)];
    let mut b = pc(3, &away, 165.0);
    b.noted = was_in(2, s(100.0), 2);
    let mut a = pc(3, &[self::away(B, 100.0, 160.0)], 165.0);
    a.noted = was_in(5, s(140.0), 1);
    let of_b = |b: &Pc, a: &Pc| {
        let mut c = course(B);
        let j = job(&go(&mut c, b, &[A], (165.0, 167.0), &|_| a.gives()));
        assert_eq!((j.apart, j.as_of), (Frame(100 * HZ + 1), Some(s(158.0))));
        (j.fetch, c.counts.begun_late, c.counts.blind)
    };
    a.noted.since = s(100.0);
    assert_eq!(of_b(&b, &a), ([cell(5)].into(), 0, 0), "it noted all of it");
    a.noted.since = s(130.0);
    assert_eq!(of_b(&b, &a), ([cell(1), cell(3), cell(5)].into(), 1, 0));
    b.was_in.insert(A, (7, s(135.0)));
    assert_eq!(of_b(&b, &a), ([cell(3), cell(5), cell(7)].into(), 1, 0), "in place 1 only since 135 s");
    b.was_in.clear();

    // B's own notes begin too late. So it can't say that A alone was in place 2, where B's player was.
    b.noted = Noted { since: s(130.0), ..was_in(5, s(140.0), 2) };
    a.noted = all_of([was_in(1, s(100.0), 1), was_in(2, s(110.0), 1)]);
    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A], (165.0, 167.0), &|_| a.gives()));
    assert_eq!((j.work.contains_key(&cell(2)), j.fetch), (true, [cell(1)].into()));
}

/// (Case 45, `l45-925a`) B lost A two seconds later than C did, and has noted all since then. So B lacks nothing in its notes for the time apart from A, and none of the places counts in which it was before that. Red with the
/// first action looked at that C lacks: B has it, and A too, and still everything counted in which either of them had ever been.
#[test]
fn what_a_third_one_lacks_from_before_two_parted_says_nothing_of_their_notes() {
    let mut b = pc(3, &[away(A, 102.0, 158.0)], 165.0);
    b.noted = Noted { since: s(102.0), ..was_in(5, s(140.0), 2) };
    let mut a = pc(3, &[away(B, 102.0, 160.0), away(C, 102.0, 160.0)], 165.0);
    a.noted = Noted { since: s(102.0), ..was_in(6, s(140.0), 1) };
    let mut c = pc(3, &[away(A, 100.0, 158.0)], 165.0);
    c.noted = Noted { since: s(100.0), ..was_in(4, s(140.0), 3) };
    let mut of_b = course(B);
    let given = |what: &ApartOf| if what.of == A { a.gives() } else { c.gives() };
    let j = job(&go(&mut of_b, &b, &[A, C], (165.0, 167.0), &given));
    assert_eq!((j.theirs, j.parted), (vec![now_of(A)], Frame(102 * HZ + 1)), "it tests nothing");
    assert_eq!((of_b.counts.begun_late, j.fetch), (0, [cell(6)].into()));
}

/// (@provenance-eng, case 44; @chunks-reviewer) A's notes begin 30 s after the parting, and place 1, where A was all the time, counts. Not if it is empty by A's notes and by those of B, who was there too and
/// noted all since they parted: then it was empty as they did. If B notes that something lies or lay there, if A names nothing of it, or if B noted all no more than A, it counts. Red with every place of A's counted, ten
/// thousand for somebody who only stands there.
#[test]
fn a_place_that_was_empty_all_the_time_doesn_t_count_for_whoever_noted_only_the_rest() {
    let empty = |x: i128, from: Frame| Noted {
        present: vec![(cell(x), Span::new(from, None))],
        now: [(cell(x), Noted::nothing())].into(),
        ..Noted::default()
    };
    let mut b = pc(2, &[away(A, 100.0, 158.0)], 165.0);
    let mut a = pc(2, &[away(B, 100.0, 160.0)], 165.0);
    let counts = |a: &Pc, b: &Pc| {
        let job = |me: MemberKey, here: &Pc, there: &Pc| {
            let with = if me == A { B } else { A };
            job(&go(&mut course(me), here, &[with], (165.0, 167.0), &|_| there.gives()))
        };
        let [of_a, of_b] = [job(A, a, b), job(B, b, a)];
        assert_eq!(
            of_a.disputed.keys().collect::<Vec<_>>(),
            of_b.disputed.keys().collect::<Vec<_>>(),
            "both find the same"
        );
        of_b.disputed.contains_key(&cell(1)) || of_b.fetch.contains(&cell(1))
    };
    // Something for both to work out, so that there is a job.
    let more = [was_in(5, s(140.0), 1), was_in(5, s(140.0), 2)];
    let (says, late) = (all_of([empty(1, s(130.0)), more[0].clone()]), s(130.0));
    a.noted = Noted { since: late, ..says.clone() };
    b.noted = all_of([empty(1, s(95.0)), more[1].clone()]);
    assert!(!counts(&a, &b), "empty for both all the time");
    a.noted = Noted { since: late, ..more[0].clone() };
    assert!(counts(&a, &b), "A doesn't say what is there");
    a.noted = Noted { since: late, ..says };
    b.noted.now.insert(cell(1), Hash([2; 32]));
    assert!(counts(&a, &b), "something lies there for B");
    b.noted = all_of([empty(1, s(95.0)), more[1].clone()]);
    b.noted.lay.insert(ObjectId::NONE, vec![(s(100.0), Some(cell(1))), (s(110.0), Some(cell(5)))]);
    assert!(counts(&a, &b), "something lay there for a while");
    b.noted = Noted { since: late, ..all_of([empty(1, late), more[1].clone()]) };
    assert!(counts(&a, &b), "nobody noted what was there as they parted");
}

/// (Case 45, `l45-1047a`, `l46-1046a`; @chunks-reviewer, @engine-architect) A was away from B and C for a minute, and nobody gives notes of C: their game crashed meanwhile and they are back in a new one, or they say that they have
/// none. B had all that C did and has noted all since they parted, so what came of it is in B's notes, and none of C's places counts by itself. All of them count, as ever, if B's notes begin later, or if B lacks what C did last
/// and somebody else of their side has it: then nobody noted what came of that. If A has it, that is in A's notes; if nobody has, nothing came of it yet, and C is a side of its own until they are joined. Red with C's places counted in any case, which was the whole domain.
#[test]
fn whoever_gave_no_notes_counts_with_no_place_if_somebody_of_their_side_noted_all() {
    for crashed in [true, false] {
        let anew = |p: Pc| if crashed { p.comes_anew(C, 110.0, 120.0) } else { p };
        let mut a = anew(pc(3, &[away(B, 100.0, 158.0), away(C, 100.0, 158.0)], 165.0));
        a.noted = was_in(5, s(100.0), 1);
        let mut b = anew(pc(3, &[away(A, 100.0, 158.0)], 165.0));
        b.noted = Noted { since: s(95.0), ..was_in(6, s(140.0), 2) };
        let counts = |a: &Pc, b: &Pc| {
            let given = |what: &ApartOf| match (what.of, what.old) {
                (B, None) => b.gives(),
                (C, None) if crashed => Some((b.holds()?, Noted { since: s(120.0), ..Noted::default() })),
                _ => None,
            };
            let mut c = course(A);
            let j = job(&go(&mut c, a, &[A, B, C], (165.0, 168.0), &given));
            // Of a game all of whose actions this one has in its own world nobody is asked.
            assert!(c.counts.blind > 0 || !a.away.iter().any(|w| w.who == C));
            assert!(j.disputed.contains_key(&cell(6)) || j.fetch.contains(&cell(6)), "{j:?}");
            assert!(j.theirs.contains(&now_of(B)), "it is about B: {j:?}");
            // C's game of that time is of B's side only if B has all that it did and A hasn't.
            let lacks = |pc: &Pc| pc.away.iter().any(|w| w.who == C);
            let with_b = j.theirs.iter().any(|w| w.who == C && w.old.is_some() == crashed);
            assert_eq!(with_b, lacks(a) && !lacks(b), "{:?}", j.theirs);
            j.disputed.contains_key(&cell(3)) || j.fetch.contains(&cell(3))
        };
        assert!(!counts(&a, &b), "B noted what came of it, crashed {crashed}");
        let late = Pc { noted: Noted { since: s(130.0), ..b.noted.clone() }, ..b.clone() };
        assert!(counts(&a, &late), "B's notes begin later, crashed {crashed}");
        let mut lacks = b.clone();
        lacks.away.push(away(C, 105.0, (!crashed).then_some(158.0)));
        // What C did last is in neither world then, so nothing came of it here, whether that game has ended or not. It stays a side of its own, whose places all count as soon as it is joined.
        assert!(!counts(&a, &lacks), "B lacks what C did last, crashed {crashed}");
        // But A may have it, if they missed only B (@engine-architect). Then what came of it is in A's notes. (If those begin later, C's places should count and don't: whoever is back in a new game isn't
        // looked for among those who are gone, in `begun_late`. Known gap, older than this.)
        if crashed {
            let mut has = anew(pc(3, &[away(B, 100.0, 158.0)], 165.0));
            has.noted = Noted { since: s(95.0), ..was_in(5, s(100.0), 1) };
            assert!(!counts(&has, &lacks), "A noted what came of it");
            // The last thing C did in that game may be stamped for the last frame there is. Red with the frame after it as the end of that game: A's stops.
            let wild = |p: &Pc| {
                let mut p = p.clone();
                p.away.iter_mut().filter(|w| w.who == C).for_each(|w| w.to = None);
                *p.chains.get_mut(&chain(C, 0)).expect("C's").1.last_mut().expect("some") = Frame(u64::MAX);
                p
            };
            assert!(!counts(&wild(&a), &wild(&lacks)), "it is as without it");
        }
    }

    // C crashed as A came back, and is in a new game, whose world is D's. B is one side with the two though it lacks what C did in the last seconds: it noted all, and D, who has that, only the rest. So nobody noted what
    // came of it. Red with it asked of the side as a whole.
    let all = [away(B, 110.0, 158.0), away(C, 110.0, 158.0), away(D, 110.0, 158.0)];
    let four = |away: &[Away]| pc(4, away, 165.0).comes_anew(C, 158.0, 160.0);
    let a = Pc { noted: was_in(5, s(110.0), 1), ..four(&all) };
    let counts = |lacks: bool, since: f64| {
        let mut b = four(&[away(A, 110.0, 158.0)]);
        b.noted = Noted { since: s(95.0), ..was_in(6, s(140.0), 2) };
        let old = chain(C, 0);
        b.here.extend(lacks.then(|| (old, b.count(&old) - 2)));
        let mut d = four(&[away(A, 110.0, 158.0)]);
        d.noted = Noted { since: s(since), ..was_in(7, s(140.0), 4) };
        let given = |what: &ApartOf| match (what.of, what.old) {
            (B, None) => b.gives(),
            (C, None) => Some((d.holds()?, Noted { since: s(160.0), ..Noted::default() })),
            (D, None) => d.gives(),
            _ => None,
        };
        let mut c = course(A);
        let j = job(&go(&mut c, &a, &[A, B, C, D], (165.0, 168.0), &given));
        assert!([B, C, D].iter().all(|w| j.theirs.contains(&now_of(*w))), "it tests nothing: {:?}", j.theirs);
        j.disputed.contains_key(&cell(3)) || j.fetch.contains(&cell(3))
    };
    assert!(!counts(false, 130.0), "B had all of it");
    assert!(counts(true, 130.0), "whoever had all of it noted only the rest");
    assert!(!counts(true, 95.0), "D had all of it, and noted all");
}

/// C comes back, and only B is there, who came at 102 s. A, who was there before, has left. B did nothing before, so only B's notes count for them; but what A
/// did nobody noted. With A still there and all of it noted, only that counts. Red with B counted everywhere they were.
#[test]
fn whoever_only_came_later_did_nothing_before() {
    let mut a = pc(3, &[away(C, 100.0, 104.0)], 108.0);
    a.noted = was_in(5, s(100.0), 1);
    a.chains.get_mut(&chain(B, 0)).expect("B's").1.retain(|f| *f >= s(102.0));
    let b = Pc { noted: Noted { since: s(102.0), ..was_in(6, s(103.0), 2) }, ..a.clone() };
    let mut mine = pc(3, &[away(A, 100.0, 104.0), away(B, 100.0, 104.0)], 108.0);
    mine.chains = a.chains.clone();
    mine.noted = was_in(3, s(100.0), 3);
    let given = |what: &ApartOf| if what.of == B { b.gives() } else { a.gives() };
    for (with, fetch, begun_late) in [(vec![B], vec![cell(1), cell(6)], 1), (vec![A, B], vec![], 0)] {
        let mut c = course(C);
        let j = job(&go(&mut c, &mine, &with, (108.0, 112.0), &given));
        assert_eq!(
            (j.as_of.is_some(), j.fetch.iter().copied().collect::<Vec<_>>()),
            (begun_late > 0, fetch),
            "{with:?}"
        );
        assert_eq!((c.counts.begun_late, c.counts.blind), (begun_late, 0));
    }
}

/// C was away from 50 s on, in place 5 until 70 s. B has joined C since, and C has left; A never got to it. Then A and B miss each other from 150 s to 168 s,
/// and A does something in place 5.
fn one_lacks_what_the_other_one_joined() -> (Pc, Pc) {
    let mut a = pc(3, &[away(C, 50.0, None), away(B, 150.0, 170.0)], 175.0);
    a.noted = all_of([was_in(1, s(50.0), 1), was_in(5, s(160.0), 1)]);
    a.was_in.insert(C, (5, s(70.0)));
    let mut b = pc(3, &[away(A, 150.0, 168.0)], 175.0);
    b.noted = Noted { since: s(150.0), ..was_in(2, s(150.0), 2) };
    b.shared = s(150.0);
    b.was_in = a.was_in.clone();
    (a, b)
}

/// (@chunks-reviewer) All that anybody did before 150 s is in B's world, and A lacks what C did. Both sort by the same frame, and find the same places that both
/// sides did something in: place 5 too, where C was before A. A works that out from when C went away, and B only from when it lost A. Red on B with
/// only what it held back itself looked at, and with what it still has in memory of C, which no longer names the time in place 5: then that was A's
/// alone, without what C had done there.
#[test]
fn whoever_has_joined_somebody_sees_what_the_other_one_lacks_of_it() {
    let (a, b) = one_lacks_what_the_other_one_joined();
    for (me, here, there, from) in [(A, &a, &b, Frame(50 * HZ + 3)), (B, &b, &a, s(150.0))] {
        let mut c = course(me);
        let with = if me == A { B } else { A };
        let j = job(&go(&mut c, here, &[with], (175.0, 180.0), &|_| there.gives()));
        assert_eq!((j.parted, j.apart, j.as_of), (Frame(50 * HZ + 3), from, Some(s(168.0))), "{me:?}");
        assert_eq!(j.disputed.keys().collect::<Vec<_>>(), [&cell(5)], "{me:?}");
        assert_eq!((j.begins_alone(), j.elsewhere.len()), (me == B, 0), "{me:?}");
        assert!(j.disputed.values().all(|(f, base)| *f >= from && *base == Base::Common), "{me:?}: {:?}", j.disputed);
        assert_eq!((c.counts.begun_late, c.counts.blind), (1, 0), "{me:?}");
    }
}

/// (@chunks-reviewer) As above, and B's player came to place 5 only after the two had missed each other: B has no state of its own to begin with, and what A
/// has of that time lacks what C did. So B fetches the place, and A works it out, though it is B's player who is there now. Then A says that something
/// went from there to place 2, which B worked out, and to 6. So B fetches these two as well. Red with B beginning from what A has, with A leaving
/// it to whoever is there, and with B putting in what it made of place 2.
#[test]
fn whoever_has_no_state_of_its_own_to_begin_with_leaves_a_place_to_the_others() {
    let (mut a, mut b) = one_lacks_what_the_other_one_joined();
    a.noted.with(was_in(2, s(161.0), 1));
    a.not_mine = [cell(2), cell(5)].into();
    b.came_later = [cell(5)].into();
    let of = |j: &Job| (j.work.keys().copied().collect::<BTreeSet<_>>(), j.fetch.clone(), j.elsewhere.clone());
    let cells = |all: &[i128]| -> BTreeSet<CellKey> { all.iter().map(|x| cell(*x)).collect() };
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[B], (175.0, 180.0), &|_| b.gives()));
    assert_eq!((j.work.contains_key(&cell(5)), j.fetch.contains(&cell(5)), j.elsewhere.len()), (true, false, 0));

    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A], (175.0, 180.0), &|_| a.gives()));
    assert_eq!((of(&j).0, of(&j).2, j.fetch.contains(&cell(5))), (cells(&[2]), cells(&[5]), true));
    assert_eq!(j.disputed.keys().copied().collect::<BTreeSet<_>>(), cells(&[2, 5]));
    c.did(j.id, Did::Worked, at(180.0));
    c.heard(A, j.as_of.expect("a small world"), Some(vec![reached(&[2, 5], &[6])]), at(180.0));
    let others = |dos: Vec<Do>| -> Vec<Do> { dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect() };
    let j = job(&others(alone(&mut c, &b, &[A], (180.0, 182.0))));
    assert_eq!((of(&j).0, of(&j).2), (cells(&[]), cells(&[2, 5])));
    assert!(j.fetch.is_superset(&cells(&[2, 5, 6])), "{:?}", j.fetch);
    c.did(j.id, Did::Worked, at(182.0));
    let put = job_to_put_in(&others(alone(&mut c, &b, &[A], (182.0, 183.0))));
    assert_eq!((of(&put), put.reached), (of(&j), vec![reached(&[2, 5], &[6])]));
}

/// (Found on the way to that) What A holds back of C lies more than 70 s back by the time the two are put together, and C has gone on since, so what came
/// after it has left memory. It still counts as what C did and A lacks. Red with everything up to where memory begins taken for what all have.
#[test]
fn what_is_held_back_for_long_still_goes_in_when_what_came_after_it_has_left_memory() {
    let mut a = pc(3, &[away(C, 50.0, 60.0)], 175.0);
    a.noted = was_in(1, s(50.0), 1);
    let mut b = pc(3, &[], 175.0);
    b.noted.since = Noted::NEVER;
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[B, C], (175.0, 180.0), &|_| b.gives()));
    assert_eq!((j.apart, taken(&a, &j.take, C, (50.0, 60.0))), (Frame(50 * HZ + 3), 10));
}

/// A side whose only member can't say what it did, and who has left it is named, too. Red with that one taken for somebody who noted all of it.
#[test]
fn whoever_can_t_say_what_they_did_can_t_say_what_others_did_either() {
    let mut a = pc(3, &[away(B, 100.0, 160.0)], 165.0);
    a.cant_say = true;
    let mut b = pc(3, &[away(A, 100.0, 158.0), away(C, 100.0, None)], 165.0);
    b.noted = was_in(3, s(120.0), 2);
    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[B], (165.0, 190.0), &|_| b.gives()));
    assert_eq!(j.disputed.keys().collect::<Vec<_>>(), [&cell(3)], "C was there on A's side, and has left");
}

/// (Found by @voice-eng's question) A missed B for a minute, and B never missed A: so B has everything in and noted nothing. All where B was is fetched
/// from there. After a short time it goes in as late actions as ever. Red with no notes taken for nothing done: then A kept all as it was.
#[test]
fn whoever_never_missed_anybody_noted_nothing_and_did_something() {
    for (parted, short) in [(100.0, false), (157.0, true)] {
        let mut a = pc(2, &[away(B, parted, 160.0)], 162.0);
        a.noted = was_in(1, s(parted), 1);
        let mut b = pc(2, &[], 162.0);
        b.noted.since = Noted::NEVER;
        let mut c = course(A);
        let j = job(&go(&mut c, &a, &[B], (162.0, 164.0), &|_| b.gives()));
        assert_eq!((j.as_of.is_none(), j.fetch.contains(&cell(2))), (short, !short), "{j:?}");
        assert_eq!((c.counts.short, c.counts.blind), (u64::from(short), 0));
    }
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
    let places: Vec<i128> = (10..).take(FEW + 1).collect();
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
    assert_eq!(sizes, [1, 2, 3, FEW + 2]);
}

/// (@chunks-reviewer) B leaves place 5 to A, as above. In A's small world something goes from there to 6, where only B did anything, and of which A has an older
/// copy. So A works 6 out too and names it, and B fetches it: it is in one world, and only one of the two gets it from the other. Of a word that only says that
/// something came to 6, B keeps its own. And if A never had 6, nobody has what went there, and that is counted; not if A can't say it yet. Red with 6 left as B's alone on
/// A's side: then each fetched it from the other, and it was gone from both. If C is in 6 and B only beside it, B fetches it as well: red where only those who
/// work it out hear that it was taken over.
#[test]
fn what_something_came_to_from_a_place_that_was_left_to_others_is_taken_over() {
    let (a, mut b) = one_lacks_what_the_other_one_joined();
    b.noted = Noted { since: s(150.0), ..all_of([was_in(2, s(150.0), 2), was_in(6, s(161.0), 2)]) };
    b.came_later = [cell(5)].into();
    b.had.insert((B, cell(6)), s(161.0));
    let others = |dos: Vec<Do>| -> Vec<Do> { dos.into_iter().filter(|d| !matches!(d, Do::Say { .. })).collect() };
    let paths = || vec![BTreeSet::from([cell(5), cell(6)])];
    let mut said = Vec::new();
    for never_had in [false, true] {
        let mut a = a.clone();
        if never_had {
            a.came_later = [cell(6)].into();
        }
        let mut c = course(A);
        let j = job(&go(&mut c, &a, &[B], (175.0, 180.0), &|_| b.gives()));
        assert!(j.takes_over && j.work.contains_key(&cell(5)) && j.fetch.contains(&cell(6)), "{j:?}");
        let mut id = j.id;
        if !never_had {
            c.went(id, paths());
            c.did(id, Did::Worked, at(180.0));
            let j = job(&others(alone(&mut c, &a, &[B], (180.0, 181.0))));
            assert!(j.work.contains_key(&cell(6)) && !j.fetch.contains(&cell(6)) && !j.right.contains_key(&cell(6)));
            id = j.id;
        }
        c.went(id, paths());
        c.did(id, Did::Worked, at(181.0));
        c.heard(B, j.as_of.expect("a small world"), Some(vec![]), at(181.0));
        let dos = alone(&mut c, &a, &[B], (181.0, 183.0));
        said.extend(dos.iter().find_map(|d| if let Do::Say { went, .. } = d { went.clone() } else { None }));
        let put = job_to_put_in(&others(dos));
        assert_eq!((put.nowhere.len(), put.fetch.contains(&cell(6))), (usize::from(never_had), never_had));
        c.did(put.id, Did::Swapped, at(183.0));
        assert_eq!(c.counts.nowhere, u64::from(never_had));
    }
    assert_eq!(said, [vec![reached(&[5, 6], &[])], vec![reached(&[5], &[6])]]);

    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[B], (175.0, 180.0), &|_| b.gives()));
    c.went(j.id, paths());
    c.did(j.id, Did::Worked, at(180.0));
    c.heard(B, j.as_of.expect("a small world"), Some(vec![]), at(180.0));
    let cant = Pc { cant_begin: true, ..a.clone() };
    assert_eq!(job_to_put_in(&others(alone(&mut c, &cant, &[B], (180.0, 182.0)))).nowhere, [].into());

    let all =
        said.into_iter().zip([true, false]).flat_map(|(went, own)| [(went.clone(), own, false), (went, true, true)]);
    for (went, fetches, c_is_there) in all {
        let mut b = b.clone();
        if c_is_there {
            b.not_mine = [cell(5), cell(6)].into();
        }
        let mut c = course(B);
        let j = job(&go(&mut c, &b, &[A], (175.0, 180.0), &|_| a.gives()));
        assert!(j.elsewhere.contains(&cell(5)) && j.right[&cell(6)] == Side::A, "{j:?}");
        c.did(j.id, Did::Worked, at(180.0));
        c.heard(A, j.as_of.expect("a small world"), Some(went), at(180.0));
        let j = match &others(alone(&mut c, &b, &[A], (180.0, 182.0)))[..] {
            [Do::Work(j) | Do::PutIn(j)] => j.clone(),
            dos => panic!("{dos:?}"),
        };
        assert_eq!((j.fetch.contains(&cell(5)), j.fetch.contains(&cell(6))), (true, fetches));
        assert!(!j.work.contains_key(&cell(6)));
    }
}

/// (Case 44, 718, @provenance-eng) B begins alone, and the plan has it work out place 5. Its small world finds that it can't begin there: no state that both sides have has it here. So the place is for A, who is
/// asked for it, and B plans anew at once and without it. If that is said of the same place again, it rests like any other that came to nothing. Red with the same plan made again each time, and
/// with nothing planned before the rest is over.
#[test]
fn what_a_return_can_t_begin_with_here_is_left_to_the_others_at_once() {
    let (a, b) = one_lacks_what_the_other_one_joined();
    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A], (175.0, 180.0), &|_| a.gives()));
    assert!(j.begins_alone() && j.work.contains_key(&cell(5)) && j.elsewhere.is_empty(), "it tests nothing");
    c.cant_begin(j.id, [cell(5)].into(), at(180.0));
    let again = job(&go(&mut c, &b, &[A], (180.0, 185.0), &|_| a.gives()));
    assert_eq!((again.parted, again.apart, again.id == j.id), (j.parted, j.apart, false));
    assert!(!again.work.contains_key(&cell(5)) && again.elsewhere == [cell(5)].into(), "{again:?}");
    assert!(again.fetch.contains(&cell(5)) && again.disputed.contains_key(&cell(5)));
    // It can't be left any more than that.
    c.cant_begin(again.id, [cell(5)].into(), at(185.0));
    assert!(go(&mut c, &b, &[A], (185.0, 190.0), &|_| a.gives()).is_empty());
}

/// The same with a place that this machine works out for all: nobody else would. It stays, and begins with whatever anybody has of it. Red with it left to the others.
#[test]
fn what_nobody_else_works_out_begins_with_what_there_is() {
    let mut a = pc(2, &[away(B, 150.0, 168.0)], 175.0);
    a.noted = Noted { since: s(155.0), ..was_in(5, s(161.0), 1) };
    a.shared = s(155.0);
    a.came_later = [cell(5)].into();
    let mut b = pc(2, &[away(A, 150.0, 168.0)], 175.0);
    b.noted = Noted { since: s(152.0), ..was_in(5, s(161.0), 2) };
    b.shared = s(152.0);
    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A], (175.0, 180.0), &|_| a.gives()));
    let is_mine = |j: &Job| j.for_all.contains(&cell(5)) && j.elsewhere.is_empty();
    assert!(j.begins_alone() && is_mine(&j) && j.work[&cell(5)].1 == Base::Common, "it tests nothing: {j:?}");
    c.cant_begin(j.id, [cell(5)].into(), at(180.0));
    let again = job(&go(&mut c, &b, &[A], (180.0, 185.0), &|_| a.gives()));
    assert!(is_mine(&again) && again.work[&cell(5)].1 == Base::Nobody, "{again:?}");
}

/// (Case 44, 721, @engine-architect) A and B were both in place 5 while they missed each other, and what lies there was a guess for both as they parted: C had it, who was there before them. Both sides' states go
/// back to the parting, so the small world says it, and not the plan. Then A leaves the place to C and fetches it, and works out the rest. Red with it worked out again, and with it taken by whoever has the
/// smaller key.
#[test]
fn what_is_a_guess_for_both_is_left_to_whoever_was_there_before() {
    let mut a = pc(3, &[away(B, 150.0, 168.0)], 175.0);
    a.noted = all_of([was_in(5, s(160.0), 1), was_in(6, s(160.0), 1)]);
    a.was_in.insert(C, (5, s(200.0)));
    let mut b = pc(3, &[away(A, 150.0, 168.0), away(C, 150.0, 168.0)], 175.0);
    b.noted = all_of([was_in(5, s(161.0), 2), was_in(6, s(161.0), 2)]);
    b.was_in = a.was_in.clone();
    let mut c = course(A);
    let answers = |what: &ApartOf| if what.of == B { b.gives() } else { a.gives() };
    let j = job(&go(&mut c, &a, &[B, C], (175.0, 180.0), &answers));
    assert!(!j.begins_alone() && [5, 6].iter().all(|x| j.work.contains_key(&cell(*x))), "it tests nothing: {j:?}");
    c.cant_begin(j.id, [cell(5)].into(), at(180.0));
    let again = job(&go(&mut c, &a, &[B, C], (180.0, 185.0), &answers));
    assert_eq!(again.elsewhere, [cell(5)].into());
    assert!(again.fetch.contains(&cell(5)) && !again.work.contains_key(&cell(5)) && again.for_all.is_empty());
    assert!(again.work.contains_key(&cell(6)) && again.disputed.contains_key(&cell(5)), "{again:?}");
}

/// The same with nobody else: exactly one of the two works it out, with whatever there is, and the other one leaves it to them. Red with both leaving it.
#[test]
fn what_is_a_guess_for_everybody_is_worked_out_by_one() {
    let mut a = pc(2, &[away(B, 150.0, 168.0)], 175.0);
    a.noted = was_in(5, s(160.0), 1);
    let mut b = pc(2, &[away(A, 150.0, 168.0)], 175.0);
    b.noted = was_in(5, s(161.0), 2);
    let mine = [(A, &a, &b, B), (B, &b, &a, A)].map(|(me, here, there, other)| {
        let mut c = course(me);
        let j = job(&go(&mut c, here, &[other], (175.0, 180.0), &|_| there.gives()));
        assert!(!j.begins_alone() && j.work.contains_key(&cell(5)), "it tests nothing: {j:?}");
        c.cant_begin(j.id, [cell(5)].into(), at(180.0));
        let again = job(&go(&mut c, here, &[other], (180.0, 185.0), &|_| there.gives()));
        let mine = again.for_all.contains(&cell(5));
        assert_eq!(again.work.get(&cell(5)).map(|(_, base)| *base), mine.then_some(Base::Nobody), "{me:?}");
        assert_eq!(again.elsewhere.contains(&cell(5)), !mine, "{me:?}");
        mine
    });
    assert_eq!(mine.iter().filter(|m| **m).count(), 1, "{mine:?}");
}

/// (@chunks-reviewer) The same with both in the place since long before they parted: whoever came there first works it out, whatever their key, and both machines find the same one. Red with the key deciding.
#[test]
fn of_two_who_were_there_the_first_one_works_it_out() {
    for first in [A, B] {
        let mut a = pc(2, &[away(B, 150.0, 168.0)], 175.0);
        a.noted = was_in(5, s(160.0), 1);
        a.came = [A, B].map(|who| ((who, cell(5)), s(if who == first { 50.0 } else { 100.0 }))).into();
        let mut b = pc(2, &[away(A, 150.0, 168.0)], 175.0);
        b.noted = was_in(5, s(161.0), 2);
        b.came = a.came.clone();
        for (me, here, there, other) in [(A, &a, &b, B), (B, &b, &a, A)] {
            let mut c = course(me);
            let j = job(&go(&mut c, here, &[other], (175.0, 180.0), &|_| there.gives()));
            c.cant_begin(j.id, [cell(5)].into(), at(180.0));
            let again = job(&go(&mut c, here, &[other], (180.0, 185.0), &|_| there.gives()));
            assert_eq!(again.work.contains_key(&cell(5)), me == first, "{me:?} of {first:?}: {again:?}");
        }
    }
}

/// A guess is found only as it is to be put in. Then it is planned anew too, and at once. If nothing of it is worked out here, it rests like any other that came to nothing. Red with the first one resting, and
/// with the second one still being put in for good.
#[test]
fn what_is_found_as_it_goes_in_is_planned_anew() {
    for (x, anew) in [(5, true), (9, false)] {
        let mut a = pc(2, &[away(B, 150.0, 168.0)], 175.0);
        a.noted = was_in(5, s(160.0), 1);
        let mut b = pc(2, &[away(A, 150.0, 168.0)], 175.0);
        b.noted = was_in(5, s(161.0), 2);
        let mut c = course(A);
        let j = job(&go(&mut c, &a, &[B], (175.0, 180.0), &|_| b.gives()));
        c.did(j.id, Did::Worked, at(180.0));
        let j = job_to_put_in(&go(&mut c, &a, &[B], (180.0, 190.0), &|_| b.gives()));
        assert!(c.is_putting_in());
        c.cant_begin(j.id, [cell(x)].into(), at(190.0));
        assert!(!c.is_putting_in());
        assert_eq!(go(&mut c, &a, &[B], (190.0, 195.0), &|_| b.gives()).len(), usize::from(anew), "{x}");
    }
}

/// (Case 44, @provenance-eng) A loses B and C at 150 s, for 18 s. A is in place 5 meanwhile and B in place 6 next to it, and each does something in both. Nobody has notes and states from the parting on, and
/// each has them from another step. In place 5 only B has a state to begin with, in place 6 only A. All three find by the notes and the signed actions alone that of these two B begins first: B works out both, place
/// 6 from whatever anybody has of it, and the others leave what they can't begin. Two that begin at once: A, on the side that did the first thing the two don't share. C is far away and has neither place, so it isn't
/// up to C, also where C begins before both (@diverge-eng). If B has it all from the parting on, everything is as ever. Red without the rule: B leaves place 6 to the others, as they do, and nobody works it out.
/// Red with one for all places at once: then C is to do it, who hasn't got them.
#[test]
fn what_nobody_has_from_the_parting_on_is_worked_out_by_who_was_there_and_begins_first() {
    let three = |begins: [f64; 3]| {
        let [a_from, b_from, c_from] = begins.map(s);
        let mut a = pc(3, &[away(B, 150.0, 168.0), away(C, 150.0, 168.0)], 175.0);
        a.noted = Noted { since: a_from, ..all_of([was_in(5, s(161.0), 1), was_in(6, s(161.0), 1)]) };
        a.came_later = [cell(5)].into();
        let mut b = pc(3, &[away(A, 150.0, 168.0)], 175.0);
        b.noted = Noted { since: b_from, ..all_of([was_in(5, s(161.0), 2), was_in(6, s(162.0), 2)]) };
        b.came_later = [cell(6)].into();
        let mut c = pc(3, &[away(A, 150.0, 168.0)], 175.0);
        c.noted = Noted { since: c_from, ..was_in(3, s(161.0), 3) };
        c.came_later = [cell(5), cell(6)].into();
        c.hasnt = c.came_later.clone();
        c.not_mine = c.came_later.clone();
        (a.shared, b.shared, c.shared) = (a_from, b_from, c_from);
        let mut all = [a, b, c];
        for pc in &mut all {
            pc.was_in = [(A, (5, s(165.0))), (B, (6, s(165.0)))].into();
        }
        all
    };
    let jobs = |all: &[Pc; 3]| {
        [(A, [B, C]), (B, [A, C]), (C, [A, B])].map(|(me, with)| {
            let of = |who: MemberKey| &all[usize::from(who.0[0]) - 1];
            job(&go(&mut course(me), of(me), &with, (175.0, 180.0), &|what| of(what.of).gives()))
        })
    };
    let begins = [
        ([155.0, 152.0, 160.0], 1),
        ([155.0, 155.0, 160.0], 0),
        ([152.0, 155.0, 160.0], 0),
        ([158.0, 155.0, 152.0], 1),
    ];
    for (begins, first) in begins {
        let jobs = jobs(&three(begins));
        assert!(jobs.iter().all(|j| j.begins_alone() && j.disputed.contains_key(&cell(5))), "it tests nothing");
        for x in [5, 6] {
            let for_all = jobs.each_ref().map(|j| j.for_all.contains(&cell(x)));
            assert_eq!(for_all, [0, 1, 2].map(|i| i == first), "{begins:?}: {x}");
            assert!(jobs[first].work.contains_key(&cell(x)), "{begins:?}: nobody works {x} out");
            assert!(!jobs[first].fetch.contains(&cell(x)) && !jobs[first].elsewhere.contains(&cell(x)));
            assert!(jobs[2].elsewhere.contains(&cell(x)) && !jobs[2].work.contains_key(&cell(x)), "{begins:?}: {x}");
        }
        // What it can't begin itself, and what the other one can't.
        let (from_any, from_own) = if first == 0 { (5, 6) } else { (6, 5) };
        assert_eq!(jobs[first].work[&cell(from_any)].1, Base::Nobody);
        assert_eq!(jobs[first].work[&cell(from_own)].1, Base::Common);
        assert!(jobs[1 - first].elsewhere.contains(&cell(from_own)), "{begins:?}");
    }

    let mut all = three([155.0, 150.0, 160.0]);
    all[1].came_later = [].into();
    let jobs = jobs(&all);
    assert!(jobs.iter().all(|j| j.for_all.is_empty()));
    assert!(!jobs[1].begins_alone() && [5, 6].iter().all(|x| jobs[1].work.contains_key(&cell(*x))));
    assert!(jobs.iter().flat_map(|j| j.disputed.values()).all(|(_, base)| *base == Base::Common));
}

/// (@chunks-reviewer) Both did something in place 5, but only from 160 s on, as far as their notes say. B's notes begin at 150 s, and B has no state of the place from
/// before: what the other side has may have come there with something that B can't name. So B fetches it. Red where that is asked only of what both did something in from
/// the parting on.
#[test]
fn a_place_that_both_came_to_later_needs_a_state_of_its_own_too() {
    let (mut a, mut b) = one_lacks_what_the_other_one_joined();
    a.noted.with(was_in(7, s(160.0), 1));
    b.noted.with(was_in(7, s(161.0), 2));
    for (came_later, elsewhere) in [(vec![], vec![]), (vec![cell(7)], vec![cell(7)])] {
        b.came_later = came_later.into_iter().collect();
        let j = job(&go(&mut course(B), &b, &[A], (175.0, 180.0), &|_| a.gives()));
        assert!(j.disputed[&cell(7)].0 > j.apart, "it tests nothing: {:?}", j.disputed);
        assert_eq!(j.elsewhere.into_iter().collect::<Vec<_>>(), elsewhere);
        assert_eq!(j.work.contains_key(&cell(7)), elsewhere.is_empty());
    }
}

/// (@chunks-reviewer) A's word on where things went from place 5, which was left to A, comes only once B has put its part in. B then gives up what it made of place 2 and
/// fetches it with the others. Red with a late word heard only for what it adds.
#[test]
fn a_late_word_also_says_what_isn_t_to_be_worked_out_here() {
    let (mut a, mut b) = one_lacks_what_the_other_one_joined();
    a.noted.with(was_in(2, s(161.0), 1));
    b.came_later = [cell(5)].into();
    let mut c = course(B);
    let j = job(&go(&mut c, &b, &[A], (175.0, 180.0), &|_| a.gives()));
    assert!(j.work.contains_key(&cell(2)));
    c.did(j.id, Did::Worked, at(180.0));
    let j = job_to_put_in(&go(&mut c, &b, &[A], (180.0, 194.0), &|_| a.gives()));
    b.take_in(&j.take.whole, &j.take.runs, j.as_of);
    c.did(j.id, Did::Swapped, at(194.0));
    assert_eq!(go(&mut c, &b, &[A], (194.0, 197.0), &|_| b.gives()), []);
    c.heard(A, j.as_of.expect("a small world"), Some(vec![reached(&[2, 5], &[6])]), at(197.0));
    let again = job(&go(&mut c, &b, &[A], (197.0, 200.0), &|_| b.gives()));
    assert!(again.anew && again.work.is_empty(), "{again:?}");
    assert!([2, 5, 6].iter().all(|x| again.fetch.contains(&cell(*x))), "{:?}", again.fetch);
}

/// What can't be worked out isn't tried for ever, whatever comes in its way, and not without a pause either. After three tries the side whose version stays puts that in, with
/// everybody's actions. The other one still tries, finds that all is in there, and fetches it. So both have the same, also where only one of them couldn't do it.
/// If the other one never gives up either, it keeps its own after four times as many. Red with no end to it, with both giving up at once, and with no pause.
#[test]
fn a_return_that_can_t_be_worked_out_ends_with_one_version_on_both_sides() {
    let (a, b) = a_minute_apart();
    let fail = |c: &mut Course, here: &Pc, why: Option<Did>, t: f64, given: &Answers<'_>| -> Job {
        match why {
            Some(why) => c.did(c.job().expect("one").id, why, at(t)),
            None => {
                c.did(c.job().expect("one").id, Did::Worked, at(t));
                let put = go(c, here, &[A, B], (t, t + 1.0), given);
                assert!(matches!(put[..], [Do::PutIn(_)]), "{put:?}");
                c.begin_again(at(t + 1.0));
            }
        }
        assert_eq!(go(c, here, &[A, B], (t + 1.0, t + 29.0), given), [], "it rests first");
        job(&go(c, here, &[A, B], (t + 29.0, t + 33.0), given))
    };
    for why in [Some(Did::Open), Some(Did::Gone), None] {
        for (me, here, there) in [(A, &a, &b), (B, &b, &a)] {
            let given = |_: &ApartOf| there.gives();
            let mut c = course(me);
            let mut j = job(&go(&mut c, here, &[A, B], (0.0, 2.0), &given));
            let mut tries = 0;
            while !j.gave_up {
                assert_eq!(j.work.len(), 1, "{me:?}, {why:?}");
                assert!(tries < 12, "{me:?}, {why:?}: it never ends");
                if me == B && tries == 3 {
                    // By now A has all of it in.
                    let mut all = a.clone();
                    all.away.clear();
                    let mut c = c.clone();
                    let j = fail(&mut c, here, why, 2.0 + 34.0 * f64::from(tries), &|_| all.gives());
                    assert_eq!((j.gave_up, j.work.len(), j.fetch.contains(&cell(5))), (false, 0, true), "{why:?}");
                }
                j = fail(&mut c, here, why, 2.0 + 34.0 * f64::from(tries), &given);
                tries += 1;
            }
            assert_eq!(tries, if me == A { 3 } else { 12 }, "{why:?}");
            assert_eq!((j.work.len(), j.fetch.contains(&cell(5)), j.one_stays.len()), (0, false, 1), "{me:?}, {why:?}");
            assert_eq!(j.take.whole.len(), 1, "the actions go in all the same");
        }
    }
}

/// (@chunks-reviewer) A gave up after its third try, and B did too, since it took its own side for the one that stays, or since A was slow. Each hears that only
/// once its own part is in. The version stays of whoever did the first thing that the two don't share, and that is A's: B fetches the place, and takes out what
/// lay in it and is somewhere else here. A leaves all as it is. Red with no word of it, and with each going by the other one's.
#[test]
fn if_both_gave_up_all_go_by_one_of_them() {
    let (a, mut b) = a_minute_apart();
    let box_ = ObjectId::from_u128(9);
    b.noted.lay.insert(box_, vec![(s(110.0), Some(cell(2)))]);
    b.noted.lay_first.insert(box_, (s(110.0), cell(5)));
    let there_is = |me: MemberKey| if me == A { B } else { A };
    // `meanwhile`: the other one's word comes while this one is just putting its own in.
    let gives_up = |me: MemberKey, mut here: Pc, there: &Pc, meanwhile: Option<Kept>| {
        let given = |_: &ApartOf| there.gives();
        let (mut c, mut t) = (course(me), 2.0);
        let mut j = job(&go(&mut c, &here, &[A, B], (0.0, t), &given));
        while !j.gave_up {
            c.did(j.id, Did::Open, at(t));
            j = job(&go(&mut c, &here, &[A, B], (t, t + 33.0), &given));
            t += 33.0;
        }
        assert!(j.gone().is_empty() && !j.fetch.contains(&cell(5)), "{me:?}: its own stays");
        c.did(j.id, Did::Worked, at(t));
        let put = job_to_put_in(&go(&mut c, &here, &[A, B], (t, t + 1.0), &given));
        here.take_in(&put.take.whole, &put.take.runs, put.as_of);
        if let Some(word) = meanwhile {
            c.heard_kept(there_is(me), word);
        }
        c.did(put.id, Did::Swapped, at(t + 1.0));
        let dos = go(&mut c, &here, &[A, B], (t + 1.0, t + 3.0), &given);
        let said =
            dos.iter().find_map(|d| if let Do::Stays { to, kept } = d { Some((*to, kept.clone())) } else { None });
        let (to, kept) = said.unwrap_or_else(|| panic!("{me:?} says nothing: {dos:?}"));
        assert!(to != me);
        (c, here, kept, t + 3.0, dos.into_iter().find(|d| !matches!(d, Do::Stays { .. })))
    };
    let (mut of_a, is_a, says_a, ta, None) = gives_up(A, a.clone(), &b, None) else { panic!("more than a word") };
    let (mut of_b, is_b, says_b, tb, None) = gives_up(B, b.clone(), &a, None) else { panic!("more than a word") };
    let Some(Do::Work(j)) = gives_up(B, b.clone(), &a, Some(says_a.clone())).4 else { panic!("nobody looks at it") };
    assert!(j.anew && j.fetch.contains(&cell(5)), "{j:?}");
    let parted = (Frame(100 * HZ + 1), A);
    let kept = |first: bool| Kept {
        of: s(158.0),
        parted,
        first,
        against: [if first { B } else { A }].into(),
        cells: [cell(5)].into(),
    };
    assert_eq!((&says_a, &says_b), (&kept(true), &kept(false)));

    of_a.heard_kept(B, says_b.clone());
    assert_eq!(go(&mut of_a, &is_a, &[A, B], (ta, ta + 5.0), &|_| b.gives()), [], "it stays as it is");
    // Of another parting, or of a place that nobody has a quarrel about, it means nothing.
    of_b.heard_kept(A, Kept { parted: (Frame(7), A), ..says_a.clone() });
    of_b.heard_kept(A, Kept { cells: [cell(2)].into(), ..says_a.clone() });
    assert_eq!(go(&mut of_b, &is_b, &[A, B], (tb, tb + 5.0), &|_| a.gives()), []);
    of_b.heard_kept(A, says_a.clone());
    let j = job(&go(&mut of_b, &is_b, &[A, B], (tb + 5.0, tb + 7.0), &|_| a.gives()));
    assert!(j.anew && j.work.is_empty() && j.fetch.contains(&cell(5)), "{j:?}");
    assert_eq!((j.right[&cell(5)], j.gone()), (Side::B, [box_].into()));
    of_b.did(j.id, Did::Worked, at(tb + 7.0));
    let put = job_to_put_in(&go(&mut of_b, &is_b, &[A, B], (tb + 7.0, tb + 8.0), &|_| a.gives()));
    of_b.did(put.id, Did::Swapped, at(tb + 8.0));
    assert_eq!(go(&mut of_b, &is_b, &[A, B], (tb + 8.0, tb + 20.0), &|_| a.gives()), [], "once is enough");

    // A didn't give up, but came to an end with it only after B had. Whether it hears that before it begins, while it is at it, or once its own is in.
    let given = |_: &ApartOf| b.gives();
    let mut c = course(A);
    c.heard_kept(B, says_b.clone());
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    assert_eq!((j.work.len(), j.fetch.contains(&cell(5)), j.gave_up), (0, true, false));

    let mut c = course(A);
    let j = job(&go(&mut c, &a, &[A, B], (0.0, 2.0), &given));
    assert_eq!(j.work.len(), 1);
    let mut late = c.clone();
    c.heard_kept(B, says_b.clone());
    c.did(j.id, Did::Worked, at(2.0));
    let j = job(&go(&mut c, &a, &[A, B], (2.0, 3.0), &given));
    assert_eq!((j.work.len(), j.fetch.contains(&cell(5)), j.anew), (0, true, false));

    let id = late.job().expect("one").id;
    late.did(id, Did::Worked, at(2.0));
    let put = job_to_put_in(&go(&mut late, &a, &[A, B], (2.0, 4.0), &given));
    let mut is_a = a.clone();
    is_a.take_in(&put.take.whole, &put.take.runs, put.as_of);
    late.did(put.id, Did::Swapped, at(4.0));
    assert_eq!(go(&mut late, &is_a, &[A, B], (4.0, 6.0), &given), []);
    late.heard_kept(B, says_b);
    let j = job(&go(&mut late, &is_a, &[A, B], (6.0, 8.0), &given));
    assert!(j.anew && j.work.is_empty() && j.fetch.contains(&cell(5)), "{j:?}");
}

/// (@chunks-reviewer) Of three who all parted the first thing that A has and the others don't is the same for both of them. What A gave up with B says nothing of
/// what A and C did: the two work that out. Red with a word counted by that first thing alone.
#[test]
fn a_word_of_giving_up_is_about_two_sides() {
    let mut a = pc(3, &[away(B, 100.0, None), away(C, 100.0, 160.0)], 165.0);
    a.noted = all_of([was_in(1, s(100.0), 1), was_in(5, s(102.0), 1)]);
    let mut c = pc(3, &[away(A, 100.0, 158.0), away(B, 100.0, None)], 165.0);
    c.noted = all_of([was_in(3, s(100.0), 3), was_in(5, s(101.0), 3)]);
    let given = |_: &ApartOf| a.gives();
    let parted = (Frame(100 * HZ + 1), A);
    let kept =
        |with: MemberKey| Kept { of: s(140.0), parted, first: true, against: [with].into(), cells: [cell(5)].into() };
    for (with, works) in [(B, 1), (C, 0)] {
        let mut course = course(C);
        course.heard_kept(A, kept(with));
        let j = job(&go(&mut course, &c, &[A, C], (0.0, 2.0), &given));
        assert_eq!(j.first, (parted, Side::B), "it tests nothing");
        assert_eq!((j.work.len(), j.fetch.contains(&cell(5))), (works, works == 0), "{with:?}");
    }
}

/// (@chunks-reviewer) A ball rolled on while nobody could hear the other one, the same on both sides. If that is all, it lies where both have it, and nobody takes it out, also where one
/// version stays of the place it came from. If B then brought it away, it counts from where it had rolled to. Red with the first place that the notes name.
#[test]
fn what_went_alike_on_both_sides_is_where_both_have_it() {
    let ball = ObjectId::from_u128(9);
    let rolled = |more: &[(f64, i128)]| Noted {
        lay: [(ball, [(100.5, 5)].iter().chain(more).map(|(f, c)| (s(*f), Some(cell(*c)))).collect())].into(),
        lay_first: [(ball, (s(100.5), cell(4)))].into(),
        ..Noted::default()
    };
    let gone = |stays: i128, of: Side, theirs: &[(f64, i128)]| {
        let (a, b) = (rolled(&[]), rolled(theirs));
        [(Side::A, [&a, &b]), (Side::B, [&b, &a])].map(|(me, noted)| {
            let own = |s: Side| if me == Side::A { s } else { s.other() };
            let mut j = Job::of(s(100.0), Some(s(200.0)));
            j.first.1 = own(Side::A);
            j.say_where_it_ends(noted);
            j.one_stays = [cell(stays)].into();
            j.right = [(cell(stays), own(of)), (cell(2), own(Side::B))].into();
            j.gone().len()
        })
    };
    assert_eq!(gone(4, Side::A, &[]), [0, 0]);
    assert_eq!(gone(5, Side::A, &[(120.0, 2)]), [0, 1]);
    assert_eq!(gone(5, Side::B, &[(120.0, 2)]), [1, 0]);
}

/// Each thing is in one place in the end, whichever side's version stays of the place it lay in: it goes by that side's history. If that has it where the other one's version
/// counts, by the other's. What was only carried through such a place stays where it was brought. Red with both sides' taken out, and with
/// it going by any place it lay in.
#[test]
fn what_lay_where_one_version_stays_is_in_one_place() {
    // 5 and 6 are such places, of A's version and of B's. 1 is A's alone, 2 is B's.
    let right = [(1, Side::A), (2, Side::B), (5, Side::A), (6, Side::B)];
    // Where it lay first, where it is on A's side and on B's, and which of the two takes it out.
    let all = [
        (5, [Some(5), Some(2)], Some(B)),
        (5, [Some(1), Some(2)], Some(B)),
        (5, [None, Some(2)], Some(B)),
        (6, [Some(1), Some(2)], Some(A)),
        (6, [Some(1), None], Some(A)),
        (5, [Some(6), Some(2)], Some(A)),
        (2, [Some(2), Some(2)], None),
    ];
    for (n, (from, to, out)) in all.into_iter().enumerate() {
        for me in [A, B] {
            let own = |s: Side| if me == A { s } else { s.other() };
            let mut j = Job::of(s(100.0), Some(s(200.0)));
            j.one_stays = [cell(5), cell(6)].into();
            j.right = right.map(|(c, s)| (cell(c), own(s))).into();
            let to = if me == A { to } else { [to[1], to[0]] };
            j.ends.insert(ObjectId::from_u128(9), (cell(from), to.map(|c| c.map(cell))));
            assert_eq!(j.gone().len(), usize::from(out == Some(me)), "{n}, {me:?}");
        }
    }
}

/// (@engine-architect) A plan is made beside the game, with one answer in each tick, and meanwhile something changes that it goes by: somebody else is heard, or more is held back. It isn't taken: the next one is what a
/// single tick would have made of all that is there then. If something changes each time, that ends too, and it rests. And one whose thread fails, or never comes to an end, comes to nothing. Red without the look at
/// what has changed, and without the ends.
#[test]
fn a_plan_made_beside_goes_by_one_moment() {
    let spawn: Beside = |plan| drop(std::thread::spawn(plan));
    let (one, two) = a_minute_apart();
    let answers = |what: &ApartOf| if what.of == B { two.gives() } else { None };
    // All that is asked for is there, and the plan is under way.
    let begun = |by: Beside| {
        let mut c = course(A);
        c.beside = Some((by, Duration::ZERO));
        for n in 0..8 {
            let now = at(100.0 + f64::from(n) / 4.0);
            for d in c.tick(now, &[A, B], &one) {
                if let Do::Ask { to, what } = d {
                    c.noted(to, &what, reaching(answers(&what), &one), false, now);
                }
            }
            if c.away.is_away() {
                return c;
            }
        }
        panic!("nothing is planned: {:?}", c.phase);
    };
    let ends = |c: &mut Course, here: &Pc, secs: f64| {
        let since = std::time::Instant::now();
        let mut out = Vec::new();
        while c.away.is_away() {
            assert!(since.elapsed() < Duration::from_secs(60), "it never came");
            out.extend(c.tick(at(secs), &[A, B], here));
        }
        out.retain(|d| matches!(d, Do::Work(_) | Do::PutIn(_)));
        out
    };
    let mut c = begun(spawn);
    assert!(!ends(&mut c, &one, 102.0).is_empty(), "it tests nothing");

    // B's line is gone for a moment: what they noted counts all the same.
    let mut c = begun(spawn);
    let since = std::time::Instant::now();
    let mut out = Vec::new();
    while c.away.is_away() {
        assert!(since.elapsed() < Duration::from_secs(60), "it never came");
        out.extend(c.tick(at(102.0), &[A], &one));
    }
    assert!(out.iter().any(|d| matches!(d, Do::Work(_))), "{out:?}");

    // Somebody far away goes on doing things that concern nobody here, and says so, in each tick. And what was held back goes on arriving, from after the time that is compared.
    let mut c = begun(spawn);
    let since = std::time::Instant::now();
    let (mut out, mut far) = (Vec::new(), one.clone());
    while c.away.is_away() {
        assert!(since.elapsed() < Duration::from_secs(60), "it never came");
        far.passed += 1;
        out.extend(c.tick(at(102.0), &[A, B], &far));
    }
    assert!(far.passed > 5 && out.iter().any(|d| matches!(d, Do::Work(_))), "{} {out:?}", far.passed);
    assert!(c.changed == 0, "{:?}", c.take_lines());

    // Somebody has got what they lacked.
    let mut c = begun(spawn);
    let lacks = Pc { lack: vec![(C, B)], ..one.clone() };
    assert!(ends(&mut c, &lacks, 102.0).is_empty() && c.is_gathering(), "that is another plan");

    // Meanwhile C falls silent.
    let mut more = one.clone();
    more.away.push(away(C, 70.0, None));
    more.chains.insert(chain(C, 0), (C, vec![s(71.0)]));
    let mut c = begun(spawn);
    c.tick(at(102.0), &[A, B], &one);
    assert!(ends(&mut c, &more, 102.0).is_empty(), "it is of two moments");
    assert!(c.is_gathering() && c.changed == 1, "it is planned anew at once: {:?}", c.phase);
    let lines = c.take_lines().join("; ");
    assert!(lines.contains("planned anew: whose actions are held back has changed"), "{lines}");

    // It changes each time.
    let mut c = begun(spawn);
    for n in 0..4u8 {
        let mut other = one.clone();
        other.away.push(away(MemberKey([50 + n; 32]), 70.0, None));
        other.chains.insert(chain(MemberKey([50 + n; 32]), 0), (MemberKey([50 + n; 32]), vec![s(71.0)]));
        assert!(ends(&mut c, &other, 102.0).is_empty(), "{n}");
        if n < 3 {
            assert!(c.is_gathering(), "{n}: {:?}", c.phase);
            // The next plan begins by what is there, and that is another one again before it is done.
            c.away.drop_it();
            c.tick(at(103.0 + f64::from(n) * 2.0), &[A, B], &one);
            assert!(c.away.is_away(), "{n}: {:?}", c.phase);
        }
    }
    assert!(matches!(c.phase, Phase::Resting(_)), "{:?}", c.phase);

    // It fails, or never ends.
    let mut c = begun(|_| {});
    ends(&mut c, &one, 102.0);
    assert!(matches!(c.phase, Phase::Resting(_)), "{:?}", c.phase);
    let mut c = begun(spawn);
    ends(&mut c, &one, 400.0);
    assert!(matches!(c.phase, Phase::Resting(_)), "{:?}", c.phase);
}

/// (Case 46, `l46-1001b`) Twelve minutes apart, and as much noted in them as in that game: 230,000 things that happened, in 16,000 places, on either side. Planned in the tick itself the game stands still for it, longer
/// than the others wait. Beside the game no tick takes long. Red with it planned in the tick.
#[test]
#[cfg_attr(debug_assertions, ignore = "release only: it measures (run with --release)")]
fn planning_a_long_time_apart_holds_up_no_tick() {
    const MANY: u64 = 230_000;
    let much = |by: u8| {
        let mut n = Noted::default();
        for i in 0..16_000i128 {
            n.present.push((cell(i), Span::new(s(100.0), None)));
            n.now.insert(cell(i), Hash([by; 32]));
        }
        for i in 0..MANY {
            let (c, f) = (cell(i128::from(i * 7 % 3_000)), Frame(100 * HZ + i / 5));
            let mut what = [by; 32];
            what[..8].copy_from_slice(&i.to_le_bytes());
            n.happened.push((c, f, Hash(what)));
            if i % 2 == 0 {
                n.acted.push((c, MemberKey([by; 32]), Span::new(f, Some(f.next()))));
                n.reads.push((c, ObjectId::from_u128(u128::from(i % 900)), Span::new(f, Some(f.next()))));
                n.aimed.push((ObjectId::from_u128(u128::from(i % 900)), f, Hash(what)));
            }
        }
        n
    };
    let (mut one, mut two) = a_minute_apart();
    (one.noted, two.noted) = (much(1), much(2));
    // With every core busy the plan's thread is woken late: it must not get one answer in each tick for that (@chunks-reviewer).
    let busy = |many: usize, f: &dyn Fn() -> (Duration, u32, Duration, String)| {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let all: Vec<_> = (0..many)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        let out = f();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        all.into_iter().for_each(|t| t.join().expect("it only spins"));
        out
    };
    let longest = |beside: bool| {
        let mut c = course(A);
        if beside {
            c.plans_beside(|plan| drop(std::thread::spawn(plan)));
        }
        let (mut longest, since) = (Duration::ZERO, std::time::Instant::now());
        for n in 0u32.. {
            assert!(since.elapsed() < Duration::from_secs(100), "it never came");
            let now = at(100.0 + f64::from(n) / 60.0);
            let from = std::time::Instant::now();
            let dos = c.tick(now, &[A, B], &one);
            longest = longest.max(from.elapsed());
            if dos.iter().any(|d| matches!(d, Do::Work(_))) {
                let said = c.take_lines().into_iter().find(|l| l.starts_with(PLANNED_BESIDE)).unwrap_or_default();
                return (longest, n, since.elapsed(), said);
            }
            for d in dos {
                if let Do::Ask { to, what } = d {
                    let (holds, noted) = two.gives().expect("it says");
                    c.noted(to, &what, Some((holds, Noted { reaches: one.present, ..noted })), false, now);
                }
            }
            if beside {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        unreachable!()
    };
    let (at_once, beside) = (longest(false), longest(true));
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    let loaded = busy(2 * cores, &|| longest(true));
    println!("the longest tick, how many ticks, how long in all: in the tick {at_once:?}, beside {beside:?}");
    println!("beside with {cores} cores and twice as many busy threads: {loaded:?}");
    let questions = |said: &str| said.split(' ').find_map(|w| w.parse::<u32>().ok()).expect("it says how many");
    assert!(questions(&beside.3) < 200 && questions(&loaded.3) < 200, "each place is asked for by itself");
    assert!(loaded.2 < Duration::from_secs(40), "{loaded:?}");
    assert!(at_once.0 > Duration::from_millis(200), "it tests nothing: {at_once:?}");
    assert!(beside.0 < Duration::from_millis(60), "{beside:?}");
}
