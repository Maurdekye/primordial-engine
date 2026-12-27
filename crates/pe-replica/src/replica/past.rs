//! (Regions, step 4) One side's history of some places, as another machine gets it: whoever works cells out again
//! ([`super::again`]) needs both sides', and has at most its own part of one.
//!
//! **What is asked for** are cubes, as [`pe_world::here::cells_around`] names them for a box, from a frame on. What comes ([`PastPart`]):
//! - **States** at the frames kept, which are the same on every machine: at the first of them all that lies there, with whole
//!   groups and units, and at each later one only what is another than in the one before. So what rests is sent once, and so is the
//!   ground under what moves.
//! - **The notes** ([`super::notes`]) of all that was there at some time.
//! - **Whatever looked in from elsewhere,** if a cube was asked for with all in it: its states and notes too.
//!
//! **It says what it is of,** at each frame: a giver has only some of the cubes, or had them only for some time, and one that stood
//! there loaded while its player was elsewhere is no source ([`Past::part`]'s `right`). What is missing is asked of somebody else
//! ([`Past::lacks`]). Nothing here is a proof: what comes of it is compared like any state.
//!
//! What belongs to no place isn't in it: the world of the small world follows that from the actions.

use pe_core::coords::{CellKey, cell_size};
use pe_physics::GroupedImage;
use pe_seams::presence::{read_cell, read_varint, write_cell, write_varint};
use pe_seams::returning::Cube;
use pe_world::World;
use pe_world::here::{CellState, Here, Known, cells_around};

use super::again::Past;
use super::by_group::groups_of;
use super::cells::{Arrival, things_of};
use super::notes::{Act, Area, Notes, Trail, Went};
use super::script_runs::{RanBy, Run, ScriptRuns};
use super::*;

/// The history of some places from one side, from the state at or before a frame up to another one ([module docs](self)).
#[derive(Clone, Debug)]
pub struct PastPart {
    /// By frame, the first of them whole.
    pub steps: Vec<PastStep>,
    pub notes: Notes,
    pub from: Frame,
    pub to: Frame,
}

/// What of one kept state is another than in the one before it.
#[derive(Clone, Debug)]
pub struct PastStep {
    /// What is new or another there, with its whole groups and units, and the cells it is all of from there on. Something fixed that a
    /// group leans on and that is as it was isn't in it.
    pub came: Arrival,
    /// What went since: it is gone, or elsewhere.
    pub gone: BTreeSet<ObjectId>,
}

/// Why a [`PastPart`] can't be taken. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PastError {
    Malformed,
    Arrival(super::cells::ArrivalError),
    /// Its states and what is here already don't go together: one of the two is wrong.
    Unlike,
}

/// Whether a cell is one of these cubes, or lies in one that is meant with all in it. It is asked of each place that is named in thousands of frames, so it doesn't go through all of them.
fn in_cubes(cubes: &[(CellKey, bool)]) -> impl Fn(&CellKey) -> bool {
    let each: BTreeSet<CellKey> = cubes.iter().map(|(q, _)| *q).collect();
    let whole: Vec<CellKey> = cubes.iter().filter(|(_, within)| *within).map(|(q, _)| *q).collect();
    move |c| {
        let holds = |q: &CellKey| {
            let up = q.level - c.level;
            up > 0 && (0..3).all(|a| c.c[a] >> up == q.c[a])
        };
        each.contains(c) || whole.iter().any(holds)
    }
}

/// Whether one of `cubes` stands for this one, with all in it if it is meant so.
pub(super) fn is_among(cubes: &BTreeSet<Cube>, (c, within): &Cube) -> bool {
    let holds = |q: &CellKey| q.level > c.level && (0..3).all(|a| c.c[a] >> (q.level - c.level).min(127) == q.c[a]);
    cubes.contains(&(*c, true))
        || !within && cubes.contains(&(*c, false))
        || cubes.iter().any(|(q, all)| *all && holds(q))
}

