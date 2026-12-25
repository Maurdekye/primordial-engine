//! Something is deleted below which others may hang that nobody here knows of (world-model.md 7.5a; @engine-architect,
//! 2026-12-24), in a domain of which everybody has only a part.
//!
//! - **It goes with its parts,** what comes along with it wherever it is ([`crate::together`]). What comes by itself below it stays
//!   where it is, without a parent: whoever has such a one has everything above it too, so they do it alike.
//! - **Only the object itself decides whether the delete counts.** Below it, somebody else may not know what there is. So
//!   what the author may not take, or somebody else holds, is no reason to refuse it: it stays, with its own parts. What comes by
//!   itself is let go below that too, so nobody has to know what was held, or who may take what, to tell what becomes of it.
//! - **The table** ([`Freed`]) keeps the step for each object that was deleted so, for places that stood still or weren't here
//!   then ([`World::free_late`]). Only for the one that was named: which of its parts had something hanging on them isn't known
//!   to all. The oldest rows go first, past [`ROWS`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{Frame, MemberKey, ObjectId};
use pe_sim::Transform;

use crate::apply::Footprint;
use crate::together::{Brings, brings, brought, owner};
use crate::world::World;

/// Whose things a delete takes of what hangs below the one it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    /// Whoever made them.
    Anybodys,
    /// This player's, for somebody who may not change what others made (7.8a).
    Of(MemberKey),
    /// This player's and world logic's, for an admin's `Clear` (7.8b).
    Cleared(MemberKey),
}

impl Whose {
    fn takes(self, maker: MemberKey) -> bool {
        match self {
            Whose::Anybodys => true,
            Whose::Of(who) => maker == who,
            Whose::Cleared(who) => maker == who || maker.is_logic(),
        }
    }
}

/// The step ([`World::steps`]) at which each was deleted last, and whose things it took along. Never [`Whose::Cleared`]: what an admin
/// cleared, the maker's own row says ([`World::cleared`]).
pub type Freed = BTreeMap<ObjectId, (u64, Whose)>;

/// The most rows there are.
pub const ROWS: usize = 65_536;

/// The table's entries (6.6): the id `u128`, and the step `u64`, with the player's key behind it if only theirs went.
pub(crate) fn entries(t: &Freed) -> Vec<(Vec<u8>, Vec<u8>)> {
    t.iter().map(|(x, r)| (x.to_u128().to_le_bytes().to_vec(), row(*r))).collect()
}

/// What the table has of one object.
pub(crate) fn row((step, whose): (u64, Whose)) -> Vec<u8> {
    let mut v = step.to_le_bytes().to_vec();
    if let Whose::Of(who) = whose {
        v.extend(who.0);
    }
    v
}

/// The one that [`row`] writes so.
pub(crate) fn row_from(v: &[u8]) -> Option<(u64, Whose)> {
    let (step, who) = v.split_first_chunk::<8>()?;
    let whose = match who {
        [] => Whose::Anybodys,
        who => Whose::Of(MemberKey(who.try_into().ok()?)),
    };
    Some((u64::from_le_bytes(*step), whose))
}

/// The table from its entries; `None` for any [`entries`] wouldn't write.
pub(crate) fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<Freed> {
    let mut out = Freed::new();
    for (k, v) in entries {
        let id = ObjectId::from_u128(u128::from_le_bytes((*k).try_into().ok()?));
        if id.is_none() || out.insert(id, row_from(v)?).is_some() {
            return None;
        }
    }
    (out.len() <= ROWS).then_some(out)
}

/// What goes with an object that is deleted, those above before those below them; what hung on that and stays; and what is let go
/// of something that stays.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Falls {
    pub go: Vec<ObjectId>,
    pub stay: Vec<ObjectId>,
    pub let_go: Vec<ObjectId>,
}

impl World {
    /// What was deleted so, and at which step.
    pub fn freed(&self) -> &Freed {
        &self.freed
    }

