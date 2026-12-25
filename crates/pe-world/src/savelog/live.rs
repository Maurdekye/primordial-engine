//! What a running home's next save holds: the objects that differ from the state last saved, with their numbers.
//!
//! **Where only a part of the domain is loaded** ([`crate::here`]), what isn't here isn't gone: the file keeps it as it was saved
//! last. Only the mark of a removal, or its trace, takes an object out of the file ([`World::find`]), and a link to an object that
//! isn't here stays. Marks end, most of them after 90 s, so each state is looked at for them ([`Tracker::look`]), whether it can be saved or not.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{ObjectId, Pos};
use pe_sim::{ComponentId, SimStore};

use super::by_place::Part;
use super::{Change, Entry, Note, Past, State, Stood, Unsure, Wide, at_number, entry_size, is_script, number_at};
use crate::components::{BlobRef, Name, Playback, ids};
use crate::content::{ContentError, blobs_of, is_real, object_rows, root_of, row_at_rest};
use crate::file::Manifest;
use crate::freed::{Freed, Whose};
use crate::here::Found;
use crate::links::{links, relink};
use crate::piles::{On, Pile, Since};
use crate::preset::ARRIVAL;
use crate::saved_scripts::{kept_of, modes_bytes, row_fits};
use crate::script::AssetId;
use crate::{World, WorldSnapshot};

mod far;

pub use far::{Far, FromFar, NotFar, Told};

/// How many objects each save reads again although nothing says they changed ([`Tracker::next`]).
const AGAIN: usize = 100;

/// What the file has of a running home, without its rows.
pub struct Tracker {
    /// The home's scenery, which is made anew at every opening.
    exclude: Vec<ObjectId>,
    numbers: HashMap<ObjectId, u64>,
    held: BTreeMap<u64, Held>,
    /// The blobs the file has.
    blobs: HashSet<[u8; 32]>,
    /// Those an object names that weren't here yet at the last save.
    missing: Missing,
    /// What others' places name that were written here without it ([`Tracker::far_saved`]), and the cells written so.
    missing_far: Missing,
    without: BTreeSet<CellKey>,
    /// How many bytes a base would take now, about: blobs that nothing uses any more count until the next opening.
    size: u64,
    next: u64,
    /// Which objects link to each object, whether the file has that one or not: one that comes or goes changes the entries
    /// of those that link to it, though nothing changed on them.
    linked: HashMap<ObjectId, BTreeSet<ObjectId>>,
    /// Of each script as saved, the hash and the components.
    scripts: BTreeMap<AssetId, ([u8; 32], Vec<ComponentId>)>,
    steps: u64,
    /// The file's piles, by the least number in each, and which one each number is in.
    piles: BTreeMap<u64, HeldPile>,
    pile_of: HashMap<u64, u64>,
    /// The state last saved. `None` until this session's first save, which compares every object.
    then: Option<Arc<WorldSnapshot>>,
    /// The number after the last one read again.
    again: u64,
    /// Where only a part of the domain is here: what was seen to be gone since the last save.
    proven: BTreeSet<ObjectId>,
    /// Of what came since the last save and may have more hanging on it than what is here: what the file is to have of it once it's
    /// deleted ([`Entry::only_place`]).
    came: HashMap<ObjectId, Entry>,
    /// Of what came since then: the things here for the place of others alone ([`crate::World::alone`]).
    came_alone: BTreeSet<ObjectId>,
    /// What the file has of [`crate::World::freed`].
    freed: Freed,
    /// (Of a file with tables of contents) What is to be said of the domain as a whole, but for what the world says, and what
    /// the file says of it.
    wide: Option<Wide>,
    wide_saved: Option<Wide>,
    /// What the file doesn't say yet of when time ran where.
    notes: Vec<Note>,
    /// What this session said wasn't sure, and what the file had said before: that stays until somebody settles it.
    unsure: Unsure,
    unsure_before: Unsure,
    /// Things that went from a place here to one that isn't, which the file doesn't say yet, since that place was a guess ([`Self::left_now`]).
    left: Left,
    /// There may be more in the file than [`Self::numbers`] has: the session began with a part of it ([`Self::keep_part`]), or stored what
    /// others did far away ([`Self::far_saved`]).
    more_in_file: bool,
}

/// Things that went from a cell, each with that cell and the first step at which it may have been without it.
type Left = BTreeMap<ObjectId, (CellKey, u64)>;

/// Blobs an object names that aren't here yet, and whether each is a file's manifest, which names more once it comes.
type Missing = BTreeMap<[u8; 32], (BlobRef, bool)>;

struct Held {
    id: ObjectId,
    size: u64,
    /// Of the entry as saved.
    digest: [u8; 16],
    /// What it links to, in the world.
    links: Vec<ObjectId>,
}

struct HeldPile {
    members: Vec<u64>,
    size: u64,
    digest: [u8; 16],
}

/// One save, ready to be written. [`Tracker::saved`] takes it back once it is on the disk; if it never is, the tracker
/// stays as it was and the next save holds all of it again.
pub struct Next {
    pub change: Change,
    /// The first number not used yet.
    pub next: u64,
    /// The objects that differed although nothing said they had changed, nor that something they link to came or went: a fault in
    /// the comparison, put right here.
    pub missed: BTreeSet<ObjectId>,
    /// Rows on the objects that changed of scripts whose first version is still being built, which no save keeps.
    pub skipped: usize,
    /// The parts of files that some object names and that aren't here yet. A later save adds them.
    missing: Missing,
    /// The same of far places ([`Tracker::far`]), which count for no save of what is here.
    missing_far: Missing,
    /// How many of them the file has: in a new base they would be gone.
    pub lost: usize,
    /// The objects in `change.put`, and what each links to.
    ids: Vec<(u64, ObjectId, Vec<ObjectId>)>,
    scripts: BTreeMap<AssetId, ([u8; 32], Vec<ComponentId>)>,
    /// What went where nothing is known of it, and isn't marked in `change` ([`Tracker::left_now`]).
    left: Left,
    /// The domain's steps now, if they aren't what the file says ([`crate::content::Content::steps`]).
    steps: Option<u64>,
    /// What the domain as a whole has, if all that is new in it is the session: it goes along with whatever else is saved.
    session: Option<Wide>,
    again: u64,
    snap: Arc<WorldSnapshot>,
    whole: bool,
}

impl Next {
    /// How many blobs, parts of files among them, aren't here yet and are saved once they are.
    pub fn missing(&self) -> usize {
        self.missing.len()
    }

    /// Those, each with whether it is a file's manifest, which names more once it comes.
    pub fn lacks(&self) -> impl Iterator<Item = (BlobRef, bool)> + '_ {
        self.missing.values().copied()
    }

    /// The objects it holds: their numbers and ids.
    pub fn objects(&self) -> impl Iterator<Item = (u64, ObjectId)> + '_ {
        self.ids.iter().map(|(n, x, _)| (*n, *x))
    }

    /// For the last save of a session: scripts count on from here, so with any the steps are saved though nothing else
    /// changed. Without, a visit in which nothing happened writes nothing.
    pub fn closing(&mut self) {
        if !self.scripts.is_empty() {
            self.with_steps();
        }
    }

    /// Whatever is saved says up to which step it is, and in which session that was.
    fn with_steps(&mut self) {
        self.change.steps = self.steps;
        if !self.change.is_empty() {
            self.change.wide = self.change.wide.take().or(self.session.take());
        }
    }
}

