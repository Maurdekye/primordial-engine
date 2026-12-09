//! The replica (seam S2) over a [`WorldModel`] and pe-physics: one frame (replica.md 3), rollback (4), roots at cuts
//! (5), finalize and rung 1 (6.1, 8), within a budget of simulated time per call (S2 v1.1).
//!
//! **The live history** runs from the floor (the newest cut I finalized, or frame 0) to `frame`, the next frame to
//! step. Nothing below the floor changes again, except that rung 1 rebuilds the history from `Cv`. `reached` is the
//! newest frame the live history has been at: after a rollback, the frames up to it are re-simulated, and the next
//! view waits until they are (S2 v1.10).
//!
//! **Roots.** At every cut-grid frame (multiples of the cut interval in frames) the replica writes the physics rows and
//! takes the root, live or re-simulated. It keeps those roots from the floor to the present, with the ids of the
//! entries each frame stepped. `root_at_cut` re-steps from the newest keyframe at or before the first frame whose live
//! entries are not exactly the cut's (the cut's frame itself when they all are), through the same frame function as
//! the live history, and puts the live state back. Every root it gives out is held as a snapshot of its own (world
//! state, physics image and transfer) until its cut is final or superseded; the floor's and `Cv`'s stay held.
//!
//! **Resuming from a held root** (replica.md 5.3, was O13). A vote's re-step starts instead from my root held at an
//! earlier voted cut, the newest one above that keyframe, whose cut's entries below its frame are exactly this cut's.
//! A held root records what it was stepped from: the lineage (the base it started on: the floor, or my last import,
//! and no rung-1 replay since) and a digest of its cut's entry ids, frame by frame, from the base to its frame. One
//! pass over the cut's entries, with no physics, finds both the first difference and the digests to compare. Each
//! vote then re-steps about one cut interval, not the distance to a first difference pinned near the floor, as in a
//! finality stall where entries void in every cut stay in S3's live view until a final cut voids them. Determinism
//! makes the root the same as a full re-step's. `finalize` always re-steps from the first difference: its re-base on
//! the floor takes that re-step's records from there.
//!
//! **A cut the live history matches** (replica.md 5.4). When every frame from the base to the cut stepped exactly the
//! cut's entries, the live step already took my root at the cut's frame, from the same state: a vote and `finalize`
//! take it from there, with no restore, re-step or hash, unless my own predicted code commit ran at or below the cut
//! (the live history then runs its preview, which a re-step never does; C4). Its snapshot is the one already held for
//! that root, or the ring's keyframe at the cut's frame with the transfer the live take_root serialized. Each take_root
//! keeps the physics transfer it serializes and the `physics_global` it hashes, so a snapshot of the same state never
//! serializes or hashes it again. `ReplicaConfig::reuse_live` off restores the old paths, for tests that compare the two.
//!
//! **Bounded work.** Each call steps at most the budget's frames (never fewer than two). A rollback, a re-simulation
//! or a rung-1 replay that does not fit resumes on the next call; the results never depend on the split. Two steps
//! are not budgeted yet (@design-reviewer's Lows on 3d13ff88):
//! - `root_at_cut`'s re-step off the live history, from the first frame whose entries differ from the cut's, or from a
//!   held root, to the cut's frame: at most the distance from the floor to the cut, normally one or two cut
//!   intervals;
//! - `replay_to`'s check of `Cv`: a full tree `verify` and a physics rehash, O(world) in one call (M2's worker).
//!
//! **Entries S3 no longer keeps (S3 v1.2).** Rung 1 replays from `Cv`, which can be older than the floor, and reads
//! those frames' entries from the source too. Whenever `finalize` moves `Cv` or the floor, it tells the source both
//! (`keep_final_from(cv, floor)`). S3 never trims at or above the floor except by its time cap, and below the floor
//! it keeps from `Cv` on unless the time cap or its byte cap trimmed past it. Each case of a trimmed frame
//! (`entries_at` answers `None`) is handled once, never by stepping it empty:
//! - **Before a replay:** a cap trimmed past `Cv`, so `replay_to` answers `NotKept` before restoring anything, and
//!   the ladder goes to rung 2.
//! - **During a replay, below the floor:** the byte cap trimmed since the replay began. The replay is abandoned
//!   and answers `NotKept` when asked again; this is no fault. The live state goes back to the floor's snapshot, and
//!   the next call re-simulates from there, so the member keeps simulating while rung 2 goes ahead
//!   (@design-reviewer).
//! - **At or above the floor, met by `advance`:** only a replica more than the time cap behind, or an S3 fault,
//!   meets one. The live history stops there, with one fault per stop, and the view keeps the last state it
//!   published. `root_at_cut` answers `Damaged` for any cut past that frame, and `finalize` answers
//!   `Finalized::Damaged`, so rung 2 is due at once. A replay stops there too: `replay_to` answers `Damaged` if its
//!   cut's root needed that frame, and otherwise the root it took below the frame.
//! - **At or above the floor, needed for a root:** a root needs every frame from the floor to the cut's frame, to
//!   compare with the live history and to re-step. When one of them is trimmed, `root_at_cut` and `finalize` answer
//!   as for a stop, with one fault per such frame, not one per call (@chunks-reviewer's Medium on 3d8e9442, option
//!   (a) by @coordinator-opus).
//!
//! **The d1 rule is S3's.** `root_at_cut` and `replay_to` never answer "missing entries": a cut may cover void
//! entries that `entries_at` leaves out, so the replica cannot count them (@coordinator-opus).
//!
//! **Rung 2 and joining** (`import_at_cut`, 6.2; S2 v1.2 round 3): the import is checked whole before the live state
//! changes, then the live state is the imported one at the cut's frame, in a new physics world, and re-simulates to
//! the present through the replay. pe-physics restores a transfer only into a new world, whose images are not the
//! old world's, so the ring starts again at the cut, and until the floor reaches the cut the replica keeps no
//! history below it (`base_frame`): there, roots answer `Damaged` (rung 2 again), changes are faults, and no replay
//! starts from an older `Cv`.
//!
//! **Logic stages** (3, steps 3 and 8; crate::logic): `LogicPrePhysics` after the entries and `LogicPostPhysics` after
//! the write-back, through the runner the replica is given. Without one it refuses to step a world with scripts.
//!
//! **Not yet here** (replica.md 11): vote holds for a version whose module this machine lacks
//! (8.2), and the view's effects beyond the scripts' (7).

use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use bytes::Bytes;
use pe_physics::{
    BodyDigest, GROUPED_MIN_RESTING, Keyframe, PhysicsConfig, PhysicsError, PhysicsWorld, Pose, Transfer, WorldImage,
};
use pe_seams::{
    Activation, ActivationKey, Advance, ChainHead, ChainId, Class, Cut, CutImport, CutRef, DomainId, Effect,
    EffectCause, EffectKey, EffectKind, EntryRef, EntrySource, FinalCut, Finalized, Frame, FrameClock, FrameView,
    GroupSel, Hash, Hasher, Health, Hit, HostTime, ImportError, MemberKey, ObjectId, Offset, Outcome, PhysicsImage,
    Pos, Replica, RigTransform, RootError, RunnerIdentity, SigPoint, SignedEntry, SimRate, Stage, StepRecord, Tree,
    ViewCounters, ViewFlags, VoidReason, frames_ceil, set_digest,
};

use crate::bodies;
use crate::costs::{self, CostProbe, PhysicsReads, StepCost};
use crate::hands;
use crate::logic::{ScriptCounts, ScriptEvent, ScriptRunner, event_kind};
use crate::physics_shadow::{PhysicsShadow, ShadowRecord};
use crate::players;
use crate::reach_probe::{self, ReachProbe};
use crate::rerun::{Job, RerunCounts, RerunDone};
use crate::ring::{Policy, Ring};
use crate::vector::Vector;
use crate::world::{BodyStateRow, HandRow, PhysicsSettings, ShapePart, ShapeRow, Unbuildable, WorldModel, apply_order};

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
    /// Whether a root at a cut the live history matches is taken from the live history, and a snapshot's physics
    /// transfer from the take_root that serialized it (5.4). Off, every root is re-stepped from a keyframe and every
    /// snapshot's transfer serialized again, as before: the same roots and transfers, at more cost. On by default;
    /// tests turn it off to compare.
    pub reuse_live: bool,
    /// Whether a re-step of an unscripted world skips the root at a cut frame and leaves it to the cut's vote or
    /// finalize, which roots the cut from the keyframe there (E3, re-solve step 2; diverge-eng/resolve-e3-design.md).
    /// The same roots either way. On by default; tests turn it off to compare.
    pub skip_replay_roots: bool,
    /// Re-solve step 4's masked jobs (L4): a re-run job re-steps only the groups a change can reach. Off in the binary
    /// until growth and the laptop runs say otherwise (@engine-architect); on, the live loop keeps each applied entry's
    /// identity, outcome and touched bodies over the job horizon ([`ENTRY_LOG_BYTES`]) for the jobs' seeds.
    /// A masked chase roots only signature frames ([`crate::l4mask`], M2 F6's step 4 fix 1). Under the vote, a masked
    /// job therefore leaves the non-signature cuts in K..P0 to other members, and finality can trail: on only with
    /// F6 or in timing harnesses.
    pub masked_jobs: bool,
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
            masked_jobs: false,
            masked_check: false,
            job_costs: false,
            masked_refuse_all: false,
            masked_tail_keys: true,
            active_passes: true,
            check_active_passes: cfg!(debug_assertions),
            kept: KeptPolicy::at(rate),
            keyframe_min_resting: GROUPED_MIN_RESTING,
            sig_every: 120,
        }
    }
}

/// `image`, of `physics` as it is now, as a whole keyframe (L3: held roots, an import's and a fork's first key).
///
/// Such an image is held past the scratch-and-back, so it drops its sharing bookkeeping ([`WorldImage::forget_marks`]):
/// restoring it marks everything written, and it pins no ring key's group images.
fn whole_key(mut image: WorldImage, physics: &PhysicsWorld) -> Arc<Keyframe> {
    image.forget_marks();
    Arc::new(Keyframe::Whole { image: Arc::new(image), step: physics.raw().step_index })
}

/// The bytes of `keys` for the kept policy's cap (L3): each key's own ([`Keyframe::bytes`]: shared groups counted in
/// every key that holds them, an upper bound), plus each grouped key's base once, unless one of the keys is that base
/// itself (@engine-architect's Q1 on the ring: a base held only by grouped keys is charged once while they hold it).
pub(crate) fn capped_bytes<'a>(keys: impl IntoIterator<Item = &'a Keyframe>) -> usize {
    let (mut sum, mut wholes, mut bases) = (0, BTreeSet::new(), BTreeMap::new());
    for k in keys {
        sum += k.bytes();
        match k {
            Keyframe::Whole { image, .. } => {
                wholes.insert(Arc::as_ptr(image) as usize);
            }
            Keyframe::Grouped(g) => {
                if let Some(b) = &g.base {
                    bases.insert(Arc::as_ptr(b) as usize, b.world_bytes().len());
                }
            }
        }
    }
    sum + bases.iter().filter(|(p, _)| !wholes.contains(*p)).map(|(_, b)| b).sum::<usize>()
}

/// The bytes `keys` hold, each whole image, base and group image counted once however many keys share it (the cost
/// probe's ring bytes, L3).
pub(crate) fn unique_bytes<'a>(keys: impl IntoIterator<Item = &'a Keyframe>) -> usize {
    let (mut images, mut groups) = (BTreeMap::new(), BTreeMap::new());
    for k in keys {
        match k {
            Keyframe::Whole { image, .. } => {
                images.insert(Arc::as_ptr(image) as usize, image.world_bytes().len());
            }
            Keyframe::Grouped(g) => {
                if let Some(b) = &g.base {
                    images.insert(Arc::as_ptr(b) as usize, b.world_bytes().len());
                }
                for s in g.groups.values() {
                    groups.insert(Arc::as_ptr(s) as usize, s.group().bytes());
                }
            }
        }
    }
    images.values().sum::<usize>() + groups.values().sum::<usize>()
}

/// A keyframe: the world model's snapshot and the physics image of the same instant. The image is shared, not copied,
/// by the ring, a grid frame's [`Taken`] and the snapshots held for roots. The ring's are E10's keyframes (L3): by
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
    heads: Vec<(ChainId, u64, EntryRef)>,
    /// The bodies the local member's own entries interacted with in this frame (3.4).
    mine: Vec<ObjectId>,
    /// Track R's observer (`ReplicaImpl::reach`): on for a live step with an observer, and whether it shadows.
    observe: bool,
    shadowing: bool,
    /// With masked jobs on, a live step logs each entry ([`LiveEntryLog`]) as the observer sees it.
    log_entries: bool,
    /// Each entry's identity, outcome and touched bodies, with the author whose hands and player it adds.
    seen: Vec<(reach_probe::Seen, Option<MemberKey>)>,
    /// The shadow's operations, as the physics takes them.
    shadow_ops: Vec<reach_probe::ShadowOp>,
}

/// A held root: the state at a cut with exactly its entries, kept apart from the ring.
struct Held<S> {
    frame: Frame,
    world: S,
    /// What the state stepped ([`Vector`]).
    vector: Vector,
    image: Arc<Keyframe>,
    /// The canonical physics transfer, and the world's id-free `physics_hash` then (`physics_global`, L1).
    transfer: Bytes,
    global: Hash,
    /// The physics world `image` belongs to (`ReplicaImpl::epoch`). The records and the transfer serve exports from
    /// any world, but the image restores only into its own.
    epoch: u64,
    /// What a vote's re-step stepped this state from, so a later one may resume from it; `None` for a root no vote
    /// computed.
    mark: Option<Mark>,
}

/// A kept final cut (S7 row 4b, piece 2; [`KeptPolicy`]): the floor's held, certified state when the floor moved onto
/// it, exactly the cut's entries and never a prediction's preview, with its canonical transfer.
struct Kept<S> {
    root: Hash,
    world: S,
    /// What the state stepped ([`Vector`]): the base rule compares it, and it alone. `valid` is a hint beside it:
    /// whether the state still holds every entry held now below its frame. Set when it is kept only if it held every
    /// one then ([`ReplicaImpl::move_floor`]), and cleared for good by any change reported below its frame since (even
    /// one refused as a protocol fault below the floor). The tail rests only on a valid state. A certified state
    /// that no longer holds everything is still the base for a set without the late entry: rung 1 at an older cut, an
    /// unmatched cut's re-step, a join served there (@fable-reviewer).
    vector: Vector,
    valid: bool,
    transfer: Bytes,
    global: Hash,
    /// The ring's keyframe at the cut's frame when it was grouped (L4 design 1.6): the image a masked job restores its
    /// reach from, sharing its resting groups with the ring and the other kept cuts. Optional: the byte cap drops it
    /// first, never the cut, which stays a whole base on its transfer. Restores only into this physics world
    /// (`ReplicaImpl::epoch`): an import drops it.
    image: Option<Arc<Keyframe>>,
}

/// What a held root's state was stepped from (5.3): the lineage it was computed on (`ReplicaImpl::lineage`) and the
/// digest of its cut's entries from the base to its frame ([`HISTORY`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    lineage: u64,
    history: Hash,
}

/// The physics transfer a take_root serialized, kept so that a snapshot of the same state never serializes or hashes it
/// again (5.4): the frame and root it was taken at, the transfer's bytes and the world's `physics_global` (its id-free
/// `physics_hash`). At a live grid frame it also keeps the keyframe the live history took there right after the
/// take_root, so a matched cut's snapshot never needs the ring, which thins it.
struct Taken<S> {
    frame: Frame,
    root: Hash,
    transfer: Bytes,
    global: Hash,
    key: Option<Key<S>>,
}

/// Every bound body's `BodyState` row, the canonical physics transfer's bytes and their check hash (`physics_rows`).
type PhysicsRows = (Vec<(ObjectId, BodyStateRow)>, Bytes, Hash);

/// The most grid frames whose transfer and keyframe the live history keeps for a matched cut there (5.4). Each is kept
/// until the floor passes its frame; past this many (finality stalled: an outage, a stuck member), the oldest goes,
/// and a cut there is re-stepped as in 5.3. A kept frame holds its transfer and, once the ring has thinned that
/// keyframe, its image alone, which is never larger than the transfer that serializes it: at most twice the transfer,
/// which is 1.57 MB at 500 balls (0.43 MB at 200), so 3.1 MB a frame and 50 MB for 16. Its world snapshot adds its own
/// copies of the columns the live state wrote since (a shared column is copied whole on its first write): at 500 balls
/// the `BodyState` and `Transform` columns are 32 kB and 40 kB, so with the hash cache's map about 0.1 MB a frame
/// more. That covers a vote or `finalize` 16 cut intervals late: 1.6 s on pe-app's grid (a cut every 6 frames at
/// 60 Hz).
const LIVE_KEPT: usize = 16;
/// (M2 F1) Signature frames whose heads the live history keeps: 300 signature frames, pe-agree's window.
const SIG_HEADS_KEPT: usize = 300;

/// (M2 F1) [`ReplicaImpl::sig_counts`], now S2's (v1.22).
pub use pe_seams::SigCounts;

/// (M2 F1) A signature frame's state: its absolute heads, and its root where a re-run's copy took it.
#[derive(Clone, Debug)]
struct SigState {
    heads: Vec<ChainHead>,
    root: Option<Hash>,
    /// The heads' set digest, taken once when the record is made: `sig_points` compares every record's with what was
    /// signed on each call (@fable-reviewer's F1c M2).
    digest: Hash,
}

impl SigState {
    fn new(heads: Vec<ChainHead>, root: Option<Hash>) -> SigState {
        let digest = digest_of(&heads);
        SigState { heads, root, digest }
    }
}

/// (M2 F1) The set digest of `heads` ([`pe_seams::set_digest`]).
fn digest_of(heads: &[ChainHead]) -> Hash {
    set_digest(heads.iter().map(|h| (h.chain, h.seq, h.entry)))
}

/// Whether `v` ends at `cut`'s heads: each chain's mark is the cut's head seq there (a chain the cut doesn't name
/// counts as head 0), and the cut names no chain `v` lacks, unless an import's base holds the rest. The fold's check
/// that a set folded for a cut ends at its heads (L1), and (A)'s test of the copy's vector where it passed the cut's
/// frame (the held-over item): a vector that does holds every entry the cut includes and no other.
fn names_heads(v: &Vector, cut: &Cut) -> bool {
    let head = |c: &ChainId| cut.heads.binary_search_by(|h| h.chain.cmp(c)).map_or(0, |i| cut.heads[i].seq);
    v.chains().all(|(c, m)| m.seq == head(c))
        && (v.base().is_some() || cut.heads.iter().all(|h| v.chain(&h.chain).is_some()))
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
/// default [`EntrySource::entries_for_cut`], whatever the inner source's own rule for cuts: [`ReplicaImpl::root_of_set`]
/// asks for a set, not for a cut of the vote's.
struct SetSource<'a>(&'a dyn EntrySource);

impl EntrySource for SetSource<'_> {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.0.final_cut()
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        self.0.entries_at(frame)
    }
    fn kept_from(&self) -> Frame {
        self.0.kept_from()
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
    fn horizon(&self) -> Option<Frame> {
        self.0.horizon()
    }
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.0.entries_spilled(frame)
    }
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.0.entries_held(frame)
    }
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        self.0.entries_past(heads, below)
    }
    fn held_from(&self) -> Option<Frame> {
        self.0.held_from()
    }
}

/// A re-run (P3): frames fed to the job per advance (about 2 s at 60 Hz; engine-architect's lazy feed), frames it
/// steps per advance while it runs on this thread, frames the base search folds per advance, and the job's own kept
/// states (one a second, the newest eight).
const RERUN_FEED_FRAMES: u64 = 120;
/// How far the feed runs ahead of the job's own frame (@fable-reviewer on P2-8's replica side): a long absence's
/// entries, read from the entry log on disk, never wait in the job's queue in memory, which is what that log exists to
/// avoid. Two ticks' feed: the job steps [`RERUN_STEP_FRAMES`] a tick, so it never waits on the feed.
const RERUN_FEED_AHEAD: u64 = 2 * RERUN_FEED_FRAMES;
const RERUN_STEP_FRAMES: u64 = 8;
const RERUN_FOLD_FRAMES: u64 = 600;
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
/// long gap. The copy keeps chasing, which is slow but never wrong; taking the result from a faster member is not
/// built (a v0.1.3 limit).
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

/// How a replica starts a re-run job from its state at a frame ([`ReplicaImpl::with_reruns`]).
type StartJob<W> = fn(&ReplicaImpl<W>, Frame) -> Option<crate::rerun::Seed>;

/// The seed of a re-run job from this replica's state at `k`: what the copy is built from, gathered here (cheap:
/// copy-on-write saves, a shared image, a registry snapshot), and the build itself, which runs where the job does.
fn start_rerun<W: WorldModel + Clone + 'static>(r: &ReplicaImpl<W>, k: Frame) -> Option<crate::rerun::Seed>
where
    W::Saved: 'static,
{
    let from = r.rerun_seed(k)?;
    let every = u64::from(r.rate.hz()).max(1);
    let dry = r.pending_dry.clone();
    let t = std::time::Instant::now();
    let mask = dry.as_ref().map(|d| r.mask_start(k, d));
    let mask_start_ns = u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
    Some(Box::new(move |cancel| {
        let started = std::time::Instant::now();
        let logged = dry.is_some();
        let offloop = move |r: ReplicaImpl<W>| {
            let mut copy = crate::offloop::OffLoop::of_replica(r);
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
            .with_setup(started, mask_start_ns);
        Some(Box::new(job) as Box<dyn Job>)
    }))
}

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

/// The kind of state a re-run job starts from ([`ReplicaImpl::base_kind`], counted in [`RerunCounts`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseKind {
    KeptGrouped,
    KeptWhole,
    Swapped,
    Derived,
    First,
    Ring,
}

/// Where a re-run's copy comes from ([`ReplicaImpl::rerun_seed`]): a kept final cut's transfer, or a keyframe's
/// image with a snapshot of the live world's registry.
enum SeedPhysics {
    Transfer(Bytes, Hash),
    Image(Arc<WorldImage>, Arc<pe_physics::RegistrySnapshot>),
    /// A ring key's, grouped or whole (L3): a grouped one seeds its base's world with its groups reassembled.
    Key(Arc<Keyframe>, Arc<pe_physics::RegistrySnapshot>),
}

/// A test hook's job wrapper ([`ReplicaImpl::with_job_wrapper`]).
pub type WrapJob = fn(Box<dyn Job>) -> Box<dyn Job>;

/// P6: a swapped-in copy's saved state below its swap frame, a follow-up's base ([`ReplicaImpl::rerun_seed`]).
struct RerunState<S> {
    world: S,
    image: Arc<WorldImage>,
    vector: Vector,
    /// The registry of the copy that saved `image`.
    registry: Arc<pe_physics::RegistrySnapshot>,
}

/// A re-run copy's makings, `Send`, built by [`CopyFrom::build`] off the live thread.
struct CopyFrom<W: WorldModel> {
    world: W,
    config: ReplicaConfig,
    saved: W::Saved,
    physics: SeedPhysics,
    frame: Frame,
    stale: Option<Frame>,
    vector: Vector,
    /// A fork of the live runner (P4b), when the live replica has one.
    runner: Option<Box<dyn ScriptRunner>>,
}

impl<W: WorldModel> CopyFrom<W> {
    /// The copy: this replica's settings, the saved world, a physics world from the transfer or the image, stepping
    /// `frame` next in scratch mode, with the live runner's fork (P4b; without one a world with scripts refuses to
    /// step, and the job fails). `cancel`: the job's thread's stop flag, which ends a wait for a script module the
    /// copy lacks; `None` on the live thread, which never waits (a set flag: the copy takes the modules already
    /// loaded, and otherwise doesn't step).
    fn build(self, cancel: Option<Arc<AtomicBool>>) -> Option<ReplicaImpl<W>> {
        let mut r = ReplicaImpl::new(self.world, self.config).ok()?;
        r.world.restore(&self.saved);
        let settings = r.world.settings();
        let config = physics_config(r.config.physics, &settings, settings.rate).ok()?;
        r.physics = match &self.physics {
            SeedPhysics::Transfer(bytes, global) => {
                let transfer = Transfer::from_bytes(bytes).ok()?;
                PhysicsWorld::from_transfer_hashed(config, &transfer, &global.0).ok()?
            }
            SeedPhysics::Image(image, snapshot) => PhysicsWorld::from_image_with(config, image, snapshot).ok()?,
            SeedPhysics::Key(key, snapshot) => PhysicsWorld::from_keyframe_with(config, key, snapshot).ok()?,
        };
        r.world.set_scratch(true);
        r.frame = self.frame;
        r.reached = self.frame;
        r.stale_rows = self.stale;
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
    let mut rows = Vec::with_capacity(digests.len());
    let own = |id: ObjectId| hands::is_hand(hands, id) || physics.is_player(id);
    for (id, digest) in digests.into_iter().filter(|(id, _)| !own(*id)) {
        let (linear, angular) = physics.velocity(id)?;
        let awake = physics.is_awake(id)?;
        let sleep_time = sleep_time_of(physics, id);
        rows.push((id, BodyStateRow { linear, angular, awake, sleep_time, digest: digest.0 }));
    }
    Ok(rows)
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
pub(crate) type KState<W> = (<W as WorldModel>::Saved, pe_physics::WorldImage, Vector);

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
        let k_state = k_world.and_then(|(world, vector)| Some((world, r.physics.adopt_image(&mut base).ok()?, vector)));
        let k_equal = k_state.as_ref().zip(twin.as_ref()).map(|((_, _, vector), t)| {
            let hash = |p: &PhysicsWorld| p.physics_hash().ok();
            hash(&base).is_some() && hash(&base) == hash(&t.physics) && *vector == t.vector
        });
        Ok((r, twin, base, counts, tail, (k_state, k_equal)))
    }
}

/// At most this many entries are held over (P4's item 0, L1): a removed author's leftovers, which no cut includes and
/// S3 may never void, can't grow it without bound.
const HELD_OVER_MAX: usize = 4096;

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

/// The digest of a cut's entries from the base up to a frame: for each frame in order, the count of the entries it
/// steps, then their ids in apply order.
const HISTORY: &str = "pe-replica.history";

/// The cut intervals of the newest votes whose cuts all keep their snapshots; past them, two per doubling of age (4.1).
const HELD_DENSE: u64 = 4;

/// Where a re-step for a root at a cut starts.
#[derive(Clone, Copy, Debug)]
enum Start {
    /// The newest ring keyframe at or before this frame.
    Ring(Frame),
    /// My root held at an earlier cut (5.3).
    Held(Hash),
}

/// One pass over a cut's entries from the base, with no physics (5.3).
struct Walk {
    /// The first frame whose live entries are not exactly the cut's (`first_difference`).
    difference: Option<Frame>,
    /// The digest of the cut's entries from the base up to each frame asked for, and up to the cut's frame. A frame
    /// past one no longer kept has none.
    digests: BTreeMap<Frame, Hash>,
}

/// C (v0.1.3, the 5-minute absence): a root at a cut worked on across calls, because its walk or its re-step doesn't
/// fit one call's budget. A member back from a long absence stepped live its own entries that a final cut far above
/// leaves out, so its root there is a re-step from the floor of a history it never simulated (17,568 frames at five
/// minutes, 1.17-1.65 s in one call; @diverge-eng's diagnostics, 2026-12-04). One at a time; @fable-reviewer's shape:
/// - The walk (the kept check, the first difference and the history digests, in one pass from the base) moves
///   [`ROOT_WALK_PER_FRAME`] frames for each frame of the call's allowance; the re-step steps at most the allowance.
/// - Between calls the scratch's state is saved here, and the live state is back; the records the re-step left for
///   `rebase_on_floor` (and its checks, events, activations and hits) wait here too.
/// - A cut's entries are fixed by its heads, so a change at or below the re-step's frame never changes the result:
///   the work is kept across changes (dropping it would livelock with a steadily late member). It is dropped on a
///   lineage or epoch change (an import, a swap), a replay start, a base that moved under the walk, or a cut no longer
///   asked for (two ticks unasked).
/// - A final cut's work displaces a vote's; while one runs, roots at other cuts answer `Pending`.
struct RootWork<S> {
    cut: Cut,
    /// For finalize (the cut is final), not a vote.
    finalizing: bool,
    /// A vote's: the walk keeps the history digests, and the re-step may resume from a held root (5.3).
    resume: bool,
    lineage: u64,
    epoch: u64,
    /// The tick (`root_ticks`) it was last asked for.
    asked: u64,
    /// The base the walk started from, its next frame, its running digest and marks, what it found.
    base: Frame,
    next: Frame,
    hasher: Hasher,
    marks: BTreeSet<Frame>,
    digests: BTreeMap<Frame, Hash>,
    /// The walk passed a frame the source has no entries for the cut at: no digest past it.
    walk_stopped: bool,
    difference: Option<Frame>,
    /// Once the walk is done: the re-step's start and the first differing frame, and its state between slices.
    plan: Option<(Start, Frame)>,
    /// The frame the re-step started from, once its first slice began.
    begun_at: Option<Frame>,
    scratch: Option<ScratchState<S>>,
}

/// A sliced re-step's state between calls (C).
struct ScratchState<S> {
    world: S,
    /// Held past the scratch-and-back, so without its sharing marks, as a held root's ([`whole_key`]).
    image: WorldImage,
    frame: Frame,
    stale: Option<Frame>,
    vector: Vector,
    records: BTreeMap<EntryRef, (StepRecord, Seen)>,
    checks: BTreeMap<Frame, BTreeMap<ObjectId, Option<BodyDigest>>>,
    events: BTreeMap<Frame, Vec<(ScriptEvent, Pos)>>,
    acts: BTreeMap<Frame, Vec<Activation>>,
    hits: BTreeMap<Frame, Vec<Hit>>,
}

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

/// C: why a root's work was dropped (@fable-reviewer's review 1: each drop names itself).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootDrop {
    /// Not asked for three ticks.
    Unasked,
    Lineage,
    Epoch,
    /// A replay began.
    Replay,
    /// A final cut's work took its place.
    Displaced,
    /// The base moved under a walk.
    BaseMoved,
    /// A live change below a final cut's begun re-step (its records for `rebase_on_floor` start there).
    ChangedBelow,
    /// Its walk or re-step answered an error.
    Error,
}

/// C: a vote's root finished in a call for another cut (carried), kept for its own cut's vote while the lineage and
/// epoch it was taken in stand. Never served to finalize, which re-steps from the first difference for
/// `rebase_on_floor` (@fable-reviewer's review 1).
#[derive(Clone, Copy, Debug)]
struct RootDone {
    cut: CutRef,
    root: Hash,
    lineage: u64,
    epoch: u64,
}

/// C: the distance from the base to a cut (6 s at 60 Hz) up to which a root stays inline in one call, as before C.
const ROOT_INLINE_FRAMES: u64 = 360;

/// C: walk frames per frame of a root's allowance, at least. Once its cost a frame is known, the walk also reads for
/// the allowance's time (frames x cost a frame), paid from the same reserve, since time is time (@fable-reviewer): a
/// read costs microseconds, so a far-behind member's walk ends in a few ticks. The floor keeps the walk moving when a
/// read costs more than the allowance's time: at n = 2 with nothing final for 5 minutes, pe-agree rebuilt a cut's
/// whole entry set on the tick's first read, and a time-only walk read about 1 frame a tick, so no vote's walk ended
/// within its proposal's life and finality never came back (2026-12-04, c9).
const ROOT_WALK_PER_FRAME: u64 = 16;

/// The newest cut finalized here, and my root at it.
struct Floor {
    cut: Cut,
    root: Hash,
}

