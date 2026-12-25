//! Which objects of a view came into the world or left it with their place, and the cells of its lights and sounds: what the
//! views tell whoever draws and sounds ([`pe_seams::ViewPlaces`]).
//!
//! - **By what is there, not by what happened.** An object came with its place if the last view lacks it, the world has it, and
//!   some arrival brought it; it left so if the view has it, the world doesn't, and it was let go of with a cell. So a step that is
//!   stepped again tells nothing twice, and what is made or deleted is never among them.
//! - **They go into the view and out of it in portions** ([`crate::arriving`]). Until their turn the view leaves them as they are.
//! - **A world that is here whole has none of it,** and does nothing for it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_seams::presence::Reach;
use pe_seams::{Frame, ObjectId, Pos, ViewObject, ViewObjects, ViewPlaces};
use pe_world::World;
use pe_world::components::Player;
use pe_world::places::{CELLS_PER_SIZE, Places};

use crate::arriving::{Arriving, Place, Portion, Thing};
use crate::world::{ViewChanged, WorldModel};

/// For how long the views name what came or left, s: until one of them is drawn, also by a machine that hangs a little.
const NAMED_S: f64 = 0.25;
/// For how long what arrived may take to be in the world, s: it may have to be stepped beside the live history first.
const EXPECTED_S: u64 = 10;

#[derive(Default)]
pub(crate) struct ByPlace {
    arriving: Arriving,
    /// What each arrival brought, in id order, and when it came.
    expected: VecDeque<(Frame, Vec<ObjectId>)>,
    /// What was let go of since the last view, and the world it was in.
    left: Vec<(Before, BTreeSet<ObjectId>)>,
    /// What the last views put in or took out.
    lately: VecDeque<(Frame, Vec<ObjectId>)>,
    with_place: Arc<BTreeSet<ObjectId>>,
    cells: Arc<BTreeMap<ObjectId, CellKey>>,
    /// The most things that ever waited.
    pub most: usize,
    /// Where the player's body is, or was last: while they have none, what waits goes on waiting.
    pub eye: Option<Pos>,
}

/// Where everything belongs in a world, for when some of it is gone from there.
pub(crate) struct Before {
    places: Places,
    players: Vec<ObjectId>,
}

impl Before {
    pub fn of(w: &World) -> Before {
        Before { places: w.places(), players: w.store().iter::<Player>().map(|(x, _)| x).collect() }
    }
}

/// `ids` by the things they are parts of, each with only those parts.
fn things(Before { places, players }: &Before, ids: impl IntoIterator<Item = ObjectId>) -> Vec<Thing> {
    let mut by: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
    for x in ids {
        by.entry(places.home(x).and_then(|h| h.thing).unwrap_or(x)).or_default().push(x);
    }
    let of = |(id, parts)| {
        let thing = places.thing(id);
        let pos = thing.and_then(|t| Some(t.at.as_ref()?.pos));
        // Its cell is that many times as wide as it is large. A player is told of at once, whatever else waits.
        let wide = thing.filter(|t| t.cell.level < MAX_LEVEL && !players.contains(&id)).and_then(|t| t.cell.size());
        let reach = pos.and(wide).map_or(f64::INFINITY, |wide| wide / CELLS_PER_SIZE);
        Thing { id, parts, pos: pos.unwrap_or(Pos::ORIGIN), reach }
    };
    by.into_iter().map(of).collect()
}

impl ByPlace {
    pub fn new(limit: Option<Portion>) -> ByPlace {
        ByPlace { arriving: Arriving::new(limit), ..ByPlace::default() }
    }

    /// An arrival with `ids` came at `now`.
    pub fn arrives(&mut self, ids: impl Iterator<Item = ObjectId>, now: Frame) {
        self.expected.push_back((now, ids.collect()));
    }

    /// `went` were let go of, with a cell or because another state of it takes their place.
    pub fn leaves(&mut self, before: Before, went: BTreeSet<ObjectId>) {
        self.left.push((before, went));
    }

    /// Whether the views have to leave `x` as it is.
    pub fn waits(&self, x: ObjectId) -> bool {
        !self.arriving.is_empty() && self.arriving.waits(x)
    }

