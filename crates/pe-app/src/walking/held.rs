//! What waits while a place's frame is being stepped again (@chunks-reviewer, @engine-architect).
//!
//! Whoever lacks places asks for them as of the newest frame of which they have a state that counts. What comes goes in there, and all since is stepped again beside the game.
//! While that runs no later state counts, so that frame stays the newest: with more asked for as of it, each answer would begin the same once more, and nothing would settle for
//! as long as anything is lacking (case 31: sixteen times back to the same frame, 27 s).
//!
//! So as long as something is stepped again from a frame, nothing more is asked for as of that one or a later one, and answers as of such a frame wait and go in together after it.
//! Only what this player stands on or could touch next, and hasn't got at all, is asked for and goes in at once.
//! A place that this player is only about to be in is asked for as of one frame all the while ([`super::Aim`]), so waiting would bring no later one: there the questions go on, and only what comes waits.
//! It is for [`HELD_FOR`] or [`ROUNDS`] rounds of stepping, whichever is longer: where something else has it all stepped again without end, what is lacking still comes. And it is over once a round hasn't got ahead for
//! [`LONGEST`]. Not by the time alone: a round
//! can take longer than that on a slow PC, and then what waited went in during each of them and began the next one from the same frame, so that frame could never be stated, and nobody's changes settled (case 45,
//! `l45-843`: 21 times in 105 s, with rounds of 10 s; found by @diverge-eng).
//!
//! Once a long round is over, what waited is as of a frame that lies as far back as that round began. Put in there, it began one just as long again, and since every later state had come without it, whatever was
//! asked for next was as of that frame once more: 3,000 steps three times over, in which nobody's changes settled (case 45, `l45-1043d`, `l45-1042e`). So if a state much newer than an answer counts by then, the
//! answer is dropped and what it brought is asked for anew, as of that one ([`Held::let_go_of_old`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::CellsProof;
use pe_seams::presence::walking::{CellAsk, Says, Zone};
use pe_seams::statement::Lack;
use pe_seams::{CellKey, Frame, HostTime, LineId, MemberKey};

use super::{lies_in, those_in};

/// Questions and answers go all the same once they have waited for so long, and so many rounds have begun meanwhile. With two of them it ends by itself: whatever goes in during one has the next one
/// begun, and nothing goes in during that.
pub(super) const HELD_FOR: Duration = Duration::from_secs(5);
const ROUNDS: u64 = 2;
/// And so they do once a round hasn't got ahead for so long: one that falls further and further behind, on a machine slower than the game, never ends, nor does one that begins anew within itself each time
/// somebody's action comes late (@chunks-reviewer). One that does get ahead is left alone, however long it takes: in case 46 they took up to 250 s (`l46-843`).
const LONGEST: Duration = Duration::from_secs(120);
/// It has got ahead if it is closer to the present than ever before by this part of what it had left, and by [`A_GAIN`] at least. So one that would take more than ten minutes at its pace doesn't (@engine-architect).
const PART: u64 = 5;
/// A second of steps.
const A_GAIN: u64 = 60;
/// An answer that has waited is dropped if a state counts by then that is so many seconds of steps newer: to step them again takes longer than to ask once more.
const OLD: u64 = 4;
/// How long such an old answer waits for a newer state to count, once nothing is stepped again any more. However many rounds begin in that time.
const LINGERS: Duration = Duration::from_secs(3);
/// What was dropped once and came again goes in, however old. After so long that's forgotten.
const DROPPED: Duration = Duration::from_secs(60);
/// The largest cube with all in it that still counts as something near: 128 m.
const NEAR_CUBE: i32 = -3;

/// What somebody gave, as it came.
#[derive(Clone, Debug)]
pub(super) struct Answer {
    /// The world it is of. In another one it is nothing.
    pub line: LineId,
    pub from: MemberKey,
    pub at: Frame,
    pub zone: Zone,
    pub cells: Vec<(CellAsk, Says)>,
    pub proof: Option<CellsProof>,
    pub arrival: Bytes,
    /// Those of them that whoever gave them says are others by now.
    pub changed: BTreeSet<CellKey>,
}

impl Answer {
    /// Whether it brings `ask`, or says that this player's own is right.
    fn has(&self, ask: &CellAsk) -> bool {
        let is =
            |a: &CellAsk| a.cell == ask.cell && (a.within || !ask.within) || a.within && lies_in(&ask.cell, &a.cell);
        self.cells.iter().any(|(a, says)| matches!(says, Says::Here(_) | Says::Same) && is(a))
    }
}

