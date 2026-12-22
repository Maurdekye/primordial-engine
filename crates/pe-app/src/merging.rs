//! (M3 A8, 1c-4; divergence.md 4.5d) What this member tells the others of a merge under way: which chains its live world lacks
//! part of, and how far it is with each ([`pe_diverge::MergeRow`]). A joiner whose world started above that work waits for
//! it instead of downloading everything since ([`pe_diverge::Holds`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_diverge::merging::FRESH;
use pe_diverge::{MergeRow, MergeState};
use pe_seams::{ChainBehind, ChainId, Frame, HostTime, LiveLine, MemberKey, SignedEntry};

/// How far below the present, in seconds of play, a chain's first lacked action lies for it to be reported.
pub const FAR_S: u64 = 10;
/// How often the chains are looked at, and how often a report goes with nothing new in it but the progress.
pub const LOOK_EVERY: Duration = Duration::from_millis(250);
const TELL_EVERY: Duration = Duration::from_secs(1);
/// How long a chain is reported as done.
const DONE_FOR: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
struct Merge {
    author: MemberKey,
    first: u64,
    last: u64,
    have: u64,
    state: MergeState,
    /// Actions not here yet, and since when that number stands (or the end it counts to).
    to_come: u64,
    to_come_at: HostTime,
    left: u64,
    members: Vec<SignedEntry>,
    /// When the live world first had all of the chain that is here, and its present then.
    in_world: Option<(HostTime, Frame)>,
}

/// The chains this member merges, and what it has told the others of them.
#[derive(Debug, Default)]
pub struct Reporter {
    chains: BTreeMap<ChainId, Merge>,
    restarts: u32,
    looked_at: Option<HostTime>,
    told_at: Option<HostTime>,
    /// Each chain's state as last told (its kind only), and to whom.
    told: Vec<(ChainId, u8)>,
    told_to: BTreeSet<MemberKey>,
}

fn kind(s: MergeState) -> u8 {
    match s {
        MergeState::Receiving => 0,
        MergeState::Rerunning => 1,
        MergeState::Done { .. } => 2,
        MergeState::Cant => 3,
    }
}

impl Reporter {
    /// Whether it is time to look ([`LOOK_EVERY`]).
    pub fn due(&mut self, now: HostTime) -> bool {
        let due = self.looked_at.is_none_or(|t| now >= t.plus(LOOK_EVERY));
        if due {
            self.looked_at = Some(now);
        }
        due
    }

    /// What the live world lacks now: `line` as the replica has it, `behind` what agreement knows past it.
    pub fn look(&mut self, line: &LiveLine, behind: Vec<ChainBehind>, present: Frame, rate_hz: u64, now: HostTime) {
        self.restarts = line.restarts;
        let mut in_world: BTreeSet<ChainId> = self.chains.keys().copied().collect();
        for b in behind {
            in_world.remove(&b.chain);
            // Not a merge: it lies below the world's start here, and waits for a history fetch. Nor is one it was merging
            // when it took a world that lacks the chain, and least of all one it has (@design-reviewer).
            if line.lacked.contains(&b.chain) {
                self.chains.remove(&b.chain);
                continue;
            }
            let to_come = b.last.saturating_sub(b.have);
            let m = self.chains.entry(b.chain).or_insert_with(|| Merge {
                author: b.author,
                first: b.first,
                last: b.last,
                have: b.have,
                state: MergeState::Receiving,
                to_come,
                to_come_at: now,
                left: 0,
                members: Vec::new(),
                in_world: None,
            });
            if to_come < m.to_come || b.last > m.last {
                m.to_come_at = now;
            }
            (m.to_come, m.last, m.have) = (to_come, b.last, b.have);
            m.first = m.first.min(b.first);
            if !b.members.is_empty() {
                m.members = b.members;
            }
            m.left = if line.pending { line.left } else { present.0.saturating_sub(b.from.0) };
            // All that is here is in, and no more has come for a while: its author left it unfinished.
            if b.have < b.first && now >= m.to_come_at.plus(FRESH) {
                m.state = done(m.in_world.get_or_insert((now, present)).1, present, rate_hz);
                m.left = 0;
                continue;
            }
            m.in_world = None;
            m.state = if b.have >= b.first && line.lost && !line.pending {
                MergeState::Cant
            } else if to_come > 0 {
                MergeState::Receiving
            } else {
                MergeState::Rerunning
            };
        }
        for c in in_world {
            let Some(m) = self.chains.get_mut(&c) else { continue };
            (m.have, m.to_come, m.left) = (m.last, 0, 0);
            m.state = done(m.in_world.get_or_insert((now, present)).1, present, rate_hz);
        }
        let over = |m: &Merge| m.in_world.is_some_and(|(at, _)| now >= at.plus(DONE_FOR));
        self.chains.retain(|_, m| !over(m));
    }

