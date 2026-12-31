//! One world's state (world-model.md 5.1): pe-sim's store of objects and component columns, the world tables, and the
//! machine's blob store.
//!
//! This first slice has the trusted construction calls (genesis and tests) and the published snapshot (`read`).
//! Entries reach the state through `apply` (section 7), which comes next and uses these same calls.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId, Pos};
use pe_seams::{GovTable, SimRate, Version};
use pe_sim::{Component, ComponentId, Node, Place, RowVersion, SimStore, WorldTransform};

use crate::components::{BlobRef, engine_registry};
use crate::input::{InputSettings, InputTables};
use crate::read::WorldSnapshot;

/// The default hierarchy depth limit (3.3): an object may be at most this many levels below its root.
pub const DEPTH_LIMIT: u32 = 256;
/// The largest depth limit a world may set (3.3).
pub const DEPTH_LIMIT_MAX: u32 = 4096;

/// A row's or an object's version (7.3) is the seam's [`Version`]. This one (all zero) means "never written by an
/// edit": genesis and objects made by trusted engine code.
pub const GENESIS: Version = Version { entry: EntryRef(Hash::ZERO), op: 0 };

/// An exclusive hold (7.2, 8.1): `hand`, owned by `member`, holds the object since `since`, until frame `until`
/// unless renewed. `hand` is `ObjectId::NONE` for an agent's grab with no hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim {
    pub hand: ObjectId,
    pub member: MemberKey,
    pub since: Frame,
    pub until: Frame,
}

/// Permission bits of a role (5.4). What each one allows is written at its constant.
pub mod perm {
    pub const EDIT: u32 = 1;
    /// Agent powers (8.1): the role bit that gives a member the right by default. Stored, not checked yet: the
    /// check comes with agent powers.
    pub const AGENT: u32 = 1 << 1;
    /// May change and delete what others made (7.8a). Whoever lacks it is a guest here ([`crate::guests`]).
    pub const OTHERS: u32 = 1 << 2;
    /// May commit scripts.
    pub const SCRIPT: u32 = 1 << 3;
    /// May let in players they have added, as guests.
    pub const ADMIT: u32 = 1 << 4;
    /// Holds every permission, whichever bits are beside it (the user, 2026-12-08).
    pub const ADMIN: u32 = 1 << 31;
    /// An editor who is no guest and no admin.
    pub const EDITOR: u32 = EDIT | OTHERS | SCRIPT;
}

// The table of roles knows the rights by their numbers alone (pe-seams doesn't know pe-world): the same ones, or this doesn't
// compile. A new right goes into both.
const _: () = {
    use pe_seams::{ADMIN_RIGHTS, GUEST_RIGHTS, ROLE_ADMIN, ROLE_ADMIT};
    assert!(ROLE_ADMIN == perm::ADMIN && ROLE_ADMIT == perm::ADMIT && GUEST_RIGHTS == perm::EDIT | perm::SCRIPT);
    assert!(ADMIN_RIGHTS == perm::ADMIN | perm::EDITOR | perm::AGENT | perm::ADMIT);
};

/// How long a tombstone lives (7.5): the unconfirmed-play bound, in seconds.
pub const TOMBSTONE_SECONDS: u64 = 60;

/// What a delete leaves of one object of the deleted subtree (7.5), for the delete-against-add-on rule and for
/// `Undelete`.
#[derive(Clone, Debug, PartialEq)]
pub struct Tombstone {
    /// The deleting edit.
    pub by: EntryRef,
    pub frame: Frame,
    /// Dropped once the current frame passes this, fixed at the delete from the rate then in effect.
    pub expires: Frame,
    /// The cell its thing lay in as it went (3.5), if it had a place: its mark hangs there (6.2a).
    pub cell: Option<CellKey>,
    /// The other cells in which something lay that went with it, from itself down, in order: an undelete brings all of that
    /// back, so whoever judges one needs these cells.
    pub elsewhere: Vec<CellKey>,
    pub parent: Option<ObjectId>,
    /// Whose protection it was under at the delete, by its own or by the nearest above it (7.8): no undelete takes it from
    /// under that one's.
    pub owner: Option<MemberKey>,
    /// Its last world transform, if it had one: where an orphaned add-on is placed.
    pub world: Option<WorldTransform>,
    /// Its `Node` row as it was: `Undelete` puts it back at its place among its siblings.
    pub node: Node,
    /// Its rows and their versions, in component-id order, less `Node` and `BodyState` (an undeleted body has none until
    /// the next cut, as a new one).
    pub rows: Vec<(ComponentId, Vec<u8>, RowVersion)>,
    /// Its object-scope per-player field modes (logic.md 7.4), in key order: an undelete puts them back. Its feed
    /// rows are not kept (they are inputs; the next publish refills them).
    pub modes: Vec<(crate::per_player::ModeKey, crate::per_player::ModeRow)>,
}

