//! (M2 F6) A desync, and what follows it (divergence.md 3-5; design note "frame signatures replace the vote", 4.3, the
//! user's ruling U1 (a)).
//!
//! Detection is pe-agree's: two members whose signatures at a frame carry one set digest and two roots are desynced
//! from there ([`PairState::Desynced`]), until a later frame matches with equal roots. pe-diverge reads the pair states
//! each tick ([`Diverge::on_pairs`]); a pair this machine is in, with a present member, opens an episode, which lasts
//! until it has none. Each machine decides only for itself, so no machine imposes a world on another:
//!
//! 1. **Check myself, always** (rung 1): re-run my history from my newest kept state at or below the last frame in
//!    step ([`pe_seams::Replica::recheck`]). If its swap changed my state, a passing fault: the corrected roots are
//!    signed again, and the pairs come back in step.
//! 2. **The odd one out** (rung 2): nobody is in step with me, and exactly one group of two or more members, every pair
//!    of them in step with each other, is the largest. I take a world from it ([`Action::TakeWorld`]: pe-app's history
//!    fetch of a signed image, at or above the desync's frame), with no prompt.
//! 3. **Otherwise** my self-check runs once, alone or with a group that isn't the single largest. It fails on a failed
//!    physics self-test, a late action I know I couldn't apply, or a history I gave up; then I take a world. If it
//!    passes, the episode stands, and a player here may take another's world ([`Diverge::take_world`]). In the single largest group I stand
//!    too: the others take, or their players choose.
//!
//! A script this machine couldn't build, or never got, is the build-asymmetry case at any n: a taken world would still
//! activate it, so none is taken, and the notice names it (@coordinator-opus's ruling, 2026-12-10).
//!
//! A standing episode decides again whenever what it would decide changes (a script arrives, a late action turns out
//! unapplied, the groups change), and a failed take is retried after `t_settle`, doubling (@fable-reviewer's review).
//!
//! Health reads `Repairing` only while a rung runs (a recheck, its settling, a world being taken); a standing desync
//! is shown by the pair states, and this machine's settled reads go on (@coordinator-opus's ruling (a), 2026-12-10).

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::{
    DivergeEvent, EntrySource, Frame, FrameClock, Hash, HostTime, MemberKey, PairState, PairView, Replica, Rung,
};

use crate::bundle::FaultBundle;
use crate::ladder::{Action, Diverge};

/// A pair this machine is in, desynced (note 4.1): from `since`, with my root and the peer's there, and the last frame
/// the two were in step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Desync {
    pub since: Frame,
    pub last_in_step: Option<Frame>,
    pub mine: Hash,
    pub theirs: Hash,
}

/// Why an episode stands, with nothing running (step 3, or after a failed take).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Nobody is in step with me, and no single largest group (one against one): my self-check passed, so a player here
    /// may take another's world.
    Choice,
    /// In step with others, but my group isn't the single largest (tied, or smaller): my self-check passed, so a player
    /// here may take another group's world.
    Tied,
    /// My group is the single largest, and every member I differ from is alone: their machines take a world.
    Majority,
    /// My group is the single largest, against another group of two or more: their players may take ours.
    Larger,
    /// A script module the world activates that this machine couldn't build (`failed`) or never got: the
    /// build-asymmetry case. Its name is pe-app's (it holds the world).
    Module { module: Hash, failed: bool },
    /// A world was taken and this machine is still desynced, or the take failed: retried after `t_settle`, doubling.
    TakeFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Step 1 is due.
    Check,
    /// The recheck from `from` runs.
    Checking {
        asked: HostTime,
        from: Frame,
    },
    /// A rung changed my state (`rung` 1, a recheck; 2, a world taken): the pairs have until `until` to compare in
    /// step again.
    Settling {
        until: HostTime,
        rung: u8,
    },
    /// Steps 2 and 3 are to be chosen.
    Decide,
    /// The self-check's physics self-test runs (the driver's): failing, a world is taken from `donors`; passing, the
    /// episode stands as `pass`.
    SelfTest {
        asked: HostTime,
        donors: Vec<MemberKey>,
        pass: Standing,
    },
    /// A world is being taken from the first of `from` that serves one (the driver's history fetch).
    Taking {
        from: Vec<MemberKey>,
        asked: HostTime,
    },
    Standing(Standing),
}

/// A desync episode: from this machine's first desynced pair until it has none.
pub(crate) struct Episode {
    /// The lowest `since` of its pairs.
    pub(crate) since: Frame,
    opened: HostTime,
    pub(crate) pairs: BTreeMap<MemberKey, Desync>,
    pub(crate) step: Step,
    /// The recheck found no kept state: an image older than the desync's frame is a base for step 1 (fable).
    not_kept: bool,
    /// The rung whose change is settling or settled, if any: the cure counted when the episode ends in step.
    cure: Option<u8>,
    bundled: bool,
    /// The peers and the first pair as the episode's first bundle named them, and the members a world was asked of:
    /// a rung-2 cure's bundle names them too.
    named: Option<(Vec<MemberKey>, Desync)>,
    took_from: Vec<MemberKey>,
    /// (The bundle-only diff) What the replica found of my state at the world taken's frame, when it answered
    /// `Leaves` or `SetsDiffer`; `None` while unknown.
    pub(crate) differing: Option<pe_seams::DiffAt>,
    /// Every pair this machine has compared, as last read: the groups of step 2 are found in it.
    view: Vec<PairView>,
    /// The self-check's outcome once it ran (passed), at most once an episode.
    self_check: Option<bool>,
    /// When a decision first waited on a member whose pair with me isn't decided yet (a signature in flight).
    waiting: Option<HostTime>,
    /// A failed take's retries so far, and when the next is due.
    retries: u32,
    retry_at: Option<HostTime>,
    /// When a standing episode last worked out what it would decide now.
    assessed_at: Option<HostTime>,
    /// Peers whose ask for my world I refused because I was taking one myself (they were taking mine), until the
    /// episode decides again after that take.
    pub(crate) refused_takers: BTreeSet<MemberKey>,
    /// Why the world under way (or last) was taken: an automatic take is checked against each new view and dropped
    /// once its reason is gone (the full review's recovery finding 3).
    take_why: Option<TakeWhy>,
    /// The take under way was handed to the driver, and its reason has since gone ([`Diverge::take_wanted`]).
    stale_take: bool,
}

