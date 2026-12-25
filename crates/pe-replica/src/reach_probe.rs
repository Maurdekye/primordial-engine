//! Track R's observer (re-solve step 4, L2 and G1 of its design note,
//! @item:primordial-engine/re-solve-step-4-design-replay-only-what-a-change): alongside today's full
//! replay, it computes the reach each replay would need and counts it against what the full replay re-stepped.
//!
//! It changes nothing the replica computes. On a live step it reads the step's applied entries, the physics' coupling
//! changes (pe-physics `couplings_changed`, track P) and the awake bodies. On a rollback it keeps the history being
//! replaced, then as the replica re-steps it seeds the reach from both versions of every changed entry
//! ([`EntryLog::changed_touches`]) and grows it over the couplings of both histories ([`Reach::grow`]). Per re-stepped
//! frame it counts the awake bodies (a full replay's work) and the awake bodies in the reach (the reach's work).
//!
//! **The check** ([`ReachProbe`] with `check`): each live step also keeps every body's state hash. A re-stepped body
//! outside the reach whose state differs from the replaced history's is an **escape**: the reach missed it. Exact
//! only under the fork's canonical rules (L0), which the replica turns on with the check; without them an untouched
//! group's results still follow the rest of the world's ids, and escapes say so.
//!
//! **Growth by boxes** ([`Growth::Boxes`], gap G-a of the L4 build notes): a group replay in a scratch world can't
//! see a re-step pair with a body that isn't in it. So in place of the full replay's own couplings, the re-step's
//! side of growth tests each reached body's box over the step (before and after it, with a player's move area)
//! against the replaced history's island boxes at that frame. An overlap couples the body to the whole island. The
//! check then shows whether that rule, which a group replay can run, misses anything.
//!
//! **The shadow group replay** (L4 step 2, with the check): at each rollback the observer keeps the physics the
//! replica restored (as a transfer), and records each re-stepped frame's pushes. When the replay closes, it steps a scratch world from
//! that state holding only the group: the closure, at the restored frame, of every body the reach took (touching or
//! not, so `save_group` would accept it); every other non-static body is removed. Each of the group's bodies must then
//! match the full replay's state at every frame; one that differs is a **shadow mismatch**. A body that joined the
//! reach late is stepped from the restored frame too (the last restart's equivalent; gap G-b's per-frame join isn't
//! built). What the scratch doesn't model yet skips the shadow, by [`ShadowSkip`].
//!
//! Nothing here is agreed state, and nothing it holds is in an image or a hash.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use pe_seams::{EntryRef, Frame, ObjectId, Pos};

use pe_physics::{Bounds, PhysicsConfig, PhysicsWorld, Transfer};

use crate::hands::SyncInputs;
use crate::reach::{Applied, CouplingLog, EntryLog, FullBecause, Pair, Reach};
use crate::world::{HandRow, PlayerRow, PushFx, ScriptTouch, ThrowFx};

/// What a driver attaches, and reads: the totals of every replay the observer saw.
pub type ReachProbe = Arc<Mutex<ReachStats>>;

/// A new probe.
pub fn probe() -> ReachProbe {
    Arc::new(Mutex::new(ReachStats::default()))
}

/// One entry as the observer records it: its identity, a hash of its outcome and effects, and the bodies it touched.
pub type Seen = Applied<EntryRef, u64, ObjectId>;

/// An applied entry's outcome and effects, hashed by structure (the entry log's and the observer's record of it;
/// local, never agreed). Bit patterns for floats; the rare parts with no `Hash` (notes, versions, reasons, a
/// refusal) by their `Debug` text, as [`hash_of`] does. No string is built for the common case: an input applied
/// with no notes (L4's live cost).
pub fn outcome_hash(outcome: &pe_seams::Outcome, fx: &crate::world::Effects) -> u64 {
    use crate::world::Change;
    let mut h = DefaultHasher::new();
    let f3 = |h: &mut DefaultHasher, v: &[f32; 3]| v.iter().for_each(|c| c.to_bits().hash(h));
    match outcome {
        pe_seams::Outcome::Applied { created, overwrote, notes, inverse } => {
            0u8.hash(&mut h);
            created.hash(&mut h);
            if !overwrote.is_empty() || !notes.is_empty() {
                format!("{overwrote:?}{notes:?}").hash(&mut h);
            }
            inverse.as_deref().hash(&mut h);
        }
        other => {
            1u8.hash(&mut h);
            format!("{other:?}").hash(&mut h);
        }
    }
    fx.changed.len().hash(&mut h);
    for (id, c) in &fx.changed {
        id.hash(&mut h);
        std::mem::discriminant(c).hash(&mut h);
        if let Change::Velocity { linear, angular } = c {
            f3(&mut h, linear);
            f3(&mut h, angular);
        }
    }
    fx.pushes.len().hash(&mut h);
    for p in &fx.pushes {
        p.object.hash(&mut h);
        f3(&mut h, &p.impulse);
        p.at.is_some().hash(&mut h);
        if let Some(at) = p.at {
            format!("{at:?}").hash(&mut h);
        }
    }
    fx.throws.len().hash(&mut h);
    for t in &fx.throws {
        t.object.hash(&mut h);
        f3(&mut h, &t.linear);
        f3(&mut h, &t.angular);
    }
    fx.grabs.hash(&mut h);
    fx.written.hash(&mut h);
    h.finish()
}