/// Why a world operation was refused. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorldError {
    /// The object does not exist (or the id is `ObjectId::NONE`).
    UnknownObject(ObjectId),
    /// An object with this id already exists (2.1: an id collision is a refusal).
    Duplicate(ObjectId),
    /// The object would sit deeper than the world's depth limit (3.3).
    TooDeep { object: ObjectId, limit: u32 },
    /// pe-sim refused the write (an invalid value, an unknown component, a cycle).
    Store(pe_core::Error),
    /// A leave by a key that holds no permission bits (2.4).
    NotAMember(MemberKey),
    /// A two-merge landing's sets don't fit ([`World::settle_landing`]): `object` is in both, a root whose parent
    /// survives, or a destroyed object's child in neither. merge.rs guarantees they fit, so this is an engine error.
    LandingSet { object: ObjectId },
    /// An admission of a key that isn't a member with no permission bits (`Admit { role: 0 }`): it would make no
    /// member, so it spawns nothing either (@neon-reviewer's F4a finding).
    NoRole(MemberKey),
}

impl From<pe_core::Error> for WorldError {
    fn from(e: pe_core::Error) -> Self {
        WorldError::Store(e)
    }
}

/// The machine's blobs (3.4), keyed by hash and shared by every world and snapshot on the machine. Bytes are
/// checked against their reference on the way in, so a stored blob always matches its name.
#[derive(Clone, Debug, Default)]
pub struct BlobStore(Arc<RwLock<Blobs>>);

type Blobs = BTreeMap<[u8; 32], Arc<[u8]>>;

impl BlobStore {
    /// Stores `bytes` and returns their reference.
    pub fn put(&self, bytes: &[u8]) -> BlobRef {
        let r = BlobRef::of(bytes);
        let mut m = self.0.write().unwrap_or_else(|e| e.into_inner());
        m.entry(r.hash).or_insert_with(|| Arc::from(bytes));
        r
    }

    /// Stores bytes that arrived for `r`, if they match it. Returns whether they did.
    pub fn put_checked(&self, r: &BlobRef, bytes: &[u8]) -> bool {
        if r.is_none() || BlobRef::of(bytes) != *r {
            return false;
        }
        self.put(bytes);
        true
    }

    /// The bytes of `r`, if this machine has them. `None` for [`BlobRef::NONE`]; every machine has the empty blob's
    /// (3.4; @engine-architect).
    pub fn get(&self, r: &BlobRef) -> Option<Arc<[u8]>> {
        if r.is_none() {
            return None;
        }
        if r.len == 0 && *r == BlobRef::of(b"") {
            return Some(Arc::from(&[][..]));
        }
        self.get_by_hash(&r.hash).filter(|b| b.len() as u64 == r.len)
    }

    /// The bytes whose hash is `hash`, if this machine has them: for a reader that has the hash alone (the renderer's
    /// meshes, whose view carries no length). Stored bytes always match their hash, so these are the blob's.
    pub fn get_by_hash(&self, hash: &[u8; 32]) -> Option<Arc<[u8]>> {
        let stored = self.0.read().unwrap_or_else(|e| e.into_inner()).get(hash).cloned();
        // The built-in meshes are in every store (3.4).
        stored.or_else(|| crate::components::BuiltinMesh::bytes(hash).map(Arc::from))
    }
}

/// A note of whoever writes the `BodyState` rows, on what they were written from, for finding later what changed since. Only
/// its writer can read it. Every write of the rows takes the note away ([`World::note_rows`] puts one there), so a writer
/// that leaves none costs a full write later, and never a wrong row.
#[derive(Clone)]
pub struct RowsOf(Arc<dyn std::any::Any + Send + Sync>);

impl RowsOf {
    pub fn new<T: std::any::Any + Send + Sync>(of: T) -> RowsOf {
        RowsOf(Arc::new(of))
    }

    /// What was noted, if it is a `T`.
    pub fn get<T: std::any::Any + Send + Sync>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl std::fmt::Debug for RowsOf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowsOf")
    }
}

