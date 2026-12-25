//! (Regions, step 4; divergence.md 4.5k) The course of a return on one machine: two sides that didn't hear each other for a while do
//! again, and what each did meanwhile goes into one history.
//!
//! **The right history is always everybody's signed actions, from the parting on.** What a history holds of them says [`Acts`]. My own
//! running world is such a history, up to the frame at which I heard somebody of another side again; after that it is a mixture.
//!
//! 1. **Gathering.** Everybody connected is asked what they noted, and what their world holds. Those that hold the same are one side.
//! 2. **Sorting** ([`crate::returned::sort`]): what only the other side did anything in is fetched; what both did is worked out again.
//! 3. **Asking,** only for a game that had ended, and whose player was away for more than a minute: an admin has to have agreed. Not for what somebody
//!    else had of it all along, who was cut off with that player and whose own game stayed open.
//! 4. **Working out** in a small world, up to R: the first frame at which any of the histories became a mixture, but for those that did
//!    before the two sides parted: these say nothing of it and count as if their notes hadn't come. Everybody who gathered
//!    from the same players has the same R. What belongs to no place, such as who is a member, is worked out there too, so it always
//!    runs, also with no cell in it.
//! 5. **Putting in,** all at once as of R; my running world is stepped on from there with everybody's actions.
//!
//! Then it looks again: whoever else came back is the next one. And for two minutes, whether the places that somebody had used without their
//! real state began from the right one ([`Starts`]): a late word may say that another was newer. Then all of it is worked out once more.
//!
//! What lies no more than ten seconds back goes in as late actions, without
//! a small world.
//!
//! **It isn't started over because somebody drops out for a moment.** Actions, notes and histories are signed, so they count from
//! anybody's hand. **A slow machine holds nobody up:** what somebody noted that isn't here after ten seconds counts as everything where
//! they were, which costs work and is never wrong.
//!
//! Sans-IO: the driver asks, steps and puts in what [`Do`] says, and tells of it with [`Course::noted`] and [`Course::did`].

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_seams::holding::{HeldBack, Holds, HoldsBack, UNASKED_S, UNHEARD_S};
use pe_seams::noted::{HowNew, Made, Noted, made_on_both};
use pe_seams::presence::KnownBefore;
use pe_seams::returning::{Copied, Kept, LATE_S, Reached};
use pe_seams::{CellKey, ChainId, EntryRef, Frame, Hash, HostTime, MemberKey, ObjectId};

use crate::apart::{ApartAsk, ApartOf};
use crate::returned::{Base, Side, Verdict, not_idle, sort};

mod acts;
mod starts;
mod together;
mod went;

pub use acts::Acts;
pub use starts::Starts;
use starts::{Began, had_last};
use together::{hang_together, of_scripts};
use went::{Rank, Words};

/// How long somebody's notes are waited for, and then what they name.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long at most while they answer "not yet": they are there, and still step what they had again. Taken for silent, nobody knows where their history ends, so each side
/// joined the two as of a frame of its own, and nothing ever settled again (case 4, @provenance-eng).
const AT_IT: Duration = Duration::from_secs(60);
/// How often it is said why a return isn't planned.
const TOLD_EVERY: Duration = Duration::from_secs(30);
/// How soon somebody who says "not yet" is asked again.
const AGAIN: Duration = Duration::from_secs(1);
/// How long nothing is tried after the small world came to nothing.
const REST: Duration = Duration::from_secs(30);
/// How often others hear that this machine is still working something out.
const ALIVE: Duration = Duration::from_secs(3);
/// After so many times that more had to be worked out, all there is at once: nobody can make it begin anew over and over by naming one more.
const ROUNDS: u32 = 3;
/// [`LATE_S`].
const LATE: Duration = Duration::from_secs(LATE_S);
/// How far back late actions go without a small world, in seconds.
const SHORT_S: f64 = 10.0;
/// How much further back than the first action held back is asked, in seconds: somebody else may lack something from before it.
const BEFORE_S: f64 = 5.0;
/// Where none of the histories is a mixture, all goes in as of a frame that everybody finds: in steps of so many seconds.
const STEP_S: f64 = 10.0;
/// How often two sides are tried to be worked out together. After that one version stays, wherever both did something: on the side whose version it is, which
/// everybody else then fetches. Whoever is on the other one gives up only after four times as many: those may be slow (@chunks-reviewer), or each takes the
/// other one's version for the one that stays, since they try as of different frames.
const TRIES: u32 = 3;
/// Stands for an action that there isn't.
const NOBODY_S: (Frame, MemberKey) = (Frame(u64::MAX), MemberKey([u8::MAX; 32]));
/// How long until it is looked at again whether what a history names is here.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// Whose history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Whose {
    /// That of a game that had ended before its player was let in anew at this frame. In order these come last.
    pub old: Option<Frame>,
    pub who: MemberKey,
}

/// What an admin said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Join,
    /// Where both did something, what those who came back have stays.
    KeepTheirs,
    KeepOurs,
}

/// What the course goes by.
pub trait Here {
    fn log(&self) -> &dyn HoldsBack;
    fn present(&self) -> Frame;
    /// Everything before it is settled.
    fn settled(&self) -> Frame;
    /// Before this frame nobody was apart from here: whatever anybody did up to then is in this machine's world. Somebody else may lack some of it, whom
    /// this machine has heard all the time, or who hasn't joined yet what this side has.
    fn shared_to(&self) -> Frame;
    /// What this machine noted from `from` on. `None` while it can't say.
    fn noted(&self, from: Frame) -> Option<Noted>;
    /// Of somebody whose notes nobody gives: all where they were present or linked, by their signed actions. It has to name more than
    /// there was, never less.
    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted;
    fn has(&self, cell: &CellKey) -> bool;
    /// Those of `cells` that were here as of `at` with nothing in them, and have nothing in them by now. It may name fewer than there are.
    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        let _ = (cells, at);
        BTreeSet::new()
    }
    /// At which frame before `r` this player had the cell last, by being there or by a link, as the signed actions of all say. What a player
    /// did who couldn't be heard needn't be in it.
    fn had(&self, who: &MemberKey, cell: &CellKey, r: Frame) -> Option<Frame>;
    /// What [`Self::had`] goes by for frames before `r`.
    fn known_before(&self, r: Frame) -> KnownBefore;
    /// When this player left last: what they had in a game that has ended is gone.
    fn left(&self, who: &MemberKey) -> Option<Frame>;
    /// The domain's steps before this session began.
    fn steps_before(&self) -> u64;
    /// Whether this machine works this cell out: its player is there, or nobody is and it is up to this one.
    fn works_out(&self, cell: &CellKey) -> bool;
    /// Whether somebody came to this place meanwhile and was given it as a guess.
    fn gave_as_guess(&self, cell: &CellKey) -> bool {
        let _ = cell;
        false
    }
    /// Those of `cells` of which this machine's own history has a state from the frame named there or just before, so that they can be worked out from
    /// there without anybody else's. `anew`: the history from before the last joining. `None` while it can't say.
    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, anew: bool) -> Option<BTreeSet<CellKey>>;
    /// What an admin said of an old game, and at which frame.
    fn agreed(&self, whose: &Whose) -> Option<(Answer, Frame)>;
}

/// What goes in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Take {
    /// All that these did, who are heard again.
    pub whole: Vec<MemberKey>,
    /// Of everybody, places of chains.
    pub runs: Vec<(ChainId, u64, u64)>,
}

/// One joining of two histories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: u32,
    /// The first frame the two don't share. By it the places are sorted, so it is the same on every machine.
    pub parted: Frame,
    /// From where on it is worked out here: from there, or later if this machine's own world has all that anybody did up to some later frame
    /// ([`Here::shared_to`]). A side it has joined since then may have lacked some of that.
    pub apart: Frame,
    /// As of which frame it goes in; `None`: as late actions, stepped again from `apart` on.
    pub as_of: Option<Frame>,
    pub take: Take,
    /// The cells to work out here. If there are none, the small world still goes through all of the time, for what belongs to no place.
    pub work: BTreeMap<CellKey, (Frame, Base)>,
    /// Those of which one side has the right history, for the small world's outside.
    pub right: BTreeMap<CellKey, Side>,
    /// Cells here that somebody else has right, or works out: they count as not here until they are fetched.
    pub fetch: BTreeSet<CellKey>,
    /// Whose history each side is: mine, and the other one.
    pub ours: Vec<Whose>,
    pub theirs: Vec<Whose>,
    /// The old games in it to which an admin agreed.
    pub agreed: Vec<Whose>,
    /// Who has what is fetched, the best first.
    pub from: Vec<MemberKey>,
    /// Theirs ended at this frame, and its places stood still since: they are fetched as of then.
    pub ended: Option<Frame>,
    /// This machine's side isn't the largest: while it takes long, its player sees the others' version.
    pub back: bool,
    /// Whose version stays where they can't be worked out together. The same on every machine that joins them as of the same frame.
    pub stays: Side,
    /// The first action that the two don't share, whose it is, and which side has it: the same on every machine, whatever frame it goes in as of.
    pub first: ((Frame, MemberKey), Side),
    /// Where it stays, since a script lies there or in a cell that hangs together with it: the same on every machine too, whatever of it is
    /// here.
    pub one_stays: BTreeSet<CellKey>,
    /// Somebody else is still away: the kept states and notes from before `as_of` have to become the joined ones too.
    pub keep: bool,
    /// What came and went of what guests made on both sides.
    pub made: BTreeMap<Frame, Vec<Made>>,
    /// What the other side noted.
    pub noted: Noticed,
    /// The cells that each thing lay in on either side that was moved from one to another.
    pub lay: BTreeMap<ObjectId, BTreeSet<CellKey>>,
    /// Of each of them that the two sides have in different places: the last one that both had it in, and where it lies on this side and on the other one. `None`: they
    /// removed it.
    pub ends: BTreeMap<ObjectId, (CellKey, [Option<CellKey>; 2])>,
    /// The real state of places that were used without it ([`Course::place`]).
    pub copies: Vec<Real>,
    /// Edits that were refused for everybody after their frame had settled here with what they did: this machine's own history is worked out
    /// without them ([`pe_seams::returning::Returns::left_by`]).
    pub without: BTreeSet<EntryRef>,
    /// All cells that are worked out by anybody, whoever does, but for those of which one version stays.
    pub disputed: BTreeMap<CellKey, (Frame, Base)>,
    /// Those of them that can't be worked out here, whoever is there: the other side's states from [`Self::apart`] lack something, and this machine
    /// has none of its own from then. With whatever hangs together with them. Somebody who still has it from [`Self::parted`] on works them out.
    pub elsewhere: BTreeSet<CellKey>,
    /// What the last try found that it can't begin here, whatever this machine took itself to have ([`Course::cant_begin`]).
    pub cant_begin: BTreeSet<CellKey>,
    /// The other side may have to leave places to this one ([`Self::elsewhere`] there). They give up their version of whatever something came to from
    /// there, so whoever works those out takes that place over too (@chunks-reviewer).
    pub takes_over: bool,
    /// What it did take over.
    pub took: BTreeSet<CellKey>,
    /// Places that this machine works out for everybody, whether it has them or not, and leaves to nobody: nobody has all that was done there since the sides parted, and of those who were there its notes
    /// begin first ([`Course::share_out`]).
    pub for_all: BTreeSet<CellKey>,
    /// Somebody who is on neither of the two sides has all of it.
    pub others_have: bool,
    /// Such places that this machine hasn't got from then: what came to them is in nobody's world.
    pub nowhere: BTreeSet<CellKey>,
    /// It was tried often enough: one version stays in all that both did something in.
    pub gave_up: bool,
    /// Where that is this machine's: everybody else hears of it once it is in ([`Kept`]).
    pub keeps: BTreeSet<CellKey>,
    /// Where somebody else gave up, and whose version stays there.
    pub follows: BTreeMap<CellKey, Rank>,
    /// It went in already, and something of it reached a place here that this machine heard of only then: all of it is worked out once more, from the
    /// histories as they were before it went in.
    pub anew: bool,
    /// Somebody else has these in already, and this machine works them out all the same: it has given them as a guess ([`Here::gave_as_guess`]).
    pub again_here: BTreeSet<CellKey>,
    /// Where things went in it ([`went`]).
    pub reached: Vec<Reached>,
    /// The same by whoever had joined the two already, and gives what is fetched. That is what counts for the two then, and not what this machine finds in what little it works out itself: nobody would add that
    /// to a joining that is in, and the two would count as unlike for two minutes.
    pub given: Option<Vec<Reached>>,
    /// What was done in its places, as everybody's notes name it. What of it this machine hasn't got it asks for before it begins ([`Named`]).
    pub named: Arc<Vec<Named>>,
}

/// An action that somebody's notes name in a place that both sides did something in.
///
/// Its author sent it only to whoever it concerned, as far as they knew then. Of two who didn't hear each other neither knew where the other one went, so the one had to work out what the other one did in the
/// same place without having it, and left it out without a word: a player's body stopped halfway, since 14 s of their walking were missing (@domain-eng), and what they pushed there wasn't pushed. Never an
/// edit: those go to everybody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub at: Frame,
    /// As the notes have it ([`pe_seams::noted::names_act`]).
    pub act: Hash,
    pub cells: Vec<CellKey>,
    /// Whose notes name it, by key: they have it.
    pub by: Vec<MemberKey>,
}

/// What goes along with a job for a place. Two are the same only if they are one.
#[derive(Clone, Debug)]
pub struct Real(pub Copied);

impl PartialEq for Real {
    fn eq(&self, other: &Real) -> bool {
        Arc::ptr_eq(&self.0.0, &other.0.0)
    }
}

impl Eq for Real {}

/// Notes that go along with a job. Two are the same only if they are one.
#[derive(Clone, Debug, Default)]
pub struct Noticed(pub Arc<Noted>);

impl PartialEq for Noticed {
    fn eq(&self, other: &Noticed) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Noticed {}

impl Job {
    /// One with nothing in it yet.
    pub fn of(apart: Frame, as_of: Option<Frame>) -> Job {
        Job {
            id: 0,
            parted: apart,
            apart,
            as_of,
            take: Take::default(),
            work: BTreeMap::new(),
            right: BTreeMap::new(),
            fetch: BTreeSet::new(),
            ours: Vec::new(),
            theirs: Vec::new(),
            agreed: Vec::new(),
            from: Vec::new(),
            ended: None,
            back: false,
            stays: Side::A,
            first: (NOBODY_S, Side::A),
            one_stays: BTreeSet::new(),
            keep: false,
            made: BTreeMap::new(),
            noted: Noticed::default(),
            lay: BTreeMap::new(),
            ends: BTreeMap::new(),
            copies: Vec::new(),
            without: BTreeSet::new(),
            disputed: BTreeMap::new(),
            elsewhere: BTreeSet::new(),
            cant_begin: BTreeSet::new(),
            takes_over: false,
            took: BTreeSet::new(),
            nowhere: BTreeSet::new(),
            for_all: BTreeSet::new(),
            others_have: false,
            gave_up: false,
            keeps: BTreeSet::new(),
            follows: BTreeMap::new(),
            anew: false,
            again_here: BTreeSet::new(),
            reached: Vec::new(),
            given: None,
            named: Arc::default(),
        }
    }

    /// It is about places that get their real state, or go on without an edit, and joins nobody's history: every action in it is in the log
    /// already.
    pub fn is_for_places(&self) -> bool {
        !self.copies.is_empty() || !self.without.is_empty()
    }

