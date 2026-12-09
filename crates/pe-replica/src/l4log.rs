//! Re-solve step 4, L4 step 0: what the live loop would keep for L4's masked re-run job, and what it costs
//! (@engine-architect's open points 2 and 3, `step4-l4-design-d1.md` section 6). Opt-in ([`L4Logs`] in
//! [`crate::ReplicaImpl::with_l4_logs`]) and read-only for everything the replica computes: on or off, every root is the
//! same.
//!
//! - **Logs** (d1 section 3): the physics' coupling log and proxy-move log drained after every step of the live history,
//!   kept per frame from the replica's tail to the present (a rewind replaces the frames it re-steps).
//! - **Rows** (d1 section 4): each live cut frame's per-group digests, kept over the same span.
//! - **Kept images** (d1 1.6): the bytes a kept final cut would add if it kept its held state's keyframe beside its
//!   transfer.
//!
//! It measures and decides nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use pe_core::ids::ObjectId;
use pe_physics::{Bounds, Couplings, GroupDigest, Keyframe};
use pe_seams::Frame;

/// What to keep and time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct L4Logs {
    /// The coupling log, drained after every step.
    pub couplings: bool,
    /// The proxy-move log, drained after every step.
    pub moves: bool,
    /// Each live cut frame's per-group digests.
    pub rows: bool,
}

/// One frame's logs.
#[derive(Default)]
struct FrameLog {
    couplings: Couplings,
    moves: Vec<pe_physics::ShapeMove>,
}

impl FrameLog {
    fn bytes(&self) -> usize {
        let pair = size_of::<(ObjectId, ObjectId)>();
        let area = size_of::<(ObjectId, Bounds)>();
        let c = &self.couplings;
        (c.began.len() + c.ended.len() + c.read.len()) * pair
            + c.areas.len() * area
            + self.moves.len() * size_of::<pe_physics::ShapeMove>()
    }
}

/// One cut frame's row: each group's least member and digest (what L4 needs to match groups across histories), and
/// separately the bytes its member lists would add.
struct Row {
    groups: usize,
    key_hash_bytes: usize,
    member_bytes: usize,
}

/// What the recorder saw ([`crate::ReplicaImpl::l4_log_report`]).
#[derive(Clone, Debug, Default)]
pub struct L4LogReport {
    pub logs: L4Logs,
    /// L4 (b), ruling E: per root the line recorded, its object-keyed table rows, their bytes, and the time to diff
    /// and keep the state (ns).
    pub root_rows: Vec<u32>,
    pub root_rows_bytes: Vec<u32>,
    pub root_rows_ns: Vec<u32>,
    /// Wall time of each live step's drain and store, in nanoseconds (the coupling and move logs' cost outside the
    /// physics step; their cost inside it shows only against a run without them).
    pub drain_ns: Vec<u32>,
    /// Wall time of each switch-on after a restore (the coupling log seeded again from the whole world), in
    /// nanoseconds.
    pub reseed_ns: Vec<u32>,
    /// Wall time of each row's digests, in nanoseconds (in production the root's own encoding gives them).
    pub row_ns: Vec<u32>,
    /// At each advance: frames from the tail to the present.
    pub span_frames: Vec<u32>,
    /// Peak frames of logs held, and their peak bytes.
    pub peak_log_frames: usize,
    pub peak_log_bytes: usize,
    /// Peak rows held, and their peak bytes as (least member, digest) per group and with member lists too.
    pub peak_rows: usize,
    pub peak_row_bytes: usize,
    pub peak_row_bytes_members: usize,
    /// Every row taken: the groups in it, and its bytes as (least member, digest) per group.
    pub row_groups: Vec<u32>,
    pub row_bytes: Vec<u32>,
    /// Kept final cuts seen: each one's transfer bytes, and the bytes all the kept cuts' keyframes hold together
    /// (shared groups and bases once) as each was kept.
    pub kept_transfer_bytes: Vec<usize>,
    pub kept_images_unique_bytes: Vec<usize>,
    pub kept_images_capped_bytes: Vec<usize>,
    /// The same with the live history's own keyframe at the kept frame instead (d1 1.6: the ring's, grouped when the
    /// ring grouped it, sharing resting groups with the kept cuts before): unique bytes as each was kept, and for each
    /// kept cut whether that keyframe was grouped (`Some(true)`), whole (`Some(false)`) or gone (`None`).
    pub kept_ring_unique_bytes: Vec<usize>,
    pub kept_ring_grouped: Vec<Option<bool>>,
    /// The live history's keyframes taken, grouped and whole (E10's rule decides).
    pub keyframes_grouped: u64,
    pub keyframes_whole: u64,
    /// L4's default-on piece 4: each live key's save time (ns) and image bytes, grouped and whole apart.
    pub key_grouped_ns: Vec<u32>,
    pub key_grouped_bytes: Vec<u32>,
    pub key_whole_ns: Vec<u32>,
    pub key_whole_bytes: Vec<u32>,
    /// Restores that seeded the coupling log afresh (pe-physics `coupling_reseeds`), at the run's end.
    pub coupling_reseeds: u64,
    /// pe-physics' coupling snapshot and put-back costs (and put-backs remapped by object), at the run's end.
    pub coupling_costs: pe_physics::CouplingCosts,
    /// The replica's re-run counts (base kinds, and how masked jobs went by reason), as of its last advance.
    pub reruns: crate::rerun::RerunCounts,
    /// L4's default-on piece 4: every ended job's record, oldest first ([`crate::ReplicaImpl::l4_job_costs`]).
    pub jobs: Vec<crate::rerun::JobRecord>,
}

