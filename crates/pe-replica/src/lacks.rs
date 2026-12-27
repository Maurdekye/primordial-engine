//! (Regions, step 5; agreement.md 4.0) An action whose author took it to be no business of this member's, though it acts where
//! this member is. Its author's numbers don't show that it is missing. Two things do:
//! - **a later action in the same cell** names it ([`crate::follows::Lacking`]). It is asked for by its place in its chain, from
//!   its author first, then from the others who have that cell;
//!   Of something that is brought back from elsewhere, the call says the same right away: it goes to everybody, and names the cells to
//!   which the entry before it brings the thing ([`pe_world::called::brings_to`]);
//! - **the statements** of two members don't fit for a second ([`Unlike`]). Then each asks the other which actions act where both
//!   were, since the last frame that fits ([`AskActs`]). What is new to them they ask for as above. If it isn't the actions that
//!   differ but what became of them, the cells beside count too: the author may have named the wrong one. What the other has in
//!   their world and this member only held back ([`HoldsBack`]) goes in then. **Whatever places an action names,** the answer has it
//!   if it concerned whoever asks when whoever answers stepped it ([`Tells::needed_by`]): who names a far place on purpose keeps
//!   nothing from anybody. Nobody takes another's version of a cell before that is through ([`Lacks::still_asks`]).
//!
//! **What was done in a cell between the frame at which somebody got it and the one from which they are there** went to those who
//! were there. So whoever gets a cell asks for that at once ([`Lacks::came_in`]), and again until the answer reaches that frame:
//! somebody else may have had to wait for some of it too.
//!
//! **Two who have no cell in common** compare nothing, so neither way shows what somebody left behind who was wrong about where a
//! thing is: they move it where one of the two is, it lies where the other is, and they are gone before they learn it. So as
//! soon as nobody hears from somebody ([`pe_seams::statement::Stating::quiet`]), whoever has an action of theirs about something that isn't
//! here says so to the others ([`LEFT`]), again ever more rarely, and whoever lacks it asks for it (@engine-architect). It is taken
//! only of somebody this member doesn't hear from either: of anybody else it is nobody's to say.
//!
//! **Whoever answers may still wait for some of it themselves:** they came in just as late, or somebody named one to them that isn't here yet. Their answer
//! says "that is all" only up to there ([`known_to`]), so whoever asks goes on asking from there. If two wait for each other only, or for somebody who is gone, that
//! ends: once each who has the cells has said several times that they know no more, the question is closed ([`LackCounts::unsure`]), and nobody waits for the
//! asker's sake either.
//!
//! **What nobody knew of when they answered** shows later, if at all: an entry in such a cell names one that isn't here, stamped since the cell's state. That is asked for as above. Nothing shows it if
//! its author never did anything in that cell again, or nothing before it that is here: then it may as well be in the state that came, and only the statements tell.
//!
//! **Somebody may also name one by its number alone,** where two put together what each side did apart (`pe_diverge::course`): whoever does is asked for it, then everybody else present, each once in half a
//! second, for ten seconds ([`Lacks::named`]).
//!
//! **One member can't fill the list** of what is missing with what there never was: only so much of what each says is open at a
//! time. And what several rounds of asking didn't bring is asked for no more, until somebody says again that it is there.
//!
//! Nothing agreed follows from any of it: what comes is an ordinary entry.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_seams::acting::{ActAt, ActPlaces, ActsOf, ActsThere, AskActs, LEFT};
use pe_seams::holding::HoldsBack;
use pe_seams::statement::{Lack, MAX_LACKS, Unlike, outermost};
use pe_seams::told::{AboutActs, Carries, LeftIs, LeftSaid, NamedTo, Tells};
use pe_seams::{Agreement, CellKey, ChainId, EntrySource, Frame, MemberKey};

use crate::follows::{Follows, Open, known_to};

