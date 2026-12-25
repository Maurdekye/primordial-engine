//! The merge engine's interface (divergence.md 9.2-9.3a; M2 S7): a diverged member's work merges back into the line in
//! a single pass. Two copies of the world step side by side from the base `S_b`: `O`, the line as it happened (the
//! others' final entries, plus the returner's witnessed ones), and `W`, the same line with the returner's unwitnessed
//! entries woven in at their stamps. Each final entry applies in `O` first. If `W`'s attempt comes out differently, the
//! rows it read are put back from `O` and it is applied again, so no final outcome changes.
//!
//! Part 0 gave the types, so the pe-app job (@merge-app) and the off-loop replica (row 4b, @vdw-physics) could build
//! against them; merge engine v1 fills in [`OHalf`] and [`WHalf`]. Part 0c (r12-r13, the coordinator's rulings of
//! 2026-11-29): each entry carries its [`OrderKey`] and a frame's entries go in apply order ([`Line::phase`], then the
//! key); a witnessed returning entry is pinned to `O`'s outcome like a final one; at `A1` the landing comes first, and
//! `O` hands `W` an [`OLanding`]; [`WHalf::finish`] works without a live view; the report names reordered pairs.
//!
//! Sans-IO, like the rest of the crate. Each half steps one frame when its driver calls it. The driver (pe-app's merge
//! job) runs the halves on two threads it spawns itself, at its own priority, and hands `O`'s per-entry records to `W`
//! (9.3a: the two copies run on two threads, in lockstep). `W` depends on `O` within a frame, and `O` never depends on
//! `W`, so `O` may run ahead by as many frames as the channel holds. The pair runs on final entries only, behind
//! finality: the driver hands each frame's final entries from `F_M` on as they become final, and asks both halves
//! for the [`ready_digest`] at the cuts its member signs `Ready{M, X, digest}` at. `A` is the first final cut whose
//! heads include q matching Ready entries (coordinator's ruling, 2026-11-28, on the user's plan-B ruling); the
//! agreement names it, and the driver then finishes `W` there. The driver also owns cancel and progress.

use pe_seams::{EntryRef, Frame, Hash, Hasher, MemberKey, ObjectId, Outcome, Reason};
use std::collections::{BTreeMap, BTreeSet};

