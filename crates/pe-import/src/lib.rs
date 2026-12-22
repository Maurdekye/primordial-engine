//! Primordial Engine's importer (M3 A3, @ticket:primordial-engine/m2-in-game-file-browser-vr-windows-and-linux-and):
//! an `.obj` file read ([`obj`]), baked into metres ([`units`]), its collider computed once and
//! written as the world's hull or mesh blobs ([`collider`], world-model.md 3.2), and the in-game file browser's
//! folder listing ([`browse`]).
//!
//! Nothing here touches the GPU or the world: pe-app puts the result into a world.

pub mod browse;
pub mod collider;
pub mod obj;
pub mod units;
