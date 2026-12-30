//! Membership by stamp (M2 F4a; the M2 design note "frame signatures replace the vote", 5.1 and 5.5).
//!
//! - **The rule** is [`GovTable`]'s (table.rs): what each membership entry does to the table at its own place in the
//!   replica's apply order, and only if its author is a member there. `Admit`, `Leave`, an admin's kick (`Remove{k, Admin}`,
//!   or `Remove{k, Split}` on a proof), `Remove{k, Departed}`, `Return{k}` (M3 A8, 1i), `SetStanding`, `SetMatrix` and a
//!   game's report of a relation are all stamped actions. A silence vote (`Remove{k, Silent}`) and a `Voter` change no
//!   membership.
//! - **A membership's opening** ([`Membership::opening`]) is the place of the last `Admit` or `Return` that opened it. The table has its frame
//!   too ([`crate::table::Member::since`]), for the rule.
//!   What a key promised or announced before its opening belongs to an earlier membership (pe-agree).
//! - **One rule, two users.** [`GovTable::judge`] alone says what an action does at its place. pe-replica's world applies
//!   these entries at their frames in the replay's order and acts on its verdict (pe-replica peworld.rs). So the world's
//!   member table at a frame is the fold of every entry it was served, and a late `Admit`, `Leave` or kick re-runs from
//!   its stamp like any late entry. [`Membership`] steps by the same verdicts for what has no world: pe-agree's keep
//!   rule, h and whose frame signatures count (M2 F4b). pe-replica's cross-check row steps both over the same streams.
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
//! - **A member without hands:** where the world can't make a new member's body or hands (an id taken, a spawn place out
//!   of range), it records the member all the same (`World::admission`), so its table stays this fold. pe-replica's
//!   tests/membership.rs pins it (`an_admit_whose_spawn_fails_still_records_the_member_as_the_fold_does`).
//! - **The cache** (M2 F4b, world-chunks/f4b-plan.md "The fold's cache"): F4b's member filter asks the fold once per
//!   served entry, so an answer can't cost a fold from the start. For each frame that holds an action, the fold keeps
//!   the table after every action stamped at or below it. An `insert` or `remove` drops the tables from its stamp up
//!   and refolds them from the newest one kept below. A query at a frame is then a lookup, and only the actions in
//!   the query's own frame are stepped. [`Membership::is_member_at_place`] answers the filter's question without
//!   cloning a table, unless an action before it in its own frame changes one. The answers are the uncached fold's, exactly (membership/tests.rs's row).

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::agree::is_leave_payload;
use crate::entry::{Entry, SignedEntry, tie_rank};
use crate::gov::{Admit, GovReport, Remove, RemoveReason, Return, claim_of, is_malformed_proof, proof_of};
use crate::ids::{ChainId, EntryRef, Frame, MemberKey};
use crate::table::{ADMIN_ROLE, CLAIMS, GovTable, Held, Relation, RoleId, SetMatrix, SetStanding, Verdict};

/// Where an entry applies among its frame's second-phase entries: stamp, tie rank, author, chain, seq (module doc).
pub type GovPlace = (Frame, u64, MemberKey, ChainId, u64);

/// `e`'s [`GovPlace`] on line `e.entry.line`.
pub fn gov_place(e: &SignedEntry) -> GovPlace {
    let x = &e.entry;
    (x.stamp, tie_rank(x.line, x.stamp, &x.author), x.author, x.chain, x.seq)
}

