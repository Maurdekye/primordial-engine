//! The L1 Branch slice: a member that founds a new line alone at n = 2 (F3 design v4 L1, as amended by v5).
//!
//! Written from the design text alone, as an independent reading (not from pe-agree's code). It runs model v1's
//! epochs (`epochs.rs`, unchanged: two-chain voting with the lock, timeouts, Admit, and a network that delays,
//! reorders, duplicates and drops) for the parent line L, and adds per member:
//! - **the fence:** a durable record, "no more votes, timeouts or proposals on L", written with the pending branch
//!   data before `Branch` is signed. After it the member sends nothing on L (it may still receive and learn);
//! - **the pending branch data:** P, the tail and f, saved with the fence;
//! - **`Branch`,** published from the pending data. Its base is what the new line L' takes as shared with L;
//! - **a crash,** once per member: volatile data is lost, durable data (the fence and the pending data) stays.
//!   L's own vote state is persisted already (agreement.md 8) and is not touched.
//!
//! A member may fence only while its epoch on L has two members. Both may, so the partition case (both branch) is in.
//!
//! **The base, v5's rule** (design v5 "The tail: A's exact voted cuts"):
//! - P is the highest cut the member holds a finality proof for (its final log's end);
//! - the tail starts with the exact parent of any block the member voted for in the very next view of the same epoch
//!   (that parent becomes final if the block is certified, which needs no further vote of the member's): the highest
//!   such parent above P;
//! - then one cut the member forms itself, by L's own rules: on L's grid (+ STEP), covering the entries it holds
//!   stamped at or above its parent's frame and below its own. Its frame is f.
//!
//! Entries stamped at or above f are the member's to re-issue on L' (only an author re-issues its own, v5).
//!
//! **Left out:** v4's control "a slow member branching". The model has no clock, so no agreement property separates
//! a slow brancher from a healthy one; the rule protects the faster player's experience (U3), not agreement.

use std::fmt;

use stateright::{Model, Property};

use crate::epochs::{Blk, EAction, EDef, EState, Epochs, Kind, Mem, Msg, EM, H, K, NONE, STEP};

/// Controls: each changes one rule of the branch, and the checker must find a counterexample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BMut {
    /// The ruled merge rule without its link: a re-issued entry carries no link to its original, so a merge counts
    /// the two apart (diverge-eng's control).
    UnlinkedReissue,
    /// v3's base: P is the newest final cut, and one cut on top covers every entry the member holds stamped below f.
    HeadsBase,
    /// v5's new control: the base omits the doubly voted cut (P's ancestry plus the member's own tail cut).
    NoVotedParent,
    /// v4's control: the member's highest vote is treated as agreed, without its finality proof.
    HighestVoteAgreed,
    /// The fence does not stop the member: it goes on voting, timing out and proposing on L.
    VoteAfterFence,
    /// `Branch` may be signed and published before the fence and the pending data are durable.
    BranchBeforeFence,
    /// Recovery after a crash recomputes the base from the member's current state instead of republishing the
    /// pending branch data.
    RecomputeOnRestart,
    /// The property is not narrowed to the fork's epoch: every cut final on L, in any later epoch too, must be in
    /// the base.
    NoNarrowing,
}

/// One branch: the base and what L' re-issues.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rec {
    /// The member's epoch on L at the fork.
    pub ep: u8,
    /// P: its final log's end at the fork.
    pub p: Blk,
    /// The base's L part: the highest L cut the base takes as shared (P, or a doubly voted parent above it).
    pub top: Blk,
    /// The base itself: `top` with the member's own tail cut on it (or `top` if the state holds no more heights).
    pub base: Blk,
    /// f: the tail cut's frame. The member's own entries stamped at or above it are re-issued on L'.
    pub f: u8,
}

impl fmt::Debug for Rec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Rec{{ep {}, P {:?}, top {:?}, base {:?}, f {}}}", self.ep, self.p, self.top, self.base, self.f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Br {
    /// The durable fence record.
    pub fence: bool,
    /// The pending branch data (durable once the fence is written; volatile before it).
    pub pending: Option<Rec>,
    /// The first `Branch` it published (public, so a crash does not take it back).
    pub published: Option<Rec>,
    /// It published a second, different `Branch` for L.
    pub second: bool,
    /// It sent on L (a vote, timeout, proposal or entry) after its fence or its `Branch`.
    pub sent_after: bool,
    pub crashed: bool,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct BState {
    pub s: EState,
    pub br: [Br; K],
}

