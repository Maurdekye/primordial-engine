//! pe-world (WS-world, @world-model). The world model: the object tree, components and blobs, the hash tree, edit
//! entries and their conflict rules, governance validity.
//!
//! Specification: docs/spec/world-model.md. The seams it implements or uses are in `pe_seams`.
//!
//! * [`components`]: the engine's components for M1 (3.2) and their registry.
//! * [`World`]: one world's state (5.1), with the trusted construction calls.
//! * [`WorldSnapshot`]: the published, read-only view of one frame that WorldApi reads (9.4).
//! * [`edit`]: the edit payload and its canonical codec (7.1); [`World::apply_edit`] applies one (7.2-7.7).
//! * [`preset`]: M1's disposable ball pit, and member admission ([`World::admit`]).
//! * [`tree`]: the hash tree (6): object records, the world tables, the trie, and the S2 `Tree` calls.
//! * [`input`]: the input payload (8.1); [`World::apply_input`] applies one, and [`World::end_frame`] expires claims.

pub mod acts;
pub mod agreed;
mod apply;
pub mod arrive;
pub mod back;
mod beside;
pub mod branch;
mod by_object;
pub mod called;
pub mod cleared;
mod common;
pub mod components;
pub mod content;
mod convert;
pub mod cycle_pins;
pub mod dated;
pub mod default_body;
mod drawn_with;
pub mod edit;
pub mod far;
pub mod file;
pub mod fingers;
mod follow;
pub mod freed;
pub mod guests;
pub mod happened;
pub mod here;
mod import;
pub mod inline;
pub mod input;
mod kept;
pub mod leans;
mod leave;
pub mod links;
mod near;
mod old;
pub mod open;
mod part;
pub mod per_player;
pub mod piles;
pub mod places;
pub mod player;
pub mod presence;
pub mod preset;
pub mod private;
pub mod putback;
pub mod ran;
mod read;
pub mod removal;
mod replica;
pub mod reported;
pub mod saved;
pub mod saved_scripts;
pub mod savelog;
pub mod script;
pub mod shader;
pub mod shapes;
pub mod sought;
mod source;
pub mod stage_part;
pub mod stands;
pub mod still;
mod stones;
pub mod stood;
pub mod switch;
pub mod templates;
#[cfg(feature = "test-util")]
pub mod test_util;
pub mod together;
mod too_far;
mod too_large;
pub mod tree;
pub mod walk;
pub mod whereabouts;
mod world;

#[doc(hidden)]
pub use apply::gathered;
pub use apply::{ActivationResult, Blocked, Caps, Draft, Footprint, FrameEnd, Push, Thrown, Voided};
pub use components::BlobRef;
pub use input::{HandPose, Input, InputSettings, input_phase, reads_all};
pub use kept::KeptRound;
pub use leave::LeaveReport;
pub use near::set_thread_start as set_search_thread_start;
pub use pe_seams::Version;
pub use player::{BodyHandPose, MoveSample, PlayerKind, PlayerRow};
pub use putback::{PutBack, Read};
pub use read::{ObjectInfo, Value, WorldSnapshot};
pub use removal::Removal;
pub use replica::{GRAVITY, Settings};
pub use script::{
    BuildFailure, EngineComponent, LogicReport, Loss, ModuleRow, PendingCommit, PerPlayerDrop, PinDrop, RekeyReport,
    VoidKind, script_component_id,
};
pub use stones::Stones;
pub use tree::stated::Parts;
pub use tree::{KeptCheck, StateDiff, WorldTree};
pub use world::{
    BlobStore, Claim, DEPTH_LIMIT, DEPTH_LIMIT_MAX, GENESIS, MemberList, RowsOf, TOMBSTONE_SECONDS, Tombstone, World,
    WorldError, perm,
};
