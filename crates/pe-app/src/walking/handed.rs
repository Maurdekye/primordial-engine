//! (Regions, step 4b; divergence.md 4.5m) Places that nobody who is here has as they are now: whoever had them last is gone, or their part
//! has ended because their machine is too slow. Those are still here, and nobody waits for them any more ([`crate::leap`]). What they had
//! to themselves has stood still since their last frame that counts, so its state then is the real one, and they have it.
//!
//! - **Whoever comes there asks them for it as of that frame,** once everybody else has said that they don't have it. Of several who
//!   are there it's the first one who came; the others get it from them.
//! - **It goes on from the frame at which somebody came,** with the time it missed, as any place does where nobody was. That it began from
//!   this copy everybody is told (entry 17). So it is theirs who are there from then on, and the slow one finds it with them.
//! - **No answer within [`ANSWERS`], or nobody slow had it:** then the newest older copy counts that anybody who is here has, in memory or in
//!   the domain's file. All are asked at once how old theirs is. What was there later goes in when somebody says that they have it.
//! - **Whoever says "not yet" to that is waited for** (case 44): what they have is the world of before a return that isn't in yet, and with it they have a newer one. They are asked again until they
//!   say how old theirs is, or are gone. Else this player would go on with their own copy of before, and what the others did there would be gone.
//! - **What this player had there themselves before two worlds were joined** is such a copy too, if the domain's file doesn't give the place
//!   ([`Handed::take_own_before`]): a place never begins empty where they had something.
//! - **Only if nobody has any** it begins empty.
//! - **If it comes too late** for the state of the frame at which somebody came, it goes on from a later one. But never over what this player has done there since (@engine-architect): if theirs was as
//!   new to begin with, or if they have edited anything there, theirs stays ([`Kept`]). Else what they built there meanwhile would be gone.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use pe_diverge::cells::MAX_CELLS;
use pe_seams::presence::walking::{Came, CellAsk, NotTaken, Says};
use pe_seams::presence::{Presences, Trail};
use pe_seams::statement::Ends;
use pe_seams::{CellKey, Frame, Hash, HostTime, MemberKey, NotPutIn, Places, Replica, Sealed};
use pe_world::presence::{Copied, Start};

/// How long the slow one's answer is waited for, and then that of each who has an older copy.
pub(super) const ANSWERS: Duration = Duration::from_secs(5);
/// How long until they are asked again.
const AGAIN: Duration = Duration::from_secs(2);
/// How long somebody who says that they'll have their older copy in a moment is waited for: they read it from a file, and have it
/// stepped.
const READS: Duration = Duration::from_secs(30);
/// How often a place is woken anew since it came too late.
const TRIES: u32 = 5;
/// For how many ticks a place waits for what it leans on elsewhere, such as the floor of a hall: five seconds.
pub(crate) const LEANS: u32 = 300;
/// How long a cell is remembered that this player has yet to come to.
const AHEAD: Duration = Duration::from_secs(300);

/// Who of those `linked` whose part has ended has the newest state of `cell`, and as of which frame: whoever had it last. Two who had it
/// together have the same. If somebody who isn't here had it after that, it is still the newest there is, and theirs counts once they
/// say so.
pub(super) fn holders(
    trail: &Trail,
    ends: &Ends,
    linked: &dyn Fn(&MemberKey) -> bool,
    (me, cell): (&MemberKey, &CellKey),
) -> Vec<(MemberKey, Frame)> {
    let over = |m: &MemberKey| ends.of(m).last().filter(|g| g.again.is_none()).map(|g| g.last);
    let had = |(m, last): (MemberKey, Frame)| Some((trail.last_by(&m, cell, last.next())?, last, m));
    let all = ends.newest().into_keys().filter(|m| m != me && linked(m));
    let mut all: Vec<_> = all.filter_map(|m| Some((m, over(&m)?))).filter_map(had).collect();
    all.sort_unstable_by_key(|&(had, last, m)| (Reverse((had, last)), m));
    let newest = all.first().map(|a| (a.0, a.1));
    all.into_iter().take_while(|a| Some((a.0, a.1)) == newest).map(|(_, last, m)| (m, last)).collect()
}

fn alone(cell: &CellKey) -> CellAsk {
    CellAsk { cell: *cell, within: false, have: None }
}

/// Who fetches `cell` for everybody: the first of those who are there and can be asked.
fn is_first(all: &Presences, cell: &CellKey, me: &MemberKey, here: &dyn Fn(&MemberKey) -> bool) -> bool {
    let there = all.holding(cell).filter(|h| h.who == *me || here(&h.who));
    there.map(|h| (h.since, h.who)).min().is_some_and(|(_, who)| who == *me)
}

/// The frame from which on it goes on: that at which the first of those who are there came.
fn wakes(all: &Presences, cell: &CellKey) -> Option<Frame> {
    all.in_cell(cell).map(|(_, since)| since).min()
}

/// The moment.
pub(super) struct At<'a> {
    pub me: &'a MemberKey,
    pub now: HostTime,
    pub all: &'a Presences,
    pub trail: &'a Trail,
    pub ends: &'a Ends,
    /// Whether somebody is here, in one world with this side.
    pub linked: &'a dyn Fn(&MemberKey) -> bool,
    /// All of those.
    pub others: &'a [MemberKey],
    pub present: Frame,
}

/// What of a cell is here.
pub(super) struct Own<'a> {
    /// Whether it is here as it is now.
    pub here: &'a dyn Fn(&CellKey) -> bool,
    /// Whether somebody whose part goes on will have it in a moment.
    pub soon: &'a dyn Fn(&CellKey) -> bool,
    /// From when this machine's own older copy is, in memory or in the domain's file ([`Says::Older`]).
    pub older: &'a dyn Fn(&CellKey) -> Option<Frame>,
}

#[derive(Clone, Debug)]
struct Wanting {
    /// Since when nobody else has it, and since when it is this player who asks.
    since: HostTime,
    turn: Option<HostTime>,
    asked: Option<HostTime>,
    /// How often they were asked: of several the next one each time.
    times: usize,
    /// They gave something wrong.
    refused: bool,
    /// It is here and gets the time it missed.
    comes: bool,
    /// What the others said of their older copies.
    said: BTreeMap<MemberKey, Option<Frame>>,
    /// Who can't say it yet, and when they said so last; and when all were asked last.
    not_yet: BTreeMap<MemberKey, HostTime>,
    asked_age: HostTime,
    /// The older copies that are still to be tried, the newest first. Since when the first of them is, and when whoever has it last
    /// said something of it.
    older: Option<Vec<(Frame, MemberKey)>>,
    tried: HostTime,
    heard: HostTime,
    /// Until when it is kept though this player isn't there yet.
    until: HostTime,
    /// Nobody is there: what comes of it stands ([`Else::Nothing`]).
    stands: bool,
    /// Somebody has an older copy.
    any: bool,
    /// Together with others this machine's own copy couldn't go in, so it is tried by itself.
    by_itself: bool,
}

