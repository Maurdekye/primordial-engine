//! What a home that isn't running holds, kept beside its remembered file (`growing::Memory`): its map's icons, what is
//! under what, and where everything stands, for the place of the next kept object. Each save changes it by what the save
//! changed, so keeping, moving or taking out one object never goes over the others (Isolation Invariance).
//!
//! **It decides nothing that is saved about an object already there:** a move is checked against the file's own entry
//! and written from it. It says which state of the file it is for ([`List::at`]); for any other it is built anew.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use glam::DVec2;
use pe_seams::MemberKey;
use pe_sim::{Component, ComponentId};
use pe_world::components::{RigidBody, body_kind, ids};
use pe_world::content::Content;
use pe_world::preset::home::FLOOR_UNDER;
use pe_world::preset::{ARRIVAL, courtyard};
use pe_world::savelog::{At, Read, State};

use crate::mydomain::spot::{self, Scene};
use crate::mydomain::{Key, MapItem, item_of};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct List {
    /// The state of the file this is for.
    pub at: Option<At>,
    /// The top-level objects' icons, by their numbers.
    pub tops: BTreeMap<u64, MapItem>,
    /// The object each other one is under, and the other way round.
    parent: BTreeMap<u64, u64>,
    under: BTreeMap<u64, BTreeSet<u64>>,
    /// The top-level objects by [`ARRIVAL`]'s name: the first is where players arrive.
    arrivals: BTreeSet<u64>,
    /// The courtyard's pieces, which say how high the ground is.
    court: BTreeSet<u64>,
    /// The objects with a static body: with any, the home brings its own ground.
    fixed: BTreeSet<u64>,
    /// The objects whose name or shape is in bytes that aren't here yet, with those bytes' hashes.
    waiting: BTreeMap<u64, BTreeSet<[u8; 32]>>,
    /// The court's height, once asked for and until a piece, or something that holds objects, changes.
    ground: Option<f64>,
    grid: Grid,
}

impl List {
    /// Built from the whole home.
    pub fn of(r: &Read) -> List {
        let mut l = List { at: Some(r.at), ..List::default() };
        l.update(&r.state, &r.state.objects.keys().copied().collect());
        l
    }

    /// The objects that were waiting for bytes `state` has now. A save can bring those without the object that names them.
    pub fn arrived(&self, state: &State) -> impl Iterator<Item = u64> {
        self.waiting.iter().filter(|(_, w)| w.iter().any(|h| state.blobs.contains_key(h))).map(|(n, _)| *n)
    }

    /// The objects `changed` are now as `state` has them, or gone. Gives how many objects it looked at: those, and what is
    /// under and over them.
    pub fn update(&mut self, state: &State, changed: &BTreeSet<u64>) -> usize {
        for &n in changed {
            self.link(state, n);
        }
        // What is under a changed object moved with it.
        let mut moved = BTreeSet::new();
        let mut open: Vec<u64> = changed.iter().copied().collect();
        while let Some(n) = open.pop() {
            if moved.insert(n) {
                open.extend(self.under.get(&n).into_iter().flatten());
            }
        }
        let some = self.with_parents(moved.iter().copied());
        let (content, numbers) = shapes(state, &some);
        for &n in &moved {
            self.grid.take(n);
        }
        for (n, b) in numbers.iter().zip(spot::bounds(&content)) {
            if let Some((lo, hi)) = b.filter(|_| moved.contains(n)) {
                self.grid.put(*n, [DVec2::new(lo.x, lo.z), DVec2::new(hi.x, hi.z)]);
            }
        }
        some.len()
    }