    /// Fills in [`Self::ends`], by what the two sides noted: of each thing that they don't have in the same place, the last one that both had it in.
    ///
    /// The notes begin as soon as somebody isn't heard, and what both did before that, or what nobody touched, goes on alike on both sides for a while. So where it lay when
    /// they began says nothing yet (@chunks-reviewer).
    pub fn say_where_it_ends(&mut self, noted: [&Noted; 2]) {
        self.ends.clear();
        let first = |n: &Noted, x: &ObjectId| n.lay_first.get(x).map(|(_, c)| *c);
        for x in noted.iter().flat_map(|n| n.lay.keys()) {
            let [ours, theirs] = noted.map(|n| n.lay.get(x).map_or(&[][..], Vec::as_slice));
            let alike = ours.iter().zip(theirs).take_while(|(a, b)| a == b).last();
            let from = match alike {
                Some(((_, c), _)) => *c,
                // The two say the same, or one of them nothing. If not, both machines take the same one's word.
                None if self.first.1 == Side::A => first(noted[0], x).or_else(|| first(noted[1], x)),
                None => first(noted[1], x).or_else(|| first(noted[0], x)),
            };
            let Some(from) = from else { continue };
            let to = [ours, theirs].map(|lay| lay.last().map_or(Some(from), |(_, to)| *to));
            if to[0] != to[1] {
                self.ends.insert(*x, (from, to));
            }
        }
    }

    /// Things that are to be taken out here: where both had them last one version stays ([`Self::one_stays`]), and by that version they are somewhere else
    /// than here, or nowhere. Else each side would have them where it brought them, and one of the two places would lose them to the other as soon as that
    /// is fetched (@chunks-reviewer).
    ///
    /// Each thing goes by one side's history, on both machines by the same: that of the side whose version stays where both had it last. Only if that one brought it to a place
    /// of which the other one's version counts, where it isn't, by the other's. What somebody only carried through such a place, or made there and took along, goes by
    /// where it came from, and stays with them.
    pub fn gone(&self) -> BTreeSet<ObjectId> {
        let theirs = |(from, to): &(CellKey, [Option<CellKey>; 2])| {
            let mut side = *self.right.get(from).filter(|_| self.one_stays.contains(from))?;
            let has = |s: Side| {
                let to = if s == Side::A { to[0] } else { to[1] };
                to.and_then(|c| self.right.get(&c)).is_none_or(|of| *of == s)
            };
            if !has(side) && has(side.other()) {
                side = side.other();
            }
            (side == Side::B).then_some(())
        };
        self.ends.iter().filter(|(_, e)| theirs(e).is_some()).map(|(x, _)| *x).collect()
    }

    /// Whether it needs nobody who is held back.
    fn is_alone(&self) -> bool {
        self.is_for_places() || self.anew
    }

    /// Whether the other side's states of `apart` don't have all that was done until then, so that only this machine's own are a beginning.
    pub fn begins_alone(&self) -> bool {
        self.apart > self.parted
    }

    /// Where things went in it, as the two sides are to count it.
    pub fn counts(&self) -> &[Reached] {
        self.given.as_deref().unwrap_or(&self.reached)
    }

    /// Those of the disputed `cells` that can't begin here are for somebody else. If there is nobody ([`Self::for_all`]), they begin with whatever anybody has of them.
    fn leave_what_cant_begin(&mut self, cells: BTreeSet<CellKey>, here: &dyn Here) {
        let alone = self.begins_alone();
        if !alone && self.cant_begin.is_empty() {
            return;
        }
        // Also where nobody is known to have done anything alone before some later frame: who noted something of the other side did so only from later on, and
        // names nothing that came there before (@chunks-reviewer).
        let cells: BTreeMap<CellKey, Frame> =
            cells.into_iter().filter_map(|c| Some((c, self.disputed.get(&c)?.0))).collect();
        // If it can't say, nothing can be worked out now anyway. With both sides' states only a small world finds out.
        let begins = if alone { here.begins(&cells, self.anew) } else { Some(cells.keys().copied().collect()) };
        let Some(begins) = begins else { return };
        let cant: Vec<(CellKey, Frame)> =
            cells.into_iter().filter(|(c, _)| !begins.contains(c) || self.cant_begin.contains(c)).collect();
        for (c, f) in &cant {
            if self.for_all.contains(c) {
                self.begin_with_any(*c, *f);
            } else {
                self.leave(c, here);
            }
        }
    }

    fn begin_with_any(&mut self, cell: CellKey, from: Frame) {
        let again = (from, Base::Nobody);
        self.disputed.insert(cell, again);
        self.work.entry(cell).and_modify(|w| *w = again);
    }

    /// Whether it was being worked out here.
    fn leave(&mut self, cell: &CellKey, here: &dyn Here) -> bool {
        if self.for_all.contains(cell) {
            return false;
        }
        self.elsewhere.insert(*cell);
        if here.has(cell) {
            self.fetch.insert(*cell);
        }
        self.work.remove(cell).is_some()
    }

    /// Whatever hangs together with a place that can't be worked out here can't be either, by where things went here and by what others say. Whether
    /// anything of it was.
    fn leave_what_hangs_on_it(&mut self, said: &[Reached], here: &dyn Here) -> bool {
        let mut left = false;
        loop {
            let of = |g: &&Reached| g.disputed.iter().any(|c| self.elsewhere.contains(c));
            let groups: Vec<Reached> = said.iter().chain(&self.reached).filter(of).cloned().collect();
            let many = self.elsewhere.len();
            for g in groups {
                for c in &g.disputed {
                    left |= self.disputed.contains_key(c) && self.leave(c, here);
                }
                // What only this side did anything in stays: whoever works the group out names it as disputed too if they have what came there, and else they
                // have an older copy, or none.
                let theirs = |c: &&CellKey| here.has(c) && self.right.get(*c) != Some(&Side::A);
                let theirs: Vec<CellKey> = g.reached.iter().filter(theirs).copied().collect();
                self.fetch.extend(theirs);
                if !self.reached.contains(&g) {
                    self.reached.push(g);
                }
            }
            if self.elsewhere.len() == many {
                return left;
            }
        }
    }

    /// Takes over what something came to from places that the other side may have left to this one ([`Self::takes_over`]). Whether there is more to work out.
    fn take_what_was_reached(&mut self, here: &dyn Here) -> bool {
        if !self.takes_over || self.work.is_empty() {
            return false;
        }
        let for_all = |g: &Reached| g.disputed.iter().any(|c| self.for_all.contains(c));
        let alone = self.begins_alone();
        let is_mine = |g: &&Reached| for_all(g) || !alone && g.disputed.iter().any(|c| self.work.contains_key(c));
        let ours: Vec<&Reached> = self.reached.iter().filter(is_mine).collect();
        let any: BTreeSet<CellKey> = ours.iter().filter(|g| for_all(g)).flat_map(|g| &g.reached).copied().collect();
        let theirs = |c: &&CellKey| self.right.get(*c) == Some(&Side::B) && !self.nowhere.contains(*c);
        let to: BTreeMap<CellKey, Frame> =
            ours.into_iter().flat_map(|g| &g.reached).filter(theirs).map(|c| (*c, self.apart)).collect();
        if to.is_empty() {
            return false;
        }
        // If it can't say, that isn't known of any of them (@chunks-reviewer).
        let Some(begins) = here.begins(&to, self.anew) else { return false };
        let (takes, not): (BTreeSet<CellKey>, BTreeSet<CellKey>) =
            to.keys().partition(|c| any.contains(*c) || begins.contains(*c) && !self.cant_begin.contains(*c));
        self.nowhere.extend(not);
        self.for_all.extend(takes.iter().filter(|c| any.contains(*c)));
        for c in &takes {
            self.right.remove(c);
            let base = if begins.contains(c) && !self.cant_begin.contains(c) { Base::Common } else { Base::Nobody };
            self.disputed.insert(*c, (self.apart, base));
            self.took.insert(*c);
        }
        self.extend(&takes)
    }

    /// These are worked out here too. Whether any of them wasn't yet.
    fn extend<'a>(&mut self, cells: impl IntoIterator<Item = &'a CellKey>) -> bool {
        let mut more = false;
        for c in cells {
            if self.elsewhere.contains(c) {
                continue;
            }
            if let Some(from) = self.disputed.get(c).filter(|_| !self.work.contains_key(c)) {
                self.work.insert(*c, *from);
                self.fetch.remove(c);
                more = true;
            }
        }
        more
    }
}

/// What the driver has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    /// Ask `to` for what is noted ([`crate::ApartPlayers::ask`]).
    Ask { to: MemberKey, what: ApartOf },
    /// Work it out in a small world, and say what came of it ([`Did`]).
    Work(Box<Job>),
    /// Put it in: take in the actions ([`HoldsBack::take_in`]), step the world from there on beside the game with the cells to be fetched
    /// as not here, swap it in, and say [`Did::Swapped`]. Up to the swap the log is ahead of the world, and nothing goes out by the
    /// log: no state for a joiner, no notes and no history ("not yet"), and what is saved is the world as it was with those actions still
    /// held back.
    PutIn(Box<Job>),
    /// It isn't needed any more: nothing is held back now.
    Drop(u32),
    /// Tell them where things went in the joining that goes in as of this frame, or that this machine is still at it.
    Say { to: MemberKey, of: Frame, went: Option<Vec<Reached>> },
    /// Tell them that this machine gave up working it out, and what stays there.
    Stays { to: MemberKey, kept: Kept },
}

/// What came of a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Did {
    /// The small world has come to the frame.
    Worked,
    /// A script came into it that neither side had noted in any of these cells ([`Job::one_stays`]). Which of the others it hangs together
    /// with, nobody can say alike on every machine, so one version stays in all of them. With none left in it: no state from before the
    /// parting is left, and it is tried again later.
    Cant,
    /// Something in it hangs on what nobody has. Nothing goes in, and it is tried again later.
    Open,
    /// Nobody gives a history it needs, or it holds something else now than was said. Not while it is being put in: what stepped the world
    /// then is started again by the driver, since the actions are in.
    Gone,
    Swapped,
}

/// A joining that waits for an admin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asks {
    /// The old games.
    pub theirs: Vec<Whose>,
    pub apart: Frame,
    /// After the last action that is here of them.
    pub until: Frame,
    /// Those that both did something in.
    pub cells: Vec<CellKey>,
    /// The same by what hangs together: one place each.
    pub places: Vec<BTreeSet<CellKey>>,
    /// What this side placed there or moved there from elsewhere.
    pub ours: Vec<ObjectId>,
    /// They can't be worked out together: one of the two stays.
    pub cant: bool,
    /// It was agreed to, and that isn't settled yet.
    pub agreed: bool,
}

/// How it went, for the log and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub gathered: u64,
    /// Went in as late actions; was worked out.
    pub short: u64,
    pub worked: u64,
    /// Somebody's notes didn't come, or named what nobody has.
    pub blind: u64,
    /// Joinings in which something was done that nobody noted, since everybody's notes on a side began only after the parting.
    pub begun_late: u64,
    /// Joinings in which one of two versions stayed somewhere.
    pub one_stays: u64,
    /// Those of them that were given up after so many tries ([`TRIES`]), and places to which something came that nobody has.
    pub gave_up: u64,
    pub nowhere: u64,
    /// Ends from before the parting that were passed over.
    pub old_ends: u64,
    /// Went in without a question though the player had been away for longer than a minute, and how many seconds had to be worked out for
    /// it at most: the actions that didn't get through before a crash.
    pub unasked: u64,
    pub unasked_secs: u64,
    pub open: u64,
    pub again: u64,
    /// Joinings in which more had to be worked out, since something of a disputed place came to another one: before they went in, and after.
    pub further: u64,
    pub late: u64,
    /// Returns that were worked out once more, since a late word showed that a place should have begun from another state.
    pub begun_again: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub me: MemberKey,
    /// Frames in a second.
    pub hz: f64,
    /// As in [`sort`].
    pub strip: f64,
}

#[derive(Clone, Debug)]
struct Given {
    by: MemberKey,
    holds: Holds,
    noted: Noted,
}

#[derive(Clone, Debug)]
enum Got {
    /// To be asked for from this time on.
    Wanted(HostTime),
    Asked(MemberKey),
    Here(Box<Given>),
    /// It doesn't come.
    Blind,
}

#[derive(Clone, Debug)]
struct Source {
    from: Frame,
    got: Got,
    /// They haven't got it.
    not: BTreeSet<MemberKey>,
    /// Since when notes of theirs that reach far enough are waited for: what came ended too early.
    early: Option<HostTime>,
    /// When they last said "not yet".
    not_yet: Option<HostTime>,
}

impl Source {
    fn wanted(from: Frame, now: HostTime) -> Source {
        Source { from, got: Got::Wanted(now), not: BTreeSet::new(), early: None, not_yet: None }
    }

    fn is_here(&self) -> bool {
        matches!(self.got, Got::Here(_))
    }

    fn is_missing(&self) -> bool {
        matches!(self.got, Got::Wanted(_) | Got::Asked(_))
    }
}

/// By what the last look went: another one is needed only once this is another.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    with: BTreeSet<MemberKey>,
    #[allow(clippy::type_complexity)]
    held: Vec<(MemberKey, Option<Option<Frame>>, Option<Frame>, bool)>,
    /// With whether it is settled.
    #[allow(clippy::type_complexity)]
    agreed: Vec<(Whose, Option<(Answer, Frame, bool)>)>,
    cant: BTreeSet<Whose>,
}

#[derive(Clone, Debug, Default)]
enum Phase {
    /// Nothing to do, or nothing that can be done now.
    #[default]
    Quiet,
    Gathering(Gathering),
    Working(Box<Job>, Answer),
    /// It is worked out, since then, and goes in once everybody has said where things went ([`went`]).
    Worked(Box<Job>, Answer, HostTime),
    PuttingIn(Box<Job>, Answer),
    Resting(HostTime),
}

#[derive(Clone, Copy, Debug)]
struct Gathering {
    /// From when others' notes are waited for, and then what they name.
    since: HostTime,
    named: Option<HostTime>,
    /// When it is looked at again.
    next: HostTime,
    /// As of which frame all goes in if no history is a mixture: fixed as it begins, or it would run ahead of what is here.
    upto: Frame,
}

/// One side, as of a frame.
#[derive(Clone, Debug)]
struct Group {
    acts: Acts,
    /// Whose each chain is that is in it.
    authors: BTreeMap<ChainId, MemberKey>,
    noted: Noted,
    who: Vec<Whose>,
    /// What each of them said that their world holds, of what is stamped below the frame up to which it goes.
    holds: Vec<Holds>,
    /// From when on all of them noted everything ([`Noted::since`]).
    since: Frame,
    /// The same for each of them who gave any, and for this machine.
    began: Vec<(Whose, Frame)>,
    /// Who gave it.
    by: BTreeSet<MemberKey>,
    /// Nobody gave any notes of it.
    blind: bool,
    /// Something was done in it that nobody noted, since all of their notes begin only after the sides parted ([`Noted::since`]). Not where nobody of it ever
    /// missed anybody: they had every action in time.
    late: bool,
    /// Where it stopped.
    ended: Option<Frame>,
    /// Those of it whose world is no mixture: with all of it in, it is right up to now.
    pure: BTreeSet<MemberKey>,
    /// When each of them left last, as of the time at which it was sorted.
    left: BTreeMap<MemberKey, Option<Frame>>,
}

/// The two sides of the last return, as long as a late word may still change what places began from.
#[derive(Clone, Debug)]
struct Sides {
    of: [Group; 2],
    starts: Starts,
    /// It is being worked out once more, by these.
    trying: Option<Began>,
    /// Not again before this: the last time it came to nothing.
    rests: Option<HostTime>,
}

