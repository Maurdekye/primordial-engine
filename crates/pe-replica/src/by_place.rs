//! Which objects of a world a view has, in a domain with a range: the large ones from far away, small ones only near by; and which
//! of them came into it or left it so, with the cells of its lights and sounds: what the views tell whoever draws and sounds
//! ([`pe_seams::ViewPlaces`]).
//!
//! - **Everybody holds the whole domain.** A view has what looks at least as wide to its player as the domain's angle says, across its whole width
//!   ([`Places::width`]), and what this machine works out for them: whatever is drawn moves. It is this machine's matter alone:
//!   nothing of it is in the state or told to anybody.
//! - **A thing comes in at 105 % of the angle and goes at the angle itself,** so nothing at the limit comes and goes.
//! - **Their own body, what their hands hold and all that hangs below** is always in, however small it is.
//! - **By what is there, not by what happened.** An object came or left with its place if the world had it at the last view and has
//!   it now, and only one of the two shows it. So a step that is stepped again tells nothing twice, and what is made or deleted is
//!   never among them.
//! - **They go into the view and out of it in portions** ([`crate::arriving`]). Until their turn the view leaves them as they are.
//! - **It costs what changed,** what lies in the cells that come into the player's range or leave it, and as they walk the few things whose limit they come near: each thing says how far
//!   they can go before it has to be looked at again. Never what there is, but for once as they come into a domain.
//! - Without an angle, and as long as nobody is there to see it, a view has everything, and nothing is done for it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_seams::presence::{Going, ORDINARY, Reach};
use pe_seams::{Frame, MemberKey, ObjectId, Pos, ViewObject, ViewObjects, ViewPlaces};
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
    /// Who they are: only what this machine works out for them is in. `None` for nobody.
    pub me: Option<MemberKey>,
}

impl Eye {
    fn scale(&self) -> f64 {
        if self.scale.is_finite() && self.scale > 0.0 { self.scale } else { 1.0 }
    }
}

/// So many cells that nothing is ever at the end of them.
const FAR_AROUND: u32 = 1 << 20;
/// How much larger than the angle something looks as it comes in: 105 %.
const COMES_IN: f64 = 1.05;

/// Whole millimetres, rounded down: rather looked at too soon.
fn millimetres(m: f64) -> u64 {
    (m * 1_000.0) as u64
}

#[derive(Default)]
pub(crate) struct ByPlace {
    arriving: Arriving,
    /// What the last view went by; `None`: it had everything.
    near: Option<Near>,
    is_ranged: bool,
    /// What the last views put in or took out.
    lately: VecDeque<(Frame, Vec<ObjectId>)>,
    with_place: Arc<BTreeSet<ObjectId>>,
    cells: Arc<BTreeMap<ObjectId, CellKey>>,
    /// [`ViewPlaces::ends`], for the same objects.
    ends: Arc<BTreeMap<ObjectId, f32>>,
    /// The most things that ever waited.
    pub most: usize,
    pub eye: Eye,
}

/// What is near a player, in one state of the world.
struct Near {
    places: Places,
    /// Which cells are worked out here for them, on every level; before they signed any, those that they'd have if they stood still where they are.
    here: Here,
    /// Where they are, and how far they have gone since this began, m.
    at: Pos,
    gone: f64,
    /// The angle under which something is no longer drawn, thousandths of a degree across its whole width.
    angle: u32,
    /// The things that are always in, with all that hangs below them.
    own: BTreeSet<ObjectId>,
    /// All others that are in.
    seen: BTreeSet<ObjectId>,
    /// How far they have to have gone, mm, before each thing may come in or go: so whoever stands still looks at none that doesn't move, and whoever walks only at what is near the limit.
    due: BTreeSet<(u64, ObjectId)>,
    when: BTreeMap<ObjectId, u64>,
}

/// The cells whose things are worked out here.
#[derive(Clone, PartialEq)]
enum Here {
    All,
    /// From this level up, on each from the lowest to the highest coordinates.
    Cells(i32, Vec<([i128; 3], [i128; 3])>),
}

impl Here {
    /// Those of `me` in `w`, who is at `at`; `None` where that is no place.
    fn of(w: &World, me: Option<&MemberKey>, at: Pos, scale: f64) -> Option<Here> {
        let all = w.presences();
        if let Some(range) = me.and_then(|m| all.range(m)) {
            if range.is_everywhere() {
                return Some(Here::All);
            }
            let spans = (range.floor()..=MAX_LEVEL).map(|l| range.span(l)).collect::<Option<Vec<_>>>()?;
            return Some(Here::Cells(range.floor(), spans));
        }
        let Reach::Cells(around) = w.sim_range() else { return Some(Here::All) };
        let centres = Going { at, speed: 0.0, scale }.centres(None)?;
        let around = i128::from(around);
        let on = |l| centres.at(l).map(|c| (c.c.map(|x| x - around), c.c.map(|x| x + around)));
        Some(Here::Cells(centres.floor(), (centres.floor()..=MAX_LEVEL).map(on).collect::<Option<Vec<_>>>()?))
    }