    fn link(&mut self, state: &State, n: u64) {
        self.tops.remove(&n);
        self.arrivals.remove(&n);
        self.fixed.remove(&n);
        self.waiting.remove(&n);
        if let Some(p) = self.parent.remove(&n)
            && let Some(u) = self.under.get_mut(&p)
        {
            u.remove(&n);
            if u.is_empty() {
                self.under.remove(&p);
            }
        }
        if self.court.remove(&n) || self.under.contains_key(&n) {
            self.ground = None;
        }
        let Some(e) = state.objects.get(&n) else { return };
        let lacks = state.lacks(n, &[ids::NAME, ids::COLLIDER]);
        if !lacks.is_empty() {
            self.waiting.insert(n, lacks);
        }
        if let Some(p) = e.parent {
            self.parent.insert(n, p);
            self.under.entry(p).or_default().insert(n);
        } else if let Some(v) = state.top_view(n) {
            if v.name == ARRIVAL {
                self.arrivals.insert(n);
            }
            self.tops.insert(n, item_of(Key::Kept(n), v));
        }
        let body = e.rows.iter().find(|r| r.0 == RigidBody::ID);
        let body = body.and_then(|r| bytemuck::try_pod_read_unaligned::<RigidBody>(&r.1).ok());
        if body.is_some_and(|b| b.active != 0 && b.kind == body_kind::STATIC) {
            self.fixed.insert(n);
        }
        if courtyard::is_piece(&e.rows) {
            self.court.insert(n);
            self.ground = None;
        }
    }

    /// The objects `some` and everything they are under.
    fn with_parents(&self, some: impl Iterator<Item = u64>) -> BTreeSet<u64> {
        let mut out = BTreeSet::new();
        for n in some {
            let mut at = Some(n);
            while let Some(n) = at.filter(|n| out.insert(*n)) {
                at = self.parent.get(&n).copied();
            }
        }
        out
    }

    pub fn find(&self, is: impl Fn(&MapItem) -> bool) -> Option<u64> {
        self.tops.iter().find(|(_, i)| is(i)).map(|(n, _)| *n)
    }

    /// The home's own ground, by the courtyard's pieces and what they are under (`preset::home::ground_y`).
    pub fn ground(&mut self, state: &State) -> f64 {
        if let Some(y) = self.ground {
            return y;
        }
        let some = self.with_parents(self.court.iter().copied());
        let y = pe_world::preset::home::ground_y(&shapes(state, &some).0);
        self.ground = Some(y);
        y
    }

    /// Where `piece` goes ([`spot::find`]), and how many objects that looked at: those near the places it tried.
    pub fn place(&mut self, state: &State, piece: &Content, wanted: Option<[f64; 2]>) -> ([f64; 3], usize) {
        let floor = if self.fixed.is_empty() { 0.0 } else { self.ground(state) - FLOOR_UNDER };
        let arrival = self.arrivals.first().and_then(|n| self.tops.get(n));
        let arrival = arrival.map_or(DVec2::ZERO, |i| DVec2::from_array(i.at));
        let near = Near { list: self, state, floor, arrival, seen: RefCell::default(), looked: Cell::new(0) };
        let at = spot::find_in(&near, piece, wanted);
        (at, near.looked.get())
    }

    /// Object `n` with everything under it and the materials it is drawn with, as `me` may have it: what
    /// [`Content::subtree`] gives for the whole home, from what it needs of it.
    pub fn subtree(&self, state: &State, n: u64, me: Option<MemberKey>) -> Option<Content> {
        let mut some = BTreeSet::new();
        let mut open = vec![n];
        while let Some(n) = open.pop() {
            if some.insert(n) {
                open.extend(self.under.get(&n).into_iter().flatten());
            }
        }
        // A material somewhere else comes along, unless what it is under is protected.
        let some = self.with_parents(state.materials_of(&some).into_iter().chain(some));
        let (content, numbers) = state.part(&some, |_| true);
        content.subtree(u32::try_from(numbers.iter().position(|x| *x == n)?).ok()?, me)
    }
}

/// What the search for a place reads of the objects `some`.
fn shapes(state: &State, some: &BTreeSet<u64>) -> (Content, Vec<u64>) {
    state
        .part(some, |c| [ComponentId::TRANSFORM, ids::COLLIDER, ids::RENDERER, RigidBody::ID, ids::ACTIVE].contains(&c))
}

/// The listed home, as the search for a place asks for it: only what is near the place it tries.
struct Near<'a> {
    list: &'a List,
    state: &'a State,
    floor: f64,
    arrival: DVec2,
    /// What was built already, by the objects in it.
    seen: RefCell<HashMap<Vec<u64>, Rc<Scene>>>,
    looked: Cell<usize>,
}