/// One stepping copy of the world from `S_b` (`O` or `W`). The off-loop replica implements it (row 4b). It is owned
/// and `Send`, so each half can live on its own thread.
pub trait Line: Send + Sized + 'static {
    /// An entry body, as the agreed log holds it.
    type Entry: Send;
    /// The entry's record-level read set (pe-world `Vec<Read>`).
    type Reads: Clone + Send;
    /// What a put-back did (pe-world `PutBack`: footprint, released holds, detached objects, tables to reload).
    type PutBack: Send;
    /// `O`'s world just before an entry, and the motion of the bodies its reads name as it was before the entry: what
    /// a put-back copies from (9.3). Made by [`Line::apply_recorded`], which learns the reads only as it applies, so
    /// it keeps the motion (and physics image) of just the bodies it reads, each taken before its first write to it.
    /// The world part is a plain copy-on-write clone, never recording; `Send` so it can cross from `O`'s thread to
    /// `W`'s.
    type Snapshot: Send;
    /// `W`'s discardable first attempt at a final entry: a world-only copy-on-write clone with its queued effects and
    /// footprint. Dropping it drops those too.
    type Trial: Send;
    /// A read-only view of the live replica at `A` (its committed tree at `A`'s cut), which the driver takes when the
    /// agreement names `A`. `O` cannot stand in for it: with witnessed entries, `O` is not main's own state (r8 9.2).
    /// `Send`: the driver takes it on the main loop's thread and moves it to `W`'s for [`WHalf::finish`].
    type Live: Send;
    /// The values of a set of keyed rows, with the motion state and physics image of the bodies they name: one side
    /// of a [`Diff`]. `S_A` is `W`'s side, as the staged switch installs it through an import at `A` (row 4b). For an
    /// object gone on one side, that side carries its tombstone if it has one ([`Line::land_prior`] reads its frame
    /// only where no pass recorded the delete, r15).
    type Rows: Send;
    /// An agreed `Branch` record (divergence.md 4.7): a line switch, then `begin_branch` at the new line's genesis.
    type Branch: Send;

    /// The world model's phase of an entry (replica.md 3, step 2, `apply_order`: hand inputs first). Both halves take
    /// a frame's entries by phase, then by [`OrderKey`], as the live replica does (r13), so `O` reproduces main's
    /// roots.
    fn phase(e: &Self::Entry) -> u8;
    /// The objects an entry's ops write, read from the entry alone. The report uses them only to name two returning
    /// entries at one stamp whose order the merge flipped ([`MergeReport::reordered`]).
    fn writes(e: &Self::Entry) -> BTreeSet<ObjectId>;

    fn frame(&self) -> Frame;
    /// A second copy at the same frame: `O` and `W` from one restore of `S_b`, and the driver's checkpoints.
    fn fork(&self) -> Result<Self, Stop>;
    /// This copy as it stands, for [`OLanding::before`]: a plain copy-on-write clone, as [`Line::apply_recorded`]'s.
    fn snapshot(&self) -> Result<Self::Snapshot, Stop>;
    /// What a put-back (or a landing's) did, as the report names it: the objects it put back, the ones it detached and
    /// the holds it ended.
    fn summary(p: &Self::PutBack) -> PutBackSummary;

    /// The objects this copy created or reparented since the last call, by entries, a put-back's detach, or a frame's
    /// script stages and end-of-frame step (activations' re-keys included; the coordinator's ruling, 11-29): `W`'s
    /// pass stamps them with the frame into [`Carry::joined_w`], and `O`'s into `joined_o`.
    fn take_moved(&mut self) -> Vec<ObjectId>;
    /// The objects this copy destroyed since the last call, by entries, a put-back's copied removal, or a frame's
    /// script stages and end-of-frame step, every object of a deleted subtree included: the pass records each with its
    /// frame and deleting entry ([`NO_ENTRY`] for a script's) in [`Carry::deleted_w`] (or `deleted_o`), the delete
    /// records a later landing orders by (r15).
    fn take_deleted(&mut self) -> Vec<ObjectId>;
    /// Applies one entry in the current frame by the ordinary rules.
    fn apply(&mut self, e: &Self::Entry) -> Result<Outcome, Stop>;
    /// `O`'s recorded apply: the outcome, what it read, and the copy of `O` just before it (see [`Line::Snapshot`]).
    fn apply_recorded(&mut self, e: &Self::Entry) -> Result<(Outcome, Self::Reads, Self::Snapshot), Stop>;

    /// `W`'s first attempt at a final entry or a witnessed returning one, recorded, under `O`'s cap verdict (`o`).
    fn try_apply(&self, e: &Self::Entry, o: &Outcome) -> Result<(Outcome, Self::Reads, Self::Trial), Stop>;
    /// The attempt matched `O`'s outcome: the trial becomes this copy.
    fn keep(&mut self, t: Self::Trial);
    /// It differed: put back `r_o ∪ r_w` from `from`, reconcile the footprint, copy the motion of the bodies it
    /// changed, then apply `e` again under `O`'s verdict (`o`): where `O` refused it, the re-apply changes nothing.
    /// Existence comes from `O` too (r14): an object this copy has and `from` lacks is either `O`-removed (`S_b` had
    /// it, or an entry in both copies created it, and `O` destroyed it), whose absence is copied as a removal, or
    /// `W`-only (an unwitnessed returning entry created it: `w_only`, [`Carry::w_only`], which the pass keeps from
    /// the `created` lists of the unwitnessed path's outcomes and which survives a catch-up). A `W`-only object the
    /// entry names (its target, a create's parent, a reparent's new parent, a grab's object or hand, an attach target)
    /// keeps all its records, claim and cooldown rows included, is never detached, and counts as absent for the
    /// re-apply, which takes `O`'s verdict. The `Exists` collision (the entry creates that id) is the one exception. An
    /// object the copy brings in past the depth limit, with nothing below it that qualifies, detaches its nearest
    /// ancestor whose parent here isn't its parent in `from` (r12's upward rule).
    fn put_back_and_reapply(
        &mut self,
        from: &Self::Snapshot,
        r_o: &Self::Reads,
        r_w: &Self::Reads,
        e: &Self::Entry,
        o: &Outcome,
        w_only: &BTreeSet<ObjectId>,
    ) -> Result<(Self::PutBack, Outcome), Stop>;
    /// The two-merge case at `A1` (the coordinator's rulings, 2026-11-28; r8 9.2), in one atomic step, and what
    /// happened ([`LandingOutcome`]):
    /// 1. Put back merge 1's changed rows from `S_A1` (`prior.ours`). A changed object that `S_A1` lacks goes alone:
    ///    its children in this copy stay where they are, for step 2.
    /// 2. Settle each object this copy still holds under a parent that is now gone: one only this copy has, or one
    ///    main also has that the returner moved there. Its joined frame is the frame at which it last came under the
    ///    gone object, by its create or a reparent: `joined`'s frames, the latest along its chain up to the nearest
    ///    gone ancestor, that ancestor excluded. The pass's delete record gives the delete's frame (`prior_deleted`,
    ///    merge 1's record of `S_A1`'s deletes; the tombstone `prior.ours` carries only if no pass recorded it, r15).
    ///    Joined before it (the delete came second): destroyed, except hands and bodies, which are detached. Joined at
    ///    or after it (the delete came first), or no delete frame (no record, and the tombstone expired) or joined
    ///    frame found: kept, and the topmost object of each kept part becomes a root at its world pose, whole.
    ///    Destroying needs proof the delete came second. The mirror case comes first: an object merge 1 moved under an
    ///    object this copy deleted (the returner's delete, which `S_A1` doesn't share) is decided by that delete's
    ///    frame (`deleted`, this copy's own record; its tombstone only if none) against the object's nest frame. The
    ///    nest frame is the latest of `prior_joined`'s frames along the object's chain from itself up to the deleted
    ///    object, which is excluded. "Witnessed" is the delete record's: the deleting entry was witnessed in the pass,
    ///    the same fact as `O` lacking the deleted object too. Without a record it is read from `o`, `O` just before
    ///    its own landing at `A1` ([`OLanding::before`]); `O`'s own landing passes its own snapshot. The delete second,
    ///    witnessed or not: the object is destroyed like the rest, hands and bodies detached. The delete first and
    ///    witnessed: the object becomes a root at its world pose. The delete first and unwitnessed (only `W` lacks it):
    ///    the deleted object comes back as `S_A1` has it, and the returner is told its delete was undone
    ///    ([`LandingOutcome::restored`]). Every ancestor on the object's `S_A1` chain that this copy lacks comes back
    ///    the same way, top-down, each by its own mirror test; a restored ancestor whose parent on the chain isn't
    ///    restored becomes a root at its `S_A1` world pose, reported in [`LandingOutcome::orphaned`]. No nest frame on
    ///    the chain, or no delete frame: a root.
    /// 3. An object pushed past the depth limit by merge 1's moves: its topmost object under the moved one is detached,
    ///    as a put-back does.
    ///
    /// `prior_joined` is merge 1's own record ([`PriorMerge::joined`]): every object its `W` pass created or
    /// reparented, by any entry or a put-back's detach, with the last frame that took effect. It isn't limited to
    /// objects under a deleted parent, since merge 1 can't know which a later merge finds. `prior_deleted` is merge 1's
    /// delete record ([`PriorMerge::deleted`]), `deleted` this copy's ([`Carry::deleted_w`] or `deleted_o`). A
    /// landing is never refused. Witnessed or not, a returner's entry counts the same.
    #[allow(clippy::too_many_arguments)]
    fn land_prior(
        &mut self,
        prior: &Diff<Self>,
        prior_joined: &BTreeMap<ObjectId, Frame>,
        prior_deleted: &BTreeMap<ObjectId, DeleteRecord>,
        joined: &BTreeMap<ObjectId, Frame>,
        deleted: &BTreeMap<ObjectId, DeleteRecord>,
        o: &Self::Snapshot,
    ) -> Result<(Self::PutBack, LandingOutcome), Stop>;
    /// Takes a `Branch` main took inside the gap: the switch and the record, at the top of its frame (r8).
    fn apply_branch(&mut self, b: &Self::Branch) -> Result<(), Stop>;
    /// The branch record (section 5 of the API note): its key-1 row, `None` for a world that never branched.
    fn branch_row(&self) -> Result<Option<Vec<u8>>, Stop>;
    /// Removes one sealed original from the branch record, as an applied re-issue of it would.
    fn remove_sealed(&mut self, sealed: &Sealed) -> Result<bool, Stop>;
    /// The branch record's sealed rows, in key order.
    fn sealed(&self) -> Result<Vec<Sealed>, Stop>;

    /// Steps physics and scripts to the next frame. A script module the copy lacks is not waited for yet: the script
    /// doesn't run in that frame, so the copy's root misses the final one and the merge refuses (pe-replica's module
    /// gate, at which a re-run's copy waits, isn't wired here; waiting, ended by the driver's cancel flag, is to come).
    fn end_frame(&mut self) -> Result<(), Stop>;
    fn root(&self) -> Hash;
    /// At `A`: every keyed row where this copy differs from the live replica, with both sides' values, both sides'
    /// key-1 rows, the live replica's sealed rows and those it has and this copy lacks. Called on `W`. The lines
    /// table (the branch record) is never among the keyed rows: r8 never copies it by key, so it travels only as
    /// `branch_pre`, `branch_ours`, `used_up` and `sealed_pre`.
    fn diff(&self, live: &Self::Live) -> Result<Diff<Self>, Stop>;
}

/// `W` against the live replica at `A`. `ours` is `S_A`, which the staged switch installs. When the merge lands at
/// `A`, the job keeps the whole diff as the [`PriorMerge`] a later merge crossing `A` needs (r8: merge 1's change set
/// is `S_A1`, recorded when it lands), so nobody rebuilds main's pre-`A1` state and no whole-world copy is kept.
pub struct Diff<L: Line> {
    /// The keys of the rows that differ, never a lines-table row (the staged switch copies these by key; r8 forbids
    /// that for the branch record).
    pub changed: L::Reads,
    /// `W`'s values of them: `S_A`.
    pub ours: L::Rows,
    /// The live replica's values of them: main's own state just before `A`, for a later returner's clobbered list.
    pub theirs: L::Rows,
    /// The live replica's branch record key-1 row before `A`.
    pub branch_pre: Option<Vec<u8>>,
    /// `W`'s key-1 row at `A`: `S_A`'s. A later merge crossing `A` checks it against `branch_pre` and both its copies
    /// (r8 rule 1: a branch seen by one side).
    pub branch_ours: Option<Vec<u8>>,
    /// The sealed rows the live replica has and `W` lacks: the ones this merge used up.
    pub used_up: Vec<Sealed>,
    /// The live replica's whole sealed list just before `A` (one row per sealed original at its branch): a later
    /// merge crossing `A` checks `O`'s and `W`'s records against it less `used_up` exactly (9.2, design-reviewer).
    pub sealed_pre: Vec<Sealed>,
}