/// A membership entry's action, read from its payload (module doc). Anything else, a malformed payload included, is
/// no membership action: [`GovOp::of`] is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GovOp {
    /// The author's own `Leave`.
    Leave,
    /// An `Admit` of `key`, with the role an admin names, if any, and what the player is to the author.
    Admit { key: MemberKey, held: Option<Held>, relation: Relation },
    /// An admin's kick, `Remove{key, Admin}`, or its game's automatic one on a proof, `Remove{key, Split}`: the same
    /// rule; `reason` is only told (the split-on-proof item).
    Kick { key: MemberKey, reason: RemoveReason },
    /// `Remove{key, Departed}`: the author's own departure, or an admin's of another key (ruling (a)).
    Departed { key: MemberKey },
    /// `Return{key}`: another member's new game is let in in place of its old one (M3 A8, 1i). `asked`: with the player's
    /// own request to this author on this line.
    Return { key: MemberKey, asked: Option<Asked> },
    /// An admin's decision about a player.
    Standing(SetStanding),
    /// What `key` is to the author's player.
    Relation { key: MemberKey, relation: Relation },
    /// An admin's change of the matrix or the roles.
    Matrix(SetMatrix),
}

/// What a player's own request to come back says ([`crate::gov::BackRequest`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The frame at which the membership it is about opened.
    pub since: Frame,
    /// The last frame it counts at.
    pub until: Frame,
}

/// A membership entry as [`GovTable::judge`] takes it: its action, who wrote it for which frame, and what it carries to prove
/// that its author had the right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    pub by: MemberKey,
    pub at: Frame,
    pub op: GovOp,
    pub proof: Vec<Given>,
}

/// What one entry of a proof says: that `by` gave somebody a right to claim something, at `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Given {
    pub by: MemberKey,
    pub at: Frame,
    pub to: GivenTo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GivenTo {
    Player(MemberKey),
    /// Whoever holds this role.
    Role(RoleId),
}

impl Given {
    /// What `e` says it gave, if it gave a right to claim something.
    fn of(e: &SignedEntry) -> Option<Given> {
        // Named rights tell by themselves; for a role, and for what the matrix gives, its author tells.
        let gives = |held: Held, told: bool| held.own.map_or(held.role == ADMIN_ROLE || told, |r| r & CLAIMS != 0);
        let to = match (GovOp::of(e)?, claim_of(&e.entry)?) {
            (GovOp::Admit { key, held, .. }, p) => {
                let told = Admit::decode(p)??.gives;
                held.map_or(told, |h| gives(h, told)).then_some(GivenTo::Player(key))
            }
            (GovOp::Relation { key, .. }, p) => GovReport::decode(p)??.gives.then_some(GivenTo::Player(key)),
            (GovOp::Standing(s), _) => s.chosen.filter(|h| gives(*h, s.gives)).map(|_| GivenTo::Player(s.key)),
            (GovOp::Matrix(SetMatrix::Rights { role, rights }), _) => {
                (rights & CLAIMS != 0).then_some(GivenTo::Role(role))
            }
            _ => None,
        }?;
        Some(Given { by: e.entry.author, at: e.entry.stamp, to })
    }
}

impl Act {
    /// The action of an entry that isn't signed yet, without a proof.
    pub fn of_own(e: &Entry) -> Option<Act> {
        let op = GovOp::of_entry(e)?;
        Some(Act { by: e.author, at: e.stamp, op, proof: Vec::new() })
    }

    /// `None` for an entry that is no membership action.
    pub fn of(e: &SignedEntry) -> Option<Act> {
        let op = GovOp::of(e)?;
        // On this line, and each saying that it gave something; what comes after one that doesn't counts for nothing.
        let proof = (proof_of(e).iter()).map_while(|p| Given::of(p).filter(|_| p.entry.line == e.entry.line)).collect();
        Some(Act { by: e.entry.author, at: e.entry.stamp, op, proof })
    }
}

impl GovOp {
    /// The player a report is about.
    pub fn reported(&self) -> Option<MemberKey> {
        match self {
            GovOp::Relation { key, .. } => Some(*key),
            _ => None,
        }
    }

    /// Whether it is of a kind that can give `key` a right: about them, or a change of a role's rights.
    pub fn can_give(&self, key: &MemberKey) -> bool {
        match self {
            GovOp::Admit { key: k, .. } | GovOp::Relation { key: k, .. } => k == key,
            GovOp::Standing(s) => s.key == *key && s.chosen.is_some(),
            GovOp::Matrix(m) => matches!(m, SetMatrix::Rights { .. }),
            _ => false,
        }
    }

