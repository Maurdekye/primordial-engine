//! `SeamNode`: one node over the real seams, S3's [`Agreement`] plus S2's [`Replica`] (DESIGN.md 12, M0 step 2).
//!
//! (M2 F6) The drive loop has no vote. Each tick: the agreement ticks, the replica advances to the present (`p + 1`),
//! the settled frame h and the served set below it are recorded, and the replica's next frame signature due goes to
//! S3's `sign_frame`. pe-replica's driver does the same.
//!
//! The runner and the checkers read the harness's local trace ([`Ev`]). This node maps the seam's events onto it:
//! - `Settled` at h and at each signature frame passed, with the served set's digest (P3s, P4s);
//! - `SigRoot` at each frame signed, and `Pair` from S3's signature events (P1s, P16s);
//! - `Voided` and `Paused` as S3 reports them, `RolledBack` from `Advance`.
//!
//! Node ids are the members' places in key order, from 1, as [`KvSeamReplica`] numbers them, so P2s's offline replay
//! over [`KvReplica`](crate::kv::KvReplica) sees the same authors. An entry stamped `s` is the replay's frame `s + 1`:
//! the replay counts frames stepped, and the root at frame `f` covers the entries stamped below `f`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    AgreeEvent, Agreement, ChainId, Class, Cut, CutRef, FaultKind, Frame, FrameClock, FrameView, HostTime, Lane,
    MemberKey, Replica, SignedEntry, SimRate,
};

use crate::clock::SessionClock;
use crate::kv::{KvEntry, Op, Template};
use pe_replica::Phase;

use crate::kvrep::{KvSeamReplica, payload};
use crate::lockstep::LockstepAgreement;
use crate::net::NodeId;
use crate::sim::{Fault, NodeUnderTest, Out};
use crate::trace::{EntryRef as TraceEntry, Ev, Frame as TFrame};

/// Retention's rotating probe: the frame after `last` (absolute), at least `kept + 1`, wrapping back to `kept + 1` at
/// `present`; none when no frame lies above `kept` and below `present`.
pub fn next_probe(last: u64, kept: u64, present: u64) -> Option<u64> {
    let next = last.max(kept) + 1;
    let next = if next >= present { kept + 1 } else { next };
    (next < present).then_some(next)
}

/// A served row's hash over its entry ids, and its entries with their authors (P3s's exemption names who changed it).
fn served_row(rows: Option<&[SignedEntry]>) -> (pe_seams::Hash, Vec<(pe_seams::EntryRef, MemberKey)>) {
    let mut hasher = pe_seams::Hasher::new("pe.harness.served-row");
    for e in rows.unwrap_or(&[]) {
        hasher.write_hash(&e.id().0);
    }
    let ids = rows.unwrap_or(&[]).iter().map(|e| (e.id(), e.entry.author)).collect::<Vec<_>>();
    (hasher.finish(), ids)
}

/// What a settled row's change took away: the authors of the entries `was` served and `now` doesn't (as node ids,
/// sorted), and whether the entries both serve are in another order now.
fn row_change(
    keys: &[MemberKey],
    was: &[(pe_seams::EntryRef, MemberKey)],
    now: &[(pe_seams::EntryRef, MemberKey)],
) -> (Vec<NodeId>, bool) {
    let mut removed: Vec<NodeId> = was.iter().filter(|x| !now.contains(x)).map(|(_, a)| node_of(keys, a)).collect();
    removed.sort_unstable();
    removed.dedup();
    let kept: Vec<_> = was.iter().filter(|x| now.contains(x)).cloned().collect();
    (removed, !keeps_in_order(&kept, now))
}

/// Whether `now` still holds every entry of `was`, in `was`'s order (entries may be added between them).
fn keeps_in_order<T: PartialEq>(was: &[T], now: &[T]) -> bool {
    let mut it = now.iter();
    was.iter().all(|x| it.any(|y| y == x))
}

/// An agreement's entry framing, read back: the entries a message carries, if any.
pub type EntryDecoder = fn(&[u8]) -> Vec<SignedEntry>;

/// The lockstep mock's entry framing, read back.
fn lockstep_entries(bytes: &[u8]) -> Vec<SignedEntry> {
    LockstepAgreement::decode_entry_message(bytes).into_iter().collect()
}

/// pe-agree's entry framing, read back: an `Entries` message's entries (an author's own, a relay or a fetch's answer).
/// The recorder counts them held once `receive` accepts the message; pe-agree may still drop one (its per-author
/// budget), so P15 can miss a vote on such an entry, never report a false one.
pub fn agree_entries(bytes: &[u8]) -> Vec<SignedEntry> {
    match pe_agree::codec::decode(bytes) {
        Ok(pe_agree::codec::Wire::Entries(v)) => v,
        _ => Vec::new(),
    }
}

/// A pe-agree configuration for a harness session over `keys`: line origin, genesis at frame 0, a cut every
/// `cadence_ns`, everything else pe-agree's default, the view timeouts included (the product's, as pe-agree's own node
/// tests use).
pub fn agree_config(keys: &TestKeys, cadence_ns: i64) -> pe_agree::NodeConfig {
    let line = pe_seams::LineId::origin();
    let genesis = Cut { at: CutRef { line, height: 0, frame: Frame(0) }, heads: Vec::new() };
    let mut cfg = pe_agree::NodeConfig::new(line, keys.sorted_keys(), genesis);
    cfg.timing = pe_agree::core::Timing { cadence_ns, ..pe_agree::core::Timing::default() };
    cfg
}

/// Where a node records its replica's frame views: each new publication, with the host time it was read at.
pub type ViewSink = Arc<Mutex<Vec<(i64, Arc<FrameView>)>>>;

/// What a node served below its settled frame, for an offline replay through S2 ([`crate::s2replay`]): the served
/// entries, frame by frame in served order, voided ones absent.
#[derive(Clone, Debug, Default)]
pub struct FinalLog {
    pub entries: Vec<SignedEntry>,
    /// (@engine-architect's L1) The settled frame passed a frame the source no longer kept before the node recorded
    /// it, so this log lacks that frame's entries: P2s and P16 leave this member out rather than misjudge it.
    pub incomplete: bool,
}