/// Why a world is taken ([`Diverge::take`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TakeWhy {
    /// Step 2: I'm the odd one out, against this single largest group (its members, sorted).
    OddOneOut(Vec<MemberKey>),
    /// My self-check failed (step 3): a fault this machine found in itself, whoever is in step with it.
    SelfCheck,
    /// A late action this machine knows it couldn't apply, or a history it gave up.
    Unapplied,
    /// A player's choice ([`Diverge::take_world`]): never dropped here.
    Player,
}

/// How often a standing episode works out what it would decide now.
const ASSESS_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Step 2 or 3, as the pair states stand.
enum Verdict {
    /// Nobody is in step with me, and this group is the single largest of two or more: its members, those I'm desynced
    /// with first.
    OddOneOut(Vec<MemberKey>),
    /// Nobody is in step with me, and no single largest group: the self-check, then a take from these on a failure.
    Alone(Vec<MemberKey>),
    /// In step with someone, but my group isn't the single largest: the self-check, then a take from these on a
    /// failure.
    Tied(Vec<MemberKey>),
    /// My group is the single largest; every other member alone.
    Majority,
    /// My group is the single largest; another group of two or more.
    Larger,
}

impl Diverge {
    /// Each tick (pe-app's step 5): every pair of members this machine has compared by frame signatures (pe-agree's
    /// `pair_states()`). Opens, updates and ends the desync episode; nothing runs here ([`Diverge::tick`] runs it).
    pub fn on_pairs(&mut self, pairs: &[PairView], now: HostTime) {
        let me = self.me;
        let mut mine: BTreeMap<MemberKey, Desync> = BTreeMap::new();
        let mut in_step: BTreeSet<MemberKey> = BTreeSet::new();
        for p in pairs {
            let (other, i) = match (p.a == me, p.b == me) {
                (true, _) => (p.b, 0),
                (_, true) => (p.a, 1),
                _ => continue,
            };
            if !self.members.contains(&other) {
                continue;
            }
            match p.state {
                PairState::Desynced { since, roots, last_in_step } => {
                    mine.insert(other, Desync { since, last_in_step, mine: roots[i], theirs: roots[1 - i] });
                }
                PairState::InStep { .. } => {
                    in_step.insert(other);
                }
                _ => {}
            }
        }
        if self.episode.is_none() {
            let Some(since) = mine.values().map(|d| d.since).min() else { return };
            self.counters.episodes += 1;
            self.episode = Some(Episode {
                since,
                opened: now,
                pairs: BTreeMap::new(),
                step: Step::Check,
                not_kept: false,
                cure: None,
                bundled: false,
                named: None,
                took_from: Vec::new(),
                differing: None,
                view: Vec::new(),
                self_check: None,
                waiting: None,
                retries: 0,
                retry_at: None,
                assessed_at: None,
                refused_takers: BTreeSet::new(),
                take_why: None,
                stale_take: false,
            });
        }
        let ep = self.episode.as_mut().expect("opened above");
        ep.view = pairs.to_vec();
        // A pair leaves the episode once it compares in step again, or its peer leaves the present set. One that only
        // starts again (`Unknown`, after a re-base: a world taken resets this member's pairs) or catches up stays until
        // it compares.
        let members = &self.members;
        let gone: Vec<MemberKey> = (ep.pairs.keys())
            .filter(|k| !mine.contains_key(*k) && (in_step.contains(*k) || !members.contains(*k)))
            .copied()
            .collect();
        let mut back_in_step = false;
        for k in gone {
            let d = ep.pairs.remove(&k).expect("listed above");
            back_in_step |= in_step.contains(&k);
            self.counters.desyncs_ended += 1;
            self.events.push(DivergeEvent::DesyncEnded { peer: k, at: d.since });
        }
        for (k, d) in mine {
            if ep.pairs.get(&k).map(|q| q.since) != Some(d.since) {
                self.counters.desyncs += 1;
                self.events.push(DivergeEvent::Desynced { peer: k, at: d.since, mine: d.mine, theirs: d.theirs });
            }
            ep.pairs.insert(k, d);
        }
        if let Some(since) = ep.pairs.values().map(|d| d.since).min() {
            ep.since = ep.since.min(since);
            self.recheck_take();
        } else {
            self.end_episode(back_in_step, now);
        }
    }