/// ([Module docs](self))
#[derive(Clone, Debug)]
pub struct Course {
    cfg: Config,
    phase: Phase,
    seen: Option<Seen>,
    /// When each was heard again whose actions the job takes in whole.
    again: BTreeMap<MemberKey, Frame>,
    sources: BTreeMap<Whose, Source>,
    /// This machine itself can't say what it did: it counts as everything where its player was, as for anybody whose notes don't come.
    own_blind: bool,
    asking: Vec<Asks>,
    /// Old games that can't be worked out together with what is here.
    cant: BTreeSet<Whose>,
    /// Those with whom it came out open.
    open: BTreeSet<Whose>,
    /// How often it came to nothing with each, since something of theirs last went in.
    tries: BTreeMap<Whose, u32>,
    /// By the frame at which the two sides parted: where a return couldn't begin here ([`Self::cant_begin`]).
    cant_begin: BTreeMap<Frame, BTreeSet<CellKey>>,
    /// What came of a place's job, until it is asked for.
    placed: Option<Did>,
    words: Words,
    /// Where things went in the small world that has just come to its end.
    paths: Vec<BTreeSet<CellKey>>,
    /// How often more was added to the job under way, and when it was last said that this machine is at it.
    rounds: u32,
    alive: Option<HostTime>,
    /// The last one that went in, and when.
    done: Option<(Box<Job>, Answer, HostTime)>,
    /// Its two sides, if somebody had used a place without its real state, and when that was looked at last.
    sides: Option<Box<Sides>>,
    looked: Option<HostTime>,
    /// Since when it has stood still ([`Self::stands_still`]).
    still: Option<HostTime>,
    /// The same of the one that is still on its way in: only then it takes the last one's place.
    coming: Option<Box<Sides>>,
    /// Of returns that can't be worked out once more any longer ([`Self::take_over`]).
    over: Vec<Starts>,
    out: Vec<Do>,
    /// What keeps the next return from being planned, as the last look found it; since when it is so, and how often that was said.
    lacks: Cell<&'static str>,
    waits: Option<(HostTime, u32)>,
    said: Vec<String>,
    last: u32,
    pub counts: Counts,
}

impl Course {
    pub fn new(cfg: Config) -> Course {
        Course {
            cfg,
            phase: Phase::Quiet,
            seen: None,
            again: BTreeMap::new(),
            sources: BTreeMap::new(),
            own_blind: false,
            asking: Vec::new(),
            cant: BTreeSet::new(),
            open: BTreeSet::new(),
            tries: BTreeMap::new(),
            cant_begin: BTreeMap::new(),
            placed: None,
            words: Words::default(),
            paths: Vec::new(),
            rounds: 0,
            alive: None,
            done: None,
            sides: None,
            looked: None,
            still: None,
            coming: None,
            over: Vec::new(),
            out: Vec::new(),
            lacks: Cell::new(""),
            waits: None,
            said: Vec::new(),
            last: 0,
            counts: Counts::default(),
        }
    }

    /// Lines for the console.
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// The next return can't be planned yet: whatever it waits for, that never stays without a word for long (@engine-architect).
    fn isnt_planned(&mut self, now: HostTime) {
        let (since, said) = *self.waits.get_or_insert((now, 0));
        if now >= since.plus(TOLD_EVERY * (said + 1)) {
            self.waits = Some((since, said + 1));
            let secs = TOLD_EVERY.as_secs() * u64::from(said + 1);
            self.said.push(format!("a return hasn't been planned for {secs} s: {}", self.lacks.get()));
        }
    }

    /// What waits for an admin.
    pub fn asking(&self) -> &[Asks] {
        &self.asking
    }

    /// The joining under way.
    pub fn job(&self) -> Option<&Job> {
        match &self.phase {
            Phase::Working(job, _) | Phase::Worked(job, ..) | Phase::PuttingIn(job, _) => Some(job),
            _ => None,
        }
    }

    /// Places get their real state, or go on without an edit: `job` says which ([`Job::copies`], [`Job::without`]), and as of which frame it goes in. It is worked out and put in as a joining
    /// is. Not while there is one, and it is dropped where one begins meanwhile, since that changes what this machine's side is. Whether it was
    /// taken; [`Self::take_placed`] says what came of it.
    pub fn place(&mut self, job: Job, now: HostTime) -> bool {
        if !matches!(self.phase, Phase::Quiet) || !job.is_for_places() || job.as_of.is_none() {
            return false;
        }
        self.placed = None;
        self.rounds = 0;
        if job.work.is_empty() {
            // None of them is up to this machine, unless something of theirs came to a place that is.
            if let Some(r) = job.as_of.filter(|_| !job.without.is_empty()) {
                // Whoever works them out waits for its word.
                self.words.say(r, Vec::new());
            }
            self.phase = Phase::Worked(Box::new(job), Answer::Join, now);
        } else {
            self.work_out(Box::new(job), Answer::Join);
        }
        true
    }

    /// Where things went in job `id`, all cells of each: to be said before [`Did::Worked`].
    pub fn went(&mut self, id: u32, paths: Vec<BTreeSet<CellKey>>) {
        if self.job().is_some_and(|j| j.id == id) {
            self.paths = paths;
        }
    }

    /// `by` says where things went in the joining as of `of`, or that they are still at it.
    pub fn heard(&mut self, by: MemberKey, of: Frame, went: Option<Vec<Reached>>, now: HostTime) {
        self.words.heard(by, of, went, now);
    }

    /// `by` gave up, and says what stays there.
    pub fn heard_kept(&mut self, by: MemberKey, kept: Kept) {
        self.words.keeps(by, kept);
    }

    /// Whether something of the last joining may still come to light: it is kept until then, and so are the histories from before.
    pub fn is_needed(&self, now: HostTime) -> bool {
        self.job().is_some_and(Job::is_alone) || self.done.as_ref().is_some_and(|(.., at)| now < at.plus(LATE))
    }

    /// The first frame of the last edits that were left out ([`Job::without`]), as long as a word on where they set things going may still come:
    /// then they are worked out from this machine's own history. Not one of another joining, nor of edits before those (@chunks-reviewer).
    pub fn edits_needed_from(&self, now: HostTime) -> Option<Frame> {
        let of = |j: &Job| (!j.without.is_empty()).then_some(j.apart);
        let last = self.done.as_ref().filter(|(.., at)| now < at.plus(LATE)).and_then(|(j, ..)| of(j));
        self.job().and_then(of).into_iter().chain(last).min()
    }

    /// [`Did::Swapped`]: it is in. Anything else: it isn't, and may be handed in again; after [`Did::Cant`] a script is in it.
    pub fn take_placed(&mut self) -> Option<Did> {
        self.placed.take()
    }

    /// Whether a place's job is under way.
    pub fn is_placing(&self) -> bool {
        self.job().is_some_and(|j| j.is_for_places() && !j.anew)
    }

    /// Whether the joining under way is to be put in, or is being so.
    pub fn is_putting_in(&self) -> bool {
        matches!(self.phase, Phase::PuttingIn(..))
    }

    /// What was to be put in can't be, and its actions aren't in: it is tried again after a while, or as soon as something else is known.
    pub fn begin_again(&mut self, now: HostTime) {
        self.counts.again += 1;
        if self.is_placing() {
            self.placed = Some(Did::Gone);
        } else if let Some(theirs) = self.job().filter(|j| !j.anew).map(|j| j.theirs.clone()) {
            self.failed(theirs, now);
            return;
        }
        self.came_to_nothing(Some(now.plus(REST)));
        (self.phase, self.seen) = (Phase::Quiet, None);
    }

    /// Somebody of those who were to be joined is in another world by now, so it is planned anew by what everybody says from here on: at once, and it counts as no try.
    pub fn is_outdated(&mut self, now: HostTime) {
        if self.is_placing() || self.job().is_some_and(|j| j.anew) {
            self.begin_again(now);
            return;
        }
        self.counts.again += 1;
        self.sources.clear();
        (self.phase, self.seen) = (Phase::Quiet, None);
    }

    /// The small world of job `id` can't begin with these places here, though the plan took this machine to have them. So they are for somebody else, or, if there is nobody, begin with whatever anybody has of
    /// them ([`Job::for_all`]), and it is planned anew at once: with the same plan it came to nothing each time, and nothing settled for ten minutes (case 44, 718). If that has been tried with all of them, it
    /// rests like any other that came to nothing.
    pub fn cant_begin(&mut self, id: u32, places: BTreeSet<CellKey>, now: HostTime) {
        let Some(job) = self.job().filter(|j| j.id == id) else { return };
        let known = self.cant_begin.get(&job.parted);
        let is_new = places.iter().any(|c| job.work.contains_key(c) && known.is_none_or(|k| !k.contains(c)));
        if job.is_alone() || !is_new {
            if self.is_putting_in() {
                self.begin_again(now);
            } else {
                self.did(id, Did::Open, now);
            }
            return;
        }
        let parted = job.parted;
        self.cant_begin.entry(parted).or_default().extend(places);
        self.counts.again += 1;
        (self.phase, self.seen) = (Phase::Quiet, None);
    }

    /// `who` is in another world by now, and had a part in the one they left up to `last`. While it is gathered what everybody noted, that is asked for anew: what came was noted in the old one. Not if
    /// their part goes further than what is compared (@chunks-reviewer, @engine-architect).
    pub fn has_gone_over(&mut self, who: &MemberKey, last: Frame, now: HostTime) {
        let Phase::Gathering(g) = &self.phase else { return };
        if last < g.upto
            && let Some(s) = self.sources.get_mut(&Whose { old: None, who: *who })
        {
            // As long as anybody has to answer.
            *s = Source { early: Some(now), ..Source::wanted(s.from, now) };
        }
    }

    /// Nothing came of it with these. It isn't tried again at once: whatever it was may still be so, and all of it would be asked for and stepped anew without a pause
    /// (@physics-2).
    fn failed(&mut self, theirs: Vec<Whose>, now: HostTime) {
        for w in theirs {
            *self.tries.entry(w).or_default() += 1;
        }
        self.sources.clear();
        self.phase = Phase::Resting(now.plus(REST));
    }

    /// From which frame on notes and kept states are still needed for it, at least.
    pub fn needs_from(&self) -> Option<Frame> {
        self.sources.values().map(|s| s.from).chain(self.job().map(|j| j.apart)).min()
    }

    fn frames(&self, secs: f64) -> u64 {
        (secs * self.cfg.hz).round() as u64
    }

    /// Each tick. `with`: everybody who can be asked.
    pub fn tick(&mut self, now: HostTime, with: &[MemberKey], here: &dyn Here) -> Vec<Do> {
        self.goes_on(now);
        let held = here.log().held_back();
        let any = held.iter().any(|h| h.count > 0 || matches!(h.again, Some(Some(_))));
        self.step(now, with, &held, any, here);
        self.say(now, with, any);
        std::mem::take(&mut self.out)
    }

    /// `any`: something is held back that can be joined.
    fn step(&mut self, now: HostTime, with: &[MemberKey], held: &[HeldBack], any: bool, here: &dyn Here) {
        if !matches!(self.phase, Phase::Gathering(_)) {
            self.waits = None;
        }
        // What is on its way in goes on: with it nothing may be held back any more.
        if !any && !matches!(self.phase, Phase::PuttingIn(..)) {
            if !self.job().is_some_and(Job::is_alone) {
                self.out.extend(self.job().map(|j| Do::Drop(j.id)));
                self.phase = Phase::Quiet;
            }
            self.seen = None;
            self.cant.clear();
            self.open.clear();
            self.tries.clear();
            self.cant_begin.clear();
            self.sources.clear();
            self.asking.clear();
        }
        if matches!(self.phase, Phase::Worked(..)) {
            self.once_all_have_said(now, with, held, here);
        }
        if !any {
            self.look_back(now, here);
            return;
        }
        let seen = self.look(with, held, here);
        // A return goes first.
        let alone = self.job().is_some_and(Job::is_alone) && !self.is_putting_in();
        if alone && self.seen.as_ref() != Some(&seen) {
            self.placed = self.is_placing().then_some(Did::Gone);
            self.out.extend(self.job().map(|j| Do::Drop(j.id)));
            self.phase = Phase::Quiet;
            self.came_to_nothing(None);
        }
        let begins = match &self.phase {
            Phase::Quiet => self.seen.as_ref() != Some(&seen),
            Phase::Resting(until) => now >= *until || self.seen.as_ref() != Some(&seen),
            _ => false,
        };
        if begins {
            // What an old game noted never changes; everybody else's goes on.
            self.sources.retain(|w, s| w.old.is_some() && matches!(s.got, Got::Here(_)));
            self.seen = Some(seen);
            self.own_blind = false;
            let step = self.frames(STEP_S).max(1);
            let upto = Frame(here.present().0 / step * step);
            self.phase = Phase::Gathering(Gathering { since: now, named: None, next: now, upto });
            self.counts.gathered += 1;
        }
        if let Phase::Gathering(g) = self.phase {
            self.gather(now, g, with, held, here);
        }
        self.look_back(now, here);
    }

    fn look(&self, with: &[MemberKey], held: &[HeldBack], here: &dyn Here) -> Seen {
        let settled = here.settled();
        let agreed = |w: Whose| (w, here.agreed(&w).map(|(a, at)| (a, at, at < settled)));
        Seen {
            with: with.iter().copied().filter(|m| *m != self.cfg.me).collect(),
            held: held.iter().map(|h| (h.who, h.again, h.anew, h.count > 0)).collect(),
            agreed: old_games(held).map(agreed).collect(),
            cant: self.cant.clone(),
        }
    }

    /// The answer to [`Do::Ask`]: what this history holds and what was noted in it, checked and signed by whose it is. `None`: they
    /// haven't got it, or, with `later`, not yet.
    pub fn noted(&mut self, by: MemberKey, what: &ApartOf, got: Option<(Holds, Noted)>, later: bool, now: HostTime) {
        let Some(s) = self.sources.get_mut(&Whose { old: what.old, who: what.of }) else { return };
        if !matches!(s.got, Got::Asked(of) if of == by) || s.from != what.from {
            return;
        }
        s.got = match got {
            Some((holds, noted)) => Got::Here(Box::new(Given { by, holds, noted })),
            None if later => {
                s.not_yet = Some(now);
                Got::Wanted(now.plus(AGAIN))
            }
            None => {
                s.not.insert(by);
                Got::Wanted(now)
            }
        };
    }

    /// Instead of [`Self::tick`], while this machine steps something again and can't go on with it. That is no waiting for anybody: nobody is asked meanwhile. Counted, it left all those out at its next look
    /// who weren't there yet, and joined as of a frame of its own (case 4, 709 part 3).
    pub fn stands_still(&mut self, now: HostTime) {
        self.still.get_or_insert(now);
    }

    /// It can go on with it: what is waited for is waited for that much longer.
    fn goes_on(&mut self, now: HostTime) {
        let Some(from) = self.still.take() else { return };
        let on = |at: HostTime| at.plus_nanos(now.0 - from.0).min(now);
        if let Phase::Gathering(g) = &mut self.phase {
            (g.since, g.named) = (on(g.since), g.named.map(on));
        }
        for s in self.sources.values_mut() {
            (s.early, s.not_yet) = (s.early.map(on), s.not_yet.map(on));
        }
    }

