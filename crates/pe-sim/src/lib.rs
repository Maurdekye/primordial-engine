//! Primordial Engine sim store (design 16, 6.1; package P2-1, D15: our own store, not bevy_ecs).
//!
//! * [`registry`]: component descriptions. Every component is a fixed-size row of plain data whose
//!   fields are described at runtime (name, kind, offset), so native components and components declared
//!   by WASM logic modules (16.5) are stored, validated, snapshotted and hashed the same way.
//! * [`SimStore`]: the objects of one world and one sorted column per component. Columns are sorted by
//!   [`ObjectId`](pe_core::ObjectId), so iteration order is a function of the state alone (4.3 rule 4).
//!   Copies of a store and [`Snapshot`]s share their rows, in small blocks: a write copies the block it
//!   is in, and [`KeptRows`] finds what differs between two states by what they don't share.
//! * [`hierarchy`]: parents and ordered children, kept in the built-in [`Node`] component.
//! * [`transform`]: the built-in [`Transform`] component (`f64` position, `f32` rotation and scale,
//!   roots placed by chunk: 25.2) and deterministic world-transform propagation.
//! * [`schedule`]: the fixed-step tick: an ordered list of stateless system functions.
//!
//! Snapshot, restore, serialization and the state hash are in [`snapshot`]. The hash covers the frame,
//! the object table and every non-empty column with its schema hash.

mod column;
pub mod hierarchy;
mod kept;
mod order;
pub mod registry;
pub mod schedule;
pub mod snapshot;
mod store;
pub mod transform;
pub mod unit;
mod walk;

pub use column::RowVersion;
pub use hierarchy::Node;
pub use kept::KeptRows;
pub use order::{Place, child_mark};
pub use registry::{ColorSpace, Component, ComponentDesc, ComponentId, FieldDesc, FieldKind, LinkType, Registry};
pub use schedule::{Schedule, SystemFn, TickCtx};
pub use snapshot::Snapshot;
pub use store::{HeldReads, Missed, SimStore, StoreRead};
pub use transform::{Transform, WorldTransform};
pub use unit::canonical_unit;
pub use walk::Rows;
