//! Model v0 of agreed cuts (WS-model, re-founding plan 4.4). See README.md for the rules, the properties, their
//! controls and the bounds checked.
//!
//! The rule modelled: members take turns (a seeded rotation over views) to propose a cut, a block naming a frame and,
//! for each author, the last entry of its chain the cut covers. A proposal carries its parent's quorum certificate;
//! after a view that timed out it carries a timeout certificate as well, and must extend a block at least as high as
//! the highest certificate in it (the lock). Members vote once per view. A cut is final when its child, proposed in the
//! very next view, gets a quorum (the two-chain rule of the chained-HotStuff family, as in Jolteon / DiemBFT v4).
//! Entries a final cut covers take effect in chain order; one stamped strictly below a stamp earlier in its author's
//! chain (an equal stamp is valid, ordered by seq), or before the previous cut's frame, is void; an entry stamped before the cut's frame and not covered is void.

pub mod branch;
pub mod epochs;
pub mod rejoin;

use std::collections::BTreeSet;
use std::fmt;

use stateright::{Model, Property};

pub const NMAX: usize = 6;
/// Block heights the state can hold: content heights, the child that makes the last final, and up to P more empty
/// ones in the early-timeout profile (a real chain has no cap; each spoiled view can cost one height).
pub const HMAX: usize = 6;
pub const NONE: u8 = u8::MAX;
/// The cadence K, in frames. A proposer names the cut's frame (v0.1, coordinator condition 4): an honest one names its
/// parent's frame + K, or + 2K when it catches up after a stall; a voter accepts any frame above the parent's and at
/// most 2K above it. A cut covers stamps below its own frame; an entry it covers stamped below its parent's frame is late.
pub const FRAMES: u8 = 3;
/// The furthest a cut's frame may be named above its parent's.
pub const FRAME_STEP_MAX: u8 = 2 * FRAMES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Crashed from the start: sends nothing.
    Silent,
    /// Runs the cut protocol honestly but lies with its own entries: forks a sequence number, back-dates, forges an
    /// entry in another author's name, replays one signed for another line (another world), and sends any of them to anyone, or
    /// withholds them.
    Author,
    /// Author faults, plus any vote, timeout or proposal: it equivocates freely (n >= 4 only, coordinator 2026-11-10).
    Byzantine,
}

/// Controls: each removes one rule, and the checker must find a counterexample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mutation {
    /// cc5cf178's leader rule (@fable-reviewer's F1): the fold since the parent starts from the window of the chain
    /// committed within the parent's, not the parent's own, so the gaps in its uncommitted part don't count.
    CommittedWindow,
    /// The d1 defect: a member builds and votes for a cut without validating each author's chain in order. It takes an
    /// entry past a hole at face value.
    VoteWithoutChainValidation,
    /// A voter accepts the proposer's cut without checking it.
    AcceptProposalUnchecked,
    /// The quorum is one smaller than D80 (b)'s formula.
    QuorumOneTooSmall,
    /// A voter ignores the timeout certificate's highest certificate (no lock).
    NoLockRule,
    /// A voter does not check that an entry is signed by its author for this line (own hands, line id).
    NoSignatureCheck,
    /// Nobody times out a silent or faulty proposer.
    NoTimeouts,
    /// Votes carry no state root: a member whose replica diverged confirms the quorum's cut without learning it.
    VoteWithoutRoot,
    /// An honest proposer covers only its own entries (v0.2): the bounded-progress control.
    OwnEntriesOnly,
    /// Leader reputation without its window: skip every member whose view ever timed out, not only the last (v0.2).
    SkipEveryTimedOut,
    /// After a faulty proposer's cut, a proposer still leaves out the entries carried over from before it (it adds
    /// nothing): the bounded-progress control for recovery after a faulty proposer.
    SkipAfterFaulty,
    /// A voter accepts any frame the proposer names, not only one above its parent's (v0.1).
    NoFrameCheck,
    /// A proposer with nothing new proposes nothing (v0.1, condition 5): the last content cut never gets its child.
    SkipEmptyCut,
    /// L4' without the pinned split cut (coordinator): after a root split the leader re-proposes at a newer
    /// frame (time moved on; the voter's present moves with it, so the frame's upper bound doesn't apply), so the repair's
    /// cut is never proposed again and each newer cut restarts the repair.
    NoPin,
}

/// How a member's adaptive timeout comes back down (the backoff profile; coordinator, @fable-reviewer). Each timeout a member fires raises its backoff count by one, up to K; while the count is below K
/// its timeout is still shorter than the round trip, so it may fire before the network settles (an early timeout).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backoff {
    /// pe-agree's rule: the count halves when the member's final cut rises, never resets to zero.
    HalveOnCommit,
    /// The rule it replaced (the control): the count resets to zero whenever the member enters a view on a quorum
    /// certificate, so a timeout shorter than the round trip comes back after every certified view.
    ResetOnCert,
}

#[derive(Clone, Debug)]
pub struct EntryDef {
    pub name: String,
    /// The author the entry claims.
    pub author: u8,
    pub seq: u8,
    /// The entry it names as previous in its author's chain (an index into `entries`), or NONE at seq 1.
    pub prev: u8,
    pub stamp: u8,
    /// Who actually signed it, and for which line (the world's line id, bound into the signed bytes with the signer).
    pub signer: u8,
    pub line: u8,
}