    /// The authors of the chains this member hasn't finished merging.
    pub fn unfinished(&self) -> BTreeSet<MemberKey> {
        self.chains.values().filter(|m| !matches!(m.state, MergeState::Done { .. })).map(|m| m.author).collect()
    }

    /// The report to send now, if one is due: once a second while there is something to say, at once when a chain's state
    /// changed or a member of `to` hasn't had one, and once more, empty, when there is nothing any more.
    pub fn report(&mut self, to: &BTreeSet<MemberKey>, now: HostTime) -> Option<Vec<MergeRow>> {
        let states: Vec<(ChainId, u8)> = self.chains.iter().map(|(c, m)| (*c, kind(m.state))).collect();
        let news = states != self.told || !to.is_subset(&self.told_to);
        let nothing = states.is_empty() && self.told.is_empty();
        if nothing || to.is_empty() {
            self.told_to = to.clone();
            return None;
        }
        if !news && self.told_at.is_some_and(|t| now < t.plus(TELL_EVERY)) {
            return None;
        }
        (self.told, self.told_to, self.told_at) = (states, to.clone(), Some(now));
        let rows = self.chains.iter().map(|(chain, m)| MergeRow {
            author: m.author,
            chain: *chain,
            first: m.first,
            last: m.last,
            have: m.have,
            state: m.state,
            to_come: m.to_come,
            left: m.left,
            restarts: self.restarts,
            members: m.members.clone(),
        });
        Some(rows.collect())
    }
}

