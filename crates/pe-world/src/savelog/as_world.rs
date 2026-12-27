//! A place read from a home's file ([`super::by_place`]) as a world of its own, for a machine that plays in a part of that domain
//! (regions, `42-opening-a-part.md` 4): what a running world takes in from there.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, MemberKey, ObjectId};
use pe_sim::ComponentDesc;

use super::by_place::{ByPlace, Part, eight, top_cubes};
use super::{Age, At, Stood, Tail, Until, Wide};
use crate::World;
use crate::content::{Content, is_real};
use crate::here::{CellState, Here, Known};
use crate::piles::Rows;
use crate::preset::home;
use crate::saved_scripts::row_fits;
use crate::walk::ALL_FROM;
use crate::world::perm;

/// Why a place can't be taken from the file by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unfit {
    /// One of its objects never had an id: no session has had the home open since it was put in. It has to be opened whole once.
    NoId,
    /// A script holds data in it, in the layout of another version than the one that runs. Nothing of it may get lost.
    Script,
    /// The world refuses something in it: what, and why.
    Refused(String),
}

/// A place from the file, before time goes on there.
#[derive(Debug)]
pub struct Place {
    /// A world with nothing else in it, at frame 0. Its steps ([`World::steps`]) say when time stopped there.
    pub world: World,
    /// What the physics remembers of its piles.
    pub piles: Vec<Rows>,
    /// The cells, and what is known of each: all of it, since frame 0 of `world`.
    pub cells: Vec<(CellKey, Known)>,
    /// It takes the place of what the running world has in these cells, which is older.
    pub replaces: bool,
}

impl Place {
    /// The hash of what lies in each of its cells alone; none for one with nothing in it.
    pub fn hashes(&self) -> BTreeMap<CellKey, pe_core::Hash> {
        let asked = |c: &CellKey| self.cells.iter().any(|(x, _)| x == c);
        self.world.cells_that_hold(&|_| true, &asked).into_iter().collect()
    }
}

impl crate::WorldSnapshot {
    /// [`Part::as_world_in`] for the world this shows.
    pub fn place_of(
        &self,
        part: &Part,
        asks: &[(CellKey, bool)],
        holds: &dyn Fn(&CellKey) -> bool,
    ) -> Result<Place, Unfit> {
        part.as_world_in(&self.world, asks, holds)
    }
}

impl Part {
    /// This part as the world `now`, a running part of the same domain, can take it in: the things in `cells`, each with
    /// everything smaller in it if so said, with whatever has to come along. The members, the settings, the scripts and the
    /// scenery are `now`'s, and what an admin took away since time stopped there is gone.
    pub fn as_world(&self, now: &World, cells: &[(CellKey, bool)]) -> Result<Place, Unfit> {
        self.placed(now, &|_| cells.to_vec())
    }

    /// [`Self::as_world`] of what [`ByPlace::near_in`](super::by_place::ByPlace::near_in) gave for `asks` and `holds`. Its map has
    /// every cell that was asked for: those with nothing smaller in them each for all in it.
    pub fn as_world_in(
        &self,
        now: &World,
        asks: &[(CellKey, bool)],
        holds: &dyn Fn(&CellKey) -> bool,
    ) -> Result<Place, Unfit> {
        self.placed(now, &|w| self.listed(w, asks, holds))
    }