/// One world.
#[derive(Clone, Debug)]
pub struct World {
    pub(crate) store: SimStore,
    pub(crate) claims: Arc<BTreeMap<ObjectId, Claim>>,
    pub(crate) blobs: BlobStore,
    pub(crate) depth_limit: u32,
    /// The agreed table of roles (5.4; pe-seams table.rs): who is a member with which role, the matrix, and what an admin
    /// chose for one player.
    pub(crate) gov: Arc<GovTable>,
    /// What `gov` gives each member: their permission bits. Every check reads these.
    pub(crate) members: Arc<BTreeMap<MemberKey, u32>>,
    pub(crate) tombstones: Arc<crate::stones::Stones>,
    pub(crate) rate: SimRate,
    /// World settings the physics takes (replica.md 8.1).
    pub(crate) gravity: [f32; 3],
    pub(crate) origin: Pos,
    /// Whether shapes built from simulation blobs, meshes and hulls (3.2), are built at all (6.6, config item 8):
    /// set when the world is founded, off by default. Off, a mesh or hull shape is unbuildable, as before blobs.
    pub(crate) blob_shapes: bool,
    /// Which kind of body players have (6.6, config item 9): set when the world is founded, walked by default.
    pub(crate) player_kind: crate::player::PlayerKind,
    /// The steps of every session before this one (6.6, config item 10): a saved domain is continuous, so a script's step
    /// count goes on where it was saved, while each session starts at frame 0.
    pub(crate) steps_before: u64,
    /// The domain's `physics_global` record, from the last `write_physics` (replica.md 3.4).
    pub(crate) physics_global: Hash,
    /// The hashes it is made of, but for the settings', for the root by cell.
    pub(crate) bodies: crate::tree::Bodies,
    /// The cut whose bodies' speeds the `BodyState` rows hold without that cut's digests ([`World::write_motion`]). Not
    /// state: no root, save or import takes it. A clone carries it, so a save restored later knows what its rows hold.
    pub(crate) motion_at: Option<Frame>,
    /// Whether the `BodyState` rows were last written with the digests of their bodies ([`World::write_physics`]), and not by the running
    /// game ([`World::write_motion`]), which leaves those of the last root in them, or none: which of the kept trees this world is like
    /// ([`crate::tree::LastTree`]). Not state, and carried by a clone.
    pub(crate) digests: bool,
    /// (Regions, step 2) Something of the world this one came from isn't here ([`World::import_part`]), so nothing says what
    /// all of it is, or all of what hangs under something: [`World::is_part`]. Not state, and carried by a clone.
    pub(crate) part: bool,
    /// Whose bodies the `BodyState` rows are ([`RowsOf`]). Not state, and carried by a clone, as `motion_at` is.
    pub(crate) rows_of: Option<RowsOf>,
    /// The objects an undelete brought back since the last write of the `BodyState` rows ([`World::brought_back`]). Not state,
    /// and carried by a clone, as `motion_at` is.
    pub(crate) brought_back: Arc<BTreeSet<ObjectId>>,
    /// The input tables (8.1): cooldowns, pending hand packs, push windows.
    pub(crate) inputs: Arc<InputTables>,
    pub(crate) input_settings: InputSettings,
    /// `Some(preset::m1_line())` if M1's disposable genesis code made this world (world-model.md 2.4): the marker a
    /// saved world carries, so a later build recognises an M1 world. In the root.
    pub(crate) m1_marker: Option<pe_core::LineId>,
    /// The world's line id (6.6, config item 2): all zero until the world has one.
    pub(crate) line: pe_core::LineId,
    /// The branch record (F3's n = 2 branch, [`crate::branch`]): the `lines` table, empty until a branch.
    pub(crate) branch: Arc<crate::branch::BranchTable>,
    /// pe-agree's settings record (6.6, config item 4): opaque bytes whose format pe-agree owns, set before the first
    /// cut and carried in the config, so a joiner takes them with the world.
    pub(crate) agree_settings: Arc<[u8]>,
    /// The modules table (5.4, 7.9): each script asset's row.
    pub(crate) modules: Arc<BTreeMap<crate::script::AssetId, crate::script::ModuleRow>>,
    /// The modules table's pending commits (logic.md 6.2a), voided ones kept as their record until the next commit.
    pub(crate) pending: Arc<BTreeMap<crate::script::AssetId, crate::script::PendingCommit>>,
    /// The modules table's idle entries (logic.md 6.2c): scripts with data and no running version.
    pub(crate) idle: Arc<BTreeMap<crate::script::AssetId, crate::script::IdleScript>>,
    /// The asset that registered each script component id (6.6's registry value, 7.9).
    pub(crate) script_ids: Arc<BTreeMap<pe_sim::ComponentId, crate::script::AssetId>>,
    /// The store as a logic stage started (9.2a), for its removed objects' tombstones. Not state: taken by
    /// `after_logic`.
    pub(crate) stage_start: Option<SimStore>,
    /// What that stage was given to count with, for the same. Not state.
    pub(crate) stage_counts: Option<crate::guests::StageCounts>,
    /// The object-keyed tables' rows at this history's last cut ([`World::take_cut_rows`], L4 (b) ruling E). Not
    /// state: no root, save or import takes it, and a fresh or imported world has none. A clone carries it, so a
    /// save restored later diffs against its own history's last cut.
    pub(crate) cut_base: Option<Arc<crate::tree::CutBase>>,
    /// The last tree built of this world or a clone of it, on any thread. Not state: it only saves work.
    pub(crate) last_tree: crate::tree::LastTree,
    /// The root goes by cell ([`World::go_by_cell`]).
    pub(crate) by_cell: bool,
    /// The per-player tables (logic.md 7.4): field modes and the feed of published values.
    pub(crate) per_player: Arc<crate::per_player::Tables>,
    /// The pinned cycle breaks (logic.md 3.5): where a cycle of script reads is cut.
    pub(crate) cycle_pins: Arc<crate::cycle_pins::Pins>,
    /// How much guests have made ([`crate::guests`]).
    pub(crate) guests: Arc<crate::guests::Guests>,
    /// What came and went of it in this step, in a world of parts ([`World::counted`]). Not state: it is in the counts by the
    /// step's end.
    pub(crate) counted: Arc<Vec<crate::guests::Counted>>,
    /// Whose things went, and up to which step ([`crate::cleared`]).
    pub(crate) cleared: Arc<crate::cleared::Cleared>,
    /// The newest arrival of each member ([`crate::arrive`]).
    pub(crate) arrivals: Arc<crate::arrive::Arrivals>,
    /// What admins said of joining histories ([`crate::agreed`]).
    pub(crate) agreed: Arc<crate::agreed::All>,
    /// What was called back from wherever it was ([`crate::called`]).
    pub(crate) called: crate::called::Called,
    /// What was deleted while others might hang on it elsewhere ([`crate::freed`]).
    pub(crate) freed: crate::freed::Freed,
    /// What the physics said to the arrival that is being applied ([`World::apply_arrival`]). Not state.
    pub(crate) found: Option<Option<usize>>,
    /// What happened to each object ([`crate::happened`]); nothing in a world that is there whole for everybody.
    pub(crate) happened: crate::happened::Traces,
    /// Since when groups stand still ([`crate::still`]); nothing in a world that is there whole for everybody.
    pub(crate) stops: crate::still::Stops,
    /// What each object looked for and nobody had ([`crate::sought`]); nothing in a world that is there whole for everybody.
    pub(crate) sought: crate::sought::Sought,
    /// What was signed lately of that. Not state ([`crate::sought`]).
    pub(crate) answers: Arc<std::collections::BTreeSet<crate::sought::Answer>>,
    /// Who is in range of what ([`crate::presence`]); nothing in a world that is there whole for everybody.
    pub(crate) present: crate::presence::Present,
    /// How the next edit's count cap is judged ([`crate::apply::Caps`]). Not state: always `Judge` between entries.
    pub(crate) caps: crate::apply::Caps,
    /// The frame of the last input applied, and how many of that frame's inputs were applied: an input's index in
    /// its frame's applied order (logic.md 7.4); an edit that turns into its author's publish takes the next one too.
    /// Not state: a frame is always applied from its start. Keeping it out
    /// of the root is sound only because a save is a whole `World` clone at a frame boundary (`PeWorld::save`) and an
    /// imported world's (0, 0) behaves like any earlier frame; a save made field by field must keep it.
    pub(crate) input_seq: (Frame, u32),
    /// The members as they were before this frame's first join or leave from the agreed log, for the scripts' member
    /// list (logic.md 7.5); `None` when nobody has joined or left in this frame. Not state, as `input_seq` isn't: a
    /// frame's end clears it, so it is `None` in every save and import.
    pub(crate) members_before: Option<Arc<BTreeMap<MemberKey, u32>>>,
    /// The local scripts' commits this frame applied (logic.md 7.5), in applied order, for [`crate::FrameEnd`]'s
    /// report. Not state, as `members_before` isn't.
    pub(crate) local_commits: Vec<(crate::script::AssetId, Version, Option<crate::script::RekeyReport>)>,
    /// Where the bodies a hand can close on are ([`crate::near`]), shared by every copy of this world. Not state: it
    /// follows whichever copy asks.
    pub(crate) near: crate::near::Near,
    /// What of the world this machine has. Not state: a clone carries it, so a kept state has the map of its own time.
    pub(crate) here: crate::here::Here,
    /// What of it is a guess, since something it took isn't here. Not state, and carried by a clone, as `here` is.
    pub(crate) open: Arc<crate::open::Open>,
    /// What of it is only a copy of how it was somewhere else ([`World::is_old`]), and what of that a guess here rests on. Not state, and carried by a clone.
    pub(crate) old: crate::old::Old,
    /// The things of which only what hangs above something else is here, each with the level of its real cell
    /// ([`World::alone`]). Not state, and carried by a clone, too.
    pub(crate) alone: Arc<BTreeMap<ObjectId, i32>>,
    /// Where its objects belong, shared by every copy of this world ([`World::places`]). Not state.
    pub(crate) followed: crate::open::Followed,
    /// How many shapes lie in each cell, shared likewise ([`World::shapes_in`]). Not state.
    pub(crate) shapes: crate::shapes::ShapesByCell,
    /// Which renderers draw with a material ([`crate::drawn_with`]), shared and made the same way.
    pub(crate) drawn_with: crate::drawn_with::DrawnWith,
    /// The commits still waiting that this frame's removals took with their scripts (7.9a), for the same report. Not
    /// state either.
    pub(crate) removed_commits: Vec<crate::apply::Voided>,
    /// Whether an entry of this frame removed a script (7.9a), for [`World::scripted`]. Not state either: a frame's end
    /// clears it.
    pub(crate) script_left: bool,
}