    /// What came of job `id`.
    pub fn did(&mut self, id: u32, what: Did, now: HostTime) {
        if self.job().is_none_or(|j| j.id != id) {
            return;
        }
        if self.is_placing() {
            match (what, std::mem::take(&mut self.phase)) {
                (Did::Worked, Phase::Working(job, answer)) => self.worked(job, answer, now),
                (did, was) => self.is_placed(did, was, now),
            }
            return;
        }
        // Whoever sorted rightly from the start has one version there wherever a script is in it, and so has this machine then.
        let trying = self.sides.as_ref().is_some_and(|s| s.trying.is_some());
        let stays =
            |j: &Job| what == Did::Cant && trying && !j.work.is_empty() && j.theirs.iter().all(|w| w.old.is_none());
        match (what, std::mem::take(&mut self.phase)) {
            (Did::Worked, Phase::Working(job, answer)) => self.worked(job, answer, now),
            // What went in stays as it is.
            (Did::Cant | Did::Open | Did::Gone, Phase::Working(job, _)) if job.anew && !stays(&job) => {
                self.counts.open += 1;
                self.came_to_nothing(Some(now.plus(REST)));
            }
            (Did::Cant, Phase::Working(mut job, answer)) => {
                if !job.agreed.is_empty() && answer == Answer::Join {
                    // Which of the two stays is an admin's to say.
                    self.cant.extend(job.agreed);
                    self.seen = None;
                    return;
                }
                if job.work.is_empty() {
                    // Not even what belongs to no place.
                    self.counts.open += 1;
                    self.failed(job.theirs, now);
                    return;
                }
                let all: BTreeSet<CellKey> = job.work.keys().copied().collect();
                self.one_stays(&mut job, all, answer);
                self.work_out(job, answer);
            }
            (Did::Open, Phase::Working(job, _)) => {
                self.counts.open += 1;
                self.open.extend(&job.theirs);
                self.failed(job.theirs, now);
            }
            (Did::Gone, Phase::Working(job, _)) => {
                self.counts.again += 1;
                self.failed(job.theirs, now);
            }
            // There may be more to join.
            (Did::Swapped, Phase::PuttingIn(job, answer)) => {
                if !job.anew {
                    self.tries.retain(|w, _| !job.theirs.contains(w));
                    self.counts.gave_up += u64::from(job.gave_up);
                    self.counts.nowhere += job.nowhere.len() as u64;
                    if let Some(of) = job.as_of.filter(|_| !job.keeps.is_empty()) {
                        let (parted, side) = job.first;
                        let against = job.theirs.iter().map(|w| w.who).collect();
                        let kept = Kept { of, parted, first: side == Side::A, against, cells: job.keeps.clone() };
                        self.words.keep(self.cfg.me, kept);
                    }
                }
                match &mut self.sides {
                    Some(s) if job.anew => {
                        if let Some(began) = s.trying.take() {
                            s.starts.are_in(began);
                            s.rests = None;
                            self.counts.begun_again += 1;
                        }
                    }
                    _ if job.anew => {}
                    _ => {
                        let was = std::mem::replace(&mut self.sides, self.coming.take());
                        self.over.extend(was.map(|s| s.starts));
                    }
                }
                self.done = job.as_of.map(|_| (job, answer, now));
                self.seen = None;
                self.open.clear();
            }
            (_, was) => self.phase = was,
        }
    }

    fn work_out(&mut self, mut job: Box<Job>, answer: Answer) {
        self.last = self.last.wrapping_add(1);
        job.id = self.last;
        self.out.push(Do::Work(job.clone()));
        self.phase = Phase::Working(job, answer);
    }

    fn put_in(&mut self, job: Box<Job>, answer: Answer) {
        self.out.push(Do::PutIn(job.clone()));
        self.phase = Phase::PuttingIn(job, answer);
    }

    /// What came of a place's job.
    fn is_placed(&mut self, did: Did, was: Phase, now: HostTime) {
        if let (Did::Swapped, Phase::PuttingIn(job, answer) | Phase::Worked(job, answer, _)) = (did, was) {
            self.done = Some((job, answer, now));
            // The histories kept from here on are those from before this one.
            self.are_over();
        }
        // There may be somebody to join by now.
        (self.placed, self.seen) = (Some(did), None);
    }

    /// The small world has come to its end: whatever it came to that is disputed too is worked out with it, or everybody hears where things went.
    fn worked(&mut self, mut job: Box<Job>, answer: Answer, now: HostTime) {
        self.counts.worked += 1;
        let paths = std::mem::take(&mut self.paths);
        if job.work.is_empty() && !job.reached.is_empty() {
            // Whoever gives it has said where things went, and nothing was worked out here.
            self.words.say(job.as_of.unwrap_or_default(), job.reached.clone());
            self.phase = Phase::Worked(job, answer, now);
            return;
        }
        let groups = went::groups(&job.disputed.keys().copied().collect(), &paths, self.cfg.strip);
        let mut more = false;
        for g in &groups {
            // Each of them, whatever came of the others.
            more |= job.extend(&g.disputed);
        }
        if more {
            self.work_on(job, answer);
            return;
        }
        if let Some(r) = job.as_of {
            // What lay in disputed places all the time everybody knows of, but for those that only this machine takes for disputed.
            let is_new = |g: &&Reached| !g.reached.is_empty() || !g.disputed.is_disjoint(&job.took);
            self.words.say(r, groups.iter().filter(is_new).cloned().collect());
        }
        job.reached = groups;
        self.phase = Phase::Worked(job, answer, now);
    }

    /// More was added to it: from the parting once more.
    fn work_on(&mut self, mut job: Box<Job>, answer: Answer) {
        self.counts.further += 1;
        self.rounds += 1;
        if self.rounds >= ROUNDS {
            let all: Vec<CellKey> = job.disputed.keys().copied().collect();
            job.extend(&all);
        }
        if let Some(r) = job.as_of {
            self.words.take_back(r);
        }
        self.work_out(job, answer);
    }

    /// What others say of where things went: what is to be worked out here besides, and what isn't any more. Whether that is something else than before.
    fn take_in_what_was_said(&self, job: &mut Job, here: &dyn Here) -> bool {
        let more = self.follow(job, here) | self.add_heard(job, here);
        let left = !job.elsewhere.is_empty() && {
            let said = job.as_of.into_iter().flat_map(|r| self.words.of(r)).filter_map(|(_, w)| w.went.as_ref());
            let said: Vec<Reached> = said.flatten().cloned().collect();
            job.leave_what_hangs_on_it(&said, here)
        };
        more || left
    }

    /// Where somebody else gave up, their version stays: it is fetched, and not worked out. Whether that is something else than before.
    fn follow(&self, job: &mut Job, here: &dyn Here) -> bool {
        let (parted, first) = job.first;
        let mut more = false;
        // Whoever says it is on one of the two sides, and somebody they gave up with is on the other: else it is about somebody else (@chunks-reviewer).
        let [ours, theirs] = [&job.ours, &job.theirs].map(|all| all.iter().map(|w| w.who).collect::<BTreeSet<_>>());
        let counts = |by: &MemberKey, k: &Kept| {
            let side = if k.first { first } else { first.other() };
            let (own, against) = if side == Side::A { (&ours, &theirs) } else { (&theirs, &ours) };
            k.parted == parted && own.contains(by) && !against.is_disjoint(&k.against)
        };
        for (c, rank) in self.words.stays(counts) {
            // Nobody can have a place given up that the two sides have no quarrel about.
            let disputed = job.disputed.contains_key(&c) || job.one_stays.contains(&c);
            if !disputed || job.follows.get(&c) == Some(&rank) {
                continue;
            }
            job.follows.insert(c, rank);
            if rank.2 == self.cfg.me {
                continue;
            }
            job.right.insert(c, if rank.0 { first.other() } else { first });
            job.one_stays.insert(c);
            job.keeps.remove(&c);
            job.elsewhere.remove(&c);
            job.disputed.remove(&c);
            more |= job.work.remove(&c).is_some();
            if here.has(&c) {
                // What is in already may be another one's.
                more |= job.fetch.insert(c) | job.anew;
            }
        }
        more
    }

    /// Adds to `job` what others say went to places that are up to this machine. Whether anything did. Places of its own that somebody else works out are
    /// fetched from them.
    ///
    /// Whoever got somebody's notes too late takes more places for disputed than the others: all where that player was. Those are worked out here
    /// too, or the two would go on by different ones. But only where one of those the return is about was, as they signed: nobody can
    /// have others work out whatever they name.
    fn add_heard(&self, job: &mut Job, here: &dyn Here) -> bool {
        let Some(r) = job.as_of else { return false };
        Self::add_named(job, r, self.words.of(r).filter_map(|(_, w)| w.went.as_ref()).flatten(), here)
    }