    /// Whether deleting `x` takes it apart: others may hang below it that don't come along, and nobody has to know of them.
    pub(crate) fn falls_apart(&self, x: ObjectId) -> bool {
        self.in_parts() && !self.brings_all_below(x)
    }

    /// What `x` brings along, as a thing or as a part of one.
    fn along(&self, x: ObjectId) -> Brings {
        let s = &self.store;
        if owner(s, x) == x { brings(s, x) } else { brings(s, x).max(Brings::Parts) }
    }

    /// What a copy of `x` takes, in the order in which the copies are numbered: `x`, then what is below it depth-first, children in
    /// their order. Of what others may have hung things on that don't come along with it ([`Self::falls_apart`]), its parts, which
    /// everybody has who has it; of anything else all there is below it.
    ///
    /// The first `most` of them, and no more than that is looked at, but for what hangs loose right below one of them.
    pub fn copied_with(&self, x: ObjectId, most: usize) -> Vec<ObjectId> {
        let s = &self.store;
        let apart = self.falls_apart(x);
        let (mut out, mut stack) = (Vec::new(), vec![(x, if apart { self.along(x) } else { Brings::All })]);
        while let Some((a, along)) = stack.pop().filter(|_| out.len() < most) {
            out.push(a);
            let part = |c| if apart { brought(s, along, c) } else { Some(Brings::All) };
            let parts = s.children(a).filter_map(|c| Some((c, part(c)?)));
            // Each of them is at least one.
            let parts: Vec<_> = parts.take(most - out.len()).collect();
            stack.extend(parts.into_iter().rev());
        }
        out
    }

    /// What of `x` goes if it is deleted by `by` and takes `whose` along. It looks from `x` down, and no further than what comes by
    /// itself.
    pub(crate) fn falls(&self, x: ObjectId, whose: Whose, by: Option<MemberKey>) -> Falls {
        let s = &self.store;
        let takes = |c: ObjectId| {
            let held = self.claim_of(c).is_some_and(|c| Some(c.member) != by);
            whose.takes(s.node(c).creator) && !held && self.placed_by_logic(c).is_none()
        };
        let (mut out, mut stack) = (Falls::default(), vec![(x, self.along(x), true)]);
        while let Some((a, along, goes)) = stack.pop() {
            if goes {
                out.go.push(a);
            }
            for c in s.children(a) {
                let part = brought(s, along, c);
                let went = goes && part.is_some() && takes(c);
                match (goes, went) {
                    (true, false) => out.stay.push(c),
                    (false, _) if part.is_none() => out.let_go.push(c),
                    _ => {}
                }
                // What comes by itself is looked at no further: all below it goes with it.
                stack.extend(part.map(|along| (c, along, went)));
            }
        }
        out
    }

    /// `falls` happens: what goes is gone, and what stays hangs nowhere. That others hang there elsewhere is no miss: whoever has
    /// one of those has these above it, and does the same. Its marks are the caller's, and what guests made is counted by the caller
    /// too ([`World::settle_made`]): once for all that a step does, or a thing would count twice.
    pub(crate) fn fall(&mut self, falls: &Falls, fp: &mut Footprint) {
        let go: BTreeSet<ObjectId> = falls.go.iter().copied().collect();
        let stay = falls.stay.iter().chain(&falls.let_go).copied().collect();
        self.store.note_aside(go.iter().copied().chain(self.with_below(stay)));
        // Of a part of something that was here for its place alone, not all came: how large it is by itself, others know.
        let unsure: BTreeSet<ObjectId> = falls.stay.iter().copied().filter(|&c| self.is_alone(c)).collect();
        let counts = (Arc::clone(&self.guests), Arc::clone(&self.counted));
        falls.stay.iter().for_each(|&x| self.stand_by_itself(x));
        match self.settle_landing(&go, &falls.stay) {
            Ok((_, went)) => {
                fp.reparented.extend(went.reparented);
                fp.removed.extend(went.removed);
                fp.touched.extend(went.touched);
            }
            // Whatever could refuse it was looked at above.
            Err(e) => debug_assert!(false, "they were just found: {e:?}"),
        }
        for &x in &falls.let_go {
            self.let_go(x, fp);
        }
        (self.guests, self.counted) = counts;
        self.mark_open(self.with_below(unsure), self.store.frame());
    }