impl spot::Home for Near<'_> {
    fn arrival(&self) -> DVec2 {
        self.arrival
    }

    fn floor(&self) -> f64 {
        self.floor
    }

    fn objects(&self) -> usize {
        self.state.objects.len()
    }

    fn around(&self, lo: DVec2, hi: DVec2) -> Rc<Scene> {
        let near: Vec<u64> = self.list.grid.near([lo, hi]).into_iter().collect();
        let mut seen = self.seen.borrow_mut();
        if seen.len() == SEEN && !seen.contains_key(&near) {
            seen.clear();
        }
        let scene = seen.entry(near).or_insert_with_key(|near| {
            let some = self.list.with_parents(near.iter().copied());
            self.looked.set(self.looked.get() + some.len());
            Rc::new(Scene::with(&shapes(self.state, &some).0, self.floor, self.arrival))
        });
        scene.clone()
    }
}

/// How many of a search's scenes are kept, so that one in a very dense home doesn't hold hundreds.
const SEEN: usize = 16;

/// The smallest cells' side, in metres.
const CELL: f64 = 4.0;
/// The most sizes of cells, each twice as large as the one before: enough for anything a number can say, such as a box
/// saved with a huge size.
const LEVELS: i32 = 1020;

type Cell2 = (i64, i64);

/// Where things stand, seen from above. Each is in the cells it touches of the size that is at least its own, so in four at
/// most, whether it is a cup or a hall.
#[derive(Clone, Debug, Default, PartialEq)]
struct Grid {
    levels: BTreeMap<i32, BTreeMap<Cell2, BTreeSet<u64>>>,
    /// Each thing's bounds.
    at: BTreeMap<u64, [DVec2; 2]>,
}

/// The level for a thing within `b`, and its cells there.
fn cells(b: [DVec2; 2]) -> (i32, [Cell2; 2]) {
    let level = ((b[1] - b[0]).max_element() / CELL).log2().ceil().clamp(0.0, f64::from(LEVELS)) as i32;
    (level, cells_at(level, b))
}

/// The first and the last cell of `level` that `b` touches.
fn cells_at(level: i32, b: [DVec2; 2]) -> [Cell2; 2] {
    let side = CELL * 2f64.powi(level);
    b.map(|p| ((p.x / side).floor() as i64, (p.y / side).floor() as i64))
}

impl Grid {
    fn put(&mut self, n: u64, b: [DVec2; 2]) {
        let (level, [lo, hi]) = cells(b);
        let cells = self.levels.entry(level).or_default();
        for x in lo.0..=hi.0 {
            for z in lo.1..=hi.1 {
                cells.entry((x, z)).or_default().insert(n);
            }
        }
        self.at.insert(n, b);
    }

    fn take(&mut self, n: u64) {
        let Some(b) = self.at.remove(&n) else { return };
        let (level, [lo, hi]) = cells(b);
        let Some(cells) = self.levels.get_mut(&level) else { return };
        for x in lo.0..=hi.0 {
            for z in lo.1..=hi.1 {
                if let Some(c) = cells.get_mut(&(x, z)) {
                    c.remove(&n);
                    if c.is_empty() {
                        cells.remove(&(x, z));
                    }
                }
            }
        }
        if cells.is_empty() {
            self.levels.remove(&level);
        }
    }

    /// The things whose bounds reach over `b`.
    fn near(&self, b: [DVec2; 2]) -> BTreeSet<u64> {
        let mut out = BTreeSet::new();
        for (&level, cells) in &self.levels {
            let [lo, hi] = cells_at(level, b);
            // By columns, of which there are no more than are filled, however large `b` is.
            let mut x = lo.0;
            while let Some((&(at, _), _)) = cells.range((x, i64::MIN)..).next().filter(|(c, _)| c.0 <= hi.0) {
                out.extend(cells.range((at, lo.1)..=(at, hi.1)).flat_map(|(_, c)| c));
                x = at.saturating_add(1);
                if at == i64::MAX {
                    break;
                }
            }
        }
        let over = |[lo, hi]: [DVec2; 2]| lo.cmple(b[1]).all() && hi.cmpge(b[0]).all();
        out.retain(|n| self.at.get(n).is_some_and(|b| over(*b)));
        out
    }
}