impl EntryDef {
    pub fn signed_ok(&self) -> bool {
        self.signer == self.author && self.line == 0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Adversary {
    pub fork: bool,
    pub backdate: bool,
    pub forge: bool,
    pub replay: bool,
    /// The faulty member may send its entries to anyone at any time. Off, they reach others only inside its
    /// proposals (the n = 4 quorum checks, where entries only tell its equivocating blocks apart).
    pub send: bool,
}

impl Adversary {
    pub const ALL: Adversary = Adversary { fork: true, backdate: true, forge: true, replay: true, send: true };
}

#[derive(Clone, Debug)]
pub struct Cuts {
    pub n: u8,
    /// The faulty member is always member 0; `offset` decides which views it leads.
    pub fault: Fault,
    /// Views 1..=views are played; nobody proposes or times out after the last.
    pub views: u8,
    /// Heights whose cuts carry entries (1 or 2). Blocks go one higher, since a cut is final only through a child.
    pub heights: u8,
    /// How many honest members author one entry per content height.
    pub honest_authors: u8,
    pub offset: u8,
    /// Liveness profile: timeouts fire only once every honest step is done (the network has settled), messages are
    /// never lost, and every end state must have a final cut at every honest member.
    pub liveness: bool,
    pub mutation: Option<Mutation>,
    pub send_entries: bool,
    /// List only actions that change the state (for Stateright's random walks, whose path reconstruction breaks
    /// on actions that do nothing).
    pub productive_only: bool,
    /// A fault-injected honest member whose replica computes a wrong root (WS-diverge 3.2): it runs the protocol
    /// honestly, but its votes carry the wrong root.
    pub corrupt: Option<u8>,
    /// v0.3, the revote case (coordinator): the corrupt member may repair its replica at any time after
    /// its first vote; from then on it computes the right root. A member still votes once per view, so the repaired
    /// root counts only from its next view's vote (pe-agree's `AlreadyVotedThisView`).
    pub repair: bool,
    /// The pinned-cut case (coordinator): when non-zero, the corrupt member's repair takes this many views
    /// and is for one cut, the split cut its episode started at (pe-diverge imports the reference's state there): its
    /// root is right for that cut and what descends from it, wrong for any other cut at that height. A vote on another
    /// wrong-rooted cut starts a new episode, with the repair from scratch (pe-diverge's ladder restarts at a new cut).
    /// A leader whose parent has a split child proposes that child's cut again (the pin). 0: v0.3's repair, for any cut.
    pub repair_views: u8,
    pub entries: Vec<EntryDef>,
    /// Proposers choose the cut's frame (v0.1). Off, every cut names its parent's frame + K: for the lock checks, whose
    /// attack is on certificates, not frames, and whose bounded space grows fourfold with the Byzantine frame choice.
    pub frame_choice: bool,
    /// Liveness profile: how many timeouts may fire before the network has settled (v0.1, condition 2). Each stands for
    /// a timeout shorter than the round trip; an adaptive timeout that grows after each one makes them finite.
    pub early: u8,
    /// Backoff profile (liveness): replaces the global early budget with a per-member count capped at K, and the rule
    /// that lowers it. None keeps the early budget.
    pub backoff: Option<(u8, Backoff)>,
    /// Bounded progress (v0.2, @design-reviewer): track, per entry, the highest certified height any
    /// honest member knew when every honest member first held it and its earlier chain. On in the liveness profile and the n = 2 checks.
    pub progress: bool,
    /// Leader reputation (v0.2, coordinator; DiemBFT v4 with a window of one): rotation, skipping the
    /// leader of the latest view that timed out, as the proposer's committed chain shows it (a view between two
    /// consecutive committed blocks' views had no block certified). On in the liveness profile; the safety checks keep
    /// plain rotation, since the voting rules don't depend on who leads.
    ///
    /// v1.1 (coordinator, M2 S1/S3): the window holds the leaders of the latest `n - q` timed-out views
    /// (at least one), each the leader of the last view of its gap between committed blocks, as pe-agree's `Rep`;
    /// the leader is the first member from the rotation's that isn't in it. Up to n = 5 that is one, the rule above.
    pub reputation: bool,
    /// The reputation window's size when non-zero, in place of `n - q` (controls only).
    pub window_override: u8,
    /// Look for two members proposing in one view (an example): one on view v - 1's block, one on a timeout
    /// certificate's older block, each the leader its parent gives (v0.1.3, ruling (A)).
    pub two_leaders: bool,
    /// Members 0 .. `silent` are silent under `Fault::Silent` (1 unless set by [`Cuts::silent`]).
    pub silent: u8,
}

impl Cuts {
    pub fn new(n: u8, fault: Fault, views: u8, heights: u8, honest_authors: u8, adv: Adversary, offset: u8) -> Cuts {
        // n = 2 (v0.1, coordinator condition 2): t = 0, q = 2, honest members only.
        assert!((2..=NMAX as u8).contains(&n) && (n > 2 || fault == Fault::None) && (1..=3).contains(&heights) && honest_authors < n && (honest_authors > 0 || fault != Fault::None));
        let mut entries: Vec<EntryDef> = Vec::new();
        for a in 1..=honest_authors {
            let mut prev = NONE;
            for h in 1..=heights {
                let i = entries.len() as u8;
                entries.push(EntryDef { name: format!("m{a}.{h}"), author: a, seq: h, prev, stamp: FRAMES * (h - 1) + 1, signer: a, line: 0 });
                prev = i;
            }
        }
        if matches!(fault, Fault::Author | Fault::Byzantine) {
            let s1 = entries.len() as u8;
            entries.push(EntryDef { name: "f.1a".into(), author: 0, seq: 1, prev: NONE, stamp: 2, signer: 0, line: 0 });
            if adv.fork {
                entries.push(EntryDef { name: "f.1b".into(), author: 0, seq: 1, prev: NONE, stamp: 2, signer: 0, line: 0 });
            }
            if adv.backdate {
                // Stamped before f.1a, which comes before it in the chain: void by the horizon rule, but valid alone.
                entries.push(EntryDef { name: "f.2<".into(), author: 0, seq: 2, prev: s1, stamp: 1, signer: 0, line: 0 });
            }
            if adv.forge {
                entries.push(EntryDef { name: "forge(m1.1)".into(), author: 1, seq: 1, prev: NONE, stamp: 1, signer: 0, line: 0 });
            }
            if adv.replay {
                entries.push(EntryDef { name: "f.1@line1".into(), author: 0, seq: 1, prev: NONE, stamp: 1, signer: 0, line: 1 });
            }
        }
        assert!(entries.len() <= 16);
        Cuts { n, fault, views, heights, honest_authors, offset, liveness: false, mutation: None, send_entries: adv.send, productive_only: false, corrupt: None, repair: false, repair_views: 0, entries, frame_choice: true, early: 0, backoff: None, progress: false, reputation: false, window_override: 0, silent: 1, two_leaders: false }
    }

    pub fn progress(mut self) -> Self {
        self.progress = true;
        self
    }

    /// Members 0 .. `k` silent (needs `Fault::Silent`); the honest authors move up past them.
    pub fn silent(mut self, k: u8) -> Self {
        assert!(self.fault == Fault::Silent && k >= 1 && self.honest_authors + k <= self.n);
        for e in &mut self.entries {
            e.author += k - 1;
            e.signer += k - 1;
            e.name = format!("m{}.{}", e.author, e.seq);
        }
        self.silent = k;
        self
    }

    /// The reputation window forced to `k` (a control).
    pub fn window(mut self, k: u8) -> Self {
        self.window_override = k;
        self
    }

    /// The reputation window: `n - q`, at least one, and two at n = 3 (v0.1.3, the seed-71 stall), unless
    /// overridden.
    pub fn rep_window(&self) -> usize {
        if self.window_override > 0 {
            return self.window_override as usize;
        }
        let n = self.n as usize;
        if n == 3 {
            return 2;
        }
        let q = (n + (n - 1) / 3) / 2 + 1;
        (n - q).max(1)
    }

    /// Leader reputation on in a safety row (the liveness rows turn it on themselves).
    pub fn reputation(mut self) -> Self {
        self.reputation = true;
        self
    }

    /// The two-leaders example on (and reputation, which it needs).
    pub fn two_leaders(mut self) -> Self {
        self.reputation = true;
        self.two_leaders = true;
        self
    }

    pub fn rotation(mut self) -> Self {
        self.reputation = false;
        self
    }

    pub fn live(mut self) -> Self {
        self.liveness = true;
        self.progress = true;
        self.reputation = true;
        self
    }

    pub fn early_timeouts(mut self, p: u8) -> Self {
        self.early = p;
        self
    }

    /// The backoff profile: per-member early timeouts while its count is below `k`, lowered by `rule`.
    pub fn backoff(mut self, k: u8, rule: Backoff) -> Self {
        self.backoff = Some((k, rule));
        self
    }

    pub fn fixed_frames(mut self) -> Self {
        self.frame_choice = false;
        self
    }

    pub fn repairable(mut self) -> Self {
        self.repair = true;
        self
    }

    /// The pinned-cut case: a repair that takes `k` views, for its episode's cut ([`Cuts::repair_views`]).
    pub fn repair_in(mut self, k: u8) -> Self {
        self.repair = true;
        self.repair_views = k;
        self
    }

    /// The root member m computes for block `b`, given its state (v0.3's repair, or the pinned-cut case's).
    fn root_for(&self, m: u8, mm: &Member, b: &Block) -> bool {
        if self.own_root(m) {
            return true;
        }
        if self.repair_views == 0 {
            return mm.repaired;
        }
        let ep = mm.episode;
        mm.repaired && ep.h >= 1 && b.h >= ep.h && same_cut(&b.ancestor(ep.h), &ep)
    }

    /// The latest-view block on `parent` whose votes split (two voters, different roots), if any: what the pin
    /// re-proposes.
    fn split_child(&self, s: &State, parent: &Block) -> Option<Block> {
        let mut best: Option<Block> = None;
        for m in &s.net {
            let Msg::Vote { block, root, .. } = m else { continue };
            if block.h != parent.h + 1 || block.parent() != *parent {
                continue;
            }
            let split = s.net.iter().any(|o| matches!(o, Msg::Vote { block: b2, root: r2, .. } if b2 == block && r2 != root));
            if split && best.is_none_or(|b| block.view() > b.view()) {
                best = Some(*block);
            }
        }
        best
    }

    pub fn corrupt(mut self, m: u8) -> Self {
        self.corrupt = Some(m);
        self
    }

    /// The root member m computes for any block: the right one (true), unless its replica is fault-injected. In v0 the
    /// root is abstract: one bit, right or wrong.
    pub fn own_root(&self, m: u8) -> bool {
        self.corrupt != Some(m)
    }

    fn roots(&self) -> bool {
        self.mutation != Some(Mutation::VoteWithoutRoot)
    }

    pub fn mutate(mut self, m: Mutation) -> Self {
        self.mutation = Some(m);
        self
    }

    pub fn faulty(&self) -> u8 {
        0
    }

    /// D80 (b), coordinator ruling 2026-11-10: t = floor((n-1)/3), q = floor((n+t)/2) + 1.
    pub fn quorum(&self) -> usize {
        let n = self.n as usize;
        let t = (n - 1) / 3;
        let q = (n + t) / 2 + 1;
        if self.mutation == Some(Mutation::QuorumOneTooSmall) { q - 1 } else { q }
    }

    pub fn leader(&self, view: u8) -> u8 {
        (view - 1 + self.offset) % self.n
    }

    /// The leader of view `v` for a proposal on `parent` (v0.1.3, ruling (A), pe-agree's `leader_on`): the parent's
    /// own window (every timed-out view along its certified chain, committed or not; @fable-reviewer's F1), with every
    /// view strictly between the parent's view and `v` folded in (none of them has a block in this chain, so each
    /// timed out). None: nobody may lead (only under the SkipEveryTimedOut control).
    pub fn leader_on(&self, v: u8, parent: &Block) -> Option<u8> {
        let base = if self.mutation == Some(Mutation::CommittedWindow) { self.committed_in(parent) } else { *parent };
        let (mut window, mut bad) = self.rep_of(&base);
        for u in parent.view() + 1..v {
            if let Some(l) = self.pick(u, &window, &bad) {
                window.push(l);
                bad.push(l);
            }
        }
        self.pick(v, &window, &bad)
    }

    /// The reputation of `chain` were it final: the leaders of its timed-out views, oldest first, every view of each
    /// gap between its blocks entering in turn, each derived from the window as it stood (pe-agree's `fold_gap`). The
    /// window and the full list (the latter for the SkipEveryTimedOut control).
    fn rep_of(&self, chain: &Block) -> (Vec<u8>, Vec<u8>) {
        let mut window: Vec<u8> = Vec::new();
        let mut bad: Vec<u8> = Vec::new();
        if !self.reputation {
            return (window, bad);
        }
        let mut prev_view = 0u8;
        for k in 0..chain.h {
            let bv = chain.ancestor(k + 1).view();
            for u in prev_view + 1..bv {
                if let Some(l) = self.pick(u, &window, &bad) {
                    window.push(l);
                    bad.push(l);
                }
            }
            prev_view = bv;
        }
        (window, bad)
    }

    /// The first member from view `v`'s rotation leader that isn't in the window's last `rep_window` entries.
    fn pick(&self, v: u8, window: &[u8], bad: &[u8]) -> Option<u8> {
        let rot = self.leader(v);
        if !self.reputation {
            return Some(rot);
        }
        if self.mutation == Some(Mutation::SkipEveryTimedOut) {
            return (0..self.n).map(|i| (rot + i) % self.n).find(|l| !bad.contains(l));
        }
        let w = &window[window.len().saturating_sub(self.rep_window())..];
        (0..self.n).map(|i| (rot + i) % self.n).find(|l| !w.contains(l))
    }

    /// The block final within `b`'s own certified chain (option (b), @design-reviewer m.. Q2): the highest ancestor
    /// x below `b` whose child in that chain was proposed in the very next view. A proposal's parent is certified, and
    /// so is each of its ancestors, so proposer and voters derive the leader from the same data, whatever each has
    /// committed itself.
    pub fn committed_in(&self, b: &Block) -> Block {
        let mut k = b.h;
        while k >= 2 {
            let (x, child) = (b.ancestor(k - 1), b.ancestor(k));
            if child.view() == x.view() + 1 {
                return x;
            }
            k -= 1;
        }
        Block::GENESIS
    }

    fn hcap(&self) -> u8 {
        let spoiled = self.backoff.map_or(self.early, |_| HMAX as u8);
        self.heights + 1 + spoiled.min(HMAX as u8 - 1 - self.heights)
    }

    fn byz(&self) -> bool {
        self.fault == Fault::Byzantine
    }

    /// Runs the cut protocol (honest members, and an author-faulty member).
    pub fn protocol(&self, m: u8) -> bool {
        m < self.n && !(m < self.silent && self.fault == Fault::Silent) && !(m == 0 && self.fault == Fault::Byzantine)
    }

    /// Whom the properties are about.
    pub fn honest(&self, m: u8) -> bool {
        m < self.n && (m >= self.silent || self.fault != Fault::Silent) && (m != 0 || matches!(self.fault, Fault::None | Fault::Silent))
    }

    fn has(&self, m: u16, e: u8) -> bool {
        m & (1 << e) != 0
    }

    fn sig_checked(&self, e: u8) -> bool {
        self.mutation == Some(Mutation::NoSignatureCheck) || self.entries[e as usize].signed_ok()
    }

    /// Votes for `b` with root `r`: the honest ones sent, and the Byzantine member's, which counts for anything (it
    /// equivocates). Without roots in votes (the control), every vote for `b` counts.
    fn votes(&self, s: &State, b: &Block, r: bool) -> usize {
        let honest = s.net.iter().filter(|m| matches!(m, Msg::Vote { block, root, .. } if block == b && (*root == r || !self.roots()))).count();
        honest + usize::from(self.byz())
    }

    pub fn certified(&self, s: &State, c: &Cert) -> bool {
        c.block.h == 0 || self.votes(s, &c.block, c.root) >= self.quorum()
    }

    fn certified_blocks(&self, s: &State) -> Vec<Cert> {
        let mut out = vec![Cert::GENESIS];
        for m in &s.net {
            if let Msg::Vote { block, root, .. } = m {
                let c = Cert { block: *block, root: *root || !self.roots() };
                if !out.contains(&c) && self.certified(s, &c) {
                    out.push(c);
                }
            }
        }
        out
    }

    fn timeouts(&self, s: &State, view: u8) -> Vec<Cert> {
        s.net.iter().filter_map(|m| match m { Msg::Timeout { view: v, high, .. } if *v == view => Some(*high), _ => None }).collect()
    }

    /// The highest certificates a valid timeout certificate for `view` can show: the maximum over each quorum-sized set
    /// of timeouts (the Byzantine member's own timeout may show genesis). Empty if no certificate can be formed.
    fn tc_maxima(&self, s: &State, view: u8) -> Vec<Cert> {
        let mut pool = self.timeouts(s, view);
        if self.byz() {
            pool.push(Cert::GENESIS);
        }
        let q = self.quorum();
        let mut out: Vec<Cert> = Vec::new();
        if pool.len() < q {
            return out;
        }
        for mask in 0u32..(1 << pool.len()) {
            if mask.count_ones() as usize != q {
                continue;
            }
            let best = (0..pool.len()).filter(|i| mask & (1 << i) != 0).map(|i| pool[i]).max_by_key(|c| c.block.view()).unwrap();
            if !out.contains(&best) {
                out.push(best);
            }
        }
        out
    }

    /// The chain segment a cut adds for author `a`: from `to` back to (excluding) `from`, in chain order, by the prev
    /// links the entries name. None if the walk doesn't reach `from`.
    fn segment(&self, from: u8, to: u8) -> Option<Vec<u8>> {
        let mut seg = Vec::new();
        let mut x = to;
        while x != from {
            if x == NONE || seg.len() > 8 {
                return None;
            }
            seg.push(x);
            x = self.entries[x as usize].prev;
        }
        seg.reverse();
        Some(seg)
    }

    /// Does a voter that knows the entries `known` accept `block`'s cut as extending its parent's?
    fn cut_ok(&self, block: &Block, known: u16) -> bool {
        let parent = block.parent();
        let (pc, nc) = (parent.cut(), block.cut());
        let h = block.h;
        if self.mutation == Some(Mutation::AcceptProposalUnchecked) {
            return true;
        }
        let hi = block.frame();
        let no_cap = self.mutation == Some(Mutation::NoPin);
        if self.mutation != Some(Mutation::NoFrameCheck) && !(parent.frame() < hi && (no_cap || hi <= parent.frame() + FRAME_STEP_MAX)) {
            return false;
        }
        if h > self.heights {
            return nc == pc;
        }
        for a in 0..self.n as usize {
            if nc[a] == pc[a] {
                continue;
            }
            if self.mutation == Some(Mutation::VoteWithoutChainValidation) {
                // d1: the named entry is checked alone; the chain up to it is not.
                let e = &self.entries[nc[a] as usize];
                if !(self.has(known, nc[a]) && e.author as usize == a && self.sig_checked(nc[a]) && e.stamp < hi) {
                    return false;
                }
                continue;
            }
            let Some(seg) = self.segment(pc[a], nc[a]) else { return false };
            for &x in &seg {
                let e = &self.entries[x as usize];
                if !(self.has(known, x) && e.author as usize == a && self.sig_checked(x) && e.stamp < hi) {
                    return false;
                }
            }
        }
        true
    }

    /// An honest proposer's cut at the child of `parent`: for each author, the longest linked, signed chain it holds,
    /// stamped below the frame `hi`. Returns the cut and the entries the proposal carries.
    fn build_cut(&self, me: u8, parent: &Block, held: u16, hi: u8) -> ([u8; NMAX], u16) {
        let mut cut = parent.cut();
        let h = parent.h + 1;
        let mut carried = 0u16;
        if h > self.heights {
            return (cut, 0);
        }
        if self.mutation == Some(Mutation::SkipAfterFaulty) && parent.h > 0 && !self.protocol(parent.proposer()) {
            return (cut, 0);
        }
        for a in 0..self.n as usize {
            if self.mutation == Some(Mutation::OwnEntriesOnly) && a != me as usize {
                continue;
            }
            loop {
                let next = (0..self.entries.len() as u8).find(|&x| {
                    let e = &self.entries[x as usize];
                    self.has(held, x) && e.author as usize == a && e.prev == cut[a] && self.sig_checked(x) && e.stamp < hi
                });
                match next {
                    Some(x) => {
                        cut[a] = x;
                        carried |= 1 << x;
                    }
                    None => break,
                }
            }
            if self.mutation == Some(Mutation::VoteWithoutChainValidation) {
                // d1: past a hole, take the furthest entry held anyway.
                let seq0 = if cut[a] == NONE { 0 } else { self.entries[cut[a] as usize].seq };
                let far = (0..self.entries.len() as u8)
                    .filter(|&x| {
                        let e = &self.entries[x as usize];
                        self.has(held, x) && e.author as usize == a && e.seq > seq0 && self.sig_checked(x) && e.stamp < hi
                    })
                    .max_by_key(|&x| self.entries[x as usize].seq);
                if let Some(x) = far {
                    cut[a] = x;
                    carried |= 1 << x;
                }
            }
        }
        (cut, carried)
    }

    /// The verdicts a member with entries `known` and final block `fin` reaches: (effective, void). With `known` = every
    /// entry this is the ground truth. Only a covered entry can be void (coordinator): an uncovered entry
    /// stays pending, held but never applied, until a cut covers it (then void as late if stamped before that cut's
    /// previous frame), except a fork: an entry whose (author, seq) a final cut covers with another entry is void. A
    /// covered entry whose earlier chain is not all known is pending too, except under the d1 mutation, which judges
    /// it alone.
    pub fn verdicts(&self, fin: &Block, known: u16) -> (u16, u16) {
        let (mut eff, mut void) = (0u16, 0u16);
        for k in 1..=fin.h.min(self.heights) {
            let (e, v) = self.verdicts_at(fin, known, k);
            eff |= e;
            void |= v;
        }
        (eff, void)
    }

    /// The verdicts the cut at height `k` of `fin` decides: on the entries it newly covers, and the forks of them.
    pub fn verdicts_at(&self, fin: &Block, known: u16, k: u8) -> (u16, u16) {
        let (mut eff, mut void) = (0u16, 0u16);
        let d1 = self.mutation == Some(Mutation::VoteWithoutChainValidation);
        let anc = fin.ancestor(k);
        let lo = anc.parent().frame();
        let (pc, nc) = (anc.parent().cut(), anc.cut());
        for a in 0..self.n as usize {
            if nc[a] == pc[a] {
                continue;
            }
            let seg = self.segment(pc[a], nc[a]).unwrap_or_else(|| vec![nc[a]]);
            for &x in &seg {
                let e = &self.entries[x as usize];
                // A fork of x: another entry this member holds at the same (author, seq).
                for z in 0..self.entries.len() as u8 {
                    let f = &self.entries[z as usize];
                    if z != x && self.has(known, z) && f.author == e.author && f.seq == e.seq {
                        void |= 1 << z;
                    }
                }
                if !self.has(known, x) {
                    continue;
                }
                // The entries before x in its author's chain, by its prev links.
                let mut earlier = Vec::new();
                let mut y = e.prev;
                while y != NONE {
                    earlier.push(y);
                    y = self.entries[y as usize].prev;
                }
                let all_known = earlier.iter().all(|&y| self.has(known, y));
                let ok = if all_known {
                    e.stamp >= lo && earlier.iter().all(|&y| self.entries[y as usize].stamp <= e.stamp)
                } else if d1 {
                    e.stamp >= lo
                } else {
                    continue;
                };
                if ok { eff |= 1 << x } else { void |= 1 << x }
            }
        }
        (eff, void)
    }

    /// Every entry the final block's cuts cover, by their prev links.
    pub fn covered(&self, fin: &Block) -> u16 {
        let mut c = 0u16;
        for k in 1..=fin.h.min(self.heights) {
            let anc = fin.ancestor(k);
            let (pc, nc) = (anc.parent().cut(), anc.cut());
            for a in 0..self.n as usize {
                if nc[a] != pc[a] {
                    for x in self.segment(pc[a], nc[a]).unwrap_or_else(|| vec![nc[a]]) {
                        c |= 1 << x;
                    }
                }
            }
        }
        c
    }

    fn note_held(&self, s: &mut State) {
        if !self.progress {
            return;
        }
        let honest: Vec<u8> = (0..self.n).filter(|&m| self.honest(m)).collect();
        let h_now = honest.iter().map(|&m| s.m[m as usize].high.block.h).max().unwrap_or(0);
        // Held with its whole earlier chain (an entry past a hole can't be covered yet). Entries come in chain order,
        // so a predecessor is judged first.
        for e in 0..self.entries.len() {
            let prev = self.entries[e].prev;
            let chain_ok = prev == NONE || s.all_held_at[prev as usize] != NONE;
            if s.all_held_at[e] == NONE && chain_ok && honest.iter().all(|&m| self.has(s.m[m as usize].held, e as u8)) {
                s.all_held_at[e] = h_now;
            }
        }
    }

    fn all_entries(&self) -> u16 {
        ((1u32 << self.entries.len()) - 1) as u16
    }

    // ---- member steps ----

    /// A member learns that `x` is certified: its highest certificate, the view, and the two-chain commit.
    fn note_cert(&self, mm: &mut Member, me: u8, c: Cert) {
        let x = c.block;
        // RootSplit: a quorum's root for this block is not the one this member computed.
        if x.h > 0 && self.roots() && c.root != self.root_for(me, mm, &x) {
            mm.split = true;
        }
        if x.view() > mm.high.block.view() {
            mm.high = c;
        }
        if x.view() >= mm.view {
            mm.view = x.view() + 1;
            if x.h > 0 && matches!(self.backoff, Some((_, Backoff::ResetOnCert))) {
                mm.backoff = 0;
            }
        }
        if x.h >= 2 {
            let p = x.parent();
            if p.h >= 1 && x.view() == p.view() + 1 {
                if mm.committed.extends(&p) {
                } else if p.extends(&mm.committed) {
                    mm.committed = p;
                    if matches!(self.backoff, Some((_, Backoff::HalveOnCommit))) {
                        mm.backoff /= 2;
                    }
                    // Fetch by name (coordinator): a member reports a cut final only once it holds every
                    // entry the cut covers, fetched from the voters (at least one honest voter holds each). Modelled as
                    // done at the commit. The d1 defect finalizes without it.
                    if self.mutation != Some(Mutation::VoteWithoutChainValidation) {
                        mm.held |= self.covered(&p);
                    }
                } else {
                    mm.undone = true; // a final cut that does not extend this member's final cut
                }
            }
        }
    }

    fn on_propose(&self, s: &mut State, m: u8, block: Block, proot: bool, tc: Option<Cert>, carried: u16) {
        let mut mm = s.m[m as usize];
        let v = block.view();
        let p = block.parent();
        mm.held |= carried;
        self.note_cert(&mut mm, m, Cert { block: p, root: proot });
        if let Some(t) = tc {
            self.note_cert(&mut mm, m, t);
            if v > mm.view {
                mm.view = v;
            }
        }
        let lock_ok = p.view() + 1 == v || tc.is_some_and(|t| p.view() >= t.block.view()) || self.mutation == Some(Mutation::NoLockRule);
        // The voter's leader check, derived from the proposal's own certified chain (option (b)).
        let leader_ok = self.leader_on(v, &p) == Some(block.proposer());
        if leader_ok && v == mm.view && v > mm.voted && v > mm.timed_out && v <= self.views && lock_ok && self.cut_ok(&block, mm.held) {
            mm.voted = v;
            let root = self.root_for(m, &mm, &block);
            if self.repair_views > 0 && !root && !same_cut(&block, &mm.episode) {
                // A wrong root at another cut: a new episode, the repair from scratch.
                mm.episode = block;
                mm.progress = 0;
                mm.repaired = false;
            }
            s.net.insert(Msg::Vote { voter: m, block, root });
        }
        s.m[m as usize] = mm;
    }

    /// No honest member can make a step, timeouts included: whatever the faulty member does or withholds, the honest
    /// side is done. Liveness is judged here, so a faulty member that stays silent can't hide a stall.
    pub fn honest_stuck(&self, s: &State) -> bool {
        let mut acts = Vec::new();
        let timeouts = self.mutation != Some(Mutation::NoTimeouts) && (!self.liveness || self.quiescent(s));
        self.honest_actions(s, &mut acts, timeouts);
        acts.into_iter().all(|a| self.next_state(s, a).is_none())
    }

    fn quiescent(&self, s: &State) -> bool {
        let mut acts = Vec::new();
        self.honest_actions(s, &mut acts, false);
        acts.into_iter().all(|a| self.next_state(s, a).is_none())
    }

    fn honest_actions(&self, s: &State, acts: &mut Vec<Action>, with_timeouts: bool) {
        let certified = self.certified_blocks(s);
        for m in 0..self.n {
            if !self.protocol(m) {
                continue;
            }
            for msg in &s.net {
                match msg {
                    Msg::Entry { to, .. } if *to == m => acts.push(Action::Deliver(m, *msg)),
                    Msg::Propose { .. } => acts.push(Action::Deliver(m, *msg)),
                    _ => {}
                }
            }
            for c in &certified {
                if c.block.h > 0 {
                    acts.push(Action::Observe(m, *c));
                }
            }
            let mm = &s.m[m as usize];
            if mm.view <= self.views && !self.tc_maxima(s, mm.view).is_empty() {
                let mut opts = vec![mm.high];
                for t in self.timeouts(s, mm.view) {
                    if !opts.contains(&t) {
                        opts.push(t);
                    }
                }
                for o in opts {
                    acts.push(Action::AdvanceTc(m, o));
                }
            }
            acts.push(Action::Propose(m, false));
            if self.frame_choice {
                acts.push(Action::Propose(m, true));
            }
            if with_timeouts {
                acts.push(Action::Timeout(m));
            }
            if self.repair
                && self.corrupt == Some(m)
                && !mm.repaired
                && mm.voted > 0
                && (self.repair_views == 0 || (mm.episode.h > 0 && mm.repair_view < mm.view))
            {
                acts.push(Action::Repair(m));
            }
        }
    }

    fn adversary_actions(&self, s: &State, acts: &mut Vec<Action>) {
        if !matches!(self.fault, Fault::Author | Fault::Byzantine) {
            return;
        }
        for e in (0..self.entries.len() as u8).filter(|_| self.send_entries) {
            if self.entries[e as usize].signer != 0 {
                continue;
            }
            for to in 1..self.n {
                if !self.has(s.m[to as usize].held, e) {
                    acts.push(Action::AdvEntry(to, e));
                }
            }
        }
        if !self.byz() {
            return;
        }
        let certified = self.certified_blocks(s);
        for v in 1..=self.views {

            let mut tcs: Vec<Option<Cert>> = vec![None];
            if v > 1 {
                tcs.extend(self.tc_maxima(s, v - 1).into_iter().map(Some));
            }
            for pc in certified.iter().filter(|c| c.block.view() < v && c.block.h < self.hcap()) {
                let parent = &pc.block;
                if self.leader_on(v, parent) != Some(0) {
                    continue;
                }
                for (cut, frame) in self.adversary_cuts(parent).into_iter().flat_map(|c| self.adversary_frames(parent).into_iter().map(move |f| (c, f))) {
                    let block = parent.child(v, frame, cut, 0);
                    let mut carried = 0u16;
                    for a in 0..self.n as usize {
                        let mut x = cut[a];
                        while x != NONE {
                            carried |= 1 << x;
                            x = self.entries[x as usize].prev;
                        }
                    }
                    for tc in &tcs {
                        for to in 1..self.n {
                            acts.push(Action::AdvPropose(to, Msg::Propose { block, proot: pc.root, tc: *tc, carried }));
                        }
                    }
                }
            }
        }
    }

    /// The frames the Byzantine proposer names at the child of `parent`: one step, two (between the honest stamps), K and
    /// 2K above it. Beyond the content heights only K: the frame no longer bears on any verdict.
    fn adversary_frames(&self, parent: &Block) -> Vec<u8> {
        let p = parent.frame();
        if parent.h + 1 > self.heights || !self.frame_choice {
            return vec![p + FRAMES];
        }
        let mut out = vec![p + 1, p + 2, p + FRAMES, p + FRAME_STEP_MAX];
        if self.mutation == Some(Mutation::NoFrameCheck) {
            out.push(p); // not above the parent's: only the control's voters accept it
        }
        out
    }

    /// The Byzantine proposer's cuts at the child of `parent`: per author, keep the parent's or name any entry that
    /// claims that author (forks, back-dated, forged, replayed, out of window).
    fn adversary_cuts(&self, parent: &Block) -> Vec<[u8; NMAX]> {
        let pc = parent.cut();
        if parent.h + 1 > self.heights {
            return vec![pc];
        }
        let mut out = vec![pc];
        for a in 0..self.n as usize {
            let opts: Vec<u8> = (0..self.entries.len() as u8).filter(|&x| self.entries[x as usize].author as usize == a && x != pc[a]).collect();
            let mut next = Vec::new();
            for c in &out {
                for &x in &opts {
                    let mut c2 = *c;
                    c2[a] = x;
                    next.push(c2);
                }
            }
            out.extend(next);
        }
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Block {
    pub h: u8,
    pub views: [u8; HMAX],
    /// frames[k]: the frame the proposer named for the cut at height k + 1.
    pub frames: [u8; HMAX],
    /// cuts[k][a]: the last entry of author a covered at height k + 1 (cumulative), or NONE.
    pub cuts: [[u8; NMAX]; HMAX],
    /// proposers[k]: who proposed the cut at height k + 1 (v0.2, @design-reviewer m.. bounded progress, and the
    /// voter's leader check).
    pub proposers: [u8; HMAX],
}

/// Two blocks carry the same cut: the same parent, frame and heads (their views and proposers may differ).
fn same_cut(a: &Block, b: &Block) -> bool {
    a.h == b.h && a.h >= 1 && a.parent() == b.parent() && a.frame() == b.frame() && a.cut() == b.cut()
}

impl Block {
    pub const GENESIS: Block =
        Block { h: 0, views: [0; HMAX], frames: [0; HMAX], cuts: [[NONE; NMAX]; HMAX], proposers: [NONE; HMAX] };

    pub fn proposer(&self) -> u8 {
        if self.h == 0 { NONE } else { self.proposers[self.h as usize - 1] }
    }

    pub fn view(&self) -> u8 {
        if self.h == 0 { 0 } else { self.views[self.h as usize - 1] }
    }

    pub fn frame(&self) -> u8 {
        if self.h == 0 { 0 } else { self.frames[self.h as usize - 1] }
    }

    pub fn cut(&self) -> [u8; NMAX] {
        if self.h == 0 { [NONE; NMAX] } else { self.cuts[self.h as usize - 1] }
    }

    pub fn parent(&self) -> Block {
        let mut b = *self;
        if b.h > 0 {
            let k = b.h as usize - 1;
            b.views[k] = 0;
            b.frames[k] = 0;
            b.cuts[k] = [NONE; NMAX];
            b.proposers[k] = NONE;
            b.h -= 1;
        }
        b
    }

    pub fn child(&self, view: u8, frame: u8, cut: [u8; NMAX], proposer: u8) -> Block {
        let mut b = *self;
        let k = b.h as usize;
        b.proposers[k] = proposer;
        b.views[k] = view;
        b.frames[k] = frame;
        b.cuts[k] = cut;
        b.h += 1;
        b
    }

    pub fn ancestor(&self, h: u8) -> Block {
        let mut b = *self;
        while b.h > h {
            b = b.parent();
        }
        b
    }

    /// Is `a` this block or one of its ancestors?
    pub fn extends(&self, a: &Block) -> bool {
        a.h <= self.h && (0..a.h as usize).all(|k| a.views[k] == self.views[k] && a.frames[k] == self.frames[k] && a.cuts[k] == self.cuts[k] && a.proposers[k] == self.proposers[k])
    }
}

impl fmt::Debug for Block {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.h == 0 {
            return write!(f, "genesis");
        }
        let parts: Vec<String> = (0..self.h as usize)
            .map(|k| {
                let c: Vec<String> = self.cuts[k].iter().map(|&x| if x == NONE { "-".into() } else { x.to_string() }).collect();
                format!("v{}m{}@{}[{}]", self.views[k], self.proposers[k], self.frames[k], c.join(","))
            })
            .collect();
        write!(f, "{}", parts.join(">"))
    }
}

/// A certified block, with the root its quorum voted for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Cert {
    pub block: Block,
    pub root: bool,
}

impl Cert {
    pub const GENESIS: Cert = Cert { block: Block::GENESIS, root: true };
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub enum Msg {
    Entry { to: u8, e: u8 },
    /// From the view's leader; the parent's certificate is implied (the parent must be certified), `tc` is the highest
    /// certificate of the timeout certificate for the view before, if the proposal needs one.
    Propose { block: Block, proot: bool, tc: Option<Cert>, carried: u16 },
    /// Over (block, the voter's own root).
    Vote { voter: u8, block: Block, root: bool },
    Timeout { voter: u8, view: u8, high: Cert },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Member {
    pub view: u8,
    pub voted: u8,
    pub timed_out: u8,
    pub proposed: u8,
    /// The highest certified block it knows.
    pub high: Cert,
    pub held: u16,
    pub committed: Block,
    /// A final cut arrived that does not extend this member's final cut.
    pub undone: bool,
    /// It has seen a quorum certify a root it did not compute (RootSplit).
    pub split: bool,
    /// Its backoff count (the backoff profile): timeouts fired, lowered by the profile's rule, capped at K.
    pub backoff: u8,
    /// Its replica was repaired (v0.3): it computes the right root from now on (for its episode's cut, in the
    /// pinned-cut case).
    pub repaired: bool,
    /// The pinned-cut case: the split block its repair is for (h 0: none), the views of repair done, and the last view
    /// it made a step in.
    pub episode: Block,
    pub progress: u8,
    pub repair_view: u8,
}

impl Member {
    fn new(held: u16) -> Member {
        Member { view: 1, voted: 0, timed_out: 0, proposed: 0, high: Cert::GENESIS, held, committed: Block::GENESIS, undone: false, split: false, backoff: 0, repaired: false, episode: Block::GENESIS, progress: 0, repair_view: 0 }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    pub m: [Member; NMAX],
    /// Every message sent. Delivery doesn't remove one, so delay, reordering, duplication and loss are all covered.
    pub net: BTreeSet<Msg>,
    /// Timeouts fired so far before the network settled (liveness profile with `early` > 0).
    pub early: u8,
    /// Per entry: the highest certified height an honest member knew when every honest member first held it (NONE
    /// until then, and always NONE unless the model tracks progress).
    pub all_held_at: [u8; 16],
}

#[derive(Clone, PartialEq, Debug)]
pub enum Action {
    Deliver(u8, Msg),
    /// A member collects a quorum of votes for a block.
    Observe(u8, Cert),
    Timeout(u8),
    /// The corrupt member's replica is repaired (v0.3).
    Repair(u8),
    /// A member forms a timeout certificate for its view, adopting the given certificate from it.
    AdvanceTc(u8, Cert),
    /// A leader proposes; true names the frame 2K above the parent's (catching up), false K above.
    Propose(u8, bool),
    AdvEntry(u8, u8),
    AdvPropose(u8, Msg),
}

impl Model for Cuts {
    type State = State;
    type Action = Action;

    fn init_states(&self) -> Vec<State> {
        let mut m = [Member::new(0); NMAX];
        let mut net = BTreeSet::new();
        for (i, e) in self.entries.iter().enumerate() {
            m[e.signer as usize].held |= 1 << i;
            if e.signer != 0 || self.fault == Fault::None {
                for to in 0..self.n {
                    if to != e.signer && self.protocol(to) {
                        net.insert(Msg::Entry { to, e: i as u8 });
                    }
                }
            }
        }
        let mut s = State { m, net, early: 0, all_held_at: [NONE; 16] };
        self.note_held(&mut s);
        vec![s]
    }

    fn actions(&self, s: &State, acts: &mut Vec<Action>) {
        // In the backoff profile each Timeout checks its own member's count (next_state).
        let timeouts = self.mutation != Some(Mutation::NoTimeouts)
            && (!self.liveness || self.backoff.is_some() || s.early < self.early || self.quiescent(s));
        self.honest_actions(s, acts, timeouts);
        self.adversary_actions(s, acts);
        if self.productive_only {
            acts.retain(|a| self.next_state(s, a.clone()).is_some());
        }
    }

    fn next_state(&self, s0: &State, a: Action) -> Option<State> {
        let mut s = s0.clone();
        match a {
            Action::Deliver(m, Msg::Entry { e, .. }) => {
                s.m[m as usize].held |= 1 << e;
            }
            Action::Deliver(m, Msg::Propose { block, proot, tc, carried }) | Action::AdvPropose(m, Msg::Propose { block, proot, tc, carried }) => {
                self.on_propose(&mut s, m, block, proot, tc, carried);
            }
            Action::Deliver(..) | Action::AdvPropose(..) => return None,
            Action::Observe(m, b) => {
                let mut mm = s.m[m as usize];
                self.note_cert(&mut mm, m, b);
                s.m[m as usize] = mm;
            }
            Action::Timeout(m) => {
                let early = self.liveness && (self.early > 0 || self.backoff.is_some()) && !self.quiescent(s0);
                let mm = &mut s.m[m as usize];
                if mm.timed_out >= mm.view || mm.view > self.views {
                    return None;
                }
                if let Some((k, _)) = self.backoff {
                    if early && mm.backoff >= k {
                        return None; // its timeout has grown past the round trip
                    }
                    mm.backoff = (mm.backoff + 1).min(k);
                }
                mm.timed_out = mm.view;
                let (view, high) = (mm.view, mm.high);
                s.net.insert(Msg::Timeout { voter: m, view, high });
                if early && self.backoff.is_none() {
                    s.early += 1; // fired before the network settled
                }
            }
            Action::Repair(m) => {
                let mm = &mut s.m[m as usize];
                if mm.repaired || self.corrupt != Some(m) || mm.voted == 0 {
                    return None;
                }
                if self.repair_views == 0 {
                    mm.repaired = true;
                } else {
                    // One step of the repair per view (the ladder's steps take time; a split view ends at once).
                    if mm.episode.h == 0 || mm.repair_view >= mm.view {
                        return None;
                    }
                    mm.repair_view = mm.view;
                    mm.progress += 1;
                    mm.repaired = mm.progress >= self.repair_views;
                }
            }
            Action::AdvanceTc(m, o) => {
                let mut mm = s.m[m as usize];
                let v = mm.view;
                self.note_cert(&mut mm, m, o);
                mm.view = mm.view.max(v + 1);
                s.m[m as usize] = mm;
            }
            Action::Propose(m, wide) => {
                let mut mm = s.m[m as usize];
                let v = mm.view;
                if v > self.views || mm.proposed >= v || mm.timed_out >= v {
                    return None;
                }
                let tc = if mm.high.block.view() + 1 == v {
                    None
                } else {
                    let maxima = self.tc_maxima(&s, v - 1);
                    let Some(t) = maxima.into_iter().min_by_key(|c| c.block.view()) else { return None };
                    if t.block.view() > mm.high.block.view() {
                        mm.high = t;
                    }
                    Some(t)
                };
                let (parent, proot) = (mm.high.block, mm.high.root);
                if self.leader_on(v, &parent) != Some(m) {
                    return None;
                }
                if parent.h >= self.hcap() {
                    return None;
                }
                if wide && parent.h >= self.heights {
                    return None; // beyond the content heights the frame bears on no verdict: K only
                }
                let pinned = if self.repair_views > 0 { self.split_child(&s, &parent) } else { None };
                let (block, carried) = match pinned {
                    // The pin (L4'): the split cut again, frame and heads, until the height is certified.
                    Some(b) if self.mutation != Some(Mutation::NoPin) => {
                        if wide {
                            return None;
                        }
                        (parent.child(v, b.frame(), b.cut(), m), 0)
                    }
                    _ => {
                        let mut frame = parent.frame() + if wide { FRAME_STEP_MAX } else { FRAMES };
                        if self.mutation == Some(Mutation::NoPin) {
                            // Time moved on: a re-proposal on this parent names a newer frame than any before it.
                            let newest = s
                                .net
                                .iter()
                                .filter_map(|x| match x {
                                    Msg::Propose { block, .. } if block.h == parent.h + 1 && block.parent() == parent => Some(block.frame()),
                                    _ => None,
                                })
                                .max();
                            if let Some(f) = newest {
                                frame = frame.max(f + FRAMES);
                            }
                        }
                        let (cut, carried) = self.build_cut(m, &parent, mm.held, frame);
                        if self.mutation == Some(Mutation::SkipEmptyCut) && cut == parent.cut() {
                            return None;
                        }
                        (parent.child(v, frame, cut, m), carried)
                    }
                };
                mm.proposed = v;
                s.m[m as usize] = mm;
                s.net.insert(Msg::Propose { block, proot, tc, carried });
            }
            Action::AdvEntry(to, e) => {
                s.m[to as usize].held |= 1 << e;
            }
        }
        self.note_held(&mut s);
        if s == *s0 { None } else { Some(s) }
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut p = vec![
            Property::always("agreement", |c: &Cuts, s: &State| {
                let hs: Vec<&Member> = (0..c.n).filter(|&m| c.honest(m)).map(|m| &s.m[m as usize]).collect();
                hs.iter().all(|a| hs.iter().all(|b| a.committed.extends(&b.committed) || b.committed.extends(&a.committed)))
            }),
            Property::always("validity: chains", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| {
                    let fin = s.m[m as usize].committed;
                    (1..=fin.h).all(|k| {
                        let anc = fin.ancestor(k);
                        let (pc, nc) = (anc.parent().cut(), anc.cut());
                        if k > c.heights {
                            return nc == pc;
                        }
                        (0..c.n as usize).all(|a| {
                            nc[a] == pc[a]
                                || c.segment(pc[a], nc[a]).is_some_and(|seg| {
                                    seg.iter().all(|&x| {
                                        let e = &c.entries[x as usize];
                                        e.author as usize == a && e.signed_ok() && e.stamp < anc.frame()
                                    })
                                })
                        })
                    })
                })
            }),
            // Two honest members that have both judged an entry against their final cuts judged it the same way.
            // Per cut (coordinator): any two honest members that hold a cut as final reach the same verdict
            // on every entry it covers, effective or void, and none is left pending (fetch by name).
            Property::always("validity: void set the same everywhere", |c: &Cuts, s: &State| {
                let hs: Vec<&Member> = (0..c.n).filter(|&m| c.honest(m)).map(|m| &s.m[m as usize]).collect();
                hs.iter().all(|a| {
                    hs.iter().all(|b| {
                        let top = a.committed.h.min(b.committed.h).min(c.heights);
                        (1..=top).all(|k| {
                            let cov = c.covered(&a.committed.ancestor(k)) & !c.covered(&a.committed.ancestor(k - 1));
                            let (ea, va) = c.verdicts_at(&a.committed, a.held, k);
                            let (eb, vb) = c.verdicts_at(&b.committed, b.held, k);
                            ea & cov == eb & cov && va & cov == vb & cov && (ea | va) & cov == cov
                        })
                    })
                })
            }),
            // Every verdict an honest member has reached is the one the whole chain gives, so learning more entries never
            // changes it (D-1: a final frame never carries an entry that is later void); and final cuts only extend.
            Property::always("no final frame undone", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| {
                    let mm = &s.m[m as usize];
                    let (eff, void) = c.verdicts(&mm.committed, mm.held);
                    let (te, tv) = c.verdicts(&mm.committed, c.all_entries());
                    !mm.undone && eff & tv == 0 && void & te == 0
                })
            }),
            // Nothing takes effect below a frame an earlier final cut named (v0.1: frames are the proposer's): frames
            // only rise, and every effective entry a cut covers is stamped at or above every earlier cut's frame.
            Property::always("no entry takes effect below an earlier final frame", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| {
                    let mm = &s.m[m as usize];
                    let fin = mm.committed;
                    (1..=fin.h).all(|k| fin.ancestor(k).frame() > fin.ancestor(k - 1).frame())
                        && (1..=fin.h.min(c.heights)).all(|k| {
                            let floor = (0..k).map(|j| fin.ancestor(j).frame()).max().unwrap_or(0);
                            let eff = c.verdicts_at(&fin, mm.held, k).0;
                            (0..c.entries.len()).all(|x| eff & (1 << x) == 0 || c.entries[x].stamp >= floor)
                        })
                })
            }),
            // A member never holds a final cut whose quorum root differs from its own without knowing it (RootSplit).
            Property::always("root: a diverged replica learns it at the cut", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| {
                    let mm = &s.m[m as usize];
                    mm.committed.h == 0 || c.own_root(m) || mm.repaired || mm.split
                })
            }),
            Property::sometimes("a cut is final", |c: &Cuts, s: &State| (0..c.n).any(|m| c.honest(m) && s.m[m as usize].committed.h >= 1)),
        ];
        if self.liveness {
            p.push(Property::always("liveness: every end state has a final cut at every honest member", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| s.m[m as usize].committed.h >= 1) || !c.honest_stuck(s)
            }));
            // The last cut needs a child (condition 5): when content stops, an empty cut still follows, so every content
            // height ends final.
            p.push(Property::always("liveness: every content cut ends final", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| s.m[m as usize].committed.h >= c.heights) || !c.honest_stuck(s)
            }));
        }
        if self.progress {
            // Bounded progress (@design-reviewer's fix to v0.2): an honest entry every honest member held (with its
            // earlier chain) while the highest certified height any honest member knew was h is covered by the first
            // final cut at height h + 2 or above that a protocol-following member proposed and whose frame is above the
            // entry's stamp (n3-silent-progress found the stamp gap: m1.3, stamped 7, can't be in a cut at frame 6). A faulty proposer's cuts
            // are skipped, not excused: the next honest cut must recover the entry. Within the content heights.
            p.push(Property::always("progress: an entry all hold at h is covered by h + 2", |c: &Cuts, s: &State| {
                (0..c.n).filter(|&m| c.honest(m)).all(|m| {
                    let fin = s.m[m as usize].committed;
                    (0..c.entries.len()).all(|e| {
                        let h = s.all_held_at[e];
                        let def = &c.entries[e];
                        if h == NONE || def.signer == c.faulty() && c.fault != Fault::None {
                            return true;
                        }
                        // The first final cut at height h + 2 or above, within the content heights, that a
                        // protocol-following member proposed.
                        let top = fin.h.min(c.heights);
                        // A cut covers only entries stamped below its frame, so an entry stamped later waits for one.
                        let due = |k: u8| fin.ancestor(k).frame() > def.stamp;
                        match (h + 2..=top).find(|&k| c.protocol(fin.ancestor(k).proposer()) && due(k)) {
                            Some(k) => c.covered(&fin.ancestor(k)) & (1 << e) != 0,
                            None => true,
                        }
                    })
                })
            }));
        }
        if self.corrupt.is_some() && self.repair {
            p.push(Property::sometimes("a repaired replica finalizes with the right root", |c: &Cuts, s: &State| {
                c.corrupt.is_some_and(|m| s.m[m as usize].repaired && s.m[m as usize].committed.h >= 1)
            }));
        }
        if self.corrupt.is_some() && !self.repair {
            p.push(Property::sometimes("a diverged replica sees RootSplit", |c: &Cuts, s: &State| {
                (0..c.n).any(|m| c.honest(m) && s.m[m as usize].split && s.m[m as usize].committed.h >= 1)
            }));
        }
        if matches!(self.fault, Fault::Author | Fault::Byzantine) {
            p.push(Property::sometimes("a faulty author's entry takes effect", |c: &Cuts, s: &State| {
                (0..c.n).any(|m| c.honest(m) && {
                    let mm = &s.m[m as usize];
                    let eff = c.verdicts(&mm.committed, mm.held).0;
                    (0..c.entries.len()).any(|x| c.entries[x].signer == 0 && eff & (1 << x) != 0)
                })
            }));
        }
        if self.two_leaders {
            p.push(Property::sometimes("two members propose in one view", |_: &Cuts, s: &State| {
                s.net.iter().any(|a| {
                    let Msg::Propose { block: ba, .. } = a else { return false };
                    s.net.iter().any(|b| {
                        matches!(b, Msg::Propose { block: bb, .. } if bb.view() == ba.view() && bb.proposer() != ba.proposer())
                    })
                })
            }));
        }
        // Only a covered entry can be void, so a late one needs a second content cut to cover it.
        if self.honest_authors > 0 && !self.liveness && self.heights >= 2 {
            p.push(Property::sometimes("an honest entry is void (late)", |c: &Cuts, s: &State| {
                (0..c.n).any(|m| c.honest(m) && {
                    let mm = &s.m[m as usize];
                    let void = c.verdicts(&mm.committed, mm.held).1;
                    (0..c.entries.len()).any(|x| c.entries[x].signer != 0 && void & (1 << x) != 0)
                })
            }));
        }
        p
    }
}

