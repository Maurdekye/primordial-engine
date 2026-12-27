//! The scripts' lines of a history ([`super::script_runs`]) by what they go by. A small world asks after each step which of those outside have to do with something inside: that goes by what is inside, not by
//! how many objects with a script there are in the world (@chunks-reviewer; 4,000 at rest far away that search around themselves cost 16 ms a step and more when all were gone over).

use std::collections::{BTreeMap, BTreeSet};

use pe_core::{Frame, ObjectId};

use super::boxes::Boxes;
use super::notes::{Area, Since};
use super::script_runs::{Run, ScriptRuns};

/// Boxes of very different sizes, each among those of about its size, in a grid as wide as they are: none is in more than eight cubes, and there are only a few sizes.
#[derive(Default)]
struct BySize(BTreeMap<i32, (Boxes, Vec<usize>)>);

impl BySize {
    fn push(&mut self, i: usize, a: Area) {
        // A box that isn't one is among the largest, which are compared one by one.
        let widest = (0..3).map(|k| a.hi[k] - a.lo[k]).fold(4.0, f64::max);
        let size = widest.log2().ceil() as i32;
        let (boxes, of) =
            self.0.entry(size).or_insert_with(|| (Boxes::in_cubes_of(f64::from(size).exp2()), Vec::new()));
        boxes.push(a);
        of.push(i);
    }

    fn meeting(&self, a: &Area) -> Vec<usize> {
        let mut out = Vec::new();
        for (boxes, of) in self.0.values() {
            out.extend(boxes.meeting(a).into_iter().map(|i| of[i]));
        }
        out
    }
}

/// The lines by what they name that name one of `things`, which `is` says of one. Whatever is fewer is gone over.
fn naming<'a>(
    by: &BTreeMap<ObjectId, Vec<usize>>,
    things: impl ExactSizeIterator<Item = &'a ObjectId>,
    is: impl Fn(&ObjectId) -> bool,
) -> Vec<usize> {
    if by.len() < things.len() {
        by.iter().filter(|(y, _)| is(y)).flat_map(|(_, lines)| lines).copied().collect()
    } else {
        things.filter_map(|y| by.get(y)).flatten().copied().collect()
    }
}

/// See the module.
pub(super) struct ByWhat {
    lines: Vec<(ObjectId, Run)>,
    /// Those that asked for a thing by its id, and those that did something to it.
    asked: BTreeMap<ObjectId, Vec<usize>>,
    did: BTreeMap<ObjectId, Vec<usize>>,
    /// Those that searched, and where.
    searching: Vec<(usize, Area)>,
    searched: BySize,
    met: Met,
}

/// Which searches each thing came by that moved since the kept state. What moved is gone over once, as in [`Since::go_on`].
#[derive(Default)]
struct Met {
    /// Of which state, and how often that had begun anew by then.
    since: Option<(Frame, u64)>,
    upto: usize,
    by: BTreeMap<ObjectId, BTreeSet<usize>>,
}

