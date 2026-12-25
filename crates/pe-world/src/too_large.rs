//! How large a thing may be where everybody has only a part of the world (world-model.md 3.5): the larger it is, the farther
//! away it is simulated. A domain sets no limit by itself; an admin may
//! ([`SimRange::largest`](crate::components::SimRange::largest)), so that one can always get away from anything there (the
//! user). Where there is one:
//!
//! - **An edit that makes a thing larger than that is refused,** by whatever it does: scaling it or what it hangs on, putting a
//!   part far away, making one thing of several. So is one that makes a new one.
//! - **What is that large already stays,** in its true cell, and can be moved, deleted and made smaller: it may have come
//!   with the domain, or the setting changed.
//! - **It goes by the level of cells,** not by metres: that is all [`Places`](crate::places::Places) keeps of a reach, and
//!   whoever has only some of a thing's parts knows it of the whole ([`World::alone`]). So everybody comes to the same.
//!
//! What [`SimSize`](crate::components::SimSize) says has a limit of its own everywhere, and a sun has none: it shines
//! everywhere, and nothing is ever part of it.
//!
//! **Known gap:** a script that moves parts of a thing far apart. Only what it scales is looked at.

use std::collections::BTreeSet;

use pe_core::ObjectId;
use pe_sim::{ComponentId, SimStore, Transform};

use crate::apply::{Footprint, read_pod};
use crate::components::{Collider, Renderer};
use crate::places::{is_sun, level_of, own_radius, thing_of};
use crate::world::World;

/// The largest level a thing may have that may reach `metres`.
fn highest(metres: u32) -> i32 {
    level_of(f64::from(metres)).unwrap_or(pe_core::coords::MIN_LEVEL)
}

/// The largest of the three.
fn most(scale: [f32; 3]) -> f64 {
    scale.iter().fold(0.0, |m, v| f64::max(m, f64::from(v.abs())))
}

impl World {
    /// The first thing that `did` made larger than a thing may be here, on the way from this state to `after`, and that limit in
    /// metres. It costs what the edit touched, and all below what it scaled or hung elsewhere.
    pub(crate) fn outgrows(&self, after: &World, did: &Footprint) -> Option<(ObjectId, u32)> {
        let limit = after.largest_reach().filter(|_| self.in_parts())?;
        let highest = highest(limit);
        let found = self.store.unrecorded(|| {
            let (was, is) = (self.places(), after.places());
            let scale = |s: &SimStore, x| s.get::<Transform>(x).map(|t| t.scale);
            let written = did.rows.iter().filter(|r| r.1 == ComponentId::TRANSFORM).map(|r| r.0);
            let scaled = written.filter(|&x| scale(&self.store, x) != scale(&after.store, x));
            let along: BTreeSet<ObjectId> = scaled.chain(did.reparented.iter().map(|r| r.0)).collect();
            let mut all = did.changed();
            all.extend(after.with_below(along));
            let things: BTreeSet<ObjectId> = all.into_iter().filter_map(|x| is.home(x)?.thing).collect();
            things.into_iter().find(|&t| {
                // Of one with parts that aren't here: how large the whole of it was. Of one that was a part: itself.
                let had = was.level_here(t).max(self.alone.get(&t).copied()).max(was.reach(t));
                is.level_here(t).is_some_and(|now| now > highest && had.is_none_or(|had| now > had))
                    // What comes back is as large as it was.
                    && !(had.is_none() && (self.tombstones.get(&t).is_some() || did.brought.contains(&t)))
                    && !is_sun(&after.store, t)
            })
        });
        found.map(|t| (t, limit))
    }

    /// What a script's step needs to know of sizes, taken as it starts; `None` where a thing may have any.
    pub(crate) fn sizes_for_scripts(&self) -> Option<Sizes> {
        let largest = self.largest_reach().filter(|_| self.in_parts())?;
        Some(Sizes { start: self.store.clone(), largest })
    }
}

/// [`World::sizes_for_scripts`].
pub(crate) struct Sizes {
    start: SimStore,
    largest: u32,
}

impl Sizes {
    /// The largest reach there may be, if with this `Transform` row `x`, or something below it, would reach farther than that by
    /// its scale alone. Not for what the step itself made, or one that doesn't grow.
    pub(crate) fn scaled_past(&self, x: ObjectId, row: &[u8]) -> Option<u32> {
        let s = &self.start;
        let (was, now) = (s.get::<Transform>(x)?, read_pod::<Transform>(row)?);
        let by = most(now.scale) / most(was.scale);
        if by <= 1.0 {
            return None;
        }
        let highest = highest(self.largest);
        let at = s.world_transform(x)?;
        let past = |y: ObjectId| {
            let Some(here) = s.world_transform(y) else { return false };
            // Of the same thing: how far it is from `x`, too.
            let away = if thing_of(s, y) == thing_of(s, x) { (here.pos - at.pos).length() } else { 0.0 };
            let radius = own_radius(s.get::<Collider>(y), s.get::<Renderer>(y)) * most(here.scale);
            level_of((away + radius) * by).is_some_and(|l| l > highest)
        };
        s.subtree(x).into_iter().any(past).then_some(self.largest)
    }
}
