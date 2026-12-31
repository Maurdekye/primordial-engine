//! (Regions: every player holds the whole domain) What others say of the places they are in goes in here, and the edits
//! since then are judged again on it.
//!
//! **A copy is what follows from all answers and all signed edits, in the order of their frames.** An answer is the state at the start of its frame and
//! comes some seconds later. So whatever edits did since then is worked out again, one after the other: also to things that no answer names. Somebody
//! takes a box off a cart that rolls elsewhere: where the box lies follows from where the cart was, and nobody else would ever put it right.
//!
//! - **[`Edit`]:** what is kept of an edit for that, with the worlds before and after it, which share all that is the same. It is part of the world's state.
//! - **[`World::judge_again`]** works out what becomes of an answer and the edits since, beside the running world and without any physics.
//! - **What runs here isn't touched.** If an edit comes out differently for something that does, the running world has to go back to that edit's frame, and
//!   that is what is said.
//! - **Every thing's row has the frame of the answer it came with,** or its place's. An edit never gives one a frame.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use pe_core::coords::CellKey;
use pe_core::{Frame, Hash, MemberKey, ObjectId};
use pe_seams::statement::Gap;
use pe_seams::{ImportError, SignedEntry};
use pe_sim::Missed;

use crate::apply::Footprint;
use crate::here::CellState;
use crate::leans::LeansOn;
use crate::part::Goes;
use crate::places::Places;
use crate::world::World;

/// By the frame they are stamped with, in the order they were applied.
pub type Edits = BTreeMap<Frame, Vec<Edit>>;

/// Those who are gone, by the frame at which their end began, each with the step from which on it was known here, and as of when what counts of theirs was
/// said ([`pe_seams::statement::Ends::word_said_at`]).
pub type Gones = BTreeMap<(MemberKey, Frame), (Frame, Frame)>;

/// What somebody said of a thing in an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Said {
    at: Frame,
    who: MemberKey,
    /// How it was ([`World::hash_as_said`]), and whether it was a guess of theirs.
    is: Hash,
    guess: bool,
}

impl Said {
    fn of(came: &World, x: ObjectId, who: MemberKey, at: Frame) -> Said {
        Said { at, who, is: came.hash_as_said(x), guess: came.open.things.contains_key(&x) }
    }
}

/// What an edit read and what it did, as whoever applied it noted ([`World::note_edit`]).
#[derive(Debug, Default)]
pub(crate) struct Did {
    /// What it asked for, also what wasn't there, and all that what it names hangs on: where that is decides whether its author is near enough.
    read: BTreeSet<ObjectId>,
    /// What it named, made, changed or deleted, with all that went along.
    wrote: BTreeSet<ObjectId>,
    /// Those of which its result goes by all that hangs below them, too.
    whole: BTreeSet<ObjectId>,
    /// Those whose lists it asked for.
    lists: BTreeSet<ObjectId>,
    /// Those that it marked as a guess, with all that hung below them. What it only put something under is among them, so that can be all of a home.
    marked: BTreeSet<ObjectId>,
    /// What that guess leans on, if that is all that makes it one.
    leans: Option<LeansOn>,
}

/// What an edit's result goes by, as far as its kind says so ([`World::concerns`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// What it asked for and changed, and what hangs above and below that.
    Near,
    /// The same, and it leaves marks.
    Deletes,
    /// The same, but it looks at all things with some data, or at all that went with a deletion, and nothing notes that. When it is judged again, everything goes in.
    Wide,
    /// The same, and all things with a script's data concern it.
    Scripts,
}

impl Kind {
    /// Every kind of edit that isn't known to go by no more is a wide one: what brings something back goes by all that went with it, and scripts, shaders and their versions are rare. And whether it could
    /// add a shape.
    fn of(entry: &SignedEntry) -> (Kind, bool) {
        use crate::components::ids::COLLIDER;
        use crate::edit::Op::*;
        let Some((tx, _)) = crate::branch::decode_edit(entry) else { return (Kind::Wide, true) };
        let shapes = |op: &crate::edit::Op| match op {
            Create { rows, .. } => rows.iter().any(|r| r.component == COLLIDER),
            SetRow { row, .. } => row.component == COLLIDER,
            // They need the row to be there.
            SetField { .. } | SetFieldIn { .. } | RemoveRow { .. } | Delete { .. } | Reparent { .. } => false,
            SetLink { .. } | SetAsset { .. } | SetFieldMode { .. } | RestoreFeed { .. } => false,
            _ => true,
        };
        let is_near = |op: &crate::edit::Op| {
            matches!(
                op,
                Create { .. }
                    | Copy { .. }
                    | Delete { .. }
                    | Reparent { .. }
                    | RemoveRow { .. }
                    | SetRow { .. }
                    | SetField { .. }
                    | SetFieldIn { .. }
                    | SetLink { .. }
                    | SetAsset { .. }
                    | SetFieldMode { .. }
                    | RestoreFeed { .. }
            )
        };
        let kind = match &tx.ops {
            all if all.iter().any(crate::edit::Op::is_of_scripts) => Kind::Scripts,
            all if all.iter().all(is_near) => {
                let deletes = all.iter().any(|op| matches!(op, Delete { .. }));
                if deletes { Kind::Deletes } else { Kind::Near }
            }
            _ => Kind::Wide,
        };
        (kind, tx.ops.iter().any(shapes))
    }
}

/// Things of an answer as they were when an edit was judged on it: the news that edit had.
#[derive(Debug)]
struct News {
    world: World,
    ids: Arc<BTreeSet<ObjectId>>,
    /// What `ids` hang on there, worked out when somebody asks.
    on: OnceLock<BTreeSet<ObjectId>>,
    /// How long all marks there are, too.
    marks: OnceLock<usize>,
}

impl News {
    fn of(world: &World, ids: &Arc<BTreeSet<ObjectId>>) -> News {
        let mut world = world.clone();
        // A state that keeps all the states before it would keep them for good.
        (world.old.edits, world.old.certain) = (Arc::default(), Arc::default());
        News { world, ids: Arc::clone(ids), on: OnceLock::new(), marks: OnceLock::new() }
    }

    fn marks(&self) -> usize {
        *self.marks.get_or_init(|| crate::tree::tombstones_record_len(&self.world))
    }

    fn have_below(&self, x: &ObjectId) -> bool {
        let s = &self.world.store;
        self.on.get_or_init(|| self.ids.iter().filter_map(|x| s.parent(*x)).collect()).contains(x)
    }

    /// Whether whoever gets these gets every mark of a place that `old` has, too, and no other from it: with the same things in both, `old` is needed no more then.
    fn mark_all_that(&self, old: &News) -> bool {
        let (new, old) = (&self.world.open, &old.world.open);
        let has = |(c, since): (&CellKey, &Frame)| {
            new.cells.get(c).is_some_and(|n| n <= since) && (old.visited.contains(c) || !new.visited.contains(c))
        };
        Arc::ptr_eq(new, old) || old.cells.iter().all(has)
    }
}

/// Those of `ids` that are among `of`, by the smaller of the two; `None`: all.
fn among<'a>(ids: &'a BTreeSet<ObjectId>, of: Option<&'a BTreeSet<ObjectId>>) -> Vec<ObjectId> {
    match of {
        None => ids.iter().copied().collect(),
        Some(of) if of.len() < ids.len() => of.iter().filter(|x| ids.contains(x)).copied().collect(),
        Some(of) => ids.iter().filter(|x| of.contains(x)).copied().collect(),
    }
}

/// News that aren't in an edit's worlds, since they had nothing to do with it, but for `but`. Should they matter later, by what somebody else says, they go in then.
#[derive(Clone, Debug)]
struct Left {
    news: Arc<News>,
    but: BTreeSet<ObjectId>,
}

impl Left {
    fn has(&self, x: &ObjectId) -> bool {
        self.news.ids.contains(x) && !self.but.contains(x)
    }
}

/// What one answer leaves out goes on the edits' lists here. Players say the same things again each second, so what the new news have all of comes off them.
#[derive(Default)]
struct Leaving {
    /// The answer's things as of the last edit, until an edit changes which these are.
    ids: Option<Arc<BTreeSet<ObjectId>>>,
    /// Whether they have all of such older ones, by where those are: they last as long as the running world does.
    has_all: BTreeMap<*const BTreeSet<ObjectId>, bool>,
}