/// How long, in thousandths of a second, two statements may differ before anybody asks: until then something is on its way.
const UNLIKE_MS: u64 = 1_000;
/// After an ask for an action, and after one about them, until the next one; each time twice as long, up to 32 times.
const AGAIN_MS: u64 = 500;
const ASK_AGAIN_MS: u64 = 2_000;
/// After an answer that got further without reaching the end: whoever gave it waits for the rest themselves.
const ON_MS: u64 = 100;
const LONGER: u32 = 5;
/// How long an action is looked for that somebody only named by its number ([`Lacks::named`]).
const NAMED_MS: u64 = 10_000;
/// Of somebody nobody hears from: how far before what is settled an action of theirs may lie that somebody still lacks, how often to
/// look for one, and how many of one's are said, and open of what one says.
const LEFT_MS: u64 = 10_000;
const LOOK_MS: u64 = 250;
const LEFT_MOST: usize = 1 << 10;
/// The most actions asked for at a time.
const MOST: usize = 1 << 16;
/// Of these, the most that one member's answers brought in: several whole ones.
const MOST_OF_ONE: usize = MOST / 4;
/// How often each who may have one is asked for it, and how often it is asked for at least: for a minute.
const ROUNDS: u32 = 3;
const AT_LEAST: u32 = 8;
/// The most in one ask: what an answer holds (`pe_agree`'s `MAX_FETCH`).
const AT_ONCE: u64 = 256;

/// One that isn't here.
#[derive(Clone, Debug)]
struct Want {
    /// Who may have it, in the order they are asked.
    who: Vec<MemberKey>,
    /// Whose answer named it.
    by: Option<MemberKey>,
    next: Frame,
    times: u32,
    /// Once all is settled up to here it doesn't matter any more.
    until: Frame,
    /// It is stamped in these frames, the last one not with them, and acts in one of these places, if that is known.
    stamped: (Frame, Frame),
    places: Option<Arc<[Lack]>>,
    /// It is looked for no longer than up to here, and until then each is asked as often as the others ([`Lacks::named`]).
    ends: Option<Frame>,
}

impl Want {
    /// `who` may have it, in the order they are asked. Nothing more is known of it.
    fn of(who: Vec<MemberKey>, now: Frame, until: Frame) -> Want {
        Want {
            who,
            by: None,
            next: now,
            times: 0,
            until,
            stamped: (Frame(0), Frame(u64::MAX)),
            places: None,
            ends: None,
        }
    }

    /// Who was asked for it last, if anybody was.
    fn last_asked(&self) -> Option<MemberKey> {
        let turn = self.times.checked_sub(1)?;
        self.who.get(turn as usize % self.who.len()).copied()
    }
}

/// Somebody who is asked which actions they have, since the two don't fit.
#[derive(Clone, Copy, Debug)]
struct Asked {
    /// Not before that frame once more, and how often so far.
    next: Frame,
    times: u32,
    /// The newest frame that doesn't fit: past it what they name doesn't matter.
    until: Frame,
    /// Since that frame they don't fit; how often they were asked since they last fitted throughout, whatever the gap: whoever goes
    /// on making new ones holds nothing up. Up to where the last time, and whether an answer reached that.
    from: Frame,
    rounds: u32,
    to: Frame,
    answered: bool,
    /// Up to where their answers got, from `from` on: one holds only so many frames and entries. And when to ask for what is after that.
    read: Frame,
    on: Option<Frame>,
}

/// For the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LackCounts {
    /// Actions found missing since a later one named them, and since somebody else has them.
    pub named: u64,
    pub unlike: u64,
    /// How many of all these came.
    pub came: u64,
    /// How often something that was held back went in, since somebody else on this side had it in.
    pub taken_over: u64,
    /// Questions which actions there are.
    pub asked: u64,
    /// Actions done in a cell that came in, before this member was there.
    pub before: u64,
    /// Those of somebody who is gone that another one had and couldn't work out.
    pub left: u64,
    /// Of these, those that may lie in frames that were settled without them.
    pub left_late: u64,
    /// Those that brought something here in one leap, as others told it.
    pub leapt: u64,
    /// Asked for in vain, and given up.
    pub given_up: u64,
    /// Questions about cells that came in that nobody could answer to the end.
    pub unsure: u64,
}

/// Takes out of `all` that somebody left how they moved themselves before `over`, but for the visits in which they took something along ([`Lacks::say_what_is_left`]). How many that were.
pub(crate) fn without_their_moves(all: &mut Vec<(Frame, ActAt)>, is: &BTreeMap<ActAt, LeftIs>, over: Frame) -> usize {
    let along: BTreeSet<ChainId> = is.iter().filter(|(_, i)| i.takes_along).map(|(a, _)| a.chain).collect();
    let before = all.len();
    all.retain(|(f, a)| *f >= over || along.contains(&a.chain) || !is.get(a).is_some_and(|i| i.moves_themselves));
    before - all.len()
}

/// What the others were told that somebody left.
#[derive(Clone, Debug, Default)]
struct Left {
    acts: BTreeSet<ActAt>,
    /// Not before that frame once more, and how often so far.
    next: Frame,
    times: u32,
    /// How many movements of theirs weren't told.
    left_out: usize,
}

