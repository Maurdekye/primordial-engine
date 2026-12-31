//! Which cell of the world each object lies in (world-model.md 3.5): what belongs together as one thing, how large a
//! thing is, and so the cell that holds it. The state's tree goes by it.
//!
//! **A thing** is an object with everything that is a part of it ([`thing_of`]). Its parts lie in its cell, wherever
//! they reach, so a car's wheels are never elsewhere than the car.
//!
//! **Its size** is the largest reach of its parts: how far a part's origin is from the thing's, and the part's own
//! radius beyond that. Its [`SimSize`] can make it count as larger, but only up to [`SimSize::MOST`]. Reaches are measured in the thing's own frame, so moving or turning it changes none of them.
//! Only the level of cells a reach calls for counts, and how many parts call for each, so a part that moves changes two
//! numbers.
//!
//! **What belongs to a player** is measured from the topmost object of it below their body or hand ([`measured_from`]):
//! neither how tall they stand nor how far they stretch a hand counts, or a wave would take them to other cells.
//!
//! **A sun** lies in the largest cells there are ([`is_sun`]), so it shines wherever one is.
//!
//! **The object with the domain's settings** lies in no cell ([`is_of_the_domain`]), as the templates don't: every part of a world
//! has it. What comes by itself below it has its own cell.
//!
//! **It follows the world** by comparing rows ([`pe_sim::KeptRows`]), as [`crate::near`] does, so it is right for any
//! copy of a world, whatever led there. It costs what moved or was regrouped, never what there is. Copies share what
//! they have in common, and two are compared at the cost of what differs.
//!
//! It is no state: all of it follows from the rows, and nothing of it is hashed, saved or sent.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, Pos, level_for_extent};
use pe_core::idmap::{ArcRow, Row};
use pe_core::{IdMap, MemberKey, ObjectId};
use pe_sim::transform::rotate;
use pe_sim::{Component, ComponentId, KeptRows, SimStore, Transform, WorldTransform};

use crate::by_object::ByObject;
use crate::components::ids::OF_THE_DOMAIN;
use crate::components::{
    Active, BuiltinMesh, Collider, Folder, Hand, Light, Name, OneThing, Player, Protection, Renderer, RigidBody,
    SimSize, light_kind, shape_kind,
};
use crate::follow::Touched;
use crate::switch::{has_own, off_in};
use crate::together::{Objects, PLAIN, is_of_the_domain, is_template, moves_freely, owner};
use crate::world::World;

/// A number for the rules here: what is one thing, how large it is and which cell that makes. It goes up with any change to
/// them, so that whoever wrote down cells by the old ones knows ([`crate::savelog::by_place`]). A test holds it to that.
pub const RULES: u16 = 4;

/// The plain rows ([`PLAIN`]) that all of this follows from, besides every other there is.
const READ: [ComponentId; 6] =
    [ComponentId::NODE, ComponentId::TRANSFORM, Active::ID, Name::ID, Protection::ID, SimSize::ID];

/// Whether it matters here that an object has a row of `c`, whatever the row says.
fn counts(c: ComponentId) -> bool {
    PLAIN.iter().all(|p| p.0 != c) || OF_THE_DOMAIN.contains(&c)
}

/// A thing's cell is at least this many times as wide as the thing is large.
pub const CELLS_PER_SIZE: f64 = 32.0;

/// Where an object belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Home {
    /// The thing it is a part of, itself if it is one. `None` for what has no place: no `Transform` at or above it, under a
    /// template folder, or with the domain's settings.
    pub thing: Option<ObjectId>,
    /// The level of cells its reach calls for; `None` if it has none, at the thing's origin and without a shape.
    reach: Option<i32>,
}

impl Row for Home {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// A thing as a whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Thing {
    /// The cell it lies in, with all its parts.
    pub cell: CellKey,
    /// What it has from above it, worked out: its place in the world; `None` past the end of the space,
    pub at: Option<WorldTransform>,
    /// who alone may edit it (7.8),
    pub protector: Option<MemberKey>,
    /// and whether something above it is switched off (3.2c). Whether it is itself, its own row says.
    pub off: bool,
    /// How many of its parts call for each level of cells; `None` for those that call for none.
    levels: BTreeMap<Option<i32>, u32>,
    /// The level that those of its parts call for which are here.
    level: i32,
    /// The thing it hangs below, if there is one: when that one moves, so does this one.
    outer: Option<ObjectId>,
    /// What it hangs on right below: that thing or a part of it.
    on: Option<ObjectId>,
}

impl ArcRow for Thing {
    type Sum = ();
    fn sum(&self) {}
}

/// How many more or fewer parts of a thing call for each level.
type Levels = BTreeMap<Option<i32>, i64>;

/// Where every object of a world belongs, and every thing's cell.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// The rows it stands for.
    kept: Option<KeptRows>,
    homes: IdMap<Home>,
    things: IdMap<Arc<Thing>>,
    /// The things that hang below each thing, whichever part they hang on.
    below: ByObject<ObjectId, ()>,
    /// The objects that lie in no cell.
    nowhere: IdMap<()>,
    /// Those with the name that marks where members arrive ([`crate::preset::ARRIVAL`]).
    arrivals: IdMap<()>,
    /// The levels of those things that can't be worked out from what is here ([`World::alone`]).
    alone: Arc<BTreeMap<ObjectId, i32>>,
}

thread_local! {
    static LOOKED: Cell<u64> = const { Cell::new(0) };
}

/// How many objects and things this thread has worked out so far, for tests that following costs what changed alone.
#[doc(hidden)]
pub fn looked() -> u64 {
    LOOKED.with(Cell::get)
}

/// The thing `x` is a part of, itself if it is one ([`crate::together`]); `None` under a template folder (every part of the
/// world has those at hand, to copy from), for what has the domain's settings, and for an object that has no place.
///
/// That the object is off, or something above it, changes nothing: a car that is switched off stays one thing, where it is.
pub(crate) fn thing_of(s: &SimStore, x: ObjectId) -> Option<ObjectId> {
    if is_template(s, x) {
        return None;
    }
    let thing = owner(s, x);
    if is_of_the_domain(s, thing) {
        return None;
    }
    (s.has::<Transform>(thing) || s.frame_of(thing).is_some()).then_some(thing)
}

/// An object's world pose: its own, or that of the first one above it with a `Transform`.
fn placed(s: &SimStore, x: ObjectId) -> Option<WorldTransform> {
    s.world_transform(x).or_else(|| s.world_transform(s.frame_of(x)?))
}

/// The smallest level whose cells a thing `size` metres large fits [`CELLS_PER_SIZE`] times; the largest there is for one
/// that is larger still, or has no finite size.
pub(crate) fn level_of(size: f64) -> Option<i32> {
    if size == 0.0 {
        return None;
    }
    let wide = size * CELLS_PER_SIZE;
    if wide < 1.0 {
        Some(level_for_extent(wide).unwrap_or(MIN_LEVEL))
    } else {
        Some(level_for_extent(wide).unwrap_or(MAX_LEVEL))
    }
}

/// How far a round thing, a capsule or a box with these half extents reaches from its middle.
fn radius(kind: u32, size: [f32; 3]) -> f64 {
    let [a, b, c] = size.map(|v| f64::from(v.abs()));
    match kind {
        shape_kind::SPHERE => a,
        shape_kind::CAPSULE => a + b,
        _ => (a * a + b * b + c * c).sqrt(),
    }
}

/// What is solid of an object, whether it is on or not: switching it takes nothing to another cell.
fn solid_radius(c: Option<&Collider>) -> f64 {
    c.map_or(0.0, |c| radius(c.kind, c.size))
}

/// What is drawn of an object, on or not, as its row says: a stored mesh's bytes aren't everywhere. A size that is no
/// number, which no row can have, counts as 0.
fn drawn_radius(r: Option<&Renderer>) -> f64 {
    drawn(r).map_or(0.0, |(kind, size)| radius(kind, size))
}

/// How far an object with these reaches from its middle, unscaled.
pub(crate) fn own_radius(solid: Option<&Collider>, drawn: Option<&Renderer>) -> f64 {
    solid_radius(solid).max(drawn_radius(drawn))
}

/// The shape and the half extents [`drawn_radius`] goes by.
fn drawn(r: Option<&Renderer>) -> Option<(u32, [f32; 3])> {
    let r = r.filter(|r| !r.mesh.is_none())?;
    let size = r.size.map(|v| if v.is_finite() { v } else { 0.0 });
    Some(match BuiltinMesh::named(&r.mesh) {
        Some(BuiltinMesh::Sphere) => (shape_kind::SPHERE, size),
        Some(BuiltinMesh::Capsule) => (shape_kind::CAPSULE, size),
        Some(BuiltinMesh::Flat) => (shape_kind::BOX, [size[0], size[1], 0.0]),
        Some(BuiltinMesh::Box) | None => (shape_kind::BOX, size),
    })
}

