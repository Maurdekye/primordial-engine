//! A place that this machine's player isn't in, as somebody who is there has it, into the domain's file (regions,
//! `47-storing-far-places.md` 3). Nothing of it goes into the running world.
//!
//! - **Only a newer state is written,** cell by cell ([`Age::order`]).
//! - **A thing leaves a cell only by a state of that cell.** If somebody says that they have it, and the file has it in a cell of which
//!   nothing newer came, it stays there, and what they say of it counts for nothing until that cell is without it.
//! - **What is missing without a mark isn't gone:** the file keeps it, and notes that it wasn't there ([`super::Unsure::absent`]). From then on
//!   another cell may have it.
//! - **A guess proves neither.**
//! - **A file that isn't here yet** is named without its bytes. They go in with the next save after they came, whoever gave the place may be gone
//!   by then ([`Next::lacks`]).
//! - **What stays takes along what comes with it, and nothing else:** a box in a group is written though the group lies where this machine's
//!   player is.
//! - **What lies in no cell,** such as a template, is in every part, and on every machine. It keeps nothing from being stored, and isn't written from
//!   here: one that the domain has deleted since would be back. Only what a thing here links to, such as a new material, goes along.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, ObjectId};
use pe_seams::ImportError;

use super::super::by_place::{ByPlace, Stand};
use super::super::contents::stand_in;
use super::super::table::TableError;
use super::super::{Age, Entry, Note, Of, State, Stood, Until, Wide};
use super::{Next, Tracker, not_content};
use crate::World;
use crate::content::{ContentError, blobs_of, is_real, root_of};
use crate::here::{CellState, Found, Here, Known};
use crate::piles::{Rows, Since};
use crate::places::Places;
use crate::together::owner;
use crate::world::DEPTH_LIMIT_MAX;

/// A cell somebody has, alone or for all in it, and how old their state of it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub cell: CellKey,
    pub within: bool,
    pub age: Age,
}

impl Told {
    fn holds(&self, c: &CellKey) -> bool {
        self.cell == *c || self.within && Stood::lies_in(c, &self.cell)
    }
}

/// Cells as somebody gave them to be stored, checked: a world with nothing else in it but what had to come along, hashed as its giver has it,
/// and the piles that physics has of them.
pub struct FromFar {
    pub world: World,
    pub piles: Vec<Rows>,
}

/// What of some far cells is to be written. [`Tracker::far_saved`] takes it back once it is on the disk.
pub struct Far {
    pub next: Next,
    /// Where all that lies in them belongs, by the numbers in the file.
    pub(in crate::savelog) stands: BTreeMap<u64, Stand>,
    /// What the file has otherwise now than this tracker knows it.
    pub(in crate::savelog) changed: BTreeSet<ObjectId>,
    /// What was seen in the cells that are written, and lies in another one by the file, of which nothing newer is known, or by this machine's own
    /// world: it stays there for now.
    pub kept_out: BTreeSet<ObjectId>,
}

/// Why nothing can be written.
#[derive(Debug)]
pub enum NotFar {
    /// The running world has to be saved first, and the table of contents written.
    First,
    /// Their scripts aren't those that the file has.
    Scripts,
    Refused(ImportError),
    Content(ContentError),
    Table(TableError),
}

impl From<TableError> for NotFar {
    fn from(e: TableError) -> NotFar {
        NotFar::Table(e)
    }
}

