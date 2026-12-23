//! What this machine's replays cost (the re-solve cost recommendation's E1, for the 11-27 friend test; @coordinator-opus): counters and timers a driver reads after a run, nothing else. A replica measures them only when its
//! driver attaches a probe ([`crate::ReplicaImpl::with_cost_probe`]); without one its steps time nothing. They are
//! this machine's own, taken with its clock: never in a root, a vote, a view or any agreed state, so attaching a probe
//! changes no outcome.
//!
//! A *replay* is one rewind: a rollback for a changed frame (the agreement's change report, or a script commit's
//! replay), and the re-steps after it until the replica is back where it had been, or the next rewind. For each
//! replay it takes:
//! 1. the time spent taking the agreed-state root in its re-stepped grid frames, and over the run the part of every
//!    root's time whose root was later taken again at the same frame (discarded: a rewind replaced it);
//! 2. the time in the per-step bookkeeping that scans every body: the awake set before and after the physics step,
//!    the write-back of the moved poses, and the grab joints' keys over every physical object;
//! 3. the frames re-stepped before the changed frame: from the keyframe restored up to the changed frame (the
//!    keyframe spacing's share), never below the floor;
//! 4. whether the physics read anything new: a digest of what a step's physics reads (each hand's physical state and,
//!    for a physical hand, its row; the claims; each player's move input; each entry's physics effects), compared with
//!    the replaced history's at each re-stepped frame. A replay that found every frame's digest equal was caused by
//!    entries the physics never reads: an open hand with no body, a head's rotation or height. A scripted world's
//!    replays always count as read (its logic stages are not in the digest). A probe made with [`probe_times`] leaves
//!    this part out: writing down everything the physics reads took 2 to 8 % of a replay's time in the crowd test of
//!    2026-12-22 (about 30 us a step with four players). The other parts read the clock a few dozen times a step, about
//!    a microsecond by count [I].
//!
//! And the rest of the split, so the parts add up to the replay's time (the E1 harness's split; @iter-bench, spec
//! diverge-eng/resolve-e1-harness-spec.md): the restore (the rollback itself: the keyframe's load and the history
//! truncated after it), each re-step's whole time, and within it the physics step and the keyframes saved. "Other" is
//! the re-step's time less every timed part: entries, the movers, the hand sync less its grab keys, logic, hits and
//! the world model's frame end. The digest of (4) is the probe's own cost, timed apart, so it can be taken off.
//!
//! The re-step's other stages are timed too ([`Stages`]: entries applied, logic, movers, the hand sync less its grab
//! keys, hits, the frame's end, and the bodies' motion rows at a cut that takes no root), and every root's parts: the
//! physics rows and transfer, the write into the world model with its tree cache, and the hash. A probe made with [`probe_bodies`] also compares every body's digest after each
//! re-stepped frame with the replaced history's (work a replay redid with the same result: an opportunity, not a
//! saving, since a body can hit something and come back to the same state), and records the keyframe ring's physics
//! image bytes. That costs a digest of every body per step, counted as the probe's own.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pe_physics::{BodyDigest, ObjectId};
use pe_seams::Frame;

/// What a driver attaches, and reads: the totals one replica (or every replica given it) adds to.
pub type CostProbe = Arc<Mutex<ReplayCosts>>;

/// A new probe that measures the times and leaves out what the physics read (module docs, 4): what the game runs with.
pub fn probe_times() -> CostProbe {
    Arc::new(Mutex::new(ReplayCosts { times_only: true, ..ReplayCosts::default() }))
}

/// A new probe of all four parts.
pub fn probe() -> CostProbe {
    Arc::new(Mutex::new(ReplayCosts::default()))
}

/// A new probe that also compares bodies and records ring bytes (module docs), at the cost of a digest of every body
/// per step. It keeps every body's digest for every frame down to the floor, so it is for test-scale runs (the E1
/// harness), not a session at the body limits (@design-reviewer's nit on deb444ed).
pub fn probe_bodies() -> CostProbe {
    Arc::new(Mutex::new(ReplayCosts { track_bodies: true, ..ReplayCosts::default() }))
}