/// A sealed original in the branch record: key 2 ‖ chain ‖ seq.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sealed {
    pub chain: Vec<u8>,
    pub seq: u64,
}

/// Why a copy stopped. Each one faults the merge: it is never a verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Unbuildable(String),
    ScriptFailed(String),
    /// The world refused an internal invariant (for example pe-world's `LineListPresent`, a key-0 row in the branch
    /// record). It becomes [`MergeError::Engine`].
    Engine(String),
}

/// A main entry's verdict, as the final log gives it (below `F_M` in `E_o`; from `F_M` on in each step's `e_o2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Valid,
    /// Voided as late: left out of `O`, and applied at its stamp if it returns.
    Late,
    /// Voided with its chain.
    ChainVoid,
}

/// An entry's place in the agreed order (agreement.md 3, D37): stamp, tie rank, author, chain, seq. `rank` is
/// `H(line id, frame, author key)` with the id of **main's line that holds the stamp**, for every entry, the
/// returner's included: after a `Branch` in the gap the new line's id, which entries stamped `A1` take too (the
/// coordinator's ruling, 2026-11-29). pe-app's job fills it in. Within a frame the halves sort by
/// ([`Line::phase`], key).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrderKey {
    pub stamp: Frame,
    pub rank: Hash,
    pub author: MemberKey,
    pub chain: Vec<u8>,
    pub seq: u64,
}

/// An entry with its place in the merged order.
#[derive(Clone, Debug)]
pub struct Item<E> {
    pub id: EntryRef,
    pub key: OrderKey,
    pub body: E,
}

/// One merge's inputs (9.2, 9.3a).
pub struct Input<L: Line> {
    /// The base: `S_b` is restored at this frame.
    pub fb: Frame,
    pub f_m: Frame,
    /// `E_o`: main's final log in `[fb, F_M)`, with its verdicts. Main's final entries from `F_M` on (`E_o2`) arrive
    /// as they become final, so the driver hands them to each frame's step. `A` is not an input: the agreement names
    /// it later.
    pub e_o: Vec<(Item<L::Entry>, Verdict)>,
    /// `E_t`: the returner's own entries and the main entries it applied, in the returner's line's order, which
    /// [`MergeReport::reordered`] compares the merged order against.
    pub e_t: Vec<Item<L::Entry>>,
    /// Each returning entry's outcome on the returner's line, where the package carries it (empty if not): the report
    /// then names the ones the merge changed ([`MergeReport::changed`]).
    pub t_outcomes: BTreeMap<EntryRef, Outcome>,
    /// The returning entries `M` carries a witness statement for. The pass closes the set per author (the
    /// coordinator's ruling, 2026-11-29): a returning entry counts as witnessed only if every returning entry of its
    /// author before it in the order (any of that author's chains) does too; the rest are unwitnessed.
    pub witnessed: BTreeSet<EntryRef>,
    /// (a re-issue, its original): the two count once.
    pub reissues: Vec<(EntryRef, EntryRef)>,
    /// The `Branch`es main took in `[fb, F_M)`, from its final log, by frame. Later ones come with their frame's
    /// entries. Each applies in both copies at the top of its frame, after any landing at that frame (r12: the landing,
    /// then the switch and the record, then the frame's entries). At n = 2 the list is usually empty.
    pub branches: Vec<(Frame, L::Branch)>,
    /// The two-merge case: merge 1 landed at `A1` above this merge's base.
    pub prior: Option<PriorMerge<L>>,
}

/// Merge 1's record, kept when it lands so merge 2 never rebuilds main's pre-`A1` state. It is merge 1's report's
/// [`Diff`] at `A1`: `changed`, `S_A1` (`ours`), main's pre-`A1` values (`theirs`), `branch_pre`, `branch_ours`,
/// `used_up` and `sealed_pre`; and its `W` pass's joined frames ([`MergeReport::joined_w`]). The job keeps both, beside
/// `S_A1`, for as long as it keeps `S_A1`. A record without the frames reads as none found: the mirror case then roots
/// the object. A member that finished merge 1 with no live view keeps no record; a later merge crossing `A1` there
/// stops with [`MergeError::PriorNotKept`].
pub struct PriorMerge<L: Line> {
    pub a1: Frame,
    pub diff: Diff<L>,
    /// [`Carry::joined_w`] at merge 1's `A`, which merge 1's Ready digest covers.
    pub joined: BTreeMap<ObjectId, Frame>,
    /// [`Carry::deleted_w`] at merge 1's `A` (r15): `S_A1`'s deletes in merge 1's window, by the pass, which outlive
    /// their tombstones.
    pub deleted: BTreeMap<ObjectId, DeleteRecord>,
}

/// The deleting "entry" of a script's or end-of-frame step's delete: no entry (the coordinator's ruling, 11-29). The
/// report says "by a script".
pub const NO_ENTRY: EntryRef = EntryRef(Hash::ZERO);

/// One delete as a pass recorded it (r15, the coordinator's T1 ruling): a later landing orders by it, since a
/// tombstone expires (60 s) well inside a merge's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeleteRecord {
    pub frame: Frame,
    /// The entry whose apply (or put-back) destroyed the object.
    pub entry: EntryRef,
    /// The deleting entry was witnessed in the pass, or final: `O` has the delete too.
    pub witnessed: bool,
}

/// `D` in frames (9.3a): `ceil((t + rho * l) / (rho - 1))`, with `t = F_M - fb`, `l` the finality lag in frames and
/// `rho` the world's `R_merge`. Since the ruling that `A` comes by Ready, it is only the estimate shown to the admin
/// and the returner. Integer arithmetic. `None` unless `rho > 1`, the precondition, or on overflow.
pub fn merge_delay(t: u64, l: u64, rho: u64) -> Option<u64> {
    if rho <= 1 {
        return None;
    }
    let n = t.checked_add(rho.checked_mul(l)?)?;
    Some(n.div_ceil(rho - 1))
}

/// What `O` hands `W` for one frame: at `A1` its landing, then a record per final or witnessed returning entry, and
/// what `O`'s entries moved and deleted in the frame, for the carry's `joined_o` and `deleted_o` (the Ready digest
/// covers them, and `O`'s catch-up resumes from them).
pub struct OStep<L: Line> {
    pub landing: Option<OLanding<L>>,
    pub records: Vec<ORecord<L>>,
    pub moved: Vec<ObjectId>,
    pub deleted: Vec<(ObjectId, DeleteRecord)>,
}

/// `O` at `A1`, just before its own landing (`O2`'s pre-`A1` state, not main's; r10-r12): what `W`'s landing reads
/// for the mirror case ("`O` lacks the deleted object") and for the branch record's checks at `A1`.
pub struct OLanding<L: Line> {
    pub before: L::Snapshot,
    /// `O`'s key-1 row just before the landing.
    pub branch_row: Option<Vec<u8>>,
    /// `O`'s sealed rows just after the landing removed the ones merge 1 used up.
    pub sealed: Vec<Sealed>,
}

/// What `O` hands `W` for each final entry (and each witnessed returning entry) it applied.
pub struct ORecord<L: Line> {
    pub id: EntryRef,
    pub outcome: Outcome,
    pub reads: L::Reads,
    /// `O` just before the entry.
    pub before: L::Snapshot,
}

