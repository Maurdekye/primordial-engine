//! (Regions, step 4) Two sides of a session were apart and meet again. Most cells only one of them did anything in; the others are
//! worked out again here, with the actions of both, in a small world beside the game.
//!
//! **Inside** is everything that lies in those cells, and whatever joins. **Outside** is all the rest, and of that one side has
//! the right history for each cell. The small world steps only what is inside. So it has to notice when the two have anything
//! to do with each other, and take in what does. It asks that of each frame, after it is stepped:
//!
//! - **What moves inside** takes in all it looks at, and so does what moved there in the old history of the side that has that
//!   right: what leaned on something that is elsewhere now goes on otherwise.
//! - **What moves or changes outside** joins if it meets something inside that can move, or a fixed thing that isn't as it was.
//! - **What an action needs** joins, and so does what it did if its verdict went by something inside that was written since.
//! - **What goes into one of the cells** joins, and what hangs below something inside that was written.
//!
//! **A place in which time stood still** wakes here by itself, as in the running world ([`super::wakes`]): its state at the start of the
//! frame at which the first of both sides came has its minute, on the spot, and comes in as of that frame. When a side saw it wake
//! counts for nothing. That takes all that lies there, so a place in which something inside lies joins as a whole once it begins to
//! stand or wakes.
//!
//! **A place that this machine used without its real state** ([`About::with_copies`]) begins with that state instead of either side's: at the
//! frame at which the first one came it wakes from the copy, as any place does in which time stood. What lay there before in this machine's
//! own history isn't looked at, but what came of that elsewhere is part of the old history like everything else.
//!
//! **A place that a side used, or that something went into, without its real state** ([`About::with_begun`]), and of which there is no copy,
//! begins with the first kept state that has it on the side whose version is the newer one; or with nothing, if both began it so; or not at
//! all, if nobody ever had it: then it isn't here afterwards either, and what went there waits in it. What a side had put into it before
//! that comes along ([`Again::waited`]): it lies there, and nothing else says so.
//!
//! **Without some edits** ([`About::without`]) there is one history instead of two, and it stands for both sides: these edits are left out,
//! and what they made or moved is outside like anything else that came of the old history ([`super::without`]).
//!
//! What joins comes in with its whole group, as of the newest kept state from before that frame ([`Past`]), and the small world
//! goes back to there, in its new history. Something fixed that is as it was takes in nothing and brings in nothing: the ground
//! comes in, and what else stands on it doesn't. What joined for nothing costs work and changes nothing.
//!
//! **Scripts of things inside run there,** as if all of the world were there: whatever one asked for by its id or did something to joins, and so does whatever is where it searched, and the frame is stepped
//! once more with that ([`super::script_runs`]). The other way round one that runs outside joins if on its side it did something to a thing inside, or went by one that has changed or by where one is. One
//! that has nothing to do with anything inside stays away, and nor does one matter that is a machine's own. What lies in no place is in every small world, and its scripts run there as anywhere.
//! What comes of a script on its side and can't be told from what it went by ends the small world ([`Failed::Scripts`], [`Again::is_moved_from_elsewhere`], [`Again::differs_nowhere`]). What scripts may
//! use together isn't looked at: here fewer of them run than in the whole world.

use std::cell::{Cell, RefCell};

use pe_core::coords::CellKey;
use pe_physics::GroupedImage;
use pe_seams::noted::Made;
use pe_seams::presence::Presences;
use pe_seams::returning::{Cube, LeftOut, Newest, NotThere, OpenWhy, SideHas, StillOpen};
use pe_seams::{Class, Needs};
use pe_world::World;
use pe_world::here::{CellState, Found, Here, Known, cells_around, named_by};
use pe_world::places::Places;
use pe_world::presence::event_of;
use pe_world::walk::CellsNow;

use super::acted::{Acted, Shared};
use super::boxes::Boxes;
use super::by_group::groups_of;
use super::by_what::{ByWhat, Inside};
use super::cells::{Arrival, came_before, whole_things_of};
use super::notes::{Act, Area, Notes, Since, Trail, Went, rows_of};
use super::past::{Looked, PastError, PastPart, is_among};
use super::script_runs::RanBy;
use super::stood::{CAUGHT_UP, FixedAround, StoodStill};
use super::*;

/// What one side kept of its history.
#[derive(Clone, Debug, Default)]
pub struct Past {
    /// States at the start of frames, by group.
    pub states: BTreeMap<Frame, (World, Arc<Keyframe>)>,
    pub notes: Notes,
    /// A place in memory in one of the states is this side's only as long as nobody else was there later.
    pub newest: Newest,
    /// The places that somebody of this side gave, by the state ([`Self::add`]). They have them right, though by `newest` somebody was there later: it was they.
    pub given: BTreeMap<Frame, BTreeSet<Cube>>,
}

/// Why nothing came of it. The caller works out more the other way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// There is no state from far enough back that both sides have.
    NoState,
    /// A script from elsewhere reaches into what lies in no place, and it can't be told which. Every machine finds the same.
    Scripts,
    /// The physics or the world refused something.
    Refused,
    /// Something inside may hang on something that nobody has.
    Open,
    /// The same thing would join again and again.
    Stuck,
    /// It needs more of a side's history than it was given: [`Again::lacks`] says of what. With that ([`Again::give`]) it goes on.
    Lacks,
    /// Something inside has to do with what another small world works out ([`super::all_again`]): the two are one.
    Meets,
}

/// What of the two sides' histories is still needed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lacks {
    /// By side: places, with `true` those with all that is in them, each from the state of this frame on.
    pub places: [BTreeMap<(CellKey, bool), Frame>; 2],
    /// Things that an action needs and that lie in no place given. Where they lay is for the notes to say that the sorting went by.
    pub things: BTreeSet<ObjectId>,
}

impl Lacks {
    pub fn is_empty(&self) -> bool {
        self.places.iter().all(BTreeMap::is_empty) && self.things.is_empty()
    }
}

/// What a place begins with that wasn't there with its real state before both sides came to it ([module docs](self)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begun {
    /// The first kept state that this side has of it.
    Of(usize),
    /// Nothing.
    Empty,
    /// The first kept state that anybody has of it; if nobody has any, it stays away.
    Any,
}

/// What came of it, as of a frame.
#[derive(Clone, Debug)]
pub struct Worked {
    /// Everything inside. It replaces what lies in the cells and what there is of its things elsewhere.
    pub arrival: Arrival,
    /// What an old history has and the new one doesn't, with no mark of having gone.
    pub absent: BTreeSet<ObjectId>,
    /// Places that nobody has: of these it knows only what went there.
    pub nobodys: BTreeSet<CellKey>,
    /// The cells that began with a copy, each with the frame up to which that was right: somebody may have been there after that, and what they did isn't in it. What began with a side's own
    /// state isn't among them ([`super::joined`]): that was right there, and all that both sides did from then on was worked out.
    pub since: BTreeMap<CellKey, Frame>,
}

/// How much was done, for tests and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub stepped: u64,
    /// How often it went back, and how many things joined.
    pub back: u64,
    pub joined: u64,
    /// The trails and moves of both histories that were gone over for what moved since a kept state ([`Since`]).
    pub gone_over: u64,
    /// Boxes of which it was asked what lies around them in a kept state, and those for which that was looked up there ([`Nearby`], [`Again::need`]).
    pub boxes: u64,
    pub looked_up: u64,
    /// Places that were wanted before the frame they come in at, and that nobody had from so early.
    pub later: u64,
}

/// How far around what meets something else joins at once, m, so that it doesn't go back for each of them.
const BESIDE: f64 = 2.0;
/// How much farther around a box a kept state is looked into than was asked, m: whatever moves no farther than that finds it known.
const MARGIN: f64 = 1.0;

/// A state of the small world, to go back to.
struct Save {
    world: World,
    key: Arc<Keyframe>,
    vector: Vector,
}

/// The small world ([module docs](self)).
pub struct Again<W: WorldModel> {
    /// On the heap: a small world is handed on by value, and in a debug build that took more than the stack of a test's thread.
    r: Box<ReplicaImpl<W>>,
    past: [Past; 2],
    /// The cells that only one side has right. Of any other cell outside both have the same.
    right: BTreeMap<CellKey, usize>,
    /// [`Self::guesses`].
    guesses: BTreeSet<CellKey>,
    /// [`Self::is_held_up`].
    lies_here: BTreeMap<ObjectId, CellKey>,
    /// A place that was wanted as of a frame, and that nobody who was there has.
    nobody_has: Option<(CellKey, Frame)>,
    /// Those of `cells` that were wanted before the frame they come in at, and that neither side has from so early: they come in as they were to ([`Self::whole_places`]).
    later: BTreeSet<CellKey>,
    /// The cells to work out, with the frame each comes in at.
    cells: BTreeMap<CellKey, Frame>,
    /// Those of them that it was to work out from the start: whatever else it took in may be somebody else's.
    planned: BTreeSet<CellKey>,
    /// [`Self::stops_when_open_for`]
    open_for: Option<u64>,
    /// Since when what is a guess in one of `planned` has been one in there, and those places themselves ([`Self::note_what_is_open`]).
    open_since: (BTreeMap<ObjectId, Frame>, BTreeMap<CellKey, Frame>),
    /// It stopped for these ([`Self::is_open_for_good`]).
    stopped_for: Option<(BTreeSet<ObjectId>, BTreeSet<CellKey>)>,
    entries: Arc<BTreeMap<Frame, Vec<SignedEntry>>>,
    /// The frames of which both sides have a state.
    kept: BTreeSet<Frame>,
    saves: BTreeMap<Frame, Save>,
    /// What inside was moved or written since it came in, in the new history or an old one, and in which frame first.
    touched: BTreeMap<ObjectId, Frame>,
    /// Things outside that have to come in and were made only after the state they would come in with: whatever makes them is
    /// stepped.
    wanted: BTreeSet<ObjectId>,
    /// Things that a side made in one of the cells since that is worked out. If the new history makes them too, they are inside; if
    /// not, they never were, wherever they lie on that side now.
    made: BTreeSet<ObjectId>,
    /// Things that an action asked for and that nobody has or makes, and those that have no children but the ones inside.
    never: BTreeSet<ObjectId>,
    closed: BTreeSet<ObjectId>,
    /// What joined already, and with which state.
    joined: BTreeSet<(ObjectId, Frame)>,
    /// Whatever was inside at some time, or came of an action that was stepped.
    seen: BTreeSet<ObjectId>,
    /// What went in a step here, by whatever, and in which first. The world itself knows that of a deleted thing for 90 s only, and of the body of somebody who left not at all ([`Self::gone_here`]).
    gone: BTreeMap<ObjectId, Frame>,
    lacks: Lacks,
    /// What was asked for and answered, with something or not: whoever has more of it isn't there.
    answered: Lacks,
    /// The boxes around which all of a side's history is known to be here, by the thing each was asked for, with the state; and those around which it is known not to be.
    whole: [BTreeMap<Asker, (Frame, Area)>; 2],
    lacking: [BTreeMap<Asker, (Frame, Area)>; 2],
    /// What lies around the boxes that were asked about last, by side ([`Self::near`]).
    nearby: RefCell<[Around; 2]>,
    /// What is known of the cubes of the state that was asked about last, by side ([`Past::lacks_by`]).
    looked: RefCell<[Looked; 2]>,
    /// Where all that was inside at some time lay in the kept state that was asked about last, by side ([`Self::lay`]).
    lain: RefCell<[Option<Lain>; 2]>,
    /// How often it went back: `touched` has lost some then.
    back: u64,
    /// The scripts' lines of each side by what they go by, once they were asked for.
    by_what: RefCell<[Option<ByWhat>; 2]>,
    /// Compares each answer with one that nothing was kept for. For tests.
    checks: bool,
    /// The places that have to join as a whole for what happened in the frame that was stepped last.
    turned: BTreeSet<CellKey>,
    /// The places that woke in that frame: the fixed things around have to be there for their minute.
    woke: Vec<CellKey>,
    /// Who arrived in the frame that was stepped last, and the box in which something could have been in their way, or moved them on: a body looks there as anything looks where it moves.
    arrived: Vec<(ObjectId, Area)>,
    /// Whether one of these woke in that frame, so that the state kept there has its minute already ([`Self::woke_already`]).
    woke_with: bool,
    /// The frame that was stepped last, as long as what joins at it isn't known.
    due: Option<Frame>,
    /// Whose machine this is ([`Self::counts_for`]), and what of the actions they and each of the others were both to have, by the
    /// frame that begins with them in.
    me: Option<MemberKey>,
    acted: BTreeMap<Frame, Shared>,
    /// The cells that other small worlds work out, by their numbers; what a side made in one of them; and which of them something
    /// inside had to do with.
    others: BTreeMap<CellKey, usize>,
    /// Places that begin from a copy of their real state, by the frame ([`About::with_copies`]).
    copies: BTreeMap<Frame, Vec<Arc<Arrival>>>,
    /// The places that begin so, or from a copy, with the side whose they are if one's: of the others, what they had put there comes along.
    begun: BTreeMap<CellKey, Option<usize>>,
    /// Those that count as they come out here, since nobody knows any better ([`Begun::Any`]).
    best: BTreeSet<CellKey>,
    /// The first frame the two sides don't share.
    apart: Frame,
    /// What a side didn't have where it lies here, by the frame ([`Self::note_what_is_not_there`]).
    not_there: BTreeMap<Frame, Vec<NotThere>>,
    /// Those of them that nobody has.
    nobodys: BTreeSet<CellKey>,
    /// [`Worked::since`].
    since: BTreeMap<CellKey, Frame>,
    without: BTreeSet<EntryRef>,
    /// The pushes of the frame that was stepped last that are of nothing inside: stepped for what they leave of their authors' budgets.
    spent: BTreeSet<EntryRef>,
    made_there: BTreeMap<ObjectId, usize>,
    met: BTreeSet<usize>,
    /// What moved on each side since the last kept state, up to the frame that was looked at last ([`Self::then`]).
    then: RefCell<[Option<Arc<Since>>; 2]>,
    /// How often that began anew, by side.
    begun_anew: Cell<[u64; 2]>,
    gone_over: Cell<u64>,
    looked_up: Cell<[u64; 2]>,
    /// [`Self::marked`].
    marks: BTreeMap<CellKey, (Frame, String)>,
    pub counts: Counts,
}

/// Whose box it is that something is asked of, and which of theirs in the same step: a thing has several where it was on another side, or looked farther.
type Asker = (ObjectId, u32);

/// Each with whose it is.
fn askers<'a>(asks: &'a [(ObjectId, Area)]) -> impl Iterator<Item = Asker> + 'a {
    let mut had: BTreeMap<ObjectId, u32> = BTreeMap::new();
    asks.iter().map(move |(x, _)| {
        let n = had.entry(*x).or_default();
        *n += 1;
        (*x, *n)
    })
}

/// What lies around a box in a kept state, and what moved there since. Hundreds of steps ask about the same state, most of them with the same boxes: what rests asks what it asked before.
struct Nearby {
    /// The bodies that lay in this box in that state, each with its boxes.
    around: Area,
    lay: Vec<(ObjectId, Vec<Area>)>,
    /// The box that was asked about last, and what lay or looked into it, up to the trail with this number. `None` once these are gathered anew.
    asked: Area,
    met: Option<(BTreeSet<ObjectId>, usize)>,
}

/// That of all boxes on one side, for its state at `from`.
#[derive(Default)]
struct Around {
    from: Option<Frame>,
    /// [`Again::begun_anew`]
    begun: u64,
    by: BTreeMap<Asker, Nearby>,
}

/// Where all that was inside at some time lay in a kept state ([`Then::lay`]), and what that was found for. What was seen only grows, and what was touched too until it goes back.
struct Lain {
    from: Frame,
    back: u64,
    seen: usize,
    touched: usize,
    boxes: Arc<Boxes>,
}

/// A side's history from the start of a kept state up to a frame, that itself with it.
struct Then<'a> {
    world: &'a World,
    key: &'a Keyframe,
    image: &'a GroupedImage,
    places: Places,
    /// What moved in that time.
    since: Arc<Since>,
    origin: Pos,
}

impl Past {
    /// `since`: what moved from the state on that it is kept for.
    fn then(&self, since: Arc<Since>, origin: Pos) -> Option<Then<'_>> {
        let (world, key) = self.states.get(&since.from)?;
        Some(Then { world, key, image: groups_of(key)?, places: world.places(), since, origin })
    }

    /// Whether it has everything there was at `k`.
    fn is_all(&self, k: Frame) -> bool {
        self.states.get(&k).is_some_and(|(w, _)| w.here().is_all())
    }

    /// Whether it has this cell at `k`, and as it was then.
    pub(super) fn has_cell(&self, k: Frame, c: &CellKey) -> bool {
        self.states.get(&k).is_some_and(|(w, _)| self.is_right(k, w, &(*c, false)))
    }

    /// Whether what `world`, its state at `k`, has of a cube is right: it is here, and nobody else had it later.
    fn is_right(&self, k: Frame, world: &World, cube: &Cube) -> bool {
        world.here().has(&cube.0) && self.is_newest(k, world, cube)
    }

    /// Whether nobody else had any of it later that `world`, its state at `k`, has of a cube.
    pub(super) fn is_newest(&self, k: Frame, world: &World, cube: &Cube) -> bool {
        let since = |known: &Known| if let CellState::Whole { since } = known.state { Some(since) } else { None };
        let of = world.here().of_cube(&cube.0, cube.1);
        let given = |cube: &Cube| self.given.get(&k).is_some_and(|g| is_among(g, cube));
        let is = |c: Cube, known| since(known).is_none_or(|s| given(&c) || self.newest.is(&c, s, k));
        of.iter().all(|(c, known)| is((*c, known.within), known))
    }

    fn has(&self, k: Frame, x: ObjectId) -> bool {
        self.states.get(&k).is_some_and(|(w, _)| w.store().exists(x) || w.went_from(x).is_some())
    }
}