/// What is inside, for [`ByWhat::that_go_by`].
pub(super) struct Inside<'a> {
    /// The frame that was stepped.
    pub f: Frame,
    /// What has changed, and whatever was inside at some time.
    pub touched: &'a BTreeMap<ObjectId, Frame>,
    pub seen: &'a BTreeSet<ObjectId>,
    /// Where something is that a search finds, in the new history and in this side's.
    pub boxes: [&'a Boxes; 2],
    /// What moved on this side, how often that has begun anew, and what of it counts.
    pub since: (&'a Since, u64),
    pub counts: &'a dyn Fn(&ObjectId) -> bool,
}

impl ByWhat {
    pub fn of(runs: &ScriptRuns) -> ByWhat {
        let mut out = ByWhat {
            lines: runs.during(Frame(0), Frame(u64::MAX)).map(|(x, r)| (x, r.clone())).collect(),
            asked: BTreeMap::new(),
            did: BTreeMap::new(),
            searching: Vec::new(),
            searched: BySize::default(),
            met: Met::default(),
        };
        for (i, (_, r)) in out.lines.iter().enumerate() {
            r.by.asked.iter().for_each(|y| out.asked.entry(*y).or_default().push(i));
            r.by.did.iter().for_each(|y| out.did.entry(*y).or_default().push(i));
            if let Some(a) = r.by.around {
                out.searching.push((i, a));
                out.searched.push(i, a);
            }
        }
        out
    }

    /// Whether any searched at all: else nobody needs to say where something is.
    pub fn searches(&self) -> bool {
        !self.searching.is_empty()
    }

    /// The objects whose scripts, in that frame, did something to a thing inside, or went by one that has changed or by what is where they searched.
    pub fn that_go_by(&mut self, inside: &Inside<'_>) -> BTreeSet<ObjectId> {
        let f = inside.f;
        let holds = |i: usize| self.lines[i].1.from <= f && f <= self.lines[i].1.to;
        let mut found: BTreeSet<usize> = BTreeSet::new();
        let (touched, seen) = (inside.touched, inside.seen);
        found.extend(naming(&self.asked, touched.keys(), |y| touched.contains_key(y)));
        found.extend(naming(&self.did, seen.iter(), |y| seen.contains(y)));
        if self.searches() {
            if self.searching.len() <= inside.boxes.iter().map(|b| b.all().len()).sum() {
                let there = |a: &Area| inside.boxes.iter().any(|b| b.any(a));
                found.extend(self.searching.iter().filter(|(i, a)| holds(*i) && there(a)).map(|(i, _)| *i));
            } else {
                for a in inside.boxes.iter().flat_map(|b| b.all()) {
                    found.extend(self.searched.meeting(a));
                }
            }
            let (since, begun) = inside.since;
            if self.met.since != Some((since.from, begun)) {
                self.met = Met { since: Some((since.from, begun)), ..Met::default() };
            }
            for t in &since.trails[self.met.upto..] {
                let met = self.searched.meeting(&t.area);
                if !met.is_empty() {
                    self.met.by.entry(t.id).or_default().extend(met);
                }
            }
            self.met.upto = since.trails.len();
            let counts = self.met.by.iter().filter(|(x, _)| (inside.counts)(x));
            found.extend(counts.flat_map(|(_, lines)| lines).copied());
        }
        found.into_iter().filter(|i| holds(*i)).map(|i| self.lines[i].0).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::notes::Trail;
    use super::super::script_runs::RanBy;
    use super::*;

    fn id(n: u64) -> ObjectId {
        ObjectId::from_u128(u128::from(n))
    }

    /// (@engine-architect) By chance made histories, frame by frame: the same are found as by going over all lines, whether there are more searches than things or fewer, small ones or some as wide as the
    /// world, while more and more things are inside, and also once what moved is gathered anew. Red if what moved is looked at only in its own frame, or a line counts outside its frames.
    #[test]
    fn the_same_are_found_as_by_going_over_all_lines() {
        let mut rng = pe_core::rng::Rng::stream(11, 0);
        let mut n = |below: u64| rng.next_u64() % below;
        let (mut found, mut both) = ([0; 3], [0; 2]);
        for round in 0..200 {
            let mut runs = BTreeMap::<ObjectId, Vec<Run>>::new();
            for x in 100..100 + 1 + n(60) {
                let mut from = n(20);
                while from < 60 {
                    let to = from + n(30);
                    let some = |n: &mut dyn FnMut(u64) -> u64| (0..n(3)).map(|_| id(n(40))).collect::<BTreeSet<_>>();
                    let radius = if n(10) == 0 { 300.0 } else { n(8) as f64 };
                    let at = [n(400) as f64, 0.0, n(40) as f64];
                    let around = (n(2) == 0).then(|| Area { lo: at, hi: at }.grown(radius));
                    let by = Arc::new(RanBy { asked: some(&mut n), did: some(&mut n), around });
                    runs.entry(id(x)).or_default().push(Run { from: Frame(from), to: Frame(to), by });
                    from = to + 1 + n(10);
                }
            }
            let runs = ScriptRuns::read(runs.into_iter().collect()).expect("in order");
            let mut by = ByWhat::of(&runs);
            let (mut touched, mut seen) = (BTreeMap::new(), BTreeSet::new());
            let mut since = Since::new(Frame(0));
            let mut begun = 0;
            let small = |n: &mut dyn FnMut(u64) -> u64| {
                let lo = [n(400) as f64, 0.0, n(40) as f64];
                Area { lo, hi: [lo[0] + n(3) as f64, 1.0, lo[2] + n(3) as f64] }
            };
            for f in 0..80 {
                let f = Frame(f);
                for _ in 0..n(3) {
                    let x = id(n(40));
                    seen.insert(x);
                    if n(2) == 0 {
                        touched.insert(x, f);
                    }
                }
                if n(25) == 0 {
                    // It is another state from now on.
                    (since, begun) = (Since::new(f), begun + 1);
                }
                for _ in 0..n(4) {
                    let t = Trail { id: id(n(60)), from: f, to: f, area: small(&mut n), changed: false };
                    since.looked.push(t.area);
                    since.trails.push(t);
                }
                let boxes = [0, 1].map(|_| Boxes::of((0..n(12)).map(|_| small(&mut n)).collect::<Vec<_>>()));
                // Some that are fixed don't count.
                let counts =
                    |x: &ObjectId| seen.contains(x) && (!x.to_u128().is_multiple_of(5) || touched.contains_key(x));
                let inside = Inside {
                    f,
                    touched: &touched,
                    seen: &seen,
                    boxes: [&boxes[0], &boxes[1]],
                    since: (&since, begun),
                    counts: &counts,
                };
                both[usize::from(by.searching.len() <= boxes.iter().map(|b| b.all().len()).sum())] += 1;
                let got = by.that_go_by(&inside);
                let mut want = BTreeSet::new();
                for (x, r) in runs.during(f, f) {
                    let went = |a: &Area| since.trails.iter().any(|t| t.area.meets(a) && counts(&t.id));
                    let is = [
                        r.by.around.is_some_and(|a| boxes.iter().any(|b| b.any(&a)) || went(&a)),
                        r.by.asked.iter().any(|y| touched.contains_key(y)),
                        r.by.did.iter().any(|y| seen.contains(y)),
                    ];
                    (0..3).filter(|k| is[*k]).for_each(|k| found[k] += 1);
                    want.extend(is.contains(&true).then_some(x));
                }
                assert_eq!(got, want, "round {round}, {f:?}");
            }
        }
        assert!(found.iter().chain(&both).all(|k| *k > 200), "it tests nothing: {found:?}, {both:?}");
    }

    /// Searches of any size are found where they are, and only there. A box that is none is no fault.
    #[test]
    fn searches_of_any_size_are_found_where_they_are() {
        let mut all = BySize::default();
        let at = |x: f64, r: f64| Area { lo: [x; 3], hi: [x; 3] }.grown(r);
        let areas: Vec<Area> = (0..400).map(|i| at(f64::from(i) * 7.0, f64::from(1 << (i % 12)))).collect();
        let odd = [at(1e30, 1.0), at(0.0, f64::INFINITY), at(f64::NAN, 1.0)];
        let areas: Vec<Area> = areas.into_iter().chain(odd).collect();
        areas.iter().enumerate().for_each(|(i, a)| all.push(i, *a));
        for a in &areas {
            let got: BTreeSet<usize> = all.meeting(a).into_iter().collect();
            let want: BTreeSet<usize> = (0..areas.len()).filter(|i| areas[*i].meets(a)).collect();
            assert_eq!(got, want, "{a:?}");
        }
        assert!(all.0.len() < 16, "{} sizes", all.0.len());
    }
}
