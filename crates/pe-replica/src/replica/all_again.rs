//! (Regions, step 4) Everything that two sides have to work out again after a time apart, as several small worlds ([`super::again`]) that
//! have nothing to do with each other. A thing that joins one of them late takes that one back, and none of the others.
//!
//! **They run one after the other,** those with the cells asked for first before the rest. Each knows the cells of the others.
//!
//! **Two become one,** and begin anew, as soon as something shows that they do have to do with each other:
//! - one needs, meets or writes something that lies in the other's cells, or that a side made there;
//! - both took in the same thing from outside, unless that is fixed and as it always was: the ground;
//! - one took in a whole place from outside, and so did the other one, or something of that one lay there at any time;
//! - a thing of the one came near a thing of the other, in a place that is in neither's cells. That shows only once both are done,
//!   by where everything looked and lay.
//!
//! So how the cells are divided at the start decides only how much is done twice, never what comes of it.

use super::again::{About, Again, Counts, Failed, Lacks, Past, Seed, Worked};
use super::notes::Area;
use super::past::{PastError, PastPart};
use super::*;
use pe_core::coords::CellKey;
use pe_world::World;

/// The cells of one small world, with the frame each is worked out from.
type Part = BTreeMap<CellKey, Frame>;

/// Several small worlds ([module docs](self)).
pub struct AllAgain<W: WorldModel> {
    seed: Seed<W>,
    /// What all of them are about; its cells are all cells.
    about: About,
    /// With whichever runs, else here.
    past: Option<[Past; 2]>,
    /// By number, which stays with it. One that was put to another one has no cells any more.
    parts: Vec<Part>,
    left: VecDeque<usize>,
    now: Option<(usize, Again<W>)>,
    done: BTreeMap<usize, Again<W>>,
    counts: Counts,
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// Small worlds for all of `about`'s cells ([`ReplicaImpl::again`] has what each field means), those with one of `first` first.
    pub fn all_again(&self, about: About, past: [Past; 2], first: &BTreeSet<CellKey>) -> AllAgain<W> {
        let parts = divided(&about, &past);
        let mut left: Vec<usize> = (0..parts.len()).collect();
        left.sort_by_key(|&n| !parts[n].keys().any(|c| first.contains(c)));
        AllAgain {
            seed: self.seed(),
            about,
            past: Some(past),
            parts,
            left: left.into(),
            now: None,
            done: BTreeMap::new(),
            counts: Counts::default(),
        }
    }
}

/// `about`'s cells, divided: together stay those that touch at one level, or that something lay in that moved as one with something in
/// the other. What moved as one isn't sent with a part of a history, so of the other side's this machine may know less: then two become
/// one later on, and nothing comes out otherwise.
fn divided(about: &About, past: &[Past; 2]) -> Vec<Part> {
    let all: Part = about.cells.clone();
    let numbers: BTreeMap<CellKey, usize> = all.keys().copied().enumerate().map(|(n, c)| (c, n)).collect();
    let mut of: Vec<usize> = (0..all.len()).collect();
    fn root(of: &mut [usize], mut n: usize) -> usize {
        while of[n] != n {
            of[n] = of[of[n]];
            n = of[n];
        }
        n
    }
    let mut join = |cells: &mut dyn Iterator<Item = CellKey>| {
        let mut one = None;
        for n in cells.filter_map(|c| numbers.get(&c).copied()) {
            let n = root(&mut of, n);
            let to = *one.get_or_insert(n);
            of[n] = to;
        }
    };
    for c in all.keys() {
        // Half of its neighbours: the others name this one.
        let beside = (0..18).map(|n| [n / 9, n / 3 % 3 - 1, n % 3 - 1]).filter(|d| *d > [0, 0, 0]);
        let beside = beside.map(|d: [i128; 3]| CellKey { level: c.level, c: std::array::from_fn(|i| c.c[i] + d[i]) });
        for b in beside {
            join(&mut [*c, b].into_iter());
        }
    }
    for p in past {
        for (_, n) in p.notes.frames(about.apart, Frame(u64::MAX)) {
            n.awake.groups.iter().for_each(|g| join(&mut g.iter().copied()));
        }
    }
    let mut parts: BTreeMap<usize, Part> = BTreeMap::new();
    for (n, (c, f)) in all.into_iter().enumerate() {
        let root = root(&mut of, n);
        parts.entry(root).or_default().insert(c, f);
    }
    parts.into_values().collect()
}

/// Whether a thing of the one came near one of the other at any time.
fn came_near(a: &BTreeMap<ObjectId, Vec<(Frame, Area)>>, b: &BTreeMap<ObjectId, Vec<(Frame, Area)>>) -> bool {
    // Where each lay goes for until it looked anew.
    let spans = |at: &[(Frame, Area)]| -> Vec<(Frame, Frame, Area)> {
        let ends = at.iter().skip(1).map(|(f, _)| *f).chain([Frame(u64::MAX)]);
        at.iter().zip(ends).map(|((from, area), to)| (*from, to, *area)).collect()
    };
    #[allow(clippy::type_complexity)]
    let all = |of: &BTreeMap<ObjectId, Vec<(Frame, Area)>>| -> Vec<(Area, Vec<(Frame, Frame, Area)>)> {
        let whole = |at: &[(Frame, Area)]| at.iter().map(|(_, a)| *a).reduce(Area::with);
        of.values().filter_map(|at| Some((whole(at)?, spans(at)))).collect()
    };
    let (a, b) = (all(a), all(b));
    a.iter().any(|(whole, at)| {
        let near = b.iter().filter(|(w, _)| w.meets(whole));
        // One that looked twice in a frame has a span without length, and is somewhere in it all the same.
        let meets = |x: &(Frame, Frame, Area), y: &(Frame, Frame, Area)| x.0 <= y.1 && y.0 <= x.1 && x.2.meets(&y.2);
        near.flat_map(|(_, of)| of).any(|y| at.iter().any(|x| meets(x, y)))
    })
}

