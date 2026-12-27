//! (Regions, step 4) What the scripts on each object went by beside its own rows, and what they did to others: for whoever works out later what two sides did apart ([`super::again`]). What a
//! script asked for may be another thing in the new history, and what it searched may hold something else: then it has to run there too.
//!
//! - **By object, with ranges of frames** (@chunks-reviewer): most scripts ask for the same in every frame, so an object at rest has one line however long that goes on. One whose scripts read
//!   only its own rows has none: whatever changes it brings it in anyway.
//! - **It may name more than there was, never less.** A search goes on in the box of the one before as long as it stays within that; for an object that moves the box is a little larger.
//! - **What was a guess isn't in it** ([`pe_world::ran::Outcome`]): there the outcome is one too.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{Frame, ObjectId};
use pe_seams::Pos;
use pe_world::World;
use pe_world::ran::{Called, Outcome, RunOf};

use super::notes::Area;

/// What the scripts on one object went by in a frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RanBy {
    /// What they asked for by its id, whether it was there or not.
    pub asked: BTreeSet<ObjectId>,
    /// What they changed or called.
    pub did: BTreeSet<ObjectId>,
    /// Where they searched.
    pub around: Option<Area>,
}

/// How much further a box reaches around the search of something that moves, m: a new line every few metres.
const SPARE: f64 = 2.0;

impl RanBy {
    /// Whether all of `o` is in it.
    fn has(&self, o: &RanBy) -> bool {
        let around = o.around.is_none_or(|a| self.around.is_some_and(|b| b.has(&a)));
        around && o.asked.is_subset(&self.asked) && o.did.is_subset(&self.did)
    }

    fn with(&self, o: &RanBy) -> RanBy {
        RanBy {
            asked: self.asked.union(&o.asked).copied().collect(),
            did: self.did.union(&o.did).copied().collect(),
            around: self.around.into_iter().chain(o.around).reduce(Area::with),
        }
    }

    /// Whether `now`, of the frame after it, can go on in its line: it asks for the same, and searches within the same box.
    fn goes_on(&self, now: &RanBy) -> bool {
        let same = self.asked == now.asked && self.did == now.did;
        same && self.around.is_some() == now.around.is_some() && self.has(now)
    }
}

/// What the scripts of a stage did, by object: `before` and `after` are the world as the frame began and as it ended, and a search counts around both places.
pub(super) fn ran_by(
    runs: &BTreeMap<RunOf, Outcome>,
    [before, after]: [&World; 2],
    origin: Pos,
) -> BTreeMap<ObjectId, RanBy> {
    let search = |x: ObjectId, radius: f32| {
        let at = [before, after].into_iter().filter_map(|w| w.store().world_transform(x));
        let of = at.map(|t| (t.pos - origin).0).map(|at| Area { lo: at, hi: at }.grown(f64::from(radius)));
        of.reduce(Area::with)
    };
    let mut out: BTreeMap<ObjectId, RanBy> = BTreeMap::new();
    for (run, did) in runs {
        let by = out.entry(run.object).or_default();
        by.asked.extend(&did.asked.things);
        by.did.extend(did.on.iter().chain(did.calls.iter().flat_map(|c: &Called| c.hits.iter().chain([&c.on]))));
        by.asked.extend(did.calls.iter().flat_map(|c| &c.asked.things));
        // What a method called on another object searched, it searched around that.
        let searched =
            [(run.object, did.asked.around)].into_iter().chain(did.calls.iter().map(|c| (c.on, c.asked.around)));
        let boxes = searched.filter(|(_, radius)| *radius > 0.0).filter_map(|(x, radius)| search(x, radius));
        by.around = by.around.into_iter().chain(boxes).reduce(Area::with);
    }
    for (x, by) in &mut out {
        by.asked.remove(x);
        by.did.remove(x);
    }
    out.retain(|_, by| *by != RanBy::default());
    out
}

/// In all frames from `from` to `to`, both with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub from: Frame,
    pub to: Frame,
    pub by: Arc<RanBy>,
}