impl Then<'_> {
    /// The bodies that lay or looked into each of `areas` at some time. All at once: the cells are looked up and the boxes of a group
    /// read only once, however many of its things are asked about.
    fn near(&self, areas: &[Area]) -> Vec<BTreeSet<ObjectId>> {
        let near = |(area, lay): (&Area, Vec<(ObjectId, Vec<Area>)>)| {
            let looked = self.since.looked.meeting(area).into_iter().map(|i| self.since.trails[i].id);
            looked.chain(lay.into_iter().map(|(x, _)| x)).collect()
        };
        areas.iter().zip(self.lay_in(areas)).map(near).collect()
    }

    /// What has no body and is somewhere in `areas` in the kept state: a script finds it there too.
    fn bare_in(&self, areas: &[Area]) -> BTreeSet<ObjectId> {
        if areas.is_empty() {
            return BTreeSet::new();
        }
        let cells = self.world.cells_now();
        let of = |area: &Area| {
            let all = area.corners(self.origin).map(|(lo, hi)| cells.things_in(&cells_around(lo, hi)));
            let is_in = |x: &ObjectId| point_of(self.world, self.origin, *x).is_some_and(|p| area.has(&p));
            let all = self.world.with_all_below(all.unwrap_or_default()).into_iter();
            all.filter(|x| !self.image.holds(*x)).filter(is_in).collect::<Vec<_>>()
        };
        areas.iter().flat_map(of).collect()
    }

    /// The bodies that lay in each of `areas` in the kept state, each with its boxes. It is asked once for all of them, as [`Self::near`] says.
    fn lay_in(&self, areas: &[Area]) -> Vec<Vec<(ObjectId, Vec<Area>)>> {
        if areas.is_empty() {
            return Vec::new();
        }
        let cells = self.world.cells_now();
        let parts = |area: &Area| {
            let Some((lo, hi)) = area.corners(self.origin) else { return Vec::new() };
            let parts = self.world.with_all_below(cells.things_in(&cells_around(lo, hi)));
            parts.into_iter().filter(|&x| self.image.holds(x)).collect::<Vec<_>>()
        };
        let parts: Vec<Vec<ObjectId>> = areas.iter().map(parts).collect();
        let all: BTreeSet<ObjectId> = parts.iter().flatten().copied().collect();
        let (fixed, moving): (Vec<ObjectId>, Vec<ObjectId>) = all.into_iter().partition(|&x| self.image.has_static(x));
        let mut lay: BTreeMap<ObjectId, Vec<Area>> = BTreeMap::new();
        for (x, _, b) in self.key.shape_tree_boxes_of(&moving).unwrap_or_default() {
            lay.entry(x).or_default().push(Area::of(&b));
        }
        lay.extend(fixed.into_iter().filter_map(|x| Some((x, vec![Area::of_body(self.world, self.origin, x)?]))));
        let there = |(area, parts): (&Area, Vec<ObjectId>)| {
            let boxes = parts.into_iter().filter_map(|x| Some((x, lay.get(&x)?)));
            boxes.filter(|(_, b)| b.iter().any(|b| b.meets(area))).map(|(x, b)| (x, b.clone())).collect()
        };
        areas.iter().zip(parts).map(there).collect()
    }

    /// Whether `x` is one of `of`, but not fixed and `was` it all the time.
    fn counts(&self, of: &BTreeSet<ObjectId>, was: &dyn Fn(&ObjectId) -> bool, x: &ObjectId) -> bool {
        of.contains(x) && !(self.image.has_static(*x) && was(x))
    }

    /// Where those of `of` lay in the kept state.
    fn lay(&self, of: &BTreeSet<ObjectId>, was: &dyn Fn(&ObjectId) -> bool) -> Vec<Area> {
        let (fixed, moving): (Vec<ObjectId>, Vec<ObjectId>) = of.iter().partition(|&&x| self.image.has_static(x));
        let mut lay: Vec<Area> =
            fixed.into_iter().filter(|x| !was(x)).filter_map(|x| Area::of_body(self.world, self.origin, x)).collect();
        lay.extend(self.key.shape_tree_boxes_of(&moving).unwrap_or_default().iter().map(|(_, _, b)| Area::of(b)));
        lay
    }

    /// Whether each of `areas` meets a box that one of `of` had at some time, but for what is fixed and `was` it all the time. `lay`: [`Self::lay`] of the same.
    fn met(
        &self,
        of: &BTreeSet<ObjectId>,
        was: impl Fn(&ObjectId) -> bool,
        lay: impl FnOnce() -> Arc<Boxes>,
        areas: &[Area],
    ) -> Vec<bool> {
        if areas.is_empty() {
            return Vec::new();
        }
        let counts = |x: &ObjectId| self.counts(of, &was, x);
        let lay = lay();
        let went = |a: &Area| self.since.looked.meeting(a).into_iter().any(|i| counts(&self.since.trails[i].id));
        areas.iter().map(|a| lay.any(a) || went(a)).collect()
    }

    /// The cells `x` lay in.
    fn cells_of(&self, x: ObjectId) -> impl Iterator<Item = CellKey> + '_ {
        let thing = self.places.home(x).and_then(|h| h.thing).unwrap_or(x);
        let went = [Some(x), Some(thing).filter(|t| *t != x)].into_iter().flatten();
        let went = went.filter_map(|x| self.since.went.get(&x)).flatten().copied();
        self.places.cell(x).into_iter().chain(went)
    }
}

/// Whether something of place `c` is a guess on this side in its state at `k`.
fn is_guess(p: &Past, k: Frame, c: &CellKey) -> bool {
    let Some((w, _)) = p.states.get(&k) else { return false };
    let open = w.open();
    open.cells.contains_key(c)
        || !open.things.is_empty() && w.things_in(&[(*c, false)]).iter().any(|x| open.things.contains_key(x))
}

/// What lies in place `c` of `w` and is a guess there that nothing in a small world ends. One that is a guess only for a place that isn't there isn't among them: that place may come in too.
fn in_doubt(w: &World, c: &CellKey) -> Vec<ObjectId> {
    let open = w.open();
    if open.things.is_empty() {
        return Vec::new();
    }
    let is = |x: &ObjectId| open.things.contains_key(x) && !open.away.contains(x);
    w.things_in(&[(*c, false)]).into_iter().filter(is).collect()
}

/// Where `x` is, as a box of no size.
fn point_of(w: &World, origin: Pos, x: ObjectId) -> Option<Area> {
    let at = (w.store().world_transform(x)?.pos - origin).0;
    Some(Area { lo: at, hi: at })
}

/// Whether nothing of `w` is a guess in the places that are `worked` out, nor these themselves. Any other place is right without it: the others have it right and give it once a return is in, and until then
/// all in it is a guess anyway, or it is right here already. If a guess that lies there had touched anything elsewhere, that would be one too. (Case 44: what somebody's body stood on, far from all that was
/// worked out, had been a guess as the two parted, for both of them, and was another by the time it was none. Every return of the other one came to nothing because of it. Case 45, `l45-1050e`: the same with a
/// body itself, in a place that nobody had to give, and all they had built apart was lost.)
fn is_known_in(w: &World, worked: impl Fn(&CellKey) -> bool) -> bool {
    let open = w.open();
    if open.things.is_empty() && open.cells.is_empty() {
        return true;
    }
    let places = w.places();
    !open.cells.keys().any(&worked) && open.things.keys().all(|x| places.cell(*x).is_some_and(|c| !worked(&c)))
}

/// What of `a`, which is from a state at `k`, is a guess in it and turned out to be right on one of the two sides: there it is none in that state or in the first later one in which it's here for certain,
/// and just as it is in `a`. Somebody who has only just come in has guesses for some seconds, and may lose the others before they end. In the small world nothing would end them, and whatever comes
/// near one would be one too (case 44: who lost everybody two seconds after they had come in never got a return in). What moved meanwhile stays a guess: nobody can say how it was.
fn is_known_by_now(past: &[Past; 2], k: Frame, a: &mut World) {
    let open = a.open();
    if open.things.is_empty() && open.cells.is_empty() {
        return;
    }
    let later = |s: usize| past[s].states.range(k..).map(|(_, (w, _))| w);
    let right = |x: &ObjectId| {
        let sure = |w: &&World| w.store().exists(*x) && !w.open().things.contains_key(x);
        // But for the digest of its body, which is written only now and then.
        (0..2).any(|s| later(s).find(sure).is_some_and(|w| a.same_but_digest(w, *x)))
    };
    let things: Vec<ObjectId> = open.things.keys().filter(|x| right(x)).copied().collect();
    a.are_certain(things);
    // A place that is one by itself: all that lies in it is as it was there when it was none any more, and nothing else was. A place is one mostly because something may be missing from it, and that would be gone
    // for everybody once this is put in. So whatever lies there by then and not here has come in since by that side's own word: it lay elsewhere for certain, or was made only later (@chunks-reviewer,
    // @engine-architect). When it was made is said by itself, to the second; one of that very second counts as missing. The notes can't say it: what was missing comes back as an action wakes its place, and that
    // action may push it in the same frame.
    let left = &a.open().things;
    let places = a.places();
    let lies: BTreeSet<CellKey> = left.keys().filter_map(|x| places.cell(*x)).collect();
    let came_since = |s: usize, c: &CellKey, y: &ObjectId, w: &World| {
        let elsewhere = |(w, _): &(World, Arc<Keyframe>)| {
            !w.open().things.contains_key(y) && w.places().cell(*y).is_some_and(|d| d != *c)
        };
        let by_then = pe_sim::Node::made_at(w.steps_before().saturating_add(k.0));
        w.store().node(*y).made > by_then || past[s].states.get(&k).is_some_and(elsewhere)
    };
    let closed = |c: &CellKey| {
        let here = a.things_in(&[(*c, false)]);
        let same = |s: usize| {
            let Some(w) = later(s).find(|w| w.here().has(c) && !w.open().cells.contains_key(c)) else { return false };
            let there = w.things_in(&[(*c, false)]);
            here.iter().all(|x| there.contains(x) && a.same_but_digest(w, *x))
                && there.iter().all(|y| here.contains(y) || came_since(s, c, y, w))
        };
        !lies.contains(c) && (0..2).any(same)
    };
    let cells: BTreeMap<CellKey, bool> = a.open().cells.keys().filter(|c| closed(c)).map(|c| (*c, false)).collect();
    a.close_cells(&cells);
}

/// Whether somebody did this for its own sake: an edit, whoever or whatever made it, or an admin's `Clear` and what goes with an edit of theirs ([`pe_world::Input::Calls`]).
pub(super) fn is_on_purpose(e: &SignedEntry) -> bool {
    let input = || pe_world::Input::decode(&e.entry.payload);
    match e.entry.class {
        Class::Edit => true,
        Class::Input => matches!(input(), Some(pe_world::Input::Clear { .. } | pe_world::Input::Calls(_))),
        _ => false,
    }
}

/// What this did to `x`, for the log, if it was done on purpose.
fn did_to(e: &SignedEntry, x: ObjectId) -> Option<&'static str> {
    use pe_world::edit::{Op, Target};
    if !is_on_purpose(e) {
        return None;
    }
    let Some((tx, _)) = pe_world::branch::decode_edit(e).filter(|_| e.entry.class == Class::Edit) else {
        return Some("cleared");
    };
    let of = |op: &Op| match op {
        Op::Create { .. } | Op::Copy { .. } => ("made", None),
        Op::Undelete { id } | Op::Bring { id, .. } => ("brought back", Some(*id)),
        Op::Delete { id: Target::Existing(id) } => ("deleted", Some(*id)),
        Op::Reparent { id: Target::Existing(id), .. } => ("hung elsewhere", Some(*id)),
        Op::SetRow { id: Target::Existing(id), .. }
        | Op::SetField { id: Target::Existing(id), .. }
        | Op::RemoveRow { id: Target::Existing(id), .. } => ("changed", Some(*id)),
        _ => ("changed", None),
    };
    let all: Vec<(&'static str, Option<ObjectId>)> = tx.ops.iter().map(of).collect();
    let own = all.iter().find(|(_, of)| *of == Some(x)).or(all.first());
    Some(own.map_or("changed", |(what, _)| what))
}

/// `a` came into the small world by itself, or with what is above it: that says nothing of the places it lies in, but for its own guesses. Where one is worked out, its own mark came with all that lies there, and where
/// none is, whatever may be missing is asked for. A mark that came along with a thing that is certain would never end: nothing in the small world does that, and [`is_known_by_now`] needs all that lies there for it
/// (case 45, `l45-1061b`: a return that was done didn't go in, and was worked out once more).
///
/// `without`: places that the other side has for certain without something of `a` that lies there ([`Again::differs_there`]). Then the doubt is all that says so.
fn says_only_of_itself(a: &mut World, without: &BTreeSet<CellKey>) {
    let open = a.open();
    if open.cells.is_empty() {
        return;
    }
    let places = a.places();
    let lies = open.things.keys().filter_map(|x| places.cell(*x));
    let been = open.things.keys().filter_map(|x| open.been.get(x)).flat_map(|b| b.cells.iter().copied());
    let guessed: BTreeSet<CellKey> = lies.chain(been).collect();
    let others: BTreeMap<CellKey, bool> =
        open.cells.keys().filter(|c| !guessed.contains(c) && !without.contains(c)).map(|c| (*c, false)).collect();
    a.close_cells(&others);
}

/// What of a replica small worlds are made with, on whatever thread ([`ReplicaImpl::seed`]).
pub(super) struct Seed<W> {
    world: W,
    config: ReplicaConfig,
    registry: Arc<pe_physics::RegistrySnapshot>,
    /// To run the scripts with, a fork for each small world. `None` where there can't be one, though the world has scripts.
    runner: Option<Option<Box<dyn ScriptRunner>>>,
}

/// What a small world is about ([`ReplicaImpl::again`]).
#[derive(Clone, Debug, Default)]
pub struct About {
    pub apart: Frame,
    /// Each with the frame from which it has to be worked out.
    pub cells: BTreeMap<CellKey, Frame>,
    /// The cells that only one side has right.
    pub right: BTreeMap<CellKey, usize>,
    pub entries: Arc<BTreeMap<Frame, Vec<SignedEntry>>>,
    /// The cells that other small worlds work out, by their numbers.
    pub(super) others: BTreeMap<CellKey, usize>,
    /// The real state of places among `cells` in which time stood until the frame given there.
    pub(super) copies: Vec<Arc<Arrival>>,
    /// Cells among `cells` that weren't there with their real state on both sides.
    pub(super) begun: BTreeMap<CellKey, Begun>,
    /// Edits that count for nothing.
    pub(super) without: BTreeSet<EntryRef>,
    /// [`Self::own_only`].
    pub(super) own_only: bool,
}

impl About {
    pub fn new(
        apart: Frame,
        cells: BTreeMap<CellKey, Frame>,
        right: BTreeMap<CellKey, usize>,
        entries: BTreeMap<Frame, Vec<SignedEntry>>,
    ) -> About {
        About { apart, cells, right, entries: Arc::new(entries), ..About::default() }
    }

    /// These cells begin with the state in `copies`, each at exactly the frame it is named with: that at which the first one came to it.
    /// All cells of one copy come at the same frame.
    pub fn with_copies(self, copies: Vec<Arc<Arrival>>) -> About {
        About { copies, ..self }
    }

    /// These cells begin so, instead of with the last state from before their frame.
    pub fn with_begun(self, begun: BTreeMap<CellKey, Begun>) -> About {
        About { begun, ..self }
    }

    /// These edits are left out. The actions still have them: two who were both to have them did.
    pub fn without(self, without: BTreeSet<EntryRef>) -> About {
        About { without, ..self }
    }

    /// The other side's states of `apart` lack something that was done before: what is worked out from there on begins with this side's.
    pub fn own_only(self) -> About {
        About { own_only: true, ..self }
    }
}

impl<W: WorldModel<Saved = World> + Clone> ReplicaImpl<W> {
    /// This machine's own history, as far back as it has states of it and wrote it down ([`ReplicaImpl::take_notes`]). `None` too
    /// while some of it is still to be stepped again.
    pub fn past(&self) -> Option<Past> {
        self.past_by(self.sure_notes()?.clone())
    }

