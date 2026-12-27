//! Scripts in the world (world-model.md 7.9, 9.2a; slice D): the tag, component ids from the version hash, the modules
//! table, `Register` and `CommitScript` with re-keying, the engine components a script may name, and the logic stages'
//! hooks (`World::logic_stage`, `World::after_logic`). pe-world never depends on pe-logic: the runner reaches the
//! world through plain types and closures.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::commit::Hasher;
use pe_core::{ChainId, EntryRef, Frame, Hash, LineId, MemberKey, ObjectId};
use pe_seams::{Reason, Version};
use pe_sim::{ComponentDesc, ComponentId, FieldDesc, RowVersion, SimStore};

use crate::apply::Footprint;
use crate::components::{Active, BlobRef, Light, RigidBody, SimSize, Sound, ids};
use crate::guests::Place;
use crate::world::{TOMBSTONE_SECONDS, World};

pub use crate::source::{
    MAX_PATH, MAX_SEGMENT, MAX_SEGMENTS, MAX_SOURCE_BYTES, SOURCE_MAGIC, SourceError, check_source, pack_source,
    path_ok, source_files,
};

/// A script's stable asset id (logic.md 6.1), the modules table's key.
pub type AssetId = [u8; 32];

/// The name every script version's tag carries (7.9). An SDK name is a Rust identifier and has no `.`.
pub const TAG_NAME: &str = "pe.tag";

/// The name of the component a script version has when it has pure links (logic.md 3.7): what each last saw on an
/// object. Only the runner writes it. It says something of one object in one world, so no copy of the object has it.
pub const MARKS_NAME: &str = "pe.marks";

/// The name of the component every script version has for the objects it is stopped on (logic.md 3.6): one row on each,
/// with the step, the fault and the system. Only the runner writes it, and no copy of the object has it.
pub const STOPS_NAME: &str = "pe.stopped";

/// Whether `name` is that of a component a script has for the runner's use, without declaring it: [`MARKS_NAME`] or
/// [`STOPS_NAME`]. It is never the author's data.
///
/// Before one more is added here, or one of them changes its fields: a domain saved earlier lists its scripts' components
/// without it, and pe-app's `starting` starts only a script whose rebuilt components are the listed ones. So every saved
/// script would stay off, until the start registers the new one too.
pub fn is_kept_for_it(name: &str) -> bool {
    [MARKS_NAME, STOPS_NAME].contains(&name)
}

/// Whether `d` is laid out as [`STOPS_NAME`]'s row: the step, the fault's code and the system's index.
fn is_stops_layout(d: &ComponentDesc) -> bool {
    use pe_sim::FieldKind::{U32, U64};
    d.fields().iter().map(|f| (f.kind, f.count)).eq([(U64, 1), (U32, 1), (U32, 1)])
}

/// Whether `d` is laid out as marks: one `[u32; 4]` for each link.
fn is_marks_layout(d: &ComponentDesc) -> bool {
    !d.fields().is_empty() && d.fields().iter().all(|f| f.kind == pe_sim::FieldKind::U32 && f.count == 4)
}

/// The most rows one commit's re-key moves (7.9) [I, to measure: the frame-time spike of moving them in one step].
pub const MAX_REKEY_ROWS: u32 = 32_768;

// ---- what scripts may take of every machine (logic.md 4.4) ----
//
// Starting values for v0.3.0, together here so a later release can raise them in one place. Every machine of a domain
// must use the same ones; the build id keeps apart the builds that don't. A source's own cap is [`MAX_SOURCE_BYTES`].

/// The most scripts a world has: the assets with a current version, a local script's included, or one waiting to
/// activate. A commit of a new script past it is refused [`pe_seams::Reason::TooManyScripts`]; a new version of a script
/// the world has never is. A voided first version isn't counted.
pub const MAX_SCRIPTS: usize = 256;

/// The most scripts one guest may have added (7.8a), so that nobody fills [`MAX_SCRIPTS`] alone or keeps every machine
/// building. Those of an admin aren't counted.
pub const MAX_GUEST_SCRIPTS: usize = 16;

/// The most memory one script's instance may have, in bytes: what its module sets aside at the start (its stack, its
/// batch area and its statics) and whatever it adds while it runs. pe-logic refuses a build that sets aside more, and
/// makes it the runtime's limit. A machine keeps a copy of a script's starting memory too, so [`MAX_SCRIPTS`] scripts
/// take at most 512 MiB. Every script built so far sets aside 384 KiB.
pub const MAX_SCRIPT_MEMORY: usize = 1 << 20;

/// The most bytes a script's compiled module may have, as the build gives it: pe-logic refuses a build that gives more.
/// The game's largest script is about 60 KB, and a 189 KB source of ordinary game logic compiled to 264 KB [V
/// docs/iteration-benchmark.md], so the largest source allowed gives about 370 KB. As machine code, which every machine
/// keeps, a module takes up to seven times its size, so [`MAX_SCRIPTS`] of the worst take about 0.9 GB (logic.md 4.4).
pub const MAX_MODULE_BYTES: usize = 512 << 10;

/// The most objects one script may make in one step, in both its stages together: each create is one, and a copy is one
/// for every object in it. Past it a create or a copy does nothing, and the script goes on ([`MAX_SCRIPT_OBJECTS`] too).
/// Enough to fill a ball pit of 1,000 in one step.
pub const MAX_MADE_PER_STEP: u32 = 1_024;

/// The most objects scripts may bring a world to: those that carried a script's tag when the step began, plus those any
/// script made in it, so what a script destroys gives its place back at the next step. A script gives its tag to all it
/// makes; an object a person attached a script to counts too, but only scripts are ever refused. Four pits of 1,000 balls,
/// or a hundred of the tower game's towers.
pub const MAX_SCRIPT_OBJECTS: u32 = 4_096;

/// Script component ids start here: everything below is engine space (3.2).
pub const SCRIPT_ID_FLOOR: u128 = 1 << 32;

/// Whose a script version is (7.8a): who committed it, and whether they were a guest then
/// ([`crate::world::perm::OTHERS`]). It counts for as long as the version is there, so a game goes on when the admin who
/// added it leaves or loses the role. The same source committed again stays whose it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Author {
    pub key: MemberKey,
    pub guest: bool,
}

impl Author {
    /// World logic's, and that of a script from a save that doesn't say whose it is.
    pub const LOGIC: Author = Author { key: MemberKey::LOGIC, guest: false };

    /// The bytes a row and a home's file have for it.
    pub(crate) fn bytes(self) -> [u8; 33] {
        let mut b = [0; 33];
        b[..32].copy_from_slice(&self.key.0);
        b[32] = u8::from(self.guest);
        b
    }

    pub(crate) fn from(b: [u8; 33]) -> Option<Author> {
        let key = MemberKey(*b.first_chunk()?);
        // World logic is no guest.
        (b[32] == 0 || b[32] == 1 && !key.is_logic()).then_some(Author { key, guest: b[32] == 1 })
    }
}

/// One script asset's modules row (5.4, 6.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleRow {
    /// The commit that wrote it.
    pub version: Version,
    /// The source archive (logic.md 4.1a); its hash is the version hash V.
    pub source: BlobRef,
    pub toolchain: Hash,
    pub sdk: Hash,
    pub author_module: Hash,
    /// The version's component ids, strictly ascending, its tag among them.
    pub components: Vec<ComponentId>,
    pub activate_at: Frame,
    /// The frame and kind (pe-logic's `Fault::code()`, 1 to 13) of the fault that stopped it, until its next commit.
    pub faulted: Option<(Frame, u8)>,
    /// The domain's step ([`World::steps`]) at which the asset first ran, carried forward by every later activation and
    /// through a save, and never taken from a commit: the script's age in the order within a frame (logic.md 3.5).
    pub born: u64,
    /// The domain's step at which this version first ran. A saved script that starts again from the same source keeps
    /// it, so opening a domain makes no script look new.
    pub changed: u64,
    /// The version is a local script's (logic.md 7.5): each player's own machine runs it for that player, and nothing
    /// shared depends on whether it does. Kept in the table's flags byte ([`modules_value`]), not in the row's bytes.
    pub local: bool,
    pub by: Author,
}

impl ModuleRow {
    /// The version hash V.
    pub fn v(&self) -> Hash {
        Hash(self.source.hash)
    }

    /// 6.6's value bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&self.version.entry.0.0);
        b.extend_from_slice(&self.version.op.to_le_bytes());
        b.extend_from_slice(&self.source.hash);
        b.extend_from_slice(&self.source.len.to_le_bytes());
        b.extend_from_slice(&self.toolchain.0);
        b.extend_from_slice(&self.sdk.0);
        b.extend_from_slice(&self.author_module.0);
        b.extend_from_slice(&(self.components.len() as u32).to_le_bytes());
        for c in &self.components {
            b.extend_from_slice(&c.0.to_le_bytes());
        }
        b.extend_from_slice(&self.activate_at.0.to_le_bytes());
        match self.faulted {
            None => b.push(0),
            Some((f, k)) => {
                b.push(1);
                b.extend_from_slice(&f.0.to_le_bytes());
                b.push(k);
            }
        }
        b.extend_from_slice(&self.born.to_le_bytes());
        b.extend_from_slice(&self.changed.to_le_bytes());
        b.extend_from_slice(&self.by.bytes());
        b
    }

    /// Strict decoding of 6.6's value bytes.
    pub fn from_bytes(b: &[u8]) -> Option<ModuleRow> {
        let mut r = Rd(b);
        let entry = EntryRef(Hash(r.arr()?));
        let op = u32::from_le_bytes(r.arr()?);
        let source = BlobRef { hash: r.arr()?, len: u64::from_le_bytes(r.arr()?) };
        let toolchain = Hash(r.arr()?);
        let sdk = Hash(r.arr()?);
        let author_module = Hash(r.arr()?);
        let n = u32::from_le_bytes(r.arr()?) as usize;
        if n > r.0.len() / 16 {
            return None;
        }
        let mut components = Vec::with_capacity(n);
        for _ in 0..n {
            let c = ComponentId(u128::from_le_bytes(r.arr()?));
            if components.last().is_some_and(|l: &ComponentId| *l >= c) {
                return None;
            }
            components.push(c);
        }
        let activate_at = Frame(u64::from_le_bytes(r.arr()?));
        let faulted = match r.arr::<1>()?[0] {
            0 => None,
            1 => {
                let f = Frame(u64::from_le_bytes(r.arr()?));
                let k = r.arr::<1>()?[0];
                if !(1..=13).contains(&k) {
                    return None;
                }
                Some((f, k))
            }
            _ => return None,
        };
        let born = u64::from_le_bytes(r.arr()?);
        let changed = u64::from_le_bytes(r.arr()?);
        let by = Author::from(r.arr()?)?;
        if !r.0.is_empty() || born > changed {
            return None;
        }
        Some(ModuleRow {
            version: Version { entry, op },
            source,
            toolchain,
            sdk,
            author_module,
            components,
            activate_at,
            faulted,
            born,
            changed,
            local: false,
            by,
        })
    }
}

/// What a script asset is. The number is its byte in a saved domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    /// Every machine runs it, on the same data.
    #[default]
    Shared = 0,
    /// Each player's own machine runs it for that player (logic.md 7.5).
    Local = 1,
    /// A player's shader ([`crate::shader`]; 7.9c). Nothing runs: it only ever has an [`IdleScript`], never a
    /// [`ModuleRow`] or a [`PendingCommit`], so nobody builds it or waits for it.
    Shader = 2,
}

impl Kind {
    pub(crate) fn from_code(c: u8) -> Option<Kind> {
        [Kind::Shared, Kind::Local, Kind::Shader].into_iter().find(|k| *k as u8 == c)
    }

    /// `local`: a build's or a commit's word for it.
    pub fn of(local: bool) -> Kind {
        if local { Kind::Local } else { Kind::Shared }
    }
}