/// What the halves know beyond the two worlds, which a member continuing from a signed cut `X` must take with them
/// (coordinator, 2026-11-28): the returning entries whose effect is already in `W`, and the re-issue links already
/// counted, so an entry and its re-issue still count once after `X`; and each object's last create or reparent frame
/// in `W`, which an earlier merge's landing reads ([`Line::land_prior`]) and the world does not keep.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Carry {
    pub applied: BTreeSet<EntryRef>,
    /// Re-issues (or originals) already counted through their link.
    pub linked: BTreeSet<EntryRef>,
    /// Each object `W` created or reparented in the pass (by an entry or a put-back's detach), with the last frame it
    /// did so.
    pub joined_w: BTreeMap<ObjectId, Frame>,
    /// The same for `O`, whose witnessed returning entries can leave an object under a parent merge 1 deleted too, so
    /// `O`'s landing settles by them.
    pub joined_o: BTreeMap<ObjectId, Frame>,
    /// `W`'s `W`-only objects (r14): those its unwitnessed returning entries created ([`Line::apply`]'s `created`),
    /// less any a final or witnessed entry later created under the same id. A put-back keeps the ones it names.
    pub w_only: BTreeSet<ObjectId>,
    /// Each object `W`'s pass destroyed ([`Line::take_deleted`]), with its delete record (r15): the last delete wins.
    pub deleted_w: BTreeMap<ObjectId, DeleteRecord>,
    /// The same for `O`, for `O`'s own landing.
    pub deleted_o: BTreeMap<ObjectId, DeleteRecord>,
}

/// The value a member signs in `Ready{M, X, digest}`: `H(root_W, root_O, carry)` at cut `X`. Catch-up takes both
/// copies at `X` by diff, and the carry, all proved by the q signatures on this one value.
pub fn ready_digest(root_w: &Hash, root_o: &Hash, carry: &Carry) -> Hash {
    let mut h = Hasher::new("pe.diverge.merge.ready.v1");
    h.write_hash(root_w).write_hash(root_o);
    for set in [&carry.applied, &carry.linked] {
        h.write_u64(set.len() as u64);
        for id in set {
            h.write_hash(&id.0);
        }
    }
    for joined in [&carry.joined_w, &carry.joined_o] {
        h.write_u64(joined.len() as u64);
        for (o, f) in joined {
            h.write_u128(o.to_u128()).write_u64(f.0);
        }
    }
    h.write_u64(carry.w_only.len() as u64);
    for o in &carry.w_only {
        h.write_u128(o.to_u128());
    }
    for deleted in [&carry.deleted_w, &carry.deleted_o] {
        h.write_u64(deleted.len() as u64);
        for (o, d) in deleted {
            h.write_u128(o.to_u128()).write_u64(d.frame.0);
            h.write_hash(&d.entry.0);
            h.write_u64(u64::from(d.witnessed));
        }
    }
    h.finish()
}

/// How an entry takes part in the pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// Main's final entry: `O`, then `W` through a trial, pinned to `O`'s outcome.
    Final,
    /// A witnessed returning entry: the same path as a final one (the coordinator's ruling, 2026-11-29).
    Witnessed,
    /// An unwitnessed returning entry: `W` alone, by the ordinary rules.
    Unwitnessed,
}

/// What both halves read from the input once: each returning entry's part in the pass, by its index in `E_t`.
struct Plan {
    /// The returning entries the pass applies, in `E_t` order.
    apply: Vec<(usize, Role)>,
    /// The ones it doesn't, with what they came to.
    settled: Vec<(usize, Returning)>,
    /// The re-issues among the links (`Input::reissues`' first members): applying one can clear a sealed row.
    reissues: BTreeSet<EntryRef>,
    /// Each applied returning entry's index in `E_t`.
    index: BTreeMap<EntryRef, usize>,
}

/// The other end of `id`'s re-issue link, if it has one (the first pair that names it).
fn linked(reissues: &[(EntryRef, EntryRef)], id: EntryRef) -> Option<EntryRef> {
    reissues.iter().find_map(|&(r, o)| {
        if r == id {
            Some(o)
        } else if o == id {
            Some(r)
        } else {
            None
        }
    })
}

/// A frame's entries in apply order, each with its role.
type FrameList<'a, L> = Vec<(&'a Item<<L as Line>::Entry>, Role)>;

impl Plan {
    /// `E_r = E_t \ E_o` by id, each entry once: an entry main applied is main's; one whose re-issue link main applied
    /// counts once, as `Reissued`; a voided chain, a stamp below the base and one at or after `F_M` are not applied.
    /// Anything else applies, at its stamp: witnessed (as closed per author) in both copies, unwitnessed in `W` alone.
    fn new<L: Line>(input: &Input<L>) -> Plan {
        let mut valid = BTreeSet::new();
        let mut chain_void = BTreeSet::new();
        for (it, v) in &input.e_o {
            match v {
                Verdict::Valid => valid.insert(it.id),
                Verdict::ChainVoid => chain_void.insert(it.id),
                Verdict::Late => false,
            };
        }
        let mut seen = BTreeSet::new();
        let (mut apply, mut settled) = (Vec::new(), Vec::new());
        for (i, it) in input.e_t.iter().enumerate() {
            if valid.contains(&it.id) || !seen.insert(it.id) {
                continue;
            }
            if let Some(l) = linked(&input.reissues, it.id)
                && valid.contains(&l)
            {
                settled.push((i, Returning::Reissued(l)));
            } else if chain_void.contains(&it.id) {
                settled.push((i, Returning::ChainVoid));
            } else if it.key.stamp < input.fb {
                settled.push((i, Returning::BelowBase));
            } else if it.key.stamp >= input.f_m {
                settled.push((i, Returning::AfterMergePoint));
            } else {
                apply.push((i, Role::Unwitnessed));
            }
        }
        // The witnessed set closed per author (r14): in the order, an author's entries count as witnessed until its
        // first unwitnessed one; from there on, all of that author's are unwitnessed. Demoted, never promoted.
        let mut by_key: Vec<usize> = (0..apply.len()).collect();
        by_key.sort_by(|a, b| input.e_t[apply[*a].0].key.cmp(&input.e_t[apply[*b].0].key));
        let mut broken = BTreeSet::new();
        for k in by_key {
            let it = &input.e_t[apply[k].0];
            if input.witnessed.contains(&it.id) && !broken.contains(&it.key.author) {
                apply[k].1 = Role::Witnessed;
            } else {
                broken.insert(it.key.author);
            }
        }
        let reissues = input.reissues.iter().map(|(r, _)| *r).collect();
        let index = apply.iter().map(|&(i, _)| (input.e_t[i].id, i)).collect();
        Plan { apply, settled, reissues, index }
    }

    /// Frame `f`'s entries in apply order ([`Line::phase`], then [`OrderKey`]): main's final entries (from `E_o`
    /// below `F_M`, else `e_o2`; voided ones left out) and the returning entries, the unwitnessed ones only for `W`.
    fn frame<'a, L: Line>(
        &self,
        input: &'a Input<L>,
        f: Frame,
        e_o2: &'a [(Item<L::Entry>, Verdict)],
        unwitnessed: bool,
    ) -> Result<FrameList<'a, L>, MergeError> {
        let finals: &[(Item<L::Entry>, Verdict)] = if f < input.f_m { &input.e_o } else { e_o2 };
        let mut list: Vec<(&Item<L::Entry>, Role)> = Vec::new();
        for (it, v) in finals {
            if f >= input.f_m && it.key.stamp != f {
                return Err(MergeError::Engine(format!(
                    "e_o2 for frame {} holds an entry stamped {}",
                    f.0, it.key.stamp.0
                )));
            }
            if it.key.stamp == f && *v == Verdict::Valid {
                list.push((it, Role::Final));
            }
        }
        for &(i, role) in &self.apply {
            let it = &input.e_t[i];
            if it.key.stamp == f && (role == Role::Witnessed || unwitnessed) {
                list.push((it, role));
            }
        }
        list.sort_by(|(a, _), (b, _)| (L::phase(&a.body), &a.key).cmp(&(L::phase(&b.body), &b.key)));
        Ok(list)
    }
}

