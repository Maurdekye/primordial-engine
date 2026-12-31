//! A return is planned beside the game. It goes through all that everybody noted since the parting, several times, and that takes the longer the longer they were apart: for twelve minutes the game stood still for
//! 3 to 5 s. The others took that for another time apart, stepped all again that hadn't settled, and nobody ever got in (case 46, `l46-1001b`, @light-bounce).
//!
//! So [`Course::decide`] runs on a thread of its own, on a copy of the course, and whatever it asks of this machine's world or log it asks the game's thread, which answers in its ticks, for [`BUDGET`] in each. The
//! rules are the same, and so is what comes of them. Until it is there the course goes on gathering. What the copy comes to takes its place, unless something came up meanwhile for which it has to be planned anew
//! ([`Course::comes_home`]).
//!
//! The answers are of several ticks, but the plan has to be the one that a single tick would have made, on every machine. So once it is there it is looked whether all that it goes by is still the same ([`Moment`]): who
//! is there, what is held back, what an admin said and whether that has settled, and what this machine's world holds up to the frame that all are compared at. If not it is planned anew (@engine-architect). If that time is
//! stepped again, it is dropped at once ([`Course::stands_still`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use pe_seams::acting::ActAt;
use pe_seams::holding::{HeldBack, Holds, HoldsBack};
use pe_seams::noted::Noted;
use pe_seams::presence::KnownBefore;
use pe_seams::{CellKey, ChainId, Frame, HostTime, MemberKey, SignedEntry};

use super::{Acts, Answer, Course, Gathering, Here, Seen, Whose};

/// How long the game's thread answers in one tick. One answer may take longer.
pub(super) const BUDGET: Duration = Duration::from_millis(3);
/// A plan that isn't there after so long has come to nothing.
const LONGEST: Duration = Duration::from_secs(120);
/// After so long without a question it goes on: the plan is at something of its own.
const NO_MORE: Duration = Duration::from_micros(200);
/// After an answer the next question is waited for longer, but within [`BUDGET`]. With every core busy the plan's thread is woken only after a while, and it would get one answer in each tick (@chunks-reviewer).
const NEXT: Duration = Duration::from_millis(1);
/// Of how many places it is asked at once ([`Here::will_ask`]): more would take long in one tick.
const AT_ONCE: usize = 2_000;
/// The same of [`Here::will_ask_had`], for each player.
const HAD_AT_ONCE: usize = 200;

/// Runs something beside the game.
pub type Beside = fn(Box<dyn FnOnce() + Send>);

type Question = Box<dyn FnOnce(&dyn Here) + Send>;

enum Said {
    Asks(Question),
    /// It is done: the course as it is then, and whether something was decided.
    Is(Box<Course>, bool),
}

/// A plan that is under way. A copy of a course has none.
#[derive(Default)]
pub(super) struct Away(Option<UnderWay>);

struct UnderWay {
    says: Receiver<Said>,
    since: HostTime,
    begun: Begun,
    /// How much it asked, and in how many ticks.
    asked: (u32, u32),
}

/// What a plan was begun with.
pub(super) struct Begun {
    pub mine: Holds,
    pub gathering: Gathering,
    pub moment: Moment,
}

/// All that a plan goes by and that may become another while it is made.
pub(super) struct Moment {
    pub seen: Seen,
    /// Who lacks whose part ([`Here::lack_a_part`]): whoever lacks that of one of the two sides gives nothing of what both did.
    pub lack: BTreeSet<(MemberKey, MemberKey)>,
    /// Up to where this machine's history goes by itself, and whether it ended there.
    pub until: (Option<Frame>, bool),
    /// The actions in it up to where all are compared, as a plan reckons them. `None` while something is missing for that.
    pub acts: Option<Acts>,
}

impl Clone for Away {
    fn clone(&self) -> Away {
        Away(None)
    }
}

impl std::fmt::Debug for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Away").field(&self.0.is_some()).finish()
    }
}

