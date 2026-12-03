//! Re-solve step 4, L4 piece 3: the masked job's dry run (@engine-architect's rulings on the L4 plan and the seeds).
//!
//! With [`crate::ReplicaConfig::masked_jobs`] on, a re-run job is handed, at its start, what a masked job would read
//! (it reads no live state after): K's keyframe, the live history's keyframe at K (its group digests), P0's keyframe
//! (the ring's newest), the replaced history's applied entries over K..P0 ([`crate::replica::LiveEntryLog`]), and the
//! seeds the live thread can name from the entries alone: the bodies the removed entries touched in the replaced
//! history, and the bodies the added entries declare ([`crate::world::WorldModel::declared_touches`]).
//!
//! On the job's thread it then decides as a masked job would, changing nothing, while the job still re-steps the whole
//! world from K as v0.1.3 does:
//! - **(b)**, the seeds' rule: groups whose digest at K differs between the base and the live history, plus the
//!   removed entries' old touches, plus the added entries' declared touches, closed over K's groups and P0's couplings
//!   ([`pe_physics::PhysicsWorld::reach_of`]);
//! - **(a)**, the same without the declared touches;
//! - **hindsight**, once the copy has stepped past P0: the digest seeds plus every body an entry touched, in either
//!   history, where the two histories' records differ (the copy's own entry log against the handed one), and which
//!   bodies that reach holds and (b)'s doesn't, each with the first frame and entry that touched it.
//!
//! A decision that can't be taken names why ([`Decided::Whole`]): no grouped keyframe at K, none at P0, the live log
//! not covering K..P0, no live keyframe at K for the digests, or a refused world.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_physics::{Keyframe, PhysicsConfig, PhysicsWorld, ReachDecision, RegistrySnapshot};
use pe_seams::{EntryRef, Frame, ObjectId};

use crate::replica::LiveEntryLog;

/// The reach's share of K's awake bodies above which a masked job runs whole (L4 design 1.5).
pub const WHOLE_ABOVE: f64 = 0.85;

/// What the live thread hands a job at its start ([module docs](self)).
#[derive(Clone)]
pub(crate) struct DryIn {
    pub k: Frame,
    pub p0: Frame,
    /// K's keyframe as a masked job restores it (the base's grouped image), the live history's at K, and P0's.
    pub key_k: Option<Arc<Keyframe>>,
    pub live_k: Option<Arc<Keyframe>>,
    pub key_p0: Option<Arc<Keyframe>>,
    pub registry: Arc<RegistrySnapshot>,
    pub config: PhysicsConfig,
    /// The replaced history's applied entries over K..P0, when the live log covers them.
    pub old: Option<Arc<LiveEntryLog>>,
    /// The removed entries' old touches, and the added entries' declared ones.
    pub removed: BTreeSet<ObjectId>,
    pub declared: BTreeSet<ObjectId>,
}

/// One decision, summarized for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decided {
    /// No masked job: why.
    Whole(&'static str),
    /// The closed reach's awake members passed [`WHOLE_ABOVE`] of K's.
    TooLarge { awake: usize, awake_reached: usize, reach: usize },
    /// K's groups it takes, its closed bodies, and K's awake bodies and the reach's.
    Reach { groups: usize, bodies: usize, awake: usize, awake_reached: usize },
}

/// A job's dry run ([module docs](self)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DryReport {
    pub k: Frame,
    pub p0: Frame,
    pub b: Decided,
    pub a: Decided,
    /// `None` until the copy passes P0 (a job that ends below it never decides in hindsight).
    pub hindsight: Option<Decided>,
    /// Bodies the hindsight reach holds and (b)'s doesn't, each with the first frame and entry that touched it (none
    /// for a body the closure brought).
    pub missed: Vec<(ObjectId, Option<(Frame, EntryRef)>)>,
    /// The seeds by source: digest-differing groups' members, removed entries' touches, added entries' declared ones.
    pub digest_seeds: usize,
    pub removed_seeds: usize,
    pub declared_seeds: usize,
}

/// A running dry run: started on the job's thread with the copy at K, decided in hindsight past P0.
pub(crate) struct Dry {
    input: DryIn,
    p0_world: Option<PhysicsWorld>,
    digest: Option<BTreeSet<ObjectId>>,
    reach_b: BTreeSet<ObjectId>,
    report: DryReport,
    done: bool,
    taken: bool,
}