/// How far a shape at `at` reaches from its middle along each of the world's axes: a box as it is turned, anything round as
/// a ball around it.
fn along(kind: u32, size: [f32; 3], at: &WorldTransform) -> [f64; 3] {
    let scale = at.scale.map(|v| f64::from(v.abs()));
    if matches!(kind, shape_kind::SPHERE | shape_kind::CAPSULE) {
        return [radius(kind, size) * scale.iter().fold(0.0, |m: f64, v| m.max(*v)); 3];
    }
    let edges = [0, 1, 2].map(|i| {
        let mut edge = [0.0; 3];
        edge[i] = f64::from(size[i].abs()) * scale[i];
        rotate(at.rot, edge)
    });
    std::array::from_fn(|k| edges.iter().map(|e| e[k].abs()).sum())
}

/// How far `x`, a part of `from` ([`measured_from`]) or itself, reaches from the middle of that; infinite where that is no number.
///
/// Measured from the rows between the two and the scale of `from` alone, with `from` at the origin and unturned: the same
/// bits wherever it is and however it came there.
fn reaches(s: &SimStore, from: ObjectId, x: ObjectId) -> Option<f64> {
    // From `x` up. Of `from` and what is above it, the scale alone.
    let (mut steps, mut below) = (Vec::new(), true);
    for a in std::iter::successors(Some(x), |&a| s.parent(a)) {
        below &= a != from;
        if let Some(t) = s.get::<Transform>(a) {
            steps.push(if below { *t } else { Transform::IDENTITY.with_scale(t.scale) });
        }
    }
    let mut at = WorldTransform::root(&steps.pop()?)?;
    while let Some(t) = steps.pop() {
        let Some(next) = at.compose(&t) else { return Some(f64::INFINITY) };
        at = next;
    }
    let k = at.scale.iter().fold(0.0f64, |m, v| m.max(f64::from(v.abs())));
    let radius = own_radius(s.get(x), s.get(x)) * k;
    Some((at.pos - Pos::ORIGIN).length() + radius)
}

/// The level that this calls for.
fn reach(s: &SimStore, from: ObjectId, x: ObjectId) -> Option<i32> {
    level_of(reaches(s, from, x)?)
}

/// How tall an ordinary player is, m: as wide as that they count at least, or they would be gone before a crate is.
const TALL_M: f64 = 1.8;

/// The object that the reach of `x`, a part of `thing`, is measured from: the thing. Of what belongs to a player, the first
/// above `x`, or `x` itself, that hangs on their body or on a hand; `None` for the body and the hands themselves.
fn measured_from(s: &SimStore, thing: ObjectId, x: ObjectId) -> Option<ObjectId> {
    if !s.has::<Player>(thing) {
        return Some(thing);
    }
    let bare = |a: ObjectId| a == thing || s.has::<Hand>(a);
    let mut up = std::iter::successors(Some(x).filter(|&x| !bare(x)), |&a| s.parent(a));
    up.find(|&a| s.parent(a).is_none_or(bare))
}

fn directional(light: Option<&Light>) -> bool {
    light.is_some_and(|l| l.kind == light_kind::DIRECTIONAL)
}

/// Whether `x`, a thing, is a sun: a light that shines the same everywhere, so it must not go out when somebody walks away
/// (@xr-eng). Switched off or not makes no difference. Only for one that is a thing of its own with no body anywhere in it
/// (a folder may hold some): what touches a body is simulated wherever that is, so a lamp of this kind in a tower would
/// have everybody step the tower (@design-reviewer), and as a part of a house it would have everybody load the house.
pub(crate) fn is_sun<S: Objects>(s: &S, x: S::Id) -> bool {
    s.row::<Light, _>(x, |l| directional(Some(l))) == Some(true)
        && !has_own::<RigidBody, S>(s, x)
        && !has_own::<Folder, S>(s, x)
        && s.row::<OneThing, _>(x, |_| ()).is_none()
        && s.row::<Player, _>(x, |_| ()).is_none()
}

/// Where `x`, which there is, belongs.
fn home_of(s: &SimStore, x: ObjectId) -> Home {
    let thing = thing_of(s, x);
    if thing == Some(x) && is_sun(s, x) {
        return Home { thing, reach: Some(MAX_LEVEL) };
    }
    Home { thing, reach: thing.and_then(|t| reach(s, measured_from(s, t, x)?, x)) }
}