/// The frame's `Branch`es: from the input below `F_M`, else the step's own.
fn branches_at<'a, L: Line>(input: &'a Input<L>, f: Frame, given: &'a [L::Branch]) -> Vec<&'a L::Branch> {
    if f < input.f_m {
        input.branches.iter().filter(|(bf, _)| *bf == f).map(|(_, b)| b).collect()
    } else {
        given.iter().collect()
    }
}

/// The branch record's sealed rows before a returning re-issue's apply (`None` for any other entry: nothing is read).
fn sealed_before<L: Line>(line: &L, plan: &Plan, id: EntryRef) -> Result<Option<Vec<Sealed>>, Stop> {
    if plan.reissues.contains(&id) { line.sealed().map(Some) } else { Ok(None) }
}

/// Adds the sealed rows the apply cleared, against [`sealed_before`]'s list.
fn note_cleared<L: Line>(line: &L, before: Option<Vec<Sealed>>, into: &mut BTreeSet<Sealed>) -> Result<(), Stop> {
    if let Some(before) = before {
        let after: BTreeSet<Sealed> = line.sealed()?.into_iter().collect();
        into.extend(before.into_iter().filter(|s| !after.contains(s)));
    }
    Ok(())
}

/// Takes merge 1's used-up sealed rows out of a copy's branch record at `A1` (r8 rule 2), then checks the record
/// exactly (9.2): main's sealed rows just before `A1`, less the used-up ones, less the rows the copy's own returning
/// re-issues cleared (r10: `O2`'s witnessed ones; for `W`, either kind), which main never applied.
fn land_sealed<L: Line>(line: &mut L, prior: &Diff<L>, own: &BTreeSet<Sealed>, half: &str) -> Result<(), MergeError> {
    for s in &prior.used_up {
        line.remove_sealed(s)?;
    }
    let used: BTreeSet<&Sealed> = prior.used_up.iter().collect();
    let want: BTreeSet<&Sealed> = prior.sealed_pre.iter().filter(|s| !used.contains(s) && !own.contains(s)).collect();
    let got = line.sealed()?;
    if got.iter().collect::<BTreeSet<_>>() != want {
        return Err(MergeError::Engine(format!(
            "{half}'s branch record at A1 is not main's less merge 1's used-up rows and its own re-issues"
        )));
    }
    Ok(())
}

fn check_frame<L: Line>(line: &L, f: Frame, half: &str) -> Result<(), MergeError> {
    if line.frame() == f {
        Ok(())
    } else {
        Err(MergeError::Engine(format!("{half} is at frame {}, not {}", line.frame().0, f.0)))
    }
}

/// The `O` half of the pass.
pub struct OHalf<L: Line> {
    pub line: L,
    /// `O`'s joined frames ([`Carry::joined_o`]), for its own landing.
    pub joined: BTreeMap<ObjectId, Frame>,
    /// `O`'s delete records ([`Carry::deleted_o`], r15), for its own landing.
    pub deleted: BTreeMap<ObjectId, DeleteRecord>,
    plan: Option<Plan>,
    /// The sealed rows `O`'s own witnessed re-issues cleared.
    cleared: BTreeSet<Sealed>,
}

impl<L: Line> OHalf<L> {
    /// From `S_b`.
    pub fn new(line: L) -> Self {
        Self::resume(line, BTreeMap::new(), BTreeMap::new())
    }

    /// Catch-up: `O` at a signed cut `X`, with the carry's `joined_o` and `deleted_o`.
    pub fn resume(line: L, joined: BTreeMap<ObjectId, Frame>, deleted: BTreeMap<ObjectId, DeleteRecord>) -> Self {
        OHalf { line, joined, deleted, plan: None, cleared: BTreeSet::new() }
    }

    /// `O`'s root after its last stepped frame, for [`ready_digest`].
    pub fn root(&self) -> Hash {
        self.line.root()
    }

    /// Steps frame `f`. First, at `A1`, the prior merge's landing (r12: the first final entry at `A1`), then the
    /// frame's `Branch`es (from the input below `F_M`, else `branches`), then, in apply order, main's entries stamped
    /// `f` that are in `O` (from `E_o`, or for `f >= F_M` the final `e_o2`, which leaves out its voided entries by the
    /// same rule as below `F_M`) and the witnessed returning entries, recording each one. Then the frame ends.
    pub fn step(
        &mut self,
        input: &Input<L>,
        f: Frame,
        branches: &[L::Branch],
        e_o2: &[(Item<L::Entry>, Verdict)],
    ) -> Result<OStep<L>, MergeError> {
        check_frame(&self.line, f, "O")?;
        let plan = self.plan.get_or_insert_with(|| Plan::new(input));
        let mut landing = None;
        if let Some(prior) = input.prior.as_ref().filter(|p| p.a1 == f) {
            let before = self.line.snapshot()?;
            let branch_row = self.line.branch_row()?;
            if branch_row != prior.diff.branch_pre || prior.diff.branch_ours != prior.diff.branch_pre {
                return Err(MergeError::BranchSeenByOneSide);
            }
            land_sealed(&mut self.line, &prior.diff, &self.cleared, "O")?;
            let _ = self.line.land_prior(
                &prior.diff,
                &prior.joined,
                &prior.deleted,
                &self.joined,
                &self.deleted,
                &before,
            )?;
            // A landing's own moves and destroys stamp no joined frame or delete record: they are no entry's.
            let _ = self.line.take_moved();
            let _ = self.line.take_deleted();
            landing = Some(OLanding { before, branch_row, sealed: self.line.sealed()? });
        }
        for b in branches_at(input, f, branches) {
            self.line.apply_branch(b)?;
        }
        let _ = self.line.take_moved();
        let _ = self.line.take_deleted();
        let mut records = Vec::new();
        let (mut moved, mut deleted) = (Vec::new(), Vec::new());
        for (it, role) in plan.frame(input, f, e_o2, false)? {
            let was = if role == Role::Witnessed { sealed_before(&self.line, plan, it.id)? } else { None };
            let (outcome, reads, before) = self.line.apply_recorded(&it.body)?;
            note_cleared(&self.line, was, &mut self.cleared)?;
            for o in self.line.take_moved() {
                self.joined.insert(o, f);
                moved.push(o);
            }
            // Every entry in `O` is final or witnessed: `O` has the delete (r15).
            for o in self.line.take_deleted() {
                let rec = DeleteRecord { frame: f, entry: it.id, witnessed: true };
                self.deleted.insert(o, rec);
                deleted.push((o, rec));
            }
            records.push(ORecord { id: it.id, outcome, reads, before });
        }
        self.line.end_frame()?;
        // The frame's script stages and end-of-frame step change the tree too (the coordinator's ruling, 11-29).
        for o in self.line.take_moved() {
            self.joined.insert(o, f);
            moved.push(o);
        }
        for o in self.line.take_deleted() {
            let rec = DeleteRecord { frame: f, entry: NO_ENTRY, witnessed: true };
            self.deleted.insert(o, rec);
            deleted.push((o, rec));
        }
        Ok(OStep { landing, records, moved, deleted })
    }
}

