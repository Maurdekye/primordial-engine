//! What of the world this machine has (world-model.md 3.5a). With regions a machine holds a part of a world, and what isn't
//! here is never taken for what isn't there: a place is here, on its way or missing, and only a machine with all of a world
//! may say that something doesn't exist.
//!
//! **A cell is here with everything in it on its own level.** What lies in it on smaller levels is told apart, since a
//! machine near a crate may not have the grains beside it. A cube can also stand for all of them
//! ([`Known::within`]), or a crate at rest among a thousand empty small cells would need a thousand entries. All cells from
//! some level on are always here: there are few of those, and the tree shows it.
//!
//! **It goes with each state** and is no state: never hashed, saved or sent. So a state kept from before something came or
//! went has the map of its own time. Copies share what is the same in them ([`entries`]), and a world that is here whole has none and pays nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, Offset, Pos, cell_size, level_for_extent};
use pe_core::{EntryRef, MemberKey, ObjectId};
use pe_seams::{Class, Frame, Needs, Outcome, Reason, SignedEntry};
use pe_sim::{Missed, SimStore, Transform};

use crate::apply::Footprint;
use crate::components::{Hand, Player, SimSize};
use crate::edit::{Op, Target};
use crate::leans::LeansOn;
use crate::open::Size;
use crate::places::{CELLS_PER_SIZE, Places, level_of};
use crate::too_far::{Reaches, Touches};
use crate::world::World;

mod entries;
pub(crate) mod levels;
mod sets;

use entries::Entries;
pub use levels::Level;
pub use sets::Sets;

/// What a machine has of one cell it doesn't miss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellState {
    /// All of it, in every state since this frame.
    Whole { since: Frame },
    /// Nobody in the session had it, so it was started from what somebody last knew, or empty, by a signed entry. It is the
    /// place's agreed version until its real one turns up.
    Started { since: Frame },
    /// It was asked for. Until it is here it counts as missing.
    Coming,
}

impl CellState {
    pub fn is_here(self) -> bool {
        !matches!(self, CellState::Coming)
    }
}

/// An entry of the map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    pub state: CellState,
    /// It says the same of every smaller cell in this one.
    pub within: bool,
}

/// Whether a place is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Here,
    /// This cell is on its way.
    Coming(CellKey),
    /// This cell isn't here, whatever is in it: never the same as empty.
    Missing(CellKey),
}

impl Place {
    pub fn is_here(self) -> bool {
        self == Place::Here
    }
}

/// What a machine can say of an object by its id alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Here,
    /// It was removed, by this edit: its tombstone is here, or the trace that is left of it.
    Gone {
        by: EntryRef,
    },
    /// There is no such object. Only a machine with the whole world says so.
    Never,
    /// Not here, and nothing here proves it gone. It may lie in a cell that is missing, or never have been.
    NotHere,
}

/// How far beyond its cell a thing may reach, as a part of the cell's width. By its size it is a 32nd at most; a player's
/// body and hands have no reach of their own (3.5), so there is room for them.
pub(crate) const REACHES_OUT: f64 = 1.0 / 8.0;

/// The map of one state. A world has all of it by default.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Here(Option<Arc<Map>>);

#[derive(Clone, Debug, PartialEq)]
struct Map {
    /// Every cell of this level and the larger ones is here.
    from: i32,
    cells: Entries,
    /// More that is here, without an entry for each: thousands, far around everything.
    beyond: Option<Beyond>,
    /// Objects that are nowhere, and those that have no children but the ones here, by what whoever made the map knows besides.
    never: BTreeSet<ObjectId>,
    closed: BTreeSet<ObjectId>,
    counted: levels::Counted,
}

/// Cubes of the largest level that isn't always here, from the lowest to the highest place, each here with all in it as of one
/// frame: far around everything, where nothing lies.
#[derive(Clone, Debug, PartialEq)]
struct Beyond {
    lo: [i128; 3],
    hi: [i128; 3],
    since: Frame,
    /// But for these, of which something was set or forgotten since: they go by the entries.
    not: BTreeSet<CellKey>,
}

impl Beyond {
    /// `cube` is of that level.
    fn has(&self, cube: &CellKey) -> bool {
        (0..3).all(|a| (self.lo[a]..=self.hi[a]).contains(&cube.c[a])) && !self.not.contains(cube)
    }
}

impl Here {
    /// A machine with every cell from level `from` on, and nothing of the smaller ones yet.
    pub fn only_from(from: i32) -> Here {
        let (never, closed) = Default::default();
        let counted = levels::Counted::default();
        Here(Some(Arc::new(Map { from, cells: Entries::default(), beyond: None, never, closed, counted })))
    }

    /// The cubes one level below those that are always here, from `lo` to `hi`, both among them, are here with all in them as of
    /// `since`, but for those that have an entry. It costs nothing, however many they are; [`Self::entries`] doesn't name them.
    pub fn with_beyond(mut self, lo: [i128; 3], hi: [i128; 3], since: Frame) -> Here {
        if let Some(m) = &mut self.0 {
            let m = Arc::make_mut(m);
            m.beyond = Some(Beyond { lo, hi, since, not: BTreeSet::new() });
            m.counted.forget();
        }
        self
    }

    /// `never` are nowhere, and nothing hangs below any of `closed` but what is here, whatever the cells say. For a world that is
    /// worked out from two others that have everything.
    pub fn rule_out(&mut self, never: &BTreeSet<ObjectId>, closed: &BTreeSet<ObjectId>) {
        if let Some(m) = &mut self.0
            && !(never.is_subset(&m.never) && closed.is_subset(&m.closed))
        {
            let m = Arc::make_mut(m);
            m.never.extend(never);
            m.closed.extend(closed);
        }
    }