impl Tracker {
    /// The home that was just opened from `state`: `ids` are the objects the session made of its content, `numbers` the
    /// content's ([`State::content`]), one for one.
    pub fn open(state: &State, ids: &[ObjectId], numbers: &[u64], exclude: Vec<ObjectId>) -> Tracker {
        let mut t = Tracker {
            exclude,
            numbers: ids.iter().copied().zip(numbers.iter().copied()).collect(),
            held: BTreeMap::new(),
            blobs: state.blobs.keys().copied().collect(),
            missing: Missing::new(),
            missing_far: Missing::new(),
            without: BTreeSet::new(),
            size: state.blobs.values().map(|b| b.len() as u64 + 8).sum(),
            next: state.next,
            linked: HashMap::new(),
            scripts: state.scripts.iter().map(|(a, k)| (*a, saved_as(k))).collect(),
            steps: state.steps,
            piles: BTreeMap::new(),
            pile_of: HashMap::new(),
            then: None,
            again: 0,
            proven: BTreeSet::new(),
            came: HashMap::new(),
            came_alone: BTreeSet::new(),
            freed: state.freed.clone(),
            wide: None,
            wide_saved: state.wide.clone(),
            notes: Vec::new(),
            unsure: Unsure::default(),
            unsure_before: state.unsure.clone(),
            left: Left::new(),
            more_in_file: false,
        };
        let real: HashMap<u64, ObjectId> = numbers.iter().copied().zip(ids.iter().copied()).collect();
        let descs: HashMap<ComponentId, &pe_sim::ComponentDesc> =
            state.scripts.values().flat_map(|k| &k.script.components).map(|d| (d.id(), d)).collect();
        for (&id, n) in ids.iter().zip(numbers) {
            if let Some(e) = state.objects.get(n) {
                let desc = |c| crate::saved::saved_desc(c).or_else(|| descs.get(&c).copied());
                let to = e.rows.iter().filter_map(|(c, row)| Some(links(desc(*c)?, row).collect::<Vec<_>>())).flatten();
                let to = to.filter_map(|l| number_at(l).map_or(Some(l), |n| real.get(&n).copied())).collect();
                t.hold(*n, id, e, to);
            }
        }
        state.piles.values().for_each(|p| t.hold_pile(p));
        t.know(state.objects.values());
        t
    }

