//! Which objects of a world a view has, in a domain with a range: the large ones from far away, small ones only near by; and which
//! of them came into it or left it so, with the cells of its lights and sounds: what the views tell whoever draws and sounds
//! ([`pe_seams::ViewPlaces`]).
//!
//! - **Everybody holds the whole domain.** A view has what would be in range of its player if they stood still where they are
//!   ([`Near`]): not what is worked out here, or small things would vanish beside whoever runs. It is this machine's matter alone:
//!   nothing of it is in the state or told to anybody.
//! - **What is in stays a cell longer than it takes to come in,** so nothing at the edge comes and goes.
//! - **Their own body, what their hands hold and all that hangs below** is always in, however small it is.
//! - **By what is there, not by what happened.** An object came or left with its place if the world had it at the last view and has
//!   it now, and only one of the two shows it. So a step that is stepped again tells nothing twice, and what is made or deleted is
//!   never among them.
//! - **They go into the view and out of it in portions** ([`crate::arriving`]). Until their turn the view leaves them as they are.
//! - **It costs what changed,** and as the player gets to another cell, the cells that this puts in or out and that hold anything:
//!   never what there is. Where much moves at once, the view is built anew from the cells that are near.
//! - Without a range, and as long as nobody is there to see it, a view has everything, and nothing is done for it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_seams::presence::{Centres, Going, Reach};
use pe_seams::{Frame, ObjectId, Pos, ViewObject, ViewObjects, ViewPlaces};
use pe_world::World;
use pe_world::components::Player;
use pe_world::places::{CELLS_PER_SIZE, Places};

use crate::arriving::{Arriving, Place, Portion, Thing, level_for};
use crate::world::{ViewChanged, WorldModel};

/// For how long the views name what came or left, s: until one of them is drawn, also by a machine that hangs a little.
const NAMED_S: f64 = 0.25;

/// Whom the views are for.
#[derive(Default)]
pub(crate) struct Eye {
    /// Where the player's body is, or was last; before they had one, where members arrive. `None` where that isn't known, or for
    /// nobody.
    pub at: Option<Pos>,
    /// How large they are, 1 for an ordinary player.
    pub scale: f64,
    /// Their body, and what their hands hold.
    pub own: Vec<ObjectId>,
}

#[derive(Default)]
pub(crate) struct ByPlace {
    arriving: Arriving,
    /// What the last view went by; `None`: it had everything.
    near: Option<Near>,
    /// What the last views put in or took out.
    lately: VecDeque<(Frame, Vec<ObjectId>)>,
    with_place: Arc<BTreeSet<ObjectId>>,
    cells: Arc<BTreeMap<ObjectId, CellKey>>,
    /// The most things that ever waited.
    pub most: usize,
    pub eye: Eye,
}

/// What is near a player, in one state of the world.
struct Near {
    places: Places,
    centres: Centres,
    /// How many cells next to theirs are in range on every side.
    around: u8,
    /// The things that are always in, with all that hangs below them.
    own: BTreeSet<ObjectId>,
    /// The things just past the range that are still in.
    stays: BTreeSet<ObjectId>,
}

#[derive(Clone, Copy, PartialEq)]
enum Far {
    InRange,
    /// In the one row of cells around it.
    JustPast,
    Away,
}

impl Near {
    /// What `w` has near `eye`, who had `was` near them; `None` where they have everything.
    fn new(w: &World, eye: &Eye, was: Option<&Near>) -> Option<Near> {
        // The cells that hold anything are only known where the state's root goes by them.
        let Reach::Cells(around) = w.sim_range() else { return None };
        let at = eye.at.filter(|_| w.goes_by_cell())?;
        let scale = if eye.scale.is_finite() && eye.scale > 0.0 { eye.scale } else { 1.0 };
        // Past the end of the space they keep the cells they had.
        let had = was.map(|n| &n.centres);
        let centres = Going { at, speed: 0.0, scale }.centres(had).or_else(|| had.cloned())?;
        let places = w.places();
        let own = eye.own.iter().filter_map(|x| places.home(*x)?.thing).collect();
        Some(Near { places, centres, around, own, stays: BTreeSet::new() })
    }

    fn far(&self, c: &CellKey) -> Far {
        let Some(at) = self.centres.at(c.level) else { return Far::Away };
        let cells = (0..3).map(|a| c.c[a].abs_diff(at.c[a])).max().unwrap_or(0);
        match cells.checked_sub(u128::from(self.around)) {
            None | Some(0) => Far::InRange,
            Some(1) => Far::JustPast,
            Some(_) => Far::Away,
        }
    }

