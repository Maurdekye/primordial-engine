//! What artifacts share (the user's artifacts principle; @coordinator-opus): an object in
//! the world that a local hand holds and that shows a panel. The Index ([`crate::index`]) is the first; @xr-eng's file
//! browser uses the same pieces.
//!
//! - [`held`]: which artifact a local hand holds in the frame view, and with which hand.
//! - [`above_hand`]: a panel's place over the holding hand, facing the head. Which rays aim at it is the artifact's
//!   own business.
//! - Spawning one is [`crate::spawn::copy_tx`]: a copy of a template, renamed, with components set.

use std::collections::HashSet;

use glam::{DQuat, DVec3};
use pe_render::pose::{WorldPose, offset_vec};
use pe_seams::view::{FrameView, Hand, ViewFlags};
use pe_seams::{ObjectId, Pos};

/// The one of `ids` a local hand holds in `view` ([`ViewFlags::HELD_LOCAL`]), if any, and which pointer is that
/// hand's (0 left, 1 right, as [`pe_render::menu::UiRay::pointer`]).
pub fn held(view: &FrameView, ids: &HashSet<ObjectId>) -> Option<(ObjectId, usize)> {
    view.objects.iter().filter(|o| o.flags.contains(ViewFlags::HELD_LOCAL) && ids.contains(&o.id)).find_map(|o| {
        let hand = view.object(o.held_by?.hand)?;
        let pointer = match hand.hand_of?.1 {
            Hand::Left => 0,
            Hand::Right => 1,
        };
        Some((o.id, pointer))
    })
}

/// A panel's pose by `hand`, upright, facing `head`: `above` it and `aside` to the right as the head sees it (negative:
/// the left), both in metres at a rig scale of 1. An artifact's panel goes to its hand's outer side, so what the hand
/// points at stays in view.
pub fn beside_hand(hand: Pos, head: &WorldPose, above: f64, aside: f64, scale: f64) -> WorldPose {
    let to = offset_vec(hand - head.pos);
    let level = DVec3::new(to.x, 0.0, to.z).try_normalize().unwrap_or(DVec3::NEG_Z);
    let right = level.cross(DVec3::Y);
    let at = WorldPose { pos: hand, rot: DQuat::IDENTITY }.moved((DVec3::Y * above + right * aside) * scale);
    let to = offset_vec(at.pos - head.pos);
    let level = DVec3::new(to.x, 0.0, to.z).try_normalize().unwrap_or(DVec3::NEG_Z);
    WorldPose { pos: at.pos, rot: DQuat::from_rotation_arc(DVec3::NEG_Z, level) }
}
