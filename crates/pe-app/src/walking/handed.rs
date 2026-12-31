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
//! - **What a player had there before two worlds were joined** is such a copy too, if the domain's file doesn't give the place
//!   ([`Handed::take_own_before`]): a place never begins empty where they had something. Everybody says how old theirs is, and gives it ([`Places::give_before`]). Else whoever went on with their own
//!   didn't know that somebody else's was newer (@engine-architect).
//! - **One chooses for all:** whoever has been there longest, and if they go the next one. The others have it from them. So of two that are as old and not the same all have the same one in the end.
//! - **Only if nobody has any** it begins empty.
//! - **An older copy with nothing in it goes on from the present** ([`Places::is_nothing`]), if nothing lies there and nobody has edited anything there since: time makes nothing of an empty place. From the frame at
//!   which somebody came, all since then was stepped again, minutes of it, and often in the midst of a return (case 45).
//! - **Many at once take their turns** ([`Turns`]): a few are begun with in a tick and stepped at the same time, and they go in together. What the player is in goes first and waits for none of the others, and then whatever is nearest to them.
//! - **If it comes too late** for the state of the frame at which somebody came, it goes on from a later one. But never over what this player has done there since (@engine-architect): if theirs was as
//!   new to begin with, or if they have edited anything there, theirs stays ([`Kept`]). Else what they built there meanwhile would be gone.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use pe_diverge::cells::MAX_CELLS;
use pe_seams::presence::walking::{Came, CellAsk, NotTaken, Says};
use pe_seams::presence::{Presences, Trail};
use pe_seams::statement::Ends;
use pe_seams::{CellKey, Frame, Hash, HostTime, MemberKey, NotPutIn, Places, Replica, Sealed};
use pe_world::presence::{Copied, Start};

use super::waited::{self, Waited, What, Whose};

/// How long the slow one's answer is waited for, and then that of each who has an older copy.
pub(super) const ANSWERS: Duration = Duration::from_secs(5);
/// How long the word on theirs is waited for of somebody who lacks the place as well ([`At::lacks`]).
const LACKS_IT: Duration = Duration::from_secs(10);
/// How long until they are asked again.
const AGAIN: Duration = Duration::from_secs(2);
/// How long somebody who says that they'll have their older copy in a moment is waited for: they read it from a file, and have it
/// stepped.
const READS: Duration = Duration::from_secs(30);
/// How often a place is woken anew since it came too late.
const TRIES: u32 = 5;
/// For how many ticks a place waits for what it leans on elsewhere, such as the floor of a hall: five seconds.
pub(crate) const LEANS: u32 = 300;
/// An empty older copy goes on from the present only if somebody came more than so many frames before: a second.
const SHORT: u64 = 60;
/// How many places are woken at the same time. Each has a thread of its own: with 79 of them on four cores the game's own thread stood still for five seconds (case 45, `l45-1047a`).
const AT_WORK: usize = 3;
/// How long a tick goes on beginning with places on their way, whose cost goes by all there is in the domain. One is begun with in any case.
const IN_A_TICK: Duration = Duration::from_millis(3);
/// How many ticks a place that is ready waits for the others that go on from the same frame. After that all go in that are ready by then, or each would by itself as its time is up.
const TOGETHER: u32 = 180;
/// An older copy that can't go on from when somebody came goes on from the next frame that divides by this: then nearly all that are put off within a second go in together, though they weren't looked at in the
/// same tick (@chunks-reviewer).
const SHARED: u64 = 60;
/// For how long somebody's word on a place is waited for ([`Own::owes`]) if all have begun anew together since. One that is never given would hold up all of the domain for good. From then on the best that
/// anybody offers counts (@engine-architect). As long as nothing settles before all begin anew. By the time of each place: another one that is only looked for later still waits (@chunks-reviewer).
const WORD: Duration = crate::standstill::STANDS;
/// And at least so long after they did: from then on whoever would say "not yet" gives what they have as a guess.
const GIVES_ANEW: Duration = Duration::from_secs(30);
/// How often it is said how many places wait for their turn, while any do.
const SAYS_SO: Duration = Duration::from_secs(2);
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

/// Right up to when this player's older copy of a place is: `own` in memory or in the domain's file, else the one that they began it from while it is only a guess here ([`super::Walking::begun_from`]), else
/// what they had there before two worlds were joined.
pub(super) fn how_old(own: Option<Frame>, begun: Option<Frame>, before: Option<Frame>) -> Option<Frame> {
    own.or(begun).or(before)
}

/// What they say of it to whoever asks. Never "not yet" because it is only a guess: whoever hears that waits, so two who had begun a place from the same copy would wait for each other as long as it is one for
/// both, and whoever comes there would wait for somebody who has begun it and left (@engine-architect).
pub(super) fn says_how_old(own: Option<Frame>, begun: Option<Frame>, before: Option<Frame>) -> Says {
    how_old(own, begun, before).map_or(Says::NotWhole, Says::Older)
}

fn alone(cell: &CellKey) -> CellAsk {
    CellAsk { cell: *cell, within: false, have: None }
}