/// A script with data and no running version (logic.md 6.2c): one of a domain that was just opened, until it is built
/// here, or a new one whose first version waits for its builds or failed. Its components can be put on objects and
/// edited, and a commit of the asset moves their rows as it would a running version's. The asset has no [`ModuleRow`]
/// while it has one of these, and the activation that writes the row takes it away. A shader never has anything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdleScript {
    /// The commit that made it; the genesis version for one a saved domain brought.
    pub version: Version,
    /// The source archive its components come from; any member may build it.
    pub source: BlobRef,
    /// Its component ids, strictly ascending, its tag among them.
    pub components: Vec<ComponentId>,
    /// When it ran before, in the domain's steps; `None` for a script that never has.
    pub ran: Option<Ran>,
    /// In the table's flags byte, as a row's `local` is.
    pub kind: Kind,
    pub by: Author,
}

/// When a script ran, in the domain's steps ([`World::steps`]): [`ModuleRow`]'s fields of these names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ran {
    pub born: u64,
    pub changed: u64,
}

impl IdleScript {
    /// The version hash V.
    pub fn v(&self) -> Hash {
        Hash(self.source.hash)
    }

    /// 6.6's value bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&self.version.entry.0.0);
        b.extend_from_slice(&self.version.op.to_le_bytes());
        b.extend_from_slice(&self.source.hash);
        b.extend_from_slice(&self.source.len.to_le_bytes());
        b.extend_from_slice(&(self.components.len() as u32).to_le_bytes());
        for c in &self.components {
            b.extend_from_slice(&c.0.to_le_bytes());
        }
        match self.ran {
            None => b.push(0),
            Some(Ran { born, changed }) => {
                b.push(1);
                b.extend_from_slice(&born.to_le_bytes());
                b.extend_from_slice(&changed.to_le_bytes());
            }
        }
        b.extend_from_slice(&self.by.bytes());
        b
    }

    /// Strict decoding of 6.6's value bytes.
    pub fn from_bytes(b: &[u8]) -> Option<IdleScript> {
        let mut r = Rd(b);
        let entry = EntryRef(Hash(r.arr()?));
        let op = u32::from_le_bytes(r.arr()?);
        let source = BlobRef { hash: r.arr()?, len: u64::from_le_bytes(r.arr()?) };
        let n = u32::from_le_bytes(r.arr()?) as usize;
        if n > r.0.len() / 16 {
            return None;
        }
        let mut components = Vec::with_capacity(n);
        for _ in 0..n {
            let c = ComponentId(u128::from_le_bytes(r.arr()?));
            if components.last().is_some_and(|l: &ComponentId| *l >= c) {
                return None;
            }
            components.push(c);
        }
        let ran = match r.arr::<1>()?[0] {
            0 => None,
            1 => {
                let (born, changed) = (u64::from_le_bytes(r.arr()?), u64::from_le_bytes(r.arr()?));
                if born > changed {
                    return None;
                }
                Some(Ran { born, changed })
            }
            _ => return None,
        };
        let by = Author::from(r.arr()?)?;
        let version = Version { entry, op };
        r.0.is_empty().then_some(IdleScript { version, source, components, ran, kind: Kind::Shared, by })
    }
}

/// Divergence.md 4.2's wait for one module, its fixed parts, in milliseconds (logic.md 6.2a item 4; @iter-bench): the foreground wait `W_fg` and the build time `T_build`.
pub const W_FG_MS: u64 = 2_000;
pub const T_BUILD_MS: u64 = 20_000;
/// The thin links' rate `R_thin`, in bytes per second.
pub const R_THIN: u64 = 1_000;

/// A new script asset's id (7.9; @coordinator-opus): derived from the creating entry's coordinates
/// and `k`, the index `AssetTarget::New(k)` names, as [`ObjectId::created`] derives a new object's, under its own
/// domain tag so an asset id never equals an object id. A re-sent entry has a new seq, so its asset gets a new id and
/// its dependents are rewritten by `k` (api.md 9.4).
pub fn asset_created(line: LineId, author: MemberKey, chain: ChainId, seq: u64, k: u32) -> AssetId {
    let mut h = Hasher::new("pe.asset");
    h.write_hash(&line.0).write(&author.0).write_hash(&chain.0).write_u64(seq).write_u32(k);
    h.finish().0
}

/// How many frames after its commit frame `c` a pending commit is voided if no quorum has attested it (logic.md
/// 6.2a item 4): `ceil(2 · T_module · hz)`, with `T_module = W_fg + len / R_thin + T_build` from the source's length,
/// all in integer milliseconds. The lamp's 1,213 bytes give 2,786 frames at 60 Hz (46.4 s); the 256 KiB cap gives
/// 34,098 (568.3 s).
pub fn attest_window(source_len: u64, hz: u32) -> u64 {
    let t_module_ms = W_FG_MS + source_len.saturating_mul(1_000) / R_THIN + T_BUILD_MS;
    (2 * t_module_ms * u64::from(hz)).div_ceil(1_000)
}

/// The quorum over `n` voters (agreement.md): `t = floor((n - 1) / 3)`, `q = floor((n + t) / 2) + 1`.
pub fn quorum(n: usize) -> usize {
    let t = n.saturating_sub(1) / 3;
    (n + t) / 2 + 1
}

/// Why a pending commit was voided (logic.md 6.2a), recorded with the frame for the author.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoidKind {
    /// No quorum attested it by its deadline.
    Unattested = 1,
    /// At `F` its re-key would lose data on an object its committer may not edit (7.9's loss rule).
    RekeyBlockedAtActivation = 2,
    /// At `F` its re-key would move more than [`MAX_REKEY_ROWS`] rows.
    RekeyTooLarge = 3,
    /// At `F` its author no longer holds `EDIT`: revoking someone's rights stops their pending code too
    /// (@coordinator-opus).
    AuthorRevokedAtActivation = 4,
    /// Its quorum became unreachable ([`PendingCommit::quorum_unreachable`], logic.md 6.2a item 4), for example
    /// after a leave: voided at that frame's end rather than at `D` (@fable-reviewer via @coordinator-opus).
    QuorumUnreachable = 5,
    /// Its script was removed while it waited (world-model.md 7.9a). Only a report: the record goes with the script, so no
    /// pending row says it.
    Removed = 6,
}

impl VoidKind {
    fn from_u8(b: u8) -> Option<VoidKind> {
        match b {
            1 => Some(VoidKind::Unattested),
            2 => Some(VoidKind::RekeyBlockedAtActivation),
            3 => Some(VoidKind::RekeyTooLarge),
            4 => Some(VoidKind::AuthorRevokedAtActivation),
            5 => Some(VoidKind::QuorumUnreachable),
            _ => None,
        }
    }
}

/// Why a voter's build of a pending version failed (logic.md 6.2a item 2): S5's type, whose codes 1 to 5 are
/// consensus here (the op's wire form and the hashed pending row). Never compiler output.
pub use pe_seams::BuildFailure;

/// A script's pending commit (logic.md 6.2a; 7.9): the version a `CommitScript` wrote, which runs nowhere until a
/// quorum of the voters at its commit frame has attested its module. Kept, once voided, as the record of why, until
/// the asset's next commit replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingCommit {
    /// The commit (its entry and op), which becomes the row's version at activation.
    pub version: Version,
    /// Who committed it: the re-key's loss rule is judged for them, at the commit and again at `F`.
    pub author: MemberKey,
    pub source: BlobRef,
    pub toolchain: Hash,
    pub sdk: Hash,
    pub author_module: Hash,
    /// The new version's component ids, strictly ascending, its tag among them.
    pub components: Vec<ComponentId>,
    /// Its declared per-player modes (logic.md 7.4), in (component, field) order: kept here, not in the field modes
    /// table, until activation writes them as component-wide rows.
    pub modes: Vec<crate::per_player::Declared>,
    /// `c`, the commit's frame.
    pub commit_frame: Frame,
    /// `D`: voided at `end_frame(D)` if not activated by then.
    pub deadline: Frame,
    /// The voters at `c` (the governance members then), in key order; the quorum is over them.
    pub voters: Vec<MemberKey>,
    /// The counted attestations, one per voter, in key order, each with its stamp. The author's own is the commit's.
    pub attested: Vec<(MemberKey, Frame)>,
    /// The counted `BuildFailed`s, one per voter, in key order, each with its stamp and reason; never a voter that has
    /// a counted attestation (a later success supersedes a failure while the commit is pending; a failure after a
    /// success is refused).
    pub failed: Vec<(MemberKey, Frame, BuildFailure)>,
    /// Set when voided: the frame and why. A voided commit no longer counts attestations.
    pub void: Option<(Frame, VoidKind)>,
    /// Whose the version will be: its author's, unless it is the same source again.
    pub by: Author,
}

impl PendingCommit {
    /// The version hash V it would bring.
    pub fn v(&self) -> Hash {
        Hash(self.source.hash)
    }

    /// Whether a quorum of its voters has attested it.
    pub fn attested_by_quorum(&self) -> bool {
        self.attested.len() >= quorum(self.voters.len())
    }

    /// The shared void rule for a leave and a failed build (logic.md 6.2a item 4): the quorum can no longer be
    /// reached, because the counted attestations plus the voters at `c` who are still members (`is_member`) and have
    /// neither attested nor failed fall short of `q`. The voters stay those at `c`, so an attestation given before a
    /// leave still counts.
    pub fn quorum_unreachable(&self, is_member: impl Fn(&MemberKey) -> bool) -> bool {
        let could = self.voters.iter().filter(|k| !self.has_attested(k) && !self.has_failed(k) && is_member(k)).count();
        self.attested.len() + could < quorum(self.voters.len())
    }

    pub fn has_attested(&self, k: &MemberKey) -> bool {
        self.attested.iter().any(|(a, _)| a == k)
    }

    pub fn has_failed(&self, k: &MemberKey) -> bool {
        self.failed.iter().any(|(a, _, _)| a == k)
    }

    /// Who could not build it and why, in key order: the author's notice on a void (Q1 (c), user ruling).
    pub fn failures(&self) -> Vec<(MemberKey, BuildFailure)> {
        self.failed.iter().map(|&(k, _, r)| (k, r)).collect()
    }

    fn write(&self, b: &mut Vec<u8>) {
        b.extend_from_slice(&self.version.entry.0.0);
        b.extend_from_slice(&self.version.op.to_le_bytes());
        b.extend_from_slice(&self.author.0);
        b.extend_from_slice(&self.source.hash);
        b.extend_from_slice(&self.source.len.to_le_bytes());
        b.extend_from_slice(&self.toolchain.0);
        b.extend_from_slice(&self.sdk.0);
        b.extend_from_slice(&self.author_module.0);
        b.extend_from_slice(&(self.components.len() as u32).to_le_bytes());
        for c in &self.components {
            b.extend_from_slice(&c.0.to_le_bytes());
        }
        b.extend_from_slice(&self.commit_frame.0.to_le_bytes());
        b.extend_from_slice(&self.deadline.0.to_le_bytes());
        b.extend_from_slice(&(self.voters.len() as u32).to_le_bytes());
        for k in &self.voters {
            b.extend_from_slice(&k.0);
        }
        b.extend_from_slice(&(self.attested.len() as u32).to_le_bytes());
        for (k, f) in &self.attested {
            b.extend_from_slice(&k.0);
            b.extend_from_slice(&f.0.to_le_bytes());
        }
        b.extend_from_slice(&(self.failed.len() as u32).to_le_bytes());
        for (k, f, r) in &self.failed {
            b.extend_from_slice(&k.0);
            b.extend_from_slice(&f.0.to_le_bytes());
            b.push(r.code());
        }
        match self.void {
            None => b.push(0),
            Some((f, k)) => {
                b.push(k as u8);
                b.extend_from_slice(&f.0.to_le_bytes());
            }
        }
        b.extend_from_slice(&self.by.bytes());
        // The declared modes last, and only when there are some, so a commit without any keeps its record.
        if !self.modes.is_empty() {
            b.extend_from_slice(&(self.modes.len() as u32).to_le_bytes());
            for d in &self.modes {
                crate::per_player::declared_bytes(b, d);
            }
        }
    }

