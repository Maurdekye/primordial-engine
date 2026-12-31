//! (Regions, step 3b) A replica of a part of the world (world-model.md 3.5a): cells come in and go while it runs, what met
//! something that isn't here is marked, and a roll-back over a load or a drop is right.
//!
//! **A cell comes in as of a frame F**, with its state at F's start ([`Arrival`]). It's kept beside the entries as long as a
//! roll-back may go below F, and every step of F puts it in first. So a state saved at or before F lacks it, one from
//! after F has it, and stepping again from any of them comes to the same.
//!
//! **A cell that goes** is taken out of the present alone. A roll-back to a state that still has it keeps it to the end and
//! lets it go again there: holding more than is wanted changes nothing. That rests on every machine getting all entries.
//!
//! **What is marked open** ([`pe_world::open`]): what an entry without a verdict here may have changed, which the world marks
//! itself; and after each physics step every body that searched for something to touch in a place that is missing, unless
//! somebody else answers for it ([`Told`]), and whatever it, or anything open before, may have acted on
//! ([`PhysicsWorld::joined_to`]).
//!
//! With the whole world here none of it runs, and a step looks at one flag.

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, cell_size};
use pe_physics::{Bounds, GroupedImage, Look};
use pe_seams::presence::Range;
use pe_seams::returning::LeavesOut;
use pe_seams::statement::{Ends, Gap};
use pe_seams::told::state_hash;
use pe_world::World;
use pe_world::here::{CellState, Found, Here, Known, covers};
use pe_world::leans::LeansOn;
use pe_world::open::{Open, Size};
use pe_world::places::{CELLS_PER_SIZE, Places};

use super::by_group::groups_of;
use super::*;
use crate::world::{Change, ClaimRow};

/// Some cells as they were at the start of a frame, with everything that has to come along: whole groups and units, what
/// is above a thing, and what they lean on.
#[derive(Clone, Debug)]
pub struct Arrival {
    pub at: Frame,
    /// The cells, and what is known of each from here on.
    pub cells: Vec<(CellKey, Known)>,
    /// A world with their objects.
    pub world: World,
    /// What of it comes in: objects, and those of which only the mark that they went is left.
    pub ids: BTreeSet<ObjectId>,
    /// For a group without a cell: the one it was asked for by, so that it can be taken back ([`super::telling`]).
    pub named: Option<ObjectId>,
    /// Those who told it so.
    pub tellers: Vec<MemberKey>,
    /// The physics of these, of that frame.
    pub image: GroupedImage,
    /// It takes the place of everything in its cells, right or wrong, also of what it hasn't got: for a cell that turned out to
    /// differ from the others'. Otherwise what is here and no guess stays.
    pub replaces: bool,
    /// Time stood there up to its frame ([`ReplicaImpl::stood_still`]). So what it now lies in or touches it couldn't have met
    /// before, and it's the same for everybody.
    pub woke: bool,
    /// An older copy that only stands in, since nobody is there ([`ReplicaImpl::standing`]). It leaves out what is on whoever is about, so it says nothing of that: that stays as it is here.
    pub stands: bool,
    /// A place of this machine's own that woke: what it was made of ([`super::wakes`]).
    pub own: Option<Arc<Arrival>>,
    /// Those of its cells that were here from an older copy until it came, in use or standing in, each with what lay in it when that began
    /// ([`pe_seams::Places::uses_older`]). It takes the place of that copy, and what came there since stays: whoever has this one couldn't know of it.
    /// Of a place that stands in ([`pe_seams::Places::stands`]) all of them, each only with what is on players: whatever else lies there and isn't in the copy stays.
    pub older: Option<Arc<Lay>>,
    /// Whoever gives it doesn't have it for certain ([`Says::Guess`](pe_seams::presence::walking::Says::Guess)): all of it is a guess here until it comes from somebody who does.
    pub guess: bool,
}

/// What lay in each of some cells.
pub type Lay = BTreeMap<CellKey, BTreeSet<ObjectId>>;

/// What somebody who walks into some cells is given ([`ReplicaImpl::cells_for`]).
#[derive(Clone, Debug)]
pub struct Given {
    pub arrival: Arrival,
    /// A hash over what comes along from outside the cells, for a second machine's word; `None` if there's nothing.
    pub along: Option<Hash>,
    /// The digest of the actions that the state was computed with.
    pub actions: Hash,
}

/// Whether one of `cells` lies in this cube.
fn has_one(cube: &CellKey, cells: &BTreeSet<CellKey>) -> bool {
    let whole = [(*cube, true)].into();
    cells.iter().any(|c| covers(&whole, c))
}

impl Arrival {
    /// Whether it says anything of one of these cells.
    fn names_one(&self, cells: &BTreeSet<CellKey>) -> bool {
        self.cells.iter().any(|(c, known)| cells.contains(c) || known.within && has_one(c, cells))
    }

    /// It without these cells; `None` if nothing is left. Of a cube with all in it only the cube's own cell is left if one of them lies in it:
    /// the rest of it is asked for again.
    pub(super) fn but(&self, cells: &BTreeSet<CellKey>) -> Option<Arrival> {
        let rest = self.cells.iter().filter(|(c, _)| !cells.contains(c));
        let rest: Vec<(CellKey, Known)> =
            rest.map(|&(c, known)| (c, Known { within: known.within && !has_one(&c, cells), ..known })).collect();
        if rest.is_empty() {
            return None;
        }
        // Only what lies in what is left, or nowhere: of another cell nobody would know that it is here.
        let left: BTreeMap<CellKey, bool> = rest.iter().map(|(c, known)| (*c, known.within)).collect();
        let places = self.world.places();
        let lies = |x: &ObjectId| places.cell(*x).or_else(|| self.world.went_from(*x));
        let named: Vec<ObjectId> =
            self.ids.iter().copied().filter(|x| lies(x).is_none_or(|c| covers(&left, &c))).collect();
        let of = things_of(self.at, Some(&self.world), &Keyframe::Grouped(self.image.clone()), named)?;
        Some(Arrival {
            cells: rest,
            named: self.named,
            tellers: self.tellers.clone(),
            replaces: self.replaces,
            woke: self.woke,
            stands: self.stands,
            own: self.own.clone(),
            older: self.older.clone(),
            guess: self.guess,
            ..of
        })
    }

    /// Whether anything that comes with it lies in one of these cells, or went from there. Also if it says nothing of the cell itself: what leans on something, or hangs on it, comes along with that.
    fn brings_from(&self, cells: &BTreeSet<CellKey>) -> bool {
        let places = self.world.places();
        let lies = |x: &ObjectId| places.cell(*x).or_else(|| self.world.went_from(*x));
        self.ids.iter().any(|x| lies(x).is_some_and(|c| cells.contains(&c)))
    }

    /// [`Self::but`], and nothing comes along from these cells either. What is left may lean on something in one of them, and brought that with it: a tower that somebody had deleted while they were apart
    /// came back with an answer in which its own place wasn't named any more (case 4, `l4-739d`). So whatever is held to such a thing doesn't come, nor does the place it lies in, which would lack it: that
    /// is asked for again. Of what is fixed, like a floor, and of what has no body, like a group that things hang below, only the thing itself stays away, or one floor would keep out all that stands on it and
    /// one group all that is in it (@chunks-reviewer). But only if `same` says that it is there and lies the same where this goes in: on another one, or none, nothing would be as it is here.
    pub(super) fn but_all_in(
        &self,
        cells: &BTreeSet<CellKey>,
        same: &dyn Fn(&Arrival, ObjectId) -> bool,
    ) -> Option<Arrival> {
        let mut out = cells.clone();
        loop {
            let mut left = self.but(&out)?;
            let image = Keyframe::Grouped(left.image.clone());
            let places = left.world.places();
            let lies = |x: &ObjectId| places.cell(*x).or_else(|| left.world.went_from(*x));
            let is_out = |x: &ObjectId| lies(x).is_some_and(|c| out.contains(&c));
            let came: BTreeSet<ObjectId> = left.ids.iter().copied().filter(is_out).collect();
            let bears = |x: &ObjectId| left.image.has_static(*x) || !left.image.holds(*x);
            let (fixed, held): (BTreeSet<ObjectId>, BTreeSet<ObjectId>) =
                came.into_iter().partition(|x| bears(x) && same(&left, *x));
            if held.is_empty() {
                drop(places);
                left.ids.retain(|x| !fixed.contains(x));
                return Some(left);
            }
            let with = things_of(left.at, Some(&left.world), &image, held.iter().copied())?.ids;
            let store = left.world.store();
            let hangs =
                |x: &ObjectId| std::iter::successors(store.parent(*x), |a| store.parent(*a)).any(|a| held.contains(&a));
            let leans = |x: &ObjectId| with.contains(x) && !left.image.has_static(*x);
            let brought = |x: &&ObjectId| !is_out(x) && (leans(x) || hangs(x));
            let more: Vec<CellKey> = left.ids.iter().filter(brought).filter_map(lies).collect();
            let before = out.len();
            out.extend(more);
            // Nothing says why they came: then none of it goes in, and all is asked for again.
            if out.len() == before {
                return None;
            }
        }
    }
}

/// What a return says of single things, as its world has them at its frame: those that lie in its `cells` there, and those that went. Whatever was said of one of these for a later frame before the return was in,
/// somebody said by their own side's world, who hadn't heard of what the other one did.
pub(super) struct ByReturn<'a> {
    world: &'a World,
    places: Places,
    cells: &'a BTreeSet<CellKey>,
}

impl<'a> ByReturn<'a> {
    pub(super) fn of(world: &'a World, cells: &'a BTreeSet<CellKey>) -> ByReturn<'a> {
        ByReturn { world, places: world.places(), cells }
    }

    pub(super) fn has(&self, x: ObjectId) -> bool {
        match self.world.find(x) {
            Found::Gone { .. } => true,
            Found::Here => self.places.cell(x).is_some_and(|c| self.cells.contains(&c)),
            Found::NotHere | Found::Never => false,
        }
    }

    pub(super) fn has_place(&self, c: &CellKey) -> bool {
        self.cells.contains(c)
    }

    /// Whether `a` is about one of them. The floor that something stands on comes along with it, and isn't what it is about, unless it was told of itself.
    pub(super) fn is_about(&self, a: &Arrival) -> bool {
        let is_it = |x: &ObjectId| a.named == Some(*x) || !a.image.has_static(*x);
        a.ids.iter().any(|x| is_it(x) && self.has(*x) || self.went(*x))
    }

    fn went(&self, x: ObjectId) -> bool {
        matches!(self.world.find(x), Found::Gone { .. })
    }
}

/// Whether `x`, something fixed or without a body, is in this state, and lies and hangs there as it does in `a`.
pub(super) fn lies_the_same((world, key): &(World, Arc<Keyframe>), a: &Arrival, x: ObjectId) -> bool {
    let (here, there) = (world.store(), a.world.store());
    let at = |s: &pe_sim::SimStore| (s.parent(x), s.get::<pe_sim::Transform>(x).copied());
    let fixed = || groups_of(key).is_some_and(|image| image.same_static(&a.image, x));
    here.exists(x) && at(here) == at(there) && (!a.image.has_static(x) || fixed())
}

/// The places that `a` speaks of and that are here in `w`, and no guess. Not whether one is old: in a world that isn't the running one nobody may be able to say who else was there, and then each counts as old
/// ([`World::is_old`]). One that is old once the return is in is asked for again (@chunks-reviewer, @engine-architect).
pub(super) fn certain_in(w: &World, a: &Arrival) -> BTreeSet<CellKey> {
    let is_certain = |c: &CellKey| w.here().has(c) && !w.open().cells.contains_key(c);
    let named = a.cells.iter().map(|(c, _)| *c);
    // One entry may stand for all that lies in it.
    let within = a.cells.iter().filter(|(_, k)| k.within).flat_map(|(c, _)| w.here().of_cube(c, true));
    named.chain(within.map(|(c, _)| c)).filter(is_certain).collect()
}

/// What of a group that is told goes in here ([`ReplicaImpl::as_known_here`]).
enum KnownHere {
    AsIs,
    /// All of it is here for certain, or known to have gone.
    Nothing,
    /// This of it, and whether it is certain.
    Told(Box<Arrival>, bool),
}

/// Why an [`Arrival`] can't come in. Nothing was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArriveError {
    /// This replica has the whole world.
    Whole,
    /// It is of a frame that hasn't been stepped yet.
    Ahead,
    /// No state from so far back is kept. One of this frame or a later one is needed.
    TooOld { oldest: Frame },
}

/// Why the bytes of an [`Arrival`] were refused. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArrivalError {
    /// They aren't put together as one, or something in them is out of range.
    Malformed,
    /// Its objects.
    World(pe_seams::ImportError),
    /// Its physics, which may be of another session's settings.
    Physics(pe_physics::PartError),
    /// This replica has the whole world, or no state by group yet.
    NoPart,
}

const ARRIVAL_VERSION: u8 = 4;

/// Reads what [`Arrival::to_bytes`] wrote. Every read is checked.
struct Bytewise<'a>(&'a [u8]);

impl<'a> Bytewise<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.arr::<1>()?[0])
    }
    fn u64(&mut self) -> Option<u64> {
        self.arr().map(u64::from_le_bytes)
    }
    /// How many follow, each of at least `least` bytes, so no count makes room for more than there is.
    fn count(&mut self, least: usize) -> Option<usize> {
        let n = usize::try_from(u32::from_le_bytes(self.arr()?)).ok()?;
        (n.checked_mul(least)? <= self.0.len()).then_some(n)
    }
    fn long(&mut self) -> Option<&'a [u8]> {
        let n = self.count(1)?;
        self.take(n)
    }
    fn id(&mut self) -> Option<ObjectId> {
        self.arr().map(|b| ObjectId::from_u128(u128::from_le_bytes(b)))
    }
    fn cell(&mut self) -> Option<CellKey> {
        let level = self.level()?;
        let c = [self.arr()?, self.arr()?, self.arr()?].map(i128::from_le_bytes);
        Some(CellKey { level, c })
    }
    /// The size of a cell. Nothing else is one.
    fn level(&mut self) -> Option<i32> {
        self.arr().map(i32::from_le_bytes).filter(|l| (MIN_LEVEL..=MAX_LEVEL).contains(l))
    }
}

fn put_count(out: &mut Vec<u8>, n: usize) {
    out.extend(u32::try_from(n).expect("a part of a world").to_le_bytes());
}

fn put_long(out: &mut Vec<u8>, bytes: &[u8]) {
    put_count(out, bytes.len());
    out.extend_from_slice(bytes);
}

fn put_cell(out: &mut Vec<u8>, c: &CellKey) {
    out.extend(c.level.to_le_bytes());
    c.c.iter().for_each(|v| out.extend(v.to_le_bytes()));
}

impl Arrival {
    /// It as bytes, for another machine: `version u8 ‖ frame u64 ‖ the cells ‖ the ids that come ‖ the objects' records ‖
    /// their blobs ‖ what of them is a guess, and whether only for a place that isn't here ([`Open::away`]), or for what
    /// lay in it ([`Open::visited`]): only if all of that lies there now and comes along, since where else it has been isn't said ‖ the things that come without their other parts, each with the size of
    /// its cell ([`World::alone`]) and whether that is a guess ([`Open::sizes`]) ‖ the physics of the groups`. With the objects goes what marks where members arrive
    /// ([`World::arrival_objects`]), which isn't among the ids unless it lies here. `None` for one whose physics has no bytes: a
    /// compound shape, or off the canonical rules.
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        let mut out = vec![ARRIVAL_VERSION];
        out.extend(self.at.0.to_le_bytes());
        put_count(&mut out, self.cells.len());
        for (c, known) in &self.cells {
            put_cell(&mut out, c);
            let (kind, since) = match known.state {
                CellState::Whole { since } => (0u8, since),
                CellState::Started { since } => (1, since),
                CellState::Coming => (2, Frame(0)),
            };
            out.extend([kind, u8::from(known.within)]);
            out.extend(since.0.to_le_bytes());
        }
        put_count(&mut out, self.ids.len());
        self.ids.iter().for_each(|x| out.extend(x.to_u128().to_le_bytes()));
        let sent: BTreeSet<ObjectId> = self.ids.iter().copied().chain(self.world.arrival_objects()).collect();
        let (records, blobs) = self.world.records_of(sent.iter().copied());
        put_count(&mut out, records.len());
        records.iter().for_each(|r| put_long(&mut out, r));
        put_count(&mut out, blobs.len());
        blobs.iter().for_each(|b| put_long(&mut out, b));
        let open = self.world.open();
        let things: Vec<_> = open.things.iter().filter(|(x, _)| sent.contains(x)).collect();
        put_count(&mut out, things.len());
        for (x, since) in things {
            out.extend(x.to_u128().to_le_bytes());
            out.extend(since.0.to_le_bytes());
            out.push(u8::from(open.away.contains(x)));
        }
        let mut visited = open.visited.clone();
        if !visited.is_empty() {
            let places = self.world.places();
            for (x, been) in &open.been {
                let lies = places.cell(*x).filter(|_| open.things.contains_key(x) && sent.contains(x));
                been.cells.iter().filter(|c| lies != Some(**c)).for_each(|c| _ = visited.remove(c));
            }
        }
        put_count(&mut out, open.cells.len());
        for (c, since) in &open.cells {
            put_cell(&mut out, c);
            out.extend(since.0.to_le_bytes());
            out.push(u8::from(visited.contains(c)));
        }
        out.push(u8::from(open.arrivals.is_some()));
        out.extend(open.arrivals.unwrap_or(Frame(0)).0.to_le_bytes());
        let alone: Vec<_> = self.world.alone().iter().filter(|(x, _)| sent.contains(x)).collect();
        put_count(&mut out, alone.len());
        for (x, level) in alone {
            out.extend(x.to_u128().to_le_bytes());
            out.extend(level.to_le_bytes());
            let guess = open.sizes.get(x);
            out.push(u8::from(guess.is_some()));
            if let Some(size) = guess {
                out.extend(size.since.0.to_le_bytes());
                put_cell(&mut out, &size.at);
            }
        }
        let physics = self.image.part(&self.image.objects().collect::<Vec<_>>()).ok()?;
        put_long(&mut out, &physics);
        Some(out)
    }

    /// [`Self::to_bytes`] read by a machine that has `world` and `image`, a state of the same session, of any frame.
    pub fn from_bytes(bytes: &[u8], world: &World, image: &GroupedImage) -> Result<Arrival, ArrivalError> {
        let empty = image.only(&[]).map_err(|e| ArrivalError::Physics(e.into()))?.0;
        Arrival::from_bytes_over(bytes, world, &empty)
    }

    /// [`Self::from_bytes`] of one whose groups may lean on bodies of `fixed`, a state with nothing in it that moves: they
    /// aren't in it by themselves.
    pub(super) fn from_bytes_over(bytes: &[u8], world: &World, fixed: &GroupedImage) -> Result<Arrival, ArrivalError> {
        let parts = Parts::read(bytes).ok_or(ArrivalError::Malformed)?;
        let mut w = world.from_records(parts.at, &parts.records, &parts.blobs).map_err(ArrivalError::World)?;
        w.open_too(&parts.open);
        if !parts.alone.keys().all(|x| w.store().exists(*x)) {
            return Err(ArrivalError::Malformed);
        }
        w.set_alone(parts.alone);
        let image = fixed.with_part(parts.physics).map_err(ArrivalError::Physics)?;
        let image = image.without_fixed(fixed.objects().filter(|x| !parts.ids.contains(x)));
        // Each id has its object or the mark of one, and each body its object.
        let is = |x: ObjectId| w.store().exists(x) || w.went_from(x).is_some();
        let known = parts.ids.iter().all(|&x| is(x)) && image.objects().all(|x| parts.ids.contains(&x));
        if !known {
            return Err(ArrivalError::Malformed);
        }
        Ok(Arrival {
            at: parts.at,
            cells: parts.cells,
            world: w,
            ids: parts.ids,
            named: None,
            tellers: Vec::new(),
            image,
            replaces: false,
            woke: false,
            stands: false,
            own: None,
            older: None,
            guess: false,
        })
    }
}