/// A step's stages beyond the timed parts, in nanoseconds (module docs); each less the timed parts inside it. The
/// root's parts are the step's own root's: rows, write, hash.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stages {
    pub entries: u64,
    pub logic: u64,
    pub movers: u64,
    pub hands: u64,
    pub hits: u64,
    pub end: u64,
    /// At a cut that takes no root: the rows of what scripts read of the bodies, for those that changed.
    pub motion: u64,
    pub root_rows: u64,
    pub root_write: u64,
    pub root_hash: u64,
}

/// Nanoseconds since `t`.
pub(crate) fn since(t: Instant) -> u64 {
    u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// A distribution of per-replay values: exact below 64, then 8 buckets an octave (a quantile within 12.5 % below).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Histogram {
    counts: Vec<u64>,
    n: u64,
}

impl Histogram {
    fn bucket(v: u64) -> usize {
        if v < 64 {
            return v as usize;
        }
        let octave = 63 - v.leading_zeros() as usize;
        let sub = ((v >> (octave - 3)) & 7) as usize;
        64 + (octave - 6) * 8 + sub
    }

    /// The lowest value in bucket `b`.
    fn low(b: usize) -> u64 {
        if b < 64 {
            return b as u64;
        }
        let (octave, sub) = ((b - 64) / 8 + 6, (b - 64) % 8);
        (8 + sub as u64) << (octave - 3)
    }

    pub fn add(&mut self, v: u64) {
        let b = Self::bucket(v);
        if self.counts.len() <= b {
            self.counts.resize(b + 1, 0);
        }
        self.counts[b] += 1;
        self.n += 1;
    }

    pub fn len(&self) -> u64 {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// The `q` quantile (0 to 1), as its bucket's lowest value; 0 when empty.
    pub fn quantile(&self, q: f64) -> u64 {
        if self.n == 0 {
            return 0;
        }
        let rank = ((q * self.n as f64).ceil() as u64).clamp(1, self.n);
        let mut seen = 0;
        for (b, c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                return Self::low(b);
            }
        }
        Self::low(self.counts.len() - 1)
    }
}

/// The run's totals and the per-replay distributions (module docs). Times are in nanoseconds; per-replay
/// distributions of times in microseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayCosts {
    /// Replays measured: rewinds for a changed frame.
    pub replays: u64,
    /// (1) Root time in re-stepped live frames, in first-time live frames, and for a set's root off the live history
    /// (`root_of_set`'s re-step: its grid steps' roots and the one at its frame). A set root that reuses a live root
    /// adds nothing.
    pub root_replayed_ns: u64,
    pub root_live_ns: u64,
    pub root_scratch_ns: u64,
    /// (1) Of the live roots' time, that of roots taken again later at the same frame.
    pub root_discarded_ns: u64,
    /// Live roots taken in re-stepped frames, and those of all live roots taken again later.
    pub roots_replayed: u64,
    pub roots_discarded: u64,
    pub root_per_replay_us: Histogram,
    /// (2) Every-body bookkeeping in re-stepped live frames, and in every live frame.
    pub scan_replayed_ns: u64,
    pub scan_live_ns: u64,
    pub scan_per_replay_us: Histogram,
    /// (3) Frames re-stepped before the changed frame, over all replays.
    pub frames_before_change: u64,
    pub before_per_replay: Histogram,
    /// Frames re-stepped in all, over all replays (for the share (3) is of it).
    pub frames_replayed: u64,
    /// The rest of the split (module docs): the restores; the re-steps' whole time, and within it the physics step,
    /// the keyframes saved and the probe's own digest. Each over all replays.
    pub restore_ns: u64,
    pub restep_ns: u64,
    pub physics_replayed_ns: u64,
    pub keyframe_replayed_ns: u64,
    pub digest_replayed_ns: u64,
    /// The same parts in first-time live steps, for the share replays take of a machine's stepping.
    pub step_live_ns: u64,
    pub physics_live_ns: u64,
    /// A replay's whole time (its restore and its re-steps), and its restore's, per replay.
    pub replay_per_replay_us: Histogram,
    pub restore_per_replay_us: Histogram,
    /// The re-steps' other stages ([`Stages`]), over all replays.
    pub stages_replayed_ns: Stages,
    /// Every root's parts in first-time live steps ([`Stages`]'s root fields; the others stay 0).
    pub roots_live_parts_ns: Stages,
    /// Whether this probe leaves out what the physics read ([`probe_times`]): `replays_compared` stays 0 then.
    pub times_only: bool,
    /// Whether this probe compares bodies and records ring bytes ([`probe_bodies`]).
    pub track_bodies: bool,
    /// Bodies re-stepped, summed over re-stepped frames the replaced history had stepped, and of those, the ones whose
    /// digest came out equal ([`probe_bodies`] only).
    pub bodies_restepped: u64,
    pub bodies_equal: u64,
    /// The keyframe ring's physics image bytes and the owed keyframes' (E3), at their peak ([`probe_bodies`] only).
    pub ring_bytes_peak: u64,
    pub owed_bytes_peak: u64,
    /// (4) Replays that re-stepped at least one frame the replaced history had stepped (so a digest was compared),
    /// and of those, the ones whose every digest was equal: the physics read nothing new.
    pub replays_compared: u64,
    pub replays_unread: u64,
}