/// (M2 F6 H2, the coordinator's) One chain as a node held and served it at a moment: every seq it holds
/// (`EntrySource::entries_past` from the chain's start: holes, forks and void ones included) and every seq it serves
/// from `kept_from` to the present (`entries_at`), with its settled frame.
#[derive(Clone, Debug, Default)]
pub struct ChainSnapshot {
    pub at: i64,
    pub node: NodeId,
    pub what: &'static str,
    pub kept_from: u64,
    pub settled: Option<u64>,
    pub present: u64,
    pub held: Vec<u64>,
    pub served: Vec<u64>,
    /// At a signature: its frame, and the chain's seqs served below it (the set the signature covers).
    pub sig_frame: Option<u64>,
    pub below_sig: Vec<u64>,
    /// The agreement's own counters, where it has some (pe-agree's shed, unchecked, deferred and held counts).
    pub counters: String,
    /// The replica's own view ([`NodeReplica::diag`]).
    pub replica: String,
}

/// Where a node records its [`ChainSnapshot`]s (`with_chain_diag`).
pub type DiagSink = Arc<Mutex<Vec<ChainSnapshot>>>;

/// Where a node records its [`FinalLog`] (`record_final`).
pub type FinalSink = Arc<Mutex<FinalLog>>;

/// What a [`SeamNode`] needs from its replica beyond S2: the order its frames apply in, and what an entry adds to
/// P2's reference log.
pub trait NodeReplica: Replica {
    /// The phase function the replica applies each frame's entries in (coordinator).
    fn phase(&self) -> fn(&SignedEntry) -> Phase;
    /// The key-value ops an entry adds to the reference log P2 replays over [`KvReplica`](crate::kv::KvReplica).
    /// A replica with no key-value oracle (pe-world's) adds none, and its runs leave P2 unchecked.
    fn log_ops(&self, entry: &SignedEntry) -> Vec<Op>;
    /// (M2 F6 H) Sign the replica's state every `interval` frames (`pe_seams::is_sig_frame`). A replica that signs
    /// by its own setting ignores it.
    fn set_sig_interval(&mut self, interval: u64) {
        let _ = interval;
    }
    /// (M2 F6 H) The replica's rollback floor now (note 2.3, rule 1): no rollback reaches below it, so a frame at or
    /// below it may be signed. By default the source's horizon h, below which nothing changes (the kv stand-in, which
    /// re-simulates only from a changed frame). pe-replica's is its time floor (H2).
    fn rollback_floor(&self, horizon: Option<Frame>) -> Frame {
        horizon.unwrap_or(Frame(0))
    }
    /// (M2 F6 H2 diagnostic) The replica's own view for a [`ChainSnapshot`]: its floor, re-runs, signatures, `entry`'s
    /// outcome, and `chain`'s head in the states recorded at the newest signature frames. Empty by default.
    fn diag(&self, chain: ChainId, entry: Option<pe_seams::EntryRef>) -> String {
        let _ = (chain, entry);
        String::new()
    }
}

impl NodeReplica for KvSeamReplica {
    fn phase(&self) -> fn(&SignedEntry) -> Phase {
        KvSeamReplica::phase(self)
    }
    fn set_sig_interval(&mut self, interval: u64) {
        KvSeamReplica::set_sig_interval(self, interval);
    }
    fn log_ops(&self, entry: &SignedEntry) -> Vec<Op> {
        crate::mock::decode(&entry.entry.payload).map(|(_, _, ops)| ops).unwrap_or_default()
    }
}

impl NodeReplica for pe_replica::ReplicaImpl<pe_replica::PeWorld> {
    fn phase(&self) -> fn(&SignedEntry) -> Phase {
        <pe_replica::PeWorld as pe_replica::WorldModel>::phase
    }
    fn log_ops(&self, _entry: &SignedEntry) -> Vec<Op> {
        Vec::new()
    }
    /// (M2 F6 H2) pe-replica's own floor, the low end of its on-loop rollback window as `sig_points_due` takes it: the
    /// time floor, or a standing swap's frame above it. The source's h plays no part.
    fn rollback_floor(&self, _horizon: Option<Frame>) -> Frame {
        self.floor_frame().max(self.rerun_floor().unwrap_or(Frame(0)))
    }
    fn diag(&self, chain: ChainId, entry: Option<pe_seams::EntryRef>) -> String {
        let frame = self.frame();
        let recorded: Vec<(u64, Option<u64>)> = (self.sig_heads(frame))
            .map(|(f, heads)| (f.0, heads.iter().find(|h| h.chain == chain).map(|h| h.seq)))
            .collect();
        let newest = &recorded[recorded.len().saturating_sub(4)..];
        format!(
            "replica frame {}, floor_frame {}, rerun_floor {:?}, rerun idle {} (job frame {:?}, base {:?}), \
             reruns {:?}, last_rerun {:?}, rerun_status {:?}, sig_counts {:?}, watched entry's outcome {:?}, \
             chain head recorded at the newest signature frames {:?}",
            frame.0,
            self.floor_frame().0,
            self.rerun_floor().map(|f| f.0),
            self.rerun_idle(),
            self.rerun_frame().map(|f| f.0),
            self.rerun_base().map(|f| f.0),
            self.reruns(),
            self.last_rerun().map(|d| (d.base.0, d.frame.0)),
            self.rerun_status(),
            self.sig_counts(),
            entry.and_then(|e| self.outcome(&e)),
            newest
        )
    }
}