    /// (The full review's recovery finding 3) pe-app runs the tick, which may decide on the view read last tick, before
    /// it hands over this tick's pairs. So an automatic take decided this tick is checked against the new view here,
    /// before the driver drains it: one whose reason is gone is dropped and the episode decides again next tick. One the
    /// driver already holds is marked stale ([`Diverge::take_wanted`]): pe-app drops it ([`Diverge::withdraw_take`])
    /// unless it has accepted an image.
    fn recheck_take(&mut self) {
        let Some(ep) = self.episode.as_ref() else { return };
        let Step::Taking { .. } = ep.step else { return };
        let holds = match &ep.take_why {
            None | Some(TakeWhy::Player | TakeWhy::SelfCheck) => true,
            Some(TakeWhy::Unapplied) => self.knows_a_lack(),
            Some(TakeWhy::OddOneOut(group)) => match self.verdict() {
                Verdict::OddOneOut(mut g) => {
                    g.sort();
                    g == *group
                }
                _ => false,
            },
        };
        // Still queued: dropped. Already handed over: stale until its reason holds again.
        let stale = !holds && !self.drop_queued_take("its group's pairs changed before it went");
        if let Some(ep) = self.episode.as_mut() {
            ep.stale_take = stale;
        }
    }

    /// An automatic take still queued for the driver (not drained yet) is withdrawn: its action, its count and its
    /// rung-2 start are taken back, and an episode still under way decides again. Returns whether one was queued.
    fn drop_queued_take(&mut self, why: &str) -> bool {
        let before = self.actions.len();
        self.actions.retain(|a| !matches!(a, Action::TakeWorld { .. }));
        if self.actions.len() == before {
            return false;
        }
        self.counters.takes -= 1;
        self.counters.takes_withdrawn += 1;
        self.events.retain(|e| !matches!(e, DivergeEvent::RungStarted { rung: Rung(2), .. }));
        let at = match self.episode.as_mut() {
            Some(ep) => {
                ep.step = Step::Decide;
                ep.took_from.clear();
                ep.take_why = None;
                ep.stale_take = false;
                Some(ep.since.0)
            }
            None => None,
        };
        let at = at.map_or(String::new(), |f| format!("desync at frame {f}: "));
        self.notes.push(format!("{at}the world about to be taken wasn't asked for: {why}"));
        true
    }

    /// The episode under way has no desynced pair left: a cure is counted if a rung's change settled and a pair came
    /// back in step (not if its peers only left).
    fn end_episode(&mut self, back_in_step: bool, now: HostTime) {
        let Some(ep) = self.episode.take() else { return };
        self.counters.episodes_ended += 1;
        // In step with a member at a frame past the hole: nothing of it is missing any more. If my peers only left, my
        // world still lacks it.
        if back_in_step {
            self.given_up = None;
        }
        // An automatic take decided this tick on the view read last tick is no longer wanted (recovery finding 3); a
        // player's choice goes as pressed.
        if matches!(ep.step, Step::Taking { .. }) && ep.take_why.as_ref().is_some_and(|w| *w != TakeWhy::Player) {
            self.drop_queued_take("every pair compares in step again");
        }
        if let Some(rung) = ep.cure.filter(|_| back_in_step) {
            let taken = u64::try_from(now.0.saturating_sub(ep.opened.0)).unwrap_or(0);
            self.counters.cured_by_rung[usize::from(rung - 1)] += 1;
            self.counters.repair_latency_nanos.push(taken);
            self.events.push(DivergeEvent::Repaired { at: ep.since, rung: Rung(rung) });
            // Every repair past rung 1 writes its bundle (divergence.md 6).
            if rung == 2
                && let Some((peers, first)) = ep.named
            {
                self.bundle(FaultBundle {
                    line: self.line.unwrap_or_default(),
                    at: ep.since,
                    peers,
                    my_root: first.mine,
                    their_root: first.theirs,
                    last_in_step: first.last_in_step,
                    rung: 2,
                    sources: ep.took_from,
                    nanos_taken: taken,
                    diff_kind: match &ep.differing {
                        Some(pe_seams::DiffAt::Leaves(_)) => crate::DiffKind::Named,
                        Some(pe_seams::DiffAt::SetsDiffer) => crate::DiffKind::SetsDiffer,
                        _ => crate::DiffKind::Unknown,
                    },
                    differing: match ep.differing {
                        Some(pe_seams::DiffAt::Leaves(leaves)) => leaves,
                        _ => Vec::new(),
                    },
                    ..FaultBundle::default()
                });
            }
        }
    }

