//! The property checkers (DESIGN.md 5). Each is a function of the trace and returns every violation it finds.
//!
//! M2 F6 H adds the vote-free properties, on settled frames and signature roots: P1s, P2s, P3s, P4s, P15s and P16s
//! ([`defaults_settled`]). The ones below on final cuts serve pe-agree's path until H2 moves it.
//!
//! Built so far: P1 agreement, P2 live equals replay, P3 no final frame undone, P4 voids decided by cuts and equal
//! everywhere, P6 no aborts and every invalid input refused, P8's paused-frame half, P15 the entry source's
//! contract (P16, the change record's contract, is checked from views: `changes`). The rest follow with the
//! runner. Every checker has planted-violation tests below (DESIGN.md 6.2): a checker that never fires proves
//! nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::clock::Nanos;
use crate::trace::{EntryRef, Ev, Frame, Hash, Height, Line, Node, PairTrace, Trace};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Prop {
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
    P8,
    /// The entry source's contract (coordinator): no member votes on, or finalizes, a cut while it
    /// lacks an entry the cut names; final cuts only move forward; nothing uncovered or void is applied below the
    /// final frame.
    P15,
    /// The change record's contract (S5 v1.5): each member's `FrameView::changes` agree with its final log, and
    /// final verdicts agree across members (`changes`). Checked from views, not the trace.
    P16,
    /// (M2 F6 H) Roots only at signature frames: no frame signature off the interval.
    P16s,
    /// A scenario's own `[[expect]]` on an outcome (DESIGN.md 4.1): an expectation, not a property.
    Expect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub prop: Prop,
    pub at: Nanos,
    pub node: Option<Node>,
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} at {} ns", self.prop, self.at)?;
        if let Some(n) = self.node {
            write!(f, " on node {n}")?;
        }
        write!(f, ": {}", self.detail)
    }
}

pub fn v(prop: Prop, at: Nanos, node: Option<Node>, detail: String) -> Violation {
    Violation { prop, at, node, detail }
}

