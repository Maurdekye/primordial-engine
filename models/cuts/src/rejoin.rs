//! Part II of the L1 Branch slice: re-admission on L' (F3 design v5, "Re-admission (B becomes a voter only once it
//! keeps up)", as changed by ruling 2, "B plays at once, and votes later"). Gates nothing.
//!
//! Written from the design text alone, as an independent reading (not from pe-agree's code), and separate from the L
//! model in `branch.rs`: it starts after A has branched. A founded L' alone at q = 1 over voters; B, the slow member,
//! comes back:
//! 1. **Fetch.** B sends `RejoinRequest{line, donor, attempt, key}`. A serves a snapshot only for a request bound to
//!    (its current line, itself as donor, an attempt not older than one it has seen from that key), from a key in the
//!    roster at P that is still authorized ("eligibility and bans are checked before the snapshot is served"). Serving
//!    makes B a member that doesn't vote (ruling 2); q stays over voters, so A stays at q = 1. The admission is its
//!    own epoch change (row 4a's plan: a certified cut of its own, separate from the promotion).
//! 2. **Catch up.** B imports a snapshot only for its current line and attempt, then reports readiness bound to
//!    (line, attempt).
//! 3. **Promotion.** On a readiness for its current line and B's latest attempt it has seen, A writes the promotion:
//!    an epoch change, after a recheck that B's key is still authorized. B votes from E, in the new epoch.
//! 4. **Retries.** A failed fetch, or a B still slow after the dwell, starts attempt k + 1 on the same line, never a new
//!    line.
//!
//! The network delays, reorders, duplicates, replays and drops: a sent message stays deliverable for ever. In flight
//! from the start: B's old votes on L at epochs 1 and 2 (the numbers L' reaches at the admission and the promotion),
//! B's old request on L, a request of
//! B's addressed to another donor, and (in some rows) a request from a key X that isn't in the roster.
//!
//! **Two rejoins** (rows `-2`): once B is a voter it may fall behind again, and A branches again to L'' (a new line,
//! with fresh attempt numbers from 0), as in L1. B's L' messages stay in flight, so they reach A on L''.
//!
//! The model has no clock. "Keeps up for the dwell" is B's readiness; B may still fall behind after sending it (a new
//! attempt). A readiness can be outdated when it arrives, before A hears of the newer attempt. That race is inherent
//! to any message, so property "a stale request never serves or admits" is stated against what A has received, and the
//! harm of a stale line is checked on its own: B is promoted on a line only after importing that line.
//!
//! **Left out:** the design's "two branches meeting" (on HOLD in the design), and the jump to the present.

use std::collections::BTreeSet;
use std::fmt;

use stateright::{Model, Property};

/// Keys: A (the founder and donor), B (the returning member, in the roster at P), X (not in the roster).
pub const A: u8 = 0;
pub const B: u8 = 1;
pub const X: u8 = 2;
/// Line ids: L is 0; A's branches are 1 (L') and 2 (L'').
pub const L: u8 = 0;
/// A donor that isn't A: a request B addressed elsewhere, replayed to A.
pub const OTHER: u8 = 9;
/// The roster at P: A and B.
const ROSTER: u8 = 1 << A | 1 << B;
/// B's old L votes' epochs: L' reaches 1 at B's admission and 2 at its promotion.
const L_EPOCHS: [u8; 2] = [1, 2];

const fn bit(k: u8) -> u8 {
    1 << k
}