    /// Advance the episode's step, from `tick`.
    pub(crate) fn step_episode(
        &mut self,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let _ = clock;
        let Some(ep) = self.episode.as_mut() else { return };
        let at = ep.since;
        match ep.step.clone() {
            Step::Check => {
                // From the newest kept state at or below the last frame in step (j): below it my state matched theirs.
                let from = ep.pairs.values().map(|d| d.last_in_step.unwrap_or(d.since)).min().unwrap_or(at);
                match replica.recheck(from, source) {
                    Ok(()) => {
                        ep.step = Step::Checking { asked: now, from };
                        self.counters.rechecks += 1;
                        self.events.push(DivergeEvent::RungStarted { at, rung: Rung(1) });
                    }
                    Err(_) => {
                        ep.not_kept = true;
                        ep.step = Step::Decide;
                        self.fail(1, at, "no kept state at or below the last frame in step");
                        self.decide(replica, now);
                    }
                }
            }
            Step::Checking { asked, from } => {
                let done = replica.rerun_status().recheck.filter(|r| r.from == from && r.done);
                match done {
                    Some(r) if r.changed => {
                        ep.step = Step::Settling { until: now.plus(self.cfg.t_settle), rung: 1 };
                        ep.cure = Some(1);
                        self.counters.rechecks_changed += 1;
                        self.notes.push(format!(
                            "desync at frame {}: the recheck from frame {} changed this machine's state; its corrected \
                             signatures go out",
                            at.0, from.0
                        ));
                        self.drop_asks_above(from);
                    }
                    Some(r) => {
                        ep.step = Step::Decide;
                        let why = if r.failed {
                            "the recheck ended without a swap"
                        } else {
                            "the re-run from my kept state gives the same state"
                        };
                        self.fail(1, at, why);
                        self.decide(replica, now);
                    }
                    None if now > asked.plus(self.cfg.t_recheck) => {
                        ep.step = Step::Decide;
                        self.fail(1, at, "the recheck didn't end in time");
                        self.decide(replica, now);
                    }
                    None => {}
                }
            }
            Step::Settling { until, rung } if now > until => {
                ep.cure = None;
                let me = self.me;
                let with_donor = ep.took_from.iter().any(|k| {
                    let (a, b) = if me < *k { (me, *k) } else { (*k, me) };
                    ep.view.iter().any(|p| p.a == a && p.b == b && matches!(p.state, PairState::InStep { .. }))
                });
                if rung == 1 {
                    ep.step = Step::Decide;
                    self.fail(1, at, "still desynced after the recheck's swap");
                    self.decide(replica, now);
                } else if with_donor {
                    // The world taken went in (in step with the member it came from), but others still differ (a
                    // three-way split): the rest is decided again, not counted a failed take (@fable-reviewer).
                    ep.step = Step::Decide;
                    ep.refused_takers.clear();
                    self.decide(replica, now);
                } else {
                    self.take_failed("still desynced after the world taken", now);
                }
            }
            Step::Decide => self.decide(replica, now),
            // The driver didn't run the self-test: it counts as passed.
            Step::SelfTest { asked, .. } if now > asked.plus(self.cfg.t_recheck) => self.self_test_done(false, now),
            // The driver's history fetch never answered: a failed take.
            Step::Taking { asked, .. } if now > asked.plus(self.cfg.t_take) => {
                self.take_failed("the world taken didn't come in time", now);
            }
            Step::Standing(Standing::TakeFailed) => {
                if ep.retry_at.is_some_and(|t| now >= t) {
                    ep.retry_at = None;
                    ep.refused_takers.clear();
                    ep.step = Step::Decide;
                    self.counters.take_retries += 1;
                    self.decide(replica, now);
                }
            }
            // A standing episode decides again once what it would decide differs from why it stands (fable's item 1),
            // looked at once a second: the grouping is quadratic in the members (fable's note on its cost).
            Step::Standing(why) => {
                if ep.assessed_at.is_some_and(|t| now < t.plus(ASSESS_EVERY)) {
                    return;
                }
                ep.assessed_at = Some(now);
                if self.would_stand(replica).as_ref() != Some(&why) {
                    if let Some(ep) = self.episode.as_mut() {
                        ep.step = Step::Decide;
                    }
                    self.decide(replica, now);
                }
            }
            Step::Settling { .. } | Step::SelfTest { .. } | Step::Taking { .. } => {}
        }
    }

    /// A script the world names that this machine lacks, and whether its build failed here (else it never came).
    fn lacking(&self, replica: &dyn Replica) -> Option<(Hash, bool)> {
        (replica.module_sources().into_iter())
            .map(|(m, _)| m)
            .find(|m| self.build_failed.contains(m) || replica.module(m).is_none())
            .map(|m| (m, self.build_failed.contains(&m)))
    }

    /// Why the episode would stand if it decided now, or `None` if it would act (take a world, run the self-check).
    fn would_stand(&self, replica: &dyn Replica) -> Option<Standing> {
        if let Some((module, failed)) = self.lacking(replica) {
            return Some(Standing::Module { module, failed });
        }
        if self.knows_a_lack() {
            return None;
        }
        let passed = self.episode.as_ref().and_then(|ep| ep.self_check) == Some(true);
        match self.verdict() {
            Verdict::OddOneOut(_) => None,
            Verdict::Alone(_) => passed.then_some(Standing::Choice),
            Verdict::Tied(_) => passed.then_some(Standing::Tied),
            Verdict::Majority => Some(Standing::Majority),
            Verdict::Larger => Some(Standing::Larger),
        }
    }