impl Moment {
    /// What makes a plan of this moment another one than would be made `now`: `None` if nothing does. Nobody may have come along. But whose line is gone for a moment counts by their notes as before, and returns
    /// happen just when lines are shaky; whoever is gone for good is held back then (@chunks-reviewer).
    ///
    /// Nothing counts that is from after the frame that all are compared at. How far the end of a chain was for others only ([`Holds::passed`]) grows with each word of somebody far away, whatever is planned: with that
    /// in it no plan ever counted while one was there who counted like anybody again (@chunks-reviewer). And what was held back goes on arriving for a while.
    pub(super) fn what_changed(&self, now: &Moment) -> Option<&'static str> {
        let (was, is) = (&self.seen, &now.seen);
        let changed = [
            ("who is there", !is.with.is_subset(&was.with)),
            ("whose actions are held back", was.held != is.held),
            ("what an admin said", was.agreed != is.agreed),
            ("which old games can't be worked out", was.cant != is.cant),
            ("who lacks somebody's part", self.lack != now.lack),
            ("where this world's own history ends", self.until != now.until),
            ("which actions this world has up to there", self.acts != now.acts),
        ];
        changed.into_iter().find(|(_, is)| *is).map(|(what, _)| what)
    }
}

/// What came of a look at the plan.
#[allow(clippy::large_enum_variant, reason = "there is one of them at a time")]
pub(super) enum Look {
    /// None is under way.
    None,
    NotYet,
    /// The thread ended without a word, or takes too long.
    Lost,
    Home {
        course: Box<Course>,
        decided: bool,
        begun: Begun,
        asked: (u32, u32),
    },
}

impl Away {
    pub(super) fn is_away(&self) -> bool {
        self.0.is_some()
    }

    /// Nobody waits for it any more. Its thread ends at its next question.
    pub(super) fn drop_it(&mut self) {
        self.0 = None;
    }

    pub(super) fn begin(
        &mut self,
        beside: Beside,
        mut course: Box<Course>,
        begun: Begun,
        held: Vec<HeldBack>,
        here: &dyn Here,
        now: HostTime,
    ) {
        let (says, heard) = channel();
        let lack = here.lack_a_part().to_vec();
        let (mine, gathering) = (begun.mine.clone(), begun.gathering);
        beside(Box::new(move || {
            let there = There { log: Log(says.clone()), lack, places: RefCell::default(), had: RefCell::default() };
            let decided = course.decide(&mine, gathering, &held, &there, now).is_some();
            drop(says.send(Said::Is(course, decided)));
        }));
        self.0 = Some(UnderWay { says: heard, since: now, begun, asked: (0, 0) });
    }

    /// Answers what the plan asks, for as long as `budget`, but one question at least.
    pub(super) fn look(&mut self, here: &dyn Here, budget: Duration, now: HostTime) -> Look {
        let Some(on) = &mut self.0 else { return Look::None };
        if now > on.since.plus(LONGEST) {
            self.0 = None;
            return Look::Lost;
        }
        let until = Instant::now() + budget;
        on.asked.1 += 1;
        let mut wait = NO_MORE;
        loop {
            match on.says.recv_timeout(wait) {
                Ok(Said::Asks(question)) => {
                    question(here);
                    on.asked.0 += 1;
                }
                Ok(Said::Is(course, decided)) => {
                    let Some(UnderWay { begun, asked, .. }) = self.0.take() else { return Look::None };
                    return Look::Home { course, decided, begun, asked };
                }
                Err(RecvTimeoutError::Timeout) => return Look::NotYet,
                Err(RecvTimeoutError::Disconnected) => {
                    self.0 = None;
                    return Look::Lost;
                }
            }
            wait = until.saturating_duration_since(Instant::now()).min(NEXT);
            if wait.is_zero() {
                return Look::NotYet;
            }
        }
    }
}

/// The game's thread doesn't wait for this plan any more.
struct NotWanted;

/// [`Here`] as the plan's thread sees it.
struct There {
    log: Log,
    lack: Vec<(MemberKey, MemberKey)>,
    /// What was asked for many places at once.
    places: RefCell<BTreeMap<CellKey, Place>>,
    had: RefCell<BTreeMap<(MemberKey, CellKey, Frame), Option<Frame>>>,
}