/// The member list a script reads (logic.md 7.5), each part in key order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemberList {
    pub present: Vec<MemberKey>,
    /// Present now and not at the last step (a local script's: when the system last ran).
    pub joined: Vec<MemberKey>,
    /// Present then and not now.
    pub left: Vec<MemberKey>,
}

impl MemberList {
    /// `present` against who was there `before`, both in key order. A key that left and came back in between is in
    /// neither change.
    pub fn since(before: &[MemberKey], present: Vec<MemberKey>) -> MemberList {
        let joined = present.iter().copied().filter(|m| before.binary_search(m).is_err()).collect();
        let left = before.iter().copied().filter(|m| present.binary_search(m).is_err()).collect();
        MemberList { present, joined, left }
    }
}

impl World {
    /// An empty world at frame 0 with the engine's registry (3.2), using the machine's blob store.
    pub fn new(seed: u64, blobs: BlobStore) -> World {
        World {
            store: SimStore::new(Arc::new(engine_registry()), seed),
            claims: Arc::new(BTreeMap::new()),
            blobs,
            depth_limit: DEPTH_LIMIT,
            gov: Arc::default(),
            members: Arc::new(BTreeMap::new()),
            tombstones: Arc::default(),
            rate: SimRate::DEFAULT,
            gravity: crate::replica::GRAVITY,
            origin: Pos::ORIGIN,
            blob_shapes: false,
            player_kind: crate::player::PlayerKind::Walked,
            steps_before: 0,
            physics_global: Hash::ZERO,
            bodies: Default::default(),
            motion_at: None,
            digests: false,
            part: false,
            rows_of: None,
            brought_back: Arc::default(),
            inputs: Arc::new(InputTables::default()),
            input_settings: InputSettings::default(),
            m1_marker: None,
            line: pe_core::LineId(Hash::ZERO),
            branch: Arc::default(),
            agree_settings: Arc::from(&[][..]),
            modules: Arc::new(BTreeMap::new()),
            pending: Arc::new(BTreeMap::new()),
            idle: Arc::new(BTreeMap::new()),
            script_ids: Arc::new(BTreeMap::new()),
            stage_start: None,
            stage_counts: None,
            cut_base: None,
            last_tree: Default::default(),
            by_cell: true,
            per_player: Arc::default(),
            cycle_pins: Arc::default(),
            guests: Arc::default(),
            counted: Arc::default(),
            cleared: Arc::default(),
            arrivals: Arc::default(),
            agreed: Arc::default(),
            called: Default::default(),
            freed: Default::default(),
            found: None,
            happened: Default::default(),
            stops: Default::default(),
            sought: Default::default(),
            answers: Arc::default(),
            present: crate::presence::Present::default(),
            caps: crate::apply::Caps::Judge,
            input_seq: (Frame(0), 0),
            members_before: None,
            local_commits: Vec::new(),
            near: crate::near::Near::default(),
            here: Default::default(),
            open: Arc::default(),
            old: Default::default(),
            alone: Arc::default(),
            followed: Default::default(),
            shapes: Default::default(),
            drawn_with: Default::default(),
            removed_commits: Vec::new(),
            script_left: false,
        }
    }