/// Cells that came in: what was done there from `from` on and before `to` is still to be asked for.
#[derive(Clone, Debug)]
struct CameIn {
    nr: u32,
    cells: Arc<[Lack]>,
    /// The frame of the state that came, and up to where the answers got since.
    since: Frame,
    from: Frame,
    to: Frame,
    /// Who gave them. The others who have them are asked in turn with them, once they have given no answer that helps.
    giver: MemberKey,
    next: Frame,
    times: u32,
    /// Whose answer got no further than this.
    stuck: BTreeSet<MemberKey>,
}

#[derive(Clone, Debug, Default)]
pub struct Lacks {
    wanted: BTreeMap<ActAt, Want>,
    /// How many of them each one's answers named.
    open: BTreeMap<MemberKey, usize>,
    /// Who was asked which actions they have.
    asked: BTreeMap<MemberKey, Asked>,
    came_in: Vec<CameIn>,
    /// Those whose question is closed, each with the frame of the state that came, until all is settled up to the last frame.
    closed: Vec<(Arc<[Lack]>, Frame, Frame)>,
    /// What was given up since the last [`Lacks::take_given_up`].
    lost: Vec<ActAt>,
    /// What was named by its number since the last tick, and by whom each was that isn't here, whatever became of it.
    new_names: Vec<(MemberKey, ActAt, u64)>,
    names: BTreeMap<ActAt, BTreeSet<MemberKey>>,
    /// Of whom nobody hears from.
    left: BTreeMap<MemberKey, Left>,
    /// What was said of that since the last [`Lacks::take_left_said`].
    left_said: Vec<LeftSaid>,
    /// What was named to whom since the last [`Lacks::take_named_to`].
    named_to: Vec<NamedTo>,
    /// Not before that frame are they looked at again.
    look: Frame,
    /// The number of the last question about cells that came in.
    nr: u32,
    counts: LackCounts,
}

impl Lacks {
    pub fn counts(&self) -> LackCounts {
        self.counts
    }

    /// `by` says that there are all from `first` to the number `last` of that chain. What of it isn't here is asked for, of them first, and goes in like any other that comes late. The same said again changes
    /// nothing, also once it was given up.
    pub fn named(&mut self, by: MemberKey, first: ActAt, last: u64) {
        let new = (by, first, last.min(first.seq.saturating_add(LEFT_MOST as u64)));
        if self.new_names.len() < LEFT_MOST && !self.new_names.contains(&new) {
            self.new_names.push(new);
        }
    }

    /// Whether any of that chain that was [`named`](Self::named) is still looked for.
    pub fn looks_for(&self, author: &MemberKey, chain: &ChainId) -> bool {
        let of = |a: &ActAt| (a.author, a.chain) == (*author, *chain);
        self.new_names.iter().any(|(_, a, _)| of(a)) || self.names.keys().any(|a| of(a) && self.wanted.contains_key(a))
    }

    fn take_names(
        &mut self,
        carries: &dyn Carries,
        there: &BTreeSet<MemberKey>,
        alone: bool,
        (present, hz): (Frame, u32),
    ) {
        for (by, first, last) in std::mem::take(&mut self.new_names) {
            for seq in first.seq..=last {
                let what = ActAt { seq, ..first };
                if carries.has_act(&what) || self.names.len() >= MOST_OF_ONE {
                    continue;
                }
                if !self.names.entry(what).or_default().insert(by) {
                    continue;
                }
                let who = std::iter::once(by).chain(there.iter().copied().filter(|m| *m != by)).collect();
                let ends = Some(if alone { present } else { Frame(present.0 + ms_to_frames(NAMED_MS, hz)) });
                self.want(what, Want { ends, ..Want::of(who, present, Frame(u64::MAX)) });
            }
        }
        if !self.names.is_empty() {
            self.names.retain(|a, _| !carries.has_act(a));
        }
    }

    /// Which actions of others were named to somebody this member doesn't fit with, since the last call, for the log.
    pub fn take_named_to(&mut self) -> Vec<NamedTo> {
        std::mem::take(&mut self.named_to)
    }

    /// What the others were told that somebody left, since the last call, for the log.
    pub fn take_left_said(&mut self) -> Vec<LeftSaid> {
        std::mem::take(&mut self.left_said)
    }

    /// Those that nobody gave, since the last call, for the log.
    pub fn take_given_up(&mut self) -> Vec<ActAt> {
        std::mem::take(&mut self.lost)
    }