/// `Done` a second after the live world has it all, which it had at `at`: a world is served from a frame kept since, and
/// the ones kept before may be the replaced line's.
fn done(at: Frame, present: Frame, rate_hz: u64) -> MergeState {
    if present.0 >= at.0.saturating_add(rate_hz) { MergeState::Done { at } } else { MergeState::Rerunning }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Hash;

    const HZ: u64 = 60;

    fn key(i: u8) -> MemberKey {
        MemberKey([i; 32])
    }
    fn chain(i: u8) -> ChainId {
        ChainId(Hash([i; 32]))
    }
    fn at(s: i64) -> HostTime {
        HostTime(s * 1_000_000_000)
    }
    fn to(keys: &[u8]) -> BTreeSet<MemberKey> {
        keys.iter().map(|i| key(*i)).collect()
    }
    /// Chain 1 of player 9, all of it past action 10 lacked.
    fn behind(have: u64, last: u64) -> Vec<ChainBehind> {
        let (author, chain) = (key(9), chain(1));
        vec![ChainBehind { author, chain, first: 11, last, have, from: Frame(600), members: Vec::new() }]
    }
    fn line(pending: bool, left: u64) -> LiveLine {
        LiveLine { pending, left, ..Default::default() }
    }
    /// One look a second after another, as the report then sent says.
    fn told(r: &mut Reporter, l: &LiveLine, b: Vec<ChainBehind>, s: i64) -> Option<(MergeState, u64, u64)> {
        r.look(l, b, Frame(6_000 + s.unsigned_abs() * HZ), HZ, at(s));
        let rows = r.report(&to(&[2]), at(s))?;
        rows.first().map(|w| (w.state, w.to_come, w.left))
    }

    /// Received, re-run, in the world, and a second later it says it can serve it, for a minute. Then one empty report.
    #[test]
    fn a_merge_is_reported_until_a_minute_after_it_is_done() {
        let mut r = Reporter::default();
        assert_eq!(told(&mut r, &line(false, 0), behind(10, 100), 0), Some((MergeState::Receiving, 90, 5_400)));
        assert_eq!(told(&mut r, &line(true, 5_000), behind(60, 100), 1), Some((MergeState::Receiving, 40, 5_000)));
        assert_eq!(told(&mut r, &line(true, 900), behind(100, 100), 2), Some((MergeState::Rerunning, 0, 900)));
        assert_eq!(told(&mut r, &line(false, 0), Vec::new(), 3), Some((MergeState::Rerunning, 0, 0)));
        let done = MergeState::Done { at: Frame(6_180) };
        assert_eq!(told(&mut r, &line(false, 0), Vec::new(), 4), Some((done, 0, 0)));
        assert_eq!(told(&mut r, &line(false, 0), Vec::new(), 62), Some((done, 0, 0)));
        r.look(&line(false, 0), Vec::new(), Frame(9_800), HZ, at(63));
        assert_eq!(r.report(&to(&[2]), at(63)), Some(Vec::new()), "nothing any more, said once");
        assert_eq!(r.report(&to(&[2]), at(70)), None);
    }

    /// The author stops half-way: what is here goes in, and once no more has come for [`FRESH`] this member says it has what
    /// there is. When more comes it is merging again.
    #[test]
    fn a_chain_left_unfinished_is_done_as_far_as_it_goes() {
        let mut r = Reporter::default();
        let rest = || vec![ChainBehind { first: 61, ..behind(60, 100).remove(0) }];
        assert_eq!(told(&mut r, &line(true, 900), behind(60, 100), 0).map(|t| t.0), Some(MergeState::Receiving));
        assert_eq!(told(&mut r, &line(false, 0), rest(), 5).map(|t| t.0), Some(MergeState::Receiving));
        assert_eq!(told(&mut r, &line(false, 0), rest(), 30).map(|t| t.0), Some(MergeState::Rerunning));
        let done = MergeState::Done { at: Frame(7_800) };
        assert_eq!(told(&mut r, &line(false, 0), rest(), 31), Some((done, 40, 0)));
        assert_eq!(r.chains[&chain(1)].have, 60);
        let more = vec![ChainBehind { first: 61, ..behind(80, 100).remove(0) }];
        assert_eq!(told(&mut r, &line(true, 900), more, 32).map(|t| t.0), Some(MergeState::Receiving));
    }

    /// A lost re-run is said; and what waits for this member's own history fetch is no merge.
    #[test]
    fn a_lost_re_run_and_a_chain_below_the_start_are_told_apart() {
        let mut r = Reporter::default();
        let lost = LiveLine { lost: true, ..line(false, 0) };
        assert_eq!(told(&mut r, &lost, behind(100, 100), 0).map(|t| t.0), Some(MergeState::Cant));
        let mut r = Reporter::default();
        let below = LiveLine { lacked: [chain(1)].into(), ..line(false, 0) };
        assert_eq!(told(&mut r, &below, behind(100, 100), 0), None);
        // It was merging the chain and took a world that lacks it: no longer said, and never as done.
        let mut r = Reporter::default();
        assert_eq!(told(&mut r, &line(true, 900), behind(100, 100), 0).map(|t| t.0), Some(MergeState::Rerunning));
        for s in 1..5 {
            assert_eq!(told(&mut r, &below, behind(100, 100), s), None, "{s} s");
        }
    }

    /// Nothing changed: once a second. A new member gets one at once.
    #[test]
    fn a_report_goes_once_a_second_and_at_once_to_a_new_member() {
        let mut r = Reporter::default();
        assert!(told(&mut r, &line(true, 900), behind(100, 100), 0).is_some());
        let half = HostTime(500_000_000);
        assert_eq!(r.report(&to(&[2]), half), None);
        assert!(r.report(&to(&[2, 3]), half).is_some(), "player 3 is new");
        assert_eq!(r.report(&to(&[2, 3]), at(1)), None);
        assert!(r.report(&to(&[2, 3]), HostTime(1_500_000_000)).is_some());
    }
}
