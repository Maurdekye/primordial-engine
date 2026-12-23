//! Membership by stamp (M2 F4a; the M2 design note "frame signatures replace the vote", 5.1 and 5.5).
//!
//! - **The rule.** `Admit`, `Leave` and an admin's kick (`Remove{k, Admin}`, or `Remove{k, Split}` on a proof) are
//!   stamped actions. Each takes effect
//!   at its own place in the replica's apply order, and only if its author is a member there:
//!   - a `Leave` takes its author out;
//!   - an `Admit` by an admin adds its key with the payload's role. An `Admit` of a key that is a member already does
//!     nothing: a returning member keeps its role and hands (pe-world's `World::admit`);
//!   - a kick by an admin of another member takes that member out. A kick of oneself, by a non-admin, or of a
//!     non-member does nothing;
//!   - `Remove{k, Departed}` takes k out if k is a member and its author is k itself or an admin there (the
//!     coordinator's ruling (a) of 2026-12-10, on @design-reviewer's M2: or a modified client could remove anyone
//!     past admins-hold-kick). A plain member's departure of another key is a forged admin claim, as its kick is
//!     (Option A, below; the coordinator's ruling on @engine-architect's review). A silence vote (`Remove{k, Silent}`)
//!     and a `Voter` change no membership;
//!   - a `Return{k}` (M3 A8, 1i) by an admin, for another key that is a member there, closes k's membership and opens it
//!     again at once with the role it has: k's game closed and k's new one asked to join. The table is the same before
//!     and after, so only [`Membership::takes_effect`] and [`Membership::opening`] show it. For a key that is no member
//!     there (kicked or gone before it) or by k itself it does nothing; a plain member's is a forged admin claim.
//! - **A membership's opening** ([`Membership::opening`]) is the place of the last `Admit` or `Return` that opened it.
//!   What a key promised or announced before its opening belongs to an earlier membership (pe-agree).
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
//! - **The cache** (M2 F4b, world-chunks/f4b-plan.md "The fold's cache"): F4b's member filter asks the fold once per
//!   served entry, so an answer can't cost a fold from the start. For each frame that holds an action, the fold keeps
//!   the table after every action stamped at or below it. An `insert` or `remove` drops the tables from its stamp up
//!   and refolds them from the newest one kept below. A query at a frame is then a lookup, and only the actions in
//!   the query's own frame are stepped. [`Membership::is_member_at_place`] answers the filter's question without
//!   cloning a table. The answers are the uncached fold's, exactly (membership/tests.rs's row).

use std::collections::BTreeMap;

use crate::agree::is_leave;
use crate::entry::{SignedEntry, tie_rank};
use crate::gov::{Admit, MAX_MEMBERS, ROLE_ADMIN, Remove, RemoveReason, Return};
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
    /// An admin's kick, `Remove{key, Admin}`, or its game's automatic one on a proof, `Remove{key, Split}`: the same
    /// rule; `reason` is only told (the split-on-proof item).
    Kick { key: MemberKey, reason: RemoveReason },
    /// `Remove{key, Departed}`: the author's own departure, or an admin's of another key (ruling (a)).
    Departed { key: MemberKey },
    /// `Return{key}`: an admin's game lets another member's new game in, in place of its old one (M3 A8, 1i).
    Return { key: MemberKey },
}

impl GovOp {
    pub fn of(e: &SignedEntry) -> Option<GovOp> {
        if is_leave(e) {
            return Some(GovOp::Leave);
        }
        if let Some(r) = Remove::of(e) {
            return match r? {
                Remove { key, reason: reason @ (RemoveReason::Admin | RemoveReason::Split) } => {
                    Some(GovOp::Kick { key, reason })
                }
                Remove { key, reason: RemoveReason::Departed } => Some(GovOp::Departed { key }),
                Remove { reason: RemoveReason::Silent, .. } => None,
            };
        }
        if let Some(r) = Return::of(e) {
            return Some(GovOp::Return { key: r?.key });
        }
        let a = Admit::of(e)??;
        Some(GovOp::Admit { key: a.key, role: a.role })
    }

