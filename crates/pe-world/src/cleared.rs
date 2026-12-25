//! Everything one player made goes at once (world-model.md 7.8b): an admin's `Input::Clear`, after a guest has left a mess.
//!
//! - **What a player made** is found by who made each object, so it goes wherever it is, and nothing has to be read or sent
//!   for it: the entry has the maker's key alone.
//! - **It goes as things, whole or not at all.** One stays if somebody else's is anywhere in it, if anybody holds anything
//!   of it, or if a player's body or hand is in it. What world logic made in it, a script's parts, goes with it.
//! - **The entry says nothing of what went.** That differs between two copies of a world that a merge puts together
//!   (divergence.md 9.3), and each takes out what it has.
//! - **The table** ([`Cleared`]) keeps the step for each maker, for objects that stood still or weren't here then: they lose
//!   what they had of that maker's when they go on ([`World::clear_late`]), before anything else happens to them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId};
use pe_seams::Reason;

use crate::apply::Footprint;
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
}

impl World {
    /// Whose things went, and up to which step.
    pub fn cleared(&self) -> &Cleared {
        &self.cleared
    }

    /// What an admin's [`crate::Input::Clear`] of `maker` would take now, and what of theirs would stay. Goes over every
    /// object, for whoever asks first.
    pub fn made_by(&self, maker: MemberKey) -> MadeBy {
        self.store.unrecorded(|| self.things_of(maker, self.store.objects()))
    }

    /// [`World::made_by`] among `ids`.
    fn things_of(&self, maker: MemberKey, ids: impl Iterator<Item = ObjectId>) -> MadeBy {
        let mut out = MadeBy::default();
        for id in ids {
            if self.is_top(maker, id) {
                let to = if self.all_of(maker, id) { &mut out.go } else { &mut out.stay };
                to.push(id);
            }
        }
        out.go.sort_unstable();
        out.stay.sort_unstable();
        out
    }

    /// Whether `id` is there, `maker` made it and it is no part of another thing of theirs: what is above it, past world
    /// logic's, isn't.
    fn is_top(&self, maker: MemberKey, id: ObjectId) -> bool {
        let made = |x: ObjectId| self.store.node(x).creator;
        // Every object is asked this, and most are somebody else's.
        if !self.store.exists(id) || made(id) != maker {
            return false;
        }
        let mut above = std::iter::successors(self.store.parent(id), |&p| self.store.parent(p)).map(made);
        above.find(|m| !m.is_logic()) != Some(maker)
    }

    /// Whether nothing keeps the thing at `top` here: all in it is known, and is `maker`'s or world logic's, and nobody holds
    /// any of it or stands in it. It looks no further than the first that does, so no object is looked at for two things.
    fn all_of(&self, maker: MemberKey, top: ObjectId) -> bool {
        let mut stack = vec![top];
        while let Some(x) = stack.pop() {
            let by = self.store.node(x).creator;
            if (by != maker && !by.is_logic())
                || self.claims.contains_key(&x)
                || self.placed_by_logic(x).is_some()
                || !self.store.children_whole(x)
            {
                return false;
            }
            stack.extend(self.store.children(x));
        }
        true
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
        let go = self.made_by(maker).go;
        self.take_out(&go, entry, frame, fp);
        Ok(())
    }

    /// Takes from `ids`, objects that last took part in step `stood`, what [`crate::Input::Clear`]s have said since, at
    /// `frame`, before they go on: the oldest first, by the same rule as then. For each it is as if the entry had come now.
    pub fn clear_late(&mut self, ids: &[ObjectId], stood: u64, frame: Frame) -> Footprint {
        let mut since: Vec<(u64, MemberKey)> =
            self.cleared.iter().filter(|(_, step)| **step > stood).map(|(k, step)| (*step, *k)).collect();
        since.sort_unstable();
        let mut fp = Footprint::default();
        for (_, maker) in since {
            let go = self.store.unrecorded(|| self.things_of(maker, ids.iter().copied())).go;
            self.take_out(&go, EntryRef(Hash([0; 32])), frame, &mut fp);
        }
        fp
    }

    /// Deletes the things at `tops`, as `by`'s edit would (7.5), but leaves nothing of it in the read set: which they are
    /// differs between two copies of a world.
    fn take_out(&mut self, tops: &[ObjectId], by: EntryRef, frame: Frame, fp: &mut Footprint) {
        if tops.is_empty() {
            return;
        }
        let read = self.store.take_reads();
        let before = self.store.clone();
        Arc::make_mut(&mut self.tombstones).keep_len(self.store.registry());
        let mut gone = BTreeSet::new();
        for &top in tops {
            let doomed = self.store.subtree(top);
            let stones = self.stones_of(&doomed, by, frame);
            // Nothing refuses this, so where the tombstones' record would grow past its limit (6.6) a thing leaves none: an
            // add-on that comes after it is refused then, not orphaned.
            let len: usize = stones.iter().map(|(_, s)| crate::tree::stone_len(self.store.registry(), s)).sum();
            let keep = crate::tree::tombstones_record_len(self) + len <= crate::tree::record_limit();
            let out = self.store.destroy(top);
            debug_assert!(out.is_ok(), "it was just found: {out:?}");
            self.bury(stones, keep);
            fp.removed.extend_from_slice(&doomed);
            gone.extend(doomed);
        }
        self.settle_guests(&before, gone);
        drop(self.store.take_reads());
        read.into_iter().for_each(|r| self.store.note(r));
    }
}
