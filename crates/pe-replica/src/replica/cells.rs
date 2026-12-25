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
use pe_seams::statement::{Ends, Gap};
use pe_seams::told::state_hash;
use pe_world::World;
use pe_world::here::{CellState, Here, Known, covers};
use pe_world::open::{Open, Size};
use pe_world::places::CELLS_PER_SIZE;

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
    /// The physics of these, of that frame.
    pub image: GroupedImage,
    /// It takes the place of everything in its cells, right or wrong, also of what it hasn't got: for a cell that turned out to
    /// differ from the others'. Otherwise what is here and no guess stays.
    pub replaces: bool,
    /// Time stood there up to its frame ([`ReplicaImpl::stood_still`]). So what it now lies in or touches it couldn't have met
    /// before, and it's the same for everybody.
    pub woke: bool,
    /// A place of this machine's own that woke: what it was made of ([`super::wakes`]).
    pub own: Option<Arc<Arrival>>,
}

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
    /// It without these cells; `None` if nothing is left. Of a cube with all in it only the cube's own cell is left if one of them lies in it:
    /// the rest of it is asked for again.
    fn but(&self, cells: &BTreeSet<CellKey>) -> Option<Arrival> {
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
            replaces: self.replaces,
            woke: self.woke,
            own: self.own.clone(),
            ..of
        })
    }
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