    /// Steps `table` by this action of `author` (module doc's rule). Returns whether it had an effect: the table changed,
    /// or a `Return` opened a membership anew, which leaves the table as it was.
    pub fn step(self, author: MemberKey, table: &mut BTreeMap<MemberKey, u32>) -> bool {
        self.step_rows(author, table)
    }

    /// [`GovOp::step`] over any [`Rows`]: a table, or changes over a borrowed one.
    fn step_rows(self, author: MemberKey, t: &mut impl Rows) -> bool {
        fn take(t: &mut impl Rows, k: MemberKey) -> bool {
            let was = t.role(&k).is_some();
            if was {
                t.set(k, None);
            }
            was
        }
        let admin = t.role(&author).is_some_and(|r| r & ROLE_ADMIN != 0);
        match self {
            GovOp::Leave => take(t, author),
            // A role of 0 makes no member row, as pe-world's `set_member` stores none.
            // (C1) Never past the cap: a new key into a full table opens nothing.
            GovOp::Admit { key, role } if admin && role != 0 && t.role(&key).is_none() && t.count() < MAX_MEMBERS => {
                t.set(key, Some(role));
                true
            }
            GovOp::Kick { key, .. } if admin && key != author => take(t, key),
            // Ruling (a): another key's departure is an admin's to write; a member's own is as its `Leave`.
            GovOp::Departed { key } if t.role(&author).is_some() && (key == author || admin) => take(t, key),
            // Option A (the user's rulings of 2026-12-08): a forged admin claim, an `Admit` or a kick by a member
            // without ADMIN (its own kick included: the ADMIN check comes first), or (ruling (a), 2026-12-10) its
            // departure of another key, takes no effect of its own, and its author's row closes here, as by its own
            // `Leave`. A key with no row is no claimant.
            GovOp::Return { key } if admin && key != author => t.role(&key).is_some(),
            GovOp::Admit { .. } | GovOp::Kick { .. } if !admin && t.role(&author).is_some() => take(t, author),
            // One naming its own author is no claim over anyone.
            GovOp::Return { key } if !admin && key != author && t.role(&author).is_some() => take(t, author),
            GovOp::Departed { key } if key != author && !admin && t.role(&author).is_some() => take(t, author),
            _ => false,
        }
    }
}

/// A member table as [`GovOp::step_rows`] steps it: each key's role bits, `None` for no row.
trait Rows {
    fn role(&self, k: &MemberKey) -> Option<u32>;
    fn set(&mut self, k: MemberKey, role: Option<u32>);
    /// How many keys have a row.
    fn count(&self) -> usize;
}

impl Rows for BTreeMap<MemberKey, u32> {
    fn role(&self, k: &MemberKey) -> Option<u32> {
        self.get(k).copied()
    }

    fn count(&self) -> usize {
        self.len()
    }

    fn set(&mut self, k: MemberKey, role: Option<u32>) {
        match role {
            Some(r) => {
                self.insert(k, r);
            }
            None => {
                self.remove(&k);
            }
        }
    }
}

/// Changes over a borrowed table, newest last: one frame's actions stepped without cloning the table
/// ([`Membership::is_member_at_place`]). A frame holds few actions, so a list is enough.
struct Overlay<'a> {
    base: &'a BTreeMap<MemberKey, u32>,
    changes: Vec<(MemberKey, Option<u32>)>,
}

impl Rows for Overlay<'_> {
    fn role(&self, k: &MemberKey) -> Option<u32> {
        match self.changes.iter().rev().find(|(c, _)| c == k) {
            Some((_, r)) => *r,
            None => self.base.get(k).copied(),
        }
    }

    fn set(&mut self, k: MemberKey, role: Option<u32>) {
        self.changes.push((k, role));
    }

    fn count(&self) -> usize {
        let mut n = self.base.len();
        let mut seen: Vec<MemberKey> = Vec::new();
        for (k, _) in self.changes.iter().rev() {
            if seen.contains(k) {
                continue;
            }
            seen.push(*k);
            match (self.base.contains_key(k), self.role(k).is_some()) {
                (false, true) => n += 1,
                (true, false) => n -= 1,
                _ => {}
            }
        }
        n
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
    /// The cache (module doc): for each frame that holds an action, the table after every action stamped at or below
    /// it. A function of the fields above, so the derived equality still compares folds.
    after: BTreeMap<Frame, BTreeMap<MemberKey, u32>>,
    /// Beside each table of `after`: how each key's newest membership opened, by the actions up to there.
    opened: BTreeMap<Frame, BTreeMap<MemberKey, Opening>>,
}