/// What the bytes of an [`Arrival`] hold.
struct Parts<'a> {
    at: Frame,
    cells: Vec<(CellKey, Known)>,
    ids: BTreeSet<ObjectId>,
    records: Vec<&'a [u8]>,
    blobs: Vec<&'a [u8]>,
    open: Open,
    alone: BTreeMap<ObjectId, i32>,
    physics: &'a [u8],
}

impl<'a> Parts<'a> {
    fn read(bytes: &'a [u8]) -> Option<Parts<'a>> {
        const CELL: usize = 4 + 3 * 16;
        let mut r = Bytewise(bytes);
        (r.u8()? == ARRIVAL_VERSION).then_some(())?;
        let at = Frame(r.u64()?);
        let mut cells = Vec::new();
        for _ in 0..r.count(CELL + 10)? {
            let c = r.cell()?;
            let (kind, within, since) = (r.u8()?, r.u8()?, Frame(r.u64()?));
            // One that is still on its way brings nothing.
            let state = match kind {
                0 => CellState::Whole { since },
                1 => CellState::Started { since },
                _ => return None,
            };
            cells.push((c, Known { state, within: (within < 2).then_some(within == 1)? }));
        }
        let ids: Vec<ObjectId> = (0..r.count(16)?).map(|_| r.id()).collect::<Option<_>>()?;
        ids.windows(2).all(|w| w[0] < w[1]).then_some(())?;
        let records = (0..r.count(4)?).map(|_| r.long()).collect::<Option<_>>()?;
        let blobs = (0..r.count(4)?).map(|_| r.long()).collect::<Option<_>>()?;
        let mut open = Open::default();
        for _ in 0..r.count(25)? {
            let x = r.id()?;
            open.things.insert(x, Frame(r.u64()?));
            match r.u8()? {
                0 => {}
                1 => _ = open.away.insert(x),
                _ => return None,
            }
        }
        for _ in 0..r.count(CELL + 9)? {
            let c = r.cell()?;
            open.cells.insert(c, Frame(r.u64()?));
            match r.u8()? {
                0 => {}
                1 => _ = open.visited.insert(c),
                _ => return None,
            }
        }
        let (unsure, since) = (r.u8()?, Frame(r.u64()?));
        open.arrivals = (unsure < 2).then_some((unsure == 1).then_some(since))?;
        let mut alone = Vec::new();
        for _ in 0..r.count(16 + 4 + 1)? {
            let (x, level) = (r.id()?, r.level()?);
            match r.u8()? {
                0 => {}
                1 => _ = open.sizes.insert(x, Size { since: Frame(r.u64()?), at: r.cell()? }),
                _ => return None,
            }
            alone.push((x, level));
        }
        alone.windows(2).all(|w| w[0].0 < w[1].0).then_some(())?;
        let (ids, alone) = (ids.into_iter().collect(), alone.into_iter().collect());
        let physics = r.long()?;
        r.0.is_empty().then_some(Parts { at, cells, ids, records, blobs, open, alone, physics })
    }
}

/// What came in, by its frame, and the same by its cells.
#[derive(Clone, Debug, Default)]
struct ByFrame {
    by: BTreeMap<Frame, Vec<Arc<Arrival>>>,
    /// When each cell came in, and whether with all in it: from the first question on, and kept up with every change. Whoever walks among others asks it of single
    /// cells hundreds of times a second, and what came in is hundreds of answers of hundreds of cells each: to go through them took up to 27 ms for each question.
    cells: std::sync::OnceLock<CameIn>,
}

type CameIn = std::collections::HashMap<CellKey, Vec<(Frame, bool)>>;

impl ByFrame {
    fn add(&mut self, a: Arrival) {
        if let Some(cells) = self.cells.get_mut() {
            a.cells.iter().for_each(|(c, known)| cells.entry(*c).or_default().push((a.at, known.within)));
        }
        self.by.entry(a.at).or_default().push(Arc::new(a));
    }

    fn cells(&self) -> &CameIn {
        self.cells.get_or_init(|| {
            let mut cells = CameIn::default();
            for (f, a) in self.by.iter().flat_map(|(f, all)| all.iter().map(move |a| (*f, a))) {
                a.cells.iter().for_each(|(c, known)| cells.entry(*c).or_default().push((f, known.within)));
            }
            cells
        })
    }

    /// Of those of `f` only the ones that are to be kept. Whether that takes any out.
    fn keep(&mut self, f: Frame, keeps: impl Fn(&Arrival) -> bool) -> bool {
        let Some(at) = self.by.get_mut(&f) else { return false };
        let (left, out): (Vec<_>, Vec<_>) = std::mem::take(at).into_iter().partition(|a| keeps(a));
        *at = left;
        self.is_out(f, &out);
        !out.is_empty()
    }

    fn is_out(&mut self, f: Frame, out: &[Arc<Arrival>]) {
        let Some(cells) = self.cells.get_mut() else { return };
        for (c, known) in out.iter().flat_map(|a| &a.cells) {
            let Some(at) = cells.get_mut(c) else { continue };
            if let Some(i) = at.iter().position(|is| *is == (f, known.within)) {
                at.swap_remove(i);
            }
            if at.is_empty() {
                cells.remove(c);
            }
        }
    }

    fn forget_below(&mut self, f: Frame) {
        while let Some(first) = self.by.first_entry().filter(|e| *e.key() < f) {
            let (at, out) = first.remove_entry();
            self.is_out(at, &out);
        }
    }
}

/// The arrivals by their frames, for every step of them: one list for the live replica and each copy that steps beside it. A
/// copy looks a frame up when it steps it, as its entries are read when it gets there, so what comes in meanwhile is in it if
/// it hasn't been there yet; else the change is behind it, like a late entry's.
#[derive(Clone, Default)]
pub(super) struct Arrivals(
    Arc<std::sync::RwLock<ByFrame>>,
    Arc<std::sync::RwLock<Option<Told>>>,
    /// This machine's player, once others tell it what comes near ([`super::telling`]).
    Arc<std::sync::RwLock<Option<MemberKey>>>,
    /// Where time doesn't run because of those who are gone, or were. It becomes known later than that, so it goes the same way.
    Arc<std::sync::RwLock<Ends>>,
    /// Who is silent, for the same reason ([`super::silent`]).
    pub(super) super::silent::Shared,
    /// What guests made or took away elsewhere ([`super::counted`]).
    super::counted::Elsewhere,
    Arc<std::sync::RwLock<Changes>>,
    /// What scripts did elsewhere ([`super::runs`]).
    pub(super) super::runs::Said,
    /// What was signed as not found ([`super::finding`]).
    pub(super) super::finding::Answers,
    Held,
    /// What is known by now of things that came back as a guess ([`Returns`]).
    Arc<std::sync::RwLock<Returns>>,
    /// What others say of the places they are in ([`super::far`]).
    super::far::Shared,
    /// The guesses that nobody could say anything better about ([`super::leaning`]).
    super::leaning::Ended,
    /// The frames at which all began anew ([`super::anew`]).
    super::anew::Anews,
);

/// Things that a player only still kept are a guess, and so are they when they come back to where they are needed ([`Open::back`]). Once
/// somebody tells how such a thing really is, it is clear what it was from the return on, and the frames since are stepped again
/// with that. Else what it pushed meanwhile would stay a guess for good, also where nobody else is.
///
/// - **It is told just as it is here:** it was right all the while, since out there it met nothing that this machine lacks.
/// - **It is told otherwise:** it never came back then, or that would have been told. So it is gone from the return on, up to where the word
///   puts it.
#[derive(Clone, Debug, Default)]
struct Returns {
    /// By the thing and the frame of the word on it.
    of: BTreeMap<(ObjectId, Frame), Return>,
    /// The first frame to step again because something became clear.
    back_to: Option<Frame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Return {
    /// The first frame at which it was needed again.
    back: Frame,
    /// From where on this counts, up to the frame of the word: from the return, or later if whoever says that it isn't there hasn't had the
    /// place for so long.
    from: Frame,
    /// The name of the word ([`Arrival::named`]), if it follows from one.
    word: Option<ObjectId>,
    /// Whether it was as it is here, or not here at all.
    right: bool,
}

impl Returns {
    fn go_back_to(&mut self, f: Frame) {
        self.back_to = Some(self.back_to.map_or(f, |b| b.min(f)));
    }
}

/// From which frames copies still step on other threads: nothing from there on is forgotten while one of them is there.
#[derive(Clone, Debug, Default)]
struct Held {
    all: Arc<std::sync::RwLock<Vec<std::sync::Weak<Frame>>>>,
    /// This copy's own.
    own: Option<Arc<Frame>>,
}

impl Held {
    fn oldest(&self) -> Option<Frame> {
        let mut all = self.all.write().unwrap_or_else(|e| e.into_inner());
        all.retain(|held| held.strong_count() > 0);
        all.iter().filter_map(std::sync::Weak::upgrade).map(|f| *f).min()
    }
}

/// Everything that made frames be stepped again though no entry changed, by the frame from which it counts. A state that was
/// stepped past such a frame without it is none to start from any more, though its entries are all right; so each has a sum over
/// those it was stepped with ([`crate::vector::Vector::came`]).
#[derive(Debug, Default)]
struct Changes {
    /// What each frame puts into the sum, and the sum up to it, itself and `old` with it: every kept state is asked for its sum in
    /// each tick, and something comes in at frames without end.
    by: BTreeMap<Frame, (u64, u64)>,
    /// The sum over those from before every state that is kept.
    old: u64,
    count: u64,
}

impl Changes {
    fn before(&self, f: Frame) -> u64 {
        self.by.range(..f).next_back().map_or(self.old, |(_, (_, sum))| *sum)
    }
}

/// Whether at this frame somebody else answers for every place that isn't here and reaches into the box from the one corner to
/// the other: they compute what is there and tell this machine a step before it matters. So a look into it misses nothing. It
/// has to follow from the agreed state, or two machines would settle differently.
pub type Told = Arc<dyn Fn(Frame, Pos, Pos) -> bool + Send + Sync>;

impl std::fmt::Debug for Arrivals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Arrivals").field(&self.0).finish_non_exhaustive()
    }
}

