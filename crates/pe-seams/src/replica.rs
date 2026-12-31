//! Seam S2, the replica: one domain's deterministic state machine with its rollback loop (replica.md 1, 8).
//!
//! **Who does what** (agreed by WS-state, WS-world and WS-diverge; v0 settles the names):
//! - **pe-replica** implements [`Replica`]. It owns the order of work inside a frame ([`Stage`]), keyframes, save
//!   and restore, the rollback loop, the physics part of the root, repair rung 1, [`Replica::physics_image`], the
//!   receiver of a repair import, and the frame view (S5).
//! - **pe-world** owns the store, the edit and conflict rules, permission checks (as outcomes, inside the step), the
//!   hash tree and the tree calls of [`Tree`] (`node`, `export`, `object_hashes`, `verify`). pe-replica reaches them
//!   through [`Replica::tree`], on a root it holds.
//! - **Keyframes stay inside the replica.** pe-agree and pe-diverge never handle them: they see roots, trees,
//!   images, imports and outcomes. Nobody outside restores an arbitrary state.
//! - **The driver** (pe-app's simulation thread, and the harness) runs: deliver messages to S3, `submit` local
//!   entries, `tick`, [`Replica::advance`] to the present, hand S3 the frame signatures due
//!   ([`Replica::sig_points_due`]), and S3's events to pe-diverge. That loop is one function, which WS-state writes
//!   in pe-replica (`drive`), so the harness tests the loop that ships (@harness-eng's DESIGN.md 3.2). (Under the
//!   vote it also gave S3 the roots it asked for and passed the source's final cut to the replica's finalize: both
//!   went, the cut calls in F6's cut retirement, 2026-12-17.)
//!
//! **Kept state** (the user's ruling that every limit is a duration): the floor (the newest final cut), my last
//! agreed cut `Cv` if older, and the roots of the final cuts within `T_keep` (1.5 s by default, at least the last 2
//! cuts), which are served to peers for repair (divergence.md 11.1, 14); also my root at a cut I diverged at, until
//! a later `finalize` agrees, my current root at each cut not yet final that I voted on, and each root a donor is
//! serving to a resync or a join, for as long as it names it ([`Replica::set_served`], S2 v1.9). Merge bases are kept
//! apart (M2).
//!
//! **Only `finalize` moved `Cv` and the floor** (v1, after @design-reviewer's High on pe-diverge ff37b4fd), while the
//! vote ran. `finalize` went in F6's cut retirement (2026-12-17): the floor moves by time (replica.md 14.2).
//!
//! **The tree** (v1, with @world-model, world-model.md 6.2 r12, and @diverge-eng): upper levels by name, a domain's
//! objects trie by nibble prefix ([`TreePath`]), and [`Node::hash`], the one definition of every node's hash.
//!
//! **Provisional:** [`Reason`]'s variants (@world-model fills in its fields as pe-world is written); [`PhysicsImage`]
//! as one blob (chunking by hash comes with the Bulk lane). **Not yet in the trait:** the M2 calls for the merge and
//! background replay (a fork at a frame, per-group restore and step, the per-frame footprint).

use core::time::Duration;
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bytes::Bytes;

use crate::agree::{ChainHead, Cut, CutRef, VoidReason};
use crate::cubes::CubeNode;
use crate::entry::{DomainId, SignedEntry};
use crate::far::Answer;
use crate::frames::{OwnFeet, SigCounts, SigPoint};
use crate::ids::{ChainId, EntryRef, Frame, Hash, Hasher, LineId, MemberKey, ObjectId};
use crate::placed::Placed;
use crate::presence::walking::{Came, Gave, Left, NotTaken, Wanted};
use crate::statement::Part;
use crate::time::{HostTime, SimRate};
use crate::view::FrameView;
use pe_core::coords::CellKey;

// ---- outcomes ------------------------------------------------------------------------------------------------------

/// A row's or an object's version: the entry that last wrote it, and the op's index in that entry
/// (world-model.md 7.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub entry: EntryRef,
    pub op: u32,
}

/// A field of a component, as a refusal names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FieldPath {
    /// The component id (128 bits, world-model.md 10).
    pub component: u128,
    pub field: u32,
}

/// What a verdict takes that isn't here ([`Outcome::NotHere`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Needs {
    /// This object. It may lie in a cell this machine doesn't have, or not exist at all.
    Object(ObjectId),
    /// Everything that hangs below this object, which is here: there may be more than this machine has.
    ChildrenOf(ObjectId),
}

/// What every machine computes for an entry at its place in the agreed order (world-model.md 7.7). Outcomes are a
/// function of the state and the entry; they are not hashed, the state they produce is. `Unknown` and `Dropped` are
/// the replica's, in its change records (S5's `StepRecord`); the world model never returns them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Applied {
        /// The objects it created, in op order.
        created: Vec<ObjectId>,
        /// The versions it overwrote (a plain write after another's).
        overwrote: Vec<Version>,
        notes: Vec<Note>,
        /// For an edit: the edit payload, in pe-world's codec, that undoes it (one-step revert, @api-eng's O4).
        /// WorldApi submits it as a new transaction with preconditions on the versions this one set.
        inverse: Option<Bytes>,
    },
    /// It changed nothing. One exception: a claim refused because its author lost the right without knowing marks them in the
    /// table of roles as having held one ([`crate::Verdict::Proven`]).
    Refused {
        /// The index of the op that failed, if one did.
        op: Option<u32>,
        reason: Reason,
    },
    /// In the final order, but this replica cannot know the verdict: it stepped the entry on a state that diverged,
    /// and a rung-2 import at `repaired_at` replaced that state without re-stepping it. One per entry of the cut's
    /// order from my last agreed cut up to `repaired_at`, recorded before `final_frame` passes it (S2 v1.5;
    /// @coordinator-opus). Where S3 no longer keeps a frame, only the entries I recorded there get
    /// one, since the others can't be listed; I never told a verdict for those. Not pending: the entry happened, and
    /// only its result is unknown here.
    /// Fetching the true verdicts from the repair source comes after M1.
    Unknown { repaired_at: CutRef },
    /// (S2 v1.44, regions) In the order, but this machine holds a part of the world, and what the verdict takes isn't in it: it
    /// changed nothing here, and whatever it would have changed here is open until that is loaded. Never a refusal: another
    /// machine may have applied it.
    NotHere { needs: Vec<Needs> },
    /// Not in the final order: this replica stepped the entry, but a final cut voided it, or left it out below its
    /// frame, so it is pending until a void (S3). `reason` is S3's ([`EntrySource::void_reason`]), and `Late` for a
    /// pending entry, as S3 voids it later. Recorded before `final_frame` passes the entry's frame (S2 v1.5;
    /// @coordinator-opus).
    Dropped { reason: VoidReason },
}

impl Outcome {
    /// Whether it is the same verdict on the entry as `other`, which another copy of the world gave (a merge's,
    /// divergence.md 9.3): the same in everything but which objects a script's or a shader's version moved or a removal took.
    /// Such an entry goes over every object with the script's data, and one copy can have some that the other hasn't.
    pub fn agrees(&self, other: &Outcome) -> bool {
        let said = |n: &&Note| !matches!(n, Note::Rekeyed(_) | Note::ScriptRemoved(_));
        match (self, other) {
            (
                Outcome::Applied { created, overwrote, notes, inverse },
                Outcome::Applied { created: c, overwrote: o, notes: n, inverse: i },
            ) => (created, overwrote, inverse) == (c, o, i) && notes.iter().filter(said).eq(n.iter().filter(said)),
            _ => self == other,
        }
    }
}

/// Something an applied entry did that its author may want to know. Like [`Reason`], the list grows, so it is
/// `non_exhaustive` (@design-reviewer's idea; @world-model, whose pe-world only builds and compares notes, agreed).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Note {
    /// A child it created or reparented under an object deleted earlier in the order became a root
    /// (world-model.md 7.5).
    Orphaned { object: ObjectId, deleted_by: EntryRef },
    /// It deleted an object that was already deleted.
    AlreadyDeleted { object: ObjectId, by: EntryRef },
    /// Op `op` changed nothing: it removed a component instance that was already gone (world-model.md 7.6).
    NoEffect { op: u32 },
    /// A forged admin claim (M2 F4b, option A; the user's rulings of 2026-12-08): an `Admit` or a `Remove{Admin}` whose
    /// author had a member row without the ADMIN bit at the entry's place. An entry applied with this note did NOT
    /// take its claimed effect (nobody was admitted or kicked): its effect is `author`'s own leave at its place, on
    /// every honest machine. Every reader of an applied `Admit` or `Remove` checks for this note first.
    ForgedAdmin { author: MemberKey },
    /// An admin's `Admit` of `key` recorded the member, but its body and hands couldn't be made (an id already taken,
    /// a spawn out of range, a refused write; pe-world's `World::admission`). The member plays without hands until a
    /// later admission makes them. For the joiner and the admins to be shown, so a member never silently has no body;
    /// pe-app doesn't show it yet, and its display is on M2 F6's list.
    SpawnFailed { key: MemberKey },
    /// An admin's decision to keep `key` out took it out, but there was no room to remember it: it can be let in again.
    NotKeptOut { key: MemberKey },
    /// It removed a script (world-model.md 7.9a). Such an entry names only the script, so who reads the changes learns
    /// here which objects it touched.
    ScriptRemoved(Arc<ScriptTook>),
    /// It committed a version that was current at once (a local script's or a shader's), and that moved the data of these
    /// objects, in id order: each with the version it had just before.
    Rekeyed(Arc<Vec<(ObjectId, Version)>>),
}

/// What went with a script, every list in object order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ScriptTook {
    /// The objects that went.
    pub gone: Vec<ObjectId>,
    /// What those that stayed lost: each component of the script, by its id, its mark too.
    pub lost: Vec<(ObjectId, u128)>,
    /// Every object whose version it moved, with the one it had just before: those in `lost`, and those a child went
    /// from.
    pub was: Vec<(ObjectId, Version)>,
}

/// Which limit on what guests make an edit would pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GuestLimit {
    /// The things this player made, and everything they made with the parts.
    Things,
    Parts,
    /// The same for all guests together, in one cube of 64 m.
    AllThings,
    AllParts,
    /// The scripts this player added.
    Scripts,
}

/// Why an entry was refused: pe-world's reasons, checked in the order of world-model.md 7.6. A refused entry
/// changes nothing, the same way on every machine. Provisional: @world-model owns the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reason {
    /// The payload does not decode canonically, or breaks a limit (4,096 ops, 1 MiB).
    Malformed,
    /// The author lacks the permission.
    NoPermission,
    /// Who may only change what they made themselves would change, move or delete `object`, or put something under it, and
    /// `maker` made it: world logic's key, all zero, for what came with the domain (world-model.md 7.8a).
    NotYours { object: ObjectId, maker: MemberKey },
    /// A guest would have made more than the domain takes from them, or from all guests in one place (7.8a).
    GuestLimit { which: GuestLimit, limit: u32 },
    /// An op would break a protection.
    Protected { owner: MemberKey },
    /// A precondition named an older version; `winner` wrote the current one.
    Stale { precondition: u32, current: Version, winner: EntryRef },
    /// An op on, or a component attached to, an object deleted earlier in the order.
    Deleted { object: ObjectId, by: EntryRef },
    /// No such object, and no tombstone.
    Unknown(ObjectId),
    /// A create of an id that already exists.
    Exists(ObjectId),
    /// A row of the wrong size, a value out of its kind, an unregistered component, or a field edits may not write.
    Invalid { field: Option<FieldPath> },
    /// A position past the supported range (world-model.md 4.3).
    OutOfRange,
    /// (S2 v1.45, regions) `object`, or what goes along with it, lies or would lie where the author isn't in range at the edit's
    /// frame (world-model.md 7.6).
    TooFar { object: ObjectId },
    /// (Regions) `object` would reach farther from its middle than the domain takes, `limit` metres, and farther than it did
    /// (world-model.md 3.5). Everybody would have to simulate it, wherever they are.
    TooWide { object: ObjectId, limit: u32 },
    /// A reparent that would make a cycle.
    Cycle,
    /// An op would put an object deeper than the world's depth limit (world-model.md 3.3).
    TooDeep { object: ObjectId, limit: u32 },
    /// The transaction would create more objects than one edit may (world-model.md 7.1).
    TooLarge { limit: u32 },
    /// The transaction would leave the world more collision shapes (`Shape` rows) than it may hold, `limit`, and more
    /// than it had: `count` is how many it would leave (world-model.md 7.1, 7.6 step 5). The whole edit is refused.
    TooManyShapes { limit: u32, count: u32 },
    /// The same where the limit goes by cell: a cell held `had` shapes, and the transaction would leave `adds` more there, past
    /// `limit`.
    TooManyShapesHere { limit: u32, had: u32, adds: u32 },
    /// The object is claimed by another hand; the first grab in the order wins (R5).
    Held { by: MemberKey },
    /// A grab that would take its member past `limit`, the number of objects it may hold at once (`max_claims`;
    /// world-model.md 8.1, "Agent powers").
    TooManyClaims { limit: u32 },
    /// A push over the per-push speed-change cap (`max_push_dv`), or one whose result would exceed the speed cap
    /// (`max_push_speed`); `limit` is that cap, in mm/s (world-model.md 8.1, "Speed-change caps on pushes").
    TooFast { limit: u32 },
    /// A grab beyond the hand's reach.
    OutOfReach,
    /// The author's cooldown on the object runs until `until`; it may grab it again from then (world-model.md 8.1).
    Cooldown { until: Frame },
    /// An input that moves another member's hand.
    NotYourHand,
    /// A transaction's new-object indices overlap.
    NewIndexOverlap,
    /// A script commit whose re-key would lose data on objects its committer may not edit (held by another member,
    /// or protected by another owner): the first 16 such objects in id order, and how many more (world-model.md 7.9;
    /// @coordinator-opus, @world-model; S2 v1.6).
    RekeyBlocked { objects: Vec<ObjectId>, more: u32 },
    /// A grab of the body the author's player body stands on, or of an ancestor of it (world-model.md 8.1).
    Supports,
    /// (M2, join alignment C1) An `Admit` of a new key into a session already holding `limit` members
    /// ([`crate::MAX_MEMBERS`]): it has no effect, as in pe-seams' membership fold, and its joiner is told the session
    /// is full.
    Full { limit: u32 },
    /// A commit of a new script into a world that already has `limit` of them (`pe_world::script::MAX_SCRIPTS`;
    /// logic.md 4.4). A new version of a script the world has is never refused for this.
    TooManyScripts { limit: u32 },
    /// A commit of a script into a domain that was opened without its scripts (world-model.md 7.9), until an admin starts
    /// them.
    ScriptsHeld,
    /// In a domain with a range, the edit asks for all that hangs below an object that may have more below it than anybody can
    /// tell: it would delete, move, switch, copy or resize it, or hang it elsewhere (world-model.md 3.5a). Everybody refuses it
    /// alike, whatever of it they have.
    MoreBelow,
}

// ---- the frame -----------------------------------------------------------------------------------------------------

/// The stages of one frame, in their fixed order (@iter-bench's N1, agreed with @vdw-physics; replica.md 3,
/// logic.md 3.5). Every replica runs exactly this order; it is part of the domain's history function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// The frame's entries, in agreed order: pe-world applies each, and the replica acts on its physics effects
    /// before the next entry.
    Entries,
    /// Logic systems bound before the physics.
    LogicPrePhysics,
    /// The physics step, with the drives before it and the write-back after it.
    Physics,
    /// Logic systems bound after the physics.
    LogicPostPhysics,
    /// The frame's one-shot effects are collected; at a cut frame the root is taken.
    Events,
}

impl Stage {
    pub const ORDER: [Stage; 5] =
        [Stage::Entries, Stage::LogicPrePhysics, Stage::Physics, Stage::LogicPostPhysics, Stage::Events];
}

/// A group of state that can be saved, restored and stepped alone (ruled 2026-11-10 20:05Z). M1 uses `Domain` only.
/// A group containing any bound body acts as `Domain`, because physics restores and steps only the whole domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupSel {
    Domain,
    Objects(BTreeSet<ObjectId>),
}