    /// These came from the file, for the case that one is deleted before it was saved again.
    fn know<'a>(&mut self, some: impl Iterator<Item = &'a Entry>) {
        self.came.extend(some.filter(|e| e.apart && is_real(e.id)).map(|e| (e.id, e.for_its_place())));
    }

    /// [`Tracker::learn`] of a place that was read from the file. `lost` is what of it didn't get into the world, since it had been
    /// called back or deleted after time stopped there ([`Part::lost`]): it goes from the file too, or it would be there
    /// again once time has run on in its cell.
    pub fn learn_part(&mut self, part: &Part, lost: impl IntoIterator<Item = ObjectId>) {
        self.learn(&part.state);
        self.came_alone.extend(part.alone.keys());
        self.proven.extend(lost);
    }

    /// Takes in what the file has of some objects that this session hasn't had here yet: a place that was read from it, or what
    /// [`Tracker::unknown`] named. From then on they are saved under the numbers they have. What is known already stays as it is.
    pub fn learn(&mut self, state: &State) {
        let descs: HashMap<ComponentId, &pe_sim::ComponentDesc> =
            state.scripts.values().flat_map(|k| &k.script.components).map(|d| (d.id(), d)).collect();
        let new: Vec<(u64, &Entry)> = (state.objects.iter())
            .filter(|(n, e)| is_real(e.id) && !self.numbers.contains_key(&e.id) && !self.held.contains_key(n))
            .map(|(n, e)| (*n, e))
            .collect();
        self.numbers.extend(new.iter().map(|(n, e)| (e.id, *n)));
        self.know(new.iter().map(|(_, e)| *e));
        for (n, e) in new {
            let desc = |c| crate::saved::saved_desc(c).or_else(|| descs.get(&c).copied());
            let to = e.rows.iter().filter_map(|(c, row)| Some(links(desc(*c)?, row).collect::<Vec<_>>())).flatten();
            let id = |l: ObjectId| match number_at(l) {
                Some(n) => state.objects.get(&n).map(|e| e.id).or_else(|| self.object(n)),
                None => Some(l),
            };
            let to: Vec<ObjectId> = to.filter_map(id).collect();
            self.hold(n, e.id, e, to);
            if let Some(since) = state.unsure.things.get(&n) {
                self.unsure_before.things.insert(n, *since);
            }
        }
        self.unsure_before.cells.extend(&state.unsure.cells);
        self.unsure_before.absent.extend(&state.unsure.absent);
        for (h, b) in &state.blobs {
            if self.blobs.insert(*h) {
                self.size += b.len() as u64 + 8;
            }
        }
        let new: Vec<&Pile> = state.piles.iter().filter(|(k, _)| !self.piles.contains_key(*k)).map(|p| p.1).collect();
        for p in new {
            // One of its things is in another by now.
            if !p.members.iter().any(|m| self.pile_of.contains_key(m)) {
                self.hold_pile(p);
            }
        }
    }

    /// The objects in `snap` that this tracker has no number for, though the file may have them: they came from another player.
    /// To be asked of the file and given to [`Tracker::learn`] before [`Tracker::next`], or they would be in it twice. Costs
    /// what changed since the last save. None where all of the domain is here.
    pub fn unknown(&self, snap: &WorldSnapshot) -> Vec<ObjectId> {
        let world = &snap.world;
        if world.here().is_all() {
            return Vec::new();
        }
        let look: Vec<ObjectId> = match &self.then {
            Some(then) => changed(snap, then).into_iter().collect(),
            // In a part: what is here is what is saved.
            None => snap.store.objects().collect(),
        };
        let out = not_content(&snap.store, &self.exclude);
        let counts = |x: &ObjectId| match world.find(*x) {
            Found::Here => !out.contains(&root_of(&snap.store, *x)),
            Found::Gone { .. } => true,
            Found::Never | Found::NotHere => false,
        };
        look.into_iter().filter(|x| !self.numbers.contains_key(x) && counts(x)).collect()
    }

    fn hold_pile(&mut self, p: &Pile) {
        let Some(key) = p.least() else { return };
        self.let_go_pile(key);
        let size = p.size() as u64;
        self.size += size;
        self.pile_of.extend(p.members.iter().map(|m| (*m, key)));
        self.piles.insert(key, HeldPile { members: p.members.clone(), size, digest: pile_digest(p) });
    }

    fn let_go_pile(&mut self, key: u64) {
        let Some(old) = self.piles.remove(&key) else { return };
        self.size -= old.size;
        for m in old.members {
            // It may be in another by now.
            if self.pile_of.get(&m) == Some(&key) {
                self.pile_of.remove(&m);
            }
        }
    }

    /// Which things the file has once `next` is in it, and the scenery: a pile is saved with these alone.
    pub fn keeps<'a>(&'a self, next: &'a Next) -> impl Fn(ObjectId) -> bool + 'a {
        let number = self.numbers_after(next);
        move |x| self.exclude.contains(&x) || number(x).is_some()
    }

    /// The number of each thing the file has once `next` is in it.
    fn numbers_after<'a>(&'a self, next: &'a Next) -> impl Fn(ObjectId) -> Option<u64> + 'a {
        let new: HashMap<ObjectId, u64> = next.ids.iter().map(|(n, x, _)| (*x, *n)).collect();
        move |x| {
            let old = || self.numbers.get(&x).copied().filter(|n| next.change.gone.binary_search(n).is_err());
            new.get(&x).copied().or_else(|| if next.whole { None } else { old() })
        }
    }

    /// The number the file has `x` under.
    pub fn number(&self, x: ObjectId) -> Option<u64> {
        self.numbers.get(&x).copied()
    }

    /// The object with this number.
    pub fn object(&self, n: u64) -> Option<ObjectId> {
        self.held.get(&n).map(|h| h.id)
    }

    /// The numbers of all objects the file has, in order.
    pub fn all(&self) -> impl Iterator<Item = u64> + '_ {
        self.held.keys().copied()
    }

    /// For a file with tables of contents, which also says what the domain as a whole has and until when time ran where. For a
    /// session that has all of the domain loaded, just opened from `state`, with its content's `ground`
    /// ([`Wide::ground`]).
    pub fn keep_wide(&mut self, state: &State, ground: [f64; 2]) {
        let sessions = state.wide.clone().unwrap_or_default().ended(state.steps).sessions;
        self.wide = Some(Wide { ground, sessions, ..Wide::default() });
        if !state.stood.is_empty() {
            self.notes = Stood::everywhere();
        }
    }

    /// These went from the file, since nothing in it names them ([`super::clear`]): what names one from now on is saved with it.
    pub fn forget(&mut self, blobs: &[[u8; 32]]) {
        for h in blobs {
            self.blobs.remove(h);
        }
    }

    /// Whether it does.
    pub fn keeps_wide(&self) -> bool {
        self.wide.is_some()
    }

    /// [`Tracker::keep_wide`] for a session that has only a part of the domain loaded: `wide` and `stood` are the file's, and
    /// `steps` the last step in it. Each cell that comes or goes is noted from then on ([`Tracker::note`]).
    pub fn keep_part(&mut self, wide: Wide, stood: &Stood, steps: u64) {
        self.more_in_file = true;
        self.notes = stood.ended(steps);
        // What the states of earlier sessions contain, everybody has by now.
        let (rest, wide) = (wide.rest.or(Some(steps)), wide.ended(steps));
        self.wide = Some(Wide { rest, pasts: Vec::new(), now: 0, ..wide });
    }

    /// The running world contains these returns by now.
    pub fn set_past(&mut self, past: &Past) {
        let now = self.past_number(past);
        if let Some(w) = &mut self.wide {
            w.now = now;
        }
    }

    /// The number of `past` in the file ([`super::Of::past`]).
    fn past_number(&mut self, past: &Past) -> u32 {
        let Some(w) = self.wide.as_mut().filter(|_| !past.is_empty()) else { return 0 };
        let k = w.pasts.iter().position(|p| p == past).unwrap_or_else(|| {
            w.pasts.push(past.clone());
            w.pasts.len() - 1
        });
        k as u32 + 1
    }

    /// Time runs in all of these as the session begins, whatever is said of single cells in them since.
    pub fn begins(&mut self, cells: impl IntoIterator<Item = Note>) {
        let said = std::mem::take(&mut self.notes);
        cells.into_iter().for_each(|n| self.note(n));
        self.notes.extend(said);
    }

    /// Says until when time ran in some cells, for the next save.
    pub fn note(&mut self, mut n: Note) {
        n.of.past = self.wide.as_ref().map_or(0, |w| w.now);
        self.notes.push(n);
    }

    /// Adds to `next` what is a guess in its state, and what isn't any more. Costs what is.
    fn add_unsure(&self, next: &mut Next) {
        if self.wide.is_none() {
            return;
        }
        let world = &next.snap.world;
        let step = |f: pe_core::Frame| world.steps_before().saturating_add(f.0);
        let number = self.numbers_after(next);
        let open = world.open();
        let mut things: BTreeMap<u64, Option<u64>> =
            open.things.iter().filter_map(|(x, f)| Some((number(*x)?, Some(step(*f))))).collect();
        let mut cells: BTreeMap<CellKey, Option<u64>> = open.cells.iter().map(|(c, f)| (*c, Some(step(*f)))).collect();
        if next.whole {
            for (n, s) in &self.unsure_before.things {
                if next.change.put.contains_key(n) {
                    things.entry(*n).or_insert(Some(*s));
                }
            }
            for (c, s) in &self.unsure_before.cells {
                cells.entry(*c).or_insert(Some(*s));
            }
        } else {
            // What isn't here is as it was.
            let here = |n: &u64| self.object(*n).is_some_and(|x| world.store().exists(x));
            let sure: Vec<u64> =
                self.unsure.things.keys().filter(|n| !things.contains_key(n) && here(n)).copied().collect();
            things.retain(|n, s| self.unsure.things.get(n) != s.as_ref());
            things.extend(sure.into_iter().map(|n| (n, None)));
            let has = |c: &&CellKey| world.here().has(c);
            let sure: Vec<CellKey> =
                self.unsure.cells.keys().filter(|c| !cells.contains_key(c)).filter(has).copied().collect();
            cells.retain(|c, s| self.unsure.cells.get(c) != s.as_ref());
            cells.extend(sure.into_iter().map(|c| (c, None)));
        }
        drop(number);
        // What wasn't where it lay is somewhere again.
        let here = |n: &&u64| self.object(**n).is_some_and(|x| world.store().exists(x));
        let found = self.unsure_before.absent.keys().filter(|n| !next.whole && here(n));
        next.change.absent = found.map(|n| (*n, None)).collect();
        // What went from a place here is on its way, once it is sure that the place is without it.
        let went = std::mem::take(&mut next.left);
        let (sure, open): (Left, Left) = went.into_iter().partition(|(_, (c, _))| !open.cells.contains_key(c));
        next.left = open;
        let marks = sure.iter().filter_map(|(x, (_, step))| Some((*self.numbers.get(x)?, Some(*step))));
        next.change.absent.extend(marks);
        (next.change.unsure, next.change.unsure_cells) = (things, cells);
    }

    /// What the file is to say of the domain as a whole at `snap`; `look` is all that changed since the last save.
    fn wide_now(&self, snap: &WorldSnapshot, look: &BTreeSet<ObjectId>, whole: bool) -> Option<Wide> {
        let mut now = self.wide.clone()?.of(&snap.world).lives_in(&snap.world);
        let had = self.wide_saved.as_ref().filter(|_| !whole && self.then.is_some());
        // Its name may have been given to another, or taken away.
        let store = &snap.store;
        let named = |x: &ObjectId| store.get::<Name>(*x).is_some_and(|n| n.text == BlobRef::of(ARRIVAL.as_bytes()));
        match had {
            Some(h) if !look.iter().any(|x| h.arrival == Some(*x) || named(x)) => now.arrival = h.arrival,
            _ => now.find_arrival(&snap.world),
        }
        Some(now)
    }

    /// Notes what is gone in `snap`, before its marks are, if only a part of the domain is here. For every state that is to be
    /// saved, before [`Tracker::next`], also if the saves before it failed.
    pub fn look(&mut self, snap: &WorldSnapshot) {
        let world = &snap.world;
        if world.here().is_all() {
            return;
        }
        let looked: Vec<ObjectId> = match &self.then {
            Some(then) => changed(snap, then).into_iter().collect(),
            None => self.numbers.keys().copied().collect(),
        };
        for x in looked {
            match world.find(x) {
                Found::Gone { .. } => _ = self.proven.insert(x),
                // It was brought back.
                Found::Here => _ = self.proven.remove(&x),
                Found::Never | Found::NotHere => {}
            }
        }
    }

    /// Whether `x`, which isn't in `world`, is elsewhere for all this machine knows, and not gone.
    fn away(&self, world: &World, x: ObjectId) -> bool {
        !world.here().is_all() && world.find(x) == Found::NotHere && !self.proven.contains(&x)
    }

    /// The things that went from a cell which is here to one that isn't: `away` are those that did since the last save, among other objects that
    /// aren't here. The file keeps each where it was, until a state of another cell has it. Without a word of it ([`Unsure::absent`]) nobody could
    /// put it there once this machine had let go of the first cell, or its session was over.
    fn left_now(&self, world: &World, away: &[ObjectId]) -> Left {
        let mut left = self.left.clone();
        if let Some(then) = self.then.as_ref().filter(|_| !away.is_empty()) {
            let places = then.world.places();
            let things = away.iter().filter(|x| places.thing(**x).is_some() && !then.world.is_alone(**x));
            let step = then.world.steps().saturating_add(1);
            left.extend(things.filter_map(|x| Some((*x, (places.cell(*x)?, step)))));
        }
        left.retain(|x, (c, _)| world.here().has(c) && self.away(world, *x));
        left
    }

    /// Whether `x`, which isn't in `world` any more, was here for the place of others alone. The file has all its parts, which aren't
    /// here, so it stays there, and goes with them when somebody comes to where it lies ([`crate::World::free_late`]).
    fn was_alone(&self, world: &World, x: ObjectId) -> bool {
        let then = self.then.as_ref().filter(|t| t.store.exists(x));
        then.map_or_else(
            || self.came_alone.contains(&x),
            |t| t.world.is_alone(x) && t.world.places().cell(x).is_some_and(|c| !world.here().has(&c)),
        )
    }

    /// What the file keeps of `x`, which was deleted, for something that isn't loaded and may hang on it. `None` if there can't be such.
    fn left_of(&self, world: &World, x: ObjectId) -> Option<Entry> {
        if world.here().is_all() || self.wide.is_none() {
            return None;
        }
        let Some(then) = self.then.as_ref().filter(|t| t.store.exists(x)) else {
            return self.came.get(&x).cloned();
        };
        if then.world.brings_all_below(x) {
            return None;
        }
        let node = then.store.node(x);
        let row = then.store.get_raw(ComponentId::TRANSFORM, x).map(|row| (ComponentId::TRANSFORM, row.to_vec()));
        Some(Entry {
            id: ObjectId::NONE,
            parent: node.parent.some().and_then(|p| self.numbers.get(&p)).copied(),
            place: node.place,
            made: 0,
            apart: false,
            only_place: true,
            rows: row.into_iter().collect(),
            modes: Vec::new(),
            maker: None,
        })
    }

    /// The rows of [`crate::World::freed`] that the file doesn't have, and those it has that went. Costs nothing as long as nothing was
    /// deleted so.
    fn freed_since(&self, world: &World, whole: bool) -> BTreeMap<ObjectId, Option<(u64, Whose)>> {
        let now = &world.freed;
        if self.wide.is_none() || !whole && now.is_same(&self.freed) {
            return BTreeMap::new();
        }
        let had = |x: &ObjectId| self.freed.get(x).filter(|_| !whole);
        let mut out: BTreeMap<_, _> =
            now.iter().filter(|(x, r)| had(x) != Some(*r)).map(|(x, r)| (x, Some(r))).collect();
        out.extend(self.freed.iter().filter(|(x, _)| !whole && !now.contains_key(x)).map(|(x, _)| (x, None)));
        out
    }

    /// Whether the file has all of these cells as `snap` has it, each with everything smaller in it if so said: then they may go
    /// from memory. Costs what changed since the last save.
    pub fn has_all_in(&self, snap: &WorldSnapshot, cells: &[(CellKey, bool)]) -> bool {
        let Some(then) = &self.then else { return false };
        let unsaved = snap.unsaved(then);
        let in_one = |x: &CellKey| cells.iter().any(|(c, within)| x == c || *within && Stood::lies_in(x, c));
        !unsaved.changed.iter().chain(&unsaved.crossed).any(in_one)
    }

    /// Whether `snap` has everything that the file has, but for what is gone: then it can be written anew from it, though only a part of the
    /// domain was said to be here. Never once the file has more than is known here. Goes over all there is.
    pub fn has_all(&self, snap: &WorldSnapshot) -> bool {
        !self.more_in_file
            && self
                .numbers
                .keys()
                .all(|x| self.proven.contains(x) || matches!(snap.world.find(*x), Found::Here | Found::Gone { .. }))
    }

    /// The last save was of all there is, for a file that needed it, and this is what of it is here and right.
    pub fn has_only(&mut self, snap: &Arc<WorldSnapshot>) {
        if self.then.is_some() {
            self.then = Some(snap.clone());
        }
    }

    /// Somebody else has a newer state of these cells than this machine: from here on what the last save had of them isn't here.
    pub fn take_out(&mut self, cells: &BTreeSet<CellKey>) -> Result<(), pe_seams::ImportError> {
        if let Some(then) = &mut self.then
            && cells.iter().any(|c| then.world.here().has(c))
        {
            *then = then.without(cells)?;
        }
        Ok(())
    }

    /// Whether the file has piles.
    pub fn has_piles(&self) -> bool {
        !self.piles.is_empty()
    }

    /// Adds to `next` what became of the piles, from the same state of the world as its things. Costs what `now` names, or
    /// all the piles there are if it is `all`; for a new base it has to be.
    pub fn add_piles(&self, next: &mut Next, now: Since) {
        let mut gone: BTreeSet<u64> = BTreeSet::new();
        let mut put = BTreeMap::new();
        {
            let number = self.numbers_after(next);
            if now.all {
                gone.extend(self.piles.keys());
            }
            let left = now.gone.iter().filter_map(|x| self.numbers.get(x));
            gone.extend(left.filter_map(|n| self.pile_of.get(n)));
            // A pile that isn't here is as it was saved, and goes and comes whole.
            let world = &next.snap.world;
            let elsewhere = |n: &u64| self.object(*n).is_some_and(|x| self.away(world, x));
            if !world.here().is_all() {
                gone.retain(|k| !self.piles.get(k).is_some_and(|p| p.members.iter().any(elsewhere)));
            }
            gone.extend(next.change.gone.iter().filter_map(|n| self.pile_of.get(n)));
            // The physics may have more than what is to be saved ([`WorldSnapshot::without`]).
            let part = !world.here().is_all();
            for r in now.rows.into_iter().filter(|r| !part || !r.members.iter().any(|x| self.away(world, *x))) {
                let on = r.on.iter().map(|x| match self.exclude.iter().position(|e| e == x) {
                    Some(k) => u8::try_from(k).ok().map(On::Scenery),
                    None => number(*x).map(On::Thing),
                });
                let (members, on) = (r.members.iter().map(|x| number(*x)).collect(), on.collect());
                // One with a thing the file doesn't have would count for nothing. Once the file has that thing too, the pile
                // is written when its physics next changes; till then it opens awake.
                let (Some(members), Some(on)) = (members, on) else { continue };
                let p = Pile { members, on, bytes: r.bytes };
                let Some(key) = p.least() else { continue };
                gone.extend(p.members.iter().filter_map(|m| self.pile_of.get(m)));
                put.insert(key, p);
            }
        }
        if next.whole {
            gone.clear();
        } else {
            // What the file has already stays.
            put.retain(|k, p| {
                gone.remove(k);
                self.piles.get(k).is_none_or(|h| h.digest != pile_digest(p))
            });
        }
        next.change.piles_gone = gone.into_iter().collect();
        next.change.piles = put.into_values().collect();
        if next.whole || !next.change.is_empty() {
            next.with_steps();
        }
    }

    fn hold(&mut self, n: u64, id: ObjectId, e: &Entry, links: Vec<ObjectId>) {
        let size = entry_size(e) as u64;
        self.size += size;
        if let Some(old) = self.held.remove(&n) {
            self.let_go(&old);
        }
        for to in &links {
            self.linked.entry(*to).or_default().insert(id);
        }
        self.held.insert(n, Held { id, size, digest: digest(e), links });
    }

    fn let_go(&mut self, old: &Held) {
        self.size -= old.size;
        for to in &old.links {
            if let Some(from) = self.linked.get_mut(to) {
                from.remove(&old.id);
                if from.is_empty() {
                    self.linked.remove(to);
                }
            }
        }
    }

    /// How many bytes a base would take now, about.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// What the next save holds, from `snap`. Costs what changed since the last one, but for this session's first, and
    /// for `whole`, which gives every object for a new base: refused where only a part of the domain is here
    /// ([`ContentError::Part`]).
    pub fn next(&self, snap: &Arc<WorldSnapshot>, whole: bool) -> Result<Next, ContentError> {
        let store = &snap.store;
        if whole && !snap.world.here().is_all() {
            return Err(ContentError::Part);
        }
        let out = not_content(store, &self.exclude);
        let is_content = |x: ObjectId| store.exists(x) && !out.contains(&root_of(store, x));
        let mut look: BTreeSet<ObjectId> = match &self.then {
            Some(then) if !whole => {
                let mut look = snap.content_changes(then);
                // A tree a player's hand came into or left: what is in it needn't have changed itself.
                for root in out.symmetric_difference(&not_content(&then.store, &self.exclude)) {
                    if store.exists(*root) {
                        look.extend(store.subtree(*root));
                    }
                }
                look
            }
            // In a part: what is here is what is saved.
            _ => store.objects().chain(self.numbers.keys().copied()).collect(),
        };
        look.extend(&self.proven);
        // The scripts, gone over whole only where one of them, its pins or its modes changed, or the source of one came.
        let world = &snap.world;
        let all = world.modules().len() + world.idle_scripts().len();
        let kept = match &self.then {
            Some(then) if !whole && all == self.scripts.len() && same_scripts(world, &then.world) => None,
            _ => Some(kept_of(world)),
        };
        let mut scripts = self.scripts.clone();
        let mut change = Change::default();
        if let Some(kept) = kept {
            scripts = kept.iter().map(|k| (k.script.asset, saved_as(k))).collect();
            change.scripts_gone =
                self.scripts.keys().filter(|a| !whole && !scripts.contains_key(*a)).copied().collect();
            let new = |a: &AssetId| whole || self.scripts.get(a) != scripts.get(a);
            change.scripts = kept.into_iter().filter(|k| new(&k.script.asset)).collect();
        }
        let theirs = |s: &BTreeMap<AssetId, ([u8; 32], Vec<ComponentId>)>| -> BTreeSet<ComponentId> {
            s.values().flat_map(|k| &k.1).copied().collect()
        };
        let (ours, before) = (theirs(&scripts), theirs(&self.scripts));
        // One that can be saved from now on has its rows already.
        for c in ours.difference(&before) {
            // In a part: what is here is what is saved.
            look.extend(store.rows(*c).map(|r| r.0));
        }
        // Some that nothing was said about, in turn, whatever the home's size.
        let mut checked = BTreeSet::new();
        let mut again = 0;
        for (n, h) in self.held.range(self.again..).take(AGAIN) {
            again = n + 1;
            if look.insert(h.id) {
                checked.insert(h.id);
            }
        }

        let wide = self.wide_now(snap, &look, whole);
        let mut wide = wide.filter(|w| whole || self.wide_saved.as_ref() != Some(w));
        // Which session it is alone is no reason to write anything: a visit in which nothing happened leaves the file as it is.
        let same = |w: &Wide, had: &Wide| {
            Wide { sessions: had.sessions.clone(), pasts: had.pasts.clone(), now: had.now, ..w.clone() } == *had
        };
        let alone = wide.as_ref().is_some_and(|w| !whole && self.wide_saved.as_ref().is_some_and(|had| same(w, had)));
        let session = wide.take_if(|_| alone);
        change.wide = wide;
        change.stood = self.notes.clone();
        change.freed = self.freed_since(world, whole);
        let mut next = Next {
            change,
            next: self.next,
            missed: BTreeSet::new(),
            skipped: 0,
            missing: if whole { Missing::new() } else { self.missing.clone() },
            // A base looks at all there is.
            missing_far: if whole { Missing::new() } else { self.missing_far.clone() },
            session,
            lost: 0,
            ids: Vec::new(),
            steps: (self.steps != world.steps()).then(|| world.steps()),
            scripts,
            left: Left::new(),
            again,
            snap: snap.clone(),
            whole,
        };
        let mut new: HashMap<ObjectId, u64> = HashMap::new();
        let mut gone = BTreeSet::new();
        let mut away: Vec<ObjectId> = Vec::new();
        let mut missed: BTreeSet<ObjectId> = BTreeSet::new();
        let mut blobs = BTreeSet::new();
        // What came since the last save, though the objects that name it are as they were.
        let here = self.missing.values().map(|m| (m, false));
        for ((r, file), far) in here.chain(self.missing_far.values().map(|m| (m, true))).filter(|_| !whole) {
            let Some(bytes) = snap.blobs.get(r) else { continue };
            let missing = if far { &mut next.missing_far } else { &mut next.missing };
            missing.remove(&r.hash);
            if self.blobs.contains(&r.hash) || !blobs.insert(r.hash) {
                continue;
            }
            let chunks = file.then(|| Manifest::decode(bytes.as_ref(), crate::file::MAX_FILE)).flatten();
            next.change.blobs.push(bytes.to_vec());
            for c in chunks.iter().flat_map(Manifest::chunks) {
                match snap.blobs.get(&c) {
                    _ if self.blobs.contains(&c.hash) || blobs.contains(&c.hash) => {}
                    Some(b) => {
                        blobs.insert(c.hash);
                        next.change.blobs.push(b.to_vec());
                    }
                    None => drop(missing.insert(c.hash, (c, false))),
                }
            }
        }
        let sources: Vec<BlobRef> = next.change.scripts.iter().map(|k| k.script.source).collect();
        for r in sources {
            if (whole || !self.blobs.contains(&r.hash)) && blobs.insert(r.hash) {
                let bytes = snap.blobs.get(&r).ok_or(ContentError::MissingBlob(r))?;
                next.change.blobs.push(bytes.to_vec());
            }
        }
        let linkers = |x: ObjectId| self.linked.get(&x).into_iter().flatten().copied();
        let mut queue: VecDeque<ObjectId> = look.iter().copied().collect();
        // With any real change, where the songs that play have got to.
        let mut playing: Option<BTreeSet<ObjectId>> = None;
        loop {
            let Some(x) = queue.pop_front() else {
                if whole || playing.is_some() || (next.change.put.is_empty() && gone.is_empty()) {
                    break;
                }
                // In a part: what is here is what is saved.
                let plays = store.iter::<Playback>().filter(|(_, p)| p.playing != 0).map(|(x, _)| x);
                let new: BTreeSet<ObjectId> = plays.filter(|x| self.numbers.contains_key(x)).collect();
                let put: BTreeSet<ObjectId> = next.ids.iter().map(|i| i.1).collect();
                queue.extend(new.difference(&put).filter(|x| is_content(**x)));
                playing = Some(new);
                continue;
            };
            if !is_content(x) {
                if !store.exists(x) && (self.away(world, x) || self.was_alone(world, x)) {
                    away.push(x);
                    continue;
                }
                // With everything under it that the file has: only the top one's place need have changed.
                let under = if store.exists(x) { store.subtree(x) } else { vec![x] };
                for y in under {
                    if let Some(&n) = self.numbers.get(&y).filter(|n| gone.insert(**n)) {
                        queue.extend(linkers(y));
                        let left = if store.exists(y) { None } else { self.left_of(world, y) };
                        next.change.put.extend(left.map(|e| (n, e)));
                    }
                }
                continue;
            }
            let fresh = !self.numbers.contains_key(&x) && !new.contains_key(&x);
            // It gets a number on the way, and is looked at itself, if it has none.
            let mut number = |y: ObjectId, queue: &mut VecDeque<ObjectId>, new: &mut HashMap<ObjectId, u64>| {
                self.numbers.get(&y).copied().unwrap_or_else(|| {
                    *new.entry(y).or_insert_with(|| {
                        queue.push_back(y);
                        queue.extend(linkers(y));
                        next.next += 1;
                        next.next - 1
                    })
                })
            };
            if fresh {
                number(x, &mut queue, &mut new);
                // It came into the home, and what is under it with it.
                for y in store.subtree(x) {
                    number(y, &mut queue, &mut new);
                }
                continue;
            }
            let node = store.node(x);
            let parent = node.parent.some().map(|p| number(p, &mut queue, &mut new));
            let n = number(x, &mut queue, &mut new);
            // What scripts hold on it is looked at here.
            let (mut rows, _) = object_rows(world, x, parent.is_none().then_some(Pos::ORIGIN))?;
            for d in store.registry().iter().filter(|d| is_script(d.id())) {
                match store.get_raw(d.id(), x).filter(|row| row_fits(d, row)) {
                    Some(row) if ours.contains(&d.id()) => rows.push((d.id(), row.to_vec())),
                    Some(_) => next.skipped += 1,
                    None => {}
                }
            }
            rows.sort_by_key(|r| r.0);
            let mut to = Vec::new();
            // It links to something that the file doesn't have and that isn't here: whether that is only elsewhere or gone is known
            // for a while or later on, and so what is saved of the link changes though nothing else does.
            let mut unknown = false;
            for (c, row) in &mut rows {
                let Some(d) = store.registry().get(*c) else { continue };
                let named: Vec<ObjectId> = links(d, row).collect();
                if named.is_empty() {
                    continue;
                }
                let mut at = HashMap::new();
                for y in named {
                    to.push(y);
                    unknown |= !store.exists(y) && !self.numbers.contains_key(&y);
                    if !store.exists(y) && self.away(world, y) {
                        let known = self.numbers.get(&y).map(|n| at_number(*n));
                        at.extend(known.or(Some(y).filter(|y| is_real(*y))).map(|to| (y, to)));
                    } else if is_content(y) {
                        if !self.numbers.contains_key(&y) && !new.contains_key(&y) {
                            for z in store.subtree(y) {
                                number(z, &mut queue, &mut new);
                            }
                        }
                        at.insert(y, at_number(number(y, &mut queue, &mut new)));
                    }
                }
                relink(d, row, |y| at.get(&y).copied().unwrap_or(ObjectId::NONE));
            }
            let modes = world.per_player().modes.of(x).map(|(k, m)| (k.component, k.field, m));
            let modes = modes.filter(|m| !is_script(m.0) || ours.contains(&m.0)).collect();
            let entry = Entry {
                id: x,
                parent,
                place: node.place,
                made: node.made,
                apart: node.apart != 0,
                only_place: false,
                rows,
                modes,
                maker: crate::guests::maker_of(store, x),
            };
            let same = self.held.get(&n).is_some_and(|h| h.digest == digest(&entry));
            if !same && !unknown && checked.contains(&x) && self.then.is_some() {
                missed.insert(x);
            }
            for (c, row) in &entry.rows {
                let Some(d) = store.registry().get(*c) else { continue };
                for (r, sim) in blobs_of(d, row, |r| snap.blobs.get(r)) {
                    if (!whole && self.blobs.contains(&r.hash)) || blobs.contains(&r.hash) {
                        continue;
                    }
                    match snap.blobs.get(&r) {
                        Some(bytes) => {
                            blobs.insert(r.hash);
                            next.change.blobs.push(bytes.to_vec());
                        }
                        None if sim => return Err(ContentError::MissingBlob(r)),
                        None => {
                            next.lost += usize::from(self.blobs.contains(&r.hash));
                            next.missing.insert(r.hash, (r, is_manifest(d, row, &r)));
                        }
                    }
                }
            }
            // One looked at twice is as it is found the second time.
            let put = next.change.put.contains_key(&n);
            if same && !whole && !put && !playing.as_ref().is_some_and(|p| p.contains(&x)) {
                continue;
            }
            if !put {
                next.ids.push((n, x, to));
            } else if let Some(i) = next.ids.iter_mut().find(|i| i.0 == n) {
                i.2 = to;
            }
            next.change.put.insert(n, entry);
        }
        // What links to something that came or went is saved again for that, and nobody missed it.
        let came_or_went = new.keys().copied().chain(gone.iter().filter_map(|n| self.object(*n)));
        came_or_went.flat_map(linkers).for_each(|x| _ = missed.remove(&x));
        next.missed = missed;
        if !whole {
            next.change.gone = gone.into_iter().collect();
            next.left = self.left_now(world, &away);
        }
        self.add_unsure(&mut next);
        if whole || !next.change.is_empty() {
            next.with_steps();
        }
        Ok(next)
    }

    /// `next` is on the disk, or there was nothing in it to write.
    pub fn saved(&mut self, next: Next) {
        if next.whole {
            // `missing` comes with `next`.
            (self.numbers, self.held, self.blobs, self.size, self.linked) = Default::default();
            (self.piles, self.pile_of) = Default::default();
        }
        for n in &next.change.gone {
            if let Some(h) = self.held.remove(n) {
                self.numbers.remove(&h.id);
                self.let_go(&h);
            }
        }
        for (n, id, links) in next.ids {
            self.numbers.insert(id, n);
            self.hold(n, id, &next.change.put[&n], links);
        }
        next.change.piles_gone.iter().for_each(|k| self.let_go_pile(*k));
        next.change.piles.iter().for_each(|p| self.hold_pile(p));
        self.scripts = next.scripts;
        self.steps = next.change.steps.unwrap_or(self.steps);
        for b in &next.change.blobs {
            self.blobs.insert(BlobRef::of(b).hash);
            self.size += b.len() as u64 + 8;
        }
        self.next = next.next;
        self.missing = next.missing;
        self.missing_far = next.missing_far;
        self.again = next.again;
        self.freed = next.snap.world.freed.clone();
        let store = &next.snap.store;
        let kept = |x: &ObjectId| !store.exists(*x) && self.numbers.contains_key(x);
        self.came.retain(|x, _| kept(x));
        self.came_alone.retain(kept);
        self.then = Some(next.snap);
        // All of them were in it: what is gone changed since the state before.
        self.proven.clear();
        if let (Some(w), Some(saved)) = (&mut self.wide, &next.change.wide) {
            w.sessions.clone_from(&saved.sessions);
        }
        self.wide_saved = next.change.wide.or(self.wide_saved.take());
        self.notes.drain(..next.change.stood.len());
        for g in &next.change.gone {
            self.unsure.things.remove(g);
            self.unsure_before.things.remove(g);
            self.unsure_before.absent.remove(g);
        }
        if next.whole {
            // The base said both again.
            self.unsure = Unsure::default();
        }
        for (n, since) in &next.change.absent {
            match since {
                Some(s) => _ = self.unsure_before.absent.insert(*n, *s),
                None => _ = self.unsure_before.absent.remove(n),
            }
        }
        self.left = next.left;
        self.unsure.apply(next.change.unsure, next.change.unsure_cells, BTreeMap::new());
    }
}

