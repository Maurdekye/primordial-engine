//! What artifacts share (the user's artifacts principle; @coordinator-opus): an object in
//! the world that a local hand holds and that shows a panel. The Index ([`crate::index`]) is the first; @xr-eng's file
//! browser uses the same pieces.
//!
//! - [`held`]: which artifact a local hand holds in the frame view, and with which hand.
//! - [`Named`]: whether what a local hand holds has the artifact's name. Only what is held is asked for, so nothing goes
//!   over the world's objects.
//! - [`above_hand`]: a panel's place over the holding hand, facing the head. Which rays aim at it is the artifact's
//!   own business.
//! - Spawning one is [`crate::spawn::copy_tx`]: a copy of a template, renamed, with components set.

use std::collections::HashSet;
use std::sync::Mutex;

use glam::{DQuat, DVec3};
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