pub struct SeamNode<A: Agreement, R: NodeReplica = KvSeamReplica> {
    pub agree: A,
    pub replica: R,
    clock: SessionClock,
    builder: EntryBuilder,
    /// Member keys in node-id order: node `i` is `keys[i - 1]`.
    keys: Vec<MemberKey>,
    log: BTreeMap<TFrame, Vec<KvEntry>>,
    events: Vec<Ev>,
    /// The agreement's entry framing (its test-util codec), so the recorder knows which entries this member holds:
    /// its own and every valid one delivered to it. `None` turns the verdict check off.
    decode: Option<EntryDecoder>,
    held_stamps: BTreeMap<pe_seams::EntryRef, Frame>,
    voided: BTreeSet<pe_seams::EntryRef>,
    /// Frames below the settled frame whose `entries_at` P15 has checked.
    checked_to: u64,
    /// The highest `kept_from` seen: it never goes back.
    kept_seen: u64,
    /// Retention's rotating probe: the last frame it checked, absolute, so a moving `kept_from` doesn't make it skip
    /// frames (design-reviewer).
    probe: u64,
    /// The class each scenario input is signed with (`Class::Edit` unless `with_order` says otherwise).
    class_of: fn(&Op) -> Class,
    /// Raw entries this node submits on its own, by host time (`submit_at`): inputs that are not key-value ops.
    script: Vec<(i64, Class, Vec<u8>)>,
    /// Where each new publication of the replica's view goes, if anywhere (`record_views`).
    views: Option<ViewSink>,
    last_view: Option<Arc<FrameView>>,
    /// (M2 F1) The first present at which the next frame signature may go to S3, and those that went.
    next_sign: Option<Frame>,
    signed: Vec<pe_seams::SigPoint>,
    /// Every signature event S3 raised, in order (the drive loop takes them each tick).
    sig_seen: Vec<pe_seams::SigEvent>,
    /// (S3 v1.22) The highest frame passed to `Agreement::stepped`: this node stamps no entry of its own below it.
    stamp_floor: Frame,
    /// Where the served entries below the settled frame go, if anywhere (`record_final`).
    finals: Option<FinalSink>,
    /// (M2 F6 H) The settled frame last recorded, the served set's heads below `served_to`, each settled frame row's
    /// hash for P3s's probe, and the probe's last frame.
    settled_seen: u64,
    served_heads: BTreeMap<ChainId, (u64, pe_seams::EntryRef)>,
    served_to: u64,
    rows: BTreeMap<u64, (pe_seams::Hash, Vec<(pe_seams::EntryRef, MemberKey)>)>,
    row_probe: u64,
    /// (M2 F6, @engine-architect's oracle after a broken promise) Every served row as recorded, from frame 0; the
    /// served digest last recorded at each frame (`Settled`, then `Reserved`); the lowest stamp of a broken promise
    /// recorded, from which the rows are re-read each tick; and the log versions a change superseded.
    served_rows: BTreeMap<u64, Vec<SignedEntry>>,
    digests: BTreeMap<u64, pe_seams::Hash>,
    breach_from: Option<u64>,
    versions: Vec<crate::sim::LogVersion>,
    /// (M2 F6 H) The signature interval: the replay takes a root at each signature frame.
    sig_interval: u64,
    /// (@engine-architect's L1) The settled frame passed a frame trimmed before it was recorded
    /// (`FinalLog::incomplete`).
    incomplete: bool,
    /// (M2 F6 H2 diagnostic) The chain snapshotted at the node's first `CatchingUp` pair event and at the run's end,
    /// where to, whether the first was taken, and the last tick's time.
    diag: Option<(DiagSink, ChainId)>,
    diag_fired: bool,
    last_now: i64,
    /// (M2 F6 H2 diagnostic) The agreement's counters for each snapshot, if it has any (pe-agree's).
    diag_counters: Option<fn(&A) -> String>,
    /// (M2 F6 H2 diagnostic) The entry whose outcome each snapshot reports, the served count last seen on the chain,
    /// the next periodic snapshot's frame after the first `CatchingUp`, and the snapshots taken.
    diag_entry: Option<pe_seams::EntryRef>,
    diag_served: usize,
    diag_next: u64,
    diag_taken: usize,
    /// This node's id (its key's place in key order, from 1).
    me_id: NodeId,
}

/// The node id of member `key`: its place in key order, from 1.
/// A pair state in the trace's terms.
pub fn pair_trace(s: pe_seams::PairState) -> crate::trace::PairTrace {
    use crate::trace::PairTrace as T;
    match s {
        pe_seams::PairState::Unknown => T::Unknown,
        pe_seams::PairState::InStep { at } => T::InStep { at: at.0 },
        pe_seams::PairState::CatchingUp { last_in_step } => T::CatchingUp { last_in_step: last_in_step.map(|f| f.0) },
        pe_seams::PairState::Desynced { since, roots, .. } => {
            T::Desynced { since: since.0, roots: [roots[0].0, roots[1].0] }
        }
    }
}

pub fn node_of(keys: &[MemberKey], key: &MemberKey) -> NodeId {
    keys.binary_search(key).map_or(0, |i| i as NodeId + 1)
}

/// A short stand-in for an entry's chain position in the local trace: the id's first eight bytes.
pub fn trace_seq(e: &pe_seams::EntryRef) -> u64 {
    u64::from_le_bytes(e.0.0[..8].try_into().unwrap_or_default())
}

fn fault_code(k: FaultKind) -> u16 {
    match k {
        FaultKind::Malformed => 1,
        FaultKind::TooLarge => 2,
        FaultKind::BadSignature => 3,
        FaultKind::WrongLine => 4,
        FaultKind::NotMember => 5,
        FaultKind::Equivocation => 6,
        FaultKind::RateExceeded => 7,
        FaultKind::Protocol => 8,
        FaultKind::StampAhead => 9,
    }
}

impl SeamNode<LockstepAgreement> {
    /// Node `id` (from 1, in key order) of a lockstep session over `keys`, cutting every `cadence_ns`.
    pub fn lockstep(
        keys: &TestKeys,
        id: NodeId,
        template: &Template,
        objects: &[u128],
        rate: SimRate,
        cadence_ns: i64,
    ) -> Self {
        let replica = KvSeamReplica::new(keys.sorted_keys(), template, objects);
        SeamNode::lockstep_over(keys, id, replica, rate, cadence_ns)
    }
}

impl<R: NodeReplica> SeamNode<LockstepAgreement, R> {
    /// Node `id` (from 1, in key order) of a lockstep session over `keys`, cutting every `cadence_ns`, over `replica`.
    pub fn lockstep_over(keys: &TestKeys, id: NodeId, replica: R, rate: SimRate, cadence_ns: i64) -> Self {
        let i = key_index(keys, id);
        let agree = LockstepAgreement::new(keys, i, cadence_ns);
        let mut replica = replica;
        replica.set_sig_interval(agree.sig_interval);
        let mut node = SeamNode::over(agree, keys, i, replica, rate, lockstep_entries);
        node.sig_interval = node.agree.sig_interval;
        node
    }

