//! The replica (seam S2) over a [`WorldModel`] and pe-physics: one frame (replica.md 3), rollback (4), roots at cuts
//! (5), finalize and rung 1 (6.1, 8), within a budget of simulated time per call (S2 v1.1). (F6's cut retirement,
//! 2026-12-17: the trait's cut calls went, `finalize`, rung 1's replay and the import at a cut among them; where the
//! text below names them, it describes them as they were.)
//!
//! **The live history** runs from the floor (the time floor, replica.md 14.2, or frame 0) to `frame`, the next frame to
//! step. Nothing below the floor changes again, except that rung 1 rebuilds the history from `Cv`. `reached` is the
//! newest frame the live history has been at: after a rollback, the frames up to it are re-simulated, and the next
//! view waits until they are (S2 v1.10).
//!
//! **Roots.** At every cut-grid frame (multiples of the cut interval in frames) the replica writes the physics rows and
//! takes the root, live or re-simulated. It keeps those roots from the floor to the present, with the ids of the
//! entries each frame stepped. A set's root (`root_of_set`) re-steps from the newest keyframe at or before the first
//! frame whose live entries are not exactly the set's (its frame itself when they all are), through the same frame
//! function as the live history, and puts the live state back. It holds nothing (each root `root_at_cut` gave out was
//! held until its cut was final, gone with F6's cut retirement, 2026-12-17); the floor's and `Cv`'s stay held.
//!
//! **Resuming from a held root** (replica.md 5.3, was O13): a vote's re-step started from my root held at an earlier
//! voted cut, about one cut interval back, not from a first difference pinned near the floor (gone with F6's cut
//! retirement, 2026-12-17).
//!
//! **A cut the live history matches** (replica.md 5.4). When every frame from the base to the cut stepped exactly the
//! cut's entries, the live step already took my root at the cut's frame, from the same state: a set's root
//! (`root_of_set`) takes it from there, with no restore, re-step or hash, unless my own predicted code commit ran at
//! or below the cut (the live history then runs its preview, which a re-step never does; C4). Its snapshot is the one
//! already held for that root, or a re-step's, which serializes the physics transfer there and takes the
//! `physics_global` its own root hashed. `ReplicaConfig::reuse_live` off restores the old paths, for tests that compare
//! the two.
//!
//! **Bounded work.** Each call steps at most the budget's frames (never fewer than two). A rollback or a
//! re-simulation that does not fit resumes on the next call; the results never depend on the split. One step is not
//! budgeted yet (@design-reviewer's Lows on 3d13ff88): the set root's re-step (`root_of_set`'s) off the live history,
//! from the first frame whose entries differ from the set's to its frame: at most the distance from the floor to it,
//! normally one or two cut intervals. (Rung 1's replay and its check of `Cv`, the other, went with F6's cut
//! retirement, 2026-12-17.)
//!
//! **Entries S3 no longer keeps (S3 v1.2).** Rung 1's replay re-stepped from `Cv`, which could be older than the
//! floor, and read those frames' entries from the source too; `finalize` moved `Cv` and the floor and told the source
//! both (its retention call; all gone with F6's cut retirement, 2026-12-17: the floor moves by time). S3 never trims
//! at or above the floor except by its time cap, and below the floor it keeps from `Cv` on unless the time cap or its
//! byte cap trimmed past it. Each case of a trimmed frame (`entries_at` answers `None`) is handled once, never by
//! stepping it empty:
//! - **Before a replay** (as it was): a cap trimmed past `Cv`, so the replay answered `NotKept` before restoring
//!   anything, and the ladder went to rung 2.
//! - **During a replay, below the floor** (as it was): the byte cap trimmed since the replay began. The replay was
//!   abandoned and answered `NotKept` when asked again, with no fault; the live state went back to the floor's
//!   snapshot and re-simulated from there, so the member kept simulating while rung 2 went ahead (@design-reviewer).
//! - **At or above the floor, met by `advance`:** only a replica more than the time cap behind, or an S3 fault,
//!   meets one. The live history stops there, with one fault per stop, and the view keeps the last state it
//!   published. A root at any cut past that frame answers `Damaged` ([`ReplicaImpl::root_of_cut`]), as `finalize`
//!   did, so rung 2 is due at once. (Rung 1's replay stopped there too, until F6's cut retirement.)
//! - **At or above the floor, needed for a root:** a root needs every frame from the floor to the cut's frame, to
//!   compare with the live history and to re-step. When one of them is trimmed, the root answers as for a stop
//!   (`root_at_cut` and `finalize` did, until F6's cut retirement), with one fault per such frame, not one per call
//!   (@chunks-reviewer's Medium on 3d8e9442, option (a) by @coordinator-opus).
//!
//! **The d1 rule is S3's.** Roots and replays never answer "missing entries": a cut may cover void
//! entries that `entries_at` leaves out, so the replica cannot count them (@coordinator-opus).
//!
//! **Rung 2 and joining** (now [`Replica::import_signed`], 6.2; S2 v1.2 round 3): the import is checked whole
//! before the live state changes, then the live state is the imported one at the cut's frame, in a new physics
//! world, and re-simulates to the present through the replay. pe-physics restores a transfer only into a new world,
//! whose images are not the old world's, so the ring starts again at the cut, and until the floor reaches the cut the
//! replica keeps no history below it (`base_frame`): there, roots answer `Damaged` (rung 2 again), changes are
//! faults, and no replay starts from an older `Cv`.
//!
//! **Logic stages** (3, steps 3 and 8; crate::logic): `LogicPrePhysics` after the entries and `LogicPostPhysics` after
//! the write-back, through the runner the replica is given. Without one it refuses to step a world with scripts.
//!
//! **Not yet here** (replica.md 11): vote holds for a version whose module this machine lacks
//! (8.2), and the view's effects beyond the scripts' (7).

use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use pe_physics::{
    BodyDigest, GROUPED_MIN_RESTING, GroupedCounts, Keyframe, PhysicsConfig, PhysicsError, PhysicsWorld, PileRefusal,
    PileRows, Pose, Transfer, WorldImage,
};
use pe_seams::{
    Activation, ActivationKey, Advance, ChainHead, ChainId, Cut, CutImport, CutRef, DomainId, Effect, EffectCause,
    EffectKey, EffectKind, EntryRef, EntrySource, Frame, FrameClock, FrameView, Hash, Health, Hit, HoldAt, HostTime,
    ImportError, Lacking, MadeState, MemberKey, ObjectId, Offset, Outcome, PhysicsImage, Pos, Replica, RigTransform,
    RootError, RunnerIdentity, SigPoint, SignedEntry, SimRate, Stage, StartOverRefused, StateMakings, StateToSave,
    StepRecord, Tree, ViewCounters, ViewFlags, ViewObject, ViewObjects, frames_ceil, set_digest,
};
use pe_world::RowsOf;

use crate::bodies;
use crate::costs::{self, CostProbe, PhysicsReads, StepCost};
use crate::hands;
use crate::logic::{ScriptCounts, ScriptEvent, ScriptRunner, event_kind};
use crate::physics_shadow::{PhysicsShadow, ShadowRecord};
use crate::players;
use crate::reach_probe::{self, ReachProbe};
use crate::rerun::{Job, RerunCounts, RerunDone};
use crate::ring::{Policy, Ring};
use crate::runs::{Runs, SeenRuns};
use crate::vector::{Stepped, Vector};
use crate::world::{
    BodyStateRow, HandRow, OwnedTree, PhysicsPart, PhysicsSettings, PlayerRow, SavedBodies, ShapePart, ShapeRow,
    Unbuildable, ViewChanged, WorldModel, apply_order,
};

/// The replica's settings. Only `cut_every` follows from world state (the world's cut interval); the rest are local.
#[derive(Clone)]
pub struct ReplicaConfig {
    /// pe-physics's engine configuration: the worker count, sleep and contact recycling. Its gravity and sub-step count
    /// are never read. Every physics world the replica builds, at its start and at each import, takes the gravity
    /// (and the origin) from the world model's settings and the sub-steps from the rate, so no construction-time copy
    /// of a world setting is kept (world-model.md 6.6; @coordinator-opus).
    pub physics: PhysicsConfig,
    /// The cut interval in frames: roots are taken at its multiples.
    pub cut_every: u64,
    /// How long final cuts' roots stay held for peers' repairs (`T_keep`); at least the last two are kept.
    pub keep_finals: Duration,
    /// (C, v0.1.3) A fixed pause cost for a sliced root's re-step, in frames ([`ReplicaImpl::root_pause_frames`]),
    /// for tests that need it deterministic. `None` measures it.
    pub root_pause_frames: Option<u64>,
    /// (C) A root worked on across calls has this much wall time of each tick (default: a quarter of a frame period),
    /// at the scratch's cost a frame ([`Self::root_frame_cost`]).
    pub root_time: Duration,
    /// (C) A fixed cost a frame of a root's re-step, as a run's budget charges a fixed cost a live frame (one cost
    /// model per run; [`Replica::set_root_cost`]). `None` measures it.
    pub root_frame_cost: Option<Duration>,
    /// (C) A slice of a root's re-step stops once it has stepped this long, counted after its first frame, whatever
    /// frames `advance` left it (default: one frame period, so a slice never holds a tick past a frame). Pacing only:
    /// the root is the same at any ceiling. `None`: no ceiling.
    pub root_slice_wall: Option<Duration>,
    /// The keyframe ring's policy.
    pub policy: Policy,
    /// The shared time base (S5): the view's `sim_time` is its host time of the view's frame. Required, so no replica
    /// publishes a time off that base (@design-reviewer's Low on pe-app slice 2, via @engine-architect).
    pub clock: Arc<dyn FrameClock>,
    /// The local member, whose hands the frame view marks `OWN_HAND` (S5), so the display draws them at the device's
    /// late-latched poses, and whose own code commits the world model predicts (logic.md 6.2a's option (i)). Its votes
    /// and finalize never take the preview: they re-step from a state that never ran it, with no vote hold (C4). `None`
    /// for a replica with no local player (tests, a headless host).
    pub local: Option<MemberKey>,
    /// Whether a root at a cut the live history matches is taken from the live history, and a snapshot's physics hash
    /// from its own root (5.4). Off, every root is re-stepped from a keyframe and every snapshot's physics hashed again:
    /// the same roots and transfers, at more cost. On by default; tests turn it off to compare.
    pub reuse_live: bool,
    /// Whether a re-step skips the root at a cut frame and leaves it to the cut's vote or
    /// finalize, which roots the cut from the keyframe there (E3, re-solve step 2; diverge-eng/resolve-e3-design.md).
    /// The same roots either way. On by default; tests turn it off to compare. In a world with scripts such a cut still
    /// gets what a script reads of each body ([`ReplicaImpl::write_motion`]), as with `skip_unsigned_roots`.
    pub skip_replay_roots: bool,
    /// Whether the live line takes no root at a cut frame that isn't a signature frame
    /// ([`pe_seams::sig_interval`]), first-time steps included. Since the vote's retirement (M2 F6) only signature
    /// frames' roots are signed or compared, and a skipped row write changes no later root (E3), so the others were
    /// taken for nothing: on the 12-21 session's PC, 142 s of a 1,341 s run, about 10.6 ms at every sixth frame. The
    /// same signatures either way. Off by default, for the rows that compare a live history's roots at every cut; every
    /// session turns it on (pe-app's `genesis::replica_config`). It doesn't apply with [`Self::masked_jobs`]: a masked
    /// chase takes P0 and its rows from a rooted cut.
    pub skip_unsigned_roots: bool,
    /// Whether a swap builds the physics world it is handed anew from its transfer, on the simulation thread, and refuses
    /// it if anything differs. It goes over the whole world: on in debug builds, and in long runs
    /// ([`ReplicaImpl::with_handed_check`]; pe-app's `PE_SIG_CHECK=1`).
    pub check_handed: bool,
    /// Re-solve step 4's masked jobs (L4): a re-run job re-steps only the groups a change can reach. Off in the binary
    /// until growth and the laptop runs say otherwise (@engine-architect); on, the live loop keeps each applied entry's
    /// identity, outcome and touched bodies over the job horizon ([`ENTRY_LOG_BYTES`]) for the jobs' seeds.
    /// A masked chase roots only signature frames ([`crate::l4mask`], M2 F6's step 4 fix 1). Under the vote, a masked
    /// job therefore leaves the non-signature cuts in K..P0 to other members, and finality can trail: on only with
    /// F6 or in timing harnesses.
    pub masked_jobs: bool,
    /// With [`ReplicaImpl::with_live_check`]: seconds between the checks of masked rollbacks during play, 2 by default, as
    /// members compare signatures that often. A machine that can't finish one in this time checks less often.
    pub mask_check_s: u64,
    /// With masked jobs: a whole copy steps beside each masked one and every root and P0's state are compared
    /// ([`crate::rerun::MaskReport`]). Tests only (it doubles a job's work).
    pub masked_check: bool,
    /// Keep every ended job's record ([`ReplicaImpl::l4_job_costs`]) and the masked start's probe of the cuts with no
    /// record (`MaskReport::row_missing_why`): a measurement harness's (L4's default-on piece 4). Off, as are both
    /// unless `masked_check` is on, so a shipping session collects nothing it never reads.
    #[doc(hidden)]
    pub job_costs: bool,
    /// With masked jobs: every job is refused at its start as `refuse_all`, before any of `mask_start`'s work, so it
    /// runs whole with the live loop's masked-job logs still on (L4's default-on piece 4's whole runs, compared with
    /// masked ones on the job alone). Measurement only.
    #[doc(hidden)]
    pub masked_refuse_all: bool,
    /// With masked jobs: the ring's tail keyframes a reported change drops above its frame (stale for the live line,
    /// but the replaced history's states) go to the job that change starts, as rewind points (L4 piece 5,
    /// @engine-architect). On by default; tests turn it off for the control.
    pub masked_tail_keys: bool,
    /// Whether each step's stale-body pass runs only when its inputs changed, and its grab pass only over claimed and
    /// held objects (E4, re-solve step 2; [`hands::Passes`]): the same physics calls in the same order either way. On
    /// by default; tests turn it off to compare.
    pub active_passes: bool,
    /// Whether, with `active_passes`, each active pass is checked against the full one beside it, the disagreements
    /// counted in [`ReplicaImpl::active_misses`] (and a debug assertion fails on the first one). It costs the full
    /// passes and more, so it is on by default only in debug builds, where every test that steps a replica runs it.
    pub check_active_passes: bool,
    /// Whether a view's objects are the last view's with only what changed built again (7). The same views either
    /// way. On by default; off, every publication builds every object.
    pub keep_view: bool,
    /// Whether every such list, the corrections found the same way, what differs from the last view, and the body rows
    /// written only where a body may have changed ([`ReplicaImpl::write_motion`]) are compared with ones built anew, and the
    /// first difference panics. For tests: it costs the whole build besides. On by default only in debug builds.
    pub check_kept_view: bool,
    /// (Regions) How much of what comes or goes with its place a view takes ([`crate::arriving`]); `None`: all of it at once.
    pub view_portion: Option<crate::arriving::Portion>,
    /// The final cuts kept for a merge's restore at an old final cut (S7 row 4b, piece 2; [`KeptPolicy`]).
    pub kept: KeptPolicy,
    /// The resting share at or above which a ring keyframe is grouped (E10, L3; [`PhysicsWorld::save_keyframe`]),
    /// [`GROUPED_MIN_RESTING`] by default. The same roots either way; tests set it past 1 for an all-whole ring to
    /// compare.
    pub keyframe_min_resting: f64,
    /// (M2 F1) `N`: the live history records its state's heads at every multiple of `N` rounded to the cut grid
    /// ([`pe_seams::sig_interval`]), for the frame signatures ([`ReplicaImpl::sig_heads`]). pe-agree's `sig_every`, a
    /// world setting.
    pub sig_every: u64,
    /// (Regions, step 3d) The same while everybody has only a part of the world ([`WorldModel::in_parts`]), so members state
    /// their parts more often than they would sign a whole: pe-agree's `state_every`. 0, the default: as `sig_every`.
    pub state_every: u64,
    /// (M2 F6, piece E; replica.md 14.2) D_cap, in frames: how deep an inline rollback may go, so the longest pause a
    /// late entry can cause on the live line. The floor trails the present by `min(D_on, D_cap)`, D_on being the
    /// source's [`EntrySource::on_loop_lag`]; with no D_on (a fresh node, a member alone) by D_cap. An entry stamped
    /// below the floor goes to a re-run instead. 1 s of frames until it is measured on the laptop [I]. Tests set it,
    /// with a source that gives no D_on, for a floor a fixed number of frames behind the present.
    pub on_loop_cap: u64,
    /// (Outcomes floor; @coordinator-opus's ruling on @engine-architect's design, 2026-12-16) How far below its present,
    /// in frames, the replica keeps the outcome it told for each entry ([`pe_seams::agree::OUTCOMES_WINDOW_S`] at the
    /// rate). Below that and below the final frame told, a swap's re-step is told coarsely
    /// ([`pe_seams::UnlistedCorrections`]). `u64::MAX` keeps every outcome (a row's control).
    pub outcomes_window: u64,
}

/// Which final cuts the replica keeps for a merge's restore at an old final cut `Cb` (divergence.md 9.2, "M2's
/// bound": the merge window, within the in-memory history). One is kept every `every` frames at most, when the floor
/// moves onto it; none older than `window` frames behind the floor; and the oldest go first past `max_bytes` of
/// transfers. A restore replays at most `every` frames of final entries from the newest kept cut at or below `Cb`.
///
/// Measured on the M1 ball pit, 200 balls with four members pushing [V, 2026-11-29, release, loaded machine]: a kept
/// cut is its transfer, about 0.38-0.43 MB, plus about 30 KB of world columns it doesn't share with the cut 10 s
/// before (copy-on-write). A copy builds in about 6 ms and replays 10 s of frames in about 1 s. So the default, a cut
/// every 10 s over 600 s, keeps about 60 cuts, about 25 MB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptPolicy {
    /// The fewest frames between two kept cuts (at least 1).
    pub every: u64,
    /// How many frames behind the floor a kept cut stays (`merge_window_s` at the world's rate).
    pub window: u64,
    /// The most transfer bytes kept; the newest kept cut always stays.
    pub max_bytes: usize,
}

impl KeptPolicy {
    /// A cut every 10 s over 600 s (pe-agree's default `merge_window_s`), within 64 MiB.
    pub fn at(rate: SimRate) -> KeptPolicy {
        let hz = u64::from(rate.hz());
        KeptPolicy { every: 10 * hz, window: 600 * hz, max_bytes: 64 << 20 }
    }
}

impl ReplicaConfig {
    /// The defaults at `rate`, with the cut interval agreed with WS-agree (a world setting, 3.5's rule for frames),
    /// on the shared time base `clock`.
    pub fn new(rate: SimRate, cut_interval: Duration, clock: Arc<dyn FrameClock>) -> ReplicaConfig {
        ReplicaConfig {
            physics: PhysicsConfig::engine(),
            cut_every: frames_ceil(cut_interval, rate.hz()).max(1),
            keep_finals: Duration::from_millis(1500),
            root_pause_frames: None,
            root_time: Duration::from_secs_f64(0.25 / f64::from(rate.hz())),
            root_frame_cost: None,
            root_slice_wall: Some(Duration::from_secs_f64(1.0 / f64::from(rate.hz()))),
            policy: Policy::log4(rate.hz()),
            clock,
            local: None,
            reuse_live: true,
            skip_replay_roots: true,
            skip_unsigned_roots: false,
            check_handed: cfg!(debug_assertions),
            masked_jobs: false,
            mask_check_s: 2,
            masked_check: false,
            job_costs: false,
            masked_refuse_all: false,
            masked_tail_keys: true,
            active_passes: true,
            check_active_passes: cfg!(debug_assertions),
            keep_view: true,
            check_kept_view: cfg!(debug_assertions),
            view_portion: Some(crate::arriving::PORTION),
            kept: KeptPolicy::at(rate),
            keyframe_min_resting: GROUPED_MIN_RESTING,
            sig_every: 120,
            state_every: 0,
            on_loop_cap: u64::from(rate.hz()),
            outcomes_window: (pe_seams::agree::OUTCOMES_WINDOW_S * f64::from(rate.hz())).ceil() as u64,
        }
    }
}

/// A whole keyframe of `image` (an import's first state, a fork's): no marks, the physics' step index.
fn whole_key(mut image: WorldImage, physics: &PhysicsWorld) -> Arc<Keyframe> {
    image.forget_marks();
    Arc::new(Keyframe::Whole { image: Arc::new(image), step: physics.raw().step_index })
}

/// The canonical transfer of `physics`, for whoever asks for this state whole. `None` where something stands still because nobody is
/// with it (regions, step 4): no whole copy holds that, and in such a domain places are given one by one ([`walking`]).
fn transfer_of(physics: &PhysicsWorld) -> Result<Option<Bytes>, PhysicsError> {
    match physics.save_transfer() {
        Ok(t) => Ok(Some(Bytes::from(t.to_bytes()))),
        Err(_) if !physics.standing().is_empty() => Ok(None),
        Err(e) => Err(e),
    }
}

/// The bytes of `keys` for the kept policy's cap (L3): each key's own ([`Keyframe::bytes`]: shared groups counted in
/// every key that holds them, an upper bound).
pub(crate) fn capped_bytes<'a>(keys: impl IntoIterator<Item = &'a Keyframe>) -> usize {
    keys.into_iter().map(Keyframe::bytes).sum()
}

/// The bytes `keys` hold, each whole image and group image counted once however many keys share it (the cost
/// probe's ring bytes, L3).
pub(crate) fn unique_bytes<'a>(keys: impl IntoIterator<Item = &'a Keyframe>) -> usize {
    let (mut images, mut groups) = (BTreeMap::new(), BTreeMap::new());
    for k in keys {
        match k {
            Keyframe::Whole { image, .. } => {
                images.insert(Arc::as_ptr(image) as usize, image.world_bytes().len());
            }
            Keyframe::Grouped(g) => {
                for s in g.groups.values() {
                    groups.insert(Arc::as_ptr(s) as usize, s.group().bytes());
                }
            }
        }
    }
    images.values().sum::<usize>() + groups.values().sum::<usize>()
}

/// A keyframe: the world model's snapshot and the physics image of the same instant. The image is shared, not copied,
/// by the ring and the snapshots held for roots. The ring's are E10's keyframes (L3): by
/// group, sharing each untouched group with the keyframe before, or whole ([`PhysicsWorld::save_keyframe`]); the
/// others are whole.
#[derive(Clone)]
struct Key<S> {
    world: S,
    /// What the state stepped ([`Vector`]): its entries stamped below its frame.
    vector: Vector,
    image: Arc<Keyframe>,
    /// The newest grid frame whose `BodyState` rows this world model lacks: a re-step left that frame's root to the
    /// cut's vote (E3), so its rows were never written. `None` once a root wrote them. A step from here that finds
    /// the world scripted writes them first (`catch_up_rows`).
    stale: Option<Frame>,
    /// Saved from a live state a late pose's preview wrote ([`ReplicaImpl::preview_late_poses`]): no cut's state, and
    /// restoring it keeps the live history marked.
    set: bool,
}

impl<S> Key<S> {
    /// Whether a masked job may take this key as a rewind point (L4 piece 5): a cut's state (no preview's) whose world
    /// holds its rows (a joiner's records come from it, and lagging `BodyState` rows would enter the copy with them).
    /// One rule for the keys over [K, P0] and the tail keys a change dropped (@engine-architect's M2).
    fn handed(&self) -> bool {
        !self.set && self.stale.is_none()
    }

    /// Whether this key, saved at `k`, is a settled state, a base or a fork's start with
    /// [`ReplicaConfig::skip_unsigned_roots`]: a cut's state (no preview's) whose rows are written, or are its own
    /// frame's to write from its own physics ([`CopyFrom::build`], a re-step's start, a fork's root). A key stale from
    /// an earlier cut isn't: a script added before its next cut would read that cut's rows, which its physics is past.
    /// Little is lost: the ring keeps the key at that cut as long as this one ([`Ring::depend`]), at most a cut
    /// interval older. (A derived state's slot goes to the first key it gets, here a cut's.)
    fn rows_ready(&self, k: Frame) -> bool {
        !self.set && self.stale.is_none_or(|c| c == k)
    }
}

/// A rewind's restore must reach every joined body (@engine-architect's L1 on piece 5): one left out would join again
/// at the same frame and rewind to the same state, forever. `Err` sends the job whole.
fn reached_with(join: &BTreeSet<ObjectId>, reach: Vec<ObjectId>) -> Result<BTreeSet<ObjectId>, &'static str> {
    let reach: BTreeSet<ObjectId> = reach.into_iter().collect();
    if join.is_subset(&reach) { Ok(reach) } else { Err("join_unreached") }
}

/// What [`ReplicaImpl::step`]'s three parts carry between them for one frame ([`ReplicaImpl::begin_frame`],
/// [`ReplicaImpl::apply_one`], [`ReplicaImpl::finish_frame`]).
pub(crate) struct FrameStep {
    f: Frame,
    resimulated: bool,
    probe: bool,
    reads: Option<PhysicsReads>,
    step_t: Option<std::time::Instant>,
    stage: costs::Stages,
    root_ns: u64,
    scan_ns: u64,
    physics_ns: u64,
    keyframe_ns: u64,
    digest_ns: u64,
    t_entries: Option<std::time::Instant>,
    /// The entries applied, in apply order.
    ids: Vec<EntryRef>,
    /// The same entries as (chain, seq, id), for the state's [`Vector`].
    heads: Vec<Stepped>,
    /// The bodies the local member's own entries interacted with in this frame (3.4).
    mine: Vec<ObjectId>,
    /// Track R's observer (`ReplicaImpl::reach`): on for a live step with an observer, and whether it shadows.
    observe: bool,
    shadowing: bool,
    /// With masked jobs on, a live step logs each entry ([`LiveEntryLog`]) as the observer sees it.
    log_entries: bool,
    /// The entries as two members compare them, where that is asked ([`acted`]).
    acted: Option<acted::Acted>,
    /// (Regions) Who was present before the frame's entries ([`still`]).
    present: Option<pe_seams::presence::Presences>,
    /// What each entry is about, where it is asked who needs what ([`sending`]).
    acts: Vec<sending::Act>,
    /// Each entry's identity, outcome and touched bodies, with the author whose hands and player it adds.
    seen: Vec<(reach_probe::Seen, Option<MemberKey>)>,
    /// The shadow's operations, as the physics takes them.
    shadow_ops: Vec<reach_probe::ShadowOp>,
}

/// The most states [`ReplicaImpl::hold_at`] looks at, newest first: each costs an `entries_past` walk, and one a re-step.
const HOLD_TRIES: usize = 16;

/// (@harness-eng's region cases, 2026-12-24) How long whoever asks for a state no older than a frame of theirs is told to ask
/// again because an action from before it may still be on its way here, from that frame on. Longer than any way takes; a player
/// who is cut off holds nobody's join up for more.
const WHOLE_WITHIN: Duration = Duration::from_secs(2);

/// (M3 A8, 1c-1) How far back, in seconds, a pending late entry must lie for a donor to serve its live line over it. Whoever
/// takes such an image lacks the entry and fetches its history, so for a short re-run it waits for the swap instead.
const OVER_LATE_S: u64 = 10;
/// (M3 A8, 1c-1; @engine-architect) The switch of the serving half: whether a member offers a joiner its world over a
/// pending late re-run. Off, joiners wait for the re-run's swap as before, and the signing half stays. It must be off in
/// a release until a joiner takes the merged world in one piece (1c-4): until then it fetches everything since the
/// absence began at the ordinary rate, so it is in step only about as long after it joins as the absence was.
#[doc(hidden)]
pub const SERVE_OVER_LATE: bool = true;

/// (M2 F6 E, @engine-architect's ruling on the donor's tick) The set cursor's mark spacing: [`ReplicaImpl::set_at`]
/// folds at most this many frames less one from a mark. One `Vector` per this many frames over the tail window.
const SET_MARK_EVERY: u64 = 64;
/// The most frames the set cursor folds per advance (about 2 ms of source reads in row 5's 180 s case [V]), as it
/// follows the live line or refolds above a change.
const SET_FOLD_FRAMES: u64 = 150;
/// (M2 F6 E) `W_fg` in a module's `T_module` (`pe_seams::module_wait`): pe-diverge's default, the same wait a repair
/// gives a module this machine lacks before it takes it as one that won't come.
const MODULE_W_FG: Duration = Duration::from_secs(2);

/// (M2 F6 E) The most recorded frames [`ReplicaImpl::settle_at`] settles per advance: h rises about 2 frames a tick
/// on average, so this only caps a jump (row 5's 180 s drain, frames read back from the source's disk log).
const SETTLE_FRAMES: usize = 64;
/// (Spread notes, @engine-architect 2026-12-10) The most queued swap records [`ReplicaImpl::drain_notes`] reads per
/// advance, at least one: a history swap at 180 s queues about 30,000 (about 1.5 µs each under load), so it drains in
/// about 30 ticks at about 1.5 ms each instead of one 25-40 ms install.
pub const NOTE_RECORDS: usize = 1024;
/// And the most time it spends per advance (@engine-architect: a cap by time, about 2 ms). Only when a hold answers
/// depends on it, never what: the marks are the same vectors whichever advance folds them. As the tail moves, a mark
/// is kept at it whatever this budget ([`ReplicaImpl::catch_up_set_cursor`], before the source may drop what lies
/// below the tail): a cursor the tail passed is folded up to it, at the cost of its lag behind the new tail (at most
/// the span the tail moved in one advance plus what the budget left unfolded before it), else the newest mark below
/// it is, less than [`SET_MARK_EVERY`] frames.
const SET_FOLD_TIME: std::time::Duration = std::time::Duration::from_millis(2);

/// (M2 F6 E) A hold job's makings, made on the live thread ([`ReplicaImpl::hold_seed`]): its bases, newest first, the
/// set's entries for each frame from the lowest base up, its target frame and the set's vector there.
struct HoldSeed<W: WorldModel> {
    bases: Vec<CopyFrom<W>>,
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    target: Frame,
    set: Vector,
    /// (S2 v1.37, a swapped hold) The root a swapped-in copy took at the target with this set, when it passed it: a
    /// base whose root there differs is refused, and counted in `checks`.
    expect: Option<Hash>,
    checks: Option<Arc<SwappedChecks>>,
}

/// (S2 v1.37) A swapped hold's root self-checks, counted on the hold thread ([`HoldSeed::expect`]).
#[derive(Debug, Default)]
struct SwappedChecks {
    checks: AtomicU64,
    mismatches: AtomicU64,
    /// Seeds left with no base: the source no longer kept the entries down to any of them.
    no_entries: AtomicU64,
}

/// (M2 F6 E) What a hold job hands back: its state at the target, as a held root keeps one.
struct HoldOut<S> {
    root: Hash,
    world: S,
    vector: Vector,
    transfer: Bytes,
    global: Hash,
    /// Its tree, built on the job's thread ([`Held::tree`]), and its physics by group ([`Held::by_group`]).
    tree: OwnedTree,
    by_group: Option<Arc<Keyframe>>,
    /// (S2 v1.37) The base it re-stepped from, whether that was a swapped-in copy's state, and the job's wall time.
    from: Frame,
    copy: bool,
    ns: u64,
}

/// (M2 F6 E) A running hold job ([`ReplicaImpl::hold_at_async`]).
struct HoldJob<S> {
    target: Frame,
    /// (S2 v1.37) A swapped hold ([`ReplicaImpl::hold_seed`] inside a replaced span), and whether its seed had a copy
    /// root to check against.
    swapped: Option<bool>,
    /// (EA's and DR's Medium) A swapped hold's swap-wait `NotYet`, what its ask answers should the job and its
    /// fallback end with no state, with the copy-root mismatch count when it started: a mismatch since (a determinism
    /// break) answers `Nothing`, so the joiner turns to another donor.
    on_fail: Option<(HoldAt, u64)>,
    heads: Vec<ChainHead>,
    /// The live physics epoch when it started: a result from before an import is discarded.
    epoch: u64,
    /// The cheaper candidates below it, unchecked: should every base fail, [`ReplicaImpl::poll_hold`] holds the first
    /// that passes (@engine-architect: their checks run only then).
    fallback: Vec<(Frame, Option<Hash>, Vector)>,
    /// For a state over a pending late entry, the ask (its frame and lower bound): should none of those states be had, the
    /// states below the entry are tried, as if there were none over it (@design-reviewer).
    ordinary: Option<(Frame, Option<Frame>)>,
    out: HoldSlot<S>,
    stop: Arc<AtomicBool>,
    #[allow(dead_code)]
    handle: std::thread::JoinHandle<()>,
}

/// A hold job's slot for its answer: `Some` once it ended (its state, or `None` when every base failed).
type HoldSlot<S> = Arc<std::sync::Mutex<Option<Option<HoldOut<S>>>>>;

/// A started hold job: its thread, its answer's slot and its stop flag.
type HoldParts<S> = (std::thread::JoinHandle<()>, HoldSlot<S>, Arc<AtomicBool>);

/// [`ReplicaImpl::with_hold_thread`]'s spawner (where `W` is `Clone + 'static`): `None` with no makings (no base, or
/// a frame not kept), else the job as started.
type HoldSpawn<W> = fn(
    &ReplicaImpl<W>,
    Frame,
    &[ChainHead],
    Vector,
    &dyn EntrySource,
    Option<fn()>,
) -> Option<std::io::Result<HoldParts<<W as WorldModel>::Saved>>>;

/// The makings of a state's parts ([`ReplicaImpl::state_makings`]), where `W` is `Clone + 'static`; `None` as
/// [`HoldSpawn`]'s.
type MakeState<W> = fn(
    &ReplicaImpl<W>,
    Frame,
    &[ChainHead],
    Vector,
    &dyn EntrySource,
) -> Option<Box<dyn FnOnce() -> Option<MadeState> + Send>>;

fn make_state<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    g: Frame,
    heads: &[ChainHead],
    set: Vector,
    source: &dyn EntrySource,
) -> Option<Box<dyn FnOnce() -> Option<MadeState> + Send>>
where
    W::Saved: 'static,
{
    let (seed, domain) = (r.hold_seed(g, heads, set, source)?, r.domain);
    Some(Box::new(move || {
        let out = seed.run(&Arc::new(AtomicBool::new(false)))?;
        let physics = PhysicsImage { domain, frame: g, global: out.global, bytes: out.transfer };
        Some(MadeState { tree: out.tree, physics })
    }))
}

/// [`ReplicaImpl::with_hold_thread`]'s setting: the hook its jobs run first, and its spawner.
type HoldThread<W> = (Option<fn()>, HoldSpawn<W>);

fn spawn_hold<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    g: Frame,
    heads: &[ChainHead],
    set: Vector,
    source: &dyn EntrySource,
    on_start: Option<fn()>,
) -> Option<std::io::Result<HoldParts<W::Saved>>>
where
    W::Saved: 'static,
{
    let seed = r.hold_seed(g, heads, set, source)?;
    let stack = r.runner.as_deref().and_then(|r| r.stack_size());
    Some(HoldJob::spawn(seed, on_start, stack))
}

impl<S: Send + 'static> HoldJob<S> {
    fn spawn<W: WorldModel<Saved = S> + Clone + 'static>(
        seed: HoldSeed<W>,
        on_start: Option<fn()>,
        stack: Option<usize>,
    ) -> std::io::Result<HoldParts<S>> {
        let out = Arc::new(std::sync::Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (o, s) = (out.clone(), stop.clone());
        let mut builder = std::thread::Builder::new().name("pe-hold".into());
        if let Some(bytes) = stack {
            builder = builder.stack_size(bytes);
        }
        let handle = builder.spawn(move || {
            if let Some(f) = on_start {
                f();
            }
            let result = seed.run(&s);
            if !s.load(Ordering::Acquire) {
                *o.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            }
        })?;
        Ok((handle, out, stop))
    }
}

impl<W: WorldModel + Clone> HoldSeed<W> {
    /// Steps a copy of each base to the target with the set's entries, newest base first, and keeps the first whose
    /// vector there is the set's. `None` when every base fails, or `stop` is set.
    fn run(self, stop: &Arc<AtomicBool>) -> Option<HoldOut<W::Saved>> {
        let HoldSeed { bases, entries, target, set, expect, checks } = self;
        let started = std::time::Instant::now();
        for base in bases {
            if stop.load(Ordering::Acquire) {
                return None;
            }
            let k = base.frame;
            let from_copy = matches!(base.physics, SeedPhysics::Copy(..));
            let (SeedPhysics::Copy(from_key, _) | SeedPhysics::Key(from_key, _)) = &base.physics;
            let from_key = from_key.clone();
            let Some(r) = base.build(Some(stop.clone())) else { continue };
            let mut copy = crate::offloop::OffLoop::of_replica(r);
            let mut stepped = true;
            for f in (k.0..target.0).map(Frame) {
                if stop.load(Ordering::Acquire) {
                    return None;
                }
                let here = entries.get(&f).map_or(&[][..], Vec::as_slice);
                let next = Frame(f.0 + 1);
                copy.leave_out_root((next < target).then_some(next));
                if apply_order(here.iter(), W::phase).into_iter().any(|e| copy.apply(e).is_err())
                    || copy.end_frame().is_err()
                {
                    stepped = false;
                    break;
                }
            }
            // A state kept at the target itself takes no step, so its root is taken here.
            let root = if k == target { copy.take_root() } else { copy.root() };
            let Some((at, root)) = root.filter(|_| stepped) else { continue };
            let r = copy.replica();
            if at != target || *r.vector() != set {
                continue;
            }
            // (S2 v1.37) A swapped hold's self-check: the copy that saved the base took this set's root here too.
            if let Some(want) = expect {
                if let Some(c) = &checks {
                    c.checks.fetch_add(1, Ordering::Relaxed);
                }
                if root != want {
                    if let Some(c) = &checks {
                        c.mismatches.fetch_add(1, Ordering::Relaxed);
                    }
                    continue;
                }
            }
            let (Ok(transfer), Ok(global)) = (r.physics().save_transfer(), r.physics().physics_hash()) else {
                continue;
            };
            let transfer = Bytes::from(transfer.to_bytes());
            let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let world = r.world().save();
            let tree = r.world().own_tree(world.clone());
            let domain = r.domain;
            let by_group = copy.save_by_group(Some(&from_key));
            let tree = with_physics(tree, domain, by_group.as_deref());
            return Some(HoldOut {
                root,
                world,
                vector: set,
                transfer,
                global: Hash(global),
                tree,
                by_group,
                from: k,
                copy: from_copy,
                ns,
            });
        }
        None
    }
}

/// A set's root, and its re-stepped state where one was stepped ([`ReplicaImpl::hold_at`]).
type SetState<S> = (Hash, Option<Held<S>>);

/// A held root: the state at a cut with exactly its entries, kept apart from the ring.
struct Held<S> {
    frame: Frame,
    world: S,
    /// What the state stepped ([`Vector`]).
    vector: Vector,
    /// The canonical physics transfer, and the world's id-free `physics_hash` then (`physics_global`, L1).
    transfer: Bytes,
    global: Hash,
    /// The physics world `image` belongs to (`ReplicaImpl::epoch`). The records and the transfer serve exports from
    /// any world, but the image restores only into its own.
    epoch: u64,
    /// The state's tree, built at the first request for a part of it ([`Replica::tree`]) and kept: a joining player asks
    /// for the world a few objects at a time, and building it goes over all of them. A hold job's comes with it.
    tree: OnceLock<OwnedTree>,
    /// (Isolation Invariance, step 18) Its physics by group, where the thread that made it had them so: for a member that
    /// asks only for the groups that differ from its own ([`Replica::physics_part`]).
    by_group: Option<Arc<Keyframe>>,
}

impl<S> Held<S> {
    /// A held state whose tree isn't built yet.
    fn new(frame: Frame, world: S, vector: Vector, transfer: Bytes, global: Hash, epoch: u64) -> Held<S> {
        Held { frame, world, vector, transfer, global, epoch, tree: OnceLock::new(), by_group: None }
    }
}

/// What the last take_root took, kept so that a snapshot of the same state never hashes it again (5.4): the frame, the
/// root and the world's `physics_global` (its id-free `physics_hash`), which the root covers.
struct Taken {
    frame: Frame,
    root: Hash,
    global: Hash,
}

/// Every bound body's `BodyState` row and the physics' id-free hashes (`physics_rows`).
type PhysicsRows = (Vec<(ObjectId, BodyStateRow)>, PhysicsPart);

/// Cut roots that couldn't be taken because the physics read under them failed ([`ReplicaImpl::unreadable_roots`]):
/// each on the live line is a fault too ([`ReplicaImpl::faults`]); one in a re-step of a set is counted only here. No
/// root, signature or image comes from such a frame itself. On the live line the world model's `BodyState` rows there
/// are caught up from its keyframe before a script reads them, and a signature frame's root is retaken from it; a copy
/// or a re-step off it has no such keyframe, so it ends there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnreadableRoots {
    /// How many.
    pub count: u64,
    /// The earliest frame one failed at.
    pub first: Option<Frame>,
    /// The newest.
    pub last: Option<Frame>,
}

/// (M2 F1) Signature frames whose heads the live history keeps: 300 signature frames, pe-agree's window.
pub(crate) const SIG_HEADS_KEPT: usize = 300;

/// (M2 F1) [`ReplicaImpl::sig_counts`], now S2's (v1.22).
pub use pe_seams::SigCounts;

/// (M2 F1) A signature frame's state: its absolute heads, and its root where a re-run's copy took it.
#[derive(Clone, Debug)]
struct SigState {
    heads: Vec<ChainHead>,
    root: Option<Hash>,
    /// (M2 F6 E) The holes of the state's vector ([`ReplicaImpl::holes`]): not signed while one stands unfilled.
    holes: Vec<Hole>,
    /// The heads' set digest, taken once when the record is made: `sig_points` compares every record's with what was
    /// signed on each call (@fable-reviewer's F1c M2).
    digest: Hash,
    /// (M3 A8, 1c-1) The state's vector, for [`ReplicaImpl::exact`]. `None` for an import's own frame: its heads are the
    /// signer's.
    vector: Option<Vector>,
    /// The job that takes its root off the step ([`sig_thread`]), and the root the check expects of it.
    job: Option<u64>,
    expect: Option<sig_thread::Expected>,
    /// (Regions, step 3d) What a statement of the state takes, from where its root was.
    part: Option<Arc<dyn pe_seams::Part>>,
    /// Its frame can't be stated any more, and the part has only what is asked of it since ([`ReplicaImpl::lean_parts`]).
    lean: bool,
}

impl SigState {
    fn new(heads: Vec<ChainHead>, root: Option<Hash>) -> SigState {
        let digest = digest_of(&heads);
        SigState {
            heads,
            root,
            digest,
            holes: Vec::new(),
            vector: None,
            job: None,
            expect: None,
            part: None,
            lean: false,
        }
    }

    /// Its root is being taken off the step: it isn't due yet.
    fn under_way(&self) -> bool {
        self.root.is_none() && self.job.is_some()
    }
}

/// (M2 F6 E, @engine-architect's row 5 window) A chain whose stepped entries fall short of its head: `count` stepped
/// of the seqs in `from + 1..=seq` (`from`: the import's head on the chain, else 0). A head's seq names every seq below
/// it, so heads over a hole name a set the state doesn't hold. Exactly the seqs it left out, as inclusive ranges: `lead`, those
/// below its first stepped entry, and `gaps`, the vector's, as far as they are past `from`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Hole {
    chain: ChainId,
    from: u64,
    seq: u64,
    count: u64,
    lead: Option<(u64, u64)>,
    gaps: Runs<(u64, u64)>,
}

/// Which parts of the lists of gaps [`Hole::filled`] has asked the source about, by chain and where they count from.
type Asked = BTreeMap<(ChainId, u64), SeenRuns<(u64, u64)>>;

impl Hole {
    /// The first of its places that is still open, and the last one up to which none is left out: what lies beside them in the same run, since it concerned others, may be many hundreds. `None` where the places aren't known.
    fn first_open(&self, source: &dyn EntrySource, let_be: &let_be::LetBe) -> Option<(u64, u64)> {
        let out = |a: u64, b: u64| let_be.out(source, &self.chain, a - 1, b);
        let run = |(a, b): (u64, u64)| Some((a.max(self.from + 1), b)).filter(|(a, b)| b >= a && out(*a, *b) <= b - a);
        let (a, b) = self.lead.and_then(run).or_else(|| self.gaps.iter().copied().find_map(run))?;
        // The lowest one from `lo` to `hi` that is so, where all after it are and `hi` is.
        let lowest = |mut lo: u64, mut hi: u64, is: &dyn Fn(u64) -> bool| {
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if is(mid) { hi = mid } else { lo = mid + 1 }
            }
            hi
        };
        let first = lowest(a, b, &|x| out(a, x) <= x - a);
        let last = if out(first, b) == 0 { b } else { lowest(first, b, &|x| out(first, x) > 0) - 1 };
        Some((first, last))
    }

    /// Whether every missing seq is one the source doesn't serve on purpose: declared void
    /// ([`EntrySource::voided_on`]), or held by its member filter ([`EntrySource::held_on`]: an entry a removed member
    /// wrote, under a chain it went on with once readmitted; the full review's recovery finding 1). Place by place:
    /// each missing range is checked on its own, so a void or hold elsewhere on the chain never stands in for an
    /// entry that is missing (a void and a hold are never the same place). A hole whose places aren't known (none
    /// listed) falls back to the count.
    ///
    /// `asked`: what the records of one line share is asked about once, as long as the source stays as it is. Each of the three hundred
    /// that are kept has all gaps since its world began, so that would else grow with the time a game has gone on, for each of them.
    ///
    /// `let_be`: what of it is from before this world's start and is left out for good.
    fn filled(&self, source: &dyn EntrySource, let_be: &let_be::LetBe, asked: &mut Asked) -> bool {
        let skipped = |after: u64, through: u64| let_be.out(source, &self.chain, after, through);
        let past = |(a, b): (u64, u64)| (b > self.from).then(|| (a.max(self.from + 1), b));
        if self.lead.is_none() && self.gaps.last().is_none_or(|g| past(*g).is_none()) {
            return self.count + skipped(self.from, self.seq) >= self.seq.saturating_sub(self.from);
        }
        let is = |(a, b): (u64, u64)| skipped(a - 1, b) > b - a;
        let seen = asked.entry((self.chain, self.from)).or_default();
        self.lead.is_none_or(is) && self.gaps.all(seen, |g| past(*g).is_none_or(is))
    }
}

/// Whether two lists of heads name the same heads, in any order (an import's retry may list them otherwise).
fn same_heads(a: &[ChainHead], b: &[ChainHead]) -> bool {
    let sorted = |h: &[ChainHead]| {
        let mut v = h.to_vec();
        v.sort_unstable();
        v
    };
    a.len() == b.len() && sorted(a) == sorted(b)
}

/// (M2 F1) The set digest of `heads` ([`pe_seams::set_digest`]).
fn digest_of(heads: &[ChainHead]) -> Hash {
    set_digest(heads.iter().map(|h| (h.chain, h.seq, h.entry)))
}

/// (A) on the held-over item (pe-replica-a-held-over-entry-already-in-the-swap): what a kept re-base ((ii)) replaces
/// that the swap's line had, for a later cut on the swap's line (below T or at or above it) that holds what the lacking
/// cut left out to give back ([`ReplicaImpl::restore_kept`]). It ends with the re-run.
#[derive(Default)]
struct SwapKept {
    /// The swaps' change records below their T, from each install on (the view consumed them there; an earlier swap's
    /// below a later one's late entry stay).
    records: Vec<(StepRecord, Seen)>,
    /// Their activation records, by frame, likewise.
    acts: BTreeMap<Frame, Vec<Activation>>,
    /// The span `[g, floor)` kept re-bases replaced with a lacking cut's history: the lowest `g`, the newest floor.
    span: Option<(Frame, Frame)>,
    /// The signature records those re-bases took out at their floors (`record_floor_sig`).
    sigs: BTreeMap<Frame, SigState>,
    /// The lowest frame `records` and `acts` cover: the lowest late entry of the swaps kept, raised as the floor
    /// passes frames no span needs ([`ReplicaImpl::trim_swap_kept`]). Below it nothing was kept, so a restore gives
    /// nothing back there (an empty frame would retract what views carried).
    from: Option<Frame>,
    /// The lowest frame the installs since the last ordinary re-base (no swap kept, [`ReplicaImpl::rebase_on_floor`])
    /// noted records from; never raised by the floor. A held-over entry below it has the lacking history's records if
    /// such a re-base gave its frame that history, and no restore covers it, so (A) declines no job for it
    /// (@fable-reviewer's records gap: the ordinary re-base, then a later late entry's install noting from above the
    /// held-over entry only).
    noted_from: Option<Frame>,
}

/// (Spread notes, @engine-architect's ruling 2026-12-10) A swap's changed records, queued at its install and noted from
/// its own advance on ([`ReplicaImpl::drain_notes`]): the install's cost is its state and one digest compare a frame,
/// whatever the span. `outcomes` lags with the views, so both say what was told.
struct NoteBatch {
    /// The write sequence of the install: a record is noted only if nothing newer wrote its entry or re-derived its
    /// frame ([`crate::outcomes::Outcomes::superseded`]).
    seq: u64,
    /// A history job's swap (its counters).
    history: bool,
    /// The swap's records from where it noted to T, in frame order.
    records: Vec<(StepRecord, Seen)>,
    /// The ranges of `records` at frames whose digest differed from the told one's: only they are read.
    walk: std::collections::VecDeque<(usize, usize)>,
    /// Whether the records go to [`SwapKept`] once drained (a reset of it while queued drops them).
    kept: bool,
}

impl NoteBatch {
    /// The frame of the next record to read, if any is left.
    fn next_frame(&self) -> Option<Frame> {
        self.walk.front().map(|(i, _)| self.records[*i].0.frame)
    }
}

/// The entries at `f` wherever the replica reads them (a re-run's fold and feed, a lacked import's frames, L4's dry
/// input; above the floor, the live history's steps, for a replica whose agreement made a long backlog final at once,
/// so `kept_from` passed its floor): the source's memory, else, below [`EntrySource::kept_from`], its entry log on disk
/// (P2-8's replica side, S2 v1.15's [`EntrySource::entries_spilled`]), each such frame counted in `spilled`. `None`
/// when neither keeps it: the asker's failure, never an empty frame. A member back from longer than `keep_s` dark
/// brings entries stamped below what the others keep in memory; before this, their re-run found no base and every cut
/// holding them went unrooted on every on-time member, so finality stopped for good (the 5-minute absence,
/// 2026-12-03).
fn entries_kept<'s>(source: &'s dyn EntrySource, f: Frame, spilled: &AtomicU64) -> Option<Cow<'s, [SignedEntry]>> {
    if let Some(es) = source.entries_at(f) {
        return Some(Cow::Borrowed(es));
    }
    let es = source.entries_spilled(f)?;
    spilled.fetch_add(1, Ordering::Relaxed);
    Some(Cow::Owned(es))
}

/// (M2 F1) A source whose entries for a cut are its entries at the frame that the cut's heads include, the trait's
/// default [`EntrySource::entries_of_set`], whatever the inner source's own rule for cuts: [`ReplicaImpl::root_of_set`]
/// asks for a set, not for a cut of the vote's.
struct SetSource<'a>(&'a dyn EntrySource);

impl EntrySource for SetSource<'_> {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        self.0.entries_at(frame)
    }
    /// The trait's default rule (the entries the cut's heads include), over the source's memory, else, below
    /// [`EntrySource::kept_from`], its entry log on disk, as [`entries_kept`] reads: a donor's re-step far back (row
    /// 5's 180 s case, where the trait's default answered `None` below `kept_from` and no hold job could start).
    fn entries_of_set(&self, cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        let all = match self.0.entries_at(frame) {
            Some(es) => es.to_vec(),
            None => self.0.entries_spilled(frame)?,
        };
        if frame >= cut.at.frame {
            return Some(all);
        }
        Some(all.into_iter().filter(|e| cut.includes(&e.entry.chain, e.entry.seq)).collect())
    }
    fn kept_from(&self) -> Frame {
        self.0.kept_from()
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
    fn take_changed_before(&mut self) -> Option<Frame> {
        None
    }
    fn take_members_from(&mut self) -> Option<Frame> {
        None
    }
    fn member_changes(&self) -> Option<BTreeSet<(ChainId, u64)>> {
        self.0.member_changes()
    }
    fn horizon(&self) -> Option<Frame> {
        self.0.horizon()
    }
    fn horizon_for_joiner(&self, let_in: Frame) -> Option<Frame> {
        self.0.horizon_for_joiner(let_in)
    }
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.0.entries_spilled(frame)
    }
    fn keeps(&self, frame: Frame) -> bool {
        self.0.keeps(frame)
    }
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.0.entries_held(frame)
    }
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        self.0.entries_past(heads, below)
    }
    fn entries_past_from(
        &self,
        reads: &[pe_seams::ChainRead],
        below: Frame,
    ) -> Option<Vec<(MemberKey, ChainId, u64, Frame)>> {
        self.0.entries_past_from(reads, below)
    }
    fn path_id(&self, chain: &ChainId, author: &MemberKey, seq: u64) -> pe_seams::PathAt {
        self.0.path_id(chain, author, seq)
    }
    fn held_from(&self) -> Option<Frame> {
        self.0.held_from()
    }
    fn voided_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        self.0.voided_on(chain, after, through)
    }
    fn held_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        self.0.held_on(chain, after, through)
    }
}

/// A re-run (P3): frames fed to the job per advance (about 2 s at 60 Hz; engine-architect's lazy feed), frames it
/// steps per advance while it runs on this thread, frames the base search folds per advance, and the job's own kept
/// states (one a second for the newest eight, fewer the older they are: [`crate::rerun::thin_states`]).
const RERUN_FEED_FRAMES: u64 = 120;
/// How far the feed runs ahead of the job's own frame (@fable-reviewer on P2-8's replica side): a long absence's
/// entries, read from the entry log on disk, never wait in the job's queue in memory, which is what that log exists to
/// avoid. Two ticks' feed: the job steps [`RERUN_STEP_FRAMES`] a tick, so it never waits on the feed.
const RERUN_FEED_AHEAD: u64 = 2 * RERUN_FEED_FRAMES;
/// (M2 F6 E, row 5's 180 s profile) Of those, the most read back from the source's entry log on disk per advance:
/// about 25 µs each there, so a feed far below what the source keeps in memory stays near 1 ms a tick.
const RERUN_FEED_SPILLED: u64 = 48;
const RERUN_STEP_FRAMES: u64 = 8;
const RERUN_FOLD_FRAMES: u64 = 600;
/// (M2 A4, row 5's quiet run) The time one [`ReplicaImpl::rerun_fold`] call may take on the simulation thread, checked
/// every [`FOLD_CHECK_EVERY`] frames: a frame's cost is its entries' (read back from the spill below the kept window),
/// so 600 frames took 5-12 ms a tick on a 180 s history (diverge-eng's profile, 2026-12-09). The fold goes on at the
/// next tick from where it stopped; only a job's start waits, never a result (@engine-architect's time-budget rule).
const RERUN_FOLD_BUDGET: std::time::Duration = std::time::Duration::from_millis(2);
const FOLD_CHECK_EVERY: u64 = 16;
const RERUN_STATES: usize = 8;
/// P4's backstop ([`ReplicaImpl::stranded_cut`]): a run of stranded covered cuts goes to rung 2 once it holds
/// [`STRANDED_RUN`] distinct cuts and its oldest was first seen at least this many cut intervals ago (about 1 s).
pub const STRANDED_INTERVALS: u64 = 10;
/// P4's backstop: how many distinct covered cuts a run of stranded ones must hold before it goes to rung 2. pe-agree
/// asks for one candidate at a time, replaced only when the others commit it or its view times out (0.4 s at best,
/// seconds on slow links), so one cut this member can't root may be asked alone for its whole view: that is normal (a
/// cut built before its proposer held an entry this member holds below T names a smaller set, and a later one roots).
/// A hang strands every view's candidate, each with a new frame, so it reaches three (@fable-reviewer).
pub const STRANDED_RUN: usize = 3;
/// P4's backstop, its known limit: a cut stranded this many cut intervals (about 4 s) since the run last ended,
/// with the run still short of [`STRANDED_RUN`], is counted (`RerunCounts::stranded_alone`), once, and nothing more.
/// A hang whose candidate agreement proposes again as the same cut (a split's re-propose, a reconfiguration's E, the
/// cap) never grows a run, so the backstop never repairs it; the count makes it visible (@engine-architect's L2).
pub const STRANDED_ALONE_INTERVALS: u64 = 4 * STRANDED_INTERVALS;

/// P5's check (the design note's 3.3; coordinator's ruling (B) with @fable-reviewer's fix): the running job's copy is
/// sampled every [`CATCHUP_SAMPLE_FRAMES`] live frames (a second at 60 Hz). A copy that, over the last
/// [`CATCHUP_WINDOW`] samples (5 s), gained on the present less than a quarter of the live frames that passed (it ran at
/// most 1.25x real time) while its gap was above the swap window is a stall, counted once per job
/// ([`RerunCounts::catchup_stalls`]). An absolute speed, not the gap's share: a share fires on a healthy copy with a
/// long gap. The copy keeps chasing, which is slow but never wrong; the driver then takes a newer signed image as
/// the job's base (pe-app's catch-up, replica.md P5, M2 S1), whose job supersedes this one.
const CATCHUP_SAMPLE_FRAMES: u64 = 60;
const CATCHUP_WINDOW: usize = 5;

/// P5's check, one advance: sample the running job's gap once per [`CATCHUP_SAMPLE_FRAMES`] live frames into
/// `samples`. `None` between samples; at one, whether the copy, over the last [`CATCHUP_WINDOW`] samples, gained on the
/// present less than a quarter of the live frames that passed, with its gap above the swap window (`window`).
fn catchup_sample(samples: &mut VecDeque<(Frame, u64)>, present: Frame, gap: u64, window: u64) -> Option<bool> {
    if samples.back().is_some_and(|(at, _)| present.0 < at.0 + CATCHUP_SAMPLE_FRAMES) {
        return None;
    }
    samples.push_back((present, gap));
    if samples.len() > CATCHUP_WINDOW + 1 {
        samples.pop_front();
    }
    let Some(&(then, old)) = samples.front().filter(|_| samples.len() > CATCHUP_WINDOW) else { return Some(false) };
    let gained = old.saturating_sub(gap);
    Some(gap > window && gained * 4 < present.0 - then.0)
}

mod acted;
pub mod again;
pub mod all_again;
mod anew;
mod as_it_was;
mod beside;
mod boxes;
mod by_group;
mod by_what;
pub mod cells;
mod counted;
mod far;
pub mod finding;
pub mod from_file;
pub mod joined;
mod leaning;
mod let_be;
pub mod linking;
mod live_check;
mod noted;
pub mod notes;
pub mod past;
mod portions;
mod returning;
mod runs;
pub mod script_runs;
pub mod sending;
mod sig_thread;
mod silent;
mod spare;
mod starting;
mod still;
pub mod stood;
pub mod telling;
mod wakes;
mod walking;
pub mod without;

pub(crate) use walking::GIVEN;

/// How a replica starts a re-run job from its state at a frame ([`ReplicaImpl::with_reruns`]).
type StartJob<W> = fn(&ReplicaImpl<W>, Frame) -> Option<crate::rerun::Seed>;

/// What a change brings that is stepped again beside the game ([`ReplicaImpl::rerun_change`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Brings {
    /// Something that was done, and the shown world lacks it until that is in.
    Action,
    /// What another player said of a place. Whatever is done there is in the shown world all the same.
    Place,
    /// Nothing the shown world lacks.
    Shown,
}

/// The seed of a re-run job from this replica's state at `k`: what the copy is built from, gathered here (cheap:
/// copy-on-write saves, a shared image, a registry snapshot), and the build itself, which runs where the job does.
fn start_rerun<W: WorldModel + Clone + 'static>(r: &ReplicaImpl<W>, k: Frame) -> Option<crate::rerun::Seed>
where
    W::Saved: 'static,
{
    let from = r.rerun_seed(k)?;
    let every = u64::from(r.rate.hz()).max(1);
    // (M2 A4) Its records below where this replica's views began are never noted: dropped as made, on the job's thread
    // (a base below the import, after a history fetch; @engine-architect, 2026-12-10).
    let notes_from = r.notes_from;
    let dry = r.pending_dry.clone();
    let close = r.close_states();
    let t = std::time::Instant::now();
    let mask = dry.as_ref().map(|d| r.mask_start(k, d));
    let mask_start_ns = u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
    Some(Box::new(move |cancel| {
        let started = std::time::Instant::now();
        let logged = dry.is_some();
        let offloop = move |r: ReplicaImpl<W>| {
            let mut copy = crate::offloop::OffLoop::of_replica(r).with_records_from(notes_from);
            if logged {
                copy.log_entries();
            }
            copy
        };
        // L4 piece 4: a masked chase, with the whole copy built only if a violation sends the job whole.
        let mask = mask.map(|m| m.and_then(|m| m.build(cancel.clone())));
        let refused = match mask {
            Some(Err(why)) => Some(why),
            _ => None,
        };
        if let Some(Ok((masked, twin, base, k_seeds, tail, k_state))) = mask {
            let whole: Box<dyn FnOnce() -> Option<crate::offloop::OffLoop<W>> + Send> =
                Box::new(move || from.build(cancel).map(offloop));
            // The dry run reads the base's physics at K (the masked copy's is parked at P0).
            let job = crate::rerun::RerunJob::new(offloop(masked), every, RERUN_STATES)
                .with_mask(whole, twin.map(offloop), k_seeds, tail, k_state)
                .with_dry_on(dry, &base)
                .with_setup(started, mask_start_ns);
            return Some(Box::new(job) as Box<dyn Job>);
        }
        let job = crate::rerun::RerunJob::new(offloop(from.build(cancel)?), every, RERUN_STATES)
            .with_dry(dry)
            .with_mask_refused(k, refused)
            .with_close(close)
            .with_setup(started, mask_start_ns);
        Some(Box::new(job) as Box<dyn Job>)
    }))
}

use crate::rerun::{Handed, SwapPhysics};
use by_group::{Onto, OwnMade, PutIn, with_physics};

/// How a replica installs a job's swap ([`ReplicaImpl::with_swaps`]): the swap is a `Swap` of the world model's saved
/// type behind `Any`, which only a replica whose saved type is `'static` can open.
type InstallSwap<W> = fn(&mut ReplicaImpl<W>, Box<dyn std::any::Any + Send>) -> Installed;

/// What became of a swap ([`ReplicaImpl::install`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Installed {
    Done,
    /// The live replica moved past it (the floor passed T, or a replay runs): a new job re-runs the late entries.
    Stale,
    /// The installed state isn't the copy's (C3), or the copy's transfer is refused: a fault, and no new job, which
    /// would repeat it.
    Refused,
    /// (M2 F6) A recheck's own job whose copy has every root the live line recorded or signed where it passed: the
    /// live state was right. Nothing is installed, so no swap stands (a donor still serves the states below), and
    /// the recheck ends unchanged.
    Twin,
}

fn install_swap<W: WorldModel>(r: &mut ReplicaImpl<W>, swap: Box<dyn std::any::Any + Send>) -> Installed
where
    W::Saved: 'static,
{
    swap.downcast::<crate::rerun::Swap<W::Saved>>().map_or(Installed::Refused, |s| r.install(*s))
}

/// [`install_swap`] with the copy's root changed first: C3's refusal, for its test.
fn install_wrong_root<W: WorldModel>(r: &mut ReplicaImpl<W>, swap: Box<dyn std::any::Any + Send>) -> Installed
where
    W::Saved: 'static,
{
    let Ok(mut s) = swap.downcast::<crate::rerun::Swap<W::Saved>>() else { return Installed::Refused };
    s.root.0[0] ^= 1;
    r.install(*s)
}

/// What of the domain a world began with ([`Replica::start_in_part`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Began {
    /// It is the domain's from the start, or came whole as an image.
    Otherwise,
    /// What every part has, and no place.
    Empty,
    /// Everything, as one player had it ([`starting`]), or as a return put it together.
    Whole,
}

/// The kind of state a re-run job starts from ([`ReplicaImpl::base_kind`], counted in [`RerunCounts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseKind {
    Swapped,
    Derived,
    First,
    Ring,
}

/// Where a re-run's copy comes from ([`ReplicaImpl::rerun_seed`]): a keyframe with its registry.
enum SeedPhysics {
    /// A state an earlier copy kept ([`RerunState`]).
    Copy(Arc<Keyframe>, Arc<pe_physics::RegistrySnapshot>),
    /// One of the live line's.
    Key(Arc<Keyframe>, Arc<pe_physics::RegistrySnapshot>),
}

/// A test hook's job wrapper ([`ReplicaImpl::with_job_wrapper`]).
pub type WrapJob = fn(Box<dyn Job>) -> Box<dyn Job>;

/// P6: a swapped-in copy's saved state below its swap frame, a follow-up's base ([`ReplicaImpl::rerun_seed`]).
struct RerunState<S> {
    world: S,
    image: Arc<Keyframe>,
    vector: Vector,
    /// The registry of the copy that saved `image`.
    registry: Arc<pe_physics::RegistrySnapshot>,
}

/// (M2 A4) What a history fetch's job reports from its own thread ([`ReplicaImpl::rerun_from_signed`]): whether the
/// image's root was the signed one (`checked`), or not (`mismatch`, with the root it got), and once checked the
/// image's state at the signed frame (its world, the canonical physics transfer and check hash: the new history's
/// first state at the swap) and its world snapshot (`Replica::history_base_snapshot`).
struct HistoryCell<S> {
    checked: AtomicBool,
    mismatch: AtomicBool,
    got: std::sync::Mutex<Option<Hash>>,
    base: std::sync::Mutex<Option<(S, Option<Bytes>, Hash)>>,
    /// That state as a key of the copy's physics world, which the swap hands over.
    key: std::sync::Mutex<Option<Arc<Keyframe>>>,
    snapshot: std::sync::Mutex<Option<Arc<dyn std::any::Any + Send + Sync>>>,
}

impl<S> Default for HistoryCell<S> {
    fn default() -> Self {
        HistoryCell {
            checked: AtomicBool::new(false),
            mismatch: AtomicBool::new(false),
            got: std::sync::Mutex::new(None),
            base: std::sync::Mutex::new(None),
            key: std::sync::Mutex::new(None),
            snapshot: std::sync::Mutex::new(None),
        }
    }
}

/// (M2 F6) A recheck ([`ReplicaImpl::recheck`]): what the replica reports of it, the frame its re-run goes from (the
/// asked one, raised to my base), whether a job re-running from at or below it has started, so the next swap or
/// failure is its outcome, and the lowest real change that job also carries (a late entry's frame), if any: the copy's
/// roots at and above it move for that entry, not for a fault (@engine-architect's M1 on the rekey).
struct RecheckRun {
    status: pe_seams::Recheck,
    at: Frame,
    armed: bool,
    late: Option<Frame>,
}

/// (M2 A4) The history fetch's job while it runs: its signed frame and root, the image's heads (the new history's
/// absolute base at its swap), what its thread reports, and whether its feed is open (from the advance after the
/// check, so the driver re-based agreement first).
struct HistoryRun<S> {
    base: Frame,
    /// What the job superseded at its start: the lowest late change a job, a pending start or a follow-up had, and the
    /// lowest lost one. Put back on any end without the swap (@engine-architect's M1), so the ordinary path re-runs
    /// them or counts them as it would have.
    superseded: Option<Frame>,
    lost: Option<Frame>,
    at: CutRef,
    root: Hash,
    heads: Vec<ChainHead>,
    /// Its base is a state of mine, patched ([`Replica::rerun_onto_own`]).
    onto_own: bool,
    cell: Arc<HistoryCell<S>>,
    open: bool,
    /// The top of the gap the fetch fills: the source's kept start when the job began (the member's old base). Below
    /// it a frame at or above the source's h isn't complete yet: agreement is still relinking it after its re-base. A world
    /// taken has none ([`Replica::history_is_taken`]).
    gap_top: Frame,
    /// The present when its feed first waited on a frame not complete yet, while it waits, and the source's h it last waited
    /// at: the wait starts again when that moves.
    waiting: Option<Frame>,
    waited_h: Option<Frame>,
}

/// (M2 A4) How long a history fetch's job waits for a gap frame not complete yet, in seconds of present: as long as
/// pe-app gives a join's step (`T_join`). Agreement relinks what lies below the member's old base once it re-bases
/// (`h` climbs as it does), so the first frames come after the job's check (@api-eng's e2e run, 2026-12-09: the job's
/// first feed came before them; @world-chunks: wait on h, not on `entries_at` answering `None`). Past the wait a gap
/// frame is fed as it stands, and nothing is dropped: an entry that links there later is reported as a change, as any
/// late entry is, counted and re-run from the new history's states (@engine-architect).
const HISTORY_FEED_WAIT_S: u64 = 30;

/// How long a newcomer's round waits for others' actions while none come, and in all, in seconds of present ([`Loads`]).
const LOADS_STILL_S: u64 = 5;
const LOADS_S: u64 = 60;
/// What was done less than this before a newcomer began isn't loaded: it comes as everything does while they play.
const LOADS_BUT_S: u64 = 2;

/// A newcomer has just begun with a world that somebody gave, and what the others did since its frame comes bit by bit. A round that went on ahead of that would step everything after
/// it for nothing: it was begun again from there each time (case 45, `l45-1107d`: 58 s, and all the others waited). So it only goes as far as everybody's actions are here, but waits
/// for nobody of whom nothing comes.
#[derive(Clone, Copy, Debug, Default)]
struct Loads {
    /// The present as it began, less [`LOADS_BUT_S`]: only what was done before that is loaded.
    upto: Option<Frame>,
    /// Since when it has waited, and since when where it waits is the same.
    since: Option<Frame>,
    still: Option<(Frame, Frame)>,
}

impl Loads {
    /// Whether the step of `g` is to wait, with everybody's actions here up to `here`.
    fn waits(&mut self, g: Frame, here: Frame, present: Frame, hz: u32) -> bool {
        if g < here || self.upto.is_none_or(|upto| g >= upto) {
            return false;
        }
        let since = *self.since.get_or_insert(present);
        let still = self.still.filter(|(at, _)| *at == here).map_or(present, |(_, still)| still);
        self.still = Some((here, still));
        let over = |from: Frame, s: u64| present.0.saturating_sub(from.0) > s * u64::from(hz);
        if over(still, LOADS_STILL_S) || over(since, LOADS_S) {
            // What comes later comes as a change, as everything did before.
            self.upto = Some(Frame(0));
            return false;
        }
        true
    }
}

/// How a replica starts a history fetch's job ([`ReplicaImpl::with_reruns`]).
type HistorySeed<W> = fn(
    &ReplicaImpl<W>,
    Frame,
    Hash,
    CutImport,
    Option<Onto<<W as WorldModel>::Saved>>,
    Arc<HistoryCell<<W as WorldModel>::Saved>>,
) -> Option<crate::rerun::Seed>;

/// (Isolation Invariance, step 18) What a replica does beside its thread for a repair or an import, since each goes over the
/// whole world: the tree of a state of its own ([`start_tree`]), the leaves two states differ in ([`start_compare`]), and
/// an imported world.
#[allow(clippy::type_complexity)]
struct Aside<W: WorldModel> {
    tree: fn(&ReplicaImpl<W>, OwnState<W::Saved>, Arc<OnceLock<OwnMade<W::Saved>>>),
    compare: fn(&ReplicaImpl<W>, OwnState<W::Saved>, W::Saved, Arc<OnceLock<pe_seams::DiffAt>>),
    /// Another player's world at a signed frame put together for [`Replica::import_signed`] ([`start_import`]).
    import: fn(&ReplicaImpl<W>, Frame, Hash, CutImport, Arc<ImportCell<W::Saved>>),
    /// (Regions, step 2) A portion of such a world put together, and the job that steps it up to the present ([`portions`]).
    portion: fn(&ReplicaImpl<W>, portions::Work, Arc<portions::MadeCell<W::Saved>>),
    portion_seed:
        fn(&ReplicaImpl<W>, Frame, portions::Base<W::Saved>, Arc<HistoryCell<W::Saved>>) -> Option<crate::rerun::Seed>,
    /// (Regions) A part of a world put together from what every part has ([`starting`]).
    prepare: starting::Prepare<W>,
    /// (Regions, step 4) A replica set up as this one, with nothing in it yet ([`beside`]).
    empty: beside::Empty<W>,
    /// Frees states nobody wants any more ([`aside_drop`]).
    free: fn(&ReplicaImpl<W>, Old<W::Saved>),
}

/// States nobody wants any more, each a whole world to free: [`ReplicaImpl::let_go`] does that beside the driver's thread.
#[allow(dead_code)] // Only ever dropped.
#[allow(clippy::large_enum_variant)]
enum Old<S> {
    Import(ImportRun<S>),
    Base(OwnBase<S>),
    Root(OwnRoot<S>),
    /// The states of a line that an import replaced.
    Line(Ring<Key<S>>, Option<(Frame, Key<S>)>, BTreeMap<Frame, Key<S>>, BTreeMap<Frame, RerunState<S>>),
}

impl<W: WorldModel + Clone + 'static> Aside<W>
where
    W::Saved: 'static,
{
    const NEW: Self = Aside {
        tree: start_tree::<W>,
        compare: start_compare::<W>,
        import: start_import::<W>,
        portion: portions::start_make::<W>,
        portion_seed: portions::seed_of::<W>,
        prepare: starting::prepare::<W>,
        empty: beside::empty::<W>,
        free: aside_drop::<W, Old<W::Saved>>,
    };
}

impl<W: WorldModel> Clone for Aside<W> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<W: WorldModel> Copy for Aside<W> {}

/// Whether another thread still has a share of `cell`, to put its answer in. Read before the cell: once it says no, what
/// that thread put in is seen here (the count alone is read with no ordering).
fn still_making<T>(cell: &Arc<T>) -> bool {
    let making = Arc::strong_count(cell) > 1;
    std::sync::atomic::fence(Ordering::Acquire);
    making
}

/// What `cell` holds: `Err(true)` while it is being made beside this thread, `Err(false)` once nobody makes it any more.
fn in_cell<T>(cell: &Arc<OnceLock<T>>) -> Result<&T, bool> {
    let making = still_making(cell);
    cell.get().ok_or(making)
}

/// Runs `work` on a thread of its own where this replica's jobs have one, else here.
fn aside<W: WorldModel>(r: &ReplicaImpl<W>, name: &str, work: impl FnOnce() + Send + 'static) {
    let Some(on_start) = r.rerun_thread else { return work() };
    // `work` goes with a spawn that fails or a panic, and its share of the cell with it: [`in_cell`] tells.
    let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
        if let Some(f) = on_start {
            f();
        }
        work();
    });
}

/// Frees `old`, a whole world, beside the driver's thread.
fn aside_drop<W: WorldModel, T: Send + 'static>(r: &ReplicaImpl<W>, old: T) {
    aside(r, "old-world", move || drop(old));
}

/// A kept state of my own line, as it is read beside this thread: its rows may still have to be written there.
#[derive(Clone)]
struct OwnState<S> {
    at: Frame,
    world: S,
    /// The state's physics; `None` for a live state no keyframe was saved at.
    physics: Option<Arc<Keyframe>>,
    /// Where `world` lacks its body rows ([`Key::stale`]): what they are written with.
    rows: Option<Arc<pe_physics::RegistrySnapshot>>,
}

/// (Isolation Invariance, step 18) The state of mine a history fetch's pull compares with ([`Replica::pull_base`]) with
/// its tree, once built, and the frame of the image it is for.
struct OwnBase<S> {
    at: Frame,
    made: Arc<OnceLock<OwnMade<S>>>,
    /// What came of the donor's part last put into its physics ([`Replica::take_groups`]).
    taken: Option<Arc<OnceLock<PutIn>>>,
}

/// (Isolation Invariance, step 18) My line's state at the frame where a lone recheck's swap waits, for its root there
/// ([`ReplicaImpl::recheck_waits`]).
struct OwnRoot<S> {
    at: Frame,
    /// The keyframe it was read from: a re-step over the frame saves another.
    key: Arc<Keyframe>,
    made: Arc<OnceLock<OwnMade<S>>>,
}

/// `own`'s world with its body rows, as its root would write them. `None` if its physics can't be built or read.
fn with_rows<W: WorldModel + Clone>(world: &W, config: ReplicaConfig, own: OwnState<W::Saved>) -> Option<W::Saved> {
    let Some(registry) = own.rows else { return Some(own.world) };
    let key = own.physics?;
    // From the state alone, with no physics world built, where its physics are held by group.
    let mut alone = world.clone();
    alone.restore(&own.world);
    if let Some(rooted) = write_saved_rows(&mut alone, &key, None) {
        return Some(rooted.world);
    }
    let copy = CopyFrom {
        arrivals: Default::default(),
        laid: None,
        telling: Default::default(),
        logs: (false, false),
        notes: false,
        // The one standing by is for a job that steps.
        spare: spare::Spare::default(),
        world: world.clone(),
        config,
        saved: own.world,
        physics: SeedPhysics::Key(key, registry),
        frame: own.at,
        // Its own frame's rows are written as it is built, whichever cut's it had.
        stale: Some(own.at),
        vector: Vector::default(),
        runner: None,
        #[cfg(test)]
        fault: None,
    };
    Some(copy.build(None)?.world.save())
}

/// Puts `own`'s world, its tree and its physics into `cell`.
fn start_tree<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    own: OwnState<W::Saved>,
    cell: Arc<OnceLock<OwnMade<W::Saved>>>,
) where
    W::Saved: 'static,
{
    let (world, config, domain) = (r.world.clone(), r.config.clone(), r.domain);
    aside(r, "own-tree", move || {
        let key = own.physics.clone();
        if let Some(saved) = with_rows(&world, config, own) {
            let tree = with_physics(world.own_tree(saved.clone()), domain, key.as_deref());
            let _ = cell.set(OwnMade { world: saved, tree, key });
        }
    });
}

/// Puts the leaves `mine` and `theirs` differ in into `cell` ([`differing_trees`]).
fn start_compare<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    mine: OwnState<W::Saved>,
    theirs: W::Saved,
    cell: Arc<OnceLock<pe_seams::DiffAt>>,
) where
    W::Saved: 'static,
{
    let (world, config) = (r.world.clone(), r.config.clone());
    aside(r, "own-diff", move || {
        let leaves = with_rows(&world, config, mine)
            .and_then(|mine| differing_trees(&*world.tree(&mine), &*world.tree(&theirs)));
        let _ = cell.set(leaves.map_or(pe_seams::DiffAt::Gone, pe_seams::DiffAt::Leaves));
    });
}

/// The leaves my state and a take's image differ in at frame `at` ([`ReplicaImpl::note_history_diff`]).
struct HistoryDiff {
    at: Frame,
    answer: Arc<OnceLock<pe_seams::DiffAt>>,
    /// Whether an answer of `Gone` has been counted ([`RerunCounts::diff_unknown`]).
    counted: bool,
}

/// Where an imported world is put once it is made and checked, or why it was refused.
type ImportCell<S> = std::sync::Mutex<Option<Result<ImportMade<S>, ImportError>>>;

/// An imported world, its root checked: the world model's state and the physics world to go on with.
struct ImportMade<S> {
    world: S,
    handed: Handed,
}

/// (Isolation Invariance, step 18) An import being put together beside the driver's thread ([`ReplicaImpl::import_beside`]).
struct ImportRun<S> {
    cut: Cut,
    root: Hash,
    cell: Arc<ImportCell<S>>,
    /// Advances since the driver last asked for it: one that gave it up says nothing, and the world made goes after
    /// [`IMPORT_UNASKED`].
    unasked: u32,
}

/// See [`ImportRun::unasked`]: a few seconds.
const IMPORT_UNASKED: u32 = 600;

/// Puts the world `import` holds at `g` into `cell`, if its root is `root`.
fn start_import<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    g: Frame,
    root: Hash,
    import: CutImport,
    cell: Arc<ImportCell<W::Saved>>,
) where
    W::Saved: 'static,
{
    let (world, config, rate, logs) = (r.world.clone(), r.config.clone(), r.rate, r.logs_on());
    aside(r, "import", move || {
        let base = world.empty();
        let made = signed_copy(world, config, rate, g, root, &import, &base, None).and_then(|mut copy| {
            copy.handed_logs = logs;
            let handed = copy.hand_over(root).ok_or(ImportError::PhysicsCheck)?;
            Ok(ImportMade { world: copy.world.save(), handed })
        });
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
    });
}

/// `import` patched onto `base`, with a physics world for the imported world's settings, from its image or from `physics`,
/// which hash to what the import names: a replica at `g` whose root there is `root`. `RootMismatch` and `BadProof` are the
/// image's fault, every other error is local.
#[allow(clippy::too_many_arguments)]
fn signed_copy<W: WorldModel>(
    mut world: W,
    config: ReplicaConfig,
    rate: SimRate,
    g: Frame,
    root: Hash,
    import: &CutImport,
    base: &W::Saved,
    physics: Option<(&Keyframe, &pe_physics::RegistrySnapshot)>,
) -> Result<ReplicaImpl<W>, ImportError> {
    let patched = world.import(base, import)?;
    world.restore(&patched);
    let settings = world.settings();
    if settings.rate != rate {
        return Err(ImportError::RateMismatch { world: settings.rate, mine: rate });
    }
    let settings = physics_config(config.physics, &settings, rate).map_err(|_| ImportError::PhysicsCheck)?;
    let physics = match (physics, &import.physics) {
        (Some((key, registry)), _) => PhysicsWorld::from_keyframe_with(settings, key, registry).ok(),
        (None, Some(image)) => restored(settings, &image.bytes, image.global),
        (None, None) => PhysicsWorld::new(settings).ok(),
    };
    let mut r = ReplicaImpl::over(world, config, physics.ok_or(ImportError::PhysicsCheck)?);
    r.frame = g;
    // A failed physics read takes no root: nothing to check, as when the physics can't be built.
    match r.take_root_at(g).ok_or(ImportError::PhysicsCheck)? {
        got if got == root => Ok(r),
        got => Err(ImportError::RootMismatch { got }),
    }
}

/// What a history's job starts from.
#[allow(clippy::large_enum_variant)]
enum HistoryBase<S> {
    /// An image at a signed frame, onto nothing or onto a state of mine: put together and checked by the job.
    Import(CutImport, Option<Onto<S>>),
    /// (Regions, step 2) A portion of one with all before it, which is both already ([`portions`]).
    Portion(portions::Base<S>),
}

/// (M2 A4) The seed of a history fetch's job: on the job's thread, the image's state is built and its root checked
/// (@engine-architect: nothing of it on the driver's thread), then the copy steps from there as any job's.
fn start_history<W: WorldModel + Clone + 'static>(
    r: &ReplicaImpl<W>,
    g: Frame,
    root: Hash,
    import: CutImport,
    onto: Option<Onto<W::Saved>>,
    cell: Arc<HistoryCell<W::Saved>>,
) -> Option<crate::rerun::Seed>
where
    W::Saved: 'static,
{
    let runner = r.copy_runner()?;
    let (world, config, rate, from) = (r.world.clone(), r.config.clone(), r.rate, r.notes_from);
    let registry = r.physics.registry_snapshot();
    let every = u64::from(rate.hz()).max(1);
    Some(Box::new(move |cancel| {
        let copy = history_copy(world, config, rate, g, root, &import, onto, &registry, &cell, runner, cancel)?;
        // Its records below where this replica's views began are never noted: dropped as made, on this thread.
        let copy = crate::offloop::OffLoop::of_replica(copy).with_records_from(from);
        let job = crate::rerun::RerunJob::new(copy, every, RERUN_STATES);
        Some(Box::new(job) as Box<dyn Job>)
    }))
}

/// (M2 A4) The history copy at the signed frame `g`: `import` patched onto an empty world, or onto the state of mine it
/// was compared with (`onto`, whose kept hashes are checked against its rows first), a physics world from its image or
/// from that state's for the imported world's settings, its root at `g` checked against `root` as `import_signed` checks
/// it. On a match the cell gets the state and the snapshot and `checked`; on a mismatch `mismatch` and the root got.
/// `None` on either refusal or a local failure (another rate, a physics image that won't build).
#[allow(clippy::too_many_arguments)]
fn history_copy<W: WorldModel>(
    world: W,
    config: ReplicaConfig,
    rate: SimRate,
    g: Frame,
    root: Hash,
    import: &CutImport,
    onto: Option<Onto<W::Saved>>,
    registry: &pe_physics::RegistrySnapshot,
    cell: &HistoryCell<W::Saved>,
    runner: Option<Box<dyn ScriptRunner>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Option<ReplicaImpl<W>> {
    let mismatch = |got: Hash| {
        *cell.got.lock().unwrap_or_else(|e| e.into_inner()) = Some(got);
        cell.mismatch.store(true, Ordering::SeqCst);
    };
    let (base, physics) = match onto {
        // The hashes kept with its rows decided what was left out of the import, and the root below takes them as they are.
        // Those kept with its physics need no such check: that root hashes the physics world built from it, every body anew.
        Some(own) if world.tree(&own.world).verify().is_err() => {
            mismatch(Hash::ZERO);
            return None;
        }
        Some(own) => (own.world, own.physics),
        None => (world.empty(), None),
    };
    let physics = physics.as_deref().map(|key| (key, registry));
    let r = match signed_copy(world, config, rate, g, root, import, &base, physics) {
        Ok(r) => r,
        // A record that doesn't check against the signed root is the image's fault, as a root that differs is.
        Err(e) => {
            match e {
                ImportError::RootMismatch { got } => mismatch(got),
                ImportError::BadProof(_) => mismatch(Hash::ZERO),
                _ => {}
            }
            return None;
        }
    };
    history_ready(r, g, root, cell, runner, cancel)
}

/// A history's copy `r` at its base `g`, whose root there is `root` and right: `cell` gets the state and what goes with it, and
/// the copy is set to step on by itself.
fn history_ready<W: WorldModel>(
    mut r: ReplicaImpl<W>,
    g: Frame,
    root: Hash,
    cell: &HistoryCell<W::Saved>,
    runner: Option<Box<dyn ScriptRunner>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Option<ReplicaImpl<W>> {
    let transfer = transfer_of(&r.physics).ok()?;
    let global = Hash(r.physics.physics_hash().ok()?);
    let saved = r.world.save();
    let key = match transfer.is_some() {
        // By group in a world of places, as every other state: nothing could be joined to it else.
        _ if r.saves_by_group() => Arc::new(r.physics.save_by_group(None).ok()?.0),
        true => whole_key(r.physics.save_image().ok()?, &r.physics),
        false => Arc::new(r.physics.save_keyframe(None, r.config.keyframe_min_resting).ok()?.0),
    };
    *cell.key.lock().unwrap_or_else(|e| e.into_inner()) = Some(key);
    *cell.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = W::snapshot_of(&saved, g);
    *cell.base.lock().unwrap_or_else(|e| e.into_inner()) = Some((saved, transfer, global));
    cell.checked.store(true, Ordering::SeqCst);
    // Off the live history for good, as every copy is.
    r.world.set_scratch(true);
    r.reached = g;
    r.stale_rows = None;
    r.vector = Vector::based_on(root);
    if runner.is_some() {
        r.runner = runner;
        r.module_wait = Some(cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(true))));
    }
    Some(r)
}

/// A re-run copy's makings, `Send`, built by [`CopyFrom::build`] off the live thread.
struct CopyFrom<W: WorldModel> {
    /// Where a physics world may stand by for it ([`spare`]).
    spare: spare::Spare,
    world: W,
    config: ReplicaConfig,
    saved: W::Saved,
    physics: SeedPhysics,
    frame: Frame,
    stale: Option<Frame>,
    vector: Vector,
    /// [`ReplicaImpl::handed_logs`].
    logs: (bool, bool),
    /// Whether it writes down what happens ([`notes`]), for the live line once it swaps in.
    notes: bool,
    /// A fork of the live runner (P4b), when the live replica has one.
    runner: Option<Box<dyn ScriptRunner>>,
    /// What came in from other cells, the live replica's own list ([`cells`]).
    arrivals: cells::Arrivals,
    /// As of which frame the live replica's map was laid ([`cells::Cells::laid`]): a copy may lay it anew.
    laid: Option<Frame>,
    /// What comes near whom at its base ([`telling`]); off where nobody asks.
    telling: telling::Telling,
    /// (Tests) A physics read of the copy's that fails, once: its base's rows, or the read under a root.
    #[cfg(test)]
    fault: Option<Frame>,
}

impl<W: WorldModel> CopyFrom<W> {
    /// The copy: this replica's settings, the saved world, a physics world from the image or the key, stepping
    /// `frame` next in scratch mode, with the live runner's fork (P4b; without one a world with scripts refuses to
    /// step, and the job fails). `cancel`: the job's thread's stop flag, which ends a wait for a script module the
    /// copy lacks; `None` on the live thread, which never waits (a set flag: the copy takes the modules already
    /// loaded, and otherwise doesn't step).
    fn build(self, cancel: Option<Arc<AtomicBool>>) -> Option<ReplicaImpl<W>> {
        let mut world = self.world;
        world.restore(&self.saved);
        let settings = world.settings();
        let config = physics_config(self.config.physics, &settings, settings.rate).ok()?;
        let (SeedPhysics::Copy(key, registry) | SeedPhysics::Key(key, registry)) = &self.physics;
        let (physics, passes) = self.spare.at(config, key, registry)?;
        let base = key.clone();
        let mut r = ReplicaImpl::over(world, self.config, physics);
        r.passes.go_on_from(passes);
        // A masked job's copies park bodies: theirs are built and freed.
        r.stands_by = (!r.config.masked_jobs).then(|| self.spare.clone());
        r.copy_base = Some((self.frame, base.clone()));
        r.world.set_scratch(true);
        r.handed_logs = self.logs;
        r.take_notes(self.notes);
        r.frame = self.frame;
        r.reached = self.frame;
        r.stale_rows = self.stale;
        // (M2 F6 E, replica.md 14.2) A base stale at its own grid frame: write that frame's physics rows from its own
        // physics now, as an in-order history's root wrote them there, on the job's thread. Always, scripted or not: a
        // code commit among the job's entries can make the copy scripted mid-run, when its physics is past the base and
        // the rows can no longer be had (a lazy catch-up then read an older grid frame's rows). A key stale from an
        // earlier grid frame is never a base ([`ReplicaImpl::derive`]). A base whose rows can't be read is no base:
        // nothing later could write them.
        #[cfg(test)]
        {
            r.read_fault = self.fault;
        }
        if r.stale_rows == Some(r.frame) {
            let hands = r.world.hands();
            let rows = saved_rows(&base, &hands).or_else(|| live_rows(&r.physics, &hands));
            #[cfg(test)]
            let rows = rows.filter(|_| r.read_fault != Some(r.frame));
            let (rows, part) = rows?;
            r.world.write_physics(&rows, &part);
            RowsFrom::note(&mut r.world, (r.frame, &base), true);
            r.stale_rows = None;
        }
        r.last_kept = Some(base);
        r.cells.arrivals = self.arrivals;
        r.cells.laid = self.laid;
        r.telling = self.telling;
        r.vector = self.vector;
        if self.runner.is_some() {
            r.runner = self.runner;
            r.module_wait = Some(cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(true))));
        }
        Some(r)
    }
}

/// Every bound body's `BodyState` row in `physics`, but the hand bodies and players (`hands`, the replica's own: the
/// world model has no `Body` for them, so no row either; `physics_global` still covers them).
fn body_rows(physics: &PhysicsWorld, hands: &[HandRow]) -> Result<Vec<(ObjectId, BodyStateRow)>, PhysicsError> {
    let digests = physics.body_digests()?;
    let digests = digests.into_iter().filter(|(id, _)| has_row(physics, hands, *id));
    digests.map(|(id, digest)| Ok((id, body_row(physics, id, digest.0)?))).collect()
}

/// The rows and the hash a root needs of `physics`, read as a cut's step reads them. `None` where they can't be.
fn live_rows(physics: &PhysicsWorld, hands: &[HandRow]) -> Option<PhysicsRows> {
    Some((body_rows(physics, hands).ok()?, PhysicsPart::from(&physics.physics_tree().ok()?)))
}

/// [`body_rows`] with no digests: what a script reads of each body ([`WorldModel::write_motion`]).
fn motion_rows(physics: &PhysicsWorld, hands: &[HandRow]) -> Result<Vec<(ObjectId, BodyStateRow)>, PhysicsError> {
    physics
        .objects()
        .filter(|id| has_row(physics, hands, *id))
        .map(|id| Ok((id, body_row(physics, id, [0; 32])?)))
        .collect()
}

/// [`body_rows`] and the physics hash of a saved state, read from it alone: nothing is built or restored, and only the
/// groups whose hashes nobody asked for before are hashed. `None` for a whole keyframe, whose bodies mostly move.
fn saved_rows(key: &Keyframe, hands: &[HandRow]) -> Option<PhysicsRows> {
    let Keyframe::Grouped(image) = key else { return None };
    let part = PhysicsPart::from(&image.physics_tree()?);
    let row = |(id, row): (ObjectId, Option<pe_physics::BodyRow>)| Some((id, saved_row(hands, id, row)?));
    Some((image.body_rows_since(None).into_iter().filter_map(row).collect(), part))
}

/// A state whose rows were written for a root, and the image they are of: what the next such state starts from.
struct Rooted<S> {
    world: S,
    image: Arc<Keyframe>,
    global: Hash,
    /// The hands then: a body that becomes one, or stops being one, has another row and hasn't changed.
    hands: Vec<ObjectId>,
}

/// Writes the rows and the hash a root needs into `world`, whose physics `image` is, from the image alone ([`saved_rows`]).
/// Where `last` fits, only the bodies that changed since are looked at. Gives back what the next one starts from, or
/// `None`, with nothing written, for a whole keyframe.
fn write_saved_rows<W: WorldModel>(
    world: &mut W,
    image: &Arc<Keyframe>,
    last: Option<&Rooted<W::Saved>>,
) -> Option<Rooted<W::Saved>> {
    let hands = world.hands();
    let ids: Vec<ObjectId> = hands.iter().map(|h| h.hand).collect();
    let Keyframe::Grouped(now) = &**image else { return None };
    let part = PhysicsPart::from(&now.physics_tree()?);
    let kept = match last.map(|l| (l, &*l.image)) {
        Some((last, Keyframe::Grouped(before))) if last.hands == ids => {
            let row = |(id, row): (ObjectId, Option<pe_physics::BodyRow>)| (id, saved_row(&hands, id, row));
            let rows: Vec<_> = now.body_rows_since(Some(before)).into_iter().map(row).collect();
            world.write_physics_since(&last.world, &rows, &part, &ImageBodies { image: now, hands: &hands })
        }
        _ => false,
    };
    if !kept {
        world.write_physics(&saved_rows(image, &hands)?.0, &part);
    }
    Some(Rooted { world: world.save(), image: image.clone(), global: part.global, hands: ids })
}

/// What a world's body rows were written from ([`WorldModel::note_rows`]): the keyframe, and the hands then, whose bodies have
/// no row. What changed since is found from it, wherever the state has gone meanwhile: a rollback, a swap, a kept state.
struct RowsFrom {
    /// The keyframe's frame.
    at: Frame,
    image: Arc<Keyframe>,
    hands: Vec<ObjectId>,
    /// Whether the rows are this very keyframe's, or have been written since for what had changed.
    exact: bool,
}

impl RowsFrom {
    fn of<W: WorldModel>(world: &W) -> Option<&RowsFrom> {
        world.rows_of()?.get()
    }

    /// Notes that `world`'s rows were written from the keyframe `image` of frame `at`, or, not `exact`, from a later state of
    /// its line.
    fn note<W: WorldModel>(world: &mut W, (at, image): (Frame, &Arc<Keyframe>), exact: bool) {
        let hands = world.hands().iter().map(|h| h.hand).collect();
        world.note_rows(Some(RowsOf::new(RowsFrom { at, image: image.clone(), hands, exact })));
    }

    /// The bodies that are a hand's now or were then, and not both.
    fn hands_changed(&self, hands: &[HandRow]) -> Vec<ObjectId> {
        let now: BTreeSet<ObjectId> = hands.iter().map(|h| h.hand).collect();
        now.symmetric_difference(&self.hands.iter().copied().collect()).copied().collect()
    }
}

/// The bodies of a grouped keyframe, with the rows a root has for them.
struct ImageBodies<'a> {
    image: &'a pe_physics::GroupedImage,
    hands: &'a [HandRow],
}

impl SavedBodies for ImageBodies<'_> {
    fn after(&self, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        self.image.bodies_after(after, most)
    }

    fn row(&self, id: ObjectId) -> Option<BodyStateRow> {
        saved_row(self.hands, id, self.image.body_row(id))
    }
}

/// A body's row from a saved state's, if it has one ([`has_row`]).
fn saved_row(hands: &[HandRow], id: ObjectId, row: Option<pe_physics::BodyRow>) -> Option<BodyStateRow> {
    let b = row.filter(|b| !b.player && !hands::is_hand(hands, id))?;
    let (linear, angular, awake, sleep_time) = (b.linear, b.angular, b.awake, b.sleep_time);
    Some(BodyStateRow { linear, angular, awake, sleep_time, digest: b.digest.0 })
}

/// Takes the note of what its body rows are from out of a state that is kept for long, unless that is its own `image`.
fn forget_other_rows<W: WorldModel>(saved: &mut W::Saved, image: &Arc<Keyframe>) {
    W::forget_rows_of(saved, &|of| of.get().is_some_and(|from: &RowsFrom| Arc::ptr_eq(&from.image, image)));
}

/// Whether a bound body has a `BodyState` row ([`body_rows`]).
fn has_row(physics: &PhysicsWorld, hands: &[HandRow], id: ObjectId) -> bool {
    !(hands::is_hand(hands, id) || physics.is_player(id))
}

/// The row of a bound body as a root has it. One that stands still where nobody is counts as awake, as it was when it stopped: so has
/// every saved state it (pe-physics' `still.rs`), and that it stands is kept beside.
fn body_row(physics: &PhysicsWorld, id: ObjectId, digest: [u8; 32]) -> Result<BodyStateRow, PhysicsError> {
    let (linear, angular) = physics.velocity(id)?;
    let awake = physics.is_awake(id)? || physics.stands(id);
    Ok(BodyStateRow { linear, angular, awake, sleep_time: sleep_time_of(physics, id), digest })
}

/// The body's sleep timer, read from Box3D's body (pe-physics has no accessor yet; the digest covers it too).
/// A root log record from a root's groups and leaves and its table rows' take (L4, and L4 (b)'s ruling E).
fn cut_record(
    groups: Vec<pe_physics::GroupDigest>,
    leaves: Vec<(ObjectId, Option<Hash>)>,
    rows: crate::world::CutRowsRec,
) -> crate::rootlog::CutRecord {
    crate::rootlog::CutRecord {
        groups: Arc::new(groups),
        leaves: Arc::new(leaves),
        rows: Arc::new(rows.rows),
        take: rows.take,
        base: rows.base,
    }
}

fn sleep_time_of(physics: &PhysicsWorld, id: ObjectId) -> f32 {
    let body = physics.body_id(id).and_then(|b| usize::try_from(b.index1 - 1).ok());
    body.and_then(|i| physics.raw().bodies.get(i)).map_or(0.0, |b| b.sleep_time)
}

/// A masked job's copy, the check's whole copy, the base's physics at K (its dry run's), and the seeds the state at
/// K added, by digest and by leaf ([`crate::l4mask::k_seeds`]).
/// A masked job's start: the masked copy, the check's whole copy, the base's physics at K, the seed counts, the tail
/// keys, and the base's whole state at K ([`KState`]) with, when the check's whole copy is built, whether it is that
/// copy's state at K (physics hash and vector).
type MaskBuilt<W> = (
    ReplicaImpl<W>,
    Option<ReplicaImpl<W>>,
    PhysicsWorld,
    (usize, usize, usize),
    (usize, usize),
    (Option<KState<W>>, Option<bool>),
);

/// L4 piece 7: the base's whole state at K (its world, its physics image, its vector), kept by a masked job as a whole
/// job keeps its base: a masked copy is parked from its start and can save no whole state below P0, so without it the
/// swap hands none at or below a follow-up's change in [K, P0) and B1's pin misses.
pub(crate) type KState<W> = (<W as WorldModel>::Saved, Arc<Keyframe>, Vector);

/// What a masked job starts from ([`ReplicaImpl::mask_start`]).
struct MaskStart<W: WorldModel> {
    masked: CopyFrom<W>,
    twin: Option<CopyFrom<W>>,
    p0: Frame,
    p0_world: W::Saved,
    live_k_world: W::Saved,
    key_k: Arc<Keyframe>,
    live_k: Arc<Keyframe>,
    registry: Arc<pe_physics::RegistrySnapshot>,
    physics: pe_physics::PhysicsConfig,
    old: Arc<LiveEntryLog>,
    roots: crate::rootlog::RootLog,
    /// L4's default-on piece 4's probe: every cut in (K, P0] the chase roots but has no record for, with what the live
    /// replica held there ([`crate::l4mask::Masked::no_record`]).
    no_record: BTreeMap<Frame, String>,
    /// The live ring's keyframes over [K, P0] a joiner's rewind can restore from (L4 piece 5, [`crate::l4mask`]),
    /// with the tail keys the change dropped ([`ReplicaConfig::masked_tail_keys`]).
    keys: BTreeMap<Frame, (W::Saved, Arc<Keyframe>)>,
    /// Of those, the dropped tail keys: how many, and their bytes as the ring counts them ([`capped_bytes`]).
    tail: (usize, usize),
    /// The live physics log's steps over [K, P0) (L4 piece 5, crate::physlog).
    phys: Arc<crate::physlog::PhysLog>,
    /// P0's keyframe (a rewind's fresh physics).
    p0_key: Arc<Keyframe>,
    /// The removed entries' old touches and the added entries' declared ones.
    seeds: Vec<ObjectId>,
}

impl<W: WorldModel> MaskStart<W> {
    /// On the job's thread: the seeds (groups whose digest at K differs between the base and the live history,
    /// objects whose leaf there differs, and the entries' touches), the copy at P0 with its reach restored to K and
    /// the rest parked, and its masked chase. `None`: the job runs whole (a whole keyframe, a reach too large, a
    /// refusal).
    fn build(self, cancel: Option<Arc<AtomicBool>>) -> Result<MaskBuilt<W>, &'static str> {
        let refused = "refused";
        let mut base =
            PhysicsWorld::from_keyframe_with(self.physics, &self.key_k, &self.registry).map_err(|_| refused)?;
        let live = PhysicsWorld::from_keyframe_with(self.physics, &self.live_k, &self.registry).map_err(|_| refused)?;
        let (ours, theirs) = (base.group_digests().map_err(|_| refused)?, live.group_digests().map_err(|_| refused)?);
        let base_leaves = W::leaves_of(&self.masked.saved).ok_or("model_has_no_leaves")?;
        let k_leaves = W::leaves_of(&self.live_k_world).ok_or("model_has_no_leaves")?;
        let (digest, leaf) = crate::l4mask::k_seeds(&ours, &theirs, &base_leaves, &k_leaves);
        // L4 (b), ruling E: a table row differing at K between the base and the live history seeds the object its key
        // names (@fable-reviewer's change 1), and the rows' seed is the live history's cut base at K.
        let base_rows = W::object_rows_of(&self.masked.saved).ok_or("model_reports_no_rows")?;
        let live_rows = W::object_rows_of(&self.live_k_world).ok_or("model_reports_no_rows")?;
        let rowed = crate::l4mask::row_seeds(&base_rows, &live_rows);
        let k_rows = W::cut_base_rows_of(&self.live_k_world);
        // A parked player's ground row (red C), which lapses in the copy, comes from the root log at every cut (ruling E
        // replaced the interim rule that reached every grounded player from K).
        let counts = (digest.len(), leaf.len(), rowed.len());
        let seeds: BTreeSet<ObjectId> = self.seeds.iter().copied().chain(digest).chain(leaf).chain(rowed).collect();
        let k = self.masked.frame;
        // Piece 7: the base's world and vector at K (the copy's world is the base's at K; its physics, below).
        let k_world = self.masked.stale.is_none().then(|| (self.masked.saved.clone(), self.masked.vector.clone()));
        let mut r = self.masked.build(cancel.clone()).ok_or("no_copy")?;
        // L4 (b): the seeds closed under body nesting in the world at K (@fable-reviewer), so the chase doesn't open
        // with a join and a rewind; each step's nesting join is the net for what the restore's groups add.
        let seeds: Vec<ObjectId> = seeds.into_iter().collect();
        let kin = r.world.nesting_of(&seeds).ok_or("model_reports_no_nesting")?;
        let seeds: Vec<ObjectId> = (seeds.into_iter().chain(kin).collect::<BTreeSet<_>>().into_iter())
            .filter(|&id| r.physics.has_body(id))
            .collect();
        let reach = match r.physics.restore_in_place(&self.key_k, &seeds, crate::l4dry::WHOLE_ABOVE) {
            Ok(pe_physics::InPlace::Restored { reach, .. }) => reach,
            Ok(pe_physics::InPlace::Whole) => return Err("whole_key_at_k"),
            Ok(pe_physics::InPlace::TooLarge { .. }) => return Err("too_large"),
            Err(_) => return Err("restore_refused"),
        };
        // L4 piece 5's ghosts (@engine-architect's ruling A): every parked shape's ghost starts at its box in K's
        // keyframe (the replaced history's pair test read it entering K's step), and the chase moves it on by the
        // replaced history's move rows. A ghost needs its body in the copy (built at P0) for the whole window: a
        // body the replaced history had at K but not at P0 (removed in between), or made after K, or any body its
        // move log names that the copy lacks, has no ghost for part of the window, so the job runs whole.
        let k_boxes = self.key_k.shape_tree_boxes().ok_or("whole_key_at_k")?;
        let at_k: BTreeSet<ObjectId> = k_boxes.iter().map(|&(id, _, _)| id).collect();
        let parked: Vec<ObjectId> = r.physics.objects().filter(|id| r.physics.is_parked(*id)).collect();
        if parked.iter().any(|id| !at_k.contains(id))
            || at_k.iter().any(|id| !reach.contains(id) && !r.physics.has_body(*id))
        {
            return Err("ghost_lifetime");
        }
        if self.phys.objects_moved().any(|id| !r.physics.has_body(id)) {
            return Err("ghost_lifetime");
        }
        for (id, place, b) in k_boxes.into_iter().filter(|(id, _, _)| !reach.contains(id)) {
            r.physics.set_parked_shape_bounds(id, place, b.lower, b.upper).map_err(|_| "ghost_refused")?;
        }
        let data = crate::l4mask::MaskData {
            p0: self.p0,
            p0_world: self.p0_world,
            old: self.old,
            roots: self.roots,
            k_leaves,
            k_rows,
            no_record: self.no_record,
            keys: self.keys,
            phys: self.phys,
            p0_key: self.p0_key,
            registry: self.registry.clone(),
        };
        let tail = self.tail;
        let bodies: Vec<ObjectId> = r.physics.objects().collect();
        r.set_masked(crate::l4mask::Masked::new(k, data, &reach, bodies.into_iter()));
        let twin = match self.twin {
            Some(t) => Some(t.build(cancel).ok_or("no_copy")?),
            None => None,
        };
        // Piece 7: the base's whole state at K, its physics from K's keyframe (the one the reach restores from),
        // written against the copy's registry so the copy restores it, and the swap hands it with its own registry.
        // Not from a base with stale rows (a handed-over state carries none); a refused image keeps none.
        let k_state = k_world.and_then(|(world, vector)| {
            let image = r.physics.adopt_image(&mut base).ok()?;
            Some((world, whole_key(image, &base), vector))
        });
        let k_equal = k_state.as_ref().zip(twin.as_ref()).map(|((_, _, vector), t)| {
            let hash = |p: &PhysicsWorld| p.physics_hash().ok();
            hash(&base).is_some() && hash(&base) == hash(&t.physics) && vector.same_history(&t.vector)
        });
        Ok((r, twin, base, counts, tail, (k_state, k_equal)))
    }
}

/// At most this many cut frames keep their keyframe for a vote after a re-step left their root to it (E3,
/// [`Ring::owe`]): 3.2 s of cuts at 0.1 s, 51 MB at 500 balls (1.6 MB a keyframe). A healthy session votes each cut
/// well within that; a longer stall votes at every cut, which settles them, and past the bound a vote re-steps from an
/// older keyframe.
const OWED_KEPT: usize = 32;

/// And at most this many bytes of them in all (@design-reviewer's L2 on 096fc0f2): at the 11-27 limits a keyframe can
/// be ~160 MB, so 32 of them would pin ~5 GB in a stall. The newest is always kept.
const OWED_BYTES: usize = 128 << 20;

/// The live entry log's bytes at most ([`ReplicaConfig::masked_jobs`]): past it the oldest frames go, and a job whose
/// base is below what the log still covers runs whole (counted).
const ENTRY_LOG_BYTES: usize = 16 << 20;

/// The ended jobs' records a replica keeps ([`ReplicaImpl::l4_job_costs`]): the first this many, so a long run's
/// memory stays bounded.
const JOB_RECORDS: usize = 4096;

/// What a masked copy's chase did ([`ReplicaImpl::masked_end`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaskedEnd {
    /// The frame it handed over at (P0), or the violation's frame.
    pub at: Frame,
    pub violation: Option<crate::l4mask::Violation>,
    /// Reached bodies, leaf-sourced bodies, entries whose effects were skipped and applied.
    pub reach: usize,
    pub leafed: usize,
    pub skipped: u64,
    pub applied: u64,
    /// Cut-grid frames it passed unrooted: not signature frames ([`crate::l4mask`]; M2 F6, step 4's fix 1).
    pub unrooted: u64,
    /// L4 (b): entries that read a leaf-sourced object's stale-capable record, and the distinct objects so read; of
    /// those entries, the ones the exemption test let stand, and the ones whose reads joined.
    pub stale_reads: (u64, usize),
    pub read_exempt: u64,
    pub read_joined: u64,
    /// L4's default-on piece 3, window 2: leaf-sourced records `end_frame` wrote with clean inputs (lost at P0).
    pub end_frame_leaf_writes: u64,
    /// L4 (b), ruling E: the bytes of the replaced history's table rows it held over the cuts it read
    /// (@fable-reviewer's Low: a feed-heavy scene's measure).
    pub row_state_bytes: usize,
}

/// A masked copy's own state at a frame (piece 5's F1, [`ReplicaImpl::save_masked_state`]).
pub(crate) struct MaskedState<S> {
    /// The reach's groups, saved while the rest was parked.
    image: Arc<pe_physics::GroupedImage>,
    world: S,
    vector: Vector,
    masked: crate::l4mask::Masked<S>,
}

/// What a masked copy's rewind did ([`ReplicaImpl::rewind_masked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rewound {
    /// Masked on from g, with this many bodies newly reached.
    Masked(usize),
    /// Whole from g.
    Whole,
}

/// A taken root's group digests and refreshed leaves (crate::rootlog).
type CutParts = (Vec<pe_physics::GroupDigest>, Vec<(ObjectId, Option<Hash>)>);

/// The live physics log's bytes at most (crate::physlog): past it the oldest frames go, and the logs' coverage rises.
const PHYS_LOG_BYTES: usize = 16 << 20;

/// The live root log's bytes at most (crate::rootlog): past it the oldest cuts go, and the logs' coverage rises.
const ROOT_LOG_BYTES: usize = 16 << 20;

/// The live history's applied entries for masked jobs' seeds: each one's identity, outcome hash and touched bodies.
pub(crate) type LiveEntryLog = crate::reach::EntryLog<EntryRef, u64, ObjectId>;

/// A live entry log's bytes as charged: each record (its identity, outcome and set) and each touched body.
fn entry_log_bytes(log: &LiveEntryLog) -> usize {
    let (entries, touched) = log.sizes();
    entries * std::mem::size_of::<crate::reach::Applied<EntryRef, u64, ObjectId>>()
        + touched * std::mem::size_of::<ObjectId>() * 2
}

/// The cut intervals of the newest votes whose cuts all keep their snapshots; past them, two per doubling of age (4.1).
const HELD_DENSE: u64 = 4;

/// Where a re-step for a root at a cut starts.
#[derive(Clone, Copy, Debug)]
enum Start {
    /// The newest ring keyframe at or before this frame.
    Ring(Frame),
    /// (M2 F6 E) A derived state, or the first state, at this frame: under my own predicted code, the newest kept state
    /// below the preview's first frame, which never ran it.
    Derived(Frame),
}

/// (M2 F6 E) The kept states below the floor a re-step of a set tries as its base, newest first, before it refuses.
const BASE_TRIES: usize = 4;

/// C's counts ([`pe_seams::RerunStatus`]'s `root_*`).
#[derive(Clone, Copy, Debug, Default)]
struct RootStats {
    slices: u64,
    frames: u64,
    longest_ns: u64,
    longest_frames: u64,
    dropped: u64,
    /// Works finished in a call for another cut (carried to completion instead of restarted).
    carried: u64,
    longest_walk_ns: u64,
    dropped_walking: u64,
    dropped_frames: u64,
    /// Drops by reason ([`pe_seams::RootDrops`]).
    drops: pe_seams::RootDrops,
}

/// (M2 A4, @engine-architect's (c)) The replica's teardown ends its job threads: the running job is dropped, and every
/// dropped job's thread joined, so none outlives the session.
impl<W: WorldModel> Drop for ReplicaImpl<W> {
    fn drop(&mut self) {
        // A copy's physics world stands by for the next one, unless its last step may have stopped half-way.
        if let Some(spare) = self.stands_by.take().filter(|_| !std::thread::panicking())
            && let Ok(empty) = PhysicsWorld::new(PhysicsConfig { workers: 1, ..*self.physics.config() })
        {
            let physics = std::mem::replace(&mut self.physics, empty);
            drop(spare.put(physics, self.passes.hand_on()));
        }
        drop(self.rerun.take());
        self.play.end(&self.reaper);
        self.sig_roots.end(&self.reaper);
        self.reaper.join_all();
    }
}

/// The state of a joined world, as it went in.
type JoinedState = (pe_world::World, Arc<Keyframe>);

/// A world that stays as it is, with where all lies in it. Asked for each time, the places that all copies of a world share would follow it back to that state, and then forward again.
type KnownWorld = (pe_world::World, pe_world::places::Places);

/// The replica over a world model `W` and pe-physics.
pub struct ReplicaImpl<W: WorldModel> {
    world: W,
    physics: PhysicsWorld,
    config: ReplicaConfig,
    domain: DomainId,
    rate: SimRate,
    dt: f32,
    origin: Pos,
    frame: Frame,
    reached: Frame,
    /// Where [`Self::check_a_resting_body`] stopped.
    resting_at: Option<ObjectId>,
    /// What of the world came and is to go ([`cells`]).
    cells: cells::Cells,
    cell_counts: cells::CellCounts,
    /// What happened in each frame, while it is written down ([`notes`]).
    diary: Option<Box<notes::Notes>>,
    /// The first frame that this side doesn't share with somebody who fell silent ([`ReplicaImpl::apart`]).
    apart: Option<Frame>,
    /// Each frame from which on somebody fell silent since then ([`notes::Close`]).
    partings: BTreeSet<Frame>,
    /// The frame of each parting since the first one, in the order in which they were noticed.
    parted_at: Vec<Frame>,
    /// Who went on without this player ([`Self::note_since_missed`]), until [`Self::together`].
    missed_by: BTreeMap<MemberKey, returning::Missed>,
    /// Since when places here are used without their real state ([`ReplicaImpl::used_since`]).
    /// The frame that was named, and the one from which on it is written down.
    used: Option<(Frame, Frame)>,
    /// The same of the first edit that may still be refused for everybody ([`ReplicaImpl::may_leave_out_from`]).
    may_leave: Option<(Frame, Frame)>,
    /// The time before the last joining as both sides' history, for whoever is still away, and that of the one that is on its way in
    /// ([`joined`]).
    before: Option<joined::Before>,
    joins_before: Option<(Hash, joined::Before)>,
    /// Who is where at the base of the joined world with this root, until it is in ([`Self::began_with`]).
    joins_with: Option<(Hash, pe_seams::presence::Presences)>,
    /// This machine's own side as it was before the last joining went in as of that frame, and the same of one that is on its way in.
    was_apart: Option<(Frame, joined::Was)>,
    /// What this machine's own world had in places that are on their way since a joining ([`ReplicaImpl::keep_own`]), the last joining last.
    /// Each with the first frame of the time apart that ended then.
    own_before: Vec<(Frame, cells::Arrival)>,
    /// The frame at which nobody was apart from here any more, the last time ([`Self::together`]): of what was done before there are no notes left.
    together_at: Option<Frame>,
    joins_was: Option<(Hash, Frame, joined::Was)>,
    /// While that world is still stepped, the first time a return goes in: the places of which nothing counts that comes from others ([`Self::leaves_out_now`]),
    /// and that world as it went in, with where all lies in it.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    joins_out: Option<(Hash, Arc<BTreeSet<pe_seams::CellKey>>, pe_world::places::Places, JoinedState)>,
    /// Once it is in: those places, that world, and whose own return isn't in yet; `None` before the driver has said who. Nothing at all once everybody's is ([`Self::is_known_by_return`]).
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    returned: Option<(Arc<BTreeSet<pe_seams::CellKey>>, KnownWorld, Option<BTreeSet<MemberKey>>)>,
    /// [`pe_seams::returning::Returns::others_may_be_out`].
    others_out: bool,
    /// [`pe_seams::returning::Returns::others_behind`].
    others_behind: BTreeSet<MemberKey>,
    /// (Regions, step 4a) Who is silent, as the physics here knows it ([`silent`]).
    silence_seen: Option<Arc<silent::Silence>>,
    telling: telling::Telling,
    finding: finding::Finding,
    linking: linking::Linking,
    /// Where [`Self::check_motion_rows`] stopped.
    motion_rows_at: [Option<ObjectId>; 2],
    /// Whether the step under way wrote the body rows of the state it ends in: its keyframe is noted as what they are from.
    rows_fresh: bool,
    /// What the live state stepped ([`Vector`]): the entries stamped below `frame` its history applied.
    vector: Vector,
    /// The largest history horizon the source has given ([`EntrySource::horizon`]; v0.1.3 P2), and how many times it
    /// gave a lower one, which never lowers it here: history trimmed below the old horizon is gone.
    horizon: Option<Frame>,
    horizon_regressions: u64,
    /// Changes reported below the tail while the horizon is `Some`: the source broke its promise (a protocol fault
    /// too, below the floor). The tail's state stays; its vector then fails the base rule.
    horizon_violations: u64,
    /// The tail last reported to the source ([`EntrySource::keep_from`]): it never goes back while the horizon is
    /// `Some`, outside an import, which starts a new history (@engine-architect's M3).
    reported_tail: Option<Frame>,
    /// Derived states (P2): ring keyframes kept when the trim lets them go, at most one per [`KeptPolicy`] slot, while
    /// the horizon is `Some`. Bases for re-runs only, never for votes, imports or joins, so they keep the keyframe's
    /// world save and image and need no canonical transfer (@engine-architect). Their image bytes count against the
    /// kept states' byte cap; the world save's own bytes (its state tree, shared copy-on-write) aren't counted, so the
    /// cap undercounts them.
    derived: BTreeMap<Frame, Key<W::Saved>>,
    derived_bytes: usize,
    /// The world's first state (frame 0, or my last import's cut), the last resort of the note's 2.3: kept whatever
    /// the horizon (one world save and image), so a source may say `None` until it knows (@engine-architect's M1), and
    /// exempt from every cap.
    first: Option<(Frame, Key<W::Saved>)>,
    /// (M2 F6, replica.md 14.2) The time floor, with `ReplicaConfig::time_floor`: the grid frame at or below
    /// `present - min(D_on, D_cap)` the floor last moved to. It only moves up; an import resets it to its frame.
    time_floor: Frame,
    ring: Ring<Key<W::Saved>>,
    /// Roots at cut-grid frames of the live history, from the floor.
    live: BTreeMap<Frame, Hash>,
    /// The newest grid frame whose `BodyState` rows the world model lacks, as [`Key::stale`] (E3).
    stale_rows: Option<Frame>,
    /// The physics world that stands by for the next copy; and in a copy, where its own goes in the end ([`spare`]).
    spare: spare::Spare,
    stands_by: Option<spare::Spare>,
    /// A copy's base, with its frame ([`CopyFrom::build`]).
    copy_base: Option<(Frame, Arc<Keyframe>)>,
    /// The last state a copy kept ([`ReplicaImpl::save_state`]) or went back to, or its base: the next one shares with it.
    last_kept: Option<Arc<Keyframe>>,
    /// [`ReplicaImpl::motion_counts`].
    motion_read: u64,
    rows_caught_up: u64,
    /// The cut frame a step off the live history leaves its root out at ([`Self::leave_out_root`]).
    left_out: Option<Frame>,
    /// The first frame whose live state a late pose's preview wrote ([`Self::preview_late_poses`]; pe-app's coalescer,
    /// @ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi): from there up the live history is
    /// no cut's, as under my own predicted code (C4), until a rollback, swap or import replaces it from a state that
    /// never had the preview.
    set_from: Option<Frame>,
    /// The lowest stamp of the entries whose preview `set_from` marks: a rollback to a key above it never steps them
    /// ([`RerunCounts::above_preview`]). `None` where `set_from` is.
    previewed_low: Option<Frame>,
    /// The hands and bodies previews wrote in the live history or in a kept key: a replay of only what a change reaches
    /// takes them as seeds, since a preview differs from a re-step and is no entry of either
    /// (@ticket:primordial-engine/re-solve-step-4-design-replay-only-what-a-change). Emptied only once no state holds a
    /// preview ([`Self::end_previewed_ids`]); one id too many only makes a reach larger.
    previewed_ids: BTreeSet<ObjectId>,
    /// Advances that previewed a late pose ([`Self::preview_late_poses`]).
    previewed: u64,
    /// The hands a preview wrote, each with its newest pose's stamp, the frame its span and coast end, its place, and
    /// the distance a frame its newest two poses moved, capped at the coast's speed: a live frame `f` below the coast's
    /// end drives the body to the place plus that distance times `f` less the stamp, which is where a step of the pose
    /// and the coast since would have left it ([`HandRow::body_target`]; ruling @coordinator-opus after
    /// @fable-reviewer). Each advance's preview sets them anew for the hands it wrote, so an advance with no newer pose
    /// coasts the body by the ordinary rule at the velocity the last one left it; a rollback, swap or import clears
    /// them, so no re-step drives to them.
    body_targets: BTreeMap<ObjectId, (Frame, Frame, Pos, [f64; 3])>,
    /// The last `take_root`'s parts, with a probe (crate::costs): the physics rows and hash, the write into the
    /// world model with its tree cache refresh, and the root's hash.
    root_split: [u64; 3],
    /// The last take_root's hash of the physics, for a snapshot of that state.
    taken: Option<Taken>,
    /// The ids of the entries each live frame stepped, in apply order, from the floor.
    stepped: BTreeMap<Frame, Vec<EntryRef>>,
    /// The outcome told for each entry, with each frame's digest of them (crate::outcomes).
    outcomes: crate::outcomes::Outcomes,
    /// Swaps' changed records waiting to be noted, oldest install first ([`NoteBatch`]), how many a drain reads per
    /// advance, and the newest final frame the views were told (a drained record below it corrects a final verdict).
    notes: std::collections::VecDeque<NoteBatch>,
    note_budget: usize,
    final_told: Frame,
    held: BTreeMap<Hash, Held<W::Saved>>,
    /// With masked jobs on, the live history's applied entries by frame ([`LiveEntryLog`]), complete from
    /// `entry_log_from` (raised by its byte cap, the tail's trim and an import).
    entry_log: Option<LiveEntryLog>,
    entry_log_from: Frame,
    /// An off-loop copy's steps log their entries too (a masked job's dry run compares the copy's log with the live
    /// one; [`crate::offloop::OffLoop::log_entries`]).
    entry_log_off_loop: bool,
    /// With masked jobs on, the live root log (crate::rootlog): each taken root's group digests and refreshed leaves,
    /// complete from `entry_log_from` like the entry log, and kept under the same rules.
    root_log: Option<crate::rootlog::RootLog>,
    /// With masked jobs on, the live physics log (crate::physlog): each step's couplings and moves, complete from
    /// `entry_log_from` like the entry log, and kept under the same rules.
    phys_log: Option<crate::physlog::PhysLog>,
    /// The physics log is complete from here (raised by its byte cap, a swap that handed none and an import).
    phys_log_from: Frame,
    /// Swaps that handed no physics log (a copy that chased masked, F3 (i)): its coverage rose to T.
    phys_log_unspliced: u64,
    /// The ring's tail keyframes the last reported change dropped above its frame, for the job it starts
    /// ([`ReplicaConfig::masked_tail_keys`]); the job takes them (it owns them from then on), and the next start
    /// attempt clears them either way.
    dropped_tail: BTreeMap<Frame, (W::Saved, Arc<Keyframe>)>,
    /// The last root's group digests and leaves (`take_root_at`), for the root log when that root is the line's.
    last_cut: Option<CutParts>,
    /// The group digests `physics_rows` composed, until `take_root_at` takes them.
    cut_groups: Option<Vec<pe_physics::GroupDigest>>,
    /// A masked job's copy, while it chases K..P0 (crate::l4mask); and what its chase did, once it ended at P0.
    masked: Option<Box<crate::l4mask::Masked<W::Saved>>>,
    masked_end: Option<MaskedEnd>,
    /// L4's default-on piece 4: piece 3's two windows' time over the masked frames (window 1's check, window 2's save
    /// and check), from `set_masked` on.
    nonentry_ns: [u64; 2],
    /// L4's default-on piece 3, window 2: the leaf-sourced records the masked chase's `end_frame` wrote with clean
    /// inputs, from `set_masked` on. Here rather than on the chase's state, which a rewind restores: a frame stepped
    /// again counts again, and the count outlives a whole rewind.
    end_frame_writes: u64,
    /// The last root's `physics_global` (a masked job's check compares it).
    last_global: Option<Hash>,
    /// L4 piece 3: what the job about to start is handed for its dry run ([`crate::l4dry`]), and the reports of the
    /// jobs that ran one.
    pending_dry: Option<crate::l4dry::DryIn>,
    /// The masked jobs' reports (L4 piece 4), oldest first.
    l4_masked: Vec<crate::rerun::MaskReport>,
    /// Every ended job's record (L4's default-on piece 4, [`Self::l4_job_costs`]), and how many the L4 log was given.
    /// `rerun_mask`: the running job's masked report, once a tick took it.
    l4_jobs: Vec<crate::rerun::JobRecord>,
    rerun_mask: Option<crate::rerun::MaskReport>,
    l4_jobs_logged: usize,
    l4_dry: Vec<crate::l4dry::DryReport>,
    /// My roots at cuts not final yet, by cut.
    voted: BTreeMap<CutRef, Hash>,
    /// Final cuts within `T_keep`, oldest first, with my root at each.
    finals: VecDeque<(CutRef, Hash)>,
    /// My root at a cut I diverged at, until a later finalize agrees.
    diverged: Option<(CutRef, Hash)>,
    /// The cuts a rung-1 replay was asked for that are not final yet: a root split's (divergence.md 5). While the
    /// episode lasts, a peer may fetch my root at the split's cut (11.1 there), so its snapshot is never thinned (4.1).
    split_cuts: BTreeSet<CutRef>,
    /// The cut of my last import (rung 2 or joining) and my root there, until the floor reaches it. The replica
    /// keeps no history below it: its physics world is new, and older keyframes cannot be restored into it.
    imported: Option<(CutRef, Hash)>,
    /// Row B (v0.1.3's joiner refresh, the design note's 4): the last import's frame (kept after `finalize` clears
    /// `imported`) and its cut heads, by chain; the entries past
    /// them stamped below its frame that came since (chain -> lowest such seq), which the imported state lacks; and the
    /// newest cut asked of me that includes one (the trait's refresh call, gone in F6's cut retirement). Such a cut
    /// gets no root of mine until an import at or past it brings them (never a wrong root, never a fault).
    import_at: Option<Frame>,
    /// (Regions) The frame at which this world began with what somebody else gave, for a player who wasn't in it before. Not where the
    /// history was put together anew, or fetched, for somebody who was: `import_at` is that frame too.
    began_at: Option<Frame>,
    /// This player has just come in, and what the others did since that world is still coming. Not for whoever was there already: they go over or look, and have it all.
    loads: Option<Loads>,
    /// (Tests) At this frame, once, something from that many frames before can't be stepped again ([`Self::losing_at`]).
    loses: Option<(Frame, u64)>,
    /// (Tests) [`Self::lacking_at`].
    lacks_then: Vec<(Frame, u64, (ChainId, u64))>,
    import_heads: BTreeMap<ChainId, u64>,
    /// (M2 F1) The last import's heads with their entry ids: the base a state's absolute heads build on (design note
    /// 2.2, "it must be absolute").
    import_chain_heads: Vec<ChainHead>,
    /// (S2 v1.33) Where `note_lacked`'s next by-chain read starts, per chain: the highest seq read since the last import
    /// (its heads to begin with) and the ranges at or below it that no read found yet. Every seq at or below a chain's
    /// `after`, outside its holes, has been read and is in `lacked` or held by the current line.
    lacked_read: BTreeMap<(MemberKey, ChainId), pe_seams::ChainRead>,
    /// (S2 v1.34) Per chain, the source's predicted path's entry id at the read's `after` (the import's head to begin
    /// with), or `None` where it isn't known. A chain is hash-linked, so when the path holds another entry there, or no
    /// longer reaches it, the path moved below the cursor, and the chain is read again from the import's head
    /// (`RerunCounts::lacked_rereads`). A move above `after` changes nothing here: the read hasn't passed it.
    lacked_ids: BTreeMap<(MemberKey, ChainId), Option<pe_seams::EntryRef>>,
    /// (M2 F1) The root of the state my last import installed, the base its vectors count from: kept after the
    /// import's cut goes final (`imported` is cleared then), so an imported member keeps recording (M1).
    import_root: Option<Hash>,
    /// (M2 F1) Each chain's author, from the entries stepped here or fed to a re-run's copy (M3).
    chain_authors: BTreeMap<ChainId, MemberKey>,
    /// (M2 F1) Signature frames passed without a record (heads that couldn't be made absolute), records dropped for a
    /// root that can't be had, and `root_of_set` answers refused for a state whose heads aren't the set asked for.
    sig_counts: SigCounts,
    /// The local member's feet at the newest frame stepped, and what re-steps of that frame moved them
    /// ([`Self::note_own_feet`]).
    own_feet: (Option<(Frame, Pos)>, pe_seams::OwnFeet),
    /// (M2 F6 E) The holes counted stale ([`Self::stale_holes`]).
    stale_holes: Vec<(ChainId, u64, u64, Frame)>,
    /// The first open place of each of those whose places are known, by its chain. What concerns only others is passed over later on in the same chain, and makes no other hole of it.
    stale_open: BTreeSet<(ChainId, u64)>,
    /// Each chain with how many places it lacked in all as that was looked at: which one is open is only asked once for each, as it takes the longer the longer the game goes on.
    stale_seen: BTreeSet<(ChainId, u64)>,
    /// Of those, the ones that nobody was told of yet ([`Replica::take_lasting_gaps`]).
    lasting_gaps: Vec<pe_seams::LastingGap>,
    /// (M2 F1) Per signature frame the live history stepped into, its state's absolute heads there, the newest
    /// [`SIG_HEADS_KEPT`] kept, with the root where a re-run's copy took it. A re-step through the frame, or a re-run
    /// that passed it, records it again.
    sig_heads: BTreeMap<Frame, SigState>,
    /// What the source has said of the gaps in them, as of its [`EntrySource::places_back`] ([`Hole::filled`]).
    asked: (Option<u64>, Asked),
    /// The stated frame at which [`ReplicaImpl::lean_parts`] last looked, by its number.
    leaned: u64,
    /// (Regions, step 3c) The states of the newest frames this machine stated its part of, for the cells it gives and asks for
    /// ([`walking`]): the ring keeps few that old, and each machine others.
    ///
    given: BTreeMap<Frame, walking::ForOthers<W::Saved>>,
    /// (Regions, step 4) From where on all of those are kept ([`Replica::keep_stated_from`]).
    given_from: Option<Frame>,
    /// The world begun beside this one, and the one this one took the place of ([`beside`]).
    beside: Option<Box<ReplicaImpl<W>>>,
    /// Set if that one is only looked at.
    look: Option<beside::Look>,
    behind: Option<Box<ReplicaImpl<W>>>,
    /// (M2 F1) The set digest this member last signed at each signature frame, and the root it signed there (M2 F6: a
    /// root that changed under the same digest, after a recheck's or a late module's replay, is signed again).
    sig_signed: BTreeMap<Frame, (Hash, Hash)>,
    /// Signature frames' roots taken off the step ([`sig_thread`]).
    sig_roots: sig_thread::SigRoots<W>,
    lacked: BTreeSet<(ChainId, u64, Frame)>,
    /// With what this world began ([`Replica::start_in_part`]).
    began: Began,
    /// Who was where in the state it began with, if that was the whole domain: what somebody did before that and comes only now goes by it ([`walking::acted_in`]).
    began_with: pe_seams::presence::Presences,
    /// This player, if that state is one that their return put together ([`Self::leave_out_places`]).
    began_back: Option<MemberKey>,
    /// Why frames were to be stepped again, and how things stood as one of them couldn't be ([`RerunStatus::lost_why`](pe_seams::RerunStatus)).
    whys: BTreeMap<Frame, &'static str>,
    lost_why: Option<pe_seams::WhyLost>,
    /// The roots pe-diverge is serving to a resync or a join (`Replica::set_served`, S2 v1.9): each one's snapshot
    /// stays held, whatever `release` would thin, until a later call leaves it out.
    served: Vec<Hash>,
    /// The physics world's generation: each import builds a new one, and an image from an older one never restores
    /// into it. Held roots from before an import keep its number, so none of their images is ever restored
    /// (@chunks-reviewer's L2 on 05903341).
    epoch: u64,
    /// The base the live history and a vote's re-step start from: it moves on whenever the floor moves, an import
    /// lands, or a rung-1 replay starts or is abandoned. A held root computed on another lineage is never resumed
    /// from (5.3).
    lineage: u64,
    /// The frame the live history stopped at because S3 no longer keeps its entries, at or above the floor: no root
    /// past it is given until the frame can be stepped (S3 v1.2).
    stuck_at: Option<Frame>,
    /// The last trimmed frame a root needed, counted as a fault once (the driver asks again on every tick).
    unkept_met: Option<Frame>,
    /// Faults of the live history counted inside a re-step off it (a spilled frame the log lost, met by
    /// [`Self::spill_lost`]): the re-step's tally gives them back to the live count (@neon-reviewer's Low on bd2e3cb9b).
    /// Zeroed as each re-step starts its tally.
    live_faults_in_step: u64,
    /// Frames below this one that [`Self::my_root`]'s check found in the source's entry log on disk: final entries,
    /// which never change there, so the check reads each such frame once rather than on every tick.
    spill_checked_to: Frame,
    root_allow: u64,
    root_costs: (f64, f64),
    root_stats: RootStats,
    /// Frames of the history below the floor read from the source's entry log on disk (P2-8's replica side,
    /// [`entries_kept`]): an atomic, as `dry_input` reads through `&self`.
    spill_reads: AtomicU64,
    /// Covered cuts refused at vote time because a late entry's re-run was lost (no base, or a failed job) with
    /// nothing running that could root them (`Damaged`, [`Self::rerun_root`]), counted once per cut, and the newest
    /// such cut. Rung 2 starts only from a final cut, so when the members refusing block the quorum nothing repairs
    /// and finality stops: counted and shown, never silent (@fable-reviewer's (C) on the 5-minute absence).
    lost_refused: u64,
    /// Frames one call may step.
    budget: u64,
    view: Arc<FrameView>,
    /// What the last publications left for the next one's list.
    kept_view: crate::kept_view::KeptView,
    /// (Regions) What of it came or left with its place.
    pub(crate) by_place: crate::by_place::ByPlace,
    counters: ViewCounters,
    /// How many of the saved piles didn't fit ([`Self::opened`]), and why the first.
    refused_piles: (usize, Option<PileRefusal>),
    /// Refused physics calls, requests below the floor, and other faults that 3.1 reports instead of panicking.
    faults: u64,
    /// Cut roots refused because the physics read under them failed ([`ReplicaImpl::unreadable_roots`]).
    unreadable: UnreadableRoots,
    /// (Tests) A physics read under the root at a frame that fails, once ([`ReplicaImpl::fail_root_read`]).
    #[cfg(test)]
    read_fault: Option<Frame>,
    /// Roll-backs that restored a key above `reached`, the furthest frame the live line stepped
    /// ([`ReplicaImpl::rollbacks_above_reached`]).
    rollbacks_above_reached: u64,
    /// Bodies stopped at their last valid pose because the step took them out of range (3, step 7).
    stopped: u64,
    /// What re-steps off the live history counted, kept apart from the live counts (@chunks-reviewer's L1 on
    /// 40f9cca4): a fault in a frame both histories step is counted once against the live history.
    scratch: Scratch,
    /// The records of the last re-step off the live history: a re-base on the floor takes them for `[g, floor)`.
    scratch_records: BTreeMap<EntryRef, (StepRecord, Seen)>,
    /// Drawn objects whose pose at the last published frame a re-simulation rewrote (a replay, a repair or a merge):
    /// the next publication marks them `CORRECTED` (S5), then forgets them.
    corrected: BTreeSet<ObjectId>,
    /// The held objects the last publication marked `HELD_AWAY` (D4's break-away): one stays away until it is back
    /// within `BREAK_BACK`. The view's state, not the simulation's: a rollback doesn't restore it.
    away: BTreeSet<ObjectId>,
    /// The away objects the last publication marked `HELD_BLOCKED`, with the publications it still holds for without a
    /// contact ([`crate::hands::BLOCKED_HOLD`]): a scrape that makes and breaks contact doesn't flip the drawn pose
    /// between the hand and the simulation each frame. The view's state, like `away`.
    blocked: BTreeMap<ObjectId, u8>,
    /// The author's check after its own interactions (3.4): per frame, each body the local member's grab begin, push
    /// or throw touched there, with its digest after the first live step of that frame and after the latest. Local,
    /// never hashed; judged once the frame is below an agreed final cut.
    checks: BTreeMap<Frame, BTreeMap<ObjectId, Check>>,
    /// The digests of checked bodies after a re-step off the live history, per frame: a re-base on the floor takes
    /// them for `[g, floor)`, as it takes [`Self::scratch_records`].
    scratch_checks: BTreeMap<Frame, BTreeMap<ObjectId, Option<BodyDigest>>>,
    /// What the checks found so far ([`InteractionChecks`]).
    interactions: InteractionChecks,
    /// The bodies a live step couldn't build for want of a blob ([`AbsentBlobs`]).
    absent: AbsentBlobs,
    /// The change records made since the last publication, in the order they were made: the next view's `changes`
    /// (S5).
    pending: Vec<StepRecord>,
    /// The entries I made a record for, by frame, from my last agreed cut's frame up, with their author and class.
    /// Before `final_frame` passes a frame, each of them the final order leaves out gets a `Dropped` record (S5 v1.5).
    recorded: BTreeMap<Frame, BTreeMap<EntryRef, Seen>>,
    /// The frame of the final cut where my root first differed, or could not be computed, since I last agreed: the
    /// view's `Health::Repairing { since }` (S5 v1.5).
    repairing_since: Option<Frame>,
    /// How this replica starts a re-run job (P3): set by [`Self::with_reruns`], for a world model that is `Clone`.
    /// Without it a change below the floor stays the protocol fault it was before P3.
    rerun_start: Option<StartJob<W>>,
    /// (M2 A4) How this replica starts a history fetch's job, set with `rerun_start`; and that job while it runs.
    history_seed: Option<HistorySeed<W>>,
    history: Option<HistoryRun<W::Saved>>,
    /// (Isolation Invariance, step 18) How this replica reads trees beside its thread, set with `rerun_start`; the state
    /// a pull compares with ([`Replica::pull_base`]); and whether the last history built on one was refused, so that the
    /// next is fetched whole.
    aside: Option<Aside<W>>,
    /// Itself as what puts two sides together ([`Self::with_returns`]).
    returns: Option<fn(&mut ReplicaImpl<W>) -> &mut dyn pe_seams::returning::Returns>,
    /// What it does with places from the domain's file ([`Self::with_places`]).
    places: Option<fn(&mut Self) -> &mut dyn pe_seams::Places>,
    own_base: Option<OwnBase<W::Saved>>,
    own_root: Option<OwnRoot<W::Saved>>,
    import_run: Option<ImportRun<W::Saved>>,
    own_base_refused: bool,
    /// (Regions, step 2) The world that is coming in portions, and the signed frame from which on this machine's own misses
    /// something of it: nothing from there on is vouched for ([`portions`]).
    portions: Option<portions::Portions<W::Saved>>,
    part_from: Option<Frame>,
    /// (Regions, step 3) The last settled frame, where members state their parts: what others tell of a later one may still come, or change.
    open_since: Option<Frame>,
    /// The last frame that has ever settled in this world. `open_since` goes back when something comes late.
    had_settled: Option<Frame>,
    /// (For tests) [`ReplicaImpl::with_a_word_that_never_went`].
    never_went: Option<Frame>,
    /// (S2 v1.35, the bundle-only diff) The last history job's base frame g, and what its swap found of my own state
    /// at g against its image there ([`ReplicaImpl::note_history_diff`]): the leaves they differ in, sets that differ,
    /// or unknown (`Gone`). Kept until the next history job starts, for [`Replica::differing_at`].
    history_diff: Option<HistoryDiff>,
    /// (The bundle-only diff) The frame g of a take's image, pinned from its pull's start
    /// ([`Replica::keep_diff_base`]) or its history job's, and my own live line's state there, for the swap's diff:
    /// the ring's keyframe at g when pinned, and again each time my live line steps through g before the swap (a
    /// rollback's re-step included), so it is the state at g the swap replaces. The state is `None` while unknown: no
    /// keyframe at g when pinned and my line hasn't stepped g since, or the state there was a late pose's preview's
    /// or lacked its rows (E3). The ring thins a key at g long before a slow fetch's job swaps in, so the swap can't
    /// read it there. With it, the entry set that state stepped ([`MySet`]), for @fable-reviewer's set check. One
    /// world model save (its records; the tree's `physics_global` leaf is among them, so no physics image is kept),
    /// released at the job's end, at the pin's release, or by the next pin.
    diff_pin: Option<(Frame, Option<Pinned<W::Saved>>)>,
    /// (M2 F6) The last recheck asked ([`ReplicaImpl::recheck`]), and whether the change pending or followed up is the
    /// recheck's alone (no late entry came with it): a recheck that finds no base then loses nothing.
    recheck: Option<RecheckRun>,
    recheck_only: bool,
    /// `Some` to run each job on a thread of its own ([`Self::with_threaded_reruns`]), with the hook it runs first.
    rerun_thread: Option<Option<fn()>>,
    /// The threads of dropped threaded jobs still freeing their copies (M2 A4 (c)); joined at teardown.
    reaper: crate::rerun::Reaper,
    /// The check of masked rollbacks during play ([`live_check`]).
    play: live_check::LiveCheck<W>,
    /// (M2 F6 E) [`Self::with_hold_thread`]: the near-ask re-steps of [`Self::hold_at_async`] run on a thread of their
    /// own, `on_start` first there. `None`: inline, as [`Self::hold_at`].
    hold_thread: Option<HoldThread<W>>,
    /// Set with it: [`Self::state_makings`]' part that runs on another thread.
    make_state: Option<MakeState<W>>,
    /// The physics world a swap just replaced, or the one it brought and that wasn't installed: the caller hands it to
    /// the job, whose thread frees it ([`crate::rerun::Job::bury`]).
    leaving: Option<Box<dyn std::any::Any + Send>>,
    /// (A copy) Which logs the live line had on when the job started, the coupling and the proxy-move log: on in the
    /// world it hands over ([`Self::hand_over`]).
    handed_logs: (bool, bool),
    /// The running hold job, if any.
    hold_job: Option<HoldJob<W::Saved>>,
    /// (S2 v1.37) Swapped holds served, those with no copy root to check against, and the hold thread's self-checks.
    swapped_holds: u64,
    swapped_unchecked: u64,
    swapped_checks: Arc<SwappedChecks>,
    /// (S2 v1.37) Of those, the ones from a live base, and the longest re-step in frames and wall time.
    swapped_live: u64,
    swapped_frames_max: u64,
    swapped_ns_max: u64,
    /// (M2 F6 E) Each module an activation names that this machine lacks, with the first frame it was seen lacking:
    /// its `T_module` counts from there ([`Self::module_holds`]).
    module_lacking: BTreeMap<Hash, Frame>,
    /// (M2 F6 E, @engine-architect's ruling on F5 row 1) Each module counted gone here
    /// ([`Self::note_lacking_modules`]), with its first activation frame (final reads stay at or below it): gone until
    /// an import, even once it arrives (part 3: it then runs from its arrival on, never replayed into the history,
    /// whose base was let go).
    module_gone: BTreeMap<Hash, Frame>,
    /// (Regions) What the modules counted gone did isn't missed now ([`Replica::goes_on_without_them`]).
    goes_on_without: bool,
    /// (Regions) Those of `module_gone` for which that was so once, each with the frame up to which it was: what was stated without them by then stays so.
    went_without: BTreeMap<Hash, Frame>,
    /// (Test hook) A change below the floor rolls the live line back to it even when nothing above it changed, as
    /// before M2 F6 E: rows that need a live line behind a standing swap build it this way.
    floor_rollback: bool,
    /// (M2 F6 E) An ask [`Self::hold_at_async`] took while the set cursor hadn't passed its bound: re-asked by
    /// [`Self::poll_hold`] once it has.
    hold_wait: Option<(Frame, Option<Frame>)>,
    /// (M2 F6 E) A pending ask's answer, for [`Self::hold_done`]: never `HoldAt::Pending`. With the physics epoch it
    /// was answered in: after an import it no longer stands (`HoldAt::Stale`), nor after a recheck's swap, which puts that
    /// answer here.
    hold_answer: Option<(HoldAt, u64)>,
    /// (M2 F6 E, @engine-architect's ruling) The set cursor: the source's set vector at its frame (every entry the
    /// source holds stamped below it), folded forward each advance ([`Self::advance_set_cursor`]).
    set_cursor: Option<(Frame, Vector)>,
    /// Its marks: the set at each multiple of [`SET_MARK_EVERY`] it passed, and at the tail it started from. A change
    /// at `f` drops those above `f`.
    set_marks: BTreeMap<Frame, Vector>,
    /// The cursor met a frame the source keeps neither in memory nor on disk: it waits for a change or a new tail.
    set_stuck: bool,
    /// Frames folded by [`Self::set_at`] and by the cursor (their rows).
    set_folded: std::cell::Cell<u64>,
    cursor_folded: u64,
    /// The set cursor's time per advance ([`SET_FOLD_TIME`]; [`Self::set_cursor_fold_budget`] in rows).
    set_fold_time: std::time::Duration,
    /// Test hook ([`Self::with_job_wrapper`]): wraps each job as it starts.
    rerun_wrap: Option<WrapJob>,
    /// The swap installed since the last advance's report: the late entry's frame and T ([`Advance::corrected_from`]).
    swapped: Option<(Frame, Frame)>,
    /// The running job, the frames below `rerun_fed` it has been given, and what it started from.
    rerun: Option<Box<dyn Job>>,
    rerun_fed: Frame,
    rerun_base: Frame,
    /// A change waiting for its base: the lowest frame changed, while the fold below reaches it ([`Self::rerun_fold`]).
    rerun_pending: Option<Frame>,
    /// P6 (the user's never-rewind rule): the lowest change reported below the running job's frame since it started.
    /// The job is never rewound for it; it runs on to its swap (or its end), and one follow-up job then re-runs every
    /// such change together, from the lowest.
    rerun_followup: Option<Frame>,
    /// (Regions) Whether the running or pending job, and the follow-up, are there only for what came in of places
    /// ([`pe_seams::RerunJob::for_places`]).
    job_for_places: bool,
    followup_for_places: bool,
    /// P6: the swapped-in copies' own saved states below their swap frames, by frame (world save, physics image,
    /// vector, and the registry of the copy that wrote the image: each copy's physics has its own, so after
    /// back-to-back swaps an older copy's states need theirs). Bases for the follow-up, which would otherwise start
    /// below the previous run's late entries: the live states there lack them.
    rerun_states: BTreeMap<Frame, RerunState<W::Saved>>,
    /// The set's vector folded from the tail (P3's base search, kept between jobs; fable's point 2): the next frame
    /// to fold and the vector below it, and the vectors at the frames of the states kept when the fold passed them.
    fold: Option<(Frame, Vector)>,
    fold_marks: BTreeMap<Frame, Vector>,
    /// The time one fold call may take ([`RERUN_FOLD_BUDGET`]; a row sets it with [`ReplicaImpl::with_fold_budget`]).
    fold_budget: std::time::Duration,
    /// (M2 A4) The lowest frame whose records this replica has noted for its views: 0, or its import's frame. A history
    /// swap notes nothing below it and leaves it as it is (@engine-architect's bound).
    notes_from: Frame,
    /// (Outcomes floor) The lowest frame whose told outcomes `outcomes` still holds: `min(final_told, frame - window)`
    /// ([`ReplicaConfig::outcomes_window`]), never above a queued note's record, raised in steps of a second
    /// ([`Self::raise_outcomes_floor`]). A swap compares and itemises its records from it up; below it, it is told
    /// coarsely (`unlisted`).
    outcomes_floor: Frame,
    /// (Outcomes floor) The span swaps re-stepped below `outcomes_floor` since the last view: the next view's
    /// [`FrameView::unlisted_corrections`].
    unlisted: Option<pe_seams::UnlistedCorrections>,
    reruns: RerunCounts,
    last_rerun: Option<RerunDone>,
    /// A late entry below the floor that the live line lacks, until P4 swaps the copy in: the cuts the job covers are
    /// then rooted by vector ([`Self::rerun_root`]).
    rerun_late: bool,
    /// The lowest change a re-run couldn't start for (no base) or lost (a failed job's base and follow-up), until a job
    /// starts from a base at or below it, or an import or a replay cancels the re-run's state: meanwhile the covered
    /// cuts go to rung 2 ([`Self::rerun_root`]).
    rerun_lost: Option<Frame>,
    /// (Regions) That stands, but this world counts all the same: nobody has another version ([`Replica::let_loss_be`]). And the lowest frame lost
    /// since then.
    loss_let: bool,
    loss_anew: Option<Frame>,
    /// (Regions) The same for actions from before this world began: those of `lacked` that nobody waits for any more.
    lacked_let: BTreeSet<(ChainId, u64, Frame)>,
    /// The places of those, and of what else from before this world's start is left out of it ([`Self::leave_out_places`]).
    let_be: let_be::LetBe,
    /// (Regions) What this world began with lacks something that its giver only held back ([`pe_seams::GoesOn::lacks`]).
    began_lacking: bool,
    /// M2 F5: the states [`Self::hold_at`] held for a serve, released once no serve names them.
    image_held: BTreeSet<Hash>,
    /// (M2 F6 E) The activation of a module that arrived after the floor passed it: frame signatures hold from here
    /// until a job based at or below it swaps in, or no re-run is left ([`Self::end_late_module_hold`]).
    late_module_from: Option<Frame>,
    /// The set's vector at the job's base, the roots its copy took, the covered cuts' set vectors, and the cuts asked
    /// of it.
    rerun_base_vector: Vector,
    rerun_roots: BTreeMap<CutRef, Hash>,
    cut_vectors: BTreeMap<CutRef, Vector>,
    /// The covered cuts' set vectors at the swap frame (C1).
    cut_vectors_t: BTreeMap<CutRef, Vector>,
    /// The covered cuts stranded at C1 or C2 ([`Self::stranded_cut`]): the live frame each was first seen so, and
    /// whether its run went to rung 2. The uncounted ones are the current run: a covered cut that roots, or anything
    /// running that could change a cut's set, ends it. A counted cut stays `Damaged` until the history resets.
    stranded_cuts: BTreeMap<CutRef, (Frame, bool)>,
    /// The stranded cuts counted in `stranded_alone` ([`STRANDED_ALONE_INTERVALS`]), so each is counted once.
    stranded_alone: BTreeSet<CutRef>,
    rerun_wanted: BTreeSet<CutRef>,
    /// P4: how a replica installs a job's swap (set by [`Self::with_swaps`]), and the swap window in frames.
    rerun_install: Option<InstallSwap<W>>,
    /// Test hook ([`Self::with_swap_at_the_floor`]): a swap may land on the floor again, as before fault 3's cure, so
    /// the guard's rows can make the floor's state wrong.
    swap_at_floor: bool,
    /// The span `[floor, T)` a re-base below a standing T kept on the swap's line ((ii)): its live state differs from a
    /// cut made before the late entries though its stepped ids match one, so `finalize` counts it as a difference
    /// ([`Self::kept_line_from`]; a second such cut re-bases too), and a later floor move onto a frame there finds no
    /// live key by design. It ends with the re-run.
    kept_line: Option<(Frame, Frame)>,
    /// (M2 F6 E; intervals, the shallow-deferral ticket) The frames whose kept states are a standing swap's replaced
    /// line's, one half-open interval `[low + 1, T)` per swap (from 0 with no late entry noted), sorted and merged: the
    /// ring keys there lack that swap's late entries. Each goes with its keys once the floor is past its T and no job
    /// reaches below it ([`Self::prune_replaced`]), whatever the floor did meanwhile; the frames between them are the
    /// live line's, stepped after one swap and at or below the next one's late entry.
    replaced: Vec<(Frame, Frame)>,
    /// (A): the swap's records a kept re-base's span replaced, until a cut holding the left-out entries restores them.
    swap_kept: SwapKept,
    /// (A): the lowest frame whose step records a restore corrected since the last advance's report
    /// ([`Advance::corrected_from`]).
    kept_corrected: Option<Frame>,
    swap_within: Option<u64>,
    /// The frame of the last swap and my root there, while the floor is below it: no on-loop rollback goes below it,
    /// and votes at or above it re-step from its held state (P4).
    rerun_floor: Option<(Frame, Hash)>,
    /// The copy's vector and root at each cut-grid frame it passed below the swap (C2): the covered cuts below the swap
    /// are rooted from them by vector.
    rerun_passed: BTreeMap<Frame, (Vector, Hash)>,
    /// A floor below the swap whose cut holds the late entries, and the copy's vector there (finalize_rerun): every
    /// covered cut is then held.
    rerun_held_floor: Option<(Frame, Vector)>,
    /// The last swap's frame and the lowest late entry the swaps since `Cv` installed: while `Cv` is below that frame
    /// and above that entry, its held state lacks an entry every later cut holds, so rung 1 can't replay from it. After
    /// a refused swap the frame is `u64::MAX`: until an import (`cancel_rerun` clears it).
    cv_lacks_late: Option<(Frame, Frame)>,
    /// The lowest frame a late entry was reported at since the job started: the swap's records from it up are
    /// installed.
    rerun_low: Frame,
    /// (M3 A8, 1c-1) While a change waits on a re-run, nothing at or above the lowest one is signed or served: one of them
    /// shows in no state's heads. It is this replica's own and no entry's (its member's code commit, or a module); or it
    /// changes who is a member ([`EntrySource::take_members_from`]); or a fork's choice took a chain off a branch the
    /// live line had stepped ([`Self::left_path`]), noted as the source reported it, since the source prunes the place
    /// long before a long re-run ends. Stays until none waits
    /// ([`Self::full_hold_from`]), so another change's wait is held with it: a wait, never a wrong signature. The
    /// check during play's repair holds the same way ([`live_check`]).
    full_hold: bool,
    /// (M3 A8, 1c-1) The queued follow-up brings in a change of who is a member that the running job was fed without: the
    /// live line may have taken it inline, but the job's swap puts a copy without it in its place, so from that swap to
    /// the follow-up's everything is held ([`Self::full_hold`]; @neon-reviewer).
    followup_members: bool,
    /// (M3 A8, 1c-1) The stamps of the changes of who is a member that my world lacks: below my last import, they start no
    /// re-run, and wait for the history fetch that brings them in. They show in no state's heads (what a kick keeps out
    /// counts as held places), so nothing is signed until that fetch's swap or another import (@engine-architect,
    /// @neon-reviewer). Each has its entry in `lacked`, which serving reads.
    lacked_members: BTreeSet<Frame>,
    /// (M3 A8, 1c-4) The driver's word of a change of who is a member that my world lacks and I don't hold
    /// ([`Replica::hold_members_from`]): nothing is signed or served at or above it.
    told_members: Option<Frame>,
    /// R2 (the re-sim frame budget, replica.md 4.4): the lowest change at or above the floor sent to the job instead of
    /// an inline rollback, while the live line lacks it. A cut whose entries differ from the live line's at or above it
    /// holds the late entries and is the job's ([`Self::rerun_root`]). It ends at the job's swap, which replaces the
    /// live history from the first frame the copy stepped differently ((b), `install`), as an inline roll-back would;
    /// also when a roll-back restores a state at or below it (the live line steps it again) or the re-run's state is
    /// cancelled. Moot once the floor passes it (P3's case then). Set and put back against the rollback floor (T while
    /// a swap stands), read in `rerun_root_at` against the floor.
    deferred: Option<Frame>,
    /// R2: where the live line went back to step a deferred change itself (its job failed, found no base or its swap
    /// was refused), for the advance's report.
    put_back: Option<Frame>,
    /// (b): the span (d, T) whose live history the last swap replaced with its copy's (`install`): a cut there that the
    /// live line now steps exactly takes the copy's root at its frame (`rerun_passed`), never a re-step from d. Ends
    /// with any roll-back below T, the re-run's state and the floor's reaching T.
    copy_line: Option<(Frame, Frame)>,
    /// (b): the standing swap, and every swap it stands on, brought late entries stamped at or above the floor only.
    /// With `stepped` and the keys then consistent end to end, a cut at or above T whose set the floor's vectors don't
    /// sort takes the ordinary path, as after an inline roll-back, rather than C1 (whose miss strands it).
    swap_exact: bool,
    /// P5: the running job's gap to the present at each sample (the live present, the gap), the oldest first; whether
    /// the latest reading is a stall (@engine-architect's L1: a passing hitch doesn't mark the whole job), whether this
    /// job's stall was counted, and the job's restart count at the last sample (a restart clears the samples, L2); the
    /// live present when it started, and the present and gap at the last advance (`Replica::rerun_status`).
    catchup: VecDeque<(Frame, u64)>,
    catchup_stalled: bool,
    catchup_counted: bool,
    catchup_restarts: u64,
    rerun_since: Option<Frame>,
    rerun_now: Frame,
    rerun_gap: u64,
    /// The present when the running job's parked swap first waited for the live line to reach its frame (A1).
    swap_wait: Option<Frame>,
    /// The pending start is a follow-up `start_followup` queued (B1's counts); cleared wherever that start goes.
    followup_start: bool,
    /// C(1) on (`finalize` holds back a cut a running copy rooted); off only in the backstop's own test.
    final_waits_on: bool,
    /// The script runner it was given (crate::logic). Without one it refuses to step a world with scripts.
    runner: Option<Box<dyn ScriptRunner>>,
    /// The replay costs it measures for its driver, if given a probe (crate::costs); without one no step is timed.
    costs: Option<Box<costs::Probe>>,
    /// The re-sim frame budget's predictor and records (crate::resim; replica.md 4.4): always on, two clock reads per
    /// restore and per re-step.
    resims: crate::resim::Resims,
    /// Track R's observer (crate::reach_probe): the reach each replay would need, beside the full replay it runs.
    reach: Option<Box<reach_probe::Observer>>,
    /// L4 step 0's recorder (crate::l4log), when on.
    l4log: Option<Box<crate::l4log::L4Recorder>>,
    /// L1's shadow (crate::physics_shadow) and this member's index in it: the id-free hash beside each `physics_global`.
    shadow: Option<(Arc<PhysicsShadow>, usize)>,
    /// The frame's script touches, for the observer (both logic stages; filled only while observing).
    stage_scripts: Vec<crate::world::ScriptTouch>,
    /// What scripts ran in this step, to tell others ([`runs`]).
    ran: crate::logic::Ran,
    /// A copy's state at the start of the step under way, where something may be told as it was then ([`telling`]).
    before_step: Option<(Frame, W::Saved, Arc<Keyframe>)>,
    /// The frame's logic stages' reconciles, for the observer's shadow (filled only while it shadows).
    shadow_logic: Vec<reach_probe::ShadowOp>,
    /// What the hand sync's active passes keep from step to step (`ReplicaConfig::active_passes`).
    passes: hands::Passes,
    /// (Regions) Where time runs in the present step ([`still`]).
    running: still::Running,
    /// The frame the live history stopped at for want of a runner, so that each stop counts one fault; cleared once a
    /// live step passes it (@engine-architect's Low 2 on 4ac9019f).
    refused_at: Option<Frame>,
    /// The same for the re-steps off the live history (`root_of_set`'s scratch), kept apart from the live one.
    scratch_refused_at: Option<Frame>,
    /// An off-loop copy's wait for a script module it lacks (P4b): its cancel flag. Before a scratch step, each
    /// module of a script active in the frame must be held; one that isn't is waited for, and a wait that ends without
    /// it leaves the frame not stepped (a set flag never waits).
    module_wait: Option<Arc<AtomicBool>>,
    /// Scripts run as if all of the world were here: whoever steps it finds out by itself what they asked for that isn't, and steps the frame once more with that ([`again`]).
    scripts_miss_nothing: bool,
    /// What went here, or went elsewhere, stays so whatever a place says that comes in: whoever steps it begins some places only on the way, with a copy of theirs that knows nothing of what was done until then ([`again`]).
    gone_stays: bool,
    /// Each frame's script effects from its latest live step, until the next publication (S5).
    fx: BTreeMap<Frame, Vec<Effect>>,
    /// The keys of the effects a view has carried, per frame: a key carried is never carried again (D6).
    played: BTreeMap<Frame, BTreeSet<EffectKey>>,
    /// The frames stepped live since the last publication, whose effects the next view compares.
    fx_stepped: BTreeSet<Frame>,
    /// Keys a view carried for frames a history off the live steps replaced (a rung-2 import), retracted in the next
    /// view (@engine-architect's Low 3 on 4ac9019f).
    retract: Vec<EffectKey>,
    /// The script events of the frames `root_of_set`'s scratch re-stepped, for a rebase on that history.
    scratch_events: BTreeMap<Frame, Vec<(ScriptEvent, Pos)>>,
    /// Each frame's activation records (what became of code commits at its end) from its latest live step, until the
    /// next publication (S5 v1.8).
    acts: BTreeMap<Frame, Vec<Activation>>,
    /// The keys of the activation records views have carried, per frame.
    acts_played: BTreeMap<Frame, BTreeSet<ActivationKey>>,
    /// The frames whose activation records the next view publishes, or compares with what views carried.
    acts_stepped: BTreeSet<Frame>,
    /// Activation keys views carried for frames a history off the live steps replaced (a rung-2 import).
    acts_retract: Vec<ActivationKey>,
    /// The activation records of the frames `root_of_set`'s scratch re-stepped, for a rebase on that history.
    scratch_acts: BTreeMap<Frame, Vec<Activation>>,
    /// Each frame's collision hits from its latest live step, until a view at a later frame publishes them (S5 v1.11):
    /// a re-step of the frame replaces them, and a frame whose latest step had none has no entry.
    hits: BTreeMap<Frame, Vec<Hit>>,
    /// The lowest frame live-stepped since the last publication: the next view's `hits_from` (S5 v1.11).
    hits_low: Option<Frame>,
    /// The collision hits of the frames `root_of_set`'s scratch re-stepped, for a rebase on that history.
    scratch_hits: BTreeMap<Frame, Vec<Hit>>,
    script_counts: ScriptCounts,
    /// The scripts its last live logic step didn't run, with the runner's reason ([`Replica::script_notes`]).
    not_run: BTreeMap<[u8; 32], String>,
    /// The runner's order inputs last given out, and the copy with `not_run` merged in ([`Replica::script_notes`]):
    /// merged again only when either changes.
    order_inputs: std::sync::Mutex<Option<(Arc<pe_seams::replica::OrderInputs>, Arc<pe_seams::replica::OrderInputs>)>>,
    /// Per module, the first live frame stepped with its row active and the module missing: the frames from there
    /// are wrong here until stepped again with it (they hold the frame signatures: `module_holds` in
    /// [`ReplicaImpl::sig_points`]). Dropped by a rollback to at or below the
    /// frame (the re-step records again if it's still missing) and by an import.
    missing_from: BTreeMap<Hash, Frame>,
}

/// What the replica keeps of an entry it made a change record for, until `final_frame` passes its frame: what a
/// `Dropped` record for it needs ([`ReplicaImpl::settle_at`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    author: MemberKey,
    class: pe_seams::Class,
}

impl Seen {
    fn of(e: &SignedEntry) -> Seen {
        Seen { author: e.entry.author, class: e.entry.class }
    }
}

/// One body the local member's own interaction touched at a frame (3.4): its digest after the frame's first live
/// step, what the author saw as it acted, and after the latest. `None` where the body had none (it is gone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Check {
    first: Option<BodyDigest>,
    latest: Option<BodyDigest>,
}

/// A body the final history left other than the author's first step did, after the author's own interaction with it
/// at `frame` (3.4): a correction that hit a body the author had just acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorrectedInteraction {
    pub frame: Frame,
    pub object: ObjectId,
}

/// What the author's checks after its own interactions found (replica.md 3.4; @coordinator-opus,
/// option (B), after @fable-reviewer). Local counts, never world state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InteractionChecks {
    /// Checks judged: each body the local member's grab begin, push or throw touched in a frame now final.
    pub judged: u64,
    /// Of them, those the final history left other than the author first simulated them.
    pub corrected: u64,
    /// Checks dropped unjudged: below a rung-2 import's cut, where no history of this replica's is left.
    pub unjudged: u64,
    /// The newest corrected ones, at most [`InteractionChecks::RECENT`], oldest first, for pe-diverge's fault bundle.
    pub recent: VecDeque<CorrectedInteraction>,
}

impl InteractionChecks {
    /// How many corrected interactions [`InteractionChecks::recent`] keeps.
    pub const RECENT: usize = 64;
}

/// The builds that met a mesh's or a hull's blob this machine's blob store lacks ([`Unbuildable::BlobAbsent`];
/// @coordinator-opus, point 2): a local condition, not the world's (world-model.md 3.4), so counted
/// apart from the faults, which are the same on every machine. Counted at the replica's start and in live steps, once
/// per try, as faults are; a re-step off the live history counts none. Local counts, never world state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AbsentBlobs {
    /// Builds that met one.
    pub count: u64,
    /// The newest, at most [`AbsentBlobs::RECENT`], oldest first: the frame, the body and the blob.
    pub recent: VecDeque<(Frame, ObjectId, Hash)>,
}

impl AbsentBlobs {
    /// How many builds [`AbsentBlobs::recent`] keeps.
    pub const RECENT: usize = 64;

    fn note(&mut self, frame: Frame, body: ObjectId, blob: Hash) {
        self.count += 1;
        if self.recent.len() == Self::RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back((frame, body, blob));
    }
}

/// What re-steps off the live history (`root_of_set`'s scratch) counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scratch {
    pub faults: u64,
    pub stopped: u64,
    pub fp_resets: u32,
    /// The frames re-stepped: what a root at a cut costs (5.3).
    pub frames: u64,
    /// Roots at cuts taken from the live history, with no restore, re-step or hash (5.4).
    pub reused: u64,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// A replica of `world` at frame 0: a body for each of its physical objects, in id order, in a physics world with
    /// the world's gravity, origin and rate. Each physical object the world model cannot build, or whose body the
    /// physics refuses, gets no body and counts a fault (2.1); one whose blob this machine lacks is counted apart
    /// ([`AbsentBlobs`]). In a part of a world, a body whose other parts aren't here gets none either, and is a guess
    /// ([`World::is_alone`](pe_world::World::is_alone)).
    pub fn new(world: W, config: ReplicaConfig) -> Result<ReplicaImpl<W>, PhysicsError> {
        Self::opened(world, config, &[])
    }

    /// [`Self::new`] of a saved domain: `piles` go on their things as they were saved, before anything is made of frame 0.
    /// One that doesn't fit is left out, and its things start awake and at rest ([`Self::refused_piles`]).
    pub fn opened(world: W, config: ReplicaConfig, piles: &[PileRows]) -> Result<ReplicaImpl<W>, PhysicsError> {
        let settings = world.settings();
        let mut physics = PhysicsWorld::new(physics_config(config.physics, &settings, settings.rate)?)?;
        let mut unbuilt = 0;
        let mut absent = AbsentBlobs::default();
        let mut alone = BTreeSet::new();
        for id in world.physical() {
            if world.part_world().is_some_and(|w| w.is_alone(id)) {
                alone.insert(id);
                continue;
            }
            match world.body(id) {
                Ok(Some(row)) => {
                    unbuilt += u64::from(physics.add_body(id, &bodies::desc(&row, settings.origin)).is_err())
                }
                Err(Unbuildable::BlobAbsent { blob }) => absent.note(Frame(0), id, blob),
                Ok(None) | Err(_) => unbuilt += 1,
            }
        }
        let put = if piles.is_empty() { Vec::new() } else { physics.put_piles(piles)? };
        let mut r = ReplicaImpl::over(world, config, physics);
        (r.faults, r.absent) = (unbuilt, absent);
        r.guess_around(Frame(0), &alone);
        r.refused_piles = (put.iter().filter(|p| p.is_err()).count(), put.into_iter().find_map(|p| p.err()));
        let root = if r.is_cut_frame(Frame(0)) { r.take_root() } else { None };
        r.keyframe(Frame(0));
        if let Some(root) = root {
            r.live.insert(Frame(0), root);
        }
        r.ring.pin([Frame(0)]);
        r.first = r.ring.get(Frame(0)).cloned().map(|k| (Frame(0), k));
        r.publish();
        Ok(r)
    }

    /// A replica over `world` and `physics` as they are, at frame 0 and with nothing kept: what a copy starts from, which
    /// brings its own physics and has no history.
    fn over(mut world: W, config: ReplicaConfig, physics: PhysicsWorld) -> ReplicaImpl<W> {
        world.set_local(config.local);
        let masked = config.masked_jobs;
        assert!(!masked || !world.goes_by_cell(), "masked jobs have no root by cell ([`WorldModel::goes_by_cell`])");
        let settings = world.settings();
        let domain = world.domain();
        let passes = if config.active_passes {
            hands::Passes::active(config.check_active_passes)
        } else {
            hands::Passes::full()
        };
        let mask_check_s = config.mask_check_s;
        let by_place = crate::by_place::ByPlace::new(config.view_portion);
        ReplicaImpl {
            world,
            physics,
            domain,
            rate: settings.rate,
            dt: 1.0 / settings.rate.hz() as f32,
            origin: settings.origin,
            config,
            frame: Frame(0),
            reached: Frame(0),
            resting_at: None,
            cells: Default::default(),
            silence_seen: None,
            running: Default::default(),
            telling: Default::default(),
            finding: Default::default(),
            linking: Default::default(),
            cell_counts: Default::default(),
            diary: None,
            apart: None,
            partings: BTreeSet::new(),
            parted_at: Vec::new(),
            missed_by: BTreeMap::new(),
            used: None,
            may_leave: None,
            before: None,
            joins_before: None,
            joins_with: None,
            was_apart: None,
            own_before: Vec::new(),
            together_at: None,
            joins_was: None,
            joins_out: None,
            returned: None,
            others_out: false,
            others_behind: BTreeSet::new(),
            motion_rows_at: [None; 2],
            rows_fresh: false,
            vector: Vector::default(),
            horizon: None,
            horizon_regressions: 0,
            horizon_violations: 0,
            reported_tail: None,
            derived: BTreeMap::new(),
            derived_bytes: 0,
            first: None,
            time_floor: Frame(0),
            ring: Ring::new(),
            live: BTreeMap::new(),
            stale_rows: None,
            spare: spare::Spare::default(),
            stands_by: None,
            copy_base: None,
            last_kept: None,
            motion_read: 0,
            rows_caught_up: 0,
            left_out: None,
            set_from: None,
            previewed_low: None,
            previewed_ids: BTreeSet::new(),
            previewed: 0,
            body_targets: BTreeMap::new(),
            root_split: [0; 3],
            taken: None,
            stepped: BTreeMap::new(),
            outcomes: Default::default(),
            notes: Default::default(),
            note_budget: NOTE_RECORDS,
            final_told: Frame(0),
            held: BTreeMap::new(),
            entry_log: masked.then(LiveEntryLog::default),
            entry_log_from: Frame(0),
            entry_log_off_loop: false,
            root_log: masked.then(crate::rootlog::RootLog::default),
            phys_log: masked.then(crate::physlog::PhysLog::default),
            phys_log_from: Frame(0),
            phys_log_unspliced: 0,
            dropped_tail: BTreeMap::new(),
            last_cut: None,
            cut_groups: None,
            masked: None,
            masked_end: None,
            end_frame_writes: 0,
            nonentry_ns: [0; 2],
            last_global: None,
            pending_dry: None,
            l4_masked: Vec::new(),
            l4_jobs: Vec::new(),
            rerun_mask: None,
            l4_jobs_logged: 0,
            l4_dry: Vec::new(),
            voted: BTreeMap::new(),
            finals: VecDeque::new(),
            diverged: None,
            split_cuts: BTreeSet::new(),
            imported: None,
            import_at: None,
            began_at: None,
            loads: None,
            loses: None,
            lacks_then: Vec::new(),
            import_heads: BTreeMap::new(),
            import_chain_heads: Vec::new(),
            lacked_read: BTreeMap::new(),
            lacked_ids: BTreeMap::new(),
            import_root: None,
            chain_authors: BTreeMap::new(),
            sig_counts: SigCounts::default(),
            own_feet: Default::default(),
            stale_holes: Vec::new(),
            stale_open: BTreeSet::new(),
            stale_seen: BTreeSet::new(),
            lasting_gaps: Vec::new(),
            sig_heads: BTreeMap::new(),
            asked: Default::default(),
            leaned: 0,
            given: BTreeMap::new(),
            given_from: None,
            beside: None,
            look: None,
            behind: None,
            sig_signed: BTreeMap::new(),
            sig_roots: sig_thread::SigRoots::new(),
            lacked: BTreeSet::new(),
            began: Began::Otherwise,
            began_with: Default::default(),
            began_back: None,
            whys: BTreeMap::new(),
            lost_why: None,
            served: Vec::new(),
            epoch: 0,
            lineage: 0,
            stuck_at: None,
            unkept_met: None,
            spill_checked_to: Frame(0),
            root_allow: u64::MAX,
            root_costs: (0.0, 0.0),
            root_stats: RootStats::default(),
            spill_reads: AtomicU64::new(0),
            lost_refused: 0,
            budget: u64::MAX,
            view: Arc::new(empty_view(domain)),
            kept_view: crate::kept_view::KeptView::default(),
            by_place,
            counters: ViewCounters::default(),
            faults: 0,
            refused_piles: (0, None),
            unreadable: UnreadableRoots::default(),
            #[cfg(test)]
            read_fault: None,
            rollbacks_above_reached: 0,
            live_faults_in_step: 0,
            stopped: 0,
            scratch: Scratch::default(),
            scratch_records: BTreeMap::new(),
            corrected: BTreeSet::new(),
            away: BTreeSet::new(),
            blocked: BTreeMap::new(),
            checks: BTreeMap::new(),
            scratch_checks: BTreeMap::new(),
            interactions: InteractionChecks::default(),
            absent: AbsentBlobs::default(),
            pending: Vec::new(),
            recorded: BTreeMap::new(),
            repairing_since: None,
            runner: None,
            costs: None,
            resims: crate::resim::Resims::default(),
            deferred: None,
            put_back: None,
            copy_line: None,
            swap_exact: false,
            reach: None,
            l4log: None,
            shadow: None,
            stage_scripts: Vec::new(),
            ran: Default::default(),
            before_step: None,
            shadow_logic: Vec::new(),
            passes,
            refused_at: None,
            scratch_refused_at: None,
            module_wait: None,
            scripts_miss_nothing: false,
            gone_stays: false,
            fx: BTreeMap::new(),
            played: BTreeMap::new(),
            fx_stepped: BTreeSet::new(),
            retract: Vec::new(),
            scratch_events: BTreeMap::new(),
            acts: BTreeMap::new(),
            acts_played: BTreeMap::new(),
            acts_stepped: BTreeSet::new(),
            acts_retract: Vec::new(),
            scratch_acts: BTreeMap::new(),
            hits: BTreeMap::new(),
            hits_low: None,
            scratch_hits: BTreeMap::new(),
            script_counts: ScriptCounts::default(),
            not_run: BTreeMap::new(),
            order_inputs: std::sync::Mutex::new(None),
            missing_from: BTreeMap::new(),
            rerun_start: None,
            history_seed: None,
            aside: None,
            returns: None,
            places: None,
            own_base: None,
            own_root: None,
            import_run: None,
            own_base_refused: false,
            portions: None,
            part_from: None,
            open_since: None,
            had_settled: None,
            never_went: None,
            history: None,
            history_diff: None,
            diff_pin: None,
            rerun_thread: None,
            reaper: crate::rerun::Reaper::default(),
            hold_thread: None,
            play: live_check::LiveCheck::new(settings.rate, mask_check_s),
            make_state: None,
            leaving: None,
            handed_logs: (false, false),
            hold_job: None,
            swapped_holds: 0,
            swapped_unchecked: 0,
            swapped_checks: Arc::new(SwappedChecks::default()),
            swapped_live: 0,
            swapped_frames_max: 0,
            swapped_ns_max: 0,
            module_lacking: BTreeMap::new(),
            module_gone: BTreeMap::new(),
            goes_on_without: false,
            went_without: BTreeMap::new(),
            floor_rollback: false,
            hold_wait: None,
            hold_answer: None,
            set_cursor: None,
            set_marks: BTreeMap::new(),
            set_stuck: false,
            set_folded: std::cell::Cell::new(0),
            cursor_folded: 0,
            set_fold_time: SET_FOLD_TIME,
            rerun_wrap: None,
            swapped: None,
            rerun: None,
            rerun_fed: Frame(0),
            rerun_base: Frame(0),
            rerun_pending: None,
            recheck: None,
            recheck_only: false,
            rerun_followup: None,
            job_for_places: false,
            followup_for_places: false,
            rerun_states: BTreeMap::new(),
            fold: None,
            fold_marks: BTreeMap::new(),
            fold_budget: RERUN_FOLD_BUDGET,
            notes_from: Frame(0),
            outcomes_floor: Frame(0),
            unlisted: None,
            reruns: RerunCounts::default(),
            last_rerun: None,
            rerun_late: false,
            rerun_lost: None,
            loss_let: false,
            loss_anew: None,
            lacked_let: BTreeSet::new(),
            let_be: Default::default(),
            began_lacking: false,
            image_held: BTreeSet::new(),
            late_module_from: None,
            rerun_base_vector: Vector::default(),
            rerun_roots: BTreeMap::new(),
            cut_vectors: BTreeMap::new(),
            cut_vectors_t: BTreeMap::new(),
            stranded_cuts: BTreeMap::new(),
            stranded_alone: BTreeSet::new(),
            rerun_wanted: BTreeSet::new(),
            rerun_install: None,
            swap_at_floor: false,
            kept_line: None,
            replaced: Vec::new(),
            swap_kept: SwapKept::default(),
            kept_corrected: None,
            swap_within: None,
            rerun_floor: None,
            rerun_passed: BTreeMap::new(),
            rerun_held_floor: None,
            cv_lacks_late: None,
            rerun_low: Frame(u64::MAX),
            full_hold: false,
            followup_members: false,
            lacked_members: BTreeSet::new(),
            told_members: None,
            catchup: VecDeque::new(),
            catchup_stalled: false,
            catchup_counted: false,
            catchup_restarts: 0,
            rerun_since: None,
            rerun_now: Frame(0),
            rerun_gap: 0,
            swap_wait: None,
            followup_start: false,
            final_waits_on: true,
        }
    }

    /// The world model, for reads (tests, the harness).
    pub fn world(&self) -> &W {
        &self.world
    }

    /// The physics world, for reads (tests, diagnostics).
    pub fn physics(&self) -> &PhysicsWorld {
        &self.physics
    }

    /// How many of the piles the domain was opened with didn't fit, and why the first ([`Self::opened`]).
    pub fn refused_piles(&self) -> (usize, Option<PileRefusal>) {
        self.refused_piles
    }

    /// [`WorldModel::pushed_out`].
    pub fn pushed_out(&self) -> u64 {
        self.world.pushed_out()
    }

    /// Faults counted so far.
    pub fn faults(&self) -> u64 {
        self.faults
    }

    /// Cut roots refused because the physics read under them failed: no root, signature or image came from those
    /// frames. Each is a fault too ([`Self::faults`]), but for one in a re-step of a set, which is counted only here.
    pub fn unreadable_roots(&self) -> UnreadableRoots {
        self.unreadable
    }

    /// Whether a root was refused since the count was `before` ([`Self::unreadable_roots`]): a step off the live line
    /// ends its work there. The frame's rows are an older cut's and only a keyframe in the live ring could catch them
    /// up, so a script would read them, a state kept there would hold them, and the next cut would root it all.
    pub(crate) fn unreadable_since(&self, before: u64) -> bool {
        self.unreadable.count != before
    }

    /// Whether this is a masked job's copy, whose refused root sends the job whole by itself.
    pub(crate) fn is_masked(&self) -> bool {
        self.masked.is_some()
    }

    /// (Tests) Make the physics read under the next root taken at `frame` fail once.
    #[cfg(test)]
    fn fail_root_read(&mut self, frame: Frame) {
        self.read_fault = Some(frame);
    }

    /// Roll-backs that restored a key above `reached`, the furthest frame the live line has stepped (the macOS overflow,
    /// pe-replica-rebase-on-floor-roll-back-returns-a-f). Such a roll-back discards no live history, so its depth counts
    /// as 0; but the live frame passing `reached` breaks an invariant (`reached` tells `Pending` from not yet simulated,
    /// and is where an abandoned replay re-simulates to), so it is counted to be seen. Nonzero is a bug to report.
    pub fn rollbacks_above_reached(&self) -> u64 {
        self.rollbacks_above_reached
    }

    /// The view's deepest roll-back, after one to `k`: how far below `reached` it went, 0 if it went above (which is
    /// counted in [`ReplicaImpl::rollbacks_above_reached`]). The subtraction overflowed there before (a debug panic on
    /// macOS; release wrapped to a huge depth, which pe-render read as the deepest possible roll-back).
    fn note_rollback_depth(&mut self, k: Frame) {
        if k > self.reached {
            self.rollbacks_above_reached += 1;
        }
        self.counters.deepest_rollback = self.counters.deepest_rollback.max(self.reached.0.saturating_sub(k.0));
    }

    /// The disagreements between the hand sync's active passes and the full ones, counted only with
    /// `ReplicaConfig::check_active_passes` (tests): zero is right.
    pub fn active_misses(&self) -> u64 {
        self.passes.misses
    }

    /// The steps whose stale-body pass the active passes skipped (`ReplicaConfig::active_passes`).
    pub fn active_skips(&self) -> u64 {
        self.passes.skips
    }

    /// The oldest frame the history keeps below the floor (P2): the newest state at or below the horizon (a kept
    /// final cut's, a derived one, or the first state), or the floor while the horizon is `None`.
    fn tail(&self) -> Frame {
        let floor = self.floor_frame();
        let Some(h) = self.horizon else { return floor };
        // A re-run waiting for its base, a follow-up waiting for the running job, and the running job's next frame to
        // feed keep the tail at or below them, so the source keeps what they still read (P2-1's red in pe-app,
        // 2026-12-01: the tail jumped to the floor as the job started, and the source dropped the frames it had yet to
        // feed). Each came at or above the horizon of its time, and the feed only moves up, so the tail never goes
        // back for them.
        let feeding = self.rerun.as_ref().map(|_| self.rerun_fed);
        // (M2 F6 E, @engine-architect's ruling on F5 row 1, part 1) And a module that may still come, at or below the
        // first frame stepped without it, as a waiting re-run: when it comes, its re-step from there finds a base.
        let module = self.module_tail_hold();
        // And the check during play's base: its copy steps every entry from there.
        let check = self.play.holds();
        // And a recheck's frame until it ends: the states above it may be the wrong line's, which go if it finds my state
        // wrong ([`Self::drop_wrong_line`]), and the tail never goes back. A state at or below it is kept (`recheck`).
        let recheck = self.recheck.as_ref().filter(|r| !r.status.done).map(|r| r.at);
        // And the frame that a world still coming in portions is stepped up from (regions, step 2): the next one's job reads
        // every entry since.
        // And in a world that goes by places the last settled frame: until a frame has settled, what others tell of it may still come or
        // change, however long all actions of it have been here. What was told as it was before a step went in one frame earlier, and the
        // state there has it: so one more.
        let open = self.open_since.filter(|_| self.world.in_parts()).map(|f| Frame(f.0.saturating_sub(1)));
        // And what is on its way here goes in at the frame it was asked for as of.
        let comes = self.on_its_way_since();
        // And the frame from which on somebody who had been away is heard again, until the two are one again.
        let heard = self.heard_again_from().map(|f| Frame(f.0.saturating_sub(1)));
        // And the frame from which the next advance is to step again: what it begins with mustn't go before that.
        let back = self.steps_again_from();
        let waiting = [
            self.rerun_pending,
            self.rerun_followup,
            feeding,
            module,
            check,
            recheck,
            self.part_from,
            open,
            comes,
            heard,
            back,
        ];
        let waiting = waiting.into_iter().flatten().min();
        let h = waiting.map_or(h, |w| h.min(w)).min(floor);
        // The tail's state is always a valid base for what the source holds (v0.1.3's cliff, the 40 s row's member 1;
        // @engine-architect and @fable-reviewer): the fold's mark at its frame is the authority where it has one, the
        // state's own flag otherwise ([`Self::tail_valid`]). A state that left out an entry held below it is no base for
        // that entry's later re-runs, so the tail doesn't rest on one. The tail never goes back below the one the source
        // was told: if the state under it stops being valid (a change below it), it stays, and that change takes the
        // lost path as before.
        let derived =
            (self.derived.range(..=h).rev()).find(|(f, k)| self.tail_valid(**f, &k.vector, true)).map(|(f, _)| *f);
        let first = self.first.as_ref().map(|(f, _)| *f);
        let at_or_below = first.filter(|f| *f <= h);
        let valid = [derived, at_or_below].into_iter().flatten().max().or(first).unwrap_or(floor);
        valid.max(self.reported_tail.unwrap_or(Frame(0))).min(floor)
    }

    /// (M3 A8 1f, @diverge-eng's rule) The lowest frame a re-run that waits, runs or has a follow-up waiting still
    /// reads ([`EntrySource::rerun_reads_from`]): the tail, since a waiting change's job starts from the newest valid
    /// state at or below it, and the running job's feed, which a history job starts below the tail. `None` with no
    /// re-run. A module that may still come isn't one: without the entries it takes the late module's lost path.
    fn rerun_reads_low(&self) -> Option<Frame> {
        let fed = self.rerun.as_ref().map(|_| self.rerun_fed);
        let reads = [fed, self.rerun_pending, self.rerun_followup].into_iter().flatten().min()?;
        Some(reads.min(self.tail()))
    }

    /// The lowest frame below the tail still read: a re-run's ([`Self::rerun_reads_low`]), or the first recorded one below
    /// the settled frame that [`Self::settle_at`] hasn't come to yet. After a long absence h jumps over all of it, the tail
    /// with it, and the records settle over many advances: the source's log on disk let go of them meanwhile, so what was
    /// dropped there was never told of, and each read counted as a miss (the 30-minute absence).
    fn log_reads_low(&self) -> Option<Frame> {
        let settled = self.records_settled();
        let unsettled = self.recorded.first_key_value().map(|(f, _)| *f).filter(|f| *f < settled);
        [self.rerun_reads_low(), unsettled].into_iter().flatten().min()
    }

    /// Whether a kept state at `k` with `vector` can be the tail: equal to the fold's mark there (the held set's
    /// vector), where the fold has one; otherwise `flag`, its validity since it was made (a derived state's always,
    /// as a change below one drops it; a kept final cut's from its birth, [`Self::move_floor`], until a change below
    /// it).
    fn tail_valid(&self, k: Frame, vector: &Vector, flag: bool) -> bool {
        self.fold_marks.get(&k).map_or(flag, |m| self.has_all(k, vector, m))
    }

    /// Keyframes the ring's trim let go (P2): while the horizon is `Some`, one per [`KeptPolicy`] slot from the tail
    /// up becomes a derived state, unless a kept final cut or a derived state already holds the slot, my own
    /// predicted code commit covers its frame (C4: such a keyframe holds the preview), or its world model lacks a grid
    /// frame's rows (`Key::stale`, E3): the keyframe `catch_up_rows` would write them from may be gone by the time a
    /// re-run starts there (@fable-reviewer). Derived states are made above the floor too, from keys the age policy
    /// thins in a stall. None above a late entry while its re-run is under way, before the swap: the live line's
    /// keyframe there lacks it, so it is no base for anything that follows, and a derived state is valid by its birth
    /// (the valid tail's feed gap). Nor in a standing swap's replaced interval: the old line's keys there stay in the
    /// ring until the interval is pruned ([`Self::prune_replaced`]), and the age trim can hand them over first; they
    /// lack the late entries too (@fable-reviewer's Low). The rules are [`Self::key_current`]'s.
    fn derive(&mut self, dropped: Vec<(Frame, Key<W::Saved>)>) {
        if self.horizon.is_none() {
            return;
        }
        let every = self.config.kept.every.max(1);
        let tail = self.tail();
        let since = self.states_since();
        let close = self.close_states();
        for (k, key) in dropped {
            // A stale key is a base only where its stale frame is its own grid frame: the job writes those physics rows
            // from the key's own physics at its start ([`CopyFrom::build`]), which is what an in-order history wrote
            // there. A key stale from an earlier grid frame can't recompute that frame's rows (M2 F6 E,
            // replica.md 14.2).
            //
            // (Regions, step 4) In a world of parts the states are kept at the same frames on every machine: at the first of
            // each slot, where there is one. Two that were apart work out what both did from a frame of which both have
            // theirs. The one there may be let go after newer ones, once the tail is past it.
            let parts = self.world.in_parts();
            if k < tail && !parts || key.stale.is_some_and(|c| c != k) || !self.key_current(k, &key) {
                continue;
            }
            let slot = Frame(k.0 / every * every);
            // One from before something came in is none any more.
            let there = self.derived.get(&k).is_some_and(|d| self.derived_current(k, d));
            let taken = match parts && k == slot {
                // It is the one that every machine keeps, whatever else is kept in its slot.
                true => there,
                false => {
                    self.derived.range(slot..Frame(slot.0 + every)).next().is_some()
                        || parts && self.ring.get(slot).is_some()
                }
            };
            // But the last one from before a parting is kept whatever its slot has, or whoever plays on for longer would have thinned away
            // the one that the other side still has (@physics-2): what both did is worked out from there. [`Self::trim_derived`] holds it.
            let last_before = since.is_some_and(|a| k <= a && self.derived.range(k..=a).next().is_none());
            if taken && !(parts && (last_before || close.keeps(k) && !there)) {
                continue;
            }
            // Kept for long, it holds no second keyframe: what starts from it writes its rows itself.
            let mut key = key;
            forget_other_rows::<W>(&mut key.world, &key.image);
            self.derived.insert(k, key);
            self.derived_bytes = capped_bytes(self.derived.values().map(|k| &*k.image));
        }
        self.trim_derived();
    }

    /// Whether the live line's key at `k` still holds what the set has below `k`, by what happened since it was saved:
    /// the rules a derived state is born under ([`Self::derive`]), and the settled state's for a ring key
    /// ([`Self::settled_key`]). Not under my own predicted code (C4) or a late pose's preview (`set`); not above a
    /// late entry whose re-run hasn't swapped in, nor in a standing swap's replaced interval (the old line's keys). Nor
    /// without a cell that came in since, or whatever else counts from before it.
    fn key_current(&self, k: Frame, key: &Key<W::Saved>) -> bool {
        !(self.preview_at_or_below(k) || key.set || (self.rerun_late && k > self.rerun_low) || self.replaced_at(k))
            && key.vector.came() == self.cells.arrivals.came_before(k)
    }

    /// [`Self::key_current`] of a derived state. In a standing swap's replaced interval those of the old line went with the change, or lack
    /// what came in since; the others are the copy's own, which came with the swap ([`crate::rerun::Swap::close`]).
    fn derived_current(&self, k: Frame, key: &Key<W::Saved>) -> bool {
        !(self.preview_at_or_below(k) || key.set || (self.rerun_late && k > self.rerun_low))
            && key.vector.came() == self.cells.arrivals.came_before(k)
    }

    /// The kept policy's window, from the present, and its byte cap, applied to the derived states; the one at the
    /// tail stays.
    fn trim_derived(&mut self) {
        let policy = self.config.kept;
        let (tail, now) = (self.tail(), self.frame);
        let oldest = Frame(now.0.saturating_sub(policy.window));
        // While somebody can't be heard, the newest from before that stays, and those since then further and further apart: what
        // both did meanwhile is worked out from there.
        let since = self.states_since();
        let hold = since.and_then(|a| self.derived.range(..=a).next_back().map(|(k, _)| *k));
        let every = policy.every.max(1);
        let thin = Policy { spacing: every, dense: policy.window / every };
        let stays = |k: Frame| k == tail || Some(k) == hold;
        let close = self.close_states();
        let apart = |k: Frame| since.is_some_and(|a| k >= a) && thin.keeps(k, now) || close.keeps(k);
        let old: Vec<Frame> = self.derived.keys().copied().filter(|&k| !stays(k) && k < oldest && !apart(k)).collect();
        for k in old {
            self.drop_derived(k);
        }
        if let (Some(b), Some(a)) = (&mut self.before, since) {
            let hold = b.states.range(..=a).next_back().map(|(k, _)| *k);
            b.states.retain(|k, _| Some(*k) == hold || *k >= a && thin.keeps(*k, now) || close.keeps(*k));
        }
        while self.derived_bytes > policy.max_bytes {
            let Some(k) = self.derived.keys().copied().find(|&k| !stays(k)) else { break };
            self.drop_derived(k);
        }
    }

    fn drop_derived(&mut self, k: Frame) {
        if self.derived.remove(&k).is_some() {
            self.derived_bytes = capped_bytes(self.derived.values().map(|k| &*k.image));
        }
    }

    /// A change at `f` below the floor, within the kept history (P3): fed to the running job, which restarts from
    /// its own kept state if it has passed `f`; a new job when it has none at or below `f`; or a pending start while
    /// the fold finds the base.
    fn rerun_change(&mut self, f: Frame, brings: Brings, source: &dyn EntrySource) {
        self.recheck_only = false;
        if let Some(r) = self.recheck.as_mut().filter(|r| !r.status.done) {
            r.late = Some(r.late.map_or(f, |l| l.min(f)));
        }
        self.rerun_queue(f, brings, source);
    }

    /// [`Self::rerun_change`]'s queueing, which a recheck shares.
    fn rerun_queue(&mut self, f: Frame, brings: Brings, source: &dyn EntrySource) {
        let idle = self.rerun_idle();
        if f < self.base_frame() || self.rerun_floor.is_some_and(|(t, _)| f < t) {
            self.rerun_late = true;
        }
        self.rerun_low = self.rerun_low.min(f);
        // The covered cuts' set vectors above `f` may change.
        self.cut_vectors.retain(|c, _| c.frame <= f);
        // The fold's vectors above `f` no longer hold.
        self.drop_fold_above(f);
        let places = self.job_for_places;
        self.job_for_places = if idle { brings == Brings::Place } else { places && brings != Brings::Action };
        let Some(job) = self.rerun.as_mut() else {
            self.rerun_pending = Some(self.rerun_pending.map_or(f, |p| p.min(f)));
            return;
        };
        // Not fed yet: the job has stepped nothing at or past `f` (its copy stops at the first frame it wasn't fed),
        // and the feed reads `f`'s set from the source when it gets there, so the change is the job's already, as a
        // rewind would make it. A threaded job can't rewind, and without this every change above the feed, such as
        // each entry a history fetch brings in ahead of its job, queued a follow-up that re-ran the job's whole span.
        if f >= self.rerun_fed {
            return;
        }
        // Fed again from there, as the feed reaches it, the job forgetting what it was fed at or past `f`; a threaded job
        // can't (its thread may have stepped those sets and parked a swap from them), so the follow-up re-runs it
        // (@neon-reviewer's High on 96068a5e2).
        if f >= job.frame() && job.rewind_feed(f) {
            self.rerun_fed = self.rerun_fed.min(f);
            return;
        }
        // P6: below the job's frame the job is never rewound. The change waits for the follow-up, which starts once
        // this job ends, so one re-run's time is known when it starts.
        let _ = source;
        self.job_for_places = places;
        self.queue_followup(f, brings);
    }

    /// A change that waits for the follow-up. What is shown already goes with whatever made the follow-up necessary.
    fn queue_followup(&mut self, f: Frame, brings: Brings) {
        self.followup_for_places = match (self.rerun_followup, brings) {
            (_, Brings::Action) => false,
            (Some(_), _) => self.followup_for_places,
            (None, Brings::Place) => true,
            (None, Brings::Shown) => self.job_for_places,
        };
        self.rerun_followup = Some(self.rerun_followup.map_or(f, |g| g.min(f)));
    }

    /// P6: the running job ended (swapped in, stale, or run to the present): the changes it passed over start one
    /// follow-up job, from the lowest.
    fn start_followup(&mut self) {
        self.followup_members = false;
        if let Some(f) = self.rerun_followup.take() {
            self.followup_start = true;
            self.rerun_late = true;
            self.rerun_low = self.rerun_low.min(f);
            self.job_for_places = self.followup_for_places && (self.rerun_pending.is_none() || self.job_for_places);
            self.rerun_pending = Some(self.rerun_pending.map_or(f, |p| p.min(f)));
        }
    }

    /// (M2 F6; design note 4.3 step 1, "check myself first") [`Replica::recheck`]: a change at `from` with no new
    /// entry, through the re-run queue, so it composes with a job running or pending (@engine-architect's condition 1).
    /// Below my last import there is no history of mine to re-run, so it starts from there at the lowest. `NotKept`
    /// when no state at or below it can be a base (nothing started), and when `from` is past my frame.
    pub fn recheck(&mut self, from: Frame, source: &dyn EntrySource) -> Result<(), RootError> {
        // Below my last import there is no history of mine; below the time floor there is (rung 1's re-run goes there,
        // from the newest kept state whose vector matches, replica.md 14.1).
        let at = from.max(self.imported.map_or(Frame(0), |i| i.0.frame));
        let fed_from = self.reported_tail.unwrap_or(Frame(0));
        let tail = self.tail();
        let based = self.candidate_frames(at).into_iter().any(|k| k >= fed_from && k >= tail);
        if self.rerun_start.is_none() || !based || at > self.frame {
            return Err(RootError::NotKept);
        }
        let idle = self.rerun.is_none() && self.rerun_pending.is_none() && self.rerun_followup.is_none();
        // The changes already queued are late entries' (a recheck asks at most once an episode): the job that takes
        // the recheck carries them too.
        let queued = [self.rerun.is_some().then_some(self.rerun_low), self.rerun_pending, self.rerun_followup];
        let late = queued.into_iter().flatten().min();
        let status = pe_seams::Recheck { from, ..pe_seams::Recheck::default() };
        self.recheck = Some(RecheckRun { status, at, armed: false, late });
        self.reruns.rechecks += 1;
        // (@vdw-physics' M2, @engine-architect's ruling) A recheck alone brings no entry: the late-entry terms stay as
        // they were, so the replica keeps vouching, serving and signing at and above `at` while it checks itself. Its
        // job's low is `job_low`.
        let (low, late_before) = (self.rerun_low, self.rerun_late);
        self.rerun_queue(at, Brings::Action, source);
        if idle {
            self.recheck_only = true;
            (self.rerun_low, self.rerun_late) = (low, late_before);
        }
        // A running job fed again from `at` re-steps it from its own state below: it is the recheck.
        let pending = [self.rerun_pending, self.rerun_followup].into_iter().flatten().any(|g| g <= at);
        if self.rerun.is_some()
            && self.rerun_base <= at
            && !pending
            && let Some(r) = self.recheck.as_mut()
        {
            r.armed = true;
        }
        Ok(())
    }

    /// The lowest frame the running or pending job re-runs from: while a recheck is unfinished, never above its frame
    /// (a recheck alone leaves `rerun_low` as it was, and a late entry joining it later lowers `rerun_low` only to the
    /// entry's frame: @engine-architect's Medium on 73810699a); otherwise `rerun_low`.
    fn job_low(&self) -> Frame {
        match self.recheck.as_ref().filter(|r| !r.status.done) {
            Some(r) => self.rerun_low.min(r.at),
            None => self.rerun_low,
        }
    }

    /// A recheck not ended yet ends failed: its job, or the change it waited in, went without a swap of its own
    /// (@neon-reviewer's High: every path that drops a job or a pending change ends it).
    fn abandon_recheck(&mut self) {
        if self.recheck.as_ref().is_some_and(|r| !r.status.done) {
            self.end_recheck(false, true);
        }
    }

    /// The recheck under way ended: its swap `changed` my state or didn't, or it `failed` (no swap).
    fn end_recheck(&mut self, changed: bool, failed: bool) {
        self.recheck_only = false;
        let root = self.own_root.take();
        self.free_beside(root.map(Old::Root));
        if let Some(r) = self.recheck.as_mut().filter(|r| !r.status.done) {
            r.status.done = true;
            r.status.changed = changed;
            r.status.failed = failed;
            self.reruns.rechecks_changed += u64::from(changed);
        }
    }

    /// Each advance (P3): fold towards a pending change and start its job once the base is found, feed the running
    /// job a bounded batch of frames, and step it a bounded number (on this thread until the job has its own).
    fn rerun_tick(&mut self, present: Frame, source: &dyn EntrySource) {
        if let Some(run) = self.import_run.as_mut() {
            run.unasked += 1;
            if run.unasked > IMPORT_UNASKED {
                let run = self.import_run.take();
                self.free_beside(run.map(Old::Import));
            }
        }
        self.count_unknown_diff();
        if self.rerun_start.is_none() || self.horizon.is_none() {
            return;
        }
        // A change below a world taken, passed over by the job that brought that world in: no state here reaches below it.
        // What the world lacks of it is noted, as for a change that comes after. The rest is in it already, so nothing is
        // lost. A change from the world's frame up may have come with it: that one runs from there.
        if let Some(f) = self.rerun_pending
            && let Some(j) = self.import_at.filter(|j| f < *j)
            && self.rerun.is_none()
            && !self.recheck_only
            && self.note_lacked(f, source)
        {
            self.rerun_pending = Some(j);
            self.rerun_low = self.rerun_low.max(j);
        }
        // One fold a tick (@vdw-physics' M1): `None`, no base; `Some(true)`, start; `Some(false)`, still folding.
        let folded = self.rerun_pending.map(|f| (f, self.rerun_fold(f, source)));
        if let Some((_, None)) = folded
            && self.recheck_only
        {
            // (M2 F6) A recheck alone found no base after all: it ends failed, and nothing is lost.
            self.rerun_pending = None;
            self.end_recheck(false, true);
            return;
        }
        if let Some((f, found)) = folded
            && found.unwrap_or_else(|| {
                // A frame below the change isn't kept: no base can be found (the source broke `keep_from`).
                self.rerun_pending = None;
                let (low, followup) = (self.rerun_low, self.rerun_followup);
                if self.put_back_deferred(low, followup) {
                    self.settle_put_back();
                } else {
                    self.lose_rerun(f);
                }
                self.reruns.no_base += 1;
                self.followup_start = false;
                self.faults += 1;
                self.abandon_recheck();
                false
            })
        {
            self.rerun_pending = None;
            self.start_rerun_at(f, source);
        }
        // (M2 F6 E) No fold on to the floor for the covered cuts' line: no cut is rooted, and in a drain each tick's change
        // dropped the marks above it again, so that fold ran at its cap every tick for nothing (row 5's 45 s profile:
        // 2.4 ms a tick on a founder).
        let floor = self.floor_frame();
        // The job reads no frame the live line hasn't stepped: its present is the live frame when that trails the
        // present. A driver may withhold a change at or past the replica's frame (the seam allows it; pe-app's
        // coalescer does, as the live line steps those frames with it anyway), so an entry landing in a frame the job
        // had read past the live line was never reported, and the copy lacked it for good (the finality stop at 9 ms
        // a frame, 2026-12-03). Every frame the job reads is below the replica's frame at the next advance, where any
        // change is reported.
        let cap = present.min(self.frame);
        let Some(job) = self.rerun.as_mut() else { return };
        if let Some(d) = job.take_dry() {
            self.l4_dry.push(d);
        }
        if let Some(m) = job.take_masked() {
            // `took_masked`, field by field: `job` borrows `self.rerun`. The job's record keeps a copy.
            self.reruns.mask.count(&m);
            self.rerun_mask = Some(m.clone());
            self.l4_masked.push(m);
        }
        // The feed stays within RERUN_FEED_AHEAD of the job's frame, so a long backlog read from the log on disk
        // doesn't pile up in the job's queue.
        let ahead = Frame(job.frame().0 + RERUN_FEED_AHEAD);
        // (M2 A4) A history fetch's job is fed only from the advance after its thread checked the image's root: the
        // driver re-bases agreement once it sees the check, so the source holds the frames from the signed one.
        let gated = match self.history.as_mut() {
            Some(h) if !h.open => {
                h.open = h.cell.checked.load(Ordering::SeqCst);
                true
            }
            _ => false,
        };
        let to = if gated { self.rerun_fed } else { cap.min(Frame(self.rerun_fed.0 + RERUN_FEED_FRAMES)).min(ahead) };
        let history_wait = u64::from(self.rate.hz()) * HISTORY_FEED_WAIT_S;
        let spilled_before = self.spill_reads.load(Ordering::Relaxed);
        let mut loads = self.loads.as_mut().filter(|_| self.history.is_none()).map(|l| (l, source.horizon()));
        while self.rerun_fed < to
            && self.spill_reads.load(Ordering::Relaxed).saturating_sub(spilled_before) < RERUN_FEED_SPILLED
        {
            let g = self.rerun_fed;
            if let Some((l, here)) = &mut loads
                && l.waits(g, here.unwrap_or_default(), present, self.rate.hz())
            {
                // It stands still for want of actions, not since this machine is too slow: that would have a newer world asked for.
                self.catchup.clear();
                break;
            }
            // (M2 A4) A history job's gap frame at or above the source's h isn't complete yet: wait for it, no fault,
            // up to `HISTORY_FEED_WAIT_S` since h last moved; past that it is fed as it stands, and what links later
            // comes as a change.
            if let Some(h) = self.history.as_mut()
                && g < h.gap_top
                && source.horizon().is_none_or(|hz| g >= hz)
            {
                if h.waited_h != source.horizon() {
                    (h.waited_h, h.waiting) = (source.horizon(), None);
                }
                let since = *h.waiting.get_or_insert(present);
                if present.0.saturating_sub(since.0) <= history_wait {
                    break;
                }
                // h stood still that long: nobody fills the gap now. Not waited for again at each frame of it.
                h.gap_top = g;
            }
            debug_assert!(g < self.frame, "the job read {g:?}, which the live line hasn't stepped ({:?})", self.frame);
            // A frame the source keeps neither in memory nor on disk is never stepped as an empty one: the copy would
            // be wrong. The source fed the base, so its cap passed the feed since the job started (the held-over item,
            // (B2)): the job ends as a failed one does, counted as `feed_gone`.
            let Some(set) = entries_kept(source, g, &self.spill_reads).map(Cow::into_owned) else {
                // (M2 A4) A history job's frame at or above the source's kept start that isn't there yet: agreement is
                // still fetching it after its re-base. The job waits for it, no fault, up to `HISTORY_FEED_WAIT_S`; a
                // frame below the kept start, or one still missing past the wait, is gone as for any job.
                if let Some(h) = self.history.as_mut()
                    && g >= source.kept_from()
                {
                    let since = *h.waiting.get_or_insert(present);
                    if present.0.saturating_sub(since.0) <= history_wait {
                        break;
                    }
                }
                self.end_rerun_lost();
                self.reruns.feed_gone += 1;
                return;
            };
            if let Some(h) = self.history.as_mut() {
                h.waiting = None;
            }
            // (M2 F1, M3) The copy steps these, not this replica: their chains' authors are learnt here.
            for e in &set {
                self.chain_authors.entry(e.entry.chain).or_insert(e.entry.author);
            }
            match job.feed(g, set, cap) {
                Ok(crate::rerun::Fed::Missed(_)) => {
                    self.end_history();
                    self.drop_rerun();
                    self.swap_wait = None;
                    self.reruns.missed += 1;
                    self.rerun_pending = Some(g);
                    return;
                }
                Ok(_) => self.rerun_fed = Frame(g.0 + 1),
                Err(_) => return self.fail_rerun(),
            }
        }
        if let Some(g) = job.take_missed() {
            self.end_history();
            self.drop_rerun();
            self.swap_wait = None;
            self.reruns.missed += 1;
            self.rerun_pending = Some(g);
            return;
        }
        job.set_present(cap);
        job.set_swap_floor(if self.swap_at_floor { Frame(floor.0.saturating_sub(1)) } else { floor });
        // B1: the copy keeps its newest state at or below the queued follow-up's change, or, with none queued, at or
        // below the source's horizon (the arrival edge of a backlog that comes oldest first: the told row's changes
        // land at it, 406 of 407), so the swap hands over a base near the next follow-up's change. A heuristic, not an
        // invariant: the replica keeps the largest horizon it was given, a source can report a change below it above
        // the tail (uncounted), and a later change can land below a queued follow-up's. A follow-up that starts below
        // its pinned state, or with none, is the base search's fallback, counted in `followup_unpinned`.
        job.pin(self.rerun_followup.or(self.horizon));
        // P6: no hold. A job is never rewound, so it never waits behind the horizon for a backlog: a stamp that lands
        // behind it goes to the follow-up (a steady late member held the swap off for good under the old hold).
        job.set_hold(None);
        let stepped = job.step(RERUN_STEP_FRAMES);
        self.rerun_roots.extend(job.take_roots());
        // The gap reported is to the real present, so a slow live line's lag still shows (@fable-reviewer).
        let gap = present.0.saturating_sub(job.frame().0);
        // A copy within a grid step of the cap, below the present, can go no faster than the live line: not stalled.
        let capped = cap < present && cap.0.saturating_sub(job.frame().0) <= self.config.cut_every;
        (self.rerun_now, self.rerun_gap) = (present, gap);
        self.rerun_since.get_or_insert(present);
        // L2: a restarted copy's gap jumps up inside the window, which would read as a stall; start the samples afresh.
        let restarts = job.counts().1;
        if restarts != self.catchup_restarts {
            self.catchup_restarts = restarts;
            self.catchup.clear();
        }
        if let Some(stalled) = catchup_sample(&mut self.catchup, present, gap, self.swap_within.unwrap_or(0)) {
            // A sample with the copy at the cap is counted apart, never as a stall (@engine-architect's P5 condition).
            if capped {
                self.reruns.catchup_capped += 1;
            }
            let stalled = stalled && !capped;
            self.catchup_stalled = stalled;
            if stalled && !self.catchup_counted {
                self.catchup_counted = true;
                self.reruns.catchup_stalls += 1;
            }
        }
        // A1: a swap is installed only at or below the live frame (`install`'s contract, the feed cap's). The live line
        // can be below a parked swap's frame after a roll-back (a change below the floor re-steps from the floor), and
        // during a replay: the swap then waits, parked, until the live line has stepped to its frame. Taking it there
        // was `Stale`, which threw the job away and restarted from the lowest late entry (the told row's member 1 at
        // 4 ms: base 6 to 2700, twice). While it waits, a change at or above T rewinds its feed and one below T queues
        // the follow-up, as for any running job. What bounds the wait: the live line's re-step from its roll-back
        // floor to T, between changes; a member whose live line is pinned below T by changes arriving faster than that
        // re-step waits as long as they do (counted: `parked_waits`, `parked_wait_max`). The take checks the swap's frame
        // again, under a threaded job's outbox lock: its thread can publish a swap above the live line after the check
        // here.
        let waits = job.frame() > self.frame;
        let (parked, frame) = (job.parked_swap(), self.frame);
        // It waits parked too until a lone recheck's comparison has my own root there.
        let asks = !waits && parked.is_some_and(|t| self.recheck_waits(t));
        if waits {
            if parked.is_some() {
                let since = *self.swap_wait.get_or_insert_with(|| {
                    self.reruns.parked_waits += 1;
                    present
                });
                self.reruns.parked_wait_max = self.reruns.parked_wait_max.max(present.0.saturating_sub(since.0));
            }
        } else if !asks && let Some(swap) = self.rerun.as_mut().and_then(|job| job.take_swap_at_or_below(frame)) {
            if let Some(since) = self.swap_wait.take() {
                self.reruns.parked_wait_max = self.reruns.parked_wait_max.max(present.0.saturating_sub(since.0));
            }
            let mut job = self.rerun.take().expect("running");
            self.l4_dry.extend(job.take_dry());
            self.took_job(job.as_mut(), "swap");
            let (unmatched, restarts, frames) = job.counts();
            self.reruns.unmatched += unmatched;
            self.reruns.restarts += restarts;
            self.reruns.frames += frames;
            self.reruns.done += 1;
            self.last_rerun =
                Some(RerunDone { base: self.rerun_base, frame: job.frame(), vector: job.vector(), root: job.root() });
            let installing = std::time::Instant::now();
            let installed = self.rerun_install.map_or(Installed::Stale, |install| install(self, swap));
            // The world that goes is freed where the job ran.
            if let Some(left) = self.leaving.take() {
                job.bury(left);
            }
            match installed {
                Installed::Done => {
                    self.resims.swapped(installing.elapsed(), self.reached.0.saturating_sub(self.frame.0));
                    self.reruns.swaps += 1;
                    // (M3 A8, 1c-1) The copy may lack a change of who is a member that came behind its feed, though the
                    // line it replaced had it (@neon-reviewer). It may bring in a branch the source has left since the
                    // job was fed it: no report noted that, as the live line hadn't stepped it.
                    self.full_hold |= self.followup_members || self.left_path(source);
                    self.leave_out_places(source);
                    self.read_lacked_members(source);
                    self.start_followup();
                }
                Installed::Twin => {
                    // (M2 F6) A recheck that found my state right: the live line stays, nothing else waits on it.
                    self.start_followup();
                    self.settle_put_back();
                }
                Installed::Stale => {
                    // The live line stays as it was; a new job re-runs the late entries from a base below them. The
                    // job's record ends unfinished: its swap wasn't installed (@neon-reviewer's Low). A history job's
                    // ends: no base of this line holds its history (M2 A4).
                    self.resims.job_dropped(self.rerun_thread.is_some());
                    self.reruns.install_failed += 1;
                    self.end_history();
                    if self.recheck_only {
                        // (M2 F6) A recheck alone's copy can't go in: it ends failed, and re-runs nothing.
                        self.end_recheck(false, true);
                    } else {
                        // From the job's low, a recheck's frame included; the recheck is armed again when it starts.
                        self.rerun_pending = Some(self.job_low());
                        if let Some(r) = self.recheck.as_mut().filter(|r| !r.status.done) {
                            r.armed = false;
                        }
                    }
                    self.start_followup();
                }
                Installed::Refused => {
                    self.end_history();
                    // C3: the live line stays as it was, and the cuts holding the late entries go back to it
                    // (@engine-architect's M1): the job's roots go, so `rerun_root` answers none, my root there
                    // differs from the others', and those cuts finalize as `Diverged` for the ladder to repair. Rung 1
                    // can't, as `Cv`'s state lacks the late entries (stamped below it): it refuses until an import.
                    let low = self.job_low();
                    self.resims.job_dropped(self.rerun_thread.is_some());
                    self.reruns.install_failed += 1;
                    self.faults += 1;
                    // R2: a deferred change's live line goes back and steps it itself; the cuts holding it are the
                    // live line's again, rooted as any other.
                    let (deferred, followup) = (self.deferred, self.rerun_followup);
                    self.cancel_rerun();
                    self.deferred = deferred;
                    // Not covered by the put-back (no deferral, or one the floor passed, or no key to go back to, or a
                    // late entry or follow-up below where it went back, as they stood before the cancel): the live line
                    // lacks the late entries, as before R2 (@engine-architect's Low, @neon-reviewer's 2c).
                    let covered = self.put_back_deferred(low, followup);
                    if !covered || low < self.floor_frame() {
                        self.cv_lacks_late = Some((Frame(u64::MAX), low));
                    }
                }
            }
            return;
        }
        // P3's end of a job without a swap: parked AT its present, the live frame (a threaded job's report can be one
        // its thread made before it took the feeds that moved its present: the base, parked, with nothing stepped),
        // and only when no swap is wanted. With swaps a job's only end is its swap, as dropping it would leave the live
        // line without the late entries; a parked one waits for the present to move on to a grid frame it may swap at.
        match stepped {
            Ok(report)
                if report.parked && report.frame >= cap && self.rerun_fed >= cap && self.rerun_install.is_none() =>
            {
                let mut job = self.rerun.take().expect("running");
                self.l4_dry.extend(job.take_dry());
                self.took_job(job.as_mut(), "done");
                let (unmatched, restarts, frames) = job.counts();
                self.reruns.unmatched += unmatched;
                self.reruns.restarts += restarts;
                self.reruns.frames += frames;
                self.reruns.done += 1;
                self.last_rerun = Some(RerunDone {
                    base: self.rerun_base,
                    frame: job.frame(),
                    vector: job.vector(),
                    root: job.root(),
                });
                self.start_followup();
            }
            Ok(_) => {}
            Err(_) => self.fail_rerun(),
        }
    }

    /// Fold the set's vector from the tail towards `f` + 1, at most [`RERUN_FOLD_FRAMES`] frames this call, marking it
    /// at the frames of the states kept there. True once it has passed `f`; `None` if a frame on the way isn't kept
    /// (`entries_at` gave `None`: the source broke [`EntrySource::keep_from`]). The set at a frame is `entries_at`'s,
    /// which is what a step applies only while a step applies every entry it returns, refused ones included (P1's L2;
    /// @engine-architect): true under part (2)'s semantics, and of the mock sources the tests use.
    fn rerun_fold(&mut self, f: Frame, source: &dyn EntrySource) -> Option<bool> {
        let tail = self.tail();
        // A state made after the fold passed its frame, such as one the live line stepped again, has no mark there. The tail
        // may rest on it: then the fold starts again there, so that the tail's state is a base. Not from a copy's state or a
        // replaced key, which may lack an entry the fold has: without a state of the tail's own the fold goes on.
        let passed = self.fold.as_ref().is_some_and(|(at, _)| *at >= tail) && !self.fold_marks.contains_key(&tail);
        if let Some(v) = passed.then(|| self.tail_state(tail)).flatten() {
            self.reruns.fold_tail_restarts += 1;
            self.fold_marks.insert(tail, v.clone());
            self.fold = Some((tail, v));
        } else if self.fold.as_ref().is_none_or(|(at, _)| *at < tail) {
            // The fold's own mark at the tail, where it has one: the set there, with every entry the source holds
            // below it. The tail's state is the live line's, which can lack some: a kept final cut that left out my
            // held-over entries, which a later cut includes and a swap brought in. Starting from it, every set the fold
            // marked from there lacked them, and no cut at or above T ever matched T's held state (C1): `Pending` for
            // good (v0.1.3's cliff, the 40 s dark row's member 2, once a swap had wound the fold back below a tail
            // that then rose). A change below a mark drops it, so a mark at the tail still holds.
            let mark = self.fold_marks.get(&tail).cloned();
            if mark.is_none() && self.rerun_floor.is_some() {
                self.reruns.fold_fallback_after_swap += 1;
            }
            let Some(v) = mark.or_else(|| self.tail_vector(tail)) else {
                return Some(false);
            };
            self.fold_marks.insert(tail, v.clone());
            self.fold = Some((tail, v));
        }
        let mut candidates: BTreeSet<Frame> = self.candidate_frames(f).into_iter().collect();
        candidates.insert(self.floor_frame());
        let (mut at, mut v) = self.fold.take().expect("set above");
        let end = Frame((at.0 + RERUN_FOLD_FRAMES).min(f.0 + 1));
        let (started, from) = (std::time::Instant::now(), at);
        while at < end {
            if candidates.contains(&at) {
                self.fold_marks.insert(at, v.clone());
            }
            let Some(entries) = entries_kept(source, at, &self.spill_reads) else {
                // Kept neither in memory nor on disk: folding it as empty would mark wrong vectors. The fold starts
                // again from the tail.
                self.fold = None;
                return None;
            };
            v.fold_entries(at, entries.iter());
            at = Frame(at.0 + 1);
            if at.0.is_multiple_of(FOLD_CHECK_EVERY) && started.elapsed() >= self.fold_budget {
                break;
            }
        }
        self.reruns.fold_calls += 1;
        self.reruns.fold_frames_most = self.reruns.fold_frames_most.max(at.0 - from.0);
        if candidates.contains(&at) {
            self.fold_marks.insert(at, v.clone());
        }
        let done = at > f;
        self.fold = Some((at, v));
        Some(done)
    }

    /// The frames of the states a re-run may start from at or below `f`: the ring's, the derived ones, the re-run
    /// states and the first state's, newest first.
    fn candidate_frames(&self, f: Frame) -> Vec<Frame> {
        let mut frames: Vec<Frame> = self.ring.frames().filter(|k| *k <= f).collect();
        frames.extend(self.derived.range(..=f).map(|(k, _)| *k));
        frames.extend(self.rerun_states.range(..=f).map(|(k, _)| *k));
        frames.extend(self.first.as_ref().map(|(k, _)| *k).filter(|k| *k <= f));
        frames.sort_unstable_by(|a, b| b.cmp(a));
        frames.dedup();
        frames
    }

    /// The vector a fold from the tail starts with. A copy's state there may lack an entry, so it is read only where the
    /// tail has none of its own.
    fn tail_vector(&self, tail: Frame) -> Option<Vector> {
        self.tail_state(tail).or_else(|| self.state_vector(tail))
    }

    /// The vector of the state the tail rests on at `tail` ([`Self::tail`]): a derived state or the first one; at the floor,
    /// the ring's key, if it is the live line's.
    fn tail_state(&self, tail: Frame) -> Option<Vector> {
        (self.derived.get(&tail).map(|s| s.vector.clone()))
            .or_else(|| self.first.as_ref().filter(|(f, _)| *f == tail).map(|(_, s)| s.vector.clone()))
            .or_else(|| self.ring.get(tail).filter(|key| self.key_current(tail, key)).map(|s| s.vector.clone()))
    }

    /// The vector of the state kept at `k` (a re-run state, a derived one, the first state, or a ring keyframe).
    fn state_vector(&self, k: Frame) -> Option<Vector> {
        (self.rerun_states.get(&k).map(|s| s.vector.clone()))
            .or_else(|| self.derived.get(&k).map(|s| s.vector.clone()))
            .or_else(|| self.first.as_ref().filter(|(f, _)| *f == k).map(|(_, s)| s.vector.clone()))
            .or_else(|| self.ring.get(k).map(|s| s.vector.clone()))
    }

    /// Start a job for a change at `f` from the newest state at or below it that is a valid base for the set (the
    /// fold's marks), or count `no_base` and the protocol fault it was before P3.
    fn start_rerun_at(&mut self, f: Frame, source: &dyn EntrySource) {
        // A base below the tail the source was told can't be fed (it may have trimmed below it), and starting there
        // would send the tail back (@engine-architect's L1 on P2-1): a kept cut is held below the tail, and the newest
        // state at or below `f` may not be a valid base.
        let fed_from = self.reported_tail.unwrap_or(Frame(0));
        // The job's first feed is the base's own frame: a base whose frame the source keeps neither in memory nor
        // on disk would fail at once, counting a fault, and a fold mark can outlive the frame it was taken at (the
        // source's time cap moved past it since). So it is no base, and the change takes the no-base path below,
        // counted in `base_gone` too (the held-over item: pe-app's join-wait row seeded a job from frame 6 past
        // `keep_s`, and it failed). The check reads as the feed does, once per candidate, without the replica's own
        // spill-read count (a source may count its misses, as pe-agree's does). The search goes on past a frame the
        // source dropped: a source needn't drop a prefix.
        let feedable = |k: Frame| source.entries_at(k).is_some() || source.entries_spilled(k).is_some();
        let mut gone = false;
        let mut usable = |k: Frame| {
            if k < fed_from || !self.fold_marks.get(&k).is_some_and(|set| self.valid_base(k, set)) {
                return false;
            }
            let fed = feedable(k);
            gone |= !fed;
            fed
        };
        let candidates = self.candidate_frames(f);
        let mut base = candidates.iter().copied().find(|&k| usable(k));
        // With `skip_unsigned_roots` a ring key off the cut grid lacks the rows of a cut below it, which a script added
        // to the copy before its next cut would read: the key at that cut, at most an interval older and kept as long,
        // is the base instead (@design-reviewer's Low). Off the grid still, when that one isn't a base.
        if self.config.skip_unsigned_roots
            && let Some(k) = base
            && self.base_kind(k) == Some(BaseKind::Ring)
            && let Some(c) = self.ring.get(k).and_then(|key| key.stale).filter(|&c| c != k)
            && self.ring.get(c).is_some_and(|key| key.rows_ready(c))
            && candidates.contains(&c)
            && usable(c)
        {
            base = Some(c);
        }
        let (Some(k), Some(start)) = (base, self.rerun_start) else {
            self.dropped_tail.clear();
            if self.recheck_only {
                // (M2 F6) A recheck alone found no base after all: it ends failed, and nothing is lost.
                self.end_recheck(false, true);
                return;
            }
            // R2: a deferred change with no base goes back on the live line, as from `rerun_tick`'s (@neon-reviewer's
            // 2a).
            let (low, followup) = (self.rerun_low, self.rerun_followup);
            if self.put_back_deferred(low, followup) {
                self.settle_put_back();
            } else {
                self.lose_rerun(f);
            }
            self.reruns.no_base += 1;
            self.reruns.base_gone += u64::from(gone);
            self.followup_start = false;
            self.faults += 1;
            self.abandon_recheck();
            return;
        };
        let stack = self.runner.as_deref().and_then(|r| r.stack_size());
        // L4 piece 3: with masked jobs on, the job is handed what its dry run reads (`start` takes it).
        self.pending_dry = self.config.masked_jobs.then(|| self.dry_input(k, source));
        let job = start(self, k).and_then(|seed| match self.rerun_thread {
            Some(on_start) => crate::rerun::ThreadedJob::spawn(seed, k, on_start, stack)
                .ok()
                .map(|j| Box::new(j.with_reaper(self.reaper.clone())) as Box<dyn Job>),
            None => seed(None),
        });
        self.pending_dry = None;
        self.dropped_tail.clear();
        match job.map(|j| match self.rerun_wrap {
            Some(wrap) => wrap(j),
            None => j,
        }) {
            Some(mut job) => {
                if let Some(r) = self.recheck.as_mut().filter(|r| !r.status.done && k <= r.at) {
                    r.armed = true;
                }
                job.set_swap_within(self.swap_within);
                // From its start, so a threaded job draining its first feeds can't park at or below the floor before
                // the first tick sends it (@neon-reviewer's Low 4 on fault 3).
                let floor = self.floor_frame();
                job.set_swap_floor(if self.swap_at_floor { Frame(floor.0.saturating_sub(1)) } else { floor });
                // A job from at or below a lost change re-runs it: its cuts are this job's again (L2).
                if self.rerun_lost.is_some_and(|l| k <= l) {
                    self.rerun_lost = None;
                }
                self.loss_anew = self.loss_anew.filter(|l| *l < k);
                self.rerun = Some(job);
                self.rerun_mask = None;
                self.catchup.clear();
                self.catchup_stalled = false;
                self.catchup_counted = false;
                self.catchup_restarts = 0;
                self.rerun_since = None;
                self.swap_wait = None;
                // B1's counts: a follow-up's base, its frames to re-step, and whether it started below the newest
                // state a swap handed over at or below its change (the pin missed: the base search's fallback).
                if std::mem::take(&mut self.followup_start) {
                    self.reruns.followups += 1;
                    self.reruns.followup_frames += self.frame.0.saturating_sub(k.0);
                    let pinned = self.rerun_states.range(..=f).next_back().map(|(g, _)| *g);
                    if pinned.is_none_or(|g| k < g) {
                        self.reruns.followup_unpinned += 1;
                    }
                }
                self.rerun_fed = k;
                self.rerun_base = k;
                self.rerun_base_vector = self.fold_marks.get(&k).cloned().unwrap_or_default();
                self.cut_vectors.clear();
                self.rerun_wanted.clear();
                self.reruns.started += 1;
                // The job's seed came from `rerun_seed`, which takes the base `base_kind` names: a started job has one.
                let kind = self.base_kind(k);
                debug_assert!(kind.is_some(), "a job started at {k:?} with no base");
                match kind {
                    Some(BaseKind::Swapped) => self.reruns.base_swapped += 1,
                    Some(BaseKind::Derived) => self.reruns.base_derived += 1,
                    Some(BaseKind::First) => self.reruns.base_first += 1,
                    Some(BaseKind::Ring) => self.reruns.base_ring += 1,
                    None => self.reruns.base_unknown += 1,
                }
            }
            None => {
                // (M2 F6) A recheck whose job couldn't start ends failed, as one whose job failed does.
                if let Some(r) = self.recheck.as_mut().filter(|r| !r.status.done && k <= r.at) {
                    r.armed = true;
                }
                // `fail_rerun` keeps the job's base as lost: this one's, never the last job's.
                self.rerun_base = k;
                self.fail_rerun();
            }
        }
    }

    fn fail_rerun(&mut self) {
        let mismatch = self.history.as_ref().is_some_and(|h| h.cell.mismatch.load(Ordering::SeqCst));
        self.end_rerun_lost();
        if !mismatch {
            self.reruns.failed += 1;
        }
    }

    /// (M2 A4) The history fetch's job ended without its swap: counted as the image's root (the donor's: true) or
    /// otherwise. `None` when no history job ran. However one patched onto a state of mine failed, that state may be why (a
    /// damaged one can't be put together, say), so the next compares with none ([`Replica::pull_base`]).
    fn end_history(&mut self) -> Option<bool> {
        let h = self.history.take()?;
        self.own_base_refused |= h.onto_own;
        self.release_diff_pin(h.base);
        self.put_back_superseded(h.superseded, h.lost);
        let mismatch = h.cell.mismatch.load(Ordering::SeqCst);
        if mismatch {
            self.history_refused(h.onto_own);
        } else {
            self.reruns.history_failed += 1;
        }
        Some(mismatch)
    }

    /// A history's base wasn't the signed state.
    fn history_refused(&mut self, onto_own: bool) {
        self.reruns.history_mismatches += 1;
        self.reruns.history_onto_own_refused += u64::from(onto_own);
    }

    /// The running job dropped without a result, its change (and its follow-up's) kept as lost, and the protocol fault
    /// counted: a failed job's end, and a feed that met a frame the source dropped (`feed_gone`).
    fn end_rerun_lost(&mut self) {
        self.swap_wait = None;
        self.followup_start = false;
        if self.recheck.as_ref().is_some_and(|r| !r.status.done) {
            let alone = self.recheck_only;
            self.end_recheck(false, true);
            if alone {
                // (M2 F6) A recheck's own job: no late entry rode on it, so nothing is lost and no fault counts.
                self.drop_rerun();
                self.rerun_followup = None;
                return;
            }
        }
        // (M2 A4) A history job whose image wasn't the signed one changed nothing and lost nothing: the driver never
        // re-based, and asks another donor. No fault of this machine's.
        if self.end_history() == Some(true) {
            self.drop_rerun();
            self.rerun_followup = None;
            return;
        }
        let lost = [Some(self.rerun_base), self.rerun_followup].into_iter().flatten().min();
        let (low, followup) = (self.rerun_low, self.rerun_followup);
        self.drop_rerun();
        self.rerun_followup = None;
        self.faults += 1;
        // R2: a deferred change the live line steps itself is lost to no one; the re-run's state clears only when
        // nothing else stands (a swap, a lost change, a start) (@neon-reviewer's 2b).
        if self.put_back_deferred(low, followup) {
            self.settle_put_back();
            return;
        }
        if let Some(l) = lost {
            self.lose_rerun(l);
        }
    }

    /// A change at `f` no job will re-run for now: the lowest such is kept (`rerun_lost`).
    fn lose_rerun(&mut self, f: Frame) {
        if self.rerun_lost.is_none_or(|l| f < l) {
            let kept = self.candidate_frames(f).first().copied();
            self.lost_why = Some(pe_seams::WhyLost {
                why: self.whys.get(&f).copied().unwrap_or("a change of its own"),
                at: self.frame,
                floor: self.floor_frame(),
                read_from: self.reported_tail,
                settled: self.open_since,
                kept,
            });
        }
        if self.rerun_lost.is_none() {
            (self.loss_let, self.loss_anew) = (false, None);
        }
        if self.loss_let {
            self.loss_anew = Some(self.loss_anew.map_or(f, |l| l.min(f)));
        }
        self.rerun_lost = Some(self.rerun_lost.map_or(f, |l| l.min(f)));
        // What is there from before stays for as long as nothing new comes, and nobody is given anything from after it. The state at the last
        // settled frame stays in any case: the player's own places go on from there.
        let last = self.open_since.map_or(f, |s| s.max(f));
        self.given.retain(|at, _| *at <= last);
    }

    /// Something from `f` on is to be stepped again, since `why`. The newest reasons are kept, for the log.
    pub(super) fn note_why(&mut self, f: Frame, why: &'static str) {
        if f < self.frame {
            self.whys.insert(f, why);
            // One too many: the lowest goes, but never the one just noted. What goes far back is the lowest, and the log is to say why.
            let gone = (self.whys.len() > 64).then(|| self.whys.keys().copied().find(|k| *k != f)).flatten();
            if let Some(gone) = gone {
                self.whys.remove(&gone);
            }
        }
    }

    /// The frame of a lost change from which on this world is wrong, unless it counts as it is ([`Replica::let_loss_be`]).
    fn open_loss(&self) -> Option<Frame> {
        if self.loss_let { self.loss_anew.filter(|_| self.rerun_lost.is_some()) } else { self.rerun_lost }
    }

    /// Whether an action from before this world's start is missing from it, and this world doesn't count as it is all the same.
    pub(crate) fn lacks_an_action(&self) -> bool {
        self.import_at.is_some() && (self.began_lacking || self.lacked.iter().any(|l| !self.lacked_let.contains(l)))
    }

    /// R2: the job that was to bring a deferred change in won't (it failed, found no base, or its swap was refused), so
    /// the live line goes back to the change and steps it inline, however long that takes (the next advance's re-step).
    /// True when the live line then holds every late entry a re-run was for, so none is lost.
    fn put_back_deferred(&mut self, low: Frame, followup: Option<Frame>) -> bool {
        let floor = self.rollback_floor();
        let Some(d) = self.deferred.take().filter(|d| *d >= floor && *d < self.frame) else {
            return false;
        };
        let restore = std::time::Instant::now();
        let Some(k) = self.roll_back(d) else {
            return false;
        };
        let awake = self.awake_count();
        self.resims.rolled_back(k, self.reached, restore.elapsed(), awake);
        self.note_rollback_depth(k);
        self.put_back = Some(self.put_back.map_or(k, |p| p.min(k)));
        self.reruns.deferred_put_back += 1;
        k <= low && followup.is_none_or(|g| k <= g)
    }

    /// R2: a put-back covered every late entry a re-run was for (`low` and the follow-up as they stood before the job
    /// ended): with no job, start, follow-up, swap or lost change left, the live line lacks nothing, as after an inline
    /// roll-back (@neon-reviewer's 2d).
    fn settle_put_back(&mut self) {
        if self.rerun.is_none()
            && self.rerun_pending.is_none()
            && self.rerun_followup.is_none()
            && self.rerun_floor.is_none()
            && self.rerun_lost.is_none()
        {
            self.rerun_late = false;
            self.rerun_low = Frame(u64::MAX);
        }
    }

    /// R2's preview counts ([`RerunCounts::kept_pose_over`]): a change at `f` kept inline only because a late pose's
    /// preview stood, by whether every entry the live line lacks from `f` up is a hand pose, and whether the routing
    /// would have deferred it (over the budget and over a swap's cost here, rule (a)).
    fn count_kept_under_preview(&mut self, f: Frame, over: bool, source: &dyn EntrySource) {
        let poses = (f.0..self.frame.0).map(Frame).all(|g| {
            let stepped = self.stepped.get(&g);
            source.entries_at(g).is_none_or(|all| {
                all.iter().filter(|e| stepped.is_none_or(|ids| !ids.contains(&e.id()))).all(|e| W::is_pose(e))
            })
        });
        let c = &mut self.reruns;
        *match (poses, over) {
            (true, true) => &mut c.kept_pose_over,
            (true, false) => &mut c.kept_pose_within,
            (false, true) => &mut c.kept_other_over,
            (false, false) => &mut c.kept_other_within,
        } += 1;
    }

    /// R2: an inline roll-back to `k` brought back every late entry a job was running for (all were deferred changes at
    /// or above it, no swap standing): the job would only swap in what the live line now steps, so it goes. Not a history's
    /// or a taken world's, which brings more than that (@physics-2, @design-reviewer): dropped here, it counted neither as in
    /// nor as failed, so its driver waited for it for good.
    fn drop_deferred_job(&mut self, k: Frame) {
        let covered = self.history.is_none()
            && k <= self.rerun_low
            && self.rerun_followup.is_none_or(|g| k <= g)
            && self.rerun_pending.is_none_or(|g| k <= g)
            && self.rerun_floor.is_none()
            && self.rerun_lost.is_none()
            && !self.recheck.as_ref().is_some_and(|r| !r.status.done)
            && (self.rerun.is_some() || self.rerun_pending.is_some());
        if !covered {
            return;
        }
        self.reruns.jobs_covered += u64::from(self.rerun.is_some());
        self.drop_rerun();
        self.swap_wait = None;
        self.followup_start = false;
        self.rerun_pending = None;
        self.rerun_followup = None;
        self.rerun_late = false;
        self.rerun_roots.clear();
        self.cut_vectors.clear();
        self.rerun_wanted.clear();
        self.rerun_low = Frame(u64::MAX);
        self.reruns.deferred_dropped += 1;
    }

    /// (S2 v1.35, the bundle-only diff) Before a history job's swap replaces my line: my line's state at the job's base
    /// g (`diff_pin`: the ring's key there when the take's pull started, or saved as my live line last stepped g)
    /// against the image's state there (the job's checked base). Different entry sets answer `SetsDiffer`; equal ones
    /// are compared leaf by leaf by their hashes ([`differing_trees`]). Never a held root, never a re-step; a state a
    /// late pose's preview wrote, one whose rows a re-step left unwritten (E3), a replaced line's, or none known at g,
    /// leaves it unknown. Once per job, at its swap: two trees built and descended where their hashes differ, beside the
    /// driver's thread, since a tree goes over the whole world. Only the take's own job reaches it: the history job is the replica's
    /// one re-run job while it runs, and `install` takes `history` at any swap (@fable-reviewer's question). A pin at
    /// another frame (a newer take's pull) is left alone (@design-reviewer's low).
    fn note_history_diff(&mut self) {
        let Some(h) = &self.history else { return };
        if self.history_diff.as_ref().is_some_and(|d| d.at == h.base) {
            return;
        }
        let g = h.base;
        let base = h.cell.base.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|b| b.0.clone());
        let mut image_heads = h.heads.clone();
        image_heads.sort_unstable_by_key(|h| h.chain);
        let mine = match self.diff_pin.as_ref() {
            Some((at, _)) if *at == g => self.diff_pin.take().and_then(|(_, mine)| mine),
            _ => None,
        };
        let clock = std::time::Instant::now();
        let answer = Arc::new(OnceLock::new());
        let known = match (mine, base, self.aside) {
            (Some((_, MySet::Holed)), Some(_), _) => Some(pe_seams::DiffAt::SetsDiffer),
            (Some((_, MySet::Heads(heads))), Some(_), _) if heads != image_heads => Some(pe_seams::DiffAt::SetsDiffer),
            (Some((mine, MySet::Heads(_))), Some(theirs), Some(aside)) => {
                (aside.compare)(self, mine, theirs, answer.clone());
                None
            }
            _ => Some(pe_seams::DiffAt::Gone),
        };
        if let Some(known) = known {
            let _ = answer.set(known);
        }
        let ns = costs::since(clock);
        self.reruns.diff_compare_ns_max = self.reruns.diff_compare_ns_max.max(ns);
        self.history_diff = Some(HistoryDiff { at: g, answer, counted: false });
        self.count_unknown_diff();
    }

    /// Lets the state pinned at `g` go.
    fn release_diff_pin(&mut self, g: Frame) {
        if self.diff_pin.as_ref().is_some_and(|(p, _)| *p == g) {
            self.diff_pin = None;
        }
    }

    /// (The bundle-only diff) Pin my line's state at `g` for a take's diff (`diff_pin`): the ring's keyframe there, if
    /// it keeps one my line stepped; else unknown until my line steps g (when it trails it).
    fn pin_diff_base(&mut self, g: Frame) {
        let clock = std::time::Instant::now();
        let mine = self.own_state(g);
        // Known too while my line trails g: it saves g as it steps it (`advance`).
        let known = mine.is_some() || self.frame < g;
        self.diff_pin = Some((g, mine));
        self.reruns.diff_pins += 1;
        self.reruns.diff_pins_known += u64::from(known);
        self.reruns.diff_pin_ns_max = self.reruns.diff_pin_ns_max.max(costs::since(clock));
    }

    /// My line's keyframe at `g` and the set it stepped, or `None` where there is none or it is a preview's or a replaced
    /// line's. Only shared here: rows it lacks are written where it is read ([`with_rows`]), since that goes over the
    /// whole world.
    fn own_state(&self, g: Frame) -> Option<Pinned<W::Saved>> {
        let key = self.ring.get(g).filter(|k| !k.set && !self.replaced_at(g))?;
        let rows = key.stale.map(|_| Arc::new(self.physics.registry_snapshot()));
        let own = OwnState { at: g, world: key.world.clone(), physics: Some(key.image.clone()), rows };
        Some((own, self.my_set(&key.vector)))
    }

    /// The entry set a state with vector `v` stepped, as absolute heads in chain order ([`MySet`]).
    fn my_set(&self, v: &Vector) -> MySet {
        if !self.holes(v).is_empty() {
            return MySet::Holed;
        }
        match self.absolute_heads(v) {
            Some(mut heads) => {
                heads.sort_unstable_by_key(|h| h.chain);
                MySet::Heads(heads)
            }
            None => MySet::Unknown,
        }
    }

    /// P4's swap (the note's 3.2; engine-architect's local re-base): the job's copy's state at T, installed as the
    /// live state there, then the live line re-steps T..present on the next advance (at most the swap window).
    /// - The world save restored, and the copy's own physics world put in the live one's place
    ///   ([`crate::rerun::SwapPhysics::Handed`]): nothing here goes over it, however large. The epoch and every image
    ///   saved before still hold, as the two worlds share their registry. The old one goes to [`Self::leaving`]. A
    ///   masked job's transfer is restored in place instead, with a backup.
    /// - C3: my root at T must be the copy's: of a handed state, the root its tree has (and, with
    ///   [`ReplicaConfig::check_handed`], its transfer built anew); of a written one, taken from the live state.
    ///   Otherwise the live line is unchanged, and the caller counts a fault (a new job would repeat it) and hands the
    ///   late cuts back to the live line, which finalizes them as `Diverged`.
    /// - Whatever refuses a handed swap does so before anything of the live line changes.
    /// - The ring's keyframe at T is the installed state's, with the copy's vector; the live history after T goes.
    ///   The keys and `stepped` in [floor, T) stay: that line, without the late entries, still roots the cuts that
    ///   lack them.
    /// - `rerun_floor` = (T, root), with a held snapshot at T: no rollback below T again, and votes at or above T
    ///   re-step from it when their set has its vector there (C1).
    /// - The copy's vector and root at each grid frame it passed (C2), and its change records from the lowest late
    ///   entry up to T (S5, as a replay's: the next view carries them).
    pub(crate) fn install(&mut self, mut swap: crate::rerun::Swap<W::Saved>) -> Installed {
        let mut physics = std::mem::replace(&mut swap.physics, SwapPhysics::Gone);
        let installed = self.install_from(swap, &mut physics);
        self.cells.wakes_swapped |= matches!(installed, Installed::Done);
        if let SwapPhysics::Handed(refused) = physics {
            self.leaving = Some(Box::new(refused));
        }
        installed
    }

    /// Whether a handed state is what the copy rooted at T: its tree's root, and with [`ReplicaConfig::check_handed`]
    /// the physics its transfer builds.
    fn handed_checks(&mut self, h: &Handed, t: Frame, root: Hash) -> bool {
        if h.tree.root() != root || h.tree.frame() != t {
            return false;
        }
        if !self.config.check_handed {
            return true;
        }
        let Some(transfer) = &h.transfer else { return true };
        self.reruns.handed_checked += 1;
        let built = Transfer::from_bytes(transfer)
            .and_then(|tr| PhysicsWorld::from_transfer_hashed(*h.physics.config(), &tr, &h.global.0));
        let now = h.physics.save_transfer().map(|tr| tr.to_bytes());
        built.is_ok()
            && now.is_ok_and(|now| now[..] == transfer[..])
            && h.physics.physics_hash().is_ok_and(|g| Hash(g) == h.global)
    }

    /// Whether the coupling log and the proxy-move log are on.
    fn logs_on(&self) -> (bool, bool) {
        (self.physics.couplings_on(), self.physics.raw().moves.is_some())
    }

    /// This copy's physics world, for the live replica to go on with ([`crate::rerun::Handed`]), with what goes over all
    /// of it made here. This replica keeps an empty one.
    pub(crate) fn hand_over(&mut self, root: Hash) -> Option<Handed> {
        let taken = self.taken.as_ref().filter(|k| k.frame == self.frame && k.root == root).map(|k| k.global);
        let global = taken.map_or_else(|| self.physics.physics_hash().ok().map(Hash), Some)?;
        let transfer = transfer_of(&self.physics).ok()?;
        // On before the save, so that its key holds their state: switched on later they go over the world.
        let (couplings, moves) = self.handed_logs;
        if couplings && !self.physics.couplings_on() {
            self.physics.set_couplings(true);
        }
        if moves && self.physics.raw().moves.is_none() {
            self.physics.set_moves(true);
        }
        let prev = self.last_kept.take();
        let (key, _) = self.physics.save_keyframe(prev.as_deref(), self.config.keyframe_min_resting).ok()?;
        let tree = with_physics(self.world.own_tree(self.world.save()), self.domain, Some(&key));
        let empty = PhysicsWorld::new(PhysicsConfig { workers: 1, ..*self.physics.config() }).ok()?;
        let physics = std::mem::replace(&mut self.physics, empty);
        self.stands_by = None;
        Some(Handed { physics, key: Arc::new(key), transfer, global, passes: std::mem::take(&mut self.passes), tree })
    }

    /// The state [`Self::write_swap`] put in, held at `t`: with the hash the check took ([`Taken`]) and its own transfer.
    fn hold_written(&mut self, t: Frame, root: Hash, transfer: Option<Transfer>, vector: Vector) {
        let Some(transfer) = transfer.filter(|_| self.ring.get(t).is_some()) else { return };
        let taken = self.taken.as_ref().filter(|k| k.frame == t && k.root == root).map(|k| k.global);
        let Ok(global) = taken.map_or_else(|| self.physics.physics_hash().map(Hash), Ok) else {
            self.faults += 1;
            return;
        };
        let transfer = Bytes::from(transfer.to_bytes());
        #[cfg(debug_assertions)]
        {
            assert_eq!(self.physics.physics_hash().map(Hash).ok(), Some(global), "the check's hash is the swap's");
            let now = self.physics.save_transfer().map(|t| t.to_bytes()).ok();
            assert!(now.is_some_and(|now| now[..] == transfer[..]), "the physics serializes to the swap's transfer");
        }
        self.held.insert(root, Held::new(t, self.world.save(), vector, transfer, global, self.epoch));
    }

    /// A masked job's swap: the copy's state at `t` written into the live state, and its root there checked (C3). A
    /// history job's first state with it, made from the transfer the job's thread kept, restored in place. `None`, with
    /// the live state put back, if any of it is refused.
    #[allow(clippy::type_complexity)]
    fn write_swap(
        &mut self,
        t: Frame,
        world: &W::Saved,
        transfer: &Transfer,
        want: Hash,
    ) -> Option<Option<(Frame, Key<W::Saved>)>> {
        let backup =
            (self.world.save(), self.physics.save_image().ok()?, self.frame, self.vector.clone(), self.stale_rows);
        let written = self.write_swap_state(t, world, transfer, want);
        if written.is_none() {
            self.world.restore(&backup.0);
            self.faults += u64::from(self.physics.restore_image(&backup.1).is_err());
            (self.frame, self.vector, self.stale_rows) = (backup.2, backup.3, backup.4);
        }
        written
    }

    #[allow(clippy::type_complexity)]
    fn write_swap_state(
        &mut self,
        t: Frame,
        world: &W::Saved,
        transfer: &Transfer,
        want: Hash,
    ) -> Option<Option<(Frame, Key<W::Saved>)>> {
        let first = match self.history.as_ref() {
            None => None,
            Some(run) => {
                let (saved, bytes, _) = run.cell.base.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
                self.world.restore(&saved);
                self.physics.restore_transfer(&Transfer::from_bytes(&bytes?).ok()?).ok()?;
                // By group in a world of places, as every other state: nothing could be joined to it else.
                let image = match self.saves_by_group() {
                    true => Arc::new(self.physics.save_by_group(None).ok()?.0),
                    false => whole_key(self.physics.save_image().ok()?, &self.physics),
                };
                let vector = Vector::based_on(run.root).with_came(self.cells.arrivals.came_before(run.base));
                Some((run.base, Key { world: saved, vector, image, stale: None, set: false }))
            }
        };
        self.world.restore(world);
        self.physics.restore_transfer(transfer).ok()?;
        (self.frame, self.stale_rows) = (t, None);
        // A failed physics read is refused as a mismatch is: no root of T to install.
        self.take_root().filter(|root| *root == want)?;
        self.rows_fresh = true;
        Some(first)
    }

    fn install_from(&mut self, swap: crate::rerun::Swap<W::Saved>, physics: &mut SwapPhysics) -> Installed {
        // The job's low, read before a recheck it carried ends (a recheck alone's is its frame).
        let job_low = self.job_low();
        let t = swap.frame;
        // At the floor too: the install would replace the floor's cut-exact key with the copy's state (glue item,
        // fault 3); the job parks above it.
        let below = if self.swap_at_floor { t < self.floor_frame() } else { t <= self.floor_frame() };
        if below || t > self.frame {
            return Installed::Stale;
        }
        self.note_history_diff();
        // (The bundle-only diff) Another job's swap replaced my line over g: the pinned state is the replaced line's.
        if let Some((g, mine)) = self.diff_pin.as_mut()
            && *g >= job_low
            && *g < t
        {
            *mine = None;
        }
        // The live line's own root at T, for a recheck alone to compare: read now, before the copy's state goes in.
        let recheck_alone = self.recheck_only && self.recheck.as_ref().is_some_and(|r| r.armed && !r.status.done);
        let live_t = if recheck_alone { self.live_root_or_key(t) } else { None };
        if recheck_alone {
            let (mut compared, mut differs) = (false, false);
            if let Some(old) = live_t {
                compared = true;
                differs |= old != swap.root;
            }
            for (f, _, root) in &swap.passed {
                let old = self.sig_heads.get(f).and_then(|s| s.root).or_else(|| self.sig_signed.get(f).map(|x| x.1));
                if let Some(old) = old {
                    compared = true;
                    differs |= old != *root;
                }
            }
            if compared && !differs {
                self.end_recheck(false, false);
                return Installed::Twin;
            }
        }
        // The stashed tail keys are the line this swap replaces, not the one a follow-up job will (@engine-architect's
        // M1 on piece 5). Defence in depth today: a masked job can't span a swap, which installs the copy's physics
        // under another statics generation (`statics_changed`) and whole states below T (`no_grouped_key_at_k`). If
        // either guard is relaxed this clear carries the weight and needs a red of its own.
        self.dropped_tail.clear();
        // (b), below: a copy whose ids have a gap from the floor up can't say where its line parts from the live one.
        let from = self.rerun_base.max(self.floor_frame());
        if (from.0..t.0).any(|g| !swap.stepped.contains_key(&Frame(g))) {
            self.reruns.swap_stepped_gap += 1;
            return Installed::Refused;
        }
        let (root, written, handed, history_first) = match std::mem::replace(physics, SwapPhysics::Gone) {
            SwapPhysics::Handed(h) => {
                // (M2 A4) A history job's swap starts a new history based at its signed frame g: the image's state there
                // is the first state, a key of the world that is handed over.
                let first = self.history.as_ref().map(|run| {
                    let base = run.cell.base.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
                    let image = run.cell.key.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
                    let vector = Vector::based_on(run.root).with_came(self.cells.arrivals.came_before(run.base));
                    Some((run.base, Key { world: base.0, vector, image, stale: None, set: false }))
                });
                if first.as_ref().is_some_and(Option::is_none) || !self.handed_checks(&h, t, swap.root) {
                    *physics = SwapPhysics::Handed(h);
                    return Installed::Refused;
                }
                let Handed { physics: mut new, key, transfer, global, passes, tree } = *h;
                let found = self.passes.hand_on();
                self.passes.go_on_from(passes);
                new.take_place_of(&mut self.physics);
                let old = std::mem::replace(&mut self.physics, new);
                // It stands by for the next copy; where another does, it is freed where the job ran.
                self.leaving = self.spare.put(old, found).map(|old| Box::new(old) as _);
                self.world.restore(&swap.world);
                (self.frame, self.stale_rows) = (t, None);
                self.last_global = Some(global);
                self.taken = Some(Taken { frame: t, root: swap.root, global });
                self.shadow_note(t);
                (swap.root, None, Some((key, transfer, global, tree)), first.flatten())
            }
            SwapPhysics::Written(transfer) => {
                let Some(first) = self.write_swap(t, &swap.world, &transfer, swap.root) else {
                    return Installed::Refused;
                };
                (swap.root, Some(transfer), None, first)
            }
            SwapPhysics::Gone => return Installed::Refused,
        };
        // (b) (@engine-architect, @fable-reviewer): from the floor up, the first frame where the copy applied other ids
        // than the live line did (a deferred change, R2, or one reported below a standing T, which the live line only
        // rolled back to T for). From there the swap is that roll-back done elsewhere: the copy's ids replace the live
        // ones up to T, and every state the live line kept in (d, T) goes, being the old line's (its keys, live roots,
        // live transfers and signature heads), as an inline roll-back to d would have left it.
        // The key at d is the state before d's entries apply, the same on both lines, so it stays. None differ: a P3
        // swap, as before (b).
        let d = (from.0..t.0).map(Frame).find(|g| swap.stepped.get(g) != self.stepped.get(g));
        if let Some(d) = d {
            for (g, ids) in swap.stepped.range(d..t) {
                self.stepped.insert(*g, ids.clone());
            }
            let inside = |f: &Frame| *f > d && *f < t;
            let pins = self.ring.pinned();
            self.ring.pin(pins.into_iter().filter(|p| !inside(p)));
            self.ring.drop_range(Frame(d.0 + 1), t);
            self.live.retain(|f, _| !inside(f));
            self.sig_heads.retain(|f, _| !inside(f));
            self.copy_line = Some((d, t));
            self.reruns.copy_lines += 1;
        } else {
            // No replaced span from this swap: an earlier one's copy roots don't name this line (@neon-reviewer's L6).
            self.copy_line = None;
        }
        // R2: the swap brought every change it was fed in. One it passed over waits for the follow-up, and the live line
        // (now the copy's) lacks it from its frame: the marker stays on it, at or above the floor (@neon-reviewer's 3).
        let floor = self.floor_frame();
        self.deferred = self.rerun_followup.filter(|g| *g >= floor && *g < t);
        // The swap replaced the live line from T: an open inline rollback ends unfinished (crate::resim).
        self.resims.cut_short();
        // (M2 A4) From here the swap holds. A history job's base is the new history's, as an import at g puts it: its
        // heads are the base every absolute head builds on (the signature records below included), and nothing of the
        // replaced line's records or modules is left (@engine-architect's design ruling, base at g).
        let history = self.history.take();
        self.diff_pin = None;
        if let Some(h) = &history {
            self.part_swapped_in(h.root);
            let joined = self.joined_swapped_in(h.root);
            self.imported = Some((h.at, h.root));
            self.import_at = Some(h.base);
            // Of a return this machine knows what the others noted. What somebody did elsewhere before that nobody sent here, and it may come only now, as they get near each other. The world isn't wrong
            // for that: the place it is about is old here from now on, and is asked for ([`Self::leave_out_places`]).
            self.began = if joined.is_some() { Began::Whole } else { Began::Otherwise };
            self.began_back = self.telling.me.filter(|_| joined.is_some());
            self.began_with = joined.unwrap_or_default();
            self.let_be.clear();
            (self.stale_open, self.stale_seen) = Default::default();
            self.asked = Default::default();
            self.import_heads = h.heads.iter().map(|x| (x.chain, x.seq)).collect();
            self.import_chain_heads = h.heads.clone();
            self.reset_lacked_read();
            self.import_root = Some(h.root);
            self.spill_checked_to = Frame(0);
            self.sig_heads.clear();
            if h.base.0.is_multiple_of(self.sig_interval()) {
                self.sig_heads.insert(h.base, SigState::new(h.heads.clone(), Some(h.root)));
            }
            self.missing_from.clear();
            self.module_gone.clear();
            self.went_without.clear();
            self.late_module_from = None;
            // (S1, the no-keeper serve guard) As an import at its base does: the job fed every entry stamped from the
            // base on, so the new history lacks only what is stamped below it past the image's heads.
            let (base, heads) = (h.base, &self.import_heads);
            self.lacked.retain(|(ch, seq, stamp)| *stamp < base && heads.get(ch).is_none_or(|x| *seq > *x));
            // `lacked_members` is read again after the swap, with the source ([`Self::read_lacked_members`]).
        }
        // The swap ends a late pose's preview, and what the previewed stretch left below T goes with it: its live
        // roots and transfers, which `reuse_live_root` would otherwise hand a cut there once unmarked, and its flagged
        // keys (@fable-reviewer's G3). A cut there re-steps from a key below the mark. Cleared only once the swap
        // holds: a refusal puts the old state back, mark and all.
        self.body_targets.clear();
        self.previewed_low = None;
        if let Some(s) = self.set_from.take() {
            self.live.retain(|f, _| *f < s);
            self.ring.drop_if(s, t, |k| k.set);
        }
        self.end_previewed_ids();
        // (M2 F6) A recheck's job: its outcome is whether the copy's roots differ from those the live line recorded.
        let rechecking = self.recheck.as_ref().is_some_and(|r| r.armed && !r.status.done);
        // A recheck alone compares every root the copy passed and the live root at T. One whose job also carries a late
        // entry compares only the signature frames below the lowest such entry: at and above it the roots move for the
        // entry (@engine-architect's M1 on the rekey).
        let alone = self.recheck_only;
        let late = self.recheck.as_ref().and_then(|r| r.late).filter(|_| !alone);
        let compares = |f: Frame| alone || late.is_some_and(|l| f < l);
        let mut changed = rechecking && alone && live_t.is_some_and(|old| old != root);
        // (M2 F1) The copy's state at each signature frame it passed: its heads, and its root there (rules 2 and 3).
        for (f, v, root) in &swap.passed {
            // The root the live line recorded there, or the one this member signed (a live step records no root; the
            // signing took it).
            let old = self.sig_heads.get(f).and_then(|s| s.root).or_else(|| self.sig_signed.get(f).map(|x| x.1));
            if rechecking && compares(*f) && old.is_some_and(|old| old != *root) {
                changed = true;
            }
            if f.0.is_multiple_of(self.sig_interval()) {
                match self.absolute_heads(v) {
                    Some(heads) => {
                        let holes = self.sig_holes(*f, v);
                        let vector = Some(v.clone());
                        let part = swap.parts.get(f).cloned();
                        let state = SigState { holes, vector, part, ..SigState::new(heads, Some(*root)) };
                        self.sig_heads.insert(*f, state);
                    }
                    // (@fable-reviewer's Low 1 on F1b's fixes) The old record there goes too: the floor's fill would
                    // pair its heads with this pass's root.
                    None => {
                        self.sig_heads.remove(f);
                        self.sig_counts.unrecorded += 1;
                    }
                }
            }
        }
        // (@neon-reviewer's L4 on F1b) As the live step's records are.
        self.trim_sig_heads();
        // The replaced line may be wrong from any frame above the recheck's. Not only where `changed` says it was: with a
        // late entry on board, the frames from that entry up weren't compared. A recheck that compared them all and found
        // no difference ended above, as a twin.
        let rechecked = self.recheck.as_ref().map(|r| r.at).filter(|_| rechecking);
        if rechecking {
            self.end_recheck(changed, false);
            if let Some(at) = self.recheck.as_ref().map(|r| r.at).filter(|_| changed) {
                self.play.corrected(at);
            }
        }
        self.vector = swap.vector.clone();
        self.unsure_of_ends(self.rerun_base);
        let guessed_since = self.telling.take_over(self.rerun_base, swap.telling);
        self.late_module_swapped();
        // C1 (@engine-architect): the live entry log is exactly the history it replaced. Below T that's now the
        // copy's re-step from the job's base, so the copy's log goes in there; a copy that kept none leaves the log
        // covering only from T, and a job based below it runs whole.
        if let Some(log) = self.entry_log.as_mut() {
            match swap.entry_log.as_ref() {
                Some(copy) => log.splice(self.rerun_base, t, copy),
                None => self.entry_log_from = self.entry_log_from.max(t),
            }
        }
        // The physics log likewise, the steps below T.
        if let Some(log) = self.phys_log.as_mut() {
            match swap.phys_log.as_ref() {
                Some(copy) => log.splice(self.rerun_base, t, copy),
                None => {
                    self.phys_log_from = self.phys_log_from.max(t);
                    self.phys_log_unspliced += 1;
                }
            }
        }
        // What is written down of each frame likewise ([`notes`]).
        if let Some(notes) = self.diary.as_deref_mut() {
            match swap.notes.as_ref() {
                Some(copy) => notes.replace(self.rerun_base, t, copy),
                None => {
                    notes.lack_below(t);
                    // It began before they were wanted: once more, with them.
                    if let Some(from) = self.states_since().filter(|a| *a < t) {
                        self.write_down_from(from);
                        self.go_back_to(from, "a copy that took over had nothing written down");
                    }
                }
            }
        }
        // The root log likewise, T's own root included (the copy took it; the live one there was the old line's).
        if let Some(log) = self.root_log.as_mut() {
            match swap.root_log.as_ref() {
                // From above the base (@neon-reviewer): the copy took no root at K, where the live one still holds.
                Some(copy) => log.splice(Frame(self.rerun_base.0 + 1), Frame(t.0 + 1), copy),
                None => self.entry_log_from = self.entry_log_from.max(Frame(t.0 + 1)),
            }
        }
        // An earlier swap's T above this one (a back-to-back swap parked lower) is unpinned first: the trim below drops
        // its key, which is the old line's (@neon-reviewer's 1a on (ii)). `pin_floor` pins this T below.
        let pins = self.ring.pinned();
        self.ring.pin(pins.into_iter().filter(|p| *p <= t));
        // The kept line's span ends at this T: above it the copy's state replaces it (@neon-reviewer's Low on (ii)).
        self.kept_line = self.kept_line.map(|(from, end)| (from, end.min(t))).filter(|(from, end)| from < end);
        self.ring.truncate_after(t);
        // The check during play's repair, or a recheck's.
        let repaired = self.play.repaired(self.rerun_followup);
        if let Some(from) = [repaired, rechecked].into_iter().flatten().min() {
            self.drop_wrong_line(from, t);
        }
        if history.is_some() {
            // (M2 A4) Below T only the job's line is kept: the old line's keys go, T's own too (`keyframe` makes it
            // again, whole: no base of the old line's under it).
            self.ring.pin([]);
            self.ring.drop_range(Frame(0), Frame(t.0 + 1));
        }
        match handed {
            Some((image, transfer, global, tree)) => {
                let by_group = Some(image.clone());
                RowsFrom::note(&mut self.world, (t, &image), true);
                let key = Key { world: self.world.save(), vector: self.vector.clone(), image, stale: None, set: false };
                self.ring.insert(t, key);
                self.forget_after(t);
                self.live.insert(t, root);
                let (world, vector) = (self.world.save(), swap.vector.clone());
                let (epoch, tree) = (self.epoch, tree.into());
                if let Some(transfer) = transfer {
                    let held = Held { frame: t, world, vector, transfer, global, epoch, tree, by_group };
                    self.held.insert(root, held);
                }
            }
            None => {
                self.keyframe(t);
                self.forget_after(t);
                self.live.insert(t, root);
                self.hold_written(t, root, written, swap.vector.clone());
            }
        }
        if let Some(h) = &history {
            // (M2 A4) The rest of the old line below T goes: its derived states, earlier copies' states, the fold and its
            // marks, its live roots and held states (but what a serve still names), and the tail the source was told.
            // The first state is the image's at g, so the tail rests there and a later change in [g, T) re-runs from it
            // or from this copy's states (@engine-architect's condition 2: the base search takes it below the floor).
            self.derived.clear();
            self.derived_bytes = 0;
            self.rerun_states.clear();
            self.first = history_first;
            // Another history's map is as of its own frames.
            self.cells.laid = None;
            self.fold = None;
            self.fold_marks.clear();
            // And the set cursor and its marks, as an import's reset does: they count from the old line's base, so
            // `set_at` would name it while every state from here on counts from the image's root, and no kept state
            // would pass the hold's set check again (@world-chunks' keeper row: 25 of 25 asks refused). The cursor
            // re-seeds from the tail's state (the first state, at g) at the next advance.
            (self.set_cursor, self.set_marks, self.set_stuck) = (None, BTreeMap::new(), false);
            self.reported_tail = None;
            self.time_floor = self.time_floor.max(h.base);
            self.play.imported();
            let served = &self.served;
            self.held.retain(|r, s| s.frame >= t || served.contains(r));
            self.live.retain(|f, _| *f >= t);
            self.reruns.history_swaps += 1;
            self.own_base_refused = false;
        }
        // (Regions, step 3c) And those of the frames it stated: the floor has passed them, so nothing else keeps them for others again.
        self.keep_for_others(t, swap.stated);
        self.answer_since(guessed_since);
        // P6: the copy's saved states below T become bases for a follow-up (its vectors decide where they serve). A
        // state an earlier copy saved at the same frame gives way (newest wins, as for `rerun_passed`).
        let tail = self.tail();
        let registry = Arc::new(swap.registry);
        let handed: Vec<Frame> = swap.states.iter().map(|s| s.0).filter(|f| *f >= tail).collect();
        self.rerun_states.extend(
            (swap.states.into_iter().filter(|(f, ..)| *f >= tail))
                .map(|(f, world, image, vector)| (f, RerunState { world, image, vector, registry: registry.clone() })),
        );
        // Thinned out with age as the copy's own are, the earlier copies' with them. B1: the newest state at or below the
        // queued follow-up's change stays, whatever its age: the follow-up's base. So does the one at or below the
        // horizon, which a change as old as any still to come starts from.
        let below = |f: Option<Frame>| f.and_then(|f| self.rerun_states.range(..=f).next_back().map(|(g, _)| *g));
        let pins = [below(self.rerun_followup), below(self.horizon)];
        let every = u64::from(self.rate.hz()).max(1);
        crate::rerun::thin_states(&mut self.rerun_states, t, every, RERUN_STATES, pins, |s| &s.image);
        // (Regions, step 4) What stays for whoever fell silent. What was kept at the same frame is the old line's.
        // One past a change that waits for the follow-up lacks it, and the follow-up makes it anew (@engine-architect).
        let whole = |f: Frame| f >= tail && self.rerun_followup.is_none_or(|late| f <= late);
        let close: Vec<_> = swap.close.into_iter().filter(|(f, ..)| whole(*f)).collect();
        for (f, world, image, vector) in close {
            self.derived.insert(f, Key { world, vector, image, stale: None, set: false });
        }
        self.derived_bytes = capped_bytes(self.derived.values().map(|k| &*k.image));
        self.trim_derived();
        // The fold marks a state's frame only as it passes it: wind it back below the handed-over states, so the
        // follow-up's base search can take them (else it starts below the earlier job's late entries, and the spans
        // compound). The marks below stay: the set there is unchanged.
        if let Some(&low) = handed.iter().min()
            && self.fold.as_ref().is_some_and(|(at, _)| *at > low)
        {
            self.fold = self.fold_marks.range(..=low).next_back().map(|(k, v)| (*k, v.clone()));
        }
        // P6 step 5, back-to-back swaps: T replaces an earlier swap's T1 (whose held state `release` then drops), and
        // the covered cuts' vectors at T1 go with it: `rerun_root` folds each cut's set again, to T.
        self.swap_exact = (self.rerun_floor.is_none() || self.swap_exact) && job_low >= self.floor_frame();
        self.rerun_floor = Some((t, root));
        // Below the base of a history nothing of the old line is left, and the state there is the new one's.
        self.note_replaced(history.as_ref().map_or(job_low, |h| h.base), t);
        // (ii): T's key is pinned from the install on, replacing an earlier T's pin.
        self.pin_floor(self.floor_frame());
        self.cut_vectors.clear();
        self.cut_vectors_t.clear();
        // The stranded run's first-seen frames stay (@fable-reviewer): a cut no line can root stays stranded across
        // back-to-back swaps, so it still ages; one that roots from the new T ends the run (`rerun_root`).
        self.rerun_passed.retain(|f, _| *f < t);
        // (M2 F6 E) The live roots and transfers between the late entry and T were the replaced line's: they go, and
        // the copy's roots at the grid frames it passed there take their place (`grid_root`, the floor's signature
        // roots). Those at or below the entry's frame hold either way.
        let low = job_low;
        self.live.retain(|f, _| *f <= low || *f >= t);
        self.live.extend(swap.passed.iter().filter(|(f, ..)| *f > low && *f < t).map(|(f, _, h)| (*f, *h)));
        self.rerun_passed.extend(swap.passed.into_iter().filter(|(f, ..)| *f < t).map(|(f, v, h)| (f, (v, h))));
        while self.rerun_passed.len() > crate::rerun::PASSED_KEPT {
            self.rerun_passed.pop_first();
        }
        let low = job_low;
        self.cv_lacks_late = Some(self.cv_lacks_late.map_or((t, low), |(t0, l0)| (t0.max(t), l0.min(low))));
        // (A): the copy's records and activation records below T, kept for a kept re-base's span to get back. An
        // earlier swap's below this one's late entry stay, this one's replace the rest, and a kept span ends at that
        // entry: from it up the span is this swap's now, its records just noted (the newest there), and its signature
        // records above it this swap's (@neon-reviewer). A span from at or above the entry goes whole. Only from the
        // copy's base, though: a change below it that arrived while the job ran (its follow-up's) lowered `rerun_low`,
        // but the copy has no records there, so nothing below its base is replaced, retracted or counted as noted
        // (@neon-reviewer's Medium on the records-gap guard).
        //
        // (M2 A4) A history job's copy re-stepped from its signed frame g, far below where this member's line began
        // (its import): its views never carried a record there, and the copy's records there are the whole history's
        // (row 5's 180 s case: 103,469 records from frame 4, an 82 ms swap tick). Only those from where the line began
        // up correct anything, so only they are kept and noted: the swap's cost follows what it changes, not the
        // history it re-stepped (@engine-architect, 2026-12-09). The bound is the replica's, not the job's, so it holds
        // for every swap (@engine-architect, 2026-12-10): an ordinary job's base can be below the import too once a
        // history fetch put the line's base there (@vdw-physics's trace: a job from the fetch's g noted 99,473
        // records). For a founder (`notes_from` 0) it binds nothing.
        //
        // (Outcomes floor; @coordinator-opus's ruling on @engine-architect's design, 2026-12-16) Nor below the outcome
        // floor: the outcomes told there are no longer held, so the records there can't be compared with them. The
        // span is told coarsely instead (`unlisted`, the view's `unlisted_corrections`), changed or not, and its
        // records counted (`swap_below_outcomes_floor`). The activation records keep the reach: they are few, and
        // `acts_played` keeps their keys.
        let reach = low.max(self.rerun_base).max(self.notes_from);
        let noted = reach.max(self.outcomes_floor);
        // The swap's records are in frame order (`make_swap`).
        let below = swap.records.partition_point(|(r, _)| r.frame < self.notes_from) as u64;
        self.reruns.swap_handed_below += below;
        if history.is_some() {
            self.reruns.history_handed_below += below;
        }
        if reach < noted {
            let under = swap.records.partition_point(|(r, _)| r.frame < noted)
                - swap.records.partition_point(|(r, _)| r.frame < reach);
            self.reruns.swap_below_outcomes_floor += under as u64;
            // Repaired at T, where the swap's state replaced the live line's: at or above every record it changed.
            let repaired_at = CutRef { line: pe_seams::LineId::origin(), height: u64::MAX, frame: t };
            let (from, to) = self.unlisted.as_ref().map_or((reach, noted), |u| (u.from.min(reach), u.to.max(noted)));
            self.unlisted = Some(pe_seams::UnlistedCorrections { from, to, repaired_at });
        }
        // Nothing below the bound was ever this member's to tell: no outcome stays there, the old line's included.
        self.outcomes.drop_below(self.notes_from);
        // This swap re-stepped from `reach`: the kept records there are the replaced line's. It keeps none of its own
        // in `[reach, noted)`, below the outcome floor (@design-reviewer's L1).
        self.swap_kept.records.retain(|(r, _)| r.frame < reach);
        let _ = self.swap_kept.acts.split_off(&reach);
        self.swap_kept.acts.extend(swap.acts.range(reach..t.max(reach)).map(|(f, a)| (*f, a.clone())));
        self.swap_kept.from = Some(self.swap_kept.from.map_or(noted, |f| f.min(noted)));
        self.swap_kept.noted_from = Some(self.swap_kept.noted_from.map_or(noted, |f| f.min(noted)));
        self.swap_kept.span = self.swap_kept.span.map(|(g, end)| (g, end.min(noted))).filter(|(g, end)| g < end);
        if self.swap_kept.span.is_some() {
            self.swap_kept.sigs.retain(|f, _| *f <= noted);
        } else {
            self.swap_kept.sigs.clear();
        }
        // P4b: the copy's activation records there, as a replay's: each frame's supersede what views carried for it,
        // and its keys the copy didn't produce are retracted (S5 v1.8; pe-api's told activations take the newest).
        let mut acts = swap.acts;
        for f in (reach.0..t.0).map(Frame) {
            self.note_acts(f, acts.remove(&f).unwrap_or_default());
        }
        // The kept records take the swap's by move (@engine-architect): only a changed one, also noted, is copied.
        let mut records = swap.records;
        records.truncate(records.partition_point(|(r, _)| r.frame < t));
        let lo = records.partition_point(|(r, _)| r.frame < noted);
        let end = t.max(noted);
        // (M2 A4, @engine-architect's (b)) A swap re-steps the whole span from its late entry (a history swap's from
        // the import) up, and most of its records say what the views were already told: the same entry at the same
        // frame with the same outcome. Re-sending one changes nothing for the views or WorldApi (@api-eng: a no-op for
        // pe-api's `ChangeLog` and the display), and would mark a verdict corrected that wasn't, so only the changed
        // ones are noted: the swap costs what it changes. And (option (a), 2026-12-10, every swap) only the frames
        // whose digest differs from the told one's are read at all: one record at a frame that kept its digest can't
        // differ, as each entry has one record and one told outcome.
        //
        // (Spread notes, @engine-architect's ruling 2026-12-10) At 180 s about 95% of a history swap's records really
        // change (the slow member's old entries change later writes' `overwrote`), so the install doesn't note them: it
        // queues the changed frames' records as one batch, which `drain_notes` notes from this advance on under a
        // budget. The span is re-derived from here under the batch's sequence: a record an earlier batch still queues
        // there is superseded (amendment A), and `outcomes` keeps what was told, so this compare is against that.
        let seq = self.outcomes.rederive(noted, end);
        let walk: std::collections::VecDeque<(usize, usize)> = {
            let mut views = self.outcomes.digests(noted, end).peekable();
            let changed: Vec<Frame> = (swap.digests.range(noted..end))
                .filter(|(f, d)| {
                    while views.next_if(|(g, _)| g < *f).is_some() {}
                    views.peek() != Some(&(**f, **d))
                })
                .map(|(f, _)| *f)
                .collect();
            let range = |f: Frame| {
                (records.partition_point(|(r, _)| r.frame < f), records.partition_point(|(r, _)| r.frame <= f))
            };
            let walk: std::collections::VecDeque<(usize, usize)> = changed.into_iter().map(range).collect();
            // Every record at a frame whose digest held is one the views were told (a digest collision would be the
            // only way not), checked in debug builds.
            #[cfg(debug_assertions)]
            {
                let mut read = walk.iter().peekable();
                for (k, (record, _)) in records.iter().enumerate().skip(lo) {
                    while read.next_if(|(_, j)| *j <= k).is_some() {}
                    if read.peek().is_none_or(|(i, _)| k < *i) {
                        let told = self.outcomes.get(&record.entry);
                        assert_eq!(told, Some(&(record.frame, record.outcome.clone())), "a held digest hid a change");
                    }
                }
            }
            walk
        };
        let queued: u64 = walk.iter().map(|(i, j)| (j - i) as u64).sum();
        let unchanged = (records.len() - lo) as u64 - queued;
        self.reruns.swap_queued += queued;
        self.reruns.swap_unchanged += unchanged;
        if history.is_some() {
            self.reruns.history_unchanged += unchanged;
        }
        // The kept records take the swap's by move once its batch drained (at once with nothing to note), those below
        // where it noted aside.
        records.drain(..lo);
        if walk.is_empty() {
            self.swap_kept.records.append(&mut records);
        } else {
            let walk = walk.into_iter().map(|(i, j)| (i - lo, j - lo)).collect();
            self.notes.push_back(NoteBatch { seq, history: history.is_some(), records, walk, kept: true });
        }
        let left = self.notes_queued();
        self.reruns.note_peak = self.reruns.note_peak.max(left);
        self.counters.corrections += 1;
        self.swapped = Some((low, t));
        self.rerun_low = Frame(u64::MAX);
        Installed::Done
    }

    /// (A): the floor moved. The swap's records below it serve no restore unless a kept span still starts lower (a
    /// kept re-base's span starts at or above the floor of its time), so they go: a long stall with chained swaps would
    /// otherwise hold every copy's records from the first late entry to the newest T (@fable-reviewer).
    fn trim_swap_kept(&mut self) {
        let floor = self.floor_frame();
        let keep = self.swap_kept.span.map_or(floor, |(g, _)| g.min(floor));
        self.swap_kept.records.retain(|(r, _)| r.frame >= keep);
        self.swap_kept.acts = self.swap_kept.acts.split_off(&keep);
        self.swap_kept.from = self.swap_kept.from.map(|f| f.max(keep));
    }

    /// An import or a rung-1 replay replaces the history a job was re-running (fable's point 5).
    fn cancel_rerun(&mut self) {
        self.abandon_recheck();
        // A history job that ends here didn't fail.
        let refused = self.own_base_refused;
        self.end_history();
        self.own_base_refused = refused;
        self.drop_rerun();
        self.swap_wait = None;
        self.followup_start = false;
        self.rerun_pending = None;
        self.rerun_followup = None;
        self.rerun_states.clear();
        self.rerun_late = false;
        self.rerun_lost = None;
        self.rerun_roots.clear();
        self.cut_vectors.clear();
        self.rerun_wanted.clear();
        self.rerun_floor = None;
        self.replaced.clear();
        self.kept_line = None;
        self.reset_swap_kept();
        self.rerun_passed.clear();
        self.cut_vectors_t.clear();
        self.stranded_cuts.clear();
        self.stranded_alone.clear();
        self.rerun_held_floor = None;
        self.cv_lacks_late = None;
        // T unpinned with the re-run; nothing else changes (a replay's rewind has already unpinned the floor).
        let floor = self.floor_frame();
        let pins = self.ring.pinned();
        if pins.iter().any(|p| *p > floor) {
            self.ring.pin(pins.into_iter().filter(|p| *p <= floor));
        }
        self.rerun_low = Frame(u64::MAX);
        self.full_hold = false;
        self.followup_members = false;
        self.deferred = None;
        self.copy_line = None;
        self.swap_exact = false;
    }

    /// History below the floor that is stale from `f` up (P2): a change reported at `f`, or my own prediction ending
    /// with its first frame above `f`. The derived states above `f` and the ring's tail keyframes in `(f, floor)` go
    /// (their vectors would fail the base rule anyway); the kept final cuts keep their states (P1's hint says what
    /// they lack). Nothing while the horizon is `None`, so the trim before P2 is untouched. Never the tail's state:
    /// the source keeps entries from it, and its vector fails the base rule if it lacks one (@engine-architect's L3
    /// and M3). The ring's keyframe at the tail's frame is the live history's, so it goes like the rest (it can hold
    /// my own preview; @fable-reviewer). `reported`: a change the source reported, which below the tail breaks the
    /// horizon's promise and is counted (`horizon_violations`); the end of a prediction and a rung-1 rewind are not.
    fn drop_history_above(&mut self, f: Frame, reported: bool) {
        if self.horizon.is_none() {
            return;
        }
        let tail = self.tail();
        if reported && f < tail {
            self.horizon_violations += 1;
        }
        let from = Frame(f.max(tail).0 + 1);
        let gone: Vec<Frame> = self.derived.range(from..).map(|(k, _)| *k).collect();
        for k in gone {
            self.drop_derived(k);
        }
        if reported && self.config.masked_jobs && self.config.masked_tail_keys {
            // Stale for the live line, but the replaced history's states: a masked job's rewind points (piece 5).
            // The same rule as the keys handed over [K, P0]: a preview's key is no cut's state, and a key with stale
            // rows would bring lagging `BodyState` rows into the copy with a joiner's records (@engine-architect's M2).
            let (from, to) = (Frame(f.0 + 1), self.floor_frame());
            let tail: Vec<Frame> = self.ring.frames().filter(|&g| g >= from && g < to).collect();
            for g in tail {
                if let Some(key) = self.ring.get(g).filter(|key| key.handed()) {
                    self.dropped_tail.insert(g, (key.world.clone(), key.image.clone()));
                }
            }
        }
        self.ring.drop_range(Frame(f.0 + 1), self.floor_frame());
    }

    /// A swap at `t` replaces a line that may be wrong from any frame above `from`, whatever made it so. No entry changed,
    /// so the states kept of that line still name the right entries, and the base rule would take them: a later change
    /// would bring the wrong world back, and a member asking for a world could be given one. All of them go, one being
    /// served too (its asker is told it isn't held, and asks another member) and what a hold under way makes of one
    /// ([`HoldAt::Stale`]). The copy's own states, T's among them, go in after this.
    fn drop_wrong_line(&mut self, from: Frame, t: Frame) {
        self.play.replaced(from);
        self.rerun_states.retain(|f, _| *f <= from);
        self.derived.retain(|f, _| *f <= from);
        self.derived_bytes = capped_bytes(self.derived.values().map(|k| &*k.image));
        let pins = self.ring.pinned();
        self.ring.pin(pins.into_iter().filter(|p| *p <= from || *p >= t));
        self.ring.drop_range(Frame(from.0 + 1), t);
        self.live.retain(|f, _| *f <= from || *f >= t);
        self.held.retain(|_, s| s.frame <= from);
        if self.hold_job.is_some() || self.hold_answer.is_some() {
            self.cancel_hold();
            self.hold_answer = Some((HoldAt::Stale, self.epoch));
        }
    }

    /// The frames of the derived states, oldest first (P2).
    pub fn derived_states(&self) -> Vec<Frame> {
        self.derived.keys().copied().collect()
    }

    /// The frames of the ring's keyframes, oldest first: from the floor up, and while the horizon is `Some`, the tail
    /// below it too (P2).
    pub fn ring_frames(&self) -> Vec<Frame> {
        self.ring.frames().collect()
    }

    /// The largest history horizon the source gave, how many times it gave a lower one, and how many changes came
    /// below the tail (P2).
    pub fn horizon_seen(&self) -> (Option<Frame>, u64, u64) {
        (self.horizon, self.horizon_regressions, self.horizon_violations)
    }

    /// How many derived states lack an earlier grid frame's rows (E3's `stale`): none is ever made (P2's review). One
    /// stale at its own grid frame is a base (M2 F6 E): its job writes those rows from its own physics at its start.
    pub fn derived_without_rows(&self) -> usize {
        self.derived.iter().filter(|(f, k)| k.stale.is_some_and(|c| c != **f)).count()
    }

    /// The frames of the ring's keyframes whose world model lacks a grid frame's rows (E3's `stale`).
    pub fn ring_without_rows(&self) -> Vec<Frame> {
        self.ring.frames().filter(|f| self.ring.get(*f).is_some_and(|k| k.stale.is_some())).collect()
    }

    /// What the live state stepped: the entries stamped below its frame ([`Vector`]).
    pub fn vector(&self) -> &Vector {
        &self.vector
    }

    /// The vector of the ring's keyframe at `k`, if it keeps one (tests: the floor's key is its cut's, fault 3).
    pub fn key_vector(&self, k: Frame) -> Option<&Vector> {
        self.ring.get(k).map(|key| &key.vector)
    }

    /// Whether the state at `k` that stepped `v` has all that a step up to there would put in now: `set`'s entries, and whatever
    /// else counts from before it. Every question whether a kept state still holds goes through here, since `==` says nothing
    /// of the second.
    fn has_all(&self, k: Frame, v: &Vector, set: &Vector) -> bool {
        v == set && v.came() == self.cells.arrivals.came_before(k)
    }

    /// The base rule (v0.1.3 design note 2.1): whether a state this replica keeps at `k` is a valid base for
    /// computing the world from an entry set whose entries a step would apply below `k` have the vector `set`. Either
    /// the ring's keyframe at `k`, unless the live history ran my own predicted code commit at or below `k` (C4: that
    /// keyframe is the preview's, which no other member's world holds, until section 6 removes the preview); or a
    /// derived, re-run or first state kept at `k`. The vector comparison is the whole rule: a keyframe above a change
    /// stays in the ring until the rollback takes it, which coalescing may defer, and a kept state above it is still a
    /// base for a set without the late entry. So `set` must be the vector of what a step would apply below `k`, not of what the
    /// source holds there (@engine-architect).
    pub fn valid_base(&self, k: Frame, set: &Vector) -> bool {
        let fits = |v: &Vector| self.has_all(k, v, set);
        let live = |key: Option<&Key<W::Saved>>| {
            !self.preview_at_or_below(k) && key.is_some_and(|s| !s.set && fits(&s.vector))
        };
        live(self.ring.get(k))
            || live(self.derived.get(&k))
            || self.rerun_states.get(&k).is_some_and(|s| fits(&s.vector))
            || self.first.as_ref().is_some_and(|(f, s)| *f == k && fits(&s.vector))
    }

    /// Row B: a change reported at `f`, below my last import's frame j. The imported state holds exactly its cut's
    /// entries; an entry stamped in [f, j) past its cut's head on its chain came after the import, and the state lacks
    /// it. Each such entry's chain, seq and stamp are noted (`lacked`), not a fault: a cut that includes one is refreshed by an
    /// import at it (the design note's 4). False (the fault it was) without a horizon or an import, or if a frame on
    /// the way isn't kept.
    fn note_lacked(&mut self, f: Frame, source: &dyn EntrySource) -> bool {
        let Some(j) = self.import_at.filter(|j| f < *j) else {
            return false;
        };
        if self.horizon.is_none() {
            // Below my import with no horizon to read by: a refresh missed (S2 v1.28; @fable-reviewer's Low 2).
            self.reruns.refresh_misses += 1;
            return false;
        }
        // (S2 v1.33) By chain from where the last read stopped, where the source can tell: what's new since, not every
        // frame in [f, j) again. Each change below the import used to re-read those frames, most from the log on disk:
        // a joiner's history fetch reports one at its linking frontier every tick (the 3-min row, ~27 million frames).
        if self.read_lacked_by_chain(j, source) {
            self.leave_out_places(source);
            return true;
        }
        let mut found = Vec::new();
        for g in (f.0..j.0).map(Frame) {
            // A frame the source doesn't keep whole (a joiner's below its join cut): the entries it still holds there
            // (S2 v1.28). The ones my import lacks reached this machine after the import, so it holds them (the
            // joiner refresh item: with pe-agree's joiner, which keeps nothing below its join cut, this read was None
            // and the late entry a protocol fault).
            let held;
            let es = match entries_kept(source, g, &self.spill_reads) {
                Some(es) => es,
                None => {
                    let Some(h) = source.entries_held(g) else {
                        // A late entry below my import the source can't show me: a refresh missed (S2 v1.28). What the
                        // scan found below this frame is noted all the same (@fable-reviewer's Low 1).
                        self.reruns.refresh_misses += 1;
                        self.lacked.extend(found);
                        return false;
                    };
                    held = h;
                    Cow::Borrowed(&held[..])
                }
            };
            for e in es.iter() {
                if self.import_heads.get(&e.entry.chain).is_none_or(|h| e.entry.seq > *h) {
                    found.push((e.entry.chain, e.entry.seq, g));
                }
            }
        }
        self.lacked.extend(found);
        self.leave_out_places(source);
        true
    }

    /// (@provenance-eng, @engine-architect) An action from before this world's start that names where it acts isn't missing from a world that began with no place
    /// in it. Whoever gave the start may never have heard of it, as they weren't there, and each place comes as of a frame no earlier than the start, from
    /// somebody who was: what the action did is in it. One that names no place (who is a member, settings, rights) was sent to everybody and is still missing.
    ///
    /// Nor is it missing from a world that began with the whole domain. But there its places are here already, without it: from now on they are old, and are asked for again.
    ///
    /// Which place that is goes by where its author was in the state this world began with, not by where they are now: by the time it comes they may have gone far. If that can't be told, it is missing
    /// all the same: a place taken for right without it would be wrong for good, and nobody would know (@engine-architect).
    ///
    /// Its place in its chain is no gap from then on ([`let_be`]).
    fn leave_out_places(&mut self, source: &dyn EntrySource) {
        if self.began == Began::Otherwise {
            return;
        }
        let spilled = &self.spill_reads;
        let mut named: BTreeSet<pe_seams::CellKey> = BTreeSet::new();
        let stood = (self.began == Began::Whole).then_some((&self.began_with, self.began_back.as_ref()));
        let let_be = &mut self.let_be;
        self.lacked.retain(|(chain, seq, at)| {
            let mut names = |es: &[SignedEntry]| {
                let is =
                    |e: &&SignedEntry| e.entry.chain == *chain && e.entry.seq == *seq && !e.entry.places.is_empty();
                let Some(e) = es.iter().find(is) else { return false };
                let Some(stood) = stood else { return true };
                let cells = walking::acted_in(&e.entry, stood.0, stood.1);
                let is_known = cells.is_some();
                named.extend(cells.into_iter().flatten());
                is_known
            };
            // From before the source's own start it has only what came after that.
            let kept = entries_kept(source, *at, spilled);
            let is_out = match kept {
                Some(es) => names(&es),
                None => source.entries_held(*at).is_some_and(|es| names(&es)),
            };
            if is_out {
                let_be.insert(*chain, *seq);
            }
            !is_out
        });
        if let (Began::Whole, Some(at)) = (self.began, self.import_at) {
            self.are_old(named, at);
        }
    }

    /// (S2 v1.33) The by-chain reads start again at the last import's heads, with nothing found past them yet.
    fn reset_lacked_read(&mut self) {
        self.lacked_read = (self.import_chain_heads.iter())
            .map(|h| {
                let read = pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() };
                ((h.author, h.chain), read)
            })
            .collect();
        self.lacked_ids = (self.import_chain_heads.iter()).map(|h| ((h.author, h.chain), Some(h.entry))).collect();
    }

    /// (S2 v1.33) `note_lacked`'s read by chain: every entry stamped below `j` past each chain's read so far, and in its
    /// holes, goes to `lacked`; each chain's `after` moves up to the highest seq found, and the seqs it passed over
    /// that weren't found become holes, read again next time. (Part 2, S2 v1.34) The read keeps the predicted path's id
    /// at each cursor (`lacked_ids`). When the source's path holds another entry there, or no longer reaches it, the
    /// path moved somewhere below (a chain is hash-linked), whatever moved it: the chain's cursor restarts at the
    /// import's head (its `after` may go down: `lacked` only gains), counted. After each read the cursor takes the
    /// path's id at its new `after`, unknown where the path has none, and an unknown cursor never restarts
    /// (@fable-reviewer's two rules: one restart for a shorter branch, and none repeated for a head off my path). False
    /// where the source can't tell: the caller reads frame by frame.
    fn read_lacked_by_chain(&mut self, j: Frame, source: &dyn EntrySource) -> bool {
        use pe_seams::PathAt;
        let fetching = self.history.is_some();
        for (key, read) in &mut self.lacked_read {
            let held = self.lacked_ids.get(key).copied().flatten();
            let moved = match (held, source.path_id(&key.1, &key.0, read.after)) {
                (Some(id), PathAt::Entry(now)) => id != now,
                (Some(_), PathAt::Beyond) => true,
                _ => false,
            };
            if moved {
                read.after = self.import_heads.get(&key.1).copied().unwrap_or(0);
                read.holes.clear();
                self.reruns.lacked_rereads += 1;
                self.reruns.lacked_rereads_fetch += u64::from(fetching);
            }
        }
        let before: BTreeMap<(MemberKey, ChainId), u64> =
            (self.lacked_read.iter()).map(|(k, r)| (*k, r.after)).collect();
        let reads: Vec<_> = self.lacked_read.values().cloned().collect();
        let Some(past) = source.entries_past_from(&reads, j) else {
            return false;
        };
        let mut seqs: BTreeMap<(MemberKey, ChainId), BTreeSet<u64>> = BTreeMap::new();
        for (author, chain, seq, stamp) in past {
            seqs.entry((author, chain)).or_default().insert(seq);
            if self.lacked.insert((chain, seq, stamp)) {
                self.reruns.lacked_noted += 1;
                self.reruns.lacked_noted_fetch += u64::from(fetching);
            }
        }
        for ((author, chain), found) in seqs {
            let read = (self.lacked_read.entry((author, chain))).or_insert_with(|| pe_seams::ChainRead {
                chain,
                author,
                after: 0,
                holes: Vec::new(),
            });
            let mut holes = Vec::new();
            let mut open = |from: u64, to: u64| {
                // The seqs in [from, to) not found: what stays open of that range.
                let mut at = from;
                for &s in found.range(from..to) {
                    if s > at {
                        holes.push((at, s));
                    }
                    at = s + 1;
                }
                if at < to {
                    holes.push((at, to));
                }
            };
            for &(from, to) in &read.holes {
                open(from, to);
            }
            if let Some(&top) = found.range(read.after + 1..).next_back() {
                open(read.after + 1, top + 1);
                read.after = top;
            }
            read.holes = holes;
        }
        // Each cursor takes the path's id at its `after` now: the entry there, or unknown where the path doesn't reach
        // it, which never restarts until an entry is found. Where the source can't tell (`Unknown`: below my base,
        // say), a cursor this read didn't move keeps the id it held, so a later answer naming another entry is still
        // caught (@fable-reviewer's low).
        for (key, read) in &self.lacked_read {
            let stayed = before.get(key) == Some(&read.after);
            let id = match source.path_id(&key.1, &key.0, read.after) {
                PathAt::Entry(id) => Some(id),
                PathAt::Start | PathAt::Pruned => self.lacked_ids.get(key).copied().flatten(),
                PathAt::Unknown if stayed => self.lacked_ids.get(key).copied().flatten(),
                PathAt::Beyond | PathAt::Unknown => None,
            };
            self.lacked_ids.insert(*key, id);
        }
        true
    }

    /// The kind of base a re-run job at `k` starts from, and so the one [`Self::rerun_seed`] seeds from: the state at
    /// `k` whose vector is the set's there (the base the fold found), by precedence a swapped-in copy's state, a
    /// derived state, the first state, a ring keyframe.
    fn base_kind(&self, k: Frame) -> Option<BaseKind> {
        let set = self.fold_marks.get(&k);
        let fits = |v: &Vector| set.is_none_or(|s| self.has_all(k, v, s));
        if self.rerun_states.get(&k).is_some_and(|s| fits(&s.vector)) {
            return Some(BaseKind::Swapped);
        }
        if self.derived.get(&k).is_some_and(|s| fits(&s.vector)) {
            return Some(BaseKind::Derived);
        }
        if self.first.as_ref().is_some_and(|(f, s)| *f == k && fits(&s.vector)) {
            return Some(BaseKind::First);
        }
        self.ring.get(k).filter(|s| fits(&s.vector)).map(|_| BaseKind::Ring)
    }

    /// What a job based at `k` is handed for its dry run ([`crate::l4dry::DryIn`]), read here once: K's keyframe as
    /// its base holds it (a ring, derived or first state's keyframe; none for a swapped-in base), the live history's keyframe at K and at P0 (the ring's newest), the live entry log over K..P0 when it
    /// covers them, and the seeds the entries alone name: the removed entries' touches in the replaced history and the
    /// added entries' declared ones.
    fn dry_input(&self, k: Frame, source: &dyn EntrySource) -> crate::l4dry::DryIn {
        let key_k = match self.base_kind(k) {
            Some(BaseKind::Derived) => self.derived.get(&k).map(|s| s.image.clone()),
            Some(BaseKind::First) => self.first.as_ref().map(|(_, s)| s.image.clone()),
            Some(BaseKind::Ring) => self.ring.get(k).map(|s| s.image.clone()),
            Some(BaseKind::Swapped) | None => None,
        };
        // The live history's keyframe at K: the ring's, else a derived state or the first state there, each a keyframe
        // the live line saved at K.
        let live_k = (self.ring.get(k).map(|s| s.image.clone()))
            .or_else(|| self.derived.get(&k).map(|s| s.image.clone()))
            .or_else(|| self.first.as_ref().filter(|(f, _)| *f == k).map(|(_, s)| s.image.clone()));
        let p0 = self.ring.frames().last().filter(|&p| p >= k).unwrap_or(k);
        let key_p0 = self.ring.get(p0).map(|s| s.image.clone());
        let log = self.entry_log.as_ref().filter(|_| self.entry_log_from <= k);
        let (mut removed, mut declared) = (BTreeSet::new(), BTreeSet::new());
        if let Some(log) = log {
            for f in (k.0..p0.0).map(Frame) {
                // L4's dry input is a measure, not a step: a frame kept nowhere counts as holding nothing.
                let held = entries_kept(source, f, &self.spill_reads).unwrap_or_default();
                let old = log.at(f);
                for a in old.iter().filter(|a| !held.iter().any(|e| e.id() == a.entry)) {
                    removed.extend(a.touched.iter().copied());
                }
                for e in held.iter().filter(|e| !old.iter().any(|a| a.entry == e.id())) {
                    declared.extend(self.world.declared_touches(e));
                }
            }
        }
        crate::l4dry::DryIn {
            k,
            p0,
            key_k,
            live_k,
            key_p0,
            registry: Arc::new(self.physics.registry_snapshot()),
            config: *self.physics.config(),
            old: log.map(|l| Arc::new(l.slice(k, p0))),
            removed,
            declared,
        }
    }

    /// A job's masked report, taken: counted by how its chase went (`RerunCounts::mask`), and kept for reads.
    fn took_masked(&mut self, m: crate::rerun::MaskReport) {
        self.reruns.mask.count(&m);
        self.l4_masked.push(m);
    }

    /// A job ended (`swap`, `done` or `dropped`): its masked report, if it gave one, is counted, and its record kept
    /// (L4's default-on piece 4).
    fn took_job(&mut self, job: &mut dyn Job, end: &'static str) {
        let cost = job.cost();
        let taken = job.take_masked();
        if let Some(m) = taken.clone() {
            self.took_masked(m);
        }
        // A report the tick took while the job ran (`rerun_tick`) is the job's too.
        let mask = taken.or(self.rerun_mask.take());
        if (self.config.job_costs || self.config.masked_check) && self.l4_jobs.len() < JOB_RECORDS {
            self.l4_jobs.push(crate::rerun::JobRecord { base: self.rerun_base, end, cost, mask });
        }
    }

    /// The running job dropped without a swap (missed, lost or cancelled): a masked report it already holds (a
    /// refusal at its start, a chase that ended) is still taken and counted; one still chasing gives none.
    fn drop_rerun(&mut self) {
        if let Some(mut job) = self.rerun.take() {
            self.took_job(job.as_mut(), "dropped");
            self.resims.job_dropped(self.rerun_thread.is_some());
        }
    }

    /// Every ended job's record, oldest first, the first [`JOB_RECORDS`] (L4's default-on piece 4), with
    /// [`ReplicaConfig::job_costs`] or `masked_check` on; none otherwise.
    pub fn l4_job_costs(&self) -> &[crate::rerun::JobRecord] {
        &self.l4_jobs
    }

    /// The masked jobs' reports (L4 piece 4), oldest first.
    pub fn l4_masked_runs(&self) -> &[crate::rerun::MaskReport] {
        &self.l4_masked
    }

    /// What a masked job is handed at its start (L4 piece 4), or `None` for a whole job: its masked copy's seed (the
    /// base's world at K, the physics of P0's keyframe), a whole copy's for the check, and what its chase reads.
    fn mask_start(&self, k: Frame, dry: &crate::l4dry::DryIn) -> Result<MaskStart<W>, &'static str>
    where
        W: Clone,
    {
        if self.config.masked_refuse_all || !self.play.on() {
            return Err("refuse_all");
        }
        if !self.world.reports_writes() {
            return Err("model_reports_no_writes");
        }
        if self.world.nesting_of(&[]).is_none() {
            return Err("model_reports_no_nesting");
        }
        if !self.world.reports_reads() {
            return Err("model_reports_no_reads");
        }
        if !self.world.reports_owners() || self.world.object_ids().is_empty() {
            return Err("model_reports_no_owners");
        }
        if !self.world.reports_non_entry_writes() {
            return Err("model_reports_no_non_entry_writes");
        }
        if self.world.scripted() {
            return Err("scripted");
        }
        // Below a standing swap's T the ring's keys and kept cuts are the replaced line's (kept for the cuts that lack
        // the late entries): a job based there would read its K world, handed keys and owed keys from the old line.
        // It runs whole, by name (@engine-architect's L1 on L4 (b)), not only because a restore moves the statics.
        if self.rerun_floor.is_some_and(|(t, _)| k < t) {
            return Err("old_line_keys");
        }
        if self.entry_log_from > k {
            return Err("logs_short");
        }
        // The physics log covers from its own frame: a swap from a copy that chased masked hands none (F3 (i)), and
        // only a masked chase needs it (the dry run reads the entry log alone).
        if self.phys_log_from > k {
            return Err("phys_log_short");
        }
        let key_k =
            dry.key_k.clone().filter(|key| matches!(**key, Keyframe::Grouped(_))).ok_or("no_grouped_key_at_k")?;
        let live_k = dry.live_k.clone().ok_or("no_live_key_at_k")?;
        let old = dry.old.clone().ok_or("logs_short")?;
        let roots = self.root_log.as_ref().ok_or("logs_short")?;
        let phys = self.phys_log.as_ref().ok_or("logs_short")?;
        // The live history's world at K, as the dry run reads its physics: the ring's key there, else a derived state's
        // or the first state's (M2 F6 E), else the kept cut's.
        let live_key = (self.ring.get(k))
            .or_else(|| self.derived.get(&k))
            .or_else(|| self.first.as_ref().filter(|(f, _)| *f == k).map(|(_, s)| s));
        let live_world = match live_key {
            Some(key) if key.set => return Err("no_live_key_at_k"),
            Some(key) => key.world.clone(),
            None => return Err("no_live_key_at_k"),
        };
        // P0: the ring's newest keyframe above K whose world holds its last cut's rows and no preview.
        let p0 = (self.ring.frames())
            .filter(|&f| f > k && self.ring.get(f).is_some_and(|key| key.stale.is_none() && !key.set))
            .last()
            .ok_or("no_p0")?;
        let p0_key = self.ring.get(p0).ok_or("no_p0")?;
        // The copy is P0's physics with the reach restored to K's groups, which checks no statics generation: a static
        // added or removed in between would leave the copy's statics out of K's (@engine-architect).
        if key_k.statics_gen() != p0_key.image.statics_gen() {
            return Err("statics_changed");
        }
        let old = Arc::new(old.slice(k, p0));
        let phys = Arc::new(phys.slice(k, p0));
        let roots = roots.slice(Frame(k.0 + 1), Frame(p0.0 + 1));
        let every = self.config.cut_every.max(1);
        // Piece 4's probe: what the live replica holds at each cut with no record (a ring key, a preview's, none;
        // whether a re-step owed it, whether I voted there, whether a live root is held).
        let probe = self.config.job_costs || self.config.masked_check;
        let no_record: BTreeMap<Frame, String> = ((k.0 / every + 1)..=(p0.0 / every))
            .filter(|_| probe)
            .map(|n| Frame(n * every))
            // Only the cuts the chase roots (M2 F6, step 4's fix 1): the others have no record by design.
            .filter(|&c| c.0.is_multiple_of(self.sig_interval()) || c.0 == p0.0 / every * every)
            .filter(|&c| roots.at(c).is_none())
            .map(|c| {
                let key = match self.ring.get(c) {
                    Some(key) if key.set => "preview",
                    Some(_) => "ok",
                    None => "none",
                };
                let why = format!(
                    "key {key}, owed {}, voted {}, live root {}",
                    self.ring.is_owed(c),
                    self.voted.keys().any(|r| r.frame == c),
                    self.live.contains_key(&c)
                );
                (c, why)
            })
            .collect();
        // The keys a joiner's rewind can take (piece 5): every ring key over [K, P0] that is a cut's state with its
        // rows written, neither a preview's (`set`) nor `stale` (its world, which gives the joiner's records, lags).
        // Arc'd images and saved worlds, so handing them is cheap; the live side may drop them after.
        let mut keys: BTreeMap<Frame, (W::Saved, Arc<Keyframe>)> = (self.ring.frames())
            .filter(|&f| f >= k && f <= p0)
            .filter_map(|f| {
                let key = self.ring.get(f).filter(|key| key.handed())?;
                Some((f, (key.world.clone(), key.image.clone())))
            })
            .collect();
        // K always qualifies (the base: the live history's state there, grouped, with its world).
        keys.insert(k, (live_world.clone(), key_k.clone()));
        // The tail keys the change dropped above K (@engine-architect): the replaced history's states, as every handed
        // key is. Arc'd worlds and images; the job owns them from here.
        let mut handed: Vec<Arc<Keyframe>> = Vec::new();
        for (f, v) in self.dropped_tail.range(Frame(k.0 + 1)..=p0) {
            if !keys.contains_key(f) {
                handed.push(v.1.clone());
                keys.insert(*f, v.clone());
            }
        }
        let tail = (handed.len(), capped_bytes(handed.iter().map(|k| &**k)));
        let mut masked = self.rerun_seed(k).ok_or("no_seed")?;
        masked.physics = SeedPhysics::Key(p0_key.image.clone(), Arc::new(self.physics.registry_snapshot()));
        let twin = if self.config.masked_check { Some(self.rerun_seed(k).ok_or("no_seed")?) } else { None };
        Ok(MaskStart {
            masked,
            twin,
            p0,
            p0_world: p0_key.world.clone(),
            live_k_world: live_world,
            key_k,
            live_k,
            registry: Arc::new(self.physics.registry_snapshot()),
            physics: *self.physics.config(),
            old,
            roots,
            no_record,
            keys,
            phys,
            p0_key: p0_key.image.clone(),
            seeds: dry.removed.iter().chain(&dry.declared).copied().collect(),
            tail,
        })
    }

    /// The dry runs' reports of the jobs that ran one ([`crate::l4dry`]), oldest first.
    pub fn l4_dry_runs(&self) -> &[crate::l4dry::DryReport] {
        &self.l4_dry
    }

    /// The live entry log, with masked jobs on ([`LiveEntryLog`]).
    pub(crate) fn entry_log(&self) -> Option<&LiveEntryLog> {
        self.entry_log.as_ref()
    }

    /// The live physics log, with masked jobs on (crate::physlog).
    pub(crate) fn phys_log(&self) -> Option<&crate::physlog::PhysLog> {
        self.phys_log.as_ref()
    }

    /// Whether the live root log holds a record at cut `c` (`None` with no log): a test's view.
    #[doc(hidden)]
    pub fn root_log_has(&self, c: Frame) -> Option<bool> {
        self.root_log.as_ref().map(|l| l.at(c).is_some())
    }

    /// L4 (b), ruling E, a test's view of the live root log: each record's cut, its take, the base it names and its
    /// table rows, in frame order.
    #[doc(hidden)]
    pub fn root_log_rows(
        &self,
    ) -> Vec<(Frame, Option<u64>, crate::world::RowsBaseRec, Vec<crate::world::TableRowRec>)> {
        let Some(log) = self.root_log.as_ref() else { return Vec::new() };
        // `between` starts above its first frame: the record at 0 goes first (@neon-reviewer's L4).
        (log.at(Frame(0)).map(|r| (Frame(0), r.take, r.base, r.rows.to_vec())).into_iter())
            .chain(log.between(Frame(0), Frame(u64::MAX - 1)).map(|(c, r)| (c, r.take, r.base, r.rows.to_vec())))
            .collect()
    }

    /// A test's view of the root log's record at `c`, whole (its digests, leaves, rows, take and base), as text.
    #[doc(hidden)]
    pub fn root_log_record(&self, c: Frame) -> Option<String> {
        self.root_log.as_ref()?.at(c).map(|r| format!("{r:?}"))
    }

    /// A test's view of the ring: the world saved with the keyframe at `f`.
    #[doc(hidden)]
    pub fn ring_world(&self, f: Frame) -> Option<W::Saved> {
        self.ring.get(f).map(|k| k.world.clone())
    }

    /// Swaps that handed no physics log, so the logs' coverage rose to their frame (F3 (i); piece 7 reads it).
    pub fn phys_log_unspliced(&self) -> u64 {
        self.phys_log_unspliced
    }

    /// The live root log, with masked jobs on (crate::rootlog).
    pub(crate) fn root_log(&self) -> Option<&crate::rootlog::RootLog> {
        self.root_log.as_ref()
    }

    /// An off-loop copy's steps log their entries too ([`crate::offloop::OffLoop::log_entries`]).
    pub(crate) fn log_entries_off_loop(&mut self) {
        self.entry_log_off_loop = true;
    }

    /// The live entry log ([`LiveEntryLog`]) keeps the tail up (no job's base is below it) within its byte cap,
    /// oldest frames first; `entry_log_from` rises past what the cap dropped.
    fn trim_entry_log(&mut self, tail: Frame) {
        if let Some(log) = self.phys_log.as_mut() {
            log.trim_below(tail);
            while log.bytes() > PHYS_LOG_BYTES
                && let Some(first) = log.first_frame()
            {
                let next = Frame(first.0 + 1);
                log.trim_below(next);
                self.phys_log_from = self.phys_log_from.max(next);
            }
        }
        if let Some(log) = self.root_log.as_mut() {
            log.trim_below(tail);
            while log.bytes() > ROOT_LOG_BYTES
                && let Some(next) = log.pop_oldest()
            {
                self.entry_log_from = self.entry_log_from.max(next);
            }
        }
        let Some(log) = self.entry_log.as_mut() else { return };
        log.trim_below(tail);
        while entry_log_bytes(log) > ENTRY_LOG_BYTES
            && let Some(first) = log.first_frame()
        {
            let next = Frame(first.0 + 1);
            log.trim_below(next);
            self.entry_log_from = self.entry_log_from.max(next);
        }
    }

    /// The live entry log's bytes ([`ENTRY_LOG_BYTES`]), and the frame it is complete from: a diagnostic.
    pub fn entry_log_bytes(&self) -> Option<(usize, Frame)> {
        self.entry_log.as_ref().map(|l| (entry_log_bytes(l), self.entry_log_from))
    }

    /// An off-loop copy of a saved state: this replica's settings, `saved`'s world, a physics world built from
    /// `transfer` (check hash `global`), stepping `frame` next, in scratch mode, with no history. The caller sets its
    /// vector.
    fn copy_at(
        &self,
        saved: &W::Saved,
        transfer: &Transfer,
        global: Hash,
        frame: Frame,
        stale_rows: Option<Frame>,
        runner: Option<Box<dyn ScriptRunner>>,
    ) -> Result<ReplicaImpl<W>, PhysicsError>
    where
        W: Clone,
    {
        let mut world = self.world.clone();
        world.restore(saved);
        let settings = world.settings();
        let config = physics_config(self.config.physics, &settings, settings.rate)?;
        let physics = PhysicsWorld::from_transfer_hashed(config, transfer, &global.0)?;
        let mut r = ReplicaImpl::over(world, self.config.clone(), physics);
        // Off the live history for good, as `root_of_set`'s re-step is: no prediction starts or runs in the copy, so
        // its roots are every member's, never the local author's preview (@design-reviewer's F1).
        r.world.set_scratch(true);
        r.frame = frame;
        r.reached = frame;
        r.stale_rows = stale_rows;
        // No module gate (P4b's is a re-run's copy's): a script whose module this runner lacks doesn't run, and the
        // copy's root misses the final one, which the merge refuses.
        r.runner = runner;
        Ok(r)
    }

    /// P4b: a copy runs scripts with a fork of the live runner, whenever it forks: the re-run may cross the world's
    /// first activation (the late entry may be the commit). A runner that can't fork gives no copy in a world with
    /// scripts (`None`); one without needs no runner (`Some(None)`).
    fn copy_runner(&self) -> Option<Option<Box<dyn ScriptRunner>>> {
        match self.runner.as_deref() {
            Some(live) => match live.fork_runner() {
                Some(fork) => Some(Some(fork)),
                None if !self.world.scripted() => Some(None),
                None => None,
            },
            None => Some(None),
        }
    }

    /// What a re-run's copy at `k` is built from (P3): the kept final cut's transfer there, or a keyframe's image (a
    /// ring keyframe, a derived state or the first state) with a snapshot of this world's registry (pe-physics's
    /// `from_image_with`), and that state's vector ([`CopyFrom::build`]).
    fn rerun_seed(&self, k: Frame) -> Option<CopyFrom<W>>
    where
        W: Clone,
    {
        let (world, config) = (self.world.clone(), self.config.clone());
        let runner = self.copy_runner()?;
        // The state at `k` whose vector is the set's there (the base the fold found, `valid_base`): several may be kept
        // at one frame, a swapped-in copy's (P6) and the live line's on different lines, and only one is the base.
        // The base is the one `base_kind` names, its precedence written once.
        let key = match self.base_kind(k)? {
            // P6: a state a swapped-in copy saved, through that copy's registry.
            BaseKind::Swapped => {
                let state = self.rerun_states.get(&k)?;
                let physics = SeedPhysics::Copy(state.image.clone(), state.registry.clone());
                let (saved, vector) = (state.world.clone(), state.vector.clone());
                return Some(CopyFrom {
                    arrivals: self.cells.arrivals.clone(),
                    laid: self.cells.laid,
                    telling: self.telling.for_copy(k),
                    spare: self.spare.clone(),
                    logs: self.logs_on(),
                    notes: self.diary.is_some(),
                    world,
                    config,
                    saved,
                    physics,
                    frame: k,
                    stale: None,
                    vector,
                    runner,
                    #[cfg(test)]
                    fault: None,
                });
            }
            BaseKind::Derived => self.derived.get(&k)?,
            BaseKind::First => self.first.as_ref().map(|(_, s)| s)?,
            BaseKind::Ring => self.ring.get(k)?,
        };
        let physics = SeedPhysics::Key(key.image.clone(), Arc::new(self.physics.registry_snapshot()));
        let (saved, stale, vector) = (key.world.clone(), key.stale, key.vector.clone());
        Some(CopyFrom {
            arrivals: self.cells.arrivals.clone(),
            laid: self.cells.laid,
            telling: self.telling.for_copy(k),
            spare: self.spare.clone(),
            logs: self.logs_on(),
            notes: self.diary.is_some(),
            world,
            config,
            saved,
            physics,
            frame: k,
            stale,
            vector,
            runner,
            #[cfg(test)]
            fault: None,
        })
    }

    /// S7 row 4b: an owned copy of this replica's present, for the off-loop copy ([`crate::offloop::OffLoop`]): the
    /// world model's state (copy-on-write), a new physics world built from this one's canonical transfer (as a
    /// joiner's is), the same settings, and `runner`. No history: its ring holds only a frame-0 key of no use, and it
    /// never rolls back. Its frame and stale rows are this replica's. Its world model steps in scratch mode
    /// ([`WorldModel::set_scratch`]): it never predicts.
    pub(crate) fn copy_present(&self, runner: Option<Box<dyn ScriptRunner>>) -> Result<ReplicaImpl<W>, PhysicsError>
    where
        W: Clone,
    {
        let transfer = self.physics.save_transfer()?;
        let global = Hash(self.physics.physics_hash()?);
        let mut r = self.copy_at(&self.world.save(), &transfer, global, self.frame, self.stale_rows, runner)?;
        r.vector = self.vector.clone();
        Ok(r)
    }

    /// The world model, for the off-loop copy's recorded apply (S7 row 4b). Never between an apply and its effects.
    pub(crate) fn world_mut(&mut self) -> &mut W {
        &mut self.world
    }

    /// Advances that previewed a late pose the coalescer held back ([`Self::preview_late_poses`]), and the first frame
    /// the live history's preview runs from, if it still does.
    pub fn previewed_poses(&self) -> (u64, Option<Frame>) {
        (self.previewed, self.set_from)
    }

    /// The frame this replica steps next (S7 row 4b's off-loop copy).
    pub(crate) fn next_frame(&self) -> Frame {
        self.frame
    }

    /// The next step takes no root at `at`, a cut off the live history whose root nobody reads: what scripts read there is
    /// written, as at the live line's unsigned cuts ([`ReplicaConfig::skip_unsigned_roots`], which this needs). A root
    /// covers the whole world, ten times a second of a re-run.
    pub(crate) fn leave_out_root(&mut self, at: Option<Frame>) {
        self.left_out = at;
    }

    /// The scratch records a step with `live = false` keeps, cleared (S7 row 4b: the off-loop copy reads none).
    /// This state's world save and physics keyframe, for a re-run copy's own kept states (P3). What rested since the state
    /// kept before it, or since the copy's base, is shared with that one: a state costs what moved.
    pub(crate) fn save_state(&mut self) -> Option<(W::Saved, Arc<Keyframe>)> {
        let key = self.save_physics(self.last_kept.clone().as_deref()).ok()?.0;
        let key = Arc::new(key);
        self.last_kept = Some(key.clone());
        let mut world = self.world.save();
        forget_other_rows::<W>(&mut world, &key);
        Some((world, key))
    }

    /// This state as it stands, saved on the one before it, for a copy that tells others something of it.
    fn whole_state(&mut self) -> Option<(W::Saved, Arc<Keyframe>)> {
        let key = Arc::new(self.save_physics(self.last_kept.clone().as_deref()).ok()?.0);
        self.last_kept = Some(key.clone());
        Some((self.world.save(), key))
    }

    /// This copy goes back to no state before `oldest`. `has`: of which frames it has one that a later copy may begin from.
    pub(crate) fn keep_near_from(&mut self, oldest: Frame, has: impl Fn(Frame) -> bool) {
        self.telling.keep_from(oldest, has);
    }

    /// What a copy found of what comes near whom ([`telling`]), taken. `None` where nobody asked.
    pub(crate) fn take_telling(&mut self) -> Option<telling::Telling> {
        Some(std::mem::take(&mut self.telling)).filter(telling::Telling::on)
    }

    /// Back to a state of this replica's own physics world, saved at `k` with `vector` ([`Self::save_state`]): a
    /// re-run copy's restart (P3). Physics first, so a refusal leaves the world as it was. No stale rows: a copy steps
    /// unscripted worlds only (it has no runner; a scripted world fails its job), whose roots write every row, so a
    /// state it saved never lacks them (@engine-architect's L3).
    pub(crate) fn restore_state(
        &mut self,
        k: Frame,
        world: &W::Saved,
        image: &Arc<Keyframe>,
        vector: &Vector,
    ) -> Result<(), PhysicsError> {
        self.physics.restore_keyframe(image)?;
        self.last_kept = Some(image.clone());
        self.world.restore(world);
        self.telling.forget_after(k);
        self.frame = k;
        self.vector = vector.clone();
        self.stale_rows = None;
        Ok(())
    }

    /// The records the last scratch steps made, taken (a re-run copy keeps them for the swap, P4).
    pub(crate) fn take_scratch_records(&mut self) -> BTreeMap<EntryRef, (StepRecord, Seen)> {
        std::mem::take(&mut self.scratch_records)
    }

    /// The activation records the last scratch steps made, by frame, taken (P4b).
    pub(crate) fn take_scratch_acts(&mut self) -> BTreeMap<Frame, Vec<Activation>> {
        std::mem::take(&mut self.scratch_acts)
    }

    pub(crate) fn clear_scratch_records(&mut self) {
        self.scratch_records.clear();
        self.scratch_events.clear();
        self.scratch_acts.clear();
        self.scratch_hits.clear();
        self.scratch_checks.clear();
    }

    /// The replica with its script runner (crate::logic): without one it refuses to step a world with scripts.
    pub fn with_runner(mut self, runner: Box<dyn ScriptRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    /// Re-run late entries in the background (v0.1.3 part (1), P3): while the source gives a horizon, a change below
    /// the floor and at or above the tail starts a job on an off-loop copy instead of counting a protocol fault. Not to
    /// be enabled in a session before P4 swaps a finished copy in: until then the cuts that hold a late entry stay
    /// `Pending` and `NotReady` once its job is done (@engine-architect's L1).
    pub fn with_reruns(mut self) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.rerun_start = Some(start_rerun::<W>);
        self.history_seed = Some(start_history::<W>);
        self.aside = Some(Aside::NEW);
        self
    }

    /// It can put two sides together that were apart ([`Replica::returns`]).
    pub fn with_returns(mut self) -> Self
    where
        W: WorldModel<Saved = pe_world::World> + Clone + 'static,
    {
        self.returns = Some(returning::of::<W>);
        self
    }

    /// [`Self::with_reruns`], each job on a thread of its own (the app's case), which runs `on_start` first (to step
    /// back behind the game's own threads).
    pub fn with_threaded_reruns(mut self, on_start: Option<fn()>) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.rerun_start = Some(start_rerun::<W>);
        self.history_seed = Some(start_history::<W>);
        self.aside = Some(Aside::NEW);
        self.rerun_thread = Some(on_start);
        self
    }

    /// The threads of dropped threaded jobs still freeing their copies (M2 A4 (c)): at most
    /// [`crate::rerun::MAX_DETACHED`], all joined when the replica drops.
    pub fn reaper(&self) -> crate::rerun::Reaper {
        self.reaper.clone()
    }

    /// Test hook: wrap each job as it starts (to make a threaded job's races happen on cue).
    #[doc(hidden)]
    pub fn with_job_wrapper(mut self, wrap: WrapJob) -> Self {
        self.rerun_wrap = Some(wrap);
        self
    }

    /// P4: each job parks at the first cut-grid frame within `within` frames of the present and its state is
    /// swapped into the live replica there ([`Self::install`]); without it a job runs to the present and is dropped
    /// (P3).
    pub fn with_swaps(mut self, within: u64) -> Self
    where
        W::Saved: 'static,
    {
        self.rerun_install = Some(install_swap::<W>);
        self.swap_within = Some(within);
        self
    }

    /// Test hook: the queued swap records one advance notes, [`NOTE_RECORDS`] otherwise. 0 holds the queue, so a row
    /// can bring a second swap or a settle in while a batch waits; no replica outside a row runs with 0.
    #[doc(hidden)]
    pub fn set_note_budget(&mut self, records: usize) {
        self.note_budget = records;
    }

    /// Test hook: the swap records still queued to be noted, in the order they drain.
    #[doc(hidden)]
    pub fn queued_notes(&self) -> Vec<StepRecord> {
        let mut queued = Vec::new();
        for b in &self.notes {
            for (i, j) in &b.walk {
                queued.extend(b.records[*i..*j].iter().map(|(r, _)| r.clone()));
            }
        }
        queued
    }

    /// Test hook: the time one fold call may take, [`RERUN_FOLD_BUDGET`] otherwise. `Duration::ZERO` stops each call at
    /// its first check, so a row can see the fold spread over ticks without timing anything.
    #[doc(hidden)]
    pub fn with_fold_budget(mut self, budget: std::time::Duration) -> Self {
        self.fold_budget = budget;
        self
    }

    /// Test hook: let a swap land on the floor, replacing the floor's key with the copy's state, as before fault 3's
    /// cure (glue item), so a row can make the floor's state hold an entry its cut leaves out.
    #[doc(hidden)]
    pub fn with_swap_at_the_floor(mut self) -> Self {
        self.swap_at_floor = true;
        self
    }

    /// The ring's pinned frames (tests: T is pinned while a swap stands above the floor, (ii)).
    #[doc(hidden)]
    pub fn pinned_frames(&self) -> Vec<Frame> {
        self.ring.pinned()
    }

    /// Test hook: the fold's mark at the floor becomes the floor key's vector, as when a fold passed the floor after
    /// a swap there (pe-app's loaded-machine row on the sliced read-out): the two vectors then agree at the floor.
    #[doc(hidden)]
    pub fn mark_the_floor_as_its_key(&mut self) {
        let floor = self.floor_frame();
        if let Some(v) = self.ring.get(floor).map(|k| k.vector.clone()) {
            self.fold_marks.insert(floor, v);
        }
    }

    /// [`Self::with_swaps`], each swap's root changed before it is installed: C3 refuses every one (its test).
    #[doc(hidden)]
    pub fn with_wrong_swap_roots(self, within: u64) -> Self
    where
        W::Saved: 'static,
    {
        let mut r = self.with_swaps(within);
        r.rerun_install = Some(install_wrong_root::<W>);
        r
    }

    /// C(1) off: a cut a running job's copy rooted goes final at once, as before the told-row fix, so the stranded-cut
    /// backstop's own test (C(2)) can reach the state C(1) prevents.
    #[doc(hidden)]
    pub fn without_final_waits(mut self) -> Self {
        self.final_waits_on = false;
        self
    }

    /// The late-entry terms, for rows: the lowest late change a job re-runs from (`u64::MAX` with none) and whether a
    /// late change below the floor stands. A recheck alone leaves both as they were (M2 F6).
    pub fn late_terms(&self) -> (Frame, bool) {
        (self.rerun_low, self.rerun_late)
    }

    /// The frame of the last swap, while the floor is below it (P4).
    pub fn rerun_floor(&self) -> Option<Frame> {
        self.rerun_floor.map(|(f, _)| f)
    }

    /// (M2 F6 E, a test's probe) The lowest late entry of the replaced intervals standing (`u64::MAX` for one with none
    /// noted): the hull's low. Kept states in the intervals ([`Self::replaced_intervals`]) are the replaced line's,
    /// never served; those between them are the live line's.
    #[doc(hidden)]
    pub fn t_line_from(&self) -> Option<Frame> {
        let (a, _) = *self.replaced.first()?;
        Some(a.0.checked_sub(1).map_or(Frame(u64::MAX), Frame))
    }

    /// (A test's probe) The replaced intervals, `[low + 1, T)` each ([`Self::replaced_at`]).
    #[doc(hidden)]
    pub fn replaced_intervals(&self) -> Vec<(Frame, Frame)> {
        self.replaced.clone()
    }

    /// (A test's probe) The fold's marks and the set cursor's marks held now.
    #[doc(hidden)]
    pub fn mark_counts(&self) -> (usize, usize) {
        (self.fold_marks.len(), self.set_marks.len())
    }

    /// A measurement's hook (R3's split, @engine-architect): the parts of a root at the live frame, timed one by one, as
    /// [`Self::take_root_at`] runs them unmasked (the physics rows, writing them into the world model, the tree hash),
    /// then what a check off the live thread would cost this thread instead (a physics image with its registry
    /// snapshot, and a world save). It writes the rows the live step wrote at this frame already.
    #[doc(hidden)]
    pub fn measure_root_parts(&mut self) -> Option<[Duration; 5]> {
        let t = std::time::Instant::now();
        let (rows, part) = self.physics_rows().ok()?;
        let rows_t = t.elapsed();
        let t = std::time::Instant::now();
        self.world.write_physics(&rows, &part);
        let write_t = t.elapsed();
        let t = std::time::Instant::now();
        let _ = self.world.root();
        let hash_t = t.elapsed();
        let t = std::time::Instant::now();
        let image = self.physics.save_image().ok()?;
        let _registry = self.physics.registry_snapshot();
        let image_t = t.elapsed();
        drop(image);
        let t = std::time::Instant::now();
        let _ = self.world.save();
        let save_t = t.elapsed();
        Some([rows_t, write_t, hash_t, image_t, save_t])
    }

    /// Whether the standing swap, and those under it, brought entries at or above the floor only (a test's read).
    #[doc(hidden)]
    pub fn swap_exact(&self) -> bool {
        self.swap_exact
    }

    /// The last swap's replaced span (d, T), while it stands (a test's read).
    #[doc(hidden)]
    pub fn copy_line(&self) -> Option<(Frame, Frame)> {
        self.copy_line
    }

    /// The first frame where `cut`'s entries differ from the live line's (a test's read of `first_difference`).
    #[doc(hidden)]
    pub fn first_difference_at(&self, cut: &Cut, source: &dyn EntrySource) -> Option<Frame> {
        self.first_difference(cut, source)
    }

    /// The ids the live line applied at `f`, in apply order (a test's read of `stepped`).
    #[doc(hidden)]
    pub fn stepped_at(&self, f: Frame) -> Option<Vec<EntryRef>> {
        self.stepped.get(&f).cloned()
    }

    /// Start values for the re-sim predictor's means (crate::resim), kept until this machine measures its own: a
    /// test's, or figures measured elsewhere.
    pub fn seed_resim_costs(&mut self, restore: Duration, step: Duration) {
        self.resims.seed(restore, step);
    }

    /// (A test's) The re-sim predictor's means set to these and kept, whatever this machine measures after: a row whose
    /// inline budget must decide the same way under any load (the swap loop's budget row).
    #[doc(hidden)]
    pub fn fix_resim_costs(&mut self, restore: Duration, step: Duration) {
        self.resims.fix(restore, step);
    }

    /// What a swap costs here, as rule (a) reads it ([`crate::resim::Resims::swap_cost`]); `None` before the first.
    pub fn swap_cost(&self) -> Option<Duration> {
        self.resims.swap_cost()
    }

    /// (A test's) Fixes what a swap's install costs here, for the deferral's rule (a) ([`crate::resim::Resims::defers`]).
    #[doc(hidden)]
    pub fn fix_swap_cost(&mut self, took: Duration) {
        self.resims.fix_swap(took);
    }

    /// What the re-runs did so far.
    pub fn reruns(&self) -> RerunCounts {
        let mut c = self.reruns;
        if let Some(job) = &self.rerun {
            let (unmatched, restarts, frames) = job.counts();
            (c.unmatched, c.restarts, c.frames) = (c.unmatched + unmatched, c.restarts + restarts, c.frames + frames);
        }
        c
    }

    /// The last job whose copy reached the present, as it was there (P4 swaps it in).
    pub fn last_rerun(&self) -> Option<&RerunDone> {
        self.last_rerun.as_ref()
    }

    /// No job runs, waits for its base, or waits as a follow-up (P6).
    pub fn rerun_idle(&self) -> bool {
        self.rerun.is_none() && self.rerun_pending.is_none() && self.rerun_followup.is_none()
    }

    /// While a job runs: the first frame it hasn't been fed (it has read every frame below it), and the follow-up
    /// queued, if any. Tests check the cap's invariant with it: what the job has read is at or below the live frame,
    /// or a follow-up at or below the live frame will re-run it.
    pub fn rerun_reads(&self) -> Option<(Frame, Option<Frame>)> {
        self.rerun.as_ref().map(|_| (self.rerun_fed, self.rerun_followup))
    }

    /// The frames of the states swaps handed over (P6), oldest first: a follow-up's bases (tests).
    pub fn handed_states(&self) -> Vec<Frame> {
        self.rerun_states.keys().copied().collect()
    }

    /// Whether this world began as a newcomer's, whose rounds wait for what the others did before that ([`Loads`]), and whether the one beside it did (tests).
    pub fn loads(&self) -> (bool, Option<bool>) {
        (self.loads.is_some(), self.beside.as_ref().map(|b| b.loads.is_some()))
    }

    /// The running job's base, if one runs (tests).
    pub fn rerun_base(&self) -> Option<Frame> {
        self.rerun.as_ref().map(|_| self.rerun_base)
    }

    /// The running job's frame, if one runs.
    pub fn rerun_frame(&self) -> Option<Frame> {
        self.rerun.as_ref().map(|j| j.frame())
    }

    /// Measure what its replays cost into `probe` (crate::costs): this machine's own counters and timers, never in
    /// any agreed state. Without a probe no step is timed.
    pub fn with_cost_probe(mut self, probe: CostProbe) -> Self {
        self.costs = Some(Box::new(costs::Probe::new(probe)));
        self
    }

    /// Record L1's id-free `physics_hash` beside every `physics_global` taken for a root, as member `member` of
    /// `shadow` (crate::physics_shadow, d2 L1 (d)), with the masked kinds' fingerprints. For tests and the harness:
    /// it costs a second hash per root and changes no result.
    pub fn with_physics_shadow(mut self, shadow: Arc<PhysicsShadow>, member: usize) -> Self {
        self.shadow = Some((shadow, member));
        self
    }

    /// The shadow's record for the physics world as it is now, taken as frame `frame`'s, with its `physics_global`.
    fn shadow_note(&self, frame: Frame) {
        if let Some((shadow, member)) = &self.shadow {
            // The whole image's check hash beside the id-free one (since L1's switch `physics_global` is the latter).
            let Ok(check) = self.physics.check_hash() else { return };
            let global = Hash(check.0);
            let l1 = self.physics.physics_hash().ok();
            let masked = self.physics.masked_prints().ok();
            shadow.note(ShadowRecord { member: *member, frame, global, l1, masked });
        }
    }

    /// The shadow's owed mark: the re-step passed cut frame `frame` without its root (E3), so this member's record
    /// there so far is the prediction the re-step replaced (crate::physics_shadow).
    fn shadow_owe(&self, frame: Frame) {
        if let Some((shadow, member)) = &self.shadow {
            shadow.owe(*member, frame);
        }
    }

    /// Observe what each replay's reach would be (crate::reach_probe, re-solve step 4's G1), into `probe`. With
    /// `check`, every re-stepped body outside the reach is compared with the replaced history's (an escape if it
    /// differs). The fork's canonical rules (L0) are on in every physics world (D-S2); `check` turns them on again in
    /// case a test turned them off. Changes nothing the replica computes.
    /// L4 step 0 (crate::l4log): keep and time what L4's re-run job would read from the live loop. Changes nothing
    /// the replica computes.
    pub fn with_l4_logs(
        mut self,
        logs: crate::l4log::L4Logs,
        report: Arc<std::sync::Mutex<crate::l4log::L4LogReport>>,
    ) -> Self {
        self.l4log = Some(Box::new(crate::l4log::L4Recorder::new(logs, report)));
        self.l4_logs_on();
        self
    }

    /// What L4 step 0's recorder saw, when on.
    pub fn l4_log_report(&self) -> Option<crate::l4log::L4LogReport> {
        self.l4log.as_ref().map(|r| r.report())
    }

    /// The physics logs L4 step 0 reads, switched on where they are off. A restore puts the coupling log back from its
    /// image or keyframe (L4's (a)); only one that carried none (a transfer) seeds it, and pe-physics counts those.
    fn l4_logs_on(&mut self) {
        if let Some(logs) = self.l4log.as_ref().map(|r| r.logs()) {
            if logs.couplings && !self.physics.couplings_on() {
                self.physics.set_couplings(true);
            }
            if logs.moves {
                self.physics.set_moves(true);
            }
        }
    }

    pub fn with_reach_probe(mut self, probe: ReachProbe, check: bool) -> Self {
        if check {
            self.physics.set_canonical_rules(true);
        }
        self.physics.set_couplings(true);
        let active = self.physics.couplings_active();
        let mut observer = reach_probe::Observer::new(probe, check, self.frame, active);
        if check {
            let setup = reach_probe::ShadowSetup {
                config: *self.physics.config(),
                dt: self.dt,
                origin: self.origin,
                rate: self.rate,
            };
            observer.set_shadow(setup);
        }
        self.reach = Some(Box::new(observer));
        self
    }

    /// Where the observer's re-step growth comes from (crate::reach_probe::Growth): the full replay's couplings, or
    /// the box test a group replay can run.
    pub fn set_reach_growth(&mut self, growth: reach_probe::Growth) {
        if let Some(o) = self.reach.as_deref_mut() {
            o.set_growth(growth);
        }
    }

    /// The observer's red controls (crate::reach_probe::Red), for its tests.
    #[doc(hidden)]
    pub fn set_reach_red(&mut self, red: reach_probe::Red) {
        if let Some(o) = self.reach.as_deref_mut() {
            o.set_red(red);
        }
    }

    /// The live world before a rollback restores, and the frame it is at, when the shadow's graft check wants it (a
    /// check-only cost; only for the rollback that opens a replay).
    fn replaced_end(&self) -> Option<(Frame, Arc<pe_physics::Transfer>)> {
        if !self.reach.as_ref().is_some_and(|o| o.wants_replaced_end()) {
            return None;
        }
        self.physics.save_transfer().ok().map(|t| (self.frame, Arc::new(t)))
    }

    /// The physics just restored, as a transfer, when the observer runs the shadow group replay (a check-only cost).
    fn shadow_start(&self) -> Option<Arc<pe_physics::Transfer>> {
        if !self.reach.as_ref().is_some_and(|o| o.shadowing()) {
            return None;
        }
        self.physics.save_transfer().ok().map(Arc::new)
    }

    /// Every bound body's pose and velocity, hashed, under the observer's check: what [`reach_probe::Step::states`]
    /// records after a step, taken here after a restore (a check-only cost).
    fn observed_states(&self) -> Option<BTreeMap<ObjectId, u64>> {
        self.reach.as_ref().is_some_and(|o| o.check()).then(|| {
            let p = &self.physics;
            p.objects().map(|id| (id, reach_probe::hash_of(&(p.pose(id).ok(), p.velocity(id).ok())))).collect()
        })
    }

    /// After any physics restore: the coupling log starts over from the world as it is (pe-physics keeps none in its
    /// image), and under the check the canonical keys are set again. The couplings now, or none without the observer.
    fn reach_restore(&mut self) -> Option<Vec<(ObjectId, ObjectId)>> {
        if self.l4log.is_some() {
            let t = std::time::Instant::now();
            self.l4_logs_on();
            let ns = costs::since(t);
            if let Some(r) = self.l4log.as_deref_mut() {
                r.reseeded(ns);
            }
        }
        let check = self.reach.as_ref()?.check();
        if check {
            self.physics.set_canonical_rules(true);
        }
        // A restore put the log back from its image or keyframe (L4's (a)); it is seeded only where it is off.
        if !self.physics.couplings_on() {
            self.physics.set_couplings(true);
        }
        Some(self.physics.couplings_active())
    }

    /// The script counts of its live steps: this machine's, never world state.
    pub fn script_counts(&self) -> ScriptCounts {
        self.script_counts
    }

    /// Bodies stopped because the step took them out of range.
    pub fn stopped(&self) -> u64 {
        self.stopped
    }

    /// What re-steps off the live history counted: never part of [`Self::faults`] or [`Self::stopped`].
    pub fn scratch(&self) -> Scratch {
        self.scratch
    }

    /// What the author's checks after its own interactions found (3.4).
    pub fn interaction_checks(&self) -> &InteractionChecks {
        &self.interactions
    }

    /// The bodies this machine couldn't build for want of a blob ([`AbsentBlobs`]): never part of [`Self::faults`].
    pub fn absent_blobs(&self) -> &AbsentBlobs {
        &self.absent
    }

    /// What one reconcile met: its faults, and in a live step the bodies whose blob this machine lacks.
    fn reconciled(&mut self, f: Frame, live: bool, done: bodies::Reconciled) {
        self.faults += u64::from(done.faults);
        if live {
            for (body, blob) in done.absent {
                self.absent.note(f, body, blob);
            }
        }
    }

    /// Whether the ring's keyframe at `f` is grouped (E10, L3), if the ring holds one there: a diagnostic, for tests.
    pub fn ring_key_grouped(&self, f: Frame) -> Option<bool> {
        self.ring.get(f).map(|k| matches!(*k.image, Keyframe::Grouped(_)))
    }

    /// The ring's keyframes now, as (grouped, whole) (E10, L3): a diagnostic, for tests and the cost probe.
    pub fn keyframe_kinds(&self) -> (usize, usize) {
        let grouped = self.ring.keys().filter(|k| matches!(*k.image, Keyframe::Grouped(_))).count();
        (grouped, self.ring.len() - grouped)
    }

    /// How many snapshots the replica holds (4.1): the floor's, `Cv`'s, the finals', the served roots', and those of my
    /// roots at cuts not final yet that it keeps.
    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    /// The roots the last [`Replica::set_served`] named (S2 v1.9), as named.
    pub fn served(&self) -> &[Hash] {
        &self.served
    }

    /// The first frame my live history ran my own predicted code commit from (logic.md 6.2a's option (i); C4), while
    /// it stands or its replay is pending: [`WorldModel::predicted_from`].
    pub fn predicted_from(&self) -> Option<Frame> {
        self.world.predicted_from()
    }

    /// The live root at a cut-grid frame, if it has been taken and is still kept. A re-step
    /// leaves it to the cut's vote (E3, `ReplicaConfig::skip_replay_roots`); [`Self::grid_root`] takes it then.
    pub fn live_root(&self, frame: Frame) -> Option<Hash> {
        self.live.get(&frame).copied()
    }

    /// The live history's root at grid frame `frame`: the live root if one was taken, or else, where a re-step left it
    /// to the cut's vote (E3), the root of the keyframe saved there, taken now as a vote would (from that keyframe,
    /// re-stepping nothing; `scratch_to`). `None` if neither is kept. The live state is unchanged. For drivers and
    /// tests that compare a history's roots frame by frame.
    pub fn grid_root(&mut self, frame: Frame) -> Option<Hash> {
        if let Some(&root) = self.live.get(&frame) {
            return Some(root);
        }
        if frame > self.frame || !self.ring.is_owed(frame) {
            return None;
        }
        self.key_root(frame)
    }

    /// Whether my line's root at cut frame `t`, for a lone recheck to compare, is only in its keyframe there: with
    /// [`ReplicaConfig::skip_unsigned_roots`] no step takes one, and a preview's key isn't the line's.
    fn root_in_key(&self, t: Frame) -> bool {
        !self.live.contains_key(&t)
            && self.config.skip_unsigned_roots
            && t <= self.frame
            && self.is_cut_frame(t)
            && self.ring.get(t).is_some_and(|k| !k.set)
    }

    /// Frees states nobody wants any more beside this thread, where jobs have threads.
    fn free_beside(&self, old: Option<Old<W::Saved>>) {
        if let Some((aside, old)) = self.aside.zip(old) {
            (aside.free)(self, old);
        }
    }

    /// Counts the last take's compare as unknown once that is its answer, which may come from its thread.
    fn count_unknown_diff(&mut self) {
        let Some(d) = self.history_diff.as_mut().filter(|d| !d.counted) else { return };
        let unknown = match in_cell(&d.answer) {
            Err(true) => return,
            Ok(answer) => *answer == pe_seams::DiffAt::Gone,
            Err(false) => true,
        };
        d.counted = true;
        self.reruns.diff_unknown += u64::from(unknown);
    }

    /// My line's state at `t` whose root is taken for a lone recheck ([`OwnRoot`]), unless a re-step has replaced it.
    fn own_root_at(&self, t: Frame) -> Option<&OwnRoot<W::Saved>> {
        let same = |o: &&OwnRoot<_>| o.at == t && self.ring.get(t).is_none_or(|k| Arc::ptr_eq(&k.image, &o.key));
        self.own_root.as_ref().filter(same)
    }

    /// Whether a lone recheck's swap at `t` has to wait for my line's root there: taking it goes over the whole world, so
    /// it's taken beside this thread, from the keyframe (Isolation Invariance, step 18).
    fn recheck_waits(&mut self, t: Frame) -> bool {
        let alone = self.recheck_only && self.recheck.as_ref().is_some_and(|r| r.armed && !r.status.done);
        let Some(aside) = self.aside.filter(|_| alone && !self.live.contains_key(&t)) else { return false };
        if self.own_root_at(t).is_none() {
            let key = self.ring.get(t).filter(|_| self.root_in_key(t)).map(|k| k.image.clone());
            let (Some(key), Some((own, _))) = (key, self.own_state(t)) else { return false };
            // One at a time: a rollback over `t` saves another keyframe there, while the old one's root is still taken.
            if self.own_root.as_ref().is_some_and(|o| in_cell(&o.made).is_err_and(|making| making)) {
                return true;
            }
            let made = Arc::new(OnceLock::new());
            (aside.tree)(self, own, made.clone());
            let old = self.own_root.replace(OwnRoot { at: t, key, made });
            self.free_beside(old.map(Old::Root));
        }
        self.own_root_at(t).is_some_and(|o| matches!(in_cell(&o.made), Err(true)))
    }

    /// The live line's root at cut frame `frame`: the one it took, or its keyframe's ([`Self::root_in_key`]). For a
    /// recheck, which compares its copy's root at T with the live line's.
    fn live_root_or_key(&mut self, frame: Frame) -> Option<Hash> {
        let aside = self.own_root_at(frame).and_then(|o| o.made.get()).map(|m| m.tree.root());
        match self.live.get(&frame).copied().or(aside) {
            Some(root) => Some(root),
            // Not made there: no thread, or a swap that parked at another frame since.
            None if self.root_in_key(frame) => self.key_root(frame),
            None => None,
        }
    }

    /// The root of the ring's keyframe at `frame`, taken from it and re-stepping nothing; the live state goes back. Where
    /// the saved state alone doesn't give it ([`Self::saved_root`]), it goes over the whole world on this thread, twice
    /// (`RerunCounts::key_roots`).
    fn key_root(&mut self, frame: Frame) -> Option<Hash> {
        // (M2 F6 E) Between a standing swap's late entry and its T the ring's keys are the replaced line's: no root of
        // the live line can be had from them.
        if self.replaced_at(frame) {
            return None;
        }
        let key = self.ring.get(frame)?.clone();
        if let Some((root, ..)) = self.saved_root(frame, &key.world, &key.image) {
            return Some(root);
        }
        self.reruns.key_roots += 1;
        let live = (self.world.save(), self.physics.set_aside().ok()?, self.frame, self.taken.take(), self.stale_rows);
        // A scratch region: the coupling log stays out of it and goes back as it was (L4's (a)).
        let log = self.physics.suspend_couplings();
        self.world.restore(&key.world);
        let restored = self.physics.restore_keyframe(&key.image).is_ok();
        self.frame = frame;
        let root = if restored { self.take_root() } else { None };
        // Below a standing swap's T the ring's keys are the replaced line's, kept for the cuts that lack the late
        // entries, while the root log there is the copy's (spliced at the swap): the root still serves such a cut, but
        // its record would put the old line's leaves and digests into the new line's log, where a later job's
        // `leaves_at` would take them (@fable-reviewer). So none is written there.
        let old_line = self.rerun_floor.is_some_and(|(t, _)| frame < t);
        let parts = self.last_cut.take();
        // The line's root at an owed cut, now taken (L4's root log): its refresh is a delta from the line's last
        // refresh at or below it, as a live root's is.
        if root.is_some()
            && !old_line
            && self.root_log.is_some()
            && let Some((groups, leaves)) = parts
        {
            // Its table rows are a take on the keyframe's world, so they name that world's own base (@fable-reviewer's
            // late owed root: the record above, taken earlier, names the same base, never this one).
            let rows = self.cut_rows_at(frame);
            let log = self.root_log.as_mut().expect("checked");
            log.record(frame, cut_record(groups, leaves, rows));
        }
        self.world.restore(&live.0);
        // The live image goes back whatever the keyframe's restore did (@design-reviewer's L1 on 096fc0f2).
        let back = self.physics.put_back(&live.1).is_ok();
        self.physics.resume_couplings(log);
        if !restored || !back {
            self.faults += 1;
        }
        self.frame = live.2;
        self.taken = live.3;
        self.stale_rows = live.4;
        root
    }

    /// The root of a kept state, its physics hash, and its world with its rows written, from the state alone: the physics
    /// isn't touched ([`write_saved_rows`]). A copy starts each from its last one. `None` where it can't be had that way: a whole keyframe, or the root log wants the
    /// state's groups.
    fn saved_root(&mut self, _frame: Frame, world: &W::Saved, image: &Arc<Keyframe>) -> Option<(Hash, Hash, W::Saved)> {
        #[cfg(test)]
        if self.read_fault == Some(_frame) {
            return None;
        }
        if self.root_log.is_some() || self.masked.is_some() {
            return None;
        }
        let live = self.world.save();
        self.world.restore(world);
        let last = self.sig_roots.last.take();
        let rooted = write_saved_rows(&mut self.world, image, last.as_ref());
        let _ = self.world.take_cut_leaves();
        let state = rooted.as_ref().map(|r| (self.world.root(), r.global, r.world.clone()));
        self.world.restore(&live);
        // The live line's is the signing thread's.
        self.sig_roots.last = if self.sig_roots_on() { last } else { rooted.or(last) };
        state
    }

    /// (M2 F1, 4d) The signature interval: `sig_every` rounded to the cut grid ([`pe_seams::sig_interval`]), or in a world of
    /// which everybody states a part, `state_every`.
    pub(crate) fn sig_interval(&self) -> u64 {
        let c = &self.config;
        let every = if c.state_every > 0 && self.world.in_parts() { c.state_every } else { c.sig_every };
        pe_seams::sig_interval(every, c.cut_every)
    }

    /// (M3 A8, 1c-1) Whether record `s`, at or above a pending late entry, may be signed: its state is the set its heads
    /// name ([`Self::exact`]). An import's own record is its signer's.
    fn vouched(&self, s: &SigState, source: &dyn EntrySource) -> bool {
        s.vector.as_ref().is_none_or(|v| self.exact(v, source))
    }

    /// (M2 F6 E) Where a state with vector `v` lacks an entry below one of its chains' heads: the count of stepped
    /// entries short of the head's seq, counted from the import's head on that chain.
    /// (M2 F6 E, @engine-architect's condition 2) A hole that keeps signatures waiting for `T_join` (30 s) or more is
    /// counted once (`stale_holes`, and a fault), with its chain, head and count and the frame it was first seen at
    /// ([`Self::stale_holes`]); the frames stay unsigned. `waiting`: the records over unfilled holes, by frame.
    fn note_stale_holes(&mut self, waiting: &[(Frame, Hole)], source: &dyn EntrySource) {
        let t_join = u64::from(self.rate.hz()).saturating_mul(30);
        // A hole is its chain and how many seqs it misses: the count grows with the chain's later entries, the gap not.
        let gap = |h: &Hole| h.seq.saturating_sub(h.from).saturating_sub(h.count);
        let mut first: BTreeMap<(ChainId, u64), (Frame, Hole)> = BTreeMap::new();
        for (f, h) in waiting {
            let at = first.entry((h.chain, gap(h))).or_insert_with(|| (*f, h.clone()));
            if *f < at.0 {
                *at = (*f, h.clone());
            }
        }
        for ((chain, missing), (since, h)) in first {
            if self.frame.0.saturating_sub(since.0) < t_join || !self.stale_seen.insert((chain, missing)) {
                continue;
            }
            let open = h.first_open(source, &self.let_be);
            // Where the places aren't known, each other count of them is another hole.
            if open.is_none_or(|(first, _)| self.stale_open.insert((chain, first))) {
                self.stale_holes.push((chain, h.seq, h.count + h.from, since));
                let heads = self.sig_heads.get(&since).map_or(&[][..], |s| &s.heads);
                let author = heads.iter().find(|x| x.chain == chain).map(|x| x.author);
                let lacks = open.unwrap_or((h.from + 1, h.seq.saturating_sub(1)));
                let path = author.map(|a| source.path_id(&chain, &a, lacks.0));
                let is_here = matches!(path, Some(pe_seams::PathAt::Entry(_) | pe_seams::PathAt::Pruned));
                self.lasting_gaps.push(pe_seams::LastingGap { author, chain, lacks, since, is_here });
                self.sig_counts.stale_holes += 1;
                self.faults += 1;
            }
        }
    }

    /// (M2 F6 E) The holes counted stale ([`pe_seams::SigCounts::stale_holes`]): the chain, its head's seq and how
    /// many of its entries up to it the state holds (the import's included), and the first signature frame it held.
    pub fn stale_holes(&self) -> &[(ChainId, u64, u64, Frame)] {
        &self.stale_holes
    }

    fn holes(&self, v: &Vector) -> Vec<Hole> {
        (v.chains())
            .filter_map(|(chain, m)| {
                let from = match v.base() {
                    Some(r) if self.import_root == Some(r) => {
                        (self.import_chain_heads.iter()).find(|h| h.chain == *chain).map_or(0, |h| h.seq)
                    }
                    _ => 0,
                };
                (m.count < m.seq.saturating_sub(from)).then(|| {
                    // The places left out above the import's head: below the first stepped entry, then between.
                    let lead = (m.first > from + 1).then(|| (from + 1, m.first - 1));
                    Hole { chain: *chain, from, seq: m.seq, count: m.count, lead, gaps: v.gap_runs(chain) }
                })
            })
            .collect()
    }

    /// (M3 A8, 1c-1; @engine-architect's rule on the design) Whether a state with vector `v` holds exactly the set its
    /// heads name on `source`'s path, late entries or not: a state that only lacks a late entry past a chain's head says
    /// so itself, as its head there is lower, so it can be signed and served while the re-run that brings the entry in
    /// runs. For each chain it stepped:
    /// - every unbroken run lies on the path: its last entry is the path's at that seq, and each entry names the one
    ///   stepped before it. A chain is hash-linked, so that pins them all. It fails for a branch a fork's choice left,
    ///   also one with the winning branch's later entries stepped on top;
    /// - what it stepped and the places the source doesn't serve on purpose (void, or held by the member filter) make up
    ///   the head's seq. It fails for an entry missing below the head, and for one stepped before a late void or kick
    ///   took it out.
    ///
    /// A source that can't tell its path ([`EntrySource::path_id`]'s default) makes every answer `false` for a state that
    /// stepped an entry. An import nothing was stepped on is the state its signer signed. It says nothing
    /// of a change that is no entry's, of one that changes who is a member, or of a switched branch the source has pruned
    /// since: [`Self::full_hold`] does.
    fn exact(&self, v: &Vector, source: &dyn EntrySource) -> bool {
        let import: &[ChainHead] = match v.base() {
            None => &[],
            Some(r) if self.import_root == Some(r) => &self.import_chain_heads,
            Some(_) => return false,
        };
        v.chains().all(|(chain, m)| {
            let base = import.iter().find(|h| h.chain == *chain);
            let from = base.map_or(0, |h| h.seq);
            let Some(author) = self.chain_authors.get(chain).copied().or_else(|| base.map(|h| h.author)) else {
                return false;
            };
            let on_path = |seq: u64, id: EntryRef| match source.path_id(chain, &author, seq) {
                pe_seams::PathAt::Entry(e) => e == id,
                // No longer kept by id. The path there can't have changed since the source could still name it: a fork's
                // choice is followed only within `REFORK_WINDOW_S`, inside what the source keeps, and one that left what
                // the live line stepped was noted as it was reported ([`Self::left_path`], a full hold).
                pe_seams::PathAt::Pruned => true,
                // Unknown, or past the path's end: not vouched for.
                _ => false,
            };
            // Each missing place is one the source leaves out, and as many are left out in all as are missing: so the
            // places left out are the missing ones, and no applied entry stands in for one (@neon-reviewer).
            let out = |after: u64, through: u64| self.let_be.out(source, chain, after, through);
            let lead = (m.first > from + 1).then(|| (from + 1, m.first - 1));
            m.linked
                && m.first > from
                && on_path(m.seq, m.entry)
                && v.ends(chain).all(|(seq, id)| on_path(seq, id))
                && base.is_none_or(|h| on_path(h.seq, h.entry) && (m.first > from + 1 || m.first_prev == Some(h.entry)))
                && lead.into_iter().chain(v.gaps(chain)).all(|(a, b)| out(a - 1, b) == b - a + 1)
                && m.count + out(from, m.seq) == m.seq.saturating_sub(from)
        })
    }

    /// (M3 A8, 1c-1) Whether the source's path has left what the live line stepped on some chain: another entry lies at
    /// the end of one of its unbroken runs. Asked as each change is reported, while the source still keeps the place by
    /// id. (`REFORK_WINDOW_S`, 60 s: a fork's choice is followed only that far back; the source keeps 5 s more.)
    fn left_path(&self, source: &dyn EntrySource) -> bool {
        // Past the path's end too: the winning branch may be shorter so far, and what the live line stepped was on the path
        // once (@neon-reviewer).
        let left =
            |chain: &ChainId, author: &MemberKey, seq: u64, id: EntryRef| match source.path_id(chain, author, seq) {
                pe_seams::PathAt::Entry(e) => e != id,
                pe_seams::PathAt::Beyond => true,
                pe_seams::PathAt::Pruned | pe_seams::PathAt::Unknown | pe_seams::PathAt::Start => false,
            };
        // The import's own heads too: the first entries stepped on it name them.
        let based = self.vector.base().is_some_and(|r| self.import_root == Some(r));
        let base = self.import_chain_heads.iter().filter(|_| based);
        base.into_iter().any(|h| left(&h.chain, &h.author, h.seq, h.entry))
            || self.vector.chains().any(|(chain, m)| {
                let Some(author) = self.chain_authors.get(chain) else { return false };
                let mut ends = self.vector.ends(chain).chain([(m.seq, m.entry)]);
                ends.any(|(seq, id)| left(chain, author, seq, id))
            })
    }

    /// (M2 F1) The absolute heads of a state with vector `v` (design note 2.2): the import's heads under it, then each
    /// chain's last stepped entry. `None` for a vector based on a state other than my last import, whose heads I don't
    /// hold.
    fn absolute_heads(&self, v: &Vector) -> Option<Vec<ChainHead>> {
        let mut heads: BTreeMap<ChainId, ChainHead> = match v.base() {
            None => BTreeMap::new(),
            Some(r) if self.import_root == Some(r) => self.import_chain_heads.iter().map(|h| (h.chain, *h)).collect(),
            Some(_) => return None,
        };
        for (chain, m) in v.chains() {
            let author = self.chain_authors.get(chain).copied().or_else(|| heads.get(chain).map(|h| h.author))?;
            heads.insert(*chain, ChainHead { chain: *chain, author, seq: m.seq, entry: m.entry });
        }
        Some(heads.into_values().collect())
    }

    /// (M2 F1) Record the live state's absolute heads at signature frame `at`, the frame it just stepped into, with its
    /// root there where one was taken of a canonical state.
    fn record_sig_heads(&mut self, at: Frame, root: Option<Hash>) {
        let Some(heads) = self.absolute_heads(&self.vector) else {
            // (Low 1) The old record at `at` goes too: the floor's fill would pair its heads with this step's root.
            self.sig_heads.remove(&at);
            self.sig_counts.unrecorded += 1;
            return;
        };
        let holes = self.sig_holes(at, &self.vector);
        let vector = Some(self.vector.clone());
        let part = root.and_then(|_| self.world.part());
        self.sig_heads.insert(at, SigState { holes, vector, part, ..SigState::new(heads, root) });
        self.trim_sig_heads();
    }

    /// (M2 F6 E, @engine-architect's row 5 window) The holes a signature record at `at` with vector `v` waits on: none
    /// above a lost change (nothing will fill its hole, and the line's root there is the truth), else `v`'s. Its
    /// signatures there read Desynced only while its heads name the others' set; after a long outage they lag the
    /// others' (late entries above the lost one wait too), so its pairs read only catching up, and pe-app's catch-up
    /// for a lost re-run repairs it (S1 finding 3, `Sim::catch_up_lost`). A head's seq names every seq below it, so
    /// heads over a hole would name a set the state doesn't hold, and a member that holds it would sign the same
    /// digest with another root (a false Desynced).
    fn sig_holes(&self, at: Frame, v: &Vector) -> Vec<Hole> {
        if self.rerun_lost.is_some_and(|l| l < at) {
            return Vec::new();
        }
        self.holes(v)
    }

    /// Of the frames that can't be stated any more, since it isn't known where things were then, only that is kept of their parts which can still
    /// be asked: who had what in range, and what lay there. Else three hundred frames each had a map of all places that were here. Once for each
    /// frame that is stated.
    fn lean_parts(&mut self) {
        use pe_seams::Passed;
        let now = self.frame.0 / self.sig_interval();
        if now == self.leaned {
            return;
        }
        self.leaned = now;
        let full = |s: &SigState| s.part.is_some() && !s.lean;
        let old: Vec<Frame> =
            self.sig_heads.iter().filter(|(f, s)| full(s) && self.forgot(**f)).map(|(f, _)| *f).collect();
        for f in old {
            let Some(s) = self.sig_heads.get_mut(&f) else { continue };
            s.lean = true;
            s.part = s.part.take().map(|p| p.for_looking_back().unwrap_or(p));
        }
    }

    /// (M2 F1) The newest [`SIG_HEADS_KEPT`] records stay, and what was signed below the oldest goes.
    fn trim_sig_heads(&mut self) {
        while self.sig_heads.len() > SIG_HEADS_KEPT {
            self.sig_heads.pop_first();
        }
        if let Some(&low) = self.sig_heads.keys().next() {
            self.sig_signed = self.sig_signed.split_off(&low);
        }
    }

    /// (M2 F1) The signature frames recorded at or below `through`, with the absolute heads of the state there (chain
    /// order), oldest first: what a frame signature's set digest is taken from ([`pe_seams::set_digest`]). The state at
    /// a frame has stepped the frames below it, so it holds the entries stamped below it and none stamped at it (design
    /// note 2.2, M1b).
    pub fn sig_heads(&self, through: Frame) -> impl Iterator<Item = (Frame, &[ChainHead])> {
        self.sig_heads.range(..=through).map(|(f, s)| (*f, s.heads.as_slice()))
    }

    /// (Regions, step 3d) What a statement of the state at `at` takes, where this copy stands now, its root just taken; `None`
    /// off the signature grid.
    pub(crate) fn part_now(&self, at: Frame) -> Option<Arc<dyn pe_seams::Part>> {
        at.0.is_multiple_of(self.sig_interval()).then(|| self.world.part()).flatten()
    }

    /// (M2 F1) The heads and set digest of the state recorded at signature frame `at` (@api-eng's second call for F5).
    pub fn heads_at(&self, at: Frame) -> Option<(&[ChainHead], Hash)> {
        self.sig_heads.get(&at).map(|s| (s.heads.as_slice(), s.digest))
    }

    /// (M2 F6 E, @engine-architect's condition on the forward) [`Self::module_hold`] in two parts: the first activation
    /// of a module this machine lacks that may still come (or one that came, whose replay hasn't landed: in
    /// `missing_from`, or after the floor passed its activation, `late_module_from`), and the first of one counted
    /// gone ([`Self::note_lacking_modules`]: its build here failed, or `T_module` passed with no build of it under way
    /// here), arrived since or not. A gone module counts as a lost change does ([`Self::first_unvouched`]): final
    /// reads and images stay below it, and signatures go on past it with this machine's own roots, so the split shows
    /// as Desynced, never a silent stall.
    fn module_holds(&self) -> (Option<Frame>, Option<Frame>) {
        let Some(runner) = self.runner.as_deref() else { return (None, None) };
        let (mut pending, mut gone) = (None::<Frame>, None::<Frame>);
        for (m, at) in self.modules_needed() {
            let slot = if self.module_gone.contains_key(&m) {
                if self.is_accepted(&m, at) {
                    continue;
                }
                &mut gone
            } else if !runner.holds(&m) || self.missing_from.contains_key(&m) {
                &mut pending
            } else {
                continue;
            };
            *slot = Some(slot.map_or(at, |s| s.min(at)));
        }
        // A module that came after the floor passed its activation holds until the re-run from there has ended.
        (([pending, self.late_module_from].into_iter().flatten().min()), gone)
    }

    /// (Regions) Whether this machine's world counts without what `module` did from `at` on ([`Replica::goes_on_without_them`]).
    fn is_accepted(&self, module: &Hash, at: Frame) -> bool {
        let went = || self.went_without.get(module).is_some_and(|until| at < *until);
        self.module_gone.contains_key(module) && (self.goes_on_without || went())
    }

    /// (Regions; `70-scripts-that-come-with-a-return.md`, 5a) From which frame on the world here lacks what a script did that this machine hasn't built, whether that may still come or not: every state from after that is
    /// without it. Nobody is told of one as if it were certain, and none is stated; all that the script didn't touch is right in it, so it is given on as a guess ([`Walks::give`]).
    pub(super) fn without_a_script_from(&self) -> Option<Frame> {
        let (pending, gone) = self.module_holds();
        [pending, gone].into_iter().flatten().min().filter(|_| self.world.in_parts())
    }

    /// The modules this machine's history needs, each with the first frame it runs in: those of the scripts the world
    /// has, and those the live line stepped without whose script was replaced or removed since. The state still rests on
    /// the frames between, which are wrong until they are stepped again with the module.
    fn modules_needed(&self) -> Vec<(Hash, Frame)> {
        let mut needed: Vec<(Hash, Frame)> =
            self.world.script_activations().into_iter().map(|(_, m, at)| (m, at)).collect();
        for (&m, &f) in &self.missing_from {
            if !needed.iter().any(|(x, _)| *x == m) {
                needed.push((m, f));
            }
        }
        needed
    }

    /// (M2 F6 E, @engine-architect's ruling on F5 row 1, part 1) The first frame the live line stepped without a module
    /// that may still come (lacking or arrived, not counted gone): the tail stays at or below it ([`Self::tail`]), so
    /// when the module comes its re-step from there finds a base and the entries it reads.
    fn module_tail_hold(&self) -> Option<Frame> {
        (self.missing_from.iter()).filter(|(m, _)| !self.module_gone.contains_key(*m)).map(|(_, f)| *f).min()
    }

    /// (Part 3) Each module counted gone here that has since arrived, with its first activation frame.
    fn late_gone_modules(&self) -> Vec<(Hash, Frame)> {
        let Some(runner) = self.runner.as_deref() else { return Vec::new() };
        (self.module_gone.iter()).filter(|(m, _)| runner.holds(m)).map(|(m, f)| (*m, *f)).collect()
    }

    /// (M2 F6 E) Notes the first frame each module an activation names was seen lacking here, for its `T_module`; one
    /// held again is forgotten. Then counts gone each lacking module whose build here failed, or whose `T_module` has
    /// passed with no build of it under way here (@engine-architect's ruling on F5 row 1, part 2: a slow build lags,
    /// never splits), from its activation; gone stays gone until an import ([`Self::module_gone`]).
    fn note_lacking_modules(&mut self) {
        let Some(runner) = self.runner.as_deref() else { return };
        let rows = self.modules_needed();
        let lacking: BTreeSet<Hash> = rows.iter().map(|(m, _)| *m).filter(|m| !runner.holds(m)).collect();
        self.module_lacking.retain(|m, _| lacking.contains(m));
        for m in &lacking {
            self.module_lacking.entry(*m).or_insert(self.frame);
        }
        // `T_module` over every module this machine lacks and may still get (the seam's `n` modules: one build of
        // 20 s each, as a build service takes them one after another), not each alone: a module queued behind
        // another's build would otherwise count gone while it waits its turn.
        let sources: BTreeMap<Hash, u64> = self.world.module_sources().into_iter().collect();
        let waiting: Vec<u64> = (lacking.iter())
            .filter(|m| !self.module_gone.contains_key(*m))
            .map(|m| sources.get(m).copied().unwrap_or(0))
            .collect();
        let wait = self.rate.frames(pe_seams::module_wait(&waiting, MODULE_W_FG));
        let mut gone = Vec::new();
        for (m, at) in rows {
            if !lacking.contains(&m) {
                continue;
            }
            let since = self.module_lacking.get(&m).copied().unwrap_or(self.frame);
            if runner.build_failed(&m) || (!runner.building(&m) && self.frame.0 >= since.0.saturating_add(wait)) {
                gone.push((m, at));
            }
        }
        for (m, at) in gone {
            let first = self.module_gone.entry(m).or_insert(at);
            *first = (*first).min(at);
        }
    }

    /// (M2 F1) The frame signatures due, at most `max` of them, oldest first (design note 2.3). `window_low`: the
    /// lowest frame of the on-loop rollback window, below which a rollback no longer changes a state; `horizon`: the
    /// source's h, below which a frame is settled. A recorded frame below the window is due:
    /// 1. if this member never signed it, or only the newest and the multiples of 10 x N when more than 10 such frames
    ///    are due at once (a member back from an outage; the rest count as covered where their root is recorded);
    /// 2. if its digest changed since (a re-run passed it), at a multiple of 10 x N;
    /// 3. if its digest changed since and it is settled, at every multiple of N, or only at multiples of 10 x N when
    ///    more than 10 such frames are due at once (a silent member's return).
    ///
    /// Its root is the one recorded with its heads: taken by the live step that recorded them, or by the re-run's copy
    /// that passed the frame. Where none was (a root owed under E3, or a previewed state), it is the owed keyframe's
    /// ([`Self::grid_root`]) when no preview reaches the frame, else [`Self::root_of_set`]'s re-step from an unflagged
    /// base: at most one of those per call, so the re-steps stay off the frame's critical path (@fable-reviewer's
    /// condition 3). A frame whose root can't be had is left for a later call: a later re-step through it records it
    /// again. With [`Self::with_sig_thread`] no root is taken here: a frame waits for its job's. What is returned counts
    /// as signed.
    pub fn sig_points(
        &mut self,
        window_low: Frame,
        horizon: Option<Frame>,
        max: usize,
        source: &dyn EntrySource,
    ) -> Vec<SigPoint> {
        self.sig_roots_poll();
        let n = self.sig_interval();
        let settled = |f: Frame| horizon.is_some_and(|h| f < h);
        // Signed, but the record's digest, or its root where it has one, is no longer what was signed.
        let differs = |signed: &BTreeMap<Frame, (Hash, Hash)>, f: &Frame, s: &SigState| {
            signed.get(f).is_some_and(|(d, r)| *d != s.digest || s.root.is_some_and(|x| x != *r))
        };
        let changed: BTreeSet<Frame> = (self.sig_heads.range(..window_low))
            .filter(|(f, s)| differs(&self.sig_signed, f, s))
            .map(|(f, _)| *f)
            .collect();
        let settled_changed: Vec<Frame> = changed.iter().copied().filter(|f| settled(*f)).collect();
        if settled_changed.len() > 10 {
            // More than 10 became due at once (a silent member's return): only the multiples of 10 x N are signed, and
            // the others count as covered, so they don't come due one by one after.
            for f in settled_changed.iter().filter(|f| !f.0.is_multiple_of(10 * n)) {
                // (@vdw-physics' L2) Only with the record's own root: none is signed with a root it never had.
                if let Some((digest, Some(root))) = self.sig_heads.get(f).map(|st| (st.digest, st.root)) {
                    self.sig_signed.insert(*f, (digest, root));
                }
            }
        }
        let changed: BTreeSet<Frame> = changed
            .into_iter()
            .filter(|f| self.sig_heads.get(f).is_some_and(|s| differs(&self.sig_signed, f, s)))
            .collect();
        // (M2 F6 E, @world-chunks; vote_holds' successor) No signature at or above a module activation this runner
        // doesn't hold yet: `replay_late_modules` replaces the root there once the module is built.
        // (M2 F6 E, @engine-architect's row 5 window; narrowed by M3 A8, 1c-1) Nor, at or above a late entry the live
        // line lacks, where the live line applies the same chain's later entries: its heads there name the late ones (a
        // head's seq implies every seq below it) while its root lacks them, and a member that has them signs the same
        // digest with another root (Desynced). Nor where it applied what the source has since taken out, or a fork's
        // other branch. The swap's passed records, or the live line's steps after it, record those frames again. A
        // record above the late entry that holds exactly the set its heads name ([`Self::exact`]: the late entry is past
        // its chain's head there) is signed: a member that has the entry signs another digest, so the pair reads
        // catching up, and two members that both wait for it compare. Nor at or above any pending change while one
        // of them shows in no state's heads ([`Self::full_hold`]). Not above a lost change (@engine-architect): nothing will bring it
        // in, so the live line's root there is the truth, and a Desynced from it, or pe-app's catch-up for a lost
        // re-run when its set lags the others' (S1 finding 3), starts the repair. A job that ends without a swap lifts
        // the hold.
        let late = self.pending_late_low();
        self.full_hold &= late.is_some();
        // Nor above a change of who is a member that my world lacks below its import.
        let lacked = self.lacked_members.first().copied().into_iter().chain(self.told_members).min();
        // Nor from where my world misses something of the one I came into (regions, step 2).
        let without = self.module_holds().0.into_iter().chain(self.without_a_script_from()).min();
        let held_from = [without, self.full_hold_from(), lacked, self.part_from];
        let held_from = held_from.into_iter().flatten().min();
        let window_low = held_from.map_or(window_low, |h| window_low.min(h));
        // A record over a hole the source hasn't declared void waits: the swap of the re-run that brings the entry in
        // records the frame again, or the source declares it void later. One standing past `T_join` counts once.
        // What it left out before it still does, as long as none came back.
        let back = source.places_back();
        let mut asked = match std::mem::take(&mut self.asked) {
            (of, asked) if of.is_some() && of == back => asked,
            _ => Asked::new(),
        };
        let mut unfilled = |s: &SigState| {
            let open = s.holes.iter().filter(|h| !h.filled(source, &self.let_be, &mut asked));
            open.cloned().collect::<Vec<Hole>>()
        };
        let open: BTreeMap<Frame, Vec<Hole>> = (self.sig_heads.range(..window_low))
            .map(|(f, s)| (*f, unfilled(s)))
            .filter(|(_, holes)| !holes.is_empty())
            .collect();
        if back.is_some() {
            asked.values_mut().for_each(SeenRuns::keep_what_held);
            self.asked = (back, asked);
        }
        // One at or above a pending late entry isn't stale: the re-run under way is what fills it.
        let settling = late.map_or(window_low, |l| window_low.min(l));
        let waiting: Vec<(Frame, Hole)> =
            open.range(..settling).flat_map(|(f, holes)| holes.iter().map(|h| (*f, h.clone()))).collect();
        self.note_stale_holes(&waiting, source);
        let mut due: Vec<Frame> = (self.sig_heads.range(..window_low))
            .filter(|(f, s)| !open.contains_key(*f) && !s.under_way())
            .filter(|(f, _)| {
                let tenth = f.0.is_multiple_of(10 * n);
                match self.sig_signed.get(f) {
                    None => true,
                    Some(_) if !changed.contains(f) => false,
                    Some(_) => tenth || settled(**f),
                }
            })
            .map(|(f, _)| *f)
            .collect();
        // Last, as it walks every chain: only the records otherwise due, oldest first, and none past the first that
        // fails. The records of one line extend each other, and what fails one fails every later one: a missing place,
        // an applied one now held, a broken link and a run's end off the path are all still there (@engine-architect).
        if let Some(l) = late {
            let failed = due
                .iter()
                .copied()
                .filter(|f| *f >= l)
                .find(|f| self.sig_heads.get(f).is_some_and(|s| !self.vouched(s, source)));
            due.retain(|f| failed.is_none_or(|x| *f < x));
        }
        // (S1, step 3 of @coordinator-opus's ruling on @engine-architect's and @fable-reviewer's shape) More than ten
        // first-time records owed at once (a member back from an outage): only the newest and the multiples of 10 x N
        // are signed, and the rest count as covered, as re-signs are above (only with the record's own root: none is
        // signed with a root it never had). The newest keeps the frame its pairs compare near the present. They still
        // go oldest first.
        let first_time: Vec<Frame> = due.iter().copied().filter(|f| !self.sig_signed.contains_key(f)).collect();
        if let Some(&newest) = first_time.last()
            && first_time.len() > 10
        {
            for f in first_time.iter().filter(|f| **f != newest && !f.0.is_multiple_of(10 * n)) {
                if let Some((digest, Some(root))) = self.sig_heads.get(f).map(|st| (st.digest, st.root)) {
                    self.sig_signed.insert(*f, (digest, root));
                }
            }
            let signed = &self.sig_signed;
            due.retain(|f| *f == newest || !first_time.contains(f) || !signed.contains_key(f));
        }
        let mut out = Vec::new();
        let mut restepped = false;
        for f in due {
            if out.len() >= max {
                break;
            }
            let Some(state) = self.sig_heads.get(&f) else { continue };
            let (heads, known, digest) = (state.heads.clone(), state.root, state.digest);
            let root = match known {
                Some(root) => root,
                None if restepped => continue,
                // Below the base no root of a set can be had any more: the record goes, counted, and holds no slot.
                None if f < self.base_frame() => {
                    self.sig_heads.remove(&f);
                    self.sig_counts.dropped += 1;
                    continue;
                }
                // The floor hasn't passed it: it takes its root then ([`sig_thread`]).
                None if self.sig_roots_on() => continue,
                None => {
                    restepped = true;
                    let owed = (!self.preview_at_or_below(f)).then(|| self.grid_root(f)).flatten();
                    match owed.map_or_else(|| self.root_of_set(f, &heads, source), Ok) {
                        Ok(root) => root,
                        Err(RootError::NotKept | RootError::Damaged) => {
                            self.sig_heads.remove(&f);
                            self.sig_counts.dropped += 1;
                            // (Low 2) The slot stays taken: a refusal can come after a whole re-step, and one call
                            // runs at most one. Removing the record already ends the block across calls.
                            continue;
                        }
                        Err(_) => continue,
                    }
                }
            };
            self.sig_signed.insert(f, (digest, root));
            out.push(SigPoint { frame: f, digest, root });
        }
        out
    }

    /// (M2 F1; @api-eng's first call, for F5's donor) The signature point of the newest state this replica keeps at or
    /// below `at_or_below`: a ring keyframe at or above the base frame, off the signature grid as often as not (kept
    /// states thin with age). Its heads are made absolute ([`Self::heads_of_kept`]), and its root is taken by
    /// [`Self::root_of_set`]. `None` where no such state is kept, its heads can't be made absolute, or its root can't
    /// be had. pe-agree signs it for the asker alone, outside the shared signatures.
    pub fn sig_point_at(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<(SigPoint, Vec<ChainHead>)> {
        let (k, vector) = self.newest_kept(at_or_below)?;
        let heads = self.absolute_heads(&vector)?;
        let root = self.root_of_set(k, &heads, source).ok()?;
        Some((SigPoint { frame: k, digest: digest_of(&heads), root }, heads))
    }

    /// (M2 F1) The newest kept state's frame at or below `at_or_below`, and its absolute heads.
    pub fn heads_of_kept(&self, at_or_below: Frame) -> Option<(Frame, Vec<ChainHead>)> {
        let (k, vector) = self.newest_kept(at_or_below)?;
        Some((k, self.absolute_heads(&vector)?))
    }

    /// (M2 F1) The newest state kept at or below `at_or_below` that a signature can root: a ring keyframe at or above
    /// the base frame (rooted by a set re-step).
    fn newest_kept(&self, at_or_below: Frame) -> Option<(Frame, Vector)> {
        let base = self.base_frame();
        (self.ring.at_or_before(at_or_below)).filter(|(k, _)| *k >= base).map(|(k, key)| (k, key.vector.clone()))
    }

    /// (F6's cut retirement, test support; @engine-architect's amendment) My root at `cut`: `Damaged` past where a
    /// re-run stopped short, the imported root at an import's own cut, else [`Self::root_of_set`] at its frame with
    /// its heads. The `root_at_cut` shim's body as it stood, so a row moved onto it asserts what it did before. No
    /// product path calls it, and none should: it is here for tests in this and other crates (hence `pub`, not
    /// `cfg(test)`); a product root is `Replica::root_at` at a signature frame.
    #[doc(hidden)]
    pub fn root_of_cut(&mut self, cut: &Cut, source: &dyn EntrySource) -> Result<Hash, RootError> {
        if self.stopped_short_of(cut.at.frame) {
            return Err(RootError::Damaged);
        }
        // After an import at the cut, my root there is the imported one.
        if let Some((_, root)) = self.imported.filter(|i| i.0 == cut.at) {
            return Ok(root);
        }
        self.root_of_set(cut.at.frame, &cut.heads, source)
    }

    /// (M2 F1; @fable-reviewer's A1 and the answer to F1b's question) My root of the state at `at` with exactly `heads`
    /// applied: the cut-root path a vote takes (the live root where the live history stepped exactly that set and took
    /// one there; else an owed keyframe or a re-step from an unflagged base, never a previewed live state), with each
    /// frame's entries selected by the heads ([`EntrySource::entries_at`] filtered by [`Cut::includes`]) rather than by
    /// a cut's ancestry. Scratch only: nothing is held, voted or kept as a live root.
    pub fn root_of_set(&mut self, at: Frame, heads: &[ChainHead], source: &dyn EntrySource) -> Result<Hash, RootError> {
        self.state_of_set(at, heads, source, true).map(|(root, _)| root)
    }

    /// [`Self::root_of_set`], with the state re-stepped (scratch: neither held nor kept here), or, with `reuse`, the
    /// live root where the live history stepped exactly the set (no state then).
    fn state_of_set(
        &mut self,
        at: Frame,
        heads: &[ChainHead],
        source: &dyn EntrySource,
        reuse: bool,
    ) -> Result<SetState<W::Saved>, RootError> {
        if at > self.frame {
            return Err(RootError::NotYetSimulated);
        }
        if self.imported.is_some_and(|i| at < i.0.frame) {
            return Err(RootError::NotKept);
        }
        let at_ref = CutRef { line: pe_seams::LineId::origin(), height: u64::MAX, frame: at };
        let cut = Cut { at: at_ref, heads: heads.to_vec() };
        let set = SetSource(source);
        // Right after another history came in, the ring begins at the swap's frame, above the base: at the base itself only
        // the first state is kept, and no key lies at or below it.
        let starts: Vec<Start> = if at < self.base_frame() || !reuse && self.ring.at_or_before(at).is_none() {
            // (M2 F6 E) Below the time floor, where every signed frame is (a donor's `hold_at`): a re-step from the
            // kept states at or below `at`, newest first. One whose set below its frame isn't this one's fails the
            // check below, and the next older one is tried (@engine-architect: a donor never serves a state re-stepped
            // from a wrong base).
            // (@engine-architect) A base whose vector isn't the source's set below its frame is passed over before any
            // re-step.
            // Nor one whose entries the source let go: there is nothing to step it with.
            let kept: Vec<Frame> = (self.kept_keys(at).into_iter())
                .filter(|(k, _)| *k == at || source.keeps(*k))
                .filter(|(k, key)| self.set_at(*k, source).is_some_and(|set| self.has_all(*k, &key.vector, &set)))
                .map(|(k, _)| k)
                .take(BASE_TRIES)
                .collect();
            if kept.is_empty() {
                return Err(RootError::NotKept);
            }
            kept.into_iter()
                .map(|k| if self.ring.get(k).is_some() { Start::Ring(k) } else { Start::Derived(k) })
                .collect()
        } else {
            let from = self.first_difference(&cut, &set).unwrap_or(at);
            if reuse
                && from == at
                && self.config.reuse_live
                && !self.preview_at_or_below(at)
                && let Some(&root) = self.live.get(&at)
            {
                return Ok((root, None));
            }
            vec![self.start_for(from, at).ok_or(RootError::Damaged)?]
        };
        let mut want = heads.to_vec();
        want.sort();
        let mut last = Err(RootError::Damaged);
        for start in starts {
            // (M4) A vote's or finalize's re-step leaves its records in the scratch for `rebase_on_floor`: this one
            // runs between them and puts everything back as it found it.
            let kept = (
                std::mem::take(&mut self.scratch_records),
                std::mem::take(&mut self.scratch_checks),
                std::mem::take(&mut self.scratch_events),
                std::mem::take(&mut self.scratch_acts),
                std::mem::take(&mut self.scratch_hits),
                self.scratch,
            );
            let result = self.state_at_cut(&cut, start, &set);
            (
                self.scratch_records,
                self.scratch_checks,
                self.scratch_events,
                self.scratch_acts,
                self.scratch_hits,
                self.scratch,
            ) = kept;
            let (root, held) = match result {
                Ok(done) => done,
                Err(e) => {
                    last = Err(e);
                    continue;
                }
            };
            // (L2) The state re-stepped must hold exactly the set asked for: a set that differs below the base isn't
            // seen by `first_difference`, nor by a kept state's rules below the floor.
            let got = self.absolute_heads(&held.vector).map(|mut h| {
                h.sort();
                h
            });
            if got.as_ref() != Some(&want) {
                self.sig_counts.wrong_set += 1;
                last = Err(RootError::Damaged);
                continue;
            }
            return Ok((root, Some(held)));
        }
        last
    }

    /// (M2 F5, F6 E) A donor's image imported at the signed frame `c`, checked against the signed root `root`
    /// (S2's [`Replica::import_signed`]): `import` patched onto an empty world (no state of mine is kept at a signed
    /// frame to patch onto), a physics world built from its image for the imported world's
    /// settings, and its root at `c` checked against `root`. `RootMismatch` is the donor's fault; every other error
    /// is local, and an error changes nothing. On success a new history starts at `c`, wherever my floor was (a
    /// signed frame is below the signer's time floor, so a repair's always is below mine): the live line is the
    /// import's state at `c`, the time floor is `c`, and `advance` steps on from there, publishing again once it
    /// passes the newest frame it had reached, as after a rollback (the cut path's replay goes with F6). The same
    /// import again (its cut, root and heads) answers its root. One at the same cut and root with other heads (the same
    /// state reached by another entry set: a protocol entry that writes nothing, say) is imported afresh, so the heads
    /// every later signature and lacked read build on are its own (the full review's core finding 4: a repair's cut
    /// always has the fixed signed height, so two at one frame had equal cuts, and the second kept the first's heads).
    pub fn import_signed(
        &mut self,
        c: Frame,
        root: Hash,
        mut import: CutImport,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        import.cut.at.frame = c;
        import.target_root = root;
        let cut = import.cut.clone();
        if self.holds_import(&cut, root) {
            return Ok(root);
        }
        let patched = self.world.import(&self.world.empty(), &import)?;
        // The new physics world is built for the imported world's settings, never from mine (world-model.md 6.6;
        // @coordinator-opus): its gravity, and its origin below. A world runs at one rate, so another rate than mine
        // is a fault to report, never one to adopt.
        let live = self.world.save();
        self.world.restore(&patched);
        let settings = self.world.settings();
        let physics = if settings.rate == self.rate {
            physics_config(self.config.physics, &settings, self.rate)
                .ok()
                .and_then(|config| match &import.physics {
                    Some(image) => restored(config, &image.bytes, image.global),
                    None => PhysicsWorld::new(config).ok(),
                })
                .ok_or(ImportError::PhysicsCheck)
        } else {
            Err(ImportError::RateMismatch { world: settings.rate, mine: self.rate })
        };
        let physics = match physics {
            Ok(physics) => physics,
            Err(e) => {
                self.world.restore(&live);
                return Err(e);
            }
        };
        // The patched state's root in the new physics world; the live state comes back unless it is the target.
        let old = std::mem::replace(&mut self.physics, physics);
        let old_origin = std::mem::replace(&mut self.origin, settings.origin);
        let stale = self.stale_rows;
        let got = self.take_root_at(c);
        let saved = (got == Some(root))
            .then(|| (self.physics.save_transfer(), self.physics.save_image(), self.physics.physics_hash()));
        let Some((Ok(transfer), Ok(image), Ok(global))) = saved else {
            self.world.restore(&live);
            self.physics = old;
            self.origin = old_origin;
            self.stale_rows = stale;
            return Err(match got {
                // A failed physics read: no root to check against the signed one.
                None => ImportError::PhysicsCheck,
                Some(got) if got == root => ImportError::PhysicsCheck,
                Some(got) => ImportError::RootMismatch { got },
            });
        };
        let image = whole_key(image, &self.physics);
        let transfer = Bytes::from(transfer.to_bytes());
        let held = Held::new(c, self.world.save(), Vector::based_on(root), transfer, Hash(global), self.epoch + 1);
        self.start_from_import(&cut, root, image, Some(held), source);
        Ok(root)
    }

    /// Whether the live history is already this import's: its cut, root and heads.
    fn holds_import(&self, cut: &Cut, root: Hash) -> bool {
        self.imported.is_some_and(|i| i.0 == cut.at && i.1 == root) && same_heads(&self.import_chain_heads, &cut.heads)
    }

    /// (Isolation Invariance, step 18) [`Self::import_signed`] with the world put together and checked beside this thread,
    /// where jobs have threads: `Pending` until it is ready, then only taken over, as a swap's is. A joining player's
    /// machine asks for it, and one that jumps ahead while it plays.
    fn import_beside(
        &mut self,
        c: Frame,
        root: Hash,
        mut import: CutImport,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let Some(aside) = self.aside.filter(|_| self.rerun_thread.is_some()) else {
            return self.import_signed(c, root, import, source);
        };
        import.cut.at.frame = c;
        import.target_root = root;
        if self.holds_import(&import.cut, root) {
            return Ok(root);
        }
        let same =
            |r: &ImportRun<_>| r.cut.at.frame == c && r.root == root && same_heads(&r.cut.heads, &import.cut.heads);
        if self.import_run.as_ref().is_some_and(same) {
            return self.import_ready(c, root, source);
        }
        let (cut, cell) = (import.cut.clone(), Arc::new(ImportCell::default()));
        (aside.import)(self, c, root, import, cell.clone());
        let old = self.import_run.replace(ImportRun { cut, root, cell, unasked: 0 });
        self.free_beside(old.map(Old::Import));
        Err(ImportError::Pending)
    }

    /// ([`Replica::import_again`]) The import [`Self::import_beside`] has under way, taken over once it is ready.
    fn import_ready(&mut self, c: Frame, root: Hash, source: &dyn EntrySource) -> Result<Hash, ImportError> {
        let Some(run) = self.import_run.as_mut().filter(|r| r.cut.at.frame == c && r.root == root) else {
            return Err(ImportError::NotKept);
        };
        run.unasked = 0;
        let making = still_making(&run.cell);
        let made = run.cell.lock().unwrap_or_else(|e| e.into_inner()).take();
        if made.is_none() && making {
            return Err(ImportError::Pending);
        }
        let ImportRun { cut, .. } = self.import_run.take().expect("the one just read");
        // Neither an answer nor a thread: it couldn't start, or it panicked.
        let ImportMade { world, handed } = made.unwrap_or(Err(ImportError::PhysicsCheck))?;
        self.go_on_from(&cut, root, &world, handed, source)?;
        Ok(root)
    }

    /// The live world goes on from `world`, the state of `cut`'s set at its frame, whose root there is `root`, with the physics
    /// `handed` over: a new history starts there.
    fn go_on_from(
        &mut self,
        cut: &Cut,
        root: Hash,
        world: &W::Saved,
        handed: Handed,
        source: &dyn EntrySource,
    ) -> Result<(), ImportError> {
        let c = cut.at.frame;
        if !self.handed_checks(&handed, c, root) {
            return Err(ImportError::PhysicsCheck);
        }
        let Handed { mut physics, key, transfer, global, passes, tree } = handed;
        self.passes.go_on_from(passes);
        physics.take_place_of(&mut self.physics);
        let old = std::mem::replace(&mut self.physics, physics);
        aside_drop(self, old);
        self.world.restore(world);
        self.origin = self.world.settings().origin;
        self.stale_rows = None;
        self.last_global = Some(global);
        self.taken = Some(Taken { frame: c, root, global });
        let (vector, epoch) = (Vector::based_on(root), self.epoch + 1);
        let (tree, by_group) = (tree.into(), Some(key.clone()));
        let world = world.clone();
        let held = transfer.map(|transfer| Held { frame: c, world, vector, transfer, global, epoch, tree, by_group });
        self.start_from_import(cut, root, key, held, source);
        Ok(())
    }

    /// ([`Replica::start_over`]) The live state becomes the start of a new history, as an import's does
    /// ([`Self::start_from_import`]), with heads that name what it lacks as in it. Raising the heads alone wouldn't do: the
    /// states before were stepped without those actions, and a re-run from one of them would step some of them after all, or
    /// find no state with the set it needs. So none from before is left to re-run from.
    ///
    /// The state is the newest cut frame's no late pose's preview wrote: whoever starts from it is handed that frame's body
    /// rows, and everyone else's are a cut's ([`Self::hold_at`]). Its root, transfer and image go over the whole world, once, as
    /// a swap's do.
    pub fn start_over(&mut self, source: &dyn EntrySource) -> Result<pe_seams::StartedOver, StartOverRefused> {
        let later = |why| StartOverRefused { why, later: true };
        let never = |why| StartOverRefused { why, later: false };
        // It is for whoever asks for the world whole, and what stands still where nobody is can't be given so.
        if self.world.in_parts() {
            return Err(never("everybody has a part of this world, and nobody is given all of it"));
        }
        // What isn't here yet would be named as gone, and given on as that.
        if self.part_from.is_some() {
            return Err(later("the rest of this world is still on its way"));
        }
        // `import_at`, not `imported`: that one is cleared once the floor has passed the import, seconds after it.
        if self.import_at.is_none() {
            return Err(never("this world has had its whole history since the domain began"));
        }
        match self.lacking() {
            None => return Err(never("this world lacks nothing")),
            Some(_) if self.module_holds().1.is_some() => return Err(never("a script's code is missing")),
            Some(_) => {}
        }
        if self.rerun.is_some()
            || self.history.is_some()
            || self.import_run.is_some()
            || self.deferred.is_some()
            || self.pending_late_low().is_some()
        {
            return Err(later("a re-run is under way"));
        }
        if self.world.predicted_from().is_some() {
            return Err(later("this player's own code isn't settled yet"));
        }
        let floor = self.rollback_floor();
        let newest = self.ring.newest_at_or_before(self.frame).take_while(|(k, _)| *k >= floor);
        let own = newest.into_iter().find(|(k, key)| self.is_cut_frame(*k) && !key.set && !self.replaced_at(*k));
        let Some((c, key)) = own else {
            return Err(later("no state of its own to start from yet"));
        };
        let Some(mut heads) = self.absolute_heads(&key.vector) else {
            return Err(never("its actions can't be named"));
        };
        // The actions it lacks below `c`, by chain: the last one is the chain's new head. From `c` up they are stepped.
        let read =
            |h: &ChainHead| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() };
        let reads: Vec<pe_seams::ChainRead> = heads.iter().map(read).collect();
        let past = source.entries_past_from(&reads, c).ok_or(never("its actions can't be named"))?;
        let mut last: BTreeMap<(ChainId, MemberKey), (u64, Frame)> = BTreeMap::new();
        for (author, chain, seq, stamp) in past {
            // Below the floor nothing brings it in: no re-run is due, and one reported together with an action from below my
            // import isn't in `lacked`, as a report names the lowest alone.
            if stamp >= floor {
                // An ordinary late action: the next advance steps it, or a re-run brings it in.
                return Err(later("a late action still has to go in"));
            }
            let top = last.entry((chain, author)).or_insert((seq, stamp));
            *top = (*top).max((seq, stamp));
        }
        let mut without = Vec::new();
        for ((chain, author), (seq, stamp)) in last {
            // By its place in the chain, not by what is at its frame: most of what a world lacks is from before its own start,
            // and no source keeps the frames there.
            let id = match source.path_id(&chain, &author, seq) {
                pe_seams::PathAt::Entry(id) => Some(id),
                pe_seams::PathAt::Unknown => entries_kept(source, stamp, &self.spill_reads)
                    .and_then(|es| Some(es.iter().find(|e| e.entry.chain == chain && e.entry.seq == seq)?.id())),
                _ => None,
            };
            let entry = id.ok_or(never("the last action it lacks can't be named any more"))?;
            let head = ChainHead { chain, author, seq, entry };
            let had = match heads.iter_mut().find(|h| h.chain == chain) {
                Some(h) => std::mem::replace(h, head).seq,
                None => {
                    heads.push(head);
                    0
                }
            };
            without.push((had, head));
        }
        heads.sort_by_key(|h| h.chain);
        self.cancel_hold();
        if self.roll_back(c) != Some(c) {
            return Err(never("its state couldn't be restored"));
        }
        let root = self.take_root_at(c).ok_or(never("its physics can't be read"))?;
        let saved = (self.physics.save_transfer(), self.physics.save_image(), self.physics.physics_hash());
        let (Ok(transfer), Ok(image), Ok(global)) = saved else {
            return Err(never("its physics can't be read"));
        };
        let image = whole_key(image, &self.physics);
        let transfer = Bytes::from(transfer.to_bytes());
        let held = Held::new(c, self.world.save(), Vector::based_on(root), transfer, Hash(global), self.epoch + 1);
        let cut =
            Cut { at: CutRef { line: pe_seams::LineId::origin(), height: u64::MAX, frame: c }, heads: heads.clone() };
        // What was played and shown until now was this history's: none of it is taken back.
        let (played, acts) = (self.retract.len(), self.acts_retract.len());
        self.start_from_import(&cut, root, image, Some(held), source);
        self.retract.truncate(played);
        self.acts_retract.truncate(acts);
        self.told_members = None;
        debug_assert!(self.lacking().is_none(), "nothing is lacked any more");
        Ok(pe_seams::StartedOver { frame: c, root, heads, without })
    }

    /// The live world and physics are the import's at `cut`, whose root is `root`: a new history starts there. `held` is
    /// that state for who asks for it, in the epoch that starts here, if it can be had whole ([`transfer_of`]).
    fn start_from_import(
        &mut self,
        cut: &Cut,
        root: Hash,
        image: Arc<Keyframe>,
        held: Option<Held<W::Saved>>,
        source: &dyn EntrySource,
    ) {
        let c = cut.at.frame;
        // The live history starts again at `c`. What my replaced history held from `c` up is gone, its outcomes
        // included: entries there that I never applied report none.
        self.frame = c;
        // (M2 F6, replica.md 14.2) An import starts a new history: the time floor goes to its frame.
        self.time_floor = c;
        (self.set_from, self.previewed_low) = (None, None);
        self.body_targets.clear();
        self.reached = self.reached.max(c);
        self.vector = Vector::based_on(root).with_came(self.cells.arrivals.came_before(c));
        if let Some(active) = self.reach_restore()
            && let Some(o) = self.reach.as_deref_mut()
        {
            o.imported(c, active);
        }
        RowsFrom::note(&mut self.world, (c, &image), true);
        let key = Key {
            world: self.world.save(),
            vector: self.vector.clone(),
            image: image.clone(),
            stale: None,
            set: false,
        };
        let (ring, first) = (std::mem::take(&mut self.ring), self.first.replace((c, key.clone())));
        self.cells.laid = None;
        let (derived, states) = (std::mem::take(&mut self.derived), std::mem::take(&mut self.rerun_states));
        self.free_beside(Some(Old::Line(ring, first, derived, states)));
        self.notes_from = c;
        // (Outcomes floor) The history below `c` isn't this member's to tell, and above it the import's line tells
        // afresh: the floor starts there.
        self.outcomes_floor = c;
        self.cancel_rerun();
        // A whole world, but for a portion's first ([`portions`]), which says so afterwards.
        (self.part_from, self.portions) = (None, None);
        // My own states are the import's from here on, not those a history couldn't be patched onto.
        self.own_base_refused = false;
        (self.fold, self.fold_marks) = (None, BTreeMap::new());
        (self.set_cursor, self.set_marks, self.set_stuck) = (None, BTreeMap::new(), false);
        self.reported_tail = None;
        self.derived_bytes = 0;
        self.ring.insert(c, key);
        self.ring.pin([c]);
        self.end_previewed_ids();
        self.forget_after(c);
        // (Spread notes, @neon-reviewer's Medium) Swap records still queued are the replaced history's: below `c`
        // nothing is this member's to tell any more (`notes_from`), and above it the import's line steps again. None is
        // noted, and the views' final frame waits for none of them.
        self.notes.clear();
        self.outcomes.prune_log(None);
        self.live.clear();
        self.live.insert(c, root);
        self.stepped.retain(|f, _| *f < c);
        // A new physics world: the states held from before keep their records and transfers for exports, but none of
        // their images is restored again. The live entry log starts over at `c`: the history below it isn't this
        // world's.
        self.epoch += 1;
        self.play.imported();
        self.dropped_tail.clear();
        if let Some(log) = self.entry_log.as_mut() {
            *log = LiveEntryLog::default();
            self.entry_log_from = c;
        }
        if let Some(log) = self.root_log.as_mut() {
            *log = crate::rootlog::RootLog::default();
        }
        if let Some(log) = self.phys_log.as_mut() {
            *log = crate::physlog::PhysLog::default();
            self.phys_log_from = c;
        }
        self.lineage += 1;
        self.held.extend(held.map(|h| (root, h)));
        // Below `c`, the imported history replaced mine: what the views carried there is retracted (Low 3).
        let kept = self.played.split_off(&c);
        let replaced = std::mem::replace(&mut self.played, kept);
        self.retract.extend(replaced.into_values().flatten());
        self.fx = self.fx.split_off(&c);
        self.fx_stepped = self.fx_stepped.split_off(&c);
        let kept = self.acts_played.split_off(&c);
        let replaced = std::mem::replace(&mut self.acts_played, kept);
        self.acts_retract.extend(replaced.into_values().flatten());
        self.acts = self.acts.split_off(&c);
        self.acts_stepped = self.acts_stepped.split_off(&c);
        // The unpublished hits there were the replaced history's: the importer never steps those frames again. Nor
        // does a later view cover them: only the frames it steps from here on, which set the mark again.
        self.hits = self.hits.split_off(&c);
        self.hits_low = self.hits.keys().next().copied();
        // Below `c` no history of mine is left to judge my checks by (3.4).
        let kept = self.checks.split_off(&c);
        let gone = std::mem::replace(&mut self.checks, kept);
        self.interactions.unjudged += gone.values().map(|c| c.len() as u64).sum::<u64>();
        self.imported = Some((cut.at, root));
        // What was checked of the entry log on disk was for the replaced history's floor (H2).
        self.spill_checked_to = Frame(0);
        // Row B: what this import holds, by chain; the entries it lacked before are held now if the set includes them.
        (self.import_at, self.began_at) = (Some(c), Some(c));
        // Only a newcomer waits for what is still coming ([`Self::go_over`]).
        self.loads = None;
        (self.had_settled, self.telling.settled) = (None, None);
        self.began = Began::Otherwise;
        self.lacked_let.clear();
        self.let_be.clear();
        (self.stale_open, self.stale_seen) = Default::default();
        self.began_lacking = false;
        self.asked = Default::default();
        self.kept_line = None;
        self.reset_swap_kept();
        self.import_heads = cut.heads.iter().map(|h| (h.chain, h.seq)).collect();
        self.import_chain_heads = cut.heads.clone();
        self.reset_lacked_read();
        self.import_root = Some(root);
        // (L1) Every record was the replaced history's: the live step records the frames above `c` again, and a
        // signature frame at `c` is the import's own state there.
        self.sig_heads.clear();
        self.ends_from_import();
        if c.0.is_multiple_of(self.sig_interval()) {
            let part = self.world.part();
            self.sig_heads.insert(c, SigState { part, ..SigState::new(cut.heads.clone(), Some(root)) });
        }
        // (@engine-architect's L2) What it doesn't hold but is stamped at or past its frame, I step live after it.
        let heads = &self.import_heads;
        self.lacked.retain(|(ch, seq, stamp)| *stamp < c && heads.get(ch).is_none_or(|h| *seq > *h));
        // And what it lacks among the entries that reached this machine before it, read by chain (S2 v1.29).
        if let Some(past) = source.entries_past(&cut.heads, c) {
            self.lacked.extend(past);
        }
        self.read_lacked_members(source);
        // The imported state was stepped by its sources with every module: nothing of mine below it is left.
        self.missing_from.clear();
        self.module_gone.clear();
        self.went_without.clear();
        self.late_module_from = None;
        self.publish();
    }

    /// (M2 A4; S2's [`Replica::rerun_from_signed`]) A history fetch's image at the signed frame `g`, signed root `root`,
    /// made the base of a re-run job: the job's own thread builds the image's state and checks its root (nothing of
    /// it on this thread, @engine-architect), then steps it from `g` with the source's entries, fed from the advance
    /// after the check, and swaps it in near the present as a new history based at `g` ([`Self::install`]). The job
    /// replaces any job running, pending or queued as a follow-up: its base is below their changes, and it reads every
    /// entry from `g`. `Ok(root)` once the job is under way (checked or not: [`RerunStatus::history`]); `Err` when
    /// none can start (no re-runs here, or, with jobs on this thread, the check refused at once).
    pub fn rerun_from_signed(
        &mut self,
        g: Frame,
        root: Hash,
        import: CutImport,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        self.start_history_run(g, root, import, None, source)
    }

    /// (Isolation Invariance, step 18; S2's [`Replica::rerun_onto_own`]) [`Self::rerun_from_signed`], its `import` holding only what
    /// differs from [`Replica::pull_base`]'s state, which it is patched onto.
    pub fn rerun_onto_own(
        &mut self,
        g: Frame,
        root: Hash,
        mut import: CutImport,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let Some(own) = self.own_base_onto(g, &mut import) else {
            self.own_base_refused = true;
            return Err(ImportError::NotKept);
        };
        self.start_history_run(g, root, import, Some(own), source)
    }

    fn start_history_run(
        &mut self,
        g: Frame,
        root: Hash,
        mut import: CutImport,
        onto: Option<Onto<W::Saved>>,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        import.cut.at.frame = g;
        import.target_root = root;
        let set = (import.cut.at, import.cut.heads.clone());
        self.run_history(g, root, set, HistoryBase::Import(import, onto), source)
    }

    /// Starts the job that steps `base`, the world at `g` whose root there is `root`, up to the present and puts it in the live
    /// world's place. `at` and `heads`: the signed set it holds.
    fn run_history(
        &mut self,
        g: Frame,
        root: Hash,
        (at, heads): (CutRef, Vec<ChainHead>),
        base: HistoryBase<W::Saved>,
        source: &dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let onto_own = matches!(&base, HistoryBase::Import(_, Some(_)));
        let (Some(start), Some(aside)) = (self.history_seed, self.aside) else { return Err(ImportError::NotKept) };
        // The member's old base: the driver re-bases agreement to `g` only once the job is checked.
        let gap_top = source.kept_from().max(g);
        // A job under way, waiting or queued covers less than this one: it goes, kept to put back if this one ends
        // without its swap. A running one is counted, never done (@api-eng).
        self.reruns.history_superseded += u64::from(self.rerun.is_some());
        // (M2 F6) A recheck alone's job or pending start carries no entry: nothing to put back, and the recheck ends
        // failed.
        let alone = self.recheck_only;
        self.abandon_recheck();
        if alone {
            self.rerun_pending = None;
        }
        let running = (self.rerun.is_some() && !alone).then_some(self.rerun_low);
        let superseded = [running, self.rerun_pending, self.rerun_followup].into_iter().flatten().min();
        let lost = self.rerun_lost;
        self.history = None;
        self.drop_rerun();
        self.swap_wait = None;
        self.followup_start = false;
        self.rerun_pending = None;
        self.rerun_followup = None;
        self.rerun_lost = None;
        let cell = Arc::new(HistoryCell::default());
        let stack = self.runner.as_deref().and_then(|r| r.stack_size());
        let seed = match base {
            HistoryBase::Import(import, onto) => start(self, g, root, import, onto, cell.clone()),
            HistoryBase::Portion(base) => (aside.portion_seed)(self, g, base, cell.clone()),
        };
        let job = seed.and_then(|seed| match self.rerun_thread {
            Some(on_start) => crate::rerun::ThreadedJob::spawn(seed, g, on_start, stack).ok().map(|j| {
                self.reruns.history_threaded += 1;
                Box::new(j.with_reaper(self.reaper.clone())) as Box<dyn Job>
            }),
            None => seed(None),
        });
        let job = job.map(|j| match self.rerun_wrap {
            Some(wrap) => wrap(j),
            None => j,
        });
        let Some(mut job) = job else {
            self.own_base_refused |= onto_own;
            self.put_back_superseded(superseded, lost);
            if cell.mismatch.load(Ordering::SeqCst) {
                self.history_refused(onto_own);
                let got = cell.got.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(Hash::ZERO);
                return Err(ImportError::RootMismatch { got });
            }
            self.reruns.history_failed += 1;
            return Err(ImportError::NotKept);
        };
        job.set_swap_within(self.swap_within);
        let floor = self.floor_frame();
        job.set_swap_floor(if self.swap_at_floor { Frame(floor.0.saturating_sub(1)) } else { floor });
        self.rerun = Some(job);
        self.catchup.clear();
        self.catchup_stalled = false;
        self.catchup_counted = false;
        self.catchup_restarts = 0;
        self.rerun_since = None;
        self.rerun_fed = g;
        self.rerun_base = g;
        self.rerun_base_vector = Vector::based_on(root);
        self.cut_vectors.clear();
        self.rerun_wanted.clear();
        self.rerun_late = true;
        self.rerun_low = g;
        self.job_for_places = false;
        self.reruns.started += 1;
        self.reruns.history_started += 1;
        self.history_diff = None;
        if self.diff_pin.as_ref().is_none_or(|(at, _)| *at != g) {
            self.pin_diff_base(g);
        }
        self.history = Some(HistoryRun {
            base: g,
            superseded,
            lost,
            at,
            root,
            heads,
            onto_own,
            cell,
            open: false,
            gap_top,
            waiting: None,
            waited_h: None,
        });
        Ok(root)
    }

    /// S2's [`Replica::history_is_taken`]. Agreement goes on from where it was until the world is live, so h can stand below the
    /// source's kept start all the while: a member that hadn't settled for longer than its memory reaches back waited
    /// for h, frame by frame, and h for the swap.
    pub fn history_is_taken(&mut self) {
        if let Some(h) = &mut self.history {
            h.gap_top = h.base;
            h.waiting = None;
        }
    }

    /// (M2 A4; S2's [`Replica::cancel_history`]) The history fetch's job, if one runs, ends without its swap: the live
    /// line as it is, the job counted in `RerunCounts::history_cancelled`. The late changes it had superseded go back
    /// pending (@engine-architect's M1).
    pub fn cancel_history(&mut self) {
        let Some(h) = self.history.take() else { return };
        self.release_diff_pin(h.base);
        self.reruns.history_cancelled += u64::from(self.rerun.is_some());
        self.drop_rerun();
        self.swap_wait = None;
        self.followup_start = false;
        self.rerun_pending = None;
        self.rerun_followup = None;
        self.put_back_superseded(h.superseded, h.lost);
    }

    /// (M2 A4, @engine-architect's M1) The late changes a history job superseded, back where they were: the lowest
    /// pending again (its job starts as any, or counts its no-base), and the lowest lost one lost again.
    fn put_back_superseded(&mut self, superseded: Option<Frame>, lost: Option<Frame>) {
        if let Some(f) = superseded {
            self.rerun_pending = Some(self.rerun_pending.map_or(f, |p| p.min(f)));
            self.rerun_late = true;
        }
        if let Some(l) = lost {
            self.lose_rerun(l);
        }
    }

    /// (M2 F5; S2's [`Replica::hold_at`]) A donor's state to serve a joiner from: the newest at or below `at_or_below`
    /// and below [`Self::image_bound`]'s bound, a held root's or a ring keyframe's at or above the base frame, whose set
    /// lacks no entry I hold stamped below its frame ([`EntrySource::entries_past`]: a joiner taking it would hold an
    /// entry below its base at once, @fable-reviewer). That passes over a cut's held state that left out an entry I
    /// applied since, and a keyframe of the line a standing swap replaced. A keyframe's state is re-stepped with exactly
    /// its set ([`Self::root_of_set`]'s path) and held, so its parts serve while the serve that names it stands
    /// ([`Replica::set_served`]; released after it ends, as any root is). Its heads are made absolute. `None` when no
    /// such state is kept, or none of them can be had. At most [`HOLD_TRIES`] states are looked at. A state held here and
    /// not yet named by a serve is released by the next `hold_at` or `set_served` ([`Self::release_images`]): the driver
    /// serves each ask before it takes the next one, or the earlier one's root is no longer held (refused `NotHeld`).
    ///
    /// Only a cut frame's state is served (replica.md 14.2). A root writes the bodies' speeds of its own frame into their
    /// rows, and everyone else's hold the last cut's until the next one: a script that read them on a machine that took
    /// a state from between two cuts would go another way there.
    pub fn hold_at(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<(Frame, Hash, Vec<ChainHead>)> {
        match self.hold_within(at_or_below, None, source) {
            HoldAt::Held(f, root, heads) => Some((f, root, heads)),
            _ => None,
        }
    }

    /// (M2 F6 E, fix (a): @engine-architect's rulings on a joiner's image below its `Admit`) [`Self::hold_at`] within
    /// `at_least..=at_or_below`: no state below `at_least` is served, the near-ask re-step's and a fallback's
    /// included. With a lower bound, `HoldAt::NotYet` estimates the wait for the first grid frame in range or
    /// for a swap blocking all candidates to clear. Inline, as [`Self::hold_at`].
    pub fn hold_within(&mut self, at_or_below: Frame, at_least: Option<Frame>, source: &dyn EntrySource) -> HoldAt {
        self.cancel_hold();
        self.release_images();
        if let Some(held) = self.hold_over_late(at_or_below, at_least, source) {
            return held;
        }
        // (S2 v1.37) No swapped hold here: it is re-stepped only on the hold thread (fable's 3), so without one a join
        // ask inside a replaced span waits for T's release, as before.
        let (candidates, ..) = match self.hold_candidates(at_or_below, at_least, false, false, source) {
            Ok(found) => found,
            Err(answer) => return answer,
        };
        let found = candidates
            .into_iter()
            .take(HOLD_TRIES)
            .find_map(|(f, held, vector)| self.try_hold(f, held, vector, source));
        found.map_or(HoldAt::Nothing, |(f, root, heads)| HoldAt::Held(f, root, heads))
    }

    /// (EA's and DR's Medium) A job that ended with no state: a swapped hold's swap-wait `NotYet`, unless a copy-root
    /// mismatch came since it started (a determinism break: `Nothing`, so the joiner turns to another donor); else
    /// `Nothing`.
    fn hold_failed(&self, on_fail: Option<(HoldAt, u64)>) -> HoldAt {
        match on_fail {
            Some((answer, at)) if self.swapped_checks.mismatches.load(Ordering::Relaxed) == at => answer,
            _ => HoldAt::Nothing,
        }
    }

    /// A hold job's state, held to serve ([`Self::hold_done`]), with a swapped hold counted (`Some(checked)`).
    fn hold_out(
        &mut self,
        g: Frame,
        out: HoldOut<W::Saved>,
        heads: Vec<ChainHead>,
        swapped: Option<bool>,
    ) -> (Frame, Hash, Vec<ChainHead>) {
        if let Some(checked) = swapped {
            self.swapped_holds += 1;
            self.swapped_unchecked += u64::from(!checked);
            self.swapped_live += u64::from(!out.copy);
            self.swapped_frames_max = self.swapped_frames_max.max(g.0.saturating_sub(out.from.0));
            self.swapped_ns_max = self.swapped_ns_max.max(out.ns);
        }
        let held = Held {
            frame: g,
            world: out.world,
            vector: out.vector,
            transfer: out.transfer,
            global: out.global,
            epoch: self.epoch,
            tree: out.tree.into(),
            by_group: out.by_group,
        };
        if self.held_here(&out.root).is_none() {
            self.held.insert(out.root, held);
        }
        self.image_held.insert(out.root);
        (g, out.root, heads)
    }

    /// [`Self::hold_at`]'s candidates, newest first (a held root first where both are at one frame: no re-step), with
    /// the near-ask frame when one was added: the newest grid frame at or below the bound, where no kept state is. None
    /// below `at_least`. `Err` with the answer when there can be none: `Nothing` with no bound, `NotYet` while the
    /// newest grid frame is under `at_least` or a swap excludes all otherwise available frames. (S2 v1.37) And the
    /// swapped hold's frame when one was added: a join ask's grid frame inside a standing swap's replaced span, where a
    /// base for [`Self::hold_seed`]'s swapped re-step exists, with `swapped_ok` (the hold thread runs it); with the
    /// answer should it fail, the swap-wait `NotYet` the ask had without it (EA's and DR's Medium).
    #[allow(clippy::type_complexity)]
    fn hold_candidates(
        &mut self,
        at_or_below: Frame,
        at_least: Option<Frame>,
        strict: bool,
        swapped_ok: bool,
        source: &dyn EntrySource,
    ) -> Result<(Vec<(Frame, Option<Hash>, Vector)>, Option<Frame>, Option<(Frame, Option<HoldAt>)>), HoldAt> {
        let every = self.config.cut_every.max(1);
        let least = at_least.unwrap_or(Frame(0));
        // With no frame at all (what my world lacks starts at frame 0, as during a history job from there), an ask with an
        // `at_least` is still answered below: what I lack comes in, so it's no final refusal.
        let bound = match self.image_bound(at_or_below) {
            Some(bound) => bound,
            None if least > Frame(0) => Frame(0),
            None => return Err(HoldAt::Nothing),
        };
        // From the horizon on an action of somebody else's may still be on its way here. Whoever began with a state without
        // it would lack it for good: a joiner has nothing from before its world to step it with. Its own actions can't be missing,
        // and until it has a world it holds the horizon itself.
        // A member who takes another world for its own has a log, and gets what comes late like anybody else: it wants the newest.
        let bound = match at_least.and_then(|f| source.horizon_for_joiner(f)).filter(|h| *h < bound) {
            None => bound,
            Some(h) if h.0 / every * every >= least.0 => h,
            Some(h) => {
                let first = least.0.div_ceil(every).saturating_mul(every);
                let waited = self.frame.0.saturating_sub(first);
                if first <= bound.0 && waited < self.rate.frames(WHOLE_WITHIN) {
                    let most = self.rate.frames(WHOLE_WITHIN) - waited;
                    return Err(HoldAt::NotYet { retry_after_frames: (first - h.0).clamp(1, most) });
                }
                // Somebody is silent: the join goes on without them, and what comes of theirs is a late action.
                bound
            }
        };
        // (design-reviewer's M1) `NotYet` first: it needs only the bound and `at_least`, not the set's fold, so an ask
        // the donor can't serve yet never waits for the set cursor.
        if bound.0 / every * every < least.0 {
            // Not yet: the line's bound reaches the first grid frame at or above `at_least` this many frames on. An
            // `at_least` from a peer's message is never trusted to fit: with no grid frame at or above it below
            // `u64::MAX`, no state can ever be served, so `Nothing` (@neon-reviewer's High 1: a crafted stamp near
            // `u64::MAX` overflowed here).
            let first = least.0.div_ceil(every).checked_mul(every).ok_or(HoldAt::Nothing)?;
            // (S1, tier 2 run 49638189118) Unless an entry my world lacks, or a lost re-run, holds the bound below
            // that frame: then it doesn't move with the present, and no estimate exists (`Lacking`).
            if let Some((from, why)) = self.lacking().filter(|(from, _)| from.0 <= first) {
                return Err(HoldAt::Lacking { from, why });
            }
            return Err(HoldAt::NotYet { retry_after_frames: first.saturating_sub(bound.0).max(1) });
        }
        // Only a join can have its whole window blocked by a swap. A bound before the donor's
        // import stays unavailable even if the swap clears. The time floor must pass T strictly.
        let swap_wait = self.rerun_floor().filter(|_| {
            at_least.is_some() && self.replaced_at(bound) && self.imported.is_none_or(|i| bound >= i.0.frame)
        });
        let retry = |t: Frame| {
            let Some(next) = (t.0 / every * every).checked_add(every) else { return HoldAt::Nothing };
            let release = next.saturating_add(self.on_loop_window(source));
            HoldAt::NotYet { retry_after_frames: release.saturating_sub(self.frame.0).max(1) }
        };
        // (S2 v1.37, the stuck-donor join) A join ask whose grid frame lies in the span is re-stepped there from a
        // swapped-in copy's state (below), and waits for T's release only when no base for that can be had.
        let g_span = Frame(bound.0 / every * every);
        let span_ask = swapped_ok && at_least.is_some() && g_span >= least && self.replaced_at(g_span);
        let waited = swap_wait.filter(|_| self.replaced_at(least));
        if let Some(t) = waited
            && !span_ask
        {
            return Err(retry(t));
        }
        // (@engine-architect's and design-reviewer's Medium) A swapped hold that can't start, or whose job ends with no
        // state other than for a copy-root mismatch, answers the swap-wait, never `Nothing` (a final refusal): the
        // swapped hold only adds holds. From `swap_wait` itself, not only `waited` (their Low): a swapped candidate means
        // the span covers the bound, so the swap stands, and an ask whose `least` lies just below the late entry (the
        // end check's `g < least` case) waits too. At worst a pre-(B) `Nothing` becomes a wait, never the reverse.
        let on_fail = swap_wait.map(retry);
        // (@engine-architect: strict) No long fold on the donor's tick: until the set cursor has passed the bound,
        // `Pending`, and the ask is taken again once it has.
        if strict && !self.set_ready(bound) {
            return Err(HoldAt::Pending);
        }
        // Between a standing swap's lowest late entry and its frame the keys and held states are the replaced line's
        // (@neon-reviewer's 1; @engine-architect's ruling on row 2: only there, [`Self::replaced_at`]).
        let (epoch, base) = (self.epoch, self.base_frame());
        // The candidates: each held root (`Some(root)`) and ring keyframe (`None`) at or below the bound.
        // Of cut frames alone ([`Self::hold_at`]).
        let mut candidates: Vec<(Frame, Option<Hash>, Vector)> = (self.held.iter())
            .filter(|(_, h)| h.epoch == epoch && h.frame <= bound && !self.replaced_at(h.frame))
            .filter(|(_, h)| self.is_cut_frame(h.frame))
            // One of the line before another history came in is still held while it is being served: nobody else is given it, even
            // where both lines have the same actions (@chunks-reviewer).
            .filter(|(_, h)| h.vector.base() == self.import_root)
            .map(|(root, h)| (h.frame, Some(*root), h.vector.clone()))
            .collect();
        let mut at = Some(bound);
        while let Some(f) = at
            && let Some((k, key)) = self.ring.at_or_before(f).filter(|(k, _)| *k >= base)
        {
            if self.is_cut_frame(k) && !self.replaced_at(k) {
                candidates.push((k, None, key.vector.clone()));
            }
            at = k.0.checked_sub(1).map(Frame);
        }
        // (M2 F6 E) Below the floor, where every signed frame is: the kept states there.
        if let Some(below) = base.0.checked_sub(1).map(|b| Frame(b).min(bound)) {
            let kept = self.kept_keys(below).into_iter();
            let kept = kept.filter(|(k, _)| self.is_cut_frame(*k) && !self.replaced_at(*k));
            candidates.extend(kept.map(|(k, key)| (k, None, key.vector.clone())));
        }
        // (M2 F6 E, @engine-architect) Served near the ask: where no kept state is at the newest grid frame at or below
        // the bound (the ring thins with age, and derived states are one per slot), that frame re-stepped with the
        // source's set there from the newest kept state below it, rather than a state far below the ask. That grid frame
        // is the newest one outside every replaced interval: one that falls in an interval walks down below its late
        // entry, and on (@fable-reviewer's Low on intervals v1).
        let mut g = Some(Frame(bound.0 / every * every));
        while let Some((a, _)) = g.and_then(|x| self.replaced_interval(x)) {
            g = a.0.checked_sub(1).map(|t| Frame(t / every * every));
        }
        let mut near = None;
        if let Some(g) = g
            && !self.replaced_at(g)
            && !candidates.iter().any(|(f, ..)| *f >= g)
            && let Some(set) = self.set_at(g, source)
        {
            candidates.push((g, None, set));
            near = Some(g);
        }
        let mut swapped = None;
        if span_ask
            && !candidates.iter().any(|(f, ..)| *f >= g_span)
            && let Some(set) = self.set_at(g_span, source)
            && self.swapped_base(g_span, source)
        {
            candidates.push((g_span, None, set));
            swapped = Some((g_span, on_fail));
        }
        // Nothing whose following entries may be gone: whoever takes a state asks for every entry from there on. The
        // first state stays here for this machine's own last resort however old it is, long after the source let the
        // entries above it go. A player given it asked everyone for them, nobody had them, and their world stood still
        // from there. The log is kept from the tail or the kept window's start, whichever is lower; for a player away it
        // can reach further back, but only until they are back. And on a nearly full drive it can start above both.
        let window = Frame(self.frame.0.saturating_sub(self.config.kept.window));
        let low = least.max(self.horizon.map_or(Frame(0), |_| self.tail().min(window)));
        candidates.retain(|(f, ..)| *f >= low && source.keeps(*f));
        // Admission can precede the late entry but miss the last safe grid frame: no state in that narrow interval is a
        // cut's, so the ask waits for the swap.
        if let Some(t) = swap_wait
            && candidates.is_empty()
            && (waited.is_some() || g.is_some_and(|grid| grid < least))
        {
            return Err(retry(t));
        }
        // Just too old: the oldest state I vouch for, my tail, lies a little above the ask. An ask with a lower bound is made
        // again for a newer frame, while the tail stays where it is for a slot ([`KeptPolicy`]), so a later one fits. It
        // happens right after a swap, which leaves only the copy's newest states, about a second of them, and an ask is
        // about that old. Not where something my world lacks holds the bound: that doesn't move with the present.
        if candidates.is_empty() && at_least.is_some() && bound == at_or_below && self.horizon.is_some() {
            let tail = self.tail();
            if tail > bound && tail.0 - bound.0 < self.config.kept.every {
                let fits = tail.0.div_ceil(every).saturating_mul(every);
                return Err(HoldAt::NotYet { retry_after_frames: fits - bound.0 });
            }
        }
        candidates.sort_by_key(|(f, held, _)| std::cmp::Reverse((*f, held.is_some())));
        Ok((candidates, near, swapped))
    }

    /// (M3 A8, 1c-1) The newest of [`Self::over_late_candidates`] that can be held: asked first, as the late entry would
    /// hold every ask below it for as long as its re-run runs. It needs no set of the source's, so it never waits for
    /// the set cursor. `None`: the ask is answered as without it, with an older state or a wait, never refused for this
    /// (@engine-architect).
    fn hold_over_late(
        &mut self,
        at_or_below: Frame,
        at_least: Option<Frame>,
        source: &dyn EntrySource,
    ) -> Option<HoldAt> {
        if !SERVE_OVER_LATE {
            return None;
        }
        let over = self.over_late_candidates(at_or_below, at_least, source);
        let found = over.into_iter().find_map(|(f, held, vector)| self.try_hold(f, held, vector, source));
        found.map(|(f, root, heads)| HoldAt::Held(f, root, heads))
    }

    /// (M3 A8, 1c-1) The live line's states above a pending late entry, newest first, at most
    /// [`HOLD_TRIES`]: each a keyframe whose state is exactly the set its heads name ([`Self::exact`]), so the image
    /// says what it leaves out, and whoever takes it notes that as lacked. Empty with nothing pending, with a pending
    /// change of this replica's own, with a late entry less than [`OVER_LATE_S`] back, or where the other terms of [`Self::image_bound`] (an entry my world lacks, a lost
    /// re-run, a module, my own preview) hold the bound at or below the late entry: those say nothing in the heads.
    fn over_late_candidates(
        &self,
        at_or_below: Frame,
        at_least: Option<Frame>,
        source: &dyn EntrySource,
    ) -> Vec<(Frame, Option<Hash>, Vector)> {
        let far = u64::from(self.rate.hz()).saturating_mul(OVER_LATE_S);
        let long = |late: &Frame| !self.full_hold && self.frame.0.saturating_sub(late.0) >= far;
        let Some(late) = self.pending_late_low().filter(long) else { return Vec::new() };
        let (pending, gone) = self.module_holds();
        let lacked = self.lacked.iter().map(|(_, _, stamp)| *stamp).chain(self.told_members).min();
        let other =
            [pending, gone, self.unvouched_preview_from(), self.open_loss(), lacked].into_iter().flatten().min();
        let bound = at_or_below.min(self.frame).min(other.map_or(self.frame, |f| Frame(f.0.saturating_sub(1))));
        let low = late.max(self.base_frame()).max(at_least.unwrap_or(Frame(0)));
        let mut found = Vec::new();
        let mut at = Some(bound);
        while found.len() < HOLD_TRIES
            && let Some(f) = at
            && let Some((k, key)) = self.ring.at_or_before(f).filter(|(k, _)| *k > late && *k >= low)
        {
            let served = self.is_cut_frame(k) && !self.replaced_at(k) && !key.set && source.keeps(k);
            if served && self.exact(&key.vector, source) {
                found.push((k, None, key.vector.clone()));
            }
            at = k.0.checked_sub(1).map(Frame);
        }
        found
    }

    /// (S2 v1.37) Whether [`Self::hold_seed`] has a base for a swapped hold at `g`: a swapped-in copy's saved state at
    /// or below `g`, or a live kept state at or below it outside the span, whose vector is the set's below its frame.
    /// Whether the source still keeps the entries from there up is the seed's to find.
    fn swapped_base(&self, g: Frame, source: &dyn EntrySource) -> bool {
        let fits = |k: Frame, v: &Vector| self.set_at(k, source).is_some_and(|set| self.has_all(k, v, &set));
        // As `hold_seed` takes them (fable's Low 2): any copy state that fits, else a live one below the span.
        self.rerun_states.range(..=g).any(|(k, s)| fits(*k, &s.vector))
            || (self.kept_keys(g).into_iter())
                .filter(|(k, _)| *k < g && !self.replaced_at(*k))
                .take(BASE_TRIES)
                .any(|(k, key)| fits(k, &key.vector))
    }

    /// (M2 F6 E, @engine-architect's ruling on row 2; intervals, the shallow-deferral ticket) Whether the kept and held
    /// states at `f` are a standing swap's replaced line's: `f` lies in one swap's `[low + 1, T)` (a late entry stamped
    /// `low` changes no state at or below it; every frame below T with no late entry noted). Those go with their
    /// interval ([`Self::prune_replaced`]), so they are never served; a state between two intervals was stepped by the
    /// live line after the earlier swap and is at or below the later one's late entry, and one at or above T is the
    /// live line's.
    fn replaced_at(&self, f: Frame) -> bool {
        self.replaced_interval(f).is_some()
    }

    /// The replaced interval `[a, b)` holding `f`, if any.
    fn replaced_interval(&self, f: Frame) -> Option<(Frame, Frame)> {
        let i = self.replaced.partition_point(|(_, b)| *b <= f);
        self.replaced.get(i).copied().filter(|(a, _)| *a <= f)
    }

    /// The frames the replaced intervals span, `a..=b` ([`RerunStatus::replaced`]): from the lowest interval's first
    /// frame to the newest one's last. The hull, not each interval: a frame between two of them may be served. `None`
    /// with none standing.
    fn replaced_span(&self) -> Option<(Frame, Frame)> {
        let (a, _) = *self.replaced.first()?;
        let (_, b) = *self.replaced.last()?;
        Some((a, Frame(b.0.checked_sub(1)?)))
    }

    /// A swap installed with its late entries from `low` (`u64::MAX`: none noted) and its frame `t`: its replaced
    /// interval `[low + 1, t)` goes in. An earlier interval above `t` (a back-to-back swap parked lower) is cut at `t`:
    /// the install dropped the ring's keys above it, and the live line's keys there are made from now on.
    fn note_replaced(&mut self, low: Frame, t: Frame) {
        for (_, b) in &mut self.replaced {
            *b = (*b).min(t);
        }
        let a = if low == Frame(u64::MAX) { Frame(0) } else { Frame(low.0.saturating_add(1)) };
        self.replaced.push((a, t));
        self.replaced.retain(|(a, b)| a < b);
        self.replaced.sort_unstable();
        let mut merged: Vec<(Frame, Frame)> = Vec::with_capacity(self.replaced.len());
        for (a, b) in self.replaced.drain(..) {
            match merged.last_mut() {
                Some((_, end)) if a <= *end => *end = (*end).max(b),
                _ => merged.push((a, b)),
            }
        }
        self.replaced = merged;
    }

    /// The floor moved to `at`: each replaced interval whose T is below it, with no job reaching below that T (none
    /// running, pending or following up from under it), goes with the ring's keys in it. No on-loop rollback reaches
    /// it then, and no job needs its keys, so none of them is served, derived or taken as the settled state after
    /// this (@design-reviewer's constraint: a key is excluded exactly as long as its interval stands). Nor while the
    /// ring pins a key in it (the floor's base, `pin_floor`, when the newest key at or below the floor is a replaced
    /// one): `drop_range` keeps pinned keys, so the interval stays until the pin has left it (@engine-architect's
    /// Medium), and the key is never current meanwhile.
    fn prune_replaced(&mut self, at: Frame) {
        let running = self.rerun.is_some().then(|| self.job_low());
        let lows = [running, self.rerun_pending, self.rerun_followup];
        let needed = |t: Frame| lows.iter().flatten().any(|low| *low < t);
        let pinned = self.ring.pinned();
        let mut kept = Vec::with_capacity(self.replaced.len());
        for (a, b) in std::mem::take(&mut self.replaced) {
            if b < at && !needed(b) && !pinned.iter().any(|p| (a..b).contains(p)) {
                self.ring.drop_range(a, b);
            } else {
                kept.push((a, b));
            }
        }
        self.replaced = kept;
    }

    /// Whether [`Self::hold_at`]'s candidate at `f` passes the checks a served state must, and its heads then.
    fn hold_checked(
        &self,
        f: Frame,
        held: Option<Hash>,
        vector: &Vector,
        source: &dyn EntrySource,
    ) -> Option<Vec<ChainHead>> {
        // (M3 A8, 1c-1) Above a pending late entry the live line isn't the source's set, and its heads say so: it is
        // served as the smaller set it is, exactly ([`Self::over_late_candidates`]).
        if held.is_none() && self.pending_late_low().is_some_and(|late| f > late) {
            return self.exact(vector, source).then(|| self.absolute_heads(vector)).flatten();
        }
        // (M2 F6 E, @engine-architect) A kept state's vector must be the source's set below its frame: a key whose
        // vector misstates its set would serve a state under the wrong heads. Held roots were checked when held.
        if held.is_none() && self.set_at(f, source).is_none_or(|set| set != *vector) {
            return None;
        }
        let heads = self.absolute_heads(vector)?;
        if source.entries_past(&heads, f).is_some_and(|past| !past.is_empty()) {
            return None;
        }
        Some(heads)
    }

    /// One of [`Self::hold_at`]'s candidates, held if it passes: a held root as it is, else its state re-stepped with
    /// exactly its set ([`Self::state_of_set`]).
    fn try_hold(
        &mut self,
        f: Frame,
        held: Option<Hash>,
        vector: Vector,
        source: &dyn EntrySource,
    ) -> Option<(Frame, Hash, Vec<ChainHead>)> {
        let heads = self.hold_checked(f, held, &vector, source)?;
        if let Some(root) = held {
            return Some((f, root, heads));
        }
        let Ok((root, Some(state))) = self.state_of_set(f, &heads, source, false) else { return None };
        if self.held_here(&root).is_none() {
            self.held.insert(root, state);
            self.image_held.insert(root);
        }
        Some((f, root, heads))
    }

    /// (M2 F6 E, @engine-architect's ruling on the donor's hitch) [`Self::hold_at`] with the near-ask re-step on a
    /// thread of its own ([`Self::with_hold_thread`]): an ask below the time floor, where the ring is sparse, is
    /// re-stepped there from copies of its bases and the set's entries, made here, so nothing the live line does while
    /// it runs changes what it steps. So is every other state that isn't held yet: a kept one takes no step, but its
    /// root, its transfer and its tree each go over the whole world. A held root answers at once. `Pending` until
    /// [`Self::hold_done`] gives the job's answer. Without the thread, [`Self::hold_at`] itself.
    pub fn hold_at_async(&mut self, at_or_below: Frame, at_least: Option<Frame>, source: &dyn EntrySource) -> HoldAt {
        if self.hold_thread.is_none() {
            return self.hold_within(at_or_below, at_least, source);
        }
        self.cancel_hold();
        self.release_images();
        let mismatches = self.swapped_checks.mismatches.load(Ordering::Relaxed);
        if SERVE_OVER_LATE {
            // Should none of them be had after all, the ask is to come again: never refused for this (1c-1).
            let over = self.over_late_candidates(at_or_below, at_least, source);
            let again = HoldAt::NotYet { retry_after_frames: u64::from(self.rate.hz()) };
            if let Some(answer) = self.hold_first(over, [None, None], Some((again, mismatches)), source) {
                if let Some(job) = self.hold_job.as_mut() {
                    job.ordinary = Some((at_or_below, at_least));
                }
                return answer;
            }
        }
        self.hold_ordinary(at_or_below, at_least, None, source)
    }

    /// [`Self::hold_at_async`] without the states over a pending late entry. `otherwise`: what is answered, by
    /// [`Self::hold_failed`]'s rule, where there is nothing to hold.
    fn hold_ordinary(
        &mut self,
        at_or_below: Frame,
        at_least: Option<Frame>,
        otherwise: Option<(HoldAt, u64)>,
        source: &dyn EntrySource,
    ) -> HoldAt {
        let mismatches = self.swapped_checks.mismatches.load(Ordering::Relaxed);
        let (candidates, near, swapped) = match self.hold_candidates(at_or_below, at_least, true, true, source) {
            Ok(found) => found,
            Err(HoldAt::Pending) => {
                self.hold_wait = Some((at_or_below, at_least));
                return HoldAt::Pending;
            }
            Err(HoldAt::Nothing) => return self.hold_failed(otherwise),
            Err(answer) => return answer,
        };
        let near = near.filter(|g| *g < self.base_frame());
        let (swapped, on_fail) = swapped.map_or((None, None), |(g, answer)| (Some(g), answer));
        let on_fail = on_fail.map(|answer| (answer, mismatches)).or(otherwise);
        self.hold_first(candidates, [near, swapped], on_fail.clone(), source)
            .unwrap_or_else(|| self.hold_failed(on_fail))
    }

    /// The first of `candidates` that can be had, at most [`HOLD_TRIES`] of them: a held root answers at once, and any
    /// other state is put together on the hold's thread, from the state kept at its frame ([`Self::kept_seed`]) or a
    /// re-step to it ([`Self::hold_seed`]), with the candidates after it as the job's fallback. `stepped`: the
    /// near-ask frame below the floor and a swapped hold's, which are never stepped on this thread. Any other with no
    /// makings, or no thread to be had, is held here ([`Self::try_hold`]). `None` when none of them can be had.
    fn hold_first(
        &mut self,
        candidates: Vec<(Frame, Option<Hash>, Vector)>,
        stepped: [Option<Frame>; 2],
        on_fail: Option<(HoldAt, u64)>,
        source: &dyn EntrySource,
    ) -> Option<HoldAt> {
        let mut rest = candidates.into_iter().take(HOLD_TRIES);
        while let Some((f, held, vector)) = rest.next() {
            if held.is_none()
                && let Some((on_start, spawn)) = self.hold_thread
            {
                let swapped =
                    (stepped[1] == Some(f)).then(|| self.rerun_passed.get(&f).is_some_and(|(v, _)| *v == vector));
                let Some(heads) = self.hold_checked(f, held, &vector, source) else { continue };
                // The candidates after it are checked only should every base fail (@engine-architect). A swapped hold's
                // are outside the span: the live line's own states (fable's Low 3).
                if let Some(Ok((handle, out, stop))) = spawn(self, f, &heads, vector.clone(), source, on_start) {
                    let (epoch, fallback) = (self.epoch, rest.collect());
                    let ordinary = None;
                    self.hold_job = Some(HoldJob {
                        target: f,
                        swapped,
                        on_fail,
                        heads,
                        epoch,
                        fallback,
                        ordinary,
                        out,
                        stop,
                        handle,
                    });
                    return Some(HoldAt::Pending);
                }
                if stepped.contains(&Some(f)) {
                    continue;
                }
            }
            if let Some((f, root, heads)) = self.try_hold(f, held, vector, source) {
                return Some(HoldAt::Held(f, root, heads));
            }
        }
        None
    }

    /// (Fault bundles) The newest state [`Self::hold_at`] would find at or below `at_or_below`, as makings for another
    /// thread: what this one does is copy a kept state's pointers, and neither a hold in progress nor what is held is
    /// touched. Without the hold thread's setting ([`Self::with_hold_thread`]) the state is made here first.
    pub fn state_makings(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<StateMakings> {
        let mut candidates = self.over_late_candidates(at_or_below, None, source);
        candidates.extend(self.hold_candidates(at_or_below, None, false, false, source).map_or(Vec::new(), |c| c.0));
        for (f, held, vector) in candidates.into_iter().take(HOLD_TRIES) {
            let Some(heads) = self.hold_checked(f, held, &vector, source) else { continue };
            if let Some(make) = self.make_state {
                // A held root whose tree isn't built yet is passed over for the state kept at its frame.
                if let Some(h) = held.and_then(|root| self.held_here(&root)).filter(|h| h.tree.get().is_some()) {
                    let made = self.made_state(h);
                    return Some(StateMakings { frame: f, heads, make: Box::new(move || Some(made)) });
                }
                if let Some(make) = make(self, f, &heads, vector, source) {
                    return Some(StateMakings { frame: f, heads, make });
                }
                continue;
            }
            if let Some((f, root, heads)) = self.try_hold(f, held, vector, source)
                && let Some(h) = self.held_here(&root)
            {
                let made = self.made_state(h);
                return Some(StateMakings { frame: f, heads, make: Box::new(move || Some(made)) });
            }
        }
        None
    }

    /// A held state's parts, shared.
    fn made_state(&self, h: &Held<W::Saved>) -> MadeState {
        let tree = self.held_tree(h);
        let physics = PhysicsImage { domain: self.domain, frame: h.frame, global: h.global, bytes: h.transfer.clone() };
        MadeState { tree, physics }
    }

    /// The makings of the state kept at `f` itself, which needs no step, only its root taken: `None` where none is kept
    /// that stepped exactly `set`, or where it is a replaced line's or a preview's.
    fn kept_seed(&self, f: Frame, set: &Vector) -> Option<HoldSeed<W>>
    where
        W: Clone,
    {
        if self.replaced_at(f) || self.preview_at_or_below(f) {
            return None;
        }
        let first = self.first.as_ref().filter(|(k, _)| *k == f).map(|(_, key)| key);
        let key = self.ring.get(f).or_else(|| self.derived.get(&f)).or(first);
        let key = key.filter(|key| !key.set && self.has_all(f, &key.vector, set))?;
        let base = CopyFrom {
            arrivals: self.cells.arrivals.held_from(f),
            laid: self.cells.laid,
            telling: Default::default(),
            spare: self.spare.clone(),
            logs: self.logs_on(),
            notes: self.diary.is_some(),
            world: self.world.clone(),
            config: self.config.clone(),
            saved: key.world.clone(),
            physics: SeedPhysics::Key(key.image.clone(), Arc::new(self.physics.registry_snapshot())),
            frame: f,
            stale: None,
            vector: key.vector.clone(),
            // It takes no step.
            runner: None,
            #[cfg(test)]
            fault: None,
        };
        let (bases, set) = (vec![base], set.clone());
        Some(HoldSeed { bases, entries: BTreeMap::new(), target: f, set, expect: None, checks: None })
    }

    /// The makings of a re-step to `g` with the set `heads` names (its vector `set`), copied in: each base below `g`
    /// that is the set's below its own frame (newest first, at most [`BASE_TRIES`]) with the live runner's fork, and
    /// the set's entries for every frame from the lowest base up. `None` with no base, or a frame not kept.
    ///
    /// (S2 v1.37, a swapped hold; coordinator's ruling on the stuck-donor join, fable's conditions) With `g` inside a
    /// standing swap's replaced span, the kept states there are the replaced line's, so the bases are first the
    /// swapped-in copies' own saved states at or below `g` (`rerun_states`, newest first, each with its copy's own
    /// registry), then the live line's kept states below the span (@engine-architect): each only where its vector is
    /// the set's below its frame, the kept-state check. A state is its set's whichever line saved it. The entries go
    /// down from `g` as far as they are kept, and bases below that are left out. The copy's own root at `g`, where it
    /// passed `g` with this set (`rerun_passed`), is the job's self-check.
    fn hold_seed(&self, g: Frame, heads: &[ChainHead], set: Vector, source: &dyn EntrySource) -> Option<HoldSeed<W>>
    where
        W: Clone,
    {
        if let Some(kept) = self.kept_seed(g, &set) {
            return Some(kept);
        }
        let runner_fork = || match self.runner.as_deref() {
            Some(live) => match live.fork_runner() {
                Some(fork) => Some(Some(fork)),
                None if !self.world.scripted() => Some(None),
                None => None,
            },
            None => Some(None),
        };
        let registry = Arc::new(self.physics.registry_snapshot());
        let swapped = self.replaced_at(g);
        let mut bases = Vec::new();
        if swapped {
            for (&k, state) in self.rerun_states.range(..=g).rev() {
                if bases.len() >= BASE_TRIES {
                    break;
                }
                if self.set_at(k, source).is_none_or(|v| !self.has_all(k, &state.vector, &v)) {
                    continue;
                }
                bases.push(CopyFrom {
                    arrivals: self.cells.arrivals.held_from(k),
                    laid: self.cells.laid,
                    telling: Default::default(),
                    spare: self.spare.clone(),
                    logs: self.logs_on(),
                    notes: self.diary.is_some(),
                    world: self.world.clone(),
                    config: self.config.clone(),
                    saved: state.world.clone(),
                    physics: SeedPhysics::Copy(state.image.clone(), state.registry.clone()),
                    frame: k,
                    stale: None,
                    vector: state.vector.clone(),
                    runner: runner_fork()?,
                    #[cfg(test)]
                    fault: None,
                });
            }
        }
        // (design-reviewer's Low 2) A swapped hold takes the live line's states below the span only with no copy state
        // fitting: its entries reach down to the lowest base, read here on the live thread.
        let live_bases = !swapped || bases.is_empty();
        for (k, key) in self.kept_keys(g) {
            if !live_bases || bases.len() >= BASE_TRIES || k >= g || (swapped && self.replaced_at(k)) {
                continue;
            }
            if !source.keeps(k) || self.set_at(k, source).is_none_or(|v| !self.has_all(k, &key.vector, &v)) {
                continue;
            }
            bases.push(CopyFrom {
                arrivals: self.cells.arrivals.held_from(k),
                laid: self.cells.laid,
                telling: Default::default(),
                spare: self.spare.clone(),
                logs: self.logs_on(),
                notes: self.diary.is_some(),
                world: self.world.clone(),
                config: self.config.clone(),
                saved: key.world.clone(),
                physics: SeedPhysics::Key(key.image.clone(), registry.clone()),
                frame: k,
                stale: key.stale,
                vector: key.vector.clone(),
                runner: runner_fork()?,
                #[cfg(test)]
                fault: None,
            });
        }
        let low = bases.iter().map(|b| b.frame).min()?;
        let cut =
            Cut { at: CutRef { line: pe_seams::LineId::origin(), height: u64::MAX, frame: g }, heads: heads.to_vec() };
        let set_source = SetSource(source);
        let mut entries = BTreeMap::new();
        if swapped {
            // A live state far below the span may lie below what the source still keeps: its base goes, not the job.
            let mut reach = g;
            for f in (low.0..g.0).rev().map(Frame) {
                let Some(v) = set_source.entries_of_set(&cut, f) else { break };
                entries.insert(f, v);
                reach = f;
            }
            bases.retain(|b| b.frame >= reach);
            if bases.is_empty() {
                self.swapped_checks.no_entries.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        } else {
            for f in (low.0..g.0).map(Frame) {
                entries.insert(f, set_source.entries_of_set(&cut, f)?);
            }
        }
        let expect =
            (self.rerun_passed.get(&g).filter(|(v, _)| swapped && self.has_all(g, v, &set))).map(|(_, root)| *root);
        let checks = swapped.then(|| self.swapped_checks.clone());
        Some(HoldSeed { bases, entries, target: g, set, expect, checks })
    }

    /// (M2 F6 E) The answer of a pending [`Self::hold_at_async`]: `None` while it runs, or with none pending; else what
    /// an inline ask would have answered: `HoldAt::Held` (the state, held to serve, as [`Self::hold_at`] holds one),
    /// `HoldAt::NotYet` (an ask that waited for the set cursor, whose bound has since fallen below its `at_least`:
    /// design-reviewer's M1, carried rather than read as `NotHeld`), or `HoldAt::Nothing` (every base failed and no
    /// cheaper candidate passed; the donor refuses `NotHeld`). A running job's result or a stored answer from before an
    /// import (another physics epoch) or a recheck's swap is discarded: `HoldAt::Stale`, a `Held` included (its state may
    /// be the line the import or the swap replaced), so the embedding holds again at each waiter's bounds rather than refuse it (F5 piece 4).
    pub fn hold_done(&mut self) -> Option<HoldAt> {
        if let Some((answer, epoch)) = self.hold_answer.take() {
            return Some(if epoch == self.epoch { answer } else { HoldAt::Stale });
        }
        let job = self.hold_job.as_ref()?;
        if job.epoch != self.epoch {
            self.cancel_hold();
            return Some(HoldAt::Stale);
        }
        {
            // A failed job's fallback is checked by `poll_hold`, which has the source; with none, nothing.
            let mut slot = job.out.lock().unwrap_or_else(|e| e.into_inner());
            match &*slot {
                None => return None,
                Some(None) if !job.fallback.is_empty() || job.ordinary.is_some() => return None,
                Some(None) => {
                    *slot = None;
                    drop(slot);
                    let job = self.hold_job.take();
                    return Some(job.map_or(HoldAt::Nothing, |job| self.hold_failed(job.on_fail)));
                }
                Some(Some(_)) => {}
            }
        }
        let job = self.hold_job.take()?;
        let Some(Some(out)) = job.out.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return Some(HoldAt::Nothing);
        };
        let (g, root, heads) = self.hold_out(job.target, out, job.heads, job.swapped);
        Some(HoldAt::Held(g, root, heads))
    }

    /// (M2 F6 E) Drops the running hold job, if any: its thread stops at its next frame, and its result goes unread.
    pub fn cancel_hold(&mut self) {
        if let Some(job) = self.hold_job.take() {
            job.stop.store(true, Ordering::Release);
        }
        (self.hold_wait, self.hold_answer) = (None, None);
    }

    /// (M2 F6 E) Moves a pending ask on, with the source (each advance runs it): an ask that waited for the set cursor
    /// is taken again once the cursor has passed its image bound (it may then answer, `NotYet` included, or start its
    /// job), and a job whose every base failed has its fallback checked now, the first cheaper candidate that passes
    /// held. The answer waits for [`Self::hold_done`].
    pub fn poll_hold(&mut self, source: &dyn EntrySource) {
        if let Some((at_or_below, at_least)) = self.hold_wait
            && self.image_bound(at_or_below).is_none_or(|bound| self.set_ready(bound))
        {
            // The bound, not the ask's frame: the cursor stops below a late entry the live line lacks, and the bound
            // with it, so a wait on the ask's own frame would never end.
            self.hold_wait = None;
            match self.hold_at_async(at_or_below, at_least, source) {
                HoldAt::Pending => {}
                answer => self.hold_answer = Some((answer, self.epoch)),
            }
            return;
        }
        let failed = self.hold_job.as_ref().is_some_and(|job| {
            job.epoch == self.epoch
                && (!job.fallback.is_empty() || job.ordinary.is_some())
                && matches!(*job.out.lock().unwrap_or_else(|e| e.into_inner()), Some(None))
        });
        if failed && let Some(job) = self.hold_job.take() {
            match self.hold_first(job.fallback, [None, None], job.on_fail.clone(), source) {
                Some(HoldAt::Pending) => {
                    if let Some(next) = self.hold_job.as_mut() {
                        next.ordinary = job.ordinary;
                    }
                }
                Some(answer) => self.hold_answer = Some((answer, self.epoch)),
                None => {
                    let answer = match job.ordinary {
                        Some((at_or_below, at_least)) => self.hold_ordinary(at_or_below, at_least, job.on_fail, source),
                        None => self.hold_failed(job.on_fail),
                    };
                    if answer != HoldAt::Pending {
                        self.hold_answer = Some((answer, self.epoch));
                    }
                }
            }
        }
    }

    /// (M2 F6 E) Run [`Self::hold_at_async`]'s near-ask re-steps on a thread of their own; `on_start` runs first there
    /// (the app has it step back, as re-run jobs do).
    pub fn with_hold_thread(mut self, on_start: Option<fn()>) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.hold_thread = Some((on_start, spawn_hold::<W>));
        self.make_state = Some(make_state::<W>);
        self
    }

    /// (M2 F6 E) A late module's hold ends at the swap of a job based at or below its activation ([`Self::install`]),
    /// and, as a fallback, once no re-run is left to cover it (none running, pending or following up): the job its
    /// arrival started failed, or had no base (the activation below the re-run's tail). This machine then signs roots
    /// stepped without the module, and the pair shows Desynced, which is the true state: it can't repair locally.
    /// (M2 F6 E, @engine-architect) At a swap: a late module's hold ends once a line that had the module covers the
    /// frames from its activation, so this swap's job started at or below the activation, and its copy forked the
    /// live runner, which holds the module by then (`replay_late_modules`). A job based above the activation (a later
    /// change's) covers none of them, and the hold stays.
    ///
    /// The frames after the base are the copy's now. What the live line had stepped without a module there is no part of
    /// the history any more: the module may belong to no frame of it (its script's removal came in, stamped before it
    /// started), and then it would be waited for in vain.
    fn late_module_swapped(&mut self) {
        if self.late_module_from.is_some_and(|a| self.rerun_base <= a) {
            self.late_module_from = None;
        }
        // But what the copy stepped without as well, since it can't be built, is lacking in all of it.
        let gone = self.world.in_parts().then_some(&self.module_gone);
        self.missing_from.retain(|m, f| *f < self.rerun_base || gone.is_some_and(|g| g.contains_key(m)));
    }

    fn end_late_module_hold(&mut self) {
        if self.late_module_from.is_some()
            && self.rerun.is_none()
            && self.rerun_pending.is_none()
            && self.rerun_followup.is_none()
        {
            self.late_module_from = None;
        }
    }

    /// (M2 F5) The states [`Self::hold_at`] held that no serve names any more go, as [`Self::release`] lets them: with no
    /// final cut, nothing else would release them (@neon-reviewer's 2).
    fn release_images(&mut self) {
        let served = &self.served;
        if self.image_held.iter().any(|r| !served.contains(r)) {
            self.image_held.retain(|r| served.contains(r));
            self.release();
        }
    }

    /// (M2 F5) The newest frame [`Self::hold_at`] may answer at or below `at_or_below`: below the first frame whose
    /// state lacks something of mine, since a joiner would take that state as the set's: the activation of a module I
    /// lack (or haven't stepped with since it came), my own preview (`not_canonical_from`), the lowest late entry
    /// the live line lacks until a re-run's swap brings it in, and the lowest entry I hold that my world lacks
    /// (`lacked`, [`RerunStatus::lacked_from`]). Never above my present. `None` when that leaves no frame.
    fn image_bound(&self, at_or_below: Frame) -> Option<Frame> {
        // (M2 F6 E) The same frame final reads stop below, a late module's re-run (`late_module_from`) included; and
        // (S1, the no-keeper serve guard) the lowest stamp of an entry I hold that my world lacks (`lacked`).
        let lacked = self.lacked.iter().map(|(_, _, stamp)| *stamp).chain(self.told_members).min();
        let first_lacking = [self.first_unvouched(true, true), lacked].into_iter().flatten().min();
        let bound = at_or_below.min(self.frame);
        match first_lacking {
            Some(f) if f <= bound => f.0.checked_sub(1).map(Frame),
            _ => Some(bound),
        }
    }

    /// (S1, @engine-architect's seam) The lowest of the [`Self::image_bound`] terms only a swap or a taken world clears,
    /// with which: an entry I hold that my world lacks (`lacked`), a lost re-run's low, or the activation of a module
    /// counted gone here. Not the transient terms (a pending late re-run, a module still to come, my own preview),
    /// which clear on their own. Ties go in that order.
    fn lacking(&self) -> Option<(Frame, Lacking)> {
        let entries = self.lacked.iter().map(|(_, _, stamp)| *stamp).chain(self.told_members).min();
        let entries = entries.map(|f| (f, Lacking::Entries));
        let lost = self.open_loss().map(|f| (f, Lacking::LostRerun));
        let gone = self.module_holds().1.map(|f| (f, Lacking::ModuleGone));
        [entries, lost, gone].into_iter().flatten().min_by_key(|(f, _)| *f)
    }

    /// The lowest late entry the live line lacks: one a re-run will bring in ([`Self::pending_late_low`]), or one a
    /// lost re-run left out (@neon-reviewer's 1). `None` when the live line lacks none.
    fn late_low(&self) -> Option<Frame> {
        [self.pending_late_low(), self.open_loss()].into_iter().flatten().min()
    }

    /// The lowest late entry the live line lacks until a re-run's swap brings it in: a job's, a late change no job has
    /// taken yet, or a follow-up's. Not a lost one: nothing will bring that in (a late change whose job couldn't start
    /// stays `rerun_late`, counted lost at or below its low).
    fn pending_late_low(&self) -> Option<Frame> {
        // `rerun_low` is `u64::MAX` when no late entry is noted (a swap resets it while `rerun_late` stands until the
        // put-back settles): no frame then, never the sentinel (@api-eng's probe read `Some(Frame(u64::MAX))`).
        let low = (self.rerun_low != Frame(u64::MAX)).then_some(self.rerun_low);
        let lost = self.rerun_lost.is_some_and(|l| l <= self.rerun_low);
        // (M2 F6) A recheck alone's job and its pending frame are no late entry (@vdw-physics' M2).
        let job = self.rerun.is_some() && !self.recheck_only;
        let late = [
            (job || (self.rerun_late && !lost)).then_some(low).flatten(),
            self.rerun_pending.filter(|_| !self.recheck_only),
            self.rerun_followup,
        ];
        late.into_iter().flatten().min()
    }

    /// (M3 A8, 1c-1; @engine-architect) Which of the entries my world lacks change who is a member, read again from
    /// `lacked`: at an import, at a history job's swap, and when such a change below my import is reported (the report
    /// names only the lowest). What a fork's choice took out below the import is no entry I lack, and nothing would ever
    /// bring it in: it holds nothing. From a source that can't tell, every entry my world lacks counts: a wait, never a
    /// wrong signature.
    fn read_lacked_members(&mut self, source: &dyn EntrySource) {
        if self.lacked.is_empty() {
            self.lacked_members.clear();
            return;
        }
        let known = source.member_changes();
        let changes =
            |(chain, seq, _): &&(ChainId, u64, Frame)| known.as_ref().is_none_or(|k| k.contains(&(*chain, *seq)));
        self.lacked_members = self.lacked.iter().filter(changes).map(|(_, _, stamp)| *stamp).collect();
    }

    /// (M3 A8, 1c-1) The lowest pending change while one of them holds everything above ([`Self::full_hold`]).
    fn full_hold_from(&self) -> Option<Frame> {
        self.pending_late_low().filter(|_| self.full_hold)
    }

    /// (M2 F1) The frame signatures' counts: signature frames passed without a record, records dropped for a root that
    /// can't be had, and set roots refused for a state that wasn't the set asked for.
    pub fn sig_counts(&self) -> SigCounts {
        self.sig_counts
    }

    /// The frame below which nothing changes again (rung 1 aside).
    pub fn floor_frame(&self) -> Frame {
        self.time_floor
    }

    /// (M2 F6, replica.md 14.1) The settled frame: the source's h as this replica holds it (never going back), below
    /// which no honest entry still arrives, so records below it are final. Frame 0 before the source gives one.
    pub fn settled(&self) -> Frame {
        self.horizon.unwrap_or(Frame(0))
    }

    /// (M2 F6 E, @engine-architect) The frame records settle below: the settled frame, or my own predicted code's first
    /// frame `p` below it while the prediction stands. The preview's records from `p` up aren't the agreed history's
    /// (the code isn't active there yet); when the prediction ends, the live line re-steps from there under the real
    /// rule, and those records settle as h passes them.
    fn records_settled(&self) -> Frame {
        let settled = self.settled();
        self.first_unvouched(true, true).map_or(settled, |p| settled.min(p))
    }

    /// (M2 F6 E, @engine-architect's ruling on F5 row 1) The first frame whose state this machine can't vouch for: from
    /// a module activation its runner lacks, or whose re-run hasn't ended ([`Self::module_holds`]); from its own
    /// preview ([`Self::not_canonical_from`]); or from a late entry its live line lacks, a lost one's included
    /// ([`Self::late_low`]). The records' settled frame ([`Self::records_settled`]: the view's final frame, the agreed
    /// state, the records' settling), a donor's image bound ([`Self::image_bound`]) and the frame signatures' hold
    /// ([`Self::sig_points`]) all stop below it, so no final read, image or signature shows a state this machine itself
    /// can't vouch for. Records, images and final reads take the live state as it is, so they count every term
    /// (`true, true`). The signatures' hold skips two (`false, false`), and must keep skipping them: a lost change, or
    /// a module that won't come (its build here failed, or `T_module` passed: [`Self::module_holds`]), since nothing
    /// will bring it in and the live line's Desynced there is what starts the repair; and my own preview,
    /// since a signed root there is the plain replay's (`root_of_set`, C4's `start_for`), never the preview's
    /// (@engine-architect's ruling; F1's A1 control row).
    fn first_unvouched(&self, lost: bool, preview: bool) -> Option<Frame> {
        let late = if lost { self.late_low() } else { self.pending_late_low() };
        let preview = if preview { self.unvouched_preview_from() } else { None };
        let (pending, gone) = self.module_holds();
        let module = if lost { [pending, gone].into_iter().flatten().min() } else { pending };
        // Whatever the caller leaves out, a world that isn't all here is no state of anybody's (regions, step 2).
        [module, preview, late, self.part_from].into_iter().flatten().min()
    }

    /// (M2 F6, replica.md 14.1) The rung-1 low: the oldest frame rung 1 may start a re-run from, the oldest derived or
    /// first state. Effects, activations and the reach observer keep records from here.
    fn rung1_low(&self) -> Frame {
        let derived = self.derived.keys().next().copied();
        let first = self.first.as_ref().map(|(f, _)| *f);
        [derived, first].into_iter().flatten().min().unwrap_or(Frame(0))
    }

    /// (M2 F6 E, test hook; @engine-architect's D2) Set D_cap, the on-loop window's cap in frames
    /// ([`ReplicaConfig::on_loop_cap`]), on a built replica: a test's floor a fixed number of frames behind the present.
    #[doc(hidden)]
    pub fn set_on_loop_cap(&mut self, frames: u64) {
        self.config.on_loop_cap = frames;
    }

    /// (Regions, test hook) At frame `at` this world counts as begun `back` frames before, unless it does already, and an action turns up from two
    /// frames before its start: number `seq` of `chain`. Can be said several times, in order.
    #[doc(hidden)]
    pub fn lacking_at(mut self, at: Frame, back: u64, (chain, seq): (ChainId, u64)) -> Self {
        self.lacks_then.push((at, back, (chain, seq)));
        self
    }

    /// (Regions, test hook) At frame `at` something from `back` frames before turns out not to be steppable any more: a machine whose part of
    /// the world is wrong from there on.
    #[doc(hidden)]
    pub fn losing_at(mut self, at: Frame, back: u64) -> Self {
        self.loses = Some((at, back));
        self
    }

    /// (M2 F6, replica.md 14.2) W, the on-loop window in frames: `min(D_on, D_cap)`, D_on from the source, or D_cap
    /// alone while the source has no D_on.
    fn on_loop_window(&self, source: &dyn EntrySource) -> u64 {
        let cap = self.config.on_loop_cap;
        source.on_loop_lag().map_or(cap, |lag| lag.min(cap))
    }

    /// (M2 F6, replica.md 14.2) Move the time floor up to grid frame `at`: what [`Self::move_floor`] does as the floor
    /// passes frames, with no state or root of the floor's own. A signature frame recorded without a root takes it
    /// first, while its live root or owed keyframe is still there, or hands that keyframe to the thread that takes it
    /// ([`sig_thread`]); the ring's keys below `at` go back to the policy,
    /// and those its trim drops become derived states, the re-runs' bases ([`Self::derive`]).
    fn move_floor_to(&mut self, at: Frame) {
        debug_assert!(at > self.time_floor && at.0.is_multiple_of(self.config.cut_every.max(1)));
        // The one at `at` too: its keyframe is let go here with those below, so this is its last chance.
        let rootless: Vec<Frame> = (self.sig_heads.range(..=at))
            .filter(|(f, s)| s.root.is_none() && s.job.is_none() && !self.preview_at_or_below(**f))
            .map(|(f, _)| *f)
            .collect();
        self.sig_roots_poll();
        for f in rootless {
            if self.sig_roots_on() {
                self.sig_root_job(f);
            } else if let Some(r) = self.grid_root(f)
                && let Some(state) = self.sig_heads.get_mut(&f)
            {
                state.root = Some(r);
            }
        }
        self.lineage += 1;
        self.time_floor = at;
        self.ring.settle_through(at);
        self.pin_floor(at);
        let tail = self.tail();
        let dropped = self.ring.trim(self.config.policy, self.frame, at, tail);
        self.derive(dropped);
        // No roll-back goes below the state the floor rests on, and a copy that starts there writes its rows itself: those
        // states hold no second keyframe.
        if let Some(base) = self.ring.at_or_before(at).map(|(k, _)| k) {
            for key in self.ring.before_mut(base) {
                forget_other_rows::<W>(&mut key.world, &key.image);
            }
        }
        self.live.retain(|f, _| *f >= at);
        self.stepped.retain(|f, _| *f >= at);
        // An import's start goes once the floor is past it: the floor is the base then.
        if self.imported.is_some_and(|i| i.0.frame < at) {
            self.imported = None;
        }
        // (Intervals, the shallow-deferral ticket) Each replaced interval goes with its keys once the floor is past its
        // T and no job reaches below that T, while later swaps keep the line standing: a line that never ends (a
        // deferring member's) holds only the intervals the floor hasn't passed. The keys between them were the live
        // line's all along.
        self.prune_replaced(at);
        // (M2 F6 E, @engine-architect) The swap's line ends once the floor is strictly above T with no job left (none
        // running, pending or following up): no on-loop rollback reaches T then, and no job needs its pin. The replaced
        // line's keys below T went with their intervals just above (each interval's T is at or below T, so none is
        // left but one a pin keeps): the time floor moved under T many times, and a replaced key left below it would
        // pass the derive and settled-state rules once T is gone. T's pin, the kept line and the copy's passed states
        // go with them.
        if let Some((t, _)) = self.rerun_floor
            && at > t
            && self.rerun.is_none()
            && self.rerun_pending.is_none()
            && self.rerun_followup.is_none()
        {
            // An interval a pin kept (`prune_replaced`) outlives the line: `replaced_at` reads only the intervals, and a
            // later floor move takes it once the pin has left it (@design-reviewer's and @fable-reviewer's Low).
            self.rerun_floor = None;
            self.kept_line = None;
            self.reset_swap_kept();
            self.rerun_held_floor = None;
            self.rerun_late = false;
            self.rerun_passed.clear();
            self.cut_vectors.clear();
            self.cut_vectors_t.clear();
            self.rerun_roots.clear();
            self.pin_floor(at);
        }
        self.trim_swap_kept();
        self.release();
    }

    /// (M2 F6 E, replica.md 14.1) The settled state: the newest kept state (a ring keyframe, a derived state or the
    /// first state) at or below the frame records settle below ([`Self::records_settled`]), whose vector is the set's
    /// there and whose world model holds its rows (`Key::handed`), and that state's frame (@engine-architect, for
    /// pe-api's `WorldSource::final_`). It is exactly the entries stamped below its frame, never a prediction: no
    /// honest entry arrives below h; a change above a derived state drops it ([`Self::drop_history_above`]), and none
    /// is derived above a late entry before its re-run swaps in, or under my own predicted code; a ring key passes
    /// the same rules now ([`Self::key_current`]) and from the source's tail up. A key whose rows a re-step left to a
    /// vote (`stale`) is skipped for an older one; with [`ReplicaConfig::skip_unsigned_roots`], one stale at its own
    /// cut frame isn't ([`Key::rows_ready`]), so its world's `BodyState` rows may be an older cut's, which no reader
    /// takes for the physics (replica.md 2.3). `None` when no kept state qualifies: the first state is above that
    /// frame (an import's, before h reaches it).
    ///
    /// Unlike [`Self::fork_at_agreed`], it isn't checked against the source's set at its frame: the call has no source,
    /// and pe-api's `final_` reads it often, where a fold from the tail on each read would cost O(present - tail). Only
    /// the fork carries a state forward, so only the fork checks (@engine-architect).
    pub fn agreed_state(&self) -> Option<(Frame, &W::Saved)> {
        self.settled_key().map(|(f, key)| (f, &key.world))
    }

    /// The kept state [`Self::agreed_state`] names, whole: the first of [`Self::settled_keys`]. It is asked for in every tick, so
    /// the older ones aren't looked at.
    fn settled_key(&self) -> Option<(Frame, &Key<W::Saved>)> {
        let (mut ring, mut derived, first) = self.kept_lists(self.records_settled());
        // Of two at one frame `max_by_key` takes the last: the ring's, as the sort there does.
        [first, derived.next(), ring.next()].into_iter().flatten().max_by_key(|(f, _)| *f)
    }

    /// The kept states that may be the settled state, newest first ([`Self::agreed_state`]'s rules).
    fn settled_keys(&self) -> Vec<(Frame, &Key<W::Saved>)> {
        self.kept_keys(self.records_settled())
    }

    /// The kept states at or below `at` that hold their set and their rows, newest first: ring keys from the source's
    /// tail up that pass [`Self::key_current`], derived states and the first state (the settled state's rules, and
    /// the bases [`Self::state_of_set`] re-steps from below the floor). With [`ReplicaConfig::skip_unsigned_roots`] a
    /// key at a cut the line left unrooted counts too ([`Key::rows_ready`]): the only fresh rows are a signature
    /// frame's, so the settled state would otherwise trail by seconds, and a donor's bases by more
    /// (@design-reviewer).
    fn kept_keys(&self, at: Frame) -> Vec<(Frame, &Key<W::Saved>)> {
        let (ring, derived, first) = self.kept_lists(at);
        let mut keys: Vec<(Frame, &Key<W::Saved>)> = ring.chain(derived).chain(first).collect();
        keys.sort_by_key(|(f, _)| std::cmp::Reverse(*f));
        keys
    }

    /// [`Self::kept_keys`] by where they are kept, each newest first: the ring's, the derived ones, the first state. Each is checked
    /// only once it is asked for.
    #[allow(clippy::type_complexity)]
    fn kept_lists(
        &self,
        at: Frame,
    ) -> (
        impl Iterator<Item = (Frame, &Key<W::Saved>)>,
        impl Iterator<Item = (Frame, &Key<W::Saved>)>,
        Option<(Frame, &Key<W::Saved>)>,
    ) {
        let tail = self.tail();
        let own = self.config.skip_unsigned_roots;
        let ready = move |f: Frame, key: &Key<W::Saved>| if own { key.rows_ready(f) } else { key.handed() };
        let ring = (self.ring.newest_at_or_before(at))
            .take_while(move |(f, _)| *f >= tail)
            .filter(move |(f, key)| ready(*f, key) && self.key_current(*f, key));
        let derived = self.derived.range(..=at).rev().map(|(f, key)| (*f, key)).filter(move |(f, key)| ready(*f, key));
        let first = self.first.as_ref().map(|(f, key)| (*f, key)).filter(|(f, key)| *f <= at && ready(*f, key));
        (ring, derived, first)
    }

    /// (M2 F6 E, @engine-architect's ruling on the donor's tick) Folds the set cursor forward, at most
    /// [`SET_FOLD_FRAMES`] frames, towards the live frame, marking every [`SET_MARK_EVERY`] frames: what keeps
    /// [`Self::set_at`] to a short fold. It starts (again) at the tail, from the tail's state, when it has none or the
    /// tail has passed it; marks below the tail go.
    fn advance_set_cursor(&mut self, source: &dyn EntrySource) {
        let tail = self.tail();
        if self.set_marks.first_key_value().is_some_and(|(k, _)| *k < tail) {
            self.set_marks = self.set_marks.split_off(&tail);
        }
        if self.set_cursor.as_ref().is_none_or(|(at, _)| *at < tail) {
            self.set_stuck = false;
            let Some(v) = self.tail_vector(tail) else {
                self.set_cursor = None;
                return;
            };
            self.set_marks.insert(tail, v.clone());
            self.set_cursor = Some((tail, v));
        }
        if self.set_stuck {
            return;
        }
        let Some((mut at, mut v)) = self.set_cursor.take() else { return };
        // Not above a late entry the live line lacks: no hold is served there until its swap (`image_bound`), and in a
        // drain each tick's change would drop those marks again (row 5's 180 s profile: 2 ms a tick, all refolded).
        let top = self.late_low().map_or(self.frame, |l| l.min(self.frame));
        let end = Frame(top.0.min(at.0 + SET_FOLD_FRAMES)).max(at);
        let started = std::time::Instant::now();
        while at < end {
            if at.0.is_multiple_of(8) && started.elapsed() >= self.set_fold_time {
                break;
            }
            let Some(es) = entries_kept(source, at, &self.spill_reads) else {
                self.set_stuck = true;
                break;
            };
            v.fold_entries(at, es.iter());
            at = Frame(at.0 + 1);
            self.cursor_folded += 1;
            if at.0.is_multiple_of(SET_MARK_EVERY) {
                self.set_marks.insert(at, v.clone());
            }
        }
        self.set_cursor = Some((at, v));
    }

    /// (@engine-architect's ruling on the set cursor lost under load) Keeps a mark at `tail`: folds up to it, whatever
    /// the budget, from the cursor if the tail has passed it, else from the newest mark below it, and moves a passed
    /// cursor there. Called as the tail moves, before the trims and the source's `keep_from`, while the frames below
    /// the new tail are still kept. Before this, a cursor the budget left behind was re-seeded from the state at the
    /// new tail, which needn't be kept (with no horizon the tail is the floor): the cursor was lost, and `set_at` and
    /// every hold at or above the tail answered nothing, so a loaded machine's holds differed from an idle one's
    /// (pe-harness's merge gate; a donor answering a joiner `Nothing`). And with the cursor ahead, the marks below the
    /// tail went and `set_at` between the tail and the first mark above it had no start either (the hold fell back to
    /// an older state, idle or loaded). With neither a cursor nor a mark at or below `tail`, or a frame on the way not
    /// kept, it changes nothing, and [`Self::advance_set_cursor`] re-seeds the cursor from the tail's state as before.
    /// Its cost: the cursor's lag behind `tail`, or less than [`SET_MARK_EVERY`] frames from a mark. Unlike the
    /// cursor's own advance it folds past a late entry the live line lacks: that stop is a cost guard (marks above it
    /// are refolded at its swap), not a rule of the set's, and the tail stays at or below a pending re-run's frame, so
    /// in practice it doesn't cross one.
    fn catch_up_set_cursor(&mut self, tail: Frame, source: &dyn EntrySource) {
        if self.set_marks.contains_key(&tail) && self.set_cursor.as_ref().is_some_and(|(at, _)| *at >= tail) {
            return;
        }
        let cursor = self.set_cursor.as_ref().filter(|(at, _)| *at <= tail).map(|(f, v)| (f, v));
        let start = [self.set_marks.range(..=tail).next_back(), cursor].into_iter().flatten().max_by_key(|(f, _)| **f);
        let Some((mut at, mut v)) = start.map(|(f, v)| (*f, v.clone())) else { return };
        while at < tail {
            let Some(es) = entries_kept(source, at, &self.spill_reads) else { return };
            v.fold_entries(at, es.iter());
            at = Frame(at.0 + 1);
            self.cursor_folded += 1;
        }
        if self.set_cursor.as_ref().is_some_and(|(at, _)| *at < tail) {
            (self.set_cursor, self.set_stuck) = (Some((tail, v.clone())), false);
        }
        self.set_marks.insert(tail, v);
    }

    /// (Test hook) The set cursor's fold budget per advance ([`SET_FOLD_TIME`] by default): rows set it to zero, as
    /// a loaded machine's advances may leave it, to check that holds answer the same whatever it is.
    #[doc(hidden)]
    pub fn set_cursor_fold_budget(&mut self, budget: std::time::Duration) {
        self.set_fold_time = budget;
    }

    /// (M2 F6 E) A change at `f`: the set above `f` may differ, so the marks above it go and the cursor goes back to
    /// the newest mark left.
    fn drop_set_marks_above(&mut self, f: Frame) {
        self.set_marks.retain(|k, _| *k <= f);
        if self.set_cursor.as_ref().is_some_and(|(at, _)| *at > f) {
            self.set_cursor = self.set_marks.iter().next_back().map(|(k, v)| (*k, v.clone()));
            self.set_stuck = false;
        }
    }

    /// (M2 F6 E) Whether [`Self::set_at`] at `k` is a short fold: below the tail (the first state's), the cursor at or
    /// past `k`, or a stuck cursor (`set_at` fails fast there). With no cursor at or above the tail (since the
    /// catch-up, [`Self::catch_up_set_cursor`], none could start from the tail's state yet), not ready while a state is
    /// kept at the tail: the next advance re-seeds the cursor from it, so an ask waits for that rather than answer
    /// from a set that isn't there. With none kept there (no horizon: the tail is the floor), ready, so the ask fails
    /// fast as before instead of waiting on a cursor that may never start (@engine-architect's condition).
    fn set_ready(&self, k: Frame) -> bool {
        let tail = self.tail();
        k < tail
            || self.set_stuck
            || self.set_cursor.as_ref().map_or_else(|| !self.state_kept(tail), |(at, _)| *at >= k)
    }

    /// Whether a state is kept at `k`, as [`Self::state_vector`] finds one, without cloning its vector.
    fn state_kept(&self, k: Frame) -> bool {
        self.rerun_states.contains_key(&k)
            || self.derived.contains_key(&k)
            || self.first.as_ref().is_some_and(|(f, _)| *f == k)
            || self.ring.get(k).is_some()
    }

    /// (Test hook, test-only: no session sets it) A change below the floor rolls the live line back to it whatever it
    /// changed above (`floor_rollback`), as before M2 F6 E: rows that build a live line behind a standing swap with it.
    #[doc(hidden)]
    pub fn set_floor_rollback(&mut self, on: bool) {
        self.floor_rollback = on;
    }

    /// (Test hook) The frames folded so far by `set_at` and by the set cursor.
    #[doc(hidden)]
    pub fn set_fold_counts(&self) -> (u64, u64) {
        (self.set_folded.get(), self.cursor_folded)
    }

    /// The source's set at `k`, its entries stamped below `k` (@engine-architect's base rule, checked): folded from the
    /// newest fold mark in [tail, k], or from the tail's state, as the re-run's base search folds ([`Self::rerun_fold`];
    /// a change below a mark drops it). At the first state's frame below the tail, the first state's own vector: it is
    /// its set by construction (genesis, or an import checked against its root), and with no horizon the tail is the
    /// floor, so a donor's frame 0 would have no set at all (@api-eng's rejoin row). Otherwise `None` below the tail,
    /// or if a frame on the way isn't kept.
    fn set_at(&self, k: Frame, source: &dyn EntrySource) -> Option<Vector> {
        let tail = self.tail();
        if k < tail {
            return self.first.as_ref().filter(|(f, _)| *f == k).map(|(_, key)| key.vector.clone());
        }
        // The newest of the rerun fold's marks, the set cursor's marks and the cursor itself at or below `k`.
        let cursor = self.set_cursor.as_ref().filter(|(at, _)| *at >= tail && *at <= k).map(|(f, v)| (f, v));
        let start = [self.fold_marks.range(tail..=k).next_back(), self.set_marks.range(tail..=k).next_back(), cursor]
            .into_iter()
            .flatten()
            .max_by_key(|(f, _)| **f);
        let (mut at, mut v) = match start {
            Some((f, v)) => (*f, v.clone()),
            None => (tail, self.tail_vector(tail)?),
        };
        self.set_folded.set(self.set_folded.get() + (k.0 - at.0));
        while at < k {
            v.fold_entries(at, entries_kept(source, at, &self.spill_reads)?.iter());
            at = Frame(at.0 + 1);
        }
        Some(v)
    }

    pub(crate) fn cut_every(&self) -> u64 {
        self.config.cut_every.max(1)
    }

    fn is_cut_frame(&self, f: Frame) -> bool {
        f.0.is_multiple_of(self.config.cut_every)
    }

    /// The live world's awake bodies: a rough measure of what a re-step costs (crate::resim).
    fn awake_count(&self) -> u32 {
        u32::try_from(self.physics.awake_body_count()).unwrap_or(0)
    }

    /// The lowest frame a rollback may reach: the floor, or a standing swap's T above it.
    fn rollback_floor(&self) -> Frame {
        self.base_frame().max(self.rerun_floor.map_or(Frame(0), |(t, _)| t))
    }

    /// (The release swap loop, the shallow-deferral ticket reopened; @fable-reviewer's design, @engine-architect's (ii))
    /// A late entry at `f`, at or above the floor but below a standing swap's T. The live keys there are the replaced
    /// line's (successive swaps' intervals merge into one hull from the first late entry up), so no inline roll-back
    /// can take it, and a re-run's swap would only stand T up again: one entry below the floor then turned every later
    /// late entry into a re-run and a swap, for good (s1runs fz-natural: 5-8 swaps a second, 37-59 ms each).
    ///
    /// Instead the newest state the last copy saved at or below `f`, and at or below what any job, pending change or
    /// follow-up waits to bring, whose vector is the set's there, becomes the live state at its frame k, as a swap
    /// parked lower would install it: T drops to k, the replaced intervals are cut at k, and the jobs go (the live line
    /// now steps every entry from k). The ordinary roll-back onto it follows ([`Self::roll_back`]), and the live line
    /// re-steps from k with every entry. The floor passes k about a window later, and the line ends. `None`, and
    /// nothing changed, when no state fits, a preview stands, a history fetch or a recheck runs, a change was lost, the
    /// re-step from k is predicted to cost more than a swap here (rule (a), [`crate::resim::Resims::lowers`]), or the
    /// copy's state doesn't restore: the caller re-runs it as before.
    fn lower_base(&mut self, f: Frame, source: &dyn EntrySource) -> Option<Frame> {
        self.rerun_floor.map(|(t, _)| t).filter(|t| f < *t)?;
        let floor = self.base_frame();
        if f < floor
            || self.set_from.is_some()
            || self.world.predicted_from().is_some()
            || self.history.is_some()
            || self.masked.is_some()
            || self.rerun_lost.is_some()
            || self.recheck.as_ref().is_some_and(|r| !r.status.done)
        {
            return None;
        }
        let job = (self.rerun.is_some() || self.rerun_pending.is_some()).then(|| self.job_low());
        let low = [Some(f), job, self.rerun_pending, self.rerun_followup].into_iter().flatten().min()?;
        // A job reaching below the floor needs no lowering: the copy's states there can't cover it.
        if low < floor {
            return None;
        }
        let fits = |k: Frame, v: &Vector| self.set_at(k, source).is_some_and(|set| self.has_all(k, v, &set));
        let k = (self.rerun_states.range(floor..=low).rev()).find(|(k, st)| fits(**k, &st.vector)).map(|(k, _)| *k)?;
        // (Rule (a)) The live line re-steps from k to where it had reached: about the change's lateness plus the gap to
        // the copy's state, 36-54 frames in the rows and the timed join rows. Not when a swap costs less here: the
        // change re-runs and swaps instead, the smaller hitch.
        if !self.resims.lowers(self.reached.0.saturating_sub(k.0)) {
            self.reruns.lowered_over_swap += 1;
            return None;
        }
        let started = std::time::Instant::now();
        // The copy's world is the live one since its swap, so its kept state goes back as a rollback's does: what rested
        // since stays where it is.
        let st = self.rerun_states.get(&k)?;
        let (world, vector, image) = (st.world.clone(), st.vector.clone(), st.image.clone());
        let newest = self.ring.at_or_before(self.frame).map(|(_, key)| key.image.clone());
        let (now, _) = self.physics.save_keyframe(newest.as_deref(), self.config.keyframe_min_resting).ok()?;
        let backup = (self.world.save(), now);
        // The state's root, from the state alone where it can be had: before anything of the live line changes.
        let known = self.saved_root(k, &world, &image);
        self.world.restore(&world);
        let stale = self.stale_rows;
        let put_back = |r: &mut ReplicaImpl<W>| {
            r.world.restore(&backup.0);
            r.faults += u64::from(r.physics.restore_keyframe(&backup.1).is_err());
            r.stale_rows = stale;
        };
        if self.physics.restore_keyframe(&image).is_err() {
            put_back(self);
            return None;
        }
        // (@fable-reviewer's check) The restored state's root against the copy's own at k, where the copy took one
        // (`rerun_passed`, at the cut grid), as the install checks T's: a mismatch puts the live state back, counted.
        // A mismatch is a determinism break; `take_root_at`'s side effects stay then (the world's rows, `last_global`,
        // the shadow note and a root-log record at k, @design-reviewer's Low 2) until the live line takes its next root.
        // Only a passed root of the same set checks it: the copy that passed k may be older than the one that saved
        // the state there (@fable-reviewer), as the swapped hold reads the same map. The refusal leaves the same
        // side effects the install's own root refusal does.
        // A failed physics read takes no root there to lower onto: put back, as a mismatch is (a fault, counted).
        let root = match known {
            Some((root, global, rooted)) => {
                self.world.restore(&rooted);
                (self.last_global, self.stale_rows) = (Some(global), None);
                self.taken = Some(Taken { frame: k, root, global });
                self.shadow_note(k);
                Some(root)
            }
            None => self.take_root_at(k),
        };
        let Some(root) = root else {
            put_back(self);
            return None;
        };
        match self.rerun_passed.get(&k).filter(|(v, _)| *v == vector) {
            Some((_, copy)) if *copy != root => {
                put_back(self);
                self.reruns.lowered_mismatches += 1;
                return None;
            }
            Some(_) => {}
            None => self.reruns.lowered_unchecked += 1,
        }
        // The root wrote k's body rows. Between two cuts they hold the last cut's, as the copy saved them, and scripts read
        // them until the next one.
        if !self.is_cut_frame(k) {
            self.world.restore(&world);
            self.taken = None;
        }
        // Past this point the lowering goes through: the live state is the copy's at k.
        // The jobs' changes are all at or above k: the live line steps them from here.
        if job.is_some() {
            self.reruns.jobs_covered += u64::from(self.rerun.is_some());
            self.drop_rerun();
        }
        self.swap_wait = None;
        self.followup_start = false;
        (self.rerun_pending, self.rerun_followup) = (None, None);
        self.rerun_late = false;
        self.rerun_roots.clear();
        self.rerun_wanted.clear();
        self.rerun_low = Frame(u64::MAX);
        // (@fable-reviewer's must-fix) The fold's marks above `f` lack it, as at any change a re-run takes
        // (`rerun_queue`): they go, and the fold winds back to the newest left, so `set_at` above `f` folds it in again.
        // The copy's states above `f` lack it too: they go, so no later base search can take one; those in (k, f] are
        // still the set's.
        self.drop_fold_above(f);
        self.rerun_states.retain(|g, _| *g <= f);
        // (The bundle-only diff) My line's state at a pinned g at or above k is about to change, as at a swap over it.
        if let Some((g, mine)) = self.diff_pin.as_mut()
            && *g >= k
        {
            *mine = None;
        }
        // T drops to k: its pin goes, the intervals end at k, and the ring's keys above k (the replaced line's below
        // T, the swap's line above it, which the re-step rewrites) go before k's own key is saved from the copy's
        // state. Then the line's records at or above k go as at a swap below them.
        let pins = self.ring.pinned();
        self.ring.pin(pins.into_iter().filter(|p| *p <= k));
        self.ring.truncate_after(k);
        for (_, b) in &mut self.replaced {
            *b = (*b).min(k);
        }
        self.replaced.retain(|(a, b)| a < b);
        (self.frame, self.vector, self.stale_rows) = (k, vector, None);
        self.telling.forget_after(k);
        self.telling.swapped();
        // k's key from the copy's state, grouped on the newest key below k where the statics allow, as the install's
        // `keyframe(T)` after its restore is: a key below k is the live line's or an older line's, and grouping only
        // shares what is equal (@engine-architect).
        self.keyframe(k);
        self.rerun_floor = Some((k, root));
        self.pin_floor(self.floor_frame());
        self.kept_line = self.kept_line.map(|(from, end)| (from, end.min(k))).filter(|(from, end)| from < end);
        self.rerun_passed.retain(|g, _| *g < k);
        self.cut_vectors.clear();
        self.cut_vectors_t.clear();
        // The signature records above k were taken from the copy's line or the live line's, both lacking `f`: they go,
        // and the re-step from k records each again as it passes (@engine-architect; signing may take a frame that
        // isn't settled yet, so a stale record must not wait there for it).
        self.sig_heads.retain(|g, _| *g < k);
        // At k itself the live root and signature record are the line's being replaced: they become the
        // copy's state's, as the install's T's are (the re-step records only the frames it steps into).
        self.live.remove(&k);
        if k.0.is_multiple_of(self.config.cut_every.max(1)) {
            self.live.insert(k, root);
        }
        if k.0.is_multiple_of(self.sig_interval()) {
            self.record_sig_heads(k, Some(root));
        }
        self.reruns.lowered += 1;
        self.reruns.lowered_frames_max = self.reruns.lowered_frames_max.max(self.reached.0.saturating_sub(k.0));
        // The roll-back onto k does the rest: the live history after k goes, and its observers are told. With T now k,
        // it isn't counted as one below a standing T (`live_rebased`). Should k's key be missing (`keyframe` failed,
        // a fault it counted), it lands on an older current key j, whose state the live line then holds and re-steps
        // from; or, with none, it refuses and leaves the state as it is, the copy's at k: then the history after k goes
        // here. Either way the lowering stands (@fable-reviewer's point 2: no `None` past the point of no return).
        // k's key is current (outside every interval, at or above the floor's base), so a roll-back onto it lands
        // there. Without it (`keyframe` failed, a fault it counted) the roll-back isn't tried: its refusal would count
        // a lost change while the state is right (@fable-reviewer).
        let back = match self.ring.get(k).is_some().then(|| self.roll_back(k)).flatten() {
            Some(j) => j,
            None => {
                // What `roll_back` does after its restore, the state being the copy's at k already (@design-reviewer's
                // Low 1); no preview stands (checked above) and no job is left to rewind.
                self.body_targets.clear();
                (self.frame, self.stale_rows) = (k, None);
                if self.deferred.is_some_and(|d| k <= d) {
                    self.deferred = None;
                }
                if self.copy_line.is_some_and(|(_, t)| k < t) {
                    self.copy_line = None;
                }
                self.ring.truncate_after(k);
                self.forget_after(k);
                if let Some(active) = self.reach_restore() {
                    let (reached, start, states, end) =
                        (self.reached, self.shadow_start(), self.observed_states(), self.replaced_end());
                    if let Some(o) = self.reach.as_deref_mut() {
                        o.rolled_back(k, reached, active, start, end);
                        o.restored(k, states);
                    }
                }
                k
            }
        };
        if back != k {
            self.reruns.lowered_off_key += 1;
        }
        let took = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.reruns.lowered_ns_max = self.reruns.lowered_ns_max.max(took);
        self.resims.lowered(Duration::from_nanos(took));
        Some(back)
    }

    /// A change at `f`: the fold's marks above it no longer hold (each is a set below its frame that left the entry
    /// out), so they go and the fold winds back to the newest left. One place for every path that takes a change in
    /// (a re-run's queue, a lowering), so the next one can't miss it (@fable-reviewer).
    fn drop_fold_above(&mut self, f: Frame) {
        self.fold_marks.retain(|k, _| *k <= f);
        if self.fold.as_ref().is_some_and(|(at, _)| *at > f) {
            self.fold = self.fold_marks.iter().next_back().map(|(k, v)| (*k, v.clone()));
        }
    }

    /// The lowest frame the replica re-simulates from: the floor, or my last import's cut frame above it.
    fn base_frame(&self) -> Frame {
        let floor = self.floor_frame();
        self.imported.map_or(floor, |i| floor.max(i.0.frame))
    }

    /// The held root's snapshot, if its image restores into the current physics world: not one held from before my
    /// last import.
    fn held_here(&self, root: &Hash) -> Option<&Held<W::Saved>> {
        self.held.get(root).filter(|h| h.epoch == self.epoch)
    }

    /// Whether the live history stopped below `at`, at a frame S3 no longer keeps: no root at `at` will come.
    fn stopped_short_of(&self, at: Frame) -> bool {
        self.stuck_at.is_some_and(|f| at > f)
    }

    /// The entries frame `f` steps: the source's ([`entries_kept`]: below `kept_from`, its entry log on disk), or below
    /// a replay's cut frame exactly what S3 answers for that cut ([`EntrySource::entries_of_set`], S3 v1.4). `None`
    /// when the source keeps the frame's entries neither in memory nor on disk (S3 v1.2).
    fn entries_for<'s>(&self, source: &'s dyn EntrySource, f: Frame) -> Option<Cow<'s, [SignedEntry]>> {
        entries_kept(source, f, &self.spill_reads)
    }

    // ---- one frame --------------------------------------------------------------------------------------------------

    /// Step `self.frame` with these entries, given in agreed order (replica.md 3). They apply in apply order
    /// ([`apply_order`]: by the world model's phase, then agreed order), the one path for every step: live, in a
    /// re-simulation, in rung 1's replay and in the re-step for a root at a cut. Live frames record their outcomes,
    /// the ids they stepped, their roots and keyframes; a scratch frame (a root at a cut computed off the live
    /// history) records nothing. Returns the root if the next frame is a cut frame.
    fn step(&mut self, entries: &[&SignedEntry], live: bool) -> Option<Hash> {
        self.note_moves(entries.iter().copied(), live);
        if live {
            self.keep_for_wakes(entries);
        }
        let mut acc = self.begin_frame(live)?;
        for e in apply_order(entries.iter().copied(), W::phase) {
            self.apply_one(&mut acc, e, live);
        }
        self.finish_frame(acc, live)
    }

    /// One resting body a frame, going round, against the image the saved states share for it
    /// ([`PhysicsWorld::check_resting`]): a write that marked nothing would otherwise stand in every later state and its
    /// signed value. One that differs is a fault, and the next state is saved afresh. A grouped save refused since the
    /// last check is one too, and so is a wrong entry that the trees and rows of the states signed since then found in
    /// themselves.
    fn check_a_resting_body(&mut self) {
        let (compared, wrong) = self.world.take_kept_check();
        self.reruns.leaves_checked += compared;
        self.reruns.leaves_wrong += wrong;
        self.faults += wrong;
        let spare = self.spare.take_check();
        self.reruns.resting_checked += spare.resting.0;
        self.reruns.resting_wrong += spare.resting.1;
        self.reruns.leaves_checked += spare.leaves.0;
        self.reruns.leaves_wrong += spare.leaves.1;
        self.faults += spare.resting.1 + spare.leaves.1;
        match self.physics.check_resting(self.resting_at, 1) {
            Ok(c) => {
                self.resting_at = c.next;
                self.reruns.resting_checked += c.compared as u64;
                let wrong = c.wrong.len() as u64 + u64::from(c.refused_saves);
                self.reruns.resting_wrong += wrong;
                self.reruns.leaves_checked += c.leaves as u64;
                self.reruns.leaves_wrong += c.wrong_leaves as u64;
                self.faults += wrong + c.wrong_leaves as u64;
            }
            Err(_) => self.faults += 1,
        }
    }

    /// The start of [`Self::step`]: `None` when the frame is not stepped (shared scripts and no runner). Row 4b's
    /// off-loop copy calls the three parts itself, one entry at a time, in the same order.
    pub(crate) fn begin_frame(&mut self, live: bool) -> Option<FrameStep> {
        let f = self.frame;
        // A world with shared scripts needs a runner (crate::logic); the shared step never runs a local one, so a world
        // with only those needs none (logic.md 7.5). Without one the frame is not stepped: nothing changes,
        // and each stop counts one fault. A frame's own entries never make a script run in it: a code commit is pending
        // until a quorum attests it, and activates at the end of a frame (logic.md 6.2a).
        if self.runner.is_none() && !self.world.script_activations().is_empty() {
            let at = if live { &mut self.refused_at } else { &mut self.scratch_refused_at };
            if *at != Some(f) {
                *at = Some(f);
                self.faults += 1;
            }
            return None;
        }
        // P4b: an off-loop copy steps a frame only with the module of every script that runs in it: a row's
        // `activate_at` is the first frame its version runs (the frame after its activation), as the world model's
        // logic stage reads it.
        if !live && let Some(cancel) = self.module_wait.clone() {
            let runner = self.runner.as_deref_mut().expect("a copy that waits has a runner");
            for (asset, module, at) in self.world.script_activations() {
                if at > f {
                    continue;
                }
                // The running world may be from before the script, and then nobody else asks for its module: the copy waited
                // for good, and nothing settled for anybody (case 45).
                if !runner.holds(&module)
                    && let Some(w) = self.world.pe_world()
                    && let Some(row) = w.modules().get(&asset)
                {
                    runner.ask_for(asset, row, w.blobs());
                }
                match runner.wait_loaded(&module, &cancel) {
                    Ok(()) => {}
                    // In a world of parts it is stepped without, as the live one is: nothing of that is stated ([`Self::without_a_script_from`]). Else no late action went in here any more, and the player was sent to the others'
                    // world over and over, which brings no module.
                    Err(crate::logic::Waited::Failed(_)) if self.world.in_parts() => {}
                    Err(_) => return None,
                }
            }
        }
        // Stepped: a stop at or below this frame is over, and a later one there counts again.
        let at = if live { &mut self.refused_at } else { &mut self.scratch_refused_at };
        *at = at.filter(|&r| r > f);
        let resimulated = f < self.reached;
        // The replay costs (crate::costs), only with a probe: its timers, and what the physics reads in this step unless
        // the probe leaves that out.
        let probe = self.costs.is_some();
        let reads = self.costs.as_deref().filter(|p| p.digests_reads()).map(|_| PhysicsReads::new());
        let step_t = probe.then(std::time::Instant::now);
        let t_entries = probe.then(std::time::Instant::now);
        // Both are asked: this thread's mode now, and whether the physics world was built in another.
        for reset in [!pe_core::fpenv::check_and_reset(), self.physics.take_mode_reset()] {
            self.counters.fp_resets += u32::from(reset);
        }
        let present = self.present_before();
        self.begin_part(f, live);
        self.begin_telling(live);
        self.ask_what_is_old(f);
        self.note_begin();
        // Track R's observer: each entry's identity, outcome and touched bodies (the authors' hands and players are
        // added once the frame's hand rows are read).
        let observe = self.reach.is_some() && live;
        let shadowing = observe && self.reach.as_ref().is_some_and(|o| o.shadowing());
        let tells = self.telling.asks(live);
        Some(FrameStep {
            f,
            resimulated,
            probe,
            reads,
            step_t,
            // The rest of the step's stages (crate::costs::Stages), each less the timed parts inside it.
            stage: costs::Stages::default(),
            root_ns: 0,
            scan_ns: 0,
            physics_ns: 0,
            keyframe_ns: 0,
            digest_ns: 0,
            t_entries,
            ids: Vec::new(),
            // Also where nothing is told: who has what decides which counts are this machine's to work out ([`counted`]).
            acted: (self.world.pe_world())
                .filter(|w| w.has_ranges() && (tells || self.cells.arrivals.me().is_some()))
                .map(|w| acted::Acted::new(w.presences(), w.counted().len())),
            present,
            acts: Vec::new(),
            heads: Vec::new(),
            mine: Vec::new(),
            observe,
            shadowing,
            log_entries: (live || self.entry_log_off_loop) && self.entry_log.is_some(),
            seen: Vec::new(),
            shadow_ops: Vec::new(),
        })
    }

    /// One entry of [`Self::step`], in apply order ([`apply_order`]), with its physics effects.
    pub(crate) fn apply_one(&mut self, acc: &mut FrameStep, e: &SignedEntry, live: bool) -> Outcome {
        self.apply_one_with(acc, e, live, |_, _| {})
    }

    /// [`Self::apply_one`], calling `between` once the world model has applied the entry and before its effects reach
    /// physics (S7 row 4b: `O`'s recorded apply takes the entry's reads there, and the motion of the bodies they name
    /// as it was before the entry).
    pub(crate) fn apply_one_with(
        &mut self,
        acc: &mut FrameStep,
        e: &SignedEntry,
        live: bool,
        between: impl FnOnce(&mut W, &PhysicsWorld),
    ) -> Outcome {
        let f = acc.f;
        {
            // L4 (b): a masked copy records what each entry reads, and walks owners before the apply as well as after
            // it (ruling C (3)), so it keeps the world as it was: the model's copy-on-write save (pe-world's tables and
            // pe-sim's columns are `Arc`s), the same clone `PeWorld::apply_entry` already takes of every entry's
            // world, so a masked entry takes two instead of one.
            let noting = self.diary.is_some();
            let recording = (self.masked.is_some() || noting) && self.world.begin_reads();
            let pre = self.masked.is_some().then(|| self.world.save());
            if let Some(ask) = self.world.asks_physics(f, e) {
                let found = players::first_place(&self.physics, &ask, self.origin);
                self.world.physics_said(found);
            }
            let before_edit = self.before_edit(e);
            let (outcome, fx) = self.world.apply(f, e);
            if let Some(before) = before_edit {
                self.keep_edit(f, e, before);
            }
            let reads = if recording { self.world.end_reads() } else { None };
            if noting {
                self.note_act(e, reads.as_ref().map_or_else(Vec::new, |r| r.keyed.clone()), &outcome, &fx);
            }
            between(&mut self.world, &self.physics);
            if acc.observe || acc.log_entries {
                let mut touched: Vec<ObjectId> = fx.changed.iter().map(|c| c.0).collect();
                touched.extend(fx.pushes.iter().map(|p| p.object));
                touched.extend(fx.throws.iter().map(|t| t.object));
                touched.extend(fx.grabs.iter().copied());
                touched.extend(fx.written.iter().copied());
                touched.sort_unstable();
                touched.dedup();
                let hands_of = (e.entry.class == pe_seams::Class::Input).then_some(e.entry.author);
                let o = reach_probe::outcome_hash(&outcome, &fx);
                acc.seen.push((reach_probe::Seen { entry: e.id(), outcome: o, touched }, hands_of));
            }
            if acc.observe {
                // As the physics takes them below: the entry's body changes, then its pushes, then its throws.
                if acc.shadowing && !fx.changed.is_empty() {
                    acc.shadow_ops.push(self.shadow_reconcile(&fx.changed));
                }
                acc.shadow_ops.extend(fx.pushes.iter().copied().map(reach_probe::ShadowOp::Push));
                acc.shadow_ops.extend(fx.throws.iter().copied().map(reach_probe::ShadowOp::Throw));
            }
            if self.config.local == Some(e.entry.author) {
                acc.mine.extend(fx.pushes.iter().map(|p| p.object));
                acc.mine.extend(fx.throws.iter().map(|t| t.object));
                acc.mine.extend(&fx.grabs);
            }
            if self.telling.asks(live) && self.world.pe_world().is_some_and(|w| w.has_ranges()) {
                let by_old = e.entry.class == pe_seams::Class::Edit
                    && self.world.pe_world().is_some_and(|w| w.holds_all().is_some() && w.went_by_old());
                let lacking = matches!(outcome, Outcome::NotHere { .. });
                let world = self.world.pe_world().filter(|_| lacking || e.entry.class == pe_seams::Class::Input);
                let left = world.map(|w| (w.moves_a_gone_body(e), w.left_is(e))).unwrap_or_default();
                acc.acts.push(sending::Act::of(e, &outcome, by_old, left));
            }
            if let Some(acted) = &mut acc.acted {
                acted.take(e, self.world.pe_world().map_or(0, |w| w.counted().len()));
            }
            let id = e.id();
            let returned = outcome.clone();
            let record = StepRecord {
                entry: id,
                author: e.entry.author,
                class: e.entry.class,
                frame: f,
                outcome,
                corrected: false,
            };
            if live {
                self.outcomes.insert(id, (f, record.outcome.clone()));
                self.note(record, Seen::of(e));
            } else {
                self.scratch_records.insert(id, (record, Seen::of(e)));
            }
            acc.ids.push(id);
            acc.heads.push(Stepped { chain: e.entry.chain, seq: e.entry.seq, entry: id, prev: e.entry.prev });
            self.chain_authors.entry(e.entry.chain).or_insert(e.entry.author);
            if let Some(r) = acc.reads.as_mut().filter(|_| !fx.is_empty()) {
                let t = std::time::Instant::now();
                r.add(0, &fx);
                acc.digest_ns += costs::since(t);
            }
            // L4's masked chase: an entry the replaced history applied alike on unreached bodies only leaves them to
            // the parked state; any other touch of them is a violation (crate::l4mask).
            let apply_fx = match self.masked.as_deref_mut() {
                Some(m) => {
                    let physics: Vec<ObjectId> = (fx.changed.iter().map(|c| c.0))
                        .chain(fx.pushes.iter().map(|p| p.object))
                        .chain(fx.throws.iter().map(|t| t.object))
                        .collect();
                    let author = (e.entry.author, e.entry.class == pe_seams::Class::Edit);
                    // L4 (b)'s ruling C: every object tested walks to its owning body (none: itself, copy-side), in
                    // the world before the apply and in the world after it (C (3), @neon-reviewer's High 2): both
                    // owners count. `None` for an object that isn't there (made by this entry, or gone).
                    let (world, bodies) = (&self.world, &self.physics);
                    let walk =
                        |id: ObjectId| crate::l4mask::owner_walk(world, pre.as_ref(), |a| bodies.has_body(a), id);
                    let own = |v: &[ObjectId]| -> Vec<ObjectId> {
                        let mut o: Vec<ObjectId> = v.iter().flat_map(|&id| walk(id).owners()).collect();
                        o.sort_unstable();
                        o.dedup();
                        o
                    };
                    let crossed: Vec<ObjectId> = acc.seen.last().map_or_else(Vec::new, |(rec, _)| {
                        rec.touched.iter().flat_map(|&id| walk(id).crossed()).collect()
                    });
                    m.join(f, crossed);
                    let owned = acc.seen.last().map(|(rec, _)| reach_probe::Seen {
                        entry: rec.entry,
                        outcome: rec.outcome,
                        touched: own(&rec.touched),
                    });
                    let reads = reads.as_ref().map(|r| crate::world::EntryReads {
                        stale: own(&r.stale),
                        keyed: own(&r.keyed),
                        tables: r.tables.clone(),
                        wrote: r.wrote.as_deref().map(own),
                    });
                    let physics = own(&physics);
                    match (owned.as_ref(), reads.as_ref()) {
                        (Some(rec), Some(reads)) => m.entry(f, rec, &physics, reads, author),
                        _ => {
                            m.note(crate::l4mask::Violation::Refused, f);
                            false
                        }
                    }
                }
                None => true,
            };
            if !fx.is_empty() && apply_fx {
                let done = self.reconcile(f, &fx.changed);
                self.reconciled(f, live, done);
                for p in &fx.pushes {
                    self.faults += u64::from(bodies::push(&mut self.physics, self.origin, p).is_err());
                }
                // Throws, as the entry applies (world-model.md 8.1): the hold's joint is still there to say whether
                // the object is with the hand, and `hands::sync` removes it before the frame's physics step.
                for t in &fx.throws {
                    self.faults += u64::from(hands::throw(&mut self.physics, t, self.dt).is_err());
                }
            }
            returned
        }
    }

    /// The rest of [`Self::step`] once its entries are applied: logic, players, hands, physics, write-back, the
    /// frame's end and its root. Returns the root if the next frame is a cut frame.
    pub(crate) fn finish_frame(&mut self, acc: FrameStep, live: bool) -> Option<Hash> {
        let FrameStep {
            f,
            resimulated,
            probe,
            mut reads,
            step_t,
            mut stage,
            mut root_ns,
            mut scan_ns,
            mut physics_ns,
            mut keyframe_ns,
            mut digest_ns,
            t_entries,
            ids,
            acted,
            present,
            acts: about,
            heads,
            mine,
            observe,
            shadowing,
            log_entries,
            mut seen,
            mut shadow_ops,
        } = acc;
        self.stay_ended(f);
        let was = present.clone();
        self.stand_still(present);
        self.scripts_stand();
        let moved = |w: &pe_world::World| was.as_ref().is_some_and(|was| w.presences() != *was);
        let moved = self.world.pe_world().is_some_and(moved);
        self.note_wakes(f, moved, live);
        self.rows_fresh = false;
        let shadow_skip: Option<reach_probe::ShadowSkip> = None;
        let at = || probe.then(std::time::Instant::now);
        stage.entries = t_entries.map_or(0, costs::since).saturating_sub(digest_ns);
        let t_logic = at();
        let mut events = Vec::new();
        // E3: a scripted world's scripts may read `BodyState` rows. Where a re-step left the newest grid frame's rows
        // unwritten (the world was unscripted then; a code commit can make it scripted since), write them now, as an
        // in-order history has them, before any script runs (@design-reviewer's M1 on 096fc0f2).
        // A world scripted at that cut already has them (`write_motion`).
        if self.stale_rows.is_some() && self.stale_rows != self.world.motion_at() && self.world.scripted() {
            self.catch_up_rows();
        }
        self.stage_scripts.clear();
        self.ran = Default::default();
        self.shadow_logic.clear();
        self.put_answers(f);
        self.logic(f, Stage::LogicPrePhysics, live, &mut events);
        shadow_ops.append(&mut self.shadow_logic);
        stage.logic = t_logic.map_or(0, costs::since);
        let (t_movers, d_movers) = (at(), digest_ns);
        // The player bodies (world-model.md 8.2): each walked by the mover before the hands are driven, so a hand's
        // target is where its moved body puts it.
        if let Some(r) = reads.as_mut() {
            let t = std::time::Instant::now();
            for row in self.world.players() {
                r.add(1, &(row.body, row.feet, players::input(&row, &pe_physics::PLAYER)));
            }
            digest_ns += costs::since(t);
        }
        // The shadow's record of what the move reads (step 3a of the L4 build).
        let shadow_before = shadowing.then(|| {
            let players = self.world.players();
            let guesses = self.guessed(&players);
            (players, self.world.hands(), self.world.respawn_point(), guesses)
        });
        // L4's default-on piece 3: the world as the entries and the pre-physics logic left it (a copy-on-write save),
        // so the frame's other writers can be checked against what a masked chase serves from the replaced history.
        let non_entry_from = self.masked.is_some().then(|| self.world.save());
        self.faults += self.move_players();
        stage.movers = t_movers.map_or(0, costs::since).saturating_sub(digest_ns - d_movers);
        let (t_hands, d_hands, s_hands) = (at(), digest_ns, scan_ns);
        // The hand bodies for this frame, rebuilt from the world model's hands and the physics state (3.3).
        let mut hands = self.world.hands();
        // A previewed hand's body: driven to where a step of its pose and the coast since would have left it, and
        // given that coast's velocity after the step (below).
        let mut coasting = Vec::new();
        // A physics-based player's hands ride its body and take no preview (crate::hands).
        if live && !self.body_targets.is_empty() && !self.world.physical_players() {
            let hz = f64::from(self.rate.hz());
            for h in &mut hands {
                if let Some(&(stamp, end, at, d)) = self.body_targets.get(&h.hand)
                    && f < end
                {
                    let n = f.0.saturating_sub(stamp.0) as f64;
                    h.body_target = at.checked_add(pe_seams::Offset(d.map(|c| c * n))).ok();
                    coasting.push((h.hand, d.map(|c| (c * hz) as f32)));
                }
            }
        }
        if observe || log_entries {
            let players = self.world.players();
            for (s, author) in seen.iter_mut() {
                let Some(author) = author else { continue };
                s.touched.extend(hands.iter().filter(|h| h.owner == *author).map(|h| h.hand));
                s.touched.extend(players.iter().filter(|p| p.owner == *author).map(|p| p.body));
                s.touched.sort_unstable();
                s.touched.dedup();
            }
        }
        if log_entries && let Some(log) = self.entry_log.as_mut() {
            log.record(f, seen.iter().map(|(s, _)| s.clone()).collect());
        }
        if let Some(m) = self.masked.as_deref_mut() {
            let recs: Vec<reach_probe::Seen> = seen.iter().map(|(s, _)| s.clone()).collect();
            let (world, physics) = (&self.world, &self.physics);
            m.frame_end(f, &recs, |id| world.ancestry(id).into_iter().find(|&a| physics.has_body(a)).unwrap_or(id));
        }
        if let Some(r) = reads.as_mut() {
            let t = std::time::Instant::now();
            self.physics_reads(r, &hands);
            digest_ns += costs::since(t);
        }
        // And of what the hands' sync reads.
        let shadow_scene = shadow_before.map(|(players, hands_before, respawn, guesses)| reach_probe::ShadowScene {
            players,
            hands_before,
            respawn,
            guesses,
            hands: hands.clone(),
            inputs: hands::SyncInputs {
                owners: if self.world.physical_players() {
                    hands::player_bodies(&self.world.players())
                } else {
                    Vec::new()
                },
                claims: self.world.claims(),
                physical: self.world.physical(),
                gravity: self.world.settings().gravity,
            },
        });
        let grab_ns = probe.then_some(&mut scan_ns);
        self.passes.still = self.still_hands(&hands);
        let (faults, holds) =
            hands::sync(&self.world, &mut self.physics, &hands, self.origin, self.rate, f, grab_ns, &mut self.passes);
        self.faults += faults;
        let inner = (digest_ns - d_hands) + (scan_ns - s_hands);
        stage.hands = t_hands.map_or(0, costs::since).saturating_sub(inner);
        let t = probe.then(std::time::Instant::now);
        let awake_before = self.awake(&hands);
        let awake_seen = observe.then(|| awake_before.clone());
        // Growth by boxes: every body's box before the step (the boxes a step's first pairs are found from).
        let boxes_before = self.reach.as_ref().filter(|o| o.wants_boxes()).map(|_| self.physics.body_boxes());
        scan_ns += t.map_or(0, costs::since);
        let t = probe.then(std::time::Instant::now);
        // L4 piece 5: a step whose entries are logged with masked jobs on logs its physics too (crate::physlog).
        let phys_logged = log_entries && self.phys_log.is_some();
        if phys_logged {
            if self.physics.raw().couplings.is_none() {
                self.physics.set_couplings(true);
            }
            if self.physics.raw().moves.is_none() {
                self.physics.set_moves(true);
            }
        }
        if live && let Some(logs) = self.l4log.as_ref().map(|r| r.logs()) {
            // Whatever restore ran since, the logs are on for this step (L4 step 0).
            if logs.couplings && self.physics.raw().couplings.is_none() {
                self.physics.set_couplings(true);
            }
            if logs.moves && self.physics.raw().moves.is_none() {
                self.physics.set_moves(true);
            }
        }
        // L4 piece 5: a masked step's ghosts are where the replaced history's pair test saw the parked shapes in this
        // step (its move rows at f: the boxes its step's end before enlarged).
        if let Some(m) = self.masked.as_deref() {
            let rows = m.ghost_rows(f);
            let refused = rows.into_iter().any(|r| match r.bounds {
                Some(b) => self.physics.set_parked_shape_bounds(r.object, r.place, b.lower, b.upper).is_err(),
                None => true,
            });
            if refused {
                self.masked.as_deref_mut().expect("checked").note(crate::l4mask::Violation::Refused, f);
            }
        }
        self.faults += u64::from(holds.step(&mut self.physics, self.dt).is_err());
        if let Some(m) = self.masked.as_deref_mut() {
            // Growth (piece 5): each parked body a would-link names, and each the replaced history coupled with the
            // reach in this step, joins.
            let links = self.physics.take_would_links();
            m.join(f, links.iter().map(|l| l.parked));
            m.slice_joins(f);
        }
        // L4's stale-read audit: a reached body's pose composes with its ancestors' and descendants' (the write-back's
        // conversion to a local transform, an entry's placing): each parked one joins, so none is read at its K-era
        // pose. And a copy with scripts goes whole: a logic stage may read any object's pose.
        if let Some(m) = self.masked.as_deref() {
            let reach: Vec<ObjectId> = m.reach().iter().copied().collect();
            let kin = self.world.nesting_of(&reach);
            let scripted = self.world.scripted();
            let m = self.masked.as_deref_mut().expect("checked");
            match kin {
                Some(kin) => m.join(f, kin),
                None => m.note(crate::l4mask::Violation::Refused, f),
            }
            if scripted {
                m.note(crate::l4mask::Violation::Scripted, f);
            }
        }
        // The swept move carried out the correction to the target; the body leaves the frame at the velocity a step of
        // its pose would have left it coasting at, as a re-step does (ruling @coordinator-opus after @fable-reviewer).
        // No turn: the target keeps the newest pose's rotation, so the body leaves the frame not turning (the swept
        // step's angular velocity would be the correction's; @fable-reviewer's Low 1).
        for (hand, v) in coasting {
            if self.physics.has_body(hand) {
                self.faults += u64::from(self.physics.set_velocity(hand, v, [0.0; 3]).is_err());
            }
        }
        self.after_standing();
        self.mark_unheard(f, false);
        self.mark_looks(f);
        physics_ns += t.map_or(0, costs::since);
        let t_hits = at();
        let hits = self.step_hits(f, resimulated, &hands);
        stage.hits = t_hits.map_or(0, costs::since);
        let t = probe.then(std::time::Instant::now);
        self.write_back(awake_before, &hands);
        scan_ns += t.map_or(0, costs::since);
        let t_post = at();
        self.logic(f, Stage::LogicPostPhysics, live, &mut events);
        let shadow_post = std::mem::take(&mut self.shadow_logic);
        stage.logic += t_post.map_or(0, costs::since);
        let t_end = at();
        self.faults += u64::from(self.world.maintain_transforms());
        // Window 1 (zero tolerance): the player moves to `maintain_transforms`.
        if let Some(before) = non_entry_from {
            let t = std::time::Instant::now();
            self.check_non_entry_writes(f, &before);
            self.nonentry_ns[0] += u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
        }
        self.note_checks(f, mine, live);
        // A rung-1 replay below its cut steps exactly the cut's entries, for my root there: no preview (C4).
        if live {
            self.world.set_canonical(false);
        }
        // Window 2: `end_frame`, which writes outside the entries too (expiries, pending hand packs' poses, every player
        // row; @engine-architect's Medium on piece 3, and their ruling (A)).
        let t_w2 = self.masked.is_some().then(std::time::Instant::now);
        let end_from = self.masked.is_some().then(|| self.world.save());
        let mut w2 = t_w2.map_or(0, |t| t.elapsed().as_nanos());
        let acts = self.world.end_frame(f);
        self.mark_unheard(f, true);
        self.end_part();
        self.note_end(f);
        self.mark_what_moved(f);
        if let Some(before) = end_from {
            let t = std::time::Instant::now();
            self.check_end_frame_writes(f, &before);
            w2 += t.elapsed().as_nanos();
        }
        self.stops_here();
        self.nonentry_ns[1] += u64::try_from(w2).unwrap_or(u64::MAX);
        stage.end = t_end.map_or(0, costs::since);
        // The step's couplings and moves, drained once for every log that reads them (the physics log, step 0's
        // recorder and the reach observer).
        let l4logs = self.l4log.as_ref().map(|r| r.logs()).filter(|_| live);
        let t_drain = std::time::Instant::now();
        let want_ch = phys_logged || l4logs.is_some_and(|l| l.couplings);
        let mut drained_ch = want_ch.then(|| self.physics.couplings_changed());
        let drained_moves =
            if phys_logged || l4logs.is_some_and(|l| l.moves) { self.physics.take_moves() } else { Vec::new() };
        if phys_logged {
            let ch = drained_ch.as_ref().expect("drained");
            let mut frame = crate::physlog::PhysFrame::of(ch, drained_moves.clone());
            if let Some(m) = self.masked.as_deref() {
                // A masked copy's parked bodies neither move nor couple: their part is the replaced history's.
                m.merge_unreached(f, &mut frame);
            }
            self.phys_log.as_mut().expect("checked").record(f, frame);
        }
        if let Some(logs) = l4logs {
            let ch = if logs.couplings { drained_ch.clone().unwrap_or_default() } else { Default::default() };
            let moves = if logs.moves { drained_moves } else { Vec::new() };
            let ns = costs::since(t_drain);
            self.l4log.as_deref_mut().expect("checked").stepped(f, ch, moves, ns);
            if logs.rows && self.is_cut_frame(Frame(f.0 + 1)) {
                let t = std::time::Instant::now();
                let groups = self.physics.group_digests().unwrap_or_default();
                let ns = costs::since(t);
                self.l4log.as_deref_mut().expect("checked").row(Frame(f.0 + 1), &groups, ns);
            }
        }
        if self.reach.is_some() {
            let ch = drained_ch.take().unwrap_or_else(|| self.physics.couplings_changed());
            if let Some(awake) = awake_seen {
                let both = ch.began.iter().any(|p| ch.ended.contains(p));
                let active_after = both.then(|| self.physics.couplings_active());
                let states = self.reach.as_ref().is_some_and(|o| o.check()).then(|| {
                    let p = &self.physics;
                    p.objects().map(|id| (id, reach_probe::hash_of(&(p.pose(id).ok(), p.velocity(id).ok())))).collect()
                });
                let boxes = boxes_before.map(|mut before| {
                    for (id, after) in self.physics.body_boxes() {
                        before.entry(id).and_modify(|b| *b = b.union(after)).or_insert(after);
                    }
                    for &(player, area) in &ch.areas {
                        before.entry(player).and_modify(|b| *b = b.union(area)).or_insert(area);
                    }
                    (before, self.physics.islands())
                });
                let step = reach_probe::Step {
                    frame: f,
                    resimulated,
                    entries: seen.into_iter().map(|(s, _)| s).collect(),
                    began: ch.began,
                    ended: ch.ended,
                    reads: ch.read,
                    active_after,
                    awake,
                    scripts: std::mem::take(&mut self.stage_scripts),
                    states,
                    boxes,
                    shadow: reach_probe::ShadowFrame {
                        ops: shadow_ops,
                        post: shadow_post,
                        scene: shadow_scene,
                        skip: shadow_skip,
                    },
                    world_parts: self
                        .reach
                        .as_ref()
                        .is_some_and(|o| o.wants_world_at(f))
                        .then(|| self.physics.id_free_parts()),
                };
                if let Some(o) = self.reach.as_deref_mut() {
                    o.stepped(step);
                }
            }
        }
        let next = Frame(f.0 + 1);
        self.count_in(f, acted.as_ref(), live);
        self.vector.fold_frame(f, heads);
        self.frame = next;
        // E3 (re-solve step 2; diverge-eng/resolve-e3-design.md): a re-step takes no root on the
        // grid. A later rewind would likely replace it, and only a vote or finalize asks for it (`my_root`), which then
        // roots the cut from the keyframe saved here, kept until then (`Ring::owe`). A root's row write is a function
        // of the rows it is given, so a skipped one changes no later root, as long as no copy of a row outlives its
        // object (a tombstone holds none) and no edit's verdict reads one. Scripts may read those `BodyState` rows
        // between cuts, all but the digests, so a scripted world gets that much of them (`write_motion`, below).
        // (M2 F1c) Not at a signature frame, where the step takes its root: its record needs its own state's, and the live
        // root and the owed keyframe can both be gone before the floor reaches it when finality trails (a slow member's link: the floor
        // 2.5 s behind, the 16 live roots and the ring's thinned keyframes newer), so the frame would go unsigned. One
        // root each signature interval during a re-step.
        // A signature frame's is owed in a first step and a re-step alike where a thread takes it from the kept state
        // ([`sig_thread`]).
        let sig = next.0.is_multiple_of(self.sig_interval());
        let off_step = live && sig && self.is_cut_frame(next) && self.sig_roots_on();
        let owed =
            off_step || (live && resimulated && self.config.skip_replay_roots && self.is_cut_frame(next) && !sig);
        // (12-21 points 12 and 14) Nor at any other cut that isn't a signature frame, with `skip_unsigned_roots`: no one
        // asks for a root there since the vote's retirement (M2 F6). Its rows go unwritten as E3's do, and its keyframe
        // isn't owed: nothing will root it. The bundle-only diff writes its state's rows itself ([`with_rows`]).
        // Nor a copy at a cut its caller has no use for ([`Self::leave_out_root`]).
        let left_out = self.left_out.take() == Some(next) && !live;
        let unsigned = (left_out || live && !owed && !sig)
            && self.config.skip_unsigned_roots
            && !self.config.masked_jobs
            && self.is_cut_frame(next);
        if owed || unsigned {
            self.stale_rows = Some(next);
            self.shadow_owe(next);
            // A world without scripts has no reader for them, but a code commit at the next frame can bring one. It then finds
            // what changed since the rows were last written ([`Self::catch_up_rows`]), so here they are written only every
            // signature interval, in a first step, to keep that small; and where nothing says what they are from, as once
            // after a start. A roll-back over the last write takes the state back to the one before it, so what is older than
            // an interval is written in a re-step too: else roll-back after roll-back left the rows ever further behind. A
            // copy keeps no state to catch up from, so it writes them at each cut, on its own thread. So does any step where an
            // undelete brought objects back: the catch-up leaves out what came back after its cut. Not where a mask may keep
            // bodies out of the physics.
            let masked = self.config.masked_jobs || self.physics.parked().is_some();
            let behind = RowsFrom::of(&self.world).map(|from| next.0.saturating_sub(from.at.0));
            let due = !live || !resimulated && sig || behind.is_none_or(|frames| frames > self.sig_interval());
            let due = due || !self.world.brought_back().is_empty();
            if self.world.scripted() || !masked && due {
                let t = at();
                self.write_motion(next);
                stage.motion = t.map_or(0, costs::since);
            }
        }
        // M2 F6, step 4's fix 1 (@engine-architect): a masked chase roots only signature frames, where the replaced
        // history always took a root and wrote its record (above: a re-step's E3 skip spares them). A cut between has
        // a record only if a vote or finalize asked for its root, so rooting it would mostly end the job whole on
        // `row_missing`. The cut is left unrooted, and nothing owes it: the copy's keyframes here are parked states,
        // no cut's root. Its rows go unwritten as E3's do, so the key saved here is marked stale (never a P0 or a
        // rewind point). Under the vote, a wanted cut here goes unanswered by the job (`ReplicaConfig::masked_jobs`).
        // The last cut at or below P0 is rooted too: the handover takes the unreached objects' records from P0's
        // keyframe, whose rows that cut's root wrote (P0's key is never stale), so the reached ones' rows must be that
        // cut's as well, and its record is there for the same reason. That rests on P0 being unstale: a P0 taken stale,
        // with the handover writing P0's rows from its physics, would replace this root (@engine-architect). And the
        // copy keeps no state of its own while parked (pe-physics refuses its image), so a skipped cut's state is never
        // a rewind point: a masked rewind restores only keys handed from the live ring, never a stale one.
        let every = self.config.cut_every.max(1);
        let unrooted = self.masked.as_deref().is_some_and(|m| next.0 < m.p0.0 / every * every)
            && self.is_cut_frame(next)
            && !next.0.is_multiple_of(self.sig_interval());
        if unrooted {
            self.stale_rows = Some(next);
            self.masked.as_deref_mut().expect("masked").unrooted += 1;
        }
        // `None` at a cut frame whose physics read failed too: no root, so nothing is signed or kept there.
        let root = (self.is_cut_frame(next) && !owed && !unsigned && !unrooted).then(|| {
            let t = probe.then(std::time::Instant::now);
            let root = self.take_root();
            self.rows_fresh |= root.is_some();
            root_ns = t.map_or(0, costs::since);
            [stage.root_rows, stage.root_write, stage.root_hash] = self.root_split;
            root
        });
        // The live line owes a frame whose read failed as it does a skipped one: its keyframe is kept (below), so the
        // floor retakes a signature frame's root from it before passing the frame ([`Self::move_floor_to`]).
        let unread = live && root == Some(None);
        if unread {
            self.shadow_owe(next);
        }
        let root = root.flatten();
        // A body created in a masked step (by an entry, a logic stage or a player's arrival) is in no kept masked state
        // and no rewind's physics (@neon-reviewer): the job runs whole.
        if self.physics.added_while_parked() > 0
            && let Some(m) = self.masked.as_deref_mut()
        {
            m.note(crate::l4mask::Violation::Created, f);
        }
        // L4's masked chase ends at P0: the unreached objects' records become the live history's there, and the rest
        // of the world is unparked (crate::l4mask). Not while a join is pending (@neon-reviewer): the job rewinds
        // first, and a join on the last masked step would otherwise be handed over unseen.
        if self.masked.as_ref().is_some_and(|m| next >= m.p0 && m.pending_join().is_none()) {
            self.masked_handover(next);
        }
        // The root log (L4): the line's own roots, the live history's and a masked job's copy's.
        if root.is_some()
            && (live || self.entry_log_off_loop)
            && self.root_log.is_some()
            && let Some((groups, leaves)) = self.last_cut.take()
        {
            let rows = self.cut_rows_at(next);
            let log = self.root_log.as_mut().expect("checked");
            log.record(next, cut_record(groups, leaves, rows));
        }
        // (M2 F1) The state's heads at a signature frame, with the root just taken of that same state (or none yet,
        // where a thread takes it, `off_step`), unless the state is a preview's (C4, a late pose's), which no cut's root may come from.
        if live && next.0.is_multiple_of(self.sig_interval()) {
            let root = root.filter(|_| !self.preview_at_or_below(next));
            self.record_sig_heads(next, root);
        }
        let mut about = about;
        if let Some(a) = &acted {
            sending::name_cells(&mut about, a);
        }
        // Its end may be where the world begins to go by places: then who is near what is noted from this very frame on, which may be
        // one that is stated.
        self.begin_telling(live);
        self.telling.note_acted(next, acted);
        if !live {
            self.scratch_events.insert(f, events);
            self.scratch_acts.insert(f, acts);
            if !hits.is_empty() {
                self.scratch_hits.insert(f, hits);
            }
            if self.telling.asks(live) && self.masked.is_none() {
                let due = self.note_near(next, &about);
                self.note_whom(f, &about);
                let runs = self.note_runs(next);
                self.make_tells(next, due, runs);
            }
        } else {
            self.note_events(f, events, resimulated);
            self.note_acts(f, acts);
            self.note_hits(f, hits);
            self.stepped.insert(f, ids);
            let due = self.note_near(next, &about);
            self.note_whom(f, &about);
            let runs = self.note_runs(next);
            self.keep_to_tell(next);
            let kept = self.config.policy.takes(next) || self.is_cut_frame(next) || self.ring.is_asked(next);
            if kept || !due.is_empty() {
                let t = probe.then(std::time::Instant::now);
                self.keyframe(next);
                keyframe_ns += t.map_or(0, costs::since);
            }
            self.make_tells(next, due, runs);
            // (The bundle-only diff) My line's state at a running history job's base, as it now stands.
            if self.diff_pin.as_ref().is_some_and(|(at, _)| *at == next) {
                let mine = self.own_state(next);
                if let Some((_, pinned)) = self.diff_pin.as_mut() {
                    *pinned = mine;
                }
            }
            if owed || unread {
                let bytes = self.ring.get(next).map_or(0, |k| k.image.bytes());
                let sig = self.sig_interval();
                self.ring.owe(next, bytes, OWED_KEPT, OWED_BYTES, |f| f.0.is_multiple_of(sig));
            }
            if off_step && !self.preview_at_or_below(next) {
                self.sig_expect(next);
            }
            if let Some(root) = root {
                self.live.insert(next, root);
            }
            self.note_own_feet(next);
            if next > self.reached {
                self.check_a_resting_body();
                let (compared, wrong) = self.world.check_kept();
                self.reruns.kept_checked += compared;
                self.reruns.kept_wrong += wrong;
                self.faults += wrong;
            }
            self.reached = self.reached.max(next);
        }
        // With a probe that tracks bodies (`costs::probe_bodies`), every body's digest after this step, to compare
        // with the replaced history's (the reusable work), and the ring's bytes. The probe's own cost.
        let mut bodies = None;
        let mut ring = None;
        if self.costs.as_deref().is_some_and(costs::Probe::tracks_bodies) && live {
            let t = std::time::Instant::now();
            bodies = self.physics.body_digests().ok();
            let image = unique_bytes(self.ring.keys().map(|k| &*k.image));
            ring = Some((image, self.ring.owed_bytes()));
            digest_ns += costs::since(t);
        }
        if let Some(p) = self.costs.as_deref_mut() {
            let digest = reads.map(|r| r.finish()).filter(|_| !self.world.scripted());
            let step_ns = step_t.map_or(0, costs::since);
            let c =
                StepCost { root_ns, scan_ns, digest, step_ns, physics_ns, keyframe_ns, digest_ns, stage, bodies, ring };
            p.step(f, live, resimulated, root.is_some().then_some(next), c);
        }
        root
    }

    /// What this step's hand sync reads, for the replay costs' digest (crate::costs): whether each hand's body is
    /// physical, and a physical one's row; and the claims. An open hand with no body is only its id and `false`.
    fn physics_reads(&self, r: &mut PhysicsReads, hands: &[HandRow]) {
        let claims = self.world.claims();
        for h in hands {
            let physical = hands::is_physical(h, claims.iter().any(|c| c.hand == h.hand));
            r.add(2, &(h.hand, physical));
            if physical {
                r.add(3, h);
            }
        }
        r.add(4, &claims);
    }

    /// One logic stage (crate::logic): the runner over the world's scripts, then the physics effects of what they
    /// changed, acted on as an entry's are. Only a live step adds to the script counts.
    /// A reconcile of `changed` as the shadow replays it: the changes and the world model's body rows now, with a
    /// placed player body's feet.
    fn shadow_reconcile(&self, changed: &[(ObjectId, crate::world::Change)]) -> reach_probe::ShadowOp {
        let rows = changed.iter().map(|&(id, _)| (id, self.world.body(id))).collect();
        let feet = (changed.iter())
            .filter(|(_, c)| matches!(c, crate::world::Change::Placed))
            .filter_map(|&(id, _)| Some((id, bodies::BodyRows::player_feet(&self.world, id)?)))
            .collect();
        reach_probe::ShadowOp::Reconcile(Arc::new(reach_probe::ShadowReconcile {
            changed: changed.to_vec(),
            rows: bodies::RecordedRows { rows, feet },
        }))
    }

    fn logic(&mut self, f: Frame, stage: Stage, live: bool, events: &mut Vec<(ScriptEvent, Pos)>) {
        let said = self.said_of(f);
        let Some(runner) = self.runner.as_deref_mut() else { return };
        if !self.world.scripted() {
            if live {
                self.not_run.clear();
            }
            return;
        }
        let tells = self.telling.asks(live) && self.world.pe_world().is_some_and(|w| w.has_ranges());
        self.world.report_touches(self.reach.is_some() || self.diary.is_some() || tells);
        self.world.set_elsewhere(said);
        if self.scripts_miss_nothing {
            self.world.scripts_miss_nothing();
        }
        let mut out = self.world.logic_stage(f, stage, runner);
        self.ran.runs.append(&mut out.ran.runs);
        self.ran.onward.append(&mut out.ran.onward);
        self.ran.room = self.ran.room.into_iter().chain(out.ran.room).min();
        self.linking.lacks(std::mem::take(&mut out.ran.lacks));
        self.telling.counts.refused += u64::from(out.ran.refused);
        self.telling.counts.differs += u64::from(out.ran.differs);
        self.note_scripts(&out.scripts);
        if tells {
            self.telling.note_scripted(&out.scripts);
        }
        if self.reach.is_some() {
            self.stage_scripts.append(&mut out.scripts);
        }
        if live {
            if stage == Stage::LogicPrePhysics {
                self.not_run.clear();
            }
            let runner = self.runner.as_deref().expect("taken above");
            for a in &out.missing {
                let why = runner.why_missing(a).unwrap_or_else(|| "its runner gave no reason".to_string());
                self.not_run.insert(*a, why);
            }
            if !out.missing.is_empty() {
                let rows = self.world.script_activations();
                for a in &out.missing {
                    // A module held but not binding is the script's own fault, not a late module.
                    if let Some(&(_, module, _)) = rows.iter().find(|(asset, _, _)| asset == a)
                        && !runner.holds(&module)
                    {
                        self.missing_from.entry(module).or_insert(f);
                    }
                }
            }
        }
        if !out.effects.is_empty() {
            let changed = &out.effects.changed;
            if self.reach.as_ref().is_some_and(|o| o.shadowing()) && !changed.is_empty() {
                let op = self.shadow_reconcile(changed);
                self.shadow_logic.push(op);
            }
            let done = self.reconcile(f, changed);
            self.reconciled(f, live, done);
        }
        self.counters.fp_resets += out.fp_resets;
        self.script_counts.looks.add(&out.looks);
        self.faults += out.looks.missed + out.looks.near_missed;
        if live {
            self.script_counts.host_faults += u64::from(out.host_faults);
            self.script_counts.missing += out.missing.len() as u64;
        }
        events.extend(out.events);
    }

    /// Keeps frame `f`'s script effects from its live step (S5 `EffectKind::Script`): their keys are the same in every
    /// replay that emits the same events, so the view carries each once ([`Self::frame_effects`]).
    fn note_events(&mut self, f: Frame, events: Vec<(ScriptEvent, Pos)>, resimulated: bool) {
        if events.is_empty() && !self.fx.contains_key(&f) && !self.played.contains_key(&f) {
            return;
        }
        let mut ordinals: BTreeMap<(ObjectId, u64), u32> = BTreeMap::new();
        let list = (events.into_iter())
            .map(|(e, at)| {
                let kind = event_kind(&e.asset, &e.name);
                let n = ordinals.entry((e.object, kind)).or_insert(0);
                let ordinal = *n;
                *n += 1;
                let cause = EffectCause::Logic;
                let key = EffectKey { frame: f, cause, object: e.object, kind: EffectKind::Script(kind), ordinal };
                Effect { key, at, own: false, resimulated, trigger_arrived: None, data: Bytes::from(e.bytes) }
            })
            .collect();
        self.fx.insert(f, list);
        self.fx_stepped.insert(f);
    }

    /// The effects the next view carries (S5): for each frame stepped live since the last view, in frame order, those
    /// no view has carried yet, and the keys of carried ones its latest step no longer produced (`retracted`). Frames
    /// below the base frame, which no rollback reaches, are forgotten.
    fn frame_effects(&mut self) -> (Vec<Effect>, Vec<EffectKey>) {
        let (mut effects, mut retracted) = (Vec::new(), std::mem::take(&mut self.retract));
        for f in std::mem::take(&mut self.fx_stepped) {
            let now = self.fx.remove(&f).unwrap_or_default();
            let played = self.played.entry(f).or_default();
            let keys: BTreeSet<EffectKey> = now.iter().map(|e| e.key).collect();
            retracted.extend(played.iter().filter(|k| !keys.contains(k)).copied());
            played.retain(|k| keys.contains(k));
            effects.extend(now.into_iter().filter(|e| played.insert(e.key)));
        }
        // Every frame stepped since the last view was in `fx_stepped`: nothing is left to keep.
        debug_assert!(self.fx.is_empty(), "every frame with effects was stepped since the last view");
        // Rung 1 replays from Cv, which may be below the base frame, and compares what it steps with what was carried.
        let base = self.base_frame();
        let keep = self.rung1_low().min(base);
        self.played = self.played.split_off(&keep);
        self.played.retain(|_, keys| !keys.is_empty());
        (effects, retracted)
    }

    /// Keeps frame `f`'s activation records from its live step (S5 v1.8): the next view publishes them, as every view
    /// after a step of the frame does, and retracts what the frame no longer produces ([`Self::frame_activations`]).
    fn note_acts(&mut self, f: Frame, acts: Vec<Activation>) {
        if acts.is_empty() && !self.acts.contains_key(&f) && !self.acts_played.contains_key(&f) {
            return;
        }
        self.acts.insert(f, acts);
        self.acts_stepped.insert(f);
    }

    /// The activation records the next view carries (S5 v1.8). Like `changes`, every record of each frame stepped live
    /// since the last view, in frame order and each frame's in asset order, carried again whenever the frame is
    /// stepped again. A record supersedes the one with its key a view carried before, whatever its frame. With them,
    /// the keys views carried for those frames that no frame of this view produces any more, and those an import's
    /// history replaced (`activations_retracted`). The frames stepped while a re-simulation or a replay holds the view
    /// back all reach its next publication (@api-eng).
    fn frame_activations(&mut self) -> (Vec<Activation>, Vec<ActivationKey>) {
        let (mut records, mut gone) = (Vec::new(), std::mem::take(&mut self.acts_retract));
        for f in std::mem::take(&mut self.acts_stepped) {
            let now = self.acts.remove(&f).unwrap_or_default();
            let keys: BTreeSet<ActivationKey> = now.iter().map(|a| a.key).collect();
            let played = self.acts_played.entry(f).or_default();
            gone.extend(played.iter().filter(|k| !keys.contains(k)).copied());
            *played = keys;
            records.extend(now);
        }
        debug_assert!(self.acts.is_empty(), "every frame with activation records was stepped since the last view");
        let produced: BTreeSet<ActivationKey> = records.iter().map(|a| a.key).collect();
        let retracted: BTreeSet<ActivationKey> = gone.into_iter().filter(|k| !produced.contains(k)).collect();
        let base = self.base_frame();
        let mut keep = self.rung1_low().min(base);
        // P4b: a swap re-records the frames from a late entry up, as far back as the history's tail, so the keys views
        // carried there are kept for its retractions (activations are rare: a few keys).
        if self.rerun_install.is_some() && self.horizon.is_some() {
            keep = keep.min(self.tail());
        }
        self.acts_played = self.acts_played.split_off(&keep);
        self.acts_played.retain(|_, keys| !keys.is_empty());
        (records, retracted.into_iter().collect())
    }

    /// Keeps frame `f`'s collision hits from its live step for the next view, in place of an earlier step's (S5
    /// v1.11): a view carries each frame's hits as its latest step had them.
    fn note_hits(&mut self, f: Frame, hits: Vec<Hit>) {
        self.hits_low = Some(self.hits_low.map_or(f, |low| low.min(f)));
        if hits.is_empty() {
            self.hits.remove(&f);
        } else {
            self.hits.insert(f, hits);
        }
    }

    /// Frame `f`'s collision hits from the physics step just taken (S5 v1.11), as the view carries them: at world
    /// positions, with each side's part, the object whose `Shape` touched (the body's own, or a compound child's, by
    /// the physics' place for the shape in the body's row). A hand's part is the hand. A hit too far out to be a
    /// position is left out, though no world reaches that far.
    fn step_hits(&self, f: Frame, resimulated: bool, hands: &[HandRow]) -> Vec<Hit> {
        let raw = self.physics.hits();
        if raw.is_empty() {
            return Vec::new();
        }
        let sim_time = self.config.clock.host_time_of(f);
        let mut parts: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
        let mut part = |body: ObjectId, shape: u32| -> ObjectId {
            if hands::is_hand(hands, body) {
                return body;
            }
            let list = parts.entry(body).or_insert_with(|| match self.world.body(body) {
                Ok(Some(row)) => row.shapes.iter().map(|s| s.object).collect(),
                _ => Vec::new(),
            });
            list.get(shape as usize).copied().unwrap_or(body)
        };
        raw.into_iter()
            .filter_map(|h| {
                let at = self.origin.checked_add(Offset(h.point)).ok()?;
                let (part_a, part_b) = (part(h.a, h.shape_a), part(h.b, h.shape_b));
                Some(Hit {
                    frame: f,
                    sim_time,
                    resimulated,
                    a: h.a,
                    b: h.b,
                    part_a,
                    part_b,
                    at,
                    normal: h.normal,
                    speed: h.speed,
                })
            })
            .collect()
    }

    /// The frame's player moves (world-model.md 8.2; crate::players), after the pre-physics logic and before the
    /// hands: the players brought in line with the world model's rows, then each body walked by the mover in id order,
    /// and its moved feet written into the world model, so each of its hands' targets is the moved body's pose times
    /// the hand's place in the body. The step then carries each body to that pose, and the write-back writes it again.
    /// A body whose feet the move leaves more than [`players::VOID_DEPTH`] below the origin has fallen into the void:
    /// it is put back at the world's respawn point, at rest ([`players::respawn`]), in the same step on every replica.
    /// Whoever only falls here for want of the floor falls on ([`players::Back`]).
    /// Returns the faults: refused physics calls and poses out of range.
    fn move_players(&mut self) -> u64 {
        let mut rows = self.world.players();
        // L4's masked chase: a parked player is the replaced history's; only the reach's walk.
        if self.physics.parked().is_some() {
            rows.retain(|r| !self.physics.is_parked(r.body));
        }
        // Asked before anything moves: a player whose time stands still stays, and isn't gone.
        let running = self.who_run(rows.clone());
        let physical = self.world.physical_players();
        // A masked chase follows holds by their hand's body, and a physics-based player's are on its own: such a world's
        // jobs run whole until the reach follows them (A4's piece P4).
        if physical && let Some(m) = self.masked.as_deref_mut() {
            m.note(crate::l4mask::Violation::Refused, self.frame);
        }
        let mut faults = players::sync(&mut self.physics, &rows, self.origin, physical);
        if rows.is_empty() {
            return faults;
        }
        let (hands, claims) = (self.world.hands(), self.world.claims());
        let world = &self.world;
        let back = players::Back { to: &|| world.respawn_point(), guesses: &self.guessed(&running) };
        let moved = players::move_all(&mut self.physics, &running, &hands, &claims, self.origin, self.dt, &back);
        faults += moved.faults;
        self.world.write_grounds(&moved.grounds);
        let poses = moved.poses;
        faults += self.world.write_poses(&poses).len() as u64;
        faults + self.let_fallen_go(&moved.fell)
    }

    /// Those of these players' bodies that are a guess here.
    fn guessed(&self, players: &[PlayerRow]) -> Vec<ObjectId> {
        let Some(open) = self.world.part_world().map(pe_world::World::open) else { return Vec::new() };
        players.iter().map(|r| r.body).filter(|b| open.things.contains_key(b)).collect()
    }

    /// The awake bodies of world objects: hand bodies are the replica's own (3.3).
    fn awake(&self, hands: &[HandRow]) -> Vec<ObjectId> {
        // L4's masked chase: a parked body (a held kinematic stays in the awake set) is never written back.
        let masked = self.physics.parked().is_some();
        let kept = |id: &ObjectId| !masked || !self.physics.is_parked(*id);
        let awake = self.physics.awake_objects();
        debug_assert!(
            awake.iter().copied().eq(self.physics.objects().filter(|&id| self.physics.is_awake(id).unwrap_or(false))),
            "the awake set isn't the awake bodies"
        );
        awake.into_iter().filter(|id| !hands::is_hand(hands, *id) && kept(id)).collect()
    }

    /// Keep the local member's feet at the newest frame the live line has stepped, and count how far a re-step of that
    /// frame moved them ([`pe_seams::OwnFeet`]): the snap the player sees. A respawn or a teleport heard late counts,
    /// as it is one. Called for `at`, before `reached` moves.
    fn note_own_feet(&mut self, at: Frame) {
        if at < self.reached {
            return;
        }
        let Some(me) = self.config.local else { return };
        let feet = self.world.players().into_iter().find(|r| r.owner == me).map(|r| r.feet);
        let (last, counts) = &mut self.own_feet;
        if let (Some((f, was)), Some(now)) = (*last, feet)
            && f == at
        {
            let by = (now - was).0.iter().map(|c| c * c).sum::<f64>().sqrt();
            if by > 1.0e-3 {
                counts.corrections += 1;
                counts.large += u64::from(by > 0.05);
                counts.max_m = counts.max_m.max(by);
                counts.total_m += by;
            }
        }
        *last = feet.map(|p| (at, p));
    }

    /// Step 7: every body that moved writes its pose into the world model, in id order. A body awake before or after
    /// the step moved (one that fell asleep at the end of it too); static and sleeping bodies did not. A pose out of
    /// range is not written: the body stops at its last valid pose, the one its row still holds.
    fn write_back(&mut self, awake_before: Vec<ObjectId>, hands: &[HandRow]) {
        let mut moved = awake_before;
        moved.extend(self.awake(hands));
        moved.sort_unstable();
        moved.dedup();
        let (mut poses, mut refused) = (Vec::with_capacity(moved.len()), Vec::new());
        for id in moved {
            let Ok(pose) = self.physics.pose(id) else {
                self.faults += 1;
                continue;
            };
            let within = pose.position.iter().all(|c| c.abs() <= pe_physics::limits::MAX_POSITION);
            match self.origin.checked_add(Offset(pose.position)).ok().filter(|_| within) {
                Some(pos) => poses.push((id, pos, pose.rotation)),
                None => refused.push(id),
            }
        }
        // One batch, so pe-world converts every pose against the frame's final parents (@world-model).
        refused.extend(self.world.write_poses(&poses));
        refused.sort_unstable();
        for id in refused {
            self.stopped += 1;
            match self.world.body(id) {
                Ok(Some(row)) => {
                    let last = Pose { position: (row.pos - self.origin).0, rotation: row.rotation };
                    self.faults += u64::from(self.physics.set_state(id, last, [0.0; 3], [0.0; 3]).is_err());
                }
                Ok(None) => {}
                // A body in the physics whose row cannot be built (2.1): it cannot be put back.
                Err(_) => self.faults += 1,
            }
        }
    }

    /// Step 10, at a cut frame: every bound body's `BodyState` and the domain's `physics_global`, then the root.
    /// `None` where the physics read failed ([`Self::take_root_at`]).
    fn take_root(&mut self) -> Option<Hash> {
        self.take_root_at(self.frame)
    }

    /// [`Self::take_root`] for the physics world as frame `frame`'s (the shadow's frame; an import's cut).
    ///
    /// `None` when the physics read under it fails (its rows or its check hash, full review core 3): the world
    /// model's rows there would be the last ones written, so no root is taken from them, to be signed, compared or
    /// served. It is a fault ([`Self::unreadable_roots`]), and `frame`'s rows stay owed (`stale_rows`): the live line
    /// catches them up from its keyframe before a script reads them, and work off it ends
    /// ([`Self::unreadable_since`]).
    ///
    /// It serializes no transfer of the physics. A snapshot of the state makes its own ([`Self::scratch_finish`]), and a
    /// swap brings one.
    pub(crate) fn take_root_at(&mut self, frame: Frame) -> Option<Hash> {
        let probe = self.costs.is_some();
        let at = || probe.then(std::time::Instant::now);
        let t_rows = at();
        #[cfg(test)]
        let fault = self.read_fault == Some(frame);
        #[cfg(test)]
        if fault {
            self.read_fault = None;
        }
        let rows = if self.masked.is_some() { self.masked_rows(frame) } else { self.physics_rows() };
        #[cfg(test)]
        let rows = if fault { Err(PhysicsError::InvalidValue("a test's failed read")) } else { rows };
        let Ok((rows, part)) = rows else {
            self.note_unreadable(frame);
            self.taken = None;
            self.stale_rows = Some(frame);
            // A masked copy's chase can't vouch for a frame it couldn't root: the job runs whole, as for a refused
            // masked root's rows.
            if let Some(m) = self.masked.as_deref_mut() {
                m.note(crate::l4mask::Violation::Refused, frame);
            }
            return None;
        };
        let global = part.global;
        self.last_global = Some(global);
        self.shadow_note(frame);
        let t_write = at();
        self.world.write_physics(&rows, &part);
        if self.root_log.is_some() {
            let (groups, leaves) = (self.cut_groups.take(), self.world.take_cut_leaves().map(Arc::unwrap_or_clone));
            self.last_cut = groups.zip(leaves);
        }
        let t_hash = at();
        let side = self.masked.as_deref().map(|m| self.leaf_side(m.leafed())).unwrap_or_default();
        // L4 (b), ruling E: the copy's own object-keyed rows, whose leaf-side ones the replaced history's replace.
        let copy_rows = if self.masked.is_some() { W::object_rows_of(&self.world.save()) } else { None };
        let root = match self.masked.as_deref_mut().map(|m| (m.leaves_at(frame, &side), m)) {
            Some((Some(leaves), m)) => {
                let rows = match &copy_rows {
                    Some(copy) => m.rows_at(frame, &side, copy),
                    None => {
                        m.note(crate::l4mask::Violation::Refused, frame);
                        None
                    }
                };
                // The copy's own root log takes the leaf-side objects' listing from the live record there.
                if let Some((_, l)) = self.last_cut.as_mut() {
                    let on = |id: &ObjectId| side.binary_search(id).is_ok();
                    l.retain(|(id, _)| !on(id));
                    if let Some(r) = m.record_at(frame) {
                        l.extend(r.leaves.iter().filter(|(id, _)| on(id)).copied());
                    }
                    l.sort_by_key(|(id, _)| *id);
                }
                match rows.and_then(|rows| self.world.root_with(&leaves, &rows)) {
                    Some(root) => root,
                    None => {
                        self.masked.as_deref_mut().expect("masked").note(crate::l4mask::Violation::Refused, frame);
                        self.world.root()
                    }
                }
            }
            Some((None, m)) => {
                m.row_missing_why = m.no_record.get(&frame).cloned();
                m.note(crate::l4mask::Violation::RowMissing, frame);
                self.world.root()
            }
            None => self.world.root(),
        };
        if let (Some(r), Some(h)) = (t_rows, t_hash) {
            let w = t_write.unwrap_or(h);
            self.root_split = [
                u64::try_from((w - r).as_nanos()).unwrap_or(u64::MAX),
                u64::try_from((h - w).as_nanos()).unwrap_or(u64::MAX),
                costs::since(h),
            ];
        }
        self.taken = Some(Taken { frame: self.frame, root, global });
        self.stale_rows = None;
        Some(root)
    }

    /// At cut `at` of a world with scripts, with no root taken there: what a script reads of each body (its speed, sleep
    /// timer and awake flag, and that it has a row at all), as the root's own row write has them, without the digests. So
    /// a script reads the same on a machine that roots the cut, on one that doesn't, and in every re-step, and the cut
    /// hashes nothing. A failed physics read is a fault, as under a root; the rows stay an older cut's then, and the next
    /// logic stage writes them from the keyframe saved here ([`Self::catch_up_rows`]).
    fn write_motion(&mut self, at: Frame) {
        #[cfg(test)]
        if self.read_fault == Some(at) {
            self.read_fault = None;
            self.note_unreadable(at);
            return;
        }
        let hands = self.world.hands();
        // The rows held are those of the last write or newer ones, so a body that hasn't changed since a state of this line
        // at or before that write has its row. An older state only names more bodies. A copy without a note has its base.
        let base = self.copy_base.as_ref().map(|(at, key)| (*at, key));
        let from = RowsFrom::of(&self.world);
        let since = (from.map(|from| (from.at, &from.image)))
            .or_else(|| base.filter(|(at, _)| self.world.motion_at().is_some_and(|c| *at <= c)))
            .map(|(at, key)| (at, key.clone()));
        let hands_changed = from.map_or(Vec::new(), |from| from.hands_changed(&hands));
        let Some(mut changed) = since.as_ref().and_then(|(_, key)| self.physics.changed_from(key)) else {
            match motion_rows(&self.physics, &hands) {
                Ok(rows) => {
                    self.motion_read += rows.len() as u64;
                    self.world.write_motion(&rows, at);
                    self.rows_fresh = true;
                }
                Err(_) => self.note_unreadable(at),
            }
            return;
        };
        changed.extend(hands_changed);
        changed.extend(self.world.brought_back().iter());
        self.motion_read += changed.len() as u64;
        let row = |id: ObjectId| {
            let bound = self.physics.has_body(id) && has_row(&self.physics, &hands, id);
            Ok((id, bound.then(|| body_row(&self.physics, id, [0; 32])).transpose()?))
        };
        match changed.into_iter().map(row).collect::<Result<Vec<_>, PhysicsError>>() {
            Ok(rows) => {
                self.world.write_motion_of(&rows, at);
                self.rows_fresh = true;
                // Until this state's own keyframe is saved ([`Self::keyframe`]), and in a copy, which saves none.
                if let Some((at, key)) = &since {
                    RowsFrom::note(&mut self.world, (*at, key), false);
                }
            }
            // The rows stay the last write's, and so does its note.
            Err(_) => self.note_unreadable(at),
        }
        if self.config.check_kept_view {
            let anew = motion_rows(&self.physics, &hands).unwrap_or_default();
            assert!(self.world.motion_is(&anew), "cut {}: a body changed and its row wasn't written", at.0);
        }
        self.check_motion_rows(at, &hands);
    }

    /// A few of the bodies' rows as [`Self::write_motion`] left them, and as many of the rows there are, against the physics,
    /// going round: a change it wasn't told of would otherwise be read by scripts here and by nobody else. A wrong one is a
    /// fault, and every row is written.
    fn check_motion_rows(&mut self, at: Frame, hands: &[HandRow]) {
        const COMPARED: usize = 4;
        let bodies = self.physics.objects_after(self.motion_rows_at[0], COMPARED);
        let rows = self.world.motion_rows_after(self.motion_rows_at[1], COMPARED);
        self.motion_rows_at = [&bodies, &rows].map(|ids| ids.last().copied().filter(|_| ids.len() == COMPARED));
        let compared = (bodies.len() + rows.len()) as u64;
        let ids: BTreeSet<ObjectId> = bodies.into_iter().chain(rows).collect();
        let right = |id: &ObjectId| {
            let row = has_row(&self.physics, hands, *id).then(|| body_row(&self.physics, *id, [0; 32]).ok()).flatten();
            self.world.motion_row_is(*id, row)
        };
        let wrong = ids.iter().filter(|id| !right(id)).count() as u64;
        self.faults += wrong;
        // Nobody reads a copy's own counts once its job has ended: the live replica collects them where it does what stands by.
        match &self.stands_by {
            Some(spare) => spare.note_rows(compared, wrong),
            None => {
                self.reruns.leaves_checked += compared;
                self.reruns.leaves_wrong += wrong;
            }
        }
        if wrong == 0 {
            return;
        }
        match motion_rows(&self.physics, hands) {
            Ok(rows) => self.world.write_motion(&rows, at),
            Err(_) => self.note_unreadable(at),
        }
    }

    /// The bodies [`Self::write_motion`] has looked at, and how often [`Self::catch_up_rows`] went back for a whole cut's
    /// rows.
    #[doc(hidden)]
    pub fn motion_counts(&self) -> (u64, u64) {
        (self.motion_read, self.rows_caught_up)
    }

    /// The frame of the keyframe that the live world's body rows are noted to be from.
    #[doc(hidden)]
    pub fn rows_noted_at(&self) -> Option<Frame> {
        RowsFrom::of(&self.world).map(|from| from.at)
    }

    /// The physics couldn't be read at cut `at`: a fault ([`Self::unreadable_roots`]).
    fn note_unreadable(&mut self, at: Frame) {
        self.faults += 1;
        self.unreadable.count += 1;
        self.unreadable.first = Some(self.unreadable.first.map_or(at, |f| f.min(at)));
        self.unreadable.last = Some(self.unreadable.last.map_or(at, |f| f.max(at)));
    }

    /// Write grid frame `stale_rows`'s `BodyState` rows and `physics_global` into the world model, from the keyframe
    /// saved there (E3): the rows an in-order history's root wrote at that frame. Everything else is put back. A
    /// keyframe that is gone, or a refused restore, is a fault: the ring keeps it while anything depends on it.
    fn catch_up_rows(&mut self) {
        let Some(c) = self.stale_rows.take() else { return };
        let Some(key) = self.ring.get(c).cloned() else {
            self.rows_caught_up += 1;
            self.faults += 1;
            return;
        };
        // What came back since that cut has no row until the next one, as on a machine that wrote them there.
        let back = self.world.brought_back();
        let world = self.world.save();
        self.world.restore(&key.world);
        let hands = self.world.hands();
        self.world.restore(&world);
        // From what they were written from, where it is known: only what changed between the two states. As at a cut
        // ([`Self::write_motion`]) the digests stay an older root's, so the rows still count as unwritten for one.
        let rows = RowsFrom::of(&self.world).filter(|from| from.exact).and_then(|from| {
            let (Keyframe::Grouped(now), Keyframe::Grouped(before)) = (&*key.image, &*from.image) else { return None };
            let mut rows = now.body_rows_since(Some(before));
            rows.extend(from.hands_changed(&hands).into_iter().map(|id| (id, now.body_row(id))));
            let rows = rows.into_iter().filter(|(id, _)| !back.contains(id));
            Some(rows.map(|(id, row)| (id, saved_row(&hands, id, row))).collect::<Vec<_>>())
        });
        if let Some(rows) = rows {
            self.motion_read += rows.len() as u64;
            self.world.write_motion_of(&rows, c);
            RowsFrom::note(&mut self.world, (c, &key.image), true);
            self.stale_rows = Some(c);
            if self.config.check_kept_view {
                let mut anew = saved_rows(&key.image, &hands).map(|(rows, _)| rows).unwrap_or_default();
                anew.retain(|(id, _)| !back.contains(id));
                assert!(self.world.motion_is(&anew), "cut {}: a body changed and its row wasn't caught up", c.0);
            }
            self.world.note_brought_back(back);
            return;
        }
        self.rows_caught_up += 1;
        if self.root_log.is_none() {
            self.world.restore(&key.world);
            let rows = saved_rows(&key.image, &self.world.hands());
            self.world.restore(&world);
            if let Some((mut rows, part)) = rows {
                rows.retain(|(id, _)| !back.contains(id));
                self.world.write_physics(&rows, &part);
                RowsFrom::note(&mut self.world, (c, &key.image), true);
                self.world.note_brought_back(back);
                return;
            }
        }
        let Ok(aside) = self.physics.set_aside() else {
            self.faults += 1;
            return;
        };
        let log = self.physics.suspend_couplings();
        self.world.restore(&key.world);
        let restored = self.physics.restore_keyframe(&key.image).is_ok();
        let rows = if restored { self.physics_rows().ok() } else { None };
        if rows.is_some() {
            self.shadow_note(c);
        }
        let restored = self.physics.put_back(&aside).is_ok();
        self.physics.resume_couplings(log);
        self.world.restore(&world);
        match rows {
            Some((mut rows, part)) if restored => {
                rows.retain(|(id, _)| !back.contains(id));
                self.world.write_physics(&rows, &part);
                self.world.note_brought_back(back);
            }
            _ => self.faults += 1,
        }
        // A row write outside a root (L4's root log): its refreshed leaves belong to no cut's delta, so the logs cover
        // only from here (a masked job based below runs whole). Only a scripted world catches up rows.
        if self.root_log.is_some() {
            self.cut_groups = None;
            let _ = self.world.take_cut_leaves();
            self.entry_log_from = self.entry_log_from.max(self.frame);
        }
    }

    /// Every bound body's `BodyState` row, and L1's id-free `physics_hash` (replica.md 5.1).
    fn physics_rows(&mut self) -> Result<PhysicsRows, PhysicsError> {
        let rows = body_rows(&self.physics, &self.world.hands())?;
        let part = if self.root_log.is_some() {
            // One encoding for the hash and the groups it composes (the root log's). Masked jobs have no root by cell.
            let (hash, _, groups) = self.physics.physics_hash_and_groups()?;
            self.cut_groups = Some(groups);
            Hash(hash).into()
        } else {
            PhysicsPart::from(&self.physics.physics_tree()?)
        };
        Ok((rows, part))
    }

    /// L4 (b), ruling E: the record's object-keyed table rows at cut `at`. A masked copy's are the ones its root there
    /// made ([`crate::l4mask::Masked::rows_at`]): it never takes, so its base stays K's (@fable-reviewer's change 2).
    /// Any other state takes: the rows that differ from its cut base, which become the base. `Unknown` when neither
    /// gives rows. Timed and sized for the L4 log.
    fn cut_rows_at(&mut self, at: Frame) -> crate::world::CutRowsRec {
        let t = std::time::Instant::now();
        let unknown =
            || crate::world::CutRowsRec { take: None, base: crate::world::RowsBaseRec::Unknown, rows: Vec::new() };
        let rows = match self.masked.as_deref_mut() {
            Some(m) => m.take_copy_rows(at).unwrap_or_else(unknown),
            None => self.world.take_cut_rows(at).unwrap_or_else(unknown),
        };
        let ns = costs::since(t);
        if let Some(l) = self.l4log.as_deref_mut() {
            l.root_rows(
                rows.rows.len(),
                rows.rows.iter().map(crate::world::TableRowRec::bytes).sum(),
                u32::try_from(ns).unwrap_or(u32::MAX),
            );
        }
        rows
    }

    /// L4 (b), ruling C: the copy's leaf-side objects (an object whose owning body, the first of its ancestors the
    /// physics has a body for, is parked), in id order.
    /// L4's default-on piece 3 (@engine-architect's ruling (c)): the writes this masked frame made outside its entries,
    /// from the player moves to `maintain_transforms` (`before` is the world as the entries left it). One to an object
    /// a leafed body owns (walked in either world, as ruling C's owner walk does), or to an object-keyed table row of
    /// one, sends the job whole as [`crate::l4mask::Violation::NonEntryWrite`]; so does a model that can't tell.
    fn check_non_entry_writes(&mut self, f: Frame, before: &W::Saved) {
        let Some(m) = self.masked.as_deref() else { return };
        let leafed = m.leafed();
        let owner = |anc: Vec<ObjectId>| anc.into_iter().find(|&a| self.physics.has_body(a));
        let owned = |id: ObjectId| {
            owner(self.world.ancestry(id)).is_some_and(|b| leafed.contains(&b))
                || owner(W::ancestry_in(before, id)).is_some_and(|b| leafed.contains(&b))
        };
        let hit = match self.world.written_since(before, &owned) {
            Some(written) => written.into_iter().any(owned),
            None => true,
        };
        if hit {
            self.masked.as_deref_mut().expect("masked").note(crate::l4mask::Violation::NonEntryWrite, f);
        }
    }

    /// L4's default-on piece 3, window 2 (@engine-architect's ruling (A), then (i)): the writes `end_frame` made
    /// (`before` is the world just before it). What it writes to a leaf-sourced record is stale-derived, in a record
    /// that is stale already (a parked body's `Transform` stays K's): the player row's `moved` and `prev_feet` come
    /// from it, a hand's local `Transform` is placed against it (its world pose is the pack's), and a standing body's
    /// ground row lapses, since the copy's physics never renews it. The soundness is the stale-read argument, not
    /// equality with the replaced history (the rule of record is section 7 of @engine-architect's L4 design note: a
    /// new reader of these fields goes there first). Before P0 the only readers are entries, whose reads of these
    /// records are stale reads and go through L4 (b)'s test (exempt or join), and `end_frame` itself. Roots take the
    /// leaf-sourced leaves and rows from the root log, `move_players` skips parked bodies, the physics keeps them
    /// parked, a logic stage sends the job whole, and P0 replaces every such record and row.
    ///
    /// That holds while everything `end_frame` read for the record is the replaced history's or stale the same way:
    /// the record and its owner's rows, the hand's existence (an edit deleting a hand reaches it), the ancestry
    /// `place`, `place_in_body` and `world_transform` walk, the inputs-table rows keyed by it (packs, body packs,
    /// moves, grounds, claims, cooldowns, fingers: only entries write those, and one that differs touching a
    /// leaf-sourced object joins it), the frame and the settings. So such a write is counted (`end_frame_writes`)
    /// unless one of those is
    /// dirty: a reached or dirty object in its ancestry (itself and its owner included), or a failing edit that may
    /// have written any table ([`crate::l4mask::Masked::end_frame_clean`]). A dirty one, or a model that
    /// can't tell, sends the job whole ([`crate::l4mask::Violation::NonEntryWrite`]).
    fn check_end_frame_writes(&mut self, f: Frame, before: &W::Saved) {
        let Some(m) = self.masked.as_deref() else { return };
        let leafed = m.leafed();
        let owner = |anc: Vec<ObjectId>| anc.into_iter().find(|&a| self.physics.has_body(a));
        let owned = |id: ObjectId| {
            owner(self.world.ancestry(id)).is_some_and(|b| leafed.contains(&b))
                || owner(W::ancestry_in(before, id)).is_some_and(|b| leafed.contains(&b))
        };
        let (clean, hit) = match self.world.written_since(before, &owned) {
            Some(written) => {
                let (mut clean, mut hit) = (Vec::new(), false);
                for id in written.into_iter().filter(|&id| owned(id)) {
                    let anc = self.world.ancestry(id).into_iter().chain(W::ancestry_in(before, id)).chain([id]);
                    if m.end_frame_clean(anc) {
                        clean.push(id);
                    } else {
                        hit = true;
                    }
                }
                (clean, hit)
            }
            None => (Vec::new(), true),
        };
        self.end_frame_writes += clean.len() as u64;
        let check = self.config.masked_check;
        let m = self.masked.as_deref_mut().expect("masked");
        m.end_frame_last = clean;
        m.end_frame_from = check.then(|| before.clone());
        if hit {
            m.note(crate::l4mask::Violation::NonEntryWrite, f);
        }
    }

    /// The leaf-sourced objects the last masked frame's `end_frame` wrote cleanly (window 2), for
    /// [`crate::ReplicaConfig::masked_check`]'s comparison with the whole copy.
    pub(crate) fn end_frame_last(&self) -> &[ObjectId] {
        self.masked.as_deref().map_or(&[], |m| m.end_frame_last.as_slice())
    }

    /// The world just before the last masked frame's `end_frame`, with the check on.
    pub(crate) fn end_frame_from(&self) -> Option<&W::Saved> {
        self.masked.as_deref().and_then(|m| m.end_frame_from.as_ref())
    }

    /// Whether `id` is a hand of this world model's.
    pub(crate) fn is_hand(&self, id: ObjectId) -> bool {
        hands::is_hand(&self.world.hands(), id)
    }

    pub(crate) fn masked_row_missing_why(&self) -> Option<String> {
        self.masked.as_deref().and_then(|m| m.row_missing_why.clone())
    }

    /// A masked chase's reached and leaf-sourced bodies now, while it chases.
    pub(crate) fn masked_sizes(&self) -> Option<(usize, usize)> {
        self.masked.as_deref().map(|m| (m.reach().len(), m.leafed().len()))
    }

    /// Piece 3's two windows' time so far ([`crate::rerun::JobCost::windows_ns`]).
    pub(crate) fn nonentry_ns(&self) -> [u64; 2] {
        self.nonentry_ns
    }

    /// Window 2's clean writes so far, rewinds' frames counted again.
    pub(crate) fn end_frame_writes(&self) -> u64 {
        self.end_frame_writes
    }

    fn leaf_side(&self, leafed: &BTreeSet<ObjectId>) -> Vec<ObjectId> {
        let owner = |anc: Vec<ObjectId>| anc.into_iter().find(|&a| self.physics.has_body(a));
        (self.world.object_ids().into_iter())
            .filter(|&id| owner(self.world.ancestry(id)).is_some_and(|b| leafed.contains(&b)))
            .collect()
    }

    /// [`Self::leaf_side`] with `other`'s leaf-side objects (walked in `other`'s own tree), in id order.
    fn leaf_side_with(&self, leafed: &BTreeSet<ObjectId>, other: &W::Saved) -> Vec<ObjectId> {
        let owner = |anc: Vec<ObjectId>| anc.into_iter().find(|&a| self.physics.has_body(a));
        let theirs = (W::objects_in(other).into_iter())
            .filter(|&id| owner(W::ancestry_in(other, id)).is_some_and(|b| leafed.contains(&b)));
        let all: BTreeSet<ObjectId> = self.leaf_side(leafed).into_iter().chain(theirs).collect();
        all.into_iter().collect()
    }

    /// The objects `bodies` own in this copy and in `other` (each walked in its own tree), `bodies` among them, in id
    /// order (ruling C (2): a join refreshes them).
    fn owned_by(&self, bodies: &BTreeSet<ObjectId>, other: &W::Saved) -> Vec<ObjectId> {
        let owner = |anc: Vec<ObjectId>| anc.into_iter().find(|&a| self.physics.has_body(a));
        let ours = (self.world.object_ids().into_iter())
            .filter(|&id| owner(self.world.ancestry(id)).is_some_and(|b| bodies.contains(&b)));
        let theirs = (W::objects_in(other).into_iter())
            .filter(|&id| owner(W::ancestry_in(other, id)).is_some_and(|b| bodies.contains(&b)));
        let all: BTreeSet<ObjectId> = ours.chain(theirs).chain(bodies.iter().copied()).collect();
        all.into_iter().collect()
    }

    /// A masked chase reached P0 (`at`): the leaf-sourced objects take P0's records, the physics unparks, and the
    /// copy steps whole from here.
    fn masked_handover(&mut self, at: Frame) {
        let Some(m) = self.masked.take() else { return };
        debug_assert!(m.pending_join().is_none(), "a masked handover with a join pending at {at:?}");
        // L4 (b), ruling C (4) and E: every leaf-side object, of the copy and of P0's world (each walked in its own
        // tree), takes P0's record and the table rows keyed by it.
        let ids = self.leaf_side_with(m.leafed(), &m.handed.p0_world);
        let mut violation = m.violation.map(|(v, _)| v);
        if violation.is_none()
            && !(self.world.copy_objects_from(&m.handed.p0_world, &ids)
                && self.world.copy_table_rows_from(&m.handed.p0_world, &ids))
        {
            violation = Some(crate::l4mask::Violation::Refused);
        }
        if self.physics.unpark().is_err() {
            violation = violation.or(Some(crate::l4mask::Violation::Refused));
        }
        self.masked_end = Some(MaskedEnd {
            at,
            violation,
            reach: m.reach().len(),
            leafed: ids.len(),
            skipped: m.skipped,
            applied: m.applied,
            stale_reads: (m.stale_read_entries, m.stale_read_objects.len()),
            read_exempt: m.read_exempt,
            read_joined: m.read_joined,
            end_frame_leaf_writes: self.end_frame_writes,
            unrooted: m.unrooted,
            row_state_bytes: m.row_state_bytes(),
        });
    }

    /// A masked chase starts on this copy at its frame (K): its reach is unparked, the rest parked.
    pub(crate) fn set_masked(&mut self, m: crate::l4mask::Masked<W::Saved>) {
        self.masked = Some(Box::new(m));
        self.end_frame_writes = 0;
        self.nonentry_ns = [0; 2];
    }

    /// Whether a masked chase was handed a grouped ring key at `f` (a rewind can start there; piece 5).
    pub(crate) fn masked_key_at(&self, f: Frame) -> bool {
        self.masked.as_ref().is_some_and(|m| m.grouped_key(f).is_some())
    }

    /// The masked chase's pending join, if any: its frame and the bodies to reach (piece 5).
    pub(crate) fn masked_join(&self) -> Option<(Frame, BTreeSet<ObjectId>)> {
        self.masked.as_ref().and_then(|m| m.pending_join().cloned())
    }

    /// A masked copy's own state between frames (piece 5's F1): its reach's groups (saved while the rest is parked),
    /// its world and vector, and its masked state. `None` when not masked or the save is refused.
    pub(crate) fn save_masked_state(&mut self) -> Option<MaskedState<W::Saved>> {
        let m = self.masked.as_deref()?;
        let reach: Vec<ObjectId> = m.reach().iter().copied().collect();
        let (image, _) = self.physics.save_grouped_of(&reach, None).ok()?;
        Some(MaskedState {
            image: Arc::new(image),
            world: self.world.save(),
            vector: self.vector.clone(),
            masked: m.clone(),
        })
    }

    /// A masked copy's rewind to `g` (piece 5's F2): its state kept there, with `join` reached too. The reach's
    /// groups come from that state (the replay's history), every other group from the handed ring key at `g`
    /// (GroupedImage::compose; a straddling group is a missed join, refused). The physics is built afresh at P0, as at
    /// the job's start, and the grown reach restored in place: the chase goes on masked from `g`. A reach the
    /// restore won't take masked (a share past the fallback, or a whole decision) restores the composed state whole:
    /// the job goes on unmasked from `g`, every unreached object's record from the ring key's world there (F2 (c)).
    pub(crate) fn rewind_masked(
        &mut self,
        g: Frame,
        state: &MaskedState<W::Saved>,
        join: &BTreeSet<ObjectId>,
    ) -> Result<Rewound, &'static str> {
        let m = &state.masked;
        let (key_world, key) = m.grouped_key(g).ok_or("no_grouped_key")?;
        let Keyframe::Grouped(ring) = &**key else { return Err("no_grouped_key") };
        let image = pe_physics::GroupedImage::compose(&state.image, m.reach(), ring).map_err(|_| "straddle")?;
        let image = Keyframe::Grouped(image);
        let (p0, registry) = m.p0_key();
        let mut physics =
            PhysicsWorld::from_keyframe_with(*self.physics.config(), p0, registry).map_err(|_| "refused")?;
        let seeds: Vec<ObjectId> = m.reach().iter().chain(join).copied().filter(|&id| physics.has_body(id)).collect();
        let key_world = key_world.clone();
        let rewound = match physics.restore_in_place(&image, &seeds, crate::l4dry::WHOLE_ABOVE) {
            Ok(pe_physics::InPlace::Restored { reach, .. }) => {
                let reach = reached_with(join, reach)?;
                // The ghosts at g: the ring key's boxes there (the replaced history's, entering g's step).
                for (id, place, b) in key.shape_tree_boxes().ok_or("no_grouped_key")? {
                    if !reach.contains(&id) && physics.is_parked(id) {
                        physics.set_parked_shape_bounds(id, place, b.lower, b.upper).map_err(|_| "refused")?;
                    }
                }
                let new: Vec<ObjectId> = reach.iter().filter(|id| !m.reach().contains(id)).copied().collect();
                self.world.restore(&state.world);
                // Ruling C (2): the joined bodies' owned objects and their table rows come from the key too.
                let owned = self.owned_by(&new.iter().copied().collect(), &key_world);
                if !(self.world.copy_objects_from(&key_world, &owned)
                    && self.world.copy_table_rows_from(&key_world, &owned))
                {
                    return Err("refused");
                }
                self.masked = Some(Box::new(m.clone().grown(&reach)));
                Rewound::Masked(new.len())
            }
            Ok(pe_physics::InPlace::Whole | pe_physics::InPlace::TooLarge { .. }) => {
                physics.restore_keyframe(&image).map_err(|_| "refused")?;
                self.world.restore(&state.world);
                let ids = self.leaf_side_with(m.leafed(), &key_world);
                if !(self.world.copy_objects_from(&key_world, &ids)
                    && self.world.copy_table_rows_from(&key_world, &ids))
                {
                    return Err("refused");
                }
                self.masked = None;
                Rewound::Whole
            }
            Err(_) => return Err("refused"),
        };
        self.physics = physics;
        self.frame = g;
        self.vector = state.vector.clone();
        self.stale_rows = None;
        Ok(rewound)
    }

    /// The masked chase's violation so far, if any, with its frame.
    pub(crate) fn masked_violation(&self) -> Option<(crate::l4mask::Violation, Frame)> {
        self.masked.as_ref().and_then(|m| m.violation)
    }

    /// What a masked chase did, once it ended at P0.
    pub fn masked_end(&self) -> Option<MaskedEnd> {
        self.masked_end
    }

    /// A masked check's diagnostic at a root that differs from the whole copy's `whole`: which part differs.
    pub(crate) fn masked_diff(&self, whole: &ReplicaImpl<W>) -> String {
        let global = self.last_global == whole.last_global;
        let Some(m) = self.masked.as_deref() else { return format!("global equal {global}; chase over") };
        let ours: BTreeMap<ObjectId, Option<Hash>> = W::leaves_of(&self.world.save())
            .unwrap_or_default()
            .into_iter()
            .map(|(id, h)| (id, Some(h)))
            .chain(m.leaves_now(&self.leaf_side(m.leafed())))
            .collect();
        let theirs: BTreeMap<ObjectId, Option<Hash>> =
            W::leaves_of(&whole.world.save()).unwrap_or_default().into_iter().map(|(id, h)| (id, Some(h))).collect();
        let ids: BTreeSet<ObjectId> = ours.keys().chain(theirs.keys()).copied().collect();
        let class = |id: &ObjectId| {
            if m.reach().contains(id) {
                "reach"
            } else if m.leafed().contains(id) {
                "leafed"
            } else {
                "other"
            }
        };
        let differ: Vec<String> = (ids.iter())
            .filter(|id| ours.get(id).copied().flatten() != theirs.get(id).copied().flatten())
            .map(|id| {
                let kind = if hands::is_hand(&whole.world.hands(), *id) {
                    "hand"
                } else if whole.physics.is_player(*id) {
                    "player"
                } else {
                    "body or object"
                };
                format!("{}:{id:?} ({kind})", class(id))
            })
            .collect();
        let groups = (self.physics.unparked_digests().ok(), whole.physics.group_digests().ok());
        let reach_groups = match groups {
            (Some((shared, mine)), Some(all)) => {
                let theirs: Vec<_> = all.iter().filter(|g| g.members.iter().any(|x| m.reach().contains(x))).collect();
                let same = mine.len() == theirs.len() && mine.iter().zip(&theirs).all(|(a, b)| a == *b);
                let shared_eq = whole.physics.shared_records().ok() == self.physics.shared_records().ok();
                format!(
                    "reach groups equal {same} ({} vs {}), shared equal {shared_eq} {shared:?}",
                    mine.len(),
                    theirs.len()
                )
            }
            _ => "groups refused".into(),
        };
        format!(
            "global equal {global}; {reach_groups}; leaves differ {}: {:?}",
            differ.len(),
            &differ[..differ.len().min(8)]
        )
    }

    /// [`Self::physics_rows`] in a masked chase (crate::l4mask): the reached bodies' rows only (a parked body is never
    /// read), and `physics_global` composed from the copy's shared digest and unparked groups with the replaced
    /// history's unreached groups at `frame`. A violation refuses.
    fn masked_rows(&mut self, frame: Frame) -> Result<PhysicsRows, PhysicsError> {
        let digests = self.physics.body_digests()?;
        let hands = self.world.hands();
        let own = |id: ObjectId| hands::is_hand(&hands, id) || self.physics.is_player(id);
        let mut rows = Vec::with_capacity(digests.len());
        for (id, digest) in digests.into_iter().filter(|(id, _)| !own(*id) && !self.physics.is_parked(*id)) {
            let (linear, angular) = self.physics.velocity(id)?;
            let awake = self.physics.is_awake(id)?;
            let sleep_time = self.sleep_time(id);
            rows.push((id, BodyStateRow { linear, angular, awake, sleep_time, digest: digest.0 }));
        }
        let (shared, reached) = self.physics.unparked_digests()?;
        debug_assert!(
            reached.iter().flat_map(|g| &g.members).all(|m| !self.physics.is_parked(*m)),
            "a masked root reads no parked body"
        );
        let m = self.masked.as_deref_mut().expect("masked");
        let groups = m.groups_at(frame, reached).ok_or(PhysicsError::InvalidValue("a masked root's groups"))?;
        let global = pe_physics::compose_physics_hash(&shared, &groups)
            .ok_or(PhysicsError::InvalidValue("a masked root's groups out of order"))?;
        if self.root_log.is_some() {
            self.cut_groups = Some(groups);
        }
        Ok((rows, Hash(global).into()))
    }

    /// The body's sleep timer, read from Box3D's body (pe-physics has no accessor yet; the digest covers it too).
    fn sleep_time(&self, id: ObjectId) -> f32 {
        sleep_time_of(&self.physics, id)
    }

    /// The ring's keyframe at `at` (E10, L3): grouped on the newest key before it, sharing what it can, or whole.
    ///
    /// A key saved with no late pose's preview live is never grouped on one saved under it (`set`): a swap clears the
    /// mark but keeps the ring below T, so a flagged key can still be the newest before it. Such a key is saved
    /// whole (@engine-architect's merge-order point on L3).
    /// The physics' state, `prev` one before it. In a world of places always by group: one saved whole can't be taken apart, and whoever
    /// has all of it now may have to give a part of it.
    fn save_physics(&mut self, prev: Option<&Keyframe>) -> Result<(Keyframe, GroupedCounts), PhysicsError> {
        match self.saves_by_group() {
            true => self.physics.save_by_group(prev),
            false => self.physics.save_keyframe(prev, self.config.keyframe_min_resting),
        }
    }

    fn saves_by_group(&self) -> bool {
        let ranged = |w: &pe_world::World| w.in_parts() || w.sim_range() != pe_seams::presence::Reach::Everything;
        self.world.part_world().is_some() || self.world.pe_world().is_some_and(ranged) || self.telling.on()
    }

    fn keyframe(&mut self, at: Frame) {
        let set = self.set_from.is_some();
        let prev =
            at.0.checked_sub(1)
                .and_then(|b| self.ring.at_or_before(Frame(b)))
                .filter(|(_, k)| set || !k.set)
                .map(|(_, k)| Arc::clone(&k.image));
        let t = std::time::Instant::now();
        match self.save_physics(prev.as_deref()) {
            Ok((image, _)) => {
                if let Some(r) = self.l4log.as_deref_mut() {
                    let grouped = matches!(image, Keyframe::Grouped(_));
                    r.keyframe(grouped);
                    r.key_cost(grouped, u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX), image.bytes());
                }
                let (stale, image) = (self.stale_rows, Arc::new(image));
                if std::mem::take(&mut self.rows_fresh) {
                    RowsFrom::note(&mut self.world, (at, &image), true);
                }
                let key = Key { world: self.world.save(), vector: self.vector.clone(), image, stale, set };
                self.ring.insert(at, key);
                if let Some(on) = stale {
                    self.ring.depend(at, on);
                }
            }
            Err(_) => self.faults += 1,
        }
    }

    /// A module that arrived after live frames ran without it: step again from the first such frame (S2 v1.7's vote
    /// holds, agreed with @diverge-eng), as a prediction's end does (`take_replay_from`), but never below the rollback
    /// floor. The floor is a final cut: this machine's root there either agreed, so its state there is right whatever
    /// ran below it, or differed, and pe-diverge is repairing it (@diverge-eng's F1). Every module now held loses its
    /// record once the rollback is done, so its hold clears; the re-step records again whatever is still missing.
    ///
    /// A swap's frame T (v0.1.3 P4) is a rollback floor too, and the same holds there: votes at or above T check T's
    /// state, and a wrong one diverges and is repaired. In P4 it never arises: a re-run's copy has no runner, so in a
    /// world with scripts its job fails and nothing is swapped in. P4b, which gives the copy a fork of the runner, must
    /// hand the copy the modules held since its base.
    fn replay_late_modules(&mut self, out: &mut Advance, source: &dyn EntrySource) {
        let floor = self.rollback_floor();
        let first = {
            let Some(runner) = self.runner.as_deref() else { return };
            // (M2 F6 E, @engine-architect's ruling on F5 row 1, part 3) A module counted gone that has since arrived
            // runs from its arrival on and is never replayed: its base was let go, so the attempt could only end lost.
            let gone = &self.module_gone;
            self.missing_from.retain(|m, _| !(gone.contains_key(m) && runner.holds(m)));
            (self.missing_from.iter()).filter(|&(m, _)| runner.holds(m)).map(|(_, &f)| f).min()
        };
        let Some(first) = first else { return };
        // (M2 F6 E) Below the floor the frames from the activation go through a re-run, as any change below the floor
        // does; the live line steps again from the floor at most.
        if first < floor {
            // (M2 F6 E) The floor's state was stepped without the module too (it isn't an agreed state any more), so
            // nothing from the activation on is right until a re-run from it swaps in. Their signature records go
            // (counted, as a root that can't be had does), the frames stay unsigned until the re-run's swap records
            // them again (`install`), and the live line waits for that swap rather than replaying from a wrong floor.
            let wrong: Vec<Frame> = self.sig_heads.range(first..).map(|(f, _)| *f).collect();
            for f in wrong {
                self.sig_heads.remove(&f);
                self.sig_counts.dropped += 1;
            }
            self.late_module_from = Some(self.late_module_from.map_or(first, |l| l.min(first)));
            self.full_hold = true;
            self.rerun_change(first, Brings::Action, source);
            if let Some(runner) = self.runner.as_deref() {
                self.missing_from.retain(|m, _| !runner.holds(m));
            }
            return;
        }
        let from = first.max(floor);
        if from >= self.frame {
            if let Some(runner) = self.runner.as_deref() {
                self.missing_from.retain(|m, _| !runner.holds(m));
            }
            return;
        }
        let reached = self.frame;
        let t = self.costs.is_some().then(std::time::Instant::now);
        let restore = std::time::Instant::now();
        // A refused rollback keeps the records, so the holds stay until a replay or an import (@diverge-eng's nit). It
        // is tried again at each advance, and each refused restore counts a fault, as any refused restore does.
        if let Some(k) = self.roll_back(from) {
            let awake = self.awake_count();
            self.resims.rolled_back(k, self.reached, restore.elapsed(), awake);
            if let Some(runner) = self.runner.as_deref() {
                self.missing_from.retain(|m, _| !runner.holds(m));
            }
            if let Some(p) = self.costs.as_deref_mut() {
                p.rewind(from, k, t.map_or(0, costs::since));
            }
            out.rolled_back_to = Some(out.rolled_back_to.map_or(k, |r| r.min(k)));
            self.script_counts.module_replays += 1;
            self.script_counts.module_replay_frames += reached.0.saturating_sub(k.0);
            self.note_rollback_depth(k);
        }
    }

    /// Restore the newest keyframe at or before `to` that isn't in a standing swap's replaced interval as the live
    /// state, dropping what the live history held after it (the roll-back ticket, @engine-architect): a replaced key
    /// lacks that swap's late entries, and the live line re-stepped from it would lack them for good, its keys above
    /// the interval counting as current. Not below the floor's base key (@design-reviewer's A): the source may no
    /// longer hold the entries to step up from there. No current key between them refuses the roll-back: counted as
    /// a fault and `rollback_replaced`, and the change from `to` up is kept as lost (`rerun_lost`), so final reads
    /// hold there and the signatures go on to Desynced until a re-run from below it or a repair's import brings it
    /// (the twin-flood ruling: never dropped silently). [I] No path reaches it today (T's key is pinned while the floor
    /// is below T, and the floor's base moves onto a key at or above T before T's pin goes); it is a guard.
    fn roll_back(&mut self, to: Frame) -> Option<Frame> {
        let newest = self.ring.at_or_before(to)?.0;
        let bound = self.ring.at_or_before(self.base_frame()).map_or(Frame(0), |(k, _)| k);
        let current = self
            .ring
            .newest_at_or_before(to)
            .map(|(k, _)| k)
            .take_while(|k| *k >= bound)
            .find(|k| !self.replaced_at(*k));
        let Some(k) = current else {
            debug_assert!(self.replaced_at(newest) || newest < bound);
            self.faults += 1;
            self.reruns.rollback_replaced += 1;
            self.lose_rerun(to);
            return None;
        };
        let replaced_end = self.replaced_end();
        let ReplicaImpl { ring, world, physics, .. } = self;
        let key = ring.get(k)?;
        // Physics first: it refuses a bad image before writing anything, so a refusal leaves the world and the
        // physics at the same frame (@chunks-reviewer's L2 on 40f9cca4).
        if physics.restore_keyframe(&key.image).is_err() {
            self.faults += 1;
            return None;
        }
        world.restore(&key.world);
        let (stale, vector) = (key.stale, key.vector.clone());
        // The preview is taken back, and the entries it wrote are stepped again only from `k` up: a masked re-step
        // finds the hands and bodies of those below it by no entry (@ticket:primordial-engine/re-solve-step-4-design-replay-only-what-a-change).
        // A key a preview wrote holds an entry from below it, even where a swap cleared the mark since.
        self.reruns.above_preview += u64::from(key.set || self.previewed_low.is_some_and(|p| p < k));
        // A key a late pose's preview wrote marks the live history from its frame, even where the mark was cleared
        // since (a swap keeps the ring below T); any other ends the mark.
        self.set_from = key.set.then(|| self.set_from.map_or(k, |s| s.min(k)));
        self.previewed_low = self.previewed_low.filter(|_| self.set_from.is_some());
        self.body_targets.clear();
        self.frame = k;
        // R2: restored at or below a deferred change, the live line steps it again.
        if self.deferred.is_some_and(|d| k <= d) {
            self.deferred = None;
        }
        // (b): the live history below T may change from here, so the copy's roots there no longer name it.
        if self.copy_line.is_some_and(|(_, t)| k < t) {
            self.copy_line = None;
        }
        // Back below a standing T (a backstop's count: every roll-back target is clamped at T, whose key is pinned).
        if self.rerun_floor.is_some_and(|(t, _)| k < t) {
            self.reruns.live_rebased += 1;
        }
        self.stale_rows = stale;
        self.vector = vector;
        self.ring.truncate_after(k);
        self.forget_after(k);
        if let Some(active) = self.reach_restore() {
            let reached = self.reached;
            let start = self.shadow_start();
            let states = self.observed_states();
            if let Some(o) = self.reach.as_deref_mut() {
                o.rolled_back(k, reached, active, start, replaced_end);
                o.previewed(k, self.previewed_ids.iter().copied());
                o.restored(k, states);
            }
        }
        self.end_previewed_ids();
        // The cap at a roll-back (@fable-reviewer): a running job may have read frames at or past k, which the live
        // line no longer has stepped, so a change there may now be withheld. As for a change reported at k: re-fed from
        // k, the job forgetting what it was fed there (@neon-reviewer: else it steps those sets and parks a stale swap),
        // while its copy hasn't stepped k; else, or for a job that can't forget (threaded), the follow-up from k.
        if let Some(job) = self.rerun.as_mut()
            && k < self.rerun_fed
        {
            if k >= job.frame() && job.rewind_feed(k) {
                self.rerun_fed = k;
            } else {
                self.queue_followup(k, Brings::Shown);
            }
        }
        Some(k)
    }

    /// The live history after frame `k` is being replaced: its roots, stepped ids and outcomes go.
    fn forget_after(&mut self, k: Frame) {
        if let Some(log) = self.root_log.as_mut() {
            log.truncate_after(k);
        }
        self.missing_from.retain(|_, f| *f < k);
        self.live.retain(|f, _| *f <= k);
        self.stepped.retain(|f, _| *f < k);
        self.outcomes.forget_from(k);
        self.telling.forget_after(k);
    }

    /// Step the live history toward `present` within `budget` frames, continuing a replay first.
    fn run(&mut self, present: Frame, source: &dyn EntrySource, budget: &mut u64, out: &mut Advance) {
        loop {
            let target = present;
            if self.frame >= target || *budget == 0 {
                break;
            }
            let Some(entries) = self.entries_for(source, self.frame) else {
                // At or above the floor only the time cap trims (or S3 broke its contract): the live history stops
                // here, one fault per stop, until the frame can be stepped. A replay cannot finish past it.
                if self.stuck_at != Some(self.frame) {
                    self.faults += 1;
                    self.stuck_at = Some(self.frame);
                }
                break;
            };
            let resimulated = self.frame < self.reached;
            let before = self.frame;
            let t = resimulated.then(std::time::Instant::now);
            let root = self.step(&entries.iter().collect::<Vec<_>>(), true);
            if let Some(t) = t.filter(|_| self.frame > before) {
                let awake = self.awake_count();
                self.resims.restepped(t.elapsed(), awake);
            }
            // Refused: a world with scripts and no runner (crate::logic). The live history stops here.
            if self.frame == before {
                break;
            }
            if resimulated && self.frame == self.view.frame {
                self.note_corrections();
            }
            // Stepped past the frame it had stopped at: S3 answers for it again.
            self.stuck_at = self.stuck_at.filter(|&f| f >= self.frame);
            *budget -= 1;
            if resimulated {
                out.resimulated += 1;
            } else {
                out.stepped += 1;
            }
            let _ = root;
        }
    }

    // ---- roots at cuts ----------------------------------------------------------------------------------------------

    // The d1 rule (a member compares only at cuts whose entries it holds) is S3's alone: `final_cut` hands over only
    // such cuts (and `wants_roots` did, under the vote). The replica cannot check it itself: a cut may cover void entries (late, or
    // stamped back), which `entries_at` rightly leaves out, so counting the entries it sees would refuse such a cut
    // for ever (@harness-eng, under S3's covered-only void rule). So it never answers `MissingEntries`.

    /// The first frame from the floor below the cut's frame whose live entries are not exactly the cut's, compared in
    /// apply order, the order `stepped` records.
    /// (M2 F6 E) Whether the live line stepped exactly the source's entries at every frame from `from` to its frame, in
    /// apply order: a roll-back to `from` would step them again to the same state.
    fn steps_match_from(&self, from: Frame, source: &dyn EntrySource) -> bool {
        (from.0..self.frame.0).map(Frame).all(|g| {
            let Some(all) = source.entries_at(g) else { return false };
            let want: Vec<EntryRef> = apply_order(all, W::phase).iter().map(|e| e.id()).collect();
            self.stepped.get(&g).map_or(want.is_empty(), |had| *had == want)
        })
    }

    fn first_difference(&self, cut: &Cut, source: &dyn EntrySource) -> Option<Frame> {
        (self.base_frame().0..cut.at.frame.0).map(Frame).find(|&g| {
            // A frame no longer kept counts as different (`my_root` refuses before asking).
            let Some(all) = source.entries_of_set(cut, g) else { return true };
            let want: Vec<EntryRef> = apply_order(&all, W::phase).iter().map(|e| e.id()).collect();
            self.stepped.get(&g).is_none_or(|had| *had != want)
        })
    }

    /// C: a frame below S3's memory cap that its entry log on disk doesn't answer (any more: the log shed its oldest
    /// segment past its byte cap, or broke). The mark of how far the log was checked comes down to it, so the next
    /// check reads it again, and the fault is counted once per frame, as `my_root`'s check counts one
    /// (@neon-reviewer's pre-landing review, H2), in the live count even when a re-step meets it. False for a frame in
    /// memory, or one the log has.
    fn spill_lost(&mut self, f: Frame, source: &dyn EntrySource) -> bool {
        if f >= source.kept_from() || source.entries_spilled(f).is_some() {
            return false;
        }
        self.spill_checked_to = self.spill_checked_to.min(f);
        if self.unkept_met != Some(f) {
            self.faults += 1;
            self.live_faults_in_step += 1;
            self.unkept_met = Some(f);
        }
        true
    }

    /// C: a root's cost a frame of re-step in ns: the run's fixed cost, or measured (0 before the first slice).
    fn root_frame_ns(&self) -> f64 {
        self.config.root_frame_cost.map_or(self.root_costs.1, |c| c.as_nanos() as f64)
    }

    /// C: a root's reserve of a tick, in frames of re-step: [`ReplicaConfig::root_time`] at its cost a frame (a
    /// quarter of the budget until a cost is known), at least 2 (@fable-reviewer: the reserve in wall time, as the
    /// user's rule is about wall time).
    fn root_reserve(&self) -> u64 {
        let frame = self.root_frame_ns();
        if frame <= 0.0 {
            return (self.budget / 4).max(2);
        }
        ((self.config.root_time.as_nanos() as f64 / frame) as u64).max(2)
    }

    /// No re-run in flight: no job running or waiting to start or follow up, and no swap whose cut at or above it has
    /// yet to go final (`rerun_floor`, cleared in [`Self::finalize_rerun`]). A late pose's preview waits for it.
    fn rerun_quiet(&self) -> bool {
        self.rerun.is_none()
            && self.rerun_pending.is_none()
            && self.rerun_followup.is_none()
            && self.rerun_floor.is_none()
    }

    /// The late `Move`s pe-app's coalescer holds back from `held`, previewed on the live state before an advance's steps
    /// ([`WorldModel::preview_move`]): each one the live history didn't step is written as its step at its stamp would
    /// have left its body's row, in apply order, and the ordinary mover carries the body from there. The same mark as
    /// [`Self::preview_late_poses`] (@ticket:primordial-engine/coalescer-a-late-move-holds-the-other-player-s-b).
    fn preview_late_moves(&mut self, held: Frame, source: &dyn EntrySource) {
        let next = self.frame;
        let from = held.max(self.floor_frame());
        let mut low: Option<Frame> = None;
        let mut wrote = BTreeSet::new();
        for f in from.0..next.0 {
            let f = Frame(f);
            let Some(all) = source.entries_at(f) else { continue };
            let stepped = self.stepped.get(&f);
            for e in apply_order(all, W::phase) {
                if stepped.is_some_and(|ids| ids.contains(&e.id())) {
                    continue;
                }
                if let Some(body) = self.world.preview_move(f, next, e) {
                    low = Some(low.map_or(f, |l| l.min(f)));
                    wrote.insert(body);
                }
            }
        }
        self.note_preview(next, low, &wrote);
    }

    /// Empties [`Self::previewed_ids`] once neither the live history nor a kept key holds a preview. A key can outlive
    /// the mark: a swap ends it and drops the marked keys below T, but not a pinned one.
    fn end_previewed_ids(&mut self) {
        if self.set_from.is_none() && !self.ring.keys().any(|k| k.set) {
            self.previewed_ids.clear();
        }
    }

    /// The hands and bodies a preview wrote in a state still held.
    pub fn previewed_ids(&self) -> &BTreeSet<ObjectId> {
        &self.previewed_ids
    }

    /// An advance's preview wrote the rows of `wrote` at `next`, by entries stamped from `low` up (`None`: it wrote
    /// none). A replay still running takes them as seeds too: the history it replaces didn't have this preview there.
    fn note_preview(&mut self, next: Frame, low: Option<Frame>, wrote: &BTreeSet<ObjectId>) {
        let Some(low) = low else { return };
        self.previewed_ids.extend(wrote);
        if let Some(o) = self.reach.as_deref_mut() {
            o.previewed(next, wrote.iter().copied());
        }
        self.set_from = Some(self.set_from.map_or(next, |s| s.min(next)));
        self.previewed_low = Some(self.previewed_low.map_or(low, |l| l.min(low)));
        self.previewed += 1;
    }

    /// The late poses pe-app's coalescer holds back from `held` (coalesce.rs, [`EntrySource::held_from`]), previewed on
    /// the live state: each `Hand` or `BodyHand` entry at a frame from `held` below the next one that the live history
    /// did not step is written as stepping it at its stamp would have left its hand ([`WorldModel::preview_pose`]), in
    /// apply order. So the hand everyone sees moves on between coalesced rollbacks, instead of standing at its last
    /// stepped pose while its body coasts on and snaps back (@ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi;
    /// ruling @coordinator-opus, conditions @fable-reviewer). Its body is driven (swept) to where a step of the pose
    /// and the coast since would have left it ([`HandRow::body_target`]), and given that coast's velocity after the
    /// physics step, as a re-step leaves it.
    ///
    /// The live state is then no step's of its entries: from the frame it was written at, no live root, live keyframe
    /// or live transfer is a cut's ([`Self::preview_at_or_below`], as for my own predicted code, C4), until the
    /// rollback that steps the entries replaces it from a key below that frame, or from the floor's ([`Self::advance`]).
    ///
    /// Not while a re-run could take a cut final through [`Self::finalize_rerun`] ([`Self::rerun_quiet`]), which
    /// re-derives no records: from a job's start until the cut at or above its swap goes final, a held hand steps in
    /// 100 ms jumps, as on main (@fable-reviewer's option, @engine-architect's span).
    fn preview_late_poses(&mut self, held: Frame, source: &dyn EntrySource) {
        let next = self.frame;
        let from = held.max(self.floor_frame());
        // Each hand's poses as written, oldest first, from its row before the first: (stamp, span, place).
        let row = |h: &HandRow| (h.stamp, h.span, h.target);
        let before: BTreeMap<ObjectId, (Frame, u32, Pos)> =
            self.world.hands().iter().map(|h| (h.hand, row(h))).collect();
        let mut written: BTreeMap<ObjectId, Vec<(Frame, u32, Pos)>> = BTreeMap::new();
        // The mark follows every write, listed hand or not (@fable-reviewer's G1).
        let mut low: Option<Frame> = None;
        let mut wrote = BTreeSet::new();
        for f in from.0..next.0 {
            let f = Frame(f);
            let Some(all) = source.entries_at(f) else { continue };
            let stepped = self.stepped.get(&f);
            for e in apply_order(all, W::phase) {
                if stepped.is_some_and(|ids| ids.contains(&e.id())) {
                    continue;
                }
                let Some(hand) = self.world.preview_pose(f, next, e) else { continue };
                low = Some(low.map_or(f, |l| l.min(f)));
                wrote.insert(hand);
                if let Some(h) = self.world.hands().iter().find(|h| h.hand == hand) {
                    written.entry(hand).or_default().push(row(h));
                }
            }
        }
        // The body's target: the newest pose, moving on at what its newest two poses moved a frame (the coast a
        // step of it would start), at most the coast's speed; a pose with none before it in its stream stands.
        let coast = frames_ceil(hands::COAST, self.rate.hz());
        let most = f64::from(hands::COAST_SPEED) / f64::from(self.rate.hz());
        for (hand, poses) in &written {
            let &(stamp, span, at) = poses.last().expect("one written");
            let prior = poses.len().checked_sub(2).map(|i| poses[i]).or_else(|| before.get(hand).copied());
            let d = prior
                .filter(|&(s, span, _)| span > 0 && s < stamp && stamp.0 <= s.0 + u64::from(span) + coast)
                .map_or([0.0; 3], |(s, _, p)| {
                    let gap = (stamp.0 - s.0) as f64;
                    let d = (at - p).0.map(|c| c / gap);
                    let len = d.iter().map(|c| c * c).sum::<f64>().sqrt();
                    if len > most { d.map(|c| c * most / len) } else { d }
                });
            let end = Frame(stamp.0 + u64::from(span) + coast);
            self.body_targets.insert(*hand, (stamp, end, at, d));
        }
        self.note_preview(next, low, &wrote);
    }

    /// Whether the live history ran my own predicted code commit at or below `at` (logic.md 6.2a's option (i)), from
    /// [`WorldModel::predicted_from`]: a re-step never does, so no live root or keyframe from there on is a cut's (C4).
    fn preview_at_or_below(&self, at: Frame) -> bool {
        self.not_canonical_from().is_some_and(|p| p <= at)
    }

    /// (light_blink, @engine-architect's ruling) [`Self::first_unvouched`]'s preview term: as
    /// [`Self::not_canonical_from`], but my own predicted code's from its commit frame c, not c + 1. The preview's
    /// state starts at c + 1, but its activation record is c's (the end of frame c), so a clamp at c + 1 let that
    /// record read final while the prediction stood: an agent waiting `final` on the activation was told the
    /// predicted one. `predicted_from` itself stays c + 1: C4's bases and the preview's keyframes are states. A late
    /// pose's or move's preview stays at `set_from`: it writes rows on the live state at `set_from` and no record (no
    /// outcome, change or activation; `World::preview_pose` drops the outcome it takes), so nothing of it sits below.
    fn unvouched_preview_from(&self) -> Option<Frame> {
        let predicted = self.world.predicted_from().map(|p| Frame(p.0.saturating_sub(1)));
        [predicted, self.set_from].into_iter().flatten().min()
    }

    /// The first live frame no cut's state is taken from: my own predicted code's (C4), or a late pose's preview's
    /// ([`Self::preview_late_poses`]), whichever is lower.
    fn not_canonical_from(&self) -> Option<Frame> {
        match (self.world.predicted_from(), self.set_from) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Where a vote's or finalize's re-step for a cut at `at` starts, given `from`, the first frame whose live entries
    /// are not exactly the cut's, and with `walk` for a vote, which may resume from a root held at an earlier cut
    /// (5.3). Under my own predicted code commit at or below `at` (logic.md 6.2a's option (i)), only from a state that
    /// never ran it, so my root at the cut is the old code's state its entries select, never my preview (C4,
    /// @coordinator-opus):
    /// - **The base below the preview's first frame `p`:** a ring keyframe below `p`, saved before the activation at
    ///   the end of `p - 1` (or the floor's, which was then my root at a final cut), or a vote root above it.
    /// - **The base at or past `p`:** the ring's keyframe there is the live preview's (`move_floor`), so the base's
    ///   held, certified root (the floor's, or my last import's), or a vote root above it. Every vote root is such a
    ///   re-step's, or the live history's from before any prediction (`reuse_live_root` takes none under one).
    ///
    /// `None` if the base's root is not held, which `release` never allows.
    fn start_for(&self, from: Frame, at: Frame) -> Option<Start> {
        let Some(p) = self.not_canonical_from().filter(|&p| p <= at) else { return Some(Start::Ring(from)) };
        if self.base_frame() < p {
            return Some(Start::Ring(from.min(Frame(p.0 - 1))));
        }
        // (M2 F6 E, @engine-architect) The base is at or past the preview's first frame: the newest kept state below it,
        // derived or the first, never ran the preview (derived states take no previewed key).
        let derived = self.derived.range(..p).next_back().map(|(f, _)| *f);
        let first = self.first.as_ref().map(|(f, _)| *f).filter(|f| *f < p);
        derived.max(first).map(Start::Derived)
    }

    /// My root at the cut and its snapshot, from `start` (the newest keyframe at or before a frame, or a held root),
    /// stepping exactly the cut's entries to its frame. The live state is put back.
    fn state_at_cut(
        &mut self,
        cut: &Cut,
        start: Start,
        source: &dyn EntrySource,
    ) -> Result<(Hash, Held<W::Saved>), RootError> {
        let live = (self.world.save(), self.physics.set_aside().map_err(|_| RootError::Damaged)?, self.frame);
        let log = self.physics.suspend_couplings();
        let (stale, vector) = (self.stale_rows, self.vector.clone());
        let tally = (self.faults, self.stopped, self.counters.fp_resets);
        self.live_faults_in_step = 0;
        self.scratch_records.clear();
        self.scratch_checks.clear();
        self.scratch_events.clear();
        self.scratch_acts.clear();
        self.scratch_hits.clear();
        // Off the live history, the model keeps its machine state as it is: no prediction starts or runs in a re-step,
        // so a root given out never includes one (@engine-architect's Medium on 29b02af0).
        self.world.set_scratch(true);
        let start = match start {
            Start::Ring(from) => Start::Ring(from.min(cut.at.frame)),
            held => held,
        };
        let result = self.scratch_to(cut, start, source);
        self.world.set_scratch(false);
        // What the re-step counted is the scratch's: the live counts stay as they were (L1), but for a fault of the
        // live history it met (a spilled frame the log lost).
        let live_faults = std::mem::take(&mut self.live_faults_in_step);
        self.scratch.faults += self.faults - tally.0 - live_faults;
        self.scratch.stopped += self.stopped - tally.1;
        self.scratch.fp_resets += self.counters.fp_resets - tally.2;
        (self.faults, self.stopped, self.counters.fp_resets) = tally;
        self.faults += live_faults;
        self.world.restore(&live.0);
        if self.physics.put_back(&live.1).is_err() {
            self.faults += 1;
        }
        self.physics.resume_couplings(log);
        self.frame = live.2;
        self.stale_rows = stale;
        self.vector = vector;
        if let Some(active) = self.reach_restore() {
            let k = self.frame;
            if let Some(o) = self.reach.as_deref_mut() {
                o.restarted(k, active);
            }
        }
        result
    }

    fn scratch_to(
        &mut self,
        cut: &Cut,
        start: Start,
        source: &dyn EntrySource,
    ) -> Result<(Hash, Held<W::Saved>), RootError> {
        self.scratch_begin(start)?;
        let root = self.scratch_steps(cut, cut.at.frame, source, None)?;
        self.scratch_finish(cut, root)
    }

    /// The start of a re-step off the live history: the ring's keyframe or a held root, restored (`scratch_to`).
    fn scratch_begin(&mut self, start: Start) -> Result<(), RootError> {
        let ReplicaImpl { ring, derived, first, world, physics, faults, .. } = self;
        let (k, saved, image, stale, vector) = match start {
            Start::Ring(from) => {
                ring.at_or_before(from).map(|(k, key)| (k, &key.world, &key.image, key.stale, &key.vector))
            }
            Start::Derived(k) => (derived.get(&k).or(first.as_ref().filter(|(f, _)| *f == k).map(|(_, key)| key)))
                .map(|key| (k, &key.world, &key.image, key.stale, &key.vector)),
        }
        .ok_or(RootError::NotKept)?;
        let vector = vector.clone();
        world.restore(saved);
        // A refused physics call is a fault, counted (@chunks-reviewer's nit on 7a360722); here it is the scratch's.
        if physics.restore_keyframe(image).is_err() {
            *faults += 1;
            return Err(RootError::Damaged);
        }
        self.frame = k;
        self.stale_rows = stale;
        self.vector = vector;
        // (M2 F6 E) A start below the floor is a kept state there (`kept_keys`), its set checked after the re-step.
        // One stale at its own frame (`Key::rows_ready`) writes its rows now, as a re-run's copy does: the ring may no
        // longer keep a key there for a script added on the way to catch up from.
        if matches!(start, Start::Derived(_)) && self.stale_rows == Some(k) {
            match self.physics_rows() {
                Ok((rows, part)) => {
                    self.world.write_physics(&rows, &part);
                    self.stale_rows = None;
                }
                // Nothing later could write them (as a copy's base, [`CopyFrom::build`]): no start.
                Err(_) => {
                    self.faults += 1;
                    return Err(RootError::Damaged);
                }
            }
        }
        Ok(())
    }

    /// The re-step's frames up to `until` with the cut's entries (`scratch_to`), or until `wall` has passed since the
    /// first frame (C's slice ceiling). The first frame isn't timed: it pays a one-off read (pe-agree rebuilding a
    /// cut's set after an insert, as the walk floor allows), which would otherwise leave a slice a frame a tick. The
    /// root the last step took, if it stepped onto a grid frame.
    fn scratch_steps(
        &mut self,
        cut: &Cut,
        until: Frame,
        source: &dyn EntrySource,
        wall: Option<Duration>,
    ) -> Result<Option<Hash>, RootError> {
        let mut root = None;
        let mut clock: Option<std::time::Instant> = None;
        while self.frame < until {
            let Some(entries) = source.entries_of_set(cut, self.frame) else {
                // A spilled frame the log no longer has: no root here will come, rung 2 is due.
                return Err(if self.spill_lost(self.frame, source) { RootError::Damaged } else { RootError::NotKept });
            };
            let (before, unreadable) = (self.frame, self.unreadable.count);
            let next = Frame(before.0 + 1);
            self.leave_out_root((next < until).then_some(next));
            root = self.step(&entries.iter().collect::<Vec<_>>(), false);
            // Refused: a world with scripts and no runner (crate::logic), so this replica cannot compute the root.
            if self.frame == before {
                return Err(RootError::NotYetSimulated);
            }
            self.scratch.frames += 1;
            // A cut on the way whose physics read failed: its rows can't be caught up here, so nothing past it counts.
            if self.unreadable_since(unreadable) {
                return Err(RootError::Damaged);
            }
            if wall.is_some_and(|w| clock.get_or_insert_with(std::time::Instant::now).elapsed() >= w) {
                break;
            }
        }
        Ok(root)
    }

    /// The end of a re-step at the cut's frame (`scratch_to`): its root and the state held for it.
    fn scratch_finish(&mut self, cut: &Cut, root: Option<Hash>) -> Result<(Hash, Held<W::Saved>), RootError> {
        let at = cut.at.frame;
        // Stepped onto a grid frame: its root was just taken. Otherwise (a keyframe restored at the cut's frame, or a
        // cut off the grid) take it here; at a grid keyframe the rows are already written, so nothing changes.
        let root = match root {
            Some(root) => root,
            None => {
                let t = self.costs.is_some().then(std::time::Instant::now);
                let root = self.take_root();
                if let (Some(p), Some(t)) = (self.costs.as_deref_mut(), t) {
                    p.scratch_root(costs::since(t));
                }
                // A failed physics read takes no root (a fault, counted there): as a transfer that fails below.
                root.ok_or(RootError::Damaged)?
            }
        };
        // The hash that take_root took of this state (5.4); hashed again with `reuse_live` off.
        let taken = self.taken.take().filter(|t| self.config.reuse_live && t.frame == at && t.root == root);
        let global = taken.map_or_else(|| self.physics.physics_hash().map(Hash), |t| Ok(t.global));
        let transfer = global.and_then(|g| Ok((Bytes::from(self.physics.save_transfer()?.to_bytes()), g)));
        if transfer.is_ok() {
            self.shadow_note(at);
        }
        let Ok((transfer, global)) = transfer else {
            self.faults += 1;
            return Err(RootError::Damaged);
        };
        let held = Held::new(at, self.world.save(), self.vector.clone(), transfer, global, self.epoch);
        Ok((root, held))
    }

    /// Release held roots nobody needs: kept are the floor's, `Cv`'s, the finals within `T_keep` (at least two), the
    /// diverged root, my last import's, the roots being served (S2 v1.9), and, of my roots at cuts not final yet,
    /// those something may read (4.1).
    fn release(&mut self) {
        let keep_frames = self.rate.frames(self.config.keep_finals);
        while self.finals.len() > 2 {
            let (newest, oldest) = (self.finals[self.finals.len() - 1].0.frame, self.finals[0].0.frame);
            if newest.0.saturating_sub(oldest.0) <= keep_frames {
                break;
            }
            self.finals.pop_front();
        }
        let mut keep: Vec<Hash> = self.finals.iter().map(|f| f.1).collect();
        keep.extend(self.diverged.map(|d| d.1));
        keep.extend(self.imported.map(|i| i.1));
        // The swap's state at T, the base of the votes at or above it until the floor reaches it (P4).
        keep.extend(self.rerun_floor.map(|(_, root)| root));
        // A served root stays for as long as a fetch may read it, which can be longer than `T_keep` (F3, design v2 S4).
        keep.extend(self.served.iter().copied());
        // (M2 F6 E) A state `hold_at` held for a join stays until `release_images` lets it go: the floor now releases on
        // every move, which can fall between a `hold_at` and the serve that names its root.
        keep.extend(self.image_held.iter().copied());
        // My roots at cuts not final yet all stay, as votes; their snapshots only where something reads them before
        // the cut is final (4.1, was O19; @coordinator-opus). The resume needs the newest (5.3), which
        // the ring's policy over the cut grid keeps. A root split's reference serves its root at the split's cut, so
        // every cut a rung-1 replay was asked for keeps its snapshot until a finalize at or above it (divergence.md 5,
        // 11.1). A snapshot kept for anything above stays in any case: `keep` is their union.
        let policy = Policy { spacing: self.config.cut_every, dense: HELD_DENSE };
        let newest = self.voted.keys().map(|c| c.frame).max().unwrap_or(Frame(0));
        let read = |c: &CutRef| policy.keeps(c.frame, newest) || self.split_cuts.contains(c);
        keep.extend(self.voted.iter().filter(|(c, _)| read(c)).map(|(_, &root)| root));
        self.held.retain(|h, _| keep.contains(h));
    }

    /// Pin the floor at `floor`, `Cv`, and a standing swap's T above the floor ((ii)): the trim never drops T's key, and
    /// a debug build trips on a roll-back below it (`Ring::truncate_after`); every caller clamps at T itself.
    fn pin_floor(&mut self, floor: Frame) {
        // (M2 F6 E) The time floor is a grid frame with no state of its own, and the ring's thinning may have dropped
        // the key there: the pin goes on the newest key at or before it, the base a roll-back to the floor restores
        // (pinning the bare frame made such a roll-back trip `Ring::truncate_after`, @api-eng's e2e).
        let base = self.ring.at_or_before(floor).map(|(k, _)| k);
        let t = self.rerun_floor.map(|(t, _)| t).filter(|t| *t > floor);
        self.ring.pin([base, t].into_iter().flatten());
    }

    /// (Spread notes, @engine-architect's ruling 2026-12-10) Notes up to `note_budget` queued swap records
    /// ([`NOTE_RECORDS`]; only a row's hook holds the queue with 0), oldest batch first, each in frame order. A record
    /// is dropped if a newer write of its entry or a newer re-derivation over its frame came after its batch's install
    /// ([`crate::outcomes::Outcomes::superseded`]), skipped if it says what was told, and otherwise told (under its
    /// batch's sequence, so a later batch's record of the same entry stays newer) and noted. It corrects a final
    /// verdict if the views were told a final frame above it: the views' final frame waits at the lowest queued record
    /// meanwhile ([`Self::final_frame_shown`], amendment B), so that is the final frame told before its install.
    fn drain_notes(&mut self) {
        let mut left = self.note_budget;
        let mut read = 0u64;
        while left > 0
            && let Some(mut b) = self.notes.pop_front()
        {
            while left > 0
                && let Some((i, j)) = b.walk.front().copied()
            {
                if i + 1 == j {
                    b.walk.pop_front();
                } else if let Some(w) = b.walk.front_mut() {
                    w.0 += 1;
                }
                left -= 1;
                read += 1;
                self.reruns.history_walked += u64::from(b.history);
                let (record, seen) = &b.records[i];
                if self.outcomes.superseded(&record.entry, record.frame, b.seq) {
                    self.reruns.swap_superseded += 1;
                    continue;
                }
                if self.outcomes.get(&record.entry).is_some_and(|(f, o)| *f == record.frame && *o == record.outcome) {
                    self.reruns.swap_unchanged += 1;
                    self.reruns.history_unchanged += u64::from(b.history);
                    continue;
                }
                self.reruns.history_noted += u64::from(b.history);
                self.reruns.swap_noted += 1;
                let mut record = record.clone();
                record.corrected = record.frame < self.final_told;
                self.outcomes.insert_at(record.entry, (record.frame, record.outcome.clone()), b.seq);
                self.note(record, *seen);
            }
            if !b.walk.is_empty() {
                self.notes.push_front(b);
            } else if b.kept {
                if self.swap_kept.records.is_empty() {
                    self.swap_kept.records = b.records;
                } else {
                    self.swap_kept.records.append(&mut b.records);
                }
            }
        }
        self.reruns.swap_walked += read;
        if read > 0 {
            self.reruns.note_ticks += 1;
            self.reruns.note_tick_max = self.reruns.note_tick_max.max(read);
        }
        self.outcomes.prune_log(self.notes.front().map(|b| b.seq));
    }

    /// (Outcomes floor; @engine-architect's design as ruled, 2026-12-16) Raises the outcome floor to
    /// `min(final_told, frame - window)`, and forgets the outcomes told below it. Never above a queued note's record,
    /// which is told when it drains, so no queued correction goes untold. In steps of a second at least, so a long
    /// drain's re-derivation log isn't read once per view (@engine-architect's cost note); forgetting re-derives
    /// nothing, as no queued record is below the floor.
    fn raise_outcomes_floor(&mut self) {
        let window = Frame(self.frame.0.saturating_sub(self.config.outcomes_window));
        let mut to = self.final_told.min(window);
        if let Some(low) = self.notes.iter().filter_map(NoteBatch::next_frame).min() {
            to = to.min(low);
        }
        if to.0 >= self.outcomes_floor.0.saturating_add(u64::from(self.rate.hz())) {
            self.outcomes_floor = to;
            self.outcomes.forget_below(to);
        }
    }

    /// (Outcomes floor, test hook) The lowest frame whose told outcomes the replica still holds.
    #[doc(hidden)]
    pub fn outcomes_floor(&self) -> Frame {
        self.outcomes_floor
    }

    /// Swaps' records still queued to be noted ([`Self::drain_notes`]).
    pub fn notes_queued(&self) -> u64 {
        self.notes.iter().flat_map(|b| &b.walk).map(|(i, j)| (j - i) as u64).sum()
    }

    /// (A) The kept records start over (a re-base, an import, the re-run's end): a batch still queued keeps none.
    fn reset_swap_kept(&mut self) {
        self.swap_kept = SwapKept::default();
        for b in &mut self.notes {
            b.kept = false;
        }
    }

    /// (M2 F6, replica.md 14.1; S5) The records below `to` (the settled frame) become final. The final order at a
    /// frame below h is the source's own there, since no honest change arrives below h: each entry I recorded at such
    /// a frame that the source no longer holds gets a `Dropped` record, with S3's reason
    /// ([`EntrySource::void_reason`]), or `Late` for one nothing has voided. A frame the source no longer keeps tells
    /// nothing either way, and gets none. These are first verdicts, not corrections.
    fn settle_at(&mut self, to: Frame, source: &dyn EntrySource) {
        // (Row 5's 180 s profile: 4-7 ms a tick as h jumped through frames read back from the source's disk log.) At
        // most [`SETTLE_FRAMES`] frames an advance; the view's final frame waits at the first one left
        // ([`Self::final_frame_shown`]), so no record below it goes untold.
        let mut mine = BTreeMap::new();
        while mine.len() < SETTLE_FRAMES
            && let Some(entry) = self.recorded.first_entry()
            && *entry.key() < to
        {
            let (f, seen) = entry.remove_entry();
            mine.insert(f, seen);
        }
        for (f, seen) in mine {
            let Some(order) = entries_kept(source, f, &self.spill_reads) else { continue };
            for (entry, s) in seen {
                if order.iter().any(|e| e.id() == entry) {
                    continue;
                }
                // (M2 F6, the coordinator's ruling) Never `Late` by default: no action is late since F6.
                let reason = source.void_reason(&entry).unwrap_or(pe_seams::agree::VoidReason::Unserved);
                let outcome = Outcome::Dropped { reason };
                self.outcomes.insert(entry, (f, outcome.clone()));
                let record =
                    StepRecord { entry, author: s.author, class: s.class, frame: f, outcome, corrected: false };
                self.pending.push(record);
            }
        }
    }

    /// (M2 F6 E) The view's final frame: the records' settled frame, held at the first recorded frame below it that
    /// [`Self::settle_at`] hasn't reached yet (its budget), so a Dropped record is told before the frame passes.
    ///
    /// (Spread notes, @engine-architect's amendment B) And while swap records are queued, at the lowest of them, or the
    /// final frame already told if that is higher: no verdict is told final and then corrected only because its note
    /// was deferred.
    fn final_frame_shown(&self) -> Frame {
        let settled = self.records_settled();
        let shown = self.recorded.first_key_value().map_or(settled, |(f, _)| settled.min(*f));
        match self.notes.iter().filter_map(NoteBatch::next_frame).min() {
            Some(low) => shown.min(low.max(self.final_told)),
            None => shown,
        }
    }

    /// A change record for the next view, and its entry remembered until `final_frame` passes its frame (S5). A swap
    /// doesn't re-send an unchanged record (the same entry, frame and outcome the views were told; `install`).
    fn note(&mut self, r: StepRecord, seen: Seen) {
        if r.frame >= self.records_settled() {
            self.recorded.entry(r.frame).or_default().insert(r.entry, seen);
        }
        self.pending.push(r);
    }

    /// What only the replica knows of `objects`: the velocities and the flags. Among them is every hand and every held
    /// object. Reads the last publication's state and writes none.
    fn dress(&self, rows: &[PlayerRow], objects: &mut [ViewObject]) -> Dressed {
        let mut away = BTreeSet::new();
        let mut blocked = BTreeMap::new();
        // Each member's hands, for a hold's contacts: neither of the holder's own hands blocks (both run the same lead).
        let hands: Vec<(MemberKey, ObjectId)> =
            objects.iter().filter_map(|o| o.hand_of.map(|(m, _)| (m, o.id))).collect();
        for o in objects.iter_mut() {
            // A body's parts move with its player (S5 v1.12): the body's velocities, so they extrapolate with it.
            let moves_as = o.body_of.and_then(|m| rows.iter().find(|r| r.owner == m)).map_or(o.id, |r| r.body);
            // What stands still where nobody is keeps its speed for later, and is drawn where it is.
            if let Ok((linear, angular)) = self.physics.velocity(moves_as)
                && !self.physics.stands(moves_as)
            {
                o.linear_velocity = linear;
                o.angular_velocity = angular;
            }
            if let (Some(me), Some((owner, _))) = (self.config.local, o.hand_of)
                && owner == me
            {
                o.flags = o.flags.with(ViewFlags::OWN_HAND);
            }
            // The local member's own body (S5 v1.12): hidden in the first-person view.
            if self.config.local.is_some() && o.body_of == self.config.local {
                o.flags = o.flags.with(ViewFlags::OWN_BODY);
            }
            // Only a hold by one of the local member's own hands: a hand-less hold (an agent's) has no tracked hand
            // to be drawn from, so it stays corrected like any other object.
            if let (Some(me), Some(holder)) = (self.config.local, &o.held_by)
                && holder.member == me
                && holder.hand != ObjectId::NONE
            {
                o.flags = o.flags.with(ViewFlags::HELD_LOCAL);
                // D4's break-away (S5 v1.9): kept from its place in the hand by more than `BREAK_AWAY`, it is drawn
                // where it is, until it is back within `BREAK_BACK`.
                let gap = crate::hands::hold_gap(&self.physics, o.id, holder.hand);
                if crate::hands::held_away(self.away.contains(&o.id), gap) {
                    o.flags = o.flags.with(ViewFlags::HELD_AWAY);
                    away.insert(o.id);
                    // Blocked: away and touching something other than the holder's hands, or within `BLOCKED_HOLD`
                    // publications of the last such touch. Only then is it drawn where it is.
                    let own: Vec<ObjectId> =
                        hands.iter().filter(|(m, _)| *m == holder.member).map(|&(_, h)| h).collect();
                    let touching = self.physics.touches_other_than(o.id, &own).unwrap_or(false);
                    if let Some(left) = crate::hands::blocked_hold(self.blocked.get(&o.id).copied(), touching) {
                        o.flags = o.flags.with(ViewFlags::HELD_BLOCKED);
                        blocked.insert(o.id, left);
                    }
                }
            }
            // The local member's hands and what they hold are drawn from tracking, never corrected (S5).
            let local = o.flags.contains(ViewFlags::OWN_HAND) || o.flags.contains(ViewFlags::HELD_LOCAL);
            if !local && self.corrected.contains(&o.id) {
                o.flags = o.flags.with(ViewFlags::CORRECTED);
            }
        }
        let still = |o: &ViewObject| o.linear_velocity == [0.0; 3] && o.angular_velocity == [0.0; 3];
        let restless = objects.iter().filter(|o| o.flags != ViewFlags::default() || !still(o)).map(|o| o.id).collect();
        Dressed { away, blocked, restless }
    }

    /// The objects the world model's part of the view may have otherwise than the last publication. `None`: build them
    /// all, since nothing is kept or so much moves that looking for the rest gains nothing. What came or left with its place is in
    /// it once its turn has come ([`crate::by_place`]).
    fn changed_since_view(&self, by_place: &mut crate::by_place::ByPlace) -> Option<ViewChanged> {
        let (mut changed, most) = self.changed_or_all();
        let (now, awake) = ((self.frame, self.rate.hz()), || self.physics.awake_objects());
        let turns = by_place.sort(&self.world, changed.as_mut(), awake, now)?;
        // Building a portion of a place costs less than building the world it came to.
        changed.filter(|c| c.any.len() + c.moved.len() <= most + turns)
    }

    /// What the world has otherwise than at the last publication; `None` where that isn't known or much is awake. And up to how
    /// many of them it is worth to go by it.
    fn changed_or_all(&self) -> (Option<ViewChanged>, usize) {
        // A small world's are always looked for: it costs nothing, and every test that steps one checks it.
        let most = (self.view.objects.len() / 2).max(64);
        let few = self.awake_count() as usize <= most;
        (self.kept_view.mark.as_ref().filter(|_| few).and_then(|mark| self.world.view_changed(mark)), most)
    }

    /// The objects this publication builds again, in id order: those that changed, and those whose velocity or flags the
    /// last one gave or this one may. And what changed.
    fn built_again(&self, by_place: &mut crate::by_place::ByPlace) -> Option<(Vec<ObjectId>, ViewChanged)> {
        let changed = self.changed_since_view(by_place)?;
        let mut again = [&changed.any[..], &changed.moved].concat();
        // A sleeping body has no velocity, and one that stands still shows none.
        again.extend(self.physics.awake_objects());
        again.extend_from_slice(&self.kept_view.restless);
        again.extend(&self.corrected);
        again.retain(|x| !by_place.waits(*x));
        again.sort_unstable();
        again.dedup();
        Some((again, changed))
    }

    /// Spoils the last view for a test: `id` is gone from it, or higher up than it is, and nothing says so.
    #[doc(hidden)]
    pub fn spoil_view(&mut self, id: ObjectId, gone: bool) {
        let mut view = (*self.view).clone();
        if gone {
            view.objects.remove(id);
        } else {
            view.objects.edit(id, |o| o.radius += 1.0);
        }
        self.view = Arc::new(view);
    }

    /// For a test: views as for a player who stands at `eye`.
    #[doc(hidden)]
    pub fn look_from(&mut self, eye: Pos) {
        self.by_place.eye.at = Some(eye);
    }

    /// For a test: whoever stands there holds these.
    #[doc(hidden)]
    pub fn look_with(&mut self, holds: Vec<ObjectId>) {
        self.by_place.eye.own = holds;
    }

    /// (Regions) The most things that ever waited for their turn to come into the view or to leave it ([`crate::arriving`]).
    pub fn most_waited(&self) -> usize {
        self.by_place.most
    }

    /// How many views had every object built, the first among them; the others kept what hadn't changed.
    #[doc(hidden)]
    pub fn whole_views(&self) -> u64 {
        self.kept_view.wholes
    }

    /// How many objects the last view had built.
    #[doc(hidden)]
    pub fn built(&self) -> usize {
        self.kept_view.built
    }

    /// The whole list, or of `near` (in id order) alone, built anew, and what it leaves for the next publication.
    fn whole_list(&self, rows: &[PlayerRow], near: Option<&[ObjectId]>) -> (Vec<ViewObject>, Dressed) {
        let mut objects = near.map_or_else(|| self.world.view_objects(), |near| self.world.view_some(near));
        let dressed = self.dress(rows, &mut objects);
        (objects, dressed)
    }

    fn publish(&mut self) {
        // What the model draws, with what only the replica knows: the velocities and the local member's hands. Only
        // what changed since the last publication is built (`crate::kept_view`).
        let rows = self.world.players();
        let own = rows.iter().find(|r| Some(r.owner) == self.config.local);
        let mut by_place = std::mem::take(&mut self.by_place);
        by_place.eye.me = self.config.local;
        if let Some((body, (at, _, scale))) = own.and_then(|r| Some((r.body, self.world.place_in_view(r.body)?))) {
            by_place.eye.at = Some(at);
            by_place.eye.scale = f64::from(scale[1]);
            let held = self.world.claims().into_iter().filter(|c| Some(c.member) == self.config.local);
            by_place.eye.own = held.map(|c| c.object).chain([body]).collect();
        } else if by_place.eye.at.is_none() && self.config.local.is_some() {
            // Who is still on their way in is shown what is near where they will stand.
            by_place.eye.at = self.world.respawn_point();
        }
        let mut again = self.built_again(&mut by_place);
        let whole = again.is_none();
        let all_near = if whole { by_place.all(&self.world) } else { None };
        // A few more are looked at in turn, in every build of the game.
        let (mut looked, mut moving) = (Vec::new(), Vec::new());
        if let Some((again, changed)) = &mut again {
            looked = self.kept_view.round(&self.view.objects, |n| self.world.view_placed(n));
            looked.retain(|id| changed.any.binary_search(id).is_err() && !by_place.waits(*id));
            // One that moves in every view would otherwise never be built from its rows.
            moving = looked.iter().copied().filter(|id| again.binary_search(id).is_ok()).collect();
            again.extend_from_slice(&looked);
            again.sort_unstable();
            again.dedup();
            looked.sort_unstable();
            looked.dedup();
        }
        // Before anything is built: a file's name that comes in between is then built again by the next publication.
        let mut mark = if self.config.keep_view {
            // What is far away is built as it comes near, so nothing has to be known of it.
            self.world.view_mark(again.as_ref().map(|(again, _)| &again[..]).or(all_near.as_deref()))
        } else {
            None
        };
        let all = || by_place.as_shown(self.whole_list(&rows, None).0, &self.view.objects);
        let anew = (self.config.check_kept_view && (!whole || all_near.is_some())).then(all);
        let count;
        let (objects, dressed) = match again {
            None => {
                let (list, dressed) = self.whole_list(&rows, all_near.as_deref());
                count = list.len();
                let list = by_place.as_shown(list, &self.view.objects);
                by_place.all_cells(self.world.pe_world(), &list);
                (list.into(), dressed)
            }
            Some((again, changed)) => {
                // What is too far away is left out, as what is gone.
                let near: Vec<ObjectId> = again.iter().copied().filter(|x| by_place.shows(*x)).collect();
                let mut fresh = crate::kept_view::build(&self.world, &self.view.objects, &near, &changed, &looked);
                let dressed = self.dress(&rows, &mut fresh);
                count = near.len();
                by_place.cells_of(self.world.pe_world(), &again, &fresh);
                (crate::kept_view::put(&self.view.objects, &again, fresh), dressed)
            }
        };
        self.counters.compared += looked.len() as u64;
        let wrong: Vec<String> = looked
            .into_iter()
            .filter_map(|id| {
                let (was, now) = (self.view.objects.get(id), objects.get(id));
                crate::kept_view::wrong(id, was, now, moving.contains(&id))
            })
            .collect();
        if !wrong.is_empty() {
            self.counters.missed += wrong.len() as u32;
            self.kept_view.wrong = Some(wrong.join(" | "));
            // What left one wrong may have left others: nothing is kept for the next publication, which builds them all.
            // Wrong again after that, nothing is kept any more: right counts for more than quick.
            mark = None;
            self.kept_view.misses += 1;
            if self.kept_view.misses > 1 {
                self.config.keep_view = false;
                self.counters.kept_off = true;
            }
        }
        if let Some(anew) = anew {
            let after = || by_place.as_shown(self.whole_list(&rows, None).0, &self.view.objects);
            check_list(self.frame, &objects, &anew, after);
            if !whole {
                check_diff(self.frame, &objects, &self.view.objects);
            }
        }
        self.kept_view.built = count;
        self.corrected.clear();
        self.away = dressed.away;
        self.blocked = dressed.blocked;
        let sim_time = self.config.clock.host_time_of(self.frame);
        let mut view = empty_view(self.domain);
        view.frame = self.frame;
        view.sim_time = sim_time;
        view.final_frame = self.horizon.map(|_| self.final_frame_shown());
        if let Some(f) = view.final_frame {
            self.final_told = self.final_told.max(f);
        }
        self.raise_outcomes_floor();
        view.unlisted_corrections = self.unlisted.take();
        view.health = self.repairing_since.map_or(Health::Agreed, |since| Health::Repairing { since });
        view.changes = std::mem::take(&mut self.pending);
        view.objects = objects;
        // The player bodies' rig and heads (S5 v1.12): the local rig follows the local member's body.
        if let Some(rig) = rows.iter().find(|r| Some(r.owner) == self.config.local).and_then(players::rig) {
            view.local_rig = rig;
        }
        view.heads = players::heads(&rows, self.config.local);
        view.heads.retain(|h| h.own || by_place.shows(h.body));
        view.places = by_place.told();
        self.by_place = by_place;
        (view.effects, view.retracted) = self.frame_effects();
        (view.activations, view.activations_retracted) = self.frame_activations();
        // The frames below the view's. One at or above it was stepped before a rollback and not yet stepped again:
        // its re-step replaces its hits, which wait for that.
        let later = self.hits.split_off(&self.frame);
        view.hits = std::mem::replace(&mut self.hits, later).into_values().flatten().collect();
        // The range those cover. A frame left waiting is the next view's to cover again, from its re-step.
        view.hits_from = self.hits_low.filter(|&low| low < self.frame);
        self.hits_low = self.hits.keys().next().copied();
        view.counters = self.counters;
        // `deepest_rollback` is the deepest since the last view (S5's ViewCounters), so it starts over here; pe-render
        // cues only a view whose rollback went past half a second (render.md 8, D3), and pe-app keeps the run's
        // deepest as the most any view read. The other counters stay cumulative.
        self.counters.deepest_rollback = 0;
        self.view = Arc::new(view);
        self.kept_view.wholes += u64::from(whole);
        (self.kept_view.mark, self.kept_view.restless) = (mark, dressed.restless);
    }
}

/// What [`ReplicaImpl::dress`] found: the next publication's `away` and `blocked`, and the objects with a velocity or a
/// flag.
struct Dressed {
    away: BTreeSet<ObjectId>,
    blocked: BTreeMap<ObjectId, u8>,
    restless: Vec<ObjectId>,
}

/// [`ReplicaConfig::check_kept_view`]: a kept list that isn't the one built anew ends the process, naming the objects.
/// `before` was built before the kept list. A file's name that came between the two is no fault: an entry may be as one
/// built `after` it instead.
fn check_list(frame: Frame, kept: &ViewObjects, before: &[ViewObject], after: impl FnOnce() -> Vec<ViewObject>) {
    if kept.iter().eq(before) {
        return;
    }
    // By their print: a NaN isn't equal to itself, and prints alike.
    fn by_id<'a>(l: impl IntoIterator<Item = &'a ViewObject>) -> BTreeMap<ObjectId, String> {
        l.into_iter().map(|o| (o.id, format!("{o:?}"))).collect()
    }
    let (a, b, c) = (by_id(kept), by_id(before), by_id(&after()));
    let ids: BTreeSet<ObjectId> = a.keys().chain(b.keys()).copied().collect();
    let differs = |id: &&ObjectId| a.get(id) != b.get(id) && a.get(id) != c.get(id);
    let wrong: Vec<_> = ids.iter().filter(differs).map(|id| (id, a.get(id), b.get(id))).collect();
    let ordered = kept.iter().map(|o| o.id).eq(before.iter().map(|o| o.id));
    assert!(
        wrong.is_empty() && ordered,
        "the kept view at {frame:?} has {} of {} objects wrong (in order: {ordered}); the first, kept and built anew: {:#?}",
        wrong.len(),
        before.len(),
        wrong.first(),
    );
}

/// With it, what a reader is told differs from the last view is what does, by going over both.
fn check_diff(frame: Frame, now: &ViewObjects, last: &ViewObjects) {
    let mut told = Vec::new();
    now.diff(last, |d| told.push(d.id));
    let ids: BTreeSet<ObjectId> = now.iter().chain(last).map(|o| o.id).collect();
    let differ: Vec<ObjectId> = ids.into_iter().filter(|id| now.get(*id) != last.get(*id)).collect();
    assert_eq!(told, differ, "what the view at {frame:?} has changed");
}

pub(crate) fn empty_view(domain: DomainId) -> FrameView {
    FrameView {
        frame: Frame(0),
        domain,
        sim_time: HostTime::default(),
        final_frame: None,
        health: Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: ViewObjects::new(),
        effects: Vec::new(),
        retracted: Vec::new(),
        counters: ViewCounters::default(),
        changes: Vec::new(),
        activations: Vec::new(),
        activations_retracted: Vec::new(),
        hits: Vec::new(),
        hits_from: None,
        unlisted_corrections: None,
        heads: Vec::new(),
        places: None,
    }
}

/// The physics configuration for a world with `settings`, stepped at `rate`: the engine's configuration with the
/// world's gravity and the rate's sub-steps. The one place a physics world's configuration is made, so none keeps a
/// setting from an earlier world (world-model.md 6.6; @coordinator-opus).
fn physics_config(
    engine: PhysicsConfig,
    settings: &PhysicsSettings,
    rate: SimRate,
) -> Result<PhysicsConfig, PhysicsError> {
    PhysicsConfig { gravity: settings.gravity, ..engine }.with_tick_rate(rate.hz())
}

/// A physics world from a canonical transfer's bytes, checked against `global` (an import's image).
fn restored(config: PhysicsConfig, bytes: &[u8], global: Hash) -> Option<PhysicsWorld> {
    let transfer = Transfer::from_bytes(bytes).ok()?;
    PhysicsWorld::from_transfer_hashed(config, &transfer, &global.0).ok()
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// The author's check after its own interactions (3.4), after frame `f`'s step: a body the local member's entry
    /// touched here gets a check, its first digest this step's; every check at `f` takes this step's as its latest,
    /// so a rollback that re-steps `f` updates it. A re-step off the live history keeps its digests apart, for a
    /// re-base on the floor. Computes nothing in a frame with no check.
    fn note_checks(&mut self, f: Frame, mine: Vec<ObjectId>, live: bool) {
        let mut watched: BTreeSet<ObjectId> =
            self.checks.get(&f).map(|c| c.keys().copied().collect()).unwrap_or_default();
        if live {
            watched.extend(mine);
        }
        if watched.is_empty() {
            return;
        }
        let Ok(all) = self.physics.body_digests_of(watched.iter().copied()) else {
            self.faults += 1;
            return;
        };
        let digest = |o: &ObjectId| all.binary_search_by_key(o, |(id, _)| *id).ok().map(|i| all[i].1);
        if live {
            let checks = self.checks.entry(f).or_default();
            for o in &watched {
                let d = digest(o);
                checks.entry(*o).and_modify(|c| c.latest = d).or_insert(Check { first: d, latest: d });
            }
        } else {
            self.scratch_checks.insert(f, watched.iter().map(|o| (*o, digest(o))).collect());
        }
    }

    /// Judges the checks below `final_frame` (3.4): a body the final history left other than the author's first step
    /// of that frame left it was corrected after the author acted on it. Counted, and kept for the display layer and
    /// pe-diverge's fault bundle.
    fn judge_checks(&mut self, final_frame: Frame) {
        let kept = self.checks.split_off(&final_frame);
        for (f, bodies) in std::mem::replace(&mut self.checks, kept) {
            for (object, c) in bodies {
                self.interactions.judged += 1;
                if c.first != c.latest {
                    self.interactions.corrected += 1;
                    self.counters.interactions_corrected += 1;
                    if self.interactions.recent.len() == InteractionChecks::RECENT {
                        self.interactions.recent.pop_front();
                    }
                    self.interactions.recent.push_back(CorrectedInteraction { frame: f, object });
                }
            }
        }
    }

    /// A re-simulation has come back to the last published frame: every drawn object whose pose there differs from
    /// the published one was rewritten by a replay, a repair or a merge, and the next publication marks it
    /// `CORRECTED` (S5). The re-simulation is deterministic, so an unchanged object compares equal bit for bit. An
    /// object new since the publication is not a correction. A rung-2 import at a cut at or past the last published
    /// frame re-simulates nothing below it, so its changes are not marked and the display snaps; imports are at a
    /// final cut below the present, so this is rare (@vdw-physics's note). What waits for its turn to come or to go
    /// ([`crate::by_place`]) isn't one either: the view has it as it was on purpose.
    fn note_corrections(&mut self) {
        let waits = |id: ObjectId| self.by_place.waits(id);
        let moved = |now: Vec<ViewObject>| -> BTreeSet<ObjectId> {
            let shown =
                |o: &ViewObject| self.view.object(o.id).is_some_and(|s| (s.pos, s.rotation) != (o.pos, o.rotation));
            now.iter().filter(|o| shown(o) && !waits(o.id)).map(|o| o.id).collect()
        };
        let (mut changed, most) = self.changed_or_all();
        if let Some(c) = &mut changed {
            // Of a place that has just come, nothing is.
            let shown = |id: &ObjectId| self.view.object(*id).is_some() && !waits(*id);
            c.any.retain(shown);
            c.moved.retain(shown);
        }
        let changed = changed.filter(|c| c.any.len() + c.moved.len() <= most);
        let found = match &changed {
            Some(changed) => {
                let mut found = moved(self.world.view_some(&changed.any));
                found.extend(changed.moved.iter().copied().filter(|id| {
                    let shown = self.view.object(*id).zip(self.world.place_in_view(*id));
                    shown.is_some_and(|(s, (pos, rotation, _))| (s.pos, s.rotation) != (pos, rotation))
                }));
                found
            }
            // Only what the last view has can be one, and that may be far less than there is.
            None => moved(self.world.view_some(&self.view.objects.iter().map(|o| o.id).collect::<Vec<_>>())),
        };
        if self.config.check_kept_view && changed.is_some() {
            assert_eq!(found, moved(self.world.view_objects()), "the corrections at {:?}", self.frame);
        }
        self.corrected.extend(found);
    }
}

pub(crate) fn bounding_radius(shapes: &[ShapePart]) -> f32 {
    bounding_radius_about(shapes, [0.0; 3])
}

/// The radius of a sphere about `about` (in the body's frame) that holds every one of `shapes`: about the body's centre
/// of mass, the cap on a throw's spin (world-model.md 8.1).
pub(crate) fn bounding_radius_about(shapes: &[ShapePart], about: [f32; 3]) -> f32 {
    let len = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let from = |c: [f32; 3]| len([c[0] - about[0], c[1] - about[1], c[2] - about[2]]);
    shapes
        .iter()
        .map(|p| match p.shape {
            ShapeRow::Sphere { center, radius } => from(center) + radius,
            ShapeRow::Capsule { center1, center2, radius } => from(center1).max(from(center2)) + radius,
            ShapeRow::Box { center, half_extents, .. } => from(center) + len(half_extents),
            // The farthest corner of the mesh's bounding box, scaled: it sits at the body's origin, unturned.
            ShapeRow::Mesh { ref mesh, scale } => {
                let (lo, hi) = mesh.extent();
                (0..8u8)
                    .map(|i| from([0, 1, 2].map(|k| scale[k] * if i & (1 << k) == 0 { lo[k] } else { hi[k] })))
                    .fold(0.0, f32::max)
            }
            ShapeRow::Hull { ref points } => points.iter().map(|&q| from(q)).fold(0.0, f32::max),
        })
        .fold(0.0, f32::max)
}

impl<W: WorldModel> Replica for ReplicaImpl<W> {
    fn domain(&self) -> DomainId {
        self.domain
    }

    fn frame(&self) -> Frame {
        self.frame
    }

    fn set_root_cost(&mut self, cost: Option<Duration>) {
        self.config.root_frame_cost = cost;
    }

    fn set_budget(&mut self, simulated: Duration) {
        let frames = simulated.as_nanos().saturating_mul(u128::from(self.rate.hz())) / 1_000_000_000;
        self.budget = u64::try_from(frames).unwrap_or(u64::MAX).max(2);
    }

    fn set_inline_budget(&mut self, budget: Option<Duration>) {
        self.resims.set_budget(budget);
    }

    fn fix_routing_costs(&mut self, resim: Option<(Duration, Duration)>, swap: Option<Duration>) {
        if let Some((restore, step)) = resim {
            self.resims.fix(restore, step);
        }
        if let Some(swap) = swap {
            self.resims.fix_swap(swap);
        }
    }

    fn resim_report(&mut self) -> pe_seams::ResimReport {
        let mut report = self.resims.report(self.frame, self.rerun_thread.is_some());
        let c = &self.reruns;
        let (swaps, swap_ns_max) = self.resims.swap_totals();
        report.routing = pe_seams::ResimRouting {
            deferred: c.deferred,
            swaps,
            swap_ns_max,
            kept_pose_over: c.kept_pose_over,
            kept_pose_within: c.kept_pose_within,
            kept_other_over: c.kept_other_over,
            kept_other_within: c.kept_other_within,
            below_swap_frames: c.below_swap_frames,
            kept_by_swap_cost: c.kept_by_swap_cost,
            above_preview: c.above_preview,
            resting_checked: c.resting_checked,
            resting_wrong: c.resting_wrong,
            leaves_checked: c.leaves_checked,
            leaves_wrong: c.leaves_wrong,
            handed_checked: c.handed_checked,
            kept_checked: c.kept_checked,
            kept_wrong: c.kept_wrong,
            swap_cost_ns: self.resims.swap_cost().map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
        };
        report.mask_check = self.play.counts();
        report.mask_check_failed = self.play.take_failures();
        report.look_check = self.script_counts.looks;
        report
    }

    fn advance(&mut self, present: Frame, source: &mut dyn EntrySource) -> Advance {
        let mut out = Advance::default();
        // Now, and not only once something comes late, which may be an hour later.
        if let Some(l) = &mut self.loads {
            l.upto.get_or_insert(Frame(present.0.saturating_sub(LOADS_BUT_S * u64::from(self.rate.hz()))));
        }
        let mut budget = self.budget;
        // The change this advance reports, taken before the horizon moves: a late change and the horizon that its own
        // arrival raised can come in one call, and the tail must not pass the change before its re-run finds a base
        // (P2-1's red in pe-app, 2026-12-01: a member back from 8 s dark sent its entries from frame 179 as the horizon
        // jumped from 178 to 663, so the tail went to 606 and the change counted as below it, never re-run).
        let (changed, before) = (source.take_changed_from(), source.take_changed_before());
        // What was done before this world's start, and came only now, changes no step of it: that it isn't in here is all
        // there is to note. Where that can't be noted, it is a change as any other.
        let noted = before.is_some_and(|f| self.import_at.is_some_and(|j| f < j) && self.note_lacked(f, &*source));
        let all = [changed, before].into_iter().flatten().min();
        let changed = if noted { changed } else { all };
        if let Some(f) = changed {
            self.note_why(f, "an action came late");
            self.unsure_of_ends(f);
            self.play.changed(f);
            self.drop_set_marks_above(f);
            // Whatever takes the change in: one that is rolled back directly goes to no re-run, and marks left above it
            // would lack it, with every one folded on from them.
            self.drop_fold_above(f);
        }
        let members = source.take_members_from().filter(|_| changed.is_some());
        budget = self.step_beside(present, source, (all, members), budget);
        // The history horizon (P2): clamped to the largest given, a lower one counted; never above this advance's
        // change.
        let given = source.horizon();
        if let (Some(old), Some(new)) = (self.horizon, given)
            && new < old
        {
            self.horizon_regressions += 1;
        }
        self.horizon = given.map(|new| {
            let new = changed.map_or(new, |f| new.min(f));
            self.horizon.map_or(new, |old| old.max(new))
        });
        if self.horizon.is_none() {
            self.derived.clear();
            self.derived_bytes = 0;
            self.reported_tail = None;
        }
        // (M2 F6, replica.md 14.1) What waited for a final cut waits for h: the records below it are final (no correction
        // follows, S5), and my interaction checks below it are judged (3.4).
        let settled = self.records_settled();
        self.settle_at(settled, &*source);
        self.judge_checks(settled);
        if let Some(f) = changed {
            // Only a change below the live frame rolls back: one at or past it is stepped anyway, and isn't late
            // (@neon-reviewer).
            if f < self.frame {
                self.resims.late(f, present);
            }
            self.drop_history_above(f, true);
            let rerun = self.rerun_start.is_some() && self.horizon.is_some() && f >= self.tail();
            // (The release swap loop) Below a standing T but at or above the floor: onto the copy's own state, T
            // dropping to it, rather than another re-run and swap.
            let restore = std::time::Instant::now();
            let lowered = self.lower_base(f, &*source);
            if let Some(k) = lowered {
                let awake = self.awake_count();
                self.resims.rolled_back(k, self.reached, restore.elapsed(), awake);
                out.rolled_back_to = Some(k);
                out.changed_from = Some(f);
                self.note_rollback_depth(k);
            }
            let below = f < self.base_frame() || self.rerun_floor.is_some_and(|(t, _)| f < t);
            // Below my last import no history of mine is left to re-run from: row B's refresh instead.
            let below_import = self.import_at.is_some_and(|j| f < j);
            // R2 (the re-sim frame budget, replica.md 4.4): a change at or above the floor whose re-simulation is predicted
            // over the inline budget goes to a job's copy, as one below the floor does, with swaps on: the live line
            // doesn't roll back, and lacks it until the swap. Not under a preview (a late pose's or my own code's),
            // whose state only a roll-back takes off the live line.
            let deep = self.reached.0.saturating_sub(f.0);
            let routable = !below
                && rerun
                && !below_import
                && self.rerun_install.is_some()
                && self.resims.budget().is_some()
                && self.world.predicted_from().is_none()
                && f < self.frame;
            // (The release swap loop, rule (a)) Over the budget and over what a swap costs here.
            let over = self.resims.defers(deep);
            if routable && self.set_from.is_none() && lowered.is_none() && !over && !self.resims.fits_inline(deep) {
                self.reruns.kept_by_swap_cost += 1;
            }
            // A lowered base is never deferred: deferring it would stand a swap's line up again.
            let defer = routable && self.set_from.is_none() && over && lowered.is_none();
            if routable && self.set_from.is_some() {
                self.count_kept_under_preview(f, over, &*source);
            }
            if defer {
                let floor = self.rollback_floor();
                self.deferred = Some(self.deferred.filter(|d| *d >= floor).map_or(f, |d| d.min(f)));
                self.rerun_late = true;
                self.reruns.deferred += 1;
                self.rerun_change(f, Brings::Action, &*source);
            } else if below && rerun && !below_import {
                // P3: a late entry below the floor, within the kept history: re-run in the background.
                self.rerun_change(f, Brings::Action, &*source);
            } else if below && self.history.as_ref().is_some_and(|h| h.base <= f) {
                // (Case 27 on form 14) The history that is stepped up beside has it: a return tells of all that went in as of its frame, and that can lie before the oldest state here by the
                // time it is put together. Taken for lost, it had this player go over to the others' world, with nothing wrong in theirs.
                self.rerun_change(f, Brings::Action, &*source);
            } else if below && !below_import && self.rerun_start.is_none() && self.horizon.is_some() && f >= self.tail()
            {
                // (M2 F6, @engine-architect's ruling on the twin flood) A late entry below the time floor and at or
                // above the tail is legitimate under F6 (the floor is this machine's own, not an agreed cut), but a
                // replica with no re-runs can't bring it in: it is lost, knowingly (`RerunStatus::unapplied_from`,
                // final reads held there, signatures go on so the pair reads Desynced and a repair starts), never a
                // protocol fault, never dropped silently. With no re-runs nothing else clears `rerun_lost`: the hold
                // stands until a repair's import (a re-run-free replica such as the merge gate's keeps it for good).
                self.lose_rerun(f);
            } else if below && !below_import && self.world.in_parts() && self.horizon.is_some() && f < self.tail() {
                // (Case 27) From before the oldest state there is: it is lost. Unsaid, its place would stay a gap in all that follows, and this machine would state nothing any more and
                // never say why. What comes now of what had settled doesn't get here (pe-agree's `Node::fill`).
                self.lose_rerun(f);
            } else if f < self.base_frame() && !self.note_lacked(f, &*source) {
                // A protocol fault (4.2): reported, and not acted on below the floor, or below my last import, whose
                // history the replica no longer has.
                self.faults += 1;
            } else if self.rerun.is_some() {
                // A change the running job's copy covers too.
                self.rerun_change(f, Brings::Shown, &*source);
            }
            // A late pose's preview at or below the change goes with it: from a key below its first frame, or the
            // floor's, which is a cut's state (`move_floor`), so the live history is a cut's again.
            let to = match self.set_from {
                Some(s) if s.0 <= f.0 => Frame(s.0.saturating_sub(1)),
                _ => f,
            }
            .max(self.rollback_floor());
            let t = self.costs.is_some().then(std::time::Instant::now);
            let restore = std::time::Instant::now();
            let deferring = self.deferred.is_some();
            // (M2 F6 E, row 5's 45 s profile: 60-65 frames re-stepped a tick in a drain) A report names its lowest frame
            // only, so a change below the floor rolled the live line back to the floor in case entries above it changed
            // too. Where none did (the live line stepped exactly what the source holds from there), the re-step would
            // give the same state, bit for bit: it is skipped. The change itself is the re-run's.
            let unchanged =
                !self.floor_rollback && f < to && self.set_from.is_none() && self.steps_match_from(to, &*source);
            if let Some(k) = (to < self.frame && !defer && !unchanged).then(|| self.roll_back(to)).flatten() {
                let awake = self.awake_count();
                self.resims.rolled_back(k, self.reached, restore.elapsed(), awake);
                if let Some(p) = self.costs.as_deref_mut() {
                    p.rewind(to, k, t.map_or(0, costs::since));
                }
                out.rolled_back_to = Some(k);
                out.changed_from = Some(f);
                self.note_rollback_depth(k);
                if f < to && self.rerun_floor.is_some_and(|(t, _)| to == t) {
                    self.reruns.below_swap_frames += self.reached.0.saturating_sub(k.0);
                }
                // R2: back at or below a deferred change (`roll_back` ended the marker), the live line steps it, and
                // a job running for deferred changes alone has nothing left to bring.
                if deferring && self.deferred.is_none() {
                    self.drop_deferred_job(k);
                }
            }
        }
        // Cells that came in are stepped from their own frame on.
        if let Some(k) = self.go_back_for_arrivals(&*source) {
            out.rolled_back_to = Some(out.rolled_back_to.map_or(k, |r| r.min(k)));
            self.note_rollback_depth(k);
        }
        // (M3 A8, 1c-1) After the change is routed, so one an inline roll-back took holds nothing. Who is a member changed
        // below where the live line now steps from: it goes on without the change, which shows in no state's heads (what
        // a late kick keeps out counts as held places, @engine-architect). Or the source left a branch it still holds.
        if members.is_some_and(|m| m < self.frame) || (changed.is_some() && self.left_path(&*source)) {
            self.full_hold = true;
        }
        // One the source names (the default answer, the first frame, lies below the change it came with and names none).
        let named = members.filter(|m| changed.is_some_and(|f| f <= *m));
        if named.is_some_and(|m| self.import_at.is_some_and(|j| m < j)) {
            self.read_lacked_members(&*source);
        }
        // Behind what the running job was fed, though the live line may have taken it: the job's copy lacks it.
        self.followup_members |= self.rerun.is_some()
            && members.is_some_and(|m| m < self.rerun_fed && self.rerun_followup.is_some_and(|g| g <= m));
        self.replay_late_modules(&mut out, &*source);
        self.end_late_module_hold();
        self.live_check_poll(&*source);
        // A late `Move` the coalescer holds back is previewed before the live line steps on, so the body takes it in
        // this advance's steps, as a release would (@fable-reviewer's order finding); hands are previewed after.
        if let Some(held) = source.held_from()
            && self.rerun_quiet()
        {
            self.preview_late_moves(held, &*source);
        }
        self.run(present, &*source, &mut budget, &mut out);
        // The local member's prediction of its own code commit ended (logic.md 6.2a's option (i)): step again from its
        // commit frame under the rule, in this advance (`WorldModel::take_replay_from`). The preview's keyframes, live
        // roots and transfers go with the history it replaces (C4): asked before the replay is taken, while the model
        // still names the preview's first frame.
        let preview = self.world.predicted_from();
        if let Some(c) = self.world.take_replay_from() {
            // The preview's history below the floor goes with the rest of it (C4; @fable-reviewer).
            if let Some(p) = preview {
                self.drop_history_above(Frame(p.0.saturating_sub(1)), false);
            }
            // (M2 F6 E, @engine-architect) Below the floor the frames from the commit up go through a re-run, as any
            // change below the floor does; the live line rolls back to the floor at most.
            if c < self.rollback_floor() {
                self.full_hold = true;
                self.rerun_change(c, Brings::Action, &*source);
            }
            let to = c.max(self.rollback_floor());
            let t = self.costs.is_some().then(std::time::Instant::now);
            let restore = std::time::Instant::now();
            if let Some(k) = (to < self.frame).then(|| self.roll_back(to)).flatten() {
                let awake = self.awake_count();
                self.resims.rolled_back(k, self.reached, restore.elapsed(), awake);
                if let Some(p) = self.costs.as_deref_mut() {
                    p.rewind(to, k, t.map_or(0, costs::since));
                }
                out.rolled_back_to = Some(out.rolled_back_to.map_or(k, |r| r.min(k)));
                out.replay_from = Some(c);
                self.note_rollback_depth(k);
            }
            self.run(present, &*source, &mut budget, &mut out);
        }
        self.live_check_tick(&*source);
        if self.lacks_then.first().is_some_and(|(at, ..)| self.frame >= *at) {
            let (_, back, (chain, seq)) = self.lacks_then.remove(0);
            let began = *self.import_at.get_or_insert(Frame(self.frame.0.saturating_sub(back)));
            self.lacked.insert((chain, seq, Frame(began.0.saturating_sub(2))));
        }
        if let Some((_, back)) = self.loses.take_if(|(at, _)| self.frame >= *at) {
            self.lose_rerun(Frame(self.frame.0.saturating_sub(back)));
        }
        self.look_for_ends();
        self.look_for_answers();
        // A late pose the coalescer holds back is previewed on the live state (pe-app's coalescer).
        // A previewed hand's body target lasts one advance (@fable-reviewer's condition 3).
        self.body_targets.clear();
        if let Some(held) = source.held_from()
            && self.rerun_quiet()
        {
            self.preview_late_poses(held, &*source);
        }
        // (M2 F6, replica.md 14.2) The time floor: the grid frame at or below the present less the on-loop window.
        {
            let every = self.config.cut_every.max(1);
            let at = Frame(self.frame.0.saturating_sub(self.on_loop_window(&*source)) / every * every);
            if at > self.time_floor {
                self.move_floor_to(at);
            }
        }
        // The ring's policy holds without a finalize too, so memory stays logarithmic in the unconfirmed span.
        let tail = self.tail();
        if let Some(r) = self.l4log.as_deref_mut() {
            r.advanced(tail, self.frame);
            r.reseeds(self.physics.coupling_reseeds(), self.physics.coupling_costs());
        }
        // The set cursor follows the tail before anything below it may go (@engine-architect's ruling).
        self.catch_up_set_cursor(tail, &*source);
        self.trim_entry_log(tail);
        let dropped = self.ring.trim(self.config.policy, self.frame, self.floor_frame(), tail);
        self.derive(dropped);
        self.trim_arrivals();
        self.tree_ahead();
        let oldest = self.ring.frames().next();
        if let Some(oldest) = oldest {
            let (floor, first) = (self.rollback_floor(), self.first.as_ref().map(|(f, _)| *f));
            let has = |f: Frame| {
                self.ring.get(f).is_some()
                    || self.derived.contains_key(&f)
                    || self.rerun_states.contains_key(&f)
                    || self.given.contains_key(&f)
                    || first == Some(f)
            };
            self.telling.trim(oldest.min(tail), floor, &self.cells.arrivals.ends(), has);
            self.lean_parts();
        }
        self.leave_cells();
        let floor = self.rollback_floor();
        if let Some(notes) = self.diary.as_deref_mut() {
            notes.fold(floor, notes::SLACK);
        }
        source.rerun_reads_from(self.log_reads_low());
        if self.horizon.is_some() {
            let tail = self.tail();
            debug_assert!(
                self.reported_tail.is_none_or(|t| tail >= t),
                "the tail went back from {:?} to {tail:?}",
                self.reported_tail
            );
            self.reported_tail = Some(tail);
            // The ring's trim may have raised the tail (a derived state above it).
            self.catch_up_set_cursor(tail, &*source);
            source.keep_from(tail);
            // L2: a swapped copy's states below the tail serve no history any more.
            self.rerun_states.retain(|f, _| *f >= tail);
            // (The shallow-deferral ticket) Nor do the fold's marks below the tail the source was just told: the base
            // search reads them from the told tail up, the fold restarts at the mark at the tail, and `set_at` reads from
            // the tail. Trimmed here, at the report, never against a tail computed later (@fable-reviewer): a change
            // arriving in between has bases down to the told tail, and a mark the fold passed isn't made again.
            if self.fold_marks.first_key_value().is_some_and(|(k, _)| *k < tail) {
                self.fold_marks = self.fold_marks.split_off(&tail);
            }
        }
        self.rerun_tick(present, &*source);
        // Nothing waits on a re-run any more: nothing is held, whatever change comes next (@neon-reviewer).
        self.full_hold &= self.pending_late_low().is_some();
        self.followup_members &= self.rerun_followup.is_some();
        // The re-run counts as this advance left them, its job's start, report or end included (@neon-reviewer).
        if let Some(r) = self.l4log.as_deref_mut() {
            r.reruns(self.reruns);
            if self.l4_jobs.len() > self.l4_jobs_logged {
                r.jobs(&self.l4_jobs[self.l4_jobs_logged..]);
                self.l4_jobs_logged = self.l4_jobs.len();
            }
        }
        // A swap in this advance (P6): the live line went back to T, and the records from the late entry's frame up
        // were corrected; the driver drops what it cached from there.
        if let Some((low, t)) = self.swapped.take() {
            out.rolled_back_to = Some(out.rolled_back_to.map_or(t, |r| r.min(t)));
            out.corrected_from = Some(low);
        }
        // R2: a deferred change's live line put back (`put_back_deferred`).
        if let Some(k) = self.put_back.take() {
            out.rolled_back_to = Some(out.rolled_back_to.map_or(k, |r| r.min(k)));
        }
        // (A): a kept span's records restored, with the live line unchanged.
        if let Some(g) = self.kept_corrected.take() {
            out.corrected_from = Some(out.corrected_from.map_or(g, |c| c.min(g)));
        }
        let (back, floor) = (self.frame >= self.reached, self.rollback_floor());
        if let Some(p) = self.costs.as_deref_mut() {
            if back {
                p.caught_up();
            }
            p.trim(floor);
        }
        // A rung-1 replay restores `Cv`, which stays below the floor while later cuts go `Diverged` (the floor moves,
        // `Cv` doesn't), and re-steps from there: the observer keeps the replaced history from `Cv` on, or that
        // replay's seeds and growth lose every frame between.
        let cv = self.rung1_low().min(floor);
        if let Some(o) = self.reach.as_deref_mut() {
            if back {
                o.caught_up();
            }
            o.trim(floor.min(cv));
        }
        self.counters.frames_resimulated += out.resimulated;
        self.counters.corrections += u32::from(out.resimulated > 0);
        let job = self.rerun.as_ref().map(|j| (self.rerun_base, j.frame()));
        let awake = self.awake_count();
        self.resims.advanced(present, self.frame, job, self.rerun_thread.is_some(), awake);
        out.caught_up = self.frame >= present;
        // A view at the newest frame the live history completed, whether or not it is the present (S2 v1.10; F3's
        // S5, "the fastest machine sets the pace"), so a replica that trails wall time still shows its world. Never
        // during a re-simulation: one that rolled back publishes again once it is back at `reached`, so no view goes
        // back in time. Nor while a replay (rung 1's, or an import's catch-up) is under way.
        // The swaps' queued records this advance notes: told in this view.
        self.drain_notes();
        // Records this advance settled (a preview that ended in its steps lowers no more): told in this view.
        let settled = self.records_settled();
        self.settle_at(settled, &*source);
        if self.frame >= self.reached && (out.stepped > 0 || out.resimulated > 0) {
            self.publish();
        }
        debug_assert!(
            self.rerun_followup.is_some_and(|f| f <= self.frame)
                || self.rerun.as_ref().is_none_or(|job| self.rerun_fed <= self.frame && job.frame() <= self.frame),
            "the cap: the job read up to {:?}, its copy at {:?}, live at {:?}, no follow-up below it ({:?})",
            self.rerun_fed,
            self.rerun.as_ref().map(|job| job.frame()),
            self.frame,
            self.rerun_followup
        );
        // What a root may step after this advance (`root_of_set`'s re-steps): the reserve and what advance left.
        self.root_allow = self.root_reserve().saturating_add(budget);
        self.note_lacking_modules();
        self.advance_set_cursor(&*source);
        self.poll_hold(&*source);
        out
    }

    /// The outcome my live history gave `entry`, and its frame. `None` for an entry this replica has not applied: one
    /// not stepped yet, one in a frame an abandoned replay never reached, or one above the floor and below my last
    /// import's cut, whose history the import replaced (@design-reviewer's Low on 7a360722).
    fn outcome(&self, entry: &EntryRef) -> Option<(Frame, Outcome)> {
        self.outcomes.get(entry).cloned()
    }

    fn outcomes_held(&self) -> usize {
        self.outcomes.len()
    }

    /// (M2 F6, replica.md 14.1) The root at signature frame `frame` of my kept history: the root recorded with the
    /// state's heads there (taken by the live step that recorded them, or by the re-run's copy that passed the frame,
    /// [`Self::sig_heads`]); else the root of that set ([`Self::root_of_set`]: the live root, an owed keyframe, or a
    /// re-step from an unflagged base), which is then recorded. A frame never recorded (below my base, or a joiner's
    /// below its start) is `NotKept`.
    fn root_at(&mut self, frame: Frame, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        if !pe_seams::is_sig_frame(frame, self.sig_interval()) {
            return Err(RootError::NotKept);
        }
        if frame > self.frame {
            return Err(RootError::NotYetSimulated);
        }
        if self.stopped_short_of(frame) {
            return Err(RootError::Damaged);
        }
        let Some(state) = self.sig_heads.get(&frame) else { return Err(RootError::NotKept) };
        if let Some(root) = state.root {
            return Ok(root);
        }
        if frame < self.base_frame() {
            return Err(RootError::NotKept);
        }
        let heads = state.heads.clone();
        let root = self.root_of_set(frame, &heads, &*source)?;
        if let Some(state) = self.sig_heads.get_mut(&frame) {
            state.root = Some(root);
        }
        Ok(root)
    }

    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>> {
        self.held.get(root).map(|h| -> Box<dyn Tree + '_> { Box::new(self.held_tree(h)) })
    }

    fn with_tree(&self, root: &Hash, job: pe_seams::TreeJob) -> bool {
        let Some(tree) = self.held.get(root).map(|h| self.held_tree(h)) else { return false };
        aside(self, "answer", move || job(&*tree));
        true
    }

    fn physics_image(&self, root: &Hash) -> Option<PhysicsImage> {
        self.held.get(root).map(|h| PhysicsImage {
            domain: self.domain,
            frame: h.frame,
            global: h.global,
            bytes: h.transfer.clone(),
        })
    }

    /// (S2 v1.35) Pin my state at a take's image frame from its pull's start, or release the pin.
    fn keep_diff_base(&mut self, at: Option<Frame>) {
        match at {
            Some(g) if self.diff_pin.as_ref().is_none_or(|(p, _)| *p != g) => self.pin_diff_base(g),
            Some(_) => {}
            None if self.history.is_none() => self.diff_pin = None,
            None => {}
        }
    }

    fn pull_base(&mut self, at: Option<Frame>) -> pe_seams::PullBase {
        if self.own_base.as_ref().is_some_and(|b| Some(b.at) != at) {
            let old = self.own_base.take();
            self.free_beside(old.map(Old::Base));
        }
        let Some(g) = at else { return pe_seams::PullBase::None };
        if self.own_base.is_none() {
            let Some(aside) = self.aside.filter(|_| !self.own_base_refused) else {
                return pe_seams::PullBase::None;
            };
            let pinned = self.diff_pin.as_ref().filter(|(p, _)| *p == g).and_then(|(_, mine)| mine.as_ref());
            let kept = pinned.map(|(own, _)| own.clone()).or_else(|| self.own_state(g).map(|(own, _)| own));
            // Else my newest keyframe: more moved since, but what rests is the same. Else the live world as it is, whose
            // physics are then fetched whole.
            let newest =
                || self.ring.newest_at_or_before(self.frame).find_map(|(f, _)| self.own_state(f).map(|(own, _)| own));
            let live = || OwnState { at: self.frame, world: self.world.save(), physics: None, rows: None };
            let own = kept.or_else(newest).unwrap_or_else(live);
            let made = Arc::new(OnceLock::new());
            (aside.tree)(self, own, made.clone());
            self.own_base = Some(OwnBase { at: g, made, taken: None });
        }
        match self.own_base.as_ref().map(|b| in_cell(&b.made)) {
            Some(Ok(_)) => pe_seams::PullBase::Ready,
            Some(Err(true)) => pe_seams::PullBase::Making,
            _ => pe_seams::PullBase::None,
        }
    }

    fn pull_base_tree(&self) -> Option<&dyn Tree> {
        self.own_base.as_ref()?.made.get().map(|m| &*m.tree as &dyn Tree)
    }

    fn physics_part(&self, root: &Hash, ids: &[ObjectId]) -> Option<std::sync::mpsc::Receiver<Bytes>> {
        self.part_of_held(root, ids)
    }

    fn take_groups(&mut self, global: Hash, part: Bytes) {
        self.put_groups_in(global, part)
    }

    fn groups_taken(&mut self) -> pe_seams::GroupsTaken {
        self.groups_put_in()
    }

    fn rerun_onto_own(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        ReplicaImpl::rerun_onto_own(self, frame, root, import, source)
    }

    fn take_portion(&mut self, portion: pe_seams::Portion, _source: &mut dyn EntrySource) {
        self.portion_in(portion)
    }

    fn portion(&mut self, source: &mut dyn EntrySource) -> pe_seams::PortionState {
        self.portion_now(source)
    }

    fn is_part(&self) -> bool {
        self.part_from.is_some()
    }

    fn start_in_part(
        &mut self,
        came: &pe_seams::presence::walking::Came<'_>,
        of: (pe_seams::LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<pe_seams::Started, pe_seams::presence::walking::NotTaken> {
        self.start_common(came, of, source)
    }

    fn start_beside(
        &mut self,
        came: &pe_seams::presence::walking::Came<'_>,
        of: (pe_seams::LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<pe_seams::Started, pe_seams::presence::walking::NotTaken> {
        self.begin_beside(came, of, source, false)
    }

    fn start_to_look(
        &mut self,
        came: &pe_seams::presence::walking::Came<'_>,
        of: (pe_seams::LineId, Hash),
        source: &mut dyn EntrySource,
    ) -> Result<pe_seams::Started, pe_seams::presence::walking::NotTaken> {
        self.begin_beside(came, of, source, true)
    }

    fn look_beside(&mut self, on: bool) {
        self.look.iter_mut().for_each(|l| l.on = on);
    }

    fn looked_at(&self) -> Option<&dyn Replica> {
        self.look.as_ref().filter(|l| l.on)?;
        self.beside.as_deref().map(|b| b as &dyn Replica)
    }

    fn beside(&mut self) -> Option<&mut dyn Replica> {
        self.beside.as_deref_mut().map(|b| b as &mut dyn Replica)
    }

    fn lacks_from_before(&self) -> bool {
        // A job that begins before it clears it as it starts. One that waits to begin there may still bring it in, and no other does.
        let lost = self.open_loss().is_some_and(|l| self.rerun_pending.is_none_or(|p| p > l));
        // Not for a script that can't be built here: the others' world brings none ([`Self::without_a_script_from`]).
        self.world.in_parts()
            && (lost || self.lacks_an_action() || self.import_at.is_some() && self.told_members.is_some())
    }

    fn let_loss_be(&mut self) -> bool {
        if !self.world.in_parts() {
            return false;
        }
        // The change stays lost: no state here has it, and none is to wait for it.
        let lost = self.open_loss().is_some();
        if lost {
            (self.loss_let, self.loss_anew) = (true, None);
        }
        // Nor for an action from before this world began. But for one by which somebody comes or goes: who is a member can't differ from what
        // everybody has signed.
        let lacks = self.lacks_an_action() && !self.lacks_a_member_change();
        if lacks {
            self.began_lacking = false;
            self.lacked_let = self.lacked.clone();
            self.lacked.iter().for_each(|(chain, seq, _)| self.let_be.insert(*chain, *seq));
        }
        lost || lacks
    }

    fn lacks_a_member_change(&self) -> bool {
        !self.lacked_members.is_empty() && self.lacks_an_action()
    }

    fn leave_beside(&mut self) {
        self.give_up_beside();
    }

    fn go_over_beside(&mut self) -> bool {
        self.become_beside()
    }

    fn keep_stated_from(&mut self, from: Option<Frame>) {
        self.given_from = from;
    }

    /// (S2 v1.35) The diff the last history job's swap took at its base ([`ReplicaImpl::note_history_diff`]).
    fn differing_at(&self, frame: Frame) -> pe_seams::DiffAt {
        match &self.history_diff {
            // Being compared beside this thread, until its answer is in.
            Some(d) if d.at == frame => match in_cell(&d.answer) {
                Ok(answer) => answer.clone(),
                Err(true) => pe_seams::DiffAt::NotYet,
                Err(false) => pe_seams::DiffAt::Gone,
            },
            _ if self.history.as_ref().is_some_and(|h| h.base == frame) => pe_seams::DiffAt::NotYet,
            _ => pe_seams::DiffAt::Gone,
        }
    }

    /// The roots being served (S2 v1.9). Only recorded: the release after the next vote or finalize keeps them, and
    /// drops a root a later call left out, so a call never changes what is held by itself, nor any root or vote.
    fn set_served(&mut self, roots: &[Hash]) {
        self.served.clear();
        self.served.extend_from_slice(roots);
        // M2 F5: an image's state goes with its serve (no final cut releases it).
        self.release_images();
    }

    fn hold_at(&mut self, at_or_below: Frame, at_least: Option<Frame>, source: &dyn EntrySource) -> HoldAt {
        ReplicaImpl::hold_at_async(self, at_or_below, at_least, source)
    }

    fn hold_done(&mut self) -> Option<HoldAt> {
        ReplicaImpl::hold_done(self)
    }

    fn state_makings(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<StateMakings> {
        ReplicaImpl::state_makings(self, at_or_below, source)
    }

    fn cancel_hold(&mut self) {
        ReplicaImpl::cancel_hold(self)
    }

    fn first_unvouched(&self) -> Option<Frame> {
        ReplicaImpl::first_unvouched(self, true, true)
    }

    fn first_withheld(&self) -> Option<Frame> {
        let to_tell = self.notes.iter().filter_map(NoteBatch::next_frame).min();
        [ReplicaImpl::first_unvouched(self, true, true), to_tell].into_iter().flatten().min()
    }

    /// M2 F5: a donor's image at the signed frame, against the signed root ([`ReplicaImpl::import_signed`]).
    fn import_signed(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        self.import_beside(frame, root, import, source)
    }

    fn import_again(&mut self, frame: Frame, root: Hash, source: &mut dyn EntrySource) -> Result<Hash, ImportError> {
        self.import_ready(frame, root, source)
    }

    fn start_over(&mut self, source: &dyn EntrySource) -> Result<pe_seams::StartedOver, StartOverRefused> {
        ReplicaImpl::start_over(self, source)
    }

    fn rerun_from_signed(
        &mut self,
        frame: Frame,
        root: Hash,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        ReplicaImpl::rerun_from_signed(self, frame, root, import, source)
    }

    fn history_is_taken(&mut self) {
        ReplicaImpl::history_is_taken(self)
    }

    fn cancel_history(&mut self) {
        ReplicaImpl::cancel_history(self)
    }

    fn recheck(&mut self, from: Frame, source: &dyn EntrySource) -> Result<(), RootError> {
        ReplicaImpl::recheck(self, from, source)
    }

    fn history_base_snapshot(&self) -> Option<(Frame, Arc<dyn std::any::Any + Send + Sync>)> {
        let h = self.history.as_ref().filter(|h| h.cell.checked.load(Ordering::SeqCst))?;
        let snapshot = h.cell.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        Some((h.base, snapshot))
    }

    fn view(&self) -> Arc<FrameView> {
        self.view.clone()
    }

    fn world_snapshot(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        // The final frame the view names: the last agreed cut's, or the genesis cut's before any.
        self.world.snapshot(self.settled())
    }

    fn state_to_save(&mut self) -> Option<StateToSave> {
        let world = self.world.snapshot(self.settled())?;
        let last = self.ring.at_or_before(self.frame).map(|(_, k)| Arc::clone(&k.image));
        let physics = self.save_by_group(last.as_deref());
        Some(StateToSave { world, physics: physics.map(|p| p as Arc<dyn std::any::Any + Send + Sync>) })
    }

    fn places(&mut self) -> Option<&mut dyn pe_seams::Places> {
        let as_places = self.places?;
        Some(as_places(self))
    }

    fn agreed_snapshot(&self) -> Option<(Frame, Arc<dyn std::any::Any + Send + Sync>)> {
        let (frame, saved) = self.agreed_state()?;
        W::snapshot_of(saved, frame).map(|s| (frame, s))
    }

    fn view_wrong(&self) -> Option<&str> {
        self.kept_view.wrong.as_deref()
    }

    /// P5: the running job's age and gap in live frames as of the last advance, whether it stalled, and the stalls.
    fn rerun_status(&self) -> pe_seams::RerunStatus {
        let job = self.rerun_since.filter(|_| self.rerun.is_some()).map(|since| pe_seams::RerunJob {
            age: self.rerun_now.0.saturating_sub(since.0),
            gap: self.rerun_gap,
            stalled: self.catchup_stalled,
            for_places: self.job_for_places,
        });
        pe_seams::RerunStatus {
            job,
            stalls: self.reruns.catchup_stalls,
            stranded: self.reruns.stranded,
            fold_fallbacks: self.reruns.fold_fallback_after_swap,
            fold_tail_restarts: self.reruns.fold_tail_restarts,
            no_base: self.reruns.no_base,
            stranded_alone: self.reruns.stranded_alone,
            capped: self.reruns.catchup_capped,
            // The swap's T standing too (@engine-architect): below T, P4's finalize moves the floor without a state and
            // `Cv` stays put, so a held frame raised to a final cut below T has no floor state to rebase on, the same
            // failure as during the job. `rerun_late` covers that stretch today; this term keeps it covered.
            under_way: self.rerun_late || !self.rerun_idle() || self.rerun_floor.is_some(),
            lacking_from: self.pending_late_low(),
            horizon_violations: self.horizon_violations,
            parked_waits: self.reruns.parked_waits,
            parked_wait_max: (self.reruns.parked_wait_max).max(
                self.swap_wait
                    .filter(|_| self.rerun.is_some())
                    .map_or(0, |since| self.rerun_now.0.saturating_sub(since.0)),
            ),
            followups: self.reruns.followups,
            followup_frames: self.reruns.followup_frames,
            followup_unpinned: self.reruns.followup_unpinned,
            final_waits: self.reruns.final_waits,
            spill_reads: self.spill_reads.load(Ordering::Relaxed),
            lost_refused: self.lost_refused,
            // While it holds: a lost re-run with nothing running (the state that refuses covered cuts).
            lost_since: self.open_loss().filter(|_| self.rerun_idle()),
            lost: self.open_loss(),
            lost_why: self.lost_why.filter(|_| self.open_loss().is_some()),
            unapplied_from: [self.open_loss().filter(|_| self.rerun_idle())]
                .into_iter()
                .chain(self.late_gone_modules().into_iter().map(|(_, f)| Some(f)))
                .flatten()
                .min(),
            late_module: self.late_gone_modules().into_iter().min_by_key(|(_, f)| *f),
            lacked_from: self.lacked.iter().map(|(_, _, stamp)| *stamp).min(),
            replaced: self.replaced_span(),
            swapped_holds: self.swapped_holds,
            swapped_hold_checks: self.swapped_checks.checks.load(Ordering::Relaxed),
            swapped_hold_mismatches: self.swapped_checks.mismatches.load(Ordering::Relaxed),
            swapped_hold_unchecked: self.swapped_unchecked,
            swapped_hold_live_bases: self.swapped_live,
            swapped_hold_frames_max: self.swapped_frames_max,
            swapped_hold_ns_max: self.swapped_ns_max,
            swapped_hold_no_entries: self.swapped_checks.no_entries.load(Ordering::Relaxed),
            lowered: self.reruns.lowered,
            lowered_ns_max: self.reruns.lowered_ns_max,
            root_slices: self.root_stats.slices,
            root_slice_frames: self.root_stats.frames,
            root_longest_slice_ns: self.root_stats.longest_ns,
            root_longest_slice_frames: self.root_stats.longest_frames,
            root_dropped: self.root_stats.dropped,
            root_carried: self.root_stats.carried,
            // The value my_root's `Damaged` below an import tests (`imported`, cleared once a final cut at or above it
            // is finalized), not row B's `import_at`.
            below_import: self.imported.map(|(c, _)| c.frame),
            jobs_started: self.reruns.started,
            jobs_failed: self.reruns.failed,
            jobs_no_base: self.reruns.no_base + self.reruns.feed_gone,
            history: self.history.as_ref().map(|h| pe_seams::HistoryJob {
                base: h.base,
                checked: h.cell.checked.load(Ordering::SeqCst),
                behind: self.frame.0.saturating_sub(self.rerun.as_ref().map_or(h.base, |j| j.frame()).0),
            }),
            history_swaps: self.reruns.history_swaps,
            history_mismatches: self.reruns.history_mismatches,
            history_failed: self.reruns.history_failed,
            history_onto_own_refused: self.reruns.history_onto_own_refused,
            history_superseded: self.reruns.history_superseded,
            recheck: self.recheck.as_ref().map(|r| r.status),
            root_longest_walk_ns: self.root_stats.longest_walk_ns,
            root_dropped_walking: self.root_stats.dropped_walking,
            root_dropped_frames: self.root_stats.dropped_frames,
            root_drops: self.root_stats.drops,
            root_working: None,
        }
    }

    fn sig_points_due(&mut self, horizon: Option<Frame>, max: usize, source: &dyn EntrySource) -> Vec<SigPoint> {
        // Below the floor (the newest final cut) and below a swap's frame no on-loop rollback goes.
        let low = self.floor_frame().max(self.rerun_floor().unwrap_or(Frame(0)));
        self.sig_points(low, horizon, max, source)
    }

    fn sig_counts(&self) -> SigCounts {
        ReplicaImpl::sig_counts(self)
    }

    fn take_lasting_gaps(&mut self) -> Vec<pe_seams::LastingGap> {
        std::mem::take(&mut self.lasting_gaps)
    }

    fn pushed_out(&self) -> u64 {
        ReplicaImpl::pushed_out(self)
    }

    fn go_on_without(&mut self, silent: &[pe_seams::Silent]) {
        ReplicaImpl::go_on_without(self, silent)
    }

    fn member_since(&self, who: &MemberKey) -> Option<Frame> {
        self.world.pe_world().map(|w| w.came(who))
    }

    fn open_parts(&self) -> Option<pe_seams::OpenParts> {
        ReplicaImpl::open_parts(self)
    }

    fn ends(&self) -> pe_seams::statement::Ends {
        self.world.ends()
    }

    fn part_ends(&self, me: &MemberKey) -> bool {
        let left = self.world.pe_world().and_then(|w| w.left(me));
        left.is_some_and(|l| l.until.is_some() && l.on.is_none())
    }

    fn part_ended_at(&self, who: &MemberKey) -> Option<Frame> {
        self.world.pe_world()?.left(who).filter(|l| l.on.is_none()).map(|l| l.at)
    }

    fn has_of(&self, who: &MemberKey, begun: Frame) -> Option<pe_seams::statement::Words> {
        ReplicaImpl::has_of(self, who, begun)
    }

    fn asked_of(&self, me: &MemberKey) -> Vec<pe_seams::statement::Asked> {
        self.world.pe_world().map(|w| w.asked_of(me)).unwrap_or_default()
    }

    fn in_parts(&self) -> bool {
        self.world.in_parts()
    }

    fn walks(&mut self) -> Option<&mut dyn pe_seams::presence::walking::Walks> {
        self.world.in_parts().then_some(self as &mut dyn pe_seams::presence::walking::Walks)
    }

    fn states_as(&mut self, me: MemberKey, every: u64, settled: Option<Frame>) {
        self.telling.begins_as = Some((me, every));
        self.open_since = Some(settled.unwrap_or_default());
        self.had_settled = self.had_settled.max(self.open_since);
        self.telling.settled = self.telling.settled.max(settled);
    }

    fn tells(&mut self) -> Option<&mut dyn pe_seams::told::Tells> {
        self.world.in_parts().then_some(self as &mut dyn pe_seams::told::Tells)
    }

    fn returns(&mut self) -> Option<&mut dyn pe_seams::returning::Returns> {
        let of = self.returns.filter(|_| self.world.in_parts())?;
        Some(of(self))
    }

    fn passed(&self) -> Option<&dyn pe_seams::Passed> {
        self.telling.on().then_some(self as &dyn pe_seams::Passed)
    }

    fn parts_held(&self) -> Vec<(Frame, Hash)> {
        // A late entry changes everything from its frame on, once the re-run brings it in. What none will bring in any more leaves a wrong
        // world from there on.
        let end = self.late_low().unwrap_or(Frame(u64::MAX));
        let held = self.sig_signed.iter().take_while(|(f, _)| **f <= end).filter(|(f, (digest, root))| {
            (self.sig_heads.get(f)).is_some_and(|s| s.part.is_some() && s.digest == *digest && s.root == Some(*root))
        });
        held.map(|(f, (_, root))| (*f, *root)).collect()
    }

    fn part_at(&self, frame: Frame) -> Option<(Hash, Arc<dyn pe_seams::Part>)> {
        let s = self.sig_heads.get(&frame)?;
        Some((s.digest, s.part.clone()?))
    }

    fn physical_players(&self) -> bool {
        self.world.physical_players()
    }

    fn own_feet(&self) -> pe_seams::OwnFeet {
        self.own_feet.1
    }

    fn hold_members_from(&mut self, from: Option<Frame>) {
        self.told_members = from;
    }

    fn live_line(&self, source: &dyn EntrySource) -> Option<pe_seams::LiveLine> {
        let mut heads: BTreeMap<ChainId, u64> = match self.vector.base() {
            None => BTreeMap::new(),
            Some(r) if self.import_root == Some(r) => {
                self.import_chain_heads.iter().map(|h| (h.chain, h.seq)).collect()
            }
            Some(_) => return None,
        };
        for (chain, m) in self.vector.chains() {
            let from = heads.get(chain).copied().unwrap_or(0);
            let lead = (m.first > from + 1).then(|| (from + 1, m.first - 1));
            let left_out = |(a, b): &(u64, u64)| self.let_be.out(source, chain, a - 1, *b) == b - a + 1;
            let hole = lead.into_iter().chain(self.vector.gaps(chain)).find(|g| !left_out(g));
            heads.insert(*chain, hole.map_or(m.seq, |(a, _)| a - 1));
        }
        let job = self.rerun.is_some() && !self.recheck_only;
        let back = |f: Frame| self.frame.0.saturating_sub(f.0);
        let late = self.pending_late_low();
        let first = if job { self.rerun_gap } else { late.map_or(0, back) };
        let restarts = self.reruns.started + self.reruns.restarts + self.catchup_restarts;
        Some(pe_seams::LiveLine {
            heads: heads.into_iter().collect(),
            lacked: self.lacked.iter().map(|(chain, _, _)| *chain).collect(),
            pending: late.is_some(),
            left: first + self.rerun_followup.filter(|_| job).map_or(0, back),
            restarts: u32::try_from(restarts).unwrap_or(u32::MAX),
            lost: self.open_loss().is_some(),
        })
    }

    fn world_has(&self) -> Option<Vec<pe_seams::agree::ChainRun>> {
        let mut runs: Vec<_> = match self.vector.base() {
            None => Vec::new(),
            Some(r) if self.import_root == Some(r) => {
                self.import_chain_heads.iter().map(|h| (h.chain, 1, h.seq)).collect()
            }
            Some(_) => return None,
        };
        for (chain, m) in self.vector.chains() {
            let mut from = m.first;
            for (a, b) in self.vector.gaps(chain) {
                runs.push((*chain, from, a - 1));
                from = b + 1;
            }
            runs.push((*chain, from, m.seq));
        }
        runs.sort_unstable();
        Some(runs)
    }

    /// The modules its world names (S2 v1.18), from the world model.
    fn module_sources(&self) -> Vec<(Hash, u64)> {
        self.world.module_sources()
    }

    /// Its runner's identity (crate::logic), or `None` without one.
    fn runner_identity(&self) -> Option<RunnerIdentity> {
        self.runner.as_ref().map(|r| RunnerIdentity(r.identity()))
    }

    /// The metered bytes of a module its runner holds.
    fn module(&self, hash: &Hash) -> Option<Bytes> {
        self.runner.as_ref().and_then(|r| r.module(hash))
    }

    fn modules(&self) -> Vec<(Hash, Bytes)> {
        self.runner.as_ref().map_or_else(Vec::new, |r| r.modules())
    }

    fn without_a_script(&self) -> Option<(Frame, bool)> {
        let from = self.without_a_script_from()?;
        let runner = self.runner.as_deref()?;
        let mut missed = self.modules_needed().into_iter().filter(|(m, at)| !self.is_accepted(m, *at));
        Some((from, missed.any(|(m, _)| runner.build_failed(&m))))
    }

    fn scripts_not_built(&self) -> Vec<([u8; 32], Frame)> {
        let Some(runner) = self.runner.as_deref().filter(|_| self.world.in_parts()) else { return Vec::new() };
        let all = self.world.script_activations().into_iter();
        all.filter(|(_, m, _)| runner.build_failed(m) && !runner.holds(m)).map(|(asset, _, at)| (asset, at)).collect()
    }

    fn goes_on_without_them(&mut self, on: bool) {
        if self.goes_on_without && !on {
            // What was stated without them stays so: it can't be taken back, and the frames after it rest on it. One that may still come held everything back all along.
            let until = self.frame;
            self.went_without.extend(self.module_gone.keys().map(|m| (*m, until)));
        }
        self.goes_on_without = on;
    }

    fn script_notes(&self) -> pe_seams::replica::ScriptNotes {
        let faults = self.runner.as_ref().map(|r| r.faults()).unwrap_or_default();
        let no_room = self.runner.as_ref().map(|r| r.no_room()).unwrap_or_default();
        let stopped_on = self.runner.as_ref().map(|r| r.stopped_on()).unwrap_or_default();
        let cycles = self.runner.as_ref().map(|r| r.cycle_notes()).unwrap_or_default();
        let from = self.runner.as_ref().map(|r| r.order_inputs()).unwrap_or_default();
        let mut cache = self.order_inputs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let order = match &*cache {
            Some((was, merged)) if Arc::ptr_eq(was, &from) && merged.not_running.iter().eq(self.not_run.keys()) => {
                merged.clone()
            }
            _ => {
                let mut merged = (*from).clone();
                merged.not_running = self.not_run.keys().copied().collect();
                let merged = Arc::new(merged);
                *cache = Some((from, merged.clone()));
                merged
            }
        };
        pe_seams::replica::ScriptNotes { not_run: self.not_run.clone(), faults, no_room, stopped_on, cycles, order }
    }

    fn physics_groups(&self) -> Option<pe_seams::PhysicsGroups> {
        let (groups, statics) = self.physics.live_groups();
        let groups =
            groups.into_iter().map(|g| pe_seams::PhysicsGroup { members: g.members, asleep: g.asleep }).collect();
        Some(pe_seams::PhysicsGroups { frame: self.frame, groups, statics })
    }
}

/// Forks (logic.md 10.4.1; @vdw-physics): a private replica on this machine, at the settled state, which nothing
/// sends, signs or hashes into anything shared.
impl<W: WorldModel + Clone> ReplicaImpl<W> {
    /// A new replica at the settled state ([`Self::agreed_state`]), exactly as it was there: that kept state's world
    /// model and a physics world rebuilt from its keyframe through this world's registry, as a re-run's copy is
    /// ([`CopyFrom::build`]), so its steps from there are an in-order history's [V tests/restore.rs,
    /// `a_fork_after_a_late_entry_below_a_kept_state_steps_as_the_full_replay`]. The state's vector is checked
    /// against `source`'s set at its frame ([`Self::set_at`]; @engine-architect): one that differs is skipped for the
    /// next older one, so a rule that let a wrong key through never forks from it [V `f6e_tests`].
    ///
    /// The fork has its own history from that frame up (its floor; a rollback never reaches below it), its own counts
    /// (no faults, no scripts, no runner: give it one with [`Self::with_runner`]), its own physics epoch and lineage,
    /// and this replica's record of absent blobs. `None` when no state is settled, or if the world's rate isn't this
    /// replica's, or the keyframe doesn't rebuild, or no kept state's vector is the set's. This replica is not changed.
    pub fn fork_at_agreed(&self, config: ReplicaConfig, source: &dyn EntrySource) -> Option<ReplicaImpl<W>> {
        let (c, key) = self
            .settled_keys()
            .into_iter()
            .find(|(f, key)| self.set_at(*f, source).is_some_and(|v| v == key.vector))?;
        let mut world = self.world.clone();
        world.restore(&key.world);
        let settings = world.settings();
        if settings.rate != self.rate {
            return None;
        }
        let physics = physics_config(config.physics, &settings, settings.rate).ok()?;
        let physics = PhysicsWorld::from_keyframe_with(physics, &key.image, &self.physics.registry_snapshot()).ok()?;
        let mut r = ReplicaImpl::over(world, config, physics);
        r.frame = c;
        r.reached = c;
        r.epoch += 1;
        r.lineage += 1;
        r.vector = key.vector.clone();
        r.time_floor = c;
        if r.is_cut_frame(c)
            && let Some(root) = r.take_root()
        {
            r.live.insert(c, root);
        }
        r.keyframe(c);
        r.ring.pin([c]);
        // Its history starts here, as a new replica's does at frame 0: its first state.
        r.first = r.ring.get(c).cloned().map(|k| (c, k));
        r.absent = self.absent.clone();
        r.publish();
        Some(r)
    }
}

/// Test-only damage to the physics world (feature `test-util`; it stays out of shipped builds only because no crate
/// turns it on outside its `[dev-dependencies]`, and the gate doesn't check it): M1's "What the hash covers" for the physics, the divergence most likely in practice. A body's state
/// lives in the physics world, and `take_root` rewrites every `BodyState` row from it before each root, so damage to
/// the world model's row never reaches a root (pe-diverge tests/kinds.rs); damage here does.
#[cfg(feature = "test-util")]
impl<W: WorldModel> ReplicaImpl<W> {
    /// Adds `dv` to a body's linear velocity in the live physics world, bypassing every check but the physics' own
    /// bounds. False if `id` has no moving body, or the result is out of bounds.
    pub fn damage_body(&mut self, id: ObjectId, dv: [f32; 3]) -> bool {
        let Ok((mut linear, angular)) = self.physics.velocity(id) else { return false };
        for (v, d) in linear.iter_mut().zip(dv) {
            *v += d;
        }
        self.physics.set_velocity(id, linear, angular).is_ok()
    }

    /// Saves the live state as the keyframe at the current frame, replacing the one there: damage made since is then
    /// part of the saved state too, as for a member that started from a wrong state, so a replay reproduces it.
    /// Snapshots held for roots (the floor's, `Cv`'s) are not changed (@vdw-physics).
    pub fn rekeyframe(&mut self) {
        self.keyframe(self.frame);
        // (M2 F6) The first state at this frame is a re-run's base there before the ring's (`base_kind`): it goes the
        // same way, or a recheck from it would step the state from before the damage.
        if self.first.as_ref().is_some_and(|(f, _)| *f == self.frame)
            && let Some(key) = self.ring.get(self.frame).cloned()
        {
            self.first = Some((self.frame, key));
        }
    }
}

/// (The bundle-only diff) The entry set a pinned state stepped: its absolute heads in chain order, `Holed` when it
/// lacks an entry below a head (it names a set it doesn't hold, so it differs from any signed one), or `Unknown` when
/// it counts from an import whose heads aren't mine.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MySet {
    Heads(Vec<ChainHead>),
    Holed,
    Unknown,
}

/// A pinned state for the bundle-only diff, and the entry set it stepped.
type Pinned<S> = (OwnState<S>, MySet);

/// (S2 v1.35, the bundle-only diff) The leaves two trees of one world differ in, in key order: the config, each table,
/// each domain's `physics_global`, and each object whose leaf hash differs or that only one side has. The objects tries
/// are descended together where their nodes' hashes differ, so the cost follows the differing objects, not the world.
/// `None` when either side's world node can't be read: unknown, never "no difference" (@fable-reviewer's low).
pub(crate) fn differing_trees(mine: &dyn Tree, theirs: &dyn Tree) -> Option<Vec<pe_seams::LeafKey>> {
    use pe_seams::{LeafKey, Node, TreePath};
    let mut out = BTreeSet::new();
    let (Some(Node::World { config: ca, domains: da, .. }), Some(Node::World { config: cb, domains: db, .. })) =
        (mine.node(&TreePath::World), theirs.node(&TreePath::World))
    else {
        return None;
    };
    if ca != cb {
        out.insert(LeafKey::Config);
    }
    if let (Some(Node::Tables(ta)), Some(Node::Tables(tb))) =
        (mine.node(&TreePath::Tables), theirs.node(&TreePath::Tables))
    {
        for i in 0..ta.len().max(tb.len()) {
            if ta.get(i) != tb.get(i)
                && let Ok(i) = u8::try_from(i)
            {
                out.insert(LeafKey::Table(i));
            }
        }
    }
    let (da, db): (BTreeMap<_, _>, BTreeMap<_, _>) = (da.into_iter().collect(), db.into_iter().collect());
    for d in da.keys().chain(db.keys()).copied().collect::<BTreeSet<DomainId>>() {
        if da.get(&d) == db.get(&d) {
            continue;
        }
        let domain = |t: &dyn Tree| match t.node(&TreePath::Domain(d)) {
            Some(Node::Domain { objects, physics, .. }) => Some((objects, physics)),
            _ => None,
        };
        let (a, b) = (domain(mine), domain(theirs));
        if a.map(|x| x.1) != b.map(|x| x.1) {
            out.insert(LeafKey::Physics(d));
        }
        if a.map(|x| x.0) != b.map(|x| x.0) {
            let start = TreePath::Objects { domain: d, prefix: Default::default() };
            let by_cell = |t: &dyn Tree| matches!(t.node(&start), Some(Node::Placed { .. }));
            if by_cell(mine) && by_cell(theirs) {
                out.extend(pe_seams::placed::differing(mine, theirs, d));
            } else {
                objects_differing(mine, theirs, d, pe_seams::Nibbles::default(), &mut out);
            }
        }
    }
    Some(out.into_iter().collect())
}

/// [`differing_trees`]' descent below `prefix` of domain `d`'s objects tries: where both sides have an inner node of
/// one prefix, only the children whose hashes differ; elsewhere (a leaf, an empty subtree, or path compression that
/// differs) every leaf under the prefix on each side, compared by id and leaf hash.
fn objects_differing(
    mine: &dyn Tree,
    theirs: &dyn Tree,
    d: DomainId,
    prefix: pe_seams::Nibbles,
    out: &mut BTreeSet<pe_seams::LeafKey>,
) {
    use pe_seams::{Node, TreePath};
    let path = TreePath::Objects { domain: d, prefix: prefix.clone() };
    match (mine.node(&path), theirs.node(&path)) {
        (Some(Node::Inner { prefix: pa, children: ca }), Some(Node::Inner { prefix: pb, children: cb }))
            if pa == pb =>
        {
            let (ca, cb): (BTreeMap<u8, Hash>, BTreeMap<u8, Hash>) =
                (ca.into_iter().collect(), cb.into_iter().collect());
            for n in ca.keys().chain(cb.keys()).copied().collect::<BTreeSet<u8>>() {
                if ca.get(&n) != cb.get(&n)
                    && let Some(p) = pa.child(n)
                {
                    objects_differing(mine, theirs, d, p, out);
                }
            }
        }
        _ => {
            let (a, b) = (leaves_under(mine, d, prefix.clone()), leaves_under(theirs, d, prefix));
            for id in a.keys().chain(b.keys()) {
                if a.get(id) != b.get(id) {
                    out.insert(pe_seams::LeafKey::Object(*id));
                }
            }
        }
    }
}

/// Every object leaf under `prefix` of domain `d`'s objects trie, by id, with its leaf hash.
fn leaves_under(t: &dyn Tree, d: DomainId, prefix: pe_seams::Nibbles) -> BTreeMap<ObjectId, Hash> {
    use pe_seams::{Node, TreePath};
    let mut out = BTreeMap::new();
    let mut stack = vec![prefix];
    while let Some(p) = stack.pop() {
        match t.node(&TreePath::Objects { domain: d, prefix: p }) {
            Some(Node::Inner { prefix, children }) => {
                stack.extend(children.iter().filter_map(|(n, _)| prefix.child(*n)))
            }
            Some(Node::Leaf { id, object_hash }) => {
                out.insert(id, object_hash);
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod differing_trees_tests {
    use super::*;
    use pe_world::components::RigidBody;

    /// (The bundle-only diff) The tree compare names exactly the leaves two states differ in: nothing for the same
    /// state; one ball whose body changed (not the physics, nor its neighbours); and an object only one side has.
    #[test]
    fn the_tree_compare_names_exactly_the_leaves_that_differ() {
        for by_cell in [false, true] {
            differ_in_what_changed(by_cell);
        }
    }

    fn differ_in_what_changed(by_cell: bool) {
        let d = DomainId(0);
        let mut base = pe_world::preset::ball_pit_with(5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, 8);
        base.go_by_cell(by_cell);
        // What a guest makes is counted in a leaf of its own.
        let maker = MemberKey([7; 32]);
        base.set_member(maker, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        let of = if by_cell { pe_seams::LeafKey::Placed } else { pe_seams::LeafKey::Object };
        let leaves = |a: &pe_world::World, b: &pe_world::World| differing_trees(&a.tree(d), &b.tree(d)).expect("read");
        assert_eq!(leaves(&base, &base.clone()), Vec::new(), "a state against itself");
        let (ball, body) = (base.store().iter::<RigidBody>().last()).map(|(id, b)| (id, *b)).expect("a ball's body");
        let mut moved = base.clone();
        moved.insert(ball, RigidBody { linear_damping: body.linear_damping + 0.5, ..body }).expect("the body changes");
        assert_eq!(leaves(&base, &moved), vec![of(ball)], "the changed ball alone");
        assert_eq!(leaves(&moved, &base), vec![of(ball)], "either way round");
        let mut gone = base.clone();
        gone.insert(ball, pe_sim::Transform::local([9_000.0, 0.0, 0.0])).expect("it goes far away");
        assert_eq!(leaves(&base, &gone), vec![of(ball)], "in another cell, and named once");
        let extra = ObjectId::from_u128(0xd1ff);
        let mut more = base.clone();
        more.create(extra, None, maker, pe_seams::Version { entry: pe_seams::EntryRef(Hash::ZERO), op: 0 })
            .expect("an object");
        assert_eq!(leaves(&base, &more), vec![of(extra)], "the object one side has");
    }
}

#[cfg(test)]
mod piece5_tests {
    use super::*;

    fn key(set: bool, stale: Option<Frame>) -> Key<()> {
        let mut physics = PhysicsWorld::new(pe_physics::PhysicsConfig::default()).expect("a world");
        let (image, _) = physics.save_keyframe(None, GROUPED_MIN_RESTING).expect("a keyframe");
        Key { world: (), vector: Vector::default(), image: Arc::new(image), stale, set }
    }

    /// M2: a key with stale rows, or a preview's, is never a rewind point, in range or from the dropped tail.
    #[test]
    fn a_rewind_point_is_a_cut_state_with_its_rows() {
        assert!(key(false, None).handed());
        assert!(!key(true, None).handed(), "a preview's key");
        assert!(!key(false, Some(Frame(8))).handed(), "a key whose rows lag");
    }

    /// L1: a restore that leaves a joined body out of the reach (here one with no body: the seeds skip it) is refused.
    #[test]
    fn a_rewind_must_reach_every_joined_body() {
        let (a, b, ghost) = (ObjectId::from_u128(1), ObjectId::from_u128(2), ObjectId::from_u128(3));
        let join: BTreeSet<ObjectId> = [b].into();
        assert_eq!(reached_with(&join, vec![a, b]), Ok([a, b].into()));
        let join: BTreeSet<ObjectId> = [b, ghost].into();
        assert_eq!(reached_with(&join, vec![a, b]), Err("join_unreached"));
    }
}

#[cfg(test)]
mod catchup_tests {
    use super::*;

    /// Feed `catchup_sample` a copy at `speed` times real time (per mille) from a gap of `gap` frames, one advance per
    /// live frame for `frames` frames; true if it ever reads a stall.
    fn stalls(gap: u64, speed: u64, frames: u64) -> bool {
        let mut samples = VecDeque::new();
        let mut copy = 0;
        (1..=frames).any(|p| {
            let present = Frame(gap + p);
            copy = p * speed / 1000;
            catchup_sample(&mut samples, present, present.0 - copy, 15) == Some(true)
        })
    }

    /// @fable-reviewer's fix to 3.3's trigger: a healthy copy with a long gap (120 s at 2.3x) gains 1.3 frames a frame,
    /// far over a quarter, and is no stall, though its gap shrinks under a fifth in 5 s. A copy at 1.2x or 1.0x is one.
    #[test]
    fn a_stall_is_an_absolute_speed_not_the_gap_s_share() {
        assert!(!stalls(7_200, 2_300, 600));
        assert!(!stalls(7_200, 5_500, 600));
        assert!(!stalls(600, 1_300, 600));
        assert!(stalls(7_200, 1_200, 600));
        assert!(stalls(600, 1_000, 600));
        // Within the swap window a parked copy waits for a grid frame: no stall.
        assert!(!stalls(10, 1_000, 600));
    }

    /// @engine-architect's L1: the reading follows the copy. A copy at 1x for 6 s reads a stall; once it runs at 3x for
    /// 5 s the reading clears, while the gap is still long.
    #[test]
    fn a_stall_reading_clears_once_the_copy_speeds_up() {
        let mut samples = VecDeque::new();
        let (mut copy, mut last) = (0, None);
        for p in 1..=660u64 {
            copy += if p <= 360 { 1 } else { 3 };
            let present = Frame(7_200 + p);
            if let Some(stalled) = catchup_sample(&mut samples, present, present.0 - copy, 15) {
                last = Some(stalled);
            }
            if p == 360 {
                assert_eq!(last, Some(true), "stalled at 1x");
            }
        }
        assert_eq!(last, Some(false), "cleared at 3x");
    }
}

#[cfg(test)]
mod f6e_tests {
    use super::*;
    use crate::mock::{MockClock, MockOp, MockWorld, encode};
    use crate::world::BodyKind;
    use pe_seams::Class;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use std::cell::Cell;

    #[derive(Default)]
    struct Source {
        entries: BTreeMap<Frame, Vec<SignedEntry>>,
        horizon: Option<Frame>,
        changed: Option<Frame>,
        /// Below this, its entries are on disk only (`entries_spilled`), as pe-agree's past `keep_s`.
        kept: Frame,
        /// A frame whose entries are gone, not even on disk (a hole in what the source keeps).
        hole: Option<Frame>,
        /// Below this its log on disk was let go of, and how often a frame there was asked for.
        log: Frame,
        misses: Cell<u64>,
        /// The frames at which somebody was let in.
        let_in: Vec<Frame>,
        /// What it was last told is still read: the tail, and a frame below it.
        told: (Option<Frame>, Option<Frame>),
    }

    impl EntrySource for Source {
        fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
            (frame >= self.kept && Some(frame) != self.hole)
                .then(|| self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
        }
        fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
            if frame < self.log {
                self.misses.set(self.misses.get() + 1);
                return None;
            }
            (frame < self.kept && Some(frame) != self.hole)
                .then(|| self.entries.get(&frame).cloned().unwrap_or_default())
        }
        fn keep_from(&mut self, tail: Frame) {
            self.told.0 = Some(tail);
        }
        fn rerun_reads_from(&mut self, from: Option<Frame>) {
            self.told.1 = from;
        }
        fn kept_from(&self) -> Frame {
            self.kept
        }
        fn take_changed_from(&mut self) -> Option<Frame> {
            self.changed.take()
        }
        fn horizon_for_joiner(&self, let_in: Frame) -> Option<Frame> {
            self.horizon.filter(|_| self.let_in.contains(&let_in))
        }
        fn horizon(&self) -> Option<Frame> {
            self.horizon
        }
    }

    fn replica() -> ReplicaImpl<MockWorld> {
        let rate = SimRate::DEFAULT;
        let mut config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock::new(rate)));
        config.cut_every = 8;
        config.on_loop_cap = u64::MAX;
        ReplicaImpl::new(MockWorld::new(DomainId(0), rate), config).expect("a replica")
    }

    /// A ball spawned every 4 frames from frame 2, so the set below each kept state differs from the one below it.
    fn source() -> Source {
        let keys = TestKeys::new(7, 1);
        let mut a = EntryBuilder::new(&keys, 0);
        let mut s = Source { horizon: Some(Frame(40)), ..Source::default() };
        for (n, f) in (2..48u64).step_by(4).enumerate() {
            let ball = MockOp::Spawn {
                id: ObjectId::from_u128(10 + n as u128),
                kind: BodyKind::Dynamic,
                shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
                pos: [n as f64, 2.0, 0.0],
            };
            s.entries.entry(Frame(f)).or_default().push(a.next(Class::Edit, Frame(f), Bytes::from(encode(&[ball]))));
        }
        s
    }

    /// M2 F6 E step 4c (@engine-architect's condition): `fork_at_agreed` checks the settled state's vector against the
    /// source's set at its frame. With the newest kept state's vector damaged, the fork starts from the next older
    /// kept state and steps to the roots of a fork from the undamaged one; `agreed_state`, which has no source, still
    /// names the damaged one. Red: unchecked, the fork starts at the damaged state.
    #[test]
    fn a_fork_skips_a_kept_state_whose_vector_is_not_the_set_s() {
        let mut s = source();
        let mut live = replica();
        live.advance(Frame(48), &mut s);
        let mut good = live.fork_at_agreed(live.config.clone(), &s).expect("a fork");
        let c = good.frame();
        assert!(c > Frame(8) && c <= Frame(40), "the settled state at or below h: {c:?}");
        assert_eq!(live.agreed_state().map(|a| a.0), Some(c));
        // Looked for without the older ones, it is the same one, also where two are kept at one frame.
        let (one, all) = (live.settled_key().expect("a state"), live.settled_keys());
        assert!(one.0 == all[0].0 && std::ptr::eq(one.1, all[0].1));
        // Damage the vector of every kept state at `c` (the ring's, a derived state's, the first state's).
        if let Some(key) = live.ring.get_mut(c) {
            key.vector = Vector::default();
        }
        if let Some(key) = live.derived.get_mut(&c) {
            key.vector = Vector::default();
        }
        if let Some((_, key)) = live.first.as_mut().filter(|(f, _)| *f == c) {
            key.vector = Vector::default();
        }
        assert_eq!(live.agreed_state().map(|a| a.0), Some(c), "the unchecked read names it still");
        let mut fork = live.fork_at_agreed(live.config.clone(), &s).expect("a fork from an older state");
        assert!(fork.frame() < c, "skipped {c:?} for {:?}", fork.frame());
        fork.advance(Frame(48), &mut s);
        good.advance(Frame(48), &mut s);
        for f in (c.0.div_ceil(8) * 8..=48).step_by(8).map(Frame) {
            assert_eq!(fork.grid_root(f), good.grid_root(f), "the root at {f:?}");
        }
        assert_eq!(fork.faults(), 0);
    }

    /// M2 F6 E (@api-eng's NotHeld, @engine-architect's rows): a donor serves a state 10 s behind its present, far
    /// below its time floor (W = 1 s), where every signed frame is, and near the ask: the newest grid frame at or below
    /// it (96), re-stepped with the source's set there from the newest kept state below it, never a kept state far
    /// below the ask (the ring keeps one per 32 frames at that age and the derived states one per slot). Its root is
    /// the root of that set that a replica keeping every frame computes. With the kept state it re-steps from damaged
    /// (a vector naming no entry), that base is passed over for an older one, and the same state is served. Red before:
    /// frame 4, the newest kept state at or below 96 (row 5's join got such an image).
    #[test]
    fn a_donor_serves_a_state_far_below_its_time_floor_and_passes_over_a_wrong_set() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let donor = |s: &mut Source| {
            let mut live = replica();
            live.config.on_loop_cap = 60;
            live.advance(Frame(700), s);
            live
        };
        let mut live = donor(&mut s);
        assert_eq!(live.floor_frame(), Frame(640));
        let mut plain = replica();
        plain.advance(Frame(700), &mut s);
        let (f, root, heads) = live.hold_at(Frame(96), &s).expect("a state 10 s back");
        assert_eq!(f, Frame(96), "at the ask, not a kept state below it");
        assert_eq!(plain.root_of_set(f, &heads, &s), Ok(root), "the root of the set at {f:?}");
        assert!(live.tree(&root).is_some() && live.physics_image(&root).is_some(), "held, to serve");
        // Another donor, the newest kept state at or below 96 damaged: the re-step passes it over for an older base.
        let mut damaged = donor(&mut s);
        let k1 = damaged.kept_keys(Frame(96)).first().map(|(k, _)| *k).expect("a kept state");
        assert!(k1 < Frame(96), "the kept states are sparse at that age: {k1:?}");
        if let Some(key) = damaged.ring.get_mut(k1) {
            key.vector = Vector::default();
        }
        if let Some(key) = damaged.derived.get_mut(&k1) {
            key.vector = Vector::default();
        }
        let (g, droot, _) = damaged.hold_at(Frame(96), &s).expect("the same state");
        assert_eq!((g, droot), (f, root), "re-stepped from an older base");
    }

    /// A donor offers no state whose following entries may be gone. Its first state stays for its own last resort, though the tail has risen far above it; and its log on disk can start above the tail. An ask at or below
    /// either gets none, and one with room above gets a newer state. Red before: the ask got frame 0, and whoever took
    /// it asked everyone for the entries from there, which nobody had.
    #[test]
    fn a_donor_offers_no_state_whose_following_entries_are_gone() {
        for threaded in [false, true] {
            let mut s = long_source(5_000);
            let mut live = if threaded { threaded_donor_of(Duration::MAX) } else { replica() };
            live.config.on_loop_cap = 60;
            live.config.kept.window = 1_500;
            for p in (10..=5_000).step_by(10) {
                s.horizon = Some(Frame(u64::saturating_sub(p, 1_000)));
                live.advance(Frame(p), &mut s);
            }
            let ask =
                |live: &mut ReplicaImpl<MockWorld>, s: &Source, at: u64| match live.hold_at_async(Frame(at), None, s) {
                    HoldAt::Pending => wait_hold(live, s).map(|(f, ..)| f),
                    HoldAt::Held(f, ..) => Some(f),
                    other => {
                        assert_eq!(other, HoldAt::Nothing);
                        None
                    }
                };
            let tail = live.tail();
            assert!(tail > Frame(3_500), "the tail rose with the horizon: {tail:?}");
            assert_eq!(live.first.as_ref().map(|(f, _)| *f), Some(Frame(0)), "the first state is still kept");
            // Below the kept window, though the log still has everything: the source may let it go at any time.
            assert_eq!(ask(&mut live, &s, 1_250), None, "a state below the kept window");
            // The first cut from the tail on.
            let first = tail.0.next_multiple_of(8);
            assert_eq!(ask(&mut live, &s, first), Some(Frame(first)));
            // The log on disk starts above the tail.
            (s.kept, s.log) = (Frame(4_750), Frame(4_250));
            live.held.clear();
            assert_eq!(ask(&mut live, &s, 4_100), None, "a state below where the log starts");
            assert_eq!(ask(&mut live, &s, 4_875), Some(Frame(4_872)), "a newer state is offered");
        }
    }

    /// A replica with its hold thread, whose set cursor has `budget` an advance.
    fn threaded_donor_of(budget: Duration) -> ReplicaImpl<MockWorld> {
        let mut live = replica().with_hold_thread(None);
        live.set_cursor_fold_budget(budget);
        live
    }

    /// The donor of the far-below-floor row, its near-ask re-steps on a thread of their own. Its set cursor has no time
    /// budget: on a loaded machine the default 2 ms an advance can leave the cursor behind the live frame, and an ask
    /// there then answers `Pending` until a later advance, where these rows want the answer at once.
    fn threaded_donor(s: &mut Source) -> ReplicaImpl<MockWorld> {
        let mut live = replica().with_hold_thread(None);
        live.set_cursor_fold_budget(Duration::MAX);
        live.config.on_loop_cap = 60;
        // A few frames an advance, as a driver's ticks: the set cursor (150 frames an advance) keeps up.
        for p in (10..=700).step_by(10) {
            live.advance(Frame(p), s);
        }
        live
    }

    /// Polls [`ReplicaImpl::hold_done`] until the job answers (at most 60 s), with [`ReplicaImpl::poll_hold`] (which
    /// advance runs) before each.
    fn wait_hold(live: &mut ReplicaImpl<MockWorld>, s: &Source) -> Option<(Frame, Hash, Vec<ChainHead>)> {
        for _ in 0..6000 {
            live.poll_hold(s);
            match live.hold_done() {
                Some(HoldAt::Held(f, root, heads)) => return Some((f, root, heads)),
                Some(other) => {
                    assert_eq!(other, HoldAt::Nothing, "no NotYet in these rows");
                    return None;
                }
                None => {}
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the hold job never answered");
    }

    /// M2 F6 E (@engine-architect's ruling on the donor's hitch, his and @api-eng's rows): with the hold thread on, an
    /// ask whose state needs a re-step below the time floor (96, from a kept state about 32 frames below) answers
    /// `Pending`, and `hold_done` then gives the state the inline path holds: the same frame, root and heads, held to
    /// serve. The live line advances 60 frames (its floor moves, and the ring thins below it) while the job runs: the
    /// job steps copies made when it started, so the answer is unchanged. An ask above the floor, whose state is kept at
    /// its own frame, runs there too: its root, transfer and tree go over the whole world. Red for that with it held
    /// here at once, as before. The driver's part and the inline path are timed (eprintln; debug build).
    #[test]
    fn a_far_re_step_runs_off_thread_and_holds_what_the_inline_path_holds() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut inline = replica();
        inline.config.on_loop_cap = 60;
        inline.advance(Frame(700), &mut s);
        let started = std::time::Instant::now();
        let want = inline.hold_at(Frame(96), &s).expect("the inline state");
        let inline_ns = started.elapsed().as_nanos();
        assert_eq!(want.0, Frame(96));
        let mut live = threaded_donor(&mut s);
        let started = std::time::Instant::now();
        let asked = live.hold_at_async(Frame(96), None, &s);
        let driver_ns = started.elapsed().as_nanos();
        assert_eq!(asked, HoldAt::Pending, "a re-step below the floor runs off the simulation thread");
        let base = live.hold_job.as_ref().map(|j| j.target);
        assert_eq!(base, Some(Frame(96)));
        let floor = live.floor_frame();
        live.advance(Frame(760), &mut s);
        assert!(live.floor_frame() > floor, "the live line moved while the job ran");
        let got = wait_hold(&mut live, &s).expect("the job's state");
        assert_eq!(got, want, "the inline path's frame, root and heads");
        assert!(live.tree(&got.1).is_some() && live.physics_image(&got.1).is_some(), "held, to serve");
        assert_eq!(live.hold_done(), None, "answered once");
        eprintln!("hold timing: inline {inline_ns} ns, driver's part {driver_ns} ns");
        // An ask above the floor, where the young ring is dense: from the state kept at its own frame.
        assert_eq!(live.hold_at_async(Frame(750), None, &s), HoldAt::Pending);
        let job = live.hold_job.as_ref().map(|j| j.target).expect("a job");
        assert!(job > live.floor_frame() && live.ring.get(job).is_some(), "{job:?}");
        let above = wait_hold(&mut live, &s).expect("the job's state");
        inline.advance(Frame(760), &mut s);
        assert_eq!(Some(above), inline.hold_at(Frame(750), &s), "the inline path's");
    }

    /// A held state's tree is built once, however often parts of it are asked for: a joining player asks for the world a
    /// few objects at a time, and building it goes over all of them. The hold job builds it on its thread; a state held on
    /// this one builds it at the first request. Red with a tree for each request: two requests see two.
    #[test]
    fn a_held_state_s_tree_is_built_once() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut inline = replica();
        inline.config.on_loop_cap = 60;
        inline.advance(Frame(700), &mut s);
        let (_, root, _) = inline.hold_at(Frame(96), &s).expect("the inline state");
        let mut live = threaded_donor(&mut s);
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        assert_eq!(wait_hold(&mut live, &s).map(|h| h.1), Some(root));
        let kept = |r: &ReplicaImpl<MockWorld>| r.held[&root].tree.get().cloned();
        assert!(kept(&inline).is_none(), "nothing asked for it yet");
        for (name, r) in [("inline", &inline), ("the job's", &live)] {
            let before = kept(r);
            assert_eq!(before.is_some(), name == "the job's", "{name}: built on the job's thread");
            assert_eq!(r.tree(&root).expect("held").root(), root, "{name}");
            let first = kept(r).expect("kept");
            assert!(before.is_none_or(|b| Arc::ptr_eq(&b, &first)), "{name}: the job's own");
            let keys = [pe_seams::LeafKey::Config, pe_seams::LeafKey::Physics(r.domain)];
            let whole = r.world.tree(&r.held[&root].world).export(&keys);
            assert_eq!(r.tree(&root).expect("held").export(&keys), whole, "{name}: the state's records");
            assert!(kept(r).is_some_and(|t| Arc::ptr_eq(&t, &first)), "{name}: one tree for both requests");
        }
    }

    /// M2 F6 E (@api-eng's seam): a pending hold cancelled before it answers gives no answer and holds nothing; a new
    /// ask cancels the pending one likewise, and only the new one answers.
    #[test]
    fn a_cancelled_hold_answers_nothing_and_holds_nothing() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = threaded_donor(&mut s);
        let held = live.held.len();
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        let stop = live.hold_job.as_ref().map(|j| j.stop.clone()).expect("a job");
        live.cancel_hold();
        assert!(stop.load(Ordering::Acquire), "its thread is told to stop");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(live.hold_done(), None);
        assert!(live.held.values().all(|h| h.frame != Frame(96)), "nothing held at the ask");
        assert!(live.held.len() <= held + 1, "at most the fallback");
        // Asked at 96, then at 88 before the first answers: only 88's answer comes.
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        assert_eq!(live.hold_at_async(Frame(88), None, &s), HoldAt::Pending);
        let got = wait_hold(&mut live, &s).expect("88's state");
        assert_eq!(got.0, Frame(88));
        assert!(live.held.values().all(|h| h.frame != Frame(96)));
    }

    /// A spawner whose re-step has no base (so every base fails): the fallback paths of `hold_done`. A state kept at the
    /// frame itself, as a fallback's is, takes no step and is put together as always.
    fn spawn_no_base(
        r: &ReplicaImpl<MockWorld>,
        g: Frame,
        _: &[ChainHead],
        set: Vector,
        _: &dyn EntrySource,
        on_start: Option<fn()>,
    ) -> Option<std::io::Result<HoldParts<<MockWorld as WorldModel>::Saved>>> {
        let kept = r.kept_seed(g, &set);
        let seed = kept.unwrap_or_else(|| HoldSeed::<MockWorld> {
            bases: vec![],
            entries: BTreeMap::new(),
            target: g,
            set,
            expect: None,
            checks: None,
        });
        Some(HoldJob::spawn(seed, on_start, None))
    }

    /// M2 F6 E (@engine-architect's precision 1): when every base of the job fails, `hold_done` answers the first
    /// cheaper candidate that passed, held when the job started (the newest kept state below the ask); with none,
    /// `Some(None)`, and the donor refuses `NotHeld` with no fresh ask. A job that started before an import answers
    /// `Stale` (F5 piece 4), and holds nothing.
    #[test]
    fn when_every_base_fails_the_fallback_answers_else_some_none() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = threaded_donor(&mut s);
        live.hold_thread = Some((None, spawn_no_base));
        let kept = live.kept_keys(Frame(95)).into_iter().map(|(k, _)| k);
        let k1 = kept.filter(|k| live.is_cut_frame(*k)).max().expect("a kept state");
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        let got = wait_hold(&mut live, &s).expect("the fallback");
        assert_eq!(got.0, k1, "the newest kept state of a cut below the ask");
        assert!(live.tree(&got.1).is_some(), "held, to serve");
        // With no cheaper candidate passing, `Some(None)`. In this world the first state always passes (its empty set
        // is its own by construction), so the job's fallback is cleared to stand for none.
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        if let Some(job) = live.hold_job.as_mut() {
            job.fallback.clear();
        }
        assert_eq!(wait_hold(&mut live, &s), None, "every candidate failed");
        assert_eq!(live.hold_done(), None, "answered once");
        // A job's answer from before an import (another physics epoch) is discarded: `Stale`.
        live.hold_thread = Some((None, spawn_hold::<MockWorld>));
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        live.epoch += 1;
        assert_eq!(live.hold_done(), Some(HoldAt::Stale), "discarded");
        assert!(live.held.values().all(|h| h.frame != Frame(96)));
    }

    /// (@harness-eng's region cases) Whoever joins gets no state that an action still on its way here could belong in: the newest
    /// one below the horizon; none yet while all from their `Admit` on is above it; and after two seconds, with somebody silent, the
    /// newest there is, as always for an ask without a lower bound. Red before: the newest there is, right away.
    #[test]
    fn whoever_joins_gets_no_state_that_an_action_may_still_come_for() {
        let mut s = source();
        s.horizon = Some(Frame(690));
        s.let_in = vec![Frame(640), Frame(576)];
        let mut live = replica();
        live.config.on_loop_cap = 60;
        live.advance(Frame(700), &mut s);
        let mut held = |live: &mut ReplicaImpl<MockWorld>, h: u64, least: Option<u64>| {
            s.horizon = Some(Frame(h));
            match live.hold_within(Frame(700), least.map(Frame), &s) {
                HoldAt::Held(f, ..) => Ok(f.0),
                HoldAt::NotYet { retry_after_frames } => Err(retry_after_frames),
                other => panic!("{other:?}"),
            }
        };
        let newest = held(&mut live, 690, None).expect("a state");
        assert!(newest > 690, "{newest}");
        let whole = held(&mut live, 690, Some(640)).expect("a state");
        assert!((688..=690).contains(&whole), "the newest one below the horizon: {whole}");
        assert_eq!(held(&mut live, 702, Some(640)), Ok(newest), "nothing more can come");
        assert_eq!(held(&mut live, 630, Some(640)), Err(10));
        assert_eq!(held(&mut live, 400, Some(640)), Err(60), "two seconds from its first frame, 640, at most");
        assert_eq!(held(&mut live, 400, Some(576)), Ok(newest), "those are over");
        // A member who takes another world for its own names a frame too, at which nobody was let in.
        assert_eq!(held(&mut live, 400, Some(632)), Ok(newest), "no joiner's ask");
    }

    /// (@neon-reviewer's High 1 on m2/f5-hold) `at_least` comes from a peer's message: one with no grid frame at or
    /// above it below `u64::MAX` answers `Nothing` (the donor's `NotHeld`), sync and with the hold thread alike, and
    /// never panics; the last grid frame that fits answers `NotYet` as any. Red before: "attempt to multiply with
    /// overflow" (debug).
    #[test]
    fn a_hold_with_an_at_least_near_u64_max_answers_nothing_and_never_panics() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = replica();
        live.config.on_loop_cap = 60;
        live.advance(Frame(700), &mut s);
        let every = live.config.cut_every.max(1);
        let fits = u64::MAX / every * every;
        for least in [u64::MAX, fits + 1] {
            assert_eq!(live.hold_within(Frame(96), Some(Frame(least)), &s), HoldAt::Nothing, "at_least {least}");
        }
        assert_eq!(
            live.hold_within(Frame(96), Some(Frame(fits)), &s),
            HoldAt::NotYet { retry_after_frames: fits - 96 },
            "the last grid frame below u64::MAX still fits"
        );
        live.hold_thread = Some((None, spawn_hold::<MockWorld>));
        assert_eq!(live.hold_at_async(Frame(96), Some(Frame(u64::MAX)), &s), HoldAt::Nothing, "with the hold thread");
    }

    /// Fix (a) (@engine-architect's rulings on a joiner's image below its `Admit`): with `at_least`, a donor serves no
    /// state below it. While the newest grid frame at or below its bound is under it, `NotYet`, with the frames until
    /// its bound reaches the first grid frame at or above it; at the bound, `Held` there; with only a fallback below it
    /// (every base of the near-ask job failed), nothing, never the fallback. Red before: `hold_at` took no lower bound.
    #[test]
    fn a_hold_with_at_least_serves_nothing_below_it_and_answers_not_yet_until_its_bound_passes() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = replica();
        live.config.on_loop_cap = 60;
        live.advance(Frame(700), &mut s);
        assert_eq!(live.hold_within(Frame(96), Some(Frame(97)), &s), HoldAt::NotYet { retry_after_frames: 8 });
        assert_eq!(
            live.hold_within(Frame(10_000), Some(Frame(750)), &s),
            HoldAt::NotYet { retry_after_frames: 52 },
            "the present bounds it: 700, and the first grid frame at or above 750 is 752"
        );
        let HoldAt::Held(f, root, _) = live.hold_within(Frame(104), Some(Frame(97)), &s) else { panic!("held") };
        assert_eq!(f, Frame(104), "the newest grid frame in the range");
        assert!(live.tree(&root).is_some());
        let HoldAt::Held(f, ..) = live.hold_within(Frame(96), Some(Frame(96)), &s) else { panic!("held") };
        assert_eq!(f, Frame(96), "at the bound itself");
        let (want, ..) = live.hold_at(Frame(96), &s).expect("no lower bound");
        assert_eq!(want, Frame(96));
        // A fallback below `at_least` is no answer: with every base of the near-ask job failing, nothing.
        let mut threaded = threaded_donor(&mut s);
        threaded.hold_thread = Some((None, spawn_no_base));
        assert_eq!(threaded.hold_at_async(Frame(96), Some(Frame(90)), &s), HoldAt::Pending);
        assert!(threaded.hold_job.as_ref().is_some_and(|j| j.fallback.is_empty()), "no fallback at or above 90");
        assert_eq!(wait_hold(&mut threaded, &s), None, "nothing below at_least");
        assert_eq!(threaded.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        assert!(wait_hold(&mut threaded, &s).is_some_and(|(f, ..)| f < Frame(90)), "without it, the fallback below 90");
    }

    /// Every signature the two replicas make below `low`, oldest first.
    fn signed_below(r: &mut ReplicaImpl<MockWorld>, low: Frame, s: &Source) -> Vec<pe_seams::SigPoint> {
        let mut points = Vec::new();
        loop {
            let p = r.sig_points(low, None, 10, s);
            if p.is_empty() {
                break points;
            }
            points.extend(p);
        }
    }

    /// (Full review core 3) A physics read that fails under a cut root takes no root: none is kept, signed or served
    /// there, the fault is counted with its frame, and the frame's rows stay owed. The read alone failed, so the next
    /// cut's root is a twin's, and the signature at the frame is the twin's: its root retaken from the keyframe, never
    /// one over the rows the cut before wrote. Red with the old root over those rows.
    #[test]
    fn a_failed_physics_read_takes_no_root_and_its_signature_is_retaken() {
        let mut s = source();
        let (mut r, mut twin) = (replica(), replica());
        let n = r.sig_interval();
        let f = Frame(n);
        r.fail_root_read(f);
        r.advance(f, &mut s);
        twin.advance(f, &mut s);
        assert_eq!((r.frame, twin.frame), (f, f));
        assert!(twin.live_root(f).is_some(), "the twin roots f");
        assert_eq!(r.live_root(f), None, "no root from the failed read");
        assert_eq!(r.sig_heads.get(&f).map(|st| st.root), Some(None), "f's record waits for a root");
        assert_eq!(r.unreadable_roots(), UnreadableRoots { count: 1, first: Some(f), last: Some(f) });
        assert_eq!(r.faults(), twin.faults() + 1, "a fault");
        assert_eq!(r.stale_rows, Some(f), "f's rows stay owed");
        let next = Frame(n + r.config.cut_every);
        r.advance(next, &mut s);
        twin.advance(next, &mut s);
        assert!(twin.live_root(next).is_some());
        assert_eq!(r.live_root(next), twin.live_root(next), "the next cut's root is the twin's");
        assert_eq!(r.stale_rows, None, "the next root wrote the rows");
        let low = Frame(next.0 + 1);
        let (mine, theirs) = (signed_below(&mut r, low, &s), signed_below(&mut twin, low, &s));
        let at = |ps: &[pe_seams::SigPoint]| ps.iter().find(|p| p.frame == f).copied();
        assert!(at(&theirs).is_some(), "the twin signs f");
        assert_eq!(at(&mine), at(&theirs), "f is signed with the twin's root");
    }

    /// (Full review core 3, @neon-reviewer's Medium) As a session runs it: the floor follows the present, and a signature
    /// frame comes due only once the floor has passed it, when neither its state nor its set can be had any more. The
    /// floor retakes the failed frame's root from its keyframe, kept for that, before passing it, so the frame is
    /// signed with the twin's root and no record is dropped. Red without the kept keyframe: the frame is never signed.
    #[test]
    fn a_signature_whose_physics_read_failed_is_still_signed_once_the_floor_passes_it() {
        let mut s = source();
        let (mut r, mut twin) = (replica(), replica());
        let f = Frame(r.sig_interval());
        r.fail_root_read(f);
        let mut signed = [Vec::new(), Vec::new()];
        for x in [&mut r, &mut twin] {
            x.config.on_loop_cap = 40;
        }
        for p in 1..=f.0 + 120 {
            for (x, signed) in [&mut r, &mut twin].into_iter().zip(&mut signed) {
                x.advance(Frame(p), &mut s);
                signed.extend(Replica::sig_points_due(x, None, 10, &s));
            }
        }
        assert_eq!(r.unreadable_roots(), UnreadableRoots { count: 1, first: Some(f), last: Some(f) });
        assert!(r.floor_frame() > f, "the floor passed it");
        assert!(signed[1].iter().any(|p| p.frame == f), "the twin signs f");
        assert_eq!(signed[0], signed[1], "every signature is the twin's");
        assert_eq!(r.sig_counts().dropped, 0, "no record dropped");
    }

    /// (Full review core 3, @engine-architect's Medium) A re-run's copy whose physics read fails at a cut below T ends
    /// there and makes no swap: nothing off the live line can catch that cut's rows up, so a script would read an older
    /// cut's and T's root would name a state no in-order history has. Without the fault the same job swaps in the live
    /// line's root. Red without the check: the job steps on to T and swaps. A base stale at its own frame whose rows
    /// can't be read gives no copy; red before: it was stepped with the mark standing.
    #[test]
    fn a_re_run_copy_whose_physics_read_fails_makes_no_swap() {
        let mut s = source();
        let mut live = replica();
        live.advance(Frame(48), &mut s);
        let k = live.kept_keys(Frame(16)).first().map(|(k, _)| *k).expect("a kept state");
        let cut = Frame((k.0 / 8 + 1) * 8);
        assert!(cut < Frame(48), "a cut between the base and T: {k:?}");
        let run = |fault: Option<Frame>| {
            let mut seed = live.rerun_seed(k).expect("a base");
            seed.fault = fault;
            let copy = crate::offloop::OffLoop::of_replica(seed.build(None).expect("a copy"));
            let mut job = crate::rerun::RerunJob::new(copy, 4, 64);
            job.set_swap_within(Some(0));
            for f in (k.0..48).map(Frame) {
                job.feed(f, s.entries.get(&f).cloned().unwrap_or_default(), Frame(48)).expect("fed");
            }
            let stepped = job.step(u64::MAX);
            (stepped.map(|r| r.frame), job.kept_states(), job.take_swap().map(|s| (s.frame, s.root)))
        };
        let (stepped, _, swap) = run(None);
        assert_eq!(stepped.ok(), Some(Frame(48)));
        assert_eq!(swap, live.live_root(Frame(48)).map(|root| (Frame(48), root)), "the control swaps");
        let (stepped, kept, swap) = run(Some(cut));
        assert!(matches!(stepped, Err(crate::offloop::OffLoopError::Unreadable(f)) if f == cut), "{stepped:?}");
        assert_eq!(swap, None, "no swap");
        assert!(kept.iter().all(|f| *f < cut), "no state kept from the cut on: {kept:?}");
        // The base's own rows.
        let base = |fault: Option<Frame>| {
            let mut seed = live.rerun_seed(k).expect("a base");
            (seed.stale, seed.fault) = (Some(k), fault);
            seed.build(None).map(|r| r.stale_rows)
        };
        assert_eq!(base(None), Some(None), "a base stale at its own frame writes its rows");
        assert_eq!(base(Some(k)), None, "or is no base");
    }

    /// (Full review core 3, @engine-architect's Medium) A hold job whose copy fails a physics read below the ask passes
    /// that base over: it answers the same root from the next older base, and nothing when every base fails. Red without
    /// the check: it answers from the base whose read failed.
    #[test]
    fn a_hold_whose_physics_read_fails_answers_from_its_next_base_or_not_at_all() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = replica();
        live.config.on_loop_cap = 60;
        live.advance(Frame(700), &mut s);
        let g = Frame(96);
        let set = live.set_at(g, &s).expect("the set at the ask");
        let heads = live.absolute_heads(&set).expect("its heads");
        let seed = || live.hold_seed(g, &heads, set.clone(), &s).expect("a seed");
        let next_cut = |k: Frame| Frame((k.0 / 8 + 1) * 8);
        let bases: Vec<Frame> = seed().bases.iter().map(|b| b.frame).collect();
        assert!(bases.len() >= 2 && next_cut(bases[0]) < g, "a cut between the newest base and the ask: {bases:?}");
        let run = |failing: usize| {
            let mut seed = seed();
            for base in seed.bases.iter_mut().take(failing) {
                base.fault = Some(next_cut(base.frame));
            }
            seed.run(&Arc::new(AtomicBool::new(false))).map(|out| (out.from, out.root))
        };
        let (from, root) = run(0).expect("the control answers");
        assert_eq!(from, bases[0], "from the newest base");
        assert_eq!(run(1), Some((bases[1], root)), "the same root, from the next base");
        assert_eq!(run(bases.len()), None, "no base left");
    }

    /// (Full review core 3, @engine-architect's Medium) A re-step of a set whose physics read fails at a cut on the way
    /// answers `Damaged`, the fault the scratch's and the live line as it was; asked again, it answers. Red without the
    /// check: the first ask answers a root from past the failed read.
    #[test]
    fn a_re_step_of_a_set_whose_physics_read_fails_on_the_way_is_damaged() {
        let mut s = source();
        let (mut live, mut early) = (replica(), replica());
        early.advance(Frame(24), &mut s);
        live.advance(Frame(48), &mut s);
        // The set of frame 24 at frame 48: it differs from the live line's from frame 26 on.
        let heads = early.absolute_heads(early.vector()).expect("its heads");
        let (before, root) = (live.faults(), live.live_root(Frame(48)));
        let want = live.root_of_set(Frame(48), &heads, &s);
        assert!(want.is_ok() && want.ok() != root, "another set's root: {want:?}");
        live.fail_root_read(Frame(40));
        assert_eq!(live.root_of_set(Frame(48), &heads, &s), Err(RootError::Damaged));
        assert_eq!(
            live.unreadable_roots(),
            UnreadableRoots { count: 1, first: Some(Frame(40)), last: Some(Frame(40)) }
        );
        assert_eq!((live.faults(), live.live_root(Frame(48)), live.stale_rows), (before, root, None), "the live line");
        assert_eq!(live.root_of_set(Frame(48), &heads, &s), want, "asked again");
    }

    /// (F5 piece 4) A hold job running across an import (another physics epoch) answers `Stale`, not `Nothing`: its
    /// result says nothing of what the donor holds now. Red with the old `Nothing`.
    #[test]
    fn a_hold_job_running_across_an_import_answers_stale() {
        let mut s = source();
        let mut live = threaded_donor(&mut s);
        live.hold_thread = Some((None, spawn_no_base));
        assert_eq!(live.hold_at_async(Frame(96), Some(Frame(90)), &s), HoldAt::Pending);
        assert!(live.hold_job.is_some(), "a job runs");
        live.epoch += 1;
        assert_eq!(live.hold_done(), Some(HoldAt::Stale));
        assert!(live.hold_job.is_none() && live.hold_done().is_none(), "answered once, the job dropped");
    }

    /// (Isolation Invariance) A state kept at the very frame asked for takes no step, but making it ready to serve goes over
    /// the whole world: that happens on the hold's thread, and the asking one passes over nothing. Red with it held at once.
    #[test]
    fn a_state_kept_at_the_frame_is_put_together_on_the_hold_s_thread() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = threaded_donor(&mut s);
        // Above the floor, where no ask is stepped to.
        let k = live.kept_keys(Frame(690)).first().map(|(k, _)| *k).expect("a kept state");
        assert!(k > live.base_frame(), "{k:?}");
        let before = pe_physics::count::whole_walks();
        assert_eq!(live.hold_at_async(k, None, &s), HoldAt::Pending);
        let (f, root, _) = wait_hold(&mut live, &s).expect("the kept state");
        assert_eq!((f, pe_physics::count::whole_walks() - before), (k, 0));
        assert!(live.physics_image(&root).is_some(), "held, to serve");
    }

    /// (@design-reviewer) A job for a state over a pending late entry that can't be made leaves the ordinary states to hold,
    /// those below the entry: the ask gets one of them. Red with only its own answer left, "not yet", at every ask again.
    #[test]
    fn a_failed_hold_over_a_late_entry_falls_back_to_the_ordinary_states() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = threaded_donor(&mut s);
        let real = live.hold_thread;
        live.hold_thread = Some((None, spawn_no_base));
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
        // The job as one over a late entry is, its last candidate.
        let again = (HoldAt::NotYet { retry_after_frames: 60 }, live.swapped_checks.mismatches.load(Ordering::Relaxed));
        let job = live.hold_job.as_mut().expect("a job runs");
        (job.fallback, job.on_fail, job.ordinary) = (Vec::new(), Some(again), Some((Frame(96), None)));
        live.hold_thread = real;
        let (f, ..) = wait_hold(&mut live, &s).expect("an ordinary state");
        assert!(f <= Frame(96), "at or below the ask: {f:?}");
    }

    /// (F5 piece 4) An answer `poll_hold` stored before an import (here a failed job's fallback, `Held`) answers
    /// `Stale` after it: the state it names may be the line the import replaced. In the same epoch it stands. The
    /// fallback state is held already, or a job of its own would put it together, and no answer be stored. Red without the
    /// stored answer's epoch.
    #[test]
    fn a_hold_answer_stored_before_an_import_answers_stale() {
        let mut s = source();
        for import in [false, true] {
            let mut live = threaded_donor(&mut s);
            live.hold_thread = Some((None, spawn_no_base));
            assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
            let (_, root, _) = wait_hold(&mut live, &s).expect("the fallback");
            live.served = vec![root];
            assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending);
            for _ in 0..6000 {
                live.poll_hold(&s);
                if live.hold_answer.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(matches!(live.hold_answer, Some((HoldAt::Held(..), _))), "the fallback was stored");
            if import {
                live.epoch += 1;
                assert_eq!(live.hold_done(), Some(HoldAt::Stale));
            } else {
                assert!(matches!(live.hold_done(), Some(HoldAt::Held(..))), "it stands in its own epoch");
            }
        }
    }

    /// (@api-eng's swap-wait term; intervals, the shallow-deferral ticket) `replaced_at` holds exactly each swap's
    /// `[low + 1, T)` (every frame below T with no late entry noted), merged where they overlap or touch, an earlier
    /// interval cut at a later swap's lower T; `RerunStatus::replaced` names their hull, and the probe `t_line_from` the
    /// lowest late entry (the sentinel with none noted).
    #[test]
    fn the_replaced_intervals_are_the_frames_replaced_at_holds() {
        type Case = (&'static [(u64, u64)], &'static [(u64, u64)], Option<(u64, u64)>, Option<u64>);
        let cases: [Case; 8] = [
            (&[], &[], None, None),
            (&[(150, 256)], &[(151, 256)], Some((151, 255)), Some(150)),
            (&[(u64::MAX, 256)], &[(0, 256)], Some((0, 255)), Some(u64::MAX)),
            (&[(255, 256)], &[], None, None),
            // Two swaps, the second's late entry above the first's T: the frames between are the live line's.
            (&[(150, 200), (220, 256)], &[(151, 200), (221, 256)], Some((151, 255)), Some(150)),
            // The second's late entry below the first's T: one interval.
            (&[(150, 200), (180, 260)], &[(151, 260)], Some((151, 259)), Some(150)),
            // Touching: [151, 200) and [200, 240).
            (&[(150, 200), (199, 240)], &[(151, 240)], Some((151, 239)), Some(150)),
            // A back-to-back swap parked lower: the first is cut at the second's T.
            (&[(150, 256), (220, 230)], &[(151, 230)], Some((151, 229)), Some(150)),
        ];
        for (swaps, want, span, low) in cases {
            let mut live = replica();
            for &(low, t) in swaps {
                live.rerun_floor = Some((Frame(t), Hash([1; 32])));
                live.note_replaced(Frame(low), Frame(t));
            }
            let got: Vec<(u64, u64)> = live.replaced_intervals().iter().map(|(a, b)| (a.0, b.0)).collect();
            assert_eq!(got, want, "{swaps:?}");
            assert_eq!(live.rerun_status().replaced, span.map(|(a, b)| (Frame(a), Frame(b))), "{swaps:?}");
            assert_eq!(live.t_line_from(), low.map(Frame), "{swaps:?}");
            for f in 0..300 {
                let inside = want.iter().any(|(a, b)| (*a..*b).contains(&f));
                assert_eq!(live.replaced_at(Frame(f)), inside, "frame {f}, {swaps:?}");
            }
        }
    }

    /// (Intervals, the shallow-deferral ticket) A floor move prunes each interval whose T it passed, unless a job
    /// reaches below that T, and with it exactly the ring's keys inside it (@design-reviewer's constraint): the keys
    /// between intervals, and those of an interval still standing, stay.
    #[test]
    fn an_interval_goes_with_exactly_its_keys_once_the_floor_passes_it_and_no_job_reaches_below() {
        let mut s = source();
        let mut live = replica();
        live.advance(Frame(256), &mut s);
        let before: Vec<Frame> = live.ring.frames().collect();
        let pinned = live.ring.pinned();
        let gone = |a: u64, b: u64| move |f: &Frame| (a..b).contains(&f.0);
        assert!(before.iter().any(gone(151, 180)), "the row drops a key: {before:?}");
        assert!(before.iter().any(gone(200, 230)) && before.iter().any(gone(180, 200)), "{before:?}");
        live.rerun_floor = Some((Frame(230), Hash([1; 32])));
        live.replaced = vec![(Frame(151), Frame(180)), (Frame(200), Frame(230))];
        // A pending change at 185 reaches below the second interval's T, not below the first's.
        live.rerun_pending = Some(Frame(185));
        live.prune_replaced(Frame(190));
        assert_eq!(live.replaced, vec![(Frame(200), Frame(230))], "the first goes, the second's T is above the floor");
        let after: Vec<Frame> = live.ring.frames().collect();
        let want: Vec<Frame> = before.iter().copied().filter(|f| !gone(151, 180)(f) || pinned.contains(f)).collect();
        assert_eq!(after, want, "exactly the first interval's keys go");
        // The floor past 230, but the pending change at 185 reaches below it: it stands.
        live.prune_replaced(Frame(240));
        assert_eq!(live.replaced, vec![(Frame(200), Frame(230))], "a job below its T keeps it");
        live.rerun_pending = Some(Frame(231));
        live.prune_replaced(Frame(240));
        assert!(live.replaced.is_empty());
        let last: Vec<Frame> = live.ring.frames().collect();
        let want: Vec<Frame> = want.into_iter().filter(|f| !gone(200, 230)(f) || pinned.contains(f)).collect();
        assert_eq!(last, want, "then its keys go, and those between the two stay");
        assert!(!live.replaced_at(Frame(210)) && !live.replaced_at(Frame(160)));
        // (@engine-architect's Medium) An interval whose key is pinned (the floor's base when the newest key at or
        // below the floor is a replaced one) stays through the floor's move, its key never current, until the pin
        // leaves it. Red before: the interval went, the pinned key stayed in the ring and counted as current.
        // No job reaches below it now (the pending change at 231 above would keep it on its own).
        live.rerun_pending = None;
        let key = *last.iter().rev().find(|f| f.0 < 250 && !pinned.contains(f)).expect("a key below 250");
        let end = Frame(key.0 + 1);
        live.replaced = vec![(key, end)];
        live.rerun_floor = Some((end, Hash([1; 32])));
        live.ring.pin([key]);
        live.prune_replaced(Frame(256));
        assert_eq!(live.replaced, vec![(key, end)], "a pinned key keeps its interval");
        let k = live.ring.get(key).cloned().expect("the pinned key stays");
        assert!(!live.key_current(key, &k), "and is never current");
        live.ring.pin(pinned.clone());
        live.prune_replaced(Frame(256));
        assert!(live.replaced.is_empty() && live.ring.get(key).is_none(), "the pin gone, both go");
        // (@design-reviewer's and @fable-reviewer's Low) The line's end leaves such an interval standing: the floor
        // moves to 248 with no ring key in [240, 248], so the floor's base pin lands on a key inside [key, 240), the
        // swap's T (240) is passed and no job runs. Red before: a debug assert, and in release the interval cleared.
        live.ring.pin([]);
        live.ring.drop_range(Frame(240), Frame(257));
        let key = *live.ring.frames().collect::<Vec<_>>().iter().rev().find(|f| f.0 < 240).expect("a key below 240");
        live.replaced = vec![(key, Frame(240))];
        live.rerun_floor = Some((Frame(240), Hash([1; 32])));
        assert_eq!(live.floor_frame(), Frame(0), "the floor is still the pit's");
        live.move_floor_to(Frame(248));
        assert_eq!(live.ring.pinned(), vec![key], "the floor's base is the replaced key");
        assert_eq!(live.rerun_floor, None, "the line ended");
        assert_eq!(live.replaced, vec![(key, Frame(240))], "the pinned interval outlives it");
        let k = live.ring.get(key).cloned().expect("the pinned key stays");
        assert!(!live.key_current(key, &k), "and is never current");
    }

    /// (The roll-back ticket, @engine-architect, @design-reviewer) A roll-back never restores a key in a standing
    /// swap's replaced interval. Both steps build the ring by hand: no path reaches either [I]. First, the line ended
    /// with the floor's base on a replaced key and no key in [T, f]: a late entry at f just above the floor is refused
    /// (no current key from the base up), counted as a fault and `rollback_replaced`, and kept as lost from f, so reads
    /// hold there (`unapplied_from`) until a re-run or a repair brings it. Then, with the floor's base below the
    /// interval, the current key below it is taken and the replaced one skipped: the live line steps the late entry
    /// in, its root at the present that of a replica fed every entry in time. Red before: the replaced key restored.
    #[test]
    fn a_roll_back_never_restores_a_replaced_key() {
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let mut s = source();
        let mut live = replica();
        live.advance(Frame(256), &mut s);
        live.ring.drop_range(Frame(240), Frame(257));
        let key = live.ring.frames().filter(|f| f.0 < 240).last().expect("a key below 240");
        live.replaced = vec![(key, Frame(240))];
        live.rerun_floor = Some((Frame(240), Hash([1; 32])));
        live.move_floor_to(Frame(248));
        assert_eq!((live.ring.pinned(), live.rerun_floor), (vec![key], None), "the line ended on the replaced base");
        late_ball(&mut s, &mut b, 0, 249);
        let faults = live.faults();
        let out = live.advance(Frame(258), &mut s);
        assert_eq!(out.rolled_back_to, None, "the replaced key {key:?} isn't restored");
        assert_eq!(live.faults(), faults + 1, "a refused roll-back is a fault");
        let st = live.rerun_status();
        assert_eq!((st.lost, st.unapplied_from), (Some(Frame(249)), Some(Frame(249))), "kept as lost, reads hold");
        let counts = live.reruns();
        assert_eq!((counts.rollback_replaced, counts.live_rebased), (1, 0), "{counts:?}");
        // The floor's base below the interval: the current key below it is taken.
        let mut s = source();
        let mut live = replica();
        live.advance(Frame(256), &mut s);
        live.ring.drop_range(Frame(240), Frame(257));
        let below: Vec<Frame> = live.ring.frames().filter(|f| f.0 < 240).collect();
        let (current, replaced) = (below[below.len() - 2], below[below.len() - 1]);
        assert_eq!(live.floor_frame(), Frame(0), "the floor's base is the pit's");
        live.replaced = vec![(replaced, Frame(240))];
        late_ball(&mut s, &mut b, 1, 249);
        let faults = live.faults();
        let out = live.advance(Frame(258), &mut s);
        assert_eq!(out.rolled_back_to, Some(current), "the replaced key {replaced:?} is skipped");
        assert_eq!((live.faults(), live.reruns().rollback_replaced), (faults, 0));
        let mut plain = replica();
        plain.advance(Frame(258), &mut s);
        let root = plain.grid_root(Frame(256));
        assert!(root.is_some());
        assert_eq!(live.grid_root(Frame(256)), root, "the live line holds the late entry");
    }

    /// (The release swap loop; @engine-architect's and @design-reviewer's ask) A lowering at `f` drops the fold's marks
    /// and the copy's states above `f`, which lack its entry, and winds the fold back, so `set_at` above `f` folds it in
    /// again. Planted on the swapping donor: a mark, the fold's cursor and a copy state just above `f`, each with the
    /// set below `f`. Red (`lower_base`'s fold and copy-state lines removed): the mark stays, and `set_at` there answers
    /// the set without `f`.
    #[test]
    fn a_lowering_drops_the_fold_marks_and_copy_states_above_its_change() {
        let (mut live, mut s, mut b) = swapping_donor();
        let (t, _) = live.rerun_floor.expect("a swap's line stands");
        // The donor's copy saved its states on a 60-frame grid below the floor, and its job is under way: with no job
        // left and a state of the set planted just above the floor, a late entry there lowers onto it.
        live.drop_rerun();
        (live.rerun_pending, live.rerun_followup) = (None, None);
        let floor = live.base_frame();
        let k = Frame(floor.0 + 2);
        let f = k.0 + 1;
        let m = Frame(f + 3);
        assert!(m < t, "room below T: {k:?}, {t:?}");
        let src = live.rerun_states.values().next_back().expect("a copy state");
        let at_k = RerunState {
            world: src.world.clone(),
            image: src.image.clone(),
            vector: live.set_at(k, &s).expect("the set at k"),
            registry: src.registry.clone(),
        };
        live.rerun_states.insert(k, at_k);
        late_ball(&mut s, &mut b, 800, f);
        let without = live.set_at(Frame(f), &s).expect("the set below f");
        live.fold_marks.insert(m, without.clone());
        live.fold = Some((m, without.clone()));
        let st = live.rerun_states.get(&k).expect("k's state");
        let planted = RerunState {
            world: st.world.clone(),
            image: st.image.clone(),
            vector: without.clone(),
            registry: st.registry.clone(),
        };
        live.rerun_states.insert(m, planted);
        assert_eq!(live.lower_base(Frame(f), &s), Some(k), "lowered onto the copy's state at {k:?}");
        assert!(live.fold_marks.range(Frame(f + 1)..).next().is_none(), "no fold mark above f");
        assert!(live.fold.as_ref().is_none_or(|(at, _)| at.0 <= f), "the fold wound back to f or below");
        assert!(live.rerun_states.range(Frame(f + 1)..).next().is_none(), "no copy state above f");
        assert_ne!(live.set_at(m, &s), Some(without), "the set at {m:?} holds the entry at {f}");
        assert_eq!(live.rerun_floor.map(|(t, _)| t), Some(k), "T dropped to {k:?}");
    }

    /// The set below each frame of the fold's marks and at its cursor, folded anew from the first state.
    fn assert_fold_is_the_set(live: &ReplicaImpl<MockWorld>, s: &Source, what: &str) {
        let stands = live.fold.iter().map(|(at, v)| (*at, v.clone()));
        let marks: BTreeMap<Frame, Vector> =
            live.fold_marks.iter().map(|(at, v)| (*at, v.clone())).chain(stands).collect();
        let (mut at, mut v) = live.first.as_ref().map(|(f, key)| (*f, key.vector.clone())).expect("the first state");
        for (f, got) in marks {
            while at < f {
                v.fold_entries(at, s.entries.get(&at).into_iter().flatten());
                at = Frame(at.0 + 1);
            }
            assert!(got == v, "{what}: at {f:?} the fold isn't the set");
        }
    }

    /// (@engine-architect, @design-reviewer) A change that is rolled back directly drops the fold's marks above it, as one a
    /// re-run takes does. A swap's line stands at T. A change at g waits for a re-run and is folded; one at f, above it,
    /// lowers T to a state of the copy's at k, which drops that re-run; and one between k and g is rolled back onto k.
    /// The marks from it up lack it otherwise, and so does every one folded on from them: a state that is right was no
    /// base for a re-run any more, for good. Red without `drop_fold_above` in `advance`.
    #[test]
    fn a_change_rolled_back_directly_leaves_no_fold_mark_without_it() {
        let (mut live, mut s, mut b) = swapping_donor();
        let (t, _) = live.rerun_floor.expect("a swap's line stands");
        live.drop_rerun();
        (live.rerun_pending, live.rerun_followup, live.rerun_low) = (None, None, Frame(u64::MAX));
        let k = Frame(live.base_frame().0 + 2);
        let (late, g, f) = (k.0 + 1, k.0 + 4, k.0 + 7);
        assert!(f < t.0, "room below T: {k:?}, {t:?}");
        let src = live.rerun_states.values().next_back().expect("a copy state");
        let at_k = RerunState {
            world: src.world.clone(),
            image: src.image.clone(),
            vector: live.set_at(k, &s).expect("the set at k"),
            registry: src.registry.clone(),
        };
        live.rerun_states.insert(k, at_k);
        // The change at g, folded for its re-run.
        late_ball(&mut s, &mut b, 800, g);
        s.changed = None;
        live.rerun_queue(Frame(g), Brings::Action, &s);
        while live.rerun_fold(Frame(g), &s) == Some(false) {}
        assert_eq!(live.fold.as_ref().map(|(at, _)| *at), Some(Frame(g + 1)), "folded past g");
        assert_fold_is_the_set(&live, &s, "folded for g");
        // The one at f, which lowers T and takes that re-run's place.
        late_ball(&mut s, &mut b, 801, f);
        s.changed = None;
        assert_eq!(live.lower_base(Frame(f), &s), Some(k), "lowered onto the copy's state at {k:?}");
        assert!(live.rerun_pending.is_none() && live.rerun.is_none(), "the live line steps g's change");
        assert_eq!(live.fold.as_ref().map(|(at, _)| *at), Some(Frame(g + 1)), "the fold for g still stands");
        assert_fold_is_the_set(&live, &s, "lowered");
        // The live line steps up from k, with both. Then the one between k and g.
        let present = live.reached;
        live.advance(present, &mut s);
        assert_eq!(live.frame, present);
        assert_fold_is_the_set(&live, &s, "stepped up");
        late_ball(&mut s, &mut b, 802, late);
        let out = live.advance(present, &mut s);
        assert_eq!(out.rolled_back_to, Some(k), "rolled back directly");
        assert_fold_is_the_set(&live, &s, "rolled back");
    }

    /// A donor whose only states from 390 up to 408 are the derived one at 398, the tail, and none it marked: a re-run for a
    /// change at 420 folded to 401 before that state was made. With what a copy handed over at 398 beside it, if `copy`:
    /// a state that lacks the ball stamped 350.
    fn tail_without_a_mark(copy: bool) -> (ReplicaImpl<MockWorld>, Source) {
        let mut s = long_source(4_000);
        let mut live = replica().with_reruns().with_swaps(15);
        live.config.on_loop_cap = 60;
        s.horizon = Some(Frame(300));
        for p in (10..=700).step_by(10) {
            live.advance(Frame(p), &mut s);
        }
        let at = Frame(398);
        let set = live.set_at(at, &s).expect("the set at 398");
        let from = live.ring.newest_at_or_before(at).next().map(|(_, key)| key.clone()).expect("a key below it");
        // Folded past it while no state stood there.
        while live.rerun_fold(Frame(400), &s) == Some(false) {}
        assert_eq!(live.fold.as_ref().map(|(f, _)| *f), Some(Frame(401)));
        let made = Key { vector: set.clone(), stale: None, set: false, ..from };
        live.fold_marks.retain(|f, _| *f < Frame(390));
        live.ring.drop_range(Frame(390), Frame(408));
        live.derived.retain(|f, _| *f < Frame(390));
        if copy {
            let lacks = live.first.as_ref().map(|(_, key)| key.vector.clone()).expect("the first state");
            assert!(lacks != set, "a copy's state without the balls");
            // Its world is never read: the test asks for no copy.
            let state = swapping_donor().0.rerun_states.pop_last().expect("a copy state").1;
            live.rerun_states.insert(at, RerunState { vector: lacks, ..state });
        }
        live.derived.insert(at, made);
        live.horizon = Some(Frame(402));
        assert_eq!(live.tail(), at, "the tail rests on it");
        live.reported_tail = Some(at);
        (live, s)
    }

    /// (@engine-architect, @design-reviewer) The tail's state is always a base: where the fold has passed the tail without a
    /// mark there, it starts again at the tail and marks it. Otherwise a change with no other state between the tail and
    /// it found no base and was lost, and the machine had to take another player's world. Red without that restart.
    #[test]
    fn a_tail_the_fold_passed_without_a_mark_is_a_base() {
        let (mut live, mut s) = tail_without_a_mark(false);
        let mut b = EntryBuilder::new(&TestKeys::new(7, 2), 1);
        late_ball(&mut s, &mut b, 900, 404);
        let faults = live.faults();
        live.advance(Frame(702), &mut s);
        for p in 703..=720 {
            live.advance(Frame(p), &mut s);
        }
        let c = live.reruns();
        assert_eq!((live.rerun_status().lost, c.no_base, live.faults()), (None, 0, faults), "{c:?}");
        assert_eq!(live.rerun_base, Frame(398), "the re-run starts at the tail");
    }

    /// (@design-reviewer) Where the tail has no state of its own any more, a fold that has passed it goes on as it is: only a
    /// copy's state is left there, which may lack an entry. Red with the copy's state taken for the restart.
    #[test]
    fn a_fold_past_a_tail_with_only_a_copy_s_state_goes_on() {
        let (mut live, s) = tail_without_a_mark(true);
        let at = live.tail();
        live.derived.remove(&at);
        assert_eq!(live.tail(), at, "the source was told of it");
        while live.rerun_fold(Frame(404), &s) == Some(false) {}
        assert_eq!(live.fold.as_ref().map(|(f, _)| *f), Some(Frame(405)));
        assert_fold_is_the_set(&live, &s, "past the tail");
        assert!(!live.fold_marks.contains_key(&at), "no mark from the copy's state");
    }

    /// (@design-reviewer) The mark the fold starts from at the tail is the set of the state the tail rests on, not that of a
    /// copy's state at the same frame, which may lack an entry: marked with it, that state would pass as a base, and the
    /// re-run would bring in a world without the entry. Red with the copy's state read first.
    #[test]
    fn the_fold_starts_from_the_state_the_tail_rests_on() {
        let (mut live, s) = tail_without_a_mark(true);
        let at = live.tail();
        // A fold that starts anew, and one that has passed the tail.
        for passed in [false, true] {
            if !passed {
                live.fold = None;
            }
            live.fold_marks.remove(&at);
            while live.rerun_fold(Frame(404), &s) == Some(false) {}
            assert_fold_is_the_set(&live, &s, if passed { "passed" } else { "anew" });
            assert!(live.fold_marks.contains_key(&at), "passed {passed}: the tail has its mark");
            assert_eq!(live.base_kind(at), Some(BaseKind::Derived), "passed {passed}");
        }
        live.fold_marks.clear();
        live.fold = None;
        (live.set_cursor, live.set_marks) = (None, BTreeMap::new());
        let set = live.derived.get(&at).map(|key| key.vector.clone());
        assert!(live.set_at(at, &s) == set, "and so does the set asked for at the tail");
    }

    /// A late ball stamped `at`, reported as a change.
    fn late_ball(s: &mut Source, b: &mut EntryBuilder, n: u128, at: u64) {
        let ball = MockOp::Spawn {
            id: ObjectId::from_u128(5_000 + n),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [n as f64 * 0.01, 3.0, 0.0],
        };
        s.entries.entry(Frame(at)).or_default().push(b.next(Class::Edit, Frame(at), Bytes::from(encode(&[ball]))));
        s.changed = Some(s.changed.map_or(Frame(at), |c| c.min(Frame(at))));
    }

    /// The stuck donor's shape (tier 2 run 50099076951): a late ball 90 frames behind the present every 10 frames,
    /// below the floor (W = 60), so a swap's line stands from the first one on and never ends. The donor ends at
    /// 2,400 with its jobs settled; returns it, the source and the late balls' builder.
    fn swapping_donor() -> (ReplicaImpl<MockWorld>, Source, EntryBuilder) {
        swapping_donor_beside(0)
    }

    /// [`swapping_donor`] with this many more balls, from the start, that lie apart on a floor of their own and rest: the
    /// others fall for good.
    fn swapping_donor_beside(resting: u32) -> (ReplicaImpl<MockWorld>, Source, EntryBuilder) {
        let mut s = long_source(4_000);
        let ball = |n: u32| MockOp::Spawn {
            id: ObjectId::from_u128(9_000 + u128::from(n)),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [f64::from(n % 8) - 8.0, 0.25, 2.0 + f64::from(n / 8)],
        };
        let floor = MockOp::Spawn {
            id: ObjectId::from_u128(8_999),
            kind: BodyKind::Static,
            shape: ShapeRow::Box { center: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], half_extents: [4.5, 0.5, 6.0] },
            pos: [-5.0, -0.5, 7.0],
        };
        let apart: Vec<MockOp> = std::iter::once(floor).chain((0..resting).map(ball)).collect();
        if resting > 0 {
            let e = EntryBuilder::new(&TestKeys::new(7, 3), 2).next(Class::Edit, Frame(1), Bytes::from(encode(&apart)));
            s.entries.entry(Frame(1)).or_default().push(e);
        }
        let mut live = replica().with_reruns().with_swaps(15).with_hold_thread(None);
        live.config.on_loop_cap = 60;
        for p in (10..=2_000).step_by(10) {
            live.advance(Frame(p), &mut s);
        }
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let mut n = 0;
        for p in (2_002..=2_400).step_by(2) {
            if p % 10 == 0 {
                late_ball(&mut s, &mut b, n, p - 90);
                n += 1;
            }
            live.advance(Frame(p), &mut s);
        }
        for p in (2_402..=2_440).step_by(2) {
            live.advance(Frame(p), &mut s);
        }
        (live, s, b)
    }

    /// (Isolation Invariance) A job's kept states share what rests in them, with each other and with the live line's: the
    /// floor's bodies aside, a state costs what moved. Red with each state saved against none before it.
    #[test]
    fn the_states_a_swap_hands_over_share_what_rests() {
        // Enough of them that a state is saved by group.
        let (live, ..) = swapping_donor_beside(80);
        let states: Vec<&Keyframe> = live.rerun_states.values().map(|s| &*s.image).collect();
        assert!(states.len() > 1, "the swapped-in copy's states");
        let whole: usize = states.iter().map(|k| k.bytes()).sum();
        assert!(
            states.iter().all(|k| matches!(k, Keyframe::Grouped(_))) && unique_bytes(states) < whole,
            "{whole} bytes"
        );
    }

    /// (Isolation Invariance) Once a copy was built, its physics world, or after a swap the live line's earlier one, serves
    /// the next: jobs one after the other build none. Their lines are the live line's as before, which every other row on
    /// swaps checks. Red with nothing left standing by.
    #[test]
    fn jobs_take_the_world_that_stands_by_and_build_none() {
        let (live, ..) = swapping_donor();
        let (taken, built, _) = live.spare.counts();
        assert!(live.reruns().swaps >= 3, "{:?}", live.reruns());
        assert!(built <= 2 && taken >= 2, "taken {taken}, built {built}");
    }

    /// [`boxes_at_rest`]'s object `n`: the floor is 0, the boxes 1 to 12, and 50 has no body.
    fn at_rest(n: u32) -> ObjectId {
        ObjectId::from_u128(u128::from(n) + 1)
    }

    /// A script runner that has [`a_script`]'s module, which does nothing.
    struct Idle;

    impl ScriptRunner for Idle {
        fn identity(&self) -> Bytes {
            Bytes::from_static(b"the idle runner")
        }
        fn holds(&self, module: &Hash) -> bool {
            *module == Hash([3; 32])
        }
        fn module(&self, module: &Hash) -> Option<Bytes> {
            self.holds(module).then(|| Bytes::from_static(b"idle"))
        }
        fn run_stage(
            &mut self,
            _: Stage,
            _: &[crate::logic::ScriptRow],
            _: &mut pe_sim::SimStore,
            _: &crate::logic::StageWorld<'_>,
        ) -> crate::logic::StageOutcome {
            crate::logic::StageOutcome::default()
        }
    }

    /// `ops` as a person's edit.
    fn edit_of(ops: Vec<pe_world::edit::Op>) -> Bytes {
        use pe_world::edit::{Actor, Transaction};
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        Bytes::from(tx.encode())
    }

    /// The commit at frame `at` of a script that [`Idle`] runs.
    fn a_script(at: u64) -> Bytes {
        use pe_world::edit::{AssetTarget, Op};
        let archive = pe_world::script::pack_source(&[("src/lib.rs", b"// nothing\n".as_slice())]).expect("an archive");
        let version = Hash(pe_world::BlobRef::of(&archive).hash);
        let (h1, h2, module) = (Hash([1; 32]), Hash([2; 32]), Hash([3; 32]));
        edit_of(vec![
            Op::Register { components: vec![pe_world::script::tag_desc(&version)], modes: vec![] },
            Op::commit_script(AssetTarget::New(0), None, archive.into(), h1, h2, module, at),
        ])
    }

    /// Makes `world` one with a script.
    fn add_a_script(world: &mut pe_world::World) {
        let keys = TestKeys::new(3, 1);
        world.set_member(keys.key(0), pe_world::perm::EDITOR);
        let e = EntryBuilder::new(&keys, 0).next(Class::Edit, Frame(0), a_script(0));
        let outcome = world.apply_edit(Frame(0), &e).0;
        assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
        world.end_frame(Frame(0));
        assert_eq!(world.modules().len(), 1, "its one member is the quorum");
    }

    /// Twelve boxes that came to rest on a floor, at frame 240, in a line that takes no root: every sixth frame is a cut.
    /// The world has a script, so each cut writes what one reads of the bodies.
    fn boxes_at_rest() -> (ReplicaImpl<crate::PeWorld>, Source) {
        boxes_at_rest_in(true, false)
    }

    /// The member who may edit [`boxes_at_rest_in`]'s world.
    fn editor() -> TestKeys {
        TestKeys::new(9, 1)
    }

    /// [`boxes_at_rest`], or the same without a script, where the rows are written at the first cut alone. With `rooted`, in a
    /// line that takes a root at every cut.
    fn boxes_at_rest_in(scripted: bool, rooted: bool) -> (ReplicaImpl<crate::PeWorld>, Source) {
        use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
        let ids = at_rest;
        let mut world = pe_world::World::new(1, pe_world::BlobStore::default());
        let solid = |world: &mut pe_world::World, n: u32, at: [f64; 3], kind: u32, half: [f32; 3]| {
            world.create(ids(n), None, MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
            let at = Pos::ORIGIN.checked_add(pe_seams::Offset(at)).expect("in range");
            world.insert(ids(n), pe_sim::Transform::at(at)).expect("its place");
            let body = RigidBody { kind, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, ..RigidBody::STATIC_DEFAULT };
            world.insert(ids(n), body).expect("its body");
            let shape =
                Collider { kind: shape_kind::BOX, density: 500.0, own_density: 1, size: half, ..Collider::default() };
            world.insert(ids(n), shape).expect("its shape");
        };
        solid(&mut world, 0, [0.0, -1.0, 0.0], body_kind::STATIC, [30.0, 1.0, 30.0]);
        for n in 1..=12 {
            solid(&mut world, n, [f64::from(n) * 2.0 - 13.0, 0.2, 0.0], body_kind::DYNAMIC, [0.2; 3]);
        }
        // An object with no body.
        world.create(ids(50), None, MemberKey([1; 32]), pe_world::GENESIS).expect("an object");
        if scripted {
            add_a_script(&mut world);
        }
        world.set_member(editor().key(0), pe_world::perm::EDITOR);
        let mut config = ReplicaConfig::new(
            SimRate::DEFAULT,
            Duration::from_millis(133),
            Arc::new(MockClock::new(SimRate::DEFAULT)),
        );
        (config.cut_every, config.sig_every, config.on_loop_cap) = (6, 100_000, u64::MAX);
        (config.skip_unsigned_roots, config.check_kept_view) = (!rooted, false);
        let r = ReplicaImpl::new(crate::PeWorld::new(world, DomainId(0)), config).expect("a replica");
        let mut r = r.with_runner(Box::new(Idle));
        let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
        r.advance(Frame(240), &mut s);
        assert_eq!(
            (r.physics.awake_body_count(), r.faults, r.reruns.leaves_wrong),
            (0, 0, 0),
            "all at rest, and right"
        );
        assert!(!scripted || rooted || r.reruns.leaves_checked > 100, "{}", r.reruns.leaves_checked);
        (r, s)
    }

    /// A row no resting body has.
    const FALSE_ROW: BodyStateRow =
        BodyStateRow { linear: [1.0; 3], angular: [0.0; 3], awake: true, sleep_time: 0.0, digest: [0; 32] };

    /// (@design-reviewer) What scripts read of a resting body is compared with the physics at the cuts, a few bodies and a few
    /// rows at each, in a released game too: a wrong row, one that is missing and one left over are each found, counted once
    /// and put right. Red with nothing compared there: the row stays.
    #[test]
    fn a_wrong_row_of_a_resting_body_is_found_and_put_right() {
        let ((mut r, mut s), mut to) = (boxes_at_rest(), 240);
        for (i, (n, to_row)) in [(7, Some(FALSE_ROW)), (7, None), (50, Some(FALSE_ROW))].into_iter().enumerate() {
            let at = r.world.motion_at().expect("rows were written");
            let was = r.world.motion_rows_after(None, 100);
            let of = r.world.rows_of().cloned();
            r.world.write_motion_of(&[(at_rest(n), to_row)], at);
            r.world.note_rows(of);
            to += 6 * 6;
            r.advance(Frame(to), &mut s);
            let wrong = i as u64 + 1;
            assert_eq!((r.reruns.leaves_wrong, r.faults), (wrong, wrong), "object {n}, {to_row:?}");
            let anew = motion_rows(&r.physics, &r.world.hands()).expect("rows");
            assert!(r.world.motion_is(&anew), "put right");
            assert_eq!(r.world.motion_rows_after(None, 100), was);
        }
    }

    /// (@world-chunks) A box that one edit deletes and brings back is the same body to the physics, and its row went with the
    /// delete: scripts find none until the next cut, and then its own again. The same, at every frame, on a machine that
    /// roots each cut and on one that roots none, with a script from the start, with one that starts before that next cut
    /// and with one after it. In three scenes, one for each way the rows of the last cut are caught up: from what differs
    /// between two saved states, from all of one, and from the physics put back there. Red with nothing noted of what came
    /// back: on the second machine the row stays away until the box moves, or it is there too early; and with any of the
    /// three ways writing what came back too.
    #[test]
    fn a_box_one_edit_deletes_and_brings_back_has_its_row_from_the_next_cut() {
        use pe_world::edit::{Op, Row, Target};
        let again = |n| edit_of(vec![Op::Delete { id: Target::Existing(at_rest(n)) }, Op::Undelete { id: at_rest(n) }]);
        let lift = |n: u32| {
            let at =
                Pos::ORIGIN.checked_add(pe_seams::Offset([f64::from(n) * 2.0 - 13.0, 0.5, 0.0])).expect("in range");
            Op::SetRow { id: Target::Existing(at_rest(n)), row: Row::of(&pe_sim::Transform::at(at)) }
        };
        // The frame of the edit, one after a cut; the edits before it; and whether the state the rows are from and the last
        // cut's are saved by groups. The rows are from the first cut, with all boxes awake and so saved whole, until a box
        // that came back has them written again.
        let scenes = [
            ("nothing moved", 241, vec![], (false, true)),
            ("it moved and rests again", 481, vec![(241, again(1)), (247, edit_of(vec![lift(7)]))], (true, true)),
            ("all are falling", 253, vec![(247, edit_of((1..=12).map(lift).collect()))], (false, false)),
        ];
        for (scene, edit, before, by_groups) in scenes {
            for commit in [None, Some(edit + 1), Some(edit + 7)] {
                let [every, none] = [true, false].map(|every| {
                    let (mut r, mut s) = boxes_at_rest_in(commit.is_none(), every);
                    let keys = editor();
                    let mut b = EntryBuilder::new(&keys, 0);
                    for (at, ops) in &before {
                        s.entries.insert(Frame(*at), vec![b.next(Class::Edit, Frame(*at), ops.clone())]);
                    }
                    r.advance(Frame(edit - 1), &mut s);
                    if commit.is_some() && !every {
                        let grouped = |key: &Arc<Keyframe>| matches!(**key, Keyframe::Grouped(_));
                        let from = RowsFrom::of(&r.world).expect("the rows are noted");
                        let cut = r.ring.get(Frame(edit - 1)).expect("the last cut's state");
                        assert_eq!(
                            (from.exact, (grouped(&from.image), grouped(&cut.image))),
                            (true, by_groups),
                            "{scene}"
                        );
                    }
                    let e = b.next(Class::Edit, Frame(edit), again(7));
                    let outcome = r.world.world().clone().apply_edit(Frame(edit), &e).0;
                    assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
                    s.entries.insert(Frame(edit), vec![e]);
                    if let Some(at) = commit {
                        s.entries.insert(Frame(at), vec![b.next(Class::Edit, Frame(at), a_script(at))]);
                    }
                    let mut seen = Vec::new();
                    for f in edit + 1..=edit + 15 {
                        r.advance(Frame(f), &mut s);
                        let store = r.world.world().store();
                        let row = |n| store.get::<pe_world::components::BodyState>(at_rest(n)).copied();
                        let speeds = |b: pe_world::components::BodyState| (b.linear, b.angular, b.awake, b.sleep_time);
                        // What nobody reads may be older: from a script's first stage on.
                        if commit.is_none_or(|at| f >= at + 2) {
                            seen.push((f, (0..=12).map(|n| row(n).map(speeds)).collect::<Vec<_>>()));
                        }
                    }
                    assert!(r.world.scripted(), "a script");
                    assert!(
                        r.physics.awake_body_count() == 0 || scene == "all are falling",
                        "{scene}: all still at rest"
                    );
                    assert_eq!((r.faults, r.reruns.leaves_wrong), (0, 0), "{scene}, a script's commit at {commit:?}");
                    seen
                });
                for ((f, every), (_, none)) in every.iter().zip(&none) {
                    assert_eq!(every, none, "{scene}, at {f}, a script's commit at {commit:?}");
                    let next = edit + 5;
                    assert_eq!(every[7].is_some(), *f >= next, "{scene}, at {f}, a script's commit at {commit:?}");
                }
            }
        }
    }

    /// The keyframe that `world`'s body rows are noted to be from.
    fn rows_from(world: &pe_world::World) -> Option<Arc<Keyframe>> {
        world.rows_of().and_then(|of| of.get::<RowsFrom>()).map(|from| from.image.clone())
    }

    /// (@engine-architect) What the body rows are noted to be from is one keyframe, and it doesn't outlive the next one: with the
    /// rows written again and the frames gone from the ring, the earlier one is freed. Red with it held on to.
    #[test]
    fn the_keyframe_the_rows_are_from_is_let_go_with_the_next() {
        let (mut r, mut s) = boxes_at_rest();
        let first = Arc::downgrade(&rows_from(r.world.world()).expect("noted"));
        for f in 241..=600 {
            s.horizon = Some(Frame(f - 10));
            r.advance(Frame(f), &mut s);
        }
        assert!(r.derived.values().all(|k| !std::ptr::eq(first.as_ptr(), &*k.image)), "it isn't a kept state's own");
        assert!(first.upgrade().is_none(), "the rows' first keyframe is still held");
    }

    /// (@engine-architect) A state kept for long holds no second keyframe. In a world without scripts the rows are from an earlier
    /// cut than nearly every state, which is noted in the live line and in none of the kept ones. Red with the note left there.
    #[test]
    fn a_state_kept_for_long_holds_its_own_keyframe_alone() {
        let (mut r, mut s) = boxes_at_rest_in(false, false);
        for f in 241..=3000 {
            s.horizon = Some(Frame(f - 10));
            r.advance(Frame(f), &mut s);
        }
        let live = rows_from(r.world.world()).expect("noted");
        assert!(r.derived.len() > 1, "{} states are kept: the row tests nothing", r.derived.len());
        for (at, k) in &r.derived {
            assert!(rows_from(&k.world).is_none_or(|of| Arc::ptr_eq(&of, &k.image)), "the state at {}", at.0);
            assert!(!Arc::ptr_eq(&live, &k.image), "the rows are from an earlier one");
        }
    }

    /// (@engine-architect) Nor does a state in the ring below the one the floor rests on, which no roll-back goes back to:
    /// those above it carry the note, so that a re-step finds what changed. Red with the note left below the floor.
    #[test]
    fn a_state_below_the_floor_holds_its_own_keyframe_alone() {
        let (mut r, mut s) = boxes_at_rest_in(false, false);
        (r.config.on_loop_cap, r.config.sig_every) = (60, 48);
        for f in 241..=900 {
            s.horizon = Some(Frame(f - 10));
            r.advance(Frame(f), &mut s);
        }
        let floor = r.floor_frame();
        assert!(floor.0 >= 830, "the floor follows: {}", floor.0);
        let base = r.ring.at_or_before(floor).expect("a state").0;
        let another = |k: &Key<pe_world::World>| rows_from(&k.world).is_some_and(|of| !Arc::ptr_eq(&of, &k.image));
        let all: Vec<(Frame, bool)> = r.ring.frames().map(|f| (f, another(r.ring.get(f).expect("a state")))).collect();
        assert!(all.iter().filter(|(f, _)| *f < base).count() > 1, "states below {}: {all:?}", base.0);
        assert!(all.iter().all(|(f, another)| *f >= base || !another), "below {}: {all:?}", base.0);
        assert!(all.iter().any(|(_, another)| *another), "none carries another's: the row tests nothing: {all:?}");
    }

    /// (@design-reviewer) What the check of the rows finds in a re-run's copy is counted by the live replica, once. Red with it
    /// kept in the copy's own counts, which go with the copy.
    #[test]
    fn a_wrong_row_found_in_a_copy_is_counted_by_the_live_replica() {
        let mut live = replica();
        let (mut copy, mut s) = boxes_at_rest();
        // As a job's copy is built ([`CopyFrom::build`]).
        copy.stands_by = Some(live.spare.clone());
        let at = copy.world.motion_at().expect("rows were written");
        let of = copy.world.rows_of().cloned();
        copy.world.write_motion_of(&[(at_rest(7), Some(FALSE_ROW))], at);
        copy.world.note_rows(of);
        copy.advance(Frame(240 + 6 * 6), &mut s);
        let anew = motion_rows(&copy.physics, &copy.world.hands()).expect("rows");
        assert!(copy.world.motion_is(&anew), "found, and put right");
        assert_eq!((live.reruns.leaves_wrong, live.faults), (0, 0), "not collected yet");
        live.check_a_resting_body();
        live.check_a_resting_body();
        assert_eq!((live.reruns.leaves_wrong, live.faults), (1, 1));
        assert!(live.reruns.leaves_checked >= 6 * 4, "{}", live.reruns.leaves_checked);
    }

    /// (@design-reviewer) A resting body that something moved without marking it is found before its world stands by for the
    /// next copy: it's counted, and that world isn't kept. An untouched one is. Red with nothing compared there.
    #[test]
    fn a_world_with_a_wrong_resting_body_never_stands_by() {
        let ids = |n: u32| ObjectId::from_u128(u128::from(n) + 1);
        let mut physics = PhysicsWorld::new(PhysicsConfig::engine()).expect("a world");
        let shape = |half: [f32; 3]| pe_physics::ShapeDesc::new(pe_physics::Geometry::Box { half_extents: half });
        let ground = pe_physics::BodyDesc::new(pe_physics::BodyKind::Static, [0.0, -1.0, 0.0])
            .with_shape(shape([90.0, 1.0, 90.0]));
        physics.add_body(ids(0), &ground).expect("the ground");
        for n in 1..=20 {
            let at = pe_physics::BodyDesc::new(pe_physics::BodyKind::Dynamic, [f64::from(n) * 2.0, 0.4, 0.0]);
            physics.add_body(ids(n), &at.with_shape(shape([0.4; 3]).with_density(1.0))).expect("a box");
        }
        for _ in 0..120 {
            physics.step(1.0 / 60.0).expect("a step");
        }
        let whole = physics.save_keyframe(None, GROUPED_MIN_RESTING).expect("a keyframe").0;
        let _ = physics.save_keyframe(Some(&whole), GROUPED_MIN_RESTING).expect("a grouped one");
        let spare = spare::Spare::default();
        let mut world = Some(physics);
        for wrong in [false, true] {
            let mut physics = world.take().expect("the world");
            if wrong {
                physics.move_unmarked(ids(7), 0.01);
            }
            let back = spare.put(physics, hands::Passes::default());
            assert_eq!(back.is_some(), wrong, "given back, to be freed");
            let found = spare.take_check();
            assert_eq!(found.resting, (20, u64::from(wrong)));
            world = back.or_else(|| spare.take());
        }
        assert_eq!(spare.take_check().resting, (0, 0), "each counted once");
    }

    /// (S2 v1.37, the stuck-donor join; coordinator's ruling (B), fable's conditions) A join ask whose window lies in a
    /// standing swap's replaced span, on a donor whose line never ends, is re-stepped on the hold thread from a
    /// swapped-in copy's own saved state: `Pending`, then held at the window's grid frame, with the root of the set
    /// there that a replica which had every entry in time computes. The copy's own root there was checked, and
    /// matched. Red (the swapped hold off): `NotYet` while the line stands, on every ask.
    #[test]
    fn a_join_ask_inside_a_replaced_span_is_re_stepped_from_a_swapped_in_copy_s_state() {
        let (mut live, mut s, _) = swapping_donor();
        let (a, z) = live.rerun_status().replaced.expect("a swap's line stands");
        assert!(a <= Frame(1_921) && z >= Frame(2_300), "the span covers the late balls: {a:?}..={z:?}");
        let (least, bound) = (Frame(2_010), Frame(2_070));
        let g = Frame(2_064);
        assert!(live.replaced_at(least) && live.replaced_at(g), "the whole window is replaced");
        assert_eq!(live.hold_at_async(bound, Some(least), &s), HoldAt::Pending, "re-stepped on the hold thread");
        let (f, root, heads) = wait_hold(&mut live, &s).expect("held");
        assert_eq!(f, g, "at the window's grid frame");
        let mut plain = replica();
        plain.advance(Frame(2_440), &mut s);
        assert_eq!(plain.root_of_set(g, &heads, &s), Ok(root), "the root of the set at {g:?}");
        assert!(live.tree(&root).is_some() && live.physics_image(&root).is_some(), "held, to serve");
        let st = live.rerun_status();
        assert_eq!(st.swapped_holds, 1, "served through the swapped hold");
        assert_eq!((st.swapped_hold_mismatches, st.swapped_hold_unchecked), (0, 0));
        assert!(st.swapped_hold_checks >= 1, "the copy's own root was checked: {st:?}");
    }

    /// (S2 v1.37, fable's condition 1) A state only an earlier copy saved, below a later late entry, isn't the set's
    /// any more: it is never a base. The donor's copy states are put back to those of the line before a late entry
    /// stamped below all of them; the swapped hold's seed then takes none of them (and serves nothing from them).
    #[test]
    fn an_earlier_copy_s_state_below_a_later_late_entry_is_never_a_base() {
        let (mut live, mut s, mut b) = swapping_donor();
        let g = Frame(2_064);
        let stale: Vec<Frame> = live.rerun_states.range(..=g).map(|(k, _)| *k).collect();
        let earlier: Vec<_> = (live.rerun_states.range(..=g))
            .map(|(k, st)| {
                let st = RerunState {
                    world: st.world.clone(),
                    image: st.image.clone(),
                    vector: st.vector.clone(),
                    registry: st.registry.clone(),
                };
                (*k, st)
            })
            .collect();
        let low = stale.first().copied().unwrap_or(g);
        late_ball(&mut s, &mut b, 900, low.0 - 1);
        for p in (2_442..=2_600).step_by(2) {
            live.advance(Frame(p), &mut s);
        }
        assert!(live.replaced_at(g), "the line still stands");
        live.rerun_states.extend(earlier);
        let set = live.set_at(g, &s).expect("the set at g");
        let heads = live.absolute_heads(&set).expect("its heads");
        let seed = live.hold_seed(g, &heads, set, &s);
        let used: Vec<Frame> = seed.iter().flat_map(|seed| seed.bases.iter().map(|b| b.frame)).collect();
        assert!(!stale.is_empty(), "the earlier copy saved states at or below {g:?}");
        let mut gone = 0;
        for k in &stale {
            if live.rerun_states.get(k).is_some_and(|st| Some(&st.vector) != live.set_at(*k, &s).as_ref()) {
                assert!(!used.contains(k), "the earlier copy's state at {k:?} is no base: {used:?}");
                gone += 1;
            }
        }
        assert!(gone >= 1, "a state of the earlier copy is no longer the set's: {stale:?}");
    }

    /// (S2 v1.37, @engine-architect's point 2) The self-check bites: with the copy's own root at the ask's frame
    /// planted wrong, the swapped hold's base is refused and counted, and nothing is served: `Nothing`, so the joiner
    /// turns to another donor (a determinism break, not a wait).
    #[test]
    fn a_swapped_hold_whose_copy_root_differs_is_refused_and_counted() {
        let (mut live, s, _) = swapping_donor();
        let g = Frame(2_064);
        let (v, _) = live.rerun_passed.get(&g).cloned().expect("the copy passed the ask's frame");
        live.rerun_passed.insert(g, (v, Hash([9; 32])));
        assert_eq!(live.hold_at_async(Frame(2_070), Some(Frame(2_010)), &s), HoldAt::Pending);
        assert_eq!(wait_hold(&mut live, &s), None, "nothing served");
        let st = live.rerun_status();
        assert!(st.swapped_hold_mismatches >= 1 && st.swapped_hold_checks >= 1, "{st:?}");
        assert_eq!(st.swapped_holds, 0);
    }

    /// (S2 v1.37, @engine-architect's and design-reviewer's Medium) A span ask whose swapped hold has no entries down to
    /// any base (a source trimmed past them) answers the swap-wait `NotYet` it had before the swapped hold, with the
    /// refusal counted, never `Nothing` (NotHeld, final for that donor). Red without `on_fail`: `Nothing`.
    #[test]
    fn a_swapped_hold_with_no_entries_down_to_a_base_answers_the_swap_wait() {
        let (mut live, mut s, _) = swapping_donor();
        // A copy state k0, the ask at the next set mark g above it (so the set at g needs no entry below it), no copy
        // state in between, and the entries of the frame after k0 gone: no base reaches g.
        let mark = |k: Frame| Frame(k.0.div_ceil(SET_MARK_EVERY) * SET_MARK_EVERY);
        let k0 = (live.rerun_states.keys().copied())
            .rfind(|k| {
                let g = mark(*k);
                k.0 + 1 < g.0 && live.set_marks.contains_key(&g) && live.replaced_at(*k) && live.replaced_at(g)
            })
            .expect("a copy state below a kept set mark, both in the span");
        let g = Frame(k0.0.div_ceil(SET_MARK_EVERY) * SET_MARK_EVERY);
        assert!(live.replaced_at(g), "the ask's frame {g:?} is in the span {:?}", live.rerun_status().replaced);
        live.rerun_states.retain(|k, _| *k <= k0);
        let entries = s.entries.get(&Frame(k0.0 + 1)).map_or(0, Vec::len);
        s.hole = Some(Frame(k0.0 + 1));
        let least = Frame(g.0 - 8).max(Frame(k0.0 + 2));
        assert!(live.set_at(g, &s).is_some(), "the set at {g:?} needs no entry below its mark");
        assert!(live.swapped_base(g, &s), "the copy state at {k0:?} is a base");
        let answer = live.hold_at_async(Frame(g.0 + 6), Some(least), &s);
        assert!(matches!(answer, HoldAt::NotYet { .. }), "the swap-wait answer: {answer:?}");
        let st = live.rerun_status();
        assert!(st.swapped_hold_no_entries >= 1, "tried and refused for entries ({entries} at the hole): {st:?}");
        assert_eq!(st.swapped_holds, 0);
    }

    /// (S2 v1.37, fable's Low 1) A swapped hold whose job starts and ends with no state, and no copy-root mismatch
    /// (here every base of its seed is gone: the test spawner's empty seed), answers the swap-wait `NotYet` through
    /// `hold_done`, never `Nothing`. Red without `on_fail`: `Nothing`.
    #[test]
    fn a_swapped_hold_whose_job_ends_with_nothing_answers_the_swap_wait() {
        let (mut live, s, _) = swapping_donor();
        live.hold_thread = Some((None, spawn_no_base));
        assert_eq!(live.hold_at_async(Frame(2_070), Some(Frame(2_010)), &s), HoldAt::Pending);
        let answer = (0..6000)
            .find_map(|_| {
                live.poll_hold(&s);
                let answer = live.hold_done();
                if answer.is_none() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                answer
            })
            .expect("the job answered");
        assert!(matches!(answer, HoldAt::NotYet { .. }), "the swap-wait answer: {answer:?}");
        assert_eq!(live.rerun_status().swapped_hold_mismatches, 0);
    }

    #[test]
    fn a_hold_before_import_still_answers_nothing_with_or_without_a_swap() {
        let mut s = source();
        let mut live = replica();
        live.advance(Frame(256), &mut s);
        let cut = CutRef { line: pe_seams::LineId::origin(), height: 29, frame: Frame(232) };
        live.imported = Some((cut, Hash([0; 32])));
        for swap in [None, Some((Frame(256), Hash([1; 32])))] {
            live.rerun_floor = swap;
            live.replaced = swap.map(|(t, _)| vec![(Frame(151), t)]).unwrap_or_default();
            for least in [Frame(149), Frame(160)] {
                assert_eq!(live.hold_within(Frame(224), Some(least), &s), HoldAt::Nothing, "{swap:?} {least:?}");
            }
        }
    }

    /// The source's set at `k` folded the long way, from the tail's state: what `set_at` gave before the marks.
    fn full_fold(r: &ReplicaImpl<MockWorld>, k: Frame, s: &Source) -> Option<Vector> {
        let tail = r.tail();
        let mut v = r.state_vector(tail)?;
        for f in (tail.0..k.0).map(Frame) {
            v.fold_entries(f, s.entries_at(f)?.iter());
        }
        Some(v)
    }

    /// Frames from `lo` to `hi`, `n` of them, by a fixed LCG.
    fn sample(lo: u64, hi: u64, n: usize) -> Vec<Frame> {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                Frame(lo + (x >> 33) % (hi - lo + 1))
            })
            .collect()
    }

    /// M2 F6 E (@engine-architect's ruling on the donor's tick, row 1): `set_at` from the set cursor's marks is the
    /// set a full fold from the tail gives, at sampled frames, and folds at most 63 frames for each; after a deep
    /// change (an entry added at 20 with the present at 700) likewise, once the cursor has refolded. Red before the
    /// marks: each `set_at` folded from the tail (the bound fails). With re-runs, as every product replica has: the
    /// deep change goes to a job, and the checks after it run once its swap is in (without re-runs it is a lost change,
    /// and the cursor stays below it, as below any late entry the live line lacks).
    #[test]
    fn set_at_from_the_cursor_s_marks_is_the_full_fold_s_before_and_after_a_deep_change() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut live = replica().with_reruns().with_swaps(15);
        live.config.on_loop_cap = 60;
        for p in (10..=700).step_by(10) {
            live.advance(Frame(p), &mut s);
        }
        let check = |live: &ReplicaImpl<MockWorld>, s: &Source| {
            for k in sample(live.tail().0, 700, 40) {
                let before = live.set_fold_counts().0;
                assert_eq!(live.set_at(k, s), full_fold(live, k, s), "the set at {k:?}");
                assert!(live.set_fold_counts().0 - before < SET_MARK_EVERY, "a short fold at {k:?}");
            }
        };
        check(&live, &s);
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let ball = MockOp::Spawn {
            id: ObjectId::from_u128(99),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [9.0, 2.0, 0.0],
        };
        s.entries.entry(Frame(20)).or_default().push(b.next(Class::Edit, Frame(20), Bytes::from(encode(&[ball]))));
        s.changed = Some(Frame(20));
        live.advance(Frame(702), &mut s);
        let cursor = live.set_cursor.as_ref().map(|(at, _)| *at);
        assert!(cursor.is_some_and(|at| at < Frame(700)), "the cursor went back below the change's marks: {cursor:?}");
        let mut p = 702;
        while live.reruns().swaps == 0 && p < 2000 {
            p += 2;
            live.advance(Frame(p), &mut s);
        }
        assert_eq!(live.reruns().swaps, 1, "the deep change's re-run swapped in: {:?}", live.reruns());
        for _ in 0..8 {
            p += 2;
            live.advance(Frame(p), &mut s);
        }
        check(&live, &s);
    }

    /// (@engine-architect's ruling on the set cursor lost under load, row 1) pe-harness's merge gate's shape: with the
    /// cursor's budget at zero (all a loaded machine's advances may leave it), the set-up steps to 60, then to 90; the
    /// floor jumps from 0 to 24, past the cursor still at 0, and a hold at grid frame 88 (`F_M`) is held there, with
    /// and without a horizon. Red before the catch-up, with no horizon: the cursor was re-seeded from a state the
    /// floor's frame doesn't keep, so it was lost and the hold answered `Nothing` (tier 2's "no state held at F_M 90").
    #[test]
    fn a_cursor_the_floor_jumps_past_is_caught_up_and_the_gate_s_hold_is_held() {
        for horizon in [None, Some(Frame(60))] {
            let mut s = long_source(400);
            s.horizon = horizon;
            let mut live = replica();
            live.config.on_loop_cap = 60;
            live.set_cursor_fold_budget(Duration::ZERO);
            live.advance(Frame(60), &mut s);
            let cursor = |live: &ReplicaImpl<MockWorld>| live.set_cursor.as_ref().map(|(at, _)| *at);
            assert_eq!(cursor(&live), Some(Frame(0)), "horizon {horizon:?}: a zero budget folds nothing");
            live.advance(Frame(90), &mut s);
            let tail = live.tail();
            assert!(tail > Frame(0), "horizon {horizon:?}: the tail moved past the cursor ({tail:?})");
            let at = cursor(&live);
            assert!(
                at.is_some_and(|at| at >= tail),
                "horizon {horizon:?}: the cursor kept up with the tail {tail:?}: {at:?}"
            );
            let mut v = live.state_vector(Frame(0)).expect("the first state");
            (0..tail.0).map(Frame).for_each(|f| v.fold_entries(f, s.entries_at(f).unwrap_or_default().iter()));
            assert_eq!(live.set_at(tail, &s), Some(v), "horizon {horizon:?}: the set at the tail");
            let held = live.hold_within(Frame(88), Some(Frame(88)), &s);
            assert!(matches!(held, HoldAt::Held(Frame(88), _, _)), "horizon {horizon:?}: {held:?}");
        }
    }

    /// (Row 2) The budget changes when a hold answers, never what: over a stepped span (30 frames an advance, the floor
    /// moving with it), `hold_within` at three grid frames per advance answers the same with the cursor's budget at
    /// zero as at the default, with and without a horizon, and most asks are held. Red before the catch-up.
    #[test]
    fn holds_answer_the_same_at_a_zero_cursor_budget_as_at_the_default() {
        for horizon in [None, Some(Frame(0))] {
            let mut s = long_source(1_200);
            s.horizon = horizon;
            let (mut idle, mut loaded) = (replica(), replica());
            idle.config.on_loop_cap = 60;
            loaded.config.on_loop_cap = 60;
            loaded.set_cursor_fold_budget(Duration::ZERO);
            let (mut asked, mut held) = (0, 0);
            for p in (30..=1_080).step_by(30) {
                idle.advance(Frame(p), &mut s);
                loaded.advance(Frame(p), &mut s);
                for back in [2, 30, 58] {
                    let Some(k) = p.checked_sub(back).map(|k| Frame(k / 8 * 8)) else { continue };
                    let (a, b) = (idle.hold_within(k, None, &s), loaded.hold_within(k, None, &s));
                    assert_eq!(b, a, "horizon {horizon:?}: the hold at {k:?} with the present at {p}");
                    asked += 1;
                    held += usize::from(matches!(a, HoldAt::Held(..)));
                }
            }
            assert!(held * 10 >= asked * 9, "horizon {horizon:?}: {held} of {asked} asks held");
        }
    }

    /// (Row 3) With no set cursor, a strict ask at or above the tail waits (`Pending`) instead of answering from a set
    /// that isn't there; below the tail it is ready. Once an advance starts the cursor again at the tail's state, the
    /// ask is taken again and held. Red before: a missing cursor read as ready.
    #[test]
    fn with_no_set_cursor_a_strict_ask_at_or_above_the_tail_waits_for_one() {
        let mut s = long_source(400);
        let mut live = replica().with_hold_thread(None);
        live.config.on_loop_cap = 60;
        for p in (30..=300u64).step_by(30) {
            s.horizon = Some(Frame(p.saturating_sub(90)));
            live.advance(Frame(p), &mut s);
        }
        let tail = live.tail();
        assert!(tail > Frame(0), "a tail above 0: {tail:?}");
        (live.set_cursor, live.set_marks) = (None, BTreeMap::new());
        assert!(!live.set_ready(tail), "no cursor at the tail is not ready");
        assert!(live.set_ready(Frame(tail.0 - 1)), "below the tail is ready");
        assert_eq!(live.hold_at_async(Frame(288), None, &s), HoldAt::Pending);
        live.advance(Frame(302), &mut s);
        assert!(live.set_cursor.is_some(), "the cursor started again at the tail");
        let mut p = 302;
        while !live.set_ready(Frame(288)) && p < 340 {
            p += 2;
            live.advance(Frame(p), &mut s);
        }
        let cursor = live.set_cursor.as_ref().map(|(at, _)| *at);
        assert!(live.set_ready(Frame(288)), "the cursor passed the ask: {cursor:?}, tail {:?}", live.tail());
        let (f, _, _) = wait_hold(&mut live, &s).expect("the ask held once the cursor passed it");
        assert_eq!(f, Frame(288));
    }

    /// (Row 4, @engine-architect's condition on row 3) With no cursor and no state kept at the tail (no horizon: the
    /// tail is the floor, 24, where the ring keeps no key), the cursor can't restart there, so a strict ask doesn't
    /// wait on it: `set_ready` at the tail is true and the ask is taken at once (fail fast, as before the fix). Red with a missing cursor read as never ready.
    #[test]
    fn with_no_set_cursor_and_no_state_at_the_tail_a_strict_ask_answers_at_once() {
        let mut s = long_source(400);
        s.horizon = None;
        let mut live = replica().with_hold_thread(None);
        live.config.on_loop_cap = 60;
        live.advance(Frame(60), &mut s);
        live.advance(Frame(90), &mut s);
        let tail = live.tail();
        assert!(tail > Frame(0) && !live.state_kept(tail), "no state kept at the tail {tail:?}");
        (live.set_cursor, live.set_marks) = (None, BTreeMap::new());
        assert!(live.set_ready(tail), "no cursor can restart at the tail: ready (fail fast)");
        let _ = live.hold_at_async(Frame(88), None, &s);
        assert!(live.hold_wait.is_none(), "the ask doesn't wait for the cursor");
    }

    /// [`replica`] as a session runs it, its floor 40 frames back, with each signature frame's root taken off the step: on
    /// a thread, or, `inline`, where its job starts.
    fn off_step(inline: bool) -> ReplicaImpl<MockWorld> {
        let r = session_like().with_sig_check(true);
        if inline { r.with_sig_thread_inline() } else { r.with_sig_thread(None) }
    }

    /// [`off_step`]'s twin, which takes each in the step.
    fn session_like() -> ReplicaImpl<MockWorld> {
        let mut r = replica();
        r.config.on_loop_cap = 40;
        r.config.skip_unsigned_roots = true;
        r
    }

    /// Steps `r` a frame at a time to `to`, signing what is due; with `finish`, each job ends in the frame it starts in.
    fn sign_to(
        r: &mut ReplicaImpl<MockWorld>,
        s: &mut Source,
        to: u64,
        finish: bool,
    ) -> BTreeMap<u64, pe_seams::SigPoint> {
        let mut signed = BTreeMap::new();
        for p in r.frame.0 + 1..=to {
            r.advance(Frame(p), s);
            if finish {
                r.finish_sig_roots();
            }
            signed.extend(Replica::sig_points_due(r, None, 10, s).into_iter().map(|q| (q.frame.0, q)));
        }
        signed
    }

    /// A signature root's thread that panics costs its own frame alone (@design-reviewer): the record goes, counted, with
    /// a fault, and the next frame gets a new thread and is signed with the root the step takes. Red where a record
    /// waits for a thread that ended: no later frame is signed either.
    #[test]
    fn a_signature_root_s_thread_that_panics_costs_its_own_frame_alone() {
        let (mut s, mut r, mut twin) = (long_source(1_000), off_step(false), session_like());
        let n = r.sig_interval();
        let mut want = sign_to(&mut twin, &mut s, 4 * n, false);
        r.sig_roots.fault = Some(sig_thread::Fault::Panic);
        let first = sign_to(&mut r, &mut s, n + 60, true);
        assert!(first.is_empty(), "{first:?}");
        assert_eq!((r.sig_counts().dropped, r.faults()), (1, 1), "its frame, and a fault");
        r.sig_roots.fault = None;
        let rest = sign_to(&mut r, &mut s, 4 * n, true);
        assert!(want.remove(&n).is_some() && rest.len() == 2, "{rest:?}");
        assert_eq!(rest, want, "the frames after it");
        assert_eq!((r.sig_counts().dropped, r.faults()), (1, 1));
    }

    /// A machine whose signature roots take longer than the time between signature frames holds two kept states at most,
    /// the running job's and one that waits, and never takes a root in the step for them. Of the frames it falls behind
    /// on it keeps the tenth, so two such machines still sign frames in common. Once it can, it signs on. Red with every
    /// frame queued, and with the newest always the one that waits.
    #[test]
    fn a_machine_too_slow_for_its_signature_roots_leaves_frames_out_and_keeps_the_tenth() {
        let (mut s, mut r) = (long_source(4_000), off_step(false));
        let n = r.sig_interval();
        let go = Arc::new(AtomicBool::new(false));
        r.sig_roots.fault = Some(sig_thread::Fault::Wait(go.clone()));
        for p in 1..=25 * n + 60 {
            r.advance(Frame(p), &mut s);
            assert!(Replica::sig_points_due(&mut r, None, 10, &s).is_empty(), "nothing is signed at {p}");
            assert!(r.sig_heads.values().filter(|x| x.under_way()).count() <= 2, "two jobs at most, at {p}");
        }
        assert_eq!((r.sig_counts().dropped, r.faults()), (23, 0), "the frames left out are counted, not faults");
        assert!(!r.live.keys().any(|f| f.0.is_multiple_of(n) && f.0 > 0), "none was rooted in the step");
        go.store(true, Ordering::Release);
        r.finish_sig_roots();
        let mut signed: BTreeMap<_, _> =
            Replica::sig_points_due(&mut r, None, 10, &s).into_iter().map(|q| (q.frame.0, q)).collect();
        signed.extend(sign_to(&mut r, &mut s, 27 * n, true));
        assert_eq!(signed.keys().copied().collect::<Vec<_>>(), [n, 10 * n, 26 * n]);
        let want = sign_to(&mut session_like(), &mut s, 27 * n, false);
        assert!(signed.iter().all(|(f, q)| want.get(f) == Some(q)), "with the roots the step takes");
    }

    /// A job that waits for a record a swap has since made anew gives up its place: the next signature frame waits, and is
    /// signed, though the old one was a tenth. Red where it still counts: the next frame is left out for a root nothing
    /// uses.
    #[test]
    fn a_waiting_signature_root_whose_record_was_replaced_gives_up_its_place() {
        let (mut s, mut r) = (long_source(2_000), off_step(false));
        let n = r.sig_interval();
        let go = Arc::new(AtomicBool::new(false));
        r.sig_roots.fault = Some(sig_thread::Fault::Wait(go.clone()));
        sign_to(&mut r, &mut s, 10 * n + 60, false);
        let record = r.sig_heads.get_mut(&Frame(10 * n)).expect("the tenth waits");
        assert!(record.under_way());
        (record.job, record.root) = (None, Some(Hash([1; 32])));
        let dropped = r.sig_counts().dropped;
        sign_to(&mut r, &mut s, 11 * n + 60, false);
        assert!(r.sig_heads.get(&Frame(11 * n)).is_some_and(SigState::under_way), "the next one waits");
        assert_eq!(r.sig_counts().dropped, dropped);
        go.store(true, Ordering::Release);
        let signed = sign_to(&mut r, &mut s, 11 * n + 70, true);
        assert_eq!(signed.get(&(11 * n)), sign_to(&mut session_like(), &mut s, 11 * n + 60, false).get(&(11 * n)));
    }

    /// One advance that catches up ten seconds hands over every signature frame it passed at once (@design-reviewer). On
    /// a thread the first and the newest are signed and those between are left out, counted; taken where the job starts,
    /// all are. Each with the root the step takes.
    #[test]
    fn a_stall_caught_up_in_one_advance_hands_over_all_its_signature_frames() {
        let n = replica().sig_interval();
        let to = 5 * n + 60;
        let mut s = long_source(1_000);
        let want = sign_to(&mut session_like(), &mut s, to, false);
        assert_eq!(want.len(), 5);
        for (inline, frames) in [(false, vec![n, 5 * n]), (true, (1..=5).map(|i| i * n).collect())] {
            let mut r = off_step(inline);
            r.advance(Frame(to), &mut s);
            r.finish_sig_roots();
            let signed = Replica::sig_points_due(&mut r, None, 10, &s);
            assert_eq!(signed.iter().map(|q| q.frame.0).collect::<Vec<_>>(), frames, "inline: {inline}");
            assert!(signed.iter().all(|q| want.get(&q.frame.0) == Some(q)), "inline: {inline}");
            assert_eq!((r.sig_counts().dropped, r.faults()), (5 - frames.len() as u64, 0), "inline: {inline}");
        }
    }

    /// A signature root ends after a swap brought a late entry in below its frame: the swap recorded the frame anew, with
    /// its copy's root, so the result goes unused. Red where a result goes by its frame alone: the root without the
    /// entry is signed under the heads that name it.
    #[test]
    fn a_signature_root_that_ends_after_a_swap_replaced_its_record_goes_unused() {
        let mut s = long_source(1_000);
        let mut r = off_step(false).with_reruns().with_swaps(15);
        let n = r.sig_interval();
        let go = Arc::new(AtomicBool::new(false));
        r.sig_roots.fault = Some(sig_thread::Fault::Wait(go.clone()));
        sign_to(&mut r, &mut s, n + 60, false);
        assert!(r.sig_heads[&Frame(n)].under_way(), "its job runs");
        late_ball(&mut s, &mut EntryBuilder::new(&TestKeys::new(7, 2), 1), 0, n - 20);
        while r.reruns().swaps == 0 {
            r.advance(Frame(r.frame.0 + 1), &mut s);
            assert!(r.frame.0 < 2 * n, "the swap comes: {:?}", r.reruns());
        }
        let after = r.sig_heads[&Frame(n)].root.expect("the copy's root");
        go.store(true, Ordering::Release);
        r.finish_sig_roots();
        assert_eq!(r.sig_heads[&Frame(n)].root, Some(after), "the old job's result goes unused");
        let signed = sign_to(&mut r, &mut s, 2 * n + 60, true);
        let want = sign_to(&mut session_like(), &mut s, 2 * n + 60, false);
        assert!(signed.len() == 2 && signed == want, "{signed:?}, {want:?}");
        assert_eq!(r.faults(), 0);
    }

    /// (Regions, step 3d) What this machine can state is of just the frames it gave out as signed, each with the part of the
    /// very state whose root that is, whether a thread, the step or a re-run's copy took it. With a late entry on its way
    /// nothing above it can be stated; once it is in, those frames come back with their new roots. Red with the late entry
    /// left out of it, and with a swap that takes no parts along.
    #[test]
    fn what_can_be_stated_of_a_frame_goes_with_its_root() {
        for inline in [true, false] {
            let mut s = long_source(2_000);
            s.horizon = Some(Frame(5_000));
            let mut r = off_step(inline).with_reruns().with_swaps(15);
            let n = r.sig_interval();
            (r.world, r.config.state_every) = (r.world.clone().with_parts(), n / 2);
            // Rounded up to a frame of which a root is taken.
            let often = r.sig_interval();
            assert!((n / 2..n).contains(&often), "more often than a whole world is signed: {often} of {n}");
            r.config.state_every = n;
            let held = |r: &ReplicaImpl<MockWorld>| {
                let held = Replica::parts_held(r);
                for (f, root) in &held {
                    let (digest, part) = Replica::part_at(r, *f).expect("held");
                    assert_eq!((part.common(), digest), (*root, r.sig_heads[f].digest), "at {f:?}, inline: {inline}");
                }
                held.into_iter().map(|(f, root)| (f.0, root)).collect::<BTreeMap<_, _>>()
            };
            let roots = |signed: &BTreeMap<u64, pe_seams::SigPoint>| {
                signed.iter().map(|(f, q)| (*f, q.root)).collect::<BTreeMap<_, _>>()
            };
            let before = roots(&sign_to(&mut r, &mut s, 3 * n + 60, true));
            assert_eq!((before.len(), held(&r)), (3, before.clone()), "inline: {inline}");

            late_ball(&mut s, &mut EntryBuilder::new(&TestKeys::new(7, 2), 1), 0, 2 * n - 20);
            while r.reruns().swaps == 0 {
                r.advance(Frame(r.frame.0 + 1), &mut s);
                if r.reruns().swaps == 0 {
                    assert_eq!(held(&r).into_keys().collect::<Vec<_>>(), [n], "at {}", r.frame.0);
                }
                assert!(r.frame.0 < 5 * n, "the swap comes: {:?}", r.reruns());
            }
            // As the driver asks: what is settled and has changed is signed again.
            while r.frame.0 < 6 * n + 60 {
                r.advance(Frame(r.frame.0 + 1), &mut s);
                r.finish_sig_roots();
                let _ = Replica::sig_points_due(&mut r, s.horizon, 10, &s);
            }
            let want = roots(&sign_to(&mut session_like(), &mut s, 6 * n + 60, false));
            assert_eq!(held(&r), want, "inline: {inline}");
            assert!(before[&n] == want[&n] && before[&(2 * n)] != want[&(2 * n)]);
        }
    }

    /// The floor passes a signature frame a preview reaches: no job takes its root. Once the preview has ended, one does,
    /// from the state kept there, unless a preview wrote that state: then the record goes. Red with a job made under the
    /// preview, or from its state.
    #[test]
    fn no_signature_root_is_taken_of_a_state_a_preview_reaches() {
        let mut s = long_source(1_000);
        let n = replica().sig_interval();
        let want = sign_to(&mut session_like(), &mut s, n + 60, false);
        for written in [false, true] {
            let mut r = off_step(true);
            r.config.on_loop_cap = u64::MAX;
            r.advance(Frame(n + 16), &mut s);
            r.set_from = Some(Frame(n - 4));
            r.move_floor_to(Frame(n));
            let record = &r.sig_heads[&Frame(n)];
            assert_eq!((record.root, record.job, r.sig_counts().dropped), (None, None, 0), "no job under the preview");
            r.set_from = None;
            r.ring.get_mut(Frame(n)).expect("the state at the floor").set = written;
            r.move_floor_to(Frame(n + 8));
            let signed = Replica::sig_points_due(&mut r, None, 10, &s);
            assert_eq!(signed, if written { vec![] } else { vec![want[&n]] });
            assert_eq!(r.sig_counts().dropped, u64::from(written));
        }
    }

    /// Closing the world while a signature root is taken ends its thread: none outlives the replica.
    #[test]
    fn closing_the_world_ends_a_running_signature_root() {
        let (mut s, mut r) = (long_source(1_000), off_step(false));
        let n = r.sig_interval();
        let never = Arc::new(AtomicBool::new(false));
        r.sig_roots.fault = Some(sig_thread::Fault::Wait(never.clone()));
        sign_to(&mut r, &mut s, 2 * n + 60, false);
        assert_eq!(r.sig_heads.values().filter(|x| x.under_way()).count(), 2, "one runs and one waits");
        let reaper = r.reaper();
        drop(r);
        assert_eq!((reaper.held(), Arc::strong_count(&never)), (0, 1), "both jobs are gone");
    }

    /// Ball spawns every 100 frames to `to`.
    fn long_source(to: u64) -> Source {
        let keys = TestKeys::new(7, 1);
        let mut a = EntryBuilder::new(&keys, 0);
        let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
        for (n, f) in (50..to).step_by(100).enumerate() {
            let ball = MockOp::Spawn {
                id: ObjectId::from_u128(1000 + n as u128),
                kind: BodyKind::Dynamic,
                shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
                pos: [n as f64 * 0.01, 2.0, 0.0],
            };
            s.entries.entry(Frame(f)).or_default().push(a.next(Class::Edit, Frame(f), Bytes::from(encode(&[ball]))));
        }
        s
    }

    /// M2 F6 E (@engine-architect's ruling on the donor's tick, row 2, strict): after a change about 11,000 frames deep
    /// (row 5's 180 s shape: the marks above it dropped, as a change there drops them), an ask at 11,000 folds nothing
    /// on its tick and answers `Pending`; no advance folds more than the cap (150 frames) for the cursor, nor more than
    /// a short fold per `set_at` when the ask is taken again; and once the cursor has passed it the ask answers the
    /// state an inline hold gives. Red before: the ask folded about 11,000 frames on the donor's tick.
    #[test]
    fn after_a_deep_change_a_donor_s_ask_waits_for_the_set_cursor_and_no_tick_folds_past_the_cap() {
        let mut s = long_source(11_300);
        let mut live = replica().with_hold_thread(None);
        live.config.on_loop_cap = 60;
        let mut inline = replica();
        inline.config.on_loop_cap = 60;
        for p in (50..=11_100).step_by(50) {
            live.advance(Frame(p), &mut s);
            inline.advance(Frame(p), &mut s);
        }
        assert!(live.set_ready(Frame(11_100)), "the cursor follows the live line");
        live.drop_set_marks_above(Frame(100));
        let (folded, _) = live.set_fold_counts();
        let started = std::time::Instant::now();
        assert_eq!(live.hold_at_async(Frame(11_000), None, &s), HoldAt::Pending);
        let ask_ms = started.elapsed().as_secs_f64() * 1e3;
        assert_eq!(live.set_fold_counts().0, folded, "nothing folded on the ask's tick");
        let mut present = 11_100;
        let (mut ticks, mut worst_cursor, mut worst_set) = (0, 0, 0);
        let got = loop {
            present += 2;
            let (set0, cur0) = live.set_fold_counts();
            live.advance(Frame(present), &mut s);
            let (set1, cur1) = live.set_fold_counts();
            (worst_cursor, worst_set) = (worst_cursor.max(cur1 - cur0), worst_set.max(set1 - set0));
            ticks += 1;
            if let Some(done) = live.hold_done() {
                break match done {
                    HoldAt::Held(f, root, heads) => Some((f, root, heads)),
                    _ => None,
                };
            }
            assert!(ticks < 2000, "never answered");
        };
        eprintln!(
            "deep change: ask {ask_ms:.2} ms, answered after {ticks} advances, cursor <= {worst_cursor} frames/advance, \
             set_at <= {worst_set} frames/advance"
        );
        assert!(worst_cursor <= SET_FOLD_FRAMES, "the cursor's cap: {worst_cursor}");
        assert!(worst_set < 8 * SET_MARK_EVERY, "short folds only: {worst_set}");
        assert!(ticks > (11_000 - 100) / SET_FOLD_FRAMES, "it waited for the cursor: {ticks}");
        let (f, root, heads) = got.expect("the state");
        inline.advance(Frame(present), &mut s);
        assert_eq!(inline.hold_within(Frame(11_000), None, &s), HoldAt::Held(f, root, heads), "the inline answer");
    }

    /// M2 F6 E (row 5's 180 s profile): a donor whose source keeps the ask's frames on disk only (below `kept_from`)
    /// still re-steps near the ask on its hold thread, and serves the state an all-in-memory donor serves, not the
    /// kept state below it. Red before: the job's makings read the set's entries from memory only, so none could
    /// start and the ask fell to the newest kept state below it, inline.
    #[test]
    fn a_far_ask_below_what_the_source_keeps_in_memory_re_steps_from_the_spill() {
        let mut s = source();
        s.horizon = Some(Frame(0));
        let mut inline = replica();
        inline.config.on_loop_cap = 60;
        inline.advance(Frame(700), &mut s);
        let want = inline.hold_at(Frame(96), &s).expect("the state at 96");
        let mut live = threaded_donor(&mut s);
        s.kept = Frame(300);
        assert_eq!(live.hold_at_async(Frame(96), None, &s), HoldAt::Pending, "the re-step runs on its thread");
        assert_eq!(wait_hold(&mut live, &s), Some(want), "the near-ask state, from the spill");
    }

    /// M2 F6 E (row 5's 180 s profile, `settle_at` 4-7 ms a tick): when h jumps across more recorded frames than an
    /// advance settles ([`SETTLE_FRAMES`], twice an advance), the view's final frame waits at the first frame left and
    /// climbs over the next advances, never back, to h; an entry the source no longer holds is told Dropped in a view
    /// whose final frame had not passed its frame before. Red without the hold: the final frame jumps to h at once,
    /// ahead of the records still to settle.
    #[test]
    fn a_jump_of_h_settles_over_advances_and_the_final_frame_waits_for_the_records() {
        let mut s = long_source(0);
        let keys = TestKeys::new(7, 1);
        let mut a = EntryBuilder::new(&keys, 0);
        for (n, f) in (10..11_000).step_by(40).enumerate() {
            let ball = MockOp::Spawn {
                id: ObjectId::from_u128(5000 + n as u128),
                kind: BodyKind::Dynamic,
                shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
                pos: [n as f64 * 0.01, 2.0, 0.0],
            };
            s.entries.entry(Frame(f)).or_default().push(a.next(Class::Edit, Frame(f), Bytes::from(encode(&[ball]))));
        }
        let mut live = replica();
        live.config.on_loop_cap = 60;
        for p in (100..=11_000).step_by(100) {
            live.advance(Frame(p), &mut s);
        }
        let gone = s.entries.get_mut(&Frame(9_010)).and_then(Vec::pop).expect("an entry at 9010");
        s.horizon = Some(Frame(10_990));
        let (mut shown, mut told_at) = (Vec::new(), None);
        for p in 11_001..=11_006 {
            let before = live.view().final_frame;
            live.advance(Frame(p), &mut s);
            let view = live.view();
            if view.changes.iter().any(|r| r.entry == gone.id() && matches!(r.outcome, Outcome::Dropped { .. })) {
                told_at = Some(before);
            }
            shown.push(view.final_frame.expect("an h"));
        }
        assert!(shown[0] < Frame(10_990), "the first advance settles part of the jump: {shown:?}");
        assert!(shown.windows(2).all(|w| w[0] <= w[1]), "never back: {shown:?}");
        assert_eq!(shown.last(), Some(&Frame(10_990)), "h within a few advances: {shown:?}");
        let told_at = told_at.expect("the entry the source dropped is told");
        assert!(told_at.is_none_or(|f| f <= Frame(9_010)), "told before the final frame passed it: {told_at:?}");
    }

    /// (M3 A8 1f; the 30-minute absence) As above, with a source that lets go of its log on disk below what it is told is
    /// still read, after each advance: the frames still to settle stay, so none is asked for in vain, and an entry the source
    /// dropped is told of. Red with only a re-run's frames told: the tail jumps with h, the log goes, and nothing is told.
    #[test]
    fn a_jump_of_h_keeps_the_log_for_the_records_still_to_settle() {
        let mut s = long_source(0);
        let keys = TestKeys::new(7, 1);
        let mut a = EntryBuilder::new(&keys, 0);
        for (n, f) in (10..11_000).step_by(40).enumerate() {
            let ball = MockOp::Spawn {
                id: ObjectId::from_u128(5000 + n as u128),
                kind: BodyKind::Dynamic,
                shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
                pos: [n as f64 * 0.01, 2.0, 0.0],
            };
            s.entries.entry(Frame(f)).or_default().push(a.next(Class::Edit, Frame(f), Bytes::from(encode(&[ball]))));
        }
        let mut live = replica();
        live.config.on_loop_cap = 60;
        for p in (100..=11_000).step_by(100) {
            live.advance(Frame(p), &mut s);
        }
        assert_eq!(s.told.1, None, "nothing is read below the tail while h stands");
        let gone = s.entries.get_mut(&Frame(9_010)).and_then(Vec::pop).expect("an entry at 9010");
        (s.horizon, s.kept) = (Some(Frame(10_990)), Frame(10_900));
        let (mut told, mut tails) = (false, Vec::new());
        for p in 11_001..=11_006 {
            live.advance(Frame(p), &mut s);
            tails.push(s.told.0.expect("a tail"));
            s.log = s.told.1.into_iter().chain(s.told.0).min().expect("a tail").min(s.kept);
            let dropped = |r: &StepRecord| r.entry == gone.id() && matches!(r.outcome, Outcome::Dropped { .. });
            told |= live.view().changes.iter().any(dropped);
        }
        assert!(tails[0] > Frame(9_010), "the row needs the tail to pass the entry at once: {tails:?}");
        assert_eq!(s.misses.get(), 0, "asked for frames the log let go of");
        assert!(told, "the entry the source dropped is told of");
        assert_eq!(s.told.1, None, "all settled: nothing is read below the tail any more");
    }

    /// M2 F6 E (row 5's 180 s profile, the set cursor 2 ms a tick in a drain): while the live line lacks a late entry,
    /// the cursor folds no frame above it (no hold is served there until its swap), so a deep change on every tick costs
    /// it nothing.
    #[test]
    fn the_set_cursor_folds_nothing_above_a_late_entry_the_live_line_lacks() {
        let mut s = long_source(3_000);
        let mut live = replica().with_reruns();
        live.config.on_loop_cap = 60;
        for p in (10..=2_000).step_by(10) {
            live.advance(Frame(p), &mut s);
        }
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let ball = MockOp::Spawn {
            id: ObjectId::from_u128(77),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [7.0, 2.0, 0.0],
        };
        s.entries.entry(Frame(500)).or_default().push(b.next(Class::Edit, Frame(500), Bytes::from(encode(&[ball]))));
        s.changed = Some(Frame(500));
        live.advance(Frame(2_002), &mut s);
        let low = live.late_low().expect("the live line lacks it");
        assert!(low <= Frame(500));
        let (_, folded) = live.set_fold_counts();
        for p in (2_004..=2_100).step_by(2) {
            live.advance(Frame(p), &mut s);
        }
        let cursor = live.set_cursor.as_ref().map(|(at, _)| *at);
        assert!(cursor.is_some_and(|at| at <= low), "not above the late entry: {cursor:?} vs {low:?}");
        assert!(live.set_fold_counts().1 - folded <= low.0, "folded only below it");
    }

    /// M2 F6 E (row 5's 180 s profile): a re-run fed from the source's disk log reads at most
    /// [`RERUN_FEED_SPILLED`] frames there per advance, and still swaps in, with the live line then the one a replica
    /// that had the late entry in time steps. Red without the budget: 120 frames read back on one tick.
    #[test]
    fn a_re_run_fed_from_the_disk_log_reads_a_bounded_number_of_frames_a_tick() {
        let mut s = long_source(3_000);
        let mut live = replica().with_reruns().with_swaps(15);
        live.config.on_loop_cap = 60;
        for p in (10..=2_000).step_by(10) {
            live.advance(Frame(p), &mut s);
        }
        s.kept = Frame(1_900);
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let ball = MockOp::Spawn {
            id: ObjectId::from_u128(77),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [7.0, 2.0, 0.0],
        };
        s.entries.entry(Frame(500)).or_default().push(b.next(Class::Edit, Frame(500), Bytes::from(encode(&[ball]))));
        s.changed = Some(Frame(500));
        let mut present = 2_000;
        let mut worst = 0;
        while live.reruns().swaps == 0 {
            present += 2;
            let (fed, running) = (live.rerun_fed, live.rerun.is_some());
            live.advance(Frame(present), &mut s);
            // A running job's feed, below what the source keeps in memory (its start reads its base apart).
            if running && live.rerun.is_some() && live.rerun_fed > fed && live.rerun_fed <= Frame(1_900) {
                worst = worst.max(live.rerun_fed.0 - fed.0);
            }
            assert!(present < 6_000, "the job swaps in: {:?}", live.reruns());
        }
        assert!(worst > 0 && worst <= RERUN_FEED_SPILLED, "spilled frames fed per advance: {worst}");
        let mut all = long_source(3_000);
        all.entries = s.entries.clone();
        let mut full = replica();
        full.advance(Frame(present), &mut all);
        let g = Frame((present - 100) / 8 * 8);
        assert_eq!(live.grid_root(g), full.grid_root(g), "the line with the late entry at {g:?}");
    }

    /// M2 F6 E (row 5's 45 s profile: a founder re-stepped 60-65 frames a tick through a drain): a change below the
    /// floor whose report brings no entry at or above it leaves the live line where it is (its job brings the change
    /// in); one that also brings an entry above the floor rolls back, as before. After the job's swap the live line is
    /// the one that had both on time. Red without the check: every such report rolled the live line back to the floor.
    #[test]
    fn a_change_below_the_floor_rolls_the_live_line_back_only_if_entries_above_it_changed() {
        let mut s = long_source(3_000);
        let mut live = replica().with_reruns().with_swaps(15);
        live.config.on_loop_cap = 60;
        for p in (10..=2_000).step_by(10) {
            live.advance(Frame(p), &mut s);
        }
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let mut spawn = |n: u128, f: u64| {
            let ball = MockOp::Spawn {
                id: ObjectId::from_u128(n),
                kind: BodyKind::Dynamic,
                shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
                pos: [n as f64 * 0.1, 2.0, 0.0],
            };
            b.next(Class::Edit, Frame(f), Bytes::from(encode(&[ball])))
        };
        let (deep, above) = (spawn(71, 500), spawn(72, 1_990));
        s.entries.entry(Frame(500)).or_default().push(deep);
        s.changed = Some(Frame(500));
        let out = live.advance(Frame(2_002), &mut s);
        assert_eq!(out.rolled_back_to, None, "nothing above the floor changed: {out:?}");
        s.entries.entry(Frame(1_990)).or_default().push(above);
        s.changed = Some(Frame(510));
        let out = live.advance(Frame(2_004), &mut s);
        assert!(out.rolled_back_to.is_some_and(|k| k <= Frame(1_990)), "an entry above the floor: {out:?}");
        let mut present = 2_004;
        while live.reruns().swaps == 0 && present < 4_000 {
            present += 2;
            live.advance(Frame(present), &mut s);
        }
        let mut full = replica();
        full.advance(live.frame(), &mut s);
        assert_eq!(live.vector(), full.vector(), "both on the live line after the swap, at {:?}", live.frame());
    }

    /// (Case 45, `l45-1107d`) A newcomer's world is of long ago, and what was done since then comes bit by bit, more slowly than it can be stepped again. It is stepped once, and is as if
    /// all of it had been there. Red without waiting: it went on ahead, and began again for what came behind it. If nothing comes any more, though somebody still seems to owe something,
    /// it goes on after five seconds. Red with no end to the waiting.
    #[test]
    fn a_newcomer_steps_again_only_as_far_as_the_others_actions_are_here() {
        let keys = TestKeys::new(7, 1);
        let mut a = EntryBuilder::new(&keys, 0);
        let mut done: Vec<SignedEntry> = Vec::new();
        for (n, f) in (10..880u64).step_by(20).enumerate() {
            let ball = MockOp::Spawn {
                id: ObjectId::from_u128(10 + n as u128),
                kind: BodyKind::Dynamic,
                shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
                pos: [n as f64, 2.0, 0.0],
            };
            done.push(a.next(Class::Edit, Frame(f), Bytes::from(encode(&[ball]))));
        }
        // Up to where what they did comes at all, and how long it takes at least until it is in.
        for (comes, least) in [(1_000, 0), (400, 300)] {
            let mut s = Source { horizon: Some(Frame(0)), ..Source::default() };
            let mut live = replica().with_reruns().with_swaps(15);
            live.config.on_loop_cap = 60;
            for p in (10..=1_000).step_by(10) {
                live.advance(Frame(p), &mut s);
            }
            live.loads = Some(Loads::default());
            live.advance(Frame(1_000), &mut s);
            let upto = live.loads.and_then(|l| l.upto);
            assert_eq!(upto, Some(Frame(1_000 - 60 * LOADS_BUT_S)), "known before anything comes late");
            let (mut present, mut here) = (1_000_u64, 0_u64);
            while here < comes || live.reruns().swaps == 0 || live.late_low().is_some() {
                (present, here) = (present + 2, (here + 4).min(comes));
                for e in done.iter().filter(|e| (here.saturating_sub(4)..here).contains(&e.entry.stamp.0)) {
                    let of = s.entries.entry(e.entry.stamp).or_default();
                    if !of.contains(e) {
                        of.push(e.clone());
                        s.changed = Some(e.entry.stamp);
                    }
                }
                s.horizon = Some(Frame(here));
                live.advance(Frame(present), &mut s);
                assert!(present < 6_000, "it never comes in: {:?}", live.reruns());
            }
            let all_here = 1_000 + comes / 2;
            println!("here up to {comes} at {all_here}, in at {present}: {:?}", live.reruns());
            assert_eq!(live.reruns().swaps, 1, "stepped again for nothing, up to {comes}");
            assert_eq!(live.reruns().catchup_stalls, 0, "waiting counts as too slow, up to {comes}");
            assert!(present > all_here + least, "up to {comes}: in at {present}");
            let mut full = replica();
            full.advance(live.frame(), &mut s);
            assert_eq!(live.vector(), full.vector(), "up to {comes}");
            let g = Frame((present - 100) / 8 * 8);
            assert_eq!(live.grid_root(g), full.grid_root(g), "up to {comes}, at {g:?}");
        }
    }

    /// M2 F6 E (design-reviewer's M1 on the hold path): an ask that waited for the set cursor (`Pending`), whose image
    /// bound then fell below its `at_least` (a late entry the live line lacks arrived, below the ask), answers
    /// `NotYet` through `hold_done`, never `Nothing`: the joiner asks again rather than dropping the donor. Red before:
    /// `poll_hold` stored `NotYet` as "held nothing". An ask already below its `at_least` answers `NotYet` at once,
    /// before any wait for the cursor. (S1, @engine-architect) A pending late re-run is a transient term, so it stays
    /// `NotYet`, never `HoldAt::Lacking`.
    #[test]
    fn a_waiting_ask_whose_bound_falls_below_at_least_answers_not_yet() {
        let mut s = long_source(11_300);
        let mut live = replica().with_reruns().with_swaps(15).with_hold_thread(None);
        live.config.on_loop_cap = 60;
        for p in (50..=11_100).step_by(50) {
            live.advance(Frame(p), &mut s);
        }
        let at_least = Frame(10_960);
        live.drop_set_marks_above(Frame(10_800));
        assert_eq!(live.hold_at_async(Frame(11_000), Some(at_least), &s), HoldAt::Pending, "the cursor is behind");
        let keys = TestKeys::new(7, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let ball = MockOp::Spawn {
            id: ObjectId::from_u128(91),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [9.1, 2.0, 0.0],
        };
        s.entries.entry(Frame(10_950)).or_default().push(b.next(
            Class::Edit,
            Frame(10_950),
            Bytes::from(encode(&[ball])),
        ));
        s.changed = Some(Frame(10_950));
        let mut present = 11_100;
        let answer = loop {
            present += 2;
            live.advance(Frame(present), &mut s);
            if let Some(answer) = live.hold_done() {
                break answer;
            }
            assert!(present < 11_400, "the ask was answered");
        };
        assert!(live.late_low().is_some_and(|l| l <= Frame(10_950)), "the late entry still waits for its swap");
        assert!(matches!(answer, HoldAt::NotYet { .. }), "NotYet, not Nothing: {answer:?}");
        // Already below its `at_least`, with the cursor behind again: NotYet at once, no wait.
        live.drop_set_marks_above(Frame(10_800));
        assert!(matches!(live.hold_at_async(Frame(11_000), Some(Frame(11_200)), &s), HoldAt::NotYet { .. }));
    }

    /// Seen as a player joined again while the others merged: right after its re-run a donor keeps states from about a second
    /// back only, and an ask is about that old. It answered `Nothing`, a final refusal, though the next ask fitted, and the
    /// joiner fetched its history from the start instead, for minutes. An ask too old by a slot or more still gets that, and
    /// one that takes any state is never told to wait. Red without the look at the tail: `Nothing`.
    #[test]
    fn an_ask_just_older_than_what_a_swap_left_is_not_yet_and_fits_when_it_says() {
        let mut s = long_source(4_000);
        let mut live = replica().with_reruns().with_swaps(15);
        live.config.on_loop_cap = 60;
        let mut p = 2_000;
        for p in (50..=p).step_by(50) {
            live.advance(Frame(p), &mut s);
        }
        let keys = TestKeys::new(7, 2);
        let ball = MockOp::Spawn {
            id: ObjectId::from_u128(91),
            kind: BodyKind::Dynamic,
            shape: ShapeRow::Sphere { center: [0.0; 3], radius: 0.25 },
            pos: [9.1, 2.0, 0.0],
        };
        let late = EntryBuilder::new(&keys, 1).next(Class::Edit, Frame(300), Bytes::from(encode(&[ball])));
        s.entries.entry(Frame(300)).or_default().push(late);
        s.changed = Some(Frame(300));
        let least = Some(Frame(400));
        let ask = |live: &mut ReplicaImpl<MockWorld>, p: u64, s: &Source| live.hold_within(Frame(p - 80), least, s);
        // The re-run runs, and swaps in; what was settled then reaches the present at once. Its older states go as the ring
        // lets the first one go after that, some frames later: asked before, it still has one.
        let (first, wait) = loop {
            p += 1;
            live.advance(Frame(p), &mut s);
            let runs = live.rerun_status();
            if runs.job.is_none() && !live.rerun_late {
                s.horizon = Some(Frame(p - 16));
            }
            let swapped = s.horizon > Some(Frame(300)) && !runs.under_way;
            if swapped && live.tail() > Frame(p - 80) {
                match ask(&mut live, p, &s) {
                    HoldAt::NotYet { retry_after_frames } => break (p, retry_after_frames),
                    other => panic!("at {p}, its oldest state {:?}: {other:?}", live.tail()),
                }
            }
            assert!(p < 3_000, "its oldest state {:?} never lay above an ask: {runs:?}", live.tail());
        };
        assert!(live.late_low().is_none(), "no re-run is what it waits for");
        let any = live.hold_within(Frame(first - 80), None, &s);
        assert!(!matches!(any, HoldAt::NotYet { .. }), "one that takes any state waits for none: {any:?}");
        let slot = live.config.kept.every;
        let old = Frame(live.tail().0 - slot);
        assert_eq!(live.hold_within(old, least, &s), HoldAt::Nothing, "too old by a slot");
        assert!(wait > 0 && wait < 60, "a moment: {wait}");
        for n in 1..=wait {
            p = first + n;
            live.advance(Frame(p), &mut s);
            s.horizon = Some(Frame(p - 16));
        }
        let answer = ask(&mut live, p, &s);
        assert!(matches!(answer, HoldAt::Held(f, ..) if f >= Frame(p - 88)), "{wait} frames later: {answer:?}");
        println!("asked at {first} for {}, told to wait {wait} frames, then {answer:?}", first - 80);
    }

    /// S1 (the no-keeper serve guard's open-ended `NotYet`, tier 2 run 49638189118): a donor whose world lacks an entry
    /// it holds (`lacked`) serves nothing at or above that entry's stamp until a swap or an import brings it in, however
    /// far its present moves. An ask whose `at_least` is above that stamp is never told `NotYet`, whose estimate assumes
    /// the bound moves with the present. Red on main c2b17898b: `NotYet { retry_after_frames: 1205 }`.
    #[test]
    fn a_donor_held_below_its_lacked_stamp_never_answers_not_yet() {
        let mut s = long_source(2_000);
        let mut live = replica();
        for p in (50..=1_900).step_by(50) {
            live.advance(Frame(p), &mut s);
        }
        let ask = |live: &mut ReplicaImpl<MockWorld>, s: &Source| live.hold_within(Frame(1_800), Some(Frame(1_700)), s);
        assert!(matches!(ask(&mut live, &s), HoldAt::Held(..)), "served with nothing lacked: {:?}", ask(&mut live, &s));
        let chain = s.entries.values().next().expect("an entry")[0].entry.chain;
        live.lacked.insert((chain, 99, Frame(500)));
        let answer = ask(&mut live, &s);
        assert_eq!(answer, HoldAt::Lacking { from: Frame(500), why: Lacking::Entries }, "never NotYet");
        // A lost re-run's low below it reads as that; an entry lacked at the same frame ties first.
        live.rerun_lost = Some(Frame(400));
        assert_eq!(ask(&mut live, &s), HoldAt::Lacking { from: Frame(400), why: Lacking::LostRerun });
        live.rerun_lost = Some(Frame(500));
        assert_eq!(ask(&mut live, &s), HoldAt::Lacking { from: Frame(500), why: Lacking::Entries });
        // One at frame 0, as during a history job from there, leaves no frame to serve: it still reads as that. Red before:
        // `Nothing`, a final refusal. An ask with no lower bound gets that, as it would take a state at any frame.
        live.rerun_lost = Some(Frame(0));
        assert_eq!(ask(&mut live, &s), HoldAt::Lacking { from: Frame(0), why: Lacking::LostRerun });
        assert_eq!(live.hold_within(Frame(1_800), None, &s), HoldAt::Nothing);
        // Neither term binds when it stands above the asked grid frame: the ask is served below it.
        live.rerun_lost = None;
        live.lacked.clear();
        live.lacked.insert((chain, 99, Frame(1_790)));
        assert!(matches!(ask(&mut live, &s), HoldAt::Held(..)), "below a lacked stamp above the ask: served");
    }

    /// M2 F6 E (@api-eng's rejoin row): a donor whose source gives no horizon (the tail is the floor then) serves a
    /// joiner that asks at or below frame 0: the first state, whose set is its own by construction. Red: `set_at`
    /// refused below the tail, so the only candidate was passed over and the donor answered `NotHeld`.
    #[test]
    fn a_donor_with_no_horizon_serves_frame_0_from_the_first_state() {
        let mut s = source();
        let mut live = replica();
        live.config.on_loop_cap = 60;
        live.advance(Frame(300), &mut s);
        assert!(live.floor_frame() > Frame(0));
        let (f, root, heads) = live.hold_at(Frame(0), &s).expect("the first state");
        assert_eq!((f, heads), (Frame(0), vec![]));
        assert_eq!(Some(root), replica().grid_root(Frame(0)), "genesis's root");
        assert!(live.tree(&root).is_some() && live.physics_image(&root).is_some(), "held, to serve");
    }

    /// M2 F6 E step 4d (@engine-architect's hold-end row, at the unit level: in the scripted scene the module's job is
    /// based at the first state, at the tail, so no entry can land below its base and above the tail). A swap whose
    /// job was based above the activation leaves the hold; one based at or below it ends it, with re-run work still
    /// left (a follow-up pending), which the older rule (no re-run left) would not. Red: any swap ending the hold, or
    /// only the end of every re-run.
    #[test]
    fn a_late_module_s_hold_ends_at_the_swap_of_a_job_based_at_or_below_its_activation() {
        let mut r = replica();
        r.late_module_from = Some(Frame(16));
        r.rerun_followup = Some(Frame(30));
        r.rerun_base = Frame(24);
        r.late_module_swapped();
        assert_eq!(r.late_module_from, Some(Frame(16)), "a job based above the activation covers none of it");
        r.end_late_module_hold();
        assert_eq!(r.late_module_from, Some(Frame(16)), "a follow-up is left: the fallback waits");
        r.rerun_base = Frame(16);
        r.late_module_swapped();
        assert_eq!(r.late_module_from, None, "based at the activation: the hold ends with a follow-up still pending");
        r.late_module_from = Some(Frame(16));
        r.rerun_base = Frame(8);
        r.late_module_swapped();
        assert_eq!(r.late_module_from, None, "based below it, likewise");
        r.late_module_from = Some(Frame(16));
        r.rerun_followup = None;
        r.end_late_module_hold();
        assert_eq!(r.late_module_from, None, "the fallback: no re-run left");
    }
}

/// (M3 A8, 1c-1) [`ReplicaImpl::exact`] by itself: from an import's heads, against a source that can't answer, and its
/// cost over a long absence.
#[cfg(test)]
mod exact_tests {
    use super::*;
    use crate::mock::{MockClock, MockWorld};
    use pe_seams::PathAt;

    /// A source that knows only its chains' paths.
    #[derive(Default)]
    struct Paths {
        path: BTreeMap<(ChainId, u64), EntryRef>,
        /// At or below this seq it names no entry any more.
        pruned: u64,
        /// It can't tell at all.
        blind: bool,
        /// The seqs its member filter holds, on any chain, as inclusive ranges.
        held: Vec<(u64, u64)>,
        /// And seq 1 of this chain.
        also_held: Option<ChainId>,
        /// The membership entries it holds.
        members: BTreeSet<(ChainId, u64)>,
        /// It leaves out every place with an even seq, but for this one, and says how often one came back.
        evens: Option<(u64, u64)>,
        /// How often it was asked what it leaves out.
        asked: std::cell::Cell<u64>,
    }

    impl EntrySource for Paths {
        fn places_back(&self) -> Option<u64> {
            self.evens.map(|(_, back)| back)
        }
        fn entries_at(&self, _: Frame) -> Option<&[SignedEntry]> {
            Some(&[])
        }
        fn kept_from(&self) -> Frame {
            Frame(0)
        }
        fn take_changed_from(&mut self) -> Option<Frame> {
            None
        }
        fn member_changes(&self) -> Option<BTreeSet<(ChainId, u64)>> {
            Some(self.members.clone())
        }
        fn held_on(&self, on: &ChainId, after: u64, through: u64) -> u64 {
            let held: u64 =
                self.held.iter().map(|(a, b)| (through.min(*b) + 1).saturating_sub((after + 1).max(*a))).sum();
            self.asked.set(self.asked.get() + 1);
            let evens = |(but, _)| through / 2 - after / 2 - u64::from((after + 1..=through).contains(&but));
            held + u64::from(self.also_held == Some(*on) && after == 0 && through >= 1) + self.evens.map_or(0, evens)
        }
        fn path_id(&self, chain: &ChainId, _: &MemberKey, seq: u64) -> PathAt {
            if self.blind {
                return PathAt::Unknown;
            }
            if seq <= self.pruned {
                return PathAt::Pruned;
            }
            self.path.get(&(*chain, seq)).map_or(PathAt::Beyond, |id| PathAt::Entry(*id))
        }
    }

    fn replica() -> ReplicaImpl<MockWorld> {
        let rate = SimRate::DEFAULT;
        let config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock::new(rate)));
        ReplicaImpl::new(MockWorld::new(DomainId(0), rate), config).expect("a replica")
    }

    fn id(chain: u8, seq: u64) -> EntryRef {
        EntryRef(Hash::of("exact_tests", &[&[chain][..], &seq.to_le_bytes()[..]].concat()))
    }

    fn chain(n: u8) -> ChainId {
        ChainId(Hash([n; 32]))
    }

    fn step(n: u8, seq: u64) -> Stepped {
        Stepped { chain: chain(n), seq, entry: id(n, seq), prev: (seq > 1).then(|| id(n, seq - 1)) }
    }

    /// After an import the runs and the sum start from its heads (@engine-architect's point on 1c-1): entries 4 and 5 on a
    /// base whose head is 3 are exact, with nothing asked about 1 to 3 but the head; a first entry that names another 3
    /// isn't, also once the source has pruned that place; nor is one with 4 missing.
    #[test]
    fn a_state_on_an_import_is_checked_from_the_import_s_heads() {
        let mut live = replica();
        let (root, author) = (Hash([9; 32]), MemberKey([1; 32]));
        live.import_root = Some(root);
        live.import_chain_heads = vec![ChainHead { chain: chain(1), author, seq: 3, entry: id(1, 3) }];
        live.chain_authors.insert(chain(1), author);
        let mut source = Paths { path: (3..=5).map(|q| ((chain(1), q), id(1, q))).collect(), ..Paths::default() };
        let on = |stepped: Vec<Stepped>| {
            let mut v = Vector::based_on(root);
            v.fold_frame(Frame(20), stepped);
            v
        };
        let whole = on(vec![step(1, 4), step(1, 5)]);
        assert!(live.exact(&whole, &source));
        assert!(!live.exact(&on(vec![step(1, 5)]), &source), "4 is missing");
        let other = on(vec![Stepped { prev: Some(id(7, 3)), ..step(1, 4) }, step(1, 5)]);
        assert!(!live.exact(&other, &source), "stepped on another 3");
        source.pruned = 3;
        assert!(live.exact(&whole, &source), "the base's head pruned");
        assert!(!live.exact(&other, &source), "stepped on another 3, pruned since");
        source.blind = true;
        assert!(!live.exact(&whole, &source), "a source that can't tell vouches for nothing");
    }

    /// What a world is made of: what its first world came with, a chain nobody has added to since included, and each run of
    /// what it stepped, to the last. Red with only what it stepped.
    #[test]
    fn a_world_has_what_it_began_with_and_what_it_stepped() {
        let mut live = replica();
        let (root, author) = (Hash([9; 32]), MemberKey([1; 32]));
        let head = |n, seq| ChainHead { chain: chain(n), author, seq, entry: id(n, seq) };
        live.import_root = Some(root);
        live.import_chain_heads = vec![head(1, 3), head(2, 7)];
        live.vector = Vector::based_on(root);
        live.vector.fold_frame(Frame(20), vec![step(1, 5), step(3, 1)]);
        live.vector.fold_frame(Frame(21), vec![step(1, 6), step(1, 9)]);
        let runs = [(1, 1, 3), (1, 5, 6), (1, 9, 9), (2, 1, 7), (3, 1, 1)].map(|(n, a, b)| (chain(n), a, b));
        assert_eq!(Replica::world_has(&live), Some(runs.to_vec()));
        live.import_root = Some(Hash([8; 32]));
        assert_eq!(Replica::world_has(&live), None, "on another base it can't tell");
    }

    /// A fork's choice that leaves the import's own head is noted as it is reported, like one that leaves an entry the
    /// live line stepped; an import's head the source no longer names is none (@engine-architect's Low). Red with the
    /// stepped entries alone looked at.
    #[test]
    fn a_switch_at_the_import_s_own_head_is_noted() {
        let mut live = replica();
        let (root, author) = (Hash([9; 32]), MemberKey([1; 32]));
        live.import_root = Some(root);
        live.import_chain_heads = vec![ChainHead { chain: chain(1), author, seq: 3, entry: id(1, 3) }];
        live.vector = Vector::based_on(root);
        let mut source = Paths { path: [((chain(1), 3), id(1, 3))].into(), ..Paths::default() };
        assert!(!live.left_path(&source), "on the path");
        source.path.insert((chain(1), 3), id(7, 3));
        assert!(live.left_path(&source), "another 3 won");
        source.path.clear();
        assert!(live.left_path(&source), "the winning branch ends below it");
        source.pruned = 3;
        assert!(!live.left_path(&source), "no longer named");
    }

    /// (@neon-reviewer) Entry 1 applied and since held (a late kick's), entry 2 missing and served, entry 3 applied: two
    /// applied and one held make three, but the place held isn't the place missing. Red with the count alone.
    #[test]
    fn a_held_place_never_stands_in_for_a_missing_one() {
        let mut live = replica();
        live.chain_authors.insert(chain(1), MemberKey([1; 32]));
        let mut source = Paths { path: (1..=3).map(|q| ((chain(1), q), id(1, q))).collect(), ..Paths::default() };
        let mut v = Vector::default();
        v.fold_frame(Frame(20), vec![step(1, 1), step(1, 3)]);
        assert!(!live.exact(&v, &source), "2 is missing");
        source.held = vec![(1, 1)];
        assert!(!live.exact(&v, &source), "1 is held, 2 is missing");
        source.held = vec![(2, 2)];
        assert!(live.exact(&v, &source), "2 is held");
        source.held = vec![(1, 2)];
        assert!(!live.exact(&v, &source), "1 is held too");
    }

    /// (@harness-eng, the first long run of the new way) Whoever joined has chains that begin above 0. A hole in one of them is counted once too, however
    /// often it is looked at and however long the chain grows, and another one by itself. Red with where the chain begins added to the gap: then every tick
    /// noted it anew and went through all that was noted before, and after half an hour that took most of the tick.
    #[test]
    fn a_stale_hole_in_a_chain_that_begins_above_0_is_counted_once() {
        for from in [0, 500] {
            let mut live = replica();
            live.frame = Frame(50_000);
            let hole = |at: u64, missing: u64| {
                let gaps = Runs::default();
                let h = Hole { chain: chain(1), from, seq: from + at, count: at - missing, lead: None, gaps };
                (Frame(at), h)
            };
            (0..100).for_each(|_| live.note_stale_holes(&[hole(20, 2)], &Paths::default()));
            let noted = (live.stale_holes().len(), live.sig_counts().stale_holes, live.faults());
            assert_eq!(noted, (1, 1, 1), "from {from}");
            (21..=60).for_each(|at| live.note_stale_holes(&[hole(20, 2), hole(at, 2)], &Paths::default()));
            assert_eq!(live.stale_holes().len(), 1, "from {from}: the chain went on");
            (0..100).for_each(|_| live.note_stale_holes(&[hole(20, 2), hole(60, 5)], &Paths::default()));
            assert_eq!(live.stale_holes().len(), 2, "from {from}: another one");
        }
    }

    /// (@chunks-reviewer) What lies around a place that is missing may have been passed over, as it concerned others. The log names the one that is missing, and says whether that one is here. Whatever is passed over later in the same chain makes no
    /// other hole of it. Red with the whole run named, with the first of the run looked for, and with each count of places taken for another hole.
    #[test]
    fn a_lasting_gap_is_named_by_the_place_that_is_missing_and_once() {
        let mut live = replica();
        live.frame = Frame(50_000);
        let head = |seq: u64| pe_seams::ChainHead {
            chain: chain(1),
            author: MemberKey([1; 32]),
            seq,
            entry: EntryRef(Hash([seq as u8; 32])),
        };
        live.sig_heads.insert(Frame(20), SigState::new(vec![head(12)], None));
        // 5 to 9 weren't stepped, and of those only 7 is missing; later 15 and 16 are passed over too, and from 21 to 24 two more are missing.
        let hole = |at: u64, seq: u64, count: u64, runs: &[(u64, u64)]| {
            let mut gaps = Runs::default();
            runs.iter().for_each(|r| gaps.push(*r));
            (Frame(at), Hole { chain: chain(1), from: 0, seq, count, lead: None, gaps })
        };
        let held = vec![(5, 6), (8, 9), (15, 16), (21, 21), (24, 24)];
        let path = [((chain(1), 7), EntryRef(Hash([7; 32])))].into();
        let source = Paths { held, path, ..Paths::default() };
        let one = hole(20, 12, 7, &[(5, 9)]);
        let more = hole(40, 18, 11, &[(5, 9), (15, 16)]);
        for _ in 0..3 {
            live.note_stale_holes(&[one.clone(), more.clone()], &source);
        }
        let gap = |lacks, since, is_here, author| pe_seams::LastingGap {
            author,
            chain: chain(1),
            lacks,
            since: Frame(since),
            is_here,
        };
        let who = Some(MemberKey([1; 32]));
        assert_eq!(live.take_lasting_gaps(), [gap((7, 7), 20, true, who)]);
        assert_eq!((live.sig_counts().stale_holes, live.faults()), (1, 1));
        // Once 7 is in, the next one is another.
        let source = Paths { held: [vec![(7, 7)], source.held].concat(), ..Paths::default() };
        live.sig_heads.insert(Frame(60), SigState::new(vec![head(30)], None));
        live.note_stale_holes(&[hole(60, 30, 19, &[(5, 9), (15, 16), (21, 24)])], &source);
        assert_eq!(live.take_lasting_gaps(), [gap((22, 23), 60, false, who)]);
        // Three hundred records over the same one, each with one more passed over: each is asked about once, and never again (@chunks-reviewer). Red if that is asked in each tick.
        let evens = (300..600).map(|n| hole(n, 2 * n + 1, n - 2, &[(5, 9), (15, 16), (21, 24), (2 * n, 2 * n)]));
        let evens: Vec<_> = evens.collect();
        live.note_stale_holes(&evens, &source);
        let asked = source.asked.get();
        for _ in 0..100 {
            live.note_stale_holes(&evens, &source);
        }
        assert_eq!(source.asked.get(), asked, "asked again");
        assert_eq!(live.take_lasting_gaps(), []);
    }

    /// What an import costs more for picking out the changes of who is a member from what it lacks (@engine-architect:
    /// at most 5 ms): ten minutes of one player's own entries past the image, 36,000 of them, and 200 membership
    /// entries at the source, one of them lacked.
    #[test]
    #[ignore = "a measurement (release)"]
    fn measure_the_lacked_changes_of_members_at_an_import() {
        let mut live = replica();
        live.lacked = (1..=36_000).map(|q| (chain(1), q, Frame(q))).collect();
        let members = (0..199).map(|q| (chain(2), q)).chain([(chain(1), 20_000)]).collect();
        let source = Paths { members, ..Paths::default() };
        let mut took: Vec<Duration> = (0..101)
            .map(|_| {
                let t = std::time::Instant::now();
                live.read_lacked_members(&source);
                assert_eq!(live.lacked_members, BTreeSet::from([Frame(20_000)]));
                t.elapsed()
            })
            .collect();
        took.sort();
        println!("lacked changes of members, 36000 entries lacked: median {:?}, longest {:?}", took[50], took[100]);
    }

    /// (Regions, step 5) What concerns only others isn't sent, so a chain has ever more gaps, and each of the three hundred records has all of
    /// them. A tick asks nothing about them that is known already, and a new record only about what is new in it, however long the game
    /// has gone on. What the source leaves out no more is a hole again at once, and none once it does. Red if each record is asked about by
    /// itself (then a game of an hour has ticks of a second), if nothing is kept from tick to tick, and if what came back isn't noticed.
    #[test]
    fn a_tick_costs_the_same_however_many_gaps_there_are() {
        let asked_in_a_game_with = |gaps: u64| {
            let mut live = replica();
            let n = live.sig_interval();
            live.chain_authors.insert(chain(1), MemberKey([1; 32]));
            let (mut v, mut seq) = (Vector::default(), 1);
            v.fold_frame(Frame(1), vec![step(1, seq)]);
            let mut one_more = |v: &mut Vector| {
                seq += 2;
                v.fold_frame(Frame(seq), vec![step(1, seq)]);
            };
            (300..gaps).for_each(|_| one_more(&mut v));
            let root = Hash([3; 32]);
            let mut state = |live: &mut ReplicaImpl<MockWorld>, i: u64| {
                one_more(&mut v);
                let holes = live.holes(&v);
                assert_eq!(holes.len(), 1, "it has gaps");
                let heads = live.absolute_heads(&v).expect("absolute");
                live.sig_heads.insert(Frame(i * n), SigState { holes, ..SigState::new(heads, Some(root)) });
                live.frame = Frame(i * n + 1);
            };
            (1..=300).for_each(|i| state(&mut live, i));
            let mut source = Paths { evens: Some((0, 0)), ..Paths::default() };
            let tick = |live: &mut ReplicaImpl<MockWorld>, source: &Paths| {
                source.asked.set(0);
                let signed = live.sig_points(Frame(1_000 * n), None, 1_000, source);
                (signed.last().map(|p| p.frame), source.asked.get())
            };
            let first = tick(&mut live, &source);
            assert!(first.0 == Some(Frame(300 * n)) && first.1 >= gaps, "{first:?}");
            let still = tick(&mut live, &source);
            state(&mut live, 301);
            let new = tick(&mut live, &source);
            assert_eq!((still.0, new.0), (None, Some(Frame(301 * n))));
            // The first gap's entry came after all, and isn't in any of these states.
            source.evens = Some((2, 1));
            state(&mut live, 302);
            assert_eq!(tick(&mut live, &source).0, None, "it is a hole now");
            source.evens = Some((0, 1));
            assert_eq!(tick(&mut live, &source).0, Some(Frame(302 * n)), "left out once more");
            (still.1, new.1)
        };
        let (few, many) = (asked_in_a_game_with(320), asked_in_a_game_with(20_000));
        assert_eq!(few, many);
        assert!(few.0 == 0 && few.1 <= 16, "{few:?}");
    }

    /// What the check costs over an hour's absence at 8 players (@engine-architect's ask): 300 records kept (10 min of
    /// signature frames), 8 members with two chains each, 70 s of each current chain (8,400 entries) on the path, and
    /// three gaps a chain. `sig_points` with one record due, an ordinary tick at a signature frame, and with all 300 due:
    /// paid at every call while the records stay unsigned, as over a hole under a long re-run (@engine-architect).
    #[test]
    #[ignore = "a measurement (release)"]
    fn measure_the_exact_check_at_8_players() {
        let mut live = replica();
        let n = live.sig_interval();
        // Every place between the runs is held, and on the last chain one applied entry too: no state is exact, and that
        // shows only in the last test of the last chain, so each check walks everything.
        let held = vec![(11, 20), (31, 40), (51, 8_390)];
        let mut source = Paths { held, also_held: Some(chain(15)), ..Paths::default() };
        let mut v = Vector::default();
        for c in 0..16u8 {
            live.chain_authors.insert(chain(c), MemberKey([c / 2; 32]));
            for q in 1..=8_400 {
                source.path.insert((chain(c), q), id(c, q));
            }
        }
        // Each chain stepped in four runs.
        for (at, seqs) in [(10, 1..=10u64), (20, 21..=30), (30, 41..=50), (40, 8_391..=8_400)] {
            v.fold_frame(Frame(at), (0..16u8).flat_map(|c| seqs.clone().map(move |q| step(c, q))).collect());
        }
        for i in 1..=300u64 {
            let heads = live.absolute_heads(&v).expect("absolute");
            let vector = Some(v.clone());
            live.sig_heads.insert(Frame(i * n), SigState { vector, ..SigState::new(heads, Some(Hash([3; 32]))) });
        }
        live.frame = Frame(301 * n);
        (live.rerun_late, live.rerun_low) = (true, Frame(60));
        let timed = |live: &mut ReplicaImpl<MockWorld>, due: u64| {
            live.sig_signed = (1..=300 - due)
                .map(|i| (Frame(i * n), (live.sig_heads[&Frame(i * n)].digest, Hash([3; 32]))))
                .collect();
            let mut took: Vec<Duration> = (0..101)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let out = live.sig_points(Frame(301 * n), None, 64, &source);
                    assert!(out.is_empty(), "none is exact here");
                    t.elapsed()
                })
                .collect();
            took.sort();
            took[50]
        };
        for due in [0, 1, 300] {
            println!("exact check, 8 players, 16 chains, 300 records: {due} due, median {:?}", timed(&mut live, due));
        }
    }
}

/// (S2 v1.33, the joiner's fetch cost) `note_lacked` by chain: what's new since the last read, not every frame below
/// the import again on each change (replica.md 6.1a).
#[cfg(test)]
mod lacked_tests {
    use super::*;
    use crate::mock::{MockClock, MockWorld};
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{ChainRead, Class};
    use std::cell::Cell;

    /// Agreement's stand-in: entries by frame, those below `kept` on disk only; by chain, as pe-agree's chain log
    /// (`by_chain` off: a source that can't tell). Counts its reads.
    #[derive(Default)]
    struct Source {
        entries: BTreeMap<Frame, Vec<SignedEntry>>,
        kept: Frame,
        by_chain: bool,
        /// (Part 2) The predicted path, where it isn't the one entry held at a seq: per (chain, seq), its entry. And per
        /// chain, the path's tip (`Beyond` past it; the read lists nothing past it, as pe-agree's).
        path: BTreeMap<(ChainId, u64), EntryRef>,
        tip: BTreeMap<ChainId, u64>,
        spilled_reads: Cell<u64>,
        chain_reads: Cell<u64>,
        /// The trim: per chain, the highest seq pruned from the chain log and the lowest stamp the pruned ones can
        /// carry. A read below it gets one stand-in at that seq, and no pruned seq.
        floor: BTreeMap<ChainId, (u64, Frame)>,
    }

    impl Source {
        fn add(&mut self, e: SignedEntry) {
            self.entries.entry(e.entry.stamp).or_default().push(e);
        }
    }

    impl EntrySource for Source {
        fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
            (frame >= self.kept).then(|| self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
        }
        fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
            self.spilled_reads.set(self.spilled_reads.get() + 1);
            (frame < self.kept).then(|| self.entries.get(&frame).cloned().unwrap_or_default())
        }
        fn kept_from(&self) -> Frame {
            self.kept
        }
        fn take_changed_from(&mut self) -> Option<Frame> {
            None
        }
        fn horizon(&self) -> Option<Frame> {
            Some(Frame(0))
        }
        fn path_id(&self, chain: &ChainId, _author: &MemberKey, seq: u64) -> pe_seams::PathAt {
            use pe_seams::PathAt;
            if seq == 0 {
                return PathAt::Start;
            }
            if self.tip.get(chain).is_some_and(|t| seq > *t) {
                return PathAt::Beyond;
            }
            if let Some(id) = self.path.get(&(*chain, seq)) {
                return PathAt::Entry(*id);
            }
            let at: Vec<&SignedEntry> =
                self.entries.values().flatten().filter(|e| e.entry.chain == *chain && e.entry.seq == seq).collect();
            match at.as_slice() {
                [e] => PathAt::Entry(e.id()),
                _ => PathAt::Unknown,
            }
        }
        /// pe-agree's walk (`past_from`) over these entries: per chain by seq, the holes, then past `after` up to the
        /// first seq stamped at or past `below`.
        fn entries_past_from(
            &self,
            reads: &[ChainRead],
            below: Frame,
        ) -> Option<Vec<(MemberKey, ChainId, u64, Frame)>> {
            if !self.by_chain {
                return None;
            }
            let mut chains: BTreeMap<(ChainId, MemberKey), BTreeMap<u64, Vec<&SignedEntry>>> = BTreeMap::new();
            for e in self.entries.values().flatten() {
                // Only the path's copy at a seq the path names, and nothing past the tip.
                let off = self.path.get(&(e.entry.chain, e.entry.seq)).is_some_and(|id| *id != e.id())
                    || self.tip.get(&e.entry.chain).is_some_and(|t| e.entry.seq > *t);
                if !off {
                    chains.entry((e.entry.chain, e.entry.author)).or_default().entry(e.entry.seq).or_default().push(e);
                }
            }
            let mut out = Vec::new();
            for ((chain, author), by_seq) in &chains {
                let named = reads.iter().find(|r| r.chain == *chain && r.author == *author);
                if named.is_none() && reads.iter().any(|r| r.chain == *chain) {
                    continue;
                }
                let floor = self.floor.get(chain).copied();
                let pruned = |s: &u64| floor.is_some_and(|(f, _)| *s <= f);
                let after = named.map_or(0, |r| r.after);
                if let Some((f, low)) = floor.filter(|(f, low)| after < *f && *low < below) {
                    out.push((*author, *chain, f, low));
                }
                let mut groups = Vec::new();
                for &(from, to) in named.map_or(&[][..], |r| &r.holes[..]) {
                    groups.extend(by_seq.range(from..to).filter(|(s, _)| !pruned(s)).map(|(_, es)| es));
                }
                for (_, es) in by_seq.range(after + 1..).filter(|(s, _)| !pruned(s)) {
                    groups.push(es);
                    if es.iter().all(|e| e.entry.stamp >= below) {
                        break;
                    }
                }
                for es in groups {
                    self.chain_reads.set(self.chain_reads.get() + es.len() as u64);
                    let past = es.iter().filter(|e| e.entry.stamp < below);
                    out.extend(past.map(|e| (*author, *chain, e.entry.seq, e.entry.stamp)));
                }
            }
            out.sort();
            out.dedup();
            Some(out)
        }
    }

    fn replica() -> ReplicaImpl<MockWorld> {
        let rate = SimRate::DEFAULT;
        let config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(MockClock::new(rate)));
        ReplicaImpl::new(MockWorld::new(DomainId(0), rate), config).expect("a replica")
    }

    /// A joiner's replica after an import at `j` whose cut names `heads`, as `import` leaves the note's fields.
    fn imported(j: Frame, heads: Vec<ChainHead>) -> ReplicaImpl<MockWorld> {
        let mut live = replica();
        live.horizon = Some(Frame(0));
        live.import_at = Some(j);
        live.import_heads = heads.iter().map(|h| (h.chain, h.seq)).collect();
        live.import_chain_heads = heads;
        live.reset_lacked_read();
        live
    }

    fn head(b: &EntryBuilder, e: &SignedEntry) -> ChainHead {
        ChainHead { chain: b.chain(), author: e.entry.author, seq: e.entry.seq, entry: e.id() }
    }

    /// A member's chain: `n` entries, one a frame from `from`.
    fn chain_of(keys: &TestKeys, i: usize, from: u64, n: u64) -> (EntryBuilder, Vec<SignedEntry>) {
        let mut b = EntryBuilder::new(keys, i);
        let es = (0..n).map(|k| b.next(Class::Edit, Frame(from + k), Bytes::new())).collect();
        (b, es)
    }

    fn noted(es: &[SignedEntry]) -> BTreeSet<(ChainId, u64, Frame)> {
        es.iter().map(|e| (e.entry.chain, e.entry.seq, e.entry.stamp)).collect()
    }

    /// The 3-min row's shape: a joiner imported at j = 4,000 links a slow member's late entries one frame a call below
    /// it, the frames below 3,000 on disk only. Each change re-read [f, j) from disk (quadratic: the row's ~27 million
    /// frames). By chain, no frame is read from disk, the chain read grows with the entries linked, and the note is the
    /// same. Red before: about 1.4 million frames read back from disk.
    #[test]
    fn a_joiner_linking_late_entries_below_its_import_reads_what_is_new_not_every_frame() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 1_000);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        s.add(es[0].clone());
        for e in &es[1..] {
            let f = e.entry.stamp;
            s.add(e.clone());
            assert!(live.note_lacked(f, &s), "noted at {f:?}");
        }
        assert_eq!(live.lacked, noted(&es[1..]), "every late entry past the import's head");
        assert_eq!(s.spilled_reads.get(), 0, "no frame read back from disk");
        let read = s.chain_reads.get();
        assert!(read <= 3 * es.len() as u64, "read by chain: {read} entries for {} linked", es.len());
        assert_eq!(live.reruns.lacked_rereads, 0);
    }

    /// The by-chain note equals the frame scan's on a run with a wide gap (the chain's last seq first, as a joiner
    /// fetching the holes above its lowest gap gets it) and a chain the cut doesn't name; and the entries above the gap
    /// are read once, not again on every call while the gap stays open.
    #[test]
    fn the_by_chain_note_is_the_frame_scan_s_and_a_standing_gap_costs_only_what_fills_it() {
        let keys = TestKeys::new(9, 3);
        let (b, es) = chain_of(&keys, 1, 100, 400);
        let (_, other) = chain_of(&keys, 2, 150, 50);
        let j = Frame(4_000);
        let mut chain = imported(j, vec![head(&b, &es[0])]);
        let mut frames = imported(j, vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        s.add(es[0].clone());
        let mut order: Vec<&SignedEntry> = vec![&es[399]];
        order.extend(other.iter());
        order.extend(es[1..399].iter());
        let mut most = 0;
        for e in order {
            s.add(e.clone());
            let before = s.chain_reads.get();
            assert!(chain.note_lacked(e.entry.stamp, &s));
            most = most.max(s.chain_reads.get() - before);
            s.by_chain = false;
            assert!(frames.note_lacked(e.entry.stamp, &s));
            s.by_chain = true;
        }
        assert_eq!(chain.lacked, frames.lacked, "the same note as the frame scan");
        assert_eq!(chain.lacked.len(), 399 + 50);
        assert!(most <= 4, "an entry above the gap isn't read again each call: at most {most} a call");
    }

    /// (Part 2) A change of branch at a seq the read passed: the path's id at the cursor changes (a chain is hash-linked),
    /// whatever moved it, a fork's switch or a re-base's relink with no fork counted (the cut-off case). The chain is
    /// read again from the import's head, once, counted, and the new branch's entry there is noted; the next call reads
    /// nothing again. Red with the compare taken out: the new branch's entry is never noted.
    #[test]
    fn a_change_of_branch_below_the_read_reads_the_chain_again_and_notes_the_new_branch() {
        let keys = TestKeys::new(9, 3);
        let (b, es) = chain_of(&keys, 1, 100, 20);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(101), &s));
        assert_eq!(live.lacked, noted(&es[1..]));
        // The other branch from seq 10: an entry at seq 10 under another id, stamped lower; the source changes branch.
        let mut fork = EntryBuilder::new(&keys, 1);
        let alt = (1..=10u64).map(|k| fork.next(Class::Edit, Frame(50 + k), Bytes::from_static(b"other"))).last();
        let alt = alt.expect("seq 10");
        assert_eq!((alt.entry.seq, alt.entry.chain), (10, b.chain()));
        // The path moves to the other branch at seq 10, so its entry at the cursor (seq 20) is another one too: the
        // branch's own seq 20, a stand-in id here.
        s.path.insert((alt.entry.chain, 10), alt.id());
        s.path.insert((alt.entry.chain, 20), alt.id());
        s.add(alt.clone());
        assert!(live.note_lacked(alt.entry.stamp, &s));
        assert!(live.lacked.contains(&(alt.entry.chain, 10, alt.entry.stamp)), "the new branch's entry is noted");
        assert_eq!(live.reruns.lacked_rereads, 1);
        assert!(live.note_lacked(alt.entry.stamp, &s));
        assert_eq!(live.reruns.lacked_rereads, 1, "once: the cursor took the new path's id");
    }

    /// (Part 2) A fork found where the path stays (the new copy has the higher id): the path's id at the cursor is
    /// unchanged, so no re-read, and the loser isn't listed.
    #[test]
    fn a_fork_found_with_no_switch_costs_no_re_read() {
        let keys = TestKeys::new(9, 3);
        let (b, es) = chain_of(&keys, 1, 100, 20);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(101), &s));
        let mut fork = EntryBuilder::new(&keys, 1);
        let other = (1..=10u64).map(|k| fork.next(Class::Edit, Frame(50 + k), Bytes::from_static(b"other"))).last();
        let other = other.expect("seq 10");
        s.path.insert((other.entry.chain, 10), es[9].id());
        s.add(other.clone());
        assert!(live.note_lacked(other.entry.stamp, &s));
        assert_eq!(live.reruns.lacked_rereads, 0, "the path didn't move");
        assert!(!live.lacked.contains(&(other.entry.chain, 10, other.entry.stamp)), "the loser isn't listed");
    }

    /// (Part 2, @fable-reviewer's low) A cursor whose path answer turns unknown (two copies at its seq and the source
    /// can't tell) keeps the id it held while the read doesn't move it, so a later answer naming the other copy still
    /// restarts the chain. Red where `Unknown` forgets the id (no restart).
    #[test]
    fn an_unknown_answer_at_a_cursor_that_stayed_keeps_its_id() {
        let keys = TestKeys::new(9, 3);
        let (b, es) = chain_of(&keys, 1, 100, 20);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(2_000), &s));
        let read = live.lacked_read.get(&(es[0].entry.author, b.chain())).expect("the chain's read");
        assert_eq!(read.after, 20);
        let mut fork = EntryBuilder::new(&keys, 1);
        let other = (1..=20u64).map(|k| fork.next(Class::Edit, Frame(50 + k), Bytes::from_static(b"other"))).last();
        let other = other.expect("seq 20");
        s.add(other.clone());
        assert!(live.note_lacked(Frame(2_000), &s));
        assert_eq!(live.reruns.lacked_rereads, 0, "unknown: no restart");
        s.path.insert((b.chain(), 20), other.id());
        assert!(live.note_lacked(Frame(2_000), &s));
        assert_eq!(live.reruns.lacked_rereads, 1, "the other copy named at the cursor: one restart");
    }

    /// (Part 2, @fable-reviewer's rows) A switch to a branch shorter than the cursor: one restart at the import's
    /// head, `after` ends on the new path's last entry, and the next call re-reads nothing. And an import head that
    /// isn't my path's entry, with nothing past it: one restart, then none.
    #[test]
    fn a_shorter_branch_or_a_head_off_my_path_restarts_the_cursor_once() {
        let keys = TestKeys::new(9, 3);
        let (b, es) = chain_of(&keys, 1, 100, 20);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(101), &s));
        let mut fork = EntryBuilder::new(&keys, 1);
        let alt: Vec<SignedEntry> =
            (1..=12u64).map(|k| fork.next(Class::Edit, Frame(50 + k), Bytes::from_static(b"short"))).collect();
        for e in &alt[9..] {
            s.path.insert((e.entry.chain, e.entry.seq), e.id());
            s.add(e.clone());
        }
        s.tip.insert(b.chain(), 12);
        assert!(live.note_lacked(alt[9].entry.stamp, &s));
        assert_eq!(live.reruns.lacked_rereads, 1, "one restart");
        assert!(live.lacked.contains(&(alt[11].entry.chain, 12, alt[11].entry.stamp)), "the new path's entries noted");
        let read = live.lacked_read.get(&(es[0].entry.author, b.chain())).expect("the chain's read");
        assert_eq!(read.after, 12, "after ends on the new path's last entry");
        assert!(live.note_lacked(alt[9].entry.stamp, &s));
        assert_eq!(live.reruns.lacked_rereads, 1, "the next call re-reads nothing");
        // A head off my path, with nothing past it.
        let (c, cs) = chain_of(&keys, 2, 100, 1);
        let mut joiner = imported(Frame(4_000), vec![head(&c, &cs[0])]);
        let mut t = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        let mut mine = EntryBuilder::new(&keys, 2);
        let my = mine.next(Class::Edit, Frame(100), Bytes::from_static(b"mine"));
        t.path.insert((my.entry.chain, 1), my.id());
        t.add(my.clone());
        assert!(joiner.note_lacked(Frame(100), &t));
        assert_eq!(joiner.reruns.lacked_rereads, 1, "one restart for the head off my path");
        assert!(joiner.note_lacked(Frame(100), &t));
        assert_eq!(joiner.reruns.lacked_rereads, 1, "then none");
    }

    /// (The trim) A read that starts below a chain's pruned floor gets one stand-in at the floor's seq, at the lowest
    /// stamp the pruned entries can carry: the note's lowest stamp is the frame scan's, its start jumps past the pruned
    /// seqs in one read, and over many reads the note gains that one item, not one per pruned seq.
    #[test]
    fn a_read_below_a_pruned_floor_jumps_it_once_with_the_frame_scan_s_lowest_stamp() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 300);
        let j = Frame(4_000);
        let mut chain = imported(j, vec![head(&b, &es[0])]);
        let mut frames = imported(j, vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es[..200] {
            s.add(e.clone());
        }
        // Seqs 2..=150 linked and pruned from the log (on disk): the frame scan still reads them from their frames.
        s.floor.insert(b.chain(), (150, es[1].entry.stamp));
        for e in &es[200..] {
            s.add(e.clone());
            assert!(chain.note_lacked(e.entry.stamp, &s));
            s.by_chain = false;
            assert!(frames.note_lacked(Frame(101), &s));
            s.by_chain = true;
        }
        let lowest = |l: &BTreeSet<(ChainId, u64, Frame)>| l.iter().map(|x| x.2).min();
        assert_eq!(lowest(&chain.lacked), lowest(&frames.lacked), "the frame scan's lowest stamp");
        assert_eq!(chain.lacked.len(), 1 + 150, "one stand-in and seqs 151..=300");
        let read = &chain.lacked_read[&(keys.key(1), b.chain())];
        assert_eq!(read.after, 300);
    }

    /// Two copies at one seq above a hole (@fable-reviewer; part 2): while the hole is open the path doesn't reach the
    /// seq, so the read lists neither copy; once the hole fills, the copy that links (pe-agree's
    /// `two_copies_above_a_hole_count_as_a_fork_once_the_hole_fills`) is the path's, and the read past its cursor notes
    /// it, with no restart. (Both copies carry one stamp here, so the note can't tell them apart; pe-agree's rows check
    /// that the loser is never listed.)
    #[test]
    fn a_second_copy_at_a_seq_the_read_passed_is_noted_once_the_fork_is_counted() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 10);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        let mut twin = EntryBuilder::new(&keys, 1);
        let copies: Vec<_> =
            (1..=6u64).map(|k| twin.next(Class::Edit, Frame(99 + k), Bytes::from_static(b"twin"))).collect();
        let (one, other) = (&es[5], &copies[5]);
        assert_eq!((one.entry.seq, other.entry.seq), (6, 6));
        // Seq 1 (the head) and seq 6's first copy: seqs 2..=5 a hole.
        s.add(es[0].clone());
        s.add(one.clone());
        s.tip.insert(b.chain(), 1);
        assert!(live.note_lacked(one.entry.stamp, &s));
        assert!(!live.lacked.contains(&(one.entry.chain, 6, one.entry.stamp)), "nothing past the hole");
        s.add(other.clone());
        for e in &es[1..5] {
            s.add(e.clone());
        }
        s.tip.insert(b.chain(), 6);
        s.path.insert((b.chain(), 6), other.id());
        assert!(live.note_lacked(Frame(101), &s));
        let key = (other.entry.chain, 6, other.entry.stamp);
        assert!(live.lacked.contains(&key), "the copy that links is noted");
        assert_eq!(live.reruns.lacked_rereads, 0, "no restart: the path below the cursor didn't move");
    }

    /// A branch change above the read (at a seq it hasn't passed) reads nothing again: an author forking at the live
    /// frontier can't make the note re-read its chain's tail (@engine-architect).
    #[test]
    fn a_fork_above_the_read_reads_nothing_again() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 20);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es[..10] {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(101), &s));
        let mut fork = EntryBuilder::new(&keys, 1);
        let copy = (1..=15u64).map(|k| fork.next(Class::Edit, Frame(99 + k), Bytes::from_static(b"copy"))).last();
        let copy = copy.expect("a second copy at seq 15");
        s.path.insert((b.chain(), 15), es[14].id());
        s.add(copy);
        for e in &es[10..] {
            s.add(e.clone());
        }
        let before = s.chain_reads.get();
        assert!(live.note_lacked(Frame(110), &s));
        assert_eq!(live.reruns.lacked_rereads, 0, "the fork is above what the read had passed");
        assert_eq!(s.chain_reads.get() - before, 10, "only the new entries read");
        assert_eq!(live.lacked, noted(&es[1..]));
        // The read passed the fork's seq with every copy there: the next call reads nothing again (@fable-reviewer).
        let before = s.chain_reads.get();
        assert!(live.note_lacked(Frame(119), &s));
        assert_eq!(live.reruns.lacked_rereads, 0, "the fork the read passed costs nothing later");
        assert!(s.chain_reads.get() - before <= 1, "nothing read again: {}", s.chain_reads.get() - before);
    }

    /// A fork counted before an import, at a seq above the new import's head: pe-agree's count outlives the import, and
    /// the reads that start again at the new heads pass that seq with every copy there, so it costs no re-read later
    /// (@engine-architect).
    #[test]
    fn a_fork_counted_before_an_import_costs_nothing_after_it() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 30);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es[..20] {
            s.add(e.clone());
        }
        let mut fork = EntryBuilder::new(&keys, 1);
        let copy = (1..=15u64).map(|k| fork.next(Class::Edit, Frame(99 + k), Bytes::from_static(b"copy"))).last();
        let copy = copy.expect("a second copy at seq 15");
        s.path.insert((b.chain(), 15), es[14].id());
        s.add(copy);
        // An import whose cut holds through seq 10: the reads start again there.
        live.import_heads = [(b.chain(), 10)].into_iter().collect();
        live.import_chain_heads = vec![head(&b, &es[9])];
        live.reset_lacked_read();
        assert!(live.note_lacked(Frame(110), &s));
        for e in &es[20..] {
            s.add(e.clone());
        }
        let before = s.chain_reads.get();
        assert!(live.note_lacked(Frame(120), &s));
        assert_eq!(live.reruns.lacked_rereads, 0, "the fork the reads passed after the import costs nothing");
        assert_eq!(s.chain_reads.get() - before, 10, "only the new entries read");
        assert_eq!(live.lacked, noted(&es[10..]));
    }

    /// A source that can't read by chain (`None`): the frame scan, as before.
    #[test]
    fn a_source_that_cannot_read_by_chain_gets_the_frame_scan() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 30);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), ..Source::default() };
        for e in &es {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(101), &s));
        assert_eq!(live.lacked, noted(&es[1..]));
        assert!(s.spilled_reads.get() > 0, "read frame by frame");
    }

    /// An import (or the history swap that ends a fetch) starts the reads again at its own heads, and the note keeps
    /// what that import still lacks (its retain): what it holds isn't noted again, what it lacks still is.
    #[test]
    fn an_import_starts_the_reads_again_at_its_heads() {
        let keys = TestKeys::new(9, 2);
        let (b, es) = chain_of(&keys, 1, 100, 40);
        let mut live = imported(Frame(4_000), vec![head(&b, &es[0])]);
        let mut s = Source { kept: Frame(3_000), by_chain: true, ..Source::default() };
        for e in &es[..20] {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(101), &s));
        live.import_heads = [(b.chain(), 10)].into_iter().collect();
        live.import_chain_heads = vec![head(&b, &es[9])];
        live.reset_lacked_read();
        let heads = live.import_heads.clone();
        live.lacked.retain(|(ch, seq, _)| heads.get(ch).is_none_or(|h| *seq > *h));
        for e in &es[20..] {
            s.add(e.clone());
        }
        assert!(live.note_lacked(Frame(130), &s));
        assert_eq!(live.lacked, noted(&es[10..]));
    }
}