const ARRIVAL_VERSION: u8 = 2;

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
    /// their blobs ‖ what of them is a guess ‖ the things that come without their other parts, each with the size of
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
        }
        put_count(&mut out, open.cells.len());
        for (c, since) in &open.cells {
            put_cell(&mut out, c);
            out.extend(since.0.to_le_bytes());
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
            image,
            replaces: false,
            woke: false,
            own: None,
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
        for _ in 0..r.count(24)? {
            open.things.insert(r.id()?, Frame(r.u64()?));
        }
        for _ in 0..r.count(CELL + 8)? {
            open.cells.insert(r.cell()?, Frame(r.u64()?));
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

/// The arrivals by their frames, for every step of them: one list for the live replica and each copy that steps beside it. A
/// copy looks a frame up when it steps it, as its entries are read when it gets there, so what comes in meanwhile is in it if
/// it hasn't been there yet; else the change is behind it, like a late entry's.
#[derive(Clone, Default)]
pub(super) struct Arrivals(
    Arc<std::sync::RwLock<BTreeMap<Frame, Vec<Arc<Arrival>>>>>,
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
    Held,
);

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
    by: BTreeMap<Frame, u64>,
    /// The sum over those from before every state that is kept.
    old: u64,
    count: u64,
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

    pub(super) fn elsewhere(&self) -> &super::counted::Elsewhere {
        &self.5
    }

    pub(super) fn ends(&self) -> Ends {
        self.3.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_ends(&self, ends: Ends) {
        *self.3.write().unwrap_or_else(|e| e.into_inner()) = ends;
    }

    pub(super) fn add(&self, a: Arrival) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        by.entry(a.at).or_default().push(Arc::new(a));
    }

    /// Takes out the group, or the single thing, that came in at `f` without a cell and is named by its least id, `what`.
    fn remove(&self, f: Frame, what: ObjectId) -> bool {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        let Some(at) = by.get_mut(&f) else { return false };
        let before = at.len();
        at.retain(|a| !a.cells.is_empty() || a.named != Some(what));
        at.len() < before
    }

    /// Takes out what this machine woke itself of `cell` at `f`. Whether there was any.
    pub(super) fn remove_own(&self, f: Frame, cell: &CellKey) -> bool {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        let Some(at) = by.get_mut(&f) else { return false };
        let before = at.len();
        at.retain(|a| a.own.is_none() || a.cells.iter().all(|(c, _)| c != cell));
        at.len() < before
    }

    /// Takes out every place that woke at `f`, in a small world, where all of them are its own ([`super::again`]).
    pub(super) fn remove_woken(&self, f: Frame) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        by.get_mut(&f).into_iter().for_each(|at| at.retain(|a| !a.woke));
    }

    /// Takes out what is only this cell, at whatever frame.
    pub(super) fn remove_place(&self, cell: &CellKey) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        by.values_mut().for_each(|at| at.retain(|a| a.cells.len() != 1 || a.cells[0].0 != *cell));
    }

    /// What came in from others at `from` or later says nothing of `cells` any more. What came of another place that is `here` at `from`
    /// takes the place of what is in it by then. What this machine woke itself stays.
    pub(super) fn leave_out(&self, from: Frame, cells: &BTreeSet<CellKey>, here: impl Fn(&CellKey) -> bool) {
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        for all in by.range_mut(from..).map(|(_, all)| all) {
            let was = std::mem::take(all);
            all.extend(was.into_iter().filter_map(|a| {
                if a.own.is_some() || a.cells.is_empty() {
                    return Some(a);
                }
                let names = |(c, known): &(CellKey, Known)| cells.contains(c) || known.within && has_one(c, cells);
                let left = if a.cells.iter().any(names) { Arc::new(a.but(cells)?) } else { a };
                if left.replaces || !left.cells.iter().any(|(c, known)| known.within || here(c)) {
                    return Some(left);
                }
                Some(Arc::new(Arrival { replaces: true, ..Arrival::clone(&left) }))
            }));
        }
    }

    /// The cells that came in, each marked `true` with all in it, but for those of which `has` something from their frame or later.
    pub(super) fn cells_but(&self, has: impl Fn(&CellKey, Frame) -> bool) -> BTreeMap<CellKey, bool> {
        let by = self.0.read().unwrap_or_else(|e| e.into_inner());
        let mut out = BTreeMap::new();
        let all = by.iter().flat_map(|(f, all)| all.iter().flat_map(|a| &a.cells).map(move |c| (*f, c)));
        for (_, (c, known)) in all.filter(|(f, (c, _))| !has(c, *f)) {
            *out.entry(*c).or_default() |= known.within;
        }
        out
    }

    fn has_own(&self, f: Frame) -> bool {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(&f).is_some_and(|at| at.iter().any(|a| a.own.is_some()))
    }

    /// Something that is in place already counts from the start of `f` on, or no longer does.
    pub(super) fn changed(&self, f: Frame) {
        let mut c = self.6.write().unwrap_or_else(|e| e.into_inner());
        c.count += 1;
        // Any two sets of them have different sums, but for a chance of one in 2^64.
        let mut tag = c.count.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        tag = (tag ^ tag >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        tag = (tag ^ tag >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        *c.by.entry(f).or_default() ^= tag ^ tag >> 31;
    }

    /// What a step of `f` puts into the sum.
    fn changed_at(&self, f: Frame) -> u64 {
        self.6.read().unwrap_or_else(|e| e.into_inner()).by.get(&f).copied().unwrap_or(0)
    }

    /// The sum that a state at the start of `f` has if it was stepped with all there is.
    pub(super) fn came_before(&self, f: Frame) -> u64 {
        let c = self.6.read().unwrap_or_else(|e| e.into_inner());
        c.by.range(..f).fold(c.old, |sum, (_, tag)| sum ^ tag)
    }

    fn at(&self, f: Frame) -> Vec<Arc<Arrival>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(&f).cloned().unwrap_or_default()
    }

    /// The same list for a copy that steps from the start of `f` on, whatever the live line forgets meanwhile.
    pub(super) fn held_from(&self, f: Frame) -> Arrivals {
        let own = Arc::new(f);
        let mut all = self.7.all.write().unwrap_or_else(|e| e.into_inner());
        all.push(Arc::downgrade(&own));
        drop(all);
        let mut held = self.clone();
        held.7.own = Some(own);
        held
    }

    fn forget_below(&self, f: Frame) {
        let f = self.7.oldest().map_or(f, |held| held.min(f));
        let mut by = self.0.write().unwrap_or_else(|e| e.into_inner());
        if by.first_key_value().is_some_and(|(at, _)| *at < f) {
            *by = by.split_off(&f);
        }
        self.5.forget_below(f);
        let mut c = self.6.write().unwrap_or_else(|e| e.into_inner());
        if c.by.first_key_value().is_some_and(|(at, _)| *at < f) {
            let kept = c.by.split_off(&f);
            c.old = c.by.values().fold(c.old, |sum, tag| sum ^ tag);
            c.by = kept;
        }
    }
}

