//! Applying an edit entry (world-model.md 7): the one edit path. The ordered step, the author's prediction and a dry
//! run all call [`World::apply_edit`], so they cannot disagree (7.6).
//!
//! The checks run in 7.6's order: decoding, the actor, `EDIT`, the preconditions against the state before the
//! transaction, then each op in order on a copy-on-write working state, which replaces the world only if every op
//! applies. Protections (7.8) and holds (7.2) are checked at each op, against the state just before it, since an op
//! may name an object an earlier op of the same transaction created. The reported reason is the first failing op's.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId, OfPlayer};
use pe_seams::{Class, FieldPath, Note, Outcome, Reason, ScriptTook, SignedEntry, Version};
use pe_sim::{ComponentId, Node, Place, RowVersion, Transform};

use crate::components::{
    Active, Collider, File, Folder, Hand, Light, Material, OneThing, Playback, Player, Playlist, Protection, RigidBody,
    Separate, SimSize, Sound, Standard, ids,
};
use crate::edit::{
    Actor, AssetTarget, MAX_NEW_OBJECTS, OWN_CHECK, Op, Precondition, Row, Target, Transaction, content_hash, row_tag,
};
use crate::freed::Whose;
use crate::here::Judge;
use crate::script::{
    AssetId, BuildFailure, MAX_REKEY_ROWS, MAX_SOURCE_BYTES, ModuleRow, PendingCommit, RekeyReport, VoidKind,
    asset_created, attest_window, check_source,
};
use crate::too_far::Touches;
use crate::world::{DEPTH_LIMIT_MAX, GENESIS, TOMBSTONE_SECONDS, Tombstone, World, WorldError, depth, perm};

/// What an applied entry touched, for the replica's physics effects (9.2) and the caches. Empty for a refusal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Footprint {
    /// Created, in op order.
    pub created: Vec<ObjectId>,
    /// Those of `created` that a `Bring` made (7.8c), whether they were here before or not. What hung on one before was let go, so
    /// all there is below it now is what this edit put there.
    ///
    /// Also those that took the place of something with the same id ([`Self::pushed_out`]).
    pub brought: Vec<ObjectId>,
    /// Those of `created` whose id something here had already, or its tombstone: that went first (2.1). Not `Bring`'s, which is meant to.
    /// No honest edit does it.
    pub pushed_out: Vec<ObjectId>,
    /// Deleted (every object of each deleted subtree), in op order.
    pub removed: Vec<ObjectId>,
    /// Rows written or removed by edits, in op order (an object and component may repeat).
    pub rows: Vec<(ObjectId, ComponentId)>,
    /// Reparented, in op order, each with whether its world pose was kept (`keep_world`, or forced by an orphaning,
    /// 7.5); if not, its local transform was kept and its world pose moved.
    pub reparented: Vec<(ObjectId, bool)>,
    /// Pushes an input applied (8.1), with their author.
    pub pushes: Vec<Push>,
    /// Hands whose target and `Hand` row an input wrote (8.1).
    pub hands: Vec<ObjectId>,
    /// Player bodies whose `Player` row a `Move` input wrote (8.2).
    pub players: Vec<ObjectId>,
    /// Throws an input applied (8.1's throw), with their author: each ended its author's claim, in op order.
    pub throws: Vec<Thrown>,
    /// Objects an input's `Grab` began holding: a new claim, not a renewal of the author's own (8.1). With pushes and
    /// throws, what the author's own check after an interaction watches (replica.md 3.4).
    pub grabs: Vec<ObjectId>,
    /// Objects whose subtree the edit made inert or live: roots whose `Name` it wrote or removed (a template folder's
    /// name, [`crate::templates`]) and objects that gained or lost a `Folder` row, in id order: every body under each
    /// is affected, as under a reparent.
    pub regrouped: Vec<ObjectId>,
    /// What a local script's commit re-keyed (7.9; logic.md 7.5): the objects, the row count and the fields zeroed or
    /// dropped. The moved rows are in `rows` too, under both components. `None` for a shared script's commit, whose
    /// re-key happens at its activation (logic.md 6.2a), and [`World::end_frame`] reports it.
    pub rekey: Option<RekeyReport>,
    /// Velocities a logic stage gave (7.9's `set_velocity` and a copy's launch), one per body, in id order: each live,
    /// dynamic and still there at the stage's end.
    pub velocities: Vec<crate::acts::Launch>,
    /// Player bodies a logic stage placed (8.2's `place_player`), in order, each once.
    pub placed: Vec<ObjectId>,
    /// Objects whose `Node` record an edit wrote, in id order (L4 (b), re-solve step 4): those whose rows it wrote
    /// (their version, [`World::touch`]) and those it moved, as pe-sim's node log lists them. Objects in `created` are left out; any other object may
    /// also be in `rows`. Filled by [`World::apply_edit`] only: inputs never change the hierarchy, a leave reports its
    /// own ([`crate::leave::LeaveReport::touched`]), and put-backs and logic stages name only what got the mark that something
    /// below it comes by itself ([`crate::together`]).
    pub touched: Vec<ObjectId>,
}

impl Footprint {
    /// Every object of which it changed something, made or removed ones too.
    pub(crate) fn changed(&self) -> std::collections::BTreeSet<ObjectId> {
        let of = self.created.iter().chain(&self.removed).chain(&self.hands).chain(&self.players).chain(&self.grabs);
        let of = of.chain(&self.regrouped).chain(&self.placed).chain(&self.touched).copied();
        of.chain(self.rows.iter().map(|r| r.0)).chain(self.reparented.iter().map(|r| r.0)).collect()
    }

    /// Whether it did no more than write rows, push, let go without a throw, or move its author's own body and hands: nothing was made or went, nothing
    /// hangs elsewhere, and nobody took hold of anything or threw it.
    pub(crate) fn only_wrote(&self) -> bool {
        let Footprint {
            created,
            brought,
            pushed_out,
            removed,
            rows: _,
            reparented,
            pushes: _,
            hands: _,
            players: _,
            throws,
            grabs,
            regrouped,
            rekey,
            velocities,
            placed,
            touched: _,
        } = self;
        let ids = [created, brought, pushed_out, removed, grabs, regrouped, placed];
        ids.iter().all(|of| of.is_empty())
            && reparented.is_empty()
            && throws.is_empty()
            && rekey.is_none()
            && velocities.is_empty()
    }
}

/// An applied throw (8.1): the velocity its author's hand gave the object as it let go, in the world frame, `linear`
/// at its centre of mass in m/s and `angular` in rad/s. pe-world checks only that the author held the object and that
/// the values are finite; pe-replica caps both and applies them once the hold's joint is gone, if the object was with
/// the hand (8.1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thrown {
    pub object: ObjectId,
    pub linear: [f32; 3],
    pub angular: [f32; 3],
    pub author: MemberKey,
}

/// An applied push (8.1): an impulse in newton seconds, in the world frame, at `at` or the centre of mass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Push {
    pub object: ObjectId,
    pub impulse: [f32; 3],
    pub at: Option<pe_core::Pos>,
    pub author: MemberKey,
}

/// How an edit's count caps are judged (the shape limit, 7.1; the script limit and what a script's new version may move,
/// 7.9): by the world, as always, or, in a merge's re-apply in W,
/// by O's verdict (`crate::putback`). Not world state: [`World::apply_edit_with`] sets it for one entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Caps {
    /// The world judges it.
    #[default]
    Judge,
    /// O applied the entry: the cap doesn't refuse it in W, even if W's own shapes fill it.
    Exempt,
    /// O refused the entry on the cap: W refuses it with O's reason, if nothing refuses it first.
    Refuse(Reason),
}

impl Caps {
    /// The cap verdict O gave an entry, for its attempts in W: `Refuse` with O's reason if O refused it on a count
    /// (the shape limit, the script limit, a guest's limit, or `TooLarge`, which the tombstones table's size can decide; 9.3)
    /// or over what a script's new version would take from protected objects (7.9), which goes over every object that has its
    /// data; else `Exempt`.
    pub fn of(outcome: &Outcome) -> Caps {
        match outcome {
            Outcome::Refused {
                reason:
                    r @ (Reason::TooManyShapes { .. }
                    | Reason::TooManyShapesHere { .. }
                    | Reason::TooManyScripts { .. }
                    | Reason::GuestLimit { .. }
                    | Reason::TooWide { .. }
                    | Reason::RekeyBlocked { .. }
                    | Reason::TooLarge { .. }),
                ..
            } => Caps::Refuse(r.clone()),
            _ => Caps::Exempt,
        }
    }
}

/// Where a transaction that is not signed yet would come from (a dry run, api.md 9.2): its author and the
/// coordinates its new ids and row tags derive from (2.1, 7.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draft {
    pub author: MemberKey,
    pub line: pe_core::LineId,
    pub chain: pe_core::ChainId,
    pub seq: u64,
}

impl Draft {
    /// The stand-in entry id a dry run's versions name: `BLAKE3("pe.draft" ‖ line ‖ author ‖ chain ‖ seq ‖ payload)`.
    /// It is never a real entry's id.
    pub fn entry(&self, payload: &[u8]) -> EntryRef {
        let mut h = pe_core::commit::Hasher::new("pe.draft");
        h.write_hash(&self.line.0).write(&self.author.0).write_hash(&self.chain.0).write_u64(self.seq);
        h.write_len_prefixed(payload);
        EntryRef(h.finish())
    }
}

/// The facts of an entry the edit path uses.
struct Source<'a> {
    entry: EntryRef,
    author: MemberKey,
    line: pe_core::LineId,
    chain: pe_core::ChainId,
    seq: u64,
    /// The id of each `New(k)`, where it isn't derived ([`World::apply_unsent`]).
    ids: &'a [ObjectId],
    /// Rows are still to come that the marks go by: whoever puts them in sets those then ([`World::settle_placed`]).
    unsettled: bool,
}

/// A target after resolution.
enum Res {
    Live(ObjectId),
    Gone { id: ObjectId, by: EntryRef },
    Root,
}

thread_local! {
    static LOOKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many new ids this thread has gathered to tell what an edit made itself, for a test that this costs what it makes and
/// not that times how often it copies.
#[doc(hidden)]
pub fn gathered() -> u64 {
    LOOKED.with(std::cell::Cell::get)
}

/// The entry's facts every op needs, and what the transaction has done so far.
struct Cx<'a> {
    entry: EntryRef,
    author: MemberKey,
    line: pe_core::LineId,
    chain: pe_core::ChainId,
    seq: u64,
    ids: &'a [ObjectId],
    /// A saved home's edit, made here and never sent ([`World::apply_unsent`]).
    unsent: bool,
    frame: Frame,
    /// The transaction's `New` indices and the ids they took, and the same ids by themselves.
    new: BTreeMap<u32, ObjectId>,
    new_ids: BTreeSet<ObjectId>,
    /// Each `New(k)` a `SetLink` named, with its op: every one must be in `new` after the last op (3.2).
    linked: Vec<(u32, u32)>,
    created: Vec<ObjectId>,
    overwrote: Vec<Version>,
    notes: Vec<Note>,
    fp: Footprint,
    /// The inverse's ops, in the order the changes were made (reversed at the end), and its `Version`
    /// preconditions: the last version this transaction set on each row it wrote (7.7).
    undo: Vec<Op>,
    undo_pre: BTreeMap<(ObjectId, ComponentId), Version>,
    /// The transaction's one `CommitScript`, if any: its asset and version hash, for `Register`'s check (7.9).
    script: Option<(AssetId, Hash)>,
    /// The descriptions its `Register` registered.
    registered: Option<Vec<pe_sim::ComponentDesc>>,
    /// The per-player modes its `Register` declared (logic.md 7.4).
    declared: Vec<crate::per_player::Declared>,
    /// How many places at the end the entry has given ([`World::place_for`]).
    places: u32,
    /// The author may edit ([`perm::EDIT`]); without it, only press Play (7.8a).
    edit: bool,
    /// The author may change what others made ([`perm::OTHERS`]); without it, only what is theirs (7.8a).
    others: bool,
    /// The author may commit scripts ([`perm::SCRIPT`]).
    scripts: bool,
}

/// What [`World::move_to_version`] did: its report, if it moved anything, the live rows it touched, and the version each
/// live object it touched had before, in object order.
type Moved = (Option<RekeyReport>, Vec<(ObjectId, ComponentId)>, Vec<(ObjectId, Version)>);

impl Cx<'_> {
    /// This transaction made `id` as its `New(k)`.
    fn made(&mut self, k: u32, id: ObjectId) {
        LOOKED.with(|l| l.set(l.get() + 1));
        self.new.insert(k, id);
        self.new_ids.insert(id);
    }

    /// Notes the objects this commit's re-key moved, each with its version before.
    fn moved(&mut self, was: Vec<(ObjectId, Version)>) {
        if !was.is_empty() {
            self.notes.push(Note::Rekeyed(Arc::new(was)));
        }
    }

    /// The instance tag of a row op `i` adds (7.6).
    fn tag(&self, i: u32) -> [u8; 16] {
        row_tag(self.line, self.author, self.chain, self.seq, i).to_le_bytes()
    }

    /// Objects that are gone after this op can carry no precondition in the inverse.
    fn forget(&mut self, gone: &[ObjectId]) {
        self.undo_pre.retain(|(id, _), _| !gone.contains(id));
    }
}

pub(crate) type Refusal = (Option<u32>, Reason);

fn invalid() -> Reason {
    Reason::Invalid { field: None }
}

fn invalid_field(c: ComponentId, field: u32) -> Reason {
    Reason::Invalid { field: Some(FieldPath { component: c.0, field }) }
}

/// The transaction would create more than [`MAX_NEW_OBJECTS`].
fn too_large() -> Reason {
    Reason::TooLarge { limit: MAX_NEW_OBJECTS as u32 }
}

/// The ids of the new objects `tx` makes ([`Op::Create`], [`Op::Copy`]), where they follow from the entry. No more than it may make:
/// with more it is refused.
fn ids_of(src: &Source, tx: &Transaction) -> BTreeSet<ObjectId> {
    let new = tx.ops.iter().flat_map(|op| match *op {
        Op::Create { new, .. } => u64::from(new)..u64::from(new) + 1,
        Op::Copy { new, size, .. } => u64::from(new)..u64::from(new) + u64::from(size),
        _ => 0..0,
    });
    let new = new.take(MAX_NEW_OBJECTS + 1).filter(|&k| k >= src.ids.len() as u64);
    new.filter_map(|k| u32::try_from(k).ok())
        .map(|k| ObjectId::created(src.line, src.author, src.chain, src.seq, k))
        .collect()
}

/// Refuses the op if the transaction would then have created more than [`MAX_NEW_OBJECTS`].
fn within_cap(cx: &Cx, more: usize) -> Result<(), Reason> {
    if cx.created.len().saturating_add(more) > MAX_NEW_OBJECTS { Err(too_large()) } else { Ok(()) }
}

fn too_deep(object: ObjectId, limit: u32) -> Reason {
    Reason::TooDeep { object, limit }
}

/// Op `i` changed nothing (7.6): a `RemoveRow` of an instance already gone.
fn no_effect(cx: &mut Cx, i: u32) {
    cx.notes.push(Note::NoEffect { op: i });
}

/// Whether an undo op writes or removes row `c` of `id`.
fn row_undo(op: &Op, id: ObjectId, c: ComponentId) -> bool {
    match op {
        Op::SetRow { id: Target::Existing(x), row } => *x == id && row.component == c,
        Op::RemoveRow { id: Target::Existing(x), component, .. } => *x == id && *component == c,
        _ => false,
    }
}

/// `object`, made by `maker`, is `author`'s to change.
fn made_by(author: MemberKey, object: ObjectId, maker: MemberKey) -> Result<(), Reason> {
    if maker == author { Ok(()) } else { Err(Reason::NotYours { object, maker }) }
}

fn version(entry: EntryRef, op: u32) -> Version {
    Version { entry, op }
}

fn from_row_version(v: RowVersion) -> Version {
    Version { entry: EntryRef(Hash(v.entry)), op: v.op }
}

/// Components no edit may write (7.6 step 4): the hierarchy, derived physics state, and what only its owner's inputs
/// change (hands, player bodies and players' names), and how much a guest made.
fn edit_writable(c: ComponentId) -> bool {
    ![ComponentId::NODE, ids::BODY_STATE, ids::HAND, ids::PLAYER, ids::PLAYER_NAME, ids::MADE].contains(&c)
}

/// A hand's own rows an edit can't write or remove, though another object's it may: the ones that place it or make
/// it a body ([`held_rows`]: its place, its body and its solid shape), so neither an edit nor physics ever moves a hand. Hands
/// are logic's alone, made by `admit`, moved by their member's input and removed by the leave (7.5; @coordinator-opus, widened after @chunks-reviewer's Medium).
fn hand_only(c: ComponentId) -> bool {
    held_rows(c)
}

/// What [`World::end_frame`] did to scripts (logic.md 6.2a), in asset order, each commit named by its asset and its
/// version (the commit's entry and op): the commits activated, with their re-key's report, and the commits voided,
/// with why. The frame's local commits come first among the activated, in applied order: each took effect in its own
/// entry (logic.md 7.5), and is here so that its author hears of it as of any other. The report is `None` when no
/// re-key was needed, so no object changed: a script's first version (no rows to move) or a same-source commit (a
/// toolchain or SDK change, the same components). A void's [`Blocked`] is `Some` only for `RekeyBlockedAtActivation`,
/// naming the objects as the commit-time refusal does (@engine-architect). pe-replica publishes them as S5's
/// `FrameView.activations` (@coordinator-opus).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameEnd {
    pub activated: Vec<(AssetId, Version, Option<RekeyReport>)>,
    pub voided: Vec<Voided>,
}

/// What activating one pending commit gave (logic.md 6.2a): its re-key's report (`None` when nothing re-keyed), or
/// why it is voided instead and, for a blocked re-key, what blocked it.
pub type ActivationResult = Result<Option<RekeyReport>, (VoidKind, Option<Blocked>)>;

/// One pending commit [`World::end_frame`] voided: its asset and version, why, the objects that blocked it (only for
/// `RekeyBlockedAtActivation`), and who could not build it and why, in key order (Q1 (c)'s notice to the author; S5's
/// `Voided.failed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Voided {
    pub asset: AssetId,
    pub version: Version,
    pub kind: VoidKind,
    pub blocked: Option<Blocked>,
    pub failed: Vec<(MemberKey, BuildFailure)>,
}

/// The objects that block a re-key (7.9), in id order: the first [`REKEY_BLOCKED_NAMED`], and how many more. One
/// helper for both reports of a block, `Reason::RekeyBlocked` at the commit and a `RekeyBlockedAtActivation` void,
/// so the cap and the order can't drift apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blocked {
    pub objects: Vec<ObjectId>,
    pub more: u32,
}

impl Blocked {
    /// `blocked` must be in id order, as [`RekeyReport::blocked`] is.
    pub fn of(blocked: &[ObjectId]) -> Self {
        let named = blocked.len().min(REKEY_BLOCKED_NAMED);
        let more = u32::try_from(blocked.len() - named).unwrap_or(u32::MAX);
        Blocked { objects: blocked[..named].to_vec(), more }
    }
}