/// A returning entry `W` applied, as the report's reordering check reads it.
struct AppliedReturning {
    id: EntryRef,
    stamp: Frame,
    author: MemberKey,
    /// Its place in `E_t`, the returner's line's order.
    t_index: usize,
    writes: BTreeSet<ObjectId>,
}

/// `W`'s running report, for [`WHalf::finish`].
#[derive(Default)]
struct Running {
    returning: BTreeMap<EntryRef, Returning>,
    put_backs: Vec<PutBackRecord>,
    landing: Option<LandingRecord>,
    /// The returning entries applied, in merged order.
    applied: Vec<AppliedReturning>,
    /// The unwitnessed returning entries applied so far and what they write, for a put-back's cause.
    unwitnessed: Vec<(EntryRef, BTreeSet<ObjectId>)>,
    changed: Vec<(EntryRef, Outcome, Returning)>,
    stats: Stats,
}

fn returning_of(o: &Outcome) -> Returning {
    match o {
        Outcome::Refused { reason, .. } => Returning::Refused(reason.clone()),
        o => Returning::MergedIn(o.clone()),
    }
}

/// The `W` half of the pass.
pub struct WHalf<L: Line> {
    pub line: L,
    pub carry: Carry,
    /// The first frame this half steps: `fb`, or `X` after a catch-up.
    pub from: Frame,
    plan: Option<Plan>,
    report: Running,
    /// The sealed rows `W`'s returning re-issues cleared.
    cleared: BTreeSet<Sealed>,
}

impl<L: Line> WHalf<L> {
    /// From `S_b`: an empty carry.
    pub fn new(line: L) -> Self {
        Self::resume(line, Carry::default())
    }

    /// Catch-up: `W` at a signed cut `X` and the carry that came with it. The report for frames below `X` exists only
    /// where it was computed; the returner gets it from such a member, as a non-agreed message.
    pub fn resume(line: L, carry: Carry) -> Self {
        let from = line.frame();
        WHalf { line, carry, from, plan: None, report: Running::default(), cleared: BTreeSet::new() }
    }

    /// What a member continuing from this frame needs besides the two worlds.
    pub fn carry(&self) -> &Carry {
        &self.carry
    }

    /// Steps frame `f` in the merged order: at `A1` the landing (with `O`'s [`OLanding`]), the frame's `Branch`es,
    /// then in apply order the returner's unwitnessed entries by the ordinary rules, and each of `O`'s recorded
    /// entries (final, or witnessed returning: both pinned to `O`'s outcome) through a trial, then a put-back where
    /// its outcome differs.
    pub fn step(
        &mut self,
        input: &Input<L>,
        f: Frame,
        branches: &[L::Branch],
        e_o2: &[(Item<L::Entry>, Verdict)],
        o: OStep<L>,
    ) -> Result<(), MergeError> {
        check_frame(&self.line, f, "W")?;
        let plan = match self.plan.take() {
            Some(p) => p,
            None => {
                let plan = Plan::new(input);
                // The entries the pass never applies, reported once: those in the frames this report covers.
                for (i, r) in &plan.settled {
                    let it = &input.e_t[*i];
                    if it.key.stamp >= self.from || self.from == input.fb {
                        self.report.returning.insert(it.id, r.clone());
                    }
                }
                plan
            }
        };
        let out = self.step_with(&plan, input, f, branches, e_o2, o);
        self.plan = Some(plan);
        out
    }

    fn step_with(
        &mut self,
        plan: &Plan,
        input: &Input<L>,
        f: Frame,
        branches: &[L::Branch],
        e_o2: &[(Item<L::Entry>, Verdict)],
        o: OStep<L>,
    ) -> Result<(), MergeError> {
        let OStep { landing, records, moved: o_moved, deleted: o_deleted } = o;
        match (input.prior.as_ref().filter(|p| p.a1 == f), landing) {
            (Some(prior), Some(ol)) => self.land(prior, ol, f)?,
            (None, None) => {}
            (Some(_), None) => return Err(MergeError::Engine(format!("O sent no landing at A1, frame {}", f.0))),
            (None, Some(_)) => return Err(MergeError::Engine(format!("O sent a landing at frame {}, not A1", f.0))),
        }
        for b in branches_at(input, f, branches) {
            self.line.apply_branch(b)?;
        }
        let _ = self.line.take_moved();
        let _ = self.line.take_deleted();
        for (i, r) in &plan.settled {
            if matches!(r, Returning::Reissued(_)) && input.e_t[*i].key.stamp == f {
                self.carry.linked.insert(input.e_t[*i].id);
            }
        }
        let mut records = records.into_iter();
        for (it, role) in plan.frame(input, f, e_o2, true)? {
            let was = if role == Role::Final { None } else { sealed_before(&self.line, plan, it.id)? };
            let outcome = if role == Role::Unwitnessed {
                let outcome = self.line.apply(&it.body)?;
                self.report.unwitnessed.push((it.id, L::writes(&it.body)));
                // What it created is W-only (r14).
                if let Outcome::Applied { created, .. } = &outcome {
                    self.carry.w_only.extend(created.iter().copied());
                }
                outcome
            } else {
                let rec = records.next().filter(|r| r.id == it.id).ok_or_else(|| {
                    MergeError::Engine(format!("O's records at frame {} are out of step with W's order", f.0))
                })?;
                self.report.stats.entries_o += 1;
                let outcome = self.pinned(it, rec, f, role == Role::Witnessed)?;
                // An entry in both copies that creates an id makes it no longer W-only (the Exists collision).
                if let Outcome::Applied { created, .. } = &outcome {
                    for c in created {
                        self.carry.w_only.remove(c);
                    }
                }
                outcome
            };
            if role != Role::Final {
                self.settle_returning(input, it, plan.index[&it.id], &outcome);
                note_cleared(&self.line, was, &mut self.cleared)?;
            }
            for x in self.line.take_moved() {
                self.carry.joined_w.insert(x, f);
            }
            // The entry's deletes, its put-back's copied removals included (r15): witnessed unless it went by the
            // unwitnessed path, or if `O`'s pass already has the delete (r17; @design-reviewer's L1: `O`'s script
            // deleted it at an earlier frame).
            for x in self.line.take_deleted() {
                let witnessed = role != Role::Unwitnessed || self.carry.deleted_o.contains_key(&x);
                self.carry.deleted_w.insert(x, DeleteRecord { frame: f, entry: it.id, witnessed });
            }
            self.report.stats.entries_w += 1;
        }
        if records.next().is_some() {
            return Err(MergeError::Engine(format!("O recorded an entry at frame {} that W's order lacks", f.0)));
        }
        self.line.end_frame()?;
        // The frame's script stages and end-of-frame step (the coordinator's ruling, 11-29): no entry, and witnessed
        // only if `O`'s pass has the delete too (below).
        for x in self.line.take_moved() {
            self.carry.joined_w.insert(x, f);
        }
        for x in self.line.take_deleted() {
            let witnessed = self.carry.deleted_o.contains_key(&x);
            self.carry.deleted_w.insert(x, DeleteRecord { frame: f, entry: NO_ENTRY, witnessed });
        }
        // `O`'s frame, into the carry. A delete `O` has is witnessed, whichever entry deleted the object in `W` (an
        // unwitnessed one, before the witnessed or final one that `O` applied, or a script): r15 N1's "the same fact as
        // `O` lacking the deleted object" (model v5 686f40392).
        for x in o_moved {
            self.carry.joined_o.insert(x, f);
        }
        for (x, rec) in o_deleted {
            self.carry.deleted_o.insert(x, rec);
            if let Some(w) = self.carry.deleted_w.get_mut(&x) {
                w.witnessed = true;
            }
        }
        self.report.stats.frames += 1;
        Ok(())
    }