    /// The same for what is named in `groups`.
    fn add_named<'a>(job: &mut Job, r: Frame, groups: impl Iterator<Item = &'a Reached>, here: &dyn Here) -> bool {
        let mut more = false;
        let mut were: Option<BTreeSet<CellKey>> = None;
        for g in groups {
            let mine = |c: &CellKey| !job.fetch.contains(c) && (here.works_out(c) || job.work.contains_key(c));
            if g.reached.iter().chain(&g.disputed).any(mine) {
                let (about, apart) = (job.ours.iter().chain(&job.theirs), job.parted);
                let is_new = |c: &&CellKey| !job.disputed.contains_key(*c) && !job.one_stays.contains(*c);
                let mut new: Vec<CellKey> = g.disputed.iter().filter(is_new).copied().collect();
                // Whoever lacks the place of an edit learns only here where it did something.
                if job.without.is_empty() && !new.is_empty() {
                    let were = were.get_or_insert_with(|| {
                        let of = |w: &Whose| here.where_they_were(w, apart).present.into_iter().map(|(c, _)| c);
                        about.clone().flat_map(of).collect()
                    });
                    let had = |c: &CellKey| about.clone().any(|w| here.had(&w.who, c, r).is_some_and(|f| f >= apart));
                    new.retain(|c| were.contains(c) || had(c));
                }
                for c in &new {
                    job.disputed.insert(*c, (job.apart, Base::Common));
                    job.right.remove(c);
                }
                if g.reached.iter().chain(&g.disputed).any(|c| job.for_all.contains(c)) {
                    job.for_all.extend(&new);
                }
                job.leave_what_cant_begin(new.into_iter().collect(), here);
                more |= job.extend(&g.disputed);
            } else if !job.anew {
                // Whoever took one of them over names it as disputed: with nobody of theirs in it, this machine's copy is the old one all the same (@chunks-reviewer).
                let taken = |c: &&CellKey| !job.disputed.contains_key(*c) && !job.one_stays.contains(*c);
                let of = g.reached.iter().chain(g.disputed.iter().filter(taken));
                let of: Vec<CellKey> = of.filter(|c| here.has(c) && !here.works_out(c)).copied().collect();
                job.fetch.extend(of);
            }
        }
        more
    }

    /// It goes in once everybody has said where things went, or nothing for a while: a small world may take long, so whoever is at it says so.
    fn once_all_have_said(&mut self, now: HostTime, with: &[MemberKey], held: &[HeldBack], here: &dyn Here) {
        let (mut job, answer, since) = match std::mem::take(&mut self.phase) {
            Phase::Worked(job, answer, since) => (job, answer, since),
            was => return self.phase = was,
        };
        if job.take_what_was_reached(here) | self.take_in_what_was_said(&mut job, here) {
            self.work_on(job, answer);
            return;
        }
        let others = !job.disputed.is_empty() || !job.without.is_empty();
        if let Some(r) = job.as_of.filter(|_| !job.anew && others) {
            let word = |m: &MemberKey| self.words.of(r).find(|(by, _)| *by == m).map(|(_, w)| w);
            let waits = |m: &MemberKey| {
                let word = word(m);
                let last = word.map_or(since, |w| w.at.max(since));
                word.is_none_or(|w| w.went.is_none()) && now < last.plus(PATIENCE)
            };
            if with.iter().filter(|m| **m != self.cfg.me).any(waits) {
                self.phase = Phase::Worked(job, answer, since);
                return;
            }
        }
        if job.is_for_places() && job.work.is_empty() {
            self.is_placed(Did::Swapped, Phase::Worked(job, answer, since), now);
            return;
        }
        // Whoever was away once more meanwhile did something in that time that nobody has worked out: they stay apart, and only
        // what the job is about goes in of theirs.
        let same = |m: &MemberKey| {
            let again = held.iter().find(|h| h.who == *m).and_then(|h| h.again?);
            again.is_some() && again.as_ref() == self.again.get(m)
        };
        job.take.whole.retain(same);
        self.put_in(job, answer);
    }

    /// Somebody said only after the last joining went in that something of it reached a place here: then it is worked out once more, from the
    /// histories of before, and goes in as of the same frame.
    fn look_back(&mut self, now: HostTime, here: &dyn Here) {
        if !matches!(self.phase, Phase::Quiet | Phase::Resting(_)) {
            return;
        }
        self.done.take_if(|(.., at)| now >= at.plus(LATE));
        if self.done.is_none() {
            self.are_over();
        }
        if self.begins_otherwise(now, here) {
            return;
        }
        let Some((job, answer, _)) = &self.done else { return };
        // It costs nothing while nobody says anything new.
        let kept = self.words.is_kept_new();
        if !(job.as_of.is_some_and(|r| self.words.is_new(r)) || kept) {
            return;
        }
        let (job, answer) = (job.clone(), *answer);
        // Where nothing was worked out here, nothing went in, and this machine's history is the one there is.
        let anew = !(job.is_for_places() && job.work.is_empty());
        let mut job = Box::new(Job { anew, take: Take::default(), agreed: Vec::new(), ..*job });
        if self.take_in_what_was_said(&mut job, here) {
            self.counts.late += 1;
            self.rounds = 0;
            self.work_on(job, answer);
        }
    }

    /// A late word may say that a place should have begun from another state than this machine took ([`Starts`]). Then the last return is worked out
    /// once more, from the histories of before, and goes in as of the same frame. Whether it was so.
    fn begins_otherwise(&mut self, now: HostTime, here: &dyn Here) -> bool {
        // Where one version stays since it couldn't be worked out, that one does whatever it began from.
        let stays = |(job, ..): &(Box<Job>, Answer, HostTime)| job.gave_up || !job.follows.is_empty();
        let may = self.done.as_ref().is_some_and(|d| !stays(d));
        let Some(sides) = self.sides.as_mut().filter(|_| may) else { return false };
        if self.looked.is_some_and(|at| now < at.plus(LOOK_AGAIN)) {
            return false;
        }
        self.looked = Some(now);
        let known = here.known_before(sides.starts.as_of());
        if !sides.starts.look(known, &|who, c, r| here.had(who, c, r)) || sides.rests.is_some_and(|until| now < until) {
            return false;
        }
        sides.trying = Some(sides.starts.now().clone());
        let real = sides.starts.real().map(Clone::clone);
        sides.of.iter_mut().zip(real).for_each(|(g, real)| g.noted.real = real);
        let (sides, Some((job, answer, _))) = (sides.clone(), self.done.clone()) else { return false };
        let [ours, theirs] = &sides.of;
        let mut job = Box::new(Job { anew: true, take: Take::default(), agreed: Vec::new(), ..*job });
        [&mut job.work, &mut job.disputed].into_iter().for_each(BTreeMap::clear);
        [&mut job.fetch, &mut job.one_stays, &mut job.elsewhere].into_iter().for_each(BTreeSet::clear);
        job.right.clear();
        job.reached.clear();
        job.given = None;
        job.nowhere.clear();
        job.took.clear();
        let both = self.share_out(&mut job, [ours, theirs], None, here);
        self.with_one_version(&mut job, both, answer);
        self.rounds = 0;
        self.work_out(job, answer);
        true
    }

    /// What was to go in once more didn't. It is tried again, but not before `rests`.
    fn came_to_nothing(&mut self, rests: Option<HostTime>) {
        if let Some(s) = self.sides.as_mut().filter(|s| s.trying.is_some()) {
            (s.trying, s.rests) = (None, rests);
        }
    }

    fn are_over(&mut self) {
        self.over.extend(self.sides.take().map(|s| s.starts));
    }

    /// The returns that can't be worked out once more any longer, each once: to count what a word came too late for, or never went in.
    pub fn take_over(&mut self) -> Vec<Starts> {
        std::mem::take(&mut self.over)
    }

    /// All of them, since the course has ended.
    pub fn over(mut self) -> Vec<Starts> {
        self.are_over();
        self.over
    }

    /// What others are to hear of it.
    fn say(&mut self, now: HostTime, with: &[MemberKey], at_it: bool) {
        let others: Vec<MemberKey> = with.iter().copied().filter(|m| *m != self.cfg.me).collect();
        let due = self.words.due(&others, at_it || !matches!(self.phase, Phase::Quiet));
        self.out.extend(due.into_iter().map(|(to, of, went)| Do::Say { to, of, went }));
        let kept = self.words.kept_due(&self.cfg.me, &others);
        self.out.extend(kept.into_iter().map(|(to, kept)| Do::Stays { to, kept }));
        let of = match &self.phase {
            Phase::Working(job, _) if !job.disputed.is_empty() => job.as_of,
            _ => None,
        };
        let Some(of) = of else { return };
        if self.alive.is_none_or(|at| now >= at.plus(ALIVE)) {
            self.alive = Some(now);
            self.out.extend(others.into_iter().map(|to| Do::Say { to, of, went: None }));
        }
    }

    /// In these cells, where both did something, only one of the two stays: what an admin said, else the larger side's.
    fn one_stays(&mut self, job: &mut Job, cells: BTreeSet<CellKey>, answer: Answer) {
        if cells.is_empty() {
            return;
        }
        self.counts.one_stays += 1;
        let stays = match answer {
            Answer::KeepTheirs => Side::B,
            Answer::KeepOurs => Side::A,
            Answer::Join => job.stays,
        };
        for &cell in &cells {
            job.right.insert(cell, stays);
            job.disputed.remove(&cell);
            let here = job.work.remove(&cell).is_some() || job.fetch.contains(&cell);
            match stays {
                Side::A => drop(job.fetch.remove(&cell)),
                Side::B => job.fetch.extend(here.then_some(cell)),
            }
        }
        job.one_stays.extend(cells);
    }

    /// Asks for what is missing, and goes on once nothing is.
    fn gather(&mut self, now: HostTime, mut g: Gathering, with: &[MemberKey], held: &[HeldBack], here: &dyn Here) {
        let mine = here.log().holds();
        if mine.is_none() {
            // Nobody can be compared with it yet.
            g.since = now;
        }
        self.phase = Phase::Gathering(g);
        // Each from where they were apart: an old game that waits for an admin for hours makes nobody else's notes longer.
        let before = self.frames(BEFORE_S);
        let from = |old: bool, who: Option<&MemberKey>| {
            let of = held.iter().filter(|h| h.anew.is_some() == old && who.is_none_or(|w| h.who == *w));
            let first = of.filter_map(|h| h.first).min().or_else(|| first_end(held)).unwrap_or(here.present());
            Frame(first.0.saturating_sub(before))
        };
        let there: BTreeSet<MemberKey> = with.iter().copied().filter(|m| *m != self.cfg.me).collect();
        let whose: BTreeSet<Whose> =
            there.iter().map(|m| Whose { old: None, who: *m }).chain(old_games(held)).collect();
        for w in &whose {
            let from = from(w.old.is_some(), w.old.map(|_| &w.who));
            self.sources.entry(*w).or_insert_with(|| Source::wanted(from, now));
        }
        // Of somebody who has gone meanwhile, what is here still counts.
        self.sources.retain(|w, s| whose.contains(w) || matches!(s.got, Got::Here(_)));
        for (w, s) in &mut self.sources {
            if matches!(s.got, Got::Asked(of) if !there.contains(&of)) {
                s.got = Got::Wanted(now);
            }
            if let Got::Wanted(at) = s.got {
                // First whose it is; of a game that has ended anybody may know.
                let others = there.iter().filter(|_| w.old.is_some());
                let to = [&w.who].into_iter().chain(others).find(|m| there.contains(m) && !s.not.contains(m));
                match to {
                    Some(to) if now >= at => {
                        s.got = Got::Asked(*to);
                        let what = ApartOf { of: w.who, old: w.old, from: s.from, ask: ApartAsk::Noted };
                        self.out.push(Do::Ask { to: *to, what });
                    }
                    Some(_) => {}
                    None => {
                        s.got = Got::Blind;
                        self.counts.blind += 1;
                    }
                }
            }
            // That theirs end too early may turn out only once somebody else was waited for in vain (@chunks-reviewer).
            let since = s.early.map_or(g.since, |at| at.max(g.since));
            // Whoever says "not yet" isn't silent.
            let until = s.not_yet.map_or(since, |at| at.max(since)).plus(PATIENCE).min(since.plus(AT_IT));
            if now > until && s.is_missing() {
                s.got = Got::Blind;
                self.counts.blind += 1;
            }
        }
        let Some(mine) = mine else {
            self.lacks.set("it isn't known yet what this side has of everybody's actions");
            return self.isnt_planned(now);
        };
        if self.sources.values().any(Source::is_missing) || now < g.next {
            return;
        }
        if self.decide(&mine, g, held, here, now).is_some() {
            self.waits = None;
            return;
        }
        self.isnt_planned(now);
        // Something they name isn't here yet. If nobody has it after a while, it is as if they had said nothing.
        let named = g.named.unwrap_or(now);
        let g = Gathering { named: Some(named), next: now.plus(LOOK_AGAIN), ..g };
        self.phase = Phase::Gathering(g);
        // While not all is here that was done before that, as everybody's own numbers say, nothing can be planned either way, and what comes in may be what they name. Taken for silent, they would be so
        // for good: their notes were thrown away, and what they had of a friend who joined them meanwhile wasn't taken in (@engine-architect).
        let ends = self.sources.values().filter_map(|s| if let Got::Here(g) = &s.got { g.holds.until } else { None });
        let upto = ends.chain(mine.until).chain([g.upto]).min().unwrap_or(g.upto);
        if !here.log().all_here(upto) {
            self.phase = Phase::Gathering(Gathering { named: None, ..g });
            return;
        }
        if now > named.plus(PATIENCE) {
            self.phase = Phase::Gathering(Gathering { named: None, ..g });
            let (log, present) = (here.log(), here.present());
            let from = self.sources.values().map(|s| s.from).min().unwrap_or(present);
            if !self.own_blind && here.noted(from).is_none() {
                self.own_blind = true;
                self.counts.blind += 1;
            }
            for s in self.sources.values_mut() {
                if matches!(&s.got, Got::Here(g) if Acts::of(&g.holds, (Frame(0), present), log).is_none()) {
                    s.got = Got::Blind;
                    self.counts.blind += 1;
                }
            }
        }
    }

    /// Up to where all sides have the same: up to [`Here::shared_to`], or only up to the first action that is in this machine's world and not in another
    /// one's. That may be long before anybody was apart from here, if somebody never got to join what this side joined back then (@chunks-reviewer).
    fn shared_by_all(&self, mine: &Holds, here: &dyn Here) -> Frame {
        let given = self.sources.values().filter_map(|s| match &s.got {
            Got::Here(given) => mine.parted(&given.holds),
            _ => None,
        });
        given.chain([here.shared_to()]).min().expect("one at least")
    }

    /// [`Self::sides`], once everybody's notes reach that far. A slow machine may be behind the frame up to which the sides are compared: its notes
    /// then lack what moves there until then, and nothing else names that. So it is asked again, until it counts as having given none
    /// (@chunks-reviewer, @engine-architect).
    fn sides_up_to(&mut self, r: Frame, old: &BTreeSet<Whose>, here: &dyn Here, now: HostTime) -> Option<Vec<Group>> {
        let mut behind = false;
        for (_, s) in self.sources.iter_mut().filter(|(w, _)| !old.contains(w)) {
            // A game that has ended goes no further.
            let ended = |h: &Holds| h.until.filter(|_| h.stopped).unwrap_or(r);
            if matches!(&s.got, Got::Here(g) if g.noted.reaches < r.min(ended(&g.holds))) {
                s.got = Got::Wanted(now.plus(AGAIN));
                s.early.get_or_insert(now);
                behind = true;
            }
        }
        if behind {
            self.lacks.set("what somebody noted doesn't reach the frame up to which the two are compared");
            return None;
        }
        self.sides(r, old, here)
    }

    /// Everybody's history up to `r`, by what it holds, mine first. `None` while something in one of them isn't here. `old`: those who say
    /// nothing of it, since theirs was a mixture before anybody parted.
    fn sides(&self, r: Frame, old: &BTreeSet<Whose>, here: &dyn Here) -> Option<Vec<Group>> {
        let log = here.log();
        // This machine itself may not have come that far yet.
        if here.present() < r {
            self.lacks.set("this game hasn't come to the frame up to which the two are compared");
            return None;
        }
        if !log.all_here(r) {
            self.lacks.set("not everything is here that was done before the frame up to which the two are compared");
            return None;
        }
        self.lacks.set("an action isn't here that one side names");
        let mine = log.holds_below(r);
        let span = (self.shared_by_all(&mine, here), r);
        let from = self.sources.values().map(|s| s.from).min().unwrap_or(r);
        let me = Whose { old: None, who: self.cfg.me };
        let group = |w: Whose, (acts, authors): (Acts, BTreeMap<ChainId, MemberKey>), noted: Noted| Group {
            acts,
            authors,
            since: noted.since,
            began: vec![],
            noted,
            who: vec![w],
            holds: vec![],
            by: BTreeSet::new(),
            blind: false,
            late: false,
            ended: None,
            pure: BTreeSet::new(),
            left: BTreeMap::new(),
        };
        let of = |holds: &Holds| -> Option<_> {
            Some((Acts::of(holds, span, log)?, holds.heads.iter().map(|h| (h.chain, h.author)).collect()))
        };
        // Never as if it had done nothing: what it did would be gone.
        let own = match here.noted(from) {
            None if self.own_blind => Noted { since: Noted::NEVER, ..here.where_they_were(&me, from) },
            noted => {
                self.lacks.set("this game can't say for sure yet what its own side did, or it is too much");
                noted?
            }
        };
        self.lacks.set("an action isn't here that one side names");
        let mut began = vec![(me, own.since)];
        // What was done later isn't what this is about.
        let below = |h: &Holds| Holds { but: h.but.iter().filter(|b| b.stamp < r).copied().collect(), ..h.clone() };
        let own_began = began.clone();
        let mut out = vec![Group { holds: vec![below(&mine)], began: own_began, ..group(me, of(&mine)?, own) }];
        // A game that is said to have ended before actions of its own is none.
        let mut old = old.clone();
        for (w, s) in &self.sources {
            let Got::Here(given) = &s.got else { continue };
            if let Some(until) = given.holds.until.filter(|_| given.holds.stopped)
                && !Acts::of(&given.holds, (until, Frame(u64::MAX)), log)?.is_empty()
            {
                old.insert(*w);
            }
        }
        for (w, s) in self.sources.iter().filter(|(w, _)| !old.contains(w)) {
            let Got::Here(given) = &s.got else { continue };
            let holds = &given.holds;
            let (acts, authors) = of(holds)?;
            let ended = holds.until.filter(|_| holds.stopped);
            let at = out.iter().position(|g| g.acts == acts && g.ended == ended);
            let at = at.unwrap_or_else(|| {
                out.push(Group { who: vec![], ended, ..group(*w, (acts, authors), Noted::default()) });
                out.len() - 1
            });
            let g = &mut out[at];
            g.who.push(*w);
            g.by.insert(given.by);
            g.holds.push(below(holds));
            g.since = g.since.max(given.noted.since);
            g.noted.with(given.noted.clone());
            g.began.push((*w, given.noted.since));
            began.push((*w, given.noted.since));
            if holds.until.is_none() && !holds.stopped {
                g.pure.insert(w.who);
            }
        }
        one_side_but_for_the_last(&mut out, r, self.frames(UNHEARD_S), log);
        // Whoever gave no notes is of the side that has all they did, sooner of another one than of mine.
        for (w, s) in self.sources.iter().filter(|(w, s)| old.contains(w) || matches!(s.got, Got::Blind)) {
            let chains = chains(w, here);
            let theirs = Acts::all_of(chains.iter().copied(), span, log);
            let noted = here.where_they_were(w, s.from);
            let at = (1..out.len()).chain([0]).find(|at| theirs.is_in(&out[*at].acts));
            match at {
                Some(at) => {
                    out[at].noted.with(noted);
                    out[at].who.push(*w);
                }
                None => {
                    let ended = w.old.and_then(|_| Some(theirs.last(log)?.next()));
                    // It holds at least that. What else is in it, nobody knows.
                    let acts = theirs.with(&out[0].acts);
                    let mut authors = out[0].authors.clone();
                    authors.extend(chains.iter().map(|(chain, _)| (*chain, w.who)));
                    out.push(Group { blind: true, ended, ..group(*w, (acts, authors), noted) });
                }
            }
        }
        begun_late(&mut out, &began, here);
        how_new(&mut out, r, here);
        Some(out)
    }

    /// Says what to do with what is here. `None` if something is still missing for that.
    fn decide(&mut self, mine: &Holds, g: Gathering, held: &[HeldBack], here: &dyn Here, now: HostTime) -> Option<()> {
        let log = here.log();
        let end_of = |s: &Source| match &s.got {
            Got::Here(g) => g.holds.until.filter(|_| !g.holds.stopped),
            _ => None,
        };
        let mut ends: Vec<(Frame, Option<Whose>)> =
            self.sources.iter().filter_map(|(w, s)| Some((end_of(s)?, Some(*w)))).collect();
        // Nobody honest has come so much further than this machine, unless this one is too slow to put anything together. Waited for, a made-up one would hold
        // everybody up (@chunks-reviewer).
        let far = Frame(here.present().0.saturating_add(PATIENCE.as_secs() * self.cfg.hz.round() as u64));
        ends.retain(|(f, _)| *f <= far);
        ends.extend(mine.until.map(|f| (f, None)));
        ends.sort_unstable();
        // The first frame at which one of the histories became a mixture. If nobody differs before that who can be joined now, it is older than
        // the parting: that history has nothing to say of it, and the next end counts. If none is left, a frame that others find as well.
        let mut old: BTreeSet<Whose> = BTreeSet::new();
        let mut asks: BTreeMap<Vec<Whose>, Asks> = BTreeMap::new();
        loop {
            let end = ends.first().map(|e| e.0);
            let r0 = end.unwrap_or(g.upto);
            let mut sides = self.sides_up_to(r0, &old, here, now)?;
            let more = sides[1..].iter().filter(|g| !g.acts.is_in(&sides[0].acts));
            let mut others: Vec<(Frame, Vec<Whose>)> =
                more.map(|g| (sides[0].apart(g, log).unwrap_or(r0), g.who.clone())).collect();
            self.counts.old_ends += u64::from(end.is_some() && others.is_empty());
            // Those whose games stayed open first: they wait for nobody's word.
            // What came out open the last time is tried after all others. Then whoever parted from this side first: the two who did so longest ago choose each other, so nobody is held up by two
            // others who differ in some last moment only. That one waited until everybody else was through with the time that counts, for three minutes (case 44, @engine-architect).
            others.sort_by_key(|(parted, who)| {
                (who.iter().any(|w| self.open.contains(w)), *parted, who.iter().min().copied())
            });
            for (_, who) in others {
                // Up to an earlier frame they may hold what this side does: then there is nobody to join there.
                let theirs = |g: &Group| g.who.iter().any(|w| who.contains(w));
                let find = |sides: &[Group]| sides.iter().position(theirs).filter(|at| *at > 0);
                let Some(mut at) = find(&sides) else { continue };
                let (mut r, mut answer) = (r0, None);
                let words = old_in(&sides[0], &sides[at], held, log)
                    .filter(|h| h.needs_a_word(self.cfg.hz) && !self.others_had(&sides, at, h, held, &old, here));
                let words: Vec<(Whose, Frame)> =
                    words.filter_map(|h| Some((Whose { old: Some(h.anew?), who: h.who }, h.old?.1.next()))).collect();
                let games: Vec<Whose> = words.iter().map(|(w, _)| *w).collect();
                if let Some(until) = words.iter().map(|(_, until)| *until).max() {
                    let parted = sides[0].apart(&sides[at], log).unwrap_or(r0);
                    let noted = [&sides[0].noted, &sides[at].noted];
                    let sorted = sort(parted, self.cfg.strip, noted);
                    let both = sorted.into_iter().filter(|(_, v)| matches!(v, Verdict::Again { .. }));
                    let both: BTreeSet<CellKey> = both.map(|(c, _)| c).collect();
                    let places = hang_together(&both, noted, self.cfg.strip);
                    // Where a script lies one of the two has to stay, and which one is the admin's to say.
                    let scripts = of_scripts(noted);
                    let cant = games.iter().any(|w| self.cant.contains(w))
                        || places.iter().any(|c| c.iter().any(|c| scripts.contains(c)));
                    let lay = |(x, lay): (&ObjectId, &Vec<(Frame, Option<CellKey>)>)| {
                        lay.iter().any(|(_, c)| c.is_some_and(|c| both.contains(&c))).then_some(*x)
                    };
                    let ours: Vec<ObjectId> = noted[0].lay.iter().filter_map(lay).collect();
                    // One for all of them: the last word counts.
                    let words: Option<Vec<(Answer, Frame)>> = games.iter().map(|w| here.agreed(w)).collect();
                    let word = words.and_then(|w| w.into_iter().max_by_key(|(_, at)| *at));
                    let word = word.filter(|(a, _)| !cant || *a != Answer::Join);
                    let Some((a, said)) = word.filter(|(_, said)| *said < here.settled()) else {
                        let (cells, agreed) = (both.into_iter().collect(), word.is_some());
                        // Their version is shown, and it is worked out from this machine's own states.
                        let apart = parted.max(here.shared_to());
                        let ask = Asks { theirs: games.clone(), apart, until, cells, places, ours, cant, agreed };
                        asks.insert(games, ask);
                        continue;
                    };
                    answer = Some(a);
                    // There is no frame at which their old game was heard again, and this one is the same for everybody.
                    if said < r || end.is_none() {
                        r = said;
                        sides = self.sides_up_to(r, &old, here, now)?;
                        self.lacks.set("whoever is to be joined isn't on another side as of the admin's word");
                        at = find(&sides)?;
                    }
                }
                // Whoever has joined the two already did it as of an earlier frame, maybe: they had heard from more, or sooner. It goes in as of
                // the same one here, with what they say hung together then, or their actions would never count as the same.
                let mut given = Vec::new();
                if let Some((as_of, went)) = self.said_by_giver(&sides, at, here).filter(|(f, _)| *f <= r) {
                    let then = if as_of < r { self.sides(as_of, &old, here)? } else { sides.clone() };
                    // Else that joining was about somebody else: what the two differ in was done only after it.
                    if let Some(there) = find(&then) {
                        (r, sides, at, given) = (as_of, then, there, went);
                    }
                }
                // What else waits for a word goes on doing so.
                self.asking.retain(|a| {
                    !asks.contains_key(&a.theirs) && !a.theirs.iter().any(|w| games.contains(w) || who.contains(w))
                });
                self.asking.extend(asks.into_values());
                let theirs = sides.remove(at);
                let ours = sides.swap_remove(0);
                self.plan((r, given), (answer, games), (ours, theirs), &sides, held, here, now);
                return Some(());
            }
            let Some(e) = end else {
                self.asking = asks.into_values().collect();
                // All of it is in, or waits for a word. What was done only just now is looked at again soon.
                let soon = held.iter().any(|h| h.first.is_some_and(|f| f >= r0));
                self.phase = if soon { Phase::Resting(now.plus(PATIENCE)) } else { Phase::Quiet };
                return Some(());
            };
            old.extend(ends.iter().filter(|(f, _)| *f == e).filter_map(|(_, w)| *w));
            ends.retain(|(f, _)| *f != e);
        }
    }

    /// Whether all that would go in of this old game with the side at `at` is what somebody else had in their world all along, whose own game stayed
    /// open: they were cut off together, and nobody waits for an admin because somebody else crashed (@engine-architect). It is somebody of whom
    /// something is held back here since the old game's actions are, or a few seconds later: whoever was heard here meanwhile can't have had them.
    /// What the old game did after they had lost it too isn't in their history, and waits for a word by itself.
    fn others_had(
        &self,
        sides: &[Group],
        at: usize,
        game: &HeldBack,
        held: &[HeldBack],
        old: &BTreeSet<Whose>,
        here: &dyn Here,
    ) -> bool {
        let Some((first, _)) = game.old else { return false };
        let of = chains(&Whose { old: game.anew, who: game.who }, here).into_iter().map(|(c, _)| c).collect();
        let more = sides[at].acts.without(&sides[0].acts).only(&of);
        let since = first.0.saturating_add(self.frames(UNHEARD_S));
        let cut_off = |h: &&HeldBack| {
            h.who != game.who
                && h.anew.is_none()
                && matches!(h.again, Some(Some(_)))
                && h.first.is_some_and(|f| f.0 <= since)
        };
        // By what they themselves say that their world holds.
        let whose = held.iter().filter(cut_off).map(|h| Whose { old: None, who: h.who });
        let mut whose = whose.filter(|w| !old.contains(w) && self.sources.get(w).is_some_and(Source::is_here));
        let has = |w: &Whose| sides[1..].iter().any(|g| g.who.contains(w) && more.is_in(&g.acts));
        whose.any(|w| has(&w))
    }

    /// Where things went when the first of `sides` and the one at `at` were joined, and as of which frame, if somebody has all of both in already and
    /// has said so. Not one from before this machine missed anybody: what went in then is in its world too.
    fn said_by_giver(&self, sides: &[Group], at: usize, here: &dyn Here) -> Option<(Frame, Vec<Reached>)> {
        let all = sides[0].acts.with(&sides[at].acts);
        let apart = sides[0].apart(&sides[at], here.log())?.max(here.shared_to());
        let done = |g: &&Group| all.is_in(&g.acts);
        let by: BTreeSet<&MemberKey> = sides[1..].iter().filter(done).flat_map(|g| &g.pure).collect();
        let went = self.words.newest(apart, |m| by.contains(m));
        // Somebody who gave up names nothing that went anywhere, and it is in there as of that frame all the same.
        let Some(kept) = self.words.newest_kept(apart, |m| by.contains(m)) else { return went };
        let (of, went) = went.unwrap_or_default();
        Some((of.max(kept), went))
    }

    /// Joins `ours` and `theirs` as of `r`. `given`: [`Self::said_by_giver`].
    #[allow(clippy::too_many_arguments)]
    fn plan(
        &mut self,
        (r, given): (Frame, Vec<Reached>),
        (answer, agreed): (Option<Answer>, Vec<Whose>),
        (ours, theirs): (Group, Group),
        others: &[Group],
        held: &[HeldBack],
        here: &dyn Here,
        now: HostTime,
    ) {
        let log = here.log();
        self.coming = None;
        let Some(apart) = ours.apart(&theirs, log) else {
            self.phase = Phase::Quiet;
            return;
        };
        // Trace: who joins whom, and the first action that only one of the two has, whose it is, at which place of its chain, and what the agreement says of its frame.
        let who = |g: &Group| g.who.iter().map(|w| (w.who.0[0], w.old.map(|f| f.0))).collect::<Vec<_>>();
        let runs = |x: &Group, y: &Group| {
            let all = x.acts.without(&y.acts);
            all.runs()
                .map(|(c, from, to)| {
                    (x.authors.get(&c).map(|m| m.0[0]), from, to, log.stamp_from(&c, from).map(|f| f.0))
                })
                .take(6)
                .collect::<Vec<_>>()
        };
        println!(
            "PLAN {:02x}: {:02x?} joins {:02x?} as of {}, parted {}; only here {:02x?}, only there {:02x?}, first {:?} {:?}; others {:02x?}; shared to {}, known up to {:?}",
            self.cfg.me.0[0],
            who(&ours),
            who(&theirs),
            r.0,
            apart.0,
            runs(&ours, &theirs),
            runs(&theirs, &ours),
            ours.first(&theirs, log).map(|(f, m)| (f.0, m.0[0])),
            theirs.first(&ours, log).map(|(f, m)| (f.0, m.0[0])),
            others.iter().map(|g| (who(g), ours.apart(g, log).map(|f| f.0))).collect::<Vec<_>>(),
            here.shared_to().0,
            self.sources
                .iter()
                .map(|(w, s)| match &s.got {
                    Got::Here(g) => (w.who.0[0], g.holds.until.map(|f| f.0), g.holds.stopped),
                    _ => (w.who.0[0], None, false),
                })
                .collect::<Vec<_>>()
        );
        // One of the two lacks something from before the notes begin: then they have to go further back.
        let mut further = false;
        for w in ours.who.iter().chain(&theirs.who) {
            let Some(s) = self.sources.get_mut(w).filter(|s| s.from > apart) else { continue };
            match s.got {
                Got::Blind => s.from = apart,
                _ => *s = Source::wanted(apart, now),
            }
            further = true;
        }
        if further {
            let step = self.frames(STEP_S).max(1);
            let upto = Frame(here.present().0 / step * step);
            self.phase = Phase::Gathering(Gathering { since: now, named: None, next: now, upto });
            return;
        }

        let all = ours.acts.with(&theirs.acts);
        let whole = |h: &&HeldBack| {
            let new = |chain: &ChainId| h.anew.is_none_or(|f| log.stamp_from(chain, 1).is_some_and(|s| s >= f));
            let chains = log.chains_of(&h.who).into_iter().filter(|(chain, _)| new(chain));
            matches!(h.again, Some(Some(_))) && Acts::all_of(chains, (here.shared_to(), r), log).is_in(&all)
        };
        self.again = held.iter().filter(whole).filter_map(|h| Some((h.who, h.again??))).collect();
        let take = Take { whole: self.again.keys().copied().collect(), runs: all.without(&ours.acts).runs().collect() };
        let keep = held.iter().any(|h| h.again.is_some() && !self.again.contains_key(&h.who));

        // Somebody who has all of it in already gives it as it is now, and nothing is worked out twice.
        let done = |g: &&Group| !g.pure.is_empty() && all.is_in(&g.acts);
        let done = [&theirs].into_iter().chain(others).find(done);
        let is_larger = ours.size(&theirs) > theirs.size(&ours);
        let from: BTreeSet<MemberKey> = done.map(|g| g.pure.clone()).unwrap_or_default();
        let rest = theirs.by.difference(&from).copied();
        let mut job = Job {
            take,
            ours: ours.who.clone(),
            theirs: theirs.who.clone(),
            agreed,
            from: from.iter().copied().chain(rest).collect(),
            ended: theirs.ended,
            back: !is_larger,
            stays: if is_larger { Side::A } else { Side::B },
            first: ours.first_of_both(&theirs, log),
            keep,
            made: made_on_both([&ours.noted.guests, &theirs.noted.guests]),
            noted: Noticed(if keep { Arc::new(theirs.noted.clone()) } else { Arc::default() }),
            // What was done before is in this machine's own world already, by everybody.
            apart: apart.max(here.shared_to()),
            ..Job::of(apart, Some(r))
        };
        job.made.retain(|f, _| *f >= job.apart);
        for (x, lay) in ours.noted.lay.iter().chain(&theirs.noted.lay) {
            job.lay.entry(*x).or_default().extend(lay.iter().filter_map(|(_, c)| *c));
        }

        // Both have had every place they were in with its latest state, and their games went on: then all of it goes in as late actions.
        let started = |n: &Noted| !n.started.is_empty() || !n.lacks.is_empty();
        let started = started(&ours.noted) || started(&theirs.noted);
        let near = here.present().0.saturating_sub(apart.0) <= self.frames(SHORT_S);
        // Also where this machine's world begins after it, as right after a joining. It can't go in then, and whoever lacks it goes over into the others' world: a small world
        // needs a state from before it, and there is none (@chunks-reviewer).
        if near && !started && !theirs.blind && !ours.late && !theirs.late && theirs.ended.is_none() {
            self.last = self.last.wrapping_add(1);
            (job.id, job.as_of) = (self.last, None);
            self.counts.short += 1;
            self.put_in(Box::new(job), Answer::Join);
            return;
        }

        self.counts.begun_late += u64::from(ours.late || theirs.late);
        // Not one that would have needed a word: that came along with somebody who had it all the time.
        let crashed = old_in(&ours, &theirs, held, log).filter(|h| !h.needs_a_word(self.cfg.hz));
        let away = crashed.filter_map(|h| h.anew).max().map(|anew| anew.0.saturating_sub(apart.0));
        if let Some(long) = away.filter(|long| answer.is_none() && *long > self.frames(UNASKED_S)) {
            self.counts.unasked += 1;
            self.counts.unasked_secs += (long as f64 / self.cfg.hz) as u64;
        }
        job.others_have = others.iter().flat_map(|g| &g.began).any(|(_, since)| *since <= job.parted);
        let mut both = self.share_out(&mut job, [&ours, &theirs], done, here);
        if let Some(done) = done {
            // What is empty there and was here isn't fetched: the notes of whoever put their world together with somebody's begin only then, so all places in which they were count, ten thousand empty ones for
            // each player (case 40; the cure is @chunks-reviewer's).
            let did = idle_but_for(&ours.noted);
            let there = self.empty_there(done, r, here);
            let empty: BTreeSet<CellKey> =
                there.iter().filter(|c| job.fetch.contains(c) && !did.contains(c)).copied().collect();
            let empty_here = here.empty_as_of(&empty, r);
            println!(
                "DBG fetch: {} places, {} empty there, {} of them nothing done here, {} empty here too",
                job.fetch.len(),
                there.len(),
                empty.len(),
                empty_here.len()
            );
            for c in empty_here {
                job.fetch.remove(&c);
                job.disputed.remove(&c);
                job.right.remove(&c);
                both.remove(&c);
            }
            // Also what something came to only there. But a place that they name and don't have themselves nobody can give with what came to it
            // in it: this machine works out what that came from, if it has the place.
            let gives = |c: &&CellKey| here.has(c) && done.noted.gives(c);
            job.fetch.extend(given.iter().flat_map(|g| &g.reached).filter(gives));
            Self::add_named(&mut job, r, given.iter(), here);
            job.fetch.retain(|c| !(job.again_here.contains(c) && job.work.contains_key(c)));
            job.given = Some(given.clone());
            job.reached = given;
        }
        let answer = answer.unwrap_or(Answer::Join);
        self.with_one_version(&mut job, both, answer);
        self.follow(&mut job, here);
        self.give_up(&mut job, done, here);
        job.named = Arc::new(self.named_in(&job, [&ours, &theirs], r));
        // Whoever only fetches it took no state to begin from.
        if done.is_none() {
            let starts = Starts::of([&ours, &theirs], r, here.steps_before());
            let of = [ours, theirs];
            self.coming = starts.map(|starts| Box::new(Sides { of, starts, trying: None, rests: None }));
        }
        self.rounds = 0;
        self.work_out(Box::new(job), answer);
    }

    /// [`Job::named`]: what is stamped from the parting on and below `r`, by frame.
    fn named_in(&self, job: &Job, sides: [&Group; 2], r: Frame) -> Vec<Named> {
        let mut out: BTreeMap<(Frame, Hash), Named> = BTreeMap::new();
        for (w, s) in &self.sources {
            let Got::Here(given) = &s.got else { continue };
            if w.old.is_some() || w.who == self.cfg.me || !sides.iter().any(|g| g.who.contains(w)) {
                continue;
            }
            // What a script did there has no author to be asked.
            let acts: BTreeSet<Hash> = given.noted.aimed.iter().map(|(.., act)| *act).collect();
            for (cell, at, act) in &given.noted.happened {
                if *at >= job.apart && *at < r && job.disputed.contains_key(cell) && acts.contains(act) {
                    let new = || Named { at: *at, act: *act, cells: Vec::new(), by: Vec::new() };
                    let n = out.entry((*at, *act)).or_insert_with(new);
                    if !n.cells.contains(cell) {
                        n.cells.push(*cell);
                    }
                    if n.by.last() != Some(&w.who) {
                        n.by.push(w.who);
                    }
                }
            }
        }
        out.into_values().collect()
    }

    /// The places in which nothing lies on the side of `g`, and nothing happened since before `r`. Each of those whose world is no mixture says so only of the places in which they were as of that frame, by their
    /// signed actions, and nobody who was there says otherwise: whoever wasn't may have an old copy without what somebody of their side has put there (@chunks-reviewer).
    fn empty_there(&self, g: &Group, r: Frame, here: &dyn Here) -> BTreeSet<CellKey> {
        let nothing = Noted::nothing();
        let (mut empty, mut other): (BTreeSet<CellKey>, BTreeSet<CellKey>) = Default::default();
        for w in g.who.iter().filter(|w| w.old.is_none() && g.pure.contains(&w.who)) {
            let Some(Got::Here(given)) = self.sources.get(w).map(|s| &s.got) else { continue };
            let did = idle_but_for(&given.noted);
            let there = here.where_they_were(w, r).present.into_iter().filter(|(_, s)| s.from <= r);
            for (c, _) in there {
                let is = given.noted.since <= r && given.noted.now.get(&c) == Some(&nothing) && !did.contains(&c);
                let of = if is { &mut empty } else { &mut other };
                of.insert(c);
            }
        }
        empty.retain(|c| !other.contains(c));
        empty
    }

    /// After enough tries one version stays in all that both did something in, also where an admin said that it is to be joined: nobody is asked for it (the user, 2026-12-25).
    /// Only on the side whose version that is. The others go on trying, find that this side has all of it in, and fetch what it has. So everybody ends with the same,
    /// also where only one of them couldn't do it.
    ///
    /// Each try is as of a later frame, and by then another side may be the larger one, or the two try at different speeds. So both may give up. That is why
    /// whoever does says so ([`Kept`]), and all go by the same one of them ([`Self::follow`]).
    ///
    /// `done`: somebody has all of it in already, and gives what they have. That leaves what isn't there.
    fn give_up(&mut self, job: &mut Job, done: Option<&Group>, here: &dyn Here) {
        let tries = self.tries_with(&job.theirs);
        let enough = if job.stays == Side::A { TRIES } else { 4 * TRIES };
        let given = |c: &CellKey| done.is_some_and(|g| g.noted.gives(c));
        let all: BTreeSet<CellKey> = job.disputed.keys().copied().filter(|c| !given(c)).collect();
        if tries < enough || all.is_empty() {
            return;
        }
        job.keeps = all.iter().copied().filter(|c| here.has(c)).collect();
        job.elsewhere.retain(|c| !all.contains(c));
        self.one_stays(job, all, Answer::KeepOurs);
        job.gave_up = true;
    }

    /// How often it came to nothing with these.
    fn tries_with(&self, theirs: &[Whose]) -> u32 {
        theirs.iter().filter_map(|w| self.tries.get(w)).copied().max().unwrap_or(0)
    }

    /// Where a script lies, or an admin said so, one version stays.
    fn with_one_version(&mut self, job: &mut Job, both: BTreeSet<CellKey>, answer: Answer) {
        let scripts = std::mem::take(&mut job.one_stays);
        self.one_stays(job, if answer == Answer::Join { scripts } else { both }, answer);
    }

    /// The places among `both` that nobody has from the parting on and that this machine works out for all. Of whatever hangs together it is the one of those who were there since whose notes begin first; if
    /// nobody was, of all. Who was there everybody finds by the signed actions, so whoever is far away and has an old copy of it, or none, isn't named (@diverge-eng).
    fn works_for_all(
        &self,
        job: &Job,
        sides: [&Group; 2],
        both: &BTreeSet<CellKey>,
        here: &dyn Here,
    ) -> BTreeSet<CellKey> {
        let Some(all) = by_when_they_begin(job, sides).filter(|_| !job.others_have) else { return BTreeSet::new() };
        let r = job.as_of.unwrap_or(Frame(u64::MAX));
        let were = |w: &Whose| -> (Whose, BTreeSet<CellKey>) {
            let there = here.where_they_were(w, job.parted).present.into_iter();
            (*w, there.filter(|(_, s)| s.from <= r).map(|(c, _)| c).collect())
        };
        let were: Vec<(Whose, BTreeSet<CellKey>)> = all.iter().map(were).collect();
        let is_mine = |cells: &BTreeSet<CellKey>| {
            let there = were.iter().find(|(_, had)| cells.iter().any(|c| had.contains(c)));
            there.or(were.first()).is_some_and(|(w, _)| w.who == self.cfg.me)
        };
        hang_together(both, sides.map(|g| &g.noted), self.cfg.strip).into_iter().filter(is_mine).flatten().collect()
    }

    /// Those places among `both` in which something was a guess for both sides as they parted ([`Job::cant_begin`]), and that this machine works out all the same, with what it has. Of whatever hangs together
    /// with one it is the player who was there since and came there first, by the signed actions: whoever is new in a world has guesses for some seconds, and whoever was there before knows how it was
    /// (case 44, 721, @engine-architect). If nobody was there, it is one that everybody finds alike. Whoever this names and for whom nothing there is a guess works it out as ever.
    fn knows_no_less(&self, job: &Job, sides: [&Group; 2], both: &BTreeSet<CellKey>, here: &dyn Here) -> Vec<CellKey> {
        if job.cant_begin.is_disjoint(both) || job.begins_alone() {
            return Vec::new();
        }
        let r = job.as_of.unwrap_or(Frame(u64::MAX));
        let of = |(w, side): (&Whose, Side)| {
            let from = |f: Frame| here.where_they_were(w, f).present.into_iter().filter(|(_, s)| s.from <= r);
            let since: BTreeSet<CellKey> = from(job.parted).map(|(c, _)| c).collect();
            let mut first: BTreeMap<CellKey, Frame> = BTreeMap::new();
            for (c, s) in from(Frame(0)).filter(|(c, _)| since.contains(c)) {
                first.entry(c).and_modify(|f| *f = s.from.min(*f)).or_insert(s.from);
            }
            ((side != job.stays, w.who), first)
        };
        let all = job.ours.iter().map(|w| (w, Side::A)).chain(job.theirs.iter().map(|w| (w, Side::B)));
        let were: Vec<_> = all.filter(|(w, _)| w.old.is_none()).map(of).collect();
        let is_mine = |cells: &BTreeSet<CellKey>| {
            let came = were
                .iter()
                .filter_map(|(k, first)| Some((cells.iter().filter_map(|c| first.get(c)).min().copied()?, *k)));
            let who = came.min().map(|(_, k)| k).or_else(|| were.iter().map(|(k, _)| *k).min());
            who.is_some_and(|(_, who)| who == self.cfg.me)
        };
        let groups = hang_together(both, sides.map(|g| &g.noted), self.cfg.strip).into_iter();
        let groups = groups.filter(|g| !g.is_disjoint(&job.cant_begin) && is_mine(g));
        groups.flatten().filter(|c| job.cant_begin.contains(c)).collect()
    }

    /// Says for each place of the two sides who has it right, or that it is to be worked out, and here or fetched. `done`: somebody who has all
    /// of it in already. All that both did something in.
    ///
    /// Whoever begins later than the sides parted leaves what they can't begin to somebody who has it from then on. If nobody has, one of them works it out for all ([`Self::works_for_all`]). Else each
    /// left the places in which they had met to the others, all fetched them, and what was put there while they were apart was gone from every world (case 44).
    fn share_out(
        &self,
        job: &mut Job,
        [ours, theirs]: [&Group; 2],
        done: Option<&Group>,
        here: &dyn Here,
    ) -> BTreeSet<CellKey> {
        let sorted = sort(job.parted, self.cfg.strip, [&ours.noted, &theirs.noted]);
        // Trace: how the places of what was put somewhere once or twice, and never moved, are shared out.
        for (who, g) in [("ours", ours), ("theirs", theirs)] {
            for (x, lay) in g.noted.lay.iter().filter(|(_, lay)| lay.len() <= 2).take(60) {
                let of = lay.iter().map(|(f, c)| {
                    let c = c.as_ref();
                    let v = c.and_then(|c| sorted.get(c));
                    let v = v.map(|v| match v {
                        Verdict::Same => "same".to_string(),
                        Verdict::From(s) => format!("from {s:?}"),
                        Verdict::Again { from, .. } => format!("again from {}", from.0),
                    });
                    (
                        f.0,
                        c.map(|c| (c.level, c.c)),
                        v,
                        c.map(|c| (here.has(c), here.works_out(c), done.map(|g| g.noted.gives(c)))),
                    )
                });
                println!(
                    "SHARE {who} {:02x?}: {x:?}: {:?}",
                    g.who.iter().map(|w| w.who.0[0]).collect::<Vec<_>>(),
                    of.collect::<Vec<_>>()
                );
            }
        }
        // All that both did something in, whatever of it is here: so every machine finds the same.
        let both: BTreeSet<CellKey> =
            sorted.iter().filter(|(_, v)| matches!(v, Verdict::Again { .. })).map(|(c, _)| *c).collect();
        let sides = [&ours.noted, &theirs.noted];
        job.say_where_it_ends(sides);
        let scripts = of_scripts(sides);
        for cells in hang_together(&both, sides, self.cfg.strip) {
            if cells.iter().any(|c| scripts.contains(c)) {
                job.one_stays.extend(cells);
            }
        }
        // Whoever put their world together with somebody else's since the sides parted may have no state to begin from ([`Job::elsewhere`]), and who
        // is there says nothing of that. So everybody works out what they have.
        let all = ours.since.max(theirs.since) > job.parted;
        job.cant_begin = self.cant_begin.get(&job.parted).cloned().unwrap_or_default();
        // By the notes of the other side alone: whatever they lack from then on they may have to leave to this one.
        job.for_all = self.works_for_all(job, [ours, theirs], &both, here);
        job.takes_over = theirs.since > job.parted && (!job.for_all.is_empty() || !job.begins_alone());
        let guessed = self.knows_no_less(job, [ours, theirs], &both, here);
        job.for_all.extend(guessed);
        let mut begin: BTreeSet<CellKey> = BTreeSet::new();
        // After enough tries they are fetched like the rest: nothing would ever settle if this went on for good (@chunks-reviewer).
        if done.is_some() && self.tries_with(&job.theirs) < TRIES {
            // Whoever came here since then was given a place as a guess, in place of the right one that they had. So nobody who is there has it for certain, whoever has it and isn't there counts as old, and if
            // all fetched it this machine's world of before would come back as the newest (case 44, @chunks-reviewer). With what hangs together with it.
            let mine = |c: &CellKey| here.gave_as_guess(c) && here.works_out(c);
            let groups = hang_together(&both, sides, self.cfg.strip).into_iter();
            let of: BTreeSet<CellKey> = groups.filter(|g| g.iter().any(mine)).flatten().collect();
            let mut from: BTreeMap<CellKey, Frame> = BTreeMap::new();
            for (c, v) in &sorted {
                match v {
                    Verdict::Again { from: f, .. } if of.contains(c) && here.works_out(c) => {
                        from.insert(*c, (*f).max(job.apart));
                    }
                    Verdict::From(Side::B) if mine(c) => _ = from.insert(*c, job.apart),
                    _ => {}
                }
            }
            if !from.is_empty() {
                job.again_here = here.begins(&from, job.anew).unwrap_or_default();
            }
        }
        for (cell, verdict) in sorted {
            let again = match verdict {
                Verdict::Same => None,
                // Nobody has it, and what they did there is here.
                Verdict::From(Side::B) if theirs.blind || job.again_here.contains(&cell) => {
                    Some((job.apart, Base::Common))
                }
                Verdict::From(side) => {
                    job.right.insert(cell, side);
                    if side == Side::B && here.has(&cell) {
                        job.fetch.insert(cell);
                    }
                    None
                }
                Verdict::Again { from, base } => Some((from.max(job.apart), base)),
            };
            let Some(again) = again else { continue };
            job.disputed.insert(cell, again);
            let is_done = !job.again_here.contains(&cell) && done.is_some_and(|g| g.noted.gives(&cell));
            // What began without its real state needs none from when they parted.
            if !is_done && (matches!(again.1, Base::Common | Base::Real(_)) || job.cant_begin.contains(&cell)) {
                begin.insert(cell);
            }
            // Of a place that nobody has there is nobody to work it out for the others: whoever knows of something there does.
            let mine = job.for_all.contains(&cell)
                || here.works_out(&cell)
                || all && here.has(&cell)
                || again.1 == Base::Nobody && ours.noted.lacks.contains(&cell);
            if !is_done && mine {
                job.work.insert(cell, again);
            } else if here.has(&cell) {
                job.fetch.insert(cell);
            }
        }
        job.leave_what_cant_begin(begin, here);
        both
    }
}

