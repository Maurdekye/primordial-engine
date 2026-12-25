//! Seam S6, WorldApi (feature `world-api`): the trait and its request and result types, from @api-eng's proposal
//! (`docs/spec/api.md` section 11; `crates/pe-api/src/s6.rs` at ws/api 001dffec, moved here unchanged except as
//! noted below). The JSON these types serialize to is the MCP surface (spec sections 4-8).
//!
//! Field values cross the seam as JSON (`Json`), in the forms of spec 4.4. pe-api parses them against the world's
//! schema into pe-world's binary types, once, on the author's machine. This keeps pe-seams free of pe-world.
//!
//! **The ids here are S6's text forms** (`"o:…"`, `"e:…"`, `"x:…"`, `"m:…"`, `"l:…"`): the wire spelling of S1's
//! binary ids, one spelling per id, so ids compare as text. Convert with `From` in both directions; an object id's
//! 16 bytes are its `u128` in big-endian order, so text order is numeric order.
//!
//! Changes from s6.rs (v0): the JSON Schema pattern of each id now asks for twice as many hex digits as the id has
//! bytes (it asked for as many, so a schema-validating client would have refused every real id); `From`
//! conversions to and from S1's types; `MemberId` is no longer a stand-in.
//!
//! **S6 v1.19 (U4 a, the user's; @coordinator-opus's hard rename):** the surface says "settled" where it said "final":
//! `settled_frame`, `Status::Settled`, `"settled"` (the query point, the wait, an item's flag), `settled_only` and the
//! `settled` session event. A settled frame is this machine's own, and an action can still arrive below it and be
//! applied (api.md 5.1). pe-mcp refuses the old names with an error naming the new one.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A field value or a position, in the JSON forms of spec 4.4.
pub type Json = serde_json::Value;
pub type Frame = u64;

// ---- ids -----------------------------------------------------------------------------------------------------------

macro_rules! hex_id {
    ($(#[$m:meta])* $name:ident, $bytes:expr, $hex:literal, $prefix:literal) => {
        $(#[$m])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; $bytes]);

        impl $name {
            pub const PREFIX: &'static str = $prefix;
            pub fn parse(s: &str) -> Option<Self> {
                let h = s.strip_prefix($prefix)?;
                if h.len() != 2 * $bytes {
                    return None;
                }
                let mut out = [0u8; $bytes];
                // Lowercase hex only, no sign: one spelling per id, so ids compare as text.
                if !h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
                    return None;
                }
                for (i, o) in out.iter_mut().enumerate() {
                    *o = u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok()?;
                }
                Some($name(out))
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str($prefix)?;
                for b in self.0 {
                    write!(f, "{b:02x}")?;
                }
                Ok(())
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(self, f)
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                $name::parse(&s).ok_or_else(|| {
                    serde::de::Error::custom(concat!("expected ", $prefix, " and ", stringify!($bytes), " bytes of hex"))
                })
            }
        }
        impl JsonSchema for $name {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                stringify!($name).into()
            }
            fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
                schemars::json_schema!({
                    "type": "string",
                    "pattern": concat!("^", $prefix, "[0-9a-f]{", stringify!($hex), "}$"),
                })
            }
        }
    };
}

hex_id!(
    /// A world-scoped object id (S1: 128 bits), `"o:"` and 32 hex digits.
    ObjectId, 16, 32, "o:"
);
hex_id!(
    /// An entry id (S1: a 256-bit hash), `"e:"` and 64 hex digits.
    EntryId, 32, 64, "e:"
);
hex_id!(
    /// A transaction ("change") id: the id of its edit entry, `"x:"` and 64 hex digits.
    TxId, 32, 64, "x:"
);
hex_id!(
    /// A member's public key (S1's `MemberKey`), `"m:"` and 64 hex digits.
    MemberId, 32, 64, "m:"
);
hex_id!(
    /// A world's line id (world-model.md 2.3, `LineId`), `"l:"` and 64 hex digits.
    LineId, 32, 64, "l:"
);

// ---- conversions to and from S1's ids -------------------------------------------------------------------------------

impl core::convert::From<crate::ObjectId> for ObjectId {
    fn from(id: crate::ObjectId) -> Self {
        ObjectId(id.to_u128().to_be_bytes())
    }
}

impl core::convert::From<ObjectId> for crate::ObjectId {
    fn from(id: ObjectId) -> Self {
        crate::ObjectId::from_u128(u128::from_be_bytes(id.0))
    }
}

impl core::convert::From<crate::EntryRef> for EntryId {
    fn from(e: crate::EntryRef) -> Self {
        EntryId(e.0.0)
    }
}

impl core::convert::From<EntryId> for crate::EntryRef {
    fn from(e: EntryId) -> Self {
        crate::EntryRef(crate::Hash(e.0))
    }
}

impl core::convert::From<crate::EntryRef> for TxId {
    fn from(e: crate::EntryRef) -> Self {
        TxId(e.0.0)
    }
}

impl core::convert::From<TxId> for crate::EntryRef {
    fn from(t: TxId) -> Self {
        crate::EntryRef(crate::Hash(t.0))
    }
}

impl core::convert::From<crate::MemberKey> for MemberId {
    fn from(k: crate::MemberKey) -> Self {
        MemberId(k.0)
    }
}

impl core::convert::From<MemberId> for crate::MemberKey {
    fn from(m: MemberId) -> Self {
        crate::MemberKey(m.0)
    }
}

impl core::convert::From<crate::LineId> for LineId {
    fn from(l: crate::LineId) -> Self {
        LineId(l.0.0)
    }
}

impl core::convert::From<LineId> for crate::LineId {
    fn from(l: LineId) -> Self {
        crate::LineId(crate::Hash(l.0))
    }
}

// Spec 4.2: pe-api issues `"v:"` and 16 hex digits, a prefix of the id of the last edit entry that changed the
// object, and sends the full expected entry id in the edit entry. Plain comment here, the short doc below is the
// schema's: it repeats in every tool that names a version, and the tool list has a byte budget (api.md 6.2).
/// An object's or script's version, opaque. `"any"` in an `if_version` makes a plain write.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Version(pub String);

impl Version {
    pub const ANY: &'static str = "any";
    pub fn is_any(&self) -> bool {
        self.0 == Self::ANY
    }
}

// Resolved by pe-api against a snapshot. (Plain comment: the doc below repeats in five tools, api.md 6.2's budget.)
/// An object: an id (`"o:…"`), a path (`"/Table/Lamp"`), a `$ref` made in the same change, or `"me"` (your player).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ObjRef(pub String);

/// A script by id (`"a:<64 hex>"`), or a `$name` for a new one in this change.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ScriptRef(pub String);

/// An opaque position in this process's change stream, or a page token.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Cursor(pub String);

/// One MCP connection, or one in-process client. pe-api keeps its table of versions seen per connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionId(pub u64);

