//! The edit payload (world-model.md 7.1) and its canonical codec.
//!
//! Every integer is little-endian; an `ObjectId` or `ComponentId` is its `u128`; options and bools are one byte, 0 or
//! 1; text is a `u16` length and UTF-8; byte strings are a `u32` length and the bytes; lists are a `u32` count and the
//! items. Decoding is total and strict: any other byte string (a bad tag, a flag of 2, a zero id, a length past the
//! end, trailing bytes, a limit broken) is refused, never panics, and each value has exactly one encoding, so
//! `encode(decode(b)) == b` for every accepted `b` (5.3).
//!
//! `Register` and `CommitScript` (7.9, slice D) carry a script version's component descriptions and its modules row.
//! Not in M1: `Local` or `Session` classes, which no edit creates (3.1).

use pe_core::commit::Hasher;
use pe_core::{ChainId, EntryRef, Frame, Hash, LineId, MemberKey, ObjectId};
use pe_seams::Version;
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, Place};

use crate::components::BlobRef;
use crate::script::BuildFailure;

/// The most ops a transaction may have (7.1).
pub const MAX_OPS: usize = 4096;
/// The most objects a transaction may create, counting each `Create` and every object of each `Copy`'s subtree (7.1;
/// @coordinator-opus). The one authoritative bound: pe-api uses it. Raise it only with a measured
/// reason. Over it, the transaction is refused with `TooLarge`.
pub const MAX_NEW_OBJECTS: usize = 65_536;
/// The most collision shapes (`Shape` rows, whatever object carries them) an edit may leave in the world (7.1). An edit
/// that would leave more, and more than the world had, is refused whole with `TooManyShapes`; one that adds none
/// always passes. Measured on the slowest M1 machine, the user's laptop (i7-8650U), with every ball of the pit awake:
/// stepping 520 shapes takes about half a frame period there (the M1 recording's stalls, 2026-11-20;
/// @coordinator-opus). A constant of this build, so the build id's source hash covers it: members of one
/// session all run the same sources (app.md 4). It moves only with a new measurement.
///
/// The friend test 11-27 (user, a stress test): x100, 52,000. A world with a `Limits` row uses that
/// row's value instead (`World::shape_limit`), which an edit can change mid-session.
pub const MAX_SHAPES: usize = 52_000;
/// The `precondition` index a `Stale` refusal carries when an op's own check failed rather than a listed
/// precondition: a `Copy` whose source subtree no longer has the `size` its author saw (7.1).
pub const OWN_CHECK: u32 = u32::MAX;
/// The most bytes of row data a transaction may carry, apart from blobs (7.1).
pub const MAX_ROW_BYTES: usize = 1 << 20;
/// The longest encoded transaction: the entry's `MAX_PAYLOAD`, less room for [`crate::branch::MAX_REISSUE_DEPTH`]
/// re-issue prefixes, so any edit can be re-issued across that many branches (@diverge-eng's L1 on F3 L3). Longer
/// bytes do not decode (`Malformed`).
pub const MAX_EDIT_BYTES: usize =
    pe_seams::MAX_PAYLOAD - crate::branch::MAX_REISSUE_DEPTH * crate::branch::REISSUE_PREFIX;
/// The longest `label`, in bytes (7.1).
pub const MAX_LABEL: usize = 200;
/// The longest agent `harness` name, in bytes (7.1).
pub const MAX_HARNESS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    pub actor: Actor,
    pub label: Option<String>,
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<Op>,
    pub blobs: Vec<BlobRef>,
    /// The bytes of the blobs the ops introduce that travel in the entry (3.4, [`crate::inline::is_carried`]),
    /// inside the signed entry: inline-class ones (1 to 256 bytes) and carried simulation ones (to 960 KiB), in one
    /// list in ascending order of hash. Apply refuses a blob no op introduces, inline-class bytes over 16 KiB in all
    /// ([`crate::inline::MAX_INLINE_BYTES`]; pe-api's 8 KiB first) and carried bytes over 960 KiB
    /// ([`crate::inline::MAX_CARRIED_BYTES`]; pe-api's 768 KiB first).
    pub inline: Vec<Vec<u8>>,
}

/// Who produced the transaction (7.1). An honest client's statement: permissions come from the author alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    Person,
    Agent { harness: String, principal: MemberKey, requested_by: Option<MemberKey> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Precondition {
    /// The row's edit version the author read.
    Version {
        id: ObjectId,
        component: ComponentId,
        instance: u16,
        is: Version,
    },
    /// The object version the author read: nothing about the object was edited since.
    ObjectVersion {
        id: ObjectId,
        is: Version,
    },
    Exists(ObjectId),
    Absent(ObjectId),
    /// `Hash::of("pe.content", row bytes)` of the row as the author read it; stale if any writer changed it.
    /// Never of a `BodyState`, which apply refuses as `Invalid`: its bytes depend on which cuts a machine wrote.
    Content {
        id: ObjectId,
        component: ComponentId,
        instance: u16,
        hash: Hash,
    },
    /// The object's direct children are those the author saw, whatever their order: `is` is their mark
    /// ([`crate::WorldSnapshot::children_mark`]), 0 for none. For a delete, which takes along what is there: no version of
    /// the object says that something was put under it. Stale if they are others now.
    Children {
        id: ObjectId,
        is: u128,
    },
}

/// An object an op names: an existing one, the `k`-th this transaction creates, or the world's root (for a parent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Existing(ObjectId),
    New(u32),
    Root,
}