    /// Whether `t`, a thing of this state, is theirs or hangs below something that is.
    fn is_own(&self, t: ObjectId) -> bool {
        !self.own.is_empty()
            && std::iter::successors(Some(t), |t| self.places.hangs_below(*t)).take(1024).any(|t| self.own.contains(&t))
    }

    /// Whether the view has `t`, a thing of this state.
    fn has(&self, t: ObjectId) -> bool {
        let Some(thing) = self.places.thing(t) else { return false };
        match self.far(&thing.cell) {
            Far::InRange => true,
            Far::JustPast => self.stays.contains(&t) || self.is_own(t),
            Far::Away => self.is_own(t),
        }
    }

    /// Whether the view has `x`, as far as this goes: what lies in no place is in.
    fn shows(&self, x: ObjectId) -> bool {
        self.places.home(x).and_then(|h| h.thing).is_none_or(|t| self.has(t))
    }

    /// Whether every cell of the level `l` in the cube `c` is in range.
    fn whole_in_range(&self, c: &CellKey, l: i32) -> bool {
        let r = i128::from(self.around);
        let span = cells_along(c, l);
        self.centres.at(l).is_some_and(|m| (0..3).all(|a| span[a].0 >= m.c[a] - r && span[a].1 <= m.c[a] + r))
    }

    /// Whether every one of them is past the row of cells around the range.
    fn whole_away(&self, c: &CellKey, l: i32) -> bool {
        let r = i128::from(self.around) + 1;
        let span = cells_along(c, l);
        self.centres.at(l).is_none_or(|m| (0..3).any(|a| span[a].1 < m.c[a] - r || span[a].0 > m.c[a] + r))
    }

    /// All that is near in `w`, in id order. It costs that and what lies in no place, never what there is.
    fn all(&self, w: &World) -> Vec<ObjectId> {
        let floor = self.centres.floor();
        let meets = |c: &CellKey| c.level > MAX_LEVEL || (floor..=c.level).any(|l| !self.whole_away(c, l));
        let now = w.cells_now();
        let cells = now.cells_for(&meets, &|c| self.far(c) != Far::Away);
        let things = now.things_in(&cells.into_iter().map(|c| (c, false)).collect::<Vec<_>>());
        let mut out: BTreeSet<ObjectId> = self.places.nowhere().collect();
        for t in things.into_iter().filter(|t| self.has(*t)) {
            out.extend(self.parts(w, t));
        }
        let (mut own, mut next) = (BTreeSet::new(), self.own.iter().copied().collect::<Vec<_>>());
        while let Some(x) = next.pop() {
            if own.insert(x) {
                next.extend(w.store().children(x));
            }
        }
        out.extend(own.into_iter().filter(|x| self.shows(*x)));
        out.into_iter().collect()
    }

    /// The things of `w` that lie in a cell which is farther or nearer for one of the two than for the other.
    fn elsewhere_than(&self, was: &Near, w: &World) -> BTreeSet<ObjectId> {
        if self.centres == was.centres && self.around == was.around {
            return BTreeSet::new();
        }
        let floor = self.centres.floor().min(was.centres.floor());
        let differ = |level: &i32| self.around != was.around || self.centres.at(*level) != was.centres.at(*level);
        let levels: Vec<i32> = (floor..=MAX_LEVEL).filter(differ).collect();
        let meets = |c: &CellKey| {
            if c.level > MAX_LEVEL {
                return true;
            }
            levels.iter().take_while(|l| **l <= c.level).any(|&l| {
                let inside = |n: &Near| n.whole_in_range(c, l);
                let apart = |n: &Near| n.whole_away(c, l);
                !(inside(self) && inside(was) || apart(self) && apart(was))
            })
        };
        let now = w.cells_now();
        let cells = now.cells_for(&meets, &|c| self.far(c) != was.far(c));
        now.things_in(&cells.into_iter().map(|c| (c, false)).collect::<Vec<_>>())
    }