    pub fn frame(&self) -> Frame {
        self.store.frame()
    }

    pub fn set_frame(&mut self, f: Frame) {
        self.store.set_frame(f);
    }

    /// The steps this domain has made in all its sessions, up to this frame: what a script counts by.
    pub fn steps(&self) -> u64 {
        self.steps_before.saturating_add(self.frame().0)
    }

    /// The steps of every session before this one.
    pub fn steps_before(&self) -> u64 {
        self.steps_before
    }

    /// Sets [`World::steps_before`] (trusted: a saved domain's genesis).
    pub fn set_steps_before(&mut self, n: u64) {
        self.steps_before = n;
    }

    /// Says when objects of a saved domain were made ([`Node::made`]), as it is opened.
    pub(crate) fn set_made(&mut self, all: impl Iterator<Item = (ObjectId, u32)>) {
        for (id, made) in all {
            let n = self.store.node(id);
            if n.made != made {
                self.store.set_node_record(id, &Node { made, ..n });
            }
        }
    }

    /// The object store, read-only.
    pub fn store(&self) -> &SimStore {
        &self.store
    }

    /// [`pe_sim::SimStore::fault_a_root`]: a fault made on purpose, for a test that the check in play finds it.
    #[doc(hidden)]
    pub fn fault_a_root(&mut self, id: ObjectId) {
        self.store.fault_a_root(id);
    }

    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    pub fn depth_limit(&self) -> u32 {
        self.depth_limit
    }

