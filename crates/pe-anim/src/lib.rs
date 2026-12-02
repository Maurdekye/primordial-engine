//! pe-anim: skeletal animation for avatars. Clip sampling and blending, and basic IK (analytic two-bone and aim), in
//! scalar `f32` on IEEE arithmetic and pe-core's deterministic math, so a result is the same bits on every platform.
//!
//! Ideas come from ozz-animation's runtime (sampling, blending with rest-pose fill and masks, track events, the
//! two-bone and aim jobs), read as a reference and written here in our own Rust; no ozz code or port is a
//! dependency (the 11-26 joint review).
//!
//! Every function is pure and keeps no state between calls: whatever a caller remembers (a gait phase, a smoothed
//! yaw) is the caller's. In v0.2.0 pe-render calls this to pose the drawn avatar only; the same functions can later
//! run on the agreed path (render.md 8.5 says why the pose is display-only today).

pub mod blend;
pub mod clip;
pub mod ik;
pub mod math;
pub mod skeleton;

pub use blend::{Layer, blend};
pub use clip::{Clip, ClipError, Event, Interp, Keys, Track};
pub use ik::{TwoBone, aim, aim_chain, two_bone, two_bone_apply};
pub use math::{Mat4, Quat, Transform, Vec3};
/// pe-core's deterministic maths, for callers that pose with this crate.
pub use pe_core::dmath;
pub use skeleton::{NO_PARENT, Pose, Skeleton, SkeletonError};