    /// The two-merge case at `A1`: the branch record's checks, then [`Line::land_prior`].
    fn land(&mut self, prior: &PriorMerge<L>, ol: OLanding<L>, f: Frame) -> Result<(), MergeError> {
        if self.line.branch_row()? != prior.diff.branch_pre || ol.branch_row != prior.diff.branch_pre {
            return Err(MergeError::BranchSeenByOneSide);
        }
        land_sealed(&mut self.line, &prior.diff, &self.cleared, "W")?;
        let (pb, outcome) = self.line.land_prior(
            &prior.diff,
            &prior.joined,
            &prior.deleted,
            &self.carry.joined_w,
            &self.carry.deleted_w,
            &ol.before,
        )?;
        // A landing's own moves and destroys stamp no joined frame or delete record: they are no entry's.
        let _ = self.line.take_moved();
        let _ = self.line.take_deleted();
        let objects = L::summary(&pb).objects;
        self.report.landing = Some(LandingRecord { a1: f, objects, outcome });
        Ok(())
    }

    /// A final or witnessed entry: `W`'s trial, kept if its outcome is `O`'s, else the put-back and the re-apply, which
    /// must then give `O`'s outcome.
    fn pinned(
        &mut self,
        it: &Item<L::Entry>,
        rec: ORecord<L>,
        f: Frame,
        witnessed: bool,
    ) -> Result<Outcome, MergeError> {
        let (ow, r_w, trial) = self.line.try_apply(&it.body, &rec.outcome)?;
        if ow.agrees(&rec.outcome) {
            self.line.keep(trial);
            return Ok(ow);
        }
        drop(trial);
        let (pb, again) = self.line.put_back_and_reapply(
            &rec.before,
            &rec.reads,
            &r_w,
            &it.body,
            &rec.outcome,
            &self.carry.w_only,
        )?;
        if !again.agrees(&rec.outcome) {
            return Err(MergeError::Engine(format!("after a put-back at frame {}, W's outcome is not O's", f.0)));
        }
        let sum = L::summary(&pb);
        let mut hit = L::writes(&it.body);
        hit.extend(sum.objects.iter().copied());
        let cause = self.report.unwitnessed.iter().rev().find(|(_, w)| !w.is_disjoint(&hit)).map(|(id, _)| *id);
        self.report.put_backs.push(PutBackRecord {
            entry: it.id,
            witnessed,
            frame: f,
            objects: sum.objects,
            detached: sum.detached,
            released: sum.released,
            cause,
        });
        self.report.stats.put_backs += 1;
        Ok(again)
    }

    fn settle_returning(&mut self, input: &Input<L>, it: &Item<L::Entry>, t_index: usize, outcome: &Outcome) {
        let r = returning_of(outcome);
        if let Some(t) = input.t_outcomes.get(&it.id)
            && !t.agrees(outcome)
        {
            self.report.changed.push((it.id, t.clone(), r.clone()));
        }
        self.report.returning.insert(it.id, r);
        self.carry.applied.insert(it.id);
        self.report.applied.push(AppliedReturning {
            id: it.id,
            stamp: it.key.stamp,
            author: it.key.author,
            t_index,
            writes: L::writes(&it.body),
        });
    }

    /// `W`'s root after its last stepped frame, for [`ready_digest`].
    pub fn root(&self) -> Hash {
        self.line.root()
    }

    /// At `a`, the frame the agreement named (stepped to, not past), against the live replica's view there: the merged
    /// state and what the returner, the admin and the job are told. After a [`WHalf::resume`], `returning` and
    /// `put_backs` cover only frames from `X` on ([`MergeReport::from`]); the rest is the computing member's. With no
    /// live view (a joiner, a Damaged replica, a base below the floor) there is no diff: the job imports `W`'s whole
    /// state at `A` and keeps no [`PriorMerge`].
    pub fn finish(self, a: Frame, live: Option<&L::Live>) -> Result<MergeReport<L>, MergeError> {
        check_frame(&self.line, a, "W")?;
        let diff = match live {
            Some(l) => Some(self.line.diff(l)?),
            None => None,
        };
        let r = self.report;
        // Two returning entries at one stamp, by different authors, that the merged order takes in the opposite order
        // to the returner's line, and whose writes overlap.
        let mut reordered = Vec::new();
        for (i, x) in r.applied.iter().enumerate() {
            for y in r.applied[i + 1..].iter().take_while(|y| y.stamp == x.stamp) {
                if x.author != y.author && x.t_index > y.t_index && !x.writes.is_disjoint(&y.writes) {
                    reordered.push((x.id, y.id));
                }
            }
        }
        Ok(MergeReport {
            diff,
            joined_w: self.carry.joined_w,
            deleted_w: self.carry.deleted_w,
            root: self.line.root(),
            from: self.from,
            returning: r.returning,
            put_backs: r.put_backs,
            landing: r.landing,
            reordered,
            changed: r.changed,
            stats: r.stats,
        })
    }
}

/// What a returning entry came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Returning {
    MergedIn(Outcome),
    /// Applied in `W`, and refused by the ordinary rules in the merged order.
    Refused(Reason),
    /// Not applied: main applied its re-issue (or the original it re-issues), named here.
    Reissued(EntryRef),
    /// Stamped below the base.
    BelowBase,
    /// Its chain was voided.
    ChainVoid,
    /// Stamped at or after `F_M`.
    AfterMergePoint,
}

/// [`Line::summary`]: a put-back's effect on objects, in id order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PutBackSummary {
    pub objects: Vec<ObjectId>,
    pub detached: Vec<ObjectId>,
    pub released: Vec<(ObjectId, MemberKey)>,
}

/// One put-back, as the returner is told of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PutBackRecord {
    /// The final entry (or witnessed returning entry) whose outcome `W` would otherwise have changed.
    pub entry: EntryRef,
    /// The entry is a witnessed returning one, pinned to `O`'s outcome like a final entry: the report gives the
    /// put-back its own line naming it (the coordinator's ruling, 2026-11-29).
    pub witnessed: bool,
    pub frame: Frame,
    /// The objects put back: the footprint's created, removed, rows and reparented entries.
    pub objects: Vec<ObjectId>,
    /// The returner's `W`-only objects made roots (r8's detach), kept.
    pub detached: Vec<ObjectId>,
    /// The holds that ended: tell each holder.
    pub released: Vec<(ObjectId, MemberKey)>,
    /// A likely cause: the latest unwitnessed returning entry before it that shares its footprint (a hint).
    pub cause: Option<EntryRef>,
}

/// The two-merge case's report at `A1`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandingRecord {
    pub a1: Frame,
    pub objects: Vec<ObjectId>,
    /// What the landing did to the returner's work ([`Line::land_prior`]): clobbered, orphaned, destroyed, detached.
    pub outcome: LandingOutcome,
}

