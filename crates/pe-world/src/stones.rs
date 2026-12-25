//! What deleted objects leave ([`Tombstone`]), found by object, by delete and by when it ends, so that nothing goes over
//! all of them: a frame with nothing to drop looks at one number, an undelete at its own delete's, and a delete copies
//! none of the others.
//!
//! In a world whose state goes by cell each leaves a [`Trace`], which lasts longer.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::Arc;

use pe_core::commit::Hasher;
use pe_core::coords::CellKey;
use pe_core::idmap::{ArcRow, Row};
use pe_core::{EntryRef, Frame, IdMap, ObjectId};
use pe_sim::{ComponentId, Registry};

use crate::by_object::Named;
use crate::components::ids;
use crate::script::SCRIPT_ID_FLOOR;
use crate::world::Tombstone;

/// What is left of a tombstone once nothing brings its object back (7.5): that it went, with which entry, when, and where it
/// lay. It proves that to a machine which has only a part of the world and looks for the object, and to one that kept it. It
/// decides nothing else: to an edit the object is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trace {
    pub by: EntryRef,
    pub frame: Frame,
    /// Dropped once the current frame passes this.
    pub ends: Frame,
    pub cell: Option<CellKey>,
}

impl Trace {
    /// What `t` leaves. If somebody's edit deleted it, it lasts [`LASTS`] times as long as `t`, so 30 min from the delete. Whoever was cut off hears of it only after their return, and the
    /// others of what they deleted: with 90 s it was over by then, nobody knew any more that a box had been deleted, and whoever was far away kept it and gave it back to the rest (case 4,
    /// rows 702). It counts from the delete, for that is the same frame for everybody; the one as of which a return goes in isn't.
    ///
    /// Of what `hangs` on something that went with it in the same place, and of what world logic deletes, it lasts half as long again as `t`, so 90 s: a model of thousands of parts
    /// leaves one that lasts, and whoever takes that takes out all that hangs below it ([`World::below_gone`]). A script may delete many things a second.
    pub fn of(t: &Tombstone, hangs: bool) -> Trace {
        let lasts = t.expires.0.saturating_sub(t.frame.0);
        let ends = match hangs || t.by == EntryRef(pe_core::Hash::ZERO) {
            true => t.expires.0.saturating_add(lasts / 2),
            false => t.frame.0.saturating_add(lasts.saturating_mul(LASTS)),
        };
        Trace { by: t.by, frame: t.frame, ends: Frame(ends), cell: t.cell }
    }
}

/// How many times as long as its tombstone the trace of something lasts that an edit deleted ([`Trace::of`]).
const LASTS: u64 = 30;

/// Whether `t`'s object hung on one that went with it in the same place, whose tombstone is `parent`.
pub(crate) fn hangs(t: &Tombstone, parent: Option<&Tombstone>) -> bool {
    parent.is_some_and(|p| p.by == t.by && p.frame == t.frame && p.cell == t.cell)
}

impl Row for Trace {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// The world's tombstones, by object. Reading is the map's own; writing goes through the methods here, which keep the
/// other ways of finding one in step. Those are no state: never hashed, saved or sent.
#[derive(Clone, Debug, Default)]
pub struct Stones {
    map: IdMap<Arc<Tombstone>>,
    /// The objects of each deleting entry, under the first half of its hash ([`half`]). World logic's deletes all have
    /// the zero entry.
    by: IdMap<Arc<BTreeMap<EntryRef, IdMap<()>>>>,
    /// The objects whose tombstones end at each frame, under its number ([`at`]).
    ends: IdMap<Arc<IdMap<()>>>,
    /// What is left of older ones: never of an object that has a tombstone in the map.
    traces: IdMap<Trace>,
    /// The objects whose traces end at each frame, as in `ends`.
    trace_ends: IdMap<Arc<IdMap<()>>>,
    /// The objects whose tombstones hold a row or a mode of a script's component, or a hand's row, by that component.
    /// A new version of a script changes the first, a leave drops its own of the second.
    named: Named,
    /// The sum of the entries' lengths in the table's record ([`crate::tree::stone_len`], the traces' too) under this
    /// registry, from the first [`Stones::keep_len`] on.
    len: Option<(Arc<Registry>, usize)>,
    /// The same for those of each cell, by [`cell_key`]; those of none under [`ObjectId::NONE`]. No zeros.
    lens: IdMap<Len>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Len(usize);

impl Row for Len {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

impl ArcRow for Tombstone {
    type Sum = ();
    fn sum(&self) {}
}

impl Deref for Stones {
    type Target = IdMap<Arc<Tombstone>>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl FromIterator<(ObjectId, Tombstone)> for Stones {
    fn from_iter<I: IntoIterator<Item = (ObjectId, Tombstone)>>(stones: I) -> Stones {
        let mut out = Stones::default();
        for (id, t) in stones {
            out.insert(id, t);
        }
        out
    }
}

impl Stones {
    pub fn insert(&mut self, id: ObjectId, t: Tombstone) {
        self.put(id, Arc::new(t));
    }

