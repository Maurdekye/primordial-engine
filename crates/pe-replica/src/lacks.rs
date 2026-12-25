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
//! **One member can't fill the list** of what is missing with what there never was: only so much of what each says is open at a
//! time. And what several rounds of asking didn't bring is asked for no more, until somebody says again that it is there.
//!
//! Nothing agreed follows from any of it: what comes is an ordinary entry.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::acting::{ActAt, ActPlaces, ActsOf, ActsThere, AskActs, LEFT};
use pe_seams::holding::HoldsBack;
use pe_seams::statement::{Lack, MAX_LACKS, Unlike, outermost};
use pe_seams::told::{AboutActs, Carries, Tells};
use pe_seams::{Agreement, Frame, MemberKey};

use crate::follows::Follows;

/// How long, in thousandths of a second, two statements may differ before anybody asks: until then something is on its way.
const UNLIKE_MS: u64 = 1_000;
/// After an ask for an action, and after one about them, until the next one; each time twice as long, up to 32 times.
const AGAIN_MS: u64 = 500;
const ASK_AGAIN_MS: u64 = 2_000;
/// After an answer that got further without reaching the end: whoever gave it waits for the rest themselves.
const ON_MS: u64 = 100;
const LONGER: u32 = 5;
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
}

/// What the others were told that somebody left.
#[derive(Clone, Debug, Default)]
struct Left {
    acts: BTreeSet<ActAt>,
    /// Not before that frame once more, and how often so far.
    next: Frame,
    times: u32,
}

/// Cells that came in: what was done there from `from` on and before `to` is still to be asked for.
#[derive(Clone, Debug)]
struct CameIn {
    nr: u32,
    cells: Vec<Lack>,
    from: Frame,
    to: Frame,
    /// Who gave them. The others who have them are asked in turn with them, once they have given no answer that helps.
    giver: MemberKey,
    next: Frame,
    times: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Lacks {
    wanted: BTreeMap<ActAt, Want>,
    /// How many of them each one's answers named.
    open: BTreeMap<MemberKey, usize>,
    /// Who was asked which actions they have.
    asked: BTreeMap<MemberKey, Asked>,
    came_in: Vec<CameIn>,
    /// Of whom nobody hears from.
    left: BTreeMap<MemberKey, Left>,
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
            let cells = some.to_vec();
            self.came_in.push(CameIn { nr: self.nr, cells, from, to, giver, next: Frame(0), times: 0 });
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
            // Elsewhere there may be gaps: what acts there isn't sent here.
            if !tells.both_had(l.named_at, &me, &l.cell) {
                continue;
            }
            if agree.carries().is_some_and(|c| c.has_act(&l.what)) {
                continue;
            }
            let others = tells.others_with(&l.cell).into_iter().filter(|m| *m != l.what.author);
            let who = std::iter::once(l.what.author).chain(others).filter(|m| *m != me).collect();
            let is = self.want(l.what, (who, None), present, l.named_at);
            self.counts.named += u64::from(is);
            if is {
                let (w, c) = (&l.what, &l.cell);
                eprintln!("LACKS at {}: {:02x}{:02x} seq {} named at {} in {} {:?}", present.0, w.author.0[0], w.author.0[1], w.seq, l.named_at.0, c.level, c.c);
            }
        }
        // Something is told to have come here by an entry that didn't.
        for (what, who, until) in tells.uncaused() {
            if agree.carries().is_some_and(|c| !c.has_act(&what)) {
                let all: BTreeSet<MemberKey> = who.into_iter().chain([what.author]).filter(|m| *m != me).collect();
                let is = self.want(what, (all.into_iter().collect(), None), present, until);
                self.counts.leapt += u64::from(is);
                if is {
                    eprintln!("LACKS at {}: {:02x}{:02x} seq {} brought something here as of {}", present.0, what.author.0[0], what.author.0[1], what.seq, until.0);
                }
            }
        }
        let heard = agree.carries().map(|c| c.take_about_acts()).unwrap_or_default();
        for h in heard {
            match h {
                AboutActs::Asked { by, ask } => {
                    let needed = tells.needed_by(&by, &ask);
                    let there = follows.acted(&*agree, &ask, |f, c| tells.both_had(f, &by, c), &needed);
                    if let Some(c) = agree.carries() {
                        c.answer_acts(by, there);
                    }
                }
                AboutActs::Answered { by, there } => {
                    // What somebody left behind is asked for, settled or not: whatever is worked out again later needs it.
                    let (until, most) = match there.nr {
                        0 => {
                            let until = self.asked.get_mut(&by).map(|a| {
                                a.answered |= there.upto >= a.to;
                                a.until
                            });
                            (until, MOST_OF_ONE)
                        }
                        LEFT => (Some(after(LEFT_MS, 0)), LEFT_MOST),
                        _ => (self.answered(&by, &there, (present, hz)), MOST_OF_ONE),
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
                    if !new.is_empty() {
                        let (f, l) = (&new[0], &new[new.len() - 1]);
                        eprintln!("LACKS at {}: {} acts of {:02x}{:02x} seq {} to {}, answer {} up to {} by {:02x}{:02x}", present.0, new.len(), f.author.0[0], f.author.0[1], f.seq, l.seq, there.nr, there.upto.0, by.0[0], by.0[1]);
                    }
                    for a in new {
                        let new = u64::from(self.want(a, (vec![by, a.author], Some(by)), present, until));
                        let n = &mut self.counts;
                        *match there.nr {
                            0 => &mut n.unlike,
                            LEFT => &mut n.left,
                            _ => &mut n.before,
                        } += new;
                        n.left_late += new * u64::from(left && there.upto <= settled);
                    }
                }
            }
        }
        self.say_what_is_left(tells, agree, (me, settled, &quiet), (present, hz));
        let Some(carries) = agree.carries() else { return };
        self.ask_about(&unlike, carries, present, after);
        self.came_in.retain(|c| c.to > settled);
        for c in self.came_in.iter_mut().filter(|c| c.next <= present) {
            let mut who = vec![c.giver];
            if c.times > 0 {
                let others = c.cells.first().map(|l| tells.others_with(&l.cell)).unwrap_or_default();
                who.extend(others.into_iter().filter(|m| *m != c.giver && *m != me));
            }
            let places = ActPlaces::In(c.cells.clone());
            carries.ask_acts(who[c.times as usize % who.len()], AskActs { nr: c.nr, from: c.from, to: c.to, places });
            (c.next, c.times) = (after(AGAIN_MS, c.times), c.times + 1);
            self.counts.asked += 1;
        }
        self.fetch(carries, present, settled, after);
    }