/// A hash of anything printable: the observer's outcome and state hashes (local, never agreed).
pub fn hash_of(v: &dyn std::fmt::Debug) -> u64 {
    let mut h = DefaultHasher::new();
    format!("{v:?}").hash(&mut h);
    h.finish()
}

/// Red controls for the observer's own tests: each switches off one of the reach's rules, and the check must then
/// find escapes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Red {
    #[default]
    None,
    /// Changed entries seed nothing.
    NoSeeds,
    /// The reach never grows past its seeds.
    NoGrowth,
    /// Under [`Growth::Boxes`], the box test is off: the reach grows over the replaced history's couplings only.
    NoBoxes,
    /// H2's outcome comparison is off: an entry seeds only when it is new or gone, not when it applies in both
    /// histories with a different outcome or touches.
    NoOutcomes,
    /// L2's script rules are off: no script joins anything to the reach or makes the replay full.
    NoScripts,
}

/// L2's rule for scripts at frame `f`, to a fixed point: each script whose touched or read objects meet the reach (an
/// object joined at or before `f`) brings its touched objects in at `f`; its reads never join themselves. Returns how
/// many objects joined.
fn script_closure(reach: &mut Reach<ObjectId>, f: Frame, scripts: &[&ScriptTouch]) -> u64 {
    let mut joined = 0;
    loop {
        let before = reach.len();
        for t in scripts {
            if t.touched.iter().chain(&t.reads).any(|b| reach.joined_at(b).is_some_and(|j| j <= f)) {
                reach.seed(f, t.touched.iter().copied());
            }
        }
        let now = (reach.len() - before) as u64;
        if now == 0 {
            return joined;
        }
        joined += now;
    }
}

/// Where the re-step's side of growth comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Growth {
    /// The full replay's own couplings: exact, but only a full replay has them.
    #[default]
    Pairs,
    /// Reached bodies' boxes against the replaced history's island boxes: what a group replay can compute.
    Boxes,
}

/// Why a closed replay's shadow group replay didn't run: what the scratch world doesn't model yet, or a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShadowSkip {
    /// An entry changed the world model's bodies (a reconcile), which the scratch doesn't replay.
    Changed,
    /// A script ran.
    Scripted,
    /// No image of the restored frame, or a re-stepped frame without a record.
    NoRecord,
    /// The scratch world refused something: the step that did.
    Failed(&'static str),
}

/// The replica's settings the shadow steps with.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShadowSetup {
    pub config: PhysicsConfig,
    pub dt: f32,
    pub origin: Pos,
    pub rate: pe_seams::SimRate,
}

/// One entry's effect on the physics, in the order the step applied it: what the shadow re-applies.
#[derive(Clone, Debug)]
pub(crate) enum ShadowOp {
    /// An entry's or a logic stage's body changes, with the rows the reconcile read: the shadow reconciles the group's.
    Reconcile(Arc<ShadowReconcile>),
    Push(PushFx),
    Throw(ThrowFx),
}

/// What the step read from the world model to move the players and drive the hands (step 3a of the L4 build): the
/// shadow drives the group's hands, grab joints and players from it as the step did. The rows are the full replay's,
/// so in a replay whose group matches they are what the group's own rows would be.
#[derive(Clone, Debug)]
pub(crate) struct ShadowScene {
    /// Before the players' move: the player rows, the hands (for the mover's own-hand rule) and the respawn point.
    pub players: Vec<PlayerRow>,
    pub hands_before: Vec<HandRow>,
    pub respawn: Option<Pos>,
    /// The player bodies that were a guess then.
    pub guesses: Vec<ObjectId>,
    /// After it: the hands `hands::sync` drove, and the rest of what it read.
    pub hands: Vec<HandRow>,
    pub inputs: SyncInputs,
}

/// One reconcile as the full replay ran it: the changes in order, and each changed object's body row as it read it.
#[derive(Clone, Debug)]
pub(crate) struct ShadowReconcile {
    pub changed: Vec<(ObjectId, crate::world::Change)>,
    pub rows: crate::bodies::RecordedRows,
}

/// A re-stepped frame as the shadow needs it.
#[derive(Clone, Debug, Default)]
pub(crate) struct ShadowFrame {
    pub ops: Vec<ShadowOp>,
    /// After the physics step: the post-physics logic stage's reconciles.
    pub post: Vec<ShadowOp>,
    pub scene: Option<ShadowScene>,
    /// What in the frame the scratch doesn't model.
    pub skip: Option<ShadowSkip>,
}