/// The recorder ([`crate::ReplicaImpl::with_l4_logs`]).
pub(crate) struct L4Recorder {
    logs: L4Logs,
    report: Arc<Mutex<L4LogReport>>,
    frames: BTreeMap<Frame, FrameLog>,
    rows: BTreeMap<Frame, Row>,
    kept_images: BTreeMap<Frame, Arc<Keyframe>>,
    kept_ring: BTreeMap<Frame, Arc<Keyframe>>,
}

impl L4Recorder {
    pub(crate) fn new(logs: L4Logs, report: Arc<Mutex<L4LogReport>>) -> L4Recorder {
        report.lock().unwrap_or_else(|e| e.into_inner()).logs = logs;
        L4Recorder {
            logs,
            report,
            frames: BTreeMap::new(),
            rows: BTreeMap::new(),
            kept_images: BTreeMap::new(),
            kept_ring: BTreeMap::new(),
        }
    }

    pub(crate) fn logs(&self) -> L4Logs {
        self.logs
    }

    fn sink(&self) -> std::sync::MutexGuard<'_, L4LogReport> {
        self.report.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A live step of `f` ran: what it logged replaces `f` and every later frame (a rewind re-steps them in order).
    pub(crate) fn stepped(&mut self, f: Frame, couplings: Couplings, moves: Vec<pe_physics::ShapeMove>, ns: u64) {
        self.frames.split_off(&f);
        self.rows.split_off(&Frame(f.0 + 1));
        self.frames.insert(f, FrameLog { couplings, moves });
        self.sink().drain_ns.push(ns.min(u64::from(u32::MAX)) as u32);
    }

    /// A keyframe of the live history was taken, grouped or whole.
    pub(crate) fn keyframe(&mut self, grouped: bool) {
        let mut r = self.sink();
        if grouped {
            r.keyframes_grouped += 1;
        } else {
            r.keyframes_whole += 1;
        }
    }

    /// A live key's save (L4's default-on piece 4): its time and image bytes.
    pub(crate) fn key_cost(&mut self, grouped: bool, ns: u64, bytes: usize) {
        let mut r = self.sink();
        let (ns, bytes) = (u32::try_from(ns).unwrap_or(u32::MAX), u32::try_from(bytes).unwrap_or(u32::MAX));
        if grouped {
            r.key_grouped_ns.push(ns);
            r.key_grouped_bytes.push(bytes);
        } else {
            r.key_whole_ns.push(ns);
            r.key_whole_bytes.push(bytes);
        }
    }

    /// pe-physics' count of restores that seeded the coupling log.
    pub(crate) fn reseeds(&mut self, n: u64, costs: pe_physics::CouplingCosts) {
        let mut r = self.sink();
        r.coupling_reseeds = n;
        r.coupling_costs = costs;
    }

    /// The logs were switched on again after a restore, taking `ns`.
    pub(crate) fn reseeded(&mut self, ns: u64) {
        self.sink().reseed_ns.push(ns.min(u64::from(u32::MAX)) as u32);
    }