    /// (M2 F6) This session signs every `interval` frames, for a replica that signs by its own setting (pe-replica's
    /// `sig_every` rounded to its cut grid): the mock checks signatures against it, and the replay takes its roots
    /// there.
    #[must_use]
    pub fn with_sig_interval(mut self, interval: u64) -> Self {
        self.agree.sig_interval = interval;
        self.replica.set_sig_interval(interval);
        self.sig_interval = interval;
        self
    }
}

impl<R: NodeReplica> SeamNode<pe_agree::Node, R> {
    /// Node `id` (from 1, in key order) of a pe-agree session over `keys`, configured by `cfg` (its members must be
    /// `keys`'s, sorted: [`agree_config`] gives them), over `replica`. The signature interval is `cfg`'s, at `rate`.
    pub fn agree_over(keys: &TestKeys, id: NodeId, cfg: pe_agree::NodeConfig, replica: R, rate: SimRate) -> Self {
        let i = key_index(keys, id);
        let interval = pe_seams::sig_interval(cfg.sig_every, cfg.cut_every(rate.hz()));
        let agree = pe_agree::Node::new(cfg, Box::new(keys.signer(i)), Box::new(keys.clone()), HostTime(0));
        let mut replica = replica;
        replica.set_sig_interval(interval);
        let mut node = SeamNode::over(agree, keys, i, replica, rate, agree_entries);
        node.sig_interval = interval;
        node
    }
}

/// The index in `keys` of node `id`, the `id`-th member in key order (from 1).
fn key_index(keys: &TestKeys, id: NodeId) -> usize {
    let sorted = keys.sorted_keys();
    let key = sorted[(id as usize).saturating_sub(1)];
    (0..keys.len()).find(|&j| keys.key(j) == key).unwrap_or(0)
}

impl<A: Agreement, R: NodeReplica> SeamNode<A, R> {
    /// A node over `agree`, whose member is `keys`'s `i`-th key.
    fn over(agree: A, keys: &TestKeys, i: usize, replica: R, rate: SimRate, decode: EntryDecoder) -> Self {
        SeamNode {
            agree,
            replica,
            clock: SessionClock { rate, start: HostTime(0) },
            builder: EntryBuilder::new(keys, i),
            keys: keys.sorted_keys(),
            log: BTreeMap::new(),
            events: Vec::new(),
            decode: Some(decode),
            held_stamps: BTreeMap::new(),
            voided: BTreeSet::new(),
            checked_to: 0,
            kept_seen: 0,
            probe: 0,
            class_of: |_| Class::Edit,
            script: Vec::new(),
            views: None,
            last_view: None,
            finals: None,
            settled_seen: 0,
            served_heads: BTreeMap::new(),
            served_to: 0,
            rows: BTreeMap::new(),
            row_probe: 0,
            served_rows: BTreeMap::new(),
            digests: BTreeMap::new(),
            breach_from: None,
            versions: Vec::new(),
            incomplete: false,
            diag: None,
            diag_fired: false,
            last_now: 0,
            diag_counters: None,
            diag_entry: None,
            diag_served: 0,
            diag_next: 0,
            diag_taken: 0,
            me_id: node_of(&keys.sorted_keys(), &keys.key(i)),
            sig_interval: 0,
            next_sign: None,
            signed: Vec::new(),
            sig_seen: Vec::new(),
            stamp_floor: Frame(0),
        }
    }
}

impl<R: NodeReplica> SeamNode<pe_agree::Node, R> {
    /// (M2 F6 H2 diagnostic) [`Self::with_chain_diag`], with pe-agree's shed, unchecked, deferred and held counts in
    /// each snapshot.
    #[must_use]
    pub fn with_agree_diag(mut self, sink: DiagSink, chain: ChainId) -> Self {
        self.diag = Some((sink, chain));
        self.diag_counters = Some(|a: &pe_agree::Node| {
            let (unchecked, unchecked_shed) = a.unchecked_state();
            format!(
                "shed_entries {}, unchecked {unchecked}, unchecked_shed {unchecked_shed}, deferred {}, held {}, \
                 backlog {}",
                a.shed_entries(),
                a.deferred_entries(),
                a.held_entries(),
                a.backlog()
            )
        });
        self
    }
}

impl<A: Agreement, R: NodeReplica> SeamNode<A, R> {
    /// This node submits `payload` as a `class` entry, stamped with its frame at host time `at`, on its first tick at
    /// or after `at`: how a scenario gives a node inputs that are not key-value ops (pe-world's edits).
    #[must_use]
    pub fn submit_at(mut self, at: i64, class: Class, payload: Vec<u8>) -> Self {
        let i = self.script.partition_point(|s| s.0 <= at);
        self.script.insert(i, (at, class, payload));
        self
    }

    /// This node records in `sink` the entries it serves below its settled frame, in served order.
    #[must_use]
    pub fn record_final(mut self, sink: FinalSink) -> Self {
        self.finals = Some(sink);
        self
    }

    /// (M2 F6 H2 diagnostic) This node records `chain` as it holds and serves it ([`ChainSnapshot`]) in `sink`: at its
    /// first `CatchingUp` pair event, and at the run's end.
    #[must_use]
    pub fn with_chain_diag(mut self, sink: DiagSink, chain: ChainId) -> Self {
        self.diag = Some((sink, chain));
        self
    }

    /// (M2 F6 H2 diagnostic) Each snapshot also reports `entry`'s outcome on the replica.
    #[must_use]
    pub fn with_diag_entry(mut self, entry: pe_seams::EntryRef) -> Self {
        self.diag_entry = Some(entry);
        self
    }

    /// This node records each new publication of its replica's view in `sink`, after the tick that made it.
    #[must_use]
    pub fn record_views(mut self, sink: ViewSink) -> Self {
        self.views = Some(sink);
        self
    }
}

impl<A: Agreement> SeamNode<A, KvSeamReplica> {
    /// A two-phase world: each scenario input is signed with `class_of`'s class, and the replica applies a frame's
    /// entries in `phase` order (coordinator). Both read only the entry, as the ruling requires.
    #[must_use]
    pub fn with_order(mut self, class_of: fn(&Op) -> Class, phase: fn(&SignedEntry) -> Phase) -> Self {
        self.class_of = class_of;
        self.replica = self.replica.with_phase(phase);
        self
    }
}