    /// The same for whoever needs it only up to `to`: also while something is stepped again from a later frame on ([`Self::changes_from`]). It ends there: a small world looks at later states
    /// too, for whether a guess turned out right, and one of those may be taken back a moment later (@chunks-reviewer).
    pub fn past_up_to(&self, to: Frame) -> Option<Past> {
        let from = self.changes_from();
        from.is_none_or(|f| to < f).then_some(())?;
        let all = self.past_by(self.notes()?.clone())?;
        Some(match from {
            Some(f) => all.below(f),
            None => all,
        })
    }

    /// All of it, or else what there is up to `to`.
    pub(super) fn past_for(&self, to: Frame) -> Option<Past> {
        self.past().or_else(|| self.past_up_to(to))
    }

    /// The newest state at or before `f` in [`Self::past_for`] that, without a copy of all that was written down.
    pub(super) fn kept_at(&self, f: Frame) -> Option<Frame> {
        self.notes()?;
        let known = self.sure_notes().is_some() || self.changes_from().is_none_or(|from| f < from);
        known.then(|| self.states_of_past().range(..=f).next_back().map(|(k, _)| *k))?
    }

    fn past_by(&self, notes: Notes) -> Option<Past> {
        Some(Past { states: self.states_of_past(), notes, newest: Newest::default(), given: BTreeMap::new() })
    }

    /// Every state that is this machine's history.
    pub(super) fn states_of_past(&self) -> BTreeMap<Frame, (World, Arc<Keyframe>)> {
        let ring = self.ring.frames().filter_map(|f| Some((f, self.ring.get(f)?)));
        let first = self.first.iter().map(|(f, k)| (*f, k));
        let derived = self.derived.iter().map(|(f, k)| (*f, k)).filter(|(f, k)| self.derived_current(*f, k));
        // A preview is nobody's history.
        let all = first.chain(ring).filter(|(f, k)| self.key_current(*f, k)).chain(derived);
        let states = all.filter(|(_, key)| groups_of(&key.image).is_some());
        let states = states.map(|(f, key)| (f, (key.world.clone(), key.image.clone())));
        // From before the last joining, while somebody else is still away.
        let mut all: BTreeMap<Frame, _> = self.before.iter().flat_map(|b| b.states.clone()).collect();
        all.extend(states);
        all
    }

    /// What it takes to make a small world, on any thread.
    pub(super) fn seed(&self) -> Seed<W> {
        let registry = Arc::new(self.physics.registry_snapshot());
        Seed { world: self.world.clone(), config: self.config.clone(), registry, runner: self.copy_runner() }
    }

    /// [`Seed::again`] at once.
    pub fn again(
        &self,
        apart: Frame,
        cells: &BTreeMap<CellKey, Frame>,
        right: BTreeMap<CellKey, usize>,
        past: [Past; 2],
        entries: BTreeMap<Frame, Vec<SignedEntry>>,
    ) -> Result<Again<W>, Failed> {
        self.seed().again(apart, cells, right, past, entries)
    }

    /// The same for all that `about` says.
    pub fn again_about(&self, about: About, past: [Past; 2]) -> Result<Again<W>, Failed> {
        self.seed().begin(about, past).map_err(|(why, _)| why)
    }
}

impl<W: WorldModel<Saved = World> + Clone> Seed<W> {
    /// A small world for `cells`, each with the frame from which it has to be worked out ([`Again`]). `right` names the cells that
    /// only one of `past` has right, by its place there; `entries` are the actions of both sides, by frame and in the agreed order.
    /// `past` has at least all of `cells`, on one side or the other; what else it takes it asks for ([`Failed::Lacks`]).
    ///
    /// It begins at the last state from before `apart`, the first frame that the two don't share, however late the first cell comes
    /// in: who was where, rights and settings belong to no place, and both sides' actions of that time decide them.
    pub(super) fn again(
        &self,
        apart: Frame,
        cells: &BTreeMap<CellKey, Frame>,
        right: BTreeMap<CellKey, usize>,
        past: [Past; 2],
        entries: BTreeMap<Frame, Vec<SignedEntry>>,
    ) -> Result<Again<W>, Failed> {
        self.begin(About::new(apart, cells.clone(), right, entries), past).map_err(|(why, _)| why)
    }

    /// [`Self::again`]. Where nothing comes of it, the histories are given back.
    #[allow(clippy::result_large_err)]
    pub(super) fn begin(&self, about: About, past: [Past; 2]) -> Result<Again<W>, (Failed, [Past; 2])> {
        let mut past = Some(past);
        // Whoever can't ask for more has no state to begin with.
        let why = |why| if why == Failed::Lacks { Failed::NoState } else { why };
        let made = self.make(about, &mut past, &mut Default::default());
        made.map_err(|e| (why(e), past.take().expect("it isn't made")))
    }

    /// [`Self::begin`]. With [`Failed::Lacks`], by the side to ask: the places that neither history has as they were at the frame at which they would begin, each with that. In a
    /// world that has every place one of them may be there as a copy only, and somebody else of the own side was in it last. And those that begin with what a side had there
    /// ([`Begun::Of`]), if no state that is here has it: of that side.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    pub(super) fn begin_or_lack(
        &self,
        about: About,
        past: [Past; 2],
    ) -> Result<Again<W>, (Failed, [BTreeMap<CellKey, Frame>; 2])> {
        let mut lacks: [BTreeMap<CellKey, Frame>; 2] = Default::default();
        self.make(about, &mut Some(past), &mut lacks).map_err(|why| (why, lacks))
    }

    fn make(
        &self,
        about: About,
        histories: &mut Option<[Past; 2]>,
        lacks: &mut [BTreeMap<CellKey, Frame>; 2],
    ) -> Result<Again<W>, Failed> {
        let About { apart, cells, right, entries, others, copies, begun, without, own_only } = about;
        // Of several small worlds each has its own places.
        let mut comes_at: BTreeMap<Frame, Vec<Arc<Arrival>>> = BTreeMap::new();
        for a in copies {
            let at: BTreeSet<Option<Frame>> = a.cells.iter().map(|(c, _)| cells.get(c).copied()).collect();
            match at.first() {
                Some(Some(f)) if at.len() == 1 => comes_at.entry(*f).or_default().push(a),
                Some(None) if at.len() == 1 => {}
                _ => return Err(Failed::Refused),
            }
        }
        let of_copies: BTreeSet<CellKey> =
            comes_at.values().flatten().flat_map(|a| &a.cells).map(|(c, _)| *c).collect();
        let past = histories.as_ref().ok_or(Failed::NoState)?;
        // A part of a history that was given from later on lacks the states before that, and says so once they are needed.
        // With no cell to work out nothing of it is needed: what belongs to no place follows from the actions.
        let none = cells.is_empty().then_some(Frame(u64::MAX));
        let first = past[1].states.keys().next().copied().or(none).ok_or(Failed::NoState)?;
        let both = |f: &Frame| *f < first || past[1].states.contains_key(f);
        let kept: BTreeSet<Frame> = past[0].states.keys().copied().filter(both).collect();
        // Notes that began later, or lack what a re-run changed, may name less than there was.
        let noted = past.iter().map(|p| p.notes.whole_from()).max().unwrap_or_default();
        let before = |f: Frame| kept.range(noted..).take_while(|k| **k <= f).last().copied().ok_or(Failed::NoState);
        // Whoever only threw something into a place that they never had takes the other side for having it. That one never heard of it, and so says nothing
        // even if it hasn't got it either: then what went there waits.
        let somebody_had = |c: &CellKey| past.iter().any(|p| p.states.values().any(|(w, _)| w.here().has(c)));
        let any = |(c, b): (CellKey, Begun)| match b {
            Begun::Of(_) if !somebody_had(&c) => (c, Begun::Any),
            b => (c, b),
        };
        let begun: BTreeMap<CellKey, Begun> = begun.into_iter().map(any).collect();
        // With the side that has to say how it was there, if nobody's history here does.
        let begins = |c: CellKey, f: Frame| -> Result<(Frame, Option<usize>), Failed> {
            if of_copies.contains(&c) {
                return Ok((f, None));
            }
            let k = before(f)?;
            let had = |of: &[Past]| kept.range(k..).find(|k| of.iter().any(|p| p.has_cell(**k, &c))).copied();
            match begun.get(&c) {
                None | Some(Begun::Empty) => Ok((k, None)),
                Some(Begun::Of(side)) => {
                    let had = had(&past[*side..=*side]).or_else(|| had(past));
                    Ok(had.map_or((k, Some(*side)), |k| (k, None)))
                }
                // As soon as nothing in it is a guess for whoever has it. If that never comes, it counts as it is below.
                Some(Begun::Any) => {
                    let sure =
                        |k: &Frame| past.iter().any(|p| p.has_cell(*k, &c) && in_doubt(&p.states[k].0, &c).is_empty());
                    let sure = kept.range(k..).copied().find(sure);
                    Ok((sure.or_else(|| had(past)).unwrap_or(k), None))
                }
            }
        };
        let cells: BTreeMap<CellKey, (Frame, Option<usize>)> =
            cells.iter().map(|(&c, &f)| Ok((c, begins(c, f)?))).collect::<Result<_, Failed>>()?;
        for (c, (k, side)) in &cells {
            side.iter().for_each(|s| _ = lacks[*s].insert(*c, *k));
        }
        let cells: BTreeMap<CellKey, Frame> = cells.into_iter().map(|(c, (k, _))| (c, k)).collect();
        let own = if own_only { &past[..1] } else { &past[..] };
        let nobody_has = |c: &CellKey, k: Frame| {
            !of_copies.contains(c) && !begun.contains_key(c) && !own.iter().any(|p| p.has_cell(k, c))
        };
        lacks[0].extend(cells.iter().filter(|(c, k)| nobody_has(c, **k)).map(|(c, k)| (*c, *k)));
        if lacks.iter().any(|l| !l.is_empty()) {
            return Err(Failed::Lacks);
        }
        let first = cells.values().map(|f| before(*f)).collect::<Result<Vec<_>, _>>()?;
        // What belongs to no place follows from this side's own state and the actions. The other one gives its history only from the first action on that
        // the two don't share, and that may be long after `apart`. All actions before that are shared, so this side's own notes name all that its would
        // (@chunks-reviewer). A history that begins only later than that would leave something out here.
        // So the other side needn't have a state there either.
        let of_none = past[0].states.keys().copied().filter(|k| past[0].notes.whole_from() <= *k && *k <= apart);
        let of_none = of_none.last().ok_or(Failed::NoState)?;
        let start = first.into_iter().chain([of_none]).min().ok_or(Failed::NoState)?;
        let (world, key) = &past[0].states[&start];
        let mut saved = world.part([]).map_err(|_| Failed::Refused)?;
        // What lies in no place is in it already, and comes along with every place besides.
        is_known_by_now(past, start, &mut saved);
        saved.set_here(Here::only_from(pe_core::coords::MAX_LEVEL + 1));
        let image = groups_of(key).ok_or(Failed::NoState)?.only(&[]).map_err(|_| Failed::Refused)?.0;
        let runner = match self.runner.as_ref().ok_or(Failed::Refused)? {
            Some(of) => Some(of.fork_runner().ok_or(Failed::Refused)?),
            None => None,
        };
        let copy = CopyFrom {
            arrivals: Default::default(),
            laid: None,
            telling: Default::default(),
            spare: Default::default(),
            logs: (false, false),
            notes: true,
            world: self.world.clone(),
            config: self.config.clone(),
            saved,
            physics: SeedPhysics::Key(Arc::new(Keyframe::Grouped(image)), self.registry.clone()),
            frame: start,
            stale: None,
            vector: Vector::default(),
            runner,
            #[cfg(test)]
            fault: None,
        };
        let mut r = Box::new(copy.build(None).ok_or(Failed::Refused)?);
        // Whether a script that has no module here matters is asked for each step ([`Again::lacks_a_module`]).
        r.module_wait = None;
        // Nor does what a script asks for: it joins, and the frame is stepped once more.
        r.scripts_miss_nothing = true;
        // A place that begins later comes with what a side's state had then, and that side may never have heard of what the other one did there.
        r.gone_stays = true;
        // Whatever something inside looks at is asked for after each frame, so no place leaves anything open by itself.
        r.ask_who_tells(Arc::new(|_, _, _| true));
        let (mut comes, mut now) = (Vec::new(), BTreeMap::<(usize, Frame), CellsNow<'_>>::new());
        let mut whose: BTreeMap<CellKey, Option<usize>> = of_copies.iter().map(|c| (*c, None)).collect();
        let (mut nobodys, mut guesses) = (BTreeSet::new(), BTreeSet::new());
        for (&c, &k) in cells.iter().filter(|(c, _)| !of_copies.contains(c)) {
            let begun = begun.get(&c);
            // Up to there it's the same on both sides, whichever has it, unless the other one lacks something.
            // And whoever has it for certain before somebody for whom it's a guess in that state.
            let first = match begun {
                Some(Begun::Of(side)) => *side,
                None if !own_only && is_guess(&past[0], k, &c) && !is_guess(&past[1], k, &c) => 1,
                Some(Begun::Any) if is_guess(&past[0], k, &c) && !is_guess(&past[1], k, &c) => 1,
                _ => 0,
            };
            let sides = if begun.is_none() && own_only { vec![0] } else { vec![first, 1 - first] };
            let has = sides.into_iter().find(|s| past[*s].has_cell(k, &c));
            let side = has.filter(|_| begun != Some(&Begun::Empty));
            if side.is_none() && begun == Some(&Begun::Any) {
                nobodys.insert(c);
            }
            whose.extend(begun.map(|_| (c, side)));
            if side.is_none() && begun.is_some() {
                let known = Known { state: CellState::Whole { since: k }, within: false };
                let nothing = whole_things_of(k, &past[0].states[&k].0, &past[0].states[&k].1, []);
                comes.push(Arrival { cells: vec![(c, known)], ..nothing.ok_or(Failed::Refused)? });
                continue;
            }
            let side = side.ok_or(Failed::NoState)?;
            let (w, key) = &past[side].states[&k];
            let named = now.entry((side, k)).or_insert_with(|| w.cells_now()).named_in(&c);
            let known = Known { state: CellState::Whole { since: k }, within: false };
            let mut a = whole_things_of(k, w, key, named).ok_or(Failed::Refused)?;
            is_known_by_now(past, k, &mut a.world);
            let doubt = in_doubt(&a.world, &c);
            if begun == Some(&Begun::Any) {
                // Nobody knows any better.
                a.world.are_certain(doubt);
            } else if !doubt.is_empty() {
                guesses.insert(c);
            }
            comes.push(Arrival { cells: vec![(c, known)], ..a });
        }
        drop(now);
        let past = histories.take().expect("looked at above");
        let best = begun.iter().filter(|(_, b)| **b == Begun::Any).map(|(c, _)| *c).collect();
        let mut again = Again {
            r,
            past,
            right,
            guesses,
            lies_here: BTreeMap::new(),
            nobody_has: None,
            later: BTreeSet::new(),
            planned: cells.keys().copied().collect(),
            open_for: None,
            open_since: Default::default(),
            stopped_for: None,
            cells,
            entries,
            kept: kept.into_iter().chain([start]).collect(),
            saves: BTreeMap::new(),
            touched: BTreeMap::new(),
            wanted: BTreeSet::new(),
            made: BTreeSet::new(),
            never: BTreeSet::new(),
            closed: BTreeSet::new(),
            joined: BTreeSet::new(),
            seen: BTreeSet::new(),
            gone: BTreeMap::new(),
            lacks: Lacks::default(),
            answered: Lacks::default(),
            whole: Default::default(),
            lacking: Default::default(),
            nearby: RefCell::default(),
            looked: RefCell::default(),
            lain: RefCell::default(),
            back: 0,
            by_what: RefCell::default(),
            checks: false,
            turned: BTreeSet::new(),
            woke: Vec::new(),
            arrived: Vec::new(),
            woke_with: false,
            due: None,
            not_there: BTreeMap::new(),
            me: None,
            acted: BTreeMap::new(),
            others,
            copies: comes_at,
            begun: whose,
            best,
            apart,
            nobodys,
            since: BTreeMap::new(),
            without,
            spent: BTreeSet::new(),
            made_there: BTreeMap::new(),
            met: BTreeSet::new(),
            then: RefCell::default(),
            begun_anew: Cell::default(),
            gone_over: Cell::default(),
            looked_up: Cell::default(),
            marks: BTreeMap::new(),
            counts: Counts::default(),
        };
        let of_copy = |a: &Arc<Arrival>| -> Vec<(CellKey, Frame)> {
            let since = |k: &Known| if let CellState::Whole { since } = k.state { Some(since) } else { None };
            a.cells.iter().filter_map(|(c, k)| Some((*c, since(k)?.min(*again.cells.get(c)?)))).collect()
        };
        again.since = again.copies.values().flatten().flat_map(of_copy).collect();
        comes.into_iter().for_each(|a| again.r.cells.arrivals.add(a));
        Ok(again)
    }
}

/// `is` holds at `f`: what held before goes on from when it began, if that was no later (it may have gone back), and all else begins or ends.
fn goes_on<K: Ord>(since: &mut BTreeMap<K, Frame>, is: BTreeSet<K>, f: Frame) {
    since.retain(|k, _| is.contains(k));
    for k in is {
        since.entry(k).and_modify(|s| *s = f.min(*s)).or_insert(f);
    }
}

