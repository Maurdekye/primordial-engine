//! (Regions, step 4; `101-way-out-of-a-standstill.md`) The way out if nothing settles any more though everybody is connected: all of them begin
//! anew together from one frame, without leaving the game. This says when a player signs what for it; when it counts and from which frame, F, on
//! follows from the entries alone ([`pe_world::stands`]).
//!
//! - **"Nothing settles here"** is signed once this player's settled frame hasn't moved for [`STANDS`]. That counts anew once a return of this player's has
//!   gone in, but only once until something settles: returns that go in one after the other and don't help would put it off for good. If somebody else's has, or anybody has gone over to another world, at least [`LEFT`] of it is left: settling needs up to two minutes then
//!   even when all is well. Not all of it anew: this player learns of it late, from what the others state next, and it would take well over five
//!   minutes after a few of these. A going over counts once for each player until the settled frame moves: a machine that is always too slow goes over
//!   again and again, and nobody would ever sign. So does somebody else's return: that goes by what they stated last, which may go back and forth
//!   (@chunks-reviewer). What settles while the settled frame falls further and further behind doesn't count either ([`BEHIND`]).
//! - **At that moment** everybody is heard, nobody is held back (each of them for some minutes at most: [`crate::clocks::Clocks::is_over`]), and nobody has begun to join within the last [`JOINS`]. No return of this player's is
//!   on its way: each looks at their own, and nothing counts without them. Whoever has just come in signs as soon as all others have.
//! - **Whoever is going over to the others' world** counts as not there: they have let go of their own part, so there is nothing of theirs to wait for. Often they are
//!   stuck just because nothing settles (@engine-architect).
//! - **It stands until it is taken back:** just before something would settle here after all. It is signed again if what it names has changed.
//! - **"Not yet"** says whoever could sign but for a return of their own, for [`NOT_YET`] at most. After that they sign all the same. Said more than
//!   [`crate::clocks::OUT`] after they were heard again it means that their return is going in, and then the others wait for them for longer.
//! - **"I'm at it"** says whoever still has to build a script that runs, once a minute, for as long as that takes ([`Stands::Busy`]). Nothing settles because of them, and it will: so nobody signs meanwhile, and the time counts anew
//!   once they are through. Else a build of four minutes had everybody begin anew after three, and what the script had done was gone for all.
//! - **It goes on without somebody** whose game hangs: connected, but it has said neither for [`HANGS`] since this player signed
//!   ([`pe_world::World::hangs_from`]), and what it states as settled stands as long. Else somebody who settles, and does nothing just then, would be
//!   left out.
//! - **If something could settle but doesn't** for [`COULD`], that holds up nobody's signature any longer. Once a later frame than those could, this player's own word is all that is in the way, and
//!   it is taken back: the others settle by then and never sign, so it would stand for good (`l45-1291b`).
//! - **After two beginnings in a row** without anything settling, whoever has another world than whoever stays goes to theirs ([`crate::way_out`]). So does whoever hasn't got to F
//!   [`BEGINS`] after they knew of it. They know of it by the log too ([`Heard`]): a machine that steps old frames again has it in its world only once it is through with them, which took up to
//!   seven minutes. Whoever is still coming in then has nothing to lose, and comes in once more after [`COMES_IN`]: what they began with is from before F.
//! - **Once it counts** this player's version is saved, if this is a home, and at F they read [`LINE`].
//!
//! `Sim` does what this says; there is no I/O here.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::{CellKey, Frame, HostTime, MemberKey};
use pe_world::stands::{HANGS_S, JOINS_S, LastAct, NOT_YET_S, Stands, Why};

use crate::clocks::{LAST, OUT, OUT_GOING_IN};

/// How long the settled frame has to stand.
pub const STANDS: Duration = Duration::from_secs(180);
/// How much of that is left at least after somebody else's return, or once anybody has gone over.
pub const LEFT: Duration = Duration::from_secs(120);
/// How long somebody who is joining keeps the others from signing. After that they count as not there.
pub const JOINS: Duration = Duration::from_secs(JOINS_S);
/// How long nothing settles for whoever has just come in before they sign with the others: what they came with has to be looked through first.
pub const LOOKS: Duration = Duration::from_secs(5);
/// How often "not yet" is said, and for how long.
pub const SAYS: Duration = Duration::from_secs(60);
pub const NOT_YET: Duration = Duration::from_secs(NOT_YET_S);
/// After how long somebody who says nothing is gone on without.
pub const HANGS: Duration = Duration::from_secs(HANGS_S);
/// How long ago somebody may have been heard last through somebody else to count as heard.
pub const HEARD: Duration = Duration::from_secs(15);
/// How long until a player signs again because what they named has changed.
pub const AGAIN: Duration = Duration::from_secs(30);
/// How far the settled frame may be behind the present for each step of it to count. Beyond that only one does that brings it closer.
pub const BEHIND: Duration = Duration::from_secs(120);
/// Over how long the closest is taken.
const CLOSER: Duration = Duration::from_secs(60);
/// How long something may be about to settle before it counts for nothing.
pub const COULD: Duration = Duration::from_secs(60);
/// How long whoever knows of F may take to get there.
pub const BEGINS: Duration = Duration::from_secs(300);
/// The same for whoever is still coming in.
pub const COMES_IN: Duration = Duration::from_secs(60);
/// How long an entry may take to show in the world before it is signed once more.
const SHOWS: Duration = Duration::from_secs(2);
/// How long somebody's word that they are at it counts after they said it last.
pub const BUSY: Duration = Duration::from_secs(150);
/// How long a script has to be missing before anybody says that they are at it: most are built sooner.
const BUILDS: Duration = Duration::from_secs(10);

/// What the player reads at F.
pub const LINE: &str = "The game has put your worlds together again. Things may jump.";

/// What the author reads whose edits are gone with the version of a place that counted.
pub fn lost_line(edits: usize) -> String {
    match edits {
        1 => "One change you made just before that isn't there any more.".to_string(),
        n => format!("{n} changes you made just before that aren't there any more."),
    }
}

/// Somebody else who is in the game.
#[derive(Clone, Debug)]
pub struct Other {
    pub who: MemberKey,
    /// Over a link of this machine's or somebody else's.
    pub heard: bool,
    /// They are away, or something they did apart isn't in yet.
    pub held: bool,
    /// They have been so for too long: nobody waits for them any more.
    pub over: bool,
    /// By what they state, they aren't one with somebody yet.
    pub returns: bool,
    /// Their part has ended, and they don't go on yet.
    pub ended: bool,
    /// For how long they have been joining.
    pub joins: Option<Duration>,
    /// Their "nothing settles here" stands.
    pub signed: bool,
    /// They have said lately that they are at something that nothing settles without ([`BUSY`]).
    pub busy: bool,
    /// By what is signed, this player may name them as somebody whose game hangs, with their last action.
    pub hangs: Option<LastAct>,
    /// What their newest statement calls settled.
    pub settled: Option<Frame>,
}

impl Other {
    /// Whether nothing begins anew without their word: whoever is joining is waited for as well, for a while.
    pub fn is_waited_for(&self) -> bool {
        !self.ended && self.joins.is_none_or(|time| time < JOINS)
    }
}