/// Where a replica's entries come from: S3 in the engine ([`crate::Agreement`] extends it), a mock or the harness
/// in tests.
pub trait EntrySource {
    /// The entries to simulate at `frame`: exactly what a step at `frame` applies, world-refused ones included (a
    /// refusal is the world's verdict, taken in the step). (S2 v1.15; v0.1.3 design note 2.3 and 5.) Every entry held
    /// here and stamped at `frame` is in, final, predicted or pending alike (pending: stamped below the final cut's
    /// frame and in no final cut yet), along each chain's linked prefix: an entry past a hole or a fork in its chain
    /// waits until the chain links to it. Absent are entries a final cut voided ([`EntrySource::void_reason`]:
    /// back-stamped, a fork, or a membership rule's no effect), entries stamped below their author's admission frame
    /// (void at their cut whatever comes, S3 v1.20), and entries S3 rejected (they are not their claimed author's). The order is a function of the frame's set alone,
    /// never of what is final here: two members holding the same entries at `frame` return them in the same order
    /// (pe-agree: its tie order, seeded by the line; a source serves one line, so a line switch is a new source and a
    /// new history). An entry in it that is voided later (filling a hole reveals it back-stamped,
    /// say) leaves as a change at its stamp.
    ///
    /// `None` when `frame` is below [`EntrySource::kept_from`]: its entries are no longer kept in memory, which is
    /// never the same as a frame kept and empty, `Some(&[])` (S3 v1.2). Below it, [`EntrySource::entries_spilled`].
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]>;
    /// The entries of a set, exact by its heads: the entries to simulate at `frame` for the state with exactly the
    /// set `cut` names, with the same entries, the same verdicts (back-stamped, forks, membership rules) and the same
    /// order as [`EntrySource::entries_at`] (S3 v1.4; @coordinator-opus, after @harness-eng's pipelined-void repro).
    /// (S2 v1.15) Below the set's frame, that is every entry its heads include, at any depth. At or above its frame
    /// the answer is [`EntrySource::entries_at`]'s. `None` when `frame` is below [`EntrySource::kept_from`].
    ///
    /// The default, `entries_at` filtered by [`Cut::includes`], is right while `entries_at` already leaves out every
    /// entry the set voids. A source whose `entries_at` may hold entries the set voids must override it
    /// (@design-reviewer).
    fn entries_of_set(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        let all = self.entries_at(frame)?;
        if frame >= cut.at.frame {
            return Some(all.to_vec());
        }
        Some(all.iter().filter(|e| cut.includes(&e.entry.chain, e.entry.seq)).cloned().collect())
    }
    /// The earliest frame whose entries are still kept (S3 v1.2): [`EntrySource::entries_at`] is complete for every
    /// frame at or above it, and answers `None` below it. A source that never trims answers `Frame(0)`.
    fn kept_from(&self) -> Frame;
    /// The earliest frame whose entries changed since the last call, if any. (S2 v1.15) At any depth: below the final
    /// frame, below the replica's floor, and below [`EntrySource::horizon`] too (the last resort: a bug, or a chain
    /// this member wrongly took as gap-free). The replica routes it: ordinary rollback at or above its floor, a
    /// background re-run below it, and its last resort below its tail. A driver may withhold a change at or past the
    /// replica's frame, as the live line steps those frames with it anyway (pe-app's coalescer does); the replica's
    /// re-run reads no frame the live line hasn't stepped, so it never needs one (replica.md, "The cap").
    fn take_changed_from(&mut self) -> Option<Frame>;
    /// (Regions, case 27) The lowest frame below this world's start at which something came in since the last call that
    /// changes nobody's membership, if any. It is told apart from [`EntrySource::take_changed_from`], which then names a
    /// frame from the start on: a newcomer gets thousands of others' actions from before its start, some at a time, and
    /// steps none of them. The default never tells it apart.
    fn take_changed_before(&mut self) -> Option<Frame> {
        None
    }
    /// (M3 A8, 1c-1) The earliest frame from which who is a member changed since the last call, if any: a membership
    /// entry (an `Admit`, a `Leave`, a kick) the source took in or out. Read with each reported change. No state's heads
    /// show such a change: the entries it keeps out count as held places, so a state without them names the same heads
    /// as one that has them. So a live line that can't take it on-loop signs and serves nothing from the change on until
    /// its re-run is in. The default, for a source that can't tell, answers the first frame: every change may be one.
    fn take_members_from(&mut self) -> Option<Frame> {
        Some(Frame(0))
    }
    /// (M3 A8, 1c-1; @engine-architect) Every membership entry this source holds, as (chain, seq), each on its chain's
    /// path when it was taken in: what the replica picks out of the entries its world lacks. Few, whatever the length
    /// of an absence. `None`, the default, from a source that can't tell.
    fn member_changes(&self) -> Option<std::collections::BTreeSet<(ChainId, u64)>> {
        None
    }
    /// The history horizon (v0.1.3 design note 2.3), in the replica's terms, where a state at frame `k` has stepped
    /// the frames below `k`: every entry with an effect stamped below `h` is already known here, so a state at a frame
    /// at or below `h` is complete and no change can reach it. `None`, the default, is today's S3: nothing at or below
    /// the final cut changes, and the replica keeps no history below its floor. It should never go back; a replica
    /// clamps to the largest it has been given and counts each lower one. A source may give `None` until it knows:
    /// the replica keeps the world's first state whatever the horizon.
    ///
    /// (S2 v1.15; pe-agree.) `h` is the minimum, over every present member and every chain of each, of `H_a`: the
    /// stamp of the author's highest entry held here with no hole below it (not one more: the author may stamp another
    /// entry at that frame), raised to the next-stamp frame of the author's latest signed head announcement once that
    /// announcement names the same entry (from P2-3, which adds the announcements; until then an idle author holds `h`
    /// at its last stamp). A member admitted at a reconfiguring cut counts from that cut's frame until
    /// its chain says more; its entries stamped before its admission have no effect. A high seq that arrives first
    /// never moves `H_a` past the hole below it. `None` until every present chain has an entry or an announcement.
    fn horizon(&self) -> Option<Frame> {
        None
    }

    /// For whoever gives a world to somebody who was let in at `let_in`, for the first time or back after their game had closed: what is stamped below it is all here, whoever did it. It is
    /// [`EntrySource::horizon`] without the members who have shown nothing of theirs since they were let in: who only joins has
    /// done nothing yet, and holds the horizon at their admission until they have a world (@design-reviewer). Not kept from
    /// going back. `None` if nobody was let in at that frame, as when a member asks for another world than its own.
    fn horizon_for_joiner(&self, let_in: Frame) -> Option<Frame> {
        let _ = let_in;
        None
    }

    /// (M2 F6, @logic-eng's D item 9) Who holds [`EntrySource::horizon`] still: the present member whose own `H_a` is
    /// the lowest (ties to the lowest key), with h, so pe-app can say "not settling because of <player>". h never goes
    /// back, so that member's own `H_a` may be lower than h; h passes once it rises above.
    /// `None` when no member does (h is held instead below a frame still to judge again under a changed fold), when
    /// `horizon` is `None`, and in a source that doesn't know, the default.
    fn horizon_holder(&self) -> Option<(MemberKey, Frame)> {
        None
    }
    /// (M2 F6, piece E.) D_on, the depth of the on-loop rollback window in frames: how late other members' entries
    /// arrive here (pe-agree's lateness lag: the 95th percentile of arrival against stamp, or the largest lately, plus
    /// a margin, clamped to 0.05-1 s). The replica's floor trails the present by `min(D_on, D_cap)`, D_cap being
    /// `ReplicaConfig::on_loop_cap`; an entry arriving below the floor goes to a re-run instead of an on-loop rollback.
    /// Members need not agree on it. `None` while there are no samples (a fresh node, a member alone): the replica
    /// then uses D_cap. The default gives `None`.
    fn on_loop_lag(&self) -> Option<u64> {
        None
    }
    /// What the replica's history below its floor needs (v0.1.3 part (1), P2): the entries from `tail` on. Called
    /// only while [`EntrySource::horizon`] is `Some`, and it only moves forward, except after an import, which starts
    /// a new history: the replica never drops the state at the tail, even for a change below it, which breaks the
    /// horizon's promise and is counted. The default keeps nothing extra.
    fn keep_from(&mut self, tail: Frame) {
        let _ = tail;
    }
    /// (S2 v1.38; M3 A8 1f) The lowest frame still read that may lie below the tail: a late entry's re-run's, while one
    /// waits, runs or has a follow-up waiting (a history job reads up from a fetched image below the tail), and that of a
    /// settled record not yet told final, after h jumped. `None` with none. Told each advance, before
    /// [`EntrySource::keep_from`]. A source with a log on disk keeps it from here. A source that wraps another forwards it. The default keeps nothing extra.
    fn rerun_reads_from(&mut self, from: Option<Frame>) {
        let _ = from;
    }
    /// S3's verdict on an entry a final cut it has reported voided: [`crate::AgreeEvent::Voided`]'s reason. The
    /// replica's [`Outcome::Dropped`] record copies it, so every honest member gives one entry the same reason (S2
    /// v1.5; @design-reviewer's Medium on f13cd045). `None` for an entry no final cut has voided (yet). (S2 v1.15)
    /// Never [`crate::agree::VoidReason::Late`] from pe-agree: a pending entry is applied at its stamp, and answers
    /// `None`. A source that never voids keeps this default. A source that voids keeps each reason at least as long as
    /// it keeps the entry's frame ([`EntrySource::kept_from`]), so a replica that re-steps the frame reads the same
    /// reason (@design-reviewer's nit on 00c27528; S2 v1.6).
    fn void_reason(&self, entry: &EntryRef) -> Option<VoidReason> {
        let _ = entry;
        None
    }
    /// (M2 F6 E, @engine-architect) How many entries of `chain` with a seq in `after..=through` the source declared void
    /// and never serves ([`EntrySource::void_reason`]'s, back-stamped say), while the chain goes on past them. The
    /// replica counts them as filled places in the chain, not holes: a frame signature above one is signed. The
    /// default voids none.
    fn voided_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        let _ = (chain, after, through);
        0
    }
    /// (The full review's recovery finding 1) How many entries of `chain` with a seq in `after..=through`, on the path
    /// it serves, the member filter holds and so doesn't serve (an author not a member at the entry's place: written
    /// while it was removed, say), while the chain goes on past them. Like [`EntrySource::voided_on`], the replica
    /// counts each as a filled place, not a hole, place by place: a frame signature above an entry a readmitted member
    /// wrote while it was out is signed. Unlike a void it can change: a later `Admit` stamped below it serves it, and
    /// the source then reports a change from its stamp (no record above an unresolved change is signed). A source keeps
    /// this for as long as it can still serve the chain past it, beyond its frame's trim. The default holds none.
    fn held_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        let _ = (chain, after, through);
        0
    }
    /// (Regions, step 5) How often a place that counted in [`EntrySource::voided_on`] or [`EntrySource::held_on`] has stopped counting
    /// there. As long as this stays the same, whoever knows of a place that it counts needn't ask again: with every entry that
    /// concerns only others there are more of them. `None`, the default: it can't say.
    fn places_back(&self) -> Option<u64> {
        None
    }
    /// (S2 v1.34, the hostile-hole item's part 2) What this source's predicted path holds at `seq` of the chain
    /// `chain` by `author` ([`PathAt`]). A chain is hash-linked, so the path's entry at one seq pins the whole path
    /// below it: [`EntrySource::entries_past_from`]'s reader keeps the id at its cursor, and when the answer there
    /// changes (or the path no longer reaches the cursor), the path moved somewhere below it, whatever moved it (a
    /// fork's switch, a re-base's relink, the cut-off case), and it reads the chain again from the import's head. The
    /// default can't tell.
    fn path_id(&self, chain: &ChainId, author: &MemberKey, seq: u64) -> PathAt {
        let _ = (chain, author, seq);
        PathAt::Unknown
    }
    /// (S2 v1.15; v0.1.3 design note 2.3, the last resort.) The entries at `frame` below [`EntrySource::kept_from`],
    /// from the entry log kept on disk since the world's start: the set and order [`EntrySource::entries_at`] would
    /// give, owned because they are read from disk. `None` when the source keeps no log there, the default, which
    /// the replica treats as a failure of the job that asked, never as an empty frame. Read only for a re-run below
    /// the replica's tail, a bounded number of frames per tick.
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        let _ = frame;
        None
    }
    /// (S2 v1.41) Whether this source can still give the entries of `frame` and of every frame above it, from memory or from the
    /// log on disk: a donor offers no state from below that, as whoever takes it needs what came after. It reads
    /// nothing and counts no miss where the source can tell without; the default reads the frame.
    fn keeps(&self, frame: Frame) -> bool {
        frame >= self.kept_from() || self.entries_spilled(frame).is_some()
    }
    /// (S2 v1.28; v0.1.3 row B with a real source.) The entries stamped at `frame`, below [`EntrySource::kept_from`],
    /// that this source still holds in memory: pending ones, and ones made final since, readable at least by the
    /// advance whose `take_changed_from` reports their change. **Not the frame's set**: a frame below `kept_from` isn't
    /// kept whole here (a joiner's, below its join cut, was never received), so no re-run or root reads it. Only the
    /// replica's note of the entries its last import lacks does (replica.md 6.1a): each such entry reached this machine
    /// after the import, so the source still holds it there. `None` at or above `kept_from`, and from a source that
    /// holds none below it (the default).
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        let _ = frame;
        None
    }
    /// (S2 v1.29; the rung-2 item.) Per chain, every entry this source holds past `heads` (by seq; from a chain's
    /// start where `heads` doesn't name it) and stamped below `below`, as (chain, seq, stamp), sorted: what an import
    /// at a cut with these heads and frame lacks among the entries that reached this machine, read by chain, so no
    /// frame need still be kept. It reads up to each chain's linked tip, what [`EntrySource::entries_at`] serves or
    /// served: an entry past a hole isn't served yet, so this machine never stepped it, and once the chain links to
    /// it, it is served from its stamp as a late entry whose change report notes it; an entry voided as
    /// back-stamped is never served and isn't listed (the hostile-hole item: one over a hole its author never fills
    /// would otherwise hold the replica's image bound below its stamp for good). Only the predicted path's entries
    /// (since S2 v1.34): a fork's losing copy is never listed. Noting too much costs a time with no image served, too
    /// little a wrong root. Two things it doesn't
    /// cover: an entry not yet taken in (in an author's admission queue, or not arrived), which its change report notes
    /// later; and, where the source pruned a chain's prefix from memory (pe-agree's trim), the entries it can't walk
    /// from the head: for those it answers one item at the chain's next seq, stamped at a lower bound of their stamps,
    /// so the note errs toward too much. `None`
    /// from a source that can't tell (the default): the replica then notes nothing more. A source that can tell
    /// answers `Some` (empty when nothing is past).
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        let _ = (heads, below);
        None
    }
    /// (S2 v1.33; the joiner's fetch cost.) [`EntrySource::entries_past`] read from where the replica's last read
    /// stopped, so a note of what an import lacks costs the entries new since then, not every frame below the import
    /// again (replica.md 6.1a). For each chain in `reads`: its entries at the seqs inside [`ChainRead::holes`], then
    /// every seq past [`ChainRead::after`]; for every chain not in `reads`, every seq from its start. All of them stamped
    /// below `below`, as (author, chain, seq, stamp), sorted, with the same walk, filter and limits as `entries_past`
    /// (only the predicted path's entries, since S2 v1.34: a fork's losing copy is never listed)
    /// (a chain's walk stops at its first seq whose entries are all stamped at or past `below`, and nothing past its
    /// linked tip is read, in a hole range or past `after`, so `after` never passes an entry not served yet). A chain
    /// is a read's when both its id and its author match; a chain whose id a read names under another author is
    /// skipped, as a head skips it. The author comes back so the next read can name a chain first found from its start.
    /// `None` from a source that can't tell (the default): the replica then reads frame by frame as before.
    fn entries_past_from(&self, reads: &[ChainRead], below: Frame) -> Option<Vec<(MemberKey, ChainId, u64, Frame)>> {
        let _ = (reads, below);
        None
    }
    /// When an entry arrived on this machine, if it came from the network: for "play a new effect only if its cause
    /// arrived recently" (divergence.md D6).
    fn arrived_at(&self, _entry: &EntryRef) -> Option<HostTime> {
        None
    }
    /// The lowest frame of a change this source holds back from [`EntrySource::take_changed_from`] for now, if any
    /// (pe-app's coalescer: a late pose's rollback, let go within its window). The replica previews the late hand poses
    /// there on its live state, as a prediction only, until the change comes. The default holds nothing back.
    fn held_from(&self) -> Option<Frame> {
        None
    }
}

/// What one [`Replica::advance`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Advance {
    /// The frame it rolled back to, if entries had changed below the present: the newest keyframe at or before the frame
    /// it steps again from, so the frame restored, not the frame that changed ([`Advance::changed_from`] and
    /// [`Advance::replay_from`] say why). With both causes in one advance, the lower of the two.
    pub rolled_back_to: Option<Frame>,
    /// The frame whose entries the source reported changed ([`EntrySource::take_changed_from`]: a late entry, a void
    /// or a reorder), when stepping again from it rolled the replica back (S2 v1.11; pe-app's rollback-cause line,
    /// 1.11). It is at or above `rolled_back_to`, except for a report below the replica's rollback floor, which is
    /// stepped again from the floor (replica.md 4.2).
    pub changed_from: Option<Frame>,
    /// The commit frame of the local member's own code-commit prediction that ended in this advance (logic.md 6.2a's
    /// option (i); replica.md 8.2), when stepping again from it rolled the replica back (S2 v1.11). No entry changed
    /// for it, so `changed_from` may be `None` with `rolled_back_to` set.
    pub replay_from: Option<Frame>,
    /// (S2 v1.14, v0.1.3 P6) A late entry's re-run was swapped in during this advance (replica.md, P4): the lowest frame
    /// whose step records it corrected, the late entry's stamp. The live line went back to the swap frame, in
    /// `rolled_back_to`, and steps on from there; below it the copy's history replaced the live one from this frame
    /// up, so a driver's caches of anything at or above it (pe-api's kept snapshots) are stale, as after a rollback to
    /// it. (S2 v1.31) Also set, with the live line unchanged, when a cut on the swap's line went final over a span that
    /// a re-base below T had given a lacking cut's history: that span's step records are the swap's again from this
    /// frame (the held-over item's (A)).
    pub corrected_from: Option<Frame>,
    /// Frames simulated again below the previous present.
    pub resimulated: u64,
    /// New frames stepped.
    pub stepped: u64,
    /// Whether it reached `present` within its budget ([`Replica::set_budget`]). When false it resumes on the next
    /// call, and [`Replica::view`] is the newest frame it completed, short of the present (v1.10).
    pub caught_up: bool,
}

/// Why [`Replica::root_at`] (or [`Replica::recheck`]) has no root. (The cut calls that also answered it went in F6's
/// cut retirement, 2026-12-17.)
///
/// There is no "missing entries" case: a set may cover void entries that [`EntrySource::entries_at`] rightly leaves
/// out, so the replica cannot tell missing from void (@coordinator-opus).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootError {
    /// The state needed is no longer kept: the cut's frame is below my floor, which is benign; or, for a replay,
    /// `Cv`'s state is gone, or S3 no longer keeps entries the replay needs below my floor
    /// ([`EntrySource::kept_from`] passed `Cv`, before the replay or while it ran, S3 v1.2), and rung 2 is next.
    NotKept,
    /// The cut's frame is past what I have simulated.
    NotYetSimulated,
    /// Rung 2 is due at once, since waiting will not cure it: the saved state at `Cv` failed its full rehash, from
    /// its records or from the restored physics itself; or (S3 v1.2) a frame from my floor up to the cut's frame is
    /// no longer kept, whether [`Replica::advance`] stopped short of the cut at it or had stepped it before the trim.
    /// Only S3's time cap trims there, for a replica more than `T_diverge` plus `T_keep` behind its final cut, or a
    /// fault in S3. A frame below the floor that a replay needed was [`RootError::NotKept`] instead.
    Damaged,
    /// The work did not fit in this call's budget ([`Replica::set_budget`]) and is under way: call again with the
    /// same cut on a later tick.
    Pending,
}

// ---- the tree ------------------------------------------------------------------------------------------------------

/// Up to 32 nibbles of an object id, most significant first: a prefix in a domain's objects trie, so prefix order is
/// id order. Each nibble is below 16.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Nibbles(Vec<u8>);

impl Nibbles {
    /// An object id has 32 nibbles.
    pub const MAX: usize = 32;

    /// `None` if a nibble is 16 or more, or there are more than 32.
    pub fn new(nibbles: Vec<u8>) -> Option<Nibbles> {
        (nibbles.len() <= Self::MAX && nibbles.iter().all(|&n| n < 16)).then_some(Nibbles(nibbles))
    }