/// A component row given whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub component: ComponentId,
    pub instance: u16,
    pub bytes: Vec<u8>,
}

impl Row {
    /// `row`, the first instance of its component.
    pub fn of<T: pe_sim::Component>(row: &T) -> Row {
        Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(row).to_vec() }
    }
}

/// The asset a `CommitScript` commits to (7.9; @coordinator-opus): an existing asset, or a new one
/// whose id is derived from the creating entry and `k`, its index among the entry's new assets
/// ([`crate::script::asset_created`]), as a new object's is. No op names a new asset's id itself, so a modified client
/// can't squat on another's pending id. `Existing` may name a removed script (7.9a), which then starts from no version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetTarget {
    Existing([u8; 32]),
    New(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Creates object `new` (its id derives from the entry and `new`, 2.1) under `parent`, at the place `index`
    /// among its children, with `rows`. `None` is behind every child there is: each machine works that place out of the
    /// entry alone (`Place::last`). To put it between two others, the author takes a place between theirs
    /// ([`pe_sim::SimStore::place_at`]), so nobody needs the list to judge the edit (3.3).
    Create { new: u32, parent: Target, index: Option<Place>, rows: Vec<Row> },
    /// Deletes the object and its subtree (7.5).
    Delete { id: Target },
    /// Adds or overwrites a row.
    SetRow { id: Target, row: Row },
    /// Sets one field, by its index in the component's description (fields sorted by offset), to `value`.
    SetField { id: Target, component: ComponentId, instance: u16, field: u16, value: Vec<u8> },
    /// Removes one component instance: the row at `component` and `instance`, if its instance tag is `tag`
    /// ([`row_tag`]). If that instance is already gone (no row, or a row added again since, with another tag), the op
    /// changes nothing and its outcome notes "no effect" (7.6), so a stale remove cannot take out a later row.
    RemoveRow { id: Target, component: ComponentId, instance: u16, tag: u128 },
    /// Moves `id` under `parent` to the place `index`, as [`Op::Create`]'s. `keep_world` keeps its world pose; otherwise its local
    /// transform is kept (3.3).
    Reparent { id: Target, parent: Target, index: Option<Place>, keep_world: bool },
    /// Copies `source` and its subtree under `parent`. The copies take `New` indices `new .. new + size` in
    /// depth-first order, children in their order (7.1). `size` is the number of objects in the subtree as the author
    /// read it. If the subtree has another size now, the indices would name other objects, so the op is refused as
    /// `Stale` with `precondition` [`OWN_CHECK`] (@coordinator-opus). And so it is if as many others are there now, or the same in
    /// another order: `of` is the mark of those the author read ([`copied_mark`]; @api-eng). 0 is for a new object alone, all of
    /// whose subtree this transaction makes; of an existing one it is `Invalid`.
    Copy { source: Target, new: u32, parent: Target, index: Option<Place>, size: u32, of: u128 },
    /// Restores a deleted subtree from its tombstones, with the same ids (7.5).
    Undelete { id: ObjectId },
    /// Brings `id` back as it was, with these rows, by whom and when it was made, and takes it out first if it is here. The author's
    /// [`crate::Input::Calls`] behind it takes it out everywhere else ([`crate::called`], 7.8c). Only an admin's, and once all began anew ([`crate::stands`]) also that of whoever may change
    /// what others made; `parent` and `index` as [`Op::Create`]'s.
    Bring { id: ObjectId, parent: Target, index: Option<Place>, creator: MemberKey, made: u32, rows: Vec<Row> },
    /// Registers a script version's components, its tag included, with the transaction's one `CommitScript` (7.9).
    /// `modes`: the component-wide per-player modes its schema declares (logic.md 7.4), beside the descriptions and
    /// never in them, in one encoding ([`crate::per_player::Declared`]).
    Register { components: Vec<ComponentDesc>, modes: Vec<crate::per_player::Declared> },
    /// Commits a version of script `script` (an asset id): writes its modules row and re-keys the old version's rows
    /// (7.9). `base` is the version the author edited (`None`: a new script); `activate_at` must be the entry's stamp.
    /// `archive` is the version's source, a canonical archive (logic.md 4.1a), carried inside the entry so every
    /// machine that applies the commit (live, re-simulating, replaying) holds it (7.9); `source` is its reference,
    /// whose hash is the version V. Only `archive` is encoded: decoding derives `source` from it, so the two always
    /// agree on the wire. Build one with [`Op::commit_script`].
    CommitScript {
        script: AssetTarget,
        base: Option<Version>,
        source: BlobRef,
        archive: bytes::Bytes,
        toolchain: Hash,
        sdk: Hash,
        author_module: Hash,
        activate_at: u64,
        /// The version is a local script's (logic.md 7.5): it becomes the current one in this commit, with no
        /// attestation. Op tag 17 when set, else 9 as before.
        local: bool,
    },
    /// A voter's attestation that it built version `version` (V) of script `script` into module `module`, passing
    /// every check of logic.md 6.2 step 3 (6.2a; 7.9). The only op of its transaction; it needs no `EDIT`, only to
    /// be a voter of the pending commit.
    AttestBuild { script: [u8; 32], version: Hash, module: Hash },
    /// A voter's statement that its build of version `version` (V) of script `script` failed, after its local
    /// retries (logic.md 6.2a item 2; 7.9): why, this machine's toolchain and SDK hashes, and the module hash a
    /// `Mismatch` built. Never compiler output. The only op of its transaction; it needs no `EDIT`.
    BuildFailed {
        script: [u8; 32],
        version: Hash,
        reason: BuildFailure,
        toolchain: Hash,
        sdk: Hash,
        module: Option<Hash>,
    },
    /// Sets the per-player mode of field `field` of `component` on object `id` (logic.md 7.4): decoupled with a
    /// selector, desynchronized (locked), or `None`, synchronized, which removes the object's row and falls back to
    /// the component-wide one. Under the object's edit right; never on a hand or a player body.
    SetFieldMode { id: Target, component: ComponentId, field: u16, mode: Option<crate::per_player::ModeRow> },
    /// `SetField` with whose value it sets ([`Scope`]; logic.md 7.4). A plain `SetField` is [`Scope::ByMode`].
    SetFieldIn { id: Target, component: ComponentId, instance: u16, field: u16, value: Vec<u8>, scope: Scope },
    /// Points element `element` of the `ObjectRef` field `field` at `to` (3.2): an existing object, one this transaction
    /// creates, also in a later op, or nothing (`Root`). `Invalid` if no op of the transaction creates `New(k)`. Nothing
    /// is checked about an existing object, which may be gone by now: a link to a missing object counts as empty.
    SetLink { id: Target, component: ComponentId, instance: u16, field: u16, element: u32, to: Target },
    /// The inverse of an edit that set a member's own per-player value (logic.md 7.4): `member`'s feed row of the
    /// field back to `row`, or removed. Only `member`'s own entry applies it, so no one sets another's input.
    RestoreFeed {
        id: ObjectId,
        component: ComponentId,
        field: u16,
        member: MemberKey,
        row: Option<crate::per_player::FeedValue>,
    },
    /// Pins where a cycle of script reads breaks (logic.md 3.5; pe-world `cycle_pins`): `script`'s system `system`
    /// reading `component`, or only its field `field` (by name). `Some(Cut)` cuts a cycle through that read there,
    /// `Some(Kept)` keeps it this step against the script's own `prev`, and `None` removes the row. Under the world's
    /// edit right, the right to edit the script; the script must be one the world has, current or pending. Op tag 13
    /// without a field, 16 with one, so edits recorded before field rows decode as they did.
    SetCycleBreak {
        script: crate::script::AssetId,
        system: String,
        component: ComponentId,
        field: Option<String>,
        pin: Option<crate::cycle_pins::PinRow>,
    },
    /// Takes script `script` out of the world with its data on every object (7.9a). `base` is a version of it the author
    /// saw: the one in use, the idle entry's, or one waiting to activate. Refused as `Stale` if it's none of these by now. The only op
    /// of its transaction. Its inverse is empty: a rollback undoes it, an undo doesn't yet.
    RemoveScript { script: crate::script::AssetId, base: Version },
    /// Commits a version of a player's shader (7.9c) and moves the old one's rows, in this commit: nobody votes, since
    /// nothing runs. `archive` is its block ([`crate::shader::Shader::pack`]), from which every machine works out its
    /// component, so there's no `Register`; `source` is the block's reference, as a script's. Build one with
    /// [`Op::commit_shader`].
    CommitShader { script: AssetTarget, base: Option<Version>, source: BlobRef, archive: bytes::Bytes },
    /// Points field `field`, which takes a shader ([`pe_sim::LinkType::Shader`]), at `to`: an asset by its id, or the one
    /// this transaction commits, whose id nobody can know before the entry is signed. `Invalid` if it commits none there.
    SetAsset { id: Target, component: ComponentId, instance: u16, field: u16, to: AssetTarget },
}