    fn on(&self, level: i32) -> Option<&([i128; 3], [i128; 3])> {
        let Here::Cells(floor, spans) = self else { return None };
        spans.get(usize::try_from(level.checked_sub(*floor)?).ok()?)
    }

    fn holds(&self, c: &CellKey) -> bool {
        self.all_in(c, c.level)
    }

    /// Whether every cell of the level `l` in the cube `c` is among them.
    fn all_in(&self, c: &CellKey, l: i32) -> bool {
        let span = cells_along(c, l);
        *self == Here::All
            || self.on(l).is_some_and(|(lo, hi)| (0..3).all(|a| span[a].0 >= lo[a] && span[a].1 <= hi[a]))
    }

    /// Whether none of them is.
    fn none_in(&self, c: &CellKey, l: i32) -> bool {
        let span = cells_along(c, l);
        *self != Here::All && self.on(l).is_none_or(|(lo, hi)| (0..3).any(|a| span[a].1 < lo[a] || span[a].0 > hi[a]))
    }

    fn floor(&self) -> i32 {
        match self {
            Here::All => pe_core::coords::MIN_LEVEL,
            Here::Cells(floor, _) => *floor,
        }
    }

    /// The things of `w` that lie in a cell which only one of the two has. It costs the cubes at the ends of the two and what lies there.
    fn others(&self, was: &Here, w: &World) -> BTreeSet<ObjectId> {
        if self == was {
            return BTreeSet::new();
        }
        let floor = self.floor().min(was.floor());
        let differ = |level: &i32| self.on(*level) != was.on(*level) || (*self == Here::All) != (*was == Here::All);
        let levels: Vec<i32> = (floor..=MAX_LEVEL).filter(differ).collect();
        let meets = |c: &CellKey| {
            c.level > MAX_LEVEL
                || levels
                    .iter()
                    .take_while(|l| **l <= c.level)
                    .any(|&l| !(self.all_in(c, l) && was.all_in(c, l) || self.none_in(c, l) && was.none_in(c, l)))
        };
        let now = w.cells_now();
        let cells = now.cells_for(&meets, &|c| self.holds(c) != was.holds(c));
        now.things_in(&cells.into_iter().map(|c| (c, false)).collect::<Vec<_>>())
    }
}

impl Near {
    /// What `w` has near `eye`; `None` where they have everything. It costs all there is, once.
    fn new(w: &World, eye: &Eye) -> Option<Near> {
        // The cells that hold anything are only known where the state's root goes by them.
        let at = eye.at.filter(|_| w.goes_by_cell())?;
        let angle = w.drawn_from()?;
        let here = Here::of(w, eye.me.as_ref(), at, eye.scale())?;
        let (seen, due, when) = Default::default();
        let mut near = Near { places: w.places(), here, at, gone: 0.0, angle, own: BTreeSet::new(), seen, due, when };
        near.own = near.own_of(eye);
        let all: Vec<ObjectId> = near.places.things().collect();
        all.into_iter().for_each(|t| near.look(w, t));
        Some(near)
    }

    fn own_of(&self, eye: &Eye) -> BTreeSet<ObjectId> {
        eye.own.iter().filter_map(|x| self.places.home(*x)?.thing).collect()
    }

    /// How far away something so wide is no longer drawn, m.
    fn limit(&self, width: f64) -> f64 {
        width / (f64::from(self.angle) / 1_000.0).to_radians()
    }

    /// How far from the player a lamp or a sound `x` is out: before its thing goes, wherever in that it is.
    fn out_at(&self, w: &World, x: ObjectId) -> Option<f32> {
        let width = self.places.width(w, self.places.home(x)?.thing?);
        Some((self.limit(width) / COMES_IN - width / 2.0).max(0.0) as f32)
    }

    /// Looks whether `t` is in now, and notes when it has to be looked at again.
    fn look(&mut self, w: &World, t: ObjectId) {
        if let Some(at) = self.when.remove(&t) {
            self.due.remove(&(at, t));
        }
        let Some((is, for_m)) = self.is_seen(w, t) else {
            self.seen.remove(&t);
            return;
        };
        if is {
            self.seen.insert(t);
        } else {
            self.seen.remove(&t);
        }
        if for_m.is_finite() {
            let at = millimetres(self.gone + for_m.max(0.0));
            self.when.insert(t, at);
            self.due.insert((at, t));
        }
    }