/// `RekeyBlocked` for the objects `blocked` (in id order): the first [`REKEY_BLOCKED_NAMED`], and how many more.
fn rekey_blocked(blocked: &[ObjectId]) -> Reason {
    let Blocked { objects, more } = Blocked::of(blocked);
    Reason::RekeyBlocked { objects, more }
}

/// How many blocking objects a `RekeyBlocked` refusal names (7.9; @coordinator-opus).
pub const REKEY_BLOCKED_NAMED: usize = 16;

/// Rows a holder feels: refused while the object is held (7.2).
fn held_rows(c: ComponentId) -> bool {
    [ComponentId::TRANSFORM, ids::RIGID_BODY, ids::COLLIDER].contains(&c)
}

/// The rules a component's whole row keeps beyond its fields' own (`invalid_field`), whoever writes it: an edit
/// ([`World::write_row`]) or a member's published per-player value, checked on the row it patches (logic.md 7.4). A
/// light's angles fit its kind, a sound's fields fit its kind and generator, a file, a playback, a
/// playlist, a collider, a body and a material keep their own rules (3.2), and a folder's reserved flags stay 0.
pub(crate) fn row_rules(c: ComponentId, bytes: &[u8]) -> Result<(), Reason> {
    if c == ids::LIGHT {
        let l: Light = read_pod(bytes).ok_or_else(|| invalid_field(c, 0))?;
        if let Some(field) = l.invalid_angle() {
            return Err(invalid_field(c, field));
        }
    }
    if c == ids::SOUND {
        let s: Sound = read_pod(bytes).ok_or_else(|| invalid_field(c, 0))?;
        if let Some(field) = s.invalid_field() {
            return Err(invalid_field(c, field));
        }
    }
    let own = match c {
        ids::FILE => read_pod::<File>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::PLAYBACK => read_pod::<Playback>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::PLAYLIST => read_pod::<Playlist>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::COLLIDER => read_pod::<Collider>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::RIGID_BODY => read_pod::<RigidBody>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::MATERIAL => read_pod::<Material>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::STANDARD => read_pod::<Standard>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::ACTIVE => read_pod::<Active>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        ids::SIM_SIZE => read_pod::<SimSize>(bytes).ok_or_else(|| invalid_field(c, 0))?.invalid_field(),
        _ => None,
    };
    if let Some(field) = own {
        return Err(invalid_field(c, field));
    }
    if c == ids::FOLDER {
        let f: Folder = read_pod(bytes).ok_or_else(|| invalid_field(c, 0))?;
        if f.flags != 0 {
            return Err(invalid_field(c, 0));
        }
    }
    if c == ids::ONE_THING {
        let f: OneThing = read_pod(bytes).ok_or_else(|| invalid_field(c, 0))?;
        if f.flags != 0 {
            return Err(invalid_field(c, 0));
        }
    }
    if c == ids::SEPARATE {
        let f: Separate = read_pod(bytes).ok_or_else(|| invalid_field(c, 0))?;
        if f.flags != 0 {
            return Err(invalid_field(c, 0));
        }
    }
    Ok(())
}

/// A `Playback` row anchored at `frame`, its position as given (3.2). Bytes of another size are left alone:
/// [`row_rules`] has refused them.
fn anchored(frame: Frame, bytes: &[u8]) -> Vec<u8> {
    read_pod::<Playback>(bytes)
        .map_or_else(|| bytes.to_vec(), |p| bytemuck::bytes_of(&Playback { anchor: frame.0, ..p }).to_vec())
}

impl World {
    /// Applies one edit entry at `frame` (its place in the agreed order). Total: any entry gives an outcome, and a
    /// refused one changes nothing.
    pub fn apply_edit(&mut self, frame: Frame, entry: &SignedEntry) -> (Outcome, Footprint) {
        let done = self.judged(
            frame,
            || crate::here::named_by(entry),
            Judge::Edit {
                traced: Some(entry.id()),
                by: entry.entry.author,
                touches: &|| crate::branch::decode_edit(entry).map(|(tx, _)| Touches::of(&tx)).unwrap_or_default(),
            },
            |w| match w.try_apply(frame, entry) {
                Ok((outcome, fp)) => (outcome, fp),
                Err((op, reason)) => (Outcome::Refused { op, reason }, Footprint::default()),
            },
        );
        if matches!(done.0, Outcome::NotHere { .. })
            && let Some((tx, _)) = crate::branch::decode_edit(entry)
        {
            if self.may_move_arrivals(&tx) {
                self.mark_arrivals(frame);
            }
            let missing = |id| matches!(self.find(id), crate::here::Found::NotHere);
            if tx.ops.iter().any(|op| matches!(op, Op::Undelete { id } if missing(*id))) {
                self.open_loose_marks(frame);
            }
        }
        done
    }

    /// [`World::apply_edit`], with the world's count cap (the shape limit, 7.1) judged as `caps` says: the single-pass
    /// merge's re-apply of one of the others' final entries in W, which takes O's verdict on the cap
    /// (`crate::putback`; @coordinator-opus's ruling A, 11-28).
    pub fn apply_edit_with(&mut self, frame: Frame, entry: &SignedEntry, caps: Caps) -> (Outcome, Footprint) {
        self.caps = caps;
        let out = self.apply_edit(frame, entry);
        self.caps = Caps::Judge;
        out
    }

    /// What [`World::apply_edit`] would give at the current state, changing nothing.
    pub fn dry_run(&self, frame: Frame, entry: &SignedEntry) -> Outcome {
        self.clone().apply_edit(frame, entry).0
    }

    /// What [`World::apply_edit`] would give `tx` from `draft`'s author and coordinates at the current state, before
    /// it is signed, changing nothing. The same path as the live one: the transaction is encoded and decoded first,
    /// so a limit refuses it as `Malformed` exactly as live. The entry id it would have is unknown, so versions in
    /// the outcome (`overwrote`, the inverse's preconditions) name a stand-in, [`Draft::entry`]; created ids and row
    /// tags are exact when `chain` and `seq` are the ones the signer will use.
    pub fn dry_run_draft(&self, frame: Frame, draft: &Draft, tx: &Transaction) -> Outcome {
        self.dry_run_draft_state(frame, draft, tx).0
    }

    /// [`World::dry_run_draft`], with the scratch world after it: unchanged if the draft is refused. Its versions
    /// name the draft's stand-in entry id.
    pub fn dry_run_draft_state(&self, frame: Frame, draft: &Draft, tx: &Transaction) -> (Outcome, World) {
        let payload = tx.encode();
        let src = Source {
            entry: draft.entry(&payload),
            author: draft.author,
            line: draft.line,
            chain: draft.chain,
            seq: draft.seq,
            ids: &[],
            unsettled: false,
        };
        let mut w = self.clone();
        let outcome = match Transaction::decode(&payload) {
            None => Outcome::Refused { op: None, reason: Reason::Malformed },
            Some(tx) => {
                let tried = w.judged(
                    frame,
                    || tx.changes(),
                    Judge::Edit { traced: None, by: draft.author, touches: &|| Touches::of(&tx) },
                    |w| match w.apply_tx(frame, &src, &tx) {
                        Ok(done) => done,
                        Err((op, reason)) => (Outcome::Refused { op, reason }, Footprint::default()),
                    },
                );
                tried.0
            }
        };
        (outcome, w)
    }

    /// Applies `tx` as `draft` makes it, on this machine alone: it is never decoded, so no limit of an entry holds. World
    /// logic's own content at genesis (`crate::content`), which sets the marks of [`crate::together`] itself. `ids` are the ids of its new objects, `New(k)`'s the `k`-th; one
    /// that has none there gets a derived one, as in any edit. A refused transaction changes nothing.
    pub(crate) fn apply_unsent(
        &mut self,
        frame: Frame,
        draft: &Draft,
        tx: &Transaction,
        ids: &[ObjectId],
    ) -> Result<(), Refusal> {
        let src = Source {
            entry: draft.entry(&tx.encode()),
            author: draft.author,
            line: draft.line,
            chain: draft.chain,
            seq: draft.seq,
            ids,
            unsettled: true,
        };
        self.apply_tx(frame, &src, tx).map(|_| ())
    }

    fn try_apply(&mut self, frame: Frame, entry: &SignedEntry) -> Result<(Outcome, Footprint), Refusal> {
        let e = &entry.entry;
        if e.class != Class::Edit {
            return Err((None, Reason::Malformed));
        }
        let (tx, origin) = crate::branch::decode_edit(entry).ok_or((None, Reason::Malformed))?;
        // A re-issued edit (F3's n = 2 branch, [`crate::branch`]): its outermost reference must name a sealed original
        // of the branch this world continues from, by the same author, with exactly the bytes it re-issues. Its ids,
        // row tags and new asset ids derive from its innermost original's line, chain and seq, so they are the ids
        // the original made, and its versions name that original (@diverge-eng's M1), so a later re-issued edit's
        // `Version` and `ObjectVersion` preconditions, read on the parent line, hold.
        let reissue = crate::branch::split_reissue(&e.payload);
        if let Some((r, inner)) = &reissue
            && !self.branch.admits(e.author, r, inner)
        {
            return Err((None, invalid()));
        }
        let src = Source {
            entry: origin.entry,
            author: e.author,
            line: origin.line,
            chain: origin.chain,
            seq: origin.seq,
            ids: &[],
            unsettled: false,
        };
        let applied = self.apply_tx(frame, &src, &tx)?;
        // Each original is re-issued once: an applied re-issue takes it out of the record. A refused one changes
        // nothing, so the original may be re-issued again.
        if let Some((r, _)) = reissue {
            Arc::make_mut(&mut self.branch).sealed.remove(&(r.chain, r.seq));
        }
        Ok(applied)
    }

