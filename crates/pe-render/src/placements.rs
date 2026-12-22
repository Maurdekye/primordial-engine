//! Where local scripts place objects in this machine's picture (docs/spec/logic.md 7.5, 7.3; render.md 7.1). Resolved
//! when the scene is built, against the display layer's poses for this very frame, so an object that follows another
//! has no lag against it. Only the scene takes the result: the display layer's frame, which pointing and touch read
//! (DR3), a capture (DR11) and the simulation (DR2) never do.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use glam::{DQuat, DVec3};
use pe_seams::{FrameView, ObjectId, Pos, ViewFlags, ViewObject};

use crate::display::DisplayFrame;
use crate::pose::{WorldPose, offset_vec, quat, vec};

/// What a placement is relative to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Space {
    /// Where the frame would draw the object anyway.
    Own,
    World(Pos),
    /// Where the frame draws another object.
    Of(ObjectId, Takes),
}

/// What a placement takes from the object it follows: its position only (the offset is then along world axes), its
/// rotation too, or its scale as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    Position,
    Pose,
    PoseAndScale,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub space: Space,
    pub offset: [f32; 3],
    pub rotation: [f32; 4],
    /// A factor on the object's own scale.
    pub scale: [f32; 3],
}

/// One pass's placements.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placements {
    pub placed: BTreeMap<ObjectId, Placement>,
    /// Every object under a placed one, with its parent (or the nearest object above it that has a place): it moves as
    /// that one does, link by link, so a held object or a hand on the way carries what is under it and the placed one
    /// above doesn't.
    pub under: BTreeMap<ObjectId, ObjectId>,
}

/// Where a presenter takes them from, once per display frame: the ones made for this frame, without waiting.
pub type PlacementsSource = fn() -> Arc<Placements>;

/// Where one object is drawn, and the factor on its own scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub pose: WorldPose,
    pub scale: DVec3,
}

/// Hands and bodies, which no script places or follows yet.
fn of_a_player(o: &ViewObject) -> bool {
    o.hand_of.is_some() || o.body_of.is_some() || o.flags.contains(ViewFlags::OWN_HAND)
}

struct Resolver<'a> {
    p: &'a Placements,
    view: &'a FrameView,
    frame: &'a DisplayFrame,
    done: BTreeMap<ObjectId, Drawn>,
    /// The objects being resolved, outermost first: meeting one again is a cycle.
    open: Vec<ObjectId>,
    cyclic: BTreeSet<ObjectId>,
}

/// What is this many links from the first object asked for draws at its default: a world's default depth limit
/// (world-model.md 3.3), to bound the stack.
const MAX_DEPTH: usize = 256;

/// The largest factor on an object's scale [I], so what is drawn stays finite.
const MAX_FACTOR: f64 = 1e6;

impl Resolver<'_> {
    fn default_of(&self, id: ObjectId) -> Option<Drawn> {
        let i = self.frame.objects.binary_search_by_key(&id, |d| d.id).ok()?;
        Some(Drawn { pose: self.frame.objects[i].pose, scale: DVec3::ONE })
    }

    /// Where `id` is drawn; `None` for one this frame doesn't draw, or on a cycle.
    fn drawn(&mut self, id: ObjectId) -> Option<Drawn> {
        if let Some(d) = self.done.get(&id) {
            return Some(*d);
        }
        if let Some(from) = self.open.iter().position(|o| *o == id) {
            self.cyclic.extend(&self.open[from..]);
            return None;
        }
        let default = self.default_of(id)?;
        let o = self.view.object(id)?;
        // DR4: a blocked held object is drawn where it is simulated, whatever else is said of it.
        let fixed = of_a_player(o) || o.flags.contains(ViewFlags::HELD_BLOCKED);
        let ours = self.p.placed.get(&id).copied();
        let above = self.p.under.get(&id).copied();
        if fixed || (ours.is_none() && above.is_none()) {
            return Some(default);
        }
        if self.open.len() >= MAX_DEPTH {
            // Kept, so what follows it and the object itself agree in this frame.
            self.done.insert(id, default);
            return Some(default);
        }
        self.open.push(id);
        // What the object is held by places it already: only its own offset goes on top of that.
        let held = o.held_by.is_some();
        let base = above.filter(|_| !held).and_then(|a| self.carried(a, default)).unwrap_or(default);
        let ours = ours.filter(|p| !held || p.space == Space::Own);
        let out = ours.and_then(|p| self.placed(p, base)).unwrap_or(base);
        self.open.pop();
        let out = if self.cyclic.contains(&id) { default } else { out };
        self.done.insert(id, out);
        Some(out)
    }

    /// `default` moved as its parent `above` is.
    fn carried(&mut self, above: ObjectId, default: Drawn) -> Option<Drawn> {
        let was = self.default_of(above)?.pose;
        let now = self.drawn(above)?;
        // Not moved, so neither is what is under it.
        if now == (Drawn { pose: was, scale: DVec3::ONE }) {
            return Some(default);
        }
        let back = was.rot.inverse();
        let local = back * offset_vec(default.pose.pos - was.pos) * now.scale;
        let pose = now.pose.moved(now.pose.rot * local).with_rot(now.pose.rot * back * default.pose.rot);
        Some(Drawn { pose, scale: now.scale })
    }

    fn placed(&mut self, p: Placement, base: Drawn) -> Option<Drawn> {
        let (offset, turn, factor) = (vec(p.offset), quat(p.rotation), vec(p.scale));
        let at = |from: Pos, axes: DQuat, offset: DVec3, scale: DVec3| {
            let pose = WorldPose { pos: from, rot: axes }.moved(axes * offset).with_rot(axes * turn);
            Drawn { pose, scale: (scale * factor).min(DVec3::splat(MAX_FACTOR)) }
        };
        Some(match p.space {
            Space::Own => at(base.pose.pos, base.pose.rot, offset, base.scale),
            Space::World(pos) => at(pos, DQuat::IDENTITY, offset, DVec3::ONE),
            Space::Of(target, takes) => {
                let o = self.view.object(target).filter(|o| !of_a_player(o))?;
                let own = vec(o.scale);
                let t = self.drawn(target)?;
                match takes {
                    Takes::Position => at(t.pose.pos, DQuat::IDENTITY, offset, DVec3::ONE),
                    Takes::Pose => at(t.pose.pos, t.pose.rot, offset, DVec3::ONE),
                    Takes::PoseAndScale => at(t.pose.pos, t.pose.rot, offset * own * t.scale, own * t.scale),
                }
            }
        })
    }
}

impl Placements {
    /// Where each object they move is drawn in `frame`, by id. An object they can't place (its target isn't drawn, or
    /// follows it back) is drawn at its default and isn't listed.
    pub fn resolve(&self, view: &FrameView, frame: &DisplayFrame) -> BTreeMap<ObjectId, Drawn> {
        if self.placed.is_empty() {
            return BTreeMap::new();
        }
        let mut r = Resolver { p: self, view, frame, done: BTreeMap::new(), open: Vec::new(), cyclic: BTreeSet::new() };
        for &id in self.placed.keys().chain(self.under.keys()) {
            r.drawn(id);
        }
        (r.done.into_iter())
            .filter(|(id, d)| {
                let i = frame.objects.binary_search_by_key(id, |o| o.id);
                i.is_ok_and(|i| frame.objects[i].pose != d.pose || d.scale != DVec3::ONE)
            })
            .collect()
    }
}
