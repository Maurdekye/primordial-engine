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
use pe_world::World;
use pe_world::here::{CellState, Here, Known, cells_around, covers};

use super::again::Past;
use super::by_group::groups_of;
use super::cells::{Arrival, things_of};
use super::notes::{Act, Area, Notes, Trail, Went};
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

/// Whether `c` is one of these cubes, or lies in one that is meant with all in it.
fn in_cubes(cubes: &[(CellKey, bool)], c: &CellKey) -> bool {
    cubes.iter().any(|(q, within)| {
        let up = q.level - c.level;
        q == c || *within && up > 0 && (0..3).all(|a| c.c[a] >> up == q.c[a])
    })
}

/// (Every player holds the whole domain) Up to which frame what `world` has of a cell is right as far as it knows itself ([`World::right_up_to`]), whoever was there since;
/// `None` if it is on its way.
pub(super) fn right_from(world: &World, cell: &CellKey, known: &Known) -> Option<Frame> {
    (known.state != CellState::Coming).then(|| world.right_up_to(cell))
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
            // Whoever gets it doesn't know what else this machine was told of everybody.
            let as_of = |(c, known): (CellKey, Known)| match right_from(world, &c, &known) {
                Some(since) if world.holds_all().is_some() => (c, Known { state: CellState::Whole { since }, ..known }),
                _ => (c, known),
            };
            let cells: Vec<(CellKey, Known)> =
                cubes.iter().flat_map(has).filter(|(c, known)| right(f, c, known)).map(as_of).collect();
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
        let notes = self.notes.part(from, to, &things, |c| in_cubes(cubes, c));
        Some(PastPart { steps, notes, from, to })
    }

    /// Takes in a part of its side's history. `like`: this machine's own, which has states of the same frames; what comes of another
    /// one isn't needed.
    pub fn add(&mut self, p: PastPart, like: &Past) -> Result<(), PastError> {
        let first = self.states.is_empty();
        let mut states = self.states.clone();
        let mut all: Option<Arrival> = None;
        for step in p.steps {
            let now = step.on(all.take()).ok_or(PastError::Unlike)?;
            let f = now.at;
            if let Some((world, key)) = states.get(&f).or(like.states.get(&f)) {
                let (mut world, image) = match states.contains_key(&f) {
                    true => (world.clone(), groups_of(key).ok_or(PastError::Unlike)?.clone()),
                    false => nothing_of(world, key).ok_or(PastError::Unlike)?,
                };
                let image = self.make_room(&now, &mut world, image).ok_or(PastError::Unlike)?;
                let held: Vec<ObjectId> = now.ids.iter().copied().filter(|&x| image.holds(x)).collect();
                let image = image.replaced(&now.image, &held).map_err(|_| PastError::Unlike)?;
                world.put_in(&now.world, &now.ids).map_err(|_| PastError::Unlike)?;
                let mut here = world.here().clone();
                now.cells.iter().for_each(|&(c, known)| here.set(c, self.right_at(f, c, known)));
                world.set_here(here);
                world.sizes_were_wrong(&now.cells.iter().map(|&(c, known)| (c, known.within)).collect());
                states.insert(f, (world, Arc::new(Keyframe::Grouped(image))));
            }
            all = Some(now);
        }
        self.states = states;
        self.notes.take_in(p.notes, first);
        Ok(())
    }

    /// What lies here in the cells of `now` that are missing or old goes before the right ones come in, with its whole groups and units: something may have
    /// been carried out of one meanwhile, and whoever was there says nothing of it (@chunks-reviewer). Another cell that loses something with that
    /// is missing from then on, and is asked for if it's needed. Gives the physics without all that; `None` where it can't be taken out.
    fn make_room(&self, now: &Arrival, world: &mut World, image: GroupedImage) -> Option<GroupedImage> {
        let Some(from) = world.here().all_from() else { return Some(image) };
        let cubes = now.cells.iter().map(|(c, known)| (*c, known.within));
        let old: Vec<(CellKey, bool)> = cubes.filter(|cube| !self.is_right(now.at, world, cube)).collect();
        let mut named = world.things_in(&old);
        named.extend(world.gone_in(&old));
        // What comes may lie in another old cell here, with things that it isn't with any more. The largest cells are always here, and nothing goes from them.
        let places = world.places();
        let lie_in: BTreeSet<CellKey> = now.ids.iter().filter_map(|x| places.cell(*x)).collect();
        let is_old = |c: &CellKey| c.level < from && !self.is_right(now.at, world, &(*c, false));
        let lie_in: BTreeSet<CellKey> = lie_in.into_iter().filter(is_old).collect();
        named.extend(now.ids.iter().copied().filter(|x| places.cell(*x).is_some_and(|c| lie_in.contains(&c))));
        // What comes again as it was takes its own place: a floor that came along with what stands on it in another cell would go with all of that
        // (@chunks-reviewer). But not if something goes with it here that doesn't come: a part, or what is in a pile with it. Nor if it was fixed and isn't any
        // more: what leans on it here has to go too.
        let comes = |x: &ObjectId| now.ids.contains(x);
        let as_it_was = |x: &ObjectId| {
            comes(x)
                && image.group_of(*x).is_none_or(|g| g.members.iter().all(comes))
                && (!image.has_static(*x) || now.image.has_static(*x))
        };
        let exists = |x: &ObjectId| world.store().exists(*x);
        let goes = world.would_go(named.iter().copied());
        let otherwise: BTreeSet<ObjectId> =
            goes.into_iter().filter(|x| exists(x) && !as_it_was(x)).map(|x| world.unit_of(x)).collect();
        named.retain(|x| !comes(x) || exists(x) && otherwise.contains(&world.unit_of(*x)));
        if named.is_empty() {
            return Some(image);
        }
        let nothing = now.image.only(&[]).ok()?.0;
        let rest = loop {
            let goes = world.would_go(named.iter().copied());
            let bodies: Vec<ObjectId> = goes.into_iter().filter(|x| image.holds(*x)).collect();
            match image.replaced(&nothing, &bodies) {
                Ok(rest) => break rest,
                // It names one of a group of which some would stay, or that leans on something that goes.
                Err(pe_physics::PhysicsError::ReachNotClosed(x)) => {
                    let (before, group) = (named.len(), image.group_of(x)?);
                    named.extend(group.members.iter().copied());
                    if named.len() == before {
                        return None;
                    }
                }
                Err(_) => return None,
            }
        };
        let (places, theirs) = (world.places(), now.world.places());
        let went = world.unload(named).ok()?;
        let comes: BTreeMap<CellKey, bool> = now.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let is_back = |x: &ObjectId, c: &CellKey| now.ids.contains(x) && theirs.cell(*x) == Some(*c);
        let lacks = went.iter().filter_map(|x| Some((x, places.cell(*x)?)));
        let lacks: BTreeSet<CellKey> =
            lacks.filter(|&(x, c)| !covers(&comes, &c) && !is_back(x, &c)).map(|(_, c)| c).collect();
        if lacks.iter().any(|c| c.level >= from) {
            return None;
        }
        let mut here = world.here().clone();
        lacks.into_iter().for_each(|c| here.forget(c, false));
        world.set_here(here);
        Some(rest)
    }

    /// `known`, as somebody of the same side has the cell at `f`, who was there. It says since when they have it, and by what this player knows of who was
    /// where that is long ago: they were there themselves since, and are somebody else. So it is right as of `f` then.
    fn right_at(&self, f: Frame, c: CellKey, known: Known) -> Known {
        match known.state {
            CellState::Whole { since } if !self.newest.is(&(c, known.within), since, f) => {
                Known { state: CellState::Whole { since: f }, ..known }
            }
            _ => known,
        }
    }

    /// What isn't here of all that may lie in the box from `lo` to `hi` at the state at `k`: to be asked for as it stands. Nothing if
    /// all is.
    pub fn lacks(&self, k: Frame, lo: Pos, hi: Pos) -> Vec<(CellKey, bool)> {
        let around = cells_around(lo, hi);
        let Some((world, _)) = self.states.get(&k) else { return around };
        let is_here = world.here().around(lo, hi).is_here();
        // What lies in memory and somebody else had later is to be asked for as well.
        let whole = |(c, within): &(CellKey, bool)| {
            world.here().of_cube(c, *within).first().is_some_and(|(is, known)| is == c && (known.within || !*within))
        };
        around.into_iter().filter(|c| !(is_here || whole(c)) || !self.is_newest(k, world, c)).collect()
    }
}