    /// Sets the depth limit, clamped to `1..=DEPTH_LIMIT_MAX`. Lowering it moves and refuses nothing already deeper
    /// (3.3).
    pub fn set_depth_limit(&mut self, limit: u32) {
        self.depth_limit = limit.clamp(1, DEPTH_LIMIT_MAX);
    }

    pub fn rate(&self) -> SimRate {
        self.rate
    }

    pub fn set_rate(&mut self, rate: SimRate) {
        self.rate = rate;
    }

    /// Sets a member's permission bits in the governance table (trusted: genesis). Zero removes the member.
    pub fn set_member(&mut self, key: MemberKey, perms: u32) {
        self.set_member_since(key, perms, Frame(0));
    }

    /// [`World::set_member`], a new member's membership opening at `since`.
    pub(crate) fn set_member_since(&mut self, key: MemberKey, perms: u32, since: Frame) {
        Arc::make_mut(&mut self.gov).set_rights(key, perms, since);
        self.members_follow();
    }

    /// The agreed table of roles, for a membership entry about `key` by `author` to be judged by. Notes what it can read of
    /// it: the roles, everybody who is here or of whom something is kept, and those two.
    pub fn gov_for(&self, author: MemberKey, key: Option<MemberKey>) -> &GovTable {
        self.note_table(crate::putback::Read::Roles);
        let known = self.gov.members().keys().chain(self.gov.standings().keys()).copied();
        for k in known.chain([author]).chain(key) {
            self.note_table(crate::putback::Read::Member(k));
        }
        &self.gov
    }

    /// The table as a membership entry left it. Who came in or went has their hands and claims made or ended by
    /// [`World::admission_by`] and [`World::leave`].
    pub fn set_gov(&mut self, gov: GovTable) {
        if *self.gov != gov {
            self.gov = Arc::new(gov);
            self.members_follow();
        }
    }

    /// The members' permission bits are what the table gives them.
    pub(crate) fn members_follow(&mut self) {
        if !self.members.iter().map(|(k, p)| (*k, *p)).eq(self.gov.all_rights()) {
            self.members = Arc::new(self.gov.all_rights().collect());
        }
    }

    /// The member list as this frame's scripts read it (logic.md 7.5). World logic's key is never in it.
    pub fn member_list(&self) -> MemberList {
        let keys = |m: &BTreeMap<MemberKey, u32>| m.keys().copied().filter(|k| *k != MemberKey::LOGIC).collect();
        let present: Vec<MemberKey> = keys(&self.members);
        match &self.members_before {
            Some(b) => MemberList::since(&keys(b), present),
            None => MemberList { present, ..MemberList::default() },
        }
    }

    /// Notes that a join or a leave from the agreed log changed the members, which were `before`.
    pub(crate) fn members_changed_from(&mut self, before: Arc<BTreeMap<MemberKey, u32>>) {
        self.members_before.get_or_insert(before);
    }

    /// (M2, join alignment C1) How many members the governance table holds: the player cap's count. Notes every row as
    /// read. A key added between two reads comes by an `Admit`, a membership entry, which re-runs from its stamp.
    pub fn member_count(&self) -> usize {
        for k in self.members.keys() {
            self.note_table(crate::putback::Read::Member(*k));
        }
        self.members.len()
    }