/// The totals over every replay the observer closed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReachStats {
    /// Replays closed: a rollback (or a rollback inside a running replay, counted once) through to catching up.
    pub replays: u64,
    /// Awake bodies summed over every re-stepped frame: what the full replay re-stepped.
    pub restepped_body_frames: u64,
    /// Of those, the bodies in the reach: what replaying only the reach would re-step.
    pub reached_body_frames: u64,
    /// The same under L2's fallback: once the reach passes half the awake bodies, or a full-replay rule applies, the
    /// rest of that replay counts whole.
    pub fallback_body_frames: u64,
    /// Replays that fell back, by their first reason.
    pub full: BTreeMap<FullBecause, u64>,
    /// Bodies the reach took from changed entries, and bodies it grew to.
    pub seeded: u64,
    pub grown: u64,
    /// Under [`Growth::Boxes`]: island joins the box test made (an island counts once per frame it joined in).
    pub box_joins: u64,
    /// Objects L2's script rule joined (a script whose touched or read objects met the reach: its touched join).
    pub script_joins: u64,
    /// The largest reach of one replay, in bodies.
    pub largest_reach: usize,
    /// The check: re-stepped body-frames outside the reach compared with the replaced history, and those that differed.
    pub checked_body_frames: u64,
    pub escapes: u64,
    /// The first escapes, for a failing test: frame, body.
    pub first_escapes: Vec<(Frame, ObjectId)>,
    /// The first bodies growth took, for a failing test: frame, body, and where the coupling came from (`replaced`:
    /// the replaced history's couplings; `boxes`: the box test; `restep`: the re-step's own, where no box record
    /// was held).
    pub first_growth: Vec<(Frame, ObjectId, &'static str)>,
    /// For each `replaced` join, the replaced history's couplings of that body at that frame.
    pub first_growth_pairs: Vec<String>,
    /// Re-stepped frames under box growth with no box record of the replaced history (each counted, not only the
    /// replay's first fallback reason).
    pub no_box_record_frames: u64,
    /// The shadow group replay: replays it ran, the bodies in their groups, the group body-frames it compared with the
    /// full replay and those that differed, the first of them (frame, body), and the replays it skipped, by reason.
    pub shadow_replays: u64,
    pub shadow_group_bodies: u64,
    pub shadow_body_frames: u64,
    pub shadow_mismatches: u64,
    pub first_mismatches: Vec<(Frame, ObjectId)>,
    pub shadow_skipped: BTreeMap<ShadowSkip, u64>,
    /// Hand body-frames and player body-frames the shadows drove in their scratch worlds (step 3a).
    pub shadow_hand_frames: u64,
    pub shadow_player_frames: u64,
    /// The graft check: shadows whose group, written into the world the replaced history ended with, gave the full
    /// replay's world at that frame by the id-free digest (`PhysicsWorld::id_free_parts`), and those that didn't, with
    /// the first differing parts' keys.
    pub graft_checks: u64,
    pub graft_mismatches: u64,
    pub first_graft_differences: Vec<String>,
}

impl ReachStats {
    /// The share of re-stepped body-frames the reach would not re-step: G1's reach fraction, exact (no fallback).
    pub fn saved_fraction(&self) -> f64 {
        if self.restepped_body_frames == 0 {
            return 0.0;
        }
        1.0 - self.reached_body_frames as f64 / self.restepped_body_frames as f64
    }
}

/// One live step, as the replica hands it over.
pub(crate) struct Step {
    pub frame: Frame,
    /// Re-stepping a frame the live history had stepped before.
    pub resimulated: bool,
    pub entries: Vec<Seen>,
    pub began: Vec<Pair<ObjectId>>,
    pub ended: Vec<Pair<ObjectId>>,
    pub reads: Vec<Pair<ObjectId>>,
    /// The physics' active couplings after the step, when a pair both began and ended in it (its end state is then
    /// not known from the events alone).
    pub active_after: Option<Vec<Pair<ObjectId>>>,
    /// The bodies awake before the step, hands left out: what it stepped.
    pub awake: Vec<ObjectId>,
    /// What each script that ran in the frame's two logic stages touched and read (logic.md 3.5a), in run order.
    pub scripts: Vec<ScriptTouch>,
    /// The check: every body's state hash after the step.
    pub states: Option<BTreeMap<ObjectId, u64>>,
    /// Under [`Growth::Boxes`]: every non-static body's box over the step (before it, after it, and a player's move
    /// area), and the islands after the step.
    pub boxes: Option<StepBoxes>,
    /// For the shadow: the step's physics effects, hand and player rows, and what in it the scratch doesn't model.
    pub shadow: ShadowFrame,
    /// The full replay's world after this step, by its id-free parts, when the observer asked
    /// ([`Observer::wants_world_at`]).
    pub world_parts: Option<Vec<(Vec<u8>, String)>>,
}

/// Every non-static body's box over a step, and the islands after it.
pub(crate) type StepBoxes = (BTreeMap<ObjectId, Bounds>, Vec<Vec<ObjectId>>);

/// One island of a live frame, for the box test: its bodies, and the union of their boxes over the step.
#[derive(Clone, Debug)]
struct IslandBox {
    members: Vec<ObjectId>,
    bounds: Bounds,
}

fn island_boxes(boxes: &BTreeMap<ObjectId, Bounds>, islands: &[Vec<ObjectId>]) -> Vec<IslandBox> {
    islands
        .iter()
        .filter_map(|members| {
            let bounds = members.iter().filter_map(|m| boxes.get(m)).copied().reduce(Bounds::union)?;
            Some(IslandBox { members: members.clone(), bounds })
        })
        .collect()
}

/// The box test at `f` (gap G-a): every island of the replaced history at `f` with a body outside the reach, whose
/// box meets a reached body's box in the re-step, joins at `f`; repeated until no island joins, since a joined body may
/// meet another island. Returns the bodies that joined and the islands that did.
fn grow_by_boxes(
    reach: &mut Reach<ObjectId>,
    f: Frame,
    live: &BTreeSet<Pair<ObjectId>>,
    restep: &BTreeMap<ObjectId, Bounds>,
    islands: &[IslandBox],
) -> (u64, u64) {
    let (mut bodies, mut joins) = (0u64, 0u64);
    loop {
        let reached: Vec<(ObjectId, Bounds)> =
            restep.iter().filter(|(b, _)| reach.joined_at(b).is_some_and(|j| j <= f)).map(|(&b, &x)| (b, x)).collect();
        let mut pairs = Vec::new();
        for i in islands {
            if i.members.iter().all(|m| reach.contains(m)) {
                continue;
            }
            if let Some(&(r, _)) = reached.iter().find(|(_, x)| x.overlaps(&i.bounds)) {
                // Couple the reached body to every member: growth then takes the whole island at f.
                pairs.extend(i.members.iter().map(|&m| ordered(r, m)));
                joins += 1;
            }
        }
        if pairs.is_empty() {
            return (bodies, joins);
        }
        let joined = reach.grow(f, live, &pairs).len() as u64;
        bodies += joined;
        if joined == 0 {
            return (bodies, joins);
        }
    }
}