    /// Whether it claims something over another member, for which its author needs a right (table.rs).
    pub fn is_claim(&self, author: MemberKey) -> bool {
        match self {
            GovOp::Admit { .. } | GovOp::Kick { .. } | GovOp::Standing(_) => true,
            GovOp::Departed { key } => *key != author,
            GovOp::Return { key, asked } => *key != author && asked.is_none(),
            GovOp::Leave | GovOp::Relation { .. } | GovOp::Matrix(_) => false,
        }
    }

    pub fn of(e: &SignedEntry) -> Option<GovOp> {
        GovOp::of_entry(&e.entry)
    }

    pub fn of_entry(e: &Entry) -> Option<GovOp> {
        let p = claim_of(e)?;
        // Never one with a proof: a `Leave` needs none.
        if is_leave_payload(&e.payload) {
            return Some(GovOp::Leave);
        }
        if is_malformed_proof(p) {
            return None;
        }
        if let Some(r) = Remove::decode(p) {
            return match r? {
                Remove { key, reason: reason @ (RemoveReason::Admin | RemoveReason::Split) } => {
                    Some(GovOp::Kick { key, reason })
                }
                Remove { key, reason: RemoveReason::Departed } => Some(GovOp::Departed { key }),
                Remove { reason: RemoveReason::Silent, .. } => None,
            };
        }
        if let Some(r) = Return::decode(p) {
            let r = r?;
            // A request to somebody else, or from another line, is none.
            let mine = |q: &crate::gov::BackRequest| q.asked == e.author && q.line == e.line;
            let asked = r.request.filter(mine).map(|q| Asked { since: q.since, until: q.until });
            return Some(GovOp::Return { key: r.key, asked });
        }
        if let Some(s) = SetStanding::decode(p) {
            return Some(GovOp::Standing(s?));
        }
        if let Some(r) = GovReport::decode(p) {
            let GovReport { key, relation, .. } = r?;
            return Some(GovOp::Relation { key, relation });
        }
        if let Some(m) = SetMatrix::decode(p) {
            return Some(GovOp::Matrix(m?));
        }
        let a = Admit::decode(p)??;
        Some(GovOp::Admit { key: a.key, held: a.held, relation: a.relation })
    }

    /// Whether `e` is meant for one of these and isn't well formed.
    pub fn is_malformed(e: &SignedEntry) -> bool {
        let Some(payload) = claim_of(&e.entry) else { return false };
        is_malformed_proof(payload)
            || matches!(Remove::decode(payload), Some(None))
            || matches!(Return::decode(payload), Some(None))
            || matches!(SetStanding::decode(payload), Some(None))
            || matches!(GovReport::decode(payload), Some(None))
            || matches!(SetMatrix::decode(payload), Some(None))
            || matches!(Admit::decode(payload), Some(None))
    }

    /// The member whose membership it is about, if it can open or close one: its author's for a `Leave`.
    pub fn about(&self, author: MemberKey) -> Option<MemberKey> {
        match self {
            GovOp::Leave => Some(author),
            GovOp::Admit { key, .. }
            | GovOp::Kick { key, .. }
            | GovOp::Departed { key }
            | GovOp::Return { key, .. }
            | GovOp::Standing(SetStanding { key, .. }) => Some(*key),
            GovOp::Relation { .. } | GovOp::Matrix(_) => None,
        }
    }
}