    /// The one edit path after decoding, for a signed entry and a draft alike.
    fn apply_tx(&mut self, frame: Frame, src: &Source, tx: &Transaction) -> Result<(Outcome, Footprint), Refusal> {
        if let Actor::Agent { principal, requested_by, .. } = &tx.actor
            && (*principal != src.author || requested_by.is_some())
        {
            return Err((None, invalid()));
        }
        // An attestation or a failed build (logic.md 6.2a) stands alone and needs no `EDIT`, only a voter's place on
        // the pending commit (or, for a failure, a member's on the current version), which its op checks.
        let attest = tx.ops.iter().any(|o| matches!(o, Op::AttestBuild { .. } | Op::BuildFailed { .. }));
        if attest && (tx.ops.len() != 1 || !tx.preconditions.is_empty()) {
            return Err((None, invalid()));
        }
        // Where nobody has all of the world, what changes the scripts holds nothing else (7.9): by its bytes alone, so everybody
        // refuses it alike. World logic's own drafts are made where all of it is.
        if self.has_ranges() && !src.author.is_logic() && tx.mixes_scripts_and_objects() {
            return Err((None, invalid()));
        }
        // A script's removal stands alone too (7.9a).
        let removes = tx.ops.iter().any(|o| matches!(o, Op::RemoveScript { .. }));
        if removes && tx.ops.len() != 1 {
            return Err((None, invalid()));
        }
        // A member without `EDIT` may still press Play on what is there (7.8a): each op is judged by `write_row`.
        let edit = self.permits(src.author, perm::EDIT);
        if !attest && !edit {
            let press = |o: &Op| match o {
                Op::SetRow { id: Target::Existing(_), row } => row.component == ids::PLAYBACK,
                Op::SetField { id: Target::Existing(_), component, .. } => *component == ids::PLAYBACK,
                _ => false,
            };
            if self.role_of(src.author).is_none() || tx.ops.is_empty() || !tx.ops.iter().all(press) {
                return Err((None, Reason::NoPermission));
            }
        }
        // That something isn't here can't be asked of what the edit makes itself: whoever has something with that id would say
        // otherwise than who hasn't, and for the edit it is no miss.
        let own = ids_of(src, tx);
        let brought = |x: &ObjectId| tx.ops.iter().any(|o| matches!(o, Op::Bring { id, .. } if id == x));
        let absent = |p: &Precondition| matches!(p, Precondition::Absent(x) if own.contains(x) || brought(x));
        if tx.preconditions.iter().any(absent) {
            return Err((None, invalid()));
        }
        for (i, p) in tx.preconditions.iter().enumerate() {
            self.check(i as u32, p).map_err(|r| (None, r))?;
        }
        // At most one `CommitScript`, and a `Register` only before it (7.9). A `CommitShader` counts as one and takes no
        // `Register` (7.9c).
        let commit = tx.ops.iter().position(|o| o.commits().is_some());
        let shader = commit.is_some_and(|c| matches!(tx.ops[c], Op::CommitShader { .. }));
        let register = tx.ops.iter().position(|o| matches!(o, Op::Register { .. }));
        let commits = tx.ops.iter().filter(|o| o.commits().is_some()).count();
        let registers = tx.ops.iter().filter(|o| matches!(o, Op::Register { .. })).count();
        if commits > 1 || registers > 1 || register.is_some_and(|r| shader || commit.is_none_or(|c| r > c)) {
            return Err((None, invalid()));
        }
        // The asset it commits to: an existing one, or a new one's id derived from this entry (7.9).
        let script = commit.and_then(|c| tx.ops[c].commits()).map(|(script, source, _)| {
            let asset = match script {
                AssetTarget::Existing(a) => a,
                AssetTarget::New(k) => asset_created(src.line, src.author, src.chain, src.seq, k),
            };
            (asset, Hash(source.hash))
        });
        // The commit's source before any op, so its `Register` is judged against a valid version (logic.md 4.1a;
        // @coordinator-opus): its size from the length alone, then its form, on the bytes the entry
        // carries. A malformed one is refused, and the old version keeps running.
        if let Some(c) = commit
            && let Some((script, source, archive)) = tx.ops[c].commits()
        {
            let c = c as u32;
            if source.len > u64::from(MAX_SOURCE_BYTES) {
                return Err((Some(c), Reason::TooLarge { limit: MAX_SOURCE_BYTES }));
            }
            // (A shader's block is read where its op is.)
            if !shader {
                check_source(archive).map_err(|_| (Some(c), invalid()))?;
            }
            // A script never becomes a shader, or a shader a script, not even one that was removed: others may still name it.
            // A new asset only by `New(k)`; `Existing` names one the world knows (current, pending or removed), never a
            // creation (@coordinator-opus). A removed script comes back under its own id, which other scripts name it by
            // (7.9a). Before the `Register`, by which the world would know any id.
            if let AssetTarget::Existing(a) = script
                && (!self.knows(&a) || self.was_shader(&a) == Some(!shader))
            {
                return Err((Some(c), invalid()));
            }
        }
        let mut cx = Cx {
            entry: src.entry,
            author: src.author,
            line: src.line,
            chain: src.chain,
            seq: src.seq,
            ids: src.ids,
            unsent: src.unsettled,
            frame,
            new: BTreeMap::new(),
            new_ids: BTreeSet::new(),
            linked: Vec::new(),
            created: Vec::new(),
            overwrote: Vec::new(),
            notes: Vec::new(),
            fp: Footprint::default(),
            undo: Vec::new(),
            undo_pre: BTreeMap::new(),
            script,
            registered: None,
            declared: Vec::new(),
            places: 0,
            edit,
            others: self.may_change_others(src.author),
            scripts: src.author.is_logic() || self.permits(src.author, perm::SCRIPT),
        };
        let mut work = self.clone_recording();
        work.store.begin_node_log();
        // Whoever really makes an id gets it. Before the first op, so that none finds what is only here.
        work.make_way(own.iter().copied(), &mut cx.fp);
        for (i, op) in tx.ops.iter().enumerate() {
            let i = i as u32;
            work.op(&mut cx, i, op).map_err(|r| (Some(i), r))?;
        }
        if let Some(&(i, _)) = cx.linked.iter().find(|(_, k)| !cx.new.contains_key(k)) {
            return Err((Some(i), invalid()));
        }
        // What turned, was switched or put in a folder takes along all below it, or no more. In a part of a world, something may hang
        // there that isn't here and is held, or somebody else's. Before anything below refuses the edit: with the same lists
        // asked for, everybody gives the same reason.
        let regrouped = self.regrouped(&work, &cx.fp);
        if !src.unsettled {
            // Not what was brought: whatever else hung on it was let go where it was.
            let stayed = |x: &ObjectId| !cx.fp.brought.contains(x);
            regrouped.iter().copied().filter(stayed).for_each(|x| self.store.note_asked(x));
            // By a row that was written, or by what became of something above it.
            for x in work.turned_since(&self.store).into_iter().filter(stayed) {
                match cx.fp.rows.iter().any(|r| r.0 == x) {
                    true => self.store.note_asked(x),
                    false => self.store.note_list(x),
                }
            }
        }
        // The inline blobs against what the ops introduced, with the registry after them (3.4): each one introduced,
        // and each introduced one given, except in world logic's own drafts (genesis), which no machine receives.
        crate::inline::check(work.store.registry(), tx, &tx.inline, !src.author.is_logic()).map_err(|r| (None, r))?;
        // The record ceiling (6.6, R_max; @coordinator-opus): no edit leaves a record past
        // `MAX_RECORD_BYTES`, whether an object's (a row it wrote, or one it created) or the tombstones table's (one
        // that grows it, as the shape limit refuses only edits that add shapes: an undelete that shrinks a table
        // already past it, through a path outside edits, is never refused). Other tables grow with members and
        // scripts, each under its own limits.
        let limit = crate::tree::record_limit();
        let over = |n: usize| n > limit;
        // A script's removal only makes records smaller, and may touch very many.
        let written = cx.fp.rows.iter().filter(|_| !removes).map(|&(id, _)| id);
        let mut touched: Vec<ObjectId> = written.chain(cx.fp.created.iter().copied()).collect();
        touched.sort();
        touched.dedup();
        if touched.iter().any(|&id| crate::tree::record_len(&work.store, id).is_some_and(over))
            // The tombstones table's size is a count (9.3): a merge's attempt in W takes O's verdict on it.
            || (!matches!(self.caps, Caps::Exempt)
                && !Arc::ptr_eq(&self.tombstones, &work.tombstones)
                && work.stones_past(self, &cx.fp.removed, limit))
        {
            return Err((None, Reason::TooLarge { limit: u32::try_from(limit).unwrap_or(u32::MAX) }));
        }
        // The world's limits (7.1): only an admin changes them (as governance), and never to 0 or past the ceiling, so
        // neither a guest nor a typo can wedge the world (@world-model). World logic sets them at
        // genesis.
        if work.store.registry().get(ids::LIMITS).is_some() && !work.store.same_rows(&self.store, ids::LIMITS) {
            if !src.author.is_logic() && !self.permits(src.author, perm::ADMIN) {
                return Err((None, Reason::NoPermission));
            }
            let bad =
                |l: &crate::components::Limits| l.max_shapes == 0 || l.max_shapes > crate::components::SHAPES_CEILING;
            // At most one row, as `Access` below: the first in id order is the one read (`World::shape_limit`), so a
            // second could silently override the settings root's.
            // In a part: a settings row is in every one.
            if work.store.count(ids::LIMITS) > 1 || work.store.iter::<crate::components::Limits>().any(|(_, l)| bad(l))
            {
                return Err((None, invalid()));
            }
        }
        // Who may join by address (M2, `components::Access`): only an admin changes it, as the limits, and only to a
        // level `Visibility` names, so a guest can't open the world to the Internet. The world holds at most one row,
        // so a second can't silently override the settings root's (@design-reviewer's L2 on 387d0ab1). The logic
        // author passes only because it is world logic at genesis (presets' drafts): `MemberKey::LOGIC` is the
        // all-zero key, a small-order point `verify_strict` refuses, so no member's or script's entry can carry it
        // (@design-reviewer's L1).
        if work.store.registry().get(ids::ACCESS).is_some() && !work.store.same_rows(&self.store, ids::ACCESS) {
            if !src.author.is_logic() && !self.permits(src.author, perm::ADMIN) {
                return Err((None, Reason::NoPermission));
            }
            let bad = |a: &crate::components::Access| !a.valid();
            // In a part: a settings row is in every one.
            if work.store.count(ids::ACCESS) > 1 || work.store.iter::<crate::components::Access>().any(|(_, a)| bad(a))
            {
                return Err((None, invalid()));
            }
        }
        // How far things are there (`components::SimRange`): an admin's to change, and only on the object with the settings.
        if work.store.registry().get(ids::SIM_RANGE).is_some() && !work.store.same_rows(&self.store, ids::SIM_RANGE) {
            if !src.author.is_logic() && !self.permits(src.author, perm::ADMIN) {
                return Err((None, Reason::NoPermission));
            }
            let at = work.settings_object();
            let good = |(id, r): (ObjectId, &crate::components::SimRange)| Some(id) == at && r.valid();
            // In a part: everybody has the object with the settings, and one that isn't here was asked about at its own edit.
            if !work.store.iter::<crate::components::SimRange>().all(good) {
                return Err((None, invalid()));
            }
            // No domain that has ranges can be without them: what is far from somebody may be old. No limit is another thing, everybody everywhere.
            let whole = pe_seams::presence::Reach::Everything;
            if (self.in_parts() || self.sim_range() != whole) && work.sim_range() == whole {
                return Err((None, invalid()));
            }
        }
        // The hold on the scripts (`components::ScriptsHeld`): an admin's edit takes it off, and none puts it on.
        if work.store.registry().get(ids::SCRIPTS_HELD).is_some()
            && !src.author.is_logic()
            && !work.store.same_rows(&self.store, ids::SCRIPTS_HELD)
        {
            if !self.permits(src.author, perm::ADMIN) {
                return Err((None, Reason::NoPermission));
            }
            if work.scripts_held().is_some() {
                return Err((None, invalid()));
            }
        }
        // The invited list (the Private item, `components::Invited`) changes only by its operations, applied in order
        // (an admin's `Invite` and `Uninvite` inputs, the seeding below, a removal for cause), never by an edit's write
        // of the row, which would lose a crossing invite or bring back a key just removed (@fable-reviewer's 1).
        if work.store.registry().get(ids::INVITED).is_some()
            && !src.author.is_logic()
            && !work.store.same_rows(&self.store, ids::INVITED)
        {
            return Err((None, invalid()));
        }
        // Making the domain invite only puts every member of this frame on the invited list, in the apply, so every
        // replica seeds the same set and a join landing between the admin's composing and this frame isn't missed
        // (@engine-architect's 1). One to friends puts only its author there: once they leave, whoever stays need not
        // have added them, and would refuse them their own domain (@design-reviewer). Nobody else, or every stranger
        // here as an open domain is narrowed could come back for good. Any other change keeps the list as it is.
        use crate::components::Who;
        let who = work.who();
        if who != self.who() && who != Who::Anyone {
            // World logic's own key (a preset's genesis) is never a player's, so it is never invited.
            let joins = |k: &MemberKey| *k != MemberKey::LOGIC && (who == Who::Invited || *k == src.author);
            let members: Vec<MemberKey> = self.members.keys().copied().filter(joins).collect();
            for &k in &members {
                self.note_table(crate::putback::Read::Member(k));
            }
            // The list holds more keys than a session holds members, so a seeding finds room unless the list was
            // already nearly full; then the members that fit go on (the rest need an admin's room first).
            let had = work.invited();
            let _ = work.add_invited(members);
            if let Some(at) = work.settings_object().filter(|_| work.invited() != had) {
                cx.fp.rows.push((at, ids::INVITED));
            }
        }
        // The world's shape limit (7.1; 7.6 step 5), on the state after every op: never past `shape_limit` by an edit
        // that adds shapes. An edit that adds none (a delete, a colour, a move) passes even past it.
        // The limit is the world's after the edit (`shape_limit`), so one edit may raise it and add shapes together.
        // A merge's re-apply in W takes O's verdict on the cap instead ([`Caps`], `crate::putback`).
        // Where it goes by cell ([`World::limits_by_cell`]), it is for each one the edit adds a shape in. Then the count of
        // all that is here only says whether any can be past it.
        // In a part: fewer than there are, unless the limit goes by cell.
        let (had, count, max) = (self.store.count(ids::COLLIDER), work.store.count(ids::COLLIDER), work.shape_limit());
        let n = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        let mut full = (count > max && count > had).then(|| Reason::TooManyShapes { limit: n(max), count: n(count) });
        if self.limits_by_cell() && full.is_some() {
            let wrote =
                cx.fp.rows.iter().filter(|r| r.1 == ids::COLLIDER).map(|r| r.0).chain(cx.created.iter().copied());
            full = work.overfull_cell(self, wrote, max).map(|(had, now)| Reason::TooManyShapesHere {
                limit: n(max),
                had: n(had),
                adds: n(now.saturating_sub(had)),
            });
        }
        match &self.caps {
            Caps::Judge => {
                if let Some(reason) = full {
                    return Err((None, reason));
                }
            }
            Caps::Exempt => {}
            Caps::Refuse(reason) => return Err((None, reason.clone())),
        }
        // How large things may be where everybody has only a part of the world (3.5). As above, a merge's re-apply takes the
        // verdict O gave: what else touched the thing there may have made it larger.
        if matches!(self.caps, Caps::Judge)
            && let Some((object, limit)) = self.outgrows(&work, &cx.fp)
        {
            return Err((None, Reason::TooWide { object, limit }));
        }
        // What guests made (7.8a): the new objects are marked, and the counts follow. The limits are counts too, so a
        // merge's re-apply takes O's verdict on them.
        if !cx.others {
            work.mark_made(&cx.created);
            cx.fp.rows.extend(cx.created.iter().filter(|&&id| work.store.exists(id)).map(|&id| (id, ids::MADE)));
        }
        work.settle_made(self, &cx.fp);
        if !cx.others
            && matches!(self.caps, Caps::Judge)
            && let Some(reason) = work.past_guest_limit(self, src.author, &cx.fp)
        {
            return Err((None, reason));
        }
        // Templates (`crate::templates`): an edit that makes a held object inert or live is refused, as an edit of a
        // held object's parent is (7.2); the first such claim in object order names the holder.
        // While recording, every held object whose state changes is noted, not only the first (a scan's range).
        // Only an edit that wrote or removed a `Name` or `Folder` row, moved, deleted or restored something can change
        // whether an object is inert; any other skips the scan, which reads nothing then (@design-reviewer's M1: else
        // every edit's read set holds every held object's chain and root name).
        let may_regroup = !cx.fp.reparented.is_empty()
            || !cx.fp.removed.is_empty()
            || !cx.fp.created.is_empty()
            || cx.fp.rows.iter().any(|&(_, c)| c == ids::NAME || c == ids::FOLDER || c == ids::ACTIVE);
        // In a part of a world, only what hangs below something that this edit moved, regrouped or switched counts as read, or one
        // held thing that is a guess would make a guess of every edit there is (@design-reviewer).
        let turned = if may_regroup { self.turned_by(&work, &cx.fp) } else { None };
        let concerns = |x: ObjectId| turned.as_ref().is_none_or(|t| t.contains(&x));
        // Whether somebody holds one of those may be a guess itself.
        turned.iter().flatten().filter(|&x| self.open.things.contains_key(x)).for_each(|&x| self.note_claim(x));
        let mut first = None;
        // In a part: those of what is here, and what else hangs below is asked for by its list.
        for (&held, c) in self.claims.iter().filter(|(x, _)| may_regroup && concerns(**x)) {
            if work.store.exists(held) && self.inert(held) != work.inert(held) {
                self.note_claim(held);
                first.get_or_insert(c.member);
                if !self.store.recording() {
                    break;
                }
            }
        }
        if let Some(by) = first {
            return Err((None, Reason::Held { by }));
        }
        // Something held that this edit switches off (`crate::switch`) is as if deleted (7.5): refused if anyone but the
        // author holds it, and out of the author's own hand. Only a switch that was written, or a move below one, does that to
        // an object that was there before. Any other edit skips this, and its read set holds no hand or player
        // (@design-reviewer: else a put-back of a new box could bring a player back who has left).
        let may_go_off = !cx.fp.reparented.is_empty() || cx.fp.rows.iter().any(|&(_, c)| c == ids::ACTIVE);
        // In a part: nothing here goes off by an `Active` that isn't here. What of others does is asked for below.
        if may_go_off && (work.store.count(ids::ACTIVE) > 0 || self.store.recording()) {
            let mut let_go = Vec::new();
            for (&held, c) in self.claims.iter().filter(|(x, _)| concerns(**x)) {
                if work.store.exists(held) && !self.off(held) && work.off(held) {
                    self.note_claim(held);
                    if c.member != src.author {
                        return Err((None, Reason::Held { by: c.member }));
                    }
                    let_go.push(held);
                }
            }
            if !let_go.is_empty() {
                Arc::make_mut(&mut work.claims).retain(|o, _| !let_go.contains(o));
            }
            // Nor does it take a hand or a player's body with it, however far down, as a delete doesn't. There is a handful
            // of them for each player.
            // In a part: as above.
            let hands = work.store.iter::<Hand>().map(|(id, _)| (id, ids::HAND));
            let bodies = work.store.iter::<Player>().map(|(id, _)| (id, ids::PLAYER));
            for (id, c) in hands.chain(bodies).filter(|(x, _)| concerns(*x)) {
                if self.store.exists(id) && !self.off(id) && work.off(id) {
                    return Err((None, invalid_field(c, u32::MAX)));
                }
            }
        }
        // Nor does an edit without the right to change what others made take anything that isn't the author's out of play,
        // as a delete doesn't (7.8a): by a switch, a folder's row or name, or a move below either.
        if !cx.others && may_regroup {
            let marks = |c| [ids::NAME, ids::FOLDER, ids::ACTIVE].contains(&c);
            let marked = cx.fp.rows.iter().filter(|&&(_, c)| marks(c)).map(|&(id, _)| id);
            let from = cx.fp.reparented.iter().map(|&(id, _)| id).chain(marked);
            if let Some(object) = work.others_out_of_play(self, src.author, from) {
                return Err((None, Reason::NotYours { object, maker: work.store.node(object).creator }));
            }
        }
        // A song that went off stays where it had got to, and one that came on goes on from there. A script starts afresh.
        if may_regroup {
            // While recording, a switch that another edit may put above what this one moved or made is looked at, though
            // the world has none.
            if self.store.recording() {
                for &id in cx.fp.reparented.iter().map(|(id, _)| id).chain(&cx.fp.created) {
                    let _ = (self.off(id), work.off(id));
                }
            }
            cx.fp.rows.extend(work.settle_switched(&self.store, cx.frame));
        }
        cx.fp.regrouped = regrouped;
        if !src.unsettled {
            work.settle_apart(&self.store);
        }
        // The marks are in the log: they are part of what this did.
        let created: std::collections::BTreeSet<ObjectId> = cx.fp.created.iter().copied().collect();
        cx.fp.touched = work.store.take_node_log().into_iter().filter(|id| !created.contains(id)).collect();
        *self = work;
        // An applied edit's inline blobs go into the machine's store, on every machine that applies it (3.4). A
        // refused one stores nothing.
        for b in &tx.inline {
            self.blobs().put(b);
        }
        // An applied commit's source goes into the machine's store, on every machine that applies it, so each can
        // build the version (5.3; @coordinator-opus). A refused edit stores nothing; what a rollback,
        // or a dry run on the author's machine, leaves behind is store garbage, pruned with the store.
        if let Some(c) = commit
            && let Some((.., archive)) = tx.ops[c].commits()
        {
            self.blobs().put(archive);
        }
        let inverse = Transaction {
            actor: tx.actor.clone(),
            label: None,
            preconditions: cx
                .undo_pre
                .iter()
                .map(|(&(id, component), &is)| Precondition::Version { id, component, instance: 0, is })
                .collect(),
            ops: cx.undo.into_iter().rev().collect(),
            blobs: Vec::new(),
            inline: Vec::new(),
        };
        // The inverse carries the bytes of the inline-class blobs its ops restore, from this machine's store (3.4).
        let mut inverse = inverse;
        let mut restored: Vec<Vec<u8>> = crate::inline::introduced(self.store.registry(), &inverse)
            .iter()
            .filter_map(|r| self.blobs().get(r).map(|b| b.to_vec()))
            .collect();
        restored.sort_by_key(|b| crate::components::BlobRef::of(b).hash);
        inverse.inline = restored;
        let outcome = Outcome::Applied {
            created: cx.created,
            overwrote: cx.overwrote,
            notes: cx.notes,
            inverse: Some(bytes::Bytes::from(inverse.encode())),
        };
        Ok((outcome, cx.fp))
    }

    /// The place the op gives: the author's own between two others, or the next at the end, which follows from the entry
    /// alone (3.3). One of a later step than the entry's would stay behind whatever comes until then, so it is refused.
    fn place_for(&self, cx: &mut Cx, given: Option<Place>) -> Result<Place, Reason> {
        let step = self.steps_before().saturating_add(cx.frame.0);
        match given {
            Some(p) if p == Place::NONE || p.step() > step => Err(invalid()),
            Some(p) => Ok(p),
            None => {
                cx.places += 1;
                Ok(Place::last(step, cx.author.0[0], cx.seq, cx.places - 1))
            }
        }
    }

    /// [`pe_sim::Node::made`] of what the entry makes.
    fn made_now(&self, cx: &Cx) -> u32 {
        pe_sim::Node::made_at(self.steps_before().saturating_add(cx.frame.0))
    }

    // ---- preconditions -------------------------------------------------------------------------------------------

    /// Why `id` cannot be used: deleted (with a live tombstone) or unknown.
    fn missing(&self, id: ObjectId) -> Reason {
        match self.tombstone(id) {
            Some(t) => Reason::Deleted { object: id, by: t.by },
            None => Reason::Unknown(id),
        }
    }

    fn check(&self, i: u32, p: &Precondition) -> Result<(), Reason> {
        let stale = |current: Version| Reason::Stale { precondition: i, current, winner: current.entry };
        match *p {
            Precondition::Exists(id) => {
                if !self.store.exists(id) {
                    return Err(self.missing(id));
                }
            }
            Precondition::Absent(id) => {
                if self.store.exists(id) {
                    return Err(Reason::Exists(id));
                }
            }
            Precondition::ObjectVersion { id, is } => {
                if !self.store.exists(id) {
                    return Err(self.missing(id));
                }
                let current = node_version(&self.store.node(id));
                if current != is {
                    return Err(stale(current));
                }
            }
            Precondition::Children { id, is } => {
                if !self.store.exists(id) {
                    return Err(self.missing(id));
                }
                // Asked for by name: it counts though the edit deletes `id`, which puts its list aside.
                self.store.note_asked(id);
                // No single edit is the winner, as for a copy whose size is another now.
                if self.store.children_mark(id) != is {
                    return Err(stale(GENESIS));
                }
            }
            Precondition::Version { id, component, instance, is } => {
                if !self.store.exists(id) {
                    return Err(self.missing(id));
                }
                let current = self.current_row_version(id, component, instance);
                if current != is {
                    return Err(stale(current));
                }
            }
            // A `BodyState` row is as of the last cut this machine wrote, so its bytes are no ground for a verdict that
            // must be every machine's (7.3): refused whatever the row holds, or whether there is one.
            Precondition::Content { component: ids::BODY_STATE, .. } => return Err(invalid()),
            Precondition::Content { id, component, instance, hash } => {
                if !self.store.exists(id) {
                    return Err(self.missing(id));
                }
                let same =
                    instance == 0 && self.store.get_raw(component, id).is_some_and(|row| content_hash(row) == hash);
                if !same {
                    return Err(stale(self.current_row_version(id, component, instance)));
                }
            }
        }
        Ok(())
    }

    /// A row's edit version; [`GENESIS`] if the row does not exist (or the instance is not 0, which M1 never has).
    fn current_row_version(&self, id: ObjectId, c: ComponentId, instance: u16) -> Version {
        if instance != 0 {
            return GENESIS;
        }
        self.store.row_version(c, id).map_or(GENESIS, from_row_version)
    }

    // ---- ops -----------------------------------------------------------------------------------------------------

    fn resolve(&self, cx: &Cx, t: Target) -> Result<Res, Reason> {
        let id = match t {
            Target::Root => return Ok(Res::Root),
            Target::Existing(id) => id,
            Target::New(k) => *cx.new.get(&k).ok_or_else(invalid)?,
        };
        if self.store.exists(id) {
            return Ok(Res::Live(id));
        }
        match self.tombstone(id) {
            Some(t) => Ok(Res::Gone { id, by: t.by }),
            None => Err(Reason::Unknown(id)),
        }
    }

    /// A target that must be a live object (`SetRow`, `SetField`, `RemoveRow`, the moved object of `Reparent`).
    fn live(&self, cx: &Cx, t: Target) -> Result<ObjectId, Reason> {
        match self.resolve(cx, t)? {
            Res::Live(id) => Ok(id),
            Res::Gone { id, by } => Err(Reason::Deleted { object: id, by }),
            Res::Root => Err(invalid()),
        }
    }

    /// Whether the author may change object `id` (7.8a).
    fn theirs(&self, cx: &Cx, id: ObjectId) -> Result<(), Reason> {
        if cx.others { Ok(()) } else { made_by(cx.author, id, self.store.node(id).creator) }
    }

    /// Whether writing `bytes` as row `c` of `id` only starts, stops or winds what plays there: using it, as a press of a
    /// button is, so every member may do it on anyone's object, without `EDIT` too (7.8a). The row must be there, and keep everything
    /// but its position and whether it plays; the anchor is the world's own at every write.
    fn only_plays(&self, id: ObjectId, c: ComponentId, bytes: &[u8]) -> bool {
        if c != ids::PLAYBACK {
            return false;
        }
        let (Some(was), Some(p)) = (self.store.get::<Playback>(id), read_pod::<Playback>(bytes)) else { return false };
        p == Playback { position: p.position, anchor: p.anchor, playing: p.playing, ..*was }
    }

