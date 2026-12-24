//! (M3 A8, 1c-4; divergence.md 4.5d) Reports of a merge under way, and what a joiner does with them.
//!
//! A member whose live world doesn't have an absent player's work yet says so, about once a second, chain by chain
//! ([`MergeRow`], [`crate::msg::Msg::Merging`]). A joiner whose world started above that work waits with its history fetch
//! while a report covers the chain ([`Holds`]), and takes a member's merged world in one piece.
//!
//! A report is unsigned and decides nothing that has to agree between machines: at worst the joiner waits as long as the
//! span it lacks, then does what it would have done without one. What it takes is checked as every world taken is.
//!
//! Sans-IO: the driver (pe-app) sends and feeds the reports, starts the takes and the fetches, and says how they ended.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::{ChainId, EntryRef, Frame, GovOp, GovTable, Hash, HostTime, LineId, MemberKey, Membership, SignedEntry};

use crate::ladder::Diverge;
use crate::msg::{Key, Msg};

/// How long a row stays fresh after its merge last came nearer its end.
pub const FRESH: Duration = Duration::from_secs(30);
/// How long a joiner waits for a first report before it fetches, for an action [`FAR_S`] or more below its base.
pub const GRACE: Duration = Duration::from_secs(2);
/// How far below the base, in seconds of play, an action lies for the wait of [`GRACE`]. A nearer one is an ordinary late
/// action, whose re-run no member reports.
pub const FAR_S: u64 = 10;
/// The least a chain is held for, however short the span the joiner lacks.
pub const LEAST_HOLD: Duration = Duration::from_secs(30);
/// The most a reported membership entry counts for with nobody else to vouch for it: its stamp is its author's choice, and
/// the span from there can be hours (@design-reviewer).
pub const MOST_BELIEVED: Duration = Duration::from_secs(600);
/// Between two rounds of asking for a merged world.
pub const ROUND_EVERY: Duration = Duration::from_secs(10);
/// A sender's reports are read no more often than this. An honest one sends one a second, and a few more as things change.
pub const READ_EVERY: Duration = Duration::from_millis(250);
/// The most chains a report names, and the most membership entries a row carries.
pub const MAX_ROWS: usize = 64;
pub const MAX_ROW_MEMBERS: usize = 16;
/// The longest membership entry a row carries, encoded.
pub const MAX_MEMBER_ENTRY: usize = 2048;

/// How far a member is with one chain its live world lacks part of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeState {
    /// Some of it isn't here yet.
    Receiving,
    /// All of it is here, and not yet in a world this member could serve.
    Rerunning,
    /// This member could sign and offer a world at or above `at` that has it. A hint: the signed heads decide.
    Done { at: Frame },
    /// The re-run failed, or has no base.
    Cant,
}

/// One chain in a report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeRow {
    pub author: MemberKey,
    pub chain: ChainId,
    /// The first and last action numbers the live world lacks, `last` the end this member knows of.
    pub first: u64,
    pub last: u64,
    /// The highest action number up to which this member holds the chain without a hole.
    pub have: u64,
    pub state: MergeState,
    /// Actions of it not here yet.
    pub to_come: u64,
    /// Frames the re-run that will bring them in has to go.
    pub left: u64,
    /// How often that re-run has started again from further down.
    pub restarts: u32,
    /// The membership entries among those lacked, as signed.
    pub members: Vec<SignedEntry>,
}

/// A row as last heard, and when its merge last came nearer its end.
#[derive(Clone, Debug)]
struct Heard {
    row: MergeRow,
    /// The lowest (`to_come`, `left`) since the row's end or restarts last grew, and when it was reached.
    low: (u64, u64),
    low_at: HostTime,
    /// Since when `to_come` stands at its lowest.
    to_come: u64,
    to_come_at: HostTime,
    /// The end up to which this member's world, offered while it said `Done`, fell short: not believed again until the row
    /// changes.
    fell_short: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Waiting for a first report until then.
    Grace(HostTime),
    /// A report covers it.
    Held,
    /// No report does any more, or its limit has passed: every present member is asked for a world once.
    LastRound,
}

#[derive(Clone, Copy, Debug)]
struct Hold {
    author: MemberKey,
    /// The lowest action of it told of, below the base.
    at: Frame,
    /// Told of [`FAR_S`] or more below the base: an absence's work, not an ordinary late action.
    far: bool,
    /// Set when the hold began, and never moved by a re-base or a low that starts again.
    limit: HostTime,
    stage: Stage,
}

/// What the driver does next for the chains held back ([`Holds::next`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Nothing yet.
    Wait,
    /// Ask these members, in order, for a world that has at least one held chain, at or above `at_least`; then say how it
    /// ended ([`Holds::take_ended`]).
    Take { from: Vec<MemberKey>, at_least: Option<Frame> },
    /// Fetch history from this action of this member: nobody gave a world with it.
    Fetch { at: Frame, author: MemberKey },
}

/// A membership entry reports name that this member's world lacks.
#[derive(Clone, Debug)]
struct Kick {
    entry: SignedEntry,
    /// The members whose newest report names it.
    by: BTreeSet<MemberKey>,
}