    /// All 32 nibbles of an id.
    pub fn of_id(id: ObjectId) -> Nibbles {
        let v = id.to_u128();
        Nibbles((0..32).map(|i| ((v >> (124 - 4 * i)) & 0xf) as u8).collect())
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn starts_with(&self, prefix: &Nibbles) -> bool {
        self.0.starts_with(&prefix.0)
    }

    /// `self` followed by one more nibble; `None` past 32 nibbles or for a nibble of 16 or more.
    pub fn child(&self, nibble: u8) -> Option<Nibbles> {
        let mut v = self.0.clone();
        v.push(nibble);
        Nibbles::new(v)
    }

    /// Two nibbles per byte, the first in the high half; when the count is odd, the last byte's low half is zero.
    pub fn packed(&self) -> Vec<u8> {
        self.0.chunks(2).map(|c| (c[0] << 4) | c.get(1).copied().unwrap_or(0)).collect()
    }
}

/// Where a node is in a state tree (world-model.md 6.2, r12). The upper levels are named; below a domain's root,
/// the objects trie is addressed by nibble prefix, so two tries of different shapes are compared prefix by prefix.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TreePath {
    /// The world root: its children are the tables root and each domain's root.
    World,
    /// The tables root: its children are the tables, each a leaf.
    Tables,
    /// A domain's root: its children are its objects trie and its `physics_global`.
    Domain(DomainId),
    /// The node of a domain's objects trie that covers this prefix: the shallowest node whose own prefix starts with
    /// it, passing through path-compressed segments, or `Node::Empty` if no object id there starts with it.
    Objects { domain: DomainId, prefix: Nibbles },
    /// (S2 v1.40) The root of a domain's physics: its children are its static bodies' trie and its groups'.
    Physics(DomainId),
    /// A node of the trie over a domain's static bodies, by object id, as [`TreePath::Objects`] names one.
    Statics { domain: DomainId, prefix: Nibbles },
    /// A node of the trie over a domain's groups (an island, or a moving body in none), each by its least member's id.
    /// That names a group within one state only: the next may have it merged or split.
    Groups { domain: DomainId, prefix: Nibbles },
    /// (S2 v1.43) In the tree of a domain's objects by cell. Beside [`TreePath::Objects`] until it takes its place: a tree
    /// that doesn't keep it has no node there.
    Placed { domain: DomainId, at: Placed },
}

/// (S2 v1.34) What a source's predicted path holds at one seq of a chain ([`EntrySource::path_id`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAt {
    /// The path's entry there.
    Entry(EntryRef),
    /// Seq 0: the chain's start, before any entry.
    Start,
    /// At or below the chain's floor (pruned, final): treated as unchanged.
    Pruned,
    /// Past the path's tip: the path no longer reaches it (a shorter branch, or a relink not that far yet).
    Beyond,
    /// The source can't tell (no path, or a link not held).
    Unknown,
}

/// What a leaf is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LeafKey {
    Object(ObjectId),
    /// A table of the tables root, by its index (world-model.md 6.2).
    Table(u8),
    /// A domain's `physics_global`.
    Physics(DomainId),
    /// The world's config bytes (world-model.md 6.6), pe-agree's settings record among them, so a joiner that imports
    /// from empty gets them. Its proof is `[Node::World]`, and it checks as `H("pe.config", bytes) == World.config`;
    /// import sets the config from it (S2 v1.3; @world-model).
    Config,
    /// (S2 v1.43) An object in the tree by cell: its record with the table rows that name it ([`crate::placed::record`]).
    Placed(ObjectId),
    /// The rows of a table that name an object there isn't, or none at all under the zero id: the table's record of them.
    Rows {
        table: u8,
        id: ObjectId,
    },
}

/// One node of a state tree, as [`Tree::node`] returns it. [`Node::hash`] is the one definition of every node's
/// hash: pe-world builds its tree with it, and pe-diverge checks each node a peer sends against the hash its parent
/// named, starting from the agreed root, so a lying source is caught at its first lie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// The world root.
    World { frame: Frame, config: Hash, tables: Hash, domains: Vec<(DomainId, Hash)> },
    /// The tables root: each table's sorted-map hash, in table order.
    Tables(Vec<Hash>),
    /// A domain's root.
    Domain { domain: DomainId, objects: Hash, physics: Hash },
    /// An inner node of an objects trie: its full prefix (its depth is the prefix's length; under a path-compressed
    /// segment it is longer than the prefix asked for) and its present children by next nibble, in nibble order.
    Inner { prefix: Nibbles, children: Vec<(u8, Hash)> },
    /// An object's leaf: its id and its object leaf hash (pe-world's hash of the object's record).
    Leaf { id: ObjectId, object_hash: Hash },
    /// A subtree with no objects.
    Empty,
    /// (S2 v1.40) A domain's physics, whose hash is its `physics_global`: `world` for its settings and the state that
    /// steps, whose size doesn't follow the bodies'; the root of its static bodies' trie; and that of its groups'. A leaf
    /// there is `Leaf`, with the body's or the group's digest (pe-physics's) as `object_hash`.
    Physics { world: Hash, statics: Hash, groups: Hash },
    /// (S2 v1.43) The root of a domain's objects by cell: its cells' ([`Node::Cube`]), that of the objects without a place,
    /// and for each table whose rows go with the object they name, by its index, that of the rows that name no object there is.
    Placed { cells: Hash, nowhere: Hash, left: Vec<(u8, Hash)> },
    /// A cube with what lies in it.
    Cube(CubeNode),
    /// A cell, which always has something in it: the root of its things' trie, and that of the marks of what went in it
    /// ([`GONE`](crate::placed::GONE)). Its place is in its [`Node::Cube`].
    Cell { things: Hash, gone: Hash },
    /// A thing: the leaf hash of the object it is, what it has from above it, worked out (pe-world's bytes), and the root of
    /// its parts' trie. In its cell's trie it is a [`Node::Leaf`] with this node's hash as `object_hash`.
    Thing { id: ObjectId, own: Hash, from_above: Vec<u8>, parts: Hash },
}

/// An object's leaf hash: over its record's canonical bytes (pe-world's, world-model.md 6.3), which begin with its id.
pub fn object_hash(record: &[u8]) -> Hash {
    Hash::of(OBJECT_CONTEXT, record)
}

/// What [`object_hash`] is taken under, for a record that comes in pieces.
pub const OBJECT_CONTEXT: &str = "pe.obj";

impl Node {
    /// The node's hash (world-model.md 6.2; the trie formulas are @world-model's):
    /// - `World`: `BLAKE3-derive("pe.root") ‖ frame u64 ‖ config ‖ tables ‖ the count of domains u64 ‖ each
    ///   domain's root, in domain-id order`;
    /// - `Tables`: `BLAKE3-derive("pe.tables") ‖ the count u64 ‖ each table's hash, in table order`;
    /// - `Domain`: `BLAKE3-derive("pe.domain") ‖ domain id u64 ‖ objects root ‖ physics_global`;
    /// - `Inner`: `BLAKE3-derive("pe.node") ‖ depth u8 ‖ the prefix packed two nibbles per byte (ceil(depth / 2)
    ///   bytes, the low half zero when the depth is odd) ‖ the child mask u16 ‖ the present children's hashes, in
    ///   nibble order`;
    /// - `Leaf`: `BLAKE3-derive("pe.leaf") ‖ id as u128 ‖ object leaf hash`;
    /// - `Empty`: `BLAKE3-derive("pe.empty")` of no bytes;
    /// - `Physics`: `BLAKE3-derive("pe.physics") ‖ world ‖ statics root ‖ groups root`;
    /// - `Placed`: `BLAKE3-derive("pe.objects") ‖ cells root ‖ root of what has no place ‖ each table's index u8 and root`;
    /// - `Cube`: [`CubeNode::hash`];
    /// - `Cell`: `BLAKE3-derive("pe.cell") ‖ things root`;
    /// - `Thing`: `BLAKE3-derive("pe.thing") ‖ id as u128 ‖ its leaf ‖ the length u64 and the bytes of what it has from
    ///   above ‖ parts root`.
    ///
    /// Integers are little-endian. `None` when the node is malformed, so a peer's bad node is a fault, never a panic:
    /// domains or a `Placed` node's tables not in strictly increasing order; an inner node at depth 32, with no children, or with a child
    /// nibble of 16 or more or out of strictly increasing order.
    pub fn hash(&self) -> Option<Hash> {
        let h = match self {
            Node::World { frame, config, tables, domains } => {
                if domains.windows(2).any(|w| w[0].0 >= w[1].0) {
                    return None;
                }
                let mut h = Hasher::new("pe.root");
                h.write_u64(frame.0).write_hash(config).write_hash(tables).write_u64(domains.len() as u64);
                for (_, root) in domains {
                    h.write_hash(root);
                }
                h.finish()
            }
            Node::Tables(tables) => {
                let mut h = Hasher::new("pe.tables");
                h.write_u64(tables.len() as u64);
                for t in tables {
                    h.write_hash(t);
                }
                h.finish()
            }
            Node::Domain { domain, objects, physics } => {
                let mut h = Hasher::new("pe.domain");
                h.write_u64(domain.0).write_hash(objects).write_hash(physics);
                h.finish()
            }
            Node::Inner { prefix, children } => {
                if prefix.len() >= Nibbles::MAX
                    || children.is_empty()
                    || children.iter().any(|&(n, _)| n >= 16)
                    || children.windows(2).any(|w| w[0].0 >= w[1].0)
                {
                    return None;
                }
                let mask = children.iter().fold(0u16, |m, &(n, _)| m | (1 << n));
                let mut h = Hasher::new("pe.node");
                h.write_u8(prefix.len() as u8).write(&prefix.packed()).write(&mask.to_le_bytes());
                for (_, child) in children {
                    h.write_hash(child);
                }
                h.finish()
            }
            Node::Leaf { id, object_hash } => {
                let mut h = Hasher::new("pe.leaf");
                h.write_u128(id.to_u128()).write_hash(object_hash);
                h.finish()
            }
            Node::Empty => Hash::of("pe.empty", &[]),
            Node::Physics { world, statics, groups } => {
                let mut h = Hasher::new("pe.physics");
                h.write_hash(world).write_hash(statics).write_hash(groups);
                h.finish()
            }
            Node::Placed { cells, nowhere, left } => {
                if left.windows(2).any(|w| w[0].0 >= w[1].0) {
                    return None;
                }
                let mut h = Hasher::new("pe.objects");
                h.write_hash(cells).write_hash(nowhere);
                for (table, l) in left {
                    h.write_u8(*table).write_hash(l);
                }
                h.finish()
            }
            Node::Cube(n) => n.hash()?,
            Node::Cell { things, gone } => {
                let mut h = Hasher::new("pe.cell");
                h.write_hash(things).write_hash(gone);
                h.finish()
            }
            Node::Thing { id, own, from_above, parts } => {
                let mut h = Hasher::new("pe.thing");
                h.write_u128(id.to_u128()).write_hash(own).write_len_prefixed(from_above).write_hash(parts);
                h.finish()
            }
        };
        Some(h)
    }
}

/// A leaf's record with its proof, as [`Tree::export`] returns it (the nodes shared by all records under them): the receiver checks every record against the
/// target root before applying anything, never against the sender's claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub key: LeafKey,
    /// The record's canonical bytes (pe-world's).
    pub bytes: Bytes,
    /// The nodes from the root down to the leaf's parent; the leaf itself is rebuilt from `key` and `bytes`.
    pub proof: Vec<std::sync::Arc<Node>>,
}

/// A full rehash disagreed with a cached hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub path: Box<TreePath>,
    pub cached: Hash,
    pub computed: Hash,
}

/// Read access to one root this replica holds: pe-world's tree calls (world-model.md 6.5).
pub trait Tree {
    fn root(&self) -> Hash;
    fn frame(&self) -> Frame;
    /// The node at, or for an objects prefix covering, the path; `None` only for a domain this root does not have, and for
    /// the paths in a domain's physics where the tree was made without it (pe-world's; pe-physics has them).
    fn node(&self, path: &TreePath) -> Option<Node>;
    /// The records of these leaves (objects and tables), with their proofs. A leaf absent here is absent from the
    /// result; a verified node proves its absence. A `LeafKey::Physics` key gives no record: the physics travels as
    /// the whole image ([`Replica::physics_image`]).
    fn export(&self, keys: &[LeafKey]) -> Vec<Record>;
    /// Each object's leaf hash, which covers its body's digest: for the fault bundle (divergence.md, `replay-bundle`).
    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)>;
    /// Rehash from the rows and tables alone, ignoring every cached hash (@diverge-eng's R-H3).
    fn verify(&self) -> Result<(), Mismatch>;
    /// The bytes of the blobs these leaves need, as far as this machine has them, in ascending order of hash: the
    /// inline-class blobs (world-model.md 3.4: 1 to 256 bytes, and the carried simulation blobs) that their rows
    /// reference, and, when a scripts table is among them, the world's script source archives (logic.md 4.1a), so a
    /// joiner can build the scripts itself. What a [`CutImport`]'s `blobs` carries with [`Tree::export`]'s records (S2
    /// v1.8). None by default.
    fn export_blobs(&self, keys: &[LeafKey]) -> Vec<Bytes> {
        let _ = keys;
        Vec::new()
    }
}

/// What [`Replica::with_tree`] runs.
pub type TreeJob = Box<dyn FnOnce(&dyn Tree) + Send>;

/// A shared tree answers as the tree itself: what a replica keeps beside a state it serves.
impl<T: Tree + ?Sized> Tree for std::sync::Arc<T> {
    fn root(&self) -> Hash {
        (**self).root()
    }
    fn frame(&self) -> Frame {
        (**self).frame()
    }
    fn node(&self, path: &TreePath) -> Option<Node> {
        (**self).node(path)
    }
    fn export(&self, keys: &[LeafKey]) -> Vec<Record> {
        (**self).export(keys)
    }
    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        (**self).object_hashes(ids)
    }
    fn verify(&self) -> Result<(), Mismatch> {
        (**self).verify()
    }
    fn export_blobs(&self, keys: &[LeafKey]) -> Vec<Bytes> {
        (**self).export_blobs(keys)
    }
}

/// One domain's physics at a root: its canonical transfer, checked against the root's `physics_global` before use
/// (replica.md 6.2). Rung 2 and a joiner restore bound bodies only this way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicsImage {
    pub domain: DomainId,
    pub frame: Frame,
    /// The root's `physics_global`: the id-free `physics_hash` of the world the transfer rebuilds (L1).
    pub global: Hash,
    pub bytes: Bytes,
}

/// A kept state, to be put together on another thread ([`Replica::state_makings`]).
pub struct StateMakings {
    pub frame: Frame,
    /// The heads of the set its state applied.
    pub heads: Vec<ChainHead>,
    /// Puts it together, going over the whole world. `None` when it can't be had after all.
    pub make: Box<dyn FnOnce() -> Option<MadeState> + Send>,
}

/// What [`StateMakings::make`] gives: the state's tree, with its root, and its physics.
pub struct MadeState {
    pub tree: std::sync::Arc<dyn Tree + Send + Sync>,
    pub physics: PhysicsImage,
}

/// What rung 2 or a joiner imports at a cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutImport {
    /// The cut, with its entries: the imported state is the state at its frame with exactly those entries.
    pub cut: Cut,
    /// The root every record is checked against: a final cut's quorum root, or a root split's reference root.
    pub target_root: Hash,
    pub records: Vec<Record>,
    /// Leaves to remove, each proved absent by a verified node.
    pub absent: Vec<LeafKey>,
    /// The whole physics image, when bound bodies are in the import.
    pub physics: Option<PhysicsImage>,
    /// The bytes of the blobs the import needs (world-model.md 3.4; S2 v1.8): the inline-class blobs the imported rows
    /// reference, and the script source archives an imported scripts table names. From [`Tree::export_blobs`], in
    /// ascending order of hash, none twice. Each must be one the import needs.
    pub blobs: Vec<Bytes>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The state at the cut is no longer kept.
    NotKept,
    /// A bound body can be restored only with the whole physics image: the fork offers no exact per-body setter
    /// (@vdw-physics; world-model.md 6.5).
    NeedsPhysicsImage(ObjectId),
    /// The record at this index does not check against the target root.
    BadProof(usize),
    /// The world's config record ([`LeafKey::Config`]) checked against the target root, but it names a rate other
    /// than this replica's. M1 runs a world at one rate, checked at the welcome and again here, so a mismatch is a
    /// fault to report, never a rate to adopt (S2 v1.4; @coordinator-opus, @world-model).
    RateMismatch { world: SimRate, mine: SimRate },
    /// The physics image's world does not hash to the target root's `physics_global`.
    PhysicsCheck,
    /// Everything checked, but the patched root is not the target: the import was incomplete.
    RootMismatch { got: Hash },
    /// The import is being put together: ask on a later tick, by [`Replica::import_again`].
    Pending,
    /// The blob at this index of `blobs` is not one the import needs (an imported row's inline-class blob, or a source
    /// archive an imported scripts table names), or is out of order (S2 v1.8; world-model.md 3.4).
    BadBlob(usize),
    /// An imported row's inline-class blob is neither in `blobs` nor on this machine, so the import is refused (S2
    /// v1.8, widened to display blobs in inline blobs phase 3b; world-model.md 3.4): a simulation blob, without which
    /// the world could step differently here, or a display blob such as a name, which nothing would fetch later. Or a
    /// script source archive an imported scripts table names, without which this machine can't build the script
    /// (logic.md 4.1a). The repair asks another donor.
    MissingBlob(Hash),
}

// ---- the trait -----------------------------------------------------------------------------------------------------

/// (S2 v1.35, the bundle-only diff) [`Replica::differing_at`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffAt {
    /// The leaves my state differs in, in key order: a record whose bytes differ, a leaf only one side has, and a
    /// domain's physics whose `physics_global` differs. Empty when my state there is the image's.
    Leaves(Vec<LeafKey>),
    /// My entry set at the frame isn't the image's (its heads): a late entry, either way, makes the two states differ
    /// where it acted, so no leaf is named and none is blamed (@fable-reviewer's set check).
    SetsDiffer,
    /// The take's history job hasn't swapped in yet: ask again later.
    NotYet,
    /// Unknown: no take's job is known at the frame, or my own state there wasn't kept as it stepped.
    Gone,
}

