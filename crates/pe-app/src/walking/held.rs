//! What waits while a place's frame is being stepped again (@chunks-reviewer, @engine-architect).
//!
//! Whoever lacks places asks for them as of the newest frame of which they have a state that counts. What comes goes in there, and all since is stepped again beside the game.
//! While that runs no later state counts, so that frame stays the newest: with more asked for as of it, each answer would begin the same once more, and nothing would settle for
//! as long as anything is lacking (case 31: sixteen times back to the same frame, 27 s).
//!
//! So as long as something is stepped again from a frame, nothing more is asked for as of that one or a later one, and answers as of such a frame wait and go in together after it.
//! Only what this player stands on or could touch next, and hasn't got at all, is asked for and goes in at once.
//! A place that this player is only about to be in is asked for as of one frame all the while ([`super::Aim`]), so waiting would bring no later one: there the questions go on, and only what comes waits.
//! It is for [`HELD_FOR`] at a time at most: where something else has it all stepped again without end, what is lacking still comes.

use std::collections::BTreeSet;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::CellsProof;
use pe_seams::presence::walking::{CellAsk, Says, Zone};
use pe_seams::statement::Lack;
use pe_seams::{CellKey, Frame, HostTime, LineId, MemberKey};

use super::{lies_in, those_in};

/// The longest that questions and answers wait before they go all the same.
pub(super) const HELD_FOR: Duration = Duration::from_secs(5);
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

/// See the module.
#[derive(Debug, Default)]
pub(super) struct Held {
    answers: Vec<Answer>,
    /// From where on it is stepped again, as long as that counts here.
    from: Option<Frame>,
    /// Since when something has waited without a break.
    since: Option<HostTime>,
    /// What is lacking is asked for as of the same frame until all of it is here, whatever is stepped again.
    one_frame: bool,
    /// Something near went in at once in this tick: all of it is stepped again after that anyway, so whatever waits goes with it.
    goes_along: bool,
    /// What wasn't here at all at the last look, and is near the player.
    near: BTreeSet<CellKey>,
    /// Whatever comes waits, as if everything were stepped again without end.
    #[cfg(test)]
    pub stays: bool,
}

impl Held {
    /// The beginning of a tick. `from`: from where on it is stepped again, if it is. `asks_at`: as of when what is lacking is asked for. Whether what waited until now goes on: then
    /// all that is lacking is to be looked for anew first, or it would be asked for as of the old frame.
    pub fn begin(&mut self, now: HostTime, from: Option<Frame>, asks_at: Frame) -> bool {
        let is_over = self.since.is_some_and(|since| now >= since.plus(HELD_FOR));
        self.from = from.filter(|_| !is_over);
        self.goes_along = false;
        let waits = self.asks_wait(asks_at) || self.answers.iter().any(|a| self.waits(a.at));
        let goes_on = self.since.is_some() && !waits;
        self.since = waits.then(|| self.since.unwrap_or(now));
        goes_on
    }