/// What there is to see on a tick.
#[derive(Clone, Debug)]
pub struct Seen<'a> {
    /// The present, and up to where all is settled here.
    pub at: Frame,
    pub settled: Frame,
    /// The frame this player's actions are stamped with now, and how many there are in a second. It may be far ahead of `at`.
    pub stamp: Frame,
    pub hz: u32,
    pub others: &'a [Other],
    /// A return of this player's is planned, worked on or being put in; how many have gone in.
    pub returns: bool,
    pub went_in: u64,
    /// For how long somebody who is heard has been apart from this player, the longest of them, and whether a return of theirs is going in.
    pub apart: Option<Duration>,
    pub goes_in: bool,
    /// Whether this player's world stays whatever happens ([`crate::way_out::stays`]).
    pub stays: bool,
    /// This player's part has ended, and they don't go on yet.
    pub goes_over: bool,
    /// The newest frame that could settle here now, were it not for this player's word.
    pub could_settle: Option<Frame>,
    /// This player's own signature stands.
    pub signed: bool,
    /// The places they are in but don't have, in order, and those that they have only as a guess.
    pub lacks: &'a [CellKey],
    pub guesses: &'a [CellKey],
    /// F, the newest there was.
    pub begins: Option<Frame>,
    /// What the log alone says of it ([`Heard::begins`]).
    pub heard: Option<Frame>,
    /// This player is still coming in.
    pub comes_in: bool,
    /// From which frame on this machine lacks what a script did that it still has to build.
    pub builds: Option<Frame>,
}

/// What everybody has signed for a new beginning by the log, whatever this player's world has come to.
#[derive(Debug, Default)]
pub struct Heard {
    /// Up to which frame it was read.
    to: Frame,
    /// The last word of each that counts for the next beginning, when it was said, and since when it stands that nothing settles, if it does.
    said: BTreeMap<MemberKey, (Frame, Option<Frame>)>,
    /// F, until this player's world has come to it.
    begins: Option<Frame>,
    /// The last one that it did come to.
    begun: Option<Frame>,
}

impl Heard {
    /// Reads what is stamped up to `to`, which is some seconds ago: a word that is a moment late would change what the others' say. `lately`: so many frames are read once more, for what came later still.
    /// `there`: all whose word it takes; `me`: whoever plays here, unless they are still coming in, when nobody waits for them.
    pub fn read<'a>(
        &mut self,
        (from, to): (Frame, Frame),
        (lately, after): (u64, u64),
        there: &[MemberKey],
        entries: impl Fn(Frame) -> &'a [pe_seams::SignedEntry],
    ) {
        for f in self.to.0.saturating_sub(lately).max(from.0)..=to.0 {
            for e in entries(Frame(f)) {
                let Some(pe_world::Input::Stands(what)) = pe_world::Input::decode(&e.entry.payload) else { continue };
                let was = self.said.get(&e.entry.author).copied();
                if was.is_some_and(|(at, _)| Frame(f) <= at) || self.begun.is_some_and(|b| Frame(f) < b) {
                    continue;
                }
                // Of what was said before F nothing stands after it.
                let same = was.filter(|(at, _)| self.begins.is_none_or(|b| *at >= b || Frame(f) < b));
                let since = same.and_then(|(_, since)| since).unwrap_or(Frame(f));
                let stands = matches!(what, Stands::Still { .. }).then_some(since);
                self.said.insert(e.entry.author, (Frame(f), stands));
            }
            let still = |k: &MemberKey| self.said.get(k).and_then(|(_, since)| *since);
            if self.begins.is_none()
                && !there.is_empty()
                && let Some(last) =
                    there.iter().map(still).collect::<Option<Vec<_>>>().and_then(|all| all.into_iter().max())
            {
                self.begins = Some(Frame(last.0 + after));
            }
        }
        self.to = self.to.max(to);
    }

    /// What this player's world knows: from when on all began anew last, and up to where all is settled. If it is settled past F and that world knows of none there never was one: somebody had taken their word back.
    pub fn is_known(&mut self, begun: Option<Frame>, settled: Frame) {
        // The log may have found none, as when somebody's game hung: what was said before it is over all the same.
        if let Some(b) = begun.filter(|b| Some(*b) > self.begun) {
            self.said.retain(|_, (at, _)| *at >= b);
            self.begun = Some(b);
            self.begins = self.begins.filter(|f| *f > b);
        } else if self.begins.is_some_and(|f| settled >= f) {
            self.begins = None;
        }
    }

    /// From when on all begin anew, or somewhat later if somebody who is coming in was still waited for.
    pub fn begins(&self) -> Option<Frame> {
        self.begins
    }
}

/// What is to be done now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Do {
    pub sign: Option<Stands>,
    /// It counts: this player's version is to be saved before F.
    pub save: bool,
    /// F has come: what becomes of this player's edits is looked at from here on. And whether they read [`LINE`].
    pub begins: Option<Frame>,
    pub says: bool,
    /// This player's game goes on in the world of whoever stays: whether only if theirs is another one.
    pub goes: Option<bool>,
}

/// How each of the others was at the last look.
#[derive(Clone, Copy, Debug, Default)]
struct Was {
    apart: bool,
    ended: bool,
}

#[derive(Debug, Default)]
pub struct Standstill {
    came: Option<HostTime>,
    /// The latest frame that was ever settled here, and since when the time counts.
    settled: Frame,
    since: Option<HostTime>,
    went_in: u64,
    /// When a return of this player's was on its way last.
    returned: Option<HostTime>,
    goes_over: bool,
    /// Those whose going over has counted since the settled frame moved; `None` is this player.
    went_over: BTreeSet<Option<MemberKey>>,
    was: BTreeMap<MemberKey, Was>,
    /// Those whose return has counted since the settled frame moved.
    came_back: BTreeSet<MemberKey>,
    /// What each states as settled, and since when it is the same.
    states: BTreeMap<MemberKey, (Option<Frame>, HostTime)>,
    /// The last entry that was signed for this, when, and its stamp.
    signed: Option<(Stands, HostTime, Frame)>,
    /// The first "not yet" since the settled frame moved.
    not_yet: Option<HostTime>,
    /// Since when a script has been missing here.
    builds: Option<HostTime>,
    /// How far behind the present the settled frame was each time it moved in the last minute, and at least the last time.
    behind: std::collections::VecDeque<(HostTime, u64)>,
    /// Whether a return of this player's that went in, or a signature taken back, has counted since then.
    anew_for: (bool, bool),
    /// For how long something could have settled since then, and the last look at that.
    could: Duration,
    /// The newest one that could while this player hadn't signed.
    could_at: Option<Frame>,
    looked: Option<HostTime>,
    /// How often all began anew since then.
    begun_since: u32,
    /// The last F that was saved for, and the last that has come.
    saved: Option<Frame>,
    knows: Option<HostTime>,
    /// Since when they have known of one by the log that their world hasn't come to.
    heard: Option<HostTime>,
    begun: Option<Frame>,
    begun_at: Option<HostTime>,
}