/// (M2 F6 E) [`Replica::hold_at`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldAt {
    /// The state is held: its frame, my root there and the heads of its set.
    Held(Frame, Hash, Vec<ChainHead>),
    /// A re-step to find it runs off the simulation thread; [`Replica::hold_done`] gives the answer.
    Pending,
    /// I keep no such state (the donor answers `NotHeld`).
    Nothing,
    /// (F5 follow-ups piece 4, @design-reviewer's LN2) The state changed under the job: an import, or later a history
    /// swap (@diverge-eng). Its answer no longer stands, and says nothing about what I hold now, so the embedding
    /// holds again for each waiter at its own bounds, never answering `NotHeld` for it. Only [`Replica::hold_done`]
    /// gives it, never the inline [`Replica::hold_at`].
    Stale,
    /// The joiner's requested interval has no grid frame yet, a standing swap temporarily
    /// excludes every candidate, or the interval ends just below the oldest state I keep, which a
    /// newer ask reaches. The donor estimates when to ask again, in frames.
    NotYet { retry_after_frames: u64 },
    /// (S1, tier 2 run 49638189118; @engine-architect, @fable-reviewer) The joiner's requested interval lies above
    /// `from`, and the bound can't pass `from` until a swap or a taken world brings the entries in, however far the
    /// present moves: no estimate in frames exists. The embedding answers by what it knows will bring them in.
    Lacking { from: Frame, why: Lacking },
}

/// [`HoldAt::Lacking`]'s term: what holds the bound below `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lacking {
    /// An entry this member holds and its world lacks, stamped at `from` ([`RerunStatus::lacked_from`]): a history
    /// fetch's swap, or a world taken, brings it in.
    Entries,
    /// A lost re-run's low ([`RerunStatus::lost`]): a world taken, or a history fetch's job (whose start clears it),
    /// brings its entries in.
    LostRerun,
    /// A module counted gone here, from its activation: gone stays gone until an import (a world taken, or a history
    /// fetch's swap); `replay_late_modules` never re-runs its frames (@engine-architect, replica.rs 8096-8099).
    ModuleGone,
}

/// S2. Object-safe, so the harness can wrap it (`Recorder<dyn Replica>`); a constructor from a world config and a
/// seed is pe-replica's, and deterministic.
///
/// **A wrapper forwards every method,** the provided ones included: one it leaves out answers with the default
/// instead of the wrapped replica's own, and the compiler doesn't say so. pe-app's `phases::Timed` wraps the replica
/// on every tick, so a new method here, provided or not, is forwarded there in the same change (@design-reviewer's
/// Low on app/phase-times 1668eada).
///
/// **No call moves a final floor.** Under the vote only `finalize` moved `Cv` and the floor; it went, with the other
/// cut calls (`root_at_cut`, rung 1's replay and the import at a cut), in F6's cut retirement (2026-12-17). The floor
/// moves by time (replica.md 14.2), and imports go by signed frame ([`Replica::import_signed`]).
///
/// **Bounded work per call** (v1.1; @design-reviewer on docs/spec/app.md). A deep rollback, or a
/// repair's replay of up to `W_fg`, would otherwise stall the simulation thread, and agreement with it, for hundreds
/// of milliseconds. So the replica re-simulates at most its budget per call ([`Replica::set_budget`], simulated time,
/// so the harness stays deterministic) and resumes on the next call. While a replay or an import is pending, `advance`
/// continues it first. [`Replica::view`] follows the newest frame the live history completed, the present or not
/// (v1.10; F3's S5, "the fastest machine sets the pace"). A re-simulation or a replay publishes nothing until it is
/// back there, so meanwhile the display draws (and extrapolates, within its cap) the last view. The results never
/// depend on how the work was split.
pub trait Replica: Send {
    fn domain(&self) -> DomainId;

    /// The next frame to step: every frame below it is simulated.
    fn frame(&self) -> Frame;

    /// The most simulated time one call may re-simulate or step: a local setting, never world state, which pe-app may
    /// adjust from the measured step cost. It changes how fast the replica catches up, never what it computes. It is
    /// never below two frames at the world's rate: a smaller value is raised to that floor, because real time adds a
    /// frame per call and a budget of one frame would never catch up (@design-reviewer's Low on 549f4ca4).
    fn set_budget(&mut self, simulated: Duration);
    /// (S2 v1.25) A fixed cost a frame for a root's re-step worked on across calls (C, the 5-minute absence), as a
    /// driver whose budget charges a fixed cost a live frame gives it: one cost model per run. `None` measures it.
    /// Ignored by a replica that doesn't slice its roots.
    fn set_root_cost(&mut self, _cost: Option<Duration>) {}

    /// Re-simulate from the earliest changed frame, never below the replica's own floor (the last cut it finalized,
    /// which can be older than the line's newest final cut), then step new frames up to `present`, exclusive, within
    /// the budget ([`Advance::caught_up`]). Never waits for the network: an entry not held yet is simply absent. Never
    /// aborts on input. A frame it must step that is no longer kept ([`EntrySource::entries_at`] answers `None`) is
    /// never stepped empty (S3 v1.2):
    /// - **Below the floor**, which only a pending replay reached (rung 1 replayed from `Cv` until F6's cut
    ///   retirement, and either of S3's caps may trim there at any time): the replay is abandoned, which is no fault.
    ///   The replica goes back to its floor's state, which it always holds, and re-simulates on from there within the
    ///   budget, as if the replay had never run.
    /// - **At or above the floor** (only S3's time cap trims there, for a replica more than `T_diverge` plus `T_keep`
    ///   behind its final cut, or S3 broke its contract): the replica stops at that frame and counts the fault once.
    ///   A root at any frame past it is then [`RootError::Damaged`], so rung 2 is due at once.
    fn advance(&mut self, present: Frame, source: &mut dyn EntrySource) -> Advance;

    /// An entry's outcome at the frame it was last simulated. `None` once that frame is below the replica's outcome
    /// floor: older than [`crate::agree::OUTCOMES_WINDOW_S`] and below the final frame it told (the outcomes floor,
    /// @coordinator-opus's ruling 2026-12-16), or never this member's to tell (below its import).
    fn outcome(&self, entry: &EntryRef) -> Option<(Frame, Outcome)>;

    /// How many entries' outcomes [`Replica::outcome`] holds now: a measure of the replica's memory, which stays within
    /// its kept window however long the session runs. The default, for a replica that holds none, is 0.
    fn outcomes_held(&self) -> usize {
        0
    }

    /// (M2 F6, replica.md 14.1) The root of my kept history at signature frame `frame`: the state at its start, which
    /// stepped every frame below it with the entries I applied, the root a frame signature there carries
    /// ([`crate::SigPoint`]). [`RootError::NotYetSimulated`] above my present; [`RootError::NotKept`] when `frame` isn't
    /// a signature frame or its state is no longer held; [`RootError::Pending`] while a re-step for it is under way
    /// across calls ([`Replica::set_budget`]). It replaced `root_at_cut` (gone in F6's cut retirement, 2026-12-17).
    /// The default, for a replica that keeps no signature frames, is `NotKept`.
    fn root_at(&mut self, frame: Frame, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        let _ = (frame, source);
        Err(RootError::NotKept)
    }

    /// A root this replica holds, for pe-world's tree calls: the floor, `Cv`, the final cuts within `T_keep`, my own
    /// root at a cut I diverged at until a later `finalize` agrees, my current root at each cut not yet final
    /// that I voted on, until that cut is final or superseded (a root split's reference serves it, divergence.md 5),
    /// and each root [`Replica::set_served`] names (S2 v1.9).
    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>>;

    /// (S2 v1.42; a donor) Runs `job` with the tree of a root this replica holds, off the driver's thread where jobs have
    /// threads: an answer's size follows what was asked for. `false`, and `job` dropped, for a root it doesn't hold.
    fn with_tree(&self, root: &Hash, job: TreeJob) -> bool {
        match self.tree(root) {
            Some(tree) => {
                job(&*tree);
                true
            }
            None => false,
        }
    }

    /// The canonical physics transfer of a held root: rung 2's and a joiner's donor side.
    fn physics_image(&self, root: &Hash) -> Option<PhysicsImage>;

    /// (S2 v1.35; divergence.md 6, the bundle-only diff) What my own state at the start of `frame` differed in from a
    /// desync take's image there, for rung 2's fault bundle. The take is fetched as history
    /// ([`Replica::rerun_from_signed`] at `frame`), and its pull pinned my state there ([`Replica::keep_diff_base`]):
    /// just before its job swaps in, the replica compares the pinned state with the job's checked base (the image's
    /// state): different entry sets answer [`DiffAt::SetsDiffer`], equal ones are compared leaf by leaf by their
    /// hashes. No hold, no re-step, no serve guard: nothing is served from it and nothing depends on it but the bundle.
    /// [`DiffAt::NotYet`] while that job runs and hasn't swapped, and until the two are compared, which may be beside
    /// the driver's thread; [`DiffAt::Leaves`] or [`DiffAt::SetsDiffer`] after
    /// the swap, until the next history job starts; [`DiffAt::Gone`] when no such job is known, when no state of mine
    /// was pinned at `frame` as my line stepped it (its key there a preview's, lacking rows a re-step left unwritten,
    /// or a replaced line's; my line past the ring's keys there at the pull's start; another job's swap over it), or
    /// when a tree couldn't be read. The default keeps none.
    fn differing_at(&self, frame: Frame) -> DiffAt {
        let _ = frame;
        DiffAt::Gone
    }

    /// (S2 v1.35, the bundle-only diff) Pin my own state at `at`, a desync take's image frame, from its pull's start
    /// until its history job ends, for [`Replica::differing_at`]: the keyframe my live line keeps there now (the
    /// ring thins it long before a slow fetch's job swaps in), or the state at `at` as my line steps it, when it
    /// trails. No hold, no re-step, no serve guard. `None` releases a pin no job has taken up (a pull that failed); a
    /// pin is released anyway at its job's end and replaced by the next. The default keeps none.
    fn keep_diff_base(&mut self, at: Option<Frame>) {
        let _ = at;
    }

    /// (Isolation Invariance, step 18) A state of mine for a history fetch's pull to compare the donor's image at `at` with,
    /// so that only the leaves that differ are fetched: my pinned state there ([`Replica::keep_diff_base`]) if it is
    /// known, else my live state now, which only makes more leaves differ. The first call for `at` starts building its
    /// tree, off the driver's thread where jobs have threads; [`PullBase::Making`] until it is built, and the same state
    /// stays from then until `None` lets it go. [`PullBase::None`]: every leaf is fetched. So it is after a history built
    /// on a state of mine was refused, until another history is in. The default compares with none.
    fn pull_base(&mut self, at: Option<Frame>) -> PullBase {
        let _ = at;
        PullBase::None
    }

    /// The tree of [`Replica::pull_base`]'s state, once it is ready. It may hold hashes kept from earlier, which nothing
    /// has checked against the rows: [`Replica::rerun_onto_own`]'s job does.
    fn pull_base_tree(&self) -> Option<&dyn Tree> {
        None
    }

    /// (Isolation Invariance, step 18; a donor) The physics of the state at `root` that hold the bodies `ids`: each whole
    /// group one of them is in, each of them that is static, which of them don't exist there, and what the world steps by.
    /// `None` when the state isn't held or its physics can't be had by group. Made off the driver's thread where jobs have
    /// threads, and received when done; the sender goes without one where it can't be made.
    fn physics_part(&self, root: &Hash, ids: &[ObjectId]) -> Option<std::sync::mpsc::Receiver<Bytes>> {
        let _ = (root, ids);
        None
    }

    /// Puts a donor's [`Replica::physics_part`] into the physics of [`Replica::pull_base`]'s state, in place of what that
    /// has of the same bodies, and checks that the whole hashes to `global`, the signed root's `physics_global`. Off the
    /// driver's thread where jobs have threads: [`Replica::groups_taken`] tells. A later part replaces an earlier one.
    fn take_groups(&mut self, global: Hash, part: Bytes) {
        let _ = (global, part);
    }

    /// What came of the last [`Replica::take_groups`].
    fn groups_taken(&mut self) -> GroupsTaken {
        GroupsTaken::None
    }

    /// [`Replica::rerun_from_signed`] with an `import` of only the leaves that differ from [`Replica::pull_base`]'s state,
    /// patched onto that state. Without a physics image in it, the physics are that state's own, with the part last taken
    /// into them ([`Replica::take_groups`]). The job first checks the hashes kept in it against its rows, since they decided what
    /// wasn't fetched, and then the whole's root as ever. A refusal counts in `history_mismatches` and in
    /// [`RerunStatus::history_onto_own_refused`]: it may be my own state's fault, so the same donor may be asked again,
    /// for everything. The default refuses.
    fn rerun_onto_own(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let _ = (frame, root, import, source);
        Err(ImportError::NotKept)
    }

    /// (S2 v1.44; regions, step 2) Takes a part of the world as it was at a signed frame, checked by the nodes above each
    /// record, with all it has taken of the same frame before. The first one starts the live world there; what more comes is
    /// stepped from that frame up to the present beside it and takes its place, as a history fetch's image does. The last one,
    /// with nothing missing, is the whole world, and its root must be the signed one.
    ///
    /// Until then the replica vouches for no frame from the signed one on ([`Replica::first_unvouched`]): it signs none, settles
    /// none and gives none to anybody.
    ///
    /// Only while [`Replica::portion`] is [`PortionState::Idle`], or to add what it said it [`PortionState::Needs`]; but one that
    /// [`Portion::starts`] is taken whatever came before. The default refuses.
    fn take_portion(&mut self, portion: Portion, source: &mut dyn EntrySource) {
        let _ = (portion, source);
    }