/// Controls: each drops one binding or check, and the checker must find a counterexample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RMut {
    /// A request and a readiness aren't bound to the attempt: a replayed one serves or promotes.
    NoAttemptBind,
    /// Not bound to the line and donor: a request or readiness from another line, or to another donor, counts.
    NoLineBind,
    /// No roster check: a key that wasn't a member at P is admitted.
    NoRoster,
    /// Authorization isn't rechecked at the promotion: a key revoked after its snapshot is promoted.
    NoRecheck,
    /// Authorization isn't checked at the serve: a revoked key is served, so it becomes a member who plays.
    NoServeCheck,
    /// Votes aren't bound to the line id: B's late L vote counts on L'.
    LateLVote,
    /// B votes from its import, and A counts members instead of voters.
    VoteFromImport,
    /// A failed fetch founds a new line instead of retrying on the same one.
    NewLineOnFail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Msg {
    Req { line: u8, donor: u8, attempt: u8, key: u8 },
    Snap { line: u8, attempt: u8, key: u8, epoch: u8 },
    Ready { line: u8, attempt: u8, key: u8 },
    Promoted { line: u8, key: u8, epoch: u8 },
    Vote { line: u8, epoch: u8, key: u8 },
}

/// B's own progress on its current line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Not yet asked on this line.
    Behind,
    /// Asked in attempt k, waiting for the snapshot.
    Asked,
    /// Imported attempt k's snapshot, catching up.
    Imported,
    /// Sent its readiness for attempt k.
    Ready,
    /// Promoted: votes from E.
    Voter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RAction {
    /// B sends its request for its current attempt.
    Ask,
    /// A failed fetch, or B still slow after the dwell: attempt k + 1 on the same line.
    Retry,
    /// B, imported, reports readiness.
    Ready,
    /// B, promoted, votes on its line.
    Vote,
    /// B votes before its promotion (control `VoteFromImport` only).
    EarlyVote,
    /// Governance revokes B's key.
    Revoke,
    /// B, a voter, falls behind again; A branches to a new line (L1).
    Branch,
    /// A message reaches its recipient (it stays in flight: duplicates and replays).
    Deliver(Msg),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RState {
    // A: its current line and that line's membership.
    pub line: u8,
    pub members: u8,
    pub voters: u8,
    pub epoch: u8,
    /// The latest attempt A has served (or bound) per key on its current line: the rule's state.
    pub seen: [Option<u8>; 3],
    pub authorized: u8,
    /// Votes counted on A's current line, by key.
    pub tally: u8,
    // B.
    pub bline: u8,
    pub k: u8,
    pub phase: Phase,
    /// The epoch B last learnt from A (its snapshot, then its promotion): the one it votes in.
    pub bepoch: u8,
    /// The line and attempt of the last snapshot B imported (kept across a retry: its state stays verified).
    pub imported: Option<(u8, u8)>,
    pub net: BTreeSet<Msg>,
    // Ground truth and history, for the properties (not visible to the rule).
    /// The latest attempt A has received per key on its current line, served or not.
    pub received: [Option<u8>; 3],
    /// Lines founded, and branches that were due (B a voter fell behind; the first, L -> L', is due).
    pub lines: u8,
    pub due: u8,
    pub revoked: bool,
    pub promotions: u8,
    pub bad: Bad,
}

/// What went wrong, recorded as it happens (each is a property's negation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Bad {
    pub vote_before_e: bool,
    pub stale: bool,
    pub unimported: bool,
    pub not_roster: bool,
    pub not_authorized: bool,
    pub l_vote: bool,
    pub new_line: bool,
}

#[derive(Clone)]
pub struct Rejoin {
    pub name: &'static str,
    pub mutation: Option<RMut>,
    /// Rejoins: 1 (L' only) or 2 (then L'').
    pub rejoins: u8,
    /// Attempts per line.
    pub attempts: u8,
    pub revoke: bool,
    pub stray: bool,
}

impl Rejoin {
    pub fn new(name: &'static str) -> Self {
        Rejoin { name, mutation: None, rejoins: 1, attempts: 2, revoke: false, stray: true }
    }
    pub fn mutate(mut self, m: RMut) -> Self {
        self.mutation = Some(m);
        self
    }
    pub fn rejoins(mut self, n: u8) -> Self {
        self.rejoins = n;
        self
    }
    pub fn revoke(mut self) -> Self {
        self.revoke = true;
        self
    }
    fn m(&self, x: RMut) -> bool {
        self.mutation == Some(x)
    }
    /// A founds a new line: L1's branch, with B a non-member that must rejoin.
    fn found(s: &mut RState) {
        s.lines += 1;
        s.line = s.lines;
        s.members = bit(A);
        s.voters = bit(A);
        s.epoch = 0;
        s.seen = [None; 3];
        s.received = [None; 3];
        s.tally = 0;
        s.bline = s.line;
        s.k = 0;
        s.phase = Phase::Behind;
        s.bepoch = 0;
    }
}