    pub(crate) fn put(&mut self, id: ObjectId, t: Arc<Tombstone>) {
        self.remove(&id);
        let mut by = self.by.get(&half(&t.by)).cloned().unwrap_or_default();
        Arc::make_mut(&mut by).entry(t.by).or_default().insert(id, ());
        self.by.insert(half(&t.by), by);
        add_end(&mut self.ends, t.expires, id);
        for c in named(&t) {
            self.named.add(c, id);
        }
        if let Some((reg, _)) = &self.len {
            self.add_len(t.cell.as_ref(), crate::tree::stone_len(reg, &t));
        }
        self.map.insert(id, t);
    }

    /// Leaves `t` alone of `id`, whatever there was of it.
    pub(crate) fn leave(&mut self, id: ObjectId, t: Trace) {
        self.remove(&id);
        add_end(&mut self.trace_ends, t.ends, id);
        self.add_len(t.cell.as_ref(), crate::tree::trace_len(&t));
        self.traces.insert(id, t);
    }

    /// Gives `id` what `from` has of it.
    pub(crate) fn copy(&mut self, id: ObjectId, from: &Stones) {
        match (from.map.get(&id), from.traces.get(&id)) {
            (Some(t), _) => self.put(id, Arc::clone(t)),
            (None, Some(t)) => self.leave(id, *t),
            (None, None) => drop(self.remove(&id)),
        }
    }

    /// Whether both have the same of `id`.
    pub(crate) fn same_of(&self, id: &ObjectId, other: &Stones) -> bool {
        self.map.get(id) == other.map.get(id) && self.traces.get(id) == other.traces.get(id)
    }

    /// What is left of `id`'s tombstone, if only that is.
    pub fn trace(&self, id: &ObjectId) -> Option<&Trace> {
        self.traces.get(id)
    }

    pub fn traces(&self) -> impl Iterator<Item = (ObjectId, &Trace)> {
        self.traces.iter().map(|(id, t)| (*id, t))
    }

    /// Whether `id` went: it has a tombstone, or a trace of one.
    pub fn has(&self, id: &ObjectId) -> bool {
        self.map.contains_key(id) || self.traces.contains_key(id)
    }

    /// The cell that `id` went from, if it had one.
    pub fn cell_of(&self, id: &ObjectId) -> Option<CellKey> {
        self.map.get(id).map_or_else(|| self.traces.get(id)?.cell, |t| t.cell)
    }

    /// The objects after `after` that have a tombstone or a trace, in id order.
    pub(crate) fn ids_after(&self, after: Option<ObjectId>) -> impl Iterator<Item = ObjectId> + '_ {
        let stones = after.map_or_else(|| self.map.iter(), |id| self.map.iter_after(id));
        let traces = after.map_or_else(|| self.traces.iter(), |id| self.traces.iter_after(id));
        let (mut stones, mut traces) = (stones.map(|(id, _)| *id).peekable(), traces.map(|(id, _)| *id).peekable());
        std::iter::from_fn(move || match (stones.peek(), traces.peek()) {
            (Some(s), Some(t)) if t < s => traces.next(),
            (None, _) => traces.next(),
            _ => stones.next(),
        })
    }