    /// Gives `x`, which is about to hang nowhere, a place of its own if it has none, right where what it goes by stands. Else what
    /// hangs on it would go by the world's origin: here it would be written anew for that, but not where nobody has it loaded.
    fn stand_by_itself(&mut self, x: ObjectId) {
        if !self.store.has::<Transform>(x) && self.store.frame_of(x).is_some() {
            let put = self.store.insert(x, Transform::IDENTITY);
            debug_assert!(put.is_ok(), "it is there: {put:?}");
        }
    }

    /// `x` hangs nowhere from now on, where it is.
    fn let_go(&mut self, x: ObjectId, fp: &mut Footprint) {
        self.stand_by_itself(x);
        match self.make_root_keep_pose(x) {
            Ok(went) => {
                fp.reparented.extend(went.reparented);
                fp.touched.extend(went.touched);
            }
            Err(e) => debug_assert!(false, "it is there: {e:?}"),
        }
    }

    /// `x` was deleted at `frame` and fell apart.
    pub(crate) fn note_freed(&mut self, x: ObjectId, whose: Whose, frame: Frame) {
        let step = self.steps_before.saturating_add(frame.0);
        let t = Arc::make_mut(&mut self.freed);
        t.insert(x, (step, whose));
        // One more at a time, so at most one goes: the oldest, and of several the first.
        if t.len() > ROWS
            && let Some(oldest) = t.iter().map(|(x, (step, _))| (*step, *x)).min()
        {
            t.remove(&oldest.1);
        }
    }

    /// What was deleted since `ids` last took part, before they go on: `stood` says in which step that was, of each object here. One
    /// that is itself from before the delete is taken apart, wherever it hangs above one of `ids`. One that is from later is right
    /// as it is, it came back since; but what comes by itself below it and is from before was let go. It leaves no mark:
    /// that is where it was deleted.
    pub fn free_late(&mut self, ids: &[ObjectId], stood: impl Fn(ObjectId) -> u64) -> Footprint {
        let mut fp = Footprint::default();
        if self.freed.is_empty() {
            return fp;
        }
        let of = |x: ObjectId| self.freed.get(&x).copied();
        let mut gone: Vec<(u64, ObjectId, Whose)> = Vec::new();
        for x in self.with_above(ids.iter().copied()) {
            gone.extend(of(x).filter(|(step, _)| *step > stood(x)).map(|(step, whose)| (step, x, whose)));
        }
        // Of those that hang on something from later. One that hung there later itself was put there since, and its own things with it.
        let mut loose = BTreeSet::new();
        self.store.unrecorded(|| {
            for &x in ids.iter().filter(|x| self.store.exists(**x)) {
                // From `x` up; `way` is what is below the one looked at.
                let mut way = vec![x];
                while let Some(a) = self.store.parent(way[way.len() - 1]) {
                    if let Some((step, _)) = of(a).filter(|(step, _)| *step > stood(x) && *step <= stood(a)) {
                        loose.extend(self.first_loose(a, &way).filter(|&l| stood(l) < step));
                    }
                    way.push(a);
                }
            }
        });
        let before = self.clone();
        // The oldest first, as it was then.
        gone.sort_unstable_by_key(|g| (g.0, g.1));
        for (_, x, whose) in gone {
            if self.store.exists(x) {
                let falls = self.store.unrecorded(|| self.falls(x, whose, None));
                self.fall(&falls, &mut fp);
            }
        }
        for x in loose {
            if self.store.exists(x) && self.store.parent(x).is_some() {
                self.let_go(x, &mut fp);
            }
        }
        self.settle_made(&before, &fp);
        fp
    }