    /// Steps 2 and 3: the bundle once, then take a world, run the self-check, or stand.
    fn decide(&mut self, replica: &mut dyn Replica, now: HostTime) {
        let line = self.line.unwrap_or_default();
        let Some(ep) = self.episode.as_mut() else { return };
        if !ep.bundled {
            ep.bundled = true;
            let first = ep.pairs.values().next().copied();
            ep.named = first.map(|d| (ep.pairs.keys().copied().collect(), d));
            let b = FaultBundle {
                line,
                at: ep.since,
                peers: ep.pairs.keys().copied().collect(),
                my_root: first.map_or(Hash::ZERO, |d| d.mine),
                their_root: first.map_or(Hash::ZERO, |d| d.theirs),
                last_in_step: first.and_then(|d| d.last_in_step),
                ..FaultBundle::default()
            };
            self.bundle(b);
        }
        // A script this machine couldn't build, or never got: a taken world would still activate it.
        if let Some((module, failed)) = self.lacking(replica) {
            return self.stand(Standing::Module { module, failed });
        }
        // A late action this machine knows it couldn't apply fails its self-check at once, whoever is in step with it
        // (@coordinator-opus's rulings, 2026-12-10): the world of a member desynced with it holds the action. Its own
        // images are refused meanwhile (`on_image_ask`), so a group that can't apply it imports nobody's. The same for a
        // history it gave up: it knows what is wrong, so there is nothing for its player to choose. Two that lack the
        // same can be desynced with each other, so whoever else isn't in step with this machine is asked after them.
        if self.knows_a_lack() {
            if let Some(ep) = self.episode.as_mut().filter(|ep| ep.self_check.is_none()) {
                ep.self_check = Some(false);
                self.counters.self_checks += 1;
                self.counters.self_checks_failed += 1;
            }
            let mut from = self.desynced_peers();
            from.extend(self.others_who_may_be_whole());
            return self.take(from, TakeWhy::Unapplied, now);
        }
        let check = self.episode.as_ref().and_then(|ep| ep.self_check);
        match self.verdict() {
            Verdict::OddOneOut(donors) => {
                // Not while a present member's pair with me is undecided (its signature in flight): it may be in step
                // with me. At most `t_pairs`, then as the pairs stand (fable's item 4).
                if self.undecided() {
                    let ep = self.episode.as_mut().expect("deciding");
                    let since = *ep.waiting.get_or_insert(now);
                    if now < since.plus(self.cfg.t_pairs) {
                        ep.step = Step::Decide;
                        return;
                    }
                }
                let mut group = donors.clone();
                group.sort();
                self.take(donors, TakeWhy::OddOneOut(group), now)
            }
            Verdict::Majority => self.stand(Standing::Majority),
            Verdict::Larger => self.stand(Standing::Larger),
            Verdict::Alone(donors) | Verdict::Tied(donors) if check == Some(false) => {
                self.take(donors, TakeWhy::SelfCheck, now)
            }
            Verdict::Alone(_) if check == Some(true) => self.stand(Standing::Choice),
            Verdict::Tied(_) if check == Some(true) => self.stand(Standing::Tied),
            Verdict::Alone(donors) => self.self_test(donors, Standing::Choice, now),
            Verdict::Tied(donors) => self.self_test(donors, Standing::Tied, now),
        }
    }

    fn self_test(&mut self, donors: Vec<MemberKey>, pass: Standing, now: HostTime) {
        self.counters.self_checks += 1;
        let Some(ep) = self.episode.as_mut() else { return };
        let at = ep.since;
        ep.step = Step::SelfTest { asked: now, donors, pass };
        self.actions.push(Action::RunSelfTest { at });
    }

    /// Whether a present member's pair with me is none of desynced, in step at or above the latest `since`, or catching
    /// up: its newest signature hasn't come yet.
    fn undecided(&self) -> bool {
        let Some(ep) = self.episode.as_ref() else { return false };
        let low = ep.pairs.values().map(|d| d.since).max().unwrap_or(ep.since);
        let me = self.me;
        self.members.iter().filter(|o| **o != me).any(|o| {
            let (a, b) = if me < *o { (me, *o) } else { (*o, me) };
            let state = ep.view.iter().find(|p| p.a == a && p.b == b).map(|p| p.state);
            !matches!(state, Some(PairState::Desynced { .. } | PairState::CatchingUp { .. }))
                && !matches!(state, Some(PairState::InStep { at }) if at >= low)
        })
    }

    /// The present members grouped by being in step with each other at or above the latest `since` of my pairs: in a
    /// group every pair is in step directly, at a frame of its own (the user's pairwise rule; the full review's
    /// recovery finding 2: A in step with B and B with C is no group of three). The groups are the largest such sets
    /// (maximal cliques), so a member may be in more than one. My group first (the largest I'm in), then the others
    /// not holding me, largest first. A member whose pairs are catching up is in a group of its own.
    fn grouped(&self) -> Vec<Vec<MemberKey>> {
        let Some(ep) = self.episode.as_ref() else { return Vec::new() };
        let low = ep.pairs.values().map(|d| d.since).max().unwrap_or(ep.since);
        let mut all: Vec<MemberKey> = vec![self.me];
        all.extend(self.members.iter().copied().filter(|k| *k != self.me));
        in_step_groups(&all, &ep.view, low)
    }

    /// Step 2's groups (@fable-reviewer's rule, adopted by @coordinator-opus, with fable's split of the case where
    /// someone is in step with me).
    fn verdict(&self) -> Verdict {
        let Some(ep) = self.episode.as_ref() else { return Verdict::Alone(Vec::new()) };
        let groups = self.grouped();
        let Some((mine, others)) = groups.split_first() else { return Verdict::Alone(Vec::new()) };
        let size_of = |k: &MemberKey| others.iter().filter(|g| g.contains(k)).map(Vec::len).max().unwrap_or(0);
        // Those I'm desynced with, the largest group's first: a failed self-check's donors.
        let mut donors: Vec<MemberKey> = ep.pairs.keys().copied().collect();
        donors.sort_by_key(|k| (std::cmp::Reverse(size_of(k)), *k));
        let largest_other = others.iter().map(Vec::len).max().unwrap_or(0);
        if mine.len() == 1 {
            let mut top = others.iter().filter(|g| g.len() == largest_other);
            return match (top.next(), top.next()) {
                (Some(g), None) if largest_other >= 2 => {
                    let mut g = g.clone();
                    g.sort_by_key(|k| (!ep.pairs.contains_key(k), *k));
                    Verdict::OddOneOut(g)
                }
                _ => Verdict::Alone(donors),
            };
        }
        if mine.len() > largest_other {
            if largest_other <= 1 { Verdict::Majority } else { Verdict::Larger }
        } else {
            Verdict::Tied(donors)
        }
    }