/// What is stepped again beside the game at a tick.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Again {
    /// From where on, if it is.
    pub from: Option<Frame>,
    /// How often that has begun by now.
    pub round: u64,
    /// How many steps it has left until it is at the present.
    pub left: u64,
}

/// Since when something has waited without a break.
#[derive(Clone, Copy, Debug)]
struct Wait {
    since: HostTime,
    /// Which round of stepping again it was then.
    from_round: u64,
    /// When the round that runs last got ahead, which one that is, and how much it had left then.
    ahead: (HostTime, Again),
}

impl Wait {
    fn new(now: HostTime, again: Again) -> Wait {
        Wait { since: now, from_round: again.round, ahead: (now, again) }
    }

    /// Whether it is over, at a tick at which it is stepped again like this.
    fn is_over(&mut self, now: HostTime, again: Again) -> bool {
        let (at, was) = self.ahead;
        // Always against the closest it has been: one that falls back time and again only makes good what it had.
        if again.round != was.round || again.left + (was.left / PART).max(A_GAIN) <= was.left {
            self.ahead = (now, again);
        } else if now >= at.plus(LONGEST) {
            return true;
        }
        now >= self.since.plus(HELD_FOR) && again.round >= self.from_round + ROUNDS
    }
}

/// See the module.
#[derive(Debug, Default)]
pub(super) struct Held {
    answers: Vec<Answer>,
    /// From where on it is stepped again, as long as that counts here.
    from: Option<Frame>,
    waits: Option<Wait>,
    /// How it was stepped again at the beginning of this tick.
    again: Again,
    /// What is lacking is asked for as of the same frame until all of it is here, whatever is stepped again.
    one_frame: bool,
    /// Something near went in at once in this tick: all of it is stepped again after that anyway, so whatever waits goes with it.
    goes_along: bool,
    /// What wasn't here at all at the last look, and is near the player.
    near: BTreeSet<CellKey>,
    /// The places of answers that were dropped, and when: the next answer with one of them goes in, however old.
    dropped: BTreeMap<CellKey, HostTime>,
    /// Since when something old waits for a newer state to count, and up to which frame it is old.
    lingers: Option<(HostTime, Frame)>,
    /// Why each old one that waits here wasn't dropped at the last look, by who gave it and as of when. For the log.
    stayed: BTreeMap<(MemberKey, Frame), &'static str>,
    /// Whatever comes waits, as if everything were stepped again without end.
    #[cfg(test)]
    pub stays: bool,
}

impl Held {
    /// The beginning of a tick. `asks_at`: as of when what is lacking is asked for. Whether what waited until now goes on: then all that is lacking is to be looked for anew first, or it would be asked for as of
    /// the old frame.
    pub fn begin(&mut self, now: HostTime, again: Again, asks_at: Frame) -> bool {
        self.again = again;
        let is_over = self.waits.as_mut().is_some_and(|w| w.is_over(now, again));
        self.from = again.from.filter(|_| !is_over);
        self.goes_along = false;
        let waits = self.asks_wait(asks_at) || self.answers.iter().any(|a| self.waits(a.at));
        let goes_on = self.waits.is_some() && !waits;
        self.waits = waits.then(|| self.waits.unwrap_or_else(|| Wait::new(now, again)));
        goes_on
    }

