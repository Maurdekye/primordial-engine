//! Membership by stamp (M2 F4a; the M2 design note "frame signatures replace the vote", 5.1 and 5.5).
//!
//! - **The rule.** `Admit`, `Leave` and an admin's kick (`Remove{k, Admin}`) are stamped actions. Each takes effect
//!   at its own place in the replica's apply order, and only if its author is a member there:
//!   - a `Leave` takes its author out;
//!   - an `Admit` by an admin adds its key with the payload's role. An `Admit` of a key that is a member already does
//!     nothing: a returning member keeps its role and hands (pe-world's `World::admit`);
//!   - a kick by an admin of another member takes that member out. A kick of oneself, by a non-admin, or of a
//!     non-member does nothing;
//!   - while the vote runs (until M2's F6): `Remove{k, Departed}` by a member takes k out if k is a member, and a
//!     silence vote (`Remove{k, Silent}`) and a `Voter` change no membership.
//! - **The world decides, this fold mirrors it.** pe-replica's world applies these entries at their frames in the
//!   replay's order and refuses the ones above that do nothing (pe-replica peworld.rs). So the world's member table at
//!   a frame is the fold of every entry it was served (but for the known limit below), and a late `Admit`, `Leave` or kick re-runs from its stamp like
//!   any late entry. [`Membership`] is the same fold for what has no world: pe-agree's keep rule, h and whose frame
//!   signatures count (M2 F4b). pe-replica's cross-check row steps both over the same streams.
//! - **The order** is the replica's: every hand input of a frame first, then the rest by [`GovPlace`] (stamp,
//!   [`tie_rank`](crate::entry::tie_rank), author, chain, seq). Every membership entry is in the second phase, so a
//!   kicked key's hand input at the kick's frame applies, and its other entries there apply only if they sort before
//!   the kick.
//! - **The frame convention** (the note's 2.2): "a member at frame f" is the table of the state at f, which has
//!   stepped every frame below f and none of f's entries ([`Membership::table_at`]).
//! - **A starting table at a frame.** A fold starts from a table at its base frame: genesis at frame 0, or a joiner's
//!   imported table at its import frame ([`Membership::at`]). It takes no entry stamped below its base, as the replica
//!   can't re-run below the frame it imported: the starting table already holds what is below.
//! - **What is served.** The fold holds exactly the entries the replica is served: [`Membership::insert`] as an entry
//!   is served, [`Membership::remove`] when it no longer is (an entry S3 voids, while S3 still voids; a fork's loser,
//!   once forks are settled by id).
//! - **Known limit (F4b closes it).** The world can refuse an admin's valid `Admit` for a reason outside the table:
//!   the joiner's hand or body id is taken, or its spawn place is out of range (`World::admit`). The world then writes
//!   no row, and this fold adds the key anyway, so "the world's table is this fold" fails in those cases. Nothing reads
//!   the fold in F4a. pe-replica's tests/membership.rs pins it (`..._known_limit`).

use std::collections::BTreeMap;

use crate::agree::is_leave;
use crate::entry::{SignedEntry, tie_rank};
use crate::gov::{Admit, ROLE_ADMIN, Remove, RemoveReason};
use crate::ids::{ChainId, EntryRef, Frame, MemberKey};

/// Where an entry applies among its frame's second-phase entries: stamp, tie rank, author, chain, seq (module doc).
pub type GovPlace = (Frame, u64, MemberKey, ChainId, u64);

/// `e`'s [`GovPlace`] on line `e.entry.line`.
pub fn gov_place(e: &SignedEntry) -> GovPlace {
    let x = &e.entry;
    (x.stamp, tie_rank(x.line, x.stamp, &x.author), x.author, x.chain, x.seq)
}

/// A membership entry's action, read from its payload (module doc). Anything else, a malformed payload included, is
/// no membership action: [`GovOp::of`] is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GovOp {
    /// The author's own `Leave`.
    Leave,
    /// An `Admit` of `key` with `role`.
    Admit { key: MemberKey, role: u32 },
    /// An admin's kick, `Remove{key, Admin}`.
    Kick { key: MemberKey },
    /// `Remove{key, Departed}`, the world's side of the silence tally (until F6).
    Departed { key: MemberKey },
}

impl GovOp {
    pub fn of(e: &SignedEntry) -> Option<GovOp> {
        if is_leave(e) {
            return Some(GovOp::Leave);
        }
        if let Some(r) = Remove::of(e) {
            return match r? {
                Remove { key, reason: RemoveReason::Admin } => Some(GovOp::Kick { key }),
                Remove { key, reason: RemoveReason::Departed } => Some(GovOp::Departed { key }),
                Remove { reason: RemoveReason::Silent, .. } => None,
            };
        }
        let a = Admit::of(e)??;
        Some(GovOp::Admit { key: a.key, role: a.role })
    }