/// What `world` has in the places of `now`, a newer copy of them of the same frame, and what isn't there any more by that one: it lies elsewhere by now, or is
/// gone. With it goes what it touches here, wherever that lies, since that is as old.
///
/// Not what is here only since something leans on it or hangs on it ([`World::is_alone`]): how large it is isn't known here then, so where it lies says nothing. A wall of 2 m counted as in
/// the largest place of all, and an answer about that one, which didn't name it, would have taken it from under what stands there.
fn outdated(world: &World, image: &GroupedImage, now: &Arrival) -> Option<BTreeSet<ObjectId>> {
    let of: Vec<Cube> = now.cells.iter().map(|(c, known)| (*c, known.within)).collect();
    let mut more = world.things_in(&of);
    more.retain(|x| !world.is_alone(*x));
    more.extend(world.gone_in(&of));
    let mut out = BTreeSet::new();
    loop {
        more.retain(|x| !now.ids.contains(x) && !out.contains(x));
        out.extend(std::mem::take(&mut more));
        more.extend(world.would_go(out.iter().copied()));
        let held: Vec<ObjectId> = now.ids.iter().chain(&out).copied().filter(|&x| image.holds(x)).collect();
        let along = image.only(&held).ok()?.1;
        more.extend(along.into_iter().filter(|x| !image.has_static(*x)));
        if more.iter().all(|x| now.ids.contains(x) || out.contains(x)) {
            return Some(out);
        }
    }
}

/// A state with `now`, a newer copy of some of it, in place of what it had of that, and without `old`. `None` if the two don't go together so.
fn with_newer(
    (world, image): (&World, &GroupedImage),
    now: &Arrival,
    old: &BTreeSet<ObjectId>,
) -> Option<(World, GroupedImage)> {
    let held: Vec<ObjectId> = now.ids.iter().chain(old).copied().filter(|&x| image.holds(x)).collect();
    let image = image.replaced(&now.image, &held).ok()?;
    let mut world = world.clone();
    if !old.is_empty() {
        world.unload(old.iter().copied()).ok()?;
    }
    world.put_in(&now.world, &now.ids).ok()?;
    Some((world, image))
}

/// The space of a cube.
fn space_of(c: &CellKey, origin: Pos) -> Option<Area> {
    let edge = cell_size(c.level)?;
    let chunk = |v: i128| i64::try_from(if c.level < 0 { v >> -c.level } else { v.checked_shl(c.level as u32)? }).ok();
    let into = |v: i128| if c.level < 0 { (v - ((v >> -c.level) << -c.level)) as f64 * edge } else { 0.0 };
    let at = Pos::at_chunk([chunk(c.c[0])?, chunk(c.c[1])?, chunk(c.c[2])?]).ok()?;
    let lo = (at.checked_add(Offset(c.c.map(into))).ok()? - origin).0;
    Some(Area { lo, hi: lo.map(|v| v + edge) })
}

/// What of `now` isn't the same in `was`, two states of one side, among `of`.
fn changed(of: &BTreeSet<ObjectId>, was: (&World, &GroupedImage), now: (&World, &GroupedImage)) -> BTreeSet<ObjectId> {
    let moved: BTreeSet<ObjectId> = now.1.body_rows_since(Some(was.1)).into_iter().map(|(x, _)| x).collect();
    of.iter().copied().filter(|x| moved.contains(x) || !now.0.same_object(was.0, *x)).collect()
}

/// `a` without the fixed things that only came because something leans on them, and are none of `new`; and of these no more than
/// is among `all`, or what of a house was there for its place alone would come whole once it changes.
fn lean(a: Arrival, new: &BTreeSet<ObjectId>, all: &BTreeSet<ObjectId>, world: &World) -> Option<Arrival> {
    let stays: Vec<ObjectId> = a.ids.iter().copied().filter(|x| new.contains(x) || !a.image.has_static(*x)).collect();
    let mut ids = world.units(stays.iter().copied());
    ids.extend(stays);
    ids.retain(|x| all.contains(x));
    let image = a.image.without_fixed(a.ids.iter().copied().filter(|x| !ids.contains(x)));
    let world = world.part_of(&ids).ok()?;
    Some(Arrival { ids, image, world, ..a })
}

impl Past {
    /// As it was at the start of `f`: nothing of what came after that is in it.
    pub(super) fn below(mut self, f: Frame) -> Past {
        let _ = self.states.split_off(&f.next());
        self.notes = self.notes.below(f);
        self
    }

