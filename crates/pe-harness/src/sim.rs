//! The runner (DESIGN.md 3.2, 4): one session over the network model, driven to the end of its scenario, writing
//! the trace that the checkers read.
//!
//! The runner drives anything that implements [`NodeUnderTest`]: a node made of an agreement, a replica and the
//! rollback driver. Until pe-seams v0, the only one is the mock [`crate::mock::LockstepNode`]. With the seams, a
//! node is pe-agree (S3) plus a replica (S2) plus the shared driver, and this runner stays as it is.
//!
//! Each step, in order: deliveries that are due, scenario faults, plan inputs, `tick`, then the node's events into
//! the trace. Every call into a node is wrapped in `catch_unwind`. A panic is recorded (P6), and that node is not
//! driven again.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::clock::{LocalClock, MS, Nanos};
use crate::kv::{KvEntry, KvReplica, Op};
use crate::net::{Lane, LinkCfg, Net, NodeId, Partition};
use crate::trace::{Ev, Frame, Hash, InvalidInput, Line, Trace};

/// A fault a node reports from `receive`, naming the author it blames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub author: NodeId,
    pub reason: u16,
}

/// One outgoing message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Out {
    pub to: NodeId,
    pub lane: Lane,
    pub bytes: Vec<u8>,
}

/// What the runner needs from a node. A local stand-in for S3 plus S2 plus the driver, until pe-seams v0.
pub trait NodeUnderTest {
    /// A local input, applied at once on this node's own line (local-first).
    fn input(&mut self, now: i64, op: Op);
    fn receive(&mut self, now: i64, from: NodeId, bytes: &[u8]) -> Result<(), Fault>;
    /// `now` is the node's HostTime: local monotonic nanoseconds.
    fn tick(&mut self, now: i64) -> Vec<Out>;
    fn drain(&mut self) -> Vec<Ev>;
    /// The log this node holds final (or settled, without the vote), in agreed order, frame by frame. P2's replay
    /// reads only this.
    fn final_entries(&self) -> Vec<(Frame, Vec<KvEntry>)>;
    /// (M2 F6 H2) Called once when the run ends, before the logs are read: a node may record what it holds then.
    fn at_end(&mut self) {}
    /// (M2 F6 H) The pair states this node answers at the end (its frame signatures), as node ids: P1s's end check.
    fn end_pairs(&self) -> Vec<(NodeId, NodeId, crate::trace::PairTrace)> {
        Vec::new()
    }
    /// (@engine-architect's L1) Whether the served log holds every settled frame's entries: `false` when h passed a
    /// frame the source had trimmed before the node recorded it. P2s then leaves this node's log out.
    fn log_complete(&self) -> bool {
        true
    }
    /// (M2 F6) Every version of this node's served log, oldest first and the current one last, when a broken stamping
    /// promise changed its settled rows; empty otherwise (P2s then replays the longest log, as before).
    fn log_versions(&self) -> Vec<LogVersion> {
        Vec::new()
    }
}

/// (M2 F6) One version of a node's served log ([`NodeUnderTest::log_versions`]): the log, and the served set's digest
/// at each frame the node recorded it while this version stood.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogVersion {
    pub log: Vec<(Frame, Vec<KvEntry>)>,
    pub digests: BTreeMap<Frame, Hash>,
}

/// A scenario fault against a node or the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeFault {
    /// From `at` on, the node sends nothing; it still receives and runs.
    Silent { node: NodeId, at: Nanos, until: Nanos },
    /// From `at` on, the node is not driven at all.
    Crash { node: NodeId, at: Nanos },
    /// An adversary sends raw bytes. Recorded as an invalid input when it is delivered, and P6 requires its
    /// receiver to refuse it.
    Garbage { from: NodeId, to: NodeId, at: Nanos, bytes: Vec<u8>, label: String },
    /// An adversary sends bytes that are not invalid in themselves (a signed entry it withheld from others, one
    /// back-dated within the rules), so P6 expects no refusal. The probes' faulty authors use it (DESIGN.md 9.1).
    Send { from: NodeId, to: NodeId, at: Nanos, bytes: Vec<u8> },
}

/// A session to run: the nodes, the network, the plan and the faults. The Rust form of a scenario (DESIGN.md 4.1).
pub struct Scenario {
    pub seed: u64,
    pub end: Nanos,
    pub step: Nanos,
    pub link: LinkCfg,
    pub links: Vec<(NodeId, NodeId, LinkCfg)>,
    pub partitions: Vec<Partition>,
    pub clocks: BTreeMap<NodeId, LocalClock>,
    /// The nodes the scenario makes faulty. Everyone else is honest.
    pub faulty: BTreeSet<NodeId>,
    pub plan: Vec<(Nanos, NodeId, Op)>,
    pub faults: Vec<NodeFault>,
}

impl Scenario {
    pub fn new(seed: u64, end: Nanos) -> Self {
        Self {
            seed,
            end,
            step: MS,
            link: LinkCfg::default(),
            links: Vec::new(),
            partitions: Vec::new(),
            clocks: BTreeMap::new(),
            faulty: BTreeSet::new(),
            plan: Vec::new(),
            faults: Vec::new(),
        }
    }