    /// What the view has of `w` now and hadn't in `was`, and the other way round, of what is there in both states; with `true` for
    /// what came. Notes what stays though it is past the range.
    fn follow(&mut self, was: &Near, w: &World) -> BTreeMap<ObjectId, bool> {
        let mut look = self.elsewhere_than(was, w);
        self.stays.clone_from(&was.stays);
        let (homes, things) = self.places.differ(&was.places);
        let mut tops: Vec<ObjectId> = self.own.symmetric_difference(&was.own).copied().collect();
        for t in things {
            // What hangs below something else than before may be theirs now, or no more, with all below it.
            if self.places.hangs_below(t) != was.places.hangs_below(t) {
                tops.push(t);
            }
            look.insert(t);
        }
        let mut seen = BTreeSet::new();
        while let Some(x) = tops.pop() {
            if seen.insert(x) {
                look.extend(self.places.home(x).and_then(|h| h.thing));
                tops.extend(w.store().children(x));
            }
        }
        let mut out = BTreeMap::new();
        for t in look {
            let had = was.has(t);
            let Some(thing) = self.places.thing(t) else {
                self.stays.remove(&t);
                continue;
            };
            if self.far(&thing.cell) == Far::JustPast && (had || self.is_own(t)) {
                self.stays.insert(t);
            } else {
                self.stays.remove(&t);
            }
            let has = self.has(t);
            if has != had && was.places.thing(t).is_some() {
                out.extend(self.parts(w, t).into_iter().map(|x| (x, has)));
            }
        }
        // Those that were part of something else before.
        for x in homes {
            let of = |n: &Near| n.places.home(x).map(|h| h.thing);
            match (of(was), of(self)) {
                (Some(_), Some(_)) if was.shows(x) != self.shows(x) => _ = out.insert(x, self.shows(x)),
                _ => _ = out.remove(&x),
            }
        }
        out
    }

    /// `t`, a thing of `w`, with all that is a part of it.
    fn parts(&self, w: &World, t: ObjectId) -> Vec<ObjectId> {
        let (mut out, mut next) = (Vec::new(), vec![t]);
        while let Some(x) = next.pop() {
            if self.places.home(x).is_some_and(|h| h.thing == Some(t)) {
                out.push(x);
                next.extend(w.store().children(x));
            }
        }
        out
    }

    /// `ids` by the things they are parts of, each with only those parts.
    fn things(&self, w: &World, ids: impl IntoIterator<Item = ObjectId>) -> Vec<Thing> {
        let mut by: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
        for x in ids {
            by.entry(self.places.home(x).and_then(|h| h.thing).unwrap_or(x)).or_default().push(x);
        }
        let of = |(id, parts)| {
            let thing = self.places.thing(id);
            let pos = thing.and_then(|t| Some(t.at.as_ref()?.pos));
            // Its cell is that many times as wide as it is large. A player is told of at once, whatever else waits.
            let wide =
                thing.filter(|t| t.cell.level < MAX_LEVEL && !w.store().has::<Player>(id)).and_then(|t| t.cell.size());
            let reach = pos.and(wide).map_or(f64::INFINITY, |wide| wide / CELLS_PER_SIZE);
            Thing { id, parts, pos: pos.unwrap_or(Pos::ORIGIN), reach }
        };
        by.into_iter().map(of).collect()
    }
}

impl ByPlace {
    pub fn new(limit: Option<Portion>) -> ByPlace {
        ByPlace { arriving: Arriving::new(limit), ..ByPlace::default() }
    }

    /// Whether the views have to leave `x` as it is.
    pub fn waits(&self, x: ObjectId) -> bool {
        !self.arriving.is_empty() && self.arriving.waits(x)
    }

    /// Whether `x` is near enough to be in the view ([`Near`]).
    pub fn shows(&self, x: ObjectId) -> bool {
        self.near.as_ref().is_none_or(|n| n.shows(x))
    }

    /// All that is near enough to be in a view of `world`, in id order; `None` where the view has everything.
    pub fn all<W: WorldModel>(&self, world: &W) -> Option<Vec<ObjectId>> {
        Some(self.near.as_ref()?.all(world.pe_world()?))
    }