    /// Once nothing is stepped again any more from its frame or before: what waited and is from long before `present` is dropped if `newest`, the newest frame of which a state counts here, is that much later too. Then what it brought is
    /// asked for anew as of that one. How many went, and how many places they had.
    ///
    /// If no newer state counts yet, it waits for one a little longer ([`LINGERS`]). No place is dropped twice in a row, or whoever has it all stepped again without end would never get it. Only what those gave
    /// who can be asked again (`is_there`): it may be the only copy there is (@chunks-reviewer, @engine-architect). And not what is asked for as of one frame all the while.
    ///
    /// The next round mostly waits already as a long one ends, and begins near the present. What is from before that is as old as ever, and goes by its age like any other (@engine-architect; case 46,
    /// `l46-1116a`: 194 s old it went in, for a round of 285 s). What that round does cover waits for it, however old, and holds nothing else up: a long one would let next to nothing be asked for
    /// otherwise (@chunks-reviewer).
    pub fn let_go_of_old(
        &mut self,
        now: HostTime,
        (newest, present): (Frame, Frame),
        hz: u64,
        is_there: &dyn Fn(&MemberKey) -> bool,
    ) -> (usize, usize) {
        self.dropped.retain(|_, at| now < at.plus(DROPPED));
        let since = self.lingers.take().map(|(since, _)| since);
        self.stayed.clear();
        if self.answers.is_empty() {
            return (0, 0);
        }
        let from = self.again.from;
        let covered = |a: &Answer| from.is_some_and(|from| from <= a.at);
        let is_old = |a: &Answer, at: Frame| a.at.0 + OLD * hz <= at.0;
        for a in self.answers.iter().filter(|a| is_old(a, present)) {
            let why = match () {
                _ if self.one_frame => "all is asked for as of that frame",
                _ if covered(a) => "it has waited for too long",
                _ if !is_there(&a.from) => "whoever gave it can't be asked again",
                _ if a.cells.iter().any(|(c, _)| self.dropped.contains_key(&c.cell)) => "it was dropped once already",
                _ => "no state that is much newer counts yet",
            };
            self.stayed.insert((a.from, a.at), why);
        }
        if self.one_frame || self.answers.iter().all(covered) {
            // The time goes on while the next round runs.
            self.lingers = since.map(|since| (since, Frame(0)));
            return (0, 0);
        }
        let may_go = |a: &Answer, dropped: &BTreeMap<CellKey, HostTime>| {
            let is_new = !a.cells.iter().any(|(c, _)| dropped.contains_key(&c.cell));
            !covered(a) && is_old(a, present) && is_there(&a.from) && is_new
        };
        let (go, stay): (Vec<Answer>, Vec<Answer>) =
            std::mem::take(&mut self.answers).into_iter().partition(|a| is_old(a, newest) && may_go(a, &self.dropped));
        self.answers = stay;
        let since = since.unwrap_or(now);
        if now < since.plus(LINGERS) && self.answers.iter().any(|a| may_go(a, &self.dropped)) {
            self.lingers = Some((since, Frame(present.0.saturating_sub(OLD * hz))));
        }
        let places = || go.iter().flat_map(|a| a.cells.iter().map(|(c, _)| c.cell));
        self.dropped.extend(places().map(|c| (c, now)));
        (go.len(), places().count())
    }