/// Who fetches `cell` for everybody: the first of those who are there and can be asked.
fn first(all: &Presences, cell: &CellKey, me: &MemberKey, here: &dyn Fn(&MemberKey) -> bool) -> Option<MemberKey> {
    let there = all.holding(cell).filter(|h| h.who == *me || here(&h.who));
    there.map(|h| (h.since, h.who)).min().map(|(_, who)| who)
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
    /// Whether somebody lacks a cell themselves: they have asked for it.
    pub lacks: &'a dyn Fn(&MemberKey, &CellKey) -> bool,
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
    /// Whose work a copy lacks that somebody gives, right up to that frame, and whether they were in the cell itself: since two worlds were joined ([`super::Walking::work_lacking`]). Of nobody's copy, of
    /// an empty place.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    pub lacks: &'a dyn Fn(Option<&MemberKey>, &CellKey, Frame) -> Vec<(MemberKey, bool)>,
    /// Whether the word of this one has to be heard before such a copy counts ([`super::Walking::owes_word`]).
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    pub owes: &'a dyn Fn(Option<&MemberKey>, &CellKey, Frame, &MemberKey) -> bool,
    /// How long ago all began anew together since nothing settled any more, if that was after the times apart ([`super::Walking::began_anew`]).
    pub anew_for: Option<Duration>,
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
    /// What each said last, also before it was looked for anew ([`Next::waits`]).
    last: BTreeMap<MemberKey, Says>,
    /// Since when the word of somebody has been waited for ([`Own::owes`]), however often it was looked for anew since.
    owed: Option<HostTime>,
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
            last: BTreeMap::new(),
            owed: None,
        }
    }

    /// The same for one that is looked for already.
    fn again(&mut self, now: HostTime) -> Wanting {
        Wanting { last: std::mem::take(&mut self.last), owed: self.owed, ..Wanting::anew(now, self.until) }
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

    /// `who` can't say yet how old theirs is, or give it: it is on its way from their file, or their return isn't in. Or it had no room beside what they gave, and comes with a later answer (@chunks-reviewer).
    fn hear_not_yet(&mut self, who: MemberKey, now: HostTime) {
        if self.older.is_none() {
            self.said.remove(&who);
            self.not_yet.insert(who, now);
        } else if self.is_tried(&who) {
            self.heard = now;
        }
    }

    /// A word of `from` that gives nothing. `only_age`: they were asked how old theirs is, and not for it.
    fn hear_word(&mut self, from: MemberKey, says: &Says, only_age: bool, at: &At<'_>) {
        self.last.insert(from, *says);
        match says {
            Says::Older(f) => self.hear(from, Some((*f).min(at.present))),
            Says::NotYet | Says::NoRoom => self.hear_not_yet(from, at.now),
            // As a guess it goes in like any other one ([`super::Walking::take_guesses`]).
            Says::Here(_) | Says::Guess(_) => {}
            // That they couldn't give it when they were asked for it doesn't say that they have none. It may come late, when they are being asked anew how old theirs is (@chunks-reviewer).
            _ if self.older.is_none() && !only_age => {}
            Says::NotWhole | Says::NotKept | Says::Same | Says::TooMuch => self.hear(from, None),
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
    /// Of an older copy how many things are in it, and how many of them were deleted since it was right.
    things: (usize, usize),
    /// `None`: nobody is there, so it stands.
    wakes: Option<Frame>,
    /// The same as it was at first: when somebody came.
    came: Option<Frame>,
    tries: u32,
    /// Whether it was looked at if there is anything in it ([`Places::is_nothing`]).
    looked: bool,
    /// For how many ticks what it leans on elsewhere was waited for ([`Places::waits_for`]).
    waited: u32,
    /// Its minute is being stepped.
    waking: Option<Receiver<Option<Sealed>>>,
    /// It is stepped, and for how many ticks it has waited for the others since ([`Turns::others`]).
    woken: Option<(Sealed, u32)>,
    /// It would have begun, but others were at work ([`AT_WORK`]).
    in_line: bool,
    /// When it came.
    since: HostTime,
    /// How many cells it is from the one that this player is in, on its level.
    far: i128,
}

/// The nearest to the player first; of those as near, whichever came first.
fn in_order(ways: &mut [OnItsWay], far: &dyn Fn(&CellKey) -> i128) {
    ways.iter_mut().for_each(|w| w.far = w.cells.iter().map(|(c, ..)| far(c)).min().unwrap_or(i128::MAX));
    ways.sort_by_key(|w| w.far);
}

/// What the places on their way share of a tick. Dozens can come at once, as in a place to which somebody has just come: all of them begun with in one tick stood still for seconds.
struct Turns {
    /// All of it is done in the tick, for sessions in simulated time.
    waits: bool,
    since: Instant,
    begun: bool,
    at_work: usize,
    /// By the frame that they go on from, and whether the player is in them, how many aren't ready yet. Those that are wait for them: whatever goes in has all stepped again from that frame on. But what the player
    /// is in waits for nothing around it.
    others: BTreeMap<(Frame, bool), usize>,
    /// Of these those in which one has waited for so long ([`TOGETHER`]) that all go in that are ready.
    enough: BTreeSet<(Frame, bool)>,
    spent: Spent,
}

/// For the log: what places on their way took of the game's own thread.
#[derive(Clone, Copy, Default)]
struct Spent {
    looking: Duration,
    beginning: Duration,
    putting_in: Duration,
    /// The longest tick of all three.
    longest: Duration,
}

impl Spent {
    fn say(&self) -> String {
        let ms = |d: Duration| d.as_millis();
        format!(
            "the game's own thread took {} ms to look at them, {} ms to begin with them and {} ms to put them in so far, {} ms in the longest tick",
            ms(self.looking),
            ms(self.beginning),
            ms(self.putting_in),
            ms(self.longest)
        )
    }

    fn add(&mut self, tick: Spent) {
        self.looking += tick.looking;
        self.beginning += tick.beginning;
        self.putting_in += tick.putting_in;
        self.longest = self.longest.max(tick.looking + tick.beginning + tick.putting_in);
    }
}

/// What `f` gives; how long it took is added.
fn timed<T>(to: &mut Duration, f: impl FnOnce() -> T) -> T {
    let since = Instant::now();
    let out = f();
    *to += since.elapsed();
    out
}

impl Turns {
    fn of(ways: &[OnItsWay], waits: bool) -> Turns {
        let mut others = BTreeMap::new();
        for w in ways.iter().filter(|w| w.woken.is_none()).filter_map(|w| Some((w.wakes?, w.far == 0))) {
            *others.entry(w).or_default() += 1;
        }
        let long = |w: &&OnItsWay| w.woken.as_ref().is_some_and(|(_, waited)| *waited >= TOGETHER);
        let enough = ways.iter().filter(long).filter_map(|w| Some((w.wakes?, w.far == 0))).collect();
        let at_work = ways.iter().filter(|w| w.waking.is_some()).count();
        Turns { waits, since: Instant::now(), begun: false, at_work, others, enough, spent: Spent::default() }
    }

    /// Whether there is time for something that goes over all there is. If so it is begun with.
    fn has_time(&mut self) -> bool {
        let has = self.waits || !self.begun || self.since.elapsed() < IN_A_TICK;
        self.begun |= has;
        has
    }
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
    /// For the log: how many places went on from an older copy, how many things are in those, and how many of them were deleted since; with the first place and the frame that it is right up to.
    pub older: Option<(usize, (usize, usize), CellKey, Frame)>,
    /// Older copies that stand where nobody is, each with its hash and the frame from which it is.
    pub stand: Vec<(CellKey, Hash, Frame)>,
    /// Of which the older copy couldn't go in where nobody is: what stands there already stays, and what is missing waits until somebody comes.
    pub stay: Vec<CellKey>,
    /// Which stay as this player has worked them out since they came: what was on its way is no newer than theirs was then, and came too late.
    pub own: Vec<(Woke, Kept)>,
    /// For the log: how many wait for their turn.
    pub line: Option<String>,
}

impl Brought {
    fn count(&mut self, way: &OnItsWay) {
        let Some(&(cell, _, right)) = way.cells.first().filter(|_| way.slow.is_none()) else { return };
        let (places, (things, deleted), ..) = self.older.get_or_insert((0, (0, 0), cell, right));
        (*places, *things, *deleted) = (*places + way.cells.len(), *things + way.things.0, *deleted + way.things.1);
    }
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
    /// Which cells wait for the word of whom of the other side ([`Own::owes`]), and what they said last, if anything.
    pub waits: Vec<(CellKey, MemberKey, Option<Says>)>,
    /// Which cells go on from a copy that lacks what somebody did there, though every copy was looked at: whose it is, and whose work is missing.
    pub lacking: Vec<(CellKey, MemberKey, MemberKey)>,
}

/// ([Module docs](self))
#[derive(Default)]
pub(super) struct Handed {
    wants: BTreeMap<CellKey, Wanting>,
    /// For the log: how long each of these has waited for whom, however often it was looked for anew; and those that are there since.
    waited: BTreeMap<CellKey, Waited>,
    came: waited::Came,
    asked: Vec<Asked>,
    ways: Vec<OnItsWay>,
    /// Since when places have waited for their turn, and when that was last said.
    line: Option<(HostTime, HostTime)>,
    /// Since then, and since the first of these came.
    spent: Spent,
    /// What is stepped is waited for: on scripted time.
    pub waits: bool,
    /// Whatever comes is three seconds late, and the state of the right frame is gone by then.
    #[cfg(test)]
    pub late: bool,
    #[cfg(test)]
    pub were_late: u64,
}

impl Handed {
    /// The same as of now.
    #[cfg(test)]
    pub fn want(&mut self, cell: CellKey, now: HostTime) {
        self.want_since(cell, now, || Waited::since(now));
    }

    /// This player lacks `cell`, and all who can be asked for it say that they don't have it. `waited`: for how long it has been lacking.
    pub fn want_since(&mut self, cell: CellKey, now: HostTime, waited: impl FnOnce() -> Waited) {
        self.wants.entry(cell).or_insert_with(|| {
            self.waited.insert(cell, waited());
            Wanting::anew(now, now.plus(AHEAD))
        });
    }

    /// Before each look, for the log: `may_have` says who may still have a cell as it is now, though all were asked, and whether they said "not yet".
    pub fn count_waits(&mut self, now: HostTime, may_have: &dyn Fn(&CellKey) -> Vec<(MemberKey, bool)>) {
        self.waited.retain(|c, _| self.wants.contains_key(c));
        for (c, w) in &mut self.waited {
            w.look(may_have(c).into_iter().map(|(m, not_yet)| (m, What::Now, not_yet)).collect(), now);
        }
    }

    /// For the log: these went on from an older copy or empty. `there`: somebody is in them.
    pub fn went_on<'a>(&mut self, cells: impl IntoIterator<Item = &'a CellKey>, there: bool, now: HostTime) {
        for c in cells {
            self.waited.remove(c).into_iter().for_each(|w| self.came.add(there, *c, w, now));
        }
    }

    /// The lines on those.
    pub fn say_waited(&mut self, now: HostTime) -> Vec<String> {
        self.came.say(now)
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
            let waited = self.waited.entry(*cell).or_insert_with(|| Waited::since(at.now));
            if from.is_none() {
                // Nobody waits for it yet.
                *waited = Waited::since(at.now);
            }
            let Some(from) = from.filter(|_| !(own.soon)(cell)) else {
                if !w.comes {
                    *w = w.again(at.now);
                }
                return at.now < w.until;
            };
            if w.stands != stands && !w.comes {
                *w = Wanting { stands, ..w.again(at.now) };
            }
            // Whoever isn't the first one has it from them, unless nothing comes of it. If the first one goes, the next one is it. What stands
            // in everybody has by themselves: nobody hands that on as the real one.
            if !w.comes && w.turn.is_none() {
                let first = first(at.all, cell, at.me, at.linked);
                if stands || first == Some(*at.me) || at.now >= w.since.plus(4 * ANSWERS) {
                    (w.turn, w.asked_age) = (Some(at.now), at.now);
                    next.how_old.push(alone(cell));
                } else if let Some(m) = first {
                    waited.waits_for((m, What::First, false));
                }
            }
            let Some(turn) = w.turn.filter(|_| !w.comes) else { return true };
            let long = w.owed.is_some_and(|since| at.now >= since.plus(WORD));
            let gives_up = long && own.anew_for.is_some_and(|since| since >= GIVES_ANEW);
            let of = holders(at.trail, at.ends, at.linked, (at.me, cell));
            let left = match &mut w.older {
                Some(left) => left,
                none => {
                    let age = |m: &MemberKey| -> Whose { (*m, What::Age, w.not_yet.contains_key(m)) };
                    let waits = at.now < turn.plus(ANSWERS);
                    if waits && !of.is_empty() && !w.refused {
                        of.iter().for_each(|(m, _)| waited.waits_for((*m, What::Copy, w.not_yet.contains_key(m))));
                        let (of, last) = of[w.times % of.len()];
                        let cells = slow.entry((of, last, from)).or_default();
                        if w.asked.is_none_or(|t| at.now >= t.plus(AGAIN)) && cells.len() < MAX_CELLS {
                            (w.asked, w.times) = (Some(at.now), w.times + 1);
                            cells.push(alone(cell));
                        }
                        return true;
                    }
                    if waits && at.others.iter().any(|m| !w.said.contains_key(m)) {
                        at.others.iter().filter(|m| !w.said.contains_key(*m)).for_each(|m| waited.waits_for(age(m)));
                        return true;
                    }
                    // Whoever lacks it as well may have had a newer one than all the others, and nobody else can say so (@engine-architect).
                    let silent = |m: &MemberKey| !w.said.contains_key(m) && !w.not_yet.contains_key(m);
                    if at.now < turn.plus(LACKS_IT) && at.others.iter().any(|m| silent(m) && (at.lacks)(m, cell)) {
                        let lack = at.others.iter().filter(|m| silent(m) && (at.lacks)(m, cell));
                        lack.for_each(|m| waited.waits_for(age(m)));
                        if at.now >= w.asked_age.plus(ANSWERS) {
                            w.asked_age = at.now;
                            next.how_old.push(alone(cell));
                        }
                        return true;
                    }
                    // Not for good if they fall silent.
                    let says_so = |m: &MemberKey| w.not_yet.get(m).is_some_and(|t| at.now < t.plus(3 * ANSWERS));
                    let owes = |m: &MemberKey| (own.owes)(None, cell, Frame(0), m);
                    if let Some(m) = at.others.iter().find(|m| says_so(m) && !(gives_up && owes(m))) {
                        at.others.iter().filter(|m| says_so(m)).for_each(|m| waited.waits_for(age(m)));
                        if owes(m) {
                            w.owed.get_or_insert(at.now);
                            next.waits.push((*cell, *m, w.last.get(m).copied()));
                        }
                        if at.now >= w.asked_age.plus(ANSWERS) {
                            w.asked_age = at.now;
                            next.how_old.push(alone(cell));
                        }
                        return true;
                    }
                    let of_others = at.others.iter().filter_map(|m| Some(((*w.said.get(m)?)?, *m)));
                    let all: Vec<_> = of_others.chain((own.older)(cell).map(|f| (f, *at.me))).collect();
                    // What there is may be from before two worlds were joined. Then nothing of what the other side did there meanwhile is in it, and it would take the place of that for all
                    // (`clocks45-lost-marks`: a tower's marks were gone for good, @engine-architect). So each copy is judged by who gives it, not by who asks: then it comes out the same for everybody. One that
                    // lacks nothing comes first, then one that lacks what somebody did beside the place, then what somebody did in it (@chunks-reviewer). Then the newest; of two from one frame this machine's own,
                    // which needn't come from anywhere, and of others' the lot says whose.
                    let rank = |&(f, m): &(Frame, MemberKey)| {
                        (own.lacks)(Some(&m), cell, f).iter().map(|(_, is_in)| 1 + u8::from(*is_in)).max().unwrap_or(0)
                    };
                    let mut all: Vec<_> = all.iter().map(|a| (rank(a), Reverse(a.0), a.1 != *at.me, a.1)).collect();
                    all.sort_unstable();
                    if let Some(&(rank, Reverse(f), true, _)) = all.first() {
                        let as_good = all.iter().filter(|a| (a.0, a.1, a.2) == (rank, Reverse(f), true)).map(|a| a.3);
                        let whose = pe_seams::tie::whose(f, None, as_good);
                        if let Some(i) = all.iter().position(|a| Some(a.3) == whose) {
                            all.swap(0, i);
                        }
                    }
                    let all: Vec<_> = all.into_iter().map(|(_, Reverse(f), _, m)| (f, m)).collect();
                    // Whoever's work the first of them lacks has to say what they have, for as long as they are heard.
                    let best = all.first().map(|(_, m)| m);
                    let up_to = all.first().map(|(f, _)| *f).unwrap_or_default();
                    let owes = |m: &&MemberKey| !w.said.contains_key(*m) && (own.owes)(best, cell, up_to, m);
                    if let Some(m) = at.others.iter().find(owes).filter(|_| !gives_up) {
                        waited.waits_for(age(m));
                        w.owed.get_or_insert(at.now);
                        next.waits.push((*cell, *m, w.last.get(m).copied()));
                        if at.now >= w.asked_age.plus(ANSWERS) {
                            w.asked_age = at.now;
                            next.how_old.push(alone(cell));
                        }
                        return true;
                    }
                    if let Some(best) = best {
                        let of = (own.lacks)(Some(best), cell, up_to).into_iter().filter(|(_, is_in)| *is_in);
                        next.lacking.extend(of.map(|(whose, _)| (*cell, *best, whose)));
                    }
                    (w.refused, w.asked, w.tried, w.heard) = (false, None, at.now, at.now);
                    w.any = !all.is_empty();
                    none.insert(all)
                }
            };
            let nothing = at.now >= w.heard.plus(ANSWERS) || at.now >= w.tried.plus(READS);
            if !left.is_empty() && (w.refused || nothing) {
                // Not for that an older one instead that lacks what they did there: they are asked anew, however often, but not at once. Only their word that they have nothing counts, and that is said when
                // they are asked how old theirs is (@engine-architect).
                let next_best = left.get(1).map(|(_, m)| m);
                let up_to = left.get(1).map(|(f, _)| *f).unwrap_or_default();
                let who = left[0].1;
                let owes = who != *at.me && at.others.contains(&who) && (own.owes)(next_best, cell, up_to, &who);
                if owes && !gives_up {
                    waited.waits_for((who, What::Copy, w.last.get(&who) == Some(&Says::NotYet)));
                    w.owed.get_or_insert(at.now);
                    next.waits.push((*cell, who, w.last.get(&who).copied()));
                    if at.now >= w.tried.plus(ANSWERS) {
                        *w = w.again(at.now);
                    }
                    return true;
                }
                left.remove(0);
                (w.refused, w.asked, w.tried, w.heard) = (false, None, at.now, at.now);
            }
            match left.first() {
                // Somebody has it from before and can't give it now, as from a file: that isn't nothing.
                None if stands && w.any => *w = w.again(at.now),
                None if stands => next.other.push(Else::Nothing(*cell)),
                None => next.other.push(Else::Empty(*cell, from)),
                Some((_, who)) if who == at.me => {
                    if w.asked.is_none() {
                        w.asked = Some(at.now);
                        next.other.push(Else::Own(*cell));
                    }
                }
                Some((_, who)) => {
                    waited.waits_for((*who, What::Copy, w.last.get(who) == Some(&Says::NotYet)));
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
        self.waited.clear();
        self.asked.clear();
        self.ways.clear();
    }

    /// Whether `from`'s copy of `cell` is the one that is being tried, and nothing is on its way yet.
    pub fn tries(&self, from: &MemberKey, cell: &CellKey) -> bool {
        self.wants.get(cell).is_some_and(|w| !w.comes && w.is_tried(from))
    }

    /// (`l45-1123c`, @chunks-reviewer) What each of the others answered last of `cell`, for the log: whoever has it only as a guess says so.
    pub fn said_last(&self, cell: &CellKey) -> String {
        let all = self.wants.get(cell).into_iter().flat_map(|w| &w.last);
        let all: Vec<String> = all.map(|(m, says)| format!("{}: {says:?}", crate::leave::player(*m))).collect();
        if all.is_empty() { "nothing".into() } else { all.join(", ") }
    }

    /// Whether `cell` is looked for here, and `who` hasn't said yet what they have of it.
    pub fn waits_for_word(&self, cell: &CellKey, who: &MemberKey) -> bool {
        self.wants.get(cell).is_some_and(|w| w.older.is_none() && !w.said.contains_key(who))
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
        (from, signed, only_age): (MemberKey, bool, bool),
        came: &Came<'_>,
        at: &At<'_>,
        places: &mut dyn Places,
    ) -> Result<(), NotTaken> {
        let mut cells = Vec::new();
        for (a, says) in came.cells {
            let Some(w) = self.wants.get_mut(&a.cell) else { continue };
            w.hear_word(from, says, only_age, at);
            if let Says::Here(hash) = says {
                let first = w.older.as_ref().and_then(|o| o.first()).filter(|(_, m)| *m == from && !w.comes);
                cells.extend(first.map(|(f, _)| (a.cell, *hash, *f)));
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
        let right = cells.iter().map(|(_, _, f)| *f).min().unwrap_or_default();
        let things = if slow.is_none() { places.deleted_since(&place, right.next()) } else { (0, 0) };
        let own = copy.0 == *at.me;
        self.ways.push(OnItsWay {
            own,
            slow,
            cells,
            copy,
            place,
            things,
            wakes,
            came: wakes,
            tries: 0,
            looked: false,
            waited: 0,
            waking: None,
            woken: None,
            in_line: false,
            since: at.now,
            far: i128::MAX,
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
    /// `own`: whether a cell stays as it is here though something as of the first frame is on its way, if this machine's player has been there since the second one. `far`: how many cells one is from the one that the player is in.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    pub fn bring(
        &mut self,
        replica: &mut dyn Replica,
        steps_before: u64,
        now: HostTime,
        own: &dyn Fn(&dyn Replica, &CellKey, Frame, Frame) -> Option<Kept>,
        far: &dyn Fn(&CellKey) -> i128,
    ) -> Brought {
        let mut brought = Brought { line: self.say_who_waits(now), ..Brought::default() };
        if self.ways.is_empty() {
            self.spent = Spent::default();
            return brought;
        }
        in_order(&mut self.ways, far);
        let as_of = replica.walks().and_then(|w| w.asks_as_of());
        let (frame, ends) = (replica.frame(), replica.ends());
        let mut turns = Turns::of(&self.ways, self.waits);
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
                if !turns.has_time() {
                    self.ways.push(way);
                    continue;
                }
                match way.stand(places, as_of) {
                    Ok(false) => self.ways.push(way),
                    Ok(true) => {
                        way.cells.iter().for_each(|(c, ..)| drop(self.wants.remove(c)));
                        brought.count(&way);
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
            if way.is_to_be_looked_at(frame) {
                if !turns.has_time() {
                    way.in_line = true;
                    self.ways.push(way);
                    continue;
                }
                way.looked = true;
                let edited = |(c, _, as_of): &(CellKey, Hash, Frame)| {
                    let kept = way.came.and_then(|came| own(&*replica, c, *as_of, came));
                    matches!(kept, Some(Kept::Edited(_)))
                };
                let edits = timed(&mut turns.spent.looking, || way.cells.iter().any(edited));
                let looks = || !edits && replica.places().is_some_and(|p| p.is_nothing(&way.place));
                let is_nothing = timed(&mut turns.spent.looking, looks);
                if let Some(places) = replica.places().filter(|_| is_nothing) {
                    _ = way.later(places, frame);
                    self.ways.push(way);
                    continue;
                }
            }
            let kept = timed(&mut turns.spent.looking, || way.kept(&|c, as_of, came| own(&*replica, c, as_of, came)));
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
            match way.step(places, frame, &mut turns) {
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
                    brought.count(&way);
                    way.cells.iter().for_each(|(c, ..)| drop(self.wants.remove(c)));
                }
                Err(why) => {
                    crate::err!("regions: a place that nobody has couldn't go on: {why}");
                    self.refuse(way.cells.iter().map(|(c, ..)| c));
                }
            }
        }
        self.spent.add(turns.spent);
        brought
    }

    /// How many places wait for their turn or for the others, and the one that has for longest; and once none does any more, how long all of that took.
    fn say_who_waits(&mut self, now: HostTime) -> Option<String> {
        if self.line.is_none() && !self.ways.iter().any(|w| w.in_line) {
            return None;
        }
        let waits = || self.ways.iter().filter(|w| w.in_line || w.waking.is_some() || w.woken.is_some());
        let Some(oldest) = waits().map(|w| w.since).min() else {
            let (since, _) = self.line.take()?;
            let took = std::mem::take(&mut self.spent);
            return Some(format!(
                "regions: no place waits for its turn any more, {:.1} s after the first one did; {}",
                now.secs_since(since),
                took.say()
            ));
        };
        if self.line.is_some_and(|(_, said)| now < said.plus(SAYS_SO)) {
            return None;
        }
        self.line = Some((self.line.map_or(now, |l| l.0), now));
        let (ready, here) = (waits().filter(|w| w.woken.is_some()).count(), waits().filter(|w| w.far == 0).count());
        Some(format!(
            "regions: {} places that came wait for their turn or are being stepped, {ready} of them wait only for the others, this player is in {here} of them; the oldest came {:.1} s ago; {}",
            waits().count(),
            now.secs_since(oldest),
            self.spent.say()
        ))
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
    fn step(&mut self, places: &mut dyn Places, frame: Frame, turns: &mut Turns) -> Result<bool, &'static str> {
        let wakes = self.wakes.ok_or("nobody is there")?;
        if self.waking.is_none() && self.woken.is_none() {
            // The state it goes on from is there once that frame is stepped.
            if wakes >= frame {
                return Ok(false);
            }
            if !turns.waits && turns.at_work >= AT_WORK {
                self.in_line = true;
                return Ok(false);
            }
            if self.waited < LEANS && places.waits_for(&self.place, wakes) {
                self.waited += 1;
                return Ok(false);
            }
            if !turns.has_time() {
                self.in_line = true;
                return Ok(false);
            }
            let Some(run) = timed(&mut turns.spent.beginning, || places.wake(&self.place, wakes)) else {
                // That state went while others had their turn, and that is no try.
                if std::mem::take(&mut self.in_line) {
                    self.tries = self.tries.min(TRIES - 1);
                }
                return self.later(places, frame);
            };
            let (says, woken) = channel();
            let run = move || {
                crate::world::step_back();
                let _ = says.send(run());
            };
            std::thread::Builder::new().name("pe-handed".into()).spawn(run).map_err(|_| "no thread for it")?;
            (self.waking, self.in_line) = (Some(woken), false);
            turns.at_work += 1;
        }
        if let Some(waking) = &self.waking {
            let woken = match turns.waits {
                true => waking.recv_timeout(Duration::from_secs(60)).map_err(|_| TryRecvError::Disconnected),
                false => waking.try_recv(),
            };
            let woken = match woken {
                Ok(Some(woken)) => woken,
                Err(TryRecvError::Empty) => return Ok(false),
                Ok(None) | Err(TryRecvError::Disconnected) => {
                    return Err("what happened there since couldn't be stepped");
                }
            };
            (self.waking, self.woken) = (None, Some((woken, 0)));
            turns.at_work -= 1;
            turns.others.entry((wakes, self.far == 0)).and_modify(|n| *n = n.saturating_sub(1));
        }
        let Some((_, waited)) = &mut self.woken else { return Ok(false) };
        let with = (wakes, self.far == 0);
        if !turns.waits && !turns.enough.contains(&with) && turns.others.get(&with).is_some_and(|n| *n > 0) {
            *waited += 1;
            return Ok(false);
        }
        let Some((woken, _)) = self.woken.take() else { return Ok(false) };
        match timed(&mut turns.spent.putting_in, || places.put_in(woken)) {
            Ok(_) | Err(NotPutIn::Whole) => Ok(true),
            Err(NotPutIn::When) => self.later(places, frame),
            Err(NotPutIn::NoPlace) => Err("the replica doesn't know it"),
        }
    }

    /// Whether it may go on from the present if there is nothing in it: an older copy of a place to which somebody came more than [`SHORT`] ago, looked at for the first time. Not what somebody slow had last: that is
    /// the real one, as of its frame.
    fn is_to_be_looked_at(&self, frame: Frame) -> bool {
        !self.looked && self.tries == 0 && self.slow.is_none() && self.wakes.is_some_and(|w| w.0 + SHORT < frame.0)
    }

    /// Which of its cells stay as they are here ([`Handed::bring`]'s `own`): none if it is in time, or what somebody slow had last, which is the real one.
    fn kept(&self, own: &dyn Fn(&CellKey, Frame, Frame) -> Option<Kept>) -> Vec<Option<Kept>> {
        let late = self.came.filter(|_| self.tries > 0 && self.slow.is_none());
        self.cells.iter().map(|(c, _, as_of)| own(c, *as_of, late?)).collect()
    }

    /// The state of the frame it was to go on from is gone, so it does from a later one instead ([`SHARED`]). What the player is in waits for none.
    fn later(&mut self, places: &mut dyn Places, frame: Frame) -> Result<bool, &'static str> {
        let next = if self.far == 0 { frame.next() } else { Frame((frame.0 / SHARED + 1) * SHARED) };
        (self.tries, self.waking, self.woken, self.wakes) = (self.tries + 1, None, None, Some(next));
        if self.tries > TRIES {
            return Err("it always came too late");
        }
        places.keep_state(next);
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
                lacks: &|_, _| false,
                present: Frame(2_000),
            };
            let mut h = Handed::default();
            h.want(cell(10), HostTime(0));
            let older = |_: &CellKey| file.then_some(Frame(0));
            let mut look = |secs: f64| {
                let next = h.look(
                    &at(secs),
                    &Own {
                        here: &none,
                        soon: &none,
                        older: &older,
                        lacks: &|_, _, _| Vec::new(),
                        owes: &|_, _, _, _| false,
                        anew_for: None,
                    },
                );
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
            let next = h.look(
                &at(31.0),
                &Own {
                    here: &|_| true,
                    soon: &none,
                    older: &older,
                    lacks: &|_, _, _| Vec::new(),
                    owes: &|_, _, _, _| false,
                    anew_for: None,
                },
            );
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
            let at = At {
                me: &Z,
                now,
                all,
                trail,
                ends,
                linked,
                others: &others,
                lacks: &|_, _| false,
                present: Frame(2_000),
            };
            h.want(cell(10), now);
            let next = h.look(
                &at,
                &Own {
                    here: &none,
                    soon: &|_| soon,
                    older: &|_| None,
                    lacks: &|_, _, _| Vec::new(),
                    owes: &|_, _, _, _| false,
                    anew_for: None,
                },
            );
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
            let at = At {
                me: &ME,
                now,
                all,
                trail,
                ends,
                linked,
                others: &others,
                lacks: &|_, _| false,
                present: Frame(2_000),
            };
            let next = h.look(
                &at,
                &Own {
                    here: &none,
                    soon: &none,
                    older: &|_| own.map(Frame),
                    lacks: &|_, _, _| Vec::new(),
                    owes: &|_, _, _, _| false,
                    anew_for: None,
                },
            );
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

    /// (Case 44, @engine-architect) After a return X, Z and I are in one place and all lack it, each with a version from before. I have been there longest, so I choose, and take the newest whoever has it; of two that are
    /// as old mine. Z chooses nothing meanwhile. Nor do I before Z has said how old theirs is: they lack it too, and nobody else could say that it is the newest. They are asked once more, and after ten
    /// seconds I go on. If I go before I have chosen, Z does so at once, by the same rule. Red with five seconds waited for them: then it is mine, though Z's is newer.
    #[test]
    fn one_of_those_who_lack_a_place_takes_the_newest_version_for_all() {
        let t = trail(&[(ME, 10, 10), (X, 20, 10), (Z, 30, 10), (ME, 1_500, 40)], &ends(&[]));
        let (over, c) = (ends(&[]), cell(10));
        let (all, without_me) = (t.at(Frame(1_000)), t.at(Frame(2_000)));
        let look = |h: &mut Handed, secs: f64, me: MemberKey, gone: bool, own: u64| {
            let others: Vec<MemberKey> = [ME, X, Z].into_iter().filter(|m| *m != me).collect();
            let (all, present) = if gone { (&without_me, Frame(2_000)) } else { (&all, Frame(1_000)) };
            let (now, trail, ends, linked) = (HostTime((secs * 1e9) as i64), &t, &over, &linked);
            let at = At { me: &me, now, all, trail, ends, linked, others: &others, lacks: &|_, _| true, present };
            let next = h.look(
                &at,
                &Own {
                    here: &none,
                    soon: &none,
                    older: &|_| Some(Frame(own)),
                    lacks: &|_, _, _| Vec::new(),
                    owes: &|_, _, _, _| false,
                    anew_for: None,
                },
            );
            assert_eq!(next.slow, []);
            (next.how_old.len(), next.older.into_keys().collect::<Vec<_>>(), next.other)
        };
        let hear = |h: &mut Handed, who, older: u64| {
            h.wants.get_mut(&c).expect("it is wanted").hear(who, Some(Frame(older)));
        };
        let nothing = || (0, vec![], vec![]);
        for (x, z, says_after, takes) in [
            (700, 900, 0.5, vec![Z]),
            (900, 700, 0.5, vec![X]),
            (700, 800, 0.5, vec![]),
            (700, 900, 7.0, vec![Z]),
            (700, 900, 99.0, vec![]),
        ] {
            let what = format!("{x}, {z}, after {says_after} s");
            let (mut mine, mut theirs) = (Handed::default(), Handed::default());
            mine.want(c, HostTime(0));
            theirs.want(c, HostTime(0));
            assert_eq!(look(&mut mine, 0.0, ME, false, 800), (1, vec![], vec![]), "{what}");
            hear(&mut mine, X, x);
            let (mut asked, mut heard) = (0, false);
            let chose = (1..60).find_map(|n| {
                let secs = f64::from(n) / 4.0;
                assert_eq!(look(&mut theirs, secs, Z, false, z), nothing(), "{what}: Z waits for me");
                if secs >= says_after && !heard {
                    hear(&mut mine, Z, z);
                    heard = true;
                }
                let (how_old, of, other) = look(&mut mine, secs, ME, false, 800);
                asked += how_old;
                (!of.is_empty() || !other.is_empty()).then_some((secs, of, other))
            });
            let (secs, of, other) = chose.expect("one is chosen");
            assert_eq!(secs, if says_after > 10.0 { 10.0 } else { says_after }, "{what}");
            assert_eq!(asked, usize::from(says_after > 5.0), "{what}: once more");
            assert_eq!(of, takes, "{what}");
            assert_eq!(other, if takes.is_empty() { vec![Else::Own(c)] } else { vec![] }, "{what}");
        }
        // I walk off after three seconds, before anything is chosen: Z is not the first then either, but X is.
        let mut h = [X, Z].map(|_| Handed::default());
        h.iter_mut().for_each(|h| h.want(c, HostTime(0)));
        let mut both = |secs: f64, gone: bool| {
            let [x, z] = &mut h;
            [look(x, secs, X, gone, 700), look(z, secs, Z, gone, 900)]
        };
        assert_eq!([0.0, 2.9].map(|s| both(s, false)), [[nothing(), nothing()], [nothing(), nothing()]]);
        assert_eq!(both(3.0, true), [(1, vec![], vec![]), nothing()]);
        let [x, _] = &mut h;
        hear(x, Z, 900);
        hear(x, ME, 800);
        assert_eq!(look(x, 3.5, X, true, 700), (0, vec![Z], vec![]), "it takes no longer than if X had been the first");
    }

    /// (@engine-architect) A place has been begun and is still a guess, for as long as this lasts. X and I are in it and have both begun it from the same copy: each says how old that is, so each goes on with
    /// theirs, I at once and X when it is their turn. Red with "not yet" said to that: each waits for the other for good.
    #[test]
    fn two_who_began_a_place_from_the_same_copy_don_t_wait_for_each_other() {
        let t = trail(&[(ME, 10, 10), (X, 20, 10)], &ends(&[]));
        let (over, c, all) = (ends(&[]), cell(10), t.at(Frame(1_000)));
        let mut both = [(ME, X, Handed::default(), None), (X, ME, Handed::default(), None)];
        both.iter_mut().for_each(|(_, _, h, _)| h.want(c, HostTime(0)));
        let begun = Some(Frame(700));
        for n in 0..=120 {
            let secs = f64::from(n) / 2.0;
            for (me, other, h, went_on) in &mut both {
                let (others, now) = ([*other], HostTime((secs * 1e9) as i64));
                let (all, trail, ends, linked, lacks) = (&all, &t, &over, &linked, &|_: &MemberKey, _: &CellKey| true);
                let at = At { me, now, all, trail, ends, linked, others: &others, lacks, present: Frame(1_000) };
                let is_here = went_on.is_some();
                let older = |_: &CellKey| how_old(None, begun, None);
                let next = h.look(
                    &at,
                    &Own {
                        here: &|_| is_here,
                        soon: &none,
                        older: &older,
                        lacks: &|_, _, _| Vec::new(),
                        owes: &|_, _, _, _| false,
                        anew_for: None,
                    },
                );
                assert!(next.older.is_empty(), "{secs}: theirs is no newer");
                if !next.how_old.is_empty() {
                    h.wants.get_mut(&c).expect("it is wanted").hear_word(
                        *other,
                        &says_how_old(None, begun, None),
                        true,
                        &at,
                    );
                }
                if !next.other.is_empty() {
                    assert_eq!(next.other, [Else::Own(c)], "{secs}");
                    *went_on = Some(secs);
                }
            }
        }
        assert_eq!(both.map(|(.., went_on)| went_on), [Some(0.5), Some(20.5)]);
    }

    /// (@engine-architect) Z has begun a place from a newer copy than mine, and left while it was still a guess: they look for it no more. I come there and lack it. They say how old it is, so I ask them for
    /// it. They can't give it as long as it is a guess, and if it stays one mine has its turn after half a minute. Red with "not yet" said to how old it is: then I never even ask for it.
    #[test]
    fn whoever_began_a_place_and_left_is_not_waited_for_for_good() {
        let t = trail(&[(Z, 10, 10), (ME, 10, 0), (Z, 500, 30), (ME, 600, 10)], &ends(&[]));
        let (over, c, all, others) = (ends(&[]), cell(10), t.at(Frame(1_000)), [Z]);
        let mut h = Handed::default();
        h.want(c, HostTime(0));
        let (mut asked, mut went_on) = (Vec::new(), None);
        for n in 0..=120 {
            let secs = f64::from(n) / 2.0;
            let (all, trail, ends, linked, now) = (&all, &t, &over, &linked, HostTime((secs * 1e9) as i64));
            let (me, lacks, present) = (&ME, &|_: &MemberKey, _: &CellKey| false, Frame(1_000));
            let at = At { me, now, all, trail, ends, linked, others: &others, lacks, present };
            let is_here = went_on.is_some();
            let next = h.look(
                &at,
                &Own {
                    here: &|_| is_here,
                    soon: &none,
                    older: &|_| Some(Frame(500)),
                    lacks: &|_, _, _| Vec::new(),
                    owes: &|_, _, _, _| false,
                    anew_for: None,
                },
            );
            let word = if !next.how_old.is_empty() {
                Some(says_how_old(None, Some(Frame(700)), Some(Frame(400))))
            } else if next.older.contains_key(&Z) {
                asked.push(secs);
                Some(Says::NotYet)
            } else {
                None
            };
            if let Some(word) = word {
                h.wants.get_mut(&c).expect("it is wanted").hear_word(Z, &word, !next.how_old.is_empty(), &at);
            }
            if !next.other.is_empty() {
                assert_eq!(next.other, [Else::Own(c)], "{secs}");
                went_on = Some(secs);
            }
        }
        assert_eq!(asked.first(), Some(&0.5), "the newest there is");
        assert_eq!(went_on, Some(30.5));
    }

    /// (@chunks-reviewer) X has a newer version than I. It was kept at another return than what else they gave, so for a while they only say that it had no room. That is no silence: they are asked again, every two
    /// seconds, and mine doesn't get its turn. Once they say nothing for five seconds it does. Red with that word ignored: then mine counts after five seconds.
    #[test]
    fn an_older_copy_that_had_no_room_is_still_the_next() {
        let t = trail(&[(ME, 10, 10), (X, 20, 10)], &ends(&[]));
        let (over, c, all, others) = (ends(&[]), cell(10), t.at(Frame(1_000)), [X]);
        let mut h = Handed::default();
        h.want(c, HostTime(0));
        let (mut asked, mut took) = (Vec::new(), None);
        for n in 0..=40 {
            let secs = f64::from(n) / 2.0;
            let (all, trail, ends, linked, now) = (&all, &t, &over, &linked, HostTime((secs * 1e9) as i64));
            let (me, lacks, present) = (&ME, &|_: &MemberKey, _: &CellKey| false, Frame(1_000));
            let at = At { me, now, all, trail, ends, linked, others: &others, lacks, present };
            let next = h.look(
                &at,
                &Own {
                    here: &none,
                    soon: &none,
                    older: &|_| Some(Frame(700)),
                    lacks: &|_, _, _| Vec::new(),
                    owes: &|_, _, _, _| false,
                    anew_for: None,
                },
            );
            if !next.older.is_empty() {
                asked.push(secs);
            }
            if !next.other.is_empty() {
                assert_eq!(next.other, [Else::Own(c)]);
                took = Some(secs);
                break;
            }
            let w = h.wants.get_mut(&c).expect("it is wanted");
            match n {
                0 => w.hear_word(X, &Says::Older(Frame(900)), true, &at),
                1..=20 if asked.last() == Some(&secs) => w.hear_word(X, &Says::NoRoom, false, &at),
                _ => {}
            }
        }
        assert_eq!(asked[..5], [0.5, 2.5, 4.5, 6.5, 8.5]);
        assert_eq!(took, Some(13.5), "five seconds after their last word");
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
                let at = At {
                    me: &ME,
                    now,
                    all: &all,
                    trail,
                    ends,
                    linked,
                    others: &others,
                    lacks: &|_, _| false,
                    present: Frame(f),
                };
                let older = |_: &CellKey| own.then_some(Frame(700));
                let next = h.look(
                    &at,
                    &Own {
                        here: &none,
                        soon: &none,
                        older: &older,
                        lacks: &|_, _, _| Vec::new(),
                        owes: &|_, _, _, _| false,
                        anew_for: None,
                    },
                );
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
                let at = At {
                    me: &ME,
                    now,
                    all,
                    trail,
                    ends,
                    linked,
                    others: &others,
                    lacks: &|_, _| false,
                    present: Frame(f),
                };
                h.look(
                    &at,
                    &Own {
                        here: &none,
                        soon: &none,
                        older: &|_| Some(Frame(700)),
                        lacks: &|_, _, _| Vec::new(),
                        owes: &|_, _, _, _| false,
                        anew_for: None,
                    },
                )
                .other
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

    /// (`clocks45-lost-marks`, @chunks-reviewer, @engine-architect) This player's copy of a place is from before two worlds were joined, right up to 700, and the two had parted at 1,000. Z of the other side was
    /// there since, X wasn't. As long as Z is heard and hasn't said what they have, this player's doesn't count, nor does an empty place, however long that takes. Then it is Z's, also if that is right only
    /// up to 600: what Z did there is in no other. If Z has nothing, or goes, this player's counts. If Z has a copy and falls silent, or says that they can't give it, also late, they are asked anew, however
    /// often. A late word that they can't give it says nothing of how old theirs is, also if they say no more after it. Red with Z waited for no longer than anybody (`Own::owes` never), with the newer frame
    /// counted first, and with that late word taken for "I have none".
    #[test]
    fn a_copy_from_before_a_time_apart_waits_for_whoever_was_there() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Z1 {
            Gives,
            HasNone,
            Goes,
            FallsSilent,
            CantGive,
            SaysSoLate,
        }
        let mut t = trail(&[(GONE, 10, 10), (Z, 10, 30), (X, 10, 40), (ME, 500, 8), (ME, 3_000, 10)], &ends(&[]));
        t.add(Frame(1_000), 0, Event::Left { who: GONE });
        let (over, c, all) = (ends(&[]), cell(10), t.at(Frame(3_100)));
        let cases = [Z1::Gives, Z1::HasNone, Z1::Goes, Z1::FallsSilent, Z1::CantGive, Z1::SaysSoLate];
        for (how, own) in cases.into_iter().flat_map(|how| [(how, true), (how, false)]) {
            let what = format!("{how:?}, own {own}");
            let mut h = Handed::default();
            h.want(c, HostTime(0));
            let (mut asked, mut first, mut waits, mut late, mut said) = (0, None, 0, None, false);
            for secs in 0..300 {
                let now = HostTime(secs * 1_000_000_000);
                let others = if how == Z1::Goes && secs >= 100 { vec![X] } else { vec![X, Z] };
                let (trail, ends, linked) = (&t, &over, &linked);
                let (me, all, others) = (&ME, &all, &others[..]);
                let at = At { me, now, all, trail, ends, linked, others, lacks: &|_, _| false, present: Frame(3_100) };
                let older = |_: &CellKey| own.then_some(Frame(700));
                let owes = |of: Option<&MemberKey>, _: &CellKey, copy: Frame, m: &MemberKey| {
                    *m == Z && of != Some(&Z) && copy < Frame(1_000)
                };
                let lacks = |of: Option<&MemberKey>, c: &CellKey, copy: Frame| {
                    Vec::from_iter(owes(of, c, copy, &Z).then_some((Z, true)))
                };
                let next = h.look(
                    &at,
                    &Own { here: &none, soon: &none, older: &older, lacks: &lacks, owes: &owes, anew_for: None },
                );
                waits += next.waits.len();
                if !next.other.is_empty() {
                    first = Some((secs, next.other));
                    break;
                }
                let of_z = next.older.contains_key(&Z);
                asked += usize::from(of_z);
                if of_z && how == Z1::Gives {
                    first = Some((secs, Vec::new()));
                    break;
                }
                let w = h.wants.get_mut(&c).expect("it is wanted");
                if of_z && how == Z1::CantGive {
                    w.hear(Z, None);
                }
                // They were asked for it, and their word comes a second after they are asked anew how old theirs is.
                if of_z {
                    late = Some(secs);
                }
                let anew = late.is_some() && w.older.is_none();
                if how == Z1::SaysSoLate && anew && next.how_old.is_empty() {
                    w.hear_word(Z, &Says::NotKept, false, &at);
                    (late, said) = (None, true);
                }
                if next.how_old.is_empty() || how == Z1::SaysSoLate && anew {
                    continue;
                }
                // Somebody of this side has the same old copy: it counts no more than this player's own.
                w.hear(X, (how == Z1::Gives && !own).then_some(Frame(700)));
                match how {
                    // It is being stepped again there, or a return is about to go in.
                    Z1::Gives | Z1::HasNone if secs < 60 => w.hear_not_yet(Z, now),
                    _ if secs < 60 => {}
                    Z1::Goes => {}
                    Z1::HasNone => w.hear(Z, None),
                    // From then on they say no more, so what was made of that word stays.
                    Z1::SaysSoLate if said => {}
                    _ => w.hear(Z, Some(Frame(600))),
                }
            }
            println!("{what}: {first:?}, asked {asked} times for theirs, waited {waits} times");
            assert!(waits > 40, "{what}: they are waited for, and that is told of");
            let theirs = if own { Else::Own(c) } else { Else::Empty(c, Frame(3_000)) };
            match how {
                Z1::FallsSilent | Z1::CantGive | Z1::SaysSoLate => {
                    assert_eq!(first, None, "{what}");
                    let least = if how == Z1::SaysSoLate { 1 } else { 6 };
                    assert!(asked >= least, "{what}: again and again");
                    continue;
                }
                Z1::Gives => assert_eq!(first.as_ref().map(|f| f.1.len()), Some(0), "{what}"),
                _ => assert_eq!(first.as_ref().map(|f| &f.1[..]), Some(&[theirs][..]), "{what}"),
            }
            let after = first.expect("it ends").0;
            let from = if how == Z1::Goes { 100 } else { 60 };
            assert!((from..from + 70).contains(&after), "{what}: after {after} s");
            assert_eq!(asked, usize::from(how == Z1::Gives), "{what}");
        }
    }

    /// (@engine-architect, @chunks-reviewer) Z was in the place while two sides were apart and is still heard, and says nothing of it, or "not yet" each time. As long as something else settles that goes on.
    /// Once all have begun anew together this player's own copy counts, half a minute after that at the earliest, so that Z can still give theirs as a guess. But another place that is only looked for later
    /// waits for its own three minutes. Red with nobody waited for once all have begun anew, and with whoever says "not yet" waited for all the same.
    #[test]
    fn a_place_that_is_never_given_is_not_waited_for_for_good() {
        let mut t = trail(&[(GONE, 10, 10), (Z, 10, 30), (X, 10, 40), (ME, 500, 8), (ME, 3_000, 10)], &ends(&[]));
        t.add(Frame(1_000), 0, Event::Left { who: GONE });
        let (over, c, all, others) = (ends(&[]), cell(10), t.at(Frame(3_100)), [X, Z]);
        // When all begin anew, and from when to when it goes on then.
        let cases = [(None, None), (Some(200), Some(230..240)), (Some(-1_000), Some(180..200))];
        for (not_yet, (anew, ends_in)) in cases.into_iter().flat_map(|case| [(false, case.clone()), (true, case)]) {
            let mut h = Handed::default();
            h.want(c, HostTime(0));
            let went_on = (0..400i64).find(|&secs| {
                let now = HostTime(secs * 1_000_000_000);
                let (me, all, trail, ends, linked, others) = (&ME, &all, &t, &over, &linked, &others[..]);
                let at = At { me, now, all, trail, ends, linked, others, lacks: &|_, _| false, present: Frame(3_100) };
                let owes = |of: Option<&MemberKey>, _: &CellKey, copy: Frame, m: &MemberKey| {
                    *m == Z && of != Some(&Z) && copy < Frame(1_000)
                };
                let lacks = |of: Option<&MemberKey>, c: &CellKey, copy: Frame| {
                    Vec::from_iter(owes(of, c, copy, &Z).then_some((Z, true)))
                };
                let anew_for = anew.filter(|at| secs >= *at).map(|at| Duration::from_secs((secs - at) as u64));
                let older = |_: &CellKey| Some(Frame(700));
                let own = Own { here: &none, soon: &none, older: &older, lacks: &lacks, owes: &owes, anew_for };
                let next = h.look(&at, &own);
                let w = h.wants.get_mut(&c).expect("it is wanted");
                if !next.how_old.is_empty() {
                    w.hear(X, None);
                    if not_yet {
                        w.hear_not_yet(Z, now);
                    }
                }
                assert!(next.other.is_empty() || next.other == [Else::Own(c)], "{:?}", next.other);
                !next.other.is_empty()
            });
            let is_right = match &ends_in {
                None => went_on.is_none(),
                Some(when) => went_on.is_some_and(|secs| when.contains(&secs)),
            };
            assert!(
                is_right,
                "not yet {not_yet}, all begin anew at {anew:?}: it goes on at {went_on:?}, not in {ends_in:?}"
            );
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
            things: (0, 0),
            wakes: Some(Frame(661)),
            came: Some(Frame(388)),
            tries,
            looked: false,
            waited: 0,
            waking: None,
            woken: None,
            in_line: false,
            since: HostTime(0),
            far: 1,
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

    /// The places of a replica that takes its time for each, as one of a large domain does.
    #[derive(Default)]
    struct Slow {
        /// To look whether there is anything in one, and to begin with one.
        takes: (Duration, Duration),
        /// How many are stepped now, and at most.
        at_work: std::sync::Arc<std::sync::Mutex<(usize, usize)>>,
        /// The frames from which those that went in go on.
        put_in: Vec<Frame>,
        /// That state is gone.
        lacks: Option<Frame>,
    }

    impl Places for Slow {
        fn builds(&self) -> pe_seams::BuildPlace {
            unreachable!()
        }

        fn keep_state(&mut self, _: Frame) {}

        fn is_nothing(&self, _: &Sealed) -> bool {
            std::thread::sleep(self.takes.0);
            true
        }

        fn wake(&self, _: &Sealed, wakes: Frame) -> Option<pe_seams::WakePlace> {
            if self.lacks == Some(wakes) {
                return None;
            }
            std::thread::sleep(self.takes.1);
            let at_work = self.at_work.clone();
            Some(Box::new(move || {
                {
                    let mut n = at_work.lock().expect("how many");
                    *n = (n.0 + 1, n.1.max(n.0 + 1));
                }
                std::thread::sleep(Duration::from_millis(2));
                at_work.lock().expect("how many").0 -= 1;
                Some(Box::new(wakes))
            }))
        }

        fn put_in(&mut self, woken: Sealed) -> Result<usize, NotPutIn> {
            self.put_in.push(*woken.downcast::<Frame>().expect("what it gave"));
            Ok(0)
        }
    }

    /// The replica of those.
    struct Here(Frame, Slow);

    impl Replica for Here {
        fn domain(&self) -> pe_seams::DomainId {
            pe_seams::DomainId(0)
        }

        fn frame(&self) -> Frame {
            self.0
        }

        fn set_budget(&mut self, _: Duration) {}

        fn advance(&mut self, _: Frame, _: &mut dyn pe_seams::EntrySource) -> pe_seams::Advance {
            unreachable!()
        }

        fn outcome(&self, _: &pe_seams::EntryRef) -> Option<(Frame, pe_seams::Outcome)> {
            None
        }

        fn tree(&self, _: &Hash) -> Option<Box<dyn pe_seams::Tree + '_>> {
            None
        }

        fn physics_image(&self, _: &Hash) -> Option<pe_seams::PhysicsImage> {
            None
        }

        fn view(&self) -> std::sync::Arc<pe_seams::FrameView> {
            unreachable!()
        }

        fn places(&mut self) -> Option<&mut dyn Places> {
            Some(&mut self.1)
        }
    }

    /// (Case 45, `l45-1047a`, @engine-architect, @chunks-reviewer) 79 empty places come at once that somebody came to long ago. To look at one takes 1 ms, and to begin with one 10 ms, as that goes over the whole
    /// domain. No tick stands still for them: at most a few are begun with in one, and stepped at once. The player is in the one that came last, and it goes in first and by itself; all others go on from one frame,
    /// or from two if a second ends as they are looked at, and go in in as many ticks, since each time all from there on is stepped again. In simulated time nothing is spread.
    ///
    /// Red with all begun with at once: a tick of 790 ms, and 79 threads. Red with each put off to the next frame: they go on from dozens of frames. Red with the places in the order in which they came.
    #[test]
    fn many_places_that_come_at_once_stop_no_tick() {
        for waits in [false, true] {
            let slow = Slow { takes: (Duration::from_millis(1), Duration::from_millis(10)), ..Slow::default() };
            let mut here = Here(Frame(5_000), slow);
            let mut h = Handed { waits, ..Handed::default() };
            for n in 0..79 {
                h.want(cell(n), HostTime(0));
                h.wants.get_mut(&cell(n)).expect("it is wanted").comes = true;
                h.ways.push(older(n, 200));
            }
            let (own, far) = (|_: &dyn Replica, _: &CellKey, _: Frame, _: Frame| None, |c: &CellKey| 78 - c.c[0]);
            let (mut longest, mut went_in, mut lines) = (Duration::ZERO, Vec::new(), Vec::new());
            for tick in 0_i64.. {
                assert!(tick < 5_000, "{} are never in", h.ways.len());
                let (began, was) = (Instant::now(), here.1.put_in.len());
                let brought = h.bring(&mut here, 0, HostTime::from_millis(tick * 17), &own, &far);
                longest = longest.max(began.elapsed());
                lines.extend(brought.line);
                let new: BTreeSet<Frame> = here.1.put_in[was..].iter().copied().collect();
                if was == 0 && !new.is_empty() {
                    assert_eq!(brought.woke.iter().filter(|w| w.cell == cell(78)).count(), 1, "the player's own first");
                }
                if !new.is_empty() {
                    went_in.push((tick, new, here.1.put_in.len() - was));
                }
                if h.ways.is_empty() && h.line.is_none() {
                    break;
                }
                here.0 = here.0.next();
                std::thread::sleep(Duration::from_millis(1));
            }
            let at_once = here.1.at_work.lock().expect("how many").1;
            println!(
                "waits {waits}: {at_once} at once, the longest {longest:?}, put in {went_in:?}\n{}",
                lines.join("\n")
            );
            assert_eq!(here.1.put_in.len(), 79);
            let frames: BTreeSet<Frame> = here.1.put_in.iter().copied().collect();
            // Where the threads get no core for seconds, what is ready goes in every three.
            let last = went_in.last().expect("it ends").0;
            let at_most = 3 + last as usize / TOGETHER as usize;
            // The player's own goes on from a frame of its own, and the others from one for each second that begins until the last is in: a slow machine takes several.
            let seconds = 1 + last as usize / SHARED as usize;
            assert!(
                frames.len() <= (1 + seconds).max(3) && went_in.len() <= at_most,
                "{} frames, in {} ticks, in {last} frames of time",
                frames.len(),
                went_in.len()
            );
            if !waits {
                assert!(at_once <= AT_WORK && longest < Duration::from_millis(200), "{at_once}, {longest:?}");
                assert_eq!(went_in[0].2, 1, "by itself");
                assert!(went_in[0].0 * 5 < last, "it waited: tick {} of {last}", went_in[0].0);
                assert!(lines.len() >= 2, "{lines:?}");
            }
        }
    }

    /// The state from which a place was to go on goes while others have their turn. That is no try: it goes on from a later one, however often. Red with that counted: after five of them it was refused, though
    /// nothing was wrong with it.
    #[test]
    fn a_place_that_waited_for_its_turn_is_not_refused_for_that() {
        let mut places = Slow::default();
        let mut way = OnItsWay { in_line: true, ..older(1, 200) };
        for _ in 0..20 {
            places.lacks = way.wakes;
            let now = Frame(way.wakes.expect("somebody is there").0 + 10);
            let mut turns = Turns { at_work: AT_WORK, ..Turns::of(&[], false) };
            assert_eq!(way.step(&mut places, now, &mut turns), Ok(false), "it waits");
            assert_eq!(way.step(&mut places, now, &mut Turns::of(&[], false)), Ok(false), "{now:?}");
            assert_eq!(way.wakes, Some(Frame((now.0 / SHARED + 1) * SHARED)));
        }
        assert!(way.tries >= 1, "it came late all the same");
    }

    /// An older copy of one place, to which somebody came at `wakes`.
    fn older(n: i128, wakes: u64) -> OnItsWay {
        OnItsWay {
            own: false,
            slow: None,
            cells: vec![(cell(n), Hash([1; 32]), Frame(100))],
            copy: (X, Frame(100)),
            place: Box::new(()),
            things: (0, 0),
            wakes: Some(Frame(wakes)),
            came: Some(Frame(wakes)),
            tries: 0,
            looked: false,
            waited: 0,
            waking: None,
            woken: None,
            in_line: false,
            since: HostTime(0),
            far: 1,
        }
    }

    /// Whether there is anything in it is asked once of an older copy, if somebody came there more than a second ago. Not of what somebody slow had last, nor where nobody is, nor once it was put off.
    #[test]
    fn only_an_older_copy_that_would_go_far_back_may_go_on_from_the_present() {
        let way = |slow: Option<(MemberKey, Frame)>, wakes: Option<u64>| OnItsWay {
            own: false,
            slow,
            cells: vec![(cell(1), Hash([1; 32]), Frame(100))],
            copy: (X, Frame(100)),
            place: Box::new(()),
            things: (0, 0),
            wakes: wakes.map(Frame),
            came: wakes.map(Frame),
            tries: 0,
            looked: false,
            waited: 0,
            waking: None,
            woken: None,
            in_line: false,
            since: HostTime(0),
            far: 1,
        };
        let asks = |w: &OnItsWay| w.is_to_be_looked_at(Frame(1_000));
        assert!(asks(&way(None, Some(200))) && asks(&way(None, Some(939))));
        assert!(![940, 1_000, 1_100].iter().any(|f| asks(&way(None, Some(*f)))), "it goes back a second at most");
        assert!(!asks(&way(Some((Z, Frame(150))), Some(200))) && !asks(&way(None, None)));
        assert!(!asks(&OnItsWay { looked: true, ..way(None, Some(200)) }));
        assert!(!asks(&OnItsWay { tries: 1, ..way(None, Some(200)) }));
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
            let at =
                At { me: &ME, now, all, trail, ends, linked, others: &others, lacks: &|_, _| false, present: Frame(f) };
            let own = Own {
                here: &none,
                soon: &none,
                older: &|_| own.map(Frame),
                lacks: &|_, _, _| Vec::new(),
                owes: &|_, _, _, _| false,
                anew_for: None,
            };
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

    /// (@engine-architect) The log says how long a place took from when it was lacking, and whose answer that waited for: X says nothing and Z "not yet". What it took while this player wasn't there doesn't count,
    /// nor does a place that somebody gave after all; looking for it anew doesn't begin the count anew. Red with the time before this player came counted.
    #[test]
    fn the_log_says_for_whom_a_place_has_waited() {
        let over = ends(&[]);
        let t = trail(&[(X, 10, 30), (Z, 10, 40), (ME, 10, 0), (ME, 1_500, 10)], &over);
        let (before, there) = (t.at(Frame(1_000)), t.at(Frame(2_000)));
        let s = |secs: f64| HostTime((secs * 1e9) as i64);
        let look = |h: &mut Handed, all: &Presences, secs: f64, may_have: &[(MemberKey, bool)]| {
            let at = At {
                me: &ME,
                now: s(secs),
                all,
                trail: &t,
                ends: &over,
                linked: &linked,
                others: &[X, Z],
                lacks: &|_, _| false,
                present: Frame(2_000),
            };
            let own = Own {
                here: &none,
                soon: &|_| !may_have.is_empty(),
                older: &|_| None,
                lacks: &|_, _, _| Vec::new(),
                owes: &|_, _, _, _| false,
                anew_for: None,
            };
            h.count_waits(s(secs), &|_| may_have.to_vec());
            h.look(&at, &own).other
        };
        let not_yet = |h: &mut Handed, m: MemberKey, secs: f64| {
            h.wants.values_mut().for_each(|w| w.hear_not_yet(m, s(secs)));
        };
        let mut h = Handed::default();
        // Three seconds until all were asked, two more in which X may still have it, and then five for X and seven for Z.
        h.want_since(cell(10), s(3.0), || Waited::after_all(s(0.0), vec![(X, false)], s(3.0)));
        h.want(cell(11), s(3.0));
        assert_eq!(look(&mut h, &there, 3.0, &[(X, false)]), []);
        assert_eq!(look(&mut h, &there, 5.0, &[]), []);
        not_yet(&mut h, Z, 5.0);
        assert_eq!(look(&mut h, &there, 5.0, &[]), []);
        assert_eq!(look(&mut h, &there, 10.0, &[]), []);
        h.wants.values_mut().for_each(|w| w.hear(Z, None));
        assert_eq!(look(&mut h, &there, 12.0, &[]).len(), 2);
        h.went_on(&[cell(10)], true, s(12.0));
        h.begun(&[cell(10), cell(11)]);
        assert_eq!(h.say_waited(s(12.9)), Vec::<String>::new(), "others may follow");
        let said = h.say_waited(s(13.0));
        let (x, z) = (crate::leave::player(X), crate::leave::player(Z));
        let has = [
            "1 places that somebody is in went on from an older copy or empty, 1 of them after 1 s or more".to_string(),
            "the longest took 12.0 s, level".to_string(),
            format!(
                "3.0 s until all had been asked for it as it is now: {x} said nothing; 9.0 s for answers after that"
            ),
            format!("7.0 s for {z} (how old theirs is; said \"not yet\")"),
            format!("5.0 s for {x} (how old theirs is; said nothing)"),
            format!("2.0 s for {x} (whether they have it as it is now; said nothing)"),
        ];
        assert_eq!(said.len(), 1, "{said:?}");
        has.iter().for_each(|part| assert!(said[0].contains(part), "{part} isn't in {said:?}"));
        assert_eq!(h.say_waited(s(20.0)), Vec::<String>::new(), "once");
        // Nobody is there for the first six seconds. Then the first one goes off and the count goes on.
        h.want(cell(10), s(20.0));
        look(&mut h, &before, 20.0, &[]);
        look(&mut h, &before, 26.0, &[]);
        look(&mut h, &there, 26.0, &[]);
        look(&mut h, &there, 28.0, &[(X, true)]);
        look(&mut h, &there, 29.0, &[]);
        h.went_on(&[cell(10)], true, s(29.0));
        let said = h.say_waited(s(30.0));
        let has =
            ["the longest took 3.0 s", "3.0 s for answers", "(whether they have it as it is now; said \"not yet\")"];
        has.iter().for_each(|part| assert!(said[0].contains(part), "{part} isn't in {said:?}"));
    }
}
