// Port of solver_set.h and the solver set logic from solver_set.c. The wake, sleep, and
// transfer logic live in submodules that follow solver_set.c's function order.
//
// SPDX-FileCopyrightText: 2025 Erin Catto
// SPDX-License-Identifier: MIT

mod sleep;
mod stand;
pub(crate) use stand::put_marks;
mod transfer;
mod wake;

pub use sleep::try_sleep_island;
pub(crate) use sleep::park_island;
pub use stand::{
    contact_when_stopped, joint_when_stopped, marked_when_stopped, set_when_stopped, stand_still, standing_sets, stands,
    state_when_stopped, take_went_on, Stood,
};
pub use transfer::{merge_solver_sets, transfer_body, transfer_joint};
pub use wake::wake_solver_set;
pub(crate) use wake::{unpark_solver_set, SavedColors};

use crate::body::{BodySim, BodyState};
use crate::core::NULL_INDEX;
use crate::island::IslandSim;
use crate::joint::JointSim;
use crate::world::World;

/// Static set for static bodies and joints between static bodies. (b3_staticSet)
pub const STATIC_SET: i32 = 0;
/// Disabled set for disabled bodies and their joints. (b3_disabledSet)
pub const DISABLED_SET: i32 = 1;
/// Awake set for awake bodies with body states. (b3_awakeSet)
pub const AWAKE_SET: i32 = 2;
/// Index of the first sleeping set. (b3_firstSleepingSet)
pub const FIRST_SLEEPING_SET: i32 = 3;

/// Solver set data for contiguous storage of sims.
///
/// Sets used:
/// - static set for all static bodies and joints between static bodies
/// - active set for all active bodies with body states (no contacts or joints)
/// - disabled set for disabled bodies and their joints
/// - all further sets are sleeping island sets along with their contacts and joints
///
/// Purpose: high memory locality.
/// <https://www.youtube.com/watch?v=nZNd5FjSquk> (b3SolverSet)
#[derive(Debug, Clone, Default)]
pub struct SolverSet {
    /// Body array. Empty for unused set.
    pub body_sims: Vec<BodySim>,

    /// Body state only exists for active set
    /// (Primordial Engine fork: and for a set that stands still, `stand.rs`.)
    pub body_states: Vec<BodyState>,

    /// Sleeping/disabled joints. Empty for static/active set.
    pub joint_sims: Vec<JointSim>,

    /// All contacts for sleeping sets; non-touching contacts for the awake set.
    /// Empty for static and disabled sets. (C: b3Array(int) contactIndices)
    pub contact_indices: Vec<i32>,

    /// Awake set has an array of islands. Sleeping sets normally have a single
    /// island; joints between sleeping sets cause merges with multiple islands.
    /// Static and disabled sets have no islands.
    pub island_sims: Vec<IslandSim>,

    /// Aligns with World::solver_set_id_pool.
    pub set_index: i32,

    /// Primordial Engine fork (re-solve step 4, E10): for a sleeping set, the `World::step_index` at which
    /// `try_sleep_island` made it. A woken island that falls asleep again gets a new set, so a body whose set's stamp
    /// is at most `k` has slept, unstepped, since step `k`. 0 for a set a snapshot restore made; pe-physics sets it
    /// below a grouped keyframe's step after reassembling one. Local: in no image or hash, and no step reads it.
    pub slept_at: u64,
}

impl SolverSet {
    /// Empty set marked free. (slot after destroy)
    pub fn free_slot() -> SolverSet {
        SolverSet {
            set_index: NULL_INDEX,
            ..Default::default()
        }
    }
}

/// Primordial Engine fork: stamps a sleeping set ([`SolverSet::slept_at`]), a new one or anew, and keeps the order of
/// the stamps (`World::sleep_order`). The only place that writes either, with [`destroy_solver_set`] and
/// [`order_sleeping_sets`].
pub fn set_slept_at(world: &mut World, set_index: i32, step: u64) {
    debug_assert!(set_index >= FIRST_SLEEPING_SET);
    let set = &mut world.solver_sets[set_index as usize];
    world.sleep_order.remove(&(set.slept_at, set_index));
    set.slept_at = step;
    world.sleep_order.insert((step, set_index));
}

/// Primordial Engine fork: the order of the stamps from the sets as they are, after they were all replaced (a snapshot
/// restore, or every stamp written at once).
pub fn order_sleeping_sets(world: &mut World) {
    world.sleep_order = (world.solver_sets.iter().enumerate().skip(FIRST_SLEEPING_SET as usize))
        .filter(|(_, s)| s.set_index != NULL_INDEX)
        .map(|(i, s)| (s.slept_at, i as i32))
        .collect();
}

/// Primordial Engine fork: the sleeping sets stamped at `step` or later ([`SolverSet::slept_at`]), by stamp, then by set.
/// Costs what it gives, not what sleeps.
pub fn sets_slept_since(world: &World, step: u64) -> impl Iterator<Item = i32> + '_ {
    world.sleep_order.range((step, i32::MIN)..).map(|&(_, set)| set)
}

/// (b3DestroySolverSet)
pub fn destroy_solver_set(world: &mut World, set_index: i32) {
    let set = &mut world.solver_sets[set_index as usize];
    world.sleep_order.remove(&(set.slept_at, set_index));
    *set = SolverSet::default();
    set.set_index = NULL_INDEX;
    if !world.stood.is_empty() {
        world.stood.remove(&set_index);
    }
    world.solver_set_id_pool.free_id(set_index);
}