impl fmt::Debug for Rejoin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name)
    }
}

impl Model for Rejoin {
    type State = RState;
    type Action = RAction;

    fn init_states(&self) -> Vec<RState> {
        let mut net = BTreeSet::new();
        for epoch in L_EPOCHS {
            net.insert(Msg::Vote { line: L, epoch, key: B });
        }
        net.insert(Msg::Req { line: L, donor: A, attempt: 0, key: B });
        net.insert(Msg::Req { line: 1, donor: OTHER, attempt: 0, key: B });
        if self.stray {
            net.insert(Msg::Req { line: 1, donor: A, attempt: 0, key: X });
        }
        let mut s = RState {
            line: L,
            members: 0,
            voters: 0,
            epoch: 0,
            seen: [None; 3],
            authorized: bit(A) | bit(B) | bit(X),
            tally: 0,
            bline: L,
            k: 0,
            phase: Phase::Behind,
            bepoch: 0,
            imported: None,
            net,
            received: [None; 3],
            lines: 0,
            due: 1,
            revoked: false,
            promotions: 0,
            bad: Bad::default(),
        };
        Rejoin::found(&mut s);
        vec![s]
    }

    fn actions(&self, s: &RState, acts: &mut Vec<RAction>) {
        match s.phase {
            Phase::Behind => acts.push(RAction::Ask),
            Phase::Asked | Phase::Imported | Phase::Ready if s.k + 1 < self.attempts => acts.push(RAction::Retry),
            _ => {}
        }
        if s.phase == Phase::Imported {
            acts.push(RAction::Ready);
        }
        if s.phase == Phase::Voter {
            acts.push(RAction::Vote);
            if s.due < self.rejoins {
                acts.push(RAction::Branch);
            }
        }
        if self.m(RMut::VoteFromImport) && matches!(s.phase, Phase::Imported | Phase::Ready) {
            acts.push(RAction::EarlyVote);
        }
        if self.revoke && !s.revoked {
            acts.push(RAction::Revoke);
        }
        for m in &s.net {
            acts.push(RAction::Deliver(*m));
        }
    }