/// All of the two sides by when their notes begin. Of several that begin at once those on the side whose version would stay come first, and then the one with the smaller key. `None` if somebody noted all since
/// the parting, or never missed anybody, or gave no notes. It goes by the notes alone, not by what this machine has: so all of them find the same (@chunks-reviewer, @diverge-eng, @engine-architect).
fn by_when_they_begin(job: &Job, [ours, theirs]: [&Group; 2]) -> Option<Vec<Whose>> {
    let mut all = Vec::new();
    for (g, side) in [(ours, Side::A), (theirs, Side::B)] {
        for w in &g.who {
            let since = g.began.iter().find(|(x, _)| x == w)?.1;
            (since > job.parted && since != Noted::NEVER).then_some(())?;
            all.push(((since, side != job.stays, w.who), *w));
        }
    }
    all.sort_unstable_by_key(|(k, _)| *k);
    Some(all.into_iter().map(|(_, w)| w).collect())
}

/// Whoever names the same but for the last moments of somebody else's own actions is of that one's side (case 44, @provenance-eng, @engine-architect).
///
/// An author sends an action only to those whom it concerns. Whoever is far away learns that there were some with the next one that does concern them, and what came last before `r` they can't name yet. Taken for
/// a side of its own, somebody back from a time apart was joined with that one alone; those last actions stayed held back, and all of it was done a second time for them, with thousands of places fetched. And
/// each machine came to other sides than the others.
///
/// The same goes for two who are far from each other and each lack what the other one did last: they were never apart, and what one side holds is what the two do together. Taken for two sides, only one of
/// them was joined, and the other one brought a second return a minute later, as of now and with ten thousand places (case 44, 718).
///
/// Not if they say themselves that they hold it back, nor if this machine doesn't hear one of them: what it did in the moment before they parted would then never go in.
fn one_side_but_for_the_last(groups: &mut Vec<Group>, r: Frame, moments: u64, log: &dyn HoldsBack) {
    let away: BTreeSet<MemberKey> = log.held_back().into_iter().map(|h| h.who).collect();
    let since = Frame(r.0.saturating_sub(moments));
    let is_of = |g: &Group, of: &Group, own: bool| {
        // All that `lacks` hasn't got is what those of `has` did last themselves.
        let only_the_last = |lacks: &Group, has: &Group| {
            let more = has.acts.without(&lacks.acts);
            let theirs = |c: &ChainId| {
                has.authors.get(c).is_some_and(|a| has.who.iter().any(|w| w.who == *a && w.old.is_none()))
            };
            let held = |(c, from, to): (ChainId, u64, u64)| {
                lacks.holds.iter().flat_map(|h| &h.but).any(|b| b.chain == c && b.from <= to && from <= b.to)
            };
            more.is_empty()
                || more.runs().all(|run| theirs(&run.0) && !held(run)) && more.first(log).is_some_and(|f| f >= since)
        };
        g.ended == of.ended
            && g.acts != of.acts
            && only_the_last(g, of)
            && only_the_last(of, g)
            && !(own && g.who.iter().any(|w| away.contains(&w.who)))
    };
    let find = |groups: &[Group]| {
        let mut pairs = (1..groups.len()).flat_map(|g| (0..groups.len()).map(move |of| (g, of)));
        pairs.find(|(g, of)| g != of && is_of(&groups[*g], &groups[*of], *of == 0))
    };
    while let Some((g, of)) = find(&groups[..]) {
        let one = groups.remove(g);
        let to = &mut groups[if of > g { of - 1 } else { of }];
        if !one.acts.is_in(&to.acts) {
            // Neither has less than the other one, and which of them is left is by chance: what either said of a joining counts (@diverge-eng).
            to.acts = to.acts.with(&one.acts);
            to.pure.extend(one.pure);
        }
        to.noted.with(one.noted);
        to.since = to.since.max(one.since);
        to.began.extend(one.began);
        to.who.extend(one.who);
        to.by.extend(one.by);
        to.holds.extend(one.holds);
        to.authors.extend(one.authors);
    }
    say_why_apart(groups, since, &away, log);
}