/// Whose value a field edit sets (logic.md 7.4; the user's ruling A, 2026-11-28: "a hand edit of a per-player field
/// changes the editor's own value, sent as their input; 'set default for everyone' is a separate action").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// As the field's mode is at apply: the editor's own value where it is decoupled, the shared value where it is
    /// synchronized, refused where it is desynchronized (a local value, never sent). For callers that don't know modes.
    ByMode,
    /// The editor's own value: refused unless the field is decoupled at apply.
    Mine,
    /// The shared value every player without one of their own sees, under the object's edit right.
    Everyone,
}

impl Scope {
    fn code(self) -> u8 {
        match self {
            Scope::ByMode => 0,
            Scope::Mine => 1,
            Scope::Everyone => 2,
        }
    }

    fn from_code(c: u8) -> Option<Scope> {
        match c {
            0 => Some(Scope::ByMode),
            1 => Some(Scope::Mine),
            2 => Some(Scope::Everyone),
            _ => None,
        }
    }
}

impl Op {
    /// The existing objects it may change or put something under, given to `f`. A copy leaves its source as it is.
    pub fn changes(&self, mut f: impl FnMut(ObjectId)) {
        let mut target = |t: &Target| {
            if let Target::Existing(id) = t {
                f(*id);
            }
        };
        match self {
            Op::Create { parent, .. } | Op::Copy { parent, .. } => target(parent),
            Op::Reparent { id, parent, .. } => [id, parent].into_iter().for_each(target),
            Op::Delete { id }
            | Op::SetRow { id, .. }
            | Op::SetField { id, .. }
            | Op::SetFieldIn { id, .. }
            | Op::RemoveRow { id, .. }
            | Op::SetFieldMode { id, .. }
            | Op::SetLink { id, .. }
            | Op::SetAsset { id, .. } => target(id),
            Op::Undelete { id } | Op::RestoreFeed { id, .. } => f(*id),
            Op::Bring { id, parent, .. } => {
                target(parent);
                f(*id);
            }
            Op::Register { .. }
            | Op::CommitScript { .. }
            | Op::CommitShader { .. }
            | Op::AttestBuild { .. }
            | Op::BuildFailed { .. }
            | Op::SetCycleBreak { .. }
            | Op::RemoveScript { .. } => {}
        }
    }

