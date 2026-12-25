//! (Regions: every player holds the whole domain) How a guess ends that is one only because it went by a copy
//! ([`pe_world::leans`]): a box that came against something of which this machine had only how it was.
//!
//! - **Somebody has it for real:** they say so as soon as they see that it is a guess here, as with any guess ([`super::telling`]). It goes in as of their frame.
//! - **Nobody has:** then the version of one of those who guess it counts, and everybody works out the same whose ([`pe_seams::Stating::is_ours_to_say`]). There
//!   it is no guess any more from a frame on, and the others are told it as something that somebody has for real.
//! - **Not before everybody who could know better has had their say** ([`World::is_all_said`]).
//!
//! It ends in the frame that is stepped next: nothing is stepped again for it. It is kept beside the entries like what arrives ([`super::cells`]), so after a
//! roll-back it ends at the same frame again, unless it went by something else by then.

use std::sync::RwLock;

use pe_world::World;
use pe_world::leans::LeansOn;

use super::*;

/// By the frame at whose start they are none any more: what they leaned on then. One list for the live line and all copies that step beside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Ended(Arc<RwLock<BTreeMap<Frame, BTreeMap<ObjectId, LeansOn>>>>);

impl Ended {
    pub(super) fn forget_below(&self, f: Frame) {
        let mut all = self.0.write().unwrap_or_else(|e| e.into_inner());
        if all.first_key_value().is_some_and(|(at, _)| *at < f) {
            *all = all.split_off(&f);
        }
    }

    fn at(&self, f: Frame) -> BTreeMap<ObjectId, LeansOn> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(&f).cloned().unwrap_or_default()
    }

    fn add(&self, f: Frame, all: impl IntoIterator<Item = (ObjectId, LeansOn)>) {
        self.0.write().unwrap_or_else(|e| e.into_inner()).entry(f).or_default().extend(all);
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// [`pe_seams::Tells::ends_guesses`].
    pub fn end_guesses(&mut self, all: &[(Frame, ObjectId, Frame)]) -> Vec<ObjectId> {
        let now = self.frame;
        // While frames are stepped again, what it leans on may be something else in a moment.
        if self.frame < self.reached || self.steps_again() {
            return Vec::new();
        }
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        // From the last frame on the others look anew whose it is.
        let mine = all.iter().filter(|(_, _, before)| now < *before);
        let ends: Vec<(ObjectId, LeansOn)> = mine
            .filter_map(|(at, x, _)| Some((*x, w.leans(*x).filter(|on| on.last() < *at && w.is_all_said(on, &me))?)))
            .map(|(x, on)| (x, on.clone()))
            .collect();
        if ends.is_empty() {
            return Vec::new();
        }
        let ids = ends.iter().map(|(x, _)| *x).collect();
        self.cells.arrivals.ended().add(now, ends);
        self.begin_again_at(now);
        ids
    }

    /// At the start of `f`: what ends there as a guess. Whether there was any.
    pub(super) fn guesses_end(&mut self, f: Frame) -> bool {
        let all = self.cells.arrivals.ended().at(f);
        if all.is_empty() {
            return false;
        }
        let Some(w) = self.world.part_world_mut() else { return false };
        let ends = |w: &World, x: &ObjectId, was: &LeansOn| w.leans(*x).is_some_and(|on| on.is_within(was));
        let ids: Vec<ObjectId> = all.iter().filter(|(x, was)| ends(w, x, was)).map(|(x, _)| *x).collect();
        if ids.is_empty() {
            return false;
        }
        w.are_certain(ids);
        w.follow_open();
        true
    }
}