/// The history a replay replaces, as it was when the replay began.
struct Replaced {
    log: CouplingLog<ObjectId>,
    entries: EntryLog<EntryRef, u64, ObjectId>,
    states: BTreeMap<Frame, BTreeMap<ObjectId, u64>>,
    scripts: BTreeMap<Frame, Vec<ScriptTouch>>,
    islands: BTreeMap<Frame, Vec<IslandBox>>,
}

/// A replay under way.
struct Open {
    until: Frame,
    old: Replaced,
    reach: Reach<ObjectId>,
    full: Option<FullBecause>,
    restepped: u64,
    reached: u64,
    fallback: u64,
    seeded: u64,
    grown: u64,
    box_joins: u64,
    script_joins: u64,
    checked: u64,
    escapes: u64,
    first_escapes: Vec<(Frame, ObjectId)>,
    first_growth: Vec<(Frame, ObjectId, &'static str)>,
    first_growth_pairs: Vec<String>,
    no_box_record_frames: u64,
    /// The shadow's start: the lowest restored frame and the physics there, as a transfer (an image is bound to its
    /// world's geometry registry, so a scratch world can't restore one); and each re-stepped frame's record.
    start: Option<(Frame, Arc<Transfer>)>,
    ops: BTreeMap<Frame, ShadowFrame>,
    /// For the graft check: the world the replaced history ended with, at the frame it had reached, saved before the
    /// first rollback restored; and the full replay's world at `until` by its id-free parts.
    replaced_end: Option<(Frame, Arc<Transfer>)>,
    full_end: Option<Vec<(Vec<u8>, String)>>,
}

/// The replica's side of the probe.
pub(crate) struct Observer {
    shared: ReachProbe,
    check: bool,
    /// The live history.
    log: CouplingLog<ObjectId>,
    entries: EntryLog<EntryRef, u64, ObjectId>,
    states: BTreeMap<Frame, BTreeMap<ObjectId, u64>>,
    scripts: BTreeMap<Frame, Vec<ScriptTouch>>,
    /// Under [`Growth::Boxes`], the live history's island boxes by frame.
    islands: BTreeMap<Frame, Vec<IslandBox>>,
    /// The physics' couplings as the live steps leave them (for the re-step's side of growth).
    active: BTreeSet<Pair<ObjectId>>,
    open: Option<Open>,
    red: Red,
    growth: Growth,
    shadow: Option<ShadowSetup>,
}

fn ordered(a: ObjectId, b: ObjectId) -> Pair<ObjectId> {
    if a <= b { (a, b) } else { (b, a) }
}

impl Observer {
    /// From the replica's next frame `k`, with the physics' couplings now.
    pub(crate) fn new(shared: ReachProbe, check: bool, k: Frame, active: Vec<Pair<ObjectId>>) -> Observer {
        Observer {
            shared,
            check,
            log: CouplingLog::starting(k, active.iter().copied()),
            entries: EntryLog::default(),
            states: BTreeMap::new(),
            scripts: BTreeMap::new(),
            islands: BTreeMap::new(),
            active: active.into_iter().map(|(a, b)| ordered(a, b)).collect(),
            open: None,
            red: Red::None,
            growth: Growth::Pairs,
            shadow: None,
        }
    }

    /// Run the shadow group replay at each close, stepping with `setup`.
    pub(crate) fn set_shadow(&mut self, setup: ShadowSetup) {
        self.shadow = Some(setup);
    }

    /// Whether a rollback should hand the shadow its start ([`Self::rolled_back`]).
    pub(crate) fn shadowing(&self) -> bool {
        self.shadow.is_some()
    }

    /// Whether a rollback now would open a replay (none is running), so the shadow's graft check wants the world the
    /// live history ends with, before it is restored.
    pub(crate) fn wants_replaced_end(&self) -> bool {
        self.shadow.is_some() && self.open.is_none()
    }

    /// Whether the step of frame `f` closes the running replay, so the graft check wants the full replay's world
    /// after it ([`Step::world_parts`]).
    pub(crate) fn wants_world_at(&self, f: Frame) -> bool {
        self.shadow.is_some() && self.open.as_ref().is_some_and(|o| Frame(f.0 + 1) == o.until)
    }

    pub(crate) fn set_red(&mut self, red: Red) {
        self.red = red;
    }

    pub(crate) fn set_growth(&mut self, growth: Growth) {
        self.growth = growth;
    }

    /// Whether the replica hands over boxes with each step.
    pub(crate) fn wants_boxes(&self) -> bool {
        self.growth == Growth::Boxes
    }

    pub(crate) fn check(&self) -> bool {
        self.check
    }