impl Wanting {
    /// From the beginning.
    fn anew(now: HostTime, until: HostTime) -> Wanting {
        Wanting {
            since: now,
            turn: None,
            asked: None,
            times: 0,
            refused: false,
            comes: false,
            said: BTreeMap::new(),
            not_yet: BTreeMap::new(),
            asked_age: now,
            older: None,
            tried: now,
            heard: now,
            until,
            stands: false,
            any: false,
            by_itself: false,
        }
    }

    /// What `who` said of their older copy.
    fn hear(&mut self, who: MemberKey, older: Option<Frame>) {
        if self.older.is_none() {
            self.not_yet.remove(&who);
            self.said.insert(who, older);
        } else if older.is_none() && self.is_tried(&who) {
            self.refused = true;
        }
    }

    /// `who` can't say yet how old theirs is, or give it: it is on its way from their file, or their return isn't in.
    fn hear_not_yet(&mut self, who: MemberKey, now: HostTime) {
        if self.older.is_none() {
            self.said.remove(&who);
            self.not_yet.insert(who, now);
        } else if self.is_tried(&who) {
            self.heard = now;
        }
    }

    /// Whether `who`'s older copy is the one that is being tried.
    fn is_tried(&self, who: &MemberKey) -> bool {
        self.older.as_ref().and_then(|o| o.first()).is_some_and(|(_, m)| m == who)
    }
}

/// What somebody was asked for.
#[derive(Debug)]
struct Asked {
    of: MemberKey,
    last: Frame,
    cells: Vec<CellKey>,
}

struct OnItsWay {
    /// It is this machine's own.
    own: bool,
    /// The slow one whose place it is, and their last frame. `None` for an older copy.
    slow: Option<(MemberKey, Frame)>,
    /// Each with its hash and the frame from which it is.
    cells: Vec<(CellKey, Hash, Frame)>,
    /// Who gave it, and the frame of the state it is made of.
    copy: (MemberKey, Frame),
    place: Sealed,
    /// `None`: nobody is there, so it stands.
    wakes: Option<Frame>,
    /// The same as it was at first: when somebody came.
    came: Option<Frame>,
    tries: u32,
    /// For how many ticks what it leans on elsewhere was waited for ([`Places::waits_for`]).
    waited: u32,
    /// Its minute is being stepped.
    waking: Option<Receiver<Option<Sealed>>>,
}

/// What is to be done about a cell that they didn't give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Else {
    /// This machine's own older copy is the newest there is.
    Own(CellKey),
    /// It begins empty, from this frame on.
    Empty(CellKey, Frame),
    /// The same where nobody is present: it stands there empty, and nobody is told as long as it stays so.
    Nothing(CellKey),
}

/// Why what is on its way for a cell doesn't go in where this player has been since they came: it came too late for that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kept {
    /// It is no newer than what this player had when they came.
    AsNew,
    /// It is, but so much was edited there since, by them or others.
    Edited(usize),
}

impl Kept {
    /// What such a place goes on from, for everybody to be told: this player's own version, by its hash now. Never the copy that came too late, though it may have been the same once: whoever begins from
    /// that one in time says so too, each would take the other's place for the same as theirs, and two different ones would stay (@engine-architect). `own`: up to when theirs was right, `came`: when they
    /// came, `copy`: up to when that copy is. If that is newer, theirs counts as new as it, for what they edited there since: of the two the one counts that began first, and the other player fetches it.
    pub fn goes_on_from(self, hash: Hash, (own, came): (Frame, Frame), copy: Frame, steps_before: u64) -> Copied {
        let as_of = match self {
            Kept::AsNew => own.min(came).max(copy),
            Kept::Edited(_) => copy,
        };
        Copied { hash, step: steps_before.saturating_add(as_of.0) }
    }
}

/// How a place went on that somebody came to, for the log: in case 28 one had a player in it as they were two seconds before, though they had been there all the while.
#[derive(Clone, Copy, Debug)]
pub(super) struct Woke {
    pub cell: CellKey,
    /// Up to when whoever gave the copy says that they had it, whose it is, and the frame of the state it was made of.
    pub as_of: Frame,
    pub copy: (MemberKey, Frame),
    /// When somebody came there, the frame from which on it goes on, and how often that was put off since the state of the right one was gone.
    pub came: Option<Frame>,
    pub wakes: Option<Frame>,
    pub tries: u32,
}

/// What went in ([`Handed::bring`]).
#[derive(Debug, Default)]
pub(super) struct Brought {
    /// How cells began, for everybody to be told.
    pub starts: Vec<Start>,
    /// The same, for the log.
    pub woke: Vec<Woke>,
    /// Older copies that stand where nobody is, each with its hash and the frame from which it is.
    pub stand: Vec<(CellKey, Hash, Frame)>,
    /// Of which the older copy couldn't go in where nobody is: what stands there already stays, and what is missing waits until somebody comes.
    pub stay: Vec<CellKey>,
    /// Which stay as this player has worked them out since they came: what was on its way is no newer than theirs was then, and came too late.
    pub own: Vec<(Woke, Kept)>,
}

/// What is to be asked for now: of whom, as of which of their frames.
pub(super) type Asks = (MemberKey, Frame, Vec<CellAsk>);

/// What is to be done now.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Next {
    /// Of the slow ones.
    pub slow: Vec<Asks>,
    /// How old everybody's older copy of these is.
    pub how_old: Vec<CellAsk>,
    /// Older copies, of whom.
    pub older: BTreeMap<MemberKey, Vec<CellAsk>>,
    pub other: Vec<Else>,
}

/// ([Module docs](self))
#[derive(Default)]
pub(super) struct Handed {
    wants: BTreeMap<CellKey, Wanting>,
    asked: Vec<Asked>,
    ways: Vec<OnItsWay>,
    /// What is stepped is waited for: on scripted time.
    pub waits: bool,
    /// Whatever comes is three seconds late, and the state of the right frame is gone by then.
    #[cfg(test)]
    pub late: bool,
    #[cfg(test)]
    pub were_late: u64,
}

impl Handed {
    /// This player lacks `cell`, and all who can be asked for it say that they don't have it.
    pub fn want(&mut self, cell: CellKey, now: HostTime) {
        self.wants.entry(cell).or_insert_with(|| Wanting::anew(now, now.plus(AHEAD)));
    }