    fn desynced_peers(&self) -> Vec<MemberKey> {
        self.episode.as_ref().map(|ep| ep.pairs.keys().copied().collect()).unwrap_or_default()
    }

    /// The present members with a world of their own that are neither desynced with me nor in step at or above the latest
    /// `since`: while my world lacks an action, my pair with a member whose world is whole only reads catching up.
    fn others_who_may_be_whole(&self) -> Vec<MemberKey> {
        let Some(ep) = self.episode.as_ref() else { return Vec::new() };
        let low = ep.pairs.values().map(|d| d.since).max().unwrap_or(ep.since);
        let me = self.me;
        let in_step = |o: MemberKey| {
            let of_two = ep.view.iter().find(|p| (p.a, p.b) == (me.min(o), me.max(o))).map(|p| p.state);
            matches!(of_two, Some(PairState::InStep { at }) if at >= low)
        };
        let others = self.members.iter().copied().filter(|o| *o != me && !self.joining.contains(o));
        others.filter(|o| !ep.pairs.contains_key(o) && !in_step(*o)).collect()
    }

    /// Take a world from the first of `from` that serves one (step 2, step 3 after a failed self-check, or a player's
    /// choice): at or above the desync's frame, unless step 1 found no kept state (an older image is then a base).
    fn take(&mut self, from: Vec<MemberKey>, why: TakeWhy, now: HostTime) {
        let Some(ep) = self.episode.as_mut() else { return };
        let at = ep.since;
        let at_least = (!ep.not_kept).then_some(at);
        ep.step = Step::Taking { from: from.clone(), asked: now };
        ep.take_why = Some(why);
        ep.stale_take = false;
        ep.took_from = from.clone();
        ep.differing = None;
        ep.cure = None;
        ep.waiting = None;
        ep.refused_takers.clear();
        self.counters.takes += 1;
        self.events.push(DivergeEvent::RungStarted { at, rung: Rung(2) });
        self.actions.push(Action::TakeWorld { from, at_least });
    }

    /// A take failed (no member's world came, or I'm still desynced after it): it stands, and decides again after
    /// `t_settle`, doubling up to 8 times that, with a jitter from my key so two members taking from each other at once
    /// (each refusing the other's ask while it takes) don't retry in step (fable's items 1 and 5).
    fn take_failed(&mut self, why: &str, now: HostTime) {
        let Some(ep) = self.episode.as_mut() else { return };
        let at = ep.since;
        let backoff = self.cfg.t_settle * (1u32 << ep.retries.min(3));
        // Another byte of my key each retry: two members sharing one byte don't share the next (fable's nit).
        let jitter = self.cfg.t_settle * u32::from(self.me.0[ep.retries as usize % 32] % 16) / 16;
        ep.retries += 1;
        ep.retry_at = Some(now.plus(backoff + jitter));
        self.counters.takes_failed += 1;
        self.fail(2, at, why);
        self.stand(Standing::TakeFailed);
    }

    fn stand(&mut self, why: Standing) {
        let Some(ep) = self.episode.as_mut() else { return };
        if ep.step == Step::Standing(why.clone()) {
            return;
        }
        ep.step = Step::Standing(why.clone());
        self.counters.standing += 1;
        let peers: Vec<String> = ep.pairs.keys().map(short_key).collect();
        let (at, peers) = (ep.since.0, peers.join(", "));
        self.notes.push(match why {
            Standing::Choice => format!(
                "desync at frame {at}: out of step with {peers}, and this machine's self-check passed; a player may \
                 take the other's world"
            ),
            Standing::Tied => format!(
                "desync at frame {at}: out of step with {peers}; no group is the largest, and this machine's \
                 self-check passed; a player may take another group's world"
            ),
            Standing::Majority => {
                format!(
                    "desync at frame {at}: out of step with {peers}, who are each alone; their machines take a \
                     world"
                )
            }
            Standing::Larger => format!(
                "desync at frame {at}: out of step with {peers}, a smaller group; their players may take this world"
            ),
            Standing::Module { module, failed } => format!(
                "desync at frame {at}: out of step with {peers}; {} here, so no world is taken",
                if failed {
                    format!("this machine couldn't build script {}", short(&module))
                } else {
                    format!("script {} hasn't arrived", short(&module))
                }
            ),
            Standing::TakeFailed => {
                format!("desync at frame {at}: out of step with {peers}, and the world taken didn't bring it in step")
            }
        });
    }

    /// The self-check's physics self-test ran ([`Action::RunSelfTest`]): `failed` takes a world (step 3); passed, the
    /// episode stands until a player chooses.
    pub fn self_test_done(&mut self, failed: bool, now: HostTime) {
        let Some(ep) = self.episode.as_mut() else { return };
        let Step::SelfTest { donors, pass, .. } = ep.step.clone() else { return };
        ep.self_check = Some(!failed);
        if failed {
            self.counters.self_checks_failed += 1;
            self.take(donors, TakeWhy::SelfCheck, now);
        } else {
            self.stand(pass);
        }
    }

    /// A player chose to take `peer`'s world (step 3's choice): only a peer this machine is desynced with, while the
    /// episode stands with the choice open (`Choice`, `Tied`, or after a failed take), never for a script this machine
    /// can't run nor in the single largest group. Returns whether it was started.
    pub fn take_world(&mut self, peer: MemberKey, now: HostTime) -> bool {
        let ok = self.episode.as_ref().is_some_and(|ep| {
            ep.pairs.contains_key(&peer)
                && matches!(ep.step, Step::Standing(Standing::Choice | Standing::Tied | Standing::TakeFailed))
        });
        if ok {
            self.take(vec![peer], TakeWhy::Player, now);
        }
        ok
    }