impl Tracker {
    /// What is to be written of the cells `told`, which lie in `given` with whatever had to come along, and with the piles that physics
    /// has of them. `f` is the file as this tracker saved it last, its table included. `Ok(None)` if nothing of it is newer than
    /// what the file has. Costs what those cells hold, in both.
    pub fn far(
        &mut self,
        f: &mut ByPlace<'_>,
        given: &World,
        piles: &[Rows],
        told: &[Told],
    ) -> Result<Option<Far>, NotFar> {
        let Some(then) = self.then.clone().filter(|_| f.is_tabled() && self.wide.is_some()) else {
            return Err(NotFar::First);
        };
        let asks: Vec<(CellKey, bool)> = told.iter().map(|t| (t.cell, t.within)).collect();
        let part = f.near_in(&asks, &|_| true)?;
        // What was said of a cell since the last save counts already.
        let age = |c: &CellKey| {
            let mut age = part.age(c);
            let holds = |n: &&Note| n.cell == *c || n.within && Stood::lies_in(c, &n.cell);
            if let Some(Until::Step(step)) = self.notes.iter().rev().find(holds).map(|n| n.until) {
                age.step = step;
            }
            age
        };
        // One written without a file, or a script, that has come since goes in once more as it is.
        let counts = |t: &Told, c: &CellKey| match t.age.order(&age(c)) {
            Some(Ordering::Greater) => true,
            Some(Ordering::Equal) => self.without.contains(c),
            _ => false,
        };
        let is_newer = |t: &&Told| {
            let inner = part.state.stood.notes().map(|n| n.cell).filter(|c| t.holds(c));
            // What is here is saved from here.
            !then.world.here().has(&t.cell) && inner.chain([t.cell]).all(|c| counts(t, &c))
        };
        let newer: Vec<&Told> = told.iter().filter(is_newer).collect();
        if newer.is_empty() {
            return Ok(None);
        }
        let of = |c: &CellKey| newer.iter().copied().find(|t| t.holds(c));

        let places = Places::new(given);
        let theirs = given.store();
        let scenery = not_content(theirs, &self.exclude);
        let content: BTreeSet<ObjectId> =
            theirs.objects().filter(|x| is_real(*x) && !scenery.contains(&root_of(theirs, *x))).collect();
        let sure: Vec<(CellKey, bool)> = newer.iter().filter(|t| t.age.sure).map(|t| (t.cell, t.within)).collect();
        let marks = given.gone_in(&sure);
        let known = f.those(&content.iter().chain(&marks).copied().collect::<Vec<_>>())?;
        let numbers: BTreeMap<ObjectId, u64> = known.objects.iter().map(|(n, e)| (e.id, *n)).collect();
        // Whether the file's own place for the thing that `n` is a part of is without it, or is told of here too.
        let may_leave = |n: u64, step: u64| -> Result<bool, TableError> {
            let thing = owner(&known, n);
            if known.unsure.absent.get(&thing).is_some_and(|since| *since <= step) {
                return Ok(true);
            }
            let Some(e) = known.objects.get(&thing) else { return Ok(false) };
            // From a place that is here it went if it isn't here.
            let went = |c: &CellKey| then.world.here().has(c) && !then.store.exists(e.id);
            Ok(f.cell_of(e.id)?.is_none_or(|c| of(&c).is_some() || went(&c)))
        };
        let mut kept_out = BTreeSet::new();
        let mut held: BTreeSet<ObjectId> = BTreeSet::new();
        for &x in content.iter().filter(|x| places.cell(**x).is_some()) {
            // Where time runs for this machine's own player, its own world says what is there.
            let mut stays = then.store.exists(x);
            if let (Some(n), Some(t)) = (numbers.get(&x), places.cell(x).and_then(|c| of(&c))) {
                stays |= !may_leave(*n, t.age.step)?;
            }
            if stays {
                held.insert(given.unit_of(x));
            }
        }
        let (held, mut ids): (BTreeSet<ObjectId>, BTreeSet<ObjectId>) =
            content.iter().copied().partition(|x| held.contains(&given.unit_of(*x)));
        // What is only there for the place of others is another cell's to say.
        kept_out.extend(held.iter().copied().filter(|x| places.cell(*x).is_some_and(|c| of(&c).is_some())));
        let mut goes = BTreeSet::new();
        for x in marks {
            let Some(n) = numbers.get(&x) else { continue };
            let step = given.went_from(x).and_then(|c| of(&c)).map_or(0, |t| t.age.step);
            if may_leave(*n, step)? && !then.store.exists(x) {
                goes.insert(x);
            } else {
                kept_out.insert(x);
            }
        }
        ids.extend(&goes);
        // What the file has below one of them went with it, though nothing says so any more ([`crate::stones::Trace`]): else it would lie there as a thing by itself (@chunks-reviewer).
        let is_gone = |x: &ObjectId| goes.contains(x);
        let hung = |e: &Entry| {
            let mut up = e.parent;
            let above = std::iter::from_fn(|| {
                let p = part.state.objects.get(&up?).or_else(|| known.objects.get(&up?))?;
                up = p.parent;
                Some(p.id)
            });
            above.take(DEPTH_LIMIT_MAX as usize + 1).any(|x| is_gone(&x))
        };
        let stays = |x: &ObjectId| then.store.exists(*x) || content.contains(x) || goes.contains(x);
        let below = part.state.objects.values().filter(|e| !goes.is_empty() && !stays(&e.id) && hung(e));
        let below: Vec<ObjectId> = below.map(|e| e.id).filter(|x| is_real(*x)).collect();
        let mut w = given.part(ids).map_err(NotFar::Refused)?;
        let mut here = Here::only_from(MAX_LEVEL + 1);
        for t in &newer {
            here.set(t.cell, Known { state: CellState::Whole { since: Frame(0) }, within: t.within });
        }
        w.set_here(here);

        // A saver of its own compares it with what the file has of the same things.
        let begins =
            State { next: self.next, steps: self.steps, scripts: part.state.scripts.clone(), ..State::default() };
        let mut saver = Tracker::open(&begins, &[], &[], self.exclude.clone());
        saver.learn(&part.state);
        saver.learn(&known);
        saver.blobs.clone_from(&self.blobs);
        let snap = w.snapshot(w.frame());
        // A part has the marks of what went from no place too, which nobody was asked about.
        let gone = |x: &ObjectId| matches!(w.find(*x), Found::Gone { .. });
        saver.numbers.retain(|x, _| !gone(x) || goes.contains(x));
        saver.look(&snap);
        saver.proven.extend(below);
        let mut next = saver.next(&snap, false).map_err(NotFar::Content)?;
        if !next.change.scripts.is_empty() || !next.change.scripts_gone.is_empty() {
            return Err(NotFar::Scripts);
        }
        let places = Places::new(&w);
        let mine = |x: ObjectId| !held.contains(&x) && places.cell(x).is_some_and(|c| of(&c).is_some());
        let rows: Vec<Rows> = piles.iter().filter(|p| p.members.iter().all(|x| mine(*x))).cloned().collect();
        let piled: HashSet<ObjectId> = rows.iter().flat_map(|p| p.members.iter().copied()).collect();
        let gone = w.store().objects().filter(|x| mine(*x) && !piled.contains(x)).collect();
        saver.add_piles(&mut next, Since { all: false, gone, rows });

        // What only came along is another cell's to say, unless something here couldn't be without it.
        let had = |n: &u64| saver.held.contains_key(n);
        let new: BTreeMap<ObjectId, &[ObjectId]> =
            next.ids.iter().filter(|(n, ..)| !had(n)).map(|(_, x, to)| (*x, &to[..])).collect();
        let is_placed = |x: &ObjectId| places.cell(*x).is_some();
        let mut goes_along: BTreeSet<ObjectId> = new.keys().copied().filter(is_placed).collect();
        let written = next.ids.iter().filter(|(_, x, _)| mine(*x) || goes_along.contains(x));
        let up = |x: ObjectId| w.store().parent(x);
        let mut look: Vec<ObjectId> = written.flat_map(|(_, x, to)| to.iter().copied().chain(up(*x))).collect();
        while let Some(x) = look.pop() {
            if let Some(to) = new.get(&x)
                && goes_along.insert(x)
            {
                look.extend(to.iter().copied().chain(up(x)));
            }
        }
        next.ids.retain(|(_, x, _)| mine(*x) || goes_along.contains(x));
        // A file that is missing for something else keeps nothing here from being stored.
        let mut named: HashSet<[u8; 32]> = HashSet::new();
        for x in w.store().objects().filter(|x| mine(*x) || goes_along.contains(x)) {
            for d in w.store().registry().iter() {
                let Some(row) = w.store().get_raw(d.id(), x) else { continue };
                named.extend(blobs_of(d, row, |r| snap.blobs.get(r)).iter().map(|(r, _)| r.hash));
            }
        }
        next.missing.retain(|hash, _| named.contains(hash));
        let left: BTreeSet<u64> = next.ids.iter().map(|i| i.0).collect();
        next.change.put.retain(|n, _| left.contains(n));
        let (stands, there) = {
            let number = saver.numbers_after(&next);
            let all = w.store().objects().filter(|x| mine(*x) || number(*x).is_some_and(|n| left.contains(&n)));
            let stands: BTreeMap<u64, Stand> =
                all.filter_map(|x| Some((number(x)?, stand_in(&places, &number, x)?))).collect();
            let there: BTreeSet<u64> = w.store().objects().filter(|x| mine(*x)).filter_map(&number).collect();
            (stands, there)
        };
        self.say_absent(&mut next, &there, |absent| {
            for n in &part.things {
                let Some(e) = part.state.objects.get(n).filter(|_| !part.state.unsure.absent.contains_key(n)) else {
                    continue;
                };
                if let Some(t) = f.cell_of(e.id)?.and_then(|c| of(&c)).filter(|t| t.age.sure) {
                    absent.insert(*n, Some(t.age.step));
                }
            }
            absent.extend(part.state.unsure.absent.keys().chain(known.unsure.absent.keys()).map(|n| (*n, None)));
            Ok(())
        })?;

        // How old it is, and what of it is a guess.
        let asked = |c: &CellKey| newer.iter().any(|t| t.cell == *c);
        let is_whole = kept_out.is_empty() && next.missing.is_empty() && next.skipped == 0;
        let hashes: BTreeMap<CellKey, _> = given.cells_that_hold(&|_| true, &asked).into_iter().collect();
        for t in &newer {
            let hash = hashes.get(&t.cell).copied().filter(|_| is_whole).unwrap_or_default();
            let of = Of { past: self.past_number(&t.age.past), unreal: !t.age.real, hash };
            next.change.stood.push(Note { cell: t.cell, until: Until::Step(t.age.step), within: t.within, of });
            if !t.age.sure {
                next.change.unsure_cells.insert(t.cell, Some(t.age.step));
            }
        }
        let settled = part.state.unsure.cells.keys().filter(|c| of(c).is_some_and(|t| t.age.sure));
        next.change.unsure_cells.extend(settled.map(|c| (*c, None)));
        let step = |f: Frame| given.steps_before().saturating_add(f.0);
        let guess = given.open();
        for n in &there {
            let x = known.objects.get(n).map(|e| e.id).or_else(|| Some(next.change.put.get(n)?.id));
            let since = x.and_then(|x| guess.things.get(&x)).map(|f| step(*f));
            let was = part.state.unsure.things.get(n).or(known.unsure.things.get(n)).copied();
            if since != was {
                next.change.unsure.insert(*n, since);
            }
        }

        // The steps of the domain are the running world's to say.
        next.change.steps = None;
        next.change.elsewhere = true;
        next.change.wide = self.wide_with_pasts(&then.world);
        let changed = next.change.gone.iter().filter_map(|n| known.objects.get(n).or(part.state.objects.get(n)));
        let mut changed: BTreeSet<ObjectId> = changed.map(|e| e.id).collect();
        changed.extend(w.store().objects().filter(|x| mine(*x)));
        Ok(Some(Far { next, stands, changed, kept_out }))
    }