/// Whether a place is here, whether this machine works it out, and whether somebody was given it as a guess.
type Place = (bool, bool, bool);

impl There {
    fn place(&self, cell: &CellKey) -> Option<Place> {
        self.places.borrow().get(cell).copied()
    }
}

struct Log(Sender<Said>);

impl Log {
    /// The answer of the game's thread, whenever that comes to it. If nobody answers any more this thread ends here.
    fn ask<T: Send + 'static>(&self, of: impl FnOnce(&dyn Here) -> T + Send + 'static) -> T {
        let (says, answer) = channel();
        let asked = self.0.send(Said::Asks(Box::new(move |here| drop(says.send(of(here))))));
        match asked.ok().and_then(|()| answer.recv().ok()) {
            Some(is) => is,
            // No panic of its own: nothing went wrong.
            None => std::panic::resume_unwind(Box::new(NotWanted)),
        }
    }
}

impl Here for There {
    fn log(&self) -> &dyn HoldsBack {
        &self.log
    }

    fn present(&self) -> Frame {
        self.log.ask(|h| h.present())
    }

    fn sure_to(&self) -> Frame {
        self.log.ask(|h| h.sure_to())
    }

    fn settled(&self) -> Frame {
        self.log.ask(|h| h.settled())
    }

    fn shared_to(&self) -> Frame {
        self.log.ask(|h| h.shared_to())
    }

    fn noted(&self, from: Frame) -> Option<Noted> {
        // Put together here.
        self.log.ask(move |h| h.gives_noted(from))?()
    }

    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted {
        let whose = *whose;
        self.log.ask(move |h| h.where_they_were(&whose, from))
    }

    fn was_in(&self, whose: &Whose, from: Frame, cells: &BTreeSet<CellKey>) -> BTreeMap<CellKey, Frame> {
        let (whose, cells) = (*whose, cells.clone());
        self.log.ask(move |h| h.was_in(&whose, from, &cells))
    }

    fn is_awaited(&self, cell: &CellKey) -> bool {
        let cell = *cell;
        self.log.ask(move |h| h.is_awaited(&cell))
    }

    fn did_without_notes(&self, whose: &Whose, from: Frame) -> Noted {
        let whose = *whose;
        self.log.ask(move |h| h.did_without_notes(&whose, from))
    }

    fn will_ask(&self, cells: &BTreeSet<CellKey>) {
        let cells: Vec<CellKey> = cells.iter().filter(|c| self.place(c).is_none()).copied().collect();
        for some in cells.chunks(AT_ONCE) {
            let some = some.to_vec();
            let is = self.log.ask(move |h| {
                let of = |c: CellKey| (c, (h.has(&c), h.works_out(&c), h.gave_as_guess(&c)));
                some.into_iter().map(of).collect::<Vec<_>>()
            });
            self.places.borrow_mut().extend(is);
        }
    }

    fn will_ask_had(&self, who: &[MemberKey], cells: &BTreeSet<CellKey>, r: Frame) {
        let cells: Vec<CellKey> = cells.iter().copied().collect();
        for who in who.iter().copied() {
            for some in cells.chunks(HAD_AT_ONCE) {
                let some = some.to_vec();
                let is = self
                    .log
                    .ask(move |h| some.into_iter().map(|c| ((who, c, r), h.had(&who, &c, r))).collect::<Vec<_>>());
                self.had.borrow_mut().extend(is);
            }
        }
    }