    /// What of `cubes` this has from the newest state at or before `from` on, up to `to`, with `right` saying whether what it has of
    /// a cube, with `true` of all in it, is this side's history at that frame. `None` without a state from so far back, if `to` lies before
    /// that, or if not all that happened since then is written down: whoever gets it takes it for whole.
    pub fn part(
        &self,
        cubes: &[(CellKey, bool)],
        from: Frame,
        to: Frame,
        origin: Pos,
        right: &dyn Fn(Frame, &CellKey, &Known) -> bool,
    ) -> Option<PastPart> {
        let (&from, _) = self.states.range(..=from).next_back()?;
        (from <= to && self.notes.whole_from() <= from).then_some(())?;
        // Whatever looked in from outside.
        let spaces: Vec<Area> =
            cubes.iter().filter(|(_, within)| *within).filter_map(|(c, _)| space_of(c, origin)).collect();
        let looked: BTreeSet<ObjectId> = if spaces.is_empty() {
            BTreeSet::new()
        } else {
            let into = |t: &&Trail| spaces.iter().any(|s| s.meets(&t.area));
            self.notes.trails(from, to).filter(into).map(|t| t.id).collect()
        };

        let mut steps = Vec::new();
        let mut things: BTreeSet<ObjectId> = looked.clone();
        let mut before: Option<(&World, &GroupedImage, BTreeSet<ObjectId>)> = None;
        for (&f, (world, key)) in self.states.range(from..=to) {
            let image = groups_of(key)?;
            let has = |(c, within): &(CellKey, bool)| world.here().of_cube(c, *within);
            let cells: Vec<(CellKey, Known)> =
                cubes.iter().flat_map(has).filter(|(c, known)| right(f, c, known)).collect();
            let of: Vec<(CellKey, bool)> = cells.iter().map(|(c, known)| (*c, known.within)).collect();
            let mut named = world.things_in(&of);
            named.extend(world.gone_in(&of));
            named.extend(looked.iter().copied().filter(|&x| world.store().exists(x)));
            let all = things_of(f, Some(world), key, named)?;
            let (came, gone) = match &before {
                None => (all.clone(), BTreeSet::new()),
                Some((w, i, had)) => {
                    let mut new = changed(&all.ids, (*w, *i), (world, image));
                    new.extend(all.ids.difference(had));
                    let gone = had.difference(&all.ids).copied().collect();
                    (lean(things_of(f, Some(world), key, new.iter().copied())?, &new, &all.ids, world)?, gone)
                }
            };
            things.extend(&all.ids);
            before = Some((world, image, all.ids));
            steps.push(PastStep { came: Arrival { cells, ..came }, gone });
        }
        // Whichever script elsewhere searched there may find something else now.
        let spaces: Vec<Area> = cubes.iter().filter_map(|(c, _)| space_of(c, origin)).collect();
        let meets = |a: &Area| spaces.iter().any(|s| s.meets(a));
        let notes = self.notes.part(from, to, &things, in_cubes(cubes), meets);
        Some(PastPart { steps, notes, from, to })
    }

    /// Takes in a part of its side's history. `like`: this machine's own, which has states of the same frames; what comes of another
    /// one isn't needed. What this has of the same places may be older, and doesn't count any more.
    pub fn add(&mut self, p: PastPart, like: &Past) -> Result<(), PastError> {
        let first = self.states.is_empty();
        let (mut states, mut given) = (self.states.clone(), self.given.clone());
        let mut all: Option<Arrival> = None;
        for step in p.steps {
            let now = step.on(all.take()).ok_or(PastError::Unlike)?;
            let f = now.at;
            if let Some((world, key)) = states.get(&f).or(like.states.get(&f)) {
                let (world, image) = match states.contains_key(&f) {
                    true => (world.clone(), groups_of(key).ok_or(PastError::Unlike)?.clone()),
                    false => nothing_of(world, key).ok_or(PastError::Unlike)?,
                };
                // If they don't go together without all of that, what is outdated stays, but for what the newer copy names. Then the places don't count as given.
                let old = outdated(&world, &image, &now);
                let without = old.and_then(|old| Some((with_newer((&world, &image), &now, &old)?, old)));
                let fits = without.is_some();
                let (with, old) = match without {
                    Some((with, old)) => (Some(with), old),
                    None => (with_newer((&world, &image), &now, &BTreeSet::new()), BTreeSet::new()),
                };
                let lay: BTreeSet<CellKey> = if old.is_empty() {
                    BTreeSet::new()
                } else {
                    let places = world.places();
                    old.iter().filter_map(|x| places.cell(*x)).collect()
                };
                let (mut world, image) = with.ok_or(PastError::Unlike)?;
                let mut here = world.here().clone();
                // The largest are here in any world.
                let small = here.all_from().unwrap_or(i32::MAX);
                // Where something was taken out that isn't among what came, it is to be asked for.
                lay.into_iter().filter(|c| c.level < small).for_each(|c| here.forget(c, false));
                now.cells.iter().filter(|(c, _)| c.level < small).for_each(|&(c, known)| here.set(c, known));
                if fits {
                    given.entry(f).or_default().extend(now.cells.iter().map(|&(c, known)| (c, known.within)));
                }
                world.set_here(here);
                world.sizes_were_wrong(&now.cells.iter().map(|&(c, known)| (c, known.within)).collect());
                states.insert(f, (world, Arc::new(Keyframe::Grouped(image))));
            }
            all = Some(now);
        }
        (self.states, self.given) = (states, given);
        self.notes.take_in(p.notes, first);
        Ok(())
    }