/// What may differ between the two, what went among it. A thing that came since `then` from another player or from the file and
/// was deleted again is in neither of them: only its mark says that it was here.
fn changed(snap: &WorldSnapshot, then: &WorldSnapshot) -> BTreeSet<ObjectId> {
    let mut out = snap.content_changes(then);
    snap.world.tombstones.differ(&then.world.tombstones, |x| _ = out.insert(x));
    out
}

/// The roots that are no content: the scenery, and those that hold a player's body or hand or the domain's settings
/// ([`crate::World::content_roots`]'s rule), found from those few objects.
fn not_content(store: &SimStore, exclude: &[ObjectId]) -> BTreeSet<ObjectId> {
    // In a part: of what is here.
    let few = [ids::HAND, ids::PLAYER].iter().chain(&ids::SETTINGS).flat_map(|&c| store.rows(c));
    few.map(|(x, _)| root_of(store, x)).chain(exclude.iter().copied()).collect()
}

/// Whether the row names `r` as a file, whose manifest it is, and not as a part of one.
fn is_manifest(d: &pe_sim::ComponentDesc, row: &[u8], r: &BlobRef) -> bool {
    crate::inline::named(d, row).iter().any(|b| b.file && b.r.hash == r.hash)
}

/// How the tracker knows a script that was saved.
fn saved_as(k: &crate::saved_scripts::Kept) -> ([u8; 32], Vec<ComponentId>) {
    (BlobRef::of(&k.encode(true)).hash, k.script.components.iter().map(|d| d.id()).collect())
}

