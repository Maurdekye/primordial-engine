//! The run's trace: what every node did, stamped with global time (DESIGN.md 3.2, 5.3).
//!
//! The property checkers read only this. The event names follow the agreed TraceEvent vocabulary (DESIGN.md 10,
//! S3.8), but the types here are local stand-ins until pe-seams v0 carries `TraceEvent`. The recorder's own events
//! (`ReplicaRoot`, `Restore`, `Panicked`) come from the harness, not from code under test.

use std::collections::{BTreeMap, BTreeSet};

use crate::clock::Nanos;

pub type Node = u32;
pub type Frame = u64;
pub type Line = u64;
pub type Height = u64;
pub type Hash = [u8; 32];

/// One entry, named by its author's chain position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntryRef {
    pub author: Node,
    pub seq: u64,
}

/// A pair's state as the trace keeps it (pe-seams' `PairState`, with frames as numbers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairTrace {
    Unknown,
    InStep { at: Frame },
    CatchingUp { last_in_step: Option<Frame> },
    Desynced { since: Frame, roots: [Hash; 2] },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ev {
    /// (M2 F6 H) The node's settled frame (the source's horizon h) rose to `frame`. `served`: the set digest of the
    /// entries the source serves below it (pe-seams' `set_digest`, from each chain's last served entry).
    Settled { frame: Frame, served: Hash },
    /// (M2 F6 H) Recorder: the source's rows below the settled frame changed. A frame `frame` below it, re-read on a
    /// rotating probe, now serves another set (`was`, `now`: hashes of its entry ids). `added` and `removed`: the
    /// authors of the entries it serves now and didn't then, and the other way; `reordered`: the entries it still
    /// serves are no longer in their order. P3s forbids it, unless a recorded broken promise or equivocation covers
    /// it.
    Unsettled { frame: Frame, was: Hash, now: Hash, added: Vec<Node>, removed: Vec<Node>, reordered: bool },
    /// (M2 F6, the coordinator's ruling) S3 recorded that `author` broke its stamping promise: it signed
    /// an entry stamped `stamp`, below a next-stamp frame it had announced. Shown to admins as misbehaviour; the
    /// remedy is a kick. A settled row at or above `stamp` may change through that author's entries (P3s).
    BrokenPromise { author: Node, stamp: Frame },
    /// (M2 F6, the coordinator's ruling on a hostile fork) S3 recorded that `author` equivocated: two entries at seq
    /// `seq` of one chain, the forked seq's entries stamped `stamp` (the lowest). The fork rule's choice may then
    /// replace
    /// the losing branch in a settled row, at or above `stamp` (P3s).
    Equivocation { author: Node, seq: u64, stamp: Frame },
    /// (M2 F6, @engine-architect's oracle after a broken promise) Recorder: after a `BrokenPromise`, the node's served
    /// set below signature frame `frame` changed, and `served` is its digest now (it was `Settled`'s, or an earlier
    /// `Reserved`'s). P4s compares the members' latest digests at such a frame.
    Reserved { frame: Frame, served: Hash },
    /// (M2 F6 H) The node signed its state at `frame`: the set digest of the entries it applied below it, and its root.
    /// `floor`: its rollback floor when it signed (no rollback reaches below it): note 2.3's rule 1 signs a frame only
    /// once it is at or below the floor (pe-replica: present - min(D_on, D_cap); the kv stand-in: the source's h).
    SigRoot { frame: Frame, digest: Hash, root: Hash, floor: Frame },
    /// (M2 F6 H) The node's frame signatures report pair (`a` < `b`, node ids) in `state`.
    Pair { a: Node, b: Node, state: PairTrace },
    /// pe-agree: a cut became final at this node. `cut` is the cut's hash; `root` its state hash.
    Final { line: Line, height: Height, frame: Frame, cut: Hash, root: Hash },
    /// pe-agree: an entry is void, decided by the named final cut. `None` means it was decided some other way, which
    /// P4 forbids.
    Voided { entry: EntryRef, by: Option<(Line, Height)>, reason: u16 },
    /// pe-agree or the replica: an input refused, naming its author.
    Refused { entry: EntryRef, reason: u16 },
    /// pe-agree: `receive` returned a fault naming an author.
    Fault { author: Node, reason: u16 },
    /// pe-agree: a frame at which the node did not apply local input or step. Must never happen (P8).
    Paused { frame: Frame },
    /// Recorder: the replica's root after stepping to `frame`.
    ReplicaRoot { frame: Frame, root: Hash },
    /// Recorder: the replica's floor moved to `frame`. That is the frame of the newest final cut whose entries this
    /// node holds in full (`EntrySource::final_cut`). It can lag the line's `Final`: a non-voter can learn that a
    /// cut is final before all its entries arrive (engine-architect).
    Floor { frame: Frame },
    /// Recorder: the replica answered `Damaged` for the cut at `frame` (S3 v1.2): a frame the root needs, at or above
    /// the floor, is no longer kept. The floor stays, and rung 2 is due. Once per cut. (Its calls, `root_at_cut` and
    /// `finalize`, went with F6's cut retirement, 2026-12-17.)
    Damaged { frame: Frame },
    /// Recorder: an `Advance` rolled back to `frame` (`Advance.rolled_back_to`) and replayed forward from it.
    RolledBack { frame: Frame },
    /// Recorder: the entry source broke its contract (P15, P15s); `rule` names the call that showed it. With the vote
    /// (P15): it handed over a `final_cut` while the member lacked an entry the cut names, a final cut's height went
    /// back, or `entries_at` below the final frame held an entry the final cut does not cover or has voided. Without
    /// it (P15s): `entries_at`, `kept_from` or the served set broke S3's answer, or the horizon went back. Either
    /// way, a void reported (`verdict`, `void_reason`) for an entry it does not hold. All per member (S3 v1.1): never
    /// an ordering across members.
    Breach { rule: &'static str, detail: String },
    /// Recorder: a call into code under test panicked.
    Panicked { call: String, message: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub at: Nanos,
    pub node: Node,
    pub ev: Ev,
}

/// An invalid input that an adversary sent to a node (garbage, forged, foreign, beyond the rate, equivocating).
/// Legal behaviour on the wire is not listed (P6 is scoped to invalid inputs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidInput {
    pub at: Nanos,
    pub author: Node,
    pub to: Node,
    pub label: String,
}

#[derive(Clone, Debug, Default)]
pub struct Trace {
    /// The nodes the scenario did not make faulty.
    pub honest: BTreeSet<Node>,
    /// Nodes whose replica the scenario corrupted on purpose, with the window in which P1 leaves them out of the
    /// root comparison: from the corruption until its repair is due (P1, P12).
    pub corrupted: BTreeMap<Node, (Nanos, Nanos)>,
    pub records: Vec<Record>,
    pub invalid_inputs: Vec<InvalidInput>,
}

impl Trace {
    pub fn push(&mut self, at: Nanos, node: Node, ev: Ev) {
        self.records.push(Record { at, node, ev });
    }

    pub fn of(&self, node: Node) -> impl Iterator<Item = &Record> {
        self.records.iter().filter(move |r| r.node == node)
    }

    pub fn excused(&self, node: Node, at: Nanos) -> bool {
        self.corrupted.get(&node).is_some_and(|&(from, until)| at >= from && at < until)
    }
}