/// Rung 1 under way: the live history is rebuilt from `Cv`, with exactly the cut's entries below its frame.
struct Replay {
    cut: Cut,
    root: Option<Hash>,
}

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
    /// `None` until the first finalize; frame 0 is the floor until then.
    floor: Option<Floor>,
    /// My last agreed cut, and my root there.
    cv: Option<(Cut, Hash)>,
    ring: Ring<Key<W::Saved>>,
    /// Roots at cut-grid frames of the live history, from the floor.
    live: BTreeMap<Frame, Hash>,
    /// The transfers the live history's take_roots serialized at its grid frames from the floor, each with the keyframe
    /// taken there, for at most [`LIVE_KEPT`] frames (5.4).
    live_transfers: BTreeMap<Frame, Taken<W::Saved>>,
    /// The newest grid frame whose `BodyState` rows the world model lacks, as [`Key::stale`] (E3).
    stale_rows: Option<Frame>,
    /// The first frame whose live state a late pose's preview wrote ([`Self::preview_late_poses`]; pe-app's coalescer,
    /// @ticket:primordial-engine/pe-app-drain-strike-test-fails-on-a-loaded-machi): from there up the live history is
    /// no cut's, as under my own predicted code (C4), until a rollback, swap or import replaces it from a state that
    /// never had the preview.
    set_from: Option<Frame>,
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
    /// The last `take_root`'s parts, with a probe (crate::costs): the physics rows and transfer, the write into the
    /// world model with its tree cache refresh, and the root's hash.
    root_split: [u64; 3],
    /// The transfer the last take_root serialized, until the live history or a snapshot of that state takes it.
    taken: Option<Taken<W::Saved>>,
    /// The ids of the entries each live frame stepped, in apply order, from the floor.
    stepped: BTreeMap<Frame, Vec<EntryRef>>,
    outcomes: BTreeMap<EntryRef, (Frame, Outcome)>,
    held: BTreeMap<Hash, Held<W::Saved>>,
    /// The kept final cuts, by frame (S7 row 4b, piece 2), and their transfers' bytes.
    kept: BTreeMap<Frame, Kept<W::Saved>>,
    kept_bytes: usize,
    /// Kept final cuts whose live keyframe was gone at `move_floor` (a cap pushed its hold out), so the held whole
    /// snapshot was kept there: a lost chance for a grouped kept key, not a fault.
    kept_key_unheld: u64,
    /// Kept cuts' images the byte cap dropped ([`Kept::image`]).
    kept_images_dropped: u64,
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
    replay: Option<Replay>,
    /// The last rung-1 replay that finished, and its root: asked again, it answers at once.
    replayed: Option<(CutRef, Hash)>,
    /// The cuts a rung-1 replay was asked for that are not final yet: a root split's (divergence.md 5). While the
    /// episode lasts, a peer may fetch my root at the split's cut (11.1 there), so its snapshot is never thinned (4.1).
    split_cuts: BTreeSet<CutRef>,
    /// The cut of my last import (rung 2 or joining) and my root there, until the floor reaches it. The replica
    /// keeps no history below it: its physics world is new, and older keyframes cannot be restored into it.
    imported: Option<(CutRef, Hash)>,
    /// Row B (v0.1.3's joiner refresh, the design note's 4): the last import's frame (kept after `finalize` clears
    /// `imported`) and its cut heads, by chain; the entries past
    /// them stamped below its frame that came since (chain -> lowest such seq), which the imported state lacks; and the
    /// newest cut asked of me that includes one (`Replica::refresh_wanted`). Such a cut gets no root of mine until an
    /// import at or past it brings them (never a wrong root, never a fault).
    import_at: Option<Frame>,
    import_heads: BTreeMap<ChainId, u64>,
    /// (M2 F1) The last import's heads with their entry ids: the base a state's absolute heads build on (design note
    /// 2.2, "it must be absolute").
    import_chain_heads: Vec<ChainHead>,
    /// (M2 F1) The root of the state my last import installed, the base its vectors count from: kept after the
    /// import's cut goes final (`imported` is cleared then), so an imported member keeps recording (M1).
    import_root: Option<Hash>,
    /// (M2 F1) Each chain's author, from the entries stepped here or fed to a re-run's copy (M3).
    chain_authors: BTreeMap<ChainId, MemberKey>,
    /// (M2 F1) Signature frames passed without a record (heads that couldn't be made absolute), records dropped for a
    /// root that can't be had, and `root_of_set` answers refused for a state whose heads aren't the set asked for.
    sig_counts: SigCounts,
    /// (M2 F1) Per signature frame the live history stepped into, its state's absolute heads there, the newest
    /// [`SIG_HEADS_KEPT`] kept, with the root where a re-run's copy took it. A re-step through the frame, or a re-run
    /// that passed it, records it again.
    sig_heads: BTreeMap<Frame, SigState>,
    /// (M2 F1) The set digest this member last signed at each signature frame.
    sig_signed: BTreeMap<Frame, Hash>,
    lacked: BTreeSet<(ChainId, u64, Frame)>,
    refresh_cut: Option<Cut>,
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
    /// A replay that ended at a frame no longer kept, and what it answers when asked again: `NotKept` below the floor
    /// (abandoned), `Damaged` at or above it when its cut's root needed that frame (S2 v1.2 round 3).
    lost: Option<(CutRef, RootError)>,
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
    /// C: the root worked on across calls, the frames it may step this tick, its credit toward a slice (the tick's
    /// reserve, banked while it sits out), the ticks counted, and the measured pause (ns) and frame (ns) costs.
    root_work: Option<RootWork<W::Saved>>,
    root_allow: u64,
    root_credit: u64,
    root_ticks: u64,
    /// The tick a root was last asked for, any cut (C: work is dropped only when nothing asks for roots).
    root_any_asked: u64,
    /// The tick finalize last asked for a root on this path (C: votes wait while a final cut's root is worked on).
    root_final_asked: Option<u64>,
    /// A root a carried work finished for a cut not asked in that call, until its cut is asked (C).
    root_done: Option<RootDone>,
    /// C: the cut and first frame of the last final cut's root a sliced re-step gave, for finalize's check that its
    /// fresh first difference isn't below it (the re-step's records start there).
    root_final_start: Option<(CutRef, Frame)>,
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
    lost_refused_at: Option<Frame>,
    /// Frames one call may step.
    budget: u64,
    view: Arc<FrameView>,
    counters: ViewCounters,
    /// Refused physics calls, requests below the floor, and other faults that 3.1 reports instead of panicking.
    faults: u64,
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
    /// Spans `[g, floor)` that a `finalize` re-based on the cut-exact floor: S3's change report inside one is expected
    /// once, at the next `advance` (@design-reviewer).
    excused: Vec<(Frame, Frame)>,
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
    /// With swaps on (P4): the entries I recorded that a final cut left out but nothing voided, by entry, with their
    /// frame. At most [`HELD_OVER_MAX`]; one whose frame S3 no longer keeps goes as `Unknown` (L1). A later cut may still include one (a late entry, re-run and swapped in), so none of them is `Dropped`
    /// until S3 voids it (@engine-architect's item 0: pe-api re-sends its own `Late` voids). The flag: a cut that
    /// includes it has started its re-run ([`Self::rerun_root`]).
    held_over: BTreeMap<EntryRef, (Frame, Seen, bool)>,
    /// [`HELD_OVER_MAX`], lowered by a test.
    held_over_max: usize,
    /// The frame up to which a rung-2 import has recorded `Unknown`, so a later import never repeats an entry.
    unknown_to: Frame,
    /// The frame of the final cut where my root first differed, or could not be computed, since I last agreed: the
    /// view's `Health::Repairing { since }` (S5 v1.5).
    repairing_since: Option<Frame>,
    /// How this replica starts a re-run job (P3): set by [`Self::with_reruns`], for a world model that is `Clone`.
    /// Without it a change below the floor stays the protocol fault it was before P3.
    rerun_start: Option<StartJob<W>>,
    /// `Some` to run each job on a thread of its own ([`Self::with_threaded_reruns`]), with the hook it runs first.
    rerun_thread: Option<Option<fn()>>,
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
    /// P6: the swapped-in copies' own saved states below their swap frames, by frame (world save, physics image,
    /// vector, and the registry of the copy that wrote the image: each copy's physics has its own, so after
    /// back-to-back swaps an older copy's states need theirs). Bases for the follow-up, which would otherwise start
    /// below the previous run's late entries: the live states there lack them.
    rerun_states: BTreeMap<Frame, RerunState<W::Saved>>,
    /// The set's vector folded from the tail (P3's base search, kept between jobs; fable's point 2): the next frame
    /// to fold and the vector below it, and the vectors at the frames of the states kept when the fold passed them.
    fold: Option<(Frame, Vector)>,
    fold_marks: BTreeMap<Frame, Vector>,
    reruns: RerunCounts,
    last_rerun: Option<RerunDone>,
    /// A late entry below the floor that the live line lacks, until P4 swaps the copy in: the cuts the job covers are
    /// then rooted by vector ([`Self::rerun_root`]).
    rerun_late: bool,
    /// The lowest change a re-run couldn't start for (no base) or lost (a failed job's base and follow-up), until a job
    /// starts from a base at or below it, or an import or a replay cancels the re-run's state: meanwhile the covered
    /// cuts go to rung 2 ([`Self::rerun_root`]).
    rerun_lost: Option<Frame>,
    /// The set's vector at the job's base, the roots its copy took, the covered cuts' set vectors, and the cuts asked
    /// of it.
    rerun_base_vector: Vector,
    rerun_roots: BTreeMap<CutRef, Hash>,
    cut_vectors: BTreeMap<CutRef, Vector>,
    /// C: the newest covered cut whose set `rerun_root_at` folded, with that vector; the next cut's fold goes on from
    /// it while `cut_vectors` still holds it.
    fold_last: Option<(Cut, Vector)>,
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
    /// Test hook ([`Self::with_rebase_below_t`]): a re-base below a standing T rolls the live line back to the floor
    /// again, as before (ii), so fix (i)'s backstop keeps a row.
    rebase_below_t: bool,
    /// The spans of re-bases whose excuse lapsed unused (the newest few), for [`RerunCounts::excuse_lapsed`].
    excused_lapsed: Vec<(Frame, Frame)>,
    /// The span `[floor, T)` a re-base below a standing T kept on the swap's line ((ii)): its live state differs from a
    /// cut made before the late entries though its stepped ids match one, so `finalize` counts it as a difference
    /// ([`Self::kept_line_from`]; a second such cut re-bases too), and a later floor move onto a frame there finds no
    /// live key by design, not a refused hold ([`Self::kept_key_unheld`]). It ends with the re-run.
    kept_line: Option<(Frame, Frame)>,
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
    /// (ii), back-to-back swaps: each replaced swap's T whose replacing job started above it, with that T's held root
    /// and the replacing job's base. The cut-grid frames between are in neither swap's passed frames: a cut there
    /// roots from that held state (C2', [`Self::root_in_gap`]), and the earlier T's own cut, rooted from the carried
    /// record, puts it at the floor (`finalize_rerun`). Kept by `release`; each goes once the floor reaches its base,
    /// and all at `end_swap` and `cancel_rerun`.
    rerun_bases: BTreeMap<Frame, (Hash, Frame)>,
    /// (ii): per gap (keyed by its T), the newest state C2' stepped to there (its frame and held root): the next cut
    /// in the gap starts there, so a run of cuts costs about the gap once (@engine-architect's condition).
    gap_cursor: BTreeMap<Frame, (Frame, Hash)>,
    /// A floor below the swap whose cut holds the late entries, and the copy's vector there (finalize_rerun): every
    /// covered cut is then held.
    rerun_held_floor: Option<(Frame, Vector)>,
    /// The live line was rolled back below a standing swap's T (`roll_back` to a key below T: `rebase_on_floor` on a cut
    /// below T that lacks the late entries, or a roll-back whose key at T the ring's trim dropped): its keys at and above
    /// T are no longer the swap's, so the floor's next move onto a held state at or above T re-bases the live line there
    /// (glue item, fault 1). Cleared by that re-base, the floor reaching T, the next swap and `cancel_rerun`.
    rerun_live_rebased: bool,
    /// The last swap's frame and the lowest late entry the swaps since `Cv` installed: while `Cv` is below that frame
    /// and above that entry, its held state lacks an entry every later cut holds, so rung 1 can't replay from it. After
    /// a refused swap the frame is `u64::MAX`: until an import (`cancel_rerun` clears it).
    cv_lacks_late: Option<(Frame, Frame)>,
    /// The lowest frame a late entry was reported at since the job started: the swap's records from it up are
    /// installed.
    rerun_low: Frame,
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
    /// The frame's logic stages' reconciles, for the observer's shadow (filled only while it shadows).
    shadow_logic: Vec<reach_probe::ShadowOp>,
    /// What the hand sync's active passes keep from step to step (`ReplicaConfig::active_passes`).
    passes: hands::Passes,
    /// The frame the live history stopped at for want of a runner, so that each stop counts one fault; cleared once a
    /// live step passes it (@engine-architect's Low 2 on 4ac9019f).
    refused_at: Option<Frame>,
    /// The same for the re-steps off the live history (`root_at_cut`'s scratch), kept apart from the live one.
    scratch_refused_at: Option<Frame>,
    /// An off-loop copy's wait for a script module it lacks (P4b): its cancel flag. Before a scratch step, each
    /// module of a script active in the frame must be held; one that isn't is waited for, and a wait that ends without
    /// it leaves the frame not stepped (a set flag never waits).
    module_wait: Option<Arc<AtomicBool>>,
    /// Each frame's script effects from its latest live step, until the next publication (S5).
    fx: BTreeMap<Frame, Vec<Effect>>,
    /// The keys of the effects a view has carried, per frame: a key carried is never carried again (D6).
    played: BTreeMap<Frame, BTreeSet<EffectKey>>,
    /// The frames stepped live since the last publication, whose effects the next view compares.
    fx_stepped: BTreeSet<Frame>,
    /// Keys a view carried for frames a history off the live steps replaced (a rung-2 import), retracted in the next
    /// view (@engine-architect's Low 3 on 4ac9019f).
    retract: Vec<EffectKey>,
    /// The script events of the frames `root_at_cut`'s scratch re-stepped, for a rebase on that history.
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
    /// The activation records of the frames `root_at_cut`'s scratch re-stepped, for a rebase on that history.
    scratch_acts: BTreeMap<Frame, Vec<Activation>>,
    /// Each frame's collision hits from its latest live step, until a view at a later frame publishes them (S5 v1.11):
    /// a re-step of the frame replaces them, and a frame whose latest step had none has no entry.
    hits: BTreeMap<Frame, Vec<Hit>>,
    /// The lowest frame live-stepped since the last publication: the next view's `hits_from` (S5 v1.11).
    hits_low: Option<Frame>,
    /// The collision hits of the frames `root_at_cut`'s scratch re-stepped, for a rebase on that history.
    scratch_hits: BTreeMap<Frame, Vec<Hit>>,
    script_counts: ScriptCounts,
    /// The scripts its last live logic step didn't run, with the runner's reason ([`Replica::script_notes`]).
    not_run: BTreeMap<[u8; 32], String>,
    /// The runner's order inputs last given out, and the copy with `not_run` merged in ([`Replica::script_notes`]):
    /// merged again only when either changes.
    order_inputs: std::sync::Mutex<Option<(Arc<pe_seams::replica::OrderInputs>, Arc<pe_seams::replica::OrderInputs>)>>,
    /// Per module, the first live frame stepped with its row active and the module missing: the frames from there
    /// are wrong here until stepped again with it ([`Replica::vote_holds`]). Dropped by a rollback to at or below the
    /// frame (the re-step records again if it's still missing) and by an import.
    missing_from: BTreeMap<Hash, Frame>,
}

/// What the replica keeps of an entry it made a change record for, until `final_frame` passes its frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    author: MemberKey,
    class: Class,
    chain: ChainId,
    seq: u64,
}

