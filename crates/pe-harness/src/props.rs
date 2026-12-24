//! The property checkers (DESIGN.md 5). Each is a function of the trace and returns every violation it finds.
//!
//! There is no vote (M2 F6), so nothing is final: a frame is settled below h, and members compare signed roots at
//! signature frames. P1s to P4s, P6, P15s and P16s are checked of every run ([`defaults_settled`]); P8's paused-frame
//! half where a scenario asks for it; P16, the change record's contract, from the views (`changes`). Every checker has
//! planted-violation tests below (DESIGN.md 6.2): a checker that never fires proves nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::clock::Nanos;
use crate::trace::{Ev, Frame, Hash, Node, PairTrace, Trace};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Prop {
    P1,
    P2,
    P3,
    P4,
    P6,
    P8,
    /// The entry source's contract, per member (S3; DESIGN.md 5.4, P15s).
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

/// (@engine-architect's L3) How many honest roots above frame `above` [`p2s_live_equals_replay`] actually compared with
/// the replay: signed with the served set's digest at their frame, where the replay has a root. A root at a frame is of
/// the entries below it, so with the first entry's frame for `above` none of them is of the world nobody has touched.
/// A run asserting P2s held should also assert this is not zero, or a digest mismatch between the harness and the
/// replica would pass it vacuously.
pub fn p2s_compared(t: &Trace, replay: &BTreeMap<Frame, Hash>, above: Frame) -> usize {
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
                frame > above
                    && t.honest.contains(&r.node)
                    && !t.excused(r.node, r.at)
                    && served.get(&frame) == Some(&digest)
                    && replay.contains_key(&frame)
            }
            _ => false,
        })
        .count()
}

/// P2s. Every honest root signed with the served set's digest equals an offline replay of the served entries below
/// its frame. `replay` maps the frame to the replay's root; it is built from the served entries (the hold's held
/// entries left out) and a plain step loop, never from the code under test. The served set's digest at a frame is
/// the honest members' `Settled` there (P4s holds them equal). A signature with another digest is compared with
/// nothing here: note 2.3 signs a frame first when it leaves the rollback window (rule 1) and again after a re-run
/// (rule 2), with what the member held then, and P1s judges those member against member.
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

/// Each property bites on its planted violation (DESIGN.md 6.2), and a clean trace passes them all.
#[cfg(test)]
mod bite {
    use super::*;
    use crate::trace::{EntryRef, InvalidInput};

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
        assert!(p8_no_pause(&t).is_empty());
    }

    #[test]
    fn p6_bites_on_a_panic_and_on_an_unrefused_invalid_input() {
        let (mut t, r, e) = clean();
        t.push(70, 2, Ev::Panicked { call: "receive".into(), message: "index out of bounds".into() });
        assert!(bites(&defaults_settled(&t, &r, &e, IV), Prop::P6, "receive panicked"));

        let (mut t, _, _) = clean();
        t.invalid_inputs.push(InvalidInput { at: 50, author: 4, to: 2, label: "forged hand".into() });
        assert!(bites(&p6_no_abort(&t), Prop::P6, "'forged hand' from 4 was never refused"));
        t.push(51, 2, Ev::Refused { entry: EntryRef { author: 4, seq: 8 }, reason: 2 });
        assert!(p6_no_abort(&t).is_empty());
    }

    #[test]
    fn p6_does_not_accept_a_refusal_from_before_the_input_or_naming_someone_else() {
        let (mut t, _, _) = clean();
        t.invalid_inputs.push(InvalidInput { at: 50, author: 4, to: 2, label: "garbage".into() });
        t.push(49, 2, Ev::Fault { author: 4, reason: 1 });
        t.push(52, 2, Ev::Fault { author: 3, reason: 1 });
        assert_eq!(p6_no_abort(&t).len(), 1);
    }

    #[test]
    fn p8_bites_on_one_paused_frame_of_an_honest_node_only() {
        let (mut t, _, _) = clean();
        t.push(80, 4, Ev::Paused { frame: 50 });
        assert!(p8_no_pause(&t).is_empty(), "a faulty node's pause is not P8's business");
        t.push(80, 1, Ev::Paused { frame: 50 });
        assert!(bites(&p8_no_pause(&t), Prop::P8, "paused at frame 50"));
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
        let (mut t, _, _) = clean();
        t.push(30, 4, Ev::Breach { rule: "horizon", detail: "the horizon went back from 24 to 12".into() });
        assert!(p15s_source_contract(&t).is_empty(), "a faulty node's breach is not P15's business");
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