/// How a key's newest membership opened ([`Membership::opening`]): where, and whether by a `Return` rather than an `Admit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Opening {
    pub at: GovPlace,
    pub by_return: bool,
}

/// The least (place, id) key at frame `s`: every key of an action stamped `s` sorts at or after it. Sound only while
/// each id type's `Default` is its least value (all-zero bytes under the derived `Ord`); a test pins that
/// (`the_id_types_defaults_are_their_least_values`, @engine-architect's nit).
fn first_at(s: Frame) -> (GovPlace, EntryRef) {
    ((s, 0, MemberKey::default(), ChainId::default(), 0), EntryRef::default())
}

impl Membership {
    /// A fold from `table` at frame `base`: genesis's roles at frame 0, or a joiner's imported table at its import
    /// frame. A key with role bits 0 is no member.
    pub fn at(base: Frame, table: impl IntoIterator<Item = (MemberKey, u32)>) -> Membership {
        let start = table.into_iter().filter(|(_, r)| *r != 0).collect();
        Membership { base, start, ..Membership::default() }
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
        let new = self.ops.insert((gov_place(e), e.id()), op).is_none();
        if new {
            self.refold_from(e.entry.stamp);
        }
        new.then_some(e.entry.stamp)
    }

    /// Takes out an entry no longer served. Returns its stamp if the fold held it.
    pub fn remove(&mut self, e: &SignedEntry) -> Option<Frame> {
        GovOp::of(e)?;
        self.ops.remove(&(gov_place(e), e.id()))?;
        self.refold_from(e.entry.stamp);
        Some(e.entry.stamp)
    }

