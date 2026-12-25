//! pe-agree (WS-agree, @world-chunks): seam S3 over signed per-author chains. Since M2 F6 there is no vote: entries
//! count at their stamps, membership is folded by stamp, and frame signatures show where members' worlds part.
//!
//! Specification: docs/spec/agreement.md (section 3's vote is the v0.1.4 record) and docs/spec/divergence.md 3.
//!
//! - [`node`]: seam S3 ([`pe_seams::Agreement`]) and the replica's [`pe_seams::EntrySource`].
//! - [`codec`]: the wire messages.
//! - [`core`]: what is left of the vote's consensus core: the timing a node's cadence reads and the invite's members
//!   hash.
//! - [`sigs`]: frame signatures and the pair states (M2 F1, S3 v1.26).
//! - [`statements`]: the members' statements about their parts of a world, and what they settle (regions, step 3d).
//! - [`journal`]: the S5 overflow journal, other authors' entries, durably, over [`store`].
//! - [`store`]: the durable storage seam, an append-only record log with fsync and crash recovery.
//! - [`spill`]: the entry log on disk that the trim spills to; [`defer_store`]: deferred entries beyond memory;
//!   [`donor`]: picking a joiner's donor (M2 F5).

pub mod codec;
pub mod core;
pub mod defer_store;
pub mod donor;
pub mod journal;
pub mod mutants;
pub mod node;
pub mod sigs;
pub mod spill;
pub mod statements;
pub mod store;

pub use node::log_keep::FREE_FLOOR as LOG_FREE_FLOOR;
pub use node::{INGEST_BUDGET_NS, JoinBase, LEAVE, Node, NodeConfig, RELINK_STALLED, RateBudget, VoterRule, is_leave};

#[cfg(test)]
mod journal_tests;
#[cfg(test)]
mod node_tests;
#[cfg(test)]
mod sigs_tests;
#[cfg(test)]
mod statements_tests;
#[cfg(test)]
mod store_tests;