    /// Gives `out` each object of which the two have something else. One may come twice.
    pub(crate) fn differ(&self, other: &Stones, mut out: impl FnMut(ObjectId)) {
        self.map.diff(&other.map, |id, _, _| out(id));
        self.traces.diff(&other.traces, |id, _, _| out(id));
    }

    fn add_len(&mut self, cell: Option<&CellKey>, len: usize) {
        if let Some((_, n)) = &mut self.len {
            *n += len;
            let key = cell_key(cell);
            self.lens.insert(key, Len(self.lens.get(&key).map_or(0, |l| l.0) + len));
        }
    }

    fn take_len(&mut self, cell: Option<&CellKey>, len: usize) {
        if let Some((_, n)) = &mut self.len {
            *n -= len;
            let key = cell_key(cell);
            match self.lens.get(&key).map_or(0, |l| l.0) - len {
                0 => drop(self.lens.remove(&key)),
                rest => drop(self.lens.insert(key, Len(rest))),
            }
        }
    }

    /// Takes out what there is of `id`, and gives its tombstone.
    pub fn remove(&mut self, id: &ObjectId) -> Option<Arc<Tombstone>> {
        if let Some(t) = self.traces.remove(id) {
            take_end(&mut self.trace_ends, t.ends, id);
            self.take_len(t.cell.as_ref(), crate::tree::trace_len(&t));
        }
        let t = self.map.remove(id)?;
        let mut by = self.by.get(&half(&t.by)).cloned().unwrap_or_default();
        let entries = Arc::make_mut(&mut by);
        if let Some(ids) = entries.get_mut(&t.by) {
            ids.remove(id);
            if ids.is_empty() {
                entries.remove(&t.by);
            }
        }
        if by.is_empty() {
            self.by.remove(&half(&t.by))
        } else {
            self.by.insert(half(&t.by), by)
        };
        take_end(&mut self.ends, t.expires, id);
        for c in named(&t) {
            self.named.remove(c, *id);
        }
        if let Some((reg, _)) = &self.len {
            self.take_len(t.cell.as_ref(), crate::tree::stone_len(reg, &t));
        }
        Some(t)
    }

    /// Writes `id`'s tombstone with `f`. `None`, writing nothing, if it has none.
    pub fn change<R>(&mut self, id: &ObjectId, f: impl FnOnce(&mut Tombstone) -> R) -> Option<R> {
        // Its trace stays, if that's all there is.
        if !self.map.contains_key(id) {
            return None;
        }
        let mut t = self.remove(id)?;
        let out = f(Arc::make_mut(&mut t));
        self.put(*id, t);
        Some(out)
    }

    /// Whether [`Stones::expire`] would drop any at `frame`.
    pub fn due(&self, frame: Frame) -> bool {
        [&self.ends, &self.trace_ends].into_iter().any(|e| e.keys().next().is_some_and(|f| *f <= at(frame)))
    }

    /// Drops the tombstones that end at or before `frame`, and with `leave` leaves a trace of each that lasts longer.
    pub fn expire(&mut self, frame: Frame, leave: bool) {
        let first = |ends: &IdMap<Arc<IdMap<()>>>| {
            ends.iter().next().map(|(f, ids)| (*f, Arc::clone(ids))).filter(|(f, _)| *f <= at(frame))
        };
        while let Some((f, ids)) = first(&self.ends) {
            // Its own row says when it ends: this is only a way to it, and a wrong one mustn't change the state.
            let over = |id: &ObjectId| {
                let t = self.map.get(id).filter(|t| t.expires <= frame)?;
                let parent = t.parent.and_then(|p| self.map.get(&p));
                Some((*id, Trace::of(t, hangs(t, parent.map(|p| &**p)))))
            };
            // Before any of them goes: what hangs on another ends with it.
            let over: Vec<(ObjectId, Trace)> = ids.keys().filter_map(over).collect();
            for (id, trace) in over {
                if leave && trace.ends > frame {
                    self.leave(id, trace);
                } else {
                    self.remove(&id);
                }
            }
            // Gone with its last one, unless a wrong one was named there: a fault, which mustn't hold this up.
            self.ends.remove(&f);
        }
        while let Some((f, ids)) = first(&self.trace_ends) {
            for id in ids.keys() {
                if self.traces.get(id).is_some_and(|t| t.ends <= frame) {
                    self.remove(id);
                }
            }
            self.trace_ends.remove(&f);
        }
    }