/// v0.1.3 (the seed-71 stall fix): a view can have two leaders on different parents, driven through the model's own
/// actions from its initial state, with every safety property checked at each state on the path (@fable-reviewer's
/// construction, @design-reviewer's conditions).
#[cfg(test)]
mod two_leaders_tests {
    use super::*;
    use stateright::{Expectation, Model};

    fn safe(c: &Cuts, s: &State, what: &str) {
        for p in c.properties() {
            if p.expectation == Expectation::Always {
                assert!((p.condition)(c, s), "{what}: {} breaks", p.name);
            }
        }
    }

    fn step(c: &Cuts, s: &State, what: &str, pred: impl Fn(&Action) -> bool) -> State {
        let mut acts = Vec::new();
        c.actions(s, &mut acts);
        let a = acts.into_iter().find(|a| pred(a)).unwrap_or_else(|| panic!("not enabled: {what}"));
        let n = c.next_state(s, a).unwrap_or_else(|| panic!("no next state: {what}"));
        safe(c, &n, what);
        n
    }

    fn proposal(s: &State, v: u8, by: u8) -> Option<Block> {
        s.net.iter().find_map(|m| match m {
            Msg::Propose { block, .. } if block.view() == v && block.proposer() == by => Some(*block),
            _ => None,
        })
    }