    fn next_state(&self, s0: &RState, a: RAction) -> Option<RState> {
        let mut s = s0.clone();
        match a {
            RAction::Ask => {
                s.net.insert(Msg::Req { line: s.bline, donor: A, attempt: s.k, key: B });
                s.phase = Phase::Asked;
            }
            RAction::Retry => {
                s.k += 1;
                s.phase = Phase::Asked;
                if self.m(RMut::NewLineOnFail) {
                    // The control: the failed fetch founds a new line, which no slow-member trigger asked for.
                    let imported = s.imported;
                    Rejoin::found(&mut s);
                    s.imported = imported;
                    s.phase = Phase::Asked;
                }
                s.net.insert(Msg::Req { line: s.bline, donor: A, attempt: s.k, key: B });
            }
            RAction::Ready => {
                s.net.insert(Msg::Ready { line: s.bline, attempt: s.k, key: B });
                s.phase = Phase::Ready;
            }
            RAction::Vote => {
                s.net.insert(Msg::Vote { line: s.bline, epoch: s.bepoch, key: B });
            }
            RAction::EarlyVote => {
                s.net.insert(Msg::Vote { line: s.bline, epoch: s.bepoch, key: B });
            }
            RAction::Revoke => {
                s.authorized &= !bit(B);
                s.revoked = true;
            }
            RAction::Branch => {
                s.due += 1;
                Rejoin::found(&mut s);
            }
            RAction::Deliver(m) => match m {
                Msg::Req { line, donor, attempt, key } => {
                    let k = key as usize;
                    if line == s.line && s.received[k].is_none_or(|r| attempt > r) {
                        s.received[k] = Some(attempt);
                    }
                    let line_ok = self.m(RMut::NoLineBind) || (line == s.line && donor == A);
                    let att_ok = self.m(RMut::NoAttemptBind) || s.seen[k].is_none_or(|v| attempt >= v);
                    let roster_ok = self.m(RMut::NoRoster) || ROSTER & bit(key) != 0;
                    let auth_ok = self.m(RMut::NoServeCheck) || s.authorized & bit(key) != 0;
                    if line_ok && att_ok && roster_ok && auth_ok {
                        if line != s.line || donor != A || s.received[k].is_some_and(|r| attempt < r) {
                            s.bad.stale = true;
                        }
                        if ROSTER & bit(key) == 0 {
                            s.bad.not_roster = true;
                        }
                        if s.authorized & bit(key) == 0 {
                            s.bad.not_authorized = true;
                        }
                        s.seen[k] = Some(if self.m(RMut::NoAttemptBind) { attempt } else { s.seen[k].map_or(attempt, |v| v.max(attempt)) });
                        if s.members & bit(key) == 0 {
                            // The admission: an epoch change at a cut A certifies alone (q = 1); B plays, doesn't vote.
                            s.members |= bit(key);
                            s.epoch += 1;
                        }
                        let snap = Msg::Snap { line: s.line, attempt, key, epoch: s.epoch };
                        s.net.insert(snap);
                    }
                }
                Msg::Snap { line, attempt, key, epoch } => {
                    if key == B && line == s.bline && attempt == s.k && s.phase == Phase::Asked {
                        s.phase = Phase::Imported;
                        s.bepoch = epoch;
                        s.imported = Some((line, attempt));
                    }
                }
                Msg::Ready { line, attempt, key } => {
                    let k = key as usize;
                    let line_ok = self.m(RMut::NoLineBind) || line == s.line;
                    let att_ok = self.m(RMut::NoAttemptBind) || s.seen[k] == Some(attempt);
                    let member = s.members & bit(key) != 0 && s.voters & bit(key) == 0;
                    let roster_ok = self.m(RMut::NoRoster) || ROSTER & bit(key) != 0;
                    let auth_ok = self.m(RMut::NoRecheck) || s.authorized & bit(key) != 0;
                    if line_ok && att_ok && member && roster_ok && auth_ok {
                        if line != s.line || s.received[k].is_some_and(|r| attempt < r) {
                            s.bad.stale = true;
                        }
                        if key == B && s.imported.is_none_or(|(l, _)| l != s.line) {
                            s.bad.unimported = true;
                        }
                        if ROSTER & bit(key) == 0 {
                            s.bad.not_roster = true;
                        }
                        if s.authorized & bit(key) == 0 {
                            s.bad.not_authorized = true;
                        }
                        // The promotion: an epoch change at a cut A certifies alone (q = 1); B votes from E.
                        s.voters |= bit(key);
                        s.epoch += 1;
                        s.promotions += 1;
                        let p = Msg::Promoted { line: s.line, key, epoch: s.epoch };
                        s.net.insert(p);
                    }
                }
                Msg::Promoted { line, key, epoch } => {
                    if key == B && line == s.bline && s.phase != Phase::Voter {
                        s.phase = Phase::Voter;
                        s.bepoch = epoch;
                    }
                }
                Msg::Vote { line, epoch, key } => {
                    let line_ok = self.m(RMut::LateLVote) || line == s.line;
                    let counts_as = if self.m(RMut::VoteFromImport) { s.members } else { s.voters };
                    if line_ok && epoch == s.epoch && counts_as & bit(key) != 0 && s.tally & bit(key) == 0 {
                        if s.voters & bit(key) == 0 {
                            s.bad.vote_before_e = true;
                        }
                        if line != s.line {
                            s.bad.l_vote = true;
                        }
                        s.tally |= bit(key);
                    }
                }
            },
        }
        if s.lines > s.due {
            s.bad.new_line = true;
        }
        if s == *s0 { None } else { Some(s) }
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::always(P7, |_, s: &RState| !s.bad.vote_before_e),
            Property::always(P8, |_, s: &RState| !s.bad.stale),
            Property::always(P8B, |_, s: &RState| !s.bad.unimported),
            Property::always(P9, |_, s: &RState| !s.bad.not_roster && !s.bad.not_authorized),
            Property::always(P10, |_, s: &RState| !s.bad.l_vote),
            Property::always(P11, |_, s: &RState| !s.bad.new_line),
            Property::sometimes("B is promoted", |_, s: &RState| s.voters & bit(B) != 0),
            Property::sometimes("B's vote counts on its line", |_, s: &RState| s.tally & bit(B) != 0),
            Property::sometimes("a retry is served", |_, s: &RState| s.seen[B as usize] == Some(1)),
            Property::sometimes("B is promoted on a second line", |m: &Rejoin, s: &RState| {
                m.rejoins < 2 || (s.line == 2 && s.voters & bit(B) != 0)
            }),
            Property::sometimes("B is revoked while a member", |m: &Rejoin, s: &RState| {
                !m.revoke || (s.revoked && s.members & bit(B) != 0)
            }),
        ]
    }
}