    fn read(r: &mut Rd) -> Option<PendingCommit> {
        let entry = EntryRef(Hash(r.arr()?));
        let op = u32::from_le_bytes(r.arr()?);
        let author = MemberKey(r.arr()?);
        let source = BlobRef { hash: r.arr()?, len: u64::from_le_bytes(r.arr()?) };
        let toolchain = Hash(r.arr()?);
        let sdk = Hash(r.arr()?);
        let author_module = Hash(r.arr()?);
        let n = u32::from_le_bytes(r.arr()?) as usize;
        if n > r.0.len() / 16 {
            return None;
        }
        let mut components = Vec::with_capacity(n);
        for _ in 0..n {
            let c = ComponentId(u128::from_le_bytes(r.arr()?));
            if components.last().is_some_and(|l: &ComponentId| *l >= c) {
                return None;
            }
            components.push(c);
        }
        let commit_frame = Frame(u64::from_le_bytes(r.arr()?));
        let deadline = Frame(u64::from_le_bytes(r.arr()?));
        let n = u32::from_le_bytes(r.arr()?) as usize;
        if n > r.0.len() / 32 {
            return None;
        }
        let mut voters: Vec<MemberKey> = Vec::with_capacity(n);
        for _ in 0..n {
            let k = MemberKey(r.arr()?);
            if voters.last().is_some_and(|l| l.0 >= k.0) {
                return None;
            }
            voters.push(k);
        }
        let n = u32::from_le_bytes(r.arr()?) as usize;
        if n > r.0.len() / 40 {
            return None;
        }
        let mut attested: Vec<(MemberKey, Frame)> = Vec::with_capacity(n);
        for _ in 0..n {
            let k = MemberKey(r.arr()?);
            let f = Frame(u64::from_le_bytes(r.arr()?));
            if attested.last().is_some_and(|(l, _)| l.0 >= k.0) || !voters.contains(&k) {
                return None;
            }
            attested.push((k, f));
        }
        let n = u32::from_le_bytes(r.arr()?) as usize;
        if n > r.0.len() / 41 {
            return None;
        }
        let mut failed: Vec<(MemberKey, Frame, BuildFailure)> = Vec::with_capacity(n);
        for _ in 0..n {
            let k = MemberKey(r.arr()?);
            let f = Frame(u64::from_le_bytes(r.arr()?));
            let why = BuildFailure::from_code(r.arr::<1>()?[0])?;
            let after = failed.last().is_none_or(|(l, _, _)| l.0 < k.0);
            if !after || !voters.contains(&k) || attested.iter().any(|(a, _)| *a == k) {
                return None;
            }
            failed.push((k, f, why));
        }
        let void = match r.arr::<1>()?[0] {
            0 => None,
            k => {
                let kind = VoidKind::from_u8(k)?;
                Some((Frame(u64::from_le_bytes(r.arr()?)), kind))
            }
        };
        let by = Author::from(r.arr()?)?;
        let mut modes = Vec::new();
        if !r.0.is_empty() {
            let n = u32::from_le_bytes(r.arr()?) as usize;
            if n == 0 || n > crate::per_player::MAX_DECLARED {
                return None;
            }
            for _ in 0..n {
                let d = crate::per_player::declared_from(&r.arr()?)?;
                let after = modes
                    .last()
                    .is_none_or(|l: &crate::per_player::Declared| (l.component, l.field) < (d.component, d.field));
                if !after
                    || !components.contains(&d.component)
                    || matches!(d.row.selector, crate::per_player::Selector::Member(_))
                {
                    return None;
                }
                modes.push(d);
            }
        }
        Some(PendingCommit {
            version: Version { entry, op },
            author,
            source,
            toolchain,
            sdk,
            author_module,
            components,
            modes,
            commit_frame,
            deadline,
            voters,
            attested,
            failed,
            void,
            by,
        })
    }
}

/// What the modules table holds of one asset: its current row or, without one, its idle entry, and its pending commit.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TableValue<'a> {
    pub current: Option<&'a ModuleRow>,
    pub idle: Option<&'a IdleScript>,
    pub pending: Option<&'a PendingCommit>,
}

/// The modules table's value for one asset (6.6, logic.md 6.2a and 6.2c). `flags u8` (bit 0: a current row, bit 1: a
/// pending commit, bit 3: an idle entry; at least one, and never both a row and an idle entry; bit 2: the row or the
/// entry is a local script's, logic.md 7.5; bit 4: the entry is a shader's, alone and not local), then `u32 len ‖ row or entry` if present, then the pending commit if
/// present. Strict: anything else does not decode.
pub(crate) fn modules_value(v: TableValue) -> Vec<u8> {
    let TableValue { current, idle, pending } = v;
    debug_assert!(current.is_none() || idle.is_none(), "an asset with a version has no idle entry");
    let local = current.map_or_else(|| idle.is_some_and(|i| i.kind == Kind::Local), |m| m.local);
    let bit = |on: bool, at: u8| u8::from(on) << at;
    let shader = idle.is_some_and(|i| i.kind == Kind::Shader);
    let flags = bit(current.is_some(), 0) | bit(pending.is_some(), 1) | bit(local, 2) | bit(idle.is_some(), 3);
    let flags = flags | bit(shader, 4);
    let mut b = vec![flags];
    if let Some(row) = current.map(ModuleRow::to_bytes).or_else(|| idle.map(IdleScript::to_bytes)) {
        b.extend_from_slice(&(row.len() as u32).to_le_bytes());
        b.extend_from_slice(&row);
    }
    if let Some(p) = pending {
        p.write(&mut b);
    }
    b
}

/// The inverse of [`modules_value`]: the current row, the idle entry and the pending commit.
#[allow(clippy::type_complexity)]
pub(crate) fn modules_value_from(b: &[u8]) -> Option<(Option<ModuleRow>, Option<IdleScript>, Option<PendingCommit>)> {
    let mut r = Rd(b);
    let flags = r.arr::<1>()?[0];
    let (has_row, has_pending, local, has_idle) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0, flags & 8 != 0);
    let none = !has_row && !has_pending && !has_idle;
    let shader = flags & 16 != 0;
    if none || flags > 31 || (has_row && has_idle) || (local && !has_row && !has_idle) || (shader && flags != 24) {
        return None;
    }
    let (mut current, mut idle) = (None, None);
    if has_row || has_idle {
        let n = u32::from_le_bytes(r.arr()?) as usize;
        let (row, rest) = r.0.split_at_checked(n)?;
        r.0 = rest;
        if has_row {
            current = Some(ModuleRow { local, ..ModuleRow::from_bytes(row)? });
        } else {
            idle = Some(IdleScript {
                kind: if shader { Kind::Shader } else { Kind::of(local) },
                ..IdleScript::from_bytes(row)?
            });
        }
    }
    let pending = if has_pending { Some(PendingCommit::read(&mut r)?) } else { None };
    r.0.is_empty().then_some((current, idle, pending))
}

/// Whether each mode a version declares passes `SetFieldMode`'s field checks (logic.md 7.4): an eligible field of one of
/// its components (never the tag or the marks), a selector that reads its kind, and a value short enough to publish.
pub(crate) fn declared_fit(components: &[ComponentDesc], modes: &[crate::per_player::Declared]) -> bool {
    modes.iter().all(|d| {
        let own = |c: &&ComponentDesc| c.id() == d.component && c.name() != TAG_NAME && !is_kept_for_it(c.name());
        let desc = components.iter().find(own);
        desc.and_then(|c| c.fields().get(usize::from(d.field))).is_some_and(|f| {
            crate::per_player::eligible(d.component, false, f)
                && crate::per_player::selector_fits(d.row.selector, f)
                && crate::per_player::value_fits(&d.row, f)
        })
    })
}

struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (h, t) = self.0.split_first_chunk::<N>()?;
        self.0 = t;
        Some(*h)
    }
}

/// The one id derivation for a script's component (3.2, 7.9): `u128::from_le_bytes(BLAKE3("pe.component" ‖ V ‖
/// lp(name) ‖ schema hash)[..16])`, where the schema hash is 6.6's hash of the description, which has no id in it.
/// `None` if the fields do not make a valid description. `Register`'s check and pe-replica's binding both call it.
pub fn script_component_id(v: &Hash, name: &str, fields: Vec<FieldDesc>) -> Option<ComponentId> {
    let d = ComponentDesc::new(ComponentId(0), name, fields).ok()?;
    let mut h = Hasher::new("pe.component");
    h.write_hash(v).write_len_prefixed(name.as_bytes()).write_hash(&crate::tree::schema_hash(&d));
    let id = u128::from_le_bytes(h.finish().0[..16].try_into().expect("16 bytes"));
    Some(ComponentId(id))
}

/// Version `v`'s tag (7.9): zero size, named [`TAG_NAME`].
pub fn tag_desc(v: &Hash) -> ComponentDesc {
    let id = script_component_id(v, TAG_NAME, Vec::new()).expect("an empty description is valid");
    ComponentDesc::new(id, TAG_NAME, Vec::new()).expect("an empty description is valid")
}

/// An engine component a script may name in its manifest (`pe.X`), and whether it may write it (3.2's table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineComponent {
    pub name: &'static str,
    pub id: ComponentId,
    pub scripts_may_write: bool,
}

/// The engine components a script may name (3.2): read any, write only those marked, and of some only a part
/// ([`writable_fields`]).
pub const ENGINE_COMPONENTS: [EngineComponent; 14] = [
    EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true },
    EngineComponent { name: "pe.Light", id: ids::LIGHT, scripts_may_write: true },
    EngineComponent { name: "pe.Renderer", id: ids::RENDERER, scripts_may_write: true },
    EngineComponent { name: "pe.Material", id: ids::MATERIAL, scripts_may_write: true },
    EngineComponent { name: "pe.Standard", id: ids::STANDARD, scripts_may_write: true },
    EngineComponent { name: "pe.Sound", id: ids::SOUND, scripts_may_write: true },
    EngineComponent { name: "pe.Name", id: ids::NAME, scripts_may_write: false },
    EngineComponent { name: "pe.Collider", id: ids::COLLIDER, scripts_may_write: false },
    EngineComponent { name: "pe.Body", id: ids::RIGID_BODY, scripts_may_write: false },
    EngineComponent { name: "pe.BodyState", id: ids::BODY_STATE, scripts_may_write: false },
    EngineComponent { name: "pe.Player", id: ids::PLAYER, scripts_may_write: false },
    EngineComponent { name: "pe.Hand", id: ids::HAND, scripts_may_write: false },
    EngineComponent { name: "pe.SimSize", id: ids::SIM_SIZE, scripts_may_write: false },
    EngineComponent { name: "pe.Protection", id: ids::PROTECTION, scripts_may_write: false },
];

/// The only fields of engine component `c` that scripts may write, if they may write it at all but not whole. The rest of a
/// `Renderer` is links, for which scripts have no rules yet, and what goes with the mesh.
pub fn writable_fields(c: ComponentId) -> Option<&'static [&'static str]> {
    (c == ids::RENDERER).then_some(&["active"])
}

/// What a logic stage's runner reported (9.2a), in plain types.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogicReport {
    /// Objects created, in order, each with its spawner.
    pub created: Vec<(ObjectId, ObjectId)>,
    /// Every object the surviving destroys removed, in order.
    pub removed: Vec<ObjectId>,
    /// Untagged objects beneath a destroyed one, made roots in place.
    pub orphaned: Vec<ObjectId>,
    /// Rows written, in order.
    pub written: Vec<(ComponentId, ObjectId)>,
    /// Faulting assets with their fault's code, in order.
    pub faults: Vec<(AssetId, u8)>,
    /// Every object the copies made (7.9), in order: unlike a create's, its `SimSize` is the source's.
    pub copied: Vec<ObjectId>,
    /// Velocities the stage gave, in order: each `set_velocity`, and each copied object with its copy's launch (only
    /// those with a dynamic body take it).
    pub launched: Vec<crate::acts::Launch>,
    /// Player bodies placed (8.2), in order.
    pub placed: Vec<ObjectId>,
    /// What the stage left as a guess, in a part of a world (3.5a): in id order.
    pub open: Vec<ObjectId>,
    /// Those of them that are one only for things that are old or a guess, with these.
    pub open_by: BTreeMap<ObjectId, crate::leans::Since>,
    /// Which of these asked for what that isn't here, or is here only as it was.
    pub wants: BTreeSet<(ObjectId, ObjectId)>,
    /// What each script of the stage touched and read, for re-solve step 4's reach: in the order the scripts ran,
    /// one per script that is bound to some object (faulted and skipped ones included).
    pub scripts: Vec<ScriptTouch>,
}