    /// Whether `t` is in, by its angle and by whether this machine works out what lies there; and how far the player can go before that may be otherwise. It comes in at 105 % of the angle and goes at the
    /// angle itself, so nothing at the limit comes and goes. `None` for no such thing.
    fn is_seen(&self, w: &World, t: ObjectId) -> Option<(bool, f64)> {
        let thing = self.places.thing(t)?;
        // Whatever comes into their range or leaves it is looked at then.
        if !self.here.holds(&thing.cell) {
            return Some((false, f64::INFINITY));
        }
        let Some(at) = thing.at.as_ref() else { return Some((true, f64::INFINITY)) };
        let far = self.at.dist2(&at.pos).sqrt();
        let (least, most) = self.places.width_between(w, t).map(|(a, b)| (self.limit(a), self.limit(b)))?;
        if far <= least / COMES_IN {
            return Some((true, least - far));
        }
        if far > most {
            return Some((false, far - most / COMES_IN));
        }
        let limit = self.limit(self.places.width(w, t));
        let is = far <= if self.seen.contains(&t) { limit } else { limit / COMES_IN };
        Some((is, if is { limit - far } else { far - limit / COMES_IN }))
    }

    /// Whether `t`, a thing of this state, is theirs or hangs below something that is.
    fn is_own(&self, t: ObjectId) -> bool {
        !self.own.is_empty()
            && std::iter::successors(Some(t), |t| self.places.hangs_below(*t)).take(1024).any(|t| self.own.contains(&t))
    }

    /// Whether the view has `t`, a thing of this state.
    fn has(&self, t: ObjectId) -> bool {
        self.seen.contains(&t) || self.places.thing(t).is_some() && self.is_own(t)
    }

    /// Whether the view has `x`, as far as this goes: what lies in no place is in.
    fn shows(&self, x: ObjectId) -> bool {
        self.places.home(x).and_then(|h| h.thing).is_none_or(|t| self.has(t))
    }

