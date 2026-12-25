//! Everything one player made goes at once (world-model.md 7.8b): an admin's `Input::Clear`, after a guest has left a mess.
//!
//! - **What a player made** is found by who made each object, so it goes wherever it is, and nothing has to be read or sent
//!   for it: the entry has the maker's key alone.
//! - **It goes as things, whole or not at all.** One stays if somebody else's is anywhere in it, if anybody holds anything
//!   of it, or if a player's body or hand is in it. What world logic made in it, a script's parts, goes with it.
//! - **In a domain with a range of which somebody may lack a part,** one below which more may hang than anybody can tell goes without that ([`crate::freed`]): what
//!   somebody else made in it stays, what comes by itself stays too, and if that is this maker's, it goes by itself.
//! - **The entry says nothing of what went.** That differs between two copies of a world that a merge puts together
//!   (divergence.md 9.3), and each takes out what it has.
//! - **Where everybody holds the whole domain** ([`crate::here::SOME_LACK_PARTS`]) it takes all of them at once, also in places where nobody is or ever was,
//!   and nothing is left for later. In a place where others are, what is here is only a copy: whether somebody holds a thing there, or has hung something of
//!   theirs on it, only they know for sure. So the newest state of these places is wanted, what isn't only a copy there is a guess, and the entry is judged
//!   again on each answer from before it, like an edit ([`crate::far`]).
//! - **The table** ([`Cleared`]) keeps the step for each maker, for objects that stood still or weren't here then: they lose
//!   what they had of that maker's when they go on ([`World::clear_late`]), before anything else happens to them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId};
use pe_seams::Reason;
use pe_sim::Missed;

use crate::apply::Footprint;
use crate::freed::Whose;
use crate::world::{World, perm};

/// Up to which step ([`World::steps`]) everything of each maker's is gone, the latest of them.
pub type Cleared = BTreeMap<MemberKey, u64>;

/// The table's entries (6.6): the maker's key, and the step.
pub(crate) fn entries(t: &Cleared) -> Vec<(Vec<u8>, Vec<u8>)> {
    t.iter().map(|(k, step)| (k.0.to_vec(), step.to_le_bytes().to_vec())).collect()
}

/// The table from its entries; `None` for any [`entries`] wouldn't write.
pub(crate) fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<Cleared> {
    let mut out = Cleared::new();
    for (k, v) in entries {
        let key = MemberKey((*k).try_into().ok()?);
        if key.is_logic() || out.insert(key, u64::from_le_bytes((*v).try_into().ok()?)).is_some() {
            return None;
        }
    }
    Some(out)
}

/// The things one player made ([`World::made_by`]), by their topmost objects, in id order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MadeBy {
    pub go: Vec<ObjectId>,
    pub stay: Vec<ObjectId>,
    /// In a part of a world: something may hang below them that isn't here, so this machine can't say. They stay as a guess.
    pub unsure: Vec<ObjectId>,
}

impl World {
    /// Whose things went, and up to which step.
    pub fn cleared(&self) -> &Cleared {
        &self.cleared
    }

    /// What an admin's [`crate::Input::Clear`] of `maker` would take now, and what of theirs would stay. Goes over every
    /// object, for whoever asks first.
    pub fn made_by(&self, maker: MemberKey) -> MadeBy {
        // In a part: those here. The others go where they are.
        self.store.unrecorded(|| self.things_of(maker, self.store.objects(), &|_| true))
    }

    /// [`World::made_by`] among `ids`, and what hangs loose on those, as far as it `counts`. Only what is above something and
    /// counts makes that a part of itself.
    fn things_of(
        &self,
        maker: MemberKey,
        ids: impl Iterator<Item = ObjectId>,
        counts: &dyn Fn(ObjectId) -> bool,
    ) -> MadeBy {
        let mut out = MadeBy::default();
        let mut look: Vec<ObjectId> = ids.filter(|&id| self.is_top(maker, id, counts)).collect();
        let mut seen = BTreeSet::new();
        while let Some(id) = look.pop() {
            // What hung on one that goes may not count itself: it is let go, but stays.
            if !seen.insert(id) || !counts(id) {
                continue;
            }
            let to = if self.falls_apart(id) {
                let kept = self.claims.contains_key(&id) || self.placed_by_logic(id).is_some();
                let falls = self.falls(id, Whose::Cleared(maker), None);
                // Of one that stays, only what comes by itself goes by itself.
                let loose = |x: &ObjectId| !kept || self.unit_of(*x) == *x;
                let rest = falls.stay.into_iter().filter(loose).chain(falls.let_go);
                rest.for_each(|x| self.tops_below(maker, x, &mut look));
                if kept { &mut out.stay } else { &mut out.go }
            } else {
                match self.all_of(maker, id) {
                    Some(true) => &mut out.go,
                    Some(false) => &mut out.stay,
                    None => &mut out.unsure,
                }
            };
            to.push(id);
        }
        out.go.sort_unstable();
        out.stay.sort_unstable();
        out.unsure.sort_unstable();
        out
    }