    /// With whom it isn't clear yet whether this member lacks something: they were asked and haven't answered, or what they
    /// named isn't here. Not once they were asked in vain. As long as it is so, a difference between the two says nothing
    /// about who is right (@engine-architect).
    pub fn still_asks(&self) -> BTreeSet<MemberKey> {
        let asked = self.asked.iter().filter(|(_, a)| !a.answered && a.rounds <= ROUNDS);
        asked.map(|(m, _)| *m).chain(self.open.keys().copied()).collect()
    }

    /// `cells` came in from `giver` as of `from`, and what is done there from `to` on is sent to this member. What was done there
    /// in between is asked for, until all of it is here.
    pub fn came_in(&mut self, giver: MemberKey, cells: impl IntoIterator<Item = Lack>, from: Frame, to: Frame) {
        if from >= to {
            return;
        }
        for some in outermost(cells).chunks(MAX_LACKS) {
            self.nr = self.nr.wrapping_add(1).max(1);
            let (nr, cells) = (self.nr, some.into());
            let stuck = BTreeSet::new();
            self.came_in.push(CameIn { nr, cells, since: from, from, to, giver, next: Frame(0), times: 0, stuck });
        }
    }

    /// One tick, after `follows` has read what is new. It costs nothing while nothing is missing.
    pub fn tick(
        &mut self,
        follows: &mut Follows,
        tells: &dyn Tells,
        agree: &mut dyn Agreement,
        (present, hz): (Frame, u32),
    ) {
        let after = |ms: u64, times: u32| Frame(present.0 + ms_to_frames(ms << times.min(LONGER), hz));
        let Some(stating) = agree.stating() else { return };
        let (me, settled, quiet) = (stating.me(), stating.settled().unwrap_or_default(), stating.quiet());
        let unlike = stating.unlike(Frame(present.0.saturating_sub(ms_to_frames(UNLIKE_MS, hz))));
        for l in follows.take_lacking() {
            // Elsewhere there may be gaps: what acts there isn't sent here. But all that was done in a cell since the state that came is asked for.
            if !tells.both_had(l.named_at, &me, &l.cell) && !self.is_since_it_came(&l.cell, l.after) {
                continue;
            }
            if agree.carries().is_some_and(|c| c.has_act(&l.what)) {
                continue;
            }
            let others = tells.others_with(&l.cell).into_iter().filter(|m| *m != l.what.author);
            let who = std::iter::once(l.what.author).chain(others).filter(|m| *m != me).collect();
            let want = Want {
                stamped: (l.after.unwrap_or_default(), l.named_at.next()),
                places: Some([Lack { cell: l.cell, within: false }].into()),
                ..Want::of(who, present, l.named_at)
            };
            self.counts.named += u64::from(self.want(l.what, want));
        }
        // Something is told to have come here by an entry that didn't.
        for (what, who, until) in tells.uncaused() {
            if agree.carries().is_some_and(|c| !c.has_act(&what)) {
                let all: BTreeSet<MemberKey> = who.into_iter().chain([what.author]).filter(|m| *m != me).collect();
                let want =
                    Want { stamped: (Frame(0), until.next()), ..Want::of(all.into_iter().collect(), present, until) };
                self.counts.leapt += u64::from(self.want(what, want));
            }
        }
        let heard = agree.carries().map(|c| c.take_about_acts()).unwrap_or_default();
        for h in heard {
            match h {
                AboutActs::Asked { by, ask } => {
                    let needed = tells.needed_by(&by, &ask);
                    let mut there = follows.acted(&*agree, &ask, |f, c| tells.both_had(f, &by, c), &needed);
                    there.upto = self.knows_to(&*agree, &by, (&ask, there.upto), tells);
                    if matches!(ask.places, ActPlaces::Both { .. }) {
                        let count = |a: &ActsOf| (a.author, a.runs.iter().map(|(from, to)| to - from + 1).sum::<u64>());
                        let others = there.acts.iter().filter(|a| a.author != me && a.author != by);
                        let of: Vec<(MemberKey, u64)> = others.map(count).collect();
                        if !of.is_empty() {
                            self.named_to.push(NamedTo { who: by, frames: (ask.from, there.upto), of });
                        }
                    }
                    if let Some(c) = agree.carries() {
                        c.answer_acts(by, there);
                    }
                }
                AboutActs::Answered { by, there } => {
                    // What somebody left behind is asked for, settled or not: whatever is worked out again later needs it.
                    let mut about = ((Frame(0), Frame(u64::MAX)), None);
                    let (until, most) = match there.nr {
                        0 => {
                            let until = self.asked.get_mut(&by).map(|a| {
                                if a.times == 0 {
                                    // It answers a question about the gap before this one: how far it got says nothing here.
                                } else if there.upto >= a.to {
                                    // All is read; the next time from the beginning again.
                                    (a.answered, a.read, a.on) = (true, a.from, None);
                                } else if there.upto > a.read {
                                    (a.read, a.on) = (there.upto, Some(after(ON_MS, 0)));
                                }
                                a.until
                            });
                            (until, MOST_OF_ONE)
                        }
                        LEFT => {
                            about.0.0 = Frame(there.upto.0.saturating_sub(1));
                            (Some(after(LEFT_MS, 0)), LEFT_MOST)
                        }
                        _ => {
                            let of = self.answered(&by, &there, (present, hz));
                            let until = of.map(|(cells, from, to)| {
                                about = ((from, to), Some(cells));
                                to
                            });
                            (until, MOST_OF_ONE)
                        }
                    };
                    let (Some(until), Some(c)) = (until, agree.carries()) else { continue };
                    let left = there.nr == LEFT;
                    let of = there.acts.into_iter().filter(|a| !left || quiet.contains(&a.author));
                    let all = of.flat_map(|a| {
                        let at = move |seq| ActAt { author: a.author, chain: a.chain, seq };
                        a.runs.into_iter().flat_map(|(first, last)| first..=last).map(at)
                    });
                    // Nobody honest names more at once, and what is looked at costs time, here already or not.
                    let all: Vec<ActAt> = all.take(most).filter(|a| a.author != me).collect();
                    let (here, new): (Vec<ActAt>, Vec<ActAt>) = all.into_iter().partition(|a| c.has_act(a));
                    let room = most.saturating_sub(self.open.get(&by).copied().unwrap_or_default());
                    let new: Vec<ActAt> = new.into_iter().filter(|a| !self.wanted.contains_key(a)).take(room).collect();
                    // Of what somebody left behind it says only that it is there, not that it is in that world.
                    let over = |h: &mut dyn HoldsBack| there.nr != LEFT && h.take_over(&by, &here);
                    if agree.holds_back().is_some_and(over) {
                        self.counts.taken_over += 1;
                    }
                    // Only what is asked for on coming to a place: of anything else nobody stands still while it comes.
                    let mut came_to: BTreeMap<MemberKey, u64> = BTreeMap::new();
                    for a in new {
                        let (stamped, places) = about.clone();
                        let want =
                            Want { by: Some(by), stamped, places, ..Want::of(vec![by, a.author], present, until) };
                        let new = u64::from(self.want(a, want));
                        if !matches!(there.nr, 0 | LEFT) {
                            *came_to.entry(a.author).or_default() += new;
                        }
                        let n = &mut self.counts;
                        *match there.nr {
                            0 => &mut n.unlike,
                            LEFT => &mut n.left,
                            _ => &mut n.before,
                        } += new;
                        n.left_late += new * u64::from(left && there.upto <= settled);
                    }
                    if let Some(c) = agree.carries() {
                        came_to.iter().filter(|(_, n)| **n > 0).for_each(|(of, n)| c.let_in_soon(of, *n, about.0));
                    }
                }
            }
        }
        self.say_what_is_left(tells, agree, (me, settled, &quiet), (present, hz));
        let all = agree.present();
        let there: BTreeSet<MemberKey> = all.iter().copied().filter(|m| *m != me).collect();
        let Some(carries) = agree.carries() else { return };
        self.take_names(&*carries, &there, !all.is_empty() && there.is_empty(), (present, hz));
        self.ask_about(&unlike, carries, present, after);
        self.came_in.retain(|c| c.to > settled);
        self.closed.retain(|(.., to)| *to > settled);
        let (closed, counts) = (&mut self.closed, &mut self.counts);
        self.came_in.retain_mut(|c| {
            if c.next > present {
                return true;
            }
            let mut who = vec![c.giver];
            if c.times > 0 {
                let others = c.cells.first().map(|l| tells.others_with(&l.cell)).unwrap_or_default();
                who.extend(others.into_iter().filter(|m| *m != c.giver && *m != me));
            }
            // Whoever is gone answers nothing any more. Nobody present: nothing is known of that here.
            who.retain(|m| there.is_empty() || there.contains(m));
            if c.times > 0 && c.times >= ROUNDS * who.len() as u32 && who.iter().all(|m| c.stuck.contains(m)) {
                counts.unsure += 1;
                closed.push((c.cells.clone(), c.since, c.to));
                return false;
            }
            // The giver is gone: the others are asked from the next time on.
            if let Some(of) = who.get(c.times as usize % who.len().max(1)) {
                let places = ActPlaces::In(c.cells.to_vec());
                carries.ask_acts(*of, AskActs { nr: c.nr, from: c.from, to: c.to, places });
                counts.asked += 1;
            }
            (c.next, c.times) = (after(AGAIN_MS, c.times), c.times + 1);
            true
        });
        self.fetch(carries, (present, hz), (settled, &there), after);
    }