impl Leaving {
    fn ids(&mut self, ids: &BTreeSet<ObjectId>) -> &Arc<BTreeSet<ObjectId>> {
        self.ids.get_or_insert_with(|| Arc::new(ids.clone()))
    }

    fn changes(&mut self) {
        *self = Leaving::default();
    }

    /// `left` of an edit that got `got`, with `news` as well.
    fn add(&mut self, left: &[Left], news: Arc<News>, got: &BTreeSet<ObjectId>) -> Vec<Left> {
        let mut is_old = |l: &&Left| {
            let all = || l.news.ids.len() <= news.ids.len() && l.news.ids.is_subset(&news.ids);
            *self.has_all.entry(Arc::as_ptr(&l.news.ids)).or_insert_with(all) && news.mark_all_that(&l.news)
        };
        let mut out: Vec<Left> = left.iter().filter(|l| !is_old(l)).cloned().collect();
        out.push(Left { news, but: BTreeSet::new() });
        out.iter_mut().for_each(|l| l.but.extend(among(got, Some(&*l.news.ids))));
        out.retain(|l| l.but.len() < l.news.ids.len());
        out
    }
}

/// What a state is asked for in [`Worlds`].
#[derive(Clone, Copy)]
enum Counts<'a> {
    All,
    News(&'a News),
    These(&'a BTreeSet<ObjectId>),
    Others(&'a BTreeSet<ObjectId>),
}

impl Counts<'_> {
    fn has(self, x: &ObjectId) -> bool {
        match self {
            Counts::All => true,
            Counts::News(n) => n.ids.contains(x),
            Counts::These(ids) => ids.contains(x),
            Counts::Others(ids) => !ids.contains(x),
        }
    }

    fn may_have_below(self, x: &ObjectId) -> bool {
        !matches!(self, Counts::News(n) if !n.have_below(x))
    }
}

/// States of the same things, asked together.
struct Worlds<'a>(Vec<(&'a World, Counts<'a>)>);

impl<'a> Worlds<'a> {
    /// Those that say something of `x`, with their numbers.
    fn with(&self, x: ObjectId) -> impl Iterator<Item = (usize, &'a World)> + '_ {
        self.0.iter().enumerate().filter(move |(_, (_, counts))| counts.has(&x)).map(|(n, (w, _))| (n, *w))
    }

    /// Those of `news` that are among `tops` or hang below one of them, by all of these worlds together. It costs what hangs there or what is news, whichever is less: all that players build may hang on one
    /// group.
    fn below(&self, tops: &BTreeSet<ObjectId>, news: &[&BTreeSet<ObjectId>]) -> BTreeSet<ObjectId> {
        let is_news = |x: &ObjectId| news.iter().any(|ids| ids.contains(x));
        let most = tops.len() + news.iter().map(|ids| ids.len()).sum::<usize>();
        let (mut seen, mut left) = (tops.clone(), tops.iter().copied().collect::<Vec<_>>());
        while let Some(x) = left.pop() {
            for (w, counts) in self.0.iter().filter(|(_, counts)| counts.may_have_below(&x)) {
                for y in w.store.children(x).filter(|y| counts.has(y)) {
                    if seen.insert(y) {
                        left.push(y);
                    }
                    if seen.len() > most {
                        return self.up_to(tops, news);
                    }
                }
            }
        }
        seen.retain(is_news);
        seen
    }

    /// [`Self::below`], from each of the news up.
    fn up_to(&self, tops: &BTreeSet<ObjectId>, news: &[&BTreeSet<ObjectId>]) -> BTreeSet<ObjectId> {
        let (mut are, mut are_not) = (tops.clone(), BTreeSet::new());
        for &x in news.iter().copied().flatten() {
            let (mut seen, mut left) = (BTreeSet::from([x]), vec![x]);
            let mut is_below = false;
            while let Some(y) = left.pop().filter(|_| !is_below) {
                is_below = are.contains(&y);
                if !is_below && !are_not.contains(&y) {
                    let above = self.with(y).filter_map(|(_, w)| w.store.parent(y));
                    left.extend(above.filter(|p| seen.insert(*p)));
                }
            }
            if is_below {
                are.insert(x)
            } else {
                are_not.append(&mut seen);
                false
            };
        }
        are.retain(|x| news.iter().any(|ids| ids.contains(x)));
        are
    }
}

/// A place that isn't as somebody's "the same" had it ([`World::arent_as_said`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAsSaid {
    /// As of when it was right before that.
    pub had: Option<Frame>,
    /// As of when they said it.
    pub at: Frame,
}

/// Something that isn't where it is here any more, and of which nobody has said yet where it is ([`World::is_astray`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Astray {
    /// As of which frame it was gone, by whoever said so last.
    gone: Frame,
    /// And who said so first.
    first: Frame,
    /// As of which frame it was right here until the first one said so.
    had: Option<Frame>,
}

/// An edit that was applied, kept in the world's own state until no answer from before it can come any more. So whoever steps again from an older state, or goes on
/// with that of a copy that stepped beside the game, has the right ones by themselves.
#[derive(Clone, Debug)]
pub struct Edit {
    pub at: Frame,
    entry: Arc<SignedEntry>,
    did: Arc<Did>,
    /// The old places it went by, each with the others who were there then.
    places: Arc<BTreeMap<CellKey, Vec<MemberKey>>>,
    kind: Kind,
    /// Whether it could add a collision shape.
    shapes: bool,
    /// The worlds before and after it, with what has come in since from before it: they are made anew each time it is judged again, or the next answer would
    /// undo what this one put right. `None` once no answer from before it counts any more.
    worlds: Option<Arc<(World, World)>>,
    /// What else came in since, the oldest first.
    left: Vec<Left>,
}

impl Edit {
    /// `entry`, stamped `at`, which made the second world of the first. `places`: old ones that it went by when it was judged before.
    fn made(
        at: Frame,
        (entry, (kind, shapes)): (Arc<SignedEntry>, (Kind, bool)),
        (mut before, mut after): (World, World),
        places: &BTreeMap<CellKey, Vec<MemberKey>>,
        left: Vec<Left>,
    ) -> Edit {
        let (did, there) = (Arc::clone(&after.old.did), before.presences());
        let mut places = places.clone();
        for c in after.old.went_by.iter() {
            places.entry(*c).or_insert_with(|| there.in_cell(c).map(|(m, _)| m).collect());
        }
        // A state that keeps all the states before it would keep them for good.
        for w in [&mut before, &mut after] {
            (w.old.edits, w.old.certain) = (Arc::default(), Arc::default());
        }
        Edit { at, entry, did, places: Arc::new(places), kind, shapes, worlds: Some(Arc::new((before, after))), left }
    }

    /// The same from the log, for a machine that never applied it, on the state `before` it as that machine has it.
    pub fn from_log(at: Frame, entry: &SignedEntry, before: &World) -> Edit {
        let after = before.with_edit(at, entry);
        Edit::made(
            at,
            (Arc::new(entry.clone()), Kind::of(entry)),
            (before.clone(), after),
            &BTreeMap::new(),
            Vec::new(),
        )
    }

    /// How many answers it keeps of which not everything went in, for a test that they don't pile up.
    #[doc(hidden)]
    pub fn left_out(&self) -> usize {
        self.left.len()
    }

    /// The world that it made, as long as that is kept. What came in since and had nothing to do with it isn't in there.
    pub fn after(&self) -> Option<&World> {
        self.worlds.as_ref().map(|w| &w.1)
    }

    /// Whether it brings back something that was here before.
    pub fn brings_back(&self) -> bool {
        let is = |op: &crate::edit::Op| matches!(op, crate::edit::Op::Undelete { .. } | crate::edit::Op::Bring { .. });
        crate::branch::decode_edit(&self.entry).is_some_and(|(tx, _)| tx.ops.iter().any(is))
    }