    /// Whether it is the very same map as `other`, not one like it: two states share the one they have in
    /// common. It doesn't look into them, so `false` says nothing.
    pub fn is_same(&self, other: &Here) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }

    /// Whether the whole world is here.
    pub fn is_all(&self) -> bool {
        self.0.is_none()
    }

    /// The level from which on every cell is here; `None` for a whole world.
    pub fn all_from(&self) -> Option<i32> {
        self.0.as_ref().map(|m| m.from)
    }

    /// What is known of `cell`: its own entry, or that of a cube around it that stands for it. `None` if it is missing.
    /// Only for a world that isn't here whole, and a level where that isn't sure anyway ([`Self::all_from`]).
    pub fn cell(&self, cell: &CellKey) -> Option<CellState> {
        self.0.as_ref()?.cell(cell)
    }

    /// [`Self::cell`], and whether the same goes for every smaller cell in it.
    pub fn known(&self, cell: &CellKey) -> Option<Known> {
        let m = self.0.as_ref()?;
        m.at(cell).or_else(|| m.outer(cell).map(|(_, k)| k).filter(|k| k.within))
    }

    /// Whether `cell` is here with all that is in it on its own level.
    pub fn has(&self, cell: &CellKey) -> bool {
        self.0.as_ref().is_none_or(|m| cell.level >= m.from || m.cell(cell).is_some_and(CellState::is_here))
    }

    /// Whether everything that lies or reaches into the box from `lo` to `hi` is here, on every level. If not, it names a
    /// cell that is missing. It costs the cells that the box meets, from the largest down to those that stand for all in them.
    pub fn around(&self, lo: Pos, hi: Pos) -> Place {
        self.around_but(lo, hi, &|_| true, &|_| false)
    }

    /// [`Self::around`], but for the missing cells that `told` holds for: somebody computes what is in them and tells this
    /// machine what comes near. Nor does a cell count for which `counts` doesn't hold, or any in it.
    pub fn around_but(
        &self,
        lo: Pos,
        hi: Pos,
        counts: &dyn Fn(&CellKey) -> bool,
        told: &dyn Fn(&CellKey) -> bool,
    ) -> Place {
        self.0.as_ref().map_or(Place::Here, |m| m.look(m.from - 1, None, [&lo, &hi], counts, told))
    }

    /// [`Self::around`] by the cells of `least` and larger ones alone: what lies in smaller ones doesn't count.
    pub fn around_from(&self, lo: Pos, hi: Pos, least: i32) -> Place {
        self.around_but(lo, hi, &|c| c.level >= least, &|_| false)
    }

    /// What of `cell` is here, with `within` also of all in it: one entry that stands for all of it, or one for each cell of it that is
    /// here. Of a whole world everything is, since its first frame.
    pub fn of_cube(&self, cell: &CellKey, within: bool) -> Vec<(CellKey, Known)> {
        let always = CellState::Whole { since: Frame(0) };
        let Some(m) = &self.0 else { return vec![(*cell, Known { state: always, within })] };
        let mut out = Vec::new();
        let own = m.at(cell).or_else(|| m.outer(cell).map(|(_, k)| k).filter(|k| k.within));
        match own {
            Some(k) => {
                out.extend(k.state.is_here().then_some((*cell, Known { within: within && k.within, ..k })));
                if k.within {
                    return out;
                }
            }
            None if cell.level >= m.from => out.push((*cell, Known { state: always, within: false })),
            None => {}
        }
        if within {
            out.extend(m.inside(cell).filter(|(_, k)| k.state.is_here()));
        }
        out
    }

    /// Sets what is known of `cell`, and with [`Known::within`] of all in it. In a whole world, nothing, and nor of a level that is always here: whatever
    /// somebody else sends mustn't end the game.
    ///
    /// # Panics
    /// With debug assertions, for a level that is always here: whoever calls this leaves those out.
    pub fn set(&mut self, cell: CellKey, known: Known) {
        self.change(cell, Some(known), known.within);
    }

    /// Takes `cell` out: it is missing from here on. With `within`, so is all in it; else that stays as it was. One of a level that is always here
    /// can't be missing, so there it does nothing.
    ///
    /// # Panics
    /// As [`Self::set`].
    pub fn forget(&mut self, cell: CellKey, within: bool) {
        self.change(cell, None, within);
    }

    fn change(&mut self, cell: CellKey, known: Option<Known>, within: bool) {
        let Some(m) = &mut self.0 else { return };
        let is_small = cell.level < m.from;
        debug_assert!(is_small, "every cell of level {} is here", cell.level);
        if is_small {
            Arc::make_mut(m).change(cell, known, within);
        }
    }

    /// This map with every cell of `least` and larger ones that the box from `lo` to `hi` meets, as [`Self::around_from`] asks for them: those that are missing count as here since `at`. For the
    /// moment in which a verdict asks for them, by whoever sees to it that what lies there comes in.
    pub fn with_around(&self, lo: Pos, hi: Pos, least: i32, at: Frame) -> Here {
        let mut out = self.clone();
        for level in least..=MAX_LEVEL {
            let Some(edge) = cell_size(level) else { break };
            let reach = Offset([edge * REACHES_OUT; 3]);
            let (lo, hi) = (lo.checked_sub(reach).unwrap_or(lo), hi.checked_add(reach).unwrap_or(hi));
            let (Some(from), Some(to)) = (lo.cell(level), hi.cell(level)) else { continue };
            for x in from.c[0]..=to.c[0] {
                for y in from.c[1]..=to.c[1] {
                    for z in from.c[2]..=to.c[2] {
                        let cell = CellKey { level, c: [x, y, z] };
                        if !out.has(&cell) {
                            out.set(cell, Known { state: CellState::Whole { since: at }, within: false });
                        }
                    }
                }
            }
        }
        out
    }

    /// Whether any smaller cell in `cube` is on its way.
    pub fn is_coming_in(&self, cube: &CellKey) -> bool {
        self.0.as_ref().is_some_and(|m| m.inside(cube).any(|(_, k)| k.state == CellState::Coming))
    }

    /// Those of the cells on their way that something in the box from `lo` to `hi` may meet something of.
    pub fn coming_around(&self, lo: Pos, hi: Pos) -> BTreeSet<CellKey> {
        let all = self.coming();
        let (mut out, mut rest) = (BTreeSet::new(), &all[..]);
        // They are in order, first by level. Everything that moves looks around in each step, and there may be ten thousand.
        while let Some(level) = rest.first().map(|c| c.level) {
            let (of, after) = rest.split_at(rest.partition_point(|c| c.level <= level));
            rest = after;
            let Some(edge) = cell_size(level) else { continue };
            let further = Offset([edge * REACHES_OUT; 3]);
            // At the end of the space there is nothing further out.
            let (lo, hi) = (lo.checked_sub(further).unwrap_or(lo), hi.checked_add(further).unwrap_or(hi));
            let (Some(from), Some(to)) = (lo.cell(level), hi.cell(level)) else { continue };
            let first = of.partition_point(|c| c.c[0] < from.c[0]);
            let near = of[first..].iter().take_while(|c| c.c[0] <= to.c[0]);
            out.extend(near.filter(|c| (1..3).all(|a| (from.c[a]..=to.c[a]).contains(&c.c[a]))).copied());
        }
        out
    }

    /// Whether `cube` is here only as one of those [beyond](Self::with_beyond), so that [`Self::entries`] doesn't name it.
    pub fn is_beyond(&self, cube: &CellKey) -> bool {
        self.0.as_ref().is_some_and(|m| m.is_beyond(cube))
    }

    /// Those of them that the box from `lo` to `hi` meets, and that a thing which reaches into it may lie in.
    pub fn beyond_in(&self, lo: Pos, hi: Pos) -> Vec<CellKey> {
        self.0.as_ref().map(|m| m.beyond_in(&lo, &hi)).unwrap_or_default()
    }

    /// Whether there are any such cubes.
    pub fn has_beyond(&self) -> bool {
        self.0.as_ref().is_some_and(|m| m.beyond.is_some())
    }

    /// The map's own entries, by level and then by place. Not those far around everything ([`Self::with_beyond`]), in which
    /// something may lie by now: whoever goes through what lies here takes [`World::known_cells`].
    pub fn entries(&self) -> impl Iterator<Item = (CellKey, Known)> + '_ {
        self.0.iter().flat_map(|m| m.cells.iter().map(|(&c, &k)| (c, k)))
    }

    /// Those of [`Self::entries`] of `level` from `lo` to `hi`, both among them. It costs what lies between these, and not what is known anywhere else.
    pub fn entries_in(&self, level: i32, lo: [i128; 3], hi: [i128; 3]) -> impl Iterator<Item = CellKey> + '_ {
        let within = move |c: &CellKey| (0..3).all(|i| (lo[i]..=hi[i]).contains(&c.c[i]));
        self.0.iter().flat_map(move |m| m.rows(level, lo, hi)).filter(within)
    }

    /// One of these cells of `level`, which is below [`Self::all_from`], of which nothing is known ([`Self::known`]); `None` if there is none. It costs what is known among them at most, and
    /// not how many they are.
    pub fn first_unknown(&self, level: i32, lo: [i128; 3], hi: [i128; 3]) -> Option<CellKey> {
        let m = self.0.as_ref()?;
        // From the smallest cubes on of which the box meets two along each axis at most.
        let far = |up: i32| (0..3).any(|i| (hi[i] >> up) - (lo[i] >> up) > 1);
        let up = (0..m.from - level).find(|up| !far(*up)).unwrap_or(m.from - 1 - level);
        let along = |i: usize| lo[i] >> up..=hi[i] >> up;
        let tops = along(0).flat_map(|x| along(1).flat_map(move |y| along(2).map(move |z| [x, y, z])));
        let mut tops = tops.map(|c| CellKey { level: level + up, c });
        tops.find_map(
            |c| if self.known(&c).is_some_and(|k| k.within) { None } else { m.unknown_in(&c, level, &lo, &hi) },
        )
    }
}

/// Whether somebody may lack a part of a domain that has a range, so that no edit can rest on all that hangs below something. Not since every
/// player holds the whole domain (the user, 2026-12-25; `docs/spec/world-model.md` 3.5c): so an edit counts from any distance, everybody
/// gets it, and what it moves, copies or deletes takes along all that hangs below, as in a domain without a range. Hands still act only
/// where their player is in range.
///
/// The code for the other way stays, and is reached by nobody: the tag `regions-parts/all` has it as it was used.
pub const SOME_LACK_PARTS: bool = false;

impl World {
    /// What of this world is here.
    pub fn here(&self) -> &Here {
        &self.here
    }

    /// Sets what of it is here. It moves no object: whoever takes some out or puts some in says so here.
    pub fn set_here(&mut self, here: Here) {
        self.here = here;
    }

    /// Whether `id` is here, gone, or neither for all this machine knows. For callers outside a step, who note no read.
    pub fn find(&self, id: ObjectId) -> Found {
        if self.store.unrecorded(|| self.store.exists(id)) {
            Found::Here
        } else if let Some(stone) = self.tombstones.get(&id) {
            Found::Gone { by: stone.by }
        } else if let Some(trace) = self.tombstones.trace(&id) {
            Found::Gone { by: trace.by }
        } else if let Some((by, _)) = self.old.along.get(&id) {
            Found::Gone { by: *by }
        } else if self.here.0.as_ref().is_none_or(|m| m.never.contains(&id)) {
            Found::Never
        } else {
            Found::NotHere
        }
    }

    /// Whether nothing of the domain is missing here: there is no map that could say so, or it says only what is right by now
    /// ([`World::hold_all`]). To be asked instead of [`Here::is_all`] by whoever means what is here and not the map.
    pub fn has_everything(&self) -> bool {
        self.here.is_all() || self.holds_all().is_some()
    }

    /// Whether the children of `parent` that are here are all it has. In a part of a world that is sure of an object without the
    /// mark ([`crate::together`]): all there is below it comes with it. With the mark, nobody knows what else hangs there, unless it
    /// can move or lies in a folder: then all of that comes along, and the mark is from before. Where everything is here ([`Self::has_everything`]) so
    /// is all below anything, however old some of it is.
    pub fn children_whole(&self, parent: ObjectId) -> bool {
        self.holds_all().is_some()
            || self.here.0.as_ref().is_none_or(|m| m.closed.contains(&parent))
            || self.brings_all_below(parent)
    }

    /// Whether all there is below `x` comes along with it, so that whoever has `x` has it all: nothing below it ever came by itself,
    /// or it can move or lies in a folder, and the mark is from before. By the state alone, whatever is here.
    pub(crate) fn brings_all_below(&self, x: ObjectId) -> bool {
        !self.may_have_more(x) || crate::together::brings_all(&self.store, x)
    }

    /// Whether others that may lie anywhere hang below `x`, or did: nobody knows who has one of them.
    pub fn only_groups(&self, x: ObjectId) -> bool {
        // The mark went with it if it was deleted, and everybody's table says that it was.
        self.freed().contains_key(&x) || self.store.unrecorded(|| self.may_have_more(x))
    }

    /// (D2) The cells in which an action with this payload acts, by where things are in this state: those of what it is about. `None`
    /// if everybody needs it, or something of it isn't here or lies nowhere: then it names no places.
    pub fn acts_in(&self, class: Class, payload: &[u8]) -> Option<BTreeSet<CellKey>> {
        let About { named, .. } = about(class, payload).filter(|a| !a.counts_everywhere)?;
        if named.is_empty() || named.iter().any(|x| self.only_groups(*x)) {
            return None;
        }
        let places = self.places();
        named.into_iter().map(|x| places.cell(x)).collect()
    }