    /// The driver's history fetch for [`Action::TakeWorld`] ended: with `from`'s world, once its re-run swapped in, or
    /// with none, every holder having failed. Taken, the pairs have `t_settle` to compare in step.
    pub fn world_taken(&mut self, from: Option<MemberKey>, now: HostTime) {
        let Some(ep) = self.episode.as_mut() else { return };
        if !matches!(ep.step, Step::Taking { .. }) {
            return;
        }
        if let Some(from) = from {
            ep.took_from = vec![from];
            ep.step = Step::Settling { until: now.plus(self.cfg.t_settle), rung: 2 };
            ep.cure = Some(2);
            self.given_up = None;
        } else {
            self.take_failed("no member's world could be taken", now);
        }
    }

    /// The driver gave up this machine's history from `low` for good: no member had it to give
    /// (`Agreement::give_up_hole`). The world here lacks actions from there, so a desync's self-check fails and a world is
    /// taken at once, whoever is in step with whom.
    pub fn history_given_up(&mut self, low: Frame) {
        self.given_up = Some(self.given_up.map_or(low, |f| f.min(low)));
    }

    /// The driver made this machine's world whole without what it lacked (`Replica::start_over`): it can be served again,
    /// from this tick on. A world being taken isn't wanted any more, the driver has dropped its fetch, and the pairs compare
    /// anew, as after a world taken. No rung cured anything, so none is counted.
    pub fn started_over(&mut self, now: HostTime) {
        (self.given_up, self.unapplied, self.unservable) = (None, None, None);
        self.drop_queued_take("this machine's world was made whole without what it lacked");
        if let Some(ep) = self.episode.as_mut() {
            ep.step = Step::Settling { until: now.plus(self.cfg.t_settle), rung: 2 };
            (ep.cure, ep.take_why, ep.retry_at, ep.stale_take) = (None, None, None, false);
            ep.took_from.clear();
            ep.refused_takers.clear();
        }
    }

    /// This machine knows that its world lacks something it won't get by itself.
    pub fn knows_a_lack(&self) -> bool {
        self.unapplied.is_some() || self.given_up.is_some()
    }

    /// A rung runs: step 1's recheck or its settling, or a world being taken. Health reads `Repairing` only then.
    pub fn is_repairing(&self) -> bool {
        self.episode.as_ref().is_some_and(|ep| {
            matches!(ep.step, Step::Check | Step::Checking { .. } | Step::Settling { .. } | Step::Taking { .. })
        })
    }

    /// A world is being taken ([`Action::TakeWorld`] until [`Diverge::world_taken`]): pe-app's take that waits for its
    /// bound goes when this is false.
    pub fn taking(&self) -> bool {
        self.episode.as_ref().is_some_and(|ep| matches!(ep.step, Step::Taking { .. }))
    }

    /// A world is being taken and its reason still holds on the newest pairs (recovery finding 3): an automatic take
    /// whose group changed, or whose late action turned out applied, is no longer wanted. pe-app's take goes on only
    /// while this is true, until an image is accepted.
    pub fn take_wanted(&self) -> bool {
        self.taking() && self.episode.as_ref().is_some_and(|ep| !ep.stale_take)
    }

    /// pe-app dropped a take with no image accepted yet because it's no longer wanted ([`Diverge::take_wanted`]): the
    /// episode decides again on the next tick, with no failed take counted. Returns whether it applied.
    pub fn withdraw_take(&mut self, now: HostTime) -> bool {
        let _ = now;
        let Some(ep) = self.episode.as_mut().filter(|ep| ep.stale_take && matches!(ep.step, Step::Taking { .. }))
        else {
            return false;
        };
        ep.step = Step::Decide;
        ep.stale_take = false;
        ep.take_why = None;
        ep.took_from.clear();
        let at = ep.since.0;
        self.counters.takes_withdrawn += 1;
        self.notes.push(format!("desync at frame {at}: the world to be taken is no longer wanted"));
        true
    }

    /// The desync's frame while a rung runs ([`Diverge::is_repairing`]): health reads `Repairing` from there.
    pub fn open_since(&self) -> Option<Frame> {
        self.episode.as_ref().filter(|_| self.is_repairing()).map(|ep| ep.since)
    }

    /// The members this machine is desynced with, and from which frame; empty with no episode.
    pub fn desynced_with(&self) -> Vec<(MemberKey, Desync)> {
        self.episode.as_ref().map(|ep| ep.pairs.iter().map(|(k, d)| (*k, *d)).collect()).unwrap_or_default()
    }

    /// Why the episode stands, if it does.
    pub fn standing(&self) -> Option<&Standing> {
        match self.episode.as_ref().map(|ep| &ep.step) {
            Some(Step::Standing(s)) => Some(s),
            _ => None,
        }
    }

    /// The members I'm desynced with that have an image ask or serve open with me: a fact this machine observes (they
    /// are taking my world), which grants nothing. Empty with no episode.
    pub fn takers(&self) -> Vec<MemberKey> {
        let Some(ep) = self.episode.as_ref() else { return Vec::new() };
        (ep.pairs.keys()).filter(|k| self.image_ask(**k).is_some() || self.serving_to(**k)).copied().collect()
    }