    /// What it brings whole ([`crate::edit::Op::Bring`]).
    fn brings(&self) -> Vec<ObjectId> {
        let id = |op: &crate::edit::Op| match op {
            crate::edit::Op::Bring { id, .. } => Some(*id),
            _ => None,
        };
        crate::branch::decode_edit(&self.entry)
            .map(|(tx, _)| tx.ops.iter().filter_map(id).collect())
            .unwrap_or_default()
    }

    /// Whether it went by something old, and so has a result that may turn out to be another.
    pub fn went_by_old(&self) -> bool {
        !self.places.is_empty()
    }

    /// Whether everybody who knew better has had their say, by what is in `now`: whoever gives an answer names whatever an edit made of something
    /// that they had moved meanwhile. So what nobody named is right.
    pub fn is_settled(&self, now: &World) -> bool {
        let said = |m: &MemberKey| now.has_word_of(m) >= Some(self.at);
        let is_right = |(c, who): (&CellKey, &Vec<MemberKey>)| {
            now.as_of(c) >= Some(self.at) || !who.is_empty() && who.iter().all(said)
        };
        self.places.iter().all(is_right)
    }

    /// Whose it is.
    pub fn author(&self) -> MemberKey {
        self.entry.entry.author
    }

    /// What it named, made, changed or deleted.
    pub fn wrote(&self) -> &BTreeSet<ObjectId> {
        &self.did.wrote
    }

    /// What wasn't there before it and is after it: made, brought or undeleted. Nothing once its worlds are let go, since no copy from before it is taken any more then.
    pub fn made_new(&self) -> impl Iterator<Item = &ObjectId> {
        let is_new =
            |(before, after): &(World, World), x: &ObjectId| !before.store().exists(*x) && after.store().exists(*x);
        self.worlds.iter().flat_map(move |w| self.did.wrote.iter().filter(move |x| is_new(w, x)))
    }

    /// What it deleted: it was there right before it, and isn't right after it. Nothing once no answer from before it counts any more.
    pub fn deleted(&self) -> impl Iterator<Item = ObjectId> + '_ {
        let worlds = self.worlds.as_deref();
        let went = move |x: &ObjectId| {
            worlds.is_some_and(|(before, after)| before.store.exists(*x) && !after.store.exists(*x))
        };
        self.did.wrote.iter().copied().filter(went)
    }

    /// Where `x` lay as it was made; `None` also once nobody needs to know that any more.
    fn lay(&self, x: ObjectId) -> Option<CellKey> {
        self.worlds.as_ref().and_then(|w| w.0.places().cell(x))
    }

    /// Of what is news (`ids`, and what `left` has), all that its result goes by, by what `did` says of it: what it asked for and did, with what that hangs on, what it is one thing with, and what hangs below
    /// what it changed or listed, in any of the worlds that say so. The world's settings always. And, news or not, all of that but what only hangs below. Whatever else it looks at only counts what is there
    /// ([`Self::is_near_a_limit`]), or makes it a [`Kind`] of its own.
    fn concerns(
        &self,
        did: &[&Did],
        before: &World,
        (news, ids): (&World, &BTreeSet<ObjectId>),
        left: &[Left],
    ) -> BTreeSet<ObjectId> {
        let mut next: BTreeSet<ObjectId> = settings(before).chain(settings(news)).collect();
        next.extend(did.iter().flat_map(|d| d.read.iter().chain(&d.wrote)));
        let tops: BTreeSet<ObjectId> = did.iter().flat_map(|d| d.whole.iter().chain(&d.lists)).copied().collect();
        if self.kind == Kind::Wide {
            // What went with a deletion comes back with it.
            let worlds = || [before, news].into_iter().chain(left.iter().map(|l| &l.news.world));
            let went: BTreeSet<_> =
                worlds().flat_map(|w| next.iter().filter_map(|x| w.tombstones.get(x))).map(|t| t.by).collect();
            let with = worlds().flat_map(|w| went.iter().flat_map(|by| w.tombstones.of_delete(by)));
            let with: Vec<ObjectId> = with.map(|(x, _)| x).collect();
            next.extend(with);
        }
        let of_left = left.iter().map(|l| (&l.news.world, Counts::News(&l.news)));
        let worlds = Worlds([(before, Counts::All), (news, Counts::All)].into_iter().chain(of_left).collect());
        let all_news: Vec<&BTreeSet<ObjectId>> = [ids].into_iter().chain(left.iter().map(|l| &*l.news.ids)).collect();
        next.extend(worlds.below(&tops, &all_news));
        let (mut out, mut things) = (BTreeSet::new(), BTreeSet::new());
        while let Some(x) = next.pop_first() {
            if !out.insert(x) {
                continue;
            }
            for (n, w) in worlds.with(x).filter(|(_, w)| w.store.exists(x)) {
                next.extend(w.store.parent(x));
                // How large a thing is, and with that where it and its marks lie, goes by all of its parts.
                let thing = crate::together::owner(&w.store, x);
                if things.insert((n, thing)) {
                    next.extend(crate::together::members(&w.store, thing));
                }
            }
        }
        out
    }

    /// Whether the things that wouldn't go in could decide whether it is too much for the world's limits, which count what is there: then all of them go in. With fewer shapes in all than one
    /// place may have, and marks that are smaller together than one record, no place can be too full. `marks`: how long those of the answer are.
    fn is_near_a_limit(
        &self,
        (before, after): &(World, World),
        news: &World,
        things: usize,
        marks: &dyn std::ops::Deref<Target = usize>,
    ) -> bool {
        let left = || self.left.iter().map(|l| &*l.news);
        let shapes = before.store.count(crate::components::ids::COLLIDER) + things;
        let shapes = || shapes + left().map(|n| n.ids.len()).sum::<usize>();
        if self.shapes && shapes() >= before.shape_limit().min(news.shape_limit()) {
            return true;
        }
        // A world in which something was deleted knows how long its marks are.
        self.kind == Kind::Deletes
            && crate::tree::tombstones_record_len(after) + **marks + left().map(|n| n.marks()).sum::<usize>()
                > crate::tree::record_limit()
    }

    /// Whether something is still a guess since it.
    fn has_marks(&self, now: &World) -> bool {
        self.went_by_old() && self.did.wrote.iter().any(|x| now.open.things.get(x) == Some(&self.at))
    }
}

/// The things with the world's settings: every edit goes by its limits.
fn settings(w: &World) -> impl Iterator<Item = ObjectId> + '_ {
    use crate::components::ids;
    // In a part: everybody has the settings.
    [ids::ACCESS, ids::LIMITS, ids::SIM_RANGE].into_iter().flat_map(|c| w.store.rows(c).map(|(x, _)| x))
}

/// What becomes of an answer with the edits since on top.
#[derive(Clone, Debug)]
pub struct Again {
    /// A world that has `ids` as they are to be: there, or gone, or neither.
    pub world: World,
    pub ids: BTreeSet<ObjectId>,
    /// Those of `ids` that an edit since then made or changed: their bodies are where their rows say, and not as the answer has them.
    pub edited: BTreeSet<ObjectId>,
    /// Those of `ids` that only came along since something hangs on them: nobody vouches for how they are here.
    pub along: BTreeSet<ObjectId>,
    /// How many edits were judged again, and how many of them came out differently.
    pub judged: usize,
    pub differed: usize,
    /// The frame of the first edit that came out differently for something that runs here, and all such things.
    pub back_to: Option<Frame>,
    pub ours: BTreeSet<ObjectId>,
    /// The running world's edits with those that were judged again as they are now ([`World::has_edits`]).
    pub edits: Arc<Edits>,
}