// ---- callers and attribution (spec 4.5, 10) -----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Read,
    Edit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProducerKind {
    /// A person's own direct actions: hands, the inspector, in-game tools (pe-world's `Actor::Person`).
    Hand,
    /// pe-world's `Actor::Agent`.
    Agent,
}

/// The engine-written producer label (spec 4.5). Set from the connection, never from arguments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Producer {
    pub kind: ProducerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// A guest who prompted an owner's agent (M5 panels).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<MemberId>,
}

/// Who is calling, built by the adapter from the token (spec 10.2). Rights come from here, never from arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub connection: ConnectionId,
    pub principal: String,
    pub member: MemberId,
    pub scopes: BTreeSet<Scope>,
    pub producer: Producer,
    /// Hold each transaction for the owner's approval (C11: off by default).
    pub confirm: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MemberBrief {
    pub member: MemberId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectBrief {
    pub id: ObjectId,
    pub name: String,
}

// ---- snapshots ------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AtName {
    /// The newest published frame (predicted).
    Latest,
    /// Newest settled frame.
    Settled,
}

/// Which snapshot to read: `"latest"`, `"settled"`, or a frame still retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum At {
    Named(AtName),
    Frame(Frame),
}

impl Default for At {
    fn default() -> Self {
        At::Named(AtName::Latest)
    }
}

// ---- session (spec 5.1) --------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    Fine,
    Thin,
    SomeActionsDropped,
    CatchingUp,
    WatchingOnly,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Limits {
    pub tx_per_s: u32,
    pub tx_burst: u32,
    pub ops_per_tx: u32,
    pub objects_per_tx: u32,
    pub payload_bytes_per_tx: u32,
    pub query_limit_max: u32,
    pub watch_wait_ms_max: u32,
    pub capture_size_max: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorldBrief {
    pub line: LineId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Me {
    pub member: MemberId,
    pub name: String,
    pub principal: String,
    pub producer: Producer,
    pub role: String,
    /// The role's permissions, in the role system's own words.
    pub may: Vec<String>,
    pub scopes: Vec<Scope>,
    /// The player's own scale (metres are the world's).
    pub scale: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MemberInfo {
    pub member: MemberId,
    pub name: String,
    pub role: String,
    pub here: bool,
    /// (S6 v1.16; api.md 5.1.) Linked, but this machine hasn't heard it acting for this many seconds, past the bound
    /// at which its players are told "<player> isn't responding" (app.md 4). Judged by this machine alone. Left out
    /// while it is heard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_responding_s: Option<u32>,
    /// (S6 v1.18; api.md 5.1.) How the caller's member and this one stand by their frame signatures, as this machine
    /// compared them. Left out for the caller's own member and while nothing is compared yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<SyncInfo>,
}

/// (S6 v1.18; api.md 5.1; M2 F2.) Two members' frame signatures, as this machine compared them: `in_step` (a digest
/// matched with equal roots), `catching_up` (none matched for a few signature periods: one lacks actions, not a
/// fault) or `desynced` (a digest matched and the roots differed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    InStep,
    CatchingUp,
    Desynced,
}

/// (S6 v1.18.) A pair's state, with its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SyncInfo {
    pub state: SyncState,
    /// `desynced`: the frame where the roots first differed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_frame: Option<Frame>,
    /// The newest frame they matched at with equal roots; left out when they never have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_in_step_frame: Option<Frame>,
}

impl SyncInfo {
    /// pe-agree's pair state (S3 v1.26) as S6 says it; `None` while nothing is compared.
    pub fn of(state: crate::PairState) -> Option<SyncInfo> {
        use crate::PairState as P;
        let f = |x: Option<crate::Frame>| x.map(|x| x.0);
        Some(match state {
            P::Unknown => return None,
            P::InStep { at } => {
                SyncInfo { state: SyncState::InStep, since_frame: None, last_in_step_frame: Some(at.0) }
            }
            P::CatchingUp { last_in_step } => {
                SyncInfo { state: SyncState::CatchingUp, since_frame: None, last_in_step_frame: f(last_in_step) }
            }
            P::Desynced { since, last_in_step, .. } => {
                SyncInfo { state: SyncState::Desynced, since_frame: Some(since.0), last_in_step_frame: f(last_in_step) }
            }
        })
    }
}

/// (S6 v1.18.) Two members, the lower key first, and how they stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PairInfo {
    pub a: MemberId,
    pub b: MemberId,
    pub sync: SyncInfo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfo {
    pub world: WorldBrief,
    pub me: Me,
    pub members: Vec<MemberInfo>,
    pub frame: Frame,
    // Settled on this machine (api.md 5.1): its own view; an action can still arrive below it and be applied. It never
    // falls within one WorldApi (pe-api's floor; a new session builds a new one, frames restart). A change's status
    // and `settled` flag follow the same rule: the floor only keeps this number from falling. A plain comment, since
    // the tool list is at its budget.
    pub settled_frame: Frame,
    pub tick_hz: u32,
    pub link: Link,
    /// False while this machine is catching up; `apply` then refuses with `not_ready`.
    pub caught_up: bool,
    /// Read from the view, never inferred from two frame numbers (api.md 5.1; S6 v1.5).
    pub health: SessionHealth,
    /// Whether an admin of the world is present: with none, the session keeps nothing (user ruling, file 18).
    pub kept: bool,
    pub limits: Limits,
    // Held batches with the caller's changes, for world_held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<HeldBatch>,
    /// Scripts this machine can't run, so `health: agreed` never hides one (api.md 5.1; S6 v1.9). Left out when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts_not_running: Vec<ScriptNotRunning>,
    /// (S6 v1.18; api.md 5.1.) Admins only: every pair this machine compares by frame signatures. Left out when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<PairInfo>,
    /// (S6 v1.25.) How far this machine sees; left out where the whole world is here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surroundings: Option<Surroundings>,
    /// For tests, when asked for (api.md 5.1, "What tests read").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Parts>,
}

/// What `session` takes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionAsk {
    // Gives `parts`. Left out of the tool schema: it's for tests, and no agent needs it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(skip)]
    pub cells: bool,
}

/// What this machine has of the world and what the others cost it, for tests (api.md 5.1, "What tests read").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Parts {
    /// The frame it was taken at: about once a second.
    pub as_of: Frame,
    /// The hash of the whole world at the last settled signature frames, newest first.
    pub signed: Vec<SignedAt>,
    /// Everyone this machine has sent anything to or had anything from, those who left among them.
    pub traffic: Vec<MemberTraffic>,
    /// The cells of the world this machine has or is getting, by name. Left out where the whole world is here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<CellPart>,
    /// How much it holds, all in all. Left out where the whole world is here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds: Option<Holds>,
}