    /// Whether the author may put something under `parent` (7.8a): at the top, under what is theirs, or under what world
    /// logic made, such as the folder new things go in.
    fn their_place(&self, cx: &Cx, parent: Option<ObjectId>) -> Result<(), Reason> {
        match parent {
            Some(p) if !cx.others => {
                let maker = self.store.node(p).creator;
                if maker.is_logic() { Ok(()) } else { made_by(cx.author, p, maker) }
            }
            _ => Ok(()),
        }
    }

    /// Whether the author may change script `asset`, or add one if there is none yet (7.8a): with [`perm::SCRIPT`], and
    /// one that is there only if its version is theirs or with [`perm::OTHERS`].
    fn their_script(&self, cx: &Cx, asset: &AssetId) -> Result<(), Reason> {
        let theirs = || match self.author_of(asset) {
            Some(by) => by.key == cx.author,
            None => self.pending_of(asset).is_none_or(|p| p.by.key == cx.author),
        };
        if cx.scripts && (cx.others || theirs()) { Ok(()) } else { Err(Reason::NoPermission) }
    }

    fn op(&mut self, cx: &mut Cx, i: u32, op: &Op) -> Result<(), Reason> {
        match op {
            Op::Create { new, parent, index, rows } => self.op_create(cx, i, *new, *parent, *index, rows),
            Op::Delete { id } => self.op_delete(cx, *id),
            Op::SetRow { id, row } => {
                let id = self.live(cx, *id)?;
                if row.component == ids::SIM_RANGE {
                    crate::components::register_sim_range(&mut self.store);
                }
                self.write_row(cx, i, id, row.component, row.instance, &row.bytes, false)
            }
            Op::SetField { id, component, instance, field, value } => {
                let id = self.live(cx, *id)?;
                self.set_field(cx, i, id, *component, *instance, *field, value, crate::edit::Scope::ByMode)
            }
            Op::SetFieldIn { id, component, instance, field, value, scope } => {
                let id = self.live(cx, *id)?;
                self.set_field(cx, i, id, *component, *instance, *field, value, *scope)
            }
            Op::SetLink { id, component, instance, field, element, to } => {
                let id = self.live(cx, *id)?;
                self.op_set_link(cx, i, id, *component, *instance, *field, *element, *to)
            }
            Op::SetAsset { id, component, instance, field, to } => {
                let id = self.live(cx, *id)?;
                let desc = self.store.registry().get(*component).ok_or_else(invalid)?;
                let takes = desc.fields().get(usize::from(*field)).and_then(|f| f.link);
                let asset = match *to {
                    AssetTarget::Existing(a) => Some(a),
                    AssetTarget::New(k) => Some(asset_created(cx.line, cx.author, cx.chain, cx.seq, k))
                        .filter(|a| cx.script.is_some_and(|(s, _)| s == *a)),
                };
                let asset = asset.filter(|_| takes == Some(pe_sim::LinkType::Shader));
                let asset = asset.ok_or_else(|| invalid_field(*component, u32::from(*field)))?;
                self.set_field(cx, i, id, *component, *instance, *field, &asset, crate::edit::Scope::ByMode)
            }
            Op::RestoreFeed { id, component, field, member, row } => {
                self.op_restore_feed(cx, *id, *component, *field, *member, row.as_ref())
            }
            Op::RemoveRow { id, component, instance, tag } => {
                let id = self.live(cx, *id)?;
                self.theirs(cx, id)?;
                self.op_remove_row(cx, i, id, *component, *instance, *tag)
            }
            Op::Reparent { id, parent, index, keep_world } => {
                let id = self.live(cx, *id)?;
                self.theirs(cx, id)?;
                self.op_reparent(cx, i, id, *parent, *index, *keep_world)
            }
            Op::Copy { source, new, parent, index, size, of } => {
                self.op_copy(cx, i, *source, *new, *parent, *index, (*size, *of))
            }
            Op::Undelete { id } => self.op_undelete(cx, i, *id),
            Op::Bring { id, parent, index, creator, made, rows } => {
                self.op_bring(cx, i, *id, *parent, *index, (*creator, *made), rows)
            }
            Op::SetFieldMode { id, component, field, mode } => {
                let id = self.live(cx, *id)?;
                self.theirs(cx, id)?;
                self.op_set_field_mode(cx, id, *component, *field, *mode)
            }
            Op::SetCycleBreak { script, system, component, field, pin } => {
                self.their_script(cx, script)?;
                self.op_set_cycle_break(cx, *script, system, *component, field.as_deref(), *pin)
            }
            Op::Register { components, modes } => {
                let (asset, v) = cx.script.ok_or_else(invalid)?;
                // The codec held the rest.
                if !crate::script::declared_fit(components, modes) {
                    return Err(invalid());
                }
                self.register_script(&asset, &v, components, crate::script::Kind::Shared)?;
                cx.registered = Some(components.clone());
                cx.declared = modes.clone();
                Ok(())
            }
            Op::CommitScript { base, source, toolchain, sdk, author_module, activate_at, local, .. } => {
                let row = ModuleRow {
                    version: version(cx.entry, i),
                    source: *source,
                    toolchain: *toolchain,
                    sdk: *sdk,
                    author_module: *author_module,
                    components: Vec::new(),
                    activate_at: Frame(*activate_at),
                    faulted: None,
                    // Not the row's: its start sets them, never the commit (logic.md 3.5).
                    born: 0,
                    changed: 0,
                    local: *local,
                    by: crate::script::Author { key: cx.author, guest: !cx.others },
                };
                let (asset, _) = cx.script.ok_or_else(invalid)?;
                self.their_script(cx, &asset)?;
                self.op_commit(cx, i, asset, *base, row)
            }
            Op::RemoveScript { script, base } => self.op_remove_script(cx, i, *script, *base),
            Op::CommitShader { base, source, archive, .. } => self.op_commit_shader(cx, i, *base, *source, archive),
            Op::AttestBuild { script, version, module } => self.op_attest(cx, *script, *version, *module),
            Op::BuildFailed { script, version, reason, module, .. } => {
                self.op_build_failed(cx, *script, *version, *reason, *module)
            }
        }
    }

    /// `AttestBuild` (logic.md 6.2a; 7.9): counts the author's attestation on the asset's pending commit. `Stale` if
    /// no commit is pending at that version (none, another V, activated or voided); `Invalid` for a non-voter, a
    /// voter's second attestation, or a module other than the registered `author_module`. A refused one changes
    /// nothing, and its signed entry stays in the log as the evidence. It supersedes the voter's own `BuildFailed`.
    fn op_attest(&mut self, cx: &mut Cx, script: AssetId, v: Hash, module: Hash) -> Result<(), Reason> {
        let stale = |current: Version| Reason::Stale { precondition: OWN_CHECK, current, winner: current.entry };
        let current = self.module_of(&script).map_or(Version { entry: EntryRef(Hash::ZERO), op: 0 }, |m| m.version);
        let p = match self.pending_of(&script) {
            Some(p) if p.void.is_none() && p.v() == v => p,
            Some(p) if p.void.is_none() => return Err(stale(p.version)),
            _ => return Err(stale(current)),
        };
        let counted = p.attested.iter().any(|(k, _)| *k == cx.author);
        if !p.voters.contains(&cx.author) || counted || module != p.author_module {
            return Err(invalid());
        }
        let p = Arc::make_mut(&mut self.pending).get_mut(&script).expect("present");
        p.failed.retain(|(k, _, _)| *k != cx.author);
        let at = p.attested.partition_point(|(k, _)| k.0 < cx.author.0);
        p.attested.insert(at, (cx.author, cx.frame));
        Ok(())
    }

    /// `BuildFailed` (logic.md 6.2a item 2; 7.9): a voter's statement that its build of version `v` failed, after its
    /// local retries. On the pending commit at `v` it is counted, one per voter, against the quorum (the shared void
    /// rule at this frame's end); `Invalid` for a non-voter, a second failure, or a failure after the voter's counted
    /// attestation. For the asset's current version it is a record only, the log's statement that this member split
    /// off (6.2 step 3), and changes nothing; `Invalid` from a non-member. Otherwise `Stale`, as for `AttestBuild`:
    /// nothing changes a void. The hashes ride in the entry as evidence; the world keeps the reason. The evidence must
    /// agree with itself: `module` is present exactly for a `Mismatch`, the hash it built, which is not the one it
    /// failed to match; anything else is `Invalid` (@chunks-reviewer's L1).
    fn op_build_failed(
        &mut self,
        cx: &mut Cx,
        script: AssetId,
        v: Hash,
        why: BuildFailure,
        module: Option<Hash>,
    ) -> Result<(), Reason> {
        let stale = |current: Version| Reason::Stale { precondition: OWN_CHECK, current, winner: current.entry };
        if module.is_some() != (why == BuildFailure::Mismatch) {
            return Err(invalid());
        }
        let row = self.module_of(&script);
        let matched = |against: Hash| module == Some(against);
        let current = row.map_or(Version { entry: EntryRef(Hash::ZERO), op: 0 }, |m| m.version);
        match self.pending_of(&script) {
            Some(p) if p.void.is_none() && p.v() == v => {
                let refused = !p.voters.contains(&cx.author) || p.has_attested(&cx.author) || p.has_failed(&cx.author);
                if refused || matched(p.author_module) {
                    return Err(invalid());
                }
                let p = Arc::make_mut(&mut self.pending).get_mut(&script).expect("present");
                let at = p.failed.partition_point(|(k, _, _)| k.0 < cx.author.0);
                p.failed.insert(at, (cx.author, cx.frame, why));
                Ok(())
            }
            _ if row.is_some_and(|m| m.v() == v) => {
                let m = row.expect("checked");
                // Nobody splits off over a local script, so there is nothing to record (logic.md 7.5).
                if m.local {
                    return Err(invalid());
                }
                if self.members.contains_key(&cx.author) && !matched(m.author_module) { Ok(()) } else { Err(invalid()) }
            }
            Some(p) if p.void.is_none() => Err(stale(p.version)),
            _ => Err(stale(current)),
        }
    }

    /// Activations and voids at the end of `frame` (logic.md 6.2a), in asset order: a pending commit a quorum has
    /// attested activates (its re-key, re-checked, and its row); otherwise one whose deadline is `frame` is voided.
    /// Activation is tested first, so a quorum completed at the deadline activates.
    fn end_scripts(&mut self, frame: Frame) -> FrameEnd {
        // A local version took effect in its commit's own entry (logic.md 7.5); it is reported here with the rest.
        // So is a commit that a removal took with its script, so that its author hears of it (7.9a).
        let mut out = FrameEnd {
            activated: std::mem::take(&mut self.local_commits),
            voided: std::mem::take(&mut self.removed_commits),
        };
        let own = self.end_due(frame, |_, _| true);
        out.activated.extend(own.activated);
        out.voided.extend(own.voided);
        out
    }

    /// Activates or voids each pending commit that is `of` those meant and whose time has come, in asset order.
    fn end_due(&mut self, frame: Frame, of: impl Fn(&AssetId, &PendingCommit) -> bool) -> FrameEnd {
        let mut out = FrameEnd::default();
        let due: Vec<AssetId> = self
            .pending
            .iter()
            .filter(|(a, p)| {
                p.void.is_none()
                    && of(a, p)
                    && (p.attested_by_quorum()
                        || p.quorum_unreachable(|k| self.members.contains_key(k))
                        || frame >= p.deadline)
            })
            .map(|(a, _)| *a)
            .collect();
        for a in due {
            let p = self.pending[&a].clone();
            // Activation first, then the shared void rule, then the deadline (logic.md 6.2a).
            let done = if p.attested_by_quorum() {
                self.activate(a, &p, frame)
            } else if p.quorum_unreachable(|k| self.members.contains_key(k)) {
                Err((VoidKind::QuorumUnreachable, None))
            } else {
                Err((VoidKind::Unattested, None))
            };
            match done {
                Ok(report) => {
                    Arc::make_mut(&mut self.pending).remove(&a);
                    out.activated.push((a, p.version, report));
                }
                Err((kind, blocked)) => {
                    let v = Voided { asset: a, version: p.version, kind, blocked, failed: p.failures() };
                    self.void(frame, v, &mut out);
                }
            }
        }
        out
    }

    /// Voids the pending commit that `v` names at the end of `frame`, and reports it in `out`.
    fn void(&mut self, frame: Frame, v: Voided, out: &mut FrameEnd) {
        Arc::make_mut(&mut self.pending).get_mut(&v.asset).expect("present").void = Some((frame, v.kind));
        self.drop_unused_idle(&v.asset);
        out.voided.push(v);
    }

    /// Makes `p` asset `a`'s current version at the end of `frame` (`F`): the re-key of 7.9, judged again now for
    /// its author, then the row, which runs from `frame + 1`. All or nothing: an author who may no longer change it,
    /// or a re-key that is now blocked or too large, voids the commit instead; a block names its objects.
    fn activate(&mut self, a: AssetId, p: &PendingCommit, frame: Frame) -> ActivationResult {
        // An author who has lost a right that the commit took (`their_script`): their pending code stops too.
        // The idle entry a first version makes for itself is theirs too.
        let theirs = self.author_of(&a).is_none_or(|by| by.key == p.author);
        let rights = perm::EDIT | perm::SCRIPT | if theirs { 0 } else { perm::OTHERS };
        if !self.permits(p.author, rights) {
            return Err((VoidKind::AuthorRevokedAtActivation, None));
        }
        self.make_current(a, p, frame)
    }

    /// [`World::activate`], without asking whether the author may.
    fn make_current(&mut self, a: AssetId, p: &PendingCommit, frame: Frame) -> ActivationResult {
        let (report, _, _) = self.move_to_version(&a, p.v(), &p.components, &p.modes, p.author, p.version)?;
        let activate_at = Frame(frame.0 + 1);
        let crate::script::Ran { born, changed } = self.start_of(&a, p.v(), activate_at);
        let row = ModuleRow {
            version: p.version,
            source: p.source,
            toolchain: p.toolchain,
            sdk: p.sdk,
            author_module: p.author_module,
            components: p.components.clone(),
            activate_at,
            faulted: None,
            born,
            changed,
            local: false,
            by: p.by,
        };
        self.start_version(a, row);
        Ok(report)
    }

    /// The age of asset `a` (logic.md 3.5) and when it changed, in the domain's steps, if its version with source hash `v`
    /// first runs at frame `at`: born at its first run ever, then carried forward, never taken from a commit. It changes
    /// with each version, except that a saved script started again from the same source goes on as it was.
    fn start_of(&self, a: &AssetId, v: Hash, at: Frame) -> crate::script::Ran {
        let now = self.steps_before.saturating_add(at.0);
        if let Some(m) = self.module_of(a) {
            return crate::script::Ran { born: m.born, changed: now };
        }
        match self.idle_of(a).and_then(|i| Some((i.v(), i.ran?))) {
            Some((had, ran)) if had == v => ran,
            Some((_, ran)) => crate::script::Ran { born: ran.born, changed: now },
            None => crate::script::Ran { born: now, changed: now },
        }
    }

    /// Writes `row` as asset `a`'s current version, whose idle entry goes.
    fn start_version(&mut self, a: AssetId, row: ModuleRow) {
        Arc::make_mut(&mut self.modules).insert(a, row);
        if self.idle.contains_key(&a) {
            Arc::make_mut(&mut self.idle).remove(&a);
        }
    }

    /// Moves asset `a`'s rows from its current version, or its idle entry, to the one with source hash `v` (7.9), whose
    /// `components` are registered: the re-key, the per-player tables and the cycle pins; or only the declared modes when the source is
    /// the same or `a` has no version yet. All or nothing.
    /// The modules row is the caller's.
    fn move_to_version(
        &mut self,
        a: &AssetId,
        v: Hash,
        components: &[ComponentId],
        modes: &[crate::per_player::Declared],
        author: MemberKey,
        version: Version,
    ) -> Result<Moved, (VoidKind, Option<Blocked>)> {
        let (had, old_components) = self.data_of(a).map_or((None, Vec::new()), |(v, c)| (Some(v), c));
        if had.is_some_and(|had| had != v) {
            let reg = self.store.registry();
            let new: Option<Vec<_>> = components.iter().map(|c| reg.get(*c).cloned()).collect();
            // Unreachable: the commit registered every one of them, and registered ids are never removed.
            debug_assert!(new.is_some(), "a commit's components are registered");
            let new = new.ok_or((VoidKind::RekeyBlockedAtActivation, None))?;
            let (r, moves) = self.rekey_plan(&old_components, &new, modes, author, None);
            match self.judge_rekey(&r) {
                Ok(()) => {}
                Err(Reason::TooLarge { .. }) => return Err((VoidKind::RekeyTooLarge, None)),
                Err(_) => return Err((VoidKind::RekeyBlockedAtActivation, Some(Blocked::of(&r.blocked)))),
            }
            // Unreachable once the plan has passed: its moves name rows it just read. Mapped to a void, not a panic,
            // but debug builds flag it so a future failure is not taken for a block.
            let mut rows: Vec<_> = moves.iter().flat_map(crate::script::Move::rows).collect();
            let mut live: BTreeSet<ObjectId> = moves.iter().filter_map(crate::script::Move::live).collect();
            let mut w = self.clone();
            for o in w.relist_off(&old_components, &new, None) {
                w.touch(o, version);
                rows.push((o, ids::ACTIVE));
                live.insert(o);
            }
            // As they were: `self` hasn't changed yet.
            let was = live.into_iter().map(|o| (o, node_version(&self.store.node(o)))).collect();
            let moved = w.apply_rekey(moves, version.entry, version.op);
            debug_assert!(moved.is_ok(), "a planned re-key applies: {moved:?}");
            moved.map_err(|_| (VoidKind::RekeyBlockedAtActivation, None))?;
            // The per-player tables move with the rows (logic.md 7.4), in the same step, and the new version's
            // declared modes become its components' component-wide rows.
            let (pp, _) = self.rekey_per_player(&old_components, &new, modes, None);
            w.apply_per_player_rekey(pp);
            // The cycle pins move with the components too, so a player's pin outlives the commit (logic.md 3.5).
            let (pins, _) = self.rekey_pins(&old_components, &new);
            if *w.cycle_pins != pins {
                w.cycle_pins = Arc::new(pins);
            }
            // An object may have lost the only thing it had, or got one.
            w.settle_apart(&self.store);
            *self = w;
            Ok((Some(r), rows, was))
        } else {
            // A first version, or the same source again: no row moves, and the declared modes replace the
            // component-wide rows the asset's components had (the same ones, for the same source).
            self.set_declared(&old_components, modes);
            Ok((None, Vec::new(), Vec::new()))
        }
    }