    pub fn at(mut self, t: Nanos, node: NodeId, op: Op) -> Self {
        self.plan.push((t, node, op));
        self
    }

    pub fn fault(mut self, f: NodeFault) -> Self {
        self.faults.push(f);
        self
    }
}

/// The outcome of a run: the trace, and each node's final log for the replay.
pub struct Run {
    pub trace: Trace,
    pub final_logs: BTreeMap<NodeId, Vec<(Frame, Vec<KvEntry>)>>,
    /// (M2 F6 H) Each node's pair states at the end ([`NodeUnderTest::end_pairs`]).
    pub end_pairs: BTreeMap<NodeId, Vec<(NodeId, NodeId, crate::trace::PairTrace)>>,
    /// (M2 F6) Each node's served-log versions, where a broken promise made more than one ([`NodeUnderTest::log_versions`]).
    pub versions: BTreeMap<NodeId, Vec<LogVersion>>,
    /// (@engine-architect's L1) Nodes whose served log lacks a settled frame's entries ([`NodeUnderTest::log_complete`]).
    pub incomplete: BTreeSet<NodeId>,
}

fn guarded<T>(trace: &mut Trace, at: Nanos, node: NodeId, call: &str, f: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(p) => {
            let message = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            trace.push(at, node, Ev::Panicked { call: call.into(), message });
            None
        }
    }
}

/// Runs `sc` over `nodes`. Deterministic: the same scenario and nodes give the same trace.
pub fn run<N: NodeUnderTest>(sc: &Scenario, mut nodes: BTreeMap<NodeId, N>) -> Run {
    let mut net = Net::new(sc.seed, sc.link.clone());
    for (a, b, cfg) in &sc.links {
        net.set_link(*a, *b, cfg.clone());
    }
    for p in &sc.partitions {
        net.add_partition(p.clone());
    }
    let mut trace =
        Trace { honest: nodes.keys().copied().filter(|n| !sc.faulty.contains(n)).collect(), ..Default::default() };
    let mut plan = sc.plan.clone();
    plan.sort_by_key(|&(t, n, _)| (t, n));
    let mut plan = plan.into_iter().peekable();
    let mut garbage: Vec<_> = sc
        .faults
        .iter()
        .filter_map(|f| match f {
            NodeFault::Garbage { from, to, at, bytes, label } => {
                Some((*at, *from, *to, bytes.clone(), Some(label.clone())))
            }
            NodeFault::Send { from, to, at, bytes } => Some((*at, *from, *to, bytes.clone(), None)),
            _ => None,
        })
        .collect();
    garbage.sort_by_key(|g| (g.0, g.1, g.2));
    let mut garbage = garbage.into_iter().peekable();
    let mut dead: BTreeSet<NodeId> = BTreeSet::new();
    let silent = |n: NodeId, t: Nanos| {
        sc.faults
            .iter()
            .any(|f| matches!(*f, NodeFault::Silent { node, at, until } if node == n && t >= at && t < until))
    };
    let crashed = |n: NodeId, t: Nanos| {
        sc.faults.iter().any(|f| matches!(*f, NodeFault::Crash { node, at } if node == n && t >= at))
    };
    let host = |n: NodeId, t: Nanos| sc.clocks.get(&n).copied().unwrap_or_default().host_time(t);

    let mut bad_in_flight: BTreeMap<(NodeId, NodeId, u64), String> = BTreeMap::new();
    let mut t: Nanos = 0;
    while t <= sc.end {
        for d in net.advance(t) {
            if dead.contains(&d.to) || crashed(d.to, t) {
                continue;
            }
            let Some(node) = nodes.get_mut(&d.to) else {
                continue;
            };
            // An invalid input counts from its delivery: one that a partition or loss dropped was never there to
            // refuse (found by randsched, seed 97).
            if let Some(label) = bad_in_flight.get(&(d.from, d.to, d.index)) {
                trace.invalid_inputs.push(InvalidInput { at: t, author: d.from, to: d.to, label: label.clone() });
            }
            let now = host(d.to, t);
            match guarded(&mut trace, t, d.to, "receive", || node.receive(now, d.from, &d.bytes)) {
                Some(Err(Fault { author, reason })) => trace.push(t, d.to, Ev::Fault { author, reason }),
                Some(Ok(())) => {}
                None => {
                    dead.insert(d.to);
                }
            }
        }
        while garbage.peek().is_some_and(|g| g.0 <= t) {
            let (_, from, to, bytes, label) = garbage.next().unwrap_or_default();
            if let Some(label) = label {
                bad_in_flight.insert((from, to, net.truth(from, to).offered), label);
            }
            net.send(t, from, to, Lane::Action, bytes);
        }
        while plan.peek().is_some_and(|p| p.0 <= t) {
            let Some((_, n, op)) = plan.next() else { break };
            if dead.contains(&n) || crashed(n, t) {
                continue;
            }
            if let Some(node) = nodes.get_mut(&n) {
                let now = host(n, t);
                if guarded(&mut trace, t, n, "input", || node.input(now, op)).is_none() {
                    dead.insert(n);
                }
            }
        }
        for (&n, node) in nodes.iter_mut() {
            if dead.contains(&n) || crashed(n, t) {
                continue;
            }
            let now = host(n, t);
            match guarded(&mut trace, t, n, "tick", || node.tick(now)) {
                Some(outs) => {
                    if !silent(n, t) {
                        for o in outs {
                            net.send(t, n, o.to, o.lane, o.bytes);
                        }
                    }
                }
                None => {
                    dead.insert(n);
                    continue;
                }
            }
            match guarded(&mut trace, t, n, "drain", || node.drain()) {
                Some(evs) => {
                    for ev in evs {
                        trace.push(t, n, ev);
                    }
                }
                None => {
                    dead.insert(n);
                }
            }
        }
        t += sc.step;
    }
    for (n, node) in nodes.iter_mut() {
        if !dead.contains(n) {
            node.at_end();
        }
    }
    let final_logs = nodes.iter().map(|(&n, node)| (n, node.final_entries())).collect();
    let end_pairs = nodes.iter().map(|(&n, node)| (n, node.end_pairs())).collect();
    let versions = nodes.iter().map(|(&n, node)| (n, node.log_versions())).filter(|(_, v)| !v.is_empty()).collect();
    let incomplete = nodes.iter().filter(|(_, node)| !node.log_complete()).map(|(&n, _)| n).collect();
    Run { trace, final_logs, end_pairs, versions, incomplete }
}