/// One cell of the world on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CellPart {
    /// `"<level>:<x>,<y>,<z>"`: a cell of level n is 1,024 m × 2^n wide, and x, y, z count cells of its level. Every
    /// machine names a cell alike.
    pub cell: String,
    pub state: CellIs,
    /// The frame it has been in this state from.
    pub since: Frame,
    /// Every state kept from this frame on has all of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole_from: Option<Frame>,
    /// Nobody online had the real one, so it was started from something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<StartedFrom>,
    /// Something in it is worked out without everything that could have mattered, from this frame on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_since: Option<Frame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_frame: Option<Frame>,
    /// Who is present in it by their signed word, and since when.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub present: Vec<PresentIn>,
    /// Those because of whom it doesn't settle further just now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits_for: Vec<MemberId>,
    /// Its hash at the last signed frames, newest first, as it is now: after a return, the new one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hashes: Vec<CellHash>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CellIs {
    /// In the player's range and on its way.
    Arriving,
    /// In the player's range and complete.
    Here,
    /// Held only because it borders on what is in range.
    Strip,
    /// Kept for others, and not computed.
    Stored,
}

/// What a place was started from whose real state nobody online had.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartedFrom {
    pub at: Frame,
    /// How old the copy is that it was started from: the step it was made at, counted from the domain's beginning over all
    /// sessions. A frame counts from the session's. Without a copy it started empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_step: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PresentIn {
    pub member: MemberId,
    pub since: Frame,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CellHash {
    pub frame: Frame,
    pub hash: String,
}

/// How much of the world this machine holds, and how much of that lies outside its player's range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Holds {
    pub cells: u64,
    pub things: u64,
    /// Heaps, stacks and single things that move, each one group. Left out while nothing counts them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving_groups: Option<u64>,
    pub cells_outside: u64,
    pub things_outside: u64,
}

/// The world's hash at one frame. Two machines have the same world there if both values are the same. Where `entries`
/// differs, they don't have the same actions yet, and `world` says nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SignedAt {
    pub frame: Frame,
    pub entries: String,
    pub world: String,
}

/// The bytes between this machine and one member since the game started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemberTraffic {
    pub member: MemberId,
    pub sent: WayTraffic,
    pub received: WayTraffic,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WayTraffic {
    /// Every byte on the line, repeats, encryption and acknowledgements among them, and voice.
    pub line: u64,
    /// The messages alone, each counted once.
    pub messages: KindBytes,
}

/// Bytes of messages by what they are for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindBytes {
    /// How far everybody is, signatures, questions for what is missing.
    pub statements: u64,
    /// Edits, roles, joins and leaves.
    pub actions: u64,
    /// Players' inputs: hands, grabs, pushes.
    pub hands: u64,
    /// The world itself, to join, catch up or repair, or because it came into range.
    pub world: u64,
    /// The world only so that the other machine stores it (regions).
    pub stored: u64,
    /// Files by their hash: meshes, pictures, sounds.
    pub files: u64,
    /// What is only shown, such as a menu's place.
    pub shown: u64,
}

impl std::ops::AddAssign for KindBytes {
    fn add_assign(&mut self, o: KindBytes) {
        self.statements += o.statements;
        self.actions += o.actions;
        self.hands += o.hands;
        self.world += o.world;
        self.stored += o.stored;
        self.files += o.files;
        self.shown += o.shown;
    }
}

/// A script this machine doesn't run (api.md 5.1; S6 v1.9, coordinator): its module isn't held here,
/// or it won't bind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptNotRunning {
    /// `"a:<64 hex>"`.
    pub script: String,
    /// The object it won't bind to, for a bind that fails on one object; none when the script can't run at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectId>,
    /// The frame it stopped running from, or never ran from, on this machine.
    pub since_frame: Frame,
    /// Why, in a sentence: "its module isn't held on this machine", "it won't bind: …".
    pub why: String,
}

// ---- schema (spec 5.6) ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SchemaQuery {
    /// One component type by name.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    /// One template by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Returns `unchanged` when the registry still has this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Brief {
    pub name: String,
    pub summary: String,
    /// For a script's component type, its script (`"a:<64 hex>"`); none for the engine's. `Name@a:<hex>` (4+ digits)
    /// or `Name@engine` names a type anywhere. S6 v1.8 (api.md 4.3, 5.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Schema {
    Unchanged {
        version: String,
    },
    List {
        version: String,
        types: Vec<Brief>,
        templates: Vec<Brief>,
    },
    /// A JSON Schema per field, with `x-unit`, `x-sync`, `x-protected` and `x-read-only` annotations.
    Type {
        version: String,
        name: String,
        summary: String,
        fields: BTreeMap<String, Json>,
        /// How to write what the field takes; only for the type `Material.shader` (S6 v1.27).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guide: Option<String>,
    },
    Template {
        version: String,
        name: String,
        summary: String,
        holds: Json,
    },
}

// ---- selectors and queries (spec 5.2) ------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Near {
    pub of: ObjRef,
    pub within_m: f64,
}

/// A selector. Its JSON is one key: `{"has": "Ball"}`, `{"all": [ ... ]}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Selector {
    Id(ObjRef),
    Ids(Vec<ObjRef>),
    /// `*` matches one level, `**` any depth, including none.
    Path(String),
    /// Exact.
    Name(String),
    /// Case-insensitive substring.
    NameLike(String),
    Has(String),
    Near(Near),
    /// Direct children, in their order.
    ChildOf(ObjRef),
    /// Everything inside it, at any depth, but not the object itself.
    Under(ObjRef),
    /// Objects that match every one of these.
    All(Vec<Selector>),
}

fn is_false(b: &bool) -> bool {
    !*b
}
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Unknown fields are refused, not ignored, as in ops (api.md 4.2): `{"select": …}` for `where` would otherwise read
/// the root's children without a word.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Query {
    #[serde(default)]
    pub at: At,
    /// Omitted: the root's children.
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub select: Option<Selector>,
    // S6 v1.26 (api.md 5.2; the user, 2026-12-24): what is named by its id or a plain path is always there.
    /// Also what is switched off, objects and components; else `where` and lists leave it out.
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_disabled: bool,
    /// Component names or `Component.field`; `"*"` for everything. Omitted: id, name, parent, version and the
    /// component types only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    /// The frame positions are given in: `"parent"` (default), an object, `"me"`, or `"world_origin"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<ObjRef>,
    /// Levels of children to inline.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub children: u32,
    /// Default 50, at most 256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub count_only: bool,
    // S6 v1.11 (api.md 5.2): instead of objects, `summary`: the count, how many carry each type, the bounds of their
    // positions, and a page of ids and names (`limit` up to 1000).
    /// Counts, types, bounds, ids and names instead of objects.
    #[serde(default, skip_serializing_if = "is_false")]
    pub summary: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectView {
    pub id: ObjectId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ObjectId>,
    pub version: Version,
    /// Who created or imported it (write-once; world-model.md 7.8).
    pub creator: MemberId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<MemberId>,
    /// The owner of a `Protection` on it or an ancestor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_by: Option<MemberId>,
    /// Switched off, itself or by something above it (S6 v1.26). Left out when on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub off: bool,
    /// The component types, when no fields were asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// The object's components that are switched off by themselves, though the other lists leave them out (S6 v1.26).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off_components: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub components: BTreeMap<String, BTreeMap<String, Json>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<ObjectView>,
    /// The scripts attached to it that don't run on this machine, with why (session_info's `scripts_not_running`
    /// for this object): so a reader of the object sees it where it looks (M1 redo F5, @fable-reviewer). Empty, and left out, while every attached script runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts_not_running: Vec<ScriptNotRunning>,
    /// The fields among `components` that a script's pure link drives (logic.md 3.7): an edit of one is refused. Empty,
    /// and left out, when none is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub driven: Vec<DrivenField>,
    /// Why this machine shows its `Material`'s plain values instead of the player's shader it names (S6 v1.27). Left out
    /// while the shader is drawn, and for a material without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader_not_drawn: Option<String>,
    // For tests of regions (S6 v1.29): the cell its thing lies in, named as `CellPart::cell` is. Only when `fields` names
    // "cell", which "*" doesn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub cell: Option<String>,
}