    /// Whether whatever is done in `cell` after a frame, `after`, that is here is to be here too: it came in as of a frame before that.
    fn is_since_it_came(&self, cell: &CellKey, after: Option<Frame>) -> bool {
        let Some(after) = after else { return false };
        let has = |cells: &[Lack], since: Frame| {
            since <= after && cells.iter().any(|l| l.covers(&Lack { cell: *cell, within: false }))
        };
        self.came_in.iter().any(|c| has(&c.cells, c.since)) || self.closed.iter().any(|(c, since, _)| has(c, *since))
    }

    /// Up to where this member can say that an answer to `ask` that ends at `upto` names all, by what it still waits for itself in those places. What `by` named themselves they have.
    /// It goes by `upto` and never by the end of the question, which came over the network.
    fn knows_to(
        &self,
        source: &dyn EntrySource,
        by: &MemberKey,
        (ask, upto): (&AskActs, Frame),
        tells: &dyn Tells,
    ) -> Frame {
        let meets = |cells: &[Lack], from: Frame| match &ask.places {
            ActPlaces::In(asked) => cells.iter().any(|c| asked.iter().any(|a| a.meets(c))),
            ActPlaces::Both { .. } => cells.iter().any(|c| tells.both_had(from.max(ask.from), by, &c.cell)),
        };
        let mine = |w: &Want| match &w.places {
            Some(cells) => meets(cells, w.stamped.0),
            // Of one that may lie anywhere, whoever compares places with this member learns nothing.
            None => matches!(ask.places, ActPlaces::In(_)),
        };
        let open = self.wanted.iter().filter(|(a, w)| {
            let within = w.stamped.0 < upto && w.stamped.1 > ask.from;
            within && a.author != *by && w.by != Some(*by) && mine(w)
        });
        let open: Vec<Open> = open.map(|(at, w)| Open { at: *at, from: w.stamped.0, to: w.stamped.1 }).collect();
        let known = known_to(source, (ask.from, upto), &open);
        // What was done in a cell that came in here isn't even named yet from there on.
        let asks = self.came_in.iter().filter(|c| c.from < upto && c.to > ask.from);
        let asks = asks.filter(|c| matches!(ask.places, ActPlaces::In(_)) && meets(&c.cells, c.from));
        asks.map(|c| c.from.max(ask.from)).min().map_or(known, |f| f.min(known))
    }