    /// A preview wrote `ids`, by no entry: the running replay, if any, takes them as seeds from `f` on.
    pub(crate) fn previewed(&mut self, f: Frame, ids: impl IntoIterator<Item = ObjectId>) {
        if self.red != Red::NoSeeds
            && let Some(o) = self.open.as_mut()
        {
            let before = o.reach.len();
            o.reach.seed(f, ids);
            o.seeded += (o.reach.len() - before) as u64;
        }
    }

    /// A live step.
    pub(crate) fn stepped(&mut self, mut s: Step) {
        let f = s.frame;
        // The re-step's couplings during this frame, then its active set after it.
        let mut during = self.active.clone();
        during.extend(s.began.iter().map(|&(a, b)| ordered(a, b)));
        during.extend(s.reads.iter().map(|&(a, b)| ordered(a, b)));
        match &s.active_after {
            Some(now) => self.active = now.iter().map(|&(a, b)| ordered(a, b)).collect(),
            None => {
                for p in &s.ended {
                    self.active.remove(&ordered(p.0, p.1));
                }
                self.active.extend(s.began.iter().map(|&(a, b)| ordered(a, b)));
            }
        }
        let mut close = false;
        if let Some(o) = self.open.as_mut().filter(|o| s.resimulated && f < o.until) {
            // Seeds: both versions of every entry that is new, gone or changed at f (H1, H2).
            let mut seeds = match self.red {
                Red::NoOutcomes => o.old.entries.new_or_gone_touches(f, &s.entries),
                _ => o.old.entries.changed_touches(f, &s.entries),
            };
            if self.red == Red::NoSeeds {
                seeds.clear();
            }
            let before = o.reach.len();
            o.reach.seed(f, seeds);
            o.seeded += (o.reach.len() - before) as u64;
            // L2's script rules (logic.md 3.5a), over both histories' scripts at f (H1): a script that may read any
            // object and touched something makes the replay full; any other script whose touched or read objects meet
            // the reach brings its touched objects in.
            let old_scripts = o.old.scripts.get(&f).cloned().unwrap_or_default();
            let scripts: Vec<&ScriptTouch> = s.scripts.iter().chain(&old_scripts).collect();
            if self.red != Red::NoScripts {
                if o.full.is_none() && scripts.iter().any(|t| t.reads_other && !t.touched.is_empty()) {
                    o.full = Some(FullBecause::ReadsOther);
                }
                o.script_joins += script_closure(&mut o.reach, f, &scripts);
            }
            // A frame below the replaced history's record can't be seeded or grown from it: full, never a silent miss.
            if f < o.old.log.start() {
                o.full.get_or_insert(FullBecause::NoRecord);
            }
            // Growth over both histories' couplings during f.
            let live = o.old.log.during(f);
            let before: BTreeSet<ObjectId> = o.reach.bodies().map(|(b, _)| b).collect();
            match (self.red, self.growth) {
                (Red::NoGrowth, _) => {}
                (_, Growth::Pairs) => o.grown += o.reach.grow(f, &live, &during).len() as u64,
                (red, Growth::Boxes) => {
                    let from_old = o.reach.grow(f, &live, &[]);
                    o.grown += from_old.len() as u64;
                    for b in from_old {
                        if o.first_growth.len() < 16 {
                            o.first_growth.push((f, b, "replaced"));
                            // The coupling that took it, for a failing test.
                            let by: Vec<Pair<ObjectId>> =
                                live.iter().filter(|p| p.0 == b || p.1 == b).copied().collect();
                            o.first_growth_pairs.push(format!("{f:?} {b:?} by {by:?}"));
                        }
                    }
                    match (&s.boxes, o.old.islands.get(&f)) {
                        (Some((restep, _)), Some(old)) => {
                            if red != Red::NoBoxes {
                                let (bodies, joins) = grow_by_boxes(&mut o.reach, f, &live, restep, old);
                                o.grown += bodies;
                                o.box_joins += joins;
                                let now: Vec<ObjectId> =
                                    o.reach.bodies().map(|(b, _)| b).filter(|b| !before.contains(b)).collect();
                                for b in now {
                                    if o.first_growth.len() < 16 && !o.first_growth.iter().any(|g| g.1 == b) {
                                        o.first_growth.push((f, b, "boxes"));
                                    }
                                }
                            }
                        }
                        _ => {
                            // No record to test against: a group replay would go full here. The full replay's own
                            // couplings keep the reach (and the check) right.
                            o.full.get_or_insert(FullBecause::NoBoxRecord);
                            o.no_box_record_frames += 1;
                            let from_restep = o.reach.grow(f, &live, &during);
                            o.grown += from_restep.len() as u64;
                            for b in from_restep {
                                if o.first_growth.len() < 16 {
                                    o.first_growth.push((f, b, "restep"));
                                }
                            }
                        }
                    }
                }
            }
            if self.red != Red::NoScripts {
                loop {
                    let joined = script_closure(&mut o.reach, f, &scripts);
                    if joined == 0 {
                        break;
                    }
                    o.script_joins += joined;
                    let restep: Vec<Pair<ObjectId>> =
                        if self.growth == Growth::Pairs { during.iter().copied().collect() } else { Vec::new() };
                    o.grown += o.reach.grow(f, &live, &restep).len() as u64;
                }
            }
            let in_reach = |b: &ObjectId| o.reach.joined_at(b).is_some_and(|j| j <= f);
            let awake = s.awake.len() as u64;
            let reached = s.awake.iter().filter(|b| in_reach(b)).count() as u64;
            o.restepped += awake;
            o.reached += reached;
            o.fallback += if o.full.is_some() { awake } else { reached };
            if o.full.is_none() && reached * 2 > awake {
                o.full = Some(FullBecause::TooLarge);
            }
            if let (Some(new), Some(old)) = (&s.states, o.old.states.get(&f)) {
                for (b, h) in new {
                    if in_reach(b) {
                        continue;
                    }
                    o.checked += 1;
                    if old.get(b) != Some(h) {
                        o.escapes += 1;
                        if o.first_escapes.len() < 16 {
                            o.first_escapes.push((f, *b));
                        }
                    }
                }
            }
            o.ops.insert(f, std::mem::take(&mut s.shadow));
            close = Frame(f.0 + 1) >= o.until;
            if close {
                o.full_end = s.world_parts.clone();
            }
        }
        // The live history's record of f, replacing what a rollback dropped.
        self.log.record(f, &s.began, &s.ended);
        self.log.record_reads(f, &s.reads);
        self.entries.record(f, s.entries);
        if let Some(st) = s.states {
            self.states.insert(f, st);
        }
        match &s.boxes {
            Some((boxes, islands)) => {
                self.islands.insert(f, island_boxes(boxes, islands));
            }
            None => {
                self.islands.remove(&f);
            }
        }
        if s.scripts.is_empty() {
            self.scripts.remove(&f);
        } else {
            self.scripts.insert(f, std::mem::take(&mut s.scripts));
        }
        if close {
            self.close();
        }
    }