/// The lines of each object, by time. No two of one object hold in the same frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScriptRuns(BTreeMap<ObjectId, Vec<Run>>);

/// Puts what `of` says of it in place of what was in the frames from `from` to `to`, that itself with it: it is asked for each stretch in which one thing holds, or nothing.
fn change(runs: &mut Vec<Run>, (from, to): (Frame, Frame), of: impl Fn(Option<&Arc<RanBy>>) -> Option<Arc<RanBy>>) {
    if from > to {
        return;
    }
    // With the lines right before and after it, which may go on in it.
    let first = runs.partition_point(|r| r.to.next() < from);
    let last = runs.partition_point(|r| r.from <= to.next()).max(first);
    let mut new: Vec<Run> = Vec::new();
    let mut put = |from: Frame, to: Frame, by: Option<Arc<RanBy>>| {
        let Some(by) = by.filter(|_| from <= to) else { return };
        match new.last_mut().filter(|r| r.to.next() == from && (Arc::ptr_eq(&r.by, &by) || r.by == by)) {
            Some(r) => r.to = to,
            None => new.push(Run { from, to, by }),
        }
    };
    // Up to where it is said.
    let mut at = from;
    for r in &runs[first..last] {
        if let Some(before) = from.0.checked_sub(1).map(Frame).filter(|b| r.from <= *b) {
            put(r.from, r.to.min(before), Some(r.by.clone()));
        }
        let (a, b) = (r.from.max(from), r.to.min(to));
        if a <= b {
            if let Some(gap) = a.0.checked_sub(1).map(Frame).filter(|gap| at <= *gap) {
                put(at, gap, of(None));
            }
            put(a, b, of(Some(&r.by)));
            at = b.next();
        }
        if r.to > to {
            if at <= to {
                put(at, to, of(None));
                at = to.next();
            }
            put(r.from.max(to.next()), r.to, Some(r.by.clone()));
        }
    }
    if at <= to {
        put(at, to, of(None));
    }
    runs.splice(first..last, new);
}

impl ScriptRuns {
    /// The frame `f` was stepped, maybe once more: `now` is what ran in it. It costs a look at each object of which a line is kept.
    pub(super) fn set(&mut self, f: Frame, now: BTreeMap<ObjectId, RanBy>) {
        for (x, runs) in &mut self.0 {
            if !now.contains_key(x) && at(runs, f).is_some() {
                change(runs, (f, f), |_| None);
            }
        }
        for (x, by) in now {
            let runs = self.0.entry(x).or_default();
            if at(runs, f).is_some_and(|r| r.by.goes_on(&by)) {
                continue;
            }
            let last = f.0.checked_sub(1).and_then(|f| at(runs, Frame(f))).map(|r| r.by.clone());
            let by = match last {
                Some(last) if last.goes_on(&by) => last,
                // It moves.
                Some(last) if last.asked == by.asked && last.did == by.did => {
                    Arc::new(RanBy { around: by.around.map(|a| a.grown(SPARE)), ..by })
                }
                _ => Arc::new(by),
            };
            change(runs, (f, f), |_| Some(by.clone()));
        }
        self.0.retain(|_, runs| !runs.is_empty());
    }

