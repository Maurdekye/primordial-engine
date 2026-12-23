//! A physics world that stands by for the next copy (Isolation Invariance). A re-run's job, or a hold of a state for a
//! joining player, steps a copy of an older state on its own thread. Built anew, the copy cost the whole world. Here the
//! last copy's world is kept once it isn't needed any more, or, after a swap, the live world the job's took the place of.
//! The next copy takes it to its base as a rollback does: what rested since stays where it is.
//!
//! - **One world stands by at most,** beside the live one. A second copy at the same time builds its own.
//! - **Only a world of the live one's registry and settings** goes on: any other is freed, on the copy's thread.
//! - **A world whose restore was refused, or with bodies parked, or with its logs on,** isn't kept.
//! - **A few of its resting bodies are compared with their saved images first,** going round
//!   ([`PhysicsWorld::check_resting`]): a write that marked nothing would otherwise go from copy to copy and into the live
//!   line, where a world built anew had none of it. One that differs is a fault, and the world isn't kept.

use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

use pe_physics::RegistrySnapshot;

use super::*;

#[derive(Default)]
struct Slot {
    world: Mutex<Option<Box<(PhysicsWorld, hands::Passes)>>>,
    /// How many copies took the world that stood by, how many built theirs, and the bodies put back in the former.
    taken: AtomicU64,
    built: AtomicU64,
    put_back: AtomicU64,
    checked: Mutex<Checked>,
}

/// What the checks of worlds that were to stand by found since [`Spare::take_check`].
#[derive(Clone, Copy, Default)]
pub(super) struct Checked {
    /// The body the next check goes on after.
    after: Option<ObjectId>,
    /// The bodies compared, and the wrong ones with the grouped saves that world had refused.
    pub(super) resting: (u64, u64),
    /// The entries of its hash trees compared, and the rows of copies that step ([`Spare::note_rows`]), and the wrong ones.
    pub(super) leaves: (u64, u64),
}

/// How many resting bodies are compared before a world stands by.
const COMPARED: usize = 32;

/// The live replica's and its copies' shared place for it.
#[derive(Clone, Default)]
pub(super) struct Spare(Arc<Slot>);

impl Spare {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Box<(PhysicsWorld, hands::Passes)>>> {
        self.0.world.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `physics` stands by from now on, with what the passes over its bodies found. Given back, for the caller to free,
    /// where one does already or it can't go on.
    pub(super) fn put(&self, mut physics: PhysicsWorld, passes: hands::Passes) -> Option<PhysicsWorld> {
        let logs = physics.couplings_on() || physics.raw().moves.is_some();
        if physics.is_poisoned() || physics.parked().is_some() || logs {
            return Some(physics);
        }
        let after = self.checked().after;
        let Ok(found) = physics.check_resting(after, COMPARED) else { return Some(physics) };
        {
            let mut to = self.checked();
            to.after = found.next;
            to.resting.0 += found.compared as u64;
            to.resting.1 += found.wrong.len() as u64 + u64::from(found.refused_saves);
            to.leaves.0 += found.leaves as u64;
            to.leaves.1 += found.wrong_leaves as u64;
        }
        // Only a wrong body is in the world itself. A refused save was saved whole and right instead, and a wrong entry was in
        // the hash trees kept with its saved states, which are made anew from then on.
        if !found.wrong.is_empty() {
            return Some(physics);
        }
        let mut slot = self.slot();
        if slot.is_some() {
            return Some(physics);
        }
        *slot = Some(Box::new((physics, passes)));
        None
    }

    fn checked(&self) -> std::sync::MutexGuard<'_, Checked> {
        self.0.checked.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A copy compared this many of the rows its scripts read, and found this many wrong.
    pub(super) fn note_rows(&self, compared: u64, wrong: u64) {
        let mut to = self.checked();
        to.leaves.0 += compared;
        to.leaves.1 += wrong;
    }

    /// What the checks before a world stood by found since this was last asked.
    pub(super) fn take_check(&self) -> Checked {
        let mut of = self.checked();
        let found = *of;
        *of = Checked { after: found.after, ..Checked::default() };
        found
    }

    /// A world at `key`, saved against `registry`: the one that stands by, or one built anew.
    pub(super) fn at(
        &self,
        config: PhysicsConfig,
        key: &Keyframe,
        registry: &RegistrySnapshot,
    ) -> Option<(PhysicsWorld, hands::Passes)> {
        // The lock goes before anything is freed or restored.
        let stood = self.slot().take();
        let fits = |p: &PhysicsWorld| {
            p.shares_registry(registry) && PhysicsConfig { workers: config.workers, ..*p.config() } == config
        };
        if let Some((mut physics, passes)) = stood.map(|b| *b).filter(|(p, _)| fits(p)) {
            physics.set_workers(config.workers);
            if physics.restore_keyframe(key).is_ok() {
                self.0.taken.fetch_add(1, Ordering::Relaxed);
                self.0.put_back.fetch_add(physics.last_restore().put_back as u64, Ordering::Relaxed);
                return Some((physics, passes));
            }
        }
        self.0.built.fetch_add(1, Ordering::Relaxed);
        Some((PhysicsWorld::from_keyframe_with(config, key, registry).ok()?, hands::Passes::default()))
    }

    /// The world that stands by, taken away.
    #[cfg(test)]
    pub(super) fn take(&self) -> Option<PhysicsWorld> {
        self.slot().take().map(|b| b.0)
    }

    /// How many copies took the world that stood by, how many built theirs, and the bodies put back in the former.
    #[cfg(test)]
    pub(super) fn counts(&self) -> (u64, u64, u64) {
        let of = |n: &AtomicU64| n.load(Ordering::Relaxed);
        (of(&self.0.taken), of(&self.0.built), of(&self.0.put_back))
    }
}