    /// Before a view of `now`, for a player at `eye` (`None`: for none, and nothing waits): finds what came and left since `last`,
    /// takes what waits out of `changed`, and puts in those whose turn it is. Gives how many those are. Where it isn't known what
    /// changed, `awake` are those that may move.
    pub fn sort<W: WorldModel>(
        &mut self,
        world: &W,
        last: &ViewObjects,
        changed: Option<&mut ViewChanged>,
        awake: impl FnOnce() -> Vec<ObjectId>,
        (now, hz): (Frame, u32),
        eye: Option<Pos>,
    ) -> usize {
        let Some(part) = world.part_world() else {
            self.expected.clear();
            return 0;
        };
        let oldest = now.0.saturating_sub(EXPECTED_S * u64::from(hz));
        while self.expected.front().is_some_and(|(at, _)| at.0 < oldest) {
            self.expected.pop_front();
        }
        let named = now.0.saturating_sub((NAMED_S * f64::from(hz)).ceil() as u64);
        let before = self.lately.len();
        while self.lately.front().is_some_and(|(at, _)| at.0 < named) {
            self.lately.pop_front();
        }
        let mut renamed = self.lately.len() != before;
        let left = std::mem::take(&mut self.left);
        let mut taken = Vec::new();
        if !(self.expected.is_empty() && left.is_empty() && self.arriving.is_empty()) {
            self.look(world, last, changed.as_deref(), awake, left, part);
            self.most = self.most.max(self.arriving.len());
            taken = match eye {
                Some(eye) => self.arriving.take(eye),
                None => self.arriving.all(),
            };
        }
        if let Some(c) = changed {
            c.any.retain(|x| !self.waits(*x));
            c.any.extend_from_slice(&taken);
            c.any.sort_unstable();
            c.any.dedup();
            c.moved.retain(|x| !self.waits(*x) && taken.binary_search(x).is_err());
        }
        let count = taken.len();
        if count > 0 {
            // A view has these now: one that is deleted and brought back is not told of again.
            self.expected.iter_mut().for_each(|(_, ids)| {
                ids.retain(|x| taken.binary_search(x).is_err() || world.place_in_view(*x).is_none());
            });
            self.expected.retain(|(_, ids)| !ids.is_empty());
            self.lately.push_back((now, taken));
            renamed = true;
        }
        if renamed {
            self.with_place = Arc::new(self.lately.iter().flat_map(|(_, ids)| ids).copied().collect());
        }
        count
    }

    /// Tells [`Arriving`] what came, what left and what waits no longer.
    fn look<W: WorldModel>(
        &mut self,
        world: &W,
        last: &ViewObjects,
        changed: Option<&ViewChanged>,
        awake: impl FnOnce() -> Vec<ObjectId>,
        left: Vec<(Before, BTreeSet<ObjectId>)>,
        part: &World,
    ) {
        let left_with = |x: ObjectId| left.iter().position(|(_, went)| went.contains(&x));
        let expected = &self.expected;
        let brought = |x: ObjectId| expected.iter().any(|(_, ids)| ids.binary_search(&x).is_ok());
        let is_here = |x: ObjectId| world.place_in_view(x).is_some();
        let (mut came, mut goes, mut at_once) =
            (BTreeSet::new(), BTreeMap::<usize, BTreeSet<ObjectId>>::new(), Vec::new());
        // `differs`: something of `x` did, so it waits no longer unless it came or left just now.
        let mut look = |x: ObjectId, differs: bool| {
            let waits = self.arriving.how_it_waits(x);
            let goes_already = waits.is_some_and(|(_, goes)| goes);
            let shown = waits.map_or_else(|| last.get(x).is_some(), |(seen, _)| seen);
            match (shown, is_here(x)) {
                (false, true) if waits.is_none() && brought(x) => _ = came.insert(x),
                (true, true) if goes_already && brought(x) => _ = came.insert(x),
                (_, false) if !goes_already && (shown || waits.is_some()) && left_with(x).is_some() => {
                    goes.entry(left_with(x).expect("just asked")).or_default().insert(x);
                }
                _ if waits.is_some() && differs => at_once.push(x),
                _ => {}
            }
        };
        match changed {
            Some(c) => c.any.iter().chain(&c.moved).for_each(|x| look(*x, true)),
            None => {
                expected.iter().flat_map(|(_, ids)| ids).for_each(|x| look(*x, false));
                left.iter().flat_map(|(_, went)| went).for_each(|x| look(*x, false));
                awake().into_iter().for_each(|x| look(x, true));
            }
        }
        if changed.is_none() {
            // Not once more in each of these views. Whatever is here by now is in one, or waits.
            self.expected.iter_mut().for_each(|(_, ids)| ids.retain(|x| !is_here(*x)));
            self.expected.retain(|(_, ids)| !ids.is_empty());
        }
        at_once.into_iter().for_each(|x| self.arriving.now(x));
        if !goes.is_empty() {
            let all = goes.into_iter().flat_map(|(n, ids)| things(&left[n].0, ids));
            self.arriving.goes(Arc::new(Place::of(all)));
        }
        if !came.is_empty() {
            self.arriving.comes(Arc::new(Place::of(things(&Before::of(part), came))));
        }
    }