/// A field a script's pure link keeps equal to its function of other fields.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DrivenField {
    /// The component: a bare name for the engine's, `Name@a:<hex>` for the script's own.
    pub component: String,
    pub field: String,
    /// The script, `a:<hex>`, and the link's name in it.
    pub script: String,
    pub link: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QueryResult {
    pub frame: Frame,
    pub settled_frame: Frame,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    pub objects: Vec<ObjectView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<Cursor>,
    // S6 v1.11 (api.md 5.2): set when a page stopped early at the size cap, saying how to narrow the query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<QuerySummary>,
    /// (S6 v1.25.) What the query named that isn't here. Left out when empty, as in a world that is whole.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_here: Vec<NotHere>,
    /// (S6 v1.25.) Set when something else that isn't here could match too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<Partial>,
}

/// Why something isn't in an answer (S6 v1.25; api.md 5.2, "A part of the world").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Away {
    /// In the player's range and on its way.
    Arriving,
    /// Outside the range, or not known here at all.
    Elsewhere,
    /// Deleted.
    Gone,
}

/// (S6 v1.25.) Something a call named by its id or path that isn't here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NotHere {
    /// As the caller gave it.
    pub id: ObjRef,
    pub why: Away,
    /// One engine-written sentence.
    pub message: String,
    /// What helps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<LastSeen>,
}

/// When this machine last had an object, and how far from the player it was then.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LastSeen {
    pub frame: Frame,
    pub away_m: f64,
}

/// (S6 v1.25.) Something that isn't here could belong to this answer too, so a count means "at least".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Partial {
    pub why: Away,
    /// One engine-written sentence.
    pub message: String,
    /// How far from the player everything is here, whatever its size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete_to_m: Option<f64>,
}

/// (S6 v1.28; api.md 5.3.2a.) How a change stands whose place this machine doesn't have any more.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LeftPlace {
    /// One engine-written sentence.
    pub message: String,
    /// Whose word the status is; left out until somebody who is there has told, or if nobody can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_by: Option<MemberBrief>,
}

/// (S6 v1.25.) How far this machine sees, where it has a part of the world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Surroundings {
    /// Whether something in the player's range is still on its way.
    pub loading: bool,
    /// By size, since large things are here from farther away.
    pub complete: Vec<Within>,
    /// Nobody online has the latest state of a place in range: what is done there will be joined with it later.
    #[serde(default, skip_serializing_if = "is_false")]
    pub latest_missing: bool,
}

/// Every thing about `things_of_m` metres large is here within `complete_to_m` metres of the player.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Within {
    pub things_of_m: f64,
    pub complete_to_m: f64,
}

// S6 v1.11 (api.md 5.2): a summary query's answer. `count`: every match; `types`: how many matches carry each type;
// `bounds`: the box around their positions, in the query's `frame` (default the world origin); `objects`: this page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct QuerySummary {
    pub count: u64,
    pub types: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Bounds>,
    pub objects: Vec<ObjectBrief>,
}

// S6 v1.11: an axis-aligned box in `relative_to`'s frame, metres.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Bounds {
    pub relative_to: ObjRef,
    pub min: [f64; 3],
    pub max: [f64; 3],
}

// ---- transactions (spec 5.3) ---------------------------------------------------------------------------------------

/// One object by `id`, or many by `where` with a required `max` (selector ops are plain writes).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Target {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ObjRef>,
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub select: Option<Selector>,
    // For `where` (S6 v1.26), as a query's.
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    /// Default: this connection's last read of the object, else its version at the base. `"any"`: a plain write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_version: Option<Version>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    #[default]
    WorldPose,
    LocalPose,
}

/// A create's components: each one's fields, or `null` for none. Only `Body` takes `null`, which turns physics off
/// (S6 v1.14; api.md 5.3).
pub type ComponentValues = BTreeMap<String, Option<BTreeMap<String, Json>>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Create {
        #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
        as_ref: Option<String>,
        parent: ObjRef,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        template: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        components: ComponentValues,
    },
    Set {
        #[serde(flatten)]
        target: Target,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
        /// `null` resets to the default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Json>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fields: Option<BTreeMap<String, Json>>,
    },
    Add {
        #[serde(flatten)]
        target: Target,
        component: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<String, Json>,
        // S6 v1.10 (api.md 5.3): without it, `add` on a component the object has is refused as `invalid`.
        /// Replace a component the object has; unset fields become zero.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace: bool,
    },
    Remove {
        #[serde(flatten)]
        target: Target,
        component: String,
    },
    Reparent {
        #[serde(flatten)]
        target: Target,
        parent: ObjRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<u32>,
        #[serde(default)]
        keep: Keep,
    },
    Duplicate {
        #[serde(flatten)]
        target: Target,
        #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
        as_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<ObjRef>,
        // S6 v1.11 (api.md 5.3): `count` copies of each source (default 1), copy k at the source's place plus k
        // times `step` (metres, in the source's parent's frame). `where` names many sources.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u32>,
        /// Metres between copies, in the parent's frame.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<[f64; 3]>,
    },
    Delete {
        #[serde(flatten)]
        target: Target,
    },
    // S6 v1.13 (api.md 5.3.1a; My Domain's take-out): new objects under `parent` from `content`, pe-world's content in
    // its `pe2c:` text form, exactly one top-level object with its subtree. Exactly one of `parent` and `root: true`
    // (a new root, named on purpose). `components` are field writes on its top object, as on a template's copy. Left
    // out of the tool schema: content's text is opaque bytes no tool hands an agent (pe-app's take-out sends it), and
    // the tool list's byte budget (api.md 6.2) has no room for it. It is still accepted.
    #[schemars(skip)]
    Insert {
        #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
        as_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<ObjRef>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        root: bool,
        content: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        components: ComponentValues,
    },
    // The logic edit of U1 (api.md 7).
    // `id`: `"a:<64 hex>"`, or a `$name` for a new script; `if_version`: its current version (default) or one
    // named. `source`: the text of `lib.rs` in M1 (a blob tree `"b:…"` later). `attach`: objects to tag with its
    // active version (api.md 7). Plain comments: the tool list's byte budget.
    Code {
        id: ScriptRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_version: Option<Version>,
        source: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attach: Vec<ObjRef>,
        // S6 v1.20: the author knows this turns a shared script local (logic.md 7.1 point 5). Left out of the tool
        // schema for its byte budget (api.md 6.2): the refusal that asks for it names it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[schemars(skip)]
        confirm_local: bool,
    },
    // S6 v1.27 (api.md 7): commit a player's shader. `name` names its inputs' component; a later version may leave it out.
    Shader {
        id: ScriptRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_version: Option<Version>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// WGSL.
        source: String,
    },
    // S6 v1.7 (api.md 7): bind an active script (`"a:<64 hex>"`) to objects by its tag; `mode` is required, M1
    // accepts only `linked`. Plain comments: the tool list's byte budget.
    Attach {
        script: ScriptRef,
        to: Vec<ObjRef>,
        mode: AttachMode,
    },
    // S6 v1.7: unbind it; the script's other rows stay on the objects.
    Detach {
        script: ScriptRef,
        from: Vec<ObjRef>,
    },
    // S6 v1.21 (api.md 7, world-model.md 7.9a): take a script and all its data out of the domain, alone in its change. A
    // dry run may leave out `if_version`, and answers with the version to name.
    RemoveScript {
        script: ScriptRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_version: Option<Version>,
    },
}