    /// [`Self::acts_in`] for an edit that `draft`'s author is about to sign: also the cells where it puts and makes things, as far as this
    /// machine can tell, and where what it copies is. Whoever has only one of those has to learn that it is there. `None`, so for everybody,
    /// where everybody holds all of it ([`SOME_LACK_PARTS`]): where nobody is, only edits change anything, and each works them out.
    pub fn edit_acts_in(&self, draft: &crate::apply::Draft, payload: &[u8]) -> Option<BTreeSet<CellKey>> {
        if !SOME_LACK_PARTS {
            return None;
        }
        let About { named, takes, .. } = about(Class::Edit, payload)?;
        // What it only makes, below nothing, everybody can judge, and gets.
        if named.is_empty() && takes.is_empty() || named.iter().any(|x| self.only_groups(*x)) {
            return None;
        }
        let places = self.places();
        let mut out = named.iter().chain(&takes).map(|x| places.cell(*x)).collect::<Option<BTreeSet<_>>>()?;
        let tx = crate::branch::decode_payload(payload)?;
        let (outcome, after) = self.dry_run_draft_state(self.store.frame(), draft, &tx);
        if let Outcome::Applied { created, .. } = outcome {
            let places = after.places();
            out.extend(named.iter().chain(&created).filter_map(|x| places.cell(*x)));
        } else {
            // Refused as things are here now, it may count at its frame.
            let puts = |x: &ObjectId| does(payload, *x).puts.zip(places.cell(*x)).and_then(|(to, c)| to.cell(c.level));
            out.extend(named.iter().filter_map(puts));
        }
        Some(out)
    }

    /// `f`, which applies an entry at `frame` that may change what `names` gives, in a part of a world too: if it asked for anything that isn't here and isn't
    /// proven gone, it has no verdict here and changes nothing, but opens what it may have changed. So does one whose verdict
    /// rests on something open, which counts here all the same. In a whole world it is `f` alone.
    ///
    /// Where somebody may lack a part of the world ([`SOME_LACK_PARTS`]), an edit that asks for all below something that may have more is refused, by
    /// whoever has all of it too ([`Reason::MoreBelow`]; @engine-architect): there is often nobody who has, and nobody can prove
    /// that a list is whole. So this looks at what was asked for, and not at which kind of edit it is. Else it counts only where
    /// its author is in range ([`crate::too_far`]).
    pub(crate) fn judged(
        &mut self,
        frame: Frame,
        names: impl FnOnce() -> BTreeSet<ObjectId>,
        what: Judge<'_>,
        f: impl FnOnce(&mut World) -> (Outcome, Footprint),
    ) -> (Outcome, Footprint) {
        let is_edit = matches!(what, Judge::Edit { .. });
        let (traced, by) = match what {
            Judge::Edit { traced, by, touches } => {
                (traced, (SOME_LACK_PARTS && self.in_parts()).then(|| (by, touches())))
            }
            Judge::Input(traced) => (traced, None),
        };
        let traced = traced.filter(|_| self.in_parts());
        if self.here.is_all() && by.is_none() {
            let done = f(self);
            if let Some(entry) = traced {
                self.note_happened(frame, &names(), entry, matches!(done.0, Outcome::Applied { .. }));
            }
            return done;
        }
        let before = self.clone_recording();
        self.store.note_missed(true);
        let mut done = f(self);
        let missed = self.store.take_missed();
        let mut needs = before.needs(&missed);
        // Nobody ever has such a list: once the rest is here, the edit is refused for it.
        let never = |n: &Needs| matches!(n, Needs::ChildrenOf(x) if before.store.exists(*x));
        if by.is_some() && needs.iter().any(|n| !never(n)) {
            needs.retain(|n| !never(n));
        }
        let (grown, unsure) = self.resized_alone(&before, &done.1);
        // Whoever has just a loose thing on it may never meet somebody who has the rest, so where everybody has only a part, what is
        // sure without that counts, and which cell the thing itself lies in is a guess.
        let waits = !self.in_parts();
        needs.extend(unsure.iter().filter(|_| waits).map(|&t| Needs::ChildrenOf(t)));
        // An object that isn't here may have been what led there. With it, everybody asks the same up to the first of these.
        let more_below = by.is_some()
            && !needs.iter().any(|n| matches!(n, Needs::Object(_)))
            && missed.rest.is_empty()
            && before.asks_for_more(&missed, self, &done.1);
        // What is here only as it was may be otherwise where it really is. Its newest state is wanted, by everybody who gets here.
        let mut old = before.rests_on_old(&missed, frame);
        if is_edit && !old.is_empty() && done.1.reparented.is_empty() {
            // A mere group that it only came by, on the way up from what it is about: whatever hangs on that rests on where the group is with every step and is no guess for it, so nor is what an
            // edit did to it. What somebody does to such a group goes to everybody. With everything below one group in the middle of a home, each edit far away from there was a guess until
            // whoever stood there had their say, and all since was stepped again (case 32). Not if it took something from one place in the tree to another: where that lies follows
            // from both. Nor if it asked what hangs on the group.
            let wrote = done.1.changed();
            old.retain(|x| {
                missed.lists.contains(x) || wrote.contains(x) || !crate::together::mere_group(&before.store, *x)
            });
        }
        let mut guessed = before.rests_on_guess(&missed) || !old.is_empty();
        // If that is all that makes it one, it ends with what it went by.
        let leans_on = before.leans_by(&missed, &old, frame);
        // Whether its author is near enough follows from where something is that may be elsewhere.
        let mut near_enough = true;
        let mut refused = more_below.then_some(Reason::MoreBelow);
        if let Some((who, t)) = by.as_ref().filter(|_| refused.is_none()) {
            let after = match &done.0 {
                Outcome::Applied { .. } if needs.is_empty() => Some((&*self, &done.1.created[..])),
                _ => None,
            };
            match before.reaches(who, t, after) {
                // Whatever else it takes: somebody who has all of it says the same. A refusal of another kind stands.
                Reaches::Past(object) if after.is_some() || !needs.is_empty() => {
                    refused = Some(Reason::TooFar { object });
                    guessed = false;
                }
                Reaches::Guess => (guessed, near_enough) = (true, false),
                Reaches::Past(_) | Reaches::Within => {}
            }
        }
        if refused.is_some() {
            needs.clear();
        }
        let known = needs.is_empty();
        if !known || refused.is_some() {
            // Every entry of a frame counts, and every push, whatever became of it.
            let mut inputs = before.inputs.clone();
            if inputs.pushes != self.inputs.pushes {
                Arc::make_mut(&mut inputs).pushes = self.inputs.pushes.clone();
            }
            *self = World { input_seq: self.input_seq, inputs, ..before.clone_recording() };
            let said = match refused {
                Some(reason) => Outcome::Refused { op: None, reason },
                None => Outcome::NotHere { needs },
            };
            done = (said, Footprint::default());
        } else {
            if !grown.is_empty() {
                let open = Arc::make_mut(&mut self.open);
                grown.keys().for_each(|t| _ = open.sizes.remove(t));
                Arc::make_mut(&mut self.alone).extend(grown);
            }
            if !unsure.is_empty() {
                let places = before.places();
                self.open_cells(unsure.iter().filter_map(|&t| places.cell(t)).collect(), frame);
                // Not the thing: its rows are what everybody has, and else whatever is done to the box on it were a guess, too.
                self.guess_sizes(unsure, frame);
            }
        }
        let mut named = if !known || guessed || traced.is_some() { names() } else { BTreeSet::new() };
        // Without a verdict there is nothing to note: whoever has one tells it with the things' real state.
        if let Some(entry) = traced.filter(|_| known) {
            self.note_happened(frame, &named, entry, matches!(done.0, Outcome::Applied { .. }));
        }
        if traced.is_some() && is_edit {
            // What moves along with it, and how large and where a thing is, goes by all of it.
            let mut whole = done.1.changed();
            whole.extend(by.iter().flat_map(|(_, t)| t.all()));
            self.note_edit(&before, &missed, &named, &done.1, whole);
        }
        if !known || guessed {
            // What it named and what it did, where that was before it, and what it made or brought back where that is.
            let mut changed = done.1.changed();
            let its_own = || before.only_of_what_flew_off(&missed, named.union(&changed).copied().collect());
            if known && near_enough && old.is_empty() && done.1.only_wrote() && its_own() {
                return done;
            }
            self.note_went_by(&before, &old);
            let mut marks = before.mark_cells_of(named.union(&changed));
            if !old.is_empty() {
                // A copy that stays one needs no mark: whoever reads it knows what it is. But a box that was taken off a cart which somebody else drives lies
                // where it was put by the cart's old place, and nothing there says that it is a guess.
                let places = self.places();
                let stays = |x: &ObjectId| before.is_copy(*x) && places.cell(*x).is_none_or(|c| before.is_old(&c));
                marks.retain(|c| !before.is_old(c));
                named.retain(|x| !stays(x));
                changed.retain(|x| !stays(x));
            }
            // What somebody does with every step where they are, as moving their own body, only changes what is a copy here before and after. Nothing here goes by that, and it comes with what
            // they say of their place anyway: wished for each time, it would be fetched for as long as they are there. An edit is seen by whoever made it, wherever they are.
            if is_edit || !known || !named.is_empty() || !changed.is_empty() || !marks.is_empty() {
                // Of where that was before the edit: it may have deleted or moved it.
                let lay = before.places();
                self.want_newest_in(old.iter().filter_map(|x| lay.cell(*x)), frame);
            }
            if !known {
                // Something may have been hung there that comes by itself, and marked all of these.
                self.mark_open_in(before.unmarked_above(&named), frame, &before.places());
            }
            changed.extend(named);
            // Nobody says of a mark by itself that it is right.
            let leans_on = leans_on.filter(|_| known && near_enough && marks.is_empty());
            self.open_cells(marks, frame);
            if traced.is_some() && is_edit {
                self.note_marked(changed.clone(), leans_on.as_ref());
            }
            let changed = before.with_below(changed);
            self.mark_open_in(changed.clone(), frame, &before.places());
            let made: Vec<ObjectId> = done.1.created.iter().copied().filter(|x| self.find(*x) == Found::Here).collect();
            self.mark_open(made.iter().copied(), frame);
            if let Some(on) = leans_on {
                self.lean((&before.open, &before.old.leans), changed.into_iter().chain(made).collect(), &on);
            }
        }
        done
    }