    /// The first on the way down from `a` that comes by itself; `way` is that way, from its end up to right below `a`.
    fn first_loose(&self, a: ObjectId, way: &[ObjectId]) -> Option<ObjectId> {
        let mut along = self.along(a);
        for &c in way.iter().rev() {
            match brought(&self.store, along, c) {
                Some(next) => along = next,
                None => return Some(c),
            }
        }
        None
    }

    /// Those of `ids` that are here, with everything above them.
    pub(crate) fn with_above(&self, ids: impl IntoIterator<Item = ObjectId>) -> BTreeSet<ObjectId> {
        let s = &self.store;
        s.unrecorded(|| {
            let mut out = BTreeSet::new();
            for x in ids.into_iter().filter(|&x| s.exists(x)) {
                // Above one that is among them, all are.
                std::iter::successors(Some(x), |&a| s.parent(a)).take_while(|&a| out.insert(a)).for_each(drop);
            }
            out
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlobStore;

    /// Of a town with a hundred houses of a hundred things each, a copy of ten looks at no more than eleven. Red with all of
    /// it gone through before it is counted.
    #[test]
    fn a_copy_that_is_too_large_is_not_gone_through() {
        let oid = ObjectId::from_u128;
        let mut w = World::new(1, BlobStore::default());
        let mut make = |x: u128, below: Option<u128>| {
            w.create(oid(x), below.map(oid), MemberKey::LOGIC, crate::GENESIS).expect("made");
        };
        make(1, None);
        for house in 1..=100 {
            make(house * 1_000, Some(1));
            (1..100).for_each(|k| make(house * 1_000 + k, Some(house * 1_000)));
        }
        let all = w.store.subtree(oid(1));
        assert_eq!(w.copied_with(oid(1), usize::MAX), all);
        for most in [0, 1, 10, 150] {
            assert_eq!(w.copied_with(oid(1), most), all[..most]);
        }
        w.store.record_reads(true);
        assert_eq!(w.copied_with(oid(1), 11).len(), 11);
        let looked = w.store.take_reads().into_iter().filter(|r| matches!(r, pe_sim::StoreRead::Children(_))).count();
        assert!(looked <= 11, "{looked}");
    }

    /// The table comes back from its bytes, and nothing else does. Past its limit the oldest row goes, by the state alone.
    #[test]
    fn the_table_has_one_form_and_an_end() {
        let oid = ObjectId::from_u128;
        let who = MemberKey([7; 32]);
        let t: Freed = [(oid(3), (5, Whose::Anybodys)), (oid(7), (1 << 40, Whose::Of(who)))].into();
        let rows = entries(&t);
        let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(from_entries(&rows), Some(t));
        assert_eq!(from_entries(&[rows[0], rows[0]]), None);
        for wrong in [&rows[0].1[1..], &rows[1].1[..39], &[rows[1].1, &[0]].concat()[..]] {
            assert_eq!(from_entries(&[(rows[0].0, wrong)]), None);
        }

        let mut w = World::new(1, BlobStore::default());
        let full = (0..ROWS as u128).map(|n| (oid(n + 1), (100 + (n as u64 + 60_000) % 65_536, Whose::Anybodys)));
        w.freed = Arc::new(full.collect());
        w.note_freed(oid(1 << 90), Whose::Anybodys, Frame(200_000));
        assert!(w.freed.len() == ROWS && !w.freed.contains_key(&oid(5_537)), "the one from step 100 goes");
        // Of two from the same step the one with the lower id.
        Arc::make_mut(&mut w.freed).insert(oid(9), (3, Whose::Anybodys));
        Arc::make_mut(&mut w.freed).insert(oid(8), (3, Whose::Anybodys));
        w.note_freed(oid(8), Whose::Of(who), Frame(200_001));
        assert_eq!(w.freed.len(), ROWS, "a row written again is none more");
        w.note_freed(oid(1 << 91), Whose::Anybodys, Frame(200_001));
        assert!(w.freed.len() == ROWS && !w.freed.contains_key(&oid(9)) && w.freed.contains_key(&oid(8)));
    }
}