    /// Delivers member `by`'s view-`v` proposal to `to` (each votes), and has `seers` observe its certificate.
    fn certify(c: &Cuts, mut s: State, v: u8, by: u8, to: &[u8], seers: &[u8]) -> State {
        let b = proposal(&s, v, by).unwrap_or_else(|| panic!("no view-{v} proposal by {by}"));
        for &m in to {
            s = step(c, &s, &format!("deliver v{v} to {m}"), |a| matches!(a, Action::Deliver(x, Msg::Propose { block, .. }) if *x == m && *block == b));
        }
        for &m in seers {
            s = step(c, &s, &format!("{m} observes v{v}"), |a| matches!(a, Action::Observe(x, cert) if *x == m && cert.block == b));
        }
        s
    }

    /// The path to two view-6 proposals, through the model's own actions (`views` bounds what follows).
    fn two_leaders_path(views: u8) -> (Cuts, State) {
        // n = 4, all honest, window one, rotation 0, 1, 2, 3. View 1's leader 0 times out, so B2's chain has 0 in its
        // window. Views 2-4 are certified; at view 5 the rotation's 0 is skipped and 1 leads. Only 1 sees view 5's
        // certificate; 0, 2 and 3 time out on view 5, whose timeout certificate holds view 4's block. View 6: member 1
        // on B5 (no gap, window [0]) leads; on B4 the gap folds view 5's leader 1 in (window [1]), so 2 leads.
        // Heights past the three content cuts come from the early allowance (hcap): B5 is height 4.
        let adv = Adversary { fork: false, backdate: false, forge: false, replay: false, send: true };
        let c = Cuts::new(4, Fault::None, views, 3, 1, adv, 0).early_timeouts(1).two_leaders();
        let mut s = c.init_states().remove(0);
        for m in 0..4 {
            s = step(&c, &s, &format!("{m} times out on view 1"), |a| *a == Action::Timeout(m));
        }
        for m in 0..4 {
            s = step(&c, &s, &format!("{m} advances past view 1"), |a| matches!(a, Action::AdvanceTc(x, o) if *x == m && o.block.h == 0));
        }
        for (v, leader) in [(2u8, 1u8), (3, 2), (4, 3)] {
            s = step(&c, &s, &format!("{leader} proposes v{v}"), |a| *a == Action::Propose(leader, false));
            s = certify(&c, s, v, leader, &[0, 1, 2, 3], &[0, 1, 2, 3]);
        }
        s = step(&c, &s, "1 proposes v5 (0 skipped)", |a| *a == Action::Propose(1, false));
        s = certify(&c, s, 5, 1, &[1, 2, 3], &[1]);
        for m in [0u8, 2, 3] {
            s = step(&c, &s, &format!("{m} times out on view 5"), |a| *a == Action::Timeout(m));
        }
        for m in [0u8, 2, 3] {
            s = step(&c, &s, &format!("{m} advances past view 5 on B4"), |a| matches!(a, Action::AdvanceTc(x, o) if *x == m && o.block.view() == 4));
        }
        s = step(&c, &s, "1 proposes v6 on B5", |a| *a == Action::Propose(1, false));
        s = step(&c, &s, "2 proposes v6 on B4 with the timeout certificate", |a| *a == Action::Propose(2, false));
        (c, s)
    }