    /// The things that are here [`Self::alone`] and of which `did` changed how large what is here of them is, since `before`. Those
    /// that are larger than all of it was, with their new level: that is the whole thing's. And those of which what was the largest
    /// here got smaller or went: whether something elsewhere is as large, only others can tell. While that is larger than all there
    /// is here, nothing changes, unless how large it is was a guess before. That it was moved, turned or scaled has no verdict
    /// anyway: its other parts would move along. Not one that went, or was brought anew: then it has no others. It costs what
    /// was changed.
    fn resized_alone(&self, before: &World, did: &Footprint) -> (BTreeMap<ObjectId, i32>, BTreeSet<ObjectId>) {
        let (mut grown, mut unsure) = (BTreeMap::new(), BTreeSet::new());
        if before.alone.is_empty() {
            return (grown, unsure);
        }
        let (was, is) = (before.places(), self.places());
        let of = |x: ObjectId| [was.home(x), is.home(x)].into_iter().flatten().filter_map(|h| h.thing);
        let things: BTreeSet<ObjectId> = did.changed().into_iter().flat_map(of).collect();
        for t in things {
            let Some(&real) = before.alone.get(&t) else { continue };
            if self.find(t) != Found::Here || did.brought.contains(&t) {
                continue;
            }
            match (was.level_here(t), is.level_here(t)) {
                (a, b) if a == b => {}
                (_, Some(b)) if b >= real => _ = grown.insert(t, b),
                (Some(a), Some(_)) if a < real && !before.open.sizes.contains_key(&t) => {}
                _ => _ = unsure.insert(t),
            }
        }
        (grown, unsure)
    }

    /// Whether an edit of this state that made `after` and `did` asked for all below something of which only a part comes along.
    /// How large such a thing is counts as that: some have it without its other parts ([`Self::alone`]), and couldn't tell which cell
    /// it lies in then. But not where a delete let go of something and wrote no row of it: everybody has what that goes by. Nor of
    /// something that was brought, below which there is nothing else now.
    fn asks_for_more(&self, missed: &Missed, after: &World, did: &Footprint) -> bool {
        let live = |x: &ObjectId| self.store.exists(*x) && !self.brings_all_below(*x);
        if missed.lists.iter().any(live) {
            return true;
        }
        let changed: Vec<ObjectId> =
            did.changed().into_iter().filter(|x| live(x) && !did.brought.contains(x)).collect();
        let written = |x: ObjectId| did.rows.iter().any(|r| r.0 == x);
        let changed: Vec<ObjectId> = changed.into_iter().filter(|&x| !missed.is_aside(x) || written(x)).collect();
        if changed.is_empty() {
            return false;
        }
        // Each once: they follow each other's rows.
        let (was, is) = (self.places(), after.places());
        changed.into_iter().any(|x| own_level(&self.store, &was, x) != own_level(&after.store, &is, x))
    }

    /// A scripts' step made this state of `start` and wrote `wrote`. Where something of a thing isn't here, and the step changed what
    /// belongs to it or how large it is, only others can tell which cell it lies in now: so it is a guess from `frame` on, with all
    /// below it, and so are the cell it lay in and those it may lie in by now ([`largest_by_now`]). Of a mere group that became something it
    /// is the one worked out here alone: what hangs on it may be anywhere. That it was only moved is none: how large it is comes
    /// along with it ([`Self::alone`]). An edit that does any of this has no verdict, or is refused.
    /// Where everything is here it is a guess only if some of what hangs below is old, whose newest state is wanted then.
    ///
    /// It costs what was written, and nothing in a world that is here whole.
    pub(crate) fn guess_what_scripts_did(&mut self, start: &SimStore, wrote: BTreeSet<ObjectId>, frame: Frame) {
        if self.here.is_all() {
            return;
        }
        let before = World { store: start.clone(), ..self.clone() };
        let s = &self.store;
        let (was_in, is_in) = (before.places(), self.places());
        let turned: BTreeSet<ObjectId> = self.turned_since(start).into_iter().collect();
        let transform = |s: &SimStore, x: ObjectId| s.get::<Transform>(x).copied();
        let unsure = |x: &ObjectId| {
            if !start.exists(*x) || !s.exists(*x) || before.brings_all_below(*x) {
                return false;
            }
            let (was, is) = (transform(start, *x), transform(s, *x));
            let scaled = was.map(|t| t.scale) != is.map(|t| t.scale);
            // What else hangs on a part of something that was moved within it reaches elsewhere now.
            let part = || was_in.home(*x).and_then(|h| h.thing).is_some_and(|t| t != *x);
            turned.contains(x)
                || scaled
                || was != is && part()
                || own_level(start, &was_in, *x) != own_level(s, &is_in, *x)
        };
        let mut tops: BTreeSet<ObjectId> = wrote.iter().chain(&turned).copied().filter(unsure).collect();
        let mut old: BTreeSet<ObjectId> = BTreeSet::new();
        if before.has_everything() {
            tops.retain(|&x| {
                let below = before.with_below([x].into()).into_iter().filter(|x| before.is_old_thing(*x));
                let below: Vec<ObjectId> = below.collect();
                old.extend(&below);
                !below.is_empty()
            });
        }
        if tops.is_empty() {
            return;
        }
        let mut moved: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
        for &x in &tops {
            if let Some(t) = is_in.home(x).and_then(|h| h.thing) {
                moved.entry(t).or_default().push(x);
            }
        }
        let mut all = self.with_below(tops);
        let mut cells: BTreeSet<CellKey> = all.iter().filter_map(|&x| is_in.cell(x)).collect();
        if !old.is_empty() {
            // A copy that stays one needs no mark, as after an edit ([`Self::judged`]).
            all.retain(|x| !old.contains(x) || is_in.cell(*x).is_some_and(|c| !before.is_old(&c)));
            cells.retain(|c| !before.is_old(c));
        }
        let mut sizes: BTreeMap<ObjectId, i32> = BTreeMap::new();
        for &t in all.iter().chain(moved.keys()).filter(|t| self.alone.contains_key(t)) {
            let of_it = moved.get(&t).map_or(&[][..], Vec::as_slice);
            sizes.extend(largest_by_now((start, &was_in), (s, &is_in), t, of_it).map(|level| (t, level)));
        }
        let was = (Arc::clone(&self.open), self.leaning_by());
        self.mark_open_in(all.clone(), frame, &was_in);
        if before.has_everything() {
            // It ends with what is old, and the things' own marks say which cells are a guess: one of a cell alone would never end.
            self.lean((&was.0, &was.1), all, &before.goes_by(old.iter().copied(), frame));
            self.want_newest_in(old.iter().filter_map(|x| was_in.cell(*x)), frame);
        } else {
            self.open_cells(cells, frame);
        }
        if !sizes.is_empty() {
            let of = sizes.keys().copied().collect();
            Arc::make_mut(&mut self.alone).extend(sizes);
            self.guess_sizes(of, frame);
        }
    }

    /// What is above those of `ids` that are here and has no mark, up to the first that has: the parts of one thing at most.
    fn unmarked_above(&self, ids: &BTreeSet<ObjectId>) -> BTreeSet<ObjectId> {
        let s = &self.store;
        s.unrecorded(|| {
            let mut out = BTreeSet::new();
            for &x in ids.iter().filter(|x| s.exists(**x)) {
                let above = std::iter::successors(s.parent(x), |&a| s.parent(a));
                out.extend(above.take_while(|&a| !self.may_have_more(a)));
            }
            out
        })
    }

    /// Whether something that was asked for in this state is a guess: an open thing, or one that is gone here and may not be.
    fn rests_on_guess(&self, missed: &Missed) -> bool {
        if self.open.is_empty() {
            return false;
        }
        missed.read.iter().any(|x| self.open.things.contains_key(x))
            || missed.objects.iter().any(|x| self.may_not_be_gone(x))
    }

    /// What an edit that asked for `missed` in this state leans on, `old` among that: `None` if it went by a guess that is one for another reason.
    fn leans_by(&self, missed: &Missed, old: &[ObjectId], at: Frame) -> Option<LeansOn> {
        if missed.objects.iter().any(|x| self.may_not_be_gone(x)) {
            return None;
        }
        let mut on = self.all_lean_on(missed.read.iter().filter(|x| self.open.things.contains_key(x)))?;
        if !old.is_empty() {
            on.join(&self.goes_by(old.iter().copied(), at));
        }
        Some(on)
    }

    fn may_not_be_gone(&self, x: &ObjectId) -> bool {
        let cell = self.went_from(*x);
        matches!(self.find(*x), Found::Gone { .. })
            && (self.open.things.contains_key(x) || cell.is_some_and(|c| self.open.cells.contains_key(&c)))
    }

