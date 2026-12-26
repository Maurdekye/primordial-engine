//! What artifacts share (the user's artifacts principle; @coordinator-opus): an object in
//! the world that a local hand holds and that shows a panel. The Index ([`crate::index`]) is the first; @xr-eng's file
//! browser uses the same pieces.
//!
//! - [`held`]: which artifact a local hand holds in the frame view, and with which hand.
//! - [`Named`]: whether what a local hand holds has the artifact's name. Only what is held is asked for, so nothing goes
//!   over the world's objects.
//! - [`place`]: a panel's place, by the holding hand in VR and in the picture in the window. Which rays aim at it is the
//!   artifact's own business.
//! - Spawning one is [`crate::spawn::copy_tx`]: a copy of a template, renamed, with components set.

use std::collections::HashSet;
use std::sync::Mutex;

use glam::{DQuat, DVec3};
use pe_render::menu::{MenuPanel, UiInput};
use pe_render::pose::{WorldPose, offset_vec};
use pe_seams::view::{FrameView, Hand, ViewFlags};
use pe_seams::world_api::{Caller, ObjRef, Query, Selector, WorldApi};
use pe_seams::{ObjectId, Pos, ViewHas};

/// The one of `ids` a local hand holds in `view` ([`ViewFlags::HELD_LOCAL`]), if any, and which pointer is that
/// hand's (0 left, 1 right, as [`pe_render::menu::UiRay::pointer`]).
pub fn held(view: &FrameView, ids: &HashSet<ObjectId>) -> Option<(ObjectId, usize)> {
    let held = view.objects.having(ViewHas::flag(ViewFlags::HELD_LOCAL));
    held.into_iter().filter(|o| ids.contains(&o.id)).find_map(|o| {
        let hand = view.object(o.held_by?.hand)?;
        let pointer = match hand.hand_of?.1 {
            Hand::Left => 0,
            Hand::Right => 1,
        };
        Some((o.id, pointer))
    })
}

/// Which of the objects the local hands hold are called by an artifact's name: the panel says what is held
/// ([`Named::among`]), and its worker, which may wait for the world, looks the names up ([`Named::look`]).
#[derive(Debug, Default)]
pub struct Named {
    held: Vec<ObjectId>,
    /// Those of them with the name when the worker last looked.
    are: HashSet<ObjectId>,
    /// Whether what is held has changed since then.
    pub asked: bool,
}

impl Named {
    /// What the local hands hold in `view`, and which of it has the name as far as is known: what a hand has just taken
    /// is not among them until the worker has looked.
    pub fn among(&mut self, view: &FrameView) -> HashSet<ObjectId> {
        let held = view.objects.having(ViewHas::flag(ViewFlags::HELD_LOCAL));
        if !held.iter().map(|o| o.id).eq(self.held.iter().copied()) {
            self.held = held.iter().map(|o| o.id).collect();
            self.are.retain(|id| self.held.contains(id));
            self.asked = true;
        }
        self.are.clone()
    }

    /// Looks up the names of what is held. `of` is locked only to read and to write, never while the world answers.
    pub fn look<T>(of: &Mutex<T>, named: impl Fn(&mut T) -> &mut Named, api: &dyn WorldApi, c: &Caller, name: &str) {
        let held = {
            let mut s = of.lock().unwrap_or_else(|e| e.into_inner());
            let n = named(&mut s);
            n.asked = false;
            n.held.clone()
        };
        let are: HashSet<ObjectId> = held.iter().copied().filter(|id| is_named(api, c, *id, name)).collect();
        let mut s = of.lock().unwrap_or_else(|e| e.into_inner());
        let n = named(&mut s);
        // What is held may have changed meanwhile: then it is looked at again.
        n.are = are.into_iter().filter(|id| n.held.contains(id)).collect();
    }
}

fn is_named(api: &dyn WorldApi, c: &Caller, id: ObjectId, name: &str) -> bool {
    let r = ObjRef(pe_seams::world_api::ObjectId::from(id).to_string());
    let q = Query { select: Some(Selector::Id(r)), limit: Some(1), ..Default::default() };
    api.query(c, &q).is_ok_and(|r| r.objects.iter().any(|o| o.name == name))
}