impl Seen {
    fn of(e: &SignedEntry) -> Seen {
        Seen { author: e.entry.author, class: e.entry.class, chain: e.entry.chain, seq: e.entry.seq }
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

/// What re-steps off the live history (`root_at_cut`'s scratch) counted.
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
    /// ([`AbsentBlobs`]).
    pub fn new(mut world: W, config: ReplicaConfig) -> Result<ReplicaImpl<W>, PhysicsError> {
        world.set_local(config.local);
        let masked = config.masked_jobs;
        let settings = world.settings();
        let mut physics = PhysicsWorld::new(physics_config(config.physics, &settings, settings.rate)?)?;
        let mut unbuilt = 0;
        let mut absent = AbsentBlobs::default();
        for id in world.physical() {
            match world.body(id) {
                Ok(Some(row)) => {
                    unbuilt += u64::from(physics.add_body(id, &bodies::desc(&row, settings.origin)).is_err())
                }
                Err(Unbuildable::BlobAbsent { blob }) => absent.note(Frame(0), id, blob),
                Ok(None) | Err(_) => unbuilt += 1,
            }
        }
        let domain = world.domain();
        let passes = if config.active_passes {
            hands::Passes::active(config.check_active_passes)
        } else {
            hands::Passes::full()
        };
        let mut r = ReplicaImpl {
            world,
            physics,
            domain,
            rate: settings.rate,
            dt: 1.0 / settings.rate.hz() as f32,
            origin: settings.origin,
            config,
            frame: Frame(0),
            reached: Frame(0),
            vector: Vector::default(),
            horizon: None,
            horizon_regressions: 0,
            horizon_violations: 0,
            reported_tail: None,
            derived: BTreeMap::new(),
            derived_bytes: 0,
            first: None,
            floor: None,
            cv: None,
            ring: Ring::new(),
            live: BTreeMap::new(),
            live_transfers: BTreeMap::new(),
            stale_rows: None,
            set_from: None,
            previewed: 0,
            body_targets: BTreeMap::new(),
            root_split: [0; 3],
            taken: None,
            stepped: BTreeMap::new(),
            outcomes: BTreeMap::new(),
            held: BTreeMap::new(),
            kept: BTreeMap::new(),
            kept_bytes: 0,
            kept_key_unheld: 0,
            kept_images_dropped: 0,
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
            replay: None,
            replayed: None,
            split_cuts: BTreeSet::new(),
            imported: None,
            import_at: None,
            import_heads: BTreeMap::new(),
            import_chain_heads: Vec::new(),
            import_root: None,
            chain_authors: BTreeMap::new(),
            sig_counts: SigCounts::default(),
            sig_heads: BTreeMap::new(),
            sig_signed: BTreeMap::new(),
            lacked: BTreeSet::new(),
            refresh_cut: None,
            served: Vec::new(),
            epoch: 0,
            lineage: 0,
            lost: None,
            stuck_at: None,
            unkept_met: None,
            spill_checked_to: Frame(0),
            root_work: None,
            root_allow: u64::MAX,
            root_credit: 0,
            root_ticks: 0,
            root_any_asked: 0,
            root_final_asked: None,
            root_done: None,
            root_final_start: None,
            root_costs: (0.0, 0.0),
            root_stats: RootStats::default(),
            spill_reads: AtomicU64::new(0),
            lost_refused: 0,
            lost_refused_at: None,
            budget: u64::MAX,
            view: Arc::new(empty_view(domain)),
            counters: ViewCounters::default(),
            faults: unbuilt,
            rollbacks_above_reached: 0,
            live_faults_in_step: 0,
            stopped: 0,
            scratch: Scratch::default(),
            scratch_records: BTreeMap::new(),
            excused: Vec::new(),
            corrected: BTreeSet::new(),
            away: BTreeSet::new(),
            blocked: BTreeMap::new(),
            checks: BTreeMap::new(),
            scratch_checks: BTreeMap::new(),
            interactions: InteractionChecks::default(),
            absent,
            pending: Vec::new(),
            recorded: BTreeMap::new(),
            held_over: BTreeMap::new(),
            held_over_max: HELD_OVER_MAX,
            unknown_to: Frame(0),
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
            shadow_logic: Vec::new(),
            passes,
            refused_at: None,
            scratch_refused_at: None,
            module_wait: None,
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
            rerun_thread: None,
            rerun_wrap: None,
            swapped: None,
            rerun: None,
            rerun_fed: Frame(0),
            rerun_base: Frame(0),
            rerun_pending: None,
            rerun_followup: None,
            rerun_states: BTreeMap::new(),
            fold: None,
            fold_marks: BTreeMap::new(),
            reruns: RerunCounts::default(),
            last_rerun: None,
            rerun_late: false,
            rerun_lost: None,
            rerun_base_vector: Vector::default(),
            rerun_roots: BTreeMap::new(),
            cut_vectors: BTreeMap::new(),
            fold_last: None,
            cut_vectors_t: BTreeMap::new(),
            stranded_cuts: BTreeMap::new(),
            stranded_alone: BTreeSet::new(),
            rerun_wanted: BTreeSet::new(),
            rerun_install: None,
            swap_at_floor: false,
            rebase_below_t: false,
            excused_lapsed: Vec::new(),
            kept_line: None,
            swap_kept: SwapKept::default(),
            kept_corrected: None,
            swap_within: None,
            rerun_floor: None,
            rerun_passed: BTreeMap::new(),
            rerun_bases: BTreeMap::new(),
            gap_cursor: BTreeMap::new(),
            rerun_held_floor: None,
            rerun_live_rebased: false,
            cv_lacks_late: None,
            rerun_low: Frame(u64::MAX),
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
        };
        let root = r.is_cut_frame(Frame(0)).then(|| r.take_root());
        r.keyframe(Frame(0));
        if let Some(root) = root {
            r.live.insert(Frame(0), root);
            r.keep_live_transfer();
        }
        r.ring.pin([Frame(0)]);
        r.first = r.ring.get(Frame(0)).cloned().map(|k| (Frame(0), k));
        r.publish();
        Ok(r)
    }

    /// The world model, for reads (tests, the harness).
    pub fn world(&self) -> &W {
        &self.world
    }

    /// The physics world, for reads (tests, diagnostics).
    pub fn physics(&self) -> &PhysicsWorld {
        &self.physics
    }

    /// Faults counted so far.
    pub fn faults(&self) -> u64 {
        self.faults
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

    /// The floor moved onto the final cut at `at` with root `root`: keep it if [`KeptPolicy`] says so, from its held
    /// state (the certified one, never the live history's keyframe, which may carry a preview), and trim.
    fn keep_final(&mut self, at: Frame, root: Hash, valid: bool) {
        let policy = self.config.kept;
        let due = at >= self.kept_due();
        if due && let Some(h) = self.held_here(&root) {
            let image = self.l4log.is_some().then(|| h.image.clone());
            let ring = self.l4log.is_some().then(|| {
                (self.ring.get(at).map(|k| k.image.clone()))
                    .or_else(|| self.live_transfers.get(&at).and_then(|t| t.key.as_ref()).map(|k| k.image.clone()))
            });
            // The ring's keyframe here, when grouped: the live one `move_floor` kept, or none.
            let grouped = self.ring.get(at).map(|k| k.image.clone()).filter(|i| matches!(**i, Keyframe::Grouped(_)));
            let kept = Kept {
                root,
                world: h.world.clone(),
                vector: h.vector.clone(),
                valid,
                transfer: h.transfer.clone(),
                global: h.global,
                image: grouped,
            };
            self.kept_bytes += kept.transfer.len();
            if let (Some(r), Some(image)) = (self.l4log.as_deref_mut(), image) {
                r.kept(at, kept.transfer.len(), image, ring.flatten(), self.kept.keys().copied());
            }
            self.kept.insert(at, kept);
            // One state per slot (@fable-reviewer): a certified state replaces a derived one in its slot, except the
            // state at the tail, which the source keeps entries from (@engine-architect's M3).
            let every = policy.every.max(1);
            let slot = Frame(at.0 / every * every);
            let tail = self.tail();
            let gone: Vec<Frame> =
                self.derived.range(slot..Frame(slot.0 + every)).map(|(f, _)| *f).filter(|f| *f != tail).collect();
            for f in gone {
                self.drop_derived(f);
            }
        }
        let oldest = Frame(at.0.saturating_sub(policy.window));
        // While the horizon is `Some`, the newest state at or below it stays whatever the window and the cap say
        // (@fable-reviewer): a long silence pins it older than the window.
        // Over the byte cap, the kept cuts' images go first, oldest first (a kept cut is worth more as a whole base than
        // its image is for masking, @engine-architect), then the derived states: the certified ones serve votes, rung
        // 1 and joins.
        while self.kept_bytes + self.derived_bytes + self.kept_image_bytes() > policy.max_bytes {
            let Some(k) = self.kept.values_mut().find(|k| k.image.is_some()) else { break };
            k.image = None;
            self.kept_images_dropped += 1;
        }
        self.trim_derived();
        let tail = self.horizon.is_some().then(|| self.tail());
        while self.kept.len() > 1 {
            let Some(f) = self.kept.keys().copied().find(|f| Some(*f) != tail) else { break };
            if f >= oldest && self.kept_bytes + self.derived_bytes + self.kept_image_bytes() <= policy.max_bytes {
                break;
            }
            let k = self.kept.remove(&f).expect("present");
            self.kept_bytes -= k.transfer.len();
        }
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
        // A held-over entry of mine whose re-run hasn't started: a later cut may still include it, and the cut that
        // does starts its re-run from its frame, at or above the tail only ([`Self::rerun_root`]). So the tail stays at
        // or below it, and the source keeps its frame. The horizon doesn't hold the tail there: my own entries are
        // known here. Before this, a member back from 8 s dark on a slow machine had its tail pass its 548 held-over
        // dark poses (179-640) to 642. The source dropped those frames (settle then gave them `Unknown`), the later
        // cuts that included them started no re-run, and no cut from 726 on was ever rooted: finality stopped at 654
        // (pe-app's dark row, 2026-12-01). Each joins at or above the tail of its time ([`Self::settle`] holds over
        // frames at or above my last agreed cut's), so the tail never goes back for one.
        let held_over = (self.held_over.values()).filter(|(_, _, started)| !started).map(|(f, ..)| *f).min();
        let waiting = [self.rerun_pending, self.rerun_followup, feeding, held_over].into_iter().flatten().min();
        let h = waiting.map_or(h, |w| h.min(w)).min(floor);
        // The tail's state is always a valid base for what the source holds (v0.1.3's cliff, the 40 s row's member 1;
        // @engine-architect and @fable-reviewer): the fold's mark at its frame is the authority where it has one, the
        // state's own flag otherwise ([`Self::tail_valid`]). A kept final cut that left out an entry held below it is
        // no base for that entry's later re-runs, so the tail doesn't rest on one: before this, a member's tail rose to
        // such a cut while another member's backlog was still arriving in chunks, and the next chunk found no base at
        // or above it (lost, then rung 2). The tail never goes back below the one the source was told: if the state
        // under it stops being valid (a change below it), it stays, and that change takes the lost path as before.
        let kept =
            (self.kept.range(..=h).rev()).find(|(f, k)| self.tail_valid(**f, &k.vector, k.valid)).map(|(f, _)| *f);
        let derived =
            (self.derived.range(..=h).rev()).find(|(f, k)| self.tail_valid(**f, &k.vector, true)).map(|(f, _)| *f);
        let first = self.first.as_ref().map(|(f, _)| *f);
        let at_or_below = first.filter(|f| *f <= h);
        let valid = [kept, derived, at_or_below].into_iter().flatten().max().or(first).unwrap_or(floor);
        valid.max(self.reported_tail.unwrap_or(Frame(0))).min(floor)
    }

    /// Whether a kept state at `k` with `vector` can be the tail: equal to the fold's mark there (the held set's
    /// vector), where the fold has one; otherwise `flag`, its validity since it was made (a derived state's always,
    /// as a change below one drops it; a kept final cut's from its birth, [`Self::move_floor`], until a change below
    /// it).
    fn tail_valid(&self, k: Frame, vector: &Vector, flag: bool) -> bool {
        self.fold_marks.get(&k).map_or(flag, |m| m == vector)
    }

    /// Keyframes the ring's trim let go (P2): while the horizon is `Some`, one per [`KeptPolicy`] slot from the tail
    /// up becomes a derived state, unless a kept final cut or a derived state already holds the slot, my own
    /// predicted code commit covers its frame (C4: such a keyframe holds the preview), or its world model lacks a grid
    /// frame's rows (`Key::stale`, E3): the keyframe `catch_up_rows` would write them from may be gone by the time a
    /// re-run starts there (@fable-reviewer). Derived states are made above the floor too, from keys the age policy
    /// thins in a stall. None above a late entry while its re-run is under way, before the swap: the live line's
    /// keyframe there lacks it, so it is no base for anything that follows, and a derived state is valid by its birth
    /// (the valid tail's feed gap, as for a kept cut in [`Self::move_floor`]). Nor below the swap's T while it stands:
    /// the old line's keys in [floor, T) stay in the ring until the next final cut drops them, and the age trim can
    /// hand them over first; they lack the late entries too (@fable-reviewer's Low). Nor above a held-over entry of
    /// mine whose re-run hasn't started: the live line was re-based without it, so the keyframe lacks it, as a kept cut
    /// above it does ([`Self::move_floor`]; @neon-reviewer).
    fn derive(&mut self, dropped: Vec<(Frame, Key<W::Saved>)>) {
        if self.horizon.is_none() {
            return;
        }
        let every = self.config.kept.every.max(1);
        let tail = self.tail();
        for (k, key) in dropped {
            if k < tail || self.preview_at_or_below(k) || key.stale.is_some() || key.set {
                continue;
            }
            let held_over = (self.held_over.values()).any(|(f, _, started)| !started && k > *f);
            if (self.rerun_late && k > self.rerun_low) || self.rerun_floor.is_some_and(|(t, _)| k < t) || held_over {
                continue;
            }
            let slot = Frame(k.0 / every * every)..Frame(k.0 / every * every + every);
            if self.derived.range(slot.clone()).next().is_some() || self.kept.range(slot).next().is_some() {
                continue;
            }
            self.derived.insert(k, key);
            self.derived_bytes = capped_bytes(self.derived.values().map(|k| &*k.image));
        }
        self.trim_derived();
    }

    /// The kept policy's window, from the present, and its byte cap, applied to the derived states; the one at the
    /// tail stays.
    fn trim_derived(&mut self) {
        let policy = self.config.kept;
        let tail = self.tail();
        let oldest = Frame(self.frame.0.saturating_sub(policy.window));
        let old: Vec<Frame> = self.derived.keys().copied().filter(|&k| k != tail && k < oldest).collect();
        for k in old {
            self.drop_derived(k);
        }
        while self.kept_bytes + self.derived_bytes > policy.max_bytes {
            let Some(k) = self.derived.keys().copied().find(|&k| k != tail) else { break };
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
    fn rerun_change(&mut self, f: Frame, source: &dyn EntrySource) {
        if f < self.base_frame() || self.rerun_floor.is_some_and(|(t, _)| f < t) {
            self.rerun_late = true;
        }
        self.rerun_low = self.rerun_low.min(f);
        // The covered cuts' set vectors above `f` may change.
        self.cut_vectors.retain(|c, _| c.frame <= f);
        // The fold's vectors above `f` no longer hold.
        self.fold_marks.retain(|k, _| *k <= f);
        if self.fold.as_ref().is_some_and(|(at, _)| *at > f) {
            self.fold = self.fold_marks.iter().next_back().map(|(k, v)| (*k, v.clone()));
        }
        let Some(job) = self.rerun.as_mut() else {
            self.rerun_pending = Some(self.rerun_pending.map_or(f, |p| p.min(f)));
            return;
        };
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
        self.rerun_followup = Some(self.rerun_followup.map_or(f, |g| g.min(f)));
    }

    /// P6: the running job ended (swapped in, stale, or run to the present): the changes it passed over start one
    /// follow-up job, from the lowest.
    fn start_followup(&mut self) {
        if let Some(f) = self.rerun_followup.take() {
            self.followup_start = true;
            self.rerun_late = true;
            self.rerun_low = self.rerun_low.min(f);
            self.rerun_pending = Some(self.rerun_pending.map_or(f, |p| p.min(f)));
        }
    }

    /// Each advance (P3): fold towards a pending change and start its job once the base is found, feed the running
    /// job a bounded batch of frames, and step it a bounded number (on this thread until the job has its own).
    fn rerun_tick(&mut self, present: Frame, source: &dyn EntrySource) {
        if self.rerun_start.is_none() || self.horizon.is_none() {
            return;
        }
        if let Some(f) = self.rerun_pending
            && self.rerun_fold(f, source).unwrap_or_else(|| {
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
                false
            })
        {
            self.rerun_pending = None;
            self.start_rerun_at(f, source);
        }
        // The held set's vector at the floor, for the covered cuts' line ([`Self::rerun_root`]): the same fold, on to
        // the floor, within the same budget.
        let floor = self.floor_frame();
        if self.rerun_late && self.rerun_pending.is_none() && !self.fold_marks.contains_key(&floor) && floor.0 > 0 {
            // A fold already past the floor never marks it (the floor moved onto a frame it passed unmarked): back to
            // the newest mark at or below it, as `install` winds it back for handed-over states (@fable-reviewer).
            if self.fold.as_ref().is_some_and(|(f, _)| *f > floor) {
                self.fold = self.fold_marks.range(..=floor).next_back().map(|(k, v)| (*k, v.clone()));
            }
            let _ = self.rerun_fold(Frame(floor.0 - 1), source);
        }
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
        let to = cap.min(Frame(self.rerun_fed.0 + RERUN_FEED_FRAMES)).min(ahead);
        while self.rerun_fed < to {
            let g = self.rerun_fed;
            debug_assert!(g < self.frame, "the job read {g:?}, which the live line hasn't stepped ({:?})", self.frame);
            // A frame the source keeps neither in memory nor on disk is never stepped as an empty one: the copy would
            // be wrong. The source fed the base, so its cap passed the feed since the job started (the held-over item,
            // (B2)): the job ends as a failed one does, counted as `feed_gone`.
            let Some(set) = entries_kept(source, g, &self.spill_reads).map(Cow::into_owned) else {
                self.end_rerun_lost();
                self.reruns.feed_gone += 1;
                return;
            };
            // (M2 F1, M3) The copy steps these, not this replica: their chains' authors are learnt here.
            for e in &set {
                self.chain_authors.entry(e.entry.chain).or_insert(e.entry.author);
            }
            match job.feed(g, set, cap) {
                Ok(crate::rerun::Fed::Missed(_)) => {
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
        let waits = job.frame() > self.frame || self.replay.is_some();
        if waits {
            if job.parked_swap().is_some() {
                let since = *self.swap_wait.get_or_insert_with(|| {
                    self.reruns.parked_waits += 1;
                    present
                });
                self.reruns.parked_wait_max = self.reruns.parked_wait_max.max(present.0.saturating_sub(since.0));
            }
        } else if let Some(swap) = job.take_swap_at_or_below(self.frame) {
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
            match self.rerun_install.map_or(Installed::Stale, |install| install(self, swap)) {
                Installed::Done => {
                    self.resims.swapped(installing.elapsed());
                    self.reruns.swaps += 1;
                    self.start_followup();
                }
                Installed::Stale => {
                    // The live line stays as it was; a new job re-runs the late entries from a base below them. The
                    // job's record ends unfinished: its swap wasn't installed (@neon-reviewer's Low).
                    self.resims.job_dropped(self.rerun_thread.is_some());
                    self.reruns.install_failed += 1;
                    self.rerun_pending = Some(self.rerun_low);
                    self.start_followup();
                }
                Installed::Refused => {
                    // C3: the live line stays as it was, and the cuts holding the late entries go back to it
                    // (@engine-architect's M1): the job's roots go, so `rerun_root` answers none, my root there
                    // differs from the others', and those cuts finalize as `Diverged` for the ladder to repair. Rung 1
                    // can't, as `Cv`'s state lacks the late entries (stamped below it): it refuses until an import.
                    let low = self.rerun_low;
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
        if self.fold.as_ref().is_none_or(|(at, _)| *at < tail) {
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
            let Some(v) = mark.or_else(|| self.state_vector(tail)) else {
                return Some(false);
            };
            self.fold = Some((tail, v));
        }
        let mut candidates: BTreeSet<Frame> = self.candidate_frames(f).into_iter().collect();
        candidates.insert(self.floor_frame());
        let (mut at, mut v) = self.fold.take().expect("set above");
        let end = Frame((at.0 + RERUN_FOLD_FRAMES).min(f.0 + 1));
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
        }
        if candidates.contains(&at) {
            self.fold_marks.insert(at, v.clone());
        }
        let done = at > f;
        self.fold = Some((at, v));
        Some(done)
    }

    /// The frames of the states a re-run may start from at or below `f`: the ring's, the derived ones, the kept final
    /// cuts' and the first state's, newest first.
    fn candidate_frames(&self, f: Frame) -> Vec<Frame> {
        let mut frames: Vec<Frame> = self.ring.frames().filter(|k| *k <= f).collect();
        frames.extend(self.derived.range(..=f).map(|(k, _)| *k));
        frames.extend(self.kept.range(..=f).map(|(k, _)| *k));
        frames.extend(self.rerun_states.range(..=f).map(|(k, _)| *k));
        frames.extend(self.first.as_ref().map(|(k, _)| *k).filter(|k| *k <= f));
        frames.sort_unstable_by(|a, b| b.cmp(a));
        frames.dedup();
        frames
    }

    /// The vector of the state kept at `k` (a kept final cut's, a derived one, the first state, or a ring keyframe).
    fn state_vector(&self, k: Frame) -> Option<Vector> {
        (self.kept.get(&k).map(|s| s.vector.clone()))
            .or_else(|| self.rerun_states.get(&k).map(|s| s.vector.clone()))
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
        let base = self.candidate_frames(f).into_iter().find(|&k| {
            if k < fed_from || !self.fold_marks.get(&k).is_some_and(|set| self.valid_base(k, set)) {
                return false;
            }
            let fed = feedable(k);
            gone |= !fed;
            fed
        });
        let (Some(k), Some(start)) = (base, self.rerun_start) else {
            self.dropped_tail.clear();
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
            return;
        };
        let stack = self.runner.as_deref().and_then(|r| r.stack_size());
        // L4 piece 3: with masked jobs on, the job is handed what its dry run reads (`start` takes it).
        self.pending_dry = self.config.masked_jobs.then(|| self.dry_input(k, source));
        let job = start(self, k).and_then(|seed| match self.rerun_thread {
            Some(on_start) => {
                crate::rerun::ThreadedJob::spawn(seed, k, on_start, stack).ok().map(|j| Box::new(j) as Box<dyn Job>)
            }
            None => seed(None),
        });
        self.pending_dry = None;
        self.dropped_tail.clear();
        match job.map(|j| match self.rerun_wrap {
            Some(wrap) => wrap(j),
            None => j,
        }) {
            Some(mut job) => {
                job.set_swap_within(self.swap_within);
                // From its start, so a threaded job draining its first feeds can't park at or below the floor before
                // the first tick sends it (@neon-reviewer's Low 4 on fault 3).
                let floor = self.floor_frame();
                job.set_swap_floor(if self.swap_at_floor { Frame(floor.0.saturating_sub(1)) } else { floor });
                // A job from at or below a lost change re-runs it: its cuts are this job's again (L2).
                if self.rerun_lost.is_some_and(|l| k <= l) {
                    self.rerun_lost = None;
                }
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
                    Some(BaseKind::KeptGrouped) => self.reruns.base_kept_grouped += 1,
                    Some(BaseKind::KeptWhole) => self.reruns.base_kept_whole += 1,
                    Some(BaseKind::Swapped) => self.reruns.base_swapped += 1,
                    Some(BaseKind::Derived) => self.reruns.base_derived += 1,
                    Some(BaseKind::First) => self.reruns.base_first += 1,
                    Some(BaseKind::Ring) => self.reruns.base_ring += 1,
                    None => self.reruns.base_unknown += 1,
                }
            }
            None => {
                // `fail_rerun` keeps the job's base as lost: this one's, never the last job's.
                self.rerun_base = k;
                self.fail_rerun();
            }
        }
    }

    fn fail_rerun(&mut self) {
        self.end_rerun_lost();
        self.reruns.failed += 1;
    }

    /// The running job dropped without a result, its change (and its follow-up's) kept as lost, and the protocol fault
    /// counted: a failed job's end, and a feed that met a frame the source dropped (`feed_gone`).
    fn end_rerun_lost(&mut self) {
        self.swap_wait = None;
        self.followup_start = false;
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
        self.rerun_lost = Some(self.rerun_lost.map_or(f, |l| l.min(f)));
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
    /// preview stood, by whether every entry the live line lacks from `f` up is a hand pose, and whether it was predicted
    /// over the inline budget.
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
    /// or above it, no swap standing): the job would only swap in what the live line now steps, so it goes.
    fn drop_deferred_job(&mut self, k: Frame) {
        let covered = k <= self.rerun_low
            && self.rerun_followup.is_none_or(|g| k <= g)
            && self.rerun_pending.is_none_or(|g| k <= g)
            && self.rerun_floor.is_none()
            && self.rerun_lost.is_none()
            && (self.rerun.is_some() || self.rerun_pending.is_some());
        if !covered {
            return;
        }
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

    /// P4's swap (the note's 3.2; engine-architect's local re-base): the job's copy's state at T, installed as the
    /// live state there, then the live line re-steps T..present on the next advance (at most the swap window).
    /// - The world save restored and the copy's transfer restored IN PLACE (pe-physics's `restore_transfer`, so the
    ///   epoch, the registry and every image saved before still hold).
    /// - C3: my root at T taken from the installed state must be the copy's; otherwise the backup goes back, the live
    ///   line is unchanged, and the caller counts a fault (a new job would repeat it) and hands the late cuts back to
    ///   the live line, which finalizes them as `Diverged`.
    /// - The ring's keyframe at T is the installed state's, with the copy's vector; the live history after T goes.
    ///   The keys and `stepped` in [floor, T) stay: that line, without the late entries, still roots the cuts that
    ///   lack them.
    /// - `rerun_floor` = (T, root), with a held snapshot at T: no rollback below T again, and votes at or above T
    ///   re-step from it when their set has its vector there (C1).
    /// - The copy's vector and root at each grid frame it passed (C2), and its change records from the lowest late
    ///   entry up to T (S5, as a replay's: the next view carries them).
    pub(crate) fn install(&mut self, swap: crate::rerun::Swap<W::Saved>) -> Installed {
        let t = swap.frame;
        // At the floor too: the install would replace the floor's cut-exact key with the copy's state (glue item,
        // fault 3); the job parks above it.
        let below = if self.swap_at_floor { t < self.floor_frame() } else { t <= self.floor_frame() };
        if below || t > self.frame || self.replay.is_some() {
            return Installed::Stale;
        }
        // The stashed tail keys are the line this swap replaces, not the one a follow-up job will (@engine-architect's
        // M1 on piece 5). Defence in depth today: a masked job can't span a swap, which installs the copy's physics
        // under another statics generation (`statics_changed`) and whole states below T (`no_grouped_key_at_k`). If
        // either guard is relaxed this clear carries the weight and needs a red of its own.
        self.dropped_tail.clear();
        let Ok(image) = self.physics.save_image() else { return Installed::Refused };
        let backup = (self.world.save(), image, self.frame, self.vector.clone(), self.stale_rows);
        let put_back = |r: &mut ReplicaImpl<W>, b: (W::Saved, WorldImage, Frame, Vector, Option<Frame>)| {
            r.world.restore(&b.0);
            r.faults += u64::from(r.physics.restore_image(&b.1).is_err());
            (r.frame, r.vector, r.stale_rows) = (b.2, b.3, b.4);
        };
        self.world.restore(&swap.world);
        if self.physics.restore_transfer(&swap.transfer).is_err() {
            put_back(self, backup);
            return Installed::Refused;
        }
        self.frame = t;
        self.stale_rows = None;
        let root = self.take_root();
        if root != swap.root {
            put_back(self, backup);
            return Installed::Refused;
        }
        // (b) (@engine-architect, @fable-reviewer): from the floor up, the first frame where the copy applied other ids
        // than the live line did (a deferred change, R2, or one reported below a standing T, which the live line only
        // rolled back to T for). From there the swap is that roll-back done elsewhere: the copy's ids replace the live
        // ones up to T, and every state the live line kept in (d, T) goes, being the old line's (its keys, live roots,
        // live transfers, signature heads, and root work begun there), as an inline roll-back to d would have left it.
        // The key at d is the state before d's entries apply, the same on both lines, so it stays. A copy whose ids
        // have a gap there can't say, so the swap is refused (counted). None differ: a P3 swap, as before (b).
        let from = self.rerun_base.max(self.floor_frame());
        if (from.0..t.0).any(|g| !swap.stepped.contains_key(&Frame(g))) {
            put_back(self, backup);
            self.reruns.swap_stepped_gap += 1;
            return Installed::Refused;
        }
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
            self.live_transfers.retain(|f, _| !inside(f));
            self.sig_heads.retain(|f, _| !inside(f));
            self.drop_root_work(RootDrop::ChangedBelow);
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
        // The swap ends a late pose's preview, and what the previewed stretch left below T goes with it: its live
        // roots and transfers, which `reuse_live_root` would otherwise hand a cut there once unmarked, and its flagged
        // keys (@fable-reviewer's G3). A cut there re-steps from a key below the mark. Cleared only once the swap
        // holds: a refusal puts the old state back, mark and all.
        self.body_targets.clear();
        if let Some(s) = self.set_from.take() {
            self.live.retain(|f, _| *f < s);
            self.live_transfers.retain(|f, _| *f < s);
            self.ring.drop_if(s, t, |k| k.set);
        }
        // (M2 F1) The copy's state at each signature frame it passed: its heads, and its root there (rules 2 and 3).
        for (f, v, root) in &swap.passed {
            if f.0.is_multiple_of(self.sig_interval()) {
                match self.absolute_heads(v) {
                    Some(heads) => {
                        self.sig_heads.insert(*f, SigState::new(heads, Some(*root)));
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
        self.vector = swap.vector.clone();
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
        self.keyframe(t);
        self.forget_after(t);
        self.live.insert(t, root);
        let image = self.ring.get(t).map(|k| k.image.clone());
        if let Some(image) = image {
            // The root just checked covers this hash, so a failure here is a fault, as `keyframe`'s is.
            match self.physics.physics_hash().map(Hash) {
                Ok(global) => {
                    let transfer = Bytes::from(swap.transfer.to_bytes());
                    let (world, vector) = (self.world.save(), swap.vector.clone());
                    let held = Held { frame: t, world, vector, image, transfer, global, epoch: self.epoch, mark: None };
                    self.held.insert(root, held);
                }
                Err(_) => self.faults += 1,
            }
        }
        // P6: the copy's saved states below T become bases for a follow-up (its vectors decide where they serve). A
        // state an earlier copy saved at the same frame gives way (newest wins, as for `rerun_passed`).
        let tail = self.tail();
        let registry = Arc::new(swap.registry);
        let handed: Vec<Frame> = swap.states.iter().map(|s| s.0).filter(|f| *f >= tail).collect();
        self.rerun_states.extend(
            (swap.states.into_iter().filter(|(f, ..)| *f >= tail))
                .map(|(f, world, image, vector)| (f, RerunState { world, image, vector, registry: registry.clone() })),
        );
        // B1: the newest state at or below the queued follow-up's change stays, whatever its age: the follow-up's base.
        let keep = self.rerun_followup.and_then(|f| self.rerun_states.range(..=f).next_back().map(|(g, _)| *g));
        while self.rerun_states.len() > 2 * RERUN_STATES {
            let Some(g) = self.rerun_states.keys().copied().find(|g| Some(*g) != keep) else { break };
            self.rerun_states.remove(&g);
        }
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
        self.swap_exact = (self.rerun_floor.is_none() || self.swap_exact) && self.rerun_low >= self.floor_frame();
        // The standing swap this one replaces, if any: its T carries over below (`rerun_passed`).
        let replaced = self.rerun_floor.replace((t, root));
        self.rerun_live_rebased = false;
        // (ii): T's key is pinned from the install on, replacing an earlier T's pin.
        self.pin_floor(self.floor_frame());
        self.cut_vectors.clear();
        self.cut_vectors_t.clear();
        // The stranded run's first-seen frames stay (@fable-reviewer): a cut no line can root stays stranded across
        // back-to-back swaps, so it still ages; one that roots from the new T ends the run (`rerun_root`).
        self.rerun_passed.retain(|f, _| *f < t);
        // A standing swap's T below this one's: the live line there is that swap's held state, which `rerun_passed`
        // lacks (a swap leaves its own T out, since a cut at T roots from T's held state), and this swap replaces it as
        // the base, so `release` lets it go. Its vector and root carry over as a frame the line passed, so a cut there
        // going final later still roots from the swap's line (C2) instead of `Damaged`. This copy's own record of the
        // frame, if it passed it, replaces it below (newest wins). Reached whenever a later job starts above the earlier
        // T and swaps before that T's cut is final (the re-sim budget's routing makes it likelier; a job on a thread of
        // its own, likelier still). `PASSED_KEPT`'s cap drops the oldest first, so a long run of passed frames can drop
        // it again (@engine-architect's Low). The frames between the earlier T and the later job's base are in neither
        // swap's record: (ii) below keeps that T's held state for them (replica.md, back-to-back swaps).
        if let Some((old, old_root)) = replaced
            && old < t
            && let Some(vector) = self.held_here(&old_root).map(|h| h.vector.clone())
        {
            self.rerun_passed.insert(old, (vector, old_root));
            // (ii): this job started above the replaced T, so the frames between are in neither swap's record: the
            // replaced T's held state stays, the base their cuts root from (C2').
            if self.rerun_base > old {
                self.rerun_bases.insert(old, (old_root, self.rerun_base));
            }
        }
        self.rerun_passed.extend(swap.passed.into_iter().filter(|(f, ..)| *f < t).map(|(f, v, h)| (f, (v, h))));
        while self.rerun_passed.len() > crate::rerun::PASSED_KEPT {
            self.rerun_passed.pop_first();
        }
        let low = self.rerun_low;
        self.cv_lacks_late = Some(self.cv_lacks_late.map_or((t, low), |(t0, l0)| (t0.max(t), l0.min(low))));
        // S5 v1.13: a record below the `final_frame` views carried (my last agreed cut's) corrects a final verdict.
        let told = self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame);
        // (A): the copy's records and activation records below T, kept for a kept re-base's span to get back. An
        // earlier swap's below this one's late entry stay, this one's replace the rest, and a kept span ends at that
        // entry: from it up the span is this swap's now, its records just noted (the newest there), and its signature
        // records above it this swap's (@neon-reviewer). A span from at or above the entry goes whole. Only from the
        // copy's base, though: a change below it that arrived while the job ran (its follow-up's) lowered `rerun_low`,
        // but the copy has no records there, so nothing below its base is replaced, retracted or counted as noted
        // (@neon-reviewer's Medium on the records-gap guard).
        let noted = low.max(self.rerun_base);
        self.swap_kept.records.retain(|(r, _)| r.frame < noted);
        self.swap_kept.records.extend(swap.records.iter().filter(|(r, _)| r.frame >= noted && r.frame < t).cloned());
        let _ = self.swap_kept.acts.split_off(&noted);
        self.swap_kept.acts.extend(swap.acts.range(noted..t).map(|(f, a)| (*f, a.clone())));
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
        for f in (noted.0..t.0).map(Frame) {
            self.note_acts(f, acts.remove(&f).unwrap_or_default());
        }
        for (mut record, seen) in swap.records.into_iter().filter(|(r, _)| r.frame >= noted && r.frame < t) {
            record.corrected = record.frame < told;
            self.outcomes.insert(record.entry, (record.frame, record.outcome.clone()));
            self.note(record, seen);
        }
        self.counters.corrections += 1;
        self.swapped = Some((low, t));
        self.rerun_low = Frame(u64::MAX);
        Installed::Done
    }

    /// P4: a cut that holds the late entries goes final after the swap at T.
    /// - At or above T: `mine` came from T's held state (C1), and its held state is there, so the floor moves as
    ///   usual. Whether the live line stepped exactly the cut's entries is asked over [T, at) only: below T both lines
    ///   stepped the same entries (the late ones are stamped below the floor); the states differ, and the swap
    ///   replaced the state at T.
    /// - Below T: `mine` is the copy's root there (C2), with no state: the floor moves without a key or a held state.
    ///   `Cv` stays at the last agreed cut whose state is held, which rung 1 replays from with the cut's entries, the
    ///   late ones included.
    /// - From a running job's copy that no swap has handed over (a follow-up's root, `rerun_roots`), at or above T or
    ///   below it: never here. [`Self::finalize`] holds such a cut back until that job's swap moves T past it, so it
    ///   goes final below T as above, from that copy's vector (C(1); the told row's member 1 at 4 ms, 2026-12-03,
    ///   whose floor went to 3324 with no state and stayed there).
    /// - Either way the line without the late entries is done (cut sets only grow): its keys in [old floor, T) go,
    ///   and nothing is derived from them. Once the floor reaches T, the swap's state is the floor's and the re-run's
    ///   state clears.
    fn finalize_rerun(&mut self, cut: &FinalCut, mine: Hash, t: Frame, source: &mut dyn EntrySource) -> Finalized {
        let at = cut.cut.at;
        let old = self.floor_frame();
        let differs = (at.frame >= t)
            .then(|| {
                (t.0..at.frame.0).map(Frame).find(|&g| {
                    let Some(all) = source.entries_for_cut(&cut.cut, g) else { return true };
                    let want: Vec<EntryRef> = apply_order(&all, W::phase).iter().map(|e| e.id()).collect();
                    self.stepped.get(&g).is_none_or(|had| *had != want)
                })
            })
            .flatten();
        self.voted.retain(|c, _| c.height > at.height);
        self.split_cuts.retain(|c| c.height > at.height);
        self.finals.retain(|f| f.0 != at);
        self.finals.push_back((at, mine));
        let held = self.held_here(&mine).is_some();
        // The live line was re-based below T after the swap (`rerun_live_rebased`): its keys from the new floor up were
        // stepped from the cut's state below T, without the late entries, not from the held state the floor now takes.
        // Re-based on the floor, the next advance steps it up from that state (glue item, fault 1: a later cut rooted
        // from those keys was `Diverged`). Read before `move_floor` puts the held snapshot at the floor. Otherwise a live
        // key at T is the swap's installed state, with the held vector.
        let rebased = held && self.rerun_live_rebased && at.frame >= t;
        debug_assert!(
            rebased
                || !held
                || at.frame != t
                || self.ring.get(at.frame).is_none_or(|k| self.held_here(&mine).is_some_and(|h| h.vector == k.vector)),
            "the live key at T {t:?} isn't the swap's held state"
        );
        let differs = if rebased { differs.or(Some(at.frame)) } else { differs };
        // C(1): a floor without a state is only ever below a standing T, which no roll-back goes below
        // ([`Self::finalize`]).
        debug_assert!(
            held || at.frame < t || !self.final_waits_on,
            "a floor at {:?}, at or above T {t:?}, with no state",
            at.frame
        );
        debug_assert!(
            held || !self.final_waits_on || self.rerun_passed.get(&at.frame).is_some_and(|(_, r)| *r == mine),
            "a floor at {:?} below T with no state, rooted by a copy no swap handed over",
            at.frame
        );
        let verdict = if mine == cut.root {
            if held {
                self.cv = Some((cut.cut.clone(), mine));
            }
            self.diverged = None;
            self.repairing_since = None;
            Finalized::Agreed
        } else {
            self.diverged = Some((at, mine));
            self.repairing_since.get_or_insert(at.frame);
            Finalized::Diverged { mine }
        };
        // The line without the late entries is done below T.
        let cv = self.cv.as_ref().map(|c| c.0.at.frame);
        self.ring.pin([Some(t), cv].into_iter().flatten());
        self.ring.drop_range(old, t);
        if held {
            self.move_floor(&cut.cut, mine, differs.is_none());
        } else {
            self.rerun_held_floor = self.rerun_passed.get(&at.frame).map(|(v, _)| (at.frame, v.clone()));
            self.lineage += 1;
            self.floor = Some(Floor { cut: cut.cut.clone(), root: mine });
            self.live.retain(|f, _| *f >= at.frame);
            self.live_transfers.retain(|f, _| *f >= at.frame);
            self.stepped.retain(|f, _| *f >= at.frame);
        }
        // (A): held-over entries this cut includes with no job started for them went final from the swap's line.
        if (self.held_over.values()).any(|(_, seen, started)| !*started && cut.cut.includes(&seen.chain, seen.seq)) {
            self.reruns.held_in_swap += 1;
        }
        // (A): a cut on the swap's line went final over a kept re-base's span, so the history below it holds what the
        // lacking cut left out, as the swap's line does: the span gets the swap's records back.
        if matches!(verdict, Finalized::Agreed)
            && let Some((g, end)) = self.swap_kept.span.filter(|(_, end)| at.frame >= *end)
        {
            self.restore_kept(g, end);
        }
        if matches!(verdict, Finalized::Agreed) {
            self.settle(&cut.cut, at.frame, &*source, None);
        }
        let cv = self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame);
        source.keep_final_from(cv, at.frame);
        if let Some(g) = differs {
            self.rebase_on_floor(g, mine, Some(g));
        }
        if rebased {
            self.rerun_live_rebased = false;
        }
        if matches!(verdict, Finalized::Agreed) {
            self.judge_checks(at.frame);
        }
        if at.frame >= t {
            self.end_swap(at);
        } else {
            self.rerun_passed.retain(|f, _| *f > at.frame);
            // (ii): a gap the floor has reached is final through its base: its held state and cursor go.
            // This cut rooted on the swap's line, so `rerun_root` already ended the run (its uncounted cuts); the
            // cuts counted as stranded alone at or below it are past.
            self.stranded_alone.retain(|c| c.frame > at.frame);
        }
        self.trim_swap_kept();
        self.release();
        verdict
    }

    /// A cut at or above the standing swap's T went final: the swap's state is done (`finalize_rerun`, or the
    /// ordinary path for an exact swap's cut, @neon-reviewer's 1).
    fn end_swap(&mut self, at: CutRef) {
        self.rerun_floor = None;
        self.rerun_bases.clear();
        self.gap_cursor.clear();
        self.copy_line = None;
        self.swap_exact = false;
        self.kept_line = None;
        self.swap_kept = SwapKept::default();
        self.rerun_live_rebased = false;
        self.rerun_held_floor = None;
        self.rerun_late = self.rerun.is_some() || self.rerun_pending.is_some() || self.deferred.is_some();
        self.rerun_passed.clear();
        self.cut_vectors.clear();
        self.cut_vectors_t.clear();
        self.stranded_cuts.clear();
        self.stranded_alone.clear();
        self.rerun_roots.retain(|c, _| c.height > at.height);
    }

    /// (A) on the held-over item: a cut on the swap's line (below T or at or above it) went final over the span
    /// `[g, end)` that kept re-bases ((ii)) gave a lacking cut's history. The final history there now holds what that
    /// cut left out, as the swap's line does, so the span's records are the swap's again, as a replay's: its change
    /// records (each entry's outcome, a correction below the final frame views carried), its activation records, and
    /// the signature records the re-bases took out at their floors. Its events, hits and check digests stay: the swap
    /// gave none below T, so they were the line without the late entries' before the re-base too.
    fn restore_kept(&mut self, g: Frame, end: Frame) {
        let told = self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame);
        let span = g..end;
        let records: Vec<(StepRecord, Seen)> =
            self.swap_kept.records.iter().filter(|(r, _)| span.contains(&r.frame)).cloned().collect();
        for (mut record, seen) in records {
            record.corrected = record.frame < told;
            self.outcomes.insert(record.entry, (record.frame, record.outcome.clone()));
            self.note(record, seen);
        }
        let covered = self.swap_kept.from.map_or(end, |f| f.max(g));
        for f in (covered.0..end.0).map(Frame) {
            let acts = self.swap_kept.acts.get(&f).cloned().unwrap_or_default();
            self.note_acts(f, acts);
        }
        // A record taken there since (a step through that frame) stands.
        for (f, sig) in std::mem::take(&mut self.swap_kept.sigs) {
            self.sig_heads.entry(f).or_insert(sig);
        }
        self.trim_sig_heads();
        self.swap_kept.span = None;
        self.reruns.kept_restores += 1;
        // The driver's caches from `g` up are stale, as after a swap (S2's `corrected_from`); the live line stays.
        self.kept_corrected = Some(self.kept_corrected.map_or(g, |c| c.min(g)));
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
        self.drop_rerun();
        self.rerun_bases.clear();
        self.gap_cursor.clear();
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
        self.kept_line = None;
        self.swap_kept = SwapKept::default();
        self.rerun_passed.clear();
        self.cut_vectors_t.clear();
        self.stranded_cuts.clear();
        self.stranded_alone.clear();
        self.rerun_held_floor = None;
        self.rerun_live_rebased = false;
        self.cv_lacks_late = None;
        // T unpinned with the re-run; nothing else changes (a replay's rewind has already unpinned the floor).
        let floor = self.floor_frame();
        let pins = self.ring.pinned();
        if pins.iter().any(|p| *p > floor) {
            self.ring.pin(pins.into_iter().filter(|p| *p <= floor));
        }
        self.rerun_low = Frame(u64::MAX);
        self.deferred = None;
        self.copy_line = None;
        self.swap_exact = false;
    }

    /// My root at a cut while a late entry below the floor waits for the swap (P3; engine-architect and fable: the
    /// vector decides which line roots a cut). Below the floor, a cut's set is either the live line's, which lacks
    /// every late entry there, or the held one, which has them all. Which, by the cut's heads against the two vectors
    /// at the floor, on each chain where they differ (engine-architect's M2): at or past the held head, the held part;
    /// exactly at the live head (below the held one), the live part. All live: today's path is right (`None`), since
    /// every state it starts from at or above the floor lacks the late entries and it re-steps the cut's exact entries
    /// above. All held: the job's copy, once it reaches the cut's frame with the cut's vector there (the held vector
    /// at the floor plus the cut's entries above it, a short fold; M1). Mixed, or the floor's held vector not folded
    /// yet: `Pending`. `None` too with no late entry waiting. The heads rule assumes a cut's set is a prefix of each
    /// chain (no entry voided below its head), as under part (2)'s semantics, where nothing is dropped late. Under
    /// today's S3 a cut can void a Late entry below its head, and the rule would call it held while it lacks that
    /// entry; part (2)'s review confirms this and the fold's `entries_at` rule together (@engine-architect).
    fn rerun_root(&mut self, cut: &Cut, source: &dyn EntrySource) -> Option<Result<Hash, RootError>> {
        let root = self.rerun_root_at(cut, source);
        // P4's backstop: a covered cut rooted, so the covered line is moving, and the run of stranded cuts ends. A cut
        // already counted stays `Damaged` until rung 2 resets the history (@engine-architect's N1): starting it over
        // would answer it `Pending` again and count it twice.
        if matches!(root, Some(Ok(_))) {
            self.stranded_cuts.retain(|_, (_, counted)| *counted);
        }
        root
    }

    /// [`Self::rerun_root`]'s answer, before the backstop's clock is told of a root.
    fn rerun_root_at(&mut self, cut: &Cut, source: &dyn EntrySource) -> Option<Result<Hash, RootError>> {
        // An entry I stepped that a final cut left out (held over, the author's case): no source change says a later
        // cut includes it, as it never left my source; the first cut that does starts its re-run.
        //
        // (A) on the held-over item: not while a swap stands and the live line is still its line (not rolled back
        // below T, `rerun_live_rebased`, after which the job gives the live line the entries back), where that line
        // may already hold what the cut includes. Such a job re-ran from below every state the copy kept, often from
        // the first one (pe-app's join-wait row in debug: the dark member's ~4,900 frames from frame 6 for 4,096
        // held-over entries T's held state held, 2026-12-07).
        // - Below T: while a job runs or waits to start nothing is decided (its swap may hand over the cut's frame);
        //   after, a cut whose heads the copy's vector names where it passed the cut's frame roots from the copy (C2
        //   below). If C2 then finds the copy's vector isn't the cut's set, the job starts there, as before.
        // - At or above T: with no job running or waiting, when T's held state holds every due entry, the cut roots
        //   from it (C1 below). If C1 then finds the cut's set at T isn't that state's vector, the job starts there.
        // Either way the cut's going final gives a kept re-base's span the swap's records ([`Self::restore_kept`]).
        // Only where they are the swap's line's (`SwapKept::noted_from`): an install since the last ordinary re-base
        // noted records from at or below the lowest due entry. An ordinary re-base before a later late entry's swap
        // left the lacking history's outcomes below that entry (@fable-reviewer's records gap), so the job starts.
        let lowest_due = (self.held_over.values())
            .filter(|(_, seen, started)| !*started && cut.includes(&seen.chain, seen.seq))
            .map(|(f, ..)| *f)
            .min();
        let noted = lowest_due.is_none_or(|f| self.swap_kept.noted_from.is_some_and(|n| n <= f));
        let swap_line = self.rerun_floor.is_some() && !self.rerun_live_rebased;
        let below_t = self.rerun_floor.is_some_and(|(t, _)| cut.at.frame < t);
        let running = self.rerun.is_some() || self.rerun_pending.is_some();
        let passed = || self.rerun_passed.get(&cut.at.frame).is_some_and(|(v, _)| names_heads(v, cut));
        let t_holds = || {
            let held = self.rerun_floor.and_then(|(_, root)| self.held_here(&root));
            held.is_some_and(|h| {
                (self.held_over.values())
                    .filter(|(_, seen, started)| !*started && cut.includes(&seen.chain, seen.seq))
                    .all(|(_, seen, _)| h.vector.chain(&seen.chain).is_some_and(|m| m.seq >= seen.seq))
            })
        };
        let decline = swap_line
            && noted
            && if below_t {
                running || (self.rerun_late && passed())
            } else {
                !running && self.rerun_late && t_holds()
            };
        self.held_over_due(cut, decline, source);
        if !self.rerun_late {
            return None;
        }
        if let Some(&root) = self.rerun_roots.get(&cut.at) {
            return Some(Ok(root));
        }
        // A re-run that couldn't start (no base: the source no longer keeps a frame it needs) or failed, with none to
        // come: the live line lacks the late entries and no line here will root the cuts that hold them. Rung 2
        // imports a state instead (`Damaged`), rather than every cut waiting for good (P2-1's red in pe-app, a member
        // dark longer than pe-agree keeps entries, 2026-12-01). An import cancels the re-run's state.
        if self.rerun_lost.is_some()
            && self.rerun.is_none()
            && self.rerun_pending.is_none()
            && self.rerun_followup.is_none()
        {
            if cut.at.frame < self.floor_frame() {
                return None;
            }
            if self.lost_refused_at.is_none_or(|f| cut.at.frame > f) {
                self.lost_refused += 1;
                self.lost_refused_at = Some(cut.at.frame);
            }
            return Some(Err(RootError::Damaged));
        }
        let (at, floor) = (cut.at.frame, self.floor_frame());
        if at < floor {
            return None;
        }
        // Fault 3's guard (glue item): a final cut's set below the floor holds the floor cut's, so the floor's state,
        // exact for its own cut, never passes a later cut's head on any chain. One that does (a state installed over the
        // floor's key) roots no cut that leaves those entries out, from either line: rung 2, counted, never the live
        // path (a wrong root) or `Pending` for good. Ahead of the live-or-held choice, so both answers are covered.
        // A chain the cut doesn't name counts as head 0, as the heads rule below and the fold's `ends` check take it: a
        // final cut never drops a chain its parent names (pe-agree's `Reject::DroppedChain`), so the floor's state may
        // hold entries only on chains every later cut names, and one on a chain no cut has named yet is caught too
        // (@fable-reviewer's Low 2 on fault 3).
        let floor_vector = self.ring.get(floor).map(|k| &k.vector);
        let head = |chain: &ChainId| cut.heads.binary_search_by(|h| h.chain.cmp(chain)).map_or(0, |i| cut.heads[i].seq);
        if floor_vector.is_some_and(|v| v.chains().any(|(c, m)| head(c) < m.seq)) {
            self.reruns.floor_past_cut += 1;
            return Some(Err(RootError::Damaged));
        }
        // A floor whose cut holds the late entries (finalize_rerun below the swap): every later cut holds them too, so
        // every covered cut is held, from the copy's vector at that floor.
        let late_floor = self.rerun_held_floor.as_ref().filter(|(f, _)| *f == floor).map(|(_, v)| v);
        let (all_live, all_held, held) = match late_floor {
            Some(v) => (false, true, v),
            None => {
                // C(2): a floor with no live key and no held vector (a floor moved without a state, or with one from
                // before my last import) gets neither back from anything that runs: the cut is stranded, counted, and
                // goes to rung 2, never `Pending` for good unseen (the told row's member 1 at 4 ms, 2026-12-03). A
                // missing fold mark the fold still brings (`rerun_tick` winds it back when it passed the floor). Not
                // while a replay runs: `replay_to` rewinds the ring below the floor, and its steps put the floor's key
                // back as they reach it (@neon-reviewer).
                if self.ring.get(floor).is_none() && self.replay.is_none() {
                    return Some(self.stranded_cut(cut.at, floor, false));
                }
                let (Some(live), Some(held)) = (self.ring.get(floor).map(|k| &k.vector), self.fold_marks.get(&floor))
                else {
                    return Some(Err(RootError::Pending));
                };
                let head = |chain| cut.heads.binary_search_by(|h| h.chain.cmp(chain)).map_or(0, |i| cut.heads[i].seq);
                let (mut all_live, mut all_held) = (true, true);
                for (chain, h) in held.chains() {
                    let l = live.chain(chain);
                    if l == Some(h) {
                        continue;
                    }
                    let seq = head(chain);
                    all_held &= seq >= h.seq;
                    all_live &= l.is_some_and(|l| l.seq < h.seq && seq == l.seq);
                }
                (all_live, all_held, held)
            }
        };
        // After a swap at T (P4) no line without the late entries runs at or above T.
        let swapped = self.rerun_floor;
        // Both lines agree at the floor (no late entry differs there, as after a swap whose T the floor has reached
        // below it): the cut is the live line's, except at or above a swap's T, where only the line with the late
        // entries runs, and the cut is rooted from T's held state (C1) below. Before this, every such cut was
        // `Pending` for good, and no cut went final again (P2-1's red in pe-app, 2026-12-01).
        let above_swap = swapped.is_some_and(|(t, _)| at >= t);
        // R2: above the floor the vectors there can't tell. A cut whose entries differ from the live line's at or above
        // the deferred change holds it (the live line lacks it from there): the job's, never an inline re-step. One
        // the live line stepped exactly, or that differs below it, is the live line's (its re-step from the difference
        // steps the cut's own entries).
        let holds_deferred = self
            .deferred
            .filter(|d| *d >= floor && at > *d)
            .is_some_and(|d| self.first_difference(cut, source).is_some_and(|g| g >= d));
        if holds_deferred {
            self.reruns.deferred_cuts += 1;
        }
        // Only the marker put the cut on the job's line (no late entry below the floor differs). If the copy's line
        // can't root it (a cut that holds part of what the copy stepped, @fable-reviewer's case), the ordinary path
        // re-steps it from its first difference, as before R2: never stranded for it.
        let deferred_only = holds_deferred && all_live;
        // (b) (@fable-reviewer's condition 2): a cut in (d, T) of the last swap's replaced span, with no late entry
        // below the floor in play, that the live line now steps exactly: the copy's root at its frame, where the old
        // line's live roots and keys are gone, rather than a re-step from d on the live thread.
        if all_live
            && all_held
            && let Some((d, t)) = self.copy_line
            && at > d
            && at < t
            && self.first_difference(cut, source).is_none()
            && let Some((v, root)) = self.rerun_passed.get(&at)
            && names_heads(v, cut)
        {
            return Some(Ok(*root));
        }
        if all_live && all_held && above_swap && self.swap_exact && !holds_deferred {
            return None;
        }
        if all_live && !(all_held && above_swap) && !holds_deferred {
            return swapped.filter(|(t, _)| at >= *t).map(|_| Err(RootError::Pending));
        }
        if !all_held {
            return Some(Err(RootError::Pending));
        }
        let t = swapped.map(|(t, _)| t);
        let set = match self.cut_vectors.get(&cut.at) {
            Some(v) => v.clone(),
            None => {
                // The cut's set below the floor isn't always the floor's: under stamps-alone a later cut can include an
                // entry stamped below the floor that the floor's cut left out (it arrived after that cut went final),
                // and a vector can't take an entry out of frame order. So the fold starts at the newest of the fold's
                // marks at or below the floor that holds nothing past the cut's heads: that mark is the cut's set below
                // its frame (a cut includes a prefix of each chain, and holds every entry it names). Usually the
                // floor's own mark.
                let head = |c: &ChainId| cut.heads.binary_search_by(|h| h.chain.cmp(c)).map_or(0, |i| cut.heads[i].seq);
                // C: on from the last covered cut folded, not again from the fold's start below the floor. Each new
                // cut's vote asked that whole fold: for a returner far behind, ~10k frames read from S3's entry log on
                // disk every 6th frame, 0.6-1.6 s a tick (@shader-lang's counter run, 2026-12-04).
                let held_base = held.base();
                let v = match self.fold_on(cut, t, held_base, source) {
                    Some(Ok(v)) => v,
                    Some(Err(e)) => return Some(Err(e)),
                    None => {
                        let start = (self.fold_marks.range(..=floor).rev())
                            .find(|(_, m)| m.base() == held_base && m.chains().all(|(c, mark)| mark.seq <= head(c)));
                        let Some((&k, mark)) = start else { return Some(Err(RootError::Pending)) };
                        let mut v = mark.clone();
                        for g in (k.0..at.0).map(Frame) {
                            if Some(g) == t {
                                self.cut_vectors_t.insert(cut.at, v.clone());
                            }
                            let Some(es) = source.entries_for_cut(cut, g) else { return Some(Err(RootError::Damaged)) };
                            v.fold_entries(g, &es);
                        }
                        v
                    }
                };
                // L1: the set folded from the mark must end at the cut's heads, chain by chain (a cut names entries
                // stamped below its frame). Otherwise a source broke a promise the start leans on: never root a wrong
                // set, count it.
                if !names_heads(&v, cut) {
                    self.reruns.set_mismatch += 1;
                    return Some(Err(RootError::Pending));
                }
                if Some(at) == t {
                    self.cut_vectors_t.insert(cut.at, v.clone());
                }
                self.cut_vectors.insert(cut.at, v.clone());
                if self
                    .fold_last
                    .as_ref()
                    .is_none_or(|(c, _)| c.at.frame <= at || !self.cut_vectors.contains_key(&c.at))
                {
                    self.fold_last = Some((cut.clone(), v.clone()));
                }
                v
            }
        };
        if let Some(job) = self.rerun.as_mut() {
            if self.rerun_wanted.insert(cut.at) {
                job.want(cut.at, set);
            }
            return Some(Err(RootError::Pending));
        }
        let Some((t, root_t)) = swapped else { return Some(Err(RootError::Pending)) };
        if at < t {
            // C2: below the swap, the copy's root at the cut's frame, if its vector there was the cut's.
            let passed = self.rerun_passed.get(&at).filter(|(v, _)| *v == set).map(|(_, root)| *root);
            return Some(match passed {
                Some(root) => Ok(root),
                // R2: a deferred change no run can still reach is the live line's to step; while one can, the cut is
                // the job's (@neon-reviewer).
                None if deferred_only && !self.a_run_can_reach(at) => return None,
                // (A) declined a held-over entry's job for this cut, and the copy's vector isn't its set: the job
                // starts now, as it did before (A).
                // Not while a run that can still pass the cut's frame waits (a pending start): (A) declined for it.
                None if !self.a_run_can_reach(at) && self.held_over_due(cut, false, source) => Err(RootError::Pending),
                // (ii), C2': a cut in a gap a later swap left (above a replaced T, at or below the base of the job that
                // replaced it) roots from that T's held state, when its set there is that state's vector.
                None => match self.root_in_gap(cut, &set, source) {
                    Some(root) => root,
                    // The copy is gone, so what it passed won't change: stranded unless something runs.
                    None => self.stranded_cut(cut.at, floor, true),
                },
            });
        }
        // C1: at or above T, the held state at T is a base only if the cut's set has its vector there.
        let base = self.held_here(&root_t).map(|h| h.vector.clone());
        if base.is_none() || self.cut_vectors_t.get(&cut.at) != base.as_ref() {
            // (A) declined a held-over entry's job for this cut, and T's held state isn't its set there: the job
            // starts now, as it did before (A).
            if self.held_over_due(cut, false, source) {
                return Some(Err(RootError::Pending));
            }
            if deferred_only && !self.a_run_can_reach(at) {
                return None;
            }
            return Some(self.stranded_cut(cut.at, floor, true));
        }
        self.stranded_cuts.remove(&cut.at);
        if let Some(&root) = self.voted.get(&cut.at) {
            return Some(Ok(root));
        }
        Some(self.state_at_cut(cut, Start::Held(root_t), source).map(|(root, held)| {
            self.held.entry(root).or_insert(held);
            self.voted.insert(cut.at, root);
            root
        }))
    }

    /// (ii), C2': the root of a cut below the standing T in a gap a later swap left: above a replaced swap's T and at
    /// or below the base of the job that replaced it ([`Self::rerun_bases`]), whose frames are in neither swap's
    /// passed frames. The base check is C1's: it re-steps from the gap's cursor (the newest state C2' stepped to
    /// there, at or below the cut) or else that T's held state, with the cut's own entries, only where that state's
    /// vector, folded on with the cut's entries to the cut's frame, is the cut's set (`set`). Otherwise `None`, and
    /// the cut strands as before, never a root from a state that lacks or holds what the cut doesn't. The state it
    /// steps to is held and becomes the gap's cursor (counted: `gap_roots`, `gap_frames`).
    fn root_in_gap(&mut self, cut: &Cut, set: &Vector, source: &dyn EntrySource) -> Option<Result<Hash, RootError>> {
        let at = cut.at.frame;
        let (&ti, &(root_i, until)) = self.rerun_bases.range(..=at).next_back()?;
        if at > until {
            return None;
        }
        let cursor = self.gap_cursor.get(&ti).copied().filter(|(f, _)| *f <= at);
        for (from, base) in cursor.into_iter().chain([(ti, root_i)]) {
            let Some(mut v) = self.held_here(&base).map(|h| h.vector.clone()) else { continue };
            let mut read = true;
            for g in (from.0..at.0).map(Frame) {
                let Some(es) = source.entries_for_cut(cut, g) else {
                    read = false;
                    break;
                };
                v.fold_entries(g, &es);
            }
            if !read || v != *set {
                self.reruns.gap_declined += 1;
                continue;
            }
            // As C1: my vote at this cut, once the base holds its set.
            if let Some(&root) = self.voted.get(&cut.at) {
                self.reruns.gap_roots += 1;
                if self.held_here(&root).is_some() {
                    self.advance_gap_cursor(ti, at, root);
                }
                return Some(Ok(root));
            }
            let result = self.state_at_cut(cut, Start::Held(base), source).map(|(root, held)| {
                self.held.entry(root).or_insert(held);
                self.voted.insert(cut.at, root);
                root
            });
            if let Ok(root) = result {
                self.advance_gap_cursor(ti, at, root);
                self.reruns.gap_roots += 1;
                self.reruns.gap_frames += at.0 - from.0;
            }
            return Some(result);
        }
        None
    }

    /// (ii): the gap at `ti`'s cursor moves up to `at` and `root`, never down (a cut below it rooted later leaves the
    /// newer state as the next start; @neon-reviewer's Low).
    fn advance_gap_cursor(&mut self, ti: Frame, at: Frame, root: Hash) {
        if self.gap_cursor.get(&ti).is_none_or(|(f, _)| at >= *f) {
            self.gap_cursor.insert(ti, (at, root));
        }
    }

    /// The held-over rule ([`Self::rerun_root_at`]): the held-over entries of mine `cut` includes whose re-run hasn't
    /// started, at or above the tail and below the base. As for a change the source reports ([`Self::advance`]):
    /// every state kept above the lowest lacks the entry, and the derived states and the ring's tail keyframes above
    /// it go, so the tail can't rise onto one before the fold marks it (@neon-reviewer). Then their re-run starts from
    /// it, and they are marked started, unless `decline` ((A)): then they stay unmarked, so the tail stays at or below
    /// them and the source keeps their frames until a cut that includes them goes final ([`Self::settle`] forgets
    /// them) or a later call starts their job. Whether a job started.
    fn held_over_due(&mut self, cut: &Cut, decline: bool, source: &dyn EntrySource) -> bool {
        let rerun = self.rerun_start.is_some() && self.horizon.is_some();
        let (tail, base) = (self.tail(), self.base_frame());
        let due = (self.held_over.iter_mut())
            .filter(|(_, (f, seen, started))| {
                rerun && !*started && *f >= tail && *f < base && cut.includes(&seen.chain, seen.seq)
            })
            .map(|(_, (f, _, started))| {
                *started |= !decline;
                *f
            })
            .min();
        let Some(f) = due else { return false };
        for (_, k) in self.kept.range_mut(Frame(f.0 + 1)..) {
            k.valid = false;
        }
        self.drop_history_above(f, false);
        if decline {
            return false;
        }
        self.rerun_change(f, source);
        true
    }

    /// A covered cut that can't root from the swap's line: at or above T, its set there isn't T's held state's vector
    /// (C1), or T's held state is gone; below T, the copy didn't pass its frame with its set's vector (C2). While
    /// something that runs could still change that (a job, a pending re-run, a follow-up, or the fold not yet at the
    /// floor), `Pending`, and the run of stranded cuts ends. Otherwise nothing will: before this backstop such cuts
    /// stayed `Pending` for good, and the replica's final frame stopped with no fault and no repair (the cliff's 40 s
    /// row, @fable-reviewer). The cut joins the current run; once the run holds [`STRANDED_RUN`] distinct cuts with no
    /// covered cut rooting between them ([`Self::rerun_root`]) and its oldest is [`STRANDED_INTERVALS`] cut intervals
    /// old, the run is counted once and each of its cuts answers `Damaged`, so rung 2 repairs it. A single cut asked
    /// alone for a long view never fires. Each count is a bug to report.
    ///
    /// What can still change it is asked of this cut (@fable-reviewer, the told row at 4 ms): a running job only if
    /// its base is at or below the cut's frame (a copy from above it never passes it), a pending start or a follow-up
    /// only if its change is at or below it, and the fold only while it can still reach the floor. A chain of short
    /// follow-ups above the cut, each swapping 6 to 18 frames after the last, kept the run from ever aging before.
    /// `runs_can_help` false: nothing a job or the fold does can root it (no state at the floor).
    fn stranded_cut(&mut self, cut: CutRef, floor: Frame, runs_can_help: bool) -> Result<Hash, RootError> {
        let at = cut.frame;
        let fold_can = self.fold.as_ref().is_none_or(|(f, _)| *f <= floor) && !self.fold_marks.contains_key(&floor);
        let can_change = runs_can_help && (self.a_run_can_reach(at) || fold_can);
        if can_change {
            self.stranded_cuts.retain(|_, (_, counted)| *counted);
            return Err(RootError::Pending);
        }
        let now = self.frame;
        if self.stranded_cuts.entry(cut).or_insert((now, false)).1 {
            return Err(RootError::Damaged);
        }
        let run = (self.stranded_cuts.values()).filter(|(_, counted)| !counted).map(|(f, _)| *f);
        let (len, oldest) = run.fold((0, now), |(n, o), f| (n + 1, o.min(f)));
        if len < STRANDED_RUN || now.0 < oldest.0 + STRANDED_INTERVALS * self.config.cut_every {
            let first = self.stranded_cuts[&cut].0;
            if now.0 > first.0 + STRANDED_ALONE_INTERVALS * self.config.cut_every && self.stranded_alone.insert(cut) {
                self.reruns.stranded_alone += 1;
            }
            return Err(RootError::Pending);
        }
        for (_, counted) in self.stranded_cuts.values_mut() {
            *counted = true;
        }
        self.reruns.stranded += 1;
        Err(RootError::Damaged)
    }

    /// Something that runs can still pass frame `at` (C(1), C(2); @fable-reviewer): the running job if its base is at
    /// or below it (a copy from above it never passes it), a pending start or a follow-up if its change is at or below
    /// it.
    fn a_run_can_reach(&self, at: Frame) -> bool {
        (self.rerun.is_some() && self.rerun_base <= at)
            || self.rerun_pending.is_some_and(|p| p <= at)
            || self.rerun_followup.is_some_and(|f| f <= at)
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

    /// How many derived states lack a grid frame's rows (E3's `stale`): none is ever made (P2's review).
    pub fn derived_without_rows(&self) -> usize {
        self.derived.values().filter(|k| k.stale.is_some()).count()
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

    /// The vector of the final cut's state kept at `k`, and whether it still holds everything held now: no change has
    /// been reported below `k` since it was kept.
    pub fn kept_vector(&self, k: Frame) -> Option<(&Vector, bool)> {
        self.kept.get(&k).map(|s| (&s.vector, s.valid))
    }

    /// The base rule (v0.1.3 design note 2.1): whether a state this replica keeps at `k` is a valid base for
    /// computing the world from an entry set whose entries a step would apply below `k` have the vector `set`. Either
    /// the ring's keyframe at `k`, unless the live history ran my own predicted code commit at or below `k` (C4: that
    /// keyframe is the preview's, which no other member's world holds, until section 6 removes the preview); or the
    /// final cut's state kept at `k`. The vector comparison is the whole rule: a keyframe above a change stays in the
    /// ring until the rollback takes it, which coalescing may defer, and a kept state above it is still a base for a
    /// set without the late entry. So `set` must be the vector of what a step would apply below `k`, not of what the
    /// source holds there (@engine-architect).
    pub fn valid_base(&self, k: Frame, set: &Vector) -> bool {
        let live = |key: Option<&Key<W::Saved>>| {
            !self.preview_at_or_below(k) && key.is_some_and(|s| !s.set && s.vector == *set)
        };
        live(self.ring.get(k))
            || live(self.derived.get(&k))
            || self.kept.get(&k).is_some_and(|s| s.vector == *set)
            || self.rerun_states.get(&k).is_some_and(|s| s.vector == *set)
            || self.first.as_ref().is_some_and(|(f, s)| *f == k && s.vector == *set)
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
        true
    }

    /// Row B: whether `cut` includes an entry my last import lacks; the newest such cut is kept for
    /// `Replica::refresh_wanted`.
    fn wants_refresh(&mut self, cut: &Cut) -> bool {
        let lacks = (self.lacked.iter())
            .any(|(c, seq, _)| cut.heads.binary_search_by(|h| h.chain.cmp(c)).is_ok_and(|i| cut.heads[i].seq >= *seq));
        if lacks && self.refresh_cut.as_ref().is_none_or(|c| c.at.frame < cut.at.frame) {
            self.refresh_cut = Some(cut.clone());
        }
        lacks
    }

    /// Rung 1's base rule (v0.1.3, the design note's 4; @engine-architect's check): whether `Cv`'s held state, with
    /// vector `cv` at `cv_frame`, is a valid base for `cut`'s set: the set, folded to `cv_frame`, has `cv`. The fold
    /// starts as P6's does for a covered cut: at the newest of the fold's marks from the tail to `cv_frame` that holds
    /// nothing past the cut's heads, else at the tail's own state, and folds the cut's entries
    /// (`EntrySource::entries_for_cut`) frame by frame. It goes on to the cut's frame, where the set must end at the
    /// cut's heads (L1). A start it can't find, a frame the source no longer keeps, or a set that doesn't end at the
    /// heads is no base: refused, so rung 2 runs, never a replay of a wrong set.
    /// C: `cut`'s set vector, folded on from the newest covered cut folded before it (`fold_last`) through the frames
    /// between the two; `None` when that can't give it, and `rerun_root_at` folds from the fold's start. It can while
    /// `cut_vectors` still holds the last cut's vector (every change that voids one clears it there), the last cut
    /// is at or below this one and its set is within this one's (each chain's head at or below), and, with a swap's
    /// T below the last cut's frame, the vector there is held. The last cut's set is then this cut's below its frame
    /// exactly when every entry this cut adds to it is stamped at or above that frame: the frames between show each
    /// such entry, counted, and nothing of the last cut's own. Otherwise (an entry the newer cut adds stamped lower,
    /// which stamps-alone allows) the whole fold runs, as before.
    ///
    /// The last cut's set is this one's below only if each chain's prefix is the same entries, not only as long
    /// (@neon-reviewer's pre-landing review, H1): an equivocating author can sign two entries at one seq, and two
    /// proposals can name one each. So the vectors share the held state's base, a head at the same seq names the same
    /// entry, and a chain this cut extends links its first added entry to the last cut's head (by the hash chain, the
    /// whole prefix is then the same). Otherwise the whole fold runs.
    fn fold_on(
        &mut self,
        cut: &Cut,
        t: Option<Frame>,
        held_base: Option<Hash>,
        source: &dyn EntrySource,
    ) -> Option<Result<Vector, RootError>> {
        let head = |c: &ChainId| cut.heads.binary_search_by(|h| h.chain.cmp(c)).map_or(0, |i| cut.heads[i].seq);
        let named = |c: &ChainId| cut.heads.binary_search_by(|h| h.chain.cmp(c)).ok().map(|i| cut.heads[i].entry);
        let (last, v) = self.fold_last.as_ref()?;
        let from = last.at.frame;
        let usable = from <= cut.at.frame
            && self.cut_vectors.get(&last.at) == Some(v)
            && v.base() == held_base
            && last.heads.iter().all(|h| h.seq <= head(&h.chain))
            && last.heads.iter().all(|h| head(&h.chain) > h.seq || named(&h.chain) == Some(h.entry))
            && t.is_none_or(|t| t >= from || self.cut_vectors_t.contains_key(&last.at));
        if !usable {
            return None;
        }
        let old = |c: &ChainId| last.heads.binary_search_by(|h| h.chain.cmp(c)).map_or(0, |i| last.heads[i].seq);
        let old_entry = |c: &ChainId| last.heads.binary_search_by(|h| h.chain.cmp(c)).ok().map(|i| last.heads[i].entry);
        let mut v = v.clone();
        let mut fresh: BTreeMap<ChainId, u64> = BTreeMap::new();
        let mut vt = t.filter(|&t| t < from).and_then(|_| self.cut_vectors_t.get(&last.at).cloned());
        for g in (from.0..cut.at.frame.0).map(Frame) {
            if Some(g) == t {
                vt = Some(v.clone());
            }
            let Some(es) = source.entries_for_cut(cut, g) else { return Some(Err(RootError::Damaged)) };
            for e in &es {
                let c = &e.entry.chain;
                if e.entry.seq <= old(c) {
                    return None;
                }
                // The first entry this cut adds to a chain the last cut held links to that cut's head.
                if e.entry.seq == old(c) + 1 && old(c) > 0 && e.entry.prev != old_entry(c) {
                    return None;
                }
                *fresh.entry(e.entry.chain).or_default() += 1;
            }
            v.fold_entries(g, &es);
        }
        let adds = |c: &ChainId| head(c).saturating_sub(old(c));
        let exact = cut.heads.iter().all(|h| fresh.get(&h.chain).copied().unwrap_or(0) == adds(&h.chain))
            && fresh.keys().all(|c| cut.heads.binary_search_by(|h| h.chain.cmp(c)).is_ok());
        if !exact {
            return None;
        }
        if let Some(vt) = vt {
            self.cut_vectors_t.insert(cut.at, vt);
        }
        self.reruns.folded_on += 1;
        Some(Ok(v))
    }

    fn cv_is_base_for(&self, cut: &Cut, cv_frame: Frame, cv: &Vector, source: &dyn EntrySource) -> bool {
        let head = |c: &ChainId| cut.heads.binary_search_by(|h| h.chain.cmp(c)).map_or(0, |i| cut.heads[i].seq);
        let within = |v: &Vector| v.base() == cv.base() && v.chains().all(|(c, m)| m.seq <= head(c));
        let tail = self.tail();
        // `Cv` below the tail (cuts went `Diverged` while the floor moved on): no fold start at or below it, and the
        // range below would run backwards (@engine-architect's M1). Not a base.
        if tail > cv_frame {
            return false;
        }
        let start = (self.fold_marks.range(tail..=cv_frame).rev())
            .find(|(_, m)| within(m))
            .map(|(k, m)| (*k, m.clone()))
            .or_else(|| self.state_vector(tail).filter(|v| within(v)).map(|v| (tail, v)));
        let Some((k, mut v)) = start else { return false };
        for g in (k.0..cut.at.frame.0).map(Frame) {
            if g == cv_frame && v != *cv {
                return false;
            }
            let Some(es) = source.entries_for_cut(cut, g) else { return false };
            v.fold_entries(g, &es);
        }
        if cut.at.frame == cv_frame && v != *cv {
            return false;
        }
        v.chains().all(|(c, m)| m.seq == head(c))
            && (v.base().is_some() || cut.heads.iter().all(|h| v.chain(&h.chain).is_some()))
    }

    /// The frames of the kept final cuts, oldest first (S7 row 4b, piece 2).
    pub fn kept_cuts(&self) -> Vec<Frame> {
        self.kept.keys().copied().collect()
    }

    /// Kept final cuts that kept the held whole snapshot because their live keyframe was gone ([`Self::kept_due`]'s
    /// hold refused by the ring's owed caps). Not a cut in the span whose live keys a re-base below a standing T
    /// dropped ((ii)): none is kept there by design.
    pub fn kept_key_unheld(&self) -> u64 {
        self.kept_key_unheld
    }

    /// The kept cuts' images' bytes as the ring counts them ([`capped_bytes`]: groups in full, each base once).
    fn kept_image_bytes(&self) -> usize {
        capped_bytes(self.kept.values().filter_map(|k| k.image.as_deref()))
    }

    /// Whether the kept cut at `f` keeps a grouped image ([`Kept::image`]), if a cut is kept there: a diagnostic.
    pub fn kept_image_grouped(&self, f: Frame) -> Option<bool> {
        self.kept.get(&f).map(|k| k.image.is_some())
    }

    /// Kept cuts' images the byte cap dropped, the cuts staying.
    pub fn kept_images_dropped(&self) -> u64 {
        self.kept_images_dropped
    }

    /// The kind of base a re-run job at `k` starts from, and so the one [`Self::rerun_seed`] seeds from: the state at
    /// `k` whose vector is the set's there (the base the fold found), by precedence a kept cut, a swapped-in copy's
    /// state, a derived state, the first state, a ring keyframe; a kept cut split by whether it keeps its image.
    fn base_kind(&self, k: Frame) -> Option<BaseKind> {
        let set = self.fold_marks.get(&k);
        let fits = |v: &Vector| set.is_none_or(|s| s == v);
        if let Some(kept) = self.kept.get(&k).filter(|s| fits(&s.vector)) {
            return Some(if kept.image.is_some() { BaseKind::KeptGrouped } else { BaseKind::KeptWhole });
        }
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
    /// its base holds it (a kept cut's grouped image, or a ring, derived or first state's keyframe; none for a whole
    /// base), the live history's keyframe at K and at P0 (the ring's newest), the live entry log over K..P0 when it
    /// covers them, and the seeds the entries alone name: the removed entries' touches in the replaced history and the
    /// added entries' declared ones.
    fn dry_input(&self, k: Frame, source: &dyn EntrySource) -> crate::l4dry::DryIn {
        let key_k = match self.base_kind(k) {
            Some(BaseKind::KeptGrouped) => self.kept.get(&k).and_then(|c| c.image.clone()),
            Some(BaseKind::Derived) => self.derived.get(&k).map(|s| s.image.clone()),
            Some(BaseKind::First) => self.first.as_ref().map(|(_, s)| s.image.clone()),
            Some(BaseKind::Ring) => self.ring.get(k).map(|s| s.image.clone()),
            Some(BaseKind::KeptWhole | BaseKind::Swapped) | None => None,
        };
        let live_k =
            (self.ring.get(k).map(|s| s.image.clone())).or_else(|| self.kept.get(&k).and_then(|c| c.image.clone()));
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
        if self.config.masked_refuse_all {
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
        // The live history's world at K, as the dry run reads its physics: the ring's key there, else the kept cut's.
        let live_world = match self.ring.get(k) {
            Some(key) if key.set => return Err("no_live_key_at_k"),
            Some(key) => key.world.clone(),
            None => self.kept.get(&k).map(|c| c.world.clone()).ok_or("no_live_key_at_k")?,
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

    /// The frame from which a final cut is kept ([`KeptPolicy::every`] past the newest kept cut; any frame before the
    /// first). A vote at or above it leaves the keyframe there owed until the floor passes it, so the kept cut keeps
    /// the live keyframe, grouped where the ring grouped it ((A)'s hold, @engine-architect).
    fn kept_due(&self) -> Frame {
        self.kept.last_key_value().map_or(Frame(0), |(f, _)| Frame(f.0.saturating_add(self.config.kept.every.max(1))))
    }

    /// S7 row 4b, piece 2: an off-loop copy at the newest kept final cut at or below `fb`, and that cut's frame `k`.
    /// The merge job replays the final entries in `[k, fb)` on its own thread ([`OffLoop::replay_to`]). Cheap: a
    /// copy-on-write world and one physics world built from the kept transfer. `runner`: a fork of the live runner
    /// over the same modules, for a world with scripts.
    ///
    /// [`OffLoop::replay_to`]: crate::offloop::OffLoop::replay_to
    pub fn restore_final(
        &self,
        fb: Frame,
        runner: Option<Box<dyn ScriptRunner>>,
    ) -> Result<(crate::offloop::OffLoop<W>, Frame), crate::offloop::RestoreError>
    where
        W: Clone,
    {
        use crate::offloop::{OffLoop, RestoreError};
        let Some((&k, kept)) = self.kept.range(..=fb).next_back() else {
            return Err(RestoreError::TooOld { oldest: self.kept.keys().next().copied() });
        };
        let transfer = Transfer::from_bytes(&kept.transfer)?;
        let mut r = self.copy_at(&kept.world, &transfer, kept.global, k, None, runner)?;
        r.vector = kept.vector.clone();
        Ok((OffLoop::at_cut(r, k, kept.root), k))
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
        let mut r = ReplicaImpl::new(self.world.clone(), self.config.clone())?;
        // `new` took a root at frame 0 of the present, which writes the physics rows into the world: put the saved
        // world in its place.
        r.world.restore(saved);
        let settings = r.world.settings();
        let config = physics_config(r.config.physics, &settings, settings.rate)?;
        r.physics = PhysicsWorld::from_transfer_hashed(config, transfer, &global.0)?;
        // Off the live history for good, as `root_at_cut`'s re-step is: no prediction starts or runs in the copy, so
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

    /// What a re-run's copy at `k` is built from (P3): the kept final cut's transfer there, or a keyframe's image (a
    /// ring keyframe, a derived state or the first state) with a snapshot of this world's registry (pe-physics's
    /// `from_image_with`), and that state's vector ([`CopyFrom::build`]).
    fn rerun_seed(&self, k: Frame) -> Option<CopyFrom<W>>
    where
        W: Clone,
    {
        let (world, config) = (self.world.clone(), self.config.clone());
        // P4b: the copy runs scripts with a fork of the live runner, whenever it forks: the re-run may cross the
        // world's first activation (the late entry may be the commit). A runner that can't fork gives no copy in a world
        // with scripts; one without needs no runner.
        let runner = match self.runner.as_deref() {
            Some(live) => match live.fork_runner() {
                Some(fork) => Some(fork),
                None if !self.world.scripted() => None,
                None => return None,
            },
            None => None,
        };
        // The state at `k` whose vector is the set's there (the base the fold found, `valid_base`): several may be kept
        // at one frame, a kept final cut's and a swapped-in copy's (P6) on different lines, and only one is the base.
        // The base is the one `base_kind` names, its precedence written once.
        let key = match self.base_kind(k)? {
            BaseKind::KeptGrouped | BaseKind::KeptWhole => {
                let kept = self.kept.get(&k)?;
                let physics = SeedPhysics::Transfer(kept.transfer.clone(), kept.global);
                let (saved, vector) = (kept.world.clone(), kept.vector.clone());
                return Some(CopyFrom { world, config, saved, physics, frame: k, stale: None, vector, runner });
            }
            // P6: a state a swapped-in copy saved, through that copy's registry.
            BaseKind::Swapped => {
                let state = self.rerun_states.get(&k)?;
                let physics = SeedPhysics::Image(state.image.clone(), state.registry.clone());
                let (saved, vector) = (state.world.clone(), state.vector.clone());
                return Some(CopyFrom { world, config, saved, physics, frame: k, stale: None, vector, runner });
            }
            BaseKind::Derived => self.derived.get(&k)?,
            BaseKind::First => self.first.as_ref().map(|(_, s)| s)?,
            BaseKind::Ring => self.ring.get(k)?,
        };
        let physics = SeedPhysics::Key(key.image.clone(), Arc::new(self.physics.registry_snapshot()));
        let (saved, stale, vector) = (key.world.clone(), key.stale, key.vector.clone());
        Some(CopyFrom { world, config, saved, physics, frame: k, stale, vector, runner })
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

    /// The domain this replica's physics is (S7 row 4b's staged switch).
    pub(crate) fn domain(&self) -> DomainId {
        self.domain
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

    /// The scratch records a step with `live = false` keeps, cleared (S7 row 4b: the off-loop copy reads none).
    /// This state's world save and physics image, for a re-run copy's own kept states (P3).
    pub(crate) fn save_state(&mut self) -> Option<(W::Saved, WorldImage)> {
        let image = self.physics.save_image().ok()?;
        Some((self.world.save(), image))
    }

    /// Back to a state of this replica's own physics world, saved at `k` with `vector` ([`Self::save_state`]): a
    /// re-run copy's restart (P3). Physics first, so a refusal leaves the world as it was. No stale rows: a copy steps
    /// unscripted worlds only (it has no runner; a scripted world fails its job), whose roots write every row, so a
    /// state it saved never lacks them (@engine-architect's L3).
    pub(crate) fn restore_state(
        &mut self,
        k: Frame,
        world: &W::Saved,
        image: &WorldImage,
        vector: &Vector,
    ) -> Result<(), PhysicsError> {
        self.physics.restore_image(image)?;
        self.world.restore(world);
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
        self
    }

    /// [`Self::with_reruns`], each job on a thread of its own (the app's case), which runs `on_start` first (to lower
    /// its priority).
    pub fn with_threaded_reruns(mut self, on_start: Option<fn()>) -> Self
    where
        W: Clone + 'static,
        W::Saved: 'static,
    {
        self.rerun_start = Some(start_rerun::<W>);
        self.rerun_thread = Some(on_start);
        self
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

    /// Test hook: let a swap land on the floor, replacing the floor's key with the copy's state, as before fault 3's
    /// cure (glue item), so a row can make the floor's state hold an entry its cut leaves out.
    #[doc(hidden)]
    pub fn with_swap_at_the_floor(mut self) -> Self {
        self.swap_at_floor = true;
        self
    }

    /// Test hook: a re-base below a standing T rolls the live line back to the floor, as before (ii), so fix (i)'s
    /// backstop (the re-base at the floor's move to T) still has a row.
    #[doc(hidden)]
    pub fn with_rebase_below_t(mut self) -> Self {
        self.rebase_below_t = true;
        self
    }

    /// The re-bases' excused spans armed for the next advance (tests: (ii)'s kept-line re-base arms none).
    #[doc(hidden)]
    pub fn excused_spans(&self) -> Vec<(Frame, Frame)> {
        self.excused.clone()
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

    /// The cap on held-over entries (L1), lowered for its test.
    #[doc(hidden)]
    pub fn with_held_over_cap(mut self, cap: usize) -> Self {
        self.held_over_max = cap;
        self
    }

    /// The frame of the last swap, while the floor is below it (P4).
    pub fn rerun_floor(&self) -> Option<Frame> {
        self.rerun_floor.map(|(f, _)| f)
    }

    /// A measurement's hook (R3's split, @engine-architect): the parts of a root at the live frame, timed one by one, as
    /// [`Self::take_root_at`] runs them unmasked (the physics rows, writing them into the world model, the tree hash),
    /// then what a check off the live thread would cost this thread instead (a physics image with its registry
    /// snapshot, and a world save). It writes the rows the live step wrote at this frame already.
    #[doc(hidden)]
    pub fn measure_root_parts(&mut self) -> Option<[Duration; 5]> {
        let t = std::time::Instant::now();
        let (rows, _, global) = self.physics_rows().ok()?;
        let rows_t = t.elapsed();
        let t = std::time::Instant::now();
        self.world.write_physics(&rows, global);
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

    /// How many of the live history's grid frames keep their transfer and keyframe for a matched cut (5.4): those from
    /// the floor up, at most 16 (`LIVE_KEPT`).
    pub fn live_kept(&self) -> usize {
        self.live_transfers.len()
    }

    /// The live root at a cut-grid frame, if it has been taken and is still kept. A re-step of an unscripted world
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
        let key = self.ring.get(frame)?.clone();
        let live = (self.world.save(), self.physics.save_image().ok()?, self.frame, self.taken.take(), self.stale_rows);
        // A scratch region: the coupling log stays out of it and goes back as it was (L4's (a)).
        let log = self.physics.suspend_couplings();
        self.world.restore(&key.world);
        let restored = self.physics.restore_keyframe(&key.image).is_ok();
        self.frame = frame;
        let root = restored.then(|| self.take_root());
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
        let back = self.physics.restore_image(&live.1).is_ok();
        self.physics.resume_couplings(log);
        if !restored || !back {
            self.faults += 1;
        }
        self.frame = live.2;
        self.taken = live.3;
        self.stale_rows = live.4;
        root
    }

    /// (M2 F1, 4d) The signature interval: `sig_every` rounded to the cut grid ([`pe_seams::sig_interval`]).
    fn sig_interval(&self) -> u64 {
        pe_seams::sig_interval(self.config.sig_every, self.config.cut_every)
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
        self.sig_heads.insert(at, SigState::new(heads, root));
        self.trim_sig_heads();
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

    /// (M2 F1) The heads and set digest of the state recorded at signature frame `at` (@api-eng's second call for F5).
    pub fn heads_at(&self, at: Frame) -> Option<(&[ChainHead], Hash)> {
        self.sig_heads.get(&at).map(|s| (s.heads.as_slice(), s.digest))
    }

    /// (M2 F1) The frame signatures due, at most `max` of them, oldest first (design note 2.3). `window_low`: the
    /// lowest frame of the on-loop rollback window, below which a rollback no longer changes a state; `horizon`: the
    /// source's h, below which a frame is settled. A recorded frame below the window is due:
    /// 1. if this member never signed it;
    /// 2. if its digest changed since (a re-run passed it), at a multiple of 10 x N;
    /// 3. if its digest changed since and it is settled, at every multiple of N, or only at multiples of 10 x N when
    ///    more than 10 such frames are due at once (a silent member's return).
    ///
    /// Its root is the one recorded with its heads: taken by the live step that recorded them, or by the re-run's copy
    /// that passed the frame. Where none was (a root owed under E3, or a previewed state), it is the owed keyframe's
    /// ([`Self::grid_root`]) when no preview reaches the frame, else [`Self::root_of_set`]'s re-step from an unflagged
    /// base: at most one of those per call, so the re-steps stay off the frame's critical path (@fable-reviewer's
    /// condition 3). A frame whose root can't be had is left for a later call: a later re-step through it records it
    /// again. What is returned counts as signed.
    pub fn sig_points(
        &mut self,
        window_low: Frame,
        horizon: Option<Frame>,
        max: usize,
        source: &dyn EntrySource,
    ) -> Vec<SigPoint> {
        let n = self.sig_interval();
        let settled = |f: Frame| horizon.is_some_and(|h| f < h);
        let changed: BTreeSet<Frame> = (self.sig_heads.range(..window_low))
            .filter(|(f, s)| self.sig_signed.get(f).is_some_and(|d| *d != s.digest))
            .map(|(f, _)| *f)
            .collect();
        let settled_changed: Vec<Frame> = changed.iter().copied().filter(|f| settled(*f)).collect();
        if settled_changed.len() > 10 {
            // More than 10 became due at once (a silent member's return): only the multiples of 10 x N are signed, and
            // the others count as covered, so they don't come due one by one after.
            for f in settled_changed.iter().filter(|f| !f.0.is_multiple_of(10 * n)) {
                if let Some(state) = self.sig_heads.get(f) {
                    self.sig_signed.insert(*f, state.digest);
                }
            }
        }
        let changed: BTreeSet<Frame> = changed
            .into_iter()
            .filter(|f| self.sig_signed.get(f) != self.sig_heads.get(f).map(|s| &s.digest))
            .collect();
        let due: Vec<Frame> = (self.sig_heads.range(..window_low))
            .map(|(f, _)| *f)
            .filter(|f| {
                let tenth = f.0.is_multiple_of(10 * n);
                match self.sig_signed.get(f) {
                    None => true,
                    Some(_) if !changed.contains(f) => false,
                    Some(_) => tenth || settled(*f),
                }
            })
            .collect();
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
            self.sig_signed.insert(f, digest);
            out.push(SigPoint { frame: f, digest, root });
        }
        out
    }

    /// (M2 F1; @api-eng's first call, for F5's donor) The signature point of the newest state this replica keeps at or
    /// below `at_or_below`: a kept cut's state or a ring keyframe, whichever is newer, off the signature grid as often as
    /// not (kept states thin with age). Its heads are made absolute ([`Self::heads_of_kept`]). A kept cut's root is its
    /// certified one; a ring keyframe's is taken by [`Self::root_of_set`], so only one at or above the base frame serves
    /// (@neon-reviewer's M2 on F1b: one below it doesn't shadow an older kept cut). `None` where no such state is kept,
    /// its heads can't be made absolute, or its root can't be had. pe-agree signs it for the asker alone, outside the
    /// shared signatures.
    pub fn sig_point_at(&mut self, at_or_below: Frame, source: &dyn EntrySource) -> Option<(SigPoint, Vec<ChainHead>)> {
        let (k, vector, kept_root) = self.newest_kept(at_or_below)?;
        let heads = self.absolute_heads(&vector)?;
        let root = match kept_root {
            Some(root) => root,
            None => self.root_of_set(k, &heads, source).ok()?,
        };
        Some((SigPoint { frame: k, digest: digest_of(&heads), root }, heads))
    }

    /// (M2 F1) The newest kept state's frame at or below `at_or_below`, and its absolute heads.
    pub fn heads_of_kept(&self, at_or_below: Frame) -> Option<(Frame, Vec<ChainHead>)> {
        let (k, vector, _) = self.newest_kept(at_or_below)?;
        Some((k, self.absolute_heads(&vector)?))
    }

    /// (M2 F1) The newest state kept at or below `at_or_below` that a signature can root: a ring keyframe at or above
    /// the base frame (rooted by a set re-step), or a kept final cut (its certified root, given here).
    fn newest_kept(&self, at_or_below: Frame) -> Option<(Frame, Vector, Option<Hash>)> {
        let base = self.base_frame();
        let ring = (self.ring.at_or_before(at_or_below)).filter(|(k, _)| *k >= base).map(|(k, key)| (k, &key.vector));
        let kept = self.kept.range(..=at_or_below).next_back().map(|(k, s)| (*k, &s.vector, s.root));
        match (ring, kept) {
            (Some(r), Some(c)) if c.0 > r.0 => Some((c.0, c.1.clone(), Some(c.2))),
            (Some(r), _) => Some((r.0, r.1.clone(), None)),
            (None, Some(c)) => Some((c.0, c.1.clone(), Some(c.2))),
            (None, None) => None,
        }
    }

    /// (M2 F1; @fable-reviewer's A1 and the answer to F1b's question) My root of the state at `at` with exactly `heads`
    /// applied: the cut-root path a vote takes (the live root where the live history stepped exactly that set and took
    /// one there; else an owed keyframe or a re-step from an unflagged base, never a previewed live state), with each
    /// frame's entries selected by the heads ([`EntrySource::entries_at`] filtered by [`Cut::includes`]) rather than by
    /// a cut's ancestry. Scratch only: nothing is held, voted or kept as a live root.
    pub fn root_of_set(&mut self, at: Frame, heads: &[ChainHead], source: &dyn EntrySource) -> Result<Hash, RootError> {
        if at > self.frame {
            return Err(RootError::NotYetSimulated);
        }
        if at < self.base_frame() || self.imported.is_some_and(|i| at < i.0.frame) {
            return Err(RootError::NotKept);
        }
        let at_ref = CutRef { line: pe_seams::LineId::origin(), height: u64::MAX, frame: at };
        let cut = Cut { at: at_ref, heads: heads.to_vec() };
        let set = SetSource(source);
        let from = self.first_difference(&cut, &set).unwrap_or(at);
        if from == at
            && self.config.reuse_live
            && !self.preview_at_or_below(at)
            && let Some(&root) = self.live.get(&at)
        {
            return Ok(root);
        }
        let start = self.start_for(from, at, None).ok_or(RootError::Damaged)?;
        // (M4) A vote's or finalize's re-step leaves its records in the scratch for `rebase_on_floor`: this one runs
        // between them and puts everything back as it found it.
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
        let (root, held) = result?;
        // (L2) The state re-stepped must hold exactly the set asked for: a set that differs below the base isn't seen
        // by `first_difference`.
        let mut want = heads.to_vec();
        want.sort();
        let got = self.absolute_heads(&held.vector).map(|mut h| {
            h.sort();
            h
        });
        if got.as_ref() != Some(&want) {
            self.sig_counts.wrong_set += 1;
            return Err(RootError::Damaged);
        }
        Ok(root)
    }

    /// (M2 F1) The frame signatures' counts: signature frames passed without a record, records dropped for a root that
    /// can't be had, and set roots refused for a state that wasn't the set asked for.
    pub fn sig_counts(&self) -> SigCounts {
        self.sig_counts
    }

    /// The frame below which nothing changes again (rung 1 aside).
    pub fn floor_frame(&self) -> Frame {
        self.floor.as_ref().map_or(Frame(0), |f| f.cut.at.frame)
    }

    /// The world model's state at `Cv`, the newest final cut whose root this replica matched, and that cut's frame
    /// (@engine-architect, for pe-api's `WorldSource::final_`). `None` before the first agreed finalize.
    /// It is not the floor's: the floor moves to a final cut I diverged at too. It is exactly the cut's entries, never
    /// a prediction. A rollback, a replay or an import leaves it as it is, and only a finalize that answers `Agreed`
    /// moves it.
    pub fn agreed_state(&self) -> Option<(Frame, &W::Saved)> {
        let (cut, root) = self.cv.as_ref()?;
        self.held.get(root).map(|h| (cut.at.frame, &h.world))
    }

    /// My own held state at `cut`: the root I voted there, the one a finalize found I diverged with, a final one, or
    /// the floor's, held at the cut's frame. It is `import_at_cut`'s base, and `saved_at_cut` answers it, so the two
    /// can't name different states.
    fn own_held_at(&self, cut: &Cut) -> Option<&Held<W::Saved>> {
        let mine = (self.voted.get(&cut.at).copied())
            .or(self.diverged.filter(|d| d.0 == cut.at).map(|d| d.1))
            .or(self.finals.iter().find(|f| f.0 == cut.at).map(|f| f.1))
            .or(self.floor.as_ref().filter(|f| f.cut.at == cut.at).map(|f| f.root));
        mine.and_then(|r| self.held.get(&r)).filter(|h| h.frame == cut.at.frame)
    }

    fn is_cut_frame(&self, f: Frame) -> bool {
        f.0.is_multiple_of(self.config.cut_every) || self.replay.as_ref().is_some_and(|r| r.cut.at.frame == f)
    }

    /// The live world's awake bodies: a rough measure of what a re-step costs (crate::resim).
    fn awake_count(&self) -> u32 {
        u32::try_from(self.physics.awake_body_count()).unwrap_or(0)
    }

    /// The lowest frame a rollback may reach: the floor, or a replay's cut frame while the replay runs.
    fn rollback_floor(&self) -> Frame {
        let floor = self.base_frame().max(self.rerun_floor.map_or(Frame(0), |(t, _)| t));
        self.replay.as_ref().map_or(floor, |r| floor.max(r.cut.at.frame))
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
    /// a replay's cut frame exactly what S3 answers for that cut ([`EntrySource::entries_for_cut`], S3 v1.4). `None`
    /// when the source keeps the frame's entries neither in memory nor on disk (S3 v1.2).
    fn entries_for<'s>(&self, source: &'s dyn EntrySource, f: Frame) -> Option<Cow<'s, [SignedEntry]>> {
        match &self.replay {
            Some(r) if f < r.cut.at.frame => source.entries_for_cut(&r.cut, f).map(Cow::Owned),
            _ => entries_kept(source, f, &self.spill_reads),
        }
    }

    // ---- one frame --------------------------------------------------------------------------------------------------

    /// Step `self.frame` with these entries, given in agreed order (replica.md 3). They apply in apply order
    /// ([`apply_order`]: by the world model's phase, then agreed order), the one path for every step: live, in a
    /// re-simulation, in rung 1's replay and in the re-step for a root at a cut. Live frames record their outcomes,
    /// the ids they stepped, their roots and keyframes; a scratch frame (a root at a cut computed off the live
    /// history) records nothing. Returns the root if the next frame is a cut frame.
    fn step(&mut self, entries: &[&SignedEntry], live: bool) -> Option<Hash> {
        let mut acc = self.begin_frame(live)?;
        for e in apply_order(entries.iter().copied(), W::phase) {
            self.apply_one(&mut acc, e, live);
        }
        self.finish_frame(acc, live)
    }

    /// The start of [`Self::step`]: `None` when the frame is not stepped (a scripted world with no runner). Row 4b's
    /// off-loop copy calls the three parts itself, one entry at a time, in the same order.
    pub(crate) fn begin_frame(&mut self, live: bool) -> Option<FrameStep> {
        let f = self.frame;
        // A world with scripts needs a runner (crate::logic). Without one the frame is not stepped: nothing changes,
        // and each stop counts one fault. A frame's own entries never make a script run in it: a code commit is pending
        // until a quorum attests it, and activates at the end of a frame (logic.md 6.2a).
        if self.runner.is_none() && self.world.scripted() {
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
            for (_, module, at) in self.world.script_activations() {
                if at <= f && runner.wait_loaded(&module, &cancel).is_err() {
                    return None;
                }
            }
        }
        // Stepped: a stop at or below this frame is over, and a later one there counts again.
        let at = if live { &mut self.refused_at } else { &mut self.scratch_refused_at };
        *at = at.filter(|&r| r > f);
        let resimulated = f < self.reached;
        // The replay costs (crate::costs), only with a probe: what the physics reads in this step, and its timers.
        let probe = self.costs.is_some();
        let reads = probe.then(PhysicsReads::new);
        let step_t = probe.then(std::time::Instant::now);
        let t_entries = probe.then(std::time::Instant::now);
        if !pe_core::fpenv::check_and_reset() {
            self.counters.fp_resets += 1;
        }
        // Track R's observer: each entry's identity, outcome and touched bodies (the authors' hands and players are
        // added once the frame's hand rows are read).
        let observe = self.reach.is_some() && live;
        let shadowing = observe && self.reach.as_ref().is_some_and(|o| o.shadowing());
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
            let recording = self.masked.is_some() && self.world.begin_reads();
            let pre = self.masked.is_some().then(|| self.world.save());
            let (outcome, fx) = self.world.apply(f, e);
            let reads = if recording { self.world.end_reads() } else { None };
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
            acc.heads.push((e.entry.chain, e.entry.seq, id));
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
                let done = bodies::reconcile(&self.world, &mut self.physics, self.origin, &fx.changed);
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
            heads,
            mine,
            observe,
            shadowing,
            log_entries,
            mut seen,
            mut shadow_ops,
        } = acc;
        let shadow_skip: Option<reach_probe::ShadowSkip> = None;
        let at = || probe.then(std::time::Instant::now);
        stage.entries = t_entries.map_or(0, costs::since).saturating_sub(digest_ns);
        let t_logic = at();
        let mut events = Vec::new();
        // E3: a scripted world's scripts may read `BodyState` rows. Where a re-step left the newest grid frame's rows
        // unwritten (the world was unscripted then; a code commit can make it scripted since), write them now, as an
        // in-order history has them, before any script runs (@design-reviewer's M1 on 096fc0f2).
        if self.stale_rows.is_some() && self.world.scripted() {
            self.catch_up_rows();
        }
        self.stage_scripts.clear();
        self.shadow_logic.clear();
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
        let shadow_before = shadowing.then(|| (self.world.players(), self.world.hands(), self.world.respawn_point()));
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
        if live && !self.body_targets.is_empty() {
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
        let shadow_scene = shadow_before.map(|(players, hands_before, respawn)| reach_probe::ShadowScene {
            players,
            hands_before,
            respawn,
            hands: hands.clone(),
            inputs: hands::SyncInputs {
                claims: self.world.claims(),
                physical: self.world.physical(),
                gravity: self.world.settings().gravity,
            },
        });
        let grab_ns = probe.then_some(&mut scan_ns);
        let (faults, reaches) =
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
        self.faults += u64::from(self.physics.step_holding(self.dt, &reaches).is_err());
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
            self.world.set_canonical(self.replay.as_ref().is_some_and(|r| f < r.cut.at.frame));
        }
        // Window 2: `end_frame`, which writes outside the entries too (expiries, pending hand packs' poses, every player
        // row; @engine-architect's Medium on piece 3, and their ruling (A)).
        let t_w2 = self.masked.is_some().then(std::time::Instant::now);
        let end_from = self.masked.is_some().then(|| self.world.save());
        let mut w2 = t_w2.map_or(0, |t| t.elapsed().as_nanos());
        let acts = self.world.end_frame(f);
        if let Some(before) = end_from {
            let t = std::time::Instant::now();
            self.check_end_frame_writes(f, &before);
            w2 += t.elapsed().as_nanos();
        }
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
        self.vector.fold_frame(f, heads);
        self.frame = next;
        // E3 (re-solve step 2; diverge-eng/resolve-e3-design.md): a re-step of an unscripted world takes no root on the
        // grid. A later rewind would likely replace it, and only a vote or finalize asks for it (`my_root`), which then
        // roots the cut from the keyframe saved here, kept until then (`Ring::owe`). A root's row write is a function
        // of the rows it is given, so a skipped one changes no later root. Scripts may read those `BodyState` rows
        // between cuts, so a scripted world keeps the root, as does a rung-1 replay, whose root at its cut is the point.
        // (M2 F1c) Not at a signature frame: its record needs its own state's root, and the live root and the owed
        // keyframe can both be gone before the floor reaches it when finality trails (a slow member's link: the floor
        // 2.5 s behind, the 16 live roots and the ring's thinned keyframes newer), so the frame would go unsigned. One
        // root each signature interval during a re-step.
        let owed = live
            && resimulated
            && self.config.skip_replay_roots
            && self.replay.is_none()
            && !self.world.scripted()
            && self.is_cut_frame(next)
            && !next.0.is_multiple_of(self.sig_interval());
        if owed {
            self.stale_rows = Some(next);
            self.shadow_owe(next);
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
        let root = (self.is_cut_frame(next) && !owed && !unrooted).then(|| {
            let t = probe.then(std::time::Instant::now);
            let root = self.take_root();
            root_ns = t.map_or(0, costs::since);
            [stage.root_rows, stage.root_write, stage.root_hash] = self.root_split;
            root
        });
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
        // (M2 F1) The state's heads at a signature frame, with the root just taken of that same state (never owed, as
        // above), unless the state is a preview's (C4, a late pose's), which no cut's root may come from.
        if live && next.0.is_multiple_of(self.sig_interval()) {
            let root = root.filter(|_| !self.preview_at_or_below(next));
            self.record_sig_heads(next, root);
        }
        if !live {
            self.scratch_events.insert(f, events);
            self.scratch_acts.insert(f, acts);
            if !hits.is_empty() {
                self.scratch_hits.insert(f, hits);
            }
        } else {
            self.note_events(f, events, resimulated);
            self.note_acts(f, acts);
            self.note_hits(f, hits);
            self.stepped.insert(f, ids);
            if self.config.policy.takes(next) || self.is_cut_frame(next) {
                let t = probe.then(std::time::Instant::now);
                self.keyframe(next);
                keyframe_ns += t.map_or(0, costs::since);
            }
            if owed {
                // A grouped key's base isn't in its bytes: at most one whole image per statics generation, which
                // the key that was it counts while kept (@engine-architect's Low on L3).
                let bytes = self.ring.get(next).map_or(0, |k| k.image.bytes());
                self.ring.owe(next, bytes, OWED_KEPT, OWED_BYTES);
            }
            if let Some(root) = root {
                self.live.insert(next, root);
                self.keep_live_transfer();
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
        let Some(runner) = self.runner.as_deref_mut() else { return };
        if !self.world.scripted() {
            if live {
                self.not_run.clear();
            }
            return;
        }
        let mut out = self.world.logic_stage(f, stage, runner);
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
            let done = bodies::reconcile(&self.world, &mut self.physics, self.origin, changed);
            self.reconciled(f, live, done);
        }
        self.counters.fp_resets += out.fp_resets;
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
        let keep = self.cv.as_ref().map_or(base, |c| c.0.at.frame.min(base));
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
        let mut keep = self.cv.as_ref().map_or(base, |c| c.0.at.frame.min(base));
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
    /// Returns the faults: refused physics calls and poses out of range.
    fn move_players(&mut self) -> u64 {
        let mut rows = self.world.players();
        // L4's masked chase: a parked player is the replaced history's; only the reach's walk.
        if self.physics.parked().is_some() {
            rows.retain(|r| !self.physics.is_parked(r.body));
        }
        let mut faults = players::sync(&mut self.physics, &rows, self.origin);
        if rows.is_empty() {
            return faults;
        }
        let (hands, claims) = (self.world.hands(), self.world.claims());
        let world = &self.world;
        let respawn = || world.respawn_point();
        let moved = players::move_all(&mut self.physics, &rows, &hands, &claims, self.origin, self.dt, &respawn);
        faults += moved.faults;
        self.world.write_grounds(&moved.grounds);
        let poses = moved.poses;
        faults + self.world.write_poses(&poses).len() as u64
    }

    /// The awake bodies of world objects: hand bodies are the replica's own (3.3).
    fn awake(&self, hands: &[HandRow]) -> Vec<ObjectId> {
        let awake = |id: &ObjectId| self.physics.is_awake(*id).unwrap_or(false);
        // L4's masked chase: a parked body (a held kinematic stays in the awake set) is never written back.
        let masked = self.physics.parked().is_some();
        let kept = |id: &ObjectId| !masked || !self.physics.is_parked(*id);
        self.physics.objects().filter(|id| awake(id) && !hands::is_hand(hands, *id) && kept(id)).collect()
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
    fn take_root(&mut self) -> Hash {
        self.take_root_at(self.frame)
    }

    /// [`Self::take_root`] for the physics world as frame `frame`'s (the shadow's frame; an import's cut).
    fn take_root_at(&mut self, frame: Frame) -> Hash {
        let probe = self.costs.is_some();
        let at = || probe.then(std::time::Instant::now);
        let (t_rows, mut t_write) = (at(), None);
        let rows = if self.masked.is_some() { self.masked_rows(frame) } else { self.physics_rows() };
        let taken = match rows {
            Ok((rows, transfer, global)) => {
                self.last_global = Some(global);
                self.shadow_note(frame);
                t_write = at();
                self.world.write_physics(&rows, global);
                if self.root_log.is_some() {
                    let (groups, leaves) = (self.cut_groups.take(), self.world.take_cut_leaves());
                    self.last_cut = groups.zip(leaves);
                }
                Some((transfer, global))
            }
            Err(_) => {
                self.faults += 1;
                None
            }
        };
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
        self.taken = taken.map(|(transfer, global)| Taken { frame: self.frame, root, transfer, global, key: None });
        self.stale_rows = None;
        root
    }

    /// Write grid frame `stale_rows`'s `BodyState` rows and `physics_global` into the world model, from the keyframe
    /// saved there (E3): the rows an in-order history's root wrote at that frame. Everything else is put back. A
    /// keyframe that is gone, or a refused restore, is a fault: the ring keeps it while anything depends on it.
    fn catch_up_rows(&mut self) {
        let Some(c) = self.stale_rows.take() else { return };
        let Some(key) = self.ring.get(c).cloned() else {
            self.faults += 1;
            return;
        };
        let Ok(image) = self.physics.save_image() else {
            self.faults += 1;
            return;
        };
        let world = self.world.save();
        let log = self.physics.suspend_couplings();
        self.world.restore(&key.world);
        let restored = self.physics.restore_keyframe(&key.image).is_ok();
        let rows = if restored { self.physics_rows().ok() } else { None };
        if rows.is_some() {
            self.shadow_note(c);
        }
        let back = self.physics.restore_image(&image).is_ok();
        self.physics.resume_couplings(log);
        self.world.restore(&world);
        match rows {
            Some((rows, _, global)) if back => self.world.write_physics(&rows, global),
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

    /// The live history just took its root and then its keyframe at a grid frame: the transfer its take_root
    /// serialized and that keyframe stay for a vote or `finalize` at that frame (5.4) until the floor passes it, for at
    /// most [`LIVE_KEPT`] grid frames, the oldest going first.
    fn keep_live_transfer(&mut self) {
        if let Some(mut t) = self.taken.take() {
            t.key = self.ring.get(t.frame).cloned();
            self.live_transfers.insert(t.frame, t);
            while self.live_transfers.len() > LIVE_KEPT {
                self.live_transfers.pop_first();
            }
        }
    }

    /// Every bound body's `BodyState` row, and the physics check hash with the canonical transfer it hashes, whose
    /// bytes a snapshot of this state takes (5.4).
    fn physics_rows(&mut self) -> Result<PhysicsRows, PhysicsError> {
        let rows = body_rows(&self.physics, &self.world.hands())?;
        // L1's id-free `physics_hash` (replica.md 5.1), with the canonical transfer's bytes kept for snapshots.
        let transfer = Bytes::from(self.physics.save_transfer()?.to_bytes());
        let global = if self.root_log.is_some() {
            // One encoding for the hash and the groups it composes (the root log's).
            let (hash, _, groups) = self.physics.physics_hash_and_groups()?;
            self.cut_groups = Some(groups);
            Hash(hash)
        } else {
            Hash(self.physics.physics_hash()?)
        };
        Ok((rows, transfer, global))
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
                    "reach groups equal {same} ({} vs {}), shared equal {shared_eq} {:?}",
                    mine.len(),
                    theirs.len(),
                    &shared[..2]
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
    /// history's unreached groups at `frame`. No transfer (a copy keeps none). A violation refuses.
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
        Ok((rows, Bytes::new(), Hash(global)))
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
    fn keyframe(&mut self, at: Frame) {
        let set = self.set_from.is_some();
        let prev =
            at.0.checked_sub(1)
                .and_then(|b| self.ring.at_or_before(Frame(b)))
                .filter(|(_, k)| set || !k.set)
                .map(|(_, k)| Arc::clone(&k.image));
        let t = std::time::Instant::now();
        match self.physics.save_keyframe(prev.as_deref(), self.config.keyframe_min_resting) {
            Ok((image, _)) => {
                if let Some(r) = self.l4log.as_deref_mut() {
                    let grouped = matches!(image, Keyframe::Grouped(_));
                    r.keyframe(grouped);
                    r.key_cost(grouped, u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX), image.bytes());
                }
                let stale = self.stale_rows;
                let key =
                    Key { world: self.world.save(), vector: self.vector.clone(), image: Arc::new(image), stale, set };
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
    fn replay_late_modules(&mut self, out: &mut Advance) {
        let Some(runner) = self.runner.as_deref() else { return };
        let floor = self.rollback_floor();
        let Some(from) = (self.missing_from.iter()).filter(|&(m, _)| runner.holds(m)).map(|(_, &f)| f.max(floor)).min()
        else {
            return;
        };
        if from >= self.frame {
            self.missing_from.retain(|m, _| !runner.holds(m));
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

    /// Restore the newest keyframe at or before `to` as the live state, dropping what the live history held after it.
    fn roll_back(&mut self, to: Frame) -> Option<Frame> {
        let replaced_end = self.replaced_end();
        let ReplicaImpl { ring, world, physics, .. } = self;
        let (k, key) = ring.at_or_before(to)?;
        // Physics first: it refuses a bad image before writing anything, so a refusal leaves the world and the
        // physics at the same frame (@chunks-reviewer's L2 on 40f9cca4).
        if physics.restore_keyframe(&key.image).is_err() {
            self.faults += 1;
            return None;
        }
        world.restore(&key.world);
        let (stale, vector) = (key.stale, key.vector.clone());
        // A key a late pose's preview wrote marks the live history from its frame, even where the mark was cleared
        // since (a swap keeps the ring below T); any other ends the mark.
        self.set_from = key.set.then(|| self.set_from.map_or(k, |s| s.min(k)));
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
        // Back below a standing T, the live line runs from a key without the late entries (a re-base below T, or a
        // roll-back whose key at T the trim dropped): marked for the floor's move to T (@neon-reviewer's M1).
        if self.rerun_floor.is_some_and(|(t, _)| k < t) {
            self.rerun_live_rebased = true;
            self.reruns.live_rebased += 1;
        }
        self.stale_rows = stale;
        self.vector = vector;
        self.ring.truncate_after(k);
        self.forget_after(k);
        self.root_work_changed_at(to);
        if let Some(active) = self.reach_restore() {
            let reached = self.reached;
            let start = self.shadow_start();
            let states = self.observed_states();
            if let Some(o) = self.reach.as_deref_mut() {
                o.rolled_back(k, reached, active, start, replaced_end);
                o.restored(k, states);
            }
        }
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
                self.rerun_followup = Some(self.rerun_followup.map_or(k, |g| g.min(k)));
            }
        }
        Some(k)
    }

    /// A running replay met a frame below the floor that S3's byte cap trimmed after the replay began. The replay
    /// cannot finish: it ends, and asked again it answers `NotKept`. Everything from the floor up is still kept, so
    /// the live state goes back to the floor's held snapshot, which is the pinned keyframe there again, and the next
    /// call re-simulates from the floor to `reached`. The member keeps simulating while rung 2 goes ahead
    /// (@design-reviewer). Outcomes below the floor stay as the replay left them: the replay's own up
    /// to where it stopped, none above. False if the floor's snapshot is not held in this physics world or is refused
    /// (a fault): the live state is then unchanged, and the caller stops instead.
    fn abandon_replay(&mut self) -> bool {
        let Some((at, root)) = self.floor.as_ref().map(|f| (f.cut.at.frame, f.root)) else { return false };
        let Some(key) = self.held_here(&root).map(|h| Key {
            world: h.world.clone(),
            vector: h.vector.clone(),
            image: h.image.clone(),
            stale: None,
            set: false,
        }) else {
            return false;
        };
        // `replay_to` dropped the floor's keyframe with the history it was replacing.
        self.ring.insert(at, key);
        self.pin_floor(at);
        if self.roll_back(at) != Some(at) {
            return false;
        }
        self.lost = self.replay.take().map(|r| (r.cut.at, RootError::NotKept));
        self.lineage += 1;
        // The replay's history below the floor goes; the next `advance` trims its keyframes there.
        self.live.retain(|f, _| *f >= at);
        self.live_transfers.retain(|f, _| *f >= at);
        self.stepped.retain(|f, _| *f >= at);
        self.live.insert(at, root);
        self.record_floor_sig(at, root);
        self.counters.deepest_rollback = self.counters.deepest_rollback.max(self.reached.0.saturating_sub(at.0));
        true
    }

    /// (M2 F1; @neon-reviewer's H1 on F1b) The live state was just put back to the floor's certified state at `at` (a
    /// re-base, or an abandoned replay), and the next step starts after `at`, so nothing records `at` again: at a
    /// signature frame its record becomes that state's heads and root. The replaced history's record would otherwise
    /// stay, and a root-less one would take the floor's root at the next fill, a digest paired with another state's
    /// root. Where the live state isn't at `at` (no keyframe restored), the record goes; the step through `at` records
    /// it again.
    fn record_floor_sig(&mut self, at: Frame, root: Hash) {
        if !at.0.is_multiple_of(self.sig_interval()) {
            return;
        }
        if self.frame == at {
            self.record_sig_heads(at, Some(root));
        } else {
            self.sig_heads.remove(&at);
        }
    }

    /// The live history after frame `k` is being replaced: its roots, stepped ids and outcomes go.
    fn forget_after(&mut self, k: Frame) {
        if let Some(log) = self.root_log.as_mut() {
            log.truncate_after(k);
        }
        self.missing_from.retain(|_, f| *f < k);
        self.live.retain(|f, _| *f <= k);
        self.live_transfers.retain(|f, _| *f <= k);
        self.stepped.retain(|f, _| *f < k);
        self.outcomes.retain(|_, (f, _)| *f < k);
    }

    /// Step the live history toward `present` within `budget` frames, continuing a replay first.
    fn run(&mut self, present: Frame, source: &dyn EntrySource, budget: &mut u64, out: &mut Advance) {
        loop {
            let target = if self.replay.is_some() { self.reached.max(present) } else { present };
            if self.frame >= target || *budget == 0 {
                break;
            }
            let Some(entries) = self.entries_for(source, self.frame) else {
                // No longer kept (S3 v1.2), and never stepped empty. Below the floor, a running replay met S3's byte
                // cap, which may trim there at any time: the replay is abandoned, and the live state goes back to the
                // floor, which is still kept.
                if self.replay.is_some() && self.frame < self.floor_frame() && self.abandon_replay() {
                    break;
                }
                // At or above the floor only the time cap trims (or S3 broke its contract): the live history stops
                // here, one fault per stop, until the frame can be stepped. A replay cannot finish past it.
                if self.stuck_at != Some(self.frame) {
                    self.faults += 1;
                    self.stuck_at = Some(self.frame);
                }
                // A replay stops here too: its root stands if it took it below this frame; otherwise its cut's root
                // needs this frame, and asked again it answers `Damaged`.
                if let Some(r) = self.replay.take() {
                    match r.root {
                        Some(root) => self.replayed = Some((r.cut.at, root)),
                        None => self.lost = Some((r.cut.at, RootError::Damaged)),
                    }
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
            let frame = self.frame;
            if let Some(r) = self.replay.as_mut().filter(|r| r.cut.at.frame == frame) {
                r.root = root;
            }
            if self.replay.as_ref().is_some_and(|r| r.root.is_some() && frame >= self.reached) {
                let r = self.replay.take().expect("checked");
                self.replayed = r.root.map(|root| (r.cut.at, root));
            }
        }
    }

    // ---- roots at cuts ----------------------------------------------------------------------------------------------

    // The d1 rule (a member votes and compares only at cuts whose entries it holds) is S3's alone: `wants_roots` and
    // `final_cut` hand over only such cuts. The replica cannot check it itself: a cut may cover void entries (late, or
    // stamped back), which `entries_at` rightly leaves out, so counting the entries it sees would refuse such a cut
    // for ever (@harness-eng, under S3's covered-only void rule). So it never answers `MissingEntries`.

    /// The first frame of the kept line's span ((ii), [`Self::kept_line`]) from the floor below the cut's frame: its
    /// state isn't a lacking cut's whatever its ids. Only `finalize` reads it, to re-base such a cut's records there;
    /// which state roots a set is the ids' question ([`Self::first_difference`]), so a vote or a frame signature's set
    /// root at or above T still takes the live root (@fable-reviewer's finding on 3c955001f).
    fn kept_line_from(&self, cut: &Cut) -> Option<Frame> {
        let base = self.base_frame();
        self.kept_line.map(|(from, t)| (from.max(base), t)).filter(|(f, t)| f < t && *f < cut.at.frame).map(|(f, _)| f)
    }

    /// The first frame from the floor below the cut's frame whose live entries are not exactly the cut's, compared in
    /// apply order, the order `stepped` records.
    fn first_difference(&self, cut: &Cut, source: &dyn EntrySource) -> Option<Frame> {
        (self.base_frame().0..cut.at.frame.0).map(Frame).find(|&g| {
            // A frame no longer kept counts as different (`my_root` refuses before asking).
            let Some(all) = source.entries_for_cut(cut, g) else { return true };
            let want: Vec<EntryRef> = apply_order(&all, W::phase).iter().map(|e| e.id()).collect();
            self.stepped.get(&g).is_none_or(|had| *had != want)
        })
    }

    /// One pass over the cut's entries from the base, with no physics (5.3): the first difference, as
    /// [`Self::first_difference`] finds it, and the digest of the cut's entries up to each frame in `marks` and up to
    /// the cut's frame.
    fn walk(&self, cut: &Cut, source: &dyn EntrySource, marks: &BTreeSet<Frame>) -> Walk {
        let at = cut.at.frame;
        let mut h = Hasher::new(HISTORY);
        let mut walk = Walk { difference: None, digests: BTreeMap::new() };
        for g in (self.base_frame().0..at.0).map(Frame) {
            if marks.contains(&g) {
                walk.digests.insert(g, h.finish());
            }
            // A frame no longer kept counts as different (`my_root` refuses before asking), and no digest passes it.
            let Some(all) = source.entries_for_cut(cut, g) else {
                walk.difference.get_or_insert(g);
                return walk;
            };
            let ids: Vec<EntryRef> = apply_order(&all, W::phase).iter().map(|e| e.id()).collect();
            if walk.difference.is_none() && self.stepped.get(&g).is_none_or(|had| *had != ids) {
                walk.difference = Some(g);
            }
            h.write_u64(ids.len() as u64);
            for id in &ids {
                h.write_hash(&id.0);
            }
        }
        walk.digests.insert(at, h.finish());
        walk
    }

    /// Where a vote's re-step for a cut at `at` starts (5.3): my root held at the newest voted cut on the grid above
    /// the ring's keyframe for `from`, at or below `at`, computed on this lineage, whose cut's entries up to its frame
    /// are this cut's (`walk`'s digest there). Otherwise the ring's keyframe. A root held off the grid is not one to
    /// resume from: it was saved after `take_root` wrote its rows, which a step through that frame never writes
    /// (@chunks-reviewer's L2 on 3aa8180d).
    fn resume_from(&self, from: Frame, at: Frame, walk: &Walk) -> Start {
        let ring = self.ring.at_or_before(from).map_or(Frame(0), |(k, _)| k);
        self.resume_above(ring, at, walk).unwrap_or(Start::Ring(from))
    }

    /// The newest of my vote roots held at a grid frame in (`above`, `at`] whose state is exactly the cut's entries
    /// from the base, by its mark (5.3).
    fn resume_above(&self, above: Frame, at: Frame, walk: &Walk) -> Option<Start> {
        let grid = |f: Frame| f.0.is_multiple_of(self.config.cut_every);
        let same = |c: &CutRef, root: &Hash| {
            let mark = walk.digests.get(&c.frame).map(|&history| Mark { lineage: self.lineage, history });
            self.held_here(root).is_some_and(|h| h.frame == c.frame && h.mark.is_some() && h.mark == mark)
        };
        (self.voted.iter())
            .filter(|(c, root)| c.frame > above && c.frame <= at && grid(c.frame) && same(c, root))
            .max_by_key(|(c, _)| c.frame)
            .map(|(_, &root)| Start::Held(root))
    }

    /// My root at the cut, computed (no cache) and held. A vote's re-step (`resume`) may start from a root I hold at
    /// an earlier cut (5.3). `finalize`'s always starts from the first difference, since its re-base on the floor
    /// takes that re-step's records from there (`rebase_on_floor`).
    fn my_root(&mut self, cut: &Cut, source: &dyn EntrySource, resume: bool) -> Result<Hash, RootError> {
        // At my last import's cut, my root is the imported one, with no re-step below it (S2 v1.2).
        if let Some((_, root)) = self.imported.filter(|i| i.0 == cut.at) {
            return Ok(root);
        }
        let at = cut.at.frame;
        if at < self.floor_frame() {
            return Err(RootError::NotKept);
        }
        // Below my last import there is no history of mine, so no root of mine will come: rung 2 is due there.
        if self.imported.is_some_and(|i| at < i.0.frame) {
            return Err(RootError::Damaged);
        }
        if self.stopped_short_of(at) {
            return Err(RootError::Damaged);
        }
        if at > self.frame {
            // The live history stopped below the cut for want of a runner: its root won't come.
            let stopped = self.refused_at.is_some_and(|r| r < at);
            let coming = !stopped && (at <= self.reached || self.replay.is_some());
            // C: a late entry below the cut re-simulates the live line under it, and the work toward this cut's root
            // (its re-step needs only the cut's entries) is still asked for: kept, not dropped two ticks on with all it
            // stepped. It goes on once the live line is back at the cut, whose history its walk compares.
            if coming && self.root_work.as_ref().is_some_and(|w| w.cut.at == cut.at) {
                self.root_any_asked = self.root_ticks;
                if !resume {
                    self.root_final_asked = Some(self.root_ticks);
                }
            }
            return Err(if coming { RootError::Pending } else { RootError::NotYetSimulated });
        }
        if self.replay.as_ref().is_some_and(|r| at > r.cut.at.frame || r.root.is_none()) {
            return Err(RootError::Pending);
        }
        // C: under a budget, a root far above the base is worked on across calls; a shorter one stays inline, as
        // before, so a steadily late member's votes (a few seconds of re-step) keep their pace (@fable-reviewer).
        if self.budget != u64::MAX && at.0.saturating_sub(self.base_frame().0) > ROOT_INLINE_FRAMES {
            return self.my_root_bounded(cut, source, resume);
        }
        // Every frame from the floor to the cut's is needed: to compare with the live history, and to re-step where
        // it differs. One S3 keeps neither in memory nor on disk (its time cap with no entry log, for a replica far
        // behind, or an S3 fault) means no root here will ever come: rung 2 is due (@chunks-reviewer's Medium on
        // 3d8e9442). One fault per such frame, since the driver asks again each tick. Below `kept_from` the entry log
        // on disk answers: at the return of a long absence, agreement makes the backlog final at once and its time
        // cap passes my floor (n = 2's members and a returner, both with the floor where the dark began).
        let floor = self.base_frame();
        let kept = source.kept_from();
        let checked = self.spill_checked_to.min(kept);
        let gone = (floor.0..at.0).map(Frame).find(|&f| match f {
            f if f >= kept => source.entries_at(f).is_none(),
            f if f < checked => false,
            f => source.entries_spilled(f).is_none(),
        });
        if gone.is_none() {
            self.spill_checked_to = self.spill_checked_to.max(kept.min(at));
        }
        if let Some(gone) = gone {
            if self.unkept_met != Some(gone) {
                self.faults += 1;
                self.unkept_met = Some(gone);
            }
            return Err(RootError::Damaged);
        }
        let (from, start, history) = if resume {
            let base = self.base_frame();
            // A digest only where a snapshot is held: a thinned root is never resumed from (4.1).
            let marks: BTreeSet<Frame> = (self.voted.iter())
                .filter(|&(c, root)| c.frame >= base && c.frame < at && self.held.contains_key(root))
                .map(|(c, _)| c.frame)
                .collect();
            let walk = self.walk(cut, source, &marks);
            let from = walk.difference.unwrap_or(at);
            (from, self.start_for(from, at, Some(&walk)), walk.digests.get(&at).copied())
        } else {
            let from = self.first_difference(cut, source).unwrap_or(at);
            (from, self.start_for(from, at, None), None)
        };
        // The base's certified root is always held (`release`); without it no canonical start is left (C4).
        let Some(start) = start else {
            self.faults += 1;
            return Err(RootError::Damaged);
        };
        // The live history stepped exactly the cut's entries to its frame: my root is the live one there (5.4).
        if from == at
            && let Some(root) = self.reuse_live_root(at, history)
        {
            return Ok(root);
        }
        let (root, held) = self.state_at_cut(cut, start, source)?;
        Ok(self.hold_root(at, from, history, root, held))
    }

    /// My root at a cut, re-stepped from `from`, held with its mark (`my_root`'s end, and a sliced root's).
    fn hold_root(
        &mut self,
        at: Frame,
        from: Frame,
        history: Option<Hash>,
        root: Hash,
        mut held: Held<W::Saved>,
    ) -> Hash {
        if from == at && !self.preview_at_or_below(at) {
            // The live history stepped exactly the cut's entries, through the same frame function.
            debug_assert!(self.live.get(&at).is_none_or(|&live| live == root), "the live root at {at:?} is the cut's");
            // So this is the live root there, which a re-step left to this vote (E3): kept as the live one.
            if at <= self.frame && self.ring.is_owed(at) {
                self.live.insert(at, root);
            }
        }
        held.mark = history.map(|history| Mark { lineage: self.lineage, history });
        match self.held.get_mut(&root).filter(|h| h.epoch == self.epoch) {
            // The same state, held already: a vote's re-step records what it was stepped from this time.
            Some(h) => h.mark = held.mark.or(h.mark),
            // The same root held from before my last import has the old physics world's image: this one replaces it.
            None => {
                self.held.insert(root, held);
            }
        }
        root
    }

    /// C: [`Self::my_root`] under a budget ([`RootWork`]). `Pending` while the work goes on; the same root as the
    /// unbounded path when it ends.
    fn my_root_bounded(&mut self, cut: &Cut, source: &dyn EntrySource, resume: bool) -> Result<Hash, RootError> {
        // One at a time: a final cut's displaces a vote's (and a vote's work for the cut finalize now asks, since
        // finalize re-steps from the first difference for `rebase_on_floor`); anything else waits.
        // (i) Finalize first (@fable-reviewer): while a final cut above the floor is worked on or asked (finalize
        // within two ticks), a vote that needs this path answers `Pending` and starts or carries nothing. A replica
        // this far behind gains nothing from the vote, and at two players the final cut it catches up to already holds
        // its own vote, so its root there is short [I].
        if resume && self.root_final_asked.is_some_and(|t| self.root_ticks <= t.saturating_add(2)) {
            return Err(RootError::Pending);
        }
        if !resume {
            self.root_final_asked = Some(self.root_ticks);
        }
        // Stale first (@neon-reviewer's pre-landing review, M3): a floor move, an import or a replay since the last
        // advance makes the work in progress, and a carried root, another history's. Neither is carried nor served.
        if self.root_done.is_some_and(|d| d.lineage != self.lineage || d.epoch != self.epoch) {
            self.root_done = None;
        }
        let stale = self.root_work.as_ref().and_then(|w| {
            if w.lineage != self.lineage {
                Some(RootDrop::Lineage)
            } else if w.epoch != self.epoch {
                Some(RootDrop::Epoch)
            } else if self.replay.is_some() {
                Some(RootDrop::Replay)
            } else if w.plan.is_none() && w.base != self.base_frame() {
                Some(RootDrop::BaseMoved)
            } else {
                None
            }
        });
        if let Some(why) = stale {
            self.drop_root_work(why);
        }
        // While a replay runs, it rewrites the live history a walk compares with: no work begins until it ends (the next
        // advance would drop it as stale, and the call after begin it again; @fable-reviewer's Low on bd2e3cb9b).
        if self.replay.is_some() {
            return Err(RootError::Pending);
        }
        if let Some(w) = &self.root_work
            && (w.cut.at != cut.at || (w.resume && !resume))
        {
            let displace = !resume && (!w.finalizing || w.cut.at.height < cut.at.height || w.cut.at == cut.at);
            if !displace {
                // Another cut is asked (a vote's new proposal; agreement hands only the current one): the work goes on
                // with this call's allowance rather than restarting. Once done its root is held, marked and, for a
                // vote, voted, so the newer cut's re-step resumes from it (5.3), not from the base; a finished root
                // waits in `root_done` for its own cut (@fable-reviewer's retarget, through the resume).
                self.root_any_asked = self.root_ticks;
                let mut work = self.root_work.take().expect("checked above");
                match self.root_step(&mut work, source) {
                    Err(RootError::Pending) => self.root_work = Some(work),
                    Ok(root) => {
                        self.root_stats.carried += 1;
                        // Only a vote's work is carried (a final cut's is displaced, or dropped unasked first).
                        if !work.finalizing {
                            self.voted.insert(work.cut.at, root);
                            let (lineage, epoch) = (self.lineage, self.epoch);
                            self.root_done = Some(RootDone { cut: work.cut.at, root, lineage, epoch });
                        }
                    }
                    Err(_) => self.count_root_drop(&work, RootDrop::Error),
                }
                return Err(RootError::Pending);
            }
            self.drop_root_work(RootDrop::Displaced);
        }
        self.root_any_asked = self.root_ticks;
        // A carried vote's root: for its own cut's vote only (@fable-reviewer's review 1, finding 3); a stale one went
        // above.
        if resume && let Some(done) = self.root_done.filter(|d| d.cut == cut.at) {
            self.root_done = None;
            return Ok(done.root);
        }
        let mut work = match self.root_work.take() {
            Some(w) => w,
            None => {
                let base = self.base_frame();
                let at = cut.at.frame;
                // A digest only where a snapshot is held: a thinned root is never resumed from (4.1).
                let marks: BTreeSet<Frame> = if resume {
                    (self.voted.iter())
                        .filter(|&(c, root)| c.frame >= base && c.frame < at && self.held.contains_key(root))
                        .map(|(c, _)| c.frame)
                        .collect()
                } else {
                    BTreeSet::new()
                };
                RootWork {
                    cut: cut.clone(),
                    finalizing: !resume,
                    resume,
                    lineage: self.lineage,
                    epoch: self.epoch,
                    asked: self.root_ticks,
                    base,
                    next: base,
                    hasher: Hasher::new(HISTORY),
                    marks,
                    digests: BTreeMap::new(),
                    walk_stopped: false,
                    difference: None,
                    plan: None,
                    begun_at: None,
                    scratch: None,
                }
            }
        };
        work.asked = self.root_ticks;
        let r = self.root_step(&mut work, source);
        match r {
            Err(RootError::Pending) => self.root_work = Some(work),
            // An error ends the work: counted, so no drop is silent (@fable-reviewer's review 1).
            Err(_) => self.count_root_drop(&work, RootDrop::Error),
            Ok(_) => {
                if work.finalizing {
                    self.root_final_start = work.begun_at.map(|start| (work.cut.at, start));
                }
            }
        }
        r
    }

    /// One call's part of a [`RootWork`]: its walk within the allowance, then a slice of its re-step.
    fn root_step(&mut self, work: &mut RootWork<W::Saved>, source: &dyn EntrySource) -> Result<Hash, RootError> {
        let at = work.cut.at.frame;
        if work.plan.is_none() {
            // The walk: the kept check (`my_root`'s), the first difference, and for a vote the history digests
            // (`walk`), in one pass from the base.
            let mut left = self.root_allow.max(1).saturating_mul(ROOT_WALK_PER_FRAME);
            let frame_ns = self.root_frame_ns();
            let time_ns = self.root_allow.max(1) as f64 * frame_ns;
            let walk_from = work.next;
            let kept = source.kept_from();
            let checked = self.spill_checked_to.min(kept);
            let read_t = std::time::Instant::now();
            let more = |left: u64| left > 0 || (frame_ns > 0.0 && (read_t.elapsed().as_nanos() as f64) < time_ns);
            while work.next < at && more(left) {
                let g = work.next;
                let gone = match g {
                    g if g >= kept => source.entries_at(g).is_none(),
                    g if g < checked => false,
                    g => source.entries_spilled(g).is_none(),
                };
                if gone {
                    if self.unkept_met != Some(g) {
                        self.faults += 1;
                        self.unkept_met = Some(g);
                    }
                    return Err(RootError::Damaged);
                }
                let digesting = work.resume && !work.walk_stopped;
                if digesting && work.marks.contains(&g) {
                    work.digests.insert(g, work.hasher.finish());
                }
                if digesting || work.difference.is_none() {
                    match source.entries_for_cut(&work.cut, g) {
                        // A spilled frame the log no longer has: no root here will come, rung 2 is due.
                        None if self.spill_lost(g, source) => return Err(RootError::Damaged),
                        // A frame no longer kept counts as different, and no digest passes it.
                        None => {
                            work.difference.get_or_insert(g);
                            work.walk_stopped = true;
                        }
                        Some(all) => {
                            let ids: Vec<EntryRef> = apply_order(&all, W::phase).iter().map(|e| e.id()).collect();
                            if work.difference.is_none() && self.stepped.get(&g).is_none_or(|had| *had != ids) {
                                work.difference = Some(g);
                            }
                            if digesting {
                                work.hasher.write_u64(ids.len() as u64);
                                for id in &ids {
                                    work.hasher.write_hash(&id.0);
                                }
                            }
                        }
                    }
                }
                work.next = Frame(g.0 + 1);
                left = left.saturating_sub(1);
            }
            let walked_ns = read_t.elapsed().as_nanos() as u64;
            self.root_stats.longest_walk_ns = self.root_stats.longest_walk_ns.max(walked_ns);
            // The walk is paid from the call's allowance: its time at the cost a frame, or its frames / 16.
            let paid = if frame_ns > 0.0 {
                (read_t.elapsed().as_nanos() as f64 / frame_ns).ceil() as u64
            } else {
                (work.next.0 - walk_from.0).div_ceil(ROOT_WALK_PER_FRAME)
            };
            self.root_allow = self.root_allow.saturating_sub(paid);
            if work.next < at {
                return Err(RootError::Pending);
            }
            self.spill_checked_to = self.spill_checked_to.max(kept.min(at));
            if work.resume && !work.walk_stopped {
                work.digests.insert(at, work.hasher.finish());
            }
            let from = work.difference.unwrap_or(at);
            let walk = Walk { difference: work.difference, digests: std::mem::take(&mut work.digests) };
            let start = self.start_for(from, at, work.resume.then_some(&walk));
            work.digests = walk.digests;
            // The base's certified root is always held (`release`); without it no canonical start is left (C4).
            let Some(start) = start else {
                self.faults += 1;
                return Err(RootError::Damaged);
            };
            // The live history stepped exactly the cut's entries to its frame: my root is the live one there (5.4).
            if from == at
                && let Some(root) = self.reuse_live_root(at, work.digests.get(&at).copied())
            {
                return Ok(root);
            }
            let start = match start {
                Start::Ring(f) => Start::Ring(f.min(at)),
                held => held,
            };
            work.plan = Some((start, from));
        }
        let (_, from) = work.plan.expect("planned above");
        // A slice that can't finish the work runs only with four pauses' worth of allowance (advance's run tick); one
        // that finishes it runs now. The re-step left is at least the cut's frame less the first difference's (or the
        // saved scratch's frame).
        let left = at.0.saturating_sub(work.scratch.as_ref().map_or(from.0, |st| st.frame.0));
        let threshold = self.root_pause_frames().saturating_mul(4);
        if self.root_allow == 0 || (left > self.root_allow && self.root_allow < threshold) {
            return Err(RootError::Pending);
        }
        let history = work.digests.get(&at).copied();
        match self.root_slice(work, source)? {
            Some((root, held)) => Ok(self.hold_root(at, from, history, root, held)),
            None => Err(RootError::Pending),
        }
    }

    /// C: a slice of a [`RootWork`]'s re-step, at most `root_allow` frames, which it spends, and at most
    /// [`ReplicaConfig::root_slice_wall`] of wall time: the scratch's state restored (the plan's start on the first
    /// slice), stepped, and saved again unless it reached the cut, with the live state restored on every path
    /// (`state_at_cut`'s steps). The root and its held state once at the cut.
    #[allow(clippy::type_complexity)]
    fn root_slice(
        &mut self,
        work: &mut RootWork<W::Saved>,
        source: &dyn EntrySource,
    ) -> Result<Option<(Hash, Held<W::Saved>)>, RootError> {
        let t0 = std::time::Instant::now();
        let at = work.cut.at.frame;
        let live = (self.world.save(), self.physics.save_image().map_err(|_| RootError::Damaged)?, self.frame);
        let log = self.physics.suspend_couplings();
        let (stale, vector) = (self.stale_rows, self.vector.clone());
        let tally = (self.faults, self.stopped, self.counters.fp_resets);
        self.live_faults_in_step = 0;
        let resumed = work.scratch.take();
        let paused = resumed.is_some();
        self.world.set_scratch(true);
        let begun = match resumed {
            Some(st) => {
                self.world.restore(&st.world);
                let ok = self.physics.restore_image(&st.image).is_ok();
                (self.frame, self.stale_rows, self.vector) = (st.frame, st.stale, st.vector);
                self.scratch_records = st.records;
                self.scratch_checks = st.checks;
                self.scratch_events = st.events;
                self.scratch_acts = st.acts;
                self.scratch_hits = st.hits;
                if ok {
                    Ok(())
                } else {
                    self.faults += 1;
                    Err(RootError::Damaged)
                }
            }
            None => {
                self.scratch_records.clear();
                self.scratch_checks.clear();
                self.scratch_events.clear();
                self.scratch_acts.clear();
                self.scratch_hits.clear();
                let (start, _) = work.plan.expect("planned");
                let begun = self.scratch_begin(start);
                if begun.is_ok() {
                    work.begun_at = Some(self.frame);
                }
                begun
            }
        };
        let restored = t0.elapsed();
        let t1 = std::time::Instant::now();
        let first = self.frame;
        let until = Frame(self.frame.0.saturating_add(self.root_allow).min(at.0));
        // The ceiling (@coordinator-opus): what advance left can be a catching-up budget's whole tick, and a frame can
        // cost more than its measured cost says (219 frames in 231 ms in one slice on the measured 5-minute row).
        let wall = self.config.root_slice_wall;
        let mut result = begun
            .and_then(|()| self.scratch_steps(&work.cut, until, source, wall))
            .and_then(|root| if self.frame >= at { self.scratch_finish(&work.cut, root).map(Some) } else { Ok(None) });
        let stepped = self.frame.0.saturating_sub(first.0);
        let step_time = t1.elapsed();
        let t2 = std::time::Instant::now();
        if matches!(result, Ok(None)) {
            match self.physics.save_image() {
                Ok(mut image) => {
                    image.forget_marks();
                    work.scratch = Some(ScratchState {
                        world: self.world.save(),
                        image,
                        frame: self.frame,
                        stale: self.stale_rows,
                        vector: self.vector.clone(),
                        records: std::mem::take(&mut self.scratch_records),
                        checks: std::mem::take(&mut self.scratch_checks),
                        events: std::mem::take(&mut self.scratch_events),
                        acts: std::mem::take(&mut self.scratch_acts),
                        hits: std::mem::take(&mut self.scratch_hits),
                    })
                }
                Err(_) => {
                    self.faults += 1;
                    result = Err(RootError::Damaged);
                }
            }
        }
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
        if self.physics.restore_image(&live.1).is_err() {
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
        // The pause: the restores and saves a slice pays beyond its steps; and the cost of a step.
        let sliced = paused || result.as_ref().is_ok_and(Option::is_none);
        let pause = if paused { restored } else { Duration::ZERO } + t2.elapsed();
        let ema = |old: f64, new: f64| if old == 0.0 { new } else { old + (new - old) / 8.0 };
        if sliced {
            self.root_costs.0 = ema(self.root_costs.0, pause.as_nanos() as f64);
        }
        if stepped > 0 {
            self.root_costs.1 = ema(self.root_costs.1, step_time.as_nanos() as f64 / stepped as f64);
        }
        self.root_allow = self.root_allow.saturating_sub(stepped);
        if sliced {
            let s = &mut self.root_stats;
            s.slices += 1;
            s.frames += stepped;
            s.longest_ns = s.longest_ns.max(t0.elapsed().as_nanos() as u64);
            s.longest_frames = s.longest_frames.max(stepped);
        }
        result
    }

    /// C: drop the root worked on across calls.
    fn drop_root_work(&mut self, why: RootDrop) {
        if let Some(w) = self.root_work.take() {
            self.count_root_drop(&w, why);
        }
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

    /// C: the live history changed from `c` (a roll-back to it), so what a root's work read of the live history there
    /// is stale (@fable-reviewer's review 1). A walk that passed `c` takes `c` as its first difference at most, since
    /// the live line and the cut may now differ there, and its plan is made again: the plan's start may be a ring
    /// keyframe the re-simulation rewrites above `c`. A re-step under way steps the cut's entries from a state common to
    /// both histories, so its root stands; but finalize takes its records for `rebase_on_floor` from the re-step's
    /// start, so a final cut's work whose re-step began above `c` restarts.
    fn root_work_changed_at(&mut self, c: Frame) {
        let Some(w) = self.root_work.as_mut() else {
            return;
        };
        match w.begun_at {
            Some(start) => {
                if w.finalizing && c < start {
                    self.drop_root_work(RootDrop::ChangedBelow);
                }
            }
            None => {
                if c < w.next {
                    w.difference = Some(w.difference.map_or(c, |d| d.min(c)));
                    w.plan = None;
                }
            }
        }
    }

    /// C: a dropped work counted, by reason: in its walk, or with the frames its re-step had stepped.
    fn count_root_drop(&mut self, w: &RootWork<W::Saved>, why: RootDrop) {
        let d = &mut self.root_stats.drops;
        *match why {
            RootDrop::Unasked => &mut d.unasked,
            RootDrop::Lineage => &mut d.lineage,
            RootDrop::Epoch => &mut d.epoch,
            RootDrop::Replay => &mut d.replay,
            RootDrop::Displaced => &mut d.displaced,
            RootDrop::BaseMoved => &mut d.base_moved,
            RootDrop::ChangedBelow => &mut d.changed_below,
            RootDrop::Error => &mut d.error,
        } += 1;
        self.root_stats.dropped += 1;
        match w.plan {
            None => self.root_stats.dropped_walking += 1,
            Some((_, from)) => {
                let reached = w.scratch.as_ref().map_or(from, |st| st.frame);
                self.root_stats.dropped_frames += reached.0.saturating_sub(from.0);
            }
        }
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

    /// C: a slice's pause (its restores and saves) in frames of re-step: the config's, or measured.
    fn root_pause_frames(&self) -> u64 {
        if let Some(p) = self.config.root_pause_frames {
            return p;
        }
        let (pause, frame) = (self.root_costs.0, self.root_frame_ns());
        if frame <= 0.0 { 0 } else { (pause / frame).ceil() as u64 }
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
        let mut wrote = false;
        for f in from.0..next.0 {
            let f = Frame(f);
            let Some(all) = source.entries_at(f) else { continue };
            let stepped = self.stepped.get(&f);
            for e in apply_order(all, W::phase) {
                if stepped.is_some_and(|ids| ids.contains(&e.id())) {
                    continue;
                }
                wrote |= self.world.preview_move(f, next, e).is_some();
            }
        }
        if wrote {
            self.set_from = Some(self.set_from.map_or(next, |s| s.min(next)));
            self.previewed += 1;
        }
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
        let mut wrote = false;
        for f in from.0..next.0 {
            let f = Frame(f);
            let Some(all) = source.entries_at(f) else { continue };
            let stepped = self.stepped.get(&f);
            for e in apply_order(all, W::phase) {
                if stepped.is_some_and(|ids| ids.contains(&e.id())) {
                    continue;
                }
                let Some(hand) = self.world.preview_pose(f, next, e) else { continue };
                wrote = true;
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
        if wrote {
            self.set_from = Some(self.set_from.map_or(next, |s| s.min(next)));
            self.previewed += 1;
        }
    }

    /// Whether the live history ran my own predicted code commit at or below `at` (logic.md 6.2a's option (i)), from
    /// [`WorldModel::predicted_from`]: a re-step never does, so no live root or keyframe from there on is a cut's (C4).
    fn preview_at_or_below(&self, at: Frame) -> bool {
        self.not_canonical_from().is_some_and(|p| p <= at)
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
    fn start_for(&self, from: Frame, at: Frame, walk: Option<&Walk>) -> Option<Start> {
        let resume = |from: Frame| Some(walk.map_or(Start::Ring(from), |w| self.resume_from(from, at, w)));
        let Some(p) = self.not_canonical_from().filter(|&p| p <= at) else { return resume(from) };
        let base = self.base_frame();
        if base < p {
            return resume(from.min(Frame(p.0 - 1)));
        }
        let above = walk.and_then(|w| self.resume_above(base, at, w));
        above.or_else(|| self.base_root().filter(|r| self.held_here(r).is_some()).map(Start::Held))
    }

    /// My root at [`Self::base_frame`]: my last import's when it is newer than the floor, else the floor's.
    fn base_root(&self) -> Option<Hash> {
        let floor = self.floor.as_ref().map(|f| (f.cut.at.frame, f.root));
        match (self.imported, floor) {
            (Some((cut, root)), Some((f, _))) if cut.frame > f => Some(root),
            (Some((_, root)), None) => Some(root),
            (_, floor) => floor.map(|(_, root)| root),
        }
    }

    /// My root at a cut whose entries the live history stepped exactly, to the cut's frame `at` (5.4): the root the
    /// live step took there, with no restore, re-step or hash. Its snapshot is the one already held for that root, or
    /// the keyframe the live history took at `at` right after that take_root, kept with the transfer the take_root
    /// serialized. `None`, for the caller to re-step, with `reuse_live` off, under my prediction at or below `at`,
    /// where the live history took no root at `at`, or where neither snapshot source is there (past [`LIVE_KEPT`]).
    fn reuse_live_root(&mut self, at: Frame, history: Option<Hash>) -> Option<Hash> {
        if !self.config.reuse_live || self.preview_at_or_below(at) {
            return None;
        }
        let root = *self.live.get(&at)?;
        let mark = history.map(|history| Mark { lineage: self.lineage, history });
        match self.held.get_mut(&root).filter(|h| h.epoch == self.epoch) {
            // A vote's records what it was stepped from this time, as a re-step's does.
            Some(h) => h.mark = mark.or(h.mark),
            None => {
                let t = self.live_transfers.get(&at).filter(|t| t.root == root)?;
                let key = t.key.as_ref()?;
                let held = Held {
                    frame: at,
                    world: key.world.clone(),
                    vector: key.vector.clone(),
                    image: key.image.clone(),
                    transfer: t.transfer.clone(),
                    global: t.global,
                    epoch: self.epoch,
                    mark,
                };
                self.held.insert(root, held);
            }
        }
        self.scratch.reused += 1;
        Some(root)
    }

    /// My root at the cut and its snapshot, from `start` (the newest keyframe at or before a frame, or a held root),
    /// stepping exactly the cut's entries to its frame. The live state is put back.
    fn state_at_cut(
        &mut self,
        cut: &Cut,
        start: Start,
        source: &dyn EntrySource,
    ) -> Result<(Hash, Held<W::Saved>), RootError> {
        let live = (self.world.save(), self.physics.save_image().map_err(|_| RootError::Damaged)?, self.frame);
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
        if self.physics.restore_image(&live.1).is_err() {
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
        let ReplicaImpl { ring, held, world, physics, faults, .. } = self;
        let (k, saved, image, stale, vector) = match start {
            Start::Ring(from) => {
                ring.at_or_before(from).map(|(k, key)| (k, &key.world, &key.image, key.stale, &key.vector))
            }
            Start::Held(root) => held.get(&root).map(|h| (h.frame, &h.world, &h.image, None, &h.vector)),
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
        debug_assert!(
            self.horizon.is_none()
                || matches!(start, Start::Held(_))
                || k >= self.base_frame()
                || self.replay.is_some(),
            "a vote's re-step starts at {k:?}, below the base {:?}: the tail is for re-runs only",
            self.base_frame()
        );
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
            let Some(entries) = source.entries_for_cut(cut, self.frame) else {
                // A spilled frame the log no longer has: no root here will come, rung 2 is due.
                return Err(if self.spill_lost(self.frame, source) { RootError::Damaged } else { RootError::NotKept });
            };
            let before = self.frame;
            root = self.step(&entries.iter().collect::<Vec<_>>(), false);
            // Refused: a world with scripts and no runner (crate::logic), so this replica cannot compute the root.
            if self.frame == before {
                return Err(RootError::NotYetSimulated);
            }
            self.scratch.frames += 1;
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
                root
            }
        };
        // The transfer that take_root serialized for the check hash (5.4); serialized again with `reuse_live` off.
        let taken = self.taken.take().filter(|t| self.config.reuse_live && t.frame == at && t.root == root);
        let transfer = match taken {
            Some(t) => Ok((t.transfer, t.global)),
            None => self
                .physics
                .save_transfer()
                .and_then(|t| Ok((Bytes::from(t.to_bytes()), Hash(self.physics.physics_hash()?)))),
        };
        if transfer.is_ok() {
            self.shadow_note(at);
        }
        let (Ok((transfer, global)), Ok(image)) = (transfer, self.physics.save_image()) else {
            self.faults += 1;
            return Err(RootError::Damaged);
        };
        let image = whole_key(image, &self.physics);
        let held = Held {
            frame: at,
            world: self.world.save(),
            vector: self.vector.clone(),
            image,
            transfer,
            global,
            epoch: self.epoch,
            mark: None,
        };
        Ok((root, held))
    }

    /// Release held roots nobody needs: kept are the floor's, `Cv`'s, the finals within `T_keep` (at least two), the
    /// diverged root, my last import's, the roots being served (S2 v1.9), and, of my roots at cuts not final yet,
    /// those something may read (4.1).
    fn release(&mut self) {
        // (ii): a gap the floor has reached is final through its base: its held state and cursor go, whichever path
        // moved the floor (`finalize_rerun`, or the ordinary one above a floor T_i's state was put at; @neon-reviewer).
        let floor = self.floor_frame();
        self.rerun_bases.retain(|_, (_, until)| *until > floor);
        let bases = &self.rerun_bases;
        self.gap_cursor.retain(|t, _| bases.contains_key(t));
        let keep_frames = self.rate.frames(self.config.keep_finals);
        while self.finals.len() > 2 {
            let (newest, oldest) = (self.finals[self.finals.len() - 1].0.frame, self.finals[0].0.frame);
            if newest.0.saturating_sub(oldest.0) <= keep_frames {
                break;
            }
            self.finals.pop_front();
        }
        let mut keep: Vec<Hash> = self.finals.iter().map(|f| f.1).collect();
        keep.extend(self.floor.as_ref().map(|f| f.root));
        keep.extend(self.cv.as_ref().map(|c| c.1));
        keep.extend(self.diverged.map(|d| d.1));
        keep.extend(self.imported.map(|i| i.1));
        // The swap's state at T, the base of the votes at or above it until the floor reaches it (P4).
        keep.extend(self.rerun_floor.map(|(_, root)| root));
        // (ii): the gaps' bases and their cursors, while their gaps can still go final.
        keep.extend(self.rerun_bases.values().map(|(root, _)| *root));
        keep.extend(self.gap_cursor.values().map(|(_, root)| *root));
        // A served root stays for as long as a fetch may read it, which can be longer than `T_keep` (F3, design v2 S4).
        keep.extend(self.served.iter().copied());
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

    /// Debug: the live keyframe kept at a final cut's frame `at` is the held root's state there: a world built from it
    /// has the held root's id-free physics hash (equal only up to slots, so never compared by content). It builds a
    /// whole world at every final cut whose live keyframe stays, which a large debug scene pays for at every floor
    /// move. A world the registry refuses (a key older than a registry compaction, as the re-run seed treats it) is
    /// not checked.
    fn check_kept_key(&self, at: Frame, image: &Keyframe, global: Hash) {
        let snapshot = self.physics.registry_snapshot();
        let Ok(world) = PhysicsWorld::from_keyframe_with(*self.physics.config(), image, &snapshot) else { return };
        assert_eq!(
            world.physics_hash().ok().map(Hash),
            Some(global),
            "the live keyframe kept at the final cut at {at:?} isn't the held root's state"
        );
    }

    /// The floor moves to the cut: its snapshot becomes the pinned keyframe there, and the history below it goes. A
    /// snapshot held from before my last import never enters the ring: its image is the old physics world's.
    ///
    /// Under my own predicted code commit at or below the cut's frame, when the live history stepped exactly the
    /// cut's entries (`live_exact`), the ring keeps the live history's keyframe there instead: the preview's, so an
    /// ordinary rollback onto the floor keeps the preview exact (C4's (c), @coordinator-opus). A root's
    /// re-step then starts from the floor's held, certified root ([`Self::start_for`]), and the prediction's end puts
    /// that snapshot back as the keyframe (`advance`). Otherwise, as for a rebase onto the floor, the keyframe is the
    /// floor's snapshot, and a live re-step from it runs no preview until the world model activates it again.
    ///
    /// Outside a preview, in a world without scripts, the live history's keyframe at the cut's frame stays too when it
    /// is unflagged and has the held state's vector (the base rule's identity, so it is the same state): a grouped one
    /// then stays grouped, where the held snapshot is always whole, so a kept cut can seed L4's masked job
    /// (@engine-architect's ruling (A) on the kept-cut trace). In debug its physics is checked against the held root's.
    fn move_floor(&mut self, cut: &Cut, root: Hash, live_exact: bool) {
        let at = cut.at.frame;
        // (M2 F1, M2) A signature frame recorded without a root (its live step's root owed under E3) takes it now,
        // from the live root or the owed keyframe, before the trim below drops both: below the floor no other way is
        // left. Not where a preview reaches: `sig_points` refuses that one.
        let rootless: Vec<Frame> = (self.sig_heads.range(..at))
            .filter(|(f, s)| s.root.is_none() && !self.preview_at_or_below(**f))
            .map(|(f, _)| *f)
            .collect();
        for f in rootless {
            if let Some(r) = self.grid_root(f)
                && let Some(state) = self.sig_heads.get_mut(&f)
            {
                state.root = Some(r);
            }
        }
        self.lineage += 1;
        // A re-base's lapsed excuses expire here: a report in an old span is a real late entry, not a lapsed excuse.
        self.excused_lapsed.clear();
        // Under my own code's preview the live key stays, flagged if a late pose's preview wrote it too: the mark then
        // lasts until the prediction ends, which is safe, as roots start from the held root (@fable-reviewer's Low 3).
        let preview = live_exact && self.world.predicted_from().is_some_and(|p| p <= at);
        let live = || self.ring.get(at).cloned().or_else(|| self.live_transfers.get(&at).and_then(|t| t.key.clone()));
        let (key, unheld) = if preview {
            (live(), false)
        } else {
            let held = self.held_here(&root).map(|h| (&h.vector, h.global));
            let l = live();
            // A cut keep_final keeps whose live keyframe is gone: the hold was refused ([`Self::kept_key_unheld`]).
            // Not where (ii) dropped the live keys below T: there none is kept by design.
            let dropped = self.kept_line.is_some_and(|(from, t)| (from..t).contains(&at));
            let unheld = l.is_none() && held.is_some() && at >= self.kept_due() && !dropped;
            // Only where no preview reaches the cut (the base rule's C4 guard, `valid_base`): my own code commit's
            // prediction runs on the live line (logic.md 6.2a) and marks no key, so under it the same vector needn't be
            // the same state. And only in a world without scripts, whose masked jobs run whole anyway: a scripted world
            // keeps the held snapshot, whole.
            let canonical = !self.world.scripted() && !self.preview_at_or_below(at);
            let same = l.filter(|k| canonical && !k.set && held.is_some_and(|(v, _)| *v == k.vector));
            if cfg!(debug_assertions)
                && let (Some(k), Some((_, global))) = (&same, held)
            {
                self.check_kept_key(at, &k.image, global);
            }
            // The live key's physics (grouped where it was) with the held state's world, which a root wrote: the live
            // key's world may lack its rows (a re-step left the cut's root to the vote, E3), and the floor's keyframe
            // must not (@neon-reviewer's finding on the L4 landing).
            let same = same.and_then(|k| {
                self.held_here(&root).map(|h| Key {
                    world: h.world.clone(),
                    vector: h.vector.clone(),
                    image: k.image,
                    stale: None,
                    set: false,
                })
            });
            (same, unheld)
        };
        self.kept_key_unheld += u64::from(unheld);
        let key = key.or_else(|| {
            self.held_here(&root).map(|h| Key {
                world: h.world.clone(),
                vector: h.vector.clone(),
                image: h.image.clone(),
                stale: None,
                set: false,
            })
        });
        if let Some(key) = key {
            self.ring.insert(at, key);
        }
        self.floor = Some(Floor { cut: cut.clone(), root });
        // A kept final cut is born valid only if it holds every entry held here below its frame: the live line
        // stepped exactly the cut's entries from the old floor (`live_exact`), and the cut leaves out no held-over
        // entry of mine below it (the live line stepped those, but a frame below the old floor isn't compared).
        // Entries a change brought in below the old floor are the fold's to judge: while a re-run of late entries is
        // under way (`rerun_late`), a kept cut is born not valid, and the fold's mark at its frame makes it valid where
        // the held set's vector there is its own (@fable-reviewer's gap, @engine-architect). `rerun_late` holds from
        // the report of a change below the base or the swap's T (`rerun_change`, a follow-up's start) through the
        // pending start, the job's feed and the copy's catch-up, and past the swap until a cut at or above T goes final
        // with nothing left to run, when `finalize_rerun` clears it; so it is that cut's value here. Before this the
        // job's feed, which rises past the floor before the copy catches up, left a cut that lacked the late entries
        // and went final then born valid, and the tail could rise onto it until the fold's next tick. After the clear
        // the live line steps every entry held here, and `live_exact` decides. A quiet session pays nothing: with no
        // late entry the flag is false. The keyframes this floor's trim lets go derive no state above the late entry
        // in that window either ([`Self::derive`]).
        let left_out = (self.held_over.values()).any(|(f, seen, _)| *f < at && !cut.includes(&seen.chain, seen.seq));
        let clears =
            self.rerun_floor.is_some_and(|(t, _)| at >= t) && self.rerun.is_none() && self.rerun_pending.is_none();
        let late = self.rerun_late && !clears;
        self.keep_final(at, root, live_exact && !left_out && !late);
        // The floor passed the keyframes held for a kept cut: kept or not, they go back to the policy.
        self.ring.settle_through(at);
        self.pin_floor(at);
        let tail = self.tail();
        let dropped = self.ring.trim(self.config.policy, self.frame, at, tail);
        self.derive(dropped);
        self.live.retain(|f, _| *f >= at);
        self.live_transfers.retain(|f, _| *f >= at);
        self.stepped.retain(|f, _| *f >= at);
        let oldest = self.finals.front().map_or(at, |f| f.0.frame);
        self.outcomes.retain(|_, (f, _)| *f >= oldest);
    }

    /// A prediction whose preview ran from `p` ended, and the floor or my last import is at or past `p`: its keyframe
    /// is the live preview's (C4's (c), [`Self::move_floor`]). It becomes the base's held, certified root again, and
    /// the live root and kept transfer there are the base's, so the replay that follows starts from the old code's
    /// state the cuts selected. Whether it changed anything (the replay must then roll back even to the base itself).
    fn unpreview_base(&mut self, p: Frame) -> bool {
        let base = self.base_frame();
        if base < p {
            return false;
        }
        let Some(root) = self.base_root() else { return false };
        let Some(key) = self.held_here(&root).map(|h| Key {
            world: h.world.clone(),
            vector: h.vector.clone(),
            image: h.image.clone(),
            stale: None,
            set: false,
        }) else {
            return false;
        };
        self.ring.insert(base, key);
        self.live.insert(base, root);
        self.live_transfers.remove(&base);
        true
    }

    /// Under my own predicted code commit, the cut at `at` went final with the live history matching its entries, but
    /// the live records of `[g, at)` are the preview's. `finalize`'s re-step just stepped those frames from a state
    /// that never ran it, with exactly the cut's entries, so its records replace them, and the next view carries them
    /// as a replay's: the outcomes, the events and the activation records, the preview's activation at `c` retracted,
    /// and the digests my interaction checks are judged by (3.4). pe-api tells an entry's outcome and an activation
    /// once the final frame passes it (api.md 7), so it tells the old code's, never the preview's (C4). The live state
    /// is unchanged, and keeps the preview above `at`. Under a late pose's preview alone (`with_acts` false) there are
    /// no activation records of the preview's own: the live ones stay.
    fn canonical_records(&mut self, g: Frame, at: Frame, with_acts: bool) {
        self.outcomes.retain(|_, (f, _)| *f < g || *f >= at);
        let scratch = std::mem::take(&mut self.scratch_records);
        for (id, (r, seen)) in scratch.into_iter().filter(|(_, (r, _))| (g..at).contains(&r.frame)) {
            self.outcomes.insert(id, (r.frame, r.outcome.clone()));
            self.note(r, seen);
        }
        // The checks of my own interactions there are judged against the old code's history too (3.4, G2).
        self.checks_from_scratch(g, at);
        let mut events = std::mem::take(&mut self.scratch_events);
        let mut acts = std::mem::take(&mut self.scratch_acts);
        let mut hits = std::mem::take(&mut self.scratch_hits);
        for f in (g.0..at.0).map(Frame) {
            self.note_events(f, events.remove(&f).unwrap_or_default(), true);
            if with_acts {
                self.note_acts(f, acts.remove(&f).unwrap_or_default());
            }
            self.note_hits(f, as_resimulated(hits.remove(&f).unwrap_or_default()));
        }
    }

    /// The checked bodies' digests that a re-step off the live history took in `[g, at)` become their checks' latest
    /// (3.4): that re-step stepped exactly the final cut's entries there, so its digests are the final history's.
    fn checks_from_scratch(&mut self, g: Frame, at: Frame) {
        let digests = std::mem::take(&mut self.scratch_checks);
        for (f, bodies) in digests.range(g..at) {
            for (o, d) in bodies {
                if let Some(c) = self.checks.get_mut(f).and_then(|c| c.get_mut(o)) {
                    c.latest = *d;
                }
            }
        }
    }

    /// Pin the floor at `floor`, `Cv`, and a standing swap's T above the floor ((ii)): the trim never drops T's key, and
    /// a debug build trips on a roll-back below it (`Ring::truncate_after`); every caller clamps at T itself.
    fn pin_floor(&mut self, floor: Frame) {
        let cv = self.cv.as_ref().map(|c| c.0.at.frame);
        // Not under the hook that restores the old re-base, which rolls the live line back below T.
        let t = self.rerun_floor.map(|(t, _)| t).filter(|t| *t > floor && !self.rebase_below_t);
        self.ring.pin([Some(floor), cv, t].into_iter().flatten());
    }

    /// The floor just moved over live frames that stepped other entries than the cut's, from `g` on: a late entry the
    /// cut did not cover, voided as the cut went final, often by my own vote inside `drive`. The live state goes back
    /// to the floor's cut-exact snapshot at once, with the cut-exact root and outcomes below the floor, and the next
    /// call re-simulates to `reached`. S3's change report inside `[g, floor)` is then expected, and excused once
    /// (@chunks-reviewer's M1 on 40f9cca4, option (a) by @coordinator-opus).
    ///
    /// While a swap stands above the floor ((ii)) the live line isn't rolled back: see the kept branch below. The
    /// records in `[g, floor)` then describe the cut's history while the live state follows the swap's line, which
    /// holds the left-out entry: the held-over rule's normal state, which the next cut that includes the entry
    /// corrects. The re-base's own change report on the next advance still rolls the live line back to T and re-steps
    /// it to the present (the same state): a report names only its lowest frame, so it can't tell a real change at or
    /// above T, arriving in the same report, from the re-base's.
    ///
    /// `excuse`: where S3's change report is expected from, or `None` when only the kept line's span differed and no
    /// report is coming (@fable-reviewer's Low on (ii): an armed excuse would take a real late entry there for this
    /// one).
    fn rebase_on_floor(&mut self, g: Frame, root: Hash, excuse: Option<Frame>) {
        let at = self.floor_frame();
        // (ii): while a swap stands above the floor, the live line at and above T is the swap's, which stepped what the
        // source holds: a difference below the floor changes nothing there, so it isn't rolled back (before, the line
        // from the floor up lost the late entries until the floor reached T, and the roll-back's report started a
        // second job). The old line's keys and live roots in (floor, T) go: they were stepped from a history holding an
        // entry the floor's cut leaves out, and a later cut there re-steps from the floor's cut-exact key instead.
        let keep = self.rerun_floor.map(|(t, _)| t).filter(|t| at < *t && !self.rebase_below_t);
        if let Some(t) = keep {
            self.ring.drop_range(Frame(at.0 + 1), t);
            self.kept_line = Some((at, t));
            self.reruns.kept_rebases += 1;
            // (A): the span whose records this re-base replaces below, and the floor's signature record that
            // `record_floor_sig` takes out: a later cut on the swap's line holding what this one left out gives the
            // swap's back.
            self.swap_kept.span = Some(self.swap_kept.span.map_or((g, at), |(g0, _)| (g0.min(g), at)));
            if let Some(sig) = self.sig_heads.get(&at) {
                self.swap_kept.sigs.insert(at, sig.clone());
            }
            self.live.retain(|f, _| *f <= at || *f >= t);
            self.live_transfers.retain(|f, _| *f <= at || *f >= t);
            // And [floor, T) counts as a difference from here on (`kept_line`): its ids match a lacking cut's there
            // while the state doesn't, so a second lacking cut below T would otherwise find none and keep the swap
            // line's outcomes, records and signature heads in [floor, its frame) (@neon-reviewer's 2 on (ii)).
            self.root_work_changed_at(at);
        } else {
            // (A): this re-base gives `[g, at)` the cut's history, which no restore takes back, so no install before it
            // noted the swap's records there.
            self.swap_kept.noted_from = None;
            let (restore, target) = (std::time::Instant::now(), self.reached);
            if let Some(k) = self.roll_back(at) {
                self.note_rollback_depth(k);
                let awake = self.awake_count();
                self.resims.rolled_back(k, target, restore.elapsed(), awake);
            }
        }
        self.live.insert(at, root);
        self.record_floor_sig(at, root);
        // finalize's my_root just re-stepped `[k, at)` with exactly the cut's entries, k at or before g. With the line
        // kept, the live outcomes at and above the floor stand.
        self.outcomes.retain(|_, (f, _)| *f < g || (keep.is_some() && *f >= at));
        let scratch = std::mem::take(&mut self.scratch_records);
        for (id, (r, seen)) in scratch.into_iter().filter(|(_, (r, _))| (g..at).contains(&r.frame)) {
            self.outcomes.insert(id, (r.frame, r.outcome.clone()));
            self.note(r, seen);
        }
        // And the checked bodies' digests there (3.4): the re-step's are the cut-exact history's.
        self.checks_from_scratch(g, at);
        // Their effects too: the next view compares them with what it carried there, as a replay's (Low 3).
        let mut events = std::mem::take(&mut self.scratch_events);
        let mut acts = std::mem::take(&mut self.scratch_acts);
        let mut hits = std::mem::take(&mut self.scratch_hits);
        for f in (g.0..at.0).map(Frame) {
            self.note_events(f, events.remove(&f).unwrap_or_default(), true);
            self.note_acts(f, acts.remove(&f).unwrap_or_default());
            self.note_hits(f, as_resimulated(hits.remove(&f).unwrap_or_default()));
        }
        if let Some(e) = excuse {
            self.excused.push((e, at));
        }
    }

    /// A change record for the next view, and its entry remembered until `final_frame` passes its frame (S5).
    fn note(&mut self, r: StepRecord, seen: Seen) {
        if self.cv.as_ref().is_none_or(|c| r.frame >= c.0.at.frame) {
            self.recorded.entry(r.frame).or_default().insert(r.entry, seen);
        }
        self.pending.push(r);
    }

    /// `final_frame` is about to pass every frame below `to` (S5 v1.5).
    ///
    /// - **Dropped.** Each entry I recorded there that `cut`'s order leaves out gets a `Dropped` record, with S3's
    ///   reason ([`EntrySource::void_reason`]), or `Late` for one no cut has voided yet, as S3 will void it.
    /// - **Unknown,** after a rung-2 import (`unknown_from`): each entry of the cut's order from that frame up gets an
    ///   `Unknown` record, since I stepped it on the wrong state, or not at all.
    ///
    /// Where S3 no longer keeps a frame, the cut's heads still say whether it includes an entry I recorded: included
    /// is `Unknown` after an import (applied or void, I can't tell), and not included is `Dropped`.
    ///
    /// **With swaps on** (P4) a left-out entry nothing voided yet is held over, not `Dropped`: a later cut may include
    /// it, and the swap records it applied. A held-over entry is `Dropped` once S3 voids it, forgotten once a final cut
    /// includes it, and `Unknown` once S3 keeps its frame no more, or past [`HELD_OVER_MAX`] (the oldest first; L1).
    /// These are first verdicts, not corrections.
    fn settle(&mut self, cut: &Cut, to: Frame, source: &dyn EntrySource, unknown_from: Option<Frame>) {
        let rest = self.recorded.split_off(&to);
        let mine = std::mem::replace(&mut self.recorded, rest);
        let mut records = Vec::new();
        let swaps = self.rerun_install.is_some();
        let kept = source.kept_from();
        let mut unknown_n = 0;
        self.held_over.retain(|&entry, (f, seen, _)| {
            let outcome = if let Some(reason) = source.void_reason(&entry) {
                Outcome::Dropped { reason }
            } else if cut.includes(&seen.chain, seen.seq) {
                return false;
            } else if *f < kept {
                // S3 keeps its frame no more (L1): no cut includes it now, and no void of it will be told.
                unknown_n += 1;
                Outcome::Unknown { repaired_at: cut.at }
            } else {
                return true;
            };
            let (author, class, frame) = (seen.author, seen.class, *f);
            records.push(StepRecord { entry, author, class, frame, outcome, corrected: false });
            false
        });
        let mut held = Vec::new();
        let frames: BTreeSet<Frame> = (mine.keys().copied())
            .chain(unknown_from.into_iter().flat_map(|u| (u.max(kept).0..to.0).map(Frame)))
            .collect();
        let unknown = |entry: EntryRef, author: MemberKey, class: Class, frame: Frame| StepRecord {
            entry,
            author,
            class,
            frame,
            outcome: Outcome::Unknown { repaired_at: cut.at },
            corrected: false,
        };
        for f in frames {
            let here = mine.get(&f).into_iter().flatten();
            let repaired = unknown_from.is_some_and(|u| f >= u);
            let mut dropped = |entry: EntryRef, seen: &Seen| {
                let reason = match source.void_reason(&entry) {
                    Some(r) => r,
                    None if swaps => {
                        held.push((entry, (f, *seen, false)));
                        return None;
                    }
                    None => VoidReason::Late,
                };
                let (author, class) = (seen.author, seen.class);
                Some(StepRecord {
                    entry,
                    author,
                    class,
                    frame: f,
                    outcome: Outcome::Dropped { reason },
                    corrected: false,
                })
            };
            match source.entries_for_cut(cut, f) {
                Some(order) => {
                    if repaired {
                        records.extend(order.iter().map(|e| unknown(e.id(), e.entry.author, e.entry.class, f)));
                    }
                    for (&entry, seen) in here {
                        if !order.iter().any(|e| e.id() == entry) {
                            records.extend(dropped(entry, seen));
                        }
                    }
                }
                None => {
                    for (&entry, seen) in here {
                        if !cut.includes(&seen.chain, seen.seq) {
                            records.extend(dropped(entry, seen));
                        } else if repaired {
                            records.push(unknown(entry, seen.author, seen.class, f));
                        }
                    }
                }
            }
        }
        self.held_over.extend(held);
        // L1: past the cap the oldest go as `Unknown`, counted.
        let cap = self.held_over_max;
        if self.held_over.len() > cap {
            let mut by_frame: Vec<(Frame, EntryRef)> = self.held_over.iter().map(|(e, (f, ..))| (*f, *e)).collect();
            by_frame.sort_unstable();
            for (frame, entry) in by_frame.into_iter().take(self.held_over.len() - cap) {
                let (_, seen, _) = self.held_over.remove(&entry).expect("listed");
                let (author, class) = (seen.author, seen.class);
                let outcome = Outcome::Unknown { repaired_at: cut.at };
                records.push(StepRecord { entry, author, class, frame, outcome, corrected: false });
                unknown_n += 1;
            }
        }
        self.reruns.held_over_unknown += unknown_n;
        self.pending.extend(records);
    }

    fn publish(&mut self) {
        // What the model draws, with what only the replica knows: the velocities and the local member's hands.
        let mut objects = self.world.view_objects();
        let rows = self.world.players();
        let mut away = BTreeSet::new();
        let mut blocked = BTreeMap::new();
        // Each member's hands, for a hold's contacts: neither of the holder's own hands blocks (both run the same lead).
        let hands: Vec<(MemberKey, ObjectId)> =
            objects.iter().filter_map(|o| o.hand_of.map(|(m, _)| (m, o.id))).collect();
        for o in &mut objects {
            // A body's parts move with its player (S5 v1.12): the body's velocities, so they extrapolate with it.
            let moves_as = o.body_of.and_then(|m| rows.iter().find(|r| r.owner == m)).map_or(o.id, |r| r.body);
            if let Ok((linear, angular)) = self.physics.velocity(moves_as) {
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
        self.corrected.clear();
        self.away = away;
        self.blocked = blocked;
        let sim_time = self.config.clock.host_time_of(self.frame);
        let mut view = empty_view(self.domain);
        view.frame = self.frame;
        view.sim_time = sim_time;
        view.final_frame = self.cv.as_ref().map(|c| c.0.at.frame);
        view.health = self.repairing_since.map_or(Health::Agreed, |since| Health::Repairing { since });
        view.changes = std::mem::take(&mut self.pending);
        view.objects = objects;
        // The player bodies' rig and heads (S5 v1.12): the local rig follows the local member's body.
        if let Some(rig) = rows.iter().find(|r| Some(r.owner) == self.config.local).and_then(players::rig) {
            view.local_rig = rig;
        }
        view.heads = players::heads(&rows, self.config.local);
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
    }
}

/// `hits` as a re-simulation gave them: a history off the live steps that became the live one re-stepped its frames.
fn as_resimulated(mut hits: Vec<Hit>) -> Vec<Hit> {
    for h in &mut hits {
        h.resimulated = true;
    }
    hits
}

fn empty_view(domain: DomainId) -> FrameView {
    FrameView {
        frame: Frame(0),
        domain,
        sim_time: HostTime::default(),
        final_frame: None,
        health: Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: Vec::new(),
        effects: Vec::new(),
        retracted: Vec::new(),
        counters: ViewCounters::default(),
        changes: Vec::new(),
        activations: Vec::new(),
        activations_retracted: Vec::new(),
        hits: Vec::new(),
        hits_from: None,
        heads: Vec::new(),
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

/// A new physics world from a canonical transfer whose check hash is `global`; `None` if it is not one.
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
        let Ok(all) = self.physics.body_digests() else {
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
    /// final cut below the present, so this is rare (@vdw-physics's note).
    fn note_corrections(&mut self) {
        let published: BTreeMap<ObjectId, (Pos, [f32; 4])> =
            self.view.objects.iter().map(|o| (o.id, (o.pos, o.rotation))).collect();
        for o in self.world.view_objects() {
            if published.get(&o.id).is_some_and(|&shown| shown != (o.pos, o.rotation)) {
                self.corrected.insert(o.id);
            }
        }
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
        };
        report
    }

    fn advance(&mut self, present: Frame, source: &mut dyn EntrySource) -> Advance {
        let mut out = Advance::default();
        let mut budget = self.budget;
        // C, the shared budget (@fable-reviewer): while a root is worked on across calls, it has a reserve R of each
        // tick. On a tick its slice runs, advance keeps the budget less what the slice may spend; on a tick it sits
        // out (its credit below four pauses' worth), advance keeps the whole budget and R is banked. The credit is
        // capped at the larger of 2R and the threshold, so a slice always comes. A root not yet re-stepping (its walk)
        // takes R. With no root worked on, advance has the whole budget.
        self.root_ticks += 1;
        let stale = self.root_work.as_ref().and_then(|w| {
            if w.lineage != self.lineage {
                Some(RootDrop::Lineage)
            } else if w.epoch != self.epoch {
                Some(RootDrop::Epoch)
            } else if self.replay.is_some() {
                Some(RootDrop::Replay)
            } else if self.root_ticks > self.root_any_asked + 2 {
                Some(RootDrop::Unasked)
            } else {
                None
            }
        });
        if let Some(why) = stale {
            self.drop_root_work(why);
        }
        let reserve = self.root_reserve();
        let threshold = self.root_pause_frames().saturating_mul(4);
        let credit_cap = reserve.saturating_mul(2).max(threshold);
        let (working, slicing) = match &self.root_work {
            Some(w) => (true, w.plan.is_some()),
            None => (false, false),
        };
        let spend = match (working, slicing) {
            (true, true) if self.root_credit.saturating_add(reserve) >= threshold => {
                self.root_credit.saturating_add(reserve).min(credit_cap)
            }
            (true, true) => 0,
            (true, false) => reserve,
            (false, _) => 0,
        };
        // The live line's part of a tick the root runs in: its budget less a quarter (the reserve's time), scaled by
        // what the slice may spend against the reserve (a slice of banked credit takes more of that tick).
        if budget != u64::MAX && spend > 0 {
            let quarter = u128::from((budget / 4).max(2));
            let give = (quarter * u128::from(spend) / u128::from(reserve.max(1))).min(u128::from(budget));
            budget = budget.saturating_sub(u64::try_from(give).unwrap_or(u64::MAX)).max(2);
        }
        // A span a finalize re-based excuses one report, the first after it; unused, it lapses here.
        let excused = std::mem::take(&mut self.excused);
        // The change this advance reports, taken before the horizon moves: a late change and the horizon that its own
        // arrival raised can come in one call, and the tail must not pass the change before its re-run finds a base
        // (P2-1's red in pe-app, 2026-12-01: a member back from 8 s dark sent its entries from frame 179 as the horizon
        // jumped from 178 to 663, so the tail went to 606 and the change counted as below it, never re-run).
        let changed = source.take_changed_from();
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
        if let Some(f) = changed {
            // Only a change below the live frame rolls back: one at or past it is stepped anyway, and isn't late
            // (@neon-reviewer).
            if f < self.frame {
                self.resims.late(f, present);
            }
            // Every state kept above `f` now lacks an entry held below its frame: no base for the present set.
            for (_, k) in self.kept.range_mut(Frame(f.0 + 1)..) {
                k.valid = false;
            }
            self.drop_history_above(f, true);
            let expected = excused.iter().any(|&(g, floor)| (g..floor).contains(&f));
            if !expected && self.excused_lapsed.iter().any(|&(g, floor)| (g..floor).contains(&f)) {
                self.reruns.excuse_lapsed += 1;
            }
            let rerun = self.rerun_start.is_some() && self.horizon.is_some() && f >= self.tail();
            let below = f < self.base_frame() || self.rerun_floor.is_some_and(|(t, _)| f < t);
            // Below my last import no history of mine is left to re-run from: row B's refresh instead.
            let below_import = self.import_at.is_some_and(|j| f < j);
            // R2 (the re-sim frame budget, replica.md 4.4): a change at or above the floor whose re-simulation is predicted
            // over the inline budget goes to a job's copy, as one below the floor does, with swaps on: the live line
            // doesn't roll back, and lacks it until the swap. Not under a preview (a late pose's or my own code's),
            // whose state only a roll-back takes off the live line, nor in a replay.
            let deep = self.reached.0.saturating_sub(f.0);
            let routable = !below
                && !expected
                && rerun
                && !below_import
                && self.rerun_install.is_some()
                && self.resims.budget().is_some()
                && self.replay.is_none()
                && self.world.predicted_from().is_none()
                && f < self.frame;
            let over = !self.resims.fits_inline(deep);
            let defer = routable && self.set_from.is_none() && over;
            if routable && self.set_from.is_some() {
                self.count_kept_under_preview(f, over, &*source);
            }
            if defer {
                let floor = self.rollback_floor();
                self.deferred = Some(self.deferred.filter(|d| *d >= floor).map_or(f, |d| d.min(f)));
                self.rerun_late = true;
                self.reruns.deferred += 1;
                self.rerun_change(f, &*source);
            } else if below && !expected && rerun && !below_import {
                // P3: a late entry below the floor, within the kept history: re-run in the background.
                self.rerun_change(f, &*source);
            } else if f < self.base_frame() && !expected && !self.note_lacked(f, &*source) {
                // A protocol fault (4.2): reported, and not acted on below the floor, or below my last import, whose
                // history the replica no longer has.
                self.faults += 1;
            } else if self.rerun.is_some() {
                // A change the running job's copy covers too.
                self.rerun_change(f, &*source);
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
            if let Some(k) = (to < self.frame && !defer).then(|| self.roll_back(to)).flatten() {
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
        // An excuse this advance's report didn't use lapses here; the newest few are kept, until the floor's next move,
        // to count a report that comes later (@neon-reviewer's 3 on (ii)).
        self.excused_lapsed
            .extend(excused.iter().copied().filter(|&(g, floor)| changed.is_none_or(|f| !(g..floor).contains(&f))));
        let over = self.excused_lapsed.len().saturating_sub(8);
        self.excused_lapsed.drain(..over);
        self.replay_late_modules(&mut out);
        // A late `Move` the coalescer holds back is previewed before the live line steps on, so the body takes it in
        // this advance's steps, as a release would (@fable-reviewer's order finding); hands are previewed after.
        if let Some(held) = source.held_from()
            && self.replay.is_none()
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
            let to = c.max(self.rollback_floor());
            let forced = preview.is_some_and(|p| self.unpreview_base(p));
            let t = self.costs.is_some().then(std::time::Instant::now);
            let restore = std::time::Instant::now();
            if let Some(k) = (to < self.frame || forced).then(|| self.roll_back(to)).flatten() {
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
        // A late pose the coalescer holds back is previewed on the live state (pe-app's coalescer).
        // A previewed hand's body target lasts one advance (@fable-reviewer's condition 3).
        self.body_targets.clear();
        if let Some(held) = source.held_from()
            && self.replay.is_none()
            && self.rerun_quiet()
        {
            self.preview_late_poses(held, &*source);
        }
        // The ring's policy holds without a finalize too, so memory stays logarithmic in the unconfirmed span.
        let tail = self.tail();
        if let Some(r) = self.l4log.as_deref_mut() {
            r.advanced(tail, self.frame);
            r.reseeds(self.physics.coupling_reseeds(), self.physics.coupling_costs());
        }
        self.trim_entry_log(tail);
        let dropped = self.ring.trim(self.config.policy, self.frame, self.floor_frame(), tail);
        self.derive(dropped);
        if self.horizon.is_some() {
            let tail = self.tail();
            debug_assert!(
                self.reported_tail.is_none_or(|t| tail >= t),
                "the tail went back from {:?} to {tail:?}",
                self.reported_tail
            );
            self.reported_tail = Some(tail);
            source.keep_from(tail);
            // L2: a swapped copy's states below the tail serve no history any more.
            self.rerun_states.retain(|f, _| *f >= tail);
        }
        self.rerun_tick(present, &*source);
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
        let cv = self.cv.as_ref().map_or(floor, |c| c.0.at.frame);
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
        out.caught_up = self.frame >= present && self.replay.is_none();
        // A view at the newest frame the live history completed, whether or not it is the present (S2 v1.10; F3's
        // S5, "the fastest machine sets the pace"), so a replica that trails wall time still shows its world. Never
        // during a re-simulation: one that rolled back publishes again once it is back at `reached`, so no view goes
        // back in time. Nor while a replay (rung 1's, or an import's catch-up) is under way.
        if self.replay.is_none() && self.frame >= self.reached && (out.stepped > 0 || out.resimulated > 0) {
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
        // C: what a root may step after this advance: the slice's spend and what advance left, or nothing on a tick it
        // sits out; R and what advance left with no root worked on (one about to start).
        let left = budget;
        (self.root_allow, self.root_credit) = match (working, slicing, spend) {
            (true, true, 0) => (0, self.root_credit.saturating_add(reserve).min(credit_cap)),
            (true, _, s) => (s.saturating_add(left), 0),
            (false, ..) => (reserve.saturating_add(left), 0),
        };
        out
    }

    /// The outcome my live history gave `entry`, and its frame. `None` for an entry this replica has not applied: one
    /// not stepped yet, one in a frame an abandoned replay never reached, or one above the floor and below my last
    /// import's cut, whose history the import replaced (@design-reviewer's Low on 7a360722).
    fn outcome(&self, entry: &EntryRef) -> Option<(Frame, Outcome)> {
        self.outcomes.get(entry).cloned()
    }

    fn root_at_cut(&mut self, cut: &Cut, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        // S3 v1.2: stopped at a frame no longer kept, it gives no root past it, not even one computed before.
        if self.stopped_short_of(cut.at.frame) {
            return Err(RootError::Damaged);
        }
        // Row B: a cut holding an entry stamped below my last import that the import lacks waits for a refresh.
        if self.wants_refresh(cut) {
            return Err(RootError::Pending);
        }
        // After an import at the cut, my root there is the imported one, even at my floor's cut (rung 2 after a
        // divergence there), until finalize takes it.
        if let Some((_, root)) = self.imported.filter(|i| i.0 == cut.at) {
            return Ok(root);
        }
        if let Some(floor) = self.floor.as_ref().filter(|f| f.cut.at == cut.at) {
            return Ok(floor.root);
        }
        // P3: while a late entry below the floor waits for the swap, the line whose vector is the cut's roots it.
        if let Some(r) = self.rerun_root(cut, &*source) {
            return r;
        }
        if let Some(&root) = self.voted.get(&cut.at) {
            return Ok(root);
        }
        let root = self.my_root(cut, &*source, true)?;
        self.voted.insert(cut.at, root);
        // The live world's stale rows still need that keyframe (`catch_up_rows`); so does a kept cut at or above the
        // kept-due frame, until the floor passes it (`move_floor`).
        if self.stale_rows != Some(cut.at.frame) && cut.at.frame < self.kept_due() {
            self.ring.settle(cut.at.frame);
        }
        // A long stall votes at every cut and finalizes none: the snapshots are thinned at each vote (4.1).
        self.release();
        Ok(root)
    }

    fn finalize(&mut self, cut: &FinalCut, source: &mut dyn EntrySource) -> Finalized {
        let at = cut.cut.at;
        let repeat = self.floor.as_ref().is_some_and(|f| f.cut.at == at);
        if repeat && self.diverged.is_none_or(|d| d.0 != at) {
            return Finalized::Agreed;
        }
        if !repeat && at.frame < self.floor_frame() {
            // Older than my floor: the source's final cut never goes back, so this is a protocol fault.
            self.faults += 1;
            return Finalized::NotReady;
        }
        // Row B: my state can't hold such a cut's set until a refresh imports it (pe-diverge, `refresh_wanted`).
        if self.wants_refresh(&cut.cut) {
            return Finalized::NotReady;
        }
        // P3/P4: a cut the line without the late entries can't root goes final from the swap's state (P4); before a
        // swap it waits.
        if let Some(r) = self.rerun_root(&cut.cut, &*source) {
            return match (r, self.rerun_floor) {
                // C(1): my root from a running job's copy (`rerun_roots`) that no swap has handed over yet: with no
                // held state for it, and, below T, not the root the last swap's copy passed there. `finalize_rerun`
                // would take the floor's vector from the last swap's copy (below T, which lacks what this copy has)
                // or move the floor with no state, no vector and, past the clear at or above T, no re-run left to give
                // one: every later covered cut `Pending` for good (the told row's member 1 at 4 ms, final 3324,
                // 2026-12-03). The cut waits for that job's swap, as a cut does before the first swap: the swap's T is
                // past the copy's frame, so the cut then goes final below T from the copy's root and vector there
                // (`rerun_passed`), the floor without a state that only below a standing T exists. With nothing left to
                // run that swap never comes: rung 2. A root from T's held state whose snapshot `release` let go is
                // re-stepped from T once; below T, one from a gap's base (C2', a vote `release` thinned), from there
                // (@neon-reviewer's High on (ii)).
                (Ok(mine), Some((t, _)))
                    if self.final_waits_on
                        && self.held_here(&mine).is_none()
                        && (at.frame >= t || self.rerun_passed.get(&at.frame).map(|(_, r)| *r) != Some(mine)) =>
                {
                    // It waits only on a run that can still pass the cut: one based above it never hands its root
                    // over (a missed job restarted above it, say), and the cut goes to rung 2 at once.
                    let from_copy = self.rerun_roots.get(&at) == Some(&mine);
                    if from_copy && self.a_run_can_reach(at.frame) {
                        self.reruns.final_waits += 1;
                        return Finalized::NotReady;
                    }
                    if !from_copy {
                        self.voted.remove(&at);
                        if let Some(Ok(again)) = self.rerun_root(&cut.cut, &*source)
                            && self.held_here(&again).is_some()
                        {
                            return self.finalize_rerun(cut, again, t, &mut *source);
                        }
                    }
                    self.repairing_since.get_or_insert(at.frame);
                    Finalized::Damaged
                }
                (Ok(mine), Some((t, _))) => self.finalize_rerun(cut, mine, t, &mut *source),
                (Err(RootError::Damaged), _) => {
                    self.repairing_since.get_or_insert(at.frame);
                    Finalized::Damaged
                }
                _ => Finalized::NotReady,
            };
        }
        // My root at the cut: recomputed, since after a repair it is the repaired history's. `Damaged`: a frame from
        // my floor to the cut is no longer kept, or I stopped short of the cut at one, so no root will ever come and
        // rung 2 is due; `my_root` counted the fault. Otherwise I have not re-simulated to the cut yet.
        let mine = match self.my_root(&cut.cut, &*source, false) {
            Ok(mine) => mine,
            Err(RootError::Damaged) => {
                self.repairing_since.get_or_insert(at.frame);
                return Finalized::Damaged;
            }
            Err(_) => return Finalized::NotReady,
        };
        // Whether the live history below the cut's frame stepped exactly the cut's entries, asked before the floor
        // moves past those frames.
        // And the kept line's span ((ii)), whose state differs whatever its ids: the earlier of the two re-bases. A change
        // report comes only for the ids' difference, so only that one arms an excuse.
        let excuse = self.first_difference(&cut.cut, &*source);
        let differs = match (excuse, self.kept_line_from(&cut.cut)) {
            (Some(g), Some(k)) => Some(g.min(k)),
            (g, k) => g.or(k),
        };
        // C: a sliced re-step's records start at its first slice's frame, and every roll-back below it restarts the work
        // (`root_work_changed_at`), so the fresh difference isn't below it (@fable-reviewer's review 1, Low).
        if let Some((c, start)) = self.root_final_start.take()
            && c == at
        {
            debug_assert!(
                differs.is_none_or(|d| d >= start),
                "finalize's first difference {differs:?} is below the sliced re-step's start {start:?}"
            );
        }
        // Under my own prediction, or a late pose's preview (`set_from`, @fable-reviewer's G2), the frames this cut makes
        // final from `g`, whose live records are the preview's (C4); asked before the floor moves. Not at my import's
        // cut, whose root no re-step made. Only my own code's preview has activation records to retract.
        let re_stepped = self.imported.is_none_or(|i| i.0 != at);
        let code = self.world.predicted_from().filter(|&p| p <= at.frame && re_stepped && differs.is_none());
        let preview = self.not_canonical_from().filter(|&p| p <= at.frame && re_stepped && differs.is_none());
        let g = preview.map(|p| Frame(p.0.saturating_sub(1)).max(self.floor_frame()));
        let with_acts = code.is_some();
        self.voted.retain(|c, _| c.height > at.height);
        self.split_cuts.retain(|c| c.height > at.height);
        self.finals.retain(|f| f.0 != at);
        self.finals.push_back((at, mine));
        let verdict = if mine == cut.root {
            self.cv = Some((cut.cut.clone(), mine));
            self.diverged = None;
            self.repairing_since = None;
            Finalized::Agreed
        } else {
            self.diverged = Some((at, mine));
            self.repairing_since.get_or_insert(at.frame);
            Finalized::Diverged { mine }
        };
        self.move_floor(&cut.cut, mine, differs.is_none());
        // (b): an exact swap's cut at or above T goes final here, not through `finalize_rerun`, so its state ends here
        // (@neon-reviewer's 1).
        if self.rerun_floor.is_some_and(|(t, _)| at.frame >= t) {
            self.end_swap(at);
        }
        // Agreement moved past the stranded cuts at or below this one, which this replica rooted on its live line (one
        // the swap doesn't cover, say): they leave the run, so a later run can't fire on two fresh cuts and a stale
        // oldest (@engine-architect's L1; @neon-reviewer: a cut rooted on the swap's line ends the run in `rerun_root`).
        self.stranded_cuts.retain(|c, (_, counted)| *counted || c.frame > at.frame);
        self.stranded_alone.retain(|c| c.frame > at.frame);
        if self.imported.is_some_and(|i| i.0.frame <= at.frame) {
            self.imported = None;
        }
        // What I still need (S3 v1.2): from `Cv`'s frame for rung 1's replay, from the floor's for re-simulation. The
        // floor moved either way; S3 ignores a frame that does not move forward.
        // `final_frame` (my last agreed cut) passes the cut's frame at the next publication: first, a `Dropped` record
        // for each entry I stepped below it that the cut's order leaves out, while S3 still keeps those frames.
        if matches!(verdict, Finalized::Agreed) {
            if let Some(g) = g {
                self.canonical_records(g, at.frame, with_acts);
            }
            self.settle(&cut.cut, at.frame, &*source, None);
        }
        let cv = self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame);
        source.keep_final_from(cv, at.frame);
        if let Some(g) = differs {
            self.rebase_on_floor(g, mine, excuse);
        }
        // Below an agreed cut, the live history is final: judge the checks there (3.4). Below a diverged one the
        // repair decides the history, so they wait for an agreed cut above it.
        if matches!(verdict, Finalized::Agreed) {
            self.judge_checks(at.frame);
        }
        self.trim_swap_kept();
        self.release();
        verdict
    }

    fn replay_to(&mut self, cut: &Cut, source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        // A root split's cut, whether or not this replay can run: my root there stays served (4.1).
        self.split_cuts.insert(cut.at);
        if let Some((_, root)) = self.replayed.filter(|r| r.0 == cut.at) {
            return Ok(root);
        }
        if let Some(r) = self.replay.as_ref().filter(|r| r.cut.at == cut.at) {
            return r.root.ok_or(RootError::Pending);
        }
        if let Some((_, e)) = self.lost.filter(|l| l.0 == cut.at) {
            return Err(e);
        }
        let cv_root = self.cv.as_ref().map(|c| c.1).ok_or(RootError::NotKept)?;
        let cv_frame = self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame);
        // S3 v1.2: below `kept_from` the entries are gone, so a replay from `Cv` would step empty frames. And a `Cv`
        // held from before my last import has the old physics world's image, which never restores into the new one
        // (@chunks-reviewer's L2 on 05903341). Both are refused before anything is restored, so the live state is
        // unchanged and the ladder goes on to rung 2.
        if cut.at.frame < cv_frame || self.held_here(&cv_root).is_none() || cv_frame < source.kept_from() {
            return Err(RootError::NotKept);
        }
        // v0.1.3's rung-1 base rule (the design note's 4; @engine-architect's ruling: `Cv` or rung 2): `Cv`'s held
        // state is a base only if it holds every entry the cut includes stamped below `Cv`'s frame. Under stamps-alone
        // a later cut can include one that came after `Cv` went final; a replay from `Cv` would lack it and diverge
        // again on every replay. Rung 2 imports instead. P4's case (a swap installed late entries stamped below `Cv`)
        // is one instance.
        let lacks_late = self.cv_lacks_late.is_some_and(|(t, low)| cv_frame < t && low < cv_frame);
        let base_ok = self.horizon.is_none() || self.cv_is_base_for(cut, cv_frame, &self.held[&cv_root].vector, source);
        debug_assert!(!lacks_late || !base_ok, "a swap's late entries below Cv: the base rule refuses Cv");
        if lacks_late || !base_ok {
            self.reruns.rung1_no_base += 1;
            return Err(RootError::NotKept);
        }
        // Check `Cv` from its records and from the restored physics itself, keeping the live state until it passes.
        let replaced_end = self.replaced_end();
        let live = (self.world.save(), self.physics.save_image().map_err(|_| RootError::Damaged)?);
        let held = &self.held[&cv_root];
        let (held_world, held_image, held_vector) = (held.world.clone(), held.image.clone(), held.vector.clone());
        let sound = self.world.tree(&held.world).verify().is_ok() && {
            self.world.restore(&held.world);
            self.physics.restore_keyframe(&held.image).is_ok()
                && self.physics.physics_hash().is_ok_and(|c| Hash(c) == held.global)
                && self.world.root() == cv_root
        };
        if !sound {
            self.world.restore(&live.0);
            self.faults += u64::from(self.physics.restore_image(&live.1).is_err());
            if let Some(active) = self.reach_restore() {
                let k = self.frame;
                if let Some(o) = self.reach.as_deref_mut() {
                    o.restarted(k, active);
                }
            }
            return Err(RootError::Damaged);
        }
        // The live history starts again at `Cv`, with exactly the cut's entries below the cut's frame. Everything the
        // ring held after `Cv` belongs to the history being replaced, the floor's keyframe included.
        self.frame = cv_frame;
        self.set_from = None;
        self.body_targets.clear();
        self.vector = held_vector.clone();
        self.ring.rewind_to(cv_frame);
        self.dropped_tail.clear();
        self.drop_history_above(cv_frame, false);
        self.cancel_rerun();
        if let Some(active) = self.reach_restore() {
            let reached = self.reached;
            let start = self.shadow_start();
            let states = self.observed_states();
            if let Some(o) = self.reach.as_deref_mut() {
                o.rolled_back(cv_frame, reached, active, start, replaced_end);
                o.restored(cv_frame, states);
            }
        }
        // `Cv`'s keyframe is its held snapshot, the state just restored: under my own prediction it could be the live
        // preview's (C4's (c), `move_floor`), which a replay with exactly the cut's entries never starts from.
        let key = Key { world: held_world, vector: held_vector, image: held_image, stale: None, set: false };
        self.ring.insert(cv_frame, key);
        self.forget_after(cv_frame);
        self.voted.clear();
        self.lineage += 1;
        self.replayed = None;
        self.lost = None;
        let root = (cut.at.frame == cv_frame).then_some(cv_root);
        // A rung-1 replay replaces the live line: an open inline rollback ends unfinished (crate::resim).
        self.resims.cut_short();
        self.replay = Some(Replay { cut: cut.clone(), root });
        let (mut budget, mut out) = (self.budget, Advance::default());
        let present = self.reached;
        self.run(present, &*source, &mut budget, &mut out);
        self.counters.frames_resimulated += out.resimulated;
        match (&self.replay, self.replayed) {
            (Some(r), _) => r.root.ok_or(RootError::Pending),
            (None, Some((_, root))) => Ok(root),
            // It met a frame no longer kept on its first stint, and ended.
            (None, None) => Err(self.lost.filter(|l| l.0 == cut.at).map_or(RootError::Damaged, |l| l.1)),
        }
    }

    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>> {
        self.held.get(root).map(|h| self.world.tree(&h.world))
    }

    fn physics_image(&self, root: &Hash) -> Option<PhysicsImage> {
        self.held.get(root).map(|h| PhysicsImage {
            domain: self.domain,
            frame: h.frame,
            global: h.global,
            bytes: h.transfer.clone(),
        })
    }

    /// The roots being served (S2 v1.9). Only recorded: the release after the next vote or finalize keeps them, and
    /// drops a root a later call left out, so a call never changes what is held by itself, nor any root or vote.
    fn set_served(&mut self, roots: &[Hash]) {
        self.served.clear();
        self.served.extend_from_slice(roots);
    }

    /// Rung 2 and joining (S2 v1.2 round 3; replica.md 6.2). Every group is the domain in M1. Everything is checked
    /// before the live state changes: the records by the world model, the physics image by
    /// `PhysicsWorld::from_transfer` (`PhysicsCheck`), and the patched state's root against the target
    /// (`RootMismatch`). The base is my own state at the cut when I hold my root there, else the empty state; without
    /// an image, the physics is my own at the cut, or an empty world. The new physics world takes the imported world's
    /// gravity and origin, and an imported rate other than mine is `RateMismatch` (world-model.md 6.6). The live state
    /// then becomes the imported one at the cut's frame, in that physics world: the ring starts again at the cut, the
    /// replica keeps no history below it, and no image held from before is restored again. It re-simulates to the present within the budget, through
    /// the replay, answering `Pending` until it has. The same import asked again answers its progress; it is not
    /// imported twice. A cut below my floor answers `NotKept`.
    fn import_at_cut(
        &mut self,
        _group: &GroupSel,
        import: CutImport,
        source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let cut = import.cut.clone();
        if let Some((at, root)) = self.imported.filter(|i| i.0 == cut.at && i.1 == import.target_root) {
            let running = self.replay.as_ref().is_some_and(|r| r.cut.at == at);
            return if running { Err(ImportError::Pending) } else { Ok(root) };
        }
        let c = cut.at.frame;
        // Below my floor nothing changes again, and the driver never asks there (@chunks-reviewer's L1 on 05903341).
        if c < self.floor_frame() {
            return Err(ImportError::NotKept);
        }
        let own = self.own_held_at(&cut);
        let base = own.map_or_else(|| self.world.empty(), |h| h.world.clone());
        let own_physics = own.map(|h| (h.transfer.clone(), h.global));
        let patched = self.world.import(&base, &import)?;
        // The new physics world is built for the imported world's settings, never from mine (world-model.md 6.6;
        // @coordinator-opus): its gravity, and its origin below. A world runs at one rate, so another
        // rate than mine is a fault to report, never one to adopt.
        let live = self.world.save();
        self.world.restore(&patched);
        let settings = self.world.settings();
        let physics = if settings.rate == self.rate {
            physics_config(self.config.physics, &settings, self.rate)
                .ok()
                .and_then(|config| match (&import.physics, own_physics) {
                    (Some(image), _) => restored(config, &image.bytes, image.global),
                    (None, Some((bytes, global))) => restored(config, &bytes, global),
                    (None, None) => PhysicsWorld::new(config).ok(),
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
        let root = self.take_root_at(c);
        let saved = (root == import.target_root)
            .then(|| (self.physics.save_transfer(), self.physics.save_image(), self.physics.physics_hash()));
        let Some((Ok(transfer), Ok(image), Ok(global))) = saved else {
            self.world.restore(&live);
            self.physics = old;
            self.origin = old_origin;
            return Err(if root == import.target_root {
                ImportError::PhysicsCheck
            } else {
                ImportError::RootMismatch { got: root }
            });
        };
        // `final_frame` passes the cut once the drive finalizes it again, and my records below it were made on the
        // wrong state: each entry of the cut's order from my last agreed cut up is `Unknown` here, and one I stepped
        // that the cut leaves out is `Dropped` (S5 v1.5).
        let from = self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame).max(self.unknown_to);
        self.settle(&cut, c, &*source, Some(from));
        self.unknown_to = self.unknown_to.max(c);
        // The live history starts again at the cut. What my replaced history held above the floor is gone, its
        // outcomes included: entries there that I never applied report none.
        let floor = self.floor_frame();
        self.frame = c;
        self.set_from = None;
        self.body_targets.clear();
        self.reached = self.reached.max(c);
        self.vector = Vector::based_on(root);
        if let Some(active) = self.reach_restore()
            && let Some(o) = self.reach.as_deref_mut()
        {
            o.imported(c, active);
        }
        self.ring = Ring::new();
        let image = whole_key(image, &self.physics);
        let key = Key {
            world: self.world.save(),
            vector: self.vector.clone(),
            image: image.clone(),
            stale: None,
            set: false,
        };
        self.first = Some((c, key.clone()));
        self.cancel_rerun();
        (self.fold, self.fold_marks) = (None, BTreeMap::new());
        self.reported_tail = None;
        self.derived.clear();
        self.derived_bytes = 0;
        self.ring.insert(c, key);
        self.ring.pin([c]);
        self.forget_after(c);
        self.live.retain(|f, _| *f < floor);
        self.live.insert(c, root);
        self.live_transfers.clear();
        self.stepped.retain(|f, _| *f < floor);
        self.outcomes.retain(|_, (f, _)| *f < floor);
        // A new physics world: the snapshots held from before keep their records and transfers for exports, but none
        // of their images is restored again, and the kept cuts' images go. The live entry log starts over at the cut: the
        // history below it isn't this world's.
        self.epoch += 1;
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
        for k in self.kept.values_mut() {
            k.image = None;
        }
        self.lineage += 1;
        let global = Hash(global);
        let transfer = Bytes::from(transfer.to_bytes());
        let held = Held {
            frame: c,
            world: self.world.save(),
            vector: self.vector.clone(),
            image,
            transfer,
            global,
            epoch: self.epoch,
            mark: None,
        };
        self.held.insert(root, held);
        self.voted.clear();
        (self.replay, self.replayed, self.lost, self.stuck_at, self.unkept_met) = (None, None, None, None, None);
        (self.refused_at, self.scratch_refused_at) = (None, None);
        // Below the cut, the imported history replaced mine: what the views carried there is retracted (Low 3).
        let c = cut.at.frame;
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
        // The unpublished hits there were the replaced history's: the importer never steps those frames again.
        // Nor does a later view cover them: only the frames it steps from here on, which set the mark again.
        self.hits = self.hits.split_off(&c);
        self.hits_low = self.hits.keys().next().copied();
        // Below the cut no history of mine is left to judge my checks by (3.4).
        let kept = self.checks.split_off(&c);
        let gone = std::mem::replace(&mut self.checks, kept);
        self.interactions.unjudged += gone.values().map(|c| c.len() as u64).sum::<u64>();
        self.imported = Some((cut.at, root));
        // What was checked of the entry log on disk was for the replaced history's floor (H2).
        self.spill_checked_to = Frame(0);
        // Row B: what this import holds, by chain; the entries it lacked before are held now if the cut includes them.
        self.import_at = Some(cut.at.frame);
        self.excused_lapsed.clear();
        self.kept_line = None;
        self.swap_kept = SwapKept::default();
        self.import_heads = cut.heads.iter().map(|h| (h.chain, h.seq)).collect();
        self.import_chain_heads = cut.heads.clone();
        self.import_root = Some(root);
        // (L1) Every record was the replaced history's: the live step records the frames above the cut again, and a
        // cut on the signature grid is the import's own state there.
        self.sig_heads.clear();
        if cut.at.frame.0.is_multiple_of(self.sig_interval()) {
            self.sig_heads.insert(cut.at.frame, SigState::new(cut.heads.clone(), Some(root)));
        }
        // (@engine-architect's L2) What it doesn't hold but is stamped at or past its frame, I step live after it.
        let (heads, j) = (&self.import_heads, cut.at.frame);
        self.lacked.retain(|(c, seq, stamp)| *stamp < j && heads.get(c).is_none_or(|h| *seq > *h));
        // And what it lacks among the entries that reached this machine before it, read by chain (S2 v1.29; the
        // rung-2 item): the live line may hold one, stepped before the import, whose change was taken then, so no
        // later report notes it. A cut that includes one waits for a refresh, as row B's do.
        if let Some(past) = source.entries_past(&cut.heads, j) {
            self.lacked.extend(past);
        }
        self.refresh_cut = None;
        // The imported state is the cut's, stepped by its sources with every module: nothing of mine below it is left.
        self.missing_from.clear();
        // The import replaced the live line: an open inline rollback ends unfinished (crate::resim).
        self.resims.cut_short();
        if self.frame >= self.reached {
            self.replayed = Some((cut.at, root));
            return Ok(root);
        }
        self.replay = Some(Replay { cut, root: Some(root) });
        let (mut budget, mut out) = (self.budget, Advance::default());
        let present = self.reached;
        self.run(present, &*source, &mut budget, &mut out);
        self.counters.frames_resimulated += out.resimulated;
        match (&self.replay, self.replayed) {
            (Some(_), _) => Err(ImportError::Pending),
            (None, Some((_, r))) if r == root => Ok(root),
            _ => Err(ImportError::NotKept),
        }
    }

    fn view(&self) -> Arc<FrameView> {
        self.view.clone()
    }

    fn world_snapshot(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        // The final frame the view names: the last agreed cut's, or the genesis cut's before any.
        self.world.snapshot(self.cv.as_ref().map_or(Frame(0), |c| c.0.at.frame))
    }

    fn agreed_snapshot(&self) -> Option<(Frame, Arc<dyn std::any::Any + Send + Sync>)> {
        let (frame, saved) = self.agreed_state()?;
        W::snapshot_of(saved, frame).map(|s| (frame, s))
    }

    /// The base `import_at_cut` patches onto at `cut` ([`ReplicaImpl::own_held_at`]), opaque (S2 v1.13).
    fn saved_at_cut(&self, cut: &Cut) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        if cut.at.frame < self.floor_frame() {
            return None;
        }
        W::saved_any(&self.own_held_at(cut)?.world)
    }

    /// The frames from which this machine may not vote (S2 v1.7; divergence.md 4.2 and 4.5, agreed with
    /// @diverge-eng): for each modules row whose module the runner lacks, or holds but live frames ran without,
    /// `max(activate_at, base)`, `base` the frame below which the replica keeps no history (its floor, or its last
    /// import's cut). Recomputed from state at each call, sorted and deduplicated, so an import, a rollback or a
    /// rebuilt replica never leaves a hold behind.
    /// Row B: the newest cut asked of me that holds an entry my last import lacks.
    fn refresh_wanted(&self) -> Option<Cut> {
        self.refresh_cut.clone()
    }

    /// P5: the running job's age and gap in live frames as of the last advance, whether it stalled, and the stalls.
    fn rerun_status(&self) -> pe_seams::RerunStatus {
        let job = self.rerun_since.filter(|_| self.rerun.is_some()).map(|since| pe_seams::RerunJob {
            age: self.rerun_now.0.saturating_sub(since.0),
            gap: self.rerun_gap,
            stalled: self.catchup_stalled,
        });
        pe_seams::RerunStatus {
            job,
            stalls: self.reruns.catchup_stalls,
            stranded: self.reruns.stranded,
            fold_fallbacks: self.reruns.fold_fallback_after_swap,
            stranded_alone: self.reruns.stranded_alone,
            capped: self.reruns.catchup_capped,
            // The swap's T standing too (@engine-architect): below T, P4's finalize moves the floor without a state and
            // `Cv` stays put, so a held frame raised to a final cut below T has no floor state to rebase on, the same
            // failure as during the job. `rerun_late` covers that stretch today; this term keeps it covered.
            under_way: self.rerun_late || !self.rerun_idle() || self.rerun_floor.is_some(),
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
            lost_since: self.rerun_lost.filter(|_| self.rerun_idle()),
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
            root_longest_walk_ns: self.root_stats.longest_walk_ns,
            root_dropped_walking: self.root_stats.dropped_walking,
            root_dropped_frames: self.root_stats.dropped_frames,
            root_drops: self.root_stats.drops,
            root_working: self.root_work.as_ref().map(|w| w.cut.at.frame),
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

    fn vote_holds(&self) -> Vec<Frame> {
        let Some(runner) = self.runner.as_deref() else { return Vec::new() };
        let base = self.base_frame();
        let holds: BTreeSet<Frame> = (self.world.script_activations().into_iter())
            .filter(|(_, m, _)| !runner.holds(m) || self.missing_from.contains_key(m))
            .map(|(_, _, at)| at.max(base))
            .collect();
        holds.into_iter().collect()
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

    fn script_notes(&self) -> pe_seams::replica::ScriptNotes {
        let faults = self.runner.as_ref().map(|r| r.faults()).unwrap_or_default();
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
        pe_seams::replica::ScriptNotes { not_run: self.not_run.clone(), faults, cycles, order }
    }

    fn physics_groups(&self) -> Option<pe_seams::PhysicsGroups> {
        let (groups, statics) = self.physics.live_groups();
        let groups =
            groups.into_iter().map(|g| pe_seams::PhysicsGroup { members: g.members, asleep: g.asleep }).collect();
        Some(pe_seams::PhysicsGroups { frame: self.frame, groups, statics })
    }
}

/// Forks (logic.md 10.4.1; @vdw-physics): a private replica on this machine, at the state of `Cv`,
/// which nothing sends, votes on or hashes into anything shared.
impl<W: WorldModel + Clone> ReplicaImpl<W> {
    /// A new replica at `Cv`, the newest final cut whose root this replica matched, exactly as it was there: the held
    /// snapshot's world, and a physics world rebuilt from its canonical transfer (`PhysicsWorld::from_transfer`, as a
    /// cut import's new physics is), so its bodies are the agreed bodies, contacts and velocities included, and its
    /// steps from `Cv` are the steps this replica took from there [V tests/replica.rs,
    /// `a_fork_at_cv_steps_exactly_as_the_live_replica_did`].
    ///
    /// The fork has its own history from `Cv` up (a rollback never reaches below it), its own counts (no faults, no
    /// scripts, no runner: give it one with [`Self::with_runner`]), its own physics epoch and lineage, and this
    /// replica's record of absent blobs. `None` before the first agreed finalize, or if the world's rate isn't
    /// this replica's (the import's rate rule), or the transfer doesn't rebuild. This replica is not changed.
    pub fn fork_at_agreed(&self, config: ReplicaConfig) -> Option<ReplicaImpl<W>> {
        let (cut, root) = self.cv.as_ref()?;
        let held = self.held.get(root)?;
        let c = cut.at.frame;
        let mut world = self.world.clone();
        world.restore(&held.world);
        let settings = world.settings();
        if settings.rate != self.rate {
            return None;
        }
        let mut r = ReplicaImpl::new(world, config).ok()?;
        r.physics = restored(physics_config(r.config.physics, &settings, r.rate).ok()?, &held.transfer, held.global)?;
        // `new` took a root at frame 0, which rewrote the world's body rows from the physics it built from rows: the
        // snapshot's own rows come back, so the fork's state is exactly the held one.
        r.world.restore(&held.world);
        r.origin = settings.origin;
        r.frame = c;
        r.reached = c;
        r.epoch += 1;
        r.lineage += 1;
        let image = whole_key(r.physics.save_image().ok()?, &r.physics);
        // Its vector is based on Cv's root, as an import's is: it never stepped the entries below Cv.
        r.vector = Vector::based_on(*root);
        r.ring = Ring::new();
        let key =
            Key { world: r.world.save(), vector: r.vector.clone(), image: image.clone(), stale: None, set: false };
        r.first = Some((c, key.clone()));
        r.ring.insert(c, key);
        r.ring.pin([c]);
        r.live.clear();
        r.live.insert(c, *root);
        r.live_transfers.clear();
        r.held.clear();
        let fork_held = Held {
            frame: c,
            world: r.world.save(),
            vector: r.vector.clone(),
            image,
            transfer: held.transfer.clone(),
            global: held.global,
            epoch: r.epoch,
            mark: None,
        };
        r.held.insert(*root, fork_held);
        // Its history starts at Cv as an import's does: nothing below it can be restored into its physics world.
        r.imported = Some((cut.at, *root));
        r.unknown_to = c;
        r.absent = self.absent.clone();
        // Its own counts start at zero: `new` counted bodies it couldn't build into a physics world now replaced.
        r.faults = 0;
        // Its agreed state is Cv until its first local finalize, so a fork of a fork starts there too.
        r.cv = Some((cut.clone(), *root));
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
    /// Snapshots held for roots (the floor's, `Cv`'s) are not changed (@vdw-physics). The transfer the live take_root
    /// kept at this frame was the state's before the damage, so it goes: a root at a cut here is re-stepped from the
    /// keyframe, as before 5.4, never pieced together from this keyframe and that transfer.
    pub fn rekeyframe(&mut self) {
        self.keyframe(self.frame);
        self.live_transfers.remove(&self.frame);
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