    /// Whether every guess that was asked for in this state, and all of `ids` with everything below, are parts of one thing that is a guess only
    /// for a place that isn't here ([`crate::open::Open::away`]). Then what somebody does to it is as right as the thing is, and no reason of
    /// its own: once the place is here, both are certain. Two things needn't ever have been near each other, so between them it is one. But a player's
    /// hands are always where their body is ([`Self::body_with`]).
    ///
    /// What a row merely links to doesn't count: today that's a material or a script's own field. If a row ever joins two things, as a hinge
    /// would, its other end has to be among `ids`.
    fn only_of_what_flew_off(&self, missed: &Missed, ids: BTreeSet<ObjectId>) -> bool {
        if self.open.away.is_empty() || missed.objects.iter().any(|x| self.may_not_be_gone(x)) {
            return false;
        }
        let mut all = self.with_below(ids);
        all.extend(missed.read.iter().filter(|x| self.open.things.contains_key(x)));
        let places = self.places();
        let things: Option<BTreeSet<ObjectId>> = (all.iter())
            .map(|x| Some(self.body_with(places.home(*x)?.thing.filter(|_| self.open.away.contains(x))?)))
            .collect();
        things.is_some_and(|t| t.len() == 1)
    }

    /// The player's body that `x` is a hand on, else `x` itself: a hand is a thing of its own, but it goes wherever the body goes, and nobody but
    /// that player moves either.
    pub fn body_with(&self, x: ObjectId) -> ObjectId {
        let s = &self.store;
        s.unrecorded(|| {
            let (hand, on) = (s.get::<Hand>(x)?, s.parent(x)?);
            s.get::<Player>(on).filter(|p| p.owner == hand.owner).map(|_| on)
        })
        .unwrap_or(x)
    }

    /// What of `missed`, asked for in this state, may be elsewhere.
    fn needs(&self, missed: &Missed) -> Vec<Needs> {
        let objects = missed.objects.iter().filter(|&&id| self.find(id) == Found::NotHere).map(|&id| Needs::Object(id));
        let lists = missed.lists.iter().filter(|&&id| self.store.exists(id) && !self.children_whole(id));
        objects.chain(lists.chain(&missed.rest).map(|&id| Needs::ChildrenOf(id))).collect()
    }
}

/// The largest level of cells that `t`, a thing of which not all is here, can call for now, by what it called for some time ago (`was`).
/// None of its parts was farther from it than a cell of its size then allows. Those on a part in `moved`, which was moved or
/// scaled within it, went along with that one. `None` if it is no thing.
fn largest_by_now(
    (was, was_in): (&SimStore, &Places),
    (is, is_in): (&SimStore, &Places),
    t: ObjectId,
    moved: &[ObjectId],
) -> Option<i32> {
    let low = is_in.level_here(t)?;
    let real = was_in.cell(t).map_or(low, |c| c.level);
    // The other way round than a level follows from a size ([`level_of`]): the largest that calls for this one.
    let size = cell_size(real).map_or(f64::INFINITY, |wide| wide / CELLS_PER_SIZE);
    let mut high = low.max(real);
    for &x in moved.iter().chain([&t]) {
        let pose = |s: &SimStore| Some((s.world_transform(x)?, s.world_transform(t)?.pos));
        let (Some((a, from)), Some((b, to))) = (pose(was), pose(is)) else { continue };
        let larger = (0..3).map(|i| f64::from(b.scale[i].abs()) / f64::from(a.scale[i].abs())).fold(0.0, f64::max);
        let reach = (size + (a.pos - from).length()) * larger + (b.pos - to).length();
        high = high.max(level_of(reach).unwrap_or(low));
    }
    Some(high)
}

impl World {
    /// `cells` just came in, each with everything in it. A thing of which not all is here, and that would lie in one of them by the level
    /// known of it, isn't among what came: so it has another size by now. Others changed parts of it that aren't here
    /// (@chunks-reviewer). It lies in some cell that isn't here, or all of it would be, so it counts in the largest of those from here on,
    /// and how large it is is a guess. It costs what is here [`Self::alone`].
    ///
    /// To be called once they are in and the map says so; [`Self::close_cells`] does.
    pub fn sizes_were_wrong(&mut self, cells: &BTreeMap<CellKey, bool>) {
        let wrong = self.partly_in(cells);
        if wrong.is_empty() {
            return;
        }
        let places = self.places();
        let mut elsewhere = BTreeMap::new();
        for t in wrong {
            let Some((at, low)) = places.thing(t).and_then(|x| Some((x.at?.pos, places.level_here(t)?))) else {
                continue;
            };
            if places.cell(t).is_some_and(|c| self.here.has(&c)) {
                let cell = (low..=MAX_LEVEL).rev().filter_map(|l| at.cell(l)).find(|c| !self.here.has(c));
                elsewhere.extend(cell.map(|c| (t, (c, at.cell(low).unwrap_or(c)))));
            }
        }
        if !elsewhere.is_empty() {
            Arc::make_mut(&mut self.alone).extend(elsewhere.iter().map(|(t, (c, _))| (*t, c.level)));
            let since = self.store.frame();
            let open = Arc::make_mut(&mut self.open);
            // The cells that are here are right as they are: it is in none of them.
            open.sizes.extend(elsewhere.iter().map(|(t, (_, at))| (*t, Size { since, at: *at })));
            self.open_cells(elsewhere.into_values().map(|(c, _)| c).collect(), since);
        }
    }

    /// The things that are here [`Self::alone`] and lie in one of `cells`, by the level known of them.
    pub fn partly_in(&self, cells: &BTreeMap<CellKey, bool>) -> Vec<ObjectId> {
        if self.alone.is_empty() {
            return Vec::new();
        }
        let places = self.places();
        self.alone.keys().copied().filter(|&t| places.cell(t).is_some_and(|c| covers(cells, &c))).collect()
    }
}

/// The levels of cells that `x` itself calls for, by its reach and by its row.
fn own_level(s: &SimStore, places: &Places, x: ObjectId) -> (Option<i32>, Option<Option<i32>>) {
    (places.reach(x), s.get::<SimSize>(x).map(|z| level_of(z.counts_as())))
}

/// What [`World::judged`] judges, with the entry, if what it did to the things it names is to be kept ([`crate::happened`]).
#[derive(Clone, Copy)]
pub(crate) enum Judge<'a> {
    Edit { traced: Option<EntryRef>, by: MemberKey, touches: &'a dyn Fn() -> Touches },
    Input(Option<EntryRef>),
}

impl World {
    /// The objects here that `entry` may have changed on a machine that has all it takes: what it names that is here, with
    /// everything below that, which moves along. After an outcome of [`Outcome::NotHere`] these are open. What the entry would
    /// have made isn't among them: this machine can't know of it, and is told by one that can.
    pub fn may_change(&self, entry: &SignedEntry) -> BTreeSet<ObjectId> {
        self.with_below(named_by(entry))
    }

    /// Those of `ids` that are here, with everything below them that is.
    pub(crate) fn with_below(&self, ids: BTreeSet<ObjectId>) -> BTreeSet<ObjectId> {
        let s = &self.store;
        s.unrecorded(|| ids.into_iter().filter(|&x| s.exists(x)).flat_map(|x| s.subtree(x)).collect())
    }
}

/// The objects that an edit's or an input's payload may change, by their names in it.
pub fn named_by(entry: &SignedEntry) -> BTreeSet<ObjectId> {
    let mut out = BTreeSet::new();
    match entry.entry.class {
        Class::Edit => {
            if let Some((tx, _)) = crate::branch::decode_edit(entry) {
                out = tx.changes();
            }
        }
        Class::Input => {
            out.extend(crate::Input::decode(&entry.entry.payload).iter().flat_map(crate::Input::named_objects))
        }
        Class::Governance | Class::Protocol => {}
    }
    out
}

/// What an action is about, for whoever decides whom it goes to (3.5b).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    /// The objects it may change, or put something under.
    pub named: BTreeSet<ObjectId>,
    /// What it takes besides: the source of a copy. Whoever lacks that can't work out what it makes.
    pub takes: BTreeSet<ObjectId>,
    /// Everybody needs it all the same: how much of something its author has used follows from all of these, wherever they were, and
    /// decides about their next one; or it is a player's name.
    pub counts_everywhere: bool,
}

/// What an entry with this payload is about. `None` for what everybody needs, wherever they are: who is where and who belongs to the domain, what
/// changes a script, and what makes no sense.
pub fn about(class: Class, payload: &[u8]) -> Option<About> {
    let mut out = About::default();
    match class {
        Class::Edit => {
            let tx = crate::branch::decode_payload(payload)?;
            for op in &tx.ops {
                if op.is_of_scripts() {
                    return None;
                }
                if let Op::Copy { source: Target::Existing(x), .. } = op {
                    out.takes.insert(*x);
                }
            }
            out.named = tx.changes();
        }
        Class::Input => match crate::Input::decode(payload)? {
            crate::Input::Present { .. }
            | crate::Input::Gone(_)
            | crate::Input::Started(_)
            | crate::Input::Stands(_)
            | crate::Input::Agrees(_)
            | crate::Input::Calls(_)
            | crate::Input::Arrive(crate::arrive::Arrive::Anew { .. })
            | crate::Input::Invite { .. }
            | crate::Input::Uninvite { .. }
            // It names nothing: what its maker made goes wherever it is.
            | crate::Input::Clear { .. } => return None,
            i => {
                // Its author's pushes of the last second are one sum. And everybody makes the body of whoever comes in, wherever they are: its name comes once and belongs to it, and who is there is
                // listed by it everywhere (case 27: whoever was far away as somebody gave their name never had it).
                out.counts_everywhere = matches!(i, crate::Input::Push { .. } | crate::Input::SetName { .. });
                out.named.extend(i.named_objects());
            }
        },
        Class::Governance | Class::Protocol => return None,
    }
    Some(out)
}

/// What an edit may do to one object.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Does {
    /// It changes it, or puts something under it.
    pub changes: bool,
    pub deletes: bool,
    /// It makes others from it.
    pub copies: bool,
    /// Where in the world it puts it, if it says so and the object hangs below nothing. By its last word on it.
    pub puts: Option<Pos>,
}