/// Adds to each of `report.scripts`' reads what [`World::after_logic`] reads for the script's commands, from the
/// stage-start store `start` and the store after the stage `end`: the ancestors of each spawner of an object it
/// created (the new object's `SimSize`), and the stage-start parent of each object it removed; and the ancestors of each object it gave a velocity or placed (whether it is
/// inert, a template's, 7.9). Then each script's reads are sorted, deduplicated and kept apart from its touched
/// objects.
pub fn stage_reads(start: &SimStore, end: &SimStore, report: &mut LogicReport) {
    for t in &mut report.scripts {
        let mut reads: BTreeSet<ObjectId> = t.reads.iter().copied().collect();
        let has = |o: &ObjectId| t.touched.binary_search(o).is_ok();
        for (id, spawner) in &report.created {
            if has(id) {
                let mut at = end.parent(*spawner);
                while let Some(p) = at {
                    reads.insert(p);
                    at = end.parent(p);
                }
            }
        }
        let moved = report.launched.iter().map(|l| &l.object).chain(&report.placed);
        for o in moved {
            if has(o) {
                let mut at = end.parent(*o);
                while let Some(p) = at {
                    reads.insert(p);
                    at = end.parent(p);
                }
            }
        }
        reads.extend(report.removed.iter().filter(|d| has(d)).filter_map(|&d| start.parent(d)));
        t.reads = reads.into_iter().filter(|o| !has(o)).collect();
    }
}

/// What one script touched and read in one logic stage, for re-solve step 4's reach (logic.md 3.5a).
/// Not world state, never hashed.
///
/// The reach's rule (pe-replica's): a script with `reads_other` and a non-empty `touched` makes the replay full.
/// Otherwise, if `touched` or `reads` meets the reach in either history, `touched` joins the reach; `reads` never
/// joins it itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptTouch {
    pub script: AssetId,
    /// Some system of the script that has bound objects this stage declares a non-empty `reads_other`
    /// (`pe.get`, `pe.query_near`, other objects' `pe.Pose`): it may read any object.
    pub reads_other: bool,
    /// Sorted, deduplicated: the bound objects of every system of the stage, including systems that were skipped
    /// (the script is faulted, or faulted earlier this frame), and every object its commands named or changed:
    /// creates, destroy targets, and what a destroy removed or orphaned.
    pub touched: Vec<ObjectId>,
    /// Sorted, deduplicated, disjoint from `touched`: objects whose state the stage read without binding or
    /// changing them: the ancestors of objects whose `pe.Pose` was read, of destroy targets (an orphan keeps its
    /// world pose) and of spawners (a created object's `SimSize`); a removed root's parent and its children (the
    /// tombstone's place); and the whole subtree of a refused destroy.
    pub reads: Vec<ObjectId>,
}

/// What a re-key does or would do (7.9): the objects it moves rows on, the row count, the losses and the objects
/// whose losses block the commit. `objects` and `blocked` are in id order, each object once, live and tombstoned
/// objects alike (a tombstone's rows are re-keyed too).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RekeyReport {
    pub objects: Vec<ObjectId>,
    /// Without the marks ([`MARKS_NAME`]): their number isn't the author's doing.
    pub rows: u32,
    pub losses: Vec<Loss>,
    pub blocked: Vec<ObjectId>,
    /// The per-player rows it drops (logic.md 7.4), in order: not losses, but listed.
    pub per_player: Vec<PerPlayerDrop>,
    /// The cycle pins it drops (logic.md 3.5), in the table's order: a row on an old component the new version has no
    /// component of the same name for. Not losses, but listed.
    pub pins: Vec<PinDrop>,
}

/// A cycle pin a re-key drops (logic.md 3.5): its component, an old one of the activating version, has no component of
/// the same name on the new version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PinDrop {
    pub script: AssetId,
    pub system: String,
    pub component: String,
    pub field: Option<String>,
}

/// A per-player row a re-key drops (logic.md 7.4): its field has no field of the same name, kind, count and unit on
/// the new version. Not a 7.9 loss, since a mode is configuration and a published value is a player's input, so it
/// never blocks a commit; the report lists it. One entry per field and object, however many members published it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PerPlayerDrop {
    pub component: String,
    pub field: String,
    /// `None`: a component-wide mode row.
    pub object: Option<ObjectId>,
    /// `true`: a mode row (live or a tombstone's); `false`: published values.
    pub mode: bool,
}

/// The per-player tables after a re-key (logic.md 7.4), and each tombstone's mode rows that it rewrites.
pub(crate) struct PerPlayerRekey {
    tables: crate::per_player::Tables,
    stones: Vec<(ObjectId, Vec<(crate::per_player::ModeKey, crate::per_player::ModeRow)>)>,
}

/// Where field `i` of `old` lands on `new` for the per-player tables and a player's local values (7.5): the field `map_row` copies it to (same name,
/// kind, count, unit and link type).
pub fn map_field(old: &ComponentDesc, new: &ComponentDesc, i: u16) -> Option<u16> {
    let f = old.fields().get(usize::from(i))?;
    let j = new.fields().iter().position(|g| g.carries(f))?;
    u16::try_from(j).ok()
}

/// One kind of data a re-key loses: a component's field zeroed or dropped, or a whole component dropped.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Loss {
    pub component: String,
    /// `None`: the whole component.
    pub field: Option<String>,
    pub zeroed: bool,
}

/// Whose rows a re-key moves: these objects', or everybody's.
pub(crate) type Of<'a> = Option<&'a BTreeSet<ObjectId>>;

/// One row a re-key moves, live or held in a tombstone.
pub(crate) struct Move {
    object: ObjectId,
    from: ComponentId,
    to: Option<(ComponentId, Vec<u8>)>,
    /// The row is in the object's tombstone (7.5), not the store: `Undelete` must bring back the new version's rows.
    stone: bool,
}

impl Move {
    /// The live rows it touches: the one it takes away and the one it writes. None for a tombstone's.
    pub(crate) fn rows(&self) -> impl Iterator<Item = (ObjectId, ComponentId)> + use<> {
        let to = self.to.as_ref().map(|(c, _)| *c);
        let (object, live) = (self.object, !self.stone);
        [Some(self.from), to].into_iter().flatten().filter(move |_| live).map(move |c| (object, c))
    }

    /// Its object, unless that is a tombstone.
    pub(crate) fn live(&self) -> Option<ObjectId> {
        (!self.stone).then_some(self.object)
    }
}

/// The component of the new version `new` that takes the rows of the old version's `old`: the one of its name. A shader has
/// one component in each version and no tag, so its takes them whatever its author calls it now.
pub fn heir<'a>(old: &ComponentDesc, new: &'a [ComponentDesc]) -> Option<&'a ComponentDesc> {
    let alone = || match new {
        [d] if d.name() != TAG_NAME && old.name() != TAG_NAME => Some(d),
        _ => None,
    };
    new.iter().find(|d| d.name() == old.name()).or_else(alone)
}

/// Maps `row` of `old` onto `new` (7.9): a field with the same name, kind, count, unit and link type copies; anything
/// else starts at its default, zero for most, so a link whose type changed is empty. Returns the new row and the losses:
/// a field that wasn't at its old default and is reset or dropped. Padding is never a loss.
fn map_row(old: &ComponentDesc, new: &ComponentDesc, row: &[u8]) -> (Vec<u8>, Vec<Loss>) {
    let (mut out, was) = (new.new_row(), old.new_row());
    let mut losses = Vec::new();
    for f in old.fields().iter().filter(|f| !f.name.starts_with('_')) {
        let at = f.offset as usize;
        let len = f.kind.size() as usize * f.count as usize;
        let bytes = &row[at..at + len];
        let same = new.fields().iter().find(|g| g.name == f.name);
        match same {
            Some(g) if g.carries(f) => {
                out[g.offset as usize..g.offset as usize + len].copy_from_slice(bytes);
            }
            Some(_) | None if *bytes == was[at..at + len] => {}
            Some(_) => losses.push(Loss { component: old.name().into(), field: Some(f.name.clone()), zeroed: true }),
            None => losses.push(Loss { component: old.name().into(), field: Some(f.name.clone()), zeroed: false }),
        }
    }
    (out, losses)
}

/// Whether a script may not remove or move an object in a logic stage ([`World::logic_stage`]).
pub type StageGuard = Arc<dyn Fn(ObjectId) -> bool + Send + Sync>;

/// The world's check of an engine row a script writes in a logic stage: why it is refused.
pub type StageCheck = Arc<dyn Fn(ComponentId, ObjectId, &[u8]) -> Result<(), String> + Send + Sync>;

impl World {
    /// The modules table (5.4): each script asset's row.
    pub fn modules(&self) -> &BTreeMap<AssetId, ModuleRow> {
        &self.modules
    }

    /// Whether the world has a script with a version, or had one earlier in this frame that an entry removed since. What
    /// a script did in a frame, or its removal, can touch any object.
    pub fn scripted(&self) -> bool {
        self.script_left || !self.modules.is_empty()
    }

    /// The rows of the scripts every machine runs. Whatever decides something shared (what the step runs, which module a
    /// machine must hold before it signs a frame, what a joiner builds first) reads these, never a local script's
    /// (logic.md 7.5).
    pub fn shared_modules(&self) -> impl Iterator<Item = (&AssetId, &ModuleRow)> {
        self.modules.iter().filter(|(_, m)| !m.local)
    }

    /// The modules table's pending commits (logic.md 6.2a): versions waiting for a quorum's attestations, and the
    /// voided ones, kept as their record until the asset's next commit. None of them runs.
    pub fn pending(&self) -> &BTreeMap<AssetId, PendingCommit> {
        &self.pending
    }

    /// The scripts with data and no running version ([`IdleScript`]). None of them runs.
    pub fn idle_scripts(&self) -> &BTreeMap<AssetId, IdleScript> {
        &self.idle
    }

    /// Whether the world has room for a commit of script `a` (`None`: a new one) under [`MAX_SCRIPTS`]. A script it has,
    /// with a current version, an idle entry or a version waiting to activate, always has room.
    pub fn script_fits(&self, a: Option<&AssetId>) -> bool {
        let waiting = |a: &AssetId| self.pending.get(a).is_some_and(|p| p.void.is_none());
        // An asset never has both a row and an idle entry.
        let listed = |a: &AssetId| self.modules.contains_key(a) || self.idle.contains_key(a);
        let first = self.pending.keys().filter(|a| waiting(a) && !listed(a)).count();
        let known = a.is_some_and(|a| listed(a) || waiting(a));
        known || self.modules.len() + self.idle.len() + first < MAX_SCRIPTS
    }

    /// Whether there is room for script `a` (`None`: a new one) of `by`: [`World::script_fits`], and for a guest
    /// [`MAX_GUEST_SCRIPTS`]. An error is the reason a new one is refused for.
    pub(crate) fn script_room(&self, a: Option<&AssetId>, by: Author) -> Result<(), Reason> {
        if !self.script_fits(a) {
            return Err(Reason::TooManyScripts { limit: MAX_SCRIPTS as u32 });
        }
        // (A first version that waits has its idle entry.)
        let listed = |a: &AssetId| self.modules.contains_key(a) || self.idle.contains_key(a);
        if by.guest && !a.is_some_and(listed) {
            let all = self.modules.values().map(|m| m.by).chain(self.idle.values().map(|i| i.by));
            if all.filter(|b| *b == by).count() >= MAX_GUEST_SCRIPTS {
                let which = pe_seams::GuestLimit::Scripts;
                return Err(Reason::GuestLimit { which, limit: MAX_GUEST_SCRIPTS as u32 });
            }
        }
        Ok(())
    }