/// The things that `top` and what is below it make in `s`, but for those that move freely, and the longest side of the box,
/// along the world's axes, that holds all their parts ([`along`]).
pub(crate) fn spread(s: &SimStore, top: ObjectId) -> (BTreeSet<ObjectId>, f64) {
    let (mut things, mut low, mut high) = (BTreeSet::new(), [f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for x in s.subtree(top) {
        let Some(thing) = thing_of(s, x) else { continue };
        if moves_freely(s, thing) && thing != top {
            continue;
        }
        things.insert(thing);
        let Some(at) = placed(s, x) else { continue };
        let from = at.pos - Pos::ORIGIN;
        let shapes =
            [s.get::<Collider>(x).map(|c| (c.kind, c.size)), drawn(s.get(x)), Some((shape_kind::SPHERE, [0.0; 3]))];
        for (kind, size) in shapes.into_iter().flatten() {
            let half = along(kind, size, &at);
            low = std::array::from_fn(|i| low[i].min(from.0[i] - half[i]));
            high = std::array::from_fn(|i| high[i].max(from.0[i] + half[i]));
        }
    }
    (things, (0..3).map(|i| high[i] - low[i]).fold(0.0, f64::max))
}

impl Places {
    /// `w`'s, worked out anew.
    pub fn new(w: &World) -> Places {
        let mut places = Places::default();
        places.follow(w);
        places
    }

    /// Whether it stands for some state already.
    pub(crate) fn is_followed(&self) -> bool {
        self.kept.is_some()
    }

    /// Brings it to `w`'s state, which may be any state of any world.
    pub fn follow(&mut self, w: &World) {
        let s = &w.store;
        let (again, moved, named) = match &self.kept {
            // In a part: where each of those here belongs.
            None => (s.objects().collect(), BTreeSet::new(), s.iter::<Name>().map(|(x, _)| x).collect()),
            Some(kept) => {
                let (again, moved) = self.changed(s, kept);
                (again, moved, s.changed_rows(kept, Name::ID))
            }
        };
        let arrival = crate::components::BlobRef::of(crate::preset::ARRIVAL.as_bytes());
        for x in named {
            if s.get::<Name>(x).is_some_and(|n| n.text == arrival) {
                self.arrivals.insert(x, ());
            } else {
                self.arrivals.remove(&x);
            }
        }
        let mut things = self.rehome(s, &again);
        // Whatever hangs below something that moved has moved with it.
        let (mut stack, mut seen) = (Vec::from_iter(moved), BTreeSet::new());
        while let Some(t) = stack.pop() {
            if seen.insert(t) {
                things.entry(t).or_default();
                stack.extend(self.below.of(t).map(|(&b, ())| b));
            }
        }
        if !Arc::ptr_eq(&self.alone, &w.alone) {
            let was = std::mem::replace(&mut self.alone, Arc::clone(&w.alone));
            let other = |t: &&ObjectId| was.get(*t) != self.alone.get(*t);
            was.keys().chain(self.alone.keys()).filter(other).for_each(|&t| _ = things.entry(t).or_default());
        }
        let changed: Vec<_> = things.iter().filter_map(|(&t, parts)| Some((t, self.settle(s, t, parts)?))).collect();
        self.things.insert_all(changed);
        let plain = PLAIN.map(|p| p.0);
        let skip: Vec<ComponentId> = plain.into_iter().filter(|c| !READ.contains(c) && !counts(*c)).collect();
        self.kept = Some(s.keep_rows(&skip));
    }

    /// The objects whose home may be another than in `kept`, and the things that moved as they are.
    fn changed(&self, s: &SimStore, kept: &KeptRows) -> (BTreeSet<ObjectId>, BTreeSet<ObjectId>) {
        let mut t = Touched::new(s, kept);
        // With everything below them.
        let mut tops = t.rehung();
        let kind = |b: Option<&RigidBody>| b.filter(|b| b.active != 0).map(|b| b.kind);
        tops.extend(
            t.rows(RigidBody::ID)
                .into_iter()
                .filter(|&x| kind(kept.get::<RigidBody>(x)) != kind(s.get::<RigidBody>(x))),
        );
        // Of any other row than the plain ones only whether there is one: a hand's is written with every pose, and scripts write
        // thousands in a frame.
        for c in s.registry().iter().map(|d| d.id()).filter(|&c| counts(c)) {
            tops.extend(t.rows(c).into_iter().filter(|&x| kept.has(c, x) != s.get_raw(c, x).is_some()));
        }
        // Not one that only flickers.
        let suns = |x: &ObjectId| directional(kept.get::<Light>(*x)) != directional(s.get::<Light>(*x));
        tops.extend(t.rows(Light::ID).into_iter().filter(suns));
        let folder = |n: Option<&Name>| n.is_some_and(|n| crate::templates::is_folder_name_ref(&n.text));
        tops.extend(t.rows(Name::ID).into_iter().filter(|&x| folder(kept.get::<Name>(x)) != folder(s.get::<Name>(x))));
        for c in [Protection::ID, Active::ID] {
            tops.extend(t.rows(c));
        }
        let mut moved = BTreeSet::new();
        for x in t.rows(ComponentId::TRANSFORM) {
            // A thing that only moved or turned takes its parts along as they are.
            let same_size = match (kept.get::<Transform>(x), s.get::<Transform>(x)) {
                (Some(was), Some(now)) => was.scale == now.scale,
                _ => false,
            };
            if same_size && self.homes.get(&x).is_some_and(|h| h.thing == Some(x)) {
                moved.insert(x);
            } else {
                tops.push(x);
            }
        }
        let mut again = BTreeSet::new();
        let mut stack = tops;
        while let Some(x) = stack.pop() {
            if again.insert(x) {
                stack.extend(s.children(x));
            }
        }
        again.extend(t.rows(Collider::ID));
        again.extend(t.rows(Renderer::ID));
        moved.extend(t.rows(SimSize::ID).into_iter().filter(|x| self.things.contains_key(x)));
        (again, moved)
    }

    /// Works out where each of `again` belongs, those that are gone among them. The things that lost or got a part, with how
    /// many more or fewer of their parts call for each level now.
    fn rehome(&mut self, s: &SimStore, again: &BTreeSet<ObjectId>) -> BTreeMap<ObjectId, Levels> {
        let mut things: BTreeMap<ObjectId, Levels> = BTreeMap::new();
        for &x in again {
            LOOKED.with(|l| l.set(l.get() + 1));
            let was = self.homes.get(&x).copied();
            let now = s.exists(x).then(|| home_of(s, x));
            for (home, n) in [(was, -1), (now, 1)] {
                let Some((home, thing)) = home.and_then(|h| Some((h, h.thing?))) else { continue };
                *things.entry(thing).or_default().entry(home.reach).or_default() += n;
            }
            let is_nowhere = |h: Option<Home>| h.is_some_and(|h| h.thing.is_none());
            match (is_nowhere(was), is_nowhere(now)) {
                (false, true) => drop(self.nowhere.insert(x, ())),
                (true, false) => drop(self.nowhere.remove(&x)),
                _ => {}
            }
            match now {
                Some(now) if was != Some(now) => drop(self.homes.insert(x, now)),
                None => drop(self.homes.remove(&x)),
                Some(_) => {}
            }
        }
        things
    }

    /// Works out `t` as a whole, with `parts` more or fewer at each level: what to keep of it now, if it changed. Takes it out
    /// if it is a thing no more.
    fn settle(&mut self, s: &SimStore, t: ObjectId, parts: &Levels) -> Option<Arc<Thing>> {
        LOOKED.with(|l| l.set(l.get() + 1));
        let was = self.things.get(&t).cloned();
        let is = self.homes.get(&t).is_some_and(|h| h.thing == Some(t));
        let now = is.then(|| {
            let mut levels = was.as_ref().map_or_else(BTreeMap::new, |w| w.levels.clone());
            for (&level, &n) in parts {
                let left = i64::from(levels.get(&level).copied().unwrap_or(0)) + n;
                match u32::try_from(left).expect("no more parts taken out than there were") {
                    0 => levels.remove(&level),
                    left => levels.insert(level, left),
                };
            }
            self.whole(s, t, levels)
        });
        let outer = |t: Option<&Thing>| t.and_then(|t| t.outer);
        let (from, to) = (outer(was.as_deref()), outer(now.as_ref()));
        if from != to {
            if let Some(o) = from {
                self.below.remove(o, &t);
            }
            if let Some(o) = to {
                self.below.insert(o, t, ());
            }
        }
        if now.is_none() {
            self.things.remove(&t);
        }
        now.filter(|now| was.as_deref() != Some(now)).map(Arc::new)
    }

    /// `t`, a thing, whose parts call for `levels`.
    fn whole(&self, s: &SimStore, t: ObjectId, levels: BTreeMap<Option<i32>, u32>) -> Thing {
        // Every object of a world has the row (3.5). Without it, the size an ordinary player's things have.
        let own = level_of(s.get::<SimSize>(t).map_or(1.0, SimSize::counts_as));
        let level = levels.keys().next_back().copied().flatten().max(own).unwrap_or(MIN_LEVEL);
        let at = placed(s, t);
        // Moving and turning it, or what it hangs on, change nothing of how large it is.
        let real = self.alone.get(&t).copied().unwrap_or(level);
        Thing {
            // Past the end of the space, in the largest cell there is: it is told of everywhere.
            cell: at.and_then(|at| at.pos.cell(real)).unwrap_or(CellKey { level: MAX_LEVEL, c: [0; 3] }),
            at,
            protector: crate::apply::protector(s, t),
            off: s.parent(t).is_some_and(|p| off_in(s, p)),
            levels,
            level,
            outer: s.parent(t).and_then(|p| self.homes.get(&p)?.thing),
            on: s.parent(t),
        }
    }

    /// Whether what is kept of `x` is what working it out anew gives, for an object there is or was. Of a thing, not whether
    /// it counts its parts right ([`Self::counts`]).
    pub fn right(&self, w: &World, x: ObjectId) -> bool {
        let s = &w.store;
        let home = s.exists(x).then(|| home_of(s, x));
        let thing = home.is_some_and(|h| h.thing == Some(x));
        let kept = self.things.get(&x);
        self.home(x) == home
            && kept.is_some() == thing
            && kept.is_none_or(|k| **k == self.whole(s, x, k.levels.clone()))
    }

    /// Whether `t`, a thing with itself and `parts` in it and nothing else, counts them right.
    pub fn counts(&self, t: ObjectId, parts: &[ObjectId]) -> bool {
        let mut levels = BTreeMap::new();
        for level in parts.iter().chain([&t]).filter_map(|x| Some(self.homes.get(x)?.reach)) {
            *levels.entry(level).or_default() += 1;
        }
        self.things.get(&t).is_some_and(|k| k.levels == levels)
    }

    /// The first `most` objects after `after` (from the first with `None`), in order.
    pub fn after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        match after {
            Some(x) => self.homes.iter_after(x).map(|(&x, _)| x).take(most).collect(),
            None => self.homes.keys().copied().take(most).collect(),
        }
    }

    /// Where everything belongs, without the rows it follows from: nothing can follow on from it.
    pub(crate) fn without_rows(&self) -> Places {
        Places { homes: self.homes.clone(), things: self.things.clone(), ..Places::default() }
    }

    /// The objects that lie in no cell, in id order.
    pub fn nowhere(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.nowhere.keys().copied()
    }

    /// Those with the name that marks where members arrive, in id order.
    pub(crate) fn arrivals(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.arrivals.keys().copied()
    }

    /// Where `x` belongs; `None` for no such object.
    pub fn home(&self, x: ObjectId) -> Option<Home> {
        self.homes.get(&x).copied()
    }

    /// How many objects are one thing with `t`, itself among them; 0 unless it is a thing.
    pub(crate) fn parts(&self, t: ObjectId) -> u64 {
        self.thing(t).map_or(0, |t| t.levels.values().map(|&n| u64::from(n)).sum())
    }

    /// The level that `x` itself calls for by its reach.
    pub(crate) fn reach(&self, x: ObjectId) -> Option<i32> {
        self.homes.get(&x)?.reach
    }

    /// The level that what is here of `t` calls for, whatever its cell is; `None` unless it is a thing.
    pub(crate) fn level_here(&self, t: ObjectId) -> Option<i32> {
        Some(self.thing(t)?.level)
    }

    /// `t` as a whole; `None` unless it is a thing.
    pub fn thing(&self, t: ObjectId) -> Option<&Thing> {
        self.things.get(&t).map(|t| &**t)
    }

    /// How wide `t`, a thing of `w`, is as a whole, m: twice as far as any of its parts reaches from its middle, but at least what it counts as ([`SimSize`]), and a player at least as wide as
    /// they are tall. Infinite for a sun. **This is the one place that says how large something looks** (world-model.md 3.5b). It costs all its parts.
    pub fn width(&self, w: &World, t: ObjectId) -> f64 {
        let s = &w.store;
        if is_sun(s, t) {
            return f64::INFINITY;
        }
        let (mut most, mut next) = (self.least_width(w, t), vec![t]);
        while let Some(x) = next.pop() {
            if self.home(x).is_some_and(|h| h.thing == Some(t)) {
                let of = measured_from(s, t, x).and_then(|from| reaches(s, from, x));
                most = most.max(of.map_or(0.0, |r| 2.0 * r));
                next.extend(s.children(x));
            }
        }
        most
    }

    /// The least that [`Self::width`] says of `t`, whatever its parts are.
    fn least_width(&self, w: &World, t: ObjectId) -> f64 {
        let least = w.store.get::<SimSize>(t).map_or(1.0, SimSize::counts_as);
        if !w.store.has::<Player>(t) {
            return least;
        }
        let scale = w.store.world_transform(t).map_or(1.0, |at| f64::from(at.scale[1].abs()));
        least.max(TALL_M * scale)
    }

    /// Between which two [`Self::width`] lies, by the size of its cell alone: it costs nothing. `None` unless `t` is a thing.
    pub fn width_between(&self, w: &World, t: ObjectId) -> Option<(f64, f64)> {
        let (cell, least) = (self.thing(t)?.cell, self.least_width(w, t));
        // It counts as more than half as far from its middle as the cell is made for, or a smaller one would do; and that may be what it counts as at least, across all of it.
        let most = match cell.size().filter(|_| cell.level < MAX_LEVEL) {
            Some(edge) => 2.0 * edge / CELLS_PER_SIZE,
            None => f64::INFINITY,
        };
        Some((least, most.max(least)))
    }

    /// Every thing there is, in id order.
    pub fn things(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.things.keys().copied()
    }

    /// The thing that `t` hangs below: when that one moves, so does this one.
    pub fn hangs_below(&self, t: ObjectId) -> Option<ObjectId> {
        self.thing(t)?.outer
    }

    /// The object that `t`, a thing, hangs on.
    pub fn hangs_on(&self, t: ObjectId) -> Option<ObjectId> {
        self.thing(t)?.on
    }

    /// The objects that belong elsewhere than in `before` or only are in one of the two, and the things that aren't the same in
    /// both, in id order. It costs what differs, if one was followed from the other.
    pub fn differ(&self, before: &Places) -> (Vec<ObjectId>, Vec<ObjectId>) {
        let (mut homes, mut things) = (Vec::new(), Vec::new());
        before.homes.diff(&self.homes, |x, _, _| homes.push(x));
        before.things.diff(&self.things, |t, _, _| things.push(t));
        (homes, things)
    }

    /// The cell `x` lies in, with the thing it is a part of; `None` if it has no place.
    pub fn cell(&self, x: ObjectId) -> Option<CellKey> {
        Some(self.thing(self.home(x)?.thing?)?.cell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::Access;
    use crate::components::Separate;
    use crate::components::body_kind;
    use pe_core::Frame;
    use pe_core::coords::Offset;

    use crate::{BlobRef, BlobStore, GENESIS};

    const ME: MemberKey = MemberKey([1; 32]);

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64, y: f64, z: f64) -> Transform {
        Transform::at(Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range"))
    }

    fn world() -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        crate::components::register_player(&mut w.store);
        crate::components::register_access(&mut w.store);
        w
    }

    fn body(kind: u32) -> RigidBody {
        RigidBody { kind, ..RigidBody::default() }
    }

    fn ball(radius: f32) -> Collider {
        Collider { kind: shape_kind::SPHERE, size: [radius, 0.0, 0.0], ..Collider::default() }
    }

    fn named(text: &str) -> Name {
        Name { text: BlobRef::of(text.as_bytes()) }
    }

    /// An object below `parent`, in its place there.
    fn made(w: &mut World, id: u128, parent: Option<u128>, t: Option<Transform>) {
        w.create(oid(id), parent.map(oid), ME, GENESIS).expect("made");
        if let Some(t) = t {
            w.insert(oid(id), t).expect("placed");
        }
    }

    /// Every object's home, every thing, and what hangs below what.
    type All = (Vec<(ObjectId, Home)>, Vec<(ObjectId, Thing)>, Vec<(ObjectId, ObjectId)>, [Vec<ObjectId>; 2]);

    /// All of it, to compare what was followed with what is worked out anew.
    fn all(p: &Places) -> All {
        (
            p.homes.iter().map(|(&x, &h)| (x, h)).collect(),
            p.things.iter().map(|(&t, thing)| (t, (**thing).clone())).collect(),
            p.below.iter().map(|(t, &b, ())| (t, b)).collect(),
            [p.nowhere().collect(), p.arrivals().collect()],
        )
    }

    /// What belongs together, case by case.
    #[test]
    fn what_is_a_part_of_what() {
        let mut w = world();
        let here = Some(Transform::local([1.0, 0.0, 0.0]));
        // A village that only groups two houses: a wall and a roof of one, and a lamp without a body.
        made(&mut w, 1, None, Some(at(0.0, 0.0, 0.0)));
        made(&mut w, 2, Some(1), here);
        w.insert(oid(2), body(body_kind::STATIC)).expect("a house");
        made(&mut w, 3, Some(2), here);
        made(&mut w, 4, Some(3), here);
        made(&mut w, 5, Some(1), here);
        // A car, its seats in a group, a door with a fixed body of its own, a turning wheel that moves by itself, and a crate
        // on it that is free.
        made(&mut w, 10, None, Some(at(50.0, 0.0, 0.0)));
        w.insert(oid(10), body(body_kind::DYNAMIC)).expect("a car");
        made(&mut w, 11, Some(10), None);
        made(&mut w, 12, Some(11), here);
        made(&mut w, 13, Some(11), here);
        w.insert(oid(13), body(body_kind::STATIC)).expect("a door");
        made(&mut w, 14, Some(13), here);
        made(&mut w, 15, Some(10), here);
        w.insert(oid(15), body(body_kind::KINEMATIC)).expect("a wheel");
        made(&mut w, 16, Some(12), here);
        w.insert(oid(16), body(body_kind::DYNAMIC)).expect("a crate");
        made(&mut w, 17, Some(16), here);
        // A chest on the car: whatever is in it goes where it goes, a free ball and another folder too.
        made(&mut w, 20, Some(10), here);
        w.insert(oid(20), Folder::default()).expect("a chest");
        made(&mut w, 21, Some(20), here);
        w.insert(oid(21), body(body_kind::DYNAMIC)).expect("a ball");
        made(&mut w, 22, Some(21), here);
        w.insert(oid(22), Folder::default()).expect("a folder");
        made(&mut w, 23, Some(22), here);
        // A player with a hand, and what hangs on it: a watch, and a free lantern.
        made(&mut w, 30, None, Some(at(0.0, 0.0, 9.0)));
        w.insert(oid(30), Player::default()).expect("a player's body");
        made(&mut w, 31, Some(30), here);
        made(&mut w, 32, Some(31), here);
        made(&mut w, 33, Some(31), here);
        w.insert(oid(33), body(body_kind::DYNAMIC)).expect("a lantern");
        // Two fixed bodies, one below the other, and one below something moved by hand.
        made(&mut w, 40, None, Some(at(0.0, 9.0, 0.0)));
        w.insert(oid(40), body(body_kind::STATIC)).expect("a wall");
        made(&mut w, 41, Some(40), here);
        w.insert(oid(41), body(body_kind::STATIC)).expect("a shelf");
        made(&mut w, 42, None, Some(at(0.0, 19.0, 0.0)));
        w.insert(oid(42), body(body_kind::KINEMATIC)).expect("a lift");
        made(&mut w, 43, Some(42), here);
        w.insert(oid(43), body(body_kind::STATIC)).expect("its rail");
        // The templates, whatever they are, and something without a place.
        made(&mut w, 50, None, Some(at(0.0, 0.0, 0.0)));
        w.insert(oid(50), named(crate::templates::FOLDER)).expect("the templates");
        made(&mut w, 51, Some(50), here);
        w.insert(oid(51), body(body_kind::DYNAMIC)).expect("a template");
        made(&mut w, 60, None, None);
        made(&mut w, 61, Some(60), Some(at(3.0, 0.0, 0.0)));
        // The domain's settings, with a crate and a lamp that somebody hung there. Then ones that are drawn, with a part of
        // them; and ones on a body, which no edit makes.
        made(&mut w, 70, None, Some(at(0.0, 0.0, 0.0)));
        w.insert(oid(70), Access::default()).expect("the settings");
        made(&mut w, 71, Some(70), here);
        w.insert(oid(71), body(body_kind::DYNAMIC)).expect("a crate");
        made(&mut w, 72, Some(70), here);
        w.insert(oid(72), Light::default()).expect("a lamp");
        made(&mut w, 73, None, Some(at(0.0, 0.0, 0.0)));
        w.insert(oid(73), Access::default()).expect("the settings");
        w.insert(oid(73), Renderer::default()).expect("drawn");
        made(&mut w, 74, Some(73), here);
        made(&mut w, 75, None, Some(at(0.0, 0.0, 0.0)));
        w.insert(oid(75), Access::default()).expect("the settings");
        w.insert(oid(75), body(body_kind::STATIC)).expect("a body");

        let p = Places::new(&w);
        // Switched off, all of it stays where it is, and what hangs below something that is off knows it.
        let mut dark = w.clone();
        for id in [1, 10, 13, 20, 42] {
            dark.insert(oid(id), Active { on: 0, ..Active::default() }).expect("off");
        }
        let q = Places::new(&dark);
        assert!(p.homes.iter().eq(q.homes.iter()));
        let off: Vec<u128> = q.things.iter().filter(|(_, t)| t.off).map(|(t, _)| t.to_u128()).collect();
        assert_eq!(off, [2, 5, 16], "not 1, 10 and 42, whose own rows say it");
        // A body that is off by itself doesn't move freely, but it is still the car's: all of it stays one thing. The chest is
        // open then, so the ball in it is free.
        let mut without = w.clone();
        without.insert(oid(10), RigidBody { active: 0, ..body(body_kind::DYNAMIC) }).expect("its body is off");
        without.insert(oid(20), Active::default().listing([Folder::ID]).expect("a list")).expect("its folder is off");
        let q = Places::new(&without);
        let of = |id: u128| q.home(oid(id)).expect("an object").thing.map(ObjectId::to_u128);
        assert_eq!([10, 12, 14, 15, 20, 21, 23].map(of), [10, 10, 10, 10, 10, 21, 21].map(Some));

        let of = |id: u128| p.home(oid(id)).expect("an object").thing.map(ObjectId::to_u128);
        let want = [
            (1, Some(1)),
            (2, Some(2)),
            (3, Some(2)),
            (4, Some(2)),
            (5, Some(5)),
            (10, Some(10)),
            (11, Some(10)),
            (12, Some(10)),
            (13, Some(10)),
            (14, Some(10)),
            (15, Some(10)),
            (16, Some(16)),
            (17, Some(16)),
            (20, Some(10)),
            (21, Some(10)),
            (22, Some(10)),
            (23, Some(10)),
            (30, Some(30)),
            (31, Some(30)),
            (32, Some(30)),
            (33, Some(33)),
            (40, Some(40)),
            (41, Some(40)),
            (42, Some(42)),
            (43, Some(42)),
            (50, None),
            (51, None),
            (60, None),
            (61, Some(61)),
            (70, None),
            (71, Some(71)),
            (72, Some(72)),
            (73, None),
            (74, None),
            (75, Some(75)),
        ];
        for (id, thing) in want {
            assert_eq!(of(id), thing, "object {id}");
        }
        assert_eq!((p.home(oid(99)), p.cell(oid(51))), (None, None));
        assert_eq!(p.cell(oid(17)), p.cell(oid(16)));
        let below = |t: u128| p.below.of(oid(t)).map(|(b, ())| b.to_u128()).collect::<Vec<_>>();
        assert_eq!((below(1), below(10), below(30), below(40)), (vec![2, 5], vec![16], vec![33], vec![]));
    }

    /// An imported house: walls with fixed bodies and a window without any in a plain group, a lift, and a ball that is free.
    /// Said to be one thing, all but the ball are parts of it, also of a street that is said to be one around it.
    #[test]
    fn what_is_said_to_be_one_thing_is_one() {
        let mut w = world();
        let here = Some(Transform::local([1.0, 0.0, 0.0]));
        made(&mut w, 1, None, Some(at(0.0, 0.0, 0.0)));
        made(&mut w, 2, Some(1), here);
        for (id, on) in [(3, 2), (4, 2), (5, 4), (6, 2), (7, 3), (8, 7), (9, 6)] {
            made(&mut w, id, Some(on), here);
        }
        for (id, kind) in [(3, body_kind::STATIC), (4, body_kind::STATIC), (6, body_kind::KINEMATIC)] {
            w.insert(oid(id), body(kind)).expect("walls and a lift");
        }
        w.insert(oid(7), body(body_kind::DYNAMIC)).expect("a ball on a wall");
        w.insert(oid(9), body(body_kind::STATIC)).expect("the lift's rail");
        let mut p = Places::new(&w);
        let mut of = |w: &World| {
            p.follow(w);
            assert_eq!(all(&p), all(&Places::new(w)));
            [2, 3, 4, 5, 6, 7, 8, 9].map(|x| p.home(oid(x)).expect("an object").thing.expect("placed").to_u128())
        };
        let apart = [2, 3, 4, 4, 6, 7, 7, 6];
        assert_eq!(of(&w), apart);
        w.insert(oid(2), OneThing::default()).expect("one thing");
        assert_eq!(of(&w), [2, 2, 2, 2, 2, 7, 7, 2]);
        w.insert(oid(1), OneThing::default()).expect("the street");
        assert_eq!(of(&w), [1, 1, 1, 1, 1, 7, 7, 1]);
        w.insert(oid(1), Active::default().listing([OneThing::ID]).expect("a list")).expect("that is off");
        assert_eq!(of(&w), [1, 1, 1, 1, 1, 7, 7, 1], "on or off, it has the row");
        w.store.remove::<OneThing>(oid(1)).expect("the street is a group again");
        assert_eq!(of(&w), [2, 2, 2, 2, 2, 7, 7, 2]);
        w.store.remove::<OneThing>(oid(2)).expect("taken apart");
        assert_eq!(of(&w), apart);
    }

    /// A house with a picture on it, and in it a bowl of fruit, a cup and a box that is said to be one thing. Below the bowl each is a thing of
    /// its own, and the bowl stays a part of the house. The nearest above decides, and of both on one object the bowl's. What can
    /// move takes all along, and so does a folder. Red with the outermost that counts, with the bowl a thing of its own, and with
    /// what can move separated too.
    #[test]
    fn what_is_said_to_be_separate_is_many_things() {
        let mut w = world();
        let here = Some(Transform::local([1.0, 0.0, 0.0]));
        made(&mut w, 1, None, Some(at(0.0, 0.0, 0.0)));
        w.insert(oid(1), ball(5.0)).expect("a house");
        // The bowl, an apple with a leaf, a box with two spoons, and a cup beside the bowl.
        for (id, on) in [(2, 1), (3, 2), (4, 3), (5, 2), (6, 5), (7, 5), (8, 1)] {
            made(&mut w, id, Some(on), here);
        }
        for id in [2, 3, 6, 7, 8] {
            w.insert(oid(id), ball(0.1)).expect("a shape");
        }
        let mut p = Places::new(&w);
        let mut of = |w: &World| {
            p.follow(w);
            assert_eq!(all(&p), all(&Places::new(w)));
            [2, 3, 4, 5, 6, 7, 8].map(|x| p.home(oid(x)).expect("an object").thing.expect("placed").to_u128())
        };
        assert_eq!(of(&w), [1; 7]);
        w.insert(oid(2), Separate::default()).expect("a bowl");
        let apart = [1, 3, 3, 5, 6, 7, 1];
        assert_eq!(of(&w), apart, "each spoon by itself, too: the box only groups them");
        w.insert(oid(5), OneThing::default()).expect("a box of spoons");
        assert_eq!(of(&w), [1, 3, 3, 5, 5, 5, 1]);
        w.insert(oid(5), Separate::default()).expect("said to be both");
        assert_eq!(of(&w), apart);
        w.store.remove::<Separate>(oid(5)).expect("one again");
        w.store.remove::<OneThing>(oid(5)).expect("a group again");
        w.insert(oid(1), OneThing::default()).expect("the house is one thing");
        assert_eq!(of(&w), apart, "the nearest above decides");
        w.insert(oid(2), Active { on: 1, ..Active::default() }.listing([Separate::ID]).expect("a list"))
            .expect("that is off");
        assert_eq!(of(&w), apart, "on or off, it has the row");
        // Carried, driven, or in a chest, all of it comes along.
        w.insert(oid(2), body(body_kind::DYNAMIC)).expect("a bowl to carry");
        assert_eq!(of(&w), [2, 2, 2, 2, 2, 2, 1]);
        w.insert(oid(2), body(body_kind::STATIC)).expect("fixed again");
        assert_eq!(of(&w), apart);
        w.insert(oid(1), body(body_kind::KINEMATIC)).expect("a house on wheels");
        assert_eq!(of(&w), [1; 7]);
        w.store.remove::<RigidBody>(oid(1)).expect("off its wheels");
        w.insert(oid(1), Folder::default()).expect("a chest");
        assert_eq!(of(&w), [1; 7]);
        w.store.remove::<Folder>(oid(1)).expect("no chest");
        assert_eq!(of(&w), apart);
        w.store.remove::<Separate>(oid(2)).expect("a bowl like any other");
        assert_eq!(of(&w), [1; 7]);
    }

    /// A thing is as large as its parts reach, wherever it is and however it is turned; and its own size can only be larger.
    #[test]
    fn a_thing_is_as_large_as_its_parts_reach() {
        let mut w = world();
        // A house with walls 10 m from its middle, as an importer makes one: nothing but a body at the top.
        made(&mut w, 1, None, Some(at(100.0, 0.0, -7.0)));
        w.insert(oid(1), body(body_kind::STATIC)).expect("a house");
        assert_eq!(Places::new(&w).cell(oid(1)).expect("a place").level, -5, "a 1 m thing lies in cells of 32 m");
        w.insert(oid(1), SimSize { metres: 0.1 }).expect("a size");
        assert_eq!(Places::new(&w).cell(oid(1)).expect("a place").level, -8, "and a 10 cm one in cells of 4 m");
        made(&mut w, 2, Some(1), Some(Transform::local([10.0, 0.0, 0.0])));
        w.insert(oid(2), ball(2.0)).expect("a wall");
        let level = |w: &World| Places::new(w).cell(oid(1)).expect("a place").level;
        // 12 m by 32: 384 m, so cells of 512 m.
        assert_eq!(level(&w), -1);
        // The same bits wherever it is and however it is turned.
        let home = Places::new(&w).home(oid(2));
        for (x, turn) in [(1.0e9, [0.1, 0.7, -0.3, 0.5]), (-3.3, [0.0, 0.0, 1.0, 0.0]), (0.1, [0.6, 0.0, 0.0, 0.8])] {
            let turn = pe_sim::transform::quat_normalize(turn);
            w.insert(oid(1), at(x, 1.7, 0.3).with_rot(turn)).expect("moved");
            assert_eq!((level(&w), Places::new(&w).home(oid(2))), (-1, home), "at {x}");
        }
        w.insert(oid(1), at(0.0, 0.0, 0.0).with_scale([0.25; 3])).expect("shrunk");
        assert_eq!(level(&w), -3);
        w.insert(oid(1), SimSize { metres: 50.0 }).expect("a size");
        assert_eq!(level(&w), 1, "its own size counts where it is larger");
        w.insert(oid(1), SimSize { metres: 1.0e300 }).expect("a size");
        assert_eq!(level(&w), 1, "but no number makes it count as larger than SimSize::MOST");
    }

    /// What is only drawn counts by the size its renderer says, on or off; a size that is no number is refused.
    #[test]
    fn what_is_only_drawn_counts_by_its_size() {
        let mut w = world();
        made(&mut w, 1, None, Some(at(0.0, 0.0, 0.0)));
        let level = |w: &World| Places::new(w).cell(oid(1)).expect("a place").level;
        let stored = Renderer { mesh: BlobRef::of(b"a mountain"), size: [300.0, 0.0, 400.0], ..Renderer::default() };
        // 500 m by 32: 16 km, so cells of 16,384 m.
        for r in [stored, Renderer { active: 0, ..stored }] {
            w.insert(oid(1), r).expect("drawn");
            assert_eq!(level(&w), 4);
        }
        let ball = Renderer { mesh: BuiltinMesh::Sphere.blob(), size: [2.0, 400.0, 400.0], ..stored };
        w.insert(oid(1), ball).expect("drawn");
        assert_eq!(level(&w), -4, "a ball has one size: 2 m");
        assert!(w.insert(oid(1), Renderer { size: [f32::NAN, 0.1, f32::INFINITY], ..stored }).is_err());
        assert_eq!(level(&w), -4, "as it was");
        w.insert(oid(1), Renderer { mesh: BlobRef::NONE, ..stored }).expect("without a mesh");
        assert_eq!(level(&w), -5);
    }

    /// What is as wide as a person lies in cells of 32 m, so it is loaded within 64 to 96 m (the user's ruling: about 70).
    /// Red with the reach doubled.
    #[test]
    fn a_crate_lies_in_cells_of_32_m() {
        let mut w = world();
        made(&mut w, 1, None, Some(at(0.0, 0.0, 0.0)));
        let shape = Collider { kind: shape_kind::BOX, size: [0.5; 3], ..Collider::default() };
        w.insert(oid(1), shape).expect("a crate, 1 m wide");
        assert_eq!(Places::new(&w).cell(oid(1)).expect("a place").level, -5);
    }

    /// A player lies in cells of 32 m too, whatever the hands do; and what they wear counts by its own size, wherever the
    /// hand is. Red with a player's parts measured from the feet.
    #[test]
    fn a_player_who_waves_stays_in_their_cell() {
        let mut w = world();
        // The origin is at the feet.
        made(&mut w, 2, None, Some(at(5.0, 0.0, 0.0)));
        w.insert(oid(2), Player::default()).expect("a player's body");
        made(&mut w, 3, Some(2), Some(Transform::local([0.0, 0.85, 0.0])));
        w.insert(oid(3), Collider { kind: shape_kind::CAPSULE, size: [0.25, 0.6, 0.0], ..Collider::default() })
            .expect("seen");
        for hand in [4, 5] {
            made(&mut w, hand, Some(2), Some(Transform::local([0.4, 0.8, 0.0])));
            w.insert(oid(hand), Hand::default()).expect("a hand");
        }
        made(&mut w, 6, Some(4), Some(Transform::local([0.0, 0.1, 0.0])));
        w.insert(oid(6), ball(0.02)).expect("a watch");
        let mut p = Places::new(&w);
        let mut level = |w: &World| {
            p.follow(w);
            assert_eq!(all(&p), all(&Places::new(w)));
            assert_eq!(p.cell(oid(6)), p.cell(oid(2)));
            p.cell(oid(2)).expect("a place").level
        };
        let mut wave = |w: &mut World| {
            let levels = [0.8, 2.4, 0.8].map(|y| {
                for hand in [4, 5] {
                    w.insert(oid(hand), Transform::local([0.4, y, 0.0])).expect("moved");
                }
                level(w)
            });
            assert!(levels.iter().all(|l| *l == levels[0]), "{levels:?}");
            levels[0]
        };
        assert_eq!(wave(&mut w), -5);
        // Wings: a tip 5 m from where they're fastened.
        made(&mut w, 7, Some(5), Some(Transform::local([0.0, 0.0, 0.1])));
        made(&mut w, 8, Some(7), Some(Transform::local([4.9, 0.0, 0.0])));
        w.insert(oid(8), ball(0.1)).expect("the tip");
        assert_eq!(wave(&mut w), -2, "5 m by 32: cells of 256 m");
        // On what isn't a hand any more, they are measured from it.
        w.store.remove::<Hand>(oid(5)).expect("no hand now");
        w.insert(oid(7), Transform::local([5.0, 0.0, 0.0])).expect("further out");
        assert_eq!(wave(&mut w), -1);
        w.insert(oid(5), Hand::default()).expect("a hand again");
        assert_eq!(wave(&mut w), -2);
        w.store.destroy(oid(7)).expect("taken off");
        w.insert(oid(2), at(5.0, 0.0, 0.0).with_scale([3.0; 3])).expect("grown");
        assert_eq!(wave(&mut w), -3, "0.85 m times 3 by 32: cells of 128 m");
    }

    /// A sun is in range wherever one is, if it is a thing of its own without a body. Red without `is_sun`: it lies in a
    /// cell of 32 m, and the world goes dark 64 to 96 m from it.
    #[test]
    fn a_sun_lies_in_the_largest_cells() {
        let light = |kind| Light { kind, intensity: 1.0, ..Light::default() };
        let mut w = world();
        made(&mut w, 1, None, Some(at(0.0, 300.0, 0.0)));
        w.insert(oid(1), light(light_kind::POINT)).expect("a lamp");
        // A house with a lamp in it.
        made(&mut w, 2, None, Some(at(9.0, 0.0, 0.0)));
        w.insert(oid(2), body(body_kind::STATIC)).expect("a house");
        made(&mut w, 3, Some(2), Some(Transform::local([1.0, 0.0, 0.0])));
        w.insert(oid(3), light(light_kind::DIRECTIONAL)).expect("lit");
        let mut p = Places::new(&w);
        let mut levels = |w: &World| {
            p.follow(w);
            assert_eq!(all(&p), all(&Places::new(w)));
            [1, 2].map(|x| p.cell(oid(x)).expect("a place").level)
        };
        assert_eq!(levels(&w), [-5, -5], "a lamp, and a house that has a light of the other kind");
        w.insert(oid(1), light(light_kind::DIRECTIONAL)).expect("a sun");
        assert_eq!(levels(&w), [MAX_LEVEL, -5]);
        w.insert(oid(1), at(-7.0, 300.0, 0.0)).expect("moved");
        assert_eq!(levels(&w), [MAX_LEVEL, -5]);
        w.insert(oid(1), body(body_kind::DYNAMIC)).expect("one that can fall on things");
        assert_eq!(levels(&w), [-5, -5]);
        w.store.remove::<RigidBody>(oid(1)).expect("it hangs again");
        assert_eq!(levels(&w), [MAX_LEVEL, -5]);
        let mut before = Places::new(&w);
        w.insert(oid(1), Light { intensity: 0.5, ..light(light_kind::DIRECTIONAL) }).expect("dimmed");
        assert_eq!(levels(&w), [MAX_LEVEL, -5]);
        let from = looked();
        before.follow(&w);
        assert_eq!(looked() - from, 0, "one that only flickers costs nothing");
        w.insert(oid(1), Folder::default()).expect("a folder, with whatever is in it");
        assert_eq!(levels(&w), [-5, -5]);
        w.store.remove::<Folder>(oid(1)).expect("one no more");
        w.store.remove::<Light>(oid(1)).expect("gone out");
        assert_eq!(levels(&w), [-5, -5]);
    }

    /// Whatever changes, and between any two states, also from a later one back to an earlier: what was followed is what is
    /// worked out anew.
    #[test]
    fn following_gives_what_working_it_out_anew_does() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut parts, mut crossed) = (0, 0);
        for round in 0..8 {
            let mut w = world();
            for id in 1..=40u128 {
                let place = [next(200) as f64 - 100.0, 0.0, next(200) as f64 - 100.0];
                // Two of three hang on an earlier one, and one of four has a body.
                let on = (id > 1 && next(3) > 0).then(|| 1 + u128::from(next(id as u64 - 1)));
                let place = if on.is_some() { Transform::local(place) } else { at(place[0], place[1], place[2]) };
                made(&mut w, id, on, Some(place));
                if next(4) == 0 {
                    w.insert(oid(id), body(next(3) as u32)).expect("a body");
                }
            }
            let mut states = vec![(w.clone(), Places::new(&w))];
            for step in 0..300 {
                let id = oid(1 + u128::from(next(44)));
                if !w.store.exists(id) {
                    w.create(id, None, ME, GENESIS).expect("made");
                }
                let amount = [0.1, 1.0, 3.0, 40.0][next(4) as usize];
                match next(21) {
                    0 | 1 => {
                        let active = u8::from(next(4) > 0);
                        w.insert(id, RigidBody { active, ..body(next(3) as u32) }).expect("a body");
                    }
                    2 => drop(w.store.remove::<RigidBody>(id)),
                    18 if next(3) > 0 => {
                        w.insert(id, Light { kind: next(3) as u32, ..Light::default() }).expect("a light");
                    }
                    18 => drop(w.store.remove::<Light>(id)),
                    19 if next(2) == 0 => w.insert(id, Access::default()).expect("settings"),
                    19 => drop(w.store.remove::<Access>(id)),
                    3 => w.insert(id, ball(amount as f32)).expect("a shape"),
                    4 => drop(w.store.remove::<Collider>(id)),
                    5..=7 => {
                        // Refused below itself: then nothing changes.
                        let to = (next(4) > 0).then_some(oid(1 + u128::from(next(44))));
                        let _ = w.store.set_parent(id, to, None);
                    }
                    8 => {
                        let text = [crate::templates::FOLDER, crate::preset::ARRIVAL, "a name"][next(3) as usize];
                        w.insert(id, named(text)).expect("named");
                    }
                    9 if next(2) == 0 => w.insert(id, Folder::default()).expect("a folder"),
                    9 => drop(w.store.remove::<Folder>(id)),
                    17 if next(2) == 0 => w.insert(id, OneThing::default()).expect("one thing"),
                    17 => drop(w.store.remove::<OneThing>(id)),
                    20 if next(2) == 0 => w.insert(id, Separate::default()).expect("separate"),
                    20 => drop(w.store.remove::<Separate>(id)),
                    10 if next(2) == 0 => w.insert(id, Player::default()).expect("a player"),
                    10 => drop(w.store.remove::<Player>(id)),
                    14 if next(4) == 0 => w.insert(id, Hand::default()).expect("a hand"),
                    14 if next(4) == 0 => drop(w.store.remove::<Hand>(id)),
                    11 if next(2) == 0 => {
                        let owner = MemberKey([next(3) as u8; 32]);
                        w.insert(id, Protection { owner }).expect("protected");
                    }
                    11 => drop(w.store.remove::<Protection>(id)),
                    12 => w.insert(id, SimSize { metres: amount }).expect("a size"),
                    15 if next(3) == 0 => drop(w.store.remove::<Active>(id)),
                    15 => {
                        let a = Active { on: u8::from(next(3) > 0), ..Active::default() };
                        let off = [Folder::ID, OneThing::ID, Name::ID, Light::ID].into_iter().filter(|_| next(3) == 0);
                        w.insert(id, a.listing(off).expect("room")).expect("a switch");
                    }
                    16 => {
                        let mesh = BlobRef::of(b"a mesh");
                        let r = Renderer { mesh, size: [amount as f32; 3], ..Renderer::default() };
                        w.insert(id, r).expect("a renderer");
                    }
                    13 if next(2) == 0 => w.store.destroy(id).expect("removed"),
                    13 => drop(w.store.remove::<Transform>(id)),
                    _ => {
                        let d = [next(9) as f64 * amount - 4.0 * amount, 0.0, next(9) as f64 * amount];
                        let t = if w.store.frame_of(id).is_some() { Transform::local(d) } else { at(d[0], d[1], d[2]) };
                        let t = if next(5) == 0 { t.with_scale([[0.5, 1.0, 3.0][next(3) as usize]; 3]) } else { t };
                        // Refused where something below it would be left without a frame: then nothing changes.
                        let _ = w.insert(id, t);
                    }
                }
                let anew = all(&Places::new(&w));
                let (before, from) = &states[next(states.len() as u64) as usize];
                let mut followed = from.clone();
                followed.follow(&w);
                assert_eq!(all(&followed), anew, "round {round}, step {step}: from an older state");
                let mut back = followed.clone();
                back.follow(before);
                assert_eq!(all(&back), all(from), "round {round}, step {step}: back to it");
                parts += anew.0.iter().filter(|(x, h)| h.thing.is_some_and(|t| t != *x)).count();
                crossed +=
                    anew.1.iter().filter(|(t, thing)| from.thing(*t).is_some_and(|f| f.cell != thing.cell)).count();
                states.push((w.clone(), followed));
            }
        }
        assert!(parts > 6_000 && crossed > 9_000, "{parts} parts, {crossed} in another cell than before");
    }

    /// Where things of every kind lie. If this goes red, the rules for it have changed: [`RULES`] goes up with them, or a home
    /// saved before is read by places where its things aren't.
    #[test]
    fn the_rules_are_the_ones_with_this_number() {
        let mut w = world();
        let mut n = 0;
        let mut put = |w: &mut World, parent: Option<u128>, t: Transform| {
            n += 1;
            made(w, n, parent, Some(t));
            n
        };
        for size in [0.01, 0.3, 2.0, 40.0, 900.0] {
            let id = put(&mut w, None, at(100.0, -3.0, 7.0));
            w.insert(oid(id), ball(size)).expect("a shape");
            let box_ = put(&mut w, None, at(-50.0, 20.0, 1.0).with_scale([2.0, 1.0, 0.5]));
            let shape = Collider { kind: shape_kind::BOX, size: [size, 0.1, 0.2], ..ball(size) };
            w.insert(oid(box_), shape).expect("a shape");
        }
        // A car with a wheel far out and a crate on it, a folder of two, a light and a sun.
        let car = put(&mut w, None, at(10.0, 0.0, 10.0));
        w.insert(oid(car), body(body_kind::DYNAMIC)).expect("a body");
        let wheel = put(&mut w, Some(car), Transform::local([6.0, 0.0, 0.0]));
        w.insert(oid(wheel), ball(0.4)).expect("a shape");
        let load = put(&mut w, Some(car), Transform::local([0.0, 1.0, 0.0]));
        w.insert(oid(load), body(body_kind::DYNAMIC)).expect("a body");
        let folder = put(&mut w, None, at(-9.0, 0.0, 0.0));
        w.insert(oid(folder), Folder::default()).expect("a folder");
        for x in [1.0, 300.0] {
            put(&mut w, Some(folder), Transform::local([x, 0.0, 0.0]));
        }
        for kind in [light_kind::POINT, light_kind::DIRECTIONAL] {
            let id = put(&mut w, None, at(5.0, 5.0, 5.0));
            w.insert(oid(id), Light { kind, range: 12.0, ..Light::default() }).expect("a light");
        }
        // A capsule, a small player's, a tall player's body with something in the hand, a fixed body below one that moves, and
        // what lies in the folder of templates.
        let capsule = put(&mut w, None, at(70.0, 0.0, 70.0));
        w.insert(oid(capsule), Collider { kind: shape_kind::CAPSULE, size: [0.3, 1.2, 0.0], ..ball(0.3) })
            .expect("a shape");
        w.insert(oid(capsule), SimSize { metres: 0.05 }).expect("a size");
        let player = put(&mut w, None, at(-70.0, 0.0, 70.0).with_scale([3.0; 3]));
        w.insert(oid(player), Player::default()).expect("a player");
        let hand = put(&mut w, Some(player), Transform::local([0.4, 1.2, -0.5]));
        w.insert(oid(hand), Hand::default()).expect("a hand");
        let held = put(&mut w, Some(hand), Transform::local([0.0, 0.0, -2.0]));
        w.insert(oid(held), ball(0.1)).expect("a shape");
        let lift = put(&mut w, None, at(0.0, 0.0, -80.0));
        w.insert(oid(lift), body(body_kind::KINEMATIC)).expect("a body");
        let fixed = put(&mut w, Some(lift), Transform::local([12.0, 0.0, 0.0]));
        w.insert(oid(fixed), body(body_kind::STATIC)).expect("a body");
        let templates = put(&mut w, None, at(0.0, 0.0, 0.0));
        w.insert(oid(templates), named(crate::templates::FOLDER)).expect("named");
        put(&mut w, Some(templates), Transform::local([1.0, 0.0, 0.0]));
        // The domain's settings, and a crate that hangs there.
        let settings = put(&mut w, None, at(0.0, 0.0, 0.0));
        w.insert(oid(settings), Access::default()).expect("the settings");
        let hung = put(&mut w, Some(settings), Transform::local([40.0, 0.0, 0.0]));
        w.insert(oid(hung), body(body_kind::DYNAMIC)).expect("a body");
        // A small thing whose number alone says it is larger than any world.
        let small = put(&mut w, None, at(3_000.0, 0.0, -5_000.0));
        w.insert(oid(small), ball(0.1)).expect("a shape");
        w.insert(oid(small), SimSize { metres: 1.0e9 }).expect("a size");
        let places = Places::new(&w);
        let mut said = String::new();
        for id in 1..=n {
            let thing = places.home(oid(id)).and_then(|h| h.thing).map(ObjectId::to_u128);
            said += &format!("{id} {thing:?} {:?}; ", places.cell(oid(id)).map(|c| (c.level, c.c)));
        }
        let hash = pe_core::Hash::plain(said.as_bytes()).0;
        assert_eq!((RULES, u32::from_le_bytes([hash[0], hash[1], hash[2], hash[3]])), (4, 1_848_874_853), "{said}");
    }

    /// (Isolation Invariance) Moving something costs what moves, not what the world holds; and of a thing with many parts
    /// that moves as a whole, one, plus whatever free things hang on it.
    #[test]
    fn following_costs_what_moved() {
        let mut costs = Vec::new();
        for others in [10, 1000] {
            let mut w = world();
            for id in 0..others {
                made(&mut w, 10_000 + id, None, Some(at(id as f64, 0.0, 0.0)));
            }
            made(&mut w, 1, None, Some(at(0.0, 0.0, 5.0)));
            w.insert(oid(1), body(body_kind::DYNAMIC)).expect("a machine");
            for id in 0..500 {
                made(&mut w, 100 + id, Some(1), Some(Transform::local([id as f64 * 0.01, 0.0, 0.0])));
            }
            made(&mut w, 2, Some(100), Some(Transform::local([0.0, 1.0, 0.0])));
            w.insert(oid(2), body(body_kind::DYNAMIC)).expect("a crate on it");
            let mut p = Places::new(&w);
            let mut cost = |w: &World| {
                let from = looked();
                p.follow(w);
                (looked() - from, all(&p) == all(&Places::new(w)))
            };
            assert_eq!(cost(&w), (0, true), "nothing changed");
            w.insert(oid(1), at(500.0, 0.0, 5.0)).expect("moved");
            let whole = cost(&w);
            w.insert(oid(300), Transform::local([7.0, 0.0, 0.0])).expect("a part moved");
            let part = cost(&w);
            w.insert(oid(10_003), at(3.0, 0.0, 9.0)).expect("another moved");
            costs.push((whole, part, cost(&w)));
        }
        assert_eq!(costs[0], ((2, true), (2, true), (1, true)));
        assert_eq!(costs[0], costs[1], "the same beside 1,000 others");
    }

    /// The game and a job that steps older frames again on a thread beside it ask in turn, hundreds of frames apart: each gets what its own state worked out
    /// anew gives, whoever asked before, and pays for what moved since it asked itself. Red with one table for both: each brought it back over everything
    /// that lies elsewhere in the two.
    #[test]
    fn the_game_and_a_job_beside_it_dont_pay_for_each_other() {
        const APART: u128 = 300;
        const STEPS: u64 = 400;
        // One step: a thing that was elsewhere goes on, and one that is new to it.
        let step = |w: &mut World, n: u64, x: f64| {
            let from = looked();
            for id in [1, 2 + u128::from(n) % APART] {
                w.insert(oid(id), at(x + n as f64, 0.0, 0.0)).expect("moved");
            }
            w.store.set_frame(Frame(w.store.frame().0 + 1));
            let right = all(&w.places()) == all(&Places::new(w));
            (looked() - from, right)
        };
        // What working it out anew takes, which `step` does each time to compare.
        let mut game = world();
        for id in 1..=APART + 1 {
            made(&mut game, id, None, Some(at(id as f64, 0.0, 0.0)));
        }
        let from = looked();
        Places::new(&game);
        let anew = looked() - from;
        game.places();
        let mut job = game.clone();
        // The game went on meanwhile, and everything lies elsewhere.
        for id in 1..=APART + 1 {
            game.insert(oid(id), at(id as f64, 0.0, 500.0)).expect("moved");
        }
        game.store.set_frame(Frame(600));
        game.places();

        let (to_job, asked) = std::sync::mpsc::channel::<u64>();
        let (answer, answers) = std::sync::mpsc::channel();
        let other = std::thread::spawn(move || {
            for n in asked {
                let cost = step(&mut job, n, -1000.0);
                // As the job does between its frames: back to a state it kept, which is a copy like any other.
                job = job.clone();
                answer.send(cost).expect("the game listens");
            }
        });
        for n in 0..STEPS {
            to_job.send(n).expect("the job goes on");
            let (job, right) = answers.recv().expect("the job goes on");
            assert!(right, "the job's at step {n}");
            let (own, right) = step(&mut game, n, 1000.0);
            assert!(right, "the game's at step {n}");
            assert!(own - anew <= 4, "the game worked out {} at step {n}", own - anew);
            // Its first time it comes from where the game is.
            assert!(n == 0 || job - anew <= 4, "the job worked out {} at step {n}", job - anew);
        }
        drop(to_job);
        other.join().expect("the job ends");
    }

    /// A thread's table goes with it: each return is a thread of its own, and a long session would collect them. Red with only those gone that weren't asked for long.
    #[test]
    fn the_tables_of_threads_that_ended_go() {
        let mut w = world();
        for id in 1..=20 {
            made(&mut w, id, None, Some(at(id as f64, 0.0, 0.0)));
        }
        for n in 0..50u32 {
            w.insert(oid(1), at(f64::from(n) * 10.0, 0.0, 0.0)).expect("moved");
            w.store.set_frame(Frame(u64::from(n)));
            let mine = w.clone();
            let right = std::thread::spawn(move || all(&mine.places()) == all(&Places::new(&mine)));
            assert!(right.join().expect("it asked"), "thread {n}");
        }
        w.places();
        assert_eq!(w.tables(), 1, "this thread's");
    }
}