/// What an edit with this payload may do to `x`.
pub fn does(payload: &[u8], x: ObjectId) -> Does {
    let mut out = Does::default();
    let Some(tx) = crate::branch::decode_payload(payload) else { return out };
    for op in &tx.ops {
        op.changes(|id| out.changes |= id == x);
        match op {
            Op::Delete { id: Target::Existing(id) } if *id == x => out.deletes = true,
            Op::Copy { source: Target::Existing(id), .. } if *id == x => out.copies = true,
            Op::SetRow { id: Target::Existing(id), row }
                if *id == x && row.component == pe_sim::ComponentId::TRANSFORM && row.instance == 0 =>
            {
                let at = bytemuck::try_pod_read_unaligned::<pe_sim::Transform>(&row.bytes).ok();
                out.puts = at.and_then(|t| Some(pe_sim::WorldTransform::root(&t)?.pos));
            }
            _ => {}
        }
    }
    out
}

/// Whether this entry may take something to another cell than it was in: an edit that places, hangs up, or copies.
pub fn may_move(e: &SignedEntry) -> bool {
    if e.entry.class != Class::Edit {
        return false;
    }
    let place = pe_sim::ComponentId::TRANSFORM;
    crate::branch::decode_payload(&e.entry.payload).is_some_and(|tx| {
        tx.ops.iter().any(|op| match op {
            Op::Reparent { .. } | Op::Copy { .. } => true,
            Op::SetRow { row, .. } => row.component == place,
            Op::SetField { component, .. } | Op::SetFieldIn { component, .. } | Op::RemoveRow { component, .. } => {
                *component == place
            }
            _ => false,
        })
    })
}

/// Whether this entry takes what somebody has out of the world, wherever that is: they leave or are taken out, or an admin clears away
/// what they made. What hung on it comes loose, and no such entry names it.
pub fn takes_out(e: &SignedEntry) -> bool {
    use pe_seams::membership::GovOp;
    match e.entry.class {
        Class::Input => matches!(crate::Input::decode(&e.entry.payload), Some(crate::Input::Clear { .. })),
        Class::Edit => false,
        Class::Governance | Class::Protocol => matches!(
            GovOp::of(e),
            Some(GovOp::Leave | GovOp::Kick { .. } | GovOp::Departed { .. } | GovOp::Return { .. })
        ),
    }
}

impl World {
    /// Whether this entry only moves a body or a hand of its author's that is nowhere any more: another one than those of their newest arrival, which every world has
    /// ([`World::arrivals`]). Those may be missing here and be there for somebody else: whoever can't tell where they came in doesn't make them (@chunks-reviewer).
    pub fn moves_a_gone_body(&self, e: &SignedEntry) -> bool {
        let Some(x) = moved_by(e) else { return false };
        let Some(a) = self.arrivals().get(&e.entry.author) else { return true };
        // When a body came that came by no `Arrive`, and with it its hands, isn't known.
        let hand = |side| ObjectId::hand(e.entry.line, e.entry.author, side, a.at);
        a.at > Frame(0) && x != a.body && ![0, 1].map(hand).contains(&x)
    }

    /// What this entry is, for whoever says to the others that it lacked something here once its author is gone.
    pub fn left_is(&self, e: &SignedEntry) -> pe_seams::told::LeftIs {
        use crate::Input;
        let input = (e.entry.class == Class::Input).then(|| Input::decode(&e.entry.payload)).flatten();
        let kind = match (&input, e.entry.class) {
            (Some(Input::Move { .. }), _) => "Move",
            (Some(Input::Away { .. }), _) => "Away",
            (Some(Input::Hand { .. }), _) => "Hand",
            (Some(Input::BodyHand { .. }), _) => "BodyHand",
            (Some(Input::HandMode { .. }), _) => "HandMode",
            (Some(Input::Grab { .. }), _) => "Grab",
            (Some(Input::Release { .. }), _) => "Release",
            (Some(Input::Throw { .. }), _) => "Throw",
            (Some(Input::Push { .. }), _) => "Push",
            (Some(Input::SetName { .. }), _) => "SetName",
            (Some(Input::Publish { .. }), _) => "Publish",
            (_, Class::Edit) => "Edit",
            _ => "other",
        };
        // In a part: what they hold that isn't here has no claim here, but then taking hold of it lacked it here as well, and says so itself (`takes_along`).
        let holds = || self.claims.values().any(|c| c.member == e.entry.author);
        pe_seams::told::LeftIs {
            kind,
            moves_themselves: (moved_by(e).is_some() || kind == "SetName") && !holds(),
            takes_along: matches!(kind, "Edit" | "Grab" | "Release" | "Throw"),
        }
    }
}

/// The body or the hand that this entry moves, if it does nothing else.
fn moved_by(e: &SignedEntry) -> Option<ObjectId> {
    use crate::Input::{Away, BodyHand, Hand, HandMode, Move};
    if e.entry.class != Class::Input {
        return None;
    }
    match crate::Input::decode(&e.entry.payload)? {
        Move { body: x, .. }
        | Away { body: x }
        | Hand { hand: x, .. }
        | BodyHand { hand: x, .. }
        | HandMode { hand: x, .. } => Some(x),
        _ => None,
    }
}

fn parent(c: &CellKey) -> CellKey {
    CellKey { level: c.level + 1, c: c.c.map(|c| c >> 1) }
}

fn children(c: &CellKey) -> impl Iterator<Item = CellKey> + use<> {
    let (level, c) = (c.level - 1, c.c);
    (0..8i128).map(move |n| CellKey { level, c: [2 * c[0] + (n & 1), 2 * c[1] + (n >> 1 & 1), 2 * c[2] + (n >> 2)] })
}

impl Map {
    /// What is known of `cell` by its own entry, or because it is one of the cubes [beyond](Beyond).
    fn at(&self, cell: &CellKey) -> Option<Known> {
        let beyond = || {
            let b = self.beyond.as_ref().filter(|_| self.is_beyond(cell))?;
            Some(Known { state: CellState::Whole { since: b.since }, within: true })
        };
        self.cells.get(cell).copied().or_else(beyond)
    }

    fn is_beyond(&self, cell: &CellKey) -> bool {
        let has = |b: &Beyond| cell.level == self.from - 1 && b.has(cell);
        self.beyond.as_ref().is_some_and(has) && !self.cells.contains_key(cell)
    }

    fn beyond_in(&self, lo: &Pos, hi: &Pos) -> Vec<CellKey> {
        let (level, mut out) = (self.from - 1, Vec::new());
        let Some((b, edge)) = self.beyond.as_ref().zip(cell_size(level)) else { return out };
        // As far out as [`Map::look`] looks.
        let far = Offset([edge * REACHES_OUT; 3]);
        let at = |p: Pos| p.cell(level).expect("a level there is").c;
        let (lo, hi) = (at(lo.checked_sub(far).unwrap_or(*lo)), at(hi.checked_add(far).unwrap_or(*hi)));
        let along = |a: usize| lo[a].max(b.lo[a])..=hi[a].min(b.hi[a]);
        for x in along(0) {
            for y in along(1) {
                out.extend(along(2).map(|z| CellKey { level, c: [x, y, z] }).filter(|c| self.is_beyond(c)));
            }
        }
        out
    }

    /// The nearest cube around `cell` of which something is known by itself, but for `cell` itself.
    fn outer(&self, cell: &CellKey) -> Option<(CellKey, Known)> {
        let mut up = std::iter::successors(Some(parent(cell)), |c| Some(parent(c))).take_while(|c| c.level < self.from);
        up.find_map(|c| Some((c, self.at(&c)?)))
    }

    fn cell(&self, cell: &CellKey) -> Option<CellState> {
        let own = self.at(cell);
        own.or_else(|| self.outer(cell).map(|(_, k)| k).filter(|k| k.within)).map(|k| k.state)
    }