thread_local! {
    static GIVEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many things this thread has put into the worlds of edits that were judged again, and taken back from there, for tests that each gets only those that concern it.
#[doc(hidden)]
pub fn given() -> u64 {
    GIVEN.with(std::cell::Cell::get)
}

impl World {
    /// What is here and wasn't in `before`. It costs what differs.
    pub fn made_since(&self, before: &World) -> Vec<ObjectId> {
        let (homes, _) = self.places().differ(&before.places());
        let new = |x: &ObjectId| self.store.exists(*x) && !before.store.exists(*x);
        homes.into_iter().filter(new).collect()
    }

    /// This with `entry` applied.
    fn with_edit(&self, at: Frame, entry: &SignedEntry) -> World {
        let mut w = self.clone();
        w.begin_edit();
        let _ = w.apply_edit(at, entry);
        w
    }

    /// The last edit is forgotten: to be called before each one that is to be kept ([`Self::keep_edit`]).
    pub fn begin_edit(&mut self) {
        (self.old.went_by, self.old.did) = (Arc::default(), Arc::default());
    }

    /// An edit that asked for `missed` in `before` and named these made this of it.
    /// `whole`: those of which it goes by all that hangs below them.
    pub(crate) fn note_edit(
        &mut self,
        before: &World,
        missed: &Missed,
        named: &BTreeSet<ObjectId>,
        did: &Footprint,
        whole: BTreeSet<ObjectId>,
    ) {
        let s = &before.store;
        let above = move |x: &ObjectId| std::iter::successors(s.parent(*x), move |a| s.parent(*a));
        let mut read: BTreeSet<ObjectId> =
            s.unrecorded(|| named.iter().filter(|x| s.exists(**x)).flat_map(above).collect());
        read.extend(missed.read.iter().chain(&missed.lists).chain(&missed.objects));
        let mut wrote = did.changed();
        wrote.extend(named);
        self.old.did = Arc::new(Did { read, wrote, whole, lists: missed.lists.clone(), ..Did::default() });
    }

    /// It came out a guess, and marked these with all that hung below them ([`Did::marked`]).
    pub(crate) fn note_marked(&mut self, marked: BTreeSet<ObjectId>, leans: Option<&LeansOn>) {
        let did = Arc::get_mut(&mut self.old.did).expect("it was noted just now");
        (did.marked, did.leans) = (marked, leans.cloned());
    }

    /// `entry`, stamped `at`, has just made this of `before`, in which [`Self::begin_edit`] was called: it is kept, to be judged again. Whether nothing in it is
    /// from before: it went by nothing old, and brought nothing back.
    pub fn keep_edit(&mut self, at: Frame, entry: &SignedEntry, before: World) -> bool {
        let of = (Arc::new(entry.clone()), Kind::of(entry));
        let e = Edit::made(at, of, (before, self.clone()), &BTreeMap::new(), Vec::new());
        let is_new = !e.went_by_old() && !e.brings_back();
        let brought = e.brings();
        Arc::make_mut(&mut self.old.edits).entry(at).or_default().push(e);
        if !brought.is_empty() {
            // All of it is in the edit, and everybody has that: so it is known where it is and how, whatever was here before.
            let now = self.clone();
            // Not if it was refused: then what is here is as before (@chunks-reviewer).
            let is_its = |x: &ObjectId| now.store.exists(*x) && now.store.node(*x).version_entry == entry.id().0.0;
            self.rows_are_as_of(brought.into_iter().filter(is_its), entry.entry.author, at, &now);
        }
        is_new
    }

    /// The edits that are kept, stamped from `at` on.
    pub fn edits_from(&self, at: Frame) -> impl Iterator<Item = &Edit> {
        self.old.edits.range(at..).flat_map(|(_, all)| all)
    }

    /// How many of them, stamped from `from` on, had to do with something in `cell`: it lies there, or it was deleted there, moved there or taken out.
    pub fn edits_in(&self, cell: &CellKey, from: Frame) -> usize {
        let places = self.places();
        let is_in = |e: &Edit, x: ObjectId| {
            let now = places.cell(x).or_else(|| self.went_from(x));
            now == Some(*cell) || e.lay(x) == Some(*cell)
        };
        self.edits_from(from).filter(|e| e.wrote().iter().any(|x| is_in(e, *x))).count()
    }

    /// Whether an edit was let go that an answer as of `at` doesn't have, since that is the state at the start of its frame. It would be undone by it: what it made would lie elsewhere,
    /// and what it deleted would be back.
    pub fn has_let_go_since(&self, at: Frame) -> bool {
        self.old.let_go >= Some(at)
    }

    /// These are the edits that are kept from here on, as [`Self::judge_again`] gave them.
    pub fn has_edits(&mut self, edits: Arc<Edits>) {
        self.old.edits = edits;
    }

    /// From which frame on answers may still come and count: as of the word of whoever has had the least of it, but no older ones than `oldest`. `me`: this
    /// machine's player. Whoever has let go of their part and may come back with it is waited for all the while.
    fn answers_from(&self, oldest: Frame, me: &MemberKey) -> Frame {
        let there: BTreeSet<MemberKey> = self.presences().ranges().map(|(m, _)| *m).filter(|m| m != me).collect();
        let of_them = there.iter().map(|m| self.has_word_of(m).unwrap_or_default());
        let gone = self.old.words.iter().filter(|(m, _)| *m != me && !there.contains(m));
        let gone = gone.map(|(m, f)| (*f, self.may_come_back(m))).filter(|(f, back)| *back || *f >= oldest);
        let least = of_them.chain(gone.map(|(f, back)| if back { oldest } else { f })).min();
        least.map_or(Frame(u64::MAX), |f| f.max(oldest))
    }

    /// Lets go of what was kept for answers that can't come any more: edits, but for those of which something is still a guess, and the frames of
    /// single things. `oldest`: no answer from before that is taken.
    pub fn trim_edits(&mut self, oldest: Frame, me: &MemberKey) {
        let from = self.answers_from(oldest, me);
        // Somebody may come whose first word is from before that: while this player is alone each edit goes at once ([`Self::has_let_go_since`]).
        let is_kept = |all: &Vec<Edit>| all.iter().any(|e| e.worlds.is_some());
        let last = self.old.edits.range(..from).rev().find(|(_, all)| is_kept(all)).map(|(f, _)| *f);
        self.old.let_go = self.old.let_go.max(last);
        let goes = |e: &Edit| e.worlds.is_some() || !e.has_marks(self);
        if self.old.edits.range(..from).any(|(_, all)| all.iter().any(goes)) {
            let mut edits = Edits::clone(&self.old.edits);
            for (_, all) in edits.range_mut(..from) {
                all.iter_mut().for_each(|e| (e.worlds, e.left) = (None, Vec::new()));
                all.retain(|e| e.has_marks(self));
            }
            edits.retain(|_, all| !all.is_empty());
            self.old.edits = Arc::new(edits);
        }
        // A row in a place that somebody still owes their word on keeps its frame, or an older answer would replace a newer one there.
        let all = self.is_all_right_as_of().min(from);
        if self.old.rows.values().any(|r| r.at <= all) {
            Arc::make_mut(&mut self.old.rows).retain(|_, r| r.at > all);
        }
        if self.old.put_in.values().any(|f| *f <= all) {
            Arc::make_mut(&mut self.old.put_in).retain(|_, f| *f > all);
        }
        if self.old.handed.iter().any(|x| !self.open.things.contains_key(x)) {
            let open = Arc::clone(&self.open);
            Arc::make_mut(&mut self.old.handed).retain(|x| open.things.contains_key(x));
        }
    }

    /// These run here and are a guess, and somebody has said how they were at some frame: only from there on can they be put right, so no word on any place makes
    /// them certain.
    pub fn are_handed_on(&mut self, ids: &[ObjectId]) {
        if ids.iter().any(|x| !self.old.handed.contains(x)) {
            Arc::make_mut(&mut self.old.handed).extend(ids);
        }
    }

    /// What edits made of something old is right once everybody who knew better has had their say.
    pub fn end_settled(&mut self) {
        let mut sure: BTreeSet<ObjectId> = BTreeSet::new();
        for e in self.edits_from(Frame(0)).filter(|e| e.has_marks(self) && e.is_settled(self)) {
            let since_then = |x: &&ObjectId| self.open.things.get(x) == Some(&e.at) && !self.old.handed.contains(x);
            sure.extend(e.wrote().iter().filter(since_then));
        }
        if !sure.is_empty() {
            self.are_certain(sure);
        }
    }

    /// `ids` of `came`, an answer's things as of `at`, and then all edits that were stamped from that frame on, in their order: those of `log`, which are from before this
    /// world began, and those it keeps. This is the running world, and `runs` says what is worked out here.
    ///
    /// Each is judged on the state before it, with what this answer and the edits since made of that, and that is what is kept of it from then on. **What is here as of a later
    /// frame than the edit's stays as it is.** It costs applying those edits that something concerns which is another now, and of the things that are, each edit gets only those
    /// ([`Self::concerns`]): so not things times edits. When 40 towers fell far away, that was a second of standing still for everybody (Isolation Invariance). What an edit didn't get is
    /// kept beside it ([`Left`]), also if nothing concerned it: a later answer may bring what makes it matter.
    pub fn judge_again(
        &self,
        came: &World,
        ids: BTreeSet<ObjectId>,
        at: Frame,
        log: &Edits,
        runs: &dyn Fn(ObjectId) -> bool,
    ) -> Result<Again, ImportError> {
        self.judge_all(came, ids, at, log, runs, false)
    }

    /// [`Self::judge_again`] with every edit since `at` judged, and everything put into each. It takes things times edits, and has to come to the same: to test the other with.
    #[doc(hidden)]
    pub fn judge_again_on_everything(
        &self,
        came: &World,
        ids: BTreeSet<ObjectId>,
        at: Frame,
        runs: &dyn Fn(ObjectId) -> bool,
    ) -> Result<Again, ImportError> {
        self.judge_all(came, ids, at, &Edits::new(), runs, true)
    }

    fn judge_all(
        &self,
        came: &World,
        ids: BTreeSet<ObjectId>,
        at: Frame,
        log: &Edits,
        runs: &dyn Fn(ObjectId) -> bool,
        everything: bool,
    ) -> Result<Again, ImportError> {
        let mut out = Again {
            world: came.clone(),
            ids,
            edited: BTreeSet::new(),
            along: BTreeSet::new(),
            judged: 0,
            differed: 0,
            back_to: None,
            ours: BTreeSet::new(),
            edits: Arc::clone(&self.old.edits),
        };
        if out.ids.is_empty() {
            return Ok(out);
        }
        // The worlds of the edits are from when they were made, and the running one is asked in between: each has its own table of places, or one for all would go back and forth over
        // everything that is another since, with each edit. What is kept of them has the shared one again.
        let (places, own) = (self.places(), self.followed.apart(self.store.frame()));
        let mut anew: Vec<((Frame, usize), Edit)> = Vec::new();
        // The answer's things with what the edits up to here made of them.
        let mut news = came.only_news(&out.ids)?;
        let mut leaving = Leaving::default();
        let (mut held, mut has_marks): (Option<Arc<News>>, _) = (None, false);
        let mut of_scripts = None;
        let marks_of_came = std::cell::LazyCell::new(|| crate::tree::tombstones_record_len(came));
        let of_log = log.range(at..).flat_map(|(_, all)| all).map(|e| (None, e));
        let kept = self.old.edits.range(at..);
        let kept = kept.flat_map(|(f, all)| all.iter().enumerate().map(move |(n, e)| (Some((*f, n)), e)));
        for (nr, e) in of_log.chain(kept) {
            let Some(worlds) = e.worlds.as_deref() else { continue };
            let mut before = worlds.0.clone();
            before.followed = own.clone();
            let all_count = everything || e.is_near_a_limit(worlds, &news, out.ids.len(), &marks_of_came);
            let is_wide = matches!(e.kind, Kind::Wide | Kind::Scripts);
            let wide = all_count || is_wide || !news.knows_the_same_types(&before);
            let mut concerns = e.concerns(&[&e.did], &before, (&news, &out.ids), &e.left);
            let has_script_data = || out.ids.iter().any(|x| news.has_script_data(*x));
            let marks = news.marks_for(&before, &out.ids, &concerns);
            if !all_count
                && among(&out.ids, Some(&concerns)).is_empty()
                && marks.is_empty()
                && !(e.kind == Kind::Scripts && *of_scripts.get_or_insert_with(has_script_data))
            {
                if let Some(nr) = nr {
                    let news = held.get_or_insert_with(|| Arc::new(News::of(&news, leaving.ids(&out.ids))));
                    let mut e = e.clone();
                    e.left = leaving.add(&e.left, Arc::clone(news), &BTreeSet::new());
                    anew.push((nr, e));
                }
                // It comes to the same, a guess as before: with all that hangs below what it marked.
                if news.mark_below(e.at, &e.did, &before, &out.ids, &BTreeSet::new()) {
                    (held, has_marks) = (None, true);
                }
                continue;
            }
            // What would hang on itself in its world with only what goes in stays out, and a later answer may still bring it.
            let (mut got, mut rings) = <(BTreeSet<ObjectId>, BTreeSet<ObjectId>)>::default();
            let mut w = loop {
                let of = (!wide).then_some(&concerns);
                let mut new: BTreeSet<ObjectId> = BTreeSet::new();
                for l in &e.left {
                    let of_it = among(&l.news.ids, of).into_iter().filter(|x| !got.contains(x) && !l.but.contains(x));
                    let of_it: BTreeSet<ObjectId> = of_it.collect();
                    if !of_it.is_empty() {
                        rings.extend(
                            before.put_in_for_an_edit(&l.news.world, &of_it, Goes::In, &|x| l.news.ids.contains(x))?,
                        );
                        new.extend(of_it);
                    }
                    before.open_too(&l.news.world.marks_for(&before, &l.news.ids, &concerns));
                }
                let of_it: BTreeSet<ObjectId> = among(&out.ids, of).into_iter().filter(|x| !got.contains(x)).collect();
                if !of_it.is_empty() {
                    rings.extend(before.put_in_for_an_edit(&news, &of_it, Goes::In, &|x| out.ids.contains(x))?);
                    new.extend(of_it);
                }
                before.open_too(&news.marks_for(&before, &out.ids, &concerns));
                GIVEN.with(|g| g.set(g.get() + new.len() as u64));
                got.extend(new);
                let w = before.with_edit(e.at, &e.entry);
                // With what went in it may go by other things than it did.
                let more = e.concerns(&[&e.did, &w.old.did], &before, (&news, &out.ids), &e.left);
                let is_left =
                    |x: &&ObjectId| !got.contains(x) && (out.ids.contains(x) || e.left.iter().any(|l| l.has(x)));
                if wide || !more.iter().any(|x| is_left(&x)) {
                    break w;
                }
                concerns = more;
            };
            got.retain(|x| !rings.contains(x));
            let is_newer = |x: ObjectId| !self.is_astray(x) && self.row_as_of_in(&places, x) > Some(e.at);
            let touched: BTreeSet<ObjectId> = e.did.wrote.union(&w.old.did.wrote).copied().collect();
            // It may have put something where the answers have a guess.
            for l in &e.left {
                w.open_too(&l.news.world.marks_for(&w, &l.news.ids, &touched));
            }
            w.open_too(&news.marks_for(&w, &out.ids, &touched));
            // How it was after the edit until now: what wasn't in its worlds, as it came.
            let was = |x: &ObjectId| {
                let left = e.left.iter().rev().find(|l| l.has(x) && !e.did.wrote.contains(x));
                left.map_or(&worlds.1, |l| &l.news.world)
            };
            let news_then = nr.map(|_| held.take().unwrap_or_else(|| Arc::new(News::of(&news, leaving.ids(&out.ids)))));
            let (mut other, mut changes) = (false, false);
            for &x in touched.iter().filter(|x| !is_newer(**x)) {
                let same = w.same_object(was(&x), x);
                if same && !out.ids.contains(&x) {
                    continue;
                }
                other |= !same;
                if !runs(x) {
                    changes |= out.ids.insert(x);
                    out.edited.insert(x);
                } else {
                    // What runs here has gone on since: its rows are the running world's.
                    changes |= out.ids.remove(&x);
                    out.edited.remove(&x);
                    if !same {
                        out.back_to.get_or_insert(e.at);
                        out.ours.insert(x);
                    }
                }
            }
            out.judged += 1;
            out.differed += usize::from(other);
            held = None;
            // A script's edit may have made types that the answer's world doesn't have.
            if !w.knows_the_same_types(&news) || e.kind == Kind::Scripts {
                let before = std::mem::replace(&mut news, News::of(&w, &Arc::default()).world);
                let stayed: BTreeSet<ObjectId> = rings.difference(&touched).copied().collect();
                if !stayed.is_empty() {
                    news.put_in_for_an_edit(&before, &stayed, Goes::In, &|_| true)?;
                }
            } else {
                // What it touched, those of the news that hang below what it changed, since they may be marked, and what they hang on, if that isn't there. Nothing else goes by what is no news there.
                let tops = e.did.whole.union(&w.old.did.whole).copied().collect();
                let mut back = Worlds(vec![(&w, Counts::All)]).below(&tops, &[&out.ids]);
                back.extend(touched.iter().filter(|x| out.ids.contains(x)));
                // Where what it leaves as a guess lies or lay.
                let guesses = back.iter().filter(|x| w.open.things.contains_key(x));
                let (lay, lie) = (before.places(), w.places());
                let of = |x: &ObjectId| [lay.cell(*x), lie.cell(*x), before.went_from(*x), w.went_from(*x)];
                let of: BTreeSet<CellKey> = guesses.flat_map(of).flatten().collect();
                if wide {
                    // What stayed out of its world is there as it was before the answer.
                    back.extend(out.ids.difference(&rings));
                }
                for x in back.clone() {
                    let mut above = w.store.parent(x);
                    while let Some(a) = above.filter(|a| !news.store.exists(*a) && back.insert(*a)) {
                        above = w.store.parent(a);
                    }
                }
                GIVEN.with(|g| g.set(g.get() + back.len() as u64));
                // A place that was a guess when the edit was made, or by it, and is known by now doesn't become one again for those after it: if something in it is another now, that is a guess itself.
                let mut from = w.clone();
                let then = [&worlds.0, &worlds.1].map(|w| &w.open.cells);
                let is_known = |(c, since): (&CellKey, &Frame)| {
                    !self.open.cells.contains_key(c) && then.iter().any(|t| t.get(c) == Some(since))
                };
                if from.open.cells.iter().any(is_known) {
                    let open = Arc::make_mut(&mut from.open);
                    open.cells.retain(|c, since| !is_known((c, since)));
                    open.visited.retain(|c| open.cells.contains_key(c));
                }
                // The others of the news that hung below what it marked: nothing else in them concerns it.
                news.mark_below(e.at, &w.old.did, &before, &out.ids, &back);
                // What else is a guess there is one in the running world, too, or is known by now.
                news.put_in_for_an_edit(&from, &back, Goes::Back, &|_| true)?;
                // The places it makes a guess go on, also those where nothing lies any more, with what lay there.
                let goes = |(c, since): &(&CellKey, &Frame)| of.contains(c) || before.open.cells.get(c) != Some(since);
                let cells: BTreeMap<_, _> =
                    from.open.cells.iter().filter(goes).map(|(c, since)| (*c, *since)).collect();
                let visited = from.open.visited.iter().filter(|c| cells.contains_key(c)).copied().collect();
                let lay_in = |x: &ObjectId| {
                    let mut b = from.open.been.get(x)?.clone();
                    b.cells.retain(|c| cells.contains_key(c));
                    Some((*x, b)).filter(|(_, b)| !b.cells.is_empty())
                };
                let been = back.iter().filter_map(lay_in).collect();
                news.open_too(&crate::open::Open { cells, visited, been, ..Default::default() });
            }
            if let (Some(nr), Some(news)) = (nr, news_then) {
                let left = leaving.add(&e.left, news, &got);
                let (mut before, mut after) = (before, w.clone());
                (before.followed, after.followed) = (self.followed.clone(), self.followed.clone());
                let of = (Arc::clone(&e.entry), (e.kind, e.shapes));
                anew.push((nr, Edit::made(e.at, of, (before, after), &e.places, left)));
            }
            if changes {
                leaving.changes();
            }
        }
        if out.judged > 0 || has_marks {
            out.world = news;
        }
        if !anew.is_empty() {
            let edits = Arc::make_mut(&mut out.edits);
            for ((f, n), e) in anew {
                edits.get_mut(&f).expect("it was there")[n] = e;
            }
        }
        Ok(out)
    }

    /// Whether `x` has a script's data here, also if it is gone: whoever changes that script changes it as well.
    fn has_script_data(&self, x: ObjectId) -> bool {
        use crate::components::ids::{ACTIVE, HAND};
        let is_its = |c: pe_sim::ComponentId| c == ACTIVE || c != HAND && c.0 >= crate::script::SCRIPT_ID_FLOOR;
        self.store.object_rows(x).iter().any(|(c, ..)| is_its(*c))
            || self
                .tombstones
                .get(&x)
                .is_some_and(|t| t.rows.iter().map(|r| r.0).chain(t.modes.iter().map(|(k, _)| k.component)).any(is_its))
            || !self.rows_naming(crate::tree::table::FIELD_MODES, x).is_empty()
    }

    /// Marks those of `ids` that hung below what an edit at `at` marked, but for `done`, as it does it itself: in this state of them, and what else there was `before` it. Whether there are any.
    fn mark_below(
        &mut self,
        at: Frame,
        did: &Did,
        before: &World,
        ids: &BTreeSet<ObjectId>,
        done: &BTreeSet<ObjectId>,
    ) -> bool {
        if did.marked.is_empty() {
            return false;
        }
        let there = Worlds(vec![(self, Counts::These(ids)), (before, Counts::Others(ids))]);
        let mut marked = there.below(&did.marked, &[ids]);
        marked.retain(|x| !done.contains(x));
        if marked.is_empty() {
            return false;
        }
        let (open, leans) = (Arc::clone(&self.open), Arc::clone(&self.old.leans));
        let lay = self.places();
        self.mark_open_in(marked.clone(), at, &lay);
        if let Some(on) = &did.leans {
            self.lean((&open, &leans), marked, on);
        }
        true
    }

    /// The marks that this world has for places in which something of `concerns` lies or lay, here or in `before`, if one of `ids` lies there: with it they would go in, and an edit that
    /// asks for something that is gone goes by whether its place is a guess.
    fn marks_for(&self, before: &World, ids: &BTreeSet<ObjectId>, concerns: &BTreeSet<ObjectId>) -> crate::open::Open {
        let mut out = crate::open::Open::default();
        if self.open.cells.is_empty() {
            return out;
        }
        for w in [self, before] {
            let places = w.places();
            for c in concerns.iter().filter_map(|x| places.cell(*x).or_else(|| w.went_from(*x))) {
                let Some(since) = self.open.cells.get(&c) else { continue };
                let is_new = before.open.cells.get(&c).is_none_or(|had| had > since);
                if is_new
                    && !out.cells.contains_key(&c)
                    && self.things_in(&[(c, false)]).iter().any(|x| ids.contains(x))
                {
                    out.cells.insert(c, *since);
                    out.visited.extend(self.open.visited.get(&c));
                }
            }
        }
        out
    }

    /// Whether `x` was deleted at `at` or later, as far as anything is left that says so ([`crate::stones`]).
    pub fn deleted_since(&self, x: ObjectId, at: Frame) -> bool {
        let stone = self.tombstones.get(&x).map(|t| t.frame);
        // The mark of a place is kept as a trace too, never as a tombstone. It counts the steps of all sessions, not only of this one.
        let before = if self.is_mark(x) { self.steps_before() } else { 0 };
        let trace = || self.tombstones.trace(&x).map(|t| Frame(t.frame.0.saturating_sub(before)));
        !self.store.exists(x) && stone.or_else(trace).is_some_and(|f| f >= at)
    }

    /// Whether `x` is no object, but what says since when time stands still in some place here ([`crate::still`]).
    pub fn is_mark(&self, x: ObjectId) -> bool {
        self.tombstones.trace(&x).and_then(|t| t.cell).is_some_and(|c| crate::still::mark_of(&c) == x)
    }

    /// The frame that what is here of `c` is right as of ([`Self::right_up_to`]), unless somebody else has been there since. `None` for a place that isn't here.
    /// Where everything is here, one of which nothing is known by itself is as right as all the rest: else an older answer that comes late would take the place of something newer there.
    pub fn as_of(&self, c: &CellKey) -> Option<Frame> {
        match self.here().known(c).map(|k| k.state) {
            Some(CellState::Whole { .. } | CellState::Started { .. }) => Some(self.right_up_to(c)),
            None if self.holds_all().is_some() => Some(self.right_up_to(c)).filter(|f| *f > Frame(0)),
            _ => None,
        }
    }

    /// The same for what is here of `x`, or for its tombstone.
    pub fn row_as_of(&self, x: ObjectId) -> Option<Frame> {
        self.row_as_of_in(&self.places(), x)
    }

    /// The same for whoever asks for many: `places` are this world's, looked up once. Looking them up brings the table that all copies share back here from wherever the last one that asked had it,
    /// and that cost seconds with hundreds of deleted things and an answer from before ([`Self::judge_again`]).
    pub fn row_as_of_in(&self, places: &Places, x: ObjectId) -> Option<Frame> {
        let row = self.old.rows.get(&x).map(|r| r.at);
        match places.cell(x).or_else(|| self.went_from(x)) {
            Some(c) => {
                // Not as right as it counts, if somebody's "the same" didn't fit any more.
                let had = self.old.not_as_said.get(&c).map(|n| n.had);
                row.max(self.as_of(&c).min(had.unwrap_or(Some(Frame(u64::MAX)))))
            }
            // It is nowhere here, and nothing says any more where it was: it went before everything was right.
            None => row.or_else(|| Some(self.is_all_right_as_of()).filter(|f| *f > Frame(0))),
        }
    }

    /// Whether what `who` says of `x` as of `at` counts instead of what is here: the later one does; as of the same frame what is certain before a `guess`; and
    /// else a lot decides ([`pe_seams::tie::whose`]), so that it doesn't matter which one came first. `came`: the world with what they say.
    ///
    /// What isn't where it is here any more ([`Self::is_astray`]) is no more right than it was before that was known, however right that place is by now: whoever says where else it was later than
    /// that counts, also if somebody else says of a later frame that it was gone. Unless it is known here how that other place was later still.
    pub fn counts_instead(&self, x: ObjectId, who: &MemberKey, at: Frame, came: &World) -> bool {
        self.counts_instead_in(&self.places(), x, who, at, (came, &came.places()))
    }

    /// The same for whoever asks for many: `places` are this world's, and `came` has its own with it ([`Self::row_as_of_in`]).
    pub fn counts_instead_in(
        &self,
        places: &Places,
        x: ObjectId,
        who: &MemberKey,
        at: Frame,
        (came, came_places): (&World, &Places),
    ) -> bool {
        if self.is_astray(x) && self.old.astray.get(&x).is_some_and(|a| a.had < Some(at)) {
            let theirs = came_places.cell(x).or_else(|| came.went_from(x));
            if theirs.is_some_and(|c| places.cell(x) != Some(c) && self.right_up_to(&c) <= at) {
                return true;
            }
        }
        let had = self.row_as_of_in(places, x);
        if had != Some(at) {
            return had < Some(at);
        }
        // What was said of that frame already is no news, whoever says it again, and what became of it here since stays: a place that is wanted is asked for again until there is
        // something newer, of one after the other (@chunks-reviewer). That somebody else only guesses the same isn't either.
        if let Some(said) = self.old.rows.get(&x).filter(|s| s.at == at) {
            let now = Said::of(came, x, *who, at);
            if said.is == now.is && (said.guess == now.guess || now.guess && said.who != *who) {
                return false;
            }
            // Somebody corrects themselves: something late came to them from before that frame.
            if said.who == *who {
                return true;
            }
        }
        let had_guess = self.open.things.contains_key(&x);
        let guess = came.open.things.contains_key(&x);
        match (had_guess, guess) {
            (true, false) => true,
            (false, true) => false,
            // One that didn't come with an answer was right already.
            _ => {
                let theirs = |m: &MemberKey| pe_seams::tie::whose(at, Some(x), [*who, *m]) == Some(*who);
                self.old.rows.get(&x).is_some_and(|s| s.at == at && theirs(&s.who))
            }
        }
    }

    /// Whether `x` is another in `came`, right as of `at`, than here, where it is right as of the same frame, and neither [`Self::counts_instead`] nor anything else says which of the two counts: nobody told this
    /// machine of it, and neither is a guess where the other isn't. For the log.
    /// `places`: this world's.
    pub fn is_undecided(&self, places: &Places, x: ObjectId, at: Frame, came: &World) -> bool {
        let told = self.old.rows.get(&x).is_some_and(|s| s.at == at);
        let guess = |w: &World| w.open.things.contains_key(&x);
        !told
            && self.row_as_of_in(places, x) == Some(at)
            && guess(self) == guess(came)
            && !self.same_but_digest(came, x)
    }

    /// Whether `x`, which lies in `c` for whoever says so, isn't here only since that place is still on its way. What was there was taken out, and its row says nothing: whatever comes for
    /// that place counts, however old or new all the rest is (@chunks-reviewer).
    pub fn waits_for(&self, x: ObjectId, c: &CellKey) -> bool {
        !self.store.exists(x) && self.here().known(c).is_some_and(|k| k.state == CellState::Coming)
    }

    pub(crate) fn were_put_in(&mut self, ids: &[ObjectId]) {
        if ids.iter().any(|x| self.old.along.contains_key(x)) {
            let along = Arc::make_mut(&mut self.old.along);
            ids.iter().for_each(|x| _ = along.remove(x));
        }
        if self.holds_all().is_some() && !ids.is_empty() {
            let f = self.frame();
            Arc::make_mut(&mut self.old.put_in).extend(ids.iter().map(|x| (*x, f)));
        }
    }

    /// Whether `x` was put in at the start of `at` or later as somebody else has it, and that was another than here. If not, all that became of it since then was worked out here.
    pub fn was_put_in_since(&self, x: ObjectId, at: Frame) -> bool {
        self.old.put_in.get(&x).is_some_and(|f| *f >= at)
    }

    /// `ids` came with an answer of `who` as of `at`, as they are in `came`: their rows are as of then, and it is known again where they are.
    pub fn rows_are_as_of(&mut self, ids: impl IntoIterator<Item = ObjectId>, who: MemberKey, at: Frame, came: &World) {
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        if ids.iter().any(|x| self.old.astray.contains_key(x)) {
            let astray = Arc::make_mut(&mut self.old.astray);
            ids.iter().for_each(|x| _ = astray.remove(x));
        }
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.rows).extend(ids.into_iter().map(|x| (x, Said::of(came, x, who, at))));
        }
    }

    /// (Point 30) Somebody said as of `at` that these are at theirs as they are here, and as that goes in once more they aren't as they were when the two were compared: something is missing that had gone in
    /// here before. **For all that waits for a word they count as they did, so nobody waits for this.** But what lies in them is no more right than it was before that, so an answer as of the same frame counts
    /// instead, and whoever runs this world asks for them again ([`Self::not_as_said`]).
    pub fn arent_as_said(&mut self, cells: impl IntoIterator<Item = CellKey>, at: Frame) {
        for c in cells {
            let had = self.as_of(&c);
            let n = Arc::make_mut(&mut self.old.not_as_said).entry(c).or_insert(NotAsSaid { had, at });
            *n = NotAsSaid { had: n.had.min(had), at: n.at.max(at) };
        }
    }

    /// Those of `cells` for which `is_right` are right again, or are nobody's business any more.
    pub fn are_as_said(&mut self, is_right: impl Fn(&CellKey, &NotAsSaid) -> bool) {
        if self.old.not_as_said.iter().any(|(c, n)| is_right(c, n)) {
            Arc::make_mut(&mut self.old.not_as_said).retain(|c, n| !is_right(c, n));
        }
    }

    /// [`Self::arent_as_said`]: those that are to be asked for once more.
    pub fn not_as_said(&self) -> &BTreeMap<CellKey, NotAsSaid> {
        &self.old.not_as_said
    }

    /// Up to which frame `who` has said all that changed where they are.
    pub fn has_word_of(&self, who: &MemberKey) -> Option<Frame> {
        self.old.words.get(who).copied()
    }

    /// The same for each of the others.
    pub fn all_words(&self) -> Arc<BTreeMap<MemberKey, Frame>> {
        Arc::clone(&self.old.words)
    }

    /// Whose end is known here, and what of it counts: another one as soon as [`Self::note_the_gone`] notes something.
    pub fn all_gone(&self) -> Arc<Gones> {
        Arc::clone(&self.old.gone)
    }

    /// The step of `f` begins. Of whoever is gone, and whose end is known only now, that is noted: whoever has all that counts of their places tells of it with what they
    /// say as of a later frame. Gives those that are new, and those of whom something else counts by now ([`Ends::word_said_at`]).
    pub fn note_the_gone(&mut self, f: Frame) -> Vec<(MemberKey, Frame)> {
        if self.holds_all().is_none() {
            return Vec::new();
        }
        let ends = self.ends();
        let new = |(m, g): (MemberKey, Gap)| {
            let of = (m, g.begun);
            let said = ends.word_said_at(&m, g.begun)?;
            self.old.gone.get(&of).is_none_or(|(_, had)| *had != said).then_some((of, (f, said)))
        };
        let new: Vec<((MemberKey, Frame), (Frame, Frame))> = ends.iter().filter_map(new).collect();
        let named = new.iter().map(|(of, _)| *of).collect();
        if !new.is_empty() {
            Arc::make_mut(&mut self.old.gone).extend(new);
        }
        named
    }

    /// The same of everybody.
    pub fn words(&self) -> &BTreeMap<MemberKey, Frame> {
        &self.old.words
    }

    /// This world was given to its machine with everybody's words up to these frames in it. That makes no place right.
    pub fn begins_with_words(&mut self, words: BTreeMap<MemberKey, Frame>) {
        self.old.words = Arc::new(words);
    }

    /// All that changed where `who` was, up to `at`, is in. Once that is so of everybody but `me` who is anywhere, everything is right as of then
    /// ([`Self::all_right_as_of`]), and nobody says anything more of rows from up to then.
    pub fn word_is_in(&mut self, who: MemberKey, at: Frame, me: &MemberKey) {
        if self.has_word_of(&who) >= Some(at) {
            return;
        }
        Arc::make_mut(&mut self.old.words).insert(who, at);
        // They had all of what somebody left behind who is gone, and by that frame they knew that nobody has more. So it came along.
        let ends = self.ends();
        let had = |m: &MemberKey| self.has_word_of(m).unwrap_or_default();
        let has = |((m, begun), (f, _)): &(&(MemberKey, Frame), &(Frame, Frame))| {
            *f < at && ends.has_word(&who, m, (*begun, had(m)))
        };
        let of: Vec<(MemberKey, Frame)> = self.old.gone.iter().filter(has).map(|(of, _)| *of).collect();
        for (m, begun) in of {
            let all = ends.word(&m, begun).map_or(Frame(0), |w| w.all);
            if self.has_word_of(&m) < Some(all) {
                Arc::make_mut(&mut self.old.words).insert(m, all);
            }
        }
        let others: Vec<MemberKey> = self.presences().ranges().map(|(m, _)| *m).filter(|m| m != me).collect();
        if let Some(all) = others.iter().map(|m| self.has_word_of(m)).min().unwrap_or(Some(at)) {
            self.all_right_as_of(all);
        }
    }

    /// As of `at` these aren't where they are here, by whoever is there, and nobody has said yet where they are. Each with the frame as of which it was right here until this was heard
    /// ([`Self::row_as_of`]). Of what is gone already the first one stays: since then its place alone got any newer.
    pub fn are_astray(&mut self, ids: impl IntoIterator<Item = (ObjectId, Option<Frame>)>, at: Frame) {
        let was = |x: &ObjectId| self.old.astray.get(x);
        let ids = ids.into_iter().filter(|(x, _)| was(x).is_none_or(|a| a.gone < at));
        let ids: Vec<(ObjectId, Astray)> = ids
            .map(|(x, had)| (x, was(&x).map_or(Astray { gone: at, first: at, had }, |a| Astray { gone: at, ..*a })))
            .collect();
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.astray).extend(ids);
        }
    }

    /// `ids` are about to come as somebody's guess: how they were last for certain is kept, for whoever checks what others say. A guess is nothing to
    /// check by.
    pub fn keep_certain(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let is_new = |x: &ObjectId| !self.old.certain.contains_key(x) && !self.open.things.contains_key(x);
        let ids: Vec<ObjectId> = ids.into_iter().filter(is_new).collect();
        if !ids.is_empty() {
            let mut was = self.clone();
            (was.old.certain, was.old.edits) = (Arc::default(), Arc::default());
            let was = Arc::new(was);
            Arc::make_mut(&mut self.old.certain).extend(ids.into_iter().map(|x| (x, Arc::clone(&was))));
        }
    }

    /// `ids` are certain now.
    pub fn came_certain(&mut self, ids: &BTreeSet<ObjectId>) {
        if ids.iter().any(|x| self.old.certain.contains_key(x)) {
            Arc::make_mut(&mut self.old.certain).retain(|x, _| !ids.contains(x));
        }
    }

    /// A world that has `x` as it was last for certain here, which may be not at all: this one, unless it came as a guess since. `None` if it is a guess for another
    /// reason, and nothing was kept of it.
    pub fn last_certain(&self, x: ObjectId) -> Option<&World> {
        let kept = self.old.certain.get(&x).map(|w| &**w);
        kept.or_else(|| (!self.open.things.contains_key(&x)).then_some(self))
    }

    /// `ids` have come as they are as of `at`, in whatever way: it is known again where they are.
    pub fn are_found<'a>(&mut self, ids: impl IntoIterator<Item = &'a ObjectId>, at: Frame) {
        if self.old.astray.is_empty() {
            return;
        }
        let ids: Vec<ObjectId> =
            ids.into_iter().copied().filter(|x| self.old.astray.get(x).is_some_and(|a| a.gone <= at)).collect();
        if !ids.is_empty() {
            let astray = Arc::make_mut(&mut self.old.astray);
            ids.iter().for_each(|x| _ = astray.remove(x));
        }
    }

    /// Whether `x` isn't where it is here, and nobody has said yet where it is. What isn't here any more was deleted, and that is known.
    pub fn is_astray(&self, x: ObjectId) -> bool {
        self.old.astray.contains_key(&x) && self.store.unrecorded(|| self.store.exists(x))
    }

    /// What isn't where it is here ([`Self::is_astray`]), as was said first of a frame from `from` on and up to `to`, though everybody's word from after that is in: so nobody has it.
    pub fn nobody_has(&self, (from, to): (Frame, Frame)) -> Vec<ObjectId> {
        if self.old.astray.is_empty() {
            return Vec::new();
        }
        let is = |a: &Astray| (from..=to).contains(&a.first) && self.is_all_right_as_of() >= a.first;
        let all = self.old.astray.iter().filter(|(x, a)| is(a) && self.store.unrecorded(|| self.store.exists(**x)));
        all.map(|(x, _)| *x).collect()
    }

    /// The places in which something lies here that wasn't there any more by `upto` ([`Self::is_astray`]), as long as somebody may still say where it is. Whoever got such a
    /// place from here as it is now would have it back in there, and as certain (@chunks-reviewer).
    ///
    /// It ends in any case. Once everybody's word is in from the frame as of which it was gone, the place that it got to is in too. If it still wasn't found, whoever knew has gone
    /// without a word: then it lies where all have it. Whoever is gone gives none, and the others name what they have of theirs from the next word on.
    pub fn places_of_astray(&self, upto: Frame) -> BTreeSet<CellKey> {
        if self.old.astray.is_empty() {
            return BTreeSet::new();
        }
        let places = self.places();
        let of_the_gone = self.old.gone.values().map(|(known, _)| known.next()).max().unwrap_or_default();
        let is_sought = |at: Frame| at <= upto && self.is_all_right_as_of() < of_the_gone.max(at);
        self.old.astray.iter().filter(|(_, a)| is_sought(a.gone)).filter_map(|(x, _)| places.cell(*x)).collect()
    }
}