    /// (Regions) Becomes the part of a world that has what every part has and no place yet: `came` is somebody's answer for the cube
    /// of everything alone, of the line `of.0` and with the actions whose digest is `of.1`. The hash is taken from what came of it.
    /// Nothing changes if it isn't right. The default refuses.
    fn start_in_part(
        &mut self,
        came: &crate::presence::walking::Came<'_>,
        of: (LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<Started, crate::presence::walking::NotTaken> {
        let _ = (came, of, source);
        Err(crate::presence::walking::NotTaken::Whole)
    }

    /// (Regions, step 4) Starts as [`Replica::start_in_part`] does, beside the live world, which goes on as it was. Each advance steps
    /// both, this one first. One that was begun before is given up. The default refuses.
    fn start_beside(
        &mut self,
        came: &crate::presence::walking::Came<'_>,
        of: (LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<Started, crate::presence::walking::NotTaken> {
        let _ = (came, of, source);
        Err(crate::presence::walking::NotTaken::Whole)
    }

    /// (Regions, step 4) The same, only to be looked at ([`Replica::look_beside`]): the others' world as it goes on, while this machine
    /// works out what both sides did apart. It never takes the live one's place, so it lacks nothing if an action from before its start is
    /// here that its giver didn't have.
    fn start_to_look(
        &mut self,
        came: &crate::presence::walking::Came<'_>,
        of: (LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<Started, crate::presence::walking::NotTaken> {
        self.start_beside(came, of, source)
    }

    /// Whether the player sees and acts in the world beside the live one, if there is one ([`Replica::looked_at`]).
    fn look_beside(&mut self, on: bool) {
        let _ = on;
    }

    /// The world beside the live one while the player is in that one: what is drawn, reached for and pointed at is there. `None` while
    /// they are in the live one. Whatever others are told, and what is stated and saved, is the live one's all the while.
    fn looked_at(&self) -> Option<&dyn Replica> {
        None
    }

    /// The world begun beside the live one, to be asked and given cells like any.
    fn beside(&mut self) -> Option<&mut dyn Replica> {
        None
    }

    /// Whether something is here that a world of parts can't take in any more: an action from before that world began, or whatever
    /// couldn't be stepped again in time. From there on it is wrong and states nothing, and only a later beginning has it.
    fn lacks_from_before(&self) -> bool {
        false
    }

    /// Nobody is there who has another version: what couldn't be stepped again stays out, and so does an action from before this world began. This
    /// world counts as it is, until something else is lost. Whether there was any.
    fn let_loss_be(&mut self) -> bool {
        false
    }

    /// Whether what is missing changes who is a member, so that [`Self::let_loss_be`] doesn't let it be.
    fn lacks_a_member_change(&self) -> bool {
        false
    }

    /// Gives up the world beside the live one.
    fn leave_beside(&mut self) {}

    /// The world beside the live one takes its place, with all that was fetched for it. Of the old one the stated frames are kept until
    /// [`Places::left_behind`] has been asked. `false` where there is none.
    fn go_over_beside(&mut self) -> bool {
        false
    }

    /// From now on the states of all stated frames from this one on are kept, however many; with `None` as many as usual.
    fn keep_stated_from(&mut self, from: Option<Frame>) {
        let _ = from;
    }

    /// What came of the last [`Replica::take_portion`]. Asked on each tick while one is with the replica.
    fn portion(&mut self, source: &mut dyn EntrySource) -> PortionState {
        let _ = source;
        PortionState::Refused(ImportError::NotKept)
    }

    /// The roots this member is serving to a resync or a join, as a donor (S2 v1.9; F3, a slow member's resync from
    /// the newest final cut, @diverge-eng's slow-member design v2 S4). A whole-state fetch can outlast `T_keep`, past
    /// which the replica would release a final cut's snapshot, so each root named stays held, with its tree and its
    /// physics image, until a later call leaves it out.
    /// - **Level-triggered:** each call replaces the last one's list. pe-diverge passes every root it is serving, once
    ///   a tick, so a fetch that ends, fails or is abandoned holds nothing on, and an empty list holds nothing.
    /// - **It only keeps what is held:** name a root while [`Replica::tree`] still answers for it. A root the replica
    ///   no longer holds is ignored, and is never held again.
    /// - **It changes what is kept, never a result:** no root, vote or live state depends on it. The replica applies
    ///   it when it next releases held state (after a vote or a `finalize`), so a root left out is released then.
    /// - **The caller bounds it:** each root costs its snapshot (about 1.2 MB at 200 balls, 3.8 MB at 500) for as long
    ///   as it is named.
    ///
    /// Ignored by default, by a replica that keeps nothing of its own.
    fn set_served(&mut self, _roots: &[Hash]) {}

    /// (M2 F5) A donor's frame to serve a joiner from: the newest state I keep at or below `at_or_below` (a held root,
    /// or a ring keyframe at or above my base, re-stepped with exactly the set it stepped), with my root there and the
    /// heads of that set; the state is held, so its parts serve until the serve that names it ends
    /// ([`Replica::set_served`]). Never a state whose set lacks an entry I hold stamped below its frame
    /// ([`EntrySource::entries_past`]), nor one below a standing swap's frame, nor at or above a frame whose state lacks
    /// something of mine: a module I lack (whose activation it passed without it), my own preview
    /// (`not_canonical_from`), or a late change the live line lacks until a re-run brings it in. `None` when I keep no
    /// such state (the donor answers `NotHeld`). The default keeps none. A state held here and not yet named by a serve
    /// is released by the next `hold_at` or `set_served`: the driver serves each ask (pe-diverge's `serve_image`,
    /// which names it) before it takes the next one (@fable-reviewer).
    ///
    /// (M2 F6 E, @engine-architect's ruling on the donor's hitch) `HoldAt::Pending` when the state needs a re-step
    /// below the time floor and the replica runs those on a thread of its own: [`Replica::hold_done`] then gives the
    /// answer. A new `hold_at` cancels a pending one. The default keeps none (`HoldAt::Nothing`).
    ///
    /// (Fix (a), @engine-architect) With `at_least`, a joiner's `Admit` stamp, never a state below it, the near-ask
    /// re-step and a fallback included: `HoldAt::NotYet` while the newest grid frame at or below my bound is under it.
    /// A history fetch's ask passes `None`.
    fn hold_at(&mut self, at_or_below: Frame, at_least: Option<Frame>, source: &dyn EntrySource) -> HoldAt {
        let _ = (at_or_below, at_least, source);
        HoldAt::Nothing
    }

    /// (Fault bundles, divergence.md 6) The newest state [`Replica::hold_at`] would find at or below `at_or_below`, as
    /// makings another thread puts together: copying them is cheap, however large the world. Nothing is held, and a hold
    /// in progress goes on. The default keeps none.
    fn state_makings(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<StateMakings> {
        let _ = (at_or_below, source);
        None
    }

    /// (M2 F6 E) The answer of a pending [`Replica::hold_at`]: `None` while it runs (or with none pending); else what
    /// `hold_at` would have answered at once: `HoldAt::Held` (the state, held), `HoldAt::NotYet` (the ask's `at_least`
    /// is above what I can serve yet: the donor answers `NotYet`, design-reviewer's M1), or `HoldAt::Nothing` (no state
    /// found: the donor answers `NotHeld`, with no fresh `hold_at`). Never `HoldAt::Pending`. The default has none
    /// pending.
    fn hold_done(&mut self) -> Option<HoldAt> {
        None
    }

    /// (M2 F6 E) Drops a pending [`Replica::hold_at`]: its answer is never given. The default has none pending.
    fn cancel_hold(&mut self) {}

    /// (M2 F6 E, diagnostics) The first frame whose state this machine can't vouch for (a module activation it lacks,
    /// or whose re-step hasn't landed; its own preview; a late entry its live line lacks): its final reads and images
    /// stop below it. `None` when it vouches for every frame. The default vouches for all.
    fn first_unvouched(&self) -> Option<Frame> {
        None
    }

    /// (Regions, step 4a; @engine-architect) The first frame of which this machine itself holds back what became of the actions,
    /// whatever the others have settled: it can't vouch for it ([`Replica::first_unvouched`]), or has corrections of it still to
    /// tell. The view's `final_frame` stops there too, but also where a silent player stops it. `None` for no such frame.
    fn first_withheld(&self) -> Option<Frame> {
        self.first_unvouched()
    }

    /// (Regions, step 2) Whether something of the world this one came from isn't here yet ([`Replica::take_portion`]).
    fn is_part(&self) -> bool {
        false
    }

    /// (M2 F5) A joiner's import of a donor's image at the signed frame `frame`, whose signed root is `root`: the
    /// group's whole state there, replaced from empty, each part checked against the target root before anything is
    /// applied, then re-simulated on to the present (`import.cut`'s heads are the set's at `frame`), keyed by the frame
    /// and checked against `root`, whatever `import` names. `ImportError::RootMismatch` is the donor's fault (the
    /// image isn't the signed one); every other error is local. It replaced the import at a cut (gone in F6's cut
    /// retirement, 2026-12-17). [`ImportError::Pending`] while the state is put together beside the driver's thread: ask
    /// again on the next tick, by [`Replica::import_again`] (Isolation Invariance, step 18). The default refuses.
    fn import_signed(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let _ = (frame, root, import, source);
        Err(ImportError::NotKept)
    }

    /// The answer to a [`Replica::import_signed`] that was [`ImportError::Pending`], asked for on each later tick. The
    /// replica has that import, so nothing of it is copied again. [`ImportError::NotKept`] where it has none at `frame` with
    /// `root` under way, as the default.
    fn import_again(&mut self, frame: Frame, root: Hash, source: &mut dyn EntrySource) -> Result<Hash, ImportError> {
        let _ = (frame, root, source);
        Err(ImportError::NotKept)
    }

    /// (S2 v1.42) The live world goes on as the start of a new history, without the actions it lacks and nobody can give any
    /// more ([`HoldAt::Lacking`]): from here on it counts as complete, and can be served and signed again. The state itself
    /// stays as it is, and nothing is deleted. `source` is only read; on success the driver starts agreement again from
    /// [`StartedOver::frame`] with its heads ([`crate::agree::Agreement::rebase_live`]) before the next advance.
    ///
    /// When is the driver's to decide. The replica refuses, saying why and with nothing changed, while anything may still
    /// come in: a re-run under way or due, or an action it could still step. It goes by the changes the last advance took from
    /// `source`, so the driver calls it with nothing received since. Default: refused for good.
    fn start_over(&mut self, source: &dyn EntrySource) -> Result<StartedOver, StartOverRefused> {
        let _ = source;
        Err(StartOverRefused { why: "this replica can't", later: false })
    }

    /// (M2 A4, the user's C5 (b): no freeze during a history fetch) A history fetch's image at the signed frame
    /// `frame`, whose signed root is `root`, made the base of a re-run job instead of the live world. The call only
    /// starts the job, replacing any job running or pending (its base is below theirs); nothing of the image is built
    /// on the driver's thread (@engine-architect). The job's first step, on its own thread, builds the image's state
    /// and checks its root against `root` as [`Replica::import_signed`] does. A mismatch (the donor's fault) ends the
    /// job and counts `history_mismatches`, with nothing changed. Once the root holds, [`RerunStatus::history`]'s
    /// `checked` turns true and [`Replica::history_base_snapshot`] answers: the driver then re-bases agreement to
    /// `frame`, and the job is fed from `source` from the next advance on, lazily. It swaps in at a cut-grid frame near
    /// the present as a routed job does, and the live line steps on until then; `history_swaps` counts the swap and
    /// `history_failed` any other end, after which the live line is as it was. `Ok` with `root` once the job is based;
    /// `Err` if none can start (no re-runs here). For a member with a live world only: a first join imports
    /// ([`Replica::import_signed`]). The default refuses.
    fn rerun_from_signed(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let _ = (frame, root, import, source);
        Err(ImportError::NotKept)
    }

    /// (M2 F6; divergence.md 4.1, design note 4.3 step 1, "check myself first") Re-run my own history from the newest
    /// kept state at or below `from`, over the entries I applied, on the re-run machinery: its own thread, its swap
    /// near the present, no hitch. It is a change at `from` with no new entry, so it composes with a job running or
    /// pending (it joins it, or follows it). Its swap replaces the live line and records again the roots at the
    /// signature frames it passed, and a root that changed under the same set digest is signed again under a higher
    /// revision ([`Replica::sig_points_due`]). [`RerunStatus::recheck`] reports the outcome, `changed` included, so the
    /// caller never infers it from pair states. `Err(RootError::NotKept)` when no kept state at or below `from` can be
    /// a base: nothing started. The default keeps none.
    fn recheck(&mut self, from: Frame, source: &dyn EntrySource) -> Result<(), RootError> {
        let _ = (from, source);
        Err(RootError::NotKept)
    }

    /// (M2 A4) The base of the history fetch's job ([`Replica::rerun_from_signed`]) as the world model's read-only
    /// snapshot, as [`Replica::agreed_snapshot`] gives one, and its signed frame: from the root-checked image, never
    /// from the offer. There once the job checked the image's root (`RerunStatus::history`'s `checked`) until its swap
    /// or end, so a driver reads what it re-bases agreement with (the member table) from it (@api-eng). `None`
    /// otherwise. The default keeps none.
    fn history_base_snapshot(&self) -> Option<(Frame, Arc<dyn Any + Send + Sync>)> {
        None
    }

    /// The job based by [`Replica::rerun_from_signed`] is a world taken, not a history: the driver re-bases agreement only
    /// once it is live, so until then h stays where it is, and the job waits for none of the frames above it. Told at its check
    /// ([`HistoryJob::checked`]), before it is fed. What isn't here yet comes as a change, as any late entry does.
    fn history_is_taken(&mut self) {}

    /// (M2 A4) End the history fetch's job, if one is based ([`Replica::rerun_from_signed`]), without its swap: the
    /// live line as it is, nothing counted (`history_swaps`, `history_mismatches` and `history_failed` unmoved), and
    /// [`RerunStatus::history`] `None` after. For a driver that couldn't re-base agreement at the checked frame, which
    /// treats the case as its own (@api-eng; @engine-architect's M1 on pe-app's half). The default has none to end.
    fn cancel_history(&mut self) {}

    /// The newest published frame view (S5): published at most once per call, at the newest frame the live history
    /// has completed, whether or not that is the present (v1.10; F3's S5: a replica that trails wall time still shows
    /// its world). Never during a re-simulation or a replay, so no view goes back in time, and a replica that rolled
    /// back publishes again once it is back at its newest frame. The same `Arc` until the view changes: pe-app
    /// hands a view to the renderer only when `Arc::ptr_eq` says it is new, so a replica that rebuilds the `Arc` on
    /// every call costs a hand-over per tick.
    fn view(&self) -> Arc<FrameView>;

    /// The world model's own read-only snapshot of the live state, at [`Replica::frame`], for in-process readers
    /// that know the model: pe-app downcasts pe-world's `Arc<WorldSnapshot>` and hands it to pe-api once per published
    /// view (api.md 9.1, 11). Opaque here, since pe-seams doesn't know the model; the view stays render-only. Cheap by
    /// structural sharing, and unchanged while held. `None` from a model without one, the default (@coordinator-opus; S2 v1.7).
    fn world_snapshot(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }

    /// The world model's read-only snapshot of the state at `Cv`, the newest final cut this replica matched, and that
    /// cut's frame: exactly the cut's entries, never a prediction, and left alone by rollbacks, replays and imports.
    /// pe-app answers pe-api's `final_()` with it, so it never lags the final frame (api.md 9.1). `None` before the
    /// first agreed finalize, and from a model without snapshots, the default (@coordinator-opus;
    /// S2 v1.7).
    fn agreed_snapshot(&self) -> Option<(Frame, Arc<dyn Any + Send + Sync>)> {
        None
    }

    /// The live state for a file that keeps the domain: the world as [`Replica::world_snapshot`] gives it, and the physics of
    /// the very same frame, `None` where they can't be had apart from the world's. Costs about a keyframe, on the thread of
    /// the simulation, so it is asked for once per save. `None` from a model without snapshots, the default.
    fn state_to_save(&mut self) -> Option<StateToSave> {
        None
    }

    /// (Regions, step S) What it does with places from the domain's file. `None`, the default, for a replica that can't.
    fn places(&mut self) -> Option<&mut dyn Places> {
        None
    }

    /// (S2 v1.22; M2 F1, @fable-reviewer's design note 2.3) The frame signatures due, at most `max`, oldest first:
    /// this machine's own state at signature frames that no rollback can change any more (below its rollback floor,
    /// which while the vote runs is its newest final cut), each with the set digest of the entries it applied and its
    /// root. `horizon`: the source's h, below which a frame is settled (rule 3). What is returned counts as signed;
    /// the driver passes each to [`crate::Agreement::sign_frame`]. Empty by default (a replica without signatures).
    fn sig_points_due(&mut self, horizon: Option<Frame>, max: usize, source: &dyn EntrySource) -> Vec<SigPoint> {
        let _ = (horizon, max, source);
        Vec::new()
    }

    /// (Regions, step 3d) Whether everybody has only what is near them of this world now. Then they state that part instead of
    /// signing a root: [`Self::sig_points_due`]'s frames are those of [`Self::parts_held`].
    fn in_parts(&self) -> bool {
        false
    }

    /// (Regions, step 3d) The signature frames of which this machine can state its part ([`Self::part_at`]) in the world it
    /// has now, oldest first, each with that state's root: a frame that goes, or comes back with another root, isn't what was
    /// stated of it any more. Those of the frames [`Self::sig_points_due`] has given out alone, so nothing here is due that
    /// isn't there. Empty by default, and in a world that is there whole for everybody.
    fn parts_held(&self) -> Vec<(Frame, Hash)> {
        Vec::new()
    }

    /// The part at one of those frames, with the set digest of the entries it was computed with.
    fn part_at(&self, frame: Frame) -> Option<(Hash, Arc<dyn Part>)> {
        let _ = frame;
        None
    }

    /// (Regions, step 3) Whose machine this is, and how often in frames it states its part: said before each advance, whether or not
    /// the world goes by places yet. One advance may step the frame at whose end that begins and the next one, whose actions
    /// count already for what two compare. `settled`: up to which frame all parts are known to fit. What others tell of a later one may
    /// still come, or change, so every frame since can be stepped again.
    fn states_as(&mut self, me: MemberKey, every: u64, settled: Option<Frame>) {
        let _ = (me, every, settled);
    }

    /// (Regions, step 3) What this machine's part has to tell others and hears from them ([`crate::told`]). `None`, the
    /// default, where everybody has all of the world.
    fn tells(&mut self) -> Option<&mut dyn crate::told::Tells> {
        None
    }

    /// (Regions, step 3c) What it does for a player who walks on ([`crate::presence::walking`]). `None`, the default, where
    /// everybody has all of the world.
    fn walks(&mut self) -> Option<&mut dyn crate::presence::walking::Walks> {
        None
    }

    /// (Regions, step 4) What it does where two sides that didn't hear each other are put together ([`crate::returning`]). `None`, the
    /// default, where everybody has all of the world.
    fn returns(&mut self) -> Option<&mut dyn crate::returning::Returns> {
        None
    }

    /// What was told so far, for the statements.
    fn passed(&self) -> Option<&dyn crate::statement::Passed> {
        None
    }

    /// (Regions, step 4a) The members that the others go on without now, each with up to where their actions and statements are
    /// known. What they may have changed since is named by [`Self::open_parts`] from the next advance on.
    fn go_on_without(&mut self, silent: &[crate::statement::Silent]) {
        let _ = silent;
    }

    /// Since which frame `who` is a member in the live world: 0 if they aren't one there. That may be behind what is known already: somebody who has left and is let in again is there since their visit
    /// before until what came late is in. `None` if it can't tell.
    fn member_since(&self, who: &crate::MemberKey) -> Option<Frame> {
        let _ = who;
        None
    }

    /// (Regions, step 4a) What of the live world those may have changed; `None` while there is nobody.
    fn open_parts(&self) -> Option<crate::statement::OpenParts> {
        None
    }

    /// (Regions, step 3d) For those who are gone, the last frame at which time ran because of them, as the live world has it.
    fn ends(&self) -> crate::statement::Ends {
        crate::statement::Ends::default()
    }

    /// (Regions, step 4a) Whether `me` has said that its part ends, being too slow, and hasn't gone on with that of the others yet.
    fn part_ends(&self, me: &MemberKey) -> bool {
        let _ = me;
        false
    }

    /// (Regions; divergence.md 4.5q) The frame at which the part of `who` ended, if they haven't gone on since: whether anybody knows yet how
    /// far it goes ([`Self::ends`]) or not. So whoever knows of their own end sees every one that began before it.
    fn part_ended_at(&self, who: &MemberKey) -> Option<Frame> {
        let _ = who;
        None
    }

    /// (Every player holds the whole domain) How new what this machine has of the places of `who` is, who was taken out at `begun`, and of whoever was before. From then on
    /// nothing of theirs goes in here any more: what is said here is all that the others ever hear of it. `None` while something that came hasn't gone in yet.
    fn has_of(&self, who: &MemberKey, begun: Frame) -> Option<crate::statement::Words> {
        let _ = (who, begun);
        Some(Default::default())
    }

    /// (Regions, step 3d) The ends of which `me` has to say what it knows, as the live world has them.
    fn asked_of(&self, me: &MemberKey) -> Vec<crate::statement::Asked> {
        let _ = me;
        Vec::new()
    }

    /// (S2 v1.22; M2 F1) What kept this machine's own signature frames from being signed, counted since its start:
    /// frames passed without a record, records dropped for a root that can't be had, set roots refused. 0 in an
    /// ordinary session; pe-app reports them. Default: none (a replica without signatures).
    fn sig_counts(&self) -> SigCounts {
        SigCounts::default()
    }

    /// Those counted in [`SigCounts::stale_holes`] since this was asked last, for the log: each once. Default: none.
    fn take_lasting_gaps(&mut self) -> Vec<crate::LastingGap> {
        Vec::new()
    }

    /// How often something an edit made took the place of something here with the same id (world-model.md 2.1). 0 in every honest
    /// game; pe-app reports it. Default: none (a replica that doesn't count it).
    fn pushed_out(&self) -> u64 {
        0
    }

    /// (S2 v1.38) Whether the world's players are physics-based (world-model.md 6.6, config item 9), instead of walked
    /// by the mover: the same for a world's whole life, on every machine in it. pe-app steadies such a player's head
    /// before it sends it. Default: walked, or no players.
    fn physical_players(&self) -> bool {
        false
    }

    /// (S2 v1.38) How late input moved the local member's own body after it was shown ([`OwnFeet`]). Default: never (a
    /// replica without players).
    fn own_feet(&self) -> OwnFeet {
        OwnFeet::default()
    }

    /// Which objects the view's rolling check last found wrong, and what about them ([`crate::ViewCounters::missed`]); `None`
    /// if none ever was.
    fn view_wrong(&self) -> Option<&str> {
        None
    }

    /// (S2 v1.16, v0.1.3 P5) This machine's late-entry re-runs (replica.md, P5): the running job's progress, if one
    /// runs, and the stalls so far. This machine's own figures, never world state. Default: none (a replica without
    /// re-runs).
    fn rerun_status(&self) -> RerunStatus {
        RerunStatus::default()
    }

    /// (S2 v1.39; M3 A8, 1c-4) What the live world has of each chain, and how far the re-run is that will bring in what it
    /// lacks. This machine's own figures, for the report of a merge to the others. `None`, the default, from a replica
    /// that can't tell.
    fn live_line(&self, source: &dyn EntrySource) -> Option<LiveLine> {
        let _ = source;
        None
    }

    /// Every action the live world is made of, as runs in order of chain and seq, those its starting world came with
    /// included. `None`, the default, from a replica that can't tell.
    fn world_has(&self) -> Option<Vec<crate::agree::ChainRun>> {
        None
    }

    /// (S2 v1.39; M3 A8, 1c-4) From now on sign nothing and serve no state at or above `from`: the driver knows of a change
    /// of who is a member there, from another member's report, that this world lacks and whose entry isn't here. `None`:
    /// there is none. Default: nothing (a replica that signs nothing).
    fn hold_members_from(&mut self, from: Option<Frame>) {
        let _ = from;
    }

    /// (S2 v1.32; the re-sim frame budget, replica.md 4.4) The most time a rollback may take on the driver's thread:
    /// a late change whose re-simulation is predicted to take longer goes to a re-run job's copy instead, once that
    /// routing is on. `None`, the default, keeps every rollback inline. The prediction is this machine's own measured
    /// costs ([`ResimReport::restore_ns`], [`ResimReport::step_ns`]).
    fn set_inline_budget(&mut self, budget: Option<std::time::Duration>) {
        let _ = budget;
    }

    /// (A test's) The routing's costs fixed, whatever this machine measures after: the re-sim predictor's restore and
    /// step means if given, and what a swap costs here if given (the deferral's rule (a)). A row whose routing must
    /// decide the same way under any load. A replica without the routing ignores it.
    #[doc(hidden)]
    fn fix_routing_costs(
        &mut self,
        resim: Option<(std::time::Duration, std::time::Duration)>,
        swap: Option<std::time::Duration>,
    ) {
        let _ = (resim, swap);
    }

    /// (S2 v1.32; the re-sim frame budget, replica.md 4.4) What this machine's re-simulations did since the last call,
    /// for a debug display: those that ended, those under way, and the late changes reported. This machine's own
    /// figures, taken with its clock, never world state. Empty by default.
    fn resim_report(&mut self) -> ResimReport {
        ResimReport::default()
    }

    /// (S2 v1.18; divergence.md 4.2, script modules) The modules this replica's world names, each with its source's
    /// length: every row of the modules table (active, or scheduled at a later `activate_at`; a faulted row too, since a
    /// replay up to its fault needs the module) and every pending commit not voided. Each by its `author_module`, the
    /// hash [`Replica::module`] takes (`Hash::of("pe.logic.module", metered bytes)`), never the source's blob hash; the
    /// length is the row's or commit's `source.len`, the archive's (logic.md 4.1a, R-L1). Deduplicated by hash and
    /// sorted. pe-diverge keeps those [`Replica::module`] lacks, for [`module_wait`] and for `ModuleMissing`'s names. A
    /// world without scripts, the default, names none.
    fn module_sources(&self) -> Vec<(Hash, u64)> {
        Vec::new()
    }

    /// The identity of the script runner this replica steps with ([`RunnerIdentity`]): the hello compares it, and a
    /// fault bundle records it so that an offline replay refuses another runner (divergence.md 6). `None` without a
    /// runner, the default; such a replica refuses, locally, to step a world with module rows (@coordinator-opus; S2 v1.7).
    fn runner_identity(&self) -> Option<RunnerIdentity> {
        None
    }

    /// The metered bytes of a module this replica holds, which a row's `author_module` hashes
    /// (`Hash::of("pe.logic.module", bytes)`, logic.md 6.2), for a fault bundle (divergence.md 6). `None` when it
    /// doesn't hold it, the default (S2 v1.7).
    fn module(&self, _hash: &Hash) -> Option<Bytes> {
        None
    }

    /// All that it holds, also of scripts that were replaced since or that only somebody else's world has, by their hash. What is kept for a later merge is taken from these.
    fn modules(&self) -> Vec<(Hash, Bytes)> {
        Vec::new()
    }

    /// (Regions) From which frame on the world here lacks what a script did that this machine hasn't built, if it does, and whether its build has failed for good. From there on nothing is stated here, and everything is
    /// given on as a guess.
    fn without_a_script(&self) -> Option<(Frame, bool)> {
        None
    }

    /// (Regions) The scripts that run in the world here though this machine's build of them failed, by asset, each with the frame it starts in.
    fn scripts_not_built(&self) -> Vec<([u8; 32], Frame)> {
        Vec::new()
    }

    /// (Regions) From now on this machine's world counts as it is, without what those did: it is a version of its own that nobody else goes by. Or no longer so: what has counted by then still does, and whatever isn't built here
    /// from then on is waited for again.
    fn goes_on_without_them(&mut self, _on: bool) {}

    /// What its runner says about the scripts of its last live step, this machine's and never world state: each
    /// active script it didn't run, with why in a sentence (its module isn't held here, or it won't bind and why), and
    /// each script's last fault with its system and fault, where the world keeps only the frame and the code (logic.md
    /// 3.6). For pe-app's console and pe-api's `scripts_not_running` (S2 v1.12; M1 redo F5: the recording's lamp
    /// never bound, and nothing said so). Empty by default.
    fn script_notes(&self) -> ScriptNotes {
        ScriptNotes::default()
    }

    /// The physics groups of the live state, at the frame it is at ([`PhysicsGroups::frame`], the next frame to step,
    /// as [`Replica::frame`]): for the group-tint debug view only, never world state or a vote. Read on the simulation
    /// thread, which keeps them only for a view of the same frame. `None` by default (S2 v1.18).
    fn physics_groups(&self) -> Option<PhysicsGroups> {
        None
    }
}

/// One physics group: the unit re-solve step 4 hashes and restores (an island, or a non-static body with no island;
/// pe-physics `LiveGroup`). A replay's reach is made of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhysicsGroup {
    /// Its members, sorted; the least is its key, which is not an identity across frames.
    pub members: Vec<ObjectId>,
    /// Its bodies sleep.
    pub asleep: bool,
}

/// The live physics groups at a frame ([`Replica::physics_groups`]; S2 v1.18).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhysicsGroups {
    /// The state they were read from: the one a view of this frame shows.
    pub frame: Frame,
    /// By key.
    pub groups: Vec<PhysicsGroup>,
    /// The static bodies, in no group, sorted.
    pub statics: Vec<ObjectId>,
}

/// What a replica's runner says about its scripts ([`Replica::script_notes`]), keyed by the script's asset id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptNotes {
    /// Active scripts its last live step didn't run, with why.
    pub not_run: std::collections::BTreeMap<[u8; 32], String>,
    /// Each script the world marks faulted, with its fault on this machine: its system, frame and fault. From any
    /// step, rollback re-steps included, and dropped once the world no longer marks it (a rollback undid it, or the
    /// script left).
    pub faults: std::collections::BTreeMap<[u8; 32], String>,
    /// Each script that was refused a create or a copy for want of room, with the first reason (logic.md 4.4): it still
    /// runs. From any step, and kept until the script gets another version, so its author can be told once.
    pub no_room: std::collections::BTreeMap<[u8; 32], String>,
    /// Each script that failed on objects and is stopped there (logic.md 3.6), with their number, what went wrong on the
    /// last one, and some of the others: it runs on all that aren't among them.
    pub stopped_on: std::collections::BTreeMap<[u8; 32], (usize, String)>,
    /// The reads on cycles in its last live step's order, and the world's pins (logic.md 3.5), for pe-app's `cycles`.
    pub cycles: Vec<CycleNote>,
    /// What its last live step's order was computed from, for the commit's order preview (logic.md 3.5).
    pub order: std::sync::Arc<OrderInputs>,
}

/// What a runner's order (logic.md 3.5) is computed from, as plain data: pe-app decodes the manifests again with
/// pe-logic to preview a commit's changes to the order (design-order-preview r2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderInputs {
    /// The bound scripts, in key order.
    pub scripts: Vec<OrderScript>,
    /// The world's pin rows, in the table's order.
    pub pins: Vec<OrderPin>,
    /// Active scripts it isn't running (no module, or no bind): left out of the order, so a preview can't check them.
    pub not_running: Vec<[u8; 32]>,
    /// The fields the bound scripts' pure links drive (logic.md 3.7), oldest script first, then in manifest order: of two
    /// links on one field of one object, the later one's value stands.
    pub drives: Vec<Drive>,
}

impl OrderInputs {
    /// The link that drives field `field` (its index in the description) of `component` on an object that carries the
    /// components `has` says it does.
    pub fn driver(&self, component: u128, field: u32, has: impl Fn(u128) -> bool) -> Option<&Drive> {
        (self.drives.iter().rev())
            .filter(|d| d.component == component && d.fields.as_ref().is_none_or(|l| l.contains(&field)))
            .find(|d| d.needs.iter().all(|&c| has(c)))
    }
}

/// Fields of one component a pure link drives, on every object that carries what the link needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub asset: [u8; 32],
    /// The link's name in its script.
    pub link: String,
    /// What an object carries for the link to run on it: the script's tag and every component of its own row.
    pub needs: Vec<u128>,
    pub component: u128,
    /// The fields, by index in the component's description; `None`: all of them.
    pub fields: Option<Vec<u32>>,
}

/// One of the world's cycle pin rows in [`OrderInputs`] (pe-world `cycle_pins`, logic.md 3.5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderPin {
    pub asset: [u8; 32],
    pub system: String,
    pub component: u128,
    /// One field of the component, by name; `None`: every field the reader reads.
    pub field: Option<String>,
    /// `Kept` (this step against the script's own `prev`); otherwise `Cut`.
    pub kept: bool,
}

/// One bound script in [`OrderInputs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderScript {
    pub asset: [u8; 32],
    /// The frame its asset first activated: its age in the order.
    pub born: u64,
    /// Its manifest's bytes, as the module gave them.
    pub manifest: std::sync::Arc<[u8]>,
    /// Its components' ids, one per manifest component, as bound.
    pub ids: Vec<u128>,
    /// The world has stopped it, so it has no place in the order.
    pub stopped: bool,
}