    /// A rollback restored frame `k` (the live history from `k` on is being replaced), while the live history had
    /// reached `reached`. `active` is the physics' couplings after the restore. A rollback inside a running replay
    /// continues it: the history it compares with stays the one the replay began by replacing, its reach stays (what
    /// differed then may differ still), and it now re-steps from the lower frame.
    /// `start` is the physics restored, as a transfer, for the shadow ([`Self::shadowing`]); `replaced_end` the world
    /// before the restore and the frame it was at, for the graft check ([`Self::wants_replaced_end`]).
    pub(crate) fn rolled_back(
        &mut self,
        k: Frame,
        reached: Frame,
        active: Vec<Pair<ObjectId>>,
        start: Option<Arc<Transfer>>,
        replaced_end: Option<(Frame, Arc<Transfer>)>,
    ) {
        let open = match self.open.take() {
            Some(mut o) => {
                o.until = o.until.max(reached);
                // The shadow starts from the lowest restored frame; what it recorded from `k` on is stepped again.
                let _ = o.ops.split_off(&k);
                if o.start.as_ref().is_none_or(|(s, _)| k < *s) {
                    o.start = start.map(|i| (k, i));
                }
                o
            }
            None => Open {
                until: reached,
                old: Replaced {
                    log: self.log.clone(),
                    entries: self.entries.clone(),
                    states: self.states.clone(),
                    scripts: self.scripts.clone(),
                    islands: self.islands.clone(),
                },
                reach: Reach::default(),
                full: None,
                restepped: 0,
                reached: 0,
                fallback: 0,
                seeded: 0,
                grown: 0,
                box_joins: 0,
                script_joins: 0,
                checked: 0,
                escapes: 0,
                first_escapes: Vec::new(),
                first_growth: Vec::new(),
                first_growth_pairs: Vec::new(),
                no_box_record_frames: 0,
                start: start.map(|i| (k, i)),
                ops: BTreeMap::new(),
                replaced_end,
                full_end: None,
            },
        };
        self.open = Some(open);
        self.restarted(k, active);
    }

    /// The physics was restored at frame `k` without the live history changing (a scratch re-step's end), or as part
    /// of a rollback: its coupling log starts over from the world as it is.
    pub(crate) fn restarted(&mut self, k: Frame, active: Vec<Pair<ObjectId>>) {
        self.active = active.iter().map(|&(a, b)| ordered(a, b)).collect();
        self.log.reset_before(k, active);
        self.entries.truncate_from(k);
        let _ = self.states.split_off(&k);
        let _ = self.scripts.split_off(&k);
        let _ = self.islands.split_off(&k);
    }

    /// An import replaced the whole state at `k`: the history is gone, and an open replay ends unclosed.
    pub(crate) fn imported(&mut self, k: Frame, active: Vec<Pair<ObjectId>>) {
        self.open = None;
        self.log = CouplingLog::starting(k, active.iter().copied());
        self.entries = EntryLog::default();
        self.states.clear();
        self.scripts.clear();
        self.islands.clear();
        self.active = active.into_iter().map(|(a, b)| ordered(a, b)).collect();
    }

    /// The state a rollback just restored at `k`, under the check (`None` without it). A restore needn't be the
    /// replaced history's own state at `k`: the floor's keyframe is its final cut's snapshot (`move_floor`), and
    /// `Cv`'s is its held one, and either lacks what the live history stepped that the cut left out (a late player's
    /// own entries, stamped below the cut). Every body whose restored state differs from the replaced history's at `k`
    /// is seeded at `k`. With no record of the replaced history at `k`, the replay is full (`NoRecord`).
    pub(crate) fn restored(&mut self, k: Frame, states: Option<BTreeMap<ObjectId, u64>>) {
        let Some(now) = states else { return };
        let Some(o) = self.open.as_mut() else { return };
        let Some(then) = k.0.checked_sub(1).and_then(|f| o.old.states.get(&Frame(f))) else {
            if k.0 > 0 {
                o.full.get_or_insert(FullBecause::NoRecord);
            }
            return;
        };
        let differ: Vec<ObjectId> = now
            .iter()
            .filter(|(b, h)| then.get(b) != Some(h))
            .map(|(b, _)| *b)
            .chain(then.keys().filter(|b| !now.contains_key(b)).copied())
            .collect();
        let before = o.reach.len();
        o.reach.seed(k, differ);
        o.seeded += (o.reach.len() - before) as u64;
    }