impl Arrivals {
    fn told(&self, f: Frame, lo: Pos, hi: Pos) -> bool {
        self.1.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|told| told(f, lo, hi))
    }

    pub(super) fn set_me(&self, me: MemberKey) {
        *self.2.write().unwrap_or_else(|e| e.into_inner()) = Some(me);
    }

    pub(super) fn me(&self) -> Option<MemberKey> {
        *self.2.read().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn far(&self) -> &super::far::Shared {
        &self.11
    }

    pub(super) fn ended(&self) -> &super::leaning::Ended {
        &self.12
    }

    pub(super) fn anew(&self) -> &super::anew::Anews {
        &self.13
    }

    pub(super) fn elsewhere(&self) -> &super::counted::Elsewhere {
        &self.5
    }

    pub(super) fn ends(&self) -> Ends {
        self.3.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(super) fn set_ends(&self, ends: Ends) {
        *self.3.write().unwrap_or_else(|e| e.into_inner()) = ends;
    }

    pub(super) fn add(&self, a: Arrival) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).add(a);
    }

    /// What came in at `f` by that name.
    pub(super) fn named(&self, f: Frame, what: ObjectId) -> Option<Arc<Arrival>> {
        let by = self.0.read().unwrap_or_else(|e| e.into_inner());
        by.by.get(&f)?.iter().find(|a| a.cells.is_empty() && a.named == Some(what)).cloned()
    }

    /// Whether the things of `a`, which comes without a place, came in as of its frame already, just as they are in it: put in once more nothing would be another. For each of them the last one counts
    /// that brought it, with all that is one group with it. It is news if that one had it otherwise, or if something may have taken it out since then: a place in which it lies, or a group that was
    /// told, with whatever here was one with it (@physics-2, @engine-architect). By thing, since the ground comes along with nearly every answer.
    pub(super) fn has_just(&self, a: &Arrival) -> bool {
        let part = |of: &Arrival, ids: &BTreeSet<ObjectId>| {
            things_of(of.at, Some(&of.world), &Keyframe::Grouped(of.image.clone()), ids.iter().copied())
        };
        let places = a.world.places();
        let lies = |x: &ObjectId| places.cell(*x).or_else(|| a.world.went_from(*x));
        let mut left = a.ids.clone();
        for b in self.at(a.at).iter().rev() {
            let (brings, rest): (BTreeSet<ObjectId>, BTreeSet<ObjectId>) = left.iter().partition(|x| b.ids.contains(x));
            let of_place = b.replaces || b.woke || b.older.is_some();
            let cells: BTreeMap<CellKey, bool> = b.cells.iter().map(|(c, known)| (*c, known.within)).collect();
            let in_them = |x: &ObjectId| lies(x).is_none_or(|c| covers(&cells, &c));
            if !rest.is_empty() && b.named.is_some() || of_place && rest.iter().any(in_them) {
                return false;
            }
            if brings.is_empty() {
                continue;
            }
            // What lay there before a place came or woke may have stayed beside it.
            let same = !b.woke
                && b.older.is_none()
                && part(a, &brings).zip(part(b, &brings)).is_some_and(|(a, b)| super::wakes::is_same(&a, &b));
            if !same {
                return false;
            }
            left = rest;
            if left.is_empty() {
                return true;
            }
        }
        false
    }

    /// Takes out the group, or the single thing, that came in at `f` without a cell and is named by its least id, `what`.
    pub(super) fn remove(&self, f: Frame, what: ObjectId) -> bool {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        by.keep(f, |a| !a.cells.is_empty() || a.named != Some(what))
    }

    /// Takes out what this machine woke itself of `cell` at `f`. Whether there was any.
    pub(super) fn remove_own(&self, f: Frame, cell: &CellKey) -> bool {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        by.keep(f, |a| a.own.is_none() || a.cells.iter().all(|(c, _)| c != cell))
    }

    /// Takes out every place that woke at `f`, in a small world, where all of them are its own ([`super::again`]).
    pub(super) fn remove_woken(&self, f: Frame) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        by.keep(f, |a| !a.woke);
    }

    /// Takes out what is only this cell, at whatever frame.
    pub(super) fn remove_place(&self, cell: &CellKey) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        let frames: Vec<Frame> = by.by.keys().copied().collect();
        frames.into_iter().for_each(|f| _ = by.keep(f, |a| a.cells.len() != 1 || a.cells[0].0 != *cell));
    }

    /// What came in from others at `from` or later says nothing of the places in `out` any more. If that is done once more, what came of another place that is `here` at `from`
    /// takes the place of what is in it by then. What this machine woke itself stays. `same`: as in [`Arrival::but_all_in`].
    ///
    /// The first time a guess says nothing either of what is `right` with it: it came before anything of the return was in, from whoever may still have the world of before, and would go over what that brings as it is
    /// stepped up to the present (case 45, `l45-1195a`: 209 places 0.2 s before the return was planned, and nobody settled anything for four minutes; @step4-scripts). What is lacking stays.
    ///
    /// What came without a place the first time goes as a whole if it is about something that is `known`: what somebody told of single things, and what this player had decided that counts. It goes in again if it is
    /// told otherwise, or anew.
    pub(super) fn leave_out(
        &self,
        from: Frame,
        out: LeavesOut<'_>,
        here: impl Fn(&CellKey) -> bool,
        same: &dyn Fn(&Arrival, ObjectId) -> bool,
        known: &ByReturn<'_>,
        right: &dyn Fn(&Arrival) -> BTreeSet<CellKey>,
    ) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        // It happens once as somebody goes over to the others', and may change any of them.
        by.cells.take();
        for all in by.by.range_mut(from..).map(|(_, all)| all) {
            let was = std::mem::take(all);
            all.extend(was.into_iter().filter_map(|a| {
                if a.own.is_some() {
                    return Some(a);
                }
                if a.cells.is_empty() {
                    return (out.once_more || !known.is_about(&a)).then_some(a);
                }
                let mut right = if a.guess && !out.once_more { right(&a) } else { BTreeSet::new() };
                let cells = if right.is_empty() {
                    out.cells
                } else {
                    right.extend(out.cells);
                    &right
                };
                let left = match a.names_one(cells) || a.brings_from(cells) {
                    true => Arc::new(a.but_all_in(cells, same)?),
                    false => a,
                };
                if left.replaces || !out.once_more || !left.cells.iter().any(|(c, known)| known.within || here(c)) {
                    return Some(left);
                }
                Some(Arc::new(Arrival { replaces: true, ..Arrival::clone(&left) }))
            }));
        }
    }

    /// Whether this very cell came in at a frame that `is`, and if so, whether with all in it. It costs how often it came.
    pub(super) fn came_in(&self, cell: &CellKey, is: impl Fn(Frame) -> bool) -> Option<bool> {
        let by = self.0.read().unwrap_or_else(|e| e.into_inner());
        let at = by.cells().get(cell)?.iter().filter(|(f, _)| is(*f)).map(|(_, within)| *within);
        at.reduce(|a, b| a | b)
    }

    fn has_own(&self, f: Frame) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).by.get(&f).is_some_and(|at| at.iter().any(|a| a.own.is_some()))
    }

    /// Something that is in place already counts from the start of `f` on, or no longer does.
    pub(super) fn changed(&self, f: Frame) {
        let mut c = self.6.write().unwrap_or_else(|e| e.into_inner());
        c.count += 1;
        // Any two sets of them have different sums, but for a chance of one in 2^64.
        let mut tag = c.count.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        tag = (tag ^ tag >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        tag = (tag ^ tag >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        tag ^= tag >> 31;
        let before = c.before(f);
        c.by.entry(f).or_insert((0, before)).0 ^= tag;
        // Mostly it is the newest frame, or one just before that.
        c.by.range_mut(f..).for_each(|(_, (_, sum))| *sum ^= tag);
    }

    /// What a step of `f` puts into the sum.
    fn changed_at(&self, f: Frame) -> u64 {
        self.6.read().unwrap_or_else(|e| e.into_inner()).by.get(&f).map_or(0, |(tag, _)| *tag)
    }

    /// The sum that a state at the start of `f` has if it was stepped with all there is.
    pub(super) fn came_before(&self, f: Frame) -> u64 {
        self.6.read().unwrap_or_else(|e| e.into_inner()).before(f)
    }

    fn returns<T>(&self, with: impl FnOnce(&mut Returns) -> T) -> T {
        with(&mut self.10.write().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn at(&self, f: Frame) -> Vec<Arc<Arrival>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).by.get(&f).cloned().unwrap_or_default()
    }

    /// The same list for a copy that steps from the start of `f` on, whatever the live line forgets meanwhile.
    pub(super) fn held_from(&self, f: Frame) -> Arrivals {
        let own = Arc::new(f);
        let mut all = self.9.all.write().unwrap_or_else(|e| e.into_inner());
        all.push(Arc::downgrade(&own));
        drop(all);
        let mut held = self.clone();
        held.9.own = Some(own);
        held
    }

    /// The live line steps nothing before `f` any more. What a copy may still step past stays: also what others said of places far away, or that copy ends with a world in which nobody ever
    /// said it.
    pub(super) fn forget_below(&self, f: Frame) {
        let live = f;
        let f = self.9.oldest().map_or(f, |held| held.min(f));
        self.far().forget_below(f, live);
        self.ended().forget_below(f);
        self.0.write().unwrap_or_else(|e| e.into_inner()).forget_below(f);
        self.5.forget_below(f);
        self.returns(|r| r.of.retain(|(_, word), _| *word >= f));
        let mut c = self.6.write().unwrap_or_else(|e| e.into_inner());
        if c.by.first_key_value().is_some_and(|(at, _)| *at < f) {
            c.old = c.before(f);
            c.by = c.by.split_off(&f);
        }
        self.7.forget_below(f);
        self.8.forget_below(f);
    }
}

/// What of the world came and is to go ([module docs](self)).
#[derive(Clone, Debug, Default)]
pub(super) struct Cells {
    pub(super) arrivals: Arrivals,
    /// For the log ([`super::far`]).
    pub(super) ties: Vec<pe_seams::far::Tie>,
    /// The first frame to step again for an arrival.
    pub(super) back_to: Option<Frame>,
    /// The cells to let go, with or without everything smaller in them, as entries of a map that has nothing else. Each counts
    /// since the frame it went at: it is kept as long as a state from before that is.
    unwanted: Option<Here>,
    /// Single things to let go, since when.
    unwanted_things: BTreeMap<ObjectId, Frame>,
    /// As of which frames something is on its way here ([`pe_seams::presence::walking::Walks::keep_since`]).
    pub(super) on_its_way: Vec<Frame>,
    /// Where bodies looked in the last step, places that are missing and that nobody tells of ([`super::walking`]).
    pub(super) looked_out: Vec<(Pos, Pos)>,
    /// Places here in which time stood still, and somebody came ([`super::wakes`]); and whether a re-run beside this one was swapped in
    /// since they were looked through.
    pub(super) wakes: super::wakes::Wakes,
    pub(super) wakes_swapped: bool,
    /// As of which frame this machine's map was laid last ([`ReplicaImpl::become_a_part`]).
    pub(super) laid: Option<Frame>,
    /// Places in use here from an older copy ([`Arrival::older`]).
    pub(super) older: Lay,
    /// Of those in which an older copy only stands in, what it put there itself: if another one takes its place, that goes. Whatever else lies there came from somebody, and stays.
    pub(super) put_there: Lay,
    /// The state at the end of this player's own part, once they have gone over to the others' ([`super::far`]).
    pub(super) own_was: Option<Box<World>>,
    /// The ends that the world has named, by whose they are and the frame at which they began ([`Gap::begun`]).
    ends: BTreeMap<(MemberKey, Frame), KnownEnd>,
    /// [`pe_seams::presence::walking::Walks::new_along`].
    pub(super) new_along: Option<(usize, Vec<(ObjectId, &'static str)>)>,
    /// [`pe_seams::presence::walking::Walks::guess_went_in`].
    pub(super) guess_went_in: Option<BTreeMap<CellKey, bool>>,
    /// Who gives what is being taken in ([`pe_seams::presence::walking::Walks::take_from`]).
    pub(super) giver: Option<MemberKey>,
    /// What was put somewhere else as a place woke, by the frame, with how far and whether the log has it ([`ReplicaImpl::jumped`]).
    jumped: BTreeMap<(Frame, ObjectId), (f64, bool)>,
}

/// So far something has to be put for the log to hear of it, in metres.
const JUMPED: f64 = 0.1;

/// Somebody's end, as the live world named it. The world forgets it again: after a while, or once they are back. What
/// happened in between stays as it was, so it still counts for the frames it is about.
#[derive(Clone, Copy, Debug)]
struct KnownEnd {
    gap: Gap,
    /// The live frame at which it was known.
    known: Frame,
    /// Something at or below `known` has changed since, perhaps the very entry that took them out: unless the world names it
    /// again, it never was.
    unsure: bool,
}

/// How many of those are kept: a few at a time are asked for.
const LOOKED_OUT: usize = 64;

/// How often what happened, for tests and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellCounts {
    pub arrived: u64,
    /// Arrivals a step put in, first or again.
    pub put_in: u64,
    pub let_go: u64,
    /// Bodies marked for having looked into a place that is missing.
    pub looked_out: u64,
    /// Pairs that should have met before one of them came in, and were marked.
    pub missed: u64,
    /// Places here that woke, and how often one did so at a later frame than the right one.
    pub woke: u64,
    pub woke_late: u64,
    /// How often an answer went in, first or again, and the things that were another then ([`super::far`]).
    pub answers: u64,
    pub answered: u64,
    /// How often an answer was left out, first or again, since something that stays here is held to something in it ([`ReplicaImpl::without_those`]).
    pub left_out: u64,
    /// How many places that somebody gave as a guess stayed as they are here, since they are right ([`ReplicaImpl::right_since_return`]), and how many more didn't come only because they share something with one of those.
    pub guesses_right: u64,
    pub guesses_beside: u64,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Whether `a`, which says nothing of a place, is about something that a return knows whose last steps are being made ([`Self::leaves_out_now`]), or that is in while nobody who tells `a` has theirs in
    /// ([`pe_seams::returning::Returns::others_not_in`]).
    pub(super) fn is_known_by_return(&self, a: &Arrival) -> bool {
        let is_about = |world: &World, places: &Places, cells: &BTreeSet<CellKey>| {
            ByReturn { world, places: places.clone(), cells }.is_about(a)
        };
        if let (Some(cells), Some((.., places, (world, _)))) = (self.leaves_out_now(), &self.joins_out) {
            return is_about(world, places, &cells);
        }
        let Some((cells, (world, places), not_in)) = &self.returned else { return false };
        let none_is_in = not_in.as_ref().is_none_or(|not_in| a.tellers.iter().all(|m| not_in.contains(m)));
        !a.tellers.is_empty() && none_is_in && is_about(world, places, cells)
    }

    /// Of the places that `a` gives as a guess, those that are right here, while this player's own return is in and somebody else's isn't ([`pe_seams::returning::Returns::others_may_be_out`]). What the one who gives them has may be the world of before,
    /// whoever they are and whatever was asked, and the guess would go over what the return has just brought: in the end nobody had it for certain (case 45, `l45-1175a`; @chunks-reviewer). What is lacking, old or a guess
    /// here comes in all the same, and so does what somebody has for certain.
    fn right_since_return(&self, a: &Arrival) -> BTreeSet<CellKey> {
        // While it goes in, what is certain with it: until that is stepped up to the present, answers from before may still come, and would go into its world too (@chunks-reviewer).
        if let (true, Some(_), Some((.., (world, _)))) = (a.guess, self.leaves_out_now(), &self.joins_out) {
            return certain_in(world, a);
        }
        // Right after it went in nobody has said yet whose isn't.
        let holds = a.guess && (self.others_out || self.returned.is_some());
        let Some(w) = self.world.part_world().filter(|_| holds) else { return BTreeSet::new() };
        // What came of somebody who was there after that isn't in what those give who are still in the world of before (@chunks-reviewer).
        let of_before = self.cells.giver.or(a.tellers.first().copied()).is_some_and(|m| self.is_behind(&m));
        certain_in(w, a).into_iter().filter(|c| of_before || !w.is_old(c)).collect()
    }

    /// Whether `who` may still have the world of before a return that is in here ([`pe_seams::returning::Returns::others_behind`]). Right after it went in that is everybody.
    pub(super) fn is_behind(&self, who: &MemberKey) -> bool {
        self.others_behind.contains(who) || matches!(self.returned, Some((.., None)))
    }

    /// Takes `a` in: the frames from its own on are stepped again with it, from the next [`Replica::advance`] on. One from
    /// before what the live history may go back to is stepped beside it, as a late entry from there is, where re-runs are on.
    pub fn arrive(&mut self, mut a: Arrival) -> Result<(), ArriveError> {
        self.may_begin_at(a.at)?;
        // What this machine woke itself stays, as in [`Arrivals::leave_out`]. What is told of single things doesn't, as there: whoever tells it may not have their own return in yet.
        if a.cells.is_empty() && self.is_known_by_return(&a) {
            return Ok(());
        }
        let is_in = |out: &Arc<BTreeSet<CellKey>>| a.names_one(out) || !a.cells.is_empty() && a.brings_from(out);
        if let Some(out) = self.leaves_out_now().filter(|out| a.own.is_none() && is_in(out)) {
            let joined = self.joins_out.as_ref().map(|(.., joined)| joined);
            let same = |a: &Arrival, x| joined.is_some_and(|j| lies_the_same(j, a, x));
            let Some(rest) = a.but_all_in(&out, &same) else { return Ok(()) };
            a = rest;
        }
        let right = self.right_since_return(&a);
        if !right.is_empty() {
            let joined = self.leaves_out_now().and(self.joins_out.as_ref()).map(|(.., joined)| joined);
            let same = |a: &Arrival, x| match joined {
                Some(j) => lies_the_same(j, a, x),
                None => self.world.part_world().is_some_and(|w| w.same_object(&a.world, x)),
            };
            let rest = a.but_all_in(&right, &same);
            let went: BTreeMap<CellKey, bool> =
                rest.iter().flat_map(|a| &a.cells).map(|(c, known)| (*c, known.within)).collect();
            let stays = a.cells.iter().filter(|(c, _)| right.contains(c)).count();
            self.cell_counts.guesses_right += stays as u64;
            self.cell_counts.guesses_beside += (a.cells.len() - stays).saturating_sub(went.len()) as u64;
            self.cells.guess_went_in = Some(went);
            let Some(rest) = rest else { return Ok(()) };
            a = rest;
        }
        self.wanted_again(&a);
        let at = a.at;
        let given = self.changes_in_given(&a);
        self.cells.arrivals.add(a);
        self.begin_again_at(at);
        self.go_on_giving(at, given);
        self.cell_counts.arrived += 1;
        Ok(())
    }

    /// What lay in those of these cells that are here from an older copy when that came in or began to be used ([`Arrival::older`]). `stands`:
    /// also of those that are missing, in which nothing lay.
    pub(super) fn lay_of(&self, cells: &[(CellKey, Known)], stands: bool) -> Lay {
        let its: BTreeMap<CellKey, bool> = cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let mut lay: Lay =
            self.cells.older.iter().filter(|(c, _)| covers(&its, c)).map(|(c, l)| (*c, l.clone())).collect();
        if let Some(w) = self.world.part_world().filter(|_| stands) {
            its.into_keys().filter(|c| !w.here().has(c)).for_each(|c| _ = lay.entry(c).or_default());
        }
        lay
    }

    /// `a` comes in: nothing that it covers is to go any more.
    pub(super) fn wanted_again(&mut self, a: &Arrival) {
        if let Some(unwanted) = &mut self.cells.unwanted {
            a.cells.iter().for_each(|(c, known)| unwanted.forget(*c, known.within));
        }
        self.cells.unwanted_things.retain(|x, _| !a.ids.contains(x));
    }

    /// Whether the frames from `f` on can be stepped again with something that came in from others.
    pub(super) fn may_begin_at(&self, f: Frame) -> Result<(), ArriveError> {
        if self.world.part_world().is_none() {
            return Err(ArriveError::Whole);
        }
        if f > self.frame {
            return Err(ArriveError::Ahead);
        }
        let oldest = self.oldest_to_begin_at();
        if f < oldest { Err(ArriveError::TooOld { oldest }) } else { Ok(()) }
    }

    /// The oldest frame from which on it can still be stepped again.
    pub(super) fn oldest_to_begin_at(&self) -> Frame {
        let floor = self.rollback_floor();
        match self.steps_beside() {
            true => self.tail(),
            false => self.ring.frames().find(|&k| k >= floor).unwrap_or(self.frame),
        }
    }

    /// The next [`Replica::advance`] steps again from `f` on.
    pub(super) fn begin_again_at(&mut self, f: Frame) {
        self.go_back_to(f, "something came in from another player");
    }

    /// Takes back a group that came in at `at` without a cell, named by `what` ([`Arrival::named`]): the frames from there on are
    /// stepped again without it. `false` if there's none.
    pub fn take_back(&mut self, at: Frame, what: ObjectId) -> bool {
        let gone = self.cells.arrivals.remove(at, what);
        if gone {
            // The state kept for `at` has it.
            let before = Frame(at.0.saturating_sub(1));
            self.go_back_to(before, "what another player told was taken back");
        }
        gone
    }

    /// Lets these cells go once the live history stands at its present, each with everything smaller in it if so said. What
    /// belongs to the group of something that stays, stays too.
    pub fn let_go(&mut self, cells: impl IntoIterator<Item = (CellKey, bool)>) {
        // Only cells of the levels that aren't always here can go.
        let Some(from) = self.world.part_world().and_then(|w| w.here().all_from()) else { return };
        let unwanted = self.cells.unwanted.get_or_insert_with(|| Here::only_from(from));
        let state = CellState::Whole { since: self.frame };
        cells.into_iter().for_each(|(c, within)| unwanted.set(c, Known { state, within }));
    }

    /// Lets single things go, as [`Self::let_go`] does cells: what was told and isn't needed any more. One in a cell that is here
    /// stays, and with it its whole group.
    pub fn let_go_things(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let now = self.frame;
        self.cells.unwanted_things.extend(ids.into_iter().map(|x| (x, now)));
    }

    /// Since when the first of what was let go is still remembered, for tests: as long as a state is kept that has it.
    pub fn unwanted_since(&self) -> Option<Frame> {
        let of = |k: Known| if let CellState::Whole { since } = k.state { Some(since) } else { None };
        let cells = self.cells.unwanted.iter().flat_map(Here::entries).filter_map(|(_, k)| of(k));
        cells.chain(self.cells.unwanted_things.values().copied()).min()
    }

    /// Whom to ask who answers for a place that isn't here ([`Told`]), from the next step on. Without one, nobody does: whatever
    /// looks into such a place is open.
    pub fn ask_who_tells(&mut self, told: Told) {
        *self.cells.arrivals.1.write().unwrap_or_else(|e| e.into_inner()) = Some(told);
    }

    /// An [`Arrival`] from another machine's bytes ([`Arrival::to_bytes`]), for [`Self::arrive`]. Whether it is what it says it is
    /// isn't asked here.
    pub fn read_arrival(&self, bytes: &[u8]) -> Result<Arrival, ArrivalError> {
        let world = self.world.part_world().ok_or(ArrivalError::NoPart)?;
        let image = self.ring.frames().filter_map(|f| groups_of(&self.ring.get(f)?.image)).last();
        Arrival::from_bytes(bytes, world, image.ok_or(ArrivalError::NoPart)?)
    }

    pub fn cell_counts(&self) -> CellCounts {
        self.cell_counts
    }

    /// Whether a change below the live history's floor can be stepped beside it.
    fn steps_beside(&self) -> bool {
        self.rerun_start.is_some() && self.horizon.is_some()
    }

    /// Back to the frame of what arrived since the last advance, if it isn't the next to step: the frame it went back to. Below
    /// the floor a re-run takes it, and one that is under way takes it in any case.
    pub(super) fn go_back_for_arrivals(&mut self, source: &dyn EntrySource) -> Option<Frame> {
        // If those states aren't kept any more, what became clear counts from the word on.
        if let Some(f) = self.cells.arrivals.returns(|r| r.back_to.take()).filter(|f| self.may_begin_at(*f).is_ok()) {
            self.go_back_to(f, "it became clear what somebody has who came back");
        }
        // An answer has to go in sooner than it did. If it can't any more, whoever gave it is asked again: their word isn't in.
        if let Some(f) = self.cells.arrivals.far().take_back() {
            match self.may_begin_at(f) {
                Ok(()) => self.go_back_to(f, "an edit came out differently with what somebody said"),
                Err(_) => self.faults += 1,
            }
        }
        let Some(f) = self.cells.back_to.filter(|f| *f < self.frame) else {
            self.cells.back_to = None;
            return None;
        };
        let below = f < self.rollback_floor();
        if below && !self.steps_beside() {
            // The floor passed it since it came.
            self.cells.back_to = None;
            self.faults += 1;
            return None;
        }
        // As with an action that comes late: the states kept from after it lack it. If the oldest one to begin at came to be one of those, no later change would find
        // a state to be stepped again from, and this machine had to take somebody else's world. It goes by the oldest one to begin at, and that is held from here on only by
        // what is under way: so not before (@chunks-reviewer).
        self.drop_history_above(f, false);
        self.cells.back_to = None;
        if below || self.rerun.is_some() {
            self.rerun_change(f, Brings::Place, source);
        }
        if below { None } else { self.roll_back(f) }
    }

    /// Forgets the arrivals of frames that are never stepped again: those below every state kept for stepping from.
    pub(super) fn trim_arrivals(&mut self) {
        if !self.world.in_parts() && self.world.part_world().is_none() {
            return;
        }
        let kept = [
            self.ring.frames().next(),
            self.derived.keys().next().copied(),
            self.rerun_states.keys().next().copied(),
            self.first_needed(),
            Some(self.tail()),
            // A copy that steps beside it still puts in what it comes past.
            self.rerun.as_ref().map(|job| job.frame()),
            // Whether one of these is as it was is asked by what came before it.
            self.given.keys().next().copied(),
            // The last joining may go in once more, and then all is stepped from there (@chunks-reviewer).
            self.was_apart.as_ref().map(|(at, _)| *at),
        ];
        if let Some(oldest) = kept.into_iter().flatten().min() {
            self.cells.arrivals.forget_below(oldest);
            self.forget_unwanted(oldest);
            self.trim_wakes(oldest);
        }
    }

    /// The world's first state is kept for good, but nothing is stepped from it once the source was told of a later tail: the
    /// entries in between go. What two did apart isn't worked out from it either, since they parted after that tail, and the state
    /// there stays for them.
    fn first_needed(&self) -> Option<Frame> {
        let first = self.first.as_ref().map(|(f, _)| *f)?;
        self.reported_tail.is_none_or(|t| t <= first).then_some(first)
    }

    /// What went before the oldest state that is kept, `oldest`, doesn't come back with any of them.
    fn forget_unwanted(&mut self, oldest: Frame) {
        self.cells.unwanted_things.retain(|_, went| *went >= oldest);
        let Some(unwanted) = &mut self.cells.unwanted else { return };
        let went = |k: &Known| matches!(k.state, CellState::Whole { since } if since < oldest);
        let old: Vec<CellKey> = unwanted.entries().filter(|(_, k)| went(k)).map(|(c, _)| c).collect();
        // A cube that stands for all in it goes with all in it: whatever is told apart has an entry of its own.
        for c in old {
            let within = unwanted.known(&c).is_some_and(|k| k.within);
            unwanted.forget(c, within);
        }
        if unwanted.entries().next().is_none() {
            self.cells.unwanted = None;
        }
    }

    /// The start of a step: what arrives at this frame comes in, whose time ends with it are out, and the physics notes where it
    /// looks.
    pub(super) fn begin_part(&mut self, f: Frame, live: bool) {
        // Read first: whatever is counted is in place by then. And added last, as the state kept for `f` doesn't count it yet.
        let changed = self.cells.arrivals.changed_at(f);
        // Where this player is themselves, it's theirs, whatever anybody had said of it before (point 30).
        if let Some(me) = self.cells.arrivals.me()
            && let Some(w) = self.world.part_world_mut().filter(|w| !w.not_as_said().is_empty())
        {
            let there = w.presences();
            w.are_as_said(|c, _| there.present(&me, c).is_some());
        }
        self.come_in(f, live);
        self.vector.add_came(changed);
        self.mark_for_the_silent(f);
    }

    fn come_in(&mut self, f: Frame, live: bool) {
        // What steps on from a state of before this machine had its map gets it at the same frame as the first time. Without one it took in nothing that others said, and stepped all of the domain
        // as if it were this player's: a copy that began there put a world in the running one's place in which all of that was lost, and nobody noticed (point 21).
        let has_its_map = || self.cells.laid.is_some_and(|at| at <= f);
        if self.world.part_world().is_none()
            && !(self.world.in_parts() && (has_its_map() || self.cells.arrivals.has_own(f)) && self.become_a_part())
        {
            self.keep_before(live);
            return self.end_times(f);
        }
        if self.telling.asks(live) && self.masked.is_none() {
            self.see_what_came_back(f);
        }
        if self.let_in(f) {
            if self.telling.asks(live) {
                self.look_again(f);
            }
            // The kept state of a frame has all that was told for it.
            if live {
                self.keyframe(f);
                // So has its root, which is taken from that state; the check of it was from before anything came in.
                if self.sig_heads.get(&f).is_some_and(|s| s.root.is_none()) {
                    self.sig_expect(f);
                }
            }
        }
        self.keep_before(live);
        // Not in the kept state: it is the last that they have part in, and what they stated of it has to fit the others' word.
        self.end_times(f);
        if self.physics.looking() {
            // What a step before a roll-back noted.
            let _ = self.physics.take_looked();
        } else {
            self.physics.set_looking(true);
        }
    }

    /// The state as it stands at `f` between two steps gets what the next step would begin with, for whoever states it. Whether
    /// that changed it.
    pub(crate) fn begin_state(&mut self, f: Frame) -> bool {
        self.world.part_world().is_some() && self.let_in(f)
    }

    /// From this step on no time runs because of those whose last state is the one at `f`: the step from it would make things of
    /// theirs that nobody else has and nobody ever compared.
    fn end_times(&mut self, f: Frame) {
        if self.world.in_parts() {
            let ended: Vec<MemberKey> = self.cells.arrivals.ends().at(f).collect();
            ended.iter().for_each(|who| self.world.end_presence(*who));
        }
    }

    /// The entries of `f` are in. Whoever came or went on by one of them, but was gone before anything of it had settled, was never
    /// there: the end of their time lies before it.
    pub(super) fn stay_ended(&mut self, f: Frame) {
        if self.world.in_parts() {
            let ended: Vec<MemberKey> = self.cells.arrivals.ends().within(f).collect();
            ended.iter().for_each(|who| self.world.end_presence(*who));
        }
    }

    /// The end of an advance: what the world says of those who are gone may give one of them another end than the frames were
    /// stepped with. Then they are stepped again from there on, by the next advance.
    pub(super) fn look_for_ends(&mut self) {
        if !self.world.in_parts() {
            return;
        }
        let (frame, named) = (self.frame, self.world.ends());
        for (who, gap) in named.iter() {
            let known =
                self.cells.ends.entry((who, gap.begun)).or_insert(KnownEnd { gap, known: frame, unsure: false });
            (known.gap, known.unsure) = (gap, false);
        }
        let is_named = |(who, begun): &(MemberKey, Frame)| named.end(who, *begun).is_some();
        if self.pending_late_low().is_none() {
            self.see_who_never_ended(&named);
        }
        let all = |ends: &BTreeMap<(MemberKey, Frame), KnownEnd>| -> Ends {
            ends.iter().map(|((who, _), e)| (*who, e.gap)).collect()
        };
        // The world lets go of an old end only as somebody else goes. If that is stepped again from a moment before, it names it once more, and what was over long before any state that is kept can't change:
        // this player would have to go over to the others for nothing (case 4, @provenance-eng).
        let (tail, was) = (self.tail(), self.cells.arrivals.ends());
        // Whose end is in order the world may not know any more, or not yet again, if something from before it was known is stepped again. By the world alone this player would then go back to where they left, each time
        // anew for as long as no advance gets past that (@chunks-reviewer).
        let changed = was.changed_since(&all(&self.cells.ends).in_order_as(&named, &was), tail);
        // What the world has let go of, of frames that are never stepped again, isn't needed any more: somebody whose machine is
        // slow leaves one behind each minute.
        let telling = &mut self.telling;
        self.cells.ends.retain(|k, e| {
            let keep = e.unsure || e.gap.last.max(e.gap.begun).next() >= tail || is_named(k);
            if !keep {
                telling.has_ended(k.0, e.gap);
            }
            keep
        });
        // What two told each other counts from where all began anew, too.
        let now = all(&self.cells.ends).begun_as(&named).in_order_as(&named, &was);
        if now != was {
            self.cells.arrivals.set_ends(now);
            self.telling.recount = true;
        }
        let Some(from) = changed else { return };
        // The state kept at an end's own frame is without it.
        self.go_back_to(Frame(from.0.saturating_sub(1)), "a player's part ended otherwise than was known");
    }

    /// The next advance steps again from `back`, since `why`: for the log, should that not be possible any more.
    pub(super) fn go_back_to(&mut self, back: Frame, why: &'static str) {
        self.note_why(back, why);
        if self.import_at.is_some_and(|at| back < at) {
            // Before this machine's world began: it can't work that out, and somebody else has to give it theirs.
            self.lose_rerun(back);
            return;
        }
        self.cells.back_to = Some(self.cells.back_to.map_or(back, |f| f.min(back)));
        self.cells.arrivals.changed(back);
    }

    /// From where on that is, if anything is to be stepped again.
    pub(super) fn steps_again_from(&self) -> Option<Frame> {
        self.cells.back_to
    }

    /// Whether the next advance steps again what was stepped already.
    pub(super) fn steps_again(&self) -> bool {
        self.cells.back_to.is_some_and(|f| f < self.frame)
    }

    /// An imported world was stepped with the ends it names.
    pub(super) fn ends_from_import(&mut self) {
        let (known, ends) = (self.frame, self.world.ends());
        self.cells.ends =
            ends.iter().map(|(who, gap)| ((who, gap.begun), KnownEnd { gap, known, unsure: false })).collect();
        self.cells.arrivals.set_ends(ends);
        self.telling.recount = true;
        // So it was with what had been signed as not found by then: its rows have that.
        self.cells.arrivals.8.forget_below(Frame(u64::MAX));
    }

    /// What was known of ends since `f` has to show again: an entry there is new, or gone. Or what was stepped again beside the live world from there on has just taken its place. Until then the old
    /// one went on naming its ends, also such as never were: somebody's leaving came late, say, and their next one ended nothing, since they had come back to no place (case 45, `l45-1116b`). For as long
    /// as such an end is known, all that they tell is passed over.
    pub(super) fn unsure_of_ends(&mut self, f: Frame) {
        self.cells.ends.values_mut().filter(|e| e.known >= f).for_each(|e| e.unsure = true);
    }

    /// Nothing is on its way any more that the world lacks. So an end that had to show again and that it doesn't name never was. Where somebody was away at that time in any case it ended nothing, and nothing
    /// is stepped again for it: the frames here came out the same with it (@chunks-reviewer). Of one that is over for longer than the world remembers any it says nothing either way, and that one stays.
    fn see_who_never_ended(&mut self, named: &Ends) {
        let now = self.frame;
        let forgets = pe_world::presence::KEPT * u64::from(self.world.settings().rate.hz());
        let is_over = |g: &Gap| g.again.unwrap_or_default().max(g.begun).0 + forgets < now.0;
        let mut idle: BTreeSet<(MemberKey, Frame)> = BTreeSet::new();
        self.cells.ends.retain(|(who, begun), e| {
            if !e.unsure || e.known >= now {
                return true;
            }
            e.unsure = false;
            let stays = is_over(&e.gap) || named.end(who, *begun).is_some();
            idle.extend((!stays && !named.counts(who, e.gap.last)).then_some((*who, *begun)));
            stays
        });
        if !idle.is_empty() {
            let was = self.cells.arrivals.ends();
            let left: Ends = was.iter().filter(|(who, g)| !idle.contains(&(*who, g.begun))).collect();
            self.cells.arrivals.set_ends(left.begun_as(&was).in_order_as(&was, &was));
            self.telling.recount = true;
        }
    }

    /// Everybody's ends as the frames here are stepped with them: those that the world names, and those that it has let go of since and that still count for frames that are kept.
    pub fn ends_known(&self) -> Ends {
        self.cells.arrivals.ends()
    }

    /// Before what is told of `f` comes in: what came back as a guess and is told now, was it right? See [`Returns`].
    fn see_what_came_back(&mut self, f: Frame) {
        let all = self.cells.arrivals.at(f);
        let Some(world) = self.world.part_world().filter(|_| all.iter().any(|a| a.named.is_some())) else { return };
        self.cells.arrivals.returns(|r| {
            for (a, what) in all.iter().filter_map(|a| Some((a, a.named?))) {
                for &x in &a.ids {
                    let right = world.store().exists(x) && world.same_but_motion(&a.world, x);
                    // Somebody has it after all, for a frame at which it seemed that nobody does.
                    let no_word =
                        |((_, at), k): (&(ObjectId, Frame), &Return)| (k.word.is_none()).then_some((*at, k.back));
                    let later: Vec<(Frame, Frame)> =
                        r.of.range((x, f.next())..=(x, Frame(u64::MAX))).filter_map(no_word).collect();
                    for (at, back) in later {
                        r.of.remove(&(x, at));
                        r.go_back_to(back);
                    }
                    let known = r.of.get(&(x, f)).filter(|k| k.word.is_some()).copied();
                    let from = match (world.open().back.get(&x), known) {
                        // What is known of it covers this return too.
                        (Some(&back), Some(k)) if k.back <= back && k.right == right => continue,
                        (Some(&back), k) => k.map_or(back, |k| k.back.min(back)),
                        // It counted as right, and with another action it isn't any more.
                        (None, Some(k)) if k.right && !right && world.store().exists(x) => k.back,
                        _ => continue,
                    };
                    if from < f {
                        r.of.insert((x, f), Return { back: from, from, word: Some(what), right });
                        r.go_back_to(from);
                    }
                }
            }
        });
    }

    /// Nobody is left who could tell how `x` is at the start of `at`, which came back as a guess at `back`: it goes on as it is here, and counts
    /// as right from there on. If somebody still has it otherwise, that shows once they are back, as anything does.
    pub(super) fn nobody_can_tell(&mut self, x: ObjectId, back: Frame, at: Frame) {
        self.cells.arrivals.returns(|r| {
            r.of.insert((x, at.next()), Return { back, from: back, word: None, right: true });
            r.go_back_to(back);
        });
    }

    /// Somebody has all the places for certain, `since` the frame given, where `x` has been, which came back as a guess at `back`, and nobody
    /// has it. So it is elsewhere, and only let go of here: from the return on, or if they had those places only later, from `at` on. What it
    /// did until then stays. `false` if that is known.
    pub(super) fn is_not_here(&mut self, x: ObjectId, [back, since, at]: [Frame; 3]) -> bool {
        self.cells.arrivals.returns(|r| {
            if r.of.contains_key(&(x, at.next())) {
                return false;
            }
            let from = if since <= back { back } else { at };
            if back < from {
                r.of.insert((x, at), Return { back, from: back, word: None, right: true });
            }
            r.of.insert((x, at.next()), Return { back, from, word: None, right: false });
            r.go_back_to(back);
            true
        })
    }

    /// The word on `what` at `at` is another now, or none: what followed from it isn't known any more.
    pub(super) fn is_unclear_again(&mut self, at: Frame, what: ObjectId) {
        self.cells.arrivals.returns(|r| {
            let gone: Vec<_> =
                r.of.iter()
                    .filter(|((_, word), k)| *word == at && k.word == Some(what))
                    .map(|(k, r)| (*k, r.from))
                    .collect();
            for (key, from) in gone {
                r.of.remove(&key);
                r.go_back_to(from);
            }
        });
    }

    /// At the start of `f`: what came back as a guess and is known by a later word to have been right is certain, and what wasn't there goes.
    /// Whether there was any.
    fn as_it_became_clear(&mut self, f: Frame) -> bool {
        let Some(world) = self.world.part_world() else { return false };
        let open = world.open();
        let clear: Vec<(ObjectId, bool)> = self.cells.arrivals.returns(|all| {
            let counts = |x: &ObjectId, k: &Return| {
                // Another return than the one that this is about is yet to become clear.
                let guess = open.back.get(x).is_some_and(|r| *r >= k.back) && !open.silent.contains(x);
                // One that counted as right up to there.
                let certain = !k.right && k.from == f && k.back < f && !open.things.contains_key(x);
                guess || certain && world.store().exists(*x)
            };
            let now = all.of.iter().filter(|((_, word), k)| k.from <= f && f < *word);
            now.filter(|((x, _), k)| counts(x, k)).map(|((x, _), k)| (*x, k.right)).collect()
        });
        let any = !clear.is_empty();
        self.telling.just_came.extend(clear.iter().map(|(x, _)| *x));
        for (x, right) in clear {
            if !right {
                self.faults += u64::from(self.take_thing_out(x, f).is_err());
            } else if let Some(w) = self.world.part_world_mut() {
                w.are_certain(w.with_all_below([x]));
            }
        }
        any
    }

    /// Takes `x` out with all that comes along with it. What it touched stays as it is, and is a guess from `f` on.
    fn take_thing_out(&mut self, x: ObjectId, f: Frame) -> Result<(), PhysicsError> {
        let Some(world) = self.world.part_world().filter(|w| w.store().exists(x)) else { return Ok(()) };
        let going = world.would_go([x]);
        let bodies: Vec<ObjectId> = going.iter().copied().filter(|&x| self.physics.has_body(x)).collect();
        let left: Vec<ObjectId> = if bodies.is_empty() {
            Vec::new()
        } else {
            self.physics.group_of(&bodies, false)?.0.into_iter().filter(|x| !going.contains(x)).collect()
        };
        if left.is_empty() {
            self.physics.take_out(&bodies)?;
        } else {
            bodies.into_iter().try_for_each(|x| self.physics.remove_body(x))?;
        }
        let w = self.world.part_world_mut().expect("a part");
        // It is known that it isn't here.
        w.are_certain(going);
        w.unload([x]).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.mark_open(w.with_all_below(left), f);
        w.follow_open();
        Ok(())
    }

    /// Whatever arrives at `f`, where the state stands, comes in, unless it is here already. Whether there was any. A step does it
    /// first of all; whoever reads the state between two steps has to do it too.
    pub(crate) fn let_in(&mut self, f: Frame) -> bool {
        let all = self.cells.arrivals.at(f);
        self.telling.just_came.clear();
        let mut any = self.as_it_became_clear(f);
        // What came with a place that woke at this very frame.
        let mut woke: BTreeSet<ObjectId> = BTreeSet::new();
        let far = self.cells.arrivals.far().at(f);
        // What a place of this machine's own came to is made of the state kept for this frame, and that has what others said in it. A re-run beside the game comes here with a state that
        // hasn't: so what they said goes in before it.
        let (all, own): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| far.is_empty() || a.own.is_none());
        self.arrivals_in(all, &mut woke, &mut any);
        for a in far {
            any = true;
            match self.answer_goes_in(&a, f) {
                Ok(things) => {
                    self.cell_counts.answers += 1;
                    self.cell_counts.answered += things as u64;
                }
                Err(_) => self.faults += 1,
            }
        }
        self.arrivals_in(own, &mut woke, &mut any);
        let ended = self.guesses_end(f);
        self.begins_anew(f) || ended || any
    }

    /// These come in, one after the other. `woke`: what came with those that woke at this frame. `any`: whether there was any.
    pub(super) fn arrivals_in(&mut self, all: Vec<Arc<Arrival>>, woke: &mut BTreeSet<ObjectId>, any: &mut bool) {
        for a in all {
            // Another place than the one it was made of: a step of this frame has it woken anew. If nobody is there by now, no step does: so it is looked for ([`super::wakes`]).
            if a.own.as_ref().is_some_and(|of| !self.still_is(&a, of)) {
                let comes = |w: &World| a.cells.iter().any(|(c, _)| !w.here().has(c));
                self.cells.wakes_swapped |= self.world.part_world().is_some_and(comes);
                continue;
            }
            *any = true;
            let own = self.own_stays(&a);
            let before = if a.woke { self.lies_of(&a) } else { BTreeMap::new() };
            let guesses =
                |w: &World| a.ids.iter().copied().filter(|x| w.open().things.contains_key(x)).collect::<Vec<_>>();
            let guesses = self.world.part_world().filter(|_| a.named.is_some()).map(guesses).unwrap_or_default();
            let put = self.put_arrival_beside(&a, woke, own);
            if let Some(&from) = a.tellers.first().filter(|_| put.is_ok()) {
                self.note_whose(&guesses, from, a.at);
            }
            if put.is_ok() && !before.is_empty() {
                self.note_jumps(&a, &before);
            }
            if put.is_ok() {
                self.own_is_known(&a);
            }
            if a.woke {
                woke.extend(a.ids.iter().copied());
            }
            match put {
                Ok(missed) => {
                    self.cell_counts.put_in += 1;
                    self.cell_counts.missed += missed;
                }
                Err(_) => self.faults += 1,
            }
        }
    }

    /// Where what comes with `a` is here now, but for what is a player's own.
    fn lies_of(&self, a: &Arrival) -> BTreeMap<ObjectId, Pos> {
        let Some(w) = self.world.part_world() else { return BTreeMap::new() };
        let own = w.on_players();
        let at = |x: ObjectId| Some((x, w.store().world_transform(x)?.pos));
        a.ids.iter().copied().filter(|x| !own.contains(x)).filter_map(at).collect()
    }

    /// Whoever runs is present in no small cells. What they knock over there goes on, and yet the place counts as one that stood still, so it wakes with everything as it was: a player would see
    /// a crate jump back (@engine-architect, @chunks-reviewer).
    fn note_jumps(&mut self, a: &Arrival, before: &BTreeMap<ObjectId, Pos>) {
        let now = self.lies_of(a);
        let far = |(x, was): (&ObjectId, &Pos)| Some((*x, (*now.get(x)? - *was).length())).filter(|(_, d)| *d > JUMPED);
        for (x, d) in before.iter().filter_map(far) {
            // Each time that frame is stepped again it is the same one.
            self.cells.jumped.entry((a.at, x)).or_insert((d, false));
        }
        while self.cells.jumped.len() > 4_096 {
            self.cells.jumped.pop_first();
        }
    }

    /// What was put more than 10 cm away as a place woke, since the last call: the frame and how far, in metres. For the log.
    pub(super) fn jumped(&mut self) -> Vec<(Frame, ObjectId, f64)> {
        let new = self.cells.jumped.iter_mut().filter(|(_, (_, said))| !*said);
        new.map(|((f, x), (d, said))| {
            *said = true;
            (*f, *x, *d)
        })
        .collect()
    }

    /// Puts `a` into the running world, which stands at its frame. What is here already and no guess stays as it is: it is the
    /// same. Only what is told takes its place. Gives how many pairs had to be marked, since they should have met before.
    ///
    /// This is for a world that begins, and for what a time apart came to: this machine's player's own body goes by it too. While the game goes on, that stays ([`Self::own_stays`]).
    pub(super) fn put_arrival(&mut self, a: &Arrival) -> Result<u64, PhysicsError> {
        self.put_arrival_beside(a, &BTreeSet::new(), BTreeSet::new())
    }

    /// [`Self::put_arrival`]. `woke` came with other places that woke at this frame. A group that lies in several of them is in one of
    /// these alone, and right: the others leave it as it is. `own` stays whatever `a` says of it.
    pub(super) fn put_arrival_beside(
        &mut self,
        a: &Arrival,
        woke: &BTreeSet<ObjectId>,
        own: BTreeSet<ObjectId>,
    ) -> Result<u64, PhysicsError> {
        let newer = self.is_newer_here(a);
        let without;
        let a = match newer.is_empty() {
            true => a,
            false => {
                without = self.without_these(a, &newer)?;
                &without
            }
        };
        // What was let go of before is wanted from here on. Also where this is stepped again: an earlier step may have let it go once more
        // since it came.
        self.cells.unwanted_things.retain(|x, _| !a.ids.contains(x));
        let mut stays = self.knows_better(a);
        for (x, is_better) in self.twice_since_anew(a) {
            if is_better {
                stays.insert(x)
            } else {
                stays.remove(&x)
            };
        }
        stays.extend(own);
        // Also what is here just so already: now somebody has said it.
        if let Some(w) = self.world.part_world_mut() {
            w.have_come(&a.ids);
        }
        self.telling.just_came.extend(&a.ids);
        let known;
        let (a, for_certain) = match self.as_known_here(a)? {
            KnownHere::Nothing => return Ok(0),
            KnownHere::Told(b, sure) => {
                known = b;
                (&*known, sure)
            }
            KnownHere::AsIs => (a, false),
        };
        let rest;
        let a = match self.without_those(a, &stays)? {
            // The minute of a place is made once: nobody could be asked for another. It comes whole, the same for everybody.
            KnownHere::Nothing if a.woke => {
                stays.clear();
                a
            }
            KnownHere::Nothing => {
                self.cell_counts.left_out += 1;
                return Ok(0);
            }
            KnownHere::Told(b, _) => {
                rest = b;
                &*rest
            }
            KnownHere::AsIs => a,
        };
        // What stood here until now is what came, stepped on: it goes, right as it was.
        let stood = |w: &World| a.cells.iter().any(|(c, _)| w.cell_stands(c).is_some());
        let stood = self.world.part_world().is_some_and(stood);
        let before = self.world.part_world().filter(|_| a.woke && stood && self.diary.is_some()).cloned();
        // A guess that lies in one of the cells and isn't among what came was never there. But if somebody began the place without its real state
        // only after the guess had come there, whoever gives it couldn't know: it stays one, whatever made it a guess and however often the
        // place comes, until they have been told of it ([`super::telling`]) and it comes along (@engine-architect, @chunks-reviewer).
        let (mut waits, begins) = self.world.part_world().map(|w| waiting(w, a, woke)).unwrap_or_default();
        waits.extend(stays.iter().copied());
        // Whoever gives a place may still have time standing there. Not where somebody is by now: as of this step, for it may turn out later that they had left before, and then the mark is right.
        // A place that is waking stays on its way until it is woken anew.
        let (awake, waking) = self.world.part_world().map(|w| standing(w, a)).unwrap_or_default();
        if let Some((me, who)) = self.cells.arrivals.me().zip(a.tellers.first()).filter(|_| !awake.is_empty()) {
            let now = self.world.part_world().map(|w| w.presences()).unwrap_or_default();
            let runs = awake.values().filter_map(|c| self.runs_since(&now, &me, (*who, a.at), *c, a.at));
            self.cells.arrivals.far().note_stood(runs);
        }
        self.cells.wakes_swapped |= !waking.is_empty();
        let of_older = |w: &World| a.older.iter().flat_map(|o| o.keys()).any(|c| w.here().has(c));
        let mut hung = None;
        if a.replaces || stood || self.world.part_world().is_some_and(of_older) {
            let was = self.world.part_world().cloned();
            let loose = self.clear_for(a, woke, (&waits, &begins), a.replaces || stood)?;
            hung = was.filter(|_| !loose.is_empty()).map(|was| (was, loose));
        }
        let world = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let open = |x: &ObjectId| world.open().things.contains_key(x);
        let exists = |x: ObjectId| world.store().exists(x);
        // Told for an edit, as it was before it or as it came of it. A copy here goes for that, also if nothing moves it.
        let by_edit = a.named.is_some_and(|what| !a.ids.contains(&what));
        let is_copy = |x: &ObjectId| by_edit && world.is_old_thing(*x) && !world.same_object(&a.world, *x);
        // What had to stay above others when its cell was cleared may be another now.
        let wrong = |x: &ObjectId| a.replaces && !world.same_object(&a.world, *x);
        let mut ids: BTreeSet<ObjectId> =
            a.ids.iter().copied().filter(|x| !exists(*x) || open(x) || wrong(x) || is_copy(x)).collect();
        // Something fixed that was a guess and comes just as it is here: it is right, and stays where it is. Taken out and put back it would have met all that stands on it only now, and
        // that would be a guess from then on. Its body has to be the same too, not only what is said of it: a house that is here without its walls keeps the old one when somebody changes it. Whether it takes the place of anything doesn't matter: a place that was on its way comes as one that wasn't here.
        let is_right = |x: &ObjectId| {
            let sure = open(x) && !a.world.open().things.contains_key(x);
            sure && world.same_but_digest(&a.world, *x) && self.physics.has_static_of(&a.image, *x)
        };
        let right: BTreeSet<ObjectId> = match a.named.is_none() {
            true => ids.iter().copied().filter(is_right).collect(),
            false => BTreeSet::new(),
        };
        let places = world.places();
        let came: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let guessed =
            world.open().things.keys().copied().filter(|x| exists(*x) && !a.ids.contains(x) && !waits.contains(x));
        ids.extend(guessed.filter(|&x| places.cell(x).is_some_and(|c| covers(&came, &c))));
        // Nor was a mark that is no longer in the cell, or not yet.
        let gone = world.gone_in(&a.cells.iter().map(|(c, known)| (*c, known.within)).collect::<Vec<_>>());
        ids.extend(gone.into_iter().filter(|x| !woke.contains(x) && !newer.contains(x)));
        let mut below = world.below_gone(&a.world, &ids);
        below.retain(|x, _| !ids.contains(x) && !stays.contains(x) && !woke.contains(x));
        ids.extend(below.keys());
        ids.extend(self.world.part_world_mut().expect("a part").arrivals_from(&a.world));

        // What is told goes in as it was told, also what of it is here already: this machine lacked something that it met. All that moves,
        // that is, rows and bodies. If those who told it don't know yet of something that was done to it, they tell it otherwise once they
        // do. In the small world that works out a return, what is here is newer than what comes: there the physics refuses it.
        let moves = |x: &ObjectId| !a.image.has_static(*x) || self.physics.has_body(*x) && !self.physics.is_static(*x);
        if a.named.is_some() {
            let all = a.world.with_all_below(a.image.objects().filter(moves));
            ids.extend(all.intersection(&a.ids));
        }
        ids.retain(|x| !awake.contains_key(x) && !right.contains(x));
        // What would hang on itself with only this going in stays as it is, and is a guess until all of it comes.
        let rings = self.world.part_world().expect("a part").rings_with(&a.world, &ids);
        ids.retain(|x| !rings.contains_key(x));
        rings.keys().for_each(|x| _ = self.telling.just_came.remove(x));
        // Whole groups come and go. A guess passes on by touch alone, but a group is all that is near each other: what lies beside a guess
        // without a touch is right here, and it has to go and come with it, as the same that it was. Its rows stay, and so it is no guess.
        let whole = if a.woke { BTreeSet::new() } else { self.beside_those(a, &ids)? };
        let bodies: Vec<ObjectId> = a.image.objects().filter(|x| ids.contains(x) || whole.contains(x)).collect();
        let (part, _) = a.image.only(&bodies)?;
        // What is fixed and stays comes along if one of them stands on it, and may be another there (@chunks-reviewer).
        let part = match stays.iter().any(|x| part.has_static(*x)) {
            true => part.without_fixed(stays.iter().copied().filter(|x| self.physics.has_body(*x))),
            false => part,
        };
        let bound: Vec<ObjectId> = ids.union(&whole).copied().filter(|&x| self.physics.has_body(x)).collect();
        let mut left = Vec::new();
        if !bound.is_empty() {
            match self.physics.take_out(&bound) {
                // What waits lies against something that goes: that goes by itself, and the rest stays where it is.
                Err(PhysicsError::ReachNotClosed(_)) if !waits.is_empty() => {
                    bound.iter().try_for_each(|&x| self.physics.remove_body(x))?;
                }
                // Something fixed that is a guess, with things on it that aren't among what came: they are guesses too, and fall
                // onto the real one.
                Err(PhysicsError::ReachNotClosed(_)) => {
                    let (fixed, moving): (Vec<_>, Vec<_>) = bound.iter().partition(|&&x| self.physics.is_static(x));
                    // Or what is told touches something here that it doesn't touch there. That one stays as it is, and is a guess.
                    if a.named.is_some() && !moving.is_empty() {
                        let group = self.physics.group_of(&moving, false)?.0;
                        left.extend(group.into_iter().filter(|x| !ids.contains(x)));
                    }
                    match self.physics.take_out(&moving) {
                        // It is near something that stays, and that whoever gives this place doesn't have near it.
                        Err(PhysicsError::ReachNotClosed(_)) => {
                            moving.into_iter().try_for_each(|x| self.physics.remove_body(x))?;
                        }
                        done => done?,
                    }
                    fixed.into_iter().try_for_each(|x| self.physics.remove_body(x))?;
                }
                done => done?,
            }
        }
        let put = self.physics.put_in(&part)?;
        if a.named.is_some() && self.telling.on() {
            self.telling.just_told.extend(&ids);
        }

        let w = self.world.part_world_mut().expect("a part");
        let went_in = if a.own.is_some() { w.put_in_woken(&a.world, &ids) } else { w.put_in(&a.world, &ids) };
        went_in.map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.went_along(&below, &a.world);
        // An older copy only stands in, and somebody moved a group since that one of its things hangs in: that is where its row says now, not where its body was then.
        let at = |w: &World, x: &ObjectId| w.store().world_transform(*x);
        let its = ids.iter().filter(|_| a.stands).chain(rings.keys());
        let its = its.filter(|x| part.holds(**x) && w.store().exists(**x));
        let along: Vec<ObjectId> = its.copied().filter(|x| at(w, x) != at(&a.world, x)).collect();
        let how = |x: &ObjectId| if part.has_static(*x) { Change::Rebuilt } else { Change::Teleported };
        let along: Vec<(ObjectId, Change)> = along.iter().map(|x| (*x, how(x))).collect();
        // Something that was gone from its place is found again by whatever says where it is, not by an answer alone (@chunks-reviewer).
        // Not what is fixed and stays here as it was.
        let found: Vec<ObjectId> =
            a.ids.iter().copied().filter(|x| w.is_astray(*x) && w.same_object(&a.world, *x)).collect();
        w.are_found(&found, a.at);
        if by_edit && w.holds_all().is_some() {
            let guess = |x: &ObjectId| a.world.open().things.contains_key(x);
            let exact: Vec<ObjectId> = a.ids.iter().copied().filter(|x| !guess(x) && !rings.contains_key(x)).collect();
            // All of them told the same.
            if let Some(&who) = a.tellers.first() {
                w.rows_are_as_of(exact.iter().copied(), who, a.at, &a.world);
            }
            w.are_exact(exact, a.at);
        }
        let mut here = w.here().clone();
        // The largest cells are here in any world, so the map doesn't name them.
        let small = |c: &CellKey| here.all_from().is_none_or(|from| c.level < from);
        let cells: Vec<_> = a.cells.iter().filter(|(c, _)| small(c)).collect();
        let on_its_way = Known { state: CellState::Coming, within: false };
        let known = |(c, known): &(CellKey, Known)| (*c, if waking.contains(c) { on_its_way } else { *known });
        cells.into_iter().map(known).for_each(|(c, known)| here.set(c, known));
        w.set_here(here);
        // The place begins here without a minute, for nobody is there: what waited in it stands on, and nobody knows better of it. Unless
        // something it lies against is a guess for another reason.
        let open = w.open();
        let sure = |x: &ObjectId| !open.things.contains_key(x) || open.away.contains(x);
        let begins: BTreeSet<ObjectId> =
            begins.into_iter().filter(|&x| sure(&x) && self.physics.island_of(x).iter().all(sure)).collect();
        w.these_are_sure(&begins);
        // What hangs below a group that was taken out is where it was if the group came back as it was: then it is no guess because of that.
        // In a place that only this player has nobody else could ever say so, and nothing would settle any more (@engine-architect).
        if let Some((was, loose)) = hung {
            let (before, now) = (was.places(), w.places());
            let at = |p: &Places, x: ObjectId| p.thing(p.home(x)?.thing?)?.at;
            let stays = |x: &ObjectId| {
                let same = !ids.contains(x) && w.store().exists(*x) && w.same_object(&was, *x);
                same && at(&now, *x) == at(&before, *x)
            };
            let certain: Vec<ObjectId> = loose.into_iter().filter(stays).collect();
            w.are_certain(certain);
        }
        w.are_certain(right);
        w.close_cells(&came);
        rings.iter().for_each(|(x, since)| w.mark_open(w.with_all_below([*x]), (*since).min(a.at)));
        w.follow_open();
        if !along.is_empty() {
            self.faults += u64::from(self.reconcile(a.at, &along).faults);
        }
        if !a.woke {
            self.stand_as_came(&ids.union(&begins).copied().collect())?;
        }
        if a.guess {
            // What is fixed goes by its place alone: marked by itself it would make a guess of all that stands on it, wherever that goes later.
            let moves = |x: &ObjectId| !stays.contains(x) && !a.image.has_static(*x);
            let theirs: Vec<ObjectId> = a.ids.iter().copied().filter(moves).collect();
            let w = self.world.part_world_mut().expect("a part");
            w.open_cells(a.cells.iter().map(|(c, _)| *c).collect(), a.at);
            w.mark_open(w.with_all_below(theirs), a.at);
            w.follow_open();
        }
        let w = self.world.part_world_mut().expect("a part");
        // What stayed here for what was done to it may lie in something that came. Nobody else could ever say how the two met: they do so now.
        // The same where an older copy only stands in.
        let stayed = |x: &ObjectId| newer.contains(x) || a.stands && begins.contains(x);
        let (meet, missed): (Vec<_>, Vec<_>) = put.missed.iter().copied().partition(|(x, y)| stayed(x) || stayed(y));
        self.physics.look_anew(meet.into_iter().flat_map(|(x, y)| [x, y]).collect::<BTreeSet<_>>())?;
        let missed: BTreeSet<ObjectId> = missed.into_iter().flat_map(|(x, y)| [x, y]).collect();
        if a.woke {
            // They couldn't have met before. Now they do, and are pushed apart.
            self.physics.look_anew(missed)?;
            if let Some(before) = before {
                self.note_woken(a, &before);
            }
            return Ok(0);
        }
        if for_certain {
            // Nobody else can know how they met: they do so now.
            self.physics.look_anew(missed.into_iter().chain(left))?;
            return Ok(0);
        }
        // A copy that stays needs no mark: whoever reads it knows that it is one, and nothing would end that guess.
        // But not what was told in this very frame, which isn't in what that goes by yet (@chunks-reviewer).
        let came = &self.telling.just_came;
        let is_copy = |x: &ObjectId| w.holds_all().is_some() && !ids.contains(x) && !came.contains(x) && w.is_copy(*x);
        let marked: Vec<ObjectId> = missed.into_iter().chain(left).filter(|x| !is_copy(x)).collect();
        w.mark_open(w.with_all_below(marked), a.at);
        Ok(put.missed.len() as u64)
    }

    /// (Everybody holds the whole domain; batch 417: somebody walked into a place, asked how it is there, and lost their own body, since whoever answered had never heard of it.)
    /// What stays as it is where an answer takes the place of all there is, by the state at its frame:
    /// - this machine's player's body and hands, what they hold, and what hangs on them, whatever anybody says and whether it is a guess or not;
    /// - and what this machine has worked out without a break until then. If that is a guess it goes by the answer, but only if whoever gives that was there themselves (@light-bounce).
    ///   What they don't have they may only not have been told of yet, so that stays too, and is asked about like any guess.
    ///
    /// An old copy is none of it: if the answer doesn't have it, it is gone.
    ///
    /// Where an older copy only stands in, what it has left out stays: all that is on whoever is about, by the same rule ([`those_about`](super::stood::those_about)). Whoever walks through is present in no small place, so nobody
    /// seemed to be there, and the copy took their body away at everybody else's, for good (`1341p2`; @chunks-reviewer, @world-chunks). Whoever has left by its frame isn't about, and their body goes.
    ///
    /// Where a place wakes, also one that somebody who left has handed over, all players' bodies and hands stay, not only this one's: whoever is there works out its minute by themselves, and
    /// all have to come to the same. Nothing else goes by this: what a return comes to is to take the place of everything, bodies too.
    fn knows_better(&self, a: &Arrival) -> BTreeSet<ObjectId> {
        if let Some(w) = self.world.part_world().filter(|_| a.stands) {
            return super::stood::those_about(w, self.cells.arrivals.me());
        }
        let world = self.world.part_world().filter(|w| (a.replaces || a.woke) && w.holds_all().is_some());
        if let Some(w) = world.filter(|_| a.woke) {
            return w.on_players();
        }
        let Some((w, (me, giver))) = world.zip(self.cells.arrivals.me().zip(a.tellers.first())) else {
            return BTreeSet::new();
        };
        let of: Vec<(CellKey, bool)> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let theirs = a.world.places();
        let was_there =
            |x: &ObjectId| a.ids.contains(x) && theirs.cell(*x).is_some_and(|c| self.was_there(w, giver, &c, a.at));
        let is_guess = |x: &ObjectId| w.open().things.contains_key(x);
        let mut stays = w.things_in(&of);
        stays.extend(a.ids.iter().copied().filter(|x| w.store().exists(*x)));
        stays.retain(|x| w.has_worked_out(*x, a.at) && !(is_guess(x) && was_there(x)));
        stays.extend(w.on_player(me));
        stays
    }

    /// (Case 28, batch 443: six seconds into a walk a player was set back to where it had begun, for good.) This machine's player's own body and hands, and what they hold, where something comes in
    /// while the game goes on: a word, a place that was fetched, one that wakes. They stay, since only this machine has all that its player did, and whoever gives a place may have them as they
    /// were long ago. Only what comes of a time apart takes the place of these too, and that doesn't come this way ([`Self::put_arrival`]).
    ///
    /// **A word counts for a body that is a guess here if whoever says it knows better** (@chunks-reviewer, @engine-architect): this body ran into a crate that is only an old copy here, and nobody
    /// but them can say what came of it. For that it has to be certain there, they have to have all of these actions by its frame, and to have been there themselves since before it was a guess:
    /// they are sent the actions of somebody far away too, and don't step that body.
    fn own_stays(&self, a: &Arrival) -> BTreeSet<ObjectId> {
        let world = self.world.part_world().filter(|w| w.holds_all().is_some());
        let Some((w, me)) = world.zip(self.cells.arrivals.me()) else { return BTreeSet::new() };
        if a.named.is_none() {
            return w.on_player(me);
        }
        let mine: BTreeSet<ObjectId> = w.body_and_hands(me).into_iter().filter(|x| a.ids.contains(x)).collect();
        let Some(from) = mine.iter().filter_map(|x| w.open().things.get(x)).min().copied() else { return mine };
        let (places, there) = (w.places(), w.presences());
        let at: BTreeSet<CellKey> = mine.iter().filter_map(|x| places.cell(*x)).collect();
        let was_there = |who: &MemberKey| at.iter().all(|c| there.present(who, c).is_some_and(|since| since <= from));
        let is_certain = !mine.iter().any(|x| a.world.open().things.contains_key(x));
        match is_certain && w.has_same_inputs(&a.world, me) && a.tellers.iter().any(was_there) {
            true => BTreeSet::new(),
            false => mine,
        }
    }

    /// `a` is in, and has the place where this machine's player is. If their own body was a guess, it is none any more, unless something else that it touches still is, or it leans on a copy
    /// elsewhere: nobody else has it for real, so nobody would ever end that (@chunks-reviewer). But if somebody has been there since before it was one, they know better, and tell.
    fn own_is_known(&mut self, a: &Arrival) {
        let world = self.world.part_world().filter(|w| w.holds_all().is_some() && !a.cells.is_empty() && !a.guess);
        let Some((w, me)) = world.zip(self.cells.arrivals.me()) else { return };
        let open = &w.open().things;
        let mine = w.on_player(me);
        let Some(from) = mine.iter().filter_map(|x| open.get(x)).min().copied() else { return };
        let came: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let Some(at) = w.body_of(me).and_then(|x| w.places().cell(x)).filter(|c| covers(&came, c)) else { return };
        let knows_better = w.presences().in_cell(&at).any(|(m, since)| m != me && since <= from);
        let sure = |x: &ObjectId| mine.contains(x) || !open.contains_key(x);
        let alone = |x: &ObjectId| !self.physics.has_body(*x) || self.physics.island_of(*x).iter().all(sure);
        if knows_better || !mine.iter().all(|x| w.leans(*x).is_none() && alone(x)) {
            return;
        }
        let w = self.world.part_world_mut().expect("a part");
        w.are_certain(mine);
        w.follow_open();
    }

    /// (Case 45 on `ca59c5617`, @harness-eng, @engine-architect) What `a` brings and is another by now in this small world ([`Self::gone_stays`]), or isn't there any more: what went here, or never came to be, also if only its mark lies
    /// there by now, and what is here for certain and otherwise. Somebody deleted a box, its place began only after that, with the state of somebody who had never heard of it, and the box was back for everybody.
    /// It costs what `a` brings.
    ///
    /// The minute of a place that wakes was made of what is here, so what moved in it is as `a` has it (@chunks-reviewer): only what went counts there.
    pub(super) fn is_newer_here(&self, a: &Arrival) -> BTreeSet<ObjectId> {
        let Some(w) = self.world.part_world().filter(|_| self.gone_stays && !a.cells.is_empty()) else {
            return BTreeSet::new();
        };
        let of: Vec<(CellKey, bool)> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let is_newer = |x: &ObjectId| match w.find(*x) {
            Found::Gone { .. } | Found::Never => true,
            Found::Here => {
                let sure = !w.open().things.contains_key(x) || w.open().away.contains(x);
                !a.woke && sure && !w.same_but_digest(&a.world, *x)
            }
            Found::NotHere => false,
        };
        let all = a.ids.iter().copied().chain(w.gone_in(&of));
        all.filter(|x| a.world.store().exists(*x) && is_newer(x)).collect()
    }

    /// `a` without `these`: what lay against them there goes on without them, as when something goes in a step.
    pub(super) fn without_these(&self, a: &Arrival, these: &BTreeSet<ObjectId>) -> Result<Arrival, PhysicsError> {
        let mut b = a.clone();
        b.ids.retain(|x| !these.contains(x));
        let bodies: Vec<ObjectId> = these.iter().copied().filter(|x| a.image.holds(*x)).collect();
        if !bodies.is_empty() {
            let image = self.physics.without_joined(&a.image, &bodies)?;
            b.image = image.ok_or(PhysicsError::InvalidValue("a state that isn't kept by groups"))?;
        }
        Ok(b)
    }

    /// `a` without what `stays` here and is another there. `Nothing` if one of those is held to something in it that would have to come: then the place is asked for again.
    fn without_those(&self, a: &Arrival, stays: &BTreeSet<ObjectId>) -> Result<KnownHere, PhysicsError> {
        let Some(w) = self.world.part_world().filter(|_| !stays.is_empty()) else { return Ok(KnownHere::AsIs) };
        let other = |x: &&ObjectId| a.ids.contains(*x) && !w.same_object(&a.world, **x);
        let other: BTreeSet<ObjectId> = stays.iter().filter(other).copied().collect();
        if other.is_empty() {
            return Ok(KnownHere::AsIs);
        }
        let mut b = a.clone();
        b.ids.retain(|x| !other.contains(x));
        let moving: Vec<ObjectId> =
            other.into_iter().filter(|x| a.image.holds(*x) && !a.image.has_static(*x)).collect();
        if !moving.is_empty() {
            let Some(image) = self.physics.without(&a.image, &moving)? else { return Ok(KnownHere::Nothing) };
            b.image = image;
        }
        Ok(KnownHere::Told(Box::new(b), false))
    }

    /// (@engine-architect, @world-chunks) What is told as a guess, and is one for whoever tells it only because they lack the place where it came
    /// to ([`Open::away`]). If that place is here, and right, nobody knows better how it got there: it is no guess here, and from here on this
    /// machine tells how it goes on. What of it lies in a place where whoever tells it is present themselves they know as well.
    ///
    /// What of it is here for certain, or is known to have gone, stays so (@diverge-eng): the rest comes in without it, since nobody else would ever tell
    /// of that. Where the rest is a guess here too, nothing comes in beside what is certain.
    fn as_known_here(&self, a: &Arrival) -> Result<KnownHere, PhysicsError> {
        let open = a.world.open();
        // The result of an edit goes in whatever is here.
        let is_told = a.cells.is_empty() && a.named.is_some_and(|x| a.ids.contains(&x));
        if !is_told || open.away.is_empty() || open.away.len() != open.things.len() {
            return Ok(KnownHere::AsIs);
        }
        let Some(w) = self.world.part_world() else { return Ok(KnownHere::AsIs) };
        let (me, now) = (self.cells.arrivals.me(), w.presences());
        let is_right = |c: &CellKey| w.here().has(c) && me.is_some_and(|me| w.is_sure_of(&me, c));
        let is_certain = |x: ObjectId| w.store().exists(x) && !w.open().things.contains_key(&x);
        let went = |x: ObjectId| {
            let from = w.went_from(x).filter(|_| !w.store().exists(x));
            from.is_some_and(|c| is_right(&c) && !w.open().cells.contains_key(&c))
        };
        let moving: Vec<ObjectId> = a.image.objects().filter(|x| !a.image.has_static(*x)).collect();
        let known: Vec<ObjectId> = moving.iter().copied().filter(|&x| is_certain(x) || went(x)).collect();
        let tops: BTreeSet<ObjectId> = known.iter().map(|&x| a.world.unit_of(x)).collect();
        let (stays, rest): (Vec<ObjectId>, Vec<ObjectId>) =
            moving.into_iter().partition(|&x| tops.contains(&a.world.unit_of(x)));
        if rest.is_empty() {
            return Ok(KnownHere::Nothing);
        }
        let mut ids = a.ids.clone();
        if !stays.is_empty() {
            // What hangs above both comes along.
            let mut out = a.world.units(stays.iter().copied());
            a.world.units(rest.iter().copied()).iter().for_each(|x| _ = out.remove(x));
            ids.retain(|x| !out.contains(x));
        }
        let places = a.world.places();
        let is_known = |c: CellKey| is_right(&c) || a.tellers.iter().any(|t| now.has(t, &c));
        let sure = open.away.iter().filter(|x| ids.contains(x)).all(|x| places.cell(*x).is_some_and(is_known));
        let beside = stays.iter().any(|&x| is_certain(x));
        if !sure && beside {
            return Ok(KnownHere::Nothing);
        }
        // What it hangs below was deleted here: whoever guesses that is told so.
        if ids.iter().any(|&x| went(x)) {
            return Ok(if beside { KnownHere::Nothing } else { KnownHere::AsIs });
        }
        if !sure && stays.is_empty() {
            return Ok(KnownHere::AsIs);
        }
        let mut b = Arrival { ids, ..a.clone() };
        if !stays.is_empty() {
            // One that is held to what stays can't come without it.
            let Some(image) = self.physics.without(&a.image, &stays)? else { return Ok(KnownHere::Nothing) };
            b.image = image;
        }
        if sure {
            b.world.away_is_sure();
        }
        Ok(KnownHere::Told(Box::new(b), sure))
    }

    /// What is here for certain and has a contact with one of `ids`, here or in `a`, and whatever has one with that, as far as `a` has it: with
    /// `ids` it makes whole groups of `a`. It costs those groups.
    fn beside_those(&self, a: &Arrival, ids: &BTreeSet<ObjectId>) -> Result<BTreeSet<ObjectId>, PhysicsError> {
        let mut out = BTreeSet::new();
        loop {
            let all: Vec<ObjectId> = ids.union(&out).copied().collect();
            let theirs: Vec<ObjectId> = all.iter().copied().filter(|x| a.image.holds(*x)).collect();
            let theirs = a.image.only(&theirs)?.1;
            let moves = |x: &ObjectId| self.physics.has_body(*x) && !self.physics.is_static(*x);
            let ours: Vec<ObjectId> = all.into_iter().filter(moves).collect();
            let ours = if ours.is_empty() { ours } else { self.physics.group_of(&ours, false)?.0 };
            let before = out.len();
            let near = theirs.into_iter().chain(ours).filter(|x| moves(x) && a.ids.contains(x) && !ids.contains(x));
            out.extend(near);
            if out.len() == before {
                return Ok(out);
            }
        }
    }

    /// Makes room for `a`, which replaces what is in its cells: all of that goes with its units, and whatever of `a` lies elsewhere
    /// here. What is left of a group that some of it was in stays as it is, and is open. So does what `waits` there ([`waiting`]), and those that
    /// are no guess any more (`begins`) aren't made one. Not `all`: only those of its cells that were in use from an older copy
    /// ([`Arrival::older`]). Gives what is a guess from here on only because it hangs below something that went.
    fn clear_for(
        &mut self,
        a: &Arrival,
        woke: &BTreeSet<ObjectId>,
        (waits, begins): (&BTreeSet<ObjectId>, &BTreeSet<ObjectId>),
        all: bool,
    ) -> Result<Vec<ObjectId>, PhysicsError> {
        let w = self.world.part_world_mut().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let of: Vec<_> = match &a.older {
            Some(older) if !all => older.keys().filter(|c| w.here().has(c)).map(|c| (*c, false)).collect(),
            _ => a.cells.iter().map(|&(c, known)| (c, known.within)).collect(),
        };
        let mut named = w.things_in(&of);
        named.extend(w.gone_in(&of));
        let (theirs, its) = (a.world.places(), of.iter().copied().collect::<BTreeMap<CellKey, bool>>());
        let comes = |x: &ObjectId| all || theirs.cell(*x).is_some_and(|c| covers(&its, &c));
        named.extend(a.ids.iter().copied().filter(|x| w.store().exists(*x) && comes(x)));
        named.retain(|x| !woke.contains(x) && !waits.contains(x));
        // The ground that is as it was stays, or all that stands on it elsewhere would have to be made anew. So does what has no body, such as
        // the group that something here hangs in: taken out, it would make all else in it a guess, wherever that is (@shader-reviewer).
        let fixed = |x: ObjectId| match self.physics.has_body(x) {
            true => self.physics.is_static(x),
            false => w.store().exists(x) && !a.image.holds(x),
        };
        named.retain(|&x| !(fixed(x) && w.same_object(&a.world, x)));
        // A unit's things may lie in other cells, which then lack them.
        let places = w.places();
        let tops: BTreeSet<ObjectId> = named.iter().map(|&x| w.unit_of(x)).collect();
        let above = |x: &ObjectId| !tops.contains(&w.unit_of(*x));
        let units: BTreeSet<ObjectId> = w.units(tops.iter().copied()).into_iter().filter(|x| !above(x)).collect();
        // What hangs below them and comes by itself stays, and where it is goes by theirs.
        let loose: Vec<ObjectId> = w.with_all_below(tops).into_iter().filter(|x| !units.contains(x)).collect();
        let of_a = a.world.places();
        let lacks = units.iter().filter(|&&x| of_a.cell(x) != places.cell(x)).filter_map(|&x| places.cell(x));
        let came: BTreeMap<CellKey, bool> = a.cells.iter().map(|&(c, known)| (c, known.within)).collect();
        let lacks = lacks.filter(|c| !covers(&came, c)).map(|c| (c, a.at)).collect();
        let bodies: Vec<ObjectId> = units.iter().copied().filter(|&x| self.physics.has_body(x)).collect();
        let (moving, _) = self.physics.group_of(&bodies, false)?;
        let left: Vec<ObjectId> = moving.into_iter().filter(|x| !units.contains(x) && !begins.contains(x)).collect();
        // One by one: a group that isn't whole can't be taken out.
        bodies.iter().try_for_each(|&x| self.physics.remove_body(x))?;
        w.unload(named).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.open_too(&Open { cells: lacks, ..Open::default() });
        let leans = w.with_all_below(left);
        let mut hang = w.with_all_below(loose);
        hang.retain(|x| !leans.contains(x) && !w.open().things.contains_key(x));
        w.mark_open(leans.into_iter().chain(hang.iter().copied()), a.at);
        Ok(hang.into_iter().collect())
    }

    /// Brings the physics in line with what an entry or the scripts changed in the step of `f` ([`bodies::reconcile`]). A body whose
    /// other parts aren't here ([`World::is_alone`]) is never built from the rows: they lack the walls that it has. It stays as it
    /// came, or there is none, and it is a guess from here on, with whatever is where it may reach.
    pub(super) fn reconcile(&mut self, f: Frame, changed: &[(ObjectId, Change)]) -> bodies::Reconciled {
        let built = |c: &Change| matches!(c, Change::Created | Change::Rebuilt | Change::Teleported);
        let alone: BTreeSet<ObjectId> = match self.world.part_world().filter(|w| !w.alone().is_empty()) {
            Some(w) => changed.iter().filter(|(x, c)| built(c) && w.is_alone(*x)).map(|(x, _)| *x).collect(),
            None => BTreeSet::new(),
        };
        if alone.is_empty() {
            return bodies::reconcile(&self.world, &mut self.physics, self.origin, changed);
        }
        // Now, while they still touch it.
        self.guess_around(f, &alone);
        let rest: Vec<_> = changed.iter().copied().filter(|(x, _)| !alone.contains(x)).collect();
        bodies::reconcile(&self.world, &mut self.physics, self.origin, &rest)
    }

    /// The bodies `alone`, which are here without their other parts, are guesses from `f` on, and so is whatever touches one or is
    /// where it may reach.
    pub(super) fn guess_around(&mut self, f: Frame, alone: &BTreeSet<ObjectId>) {
        let Some(world) = self.world.part_world().filter(|_| !alone.is_empty()) else { return };
        let places = world.places();
        let kept: Vec<ObjectId> = alone.iter().copied().collect();
        let mut near = self.physics.joined_to(&kept, &Default::default());
        let things: BTreeSet<ObjectId> = kept.iter().filter_map(|&x| places.home(x)?.thing).collect();
        for thing in things.into_iter().filter_map(|t| places.thing(t)) {
            let Some(at) = &thing.at else { continue };
            let reach = match cell_size(thing.cell.level).filter(|_| thing.cell.level < MAX_LEVEL) {
                Some(size) => (size / CELLS_PER_SIZE) as f32,
                None => f32::MAX,
            };
            let at = (at.pos - self.origin).0.map(|v| v as f32);
            let bounds = Bounds { lower: at.map(|v| v - reach), upper: at.map(|v| v + reach) };
            near.extend(self.physics.reaching(&bounds));
        }
        near.retain(|x| !alone.contains(x));
        let w = self.world.part_world_mut().expect("a part");
        w.mark_open(w.with_all_below(near).into_iter().chain(kept), f);
    }

    /// Whether every place from `lo` to `hi` is here, or somebody says that they tell what comes from there, whatever it is. But for small
    /// places in nobody's ring ([`Presences::counts_to`](pe_seams::presence::Presences::counts_to)).
    pub(super) fn has_place(&self, world: &World, f: Frame, lo: Pos, hi: Pos) -> bool {
        let me = *self.cells.arrivals.2.read().unwrap_or_else(|e| e.into_inner());
        let all = world.presences();
        let counts = |c: &CellKey| me.map_or_else(|| all.counts(c), |me| all.counts_to(&me, c));
        world.here().around_but(lo, hi, &counts, &|_| false).is_here() || self.cells.arrivals.told(f, lo, hi)
    }

    /// After the physics step of frame `f` and before its poses are written: marks what looked into a place that isn't here,
    /// and all that this or anything open before may have acted on.
    pub(super) fn mark_looks(&mut self, f: Frame) {
        if self.world.part_world().is_none() && self.diary.is_none() {
            return;
        }
        let looked = self.physics.take_looked();
        self.note_looks(&looked);
        let Some(world) = self.world.part_world() else { return };
        let origin = self.origin;
        let at = |c: [f32; 3]| origin.checked_add(Offset(c.map(f64::from))).ok();
        // Whoever is in range of a place where this machine's player isn't tells it what comes near from there. Where nobody
        // is, or its player as well, it has to have the place itself.
        let me = *self.cells.arrivals.2.read().unwrap_or_else(|e| e.into_inner());
        let present = me.map(|me| (me, world.presences()));
        let others = |c: &CellKey| {
            present.as_ref().is_some_and(|(me, p)| p.present(me, c).is_none() && p.in_cell(c).next().is_some())
        };
        // Without the small ones in nobody's ring. Nobody gives those, and whoever comes to new ground, or sets out and takes part in less, would stay a
        // guess for good.
        let all = world.presences();
        let counts = |c: &CellKey| me.map_or_else(|| all.counts(c), |me| all.counts_to(&me, c));
        // Where the whole domain is here nothing is missing. What is on its way is old until it has come, and whatever looks into it leans on it: a guess for a missing
        // place would never end there.
        let whole = world.holds_all().is_some();
        let comes = |l: &Look| match at(l.bounds.lower).zip(at(l.bounds.upper)) {
            Some((lo, hi)) if whole && l.opens => world.here().coming_around(lo, hi),
            _ => BTreeSet::new(),
        };
        let here = |l: &Look| match (at(l.bounds.lower), at(l.bounds.upper)) {
            _ if whole => true,
            (Some(lo), Some(hi)) => {
                world.here().around_but(lo, hi, &counts, &others).is_here() || self.cells.arrivals.told(f, lo, hi)
            }
            _ => false,
        };
        let is_open = |x: &ObjectId| world.open().things.contains_key(x);
        // An open one goes on looking, until its places are here.
        let missing = |l: &&Look| l.opens && !here(l);
        let boxes = looked.looks.iter().filter(|l| l.opens && is_open(&l.object)).filter(missing);
        let mut out_there: Vec<(Pos, Pos)> =
            boxes.filter_map(|l| at(l.bounds.lower).zip(at(l.bounds.upper))).take(LOOKED_OUT).collect();
        let mut from: Vec<ObjectId> = Vec::new();
        for l in &looked.looks {
            if l.opens && from.last() != Some(&l.object) && !is_open(&l.object) && !here(l) {
                from.push(l.object);
                if out_there.len() < LOOKED_OUT {
                    out_there.extend(at(l.bounds.lower).zip(at(l.bounds.upper)));
                }
            }
        }
        let out = from.len() as u64;
        let open = world.open();
        from.extend(open.away.iter().copied());
        let others_tell = &others;
        let mut others: Vec<ObjectId> = open.things.keys().filter(|x| !open.away.contains(x)).copied().collect();
        // Those that lean on a copy pass that on, each with what it touches.
        let mut leaning: BTreeSet<ObjectId> = world.leaning().collect();
        others.retain(|x| !leaning.contains(x));
        // Held by a hand that isn't here.
        let hand_missing = |c: &ClaimRow| !c.hand.is_none() && !world.store().exists(c.hand);
        others.extend(self.world.claims().iter().filter(|c| hand_missing(c)).map(|c| c.object));
        let joined = |of: &[ObjectId]| match of {
            [] => BTreeSet::new(),
            of => self.physics.joined_to(of, &looked),
        };
        let (all, known_better) = (joined(&from), joined(&others));
        let out_of: Vec<(ObjectId, (Pos, Pos))> = (looked.looks.iter().filter(missing))
            .filter_map(|l| Some((l.object, at(l.bounds.lower).zip(at(l.bounds.upper))?)))
            .collect();
        // What nothing moves is touched without going on, so whoever comes against a copy of such a one is found here; the rest is found as it goes on
        // ([`super::still`]). It is a guess like any other: whoever is there works it out with what really stands there, and says so.
        let mut against: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
        if world.holds_all().is_some() && world.presences().ranges().nth(1).is_some() {
            // Where this machine's player has been since everything was right nothing is a copy, and that is where most of it moves. Where they have just come to
            // it may be one still.
            let (all, right) = (world.presences(), world.everything_right_as_of().min(f));
            let own = me.and_then(|me| all.range(&me).cloned());
            let mine = |l: &Look| {
                let at = at(l.bounds.lower).zip(at(l.bounds.upper));
                own.as_ref().zip(at).is_some_and(|(r, (lo, hi))| r.covers(lo, hi, right))
            };
            for l in looked.looks.iter().filter(|l| l.opens && !mine(l) && !world.is_copy(l.object)) {
                let old = self.physics.fixed_reaching(&l.bounds).into_iter().filter(|x| world.is_old_thing(*x));
                let old: Vec<ObjectId> = old.collect();
                if !old.is_empty() {
                    against.entry(l.object).or_default().extend(old);
                }
            }
        }
        // What looks into a place on its way, each with those places.
        let mut into: BTreeMap<ObjectId, BTreeSet<CellKey>> = BTreeMap::new();
        if whole && !world.here().coming().is_empty() {
            for l in &looked.looks {
                let cells: BTreeSet<CellKey> = comes(l).into_iter().filter(|c| !others_tell(c) && counts(c)).collect();
                if cells.is_empty() {
                    continue;
                }
                into.entry(l.object).or_default().extend(cells);
                // The driver asks for what lies there, as for anything missing.
                if out_there.len() < LOOKED_OUT {
                    out_there.extend(at(l.bounds.lower).zip(at(l.bounds.upper)));
                }
            }
        }
        leaning.extend(against.keys());
        leaning.extend(into.keys());
        let mut lean: Vec<(BTreeSet<ObjectId>, LeansOn)> = Vec::new();
        let mut had: BTreeSet<ObjectId> = BTreeSet::new();
        for x in leaning {
            if had.contains(&x) {
                continue;
            }
            let (all, mut on) = (self.physics.joined_to(&[x], &looked), LeansOn::default());
            for y in &all {
                world.leans(*y).into_iter().for_each(|l| on.join(l));
                against.get(y).into_iter().for_each(|old| on.join(&world.goes_by(old.iter().copied(), f)));
                into.get(y).into_iter().for_each(|c| on.join(&world.goes_by_places(c.clone(), f)));
            }
            had.extend(&all);
            // What touches a copy leans on it. The copy itself needs no mark, as in [`Self::touched_copies`]: it doesn't run, and with a mark it would be a guess that nothing here ends.
            lean.push((all.into_iter().filter(|y| !world.is_copy(*y)).collect(), on));
        }
        self.cells.looked_out = out_there;
        if from.is_empty() && others.is_empty() && lean.is_empty() {
            return;
        }
        let w = self.world.part_world_mut().expect("a part");
        w.want_newest_of(against.into_values().flatten(), f);
        if !into.is_empty() {
            w.want_what_comes(f);
        }
        w.mark_open(w.with_all_below(known_better), f);
        lean.into_iter().for_each(|(all, on)| w.mark_leaning(w.with_all_below(all), f, &on));
        w.mark_away(w.with_all_below(all), f);
        out_of.into_iter().for_each(|(x, reach)| w.reached_out(x, reach));
        self.cell_counts.looked_out += out;
    }

    /// A player who fell into the void goes to where members arrive. If that isn't here, neither is their body from this frame on,
    /// as with anything that goes to a missing cell. The same for whoever fell only as a guess, wherever members arrive. What they held may
    /// have gone along, so it is open. Gives the faults.
    pub(super) fn let_fallen_go(&mut self, fell: &[ObjectId]) -> u64 {
        if fell.is_empty() || self.world.part_world().is_none() {
            return 0;
        }
        let claims = self.world.claims();
        let w = self.world.part_world_mut().expect("a part");
        let going = w.with_all_below(fell.iter().copied());
        let held: Vec<ObjectId> = claims.iter().filter(|c| going.contains(&c.hand)).map(|c| c.object).collect();
        w.mark_open(w.with_all_below(held), self.frame);
        let mut faults = u64::from(w.unload(fell.iter().copied()).is_err());
        for &x in &going {
            if self.physics.has_body(x) {
                faults += u64::from(self.physics.remove_body(x).is_err());
            }
        }
        faults
    }

    /// A frame's end: an open thing opens the cell it has come to.
    pub(super) fn end_part(&mut self) {
        if let Some(w) = self.world.part_world_mut() {
            w.follow_open();
        }
    }

    /// Lets the unwanted cells go, once the live history is at its present.
    pub(super) fn leave_cells(&mut self) {
        let (cells, things) = (&self.cells.unwanted, &self.cells.unwanted_things);
        if cells.is_none() && things.is_empty() || self.frame < self.reached || self.set_from.is_some() {
            return;
        }
        let Some(world) = self.world.part_world() else { return };
        let all = cells.iter().flat_map(Here::entries).map(|(c, k)| (c, k.within));
        // Of a cube that isn't here itself, something smaller in it may be.
        let is_here = |c: &CellKey, within: bool| !world.here().of_cube(c, within).is_empty();
        let going: Vec<(CellKey, bool)> = all.filter(|(c, within)| is_here(c, *within)).collect();
        let things: Vec<ObjectId> = things.keys().copied().filter(|&x| world.store().exists(x)).collect();
        if going.is_empty() && things.is_empty() {
            return;
        }
        let now = self.frame;
        self.cells.unwanted_things.extend(things.iter().map(|x| (*x, now)));
        if let Some(unwanted) = &mut self.cells.unwanted {
            let state = CellState::Whole { since: now };
            going.iter().for_each(|&(c, within)| unwanted.set(c, Known { state, within }));
        }
        if self.take_cells_out(&going, things).is_err() {
            self.faults += 1;
        }
    }

    fn take_cells_out(&mut self, going: &[(CellKey, bool)], things: Vec<ObjectId>) -> Result<(), PhysicsError> {
        let world = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let mut here = world.here().clone();
        going.iter().for_each(|&(c, within)| here.forget(c, within));
        let places = world.places();
        let stays = |x: ObjectId| places.cell(x).is_none_or(|c| here.has(&c));
        // Everything in them, and whole units.
        let mut named = world.things_in(going);
        named.extend(things);
        let mut ids: BTreeSet<ObjectId> = world.units(named).into_iter().filter(|&x| !stays(x)).collect();
        // A group stays whole if one of it does, and a unit with it. Else it goes whole, whatever of it was named. What is only above
        // them has no say in it.
        let (mut asked, mut keep, mut goes) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for x in ids.iter().copied().filter(|&x| self.physics.has_body(x)) {
            if !asked.contains(&x) {
                let (group, _) = self.physics.group_of(&[x], false)?;
                let whole = world.units(group.iter().copied());
                let tops: BTreeSet<ObjectId> = group.iter().map(|&m| world.unit_of(m)).collect();
                if whole.iter().any(|&m| stays(m) && tops.contains(&world.unit_of(m))) {
                    keep.extend(whole)
                } else {
                    goes.extend(whole.into_iter().filter(|&m| !stays(m)))
                }
                asked.extend(group);
            }
        }
        ids.extend(goes);
        ids.retain(|x| !keep.contains(x));
        // So does what something that stays leans on: the physics names that one. And a house stays above a box that does, with its body.
        let go = loop {
            let world = self.world.part_world().expect("a part");
            let go = world.would_go(ids.iter().copied());
            let bound: Vec<ObjectId> = go.iter().copied().filter(|&x| self.physics.has_body(x)).collect();
            match self.physics.take_out(&bound) {
                Ok(()) => break go,
                Err(PhysicsError::ReachNotClosed(x)) => {
                    let (group, statics) = self.physics.group_of(&[x], false)?;
                    let world = self.world.part_world().expect("a part");
                    let keep = world.units(group.into_iter().chain(statics));
                    let before = ids.len();
                    ids.retain(|x| !keep.contains(x));
                    if ids.len() == before {
                        return Err(PhysicsError::ReachNotClosed(x));
                    }
                }
                Err(e) => return Err(e),
            }
        };
        self.finding.hints.let_go(self.world.part_world().expect("a part"), ids.iter().copied());
        // With the marks of what went there.
        let world = self.world.part_world().expect("a part");
        ids.extend(world.gone_in(going).into_iter().filter(|&x| world.went_from(x).is_some_and(|c| !here.has(&c))));
        let w = self.world.part_world_mut().expect("a part");
        w.unload_known(&ids, go).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.set_here(here);
        w.close_cells(&going.iter().copied().collect());
        w.follow_open();
        self.cell_counts.let_go += going.len() as u64;
        Ok(())
    }

    /// The state at the start of `f` of `cells`, for a machine that lacks them: whole groups and units, with what they lean on
    /// and what is above them. `None` without a kept state of that frame by group, or if one of the cells isn't here in it or
    /// partly a guess.
    pub fn cells_at(&self, f: Frame, cells: &[(CellKey, Known)]) -> Option<Arrival>
    where
        W: WorldModel<Saved = World>,
    {
        let world = &self.ring.get(f)?.world;
        let open = &world.open().cells;
        if cells.iter().any(|(c, _)| !world.here().has(c) || open.contains_key(c)) {
            return None;
        }
        let of: Vec<_> = cells.iter().map(|&(c, known)| (c, known.within)).collect();
        let named = world.things_in(&of).into_iter().chain(world.gone_in(&of));
        Some(Arrival { cells: cells.to_vec(), ..self.things_at(f, named)? })
    }

    /// What a house's box is given with stands there for its place alone, so asked for itself it has to come as well.
    fn is_in(a: &Arrival, x: ObjectId) -> bool {
        a.ids.contains(&x) && !a.world.is_alone(x)
    }

    /// [`Self::cells_at`] for a player with this range, who walked there: with what else they need at `f` ([`super::telling`]).
    /// Their range has to be in the world at `f` already, or nobody tells them what comes near right after. `guesses`: what they
    /// have only as a guess at `f`, because these cells were missing. They get those as they are.
    ///
    /// A second machine that is asked the same answers the same, at a frame that is stated (agreement.md 3b): between two of
    /// those the rows of what bodies do may be older on one of them.
    pub fn cells_for(&self, f: Frame, cells: &[(CellKey, Known)], range: &Range, guesses: &[ObjectId]) -> Option<Given>
    where
        W: WorldModel<Saved = World>,
    {
        let mut given = self.cells_at(f, cells)?;
        let mut beside = self.needed_beside(range, &[], f)?;
        let key = self.ring.get(f)?;
        let world = W::saved_world(&key.world)?;
        let actions = super::digest_of(&self.absolute_heads(&key.vector)?);
        beside.extend(guesses.iter().copied().filter(|x| world.store().exists(*x)));
        beside.retain(|x| !Self::is_in(&given, *x));
        let mut along = None;
        if !beside.is_empty() {
            along = Some(state_hash(&self.things_at(f, beside.iter().copied())?.to_bytes()?));
            // What came only as something above others isn't asked for: that would bring all of it.
            let all = given.ids.iter().copied().filter(|x| !given.world.is_alone(*x)).chain(beside);
            given = Arrival { cells: given.cells, ..self.things_at(f, all)? };
        }
        Some(Given { arrival: given, along, actions })
    }

    /// The state at the start of `f` of `named` and all that comes with them, as [`Self::cells_at`] gives it for cells: for
    /// telling somebody of a group that comes near. What of it is a guess is marked in it. `None` without a kept state of that
    /// frame by group.
    pub fn things_at(&self, f: Frame, named: impl IntoIterator<Item = ObjectId>) -> Option<Arrival> {
        let key = self.ring.get(f)?;
        things_of(f, W::saved_world(&key.world), &key.image, named)
    }
}

/// [`things_of`], with all of every house that would come for its place alone, as far as `world` has it: for whoever has to know what an
/// action does to it.
pub(super) fn whole_things_of(
    f: Frame,
    world: &World,
    image: &Keyframe,
    named: impl IntoIterator<Item = ObjectId>,
) -> Option<Arrival> {
    let mut named: BTreeSet<ObjectId> = named.into_iter().collect();
    loop {
        let a = things_of(f, Some(world), image, named.iter().copied())?;
        let before = named.len();
        named.extend(a.world.alone().keys());
        if named.len() == before {
            return Some(a);
        }
    }
}

/// Of what comes with `a`, whose giver has time standing in some places: the marks of those in which it runs here by this step ([`World::marks_of_awake`]), and the places that are waking.
/// Of a place's own minute nothing: time runs in that.
fn standing(w: &World, a: &Arrival) -> (BTreeMap<ObjectId, CellKey>, BTreeSet<CellKey>) {
    if a.woke {
        return Default::default();
    }
    let stands = a.cells.iter().map(|(c, _)| *c).filter(|c| a.world.cell_stands(c).is_some());
    let stands: BTreeSet<CellKey> = stands.collect();
    if stands.is_empty() {
        return Default::default();
    }
    let now = w.presences();
    (w.marks_of_awake(&a.world, &a.ids), stands.into_iter().filter(|c| w.is_waking(&now, c)).collect())
}

/// What lies in the cells of `a` in `w` as a guess that whoever gives `a` couldn't know of, with all that hangs on it: it has been one since
/// before the place began without its real state. Nothing that comes with `a`, or came with others at this frame (`woke`). And those of them
/// whose place begins with `a` itself, standing still, and by nobody's word: a place in the ring that nobody has (@world-chunks).
///
/// The same where `a` takes the place of an older copy: what was thrown there meanwhile, and in one that was in use or stood in all that wasn't in
/// it when that began ([`Arrival::older`]), such as what somebody carried in. That is no guess either (@engine-architect, @diverge-eng,
/// @chunks-reviewer).
fn waiting(w: &World, a: &Arrival, woke: &BTreeSet<ObjectId>) -> (BTreeSet<ObjectId>, BTreeSet<ObjectId>) {
    let older = a.older.as_deref();
    if w.open().things.is_empty() && older.is_none_or(Lay::is_empty) {
        return Default::default();
    }
    let (places, came) = (w.places(), a.cells.iter().map(|(c, known)| (*c, known.within)).collect());
    // A place that this machine lacked and that gets its minute begins with this very arrival. One of its own that woke has a mark, and all that
    // lay there went into its minute.
    let lacked = |c: &CellKey| !w.here().has(c) && w.cell_stands(c).is_none();
    let started = |c: &CellKey| {
        let of = a.cells.iter().filter(|(d, k)| d == c || k.within && covers(&[(*d, true)].into(), c));
        of.min_by_key(|(d, _)| d.level).is_some_and(|(_, k)| matches!(k.state, CellState::Started { .. }))
    };
    let from_older = |c: &CellKey| older.is_some_and(|o| o.contains_key(c));
    // Also if somebody began it without its real state once, and is gone.
    let stands_in = |c: &CellKey| !a.woke && lacked(c) && (from_older(c) || w.used_since(c).is_none() && started(c));
    let began = |c: &CellKey| if a.woke && lacked(c) || stands_in(c) { Some(a.at) } else { w.used_since(c) };
    let comes = |x: &ObjectId| a.ids.contains(x) || woke.contains(x);
    let goes_over = |c: &CellKey| {
        !lacked(c) && (from_older(c) || a.replaces && (a.woke || started(c)) && w.used_since(c).is_none())
    };
    let was_thrown = |x: &ObjectId, c: &CellKey| w.open().away.contains(x) && goes_over(c);
    let waits = w.open().things.iter().filter(|(x, since)| {
        let cell = places.cell(**x).filter(|c| w.store().exists(**x) && !comes(x) && covers(&came, c));
        cell.is_some_and(|c| began(&c).is_some_and(|from| **since <= from) || was_thrown(x, &c))
    });
    let mut waits: Vec<ObjectId> = waits.map(|(x, _)| *x).collect();
    let mut begins: Vec<ObjectId> = waits.clone();
    begins.retain(|x| places.cell(*x).is_some_and(|c| stands_in(&c) || was_thrown(x, &c)));
    // It costs what lies in those cells, and one look at where everything is.
    let now = std::cell::OnceCell::new();
    for (c, lay) in older.into_iter().flatten().filter(|(c, _)| covers(&came, c) && (a.stands || goes_over(c))) {
        let lies = now.get_or_init(|| w.cells_now()).things_in(&[(*c, false)]);
        let new = lies.into_iter().filter(|x| !lay.contains(x) && !comes(x));
        let new: Vec<ObjectId> = new.filter(|x| w.store().exists(*x)).collect();
        waits.extend(&new);
        begins.extend(new);
    }
    let below = |ids: &mut dyn Iterator<Item = ObjectId>| -> BTreeSet<ObjectId> {
        w.with_all_below(ids).into_iter().filter(|x| !comes(x)).collect()
    };
    (below(&mut waits.iter().copied()), below(&mut begins.into_iter()))
}

/// What waits in the cells of `a` in this state, while they aren't here: it came there, and was a guess only for that. No guess any more, for
/// `a` is how the place begins. Nothing of what `a` has too, nor what hangs together with that: there `a` counts.
pub(super) fn came_before(f: Frame, a: &Arrival, (world, image): (&World, &Keyframe)) -> Option<Arrival> {
    let missing: Vec<_> = a.cells.iter().map(|(c, k)| (*c, k.within)).filter(|c| !world.here().has(&c.0)).collect();
    let open = world.open();
    let sure = |x: &ObjectId| !open.things.contains_key(x) || open.away.contains(x);
    let there: BTreeSet<ObjectId> =
        world.things_in(&missing).into_iter().filter(|x| sure(x) && !a.ids.contains(x)).collect();
    let of = |named: &mut dyn Iterator<Item = ObjectId>| things_of(f, Some(world), image, named);
    let fits = |b: &Arrival| {
        let moves = |x: &&ObjectId| !b.image.has_static(**x) && b.world.store().exists(**x);
        b.ids.iter().filter(moves).all(|x| !a.ids.contains(x) && sure(x))
    };
    // Once for each pile, not for each thing in it: whatever comes with one of a group comes with each.
    let piles = groups_of(image)?;
    let (mut named, mut seen) = (Vec::new(), BTreeSet::new());
    for &x in &there {
        if seen.contains(&x) {
            continue;
        }
        let pile = piles.group_of(x).map_or_else(|| vec![x], |g| g.members.to_vec());
        seen.extend(pile.iter().copied());
        if of(&mut [x].into_iter()).is_some_and(|b| fits(&b)) {
            named.extend(pile.into_iter().filter(|x| there.contains(x)));
        }
    }
    if named.is_empty() {
        return None;
    }
    let mut b = of(&mut named.into_iter())?;
    // The ground both stand on comes with the place.
    b.ids.retain(|x| !a.ids.contains(x));
    b.world.away_is_sure();
    Some(b)
}

/// [`ReplicaImpl::things_at`] of a state that isn't in the ring.
pub(super) fn things_of(
    f: Frame,
    world: Option<&World>,
    image: &Keyframe,
    named: impl IntoIterator<Item = ObjectId>,
) -> Option<Arrival> {
    let (world, image) = (world?, groups_of(image)?);
    // A group brings its units, and a unit the groups of its bodies. What is only above them comes for its place alone, unless
    // something leans on it. So the units are those of what was named, never those of units.
    let mut named: BTreeSet<ObjectId> = named.into_iter().collect();
    let marks: Vec<ObjectId> = named.iter().copied().filter(|&x| world.went_from(x).is_some()).collect();
    loop {
        let mut ids = world.units(named.iter().copied());
        let bodies: Vec<ObjectId> =
            ids.iter().copied().filter(|&x| image.group_of(x).is_some() || image.has_static(x)).collect();
        let (part, along) = image.only(&bodies).ok()?;
        let before = named.len();
        named.extend(along);
        if named.len() == before {
            ids.extend(marks);
            let world = world.part_of(&ids).ok()?;
            return Some(Arrival {
                at: f,
                cells: Vec::new(),
                world,
                ids,
                named: None,
                tellers: Vec::new(),
                image: part,
                replaces: false,
                woke: false,
                stands: false,
                own: None,
                older: None,
                guess: false,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (Case 4, `l4-739d`, @provenance-eng, @engine-architect) A body stands on a box beyond the border of its place. An answer that isn't to say anything of the box's place any more doesn't bring the box
    /// either, nor the body, which came with it, nor the body's place. What else is in it goes in, and a floor in a place that is left out keeps nothing out that stands on it. Red with only the named places
    /// taken out: then the box comes along with the body, and what somebody had deleted is there again. And red with a group without a body taken for something held: then a floor that hangs below one keeps
    /// out all that stands on it (GitHub, 750; @chunks-reviewer).
    #[test]
    fn what_hangs_with_something_in_a_place_left_out_stays_away_too() {
        use super::super::joined::tests::{BODY, BOX, and_boxes, given, part};
        let alone = ObjectId::from_u128((1 << 100) + 2);
        let mut r = and_boxes((0.02, 0.75), (-0.1, 0.25), &[(alone, (16.3, -16.3))]);
        let floor = pe_world::preset::find(part(&r), pe_world::preset::plane_names::FLOOR).expect("the floor");
        let [body, below, other, ground] =
            [BODY, BOX, alone, floor].map(|x| part(&r).places().cell(x).expect("a place"));
        let all: BTreeSet<CellKey> = [body, below, other, ground].into();
        assert_eq!(all.len(), 4, "each lies in a place of its own");
        let a = given(&mut r, [BODY, BOX, alone, floor], &all);
        let brings = |a: &Arrival| [BODY, BOX, alone, floor].map(|x| a.ids.contains(&x));
        assert_eq!(brings(&a.but(&[below].into()).expect("the others")), [true; 4], "it tests nothing");

        let same = |_: &Arrival, _: ObjectId| true;
        let left = |out: &[CellKey]| {
            let left = a.but_all_in(&out.iter().copied().collect(), &same).expect("some of it");
            (left.cells.iter().map(|(c, _)| *c).collect::<BTreeSet<_>>(), brings(&left))
        };
        assert_eq!(left(&[below]), ([other, ground].into(), [false, false, true, true]));
        assert_eq!(left(&[body]), ([other, ground].into(), [false, false, true, true]));
        assert_eq!(left(&[below, ground]), ([other].into(), [false, false, true, false]));
        assert_eq!(left(&[ground]), ([body, below, other].into(), [true, true, true, false]));
        assert_eq!(left(&[other]), ([body, below, ground].into(), [true, true, false, true]));
        // It says nothing of the box's place, but brings the box.
        let of_body = given(&mut r, [BODY], &[body].into());
        assert!(!of_body.names_one(&[below].into()) && of_body.brings_from(&[below].into()));
        assert!(of_body.but_all_in(&[below].into(), &same).is_none());
        // So it doesn't count any more once a return goes in that worked out the box's place, and nor does what comes to be stepped with it.
        let (live, at) = (Arrivals::default(), of_body.at);
        live.add(of_body);
        let (now, _) = r.save_state().expect("a state");
        let out: BTreeSet<CellKey> = [below].into();
        let known = ByReturn::of(&now, &out);
        live.leave_out(at, LeavesOut { cells: &out, once_more: false }, |_| false, &same, &known, &|_| BTreeSet::new());
        assert!(live.at(at).is_empty());
        // Nor what somebody told of a single thing that lies in one of its places, but of any other it does: the floor that it stands on comes along, and says nothing of itself. A word of the floor itself does.
        for (x, out, stays) in [
            (alone, below, true),
            (alone, other, false),
            (alone, ground, true),
            (BOX, below, false),
            (floor, ground, false),
            (floor, other, true),
        ] {
            let word = Arrival { named: Some(x), ..given(&mut r, [x], &BTreeSet::new()) };
            assert!(word.cells.is_empty() && (x == BOX || word.image.has_static(floor)), "it tests nothing");
            for once_more in [false, true] {
                let (live, cells) = (Arrivals::default(), [out].into());
                live.add(word.clone());
                live.leave_out(
                    at,
                    LeavesOut { cells: &cells, once_more },
                    |_| false,
                    &same,
                    &ByReturn::of(&now, &cells),
                    &|_| BTreeSet::new(),
                );
                assert_eq!(live.at(at).len(), usize::from(stays || once_more), "{x:?}, {out:?}, once more {once_more}");
            }
        }
        // Another floor is there, or the group without a body that it hangs below is another: nothing that comes stands on that. The group is small, so it lies in the body's place, not in the floor's.
        let above = part(&r).store().parent(floor).expect("a group");
        assert!(a.ids.contains(&above), "the group comes with the floor");
        assert!(!a.image.holds(above), "it has no body");
        assert_eq!(part(&r).places().cell(above), Some(body), "where it lies");
        for (out, other) in [(ground, floor), (body, above)] {
            assert!(a.but_all_in(&[out].into(), &|_, x| x != other).is_none(), "{other:?} is another there");
        }
        let mut now = r.save_state().expect("a state");
        assert_eq!([floor, above].map(|x| lies_the_same(&now, &a, x)), [true; 2]);
        let moved = Pos::ORIGIN.checked_add(pe_seams::Offset([5.0, 0.0, 0.0])).expect("in range");
        now.0.insert(above, pe_sim::Transform::at(moved)).expect("moved");
        assert_eq!([floor, above].map(|x| lies_the_same(&now, &a, x)), [true, false]);
    }

    /// (Case 45, @chunks-reviewer) A copy of a place is nothing if there is nothing in it and nothing lies there here. Not with a box in it, with only the mark that something was deleted, or if a box lies there here, as one
    /// that flew in would.
    #[test]
    fn a_copy_is_nothing_only_if_nothing_lies_there_either() {
        use super::super::joined::tests::{BODY, BOX, given, part, two_boxes};
        use pe_seams::{Places, Sealed};
        let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
        let of_box = part(&r).places().cell(BOX).expect("a place");
        let empty = CellKey { c: [of_box.c[0], of_box.c[1] + 9, of_box.c[2]], ..of_box };
        assert!(part(&r).things_in(&[(empty, false)]).is_empty() && !part(&r).things_in(&[(of_box, false)]).is_empty());
        let nothing = given(&mut r, [], &[empty].into());
        assert!(nothing.ids.is_empty(), "it tests nothing");
        let is = |r: &ReplicaImpl<crate::PeWorld>, a: Arrival| r.is_nothing(&(Box::new(a) as Sealed));
        assert!(is(&r, nothing.clone()));
        let with_a_box = given(&mut r, [BODY], &[empty].into());
        assert!(!is(&r, with_a_box), "something comes with it");
        let mark = Arrival { ids: [ObjectId::from_u128(77)].into(), ..nothing.clone() };
        assert!(!is(&r, mark), "something was deleted there");
        let there = given(&mut r, [], &[of_box].into());
        assert!(there.ids.is_empty() && !is(&r, there), "a box lies there here");
        assert!(!r.is_nothing(&(Box::new(()) as Sealed)), "it is no place");
    }

    /// (Case 45, @chunks-reviewer) Somebody left in order, and that is known here. Then something from between that is stepped again, a little at a time, so the world doesn't name their end yet at the end of an advance. Nothing is
    /// stepped again for it, however often that is so, and their end stays in order. If it turns out to be an earlier one, it is. Red with only what the world names looked at: then it goes back to where they left each time.
    #[test]
    fn an_end_in_order_stays_that_while_something_from_before_it_was_known_is_stepped_again() {
        use super::super::joined::tests::two_boxes;
        use pe_seams::statement::{Ending, Parted, Words};
        let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
        let (who, by) = (MemberKey([9; 32]), pe_core::EntryRef(pe_core::Hash([5; 32])));
        let (begun, known) = (Frame(r.frame.0 + 5), Frame(r.frame.0 + 300));
        let said = Parted {
            fits: Frame(r.frame.0 + 1),
            settled: Frame(0),
            last: 1,
            act: (begun, 7, by),
            reckons_with: BTreeMap::new(),
            silent: BTreeSet::new(),
            word: Words::default(),
        };
        let (words, words_at, settled) = (Vec::new(), begun, Frame(0));
        let ending =
            Ending { who, begun, again: None, said: vec![said], words, words_at, gone: true, settled, by: Some(by) };
        let ends = Ends::of_all([ending]);
        let gap = ends.of(&who)[0];
        assert!(gap.last == begun && ends.at(begun).next().is_none(), "it is in order");
        r.cells.arrivals.set_ends(ends);
        r.cells.ends.insert((who, begun), KnownEnd { gap, known, unsure: true });
        assert!(r.world.in_parts() && r.world.ends().of(&who).is_empty(), "the world doesn't name it");
        for _ in 0..3 {
            r.look_for_ends();
            assert_eq!(r.cells.back_to, None);
            assert!(r.cells.arrivals.ends().at(begun).next().is_none(), "it is still in order");
        }
        r.cells
            .ends
            .insert((who, begun), KnownEnd { gap: Gap { last: Frame(begun.0 - 2), ..gap }, known, unsure: true });
        r.look_for_ends();
        assert_eq!(r.cells.back_to, Some(Frame(begun.0 - 2)));
        assert_eq!(r.cells.arrivals.ends().at(Frame(begun.0 - 2)).collect::<Vec<_>>(), [who]);
    }

    /// (@physics-2, @light-bounce; case 31) What came in as of a frame is no news when it comes once more: also with more beside it, and if another place came meanwhile. It is news again if one
    /// of the things came otherwise since, or if a place in which one lies did, or a group that somebody told. Red with any earlier one asked, with no place counted, and with every place.
    #[test]
    fn what_came_in_as_of_a_frame_is_no_news_until_something_else_did() {
        use super::super::joined::tests::{BODY, BOX, given, part, two_boxes};
        let mut r = two_boxes((-12.3, 0.25), (16.3, 0.25));
        let of = |x: ObjectId, r: &ReplicaImpl<crate::PeWorld>| part(r).places().cell(x).expect("a place");
        let (there, elsewhere) = (of(BOX, &r), of(BODY, &r));
        assert_ne!(there, elsewhere, "it tests nothing");
        let none = BTreeSet::new();
        let a = given(&mut r, [BOX], &none);
        assert!(!a.ids.contains(&BODY));
        let otherwise = given(&mut two_boxes((-12.3, 0.25), (16.4, 0.25)), [BOX], &none);
        assert_eq!((otherwise.at, &otherwise.ids), (a.at, &a.ids));
        let both = given(&mut r, [BODY, BOX], &none);
        let place = |r: &mut ReplicaImpl<crate::PeWorld>, x: Option<ObjectId>, c: CellKey| Arrival {
            replaces: true,
            ..given(r, x, &[c].into())
        };
        let (empty, other) = (place(&mut r, None, there), place(&mut r, Some(BODY), elsewhere));
        let told = Arrival { named: Some(BODY), ..given(&mut r, [BODY], &none) };
        let all = Arrivals::default();
        assert!(!all.has_just(&a), "it hasn't come yet");
        let steps = [
            ("it came", &a, true),
            ("it came again", &a, true),
            ("a place somewhere else came", &other, true),
            ("it came with more", &both, true),
            ("it came otherwise", &otherwise, false),
            ("and as before", &a, true),
            ("its place came, and nothing lies there", &empty, false),
            ("and it once more", &a, true),
            ("somebody told of another group", &told, false),
        ];
        for (what, b, no_news) in steps {
            all.add(b.clone());
            assert_eq!(all.has_just(&a), no_news, "{what}");
        }
        assert!(!all.has_just(&both), "nor is the other one of the two sure to be here as it was");
        // The ground is in all of them: that somebody else brings it too makes nothing of this new.
        assert!(a.ids.intersection(&told.ids).next().is_some(), "it tests nothing");
    }

    /// A copy steps on another thread from a state that the live line lets go meanwhile: it still finds all there was from there on.
    #[test]
    fn nothing_is_forgotten_that_a_copy_still_steps_past() {
        let live = Arrivals::default();
        live.changed(Frame(5));
        let copy = live.held_from(Frame(3));
        live.forget_below(Frame(10));
        assert_eq!(copy.came_before(Frame(3)), 0, "its base is from before that");
        assert_ne!(copy.changed_at(Frame(5)), 0);
        drop(copy);
        live.forget_below(Frame(10));
        assert_eq!(live.changed_at(Frame(5)), 0, "nobody needs it any more");
        assert_ne!(live.came_before(Frame(10)), 0, "and a state from after it still counts it");
    }

    /// What is known of each cell that came in is the same as if everything that came were gone through, whatever comes in, is taken out again, is left out as somebody goes
    /// over, or is forgotten. Red with anything of that not told to the list by cells.
    #[test]
    fn a_cell_is_found_as_if_everything_that_came_were_gone_through() {
        let place = |i: u64| CellKey { level: 1 + (i % 3) as i32, c: [(i / 3 % 7).into(), 0, 0] };
        let arrival = |at: u64, i: u64, n: u64| Arrival {
            at: Frame(at),
            cells: (0..n)
                .map(|k| (place(i + 5 * k), Known { state: CellState::Coming, within: (i + k).is_multiple_of(2) }))
                .collect(),
            world: World::new(1, pe_world::BlobStore::default()),
            ids: BTreeSet::new(),
            named: None,
            tellers: Vec::new(),
            image: GroupedImage::default(),
            replaces: false,
            woke: i.is_multiple_of(5),
            stands: false,
            own: None,
            older: None,
            guess: false,
        };
        let (live, none) = (Arrivals::default(), World::new(1, pe_world::BlobStore::default()));
        let mut found = 0;
        let mut same = |step: &str| {
            for (i, from) in (0..21).flat_map(|i| [0, 20, 45].map(|f| (i, Frame(f)))) {
                let c = place(i);
                let by = live.0.read().expect("no panic");
                let all = by.by.range(from..).flat_map(|(_, all)| all).flat_map(|a| &a.cells);
                let is = all.filter(|(d, _)| *d == c).map(|(_, known)| known.within).reduce(|a, b| a | b);
                drop(by);
                assert_eq!(live.came_in(&c, |f| f >= from), is, "{step}: {c:?} from {from:?}");
                found += usize::from(is.is_some());
            }
        };
        same("empty");
        for i in 0..150_u64 {
            live.add(arrival(i * 7 % 60, i, 1 + i % 4));
            same("came");
            if i.is_multiple_of(11) {
                live.remove_woken(Frame(i * 7 % 60));
                same("taken out by its frame");
            }
            if i.is_multiple_of(13) {
                live.remove_place(&place(i));
                same("taken out by its place");
            }
            if i.is_multiple_of(41) {
                let cells = [place(i), place(i + 1)].into();
                let out = LeavesOut { cells: &cells, once_more: i.is_multiple_of(2) };
                live.leave_out(Frame(30), out, |_| false, &|_, _| true, &ByReturn::of(&none, &cells), &|_| {
                    BTreeSet::new()
                });
                same("left out");
            }
            if i.is_multiple_of(29) {
                live.forget_below(Frame(i / 4));
                same("forgotten");
            }
        }
        assert!(found > 1_000, "it tests nothing: {found}");
        live.forget_below(Frame(u64::MAX));
        assert!(live.0.read().expect("no panic").cells().is_empty(), "nothing is left of what is forgotten");
        // As in a long session: hundreds of answers with hundreds of places each.
        for i in 0..500 {
            live.add(arrival(i, i, 200));
        }
        let begun = std::time::Instant::now();
        let n = (0..1_000).filter(|i| live.came_in(&place(*i), |f| f == Frame(1)).is_some()).count();
        println!("1,000 questions about what came in, {n} of them in: {:?}", begun.elapsed());
    }

    /// The sum of a state is that over all frames before it, in whatever order things came in, twice at one frame too, and it stays
    /// when old frames are forgotten.
    #[test]
    fn a_state_s_sum_is_over_every_frame_before_it() {
        let live = Arrivals::default();
        let all = |f: u64| (0..f).fold(0, |sum, g| sum ^ live.changed_at(Frame(g)));
        for i in 0..200_u64 {
            live.changed(Frame(i * 37 % 101));
            for f in [0, 1, 50, 100, 101, 500] {
                assert_eq!(live.came_before(Frame(f)), all(f), "before {f}, after {i}");
            }
        }
        let was: Vec<u64> = (50..=101).map(|f| live.came_before(Frame(f))).collect();
        live.forget_below(Frame(50));
        assert_eq!(live.changed_at(Frame(49)), 0);
        assert_eq!((50..=101).map(|f| live.came_before(Frame(f))).collect::<Vec<_>>(), was);
        let (below, above) = (live.came_before(Frame(60)), live.came_before(Frame(61)));
        live.changed(Frame(60));
        assert_eq!(live.came_before(Frame(60)), below);
        assert_ne!(live.came_before(Frame(61)), above);
    }
}