impl<A: Agreement, R: NodeReplica> SeamNode<A, R> {
    fn frame_at(&self, now: i64) -> u64 {
        self.clock.frame_at(HostTime(now)).map_or(0, |f| f.0)
    }

    /// Signs and submits one entry stamped with this node's frame at `now`; a refused one is dropped.
    fn submit(&mut self, now: i64, class: Class, payload: bytes::Bytes) {
        // Never below the frame told to S3 through `stepped` (S3 v1.22's promise), as pe-app's loop keeps it.
        let stamp = Frame(self.frame_at(now)).max(self.stamp_floor);
        let mut b = self.builder.clone();
        let entry = b.next_unsigned(class, stamp, payload);
        if let Ok(signed) = self.agree.submit(entry) {
            self.held_stamps.insert(signed.id(), signed.entry.stamp);
            self.builder = b;
        }
    }

    /// Records the replica's view if it was published again since the last one recorded.
    fn record_view(&mut self, now: i64) {
        let Some(sink) = &self.views else { return };
        let v = self.replica.view();
        if self.last_view.as_ref().is_some_and(|l| Arc::ptr_eq(l, &v)) {
            return;
        }
        if let Ok(mut s) = sink.lock() {
            s.push((now, Arc::clone(&v)));
        }
        self.last_view = Some(v);
    }

    /// P15's check of `entries_at` below the settled frame: no entry S3 voided is served there. A frame no longer kept
    /// (S3 v1.2) holds nothing to check.
    fn check_applied(&mut self) {
        let Some(h) = self.agree.horizon() else { return };
        for f in self.checked_to..h.0 {
            for e in self.agree.entries_at(Frame(f)).into_iter().flatten() {
                if self.voided.contains(&e.id()) {
                    let detail = format!("frame {f} below settled frame {} serves a voided entry", h.0);
                    self.events.push(Ev::Breach { rule: "entries_at", detail });
                }
            }
        }
        self.checked_to = self.checked_to.max(h.0);
    }

    /// P15's retention lines (S3 v1.2): `kept_from` never goes back, and it is truthful: `entries_at` answers for
    /// it, for the settled frame's predecessor, and for one frame above it and below `present` that rotates each step
    /// (design-reviewer). (That nothing
    /// at or above the floor is trimmed except past the time cap needs the cap, which is S3's own: pe-agree's
    /// conformance target checks it.)
    fn check_retention(&mut self, present: u64) {
        let kept = self.agree.kept_from().0;
        if kept < self.kept_seen {
            let detail = format!("went back from {} to {kept}", self.kept_seen);
            self.events.push(Ev::Breach { rule: "kept_from", detail });
        }
        self.kept_seen = self.kept_seen.max(kept);
        let last = self.agree.horizon().map(|h| h.0.saturating_sub(1));
        // Every frame from `kept_from` to the present is promised, settled or not: one more of them each step.
        let between = next_probe(self.probe, kept, present);
        if let Some(f) = between {
            self.probe = f;
        }
        for f in std::iter::once(kept).chain(last).chain(between) {
            if f >= kept && f < present && self.agree.entries_at(Frame(f)).is_none() {
                let detail = format!("frame {f} is at or above kept_from {kept} but no longer kept");
                self.events.push(Ev::Breach { rule: "kept_from", detail });
            }
        }
    }

    /// One drive step: advance, record the settled frame, sign the next frame due.
    fn drive(&mut self, now: i64) {
        let present = Frame(self.frame_at(now) + 1);
        self.check_retention(present.0);
        let adv = self.replica.advance(present, &mut self.agree);
        if let Some(f) = adv.rolled_back_to {
            self.events.push(Ev::RolledBack { frame: f.0 });
        }
        self.pump();
        // (M2 F6 H) The settled frame first, so a signature below it never precedes its `Settled` in the trace.
        self.record_settled();
        // (M2 F1) The replica's next frame signature due goes to S3's `sign_frame`, at most `SIGNS_PER_SECOND` a second
        // at the session's rate, as pe-replica's driver does. A replica without signatures has none due.
        if self.next_sign.is_none_or(|n| present >= n)
            && let Some(point) = self.replica.sig_points_due(self.agree.horizon(), 1, &self.agree).into_iter().next()
        {
            self.agree.sign_frame(point);
            self.signed.push(point);
            if self.diag.is_some() && self.signed.len() <= 12 {
                self.snapshot_at("signed", Some(point.frame.0));
            }
            self.next_sign = Some(Frame(present.0 + pe_replica::drive::sign_gap(self.clock.rate.hz())));
            let floor = self.replica.rollback_floor(self.agree.horizon()).0;
            self.events.push(Ev::SigRoot { frame: point.frame.0, digest: point.digest.0, root: point.root.0, floor });
        }
        let mut catching_up = false;
        for e in self.agree.sig_events() {
            if let pe_seams::SigEvent::Pair(v) = e {
                let (a, b) = (node_of(&self.keys, &v.a), node_of(&self.keys, &v.b));
                catching_up |= matches!(v.state, pe_seams::PairState::CatchingUp { .. });
                self.events.push(Ev::Pair { a, b, state: pair_trace(v.state) });
            }
            self.sig_seen.push(e);
        }
        let second = u64::from(self.clock.rate.hz());
        if catching_up && !self.diag_fired && self.diag.is_some() {
            self.diag_fired = true;
            self.diag_next = present.0 + second;
            self.diag_served = self.diag_served_count();
            self.snapshot_chain("first CatchingUp");
        } else if self.diag_fired && self.diag_taken < 30 {
            // (M2 F6 H2 diagnostic) After the first CatchingUp: on each change of the chain's served count, and every
            // second, up to 30 snapshots.
            let served = self.diag_served_count();
            if served != self.diag_served {
                self.diag_served = served;
                self.diag_taken += 1;
                self.snapshot_chain("served changed");
            } else if present.0 >= self.diag_next {
                self.diag_next = present.0 + second;
                self.diag_taken += 1;
                self.snapshot_chain("each second");
            }
        }
    }

