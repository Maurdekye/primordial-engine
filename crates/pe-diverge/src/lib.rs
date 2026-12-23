//! pe-diverge (WS-diverge, @diverge-eng). Divergence detection and repair (docs/spec/divergence.md): the repair
//! ladder, root splits, fault bundles, counters.
//!
//! Built here on seams S2 and S3 (`pe_seams`), for M2 F6 (no vote, no final cuts):
//! - detection: pe-agree's frame signatures compare pairs of members; pe-diverge reads the pair states ([`desync`]);
//! - after a desync (design note 4.3, the user's U1 (a)): each machine checks itself (rung 1, a recheck); the odd one
//!   out takes a world (rung 2, a signed image through the history fetch); one against one, a failed self-check takes
//!   the other's world, else both players are told and choose (spec 3-5);
//! - the image pull a join, a history fetch and a world taken use, and its serving side ([`image`], [`ladder`]);
//! - fault bundles (spec 6), counters (spec 7), and the repair lane's messages (spec 11.3).
//!
//! Sans-IO: no thread, socket, clock or randomness. The merge engine (spec 9; M2 S7, @harness-eng) is in [`merge`]:
//! its interface for now (Part 0), checked first by the merge model (models/merge).

pub mod bundle;
pub mod counters;
pub mod desync;
pub mod evidence;
pub mod image;
pub mod ladder;
pub mod merge;
pub mod merging;
pub mod msg;

pub use bundle::{DiffKind, FaultBundle};
pub use counters::Counters;
pub use desync::{Desync, Standing};
pub use evidence::BaseState;
pub use image::{ImageAt, ImageEvent, ImageRefusal, LostWhy, Nonce};
pub use ladder::{Action, Config, Diverge, EvidenceMakings, Mutant};
pub use merging::{Holds, MergeRow, MergeState, Next, Settle};