    /// Steps `table` by this action of `author` (module doc's rule). Returns whether the table changed.
    pub fn step(self, author: MemberKey, table: &mut BTreeMap<MemberKey, u32>) -> bool {
        let admin = table.get(&author).is_some_and(|r| r & ROLE_ADMIN != 0);
        match self {
            GovOp::Leave => table.remove(&author).is_some(),
            // A role of 0 makes no member row, as pe-world's `set_member` stores none.
            GovOp::Admit { key, role } if admin && role != 0 && !table.contains_key(&key) => {
                table.insert(key, role);
                true
            }
            GovOp::Kick { key } if admin && key != author => table.remove(&key).is_some(),
            GovOp::Departed { key } if table.contains_key(&author) => table.remove(&key).is_some(),
            _ => false,
        }
    }
}

/// The membership fold over the entries a replica is served (module doc): a starting table at a base frame, and every
/// membership entry stamped at or above it, by place. Two branches of a fork share a place; both are held, ordered by
/// entry id, so the fold stays a function of the set. Which branch counts is the fork rule's to decide, not the fold's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Membership {
    base: Frame,
    start: BTreeMap<MemberKey, u32>,
    ops: BTreeMap<(GovPlace, EntryRef), GovOp>,
}

impl Membership {
    /// A fold from `table` at frame `base`: genesis's roles at frame 0, or a joiner's imported table at its import
    /// frame. A key with role bits 0 is no member.
    pub fn at(base: Frame, table: impl IntoIterator<Item = (MemberKey, u32)>) -> Membership {
        let start = table.into_iter().filter(|(_, r)| *r != 0).collect();
        Membership { base, start, ops: BTreeMap::new() }
    }

    pub fn base(&self) -> Frame {
        self.base
    }

    /// Takes in a served entry. Returns its stamp, the first frame whose table may differ, if it is a membership
    /// action stamped at or above the base and not held already; else `None` (any other entry, a duplicate, or one
    /// below the base, which the starting table already holds).
    pub fn insert(&mut self, e: &SignedEntry) -> Option<Frame> {
        if e.entry.stamp < self.base {
            return None;
        }
        let op = GovOp::of(e)?;
        self.ops.insert((gov_place(e), e.id()), op).is_none().then_some(e.entry.stamp)
    }

    /// Takes out an entry no longer served. Returns its stamp if the fold held it.
    pub fn remove(&mut self, e: &SignedEntry) -> Option<Frame> {
        GovOp::of(e)?;
        self.ops.remove(&(gov_place(e), e.id())).map(|_| e.entry.stamp)
    }

    /// The membership actions held, in place order, then by entry id within a place.
    pub fn ops(&self) -> impl Iterator<Item = (&GovPlace, &GovOp)> + '_ {
        self.ops.iter().map(|((p, _), op)| (p, op))
    }

    /// The table of the state at `frame`: every action stamped below it applied, none of its own (module doc). Below
    /// the base it is the starting table.
    pub fn table_at(&self, frame: Frame) -> BTreeMap<MemberKey, u32> {
        self.fold_while(|(p, _)| p.0 < frame)
    }

    /// The table just before the second-phase place `p` within its frame: what an entry at `p` is judged against.
    /// For a hand input (first phase) at frame f it is [`Membership::table_at`] f. Neither branch of a fork at `p` is
    /// in it.
    pub fn table_before(&self, p: &GovPlace) -> BTreeMap<MemberKey, u32> {
        self.fold_while(|(q, _)| q < p)
    }

    /// Whether `key` is a member at `frame` ([`Membership::table_at`]).
    pub fn is_member_at(&self, key: &MemberKey, frame: Frame) -> bool {
        self.table_at(frame).contains_key(key)
    }

    /// Whether the held membership entry `e` changes the table where it applies. `None` if the fold doesn't hold it.
    pub fn takes_effect(&self, e: &SignedEntry) -> Option<bool> {
        let k = (gov_place(e), e.id());
        let op = *self.ops.get(&k)?;
        let mut table = self.fold_while(|q| q < &k);
        Some(op.step(e.entry.author, &mut table))
    }

    fn fold_while(&self, before: impl Fn(&(GovPlace, EntryRef)) -> bool) -> BTreeMap<MemberKey, u32> {
        let mut table = self.start.clone();
        for ((p, _), op) in self.ops.iter().take_while(|(k, _)| before(k)) {
            op.step(p.2, &mut table);
        }
        table
    }
}

#[cfg(test)]
mod tests;