#[derive(Clone, PartialEq, Debug)]
pub enum BAction {
    L(EAction),
    /// Member k fences, with f this many grid steps above its top (1 unless the row varies f).
    Fence(u8, u8),
    Publish(u8),
    Crash(u8),
}

#[derive(Clone, Debug)]
pub struct Branching {
    pub name: &'static str,
    /// The parent line's configuration (model v1).
    pub l: Epochs,
    /// Keys that may branch (bit per key).
    pub branchers: u8,
    /// Each brancher may crash once.
    pub crashes: bool,
    pub mutation: Option<BMut>,
    /// The configuration admits a third member on L (T1e): adds the example "L went on without the brancher".
    pub admits: bool,
    /// P5 probe: adds the examples that show the walks reach P5's preconditions (each alone).
    pub probe: bool,
    pub productive_only: bool,
    /// Start the search here instead of at the initial state (the P5 probe's second stage: the end of a found trace).
    pub start: Option<BState>,
    /// Also judge the old property 5 (no entry takes effect on both lines): a red in the Admit case.
    pub old_p5: bool,
    /// The fence may take f 1 to this many grid steps above its top (v5's hung-B rule; 1 = the next grid frame).
    pub f_steps: u8,
}

/// The candidates' chain at member k: its final log's end, and the parent of every block it voted for in the view
/// right after the parent's (same epoch). v5: each of those can still become final without another vote of k's.
fn candidates(s: &EState, k: u8) -> Vec<Blk> {
    let mut out = vec![s.m[k as usize].fin];
    for m in &s.net {
        if let Msg::Vote { voter, b } = m {
            if *voter != k {
                continue;
            }
            let p = b.parent();
            if p.h > 0 && p.epoch() == b.epoch() && p.ev() + 1 == b.ev() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

impl Branching {
    /// The entries member k re-issues on L' under rec r: its own, authored, stamped at or above f.
    fn reissued(&self, s: &BState, k: u8, r: &Rec) -> u16 {
        let mut re = 0u16;
        for (e, d) in self.l.entries.iter().enumerate() {
            if d.author == k && s.s.authored & (1 << e) != 0 && self.l.stamp_of(&s.s, e) >= r.f {
                re |= 1 << e;
            }
        }
        re
    }
    fn is(&self, m: BMut) -> bool {
        self.mutation == Some(m)
    }

    /// Members of k's current epoch on L, as its final log says.
    fn epoch_size(&self, s: &EState, k: u8) -> u32 {
        let mm: &Mem = &s.m[k as usize];
        if mm.ep == NONE { 0 } else { self.l.my_members(s, mm).count_ones() }
    }

    /// The branch member k would form now.
    pub fn rec_of(&self, s: &EState, k: u8) -> Rec {
        self.rec_at(s, k, 1)
    }

    /// The same with f `j` grid steps above the top: v5's hung-B rule may pick f above B's chain-head stamp.
    pub fn rec_at(&self, s: &EState, k: u8, j: u8) -> Rec {
        let mm = &s.m[k as usize];
        let p = mm.fin;
        let mut top = p;
        if self.is(BMut::HighestVoteAgreed) {
            // Its highest vote (by epoch and view), taken as agreed.
            for m in &s.net {
                if let Msg::Vote { voter, b } = m {
                    if *voter == k && b.ev() > top.ev() && b.extends(&p) {
                        top = *b;
                    }
                }
            }
        } else if !self.is(BMut::HeadsBase) && !self.is(BMut::NoVotedParent) {
            for c in candidates(s, k) {
                if c.h > top.h {
                    top = c;
                }
            }
        }
        let ep = mm.ep;
        let ev = (top.epoch() << 4) | 15;
        let f = top.frame() + STEP * j;
        let base = if (top.h as usize) < H {
            let inc = if self.is(BMut::HeadsBase) {
                // v3: every entry it holds stamped below f, on top of the newest final cut.
                let mut inc = top.inc();
                for e in 0..self.l.entries.len() {
                    let bit = 1u16 << e;
                    if mm.held & bit != 0 && s.authored & bit != 0 && self.l.stamp_of(s, e) < f {
                        inc |= bit;
                    }
                }
                inc
            } else {
                self.l.build(s, k, &top, top.epoch(), f)
            };
            top.child(ev, f, inc, k)
        } else {
            top
        };
        Rec { ep, p, top, base, f }
    }

    /// The acting member of an L action that sends on L, if it is one.
    fn sender(a: &EAction) -> Option<u8> {
        match a {
            EAction::Deliver(k, Msg::Propose { .. }) => Some(*k),
            EAction::Timeout(k) | EAction::Propose(k) | EAction::Author(k, _) | EAction::Restart(k) => Some(*k),
            _ => None,
        }
    }

    /// The branches in a state: each member's pending data and published branch.
    fn recs(s: &BState) -> Vec<(u8, Rec)> {
        let mut out = Vec::new();
        for k in 0..K as u8 {
            let b = &s.br[k as usize];
            for r in [b.pending, b.published].into_iter().flatten() {
                if !out.contains(&(k, r)) {
                    out.push((k, r));
                }
            }
        }
        out
    }

    /// The cut of member m's final log the property judges against rec: its end, or, once it has moved past the
    /// fork's epoch, that epoch's E (v4: "every final cut on L" narrowed to the fork's epoch).
    fn judged(&self, mm: &Mem, r: &Rec) -> Blk {
        if mm.fin.epoch() > r.ep && !self.is(BMut::NoNarrowing) && (r.ep as usize) < EM {
            mm.ends[r.ep as usize]
        } else {
            mm.fin
        }
    }

    fn members(&self, s: &BState) -> Vec<u8> {
        (0..K as u8).filter(|&k| self.l.honest(k) && s.s.m[k as usize].ep != NONE).collect()
    }
}

impl Model for Branching {
    type State = BState;
    type Action = BAction;

    fn init_states(&self) -> Vec<BState> {
        if let Some(s) = &self.start {
            return vec![s.clone()];
        }
        self.l.init_states().into_iter().map(|s| BState { s, br: [Br::default(); K] }).collect()
    }

    fn actions(&self, s: &BState, acts: &mut Vec<BAction>) {
        let mut la = Vec::new();
        self.l.actions(&s.s, &mut la);
        for a in la {
            if let Some(k) = Self::sender(&a) {
                if s.br[k as usize].fence && !self.is(BMut::VoteAfterFence) {
                    continue;
                }
            }
            acts.push(BAction::L(a));
        }
        for k in 0..K as u8 {
            if self.branchers & (1 << k) == 0 {
                continue;
            }
            for j in 1..=self.f_steps {
                acts.push(BAction::Fence(k, j));
            }
            acts.push(BAction::Publish(k));
            if self.crashes {
                acts.push(BAction::Crash(k));
            }
        }
        if self.productive_only {
            acts.retain(|a| self.next_state(s, a.clone()).is_some());
        }
    }

    fn next_state(&self, s0: &BState, a: BAction) -> Option<BState> {
        let mut s = s0.clone();
        match a {
            BAction::L(la) => {
                let sender = Self::sender(&la);
                s.s = self.l.next_state(&s0.s, la)?;
                if let Some(k) = sender {
                    let b = &mut s.br[k as usize];
                    if b.fence || b.published.is_some() {
                        b.sent_after = true;
                    }
                }
            }
            BAction::Fence(k, j) => {
                let b = s.br[k as usize];
                if b.fence || self.epoch_size(&s.s, k) != 2 {
                    return None;
                }
                // The fence and the pending data are written together (one durable record). Under
                // BranchBeforeFence a branch already published keeps its data.
                let pending = b.pending.unwrap_or_else(|| self.rec_at(&s.s, k, j));
                let b = &mut s.br[k as usize];
                b.fence = true;
                b.pending = Some(pending);
            }
            BAction::Publish(k) => {
                let b = s.br[k as usize];
                let rec = match (b.fence, b.pending) {
                    (true, Some(r)) => r,
                    // Only after a crash under RecomputeOnRestart: the fence stands, the data is gone.
                    (true, None) => self.rec_of(&s.s, k),
                    (false, Some(r)) if self.is(BMut::BranchBeforeFence) => r,
                    (false, None) if self.is(BMut::BranchBeforeFence) && self.epoch_size(&s.s, k) == 2 => {
                        self.rec_of(&s.s, k)
                    }
                    _ => return None,
                };
                let b = &mut s.br[k as usize];
                b.pending = Some(rec);
                match b.published {
                    None => b.published = Some(rec),
                    Some(r) if r != rec => b.second = true,
                    Some(_) => {}
                }
            }
            BAction::Crash(k) => {
                let b = &mut s.br[k as usize];
                if b.crashed || (!b.fence && b.pending.is_none()) {
                    return None;
                }
                b.crashed = true;
                if !b.fence || self.is(BMut::RecomputeOnRestart) {
                    b.pending = None;
                }
            }
        }
        if s == *s0 { None } else { Some(s) }
    }

    fn properties(&self) -> Vec<Property<Self>> {
        let mut v = vec![
            // 1. v5's property: every cut final on L in the fork's epoch, at any member at any time, is an ancestor of
            //    the base's L part.
            Property::always("every final cut of the fork's epoch is in the base", |c: &Branching, s: &BState| {
                Branching::recs(s).iter().all(|(_, r)| {
                    c.members(s).iter().all(|&m| r.top.extends(&c.judged(&s.s.m[m as usize], r)))
                })
            }),
            // 2. The same on outcomes: every entry stamped below such a cut's frame has the same verdict in the base
            //    as on L (effective, or not: void, or never to be covered on time). "Below f, void or unseen stays so."
            Property::always("the base gives L's verdicts", |c: &Branching, s: &BState| {
                Branching::recs(s).iter().all(|(_, r)| {
                    let eb = c.l.chain(&s.s, &r.base).effective;
                    c.members(s).iter().all(|&m| {
                        let fcut = c.judged(&s.s.m[m as usize], r);
                        let el = c.l.chain(&s.s, &fcut).effective;
                        (0..c.l.entries.len()).all(|e| {
                            let bit = 1u16 << e;
                            s.s.authored & bit == 0
                                || c.l.stamp_of(&s.s, e) >= fcut.frame()
                                || (eb & bit != 0) == (el & bit != 0)
                        })
                    })
                })
            }),
            // 3. After its fence or its `Branch`, a member sends nothing on L.
            Property::always("nothing sent on L after the fence", |_: &Branching, s: &BState| {
                s.br.iter().all(|b| !b.sent_after)
            }),
            // 4. One `Branch` per member per line, across a crash.
            Property::always("one branch per member", |_: &Branching, s: &BState| s.br.iter().all(|b| !b.second)),
            // 5, per line (coordinator ruling (b), after this model's Admit-case counterexample to the old property 5):
            // 5a. No entry takes effect twice on L': the base and the re-issued tail are disjoint ("stamp exactly f":
            //     below f in the base, at or above f re-issued). L's own log holds each entry once by construction.
            Property::always(P5A, |c: &Branching, s: &BState| {
                Branching::recs(s).iter().all(|(k, r)| c.l.chain(&s.s, &r.base).effective & c.reissued(s, *k, r) == 0)
            }),
            // 5b. An entry and its re-issue count at most once in any merged line. The merge counts an entry in both
            //     lines once, as main's (divergence.md 9.2), and skips a re-issue whose link names an entry it already
            //     counted (the merge report names it). Judged for L' merged with every member's final log on L.
            Property::always(P5B, |c: &Branching, s: &BState| {
                Branching::recs(s).iter().all(|(k, r)| {
                    let eb = c.l.chain(&s.s, &r.base).effective;
                    let re = c.reissued(s, *k, r);
                    c.members(s).iter().all(|&m| {
                        let counted = c.l.chain(&s.s, &s.s.m[m as usize].fin).effective | eb;
                        (0..c.l.entries.len()).all(|e| {
                            let bit = 1u16 << e;
                            if re & bit == 0 {
                                return true;
                            }
                            // The re-issue's link: its original entry, unless the control strips it.
                            let linked = !c.is(BMut::UnlinkedReissue);
                            let skipped = linked && counted & bit != 0;
                            let times = u8::from(counted & bit != 0) + u8::from(!skipped);
                            times <= 1
                        })
                    })
                })
            }),
            // 6. At a member that could branch, the cuts that could still become final lie on one chain (otherwise no
            //    base could hold them all).
            Property::always("the candidates lie on one chain", |c: &Branching, s: &BState| {
                (0..K as u8).filter(|&k| c.branchers & (1 << k) != 0 && c.epoch_size(&s.s, k) == 2).all(|k| {
                    let cs = candidates(&s.s, k);
                    cs.iter().all(|a| cs.iter().all(|b| a.extends(b) || b.extends(a)))
                })
            }),
            Property::sometimes("a branch published", |_: &Branching, s: &BState| {
                s.br.iter().any(|b| b.published.is_some())
            }),
            // The case the doubly voted parent exists for: a cut became final on L after the fork, above P.
            Property::sometimes("an L cut final after the fork, above P", |c: &Branching, s: &BState| {
                Branching::recs(s)
                    .iter()
                    .any(|(_, r)| c.members(s).iter().any(|&m| c.judged(&s.s.m[m as usize], r).h > r.p.h))
            }),
            Property::sometimes("a base with a doubly voted parent above P", |_: &Branching, s: &BState| {
                Branching::recs(s).iter().any(|(_, r)| r.top.h > r.p.h)
            }),
            Property::sometimes("an entry re-issued on L'", |c: &Branching, s: &BState| {
                Branching::recs(s).iter().any(|(k, r)| {
                    c.l.entries.iter().enumerate().any(|(e, d)| {
                        d.author == *k && s.s.authored & (1 << e) != 0 && c.l.stamp_of(&s.s, e) >= r.f
                    })
                })
            }),
        ];
        if self.branchers.count_ones() >= 2 {
            v.push(Property::sometimes("both members branched", |_: &Branching, s: &BState| {
                s.br.iter().filter(|b| b.published.is_some()).count() >= 2
            }));
        }
        if self.crashes {
            v.push(Property::sometimes("a crash after the fence, the branch kept", |_: &Branching, s: &BState| {
                s.br.iter().any(|b| b.crashed && b.published.is_some() && b.pending.is_some())
            }));
        }
        if self.old_p5 {
            // The old property 5, a red in the Admit case: no entry takes effect both on L after the base and on L'.
            v.push(Property::always(P5, |c: &Branching, s: &BState| {
                Branching::recs(s).iter().all(|(k, r)| {
                    let eb = c.l.chain(&s.s, &r.base).effective;
                    let re = c.reissued(s, *k, r);
                    c.members(s).iter().all(|&m| c.l.chain(&s.s, &s.s.m[m as usize].fin).effective & !eb & re == 0)
                })
            }));
        }
        if self.probe {
            // P5's two preconditions, each alone: the brancher holds an entry it re-issues on L' (authored, stamped at
            // or above f), and a member of L has a final entry beyond the brancher's base.
            v.push(Property::sometimes("probe: the brancher has an entry to re-issue", |c: &Branching, s: &BState| {
                Branching::recs(s).iter().any(|(k, r)| {
                    c.l.entries.iter().enumerate().any(|(e, d)| {
                        d.author == *k && s.s.authored & (1 << e) != 0 && c.l.stamp_of(&s.s, e) >= r.f
                    })
                })
            }));
            v.push(Property::sometimes(STAGE, |c: &Branching, s: &BState| {
                Branching::recs(s).iter().any(|(k, r)| {
                    (0..c.l.entries.len()).any(|e| {
                        c.l.entries[e].author == *k && s.s.authored & (1 << e) != 0 && c.l.stamp_of(&s.s, e) >= r.f && {
                            let held = s.s.m.iter().enumerate().filter(|(m, mm)| *m != *k as usize && mm.ep != NONE && mm.ep > r.ep && mm.held & (1 << e) != 0).count();
                            held >= 2
                        }
                    })
                })
            }));
            v.push(Property::sometimes("probe: L took an entry beyond the base", |c: &Branching, s: &BState| {
                Branching::recs(s).iter().any(|(_, r)| {
                    let eb = c.l.chain(&s.s, &r.base).effective;
                    c.members(s).iter().any(|&m| c.l.chain(&s.s, &s.s.m[m as usize].fin).effective & !eb != 0)
                })
            }));
        }
        if self.admits {
            v.push(Property::sometimes("L went on without the brancher", |_: &Branching, s: &BState| {
                Branching::recs(s).iter().any(|(_, r)| s.s.m.iter().any(|m| m.ep != NONE && m.ep > r.ep && m.fin.epoch() > r.ep))
            }));
        }
        v
    }
}

fn ord(name: &'static str, author: u8, prev: u8, stamp: u8) -> EDef {
    EDef { name, author, chain: 0, prev, stamp, kind: Kind::Ord, at_start: true }
}

/// L at n = 2 (members 0 and 1). Member 1's entry stamped 1 (the one a cut at frame 2 can lack), and member 0's
/// entries stamped 1 and 5 (5 is above every f the views reach: it is re-issued on L').
pub fn n2(name: &'static str) -> Branching {
    let mut l = crate::epochs::base(
        name,
        0b0011,
        vec![ord("o1", 1, NONE, 1), ord("o0", 0, NONE, 1), ord("o0b", 0, 1, 5)],
    );
    l.views = 3;
    Branching { name, l, branchers: 0b0011, crashes: true, mutation: None, admits: false, probe: false, productive_only: false, start: None, old_p5: false, f_steps: 1 }
}

/// T1e: L at n = 2 with an `Admit{2}` signed by member 1, so L can reach a three-member epoch where members 1 and 2
/// form a quorum without 0. Member 0 has an entry stamped 5 (re-issued on L'). The rotation is shifted (offset 2) so
/// that member 1 leads view 1 of each epoch and member 2 view 2 of epoch 1: with the default, the brancher leads view
/// 2 of epoch 1, and nothing after E can become final without it. Epoch 1 cuts are at frames 4, 6, ...; a cut that
/// covers the entry stamped 5 (frame 6) is final only through views 4 and 5 (view 3 is the brancher's).
pub fn n2_admit(name: &'static str, views: u8) -> Branching {
    let mut l = crate::epochs::base(
        name,
        0b0011,
        vec![
            EDef { name: "admit(2)", author: 1, chain: 0, prev: NONE, stamp: 0, kind: Kind::Admit(2), at_start: true },
            ord("o0b", 0, NONE, 5),
        ],
    );
    l.views = views;
    l.offset = 2;
    Branching { name, l, branchers: 0b0001, crashes: false, mutation: None, admits: true, probe: views >= 5, productive_only: false, start: None, old_p5: false, f_steps: 1 }
}

impl Branching {
    pub fn old_p5(mut self) -> Self {
        self.old_p5 = true;
        self
    }
    pub fn mutate(mut self, m: BMut) -> Self {
        self.mutation = Some(m);
        self
    }
    pub fn only(mut self, branchers: u8) -> Self {
        self.branchers = branchers;
        self
    }
    pub fn f_steps(mut self, n: u8) -> Self {
        self.f_steps = n;
        self
    }
    pub fn no_crash(mut self) -> Self {
        self.crashes = false;
        self
    }
}

pub struct BRow {
    pub model: Branching,
    pub expect_fail: &'static [&'static str],
    pub depth: usize,
    pub what: &'static str,
    /// Seeded random walks (this many) instead of the bounded search: for a probe deeper than the bound.
    pub walks: Option<u64>,
}

const P1: &str = "every final cut of the fork's epoch is in the base";
const P2: &str = "the base gives L's verdicts";
const P3: &str = "nothing sent on L after the fence";
const P4: &str = "one branch per member";
const P5: &str = "no entry takes effect on both lines";
const P5A: &str = "no entry takes effect twice on L'";
const P5B: &str = "an entry and its re-issue count once in a merge";
/// The P5 probe's staging example: L is past the fork's epoch without the brancher, and two of its members hold an
/// entry the brancher re-issues on L'. The probe's second stage searches exhaustively from the end of its trace.
pub const STAGE: &str = "probe: L went on without the brancher, two members holding a re-issued entry";

pub fn suite() -> Vec<BRow> {
    let d = 30;
    vec![
        BRow { model: n2("br-n2"), expect_fail: &[], depth: 20, walks: None, what: "n = 2, both may branch and crash once" },
        BRow { model: n2_admit("br-n2-admit", 3), expect_fail: &[], depth: 26, walks: None, what: "n = 2 with Admit{2} in flight (T1e)" },
        BRow { model: n2("br-n2-f3").f_steps(3), expect_fail: &[], depth: 20, walks: None, what: "n = 2, f 1, 2 or 3 grid steps above the top (v5's hung-B rule, Part 4's choice)" },
        BRow { model: n2_admit("br-n2-admit-f3", 3).f_steps(3), expect_fail: &[], depth: 26, walks: None, what: "the same with Admit{2} in flight" },
        BRow {
            model: n2("ctl-heads").mutate(BMut::HeadsBase).only(0b0001).no_crash(),
            expect_fail: &[P1, P2],
            depth: d,
            walks: None, what: "v3's heads rule: the newest final cut plus every held entry stamped below f",
        },
        BRow {
            model: n2("ctl-novoted").mutate(BMut::NoVotedParent).only(0b0001).no_crash(),
            expect_fail: &[P1, P2],
            depth: d,
            walks: None, what: "v5's control: a base that omits the doubly voted cut",
        },
        BRow {
            model: n2("find-highvote").mutate(BMut::HighestVoteAgreed).only(0b0001).no_crash(),
            expect_fail: &[],
            depth: d,
            walks: None, what: "FINDING (not a control): v4's highest vote taken as agreed gives no split at n = 2: every cut that can still become final in the fork's epoch is an ancestor of the brancher's highest vote, so the harm is a wrong label",
        },
        BRow {
            model: n2("ctl-afterfence").mutate(BMut::VoteAfterFence).only(0b0001).no_crash(),
            expect_fail: &[P1, P2],
            depth: d,
            walks: None, what: "the fence does not stop votes, timeouts and proposals on L",
        },
        BRow {
            model: n2("ctl-beforefence").mutate(BMut::BranchBeforeFence).only(0b0001),
            expect_fail: &[P1, P2, P3],
            depth: d,
            walks: None, what: "Branch signed before the fence is durable, then a crash",
        },
        BRow {
            model: n2("ctl-recompute").mutate(BMut::RecomputeOnRestart).only(0b0001),
            expect_fail: &[P4],
            depth: d,
            walks: None, what: "recovery recomputes the base instead of republishing the pending data",
        },
        BRow {
            model: n2_admit("ctl-nonarrow", 3).mutate(BMut::NoNarrowing),
            expect_fail: &[P1],
            depth: d,
            walks: None, what: "the property not narrowed to the fork's epoch, with Admit{2} in flight",
        },
    ]
    .into_iter()
    // The Admit case past E, at 5 views (P5's case, too deep for the bound): seeded walks to a staging state where L
    // went on without the brancher holding a re-issued entry, then every behaviour from its end.
    .chain([
        BRow {
            model: n2_admit("br-n2-admit-deep", 5),
            expect_fail: &[],
            depth: 60,
            walks: Some(2_000_000),
            what: "n = 2 with Admit{2}, 5 views: L goes on without the brancher and takes its re-issued entry",
        },
        BRow {
            model: n2_admit("ctl-p5-old", 5).old_p5(),
            expect_fail: &[P5],
            depth: 60,
            walks: Some(2_000_000),
            what: "the old property 5: no entry takes effect both on L after the base and on L'",
        },
        BRow {
            model: n2_admit("ctl-unlinked", 5).mutate(BMut::UnlinkedReissue),
            expect_fail: &[P5B],
            depth: 60,
            walks: Some(2_000_000),
            what: "a re-issue without its link to the original: the merge applies the entry twice",
        },
    ])
    .collect()
}