impl Standstill {
    /// One tick.
    pub fn next(&mut self, seen: &Seen<'_>, now: HostTime) -> Do {
        if self.came.is_none() {
            // What the others did before this player came is none of theirs.
            (self.came, self.since, self.went_in) = (Some(now), Some(now), seen.went_in);
            (self.saved, self.begun) = (seen.begins, seen.begins.filter(|f| *f <= seen.at));
        }
        self.look(seen, now);
        let mut to_do = Do { sign: self.sign(seen, now), ..Do::default() };
        if let Some(what) = &to_do.sign {
            match what {
                Stands::NotYet => _ = self.not_yet.get_or_insert(now),
                Stands::Still { .. } | Stands::Busy { .. } => {}
                // It isn't to be signed again in the next moment.
                Stands::TakenBack if !self.anew_for.1 => (self.since, self.anew_for.1) = (Some(now), true),
                Stands::TakenBack => {}
            }
            self.signed = Some((what.clone(), now, seen.stamp));
        }
        // A late entry may still move F by some seconds, before it has come or just after: that is the same one.
        let same = self.begun_at.is_some_and(|at| now < at.plus(AGAIN));
        to_do.save = seen.begins > self.saved && self.saved <= self.begun && !same;
        if seen.begins != self.saved {
            self.knows = Some(now);
        }
        self.saved = seen.begins;
        if let Some(f) = seen.begins.filter(|f| *f <= seen.at && Some(*f) > self.begun) {
            (to_do.begins, to_do.says) = (Some(f), !same);
            (self.begun, self.begun_at, self.since, self.signed) = (Some(f), Some(now), Some(now), None);
            self.not_yet = None;
            self.begun_since += u32::from(!same);
        }
        let past = |since: Option<HostTime>, time: Duration| since.is_some_and(|s| now >= s.plus(time));
        let is_late = seen.heard.is_some_and(|f| seen.stamp >= f && seen.begins.is_none_or(|b| b < f));
        self.heard = self.heard.or(Some(now)).filter(|_| is_late);
        let begins = if seen.comes_in { COMES_IN } else { BEGINS };
        if !seen.stays && (seen.begins > self.begun && past(self.knows, BEGINS) || past(self.heard, begins)) {
            to_do.goes = Some(false);
        } else if !seen.stays && self.begun_since >= 2 && past(self.since, STANDS) {
            to_do.goes = Some(true);
        }
        to_do
    }

    /// What has changed since the last tick, and whether the time counts anew.
    fn look(&mut self, seen: &Seen<'_>, now: HostTime) {
        let went =
            self.looked.replace(now).map_or(Duration::ZERO, |at| Duration::from_secs_f64(now.secs_since(at).max(0.0)));
        if seen.could_settle.is_some() && !self.is_signed(seen) {
            self.could += went;
            self.could_at = self.could_at.max(seen.could_settle);
        } else if !self.anew_for.1 && seen.could_settle > self.could_at {
            // Not one of those that never did: everything fits again since, and only this player's word is in the way. Once that is taken back what is stamped after it settles.
            // Once until something does: where settling is minutes behind each frame that fits is a later one, but from before the word was taken back, and nobody's would ever stand (@chunks-reviewer).
            (self.could, self.could_at) = (Duration::ZERO, seen.could_settle);
        }
        if seen.settled > self.settled {
            // What falls and comes up to there again hasn't got any further.
            self.settled = seen.settled;
            let behind = seen.at.0.saturating_sub(seen.settled.0);
            // Closer than at any time in the last minute: one that falls behind by jumps comes a little closer in between.
            let least = self.behind.iter().map(|(_, b)| *b).min().unwrap_or(0);
            self.behind.push_back((now, behind));
            while self.behind.len() > 1 && self.behind.front().is_some_and(|(at, _)| now >= at.plus(CLOSER)) {
                self.behind.pop_front();
            }
            if behind <= least.max(BEHIND.as_secs() * u64::from(seen.hz)) {
                (self.since, self.not_yet) = (Some(now), None);
                (self.anew_for, self.could, self.begun_since) = ((false, false), Duration::ZERO, 0);
                self.went_over.clear();
                self.came_back.clear();
            }
        }
        if seen.returns {
            self.returned = Some(now);
        }
        self.builds = seen.builds.map(|_| self.builds.unwrap_or(now));
        if seen.builds.is_some() || seen.others.iter().any(|o| o.busy) {
            // What waits for them alone isn't stuck.
            self.since = Some(now);
        }
        if seen.went_in != self.went_in && !self.anew_for.0 {
            (self.since, self.anew_for.0) = (Some(now), true);
        }
        let mut leaves = false;
        let mut went = Vec::new();
        if self.goes_over && !seen.goes_over {
            went.push(None);
        }
        (self.went_in, self.goes_over) = (seen.went_in, seen.goes_over);
        self.was.retain(|k, _| seen.others.iter().any(|o| o.who == *k));
        self.states.retain(|k, _| seen.others.iter().any(|o| o.who == *k));
        for o in seen.others {
            let is = Was { apart: o.held || o.returns, ended: o.ended };
            let was = self.was.insert(o.who, is).unwrap_or(is);
            leaves |= was.apart && !is.apart && self.came_back.insert(o.who);
            if was.ended && !is.ended {
                went.push(Some(o.who));
            }
            let states = self.states.entry(o.who).or_insert((o.settled, now));
            if states.0 != o.settled {
                *states = (o.settled, now);
            }
        }
        for who in went {
            leaves |= self.went_over.insert(who);
        }
        if leaves {
            self.since = self.since.max(Some(HostTime(now.0 - (STANDS - LEFT).as_nanos() as i64)));
        }
    }

    /// Whether this player's word that nothing settles stands. One that their world hasn't come to yet counts already: a machine that is minutes behind would sign it again every two seconds.
    fn is_signed(&self, seen: &Seen<'_>) -> bool {
        match &self.signed {
            Some((what @ (Stands::Still { .. } | Stands::TakenBack), _, stamp)) if seen.at < *stamp => {
                *what != Stands::TakenBack
            }
            _ => seen.signed,
        }
    }

    /// Those whose game hangs. With two players it takes whoever doesn't stay some minutes longer ([`pe_world::stands::ALONE_S`]).
    fn hang(&self, seen: &Seen<'_>, now: HostTime) -> Vec<(MemberKey, LastAct)> {
        let hangs = |o: &&Other| {
            let stands = self.states.get(&o.who).is_some_and(|(_, since)| now >= since.plus(HANGS));
            stands && !o.signed && !o.ended && o.joins.is_none()
        };
        let named = seen.others.iter().filter(hangs).filter_map(|o| Some((o.who, o.hangs?)));
        named.collect::<BTreeMap<_, _>>().into_iter().collect()
    }