    /// Whether `who` holds every bit of `perms` (plan S2's `permits`; 5.4). Notes `who`'s role as read.
    pub fn permits(&self, who: MemberKey, perms: u32) -> bool {
        self.note_table(crate::putback::Read::Member(who));
        self.members.get(&who).is_some_and(|&p| p & perms == perms || p & perm::ADMIN != 0)
    }

    /// The permission bits `who` holds; `None` for a key that is no member.
    pub fn role_of(&self, who: MemberKey) -> Option<u32> {
        self.note_table(crate::putback::Read::Member(who));
        self.members.get(&who).copied()
    }

    /// Notes a read of a world table's row when a recorder is on (`crate::putback`): a module row, a role, a push
    /// window, a pack or a field mode. Claims and cooldowns have their own (`claim_of`, `cooldown_of`).
    pub(crate) fn note_table(&self, r: crate::putback::Read) {
        if self.store.recording()
            && let Some(n) = r.note()
        {
            self.store.note(n);
        }
    }

    /// An asset's module row, noted as read.
    pub(crate) fn module_of(&self, a: &crate::script::AssetId) -> Option<&crate::script::ModuleRow> {
        self.note_table(crate::putback::Read::Module(*a));
        self.modules.get(a)
    }

    /// An asset's idle entry, noted as read (the same modules-table row as its module row).
    pub(crate) fn idle_of(&self, a: &crate::script::AssetId) -> Option<&crate::script::IdleScript> {
        self.note_table(crate::putback::Read::Module(*a));
        self.idle.get(a)
    }

    /// An asset's pending commit, noted as read (the same modules-table row as its module row).
    pub(crate) fn pending_of(&self, a: &crate::script::AssetId) -> Option<&crate::script::PendingCommit> {
        self.note_table(crate::putback::Read::Module(*a));
        self.pending.get(a)
    }

    /// The mode row of a field on an object, as [`crate::per_player::Tables::mode_of`], noting the object row and the
    /// component-wide row as read: what a `Publish` apply consults.
    pub(crate) fn mode_of(
        &self,
        object: ObjectId,
        component: pe_sim::ComponentId,
        field: u16,
    ) -> Option<crate::per_player::ModeRow> {
        use crate::per_player::ModeKey;
        self.note_table(crate::putback::Read::Mode(ModeKey { component, field, object: Some(object) }));
        self.note_table(crate::putback::Read::Mode(ModeKey { component, field, object: None }));
        self.per_player.mode_of(object, component, field)
    }

    /// The per-player tables (logic.md 7.4): field modes and the feed of published values.
    pub fn per_player(&self) -> &crate::per_player::Tables {
        &self.per_player
    }

    /// The pinned cycle breaks (logic.md 3.5), in key order: the order they apply in.
    pub fn cycle_pins(&self) -> &crate::cycle_pins::Pins {
        &self.cycle_pins
    }

    /// [`World::cycle_pins`], shared: the same `Arc` until a `SetCycleBreak` changes the table, so a logic stage can
    /// tell an unchanged table by pointer.
    pub fn cycle_pins_shared(&self) -> Arc<crate::cycle_pins::Pins> {
        Arc::clone(&self.cycle_pins)
    }

    /// `id`'s tombstone, noted as a read of its existence (`crate::putback`: existence covers the tombstone).
    pub fn tombstone(&self, id: ObjectId) -> Option<&Tombstone> {
        self.store.note(pe_sim::StoreRead::Exists(id));
        self.tombstones.get(&id).map(|t| &**t)
    }

    /// The cell that `id` went from, if it is gone and had one.
    pub(crate) fn tombstone_cell(&self, id: ObjectId) -> Option<pe_core::coords::CellKey> {
        self.tombstones.cell_of(&id)
    }

    /// Creates an object under `parent` (last among its children), or as a root. Trusted: genesis, tests, and
    /// `apply` once it has checked the entry. The object's version starts at `version`.
    pub fn create(
        &mut self,
        id: ObjectId,
        parent: Option<ObjectId>,
        creator: MemberKey,
        version: Version,
    ) -> Result<(), WorldError> {
        self.create_at(id, parent, None, creator, version, Node::made_at(self.steps()))
    }