    /// A live cut frame's per-group digests.
    pub(crate) fn row(&mut self, f: Frame, groups: &[GroupDigest], ns: u64) {
        let key_hash = size_of::<ObjectId>() + size_of::<pe_physics::Digest>();
        let row = Row {
            groups: groups.len(),
            key_hash_bytes: groups.len() * key_hash,
            member_bytes: groups.iter().map(|g| g.members.len() * size_of::<ObjectId>()).sum(),
        };
        let mut r = self.sink();
        r.row_groups.push(row.groups as u32);
        r.row_bytes.push(row.key_hash_bytes as u32);
        r.row_ns.push(ns.min(u64::from(u32::MAX)) as u32);
        drop(r);
        self.rows.insert(f, row);
    }

    /// A kept final cut at `f`: its transfer's bytes, and the keyframe it would keep.
    pub(crate) fn kept(
        &mut self,
        f: Frame,
        transfer: usize,
        image: Arc<Keyframe>,
        ring: Option<Arc<Keyframe>>,
        kept: impl Iterator<Item = Frame>,
    ) {
        let keep: std::collections::BTreeSet<Frame> = kept.chain([f]).collect();
        self.kept_images.insert(f, image);
        self.kept_images.retain(|k, _| keep.contains(k));
        let grouped = ring.as_ref().map(|k| matches!(**k, Keyframe::Grouped(_)));
        if let Some(r) = ring {
            self.kept_ring.insert(f, r);
        }
        self.kept_ring.retain(|k, _| keep.contains(k));
        let ring_unique = crate::replica::unique_bytes(self.kept_ring.values().map(|k| &**k));
        let unique = crate::replica::unique_bytes(self.kept_images.values().map(|k| &**k));
        let capped = crate::replica::capped_bytes(self.kept_images.values().map(|k| &**k));
        let mut r = self.sink();
        r.kept_transfer_bytes.push(transfer);
        r.kept_images_unique_bytes.push(unique);
        r.kept_images_capped_bytes.push(capped);
        r.kept_ring_unique_bytes.push(ring_unique);
        r.kept_ring_grouped.push(grouped);
    }

    /// The advance ended with the tail at `tail` and the present at `present`: drop what is below the tail, and note
    /// the peaks.
    pub(crate) fn advanced(&mut self, tail: Frame, present: Frame) {
        self.frames = self.frames.split_off(&tail);
        self.rows = self.rows.split_off(&tail);
        let log_bytes = self.frames.values().map(FrameLog::bytes).sum();
        let row_bytes = self.rows.values().map(|w| w.key_hash_bytes).sum();
        let row_bytes_members = self.rows.values().map(|w| w.key_hash_bytes + w.member_bytes).sum();
        let (log_frames, rows) = (self.frames.len(), self.rows.len());
        let mut r = self.sink();
        r.span_frames.push(present.0.saturating_sub(tail.0).min(u64::from(u32::MAX)) as u32);
        r.peak_log_frames = r.peak_log_frames.max(log_frames);
        r.peak_log_bytes = r.peak_log_bytes.max(log_bytes);
        r.peak_rows = r.peak_rows.max(rows);
        r.peak_row_bytes = r.peak_row_bytes.max(row_bytes);
        r.peak_row_bytes_members = r.peak_row_bytes_members.max(row_bytes_members);
    }

    /// The replica's re-run counts as of this advance.
    pub(crate) fn reruns(&mut self, counts: crate::rerun::RerunCounts) {
        self.sink().reruns = counts;
    }

    /// The jobs ended since the last call ([`L4LogReport::jobs`]).
    pub(crate) fn jobs(&mut self, ended: &[crate::rerun::JobRecord]) {
        self.sink().jobs.extend_from_slice(ended);
    }

    /// L4 (b), ruling E: a root's table rows recorded.
    pub(crate) fn root_rows(&mut self, rows: usize, bytes: usize, ns: u32) {
        let mut r = self.sink();
        r.root_rows.push(u32::try_from(rows).unwrap_or(u32::MAX));
        r.root_rows_bytes.push(u32::try_from(bytes).unwrap_or(u32::MAX));
        r.root_rows_ns.push(ns);
    }

    pub(crate) fn report(&self) -> L4LogReport {
        self.sink().clone()
    }
}