    /// Whether the ways of finding `id`'s tombstone `t` all lead to it.
    fn fits(&self, id: ObjectId, t: &Tombstone) -> bool {
        self.by.get(&half(&t.by)).and_then(|e| e.get(&t.by)).is_some_and(|ids| ids.contains_key(&id))
            && self.ends.get(&at(t.expires)).is_some_and(|ids| ids.contains_key(&id))
            && named(t).all(|c| self.named.holds(c, id))
    }

    /// The same tombstones, with the ways of finding them made anew.
    pub(crate) fn made_anew(&self) -> Stones {
        let mut out = Stones::default();
        for (id, t) in self.map.iter() {
            out.put(*id, Arc::clone(t));
        }
        self.traces.iter().filter(|(id, _)| !self.map.contains_key(id)).for_each(|(id, t)| out.leave(*id, *t));
        if let Some((reg, _)) = &self.len {
            out.keep_len(reg);
        }
        out
    }

    /// The objects `entry` deleted, in id order.
    pub fn of_delete(&self, entry: &EntryRef) -> impl Iterator<Item = (ObjectId, &Tombstone)> {
        let ids = self.by.get(&half(entry)).and_then(|entries| entries.get(entry));
        ids.into_iter().flat_map(|ids| ids.keys()).map(move |id| (*id, &*self.map[id]))
    }

    /// The tombstones with a row or a mode of any of `components`, each a script's or [`ids::HAND`], in id order.
    pub(crate) fn with(&self, components: &[ComponentId]) -> impl Iterator<Item = (ObjectId, &Tombstone)> {
        debug_assert!(components.iter().all(|c| is_named(*c)), "no others are kept: {components:?}");
        self.named.of_any(components).into_iter().map(|id| (id, &*self.map[&id]))
    }

    /// The entries' lengths in the table's record under `reg`, summed: the kept sum, or over all of them where none is
    /// kept under this registry.
    pub fn entries_len(&self, reg: &Arc<Registry>) -> usize {
        match &self.len {
            Some((r, n)) if Arc::ptr_eq(r, reg) => *n,
            _ => {
                let stones: usize = self.map.values().map(|t| crate::tree::stone_len(reg, t)).sum();
                stones + self.traces.values().map(crate::tree::trace_len).sum::<usize>()
            }
        }
    }

    /// [`Stones::entries_len`] of those in `cell` alone, or in none.
    pub(crate) fn entries_len_in(&self, reg: &Arc<Registry>, cell: Option<&CellKey>) -> usize {
        match &self.len {
            Some((r, _)) if Arc::ptr_eq(r, reg) => self.lens.get(&cell_key(cell)).map_or(0, |l| l.0),
            _ => {
                let there = self.map.values().filter(|t| t.cell.as_ref() == cell);
                let traces = self.traces.values().filter(|t| t.cell.as_ref() == cell);
                there.map(|t| crate::tree::stone_len(reg, t)).chain(traces.map(crate::tree::trace_len)).sum()
            }
        }
    }

    /// [`Stones::with`] for any components: all of them where one isn't kept.
    pub(crate) fn with_any(&self, components: &[ComponentId]) -> Vec<ObjectId> {
        if components.iter().all(|c| is_named(*c)) {
            self.with(components).map(|(id, _)| id).collect()
        } else {
            self.map.keys().copied().collect()
        }
    }