    /// Why `a`, which [`Self::put`] let in at once, didn't wait for what is stepped again from its frame or before. `None` if nothing is, or it isn't old.
    pub fn at_once(&self, a: &Answer, present: Frame, hz: u64) -> Option<&'static str> {
        let begins_again = self.again.from.is_some_and(|from| from <= a.at) && a.at.0 + OLD * hz <= present.0;
        begins_again.then_some(if self.goes_along { "something near the player" } else { "it has waited for too long" })
    }

    /// Why `a`, which [`Self::take`] gave back in this tick, goes in though it is old. `None` if it isn't.
    pub fn why_old(&self, a: &Answer) -> Option<&'static str> {
        let why = self.stayed.get(&(a.from, a.at)).copied()?;
        Some(if self.goes_along { "something near the player goes in too" } else { why })
    }

    /// Whether what is asked for as of `at`, or comes as of then, waits.
    fn waits(&self, at: Frame) -> bool {
        #[cfg(test)]
        if self.stays {
            return true;
        }
        // Nor does anything else as old go in while something old waits for a newer state: it would begin the long round after all (@chunks-reviewer).
        self.lingers.is_some_and(|(_, old)| at <= old) || self.from.is_some_and(|from| from <= at)
    }

    fn asks_wait(&self, at: Frame) -> bool {
        !self.one_frame && self.waits(at)
    }

    /// What is lacking is asked for as of one frame from now on, or no longer.
    pub fn as_of_one_frame(&mut self, is: bool) {
        self.one_frame = is;
    }

    /// What is asked for all the same, if the rest waits.
    pub fn only(&self, asks_at: Frame) -> Option<BTreeSet<CellKey>> {
        self.asks_wait(asks_at).then(|| self.near.clone())
    }

    /// These are lacking, or in doubt; `is_near`: whether the player stands on it or could touch it next; `is_here`: whether they have it, be it as a guess.
    pub fn look(&mut self, asks: &[CellAsk], is_near: &dyn Fn(&CellKey) -> bool, is_here: &dyn Fn(&CellKey) -> bool) {
        // What is here and in doubt, or a guess, can wait: whoever has the whole domain has nothing else, and right after coming in all around them is a guess, so each of those
        // began the same once more (@chunks-reviewer). So can what is near only since it is so large a cube.
        let near = |a: &&CellAsk| (!a.within || a.cell.level <= NEAR_CUBE) && is_near(&a.cell) && !is_here(&a.cell);
        self.near = asks.iter().filter(near).map(|a| a.cell).collect();
    }

    /// `a` has come: it is given back if it goes in at once.
    pub fn put(&mut self, a: Answer, now: HostTime) -> Option<Answer> {
        let near = a.cells.iter().any(|(ask, says)| matches!(says, Says::Here(_)) && self.near.contains(&ask.cell));
        let waits = self.waits(a.at);
        self.goes_along |= near && waits;
        if self.goes_along || !waits {
            return Some(a);
        }
        self.waits.get_or_insert(Wait::new(now, self.again));
        self.answers.push(a);
        None
    }

    /// Whether `ask` has come and only waits to go in.
    pub fn has(&self, ask: &CellAsk) -> bool {
        self.answers.iter().any(|a| a.has(ask))
    }

    /// `from` says that these are others by now. What of it waits here goes in all the same, since it may be one of hundreds in the same answer, and is asked for anew after that.
    pub fn changed(&mut self, from: &MemberKey, cells: &[CellKey]) {
        for a in self.answers.iter_mut().filter(|a| a.from == *from) {
            // As [`Answer::has`] has it for one cell.
            let has = a.cells.iter().filter(|(_, says)| matches!(says, Says::Here(_) | Says::Same));
            let has = those_in(cells, has.map(|(c, _)| Lack { cell: c.cell, within: c.within }));
            a.changed.extend(has);
        }
    }

    /// Those that don't wait any more, all at once, in the order they came.
    pub fn take(&mut self, line: LineId) -> Vec<Answer> {
        let from = self.from.filter(|_| !self.goes_along);
        #[cfg(test)]
        let from = if self.stays { Some(Frame(0)) } else { from };
        let lingers = self.lingers.map(|(_, old)| old).filter(|_| !self.goes_along);
        let waits = |a: &Answer| {
            let old = lingers
                .is_some_and(|old| a.at <= old && !a.cells.iter().any(|(c, _)| self.dropped.contains_key(&c.cell)));
            old || from.is_some_and(|from| from <= a.at)
        };
        let (still, now): (Vec<Answer>, Vec<Answer>) =
            std::mem::take(&mut self.answers).into_iter().filter(|a| a.line == line).partition(waits);
        self.answers = still;
        for (c, _) in now.iter().flat_map(|a| &a.cells) {
            self.dropped.remove(&c.cell);
        }
        now
    }

    /// The frames whose states have to be kept for what waits.
    pub fn frames(&self) -> impl Iterator<Item = Frame> + '_ {
        self.answers.iter().map(|a| a.at)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, ORDINARY};
    use pe_seams::{Hash, Pos};

    use super::*;

    const LINE: LineId = LineId(Hash([7; 32]));
    const A: MemberKey = MemberKey([1; 32]);

    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    fn ask(x: i128) -> CellAsk {
        CellAsk { cell: cell(x), within: false, have: None }
    }

    fn answer(at: u64, cells: &[i128]) -> Answer {
        let zone = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 2 };
        let cells = cells.iter().map(|x| (ask(*x), Says::Here(Hash([1; 32])))).collect();
        let (proof, arrival, changed) = (None, Bytes::new(), BTreeSet::new());
        Answer { line: LINE, from: A, at: Frame(at), zone, cells, proof, arrival, changed }
    }

    /// It gets no further, however long it takes.
    fn again(from: Option<Frame>, round: u64) -> Again {
        Again { from, round, left: 10_000 }
    }

    fn s(s: i64) -> HostTime {
        HostTime::from_millis(1_000 * s)
    }

    /// While it is stepped again from 120, nothing but what is near and missing is asked for as of 120, and answers as of 120 and later wait. After it they go in together, and
    /// only then is anything asked for again. Red with an answer going in at once, and with a guess near the player counted as missing.
    #[test]
    fn answers_wait_until_their_frame_has_been_stepped_again_and_go_in_together() {
        let mut h = Held::default();
        h.look(&[ask(0), ask(1), ask(9)], &|c| c.c[0] < 5, &|c| c.c[0] == 1);
        assert!(!h.begin(s(1), again(None, 1), Frame(120)) && h.only(Frame(120)).is_none());
        assert!(h.put(answer(120, &[7]), s(1)).is_some(), "nothing is stepped again");
        assert!(!h.begin(s(2), again(Some(Frame(120)), 1), Frame(120)));
        assert_eq!(h.only(Frame(120)), Some([cell(0)].into()), "what is here as a guess waits too");
        assert!(h.put(answer(120, &[7]), s(2)).is_none() && h.put(answer(240, &[8]), s(2)).is_none());
        assert!(h.put(answer(60, &[6]), s(2)).is_some(), "from before that it is stepped again anyway");
        assert!(h.has(&ask(7)) && h.has(&ask(8)) && !h.has(&ask(9)));
        assert_eq!(h.frames().collect::<Vec<_>>(), [Frame(120), Frame(240)]);
        assert!(!h.begin(s(3), again(Some(Frame(120)), 1), Frame(120)) && h.take(LINE).is_empty());
        h.changed(&A, &[cell(8), cell(9)]);
        assert!(h.begin(s(4), again(None, 1), Frame(120)), "it is over: all that is lacking is looked for");
        let went = h.take(LINE);
        assert_eq!(went.iter().map(|a| a.at.0).collect::<Vec<_>>(), [120, 240]);
        assert_eq!(went[1].changed, [cell(8)].into());
        assert!(!h.begin(s(5), again(None, 1), Frame(240)) && h.take(LINE).is_empty() && !h.has(&ask(7)));
    }

    /// What brings something that the player stands on goes in at once, and with it all that waits: it is stepped again after that anyway. What is still lacking is no reason to ask as of that
    /// frame. Red with the others left waiting for the time after it.
    #[test]
    fn what_goes_in_at_once_takes_along_all_that_waits() {
        let mut h = Held::default();
        h.look(&[ask(0), ask(9)], &|c| c.c[0] < 5, &|_| false);
        assert!(!h.begin(s(1), again(Some(Frame(120)), 1), Frame(120)) && h.put(answer(120, &[7]), s(1)).is_none());
        assert!(h.take(LINE).is_empty() && !h.begin(s(2), again(Some(Frame(120)), 1), Frame(120)));
        assert!(h.put(answer(120, &[0, 8]), s(2)).is_some(), "the player stands there");
        assert!(h.put(answer(240, &[6]), s(2)).is_some());
        assert_eq!((h.take(LINE).len(), h.only(Frame(120))), (1, Some([cell(0)].into())));
        assert!(!h.begin(s(3), again(Some(Frame(120)), 1), Frame(120)) && h.put(answer(120, &[5]), s(3)).is_none());
    }

    /// Whoever is only about to be somewhere goes on asking as of their one frame while it is stepped again, and all that comes meanwhile goes in together. Red with those questions waiting too: only
    /// a few places came with each time that it was stepped again, and there were twenty of those in ten seconds (case 31).
    #[test]
    fn whoever_is_about_to_be_somewhere_goes_on_asking() {
        let mut h = Held::default();
        h.as_of_one_frame(true);
        assert!(!h.begin(s(1), again(Some(Frame(120)), 1), Frame(120)) && h.only(Frame(120)).is_none());
        assert!(h.put(answer(120, &[7]), s(1)).is_none() && h.put(answer(120, &[8]), s(1)).is_none());
        assert!(!h.begin(s(2), again(Some(Frame(120)), 1), Frame(120)) && h.only(Frame(120)).is_none());
        assert!(h.begin(s(3), again(None, 1), Frame(120)));
        assert_eq!(h.take(LINE).len(), 2);
        h.as_of_one_frame(false);
        assert!(!h.begin(s(4), again(Some(Frame(120)), 1), Frame(120)) && h.only(Frame(120)).is_some());
    }

    fn went(h: &mut Held) -> Vec<u64> {
        h.take(LINE).iter().map(|a| a.at.0).collect()
    }

    /// At 9 s a round from 120 is over that has taken eight seconds, and what waited all the while is as of 120.
    fn waited(one_frame: bool) -> Held {
        let mut h = Held::default();
        h.as_of_one_frame(one_frame);
        assert!(!h.begin(s(1), again(Some(Frame(120)), 1), Frame(120)));
        assert!(h.put(answer(120, &[7, 8]), s(1)).is_none() && h.put(answer(2_880, &[9]), s(1)).is_none());
        assert_eq!(h.let_go_of_old(s(1), (Frame(120), Frame(2_900)), 60, &|_| true), (0, 0), "it still runs");
        assert!(h.take(LINE).is_empty() && h.begin(s(9), again(None, 1), Frame(120)));
        h
    }

    /// (Case 45, `l45-1043d`) A round from 120 is over, and by then a state of 3,000 counts: what waited as of 120 is dropped and asked for again, and what is nearly as new goes in. If the same place comes and is as
    /// old once more, it goes in, so nothing is put off for good; another place that came in between has its own turn. Red with nothing dropped.
    #[test]
    fn what_waited_through_a_long_round_is_asked_for_anew_as_of_a_newer_frame() {
        let mut h = waited(false);
        assert_eq!(h.let_go_of_old(s(9), (Frame(3_000), Frame(3_050)), 60, &|_| true), (1, 2));
        assert!(!h.has(&ask(7)) && h.has(&ask(9)), "so it is asked for again");
        assert_eq!(went(&mut h), [2_880]);
        // The next round is as long.
        assert!(!h.begin(s(10), again(Some(Frame(3_000)), 2), Frame(3_000)));
        assert!(h.put(answer(3_000, &[8]), s(10)).is_none() && h.put(answer(3_000, &[5]), s(10)).is_none());
        assert!(h.begin(s(20), again(None, 2), Frame(3_000)));
        assert_eq!(h.let_go_of_old(s(20), (Frame(6_000), Frame(6_050)), 60, &|_| true), (1, 1), "only the other one");
        assert!(h.has(&ask(8)) && went(&mut h) == [3_000]);
        // And after that it is as at first.
        assert!(!h.begin(s(21), again(Some(Frame(6_000)), 3), Frame(6_000)));
        assert!(h.put(answer(6_000, &[8]), s(21)).is_none() && h.begin(s(30), again(None, 3), Frame(6_000)));
        assert_eq!(h.let_go_of_old(s(30), (Frame(9_000), Frame(9_050)), 60, &|_| true), (1, 1));
    }

    /// (@chunks-reviewer) The newer states only count a while after the round is over: until then what is old waits, three seconds at most, however many rounds begin meanwhile. Red with it looked at only as the
    /// round ends: then it goes in as of 120.
    #[test]
    fn what_is_old_waits_a_little_for_a_newer_state_to_count() {
        let mut h = waited(false);
        assert_eq!(h.let_go_of_old(s(9), (Frame(120), Frame(3_050)), 60, &|_| true), (0, 0));
        assert_eq!(went(&mut h), [2_880]);
        assert_eq!(h.let_go_of_old(s(10), (Frame(3_000), Frame(3_110)), 60, &|_| true), (1, 2));
        assert!(h.take(LINE).is_empty() && !h.has(&ask(7)));
        // Meanwhile whatever is lacking is as of the old frame too, and waits as well: nothing of it is asked for, and what comes stays (@chunks-reviewer). Red with that going in at once.
        let mut h = waited(false);
        assert_eq!(h.let_go_of_old(s(9), (Frame(120), Frame(3_050)), 60, &|_| true), (0, 0));
        assert!(h.only(Frame(120)).is_some() && h.put(answer(120, &[6]), s(9)).is_none());
        assert_eq!(went(&mut h), [2_880]);
        assert!(!h.begin(s(10), again(None, 1), Frame(120)) && h.put(answer(120, &[5]), s(10)).is_none());
        assert_eq!(h.let_go_of_old(s(10), (Frame(3_000), Frame(3_110)), 60, &|_| true), (3, 4));
        assert!(h.take(LINE).is_empty() && h.only(Frame(3_000)).is_none());
        // None ever counts, and another round begins.
        let mut h = waited(false);
        for (t, from, goes) in [(9, None, vec![2_880]), (11, Some(Frame(60)), vec![]), (12, None, vec![120])] {
            h.begin(s(t), again(from, t as u64), Frame(120));
            assert_eq!(h.let_go_of_old(s(t), (Frame(120), Frame(3_050)), 60, &|_| true), (0, 0));
            assert_eq!(went(&mut h), goes, "{t}");
        }
    }

    /// (@engine-architect; case 46, `l46-1116a`) As a long round from 120 ends the next one waits already, from 3,000 on, and a state of 2,990 counts: what waited as of 120 is dropped and asked for again,
    /// and nothing holds that up. Red with nothing's age looked at while any round runs or waits: then it goes in, and the long round begins once more.
    #[test]
    fn what_is_old_is_dropped_though_the_next_round_waits_already() {
        let mut h = waited(false);
        h.begin(s(10), again(Some(Frame(3_000)), 2), Frame(2_990));
        assert_eq!(h.let_go_of_old(s(10), (Frame(2_990), Frame(3_100)), 60, &|_| true), (1, 2));
        assert!(!h.has(&ask(7)) && h.only(Frame(2_990)).is_none(), "it is asked for again");
        assert_eq!(went(&mut h), [2_880], "that is nearly as new");
    }

    /// (@chunks-reviewer) One that is from before the next round, and one that it covers, which gets as old while it runs. The first waits three seconds for a newer state and then goes in. The other one stays until that
    /// round is over, and holds nothing up: what is lacking is asked for as of an older frame than the round's. Red with the covered one counted among those that wait for a newer state.
    #[test]
    fn what_the_next_round_covers_stays_and_holds_nothing_up() {
        let mut h = waited(false);
        let next = |h: &mut Held, t: i64, present: u64| {
            h.begin(s(t), again(Some(Frame(2_500)), 2), Frame(130));
            let dropped = h.let_go_of_old(s(t), (Frame(130), Frame(present)), 60, &|_| true);
            (dropped, h.only(Frame(130)).is_some(), went(h))
        };
        assert_eq!(next(&mut h, 10, 3_110), ((0, 0), true, vec![]), "it waits for a newer state");
        assert_eq!(next(&mut h, 12, 3_230), ((0, 0), true, vec![]));
        assert_eq!(next(&mut h, 13, 3_290), ((0, 0), false, vec![120]), "none has come to count");
        for t in 14..60 {
            assert_eq!(next(&mut h, t, 3_290 + 60 * (t as u64 - 13)), ((0, 0), false, vec![]), "{t}");
        }
        assert!(h.has(&ask(9)), "it stays");
        // Once that is over it goes by its age, too.
        h.begin(s(60), again(None, 2), Frame(130));
        assert_eq!(h.let_go_of_old(s(60), (Frame(6_000), Frame(6_110)), 60, &|_| true), (1, 1));
        // What a round covers goes in once it has waited for too long, and doesn't wait for a newer state on top. Red with it judged once it is let go.
        let mut h = Held::default();
        h.begin(s(1), again(Some(Frame(120)), 1), Frame(120));
        assert!(h.put(answer(120, &[7]), s(1)).is_none());
        h.begin(s(7), again(Some(Frame(120)), 3), Frame(120));
        assert_eq!(h.let_go_of_old(s(7), (Frame(120), Frame(3_050)), 60, &|_| true), (0, 0));
        assert_eq!(h.why_old(&answer(120, &[7])), Some("it has waited for too long"));
        assert_eq!(went(&mut h), [120]);
    }

    /// Whoever gave it has left while it waited: it may be the only copy, so it goes in as of its old frame. So does what is asked for as of one frame all the while, and what isn't old. Red with everything old dropped.
    #[test]
    fn what_nobody_could_give_again_goes_in_however_old() {
        for (what, one_frame, at, there, why) in [
            ("they have left", false, (3_000, 3_050), false, Some("whoever gave it can't be asked again")),
            ("one frame", true, (3_000, 3_050), true, Some("all is asked for as of that frame")),
            ("not old", false, (300, 330), true, None),
        ] {
            let mut h = waited(one_frame);
            assert_eq!(h.let_go_of_old(s(9), (Frame(at.0), Frame(at.1)), 60, &|_| there), (0, 0), "{what}");
            assert_eq!(h.why_old(&answer(120, &[7])), why, "{what}: what the log says");
            assert_eq!(went(&mut h), [120, 2_880], "{what}");
        }
    }

    /// Something else has it stepped again without end: every five seconds what is lacking is asked for all the same, and what waits goes in. What came in another world never does.
    /// Red with no end to it, and with the five seconds counted from the last time that it began anew. With rounds longer than that it is every second one, and not once in those between.
    #[test]
    fn whatever_is_stepped_again_without_end_holds_nothing_up_for_long() {
        let mut h = Held::default();
        let goes: Vec<i64> =
            (0..=13).filter(|t| h.begin(s(*t), again(Some(Frame(60 + *t as u64)), *t as u64), Frame(120))).collect();
        assert_eq!(goes, [5, 11]);
        assert!(h.put(answer(120, &[7]), s(13)).is_none());
        assert!(h.begin(s(17), again(Some(Frame(77)), 17), Frame(120)) && h.only(Frame(120)).is_none());
        assert_eq!(h.take(LINE).len(), 1);
        assert!(!h.begin(s(18), again(Some(Frame(78)), 18), Frame(120)) && h.put(answer(120, &[7]), s(18)).is_none());
        assert!(
            h.begin(s(19), again(None, 18), Frame(120)) && h.take(LineId(Hash([8; 32]))).is_empty() && !h.has(&ask(7))
        );

        let mut h = Held::default();
        let goes: Vec<i64> =
            (0..=80).filter(|t| h.begin(s(*t), again(Some(Frame(120)), *t as u64 / 12), Frame(120))).collect();
        assert_eq!(goes, [24, 48, 72]);

        // One round that never ends.
        let mut h = Held::default();
        let goes: Vec<i64> = (0..=250).filter(|t| h.begin(s(*t), again(Some(Frame(120)), 1), Frame(120))).collect();
        assert_eq!(goes, [120, 241]);
    }

    /// One round from the beginning to the end of the test, with so many steps left at each second. One that gets ahead is left alone, however long it takes. One that falls back every 20 s and always gets as far as before
    /// (@chunks-reviewer) doesn't get ahead, nor one that needed more than ten minutes at its pace (@engine-architect): what waits goes in after 120 s without a gain. Red with the 120 s counted from the
    /// beginning of the wait, and with every step closer than the second before counted as a gain.
    #[test]
    fn only_a_round_that_gets_ahead_is_left_alone() {
        let goes = |left: &dyn Fn(u64) -> u64| -> Vec<u64> {
            let mut h = Held::default();
            let again = |t| Again { from: Some(Frame(120)), round: 1, left: left(t) };
            (0..=300).filter(|t| h.begin(s(*t as i64), again(*t), Frame(120))).collect()
        };
        assert_eq!(goes(&|t| 39_000 - 130 * t), [0; 0], "done in 300 s");
        assert_eq!(goes(&|t| 7_000 - 100 * (t % 20)), [134, 255], "falls back");
        assert_eq!(goes(&|t| 10_000 - 10 * t), [120, 241], "done in 1,000 s");
        assert_eq!(goes(&|t| 10_000 + 10 * t), [120, 241], "falls behind");
    }

    /// (@diverge-eng, case 45) Something is lacking all the time, and an answer comes every second. Whatever goes in while it is stepped again has the same stepped again after that. With rounds of 12 s, as on a slow PC,
    /// there comes a moment all the same in which nothing is stepped again, and the frame can be stated: after the second round, since nothing went in during that. Where a round takes a second it comes as soon as ever. Red
    /// with the five seconds alone: then something goes in during each round of 12 s, and it never ends.
    #[test]
    fn long_rounds_come_to_an_end_though_something_is_always_lacking() {
        let ends = |takes: i64| {
            let (mut h, mut round, mut over, mut again) = (Held::default(), 1, takes, true);
            for t in 0..=1_000 {
                if t == over {
                    if !again {
                        return Some(t);
                    }
                    (round, over, again) = (round + 1, t + takes, false);
                }
                let left = 160 * (over - t) as u64;
                h.begin(s(t), Again { from: Some(Frame(120)), round, left }, Frame(120));
                let at_once = h.put(answer(120, &[i128::from(t)]), s(t)).is_some();
                again |= at_once || !h.take(LINE).is_empty();
            }
            None
        };
        assert_eq!([1, 4, 12, 40].map(ends), [Some(2), Some(8), Some(24), Some(80)]);
        // Case 46: with the 120 s counted from the beginning of the wait something goes in during each of these.
        assert_eq!([100, 250].map(ends), [Some(200), Some(500)]);
    }
}