    /// Whether it changes the list of scripts and shaders, which everybody has whole, and nothing that lies in a place.
    pub fn is_of_scripts(&self) -> bool {
        match self {
            Op::Register { .. }
            | Op::CommitScript { .. }
            | Op::CommitShader { .. }
            | Op::AttestBuild { .. }
            | Op::BuildFailed { .. }
            | Op::SetCycleBreak { .. }
            | Op::RemoveScript { .. } => true,
            Op::Create { .. }
            | Op::Copy { .. }
            | Op::Reparent { .. }
            | Op::Delete { .. }
            | Op::SetRow { .. }
            | Op::SetField { .. }
            | Op::SetFieldIn { .. }
            | Op::RemoveRow { .. }
            | Op::SetFieldMode { .. }
            | Op::SetLink { .. }
            | Op::SetAsset { .. }
            | Op::Undelete { .. }
            | Op::RestoreFeed { .. }
            | Op::Bring { .. } => false,
        }
    }

    /// A `CommitScript` whose `source` is `archive`'s reference.
    pub fn commit_script(
        script: AssetTarget,
        base: Option<Version>,
        archive: bytes::Bytes,
        toolchain: Hash,
        sdk: Hash,
        author_module: Hash,
        activate_at: u64,
    ) -> Op {
        Op::CommitScript {
            script,
            base,
            source: BlobRef::of(&archive),
            archive,
            toolchain,
            sdk,
            author_module,
            activate_at,
            local: false,
        }
    }

    /// A `CommitShader` whose `source` is `archive`'s reference.
    pub fn commit_shader(script: AssetTarget, base: Option<Version>, archive: bytes::Bytes) -> Op {
        Op::CommitShader { script, base, source: BlobRef::of(&archive), archive }
    }

    /// What a `CommitScript` or a `CommitShader` commits, to which asset: its source's reference and bytes.
    pub fn commits(&self) -> Option<(AssetTarget, BlobRef, &bytes::Bytes)> {
        match self {
            Op::CommitScript { script, source, archive, .. } | Op::CommitShader { script, source, archive, .. } => {
                Some((*script, *source, archive))
            }
            _ => None,
        }
    }

    /// This `CommitScript` as a local script's (logic.md 7.5). Any other op is returned as it is.
    pub fn as_local(mut self) -> Op {
        if let Op::CommitScript { local, .. } = &mut self {
            *local = true;
        }
        self
    }
}

/// The most components one `Register` may carry.
pub const MAX_REGISTER: usize = 256;

/// The instance tag of a row that op `op` of an entry adds (7.6): `BLAKE3("pe.row" ‖ line ‖ author ‖ chain ‖ seq ‖
/// op)[..16]`, from the same coordinates as [`ObjectId::created`], so an author can name a row its own transaction
/// adds. A row no edit added has tag 0. Comparisons are only within one object, component and instance, so a tag
/// need not be unique beyond that.
pub fn row_tag(line: LineId, author: MemberKey, chain: ChainId, seq: u64, op: u32) -> u128 {
    let mut h = Hasher::new("pe.row");
    h.write_hash(&line.0).write(&author.0).write_hash(&chain.0).write_u64(seq).write_u32(op);
    let h = h.finish().0;
    let mut b = [0; 16];
    b.copy_from_slice(&h[..16]);
    // Zero means "no edit added it", so an edit's tag is never zero.
    u128::from_le_bytes(b).max(1)
}

/// The mark of what a copy takes, in the order of [`crate::World::copied_with`], for [`Op::Copy`]: never 0. Where they hang is no
/// part of it: each number still means the same object, and the copy looks as they do when it is made.
pub fn copied_mark(ids: &[ObjectId]) -> u128 {
    let mut h = Hasher::new("pe.copied");
    ids.iter().for_each(|x| _ = h.write_u128(x.to_u128()));
    let h = h.finish().0;
    let mut b = [0; 16];
    b.copy_from_slice(&h[..16]);
    u128::from_le_bytes(b).max(1)
}

/// The context of [`Precondition::Content`] hashes.
pub const CONTENT_CONTEXT: &str = "pe.content";

/// The content hash of a row's bytes, as [`Precondition::Content`] names it.
pub fn content_hash(row: &[u8]) -> Hash {
    Hash::of(CONTENT_CONTEXT, row)
}

// ---- encoding ------------------------------------------------------------------------------------------------------

pub(crate) struct W(pub(crate) Vec<u8>);