    /// The members whose ask for my world I refused because I was taking one myself: both sides pressed at once
    /// (@coordinator-opus's ruling on @gnosarium-ux's seam). Cleared when the episode decides again after that take
    /// (its retry, or a new take). Empty with no episode.
    pub fn refused_while_taking(&self) -> Vec<MemberKey> {
        let Some(ep) = self.episode.as_ref() else { return Vec::new() };
        ep.refused_takers.iter().filter(|k| ep.pairs.contains_key(*k)).copied().collect()
    }

    /// The members the episode's world was last asked of ([`Action::TakeWorld`]'s `from`), in order, and once it went in the
    /// one it came from. Empty with no episode or no take.
    pub fn took_from(&self) -> Vec<MemberKey> {
        self.episode.as_ref().map(|ep| ep.took_from.clone()).unwrap_or_default()
    }

    /// The present members grouped by being in step with each other (as step 2 groups them), my group first. Empty with
    /// no episode.
    pub fn groups(&self) -> Vec<Vec<MemberKey>> {
        self.grouped()
    }
}

/// The groups of `all` (`all[0]` is me) in step with each other at or above `low` in `view`: the maximal sets in which
/// every pair is `InStep` at a frame at or above `low` (each pair at its own frame), my largest first (the lowest keys
/// on a tie), then the others not holding me, largest first, then by keys. Each qualifying pair is read once. The search
/// is Bron-Kerbosch with a pivot over bit sets, bounded by the members' cap (`MAX_MEMBERS`, 8: at most 3^(8/3), about
/// 18, groups). Past 64 members (never, under that cap) each member is a group of its own: no automatic take follows.
pub(crate) fn in_step_groups(all: &[MemberKey], view: &[PairView], low: Frame) -> Vec<Vec<MemberKey>> {
    let n = all.len();
    if n == 0 {
        return Vec::new();
    }
    if n > 64 {
        return all.iter().map(|k| vec![*k]).collect();
    }
    let index: BTreeMap<MemberKey, usize> = all.iter().enumerate().map(|(i, k)| (*k, i)).collect();
    let mut adj = vec![0u64; n];
    for p in view {
        if !matches!(p.state, PairState::InStep { at } if at >= low) {
            continue;
        }
        if let (Some(&i), Some(&j)) = (index.get(&p.a), index.get(&p.b))
            && i != j
        {
            adj[i] |= 1 << j;
            adj[j] |= 1 << i;
        }
    }
    let everyone = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
    let mut cliques = Vec::new();
    bron_kerbosch(0, everyone, 0, &adj, &mut cliques);
    let members = |c: u64| -> Vec<usize> { (0..n).filter(|i| c & (1 << i) != 0).collect() };
    let mut mine: Vec<Vec<usize>> = Vec::new();
    let mut others: Vec<Vec<usize>> = Vec::new();
    for c in cliques {
        if c & 1 != 0 { mine.push(members(c)) } else { others.push(members(c)) }
    }
    let order = |a: &Vec<usize>, b: &Vec<usize>| b.len().cmp(&a.len()).then_with(|| a.cmp(b));
    mine.sort_by(order);
    others.sort_by(order);
    let keys = |g: Vec<usize>| -> Vec<MemberKey> { g.into_iter().map(|i| all[i]).collect() };
    let mut groups = vec![mine.into_iter().next().map_or(vec![all[0]], keys)];
    groups.extend(others.into_iter().map(keys));
    groups
}

/// The maximal cliques holding all of `r`, some of `p` and none of `x`, into `out` (Bron-Kerbosch, with the pivot the
/// member of `p | x` with the most neighbours in `p`).
fn bron_kerbosch(r: u64, mut p: u64, mut x: u64, adj: &[u64], out: &mut Vec<u64>) {
    if p == 0 {
        if x == 0 {
            out.push(r);
        }
        return;
    }
    let mut px = p | x;
    let mut pivot = px.trailing_zeros() as usize;
    let mut best = 0;
    while px != 0 {
        let u = px.trailing_zeros() as usize;
        px &= px - 1;
        let n = (p & adj[u]).count_ones();
        if n >= best {
            (best, pivot) = (n, u);
        }
    }
    let mut cand = p & !adj[pivot];
    while cand != 0 {
        let v = cand.trailing_zeros() as usize;
        let bit = 1u64 << v;
        cand &= !bit;
        bron_kerbosch(r | bit, p & adj[v], x & adj[v], adj, out);
        p &= !bit;
        x |= bit;
    }
}

/// The lowest frame from which `replica` knows its world lacks something it couldn't apply: a late action whose re-run
/// was lost (no base, a failed job), or a module counted gone here that has since arrived (`unapplied_from`,
/// @vdw-physics; @coordinator-opus's case 3). `None` in an honest, caught-up run.
pub(crate) fn unapplied(replica: &dyn Replica) -> Option<Frame> {
    replica.rerun_status().unapplied_from
}

/// (S1; @engine-architect's choice on the no-keeper serve guard) The lowest frame from which `replica`'s images are
/// refused: [`unapplied`], or the lowest stamp of an entry it holds that its world lacks (`lacked_from`: a joiner's
/// late entries until its history fetch brings them in, for good once it gave that up). Serving only.
pub(crate) fn unservable(replica: &dyn Replica) -> Option<Frame> {
    let status = replica.rerun_status();
    [status.unapplied_from, status.lacked_from].into_iter().flatten().min()
}

/// A member key, short, for a note: its first four bytes in hex.
fn short_key(k: &MemberKey) -> String {
    k.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// A module hash, short, for a note: its first eight bytes in hex.
fn short(h: &Hash) -> String {
    h.0[..8].iter().map(|b| format!("{b:02x}")).collect()
}