    /// The cells of `asks` and `holds`, and for each whether nothing smaller lies in it. `w` has the things of this part.
    fn listed(&self, w: &World, asks: &[(CellKey, bool)], holds: &dyn Fn(&CellKey) -> bool) -> Vec<(CellKey, bool)> {
        let smaller = self.all_smaller(w);
        let (mut out, mut look) = (Vec::new(), asks.to_vec());
        while let Some((c, within)) = look.pop() {
            let any = smaller.contains(&c);
            out.push((c, !any));
            if any && within {
                look.extend(eight(&c).filter(|c| holds(c)).map(|c| (c, true)));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// The cells in which something smaller lies: by the table, which knows of what isn't in `w` too, and by what was saved
    /// since. `w` has the things of this part.
    fn all_smaller(&self, w: &World) -> BTreeSet<CellKey> {
        let mut smaller = self.smaller.clone();
        let places = w.places();
        for mut c in w.store().objects().filter_map(|x| places.cell(x)) {
            while c.level < MAX_LEVEL && smaller.insert(c.parent()) {
                c = c.parent();
            }
        }
        smaller
    }

    fn placed(&self, now: &World, cells: &dyn Fn(&World) -> Vec<(CellKey, bool)>) -> Result<Place, Unfit> {
        let (mut content, _) = self.state.part_content();
        if content.ids.len() != content.items.len() || !content.ids.iter().all(|id| is_real(*id)) {
            return Err(Unfit::NoId);
        }
        let scripts = std::mem::take(&mut content.scripts);
        content.cleared = Default::default();
        let mut w = now.bare();
        w.set_frame(Frame(0));
        // The pieces of a pile may lean on the floor.
        let scenery = now.with_all_below(home::scenery_ids().into_iter().filter(|x| now.store().exists(*x)));
        w.put_in(now, &scenery).map_err(|e| Unfit::Refused(format!("the scenery: {e:?}")))?;

        let members = w.members.clone();
        w.set_member(MemberKey::LOGIC, perm::EDITOR);
        // Its own map comes last: until then it is a world like any, which what is put in is judged by.
        w.set_here(Here::default());
        let draft = home::placed_by(now.line, now.store().seed());
        // What hangs on something has its place in the order there, which says at which step it was put there, and a world takes none of a later step than its own. In frame 0 that would refuse
        // whatever this session hung somewhere (case 43), and with it every place, for all that was saved since the last table comes along with each.
        let steps = w.steps_before();
        w.set_steps_before(steps.max(content.steps_before()));
        let (placed, ids) = content.put_in(&mut w, Frame(0), pe_core::Pos::ORIGIN, &draft);
        w.set_steps_before(steps);
        w.members = members;
        if !placed.whole() {
            let what = |l: &crate::content::LeftOut| (ids.get(l.item as usize).copied(), l.why.clone());
            let first: Vec<_> = placed.left.iter().take(3).map(what).collect();
            let (left, all) = (placed.left.len(), content.items.len());
            return Err(Unfit::Refused(format!(
                "{left} of {all} objects, the first {first:?}; scripts {:?}",
                placed.refused
            )));
        }
        let descs: BTreeMap<_, ComponentDesc> = w.store().registry().iter().map(|d| (d.id(), d.clone())).collect();
        if scripts.rows.iter().any(|(_, c, row)| descs.get(c).is_none_or(|d| !row_fits(d, row))) {
            return Err(Unfit::Script);
        }
        scripts.rows_into(&mut w, |i| ids.get(i as usize).copied(), is_real, &descs);
        content.settle_in(&mut w, &ids);
        self.say_alone(&mut w);
        let known = |within| Known { state: CellState::Whole { since: Frame(0) }, within };
        let cells: Vec<(CellKey, Known)> = cells(&w).into_iter().map(|(c, within)| (c, known(within))).collect();
        // What is known of all cells but these is nothing.
        let mut here = Here::only_from(MAX_LEVEL + 1);
        cells.iter().for_each(|&(c, k)| here.set(c, k));
        w.set_here(here);

        self.clear(&mut w, |x| scenery.contains(x));
        let stood = cells.iter().map(|(c, _)| self.stood_in(c)).chain(self.inside(&cells)).max();
        w.set_steps_before(stood.unwrap_or(self.last()));
        let there: BTreeSet<ObjectId> = w.store().objects().collect();
        let mut piles = home::content_piles(now.line, now.store().seed(), &content);
        piles.retain(|p| p.members.iter().chain(&p.on).all(|x| there.contains(x)));
        Ok(Place { world: w, piles, cells, replaces: false })
    }

    /// What of it isn't in `w`, which was made of it: it had been called back, cleared or deleted after time stopped there. Not what was here
    /// for the place of others alone, for its parts are still in the file, and go with it later.
    pub fn lost(&self, w: &World) -> BTreeSet<ObjectId> {
        let id = |n: u64| self.state.objects.get(&n).map(|e| e.id);
        let alone = |n: u64| id(crate::together::owner(&self.state, n)).is_some_and(|x| self.alone.contains_key(&x));
        let gone = self.state.objects.iter().filter(|(n, e)| !w.store().exists(e.id) && !alone(**n));
        gone.map(|(_, e)| e.id).collect()
    }

    /// `w` has this part, and learns which things in it lack parts, and where those lie.
    fn say_alone(&self, w: &mut World) {
        if !self.alone.is_empty() {
            let mut alone = w.alone().clone();
            alone.extend(&self.alone);
            w.set_alone(alone);
        }
    }

    /// `w` was just made of all of the domain, at frame 0, and this says what the file has beside its things: `w` learns what was called
    /// back, and what was taken away since time stopped in its cell is gone. Later copies of a place are judged by the same rows.
    pub(crate) fn finish_whole(&self, w: &mut World) {
        if let Some(wide) = &self.state.wide {
            w.called = wide.called.clone();
        }
        w.freed = self.state.freed.clone();
        let scenery = w.with_all_below(home::scenery_ids().into_iter().filter(|x| w.store().exists(*x)));
        self.clear(w, |x| scenery.contains(x));
    }

    /// Takes from `w`, which has this part, what an admin took away since time stopped in its cell: only what was made before
    /// that, so it matters which came first. `keep`: what isn't the part's.
    fn clear(&self, w: &mut World, keep: impl Fn(&ObjectId) -> bool) {
        let places = w.places();
        let mut by: BTreeMap<u64, Vec<ObjectId>> = BTreeMap::new();
        let all = w.store().objects().filter(|x| !keep(x));
        for (x, step) in w.took_part(&places, all, |c| self.stood_in(c)) {
            by.entry(step.unwrap_or(self.last())).or_default().push(x);
        }
        for (stood, ids) in &by {
            w.call_late(ids, *stood);
        }
        // Things from cells that stopped at different times hang on each other.
        let of: BTreeMap<ObjectId, u64> = by.iter().flat_map(|(stood, ids)| ids.iter().map(|&x| (x, *stood))).collect();
        let ids: Vec<ObjectId> = of.keys().copied().collect();
        let stood = |x: ObjectId| of.get(&x).copied().unwrap_or(u64::MAX);
        w.free_late(&ids, stood);
        w.clear_late(&ids, stood, Frame(0));
    }

    /// The domain's last step in the file.
    fn last(&self) -> u64 {
        self.state.steps
    }

    fn step(&self, until: Option<Until>) -> u64 {
        match until {
            Some(Until::Step(n)) => n,
            Some(Until::Last) => self.last(),
            None => self.state.wide.as_ref().and_then(|w| w.rest).unwrap_or(self.last()),
        }
    }

    /// Up to which step time ran in `cell`.
    pub fn stood_in(&self, cell: &CellKey) -> u64 {
        self.step(self.state.stood.until(cell))
    }

    /// How old the state is that the file has of `cell`.
    pub fn age(&self, cell: &CellKey) -> Age {
        let (note, step) = (self.state.stood.note(cell), self.stood_in(cell));
        let past = note.zip(self.state.wide.as_ref()).map(|(n, w)| w.past(&n.of, step, n.until == Until::Last));
        Age {
            past: past.unwrap_or_default(),
            real: note.is_none_or(|n| !n.of.unreal),
            step,
            sure: !self.state.unsure.cells.contains_key(cell),
        }
    }

    /// The steps of the cells in `cells` that have a note of their own.
    fn inside(&self, cells: &[(CellKey, Known)]) -> impl Iterator<Item = u64> {
        let mut of: Vec<u64> = Vec::new();
        for (cube, _) in cells.iter().filter(|(_, k)| k.within) {
            let notes = self.state.stood.notes().filter(|n| Stood::lies_in(&n.cell, cube));
            of.extend(notes.map(|n| self.step(Some(n.until))));
        }
        of.into_iter()
    }
}

type Holds = std::sync::Arc<dyn Fn(&CellKey) -> bool + Send + Sync>;

/// The part of a saved domain that a session begins with, beside its things ([`Content::part`]): what makes a world of those that
/// knows what it hasn't got, and what goes on writing the file.
pub struct InPart {
    pub part: Part,
    /// The number of each of the content's items.
    pub numbers: Vec<u64>,
    pub wide: Wide,
    /// Until when time ran in every cell that has a note.
    pub stood: Stood,
    /// Which of the smaller cells are here.
    holds: Holds,
    /// The hash of all that is in the file ([`ByPlace::whole_hash`]).
    pub file: pe_core::Hash,
    /// Where the file ends.
    pub end: (At, u64, Tail),
    lost: OnceLock<BTreeSet<ObjectId>>,
}

impl InPart {
    /// What of it isn't in the world that was made of it ([`Part::lost`]).
    pub fn lost(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.lost.get().into_iter().flatten().copied()
    }

    /// What lies in the cells that `holds` says yes to, for a session of the domain. `Ok(None)` if this file can't be opened in
    /// part: it says nothing of the domain as a whole, or something in it has no id yet.
    pub fn read(f: &mut ByPlace<'_>, holds: Holds) -> Result<Option<Content>, super::table::TableError> {
        let part = f.opening(&*holds)?;
        let Some(wide) = part.state.wide.clone() else { return Ok(None) };
        let (mut content, numbers) = part.state.part_content();
        if content.ids.len() != content.items.len() || !content.ids.iter().all(|id| is_real(*id)) {
            return Ok(None);
        }
        content.steps = part.state.steps;
        let (stood, file, end) = (f.all_stood()?, f.whole_hash(), f.end());
        content.part =
            Some(std::sync::Arc::new(InPart { part, numbers, wide, stood, holds, file, end, lost: OnceLock::new() }));
        Ok(Some(content))
    }

    /// `w` was just made of the content this belongs to, at frame 0: it learns what the whole domain has, and what of it isn't
    /// here.
    pub(crate) fn finish(&self, w: &mut World) {
        self.wide.put_into(w);
        w.freed = self.part.state.freed.clone();
        self.part.say_alone(w);
        let scenery = w.with_all_below(home::scenery_ids().into_iter().filter(|x| w.store().exists(*x)));
        self.part.clear(w, |x| scenery.contains(x));
        // Every world that is made of it loses the same.
        self.lost.get_or_init(|| self.part.lost(w));
        let smaller = self.part.all_smaller(w);
        let mut here = Here::only_from(ALL_FROM);
        let mut look = top_cubes().to_vec();
        while let Some(c) = look.pop() {
            let any = smaller.contains(&c);
            if c.level < ALL_FROM {
                here.set(c, Known { state: CellState::Whole { since: Frame(0) }, within: !any });
                if !any {
                    continue;
                }
            }
            // An empty cube of the largest ones says nothing in the map, so its cells near the player do.
            let goes_on = |x: &CellKey| any && x.level >= ALL_FROM || (self.holds)(x);
            look.extend(eight(&c).filter(goes_on));
        }
        w.set_here(here);
    }
}

impl std::fmt::Debug for InPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "InPart {{ {} objects of {:?} }}", self.numbers.len(), self.file)
    }
}

/// The same reading of the same file.
impl PartialEq for InPart {
    fn eq(&self, other: &InPart) -> bool {
        (self.file, &self.part) == (other.file, &other.part)
    }
}

impl Eq for InPart {}