    /// What those left who aren't heard from any more, and that lacks something here, is said to the others: at once if any of it
    /// is new, and all of it again ever more rarely, for whoever had no link just then, or still heard from its author.
    ///
    /// **Not how they moved their own body and hands in a visit that is over** (case 45, `l45-1123a`). They went with that visit. Whoever was near got it from the author, who always knows where their own body
    /// is, and it only lacks something here if that body wasn't here just then. Said all the same, it set everybody else back by minutes as soon as a visitor left. If they took something along, all is said as
    /// ever: whoever gets that they took hold of a thing and not how they moved has it end up elsewhere (@engine-architect). Whether a visit is over goes by the entries, and not by who is heard.
    fn say_what_is_left(
        &mut self,
        tells: &dyn Tells,
        agree: &mut dyn Agreement,
        (me, settled, quiet): (MemberKey, Frame, &[MemberKey]),
        (present, hz): (Frame, u32),
    ) {
        self.left.retain(|m, _| quiet.contains(m));
        if quiet.is_empty() || present < self.look {
            return;
        }
        self.look = Frame(present.0 + ms_to_frames(LOOK_MS, hz));
        let from = Frame(settled.0.saturating_sub(ms_to_frames(LEFT_MS, hz)));
        let present_now = agree.present();
        let mut say = Vec::new();
        for who in quiet {
            let mut all = tells.left_undone(who, from);
            // As far back as any is kept: they may have taken hold of something long before, where this member never had that place (@chunks-reviewer).
            let is = tells.left_undone_is(who, Frame(0));
            // Each visit is a new game, with a chain of its own. Whoever returned to the part they had goes on with their body.
            let let_in = || agree.membership_of(*who).and_then(|k| k.opened).filter(|o| !o.by_return);
            let over = if present_now.contains(who) { let_in().map_or(Frame(0), |o| o.at.0) } else { Frame(u64::MAX) };
            let left_out = without_their_moves(&mut all, &is, over);
            all.sort_unstable();
            drop(all.drain(..all.len().saturating_sub(LEFT_MOST)));
            let mut log = LeftSaid { who: Some(*who), left_out, ..LeftSaid::default() };
            if left_out > 0 && self.left.get(who).is_none_or(|l| l.left_out == 0) && all.is_empty() {
                self.left.entry(*who).or_default().left_out = left_out;
                self.left_said.push(log.clone());
            }
            let Some((first, _)) = all.first().copied() else { continue };
            let said = self.left.entry(*who).or_default();
            if all.iter().any(|(_, a)| !said.acts.contains(a)) {
                (said.next, said.times) = (present, 0);
            }
            if said.next > present {
                continue;
            }
            said.acts = all.iter().map(|(_, a)| *a).collect();
            said.next = Frame(present.0 + ms_to_frames(AGAIN_MS << said.times.min(LONGER), hz));
            said.times += 1;
            said.left_out = left_out;
            if said.times == 1 {
                log.frames = all.last().map(|(last, _)| (first, *last));
                all.iter().for_each(|(_, a)| *log.kinds.entry(is.get(a).map_or("other", |i| i.kind)).or_default() += 1);
                self.left_said.push(log);
            }
            say.push(ActsThere { nr: LEFT, upto: first.next(), acts: ActsOf::runs(said.acts.iter().copied()) });
        }
        if say.is_empty() {
            return;
        }
        let others: Vec<MemberKey> = agree.present().into_iter().filter(|m| *m != me && !quiet.contains(m)).collect();
        let Some(carries) = agree.carries() else { return };
        for (to, there) in others.iter().flat_map(|to| say.iter().map(move |t| (*to, t.clone()))) {
            carries.answer_acts(to, there);
        }
    }