    /// What isn't here of all that may lie in the box from `lo` to `hi` at the state at `k`: to be asked for as it stands. Nothing if
    /// all is.
    pub fn lacks(&self, k: Frame, lo: Pos, hi: Pos) -> Vec<(CellKey, bool)> {
        self.lacks_by(k, lo, hi, &mut Looked::default())
    }

    /// The same for one box after the other: each cube of a state is looked at once, however many boxes reach into it. The larger ones are common to all that lie near each other.
    /// `looked` is good for as long as nothing is added to this side.
    pub(super) fn lacks_by(&self, k: Frame, lo: Pos, hi: Pos, looked: &mut Looked) -> Vec<(CellKey, bool)> {
        let around = cells_around(lo, hi);
        let Some((world, _)) = self.states.get(&k) else { return around };
        let is_here = world.here().around(lo, hi).is_here();
        // What lies in memory and somebody else had later is to be asked for as well.
        let whole = |(c, within): &(CellKey, bool)| {
            world.here().of_cube(c, *within).first().is_some_and(|(is, known)| is == c && (known.within || !*within))
        };
        if looked.at != Some(k) {
            *looked = Looked { at: Some(k), of: BTreeMap::new() };
        }
        let mut is = |c: &(CellKey, bool)| {
            *looked.of.entry(*c).or_insert_with(|| if self.is_newest(k, world, c) { Some(whole(c)) } else { None })
        };
        around.into_iter().filter(|c| is(c).is_none_or(|whole| !(is_here || whole))).collect()
    }
}

/// What [`Past::lacks_by`] found of each cube of one state: `None` if somebody else had it later, else whether all of it is here.
#[derive(Clone, Debug, Default)]
pub(super) struct Looked {
    at: Option<Frame>,
    of: BTreeMap<Cube, Option<bool>>,
}

/// The world and the physics of a state with nothing in it but what belongs to no place, and every place missing.
fn nothing_of(world: &World, key: &Keyframe) -> Option<(World, GroupedImage)> {
    let mut empty = world.part([]).ok()?;
    empty.set_here(Here::only_from(pe_core::coords::MAX_LEVEL + 1));
    Some((empty, groups_of(key)?.only(&[]).ok()?.0))
}

impl PastStep {
    /// All of its state: what came, and what is as it was in `before`, all of the one before it.
    fn on(self, before: Option<Arrival>) -> Option<Arrival> {
        let mut all = self.came;
        let Some(b) = before else { return Some(all) };
        let stays: BTreeSet<ObjectId> =
            b.ids.iter().copied().filter(|x| !all.ids.contains(x) && !self.gone.contains(x)).collect();
        let bodies: Vec<ObjectId> = stays.iter().copied().filter(|&x| b.image.holds(x)).collect();
        // Whole groups stay, or one of them would have come. What is fixed may be another now.
        let (image, along) = b.image.only(&bodies).ok()?;
        if along.iter().any(|&x| !all.image.has_static(x)) {
            return None;
        }
        let image = image.without_fixed(along).at_frame_of(&all.image).ok()?;
        all.image = all.image.with(&image).ok()?;
        all.world.put_in(&b.world, &stays).ok()?;
        all.ids.extend(stays);
        Some(all)
    }
}

