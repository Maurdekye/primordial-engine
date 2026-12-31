//! A part of a world as a world of its own (world-model.md 3.5a): what comes and goes together, taking it out of a running
//! world and putting it in. Whoever steps a part steps it as any world; what isn't in it is told apart by its map
//! ([`crate::here`]).
//!
//! **What belongs together** is more than a thing (3.5): what moves freely below something that can move is kept relative to
//! it, so the two come and go as one, a *unit* ([`crate::together`]). With it come the objects above it, each alone: they give
//! it its place, its protection and its path. What moves freely below something fixed or a mere group is a unit by itself, or
//! a whole town would come with one box.
//!
//! **A thing that is here alone:** what comes only because it is above something else has none of its other parts with it, such
//! as a house's topmost object with a box from its shelf. So nobody could tell here how large the house is. The level of its real
//! cell comes along ([`World::alone`]), as whoever had all of it knew.
//!
//! **What lies in no cell** is in every part: the settings, the templates, the scripts, the members.
//!
//! It costs what is taken, whatever the world holds.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, ObjectId};
use pe_seams::ImportError;
use pe_sim::{FieldDesc, FieldKind, SimStore, Transform};

use crate::components::RigidBody;
use crate::places::Places;
use crate::switch::get_own;
use crate::together;
use crate::tree::table;
use crate::world::World;

/// How things go in ([`World::put_in`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Goes {
    /// Their data goes on under the scripts' versions that run here ([`World::follow_versions`]). What the other world doesn't have of them doesn't exist.
    In,
    /// The same to the byte.
    AsItIs,
    /// The same as [`Goes::In`], back into the news from the world of an edit that was judged again. The news have only what is news: that others of a thing's parts are in the edit's world and
    /// not in there doesn't mean that they are missing.
    Back,
    /// They are taken out: they are only not here any more.
    Out,
}

impl World {
    /// The topmost object of the unit `x` belongs to.
    pub fn unit_of(&self, x: ObjectId) -> ObjectId {
        together::unit_of(&self.store, x)
    }

    /// `ids` with all of their units and every object above those: what a part has to have for them. Ids of objects that
    /// aren't in this world are left out.
    pub fn units(&self, ids: impl IntoIterator<Item = ObjectId>) -> BTreeSet<ObjectId> {
        let s = &self.store;
        let tops: BTreeSet<ObjectId> = ids.into_iter().filter(|&x| s.exists(x)).map(|x| self.unit_of(x)).collect();
        let mut out = BTreeSet::new();
        for top in tops {
            out.extend(together::members(s, top));
            // Up to one whose chain is here already.
            let mut up = Some(top);
            while let Some(a) = up.filter(|&a| a == top || !out.contains(&a)) {
                out.insert(a);
                up = s.parent(a);
            }
        }
        out
    }

    /// The step in which each of `ids` last took part, where `stood` says up to when time ran in each cell: the latest of all in which
    /// something lies that comes along with it. Whoever is near a trailer has the car and the crate on it, wherever they lie.
    /// `None` for what lies in no cell, with all of its unit.
    pub fn took_part(
        &self,
        places: &Places,
        ids: impl IntoIterator<Item = ObjectId>,
        stood: impl Fn(&CellKey) -> u64,
    ) -> BTreeMap<ObjectId, Option<u64>> {
        let units: Vec<(ObjectId, ObjectId)> = ids.into_iter().map(|x| (x, self.unit_of(x))).collect();
        let mut of: BTreeMap<ObjectId, Option<u64>> = BTreeMap::new();
        for &(x, unit) in &units {
            let step = of.entry(unit).or_default();
            *step = (*step).max(places.cell(x).map(|c| stood(&c)));
        }
        units.into_iter().map(|(x, unit)| (x, of[&unit])).collect()
    }

