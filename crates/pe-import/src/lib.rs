//! Primordial Engine's importer (M3 A3, @ticket:primordial-engine/m2-in-game-file-browser-vr-windows-and-linux-and):
//! an `.obj` file read ([`obj`]) with its materials ([`mtl`]), baked into metres ([`units`]), its collider computed once and
//! written as the world's hull or mesh blobs ([`collider`], world-model.md 3.2), its real surface as one display mesh
//! per material ([`surface`], render.md 6), and the in-game file browser's folder listing ([`browse`]).
//!
//! Nothing here touches the GPU or the world: pe-app puts the result into a world.

pub mod browse;
pub mod collider;
pub mod mtl;
pub mod obj;
pub mod surface;
pub mod units;