    /// The source hash and the components that hold asset `a`'s data: its current version's or, without one, its idle
    /// entry's. Noted as read.
    pub(crate) fn data_of(&self, a: &AssetId) -> Option<(Hash, Vec<ComponentId>)> {
        match self.module_of(a) {
            Some(m) => Some((m.v(), m.components.clone())),
            None => self.idle_of(a).map(|i| (i.v(), i.components.clone())),
        }
    }

    /// Whose script `a`'s data is: its current version's author or, without one, its idle entry's. Noted as read.
    pub fn author_of(&self, a: &AssetId) -> Option<Author> {
        self.module_of(a).map(|m| m.by).or_else(|| self.idle_of(a).map(|i| i.by))
    }

    /// Adds script `asset` of a saved domain as an [`IdleScript`], before its rows go in: registers its `components` and
    /// sets the modes its version declared. Trusted, at a domain's genesis. Refused, with nothing changed, for an asset
    /// the world has, past [`MAX_SCRIPTS`], and for components or modes a commit could not have brought.
    #[allow(clippy::too_many_arguments)]
    pub fn add_idle_script(
        &mut self,
        asset: AssetId,
        source: BlobRef,
        kind: Kind,
        components: &[ComponentDesc],
        modes: &[crate::per_player::Declared],
        ran: Option<Ran>,
        by: Author,
    ) -> Result<(), Reason> {
        if self.data_of(&asset).is_some() || self.pending_of(&asset).is_some() || !declared_fit(components, modes) {
            return Err(Reason::Invalid { field: None });
        }
        if !self.script_fits(None) {
            return Err(Reason::TooManyScripts { limit: MAX_SCRIPTS as u32 });
        }
        if kind == Kind::Shader {
            // What it takes, by its own block: a home's file can say anything.
            let own = self.blobs().get(&source).and_then(|b| crate::shader::Shader::read(&b).ok());
            let own = own.map(|s| s.component(&asset, &Hash(source.hash)));
            if ran.is_some() || !modes.is_empty() || own.is_none() || components.first() != own.as_ref() {
                return Err(Reason::Invalid { field: None });
            }
        }
        self.register_script(&asset, &Hash(source.hash), components, kind)?;
        let mut ids: Vec<ComponentId> = components.iter().map(|d| d.id()).collect();
        ids.sort();
        self.set_declared(&ids, modes);
        let entry = IdleScript { version: crate::world::GENESIS, source, components: ids, ran, kind, by };
        Arc::make_mut(&mut self.idle).insert(asset, entry);
        Ok(())
    }

    /// Takes away the idle entry of `a` if a commit made it, it never ran and nothing holds its data: otherwise every
    /// failed try of someone writing a script would stay in the world and count toward [`MAX_SCRIPTS`]. One that a saved
    /// domain brought stays, and so does a shader, which a material names only once it's there.
    pub(crate) fn drop_unused_idle(&mut self, a: &AssetId) {
        let Some(i) = self.idle_of(a) else { return };
        // Of a part of a world nobody can say that nothing holds it.
        if self.in_parts() {
            return;
        }
        if i.version == crate::world::GENESIS || i.ran.is_some() || i.kind == Kind::Shader {
            return;
        }
        let ours = i.components.clone();
        // In a part: not asked, see above.
        let live = ours.iter().any(|&c| self.store.rows(c).next().is_some());
        let set = |k: crate::per_player::ModeKey| k.object.is_some() && ours.contains(&k.component);
        if live || self.tombstones.with(&ours).next().is_some() || self.per_player.modes.keys().any(set) {
            return;
        }
        self.set_declared(&ours, &[]);
        Arc::make_mut(&mut self.idle).remove(a);
    }

    /// The asset that registered script component `c`, if it is one.
    pub fn script_asset(&self, c: ComponentId) -> Option<AssetId> {
        self.script_ids.get(&c).copied()
    }

    /// Whether `c` is a script's tag.
    pub(crate) fn is_tag(&self, c: ComponentId) -> bool {
        self.script_ids.contains_key(&c) && self.store.registry().get(c).is_some_and(|d| d.name() == TAG_NAME)
    }

    /// Whether `c` is where the runner keeps what it knows of a script on an object ([`is_kept_for_it`]).
    pub(crate) fn is_marks(&self, c: ComponentId) -> bool {
        self.script_ids.contains_key(&c) && self.store.registry().get(c).is_some_and(|d| is_kept_for_it(d.name()))
    }

    /// The components of [`is_kept_for_it`] registered here, ascending.
    pub fn marks(&self) -> Vec<ComponentId> {
        self.script_ids.keys().copied().filter(|&c| self.is_marks(c)).collect()
    }

    /// `Stale` if `c` is a script component that neither its asset's current version lists nor, without one, its idle
    /// entry (7.9): an author who resolved names before a commit they had not received, or a version still waiting.
    pub(crate) fn superseded(&self, c: ComponentId) -> Result<(), Reason> {
        let Some(a) = self.script_ids.get(&c) else { return Ok(()) };
        if self.data_of(a).is_some_and(|(_, ids)| ids.contains(&c)) {
            return Ok(());
        }
        let idle = || self.idle_of(a).map(|i| i.version);
        let current = self.module_of(a).map(|m| m.version).or_else(idle).unwrap_or(crate::world::GENESIS);
        Err(Reason::Stale { precondition: crate::edit::OWN_CHECK, current, winner: current.entry })
    }

    /// Registers `components` for asset `asset` at version `v` (7.9's `Register`): every id derived from `v`, none
    /// in engine space, exactly one tag, or for a shader one component and no tag; the same description and asset again is a no-op, one whose script was removed
    /// goes to this asset, and anything else under a registered id is a collision. `Invalid` otherwise, with nothing changed.
    pub(crate) fn register_script(
        &mut self,
        asset: &AssetId,
        v: &Hash,
        components: &[ComponentDesc],
        kind: Kind,
    ) -> Result<(), Reason> {
        let invalid = || Reason::Invalid { field: None };
        let tags = components.iter().filter(|d| d.name() == TAG_NAME).count();
        let right = if kind == Kind::Shader { (tags, components.len()) == (0, 1) } else { tags == 1 };
        if !right {
            return Err(invalid());
        }
        // What their ids are made from.
        let v = &if kind == Kind::Shader { crate::shader::of_asset(asset, v) } else { *v };
        for d in components {
            let want = script_component_id(v, d.name(), d.fields().to_vec()).ok_or_else(invalid)?;
            // No `.` outside the tag and the marks, so no script component can pose as an engine one (`pe.X`,
            // @chunks-reviewer's code Low 1).
            let known = match d.name() {
                TAG_NAME => true,
                MARKS_NAME => is_marks_layout(d),
                STOPS_NAME => is_stops_layout(d),
                _ => false,
            };
            let posing = !known && d.name().contains('.');
            if d.id() != want || d.id().0 < SCRIPT_ID_FLOOR || posing || (d.name() == TAG_NAME && d.size() != 0) {
                return Err(invalid());
            }
            match (self.script_ids.get(&d.id()), self.store.registry().get(d.id())) {
                // A removed script's type may be claimed again (7.9a): the same source brings the same types.
                (Some(a), Some(have)) if have == d && (a == asset || !self.listed(a)) => {}
                (None, None) => {}
                _ => return Err(invalid()),
            }
        }
        for d in components {
            self.store.register(d.clone()).map_err(|_| invalid())?;
            Arc::make_mut(&mut self.script_ids).insert(d.id(), *asset);
        }
        Ok(())
    }

    /// What re-keying `old` (the base version's ids) onto `new` (the new version's descriptions) would do for
    /// `committer` (7.9), and the moves. Pure: a dry run (pe-api) calls it to show the cost before the commit.
    pub(crate) fn rekey_plan(
        &self,
        old: &[ComponentId],
        new: &[ComponentDesc],
        declared: &[crate::per_player::Declared],
        committer: MemberKey,
        of: Of<'_>,
    ) -> (RekeyReport, Vec<Move>) {
        let is_meant = |x: &ObjectId| of.is_none_or(|of| of.contains(x));
        let mut report = RekeyReport::default();
        let mut moves = Vec::new();
        let mut objects = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        let mut losses = BTreeSet::new();
        let reg = self.store.registry();
        // A new version starts on every object, also where the old one was stopped (logic.md 3.6).
        let kept = |od: &ComponentDesc| od.name() != STOPS_NAME;
        let map = |od: &ComponentDesc, row: &[u8]| match heir(od, new).filter(|_| kept(od)) {
            Some(nd) => {
                let (b, l) = map_row(od, nd, row);
                (Some((nd.id(), b)), if od.name() == MARKS_NAME { Vec::new() } else { l })
            }
            // Marks are never the author's data.
            None if is_kept_for_it(od.name()) || *row == od.new_row() => (None, Vec::new()),
            None => (None, vec![Loss { component: od.name().into(), field: None, zeroed: false }]),
        };
        for &o in old {
            let Some(od) = reg.get(o) else { continue };
            // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
            for (obj, row) in self.store.rows(o).filter(|(x, _)| is_meant(x)) {
                let (to, lost) = map(od, row);
                if !lost.is_empty() && !self.committer_may_edit(committer, obj) {
                    blocked.insert(obj);
                }
                losses.extend(lost);
                objects.insert(obj);
                report.rows = report.rows.saturating_add(!is_kept_for_it(od.name()) as u32);
                moves.push(Move { object: obj, from: o, to, stone: false });
            }
        }
        // Tombstones hold rows too (@chunks-reviewer's code M1): left on the old ids, an `Undelete` would bring back
        // rows no system binds and no later commit re-keys. A loss there is judged by the protection the object had.
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        for (obj, stone) in self.tombstones.with(old).filter(|(x, _)| is_meant(x)) {
            for (c, row, _) in &stone.rows {
                let Some(od) = old.contains(c).then(|| reg.get(*c)).flatten() else { continue };
                let (to, lost) = map(od, row);
                if !lost.is_empty() && self.stone_protected_by(obj).is_some_and(|o| o != committer) {
                    blocked.insert(obj);
                }
                losses.extend(lost);
                objects.insert(obj);
                report.rows = report.rows.saturating_add(!is_kept_for_it(od.name()) as u32);
                moves.push(Move { object: obj, from: *c, to, stone: true });
            }
        }
        report.objects = objects.into_iter().collect();
        report.blocked = blocked.into_iter().collect();
        report.losses = losses.into_iter().collect();
        report.per_player = self.rekey_per_player(old, new, declared, of).1;
        report.pins = self.rekey_pins(old, new).1;
        (report, moves)
    }

    /// The cycle pins after re-keying `old` onto `new` (logic.md 3.5; @coordinator-opus's ruling, after @world-model):
    /// a row on an old component moves to the new component of the same name, whichever asset's system it names, so a
    /// player's pin outlives the author's commit; a row whose component the new version lacks is dropped and listed. A
    /// field row keeps its field's name (a name the new component lacks is the order's "no such field"). Two old
    /// components never land on one new one, since names are unique in a version. But a row may already sit on the
    /// new component, set while the version was pending (its components are registered at commit): that row wins, as
    /// it was set for this version, and the moved one is dropped and listed (@world-model's review).
    pub(crate) fn rekey_pins(
        &self,
        old: &[ComponentId],
        new: &[ComponentDesc],
    ) -> (crate::cycle_pins::Pins, Vec<PinDrop>) {
        let reg = self.store.registry();
        let mut pins = crate::cycle_pins::Pins::new();
        let mut drops = Vec::new();
        let old_of = |k: &crate::cycle_pins::PinKey| old.contains(&k.component).then(|| reg.get(k.component)).flatten();
        // The rows that stay first, so a moved row never displaces one.
        for (k, r) in self.cycle_pins.iter().filter(|(k, _)| old_of(k).is_none()) {
            pins.insert(k.clone(), *r);
        }
        for (k, r) in self.cycle_pins.iter() {
            let Some(od) = old_of(k) else { continue };
            let to = heir(od, new).map(|nd| crate::cycle_pins::PinKey { component: nd.id(), ..k.clone() });
            match to {
                Some(to) if !pins.contains_key(&to) => {
                    pins.insert(to, *r);
                }
                _ => drops.push(PinDrop {
                    script: k.script,
                    system: k.system.clone(),
                    component: od.name().to_string(),
                    field: k.field.clone(),
                }),
            }
        }
        (pins, drops)
    }