// S6 v1.7 (api.md 7): `linked` follows the script's later commits; `local` (copy-on-write) comes later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttachMode {
    Linked,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Transaction {
    /// Free text for history, shown to players.
    pub label: String,
    /// The snapshot selectors, paths and frames resolve against; the fallback for versions.
    #[serde(default)]
    pub base: At,
    pub ops: Vec<Op>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Live,
    DryRun,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Wait {
    None,
    /// Until this machine has applied or refused it.
    #[default]
    Local,
    /// Until it is settled, refused or dropped.
    Settled,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApplyOpts {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub wait: Wait,
    /// Default 2,000, at most 10,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    /// For `revert`: revert even if the objects changed since (a plain write).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_version: Option<Version>,
}

/// The replica's standing with the quorum, from S5's `Health` (api.md 5.1; S6 v1.5): `"agreed"`, or
/// `{"repairing": {"since": frame}}` while a repair is under way, or while a root split is open: S3 reported
/// `RootSplit` and no cut at or past it is settled yet (divergence.md 7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionHealth {
    #[default]
    Agreed,
    Repairing {
        since: Frame,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Accepted,
    Settled,
    Refused,
    Dropped,
    /// In the settled order, but this machine cannot know how it came out: a repair replaced the state it was stepped
    /// on, at the cut whose frame `repaired_at` gives (api.md 5.4; S6 v1.5). Re-read the state.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    StaleVersion,
    NotFound,
    Ambiguous,
    Invalid,
    InChange,
    TooMany,
    NotPermitted,
    Protected,
    Held,
    TooLarge,
    RateLimited,
    NotReady,
    Compile,
    Dropped,
    /// This machine doesn't have what the change names (S6 v1.25; api.md 5.3.3). Nothing was sent.
    NotHere,
    /// It was in the player's range when the change was made, and no longer at the change's frame (S6 v1.25).
    OutOfRange,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Winner {
    pub change: TxId,
    pub frame: Frame,
    pub by: MemberBrief,
    pub producer: Producer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Json>,
}

/// One envelope for every refusal (spec 5.3.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Refusal {
    pub code: RefusalCode,
    /// One engine-written sentence, safe to show a player; peer text in it is quoted.
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectBrief>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<Version>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<Version>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<Winner>,
    /// What an agent should do next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// The rest, by code: `matches`, `rule`, `given`, `count`, `max`, `permission`, `owner`, `retry_after_ms`, ….
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IdVersion {
    pub id: ObjectId,
    pub version: Version,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldDiff {
    /// An id, or a `$ref` in a dry run.
    pub id: ObjRef,
    pub field: String,
    pub before: Json,
    pub after: Json,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Diff {
    pub created: Vec<ObjRef>,
    pub deleted: Vec<ObjectBrief>,
    pub set: Vec<FieldDiff>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Outcome {
    /// First, so a transcript never mistakes a dry run for a change.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dry_run: bool,
    pub status: Status,
    /// For `unknown`: the frame of the cut whose repair replaced the state (S6 v1.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repaired_at: Option<Frame>,
    /// For `refused`: whether the refusal is settled.
    #[serde(rename = "settled", default, skip_serializing_if = "is_false")]
    pub is_settled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<TxId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
    pub settled_frame: Frame,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub created: BTreeMap<String, IdVersion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<IdVersion>,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    /// (S6 v1.25.) Set when the change took only what is here of what it names, and there may be more elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<Partial>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<Diff>,
    // S6 v1.17 (api.md 7, logic.md 3.5): a `code` change's `order` lines: a write another script's can hide, and
    // the change's effect on the world's order. Never a refusal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
    // S6 v1.23 (api.md 5.3.2): in sentences, what the change does that its author probably didn't mean. Never a refusal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    // S6 v1.6 (pe-seams v1.9), api.md 9.4. Kept short: these docs land in the MCP tool list.
    /// Re-sent as this entry, after arriving too late.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resent_as: Option<TxId>,
    // S6 v1.6: opaque, `"h:"` and 16 hex digits, valid only in this session on this machine, for the change's
    // principal; act on it with [`WorldApi::held`].
    // On a dropped change: its held batch, for world_held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    // S6 v1.7 (api.md 7): for a `code` change, its version's activation or void, once a settled frame passed it; a
    // code change reports twice, settled and then this (5.3.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<ActivationNote>,
    // S6 v1.7 (api.md 7): the scripts this change commits, by `$name` for a new one or by id: the asset id and the
    // version a next commit names as its precondition. Objects stay in `created`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scripts: BTreeMap<String, ScriptVersion>,
    // S6 v1.21 (api.md 7): what a `remove_script` does or would do. Left out of the tool schema for its byte budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub removal: Option<Box<ScriptRemoval>>,
    // S6 v1.15 (api.md 5.4): this status replaces one already reported settled; a late change, applied where its stamp
    // falls, changed what happened.
    /// Replaces a settled status reported earlier (a late change re-run in below the settled frame).
    #[serde(default, skip_serializing_if = "is_false")]
    pub corrected: bool,
    /// (S6 v1.28.) Set once the player has left the place this change was made in before it settled there: this machine
    /// can't see any more how it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<LeftPlace>,
}

// S6 v1.21 (api.md 7): a script's removal, read before the change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptRemoval {
    /// The version to name in `if_version`.
    pub version: Version,
    /// The objects that lose data of the script and stay; those that lose only its tag; those that go, since they have
    /// nothing else.
    pub loses_data: ObjectList,
    pub loses_mark: ObjectList,
    pub deleted: ObjectList,
    /// Those someone else protects: only an admin may remove the script then.
    pub protected: ObjectList,
    /// The scripts that name this one, and how many this machine doesn't run and so can't tell.
    pub used_by: Vec<ScriptUse>,
    pub unknown: u32,
}

/// How many objects, and the first [`ObjectList::MOST`] of them. One that is deleted already has no name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectList {
    pub count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<ObjectBrief>,
}

impl ObjectList {
    pub const MOST: usize = 64;
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptUse {
    pub script: String,
    pub name: String,
    /// It reads or writes the script's components, so it stops too. Otherwise it only calls its methods, and goes on
    /// without them.
    pub stops: bool,
}

// S6 v1.7 (api.md 7): a committed script: `id` is `"a:<64 hex>"`; `version` names this commit, and becomes the
// script's current version once it activates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScriptVersion {
    pub id: String,
    pub version: Version,
}

// S6 v1.7 (api.md 7): what became of a code change's version, from S5's `FrameView.activations` at settled frames
// only, so every machine says the same. Plain comments: the MCP tool list's byte budget is tight.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ActivationNote {
    // Runs from `frame + 1` (a local script's: `frame`, its commit's own); `rekeyed`: the objects whose rows moved to
    // the new version's ids, the first 64, and how many more.
    Activated {
        frame: Frame,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rekeyed: Vec<ObjectId>,
        #[serde(default, skip_serializing_if = "is_zero")]
        more: u32,
    },
    // Voided: the old version stays. `failed`: each member who couldn't build it, with the reason's name, never
    // compiler output (Q1 (c)); `blocked`: for `rekey_blocked`, the objects in the way (first 16) and how many more.
    Voided {
        frame: Frame,
        why: VoidWhy,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        failed: Vec<BuildFailedBy>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocked: Vec<ObjectId>,
        #[serde(default, skip_serializing_if = "is_zero")]
        more: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VoidWhy {
    Unattested,
    RekeyBlocked,
    RekeyTooLarge,
    AuthorRevoked,
    QuorumUnreachable,
    ScriptRemoved,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BuildFailedBy {
    pub member: MemberBrief,
    pub reason: String,
}

// What to do with the caller's changes in a held batch (api.md 9.4; S6 v1.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldAction {
    // Through the edit queue under the same rules as any change (preconditions, one edit a frame, seq order), with a
    // fresh one-minute bound. (Plain comments: the doc lands in the MCP tool list, which has a size budget.)
    // Apply submits them again, in order, with their usual checks; Discard lets them go.
    Apply,
    Discard,
}

// A held batch with changes of the caller's, as `session` lists it (api.md 9.4; S6 v1.6). `handle` is opaque,
// `"h:"` and 16 hex digits, valid only in this session on this machine; `count` and `labels` are the caller's
// changes in it, in order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HeldBatch {
    pub handle: String,
    pub count: u32,
    pub labels: Vec<String>,
}

// ---- watch (spec 5.4) ----------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Motion {
    /// Default 250.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_ms: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Filter {
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub select: Option<Selector>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_disabled: bool,
    /// Edits by anyone (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<bool>,
    /// Fields whose new values are included with `set` items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// Status changes of these transactions as well as the caller's own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub of: Vec<TxId>,
    /// Joins, leaves, catch-up, settling, schema changes (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<bool>,
    /// Sampled poses; needs a `where` of at most 16 ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion: Option<Motion>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub settled_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SetItem {
    pub id: ObjectId,
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChangeItem {
    pub change: TxId,
    pub by: MemberBrief,
    pub producer: Producer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub frame: Frame,
    #[serde(rename = "settled")]
    pub is_settled: bool,
    /// A re-step undid this change; the items delivered earlier stand as they were.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retracted: bool,
    /// Replaces what a settled item reported (S6 v1.15): a late change re-run in below the settled frame.
    #[serde(default, skip_serializing_if = "is_false")]
    pub corrected: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created: Vec<IdVersion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<ObjectId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reparented: Vec<IdVersion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<SetItem>,
    /// How many there are in all, only where `set` was cut at its limit (a script's removal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_total: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SessionEvent {
    Joined {
        member: MemberBrief,
    },
    Left {
        member: MemberBrief,
    },
    CatchingUp,
    CaughtUp,
    Settled {
        frame: Frame,
    },
    SchemaChanged {
        version: String,
    },
    /// The replica's standing with the quorum changed (S6 v1.5).
    HealthChanged {
        health: SessionHealth,
    },
    /// The size limit on held batches let the oldest go; their `dropped` stands (api.md 9.4; S6 v1.6). To each
    /// principal with changes in it, `count` being theirs, as in [`HeldBatch`].
    HeldDiscarded {
        handle: String,
        count: u32,
    },
    /// (The outcomes floor) A repair re-stepped frames `[from, to)`, below the window whose verdicts the replica
    /// still compares, so the verdicts there may have changed and aren't itemised: every change this machine still
    /// tracks with a step there resolves as `unknown` with `repaired_at`. Re-read the state by query (api.md 5.4,
    /// 9.1).
    CorrectionsUnlisted {
        from: Frame,
        to: Frame,
        repaired_at: Frame,
    },
    /// `SessionInfo::scripts_not_running` changed: `count` scripts are on it now (S6 v1.22). It says which, and why.
    ScriptsNotRunning {
        count: u32,
    },
    /// Things in the player's range are on their way, or all of them are here now (S6 v1.25; api.md 5.2.1).
    Surroundings {
        loading: bool,
    },
    /// Nobody online has the latest state of a place in the player's range, so what is done there will be joined with it
    /// later; or, with `here`, the latest has come (S6 v1.25). It is at least `away_m` metres away from the player, 0 where
    /// they are.
    LatestMissing {
        here: bool,
        away_m: f64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MotionSample {
    pub id: ObjectId,
    pub frame: Frame,
    pub position: Json,
    pub rotation_deg: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Changes {
    pub cursor: Cursor,
    pub changes: Vec<ChangeItem>,
    /// Status changes of the caller's own transactions (and of `Filter::of`).
    pub mine: Vec<Outcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session: Vec<SessionEvent>,
    /// Of the ids `where` names, at most 16: those that came into the player's range, and those that left it (S6 v1.25). Not
    /// changes: what `went` isn't deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub came: Vec<ObjectId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub went: Vec<ObjectId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub motion: Vec<MotionSample>,
    /// More items wait past `limit`.
    pub more: bool,
}

// ---- history (spec 5.5) --------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryQuery {
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub select: Option<Selector>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<MemberId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<ProducerKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_frame: Option<Frame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_frame: Option<Frame>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mine: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryEntry {
    pub change: TxId,
    pub by: MemberBrief,
    pub producer: Producer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub frame: Frame,
    #[serde(rename = "settled")]
    pub is_settled: bool,
    pub status: Status,
    /// For `unknown`: the frame of the cut whose repair replaced the state (S6 v1.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repaired_at: Option<Frame>,
    /// Engine-written, capped: "Created Red cube under Table".
    pub summary: String,
    // S6 v1.7 (api.md 7): for a code change, its version's activation or void, once told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<ActivationNote>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct History {
    pub entries: Vec<HistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<Cursor>,
    /// Set in a part of the world: this lists what happened here while it was here (S6 v1.25).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<Partial>,
}

// ---- capture (spec 8) ----------------------------------------------------------------------------------------------

/// The camera. Its JSON is told apart by its first key: `player`, `orbit` or `at`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum From {
    Player {
        /// `"me"` or a member.
        player: String,
    },
    Orbit {
        orbit: ObjRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        yaw_deg: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pitch_deg: Option<f64>,
        /// Omitted: the object's bounds frame it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        distance_m: Option<f64>,
    },
    Placed {
        at: Json,
        look_at: Json,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fov_deg: Option<f64>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureRequest {
    /// Default: `{"player": "me"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<From>,
    /// Default `[768, 432]`, at most `[1920, 1080]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlight: Vec<ObjRef>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub label: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub visible_list: bool,
    #[serde(default)]
    pub at: At,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CameraUsed {
    pub at: Json,
    pub look_at: Json,
    pub fov_deg: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Visible {
    pub id: ObjectId,
    pub name: String,
    /// Pixels: x, y, width, height.
    pub rect: [u32; 4],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Capture {
    /// The image; pe-mcp sends it as an MCP image content block, not inside the JSON.
    #[serde(skip)]
    pub png: Vec<u8>,
    pub frame: Frame,
    pub camera: CameraUsed,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible: Option<Vec<Visible>>,
    /// True when `visible` came from projected bounds without occlusion.
    #[serde(default, skip_serializing_if = "is_false")]
    pub visible_approx: bool,
}

// ---- code (spec 7) -------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CodeCheck {
    /// Rust source of one script.
    pub source: String,
    /// The a: id it replaces.
    // S6 v1.17: so its `order` lines treat it as a new version, not a new script (api.md 7). Kept short: the doc lands
    // in the MCP tool list, which is at its budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Note,
}

/// rustc's own diagnostics, or pe-logic's refusals (logic.md 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    Rustc,
    Import,
    Feature,
    Manifest,
    ReservedName,
    /// The build passed but went past one of the author's margins, 15 s or 512 MiB (api.md 7.1; S6 v1.7).
    Margin,
    /// S6 v1.17 (api.md 7, logic.md 3.5): the world's order within a frame. A write another script's can hide, or a
    /// change the commit makes to the order. Never a refusal.
    Order,
    /// S6 v1.20 (api.md 7, logic.md 7.5): the script is local, each player's own machine running it. A note.
    Local,
    /// S6 v1.27 (api.md 7): what is wrong in a shader's text.
    Shader,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub severity: Severity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Diagnostics {
    pub ok: bool,
    pub diagnostics: Vec<Diagnostic>,
    /// On success: the module hash, the declared systems and component types, and the build time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub systems: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_ms: Option<u32>,
}

// ---- errors of the call itself (spec 6.3) --------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArgument,
    Forbidden,
    CursorExpired,
    SnapshotGone,
    CaptureUnavailable,
    RateLimited,
    Timeout,
    SessionEnded,
    /// A service this call needs isn't on this machine, or can't serve now (api.md 7.1: no build service; S6 v1.7).
    Unavailable,
    Internal,
}

/// A failure of the call itself. A refused transaction is an `Outcome`, not an `ApiError`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Json>,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        ApiError { code, message: message.into(), field: None, details: None }
    }
    pub fn arg(field: &str, message: impl Into<String>) -> Self {
        ApiError { code: ErrorCode::InvalidArgument, message: message.into(), field: Some(field.into()), details: None }
    }
}

// ---- the trait (spec 5) --------------------------------------------------------------------------------------------

/// The one API over the live world. Callable from many threads at once. Only `apply` with a wait, `watch` with a
/// wait and `capture` block, each until the caller's deadline; none ever blocks the simulation thread.
pub trait WorldApi: Send + Sync {
    fn session(&self, c: &Caller) -> SessionInfo;
    /// `session`'s `parts`; `None` where nothing counts them.
    fn parts(&self, _c: &Caller) -> Option<Parts> {
        None
    }
    fn schema(&self, c: &Caller, q: &SchemaQuery) -> Result<Schema, ApiError>;
    fn query(&self, c: &Caller, q: &Query) -> Result<QueryResult, ApiError>;
    fn apply(&self, c: &Caller, tx: Transaction, opts: &ApplyOpts) -> Result<Outcome, ApiError>;
    fn watch(&self, c: &Caller, f: &Filter, cursor: Option<&Cursor>, wait: Duration) -> Result<Changes, ApiError>;
    fn history(&self, c: &Caller, q: &HistoryQuery) -> Result<History, ApiError>;
    fn revert(&self, c: &Caller, change: TxId, opts: &ApplyOpts) -> Result<Outcome, ApiError>;
    fn capture(&self, c: &Caller, r: &CaptureRequest, deadline: Instant) -> Result<Capture, ApiError>;
    fn code_check(&self, c: &Caller, r: &CodeCheck) -> Result<Diagnostics, ApiError>;
    /// Applies or discards the caller's own changes in held batch `handle`, in their order (api.md 9.4; S6 v1.6).
    /// `Apply` answers each change's outcome as `apply` with `wait: "local"` would, under its original id with
    /// `resent_as`; `Discard` answers none. An unknown handle, one already applied, discarded or let go, or one
    /// holding none of the caller's changes is `invalid_argument` on `handle`. The default answers that, for
    /// implementations without held batches.
    fn held(&self, c: &Caller, handle: &str, action: HeldAction) -> Result<Vec<Outcome>, ApiError> {
        let _ = (c, action);
        Err(ApiError::arg("handle", format!("No held batch {handle} with changes of yours.")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ids_round_trip_and_reject_bad_hex() {
        let id = ObjectId([0xab; 16]);
        let s = serde_json::to_string(&id).unwrap();
        assert_eq!(s, format!("\"o:{}\"", "ab".repeat(16)));
        assert_eq!(serde_json::from_str::<ObjectId>(&s).unwrap(), id);
        assert!(ObjectId::parse("o:zz").is_none());
        assert!(ObjectId::parse(&format!("e:{}", "ab".repeat(16))).is_none());
        // One spelling per id: no sign, no uppercase.
        assert!(ObjectId::parse(&format!("o:+f{}", "ab".repeat(15))).is_none());
        assert!(ObjectId::parse(&format!("o:{}", "AB".repeat(16))).is_none());
        assert!(ObjectId::parse("o:é").is_none());
    }

    #[test]
    fn the_spec_example_transaction_parses() {
        // docs/spec/api.md 5.3.
        let tx: Transaction = serde_json::from_value(json!({
            "label": "Put a red cube on the table",
            "ops": [
                {"op": "create", "as": "$cube", "parent": "/Table", "name": "Red cube", "template": "box",
                 "components": {"Transform": {"position": {"relative_to": "parent", "offset": [0, 0.8, 0]}},
                                "Appearance": {"color": "#d22b2b"}}},
                {"op": "set", "where": {"has": "Ball"}, "max": 1000, "field": "Appearance.color", "value": "#2b5bd2"},
                {"op": "duplicate", "id": "$cube", "as": "$copy", "parent": "/Table"},
                {"op": "set", "id": "$copy", "field": "Transform.position",
                 "value": {"relative_to": "$cube", "offset": [0.3, 0, 0]}},
                {"op": "delete", "id": "o:00000000000000000000000000000001", "if_version": "v:0123456789abcdef"}
            ]
        }))
        .unwrap();
        assert_eq!(tx.base, At::Named(AtName::Latest));
        assert_eq!(tx.ops.len(), 5);
        match &tx.ops[1] {
            Op::Set { target, .. } => {
                assert_eq!(target.select, Some(Selector::Has("Ball".into())));
                assert_eq!(target.max, Some(1000));
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn selectors_and_at_have_the_spec_json() {
        let q: Query = serde_json::from_value(json!({
            "at": 1234,
            "where": {"all": [{"name_like": "lamp"}, {"near": {"of": "me", "within_m": 2.0}}]},
            "fields": ["Transform"]
        }))
        .unwrap();
        assert_eq!(q.at, At::Frame(1234));
        assert!(matches!(q.select, Some(Selector::All(ref v)) if v.len() == 2));
        assert_eq!(serde_json::to_value(At::Named(AtName::Settled)).unwrap(), json!("settled"));
    }

    #[test]
    fn capture_cameras_are_told_apart() {
        let r: CaptureRequest = serde_json::from_value(json!({"from": {"orbit": "$cube", "yaw_deg": 30}})).unwrap();
        assert!(matches!(r.from, Some(From::Orbit { .. })));
        let r: CaptureRequest = serde_json::from_value(json!({"from": {"player": "me"}})).unwrap();
        assert!(matches!(r.from, Some(From::Player { .. })));
    }

    /// The health and the unknown status read as api.md 5.1 and 5.4 write them (S6 v1.5).
    #[test]
    fn health_and_unknown_serialize_as_the_spec_writes_them() {
        assert_eq!(serde_json::to_value(SessionHealth::Agreed).unwrap(), json!("agreed"));
        let repairing = SessionHealth::Repairing { since: 120 };
        assert_eq!(serde_json::to_value(repairing).unwrap(), json!({"repairing": {"since": 120}}));
        let e = SessionEvent::HealthChanged { health: repairing };
        let want = json!({"event": "health_changed", "health": {"repairing": {"since": 120}}});
        assert_eq!(serde_json::to_value(&e).unwrap(), want);
        assert_eq!(serde_json::from_value::<SessionEvent>(want).unwrap(), e);
        let e = SessionEvent::ScriptsNotRunning { count: 2 };
        assert_eq!(serde_json::to_value(e).unwrap(), json!({"event": "scripts_not_running", "count": 2}));
        assert_eq!(serde_json::to_value(Status::Unknown).unwrap(), json!("unknown"));
    }

    #[test]
    fn a_refused_outcome_serializes_flat_enough_to_read() {
        let o = Outcome {
            diagnostics: Vec::new(),
            notes: Vec::new(),
            dry_run: false,
            status: Status::Refused,
            repaired_at: None,
            is_settled: false,
            change: None,
            frame: Some(18350),
            settled_frame: 18340,
            created: BTreeMap::new(),
            changed: vec![],
            count: 0,
            refusal: Some(Refusal {
                code: RefusalCode::StaleVersion,
                message: "Bob moved \"Lamp (left)\" after you read it.".into(),
                op: Some(4),
                object: None,
                field: Some("Transform.position".into()),
                read: Some(Version("v:0123456789abcdef".into())),
                now: Some(Version("v:fedcba9876543210".into())),
                winner: None,
                next: None,
                details: None,
            }),
            diff: None,
            resent_as: None,
            held: None,
            activation: None,
            scripts: Default::default(),
            partial: None,
            removal: None,
            corrected: false,
            left: None,
        };
        let v = serde_json::to_value(&o).unwrap();
        assert_eq!(v["status"], "refused");
        assert_eq!(v["refusal"]["code"], "stale_version");
        assert!(v.get("dry_run").is_none());
        // S6 v1.6's fields are left out when empty, so an older reader sees the same outcome.
        assert!(v.get("resent_as").is_none() && v.get("held").is_none());
    }

    #[test]
    fn schemas_generate_for_every_tool_input() {
        // pe-mcp advertises these; generating them must not fail.
        for s in [
            schemars::schema_for!(Query),
            schemars::schema_for!(Transaction),
            schemars::schema_for!(ApplyOpts),
            schemars::schema_for!(Filter),
            schemars::schema_for!(HistoryQuery),
            schemars::schema_for!(CaptureRequest),
            schemars::schema_for!(SchemaQuery),
            schemars::schema_for!(CodeCheck),
        ] {
            assert!(serde_json::to_string(&s).unwrap().len() > 2);
        }
    }
    #[test]
    fn id_schemas_ask_for_two_hex_digits_per_byte() {
        let schema = schemars::schema_for!(ObjectId);
        let v = serde_json::to_value(&schema).unwrap();
        assert_eq!(v["pattern"], json!("^o:[0-9a-f]{32}$"));
        let schema = schemars::schema_for!(EntryId);
        let v = serde_json::to_value(&schema).unwrap();
        assert_eq!(v["pattern"], json!("^e:[0-9a-f]{64}$"));
    }

    #[test]
    fn s1_ids_convert_both_ways_and_keep_their_order() {
        let a = crate::ObjectId::from_u128(1);
        let b = crate::ObjectId::from_u128(1 << 100);
        // `From` is this module's history enum here, so the conversions are spelled with `into`.
        let (ta, tb): (ObjectId, ObjectId) = (a.into(), b.into());
        assert_eq!(ta.to_string(), format!("o:{}01", "0".repeat(30)));
        assert!(ta.to_string() < tb.to_string());
        let back: crate::ObjectId = tb.into();
        assert_eq!(back, b);
        let k = crate::MemberKey([7; 32]);
        let m: MemberId = k.into();
        let k2: crate::MemberKey = m.into();
        assert_eq!(k2, k);
        let l = crate::LineId::origin();
        let t: LineId = l.into();
        let l2: crate::LineId = t.into();
        assert_eq!(l2, l);
    }
}