impl<W: WorldModel<Saved = World> + Clone> Again<W> {
    pub fn frame(&self) -> Frame {
        self.r.frame
    }

    /// The replica that steps it, to look at.
    pub fn replica(&self) -> &ReplicaImpl<W> {
        &self.r
    }

    /// The places it was to begin with in which something is still a guess, for whoever has it best: nothing here would ever end that, and nothing could go in in the end (case 44, 721).
    pub(super) fn guesses(&self) -> &BTreeSet<CellKey> {
        &self.guesses
    }

    /// Every guess for which it can't go in with the places in `fetch` left to others ([`pe_seams::returning::WorksOut::what_is_open`]). A guess that lies in one of those, or in any other that wasn't worked
    /// out, holds nothing up, unless it lies in one that was in this machine's own world ([`Self::is_held_up`]).
    pub fn what_is_open(&self, fetch: &BTreeSet<CellKey>) -> Vec<StillOpen> {
        let (w, start) = (self.world(), self.start());
        let (open, places) = (w.open(), w.places());
        let is_ours = |c: &CellKey| self.cells.contains_key(c) && !fetch.contains(c);
        let of_place = |c: CellKey, since: Frame, why: OpenWhy| {
            let without = Some(c).into_iter().filter(is_ours).collect();
            StillOpen { id: None, lies: Some(c), since, why, without }
        };
        // It stopped on the way for that place alone. Whatever else is a guess at that moment holds nothing up, and needn't leave its places to others (@chunks-reviewer).
        if let Some((c, since)) = self.nobody_has {
            return vec![of_place(c, since, OpenWhy::NobodyHas)];
        }
        // The same where it stopped for what had been a guess for too long: any other may still end by itself (@chunks-reviewer).
        let counts = |x: &ObjectId| self.stopped_for.as_ref().is_none_or(|(things, _)| things.contains(x));
        let counts_in = |c: &CellKey| self.stopped_for.as_ref().is_none_or(|(_, cells)| cells.contains(c));
        let things = open.things.iter().filter(|(x, _)| counts(x)).filter_map(|(x, since)| {
            let lies = places.cell(*x);
            let here = self.lies_here.get(x);
            (here.is_some() || lies.is_none_or(|c| is_ours(&c))).then_some(())?;
            let been = open.been.get(x).into_iter().flat_map(|b| &b.cells).copied();
            let without = been.chain(lies).chain(here.copied()).filter(is_ours).collect();
            let why = match here {
                Some(_) => OpenWhy::LiesHere,
                None if *since < start => OpenWhy::Before,
                None => OpenWhy::Meanwhile,
            };
            Some(StillOpen { id: Some(*x), lies, since: *since, why, without })
        });
        let brought = self.lies_here.iter().filter(|(x, _)| !open.things.contains_key(*x)).map(|(x, c)| StillOpen {
            id: Some(*x),
            lies: places.cell(*x),
            since: self.r.frame,
            why: OpenWhy::LiesHere,
            without: Some(*c).into_iter().filter(is_ours).collect(),
        });
        let places =
            open.cells.iter().filter(|(c, _)| is_ours(c) && counts_in(c)).map(|(c, since)| {
                of_place(*c, *since, if *since < start { OpenWhy::Before } else { OpenWhy::Meanwhile })
            });
        things.chain(brought).chain(places).collect()
    }

    /// Which places count as a guess here by themselves, each with the step in which it became one and by what. For the log: nothing said where such a mark came from, and a return that was done was refused for one
    /// (case 45, `l45-1061b`).
    pub fn marked(&self, c: &CellKey) -> Option<String> {
        let since = self.world().open().cells.get(c).map_or("nothing".to_owned(), |f| f.0.to_string());
        self.marks.get(c).map(|(f, by)| format!("in step {} (it says since {since}), by {by}", f.0))
    }

    /// Notes which places have a mark now that had none, each with `by` for how it came about. A comparison of the marks for each step, and nothing where there are none.
    fn note_marks(&mut self, f: Frame, by: impl Fn(&World, &CellKey) -> String) {
        let Some(w) = self.r.world.part_world() else { return };
        let cells = &w.open().cells;
        if cells.keys().eq(self.marks.keys()) {
            return;
        }
        self.marks.retain(|c, _| cells.contains_key(c));
        for c in cells.keys().filter(|c| !self.marks.contains_key(c)).copied().collect::<Vec<_>>() {
            self.marks.insert(c, (f, by(w, &c)));
        }
    }

    /// It didn't go into this machine's own world for these guesses, each with the place it lies in there.
    pub(super) fn is_held_up(&mut self, by: BTreeMap<ObjectId, CellKey>) {
        self.lies_here = by;
    }

    /// To be called before the first step where what comes of it goes into `me`'s running world ([`super::joined`]). `made`: what came and
    /// went of what guests made in the whole domain on both sides, by frame ([`pe_seams::noted::made_on_both`]). It stands for what
    /// the small world sees of that itself: what was refused, or made, only now isn't in it, and is counted alike on every machine.
    pub fn counts_for(&mut self, me: MemberKey, made: BTreeMap<Frame, Vec<Made>>) {
        self.me = Some(me);
        self.r.cells.arrivals.elsewhere().is_all(made);
    }

    /// What of the actions `me` and each of the others were both to have ([`Self::counts_for`]).
    pub(super) fn acted(&self) -> &BTreeMap<Frame, Shared> {
        &self.acted
    }

    /// What joined, though it lies in none of the cells that were named.
    pub fn joined(&self) -> BTreeSet<ObjectId> {
        self.joined.iter().map(|(x, _)| *x).collect()
    }

    /// (Case 45, `l45-1050e`, `l45-1055d`; @engine-architect) What it can't go in for any more, whatever comes: what has been a guess for [`Self::stops_when_open_for`] in a place that this small world was to
    /// work out, and such places that are one themselves, once all that it was to begin with is in. What is one at the beginning is said before the first step ([`Self::guesses`]), but others come in on the way,
    /// with what lies beside. That was found only at the end: a minute or more went by before the same was begun without that place.
    ///
    /// It counts from when that became one in there, not from the frame that the guess names (@domain-eng, @engine-architect). One that came over from beside after a while was stopped for at once, since it had been one
    /// elsewhere for long: two tries of one return went that way (`l45-1221a`), and whatever would have ended it had no time to.
    fn is_open_for_good(&self) -> (BTreeSet<ObjectId>, BTreeSet<CellKey>) {
        let f = self.r.frame;
        let Some(open_for) = self.open_for else { return Default::default() };
        if !self.later.is_empty() || !self.cells.values().all(|k| *k < f) {
            return Default::default();
        }
        let is_old = |since: &Frame| since.0 + open_for <= f.0;
        let (things, cells) = &self.open_since;
        let things = things.iter().filter(|(_, since)| is_old(since)).map(|(x, _)| *x);
        let cells = cells.iter().filter(|(_, since)| is_old(since)).map(|(c, _)| *c);
        (things.collect(), cells.collect())
    }

    /// Notes since when what is a guess now in the places that it was to work out has been one there. Whatever is none any more begins anew if it becomes one again.
    fn note_what_is_open(&mut self) {
        let (w, f) = (self.world(), self.r.frame);
        let open = w.open();
        if open.things.is_empty() && open.cells.is_empty() {
            self.open_since = Default::default();
            return;
        }
        let places = w.places();
        let is_in = |x: &ObjectId| places.cell(*x).is_some_and(|c| self.planned.contains(&c));
        let things: BTreeSet<ObjectId> = open.things.keys().filter(|x| is_in(x)).copied().collect();
        let cells: BTreeSet<CellKey> = open.cells.keys().filter(|c| self.planned.contains(c)).copied().collect();
        goes_on(&mut self.open_since.0, things, f);
        goes_on(&mut self.open_since.1, cells, f);
    }

    /// For tests: from here on these are certain and their places too, as if a later state of them had come in.
    #[cfg(feature = "test-util")]
    pub fn are_certain(&mut self, of: &[ObjectId]) {
        let Some(w) = self.r.world.part_world_mut() else { return };
        w.are_certain(of.iter().copied());
        let cells: BTreeMap<CellKey, bool> = w.open().cells.keys().map(|c| (*c, false)).collect();
        w.close_cells(&cells);
    }

    /// [`pe_seams::returning::ToWorkOut::stops_open_for`]
    pub fn stops_when_open_for(&mut self, frames: Option<u64>) {
        self.open_for = frames;
    }

    /// Steps on until `to`, by at most `frames` of them. Whether it is there. After [`Failed::Lacks`] it goes on where it was. [`Failed::Open`] as soon as it can't go in for a guess any more.
    pub fn run(&mut self, to: Frame, frames: u64) -> Result<bool, Failed> {
        for _ in 0..frames {
            if self.r.frame >= to && self.due.is_none() {
                break;
            }
            let f = match self.due {
                Some(f) => f,
                None => {
                    let f = self.r.frame;
                    self.step()?;
                    if self.r.frame <= f {
                        // It went back, or lacks something for that.
                        if !self.lacks.is_empty() {
                            return Err(Failed::Lacks);
                        }
                        continue;
                    }
                    f
                }
            };
            self.due = Some(f);
            let (joins, closed) = self.joins(f)?;
            if !self.met.is_empty() {
                return Err(Failed::Meets);
            }
            if self.lacks.is_empty() && (closed || !joins.is_empty() || !self.turned.is_empty()) {
                self.take_in(f, joins, closed)?;
            }
            if !self.lacks.is_empty() {
                return Err(Failed::Lacks);
            }
            self.due = None;
            // With all in that had to do with it.
            if self.r.frame > f && self.is_moved_from_elsewhere(f) {
                return Err(Failed::Scripts);
            }
            if self.r.frame > f {
                self.note_what_is_not_there(f);
            }
            // Twice a second is often enough.
            if self.r.frame.0.is_multiple_of(30) {
                if self.open_for.is_some() {
                    self.note_what_is_open();
                }
                let of = self.is_open_for_good();
                if !(of.0.is_empty() && of.1.is_empty()) {
                    self.stopped_for = Some(of);
                    return Err(Failed::Open);
                }
            }
        }
        Ok(self.r.frame >= to && self.due.is_none())
    }

    /// (@chunks-reviewer, @engine-architect) Whether a side has a place that is worked out here for certain at `f`, which was stepped just now, and doesn't have something there that lies in it here. A thing that is here first
    /// stays as its place comes in, whatever that brings, and nothing else says so. Only up to the parting: after that one of the two may have pushed it in. And not where a copy of its real state begins, which
    /// may be another than either had. It is noted for the log and changes nothing. What went somewhere in that very frame isn't looked at. It costs what lies here, in the few kept frames before the parting.
    fn note_what_is_not_there(&mut self, f: Frame) {
        if f > self.apart || !self.copies.is_empty() || !self.past.iter().any(|p| p.states.contains_key(&f)) {
            return;
        }
        let went: BTreeSet<ObjectId> =
            self.r.notes().and_then(|n| n.at(f)).into_iter().flat_map(|n| n.went.iter().map(|w| w.id)).collect();
        let (w, mut sure) = (self.world(), BTreeMap::<CellKey, [bool; 2]>::new());
        let (places, mut out) = (w.places(), Vec::new());
        for x in w.store().objects().filter(|x| !went.contains(x)) {
            let Some(c) = places.cell(x).filter(|c| self.has_cell(f, c)) else { continue };
            let sure = *sure.entry(c).or_insert_with(|| {
                [0, 1].map(|s: usize| self.past[s].has_cell(f, &c) && !is_guess(&self.past[s], f, &c))
            });
            let sides = [0, 1].map(|s: usize| {
                let Some((w, _)) = self.past[s].states.get(&f) else { return SideHas::Unsure };
                match (w.store().exists(x), w.places().cell(x)) {
                    (true, Some(lies)) if lies == c => SideHas::It,
                    _ if !sure[s] => SideHas::Unsure,
                    (true, lies) => SideHas::Elsewhere(lies),
                    (false, _) => SideHas::NotAtAll,
                }
            });
            if sides.iter().any(|s| matches!(s, SideHas::Elsewhere(_) | SideHas::NotAtAll)) {
                out.push(NotThere { id: x, lies: c, at: f, sides });
            }
        }
        // It may have gone back since that frame was stepped before.
        self.not_there.insert(f, out);
    }

    /// [`Self::note_what_is_not_there`], each thing once.
    pub fn not_there(&self) -> Vec<NotThere> {
        let mut said = BTreeSet::new();
        self.not_there.values().flatten().filter(|n| said.insert((n.id, n.lies))).cloned().collect()
    }

    /// What it needs to go on, after [`Failed::Lacks`].
    pub fn lacks(&self) -> &Lacks {
        &self.lacks
    }

    /// More of the history of `side`, or nothing where nobody connected has any. Everything it lacked counts as answered by the
    /// next [`Self::run`].
    pub fn give(&mut self, side: usize, part: Option<PastPart>) -> Result<(), PastError> {
        let Some(part) = part else { return Ok(()) };
        let [a, b] = &mut self.past;
        let (own, other) = if side == 0 { (a, b) } else { (b, a) };
        own.add(part, other)?;
        (self.whole, self.lacking) = (Default::default(), Default::default());
        self.nearby = RefCell::default();
        (self.looked, self.lain) = Default::default();
        self.by_what = RefCell::default();
        self.then = RefCell::default();
        Ok(())
    }

    /// Asks for whatever side `s` may have around the box of `x` from the state at `k` on, but for the cells the other one is right
    /// about. What rests, or moves little, is asked for once for each state.
    fn need(&mut self, s: usize, k: Frame, x: Asker, area: &Area) {
        let among = |all: &BTreeMap<Asker, (Frame, Area)>| all.get(&x).is_some_and(|(at, a)| *at == k && a.has(area));
        self.count_looked([1, 0]);
        if among(&self.whole[s]) {
            return;
        }
        // Only what lies around the box itself is ever asked for.
        if !among(&self.lacking[s]) {
            let more = area.grown(MARGIN);
            if self.lacks_around(s, k, &more).is_some_and(|l| l.is_empty()) {
                self.whole[s].insert(x, (k, more));
                return;
            }
            self.lacking[s].insert(x, (k, more));
        }
        let Some(lacks) = self.lacks_around(s, k, area) else { return };
        if lacks.is_empty() {
            self.whole[s].insert(x, (k, *area));
        }
        for c in lacks {
            let from = self.lacks.places[s].entry(c).or_insert(k);
            *from = k.min(*from);
        }
    }

    /// What side `s` may have around `area` from the state at `k` on, that isn't here and is still to be asked for. `None` past the end of the space.
    fn lacks_around(&self, s: usize, k: Frame, area: &Area) -> Option<Vec<(CellKey, bool)>> {
        let (lo, hi) = area.corners(self.r.origin)?;
        self.count_looked([0, 1]);
        let others = |c: &(CellKey, bool)| !c.1 && self.right.get(&c.0).is_some_and(|r| *r != s);
        let known = |c: &(CellKey, bool)| self.answered.places[s].get(c).is_some_and(|from| *from <= k);
        let lacks = self.past[s].lacks_by(k, lo, hi, &mut self.looked.borrow_mut()[s]);
        if self.checks {
            assert_eq!(lacks, self.past[s].lacks(k, lo, hi));
        }
        Some(lacks.into_iter().filter(|c| !others(c) && !known(c)).collect())
    }

    /// [`Then::lay`] of all that was seen, but for what is fixed and wasn't touched. Gathered anew only with another kept state, or once there is more of either: in most steps there isn't.
    fn lay(&self, s: usize, then: &Then<'_>) -> Arc<Boxes> {
        let still = |x: &ObjectId| !self.touched.contains_key(x);
        let anew = || Boxes::of(then.lay(&self.seen, &still));
        let (from, back, seen, touched) = (then.since.from, self.back, self.seen.len(), self.touched.len());
        let kept = &mut self.lain.borrow_mut()[s];
        let is = |l: &&Lain| (l.from, l.back, l.seen, l.touched) == (from, back, seen, touched);
        if let Some(l) = kept.as_ref().filter(is) {
            if self.checks {
                assert_eq!(l.boxes.all(), anew().all());
            }
            return Arc::clone(&l.boxes);
        }
        let boxes = Arc::new(anew());
        *kept = Some(Lain { from, back, seen, touched, boxes: Arc::clone(&boxes) });
        boxes
    }

    fn world(&self) -> &World {
        self.r.world.part_world().expect("a part of a world")
    }

    fn inside(&self, x: ObjectId) -> bool {
        self.world().store().exists(x)
    }