    fn sign(&self, seen: &Seen<'_>, now: HostTime) -> Option<Stands> {
        // The last one may not show in the world yet.
        let lately = |time: Duration| self.signed.as_ref().is_some_and(|(_, at, _)| now < at.plus(time));
        if lately(SHOWS) {
            return None;
        }
        // All have signed. Nothing can be changed about that until F, and just after it the last signature may still be seen.
        if seen.begins > self.begun || self.begun_at.is_some_and(|at| now < at.plus(LOOKS)) {
            return None;
        }
        if let Some(from) = seen.builds.filter(|f| *f <= seen.stamp) {
            // Also if this player had signed before: that word is over with this one.
            let long = self.builds.is_some_and(|since| now >= since.plus(BUILDS));
            let said = self.signed.as_ref().is_some_and(|(what, ..)| matches!(what, Stands::Busy { .. }));
            let is_there = !seen.goes_over && !seen.others.is_empty();
            return (is_there && long && !(said && lately(SAYS))).then_some(Stands::Busy { from, why: Why::Script });
        }
        let without = self.hang(seen, now);
        let still =
            Stands::Still { lacks: seen.lacks.to_vec(), guesses: seen.guesses.to_vec(), without: without.clone() };
        // What could settle and doesn't for a minute says nothing any more.
        let would_settle = seen.could_settle.is_some() && self.could < COULD;
        if self.is_signed(seen) {
            if would_settle {
                return Some(Stands::TakenBack);
            }
            if self.heard.is_some() {
                return None;
            }
            let changed = self.signed.as_ref().is_none_or(|(what, ..)| *what != still);
            return (changed && !lately(AGAIN)).then_some(still);
        }
        if seen.goes_over || self.heard.is_some() {
            return None;
        }
        let is_there = |o: &&Other| !o.ended && without.iter().all(|(k, _)| *k != o.who);
        let there: Vec<&Other> = seen.others.iter().filter(is_there).collect();
        // Nobody to begin anew with.
        if seen.others.is_empty() {
            return None;
        }
        // Their return is still going in, long after the others stopped waiting for any other: they are to know that, or they begin anew without them.
        let late = seen.apart.is_some_and(|ran| ran >= OUT);
        if late && seen.goes_in && seen.apart.is_some_and(|ran| ran < OUT_GOING_IN + LAST) {
            return (!lately(SAYS)).then_some(Stands::NotYet);
        }
        let has_past = |since: Option<HostTime>, time: Duration| since.is_some_and(|s| now >= s.plus(time));
        let all_signed = || {
            let mut in_it = there.iter().filter(|o| o.joins.is_none()).peekable();
            in_it.peek().is_some() && in_it.all(|o| o.signed)
        };
        let is_new = !has_past(self.came, STANDS) && has_past(self.since, LOOKS);
        if !has_past(self.since, STANDS) && !(is_new && all_signed()) {
            return None;
        }
        // Whoever is at something for longer than that doesn't get anywhere with it either.
        let too_long = has_past(self.not_yet, NOT_YET) || seen.apart.is_some_and(|ran| ran >= OUT + LAST);
        // One that came to nothing is followed by the next one, which is planned some seconds later.
        let returns = self.returned.is_some_and(|at| now < at.plus(crate::way_out::NEXT_ONE));
        if returns && !too_long {
            // Said now it would mean that it is going in.
            return (!lately(SAYS) && !late).then_some(Stands::NotYet);
        }
        // Whoever has a return of theirs on its way doesn't sign, and nothing counts without them. So that isn't gone by here:
        // what others state of it may be old, and then it would keep everybody.
        let may = |o: &&Other| (o.over || o.heard && !o.held) && o.joins.is_none_or(|t| t >= JOINS);
        (!would_settle && there.iter().all(may)).then_some(still)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    fn at(secs: u64) -> HostTime {
        HostTime(1_000_000_000 * secs as i64)
    }

    /// One player's machine as it sees the others.
    #[derive(Default)]
    struct One {
        still: Standstill,
        settled: u64,
        returns: bool,
        goes_over: bool,
        went_in: u64,
        would_settle: bool,
        /// Which frame it is that would.
        could: u64,
        apart: Option<u64>,
        goes_in: bool,
        /// Their world is so many seconds behind.
        lags: u64,
        lacks: Vec<CellKey>,
        /// Their game does nothing.
        hangs: bool,
        signed: Option<u64>,
        since: Option<u64>,
        without: Vec<MemberKey>,
        not_yet: Option<u64>,
        /// Their machine builds a script that runs, and when they said so last.
        builds: bool,
        busy: Option<u64>,
        did: Vec<(u64, &'static str)>,
    }

    /// A small game, a second at a time. What is signed is known to all at once, and counts as the entries say.
    struct Game {
        now: u64,
        of: BTreeMap<MemberKey, One>,
        begins: Option<u64>,
        /// Who is seen like that by all others.
        #[allow(clippy::type_complexity, reason = "it is only written here")]
        see: Box<dyn Fn(u64, &mut Other)>,
    }

    impl Game {
        fn new(who: &[MemberKey]) -> Game {
            let of = who.iter().map(|k| (*k, One::default())).collect();
            Game { now: 0, of, begins: None, see: Box::new(|_, _| {}) }
        }

        fn one(&mut self, who: MemberKey) -> &mut One {
            self.of.get_mut(&who).expect("they are in")
        }

        fn others(&self, me: &MemberKey) -> Vec<Other> {
            let others = self.of.iter().filter(|(k, _)| *k != me);
            let mut all: Vec<Other> = others
                .map(|(k, o)| Other {
                    who: *k,
                    heard: true,
                    held: false,
                    over: false,
                    returns: o.returns,
                    ended: o.goes_over,
                    joins: None,
                    signed: o.signed.is_some(),
                    busy: o.busy.is_some_and(|at| self.now < at + BUSY.as_secs()),
                    hangs: self.hangs(me, k).then_some((Frame(0), 1, pe_seams::EntryRef(pe_seams::Hash([0; 32])))),
                    settled: Some(Frame(o.settled)),
                })
                .collect();
            all.iter_mut().for_each(|o| (self.see)(self.now, o));
            all
        }

        /// Ten minutes since `by` signed and `who` said something ([`pe_world::World::hangs_from`]).
        fn hangs(&self, by: &MemberKey, who: &MemberKey) -> bool {
            let said = self.of[who].not_yet.max(self.of[who].busy).unwrap_or(0);
            self.of[by].since.is_some_and(|s| self.now >= s.max(said) + HANGS_S)
        }

        /// Until `until`, with `each` before every second.
        fn run(&mut self, until: u64, mut each: impl FnMut(&mut Game)) {
            while self.now < until {
                self.now += 1;
                each(self);
                let keys: Vec<MemberKey> = self.of.keys().copied().collect();
                for me in keys {
                    let (others, now, begins) = (self.others(&me), self.now, self.begins);
                    let o = self.one(me);
                    if o.hangs {
                        continue;
                    }
                    let lacks = o.lacks.clone();
                    let seen = Seen {
                        at: Frame(now - o.lags.min(now)),
                        settled: Frame(o.settled),
                        stamp: Frame(now),
                        hz: 1,
                        others: &others,
                        returns: o.returns,
                        went_in: o.went_in,
                        apart: o.apart.map(Duration::from_secs),
                        goes_in: o.goes_in,
                        stays: me == A,
                        goes_over: o.goes_over,
                        could_settle: o.would_settle.then_some(Frame(o.could)),
                        signed: o.signed.is_some_and(|at| at + o.lags <= now),
                        lacks: &lacks,
                        guesses: &[],
                        begins: begins.map(Frame),
                        heard: None,
                        comes_in: false,
                        builds: o.builds.then_some(Frame(1)),
                    };
                    let to_do = o.still.next(&seen, at(now));
                    match to_do.sign {
                        Some(Stands::Still { without, .. }) => {
                            o.did.push((now, "signs"));
                            o.since = o.signed.and(o.since).or(Some(now));
                            (o.signed, o.without) = (Some(now), without.iter().map(|(k, _)| *k).collect());
                        }
                        Some(Stands::TakenBack) => {
                            o.did.push((now, "takes it back"));
                            o.signed = None;
                        }
                        Some(Stands::NotYet) => {
                            o.did.push((now, "not yet"));
                            o.not_yet = Some(now);
                        }
                        Some(Stands::Busy { .. }) => {
                            o.did.push((now, "at it"));
                            (o.busy, o.signed) = (Some(now), None);
                        }
                        None => {}
                    }
                    if to_do.save {
                        o.did.push((now, "saves"));
                    }
                    if to_do.says {
                        o.did.push((now, "begins"));
                    }
                    if let Some(only_if) = to_do.goes {
                        o.did.push((now, if only_if { "goes if theirs is another" } else { "goes" }));
                    }
                }
                self.counts();
            }
        }

        fn counts(&mut self) {
            if self.begins.is_some_and(|f| f > self.now) {
                return;
            }
            if self.begins == Some(self.now) {
                self.of.values_mut().for_each(|o| o.settled = self.now);
                return;
            }
            let joins = |k: &MemberKey| {
                let any = self.of.keys().find(|o| *o != k).copied().unwrap_or(*k);
                self.others(&any).iter().any(|o| o.who == *k && o.joins.is_some())
            };
            let without = |k: &MemberKey| {
                let by = self.of.values().filter(|o| o.signed.is_some() && o.without.contains(k)).count();
                let long = self.of.values().all(|o| {
                    !o.without.contains(k)
                        || o.since.is_some_and(|s| self.now >= s + HANGS_S + pe_world::stands::ALONE_S)
                });
                2 * by > self.of.len() || 2 * by == self.of.len() && (self.of[&A].without.contains(k) || long)
            };
            let needed: Vec<&One> =
                self.of.iter().filter(|(k, o)| !joins(k) && !without(k) && !o.goes_over).map(|(_, o)| o).collect();
            if !needed.is_empty() && needed.iter().all(|o| o.signed.is_some()) {
                self.begins = Some(self.now + 5);
                self.of.values_mut().for_each(|o| o.signed = None);
            }
        }

        fn did(&self, who: MemberKey, what: &str) -> Vec<u64> {
            self.of[&who].did.iter().filter(|(_, w)| *w == what).map(|(t, _)| *t).collect()
        }
    }

    /// All sign after three minutes, save before F, and read one line at F. What settles once more in between counts anew. Red without the
    /// three minutes, and with a line for each.
    #[test]
    fn it_steps_in_after_three_minutes() {
        let mut g = Game::new(&[A, B, C]);
        g.run(300, |g| {
            if g.now == 100 {
                g.of.values_mut().for_each(|o| o.settled = 50);
            }
        });
        for k in [A, B, C] {
            assert_eq!(g.did(k, "signs"), [280], "{:?}", g.of[&k].did);
            assert_eq!(g.did(k, "saves").len(), 1);
            assert_eq!(g.did(k, "begins"), [285]);
        }
        // It stands again, and it steps in again.
        g.run(500, |_| {});
        assert_eq!(g.did(A, "begins").len(), 2, "{:?}", g.of[&A].did);
        assert_eq!(g.did(A, "saves").len(), 2);
    }

    /// Two of three stand, and the third one settles: nobody goes on without them, however long that is and however quiet they are. Red if what
    /// they state as settled isn't looked at.
    #[test]
    fn nobody_goes_on_without_somebody_who_settles() {
        let mut g = Game::new(&[A, B, C]);
        g.run(2_000, |g| g.one(C).settled = g.now);
        assert!(!g.did(A, "signs").is_empty() && g.did(C, "signs").is_empty());
        assert_eq!((g.begins, g.of[&A].without.clone()), (None, vec![]));
    }

    /// During a return that takes five minutes and gets in, nor within three minutes after it. C says "not yet" once a minute. Red without
    /// looking at returns, and if it doesn't count anew once one is in.
    #[test]
    fn a_long_return_is_let_be() {
        let mut g = Game::new(&[A, B, C]);
        g.run(660, |g| {
            let on = (100..400).contains(&g.now);
            if g.one(C).returns && !on {
                g.one(C).went_in += 1;
            }
            g.one(C).returns = on;
        });
        assert_eq!(g.begins.map(|f| f >= 400 + 180), Some(true), "{:?}", g.of[&C].did);
        let said = g.did(C, "not yet");
        assert!((3..=5).contains(&said.len()) && said.windows(2).all(|w| w[1] - w[0] >= 60), "{said:?}");
        assert_eq!(g.did(A, "begins"), [585]);
    }

    /// One that never ends keeps the others for six minutes at most, and nobody goes on without somebody who says "not yet". Red without that limit.
    #[test]
    fn a_return_without_end_holds_nobody_up_for_good() {
        let mut g = Game::new(&[A, B, C]);
        g.run(700, |g| g.one(C).returns = g.now >= 10);
        assert_eq!(g.did(C, "begins").len(), 1, "{:?}", g.of[&C].did);
        assert!((180 + 360..600).contains(&g.did(A, "begins")[0]) && g.of[&A].without.is_empty());
    }

    /// Once somebody has gone over at least two minutes are left. But a machine that is always too slow goes over every two minutes, and it
    /// steps in all the same (@chunks-reviewer). Red if each time counts, and if none does.
    #[test]
    fn going_over_counts_once() {
        let mut g = Game::new(&[A, B, C]);
        g.run(400, |g| g.one(C).goes_over = (100..150).contains(&g.now));
        assert_eq!(g.did(A, "begins"), [275], "{:?}", g.of[&A].did);

        let mut g = Game::new(&[A, B, C]);
        g.run(600, |g| g.one(C).goes_over = g.now % 120 > 90);
        assert!(g.did(A, "begins").first().is_some_and(|t| *t < 360), "{:?}", g.of[&A].did);
    }

    /// One is going over and gets no start, since nothing settles: the others don't wait for them, also if there is only one other. They themselves say
    /// nothing meanwhile. Red if they count as there, for whoever looks at who is heard and for whoever goes over.
    #[test]
    fn nobody_waits_for_whoever_goes_over() {
        for who in [&[A, B, C][..], &[A, C]] {
            let mut g = Game::new(who);
            g.see = Box::new(|_, o| o.heard = o.who != C);
            g.run(240, |g| g.one(C).goes_over = g.now >= 10);
            assert_eq!(g.did(A, "begins"), [186], "{:?}", g.of[&A].did);
            assert!(g.of[&C].did.iter().all(|(_, what)| *what == "saves" || *what == "begins"), "{:?}", g.of[&C].did);
        }
    }

    /// Nobody signs while somebody isn't heard, or is held back, or has just begun to join. Whoever has been joining for longer holds nobody up,
    /// nor does a newcomer every two minutes. Red with each of the four left out.
    #[test]
    fn everybody_has_to_be_there() {
        let whole: [fn(&mut Other); 3] =
            [|o| o.heard = false, |o| o.held = true, |o| o.joins = Some(Duration::from_secs(30))];
        for how in whole {
            let mut g = Game::new(&[A, B, C]);
            g.see = Box::new(move |_, o| {
                if o.who == C {
                    how(o);
                }
            });
            g.run(400, |_| {});
            assert_eq!((g.did(A, "signs").len(), g.begins), (0, None));
        }
        let mut g = Game::new(&[A, B, C]);
        g.see = Box::new(|now, o| {
            if o.who == C {
                o.joins = Some(Duration::from_secs(now));
            }
        });
        g.one(C).hangs = true;
        g.run(200, |_| {});
        assert_eq!(g.did(A, "begins"), [186]);

        let mut g = Game::new(&[A, B, C]);
        g.see = Box::new(|now, o| {
            if o.who == C && now % 120 < 20 {
                o.joins = Some(Duration::from_secs(now % 120));
            }
        });
        g.run(260, |_| {});
        assert_eq!(g.did(A, "begins").len(), 1, "{:?}", g.of[&A].did);
    }

    /// Whoever comes in while the others wait signs with them, without three minutes of their own, and reads nothing of an earlier F. Red
    /// with the three minutes for them too.
    #[test]
    fn a_newcomer_signs_with_the_others() {
        let mut g = Game::new(&[A, B]);
        g.run(170, |_| {});
        g.of.insert(C, One::default());
        g.run(200, |_| {});
        assert_eq!(g.did(C, "signs").len(), 1, "{:?}", g.of[&C].did);
        assert!(g.did(A, "begins").first().is_some_and(|t| *t <= 192), "{:?}", g.of[&A].did);

        let mut g = Game::new(&[A, B]);
        (g.now, g.begins) = (500, Some(400));
        g.run(510, |_| {});
        assert_eq!(g.of[&A].did, []);
    }

    /// If something would settle after all, the signature is taken back first, and the three minutes count anew. Red without either.
    #[test]
    fn it_is_taken_back_before_anything_settles() {
        let mut g = Game::new(&[A, B]);
        g.one(B).returns = true;
        g.run(400, |g| g.one(A).would_settle = g.now >= 200 && g.now < 210);
        let did = &g.of[&A].did;
        assert_eq!(did[..2], [(181, "signs"), (200, "takes it back")], "{did:?}");
        assert_eq!(did[2], (380, "signs"));
        assert_eq!(did.len(), 3);
    }

    /// Something could settle again and again, and never does. The first time the three minutes count anew, and after a minute of it nobody waits for it any more. Red without either limit.
    #[test]
    fn what_could_settle_and_never_does_holds_nobody_up() {
        let mut g = Game::new(&[A, B]);
        g.run(700, |g| g.one(A).would_settle = g.now >= 150);
        assert!(g.did(A, "begins").first().is_some_and(|t| *t <= 220), "{:?}", g.of[&A].did);
        let mut g = Game::new(&[A, B]);
        g.one(B).returns = true;
        g.run(900, |g| g.one(A).would_settle = g.now >= 200 && g.now % 10 < 5);
        assert!(g.did(A, "takes it back").len() <= 1, "{:?}", g.of[&A].did);
    }

    /// (`l45-1291b`) A frame from before A's "not yet" could settle for more than a minute and mustn't. Then A signs, and only after that do later frames fit. The others settle, so they never sign: A's word is
    /// taken back, or A would settle nothing any more. Once only for each later frame. Red if what could settle before that says nothing for good.
    #[test]
    fn a_word_is_taken_back_once_a_later_frame_could_settle() {
        let mut g = Game::new(&[A, B]);
        g.one(B).returns = true;
        g.run(600, |g| {
            let now = g.now;
            let a = g.one(A);
            (a.would_settle, a.could) = ((60..130).contains(&now) || now >= 300, if now < 300 { 50 } else { 290 });
        });
        assert_eq!(g.did(A, "signs").first(), Some(&181), "{:?}", g.of[&A].did);
        assert_eq!(g.did(A, "takes it back"), [300], "{:?}", g.of[&A].did);
    }

    /// (@chunks-reviewer) Everybody still settles, but falls further and further behind. A later frame fits every second, and never one from after a word was taken back. So each takes theirs back once at most, or
    /// they never all stand together, and nobody begins anew. Red if each later frame has a word taken back.
    #[test]
    fn all_who_fall_behind_begin_anew_though_later_frames_fit() {
        let all = [(A, 0), (B, 1), (C, 3)];
        let mut g = Game::new(&[A, B, C]);
        g.run(1200, |g| {
            let now = g.now;
            for (who, less) in all {
                let o = g.one(who);
                let fits = (now - now / 5).saturating_sub(less);
                let from = o.did.iter().rev().find(|(_, what)| *what == "takes it back").map_or(0, |(at, _)| at + 5);
                if o.signed.is_none() && fits >= from {
                    o.settled = o.settled.max(fits);
                }
                (o.would_settle, o.could) = (fits > o.settled, fits);
            }
        });
        for (who, _) in all {
            assert!(!g.did(who, "begins").is_empty(), "{:?}", g.of[&who].did);
        }
    }

    /// (`h45-2`) B's world is minutes behind the present, so what they signed shows only then. It is signed once. Red if it is signed again every two seconds.
    #[test]
    fn whoever_is_far_behind_signs_once() {
        let mut g = Game::new(&[A, B]);
        g.one(A).returns = true;
        g.one(B).lags = 100;
        g.run(300, |_| {});
        assert_eq!(g.did(B, "signs"), [181], "{:?}", g.of[&B].did);
    }

    /// Returns of one's own go in every minute and don't help. Only the first one counts. Red if each does.
    #[test]
    fn a_return_of_one_s_own_counts_once() {
        let mut g = Game::new(&[A, B]);
        g.run(400, |g| g.of.values_mut().for_each(|o| o.went_in = g.now / 60));
        assert_eq!(g.did(A, "signs"), [240], "{:?}", g.of[&A].did);
    }

    /// Now and then a frame settles, and settling falls further and further behind. While it is less than two minutes behind each step counts, and so does what catches up. Red if each step counts.
    #[test]
    fn settling_that_falls_behind_counts_for_nothing() {
        let mut g = Game::new(&[A, B]);
        g.run(700, |g| g.of.values_mut().for_each(|o| o.settled = g.now / 100));
        assert!(g.did(A, "begins").first().is_some_and(|t| *t < 420), "{:?}", g.of[&A].did);
        // By jumps, with small steps closer in between.
        let mut g = Game::new(&[A, B]);
        g.now = 1_000;
        g.run(1_500, |g| {
            let behind = 200 + (g.now - 1_000) / 2 - (g.now - 1_000) % 20 / 4;
            let now = g.now;
            g.of.values_mut().for_each(|o| o.settled = o.settled.max(now - behind));
        });
        assert!(!g.did(A, "signs").is_empty(), "{:?}", g.of[&A].did);
        for far in [false, true] {
            let mut g = Game::new(&[A, B]);
            g.now = 1_000;
            // From far behind it comes closer, a second in ten.
            g.run(1_600, |g| {
                let behind = if far { 400 - ((g.now - 1_000) / 10).min(200) } else { 100 };
                g.of.values_mut().for_each(|o| o.settled = g.now / 60 * 60 - behind);
            });
            assert!(g.did(A, "signs").is_empty(), "{far}: {:?}", g.of[&A].did);
        }
    }

    /// C has been apart for longer than anybody waits for them: the others sign, and don't before. Red if whoever is held back always keeps them.
    #[test]
    fn nobody_waits_for_good_for_somebody_who_is_apart() {
        let mut g = Game::new(&[A, B, C]);
        g.see = Box::new(|now, o| (o.held, o.heard, o.over) = (o.who == C, o.who != C, o.who == C && now >= 400));
        g.one(C).hangs = true;
        g.run(1_100, |_| {});
        assert_eq!(g.did(A, "signs").first(), Some(&400));
        assert!(g.did(A, "begins").first().is_some_and(|t| *t <= 1_040), "{:?}", g.of[&A].did);
    }

    /// Whoever's return is still going in after five minutes says so once a minute, also when nothing has stood for three. If it isn't, they don't say it any more, and sign a minute later. Red
    /// without either.
    #[test]
    fn whose_return_is_going_in_says_so() {
        let mut g = Game::new(&[A, B]);
        g.run(640, |g| {
            let now = g.now;
            g.of.values_mut().for_each(|o| o.settled = now.saturating_sub(5));
            (g.one(B).apart, g.one(B).goes_in, g.one(B).returns) = (Some(now), true, true);
        });
        assert_eq!(g.did(B, "not yet"), [300, 360, 420, 480, 540], "{:?}", g.of[&B].did);
        let mut g = Game::new(&[A, B]);
        g.run(400, |g| (g.one(B).apart, g.one(B).returns) = (Some(g.now), true));
        assert_eq!((g.did(B, "not yet"), g.did(B, "signs")), (vec![181, 241], vec![360]), "{:?}", g.of[&B].did);
    }

    /// All begin anew twice and nothing settles: three minutes later whoever has another world goes, but not whoever stays. And whoever knows of F and isn't there after five minutes. Red without
    /// either.
    #[test]
    fn whom_a_new_beginning_doesn_t_help_goes() {
        let see = |still: &mut Standstill, now: u64, at_: u64, begins: Option<u64>, stays: bool| {
            hears(still, now, at_, begins, stays, None, false)
        };
        for stays in [false, true] {
            let mut s = Standstill::default();
            let begins = |now: u64| (now >= 200).then_some(if now >= 400 { 405 } else { 205 });
            let first = (1..900).find_map(|now| Some((now, see(&mut s, now, now, begins(now), stays)?)));
            assert_eq!(first, (!stays).then_some((585, true)));
            let mut s = Standstill::default();
            let begins = |now: u64| (now >= 200).then_some(205);
            let first = (1..900).find_map(|now| Some((now, see(&mut s, now, now.min(204), begins(now), stays)?)));
            assert_eq!(first, (!stays).then_some((500, false)));
        }
    }

    /// (`h45-2`, `l46-1001d`) By the log all begin anew at 205, and this player's world knows nothing of it, or only later. Red if only the world is asked.
    #[test]
    fn whoever_s_world_doesn_t_get_to_a_new_beginning_goes() {
        let goes = |comes_in: bool, there: u64| {
            let mut s = Standstill::default();
            (1..900).find(|now| {
                let begins = (*now >= there).then_some(205);
                hears(&mut s, *now, *now, begins, false, (*now >= 200).then_some(205), comes_in).is_some()
            })
        };
        assert_eq!([goes(false, 2_000), goes(true, 2_000)], [Some(505), Some(265)]);
        assert_eq!([goes(false, 400), goes(true, 240)], [None, None]);
        // It turned out that there was none: nobody goes, and whoever had signed can take that back meanwhile.
        let mut s = Standstill::default();
        let gone = (1..900)
            .any(|now| hears(&mut s, now, now, None, false, (200..400).contains(&now).then_some(205), false).is_some());
        assert!(!gone);
    }

    /// Somebody is just joining while the others sign, and one of these takes it back before the joining one counts for gone: there was no beginning. Red if they aren't waited for.
    #[test]
    fn whoever_is_just_joining_is_waited_for() {
        let g = Game::new(&[A, B]);
        let mut o = g.others(&A).remove(0);
        assert!(o.is_waited_for());
        for (secs, waits) in [(0, true), (59, true), (60, false)] {
            o.joins = Some(Duration::from_secs(secs));
            assert_eq!(o.is_waited_for(), waits, "{secs}");
        }
        (o.joins, o.ended) = (None, true);
        assert!(!o.is_waited_for());
    }

    /// What the log says goes by each one's last word. Red if one that was taken back counts, and if one from before a beginning counts for the next.
    #[test]
    fn the_log_says_when_all_begin_anew() {
        use pe_seams::test_util::TestKeys;
        let keys = TestKeys::new(3, 2);
        let still = || Stands::Still { lacks: vec![], guesses: vec![], without: vec![] };
        let signs = |f: u64, who: usize, what: Stands| {
            let entry = pe_seams::Entry {
                line: pe_world::preset::m1_line(),
                author: keys.key(who),
                chain: pe_seams::ChainId::default(),
                seq: 1,
                prev: None,
                nonce: None,
                domain: pe_seams::DomainId::default(),
                stamp: Frame(f),
                class: pe_seams::Class::Input,
                payload: pe_world::Input::Stands(what).encode().into(),
                places: Vec::new(),
            };
            pe_seams::SignedEntry { entry, sig: pe_seams::Signature([0; 64]) }
        };
        // `real`: from when on all did begin anew; `settled`: up to where it settles if they didn't.
        let says = |all: &[(u64, usize, Stands)], there: &[usize], real: &[u64], settled: u64| {
            let mut by: BTreeMap<u64, Vec<pe_seams::SignedEntry>> = BTreeMap::new();
            for (f, who, what) in all {
                by.entry(*f).or_default().push(signs(*f, *who, what.clone()));
            }
            let there: Vec<MemberKey> = there.iter().map(|i| keys.key(*i)).collect();
            let mut h = Heard::default();
            let mut all = Vec::new();
            for to in (0..1_000).step_by(60) {
                h.read((Frame(10), Frame(to)), (100, 5), &there, |f| by.get(&f.0).map_or(&[][..], |e| &e[..]));
                // The world comes to a real one some time later, and settles past one that never was.
                let come = h.begins().filter(|b| to > b.0 + 100);
                let real = come.filter(|b| real.contains(&b.0));
                h.is_known(real, Frame(if come.is_some() && real.is_none() { settled } else { 0 }));
                all.extend(h.begins().filter(|b| all.last() != Some(&b.0)).map(|b| b.0));
            }
            all
        };
        assert_eq!(says(&[(100, 0, still()), (170, 1, still())], &[0, 1], &[175], 0), [175]);
        assert_eq!(says(&[(100, 0, still())], &[0, 1], &[], 0), [0; 0]);
        assert_eq!(
            says(&[(5, 0, still()), (170, 1, still())], &[0, 1], &[], 0),
            [0; 0],
            "from before this player came"
        );
        let back = [(100, 0, still()), (120, 0, Stands::TakenBack), (170, 1, still()), (300, 0, still())];
        assert_eq!(says(&back, &[0, 1], &[305], 0), [305]);
        // Whoever takes it back later than all had said so: it settles past that one, and then the last one's word counts anew.
        let late =
            [(100, 0, still()), (170, 1, still()), (174, 0, Stands::TakenBack), (500, 0, still()), (501, 1, still())];
        assert_eq!(says(&late, &[0, 1], &[505], 200), [175, 505]);
        let twice = [(100, 0, still()), (170, 1, still()), (400, 1, still()), (500, 0, still())];
        assert_eq!(says(&twice, &[0, 1], &[175, 505], 0), [175, 505]);
        // Player 1's game hung, so the others began anew at 400 without them. Red if what player 0 had said before that still counts.
        let mut h = Heard::default();
        let entries = |all: &[(u64, usize)]| -> BTreeMap<u64, Vec<pe_seams::SignedEntry>> {
            all.iter().map(|(f, who)| (*f, vec![signs(*f, *who, still())])).collect()
        };
        let there = [keys.key(0), keys.key(1)];
        let by = entries(&[(100, 0), (500, 1)]);
        let read = |h: &mut Heard, to: u64| {
            h.read((Frame(10), Frame(to)), (10, 5), &there, |f| by.get(&f.0).map_or(&[][..], |e| &e[..]))
        };
        read(&mut h, 300);
        h.is_known(Some(Frame(400)), Frame(0));
        read(&mut h, 600);
        assert_eq!(h.begins(), None);
    }

    /// What is to be done with whoever sees this: whether they go.
    fn hears(
        still: &mut Standstill,
        now: u64,
        at_: u64,
        begins: Option<u64>,
        stays: bool,
        heard: Option<u64>,
        comes_in: bool,
    ) -> Option<bool> {
        {
            let seen = Seen {
                at: Frame(at_),
                settled: Frame(0),
                stamp: Frame(now),
                hz: 1,
                others: &[],
                returns: false,
                went_in: 0,
                apart: None,
                goes_in: false,
                stays,
                goes_over: false,
                could_settle: None,
                signed: false,
                lacks: &[],
                guesses: &[],
                begins: begins.map(Frame),
                heard: heard.map(Frame),
                comes_in,
                builds: None,
            };
            still.next(&seen, at(now)).goes
        }
    }

    /// One of three takes 40 minutes to build a script, and nothing settles meanwhile. They say so once a minute, nobody signs that nothing settles, and nobody begins anew, not at once after it either. If their game hangs in the middle
    /// of it, the two others go on without it as without any other. Red without that word: after three minutes all began anew.
    #[test]
    fn nobody_begins_anew_while_somebody_builds_a_script() {
        for hangs in [false, true] {
            let mut g = Game::new(&[A, B, C]);
            g.run(2_400, |g| {
                let now = g.now;
                let c = g.one(C);
                (c.builds, c.hangs) = (now > 10, hangs && now > 600);
            });
            let said = g.did(C, "at it");
            assert_eq!(said[..3], [21, 81, 141], "{said:?}");
            if hangs {
                let signs = g.did(A, "signs")[0];
                assert!((600 + 150..600 + 150 + 200).contains(&signs), "{signs}");
                // The first time: C hangs on, so it stands again after that.
                let begins = g.did(A, "begins");
                assert!(begins.first().is_some_and(|f| (signs + HANGS_S..1_800).contains(f)), "{begins:?}");
                continue;
            }
            assert_eq!((g.begins, g.did(A, "signs"), g.did(B, "signs")), (None, vec![], vec![]));
            // It is built, and settles after a minute.
            g.one(C).builds = false;
            g.run(2_460, |_| {});
            g.of.values_mut().for_each(|o| o.settled = 2_460);
            g.run(2_600, |g| {
                let now = g.now;
                g.of.values_mut().for_each(|o| o.settled = now);
            });
            assert_eq!(g.begins, None);
        }
    }

    /// A game that hangs: the two others go on without it ten minutes after they have signed. Of two players whoever stays does too, and the other one five minutes later. Red without that, and with
    /// two if either may at once.
    #[test]
    fn whose_game_hangs_is_gone_on_without() {
        let mut g = Game::new(&[A, B, C]);
        g.one(C).hangs = true;
        g.run(900, |_| {});
        // Three minutes, ten more, and what they named is signed again.
        assert_eq!(g.did(A, "begins").len(), 1, "{:?}", g.of[&A].did);
        assert!((780..=820).contains(&g.did(A, "begins")[0]));
        assert_eq!(g.of[&A].without, [C]);

        // Of two the one who stays, and the other one five minutes later.
        let mut g = Game::new(&[A, B]);
        g.one(B).hangs = true;
        g.run(900, |_| {});
        assert_eq!((g.did(A, "begins").len(), &g.of[&A].without[..]), (1, &[B][..]));
        let mut g = Game::new(&[A, B]);
        g.one(A).hangs = true;
        g.run(1_200, |_| {});
        let first = g.did(B, "begins")[0];
        assert!((1_080..1_140).contains(&first) && g.of[&B].without == [A], "{:?}", g.of[&B].did);
    }

    /// What a signature names has to be so at F: it is signed again if that has changed, at most every half a minute, and no more once all
    /// have. Red without that, and without the half a minute.
    #[test]
    fn it_is_signed_again_if_what_it_names_has_changed() {
        let place = |n: i128| CellKey { level: 0, c: [n, 0, 0] };
        let mut g = Game::new(&[A, B]);
        g.one(B).returns = true;
        g.run(300, |g| g.one(A).lacks = vec![place(i128::from(g.now))]);
        let signs = g.did(A, "signs");
        assert_eq!(signs, [181, 211, 241, 271]);

        // B signs a minute after its return came to nothing, at 358, and A would be due again at 361.
        let mut g = Game::new(&[A, B]);
        g.run(363, |g| {
            g.one(B).returns = g.now < 299;
            g.one(A).lacks = vec![place(i128::from(g.now))];
        });
        assert_eq!((g.did(B, "signs"), g.begins), (vec![358], Some(363)));
        assert_eq!(g.did(A, "signs").last(), Some(&331));
    }

    /// A late entry moves F by some seconds, before it has come and after: one version is saved, and one line read. Red with one for each.
    #[test]
    fn a_later_frame_is_the_same_beginning() {
        let mut still = Standstill::default();
        let mut see = |now: u64, begins: Option<u64>| {
            let seen = Seen {
                at: Frame(now),
                settled: Frame(0),
                stamp: Frame(now),
                hz: 1,
                others: &[],
                returns: false,
                went_in: 0,
                apart: None,
                goes_in: false,
                stays: true,
                goes_over: false,
                could_settle: None,
                signed: false,
                lacks: &[],
                guesses: &[],
                begins: begins.map(Frame),
                heard: None,
                comes_in: false,
                builds: None,
            };
            let d = still.next(&seen, at(now));
            (d.save, d.begins.map(|f| f.0), d.says)
        };
        assert_eq!(see(1, None), (false, None, false));
        assert_eq!(see(10, Some(15)), (true, None, false));
        assert_eq!(see(12, Some(17)), (false, None, false));
        assert_eq!(see(17, Some(17)), (false, Some(17), true));
        assert_eq!(see(18, Some(20)), (false, None, false));
        assert_eq!(see(20, Some(20)), (false, Some(20), false));
        // Taken back, and signed again later.
        assert_eq!(see(100, Some(105)), (true, None, false));
        assert_eq!(see(101, Some(20)), (false, None, false));
        assert_eq!(see(300, Some(305)), (true, None, false));
        assert_eq!(see(310, Some(305)), (false, Some(305), true));
    }

    /// Somebody else's return goes in: at least two minutes are left here as well, though they say nothing of it. But only once: what they state of it may go back and
    /// forth without end. Red if only this player's own does, and if each time counts.
    #[test]
    fn somebody_else_s_return_counts_too() {
        let mut g = Game::new(&[A, B, C]);
        g.see = Box::new(|now, o| o.held = o.who == C && (100..150).contains(&now));
        g.run(340, |_| {});
        assert_eq!(g.did(A, "signs"), [270]);

        let mut g = Game::new(&[A, B, C]);
        g.see = Box::new(|now, o| o.returns = o.who == C && now % 100 >= 90);
        g.run(340, |_| {});
        assert_eq!(g.did(A, "signs").len(), 1, "{:?}", g.of[&A].did);
    }

    /// What the others do doesn't start the three minutes again, or it takes five and more after a return whose end is known late (`l46-960a`): two are left after the last one,
    /// and an early one changes nothing. Red if all of it counts anew, and if nothing is left.
    #[test]
    fn two_minutes_are_left_after_what_the_others_did() {
        // Until when B's return is on its way, and C goes over; when A signs.
        for (b, c, signs) in [(40, 50, 181), (170, 20, 290), (100, 178, 298), (100, 170, 290)] {
            let mut g = Game::new(&[A, B, C]);
            g.see = Box::new(move |now, o| o.returns = o.who == B && (5..b).contains(&now));
            g.run(320, |g| g.one(C).goes_over = (5..c).contains(&g.now));
            assert_eq!(g.did(A, "signs").first(), Some(&signs), "{b}, {c}: {:?}", g.of[&A].did);
        }
    }

    #[test]
    fn the_author_reads_how_much_is_gone() {
        assert!(lost_line(1).starts_with("One change"));
        assert!(lost_line(3).starts_with("3 changes"));
    }
}