    /// [`World::script_room`], or O's verdict on it ([`Caps`]).
    fn judge_script_room(&self, a: Option<&AssetId>, by: crate::script::Author) -> Result<(), Reason> {
        use pe_seams::GuestLimit::Scripts;
        match &self.caps {
            Caps::Judge => self.script_room(a, by),
            Caps::Refuse(r @ (Reason::TooManyScripts { .. } | Reason::GuestLimit { which: Scripts, .. })) => {
                Err(r.clone())
            }
            _ => Ok(()),
        }
    }

    /// Whether a commit may move what `r` says, or O's verdict on it ([`Caps`]): B's rows in W, on objects that O may not even
    /// have, never change what became of the others' commit.
    fn judge_rekey(&self, r: &RekeyReport) -> Result<(), Reason> {
        match &self.caps {
            Caps::Judge if r.rows > MAX_REKEY_ROWS => Err(Reason::TooLarge { limit: MAX_REKEY_ROWS }),
            // The first 16 blocking objects in id order, and how many more (S2 v1.6).
            Caps::Judge if !r.blocked.is_empty() => Err(rekey_blocked(&r.blocked)),
            Caps::Refuse(o @ (Reason::RekeyBlocked { .. } | Reason::TooLarge { limit: MAX_REKEY_ROWS })) => {
                Err(o.clone())
            }
            _ => Ok(()),
        }
    }

    /// Who has to build a new version of a script by `author` (logic.md 6.2a item 1), in key order: every member, but where only
    /// what is near somebody runs, not who hasn't been anywhere since they were let in ([`Presences::known`]). Such a one may
    /// never come in, and the others would wait for a build of theirs. Who was here and isn't heard any more counts on, or both
    /// sides of a cut could start a version of their own.
    ///
    /// Of a newcomer who was let in just before a cut, the other side may know that they are here. So only as many are left out
    /// as still leave no room for a quorum there: as many as answer here, and a quorum of all, are more than there are.
    ///
    /// [`Presences::known`]: pe_seams::presence::Presences::known
    fn script_voters(&self, author: &MemberKey) -> Vec<MemberKey> {
        let mut voters: Vec<MemberKey> = self.members.keys().copied().collect();
        if !self.has_ranges() {
            return voters;
        }
        let (all, all_of_them) = (voters.len(), crate::script::quorum(voters.len()));
        let at = &self.present.at;
        for k in self.members.keys().filter(|k| *k != author && !at.known(k)) {
            if crate::script::quorum(voters.len() - 1) + all_of_them > all {
                voters.retain(|v| v != k);
            }
        }
        voters
    }

    /// `CommitScript` (7.9, logic.md 6.2a): the stamp, the base, the version's components and the re-key's limits,
    /// then the asset's pending commit, which re-keys nothing yet. The voters are the governance members now, less who hasn't
    /// been here yet ([`Self::script_voters`]), and the commit is its author's attestation if the author is one. A local script's
    /// version waits for nobody (logic.md 7.5): it replaces the current one here, re-key and all, from this frame on.
    fn op_commit(
        &mut self,
        cx: &mut Cx,
        _i: u32,
        script: AssetId,
        base: Option<Version>,
        new: ModuleRow,
    ) -> Result<(), Reason> {
        if new.activate_at != cx.frame {
            return Err(invalid());
        }
        if self.scripts_held().is_some() {
            return Err(Reason::ScriptsHeld);
        }
        // One pending commit per asset: the next waits for its activation or void (6.2a item 6).
        if let Some(p) = self.pending_of(&script).filter(|p| p.void.is_none()) {
            return Err(Reason::Stale { precondition: OWN_CHECK, current: p.version, winner: p.version.entry });
        }
        let row = self.module_of(&script).cloned();
        let current = row.as_ref().map_or(Version { entry: EntryRef(Hash::ZERO), op: 0 }, |m| m.version);
        let stale = Reason::Stale { precondition: OWN_CHECK, current, winner: current.entry };
        match (&row, base) {
            (None, None) => {}
            (Some(m), Some(b)) if m.version == b => {}
            _ => return Err(stale),
        }
        // The world's script limit (logic.md 4.4), a count like the shape limit. A merge's re-apply in W takes O's verdict
        // instead ([`Caps`]), here where O gave it.
        self.judge_script_room(Some(&script), new.by)?;
        let held = self.data_of(&script);
        // The same source stays whose it was: a machine that starts a saved script, an admin's too, doesn't take it over,
        // or a guest's would come back with an admin's rights.
        let same = held.as_ref().is_some_and(|(v, _)| *v == new.v());
        let by = self.author_of(&script).filter(|_| same).unwrap_or(new.by);
        let (components, modes) = match &held {
            // The same source (a toolchain or SDK change, or a saved script started again): the same components and
            // declared modes (the live component-wide rows), no re-key at activation, so no limit on its rows either.
            Some((v, ids)) if *v == new.v() => (ids.clone(), self.per_player.declared_of(ids)),
            _ => {
                let reg = cx.registered.clone().ok_or_else(invalid)?;
                let mut ids: Vec<ComponentId> = reg.iter().map(|d| d.id()).collect();
                ids.sort();
                // The re-key's limits now, so the author hears at once; they are judged again at `F`.
                if let Some((_, old)) = &held {
                    let (report, _) = self.rekey_plan(old, &reg, &cx.declared, cx.author, None);
                    self.judge_rekey(&report)?;
                }
                (ids, cx.declared.clone())
            }
        };
        if new.local {
            // The limits passed above on this very state, so the move can't fail on them.
            let moved = self.move_to_version(&script, new.v(), &components, &modes, cx.author, new.version);
            debug_assert!(moved.is_ok(), "a commit judged fit re-keys: {moved:?}");
            let (report, rows, was) = moved.map_err(|_| invalid())?;
            cx.fp.rows.extend(rows);
            cx.fp.rekey = report.clone();
            cx.moved(was);
            self.local_commits.push((script, new.version, report));
            let crate::script::Ran { born, changed } = self.start_of(&script, new.v(), cx.frame);
            self.start_version(script, ModuleRow { components, born, changed, by, ..new });
            // A voided commit's record goes, as when an activation replaces it. A live one was refused above.
            if self.pending.contains_key(&script) {
                Arc::make_mut(&mut self.pending).remove(&script);
            }
            return Ok(());
        }
        let voters = self.script_voters(&cx.author);
        let attested = if voters.contains(&cx.author) { vec![(cx.author, cx.frame)] } else { Vec::new() };
        let deadline = Frame(cx.frame.0.saturating_add(attest_window(new.source.len, self.rate.hz())));
        let pending = PendingCommit {
            version: new.version,
            author: cx.author,
            source: new.source,
            toolchain: new.toolchain,
            sdk: new.sdk,
            author_module: new.author_module,
            components,
            modes,
            commit_frame: cx.frame,
            deadline,
            voters,
            attested,
            failed: Vec::new(),
            void: None,
            by,
        };
        // A first version has its idle entry while it waits (logic.md 6.2c): its components can go on objects now, with
        // the modes it declares.
        if held.is_none() {
            for d in &pending.modes {
                let key = crate::per_player::ModeKey { component: d.component, field: d.field, object: None };
                self.note_table(crate::putback::Read::Mode(key));
            }
            self.set_declared(&pending.components, &pending.modes);
            let entry = crate::script::IdleScript {
                version: pending.version,
                source: pending.source,
                components: pending.components.clone(),
                ran: None,
                kind: crate::script::Kind::Shared,
                by,
            };
            Arc::make_mut(&mut self.idle).insert(script, entry);
        }
        Arc::make_mut(&mut self.pending).insert(script, pending);
        Ok(())
    }

    /// `CommitShader` (7.9c): the base and the block, then the version is the asset's from here on, with the old one's rows
    /// moved to it. It stays an idle entry, since nothing of it runs.
    fn op_commit_shader(
        &mut self,
        cx: &mut Cx,
        i: u32,
        base: Option<Version>,
        source: crate::components::BlobRef,
        block: &[u8],
    ) -> Result<(), Reason> {
        use crate::script::{Author, IdleScript, Kind};
        let (asset, v) = cx.script.ok_or_else(invalid)?;
        self.their_script(cx, &asset)?;
        if self.scripts_held().is_some() {
            return Err(Reason::ScriptsHeld);
        }
        let shader = crate::shader::Shader::read(block).map_err(|_| invalid())?;
        let had = self.idle_of(&asset).cloned();
        if had.as_ref().map(|h| h.version) != base {
            let current = had.map_or(Version { entry: EntryRef(Hash::ZERO), op: 0 }, |h| h.version);
            return Err(Reason::Stale { precondition: OWN_CHECK, current, winner: current.entry });
        }
        let mine = Author { key: cx.author, guest: !cx.others };
        self.judge_script_room(Some(&asset), mine)?;
        // The same block again stays whose it was, as a script's source does.
        let same = had.as_ref().filter(|h| h.v() == v).map(|h| h.by);
        let desc = shader.component(&asset, &v);
        let (components, new) = (vec![desc.id()], [desc]);
        if same.is_none() {
            self.register_script(&asset, &v, &new, Kind::Shader)?;
            if let Some(h) = &had {
                let (report, _) = self.rekey_plan(&h.components, &new, &[], cx.author, None);
                self.judge_rekey(&report)?;
            }
        }
        // The limits passed above on this very state, so the move can't fail on them.
        let version = version(cx.entry, i);
        let moved = self.move_to_version(&asset, v, &components, &[], cx.author, version);
        debug_assert!(moved.is_ok(), "a commit judged fit re-keys: {moved:?}");
        let (report, rows, was) = moved.map_err(|_| invalid())?;
        cx.fp.rows.extend(rows);
        cx.fp.rekey = report.clone();
        cx.moved(was);
        self.local_commits.push((asset, version, report));
        let entry = IdleScript { version, source, components, ran: None, kind: Kind::Shader, by: same.unwrap_or(mine) };
        Arc::make_mut(&mut self.idle).insert(asset, entry);
        Ok(())
    }

    /// `RemoveScript` (7.9a): the script, its data and its marks go here, on every machine alike; nobody votes, since
    /// nothing has to be built. `Stale` if `base` is none of the script's versions now, which is also what a second
    /// removal hears. Refused with the objects, as a commit's loss is, if it would erase data on an object someone else
    /// protects, or the object, unless the author is an admin. No limit on what it touches: with one, a script could
    /// make itself impossible to remove.
    fn op_remove_script(&mut self, cx: &mut Cx, i: u32, script: AssetId, base: Version) -> Result<(), Reason> {
        self.their_script(cx, &script)?;
        let running = self.module_of(&script).map(|m| m.version);
        let idle = self.idle_of(&script).map(|x| x.version);
        let pending = self.pending_of(&script).cloned();
        let versions = [running, idle, pending.as_ref().map(|p| p.version)];
        if !versions.contains(&Some(base)) {
            let current = versions.into_iter().flatten().next().unwrap_or(GENESIS);
            return Err(Reason::Stale { precondition: OWN_CHECK, current, winner: current.entry });
        }
        let plan = self.removal(&script, cx.author).ok_or_else(invalid)?;
        if !plan.protected.is_empty() && !self.permits(cx.author, perm::ADMIN) {
            return Err(rekey_blocked(&plan.protected));
        }
        let (rows, was) = self.remove_script(&script, &plan, version(cx.entry, i)).map_err(|_| invalid())?;
        let goes = |o: &ObjectId| plan.gone.binary_search(o).is_ok();
        // Not the list of what is off that no longer names them, and not what the runner kept.
        let types = |c: ComponentId| c != ids::ACTIVE && !self.is_marks(c);
        let mut lost: Vec<(ObjectId, u128)> =
            rows.iter().filter(|(o, c)| types(*c) && !goes(o)).map(|(o, c)| (*o, c.0)).collect();
        lost.sort_unstable();
        cx.notes.push(Note::ScriptRemoved(Arc::new(ScriptTook { gone: plan.gone.clone(), lost, was })));
        if let Some(p) = pending.filter(|p| p.void.is_none()) {
            let (failed, version) = (p.failures(), p.version);
            self.removed_commits.push(Voided {
                asset: script,
                version,
                kind: VoidKind::Removed,
                blocked: None,
                failed,
            });
        }
        self.script_left = true;
        cx.fp.rows.extend(rows);
        cx.fp.removed.extend_from_slice(&plan.gone);
        Ok(())
    }

    fn op_create(
        &mut self,
        cx: &mut Cx,
        i: u32,
        new: u32,
        parent: Target,
        index: Option<Place>,
        rows: &[Row],
    ) -> Result<(), Reason> {
        if cx.new.contains_key(&new) {
            return Err(Reason::NewIndexOverlap);
        }
        within_cap(cx, 1)?;
        let given = cx.ids.get(new as usize).copied();
        let id = given.unwrap_or_else(|| ObjectId::created(cx.line, cx.author, cx.chain, cx.seq, new));
        self.store.note_new(id);
        if self.store.exists(id) || self.tombstones.contains_key(&id) {
            return Err(Reason::Exists(id));
        }
        self.make(cx, i, id, parent, index, (cx.author, self.made_now(cx)), rows)?;
        cx.made(new, id);
        cx.created.push(id);
        cx.undo.push(Op::Delete { id: Target::Existing(id) });
        Ok(())
    }

    /// The roots that `work`, made of this world with `fp`, renamed to or from a template folder's name, the objects that gained or
    /// lost their `Folder` row, and those that were switched on or off: the bodies below them are affected (those below what
    /// hangs elsewhere are already, through that).
    fn regrouped(&self, work: &World, fp: &Footprint) -> Vec<ObjectId> {
        let marks = |&&(id, c): &&(ObjectId, ComponentId)| {
            let marks = c == ids::FOLDER || c == ids::ACTIVE;
            work.store.exists(id) && (marks || (c == ids::NAME && work.store.parent(id).is_none()))
        };
        let other = |&id: &ObjectId| {
            let off = |w: &World| crate::switch::marks_off(&w.store, id);
            self.marks_inert(id) != work.marks_inert(id) || off(self) != off(work)
        };
        let all: BTreeSet<ObjectId> = fp.rows.iter().filter(marks).map(|&(id, _)| id).filter(other).collect();
        all.into_iter().collect()
    }

    /// `Bring` (7.8c): `id` as it was. One that is here goes first, and what hangs on it stays without a parent, unless the entry
    /// brings that too.
    #[allow(clippy::too_many_arguments)]
    fn op_bring(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        parent: Target,
        index: Option<Place>,
        by: (MemberKey, u32),
        rows: &[Row],
    ) -> Result<(), Reason> {
        if !self.permits(cx.author, perm::ADMIN) && !self.may_bring_since_anew(&cx.author) {
            return Err(Reason::NoPermission);
        }
        // By the ids alone, before anything that is here: where the player's hand or body isn't, or before they have come, nothing else
        // shows it, and everybody has to say the same.
        let under_body = matches!(parent, Target::Existing(p) if p.of_player() == Some(OfPlayer::Body));
        if !crate::content::is_real(id) || under_body {
            return Err(invalid());
        }
        within_cap(cx, 1)?;
        // That it isn't here is no miss: it may be anywhere.
        self.store.note_new(id);
        // Its tombstone too: only here would it say that something hung on it.
        self.clear_away(&[id], &mut cx.fp);
        cx.fp.brought.push(id);
        self.make(cx, i, id, parent, index, by, rows)?;
        cx.undo.push(Op::Delete { id: Target::Existing(id) });
        Ok(())
    }

    /// What is here with one of `ids`, which an edit is about to make, goes first, alone, and what it left when it was deleted (2.1). Who
    /// makes an id can be worked out before, so somebody may have put something else there, where not everybody sees it.
    fn make_way(&mut self, ids: impl Iterator<Item = ObjectId>, fp: &mut Footprint) {
        // That one isn't here is no miss: it is about to be made.
        let ids = ids.inspect(|&x| self.store.note_new(x));
        let taken: Vec<ObjectId> = ids.filter(|x| self.store.exists(*x) || self.tombstones.has(x)).collect();
        if !taken.is_empty() {
            self.clear_away(&taken, fp);
            fp.brought.extend(&taken);
            fp.pushed_out.extend(taken);
        }
    }

    /// Takes out `ids`, each alone, for something new with the same id. What hung on one hangs nowhere then.
    fn clear_away(&mut self, ids: &[ObjectId], fp: &mut Footprint) {
        self.take_called(ids.iter().copied(), fp);
        for id in ids {
            // Its parts elsewhere were let go too, so how large it is follows from what it gets now.
            if self.alone.contains_key(id) {
                Arc::make_mut(&mut self.alone).remove(id);
                Arc::make_mut(&mut self.open).sizes.remove(id);
            }
            if self.tombstones.has(id) {
                Arc::make_mut(&mut self.tombstones).remove(id);
            }
        }
        // The new one has no row of its body until the next cut.
        Arc::make_mut(&mut self.brought_back).extend(ids);
    }

    /// The object `id` under `parent` with `rows`, for an op that makes it: who made it, and when ([`pe_sim::Node::made`]).
    #[allow(clippy::too_many_arguments)]
    fn make(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        parent: Target,
        index: Option<Place>,
        (creator, made): (MemberKey, u32),
        rows: &[Row],
    ) -> Result<(), Reason> {
        // Delete first, add-on second: the add-on becomes a root where its parent last was (7.5).
        let (parent, orphan_base) = match self.resolve(cx, parent)? {
            Res::Root => (None, None),
            Res::Live(p) => (Some(p), None),
            Res::Gone { id: p, by } => {
                cx.notes.push(Note::Orphaned { object: id, deleted_by: by });
                (None, Some(self.tombstone(p).and_then(|t| t.world)))
            }
        };
        self.not_into_body(parent)?;
        self.their_place(cx, parent)?;
        let v = version(cx.entry, i);
        let place = self.place_for(cx, index)?;
        self.create_at(id, parent, Some(place), creator, v, made).map_err(|e| match e {
            WorldError::TooDeep { object, limit } => too_deep(object, limit),
            WorldError::Duplicate(id) => Reason::Exists(id),
            WorldError::UnknownObject(id) => Reason::Unknown(id),
            WorldError::Store(_)
            | WorldError::NotAMember(_)
            | WorldError::NoRole(_)
            | WorldError::LandingSet { .. } => invalid(),
        })?;
        for r in rows {
            if r.component == ComponentId::TRANSFORM
                && let Some(base) = orphan_base
            {
                // The op's transform is local to the deleted parent: compose it onto the parent's last place.
                let t: Transform = read_pod(&r.bytes).ok_or_else(|| invalid_field(r.component, 0))?;
                let bytes = match base {
                    Some(w) => {
                        let placed = w.compose(&t).ok_or(Reason::OutOfRange)?;
                        bytemuck::bytes_of(&placed.local_in(None)).to_vec()
                    }
                    None => r.bytes.clone(),
                };
                self.write_row(cx, i, id, r.component, r.instance, &bytes, true)?;
            } else {
                self.write_row(cx, i, id, r.component, r.instance, &r.bytes, true)?;
            }
        }
        // Every World object has a simulation size (3.5): 1 m times the creator's scale, which is 1 in M1.
        if !self.store.has::<SimSize>(id) {
            self.store.insert(id, SimSize { metres: 1.0 }).map_err(|_| invalid())?;
        }
        cx.fp.created.push(id);
        Ok(())
    }

