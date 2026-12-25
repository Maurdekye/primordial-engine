//! pe-replica (WS-state, @vdw-physics). The replica (seam S2): one domain's deterministic state machine with its
//! rollback loop, over world-model bodies; the frame view (S5).
//!
//! Specification: docs/spec/replica.md. The seams it implements or uses are in `pe_seams`.
//!
//! - [`arriving`]: what comes and goes with its place enters and leaves the view a portion a step.
//! - [`drive`]: the S2/S3 glue of each simulation tick (pe-seams ruling 3; app.md 3), against the seam traits only.
//! - [`world`]: what the replica needs from the world model (replica.md 8.1), and
//!   [`apply_order`], the one order in which a frame's entries apply (by [`Phase`], then agreed order).
//! - [`ring`]: the keyframes (replica.md 4.1).
//! - [`rerun`]: the re-run of a late entry on an off-loop copy (v0.1.3 part (1), P3).
//! - [`vector`]: what a state contains, per chain, and the base rule (v0.1.3 design note 2.1).
//! - [`replica`]: the replica itself, [`ReplicaImpl`], over a [`WorldModel`] and pe-physics; [`bodies`] is its
//!   physics glue.
//! - [`players`]: player bodies (world-model.md 8.2), each walked by pe-physics's mover once a frame before the
//!   hands, and the view's rig and heads drawn from them.
//! - [`mock`]: a small world model for tests and the harness.
//! - [`peworld`]: pe-world's `World` as the replica's [`WorldModel`], [`PeWorld`].
//! - [`costs`]: what this machine's replays cost, for a driver that attaches a probe (never agreed state).

pub mod arriving;
mod blobs;
pub mod bodies;
mod by_place;
pub mod costs;
pub mod drive;
pub mod follows;
pub mod hands;
mod kept_view;
pub mod l4dry;
pub mod l4log;
pub mod l4mask;
pub mod lacks;
pub mod local_values;
pub mod logic;
pub mod mock;
pub mod offloop;
mod outcomes;
pub mod peworld;
pub mod physics_shadow;
mod physlog;
pub mod players;
pub mod reach;
pub mod reach_probe;
pub mod replica;
pub mod rerun;
pub mod resim;
pub mod ring;
mod rootlog;
pub mod runs;
pub mod vector;
pub mod world;

/// (Diagnosis, never lands) As of when everything was right at the last look.
pub static RIGHT_AS_OF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub use costs::{CostProbe, ReplayCostSummary, ReplayCosts};
pub use drive::{DriveReport, Driver};
pub use logic::{ScriptRunner, Waited, event_kind};
pub use peworld::PeWorld;
#[doc(hidden)]
pub use replica::SERVE_OVER_LATE;
pub use replica::{
    AbsentBlobs, CorrectedInteraction, InteractionChecks, KeptPolicy, ReplicaConfig, ReplicaImpl, UnreadableRoots,
};
pub use world::{Phase, WorldModel, apply_order};