impl Dry {
    /// At the job's start: `base` is the copy's physics at K, before any step.
    pub fn start(input: DryIn, base: &PhysicsWorld) -> Dry {
        let p0_world = input
            .key_p0
            .as_deref()
            .and_then(|key| PhysicsWorld::from_keyframe_with(input.config, key, &input.registry).ok());
        let digest = input.live_k.as_deref().and_then(|live| digest_seeds(base, live, &input));
        let why = whole_reason(&input, p0_world.is_some(), digest.is_some());
        let (b, reach_b, a) = match (why, &p0_world, &digest, input.key_k.as_deref()) {
            (None, Some(w), Some(d), Some(key)) => {
                let a_seeds: BTreeSet<ObjectId> = d.union(&input.removed).copied().collect();
                let b_seeds: BTreeSet<ObjectId> = a_seeds.union(&input.declared).copied().collect();
                let (b, reach_b) = decide(w, key, &b_seeds);
                (b, reach_b, decide(w, key, &a_seeds).0)
            }
            (why, ..) => {
                let why = why.unwrap_or("refused");
                (Decided::Whole(why), BTreeSet::new(), Decided::Whole(why))
            }
        };
        let report = DryReport {
            k: input.k,
            p0: input.p0,
            b,
            a,
            hindsight: None,
            missed: Vec::new(),
            digest_seeds: digest.as_ref().map_or(0, BTreeSet::len),
            removed_seeds: input.removed.len(),
            declared_seeds: input.declared.len(),
        };
        Dry { input, p0_world, digest, reach_b, report, done: false, taken: false }
    }

    /// The copy reached `frame` with its own entry log `log`: past P0, the hindsight decision, once.
    pub fn reached(&mut self, frame: Frame, log: Option<&LiveEntryLog>) {
        if self.done || frame < self.input.p0 {
            return;
        }
        self.done = true;
        let (Some(w), Some(d), Some(key), Some(old), Some(log)) =
            (&self.p0_world, &self.digest, self.input.key_k.as_deref(), self.input.old.as_deref(), log)
        else {
            self.report.hindsight = Some(match &self.report.b {
                Decided::Whole(why) => Decided::Whole(why),
                _ => Decided::Whole("no_copy_log"),
            });
            return;
        };
        let mut first: BTreeMap<ObjectId, (Frame, EntryRef)> = BTreeMap::new();
        for f in (self.input.k.0..self.input.p0.0).map(Frame) {
            let (live, re) = (old.at(f), log.at(f));
            for x in live.iter().filter(|x| !re.contains(x)).chain(re.iter().filter(|x| !live.contains(x))) {
                for &t in &x.touched {
                    first.entry(t).or_insert((f, x.entry));
                }
            }
        }
        let seeds: BTreeSet<ObjectId> = d.iter().copied().chain(first.keys().copied()).collect();
        let (h, reach_h) = decide(w, key, &seeds);
        self.report.missed = reach_h.difference(&self.reach_b).map(|&body| (body, first.get(&body).copied())).collect();
        self.report.hindsight = Some(h);
    }

    /// The report, once, after the hindsight decision.
    pub fn take(&mut self) -> Option<DryReport> {
        if self.done && !self.taken {
            self.taken = true;
            return Some(self.report.clone());
        }
        None
    }
}

/// Why no masked job could be decided: the first missing piece.
fn whole_reason(input: &DryIn, p0_world: bool, digest: bool) -> Option<&'static str> {
    if !input.key_k.as_deref().is_some_and(|k| matches!(k, Keyframe::Grouped(_))) {
        return Some("no_grouped_key_at_k");
    }
    if input.key_p0.is_none() {
        return Some("no_key_at_p0");
    }
    if input.old.is_none() {
        return Some("log_short");
    }
    if input.live_k.is_none() {
        return Some("no_live_key_at_k");
    }
    if !p0_world || !digest {
        return Some("refused");
    }
    None
}

/// The members of every group whose digest at K differs between the base (`base`, the copy at K) and the live
/// history (`live`, its keyframe at K), on either side. `None` if a world refuses.
fn digest_seeds(base: &PhysicsWorld, live: &Keyframe, input: &DryIn) -> Option<BTreeSet<ObjectId>> {
    let live = PhysicsWorld::from_keyframe_with(input.config, live, &input.registry).ok()?;
    let (ours, theirs) = (base.group_digests().ok()?, live.group_digests().ok()?);
    let key = |g: &pe_physics::GroupDigest| (g.members.clone(), g.hash);
    let (a, b): (BTreeSet<_>, BTreeSet<_>) = (ours.iter().map(key).collect(), theirs.iter().map(key).collect());
    Some(a.symmetric_difference(&b).flat_map(|(members, _)| members.iter().copied()).collect())
}

/// One decision on `world` (at P0) for K's keyframe `key` and `seeds`, and the closed reach's bodies.
fn decide(world: &PhysicsWorld, key: &Keyframe, seeds: &BTreeSet<ObjectId>) -> (Decided, BTreeSet<ObjectId>) {
    let seeds: Vec<ObjectId> = seeds.iter().copied().collect();
    match world.reach_of(key, &seeds, WHOLE_ABOVE) {
        Ok(ReachDecision::WholeKeyframe) => (Decided::Whole("no_grouped_key_at_k"), BTreeSet::new()),
        Ok(ReachDecision::TooLarge { awake, awake_reached, reach }) => {
            (Decided::TooLarge { awake, awake_reached, reach }, BTreeSet::new())
        }
        Ok(ReachDecision::Reach { leasts, reach, awake, awake_reached }) => {
            (Decided::Reach { groups: leasts.len(), bodies: reach.len(), awake, awake_reached }, reach)
        }
        Err(_) => (Decided::Whole("refused"), BTreeSet::new()),
    }
}