    /// The whole list `all` as a view has it: without those whose turn to come is still ahead, and with those that `last` has and
    /// whose turn to go is.
    pub fn as_shown(&self, mut all: Vec<ViewObject>, last: &ViewObjects) -> Vec<ViewObject> {
        if self.arriving.is_empty() {
            return all;
        }
        all.retain(|o| !self.waits(o.id));
        all.extend(last.iter().filter(|o| self.waits(o.id)).cloned());
        all.sort_unstable_by_key(|o| o.id);
        all
    }

    /// Of the objects `ids` (in id order) the view now has `built`, in id order. It costs these, and a copy of the list where one of
    /// them is a light or a sound that lies in another cell than before. Where a thing gets a larger part or loses it, its lights
    /// that didn't change themselves keep the old cell until they are looked at in turn ([`crate::kept_view`]).
    pub fn cells_of(&mut self, w: Option<&World>, ids: &[ObjectId], built: &[ViewObject]) {
        let Some(w) = w else { return self.no_cells() };
        if !built.iter().any(lit) && (self.cells.is_empty() || !ids.iter().any(|x| self.cells.contains_key(x))) {
            return;
        }
        let places = w.places();
        let mut built = built.iter().peekable();
        for id in ids {
            let cell = built.next_if(|o| o.id == *id).filter(|o| lit(o)).and_then(|_| places.cell(*id));
            if self.cells.get(id) != cell.as_ref() {
                let cells = Arc::make_mut(&mut self.cells);
                match cell {
                    Some(c) => _ = cells.insert(*id, c),
                    None => _ = cells.remove(id),
                }
            }
        }
    }

    /// [`Self::cells_of`] for a view of which every object was built.
    pub fn all_cells(&mut self, w: Option<&World>, built: &[ViewObject]) {
        let Some(w) = w else { return self.no_cells() };
        let places = w.places();
        // What waits to go is no longer in the world: it keeps the cell it had, as in [`Self::cells_of`].
        let cell = |x: ObjectId| if self.waits(x) { self.cells.get(&x).copied() } else { places.cell(x) };
        let cells: BTreeMap<_, _> = built.iter().filter(|o| lit(o)).filter_map(|o| Some((o.id, cell(o.id)?))).collect();
        if *self.cells != cells {
            self.cells = Arc::new(cells);
        }
    }

    fn no_cells(&mut self) {
        if !self.cells.is_empty() {
            self.cells = Arc::default();
        }
    }

    /// What a view says of it; `None` where the world is here whole.
    pub fn told(&self, w: Option<&World>, eye: Option<Pos>) -> Option<ViewPlaces> {
        let w = w?;
        // Without a player here, or where everybody has everything, nothing is dimmed.
        let (me, around, cells) = match (eye, w.sim_range()) {
            (Some(me), Reach::Cells(n)) => (me, u32::from(n), self.cells.clone()),
            (me, _) => (me.unwrap_or(Pos::ORIGIN), 1, Arc::default()),
        };
        let ranged = w.sim_range() != Reach::Everything;
        Some(ViewPlaces { me, ranged, around, cells, with_place: self.with_place.clone() })
    }
}

fn lit(o: &ViewObject) -> bool {
    o.light.is_some() || o.sound.is_some()
}