    /// The replica is back where it had been: an open replay closes.
    pub(crate) fn caught_up(&mut self) {
        self.close();
    }

    /// Nothing below `floor` is re-stepped again.
    pub(crate) fn trim(&mut self, floor: Frame) {
        if floor.0 > 0 && self.open.is_none() {
            self.log.trim_to(Frame(floor.0 - 1));
        }
        self.entries.trim_below(floor);
        // The state just below `floor` too: a restore at `floor` is compared with it (`restored`).
        self.states = self.states.split_off(&Frame(floor.0.saturating_sub(1)));
        self.scripts = self.scripts.split_off(&floor);
        self.islands = self.islands.split_off(&floor);
    }

    fn close(&mut self) {
        let Some(o) = self.open.take() else { return };
        let shadow = self.shadow.map(|setup| shadow_replay(&setup, &o, &self.states));
        let mut t = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match shadow {
            None => {}
            Some(Err(why)) => *t.shadow_skipped.entry(why).or_default() += 1,
            Some(Ok(out)) => {
                t.shadow_replays += 1;
                t.shadow_group_bodies += out.group as u64;
                t.shadow_body_frames += out.compared;
                t.shadow_mismatches += out.mismatches;
                t.shadow_hand_frames += out.hand_frames;
                t.shadow_player_frames += out.player_frames;
                let room = 16usize.saturating_sub(t.first_mismatches.len());
                t.first_mismatches.extend(out.first.into_iter().take(room));
                if let Some(differences) = out.graft {
                    t.graft_checks += 1;
                    if !differences.is_empty() {
                        t.graft_mismatches += 1;
                        let room = 16usize.saturating_sub(t.first_graft_differences.len());
                        t.first_graft_differences.extend(differences.into_iter().take(room));
                    }
                }
            }
        }
        t.replays += 1;
        t.restepped_body_frames += o.restepped;
        t.reached_body_frames += o.reached;
        t.fallback_body_frames += o.fallback;
        if let Some(why) = o.full {
            *t.full.entry(why).or_default() += 1;
        }
        t.seeded += o.seeded;
        t.grown += o.grown;
        t.box_joins += o.box_joins;
        t.script_joins += o.script_joins;
        t.largest_reach = t.largest_reach.max(o.reach.len());
        t.checked_body_frames += o.checked;
        t.escapes += o.escapes;
        let room = 16usize.saturating_sub(t.first_escapes.len());
        t.first_escapes.extend(o.first_escapes.into_iter().take(room));
        let room = 16usize.saturating_sub(t.first_growth.len());
        t.first_growth.extend(o.first_growth.into_iter().take(room));
        t.first_growth_pairs.extend(o.first_growth_pairs.into_iter().take(room));
        t.no_box_record_frames += o.no_box_record_frames;
    }
}

/// One shadow group replay's result.
struct ShadowOut {
    group: usize,
    compared: u64,
    mismatches: u64,
    hand_frames: u64,
    player_frames: u64,
    first: Vec<(Frame, ObjectId)>,
    /// The graft check's differing parts (empty: the graft equals the full replay), or `None` when it couldn't run.
    graft: Option<Vec<String>>,
}

/// A recorded reconcile on the scratch world, for the objects the shadow tracks: the rest are the live history's.
fn shadow_reconcile(
    w: &mut PhysicsWorld,
    setup: &ShadowSetup,
    tracked: &BTreeSet<ObjectId>,
    r: &ShadowReconcile,
) -> Result<(), ShadowSkip> {
    let changed: Vec<(ObjectId, crate::world::Change)> =
        r.changed.iter().filter(|(id, _)| tracked.contains(id)).copied().collect();
    let done = crate::bodies::reconcile(&r.rows, w, setup.origin, &changed);
    if done.faults > 0 || !done.absent.is_empty() {
        return Err(ShadowSkip::Failed("reconcile"));
    }
    Ok(())
}

/// The shadow group replay of a closed replay `o`, against the full replay's states `states` (the live history's, now
/// the replay's): see the module's notes.
fn shadow_replay(
    setup: &ShadowSetup,
    o: &Open,
    states: &BTreeMap<Frame, BTreeMap<ObjectId, u64>>,
) -> Result<ShadowOut, ShadowSkip> {
    if matches!(o.full, Some(FullBecause::ReadsOther)) {
        return Err(ShadowSkip::Scripted);
    }
    let Some((k, start)) = &o.start else { return Err(ShadowSkip::NoRecord) };
    if let Some(why) = o.ops.values().find_map(|r| r.skip) {
        return Err(why);
    }
    let failed = |at: &'static str| move |_| ShadowSkip::Failed(at);
    let mut w = PhysicsWorld::from_transfer(setup.config, start, &start.check_hash()).map_err(failed("start"))?;
    w.set_canonical_rules(true);
    let reach: Vec<ObjectId> = o.reach.bodies().map(|(b, _)| b).filter(|b| w.has_body(*b)).collect();
    let members = if reach.is_empty() { Vec::new() } else { w.group_of(&reach, false).map_err(failed("group"))?.0 };
    let keep: BTreeSet<ObjectId> = members.iter().copied().collect();
    let others: Vec<ObjectId> = w.body_boxes().into_keys().filter(|b| !keep.contains(b)).collect();
    for b in others {
        w.remove_body(b).map_err(failed("remove"))?;
    }
    // The bodies the scratch drives and compares: the group at the restored frame, and any body the reach took that
    // wasn't there then (a hand or player made during the replay). The scene's hands and players outside them are
    // left out, as `players::sync` and `hands::sync_recorded` would otherwise make them.
    let mut tracked = keep.clone();
    tracked.extend(o.reach.bodies().map(|(b, _)| b));
    let mut out = ShadowOut {
        group: members.len(),
        compared: 0,
        mismatches: 0,
        hand_frames: 0,
        player_frames: 0,
        first: Vec::new(),
        graft: None,
    };
    for f in k.0..o.until.0 {
        let f = Frame(f);
        let Some(record) = o.ops.get(&f) else { return Err(ShadowSkip::NoRecord) };
        for op in &record.ops {
            match op {
                ShadowOp::Reconcile(r) => shadow_reconcile(&mut w, setup, &tracked, r)?,
                ShadowOp::Push(p) => crate::bodies::push(&mut w, setup.origin, p).map_err(failed("push"))?,
                ShadowOp::Throw(t) => {
                    crate::hands::throw(&mut w, t, setup.dt).map_err(failed("throw"))?;
                }
            }
        }
        let mut holds = crate::hands::Holds::default();
        if let Some(scene) = &record.scene {
            let players: Vec<PlayerRow> = scene.players.iter().filter(|p| tracked.contains(&p.body)).copied().collect();
            if crate::players::sync(&mut w, &players, setup.origin, !scene.inputs.owners.is_empty()) > 0 {
                return Err(ShadowSkip::Failed("players"));
            }
            let back = crate::players::Back { to: &|| scene.respawn, guesses: &scene.guesses };
            let (claims, before) = (&scene.inputs.claims, &scene.hands_before);
            // The grounds go to the world model's claim rule, which the shadow doesn't run: a grab it changes shows
            // as a changed outcome in the full replay.
            let moved = crate::players::move_all(&mut w, &players, before, claims, setup.origin, setup.dt, &back);
            if moved.faults > 0 {
                return Err(ShadowSkip::Failed("move"));
            }
            out.player_frames += players.len() as u64;
            let hands: Vec<HandRow> = scene.hands.iter().filter(|h| tracked.contains(&h.hand)).copied().collect();
            let (faults, r) = crate::hands::sync_recorded(&scene.inputs, &mut w, &hands, setup.origin, setup.rate, f);
            if faults > 0 {
                return Err(ShadowSkip::Failed("hands"));
            }
            out.hand_frames += hands.iter().filter(|h| w.has_body(h.hand)).count() as u64;
            holds = r;
        }
        w.set_canonical_keys();
        holds.step(&mut w, setup.dt).map_err(failed("step"))?;
        for op in &record.post {
            if let ShadowOp::Reconcile(r) = op {
                shadow_reconcile(&mut w, setup, &tracked, r)?;
            }
        }
        let Some(full) = states.get(&f) else { return Err(ShadowSkip::NoRecord) };
        for &m in &tracked {
            let mine = w.has_body(m).then(|| hash_of(&(w.pose(m).ok(), w.velocity(m).ok())));
            if mine.is_none() && !full.contains_key(&m) {
                continue;
            }
            out.compared += 1;
            if full.get(&m) != mine.as_ref() {
                out.mismatches += 1;
                if out.first.len() < 16 {
                    out.first.push((f, m));
                }
            }
        }
    }
    // The graft: the group as the scratch left it, written into the world the replaced history ended with, against the
    // full replay's world at the same frame.
    if let (Some((at, end)), Some(full)) = (&o.replaced_end, &o.full_end)
        && *at == o.until
    {
        let mut g = PhysicsWorld::from_transfer(setup.config, end, &end.check_hash()).map_err(failed("graft"))?;
        g.set_canonical_rules(true);
        let now: Vec<ObjectId> = w.body_boxes().into_keys().collect();
        let group = w.save_group(&now).map_err(failed("save group"))?;
        let present: Vec<ObjectId> = tracked.iter().copied().filter(|m| g.has_body(*m)).collect();
        g.remove_group(&present).map_err(failed("remove group"))?;
        g.insert_group(&group).map_err(failed("insert group"))?;
        // Each differing part with both values, the graft's first, for a failing test.
        let mine = g.id_free_parts();
        let keys = pe_physics::id_free_differences(&mine, full, 16);
        let value = |parts: &[(Vec<u8>, String)], k: &str| -> Vec<char> {
            let v = parts.iter().find(|(key, _)| key.as_slice() == k.as_bytes()).map_or("-", |(_, v)| v.as_str());
            v.chars().collect()
        };
        // Where the two values first differ, and 300 characters of each from a little before it.
        let shown = |k: &String| {
            let (g, f) = (value(&mine, k), value(full, k));
            let at = g.iter().zip(&f).take_while(|(a, b)| a == b).count().saturating_sub(40);
            let cut = |v: &[char]| v.iter().skip(at).take(300).collect::<String>();
            format!("{k} from char {at}: graft {} | full {}", cut(&g), cut(&f))
        };
        out.graft = Some(keys.iter().map(shown).collect());
    }
    Ok(out)
}