impl W {
    pub(crate) fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub(crate) fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn u128(&mut self, v: u128) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(crate) fn raw(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }
    pub(crate) fn len(&mut self, n: usize) {
        self.u32(u32::try_from(n).unwrap_or(u32::MAX));
    }
    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.raw(b);
    }
    pub(crate) fn text(&mut self, s: &str) {
        self.u16(u16::try_from(s.len()).unwrap_or(u16::MAX));
        self.raw(s.as_bytes());
    }
    pub(crate) fn id(&mut self, id: ObjectId) {
        self.u128(id.to_u128());
    }
    fn rows(&mut self, rows: &[Row]) {
        self.len(rows.len());
        for r in rows {
            self.u128(r.component.0);
            self.u16(r.instance);
            self.bytes(&r.bytes);
        }
    }
    fn asset(&mut self, a: &AssetTarget) {
        match a {
            AssetTarget::Existing(a) => {
                self.u8(0);
                self.raw(a);
            }
            AssetTarget::New(k) => {
                self.u8(1);
                self.raw(&k.to_le_bytes());
            }
        }
    }
    /// What a script's commit and a shader's begin with.
    fn commit(&mut self, script: &AssetTarget, base: &Option<Version>, archive: &[u8]) {
        self.asset(script);
        match base {
            None => self.u8(0),
            Some(v) => {
                self.u8(1);
                self.version(v);
            }
        }
        // The archive, not its reference: the reference is derived on decoding (7.9).
        self.len(archive.len());
        self.raw(archive);
    }
    pub(crate) fn opt_place(&mut self, v: Option<Place>) {
        match v {
            None => self.u8(0),
            Some(p) => {
                self.u8(1);
                self.u128(p.to_u128());
            }
        }
    }
    pub(crate) fn version(&mut self, v: &Version) {
        self.raw(&v.entry.0.0);
        self.u32(v.op);
    }
    pub(crate) fn target(&mut self, t: Target) {
        match t {
            Target::Existing(id) => {
                self.u8(0);
                self.id(id);
            }
            Target::New(k) => {
                self.u8(1);
                self.u32(k);
            }
            Target::Root => self.u8(2),
        }
    }
}

impl Transaction {
    /// Whether it changes the list of scripts and does, or asks for, anything of an object besides. Where nobody has all objects such an
    /// edit is refused (world-model.md 7.9): whoever lacks one of them can judge none of it, and would miss the script.
    pub fn mixes_scripts_and_objects(&self) -> bool {
        self.ops.iter().any(Op::is_of_scripts)
            && (!self.preconditions.is_empty() || !self.ops.iter().all(Op::is_of_scripts))
    }

    /// The existing objects its ops may change or put something under ([`Op::changes`]).
    pub fn changes(&self) -> std::collections::BTreeSet<ObjectId> {
        let mut out = std::collections::BTreeSet::new();
        for op in &self.ops {
            op.changes(|id| {
                out.insert(id);
            });
        }
        out
    }

    /// Sets every `CommitScript`'s `activate_at` to `frame`, which must be the frame the entry is applied at (its
    /// stamp), or the commit is refused `Invalid` (7.9). The submitting machine calls it with the entry's stamp before
    /// encoding, since only it knows that frame (with stamp-ahead, the present plus a lead); a dry run calls it with
    /// its own frame (@engine-architect, agreed with @api-eng).
    pub fn set_activation(&mut self, frame: Frame) {
        for op in &mut self.ops {
            if let Op::CommitScript { activate_at, .. } = op {
                *activate_at = frame.0;
            }
        }
    }