    /// Adds to `next` what `all` names, but for things that are `there` or go: those that weren't absent before, and those that aren't any more.
    fn say_absent(
        &self,
        next: &mut Next,
        there: &BTreeSet<u64>,
        all: impl FnOnce(&mut BTreeMap<u64, Option<u64>>) -> Result<(), TableError>,
    ) -> Result<(), TableError> {
        let mut absent = BTreeMap::new();
        all(&mut absent)?;
        absent.retain(|n, since| match since {
            Some(_) => !there.contains(n) && next.change.gone.binary_search(n).is_err(),
            None => there.contains(n),
        });
        next.change.absent = absent;
        Ok(())
    }

    /// What the file is to say of the domain as a whole if a past is new in it, or this session.
    fn wide_with_pasts(&self, now: &World) -> Option<Wide> {
        let saved = self.wide_saved.clone().unwrap_or_default();
        let live = self.wide.as_ref()?;
        let wide = Wide { pasts: live.pasts.clone(), now: live.now, ..saved.clone() }.lives_in(now);
        (wide != saved).then_some(wide)
    }

    /// `far` is on the disk.
    pub fn far_saved(&mut self, far: Far) {
        let change = far.next.change;
        self.more_in_file = true;
        self.next = self.next.max(far.next.next);
        for b in &change.blobs {
            if self.blobs.insert(crate::BlobRef::of(b).hash) {
                self.size += b.len() as u64 + 8;
            }
        }
        for n in &change.stood {
            match far.next.missing.is_empty() && far.next.skipped == 0 {
                true => self.without.remove(&n.cell),
                false => self.without.insert(n.cell),
            };
        }
        self.missing_far.extend(far.next.missing);
        self.missing_far.retain(|h, _| !self.blobs.contains(h));
        // If it comes here one day, the file is asked for it anew ([`Tracker::unknown`]).
        for x in &far.changed {
            let Some(n) = self.numbers.remove(x) else { continue };
            if let Some(old) = self.held.remove(&n) {
                self.let_go(&old);
            }
            if let Some(k) = self.pile_of.get(&n).copied() {
                self.let_go_pile(k);
            }
            self.came.remove(x);
            self.unsure.things.remove(&n);
            self.unsure_before.things.remove(&n);
            self.unsure_before.absent.remove(&n);
        }
        // That is newer than what was to be said of them.
        let newer =
            |n: &Note| change.stood.iter().any(|s| s.cell == n.cell || s.within && Stood::lies_in(&n.cell, &s.cell));
        self.notes.retain(|n| !newer(n));
        for c in change.unsure_cells.keys() {
            self.unsure.cells.remove(c);
            self.unsure_before.cells.remove(c);
        }
        if let (Some(w), Some(saved)) = (&mut self.wide, &change.wide) {
            w.sessions.clone_from(&saved.sessions);
        }
        self.wide_saved = change.wide.or(self.wide_saved.take());
    }
}