    /// The per-player half of re-keying `old` onto `new` (logic.md 7.4), and what it drops:
    /// - the old components' component-wide rows give way to the new version's `declared` modes; an old one whose
    ///   field has no declared row on the new version (gone, or now synchronized) is listed;
    /// - every object mode row (live or in a tombstone) and every feed row of an old component moves to the new
    ///   component of the same name, at the field `map_field` gives, and is dropped and listed when there is none;
    /// - a feed row whose field is no longer decoupled on its object afterwards is dropped and listed: every
    ///   player's value of a field that went from decoupled to synchronized goes.
    ///
    /// Rows of other components stay. Pure, like [`World::rekey_plan`]; [`World::apply_per_player_rekey`] writes
    /// the result. Two old fields never land on one new field: names are unique in a version.
    pub(crate) fn rekey_per_player(
        &self,
        old: &[ComponentId],
        new: &[ComponentDesc],
        declared: &[crate::per_player::Declared],
        of: Of<'_>,
    ) -> (PerPlayerRekey, Vec<PerPlayerDrop>) {
        use crate::per_player::{FeedKey, Mode, ModeKey, Tables};
        let is_meant = |x: &ObjectId| of.is_none_or(|of| of.contains(x));
        let reg = self.store.registry();
        // `None`: not an old component, untouched. `Some(Err)`: dropped, with its component's and field's names.
        let remap = |c: ComponentId, field: u16| -> Option<Result<(ComponentId, u16), (String, String)>> {
            let od = old.contains(&c).then(|| reg.get(c)).flatten()?;
            let to = heir(od, new).and_then(|nd| map_field(od, nd, field).map(|j| (nd.id(), j)));
            let name = od.fields().get(usize::from(field)).map_or_else(String::new, |f| f.name.clone());
            Some(to.ok_or_else(|| (od.name().to_string(), name)))
        };
        let names = |c: ComponentId, field: u16| -> (String, String) {
            reg.get(c).map_or_else(Default::default, |d| {
                let f = d.fields().get(usize::from(field)).map_or_else(String::new, |f| f.name.clone());
                (d.name().to_string(), f)
            })
        };
        let mut drops = BTreeSet::new();
        // The rows of other components stay where they are, and nothing goes over them.
        let mut tables: Tables = (*self.per_player).clone();
        let object_key = |k: &ModeKey, drops: &mut BTreeSet<PerPlayerDrop>| match remap(k.component, k.field) {
            None => Some(*k),
            Some(Ok((component, field))) => Some(ModeKey { component, field, object: k.object }),
            Some(Err((component, field))) => {
                drops.insert(PerPlayerDrop { component, field, object: k.object, mode: true });
                None
            }
        };
        for d in self.per_player.declared_of(old) {
            let Some(to) = remap(d.component, d.field) else { continue };
            tables.modes.remove(&ModeKey { component: d.component, field: d.field, object: None });
            let (component, field) = match to {
                Ok((c, f)) if declared.iter().any(|d| (d.component, d.field) == (c, f)) => continue,
                Ok(_) => names(d.component, d.field),
                Err(names) => names,
            };
            drops.insert(PerPlayerDrop { component, field, object: None, mode: true });
        }
        for d in declared {
            tables.modes.insert(ModeKey { component: d.component, field: d.field, object: None }, d.row);
        }
        let mut objects = self.per_player.objects_with(old);
        objects.retain(is_meant);
        // Every old row goes before a new one comes: the two versions can share a component's id.
        let modes = objects.iter().flat_map(|&o| self.per_player.modes.of(o));
        let modes: Vec<_> = modes.filter(|(k, _)| remap(k.component, k.field).is_some()).collect();
        for (k, _) in &modes {
            tables.modes.remove(k);
        }
        for (k, r) in modes {
            if let Some(k) = object_key(&k, &mut drops) {
                tables.modes.insert(k, r);
            }
        }
        let feed = objects.iter().flat_map(|&o| self.per_player.feed.of(o));
        let feed: Vec<_> = feed.filter_map(|(k, v)| Some((k, v, remap(k.component, k.field)?))).collect();
        for (k, ..) in &feed {
            tables.feed.remove(k);
        }
        for (k, v, to) in feed {
            let (component, field) = match to {
                Ok((component, field)) => {
                    let mode = tables.mode_of(k.object, component, field);
                    if mode.is_some_and(|r| r.mode == Mode::Decoupled) {
                        tables.feed.insert(FeedKey { component, field, ..k }, v.clone());
                        continue;
                    }
                    names(k.component, k.field)
                }
                Err(names) => names,
            };
            drops.insert(PerPlayerDrop { component, field, object: Some(k.object), mode: false });
        }
        let mut stones = Vec::new();
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        for (obj, stone) in self.tombstones.with(old).filter(|(x, t)| is_meant(x) && !t.modes.is_empty()) {
            let mut modes: Vec<_> =
                stone.modes.iter().filter_map(|(k, r)| object_key(k, &mut drops).map(|k| (k, *r))).collect();
            modes.sort_by_key(|(k, _)| *k);
            if modes != stone.modes {
                stones.push((obj, modes));
            }
        }
        (PerPlayerRekey { tables, stones }, drops.into_iter().collect())
    }

    /// Writes a version's declared modes where no re-key runs (a first version, or the same source again): the
    /// component-wide rows of the asset's `old` components give way to `declared`.
    pub(crate) fn set_declared(&mut self, old: &[ComponentId], declared: &[crate::per_player::Declared]) {
        use crate::per_player::ModeKey;
        if declared.is_empty() && self.per_player.declared_of(old).is_empty() {
            return;
        }
        let t = Arc::make_mut(&mut self.per_player);
        t.modes.clear_wide(old);
        for d in declared {
            t.modes.insert(ModeKey { component: d.component, field: d.field, object: None }, d.row);
        }
    }

    /// Writes a [`World::rekey_per_player`] result.
    pub(crate) fn apply_per_player_rekey(&mut self, r: PerPlayerRekey) {
        self.per_player = Arc::new(r.tables);
        if !r.stones.is_empty() {
            let t = Arc::make_mut(&mut self.tombstones);
            for (obj, modes) in r.stones {
                t.change(&obj, |stone| stone.modes = modes);
            }
        }
    }

    /// Whether `who` could edit `obj` for 7.9's loss rule: not held by another member, and not protected (7.8) by
    /// another owner.
    fn committer_may_edit(&self, who: MemberKey, obj: ObjectId) -> bool {
        self.claim_of(obj).is_none_or(|c| c.member == who) && self.protected_by(obj).is_none_or(|o| o == who)
    }

    /// The owner whose protection (7.8) covered a deleted object when it was deleted.
    pub(crate) fn stone_protected_by(&self, obj: ObjectId) -> Option<MemberKey> {
        self.tombstone(obj)?.owner
    }

    /// Puts the components of `new` in the place of those of `old` they take over from ([`heir`]) in every [`Active`]'s list of
    /// what is off (3.2c), a tombstone's too; one that has no successor drops out. Returns the live objects it changed. Call it
    /// before the rows move: a tombstone is found by them.
    pub(crate) fn relist_off(&mut self, old: &[ComponentId], new: &[ComponentDesc], of: Of<'_>) -> Vec<ObjectId> {
        let is_meant = |x: &ObjectId| of.is_none_or(|of| of.contains(x));
        let reg = Arc::clone(self.store.registry());
        let next = |c: ComponentId| match reg.get(c).filter(|_| old.contains(&c)) {
            Some(od) => heir(od, new).map(|d| d.id()),
            None => Some(c),
        };
        let relisted = |a: &Active| {
            let changes = a.listed().any(|c| next(c) != Some(c));
            changes.then(|| a.listing(a.listed().filter_map(next)).expect("no more than there were"))
        };
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        let live: Vec<_> = {
            let all = self.store.iter::<Active>().filter(|(o, _)| is_meant(o));
            all.filter_map(|(o, a)| Some((o, relisted(a)?))).collect()
        };
        for &(o, a) in &live {
            self.store.insert(o, a).expect("a row of its component");
        }
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        let gone: Vec<ObjectId> = self.tombstones.with(old).map(|t| t.0).filter(is_meant).collect();
        for o in gone {
            let had = self.tombstone(o).map(|t| t.active()).and_then(|a| relisted(&a));
            let Some(a) = had else { continue };
            Arc::make_mut(&mut self.tombstones).change(&o, |stone| {
                let row = stone.rows.iter_mut().find(|r| r.0 == ids::ACTIVE).expect("it lists something");
                row.1 = bytemuck::bytes_of(&a).to_vec();
            });
        }
        live.into_iter().map(|(o, _)| o).collect()
    }

    /// Applies `moves` as op `op` of entry `entry`: each moved row takes the commit as its row version and keeps its
    /// instance tag. Live objects are touched; a tombstone's rows are rewritten in place, in component-id order.
    pub(crate) fn apply_rekey(&mut self, moves: Vec<Move>, entry: EntryRef, op: u32) -> Result<(), Reason> {
        let v = RowVersion { entry: entry.0.0, op, tag: [0; 16], _pad: 0 };
        for m in moves {
            if m.stone {
                let done = Arc::make_mut(&mut self.tombstones).change(&m.object, |stone| {
                    let k = stone.rows.iter().position(|(c, _, _)| *c == m.from)?;
                    let (_, _, rv) = stone.rows.remove(k);
                    if let Some((to, bytes)) = m.to {
                        stone.rows.push((to, bytes, RowVersion { tag: rv.tag, ..v }));
                        stone.rows.sort_by_key(|(c, _, _)| *c);
                    }
                    Some(())
                });
                done.flatten().ok_or(Reason::Invalid { field: None })?;
                continue;
            }
            let tag = self.store.row_version(m.from, m.object).map_or([0; 16], |r| r.tag);
            self.store.remove_raw(m.from, m.object).map_err(|_| Reason::Invalid { field: None })?;
            if let Some((to, bytes)) = m.to {
                self.store.insert_raw(to, m.object, &bytes).map_err(|_| Reason::Invalid { field: None })?;
                self.store.set_row_version(to, m.object, RowVersion { tag, ..v });
            }
            self.touch(m.object, Version { entry, op });
        }
        Ok(())
    }