/// P2's offline replay: a fresh replica stepped through a final log, frame by frame, with nothing from the
/// agreement. Returns the root at every final frame, on line 0. Frames with no entries still step.
pub fn replay(mut genesis: KvReplica, log: &[(Frame, Vec<KvEntry>)]) -> BTreeMap<(Line, Frame), Hash> {
    let mut out = BTreeMap::new();
    let by_frame: BTreeMap<Frame, &Vec<KvEntry>> = log.iter().map(|(f, e)| (*f, e)).collect();
    let Some(&last) = by_frame.keys().next_back() else {
        return out;
    };
    // (M2 F6 H) A row at frame 0 asks for the genesis root (frame 0 is a signature frame).
    if by_frame.contains_key(&0) {
        out.insert((0, 0), genesis.root_hash());
    }
    while genesis.frame() < last {
        let f = genesis.frame() + 1;
        let entries = by_frame.get(&f).map(|e| e.as_slice()).unwrap_or(&[]);
        genesis.step(entries);
        if by_frame.contains_key(&f) {
            out.insert((0, f), genesis.root_hash());
        }
    }
    out
}

/// (M2 F6 H) Every vote-free default property of a run ([`crate::props::defaults_settled`]): P2s replays the longest
/// served log from `genesis`, and P16s checks signatures against `interval`.
///
/// (M2 F6, @engine-architect) In a run where a broken stamping promise changed an honest node's settled rows, P2s goes
/// by [`crate::props::p2s_versions`]: every honest node's log versions, each replayed once.
pub fn judge_settled(run: &Run, genesis: KvReplica, interval: u64) -> Vec<crate::props::Violation> {
    let honest: Vec<&LogVersion> = (run.versions.iter())
        .filter(|(n, _)| run.trace.honest.contains(n) && !run.incomplete.contains(n))
        .flat_map(|(_, v)| v)
        .collect();
    if honest.is_empty() {
        let replay: BTreeMap<Frame, Hash> =
            replay(genesis, &reference_log(run)).into_iter().map(|((_, f), h)| (f, h)).collect();
        return crate::props::defaults_settled(&run.trace, &replay, &run.end_pairs, interval);
    }
    let mut replayed: Vec<(&LogVersion, BTreeMap<Frame, Hash>)> = Vec::new();
    let mut versions = Vec::new();
    for v in honest {
        let roots = match replayed.iter().find(|(x, _)| x.log == v.log) {
            Some((_, roots)) => roots.clone(),
            None => {
                let roots: BTreeMap<Frame, Hash> =
                    replay(genesis.clone(), &v.log).into_iter().map(|((_, f), h)| (f, h)).collect();
                replayed.push((v, roots.clone()));
                roots
            }
        };
        versions.push(crate::props::ReplayVersion { digests: v.digests.clone(), roots });
    }
    let mut out = crate::props::p2s_versions(&run.trace, &versions);
    out.extend(crate::props::defaults_settled_but_p2s(&run.trace, &run.end_pairs, interval));
    out
}

/// The longest final log among the honest nodes: the replay's input. P1 checks that the others agree with it.
pub fn reference_log(run: &Run) -> Vec<(Frame, Vec<KvEntry>)> {
    run.final_logs
        .iter()
        .filter(|(n, _)| run.trace.honest.contains(n) && !run.incomplete.contains(n))
        .map(|(_, l)| l)
        .max_by_key(|l| l.len())
        .cloned()
        .unwrap_or_default()
}