fn short(h: &Hash) -> String {
    h[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// P1. No two honest nodes finalize different cuts at one (line, height), and each honest replica's root at a final
/// cut's frame equals the cut's root. A deliberately corrupted node is left out while it is excused.
pub fn p1_agreement(t: &Trace) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut first: BTreeMap<(Line, Height), (Node, Hash, Hash)> = BTreeMap::new();
    for r in &t.records {
        let Ev::Final { line, height, cut, root, .. } = r.ev else {
            continue;
        };
        if !t.honest.contains(&r.node) {
            continue;
        }
        match first.get(&(line, height)) {
            None => {
                first.insert((line, height), (r.node, cut, root));
            }
            Some(&(n, c, rt)) => {
                if c != cut || rt != root {
                    out.push(v(
                        Prop::P1,
                        r.at,
                        Some(r.node),
                        format!(
                            "line {line} height {height}: cut {} root {} here, cut {} root {} on node {n}",
                            short(&cut),
                            short(&root),
                            short(&c),
                            short(&rt)
                        ),
                    ));
                }
            }
        }
    }
    // The replica's root at the final frame: the last root it reported for that frame, since a final frame is
    // never re-simulated afterwards.
    for &node in &t.honest {
        let mut last_root: BTreeMap<Frame, (Nanos, Hash)> = BTreeMap::new();
        for r in t.of(node) {
            if let Ev::ReplicaRoot { frame, root } = r.ev {
                last_root.insert(frame, (r.at, root));
            }
        }
        for r in t.of(node) {
            let Ev::Final { line, height, frame, root, .. } = r.ev else {
                continue;
            };
            match last_root.get(&frame) {
                Some(&(at, mine)) if mine != root && !t.excused(node, at) => out.push(v(
                    Prop::P1,
                    at,
                    Some(node),
                    format!(
                        "replica root {} at frame {frame} differs from final cut {line}/{height}'s root {}",
                        short(&mine),
                        short(&root)
                    ),
                )),
                None if !t.excused(node, r.at) => {
                    out.push(v(Prop::P1, r.at, Some(node), format!("no replica root recorded at final frame {frame}")))
                }
                _ => {}
            }
        }
    }
    out
}

/// P2. Every honest final cut's root equals an offline replay of the final log at that frame. `replay` maps
/// (line, frame) to the replay's root; it is built from S2 and a plain step loop, never from pe-agree.
pub fn p2_live_equals_replay(t: &Trace, replay: &BTreeMap<(Line, Frame), Hash>) -> Vec<Violation> {
    let mut out = Vec::new();
    for r in &t.records {
        let Ev::Final { line, height, frame, root, .. } = r.ev else {
            continue;
        };
        if !t.honest.contains(&r.node) {
            continue;
        }
        match replay.get(&(line, frame)) {
            Some(rep) if *rep == root => {}
            Some(rep) => out.push(v(
                Prop::P2,
                r.at,
                Some(r.node),
                format!("cut {line}/{height} at frame {frame}: live root {}, replay {}", short(&root), short(rep)),
            )),
            None => out.push(v(
                Prop::P2,
                r.at,
                Some(r.node),
                format!("the replay has no root at frame {frame} of line {line}"),
            )),
        }
    }
    out
}

/// P3. A replica never rolls back below its own floor (the newest final cut whose entries it holds in full), and
/// final heights on a line never decrease. Re-simulating between the floor and a newer `Final` it lacks entries for is
/// correct, and allowed.
pub fn p3_no_final_undone(t: &Trace) -> Vec<Violation> {
    let mut out = Vec::new();
    for &node in &t.honest {
        let mut floor: Option<Frame> = None;
        let mut height: BTreeMap<Line, Height> = BTreeMap::new();
        for r in t.of(node) {
            match r.ev {
                Ev::Final { line, height: h, .. } => {
                    if let Some(&prev) = height.get(&line)
                        && h < prev
                    {
                        out.push(v(Prop::P3, r.at, Some(node), format!("line {line}: final height {h} after {prev}")));
                    }
                    height.insert(line, h.max(*height.get(&line).unwrap_or(&0)));
                }
                Ev::Floor { frame } => {
                    if let Some(f) = floor
                        && frame < f
                    {
                        out.push(v(Prop::P3, r.at, Some(node), format!("floor moved back from {f} to {frame}")));
                    }
                    floor = Some(floor.map_or(frame, |f| f.max(frame)));
                }
                Ev::RolledBack { frame } => {
                    if let Some(f) = floor
                        && frame < f
                    {
                        out.push(v(
                            Prop::P3,
                            r.at,
                            Some(node),
                            format!("rolled back to frame {frame}, below its floor {f}"),
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// A void as one node holds it: the deciding cut, and the reason.
type VoidVerdict = ((Line, Height), u16);

/// P4, the trace half: every void is decided by a named final cut, and honest nodes agree on each void. A node that
/// holds the deciding cut must hold the same void, with the same reason. (The independent re-check of included
/// chains needs the entries and comes with the runner.)
pub fn p4_voids(t: &Trace) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut finals: BTreeMap<Node, Vec<(Line, Height)>> = BTreeMap::new();
    let mut voids: BTreeMap<Node, BTreeMap<EntryRef, VoidVerdict>> = BTreeMap::new();
    for r in &t.records {
        if !t.honest.contains(&r.node) {
            continue;
        }
        match r.ev {
            Ev::Final { line, height, .. } => finals.entry(r.node).or_default().push((line, height)),
            Ev::Voided { entry, by: None, .. } => {
                out.push(v(Prop::P4, r.at, Some(r.node), format!("{entry:?} voided with no deciding cut")));
            }
            Ev::Voided { entry, by: Some(c), reason } => {
                if let Some(&(c0, r0)) = voids.entry(r.node).or_default().get(&entry)
                    && (c0, r0) != (c, reason)
                {
                    out.push(v(
                        Prop::P4,
                        r.at,
                        Some(r.node),
                        format!("{entry:?} voided twice: {c0:?}/{r0}, then {c:?}/{reason}"),
                    ));
                }
                voids.entry(r.node).or_default().insert(entry, (c, reason));
            }
            _ => {}
        }
    }
    let end = t.records.last().map_or(0, |r| r.at);
    for (&a, va) in &voids {
        for (entry, &(cut, reason)) in va {
            for &b in &t.honest {
                if b == a || !finals.get(&b).is_some_and(|f| f.contains(&cut)) {
                    continue;
                }
                match voids.get(&b).and_then(|vb| vb.get(entry)) {
                    Some(&(c2, r2)) if (c2, r2) == (cut, reason) => {}
                    Some(&(c2, r2)) => out.push(v(
                        Prop::P4,
                        end,
                        Some(b),
                        format!(
                            "{entry:?}: node {a} voided it by {cut:?} for reason {reason}; this node by {c2:?} for {r2}"
                        ),
                    )),
                    None => out.push(v(
                        Prop::P4,
                        end,
                        Some(b),
                        format!("{entry:?}: node {a} voided it by {cut:?}; this node holds that cut and no void"),
                    )),
                }
            }
        }
    }
    out
}

/// P6. No call into code under test panicked on any node, and every invalid input from an adversary is refused, or
/// reported as a fault, by its receiver, naming the adversary.
pub fn p6_no_abort(t: &Trace) -> Vec<Violation> {
    let mut out = Vec::new();
    for r in &t.records {
        if let Ev::Panicked { call, message } = &r.ev {
            out.push(v(Prop::P6, r.at, Some(r.node), format!("{call} panicked: {message}")));
        }
    }
    for bad in &t.invalid_inputs {
        let answered = t.of(bad.to).any(|r| {
            r.at >= bad.at
                && match r.ev {
                    Ev::Refused { entry, .. } => entry.author == bad.author,
                    Ev::Fault { author, .. } => author == bad.author,
                    _ => false,
                }
        });
        if !answered {
            out.push(v(
                Prop::P6,
                bad.at,
                Some(bad.to),
                format!("invalid input '{}' from {} was never refused", bad.label, bad.author),
            ));
        }
    }
    out
}

/// P8, the paused-frame half: an honest node never pauses. (Unconfirmed marks and the one-minute bound follow with
/// pe-agree's events.)
pub fn p8_no_pause(t: &Trace) -> Vec<Violation> {
    t.records
        .iter()
        .filter(|r| t.honest.contains(&r.node))
        .filter_map(|r| match r.ev {
            Ev::Paused { frame } => Some(v(Prop::P8, r.at, Some(r.node), format!("paused at frame {frame}"))),
            _ => None,
        })
        .collect()
}

/// P5. Once faults stop at `from`, every honest node sees a new final cut within `bound`.
pub fn p5_progress(t: &Trace, from: Nanos, bound: Nanos) -> Vec<Violation> {
    t.honest
        .iter()
        .filter(|&&n| !t.of(n).any(|r| matches!(r.ev, Ev::Final { .. }) && r.at >= from && r.at <= from + bound))
        .map(|&n| {
            v(
                Prop::P5,
                from + bound,
                Some(n),
                format!("no final cut within {bound} ns of the faults ending at {from} ns"),
            )
        })
        .collect()
}

/// Every default property of a scenario (DESIGN.md 5.2) that needs no extra input.
pub fn defaults(t: &Trace, replay: &BTreeMap<(Line, Frame), Hash>) -> Vec<Violation> {
    let mut out = p1_agreement(t);
    out.extend(p2_live_equals_replay(t, replay));
    out.extend(p3_no_final_undone(t));
    out.extend(p4_voids(t));
    out.extend(p6_no_abort(t));
    out.extend(p15_source_contract(t));
    out
}

/// P15. Every `Breach` the recorder saw on an honest node (DESIGN.md 5, P15).
///
/// The recorder counts an entry held once `receive` returns Ok: an agreement that drops a valid entry without refusing
/// it is a false negative here (DESIGN.md 13).
pub fn p15_source_contract(t: &Trace) -> Vec<Violation> {
    t.records
        .iter()
        .filter(|r| t.honest.contains(&r.node))
        .filter_map(|r| match &r.ev {
            Ev::Breach { rule, detail } => Some(v(Prop::P15, r.at, Some(r.node), format!("{rule}: {detail}"))),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// M2 F6 H: the properties without the vote (the F6 H plan, with @engine-architect). Nothing is final: a frame is
// settled below h, and members compare signed roots at signature frames.
// ---------------------------------------------------------------------------------------------------------------

/// P1s. At every signature frame two honest members both signed with one set digest, their roots are equal; and no
/// honest pair is ever reported `Desynced`, in the trace's pair events or in the pair states each node answers at the
/// end (`end_pairs`: node to its pairs; read from `Agreement::pair_states`, so a missed event can't hide one). A node
/// is left out while it is excused (deliberately corrupted).
pub fn p1s_sig_agreement(t: &Trace, end_pairs: &BTreeMap<Node, Vec<(Node, Node, PairTrace)>>) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut first: BTreeMap<(Frame, Hash), (Node, Hash)> = BTreeMap::new();
    for r in &t.records {
        let Ev::SigRoot { frame, digest, root, .. } = r.ev else { continue };
        if !t.honest.contains(&r.node) || t.excused(r.node, r.at) {
            continue;
        }
        match first.get(&(frame, digest)) {
            None => {
                first.insert((frame, digest), (r.node, root));
            }
            Some(&(n, rt)) if rt != root => out.push(v(
                Prop::P1,
                r.at,
                Some(r.node),
                format!(
                    "frame {frame}, digest {}: root {} here, {} on node {n}",
                    short(&digest),
                    short(&root),
                    short(&rt)
                ),
            )),
            Some(_) => {}
        }
    }
    let honest_pair = |a: Node, b: Node| t.honest.contains(&a) && t.honest.contains(&b);
    for r in &t.records {
        if let Ev::Pair { a, b, state: PairTrace::Desynced { since, roots } } = r.ev
            && honest_pair(a, b)
            && !t.excused(a, r.at)
            && !t.excused(b, r.at)
        {
            out.push(v(
                Prop::P1,
                r.at,
                Some(r.node),
                format!("pair {a}-{b} desynced from frame {since}: {} / {}", short(&roots[0]), short(&roots[1])),
            ));
        }
    }
    for (&node, pairs) in end_pairs {
        if !t.honest.contains(&node) {
            continue;
        }
        for &(a, b, state) in pairs {
            if let PairTrace::Desynced { since, .. } = state
                && honest_pair(a, b)
                && !t.corrupted.contains_key(&a)
                && !t.corrupted.contains_key(&b)
            {
                out.push(v(Prop::P1, 0, Some(node), format!("at the end, pair {a}-{b} desynced from frame {since}")));
            }
        }
    }
    out
}

/// P2s. Every honest root signed with the served set's digest equals an offline replay of the served entries below
/// its frame. `replay` maps the frame to the replay's root; it is built from the served entries (the hold's held
/// entries left out) and a plain step loop, never from the code under test. The served set's digest at a frame is
/// the honest members' `Settled` there (P4s holds them equal). A signature with another digest is compared with
/// nothing here: note 2.3 signs a frame first when it leaves the rollback window (rule 1) and again after a re-run
/// (rule 2), with what the member held then, and P1s judges those member against member.
/// (M2 F6) One version of a member's served log, for P2s after a broken stamping promise changed settled rows: the
/// served set's digest at each frame while this version stood, and the replay's root at each frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayVersion {
    pub digests: BTreeMap<Frame, Hash>,
    pub roots: BTreeMap<Frame, Hash>,
}

/// (M2 F6, @engine-architect) P2s in a run where a broken stamping promise changed settled rows: each honest root is
/// judged against the replay of the served set its digest names. A root is compared with every version whose digest
/// at its frame is the root's own, and passes if any of their replays gives it. One whose digest matches no version is
/// left to P1s, as [`p2s_live_equals_replay`] leaves an early signature.
pub fn p2s_versions(t: &Trace, versions: &[ReplayVersion]) -> Vec<Violation> {
    let mut out = Vec::new();
    for r in &t.records {
        let Ev::SigRoot { frame, digest, root, .. } = r.ev else { continue };
        if !t.honest.contains(&r.node) || t.excused(r.node, r.at) {
            continue;
        }
        let matching: Vec<&ReplayVersion> =
            versions.iter().filter(|x| x.digests.get(&frame) == Some(&digest)).collect();
        if matching.is_empty() || matching.iter().any(|x| x.roots.get(&frame) == Some(&root)) {
            continue;
        }
        match matching.iter().find_map(|x| x.roots.get(&frame)) {
            Some(rep) => out.push(v(
                Prop::P2,
                r.at,
                Some(r.node),
                format!(
                    "frame {frame}: live root {}, no replay of its set gives it (replay {})",
                    short(&root),
                    short(rep)
                ),
            )),
            None => out.push(v(Prop::P2, r.at, Some(r.node), format!("the replay has no root at frame {frame}"))),
        }
    }
    out
}

/// (@engine-architect's L3) How many honest roots [`p2s_live_equals_replay`] actually compared with the replay: signed
/// with the served set's digest at their frame, where the replay has a root. A run asserting P2s held should also
/// assert this is not zero, or a digest mismatch between the harness and the replica would pass it vacuously.
pub fn p2s_compared(t: &Trace, replay: &BTreeMap<Frame, Hash>) -> usize {
    let mut served: BTreeMap<Frame, Hash> = BTreeMap::new();
    for r in &t.records {
        if let Ev::Settled { frame, served: s } = r.ev
            && t.honest.contains(&r.node)
        {
            served.entry(frame).or_insert(s);
        }
    }
    (t.records.iter())
        .filter(|r| match r.ev {
            Ev::SigRoot { frame, digest, .. } => {
                t.honest.contains(&r.node)
                    && !t.excused(r.node, r.at)
                    && served.get(&frame) == Some(&digest)
                    && replay.contains_key(&frame)
            }
            _ => false,
        })
        .count()
}

pub fn p2s_live_equals_replay(t: &Trace, replay: &BTreeMap<Frame, Hash>) -> Vec<Violation> {
    let mut out = Vec::new();
    let mut served: BTreeMap<Frame, Hash> = BTreeMap::new();
    for r in &t.records {
        if let Ev::Settled { frame, served: s } = r.ev
            && t.honest.contains(&r.node)
        {
            served.entry(frame).or_insert(s);
        }
    }
    for r in &t.records {
        let Ev::SigRoot { frame, digest, root, .. } = r.ev else { continue };
        if !t.honest.contains(&r.node) || t.excused(r.node, r.at) || served.get(&frame) != Some(&digest) {
            continue;
        }
        match replay.get(&frame) {
            Some(rep) if *rep == root => {}
            Some(rep) => out.push(v(
                Prop::P2,
                r.at,
                Some(r.node),
                format!("frame {frame}: live root {}, replay {}", short(&root), short(rep)),
            )),
            None => out.push(v(Prop::P2, r.at, Some(r.node), format!("the replay has no root at frame {frame}"))),
        }
    }
    out
}

/// P3s. For honest runs: a node's settled frame only rises, and what it serves below it never changes (no
/// `Unsettled`), but for the exemption below.
///
/// (M2 F6, the coordinator's rulings, condition 1 and the hostile fork) The one exemption: a settled row may change
/// through authors this node recorded, at or before the change, as having broken their stamping promise
/// (`BrokenPromise`) or equivocated (`Equivocation`), each with a stamp at or below the row's frame. The change adds
/// only entries of such authors, removes only entries of such equivocators (the fork rule's choice replacing the losing
/// branch), and keeps the rest of the row in its order. A change below the stamp, adding another author's entry,
/// removing an honest one (or a promise breaker's), or reordering, still fails (@engine-architect's M1 on 20ea7b104).
/// The exemption is per author, not per fork: from the earliest stamp recorded for the author up, it covers a change to
/// any of that author's entries, at another forked seq too, as the ruling's "entries of the recorded equivocator" says.
pub fn p3s_no_settled_undone(t: &Trace) -> Vec<Violation> {
    let mut out = Vec::new();
    for &node in &t.honest {
        let mut last: Option<Frame> = None;
        let mut broken: Vec<(Node, Frame)> = Vec::new();
        let mut forked: Vec<(Node, Frame)> = Vec::new();
        for r in t.of(node) {
            let by =
                |list: &Vec<(Node, Frame)>, a: &Node, frame: &Frame| list.iter().any(|(b, s)| b == a && s <= frame);
            match &r.ev {
                Ev::BrokenPromise { author, stamp } => broken.push((*author, *stamp)),
                Ev::Equivocation { author, stamp, .. } => forked.push((*author, *stamp)),
                Ev::Unsettled { frame, added, removed, reordered: false, .. }
                    if !(added.is_empty() && removed.is_empty())
                        && added.iter().all(|a| by(&broken, a, frame) || by(&forked, a, frame))
                        && removed.iter().all(|a| by(&forked, a, frame)) => {}
                Ev::Settled { frame, .. } => {
                    if let Some(l) = last
                        && *frame <= l
                    {
                        out.push(v(Prop::P3, r.at, Some(node), format!("settled frame {frame} after {l}")));
                    }
                    last = Some(*frame);
                }
                Ev::Unsettled { frame, was, now, .. } => out.push(v(
                    Prop::P3,
                    r.at,
                    Some(node),
                    format!("frame {frame}, settled, now serves {} (was {})", short(now), short(was)),
                )),
                _ => {}
            }
        }
    }
    out
}

/// P4s. Honest members that settled one frame serve one set below it: equal served digests at every frame both
/// recorded settled.
///
/// (M2 F6, @engine-architect) At a frame where a member re-recorded its served set after a broken stamping promise
/// (`Reserved`), the members' latest digests there must be equal instead.
pub fn p4s_served_equal(t: &Trace) -> Vec<Violation> {
    let mut out = Vec::new();
    let reserved: BTreeSet<Frame> = (t.records.iter())
        .filter_map(|r| match r.ev {
            Ev::Reserved { frame, .. } if t.honest.contains(&r.node) => Some(frame),
            _ => None,
        })
        .collect();
    let mut latest: BTreeMap<Frame, BTreeMap<Node, (Nanos, Hash)>> = BTreeMap::new();
    for r in &t.records {
        if let Ev::Settled { frame, served } | Ev::Reserved { frame, served } = r.ev
            && t.honest.contains(&r.node)
            && reserved.contains(&frame)
        {
            latest.entry(frame).or_default().insert(r.node, (r.at, served));
        }
    }
    for (frame, by) in &latest {
        let mut it = by.iter();
        let Some((&n0, &(_, s0))) = it.next() else { continue };
        for (&n, &(at, s)) in it {
            if s != s0 {
                let detail =
                    format!("served at frame {frame} at the end: {} here, {} on node {n0}", short(&s), short(&s0));
                out.push(v(Prop::P4, at, Some(n), detail));
            }
        }
    }
    let mut first: BTreeMap<Frame, (Node, Hash)> = BTreeMap::new();
    for r in &t.records {
        let Ev::Settled { frame, served } = r.ev else { continue };
        if !t.honest.contains(&r.node) || reserved.contains(&frame) {
            continue;
        }
        match first.get(&frame) {
            None => {
                first.insert(frame, (r.node, served));
            }
            Some(&(n, s)) if s != served => out.push(v(
                Prop::P4,
                r.at,
                Some(r.node),
                format!("settled at frame {frame}: serves {} here, {} on node {n}", short(&served), short(&s)),
            )),
            Some(_) => {}
        }
    }
    out
}

/// P15s. The source's contract without the vote, per member: every `Breach` the recorder saw (the horizon going
/// back among them), and no frame signed while it was still inside the node's rollback window (above the floor its
/// `SigRoot` records: note 2.3's rule 1), where a rollback could still change it. Signing before settling is by
/// design (rules 1 and 2), so the settled frame is not the bound.
pub fn p15s_source_contract(t: &Trace) -> Vec<Violation> {
    let mut out = p15_source_contract(t);
    for r in &t.records {
        if let Ev::SigRoot { frame, floor, .. } = r.ev
            && t.honest.contains(&r.node)
            && frame > floor
        {
            out.push(v(
                Prop::P15,
                r.at,
                Some(r.node),
                format!("signed frame {frame} inside its rollback window (floor {floor})"),
            ));
        }
    }
    out
}

/// P16s. Roots only at signature frames: no `SigRoot` at a frame off the signature interval `interval` (guards F6's
/// step 4 fix 1 and piece E against drifting back to the grid).
pub fn p16s_sig_frames_only(t: &Trace, interval: u64) -> Vec<Violation> {
    t.records
        .iter()
        .filter_map(|r| match r.ev {
            Ev::SigRoot { frame, .. } if !pe_seams::is_sig_frame(pe_seams::Frame(frame), interval) => Some(v(
                Prop::P16s,
                r.at,
                Some(r.node),
                format!("a root signed at frame {frame}, off the interval {interval}"),
            )),
            _ => None,
        })
        .collect()
}

/// Every default property of a vote-free run (DESIGN.md 5.2, M2 F6 H) that needs no extra input beyond the replay,
/// the end pair states and the signature interval.
pub fn defaults_settled(
    t: &Trace,
    replay: &BTreeMap<Frame, Hash>,
    end_pairs: &BTreeMap<Node, Vec<(Node, Node, PairTrace)>>,
    interval: u64,
) -> Vec<Violation> {
    let mut out = p2s_live_equals_replay(t, replay);
    out.extend(defaults_settled_but_p2s(t, end_pairs, interval));
    out
}

/// [`defaults_settled`] without P2s: for a run whose P2s goes by [`p2s_versions`].
pub fn defaults_settled_but_p2s(
    t: &Trace,
    end_pairs: &BTreeMap<Node, Vec<(Node, Node, PairTrace)>>,
    interval: u64,
) -> Vec<Violation> {
    let mut out = p1s_sig_agreement(t, end_pairs);
    out.extend(p3s_no_settled_undone(t));
    out.extend(p4s_served_equal(t));
    out.extend(p6_no_abort(t));
    out.extend(p15s_source_contract(t));
    out.extend(p16s_sig_frames_only(t, interval));
    out
}

/// The planted-violation tests (DESIGN.md 6.2): a clean trace passes every checker, and each planted fault is
/// reported by its own checker, with its own property id.
#[cfg(test)]
mod bite {
    use super::*;
    use crate::trace::InvalidInput;

    const A: Hash = [1; 32];
    const B: Hash = [2; 32];

    /// Three honest nodes; two final cuts; one void decided by the second cut; one refused invalid input from the
    /// faulty node 4; one rollback to the first final frame (allowed).
    fn clean() -> (Trace, BTreeMap<(Line, Frame), Hash>) {
        let mut t = Trace { honest: [1, 2, 3].into(), ..Default::default() };
        let e = EntryRef { author: 4, seq: 7 };
        for n in 1..=3 {
            t.push(10, n, Ev::ReplicaRoot { frame: 10, root: A });
            t.push(20, n, Ev::Final { line: 0, height: 1, frame: 10, cut: A, root: A });
            t.push(21, n, Ev::Floor { frame: 10 });
            t.push(25, n, Ev::RolledBack { frame: 10 });
            t.push(30, n, Ev::ReplicaRoot { frame: 20, root: B });
            t.push(40, n, Ev::Final { line: 0, height: 2, frame: 20, cut: B, root: B });
            t.push(41, n, Ev::Voided { entry: e, by: Some((0, 2)), reason: 3 });
        }
        t.invalid_inputs.push(InvalidInput { at: 5, author: 4, to: 1, label: "garbage".into() });
        t.push(6, 1, Ev::Fault { author: 4, reason: 1 });
        let replay = [((0, 10), A), ((0, 20), B)].into();
        (t, replay)
    }

    fn props_of(vs: &[Violation]) -> Vec<Prop> {
        let mut p: Vec<Prop> = vs.iter().map(|v| v.prop).collect();
        p.dedup();
        p
    }

    #[test]
    fn the_clean_trace_passes_everything() {
        let (t, r) = clean();
        let all = defaults(&t, &r);
        assert!(all.is_empty(), "{all:#?}");
        assert!(p8_no_pause(&t).is_empty());
    }

    #[test]
    fn p1_bites_on_a_split_cut_and_on_a_diverged_replica() {
        let (mut t, _) = clean();
        t.push(50, 2, Ev::Final { line: 0, height: 3, frame: 30, cut: A, root: A });
        t.push(49, 2, Ev::ReplicaRoot { frame: 30, root: A });
        t.push(50, 3, Ev::Final { line: 0, height: 3, frame: 30, cut: B, root: B });
        t.push(49, 3, Ev::ReplicaRoot { frame: 30, root: B });
        assert_eq!(props_of(&p1_agreement(&t)), vec![Prop::P1]);

        let (mut t, _) = clean();
        t.push(31, 3, Ev::ReplicaRoot { frame: 20, root: A }); // node 3's replica differs at the final frame
        let vs = p1_agreement(&t);
        assert_eq!(vs.len(), 1, "{vs:#?}");
        assert_eq!(vs[0].node, Some(3));
    }

    #[test]
    fn p1_excuses_a_deliberately_corrupted_node_only_inside_its_window() {
        let (mut t, _) = clean();
        t.push(31, 3, Ev::ReplicaRoot { frame: 20, root: A });
        t.corrupted.insert(3, (30, 100));
        assert!(p1_agreement(&t).is_empty());
        t.corrupted.insert(3, (30, 31));
        assert_eq!(props_of(&p1_agreement(&t)), vec![Prop::P1]);
    }

    #[test]
    fn p2_bites_when_the_replay_differs_or_is_short() {
        let (t, mut r) = clean();
        r.insert((0, 20), A);
        assert_eq!(props_of(&p2_live_equals_replay(&t, &r)), vec![Prop::P2]);
        let (t, mut r) = clean();
        r.remove(&(0, 20)); // the replay was given one entry fewer and stopped short
        assert_eq!(p2_live_equals_replay(&t, &r).len(), 3);
    }

    #[test]
    fn p3_bites_below_the_floor_but_not_at_it() {
        let (mut t, _) = clean();
        t.push(44, 2, Ev::Floor { frame: 20 });
        t.push(45, 2, Ev::RolledBack { frame: 20 }); // at the floor: the base of a replay
        assert!(p3_no_final_undone(&t).is_empty());
        t.push(46, 2, Ev::RolledBack { frame: 19 });
        let vs = p3_no_final_undone(&t);
        assert_eq!((vs.len(), vs[0].prop, vs[0].node), (1, Prop::P3, Some(2)));
    }

    #[test]
    fn p3_lets_a_non_voter_resimulate_between_its_floor_and_a_newer_final_cut() {
        // @design-reviewer's case: node 3 learns cut 0/3 at frame 30 is final before it holds all of
        // its entries. Its floor stays at 20, and re-simulating from 25 is correct. Once it holds them, its floor is
        // 30, and the same rollback undoes a final frame.
        let (mut t, _) = clean();
        t.push(44, 3, Ev::Floor { frame: 20 });
        t.push(50, 3, Ev::Final { line: 0, height: 3, frame: 30, cut: A, root: A });
        t.push(51, 3, Ev::RolledBack { frame: 25 });
        assert!(p3_no_final_undone(&t).is_empty());
        t.push(52, 3, Ev::Floor { frame: 30 });
        t.push(53, 3, Ev::RolledBack { frame: 25 });
        assert_eq!(p3_no_final_undone(&t).len(), 1);
    }

    #[test]
    fn p3_bites_when_a_floor_moves_back() {
        let (mut t, _) = clean();
        t.push(44, 1, Ev::Floor { frame: 20 });
        t.push(45, 1, Ev::Floor { frame: 15 });
        assert_eq!(props_of(&p3_no_final_undone(&t)), vec![Prop::P3]);
    }

    #[test]
    fn p3_bites_when_a_final_height_goes_back() {
        let (mut t, _) = clean();
        t.push(60, 1, Ev::Final { line: 0, height: 1, frame: 10, cut: A, root: A });
        assert_eq!(props_of(&p3_no_final_undone(&t)), vec![Prop::P3]);
    }

    #[test]
    fn p4_bites_on_a_void_by_arrival_a_missing_void_and_a_different_reason() {
        let (mut t, _) = clean();
        t.push(42, 1, Ev::Voided { entry: EntryRef { author: 4, seq: 9 }, by: None, reason: 3 });
        assert_eq!(props_of(&p4_voids(&t)), vec![Prop::P4]);

        let (mut t, _) = clean();
        t.records.retain(|r| !(r.node == 3 && matches!(r.ev, Ev::Voided { .. })));
        let vs = p4_voids(&t);
        assert!(!vs.is_empty() && vs.iter().all(|v| v.prop == Prop::P4 && v.node == Some(3)), "{vs:#?}");

        let (mut t, _) = clean();
        for r in &mut t.records {
            if r.node == 2
                && let Ev::Voided { reason, .. } = &mut r.ev
            {
                *reason = 4;
            }
        }
        assert!(!p4_voids(&t).is_empty());
    }

    #[test]
    fn p4_does_not_demand_a_void_from_a_node_without_the_deciding_cut() {
        let (mut t, _) = clean();
        t.records.retain(|r| !(r.node == 3 && matches!(r.ev, Ev::Voided { .. } | Ev::Final { height: 2, .. })));
        assert!(p4_voids(&t).is_empty());
    }

    #[test]
    fn p6_bites_on_a_panic_and_on_an_unrefused_invalid_input() {
        let (mut t, _) = clean();
        t.push(70, 2, Ev::Panicked { call: "receive".into(), message: "index out of bounds".into() });
        assert_eq!(props_of(&p6_no_abort(&t)), vec![Prop::P6]);

        let (mut t, _) = clean();
        t.invalid_inputs.push(InvalidInput { at: 50, author: 4, to: 2, label: "forged hand".into() });
        assert_eq!(p6_no_abort(&t).len(), 1);
        t.push(51, 2, Ev::Refused { entry: EntryRef { author: 4, seq: 8 }, reason: 2 });
        assert!(p6_no_abort(&t).is_empty());
    }

    #[test]
    fn p6_does_not_accept_a_refusal_from_before_the_input_or_naming_someone_else() {
        let (mut t, _) = clean();
        t.invalid_inputs.push(InvalidInput { at: 50, author: 4, to: 2, label: "garbage".into() });
        t.push(49, 2, Ev::Fault { author: 4, reason: 1 });
        t.push(52, 2, Ev::Fault { author: 3, reason: 1 });
        assert_eq!(p6_no_abort(&t).len(), 1);
    }

    #[test]
    fn p5_bites_when_a_node_makes_no_progress_after_the_faults_stop() {
        let (t, _) = clean();
        assert!(p5_progress(&t, 15, 30).is_empty(), "every node finalized at 20 and 40");
        let v = p5_progress(&t, 41, 1_000);
        assert_eq!(v.len(), 3);
        assert!(v.iter().all(|x| x.prop == Prop::P5));
        let (mut t, _) = clean();
        t.records.retain(|r| !(r.node == 2 && matches!(r.ev, Ev::Final { height: 2, .. })));
        assert_eq!(p5_progress(&t, 30, 20).iter().map(|x| x.node).collect::<Vec<_>>(), vec![Some(2)]);
    }

    #[test]
    fn p8_bites_on_one_paused_frame_of_an_honest_node_only() {
        let (mut t, _) = clean();
        t.push(80, 4, Ev::Paused { frame: 50 });
        assert!(p8_no_pause(&t).is_empty(), "a faulty node's pause is not P8's business");
        t.push(80, 1, Ev::Paused { frame: 50 });
        assert_eq!(props_of(&p8_no_pause(&t)), vec![Prop::P8]);
    }
    #[test]
    fn p15_bites_on_a_breach_of_an_honest_node_only() {
        let (mut t, r) = clean();
        let breach = || Ev::Breach { rule: "wants_roots", detail: "cut 2/20 names 1 entries not held".into() };
        t.push(90, 4, breach());
        assert!(p15_source_contract(&t).is_empty(), "a faulty node's breach is not P15's business");
        t.push(90, 2, breach());
        assert_eq!(props_of(&defaults(&t, &r)), vec![Prop::P15]);
    }
}

/// M2 F6 H: each vote-free property bites on its planted violation (DESIGN.md 6.2), and a clean settled trace passes
/// them all.
#[cfg(test)]
mod bite_settled {
    use super::*;

    const D: Hash = [7; 32];
    const R1: Hash = [1; 32];
    const R2: Hash = [2; 32];
    const S1: Hash = [3; 32];
    const S2: Hash = [4; 32];
    const IV: u64 = 12;

    type EndPairs = BTreeMap<Node, Vec<(Node, Node, PairTrace)>>;

    /// Three honest nodes: each settles frames 12 and 24 with one served set, signs frames 12 and 24 with the served
    /// set's digest and one root, once each is at its rollback floor, and sees every pair in step; the replay agrees.
    fn clean() -> (Trace, BTreeMap<Frame, Hash>, EndPairs) {
        let mut t = Trace { honest: [1, 2, 3].into(), ..Default::default() };
        for n in 1..=3 {
            t.push(10, n, Ev::Settled { frame: 12, served: S1 });
            t.push(11, n, Ev::SigRoot { frame: 12, digest: S1, root: R1, floor: 12 });
            t.push(20, n, Ev::Settled { frame: 24, served: S2 });
            t.push(21, n, Ev::SigRoot { frame: 24, digest: S2, root: R2, floor: 24 });
            t.push(22, n, Ev::Pair { a: 1, b: 2, state: PairTrace::InStep { at: 24 } });
        }
        let end = (1..=3)
            .map(|n| (n, vec![(1, 2, PairTrace::InStep { at: 24 }), (1, 3, PairTrace::InStep { at: 24 })]))
            .collect();
        (t, [(12, R1), (24, R2)].into(), end)
    }

    fn bites(vs: &[Violation], prop: Prop, needle: &str) -> bool {
        vs.iter().any(|v| v.prop == prop && v.detail.contains(needle))
    }

    #[test]
    fn the_clean_settled_trace_passes_everything() {
        let (t, r, e) = clean();
        let all = defaults_settled(&t, &r, &e, IV);
        assert!(all.is_empty(), "{all:#?}");
    }

    #[test]
    fn p1s_bites_on_another_root_for_one_digest_on_a_desync_event_and_on_a_desync_left_at_the_end() {
        let (mut t, _, e) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 36, digest: D, root: R1, floor: 36 });
        t.push(31, 3, Ev::SigRoot { frame: 36, digest: D, root: R2, floor: 36 });
        assert!(bites(&p1s_sig_agreement(&t, &e), Prop::P1, "frame 36"), "{:#?}", p1s_sig_agreement(&t, &e));
        // Another digest is catching up, never a P1s violation.
        let (mut t, _, e) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 36, digest: D, root: R1, floor: 36 });
        t.push(31, 3, Ev::SigRoot { frame: 36, digest: S1, root: R2, floor: 36 });
        assert!(p1s_sig_agreement(&t, &e).is_empty());
        let (mut t, _, e) = clean();
        t.push(30, 1, Ev::Pair { a: 1, b: 3, state: PairTrace::Desynced { since: 36, roots: [R1, R2] } });
        assert!(bites(&p1s_sig_agreement(&t, &e), Prop::P1, "pair 1-3 desynced"));
        // The end query catches a desync no event reported.
        let (t, _, mut e) = clean();
        e.insert(2, vec![(2, 3, PairTrace::Desynced { since: 48, roots: [R1, R2] })]);
        assert!(bites(&p1s_sig_agreement(&t, &e), Prop::P1, "at the end, pair 2-3"));
        // A corrupted node's pair is excused while it is.
        let (mut t, _, e) = clean();
        t.corrupted.insert(3, (25, 100));
        t.push(30, 1, Ev::Pair { a: 1, b: 3, state: PairTrace::Desynced { since: 36, roots: [R1, R2] } });
        assert!(p1s_sig_agreement(&t, &e).is_empty());
    }

    #[test]
    fn p2s_bites_on_a_live_root_the_replay_doesn_t_reach() {
        let (t, mut r, _) = clean();
        r.insert(24, S1);
        assert!(bites(&p2s_live_equals_replay(&t, &r), Prop::P2, "frame 24"));
        // @engine-architect's plant: a replay that wrongly includes an entry the hold held (the live line never applied
        // it) reaches another root, and P2s says so.
        let (t, mut r, _) = clean();
        let held_included: Hash = [9; 32];
        r.insert(12, held_included);
        assert!(bites(&p2s_live_equals_replay(&t, &r), Prop::P2, "frame 12: live root"));
        let (t, mut r, _) = clean();
        r.remove(&24);
        assert!(bites(&p2s_live_equals_replay(&t, &r), Prop::P2, "no root at frame 24"));
        // An early signature (note 2.3's rule 1, before the member held everything served there) carries another
        // digest and its own root: P1s's business, member against member, never P2s's.
        let (mut t, r, _) = clean();
        t.push(19, 2, Ev::SigRoot { frame: 24, digest: D, root: R1, floor: 24 });
        assert!(p2s_live_equals_replay(&t, &r).is_empty(), "{:#?}", p2s_live_equals_replay(&t, &r));
    }

    #[test]
    fn p3s_bites_on_a_settled_frame_going_back_and_on_a_settled_row_that_changes() {
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::Settled { frame: 12, served: S1 });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "settled frame 12 after 24"));
        let (mut t, _, _) = clean();
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // A faulty node's are not P3s's.
        let (mut t, _, _) = clean();
        t.push(30, 4, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![], reordered: false });
        assert!(p3s_no_settled_undone(&t).is_empty());
    }

    /// (M2 F6, @engine-architect) A broken promise changed the served set below frame 24: the old version served S2
    /// there (replayed to R2), the new one serves `DN` (replayed to `RN`).
    fn two_versions() -> Vec<ReplayVersion> {
        const RN: Hash = [5; 32];
        const DN: Hash = [6; 32];
        vec![
            ReplayVersion { digests: [(12, S1), (24, S2)].into(), roots: [(12, R1), (24, R2)].into() },
            ReplayVersion { digests: [(12, S1), (24, DN)].into(), roots: [(12, R1), (24, RN)].into() },
        ]
    }

    #[test]
    fn p2s_judges_each_root_against_the_replay_of_its_own_set() {
        let (rn, dn) = ([5; 32], [6; 32]);
        // The clean trace's roots were taken before the change: they match the old version, not the new one. Node 1
        // signs 24 again after the change, over the new set: it matches the new version's replay.
        let (mut t, _, _) = clean();
        t.push(30, 1, Ev::SigRoot { frame: 24, digest: dn, root: rn, floor: 24 });
        assert!(p2s_versions(&t, &two_versions()).is_empty(), "{:#?}", p2s_versions(&t, &two_versions()));
        // A root over the new set that its replay doesn't give fails.
        let (mut t, _, _) = clean();
        t.push(30, 1, Ev::SigRoot { frame: 24, digest: dn, root: R2, floor: 24 });
        assert!(bites(&p2s_versions(&t, &two_versions()), Prop::P2, "frame 24: live root"));
        // So does one over the old set that the old replay doesn't give.
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 24, digest: S2, root: rn, floor: 24 });
        assert!(bites(&p2s_versions(&t, &two_versions()), Prop::P2, "no replay of its set gives it"));
        // A root whose digest names neither version is P1s's (an early signature), as without a breach.
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 24, digest: D, root: rn, floor: 24 });
        assert!(p2s_versions(&t, &two_versions()).is_empty());
        // A version with no root at the frame is reported.
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 36, digest: S2, root: R2, floor: 36 });
        let mut vs = two_versions();
        vs[0].digests.insert(36, S2);
        assert!(bites(&p2s_versions(&t, &vs), Prop::P2, "no root at frame 36"));
    }

    #[test]
    fn p4s_compares_the_latest_served_digests_where_a_member_re_recorded_them() {
        let dn = [6; 32];
        // Every member re-records frame 24 with the same new digest: no breach, though it differs from Settled's.
        let (mut t, _, _) = clean();
        for n in 1..=3 {
            t.push(40, n, Ev::Reserved { frame: 24, served: dn });
        }
        assert!(p4s_served_equal(&t).is_empty(), "{:#?}", p4s_served_equal(&t));
        // One member's latest differs from the others' at that frame: a breach.
        let (mut t, _, _) = clean();
        for n in 1..=2 {
            t.push(40, n, Ev::Reserved { frame: 24, served: dn });
        }
        assert!(bites(&p4s_served_equal(&t), Prop::P4, "served at frame 24 at the end"));
        // Frames no member re-recorded are compared as before.
        let (mut t, _, _) = clean();
        t.push(40, 1, Ev::Reserved { frame: 24, served: S2 });
        t.push(41, 2, Ev::Settled { frame: 12, served: dn });
        assert!(bites(&p4s_served_equal(&t), Prop::P4, "settled at frame 12"));
    }

    #[test]
    fn p3s_exempts_an_equivocator_s_branch_replaced_at_or_above_its_stamp_and_nothing_else() {
        // (The coordinator's ruling on a hostile fork.) Node 4 equivocated at a seq stamped 5, recorded on node 1 at
        // 20.
        let fork = |t: &mut Trace| t.push(20, 1, Ev::Equivocation { author: 4, seq: 7, stamp: 5 });
        let change = |frame, added: Vec<u32>, removed: Vec<u32>| Ev::Unsettled {
            frame,
            was: S1,
            now: S2,
            added,
            removed,
            reordered: false,
        };
        // Exempt: the losing branch's entry replaced by the winner's, at the stamp or above; or the winner only added.
        for (frame, added, removed) in
            [(5, vec![4], vec![4]), (6, vec![4], vec![4]), (5, vec![], vec![4]), (5, vec![4], vec![])]
        {
            let (mut t, _, _) = clean();
            fork(&mut t);
            t.push(30, 1, change(frame, added, removed));
            assert!(p3s_no_settled_undone(&t).is_empty(), "frame {frame}: {:#?}", p3s_no_settled_undone(&t));
        }
        // Still fails: below the stamp; an honest entry removed or added with it; the record after the change.
        for (frame, added, removed) in [(4, vec![4], vec![4]), (5, vec![4], vec![2]), (5, vec![2, 4], vec![4])] {
            let (mut t, _, _) = clean();
            fork(&mut t);
            t.push(30, 1, change(frame, added, removed));
            assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "settled"), "frame {frame}");
        }
        let (mut t, _, _) = clean();
        t.push(30, 1, change(5, vec![4], vec![4]));
        fork(&mut t);
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
    }

    #[test]
    fn p3s_exempts_only_a_change_by_an_author_that_broke_its_promise_at_or_above_the_stamp() {
        // (The coordinator's ruling, condition 1.) Node 4 broke its stamping promise with an entry
        // stamped 5, recorded on node 1 at time 20.
        let breach = |t: &mut Trace| t.push(20, 1, Ev::BrokenPromise { author: 4, stamp: 5 });
        // Exempt: the row at 5 (and one above it) changes by node 4's entry, after the breach is recorded.
        for frame in [5, 6] {
            let (mut t, _, _) = clean();
            breach(&mut t);
            t.push(30, 1, Ev::Unsettled { frame, was: S1, now: S2, added: vec![4], removed: vec![], reordered: false });
            assert!(p3s_no_settled_undone(&t).is_empty(), "frame {frame}: {:#?}", p3s_no_settled_undone(&t));
        }
        // Still fails: below the stamp.
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(30, 1, Ev::Unsettled { frame: 4, was: S1, now: S2, added: vec![4], removed: vec![], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 4, settled"));
        // Still fails: the change adds no entry of the breaching author.
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![2], removed: vec![], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: the breach was recorded only after the change.
        let (mut t, _, _) = clean();
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![], reordered: false });
        t.push(40, 1, Ev::BrokenPromise { author: 4, stamp: 5 });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: the breaker's entry comes with another author's (@engine-architect's M1).
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(
            30,
            1,
            Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![2, 4], removed: vec![], reordered: false },
        );
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: the breaker's entry comes while an entry served there before is gone or reordered.
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![2], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: nothing added, only removed.
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![], removed: vec![2], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: the breaker's entry comes with the rest of the row reordered.
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![], reordered: true });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: a promise breaker's own entry removed (only an equivocator's losing branch may go).
        let (mut t, _, _) = clean();
        breach(&mut t);
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![4], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
        // Still fails: another node's breach record doesn't cover this node's change.
        let (mut t, _, _) = clean();
        t.push(20, 2, Ev::BrokenPromise { author: 4, stamp: 5 });
        t.push(30, 1, Ev::Unsettled { frame: 5, was: S1, now: S2, added: vec![4], removed: vec![], reordered: false });
        assert!(bites(&p3s_no_settled_undone(&t), Prop::P3, "frame 5, settled"));
    }

    #[test]
    fn p4s_bites_on_two_served_sets_below_one_settled_frame() {
        let (mut t, _, _) = clean();
        t.push(30, 3, Ev::Settled { frame: 36, served: S1 });
        t.push(31, 1, Ev::Settled { frame: 36, served: S2 });
        assert!(bites(&p4s_served_equal(&t), Prop::P4, "settled at frame 36"));
    }

    #[test]
    fn p15s_bites_on_a_root_signed_inside_the_rollback_window_and_on_a_breach() {
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 36, digest: D, root: R1, floor: 30 });
        assert!(bites(&p15s_source_contract(&t), Prop::P15, "signed frame 36 inside its rollback window (floor 30)"));
        // Signing above the settled frame is by design (note 2.3, rule 1), once the frame leaves the window.
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::SigRoot { frame: 36, digest: D, root: R1, floor: 40 });
        assert!(p15s_source_contract(&t).is_empty());
        let (mut t, _, _) = clean();
        t.push(30, 2, Ev::Breach { rule: "horizon", detail: "the horizon went back from 24 to 12".into() });
        assert!(bites(&p15s_source_contract(&t), Prop::P15, "horizon went back"));
    }

    #[test]
    fn p16s_bites_on_a_root_off_the_signature_interval() {
        let (mut t, _, _) = clean();
        t.push(30, 1, Ev::Settled { frame: 36, served: S1 });
        t.push(31, 1, Ev::SigRoot { frame: 30, digest: D, root: R1, floor: 36 });
        assert!(bites(&p16s_sig_frames_only(&t, IV), Prop::P16s, "frame 30, off the interval 12"));
        assert!(p16s_sig_frames_only(&clean().0, IV).is_empty());
    }
}