    fn op_delete(&mut self, cx: &mut Cx, target: Target) -> Result<(), Reason> {
        let o = match self.resolve(cx, target)? {
            Res::Root => return Err(invalid()),
            Res::Gone { id, by } => {
                cx.notes.push(Note::AlreadyDeleted { object: id, by });
                return Ok(());
            }
            Res::Live(o) => o,
        };
        if self.falls_apart(o) {
            return self.delete_apart(cx, o);
        }
        let doomed = self.store.subtree(o);
        // Hands are made and removed only by logic (`admit`, `leave`), so a subtree holding one is no edit's to delete,
        // as it is no edit's to copy (7.5; @coordinator-opus).
        if let Some(c) = doomed.iter().find_map(|&d| self.placed_by_logic(d)) {
            return Err(invalid_field(c, u32::MAX));
        }
        for &d in &doomed {
            self.theirs(cx, d)?;
        }
        // A hold by anyone but the author refuses the delete (7.2). The author's own holds end with it, so a player
        // can delete what they hold without letting go first (@coordinator-opus, option (b)).
        if self.store.recording() {
            doomed.iter().for_each(|&d| self.note_claim(d));
        }
        for d in &doomed {
            if let Some(c) = self.claim_of(*d)
                && c.member != cx.author
            {
                return Err(Reason::Held { by: c.member });
            }
        }
        let stones = self.stones_of(&doomed, cx.entry, cx.frame);
        self.store.destroy(o).map_err(|_| invalid())?;
        self.bury(stones, true);
        // Holds on the deleted objects (all the author's, by the check above), and holds by hands that went with the
        // subtree, end with them.
        let gone = |o: &ObjectId, c: &crate::world::Claim| doomed.contains(o) || doomed.contains(&c.hand);
        // In a part: each row by itself, and those of what is here are.
        if self.claims.iter().any(|(o, c)| gone(o, c)) {
            Arc::make_mut(&mut self.claims).retain(|o, c| !gone(o, c));
        }
        cx.forget(&doomed);
        cx.undo.push(Op::Undelete { id: o });
        cx.fp.removed.extend_from_slice(&doomed);
        Ok(())
    }

    /// A delete of `o`, below which more may hang than anybody can tell (7.5a, [`crate::freed`]): it goes with its parts, as far as the
    /// author may take them and nobody else holds them. All else that hangs there stays where it is, and refuses nothing.
    fn delete_apart(&mut self, cx: &mut Cx, o: ObjectId) -> Result<(), Reason> {
        if let Some(c) = self.placed_by_logic(o) {
            return Err(invalid_field(c, u32::MAX));
        }
        self.theirs(cx, o)?;
        if let Some(c) = self.claim_of(o).filter(|c| c.member != cx.author) {
            return Err(Reason::Held { by: c.member });
        }
        let whose = if cx.others { Whose::Anybodys } else { Whose::Of(cx.author) };
        let falls = self.falls(o, whose, Some(cx.author));
        let stones = self.stones_of(&falls.go, cx.entry, cx.frame);
        // How much room its tombstones find isn't known to all who have some of it, so that refuses nothing either.
        let keep = self.stones_fit(&stones);
        self.bury(stones, keep);
        self.fall(&falls, &mut cx.fp);
        self.note_freed(o, whose, cx.frame);
        cx.forget(&falls.go);
        cx.undo.push(Op::Undelete { id: o });
        Ok(())
    }

    /// Whether every cell has room for its part of `stones` below the limit of a record (6.6).
    pub(crate) fn stones_fit(&self, stones: &[(ObjectId, Tombstone)]) -> bool {
        let mut lens: BTreeMap<_, usize> = BTreeMap::new();
        for (_, s) in stones {
            *lens.entry(s.cell).or_default() += crate::tree::stone_len(self.store.registry(), s);
        }
        let by_cell = self.goes_by_cell();
        lens.iter().all(|(cell, len)| {
            let there = match by_cell {
                true => crate::tree::tombstones_record_len_in(self, cell.as_ref()),
                false => crate::tree::tombstones_record_len(self),
            };
            there + len <= crate::tree::record_limit()
        })
    }

    /// The tombstones that `doomed`, a whole subtree, leaves when `by` deletes it at `frame` (7.5).
    pub(crate) fn stones_of(&self, doomed: &[ObjectId], by: EntryRef, frame: Frame) -> Vec<(ObjectId, Tombstone)> {
        let expires =
            Frame(frame.0.saturating_add(self.rate.frames(std::time::Duration::from_secs(TOMBSTONE_SECONDS))));
        // They copy the rows and poses as they are; that copy decides no verdict, so it isn't a read (a put-back for the
        // delete keeps B's paint in W's tombstone; @design-reviewer's L2).
        let of = |&d: &ObjectId| (d, self.store.unrecorded(|| tombstone_of(&self.store, d, by, frame, expires)));
        let mut stones: Vec<_> = doomed.iter().map(of).collect();
        self.place_stones(&mut stones);
        stones
    }

    /// Gives each of `stones`, of objects that go together and are all still here, the cell it lies in, and the others in which
    /// something lies that goes with it.
    pub(crate) fn place_stones(&self, stones: &mut [(ObjectId, Tombstone)]) {
        if stones.is_empty() || !self.goes_by_cell() {
            return;
        }
        let places = self.places();
        let mut within: BTreeMap<ObjectId, BTreeSet<CellKey>> =
            stones.iter().map(|(d, _)| (*d, BTreeSet::new())).collect();
        for (d, _) in stones.iter() {
            let Some(cell) = places.cell(*d) else { continue };
            let mut at = Some(*d);
            // Up to what goes with them, or to one that has this cell already, and so has everything above it.
            while let Some(a) = at.filter(|a| within.get_mut(a).is_some_and(|cells| cells.insert(cell))) {
                at = self.store.unrecorded(|| self.store.parent(a));
            }
        }
        for (d, t) in stones {
            t.cell = places.cell(*d);
            t.elsewhere = within[d].iter().copied().filter(|c| Some(*c) != t.cell).collect();
        }
    }

    /// Whether the tombstones of `removed` took those of some cell past `limit`, which they were not as far past `before`: the
    /// record of a table with those alone (6.6). By cell, so whoever has the cell judges as everybody does. In a world that goes
    /// by id, those of the whole table.
    fn stones_past(&self, before: &World, removed: &[ObjectId], limit: usize) -> bool {
        // The sum before is taken only when the one after is over: rare, and it keeps an edit that swaps a small tombstone
        // for a large one (an undelete and a delete) from slipping by on the count.
        if !self.goes_by_cell() {
            let now = crate::tree::tombstones_record_len(self);
            return now > limit && now > crate::tree::tombstones_record_len(before);
        }
        let cells: BTreeSet<Option<CellKey>> =
            removed.iter().filter_map(|x| self.tombstones.get(x)).map(|t| t.cell).collect();
        cells.iter().any(|c| {
            let now = crate::tree::tombstones_record_len_in(self, c.as_ref());
            now > limit && now > crate::tree::tombstones_record_len_in(before, c.as_ref())
        })
    }

    /// Takes the rows of deleted objects out of the tables of what players set for themselves and of what happened to each, and
    /// leaves the tombstones if `keep`, else their traces at least where there are any ([`crate::stones::Trace`]).
    pub(crate) fn bury(&mut self, mut stones: Vec<(ObjectId, Tombstone)>, keep: bool) {
        crate::per_player::bury(&mut self.per_player, &mut stones);
        self.forget_happened(stones.iter().map(|(x, _)| x));
        self.forget_stops(stones.iter().map(|(x, _)| x));
        let traces = self.goes_by_cell();
        if !keep && !traces {
            return;
        }
        let t = Arc::make_mut(&mut self.tombstones);
        // Whoever deletes asks for the table's size ([`crate::tree::tombstones_record_len`]).
        t.keep_len(self.store.registry());
        if !keep {
            let of: BTreeMap<ObjectId, &Tombstone> = stones.iter().map(|(d, s)| (*d, s)).collect();
            for (d, s) in &stones {
                let parent = s.parent.and_then(|p| of.get(&p).copied());
                t.leave(*d, crate::stones::Trace::of(s, crate::stones::hangs(s, parent)));
            }
            return;
        }
        for (d, s) in stones {
            t.insert(d, s);
        }
    }

    /// `Copy` (7.1): the subtree, rows and all, as new objects with derived ids, under `parent`. A protected object
    /// (or a subtree containing one) may be copied only by its owner (7.8); hands are never copied (8).
    #[allow(clippy::too_many_arguments)]
    fn op_copy(
        &mut self,
        cx: &mut Cx,
        i: u32,
        source: Target,
        new: u32,
        parent: Target,
        index: Option<Place>,
        (size, of): (u32, u128),
    ) -> Result<(), Reason> {
        let src = self.live(cx, source)?;
        let new_one = matches!(source, Target::New(_));
        if size == 0 || of == 0 && !new_one {
            // A subtree always has its root: a size of 0 is a malformed op, not a stale one. And whoever copies something that was there
            // says what they saw of it.
            return Err(invalid());
        }
        // The cap on the size the author declares, before walking the subtree; the walk then confirms it.
        within_cap(cx, size as usize)?;
        // What else hangs on something that falls apart isn't copied, so the copy asks for no list. But whoever has it for its place
        // alone doesn't have its parts.
        let apart = self.falls_apart(src);
        // One more than it may be: that settles it, however many there are.
        let most = (size as usize).saturating_add(1);
        let subtree = match apart {
            true => self.store.without_lists(|| self.copied_with(src, most)),
            false => self.copied_with(src, most),
        };
        if apart && self.is_alone(src) {
            self.store.note_rest(src);
        }
        let same = match of {
            // Something older in it may be another by now than its author saw (@chunks-reviewer).
            0 => {
                let own = &cx.new_ids;
                subtree.iter().all(|x| own.contains(x))
            }
            of => crate::edit::copied_mark(&subtree) == of,
        };
        if subtree.len() != size as usize || !same {
            // The subtree changed since the author read it. No single edit is the winner (any object in it may have
            // gained or lost children), so `current` and `winner` are zero, as for an absent row (7.6).
            return Err(Reason::Stale { precondition: OWN_CHECK, current: GENESIS, winner: GENESIS.entry });
        }
        let end = u32::try_from(subtree.len()).ok().and_then(|n| new.checked_add(n)).ok_or(Reason::NewIndexOverlap)?;
        if cx.new.range(new..end).next().is_some() {
            return Err(Reason::NewIndexOverlap);
        }
        if let Some(owner) = self.protected_by(src)
            && owner != cx.author
        {
            return Err(Reason::Protected { owner });
        }
        for &x in &subtree {
            if let Some(p) = self.store.get::<Protection>(x)
                && p.owner != cx.author
            {
                return Err(Reason::Protected { owner: p.owner });
            }
            if let Some(c) = self.placed_by_logic(x) {
                return Err(invalid_field(c, u32::MAX));
            }
        }
        let (parent, orphan_base) = match self.resolve(cx, parent)? {
            Res::Root => (None, None),
            Res::Live(p) => (Some(p), None),
            Res::Gone { id: p, by } => {
                let root = ObjectId::created(cx.line, cx.author, cx.chain, cx.seq, new);
                cx.notes.push(Note::Orphaned { object: root, deleted_by: by });
                (None, Some(self.tombstone(p).and_then(|t| t.world)))
            }
        };
        self.not_into_body(parent)?;
        self.their_place(cx, parent)?;
        if let Some(p) = parent {
            // Parents come first.
            let mut below: BTreeMap<ObjectId, u32> = [(src, 0)].into();
            for &x in &subtree[1..] {
                let up = self.store.parent(x).and_then(|q| below.get(&q)).map_or(0, |d| d + 1);
                below.insert(x, up);
            }
            if depth(&self.store, p) + 1 + below.into_values().max().unwrap_or(0) > self.depth_limit {
                return Err(too_deep(src, self.depth_limit));
            }
        }
        let v = version(cx.entry, i);
        let rv = RowVersion { entry: v.entry.0.0, op: v.op, tag: cx.tag(i), _pad: 0 };
        let registry = self.store.registry().clone();
        // Every id first: a link to another object of the subtree points at that one's copy (3.2).
        let made = |k| ObjectId::created(cx.line, cx.author, cx.chain, cx.seq, k);
        let map: BTreeMap<ObjectId, ObjectId> = subtree.iter().copied().zip((new..end).map(made)).collect();
        // A part copied out of its body weighs what it did there (3.2b), unless a body of the same density takes it.
        let weighed = || RigidBody::weighed_from_above(&self.store, src);
        let mut weighed = if apart { self.store.without_lists(weighed) } else { weighed() };
        let there = parent.and_then(|p| RigidBody::density_at(&self.store, p));
        weighed.retain(|_, d| there.map(f32::to_bits) != Some(d.to_bits()));
        for (j, &x) in subtree.iter().enumerate() {
            let k = new + j as u32;
            let id = map[&x];
            self.store.note_new(id);
            if self.store.exists(id) || self.tombstones.contains_key(&id) {
                return Err(Reason::Exists(id));
            }
            let (p, at) = match j {
                0 => (parent, index),
                _ => (self.store.parent(x).and_then(|q| map.get(&q).copied()), None),
            };
            let place = self.place_for(cx, at)?;
            self.create_at(id, p, Some(place), cx.author, v, self.made_now(cx)).map_err(|_| invalid())?;
            let skip = |c| [ComponentId::NODE, ids::BODY_STATE, ids::MADE].contains(&c) || self.is_marks(c);
            let copied: Vec<ComponentId> = registry.iter().map(|d| d.id()).filter(|&c| !skip(c)).collect();
            for c in copied {
                // A song's copy goes on in step with it, or from its stored place if the source is only stored (3.2).
                let Some(row) = self.settled_row(cx.frame, c, x) else { continue };
                let mut row = match (j, orphan_base) {
                    (0, Some(Some(w))) if c == ComponentId::TRANSFORM => {
                        let t: Transform = read_pod(&row).ok_or_else(invalid)?;
                        let placed = w.compose(&t).ok_or(Reason::OutOfRange)?;
                        bytemuck::bytes_of(&placed.local_in(None)).to_vec()
                    }
                    _ => row,
                };
                if let Some(&d) = weighed.get(&x).filter(|_| c == ids::COLLIDER) {
                    row = Collider::weighing(&row, d);
                }
                let desc = registry.get(c).expect("one of its own");
                crate::links::relink(desc, &mut row, |to| map.get(&to).copied().unwrap_or(to));
                self.store.insert_raw(c, id, &row).map_err(|e| self.store_reason(c, e))?;
                self.store.set_row_version(c, id, rv);
            }
            cx.made(k, id);
            cx.created.push(id);
            cx.fp.created.push(id);
        }
        cx.undo.push(Op::Delete { id: Target::Existing(map[&src]) });
        Ok(())
    }