/// One read in the order's cycles, one read the script marked `prev`, or one pin ([`ScriptNotes::cycles`]). A system
/// is a script's asset and the system's name; `None` is the physics step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleNote {
    pub reader: Option<([u8; 32], String)>,
    /// The system that writes what `reader` reads; `None` for the physics step, and for a mark's or a pin's note.
    pub writer: Option<([u8; 32], String)>,
    pub component: u128,
    /// The field read; for a pin's note, the field its row names.
    pub field: NoteField,
    pub how: CycleHow,
    /// The pin row that holds the read, by the field it names: for [`CycleHow::Pinned`], [`CycleHow::WithWriter`] and
    /// [`CycleHow::Kept`].
    pub row: Option<NoteField>,
}

/// Which of a component's fields a [`CycleNote`] is about.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoteField {
    /// All of it: a read of the whole component, or a pin row naming no field.
    All,
    /// One field, by its index in the component's description.
    Field(u32),
    /// A pin row's field name that its component's description doesn't have.
    NoSuch(String),
}

/// How a [`CycleNote`]'s read stands this step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CycleHow {
    /// On a cycle, read this step's value: the cycle is cut elsewhere.
    OnTime,
    /// Read one step late: the default rule (oldest first) cut the cycle here.
    Late,
    /// Read one step late: the world's pin on this field (or the component) cut the cycle here.
    Pinned,
    /// Read one step late with a pinned read of another field: the same writer writes both, and the pin took every
    /// read of that writer (logic.md 3.5).
    WithWriter,
    /// Read this step: a kept pin decided this writer.
    Kept,
    /// Read one step late by the script's own `prev` mark (or an all-`prev` `reads:` list): a kept pin reads it this
    /// step.
    Marked,
    /// Marked `prev`, but read this step from at least one writer: a cycle through the mark was broken there.
    MarkedOnTime,
    /// A pin that cuts nothing: its read is on no cycle, or its script or system isn't running.
    PinUnused,
    /// A pin cut only part of its read: a declared stage or another pin kept the reader after at least one writer.
    /// The read's own notes say, writer by writer, whether it is read late or this step.
    PinNotHonoured,
    /// A kept pin whose read is still one step late: the default rule broke the cycle there.
    PinKeptLate,
    /// An earlier pin already decided a writer this one selects (the first row to select a writer decides).
    PinShadowed,
    /// The pin names a field its component doesn't have.
    PinNoSuchField,
}

/// This machine's re-simulations since the last [`Replica::resim_report`] (S2 v1.32): a debug display's figures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResimReport {
    /// Re-simulations that ended since the last call, oldest first (at most 1024; older ones are dropped).
    pub ended: Vec<Resim>,
    /// Those under way now.
    pub running: Vec<ResimRunning>,
    /// Each late change reported since the last call (at most 1024).
    pub late: Vec<LateChange>,
    /// The predictor's means, in nanoseconds: restoring a keyframe, and re-stepping one frame. `None` before the first.
    pub restore_ns: Option<u64>,
    pub step_ns: Option<u64>,
    /// The routing's totals so far (the budget's second part, replica.md 4.4).
    pub routing: ResimRouting,
    /// Each re-run job's swap installed since the last call, oldest first: its time on the driver's thread (the world
    /// and transfer restored, and C3's root taken there). At most 1024.
    pub swaps: Vec<std::time::Duration>,
    /// The checks of masked rollbacks during play so far, and each one that found a difference since the last call.
    pub mask_check: MaskCheck,
    pub mask_check_failed: Vec<MaskCheckFailed>,
    pub look_check: LookCheck,
}

/// The rolling checks of what a machine remembers for its scripts, since the replica started: a few objects at a time,
/// compared with the world. What was wrong once is given up for good. Any miss is a fault of the engine, and this machine
/// may have been out of step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LookCheck {
    /// Where the links and the systems that wait for a change look (logic.md 3.7): the objects compared (0 says that it
    /// never ran), and how many links and systems were found to have left one out.
    pub compared: u64,
    pub missed: u64,
    /// Where the searches have the objects (logic.md 3.4): those compared, and the differences found.
    pub near_compared: u64,
    pub near_missed: u64,
}

impl LookCheck {
    pub fn add(&mut self, o: &LookCheck) {
        self.compared += o.compared;
        self.missed += o.missed;
        self.near_compared += o.near_compared;
        self.near_missed += o.near_missed;
    }
}

/// The checks of masked rollbacks during play since the replica started ([`ResimReport::mask_check`]). A rollback is
/// masked when it re-steps only the objects a change can have reached. Now and then a copy steps everything since the
/// last check again, whole, on a thread of its own, and the two states are compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaskCheck {
    pub started: u64,
    pub passed: u64,
    /// Checks that found a difference. The first turns masked rollbacks off (`off`) for the replica's life.
    pub failed: u64,
    /// Rechecks ([`Replica::recheck`]) that changed this replica's state where masked rollbacks had been: the first turns
    /// them off too. A recheck can also change the state for another reason, such as an entry the live line had lost:
    /// `corrected_from`, the frame the first one started from, tells which it was in the logs.
    pub corrected: u64,
    pub corrected_from: Option<Frame>,
    /// Checks that couldn't start, or ended with no answer. The masked rollbacks they were for wait for the next one.
    pub dropped: u64,
    /// Bases taken with masked rollbacks behind them that no check had proven: a change came below the last base, or
    /// no check could start or end for too long.
    pub rebased: u64,
    /// Frames from a check's time to its start, over all and the most, while one was running or a re-run was under way.
    pub waited: u64,
    pub waited_max: u64,
    pub off: bool,
}

/// A check of masked rollbacks that found a difference ([`ResimReport::mask_check_failed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskCheckFailed {
    /// The frame the whole copy stepped from, the frame compared, and the newest frame the check was to compare.
    pub from: Frame,
    pub at: Frame,
    pub to: Frame,
    /// The physics hash and world root at `at`: the live line's, and the whole copy's.
    pub masked: (Hash, Hash),
    pub whole: (Hash, Hash),
    /// How many objects differ, and the first few by id.
    pub differ: u64,
    pub objects: Vec<ObjectId>,
}

/// The re-sim frame budget's routing totals since the replica started ([`ResimReport::routing`]): the late changes sent
/// to a re-run job instead of an inline rollback, and those kept inline only because a late pose's preview stood, by
/// what the live line lacked (hand poses only, or any other entry) and whether the rollback was predicted over the
/// inline budget or within it. A display tells "not needed" (within) from "refused" (over) by them. "Over" means the
/// routing would have deferred it: over the budget and over what a swap costs here (rule (a)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResimRouting {
    pub deferred: u64,
    /// Swaps installed so far, and the longest one's time on the driver's thread in nanoseconds
    /// ([`ResimReport::swaps`]).
    pub swaps: u64,
    pub swap_ns_max: u64,
    pub kept_pose_over: u64,
    pub kept_pose_within: u64,
    pub kept_other_over: u64,
    pub kept_other_within: u64,
    /// Frames re-stepped inline by rollbacks for changes below a standing swap's frame, which roll the live line back
    /// to it (not routed; the routing's known limit).
    pub below_swap_frames: u64,
    /// (Rule (a)) Late changes over the budget kept inline because a swap costs more here, and the swap cost in force
    /// (install plus catch-up, the 90th percentile of the newest 16, in nanoseconds; 0 with none measured).
    pub kept_by_swap_cost: u64,
    pub swap_cost_ns: u64,
    /// Rollbacks of the live line to a state above the stamp of an entry shown early as a preview: they don't step
    /// that entry again.
    pub above_preview: u64,
    /// The check that goes round during play: resting bodies compared with what the saved states hold of them, and those
    /// that differed. Any is a fault of the engine: something changed a body at rest without saying so.
    pub resting_checked: u64,
    pub resting_wrong: u64,
    /// The same of what roots keep from one to the next (the hash trees of the physics, the objects and the tables, and the
    /// rows of the bodies): entries compared with what they stand for, and the wrong ones.
    pub leaves_checked: u64,
    pub leaves_wrong: u64,
    /// Swaps whose handed-over physics world was compared with one built anew, in debug builds and long runs. One that
    /// differs is refused.
    pub handed_checked: u64,
    /// The same for what the world keeps beside its rows to find them by: what was compared, and what no longer agreed.
    /// Any is a fault of the engine, and this machine may have been out of step.
    pub kept_checked: u64,
    pub kept_wrong: u64,
}