    /// One look.
    pub fn look(&mut self, at: &At<'_>, own: &Own<'_>) -> Next {
        let (mut next, mut slow) = (Next::default(), BTreeMap::<(MemberKey, Frame, Frame), Vec<CellAsk>>::new());
        self.wants.retain(|cell, w| {
            if (own.here)(cell) {
                return false;
            }
            // Time runs there only once somebody is there, and nothing is missed before that. Where nobody is, but this player's range ends
            // beside it, it stands in until then: what flies in there would stay a guess otherwise, and the place it came from with it.
            let from = wakes(at.all, cell);
            let beside = || at.all.range(at.me).is_some_and(|r| r.ring_since(cell).is_some());
            let stands = from.is_none() && beside();
            let from = if stands { Some(at.present) } else { from.filter(|_| at.all.present(at.me, cell).is_some()) };
            let Some(from) = from.filter(|_| !(own.soon)(cell)) else {
                if !w.comes {
                    *w = Wanting::anew(at.now, w.until);
                }
                return at.now < w.until;
            };
            if w.stands != stands && !w.comes {
                *w = Wanting { stands, ..Wanting::anew(at.now, w.until) };
            }
            // Whoever isn't the first one has it from them, unless nothing comes of it. If the first one goes, the next one is it. What stands
            // in everybody has by themselves: nobody hands that on as the real one.
            if !w.comes
                && w.turn.is_none()
                && (stands || is_first(at.all, cell, at.me, at.linked) || at.now >= w.since.plus(4 * ANSWERS))
            {
                (w.turn, w.asked_age) = (Some(at.now), at.now);
                next.how_old.push(alone(cell));
            }
            let Some(turn) = w.turn.filter(|_| !w.comes) else { return true };
            let of = holders(at.trail, at.ends, at.linked, (at.me, cell));
            let left = match &mut w.older {
                Some(left) => left,
                none => {
                    let waits = at.now < turn.plus(ANSWERS);
                    if waits && !of.is_empty() && !w.refused {
                        let (of, last) = of[w.times % of.len()];
                        let cells = slow.entry((of, last, from)).or_default();
                        if w.asked.is_none_or(|t| at.now >= t.plus(AGAIN)) && cells.len() < MAX_CELLS {
                            (w.asked, w.times) = (Some(at.now), w.times + 1);
                            cells.push(alone(cell));
                        }
                        return true;
                    }
                    if waits && at.others.iter().any(|m| !w.said.contains_key(m)) {
                        return true;
                    }
                    // Not for good if they fall silent.
                    let says_so = |m: &MemberKey| w.not_yet.get(m).is_some_and(|t| at.now < t.plus(3 * ANSWERS));
                    if at.others.iter().any(says_so) {
                        if at.now >= w.asked_age.plus(ANSWERS) {
                            w.asked_age = at.now;
                            next.how_old.push(alone(cell));
                        }
                        return true;
                    }
                    let of_others = at.others.iter().filter_map(|m| Some(((*w.said.get(m)?)?, *m)));
                    let mut all: Vec<_> = of_others.chain((own.older)(cell).map(|f| (f, *at.me))).collect();
                    // Of two from one frame this machine's own, which needn't come from anywhere.
                    all.sort_unstable_by_key(|&(f, m)| (Reverse(f), m != *at.me, m));
                    (w.refused, w.asked, w.tried, w.heard) = (false, None, at.now, at.now);
                    w.any = !all.is_empty();
                    none.insert(all)
                }
            };
            let nothing = at.now >= w.heard.plus(ANSWERS) || at.now >= w.tried.plus(READS);
            if !left.is_empty() && (w.refused || nothing) {
                left.remove(0);
                (w.refused, w.asked, w.tried, w.heard) = (false, None, at.now, at.now);
            }
            match left.first() {
                // Somebody has it from before and can't give it now, as from a file: that isn't nothing.
                None if stands && w.any => *w = Wanting::anew(at.now, w.until),
                None if stands => next.other.push(Else::Nothing(*cell)),
                None => next.other.push(Else::Empty(*cell, from)),
                Some((_, who)) if who == at.me => {
                    if w.asked.is_none() {
                        w.asked = Some(at.now);
                        next.other.push(Else::Own(*cell));
                    }
                }
                Some((_, who)) => {
                    let cells = next.older.entry(*who).or_default();
                    if w.asked.is_none_or(|t| at.now >= t.plus(AGAIN)) && cells.len() < MAX_CELLS {
                        w.asked = Some(at.now);
                        cells.push(alone(cell));
                    }
                }
            }
            true
        });
        next.older.retain(|_, cells| !cells.is_empty());
        for ((of, last, _), cells) in slow.into_iter().filter(|(_, cells)| !cells.is_empty()) {
            let all = || cells.iter().map(|a| a.cell);
            // Of the same cells asked for before, whichever answer comes first is taken.
            self.asked.retain(|a| a.of != of || a.last != last || !all().any(|c| a.cells.contains(&c)));
            self.asked.push(Asked { of, last, cells: all().collect() });
            next.slow.push((of, last, cells));
        }
        next
    }

    pub fn is_idle(&self) -> bool {
        self.wants.is_empty()
    }

    /// Whether this machine's own copy of `cell` goes in together with those of other cells: where nobody is it only stands. As somebody leaves, there can be hundreds of
    /// them in one tick, and one by one each costs most of what all of them do (case 27: 440 ms for 244).
    pub fn goes_with_others(&self, cell: &CellKey) -> bool {
        self.wants.get(cell).is_some_and(|w| w.stands && !w.by_itself)
    }

    /// Together they couldn't go in. Each is tried by itself with the next look: one that can't doesn't keep the others out.
    fn part(&mut self, cells: &[(CellKey, Hash, Frame)], now: HostTime) {
        for (c, ..) in cells {
            let Some(w) = self.wants.get_mut(c) else { continue };
            (w.comes, w.by_itself, w.asked) = (false, true, None);
            (w.tried, w.heard) = (now, now);
        }
    }

    /// This machine's world has been replaced by another one ([`super::Walking::forget_asked`]): what is lacking in that one is looked for from the beginning, and nothing goes in that was on its way.
    pub fn forget(&mut self) {
        self.wants.clear();
        self.asked.clear();
        self.ways.clear();
    }

    /// The cells that are still looked for.
    pub fn wanted(&self) -> impl Iterator<Item = &CellKey> {
        self.wants.keys()
    }

    /// Whether this is an answer to one of those.
    pub fn is_of(&self, from: &MemberKey, at: Frame, cells: &[(CellAsk, Says)]) -> bool {
        self.found(from, at, cells).is_some()
    }

    fn found(&self, from: &MemberKey, at: Frame, cells: &[(CellAsk, Says)]) -> Option<usize> {
        let same = |a: &Asked| a.cells.iter().eq(cells.iter().map(|(c, _)| &c.cell));
        self.asked.iter().position(|a| a.of == *from && a.last == at && same(a))
    }

    /// `from`'s answer, signed or not. An error if it isn't what they say it is.
    pub fn take(
        &mut self,
        (from, signed): (MemberKey, bool),
        came: &Came<'_>,
        at: &At<'_>,
        places: &mut dyn Places,
    ) -> Result<(), NotTaken> {
        let Some(i) = self.found(&from, came.at, came.cells) else { return Ok(()) };
        self.asked.remove(i);
        let cells = came.cells.iter().filter_map(|(a, says)| match says {
            Says::Here(hash) => Some((a.cell, *hash, came.at)),
            _ => None,
        });
        // In a cube with nothing smaller in it then something may be now, if somebody has come there.
        let since = |c: &CellKey| at.trail.others_came(c, true, &from, (came.at, at.present));
        let take = |places: &mut dyn Places| places.handed(came, &since);
        self.let_come(Some((from, came.at)), (from, came.at), (cells.collect(), signed), at, &take, places)
    }