    /// (M2 F6 H2 diagnostic) How many of the diagnosed chain's entries the source serves now.
    fn diag_served_count(&self) -> usize {
        let Some((_, chain)) = &self.diag else { return 0 };
        let kept = self.agree.kept_from().0;
        let present = self.frame_at(self.last_now) + 1;
        (kept..present)
            .map(|f| self.agree.entries_at(Frame(f)).unwrap_or(&[]).iter().filter(|e| e.entry.chain == *chain).count())
            .sum()
    }

    /// (M2 F6 H2 diagnostic) Records the diagnosed chain as this node holds and serves it now.
    fn snapshot_chain(&self, what: &'static str) {
        self.snapshot_at(what, None);
    }

    /// [`Self::snapshot_chain`], at a signature of frame `sig` if any: also the chain's seqs served below it.
    fn snapshot_at(&self, what: &'static str, sig: Option<u64>) {
        let Some((sink, chain)) = &self.diag else { return };
        let mut held: Vec<u64> = (self.agree.entries_past(&[], Frame(u64::MAX)).unwrap_or_default().into_iter())
            .filter(|(c, _, _)| c == chain)
            .map(|(_, seq, _)| seq)
            .collect();
        held.sort_unstable();
        held.dedup();
        let kept = self.agree.kept_from().0;
        let present = self.frame_at(self.last_now) + 1;
        let mut served: Vec<u64> = (kept..present)
            .flat_map(|f| self.agree.entries_at(Frame(f)).unwrap_or(&[]).to_vec())
            .filter(|e| e.entry.chain == *chain)
            .map(|e| e.entry.seq)
            .collect();
        served.sort_unstable();
        served.dedup();
        let below_sig = sig.map_or_else(Vec::new, |f| {
            let mut v: Vec<u64> = (kept..f)
                .flat_map(|g| self.agree.entries_at(Frame(g)).unwrap_or(&[]).to_vec())
                .filter(|e| e.entry.chain == *chain)
                .map(|e| e.entry.seq)
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        });
        let counters = self.diag_counters.map(|c| c(&self.agree)).unwrap_or_default();
        let replica = self.replica.diag(*chain, self.diag_entry);
        let snap = ChainSnapshot {
            sig_frame: sig,
            below_sig,
            counters,
            replica,
            at: self.last_now,
            node: self.me_id,
            what,
            kept_from: kept,
            settled: self.agree.horizon().map(|h| h.0),
            present,
            held,
            served,
        };
        if let Ok(mut s) = sink.lock() {
            s.push(snap);
        }
    }

    /// (M2 F6 H) Records the settled frame when the source's horizon rises, with the served set's digest below it, and
    /// re-reads one settled row on a rotating probe: a row below the settled frame that serves another set is P3s's
    /// `Unsettled`.
    fn record_settled(&mut self) {
        let Some(h) = self.agree.horizon() else { return };
        let kept = self.agree.kept_from().0;
        let row_hash = served_row;
        if self.served_to == 0 {
            // Frame 0 is a signature frame: the replay's root there is the genesis state.
            self.log.entry(0).or_default();
        }
        if h.0 > self.settled_seen {
            while self.served_to < h.0 {
                let f = self.served_to;
                let rows = self.agree.entries_at(Frame(f));
                // (@engine-architect's L1) A settled frame the source doesn't answer for: at or above `kept_from` it
                // breaks the source's contract; below it, h passed a frame trimmed before this node recorded it, and
                // the log lacks its entries.
                if rows.is_none() {
                    if f >= kept {
                        let detail =
                            format!("settled frame {f} is at or above kept_from {kept}, and entries_at has none");
                        self.events.push(Ev::Breach { rule: "served", detail });
                    } else if !self.incomplete {
                        self.incomplete = true;
                        if let Some(Ok(mut log)) = self.finals.as_ref().map(|s| s.lock()) {
                            log.incomplete = true;
                        }
                    }
                }
                for e in rows.unwrap_or(&[]) {
                    let c = e.entry.chain;
                    if self.served_heads.get(&c).is_none_or(|&(s, _)| s < e.entry.seq) {
                        self.served_heads.insert(c, (e.entry.seq, e.id()));
                    }
                }
                // The log P2s replays: the served entries in apply order, each in its frame's row (an entry stamped
                // `s` is the replay's frame `s + 1`), and a row at each signature frame, where the replay takes a root.
                let served: Vec<SignedEntry> = rows.map(<[SignedEntry]>::to_vec).unwrap_or_default();
                if let Some(Ok(mut log)) = self.finals.as_ref().map(|s| s.lock()) {
                    log.entries.extend(served.iter().cloned());
                }
                self.served_rows.insert(f, served.clone());
                for e in pe_replica::apply_order(&served, self.replica.phase()) {
                    let author = node_of(&self.keys, &e.entry.author);
                    let ops = self.replica.log_ops(e);
                    self.log.entry(f + 1).or_default().extend(ops.into_iter().map(|op| KvEntry { author, op }));
                }
                if pe_seams::is_sig_frame(Frame(f + 1), self.sig_interval) {
                    self.log.entry(f + 1).or_default();
                }
                if f >= kept {
                    self.rows.insert(f, row_hash(rows));
                }
                self.served_to += 1;
                // At each signature frame passed, the served set below it too, so P4s compares members at frames
                // they share whatever steps their settled frames rose by.
                let at = self.served_to;
                if at < h.0 && at > self.settled_seen && pe_seams::is_sig_frame(Frame(at), self.sig_interval) {
                    let served = pe_seams::set_digest(self.served_heads.iter().map(|(c, &(s, id))| (*c, s, id)));
                    self.digests.insert(at, served);
                    self.events.push(Ev::Settled { frame: at, served: served.0 });
                }
            }
            let served = pe_seams::set_digest(self.served_heads.iter().map(|(c, &(s, id))| (*c, s, id)));
            self.settled_seen = h.0;
            self.digests.insert(h.0, served);
            self.events.push(Ev::Settled { frame: h.0, served: served.0 });
        } else if h.0 < self.settled_seen {
            let detail = format!("the horizon went back from {} to {}", self.settled_seen, h.0);
            self.events.push(Ev::Breach { rule: "horizon", detail });
        }
        self.rows = self.rows.split_off(&kept);
        self.reread_after_breach(kept);
        if let Some(f) = next_probe(self.row_probe, kept.saturating_sub(1), self.settled_seen) {
            self.row_probe = f;
            if let Some((was, was_ids)) = self.rows.get(&f) {
                let (now, now_ids) = row_hash(self.agree.entries_at(Frame(f)));
                if now != *was {
                    let mut added: Vec<NodeId> = (now_ids.iter())
                        .filter(|x| !was_ids.contains(x))
                        .map(|(_, a)| node_of(&self.keys, a))
                        .collect();
                    added.sort_unstable();
                    added.dedup();
                    let (removed, reordered) = row_change(&self.keys, was_ids, &now_ids);
                    self.events.push(Ev::Unsettled { frame: f, was: was.0, now: now.0, added, removed, reordered });
                    self.rows.insert(f, (now, now_ids));
                }
            }
        }
    }