/// What [`Holds::settle_members`] goes by.
#[derive(Clone, Copy, Debug)]
pub struct Settle {
    /// This member's base; none while a joiner has none yet.
    pub base: Option<Frame>,
    pub rate_hz: u64,
    pub now: HostTime,
}

/// The chains a joiner holds back, and the reports it goes by (module doc).
#[derive(Debug, Default)]
pub struct Holds {
    reports: BTreeMap<(ChainId, MemberKey), Heard>,
    held: BTreeMap<ChainId, Hold>,
    /// Limits of chains held before the last re-base: one told of again below the new base keeps its own.
    limits: BTreeMap<ChainId, HostTime>,
    /// A take is under way: whether it is a last round, and the chains it was started for.
    taking: Option<(bool, BTreeSet<ChainId>)>,
    last_round_at: Option<HostTime>,
    /// Since when a last round waits for a frame to ask at.
    unbound_since: Option<HostTime>,
    kicks: BTreeMap<EntryRef, Kick>,
    /// Until when each reporter is believed for membership entries that nobody else vouches for. Set by its first one and
    /// never moved, so a member that makes up new ones gains no time.
    believed: BTreeMap<MemberKey, HostTime>,
    /// The entries of `kicks` that count, lowest place first ([`Self::reported_members`]).
    counted: Vec<SignedEntry>,
}

/// The most membership entries of one report whose signatures are checked; the rest wait for the next one.
const MAX_CHECKED: usize = 32;

impl Diverge {
    /// Tell the present members which chains this one is merging, as of its present `at`: about once a second, and at once
    /// on a change of state. An empty report says it is merging none any more. At most [`MAX_ROWS`] rows go, and
    /// [`MAX_ROW_MEMBERS`] membership entries a row, the first ones.
    pub fn report_merging(&mut self, line: LineId, at: Frame, mut rows: Vec<MergeRow>) {
        rows.truncate(MAX_ROWS);
        for row in &mut rows {
            row.members.retain(|e| e.encode().len() <= MAX_MEMBER_ENTRY);
            row.members.truncate(MAX_ROW_MEMBERS);
        }
        for k in self.members.clone() {
            if k != self.me {
                self.send(k, Msg::Merging { at: Key::new(line, at), root: Hash::ZERO, rows: rows.clone() });
            }
        }
    }

    pub(crate) fn on_merging(&mut self, from: MemberKey, line: LineId, rows: Vec<MergeRow>) {
        // A joiner knows no members before its base, and asks for that base by these.
        if self.line == Some(line) && (self.members.is_empty() || self.members.contains(&from)) {
            // The newest says it all.
            self.merge_reports.retain(|(k, _)| *k != from);
            self.merge_reports.push((from, rows));
        }
    }

    /// The members' newest merge reports since the last call; of one sender, one every [`READ_EVERY`] at most.
    pub fn merge_reports(&mut self, now: HostTime) -> Vec<(MemberKey, Vec<MergeRow>)> {
        self.merge_read.retain(|_, at| !after(now, *at, READ_EVERY));
        let (wait, read): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.merge_reports).into_iter().partition(|(k, _)| self.merge_read.contains_key(k));
        self.merge_reports = wait;
        self.merge_read.extend(read.iter().map(|(k, _)| (*k, now)));
        read
    }
}

fn after(now: HostTime, since: HostTime, d: Duration) -> bool {
    now >= since.plus(d)
}

impl Holds {
    /// Keeps of `rows` only the membership entries that are of their row's author and chain, with `verify` true of them:
    /// their author's signature holds. One known already isn't checked again, and at most [`MAX_CHECKED`] are.
    pub fn check(&self, rows: &mut [MergeRow], verify: impl Fn(&SignedEntry) -> bool) {
        let mut left = MAX_CHECKED;
        for row in rows {
            let (author, chain) = (row.author, row.chain);
            row.members.retain(|e| {
                if e.entry.author != author || e.entry.chain != chain || GovOp::of(e).is_none() {
                    return false;
                }
                if self.kicks.get(&e.id()).is_some_and(|k| k.entry == *e) {
                    return true;
                }
                let checked = left > 0 && verify(e);
                left = left.saturating_sub(1);
                checked
            });
        }
    }