const VERSION: u8 = 3;
/// How many places all the states of one answer may name together. A few bytes can stand for many of them, and whoever reads it needs memory for each.
const MOST_LAID: usize = 1 << 22;
/// Boxes go in eighths of a metre, rounded outwards.
const FINE: f64 = 8.0;
/// Beyond this many metres from the origin no box is kept so.
const FARTHEST: f64 = 1.0e15;

/// In place of how a place is: as it was named last.
const SAME: u8 = 4;

struct Out {
    bytes: Vec<u8>,
    things: Vec<ObjectId>,
    cells: Vec<CellKey>,
    who: Vec<MemberKey>,
    base: u64,
}

impl Out {
    fn n(&mut self, v: usize) {
        write_varint(&mut self.bytes, v as i128);
    }

    fn frame(&mut self, f: Frame) {
        write_varint(&mut self.bytes, i128::from(f.0) - i128::from(self.base));
    }

    fn thing(&mut self, x: &ObjectId) {
        let at = self.things.binary_search(x).expect("listed");
        self.n(at);
    }

    fn list(&mut self, xs: &[ObjectId]) {
        self.n(xs.len());
        xs.iter().for_each(|x| self.thing(x));
    }

    fn cell(&mut self, c: &CellKey) {
        let at = self.cells.binary_search(c).expect("listed");
        self.n(at);
    }

    /// 0 for none, else one more than its place.
    fn maybe_cell(&mut self, c: Option<&CellKey>) {
        let at = c.map_or(0, |c| 1 + self.cells.binary_search(c).expect("listed"));
        self.n(at);
    }

    /// The places of a state, by their number in `all`. Mostly they are those of the one before it, as they were: a number says how many follow on each other so, then comes one that doesn't.
    /// `was`: how each was named last.
    fn laid(
        &mut self,
        cells: &[(CellKey, Known)],
        all: &BTreeMap<CellKey, usize>,
        was: &mut [Option<Known>],
    ) -> Option<()> {
        self.n(cells.len());
        let (mut run, mut next) = (0, 0);
        for (c, known) in cells {
            let at = *all.get(c)?;
            let same = was[at] == Some(*known);
            if same && at == next {
                (run, next) = (run + 1, at + 1);
                continue;
            }
            self.n(run);
            self.n(at);
            let (kind, since) = match known.state {
                CellState::Whole { since } => (0, since),
                CellState::Started { since } => (1, since),
                // One that is still on its way brings nothing.
                CellState::Coming => return None,
            };
            self.bytes.push(if same { SAME } else { kind | u8::from(known.within) << 1 });
            if !same {
                self.frame(since);
            }
            (was[at], run, next) = (Some(*known), 0, at + 1);
        }
        if run > 0 {
            self.n(run);
        }
        Some(())
    }

    fn area(&mut self, a: &Area) -> Option<()> {
        for i in 0..3 {
            let (lo, hi) = (a.lo[i].max(-FARTHEST), a.hi[i].min(FARTHEST));
            (lo <= hi).then_some(())?;
            let (lo, hi) = ((lo * FINE).floor() as i128, (hi * FINE).ceil() as i128);
            write_varint(&mut self.bytes, lo);
            write_varint(&mut self.bytes, hi - lo);
        }
        Some(())
    }
}