    /// The membership actions held, in place order, then by entry id within a place.
    pub fn ops(&self) -> impl Iterator<Item = (&GovPlace, &GovOp)> + '_ {
        self.ops.iter().map(|((p, _), op)| (p, op))
    }

    /// The table of the state at `frame`: every action stamped below it applied, none of its own (module doc). Below
    /// the base it is the starting table.
    pub fn table_at(&self, frame: Frame) -> BTreeMap<MemberKey, u32> {
        self.below(frame).clone()
    }

    /// The table just before the second-phase place `p` within its frame: what an entry at `p` is judged against.
    /// For a hand input (first phase) at frame f it is [`Membership::table_at`] f. Neither branch of a fork at `p` is
    /// in it.
    pub fn table_before(&self, p: &GovPlace) -> BTreeMap<MemberKey, u32> {
        let mut table = self.below(p.0).clone();
        for ((q, _), op) in self.in_frame(p.0).take_while(|((q, _), _)| q < p) {
            op.step(q.2, &mut table);
        }
        table
    }

    /// Whether `key` is a member at `frame` ([`Membership::table_at`]).
    pub fn is_member_at(&self, key: &MemberKey, frame: Frame) -> bool {
        self.below(frame).contains_key(key)
    }

    /// The member filter's question (M2 F4b): is `key` a member where an entry of its applies? A hand input (first
    /// phase, `place` `None`) at `frame` is judged by [`Membership::table_at`]; any other entry by
    /// [`Membership::table_before`] its place, whose frame is `frame`. Clones no table.
    pub fn is_member_at_place(&self, key: &MemberKey, frame: Frame, place: Option<&GovPlace>) -> bool {
        let Some(p) = place else {
            return self.is_member_at(key, frame);
        };
        debug_assert_eq!(p.0, frame, "a place lies in its own frame");
        let mut rows = Overlay { base: self.below(p.0), changes: Vec::new() };
        for ((q, _), op) in self.in_frame(p.0).take_while(|((q, _), _)| q < p) {
            op.step_rows(q.2, &mut rows);
        }
        rows.role(key).is_some()
    }

    /// Where `key`'s newest membership opened: the place of the last `Admit` or `Return` naming it that an admin wrote and
    /// that had its effect. `None` for a member since the starting table, and for a key never let in. It stands after
    /// the membership has closed. One stamped at the last frame opens nothing: no frame follows. A forged claim never
    /// opens one, though it has an effect (its author's).
    pub fn opening(&self, key: &MemberKey) -> Option<Opening> {
        self.opened.last_key_value().and_then(|(_, o)| o.get(key)).copied()
    }

    /// Whether an `Admit` of `key` stamped `at`, written by another member, was an admin's at its place. It needn't have opened
    /// anything: of two admins who let the same player in, only the first does. `None` if the fold holds no such `Admit`.
    pub fn let_in_at(&self, key: &MemberKey, at: Frame) -> Option<bool> {
        let mut rows = Overlay { base: self.below(at), changes: Vec::new() };
        let mut found = None;
        for ((p, _), op) in self.in_frame(at) {
            if matches!(op, GovOp::Admit { key: k, role } if k == key && *role != 0) && p.2 != *key {
                let admin = rows.role(&p.2).is_some_and(|r| r & ROLE_ADMIN != 0);
                found = Some(found.unwrap_or(false) || admin);
            }
            op.step_rows(p.2, &mut rows);
        }
        found
    }

    /// Whether the held membership entry `e` has an effect where it applies ([`GovOp::step`]). `None` if the fold doesn't
    /// hold it.
    pub fn takes_effect(&self, e: &SignedEntry) -> Option<bool> {
        self.effect_of((gov_place(e), e.id()))
    }

    /// The action held at `p` (the first by entry id, should a fork hold two there), and whether it has an effect.
    pub fn action_at(&self, p: &GovPlace) -> Option<(GovOp, bool)> {
        let (k, op) = self.in_frame(p.0).find(|((q, _), _)| q == p)?;
        Some((*op, self.effect_of(*k)?))
    }

    fn effect_of(&self, k: (GovPlace, EntryRef)) -> Option<bool> {
        let op = *self.ops.get(&k)?;
        let mut rows = Overlay { base: self.below(k.0.0), changes: Vec::new() };
        for ((q, _), o) in self.in_frame(k.0.0).take_while(|(q, _)| *q < &k) {
            o.step_rows(q.2, &mut rows);
        }
        Some(op.step_rows(k.0.2, &mut rows))
    }

    /// The table at `frame`, after every action stamped below it: the cache's newest table below `frame`, or the
    /// starting table.
    fn below(&self, frame: Frame) -> &BTreeMap<MemberKey, u32> {
        self.after.range(..frame).next_back().map_or(&self.start, |(_, t)| t)
    }

    /// The actions stamped `s`, in place order.
    fn in_frame(&self, s: Frame) -> impl Iterator<Item = (&(GovPlace, EntryRef), &GovOp)> + '_ {
        self.ops.range(first_at(s)..).take_while(move |((p, _), _)| p.0 == s)
    }

    /// The cache from stamp `s` up: drops every table at or above `s`, and refolds them from the newest kept below.
    fn refold_from(&mut self, s: Frame) {
        drop(self.after.split_off(&s));
        drop(self.opened.split_off(&s));
        let mut table = self.after.range(..s).next_back().map_or_else(|| self.start.clone(), |(_, t)| t.clone());
        let mut opened = self.opened.last_key_value().map_or_else(BTreeMap::new, |(_, o)| o.clone());
        let mut frame: Option<Frame> = None;
        for ((p, _), op) in self.ops.range(first_at(s)..) {
            if let Some(f) = frame.filter(|f| *f != p.0) {
                self.after.insert(f, table.clone());
                self.opened.insert(f, opened.clone());
            }
            frame = Some(p.0);
            let admin = table.get(&p.2).is_some_and(|r| r & ROLE_ADMIN != 0);
            let effect = op.step(p.2, &mut table);
            if let GovOp::Admit { key, .. } | GovOp::Return { key } = op
                && admin
                && effect
                && p.0 != Frame(u64::MAX)
            {
                opened.insert(*key, Opening { at: *p, by_return: matches!(op, GovOp::Return { .. }) });
            }
        }
        if let Some(f) = frame {
            self.after.insert(f, table);
            self.opened.insert(f, opened);
        }
    }
}

#[cfg(test)]
mod tests;