/// One quantity as the summary line shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerReplay {
    pub p50: u64,
    pub p95: u64,
}

impl PerReplay {
    fn of(h: &Histogram) -> PerReplay {
        PerReplay { p50: h.quantile(0.5), p95: h.quantile(0.95) }
    }
}

/// [`ReplayCosts`] as a run's summary line shows it (pe-app's `SimStats::replay_costs`): totals in microseconds,
/// shown in milliseconds.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayCostSummary {
    pub replays: u64,
    pub root_replayed_us: u64,
    pub root_per_replay_us: PerReplay,
    pub roots_replayed: u64,
    pub root_discarded_us: u64,
    pub roots_discarded: u64,
    pub root_live_us: u64,
    pub root_scratch_us: u64,
    pub scan_replayed_us: u64,
    pub scan_per_replay_us: PerReplay,
    pub scan_live_us: u64,
    pub frames_before_change: u64,
    pub before_per_replay: PerReplay,
    pub frames_replayed: u64,
    pub replays_compared: u64,
    pub replays_unread: u64,
    /// Whether what the physics read was left out ([`probe_times`]).
    pub times_only: bool,
    pub restore_us: u64,
    pub restep_us: u64,
    pub physics_replayed_us: u64,
    pub keyframe_replayed_us: u64,
    pub digest_replayed_us: u64,
    pub step_live_us: u64,
    pub physics_live_us: u64,
    pub replay_per_replay_us: PerReplay,
    pub restore_per_replay_us: PerReplay,
    /// [`ReplayCosts::stages_replayed_ns`] and [`ReplayCosts::roots_live_parts_ns`], in microseconds.
    pub stages_replayed_us: Stages,
    pub roots_live_parts_us: Stages,
    pub bodies_restepped: u64,
    pub bodies_equal: u64,
    pub ring_bytes_peak: u64,
    pub owed_bytes_peak: u64,
}

impl ReplayCostSummary {
    /// The re-steps' time not in any timed part (module docs): the re-steps less physics, roots, scans, keyframes,
    /// the digest and the other stages.
    pub fn other_replayed_us(&self) -> u64 {
        let g = &self.stages_replayed_us;
        let parts = self.physics_replayed_us
            + self.root_replayed_us
            + self.scan_replayed_us
            + self.keyframe_replayed_us
            + self.digest_replayed_us
            + g.entries
            + g.logic
            + g.movers
            + g.hands
            + g.hits
            + g.end
            + g.motion;
        self.restep_us.saturating_sub(parts)
    }
}

impl Stages {
    fn add(&mut self, o: &Stages) {
        self.entries += o.entries;
        self.logic += o.logic;
        self.movers += o.movers;
        self.hands += o.hands;
        self.hits += o.hits;
        self.end += o.end;
        self.motion += o.motion;
        self.root_rows += o.root_rows;
        self.root_write += o.root_write;
        self.root_hash += o.root_hash;
    }