/// One re-simulation ([`ResimReport::ended`]): a rollback re-stepped on the driver's thread, or a re-run job's copy
/// on a thread of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resim {
    /// The frame it re-stepped from: the keyframe restored, or the job's base.
    pub from: Frame,
    /// The frames it re-stepped.
    pub frames: u64,
    /// On a thread of its own (a re-run job's copy), not the driver's.
    pub on_thread: bool,
    /// Inline, the restore and the re-steps on the driver's thread; on a thread, the time from its start to its end.
    pub took: std::time::Duration,
    /// The awake bodies: the most while it re-stepped (inline), or the live world's at its start (on a thread). A
    /// rough measure of its cost.
    pub objects: u32,
    /// Each time the present moved on before it was done (the driver's call ended, its budget spent): the frames
    /// re-stepped and the time taken by then.
    pub yields: Vec<(u64, std::time::Duration)>,
    /// It reached where it was going; false when a later rollback, a replay or an import cut it short.
    pub finished: bool,
}

/// A re-simulation under way ([`ResimReport::running`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResimRunning {
    pub on_thread: bool,
    /// How many frames behind the present it is now.
    pub behind: u64,
    /// As [`Resim::objects`].
    pub objects: u32,
}

/// A late change ([`ResimReport::late`]): the lowest frame whose entries changed in one report, and how far behind
/// the present it was when reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LateChange {
    pub frame: Frame,
    pub behind: u64,
}

/// Why a change couldn't be stepped again, for the log ([`RerunStatus::lost_why`]; asked for by @engine-architect).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WhyLost {
    /// What the change was.
    pub why: &'static str,
    /// The present then, and the floor.
    pub at: Frame,
    pub floor: Frame,
    /// Nothing from before that is read any more.
    pub read_from: Option<Frame>,
    /// The last frame that had settled.
    pub settled: Option<Frame>,
    /// The newest state that was still kept from the change's frame or before.
    pub kept: Option<Frame>,
}

impl std::fmt::Display for WhyLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let frame = |of: Option<Frame>| of.map_or("none".to_string(), |f| f.0.to_string());
        write!(
            f,
            "{}; at frame {}, floor {}, settled {}, read from {}, newest state kept before it {}",
            self.why,
            self.at.0,
            self.floor.0,
            frame(self.settled),
            frame(self.read_from),
            frame(self.kept)
        )
    }
}

/// This machine's late-entry re-runs ([`Replica::rerun_status`], S2 v1.16).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RerunStatus {
    /// The running job, if one runs.
    pub job: Option<RerunJob>,
    /// Jobs whose copy ran at most 1.25x real time (replica.md, P5): each keeps chasing until the driver takes a newer
    /// signed image as its base (pe-app's catch-up, M2 S1).
    pub stalls: u64,
    /// (S2 v1.19) Runs of cuts stranded at the swap's checks (C1, C2): no root could ever come for them and none
    /// rooted between them, so each run went to rung 2 (replica.md, P4, "Stranded cuts"). Nonzero is a bug to report,
    /// never a normal outcome.
    pub stranded: u64,
    /// (S2 v1.19) Times the fold of the held set restarted at the tail from the tail's own state, with no mark there,
    /// after a swap: the case the fold's mark rule leaves open (replica.md, P4, "Stranded cuts"). Nonzero is a bug to
    /// report.
    pub fold_fallbacks: u64,
    /// How often the fold of the entries' set started again at the tail, having passed it before its state was made.
    pub fold_tail_restarts: u64,
    /// Late changes no kept state could be a base for: each is lost until another player's world is taken.
    pub no_base: u64,
    /// (S2 v1.20) Cuts stranded at the swap's checks for about 4 s with the run still short of 3: the backstop's
    /// known limit, which it never repairs (replica.md, P4, "Stranded cuts"). Nonzero is to look at, not proof of a
    /// bug: a view can last about 10 s on a very bad link.
    pub stranded_alone: u64,
    /// (S2 v1.21) Catch-up samples taken with the copy at its cap, the live frame, while that trails the present: never
    /// counted in `stalls`. Nonzero says this machine's live line trails the present, not that the copy is slow.
    pub capped: u64,
    /// (S2 v1.21) A late entry's re-run is under way: a job, a pending start or follow-up, or a late entry the live line
    /// lacks until a final cut at or above the swap's T. A driver then reports a change at its own frame, never raised
    /// to a final cut's (a copy that read the frame would lack the entry for good); pe-app's coalescer raises a held
    /// one only while this is false.
    pub under_way: bool,
    /// The lowest frame of what the live line lacks until a re-run brings it in: a late entry, or a place that comes in. `None`: nothing is
    /// still to come. Unlike [`Self::under_way`] it doesn't stand while only a swap's floor does.
    pub lacking_from: Option<Frame>,
    /// (S2 v1.21) Changes the source reported below the replica's tail (the history horizon broken, P2), each also a
    /// protocol fault. Nonzero is a bug.
    pub horizon_violations: u64,
    /// (S2 v1.23) Swaps parked above the live frame that waited for the live line to reach them, and the longest wait
    /// in live present frames (replica.md, P4, "A swap ahead of the live line"). A wait as long as a backlog's intake
    /// says the live line is pinned below the swap.
    pub parked_waits: u64,
    pub parked_wait_max: u64,
    /// (S2 v1.23) Follow-up jobs started, the frames they re-stepped from their bases in all, and those that started
    /// below the copy state pinned for them (replica.md, P6, "The follow-up's base").
    pub followups: u64,
    pub followup_frames: u64,
    pub followup_unpinned: u64,
    /// (S2 v1.23) Finalizes held back because my root at the cut came from a running job's copy no swap had handed
    /// over yet, waiting for that swap (replica.md, P4, "A cut a running copy rooted").
    pub final_waits: u64,
    /// (S2 v1.24) Frames of the history below the floor read from the source's entry log on disk
    /// ([`EntrySource::entries_spilled`], P2-8's replica side): a re-run's fold and feed for a member back from
    /// longer than the source keeps in memory.
    pub spill_reads: u64,
    /// (S2 v1.24) Covered cuts this machine refused at vote time (`Damaged`) because a late entry's re-run was lost
    /// (no base: a frame kept neither in memory nor on disk; or a failed job) with nothing running that could root
    /// them, once per cut; and, while that state holds, the frame of the lowest lost change. Rung 2 starts only from a
    /// final cut, so if the members in this state block the quorum, finality stops for the session (replica.md,
    /// "A re-run that can't be rooted"). Nonzero is to report; honest runs keep it 0.
    pub lost_refused: u64,
    pub lost_since: Option<Frame>,
    /// (S1 finding 3) The lowest change a re-run lost, whether or not another job runs meanwhile: `lost_since` without
    /// its idle filter. It goes only when the change comes in (a swap from a signed image, an import, or a roll-back at
    /// or below it), so a driver tracking a loss reads it, never `lost_since`, which reads `None` while any job runs.
    pub lost: Option<Frame>,
    /// How things stood as that was lost, for the log.
    pub lost_why: Option<WhyLost>,
    /// (M2 F6 E; @engine-architect's ruling on F5 row 1, part 3; @diverge-eng's rekey) The lowest frame from which this
    /// machine knows its state lacks something it couldn't apply: a lost late action (`lost_since`), or the first
    /// activation frame of a module counted gone here that has since arrived (`late_module`): such a module runs
    /// from its arrival on and is never replayed into the history, so only taking a world cures it. A module still
    /// gone (not held) is not in it: that is the build asymmetry standing. `None` when neither.
    pub unapplied_from: Option<Frame>,
    /// (Part 3) The module counted gone here that has since arrived with the lowest first activation frame, and that
    /// frame: for the notice that names its script ("arrived too late to apply to past frames"), never "can't
    /// confirm the game".
    pub late_module: Option<(Hash, Frame)>,
    /// (S1; @engine-architect's choice on the no-keeper serve guard) The lowest stamp of an entry this machine holds
    /// that its world lacks, and no re-run under way brings in: one that reached it after the import or history base
    /// its world rests on, stamped below it (a joiner's late entries, until a history fetch's swap or a world taken
    /// brings them in; for good once it gave up that fetch). Serving only: a donor's images at or above it are refused,
    /// as at `unapplied_from`, but nothing else reads it (no repair, no self-check: a history fetch under way is no
    /// fault). `None` when the world lacks none, and in every implementation without imports.
    pub lacked_from: Option<Frame>,
    /// (S2 v1.36) The frames a standing swap's replaced line covers, `a..=b` inclusive: the kept and held states there
    /// are the line the re-runs replaced, so a donor serves none of them (pe-replica's `replaced_at`). The line stands
    /// from a re-run's swap until the time floor passes the newest swap's T with no job left; back-to-back swaps keep
    /// it standing, from the lowest late entry of all of them up to below the newest T. Log and diagnosis only
    /// (@api-eng's swap-wait term). `None` when no swap's line stands, and in every implementation without re-runs.
    pub replaced: Option<(Frame, Frame)>,
    /// (S2 v1.37) Join asks served inside that span (pe-replica's swapped hold): states held at the ask's grid frame,
    /// re-stepped on the hold thread from a swapped-in copy's own saved state, or from the live line's below the span.
    /// Beside them: the roots checked against the copy's own root at that frame, the mismatches among them (a copy
    /// and a re-step of one set that disagree, a determinism break: each one is a bug to report, and the state is never
    /// served), and those served with no copy root there to check against.
    pub swapped_holds: u64,
    pub swapped_hold_checks: u64,
    pub swapped_hold_mismatches: u64,
    pub swapped_hold_unchecked: u64,
    /// (S2 v1.37, @fable-reviewer's coverage check) Of those served, the ones re-stepped from a live kept state below
    /// the span (a copy's state there was evicted or no longer the set's); the longest re-step, in frames and in wall
    /// time on the hold thread; and the swapped holds refused because the source no longer kept the entries down to
    /// any base.
    pub swapped_hold_live_bases: u64,
    pub swapped_hold_frames_max: u64,
    pub swapped_hold_ns_max: u64,
    pub swapped_hold_no_entries: u64,
    /// (The release swap loop) Late entries below a standing swap's T, at or above the floor, rolled back onto the last
    /// copy's own state there with T dropping to it, instead of another re-run and swap; and the longest such lowering
    /// on the live thread (the copy's physics rebuilt, its transfer restored, the roll-back), in nanoseconds.
    pub lowered: u64,
    pub lowered_ns_max: u64,
    /// (S2 v1.25) Roots at cuts worked on across calls (C, the 5-minute absence): the slices of re-step paused or
    /// resumed and the frames they stepped, the longest such slice (wall time, including its restores and saves, and
    /// frames), the works dropped (a lineage or epoch change, a replay, a cut no longer asked for), and the cut's frame
    /// of the one in progress. A member that never falls far behind its final cut keeps them 0.
    pub root_slices: u64,
    pub root_slice_frames: u64,
    pub root_longest_slice_ns: u64,
    pub root_longest_slice_frames: u64,
    pub root_dropped: u64,
    /// Works finished in a call that asked for another cut: carried to completion for the newer cut's re-step to
    /// resume from, rather than restarted.
    pub root_carried: u64,
    pub root_working: Option<Frame>,
    /// The longest call's walk (wall time), the drops that came while walking, and the frames of re-step the other
    /// drops threw away (@fable-reviewer: whether a drop loses re-step or only a walk).
    pub root_longest_walk_ns: u64,
    pub root_dropped_walking: u64,
    pub root_dropped_frames: u64,
    /// (S2 v1.26) The drops by reason, which add up to `root_dropped` (@fable-reviewer: each drop names itself).
    pub root_drops: RootDrops,
    /// (S2 v1.27) The frame of my last import while my floor is still below it: the cut a rung-2 repair, a join or a
    /// refresh imported at, until a final cut at or above it is finalized. Not about re-runs: it mirrors the value the
    /// replica's `Damaged` answer below an import tests ("below my last import there is no history of mine"), so a
    /// driver skips a final cut below it, as a height `final_cut()` jumps over (glue item, fault 2). `None` with no
    /// such import, and in every implementation without imports.
    pub below_import: Option<Frame>,
    /// (S2 v1.30) Re-run jobs started so far, how many of them failed, and how many late changes took the no-base path
    /// instead of a job (no valid base, or one the source can no longer feed) or lost their job when its feed met a
    /// frame the source no longer keeps (counted apart from the failures); each failure and each no-base also counted
    /// as a fault. Honest runs have none of the last two on a member that stayed on time; pe-app's join row asserts
    /// them against main's (pe-agree's read-out, condition 1 on (i-2)).
    pub jobs_started: u64,
    pub jobs_failed: u64,
    pub jobs_no_base: u64,
    /// (M2 A4) The history fetch's job ([`Replica::rerun_from_signed`]) while it is based and not yet swapped in;
    /// how many such jobs swapped in so far, how many ended because the image's root wasn't the signed one (the
    /// donor's fault: ask another), and how many failed otherwise (no feed, a feed past a frame the source dropped, a
    /// refused install), each leaving the live line as it was.
    pub history: Option<HistoryJob>,
    pub history_swaps: u64,
    pub history_mismatches: u64,
    pub history_failed: u64,
    /// (Isolation Invariance, step 18) Of `history_mismatches`, those of a job patched onto a state of mine
    /// ([`Replica::rerun_onto_own`]).
    pub history_onto_own_refused: u64,
    /// (M2 A4) Running jobs a history job dropped at its start (a re-run job, or an earlier history job), each counted
    /// in `jobs_started` and never done: their changes go to the history job, or back pending if it ends without its
    /// swap (@api-eng: so started = done + missed + the rest adds up).
    pub history_superseded: u64,
    /// (M2 F6) The last recheck asked ([`Replica::recheck`]), until the next one; `None` before the first.
    pub recheck: Option<Recheck>,
}

/// (S2 v1.33) Where a by-chain read of one chain starts ([`EntrySource::entries_past_from`]): the seqs past `after`,
/// and the seqs inside `holes`, half-open ranges `[from, to)` at or below it that an earlier read didn't find (never
/// received, or held back by the source's member filter). Ranges, so one far-ahead seq over a long gap costs one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRead {
    pub chain: ChainId,
    /// The chain's author, from a cut's head or an earlier read's answer.
    pub author: MemberKey,
    pub after: u64,
    pub holes: Vec<(u64, u64)>,
}

/// What [`Replica::pull_base`] has to compare a donor's image with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullBase {
    /// Nothing: every leaf is fetched.
    None,
    /// A state of mine whose tree is being built: asked again on the next tick.
    Making,
    /// Its tree is ready ([`Replica::pull_base_tree`]).
    Ready,
}

/// (S2 v1.44; regions, step 2) Some of the world at a signed frame ([`Replica::take_portion`]): what came since the last one.
#[derive(Clone, Debug, PartialEq)]
pub struct Portion {
    /// It is a pull's first: nothing of an earlier one is any part of it, not even of one of the same frame. That one's giver may
    /// have given what was wrong, and the records come anew.
    pub starts: bool,
    /// The signed frame, with the heads of its set, and the root signed there.
    pub cut: Cut,
    pub target_root: Hash,
    pub records: Vec<Record>,
    pub blobs: Vec<Bytes>,
    /// Parts of the donor's physics ([`Replica::physics_part`]): of every body these records are of.
    pub bodies: Vec<Bytes>,
    /// The cubes that something is still missing from, in what a walk of the donor's tree has seen. None: this is all of the
    /// world.
    pub missing: Vec<CellKey>,
}

/// Where a replica started in a part of a world ([`Replica::start_in_part`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Started {
    pub at: Frame,
    /// The last action of every chain in its state: agreement goes on from these.
    pub heads: Vec<ChainHead>,
    /// The hashes of what may differ from part to part (pe-world `World::apart_hashes`), to compare with a second member's.
    pub apart: [Hash; 5],
    /// If all of the domain came ([`crate::presence::walking::CellAsk::ALL`]).
    pub heard: Option<GoesOn>,
}

/// What comes along with a whole domain for whoever starts with it to go on from with the others ([`crate::presence::walking::Walks::give_all`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoesOn {
    /// Up to which frame each player's word is in it on what changed where they are, its giver's too.
    pub words: BTreeMap<MemberKey, Frame>,
    /// Places that have changed lately at its giver's. Not everybody may have been told of it yet, and once whoever did it and the giver have gone, only whoever started
    /// can tell them.
    pub news: BTreeSet<CellKey>,
    /// Its giver holds back something that somebody did before that frame, whose return isn't in there yet. The heads don't say so: they name the last action of each chain that is in it, and
    /// what is held back may lie before that. Whoever starts with it lacks that, whether it is there yet or not.
    pub lacks: bool,
}

/// Where a replica is with a [`Portion`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortionState {
    /// It has none under way: the last one is in the live world.
    Idle,
    /// It is being put together and checked.
    Making,
    /// It rests on more: these objects, which something in it names and an honest world always has, and the physics of these
    /// bodies. Another portion of the same frame adds them.
    Needs { objects: Vec<ObjectId>, bodies: Vec<ObjectId> },
    /// It is right, as far as it goes, and is being stepped up to the present.
    Stepping,
    /// It can't be taken: what was taken before stays.
    Refused(ImportError),
}

/// What came of a part of a donor's physics put into [`Replica::pull_base`]'s state ([`Replica::groups_taken`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupsTaken {
    /// No part was given ([`Replica::take_groups`]), or its state is gone.
    None,
    /// It is being put together: asked again on the next tick.
    Making,
    /// Groups of mine it replaces hold these bodies too, and it has nothing on them: they are to be asked for with the
    /// rest.
    More(Vec<ObjectId>),
    /// The physics put together hash to the signed root's.
    Ready,
    /// They don't, or the part is no good. The whole image is fetched.
    Refused,
}

/// (M2 A4) A history fetch's re-run job ([`RerunStatus::history`]): the signed frame it is based at, whether its
/// image's root was checked against the signed one (re-base agreement once it is), and how many frames its copy
/// trails the live present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryJob {
    pub base: Frame,
    pub checked: bool,
    pub behind: u64,
}

/// (M2 F6) A recheck's progress and outcome ([`Replica::recheck`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recheck {
    /// The frame it was asked from.
    pub from: Frame,
    /// It ended: its job swapped in, or ended without a swap (`failed`).
    pub done: bool,
    /// Its swap changed a root I had recorded at a signature frame it passed, or my live root at its swap frame: my
    /// state had been wrong, and is now the re-run's.
    pub changed: bool,
    /// It ended without a swap (no base after all, a failed or dropped job): nothing was checked, nothing changed.
    pub failed: bool,
}

/// (S2 v1.26) Why roots' works were dropped ([`RerunStatus::root_drops`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RootDrops {
    /// Not asked for three ticks.
    pub unasked: u64,
    /// A lineage change (a floor move, an import, a swap).
    pub lineage: u64,
    pub epoch: u64,
    /// A replay began.
    pub replay: u64,
    /// A final cut's work took its place.
    pub displaced: u64,
    /// The base moved under a walk.
    pub base_moved: u64,
    /// A live change below a final cut's begun re-step.
    pub changed_below: u64,
    /// Its walk or re-step answered an error.
    pub error: u64,
}