struct In<'a> {
    b: &'a [u8],
    things: Vec<ObjectId>,
    cells: Vec<CellKey>,
    who: Vec<MemberKey>,
    base: u64,
}

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, rest) = self.b.split_at_checked(n)?;
        self.b = rest;
        Some(a)
    }

    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn n(&mut self) -> Option<usize> {
        read_varint(&mut self.b)?.try_into().ok()
    }

    /// A list whose items take `least` bytes or more each, so that no number makes room for more than there is.
    fn all<T>(&mut self, least: usize, mut one: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.n()?;
        (n <= self.b.len() / least).then_some(())?;
        (0..n).map(|_| one(self)).collect()
    }

    fn frame(&mut self) -> Option<Frame> {
        Some(Frame(read_varint(&mut self.b)?.checked_add(i128::from(self.base))?.try_into().ok()?))
    }

    fn thing(&mut self) -> Option<ObjectId> {
        let at = self.n()?;
        self.things.get(at).copied()
    }

    fn cell(&mut self) -> Option<CellKey> {
        let at = self.n()?;
        self.cells.get(at).copied()
    }

    fn maybe_cell(&mut self) -> Option<Option<CellKey>> {
        match self.n()? {
            0 => Some(None),
            at => self.cells.get(at - 1).copied().map(Some),
        }
    }

    /// What [`Out::laid`] wrote. `left`: how many more places may be named in all.
    fn laid(&mut self, all: &[CellKey], was: &mut [Option<Known>], left: &mut usize) -> Option<Vec<(CellKey, Known)>> {
        let n = self.n()?;
        *left = left.checked_sub(n)?;
        let mut out = Vec::new();
        let mut next = 0;
        while out.len() < n {
            let run = self.n().filter(|run| *run <= n - out.len())?;
            for _ in 0..run {
                out.push((*all.get(next)?, (*was.get(next)?)?));
                next += 1;
            }
            if out.len() == n {
                break;
            }
            let at = self.n()?;
            let c = *all.get(at)?;
            let known = match self.bytes::<1>()? {
                [SAME] => (*was.get(at)?)?,
                [how @ 0..SAME] => {
                    let since = self.frame()?;
                    let state = if how & 1 == 0 { CellState::Whole { since } } else { CellState::Started { since } };
                    Known { state, within: how & 2 != 0 }
                }
                _ => return None,
            };
            was[at] = Some(known);
            out.push((c, known));
            next = at + 1;
        }
        Some(out)
    }

    fn area(&mut self) -> Option<Area> {
        let (mut lo, mut hi) = ([0.0; 3], [0.0; 3]);
        for i in 0..3 {
            let (at, long) = (read_varint(&mut self.b)?, read_varint(&mut self.b)?);
            let most = (FARTHEST * FINE) as i128 + 1;
            ((-most..=most).contains(&at) && (0..=2 * most).contains(&long)).then_some(())?;
            (lo[i], hi[i]) = (at as f64 / FINE, (at + long) as f64 / FINE);
        }
        Some(Area { lo, hi })
    }
}

impl PastPart {
    /// It as bytes: `version u8 ‖ the first frame ‖ the last ‖ the things ‖ the cells ‖ the members ‖ the places of the
    /// states ‖ each state, with its places, what went and an arrival's bytes without them ‖ the trails ‖ the frames' other notes ‖ what the scripts on each
    /// object went by`. `None` for physics without bytes ([`Arrival::to_bytes`]).
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        let frames: Vec<(Frame, &super::notes::FrameNotes)> = self.notes.frames(self.from, self.to).collect();
        let trails: Vec<&Trail> = self.notes.trails(self.from, self.to).collect();
        let mut things: BTreeSet<ObjectId> = self.steps.iter().flat_map(|s| &s.gone).copied().collect();
        things.extend(trails.iter().map(|t| t.id));
        for (x, runs) in self.notes.runs().by_object() {
            things.insert(*x);
            things.extend(runs.iter().flat_map(|r| r.by.asked.iter().chain(&r.by.did)).copied());
        }
        let (mut cells, mut who) = (BTreeSet::new(), BTreeSet::new());
        for (_, n) in &frames {
            things.extend(n.went.iter().map(|w| w.id).chain(n.written.iter().copied()));
            cells.extend(n.went.iter().flat_map(|w| w.was.into_iter().chain(w.is)));
            for a in &n.acts {
                things.extend(a.names.iter().chain(&a.reads).chain(&a.did));
                things.extend(a.needs.iter().map(needed));
                cells.extend(&a.cells);
                who.insert(a.author);
            }
        }
        let mut out = Out {
            bytes: vec![VERSION],
            things: things.into_iter().collect(),
            cells: cells.into_iter().collect(),
            who: who.into_iter().collect(),
            base: self.from.0,
        };
        out.bytes.extend(self.from.0.to_le_bytes());
        out.frame(self.to);
        out.n(out.things.len());
        out.things.iter().for_each(|x| out.bytes.extend(x.to_u128().to_le_bytes()));
        out.n(out.cells.len());
        out.cells.iter().for_each(|c| write_cell(&mut out.bytes, c));
        out.n(out.who.len());
        out.who.iter().for_each(|m| out.bytes.extend(m.0));