impl<W: WorldModel<Saved = World> + Clone> AllAgain<W> {
    /// Steps on until all of them are at `to`, by at most `frames` of them. Whether they are. After [`Failed::Lacks`] it goes on where it
    /// was.
    pub fn run(&mut self, to: Frame, frames: u64) -> Result<bool, Failed> {
        let mut frames = frames;
        loop {
            let (n, mut again) = match self.now.take() {
                Some(now) => now,
                None => match self.left.pop_front() {
                    Some(n) => (n, self.begin(n)?),
                    None if self.join_those_that_met() => continue,
                    None => return Ok(true),
                },
            };
            let before = again.counts.stepped;
            let done = again.run(to, frames);
            frames = frames.saturating_sub(again.counts.stepped - before);
            match done {
                Ok(true) => {
                    self.past = Some(again.take_past());
                    self.done.insert(n, again);
                }
                Err(Failed::Meets) => {
                    let met = again.met().clone();
                    self.count(&again);
                    self.past = Some(again.take_past());
                    self.join(n, met);
                }
                done => {
                    self.now = Some((n, again));
                    return done;
                }
            }
        }
    }

    fn begin(&mut self, n: usize) -> Result<Again<W>, Failed> {
        let part = &self.parts[n];
        let others = self.parts.iter().enumerate().filter(|(m, _)| *m != n);
        let about = About {
            cells: part.clone(),
            others: others.flat_map(|(m, p)| p.keys().map(move |c| (*c, m))).collect(),
            ..self.about.clone()
        };
        let past = self.past.take().ok_or(Failed::NoState)?;
        self.seed.begin(about, past).map_err(|(why, past)| {
            self.past = Some(past);
            self.left.push_front(n);
            why
        })
    }

    fn count(&mut self, a: &Again<W>) {
        self.counts.stepped += a.counts.stepped;
        self.counts.back += a.counts.back;
        self.counts.joined += a.counts.joined;
    }

    /// `n` and all of `met` begin anew as one, before any other.
    fn join(&mut self, n: usize, met: BTreeSet<usize>) {
        for m in met.into_iter().filter(|m| *m != n) {
            let cells = std::mem::take(&mut self.parts[m]);
            self.parts[n].extend(cells);
            self.left.retain(|l| *l != m);
            if let Some(a) = self.done.remove(&m) {
                self.count(&a);
            }
        }
        if let Some(a) = self.done.remove(&n) {
            self.count(&a);
        }
        self.left.push_front(n);
    }

    /// All are done: those that came near each other are joined. Whether there were any.
    fn join_those_that_met(&mut self) -> bool {
        struct Known {
            n: usize,
            paths: BTreeMap<ObjectId, Vec<(Frame, Area)>>,
            took: BTreeSet<ObjectId>,
            cells: BTreeSet<CellKey>,
            /// Where anything of it lay.
            lay: BTreeSet<CellKey>,
        }
        let of = |(n, a): (&usize, &Again<W>)| {
            let cells: BTreeSet<CellKey> = a.has_cells().copied().collect();
            let lay = a.went().into_iter().flatten().chain(cells.iter().copied()).collect();
            Known { n: *n, paths: a.paths(), took: a.took_in(), cells, lay }
        };
        let known: Vec<Known> = self.done.iter().map(of).collect();
        for (i, a) in known.iter().enumerate() {
            let one = |b: &&Known| {
                !b.took.is_disjoint(&a.took)
                    || !b.lay.is_disjoint(&a.cells)
                    || !b.cells.is_disjoint(&a.lay)
                    || came_near(&b.paths, &a.paths)
            };
            let (n, met) = (&a.n, known[i + 1..].iter().filter(one).map(|b| b.n).collect::<BTreeSet<usize>>());
            if !met.is_empty() {
                self.join(*n, met);
                return true;
            }
        }
        false
    }

    /// What the one that runs needs to go on, after [`Failed::Lacks`].
    pub fn lacks(&self) -> Option<&Lacks> {
        self.now.as_ref().map(|(_, a)| a.lacks())
    }

    /// [`Again::give`]. It is there for the later ones too.
    pub fn give(&mut self, side: usize, part: Option<PastPart>) -> Result<(), PastError> {
        match &mut self.now {
            Some((_, a)) => a.give(side, part),
            None => Ok(()),
        }
    }

    /// What came of each, once all are done. They have nothing in common, and come in together.
    pub fn worked(&mut self) -> Result<Vec<Worked>, Failed> {
        self.done.values_mut().map(Again::worked).collect()
    }

    /// Those that are done, to look at.
    pub fn parts(&self) -> impl Iterator<Item = &Again<W>> {
        self.done.values()
    }

    /// How much was done, what was thrown away with it.
    pub fn counts(&self) -> Counts {
        let mut all = self.counts;
        for a in self.done.values().chain(self.now.iter().map(|(_, a)| a)) {
            all.stepped += a.counts.stepped;
            all.back += a.counts.back;
            all.joined += a.counts.joined;
            all.gone_over += a.counts.gone_over;
            all.boxes += a.counts.boxes;
            all.looked_up += a.counts.looked_up;
            all.later += a.counts.later;
        }
        all
    }
}