    /// `Undelete` (7.5): the deleted subtree back from its tombstones, with the same ids, rows and row versions, under
    /// its old parent at its old place (or as a root, orphaned, if that parent is gone too). Each restored object's
    /// version moves to this op.
    fn op_undelete(&mut self, cx: &mut Cx, i: u32, id: ObjectId) -> Result<(), Reason> {
        if self.store.exists(id) {
            return Err(Reason::Exists(id));
        }
        let root = self.tombstone(id).cloned().ok_or(Reason::Unknown(id))?;
        // The subtree, parents first, children in their old order: the same delete's tombstones below `id`, through
        // their recorded parents and places. Bounded by the number of tombstones, so corrupt records cannot loop.
        let limit = self.tombstones.len();
        let mut kids: BTreeMap<ObjectId, Vec<(Place, ObjectId)>> = BTreeMap::new();
        for (x, t) in self.tombstones.of_delete(&root.by) {
            if x != id {
                // The scan's read (9.3, H1): every tombstone of the same delete. One of another delete's can't join
                // the subtree, whatever else it holds [I]: noting those too would remove from W, at a put-back, an
                // object W has and O holds a tombstone for.
                self.store.note(pe_sim::StoreRead::Exists(x));
            }
            if x != id
                && let Some(p) = t.parent
            {
                kids.entry(p).or_default().push((t.node.place, x));
            }
        }
        let mut order = Vec::new();
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            if order.len() > limit {
                return Err(invalid());
            }
            order.push(x);
            if let Some(v) = kids.get_mut(&x) {
                v.sort_unstable();
                stack.extend(v.iter().rev().map(|&(_, c)| c));
            }
        }
        // In a part of a world: what else went with it may lie in cells that aren't here, or are a guess.
        if root.cell.iter().chain(&root.elsewhere).any(|c| !self.here.has(c) || self.open.cells.contains_key(c)) {
            self.store.note_rest(id);
        }
        if !cx.others {
            for x in &order {
                made_by(cx.author, *x, self.tombstones[x].node.creator)?;
            }
        }
        let parent = root.parent.filter(|&p| self.store.exists(p));
        let orphaned = root.parent.is_some() && parent.is_none();
        if orphaned {
            let by = root.parent.and_then(|p| self.tombstone(p)).map_or(root.by, |t| t.by);
            cx.notes.push(Note::Orphaned { object: id, deleted_by: by });
        }
        self.comes_back_protected(cx.author, &order, parent)?;
        if let Some(p) = parent {
            let height = order.iter().map(|x| self.stone_depth(id, *x)).max().unwrap_or(0);
            if depth(&self.store, p) + 1 + height > self.depth_limit {
                return Err(too_deep(id, self.depth_limit));
            }
        }
        // A song whose folder is still gone comes back live, but was stored until now. Asked for a song alone: the answer
        // reads the deleted folders above it, on which nothing else's undelete depends.
        let song = |x: &ObjectId| self.tombstones[x].rows.iter().any(|r| r.0 == ids::PLAYBACK);
        let stored = orphaned && order.iter().any(song) && self.stone_inert(id);
        let v = version(cx.entry, i);
        for &x in &order {
            let t = self.tombstones[&x].clone();
            let p = if x == id { parent } else { t.parent };
            self.create_at(x, p, Some(t.node.place), t.node.creator, v, t.node.made).map_err(|_| invalid())?;
            let n = pe_sim::Node { apart: t.node.apart, ..self.store.node(x) };
            self.store.set_node_record(x, &n);
            for (c, bytes, rv) in &t.rows {
                let bytes = match root.world {
                    Some(w) if x == id && orphaned && *c == ComponentId::TRANSFORM => {
                        bytemuck::bytes_of(&w.local_in(None)).to_vec()
                    }
                    // It goes on from the delete: the time it was gone doesn't count (3.2).
                    _ if *c == ids::PLAYBACK => match read_pod::<Playback>(bytes) {
                        Some(p) => {
                            // Its own switches come back after it; what is above it has come back already.
                            let active = t.active();
                            let off = active.on == 0 || active.lists(ids::PLAYBACK) || self.off(x);
                            let inert = stored || off || crate::templates::inert_in(&self.store, x);
                            let list = t.rows.iter().find(|r| r.0 == ids::PLAYLIST && !active.lists(ids::PLAYLIST));
                            let list = list.and_then(|r| read_pod(&r.1));
                            let run = p.over(list.as_ref()).at(t.frame.0, self.rate.hz());
                            let was = if inert { p } else { Playback { position: run, ..p } };
                            bytemuck::bytes_of(&Playback { anchor: cx.frame.0, ..was }).to_vec()
                        }
                        None => bytes.clone(),
                    },
                    _ => bytes.clone(),
                };
                self.store.insert_raw(*c, x, &bytes).map_err(|e| self.store_reason(*c, e))?;
                self.store.set_row_version(*c, x, *rv);
            }
            // Its per-player field modes come back with it; its published values don't (logic.md 7.4).
            crate::per_player::unbury(&mut self.per_player, &t.modes);
        }
        Arc::make_mut(&mut self.brought_back).extend(&order);
        let stones = Arc::make_mut(&mut self.tombstones);
        for x in &order {
            stones.remove(x);
        }
        cx.fp.created.extend_from_slice(&order);
        cx.undo.push(Op::Delete { id: Target::Existing(id) });
        Ok(())
    }

    /// In a part of a world: of what is held, a guess, a hand or a player, those that lie at or below something that `fp` moved,
    /// switched, or made inert or live, before or after it (`after`). `None` where that isn't asked: in a whole world, and while
    /// the reads are written down, which are to be all there could be.
    fn turned_by(&self, after: &World, fp: &Footprint) -> Option<std::collections::BTreeSet<ObjectId>> {
        if self.here().is_all() || self.store.recording() {
            return None;
        }
        self.store.unrecorded(|| {
            let turns = |&&(x, c): &&(ObjectId, ComponentId)| {
                let marks = c == ids::FOLDER || c == ids::ACTIVE;
                marks || c == ids::NAME && self.marks_inert(x) != after.marks_inert(x)
            };
            let tops: std::collections::BTreeSet<ObjectId> =
                fp.rows.iter().filter(turns).map(|r| r.0).chain(fp.reparented.iter().map(|r| r.0)).collect();
            if tops.is_empty() {
                return Some(tops);
            }
            let below = |w: &World, x: ObjectId| {
                w.store.exists(x) && std::iter::successors(Some(x), |&a| w.store.parent(a)).any(|a| tops.contains(&a))
            };
            // In a part: those here. What else hangs below one of them is asked for by its list.
            let hands = self.store.iter::<Hand>().map(|(x, _)| x);
            // In a part: as above.
            let some = hands.chain(self.store.iter::<Player>().map(|(x, _)| x));
            let some = some.chain(self.claims.keys().copied()).chain(self.open.things.keys().copied());
            Some(some.filter(|&x| below(self, x) || below(after, x)).collect())
        })
    }

    /// How many levels `x` sits below `top` in the tombstones' recorded parents.
    fn stone_depth(&self, top: ObjectId, x: ObjectId) -> u32 {
        let mut d = 0;
        let mut at = x;
        while at != top && d <= DEPTH_LIMIT_MAX {
            match self.tombstone(at).and_then(|t| t.parent) {
                Some(p) => at = p,
                None => break,
            }
            d += 1;
        }
        d
    }

    /// The author's prediction of its own pending commit (logic.md 6.2a's option (i); @vdw-physics):
    /// activates `asset`'s pending commit at the end of `frame` as `end_frame` would with a quorum, without the
    /// quorum: the same re-key, its limits and the author's `EDIT` judged now, and the row, which runs from
    /// `frame + 1`. Call it right after `end_frame(frame)` on the author's own replica, for a history that is only a
    /// prediction: **never on a history whose roots are voted on**, since there the quorum decides (the replica holds
    /// its votes from `c + 1` and replays under the rule when an `AttestBuild`, a `BuildFailed`, a leave or `D`
    /// arrives).
    ///
    /// `None` if no commit is pending at `asset` (none, or voided). `Some(Ok(report))` activated it and removed the
    /// pending record, as a real activation does; the report is `end_frame`'s. `Some(Err(why))` changed nothing and
    /// leaves the record pending: a failed prediction is not a void, and the replica simply keeps the old code.
    pub fn activate_for_prediction(&mut self, asset: AssetId, frame: Frame) -> Option<ActivationResult> {
        let p = self.pending_of(&asset).filter(|p| p.void.is_none())?.clone();
        let done = self.activate(asset, &p, frame);
        if done.is_ok() {
            Arc::make_mut(&mut self.pending).remove(&asset);
        }
        Some(done)
    }

    /// Ends a frame (7.2, 7.5, 8.1): expires claims and cooldowns, writes each pending hand pack's pose for
    /// `frame + 1`, and drops the tombstones whose expiry frame has passed.
    ///
    /// First the scripts (logic.md 6.2a): each pending commit a quorum has attested activates, re-keying its rows,
    /// and runs from `frame + 1`; one at its deadline without a quorum is voided. What happened is returned.
    pub fn end_frame(&mut self, frame: Frame) -> FrameEnd {
        let end = self.end_scripts(frame);
        self.end_rest(frame);
        end
    }

    /// [`World::end_frame`] of W in a merge (divergence.md 9.3), after `o` ended the same frame with `end`: what O's end did
    /// with a commit is what happens to it in W, whatever W's own objects, rights or attestations would say, as an entry in
    /// both has O's verdict ([`Caps`]). A commit that only W has is judged as ever. The second list is what `end` names and
    /// W had not waiting: right only where something in W replaced it.
    pub fn end_frame_as(&mut self, frame: Frame, end: &FrameEnd, o: &World) -> (FrameEnd, Vec<(AssetId, Version)>) {
        let mut out = FrameEnd {
            activated: std::mem::take(&mut self.local_commits),
            voided: std::mem::take(&mut self.removed_commits),
        };
        // Local versions and commits that a removal took are in the list too, and happened in entries.
        let mut done: BTreeSet<(AssetId, Version)> = out.activated.iter().map(|(a, v, _)| (*a, *v)).collect();
        done.extend(out.voided.iter().map(|v| (v.asset, v.version)));
        let mut missing = Vec::new();
        let theirs = (end.activated.iter().map(|(a, v, _)| (*a, *v, None)))
            .chain(end.voided.iter().map(|v| (v.asset, v.version, Some(v))));
        for (a, version, void) in theirs {
            if done.contains(&(a, version)) {
                continue;
            }
            let Some(p) = self.waiting(&a, version).cloned() else {
                missing.push((a, version));
                continue;
            };
            match void {
                None => {
                    self.caps = Caps::Exempt;
                    let moved = self.make_current(a, &p, frame);
                    self.caps = Caps::Judge;
                    match moved {
                        Ok(report) => {
                            Arc::make_mut(&mut self.pending).remove(&a);
                            out.activated.push((a, version, report));
                        }
                        Err(why) => {
                            debug_assert!(false, "nothing is judged: {why:?}");
                            missing.push((a, version));
                        }
                    }
                }
                Some(v) => self.void(frame, v.clone(), &mut out),
            }
        }
        // One that O still waits for waits here too.
        let own = self.end_due(frame, |a, p| o.waiting(a, p.version).is_none());
        out.activated.extend(own.activated);
        out.voided.extend(own.voided);
        self.end_rest(frame);
        (out, missing)
    }

    /// Asset `a`'s commit `version`, if it waits to activate.
    fn waiting(&self, a: &AssetId, version: Version) -> Option<&PendingCommit> {
        self.pending.get(a).filter(|p| p.version == version && p.void.is_none())
    }

    /// What ends with a frame but the scripts' commits.
    fn end_rest(&mut self, frame: Frame) {
        self.end_frame_inputs(frame);
        self.end_frame_players(frame);
        self.end_frame_presence(frame);
        self.members_before = None;
        self.script_left = false;
        if self.tombstones.due(frame) {
            let traces = self.goes_by_cell();
            Arc::make_mut(&mut self.tombstones).expire(frame, traces);
        }
    }

    /// The whole row with one field replaced.
    fn field_row(
        &self,
        id: ObjectId,
        c: ComponentId,
        instance: u16,
        field: u16,
        value: &[u8],
    ) -> Result<Vec<u8>, Reason> {
        let desc = self.store.registry().get(c).ok_or_else(invalid)?;
        let f = desc.fields().get(field as usize).ok_or_else(|| invalid_field(c, field as u32))?;
        let len = (f.kind.size() as usize).saturating_mul(f.count as usize);
        if f.name.starts_with('_') || value.len() != len || instance != 0 {
            return Err(invalid_field(c, field as u32));
        }
        let mut row = self.store.get_raw(c, id).ok_or_else(|| invalid_field(c, field as u32))?.to_vec();
        let at = f.offset as usize;
        row.get_mut(at..at + len).ok_or_else(|| invalid_field(c, field as u32))?.copy_from_slice(value);
        Ok(row)
    }

    /// The row of `c` on `id` as an undo records it and a copy takes it: as it is, but a `Playback` where it has got to
    /// at `frame`, so undoing a skip returns to where it was then, not to its last write (3.2).
    fn settled_row(&self, frame: Frame, c: ComponentId, id: ObjectId) -> Option<Vec<u8>> {
        if c == ids::PLAYBACK {
            let p = crate::templates::playback_at(&self.store, id, frame.0, self.rate.hz())?;
            return Some(bytemuck::bytes_of(&p).to_vec());
        }
        self.store.get_raw(c, id).map(<[u8]>::to_vec)
    }

    /// The protection rules for writing or removing a `Protection` row on `id` (7.8): only the object's creator may
    /// add one, naming themselves; nobody else may change or remove one; none may go inside another's subtree.
    fn check_protection_write(
        &self,
        author: MemberKey,
        id: ObjectId,
        new_owner: Option<MemberKey>,
    ) -> Result<(), Reason> {
        if let Some(owner) = self.protected_by(id)
            && owner != author
        {
            return Err(Reason::Protected { owner });
        }
        let creator = self.store.node(id).creator;
        if let Some(o) = new_owner
            && (creator != author || o != author)
        {
            return Err(Reason::Protected { owner: creator });
        }
        Ok(())
    }

    /// Refuses an edit that would move hand or player body `id` or write one of its [`hand_only`] rows, as `Invalid`
    /// naming `Hand` or `Player` (7.5, 8.2): a hand is moved only by its member's input, a body only by the mover. A
    /// subtree that merely holds a hand may still move.
    fn not_a_hand(&self, id: ObjectId) -> Result<(), Reason> {
        match self.placed_by_logic(id) {
            Some(c) => Err(invalid_field(c, u32::MAX)),
            None => Ok(()),
        }
    }

    /// `Hand` or `Player` when `id` is a hand, a player body or one of a body's other children (its drawn shape):
    /// objects only world logic makes, places and removes (7.5, 8.2), so no edit moves, deletes or copies them. A
    /// body's children are all logic's, because no edit puts anything directly under a body ([`Self::not_into_body`]).
    pub(crate) fn placed_by_logic(&self, id: ObjectId) -> Option<ComponentId> {
        if let Some(c) = [ids::HAND, ids::PLAYER].into_iter().find(|&c| self.store.get_raw(c, id).is_some()) {
            return Some(c);
        }
        let parent = self.store.parent(id)?;
        self.store.get_raw(ids::PLAYER, parent).map(|_| ids::PLAYER)
    }

    /// Refuses an edit that would put an object directly under a player body, as `Invalid` naming `Player` (8.2): a
    /// body's children are its hands and its drawn shape, all world logic's. Under a hand is allowed, as before.
    fn not_into_body(&self, parent: Option<ObjectId>) -> Result<(), Reason> {
        match parent {
            Some(p) if self.store.get_raw(ids::PLAYER, p).is_some() => Err(invalid_field(ids::PLAYER, u32::MAX)),
            _ => Ok(()),
        }
    }

    /// Refuses an edit that would give `id` a row of `c` where the domain's settings and what has a place in the world would
    /// come together on one object, or hang the settings below something (`under`): everybody has the settings, whatever part of the
    /// domain is there for them, so they lie in no cell (3.5).
    fn keeps_settings_apart(
        &self,
        id: ObjectId,
        c: Option<ComponentId>,
        under: Option<ObjectId>,
    ) -> Result<(), Reason> {
        let one_of = |of: &[ComponentId]| of.iter().copied().find(|&c| self.store.get_raw(c, id).is_some());
        let clash = match c {
            Some(c) if ids::OF_THE_DOMAIN.contains(&c) => under.is_some() || one_of(&ids::NOT_OF_THE_DOMAIN).is_some(),
            Some(c) => ids::NOT_OF_THE_DOMAIN.contains(&c) && one_of(&ids::OF_THE_DOMAIN).is_some(),
            None => under.is_some() && one_of(&ids::OF_THE_DOMAIN).is_some(),
        };
        if clash {
            let c = c.or_else(|| one_of(&ids::OF_THE_DOMAIN)).expect("a clash has one");
            return Err(invalid_field(c, u32::MAX));
        }
        Ok(())
    }

    /// The owner of the nearest `Protection` at or above `id`. Iterative and bounded (3.3).
    pub(crate) fn protected_by(&self, id: ObjectId) -> Option<MemberKey> {
        protector(&self.store, id)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_row(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        c: ComponentId,
        instance: u16,
        bytes: &[u8],
        creating: bool,
    ) -> Result<(), Reason> {
        if instance != 0 || !edit_writable(c) || self.is_marks(c) || self.store.registry().get(c).is_none() {
            return Err(invalid_field(c, u32::MAX));
        }
        if hand_only(c) {
            self.not_a_hand(id)?;
        }
        self.keeps_settings_apart(id, Some(c), self.store.parent(id))?;
        self.moves_what_is_below(cx, c, id);
        // A superseded version's components take no writes, and no hand or player body takes a tag (7.9, 8.2), so no
        // script may destroy one.
        self.superseded(c)?;
        if self.is_tag(c) && self.placed_by_logic(id).is_some() {
            return Err(invalid_field(c, u32::MAX));
        }
        // What can't be taken away can't be switched off: hands, player bodies and the domain's settings.
        if c == ids::ACTIVE {
            self.not_a_hand(id)?;
            if ids::SETTINGS.iter().chain([&ids::INVITED]).any(|&s| self.store.get_raw(s, id).is_some()) {
                return Err(invalid_field(c, u32::MAX));
            }
        }
        if held_rows(c)
            && let Some(claim) = self.claim_of(id)
        {
            return Err(Reason::Held { by: claim.member });
        }
        if !creating && !self.only_plays(id, c, bytes) {
            if !cx.edit {
                return Err(Reason::NoPermission);
            }
            self.theirs(cx, id)?;
        }
        if c == ids::PROTECTION {
            let p: Protection = read_pod(bytes).ok_or_else(|| invalid_field(c, 0))?;
            // What an admin brings back is protected as it was (7.8c): by who made it, and by nobody else.
            let creator = self.store.node(id).creator;
            match creating && cx.fp.brought.last() == Some(&id) {
                // What a home was saved with is protected as it was, by whoever that is.
                _ if creating && cx.unsent => {}
                true if p.owner == creator => {}
                true => return Err(Reason::Protected { owner: creator }),
                false => self.check_protection_write(cx.author, id, Some(p.owner))?,
            }
        }
        row_rules(c, bytes)?;
        // A new object may come with more, as a copy from elsewhere does: it counts as the most there is (3.5).
        if c == ids::SIM_SIZE && !creating && read_pod::<SimSize>(bytes).is_none_or(|z| z.metres > SimSize::MOST) {
            return Err(invalid_field(c, 0));
        }
        // A `Playback` is anchored at the entry's own frame, whatever anchor the author wrote (3.2).
        let anchored = (c == ids::PLAYBACK).then(|| anchored(cx.frame, bytes));
        let bytes = anchored.as_deref().unwrap_or(bytes);
        let before = self.store.row_version(c, id);
        let prior = self.settled_row(cx.frame, c, id);
        // An overwrite keeps the instance's tag; an addition gives it this op's.
        let tag = before.map_or(cx.tag(i), |v| v.tag);
        self.store.insert_raw(c, id, bytes).map_err(|e| self.store_reason(c, e))?;
        if !creating {
            cx.undo.push(match prior {
                Some(bytes) => Op::SetRow { id: Target::Existing(id), row: Row { component: c, instance: 0, bytes } },
                None => {
                    Op::RemoveRow { id: Target::Existing(id), component: c, instance: 0, tag: u128::from_le_bytes(tag) }
                }
            });
            cx.undo_pre.insert((id, c), version(cx.entry, i));
        }
        if !creating
            && let Some(v) = before
            && v.edited()
        {
            cx.overwrote.push(from_row_version(v));
        }
        let v = version(cx.entry, i);
        self.store.set_row_version(c, id, RowVersion { entry: v.entry.0.0, op: v.op, tag, _pad: 0 });
        self.touch(id, v);
        cx.fp.rows.push((id, c));
        Ok(())
    }

    /// `SetField` and `SetFieldIn` (logic.md 7.4; the user's ruling A): a field decoupled on the object takes the value
    /// as the editor's own published value, with the shared value untouched, unless `scope` is `Everyone`. The editor's
    /// value is a publish in every respect but the entry's class: its rights are a publish's (a member, a decoupled
    /// field), not the object's edit right, and its place in the agreed order is the next value of the frame's feed
    /// counter, which inputs take too.
    #[allow(clippy::too_many_arguments)]
    fn set_field(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        c: ComponentId,
        instance: u16,
        field: u16,
        value: &[u8],
        scope: crate::edit::Scope,
    ) -> Result<(), Reason> {
        use crate::edit::Scope;
        use crate::per_player::Mode;
        let mode = if instance == 0 { self.mode_of(id, c, field).map(|m| m.mode) } else { None };
        match (scope, mode) {
            (Scope::Everyone, _) | (Scope::ByMode, None) => {
                let mut row = self.field_row(id, c, instance, field, value)?;
                // A `Playback`'s anchor is the world's own, and any other field but the position leaves the position
                // where it has got to (3.2).
                if c == ids::PLAYBACK {
                    if field == Playback::ANCHOR {
                        return Err(invalid_field(c, u32::from(field)));
                    }
                    let now = self.settled_row(cx.frame, c, id).as_deref().and_then(read_pod::<Playback>);
                    if field != Playback::POSITION
                        && let (Some(now), Some(p)) = (now, read_pod::<Playback>(&row))
                    {
                        row = bytemuck::bytes_of(&Playback { position: now.position, ..p }).to_vec();
                    }
                }
                self.write_row(cx, i, id, c, instance, &row, false)
            }
            (Scope::ByMode | Scope::Mine, Some(Mode::Decoupled)) => {
                let (frame, author) = (cx.frame, cx.author);
                let index = self.index_in(frame, cx.line, &author);
                let key = crate::per_player::FeedKey { object: id, component: c, field, member: author };
                let prior = self.per_player.feed.get(&key).cloned();
                self.publish(frame, index, author, id, c, field, value.to_vec())?;
                self.input_seq = (frame, self.applied_in(frame).saturating_add(1));
                cx.undo.push(Op::RestoreFeed { id, component: c, field, member: author, row: prior });
                Ok(())
            }
            // A desynchronized value is local and never sent; `Mine` needs a decoupled field.
            (Scope::ByMode, Some(Mode::Desynchronized)) | (Scope::Mine, _) => Err(invalid_field(c, u32::from(field))),
        }
    }

    /// `SetLink` (3.2). A new object's id is known before it is made, so the row takes it at once; the transaction is
    /// refused at its end if nothing made it.
    #[allow(clippy::too_many_arguments)]
    fn op_set_link(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        c: ComponentId,
        instance: u16,
        field: u16,
        element: u32,
        to: Target,
    ) -> Result<(), Reason> {
        let bad = || invalid_field(c, u32::from(field));
        let desc = self.store.registry().get(c).ok_or_else(invalid)?;
        let f = desc.fields().get(usize::from(field)).ok_or_else(bad)?;
        if f.kind != pe_sim::FieldKind::ObjectRef || element >= f.count {
            return Err(bad());
        }
        let at = f.offset as usize;
        let len = f.count as usize * crate::links::LINK;
        let mut value = self.store.get_raw(c, id).and_then(|r| r.get(at..at + len)).ok_or_else(bad)?.to_vec();
        let to = match to {
            Target::Root => ObjectId::NONE,
            Target::Existing(o) => o,
            Target::New(k) => {
                cx.linked.push((i, k));
                ObjectId::created(cx.line, cx.author, cx.chain, cx.seq, k)
            }
        };
        let at = element as usize * crate::links::LINK;
        value[at..at + crate::links::LINK].copy_from_slice(bytemuck::bytes_of(&to));
        let row = self.field_row(id, c, instance, field, &value)?;
        self.write_row(cx, i, id, c, instance, &row, false)
    }

    /// `RestoreFeed` (logic.md 7.4): the inverse of an edit that set its author's own value. Only that member's entry
    /// applies it, and only to a row from no later than now, so it can't put a value ahead of the others' in time. A
    /// field no longer decoupled has no row to restore: nothing changes.
    fn op_restore_feed(
        &mut self,
        cx: &mut Cx,
        id: ObjectId,
        c: ComponentId,
        field: u16,
        member: MemberKey,
        row: Option<&crate::per_player::FeedValue>,
    ) -> Result<(), Reason> {
        use crate::per_player::{FeedKey, Mode};
        if member != cx.author {
            return Err(Reason::NoPermission);
        }
        if !self.store.exists(id) {
            return Err(self.absent(id));
        }
        if let Some(r) = row {
            // The value a publish would take (the field's size and kind, the row's rules), from no later than now.
            self.check_feed_value(id, c, field, &r.value).map_err(|_| invalid_field(c, u32::from(field)))?;
            let now = (cx.frame, self.index_in(cx.frame, cx.line, &member));
            if (r.frame, r.index) > now {
                return Err(invalid_field(c, u32::from(field)));
            }
        }
        let key = FeedKey { object: id, component: c, field, member };
        let now = self.per_player.feed.get(&key).cloned();
        let decoupled = self.mode_of(id, c, field).is_some_and(|m| m.mode == Mode::Decoupled);
        if now.as_ref() == row || (row.is_some() && !decoupled) {
            return Ok(());
        }
        let t = Arc::make_mut(&mut self.per_player);
        match row {
            Some(r) => t.feed.insert(key, r.clone()),
            None => t.feed.remove(&key),
        };
        cx.undo.push(Op::RestoreFeed { id, component: c, field, member, row: now });
        Ok(())
    }

    /// `SetFieldMode` (logic.md 7.4; @world-model): an eligible field (Q-A4), a selector that reads its
    /// kind, a decoupled value short enough to publish, the object's edit right, never a hand or a player body, at most 16 object rows per object. Leaving
    /// decoupled drops the field's published values on the object, since nothing reads them any more.
    fn op_set_field_mode(
        &mut self,
        cx: &mut Cx,
        id: ObjectId,
        c: ComponentId,
        field: u16,
        mode: Option<crate::per_player::ModeRow>,
    ) -> Result<(), Reason> {
        use crate::per_player::{MAX_PER_OBJECT, Mode, ModeKey};
        let bad = || invalid_field(c, u32::from(field));
        let desc = self.store.registry().get(c).ok_or_else(bad)?;
        let f = desc.fields().get(field as usize).ok_or_else(bad)?;
        if !crate::per_player::eligible(c, self.is_tag(c) || self.is_marks(c), f)
            || mode.is_some_and(|m| {
                !crate::per_player::selector_fits(m.selector, f) || !crate::per_player::value_fits(&m, f)
            })
        {
            return Err(bad());
        }
        self.superseded(c)?;
        if self.placed_by_logic(id).is_some() {
            return Err(bad());
        }
        if let Some(owner) = self.protected_by(id)
            && owner != cx.author
        {
            return Err(Reason::Protected { owner });
        }
        let key = ModeKey { component: c, field, object: Some(id) };
        // Read for the put-back (divergence.md 9.3): this row, the component-wide row the feed check below consults,
        // and, for a new row, the object's other rows its cap counts.
        self.note_table(crate::putback::Read::Mode(key));
        self.note_table(crate::putback::Read::Mode(ModeKey { object: None, ..key }));
        let prior = self.per_player.modes.get(&key).copied();
        if prior == mode {
            return Ok(());
        }
        if prior.is_none() {
            for (k, _) in self.per_player.modes.of(id) {
                self.note_table(crate::putback::Read::Mode(k));
            }
            if self.per_player.object_rows(id) >= MAX_PER_OBJECT {
                return Err(bad());
            }
        }
        let t = Arc::make_mut(&mut self.per_player);
        match mode {
            Some(m) => t.modes.insert(key, m),
            None => t.modes.remove(&key),
        };
        // What the field is now on the object, the component-wide row included.
        if t.mode_of(id, c, field).is_none_or(|m| m.mode != Mode::Decoupled) {
            let gone: Vec<_> = t.feed.of(id).map(|(k, _)| k).filter(|k| k.component == c && k.field == field).collect();
            gone.iter().for_each(|k| drop(t.feed.remove(k)));
        }
        cx.undo.push(Op::SetFieldMode { id: Target::Existing(id), component: c, field, mode: prior });
        Ok(())
    }

    /// `SetCycleBreak` (logic.md 3.5): one row of the pinned cycle breaks. `Invalid` for a script the world doesn't
    /// have, or a bad system or field name; `TooLarge` for a new row past [`crate::cycle_pins::MAX_PINS`], the same on
    /// every machine. A field the component lacks is kept and reported by the order ("no such field"), not refused.
    /// The world's edit right is the transaction's. The row isn't noted for the put-back, whose table reads can't key
    /// a row by name; put-backs are outside M2.
    fn op_set_cycle_break(
        &mut self,
        cx: &mut Cx,
        script: crate::script::AssetId,
        system: &str,
        component: ComponentId,
        field: Option<&str>,
        pin: Option<crate::cycle_pins::PinRow>,
    ) -> Result<(), Reason> {
        use crate::cycle_pins::{MAX_PINS, PinKey, valid_field, valid_system};
        // Through `data_of` and `pending_of`, so the put-back sees the module row read (the pin row itself it can't).
        let field_ok = field.is_none_or(valid_field);
        if !valid_system(system) || !field_ok || (self.data_of(&script).is_none() && self.pending_of(&script).is_none())
        {
            return Err(invalid());
        }
        let key = PinKey { script, component, system: system.to_string(), field: field.map(str::to_string) };
        let prior = self.cycle_pins.get(&key).copied();
        if prior == pin {
            return Ok(());
        }
        if prior.is_none() && self.cycle_pins.len() >= MAX_PINS {
            return Err(Reason::TooLarge { limit: MAX_PINS as u32 });
        }
        let t = Arc::make_mut(&mut self.cycle_pins);
        match pin {
            Some(r) => t.insert(key, r),
            None => t.remove(&key),
        };
        let field = field.map(str::to_string);
        cx.undo.push(Op::SetCycleBreak { script, system: system.to_string(), component, field, pin: prior });
        Ok(())
    }

    /// A write of `id`'s row of `c` that moves what hangs below it: in a part of a world it has no verdict where not all of that
    /// is here (@engine-architect), as switching it off has none. What lies in a place nobody has would stay where it was, in the
    /// file and in every state that has it. Not below what this edit brought: there is only what it put there itself.
    fn moves_what_is_below(&self, cx: &Cx, c: ComponentId, id: ObjectId) {
        if c == ComponentId::TRANSFORM && !cx.fp.brought.contains(&id) {
            self.store.note_asked(id);
        }
    }

    fn op_remove_row(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        c: ComponentId,
        instance: u16,
        tag: u128,
    ) -> Result<(), Reason> {
        if instance != 0
            || !edit_writable(c)
            || c == ids::SIM_SIZE
            || self.is_marks(c)
            || self.store.registry().get(c).is_none()
        {
            return Err(invalid_field(c, u32::MAX));
        }
        if hand_only(c) {
            self.not_a_hand(id)?;
        }
        // The instance it names is already gone: no row, or a row added again since with another tag (7.6). There is
        // nothing to remove, so nothing to hold or protect either, and two removals in a merge need no rule of their
        // own.
        let Some(before) = self.store.row_version(c, id).filter(|v| v.tag() == tag) else {
            no_effect(cx, i);
            return Ok(());
        };
        self.moves_what_is_below(cx, c, id);
        if held_rows(c)
            && let Some(claim) = self.claim_of(id)
        {
            return Err(Reason::Held { by: claim.member });
        }
        if c == ids::PROTECTION {
            self.check_protection_write(cx.author, id, None)?;
        }
        let added_here = cx.undo.iter().rposition(|op| {
            matches!(op, Op::RemoveRow { id: Target::Existing(x), component, tag: t, .. }
                if *x == id && *component == c && *t == before.tag())
        });
        if let Some(at) = added_here {
            // This transaction added the row and now removes it: nothing it did to the row since needs undoing.
            let tail: Vec<Op> = cx.undo.split_off(at).into_iter().filter(|op| !row_undo(op, id, c)).collect();
            cx.undo.extend(tail);
        } else if let Some(bytes) = self.settled_row(cx.frame, c, id) {
            cx.undo.push(Op::SetRow { id: Target::Existing(id), row: Row { component: c, instance: 0, bytes } });
        }
        // The inverse re-adds the row only while it is still absent, so a revert never overwrites a row someone added
        // since (@design-reviewer's Medium 2).
        if cx.undo.iter().any(|op| row_undo(op, id, c)) {
            cx.undo_pre.insert((id, c), GENESIS);
        } else {
            cx.undo_pre.remove(&(id, c));
        }
        self.store.remove_raw(c, id).map_err(|e| self.store_reason(c, e))?;
        // A script's marks go with its tag: what happens to the object while the script isn't on it counts as seen (logic.md
        // 3.5b).
        if self.is_tag(c) {
            let of = self.script_asset(c);
            let marks: Vec<_> = self.marks().into_iter().filter(|&m| self.script_asset(m) == of).collect();
            for m in marks {
                if self.store.remove_raw(m, id).map_err(|e| self.store_reason(m, e))? {
                    cx.fp.rows.push((id, m));
                }
            }
        }
        if before.edited() {
            cx.overwrote.push(from_row_version(before));
        }
        self.touch(id, version(cx.entry, i));
        cx.fp.rows.push((id, c));
        Ok(())
    }

    fn op_reparent(
        &mut self,
        cx: &mut Cx,
        i: u32,
        id: ObjectId,
        parent: Target,
        index: Option<Place>,
        keep_world: bool,
    ) -> Result<(), Reason> {
        self.not_a_hand(id)?;
        if let Some(claim) = self.claim_of(id) {
            return Err(Reason::Held { by: claim.member });
        }
        let (parent, keep_world) = match self.resolve(cx, parent)? {
            Res::Root => (None, keep_world),
            Res::Live(p) => (Some(p), keep_world),
            Res::Gone { by, .. } => {
                // A reparent onto a deleted object orphans: it keeps its own world pose (7.5).
                cx.notes.push(Note::Orphaned { object: id, deleted_by: by });
                (None, true)
            }
        };
        self.not_into_body(parent)?;
        self.keeps_settings_apart(id, None, parent)?;
        self.their_place(cx, parent)?;
        if !cx.fp.brought.contains(&id) {
            self.store.note_asked(id);
        }
        self.stays_protected(cx.author, id, parent)?;
        if let Some(p) = parent {
            if self.store.is_ancestor_or_self(id, p) {
                return Err(Reason::Cycle);
            }
            if depth(&self.store, p) + 1 + self.height(id) > self.depth_limit {
                return Err(too_deep(id, self.depth_limit));
            }
        }
        let old = self.store.parent(id);
        let old_place = old.map(|_| self.store.node(id).place);
        cx.undo.push(Op::Reparent {
            id: Target::Existing(id),
            parent: old.map_or(Target::Root, Target::Existing),
            index: old_place,
            keep_world,
        });
        let place = Some(self.place_for(cx, index)?);
        let r = if keep_world {
            self.store.set_parent_keep_world(id, parent, place)
        } else {
            self.store.set_parent(id, parent, place)
        };
        r.map_err(|e| self.store_reason(ComponentId::TRANSFORM, e))?;
        let v = version(cx.entry, i);
        self.touch(id, v);
        cx.fp.reparented.push((id, keep_world));
        Ok(())
    }

    /// Refuses a move of `id` to under `parent` that takes something out from under somebody else's protection (7.8), unless
    /// the author made all that loses it.
    fn stays_protected(&self, author: MemberKey, id: ObjectId, parent: Option<ObjectId>) -> Result<(), Reason> {
        let own = |x| self.store.get::<Protection>(x).is_some();
        // Its own goes with it, and covers what is under it.
        if own(id) {
            return Ok(());
        }
        let Some(owner) = self.protected_by(id).filter(|o| *o != author) else { return Ok(()) };
        if parent.and_then(|p| self.protected_by(p)) == Some(owner) {
            return Ok(());
        }
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            if own(x) {
                continue;
            }
            if self.store.node(x).creator != author {
                return Err(Reason::Protected { owner });
            }
            stack.extend(self.store.children(x));
        }
        Ok(())
    }

    /// The same for an undelete of `back`, deleted objects with parents first, whose topmost goes under `parent` (7.8). Each is
    /// asked for itself whose protection it was under at its delete. The place it comes back to says nothing about that: what
    /// was above it may have moved meanwhile, and two deletes of one transaction come back together.
    fn comes_back_protected(
        &self,
        author: MemberKey,
        back: &[ObjectId],
        parent: Option<ObjectId>,
    ) -> Result<(), Reason> {
        let own = |t: &Tombstone| t.rows.iter().any(|r| r.0 == ids::PROTECTION);
        let anothers = |t: &Tombstone| t.owner.filter(|o| *o != author && t.node.creator != author && !own(t));
        if back.iter().all(|x| anothers(&self.tombstones[x]).is_none()) {
            return Ok(());
        }
        let above = parent.and_then(|p| self.protected_by(p));
        let mut now: BTreeMap<ObjectId, Option<MemberKey>> = BTreeMap::new();
        for (k, x) in back.iter().enumerate() {
            let t = &self.tombstones[x];
            let by = match t.parent {
                _ if own(t) => t.owner,
                Some(p) if k > 0 => now.get(&p).copied().flatten(),
                _ => above,
            };
            if let Some(owner) = anothers(t).filter(|o| by != Some(*o)) {
                return Err(Reason::Protected { owner });
            }
            now.insert(*x, by);
        }
        Ok(())
    }

    /// How many levels the deepest descendant of `id` is below it. Iterative.
    fn height(&self, id: ObjectId) -> u32 {
        let mut max = 0;
        let mut stack = vec![(id, 0u32)];
        while let Some((x, d)) = stack.pop() {
            max = max.max(d);
            if d <= DEPTH_LIMIT_MAX {
                stack.extend(self.store.children(x).map(|c| (c, d + 1)));
            }
        }
        max
    }

    /// Moves an object's version to `v` (7.3).
    pub(crate) fn touch(&mut self, id: ObjectId, v: Version) {
        let n = Node { version_entry: v.entry.0.0, version_op: v.op, ..self.store.node(id) };
        self.store.set_node_record(id, &n);
    }

    fn store_reason(&self, c: ComponentId, e: pe_core::Error) -> Reason {
        match e {
            pe_core::Error::OutOfRange { .. } => Reason::OutOfRange,
            pe_core::Error::Cycle { .. } => Reason::Cycle,
            pe_core::Error::InvalidValue { field, .. } => {
                let idx = self
                    .store
                    .registry()
                    .get(c)
                    .and_then(|d| d.fields().iter().position(|f| f.name == field))
                    .map_or(u32::MAX, |p| p as u32);
                invalid_field(c, idx)
            }
            _ => invalid_field(c, u32::MAX),
        }
    }
}

