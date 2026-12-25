//! Primordial Engine physics (design 23.4, P2-2): the engine's only door to our box3d fork.
//!
//! * [`PhysicsWorld`]: one Box3D world. Bodies are created from engine descriptions
//!   ([`BodyDesc`], [`ShapeDesc`]) and bound to sim objects ([`ObjectId`]); the binding table is
//!   sorted, so iteration order is the same on every peer.
//! * Meshes ([`Mesh`]): built once from vertices and triangles or a mesh v1 blob ([`Mesh::from_blob`]; a hull v1
//!   blob's points: [`hull_points_from_blob`]), shared by every shape that uses them ([`Geometry::Mesh`]), with
//!   world-model.md 3.2's mass and an option for both sides.
//! * Interactions: [`Push`] (impulses, forces, torques) and joints ([`JointDesc`] under
//!   caller-chosen [`JointKey`]s, including grabs, D72).
//! * World images ([`WorldImage`]): save and restore in place (rollback). Transfers
//!   ([`Transfer`]): a fresh world for a joining peer, restored only if its full-state check
//!   hash matches the confirmed one (design 9.1), since the donor is untrusted.
//! * [`PhysicsConfig`] / [`engine_world_def`]: the engine's world definition, contact recycling
//!   included, and the worker-thread count (D2: bit-identical for every count).
//! * Several worlds per process: each `PhysicsWorld` owns its Box3D world and its threads.
//!   Box3D's length units are process-wide; the engine uses metres.
//! * Sim store: [`PhysicsWorld::write_root_transforms`] copies body poses into `pe_sim`
//!   `Transform`s.
//!
//! Determinism: all inputs are validated and bounded ([`limits`]; no NaN or infinity enters
//! Box3D, 4.3 rule 6), and every table is ordered. [`PhysicsWorld::state_hash`] is the
//! per-frame hash (poses, velocities, tables); [`PhysicsWorld::check_hash`] covers the whole
//! state. [`PhysicsWorld::body_digests`] gives one digest per body, which localizes a divergence
//! but does not cover the state that belongs to no body (docs/spec/replica.md 5.1).
//!
//! The physics self-test ([`self_test_digest`]): a fixed scene's check hash, taken at start-up and again when a root
//! split asks for a verdict (docs/spec/divergence.md 5).
//!
//! Feature `raw` exposes `PhysicsWorld::raw_mut`, for test scenes and tools only.

mod config;
pub mod count;
mod desc;
mod digest;
mod error;
mod group;
mod grouped;
mod groups_digest;
mod idfree;
mod image;
mod legs;
mod looked;
mod mask;
mod mesh;
mod piles;
mod player;
mod saved_rows;
mod selftest;
mod slots;
mod still;
mod waits;
mod world;

pub mod coupling;
pub use box3d_rust::id_free::Class as IdFreeClass;
pub use box3d_rust::id_free::MaskedPrints;
pub use config::{
    PhysicsConfig, SUBSTEPS, SWEPT_BUDGET, TICK_HZ_DEFAULT, TICK_HZ_MAX, TICK_HZ_MIN, engine_world_def,
    sub_steps_for_rate,
};
pub use coupling::{Bounds, CouplingCosts, CouplingState, Couplings, ShapeMove, SuspendedCouplings};
pub use desc::{BodyDesc, BodyKind, Geometry, ShapeDesc, limits};
pub use digest::{BodyDigest, digests_taken};
pub use error::PhysicsError;
pub use group::{BodyGroup, LiveGroup};
pub use grouped::{
    GROUPED_MIN_RESTING, GroupSum, GroupedCounts, GroupedImage, Groups, Keyframe, PartError, PutIn, ReachDecision,
    ReachRestore, RestingCheck, RestoreCounts, SavedGroup, Written,
};
pub use groups_digest::{Digest, GroupDigest, PhysicsTree, SharedDigest, compose_physics_hash};
pub use idfree::id_free_differences;
pub use image::{CheckHash, RegistrySnapshot, Transfer, WorldImage};
pub use legs::{LEGS, LegParams};
pub use looked::{Look, Looked};
pub use mask::{InPlace, WouldKind, WouldLink};
pub use mesh::{HULL_MAGIC, Mesh, hull_blob_as_mesh_blob, hull_points_from_blob};
pub use pe_core::ids::ObjectId;
pub use piles::{PileRefusal, PileRows, PilesSince};
pub use player::{Ground, MoverInput, PLAYER, PLAYER_CATEGORY, PlayerParams, PlayerState, Walk, walk, walk_axes};
pub use saved_rows::BodyRow;
pub use selftest::{SELF_TEST_DT, SELF_TEST_FRAMES, SelfTestDigest, self_test_digest};
pub use still::SetAside;
pub use waits::Wait;
pub use world::{
    Carried, GrabSpring, Hit, HoldReach, JointDesc, JointKey, JointKind, PhysicsWorld, Pose, Push, Rider, WriteBack,
    check_hull, hull_vertices,
};

/// Sends Box3D's warnings (the narrow phase's complex-mesh warning) to `sink` instead of standard error: pe-app's
/// `--log` writes them to its log as well as the console. Once per process; false if a sink was already set.
pub fn set_warning_sink(sink: fn(&str)) -> bool {
    box3d_rust::set_warning_sink(sink)
}