    /// `ids`, in order, were just put in as somebody else has them, or as they were a while ago ([`World::put_in`]). What they hold under a version of a script, or of a shader, that was replaced here since
    /// moves to the one there is, as it moved for all else when that one started ([`World::end_frame`]): no step makes that start again for them, and on the old version they would be dead for good.
    ///
    /// Nothing is touched if none of them has such a row, and nearly always none has. Nor is what they hold under a version that still waits for its votes: that is for its start. What somebody else
    /// protects and what would lose data stays as it is, and its script rests. It costs the scripts' types here, and what moves.
    pub(crate) fn follow_versions(&mut self, ids: &[ObjectId]) {
        let mut replaced: BTreeMap<AssetId, Vec<ComponentId>> = BTreeMap::new();
        for (&c, a) in self.script_ids.iter() {
            // In a part: what came is here.
            let has_rows = self.store.count(c) > 0 || self.tombstones.with(&[c]).next().is_some();
            if !has_rows || self.data_of(a).is_none_or(|(_, types)| types.contains(&c)) {
                continue;
            }
            let waits = self.pending_of(a).filter(|p| p.void.is_none()).is_some_and(|p| p.components.contains(&c));
            if !waits {
                replaced.entry(*a).or_default().push(c);
            }
        }
        for (a, old) in replaced {
            let has_live = |x: &ObjectId| old.iter().any(|c| self.store.get_raw(*c, *x).is_some());
            let mut of: BTreeSet<ObjectId> = ids.iter().copied().filter(has_live).collect();
            // In a part: as above.
            of.extend(self.tombstones.with(&old).map(|t| t.0).filter(|x| ids.binary_search(x).is_ok()));
            let version = self.module_of(&a).map(|m| m.version).or_else(|| self.idle_of(&a).map(|i| i.version));
            let (Some((_, types)), Some(by), Some(version)) = (self.data_of(&a), self.author_of(&a), version) else {
                continue;
            };
            let reg = self.store.registry();
            let new: Vec<ComponentDesc> = types.iter().filter_map(|c| reg.get(*c).cloned()).collect();
            if of.is_empty() || new.len() < types.len() {
                continue;
            }
            let modes = self.per_player.declared_of(&types);
            let (report, _) = self.rekey_plan(&old, &new, &modes, by.key, Some(&of));
            let owner = |x: ObjectId| self.protected_by(x).or_else(|| self.stone_protected_by(x));
            for x in report.blocked.into_iter().filter(|x| owner(*x).is_some_and(|o| o != by.key)) {
                of.remove(&x);
            }
            let (_, moves) = self.rekey_plan(&old, &new, &modes, by.key, Some(&of));
            let mut w = self.clone();
            for x in w.relist_off(&old, &new, Some(&of)) {
                w.touch(x, version);
            }
            let moved = w.apply_rekey(moves, version.entry, version.op);
            debug_assert!(moved.is_ok(), "a planned re-key applies: {moved:?}");
            if moved.is_err() {
                continue;
            }
            let (per_player, _) = self.rekey_per_player(&old, &new, &modes, Some(&of));
            w.apply_per_player_rekey(per_player);
            w.settle_apart(&self.store);
            *self = w;
        }
    }

    /// The per-row edit checks for a row a script writes to an engine component (7.9), with no author: the
    /// component must be marked writable, a hand carries no script's writes, a held object's pose is the holder's,
    /// and the row must be valid as an edit's would be. pe-replica passes the returned closure to the runner, which
    /// faults the call on an `Err`. The sets it needs are taken now, so it borrows nothing of the world.
    pub fn script_row_checker(&self) -> impl Fn(ComponentId, ObjectId, &[u8]) -> Result<(), String> + use<> {
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        let held: BTreeSet<ObjectId> = self.claims.keys().copied().collect();
        // Hands and player bodies take no script's writes: only world logic and the mover place them (7.5, 8.2).
        let mut hands: BTreeSet<ObjectId> = self.store.rows(ids::HAND).map(|(id, _)| id).collect();
        if self.store.registry().get(ids::PLAYER).is_some() {
            // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
            for (b, _) in self.store.rows(ids::PLAYER) {
                hands.insert(b);
                hands.extend(self.store.children(b));
            }
        }
        let sizes = self.sizes_for_scripts();
        move |c, obj, bytes| {
            let e = ENGINE_COMPONENTS.iter().find(|e| e.id == c).ok_or("not an engine component a script names")?;
            if !e.scripts_may_write {
                return Err(format!("{} is not written by scripts", e.name));
            }
            if hands.contains(&obj) {
                return Err("a hand or a player body takes no script's writes".into());
            }
            if c == ComponentId::TRANSFORM && held.contains(&obj) {
                return Err("held".into());
            }
            if c == ComponentId::TRANSFORM
                && let Some(limit) = sizes.as_ref().and_then(|s| s.scaled_past(obj, bytes))
            {
                return Err(format!("with this scale it would reach farther than the {limit} m this domain takes"));
            }
            if c == ids::LIGHT {
                let l: Light = bytemuck::try_pod_read_unaligned(bytes).map_err(|_| "Light size")?;
                if let Some(f) = l.invalid_angle() {
                    return Err(format!("Light field {f}"));
                }
            }
            if c == ids::SOUND {
                let s: Sound = bytemuck::try_pod_read_unaligned(bytes).map_err(|_| "Sound size")?;
                if let Some(f) = s.invalid_field() {
                    return Err(format!("Sound field {f}"));
                }
            }
            Ok(())
        }
    }

    /// Runs one logic stage (9.2a): keeps the stage-start state, then calls `f` with the store, the guard (objects a
    /// script may not remove: held ones), the faulted assets, the row check and the world's side of the physical
    /// commands (7.9). pe-replica builds pe-logic's `StageCtx` from them and returns the runner's report through `f`.
    /// The guard and the check are shared, since a method's rows are checked from inside its caller's call (logic.md
    /// 3.8).
    pub fn logic_stage<R>(
        &mut self,
        f: impl FnOnce(&mut SimStore, &StageGuard, &BTreeSet<AssetId>, &StageCheck, &crate::acts::StageActs) -> R,
    ) -> R {
        self.stage_start = Some(self.store.clone());
        // In a part: fewer than there are, until scripts go by cell (world-model.md 3.5a, "Known limits").
        let held: BTreeSet<ObjectId> = self.claims.keys().copied().collect();
        let acts = crate::acts::StageActs {
            held: held.clone(),
            shape_limit: self.shape_limit(),
            tombstones: Arc::clone(&self.tombstones),
            guests: Arc::clone(&self.guests),
            guest_limits: self.guest_limits(),
            cells: crate::shapes::StageCells::of(self),
            part: crate::stage_part::StagePart::of(self),
            counts: self.in_parts().then(|| {
                let counts = crate::guests::StageCounts {
                    places: self.places(),
                    counted: Arc::clone(&self.counted),
                    made_in: Arc::default(),
                };
                self.stage_counts = Some(counts.clone());
                counts
            }),
            guest_scripts: self.modules.iter().filter(|(_, m)| m.by.guest).map(|(a, m)| (*a, m.by.key)).collect(),
            steps_before: self.steps_before,
        };
        let guard: StageGuard = Arc::new(move |o: ObjectId| held.contains(&o));
        let faulted: BTreeSet<AssetId> =
            self.modules.iter().filter(|(_, m)| m.faulted.is_some()).map(|(a, _)| *a).collect();
        let check: StageCheck = Arc::new(self.script_row_checker());
        f(&mut self.store, &guard, &faulted, &check, &acts)
    }