pub const P7: &str = "B votes on L' only from E";
pub const P8: &str = "a stale or replayed request never serves or admits";
pub const P8B: &str = "B is promoted on a line only after importing it";
pub const P9: &str = "only roster keys are admitted, and authorization is checked at the serve and the promotion";
pub const P10: &str = "no vote cast on L counts towards a quorum on L'";
pub const P11: &str = "a failed fetch never makes a new line";

pub struct RRow {
    pub model: Rejoin,
    pub expect_fail: &'static [&'static str],
    pub what: &'static str,
}

pub fn suite() -> Vec<RRow> {
    let r = Rejoin::new;
    vec![
        RRow { model: r("rj-1"), expect_fail: &[], what: "one rejoin on L', 2 attempts, stale and stray requests and B's old L vote in flight" },
        RRow { model: r("rj-2").rejoins(2), expect_fail: &[], what: "B rejoins L', falls behind again, and rejoins L'' (L' messages still in flight)" },
        RRow { model: r("rj-revoke").revoke(), expect_fail: &[], what: "one rejoin, governance may revoke B's key at any time" },
        RRow { model: r("ctl-noattempt").mutate(RMut::NoAttemptBind), expect_fail: &[P8], what: "requests and readiness not bound to the attempt" },
        RRow { model: r("ctl-noline").mutate(RMut::NoLineBind), expect_fail: &[P8], what: "requests and readiness not bound to the line and donor" },
        RRow { model: r("ctl-noline-2").rejoins(2).mutate(RMut::NoLineBind), expect_fail: &[P8B], what: "the same over two rejoins: B's L' readiness promotes it on L'' before it imports L''" },
        RRow { model: r("ctl-noroster").mutate(RMut::NoRoster), expect_fail: &[P9], what: "no roster check: X, not a member at P, is admitted" },
        RRow { model: r("ctl-norecheck").revoke().mutate(RMut::NoRecheck), expect_fail: &[P9], what: "no authorization recheck at the promotion" },
        RRow { model: r("ctl-noservecheck").revoke().mutate(RMut::NoServeCheck), expect_fail: &[P9], what: "no authorization check at the serve: a revoked key is served and plays" },
        RRow { model: r("ctl-lvote").mutate(RMut::LateLVote), expect_fail: &[P10], what: "votes not bound to the line id: B's late L vote counts on L'" },
        RRow { model: r("ctl-fromimport").mutate(RMut::VoteFromImport), expect_fail: &[P7], what: "B votes from its import, and A counts members, not voters" },
        RRow { model: r("ctl-newline").mutate(RMut::NewLineOnFail), expect_fail: &[P11], what: "a failed fetch founds a new line" },
    ]
}