    /// The things that lie in these cells, and with `true` in all smaller ones in them. What belongs to a thing isn't
    /// named: a unit has it ([`Self::units`]). It costs what they hold.
    pub fn things_in(&self, cells: &[(CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.in_cells(cells)
    }

    /// The objects that went in these cells, and with `true` in all smaller ones in them, as far as their marks last. A mark
    /// belongs to its cell as a thing does: it comes and goes with it ([`Self::put_in`], [`Self::unload`]).
    pub fn gone_in(&self, cells: &[(CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.gone_from(cells)
    }

    /// The cell that the mark of `x` lies in, if it is gone and has one.
    pub fn went_from(&self, x: ObjectId) -> Option<CellKey> {
        self.tombstones.cell_of(&x)
    }

    /// Those of `ids` of which only a mark is left here.
    fn marks_of<'a>(&'a self, ids: &'a BTreeSet<ObjectId>) -> impl Iterator<Item = ObjectId> + 'a {
        ids.iter().copied().filter(|x| !self.store.exists(*x) && self.tombstones.has(x))
    }

    /// What marks where members arrive ([`crate::preset::ARRIVAL`]), with its unit: every part has it, or nobody without that
    /// place could say whether there is one. Where it has a body and its place isn't here, it is a guess.
    pub fn arrival_objects(&self) -> BTreeSet<ObjectId> {
        self.units(crate::preset::arrival_marker(self))
    }

    /// Opens what marks where members arrive if it is here without its place, but for `whole`, and if something moves it.
    fn open_arrivals(&mut self, whole: &BTreeSet<ObjectId>) {
        let s = &self.store;
        let mark = self.arrival_objects();
        if mark.iter().any(|&x| get_own::<RigidBody>(s, x).is_some()) && !mark.is_subset(whole) {
            let since = s.frame();
            self.mark_open(mark, since);
        }
    }

    /// The objects that lie in no cell and are in every part: with the domain's settings, under a template folder, or parts of something without a place at or
    /// above it. It costs those, and what changed since the last time ([`Self::places`]).
    pub fn placeless(&self) -> Vec<ObjectId> {
        self.places().nowhere().collect()
    }

    /// A world with nothing in it but what belongs to no object, for parts of this one.
    pub(crate) fn bare(&self) -> World {
        let mut store = SimStore::new(self.store.registry().clone(), self.store.seed());
        store.set_frame(self.store.frame());
        let inputs = crate::input::InputTables { pushes: self.inputs.pushes.clone(), ..Default::default() };
        World {
            store,
            claims: Arc::default(),
            happened: Default::default(),
            stops: Default::default(),
            sought: Default::default(),
            answers: self.answers.clone(),
            tombstones: Arc::default(),
            inputs: Arc::new(inputs),
            per_player: Arc::new(self.per_player.of_no_object()),
            bodies: Default::default(),
            rows_of: None,
            brought_back: Arc::default(),
            stage_start: None,
            stage_counts: None,
            counted: Arc::default(),
            cut_base: None,
            last_tree: Default::default(),
            near: Default::default(),
            followed: Default::default(),
            open: Arc::default(),
            alone: Arc::default(),
            ..self.clone()
        }
    }

    /// The part of this world with [`Self::units`] of `ids`, their table rows, the marks of those that are gone, and what lies in
    /// no cell. Its map is this one's: whoever makes it says what of it is whole.
    pub fn part(&self, ids: impl IntoIterator<Item = ObjectId>) -> Result<World, ImportError> {
        let named: BTreeSet<ObjectId> = ids.into_iter().collect();
        let mut ids = self.units(named.iter().copied());
        ids.extend(self.marks_of(&named));
        self.part_of(&ids)
    }

    /// [`Self::part`] of exactly the objects `whole`, which [`Self::units`] gave, and the marks of those among them that are gone.
    /// Asking for the units of units would bring all of what is there for its place alone.
    pub fn part_of(&self, whole: &BTreeSet<ObjectId>) -> Result<World, ImportError> {
        let mut ids = whole.clone();
        ids.extend(self.gone_from_nowhere());
        ids.extend(self.placeless());
        ids.extend(self.arrival_objects());
        let mut part = self.bare();
        // To the byte: whoever is given it checks it against what is stated of this world, and moves it as they take it in.
        part.put_in_as(self, &ids, Goes::AsItIs, &|_| false)?;
        part.open_arrivals(whole);
        if let Some(since) = self.open.arrivals {
            part.mark_arrivals(since);
        }
        Ok(part)
    }

    /// These things alone, with what they hang on: what somebody says of them, for whoever puts it in and knows better of all the rest. So nothing is said to be missing from them, but for what this world
    /// itself lacks of them.
    pub(crate) fn only_news(&self, ids: &BTreeSet<ObjectId>) -> Result<World, ImportError> {
        let mut all = ids.clone();
        for x in ids {
            let mut above = self.store.parent(*x);
            while let Some(a) = above.filter(|a| all.insert(*a)) {
                above = self.store.parent(a);
            }
        }
        let mut w = self.bare();
        w.put_in_as(self, &all, Goes::AsItIs, &|_| false)?;
        w.alone = Arc::clone(&self.alone);
        if self.open.sizes != w.open.sizes {
            Arc::make_mut(&mut w.open).sizes = self.open.sizes.clone();
        }
        // Of its places that are a guess only those in which something of the answer lies: something else may be moved to the others by an edit.
        let places = self.places();
        let lies: BTreeSet<CellKey> = ids.iter().filter_map(|x| places.cell(*x)).collect();
        if w.open.cells.keys().any(|c| !lies.contains(c)) {
            let open = Arc::make_mut(&mut w.open);
            open.cells.retain(|c, _| lies.contains(c));
            open.visited.retain(|c| lies.contains(c));
        }
        Ok(w)
    }

    /// Gives this world `ids` as `from` has them, with every table row that names one: made, replaced, or taken out where
    /// `from` has none. `from` is a state of the same world at the same frame. If it is older, and a script got another version here since, their data goes on under that one ([`Self::follow_versions`]).
    ///
    /// Every version of a script brings types of its own, and `from` may be from before one or have been read after it: that is no other world ([`Self::with_types_of`]). Refused, with this world unchanged, is
    /// one that has data of a type that isn't here.
    pub fn put_in(&mut self, from: &World, ids: &BTreeSet<ObjectId>) -> Result<(), ImportError> {
        // With such a thing it would be a state that nobody can have. Whoever can go on without it asks first.
        if !self.on_themselves(from, ids).is_empty() {
            return Err(crate::import::mismatch());
        }
        self.put_in_as(from, ids, Goes::In, &|_| false)
    }

    /// [`Self::put_in`] of what a place of this machine's own came to as it woke. That was worked out from what lay here, so it isn't as somebody else has it ([`Self::was_put_in_since`]): whoever still says what lay
    /// there before that, just as it was here, says nothing new.
    pub fn put_in_woken(&mut self, from: &World, ids: &BTreeSet<ObjectId>) -> Result<(), ImportError> {
        let had = Arc::clone(&self.old.put_in);
        self.put_in(from, ids)?;
        self.old.put_in = had;
        Ok(())
    }

    /// Those of `ids` that would hang on themselves here with the others from `from`: here the table hangs on the lamp, and there the lamp hangs on the table, and only the lamp goes in. Whoever goes up
    /// from one of them would never come to an end. They stay as they are here, and that is a guess from the frame on that this gives for each, until all of it comes at once: whoever puts something in
    /// asks this before, leaves them out and marks them. It costs those that hang on something else there.
    pub fn rings_with(&self, from: &World, ids: &BTreeSet<ObjectId>) -> BTreeMap<ObjectId, Frame> {
        let since = |x: ObjectId| (x, self.row_as_of(x).unwrap_or(Frame(0)));
        self.on_themselves(from, ids).into_iter().map(since).collect()
    }

    fn on_themselves(&self, from: &World, ids: &BTreeSet<ObjectId>) -> BTreeSet<ObjectId> {
        let (here, there) = (&self.store, &from.store);
        let hangs_elsewhere = |x: &ObjectId| there.parent(*x).is_some_and(|p| here.parent(*x) != Some(p));
        let others: Vec<ObjectId> = ids.iter().copied().filter(|x| here.exists(*x) && hangs_elsewhere(x)).collect();
        let mut out = BTreeSet::new();
        loop {
            let had = out.len();
            for &x in &others {
                let goes_in = |y: &ObjectId| ids.contains(y) && !out.contains(y);
                let up = |y: ObjectId| if goes_in(&y) { there.parent(y) } else { here.parent(y) };
                let (mut seen, mut at) = (BTreeSet::new(), up(x));
                while let Some(y) = at.filter(|y| *y != x && seen.insert(*y)) {
                    at = up(y);
                }
                if at != Some(x) || out.contains(&x) {
                    continue;
                }
                out.insert(x);
                // Nor does what it hangs on here go, or it would hang on nothing.
                let mut on = here.parent(x);
                while let Some(y) = on.filter(|y| !ids.contains(y) || out.contains(y) || !there.exists(*y)) {
                    if ids.contains(&y) {
                        out.insert(y);
                    }
                    on = here.parent(y);
                }
            }
            // One that stays as it is can close another.
            if out.len() == had {
                return out;
            }
        }
    }

    /// [`Self::put_in`] for a world in which an edit is judged again, and back: only what concerns it goes in. What `is_known` elsewhere and lay in the same places as a guess stays a reason why those
    /// are one, though it isn't in here ([`crate::far`]). What would hang on itself stays out, and is what this gives.
    pub(crate) fn put_in_for_an_edit(
        &mut self,
        from: &World,
        ids: &BTreeSet<ObjectId>,
        goes: Goes,
        is_known: &dyn Fn(&ObjectId) -> bool,
    ) -> Result<BTreeSet<ObjectId>, ImportError> {
        let rings = self.on_themselves(from, ids);
        self.put_in_as(from, &ids.difference(&rings).copied().collect(), goes, is_known)?;
        Ok(rings)
    }

    /// [`Self::put_in`], as `goes` says. `is_known`: [`Self::put_in_for_an_edit`].
    fn put_in_as(
        &mut self,
        from: &World,
        ids: &BTreeSet<ObjectId>,
        goes: Goes,
        is_known: &dyn Fn(&ObjectId) -> bool,
    ) -> Result<(), ImportError> {
        let other = from.with_types_of(self)?;
        let from = other.as_ref().unwrap_or(from);
        let ids: Vec<ObjectId> = ids.iter().copied().collect();
        let mut w = self.clone();
        w.copy_objects_from(from, &ids)?;
        w.copy_table_rows_from(from, &ids)?;
        if goes != Goes::AsItIs {
            w.follow_versions(&ids);
        }
        // Nothing was made or deleted: the guests' counts are the world's, whatever of it is here (7.8a).
        (w.guests, w.counted) = (Arc::clone(&self.guests), Arc::clone(&self.counted));
        // They were written from the bodies of a world that held other things.
        w.rows_of = None;
        // What was a guess there is one here, and nothing else of them. What is only taken out isn't known any better for it.
        w.forget_open(&ids);
        let known = |x: &ObjectId| from.store.exists(*x) || from.went_from(*x).is_some();
        w.are_known(ids.iter().copied().filter(|x| known(x) && !from.open.things.contains_key(x)));
        if !from.open.is_empty() {
            let things = from.open.things.iter().filter(|(x, _)| ids.binary_search(x).is_ok());
            let things: std::collections::BTreeMap<_, _> = things.map(|(&x, &since)| (x, since)).collect();
            let places = from.places();
            let cells: BTreeSet<_> = ids.iter().filter_map(|&x| places.cell(x)).collect();
            let marked = from.open.cells.iter().filter(|(c, _)| cells.contains(c)).map(|(&c, &since)| (c, since));
            let marked = marked.collect();
            // Without all that lay in it nothing here would say what it waits for. What this world knows to have lain there already does.
            let had = |x: &ObjectId, c: &CellKey| w.open.been.get(x).is_some_and(|b| b.cells.contains(c));
            let left_out = from.open.been.iter().filter(|(x, _)| !things.contains_key(x) && !is_known(x));
            let left_out: BTreeSet<_> =
                left_out.flat_map(|(x, b)| b.cells.iter().filter(|c| !had(x, c))).copied().collect();
            let visited = from.open.visited.intersection(&cells).filter(|c| !left_out.contains(c)).copied().collect();
            let away = from.open.away.iter().filter(|x| things.contains_key(x)).copied().collect();
            let been = |x: &ObjectId| {
                let mut b = from.open.been.get(x).cloned().unwrap_or_default();
                b.cells.retain(|c| cells.contains(c));
                b.cells.extend(places.cell(*x));
                Some((*x, b)).filter(|(_, b)| *b != Default::default())
            };
            let been = things.keys().filter_map(been).collect();
            let wants = from.open.wants.iter().filter(|(row, _)| ids.binary_search(&row.0).is_ok());
            let wants = wants.map(|(&row, &want)| (row, want)).collect();
            w.open_too(&crate::open::Open { things, away, cells: marked, visited, been, wants, ..Default::default() });
        }
        // And what it leans on, if that is all that makes it one. Only of what is one there: what was read from bytes has the reasons of the world it was read into.
        if from.leaning().next().is_some() {
            let is_guess = |x: &ObjectId| from.open.things.contains_key(x) && ids.binary_search(x).is_ok();
            let leans = from.old.leans.iter().filter(|(x, _)| is_guess(x));
            Arc::make_mut(&mut w.old.leans).extend(leans.map(|(x, on)| (*x, on.clone())));
        }
        let late = from.old.late.iter().filter(|x| from.open.things.contains_key(x) && ids.binary_search(x).is_ok());
        w.were_changed_late(late.copied());
        w.follow_alone(self, from, &ids, goes);
        // What came just as it is here changes nothing: all that became of it was worked out here all the same.
        let other: Vec<ObjectId> = ids.iter().copied().filter(|x| !self.same_but_digest(&w, *x)).collect();
        w.were_put_in(&other);
        *self = w;
        Ok(())
    }

    /// Whether both know the same types, those that a script's versions bring among them. How each is described is looked at where data of it is copied.
    pub(crate) fn knows_the_same_types(&self, other: &World) -> bool {
        let (ours, theirs) = (self.store.registry(), other.store.registry());
        Arc::ptr_eq(ours, theirs) || ours.iter().map(|d| d.id()).eq(theirs.iter().map(|d| d.id()))
    }

    /// This world with the types that `here` knows, where it knows others: what was read from bytes knows those of the world it was read into, and goes in as of an earlier frame, where a script that
    /// was brought since isn't known yet. `None`: they know the same. Refused if this one has data of a type that `here` doesn't know, or knows as something else.
    fn with_types_of(&self, here: &World) -> Result<Option<World>, ImportError> {
        if self.knows_the_same_types(here) {
            return Ok(None);
        }
        let (ours, theirs) = (self.store.registry(), here.store.registry());
        let unknown = |d: &pe_sim::ComponentDesc| theirs.get(d.id()) != Some(d) && self.store.count(d.id()) > 0;
        if ours.iter().any(unknown) {
            return Err(crate::import::mismatch());
        }
        let mut w = self.clone();
        w.store.set_registry(theirs.clone()).map_err(|_| crate::import::mismatch())?;
        Ok(Some(w))
    }

    /// What hangs here below those of `ids` that `came` says were deleted, and isn't there either: it went with them, but for the players. After 90 s only what it hung on has a mark
    /// ([`crate::stones::Trace`]). It costs `ids` and what it gives.
    ///
    /// Each comes with the one of `ids` it hung on, for [`Self::went_along`].
    pub fn below_gone(&self, came: &World, ids: &BTreeSet<ObjectId>) -> BTreeMap<ObjectId, ObjectId> {
        let went = |x: &ObjectId| !came.store.exists(*x) && came.tombstones.has(x) && self.store.exists(*x);
        let went: Vec<ObjectId> = ids.iter().copied().filter(went).collect();
        if went.is_empty() {
            return BTreeMap::new();
        }
        let players = self.on_players();
        let below = |top: ObjectId| self.with_all_below([top]).into_iter().map(move |x| (x, top));
        let below = went.into_iter().flat_map(below);
        below.filter(|(x, _)| !came.store.exists(*x) && !players.contains(x)).collect()
    }

    /// `below` went with what they hung on ([`Self::below_gone`]), and that is in now as `came` has it. No mark says so of them, but whoever saves this world has to know, or its file would keep
    /// them as things by themselves (@chunks-reviewer). No state: the others have none of it either.
    pub fn went_along(&mut self, below: &BTreeMap<ObjectId, ObjectId>, came: &World) {
        let now = self.frame();
        let mark = |top: &ObjectId| {
            let stone = came.tombstones.get(top).map(|t| crate::stones::Trace::of(t, false));
            stone.or_else(|| came.tombstones.trace(top).copied()).map(|t| (t.by, t.ends))
        };
        let new: Vec<_> = below.iter().filter_map(|(x, top)| Some((*x, mark(top)?))).collect();
        if !new.is_empty() {
            let along = Arc::make_mut(&mut self.old.along);
            along.retain(|_, (_, ends)| *ends > now);
            along.extend(new);
        }
    }

    /// Whether anything that hangs below `x` here is right as of later than `at`, unless it is only known to be gone from its place: then a mark of `x` as of `at` is from before it came here
    /// again. The model may have come along with a part of it that lies in another place, and nobody vouched for the model then (@chunks-reviewer).
    ///
    /// `places`: this world's.
    pub fn has_newer_below(&self, places: &Places, x: ObjectId, at: Frame) -> bool {
        let is_newer = |y: &ObjectId| *y != x && !self.is_astray(*y) && self.row_as_of_in(places, *y) > Some(at);
        self.store.exists(x) && self.with_all_below([x]).iter().any(is_newer)
    }

    /// The things of which only what hangs above something else is here ([`Self::units`]), each with the level of the cell it
    /// really lies in, parts and all. [`Self::places`] goes by it: which cell that is, it tells from where the thing is now.
    ///
    /// No state: it follows from what was left behind, so it is neither hashed nor saved. But whoever gives a part on has to give
    /// it along, or the other would put the thing into a smaller cell than everybody else does.
    pub fn alone(&self) -> &BTreeMap<ObjectId, i32> {
        &self.alone
    }

    /// Whether `x` is part of a thing that is here [`Self::alone`]: others of its parts aren't here.
    pub fn is_alone(&self, x: ObjectId) -> bool {
        !self.alone.is_empty()
            && self.places().home(x).and_then(|h| h.thing).is_some_and(|t| self.alone.contains_key(&t))
    }

    /// Sets what is here [`Self::alone`], for a part that was read from bytes or from a file.
    pub fn set_alone(&mut self, alone: BTreeMap<ObjectId, i32>) {
        self.alone = Arc::new(alone);
    }

    /// After `ids` were taken from `from` into `was`, which made this: which things are here alone now. A thing is whole where
    /// it has as many parts as it had there. Of two who have it alone nobody knows better: how large it is is a guess if it is one for
    /// either, or if they disagree, and then it is the larger of the two (@chunks-reviewer). It costs `ids`.
    fn follow_alone(&mut self, was: &World, from: &World, ids: &[ObjectId], goes: Goes) {
        let (had, there) = (was.places(), from.places());
        let thing = |p: &Places, x: ObjectId| p.home(x).and_then(|h| h.thing);
        let things: BTreeSet<ObjectId> =
            ids.iter().flat_map(|&x| [thing(&had, x), thing(&there, x)]).flatten().collect();
        let mut alone = BTreeMap::clone(&was.alone);
        let mut sizes = self.open.sizes.clone();
        let mut guessed = BTreeSet::new();
        let now = self.places();
        for t in things {
            let known = was.alone.get(&t).copied();
            let whole_before = known.is_none() && had.parts(t) > 0;
            // As both of them say, where both have it alone and one doesn't know.
            let both = known
                .zip(from.alone.get(&t).copied())
                .filter(|(here, there)| here != there || sizes.contains_key(&t) || from.open.sizes.contains_key(&t));
            let level = if now.parts(t) == 0 {
                None
            } else if let Some((here, there)) = both {
                if here < there || !sizes.contains_key(&t) {
                    guessed.insert(t);
                }
                Some(here.max(there))
            } else if let Some(&level) = from.alone.get(&t) {
                // Whoever has all of it knows better, also where parts of it went because `from` says there are none.
                let is_whole = || !self.lacks_some_of(was, t, ids) && !self.lacks_some_of(from, t, &[]);
                (!(whole_before && is_whole())).then_some(level)
            } else if there.parts(t) > 0 && goes == Goes::Back {
                known
            } else if there.parts(t) > 0 {
                there.level_here(t).filter(|_| now.parts(t) < there.parts(t) && self.lacks_some_of(from, t, &[]))
            } else {
                // Parts of it were taken out here, and what is left hangs above something. Or `from` says that there are none, and only of those: then they aren't missing.
                let but = if goes == Goes::Out { &[] } else { ids };
                let lacks = || now.parts(t) < had.parts(t) && self.lacks_some_of(was, t, but);
                known.or_else(|| had.level_here(t).filter(|_| lacks()))
            };
            // Whether that is a guess is what it is where the level comes from.
            let size = match () {
                () if level.is_none() => None,
                () if both.is_some() => sizes.get(&t).or(from.open.sizes.get(&t)).copied(),
                () if from.alone.contains_key(&t) => from.open.sizes.get(&t).copied(),
                () if there.parts(t) > 0 && goes != Goes::Back => None,
                () => sizes.get(&t).copied(),
            };
            match level {
                Some(level) => _ = alone.insert(t, level),
                None => _ = alone.remove(&t),
            }
            match size {
                Some(size) => _ = sizes.insert(t, size),
                None => _ = sizes.remove(&t),
            }
        }
        if sizes != self.open.sizes {
            Arc::make_mut(&mut self.open).sizes = sizes;
        }
        if alone != *self.alone {
            self.alone = Arc::new(alone);
        }
        self.guess_sizes(guessed, self.store.frame());
    }

    /// Whether something isn't here that is part of `t` in `other`, but for `but`, in order. What hangs elsewhere here, or was deleted here, isn't missing: without it `t` is as large as what is here
    /// of it, for everybody.
    fn lacks_some_of(&self, other: &World, t: ObjectId, but: &[ObjectId]) -> bool {
        let s = &other.store;
        let missing = |x: &ObjectId| matches!(self.find(*x), crate::here::Found::NotHere | crate::here::Found::Never);
        let missing = |x: &ObjectId| missing(x) && but.binary_search(x).is_err();
        s.unrecorded(|| s.subtree(t).into_iter().any(|x| crate::places::thing_of(s, x) == Some(t) && missing(&x)))
    }

    /// Takes the units of `ids` out, with every table row that names one, and the marks of those that are gone. An object above something that stays stays too, and so
    /// does what lies in no cell or marks where members arrive. Gives what went.
    pub fn unload(&mut self, ids: impl IntoIterator<Item = ObjectId>) -> Result<BTreeSet<ObjectId>, ImportError> {
        let ids: BTreeSet<ObjectId> = ids.into_iter().collect();
        let go = self.would_go(ids.iter().copied());
        self.unload_known(&ids, go)
    }

    /// [`Self::unload`] of `ids`, of which it is known already that `go` goes ([`Self::would_go`]), but for the marks among them.
    pub fn unload_known(
        &mut self,
        ids: &BTreeSet<ObjectId>,
        mut go: BTreeSet<ObjectId>,
    ) -> Result<BTreeSet<ObjectId>, ImportError> {
        go.extend(self.marks_that_go(ids));
        debug_assert_eq!(go, self.would_go(ids.iter().copied()));
        let s = &self.store;
        let mark = self.arrival_objects();
        let mark_goes = ids.iter().any(|&x| s.exists(x) && mark.contains(&self.unit_of(x)));
        let bare = self.bare();
        // Nor does that say that somebody else has it otherwise: as a place wakes, what lay in it goes, and what it came to comes in.
        let had = Arc::clone(&self.old.put_in);
        self.put_in_as(&bare, &go, Goes::Out, &|_| false)?;
        self.old.put_in = had;
        if mark_goes {
            self.open_arrivals(&BTreeSet::new());
        }
        Ok(go)
    }

    /// What [`Self::unload`] of `ids` takes out: for whoever has to take the same bodies out of the physics first.
    pub fn would_go(&self, ids: impl IntoIterator<Item = ObjectId>) -> BTreeSet<ObjectId> {
        let s = &self.store;
        let ids: BTreeSet<ObjectId> = ids.into_iter().collect();
        let tops: BTreeSet<ObjectId> = ids.iter().copied().filter(|&x| s.exists(x)).map(|x| self.unit_of(x)).collect();
        let placed = |x: ObjectId| s.has::<Transform>(x) || s.frame_of(x).is_some();
        let mark = self.arrival_objects();
        let tops = tops.into_iter().filter(|&x| placed(x) && !self.inert(x) && !mark.contains(&x));
        let all: BTreeSet<ObjectId> = tops.flat_map(|x| together::members(s, x)).collect();
        // From the lowest up, each once everything below it goes: a floor stays above a box that does.
        let mut all: Vec<_> = all.into_iter().map(|x| (std::cmp::Reverse(crate::world::depth(s, x)), x)).collect();
        all.sort_unstable();
        let mut go = BTreeSet::new();
        for (_, x) in all {
            if s.children(x).all(|c| go.contains(&c)) {
                go.insert(x);
            }
        }
        go.extend(self.marks_that_go(&ids));
        go
    }

    fn marks_that_go<'a>(&'a self, ids: &'a BTreeSet<ObjectId>) -> impl Iterator<Item = ObjectId> + 'a {
        self.marks_of(ids).filter(|&x| self.went_from(x).is_some())
    }

    /// Whether this world has the same of `x` as `other`: its record and every table row that names it, or neither has it.
    pub fn same_object(&self, other: &World, x: ObjectId) -> bool {
        self.object_record(x) == other.object_record(x)
            && crate::tree::object_tables().all(|t| self.rows_naming(t, x) == other.rows_naming(t, x))
    }

    /// [`Self::same_object`], but for the digest of its body ([`BodyState::digest`](crate::components::BodyState)): that is written only where a root is taken, no script can read it, and
    /// no step goes by it. The rest of that row counts, since scripts do read it, and so does each row's version: an edit can ask for one (@chunks-reviewer).
    pub fn same_but_digest(&self, other: &World, x: ObjectId) -> bool {
        use crate::components::{BodyState, ids::BODY_STATE};
        let of = |w: &World| {
            let rows = w.store.exists(x).then(|| (w.store.node(x), w.store.object_rows(x)));
            rows.map(|(n, rows)| {
                let moves = w.store.get::<BodyState>(x).map(|s| BodyState { digest: [0; 32], ..*s });
                let row = |(c, row, version): (_, &[u8], _)| {
                    (c, if c == BODY_STATE { Vec::new() } else { row.to_vec() }, version)
                };
                (n, moves, rows.into_iter().map(row).collect::<Vec<_>>())
            })
        };
        of(self) == of(other) && crate::tree::object_tables().all(|t| self.rows_naming(t, x) == other.rows_naming(t, x))
    }

    /// For the log: what of `x` isn't the same here and in `other`, by [`Self::same_but_digest`], each with how it is here and there. The first few of them; nothing if it is the same or only in one of the two.
    pub fn what_is_otherwise(&self, other: &World, x: ObjectId) -> Vec<String> {
        const MOST: usize = 6;
        if !self.store.exists(x) || !other.store.exists(x) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let (a, b) = (self.store.node(x), other.store.node(x));
        let mut say = |what: &str, a: String, b: String| {
            if a != b {
                out.push(format!("{what} is {a} here and {b} there"));
            }
        };
        let id = |x: ObjectId| hex(bytemuck::bytes_of(&x));
        say("its parent", id(a.parent), id(b.parent));
        say("its place among the others", format!("{:?}", a.place), format!("{:?}", b.place));
        say("its maker", hex(&a.creator.0), hex(&b.creator.0));
        say("its version", version(&a.version_entry, a.version_op), version(&b.version_entry, b.version_op));
        say("when it was made", a.made.to_string(), b.made.to_string());
        say("whether something below it is elsewhere", a.apart.to_string(), b.apart.to_string());
        let rows = |w: &World| -> BTreeMap<_, _> {
            let all = w.store.object_rows(x).into_iter();
            all.map(|(c, row, v)| (c, (row.to_vec(), v))).collect()
        };
        let (a, b) = (rows(self), rows(other));
        for c in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
            let desc = self.store.registry().get(*c).or_else(|| other.store.registry().get(*c));
            let name = desc.map_or_else(|| format!("component {c:?}"), |d| d.name().to_owned());
            let (Some((mine, by)), Some((theirs, their_by))) = (a.get(c), b.get(c)) else {
                let has = |of: &BTreeMap<_, _>| if of.contains_key(c) { "there" } else { "missing" }.to_owned();
                say(&name, has(&a), has(&b));
                continue;
            };
            for f in desc.into_iter().flat_map(|d| d.fields()) {
                if *c == crate::components::ids::BODY_STATE && f.name == "digest" {
                    continue;
                }
                say(&format!("{name}.{}", f.name), field(f, mine), field(f, theirs));
            }
            say(&format!("who wrote {name} last"), version(&by.entry, by.op), version(&their_by.entry, their_by.op));
            say(&format!("the tag of {name}"), hex(&by.tag), hex(&their_by.tag));
        }
        for t in crate::tree::object_tables().filter(|t| self.rows_naming(*t, x) != other.rows_naming(*t, x)) {
            out.push(match t {
                table::CLAIMS => "who holds it".to_owned(),
                table::HAPPENED => "what was done to it last".to_owned(),
                table::STOPS => "since when it stands still".to_owned(),
                table::SOUGHT => "what it looked for and nobody had".to_owned(),
                _ => format!("what table {t} says of it"),
            });
        }
        // Something is, or it would be the same: bytes between the fields, say.
        if out.is_empty() && !self.same_but_digest(other, x) {
            out.push("something that has no name".to_owned());
        }
        if out.len() > MOST {
            let more = out.split_off(MOST).len();
            out.push(format!("and {more} more"));
        }
        out
    }

    /// [`Self::same_object`], but for the row that says how its body moves. That one is written now and then only, and not again when
    /// frames are stepped again, so two states of one frame can differ in it: for whoever compares the bodies themselves.
    pub fn same_but_motion(&self, other: &World, x: ObjectId) -> bool {
        let of = |w: &World| {
            let rows = w.store.exists(x).then(|| (w.store.node(x), w.store.object_rows(x)));
            rows.map(|(n, rows)| {
                let rows = rows.into_iter().filter(|(c, ..)| *c != crate::components::ids::BODY_STATE);
                (n, rows.map(|(c, row, _)| (c, row.to_vec())).collect::<Vec<_>>())
            })
        };
        of(self) == of(other) && crate::tree::object_tables().all(|t| self.rows_naming(t, x) == other.rows_naming(t, x))
    }
}

impl crate::WorldSnapshot {
    /// This state without what lies in these cells, as if they had never been here: to save what is right of a world in which they are old,
    /// since others have been there. What hangs on something that stays, stays. Costs what those cells hold. Refused for a state of which
    /// everything is here: it has no map of its cells, so nothing would say that these aren't. Those of the largest levels, which are always
    /// here, stay.
    pub fn without(&self, cells: &BTreeSet<CellKey>) -> Result<std::sync::Arc<Self>, ImportError> {
        if self.world.here().is_all() {
            return Err(ImportError::NotKept);
        }
        let mut w = self.world.clone();
        let mut here = w.here().clone();
        // The largest ones are here everywhere, so nobody else has them newer, and there is no map in which they could be missing.
        let may_go = |c: &&CellKey| here.all_from().is_some_and(|from| c.level < from) && here.has(c);
        let going: Vec<(CellKey, bool)> = cells.iter().filter(may_go).map(|c| (*c, false)).collect();
        going.iter().for_each(|(c, _)| here.forget(*c, false));
        let places = w.places();
        let stays = |x: ObjectId| places.cell(x).is_none_or(|c| here.has(&c));
        let mut ids: BTreeSet<ObjectId> = w.units(w.things_in(&going)).into_iter().filter(|&x| !stays(x)).collect();
        // With the marks of what went there.
        ids.extend(w.gone_in(&going).into_iter().filter(|&x| w.went_from(x).is_some_and(|c| !here.has(&c))));
        w.unload(ids)?;
        w.set_here(here);
        Ok(w.snapshot(self.final_frame()))
    }

    /// This state as one with all of the domain in it, for whoever knows that it is.
    pub fn as_whole(&self) -> std::sync::Arc<Self> {
        let mut w = self.world.clone();
        w.set_here(crate::here::Here::default());
        w.snapshot(self.final_frame())
    }
}

/// The first bytes, for the log.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

fn version(entry: &[u8], op: u32) -> String {
    format!("{}/{op}", hex(entry))
}

/// How a field of `row` is, for the log.
fn field(f: &FieldDesc, row: &[u8]) -> String {
    fn number<const N: usize>(b: &[u8], as_text: impl Fn([u8; N]) -> String) -> String {
        b.try_into().map_or_else(|_| hex(b), as_text)
    }
    let one = |b: &[u8]| match f.kind {
        FieldKind::U8 | FieldKind::Bool => number(b, |b| u8::from_le_bytes(b).to_string()),
        FieldKind::I8 => number(b, |b| i8::from_le_bytes(b).to_string()),
        FieldKind::U16 => number(b, |b| u16::from_le_bytes(b).to_string()),
        FieldKind::I16 => number(b, |b| i16::from_le_bytes(b).to_string()),
        FieldKind::U32 => number(b, |b| u32::from_le_bytes(b).to_string()),
        FieldKind::I32 => number(b, |b| i32::from_le_bytes(b).to_string()),
        FieldKind::U64 => number(b, |b| u64::from_le_bytes(b).to_string()),
        FieldKind::I64 => number(b, |b| i64::from_le_bytes(b).to_string()),
        FieldKind::F32 => number(b, |b| f32::from_le_bytes(b).to_string()),
        FieldKind::F64 => number(b, |b| f64::from_le_bytes(b).to_string()),
        // Whole: two that begin alike must not look the same.
        _ => b.iter().map(|b| format!("{b:02x}")).collect(),
    };
    let size = f.kind.size() as usize;
    let all = row.get(f.offset as usize..).unwrap_or_default().chunks(size.max(1)).take(f.count as usize);
    all.map(one).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use pe_core::Frame;
    use pe_core::ids::{MemberKey, ObjectId};
    use pe_sim::{ComponentId, RowVersion, Transform};

    use super::*;
    use crate::components::BodyState;
    use crate::{BlobStore, GENESIS};

    /// (@chunks-reviewer) The digest of a body may differ, for nothing goes by it. Not the rest of its row, which scripts read, nor who wrote a row last: an edit can ask for that, and one
    /// world would take it and the other refuse it. Red with the versions left out, and with that whole row left out.
    #[test]
    fn but_for_the_digest_is_all_but_that() {
        let x = ObjectId::from_u128(1);
        let mut w = World::new(1, BlobStore::default());
        w.create(x, None, MemberKey([1; 32]), GENESIS).expect("made");
        w.insert(x, Transform::at(pe_core::coords::Pos::ORIGIN)).expect("placed");
        w.insert(x, BodyState { linear: [1.0; 3], ..BodyState::default() }).expect("a body's");
        let same = |change: &dyn Fn(&mut World)| {
            let mut other = w.clone();
            change(&mut other);
            other.same_but_digest(&w, x)
        };
        let written = |b: BodyState| move |o: &mut World| o.insert(x, b).expect("written");
        assert!(same(&|_| {}));
        assert!(same(&written(BodyState { linear: [1.0; 3], digest: [7; 32], ..BodyState::default() })));
        assert!(!same(&written(BodyState { linear: [2.0; 3], ..BodyState::default() })));
        let version = RowVersion { op: 7, ..RowVersion::default() };
        assert!(!same(&|o| assert!(o.store.set_row_version(ComponentId::TRANSFORM, x, version))));
        assert!(!same(&|o| o.set_claim(x, claim()).expect("held")));
    }

    /// The log names the field and how it is on either side. Everything that makes the two not the same has a line, and the digest of a body has none. Red with who wrote a row left out.
    #[test]
    fn what_is_otherwise_is_named_with_both_sides() {
        let x = ObjectId::from_u128(1);
        let mut w = World::new(1, BlobStore::default());
        w.create(x, None, MemberKey([1; 32]), GENESIS).expect("made");
        w.insert(x, Transform::at(pe_core::coords::Pos::ORIGIN)).expect("placed");
        w.insert(x, BodyState { linear: [1.0; 3], ..BodyState::default() }).expect("a body's");
        let says = |change: &dyn Fn(&mut World)| {
            let mut other = w.clone();
            change(&mut other);
            let says = w.what_is_otherwise(&other, x);
            assert_eq!(says.is_empty(), w.same_but_digest(&other, x) || !other.store.exists(x), "{says:?}");
            says
        };
        let written = |b: BodyState| move |o: &mut World| o.insert(x, b).expect("written");
        assert_eq!(says(&|_| {}), [""; 0]);
        assert_eq!(says(&written(BodyState { linear: [1.0; 3], digest: [7; 32], ..BodyState::default() })), [""; 0]);
        let all = says(&written(BodyState { linear: [1.0, 2.5, 1.0], ..BodyState::default() }));
        assert!(all.len() == 1 && all[0].ends_with(".linear is 1 1 1 here and 1 2.5 1 there"), "{all:?}");
        let version = RowVersion { op: 7, ..RowVersion::default() };
        let all = says(&|o| assert!(o.store.set_row_version(ComponentId::TRANSFORM, x, version)));
        assert!(all.len() == 1 && all[0].starts_with("who wrote ") && all[0].contains("/7 there"), "{all:?}");
        let all = says(&|o| o.set_claim(x, claim()).expect("held"));
        assert_eq!(all, ["who holds it"]);
        let empty = World::new(1, BlobStore::default());
        assert_eq!(w.what_is_otherwise(&empty, x), [""; 0], "only one of the two has it");
    }

    fn claim() -> crate::Claim {
        crate::Claim { hand: ObjectId::NONE, member: MemberKey([2; 32]), since: Frame(1), until: Frame(9) }
    }
}