    /// The entries of `level` between these two, and some beside them.
    fn rows(&self, level: i32, lo: [i128; 3], hi: [i128; 3]) -> impl Iterator<Item = CellKey> + '_ {
        // Row by row along x. Of very many rows all between the first and the last.
        let each = hi[0].saturating_sub(lo[0]) < 64;
        let last = if each { hi[0] } else { lo[0] };
        (lo[0]..=last).flat_map(move |x| {
            let to = CellKey { level, c: [if each { x } else { hi[0] }, hi[1], hi[2]] };
            self.cells.range(CellKey { level, c: [x, lo[1], lo[2]] }..=to).map(|(c, _)| *c)
        })
    }

    /// A cell of `level` in `cube` and from `lo` to `hi` of which nothing is known. No larger cube stands for `cube`.
    fn unknown_in(&self, cube: &CellKey, level: i32, lo: &[i128; 3], hi: &[i128; 3]) -> Option<CellKey> {
        let up = cube.level - level;
        if (0..3).any(|i| cube.c[i] < lo[i] >> up || cube.c[i] > hi[i] >> up) {
            return None;
        }
        let known = self.at(cube);
        if up == 0 {
            return known.is_none().then_some(*cube);
        }
        match known.is_some_and(|k| k.within) {
            true => None,
            false => children(cube).find_map(|c| self.unknown_in(&c, level, lo, hi)),
        }
    }

    /// The entries of smaller cells in `cube`. It looks at those between its two sides along x alone, level by level, not at the
    /// whole map.
    fn inside(&self, cube: &CellKey) -> impl Iterator<Item = (CellKey, Known)> + '_ {
        let cube = *cube;
        let first =
            move |from: CellKey| self.cells.range(from..).next().map(|(c, _)| c.level).filter(|l| *l < cube.level);
        let end = i128::MIN;
        let next = move |l: &i32| first(CellKey { level: l + 1, c: [end; 3] });
        std::iter::successors(first(CellKey { level: MIN_LEVEL, c: [end; 3] }), next).flat_map(move |level| {
            // The level has cells, so these are in its range.
            let side = 1i128.checked_shl((cube.level - level) as u32).unwrap_or(i128::MAX);
            let from = cube.c[0].saturating_mul(side);
            let to = from.saturating_add(side);
            let slab = CellKey { level, c: [from, end, end] }..CellKey { level, c: [to, end, end] };
            self.cells.range(slab).filter(move |(c, _)| lies_in(c, &cube)).map(|(c, k)| (*c, *k))
        })
    }

    fn change(&mut self, cell: CellKey, known: Option<Known>, within: bool) {
        self.counted.forget();
        // One of the cubes beyond, or something in it, goes by entries of its own from here on.
        let up = self.from - 1 - cell.level;
        let top = CellKey { level: self.from - 1, c: cell.c.map(|x| x.checked_shr(up as u32).unwrap_or(x >> 127)) };
        if let Some(is) = self.at(&top)
            && let Some(b) = self.beyond.as_mut().filter(|b| b.has(&top))
        {
            b.not.insert(top);
            self.cells.insert(top, is);
        }
        // A cube around it that stands for it stands for the others in it alone from here on.
        if let Some((mut at, outer)) = self.outer(&cell).filter(|(_, k)| k.within) {
            self.cells.insert(at, Known { within: false, ..outer });
            while at != cell {
                for c in children(&at) {
                    self.cells.insert(c, outer);
                }
                let level = at.level - 1;
                at = CellKey { level, c: cell.c.map(|c| c >> (level - cell.level)) };
                if at != cell {
                    self.cells.insert(at, Known { within: false, ..outer });
                }
            }
        }
        let was = self.cells.remove(&cell);
        if within {
            let inside: Vec<CellKey> = self.inside(&cell).map(|(c, _)| c).collect();
            inside.iter().for_each(|c| _ = self.cells.remove(c));
        } else if let Some(was) = was.filter(|w| w.within && cell.level > MIN_LEVEL) {
            // What is in it stays as it was.
            self.cells.extend(children(&cell).map(|c| (c, was)));
        }
        if let Some(known) = known {
            self.cells.insert(cell, known);
        }
    }

    /// [`Here::around_but`] from `level` down, within `outer`.
    fn look(
        &self,
        level: i32,
        outer: Option<&CellKey>,
        [lo, hi]: [&Pos; 2],
        counts: &dyn Fn(&CellKey) -> bool,
        told: &dyn Fn(&CellKey) -> bool,
    ) -> Place {
        let Some(edge) = cell_size(level).filter(|_| level >= MIN_LEVEL) else { return Place::Here };
        let out = Offset([edge * REACHES_OUT; 3]);
        // At the end of the space there is nothing further out.
        let (lo_out, hi_out) = (lo.checked_sub(out).unwrap_or(*lo), hi.checked_add(out).unwrap_or(*hi));
        let at = |p: &Pos| p.cell(level).expect("a level there is").c;
        let (mut from, mut to) = (at(&lo_out), at(&hi_out));
        if let Some(o) = outer {
            for axis in 0..3 {
                from[axis] = from[axis].max(2 * o.c[axis]);
                to[axis] = to[axis].min(2 * o.c[axis] + 1);
            }
        }
        for x in from[0]..=to[0] {
            for y in from[1]..=to[1] {
                for z in from[2]..=to[2] {
                    let cell = CellKey { level, c: [x, y, z] };
                    match self.at(&cell) {
                        Some(k) if k.state.is_here() && k.within => {}
                        _ if !counts(&cell) => {}
                        None if !told(&cell) => return Place::Missing(cell),
                        Some(k) if !k.state.is_here() && !told(&cell) => return Place::Coming(cell),
                        _ => match self.look(level - 1, Some(&cell), [lo, hi], counts, told) {
                            Place::Here => {}
                            missing => return missing,
                        },
                    }
                }
            }
        }
        Place::Here
    }
}

/// The cells in which a thing may lie that reaches into the box from `lo` to `hi`, for [`World::things_in`]: cubes about as wide
/// as the box, each with everything smaller in it, and every larger one around them by itself.
pub fn cells_around(lo: Pos, hi: Pos) -> Vec<(CellKey, bool)> {
    let wide = (hi - lo).0.into_iter().fold(SMALLEST_ASKED, f64::max);
    let mut out = Vec::new();
    for level in level_for_extent(wide).unwrap_or(MAX_LEVEL)..=MAX_LEVEL {
        let Some(edge) = cell_size(level) else { break };
        let reach = Offset([edge * REACHES_OUT; 3]);
        // At the end of the space there is nothing further out.
        let (lo, hi) = (lo.checked_sub(reach).unwrap_or(lo), hi.checked_add(reach).unwrap_or(hi));
        let (Some(from), Some(to)) = (lo.cell(level), hi.cell(level)) else { continue };
        let within = out.is_empty();
        for x in from.c[0]..=to.c[0] {
            for y in from.c[1]..=to.c[1] {
                for z in from.c[2]..=to.c[2] {
                    out.push((CellKey { level, c: [x, y, z] }, within));
                }
            }
        }
    }
    out
}

/// No smaller cubes than this, m, are asked for ([`cells_around`]): that many more of them would have to be looked up.
const SMALLEST_ASKED: f64 = 8.0;

/// Whether one of `cells` is `c`, or is said to stand for all in it, `true`, and `c` lies in it. It costs the levels above `c`.
pub fn covers(cells: &BTreeMap<CellKey, bool>, c: &CellKey) -> bool {
    let Some(top) = cells.keys().next_back().map(|c| c.level) else { return false };
    let up = std::iter::successors(Some(parent(c)), |c| Some(parent(c))).take_while(|c| c.level <= top);
    cells.contains_key(c) || up.into_iter().any(|c| cells.get(&c) == Some(&true))
}