    /// The topmost things of `maker`'s at and below `x`, whatever is above it.
    fn tops_below(&self, maker: MemberKey, x: ObjectId, out: &mut Vec<ObjectId>) {
        let mut stack = vec![x];
        while let Some(x) = stack.pop() {
            match self.store.node(x).creator == maker {
                true => out.push(x),
                false => stack.extend(self.store.children(x)),
            }
        }
    }

    /// Whether `id` is there, `maker` made it and it is no part of another thing of theirs: what is above it, past world
    /// logic's, isn't.
    fn is_top(&self, maker: MemberKey, id: ObjectId, counts: &dyn Fn(ObjectId) -> bool) -> bool {
        let made = |x: ObjectId| self.store.node(x).creator;
        // Every object is asked this, and most are somebody else's.
        if !self.store.exists(id) || made(id) != maker {
            return false;
        }
        let above = std::iter::successors(self.store.parent(id), |&p| self.store.parent(p));
        let mut above = above.take_while(|&a| counts(a)).map(made);
        above.find(|m| !m.is_logic()) != Some(maker)
    }

    /// Whether nothing keeps the thing at `top` here: all in it is `maker`'s or world logic's, and nobody holds any of it or
    /// stands in it. It looks no further than the first that does, so no object is looked at for two things. `None` if there is
    /// no such one here and there may be one elsewhere.
    fn all_of(&self, maker: MemberKey, top: ObjectId) -> Option<bool> {
        let (mut stack, mut whole) = (vec![top], true);
        while let Some(x) = stack.pop() {
            let by = self.store.node(x).creator;
            if (by != maker && !by.is_logic()) || self.claims.contains_key(&x) || self.placed_by_logic(x).is_some() {
                return Some(false);
            }
            whole &= self.children_whole(x);
            stack.extend(self.store.children(x));
        }
        whole.then_some(true)
    }

    /// An admin's `Clear` of `maker`.
    pub(crate) fn clear_input(
        &mut self,
        frame: Frame,
        author: MemberKey,
        entry: EntryRef,
        maker: MemberKey,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if !self.permits(author, perm::ADMIN) {
            return Err(Reason::NoPermission);
        }
        if maker.is_logic() {
            return Err(Reason::Invalid { field: None });
        }
        let step = self.steps_before.saturating_add(frame.0);
        Arc::make_mut(&mut self.cleared).insert(maker, step);
        // What it read says nothing of the whole: each thing goes or stays by itself, and is a guess by itself.
        let before = (!crate::here::SOME_LACK_PARTS && self.holds_all().is_some()).then(|| self.clone());
        if before.is_some() {
            self.store.note_missed(false);
        }
        let made = match self.has_ranges() && crate::here::SOME_LACK_PARTS {
            // What stands still loses it when it goes on ([`World::clear_late`]), loaded or not.
            // In a part: whoever has the rest takes out what is there.
            true => {
                let now = self.presences();
                // In a part: the same.
                self.store.unrecorded(|| {
                    let runs = |x: ObjectId| !self.lies_still(&now, x);
                    self.things_of(maker, self.store.objects().filter(|x| runs(*x)), &runs)
                })
            }
            false => self.made_by(maker),
        };
        self.take_out(maker, &made.go, entry, frame, fp);
        if let Some(before) = before {
            self.note_what_it_went_by(&before, &made, frame);
        }
        self.guess(made.unsure, frame);
        Ok(())
    }