/// Trace: for each two that aren't one side what the one lacks of the other, from which frame on, and what said no. Only if that is another than the last time.
fn say_why_apart(groups: &[Group], since: Frame, away: &BTreeSet<MemberKey>, log: &dyn HoldsBack) {
    thread_local!(static SAID: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) });
    let who = |g: &Group| g.who.iter().map(|w| (w.who.0[0], w.old.map(|f| f.0))).collect::<Vec<_>>();
    let mut all = String::new();
    for (i, g) in groups.iter().enumerate() {
        for (k, of) in groups.iter().enumerate().filter(|(k, _)| *k != i) {
            let more = of.acts.without(&g.acts);
            let runs: Vec<_> = more
                .runs()
                .take(4)
                .map(|(c, from, to)| {
                    let by = of.authors.get(&c);
                    let own = by.is_some_and(|a| of.who.iter().any(|w| w.who == *a && w.old.is_none()));
                    let held =
                        g.holds.iter().flat_map(|h| &h.but).any(|b| b.chain == c && b.from <= to && from <= b.to);
                    (by.map(|m| m.0[0]), from, to, log.stamp_from(&c, from).map(|f| f.0), own, held)
                })
                .collect();
            all += &format!(
                "
NOT ONE SIDE: {:02x?} lacks of {:02x?}: (whose, from, to, frame, their own, held back) {runs:02x?}, first {:?}, only from {} on it would do; ended {:?} {:?}; ours {}, not heard {:02x?}",
                who(g),
                who(of),
                more.first(log).map(|f| f.0),
                since.0,
                g.ended.map(|f| f.0),
                of.ended.map(|f| f.0),
                i == 0 || k == 0,
                away.iter().map(|m| m.0[0]).collect::<Vec<_>>()
            );
        }
    }
    SAID.with_borrow_mut(|said| {
        if !all.is_empty() && *said != all {
            println!("{}", all.trim_start());
            *said = all;
        }
    });
}