    /// Keeps [`Stones::entries_len`] under `reg` from here on. Goes over all of them once, and after a change of the
    /// registry over those with a component it has otherwise.
    pub fn keep_len(&mut self, reg: &Arc<Registry>) {
        let (mut n, changed, old) = match &self.len {
            Some((r, _)) if Arc::ptr_eq(r, reg) => return,
            Some((r, n)) => (*n, self.with_any(&reg.differ(r)), Some(Arc::clone(r))),
            None => (0, self.map.keys().copied().collect(), None),
        };
        let mut lens: BTreeMap<ObjectId, usize> = BTreeMap::new();
        for id in changed {
            let t = &self.map[&id];
            let (is, was) = (crate::tree::stone_len(reg, t), old.as_ref().map_or(0, |r| crate::tree::stone_len(r, t)));
            let key = cell_key(t.cell.as_ref());
            let len = lens.entry(key).or_insert_with(|| self.lens.get(&key).map_or(0, |l| l.0));
            (*len, n) = (*len + is - was, n + is - was);
        }
        // A trace has the same length under every registry.
        for t in self.traces.values().filter(|_| old.is_none()) {
            let len = crate::tree::trace_len(t);
            *lens.entry(cell_key(t.cell.as_ref())).or_default() += len;
            n += len;
        }
        for (key, len) in lens {
            self.lens.insert(key, Len(len));
        }
        self.len = Some((Arc::clone(reg), n));
    }
}

/// A check that goes round during play ([`Round::step`]): do the ways of finding a tombstone, and the kept sum of their
/// lengths, agree with the tombstones? It goes over a copy from the round's start, so what comes and goes meanwhile doesn't
/// disturb the sums. No state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Round {
    of: Stones,
    after: ObjectId,
    /// It is past the tombstones and goes over the traces.
    traces: bool,
    len: usize,
    lens: BTreeMap<ObjectId, usize>,
    named: usize,
    /// The ends, and the tombstones they name: each counted at the first it names.
    ends: (usize, usize),
    trace_ends: (usize, usize),
    /// The same for the deletes, and for the keys they lie under ([`half`]) with the deletes there.
    deletes: (usize, usize),
    halves: (usize, usize),
}

impl Round {
    /// Looks at the next `most` tombstones, of `now` where a round begins. How many it looked at, and how many differences
    /// it found: any is a fault.
    pub fn step(&mut self, now: &Stones, most: usize) -> (u64, u64) {
        if self.after.is_none() && !self.traces {
            *self = Round { of: now.clone(), ..Round::default() };
        }
        let (mut seen, mut wrong, mut last) = (0, 0, ObjectId::NONE);
        for (&id, t) in self.of.map.iter_after(self.after).take(if self.traces { 0 } else { most }) {
            (seen, last) = (seen + 1, id);
            wrong += u64::from(!self.of.fits(id, t));
            if let Some((reg, _)) = &self.of.len {
                let len = crate::tree::stone_len(reg, t);
                self.len += len;
                *self.lens.entry(cell_key(t.cell.as_ref())).or_default() += len;
            }
            self.named += named(t).collect::<std::collections::BTreeSet<_>>().len();
            let first = |ids: &IdMap<()>| ids.keys().next() == Some(&id);
            if let Some(ids) = self.of.ends.get(&at(t.expires)).filter(|ids| first(ids)) {
                self.ends = (self.ends.0 + 1, self.ends.1 + ids.len());
            }
            let here = self.of.by.get(&half(&t.by));
            if let Some((here, ids)) = here.and_then(|h| Some((h, h.get(&t.by).filter(|ids| first(ids))?))) {
                self.deletes = (self.deletes.0 + 1, self.deletes.1 + ids.len());
                if here.keys().next() == Some(&t.by) {
                    self.halves = (self.halves.0 + 1, self.halves.1 + here.len());
                }
            }
        }
        if !self.traces && seen < most as u64 {
            (self.traces, self.after, last) = (true, ObjectId::NONE, ObjectId::NONE);
        }
        let more = if self.traces { most - seen as usize } else { 0 };
        for (&id, t) in self.of.traces.iter_after(self.after).take(more) {
            (seen, last) = (seen + 1, id);
            let ids = self.of.trace_ends.get(&at(t.ends));
            wrong += u64::from(!ids.is_some_and(|ids| ids.contains_key(&id)) || self.of.map.contains_key(&id));
            if self.of.len.is_some() {
                let len = crate::tree::trace_len(t);
                self.len += len;
                *self.lens.entry(cell_key(t.cell.as_ref())).or_default() += len;
            }
            if let Some(ids) = ids.filter(|ids| ids.keys().next() == Some(&id)) {
                self.trace_ends = (self.trace_ends.0 + 1, self.trace_ends.1 + ids.len());
            }
        }
        self.after = last;
        if seen < most as u64 {
            // The end: no way leads to more than there are, and the sums are theirs. Counted on the way, so it costs no
            // more after many deletes: only the components and the cells are gone over here.
            let (of, n) = (&self.of, self.of.map.len());
            let same = [
                self.ends == (of.ends.len(), n),
                self.trace_ends == (of.trace_ends.len(), of.traces.len()),
                self.deletes == (self.halves.1, n),
                self.halves.0 == of.by.len(),
                of.named.total() == self.named,
                of.lens.iter().map(|(k, l)| (*k, l.0)).eq(self.lens.iter().map(|(k, l)| (*k, *l))),
            ];
            wrong += same.into_iter().filter(|same| !same).count() as u64;
            wrong += u64::from(self.of.len.as_ref().is_some_and(|(_, n)| *n != self.len));
            *self = Round::default();
        }
        (seen, wrong)
    }
}

/// Whether [`Stones::with`] finds the tombstones with a row of `c`.
fn is_named(c: ComponentId) -> bool {
    c == ids::HAND || c.0 >= SCRIPT_ID_FLOOR
}

fn named(t: &Tombstone) -> impl Iterator<Item = ComponentId> + '_ {
    let rows = t.rows.iter().map(|(c, ..)| *c);
    rows.chain(t.modes.iter().map(|(k, _)| k.component)).filter(|c| is_named(*c))
}

/// The key of `by`: hashes that share a half share its row there.
fn half(entry: &EntryRef) -> ObjectId {
    ObjectId::from_u128(u128::from_be_bytes(entry.0.0[..16].try_into().expect("16 bytes")))
}

/// The key of `lens`. Two cells that shared one would share their sum, on every machine alike.
fn cell_key(cell: Option<&CellKey>) -> ObjectId {
    let Some(cell) = cell else { return ObjectId::NONE };
    let mut h = Hasher::new("pe.stones.cell");
    h.write(&cell.level.to_le_bytes());
    for c in cell.c {
        h.write(&c.to_le_bytes());
    }
    ObjectId::from_u128(u128::from_be_bytes(h.finish().0[..16].try_into().expect("16 bytes")))
}

fn add_end(ends: &mut IdMap<Arc<IdMap<()>>>, frame: Frame, id: ObjectId) {
    let mut ids = ends.get(&at(frame)).cloned().unwrap_or_default();
    Arc::make_mut(&mut ids).insert(id, ());
    ends.insert(at(frame), ids);
}

fn take_end(ends: &mut IdMap<Arc<IdMap<()>>>, frame: Frame, id: &ObjectId) {
    let mut ids = ends.get(&at(frame)).cloned().unwrap_or_default();
    Arc::make_mut(&mut ids).remove(id);
    if ids.is_empty() {
        ends.remove(&at(frame));
    } else {
        ends.insert(at(frame), ids);
    }
}

/// The key of `ends`: in the frames' order.
fn at(frame: Frame) -> ObjectId {
    ObjectId::from_u128(u128::from(frame.0))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use pe_core::Hash;
    use pe_core::coords::PosRow;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn script(n: u8) -> ComponentId {
        ComponentId(SCRIPT_ID_FLOOR + u128::from(n % 3))
    }

    fn stone(by: u8, expires: u64, with_parent: bool) -> Tombstone {
        Tombstone {
            by: EntryRef(Hash([by; 32])),
            frame: Frame(1),
            expires: Frame(expires),
            cell: (!by.is_multiple_of(3)).then(|| CellKey { level: -5, c: [i128::from(by % 3), 0, 0] }),
            elsewhere: Vec::new(),
            parent: with_parent.then(|| oid(3)),
            owner: None,
            world: None,
            node: pe_sim::Node::default(),
            rows: vec![(script(by), vec![0; size_of::<PosRow>()], pe_sim::RowVersion::default())],
            modes: vec![],
        }
    }

    /// The check that goes round finds a way that is missing or leads to nothing, and a wrong sum, each in one round; made
    /// anew they are right again. Nothing is found where nothing is wrong, also while others come and go.
    #[test]
    fn a_round_finds_what_no_longer_agrees() {
        let reg = Arc::new(Registry::new());
        let mut right = Stones::default();
        right.keep_len(&reg);
        for n in 0..50u8 {
            right.insert(oid(1 + u128::from(n)), stone(n % 4, 10 + u64::from(n % 7), n % 2 == 0));
        }
        for n in 0..9u8 {
            right.leave(oid(60 + u128::from(n)), Trace::of(&stone(n % 4, 300 + u64::from(n % 2), false), false));
        }
        let round = |s: &mut Stones, change: bool| {
            let mut r = Round::default();
            let (mut seen, mut wrong) = (0, 0);
            for step in 0..15 {
                let (a, b) = r.step(s, 4);
                (seen, wrong) = (seen + a, wrong + b);
                if change {
                    s.remove(&oid(1 + step));
                    s.insert(oid(100 + step), stone(1, 9, false));
                }
            }
            assert!(r.after.is_none(), "one round");
            assert_eq!(seen, 59);
            wrong
        };
        assert_eq!((round(&mut right.clone(), false), round(&mut right.clone(), true)), (0, 0));
        let id = oid(7);
        let t = right.get(&id).cloned().expect("a tombstone");
        let without = |ids: &Arc<IdMap<()>>| {
            let mut ids = (**ids).clone();
            ids.remove(&id);
            Arc::new(ids)
        };
        type Fault<'a> = (&'a str, &'a dyn Fn(&mut Stones));
        let faults: [Fault<'_>; 11] = [
            ("a trace's end is missing", &|s| s.trace_ends = IdMap::default()),
            ("a trace's end leads to nothing", &|s| add_end(&mut s.trace_ends, Frame(99), oid(1000))),
            ("its end is missing", &|s| {
                let ids = without(&s.ends[&at(t.expires)]);
                s.ends.insert(at(t.expires), ids);
            }),
            ("an end leads to nothing", &|s| {
                s.ends.insert(at(Frame(99)), Arc::new([(oid(1000), ())].into_iter().collect()));
            }),
            ("its end is named too early", &|s| {
                s.ends.insert(at(Frame(2)), Arc::new([(id, ())].into_iter().collect()));
            }),
            ("a delete leads to nothing", &|s| {
                let by = EntryRef(Hash([77; 32]));
                let ids: IdMap<()> = [(oid(1000), ())].into_iter().collect();
                s.by.insert(half(&by), Arc::new([(by, ids)].into_iter().collect()));
            }),
            ("a delete leads to one too many", &|s| {
                let mut by = (*s.by[&half(&t.by)]).clone();
                by.get_mut(&t.by).expect("its delete").insert(oid(1), ());
                s.by.insert(half(&t.by), Arc::new(by));
            }),
            ("its delete is missing", &|s| {
                let mut by = (*s.by[&half(&t.by)]).clone();
                by.get_mut(&t.by).expect("its delete").remove(&id);
                s.by.insert(half(&t.by), Arc::new(by));
            }),
            ("its component is missing", &|s| named(&t).for_each(|c| s.named.remove(c, id))),
            ("the sum is wrong", &|s| s.len.as_mut().expect("kept").1 += 1),
            ("a cell's sum is wrong", &|s| {
                let key = cell_key(t.cell.as_ref());
                s.lens.insert(key, Len(s.lens[&key].0 + 1));
            }),
        ];
        for (what, fault) in faults {
            let mut s = right.clone();
            fault(&mut s);
            assert!(round(&mut s, false) > 0, "{what}");
            assert_eq!(round(&mut s.made_anew(), false), 0, "{what}: made anew");
            s.expire(Frame(5), false);
            assert!(s.keys().eq(right.keys()), "{what}: none ends before its own row says");
            s.expire(Frame(10_000), false);
            assert!(s.ends.is_empty() && s.trace_ends.is_empty(), "{what}: it holds nothing up");
        }
    }

    /// Whatever is put in, changed, taken out and dropped, the ways of finding one and the sum are those of going over all.
    #[test]
    fn what_is_kept_beside_the_map_is_what_going_over_it_gives() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut reg = Arc::new(Registry::new());
        let mut s = Stones::default();
        // The traces, as they should be.
        let mut traces: BTreeMap<ObjectId, Trace> = BTreeMap::new();
        let mut now = 0;
        for step in 0..600 {
            let id = oid(1 + u128::from(next(40)));
            match next(6) {
                0..=2 => {
                    s.insert(id, stone(next(5) as u8, now + 1 + next(20), next(2) == 0));
                    traces.remove(&id);
                }
                3 => {
                    let had = s.contains_key(&id);
                    assert_eq!(s.remove(&id).is_some(), had);
                    traces.remove(&id);
                }
                4 => {
                    s.change(&id, |t| {
                        t.expires.0 += 1;
                        t.parent = t.parent.xor(Some(oid(3)));
                    });
                }
                _ => {
                    now += next(4);
                    let left: Vec<ObjectId> = s.iter().filter(|(_, t)| t.expires.0 > now).map(|(id, _)| *id).collect();
                    let ended = traces.values().any(|t| t.ends.0 <= now);
                    assert_eq!(s.due(Frame(now)), left.len() < s.len() || ended);
                    let leave = next(4) > 0;
                    let hung = |t: &Tombstone| hangs(t, t.parent.and_then(|p| s.get(&p)).map(|p| &**p));
                    let went = s.iter().filter(|(_, t)| t.expires.0 <= now && leave);
                    let went = went.map(|(id, t)| (*id, Trace::of(t, hung(t))));
                    traces.extend(went);
                    traces.retain(|_, t| t.ends.0 > now);
                    s.expire(Frame(now), leave);
                    assert!(s.keys().eq(&left), "step {step}");
                }
            }
            assert!(s.traces().map(|(id, t)| (id, *t)).eq(traces.iter().map(|(id, t)| (*id, *t))), "step {step}");
            let all: BTreeSet<ObjectId> = s.keys().chain(traces.keys()).copied().collect();
            assert!(s.ids_after(None).eq(all.iter().copied()), "step {step}");
            assert!(s.ids_after(Some(id)).eq(all.range(id..).copied().filter(|x| *x != id)), "step {step}");
            for by in 0..5 {
                let by = EntryRef(Hash([by; 32]));
                let all: Vec<ObjectId> = s.iter().filter(|(_, t)| t.by == by).map(|(id, _)| *id).collect();
                assert_eq!(s.of_delete(&by).map(|(id, _)| id).collect::<Vec<_>>(), all, "step {step}");
            }
            for n in 0..3 {
                let c = [script(n)];
                let all: Vec<ObjectId> = s.iter().filter(|(_, t)| t.rows[0].0 == c[0]).map(|(id, _)| *id).collect();
                assert_eq!(s.with(&c).map(|(id, _)| id).collect::<Vec<_>>(), all, "step {step}");
            }
            // A registry that knows more of the rows' components, now and then.
            if step % 150 == 149 {
                let id = script((step / 150) as u8);
                // A position is shorter in the record than in its row.
                let field = pe_sim::FieldDesc::new("v", pe_sim::FieldKind::Pos, 0, 1);
                let desc = pe_sim::ComponentDesc::new(id, "c", vec![field]).expect("a component");
                Arc::make_mut(&mut reg).register(desc).expect("registered");
            }
            let rest: usize = traces.values().map(crate::tree::trace_len).sum();
            let sum: usize = s.values().map(|t| crate::tree::stone_len(&reg, t)).sum::<usize>() + rest;
            s.keep_len(&reg);
            assert_eq!(s.len.as_ref().map(|l| l.1), Some(sum), "step {step}");
            for by in 0..3 {
                let cell = stone(by, 0, false).cell;
                let there = s.values().filter(|t| t.cell == cell);
                let rest = traces.values().filter(|t| t.cell == cell).map(crate::tree::trace_len);
                let sum: usize = there.map(|t| crate::tree::stone_len(&reg, t)).chain(rest).sum();
                assert_eq!(s.entries_len_in(&reg, cell.as_ref()), sum, "step {step}: in {cell:?}");
            }
            assert!(s.lens.values().all(|l| l.0 > 0), "step {step}");
            let other = Arc::new(Registry::new());
            let sum: usize = s.values().map(|t| crate::tree::stone_len(&other, t)).sum::<usize>() + rest;
            assert_eq!(s.entries_len(&other), sum, "step {step}: under a registry it isn't kept for");
        }
    }
}