    #[test]
    fn two_leaders_in_one_view_at_n4() {
        let (c, mut s) = two_leaders_path(6);
        let (a, b) = (proposal(&s, 6, 1).expect("1's v6"), proposal(&s, 6, 2).expect("2's v6"));
        assert_eq!((a.parent().view(), b.parent().view()), (5, 4));
        // Both pass the voters' leader check (`leader_ok`), each on its own parent.
        assert_eq!(c.leader_on(6, &a.parent()), Some(1));
        assert_eq!(c.leader_on(6, &b.parent()), Some(2));
        let two = c.properties().into_iter().find(|p| p.name == "two members propose in one view").expect("the example");
        assert!((two.condition)(&c, &s), "the example's predicate");
        // Every member gets both: each votes once in view 6, so at most one is certified, and the path stays safe.
        for m in 0..4u8 {
            for blk in [a, b] {
                let mut acts = Vec::new();
                c.actions(&s, &mut acts);
                if let Some(x) = acts.into_iter().find(|x| matches!(x, Action::Deliver(y, Msg::Propose { block, .. }) if *y == m && *block == blk)) {
                    if let Some(n) = c.next_state(&s, x) {
                        safe(&c, &n, &format!("deliver a v6 proposal to {m}"));
                        s = n;
                    }
                }
            }
        }
        let certified: Vec<Cert> = c.certified_blocks(&s).into_iter().filter(|x| x.block.view() == 6).collect();
        assert!(certified.len() <= 1, "two view-6 blocks certified: {certified:?}");
    }
    /// The model started from the two-leader state: @design-reviewer's seeded row.
    struct Seeded {
        c: Cuts,
        s0: State,
    }