/// Fills in what nobody on a side noted. `began`: from when on each names all there was. Whoever has put their world together with somebody's since the
/// sides parted has nothing of the time before that, and whoever never missed anybody noted nothing at all. If all of a side are like that, everything
/// counts where they were, and where those were who did something there and aren't here any more: nobody else names it. Whoever only came later did
/// nothing before that. It is from the first frame that not all sides share, so that every machine comes to the same. As long as one of them has noted all of it,
/// that has all places in which anybody of the side was.
///
/// From when their own notes begin these name all there was, so of somebody who gave any only the places count in which they were before that. Else whoever lost the others two seconds after they had come
/// in, and then walked for a minute, had each place on their way worked out or fetched, all of them empty (case 44).
///
/// Nor do those count that were empty all the time ([`empty_since`]): whoever only stands somewhere is in ten thousand places.
fn begun_late(groups: &mut [Group], began: &[(Whose, Frame)], here: &dyn Here) {
    let log = here.log();
    let [ours, others @ ..] = &*groups else { return };
    let Some(first) = others.iter().filter_map(|g| ours.apart(g, log)).min() else { return };
    if began.iter().all(|(_, since)| *since <= first) {
        return;
    }
    let held = log.held_back();
    // From when on they did anything in this game of theirs, if that was before `since`.
    let did = |w: &Whose, since: Frame| {
        let anew = held.iter().filter(|_| w.old.is_none()).find(|h| h.who == w.who).and_then(|h| h.anew);
        let start = |c: &ChainId| log.stamp_from(c, 1);
        let mut own = chains(w, here);
        own.retain(|(c, _)| anew.is_none_or(|f| start(c).is_none_or(|s| s >= f)));
        // None at all below that, and none that isn't in memory any more.
        let none = |below: Frame| own.iter().all(|(c, last)| log.last_place(c, *last, below) == Some(0));
        let from = || if none(first) { own.iter().filter_map(|(c, _)| start(c)).min().unwrap_or(first) } else { first };
        (!none(since)).then(from)
    };
    let there: BTreeSet<MemberKey> = groups.iter().flat_map(|g| &g.who).map(|w| w.who).collect();
    let empty = empty_since(groups, began, first);
    for g in groups {
        let of: Vec<_> = began.iter().filter(|(w, _)| g.who.contains(w)).collect();
        if of.is_empty() || of.iter().any(|(_, since)| *since <= first) {
            continue;
        }
        // Not whoever was away from this side: what they did since isn't in it.
        let since = |(c, _, to): &(ChainId, u64, u64)| log.last_place(c, *to, first).is_none_or(|n| n < *to);
        let gone = g.acts.runs().filter(since).filter_map(|(c, ..)| g.authors.get(&c));
        let gone: BTreeSet<MemberKey> = gone.filter(|m| !there.contains(m)).copied().collect();
        let late = of.iter().filter_map(|(w, since)| Some((*w, did(w, *since)?.max(first), *since)));
        let names: Vec<(Whose, Frame, Frame)> =
            late.chain(gone.into_iter().map(|who| (Whose { old: None, who }, first, Noted::NEVER))).collect();
        g.late = of.iter().any(|(_, since)| *since != Noted::NEVER) && !names.is_empty();
        let known: BTreeSet<CellKey> = g.noted.now.keys().filter(|c| empty.contains(c)).copied().collect();
        names.into_iter().for_each(|(w, from, until)| {
            let mut there = first_there_before(here.where_they_were(&w, from), until);
            // What only the others name they may have left something in.
            let counts = |c: &CellKey| !known.contains(c);
            there.present.retain(|(c, _)| counts(c));
            there.moving.retain(|(c, _)| counts(c));
            there.happened.retain(|(c, ..)| counts(c));
            there.now.retain(|c, _| counts(c));
            g.noted.with(there);
        });
    }
}

/// The places in which nothing lies on any side that names them, and nothing happened as far as was noted. One of these sides has noted all since they parted at `first`, so there was nothing then either, for all of
/// them. If somebody of a side whose notes begin later put something there before that, it is gone, and counts where it lies now. By the notes alone, so all machines find the same.
fn empty_since(groups: &[Group], began: &[(Whose, Frame)], first: Frame) -> BTreeSet<CellKey> {
    let nothing = Noted::nothing();
    let (mut whole, mut other): (BTreeSet<CellKey>, BTreeSet<CellKey>) = Default::default();
    for g in groups {
        let has_all = began.iter().any(|(w, since)| *since <= first && g.who.contains(w));
        other.extend(idle_but_for(&g.noted));
        for (c, h) in &g.noted.now {
            match *h == nothing {
                false => _ = other.insert(*c),
                true if has_all => _ = whole.insert(*c),
                true => {}
            }
        }
    }
    whole.retain(|c| !other.contains(c));
    whole
}

/// Where something happened, or lay or moved for a while, or that somebody began without its real state.
fn idle_but_for(n: &Noted) -> BTreeSet<CellKey> {
    let mut out = not_idle([n, &Noted::default()], true);
    out.extend(n.happened.iter().map(|(c, ..)| *c));
    out
}

/// What is said of the places in which somebody was before `until`, by when they were there first.
fn first_there_before(mut n: Noted, until: Frame) -> Noted {
    n.present.retain(|(_, s)| s.from < until);
    n.moving.retain(|(_, s)| s.from < until);
    n.happened.retain(|(_, f, _)| *f < until);
    n.changed.retain(|c| c.from < until);
    let there: BTreeSet<CellKey> =
        n.present.iter().map(|(c, _)| *c).chain(n.happened.iter().map(|(c, ..)| *c)).collect();
    n.now.retain(|c, _| there.contains(c));
    n
}

/// Fills in how new what each side has is of the places that another one began without their real state ([`Noted::real`]): by who had them
/// last as everybody's signed actions say, and so the same on every machine, whoever is connected and whatever anybody says of it
/// (@engine-architect, @chunks-reviewer).
fn how_new(groups: &mut [Group], r: Frame, here: &dyn Here) {
    let began: BTreeSet<CellKey> = groups.iter().flat_map(|g| g.noted.started.keys().copied()).collect();
    if began.is_empty() {
        return;
    }
    for g in groups {
        g.left = g.who.iter().filter(|w| w.old.is_none()).map(|w| (w.who, here.left(&w.who))).collect();
        let who: Vec<_> = g.of_now().collect();
        let mut last: BTreeMap<CellKey, Frame> = BTreeMap::new();
        let mut later = |c: CellKey, f: Frame| {
            last.entry(c).and_modify(|l| *l = f.max(*l)).or_insert(f);
        };
        for c in began.iter().filter(|c| !g.noted.started.contains_key(c)) {
            had_last(&who, c, r, &|who, c, r| here.had(who, c, r)).into_iter().for_each(|f| later(*c, f));
        }
        // Where they were since, for whoever couldn't hear them.
        for (c, s) in g.noted.present.iter().filter(|(c, _)| began.contains(c) && !g.noted.started.contains_key(c)) {
            later(*c, Frame(s.to.map_or(r, |to| to.min(r)).0.saturating_sub(1)));
        }
        let step = |f: Frame| here.steps_before().saturating_add(f.0);
        g.noted.real = last.into_iter().map(|(c, f)| (c, HowNew::kept(step(f)))).collect();
    }
}

/// Old games of which something is held back.
fn old_games(held: &[HeldBack]) -> impl Iterator<Item = Whose> + '_ {
    held.iter().filter(|h| h.count > 0).filter_map(|h| Some(Whose { old: Some(h.anew?), who: h.who }))
}

/// Those of whose old game something would go in with `theirs`. It goes by the log alone: whose history names it, and what it says of where that
/// game ended, makes no difference, and as little as one action is enough.
fn old_in<'a>(
    ours: &Group,
    theirs: &Group,
    held: &'a [HeldBack],
    log: &dyn HoldsBack,
) -> impl Iterator<Item = &'a HeldBack> + use<'a> {
    let more: Vec<_> = theirs.acts.without(&ours.acts).runs().collect();
    let has = |h: &&HeldBack| {
        let Some(anew) = h.anew else { return false };
        let of: BTreeSet<ChainId> = log.chains_of(&h.who).into_iter().map(|(chain, _)| chain).collect();
        more.iter().any(|(chain, from, _)| of.contains(chain) && log.stamp_from(chain, *from).is_some_and(|f| f < anew))
    };
    held.iter().filter(has).collect::<Vec<_>>().into_iter()
}

/// The first frame at which somebody was heard again.
fn first_end(held: &[HeldBack]) -> Option<Frame> {
    held.iter().filter_map(|h| h.again?).min()
}

/// The chains of a game.
fn chains(w: &Whose, here: &dyn Here) -> Vec<(ChainId, u64)> {
    let log = here.log();
    let mut all = log.chains_of(&w.who);
    all.retain(|(chain, _)| w.old.is_none_or(|anew| log.stamp_from(chain, 1).is_none_or(|f| f < anew)));
    all
}

impl Group {
    /// Those of it who play on, each with when they left last before that.
    fn of_now(&self) -> impl Iterator<Item = (MemberKey, Option<Frame>)> + '_ {
        self.left.iter().map(|(who, left)| (*who, *left))
    }

    /// The first frame that this one and `other` don't share. What of it this machine doesn't know any more by itself the others say, who lack it.
    fn apart(&self, other: &Group, log: &dyn HoldsBack) -> Option<Frame> {
        [self.first(other, log), other.first(self, log)].into_iter().flatten().min().map(|(f, _)| f)
    }

    /// The first action in it that isn't in `other`, and whose it is.
    fn first(&self, other: &Group, log: &dyn HoldsBack) -> Option<(Frame, MemberKey)> {
        let of = |(c, from, _): (ChainId, u64, u64)| {
            Some((log.stamp_from(&c, from)?, self.authors.get(&c).copied().unwrap_or(NOBODY_S.1)))
        };
        let more = self.acts.without(&other.acts);
        let said = other.holds.iter().flat_map(|b| self.holds.iter().filter_map(|a| b.lacks(a)));
        more.runs().filter_map(of).chain(said).min()
    }

    /// The first action that the two don't share, whose it is, and which of them has it, this one or `other`.
    fn first_of_both(&self, other: &Group, log: &dyn HoldsBack) -> ((Frame, MemberKey), Side) {
        let of = [(self.first(other, log), Side::A), (other.first(self, log), Side::B)];
        of.into_iter().filter_map(|(f, side)| Some((f?, side))).min().unwrap_or((NOBODY_S, Side::A))
    }

    /// How many did something in it that isn't in `other`, and of two as many the one with the lowest key is the greater. It goes by what both
    /// machines have, and not by whom one of them hears. Somebody of whom only what concerns nobody here is missing still said where they are,
    /// and that goes to everybody.
    fn size(&self, other: &Group) -> (usize, Reverse<MemberKey>) {
        let own = self.acts.without(&other.acts);
        let who: BTreeSet<MemberKey> = own.runs().filter_map(|(c, ..)| self.authors.get(&c)).copied().collect();
        (who.len(), Reverse(who.first().copied().unwrap_or(MemberKey([u8::MAX; 32]))))
    }
}

#[cfg(test)]
mod tests;