    /// What those left who aren't heard from any more, and that lacks something here, is said to the others: at once if any of it
    /// is new, and all of it again ever more rarely, for whoever had no link just then, or still heard from its author.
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
        let mut say = Vec::new();
        for who in quiet {
            let mut all = tells.left_undone(who, from);
            all.sort_unstable();
            drop(all.drain(..all.len().saturating_sub(LEFT_MOST)));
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

    /// An answer about cells that came in, whoever gave it: up to which frame what it names matters, if anybody asked for it.
    /// What it didn't reach is asked for again: soon if it got further, else ever more rarely.
    fn answered(&mut self, by: &MemberKey, there: &ActsThere, (present, hz): (Frame, u32)) -> Option<Frame> {
        let i = self.came_in.iter().position(|c| c.nr == there.nr)?;
        let c = &mut self.came_in[i];
        let to = c.to;
        if there.upto >= to {
            self.came_in.swap_remove(i);
        } else if there.upto > c.from {
            (c.from, c.giver, c.times) = (there.upto, *by, 0);
            c.next = Frame(present.0 + ms_to_frames(ON_MS, hz));
        }
        Some(to)
    }

    /// `who` may have it, and `by`'s answer named it. Whether that is news.
    fn want(&mut self, what: ActAt, (who, by): (Vec<MemberKey>, Option<MemberKey>), now: Frame, until: Frame) -> bool {
        if who.is_empty() || self.wanted.len() >= MOST || self.wanted.contains_key(&what) {
            return false;
        }
        if let Some(by) = by {
            *self.open.entry(by).or_default() += 1;
        }
        self.wanted.insert(what, Want { who, by, next: now, times: 0, until });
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
            let new = Asked { next: present, times: 0, until: u.now, from, rounds: 0, to: u.now, answered: false };
            let a = self.asked.entry(u.with).or_insert(new);
            if a.from != from {
                // Another gap than the one they were asked about: that is asked soon, however long the last one took.
                let soon = a.next.min(after(ASK_AGAIN_MS, 0));
                *a = Asked { next: soon, rounds: a.rounds, ..new };
            }
            a.until = u.now;
            if a.next <= present {
                let places = ActPlaces::Both { wide: !u.acts };
                carries.ask_acts(u.with, AskActs { nr: 0, from, to: u.now, places });
                (a.next, a.to) = (after(ASK_AGAIN_MS, a.times), u.now);
                (a.times, a.rounds) = (a.times + 1, a.rounds + 1);
                self.counts.asked += 1;
            }
        }
    }

    fn fetch(&mut self, carries: &mut dyn Carries, present: Frame, settled: Frame, after: impl Fn(u64, u32) -> Frame) {
        let counts = &mut self.counts;
        self.wanted.retain(|a, w| {
            let came = carries.has_act(a);
            counts.came += u64::from(came);
            let in_vain = !came && w.next <= present && w.times >= AT_LEAST.max(ROUNDS * w.who.len() as u32);
            counts.given_up += u64::from(in_vain);
            !came && !in_vain && w.until >= settled
        });
        self.open.clear();
        for by in self.wanted.values().filter_map(|w| w.by) {
            *self.open.entry(by).or_default() += 1;
        }
        // Those that follow each other in one chain and go to the same member go in one ask.
        let mut asks: Vec<(MemberKey, ActAt, u64)> = Vec::new();
        for (a, w) in self.wanted.iter_mut().filter(|(_, w)| w.next <= present) {
            let of = w.who[w.times as usize % w.who.len()];
            (w.next, w.times) = (after(AGAIN_MS, w.times), w.times + 1);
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