    /// Records what a logic stage did (9.2a): tombstones for the removed objects from the stage-start state, `SimSize`
    /// for the created ones, the faulted marks, and the physics effects for pe-replica.
    pub fn after_logic(&mut self, frame: Frame, report: &LogicReport) -> Footprint {
        // Without `logic_stage` first there is no stage-start state and the removed objects would leave no tombstones:
        // a wiring slip, loud in debug builds (@chunks-reviewer's code Low 2).
        debug_assert!(self.stage_start.is_some(), "after_logic without logic_stage");
        let start = self.stage_start.take().unwrap_or_else(|| self.store.clone());
        if !report.open.is_empty() {
            // In the cells they lay in as the stage started, and what it made where that is now.
            let now = std::mem::replace(&mut self.store, start.clone());
            let places = self.places();
            let new: BTreeSet<ObjectId> = report.open.iter().copied().collect();
            let lean = self.scripts_lean(&new, &report.open_by, frame);
            // What is here only as it was isn't missing: nobody is to look for it, or sign that there is none. Its newest state is wanted (@pushout-eng), of where it
            // was before: the stage may have deleted or moved it.
            let (old, missing): (BTreeSet<_>, BTreeSet<_>) =
                report.wants.iter().copied().partition(|(_, id)| self.is_old_thing(*id));
            self.want_newest_of(old.into_iter().map(|(_, id)| id), frame);
            self.store = now;
            let was = (Arc::clone(&self.open), self.leaning_by());
            self.mark_open_in(new, frame, &places);
            lean.into_iter().for_each(|(x, on)| self.lean((&was.0, &was.1), [x].into(), &on));
            self.follow_open();
            self.want_newest_in(report.open_by.values().flat_map(|s| s.places.iter().copied()), frame);
            self.want(&missing, frame, &places);
            // What went as a guess is one still: the others may have it (@pushout-eng). Only what this very stage made nobody else can have.
            let gone = |x: &ObjectId| !self.store.exists(*x) && !start.exists(*x);
            let gone: Vec<ObjectId> = report.open.iter().copied().filter(gone).collect();
            self.forget_open(&gone);
        }
        let mut fp = Footprint::default();
        let expires =
            Frame(frame.0.saturating_add(self.rate.frames(std::time::Duration::from_secs(TOMBSTONE_SECONDS))));
        let removed: BTreeSet<ObjectId> = report.removed.iter().copied().collect();
        let mut stones = Vec::new();
        for &d in &report.removed {
            // An object created and removed in this stage has no stage-start record and leaves no tombstone.
            if start.exists(d) {
                stones.push((d, crate::apply::tombstone_of(&start, d, EntryRef(Hash::ZERO), frame, expires)));
            }
        }
        if !stones.is_empty() {
            // Where they lay as the stage started.
            let now = std::mem::replace(&mut self.store, start.clone());
            self.place_stones(&mut stones);
            self.store = now;
        }
        crate::per_player::bury(&mut self.per_player, &mut stones);
        self.forget_happened(&report.removed);
        self.forget_stops(&report.removed);
        if !stones.is_empty() {
            let t = Arc::make_mut(&mut self.tombstones);
            for (d, s) in stones {
                t.insert(d, s);
            }
        }
        // In a part: each row by itself, and those of what is here are.
        if self.claims.keys().any(|o| removed.contains(o)) {
            Arc::make_mut(&mut self.claims).retain(|o, _| !removed.contains(o));
        }
        for &(id, spawner) in &report.created {
            if !self.store.exists(id) {
                continue;
            }
            let scale = self
                .store
                .world_transform(spawner)
                .map_or(1.0, |t| t.scale.iter().fold(0.0_f32, |m, s| m.max(s.abs())) as f64);
            let metres = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let _ = self.store.insert(id, SimSize { metres });
            fp.created.push(id);
        }
        // A copy's objects keep the source's `SimSize` (7.9); one copied and removed in this stage is skipped.
        fp.created.extend(report.copied.iter().filter(|&&id| self.store.exists(id)).copied());
        // The velocities, for pe-replica: the last one per body, on a live dynamic body that still exists, in id order
        // (pe-replica orders it after the body's own change).
        let mut launched: BTreeMap<ObjectId, crate::acts::Launch> = BTreeMap::new();
        for l in &report.launched {
            let dynamic =
                RigidBody::on(&self.store, l.object).is_some_and(|b| b.kind == crate::components::body_kind::DYNAMIC);
            if dynamic && !crate::templates::inert_in(&self.store, l.object) {
                launched.insert(l.object, *l);
            } else {
                launched.remove(&l.object);
            }
        }
        fp.velocities = launched.into_values().collect();
        let mut placed: BTreeSet<ObjectId> = BTreeSet::new();
        for &b in &report.placed {
            if self.store.exists(b) && placed.insert(b) {
                fp.placed.push(b);
            }
        }
        for &(asset, code) in &report.faults {
            if let Some(m) = self.module_of(&asset)
                && m.faulted.is_none()
                && (1..=13).contains(&code)
            {
                Arc::make_mut(&mut self.modules).get_mut(&asset).expect("present").faulted = Some((frame, code));
            }
        }
        self.remark_made(&report.orphaned);
        let ids = report.removed.iter().chain(&report.orphaned).chain(&fp.created).copied();
        match self.stage_counts.take() {
            Some(c) => {
                let at = |x| c.places.cell(x).map_or(Place::Nowhere, Place::In);
                let made_in = std::mem::take(&mut *c.made_in.lock().expect("the stage is over"));
                self.settle_guests_at(&start, at, &made_in, ids);
            }
            None => self.settle_guests_at(&start, |_| Place::Nowhere, &BTreeMap::new(), ids),
        }
        fp.removed.extend(report.removed.iter().filter(|o| start.has::<RigidBody>(**o)).copied());
        for &o in &report.orphaned {
            fp.reparented.push((o, true));
        }
        // What a destroy left behind may have come out of a folder, or from under something that is off, and so into play.
        if !report.orphaned.is_empty() {
            fp.rows.extend(self.settle_switched(&start, frame));
        }
        // A set, since scripts can write thousands of rows in a step, some more than once.
        let mut moved = BTreeSet::new();
        for &(c, o) in &report.written {
            if c == ComponentId::TRANSFORM && RigidBody::on(&self.store, o).is_some() && moved.insert(o) {
                fp.rows.push((o, c));
            }
        }
        fp.touched = self.settle_apart(&start);
        let wrote = report.written.iter().map(|r| r.1).chain(report.orphaned.iter().copied());
        self.guess_what_scripts_did(&start, wrote.collect(), frame);
        fp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `stage_reads` adds what `after_logic` reads for a script's commands: the spawner's ancestors (the created
    /// object's `SimSize`) and the removed object's stage-start parent, keeps them
    /// apart from the touched objects, and adds nothing to a script that neither created nor removed.
    #[test]
    fn stage_reads_add_the_spawners_ancestors_and_the_tombstones_parent() {
        let o = ObjectId::from_u128;
        let mut start = SimStore::new(Arc::new(pe_sim::Registry::new()), 1);
        for k in 1..=6 {
            start.create(o(k)).unwrap();
        }
        // 1 > 2 > 3, the spawner; 4 > {5, 6}, and 5 is removed.
        for (child, parent) in [(2, 1), (3, 2), (5, 4), (6, 4)] {
            start.set_parent(o(child), Some(o(parent)), None).unwrap();
        }
        let mut end = start.clone();
        end.create(o(7)).unwrap();
        end.destroy(o(5)).unwrap();
        let script = |k: u8, touched: Vec<ObjectId>, reads: Vec<ObjectId>| ScriptTouch {
            script: [k; 32],
            reads_other: false,
            touched,
            reads,
        };
        let mut report = LogicReport {
            created: vec![(o(7), o(3))],
            removed: vec![o(5)],
            scripts: vec![script(1, vec![o(3), o(5), o(7)], vec![o(9)]), script(2, vec![o(6)], vec![])],
            ..LogicReport::default()
        };
        stage_reads(&start, &end, &mut report);
        assert_eq!(report.scripts[0].reads, [o(1), o(2), o(4), o(9)]);
        assert_eq!(report.scripts[1].reads, []);
    }

    /// `stage_reads` adds the ancestors of what a script gave a velocity or placed (whether it is inert, 7.9), and
    /// nothing for one it didn't touch.
    #[test]
    fn stage_reads_add_a_launched_or_placed_objects_ancestors() {
        let o = ObjectId::from_u128;
        let mut start = SimStore::new(Arc::new(pe_sim::Registry::new()), 1);
        for k in 1..=5 {
            start.create(o(k)).unwrap();
        }
        // 1 > 2, launched; 3 > 4, placed; 5 alone.
        for (child, parent) in [(2, 1), (4, 3)] {
            start.set_parent(o(child), Some(o(parent)), None).unwrap();
        }
        let end = start.clone();
        let script = |k: u8, touched: Vec<ObjectId>| ScriptTouch { script: [k; 32], touched, ..ScriptTouch::default() };
        let mut report = LogicReport {
            launched: vec![crate::acts::Launch { object: o(2), linear: [1.0; 3], angular: [0.0; 3] }],
            placed: vec![o(4)],
            scripts: vec![script(1, vec![o(2), o(4)]), script(2, vec![o(5)])],
            ..LogicReport::default()
        };
        stage_reads(&start, &end, &mut report);
        assert_eq!(report.scripts[0].reads, [o(1), o(3)]);
        assert_eq!(report.scripts[1].reads, []);
    }

    /// The table's value of an asset with only the pending commit `p`.
    fn waiting(p: &PendingCommit) -> TableValue<'_> {
        TableValue { pending: Some(p), ..Default::default() }
    }

    fn pending() -> PendingCommit {
        let (a, b, c) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        PendingCommit {
            version: Version { entry: EntryRef(Hash([10; 32])), op: 1 },
            author: a,
            source: BlobRef { hash: [8; 32], len: 64 },
            toolchain: Hash([1; 32]),
            sdk: Hash([2; 32]),
            author_module: Hash([3; 32]),
            components: vec![ComponentId(1 << 100)],
            modes: Vec::new(),
            commit_frame: Frame(5),
            deadline: Frame(1205),
            voters: vec![a, b, c],
            attested: vec![(a, Frame(5))],
            failed: vec![(b, Frame(6), BuildFailure::Mismatch), (c, Frame(7), BuildFailure::Local)],
            void: Some((Frame(7), VoidKind::QuorumUnreachable)),
            by: Author { key: a, guest: true },
        }
    }

    /// `born` round-trips, and decoding stays strict: a row without both steps, a born after the change, or anything after
    /// it does not decode (one row, one byte string).
    #[test]
    fn born_round_trips_and_decodes_strictly() {
        let row = ModuleRow {
            version: Version { entry: EntryRef(Hash([4; 32])), op: 2 },
            source: BlobRef { hash: [5; 32], len: 64 },
            toolchain: Hash([1; 32]),
            sdk: Hash([2; 32]),
            author_module: Hash([3; 32]),
            components: vec![ComponentId(1 << 40)],
            activate_at: Frame(9),
            faulted: Some((Frame(12), 3)),
            born: 4,
            changed: 9,
            local: false,
            by: Author::LOGIC,
        };
        assert_eq!(ModuleRow::from_bytes(&row.to_bytes()), Some(row.clone()));
        let b = row.to_bytes();
        assert_eq!(ModuleRow::from_bytes(&b[..b.len() - 33]), None, "a row that doesn't say whose it is");
        let by = Author { key: MemberKey([7; 32]), guest: true };
        let guests = ModuleRow { by, ..row.clone() };
        assert_eq!(ModuleRow::from_bytes(&guests.to_bytes()), Some(guests));
        let nobody = Author { guest: true, ..Author::LOGIC };
        assert_eq!(ModuleRow::from_bytes(&ModuleRow { by: nobody, ..row.clone() }.to_bytes()), None);
        let later = ModuleRow { born: 10, ..row.clone() };
        assert_eq!(ModuleRow::from_bytes(&later.to_bytes()), None, "born after it changed");
        let mut long = row.to_bytes();
        long.push(0);
        assert_eq!(ModuleRow::from_bytes(&long), None, "strict: nothing after the steps");
    }

    /// A local script's mark is one flag bit of the table's value: a shared row's value is what it was, and a mark with
    /// no current row, or an unknown flag, does not decode.
    #[test]
    fn a_local_mark_is_a_flag_of_the_tables_value() {
        let row = ModuleRow {
            version: Version { entry: EntryRef(Hash([4; 32])), op: 2 },
            source: BlobRef { hash: [5; 32], len: 64 },
            toolchain: Hash([1; 32]),
            sdk: Hash([2; 32]),
            author_module: Hash([3; 32]),
            components: vec![ComponentId(1 << 40)],
            activate_at: Frame(9),
            faulted: None,
            born: 4,
            changed: 9,
            local: false,
            by: Author::LOGIC,
        };
        let marked = ModuleRow { local: true, ..row.clone() };
        let (s, l) = (
            modules_value(TableValue { current: Some(&row), ..Default::default() }),
            modules_value(TableValue { current: Some(&marked), ..Default::default() }),
        );
        assert_eq!((s[0], l[0], s[1..] == l[1..]), (1, 5, true));
        assert_eq!(modules_value_from(&s), Some((Some(row), None, None)));
        assert_eq!(modules_value_from(&l), Some((Some(marked), None, None)));
        for flags in [0, 4, 6, 9, 13, 16] {
            let mut b = l.clone();
            b[0] = flags;
            assert_eq!(modules_value_from(&b), None, "flags {flags}");
        }
    }

    /// An idle entry takes the place of the current row, alone or beside a pending commit, and decodes strictly.
    #[test]
    fn an_idle_entry_round_trips_and_decodes_strictly() {
        let entry = IdleScript {
            version: Version { entry: EntryRef(Hash([4; 32])), op: 2 },
            source: BlobRef { hash: [5; 32], len: 64 },
            components: vec![ComponentId(1 << 40), ComponentId(1 << 41)],
            ran: Some(Ran { born: 4, changed: 9 }),
            kind: Kind::Shared,
            by: Author { key: MemberKey([7; 32]), guest: true },
        };
        let p = pending();
        for (kind, ran) in [(Kind::Shared, entry.ran), (Kind::Local, None)] {
            let i = IdleScript { kind, ran, ..entry.clone() };
            for with in [None, Some(&p)] {
                let b = modules_value(TableValue { idle: Some(&i), pending: with, ..Default::default() });
                assert_eq!(b[0], 8 | (u8::from(with.is_some()) << 1) | ((kind as u8) << 2));
                assert_eq!(modules_value_from(&b), Some((None, Some(i.clone()), with.cloned())));
            }
        }
        let bad = |i: IdleScript| assert_eq!(IdleScript::from_bytes(&i.to_bytes()), None);
        bad(IdleScript { ran: Some(Ran { born: 10, changed: 9 }), ..entry.clone() });
        bad(IdleScript { components: vec![ComponentId(1 << 41), ComponentId(1 << 40)], ..entry.clone() });
        let mut long = entry.to_bytes();
        long.push(0);
        assert_eq!(IdleScript::from_bytes(&long), None);
    }

    /// The pending row's failures round-trip, and decoding is strict: out of order, a non-voter, a voter that also
    /// attested, or an unknown reason does not decode.
    #[test]
    fn failures_round_trip_and_decode_strictly() {
        let p = pending();
        assert_eq!(modules_value_from(&modules_value(waiting(&p))), Some((None, None, Some(p.clone()))));
        let bad = |edit: &dyn Fn(&mut PendingCommit)| {
            let mut q = pending();
            edit(&mut q);
            modules_value_from(&modules_value(waiting(&q)))
        };
        assert_eq!(bad(&|q| q.failed.reverse()), None, "out of order");
        assert_eq!(bad(&|q| q.failed[0].0 = MemberKey([9; 32])), None, "a non-voter");
        assert_eq!(bad(&|q| q.failed[0].0 = MemberKey([1; 32])), None, "the attester");
        let mut b = modules_value(waiting(&p));
        let n = b.len();
        // The last failure's reason sits before the void (kind u8 + frame u64) and whose it is (33 bytes).
        b[n - 1 - 1 - 8 - 33] = 0;
        assert_eq!(modules_value_from(&b), None, "an unknown reason");
    }

    #[test]
    fn the_shared_void_rule_counts_neither_attested_nor_failed() {
        let mut p = pending();
        p.void = None;
        // q(3) = 2: A attested, B and C failed, so 1 + 0 < 2.
        assert!(p.quorum_unreachable(|_| true));
        p.failed.pop();
        assert!(!p.quorum_unreachable(|_| true), "C could still attest");
        assert!(p.quorum_unreachable(|k| *k != MemberKey([3; 32])), "unless C left");
    }

    /// A pending commit's declared modes (logic.md 7.4) round-trip; a commit without any keeps its old record; and
    /// decoding is strict: out of order, a component not the commit's, or a selector naming a member does not decode.
    #[test]
    fn declared_modes_round_trip_in_the_pending_record() {
        use crate::per_player::{Declared, Mode, ModeRow, Selector};
        let c = ComponentId(1 << 100);
        let row = ModeRow { mode: Mode::Decoupled, selector: Selector::Sum };
        let d = |field| Declared { component: c, field, row };
        let plain = modules_value(waiting(&pending()));
        let mut p = pending();
        p.modes = vec![d(0), d(2)];
        let b = modules_value(waiting(&p));
        assert_eq!(b.len(), plain.len() + 4 + 2 * 52);
        assert_eq!(modules_value_from(&b), Some((None, None, Some(p.clone()))));
        for bad in [
            vec![d(2), d(0)],
            vec![d(0), d(0)],
            vec![Declared { component: ComponentId(1 << 101), ..d(0) }],
            vec![Declared { row: ModeRow { selector: Selector::Member(MemberKey([1; 32])), ..row }, ..d(0) }],
        ] {
            let mut q = pending();
            q.modes = bad;
            assert_eq!(modules_value_from(&modules_value(waiting(&q))), None);
        }
    }
}