/// Whether both have the same scripts, running or not, with the same pins and modes.
fn same_scripts(a: &crate::World, b: &crate::World) -> bool {
    Arc::ptr_eq(&a.modules, &b.modules)
        && Arc::ptr_eq(&a.idle, &b.idle)
        && Arc::ptr_eq(&a.cycle_pins, &b.cycle_pins)
        && (Arc::ptr_eq(&a.per_player, &b.per_player) || a.per_player.modes.same_wide(&b.per_player.modes))
}

/// Whether some object of the home has data of a script whose first version is still being built, which no save keeps until
/// it runs. Looks at objects with such scripts only, until it finds one.
pub fn unsaved_scripts(snap: &WorldSnapshot, exclude: &[ObjectId]) -> bool {
    let store = &snap.store;
    let world = &snap.world;
    let saved: BTreeSet<ComponentId> = (world.modules().values().map(|m| (m.source, &m.components)))
        .chain(world.idle_scripts().values().map(|i| (i.source, &i.components)))
        .filter(|(source, _)| snap.blobs.get(source).is_some())
        .flat_map(|(_, c)| c.iter().copied())
        .collect();
    let mut left = store.registry().iter().filter(|d| is_script(d.id()) && !saved.contains(&d.id())).peekable();
    if left.peek().is_none() {
        return false;
    }
    let out = not_content(store, exclude);
    // In a part: what is here is what is saved.
    left.flat_map(|d| store.rows(d.id())).any(|(x, _)| !out.contains(&root_of(store, x)))
}