    /// `from`'s word on their older copies ([`Next::how_old`]), or one of them ([`Next::older`]). An error if it isn't what they say it
    /// is. This machine's own comes in the same way.
    pub fn take_older(
        &mut self,
        (from, signed): (MemberKey, bool),
        came: &Came<'_>,
        at: &At<'_>,
        places: &mut dyn Places,
    ) -> Result<(), NotTaken> {
        let mut cells = Vec::new();
        for (a, says) in came.cells {
            let Some(w) = self.wants.get_mut(&a.cell) else { continue };
            match says {
                Says::Older(f) => w.hear(from, Some((*f).min(at.present))),
                Says::NotYet => w.hear_not_yet(from, at.now),
                Says::NoRoom => {}
                Says::Here(hash) => {
                    let first = w.older.as_ref().and_then(|o| o.first()).filter(|(_, m)| *m == from && !w.comes);
                    cells.extend(first.map(|(f, _)| (a.cell, *hash, *f)));
                }
                Says::NotWhole | Says::NotKept | Says::Same | Says::Guess(_) | Says::TooMuch => w.hear(from, None),
            }
        }
        // All of it goes in or nothing: what isn't wanted any more has come otherwise, and the rest is asked for again.
        let here = came.cells.iter().filter(|(_, says)| matches!(says, Says::Here(_))).count();
        if cells.is_empty() || cells.len() < here {
            return Ok(());
        }
        self.let_come(None, (from, came.at), (cells, signed), at, &|places| places.handed_older(came), places)
    }

    /// These as this machine's own world had them before it was joined with another one ([`Places::own_before`]), each up to when that is right: like any older copy of its own.
    pub fn take_own_before(&mut self, cells: &[(CellKey, Frame)], at: &At<'_>, places: &mut dyn Places) -> bool {
        let named: Vec<CellKey> = cells.iter().map(|(c, _)| *c).collect();
        let Some((copy, of, hashes)) = places.own_before(&named) else { return false };
        let cells = cells.iter().zip(hashes).map(|((c, had), hash)| (*c, hash, *had)).collect();
        let copy = std::cell::Cell::new(Some(copy));
        let take = |_: &mut dyn Places| copy.take().ok_or(NotTaken::Whole);
        self.let_come(None, (*at.me, of), (cells, true), at, &take, places).is_ok()
    }

    /// What came goes on its way, for those of the cells that are still wanted.
    fn let_come(
        &mut self,
        slow: Option<(MemberKey, Frame)>,
        copy: (MemberKey, Frame),
        (mut cells, signed): (Vec<(CellKey, Hash, Frame)>, bool),
        at: &At<'_>,
        take: &dyn Fn(&mut dyn Places) -> Result<Sealed, NotTaken>,
        places: &mut dyn Places,
    ) -> Result<(), NotTaken> {
        cells.retain(|(c, ..)| self.wants.contains_key(c));
        let place = if signed { take(places) } else { Err(NotTaken::Wrong("not signed")) };
        let place = match place {
            Ok(place) => place,
            Err(why) => {
                self.refuse(cells.iter().map(|(c, ..)| c));
                return Err(why);
            }
        };
        // Several can come at once: those for which time runs, or those for which it doesn't.
        let runs = |c: &CellKey| self.wants.get(c).is_some_and(|w| !w.stands);
        let wakes = cells.iter().filter(|(c, ..)| runs(c)).filter_map(|(c, ..)| wakes(at.all, c)).min();
        if cells.is_empty() || cells.iter().any(|(c, ..)| runs(c) != wakes.is_some()) {
            return Ok(());
        }
        for (c, ..) in &cells {
            self.wants.get_mut(c).into_iter().for_each(|w| w.comes = true);
        }
        let own = copy.0 == *at.me;
        self.ways.push(OnItsWay {
            own,
            slow,
            cells,
            copy,
            place,
            wakes,
            came: wakes,
            tries: 0,
            waited: 0,
            waking: None,
        });
        Ok(())
    }

    /// Nothing comes of what is being tried for these: the next one's turn.
    pub fn refuse<'a>(&mut self, cells: impl Iterator<Item = &'a CellKey>) {
        for c in cells {
            self.wants.get_mut(c).into_iter().for_each(|w| (w.comes, w.refused) = (false, true));
        }
    }

    /// Each tick: what is ready goes in.
    ///
    /// `own`: whether a cell stays as it is here though something as of the first frame is on its way, if this machine's player has been there since the second one.
    pub fn bring(
        &mut self,
        replica: &mut dyn Replica,
        steps_before: u64,
        now: HostTime,
        own: &dyn Fn(&dyn Replica, &CellKey, Frame, Frame) -> Option<Kept>,
    ) -> Brought {
        let mut brought = Brought::default();
        if self.ways.is_empty() {
            return brought;
        }
        let as_of = replica.walks().and_then(|w| w.asks_as_of());
        let (frame, ends) = (replica.frame(), replica.ends());
        for mut way in std::mem::take(&mut self.ways) {
            // Their part ended elsewhere after all, or they have gone on: that state isn't the real one, or is theirs again.
            let theirs =
                |(m, last): (MemberKey, Frame)| ends.of(&m).last().is_some_and(|g| g.again.is_none() && g.last == last);
            // Or somebody who has it as it is now has given it.
            let wanted = way.cells.iter().all(|(c, ..)| self.wants.get(c).is_some_and(|w| w.comes));
            let Some(places) = replica.places().filter(|_| wanted && way.slow.is_none_or(theirs)) else {
                for (c, ..) in &way.cells {
                    self.wants.get_mut(c).into_iter().for_each(|w| *w = Wanting::anew(now, w.until));
                }
                continue;
            };
            if way.wakes.is_none() {
                match way.stand(places, as_of) {
                    Ok(false) => self.ways.push(way),
                    Ok(true) => {
                        way.cells.iter().for_each(|(c, ..)| drop(self.wants.remove(c)));
                        brought.stand.append(&mut way.cells);
                    }
                    Err(()) if way.own && way.cells.len() > 1 => self.part(&way.cells, now),
                    // As if nobody were beside it.
                    Err(()) => {
                        way.cells.iter().for_each(|(c, ..)| drop(self.wants.remove(c)));
                        brought.stay.extend(way.cells.iter().map(|(c, ..)| *c));
                    }
                }
                continue;
            }
            #[cfg(test)]
            if let (true, Some(wakes), 0) = (self.late, way.wakes, way.tries) {
                if frame.0 >= wakes.0 + 180 {
                    _ = way.later(places, frame);
                    self.were_late += 1;
                }
                self.ways.push(way);
                continue;
            }
            let kept = way.kept(&|c, as_of, came| own(&*replica, c, as_of, came));
            if kept.iter().any(Option::is_some) {
                // The others of them are looked for anew, by themselves.
                for (&(cell, _, as_of), kept) in way.cells.iter().zip(kept) {
                    let Some(kept) = kept else {
                        self.wants.get_mut(&cell).into_iter().for_each(|w| *w = Wanting::anew(now, w.until));
                        continue;
                    };
                    self.wants.remove(&cell);
                    let (copy, came, wakes, tries) = (way.copy, way.came, way.wakes, way.tries);
                    brought.own.push((Woke { cell, as_of, copy, came, wakes, tries }, kept));
                }
                continue;
            }
            let Some(places) = replica.places() else {
                self.ways.push(way);
                continue;
            };
            match way.step(places, frame, self.waits) {
                Ok(false) => self.ways.push(way),
                Ok(true) => {
                    let copy = |hash, at: Frame| Copied { hash, step: steps_before.saturating_add(at.0) };
                    let start = |&(cell, hash, at): &_| Start::Copy { cell, copy: copy(hash, at) };
                    brought.starts.extend(way.cells.iter().map(start));
                    let woke = |&(cell, _, as_of): &_| Woke {
                        cell,
                        as_of,
                        copy: way.copy,
                        came: way.came,
                        wakes: way.wakes,
                        tries: way.tries,
                    };
                    brought.woke.extend(way.cells.iter().map(woke));
                    way.cells.iter().for_each(|(c, ..)| drop(self.wants.remove(c)));
                }
                Err(why) => {
                    crate::err!("regions: a place that nobody has couldn't go on: {why}");
                    self.refuse(way.cells.iter().map(|(c, ..)| c));
                }
            }
        }
        brought
    }

    /// These began otherwise.
    pub fn begun(&mut self, cells: &[CellKey]) {
        cells.iter().for_each(|c| drop(self.wants.remove(c)));
    }
}