    fn has(&self, cell: &CellKey) -> bool {
        if let Some((has, ..)) = self.place(cell) {
            return has;
        }
        let cell = *cell;
        self.log.ask(move |h| h.has(&cell))
    }

    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        let cells = cells.clone();
        self.log.ask(move |h| h.empty_as_of(&cells, at))
    }

    fn had(&self, who: &MemberKey, cell: &CellKey, r: Frame) -> Option<Frame> {
        if let Some(had) = self.had.borrow().get(&(*who, *cell, r)) {
            return *had;
        }
        let (who, cell) = (*who, *cell);
        self.log.ask(move |h| h.had(&who, &cell, r))
    }

    fn came_to(&self, who: &MemberKey, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeMap<CellKey, Frame> {
        let (who, cells) = (*who, cells.clone());
        self.log.ask(move |h| h.came_to(&who, &cells, at))
    }

    fn known_before(&self, r: Frame) -> KnownBefore {
        self.log.ask(move |h| h.known_before(r))
    }

    fn left(&self, who: &MemberKey) -> Option<Frame> {
        let who = *who;
        self.log.ask(move |h| h.left(&who))
    }

    fn went_over(&self, who: &MemberKey) -> Option<Frame> {
        let who = *who;
        self.log.ask(move |h| h.went_over(&who))
    }

    fn steps_before(&self) -> u64 {
        self.log.ask(|h| h.steps_before())
    }

    fn works_out(&self, cell: &CellKey) -> bool {
        if let Some((_, works_out, _)) = self.place(cell) {
            return works_out;
        }
        let cell = *cell;
        self.log.ask(move |h| h.works_out(&cell))
    }

    fn gave_as_guess(&self, cell: &CellKey) -> bool {
        if let Some((.., guess)) = self.place(cell) {
            return guess;
        }
        let cell = *cell;
        self.log.ask(move |h| h.gave_as_guess(&cell))
    }

    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, anew: bool) -> Option<BTreeSet<CellKey>> {
        let cells = cells.clone();
        self.log.ask(move |h| h.begins(&cells, anew))
    }

    fn lack_a_part(&self) -> &[(MemberKey, MemberKey)] {
        &self.lack
    }

    fn agreed(&self, whose: &Whose) -> Option<(Answer, Frame)> {
        let whose = *whose;
        self.log.ask(move |h| h.agreed(&whose))
    }
}

impl HoldsBack for Log {
    fn held_back(&self) -> Vec<HeldBack> {
        self.ask(|h| h.log().held_back())
    }

    fn is_held_back(&self, at: &ActAt) -> bool {
        let at = *at;
        self.ask(move |h| h.log().is_held_back(&at))
    }

    fn holds(&self) -> Option<Holds> {
        self.ask(|h| h.log().holds())
    }

    fn holds_below(&self, below: Frame) -> Holds {
        self.ask(move |h| h.log().holds_below(below))
    }

    fn take_over(&mut self, _: &MemberKey, _: &[ActAt]) -> bool {
        unreachable!("a plan changes nothing")
    }

    fn take_in(&mut self, _: &[MemberKey], _: &[(ChainId, u64, u64)], _: Option<Frame>) {
        unreachable!("a plan changes nothing")
    }

    fn members_with_all(&self) -> Vec<MemberKey> {
        self.ask(|h| h.log().members_with_all())
    }

    fn held_of(&self, who: &MemberKey, before: Option<Frame>) -> Vec<SignedEntry> {
        let who = *who;
        self.ask(move |h| h.log().held_of(&who, before))
    }

    fn both_sides(
        &self,
        from: Frame,
        to: Frame,
        runs: &[(ChainId, u64, u64)],
    ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
        let runs = runs.to_vec();
        self.ask(move |h| h.log().both_sides(from, to, &runs))
    }

    fn all_here(&self, below: Frame) -> bool {
        self.ask(move |h| h.log().all_here(below))
    }

    fn side_here_to(&self) -> Option<Frame> {
        self.ask(|h| h.log().side_here_to())
    }

    fn chains_of(&self, who: &MemberKey) -> Vec<(ChainId, u64)> {
        let who = *who;
        self.ask(move |h| h.log().chains_of(&who))
    }

    fn last_place(&self, chain: &ChainId, to: u64, below: Frame) -> Option<u64> {
        let chain = *chain;
        self.ask(move |h| h.log().last_place(&chain, to, below))
    }

    fn stamp_from(&self, chain: &ChainId, seq: u64) -> Option<Frame> {
        let chain = *chain;
        self.ask(move |h| h.log().stamp_from(&chain, seq))
    }
}