/// Puts `panel`, whose content and scale are set, where the player reads it: in VR by the `hand` that holds the artifact
/// ([`beside_hand`]), in the window in the picture ([`in_view`]), since the mouse's ray starts at the camera itself.
pub fn place(panel: &mut MenuPanel, hand: Pos, input: &UiInput, above: f64, aside: f64) {
    panel.pose = if input.draw_rays {
        beside_hand(hand, &input.head, above, aside, input.scale)
    } else {
        in_view(&input.head, panel.size(), input.aspect, input.scale)
    };
}

/// A panel's pose in the window's picture, which is `aspect` times as wide as high: flat to it, to the right of the middle,
/// going with the camera so that the mouse can reach it. As near as its `size` (metres) lets it be seen whole, and in a
/// narrow window nearer to the middle.
fn in_view(camera: &WorldPose, size: [f64; 2], aspect: f64, scale: f64) -> WorldPose {
    let half = [HALF_PICTURE * aspect, HALF_PICTURE];
    let fits = |i: usize| size[i] / 2.0 / (IN_PICTURE * half[i]);
    let ahead = fits(0).max(fits(1)).max(NEAREST * scale);
    let right = RIGHT.min(half[0] * TO_THE_EDGE - size[0] / 2.0 / ahead);
    camera.moved(camera.rot * DVec3::new(ahead * right, 0.0, -ahead)).with_rot(camera.rot)
}

/// Half the window's picture, up from its middle, a metre ahead: its field of view is 1 radian high.
const HALF_PICTURE: f64 = 0.546;
/// How much of the picture a panel takes at most, across and up.
const IN_PICTURE: f64 = 0.85;
/// The nearest a panel comes to the camera, m at scale 1.
const NEAREST: f64 = 0.45;
/// How far to the right of the middle it is, against its distance, where the window is wide enough.
const RIGHT: f64 = 0.5;
/// How far towards the picture's edge its outer side goes at most.
const TO_THE_EDGE: f64 = 0.97;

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

#[cfg(test)]
mod tests {
    use super::*;

    /// In the window a panel is whole in the picture, however tall it is, wherever the player looks and however narrow the
    /// window is. It leaves the middle free where there is room for that.
    #[test]
    fn in_the_window_a_panel_is_whole_in_the_picture() {
        for scale in [0.5, 1.0, 3.0] {
            for (yaw, pitch) in [(0.0, 0.0), (1.6, 0.4), (3.1, -1.2), (-1.5, 1.4)] {
                let rot = DQuat::from_rotation_y(yaw) * DQuat::from_rotation_x(pitch);
                let camera = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY }.moved(DVec3::new(900.0, 2.0, -7.0));
                let camera = camera.with_rot(rot);
                // The last three are a half, a quarter and less of an ordinary screen, side by side.
                for aspect in [21.0 / 9.0, 16.0 / 9.0, 4.0 / 3.0, 960.0 / 1080.0, 480.0 / 1080.0, 360.0 / 1080.0] {
                    for size in [[0.2, 0.05], [0.2, 0.6], [0.2, 0.9]].map(|s| s.map(|m| m * scale)) {
                        let p = in_view(&camera, size, aspect, scale);
                        for (x, y) in [(-0.5, -0.5), (-0.5, 0.5), (0.5, -0.5), (0.5, 0.5)] {
                            let corner = p.moved(p.rot * DVec3::new(x * size[0], y * size[1], 0.0)).pos;
                            let seen = rot.inverse() * offset_vec(corner - camera.pos);
                            let (across, up) = (seen.x / -seen.z, seen.y / -seen.z);
                            let half = (0.5f64).tan();
                            assert!(
                                seen.z < 0.0 && up.abs() < half && across.abs() < half * aspect,
                                "{aspect} {size:?} {seen:?}"
                            );
                            assert!(across > 0.0 || aspect < 0.8, "beside the middle: {aspect} {size:?} {seen:?}");
                        }
                    }
                }
            }
        }
    }
}
