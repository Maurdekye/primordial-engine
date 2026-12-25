//! A check that goes round during play, in released games too ([`World::check_kept`]): does what a world keeps beside its
//! rows, to find them without going over all, still agree with them? None of it is state, but a wrong one would be copied
//! into every state after it and show only once two players got different results.

use std::sync::Arc;

use pe_core::ObjectId;
use pe_sim::ComponentId;

use crate::stones;
use crate::world::World;

/// Where the check is. Local: never part of a world.
#[derive(Clone, Debug, Default)]
pub struct KeptRound {
    after: ObjectId,
    stones: stones::Round,
}

impl World {
    /// Looks at the next `most` objects and the next `most` tombstones after where `round` stands: is an object among the
    /// roots exactly if it has no parent, does it stand in its parent's list where its row says, do the ways of finding its
    /// per-player rows and a tombstone lead to them? Adds what the grab search compared since the last call
    /// ([`crate::near`]). How many it compared, and how many differences it found: any is a fault, and is put right for this
    /// state and those that come of it.
    ///
    /// Being called once in each new frame, it also makes the grab search's grid in a game's first one, and has it followed
    /// in the background ([`crate::near`]).
    /// From the second on it costs the same however large the world is.
    pub fn check_kept(&mut self, round: &mut KeptRound, most: usize) -> (u64, u64) {
        let next: Vec<ObjectId> = self.store.ids_after(ComponentId::NODE, round.after).take(most).collect();
        round.after = next.last().copied().filter(|_| next.len() == most).unwrap_or(ObjectId::NONE);
        let (compared, mut wrong) = (next.len() as u64, 0);
        for id in next {
            wrong += u64::from(!self.store.check_links(id));
            if !self.per_player.fits(id) {
                wrong += 1;
                Arc::make_mut(&mut self.per_player).name_anew(id);
            }
        }
        let (stones, off) = round.stones.step(&self.tombstones, most);
        if off > 0 {
            self.tombstones = Arc::new(self.tombstones.made_anew());
        }
        self.near.build(self);
        self.near.renew(self);
        let (spheres, far) = self.near.counted();
        (compared + stones + spheres, wrong + off + far)
    }
}