    /// What holds in some frame from `from` to `to`, that itself with it.
    pub fn during(&self, from: Frame, to: Frame) -> impl Iterator<Item = (ObjectId, &Run)> + '_ {
        let of = move |runs: &'_ Vec<Run>| {
            let first = runs.partition_point(|r| r.to < from);
            first..runs.partition_point(|r| r.from <= to).max(first)
        };
        self.0.iter().flat_map(move |(x, runs)| runs[of(runs)].iter().map(move |r| (*x, r)))
    }

    /// The lines of `x`, by time.
    pub fn of(&self, x: ObjectId) -> &[Run] {
        self.0.get(&x).map_or(&[], Vec::as_slice)
    }

    pub(super) fn forget_below(&mut self, f: Frame) {
        let Some(last) = f.0.checked_sub(1).map(Frame) else { return };
        self.0.retain(|_, runs| {
            if runs.first().is_some_and(|r| r.from <= last) {
                change(runs, (Frame(0), last), |_| None);
            }
            !runs.is_empty()
        });
    }

    /// The frames from `from` to `to`, that not with it, are as in `by`.
    pub(super) fn replace(&mut self, from: Frame, to: Frame, by: &ScriptRuns) {
        let Some(last) = to.0.checked_sub(1).map(Frame).filter(|last| from <= *last) else { return };
        self.0.values_mut().for_each(|runs| change(runs, (from, last), |_| None));
        for (x, r) in by.during(from, last) {
            let runs = self.0.entry(x).or_default();
            change(runs, (r.from.max(from), r.to.min(last)), |_| Some(r.by.clone()));
        }
        self.0.retain(|_, runs| !runs.is_empty());
    }

    /// Of the frames from `from` to `to`, that itself with it, the lines that `is_about` holds for.
    pub(super) fn part(&self, from: Frame, to: Frame, is_about: impl Fn(ObjectId, &RanBy) -> bool) -> ScriptRuns {
        let mut out: BTreeMap<ObjectId, Vec<Run>> = BTreeMap::new();
        for (x, r) in self.during(from, to).filter(|(x, r)| is_about(*x, &r.by)) {
            out.entry(x).or_default().push(Run { from: r.from.max(from), to: r.to.min(to), by: r.by.clone() });
        }
        ScriptRuns(out)
    }

    /// Of an object that lies there twice in one frame both count.
    pub(super) fn take_in(&mut self, more: ScriptRuns) {
        for (x, r) in more.0.into_iter().flat_map(|(x, runs)| runs.into_iter().map(move |r| (x, r))) {
            let both = |own: Option<&Arc<RanBy>>| match own {
                None => r.by.clone(),
                Some(own) if own.has(&r.by) => own.clone(),
                Some(own) => Arc::new(own.with(&r.by)),
            };
            change(self.0.entry(x).or_default(), (r.from, r.to), |own| Some(both(own)));
        }
    }

    /// Of what somebody else wrote. `None` if the lines of an object aren't in order.
    pub(super) fn read(all: Vec<(ObjectId, Vec<Run>)>) -> Option<ScriptRuns> {
        let ordered = |runs: &Vec<Run>| {
            !runs.is_empty() && runs.iter().all(|r| r.from <= r.to) && runs.windows(2).all(|w| w[0].to < w[1].from)
        };
        let n = all.len();
        let out: BTreeMap<ObjectId, Vec<Run>> = all.into_iter().filter(|(_, runs)| ordered(runs)).collect();
        (out.len() == n).then_some(ScriptRuns(out))
    }

    pub(super) fn by_object(&self) -> impl ExactSizeIterator<Item = (&ObjectId, &Vec<Run>)> + '_ {
        self.0.iter()
    }

    pub(super) fn len(&self) -> usize {
        self.0.values().map(Vec::len).sum()
    }
}

/// The line that holds at `f`.
fn at(runs: &[Run], f: Frame) -> Option<&Run> {
    runs.get(runs.partition_point(|r| r.to < f)).filter(|r| r.from <= f)
}

#[cfg(test)]
mod tests {
    use pe_core::coords::CellKey;

    use super::super::again::Past;
    use super::super::joined::tests::{BOX, two_boxes};
    use super::super::notes::Notes;
    use super::super::past::PastPart;
    use super::*;