fn pile_digest(p: &Pile) -> [u8; 16] {
    let mut w = Vec::with_capacity(p.size());
    p.encode_into(&mut w);
    let h = BlobRef::of(&w).hash;
    std::array::from_fn(|i| h[i])
}

fn digest(e: &Entry) -> [u8; 16] {
    let mut w = Vec::with_capacity(entry_size(e));
    w.extend_from_slice(&e.id.to_u128().to_le_bytes());
    w.extend_from_slice(&e.parent.unwrap_or(u64::MAX).to_le_bytes());
    w.extend_from_slice(&e.place.to_u128().to_le_bytes());
    w.extend_from_slice(&e.made.to_le_bytes());
    w.push(u8::from(e.apart));
    for (c, b) in &e.rows {
        let b = row_at_rest(*c, b);
        w.extend_from_slice(&c.0.to_le_bytes());
        w.extend_from_slice(&(b.len() as u64).to_le_bytes());
        w.extend_from_slice(&b);
    }
    w.extend_from_slice(&modes_bytes(&e.modes));
    w.extend_from_slice(&crate::guests::Maker::bytes(e.maker.as_ref()));
    let h = BlobRef::of(&w).hash;
    std::array::from_fn(|i| h[i])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::Content;
    use crate::piles::Rows;
    use crate::preset::{Preset, Session, m1_session_with};
    use crate::savelog::{At, encode, header, read};
    use crate::test_util::{big_home, shelves};
    use crate::{BlobStore, World};
    use pe_core::{Frame, LineId, MemberKey};
    use pe_sim::Transform;

    /// A home with a player in it, and its file.
    struct Home {
        w: World,
        t: Tracker,
        bytes: Vec<u8>,
        at: At,
        /// How many objects [`Home::put`] moved.
        moved: usize,
    }

    fn open(content: &Content) -> Home {
        let session = Session {
            seed: 5,
            origin: Pos::ORIGIN,
            preset: Preset::Home,
            line: LineId(pe_core::Hash([4; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            gravity: [0.0, -9.81, 0.0],
            agree: vec![],
            members: vec![(MemberKey([7; 32]), crate::perm::ADMIN | crate::perm::EDITOR)],
        };
        let w = m1_session_with(&session, BlobStore::default(), Some(content)).unwrap();
        let exclude = crate::preset::home::scenery_ids().to_vec();
        let t = Tracker::open(&State::default(), &[], &[], exclude);
        let mut h = Home { w, t, bytes: header(), at: At::of([3; 16]), moved: 0 };
        h.write(true);
        h
    }

    impl Home {
        fn write(&mut self, whole: bool) -> (usize, usize) {
            let next = self.t.next(&self.w.snapshot(Frame(0)), whole).unwrap();
            let b = encode(&mut self.at, &next.change, next.next, 0, whole);
            self.bytes.extend_from_slice(&b);
            let missed = next.missed.len();
            self.t.saved(next);
            (b.len(), missed)
        }

        /// The file against the whole home, collected as it always was.
        fn check(&self, what: &str) {
            let roots = self.w.content_roots(&self.t.exclude);
            let whole = Content::from_world(&self.w, &roots, Pos::ORIGIN, None).unwrap();
            let saved = read(&self.bytes).unwrap();
            let c = saved.state.content().0;
            assert_eq!(c.blobs, whole.blobs, "{what}");
            assert_eq!(tops(&c), tops(&whole), "{what}");
            let ids: BTreeSet<ObjectId> = c.ids.iter().copied().collect();
            assert_eq!(ids, roots.iter().flat_map(|&r| self.w.store.subtree(r)).collect(), "{what}");
            // And the count of what is held is the file's.
            assert_eq!(self.t.held.len(), saved.state.objects.len(), "{what}");
        }

        fn tops(&self) -> Vec<ObjectId> {
            self.w.content_roots(&self.t.exclude)
        }

        fn nudge(&mut self, x: ObjectId, by: f32) {
            self.w.store.get_mut::<Transform>(x).unwrap().scale[0] += by;
        }

        /// Puts `x` under `to`, or at the top, where it stands. A move the world refuses changes nothing.
        fn put(&mut self, x: ObjectId, to: Option<ObjectId>, index: Option<usize>) {
            let place = to.zip(index).map(|(p, k)| self.w.store.place_at(p, x, k).0);
            self.moved += usize::from(self.w.store.set_parent_keep_world(x, to, place).is_ok());
        }
    }

    type Top = Vec<(Option<u32>, Vec<(pe_sim::ComponentId, Vec<u8>)>)>;

    /// Each top-level object with what is under it, sorted: their order means nothing.
    fn tops(c: &Content) -> Vec<Top> {
        let mut v: Vec<Top> = Vec::new();
        let mut at = 0;
        for (i, it) in c.items.iter().enumerate() {
            if it.parent.is_none() {
                at = i as u32;
                v.push(Vec::new());
            }
            v.last_mut().unwrap().push((it.parent.map(|p| p - at), it.rows.clone()));
        }
        v.sort();
        v
    }

    /// What is put into an opened home goes behind what was there, though its session counts from 0 again, and a save after
    /// it holds only that one: the others stand where they stood.
    #[test]
    fn a_child_made_after_opening_is_the_last_one() {
        use crate::edit::{Op, Target};
        let add = |w: &mut World, frame: u64, under: ObjectId| {
            w.set_frame(Frame(frame));
            // A hash, far above any number.
            let id = ObjectId::from_u128((1 << 100) + w.store.children(under).count() as u128);
            let mut tx = crate::content::empty();
            tx.ops = vec![Op::Create { new: 0, parent: Target::Existing(under), index: None, rows: vec![] }];
            let chain = pe_core::ChainId(pe_core::Hash([frame as u8; 32]));
            let draft = crate::apply::Draft { author: MemberKey([7; 32]), line: w.line(), chain, seq: 1 };
            w.apply_unsent(Frame(frame), &draft, &tx, &[id]).unwrap();
            assert_eq!(w.store.children(under).last(), Some(id), "at {frame}");
            id
        };
        let mut h = open(&shelves());
        let shelf = h.tops().into_iter().find(|&t| h.w.store.children(t).count() > 1).unwrap();
        for frame in [40_000, 50_000] {
            add(&mut h.w, frame, shelf);
        }
        h.write(false);
        for frame in [3, 4] {
            let saved = read(&h.bytes).unwrap();
            let mut again = open(&saved.state.content().0);
            let numbers = saved.state.content().1;
            let ids: Vec<ObjectId> = saved.state.content().0.ids.clone();
            assert!(again.w.store.children(shelf).eq(h.w.store.children(shelf)), "opened as it was");
            add(&mut again.w, frame, shelf);
            // What the tracker of the opened home finds changed.
            let mut t = Tracker::open(&saved.state, &ids, &numbers, crate::preset::home::scenery_ids().to_vec());
            let next = t.next(&again.w.snapshot(Frame(frame)), false).unwrap();
            assert_eq!(next.change.put.len(), 1, "only the new one");
            t.saved(next);
            again.write(false);
            h = again;
        }
    }

    /// A group below which something came by itself keeps the mark of it in the file, also once that is gone, and opening it again
    /// changes nothing. Red with the mark left out of the entry: then whoever opens only a part of the home could delete a group of
    /// which they have next to nothing.
    #[test]
    fn a_group_that_may_have_more_is_saved_as_one() {
        let mut h = open(&shelves());
        let bare = |h: &Home, x: ObjectId| h.w.store.children(x).next().is_none() && h.w.store.node(x).apart == 0;
        let group = h.w.store.objects().find(|&x| bare(&h, x)).expect("one with nothing below it");
        h.w.store.set_apart(group, true);
        h.write(false);
        let saved = read(&h.bytes).unwrap().state;
        assert_eq!(saved.objects.values().find(|e| e.id == group).map(|e| e.apart), Some(true));
        let (c, numbers) = saved.content();
        let again = open(&c);
        assert_eq!(again.w.store.node(group).apart, 1);
        let mut t = Tracker::open(&saved, &c.ids, &numbers, crate::preset::home::scenery_ids().to_vec());
        let next = t.next(&again.w.snapshot(Frame(1)), false).unwrap();
        assert!(next.change.put.is_empty(), "{:?}", next.change.put.keys());
        t.saved(next);
    }

    /// (The plan's "nothing is missed") After each of many edits at random, the file holds what collecting the whole home
    /// gives, and nothing was found by the check that the comparison should have named. Red with the trees a hand came
    /// into left out, and with an object's place left out.
    #[test]
    fn the_file_follows_every_change() {
        let mut h = open(&shelves());
        h.check("opened");
        let hand = h.w.store.rows(ids::HAND).next().unwrap().0;
        let mut x = 88172645463325252u64;
        let mut rnd = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n.max(1) as u64) as usize
        };
        let mut made = 0u128;
        for step in 0..600 {
            for _ in 0..1 + rnd(3) {
                let tops = h.tops();
                let all: Vec<ObjectId> = tops.iter().flat_map(|&t| h.w.store.subtree(t)).collect();
                if all.len() < 6 {
                    // Made new, under one that is there or at the top.
                    for _ in 0..4 {
                        made += 1;
                        let id = ObjectId::from_u128((0xabc << 100) + made);
                        h.w.store.create(id).unwrap();
                        h.w.store.insert(id, Transform::IDENTITY).unwrap();
                        let under = all.get(rnd(all.len() + 1)).copied();
                        h.w.store.set_parent(id, under, None).unwrap();
                    }
                    continue;
                }
                let one = all[rnd(all.len())];
                match rnd(8) {
                    0..=2 => h.nudge(one, 0.25),
                    3 => drop(h.w.store.destroy(one)),
                    4 => {
                        let to = all[rnd(all.len())];
                        if !h.w.store.is_ancestor_or_self(one, to) {
                            h.put(one, Some(to), Some(0));
                        }
                    }
                    5 => h.put(one, None, None),
                    6 => h.put(one, Some(hand), None),
                    _ => {
                        // Out of the hand again, or the hand's whole tree into an object and back.
                        let held: Vec<ObjectId> = h.w.store.children(hand).collect();
                        match held.last().filter(|&&y| h.w.store.get_raw(ids::PLAYER, y).is_none()) {
                            Some(&y) if rnd(2) == 0 => h.put(y, Some(one), None),
                            _ => {
                                let root = root_of(&h.w.store, hand);
                                let into = if h.w.store.parent(hand).is_some() { None } else { Some(one) };
                                if root == hand || into.is_none() {
                                    h.put(hand, into, None);
                                }
                            }
                        }
                    }
                }
            }
            let (_, missed) = h.write(false);
            assert_eq!(missed, 0, "step {step}");
            h.check(&format!("step {step}"));
            if step % 150 == 149 {
                (h.bytes, h.at) = (header(), At::of([step as u8; 16]));
                h.write(true);
                h.check(&format!("a new base at {step}"));
            }
        }
        assert!(h.moved > 300, "only {} moves from one parent to another", h.moved);
    }

    /// Isolation Invariance: one changed object writes the same in a home of 6,000 as in one of 200, and finding it looks
    /// at about as many blocks of the tables; an idle home writes nothing.
    #[test]
    fn a_running_home_writes_what_changed() {
        let sizes = [200, 6000].map(|n| {
            let mut h = open(&big_home(n, 0, 0));
            assert_eq!(h.write(false), (0, 0));
            h.w.set_frame(Frame(1_000));
            let mut last = h.t.next(&h.w.snapshot(Frame(1_000)), false).unwrap();
            last.closing();
            assert!(last.change.is_empty(), "nor does its last save");
            let one = h.tops()[7];
            h.nudge(one, 0.5);
            let snap = h.w.snapshot(Frame(0));
            let from = pe_core::idmap::visits();
            assert!(snap.content_changes(h.t.then.as_ref().unwrap()).contains(&one));
            (h.write(false).0, pe_core::idmap::visits() - from)
        });
        assert_eq!(sizes[0].0, sizes[1].0);
        assert!((100..1000).contains(&sizes[0].0), "{}", sizes[0].0);
        let (small, large) = (sizes[0].1, sizes[1].1);
        assert!(small > 0 && large <= 3 * small, "{small} blocks in a home of 200, {large} in one of 6,000");
    }

    /// A save that failed is owed: the next one holds it.
    #[test]
    fn what_a_failed_save_held_is_in_the_next() {
        let mut h = open(&shelves());
        let one = h.tops()[1];
        h.nudge(one, 0.5);
        let failed = h.t.next(&h.w.snapshot(Frame(1)), false).unwrap();
        assert_eq!(failed.change.put.len(), 1);
        drop(failed);
        h.write(false);
        h.check("after it");
    }

    /// A change the comparison doesn't see, here one hidden by handing it the changed state as the saved one, is found by
    /// reading objects again in turn, counted, and saved.
    #[test]
    fn a_change_nothing_named_is_found_in_turn() {
        let mut h = open(&big_home(250, 0, 0));
        h.write(false);
        let one = h.tops()[240];
        h.nudge(one, 0.5);
        h.t.then = Some(h.w.snapshot(Frame(1)));
        let found: Vec<usize> = (0..6).map(|_| h.write(false).1).collect();
        assert_eq!(found.iter().sum::<usize>(), 1, "{found:?}");
        h.check("found");
    }

    /// An object that came into the file without an id has the one the session gave it from the first save on, and only that
    /// save writes for it.
    #[test]
    fn the_first_save_writes_down_new_ids() {
        // As a world has them: in the shelves as written, more than the ids would differ.
        let mut content = read(&open(&shelves()).bytes).unwrap().state.content().0;
        content.ids.clear();
        let mut state = State::default();
        let super::super::Changed { change, next, numbers } = state.change_to(&content);
        state.apply(change, next);
        assert_eq!(state.content().0, content);
        let mut h = open(&content);
        let ids = crate::preset::home::content_ids(LineId(pe_core::Hash([4; 32])), 5, &content);
        h.t = Tracker::open(&state, &ids, &numbers, h.t.exclude.clone());
        let first = h.t.next(&h.w.snapshot(Frame(0)), false).unwrap();
        assert_eq!(first.change.put.len(), content.items.len());
        state.apply(first.change.clone(), first.next);
        h.t.saved(first);
        assert_eq!(state.content().0.ids, ids);
        assert!(h.t.next(&h.w.snapshot(Frame(1)), false).unwrap().change.is_empty());
    }

    /// A save writes the piles that changed and no others, whoever says they changed; one that lost a thing goes, and what
    /// is read back is what the domain has.
    #[test]
    fn a_save_writes_the_piles_that_changed() {
        let mut h = open(&shelves());
        let tops = h.tops();
        let [a, b, c] = [tops[0], tops[1], tops[2]];
        let floor = h.t.exclude[0];
        let pile = |members: &[ObjectId], on, n| Rows { members: members.to_vec(), on: vec![on], bytes: vec![n; 40] };
        let mut frame = 0;
        let mut save = |h: &mut Home, now: Since, whole: bool| {
            frame += 1;
            let mut next = h.t.next(&h.w.snapshot(Frame(frame)), whole).unwrap();
            h.t.add_piles(&mut next, now);
            let wrote = (next.change.piles.len(), next.change.piles_gone.len());
            if whole {
                (h.bytes, h.at) = (header(), At::of([9; 16]));
            }
            let piece = encode(&mut h.at, &next.change, next.next, 0, whole);
            h.bytes.extend(piece);
            h.t.saved(next);
            let state = read(&h.bytes).unwrap().state;
            // The tracker knows the file's piles, as one of a home opened from the file does.
            let known = |t: &Tracker| t.piles.iter().map(|(k, p)| (*k, p.digest)).collect::<Vec<_>>();
            let (content, numbers) = state.content();
            let again = Tracker::open(&state, &content.ids, &numbers, h.t.exclude.clone());
            assert_eq!((known(&again), &again.pile_of), (known(&h.t), &h.t.pile_of));
            (wrote, content.piles.len())
        };
        let two = vec![pile(&[a, b], floor, 1), pile(&[c], a, 2)];
        let all = |rows: &[Rows]| Since { all: true, rows: rows.to_vec(), ..Since::default() };
        assert_eq!(save(&mut h, all(&two), false), ((2, 0), 2));
        assert_eq!(save(&mut h, all(&two), false), ((0, 0), 2), "all of them again");
        assert_eq!(save(&mut h, Since::default(), false), ((0, 0), 2));
        let one = pile(&[a, b, c], floor, 3);
        let joined = Since { gone: vec![a, b, c], rows: vec![one], all: false };
        assert_eq!(save(&mut h, joined, false), ((1, 1), 1), "both in one");
        let apart = Since { gone: vec![a, b, c], rows: two.clone(), all: false };
        assert_eq!(save(&mut h, apart, false), ((2, 0), 2));
        assert_eq!(save(&mut h, all(&two), true), ((2, 0), 2), "a new base");
        let ghost = Since { rows: vec![pile(&[ObjectId::from_u128(77)], floor, 4)], ..Since::default() };
        assert_eq!(save(&mut h, ghost, false), ((0, 0), 2), "a thing that isn't in the file");
        // What both were touching goes, and nothing says a word about piles: one had it in it, the other stood on it.
        h.w.store.destroy(a).unwrap();
        assert_eq!(save(&mut h, Since::default(), false), ((0, 1), 0));
        assert_eq!(save(&mut h, all(&[pile(&[c], floor, 5)]), false), ((1, 0), 1));
    }

    /// A home read back from its file goes on with its numbers.
    #[test]
    fn an_opened_home_goes_on_in_the_same_file() {
        let h = open(&shelves());
        let r = read(&h.bytes).unwrap();
        let (content, numbers) = r.state.content();
        let mut again = open(&content);
        let ids = crate::preset::home::content_ids(LineId(pe_core::Hash([4; 32])), 5, &content);
        again.t = Tracker::open(&r.state, &ids, &numbers, again.t.exclude.clone());
        (again.bytes, again.at) = (h.bytes.clone(), r.at);
        assert_eq!(again.write(false), (0, 0), "the same home");
        let one = again.tops()[0];
        again.nudge(one, 0.5);
        again.write(false);
        again.check("one moved");
        assert_eq!(read(&again.bytes).unwrap().state.next, r.state.next, "no object got a new number");
    }
}