    /// An answer about cells that came in, whoever gave it: which cells, and from which frame up to which what it names matters, if anybody asked for it.
    /// What it didn't reach is asked for again: soon if it got further, else ever more rarely.
    fn answered(
        &mut self,
        by: &MemberKey,
        there: &ActsThere,
        (present, hz): (Frame, u32),
    ) -> Option<(Arc<[Lack]>, Frame, Frame)> {
        let i = self.came_in.iter().position(|c| c.nr == there.nr)?;
        let c = &mut self.came_in[i];
        let of = (c.cells.clone(), c.from, c.to);
        if there.upto >= c.to {
            let c = self.came_in.swap_remove(i);
            self.closed.push((c.cells, c.since, c.to));
        } else if there.upto > c.from {
            (c.from, c.giver, c.times) = (there.upto, *by, 0);
            c.next = Frame(present.0 + ms_to_frames(ON_MS, hz));
            c.stuck.clear();
        } else {
            c.stuck.insert(*by);
        }
        Some(of)
    }

    /// Whether that is news.
    fn want(&mut self, what: ActAt, want: Want) -> bool {
        if want.who.is_empty() || self.wanted.len() >= MOST || self.wanted.contains_key(&what) {
            return false;
        }
        if let Some(by) = want.by {
            *self.open.entry(by).or_default() += 1;
        }
        self.wanted.insert(what, want);
        true
    }

    fn ask_about(
        &mut self,
        unlike: &[Unlike],
        carries: &mut dyn Carries,
        present: Frame,
        after: impl Fn(u64, u32) -> Frame,
    ) {
        self.asked.retain(|m, a| {
            let still = unlike.iter().any(|u| u.with == *m);
            if !still {
                // It fits: there is nothing to wait for.
                (a.answered, a.rounds) = (true, 0);
            }
            still || a.next > present
        });
        for u in unlike {
            let from = u.fitted.unwrap_or_default();
            let new = Asked {
                next: present,
                times: 0,
                until: u.now,
                from,
                rounds: 0,
                to: u.now,
                answered: false,
                read: from,
                on: None,
            };
            let a = self.asked.entry(u.with).or_insert(new);
            if a.from != from {
                // Another gap than the one they were asked about: that is asked soon, however long the last one took.
                let soon = a.next.min(after(ASK_AGAIN_MS, 0));
                *a = Asked { next: soon, rounds: a.rounds, ..new };
            }
            a.until = u.now;
            let again = a.next <= present;
            if again || a.on.is_some_and(|at| at <= present) {
                let places = ActPlaces::Both { wide: !u.acts };
                carries.ask_acts(u.with, AskActs { nr: 0, from: a.read, to: u.now, places });
                (a.to, a.on) = (u.now, None);
                self.counts.asked += 1;
            }
            // Asking on is no new round.
            if again {
                a.next = after(ASK_AGAIN_MS, a.times);
                (a.times, a.rounds) = (a.times + 1, a.rounds + 1);
            }
        }
    }