    /// The history of side `s` from its state at `k` up to `f`. After a step only what moved in that one is taken in; after going back all since `k`, once.
    fn then(&self, s: usize, k: Frame, f: Frame) -> Option<Then<'_>> {
        let since = {
            let kept = &mut self.then.borrow_mut()[s];
            let goes_on = kept.take().filter(|t| t.from == k && t.to.is_some_and(|to| to <= f));
            let mut since = goes_on.unwrap_or_else(|| {
                let mut begun = self.begun_anew.get();
                begun[s] += 1;
                self.begun_anew.set(begun);
                Arc::new(Since::new(k))
            });
            if since.to != Some(f) {
                let many = Arc::make_mut(&mut since).go_on(&self.past[s].notes, f);
                self.gone_over.set(self.gone_over.get() + many as u64);
            }
            Arc::clone(kept.insert(since))
        };
        self.past[s].then(since, self.r.origin)
    }

    /// [`Then::near`] for boxes that are asked about in one step after the other. In the kept state what lies around each of them is looked up once, for a box a little larger: what is found there is the
    /// same as long as it stays within that. What moved since then is gone over once.
    fn near(&self, s: usize, then: &Then<'_>, asks: &[(ObjectId, Area)]) -> Vec<BTreeSet<ObjectId>> {
        let kept = &mut self.nearby.borrow_mut()[s];
        if kept.from != Some(then.since.from) {
            *kept = Around { from: Some(then.since.from), ..Around::default() };
        }
        let begun = self.begun_anew.get()[s];
        if std::mem::replace(&mut kept.begun, begun) != begun {
            kept.by.values_mut().for_each(|n| n.met = None);
        }
        let who: Vec<Asker> = askers(asks).collect();
        let new = |(x, (_, area)): &(&Asker, &(ObjectId, Area))| !kept.by.get(*x).is_some_and(|n| n.around.has(area));
        // Past the end of the space there is nothing more.
        let more = |area: &Area| Some(area.grown(MARGIN)).filter(|a| a.corners(then.origin).is_some()).unwrap_or(*area);
        let new: Vec<(Asker, Area)> = who.iter().zip(asks).filter(new).map(|(x, (_, area))| (*x, more(area))).collect();
        let around: Vec<Area> = new.iter().map(|(_, a)| *a).collect();
        self.count_looked([asks.len() as u64, new.len() as u64]);
        for ((x, around), lay) in new.into_iter().zip(then.lay_in(&around)) {
            kept.by.insert(x, Nearby { around, lay, asked: around, met: None });
        }
        let since = &then.since;
        let find = |(x, (_, area)): (&Asker, &(ObjectId, Area))| {
            let n = kept.by.get_mut(x).expect("it was looked up");
            let went = n.met.take().filter(|_| n.asked == *area);
            let (mut met, upto) = went.unwrap_or_else(|| {
                let looked = since.looked.meeting(area).into_iter().map(|i| since.trails[i].id);
                let lay = n.lay.iter().filter(|(_, b)| b.iter().any(|b| b.meets(area)));
                (looked.chain(lay.map(|(x, _)| *x)).collect(), since.trails.len())
            });
            met.extend(since.trails[upto..].iter().filter(|t| t.area.meets(area)).map(|t| t.id));
            (n.asked, n.met) = (*area, Some((met.clone(), since.trails.len())));
            met
        };
        let out: Vec<BTreeSet<ObjectId>> = who.iter().zip(asks).map(find).collect();
        if self.checks {
            assert_eq!(out, then.near(&asks.iter().map(|(_, a)| *a).collect::<Vec<_>>()));
        }
        out
    }

    fn count_looked(&self, [boxes, up]: [u64; 2]) {
        let [a, b] = self.looked_up.get();
        self.looked_up.set([a + boxes, b + up]);
    }

    /// (For tests) From here on each answer of what is near is compared with one for which nothing was kept.
    #[doc(hidden)]
    pub fn compares_what_is_near(&mut self) {
        self.checks = true;
    }

    /// The newest state both have from the start of `f` or before.
    fn kept(&self, f: Frame) -> Frame {
        self.kept.range(..=f).next_back().copied().expect("it began at one")
    }

    /// Whether side `s` has the history of `x` right, which is outside, in the time of `then`.
    fn right(&self, s: usize, then: &Then<'_>, x: ObjectId) -> bool {
        then.cells_of(x).all(|c| self.right.get(&c).is_none_or(|&r| r == s))
    }

    /// Whether `e` can have to do with anything inside.
    fn concerns(&self, f: Frame, e: &SignedEntry) -> bool {
        // Who is where decides where time runs.
        if !matches!(e.entry.class, Class::Edit | Class::Input) || event_of(&e.entry).is_some() {
            return true;
        }
        let names = named_by(e);
        let w = self.world();
        if names.iter().any(|&x| w.store().exists(x) || self.gone_here(x) || self.wanted.contains(&x)) {
            return true;
        }
        let id = e.id();
        let acts = self.past.iter().filter_map(|p| p.notes.at(f)?.acts.iter().find(|a| a.entry == id));
        let (mut somewhere, mut here) = (false, false);
        for a in acts {
            somewhere |= !a.cells.is_empty();
            here |= a.cells.iter().any(|c| self.cells.get(c).is_some_and(|&k| k <= f));
            // One that names no place counts here too, whatever it did elsewhere.
            here |= a.common;
            here |= a.did.iter().any(|x| self.wanted.contains(x));
        }
        // One that names nothing and did nothing on either side may do something now.
        here || !somewhere && names.is_empty() || self.before_it_began(f, e).is_some()
    }

    /// What somebody did on purpose in frame `f`, by the notes of the side that did it, in a place that begins here only later: with a state of somebody who may never have heard of it. So it counts here at its own
    /// step, and what it is about joins by itself, before its place is there ([`Self::joins`]). What the side did whose state the place begins with is in that state already, with all that followed from it (@chunks-reviewer). As the place comes in, that stays as it is here ([`super::cells`]). Then what both sides did to the same thing is in its
    /// order. For pushes and hands it is what [`Self::dropped`] says. Neither does it count if something of it was a guess for whoever did it: that would be one here to the end, and hold up the whole return.
    fn before_it_began(&self, f: Frame, e: &SignedEntry) -> Option<&Act> {
        if !is_on_purpose(e) || self.without.contains(&e.id()) {
            return None;
        }
        let (k, id) = (self.kept(f), e.id());
        self.past.iter().enumerate().find_map(|(s, p)| {
            let later = |c: &CellKey| self.begins_with(f, c).is_some_and(|of| of != Some(s));
            let a = p.notes.at(f)?.acts.iter().find(|a| a.entry == id && !a.did.is_empty())?;
            let open = &p.states.get(&k)?.0.open().things;
            let sure = !a.names.iter().chain(&a.did).any(|x| open.contains_key(x));
            (sure && a.cells.iter().any(later)).then_some(a)
        })
    }

    /// The side whose state the place begins with, if it begins only after `f` and not as both had it; `Some(None)` for a copy of somebody else's.
    fn begins_with(&self, f: Frame, c: &CellKey) -> Option<Option<usize>> {
        self.begun.get(c).filter(|_| self.cells.get(c).is_some_and(|from| *from > f)).copied()
    }

    fn step(&mut self) -> Result<(), Failed> {
        let f = self.r.frame;
        if self.kept.contains(&f) {
            let (world, key) = self.r.save_state().ok_or(Failed::Refused)?;
            self.saves.insert(f, Save { world, key, vector: self.r.vector.clone() });
            if self.differs_nowhere(f) {
                return Err(Failed::Scripts);
            }
        }
        self.turned.clear();
        self.woke.clear();
        self.woke_with = false;
        // Only where somebody comes or goes does a place wake, or begin to stand.
        if !self.entries.get(&f).into_iter().flatten().any(|e| event_of(&e.entry).is_some()) {
            return self.step_once();
        }
        self.turned = self.woke_already(f);
        if !self.turned.is_empty() {
            self.woke_with = true;
            self.note_answers();
            return self.take_in(f, BTreeSet::new(), false);
        }
        // What woke here before it went back was made of what lay there then. No test shows that it can differ: whatever comes in later was as on
        // its side until then, and so not in this place.
        self.r.cells.arrivals.remove_woken(f);
        let (mut world, key) = self.r.save_state().ok_or(Failed::Refused)?;
        let (vector, was) = (self.r.vector.clone(), self.world().presences());
        self.step_once()?;
        self.turned = self.turned(f, &was);
        let now = self.world().presences();
        // This only spares a round: begun at this frame, such a place would be found by [`Self::woke_already`].
        self.woke_with = self.has_before(f) && self.turned.iter().any(|c| !was.runs([*c]) && now.runs([*c]));
        let wakes = self.on_their_way();
        // The minute of a copy is its own: something from elsewhere that lies there has another one, and they meet only after that.
        let copies = self.copies.get(&f).cloned().unwrap_or_default();
        if !self.turned.is_empty() || wakes.is_empty() && copies.is_empty() {
            return Ok(());
        }
        let now = self.world().presences();
        // In a place that isn't worked out lies nothing here that a minute, or how long it stood, would change ([`Self::turned`]).
        let (ours, others): (Vec<CellKey>, Vec<CellKey>) = wakes.into_iter().partition(|c| self.has_cell(f, c));
        world.wake_cells(&others);
        let back = |r: &mut ReplicaImpl<W>| r.restore_state(f, &world, &key, &vector).map_err(|_| Failed::Refused);
        back(&mut self.r)?;
        self.r.begin_state(f);
        let (state, image) = self.r.save_state().ok_or(Failed::Refused)?;
        self.woke = ours.iter().copied().chain(copies.iter().flat_map(|a| a.cells.iter().map(|(c, _)| *c))).collect();
        let mut fixed = FixedAround::default();
        let mut woken = self.r.wake_at(f, &ours, (&state, &image), &now, &mut fixed).ok_or(Failed::Refused)?;
        for a in &copies {
            // What was done there until now is in it before its minute: what stood on something that was deleted falls in that, and not after it (@chunks-reviewer).
            let newer = self.r.is_newer_here(a);
            let rest = (!newer.is_empty()).then(|| self.r.without_these(a, &newer));
            let rest = rest.transpose().map_err(|_| Failed::Refused)?;
            let a: &Arrival = rest.as_ref().unwrap_or(a);
            // What had come there before it was here goes on together with it: nothing marks the place, so nothing else would wake that.
            let along = came_before(f, a, (&state, &image));
            let (state, none) = ((&state, &*image), (&BTreeSet::new(), BTreeSet::new()));
            let minute = self.r.stood_from((a, along.as_ref()), state, f, CAUGHT_UP, none, &mut fixed);
            let minute = minute.and_then(StoodStill::run).ok_or(Failed::Refused)?;
            // Those are here already, as they waited.
            woken.push(Arrival { replaces: along.is_some(), ..minute });
        }
        back(&mut self.r)?;
        woken.into_iter().for_each(|a| self.r.cells.arrivals.add(a));
        self.step_once()?;
        self.on_their_way().is_empty().then_some(()).ok_or(Failed::Refused)
    }

    /// The places that woke in the frame that was stepped last, and whose minute isn't in.
    fn on_their_way(&self) -> Vec<CellKey> {
        let all = self.world().here().entries();
        all.filter(|(_, k)| k.state == CellState::Coming).map(|(c, _)| c).collect()
    }

    /// Whether all of `c` is worked out here from the start of `f` or before.
    fn has_cell(&self, f: Frame, c: &CellKey) -> bool {
        self.cells.get(c).is_some_and(|k| *k <= f)
    }

    /// The places that aren't worked out, that the last one left in frame `f` or that the first one came to, and in which something
    /// inside lies, or lay on a side: what stands and wakes there does so as one. `was`: who was where before the frame.
    fn turned(&self, f: Frame, was: &Presences) -> BTreeSet<CellKey> {
        let (w, now) = (self.world(), self.world().presences());
        if now == *was {
            return BTreeSet::new();
        }
        let comes = |c: &CellKey| self.has_cell(f, c) || self.later.contains(c);
        let turns = |c: &CellKey| !comes(c) && was.runs([*c]) != now.runs([*c]);
        let mut lay: BTreeSet<(ObjectId, CellKey)> = BTreeSet::new();
        let places = w.places();
        lay.extend(w.store().objects().filter_map(|x| Some((x, places.cell(x)?))).filter(|(_, c)| turns(c)));
        let went = self.r.notes().and_then(|n| n.at(f)).into_iter().flat_map(|n| &n.went);
        lay.extend(went.filter_map(|w| Some((w.id, w.was?))).filter(|(_, c)| turns(c)));
        for then in (0..2).filter_map(|s| self.then(s, self.kept(f), f)) {
            let of = |x: &ObjectId| then.cells_of(*x).filter(&turns).map(|c| (*x, c)).collect::<Vec<_>>();
            lay.extend(self.seen.iter().flat_map(of));
        }
        self.changing(lay)
    }

    /// The places of `lay`, but for those where only such lies as nobody touched and the physics doesn't move: that is as it lies there,
    /// unless something of it says a frame.
    fn changing(&self, lay: BTreeSet<(ObjectId, CellKey)>) -> BTreeSet<CellKey> {
        let (w, ph) = (self.world(), &self.r.physics);
        let still =
            |x: ObjectId| w.store().exists(x) && !self.touched.contains_key(&x) && (!ph.has_body(x) || ph.is_static(x));
        let stills: BTreeSet<ObjectId> = lay.iter().map(|(x, _)| *x).filter(|x| still(*x)).collect();
        let mut later = w.clone();
        if !stills.is_empty() {
            later.move_times_of(1, |x| stills.contains(&x));
        }
        lay.into_iter().filter(|(x, _)| !stills.contains(x) || !later.same_object(w, *x)).map(|(_, c)| c).collect()
    }

    /// Whether a state is kept at `f` that isn't the first one.
    fn has_before(&self, f: Frame) -> bool {
        self.kept.contains(&f) && self.start() < f
    }

    /// The places that are worked out from the state at `f` on, where time stood until then and doesn't any more, and in which something
    /// inside lies by now, or lay on a side. That state has their minute in it already, and what is here stays as it is when a place
    /// comes in: it would be left without its minute, and the others would have had theirs with another one, or with one that is gone
    /// from there. So such a place is worked out from the state before that on, and wakes here with all that lies in it. To be asked
    /// before it comes in: what came to lie on each other in that minute doesn't go in beside one of them.
    fn woke_already(&self, f: Frame) -> BTreeSet<CellKey> {
        if !self.has_before(f) {
            return BTreeSet::new();
        }
        let copied: BTreeSet<CellKey> =
            self.copies.get(&f).into_iter().flatten().flat_map(|a| &a.cells).map(|(c, _)| *c).collect();
        // Nobody was there at the start of the frame, and nothing says since when it stands.
        let woke = |c: &CellKey| {
            let of = self.past.iter().find(|p| p.has_cell(f, c)).and_then(|p| p.states.get(&f));
            of.is_some_and(|(w, _)| w.cell_stands(c).is_none() && !w.presences().runs([*c]))
        };
        let is_new = |c: &CellKey| !copied.contains(c) && !self.later.contains(c);
        let begin = self.cells.iter().filter(|(c, k)| **k == f && is_new(c)).map(|(c, _)| *c);
        let begin: BTreeSet<CellKey> = begin.filter(woke).collect();
        if begin.is_empty() {
            return begin;
        }
        let here = self.world();
        let of = [here].into_iter().chain(self.past.iter().filter_map(|p| Some(&p.states.get(&f)?.0)));
        let mut lay: BTreeSet<(ObjectId, CellKey)> = BTreeSet::new();
        for w in of {
            let places = w.places();
            let there = self.seen.iter().filter_map(|&x| Some((x, places.cell(x)?)));
            lay.extend(there.filter(|(_, c)| begin.contains(c)));
        }
        self.changing(lay)
    }

    fn step_once(&mut self) -> Result<(), Failed> {
        let f = self.r.frame;
        if let Some(w) = self.r.world.part_world_mut() {
            let mut here = w.here().clone();
            here.rule_out(&self.never, &self.closed);
            // Nor does an action that names one of these need it from elsewhere.
            here.rule_out(&self.gone.keys().copied().collect(), &BTreeSet::new());
            w.set_here(here);
        }
        // Only this machine lacks it, and it may come yet.
        if self.lacks_a_module(f) {
            return Err(Failed::Refused);
        }
        let faults = self.r.faults;
        let mut acc = self.r.begin_frame(false).ok_or(Failed::Refused)?;
        if self.r.world.part_world().is_some_and(|w| !w.open().cells.is_empty()) || !self.marks.is_empty() {
            let came = self.r.cells.arrivals.at(f);
            self.note_marks(f, |_, c| {
                let with = came.iter().find(|a| a.world.open().cells.contains_key(c));
                match with {
                    Some(a) if a.cells.iter().any(|(at, _)| at == c) => "the place itself as it came in".into(),
                    Some(a) => {
                        let guesses = a.ids.iter().filter(|x| a.world.open().things.contains_key(x)).count();
                        let first = a.ids.first().map(|x| format!("{x:?}")).unwrap_or_default();
                        format!("{} things that joined, {guesses} of them guesses, the first {first}", a.ids.len())
                    }
                    None => "what came in or went there as the step began".into(),
                }
            });
        }
        if let Some(me) = self.me {
            // By who had what as the frame begins, and all of its actions, whether they concern anything here or not.
            let mut acted = Acted::new(self.world().presences(), 0);
            self.entries.get(&f).into_iter().flatten().for_each(|e| acted.take(e, 0));
            let shared = acted.shared(&me);
            match shared.is_empty() {
                true => drop(self.acted.remove(&f.next())),
                false => drop(self.acted.insert(f.next(), shared)),
            }
        }
        // Every push counts for how much its author may push.
        let push = |e: &SignedEntry| {
            e.entry.class == Class::Input
                && matches!(pe_world::Input::decode(&e.entry.payload), Some(pe_world::Input::Push { .. }))
        };
        let all = self.entries.get(&f).into_iter().flatten().filter(|e| !self.without.contains(&e.id()));
        let entries: Vec<(bool, SignedEntry)> =
            all.map(|e| (self.concerns(f, e), e.clone())).filter(|(ours, e)| *ours || push(e)).collect();
        self.spent = entries.iter().filter(|(ours, _)| !ours).map(|(_, e)| e.id()).collect();
        let entries: Vec<SignedEntry> = entries.into_iter().map(|(_, e)| e).collect();
        self.arrived.clear();
        for e in apply_order(entries.iter(), W::phase) {
            // Where somebody comes in goes by all that is around the spot. Without a verdict they would have no body here, and that place would be a guess to the end.
            let looks = self.world().arrival_looks(e);
            let Some((lo, hi)) = looks else {
                self.r.apply_one(&mut acc, e, false);
                continue;
            };
            let (here, origin) = (self.world().here().clone(), self.r.origin);
            let around = here.with_around(lo, hi, pe_world::arrive::LEAST, f);
            self.r.world.part_world_mut().ok_or(Failed::Refused)?.set_here(around);
            self.r.apply_one(&mut acc, e, false);
            self.r.world.part_world_mut().ok_or(Failed::Refused)?.set_here(here);
            let area = Area { lo: (lo - origin).0, hi: (hi - origin).0 };
            self.arrived.extend(self.world().body_of(e.entry.author).map(|x| (x, area)));
        }
        let bodies = self.arrived.len();
        self.note_marks(f, |_, _| format!("an action, with {bodies} bodies that came in"));
        self.r.finish_frame(acc, false);
        self.note_marks(f, |w, c| {
            let (open, places) = (w.open(), w.places());
            let there =
                |x: &&ObjectId| places.cell(**x) == Some(*c) || open.been.get(*x).is_some_and(|b| b.cells.contains(c));
            match open.things.keys().find(there) {
                Some(x) => format!("a guess that is or was there: {x:?}"),
                None => "something in the step itself".into(),
            }
        });
        self.counts.stepped += 1;
        self.counts.gone_over = self.gone_over.get();
        [self.counts.boxes, self.counts.looked_up] = self.looked_up.get();
        if self.r.frame <= f || self.r.faults > faults {
            return Err(Failed::Refused);
        }
        self.nobody_knows_better();
        Ok(())
    }

    /// What was a guess outside and has come into a place that counts as it comes out here ([`Self::best`]) is none any more, like what lay there at first. Nobody else would ever say how it is, so all of the return was
    /// worked out and then couldn't go in, and the next plan came to the same: five times, for four minutes (case 45, `l45-960a`, @provenance-eng).
    fn nobody_knows_better(&mut self) {
        let start = self.start();
        let Some(w) = self.r.world.part_world_mut() else { return };
        let open = w.open();
        if self.best.is_empty() || open.things.is_empty() {
            return;
        }
        let places = w.places();
        let is = |x: &ObjectId| !open.away.contains(x) && places.cell(*x).is_some_and(|c| self.best.contains(&c));
        let sure: Vec<ObjectId> = open.things.keys().filter(|x| is(x)).copied().collect();
        if sure.is_empty() {
            return;
        }
        // The place is one only because of it.
        let opened = open.cells.iter().filter(|(c, since)| **since >= start && self.best.contains(*c));
        let opened: BTreeMap<CellKey, bool> = opened.map(|(c, _)| (*c, false)).collect();
        w.are_certain(sure);
        w.close_cells(&opened);
    }

    /// Whether in the step of `f` a script would run that can't be run here, and something here has a component of it. It costs what the scripts are.
    fn lacks_a_module(&self, f: Frame) -> bool {
        let (w, runner) = (self.world(), self.r.runner.as_deref());
        let mut lacking =
            w.shared_modules().filter(|(_, m)| m.activate_at <= f && runner.is_none_or(|r| !r.holds(&m.author_module)));
        // With no runner no step is made at all.
        lacking.any(|(_, m)| runner.is_none() || m.components.iter().any(|c| w.store().rows(*c).next().is_some()))
    }

    /// What of `w` lies in no place and has a row of a shared script.
    fn scripted_nowhere(w: &World) -> BTreeSet<ObjectId> {
        let (store, places) = (w.store(), w.places());
        let all = w.shared_modules().flat_map(|(_, m)| &m.components).flat_map(|c| store.rows(*c));
        all.map(|(x, _)| x).filter(|x| places.cell(*x).is_none()).collect()
    }

    /// Whether, in the step of `f`, something was done to a thing with a script that lies in no place, which its own script doesn't say here: that script asked for something
    /// that isn't here, an action was about the thing, or on a side it became another and here it didn't. What scripts elsewhere did to it can't be told from that any more
    /// ([`Self::differs_nowhere`]). It costs the things that scripts have here.
    fn is_moved_from_elsewhere(&self, f: Frame) -> bool {
        let w = self.world();
        let of = Self::scripted_nowhere(w);
        if of.is_empty() {
            return false;
        }
        let here = self.r.notes().and_then(|n| n.at(f));
        let there = self.past.iter().filter_map(|p| p.notes.at(f)).flat_map(|n| &n.written);
        let mut only_there = there.filter(|x| here.is_none_or(|n| n.written.binary_search(x).is_err()));
        let acts = here.iter().flat_map(|n| &n.acts).flat_map(|a| a.did.iter().chain(&a.names));
        w.open().things.keys().chain(acts).any(|x| of.contains(x)) || only_there.any(|x| of.contains(x))
    }

    /// Whether at the start of `f` a thing with a script that lies in no place is another on one of the sides than here. No action was about it
    /// ([`Self::is_moved_from_elsewhere`]), so a script that runs elsewhere did something to it, though its own may have written it in each step too.
    fn differs_nowhere(&self, f: Frame) -> bool {
        let w = self.world();
        if w.shared_modules().next().is_none() {
            return false;
        }
        self.past.iter().filter_map(|p| p.states.get(&f)).any(|(then, _)| {
            let all = Self::scripted_nowhere(w).into_iter().chain(Self::scripted_nowhere(then));
            all.filter(|x| then.store().exists(*x)).any(|x| !w.store().exists(x) || rows_of(w, x) != rows_of(then, x))
        })
    }

    /// All that it lacked was asked for by now.
    fn note_answers(&mut self) {
        for (all, new) in self.answered.places.iter_mut().zip(std::mem::take(&mut self.lacks.places)) {
            for (c, from) in new {
                let at = all.entry(c).or_insert(from);
                *at = from.min(*at);
            }
        }
        self.answered.things.append(&mut self.lacks.things);
    }

    /// What of the outside has to do with something inside in frame `f`, which was stepped just now; and whether it is known only now
    /// that something has no more children than those inside.
    fn joins(&mut self, f: Frame) -> Result<(BTreeSet<ObjectId>, bool), Failed> {
        let (k, origin) = (self.kept(f), self.r.origin);
        self.note_answers();
        let new = self.r.notes().and_then(|n| n.at(f)).cloned().ok_or(Failed::Refused)?;
        self.seen.extend(self.r.world.part_world().ok_or(Failed::Refused)?.store().objects());
        self.seen.extend(new.acts.iter().flat_map(|a| a.did.iter().copied()));
        let went = new.written.iter().copied().chain(new.went.iter().map(|w| w.id));
        for x in went.filter(|x| !self.inside(*x)).collect::<Vec<_>>() {
            self.gone.entry(x).or_insert(f);
        }

        for p in &self.past {
            let went = p.notes.at(f).into_iter().flat_map(|n| &n.went).filter(|w| w.was.is_none());
            let here = |w: &&Went| w.is.is_some_and(|c| self.cells.get(&c).is_some_and(|&k| k <= f));
            // What it did there counts too if it isn't made now: what it pushed elsewhere goes on otherwise.
            self.seen.extend(went.clone().filter(here).map(|w| w.id));
            self.made.extend(went.clone().filter(here).map(|w| w.id));
            let there = |w: &Went| Some((w.id, *self.others.get(&w.is?)?));
            self.made_there.extend(went.filter_map(there));
        }

        // What was moved or written, on either side or now.
        let old = |s: usize| self.past[s].notes.at(f);
        let mut moved: BTreeSet<ObjectId> =
            new.trails.iter().map(|t| t.id).chain(new.written.iter().copied()).collect();
        for s in 0..2 {
            moved.extend(self.past[s].notes.trails(f, f).map(|t| t.id));
            moved.extend(old(s).into_iter().flat_map(|n| n.written.iter().copied()));
        }
        let moved: Vec<ObjectId> = moved.into_iter().filter(|x| self.seen.contains(x)).collect();
        for &x in &moved {
            self.touched.entry(x).or_insert(f);
        }

        let mut out: BTreeSet<ObjectId> = BTreeSet::new();
        let mut closed = false;
        for need in new.acts.iter().filter(|a| !self.spent.contains(&a.entry)).flat_map(|a| &a.needs) {
            match need {
                Needs::Object(x) => out.extend([*x]),
                Needs::ChildrenOf(x) => {
                    let of = self.past.iter().filter_map(|p| p.states.get(&k));
                    let below: BTreeSet<ObjectId> = of.flat_map(|(w, _)| w.with_all_below([*x])).collect();
                    let more = |x: &ObjectId| !self.inside(*x) && !self.gone_here(*x) && !self.made.contains(x);
                    let more = below.into_iter().filter(more).collect::<Vec<_>>();
                    if more.is_empty() && self.past.iter().all(|p| p.is_all(k)) {
                        closed |= self.closed.insert(*x);
                    }
                    out.extend(more);
                }
            }
        }
        // And what it was done to before its place began: an edit asks for what it names, but not for what a `Clear` takes away.
        let late = self.entries.get(&f).into_iter().flatten().filter_map(|e| self.before_it_began(f, e));
        let there = |x: &&ObjectId| self.past.iter().any(|p| p.has(k, **x));
        out.extend(late.flat_map(|a| &a.did).filter(there));
        let stepped: BTreeSet<EntryRef> = new.acts.iter().map(|a| a.entry).collect();
        // The boxes of what is inside and can meet something outside: all that moves, and what is fixed but not as it was.
        // What the scripts on things inside went by. What they asked for or did something to belongs inside, and so does whatever is where they searched.
        let runs = self.r.notes().map(|n| n.runs().during(f, f).map(|(x, r)| (x, r.by.clone())).collect::<Vec<_>>());
        let runs: Vec<(ObjectId, Arc<RanBy>)> =
            runs.unwrap_or_default().into_iter().filter(|(x, _)| self.inside(*x)).collect();
        out.extend(runs.iter().flat_map(|(_, by)| by.asked.iter().chain(&by.did)).filter(|x| !self.never.contains(x)));
        let searched: Vec<(ObjectId, Area)> = runs.iter().filter_map(|(x, by)| Some((*x, by.around?))).collect();
        let physics = &self.r.physics;
        let mut boxes: Vec<(ObjectId, Area)> = physics.body_boxes().iter().map(|(x, b)| (*x, Area::of(b))).collect();
        let changed = self.touched.keys().filter(|x| physics.is_static(**x));
        boxes.extend(changed.filter_map(|&x| Some((x, Area::of_body(self.world(), origin, x)?))));
        // A thing may be in it twice, where it is and where it looked: that's one box to ask for.
        let mut all: BTreeMap<ObjectId, Area> = BTreeMap::new();
        let looked = new.trails.iter().map(|t| (t.id, t.area)).chain(self.arrived.clone()).chain(searched.clone());
        for (x, a) in boxes.iter().copied().chain(looked) {
            all.entry(x).and_modify(|b| *b = b.with(a)).or_insert(a);
        }
        let mut boxes: Vec<Area> = boxes.into_iter().map(|(_, a)| a).collect();
        boxes.extend(new.trails.iter().map(|t| t.area).chain(self.arrived.iter().map(|(_, a)| *a)));
        let boxes = Boxes::of(boxes);
        // What changed inside and has no body: a search finds that too.
        let points: Vec<Area> = {
            let bare = self.touched.keys().filter(|x| !physics.has_body(**x));
            bare.filter_map(|x| point_of(self.world(), origin, *x)).collect()
        };
        for s in 0..2 {
            let ghosts = self.past[s].notes.trails(f, f).filter(|t| self.seen.contains(&t.id)).copied();
            let asks: Vec<(ObjectId, Area)> =
                all.iter().map(|(x, a)| (*x, *a)).chain(ghosts.map(|t| (t.id, t.area))).collect();
            askers(&asks).zip(&asks).for_each(|(x, (_, a))| self.need(s, k, x, a));
            if !self.lacks.places[s].is_empty() {
                continue;
            }
            let past = &self.past[s];
            // Without a state of it nothing of it is near: it was asked for.
            let Some(then) = self.then(s, k, f) else { continue };
            // What the new history could have made and didn't isn't outside either.
            let undone = |x: &ObjectId| self.made.contains(x) || self.wanted.contains(x);
            let outside =
                |x: &ObjectId| !self.inside(*x) && !self.gone_here(*x) && !undone(x) && self.right(s, &then, *x);
            let trails: Vec<Trail> = past.notes.trails(f, f).copied().collect();
            // What moved inside, now or then, and all it looked at.
            let went = new.trails.iter().chain(trails.iter().filter(|t| self.seen.contains(&t.id)));
            let went: Vec<(ObjectId, Area)> =
                went.map(|t| (t.id, t.area)).chain(self.arrived.iter().copied()).chain(searched.clone()).collect();
            let mut beside = Vec::new();
            for ((_, area), near) in went.iter().zip(self.near(s, &then, &went)) {
                let met: Vec<ObjectId> = near.into_iter().filter(outside).collect();
                if !met.is_empty() {
                    beside.push(area.grown(BESIDE));
                    out.extend(met);
                }
            }
            let beside: BTreeSet<ObjectId> = then.near(&beside).into_iter().flatten().collect();
            out.extend(beside.into_iter().filter(outside));
            // What moved outside, and what it came to. What is fixed, and as it was all the time, is no such thing.
            let still = |x: &ObjectId| !self.touched.contains_key(x);
            let ghosts =
                then.met(&self.seen, still, || self.lay(s, &then), &trails.iter().map(|t| t.area).collect::<Vec<_>>());
            let came = trails.iter().zip(ghosts).filter(|(t, met)| *met || boxes.any(&t.area));
            out.extend(came.map(|(t, _)| t.id).filter(outside));
            let areas: Vec<Area> = searched.iter().map(|(_, a)| *a).collect();
            out.extend(then.bare_in(&areas).into_iter().filter(outside));
            // A script outside that did something to a thing inside, or went by one that has changed or by what is where it searched: it may do something else now.
            let mut by_what = self.by_what.borrow_mut();
            let by_what = by_what[s].get_or_insert_with(|| ByWhat::of(past.notes.runs()));
            let lay = if by_what.searches() { self.lay(s, &then).all().to_vec() } else { Vec::new() };
            let lay = Boxes::of(lay.into_iter().chain(points.iter().copied()));
            let inside = Inside {
                f,
                touched: &self.touched,
                seen: &self.seen,
                boxes: [&boxes, &lay],
                since: (&then.since, self.begun_anew.get()[s]),
                counts: &|x| then.counts(&self.seen, &still, x),
            };
            out.extend(by_what.that_go_by(&inside).into_iter().filter(outside));
            let Some(old) = past.notes.at(f) else { continue };
            // What went into one of the cells.
            let here = |c: &CellKey| self.cells.get(c).is_some_and(|&k| k <= f);
            let came = old.went.iter().filter(|w| w.was.is_some() && w.is.as_ref().is_some_and(here));
            out.extend(came.map(|w| w.id).filter(outside));
            out.extend(self.waited(s, &then, (k, f)).into_iter().filter(outside));
            let woke = self.woke.iter().copied();
            let around = FixedAround::default().reach_into(then.world, then.image, origin, woke);
            out.extend(around.into_iter().filter(outside));
            // What an action did elsewhere whose verdict went by something inside.
            for a in old.acts.iter().filter(|a| !stepped.contains(&a.entry)) {
                if a.reads.iter().any(|x| self.touched.contains_key(x)) {
                    // One that was refused did nothing, and may do it now.
                    out.extend(a.did.iter().chain(&a.names).copied().filter(outside));
                }
            }
            // What hangs below something that was written.
            let written = new.written.iter().chain(&old.written).copied().filter(|x| self.seen.contains(x));
            out.extend(then.world.with_all_below(written).into_iter().filter(outside));
        }
        out.retain(|&x| !self.inside(x) && !self.gone_here(x));
        if !self.others.is_empty() {
            let into = |w: &Went| self.others.get(&w.is?).copied();
            let mut met: BTreeSet<usize> = new.went.iter().filter_map(into).collect();
            met.extend(out.iter().filter_map(|x| self.made_there.get(x)));
            if !out.is_empty() {
                for then in (0..2).filter_map(|s| self.then(s, k, f)) {
                    let lay = out.iter().flat_map(|x| then.cells_of(*x));
                    met.extend(lay.filter_map(|c| self.others.get(&c)));
                }
            }
            self.met = met;
        }
        Ok((out, closed))
    }

    /// What side `s` had put into the places that begin in frame `f` with another state than theirs: into one they never had, all that lies
    /// there, and into one they used, what they made there or what came there since. `then` is their history from the state at `k` on. What
    /// leans on something that is inside already can't come in without that, and stays out: only where both sides used a place.
    fn waited(&self, s: usize, then: &Then<'_>, (k, f): (Frame, Frame)) -> BTreeSet<ObjectId> {
        let mut out = BTreeSet::new();
        let begins = |c: &&CellKey| self.cells.get(*c) == Some(&f);
        for c in self.begun.iter().filter(|(_, whose)| **whose != Some(s)).map(|(c, _)| c).filter(begins) {
            // What is a guess for another reason somebody else knows better.
            let open = then.world.open();
            let sure = |x: &ObjectId| !open.things.contains_key(x) || open.away.contains(x);
            let there: BTreeSet<ObjectId> = then.world.things_in(&[(*c, false)]).into_iter().filter(sure).collect();
            let came = |from: Frame| {
                let went = self.past[s].notes.frames(from, f).flat_map(|(_, n)| &n.went);
                went.filter(|w| w.is == Some(*c)).map(|w| w.id).filter(sure).collect::<BTreeSet<_>>()
            };
            if !then.world.here().has(c) {
                out.extend(there);
                out.extend(came(k));
            } else if k == f {
                let leans =
                    |x: &ObjectId| then.image.group_of(*x).is_some_and(|g| g.members.iter().any(|y| self.inside(*y)));
                out.extend(came(Frame(0)).into_iter().filter(|x| there.contains(x) && !leans(x)));
            }
        }
        out
    }

    /// Whether `x` went, here: the small world has its mark, or saw it go. However long ago that is, what a side still has of it is no thing outside that could come in: that would go again in the same way, and again
    /// (case 4, [`Failed::Stuck`]). A mere group lay nowhere, so its mark names no cell.
    fn gone_here(&self, x: ObjectId) -> bool {
        self.gone.contains_key(&x) || matches!(self.world().find(x), Found::Gone { .. })
    }

    /// For each of `things` the side that has it, and its history right, from the state at `k` up to `f`. Without one the cells it
    /// lay in, on either side.
    fn sides_of(
        &self,
        k: Frame,
        f: Frame,
        things: impl Iterator<Item = ObjectId>,
    ) -> BTreeMap<ObjectId, Result<usize, BTreeSet<CellKey>>> {
        let thens: [Option<Then<'_>>; 2] = std::array::from_fn(|s| self.then(s, k, f));
        let has = |s: usize, x| self.past[s].has(k, x) && thens[s].as_ref().is_some_and(|then| self.right(s, then, x));
        let lay = |x| thens.iter().flatten().flat_map(|then| then.cells_of(x).collect::<Vec<_>>()).collect();
        // Sooner of the one for whom it's no guess.
        let guess =
            |s: usize, x: &ObjectId| self.past[s].states.get(&k).is_some_and(|(w, _)| w.open().things.contains_key(x));
        // And of the one whose state its place begins with later: what they did to it until then is in that, and the other one's edits come on top of it, each at its step.
        let places: Vec<Places> = self.past.iter().filter_map(|p| Some(p.states.get(&k)?.0.places())).collect();
        let begins_with = |x| places.iter().find_map(|p| self.begins_with(f, &p.cell(x)?)).flatten();
        let whose = |x| {
            let of = begins_with(x);
            let has = (0..2).filter(|&s| has(s, x));
            has.min_by_key(|&s| (guess(s, &x), of.is_some_and(|of| of != s))).ok_or_else(|| lay(x))
        };
        things.map(|x| (x, whose(x))).collect()
    }

    /// Takes `joins` in, which something inside had to do with in frame `f`, and goes back to where they come in.
    fn take_in(&mut self, f: Frame, joins: BTreeSet<ObjectId>, closed: bool) -> Result<(), Failed> {
        let from = if self.woke_with { Frame(f.0.saturating_sub(1)) } else { f };
        let k = self.kept(from);
        // What nobody here knows is asked for first: only with all of it anything comes in.
        let made = |x: &ObjectId| self.made.contains(x) || self.wanted.contains(x);
        let known = |p: &Past, x: ObjectId| p.has(k, x) || p.notes.frames(k, f).any(|(_, n)| n.names(x));
        let nobody = |x: &ObjectId| !made(x) && !self.past.iter().any(|p| known(p, *x));
        let sides = self.sides_of(k, f, joins.iter().copied().filter(|x| !made(x)));
        if self.past.iter().any(|p| !p.is_all(k)) {
            let unknown = joins.iter().copied().filter(|x| nobody(x) && !self.answered.things.contains(x));
            self.lacks.things = unknown.collect();
            // Of others only the side has it that isn't right about it.
            for (&x, lay) in sides.iter().filter_map(|(x, s)| Some((x, s.as_ref().err()?))) {
                let has = |s: usize, c: &CellKey| self.past[s].has_cell(k, c);
                let asked = |s: usize, c| self.answered.places[s].get(&(c, false)).is_some_and(|from| *from <= k);
                let right = lay.iter().filter_map(|c| Some((*c, *self.right.get(c)?)));
                let ask: Vec<(CellKey, usize)> = right.filter(|(c, s)| !has(*s, c) && !asked(*s, *c)).collect();
                // Whoever has it right has it elsewhere, in a place that isn't here.
                if ask.is_empty() && !self.answered.things.contains(&x) {
                    self.lacks.things.insert(x);
                }
                self.lacks.places.iter_mut().enumerate().for_each(|(side, lacks)| {
                    lacks.extend(ask.iter().filter(|(_, s)| *s == side).map(|(c, _)| ((*c, false), k)));
                });
            }
            if !self.lacks.is_empty() {
                return Ok(());
            }
        }
        let (mut comes, mut twice) = (Vec::new(), false);
        let mut whole = self.turned.clone();
        for &x in joins.iter().filter(|&x| !made(x) && self.past.iter().any(|p| p.has(k, *x))) {
            if self.joined.contains(&(x, k)) {
                // It came along with one before it, or it was here from then on and went without a mark.
                twice = true;
                continue;
            }
            let Some(&Ok(s)) = sides.get(&x) else { return Err(Failed::Stuck) };
            let (w, key) = &self.past[s].states[&k];
            let mut a = whole_things_of(k, w, key, [x]).ok_or(Failed::Refused)?;
            if w.places().cell(x).is_some_and(|c| self.begun.contains_key(&c)) {
                // It was a guess only because that place wasn't there ([`Self::waited`]).
                a.world.away_is_sure();
            }
            is_known_by_now(&self.past, k, &mut a.world);
            let without = self.differs_there(k, s, &a.world);
            says_only_of_itself(&mut a.world, &without);
            whole.extend(self.stand_around(k, w, &a));
            comes.push((x, a));
        }
        let places = self.whole_places(k, whole)?;
        if !self.lacks.is_empty() {
            return Ok(());
        }
        let mut news = closed || !places.is_empty();
        for (c, (_, a)) in places {
            self.take_place(k, c, a)?;
        }
        for (x, a) in comes {
            if self.joined.contains(&(x, k)) {
                continue;
            }
            self.counts.joined += a.ids.len() as u64;
            self.joined.extend(a.ids.iter().chain([&x]).map(|&x| (x, k)));
            self.r.cells.arrivals.add(a);
            news = true;
        }
        for x in joins {
            if self.made.contains(&x) || self.wanted.contains(&x) {
                // Whatever made it was stepped, and didn't here.
                news |= self.never.insert(x);
            } else if self.past.iter().any(|p| p.has(k, x)) {
                // It is among those that came.
            } else if self.past.iter().any(|p| p.notes.frames(k, f).any(|(_, n)| n.names(x))) {
                // Made since then: it comes with what makes it.
                news |= self.wanted.insert(x);
            } else if self.past.iter().all(|p| p.is_all(k)) {
                news |= self.never.insert(x);
            }
        }
        if !news {
            // Nobody who is there has it. What that leaves open shows at the end.
            return if twice { Err(Failed::Stuck) } else { Ok(()) };
        }
        let Save { world, key, vector } = self.saves.get(&k).ok_or(Failed::Stuck)?;
        self.r.restore_state(k, world, key, vector).map_err(|_| Failed::Refused)?;
        let _ = self.saves.split_off(&k.next());
        self.touched.retain(|_, g| *g < k);
        self.back += 1;
        self.gone.retain(|_, g| *g < k);
        self.marks.retain(|_, (g, _)| *g < k);
        self.counts.back += 1;
        Ok(())
    }

    /// The places that count as a guess in `a`, which is from side `s` at `k`, and in which something of it lies that isn't there at the same frame for the other side, who has the place for certain. The two can't both
    /// be right, so such a place stays in doubt, and the return doesn't go in with it (@chunks-reviewer).
    fn differs_there(&self, k: Frame, s: usize, a: &World) -> BTreeSet<CellKey> {
        let marked = &a.open().cells;
        let other = &self.past[1 - s];
        let Some((there, _)) = other.states.get(&k).filter(|_| !marked.is_empty()) else { return BTreeSet::new() };
        let (places, theirs) = (a.places(), there.places());
        let lies = a.store().objects().filter_map(|x| Some((x, places.cell(x)?)));
        let missing = lies.filter(|(x, c)| marked.contains_key(c) && theirs.cell(*x) != Some(*c));
        let missing: BTreeSet<CellKey> = missing.map(|(_, c)| c).collect();
        missing.into_iter().filter(|c| other.has_cell(k, c) && !is_guess(other, k, c)).collect()
    }

    /// The places of `a`, of the state `w` at `k`, in which time stands and that aren't worked out. Since when, and what goes on there with
    /// what comes from there, only the whole place says.
    /// No test shows what goes wrong without it: once somebody comes there, the place joins by [`Self::turned`] or [`Self::woke_already`].
    fn stand_around(&self, k: Frame, w: &World, a: &Arrival) -> BTreeSet<CellKey> {
        let places = a.world.places();
        let moving = a.image.objects().filter(|x| !a.image.has_static(*x));
        let of = moving.filter_map(|x| places.cell(x)).collect::<BTreeSet<_>>().into_iter();
        of.filter(|c| !self.has_cell(k, c) && w.cell_stands(c).is_some()).collect()
    }

    /// All that lies in each of `places` at `k`, with the other places in which time stands that something of it reaches into. What isn't
    /// here is noted as lacking. With the side that each is from.
    fn whole_places(
        &mut self,
        k: Frame,
        mut places: BTreeSet<CellKey>,
    ) -> Result<BTreeMap<CellKey, (usize, Arrival)>, Failed> {
        let mut out: BTreeMap<CellKey, (usize, Arrival)> = BTreeMap::new();
        let mut now: BTreeMap<usize, CellsNow<'_>> = BTreeMap::new();
        while let Some(c) = places.pop_first() {
            if out.contains_key(&c) || self.has_cell(k, &c) {
                continue;
            }
            if let Some(&n) = self.others.get(&c) {
                self.met.insert(n);
                return Err(Failed::Meets);
            }
            // Of one that neither is right about alone both have the same.
            let sides = self.right.get(&c).map_or(vec![0, 1], |s| vec![*s]);
            let has = |s: &&usize| self.past[**s].has_cell(k, &c);
            let Some(&s) = sides.iter().find(has) else {
                let asked = |s: &usize| self.answered.places[*s].get(&(c, false)).is_some_and(|from| *from <= k);
                match sides.into_iter().rev().find(|s| !asked(s)) {
                    Some(s) => _ = self.lacks.places[s].insert((c, false), k),
                    // It is to come in later anyway, with the first state in which a side has it for certain. Whoever comes there first had an old copy before that, so nobody who is there has it from
                    // earlier. What has come to it by then waits, as in any place that isn't there yet. Given up for that, each new try came to the same, and whoever tried it was sent
                    // away (case 4, 730).
                    None if self.cells.contains_key(&c) => self.counts.later += u64::from(self.later.insert(c)),
                    // Nobody who is there has it.
                    None => {
                        self.nobody_has = Some((c, k));
                        return Err(Failed::Open);
                    }
                }
                continue;
            };
            let (w, key) = &self.past[s].states[&k];
            let named = now.entry(s).or_insert_with(|| w.cells_now()).named_in(&c);
            let mut a = whole_things_of(k, w, key, named).ok_or(Failed::Refused)?;
            is_known_by_now(&self.past, k, &mut a.world);
            places.extend(self.stand_around(k, w, &a));
            out.insert(c, (s, a));
        }
        Ok(out)
    }

    /// `c` is worked out here from the state at `k` on, with all that `a` has of it.
    fn take_place(&mut self, k: Frame, c: CellKey, mut a: Arrival) -> Result<(), Failed> {
        // One that was to be worked out from later on.
        self.r.cells.arrivals.remove_place(&c);
        self.cells.insert(c, k);
        // Whatever else it was to begin with later.
        self.since.remove(&c);
        let save = self.saves.get_mut(&k).ok_or(Failed::Stuck)?;
        let mut here = save.world.here().clone();
        here.set(c, Known { state: CellState::Whole { since: k }, within: false });
        save.world.set_here(here);
        // Something may have stopped there already, while the place wasn't here and got no mark of it. Neither side has one where nothing
        // ever was, and then nobody would wake it.
        let places = save.world.places();
        let there = |g: &Vec<ObjectId>| g.iter().any(|x| places.cell(*x) == Some(c));
        let lie = groups_of(&save.key).ok_or(Failed::Refused)?.islands().into_iter().filter(there);
        let since = |g: &Vec<ObjectId>| g.iter().filter_map(|x| save.world.stop_of(*x)).map(|s| s.0).max();
        let mut stopped: Vec<(u64, Vec<ObjectId>)> = lie.filter_map(|g| Some((since(&g)?, g))).collect();
        stopped.sort_unstable();
        for (since, g) in stopped {
            save.world.mark_bare_cells_of(&g, since);
        }
        // What is here already stays as it is, and what was here or never came to be doesn't come back.
        let had = |x: &ObjectId| self.seen.contains(x) || self.made.contains(x) || self.wanted.contains(x);
        // Unless it came in later than this: then it was still outside. (No test shows it: 160 random worlds come out right without.)
        let later = |x: &ObjectId| self.joined.range((*x, k)..).next().is_some_and(|(y, _)| y == x);
        a.ids.retain(|x| !had(x) || save.world.store().exists(*x) || later(x));
        self.counts.joined += a.ids.len() as u64;
        self.joined.extend(a.ids.iter().map(|&x| (x, k)));
        self.r.cells.arrivals.add(a);
        Ok(())
    }

    /// Gives the histories back, for another small world. It can't go on after that, but tells what came of it.
    pub(super) fn take_past(&mut self) -> [Past; 2] {
        std::mem::take(&mut self.past)
    }

    /// The first frame that the two sides don't share.
    pub(super) fn parted(&self) -> Frame {
        self.apart
    }

    pub(super) fn met(&self) -> &BTreeSet<usize> {
        &self.met
    }

    /// Where each thing inside was when, by where it looked or lay: from a frame on, until the next one.
    pub(super) fn paths(&self) -> BTreeMap<ObjectId, Vec<(Frame, Area)>> {
        let mut out: BTreeMap<ObjectId, Vec<(Frame, Area)>> = BTreeMap::new();
        if let Some(n) = self.r.notes() {
            n.trails(Frame(0), self.r.frame).for_each(|t| out.entry(t.id).or_default().push((t.from, t.area)));
        }
        out.values_mut().for_each(|at| at.sort_by_key(|(f, _)| *f));
        out
    }

    /// The cells that are worked out here, those that it took in on the way with them.
    pub(super) fn has_cells(&self) -> impl Iterator<Item = &CellKey> {
        self.cells.keys()
    }

    /// What is inside beside what lay in its cells, but for what is fixed and as it always was.
    pub(super) fn took_in(&self) -> BTreeSet<ObjectId> {
        let still = |x: &ObjectId| self.r.physics.is_static(*x) && !self.touched.contains_key(x);
        self.joined().into_iter().filter(|x| !still(x)).collect()
    }

    /// What there is of it at the frame it has come to.
    /// Its world and the physics as they stand.
    pub(super) fn state(&mut self) -> Option<(World, Arc<Keyframe>)> {
        self.r.save_state()
    }

    pub fn worked(&mut self) -> Result<Worked, Failed> {
        self.worked_beside(&BTreeSet::new())
    }

    /// [`Self::worked`], and the places in `fetch` are fetched from the others once it is in: what lies there may still be a guess here, and in any other place that wasn't worked out.
    pub(super) fn worked_beside(&mut self, fetch: &BTreeSet<CellKey>) -> Result<Worked, Failed> {
        let (world, key) = self.r.save_state().ok_or(Failed::Refused)?;
        let at = self.r.frame;
        if !is_known_in(&world, |c| self.cells.contains_key(c) && !fetch.contains(c)) {
            return Err(Failed::Open);
        }
        self.worked_of(at, (&world, &key), &self.seen, |k| k <= at)
    }

    /// How many of `who`'s actions did something on their own side, by what that side noted, and do nothing here. Those that this small world had
    /// nothing to do with aren't in it, nor those about no thing.
    pub fn lost(&self, own: &Past, who: MemberKey) -> usize {
        let Some(new) = self.r.notes() else { return 0 };
        let did = |f: Frame, a: &Act| {
            let now = new.at(f).and_then(|n| n.acts.iter().find(|b| b.entry == a.entry));
            now.is_none_or(|b| !b.did.is_empty() || !b.needs.is_empty())
        };
        let frames = own.notes.frames(Frame(0), Frame(self.r.frame.0.saturating_sub(1)));
        let own = frames.flat_map(|(f, n)| n.acts.iter().map(move |a| (f, a)));
        own.filter(|(f, a)| a.author == who && !a.common && !a.did.is_empty() && !did(*f, a)).count()
    }

    /// What a side changed in a place that both had begun, before the first kept state of the version this went on from, and that isn't in it: each action once for each thing.
    /// What was done on purpose is in it but for guesses ([`Self::before_it_began`]), and what they made there or brought there came along ([`Self::waited`]). The known limit in divergence.md 4.5k.
    pub fn dropped(&self) -> Vec<LeftOut> {
        let came: BTreeSet<ObjectId> = self.joined();
        let ran = |f: Frame, id: EntryRef| {
            let now = self.r.notes().and_then(|n| n.at(f));
            now.is_some_and(|n| n.acts.iter().any(|a| a.entry == id && !a.did.is_empty()))
        };
        let (mut out, mut said) = (Vec::new(), BTreeSet::new());
        for (c, base) in self.begun.iter().filter_map(|(c, whose)| Some((c, (*whose)?))) {
            let Some(before) = self.cells.get(c).and_then(|k| k.0.checked_sub(1)) else { continue };
            for (at, n) in self.past[1 - base].notes.frames(self.apart, Frame(before)) {
                for a in n.acts.iter().filter(|a| a.cells.contains(c) && !ran(at, a.entry)) {
                    let e = self.entries.get(&at).into_iter().flatten().find(|e| e.id() == a.entry);
                    let edit = |x: ObjectId| e.and_then(|e| did_to(e, x));
                    let new =
                        a.did.iter().map(|&x| (x, edit(x))).filter(|(x, edit)| edit.is_some() || !came.contains(x));
                    for (thing, edit) in new.filter(|(x, _)| said.insert((a.entry, *x))) {
                        out.push(LeftOut { who: a.author, thing, at, edit });
                    }
                }
            }
        }
        out
    }

    /// The cells that each thing lay in which moved or changed here, now or on either side, since the small world began. What a script made, removed or changed from another cell never lay in that one, so the
    /// two are named together ([`Self::done_from_afar`]): else nobody would hear of what happened where no other thing came from or went to.
    pub fn went(&self) -> Vec<BTreeSet<CellKey>> {
        let touched = |x: &ObjectId| self.touched.contains_key(x);
        let mut of: BTreeMap<ObjectId, BTreeSet<CellKey>> = BTreeMap::new();
        for notes in self.r.notes().into_iter().chain(self.past.iter().map(|p| &p.notes)) {
            let all = notes.frames(self.start(), self.r.frame).flat_map(|(_, n)| &n.went).filter(|w| touched(&w.id));
            all.for_each(|w| of.entry(w.id).or_default().extend(w.was.into_iter().chain(w.is)));
        }
        let worlds = self.past.iter().filter_map(|p| p.states.range(..=self.r.frame).next_back()).map(|(_, (w, _))| w);
        for w in worlds.chain([self.world()]) {
            let places = w.places();
            for x in self.touched.keys() {
                of.entry(*x).or_default().extend(places.cell(*x).or_else(|| w.went_from(*x)));
            }
        }
        let mut out = self.done_from_afar(&of);
        out.extend(of.into_values().filter(|cells| !cells.is_empty()));
        out
    }

    /// The cells from which a script did something to a thing in another one, with that one: by what the scripts on each object did to others, and for what they made or what went with something, by the cells in
    /// which the same script ran in that frame. That may name more than there was, which costs work and changes nothing. `lay`: the cells of whatever moved or changed.
    fn done_from_afar(&self, lay: &BTreeMap<ObjectId, BTreeSet<CellKey>>) -> Vec<BTreeSet<CellKey>> {
        let mut out: BTreeSet<BTreeSet<CellKey>> = BTreeSet::new();
        let cells = |x: &ObjectId| lay.get(x).filter(|cells| !cells.is_empty());
        // Only from here: a side's own notes are of the whole domain.
        let mut here: BTreeSet<CellKey> = self.cells.keys().copied().collect();
        here.extend(lay.values().flatten());
        let ends = self.past.iter().filter_map(|p| p.states.range(..=self.r.frame).next_back()).map(|(_, (w, _))| w);
        let worlds: Vec<_> = ends.chain([self.world()]).map(World::places).collect();
        for notes in self.r.notes().into_iter().chain(self.past.iter().map(|p| &p.notes)) {
            for (x, run) in notes.runs().during(self.start(), self.r.frame) {
                let did: Vec<_> = run.by.did.iter().filter_map(cells).flatten().copied().collect();
                if did.is_empty() {
                    continue;
                }
                let own = worlds.iter().filter_map(|w| w.cell(x)).chain(cells(&x).into_iter().flatten().copied());
                out.insert(own.filter(|c| here.contains(c)).chain(did).collect());
            }
            for (_, n) in notes.frames(self.start(), self.r.frame).filter(|(_, n)| !n.awake.ran.is_empty()) {
                let is_new = |w: &&super::notes::Went| w.was.is_none() || w.is.is_none();
                for w in n.went.iter().filter(is_new).filter(|w| cells(&w.id).is_some()) {
                    let Some(at) = w.is.or(w.was).filter(|_| !n.acts.iter().any(|a| a.did.contains(&w.id))) else {
                        continue;
                    };
                    let by: BTreeSet<_> = n.awake.ran.iter().filter(|(c, _)| *c == at).map(|(_, s)| *s).collect();
                    let from = n.awake.ran.iter().filter(|(c, s)| by.contains(s) && here.contains(c)).map(|(c, _)| *c);
                    out.insert(from.chain([at]).collect());
                }
            }
        }
        out.into_iter().filter(|cells| cells.len() > 1).collect()
    }

    /// The frame it began at.
    fn start(&self) -> Frame {
        self.saves.keys().next().copied().unwrap_or(self.r.frame)
    }

    /// The cells it is right in by now, each with the hash of what lies in it.
    pub(super) fn cells_worked(&self) -> BTreeMap<CellKey, Hash> {
        let is_in = |(c, k): &(&CellKey, &Frame)| **k <= self.r.frame && !self.nobodys.contains(*c);
        let inside = self.cells.iter().filter(is_in).map(|(c, _)| *c).collect();
        self.r.world.part_world().map(|w| w.hash_of_each(&inside)).unwrap_or_default()
    }

    /// The same as of each state on the way, the oldest first, with the small world of that frame. One in which something is a guess in a place that is worked out is
    /// left out. A place counts only after the frame it begins at: the state of that one was kept before anything came into it, and that it's empty would be said of a place in which
    /// the floor lies. There this machine's own state is right, as nothing was done yet that the two don't share.
    pub fn on_the_way(&self) -> Result<Vec<(Worked, World)>, Failed> {
        let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
        for (&f, s) in &self.saves {
            // Whatever comes in only later is still where it is on its side.
            seen.extend(s.world.store().objects());
            if is_known_in(&s.world, |c| self.cells.contains_key(c)) {
                out.push((self.worked_of(f, (&s.world, &s.key), &seen, |k| k < f)?, s.world.clone()));
            }
        }
        Ok(out)
    }

    /// What is in this state of the small world. `seen`: all that ever was in it up to there. `has`: whether what lies in a place that begins at this frame is in it.
    fn worked_of(
        &self,
        at: Frame,
        (world, key): (&World, &Keyframe),
        seen: &BTreeSet<ObjectId>,
        has: impl Fn(Frame) -> bool,
    ) -> Result<Worked, Failed> {
        let places = world.places();
        let mut ids: BTreeSet<ObjectId> = world.store().objects().filter(|&x| places.cell(x).is_some()).collect();
        ids.extend(seen.iter().copied().filter(|&x| world.went_from(x).is_some()));
        let inside: Vec<(CellKey, Frame)> =
            self.cells.iter().map(|(&c, &k)| (c, k)).filter(|(c, k)| has(*k) && !self.nobodys.contains(c)).collect();
        // And since when time stands still there.
        ids.extend(world.gone_in(&inside.iter().map(|(c, _)| (*c, false)).collect::<Vec<_>>()));
        let all = seen.iter().chain(&self.made).chain(&self.wanted).copied();
        let absent = all.filter(|x| !world.store().exists(*x) && !ids.contains(x)).collect();
        let whole = |k: Frame| Known { state: CellState::Whole { since: k }, within: false };
        let cells = inside.into_iter().map(|(c, k)| (c, whole(k))).collect();
        let image = groups_of(key).ok_or(Failed::Refused)?;
        let has_body = |x: &ObjectId| image.group_of(*x).is_some() || image.has_static(*x);
        let bodies: Vec<ObjectId> = ids.iter().copied().filter(has_body).collect();
        let (image, _) = image.only(&bodies).map_err(|_| Failed::Refused)?;
        let world = world.part_of(&ids).map_err(|_| Failed::Refused)?;
        Ok(Worked {
            arrival: Arrival {
                at,
                cells,
                world,
                ids,
                named: None,
                tellers: Vec::new(),
                image,
                replaces: true,
                woke: false,
                stands: false,
                own: None,
                older: None,
                guess: false,
            },
            absent,
            nobodys: self.nobodys.clone(),
            since: self.since.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::joined::tests::{BODY, BOX, part, two_boxes};
    use super::*;

    /// (Case 44, @provenance-eng, @engine-architect) What is still a guess at the end holds up a return if it lies in a place that was worked out, and so does such a place that is one itself. Anywhere else it
    /// doesn't: what others are right about is fetched from them after it, and the rest is right here without it. Red with any guess holding it up, and with none.
    ///
    /// (Case 45, `l45-1050e`) The same where nothing was worked out at all: somebody's body was a guess there, and nobody had its place to give. Red with only the fetched places passed over.
    #[test]
    fn a_guess_holds_up_a_return_only_where_that_was_worked_out() {
        let mut r = two_boxes((-12.8, 0.25), (16.3, 0.25));
        let (w, _) = r.save_state().expect("a state");
        let [here, there] = [BODY, BOX].map(|x| w.places().cell(x).expect("a place"));
        assert_ne!(here, there);
        let with = |things: &[ObjectId], cells: &[CellKey]| {
            let mut w = w.clone();
            w.mark_open(things.iter().copied(), Frame(20));
            w.open_cells(cells.iter().copied().collect(), Frame(20));
            w
        };
        for (what, w, worked, known) in [
            ("nothing is one", with(&[], &[]), vec![here, there], true),
            ("it lies elsewhere", with(&[BOX], &[there]), vec![here], true),
            ("it lies in what was worked out", with(&[BOX], &[]), vec![there], false),
            ("another one does", with(&[BOX, BODY], &[there]), vec![here], false),
            ("such a place is one", with(&[BOX], &[there, here]), vec![here], false),
            ("nothing was worked out", with(&[BOX, BODY], &[there, here]), vec![], true),
        ] {
            assert_eq!(is_known_in(&w, |c| worked.contains(c)), known, "{what}");
        }
    }

    /// (Case 44, @provenance-eng, @engine-architect) A box was a guess at the state the small world begins with. If either side had it for certain then or later, just as it is, it is none. If it was another
    /// when it was known at last, or never was, it stays one. Its place goes by it. Red with the guess taken over as it is: nothing in the small world ends it, and the return ends open.
    #[test]
    fn a_guess_that_turned_out_right_is_none() {
        type Later = fn(&mut World);
        let sure: Later = |w| w.are_certain([BOX]);
        let moved: Later = |w| {
            w.are_certain([BOX]);
            let mut at = *w.store().get::<pe_sim::Transform>(BOX).expect("placed");
            at.pos[0] += 0.1;
            w.insert(BOX, at).expect("moved");
        };
        let never: Later = |_| {};
        for (what, on, at, later, right) in [
            ("known later here", 0, 60, sure, true),
            ("known later there", 1, 60, sure, true),
            ("known there all along", 1, 30, sure, true),
            ("it had moved", 0, 60, moved, false),
            ("never known", 0, 60, never, false),
        ] {
            let mut r = two_boxes((16.3, 0.25), (-12.3, 0.25));
            for _ in 0..90 {
                r.step(&[], false);
            }
            let (mut world, key) = r.save_state().expect("a state");
            world.mark_open([BOX], Frame(20));
            world.follow_open();
            let cell = part(&r).places().cell(BOX).expect("a place");
            assert!(world.open().cells.contains_key(&cell), "{what}: its place is one too");
            let mut past = [Past::default(), Past::default()];
            past[0].states.insert(Frame(30), (world.clone(), key.clone()));
            let mut then = world.clone();
            later(&mut then);
            then.follow_open();
            past[on].states.insert(Frame(at), (then, key.clone()));
            assert!(is_guess(&past[0], Frame(30), &cell));
            assert!(!is_guess(&past[1], Frame(30), &cell), "{what}");
            let mut a = whole_things_of(Frame(30), &world, &key, [BODY, BOX]).expect("what lies there");
            assert!(a.world.open().things.contains_key(&BOX), "{what}: it tests nothing");
            is_known_by_now(&past, Frame(30), &mut a.world);
            a.world.follow_open();
            assert_eq!(!a.world.open().things.contains_key(&BOX), right, "{what}");
            assert_eq!(a.world.open().cells.is_empty(), right, "{what}: {:?}", a.world.open().cells);
            // The same in the world by itself, as what lies in no place is there from the start.
            let mut whole = world.clone();
            is_known_by_now(&past, Frame(30), &mut whole);
            assert_eq!(whole.open().things.is_empty(), right, "{what}");
        }
    }

    /// (@chunks-reviewer) The place that the box lies in is a guess by itself, and later it is none and has another thing in it as well. If nobody can say that this one came in since, it was missing: the place stays a
    /// guess, or what is worked out without it would take it from everybody. It came in since if it lay elsewhere for certain, or if it was made only later (@engine-architect). Red with only what lies there
    /// at first looked at.
    #[test]
    fn a_place_from_which_something_may_be_missing_stays_a_guess() {
        enum Was {
            Missing,
            Elsewhere { guess: bool },
            MadeAt(u64),
        }
        for (what, was, right) in [
            ("it was missing", Was::Missing, false),
            ("it lay elsewhere", Was::Elsewhere { guess: false }, true),
            ("it may have lain elsewhere", Was::Elsewhere { guess: true }, false),
            ("it was made later", Was::MadeAt(130), true),
            ("it was made at about that time", Was::MadeAt(65), false),
        ] {
            let mut r = two_boxes((-12.8, 0.25), (-12.3, 0.25));
            let (mut full, key) = r.save_state().expect("a state");
            let cell = full.places().cell(BOX).expect("a place");
            let alone = full.part(full.store().objects().filter(|x| *x != BODY)).expect("a part");
            let mut first = alone.clone();
            match was {
                Was::Missing => {}
                Was::Elsewhere { guess } => {
                    first = full.clone();
                    let mut at = *first.store().get::<pe_sim::Transform>(BODY).expect("placed");
                    at.pos[0] += 40.0;
                    first.insert(BODY, at).expect("moved");
                    if guess {
                        first.mark_open([BODY], Frame(20));
                    }
                }
                Was::MadeAt(step) => {
                    let mut w = alone.clone();
                    let (who, made) = (full.store().node(BODY).creator, pe_sim::Node::made_at(step));
                    w.create_at(BODY, None, None, who, pe_world::GENESIS, made).expect("made");
                    w.insert(BODY, *full.store().get::<pe_sim::Transform>(BODY).expect("placed")).expect("placed");
                    w.set_here(full.here().clone());
                    full = w;
                }
            }
            assert_eq!(full.places().cell(BODY), Some(cell), "{what}: both are there in the end");
            assert_ne!(first.places().cell(BODY), Some(cell), "{what}: only the box is there at first");
            first.set_here(full.here().clone());
            first.open_cells([cell].into(), Frame(20));
            let mut past = [Past::default(), Past::default()];
            past[0].states.insert(Frame(66), (first.clone(), key.clone()));
            past[0].states.insert(Frame(200), (full.clone(), key.clone()));
            let mut a = first.clone();
            is_known_by_now(&past, Frame(66), &mut a);
            assert_eq!(!a.open().cells.contains_key(&cell), right, "{what}: {:?}", a.open().cells);
        }
    }
}