    /// (M2 F6, @engine-architect's oracle after a broken promise) Once a broken promise or an equivocation is recorded
    /// at stamp s, the served rows from s (or `kept_from`) up to the settled frame are re-read every tick. A row that
    /// changed supersedes the log (its version is kept for P2s), raises `Unsettled` with the authors it adds and
    /// removes (P3s's narrow exemption decides it), and re-records the served digest at each frame above it that had
    /// one (`Reserved`, for P4s); the served heads are then rebuilt from the rows.
    fn reread_after_breach(&mut self, kept: u64) {
        let Some(s) = self.breach_from else { return };
        let ids = |rows: &[SignedEntry]| rows.iter().map(SignedEntry::id).collect::<Vec<_>>();
        let changed: Vec<(u64, Vec<SignedEntry>)> = (s.max(kept)..self.served_to)
            .filter_map(|f| {
                let now = self.agree.entries_at(Frame(f))?;
                let was = self.served_rows.get(&f).map_or(&[][..], Vec::as_slice);
                (ids(now) != ids(was)).then(|| (f, now.to_vec()))
            })
            .collect();
        let Some(&(low, _)) = changed.first() else { return };
        self.versions.push(crate::sim::LogVersion {
            log: self.log.iter().map(|(&f, e)| (f, e.clone())).collect(),
            digests: self.digests.iter().map(|(&f, h)| (f, h.0)).collect(),
        });
        for (f, now) in changed {
            let was = self.served_rows.insert(f, now.clone()).unwrap_or_default();
            let was_ids = ids(&was);
            let mut added: Vec<NodeId> = (now.iter())
                .filter(|e| !was_ids.contains(&e.id()))
                .map(|e| node_of(&self.keys, &e.entry.author))
                .collect();
            added.sort_unstable();
            added.dedup();
            let (was_hash, was_rows) = served_row(Some(was.as_slice()));
            let (now_hash, now_ids) = served_row(Some(now.as_slice()));
            let (removed, reordered) = row_change(&self.keys, &was_rows, &now_ids);
            self.events.push(Ev::Unsettled { frame: f, was: was_hash.0, now: now_hash.0, added, removed, reordered });
            if self.rows.contains_key(&f) {
                self.rows.insert(f, (now_hash, now_ids));
            }
            let row: Vec<KvEntry> = (pe_replica::apply_order(&now, self.replica.phase()).into_iter())
                .flat_map(|e| {
                    let author = node_of(&self.keys, &e.entry.author);
                    self.replica.log_ops(e).into_iter().map(move |op| KvEntry { author, op })
                })
                .collect();
            self.log.insert(f + 1, row);
        }
        if let Some(Ok(mut log)) = self.finals.as_ref().map(|s| s.lock()) {
            log.entries = self.served_rows.values().flatten().cloned().collect();
        }
        // (@neon-reviewer) The served heads afresh from the rows: a fork rule's choice can replace an entry at a seq a
        // head names, and a head kept from before would give a stale digest once h rises again.
        self.served_heads.clear();
        for e in self.served_rows.range(..self.served_to).flat_map(|(_, r)| r) {
            if self.served_heads.get(&e.entry.chain).is_none_or(|&(q, _)| q < e.entry.seq) {
                self.served_heads.insert(e.entry.chain, (e.entry.seq, e.id()));
            }
        }
        let frames: Vec<u64> = self.digests.range(low + 1..).map(|(&f, _)| f).collect();
        for f in frames {
            let mut heads: BTreeMap<ChainId, (u64, pe_seams::EntryRef)> = BTreeMap::new();
            for e in self.served_rows.range(..f).flat_map(|(_, r)| r) {
                if heads.get(&e.entry.chain).is_none_or(|&(q, _)| q < e.entry.seq) {
                    heads.insert(e.entry.chain, (e.entry.seq, e.id()));
                }
            }
            let served = pe_seams::set_digest(heads.iter().map(|(c, &(q, id))| (*c, q, id)));
            if self.digests.insert(f, served) != Some(served) {
                self.events.push(Ev::Reserved { frame: f, served: served.0 });
            }
        }
    }

    /// (M2 F1) The frame signatures this node passed to S3, in order.
    pub fn signed(&self) -> &[pe_seams::SigPoint] {
        &self.signed
    }

    /// (M2 F6) Every signature event S3 raised so far, in order: the drive loop takes them from S3 each tick.
    pub fn sig_events_seen(&self) -> &[pe_seams::SigEvent] {
        &self.sig_seen
    }