    fn us(&self) -> Stages {
        let us = |ns: u64| ns / 1_000;
        Stages {
            entries: us(self.entries),
            logic: us(self.logic),
            movers: us(self.movers),
            hands: us(self.hands),
            hits: us(self.hits),
            end: us(self.end),
            motion: us(self.motion),
            root_rows: us(self.root_rows),
            root_write: us(self.root_write),
            root_hash: us(self.root_hash),
        }
    }
}

impl ReplayCosts {
    pub fn summary(&self) -> ReplayCostSummary {
        let us = |ns: u64| ns / 1_000;
        ReplayCostSummary {
            replays: self.replays,
            root_replayed_us: us(self.root_replayed_ns),
            root_per_replay_us: PerReplay::of(&self.root_per_replay_us),
            roots_replayed: self.roots_replayed,
            root_discarded_us: us(self.root_discarded_ns),
            roots_discarded: self.roots_discarded,
            root_live_us: us(self.root_live_ns),
            root_scratch_us: us(self.root_scratch_ns),
            scan_replayed_us: us(self.scan_replayed_ns),
            scan_per_replay_us: PerReplay::of(&self.scan_per_replay_us),
            scan_live_us: us(self.scan_live_ns),
            frames_before_change: self.frames_before_change,
            before_per_replay: PerReplay::of(&self.before_per_replay),
            frames_replayed: self.frames_replayed,
            replays_compared: self.replays_compared,
            replays_unread: self.replays_unread,
            times_only: self.times_only,
            restore_us: us(self.restore_ns),
            restep_us: us(self.restep_ns),
            physics_replayed_us: us(self.physics_replayed_ns),
            keyframe_replayed_us: us(self.keyframe_replayed_ns),
            digest_replayed_us: us(self.digest_replayed_ns),
            step_live_us: us(self.step_live_ns),
            physics_live_us: us(self.physics_live_ns),
            replay_per_replay_us: PerReplay::of(&self.replay_per_replay_us),
            restore_per_replay_us: PerReplay::of(&self.restore_per_replay_us),
            stages_replayed_us: self.stages_replayed_ns.us(),
            roots_live_parts_us: self.roots_live_parts_ns.us(),
            bodies_restepped: self.bodies_restepped,
            bodies_equal: self.bodies_equal,
            ring_bytes_peak: self.ring_bytes_peak,
            owed_bytes_peak: self.owed_bytes_peak,
        }
    }
}