    /// A `Clear` made this of `before`, and found these there: what of it is a guess, since the thing it was decided about lies in an old place too, and what an answer may change.
    /// It costs what the maker made.
    fn note_what_it_went_by(&mut self, before: &World, made: &MadeBy, frame: Frame) {
        let (was, is) = (before.places(), self.store.unrecorded(|| self.places()));
        // One that lies in an old place and stays there needs no mark: whoever reads it knows what it is.
        let is_only_a_copy = |x: &ObjectId| before.is_copy(*x) && is.cell(*x).is_none_or(|c| before.is_old(&c));
        let (mut read, mut wrote, mut old) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
        let mut guesses: Vec<(BTreeSet<ObjectId>, Option<crate::leans::LeansOn>)> = Vec::new();
        for &top in made.go.iter().chain(&made.stay) {
            let mut of = Missed::default();
            of.read = before.with_below([top].into());
            let its_old = before.rests_on_old(&of, frame);
            if !its_old.is_empty() || before.rests_on_guess(&of) {
                let unsure: BTreeSet<ObjectId> = of.read.iter().copied().filter(|x| !is_only_a_copy(x)).collect();
                if !unsure.is_empty() {
                    guesses.push((unsure, before.leans_by(&of, &its_old, frame)));
                }
            }
            old.extend(its_old);
            read.extend(of.read);
        }
        self.store.unrecorded(|| wrote.extend(read.iter().copied().filter(|x| !self.store.exists(*x))));
        wrote.extend(guesses.iter().flat_map(|(ids, _)| ids));
        self.note_did(read, wrote);
        self.want_newest_in(old.iter().filter_map(|x| was.cell(*x)), frame);
        self.note_went_by(before, &old);
        for (ids, on) in guesses {
            self.mark_open_in(ids.clone(), frame, &was);
            if let Some(on) = on {
                self.lean((&before.open, &before.old.leans), ids, &on);
            }
        }
    }

    /// Takes from `ids` what [`crate::Input::Clear`]s have said since each last took part, in step `stood`, at `frame`, before
    /// they go on: the oldest first, by the same rule as then. For each it is as if the entry had come now. What is above one of them
    /// goes as well if it is from before that itself. If it is from later, it stayed or came back, and takes nothing along.
    pub fn clear_late(&mut self, ids: &[ObjectId], stood: impl Fn(ObjectId) -> u64, frame: Frame) -> Footprint {
        let mut fp = Footprint::default();
        if self.cleared.is_empty() {
            return fp;
        }
        let oldest = self.with_above(ids.iter().copied()).into_iter().map(&stood).min().unwrap_or(u64::MAX);
        let mut since: Vec<(u64, MemberKey)> =
            self.cleared.iter().filter(|(_, step)| **step > oldest).map(|(k, step)| (*step, *k)).collect();
        since.sort_unstable();
        for (step, maker) in since {
            let old = |x: ObjectId| stood(x) < step;
            let all: Vec<ObjectId> = self.with_above(ids.iter().copied()).into_iter().filter(|&x| old(x)).collect();
            let made = self.store.unrecorded(|| self.things_of(maker, all.into_iter(), &old));
            self.take_out(maker, &made.go, EntryRef(Hash([0; 32])), frame, &mut fp);
            self.guess(made.unsure, frame);
        }
        fp
    }

    /// Whether the things at `tops` went is for others to say: they're open, with everything below them.
    fn guess(&mut self, tops: Vec<ObjectId>, frame: Frame) {
        if !tops.is_empty() {
            self.mark_open(self.with_below(tops.into_iter().collect()), frame);
        }
    }

    /// Deletes the things at `tops`, `maker`'s, as `by`'s edit would (7.5).
    fn take_out(&mut self, maker: MemberKey, tops: &[ObjectId], by: EntryRef, frame: Frame, fp: &mut Footprint) {
        if tops.is_empty() {
            return;
        }
        let before = self.clone();
        // A Clear is right whatever is there, so nothing it finds is a read of it.
        let held = self.store.stop_reads();
        Arc::make_mut(&mut self.tombstones).keep_len(self.store.registry());
        let mut gone = BTreeSet::new();
        for &top in tops {
            let apart =
                self.store.unrecorded(|| self.falls_apart(top).then(|| self.falls(top, Whose::Cleared(maker), None)));
            let doomed = match &apart {
                Some(falls) => falls.go.clone(),
                None => self.store.unrecorded(|| self.store.subtree(top)),
            };
            let stones = self.stones_of(&doomed, by, frame);
            // Nothing refuses this, so where a cell's tombstones would grow past their limit (6.6) a thing leaves none: an
            // add-on that comes after it is refused then, not orphaned.
            let keep = self.stones_fit(&stones);
            if let Some(falls) = apart {
                self.bury(stones, keep);
                self.fall(&falls, fp);
                gone.extend(doomed.into_iter().chain(falls.stay).chain(falls.let_go));
                continue;
            }
            let out = self.store.destroy(top);
            debug_assert!(out.is_ok(), "it was just found: {out:?}");
            self.bury(stones, keep);
            fp.removed.extend_from_slice(&doomed);
            gone.extend(doomed);
        }
        self.settle_guests(&before, gone);
        self.store.reads_again(held);
    }
}
