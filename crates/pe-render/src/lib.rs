//! pe-render (WS-render, @ballpit-viz). Rendering: the window, the scene renderer drawing from frame views (S5), the
//! display layer, the desktop hand, offscreen capture, the GPU context pe-xr uses.
//!
//! Specification: docs/spec/render.md. The seams it implements or uses are in `pe_seams`.
//!
//! - [`drawn_time`]: the drawn time (X8) and resolving simulated poses to it (render.md 7).
//! - [`display`]: the display layer, D1-D5 and D7 (render.md 8).
//! - [`effects`]: one-shot effects fire once, D6.
//! - [`camera`]: camera-relative transforms, reverse-Z projections, view volumes (render.md 5).
//! - [`pose`]: world poses as `Pos` plus an f64 rotation.
//! - [`gpu`]: the GPU context, Vulkan first, D3D12 with FXC as the fallback (render.md 4).
//! - [`scene`]: the scene renderer, one for the window, the eyes and the capture (render.md 6).
//! - [`shaders`]: the shader files' text, and everything made from it.
//! - `reload`: edited shader files swapped into a running development build (feature `shader-reload`).
//! - [`capture`]: the offscreen capture and `visible_list` (render.md 11).
//! - [`pacing`]: the display period and the render-scale controller (render.md 10).
//! - [`desktop_hand`]: the mouse-ray hand and its `HandFeed` (render.md 9).
//! - [`hands`]: markers for the own hands when the view has no hand object (render.md 8, D4).
//! - [`notices`]: the local player's notices (D7) and their strip in the window and the headset (render.md 8.1).
//! - [`present`]: the frame-view slot and the per-frame presenter (render.md 3).
//! - [`window`]: the desktop window and its loop (render.md 9, 10).
//!
//! pe-render re-exports `wgpu` and `wgpu-hal`; pe-xr uses only those (xr.md 8.2).

pub mod avatar;
pub mod avatars;
mod backdrop;
pub mod camera;
pub mod capture;
pub mod capture_service;
pub mod counters;
pub mod custom;
pub mod desktop_hand;
pub mod desktop_move;
pub mod display;
pub mod drawn_time;
pub mod edge;
pub mod effects;
pub mod faces;
mod far;
pub mod fog;
pub mod fox;
pub mod gnomon;
pub mod gpu;
pub mod graph_frame;
pub mod groups;
pub mod hands;
mod images;
mod instances;
pub mod kept;
pub mod keyboard;
pub mod labels;
mod light_grid;
mod light_limit;
mod lights;
pub mod markers;
mod materials;
pub mod menu;
pub mod mesh;
pub mod near;
pub mod notices;
pub mod own_looks;
pub mod pacing;
pub mod page_list;
pub mod page_map;
pub mod placements;
pub mod pose;
pub mod present;
pub mod recorder;
mod regions;
#[cfg(any(test, feature = "shader-reload"))]
pub mod reload;
pub mod rig;
mod runs;
pub mod scene;
pub mod shaders;
mod simpler;
pub mod skin;
#[doc(hidden)]
pub mod testing;
pub mod trial;
mod watch;
pub mod window;

pub use pe_seams;
pub use {wgpu, wgpu_hal};

use pe_seams::{HostTime, RigPose};

/// A hand of the local player as presented this display frame: late-latched by pe-xr in VR, or the desktop hand's
/// current input pose (render.md 8, D4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayHand {
    /// In the rig frame.
    pub pose: RigPose,
    /// A tracked hand's joints at the same display time (xr.md 6, render.md 5); `None` for a controller or the
    /// desktop hand, which draw as before.
    pub joints: Option<HandJoints>,
    /// A controller's grip (its squeeze action's value, 0 open to 1 closed) at the same time, for the own fox's
    /// fingers (render.md 8.5); `None` where there is none (the desktop hand). A tracked hand's joints take over.
    pub grip: Option<f32>,
}

/// XR_EXT_hand_tracking's 26 joints in OpenXR's order (`XrHandJointEXT`): palm 0, wrist 1, thumb 2-5 (metacarpal,
/// proximal, distal, tip), then index 6-10, middle 11-15, ring 16-20 and little 21-25 (metacarpal, proximal,
/// intermediate, distal, tip). In the rig frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandJoints(pub [HandJoint; HandJoints::COUNT]);

impl HandJoints {
    pub const COUNT: usize = 26;
}

/// One joint of a tracked hand.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandJoint {
    pub position: [f32; 3],
    /// The runtime's joint radius (`XrHandJointLocationEXT::radius`), in metres.
    pub radius: f32,
    /// The runtime located its position this frame (`POSITION_VALID`); an invalid joint draws nothing.
    pub valid: bool,
}

/// What the local player's presentation gives a display frame (render.md 5).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LocalPresentation {
    /// When this frame is shown: the runtime's predicted display time in VR, now plus one refresh period on the
    /// desktop. Under X8's Present (VR's default) the VR caller passes the host's now instead (render.md 7): the
    /// world is drawn at the engine's present, while the eye cameras and `hands` keep the predicted time.
    pub display_time: HostTime,
    /// Indexed by `Hand::index()`.
    pub hands: [Option<DisplayHand>; 2],
}