impl fmt::Debug for ReplayCostSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self;
        let ms = |us: u64| us as f64 / 1e3;
        let unread = match s.times_only {
            true => ": not measured".to_string(),
            false => format!(" in {} of {} compared", s.replays_unread, s.replays_compared),
        };
        write!(
            f,
            "replays {}; roots in replays {:.1} ms ({} roots; per replay p50 {} us, p95 {} us), discarded {:.1} ms ({}), \
             live {:.1} ms, vote/finalize roots re-stepped {:.1} ms; body scans in replays {:.1} ms (p50 {} us, p95 {} us), \
             all live {:.1} ms; frames before the change {} of {} re-stepped (p50 {}, p95 {}); physics read nothing \
             new{unread}; split: restore {:.1} ms (p50 {} us, p95 {} us), re-steps {:.1} ms = physics \
             {:.1} + roots {:.1} + scans {:.1} + keyframes {:.1} + probe digest {:.1} + other {:.1}; per replay p50 {} \
             us, p95 {} us; first-time steps {:.1} ms (physics {:.1}); re-step stages: entries {:.1} + logic {:.1} + \
             movers {:.1} + hands {:.1} + hits {:.1} + frame end {:.1} + motion rows {:.1} ms; roots' parts in replays rows {:.1} + write \
             {:.1} + hash {:.1}, first-time rows {:.1} + write {:.1} + hash {:.1} ms; bodies equal {} of {} re-stepped; \
             ring peak {:.1} MB, owed peak {:.1} MB",
            s.replays,
            ms(s.root_replayed_us),
            s.roots_replayed,
            s.root_per_replay_us.p50,
            s.root_per_replay_us.p95,
            ms(s.root_discarded_us),
            s.roots_discarded,
            ms(s.root_live_us),
            ms(s.root_scratch_us),
            ms(s.scan_replayed_us),
            s.scan_per_replay_us.p50,
            s.scan_per_replay_us.p95,
            ms(s.scan_live_us),
            s.frames_before_change,
            s.frames_replayed,
            s.before_per_replay.p50,
            s.before_per_replay.p95,
            ms(s.restore_us),
            s.restore_per_replay_us.p50,
            s.restore_per_replay_us.p95,
            ms(s.restep_us),
            ms(s.physics_replayed_us),
            ms(s.root_replayed_us),
            ms(s.scan_replayed_us),
            ms(s.keyframe_replayed_us),
            ms(s.digest_replayed_us),
            ms(s.other_replayed_us()),
            s.replay_per_replay_us.p50,
            s.replay_per_replay_us.p95,
            ms(s.step_live_us),
            ms(s.physics_live_us),
            ms(s.stages_replayed_us.entries),
            ms(s.stages_replayed_us.logic),
            ms(s.stages_replayed_us.movers),
            ms(s.stages_replayed_us.hands),
            ms(s.stages_replayed_us.hits),
            ms(s.stages_replayed_us.end),
            ms(s.stages_replayed_us.motion),
            ms(s.stages_replayed_us.root_rows),
            ms(s.stages_replayed_us.root_write),
            ms(s.stages_replayed_us.root_hash),
            ms(s.roots_live_parts_us.root_rows),
            ms(s.roots_live_parts_us.root_write),
            ms(s.roots_live_parts_us.root_hash),
            s.bodies_equal,
            s.bodies_restepped,
            s.ring_bytes_peak as f64 / 1e6,
            s.owed_bytes_peak as f64 / 1e6,
        )
    }
}

/// One replay under way.
#[derive(Debug, Default)]
struct Open {
    root_ns: u64,
    scan_ns: u64,
    restore_ns: u64,
    restep_ns: u64,
    before: u64,
    replayed: u64,
    compared: bool,
    read: bool,
}

/// One step's measures, for [`Probe::step`].
#[derive(Debug, Default)]
pub(crate) struct StepCost {
    pub root_ns: u64,
    pub scan_ns: u64,
    /// The digest of what the physics read ([`PhysicsReads`]); `None` for a scripted world and with [`probe_times`].
    pub digest: Option<u64>,
    /// The step's whole time, and within it the physics step, the keyframe saved and the digest's own time.
    pub step_ns: u64,
    pub physics_ns: u64,
    pub keyframe_ns: u64,
    pub digest_ns: u64,
    pub stage: Stages,
    /// Every body's digest after the step, and the ring's (image, owed) bytes ([`probe_bodies`] only).
    pub bodies: Option<Vec<(ObjectId, BodyDigest)>>,
    pub ring: Option<(usize, usize)>,
}

/// A replica's side of the probe: the shared totals, and what it needs to attribute them.
#[derive(Debug)]
pub(crate) struct Probe {
    shared: CostProbe,
    /// The live history's digest at each frame it stepped, kept until the floor passes it: a re-step compares with
    /// the replaced history's.
    digests: BTreeMap<Frame, u64>,
    /// The time each live root took, by the frame it was taken at.
    roots: BTreeMap<Frame, u64>,
    /// The live history's body digests after each frame it stepped, by id ([`probe_bodies`] only).
    bodies: BTreeMap<Frame, BTreeMap<ObjectId, BodyDigest>>,
    track_bodies: bool,
    times_only: bool,
    open: Option<Open>,
}

impl Probe {
    pub(crate) fn new(shared: CostProbe) -> Probe {
        let (track_bodies, times_only) = {
            let t = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (t.track_bodies, t.times_only)
        };
        Probe {
            shared,
            digests: BTreeMap::new(),
            roots: BTreeMap::new(),
            bodies: BTreeMap::new(),
            track_bodies,
            times_only,
            open: None,
        }
    }