/// Whether the smaller cell `c` lies in `cube`.
pub fn lies_in(c: &CellKey, cube: &CellKey) -> bool {
    let up = cube.level - c.level;
    (0..3).all(|axis| c.c[axis] >> up == cube.c[axis])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINCE: CellState = CellState::Whole { since: Frame(7) };

    /// What is known in a box, and one cell of it of which nothing is, are what looking at each of its cells finds. Of thousands of others elsewhere on that level it looks at none. Red with a
    /// larger cube that stands for all in it not counted, and with the slab along x taken whole.
    #[test]
    fn a_box_names_what_is_known_in_it_and_one_that_is_not() {
        let mut seed = 11u64;
        let mut random = |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((seed >> 33) % below) as i128
        };
        let (mut none, mut some) = (0, 0);
        for n in 0..400 {
            let mut here = Here::only_from(4);
            let lo: [i128; 3] = std::array::from_fn(|_| random(12) - 6);
            let hi = lo.map(|x| x + random(6));
            let all = || {
                (lo[0]..=hi[0]).flat_map(|x| (lo[1]..=hi[1]).flat_map(move |y| (lo[2]..=hi[2]).map(move |z| [x, y, z])))
            };
            // Nearly all of it is known in every other world.
            for c in all().filter(|_| n % 2 == 0).collect::<Vec<_>>() {
                if random(40) > 0 {
                    here.set(CellKey { level: 0, c }, Known { state: SINCE, within: false });
                }
            }
            for _ in 0..8 {
                let level = random(4) as i32;
                let c = std::array::from_fn(|_| (random(16) - 8) >> level);
                here.set(CellKey { level, c }, Known { state: SINCE, within: random(2) == 0 });
            }
            for i in 0..40 {
                here.set(CellKey { level: 0, c: [lo[0], 1_000 + i, 0] }, Known { state: SINCE, within: false });
            }
            let is = |c: &CellKey| c.level == 0 && (0..3).all(|i| (lo[i]..=hi[i]).contains(&c.c[i]));
            let known: Vec<CellKey> = here.entries().map(|(c, _)| c).filter(is).collect();
            assert_eq!(here.entries_in(0, lo, hi).collect::<Vec<_>>(), known);
            let rows = here.0.as_ref().expect("a part").rows(0, lo, hi).count();
            // Of the few beside it some lie in its rows; of the 40 farther along none does.
            assert!(rows <= known.len() + 8, "it looked at {rows} for {}", known.len());
            let unknown = |c: &CellKey| here.known(c).is_none();
            let any = all().map(|c| CellKey { level: 0, c }).any(|c| unknown(&c));
            match here.first_unknown(0, lo, hi) {
                Some(c) => assert!(is(&c) && unknown(&c), "{c:?}"),
                None => assert!(!any, "there is one from {lo:?} to {hi:?}"),
            }
            if any { some += 1 } else { none += 1 }
        }
        assert!(none > 20 && some > 20, "it tests little: {none}, {some}");
    }

    fn cell(level: i32, c: [i128; 3]) -> CellKey {
        CellKey { level, c }
    }

    fn at(p: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(p)).expect("in range")
    }

    fn whole(within: bool) -> Known {
        Known { state: SINCE, within }
    }

    #[test]
    fn a_whole_world_misses_nothing() {
        let mut h = Here::default();
        h.forget(cell(-5, [0; 3]), true);
        assert!(h.is_all() && h.has(&cell(-60, [9; 3])));
        assert_eq!(h.around(at([-1e9; 3]), at([1e9; 3])), Place::Here);
    }

    /// In the game, one of the largest places, such as a sun's, changes nothing in the map, whoever sent it. Red (it panics) with an assertion that the game has too: somebody's
    /// game ended a second after a friend had joined (case 26). Tests with debug assertions still find whoever writes one.
    #[cfg(not(debug_assertions))]
    #[test]
    fn a_place_that_is_always_here_changes_nothing() {
        let mut h = Here::only_from(-4);
        h.set(cell(-5, [0; 3]), whole(true));
        let was = h.clone();
        for level in [-4, MAX_LEVEL] {
            h.set(cell(level, [0; 3]), Known { state: CellState::Coming, within: true });
            h.forget(cell(level, [0; 3]), true);
            assert!(h.has(&cell(level, [0; 3])));
        }
        assert!(h.entries().eq(was.entries()) && h.coming().is_empty());
    }

    /// The places on their way around a box are found in their order. It has to be the same ones as with each of them looked at.
    #[test]
    fn what_comes_around_a_box_is_what_looking_at_each_finds() {
        let mut h = Here::only_from(-2);
        let n = |k: i128, by: i128, of: i128| (k * by) % of - of / 2;
        for k in 0..900 {
            let state = if k % 5 == 0 { SINCE } else { CellState::Coming };
            h.set(cell(-3 - (k % 4) as i32, [n(k, 7, 23), n(k, 5, 7), n(k, 5, 9)]), Known { state, within: false });
        }
        let mut found = 0;
        for k in 0..1000 {
            let lo = [n(k, 3, 23), n(k, 5, 23), n(k, 13, 23)].map(|x| x as f64 * 9.0);
            let hi = lo.map(|x| x + (k % 40) as f64);
            let (lo, hi) = (at(lo), at(hi));
            let meets = |c: &&CellKey| {
                let out = Offset([cell_size(c.level).expect("a size") * REACHES_OUT; 3]);
                let of = |p: Pos| p.cell(c.level).expect("a cell");
                let (from, to) = (of(lo.checked_sub(out).expect("in")), of(hi.checked_add(out).expect("in")));
                (0..3).all(|a| (from.c[a]..=to.c[a]).contains(&c.c[a]))
            };
            let each: BTreeSet<CellKey> = h.coming().iter().filter(meets).copied().collect();
            assert_eq!(h.coming_around(lo, hi), each);
            found += each.len();
        }
        assert!(found > 500 && h.coming().len() > 400, "it tests nothing: {found}");
    }

    /// Cells of 32 m and what is in them, one on its way and one started without its real state.
    #[test]
    fn a_box_is_here_only_if_everything_that_can_reach_into_it_is() {
        // From 64 m on, everything is here.
        let mut h = Here::only_from(-4);
        let boxed = |h: &Here, x: f64, half: f64| h.around(at([x - half, 15.0, 15.0]), at([x + half, 17.0, 17.0]));
        assert_eq!(boxed(&h, 16.0, 1.0), Place::Missing(cell(-5, [0; 3])));
        h.set(cell(-5, [0; 3]), whole(true));
        assert_eq!(boxed(&h, 16.0, 1.0), Place::Here);
        // Within 4 m of the border, something next door may reach over it.
        assert_eq!(boxed(&h, 26.9, 1.0), Place::Here);
        assert_eq!(boxed(&h, 27.1, 1.0), Place::Missing(cell(-5, [1, 0, 0])));
        h.set(cell(-5, [1, 0, 0]), Known { state: CellState::Coming, within: true });
        assert_eq!(boxed(&h, 27.1, 1.0), Place::Coming(cell(-5, [1, 0, 0])));
        h.set(cell(-5, [1, 0, 0]), Known { state: CellState::Started { since: Frame(9) }, within: true });
        assert_eq!(boxed(&h, 27.1, 1.0), Place::Here);
        // The grains beside the crate aren't here.
        h.forget(cell(-8, [2, 4, 4]), true);
        assert_eq!(boxed(&h, 10.0, 1.0), Place::Missing(cell(-8, [2, 4, 4])));
        assert_eq!(boxed(&h, 22.0, 1.0), Place::Here);
        assert!(h.has(&cell(-7, [1, 2, 2])) && h.has(&cell(-8, [3, 4, 4])) && !h.has(&cell(-9, [4, 8, 8])));
        // A cell with its own level alone says nothing of the smaller ones.
        h.set(cell(-5, [0; 3]), whole(false));
        assert!(h.has(&cell(-8, [3, 4, 4])) && !h.has(&cell(-8, [2, 4, 4])));
        h.forget(cell(-5, [0; 3]), true);
        h.set(cell(-5, [0; 3]), whole(false));
        assert!(matches!(boxed(&h, 16.0, 1.0), Place::Missing(CellKey { level: -6, .. })));
    }

    /// A state's map stays as it was when a later one changes.
    #[test]
    fn a_kept_state_keeps_its_map() {
        let mut h = Here::only_from(-4);
        h.set(cell(-5, [0; 3]), whole(true));
        let kept = h.clone();
        h.forget(cell(-5, [0; 3]), true);
        assert!(kept.has(&cell(-5, [0; 3])) && !h.has(&cell(-5, [0; 3])) && kept != h);
    }

    /// What is empty far around costs no entry until something of it changes, and then one cube's.
    #[test]
    fn what_lies_beyond_has_no_entries() {
        let mut h = Here::only_from(-4).with_beyond([-100; 3], [100; 3], Frame(7));
        let far = cell(-5, [77, -9, 100]);
        assert_eq!((h.known(&far), h.entries().count()), (Some(whole(true)), 0));
        assert!(h.has(&cell(-9, [77 << 4, -9 << 4, 100 << 4])) && !h.has(&cell(-5, [101, 0, 0])));
        assert_eq!(h.of_cube(&far, true), [(far, whole(true))]);
        let kept = h.clone();
        h.forget(far, true);
        assert!(!h.has(&far) && h.has(&cell(-5, [77, -9, 99])) && kept.has(&far));
        assert_eq!((h.known(&far), h.entries().count()), (None, 0), "and it doesn't come back by itself");
        h.set(cell(-6, [0; 3]), Known { state: CellState::Coming, within: true });
        assert!(!h.has(&cell(-6, [0; 3])) && h.has(&cell(-6, [1, 0, 0])) && h.has(&cell(-5, [0; 3])));
        assert_eq!(h.entries().count(), 9, "the cube and the eight in it");
    }

    /// Against a list of every cell in a small part of the space, whatever is set and forgotten.
    #[test]
    fn it_says_what_a_list_of_every_cell_says() {
        const TOP: i32 = -5;
        const LOW: i32 = -8;
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        // Two cells of the top level on each side of zero, and all in them.
        let side = |level: i32| 2i128 << (TOP - level);
        let every = |level: i32| {
            let s = side(level);
            (-s..s).flat_map(move |x| (-s..s).flat_map(move |y| (-s..s).map(move |z| cell(level, [x, y, z]))))
        };
        let (mut here, mut not) = (0, 0);
        for round in 0..40 {
            let mut h = Here::only_from(TOP + 1);
            let mut list: BTreeMap<CellKey, CellState> = BTreeMap::new();
            // In every other round some of them are here from the start without an entry.
            if round % 2 == 1 {
                let (lo, hi) = ([-1, -2, 0], [1, 0, 1]);
                h = h.with_beyond(lo, hi, Frame(7));
                let top = |x: &CellKey| x.c.map(|c| c >> (TOP - x.level));
                let is = |x: &CellKey| (0..3).all(|a| (lo[a]..=hi[a]).contains(&top(x)[a]));
                list.extend((LOW..=TOP).flat_map(&every).filter(is).map(|x| (x, SINCE)));
            }
            for step in 0..60u64 {
                let level = LOW + next(4) as i32;
                let s = side(level);
                let c = cell(level, [(); 3].map(|()| next(2 * s as u64) as i128 - s));
                // Below the smallest listed level only all or nothing is told apart here.
                let within = level == LOW || next(3) > 0;
                let state = match next(8) {
                    0 | 1 => None,
                    2 => Some(CellState::Coming),
                    3 => Some(CellState::Started { since: Frame(step) }),
                    _ => Some(CellState::Whole { since: Frame(step) }),
                };
                match state {
                    Some(state) => h.set(c, Known { state, within }),
                    None => h.forget(c, within),
                }
                let mut all = vec![c];
                if within {
                    all.extend((LOW..level).flat_map(&every).filter(|x| lies_in(x, &c)));
                }
                for x in all {
                    match state {
                        Some(state) => drop(list.insert(x, state)),
                        None => drop(list.remove(&x)),
                    }
                }
                if step % 10 != 9 {
                    continue;
                }
                for x in (LOW..=TOP).flat_map(&every) {
                    assert_eq!(h.cell(&x), list.get(&x).copied(), "round {round}, step {step}: {x:?}");
                }
                for _ in 0..40 {
                    // Never just at a border, where a sum may be rounded to either side.
                    let lo = [(); 3].map(|()| next(1100) as f64 / 10.0 - 54.95);
                    // Within what the list has, with the part of a cell that a thing may reach out of its own.
                    let hi = lo.map(|v| (v + [0.1, 3.0, 20.0][next(3) as usize]).min(59.9));
                    let reaches = |x: &CellKey| {
                        let edge = cell_size(x.level).expect("a level");
                        (0..3).all(|a| {
                            let from = x.c[a] as f64 * edge;
                            lo[a] - edge / 8.0 < from + edge && hi[a] + edge / 8.0 >= from
                        })
                    };
                    let is = |x: &CellKey| list.get(x).is_some_and(|s| s.is_here());
                    let want = (LOW..=TOP).flat_map(&every).filter(|x| reaches(x)).all(|x| is(&x));
                    let got = h.around(at(lo), at(hi));
                    assert_eq!(got.is_here(), want, "round {round}, step {step}: {lo:?} to {hi:?}: {got:?}");
                    if let Place::Coming(x) = got {
                        assert_eq!(list.get(&x), Some(&CellState::Coming));
                    }
                    if want { here += 1 } else { not += 1 }
                }
            }
        }
        assert!(here > 50 && not > 1000, "both came up: {here}, {not}");
    }
}