    /// `from`'s report: the chains it is merging, all of them. One it names no more is no longer reported by it. The
    /// caller has checked the membership entries ([`Self::check`]).
    pub fn report(&mut self, from: MemberKey, rows: Vec<MergeRow>, now: HostTime) {
        let named: BTreeSet<ChainId> = rows.iter().map(|r| r.chain).collect();
        self.reports.retain(|(c, k), _| *k != from || named.contains(c));
        // Its newest report says it all: what it names no more, it no longer stands for.
        for kick in self.kicks.values_mut() {
            kick.by.remove(&from);
        }
        for row in rows {
            let of_it = |e: &&SignedEntry| e.entry.chain == row.chain && GovOp::of(e).is_some();
            for e in row.members.iter().filter(of_it) {
                let new = || Kick { entry: e.clone(), by: BTreeSet::new() };
                self.kicks.entry(e.id()).or_insert_with(new).by.insert(from);
            }
            let pair = (row.to_come, row.left);
            let new = Heard {
                low: pair,
                low_at: now,
                to_come: row.to_come,
                to_come_at: now,
                fell_short: false,
                row: row.clone(),
            };
            let heard = self.reports.entry((row.chain, from)).or_insert(new);
            // The end wasn't known yet, or the re-run went back: what is left can rightly go up.
            if row.last > heard.row.last || row.restarts > heard.row.restarts {
                (heard.low, heard.low_at) = (pair, now);
                (heard.to_come, heard.to_come_at) = (row.to_come, now);
            }
            if pair < heard.low {
                (heard.low, heard.low_at) = (pair, now);
            }
            if row.to_come < heard.to_come {
                (heard.to_come, heard.to_come_at) = (row.to_come, now);
            }
            heard.fell_short &= heard.row == row;
            heard.row = row;
        }
    }

    /// The members whose live world lacks part of some chain now, by their reports.
    pub fn reporters(&self) -> BTreeSet<MemberKey> {
        let merging = |h: &Heard| matches!(h.row.state, MergeState::Receiving | MergeState::Rerunning);
        self.reports.iter().filter(|(_, h)| merging(h)).map(|((_, k), _)| *k).collect()
    }

    /// Only present members' reports count.
    pub fn retain(&mut self, present: &[MemberKey]) {
        self.reports.retain(|(_, k), _| present.contains(k));
        self.believed.retain(|k, _| present.contains(k));
        for kick in self.kicks.values_mut() {
            kick.by.retain(|k| present.contains(k));
        }
    }

    /// An action of `author` on `chain`, stamped `at`, lies below the base `base` (`AgreeEvent::BelowBase`). Its limit is
    /// how long the span from it to the base took to play, at least [`LEAST_HOLD`].
    pub fn below_base(
        &mut self,
        chain: ChainId,
        author: MemberKey,
        at: Frame,
        base: Frame,
        rate_hz: u64,
        now: HostTime,
    ) {
        let rate = rate_hz.max(1);
        let span = base.0.saturating_sub(at.0);
        if let Some(h) = self.held.get_mut(&chain) {
            h.at = h.at.min(at);
            h.far |= span >= FAR_S * rate;
            return;
        }
        let far = span >= FAR_S * rate;
        let grace = if far { now.plus(GRACE) } else { now };
        let length = Duration::from_secs(span / rate).max(LEAST_HOLD);
        let limit = self.limits.get(&chain).copied().unwrap_or_else(|| now.plus(length));
        self.held.insert(chain, Hold { author, at, far, limit, stage: Stage::Grace(grace) });
    }

    /// Agreement starts again from another base: what still lies below it is told of again, and keeps its limit.
    pub fn rebased(&mut self, now: HostTime) {
        self.limits.retain(|_, l| *l > now);
        for (c, h) in std::mem::take(&mut self.held) {
            self.limits.insert(c, h.limit);
        }
        self.taking = None;
    }