    /// Takes the agreement's events into the recorder's buffer (the trace's seam events).
    fn pump(&mut self) {
        for e in self.agree.events() {
            match e {
                AgreeEvent::Voided { entry, author, reason, .. } => {
                    self.voided.insert(entry);
                    let stamp = self.held_stamps.get(&entry);
                    if self.decode.is_some() && stamp.is_none() {
                        // A verdict on an entry this member does not hold (S3 v1.1, per member).
                        let detail = "void of an entry not held".to_string();
                        self.events.push(Ev::Breach { rule: "verdict", detail });
                    }
                    // The source must return the reported reason while it keeps the entry's frame (S2 v1.6).
                    let said = self.agree.void_reason(&entry);
                    let frame_trimmed = stamp.is_some_and(|&frame| frame < self.agree.kept_from());
                    if said != Some(reason) && !(said.is_none() && frame_trimmed) {
                        let detail = format!("void_reason answers {said:?} for an entry voided {reason:?}");
                        self.events.push(Ev::Breach { rule: "void_reason", detail });
                    }
                    self.events.push(Ev::Voided {
                        entry: TraceEntry { author: node_of(&self.keys, &author), seq: trace_seq(&entry) },
                        by: None,
                        reason: reason as u16,
                    });
                }
                AgreeEvent::Refused { entry, author, kind } => self.events.push(Ev::Refused {
                    entry: TraceEntry { author: node_of(&self.keys, &author), seq: trace_seq(&entry) },
                    reason: fault_code(kind),
                }),
                AgreeEvent::Paused { at } => self.events.push(Ev::Paused { frame: at.0 }),
                // (M2 F6, the coordinator's ruling) An author signed an entry below the next-stamp frame
                // it announced: P3s exempts a settled row it changes, at or above that entry's stamp.
                // (M2 F6, the coordinator's ruling on a hostile fork) An author equivocated: the fork rule's choice may
                // replace the losing branch in a settled row, at or above the forked seq's stamp.
                AgreeEvent::Equivocation { author, chain, seq } => {
                    let stamp = (self.agree.entries_past(&[], Frame(u64::MAX)).unwrap_or_default().into_iter())
                        .filter(|(c, q, _)| *c == chain && *q == seq)
                        .map(|(_, _, f)| f.0)
                        .min()
                        // (@neon-reviewer) A forked seq the source no longer reads back exempts nothing.
                        .unwrap_or(u64::MAX);
                    self.breach_from = Some(self.breach_from.map_or(stamp, |s| s.min(stamp)));
                    self.events.push(Ev::Equivocation { author: node_of(&self.keys, &author), seq, stamp });
                }
                AgreeEvent::BrokenPromise { author, stamp, .. } => {
                    self.breach_from = Some(self.breach_from.map_or(stamp.0, |s| s.min(stamp.0)));
                    self.events.push(Ev::BrokenPromise { author: node_of(&self.keys, &author), stamp: stamp.0 });
                }
                // Faults reach the trace from `receive`'s result; the rest is not in the local trace yet.
                _ => {}
            }
        }
    }
}

impl<A: Agreement, R: NodeReplica> NodeUnderTest for SeamNode<A, R> {
    fn input(&mut self, now: i64, op: Op) {
        let class = (self.class_of)(&op);
        self.submit(now, class, payload(&[op]));
    }

    fn receive(&mut self, now: i64, from: NodeId, bytes: &[u8]) -> Result<(), Fault> {
        let Some(&peer) = (from as usize).checked_sub(1).and_then(|i| self.keys.get(i)) else {
            return Err(Fault { author: from, reason: fault_code(FaultKind::NotMember) });
        };
        let keys = &self.keys;
        let r = self
            .agree
            .receive(peer, Lane::Action, bytes, HostTime(now))
            .map_err(|f| Fault { author: f.author.map_or(from, |a| node_of(keys, &a)), reason: fault_code(f.kind) });
        if r.is_ok()
            && let Some(d) = self.decode
        {
            for e in d(bytes) {
                self.held_stamps.insert(e.id(), e.entry.stamp);
            }
        }
        r
    }

    fn at_end(&mut self) {
        self.snapshot_chain("end");
    }

    fn tick(&mut self, now: i64) -> Vec<Out> {
        self.last_now = now;
        let due = self.script.partition_point(|s| s.0 <= now);
        let due: Vec<_> = self.script.drain(..due).collect();
        for (_, class, bytes) in due {
            self.submit(now, class, bytes.into());
        }
        // (S3 v1.22) The replica's stepped frame first, as pe-app's loop does: S3 announces it as this member's next
        // stamp, which lets the others' h pass an idle member, and reports it in `Progress`.
        let stepped = self.replica.frame();
        self.stamp_floor = self.stamp_floor.max(stepped);
        self.agree.stepped(stepped);
        let outs = self.agree.tick(HostTime(now), &self.clock);
        self.drive(now);
        self.record_view(now);
        outs.into_iter()
            .map(|o| Out { to: node_of(&self.keys, &o.to), lane: o.lane, bytes: o.bytes.to_vec() })
            .collect()
    }

    fn drain(&mut self) -> Vec<Ev> {
        self.pump();
        self.check_applied();
        std::mem::take(&mut self.events)
    }

    fn final_entries(&self) -> Vec<(TFrame, Vec<KvEntry>)> {
        self.log.iter().map(|(&f, e)| (f, e.clone())).collect()
    }

    fn log_complete(&self) -> bool {
        !self.incomplete
    }

    fn log_versions(&self) -> Vec<crate::sim::LogVersion> {
        if self.versions.is_empty() {
            return Vec::new();
        }
        let mut all = self.versions.clone();
        all.push(crate::sim::LogVersion {
            log: self.log.iter().map(|(&f, e)| (f, e.clone())).collect(),
            digests: self.digests.iter().map(|(&f, h)| (f, h.0)).collect(),
        });
        all
    }

    fn end_pairs(&self) -> Vec<(NodeId, NodeId, crate::trace::PairTrace)> {
        self.agree
            .pair_states()
            .into_iter()
            .map(|v| (node_of(&self.keys, &v.a), node_of(&self.keys, &v.b), pair_trace(v.state)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::next_probe;

    #[test]
    fn the_probe_visits_every_frame_while_kept_from_moves_under_it() {
        // A steady cap: kept_from and the present each move one frame a step. An offset from kept_from would advance
        // two frames a step and skip every other one (design-reviewer).
        let (mut last, mut seen) = (0, Vec::new());
        for step in 0..10u64 {
            let (kept, present) = (step, step + 40);
            last = next_probe(last, kept, present).unwrap_or(last);
            seen.push(last);
        }
        assert_eq!(seen, (1..=10).collect::<Vec<u64>>());
        // It wraps to kept + 1 at the present, and has nothing to probe when no frame lies between.
        assert_eq!(next_probe(39, 5, 40), Some(6));
        assert_eq!(next_probe(0, 5, 6), None);
    }
}