/// The world and the physics of a state with nothing in it but what belongs to no place, and every place missing.
fn nothing_of(world: &World, key: &Keyframe) -> Option<(World, GroupedImage)> {
    let mut empty = world.part([]).ok()?;
    empty.holds_nothing_yet();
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

const VERSION: u8 = 1;
/// Boxes go in eighths of a metre, rounded outwards.
const FINE: f64 = 8.0;
/// Beyond this many metres from the origin no box is kept so.
const FARTHEST: f64 = 1.0e15;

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
    /// It as bytes: `version u8 ‖ the first frame ‖ the last ‖ the things ‖ the cells ‖ the members ‖ each state, with what went and an
    /// arrival's bytes ‖ the trails ‖ the frames' other notes`. `None` for physics without bytes ([`Arrival::to_bytes`]).
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        let frames: Vec<(Frame, &super::notes::FrameNotes)> = self.notes.frames(self.from, self.to).collect();
        let trails: Vec<&Trail> = self.notes.trails(self.from, self.to).collect();
        let mut things: BTreeSet<ObjectId> = self.steps.iter().flat_map(|s| &s.gone).copied().collect();
        things.extend(trails.iter().map(|t| t.id));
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

        out.n(self.steps.len());
        for s in &self.steps {
            out.list(&s.gone.iter().copied().collect::<Vec<_>>());
            let came = s.came.to_bytes()?;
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
        for (gone, came) in raw.steps {
            let came = Arrival::from_bytes_over(came, world, &fixed).map_err(PastError::Arrival)?;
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
    steps: Vec<(Vec<ObjectId>, &'a [u8])>,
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
        let steps = b.all(2, |b| {
            let gone = b.all(1, In::thing)?;
            let n = b.n()?;
            Some((gone, b.take(n)?))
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
                Some(Act { entry, author, common, names, reads, did, cells, needs, only_edited: None })
            })?;
            Some((f, super::notes::FrameNotes { went, acts, written: b.all(1, In::thing)?, ..Default::default() }))
        })?;
        Some(Raw { from, to, steps, notes: Notes::of(from, to, trails, frames) })
    }
}

fn flag(b: &mut In<'_>) -> Option<bool> {
    match b.bytes::<1>()? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}