    /// All that is near in `w`, in id order. It costs that and what lies in no place.
    fn all(&self, w: &World) -> Vec<ObjectId> {
        let mut out: BTreeSet<ObjectId> = self.places.nowhere().collect();
        for t in &self.seen {
            out.extend(self.parts(w, *t));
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

    /// Goes on to `w`, seen by `eye`. What the view has of it now and hadn't before, and the other way round, of what is there in both states; with `true` for what came. `None` where it has to be
    /// begun anew: they have everything now, or the angle is another.
    ///
    /// It costs what changed, what came into their range or left it, and on foot the things whose limit they come near.
    fn follow(&mut self, w: &World, eye: &Eye) -> Option<BTreeMap<ObjectId, bool>> {
        let at = eye.at.filter(|_| w.goes_by_cell() && w.drawn_from() == Some(self.angle))?;
        // Past the end of the space they keep the cells they had.
        let here = Here::of(w, eye.me.as_ref(), at, eye.scale()).unwrap_or_else(|| self.here.clone());
        let mut look = here.others(&self.here, w);
        self.here = here;
        self.gone += self.at.dist2(&at).sqrt();
        self.at = at;
        let upto = (millimetres(self.gone), ObjectId::from_u128(u128::MAX));
        look.extend(self.due.range(..=upto).map(|(_, t)| *t));

        let was = std::mem::replace(&mut self.places, w.places());
        let own = self.own_of(eye);
        let had_own = std::mem::replace(&mut self.own, own);
        let was_own = |t: ObjectId| {
            !had_own.is_empty()
                && std::iter::successors(Some(t), |t| was.hangs_below(*t)).take(1024).any(|t| had_own.contains(&t))
        };
        let (homes, things) = self.places.differ(&was);
        let mut tops: Vec<ObjectId> = self.own.symmetric_difference(&had_own).copied().collect();
        for t in things {
            // What hangs below something else than before may be theirs now, or no more, with all below it.
            if self.places.hangs_below(t) != was.hangs_below(t) {
                tops.push(t);
            }
            look.insert(t);
        }
        // How far one of its parts reaches says how wide a thing is.
        look.extend(homes.iter().filter_map(|x| self.places.home(*x)?.thing));
        let mut found = BTreeSet::new();
        while let Some(x) = tops.pop() {
            if found.insert(x) {
                look.extend(self.places.home(x).and_then(|h| h.thing));
                tops.extend(w.store().children(x));
            }
        }
        // As it was, for those that a part of something else belongs to now.
        let of = |places: &Places, x: ObjectId| places.home(x).map(|h| h.thing);
        let had_shown: BTreeMap<ObjectId, bool> = homes
            .iter()
            .filter_map(|x| {
                let t = of(&was, *x)?;
                Some((*x, t.is_none_or(|t| self.seen.contains(&t) || was_own(t))))
            })
            .collect();
        let mut out = BTreeMap::new();
        for t in look {
            let had = self.seen.contains(&t) || was_own(t);
            self.look(w, t);
            let has = self.has(t);
            if has != had && self.places.thing(t).is_some() && was.thing(t).is_some() {
                out.extend(self.parts(w, t).into_iter().map(|x| (x, has)));
            }
        }
        // Those that were part of something else before.
        for x in homes {
            match (had_shown.get(&x), of(&self.places, x)) {
                (Some(had), Some(_)) if *had != self.shows(x) => _ = out.insert(x, self.shows(x)),
                _ => _ = out.remove(&x),
            }
        }
        Some(out)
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
        let followed = was.zip(w).and_then(|(mut near, w)| {
            let turned = near.follow(w, &self.eye)?;
            Some((near, turned, w))
        });
        let Some((near, turned, w)) = followed else {
            let had = self.is_ranged;
            self.near = w.and_then(|w| Near::new(w, &self.eye));
            self.is_ranged = self.near.is_some();
            if !had && !self.is_ranged {
                return Some(0);
            }
            // Nobody saw the last one, or it had everything, or this one has, or it goes by another angle: nothing waits, and nothing fades.
            self.arriving.all();
            self.lately.clear();
            self.with_place = Arc::default();
            return None;
        };
        let named = now.0.saturating_sub((NAMED_S * f64::from(hz)).ceil() as u64);
        let before = self.lately.len();
        while self.lately.front().is_some_and(|(at, _)| at.0 < named) {
            self.lately.pop_front();
        }
        let mut renamed = self.lately.len() != before;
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
    pub fn cells_of(&mut self, w: Option<&World>, ids: &[ObjectId], built: &[ViewObject]) {
        let Some(near) = &self.near else { return self.no_cells() };
        if !built.iter().any(lit) && (self.cells.is_empty() || !ids.iter().any(|x| self.cells.contains_key(x))) {
            return;
        }
        let mut built = built.iter().peekable();
        for id in ids {
            let cell = built.next_if(|o| o.id == *id).filter(|o| lit(o)).and_then(|_| near.places.cell(*id));
            let end = cell.and_then(|_| near.out_at(w?, *id));
            if self.ends.get(id) != end.as_ref() {
                let ends = Arc::make_mut(&mut self.ends);
                match end {
                    Some(e) => _ = ends.insert(*id, e),
                    None => _ = ends.remove(id),
                }
            }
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
        let Some(near) = &self.near else { return self.no_cells() };
        // What waits to go may be elsewhere by now: it keeps the cell it had, as in [`Self::cells_of`].
        let cell = |x: ObjectId| if self.waits(x) { self.cells.get(&x).copied() } else { near.places.cell(x) };
        let cells: BTreeMap<_, _> = built.iter().filter(|o| lit(o)).filter_map(|o| Some((o.id, cell(o.id)?))).collect();
        let end = |x: ObjectId| if self.waits(x) { self.ends.get(&x).copied() } else { near.out_at(w?, x) };
        let ends: BTreeMap<_, _> = cells.keys().filter_map(|x| Some((*x, end(*x)?))).collect();
        if *self.cells != cells {
            self.cells = Arc::new(cells);
        }
        if *self.ends != ends {
            self.ends = Arc::new(ends);
        }
    }

    fn no_cells(&mut self) {
        if !self.cells.is_empty() {
            (self.cells, self.ends) = (Arc::default(), Arc::default());
        }
    }

    /// What a view says of it; `None` where it has everything.
    pub fn told(&self) -> Option<ViewPlaces> {
        let (near, me) = self.near.as_ref().zip(self.eye.at)?;
        let (cells, ends, with_place) = (self.cells.clone(), self.ends.clone(), self.with_place.clone());
        // The cells of an ordinary size that they have on every side; nothing fades at the end of those where they have all.
        let around = near.here.on(ORDINARY).map_or(FAR_AROUND, |(lo, hi)| ((hi[0] - lo[0]) / 2) as u32);
        Some(ViewPlaces { me, ranged: true, around, cells, ends, with_place })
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