    /// Whether what is asked for as of `at`, or comes as of then, waits.
    fn waits(&self, at: Frame) -> bool {
        #[cfg(test)]
        if self.stays {
            return true;
        }
        self.from.is_some_and(|from| from <= at)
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
        self.since.get_or_insert(now);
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
        let waits = |a: &Answer| from.is_some_and(|from| from <= a.at);
        let (still, now): (Vec<Answer>, Vec<Answer>) =
            std::mem::take(&mut self.answers).into_iter().filter(|a| a.line == line).partition(waits);
        self.answers = still;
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

    fn s(s: i64) -> HostTime {
        HostTime::from_millis(1_000 * s)
    }

    /// While it is stepped again from 120, nothing but what is near and missing is asked for as of 120, and answers as of 120 and later wait. After it they go in together, and
    /// only then is anything asked for again. Red with an answer going in at once, and with a guess near the player counted as missing.
    #[test]
    fn answers_wait_until_their_frame_has_been_stepped_again_and_go_in_together() {
        let mut h = Held::default();
        h.look(&[ask(0), ask(1), ask(9)], &|c| c.c[0] < 5, &|c| c.c[0] == 1);
        assert!(!h.begin(s(1), None, Frame(120)) && h.only(Frame(120)).is_none());
        assert!(h.put(answer(120, &[7]), s(1)).is_some(), "nothing is stepped again");
        assert!(!h.begin(s(2), Some(Frame(120)), Frame(120)));
        assert_eq!(h.only(Frame(120)), Some([cell(0)].into()), "what is here as a guess waits too");
        assert!(h.put(answer(120, &[7]), s(2)).is_none() && h.put(answer(240, &[8]), s(2)).is_none());
        assert!(h.put(answer(60, &[6]), s(2)).is_some(), "from before that it is stepped again anyway");
        assert!(h.has(&ask(7)) && h.has(&ask(8)) && !h.has(&ask(9)));
        assert_eq!(h.frames().collect::<Vec<_>>(), [Frame(120), Frame(240)]);
        assert!(!h.begin(s(3), Some(Frame(120)), Frame(120)) && h.take(LINE).is_empty());
        h.changed(&A, &[cell(8), cell(9)]);
        assert!(h.begin(s(4), None, Frame(120)), "it is over: all that is lacking is looked for");
        let went = h.take(LINE);
        assert_eq!(went.iter().map(|a| a.at.0).collect::<Vec<_>>(), [120, 240]);
        assert_eq!(went[1].changed, [cell(8)].into());
        assert!(!h.begin(s(5), None, Frame(240)) && h.take(LINE).is_empty() && !h.has(&ask(7)));
    }

    /// What brings something that the player stands on goes in at once, and with it all that waits: it is stepped again after that anyway. What is still lacking is no reason to ask as of that
    /// frame. Red with the others left waiting for the time after it.
    #[test]
    fn what_goes_in_at_once_takes_along_all_that_waits() {
        let mut h = Held::default();
        h.look(&[ask(0), ask(9)], &|c| c.c[0] < 5, &|_| false);
        assert!(!h.begin(s(1), Some(Frame(120)), Frame(120)) && h.put(answer(120, &[7]), s(1)).is_none());
        assert!(h.take(LINE).is_empty() && !h.begin(s(2), Some(Frame(120)), Frame(120)));
        assert!(h.put(answer(120, &[0, 8]), s(2)).is_some(), "the player stands there");
        assert!(h.put(answer(240, &[6]), s(2)).is_some());
        assert_eq!((h.take(LINE).len(), h.only(Frame(120))), (1, Some([cell(0)].into())));
        assert!(!h.begin(s(3), Some(Frame(120)), Frame(120)) && h.put(answer(120, &[5]), s(3)).is_none());
    }

    /// Whoever is only about to be somewhere goes on asking as of their one frame while it is stepped again, and all that comes meanwhile goes in together. Red with those questions waiting too: only
    /// a few places came with each time that it was stepped again, and there were twenty of those in ten seconds (case 31).
    #[test]
    fn whoever_is_about_to_be_somewhere_goes_on_asking() {
        let mut h = Held::default();
        h.as_of_one_frame(true);
        assert!(!h.begin(s(1), Some(Frame(120)), Frame(120)) && h.only(Frame(120)).is_none());
        assert!(h.put(answer(120, &[7]), s(1)).is_none() && h.put(answer(120, &[8]), s(1)).is_none());
        assert!(!h.begin(s(2), Some(Frame(120)), Frame(120)) && h.only(Frame(120)).is_none());
        assert!(h.begin(s(3), None, Frame(120)));
        assert_eq!(h.take(LINE).len(), 2);
        h.as_of_one_frame(false);
        assert!(!h.begin(s(4), Some(Frame(120)), Frame(120)) && h.only(Frame(120)).is_some());
    }

    /// Something else has it stepped again without end: every five seconds what is lacking is asked for all the same, and what waits goes in. What came in another world never does.
    /// Red with no end to it, and with the five seconds counted from the last time that it began anew.
    #[test]
    fn whatever_is_stepped_again_without_end_holds_nothing_up_for_long() {
        let mut h = Held::default();
        let goes: Vec<i64> = (0..=13).filter(|t| h.begin(s(*t), Some(Frame(60 + *t as u64)), Frame(120))).collect();
        assert_eq!(goes, [5, 11]);
        assert!(h.put(answer(120, &[7]), s(13)).is_none());
        assert!(h.begin(s(17), Some(Frame(77)), Frame(120)) && h.only(Frame(120)).is_none());
        assert_eq!(h.take(LINE).len(), 1);
        assert!(!h.begin(s(18), Some(Frame(78)), Frame(120)) && h.put(answer(120, &[7]), s(18)).is_none());
        assert!(h.begin(s(19), None, Frame(120)) && h.take(LineId(Hash([8; 32]))).is_empty() && !h.has(&ask(7)));
    }
}