/// A tombstone for `d` as `store` holds it (7.5): its rows, versions, place, last world transform and whose protection it
/// is under.
///
/// Without the cells ([`World::place_stones`]).
///
/// Not its `BodyState`: that row is as of the last cut this machine wrote, and which cuts those are is its own affair (a
/// re-step roots few of them, a re-run all). A live row is written again before each root and a tombstone never is, so two
/// machines with one world signed different roots until it expired (@harness-eng's desync, 2026-12-22).
pub(crate) fn tombstone_of(
    store: &pe_sim::SimStore,
    d: ObjectId,
    by: EntryRef,
    frame: Frame,
    expires: Frame,
) -> Tombstone {
    let rows = store
        .registry()
        .iter()
        .filter(|desc| desc.id() != ComponentId::NODE && desc.id() != ids::BODY_STATE)
        .filter_map(|desc| {
            let row = store.get_raw(desc.id(), d)?;
            Some((desc.id(), row.to_vec(), store.row_version(desc.id(), d).unwrap_or_default()))
        })
        .collect();
    let modes = Vec::new();
    let node = store.node(d);
    let (parent, owner, world) = (node.parent.some(), protector(store, d), store.world_transform(d));
    Tombstone { by, frame, expires, cell: None, elsewhere: Vec::new(), parent, owner, world, node, rows, modes }
}

pub(crate) fn node_version(n: &Node) -> Version {
    Version { entry: EntryRef(Hash(n.version_entry)), op: n.version_op }
}

pub(crate) fn read_pod<T: bytemuck::Pod>(b: &[u8]) -> Option<T> {
    (b.len() == size_of::<T>()).then(|| bytemuck::pod_read_unaligned(b))
}

/// Whose object `id` is (7.8): its own `Protection`'s owner, else its nearest protected ancestor's.
pub(crate) fn protector(store: &pe_sim::SimStore, id: ObjectId) -> Option<MemberKey> {
    let mut at = id;
    for _ in 0..=DEPTH_LIMIT_MAX {
        if let Some(p) = store.get::<Protection>(at) {
            return Some(p.owner);
        }
        at = store.parent(at)?;
    }
    None
}