    /// The canonical bytes. A transaction that breaks a limit encodes, but its bytes do not decode.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        match &self.actor {
            Actor::Person => w.u8(0),
            Actor::Agent { harness, principal, requested_by } => {
                w.u8(1);
                w.text(harness);
                w.raw(&principal.0);
                match requested_by {
                    None => w.u8(0),
                    Some(k) => {
                        w.u8(1);
                        w.raw(&k.0);
                    }
                }
            }
        }
        match &self.label {
            None => w.u8(0),
            Some(l) => {
                w.u8(1);
                w.text(l);
            }
        }
        w.len(self.preconditions.len());
        for p in &self.preconditions {
            match p {
                Precondition::Version { id, component, instance, is } => {
                    w.u8(0);
                    w.id(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.version(is);
                }
                Precondition::ObjectVersion { id, is } => {
                    w.u8(1);
                    w.id(*id);
                    w.version(is);
                }
                Precondition::Exists(id) => {
                    w.u8(2);
                    w.id(*id);
                }
                Precondition::Absent(id) => {
                    w.u8(3);
                    w.id(*id);
                }
                Precondition::Content { id, component, instance, hash } => {
                    w.u8(4);
                    w.id(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.raw(&hash.0);
                }
                Precondition::Children { id, is } => {
                    w.u8(5);
                    w.id(*id);
                    w.u128(*is);
                }
            }
        }
        w.len(self.ops.len());
        for op in &self.ops {
            match op {
                Op::Create { new, parent, index, rows } => {
                    w.u8(0);
                    w.u32(*new);
                    w.target(*parent);
                    w.opt_place(*index);
                    w.rows(rows);
                }
                Op::Delete { id } => {
                    w.u8(1);
                    w.target(*id);
                }
                Op::SetRow { id, row } => {
                    w.u8(2);
                    w.target(*id);
                    w.u128(row.component.0);
                    w.u16(row.instance);
                    w.bytes(&row.bytes);
                }
                Op::SetField { id, component, instance, field, value } => {
                    w.u8(3);
                    w.target(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.u16(*field);
                    w.bytes(value);
                }
                Op::RemoveRow { id, component, instance, tag } => {
                    w.u8(4);
                    w.target(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.u128(*tag);
                }
                Op::Reparent { id, parent, index, keep_world } => {
                    w.u8(5);
                    w.target(*id);
                    w.target(*parent);
                    w.opt_place(*index);
                    w.u8(*keep_world as u8);
                }
                Op::Copy { source, new, parent, index, size, of } => {
                    w.u8(6);
                    w.target(*source);
                    w.u32(*new);
                    w.target(*parent);
                    w.opt_place(*index);
                    w.u32(*size);
                    w.u128(*of);
                }
                Op::Undelete { id } => {
                    w.u8(7);
                    w.id(*id);
                }
                Op::Bring { id, parent, index, creator, made, rows } => {
                    w.u8(25);
                    w.id(*id);
                    w.target(*parent);
                    w.opt_place(*index);
                    w.raw(&creator.0);
                    w.u32(*made);
                    w.rows(rows);
                }
                Op::Register { components, modes } => {
                    w.u8(8);
                    w.len(components.len());
                    for d in components {
                        w.u128(d.id().0);
                        w.text(d.name());
                        w.len(d.fields().len());
                        for f in d.fields() {
                            w.text(&f.name);
                            w.u8(crate::tree::field_byte(f));
                            w.u32(f.offset);
                            w.u32(f.count);
                            w.text(f.note());
                        }
                    }
                    w.len(modes.len());
                    let mut b = Vec::new();
                    for d in modes {
                        crate::per_player::declared_bytes(&mut b, d);
                    }
                    w.raw(&b);
                }
                Op::CommitScript {
                    script, base, archive, toolchain, sdk, author_module, activate_at, local, ..
                } => {
                    w.u8(if *local { 17 } else { 9 });
                    w.commit(script, base, archive);
                    w.raw(&toolchain.0);
                    w.raw(&sdk.0);
                    w.raw(&author_module.0);
                    w.raw(&activate_at.to_le_bytes());
                }
                Op::AttestBuild { script, version, module } => {
                    w.u8(10);
                    w.raw(script);
                    w.raw(&version.0);
                    w.raw(&module.0);
                }
                Op::SetFieldMode { id, component, field, mode } => {
                    w.u8(12);
                    w.target(*id);
                    w.u128(component.0);
                    w.u16(*field);
                    let mut b = Vec::new();
                    crate::per_player::encode_mode(&mut b, mode);
                    w.raw(&b);
                }
                Op::SetCycleBreak { script, system, component, field, pin } => {
                    w.u8(if field.is_some() { 16 } else { 13 });
                    w.raw(script);
                    w.text(system);
                    w.u128(component.0);
                    if let Some(f) = field {
                        w.text(f);
                    }
                    w.u8(match pin {
                        None => 0,
                        Some(crate::cycle_pins::PinRow::Cut) => 1,
                        Some(crate::cycle_pins::PinRow::Kept) => 2,
                    });
                }
                Op::SetFieldIn { id, component, instance, field, value, scope } => {
                    w.u8(14);
                    w.target(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.u16(*field);
                    w.bytes(value);
                    w.u8(scope.code());
                }
                Op::SetLink { id, component, instance, field, element, to } => {
                    w.u8(18);
                    w.target(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.u16(*field);
                    w.u32(*element);
                    w.target(*to);
                }
                Op::SetAsset { id, component, instance, field, to } => {
                    w.u8(24);
                    w.target(*id);
                    w.u128(component.0);
                    w.u16(*instance);
                    w.u16(*field);
                    w.asset(to);
                }
                Op::CommitShader { script, base, archive, .. } => {
                    w.u8(23);
                    w.commit(script, base, archive);
                }
                Op::RemoveScript { script, base } => {
                    w.u8(19);
                    w.raw(script);
                    w.version(base);
                }
                Op::RestoreFeed { id, component, field, member, row } => {
                    w.u8(15);
                    w.id(*id);
                    w.u128(component.0);
                    w.u16(*field);
                    w.raw(&member.0);
                    match row {
                        None => w.u8(0),
                        Some(r) => {
                            w.u8(1);
                            w.bytes(&r.value);
                            w.raw(&r.frame.0.to_le_bytes());
                            w.u32(r.index);
                        }
                    }
                }
                Op::BuildFailed { script, version, reason, toolchain, sdk, module } => {
                    w.u8(11);
                    w.raw(script);
                    w.raw(&version.0);
                    w.u8(reason.code());
                    w.raw(&toolchain.0);
                    w.raw(&sdk.0);
                    match module {
                        None => w.u8(0),
                        Some(m) => {
                            w.u8(1);
                            w.raw(&m.0);
                        }
                    }
                }
            }
        }
        w.len(self.blobs.len());
        for b in &self.blobs {
            w.raw(&b.hash);
            w.raw(&b.len.to_le_bytes());
        }
        // The inline blobs last, and only when there are any (3.4), so a transaction without them encodes as it
        // always did: its entry, and the ids derived from it, are unchanged.
        if !self.inline.is_empty() {
            w.len(self.inline.len());
            for b in &self.inline {
                w.len(b.len());
                w.raw(b);
            }
        }
        w.0
    }

    /// Decodes canonical bytes. `None` for anything else (7.6 step 1: `Malformed`).
    pub fn decode(bytes: &[u8]) -> Option<Transaction> {
        if bytes.len() > MAX_EDIT_BYTES {
            return None;
        }
        let mut r = R { b: bytes, row_bytes: 0 };
        let tx = r.transaction()?;
        r.b.is_empty().then_some(tx)
    }
}

// ---- decoding ------------------------------------------------------------------------------------------------------

pub(crate) struct R<'a> {
    pub(crate) b: &'a [u8],
    pub(crate) row_bytes: usize,
}

impl<'a> R<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.b.len() {
            return None;
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Some(h)
    }
    pub(crate) fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    pub(crate) fn flag(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.arr()?))
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.arr()?))
    }
    pub(crate) fn u128(&mut self) -> Option<u128> {
        Some(u128::from_le_bytes(self.arr()?))
    }
    pub(crate) fn id(&mut self) -> Option<ObjectId> {
        ObjectId::from_u128(self.u128()?).some()
    }
    pub(crate) fn component(&mut self) -> Option<ComponentId> {
        Some(ComponentId(self.u128()?))
    }
    pub(crate) fn key(&mut self) -> Option<MemberKey> {
        Some(MemberKey(self.arr()?))
    }
    /// A count of items each at least `min` bytes long, so a count can never ask for more than the bytes left.
    pub(crate) fn count(&mut self, min: usize, max: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        (n <= max && n.checked_mul(min)? <= self.b.len()).then_some(n)
    }
    pub(crate) fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        self.row_bytes = self.row_bytes.checked_add(n)?;
        if self.row_bytes > MAX_ROW_BYTES {
            return None;
        }
        Some(self.take(n)?.to_vec())
    }
    pub(crate) fn text(&mut self, max: usize) -> Option<String> {
        let n = self.u16()? as usize;
        if n > max {
            return None;
        }
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn asset(&mut self) -> Option<AssetTarget> {
        Some(match self.u8()? {
            0 => AssetTarget::Existing(self.arr()?),
            1 => AssetTarget::New(u32::from_le_bytes(self.arr()?)),
            _ => return None,
        })
    }
    /// What a script's commit and a shader's begin with.
    fn commit(&mut self) -> Option<(AssetTarget, Option<Version>, bytes::Bytes)> {
        let script = self.asset()?;
        let base = if self.flag()? { Some(self.version()?) } else { None };
        // Not row bytes: the payload's own bound limits it, and apply refuses it over `MAX_SOURCE_BYTES` as `TooLarge`
        // (7.9).
        let n = self.u32()? as usize;
        Some((script, base, bytes::Bytes::copy_from_slice(self.take(n)?)))
    }
    pub(crate) fn opt_place(&mut self) -> Option<Option<Place>> {
        Some(if self.flag()? { Some(Place::from_u128(self.u128()?)) } else { None })
    }
    pub(crate) fn version(&mut self) -> Option<Version> {
        Some(Version { entry: EntryRef(Hash(self.arr()?)), op: self.u32()? })
    }
    pub(crate) fn target(&mut self) -> Option<Target> {
        Some(match self.u8()? {
            0 => Target::Existing(self.id()?),
            1 => Target::New(self.u32()?),
            2 => Target::Root,
            _ => return None,
        })
    }

    fn rows(&mut self) -> Option<Vec<Row>> {
        let n = self.count(22, MAX_OPS)?;
        (0..n)
            .map(|_| Some(Row { component: self.component()?, instance: self.u16()?, bytes: self.bytes()? }))
            .collect()
    }

    pub(crate) fn transaction(&mut self) -> Option<Transaction> {
        let actor = match self.u8()? {
            0 => Actor::Person,
            1 => {
                let harness = self.text(MAX_HARNESS)?;
                let principal = self.key()?;
                let requested_by = if self.flag()? { Some(self.key()?) } else { None };
                Actor::Agent { harness, principal, requested_by }
            }
            _ => return None,
        };
        let label = if self.flag()? { Some(self.text(MAX_LABEL)?) } else { None };
        let n = self.count(17, MAX_OPS)?;
        let mut preconditions = Vec::with_capacity(n);
        for _ in 0..n {
            preconditions.push(match self.u8()? {
                0 => Precondition::Version {
                    id: self.id()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    is: self.version()?,
                },
                1 => Precondition::ObjectVersion { id: self.id()?, is: self.version()? },
                2 => Precondition::Exists(self.id()?),
                3 => Precondition::Absent(self.id()?),
                4 => Precondition::Content {
                    id: self.id()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    hash: Hash(self.arr()?),
                },
                5 => Precondition::Children { id: self.id()?, is: self.u128()? },
                _ => return None,
            });
        }
        let n = self.count(2, MAX_OPS)?;
        let mut ops = Vec::with_capacity(n);
        for _ in 0..n {
            ops.push(match self.u8()? {
                0 => {
                    let new = self.u32()?;
                    let parent = self.target()?;
                    let index = self.opt_place()?;
                    Op::Create { new, parent, index, rows: self.rows()? }
                }
                1 => Op::Delete { id: self.target()? },
                2 => Op::SetRow {
                    id: self.target()?,
                    row: Row { component: self.component()?, instance: self.u16()?, bytes: self.bytes()? },
                },
                3 => Op::SetField {
                    id: self.target()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    field: self.u16()?,
                    value: self.bytes()?,
                },
                4 => Op::RemoveRow {
                    id: self.target()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    tag: self.u128()?,
                },
                5 => Op::Reparent {
                    id: self.target()?,
                    parent: self.target()?,
                    index: self.opt_place()?,
                    keep_world: self.flag()?,
                },
                6 => Op::Copy {
                    source: self.target()?,
                    new: self.u32()?,
                    parent: self.target()?,
                    index: self.opt_place()?,
                    size: self.u32()?,
                    of: self.u128()?,
                },
                7 => Op::Undelete { id: self.id()? },
                25 => Op::Bring {
                    id: self.id()?,
                    parent: self.target()?,
                    index: self.opt_place()?,
                    creator: self.key()?,
                    made: self.u32()?,
                    rows: self.rows()?,
                },
                8 => {
                    let n = self.count(1, MAX_REGISTER)?;
                    let mut components = Vec::with_capacity(n);
                    for _ in 0..n {
                        let id = ComponentId(u128::from_le_bytes(self.arr()?));
                        let name = self.text(u16::MAX as usize)?;
                        let k = self.count(13, 4096)?;
                        let mut fields = Vec::with_capacity(k);
                        for _ in 0..k {
                            let fname = self.text(u16::MAX as usize)?;
                            let (kind, color) = crate::tree::field_of_byte(self.u8()?)?;
                            let offset = self.u32()?;
                            let count = self.u32()?;
                            let note = self.text(u16::MAX as usize)?;
                            let mut f = FieldDesc::new(&fname, kind, offset as usize, count).with_note(&note)?;
                            f.color = color;
                            fields.push(f);
                        }
                        let d = ComponentDesc::new(id, &name, fields.clone()).ok()?;
                        // One encoding per value: the fields as given must be the description's own, in offset order.
                        if d.fields() != fields.as_slice() {
                            return None;
                        }
                        components.push(d);
                    }
                    let n = self.count(52, crate::per_player::MAX_DECLARED)?;
                    let mut modes = Vec::with_capacity(n);
                    for _ in 0..n {
                        modes.push(crate::per_player::declared_from(&self.arr()?)?);
                    }
                    if !crate::per_player::declared_canonical(&modes, &components) {
                        return None;
                    }
                    Op::Register { components, modes }
                }
                tag @ (9 | 17) => {
                    let (script, base, archive) = self.commit()?;
                    Op::CommitScript {
                        script,
                        base,
                        source: BlobRef::of(&archive),
                        archive,
                        toolchain: Hash(self.arr()?),
                        sdk: Hash(self.arr()?),
                        author_module: Hash(self.arr()?),
                        activate_at: u64::from_le_bytes(self.arr()?),
                        local: tag == 17,
                    }
                }
                10 => Op::AttestBuild { script: self.arr()?, version: Hash(self.arr()?), module: Hash(self.arr()?) },
                11 => Op::BuildFailed {
                    script: self.arr()?,
                    version: Hash(self.arr()?),
                    reason: BuildFailure::from_code(self.u8()?)?,
                    toolchain: Hash(self.arr()?),
                    sdk: Hash(self.arr()?),
                    module: if self.flag()? { Some(Hash(self.arr()?)) } else { None },
                },
                12 => {
                    let id = self.target()?;
                    let component = self.component()?;
                    let field = self.u16()?;
                    let first = self.u8()?;
                    let mode = crate::per_player::decode_mode(first, || self.arr())?;
                    Op::SetFieldMode { id, component, field, mode }
                }
                tag @ (13 | 16) => {
                    let script = self.arr()?;
                    let system = self.text(crate::cycle_pins::MAX_SYSTEM_NAME)?;
                    if !crate::cycle_pins::valid_system(&system) {
                        return None;
                    }
                    let component = self.component()?;
                    let field = match tag {
                        16 => Some(self.text(crate::cycle_pins::MAX_FIELD_NAME)?)
                            .filter(|f| crate::cycle_pins::valid_field(f)),
                        _ => None,
                    };
                    if tag == 16 && field.is_none() {
                        return None;
                    }
                    let pin = match self.u8()? {
                        0 => None,
                        1 => Some(crate::cycle_pins::PinRow::Cut),
                        2 => Some(crate::cycle_pins::PinRow::Kept),
                        _ => return None,
                    };
                    Op::SetCycleBreak { script, system, component, field, pin }
                }
                14 => Op::SetFieldIn {
                    id: self.target()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    field: self.u16()?,
                    value: self.bytes()?,
                    scope: Scope::from_code(self.u8()?)?,
                },
                15 => {
                    let id = self.id()?;
                    let component = self.component()?;
                    let field = self.u16()?;
                    let member = self.key()?;
                    let row = match self.u8()? {
                        0 => None,
                        1 => {
                            let value = self.bytes()?;
                            if value.len() > crate::per_player::MAX_VALUE {
                                return None;
                            }
                            let frame = Frame(u64::from_le_bytes(self.arr()?));
                            Some(crate::per_player::FeedValue { value, frame, index: self.u32()? })
                        }
                        _ => return None,
                    };
                    Op::RestoreFeed { id, component, field, member, row }
                }
                18 => Op::SetLink {
                    id: self.target()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    field: self.u16()?,
                    element: self.u32()?,
                    to: self.target()?,
                },
                19 => Op::RemoveScript { script: self.arr()?, base: self.version()? },
                23 => {
                    let (script, base, archive) = self.commit()?;
                    Op::commit_shader(script, base, archive)
                }
                24 => Op::SetAsset {
                    id: self.target()?,
                    component: self.component()?,
                    instance: self.u16()?,
                    field: self.u16()?,
                    to: self.asset()?,
                },
                _ => return None,
            });
        }
        let n = self.count(40, MAX_OPS)?;
        let mut blobs = Vec::with_capacity(n);
        for _ in 0..n {
            blobs.push(BlobRef { hash: self.arr()?, len: u64::from_le_bytes(self.arr()?) });
        }
        // The inline blobs (3.4): absent when there are none, and otherwise one encoding per value, so at least one,
        // each 1 to 256 bytes, in ascending order of hash. The section is the payload's last.
        let present = !self.b.is_empty();
        let n = if present { self.count(5, crate::inline::MAX_INLINE_COUNT)? } else { 0 };
        if present && n == 0 {
            return None;
        }
        let mut inline = Vec::with_capacity(n);
        for _ in 0..n {
            let len = self.u32()? as usize;
            if len > crate::inline::MAX_CARRIED_BLOB {
                return None;
            }
            inline.push(self.take(len)?.to_vec());
        }
        if !crate::inline::canonical(&inline) {
            return None;
        }
        Some(Transaction { actor, label, preconditions, ops, blobs, inline })
    }
}