    /// The chains to ask nobody for (`Agreement::hold_fetch`).
    pub fn chains(&self) -> BTreeSet<ChainId> {
        self.held.keys().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// The chains held back that are an absence's work, with whose it is, for the player to read (an ordinary late action
    /// isn't one).
    pub fn away(&self) -> BTreeMap<ChainId, MemberKey> {
        self.held.iter().filter(|(_, h)| h.far).map(|(c, h)| (*c, h.author)).collect()
    }

    /// The lowest held action: what this member lacks, in flight.
    pub fn lowest(&self) -> Option<(Frame, MemberKey)> {
        self.held.values().map(|h| (h.at, h.author)).min()
    }

    /// Whether a present member's row for `chain` came nearer its end lately. One done stays so: nothing is left to measure,
    /// and the limit ends the wait.
    fn fresh(&self, chain: ChainId, distrusted: &BTreeSet<MemberKey>, now: HostTime) -> bool {
        self.rows(chain, distrusted).any(|(_, h)| match h.row.state {
            MergeState::Cant => false,
            MergeState::Done { .. } => !h.fell_short,
            _ => !after(now, h.low_at, FRESH),
        })
    }

    fn rows<'a>(
        &'a self,
        chain: ChainId,
        distrusted: &'a BTreeSet<MemberKey>,
    ) -> impl Iterator<Item = (MemberKey, &'a Heard)> + 'a {
        self.reports.iter().filter(move |((c, k), _)| *c == chain && !distrusted.contains(k)).map(|((_, k), h)| (*k, h))
    }

    /// The action number a world must reach on `chain`: `end`, what its author announced or the highest known, or, once no
    /// reporter has had more of it for [`FRESH`] (the author dropped again half-way), the most any of them has.
    pub fn wanted(&self, chain: ChainId, end: u64, distrusted: &BTreeSet<MemberKey>, now: HostTime) -> u64 {
        let mut most = None;
        for (_, h) in self.rows(chain, distrusted) {
            if h.row.to_come > 0 && !after(now, h.to_come_at, FRESH) {
                return end;
            }
            most = most.max(Some(h.row.have));
        }
        most.map_or(end, |m| m.min(end))
    }

    /// What to do now, with `present` the other present members that can be asked. One take at a time: `Wait` while one is
    /// under way.
    ///
    /// `bound`: the frame a world is asked at or below. A member that says `Done { at }` is asked once the bound has
    /// reached `at`, and for a world from there up: one from before has the line its re-run replaced, without the chain.
    pub fn next(
        &mut self,
        present: &[MemberKey],
        distrusted: &BTreeSet<MemberKey>,
        bound: Option<Frame>,
        now: HostTime,
    ) -> Next {
        if self.taking.is_some() || self.held.is_empty() {
            return Next::Wait;
        }
        let mut fresh = BTreeSet::new();
        for c in self.held.keys() {
            if self.fresh(*c, distrusted, now) {
                fresh.insert(*c);
            }
        }
        // No report at all: an ordinary late action, fetched as ever.
        let mut unreported = None;
        for (c, h) in &mut self.held {
            h.stage = match h.stage {
                Stage::Grace(_) | Stage::Held if fresh.contains(c) && now < h.limit => Stage::Held,
                Stage::Grace(until) => {
                    if now >= until {
                        unreported = unreported.min(Some((h.at, h.author, *c))).or(Some((h.at, h.author, *c)));
                    }
                    h.stage
                }
                Stage::Held | Stage::LastRound => Stage::LastRound,
            };
        }
        if let Some((at, author, chain)) = unreported {
            self.held.remove(&chain);
            return Next::Fetch { at, author };
        }
        let last: BTreeSet<ChainId> =
            self.held.iter().filter(|(_, h)| h.stage == Stage::LastRound).map(|(c, _)| *c).collect();
        let due = self.last_round_at.is_none_or(|t| after(now, t, ROUND_EVERY));
        let done_at = |k: &MemberKey| -> Vec<Frame> {
            let of = |c: &ChainId| match self.reports.get(&(*c, *k)).map(|h| (h.row.state, h.fell_short)) {
                Some((MergeState::Done { at }, false)) if bound.is_some_and(|b| at <= b) => Some(at),
                _ => None,
            };
            self.held.keys().filter_map(of).collect()
        };
        let done = |k: &MemberKey| done_at(k).len();
        let mut from: Vec<MemberKey> = present.iter().copied().filter(|k| !distrusted.contains(k)).collect();
        if last.is_empty() {
            from.retain(|k| done(k) > 0);
            if from.is_empty() || !due {
                return Next::Wait;
            }
        }
        // Those with every held chain first, then those with some; among equals, the one that has most of them.
        let have = |k: &MemberKey| -> u64 {
            self.held.keys().filter_map(|c| self.reports.get(&(*c, *k))).map(|h| h.row.have).sum()
        };
        from.sort_by_key(|k| (std::cmp::Reverse(done(k)), std::cmp::Reverse(have(k)), *k));
        let at_last = !last.is_empty();
        // With no frame to ask at just now, the round would be over unasked: it waits, up to the time between two rounds.
        if at_last && bound.is_none() && !from.is_empty() {
            let since = *self.unbound_since.get_or_insert(now);
            if !after(now, since, ROUND_EVERY) {
                return Next::Wait;
            }
        }
        self.unbound_since = None;
        let at_least = if at_last { None } else { from.iter().flat_map(done_at).max() };
        self.taking = Some((at_last, if at_last { last } else { self.chains() }));
        self.last_round_at = Some(now);
        if from.is_empty() {
            // Nobody to ask: the round is over as it starts.
            return self.take_ended(false).unwrap_or(Next::Wait);
        }
        Next::Take { from, at_least }
    }

    /// The take [`Self::next`] asked for ended. Taken, the re-base that follows sorts out what is still lacked. A last round
    /// that failed is followed by the history fetch, whose start point is returned.
    pub fn take_ended(&mut self, ok: bool) -> Option<Next> {
        let (last, chains) = self.taking.take()?;
        if ok || !last {
            return None;
        }
        let lowest = self.held.iter().filter(|(c, _)| chains.contains(c)).map(|(_, h)| (h.at, h.author)).min()?;
        // Asked for like any other from now on; should the fetch fail, it is given up, never started again each tick.
        self.held.retain(|c, _| !chains.contains(c));
        Some(Next::Fetch { at: lowest.0, author: lowest.1 })
    }

    /// The take [`Self::next`] asked for wasn't started: another fetch goes first. Decided again after it.
    pub fn take_put_off(&mut self) {
        self.taking = None;
        self.last_round_at = None;
    }

    /// A member that said `Done` offered a world short of `chain`'s end: not believed for it until its row changes.
    pub fn fell_short(&mut self, from: MemberKey, chain: ChainId) {
        if let Some(h) = self.reports.get_mut(&(chain, from)) {
            h.fell_short = true;
        }
    }

    /// Whether some report names a membership entry this member's world may lack.
    pub fn names_members(&self) -> bool {
        !self.kicks.is_empty()
    }

    /// The reported membership entries this member goes by, lowest place first, as of the last [`Self::settle_members`]:
    /// from the lowest one's stamp up it signs nothing and serves no world.
    pub fn reported_members(&self) -> &[SignedEntry] {
        &self.counted
    }

    /// Works out which reported membership entries count now, once a tick. One in this member's world (`in_world`) is
    /// dropped, and so is one no present member's report names and nobody vouches for (`vouched`, told the members whose
    /// reports name it). A member still merging has it in its log and not yet in its world, so the world it offers says
    /// nothing; its report does.
    ///
    /// (@design-reviewer) A report is only its sender's word, and anyone can make up a player and a kick by it. So an entry
    /// counts
    /// - only where this member wouldn't hear of it otherwise: stamped below its base, or on a chain it holds back. A
    ///   member that started no later than the entry goes by none;
    /// - with nobody else to vouch for it, only for a time, set once a reporter: the span from the entry to the base, at
    ///   least [`LEAST_HOLD`], as a chain is held, and at most [`MOST_BELIEVED`].
    pub fn settle_members(
        &mut self,
        s: Settle,
        in_world: impl Fn(&SignedEntry) -> bool,
        vouched: impl Fn(&SignedEntry, &BTreeSet<MemberKey>) -> bool,
    ) {
        self.counted.clear();
        let (held, believed, counted) = (&self.held, &mut self.believed, &mut self.counted);
        self.kicks.retain(|_, kick| {
            let e = &kick.entry;
            let known = vouched(e, &kick.by);
            if in_world(e) || (kick.by.is_empty() && !known) {
                return false;
            }
            let mut counts = known;
            if let Some(base) = s.base {
                if e.entry.stamp >= base && !held.contains_key(&e.entry.chain) {
                    return true;
                }
                if !known {
                    let span = Duration::from_secs(base.0.saturating_sub(e.entry.stamp.0) / s.rate_hz.max(1));
                    for k in &kick.by {
                        let until =
                            *believed.entry(*k).or_insert_with(|| s.now.plus(span.clamp(LEAST_HOLD, MOST_BELIEVED)));
                        counts |= s.now < until;
                    }
                }
            } else {
                counts = true;
            }
            if counts {
                counted.push(e.clone());
            }
            true
        });
        self.counted.sort_by_key(|e| (pe_seams::gov_place(e), e.id()));
    }

    /// The members of `table`, this machine's present one, that the reported entries take out, by the fold's own order and
    /// rules: a kick by someone who may not kick takes out its author. Only for whom to ask and whose reports count.
    pub fn taken_out(&self, table: &GovTable) -> BTreeSet<MemberKey> {
        let reported = self.reported_members();
        if reported.is_empty() {
            return BTreeSet::new();
        }
        let mut fold = Membership::on(Frame(0), table.clone());
        for e in reported {
            fold.insert(e);
        }
        let left = fold.gov_at(Frame(u64::MAX));
        table.members().keys().filter(|k| !left.contains(k)).copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Class, ROLE_ADMIN, Remove, RemoveReason};

    use super::*;

    const HZ: u64 = 60;

    fn key(i: u8) -> MemberKey {
        MemberKey([i; 32])
    }
    fn chain(i: u8) -> ChainId {
        ChainId(Hash([i; 32]))
    }
    fn at(ms: i64) -> HostTime {
        HostTime(ms * 1_000_000)
    }
    fn row(c: u8, last: u64, to_come: u64, left: u64) -> MergeRow {
        MergeRow {
            author: key(9),
            chain: chain(c),
            first: 1,
            last,
            have: last - to_come.min(last),
            state: if to_come > 0 { MergeState::Receiving } else { MergeState::Rerunning },
            to_come,
            left,
            restarts: 0,
            members: Vec::new(),
        }
    }
    fn done(c: u8, last: u64, have: u64) -> MergeRow {
        MergeRow { state: MergeState::Done { at: Frame(9_000) }, have, ..row(c, last, last - have, 0) }
    }
    /// Chain `c` of player 9 lacked from 100 s before the base, told of at time 0.
    fn held(cs: &[u8]) -> Holds {
        let mut h = Holds::default();
        for c in cs {
            h.below_base(chain(*c), key(9), Frame(0), Frame(100 * HZ), HZ, at(0));
        }
        h
    }
    fn next(h: &mut Holds, ms: i64) -> Next {
        h.next(&[key(1), key(2)], &BTreeSet::new(), Some(Frame(9_000)), at(ms))
    }
    const FETCH: Next = Next::Fetch { at: Frame(0), author: MemberKey([9; 32]) };

    /// Nobody reports the chain: fetched after the grace, and at once when it lies less than 10 s below the base.
    #[test]
    fn a_chain_nobody_reports_is_fetched() {
        let mut h = held(&[1]);
        assert_eq!(next(&mut h, 1_900), Next::Wait);
        assert_eq!(h.away(), BTreeMap::from([(chain(1), key(9))]));
        assert_eq!(next(&mut h, 2_000), FETCH);
        let mut h = Holds::default();
        h.below_base(chain(1), key(9), Frame(0), Frame(9 * HZ), HZ, at(0));
        assert!(h.away().is_empty(), "an ordinary late action is no absence");
        assert_eq!(next(&mut h, 0), FETCH);
    }

    /// Reports that come nearer the end hold the chain, and the member that says it is done is asked; a second one done
    /// isn't asked again before ten seconds have passed.
    #[test]
    fn a_merge_that_moves_is_waited_for_and_its_world_taken() {
        let mut h = held(&[1]);
        for s in 1..60 {
            h.report(key(1), vec![row(1, 5_000, 0, 6_000 - 100 * s)], at(s as i64 * 1_000));
            assert_eq!(next(&mut h, s as i64 * 1_000), Next::Wait, "{s} s");
        }
        h.report(key(1), vec![done(1, 5_000, 5_000)], at(60_000));
        let early = h.next(&[key(1), key(2)], &BTreeSet::new(), Some(Frame(8_999)), at(60_000));
        assert_eq!(early, Next::Wait, "its world with the chain begins at 9,000");
        assert_eq!(next(&mut h, 60_000), Next::Take { from: vec![key(1)], at_least: Some(Frame(9_000)) });
        assert_eq!(next(&mut h, 60_100), Next::Wait, "one take at a time");
        assert_eq!(h.take_ended(false), None);
        assert_eq!(next(&mut h, 60_200), Next::Wait);
        assert_eq!(next(&mut h, 70_000), Next::Take { from: vec![key(1)], at_least: Some(Frame(9_000)) });
        assert_eq!(h.take_ended(true), None);
        h.rebased(at(71_000));
        assert!(h.is_empty() && h.chains().is_empty());
    }

    /// A report that stands still is believed for 30 s; then every present member is asked once, those said to be done
    /// first, and only then is history fetched.
    #[test]
    fn a_merge_that_stands_still_ends_in_a_last_round_and_a_fetch() {
        let mut h = held(&[1]);
        for s in 1..31 {
            h.report(key(1), vec![row(1, 5_000, 40, 700)], at(s * 1_000));
            assert_eq!(next(&mut h, s * 1_000), Next::Wait, "{s} s");
        }
        h.report(key(1), vec![row(1, 5_000, 40, 700)], at(31_000));
        assert_eq!(next(&mut h, 31_000), Next::Take { from: vec![key(1), key(2)], at_least: None });
        assert_eq!(h.take_ended(false), Some(FETCH));
    }

    /// A merge slower than real time moves on every second and never ends: the limit, the span lacked, ends the wait. A
    /// re-base meanwhile doesn't start it again.
    #[test]
    fn a_merge_that_creeps_on_is_waited_for_no_longer_than_the_span_lacked() {
        for rebase in [false, true] {
            let mut h = held(&[1]);
            for s in 1..100 {
                h.report(key(1), vec![row(1, 5_000, 0, 1_000_000 - s as u64)], at(s * 1_000));
                assert_eq!(next(&mut h, s * 1_000), Next::Wait, "{s} s");
                if rebase && s == 50 {
                    h.rebased(at(s * 1_000));
                    h.below_base(chain(1), key(9), Frame(0), Frame(150 * HZ), HZ, at(s * 1_000));
                }
            }
            h.report(key(1), vec![row(1, 5_000, 0, 900_000)], at(100_000));
            assert!(matches!(next(&mut h, 100_000), Next::Take { .. }), "re-based: {rebase}");
        }
    }

    /// The first report went out before its member knew how long the chain is; and a re-run starts again from further down.
    /// Neither makes a merge that goes on read as standing still.
    #[test]
    fn a_low_starts_again_with_a_longer_chain_or_a_new_start_of_the_re_run() {
        let mut h = held(&[1]);
        h.report(key(1), vec![row(1, 5, 5, 0)], at(1_000));
        for s in 2..50 {
            h.report(key(1), vec![row(1, 20_000, 20_000 - s as u64, 0)], at(s * 1_000));
            assert_eq!(next(&mut h, s * 1_000), Next::Wait, "{s} s");
        }
        h.report(key(1), vec![row(1, 20_000, 0, 10)], at(50_000));
        for s in 51..90 {
            let r = MergeRow { restarts: 1, ..row(1, 20_000, 0, 900_000 - s as u64) };
            h.report(key(1), vec![r], at(s * 1_000));
            assert_eq!(next(&mut h, s * 1_000), Next::Wait, "{s} s");
        }
    }

    /// Two chains of one player, one of them reported: the other is fetched.
    #[test]
    fn a_report_holds_only_the_chains_it_names() {
        let mut h = held(&[1, 2]);
        h.report(key(1), vec![row(1, 5_000, 0, 700)], at(1_000));
        assert_eq!(next(&mut h, 1_000), Next::Wait);
        assert_eq!(next(&mut h, 2_000), FETCH);
        assert_eq!(h.chains(), [chain(1)].into(), "the other is asked for");
        assert_eq!(next(&mut h, 2_100), Next::Wait);
    }

    /// The reporter leaves: everyone left is asked once before history is fetched, since one that had the work all along
    /// never reported it.
    #[test]
    fn with_its_reporter_gone_a_chain_is_asked_of_everyone_once() {
        let mut h = held(&[1]);
        h.report(key(1), vec![row(1, 5_000, 0, 700)], at(1_000));
        assert_eq!(next(&mut h, 1_000), Next::Wait);
        h.retain(&[key(2)]);
        assert_eq!(
            h.next(&[key(2)], &BTreeSet::new(), Some(Frame(9_000)), at(2_000)),
            Next::Take { from: vec![key(2)], at_least: None }
        );
        assert_eq!(h.take_ended(false), Some(FETCH));
        // Alone, there is nobody to ask.
        let mut h = held(&[1]);
        h.report(key(1), vec![row(1, 5_000, 0, 700)], at(1_000));
        assert_eq!(next(&mut h, 1_000), Next::Wait);
        h.retain(&[]);
        assert_eq!(h.next(&[], &BTreeSet::new(), None, at(2_000)), FETCH);
    }

    /// A member that said done and offered less isn't asked for it again until its row changes.
    #[test]
    fn a_world_that_falls_short_is_not_asked_for_again() {
        let mut h = held(&[1]);
        h.report(key(1), vec![done(1, 5_000, 5_000)], at(1_000));
        h.report(key(2), vec![row(1, 5_000, 0, 700)], at(1_000));
        assert_eq!(next(&mut h, 1_000), Next::Take { from: vec![key(1)], at_least: Some(Frame(9_000)) });
        h.fell_short(key(1), chain(1));
        assert_eq!(h.take_ended(false), None);
        h.report(key(1), vec![done(1, 5_000, 5_000)], at(12_000));
        assert_eq!(next(&mut h, 12_000), Next::Wait, "the same row again");
        h.report(key(1), vec![done(1, 5_010, 5_010)], at(13_000));
        assert_eq!(next(&mut h, 13_000), Next::Take { from: vec![key(1)], at_least: Some(Frame(9_000)) });
    }

    /// The player drops again half-way through sending: once no reporter has had more for 30 s, the end asked for is what
    /// they have, and not while one of them still gets some.
    #[test]
    fn a_chain_left_unfinished_is_wanted_as_far_as_anyone_has_it() {
        let none = BTreeSet::new();
        let mut h = held(&[1]);
        assert_eq!(h.wanted(chain(1), 5_000, &none, at(0)), 5_000);
        h.report(key(1), vec![row(1, 5_000, 2_000, 0)], at(1_000));
        h.report(key(2), vec![row(1, 5_000, 1_500, 0)], at(1_000));
        assert_eq!(h.wanted(chain(1), 5_000, &none, at(30_900)), 5_000);
        h.report(key(2), vec![row(1, 5_000, 1_400, 0)], at(20_000));
        assert_eq!(h.wanted(chain(1), 5_000, &none, at(31_000)), 5_000, "member 2 still got some");
        h.report(key(1), vec![done(1, 5_000, 3_000)], at(49_000));
        assert_eq!(h.wanted(chain(1), 5_000, &none, at(50_000)), 3_600);
        assert_eq!(h.wanted(chain(1), 3_000, &none, at(50_000)), 3_000, "never past the end");
    }

    /// Whom a reported kick takes out is worked out by the fold's rules: an admin's takes out the kicked player, another's
    /// takes out its author.
    #[test]
    fn a_reported_kick_counts_only_as_far_as_its_author_may_kick() {
        let keys = TestKeys::new(77, 3);
        let (a, b, c) = (keys.key(0), keys.key(1), keys.key(2));
        for (role, out) in [(ROLE_ADMIN | 1, c), (1, b)] {
            let mut from_b = EntryBuilder::new(&keys, 1);
            let kick = Remove { key: c, reason: RemoveReason::Admin }.encode();
            let kick = from_b.next(Class::Protocol, Frame(50), kick);
            let other = from_b.next(Class::Input, Frame(51), Bytes::from_static(b"x"));
            let mut h = Holds::default();
            h.below_base(from_b.chain(), b, Frame(0), Frame(100 * HZ), HZ, at(0));
            let members = vec![kick.clone(), other];
            let mut rows = vec![MergeRow { author: b, chain: from_b.chain(), members, ..row(1, 9, 0, 9) }];
            let mut forged = rows.clone();
            h.check(&mut forged, |_| false);
            assert!(forged[0].members.is_empty(), "no signature holds");
            h.check(&mut rows, |_| true);
            assert_eq!(rows[0].members, vec![kick.clone()]);
            h.report(a, rows.clone(), at(0));
            h.check(&mut rows, |_| panic!("checked already"));
            // Lacked (`have` false), and vouched for by someone else or not.
            let settle = |h: &mut Holds, have: bool, vouched: bool| {
                let s = Settle { base: Some(Frame(100 * HZ)), rate_hz: HZ, now: at(0) };
                h.settle_members(s, |_| have, |_, _| vouched);
            };
            settle(&mut h, false, false);
            assert_eq!(h.reported_members(), std::slice::from_ref(&kick));
            assert!(h.taken_out(&GovTable::default()).is_empty());
            let table = GovTable::of_rights(Frame(0), [(a, ROLE_ADMIN | 1), (b, role), (c, 1)]);
            assert_eq!(h.taken_out(&table), [out].into(), "role {role:#x}");
            // The reporter goes. While another present member's receipts reach it, it stands; once nobody has it, not.
            settle(&mut h, false, false);
            assert_eq!(h.reported_members(), std::slice::from_ref(&kick), "a report names it");
            h.retain(&[c]);
            settle(&mut h, false, true);
            assert_eq!(h.taken_out(&table), [out].into(), "someone still has it");
            let mut in_world = Holds { kicks: h.kicks.clone(), ..Holds::default() };
            settle(&mut in_world, true, true);
            assert!(in_world.reported_members().is_empty(), "this member's world has it");
            settle(&mut h, false, false);
            assert!(h.reported_members().is_empty() && h.taken_out(&table).is_empty());
        }
    }

    /// (Found by @design-reviewer) Member 1 makes up players and kicks by them, stamped at the domain's start, a new one in
    /// every report. A member that was there from the start goes by none of them. A joiner does for as long as the span it
    /// lacks, ten minutes at the most, however many there are; and it keeps only what the newest report names. Red with no limit: it
    /// never signs or serves a world again. Red with the base left out: nor does anyone else, and nobody can join.
    #[test]
    fn made_up_kicks_stop_nobody_for_long() {
        let keys = TestKeys::new(78, 1);
        // The base, in seconds after the start, and for how long the kicks count there.
        for (base, long) in [(0, 0), (100, 100), (7_200, 600)] {
            let mut h = Holds::default();
            for s in 0..700u32 {
                let mut nobody = EntryBuilder::restarted(&keys, 0, s);
                let kick = nobody.next(
                    Class::Protocol,
                    Frame(0),
                    Remove { key: key(5), reason: RemoveReason::Admin }.encode(),
                );
                let (author, chain) = (kick.entry.author, kick.entry.chain);
                let now = at(i64::from(s) * 1_000);
                h.report(key(1), vec![MergeRow { author, chain, members: vec![kick], ..row(1, 9, 0, 9) }], now);
                h.settle_members(Settle { base: Some(Frame(base * HZ)), rate_hz: HZ, now }, |_| false, |_, _| false);
                assert_eq!(h.kicks.len(), 1, "{s} s: only the newest report's");
                let counts = h.reported_members().len();
                assert_eq!(counts, usize::from(s < long), "base at {base} s, {s} s");
            }
        }
    }

    /// A kick someone else vouches for stands past the limit, and one on a chain held back counts wherever it is stamped.
    #[test]
    fn a_kick_others_vouch_for_stands() {
        let keys = TestKeys::new(79, 2);
        let mut b = EntryBuilder::new(&keys, 1);
        let kick = b.next(Class::Protocol, Frame(50), Remove { key: key(5), reason: RemoveReason::Admin }.encode());
        let chain = kick.entry.chain;
        let mut h = Holds::default();
        h.report(key(1), vec![MergeRow { author: keys.key(1), chain, members: vec![kick], ..row(1, 9, 0, 9) }], at(0));
        let count = |h: &mut Holds, base: u64, s: i64, vouched: bool| {
            let settle = Settle { base: Some(Frame(base)), rate_hz: HZ, now: at(s * 1_000) };
            h.settle_members(
                settle,
                |_| false,
                |_, named| {
                    assert_eq!(*named, [key(1)].into());
                    vouched
                },
            );
            h.reported_members().len()
        };
        assert_eq!(count(&mut h, 60, 0, false), 1);
        assert_eq!(count(&mut h, 60, 29, false), 1);
        assert_eq!(count(&mut h, 60, 30, false), 0, "30 s at the least, and no more");
        assert_eq!(count(&mut h, 60, 31, true), 1);
        assert_eq!(count(&mut h, 50, 31, true), 0, "not below the base");
        h.below_base(chain, keys.key(1), Frame(10), Frame(50), HZ, at(31_000));
        assert_eq!(count(&mut h, 50, 31, true), 1, "its chain is held back");
    }

    /// The round of asking everyone waits for a frame to ask at, up to 10 s.
    #[test]
    fn a_last_round_waits_for_a_frame_to_ask_at() {
        for comes in [true, false] {
            let mut h = held(&[1]);
            h.report(key(1), vec![row(1, 5_000, 0, 700)], at(1_000));
            assert_eq!(next(&mut h, 1_000), Next::Wait);
            h.retain(&[key(2)]);
            let ask = |h: &mut Holds, bound: Option<Frame>, ms: i64| h.next(&[key(2)], &BTreeSet::new(), bound, at(ms));
            assert_eq!(ask(&mut h, None, 2_000), Next::Wait);
            assert_eq!(ask(&mut h, None, 11_900), Next::Wait);
            let (bound, ms) = if comes { (Some(Frame(9_000)), 11_950) } else { (None, 12_000) };
            assert_eq!(ask(&mut h, bound, ms), Next::Take { from: vec![key(2)], at_least: None }, "comes {comes}");
        }
    }
}