        // In the order in which they come, so that those of a state mostly follow on each other.
        let (mut laid, mut at) = (Vec::new(), BTreeMap::new());
        let named = self.steps.iter().map(|s| s.came.cells.len()).sum::<usize>();
        (named <= MOST_LAID).then_some(())?;
        for (c, _) in self.steps.iter().flat_map(|s| &s.came.cells) {
            at.entry(*c).or_insert_with(|| {
                laid.push(*c);
                laid.len() - 1
            });
        }
        out.n(laid.len());
        laid.iter().for_each(|c| write_cell(&mut out.bytes, c));
        let mut was = vec![None; laid.len()];

        out.n(self.steps.len());
        for s in &self.steps {
            out.laid(&s.came.cells, &at, &mut was)?;
            out.list(&s.gone.iter().copied().collect::<Vec<_>>());
            let came = Arrival { cells: Vec::new(), ..s.came.clone() }.to_bytes()?;
            out.n(came.len());
            out.bytes.extend(came);
        }
        out.n(trails.len());
        for t in trails {
            out.thing(&t.id);
            out.frame(t.from);
            out.n(usize::try_from(t.to.0.checked_sub(t.from.0)?).ok()?);
            out.bytes.push(u8::from(t.changed));
            out.area(&t.area)?;
        }
        out.n(frames.len());
        for (f, n) in frames {
            out.frame(f);
            out.n(n.went.len());
            for w in &n.went {
                out.thing(&w.id);
                out.maybe_cell(w.was.as_ref());
                out.maybe_cell(w.is.as_ref());
                out.bytes.extend(w.what.0);
            }
            out.n(n.acts.len());
            for a in &n.acts {
                out.bytes.extend(a.entry.0.0);
                let by = out.who.binary_search(&a.author).expect("listed");
                out.n(by);
                out.bytes.push(u8::from(a.common));
                [&a.names, &a.reads, &a.did].into_iter().for_each(|xs| out.list(xs));
                out.n(a.cells.len());
                a.cells.iter().for_each(|c| out.cell(c));
                out.n(a.needs.len());
                for need in &a.needs {
                    out.bytes.push(u8::from(matches!(need, pe_seams::Needs::ChildrenOf(_))));
                    out.thing(&needed(need));
                }
            }
            out.list(&n.written);
        }
        let runs = self.notes.runs().by_object();
        out.n(runs.len());
        for (x, runs) in runs {
            out.thing(x);
            out.n(runs.len());
            for r in runs {
                out.frame(r.from);
                out.n(usize::try_from(r.to.0.checked_sub(r.from.0)?).ok()?);
                [&r.by.asked, &r.by.did].into_iter().for_each(|xs| out.list(&xs.iter().copied().collect::<Vec<_>>()));
                out.bytes.push(u8::from(r.by.around.is_some()));
                r.by.around.as_ref().map_or(Some(()), |a| out.area(a))?;
            }
        }
        Some(out.bytes)
    }

    /// [`Self::to_bytes`] read by a machine with `own` history of the same frames.
    pub fn from_bytes(bytes: &[u8], own: &Past) -> Result<PastPart, PastError> {
        let mut b = In { b: bytes, things: Vec::new(), cells: Vec::new(), who: Vec::new(), base: 0 };
        let raw = Raw::read(&mut b).filter(|_| b.b.is_empty()).ok_or(PastError::Malformed)?;
        let (world, key) = own.states.values().next().ok_or(PastError::Unlike)?;
        let image = groups_of(key).ok_or(PastError::Unlike)?;
        let mut steps = Vec::new();
        // Everything fixed that has come so far, as it was last: what moves later may lean on it.
        let mut fixed = image.only(&[]).map_err(|_| PastError::Unlike)?.0;
        for (cells, gone, came) in raw.steps {
            let came = Arrival::from_bytes_over(came, world, &fixed).map_err(PastError::Arrival)?;
            // Its places come before it, and nowhere else.
            came.cells.is_empty().then_some(()).ok_or(PastError::Malformed)?;
            let came = Arrival { cells, ..came };
            let new = came.image.only_fixed();
            let had: Vec<ObjectId> = new.objects().filter(|x| fixed.holds(*x)).collect();
            let then = fixed.at_frame_of(&new).and_then(|f| f.replaced(&new, &had));
            fixed = then.map_err(|_| PastError::Unlike)?;
            steps.push(PastStep { came, gone: gone.into_iter().collect() });
        }
        let within = |f: Frame| (raw.from..=raw.to).contains(&f);
        let rising = steps.windows(2).all(|w| w[0].came.at < w[1].came.at) && steps.iter().all(|s| within(s.came.at));
        if !rising || steps.is_empty() {
            return Err(PastError::Malformed);
        }
        Ok(PastPart { steps, notes: raw.notes, from: raw.from, to: raw.to })
    }
}