    /// Whether this probe compares bodies ([`probe_bodies`]).
    pub(crate) fn tracks_bodies(&self) -> bool {
        self.track_bodies
    }

    /// Whether each step's reads are digested (not with [`probe_times`]).
    pub(crate) fn digests_reads(&self) -> bool {
        !self.times_only
    }

    fn with<R>(&self, f: impl FnOnce(&mut ReplayCosts) -> R) -> R {
        let mut g = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut g)
    }

    /// A root the set root's re-step (`root_of_set`'s) took at its frame itself, off the grid steps (`scratch_finish`).
    pub(crate) fn scratch_root(&mut self, ns: u64) {
        self.with(|t| t.root_scratch_ns += ns);
    }

    /// A rewind for a change at `changed`: the keyframe at `restored` was restored, so the frames from it below
    /// `changed` are re-stepped for nothing but the keyframe spacing.
    /// `restore_ns` is the rollback's own time.
    pub(crate) fn rewind(&mut self, changed: Frame, restored: Frame, restore_ns: u64) {
        self.close();
        self.open = Some(Open { before: changed.0.saturating_sub(restored.0), restore_ns, ..Open::default() });
        self.with(|t| t.restore_ns += restore_ns);
    }

    /// A step of frame `f` (`live` or a scratch re-step), `resimulated` if the live history had stepped it before.
    /// `root_at` is the frame a root was taken at, if one was.
    pub(crate) fn step(&mut self, f: Frame, live: bool, resimulated: bool, root_at: Option<Frame>, c: StepCost) {
        if !live {
            self.with(|t| t.root_scratch_ns += c.root_ns);
            return;
        }
        let old = c.digest.and_then(|_| self.digests.get(&f).copied());
        if let Some(o) = self.open.as_mut().filter(|_| resimulated) {
            o.root_ns += c.root_ns;
            o.scan_ns += c.scan_ns;
            o.restep_ns += c.step_ns;
            o.replayed += 1;
            match (c.digest, old) {
                (Some(d), Some(o_d)) => {
                    o.compared = true;
                    o.read |= d != o_d;
                }
                (None, _) => o.read = true,
                (Some(_), None) => {}
            }
        }
        let discarded = root_at.and_then(|at| self.roots.insert(at, c.root_ns));
        let mut compared = None;
        if let Some(now) = c.bodies.as_ref() {
            let now: BTreeMap<ObjectId, BodyDigest> = now.iter().copied().collect();
            if let Some(old) = self.bodies.get(&f).filter(|_| resimulated) {
                let equal = now.iter().filter(|(id, d)| old.get(id) == Some(d)).count() as u64;
                compared = Some((now.len() as u64, equal));
            }
            self.bodies.insert(f, now);
        }
        if let Some(d) = c.digest {
            self.digests.insert(f, d);
        } else {
            self.digests.remove(&f);
        }
        self.with(|t| {
            t.scan_live_ns += c.scan_ns;
            if let Some((n, equal)) = compared {
                t.bodies_restepped += n;
                t.bodies_equal += equal;
            }
            if let Some((image, owed)) = c.ring {
                t.ring_bytes_peak = t.ring_bytes_peak.max(image as u64);
                t.owed_bytes_peak = t.owed_bytes_peak.max(owed as u64);
            }
            if resimulated {
                t.stages_replayed_ns.add(&c.stage);
                t.root_replayed_ns += c.root_ns;
                t.scan_replayed_ns += c.scan_ns;
                t.roots_replayed += u64::from(root_at.is_some());
                t.restep_ns += c.step_ns;
                t.physics_replayed_ns += c.physics_ns;
                t.keyframe_replayed_ns += c.keyframe_ns;
                t.digest_replayed_ns += c.digest_ns;
            } else {
                let roots = Stages {
                    root_rows: c.stage.root_rows,
                    root_write: c.stage.root_write,
                    root_hash: c.stage.root_hash,
                    ..Stages::default()
                };
                t.roots_live_parts_ns.add(&roots);
                t.root_live_ns += c.root_ns;
                t.step_live_ns += c.step_ns;
                t.physics_live_ns += c.physics_ns;
            }
            if let Some(ns) = discarded {
                t.root_discarded_ns += ns;
                t.roots_discarded += 1;
            }
        });
    }

    /// The replica is back where it had been: the open replay ends.
    pub(crate) fn caught_up(&mut self) {
        self.close();
    }

    /// Nothing below `floor` is re-stepped again.
    pub(crate) fn trim(&mut self, floor: Frame) {
        self.digests = self.digests.split_off(&floor);
        self.roots = self.roots.split_off(&floor);
        self.bodies = self.bodies.split_off(&floor);
    }

    fn close(&mut self) {
        let Some(o) = self.open.take() else { return };
        self.with(|t| {
            t.replays += 1;
            t.root_per_replay_us.add(o.root_ns / 1_000);
            t.replay_per_replay_us.add((o.restore_ns + o.restep_ns) / 1_000);
            t.restore_per_replay_us.add(o.restore_ns / 1_000);
            t.scan_per_replay_us.add(o.scan_ns / 1_000);
            t.frames_before_change += o.before;
            t.before_per_replay.add(o.before);
            t.frames_replayed += o.replayed;
            t.replays_compared += u64::from(o.compared);
            t.replays_unread += u64::from(o.compared && !o.read);
        });
    }
}