    impl Model for Seeded {
        type State = State;
        type Action = Action;
        fn init_states(&self) -> Vec<State> {
            vec![self.s0.clone()]
        }
        fn actions(&self, s: &State, acts: &mut Vec<Action>) {
            self.c.actions(s, acts)
        }
        fn next_state(&self, s: &State, a: Action) -> Option<State> {
            self.c.next_state(s, a)
        }
        fn properties(&self) -> Vec<stateright::Property<Self>> {
            vec![stateright::Property::always("every safety property of the cuts model", |m: &Seeded, s: &State| {
                m.c.properties().iter().filter(|p| p.expectation == Expectation::Always).all(|p| (p.condition)(&m.c, s))
            })]
        }
    }

    /// Run with `--ignored`: [V] 8,798,105 unique states, every one safe, in 463 s on 4 threads.
    #[test]
    #[ignore]
    fn from_two_leaders_every_behaviour_stays_safe() {
        // Views 6-8 from the two-leader state, breadth-first to depth 12: votes for either proposal in any order,
        // observations, timeouts and the proposals of views 7 and 8.
        use stateright::Checker;
        let (c, s0) = two_leaders_path(8);
        let checker = Seeded { c, s0 }.checker().threads(4).target_max_depth(12).spawn_bfs().join();
        eprintln!("seeded row: {} states, {} unique", checker.state_count(), checker.unique_state_count());
        checker.assert_properties();
    }

}