impl OnItsWay {
    /// Whether it is in, for one that stands: as of a frame before which nobody can come any more, so whoever does wakes it.
    fn stand(&mut self, places: &mut dyn Places, as_of: Option<Frame>) -> Result<bool, ()> {
        let Some(at) = as_of else { return Ok(false) };
        match places.put_in(places.stands(&self.place, at, &|_| false).ok_or(())?) {
            Ok(_) | Err(NotPutIn::Whole) => Ok(true),
            Err(NotPutIn::When) if self.tries < TRIES => {
                self.tries += 1;
                Ok(false)
            }
            Err(_) => Err(()),
        }
    }

    /// Whether it is in.
    fn step(&mut self, places: &mut dyn Places, frame: Frame, waits: bool) -> Result<bool, &'static str> {
        let wakes = self.wakes.ok_or("nobody is there")?;
        if self.waking.is_none() {
            // The state it goes on from is there once that frame is stepped.
            if wakes >= frame {
                return Ok(false);
            }
            if self.waited < LEANS && places.waits_for(&self.place, wakes) {
                self.waited += 1;
                return Ok(false);
            }
            let Some(run) = places.wake(&self.place, wakes) else { return self.later(places, frame) };
            let (says, woken) = channel();
            let run = move || {
                crate::world::lower_priority();
                let _ = says.send(run());
            };
            std::thread::Builder::new().name("pe-handed".into()).spawn(run).map_err(|_| "no thread for it")?;
            self.waking = Some(woken);
        }
        let Some(waking) = &self.waking else { return Ok(false) };
        let woken = match waits {
            true => waking.recv_timeout(Duration::from_secs(60)).map_err(|_| TryRecvError::Disconnected),
            false => waking.try_recv(),
        };
        let woken = match woken {
            Ok(Some(woken)) => woken,
            Err(TryRecvError::Empty) => return Ok(false),
            Ok(None) | Err(TryRecvError::Disconnected) => return Err("what happened there since couldn't be stepped"),
        };
        match places.put_in(woken) {
            Ok(_) | Err(NotPutIn::Whole) => Ok(true),
            Err(NotPutIn::When) => self.later(places, frame),
            Err(NotPutIn::NoPlace) => Err("the replica doesn't know it"),
        }
    }

    /// Which of its cells stay as they are here ([`Handed::bring`]'s `own`): none if it is in time, or what somebody slow had last, which is the real one.
    fn kept(&self, own: &dyn Fn(&CellKey, Frame, Frame) -> Option<Kept>) -> Vec<Option<Kept>> {
        let late = self.came.filter(|_| self.tries > 0 && self.slow.is_none());
        self.cells.iter().map(|(c, _, as_of)| own(c, *as_of, late?)).collect()
    }

    /// The state of the frame it was to go on from is gone, so it does from the next one instead.
    fn later(&mut self, places: &mut dyn Places, frame: Frame) -> Result<bool, &'static str> {
        (self.tries, self.waking, self.wakes) = (self.tries + 1, None, Some(frame.next()));
        if self.tries > TRIES {
            return Err("it always came too late");
        }
        places.keep_state(frame.next());
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, Event, ORDINARY, Reach};
    use pe_seams::statement::Gap;
    use pe_seams::{Offset, Pos};

    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const X: MemberKey = MemberKey([2; 32]);
    const Z: MemberKey = MemberKey([3; 32]);
    const GONE: MemberKey = MemberKey([4; 32]);

    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    fn centres(x: i128) -> Centres {
        let at = Pos::ORIGIN.checked_add(Offset([(x as f64 + 0.5) * 32.0, 1.0, 1.0])).expect("in range");
        Centres::of(at, ORDINARY).expect("a place")
    }

    /// Everybody stands in a cell from a frame on, and has the one on each side.
    fn trail(of: &[(MemberKey, u64, i128)], ends: &Ends) -> Trail {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        for (i, &(who, f, x)) in of.iter().enumerate() {
            t.add(Frame(f), i as u64 + 1, Event::Signed { who, centres: centres(x), jumps: true });
        }
        ends.iter().for_each(|(who, gap)| _ = t.end(who, &gap));
        t
    }

    fn ends(of: &[(MemberKey, u64, Option<u64>)]) -> Ends {
        let gap = |&(who, last, again): &(MemberKey, u64, Option<u64>)| {
            (who, Gap { begun: Frame(last + 60), last: Frame(last), again: again.map(Frame) })
        };
        of.iter().map(gap).collect()
    }

    fn linked(m: &MemberKey) -> bool {
        *m != GONE
    }

    /// X had cells 9 to 11 to themselves when their part ended at frame 1,000, and had been in 20 before. I come to both later.
    /// Red with whoever had a cell last asked though they have gone on, and with one of two asked who had it earlier.
    #[test]
    fn the_real_state_is_with_whoever_had_it_last_when_their_part_ended() {
        let stood =
            [(X, 10, 20), (ME, 10, 0), (Z, 10, 40), (GONE, 10, 40), (X, 500, 10), (ME, 1_500, 12), (Z, 990, 12)];
        let of = |e: &Ends, more: &[(MemberKey, u64, i128)], c: i128| {
            let all: Vec<_> = stood.iter().chain(more).copied().collect();
            holders(&trail(&all, e), e, &linked, (&ME, &cell(c)))
        };
        let over = ends(&[(X, 1_000, None)]);
        let has = vec![(X, Frame(1_000))];
        assert_eq!(
            [10, 11, 20, 30].map(|c| of(&over, &[], c)),
            [has.clone(), has.clone(), has.clone(), vec![]],
            "Z came to 11"
        );
        assert_eq!(of(&ends(&[(X, 1_000, Some(1_800))]), &[], 10), [], "they have gone on");
        assert_eq!(of(&over, &[(GONE, 1_200, 10)], 10), has, "nobody who is here has anything newer");
        // Two slow ones: it is the later one's.
        let two = ends(&[(X, 1_000, None), (Z, 1_100, None)]);
        assert_eq!(of(&two, &[(Z, 1_060, 10)], 10), [(Z, Frame(1_100))]);
        let both = ends(&[(X, 1_000, None), (Z, 1_000, None)]);
        let either = [(X, Frame(1_000)), (Z, Frame(1_000))];
        assert_eq!(of(&both, &[], 11), either, "they had it together");
    }

    fn none(_: &CellKey) -> bool {
        false
    }

    /// The first one who is there asks, again after two seconds, and waits for five. Then their own older copy counts, or it begins empty,
    /// from the frame on at which somebody came. Whoever came second waits for the first. Red with everybody asking for themselves.
    #[test]
    fn the_first_one_there_asks_and_doesn_t_wait_for_good() {
        let over = ends(&[(X, 1_000, None)]);
        let t = trail(&[(X, 10, 10), (ME, 10, 0), (Z, 10, 30), (ME, 1_500, 10), (Z, 1_600, 10)], &over);
        let all = t.at(Frame(2_000));
        for (me, file) in [(ME, true), (ME, false), (Z, false)] {
            let others = if me == ME { [X, Z] } else { [X, ME] };
            let at = |secs: f64| At {
                me: &me,
                now: HostTime((secs * 1e9) as i64),
                all: &all,
                trail: &t,
                ends: &over,
                linked: &linked,
                others: &others,
                present: Frame(2_000),
            };
            let mut h = Handed::default();
            h.want(cell(10), HostTime(0));
            let older = |_: &CellKey| file.then_some(Frame(0));
            let mut look = |secs: f64| {
                let next = h.look(&at(secs), &Own { here: &none, soon: &none, older: &older });
                let slow: Vec<_> = next.slow.iter().map(|(of, last, c)| (*of, last.0, c.len())).collect();
                (slow, next.how_old.len(), next.other)
            };
            let (one, empty) = (vec![(X, 1_000, 1)], vec![Else::Empty(cell(10), Frame(1_500))]);
            if me == Z {
                assert_eq!([0.0, 19.9].map(&mut look), [(vec![], 0, vec![]), (vec![], 0, vec![])]);
                assert_eq!(look(20.0), (one, 1, vec![]), "nothing came of it");
                assert_eq!(look(25.0), (vec![], 0, empty));
                continue;
            }
            let first = [(one.clone(), 1, vec![]), (vec![], 0, vec![]), (one, 0, vec![])];
            assert_eq!([0.0, 1.9, 2.0].map(&mut look), first);
            if file {
                assert_eq!(look(5.0), (vec![], 0, vec![Else::Own(cell(10))]));
                assert!(look(9.9).2.is_empty());
                assert_eq!(look(10.0), (vec![], 0, empty));
            } else {
                assert_eq!(look(5.0), (vec![], 0, empty));
            }
            let next = h.look(&at(31.0), &Own { here: &|_| true, soon: &none, older: &older });
            assert!(next == Next::default() && h.is_idle(), "it is here");
        }
    }

    /// The first one who came leaves before the place is there: the second one asks, and waits for the answer as long as anybody. While
    /// somebody whose part goes on says that they will have it in a moment, nobody is asked. Red with the second one waiting on, and with
    /// the time they had waited for the first one counted.
    #[test]
    fn if_the_first_one_goes_the_next_one_asks() {
        let over = ends(&[(X, 1_000, None)]);
        let stood = [(X, 10, 10), (ME, 10, 0), (Z, 10, 30), (ME, 1_500, 10), (Z, 1_600, 10), (ME, 1_900, 40)];
        let t = trail(&stood, &over);
        let (both, one) = (t.at(Frame(1_800)), t.at(Frame(2_000)));
        let mut h = Handed::default();
        let mut look = |secs: f64, all: &Presences, soon: bool| {
            let (now, others) = (HostTime((secs * 1e9) as i64), [X, ME]);
            let (ends, trail, linked) = (&over, &t, &linked);
            let at = At { me: &Z, now, all, trail, ends, linked, others: &others, present: Frame(2_000) };
            h.want(cell(10), now);
            let next = h.look(&at, &Own { here: &none, soon: &|_| soon, older: &|_| None });
            (next.slow.len(), next.other)
        };
        assert_eq!(look(0.0, &one, true), (0, vec![]), "somebody has it in a moment");
        assert_eq!([1.0, 9.0].map(|t| look(t, &both, false)), [(0, vec![]), (0, vec![])]);
        assert_eq!(look(9.5, &one, false), (1, vec![]));
        assert_eq!(look(14.4, &one, false), (1, vec![]));
        assert_eq!(look(14.5, &one, false), (0, vec![Else::Empty(cell(10), Frame(1_600))]));
    }

    /// (@design-reviewer) Whoever had a place last is gone. Everybody who is here says from when their older copy is, and the newest is
    /// taken, this machine's own among them. If nothing comes of one, the next one's turn is at once if they say so, else after five
    /// seconds. Only then it begins empty. Red with the oldest one first, without this machine's own, and with an empty place at once.
    #[test]
    fn the_newest_older_copy_is_taken_before_a_place_begins_empty() {
        let mut t = trail(&[(GONE, 10, 10), (ME, 10, 0), (Z, 10, 30), (X, 10, 40), (ME, 1_500, 10)], &ends(&[]));
        t.add(Frame(1_000), 0, Event::Left { who: GONE });
        let (all, over, others) = (t.at(Frame(2_000)), ends(&[]), [X, Z]);
        let c = cell(10);
        let mut h = Handed::default();
        h.want(c, HostTime(0));
        let look = |h: &mut Handed, secs: f64, own: Option<u64>| {
            let now = HostTime((secs * 1e9) as i64);
            let (all, trail, ends, linked) = (&all, &t, &over, &linked);
            let at = At { me: &ME, now, all, trail, ends, linked, others: &others, present: Frame(2_000) };
            let next = h.look(&at, &Own { here: &none, soon: &none, older: &|_| own.map(Frame) });
            assert_eq!(next.slow, []);
            (next.how_old.len(), next.older.into_keys().collect::<Vec<_>>(), next.other)
        };
        let hear = |h: &mut Handed, who, older: Option<u64>| {
            h.wants.get_mut(&c).expect("it is wanted").hear(who, older.map(Frame));
        };
        assert_eq!(look(&mut h, 0.0, Some(800)), (1, vec![], vec![]));
        hear(&mut h, X, Some(700));
        assert_eq!(look(&mut h, 0.1, Some(800)), (0, vec![], vec![]), "Z may have a newer one");
        hear(&mut h, Z, Some(900));
        assert_eq!(look(&mut h, 0.2, Some(800)), (0, vec![Z], vec![]));
        assert_eq!(look(&mut h, 2.1, Some(800)), (0, vec![], vec![]));
        assert_eq!(look(&mut h, 2.2, Some(800)), (0, vec![Z], vec![]), "once more");
        hear(&mut h, Z, None);
        assert_eq!(look(&mut h, 2.3, Some(800)), (0, vec![], vec![Else::Own(c)]));
        assert_eq!(look(&mut h, 2.4, Some(800)), (0, vec![], vec![]), "it is on its way");
        h.refuse([c].iter());
        assert_eq!(look(&mut h, 2.5, Some(800)), (0, vec![X], vec![]));
        assert_eq!(look(&mut h, 7.4, Some(800)), (0, vec![X], vec![]));
        assert_eq!(look(&mut h, 7.5, Some(800)), (0, vec![], vec![Else::Empty(c, Frame(1_500))]));
        // Whoever says that they'll have it in a moment is waited for, but not for good.
        let mut h = Handed::default();
        h.want(c, HostTime(0));
        look(&mut h, 0.0, None);
        hear(&mut h, X, Some(700));
        hear(&mut h, Z, None);
        for at in 1..31 {
            assert_eq!(look(&mut h, f64::from(at), None).2, [], "after {at} s");
            h.wants.get_mut(&c).expect("it is wanted").heard = HostTime(i64::from(at) * 1_000_000_000);
        }
        assert_eq!(look(&mut h, 31.0, None).2, [Else::Empty(c, Frame(1_500))]);
        // Of two from the same frame this machine's own; and one who says nothing is waited for five seconds.
        let mut h = Handed::default();
        h.want(c, HostTime(0));
        look(&mut h, 0.0, Some(700));
        hear(&mut h, X, Some(700));
        assert_eq!(look(&mut h, 4.9, Some(700)), (0, vec![], vec![]));
        assert_eq!(look(&mut h, 5.0, Some(700)), (0, vec![], vec![Else::Own(c)]));
    }

    /// (Case 44, @chunks-reviewer) Z's return isn't in yet, so for a minute they say "not yet" when they are asked how old their copy is. This player has an older one from before, or none. Until Z says how old
    /// theirs is neither their own nor an empty place counts, and then it is Z's; also where nobody is there. If Z goes, or falls silent, that ends it. Red with five seconds waited for them like for anybody.
    #[test]
    fn whoever_can_t_say_yet_how_old_theirs_is_is_waited_for() {
        let mut t = trail(&[(GONE, 10, 10), (Z, 10, 30), (X, 10, 40), (ME, 500, 8), (ME, 3_000, 10)], &ends(&[]));
        t.add(Frame(1_000), 0, Event::Left { who: GONE });
        let (over, c) = (ends(&[]), cell(10));
        for (there, own, ends_by) in
            [(true, true, 0), (true, false, 0), (false, true, 0), (true, true, 1), (true, true, 2)]
        {
            let what = format!("there {there}, own {own}, {ends_by}");
            let f = if there { 3_100 } else { 2_000 };
            let all = t.at(Frame(f));
            let mut h = Handed::default();
            h.want(c, HostTime(0));
            let (mut asked, mut first) = (0, None);
            for secs in 0..100 {
                let now = HostTime(secs * 1_000_000_000);
                let others = if ends_by == 1 && secs >= 60 { vec![X] } else { vec![X, Z] };
                let (trail, ends, linked) = (&t, &over, &linked);
                let at = At { me: &ME, now, all: &all, trail, ends, linked, others: &others, present: Frame(f) };
                let older = |_: &CellKey| own.then_some(Frame(700));
                let next = h.look(&at, &Own { here: &none, soon: &none, older: &older });
                if !next.older.is_empty() || !next.other.is_empty() {
                    first = Some((secs, next.older.into_keys().collect::<Vec<_>>(), next.other));
                    break;
                }
                asked += next.how_old.len();
                if next.how_old.is_empty() {
                    continue;
                }
                let w = h.wants.get_mut(&c).expect("it is wanted");
                w.hear(X, None);
                match (secs < 60, ends_by) {
                    (true, _) => w.hear_not_yet(Z, now),
                    (false, 0) => w.hear(Z, Some(Frame(900))),
                    _ => {}
                }
            }
            let (secs, of, other) = first.expect("it ends");
            assert!((60..76).contains(&secs), "{what}: after {secs} s");
            assert!((12..20).contains(&asked), "{what}: asked {asked} times");
            let theirs = ends_by == 0;
            assert_eq!(of, if theirs { vec![Z] } else { vec![] }, "{what}");
            assert_eq!(other, if theirs { vec![] } else { vec![Else::Own(c)] }, "{what}");
        }
    }

    /// (Case 43, @engine-architect) Z says that they have the newest copy of a place and never gives it. After five seconds without a word this player's own counts, and after 30 if Z says each time that
    /// they'll have it in a moment; also where nobody is there. Red with whoever has the newest waited for.
    #[test]
    fn whoever_never_gives_theirs_doesn_t_keep_out_this_player_s_own() {
        let mut t = trail(&[(GONE, 10, 10), (Z, 10, 30), (X, 10, 40), (ME, 500, 8), (ME, 3_000, 10)], &ends(&[]));
        t.add(Frame(1_000), 0, Event::Left { who: GONE });
        let (over, others, c) = (ends(&[]), [X, Z], cell(10));
        for (there, soon) in [(false, false), (false, true), (true, false), (true, true)] {
            let f = if there { 3_100 } else { 2_000 };
            let all = t.at(Frame(f));
            let mut h = Handed::default();
            h.want(c, HostTime(0));
            let look = |h: &mut Handed, secs: i64| {
                let (all, trail, ends, linked) = (&all, &t, &over, &linked);
                let now = HostTime(secs * 1_000_000_000);
                let at = At { me: &ME, now, all, trail, ends, linked, others: &others, present: Frame(f) };
                h.look(&at, &Own { here: &none, soon: &none, older: &|_| Some(Frame(700)) }).other
            };
            assert_eq!(look(&mut h, 0), []);
            for (who, older) in [(X, None), (Z, Some(Frame(1_900)))] {
                h.wants.get_mut(&c).expect("it is wanted").hear(who, older);
            }
            let own = (1..60).find(|secs| {
                let other = look(&mut h, *secs);
                if soon {
                    h.wants.get_mut(&c).expect("it is wanted").heard = HostTime(secs * 1_000_000_000);
                }
                assert!(other.is_empty() || other == [Else::Own(c)], "{other:?} after {secs} s");
                !other.is_empty()
            });
            assert_eq!(own, Some(if soon { 31 } else { 6 }), "there {there}, in a moment {soon}");
        }
    }

    /// (Case 31, one round of nine: a player lost what they had built in their first five seconds there, and could never change it again) Somebody else's older copy of a place comes too late for the
    /// frame at which this player came there. It stays out if theirs was as new, or if they have edited something there. But it goes in if this player came only later, or if somebody slow had it last; and
    /// one that is in time is as good as theirs. Red with what came put over it.
    #[test]
    fn a_copy_that_comes_late_and_is_no_newer_doesn_t_go_over_what_was_done_there_since() {
        let way = |slow: Option<(MemberKey, Frame)>, as_of: &[u64], tries: u32| OnItsWay {
            own: false,
            slow,
            cells: (0..).zip(as_of).map(|(n, f)| (cell(n), Hash([1; 32]), Frame(*f))).collect(),
            copy: (X, Frame(480)),
            place: Box::new(()),
            wakes: Some(Frame(661)),
            came: Some(Frame(388)),
            tries,
            waited: 0,
            waking: None,
        };
        // This machine has it as of 360, and its player has been there since `since` and edited so much.
        let own = |since: u64, edits: usize| {
            move |_: &CellKey, as_of: Frame, came: Frame| match (Frame(since) <= came, as_of <= Frame(360), edits) {
                (true, true, _) => Some(Kept::AsNew),
                (true, false, 1..) => Some(Kept::Edited(edits)),
                _ => None,
            }
        };
        let (new, edited) = (Some(Kept::AsNew), Some(Kept::Edited(2)));
        assert_eq!(way(None, &[360], 1).kept(&own(388, 0)), [new]);
        assert_eq!(way(None, &[360, 300], 2).kept(&own(300, 2)), [new, new]);
        assert_eq!(way(None, &[360], 0).kept(&own(388, 2)), [None], "in time");
        assert_eq!(way(None, &[361], 1).kept(&own(388, 0)), [None], "newer, and nothing was done there");
        assert_eq!(way(None, &[361], 1).kept(&own(388, 2)), [edited], "newer");
        assert_eq!(way(None, &[360, 361], 1).kept(&own(388, 0)), [new, None], "one of them is newer");
        assert_eq!(way(None, &[360], 1).kept(&own(400, 2)), [None], "somebody else came first");
        assert_eq!(way(Some((Z, Frame(480))), &[360], 1).kept(&own(388, 2)), [None], "it is the real one");
    }

    /// (@engine-architect) Whoever had a place beside this player's last is gone. It stands in without anybody being there: from the newest
    /// older copy, or empty if nobody has any. As long as somebody says that they have one it isn't empty, however often nothing comes of that.
    /// If somebody comes there it is theirs to begin. Red with nothing done until somebody is there, and with an empty place after the first
    /// failed try.
    #[test]
    fn a_place_beside_mine_that_nobody_has_stands_in() {
        // I have cells 7 to 9.
        let mut t = trail(&[(GONE, 10, 10), (Z, 10, 30), (X, 10, 40), (ME, 500, 8), (ME, 3_000, 10)], &ends(&[]));
        t.add(Frame(1_000), 0, Event::Left { who: GONE });
        t.add(Frame(2_500), 9, Event::Signed { who: Z, centres: centres(10), jumps: true });
        t.add(Frame(2_800), 9, Event::Signed { who: Z, centres: centres(30), jumps: true });
        let (over, others, c) = (ends(&[]), [X, Z], cell(10));
        let look = |h: &mut Handed, f: u64, secs: f64, own: Option<u64>| {
            let (all, now) = (t.at(Frame(f)), HostTime((secs * 1e9) as i64));
            let (all, trail, ends, linked) = (&all, &t, &over, &linked);
            let at = At { me: &ME, now, all, trail, ends, linked, others: &others, present: Frame(f) };
            let own = Own { here: &none, soon: &none, older: &|_| own.map(Frame) };
            let next = h.look(&at, &own);
            assert_eq!(next.slow, []);
            (next.how_old.len(), next.older.into_keys().collect::<Vec<_>>(), next.other)
        };
        let hear = |h: &mut Handed, who, older: Option<u64>| {
            h.wants.get_mut(&c).expect("it is wanted").hear(who, older.map(Frame));
        };
        let wants = |c| {
            let mut h = Handed::default();
            h.want(c, HostTime(0));
            h
        };
        let nothing = || (0, vec![], vec![]);
        // Nobody has any.
        let mut h = wants(c);
        assert_eq!(look(&mut h, 2_000, 0.0, None), (1, vec![], vec![]));
        [X, Z].into_iter().for_each(|m| hear(&mut h, m, None));
        assert_eq!(look(&mut h, 2_000, 0.1, None), (0, vec![], vec![Else::Nothing(c)]));
        // One further on is nobody's business here.
        assert_eq!(look(&mut wants(cell(11)), 2_000, 0.0, None), nothing());
        // This player's own, in memory or in the domain's file.
        let mut h = wants(c);
        look(&mut h, 2_000, 0.0, Some(900));
        [X, Z].into_iter().for_each(|m| hear(&mut h, m, Some(800)));
        assert_eq!(look(&mut h, 2_000, 0.1, Some(900)), (0, vec![], vec![Else::Own(c)]));
        // It goes in with others. If they can't all go in together, it is tried once more by itself, and not given up.
        assert!(h.goes_with_others(&c));
        h.wants.get_mut(&c).expect("it is wanted").comes = true;
        assert_eq!(look(&mut h, 2_000, 0.2, Some(900)), nothing(), "it is on its way");
        h.part(&[(c, Hash::ZERO, Frame(900))], HostTime(300_000_000));
        assert_eq!(look(&mut h, 2_000, 0.3, Some(900)), (0, vec![], vec![Else::Own(c)]));
        assert!(!h.goes_with_others(&c));
        // Z has one and can't give it: they are asked again.
        let mut h = wants(c);
        look(&mut h, 2_000, 0.0, None);
        hear(&mut h, X, None);
        hear(&mut h, Z, Some(900));
        assert_eq!(look(&mut h, 2_000, 0.1, None), (0, vec![Z], vec![]));
        hear(&mut h, Z, None);
        assert_eq!(look(&mut h, 2_000, 0.2, None), nothing());
        assert_eq!(look(&mut h, 2_000, 0.3, None), (1, vec![], vec![]));
        // Z comes there meanwhile, and begins it.
        assert_eq!(look(&mut h, 2_600, 0.4, None), nothing());
        // They are gone, and I come there myself: time runs there from then on.
        assert_eq!(look(&mut h, 3_100, 0.5, None), (1, vec![], vec![]));
        [X, Z].into_iter().for_each(|m| hear(&mut h, m, None));
        assert_eq!(look(&mut h, 3_100, 0.6, None), (0, vec![], vec![Else::Empty(c, Frame(3_000))]));
    }
}