    fn fetch(
        &mut self,
        carries: &mut dyn Carries,
        (present, hz): (Frame, u32),
        (settled, there): (Frame, &BTreeSet<MemberKey>),
        after: impl Fn(u64, u32) -> Frame,
    ) {
        let (counts, lost) = (&mut self.counts, &mut self.lost);
        // Whoever may have it is gone: one of the others may have got it from them.
        for w in self.wanted.values_mut() {
            if !there.is_empty() && !w.who.iter().any(|m| there.contains(m)) {
                (w.who, w.next, w.times) = (there.iter().copied().collect(), present, 0);
            }
        }
        // What came and waits for its author's limit is neither asked for again nor given up. It was, ten times a second: whoever gave it sent it over and over and had nothing left to send of what somebody else had
        // done there, so whoever came to two players saw the second stand still for 5 s, and 7 s late after that (`1343p4`).
        // Also what is looked for no longer than up to now: else it is given up though it is here, as it isn't due just then (@chunks-reviewer).
        let is_due = |w: &Want| w.next <= present || w.ends.is_some_and(|ends| present >= ends);
        let due: Vec<ActAt> = self.wanted.iter().filter(|(_, w)| is_due(w)).map(|(a, _)| *a).collect();
        let waits = carries.waiting(&due);
        let mut gave: BTreeSet<MemberKey> = BTreeSet::new();
        self.wanted.retain(|a, w| {
            let came = carries.has_act(a);
            counts.came += u64::from(came);
            gave.extend(w.last_asked().filter(|_| came));
            let in_vain = !came
                && !waits.contains(a)
                && match w.ends {
                    Some(ends) => present >= ends,
                    None => w.next <= present && w.times >= AT_LEAST.max(ROUNDS * w.who.len() as u32),
                };
            counts.given_up += u64::from(in_vain);
            if in_vain && lost.len() < MOST {
                lost.push(*a);
            }
            !came && !in_vain && w.until >= settled
        });
        // Whoever gave some of it had no more to give just then: an answer holds what its giver may send at once, about 0.7 s of a
        // player's hands. They are asked for the rest soon, and it counts as asked for the first time.
        let soon = Frame(present.0 + ms_to_frames(ON_MS, hz));
        for w in self.wanted.values_mut().filter(|w| w.next > soon) {
            if w.last_asked().is_some_and(|m| gave.contains(&m)) {
                (w.next, w.times) = (soon, (w.times - 1) % w.who.len() as u32);
            }
        }
        self.open.clear();
        for by in self.wanted.values().filter_map(|w| w.by) {
            *self.open.entry(by).or_default() += 1;
        }
        // Those that follow each other in one chain and go to the same member go in one ask.
        let mut asks: Vec<(MemberKey, ActAt, u64)> = Vec::new();
        for (a, w) in self.wanted.iter_mut().filter(|(_, w)| w.next <= present) {
            if waits.contains(a) {
                w.next = soon;
                continue;
            }
            let of = w.who[w.times as usize % w.who.len()];
            let round = if w.ends.is_some() { w.times / w.who.len() as u32 } else { w.times };
            (w.next, w.times) = (after(AGAIN_MS, round), w.times + 1);
            match asks.last_mut() {
                Some((to, first, last))
                    if (*to, first.author, first.chain, *last + 1) == (of, a.author, a.chain, a.seq)
                        && a.seq - first.seq < AT_ONCE =>
                {
                    *last = a.seq;
                }
                _ => asks.push((of, *a, a.seq)),
            }
        }
        for (of, first, last) in asks {
            carries.fetch_acts(of, first, last);
        }
    }
}

fn ms_to_frames(ms: u64, hz: u32) -> u64 {
    (ms * u64::from(hz)).div_ceil(1_000)
}