    fn id(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn asks(what: &[u128]) -> RanBy {
        RanBy { asked: what.iter().map(|n| id(*n)).collect(), ..RanBy::default() }
    }

    fn searches(at: f64) -> RanBy {
        RanBy { around: Some(Area { lo: [at; 3], hi: [at; 3] }.grown(5.0)), ..RanBy::default() }
    }

    /// What a machine wrote down of ten frames, and the place in which a box rests.
    fn past() -> (Past, CellKey) {
        let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
        r.take_notes(true);
        r.keyframe(r.frame);
        for _ in 0..10 {
            r.step(&[], true);
        }
        let p = r.past().expect("noted");
        let c = p.states.values().next().expect("a state").0.places().cell(BOX).expect("a place");
        (p, c)
    }

    /// The frames in which each holds what, one by one.
    fn each(r: &ScriptRuns) -> BTreeMap<(ObjectId, u64), RanBy> {
        let lines = r.0.iter().flat_map(|(x, runs)| runs.iter().map(|r| (*x, r)));
        let mut out = BTreeMap::new();
        for (x, r) in lines {
            for f in r.from.0..=r.to.0 {
                assert!(out.insert((x, f), (*r.by).clone()).is_none(), "{x:?} has two lines at {f}");
            }
        }
        out
    }

    /// What asks for the same all the time is one line, also where it is stepped again; and a frame that comes out otherwise the second time is right by itself. Red without the look at the frame
    /// before, or if a step made again added a line.
    #[test]
    fn what_goes_on_asking_for_the_same_is_one_line() {
        let mut r = ScriptRuns::default();
        for f in (10..1_000).chain(500..1_000) {
            r.set(Frame(f), [(id(1), asks(&[7])), (id(2), searches(0.0))].into());
        }
        assert_eq!(r.len(), 2);
        assert_eq!(r.of(id(1))[0], Run { from: Frame(10), to: Frame(999), by: Arc::new(asks(&[7])) });
        // Once more, and otherwise.
        r.set(Frame(600), [(id(1), asks(&[8]))].into());
        assert_eq!((r.of(id(1)).len(), r.of(id(2)).len()), (3, 2));
        assert_eq!(each(&r)[&(id(1), 600)], asks(&[8]));
        assert_eq!(each(&r)[&(id(1), 601)], asks(&[7]));
        assert!(!each(&r).contains_key(&(id(2), 600)));
        // And as it was.
        r.set(Frame(600), [(id(1), asks(&[7])), (id(2), searches(0.0))].into());
        assert_eq!(r.len(), 2);
    }

    /// What moves has a line for some metres, and each of them holds all that was searched.
    #[test]
    fn a_search_that_moves_has_a_line_now_and_then() {
        let mut r = ScriptRuns::default();
        for f in 0..600 {
            r.set(Frame(f), [(id(1), searches(f as f64 / 60.0))].into());
        }
        assert!(r.len() <= 8, "{} lines for 10 m", r.len());
        for ((_, f), by) in each(&r) {
            assert!(by.has(&searches(f as f64 / 60.0)), "{f}");
        }
    }

    /// Cut, put together and taken over from a copy, frame by frame as if each frame had been kept by itself. Red with any of the ends one frame off.
    #[test]
    fn lines_are_cut_and_joined_to_the_frame() {
        let mut rng = pe_core::rng::Rng::stream(7, 0);
        let mut n = |below: u64| rng.next_u64() % below;
        for _ in 0..300 {
            let mut made = || {
                let mut r = ScriptRuns::default();
                for f in 0..40 {
                    let some = (1..4).filter_map(|x| Some((id(x), asks(&[u128::from(n(3)).checked_sub(1)? + 7]))));
                    let some = some.collect();
                    if n(3) > 0 {
                        r.set(Frame(f), some);
                    }
                }
                r
            };
            let (a, b) = (made(), made());
            let (from, to) = (n(42), n(42));
            let within = |f: u64| from <= f && f <= to;

            let part = a.part(Frame(from), Frame(to), |x, _| x != id(2));
            let mut want = each(&a);
            want.retain(|(x, f), _| *x != id(2) && within(*f));
            assert_eq!(each(&part), want);

            let mut less = a.clone();
            less.forget_below(Frame(from));
            let mut want = each(&a);
            want.retain(|(_, f), _| *f >= from);
            assert_eq!(each(&less), want);

            let mut swapped = a.clone();
            swapped.replace(Frame(from), Frame(to), &b);
            let mut want = each(&a);
            want.retain(|(_, f), _| !(from <= *f && *f < to));
            want.extend(each(&b).into_iter().filter(|((_, f), _)| from <= *f && *f < to));
            assert_eq!(each(&swapped), want);

            let mut both = a.clone();
            both.take_in(b.clone());
            let mut want = each(&a);
            for (k, by) in each(&b) {
                want.entry(k).and_modify(|own| *own = own.with(&by)).or_insert(by);
            }
            assert_eq!(each(&both), want);
        }
    }
    /// Whoever asks for a place gets the scripts that lie there, those elsewhere that asked for something in it or did something to it, and those that searched it; not the others. They come
    /// out of the bytes as they went in. Red without one of the three, or without the runs in the bytes.
    #[test]
    fn a_part_has_the_scripts_that_went_by_something_in_it() {
        let (mut p, c) = past();
        let box_at = 16.0;
        let search = |x: f64| RanBy {
            around: Some(Area { lo: [x, 0.0, box_at], hi: [x, 0.0, box_at] }.grown(3.0)),
            ..RanBy::default()
        };
        let did = RanBy { did: [BOX].into(), ..RanBy::default() };
        let all = [(BOX, asks(&[70])), (id(71), asks(&[5, BOX.to_u128()])), (id(72), did), (id(73), search(16.0))];
        let not = [(id(74), asks(&[5])), (id(75), search(500.0))];
        let line = |by: &RanBy| vec![Run { from: Frame(2), to: Frame(590), by: Arc::new(by.clone()) }];
        let runs = all.iter().chain(&not).map(|(x, by)| (*x, line(by))).collect();
        let runs = ScriptRuns::read(runs).expect("in order");
        p.notes.take_in(Notes::of(Frame(0), Frame(600), vec![], vec![], runs), false);

        let part = p.part(&[(c, false)], Frame(0), Frame(300), Pos::ORIGIN, &|_, _, _| true).expect("a part");
        let got: BTreeMap<ObjectId, RanBy> =
            part.notes.runs().during(Frame(0), Frame(600)).map(|(x, r)| (x, (*r.by).clone())).collect();
        assert_eq!(got, all.into_iter().collect());
        assert!(part.notes.runs().during(Frame(0), Frame(600)).all(|(_, r)| (r.from, r.to) == (Frame(2), Frame(300))));

        let bytes = part.to_bytes().expect("bytes");
        let read = PastPart::from_bytes(&bytes, &p).expect("right");
        assert_eq!(read.notes.runs().of(BOX), part.notes.runs().of(BOX));
        assert_eq!(read.notes.runs().len(), part.notes.runs().len());
        assert_eq!(read.to_bytes().expect("bytes"), bytes);
    }

    /// (@chunks-reviewer) Ten minutes in which a thousand objects at rest ask for two other things each and search around themselves: a line for each, however long it lasts.
    #[test]
    fn ten_minutes_at_rest_cost_a_line_for_each_object() {
        const TEN_MINUTES: u64 = 36_000;
        let bytes = |objects: u128| {
            let line = |n: u128| {
                let by = RanBy { asked: [BOX, id(5_000 + n)].into(), ..searches(n as f64) };
                (id(1_000 + n), vec![Run { from: Frame(0), to: Frame(TEN_MINUTES), by: Arc::new(by) }])
            };
            let runs = ScriptRuns::read((0..objects).map(line).collect()).expect("in order");
            let (mut p, c) = past();
            p.notes.take_in(Notes::of(Frame(0), Frame(TEN_MINUTES), vec![], vec![], runs), false);
            let part = p.part(&[(c, false)], Frame(0), Frame(TEN_MINUTES), Pos::ORIGIN, &|_, _, _| true);
            let part = part.expect("a part");
            assert_eq!(part.notes.runs().len() as u128, objects, "it tests nothing");
            part.to_bytes().expect("bytes").len()
        };
        let none = bytes(0);
        let (one, all) = (bytes(1) - none, bytes(1_000) - none);
        println!("ten minutes: {one} bytes for one, {all} for a thousand");
        assert!(one < 80 && all < 80_000, "{one}, {all}");
    }
}