/// The digest of what one step's physics reads (module docs, 4), built as the step goes.
pub(crate) struct PhysicsReads(DefaultHasher);

impl PhysicsReads {
    pub(crate) fn new() -> PhysicsReads {
        PhysicsReads(DefaultHasher::new())
    }

    /// Anything the physics reads, by its debug form: every field, floats by their exact digits.
    pub(crate) fn add(&mut self, tag: u8, v: &dyn fmt::Debug) {
        tag.hash(&mut self.0);
        format!("{v:?}").hash(&mut self.0);
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_histogram_s_quantiles_are_exact_below_64_and_within_an_eighth_above() {
        let mut h = Histogram::default();
        for v in 1..=100 {
            h.add(v);
        }
        assert_eq!((h.len(), h.quantile(0.5)), (100, 50));
        let p95 = h.quantile(0.95);
        assert!((88..=95).contains(&p95), "{p95}");
        for v in [64u64, 100, 1_000, 123_456, u64::MAX / 3] {
            let low = Histogram::low(Histogram::bucket(v));
            assert!(low <= v && v - low <= v / 8, "{v}: {low}");
        }
        assert_eq!(Histogram::default().quantile(0.5), 0);
    }

    #[test]
    fn a_replay_whose_digests_all_match_counts_as_unread_and_one_that_differs_as_read() {
        let shared = probe();
        let mut p = Probe::new(shared.clone());
        let root = |f: u64| (f % 4 == 3).then_some(Frame(f + 1));
        let cost = |f: u64, d: u64| StepCost {
            root_ns: if f % 4 == 3 { 1_000 } else { 0 },
            scan_ns: 2_000,
            digest: Some(d),
            step_ns: 10_000,
            physics_ns: 5_000,
            ..StepCost::default()
        };
        for f in 0..8 {
            p.step(Frame(f), true, false, root(f), cost(f, f));
        }
        // Rewound to 4 for a change at 6: frames 4 and 5 are the spacing's; every digest equal.
        p.rewind(Frame(6), Frame(4), 3_000);
        for f in 4..8 {
            p.step(Frame(f), true, true, root(f), cost(f, f));
        }
        // Rewound to 4 for a change at 5; frame 6's digest differs.
        p.rewind(Frame(5), Frame(4), 3_000);
        for f in 4..8 {
            p.step(Frame(f), true, true, root(f), cost(f, if f == 6 { 99 } else { f }));
        }
        p.caught_up();
        let t = shared.lock().unwrap().clone();
        assert_eq!((t.replays, t.replays_compared, t.replays_unread), (2, 2, 1));
        assert_eq!((t.frames_before_change, t.frames_replayed), (3, 8));
        assert_eq!((t.roots_replayed, t.roots_discarded), (2, 2), "frame 8's root, taken three times");
        assert_eq!((t.root_replayed_ns, t.root_live_ns, t.root_discarded_ns), (2_000, 2_000, 2_000));
        assert_eq!((t.scan_replayed_ns, t.scan_live_ns), (16_000, 32_000));
        assert_eq!((t.root_per_replay_us.quantile(0.5), t.scan_per_replay_us.quantile(0.5)), (1, 8));
        // The split: two restores of 3 us, eight re-steps of 10 us (5 of them physics), eight first-time steps.
        assert_eq!((t.restore_ns, t.restep_ns, t.physics_replayed_ns), (6_000, 80_000, 40_000));
        assert_eq!((t.step_live_ns, t.physics_live_ns), (80_000, 40_000));
        assert_eq!(t.replay_per_replay_us.quantile(0.5), 43, "3 us of restore and four 10 us re-steps");
        let s = t.summary();
        assert_eq!(s.other_replayed_us(), 80 - 40 - 2 - 16, "the re-steps less physics, roots and scans");
        assert!(format!("{s:?}").contains("physics read nothing new in 1 of 2 compared; split"), "{s:?}");
        let s = ReplayCostSummary { times_only: true, ..s };
        assert!(format!("{s:?}").contains("physics read nothing new: not measured; split"), "{s:?}");
        // A scripted step (no digest) counts its replay as read.
        p.rewind(Frame(7), Frame(4), 0);
        p.step(Frame(4), true, true, None, StepCost { digest: None, ..StepCost::default() });
        p.caught_up();
        let t = shared.lock().unwrap().clone();
        assert_eq!((t.replays, t.replays_compared, t.replays_unread), (3, 2, 1));
    }

    #[test]
    fn stages_root_parts_bodies_and_ring_bytes_add_up_and_other_is_what_is_left() {
        let shared = probe_bodies();
        let mut p = Probe::new(shared.clone());
        assert!(p.tracks_bodies() && !Probe::new(probe()).tracks_bodies());
        let (a, b) = (ObjectId::from_u128(1), ObjectId::from_u128(2));
        let stage =
            Stages { entries: 1_000, logic: 2_000, hands: 3_000, end: 1_000, motion: 1_500, ..Stages::default() };
        let bodies = |da: u8, db: u8| Some(vec![(a, BodyDigest([da; 32])), (b, BodyDigest([db; 32]))]);
        let cost = |bodies, root: bool| StepCost {
            step_ns: 20_000,
            physics_ns: 5_000,
            root_ns: if root { 4_000 } else { 0 },
            stage: Stages {
                root_rows: 2_000 * u64::from(root),
                root_write: 1_000 * u64::from(root),
                root_hash: 1_000 * u64::from(root),
                ..stage
            },
            bodies,
            ring: Some((3_000_000, 1_000_000)),
            ..StepCost::default()
        };
        for f in 0..4 {
            p.step(Frame(f), true, false, (f == 3).then_some(Frame(4)), cost(bodies(1, 1), f == 3));
        }
        // A replay of frames 2 and 3: body a comes out the same, b differs, at both frames.
        p.rewind(Frame(2), Frame(2), 0);
        for f in 2..4 {
            p.step(Frame(f), true, true, None, cost(bodies(1, 2), false));
        }
        p.caught_up();
        let t = shared.lock().unwrap().clone();
        assert_eq!((t.bodies_restepped, t.bodies_equal), (4, 2));
        assert_eq!((t.ring_bytes_peak, t.owed_bytes_peak), (3_000_000, 1_000_000));
        assert_eq!(
            (t.roots_live_parts_ns.root_rows, t.roots_live_parts_ns.root_write, t.roots_live_parts_ns.root_hash),
            (2_000, 1_000, 1_000)
        );
        assert_eq!(
            (t.stages_replayed_ns.entries, t.stages_replayed_ns.hands, t.stages_replayed_ns.motion),
            (2_000, 6_000, 3_000)
        );
        let s = t.summary();
        // Two re-steps of 20 us: 5 physics and 8.5 of stages each, so 13 us left.
        assert_eq!(s.restep_us, 40);
        assert_eq!(s.other_replayed_us(), 40 - 10 - 17);
    }
}