    /// [`World::create`] at `place` among the parent's children (`None`: behind the last there is, see
    /// [`pe_sim::SimStore::set_parent`]), made at `made` ([`Node::made`]).
    pub fn create_at(
        &mut self,
        id: ObjectId,
        parent: Option<ObjectId>,
        place: Option<Place>,
        creator: MemberKey,
        version: Version,
        made: u32,
    ) -> Result<(), WorldError> {
        if id.is_none() {
            return Err(WorldError::UnknownObject(id));
        }
        if self.store.exists(id) {
            return Err(WorldError::Duplicate(id));
        }
        if let Some(p) = parent {
            if !self.store.exists(p) {
                return Err(WorldError::UnknownObject(p));
            }
            if depth(&self.store, p) >= self.depth_limit {
                return Err(WorldError::TooDeep { object: id, limit: self.depth_limit });
            }
        }
        self.store.create(id)?;
        if self.tombstones.trace(&id).is_some() {
            Arc::make_mut(&mut self.tombstones).remove(&id);
        }
        if let Some(p) = parent
            && let Err(e) = self.store.set_parent(id, Some(p), place)
        {
            // Unreachable for a fresh root under an existing parent; undo so a refusal changes nothing.
            let _ = self.store.destroy(id);
            return Err(e.into());
        }
        let record = Node { creator, version_entry: version.entry.0.0, version_op: version.op, made, ..Node::ROOT };
        self.store.set_node_record(id, &record);
        Ok(())
    }

    /// Inserts or replaces one component row (validated by pe-sim). Trusted, like [`World::create`].
    pub fn insert<T: Component>(&mut self, id: ObjectId, row: T) -> Result<(), WorldError> {
        if !self.store.exists(id) {
            return Err(WorldError::UnknownObject(id));
        }
        Ok(self.store.insert(id, row)?)
    }

    /// Records that `claim.hand` holds `object`, replacing any hold on it.
    pub fn set_claim(&mut self, object: ObjectId, claim: Claim) -> Result<(), WorldError> {
        if !self.store.exists(object) {
            return Err(WorldError::UnknownObject(object));
        }
        Arc::make_mut(&mut self.claims).insert(object, claim);
        Ok(())
    }

    /// `object`'s claim, noted as read when a recorder is on (`crate::putback`): every claim an apply's verdict
    /// consults goes through here or [`World::note_claim`].
    pub(crate) fn claim_of(&self, object: ObjectId) -> Option<Claim> {
        self.note_claim(object);
        self.claims.get(&object).copied()
    }

    /// Notes a read of `object`'s claim row (a scan over the claims table notes each entry it visits).
    pub(crate) fn note_claim(&self, object: ObjectId) {
        self.store.note(pe_sim::StoreRead::Table(crate::tree::table::CLAIMS, object, [0; 32]));
    }

    /// `member`'s cooldown on `object`, noted as read.
    pub(crate) fn cooldown_of(&self, member: MemberKey, object: ObjectId) -> Option<Frame> {
        self.store.note(pe_sim::StoreRead::Table(crate::tree::table::COOLDOWNS, object, member.0));
        self.inputs.cooldowns.get(&(member, object)).copied()
    }

    /// A clone whose store shares this one's recorder, if one is on: an apply's working copy, whose reads are the
    /// entry's. A plain clone never records.
    pub(crate) fn clone_recording(&self) -> World {
        let mut w = self.clone();
        if self.store.noting() {
            w.store = self.store.clone_recording();
        }
        w
    }

    pub fn clear_claim(&mut self, object: ObjectId) {
        if self.claims.contains_key(&object) {
            Arc::make_mut(&mut self.claims).remove(&object);
        }
    }

    /// The published view of this frame (S6 reads it, api.md 9.1): structural sharing, so it costs a reference per
    /// column and table, and its state never changes while held (only a blob arriving in the shared [`BlobStore`] can
    /// turn a `None` name or blob into `Some`). `final_frame` is the newest final frame the caller knows.
    pub fn snapshot(&self, final_frame: Frame) -> Arc<WorldSnapshot> {
        // Whoever keeps it writes no rows, and shall not keep what they are from as well.
        let world = World { rows_of: None, ..self.clone() };
        Arc::new(WorldSnapshot {
            store: self.store.clone(),
            claims: self.claims.clone(),
            blobs: self.blobs.clone(),
            final_frame,
            world,
        })
    }
}

/// How many levels `id` is below its root (a root is at 0). Iterative, and bounded past the largest limit, so a
/// corrupt parent chain cannot loop or overflow a stack (3.3).
pub(crate) fn depth(store: &SimStore, id: ObjectId) -> u32 {
    let mut d = 0;
    let mut at = id;
    while let Some(p) = store.parent(at) {
        d += 1;
        if d > DEPTH_LIMIT_MAX {
            break;
        }
        at = p;
    }
    d
}