fn needed(n: &pe_seams::Needs) -> ObjectId {
    match n {
        pe_seams::Needs::Object(x) | pe_seams::Needs::ChildrenOf(x) => *x,
    }
}

/// The bytes of a [`PastPart`], its states not read yet.
struct Raw<'a> {
    from: Frame,
    to: Frame,
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    steps: Vec<(Vec<(CellKey, Known)>, Vec<ObjectId>, &'a [u8])>,
    notes: Notes,
}

impl<'a> Raw<'a> {
    fn read(b: &mut In<'a>) -> Option<Raw<'a>> {
        (b.bytes::<1>()? == [VERSION]).then_some(())?;
        b.base = u64::from_le_bytes(b.bytes()?);
        let (from, to) = (Frame(b.base), b.frame()?);
        (from <= to).then_some(())?;
        b.things = b.all(16, |b| Some(ObjectId::from_u128(u128::from_le_bytes(b.bytes()?))))?;
        b.cells = b.all(4, |b| read_cell(&mut b.b))?;
        b.who = b.all(32, |b| Some(MemberKey(b.bytes()?)))?;
        let laid = b.all(4, |b| read_cell(&mut b.b))?;
        let (mut was, mut left) = (vec![None; laid.len()], MOST_LAID);
        let steps = b.all(3, |b| {
            let cells = b.laid(&laid, &mut was, &mut left)?;
            let gone = b.all(1, In::thing)?;
            let n = b.n()?;
            Some((cells, gone, b.take(n)?))
        })?;
        let trails = b.all(10, |b| {
            let (id, at) = (b.thing()?, b.frame()?);
            let long = u64::try_from(b.n()?).ok()?;
            let changed = flag(b)?;
            let end = Frame(at.0.checked_add(long)?);
            Some(Trail { id, from: at, to: end, area: b.area()?, changed })
        })?;
        let frames = b.all(4, |b| {
            let f = b.frame().filter(|f| (from..=to).contains(f))?;
            let went = b.all(35, |b| {
                Some(Went { id: b.thing()?, was: b.maybe_cell()?, is: b.maybe_cell()?, what: Hash(b.bytes()?) })
            })?;
            let acts = b.all(38, |b| {
                let entry = EntryRef(Hash(b.bytes()?));
                let by = b.n()?;
                let author = *b.who.get(by)?;
                let common = flag(b)?;
                let (names, reads, did) = (b.all(1, In::thing)?, b.all(1, In::thing)?, b.all(1, In::thing)?);
                let cells = b.all(1, In::cell)?;
                let needs = b.all(2, |b| {
                    let below = flag(b)?;
                    let x = b.thing()?;
                    Some(if below { pe_seams::Needs::ChildrenOf(x) } else { pe_seams::Needs::Object(x) })
                })?;
                Some(Act { entry, author, common, names, reads, did, cells, needs })
            })?;
            Some((f, super::notes::FrameNotes { went, acts, written: b.all(1, In::thing)?, ..Default::default() }))
        })?;
        let runs = b.all(8, |b| {
            let x = b.thing()?;
            let runs = b.all(6, |b| {
                let at = b.frame()?;
                let end = Frame(at.0.checked_add(u64::try_from(b.n()?).ok()?)?);
                (from <= at && end <= to).then_some(())?;
                let (asked, did) =
                    (b.all(1, In::thing)?.into_iter().collect(), b.all(1, In::thing)?.into_iter().collect());
                let around = if flag(b)? { Some(b.area()?) } else { None };
                Some(Run { from: at, to: end, by: Arc::new(RanBy { asked, did, around }) })
            })?;
            Some((x, runs))
        })?;
        let runs = ScriptRuns::read(runs)?;
        Some(Raw { from, to, steps, notes: Notes::of(from, to, trails, frames, runs) })
    }
}

fn flag(b: &mut In<'_>) -> Option<bool> {
    match b.bytes::<1>()? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}