/// What an earlier merge's landing did, in `W`, besides the put-back (the coordinator's ruling, 2026-11-28). The
/// returner is told each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LandingOutcome {
    /// The objects whose rows this copy held differently from main's pre-`A1` values: merge 1's version stands.
    pub clobbered: Vec<ObjectId>,
    /// Returner objects whose parent merge 1 deleted first (or with no delete frame: no record, and the tombstone
    /// expired), and in the mirror case an object merge 1 moved under the returner's earlier witnessed delete (or with
    /// no nest frame): now roots at their pose.
    pub orphaned: Vec<ObjectId>,
    /// Returner objects whose parent merge 1 deleted after they joined it, and in the mirror case an object merge 1
    /// moved under an object the returner deleted later: gone, with their subtrees.
    pub destroyed: Vec<ObjectId>,
    /// Hands and bodies taken out of a destroyed subtree, and objects detached for the depth limit: roots at their
    /// pose.
    pub detached: Vec<ObjectId>,
    /// Objects merge 1 deleted that carried components the returner had attached: those went with them (a notice).
    pub components_dropped: Vec<ObjectId>,
    /// The mirror case: objects the returner deleted (unwitnessed, the delete first) that merge 1 moved an object
    /// under, back as `S_A1` has them. The returner is told its delete was undone.
    pub restored: Vec<ObjectId>,
    /// Script modules both committed, where 9.3's rule keeps merge 1's: each with the content hash of the returner's
    /// source, whose blob the job keeps for the report, so the returner can commit it again (9.2).
    pub script_refused: Vec<(ObjectId, Hash)>,
}

/// The merge's result.
pub struct MergeReport<L: Line> {
    /// `W` against the live replica at `A`: `diff.ours` is `S_A`, installed by the staged switch at the start of `A`.
    /// On landing, the job keeps `PriorMerge { a1: A, diff, joined: joined_w, deleted: deleted_w }`. `None` with no
    /// live view.
    pub diff: Option<Diff<L>>,
    /// `W`'s joined frames at `A` ([`Carry::joined_w`]): a later merge's landing reads its nest frames from them.
    pub joined_w: BTreeMap<ObjectId, Frame>,
    /// `W`'s delete records at `A` ([`Carry::deleted_w`]): a later merge's landing reads `S_A1`'s delete frames from
    /// them (r15).
    pub deleted_w: BTreeMap<ObjectId, DeleteRecord>,
    pub root: Hash,
    /// The first frame `returning`, `put_backs` and `stats` cover: `fb`, or `X` for a member that caught up. Such a
    /// report is partial: never send it to the returner as the whole one.
    pub from: Frame,
    pub returning: BTreeMap<EntryRef, Returning>,
    pub put_backs: Vec<PutBackRecord>,
    pub landing: Option<LandingRecord>,
    /// Pairs of returning entries at one stamp, by different authors, whose relative order the merged order flips from
    /// the returner's line and whose [`Line::writes`] overlap, so the later write now wins (the coordinator's ruling,
    /// 2026-11-29). Each pair in merged order.
    pub reordered: Vec<(EntryRef, EntryRef)>,
    /// Returning entries whose outcome differs from the one [`Input::t_outcomes`] gives on the returner's line.
    pub changed: Vec<(EntryRef, Outcome, Returning)>,
    pub stats: Stats,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub frames: u64,
    pub entries_o: u64,
    pub entries_w: u64,
    pub put_backs: u64,
}

/// Why a merge failed. None of these is a verdict on an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeError {
    Stop(Stop),
    /// The base is older than the in-memory history keeps (M2: 10 minutes or 512 MB).
    BaseNotKept,
    /// The merge crosses an earlier landing this member keeps no [`PriorMerge`] for (it finished that merge with no
    /// live view): catch up from a signed `Ready` cut, as for `BaseNotKept`.
    PriorNotKept,
    HistoryBudget,
    /// The two-merge case: the branch record's key-1 row differs among main's pre-`A1` state, `S_A1`, `O` and `W`
    /// (a branch seen by one side only).
    BranchSeenByOneSide,
    /// An internal check failed (for example `O`'s branch record against `S_A1`'s after `A1`).
    Engine(String),
}

/// A second merge entry while one is in flight is accepted and deferred by the driver until the earlier `A` is fixed
/// (r8), never refused, so there is no error for it.
impl From<Stop> for MergeError {
    fn from(s: Stop) -> Self {
        match s {
            Stop::Engine(m) => MergeError::Engine(m),
            s => MergeError::Stop(s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_delay_is_9_3a_formula_rounded_up() {
        // T = 600 frames, L = 30, rho = 15: (600 + 450) / 14 = 75.
        assert_eq!(merge_delay(600, 30, 15), Some(75));
        // (601 + 450) / 14 rounds up to 76.
        assert_eq!(merge_delay(601, 30, 15), Some(76));
        // rho = 5, T = 36,000 (10 min at 60 Hz), L = 60: (36,000 + 300) / 4 = 9,075.
        assert_eq!(merge_delay(36_000, 60, 5), Some(9_075));
        // The precondition, and overflow.
        assert_eq!(merge_delay(600, 30, 1), None);
        assert_eq!(merge_delay(600, 30, 0), None);
        assert_eq!(merge_delay(u64::MAX, 1, 2), None);
    }

    fn id(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    #[test]
    fn the_ready_digest_binds_both_roots_and_the_carry() {
        let (w, o) = (Hash([1; 32]), Hash([2; 32]));
        let carry = Carry { applied: [id(7)].into(), linked: BTreeSet::new(), ..Carry::default() };
        let d = ready_digest(&w, &o, &carry);
        assert_eq!(d, ready_digest(&w, &o, &carry.clone()), "deterministic");
        assert_ne!(d, ready_digest(&o, &w, &carry), "the roots are in order");
        assert_ne!(d, ready_digest(&w, &Hash([3; 32]), &carry), "O's root counts");
        assert_ne!(d, ready_digest(&w, &o, &Carry::default()), "the carry counts");
        // An id moved from one set to the other is a different carry.
        let moved = Carry { applied: BTreeSet::new(), linked: [id(7)].into(), ..Carry::default() };
        assert_ne!(d, ready_digest(&w, &o, &moved));
        // The joined frames count, the object and the frame both.
        let at = |o: u128, f: u64| Carry { joined_w: [(ObjectId::from_u128(o), Frame(f))].into(), ..carry.clone() };
        assert_ne!(d, ready_digest(&w, &o, &at(5, 3)));
        assert_ne!(ready_digest(&w, &o, &at(5, 3)), ready_digest(&w, &o, &at(5, 4)));
        assert_ne!(ready_digest(&w, &o, &at(5, 3)), ready_digest(&w, &o, &at(6, 3)));
        // W's and O's joined frames are bound apart.
        let in_o = Carry { joined_o: at(5, 3).joined_w, ..carry.clone() };
        assert_ne!(ready_digest(&w, &o, &at(5, 3)), ready_digest(&w, &o, &in_o));
        // The W-only objects count.
        let w_only = Carry { w_only: [ObjectId::from_u128(5)].into(), ..carry.clone() };
        assert_ne!(d, ready_digest(&w, &o, &w_only));
        // The delete records count, in W and O apart, and their witnessed-ness.
        let rec = |witnessed| DeleteRecord { frame: Frame(4), entry: id(1), witnessed };
        let del_w = Carry { deleted_w: [(ObjectId::from_u128(5), rec(false))].into(), ..carry.clone() };
        let del_o = Carry { deleted_o: [(ObjectId::from_u128(5), rec(false))].into(), ..carry.clone() };
        let del_wit = Carry { deleted_w: [(ObjectId::from_u128(5), rec(true))].into(), ..carry.clone() };
        assert_ne!(d, ready_digest(&w, &o, &del_w));
        assert_ne!(ready_digest(&w, &o, &del_w), ready_digest(&w, &o, &del_o));
        assert_ne!(ready_digest(&w, &o, &del_w), ready_digest(&w, &o, &del_wit));
    }
}