    /// Before a view of `now`: finds what came and left since the last one, takes what waits out of `changed`, and puts in those
    /// whose turn it is. Gives how many those are; `None` where the view has to be built whole, since it goes by a range and the last
    /// one didn't, or the other way round. Where it isn't known what changed, `awake` are those that may move.
    pub fn sort<W: WorldModel>(
        &mut self,
        world: &W,
        changed: Option<&mut ViewChanged>,
        awake: impl FnOnce() -> Vec<ObjectId>,
        (now, hz): (Frame, u32),
    ) -> Option<usize> {
        let was = self.near.take();
        let w = world.pe_world();
        let near = w.and_then(|w| Near::new(w, &self.eye, was.as_ref()));
        let (was, mut near, w) = match (was, near, w) {
            (Some(was), Some(near), Some(w)) => (was, near, w),
            (None, None, _) => return Some(0),
            (_, near, _) => {
                // Nobody saw the last one, or it had everything, or this one has: nothing waits, and nothing fades.
                self.near = near;
                self.arriving.all();
                self.lately.clear();
                self.with_place = Arc::default();
                return None;
            }
        };
        let named = now.0.saturating_sub((NAMED_S * f64::from(hz)).ceil() as u64);
        let before = self.lately.len();
        while self.lately.front().is_some_and(|(at, _)| at.0 < named) {
            self.lately.pop_front();
        }
        let mut renamed = self.lately.len() != before;
        let turned = near.follow(&was, w);
        self.arriving.go_by(level_for(self.eye.scale));
        if !self.arriving.is_empty() {
            // What is otherwise than it was waits no longer, unless it came or left just now.
            let waits = |x: &ObjectId| !turned.contains_key(x) && self.arriving.waits(*x);
            let at_once: Vec<ObjectId> = match changed.as_deref() {
                Some(c) => c.any.iter().chain(&c.moved).copied().filter(waits).collect(),
                None => awake().into_iter().filter(waits).collect(),
            };
            at_once.into_iter().for_each(|x| self.arriving.now(x));
        }
        let level = level_for(self.eye.scale);
        for goes in [true, false] {
            let ids: Vec<ObjectId> = turned.iter().filter(|(_, came)| **came != goes).map(|(x, _)| *x).collect();
            if !ids.is_empty() {
                let place = Arc::new(Place::at(level, near.things(w, ids)));
                if goes { self.arriving.goes(place) } else { self.arriving.comes(place) }
            }
        }
        self.near = Some(near);
        self.most = self.most.max(self.arriving.len());
        let taken = self.eye.at.map_or_else(Vec::new, |eye| self.arriving.take(eye));
        if let Some(c) = changed {
            c.any.retain(|x| !self.waits(*x));
            c.any.extend_from_slice(&taken);
            c.any.sort_unstable();
            c.any.dedup();
            c.moved.retain(|x| !self.waits(*x) && taken.binary_search(x).is_err());
        }
        let count = taken.len();
        // What was deleted as it waited didn't go with its place.
        let with_place: Vec<ObjectId> = taken.into_iter().filter(|x| world.place_in_view(*x).is_some()).collect();
        if !with_place.is_empty() {
            self.lately.push_back((now, with_place));
            renamed = true;
        }
        if renamed {
            self.with_place = Arc::new(self.lately.iter().flat_map(|(_, ids)| ids).copied().collect());
        }
        Some(count)
    }

    /// The whole list `all` as a view has it: without what is too far away and those whose turn to come is still ahead, and with those
    /// that `last` has and whose turn to go is.
    pub fn as_shown(&self, mut all: Vec<ViewObject>, last: &ViewObjects) -> Vec<ViewObject> {
        if self.near.is_some() {
            all.retain(|o| self.shows(o.id));
        }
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
    pub fn cells_of(&mut self, ids: &[ObjectId], built: &[ViewObject]) {
        let Some(near) = &self.near else { return self.no_cells() };
        if !built.iter().any(lit) && (self.cells.is_empty() || !ids.iter().any(|x| self.cells.contains_key(x))) {
            return;
        }
        let mut built = built.iter().peekable();
        for id in ids {
            let cell = built.next_if(|o| o.id == *id).filter(|o| lit(o)).and_then(|_| near.places.cell(*id));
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
    pub fn all_cells(&mut self, built: &[ViewObject]) {
        let Some(near) = &self.near else { return self.no_cells() };
        // What waits to go may be elsewhere by now: it keeps the cell it had, as in [`Self::cells_of`].
        let cell = |x: ObjectId| if self.waits(x) { self.cells.get(&x).copied() } else { near.places.cell(x) };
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

    /// What a view says of it; `None` where it has everything.
    pub fn told(&self) -> Option<ViewPlaces> {
        let (near, me) = self.near.as_ref().zip(self.eye.at)?;
        let (cells, with_place) = (self.cells.clone(), self.with_place.clone());
        Some(ViewPlaces { me, ranged: true, around: u32::from(near.around), cells, with_place })
    }
}

/// The first and the last cell of the level `l`, which isn't above its own, in the cube `c` along each axis.
fn cells_along(c: &CellKey, l: i32) -> [(i128, i128); 3] {
    let up = (c.level - l) as u32;
    c.c.map(|k| (k << up, (k << up) | ((1i128 << up) - 1)))
}

fn lit(o: &ViewObject) -> bool {
    o.light.is_some() || o.sound.is_some()
}