/// (S2 v1.42) Why [`Replica::start_over`] did nothing, and whether it may work a moment later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartOverRefused {
    pub why: &'static str,
    pub later: bool,
}

/// (S2 v1.42) What [`Replica::start_over`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartedOver {
    /// The first frame of the new history, and the state's root there.
    pub frame: Frame,
    pub root: Hash,
    /// Its heads: what the world has, and on each chain of `without` the last action it now goes without.
    pub heads: Vec<ChainHead>,
    /// The chains with actions it goes without: how far the world had them, and the head it names now.
    pub without: Vec<(u64, ChainHead)>,
}

/// (S2 v1.39) What a replica's live world has ([`Replica::live_line`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveLine {
    /// Per chain, the highest action number up to which the world has it all, places left out on purpose aside.
    pub heads: Vec<(ChainId, u64)>,
    /// The chains with an action below the world's import that it lacks and no re-run brings in
    /// ([`RerunStatus::lacked_from`]).
    pub lacked: BTreeSet<ChainId>,
    /// Whether a re-run, or one still to start, brings in a late action; and the frames all of them have to go.
    pub pending: bool,
    pub left: u64,
    /// How often re-runs have started, or started again from further down.
    pub restarts: u32,
    /// A re-run was lost ([`RerunStatus::lost`]).
    pub lost: bool,
}

/// A running re-run job ([`RerunStatus::job`]): live frames since it started, how far its copy trails the live present
/// in frames, and whether it has stalled (its copy at most 1.25x real time).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RerunJob {
    pub age: u64,
    pub gap: u64,
    pub stalled: bool,
    /// (Regions) It only brings in what others said of their places, as of some time ago: the shown world lacks no action, so nobody is
    /// behind because of it.
    pub for_places: bool,
}

/// A script runner's identity, as canonical bytes rather than a hash, so that a refusal can say what differed (S2 v1.7;
/// divergence.md 6, 11.1). It covers the runner's own build, not the app's: the wasmtime version; every wasmtime
/// setting that can change a result (the enabled proposals, relaxed SIMD among them, and NaN canonicalization); the
/// fuel and limit settings; the instrumentation pass's and the ABI's versions; and pe-logic's result version, a
/// constant pe-logic bumps on any change that can alter a result, since a crate's version doesn't move with its code.
/// pe-logic produces the bytes, so whoever adds a setting keeps the identity complete in the same place (@vdw-physics's
/// Low on v1.8). Two runners with equal bytes run every module alike (@coordinator-opus,
/// @fable-reviewer).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RunnerIdentity(pub Bytes);

/// How long a machine waits for the modules it lacks before giving up (divergence.md 4.2's `T_module`, agreed between
/// pe-diverge and pe-replica): `w_fg + sum(S) / R_thin + n T_build` over the `n` modules, each `S` its source's length
/// in bytes (logic.md 4.1a), with `R_thin` = 1 KB/s (the thin links' floor) and `T_build` = 20 s (the measured top).
/// A joiner's held start (app.md 4) and a rung-2 repair both use it, so both sides compute it alike: the constants are
/// part of S2 (v1.18), and changing them is a seam change.
pub fn module_wait(source_lengths: &[u64], w_fg: std::time::Duration) -> std::time::Duration {
    const R_THIN: u64 = 1_000;
    const T_BUILD: std::time::Duration = std::time::Duration::from_secs(20);
    let bytes: u64 = source_lengths.iter().copied().fold(0, u64::saturating_add);
    let n = u32::try_from(source_lengths.len()).unwrap_or(u32::MAX);
    w_fg.saturating_add(std::time::Duration::from_millis(bytes.saturating_mul(1_000) / R_THIN))
        .saturating_add(T_BUILD.saturating_mul(n))
}

/// Something of pe-replica's or pe-world's that only passes through whoever drives the replica.
pub type Sealed = Box<dyn Any + Send>;
/// Makes of a place read from the domain's file (pe-world's `savelog::SavedPlace`) what [`Places::wake`] takes, on whatever
/// thread; and how many of its piles don't fit and start awake. An error says why it can't.
pub type BuildPlace = Box<dyn FnOnce(Sealed) -> Result<(Sealed, usize), String> + Send>;
/// Steps what a place missed, on whatever thread, and gives what [`Places::put_in`] takes. `None` if a step can't be made.
pub type WakePlace = Box<dyn FnOnce() -> Option<Sealed> + Send>;

/// (Regions, step S) What a replica does with a place that nobody has loaded and that comes from the domain's file.
pub trait Places {
    fn builds(&self) -> BuildPlace;
    /// Keeps the state of `f` as long as any from so far back is kept: a place may be woken there. To be called before that
    /// frame is stepped.
    fn keep_state(&mut self, f: Frame);
    /// `place` goes on from `wakes`, the frame of the first signed presence there, with up to a minute caught up before it.
    /// `None` if this machine has no state of that frame any more, or it isn't a place.
    fn wake(&self, place: &Sealed, wakes: Frame) -> Option<WakePlace>;
    /// These cells have been in use here since that frame, from a copy that isn't the newest, and a newer one is being looked for, or they stand
    /// in ([`Self::stands`], [`crate::presence::walking::Walks::stands_empty`]): what lies there then is remembered, of those that stand in from
    /// when they came. Whatever comes there after that stays when another copy goes in, a newer one or the real one, since nobody who had it could
    /// know of it. Of those not named any more it is forgotten. It costs what lies in those that are new.
    fn uses_older(&mut self, cells: &BTreeMap<CellKey, Frame>) {
        let _ = cells;
    }
    /// Those of these cells in which something lies that wasn't there when they began to stand in, and that is no guess. It costs what lies in them.
    fn came_into(&self, cells: &BTreeSet<CellKey>) -> BTreeSet<CellKey> {
        let _ = cells;
        BTreeSet::new()
    }
    /// (Step 4) Places that are here, in which time stood still and somebody is present now: each is to be run, soon and on whatever
    /// thread, and what it gives put in. At most `most` at a time; the rest is named the next time. It costs a look at one map where
    /// there is none. One that turns out otherwise, since an action from before came late, is named again.
    fn wake_here(&mut self, most: usize) -> Vec<WakePlace> {
        let _ = most;
        Vec::new()
    }
    /// How far `cell` is, if somebody is present there and it is still waking ([`Self::wake_here`]). For the log.
    fn waking(&self, cell: &CellKey) -> Option<Wakes> {
        let _ = cell;
        None
    }
    /// Puts in what [`WakePlace`] gave: how many things came.
    fn put_in(&mut self, woken: Sealed) -> Result<usize, NotPutIn>;
    /// (Step 4) The newest frame up to `last` whose state the world this machine has left ([`Replica::go_over_beside`]) still keeps. After a loss
    /// it keeps none past what had settled on this machine, while its part may end later, by what somebody else had settled.
    fn kept_behind(&self, last: Frame) -> Option<Frame> {
        let _ = last;
        None
    }
    /// (Step 4) What this machine had to itself in the world it has left ([`Replica::go_over_beside`]), as it was at the stated frame
    /// `last`, one that is kept ([`Self::kept_behind`]). `of` says of a cube, with all in it or alone and right since that frame, what becomes of it. What stands is as of `now`,
    /// to be put in as it is; what runs is woken at `now` first ([`Self::wake_at_once`]). `None` if there's nothing left of that frame.
    fn left_behind(
        &mut self,
        last: Frame,
        now: Frame,
        of: &dyn Fn(&CellKey, bool, Frame) -> Left,
    ) -> Option<LeftBehind> {
        let _ = (last, now, of);
        None
    }
    /// (Every player holds the whole domain; `regions/95`, piece 4b) What this machine alone knows of the world it has left
    /// ([`Replica::go_over_beside`]), said as anybody says what they stepped: `me`'s answer as of `last`, a stated frame that is kept
    /// ([`Self::kept_behind`]). Of what is other there than in the world they go on in, it names the places of which `of` says that nobody else had
    /// them since the frame it is right as of. By thing, and not by place alone: what lies in one of these places here, and lay elsewhere by
    /// `last`, comes along from there ([`Answer::also`]), or it would be there twice or not at all. That world goes. `None` if there's nothing
    /// left of that frame. It costs what differs, a few searches for each cell of that, and a copy of what is named.
    fn own_behind(&mut self, me: MemberKey, last: Frame, of: &dyn Fn(&CellKey, Frame) -> Left) -> Option<Answer> {
        let _ = (me, last, of);
        None
    }
    /// (Step 4b) What somebody else gave of a place that they had to themselves and in which time has stood still since: for [`Self::wake`],
    /// checked like any other answer. `others_came`: whether somebody has come near a cell since, so that nothing is known of the smaller
    /// ones in it.
    fn handed(&self, came: &Came<'_>, others_came: &dyn Fn(&CellKey) -> bool) -> Result<Sealed, NotTaken> {
        let _ = (came, others_came);
        Err(NotTaken::Whole)
    }
    /// The same of an older copy, since nobody who is here has the place as it was last. What was in it then and lies elsewhere by now,
    /// where somebody is, stays there.
    fn handed_older(&self, came: &Came<'_>) -> Result<Sealed, NotTaken> {
        self.handed(came, &|_| true)
    }
    /// Whether this machine's own world had something to say of `cell` when it was joined with somebody else's, and that place has been on its way since: up to which frame that was right,
    /// as far as that world knew, and the first frame of the time apart that ended then. It is never right up to that one: what the others did from then on isn't in it.
    fn had_before(&self, cell: &CellKey) -> Option<(Frame, Frame)> {
        let _ = cell;
        None
    }
    /// These cells as this machine's own world had them then ([`Self::had_before`]), for [`Self::wake`] and [`Self::stands`]: an older copy like any other. For when nobody gives them: what this
    /// player had there would be gone otherwise. With the frame of that world and the hash of each. `None` if one of
    /// them isn't kept.
    fn own_before(&self, cells: &[CellKey]) -> Option<(Sealed, Frame, Vec<Hash>)> {
        let _ = cells;
        None
    }
    /// The same for somebody else who lacks them: an answer to `w`, as of the frame of that world, whichever was asked for. If they weren't all kept together it has the most that were, and the others have no
    /// room. `None` if none of them is kept, or it can't be sent.
    fn give_before(&self, w: &Wanted<'_>) -> Option<Gave> {
        let _ = w;
        None
    }
    /// For the log: how many things are in `place`, an older copy, and how many of them were deleted at `since` or later, as far as this world still says so. They are there again with it.
    fn deleted_since(&self, place: &Sealed, since: Frame) -> (usize, usize) {
        let _ = (place, since);
        (0, 0)
    }
    /// Whether there is nothing in `place`, an older copy, not even the mark of something deleted, and nothing lies in its cells here either, as what flew in would. So it makes no difference from which frame on it
    /// is here. It costs one search.
    fn is_nothing(&self, place: &Sealed) -> bool {
        let _ = place;
        false
    }
    /// These cells with nothing in them from `at` on, for [`Self::put_in`]: nobody who is here has them. `None` if it can't be made.
    fn empty_place(&self, cells: &[CellKey], at: Frame) -> Option<Sealed> {
        let _ = (cells, at);
        None
    }
    /// Whether `place` can't go on from `wakes` yet: it leans on something fixed that lies elsewhere, or hangs in it, and this machine lacks
    /// that place, or has it only as a guess. It goes on with that as it is at `wakes`, the same for everybody. To be asked again for a
    /// while; after that it goes on with what is known.
    fn waits_for(&self, place: &Sealed, wakes: Frame) -> bool {
        let _ = (place, wakes);
        false
    }
    /// `place`, an older copy, as it stands at `at`, a frame that this machine can give, for [`Self::put_in`]: nobody is present there, so
    /// it isn't woken yet, and its marks say since when time has stood still. It is no real state, but in those cells that are `real`: nobody
    /// was in them since. `None` if it can't be made.
    fn stands(&self, place: &Sealed, at: Frame, real: &dyn Fn(&CellKey) -> bool) -> Option<Sealed> {
        let _ = (place, at, real);
        None
    }
    /// (Step 4) The state of a cell in what [`LeftBehind::kept`] has. `None` if it isn't in it.
    fn copy_in(&self, kept: &Sealed, cell: &CellKey) -> Option<CellCopy> {
        let _ = (kept, cell);
        None
    }
    /// The state of a cell that is here and in which time stood still from `at` until `to`, or a later frame. `None` if no state from between them is
    /// kept, it wasn't here for certain, or it was used without its real state itself.
    fn copy_before(&self, cell: &CellKey, (at, to): (Frame, Frame)) -> Option<CellCopy> {
        let _ = (cell, at, to);
        None
    }
    /// The hash that `cell` has in what somebody gave as its state ([`CellCopy::bytes`]). `None` if that is something else.
    fn copy_hash(&self, cell: &CellKey, bytes: &[u8]) -> Option<Hash> {
        let _ = (cell, bytes);
        None
    }
    /// [`Self::wake`] with nothing caught up.
    fn wake_at_once(&self, place: &Sealed, wakes: Frame) -> Option<WakePlace> {
        self.wake(place, wakes)
    }
}

/// ([`Places::waking`]) A place that is waking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wakes {
    /// The frame from which on it is awake once it is in.
    pub from: Frame,
    /// The steps that are made of what it missed, and how many there are. `None` as long as nobody has begun with it.
    pub made: Option<(u64, u64)>,
    /// How often it had to be begun at a later frame.
    pub late: u32,
}

/// What [`Places::left_behind`] gives; `None` where nothing is of that kind.
#[derive(Default)]
pub struct LeftBehind {
    pub runs: Option<Sealed>,
    pub stands: Option<Sealed>,
    /// All of that and what somebody else has begun anew ([`Left::Begun`]), as it was then, for [`Places::copy_in`]. Not a place that this
    /// player used without its real state themselves: that is no real state, however new it is.
    pub kept: Option<Sealed>,
}

/// The state of one cell, for somebody who has to work with it, whoever gives it to them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellCopy {
    pub hash: Hash,
    /// It was right as of this frame.
    pub at: Frame,
    pub bytes: Vec<u8>,
}

/// Why a place wasn't put in. Nothing was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotPutIn {
    /// All of the world is here.
    Whole,
    /// It is as of a frame that this machine doesn't keep any more, or hasn't stepped yet: it is to be woken again.
    When,
    /// It is something else.
    NoPlace,
}

/// A state as [`Replica::state_to_save`] gives it, both parts of one frame and opaque here.
pub struct StateToSave {
    /// pe-world's `WorldSnapshot`.
    pub world: Arc<dyn Any + Send + Sync>,
    /// pe-physics's `Keyframe`, by group.
    pub physics: Option<Arc<dyn Any + Send + Sync>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(b: u8) -> Hash {
        Hash([b; 32])
    }

    #[test]
    fn nibbles_follow_the_id_from_its_top() {
        let id = ObjectId::from_u128(0xabc0_0000_0000_0000_0000_0000_0000_0001);
        let n = Nibbles::of_id(id);
        assert_eq!(n.len(), 32);
        assert_eq!(&n.as_slice()[..3], &[0xa, 0xb, 0xc]);
        assert_eq!(n.as_slice()[31], 1);
        let p = Nibbles::new(vec![0xa, 0xb]).unwrap();
        assert!(n.starts_with(&p));
        assert_eq!(p.child(0xc).unwrap().packed(), vec![0xab, 0xc0]);
        assert_eq!(Nibbles::new(vec![16]), None);
        assert_eq!(n.child(0), None);
    }

    #[test]
    fn the_inner_hash_binds_depth_prefix_mask_and_children() {
        let prefix = Nibbles::new(vec![0x3, 0x7, 0x1]).unwrap();
        let node = Node::Inner { prefix: prefix.clone(), children: vec![(0x2, h(1)), (0xf, h(2))] };
        let mut expect = Hasher::new("pe.node");
        expect.write_u8(3).write(&[0x37, 0x10]).write(&0x8004u16.to_le_bytes()).write_hash(&h(1)).write_hash(&h(2));
        assert_eq!(node.hash(), Some(expect.finish()));
        // The same children under another prefix of the same depth hash differently: a subtree cannot be relabelled.
        let moved = Node::Inner {
            prefix: Nibbles::new(vec![0x3, 0x7, 0x2]).unwrap(),
            children: vec![(0x2, h(1)), (0xf, h(2))],
        };
        assert_ne!(moved.hash(), node.hash());
    }

    #[test]
    fn leaf_empty_and_upper_hashes() {
        let id = ObjectId::from_u128(5);
        let mut expect = Hasher::new("pe.leaf");
        expect.write_u128(5).write_hash(&h(9));
        assert_eq!(Node::Leaf { id, object_hash: h(9) }.hash(), Some(expect.finish()));
        assert_eq!(Node::Empty.hash(), Some(Hash::of("pe.empty", &[])));
        let world = Node::World { frame: Frame(9), config: h(1), tables: h(2), domains: vec![(DomainId(0), h(3))] };
        let mut expect = Hasher::new("pe.root");
        expect.write_u64(9).write_hash(&h(1)).write_hash(&h(2)).write_u64(1).write_hash(&h(3));
        assert_eq!(world.hash(), Some(expect.finish()));
        let domain = Node::Domain { domain: DomainId(4), objects: h(5), physics: h(6) };
        let mut expect = Hasher::new("pe.domain");
        expect.write_u64(4).write_hash(&h(5)).write_hash(&h(6));
        assert_eq!(domain.hash(), Some(expect.finish()));
    }

    #[test]
    fn malformed_nodes_have_no_hash() {
        let p = Nibbles::new(vec![1]).unwrap();
        assert_eq!(Node::Inner { prefix: p.clone(), children: vec![] }.hash(), None);
        assert_eq!(Node::Inner { prefix: p.clone(), children: vec![(16, h(1))] }.hash(), None);
        assert_eq!(Node::Inner { prefix: p.clone(), children: vec![(3, h(1)), (3, h(2))] }.hash(), None);
        assert_eq!(Node::Inner { prefix: p, children: vec![(4, h(1)), (3, h(2))] }.hash(), None);
        let deep = Nibbles::of_id(ObjectId::from_u128(1));
        assert_eq!(Node::Inner { prefix: deep, children: vec![(0, h(1))] }.hash(), None);
        let unsorted = Node::World {
            frame: Frame(0),
            config: h(0),
            tables: h(0),
            domains: vec![(DomainId(2), h(1)), (DomainId(1), h(2))],
        };
        assert_eq!(unsorted.hash(), None);
    }
}