/// What of the world came and is to go ([module docs](self)).
#[derive(Clone, Debug, Default)]
pub(super) struct Cells {
    pub(super) arrivals: Arrivals,
    /// The first frame to step again for an arrival.
    back_to: Option<Frame>,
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
    /// The ends that the world has named, by whose they are and the frame at which they began ([`Gap::begun`]).
    ends: BTreeMap<(MemberKey, Frame), KnownEnd>,
}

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
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Takes `a` in: the frames from its own on are stepped again with it, from the next [`Replica::advance`] on. One from
    /// before what the live history may go back to is stepped beside it, as a late entry from there is, where re-runs are on.
    pub fn arrive(&mut self, a: Arrival) -> Result<(), ArriveError> {
        if self.world.part_world().is_none() {
            return Err(ArriveError::Whole);
        }
        self.may_begin_at(a.at)?;
        self.wanted_again(&a);
        let at = a.at;
        self.cells.arrivals.add(a);
        self.begin_again_at(at);
        self.cell_counts.arrived += 1;
        Ok(())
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
        if f > self.frame {
            return Err(ArriveError::Ahead);
        }
        let floor = self.rollback_floor();
        let oldest = match self.steps_beside() {
            true => self.tail(),
            false => self.ring.frames().find(|&k| k >= floor).unwrap_or(self.frame),
        };
        if f < oldest { Err(ArriveError::TooOld { oldest }) } else { Ok(()) }
    }

    /// The next [`Replica::advance`] steps again from `f` on.
    pub(super) fn begin_again_at(&mut self, f: Frame) {
        self.go_back_to(f);
    }

    /// Takes back a group that came in at `at` without a cell, named by `what` ([`Arrival::named`]): the frames from there on are
    /// stepped again without it. `false` if there's none.
    pub fn take_back(&mut self, at: Frame, what: ObjectId) -> bool {
        let gone = self.cells.arrivals.remove(at, what);
        if gone {
            // The state kept for `at` has it.
            let before = Frame(at.0.saturating_sub(1));
            self.go_back_to(before);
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
        let f = self.cells.back_to.take().filter(|f| *f < self.frame)?;
        let below = f < self.rollback_floor();
        if below && !self.steps_beside() {
            // The floor passed it since it came.
            self.faults += 1;
            return None;
        }
        if below || self.rerun.is_some() {
            self.rerun_change(f, source);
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
        self.come_in(f, live);
        self.vector.add_came(changed);
        self.mark_for_the_silent(f);
    }

    fn come_in(&mut self, f: Frame, live: bool) {
        if self.world.part_world().is_none()
            && !(self.world.in_parts() && self.cells.arrivals.has_own(f) && self.become_a_part())
        {
            self.keep_before(live);
            return self.end_times(f);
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
            self.cells.ends.retain(|k, e| !e.unsure || e.known >= frame || is_named(k));
        }
        let all = |ends: &BTreeMap<(MemberKey, Frame), KnownEnd>| -> Ends {
            ends.iter().map(|((who, _), e)| (*who, e.gap)).collect()
        };
        let changed = self.cells.arrivals.ends().changed_from(&all(&self.cells.ends));
        // What the world has let go of, of frames that are never stepped again, isn't needed any more: somebody whose machine is
        // slow leaves one behind each minute.
        let tail = self.tail();
        let telling = &mut self.telling;
        self.cells.ends.retain(|k, e| {
            let keep = e.unsure || e.gap.last.max(e.gap.begun).next() >= tail || is_named(k);
            if !keep {
                telling.has_ended(k.0, e.gap);
            }
            keep
        });
        let now = all(&self.cells.ends);
        if now != self.cells.arrivals.ends() {
            self.cells.arrivals.set_ends(now);
            self.telling.recount = true;
        }
        let Some(from) = changed else { return };
        // The state kept at an end's own frame is without it.
        self.go_back_to(Frame(from.0.saturating_sub(1)));
    }

    /// The next advance steps again from `back`.
    pub(super) fn go_back_to(&mut self, back: Frame) {
        if self.import_at.is_some_and(|at| back < at) {
            // Before this machine's world began: it can't work that out, and somebody else has to give it theirs.
            self.lose_rerun(back);
            return;
        }
        self.cells.back_to = Some(self.cells.back_to.map_or(back, |f| f.min(back)));
        self.cells.arrivals.changed(back);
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
    }

    /// An entry at `f` is new, or gone: what was known of ends since then has to show again.
    pub(super) fn unsure_of_ends(&mut self, f: Frame) {
        self.cells.ends.values_mut().filter(|e| e.known >= f).for_each(|e| e.unsure = true);
    }

    /// Whatever arrives at `f`, where the state stands, comes in, unless it is here already. Whether there was any. A step does it
    /// first of all; whoever reads the state between two steps has to do it too.
    pub(crate) fn let_in(&mut self, f: Frame) -> bool {
        let all = self.cells.arrivals.at(f);
        let mut any = false;
        // What came with a place that woke at this very frame.
        let mut woke: BTreeSet<ObjectId> = BTreeSet::new();
        for a in all {
            // Another place than the one it was made of: a step of this frame has it woken anew.
            if a.own.as_ref().is_some_and(|of| !self.still_is(&a, of)) {
                continue;
            }
            any = true;
            let put = self.put_arrival_beside(&a, &woke);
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
        any
    }

    /// Puts `a` into the running world, which stands at its frame. What is here already and no guess stays as it is: it is the
    /// same. Gives how many pairs had to be marked, since they should have met before.
    pub(super) fn put_arrival(&mut self, a: &Arrival) -> Result<u64, PhysicsError> {
        self.put_arrival_beside(a, &BTreeSet::new())
    }

    /// [`Self::put_arrival`]. `woke` came with other places that woke at this frame. A group that lies in several of them is in one of
    /// these alone, and right: the others leave it as it is.
    fn put_arrival_beside(&mut self, a: &Arrival, woke: &BTreeSet<ObjectId>) -> Result<u64, PhysicsError> {
        // What was let go of before is wanted from here on. Also where this is stepped again: an earlier step may have let it go once more
        // since it came.
        self.cells.unwanted_things.retain(|x, _| !a.ids.contains(x));
        // What stood here until now is what came, stepped on: it goes, right as it was.
        let stood = |w: &World| a.cells.iter().any(|(c, _)| w.cell_stands(c).is_some());
        let stood = self.world.part_world().is_some_and(stood);
        let before = self.world.part_world().filter(|_| a.woke && stood && self.diary.is_some()).cloned();
        if a.replaces || stood {
            self.clear_for(a, woke)?;
        }
        let world = self.world.part_world().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let open = |x: &ObjectId| world.open().things.contains_key(x);
        let exists = |x: ObjectId| world.store().exists(x);
        // What had to stay above others when its cell was cleared may be another now.
        let wrong = |x: &ObjectId| a.replaces && !world.same_object(&a.world, *x);
        let mut ids: BTreeSet<ObjectId> =
            a.ids.iter().copied().filter(|x| !exists(*x) || open(x) || wrong(x)).collect();
        // A guess that lies in one of the cells and isn't among what came was never there.
        let places = world.places();
        let came: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let guessed = world.open().things.keys().copied().filter(|&x| exists(x) && !a.ids.contains(&x));
        ids.extend(guessed.filter(|&x| places.cell(x).is_some_and(|c| covers(&came, &c))));
        // Nor was a mark that is no longer in the cell, or not yet.
        let gone = world.gone_in(&a.cells.iter().map(|(c, known)| (*c, known.within)).collect::<Vec<_>>());
        ids.extend(gone.into_iter().filter(|x| !woke.contains(x)));
        ids.extend(self.world.part_world_mut().expect("a part").arrivals_from(&a.world));

        let bound: Vec<ObjectId> = ids.iter().copied().filter(|&x| self.physics.has_body(x)).collect();
        if !bound.is_empty() {
            match self.physics.take_out(&bound) {
                // Something fixed that is a guess, with things on it that aren't among what came: they are guesses too, and fall
                // onto the real one.
                Err(PhysicsError::ReachNotClosed(_)) => {
                    let (fixed, moving): (Vec<_>, Vec<_>) = bound.iter().partition(|&&x| self.physics.is_static(x));
                    self.physics.take_out(&moving)?;
                    fixed.into_iter().try_for_each(|x| self.physics.remove_body(x))?;
                }
                done => done?,
            }
        }
        let bodies: Vec<ObjectId> = a.image.objects().filter(|x| ids.contains(x)).collect();
        // Whole groups come. A member that is here already and right means that its group is.
        let (part, _) = a.image.only(&bodies)?;
        let put = self.physics.put_in(&part)?;

        let w = self.world.part_world_mut().expect("a part");
        w.put_in(&a.world, &ids).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        let mut here = w.here().clone();
        // The largest cells are here in any world, so the map doesn't name them.
        let small = |c: &CellKey| here.all_from().is_none_or(|from| c.level < from);
        let cells: Vec<_> = a.cells.iter().filter(|(c, _)| small(c)).collect();
        cells.into_iter().for_each(|&(c, known)| here.set(c, known));
        w.set_here(here);
        w.close_cells(&came);
        w.follow_open();
        if !a.woke {
            self.stand_as_came(&ids)?;
        }
        let w = self.world.part_world_mut().expect("a part");
        let missed: BTreeSet<ObjectId> = put.missed.iter().flat_map(|&(x, y)| [x, y]).collect();
        if a.woke {
            // They couldn't have met before. Now they do, and are pushed apart.
            self.physics.look_anew(missed)?;
            if let Some(before) = before {
                self.note_woken(a, &before);
            }
            return Ok(0);
        }
        w.mark_open(w.with_all_below(missed), a.at);
        Ok(put.missed.len() as u64)
    }

    /// Makes room for `a`, which replaces what is in its cells: all of that goes with its units, and whatever of `a` lies elsewhere
    /// here. What is left of a group that some of it was in stays as it is, and is open.
    fn clear_for(&mut self, a: &Arrival, woke: &BTreeSet<ObjectId>) -> Result<(), PhysicsError> {
        let w = self.world.part_world_mut().ok_or(PhysicsError::InvalidValue("a whole world"))?;
        let of: Vec<_> = a.cells.iter().map(|&(c, known)| (c, known.within)).collect();
        let mut named = w.things_in(&of);
        named.extend(w.gone_in(&of));
        named.extend(a.ids.iter().copied().filter(|&x| w.store().exists(x)));
        named.retain(|x| !woke.contains(x));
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
        let came: BTreeMap<CellKey, bool> = of.iter().copied().collect();
        let lacks = lacks.filter(|c| !covers(&came, c)).map(|c| (c, a.at)).collect();
        let bodies: Vec<ObjectId> = units.iter().copied().filter(|&x| self.physics.has_body(x)).collect();
        let (moving, _) = self.physics.group_of(&bodies, false)?;
        let left: Vec<ObjectId> = moving.into_iter().filter(|x| !units.contains(x)).collect();
        // One by one: a group that isn't whole can't be taken out.
        bodies.iter().try_for_each(|&x| self.physics.remove_body(x))?;
        w.unload(named).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
        w.open_too(&Open { cells: lacks, ..Open::default() });
        w.mark_open(w.with_all_below(left.into_iter().chain(loose)), a.at);
        Ok(())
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
        let here = |l: &Look| match (at(l.bounds.lower), at(l.bounds.upper)) {
            (Some(lo), Some(hi)) => {
                world.here().around_but(lo, hi, &others).is_here() || self.cells.arrivals.told(f, lo, hi)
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
        // Held by a hand that isn't here.
        let hand_missing = |c: &ClaimRow| !c.hand.is_none() && !world.store().exists(c.hand);
        from.extend(self.world.claims().iter().filter(|c| hand_missing(c)).map(|c| c.object));
        from.extend(world.open().things.keys().copied());
        let all = if from.is_empty() { Default::default() } else { self.physics.joined_to(&from, &looked) };
        self.cells.looked_out = out_there;
        if from.is_empty() {
            return;
        }
        let w = self.world.part_world_mut().expect("a part");
        w.mark_open(w.with_all_below(all), f);
        self.cell_counts.looked_out += out;
    }

    /// A player who fell into the void goes to where members arrive. If that isn't here, neither is their body from this frame on,
    /// as with anything that goes to a missing cell. What they held may have gone along, so it is open. Gives the faults.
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
        loop {
            let world = self.world.part_world().expect("a part");
            let going = world.would_go(ids.iter().copied());
            let bound: Vec<ObjectId> = going.into_iter().filter(|&x| self.physics.has_body(x)).collect();
            match self.physics.take_out(&bound) {
                Ok(()) => break,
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
        }
        // With the marks of what went there.
        let world = self.world.part_world().expect("a part");
        ids.extend(world.gone_in(going).into_iter().filter(|&x| world.went_from(x).is_some_and(|c| !here.has(&c))));
        let w = self.world.part_world_mut().expect("a part");
        w.unload(ids).map_err(|_| PhysicsError::InvalidValue("a part of another registry"))?;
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
        let mut beside = self.needed_beside(range, f)?;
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
                image: part,
                replaces: false,
                woke: false,
                own: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