/// The membership fold over the entries a replica is served (module doc): a starting table at a base frame, and every
/// membership entry stamped at or above it, by place. Two branches of a fork share a place; both are held, ordered by
/// entry id, so the fold stays a function of the set. Which branch counts is the fork rule's to decide, not the fold's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Membership {
    base: Frame,
    start: GovTable,
    ops: BTreeMap<(GovPlace, EntryRef), Act>,
    /// The cache (module doc): for each frame that holds an action, the table after every action stamped at or below
    /// it. A function of the fields above, so the derived equality still compares folds.
    after: BTreeMap<Frame, GovTable>,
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
        Membership::on(base, GovTable::of_rights(base, table))
    }

    /// A fold from the whole table at frame `base`.
    pub fn on(base: Frame, start: GovTable) -> Membership {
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
        let act = Act::of(e)?;
        let new = self.ops.insert((gov_place(e), e.id()), act).is_none();
        if new {
            self.refold_from(e.entry.stamp);
        }
        new.then_some(e.entry.stamp)
    }

    /// This fold with further actions in it, also ones stamped below its base: down there it goes by its starting table, as it does
    /// for every frame below its base.
    pub fn with<'a>(&self, more: impl IntoIterator<Item = &'a SignedEntry>) -> Membership {
        let mut out = self.clone();
        for e in more {
            out.base = out.base.min(e.entry.stamp);
            _ = out.insert(e);
        }
        out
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
        self.ops.iter().map(|((p, _), act)| (p, &act.op))
    }

    /// The table of the state at `frame`: every action stamped below it applied, none of its own (module doc). Below
    /// the base it is the starting table.
    pub fn gov_at(&self, frame: Frame) -> &GovTable {
        self.below(frame)
    }

    /// The members of [`Membership::gov_at`] with their rights.
    pub fn table_at(&self, frame: Frame) -> BTreeMap<MemberKey, u32> {
        self.below(frame).all_rights().collect()
    }

    /// The table just before the second-phase place `p` within its frame: what an entry at `p` is judged against.
    /// For a hand input (first phase) at frame f it is [`Membership::table_at`] f. Neither branch of a fork at `p` is
    /// in it.
    pub fn gov_before(&self, p: &GovPlace) -> Cow<'_, GovTable> {
        self.stepped_to(p.0, |(q, _)| q < p)
    }

    /// The members of [`Membership::gov_before`] with their rights.
    pub fn table_before(&self, p: &GovPlace) -> BTreeMap<MemberKey, u32> {
        self.gov_before(p).all_rights().collect()
    }

    /// Whether `key` is a member at `frame` ([`Membership::table_at`]).
    pub fn is_member_at(&self, key: &MemberKey, frame: Frame) -> bool {
        self.below(frame).contains(key)
    }

    /// The member filter's question (M2 F4b): is `key` a member where an entry of its applies? A hand input (first
    /// phase, `place` `None`) at `frame` is judged by [`Membership::table_at`]; any other entry by
    /// [`Membership::table_before`] its place, whose frame is `frame`. Clones a table
    /// only where an action comes before it in its frame.
    pub fn is_member_at_place(&self, key: &MemberKey, frame: Frame, place: Option<&GovPlace>) -> bool {
        let Some(p) = place else {
            return self.is_member_at(key, frame);
        };
        debug_assert_eq!(p.0, frame, "a place lies in its own frame");
        self.gov_before(p).contains(key)
    }

    /// The last frame up to `frame` that holds a membership action. Between two such frames nobody comes or goes.
    pub fn last_action_by(&self, frame: Frame) -> Option<Frame> {
        self.after.range(..=frame).next_back().map(|(f, _)| *f)
    }

    /// Where `key`'s newest membership opened: the place of the last `Admit` or `Return` naming it that
    /// had its effect. `None` for a member since the starting table, and for a key never let in. It stands after
    /// the membership has closed. One stamped at the last frame opens nothing: no frame follows. A forged claim never
    /// opens one, though it has an effect (its author's).
    pub fn opening(&self, key: &MemberKey) -> Option<Opening> {
        self.opened.last_key_value().and_then(|(_, o)| o.get(key)).copied()
    }

    /// Whether an `Admit` of `key` stamped `at`, written by another member, was at its place by somebody who may let in. It
    /// needn't have opened anything: of two admins who let the same player in, only the first does. `None` if the fold holds no
    /// such `Admit`.
    pub fn let_in_at(&self, key: &MemberKey, at: Frame) -> Option<bool> {
        let mut found = None;
        for (k, act) in self.in_frame(at) {
            let author = act.by;
            if matches!(&act.op, GovOp::Admit { key: named, .. } if named == key) && author != *key {
                let before = self.stepped_to(at, |q| q < k);
                found = Some(found.unwrap_or(false) || before.may_admit(&author));
            }
        }
        found
    }

    /// Whether the held membership entry `e` has an effect where it applies ([`Verdict::has_effect`]). `None` if the fold
    /// doesn't hold it.
    pub fn takes_effect(&self, e: &SignedEntry) -> Option<bool> {
        self.verdict_of(&(gov_place(e), e.id())).map(|v| v.has_effect())
    }

    /// The action held at `p` (the first by entry id, should a fork hold two there), and what it does.
    pub fn action_at(&self, p: &GovPlace) -> Option<(GovOp, Verdict)> {
        let (k, act) = self.in_frame(p.0).find(|((q, _), _)| q == p)?;
        Some((act.op.clone(), self.verdict_of(k)?))
    }

    /// Whose membership the action held at `p` ended, if any: whom a kick or a departure names, whoever left, and the author of
    /// a forged claim, whomever that names.
    pub fn closes(&self, p: &GovPlace) -> Option<MemberKey> {
        self.action_at(p)?.1.closes(p.2)
    }

    fn verdict_of(&self, k: &(GovPlace, EntryRef)) -> Option<Verdict> {
        let act = self.ops.get(k)?;
        Some(self.stepped_to(act.at, |q| q < k).judge(act))
    }

    /// The table of `frame` with those of the frame's own actions applied that come first, up to the first that isn't
    /// `before`.
    fn stepped_to(&self, frame: Frame, before: impl Fn(&(GovPlace, EntryRef)) -> bool) -> Cow<'_, GovTable> {
        let mut t = Cow::Borrowed(self.below(frame));
        for (_, act) in self.in_frame(frame).take_while(|(q, _)| before(q)) {
            // One that changes nothing needs no copy.
            if t.judge(act).changes_table() {
                t.to_mut().step(act);
            }
        }
        t
    }

    /// The table at `frame`, after every action stamped below it: the cache's newest table below `frame`, or the
    /// starting table.
    fn below(&self, frame: Frame) -> &GovTable {
        self.after.range(..frame).next_back().map_or(&self.start, |(_, t)| t)
    }

    /// The actions stamped `s`, in place order.
    fn in_frame(&self, s: Frame) -> impl Iterator<Item = (&(GovPlace, EntryRef), &Act)> + '_ {
        self.ops.range(first_at(s)..).take_while(move |((p, _), _)| p.0 == s)
    }

    /// The cache from stamp `s` up: drops every table at or above `s`, and refolds them from the newest kept below.
    fn refold_from(&mut self, s: Frame) {
        drop(self.after.split_off(&s));
        drop(self.opened.split_off(&s));
        let mut table = self.after.range(..s).next_back().map_or_else(|| self.start.clone(), |(_, t)| t.clone());
        let mut opened = self.opened.last_key_value().map_or_else(BTreeMap::new, |(_, o)| o.clone());
        let mut frame: Option<Frame> = None;
        for ((p, _), act) in self.ops.range(first_at(s)..) {
            if let Some(f) = frame.filter(|f| *f != p.0) {
                self.after.insert(f, table.clone());
                self.opened.insert(f, opened.clone());
            }
            frame = Some(p.0);
            if let Some(key) = table.step(act).opens().filter(|_| p.0 != Frame(u64::MAX)) {
                opened.insert(key, Opening { at: *p, by_return: matches!(act.op, GovOp::Return { .. }) });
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
