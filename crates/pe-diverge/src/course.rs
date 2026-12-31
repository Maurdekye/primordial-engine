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
//! anybody's hand. **A slow machine holds nobody up:** what somebody noted that isn't here after a minute counts as everything where
//! they were, which costs work and is never wrong.
//!
//! Sans-IO: the driver asks, steps and puts in what [`Do`] says, and tells of it with [`Course::noted`] and [`Course::did`].

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_seams::acting::ActAt;
use pe_seams::holding::{HeldBack, Holds, HoldsBack, UNASKED_S, UNHEARD_S};
use pe_seams::noted::{HowNew, Made, Noted, made_on_both};
use pe_seams::presence::KnownBefore;
use pe_seams::returning::{Copied, GivesNoted, Kept, LATE_S, Reached};
use pe_seams::{CellKey, ChainId, EntryRef, Frame, Hash, HostTime, MemberKey, ObjectId};

use crate::apart::{ApartAsk, ApartOf};
use crate::returned::{Base, Side, Verdict, not_idle, sort};

mod acts;
mod away;
mod starts;
mod together;
mod went;

pub use acts::Acts;
pub use away::Beside;
use away::{Away, Begun, Look, Moment};
pub use starts::Starts;
use starts::{Began, had_last};
use together::{hang_together, of_scripts};
use went::{Rank, Words};

/// How long somebody's word on where things went is waited for, and what their notes name.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long somebody's notes are waited for who is heard, whether they say anything about it or not: their answer goes behind the megabytes of late actions that they send as the line is back. After ten seconds two
/// went on without each other's, and worked out ten thousand places each instead of 76 and 450 (case 45, `l45-946d`, @provenance-eng, @engine-architect). Whoever isn't heard any more holds nobody up.
const HEARD: Duration = Duration::from_secs(60);
/// How long at most while they answer "not yet": they are there, and still step what they had again. Taken for silent, nobody knows where their history ends, so each side
/// joined the two as of a frame of its own, and nothing ever settled again (case 4, @provenance-eng). A busy PC may need more than a minute for that; this is half of the ten minutes after which one of them goes
/// to the others' world, and the other half is left for the return itself (@engine-architect).
const AT_IT: Duration = Duration::from_secs(300);
/// How long after somebody's last "not yet" their next word is waited for, also after [`HEARD`]: a busy PC says nothing for a while as its own return goes in (case 45, @engine-architect).
const SAID_SO: Duration = Duration::from_secs(30);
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
/// So many disputed places aren't left to others by whoever works any out ([`Job::take_the_rest_too`]). In 390 returns of cases 44 to 46, 41 of the 48 that left up to 62 of them were worked out twice or three
/// times for it. How long a small world takes goes by its steps and by what moves, not by how many places it has: in 728 returns a step took 3 to 5 ms at the median, with up to 16 places as with more than 512. It was 64 at first. Then a machine left 117
/// to others and stepped all of it once more, for 15 of these, while two others had to wait for 160 s (case 45, `l45-1157b`), and 10 of the 87 that left between 65 and 256 began anew like that.
const FEW: usize = 256;
/// [`LATE_S`].
const LATE: Duration = Duration::from_secs(LATE_S);
/// For how long after a return a place that is still to come is worked out here once whoever was to give it has gone. All since then is stepped once more for it, beside the game, and nothing settles here until that is through: at
/// twice the speed of the game that takes as long again, and well over that all others would find that nothing settles (@chunks-reviewer, @engine-architect).
const TO_COME: Duration = Duration::from_secs(300);
/// How far back late actions go without a small world, in seconds.
const SHORT_S: f64 = 10.0;
/// How much further back than the first action held back is asked, in seconds: somebody else may lack something from before it.
pub const BEFORE_S: f64 = 5.0;
/// Where none of the histories is a mixture, all goes in as of a frame that everybody finds: in steps of so many seconds.
const STEP_S: f64 = 10.0;
/// How often two sides are tried to be worked out together. After that one version stays, wherever both did something: on the side whose version it is, which
/// everybody else then fetches. Whoever is on the other one gives up only after four times as many: those may be slow (@chunks-reviewer), or each takes the
/// other one's version for the one that stays, since they try as of different frames.
const TRIES: u32 = 3;
/// Stands for an action that there isn't.
const NOBODY_S: (Frame, MemberKey) = (Frame(u64::MAX), MemberKey([u8::MAX; 32]));
/// For how many seconds after somebody went since their return never got in it is looked at whether somebody else has it in their world: no return takes longer to get in.
const OUT_S: f64 = 600.0;
/// How long until it is looked at again whether what a history names is here.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// For the log.
const PLANNED_BESIDE: &str = "a return was planned beside the game";
/// How often a plan is made anew at once since something that it goes by had changed.
const CHANGED: u32 = 3;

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
    /// Up to where this machine's own history is sure: earlier than that if something is stepped again from there on.
    fn sure_to(&self) -> Frame {
        self.present()
    }
    /// Everything before it is settled.
    fn settled(&self) -> Frame;
    /// Before this frame nobody was apart from here: whatever anybody did up to then is in this machine's world. Somebody else may lack some of it, whom
    /// this machine has heard all the time, or who hasn't joined yet what this side has.
    fn shared_to(&self) -> Frame;
    /// What this machine noted from `from` on. `None` while it can't say.
    fn noted(&self, from: Frame) -> Option<Noted>;
    /// The same, to be put together on another thread, as of now.
    fn gives_noted(&self, from: Frame) -> Option<GivesNoted> {
        let noted = self.noted(from)?;
        Some(Box::new(|| Some(noted)))
    }
    /// Of somebody whose notes nobody gives: all where they were present or linked, by their signed actions ([`Noted::passed`], [`Noted::everywhere`]). It has to name more than
    /// there was, never less. What they may have done there it doesn't say ([`Self::did_without_notes`]).
    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted;
    /// Which of `cells` they were in or linked to, each from when on first, by their signed actions: also of somebody who was everywhere, of whom there is no list.
    fn was_in(&self, whose: &Whose, from: Frame, cells: &BTreeSet<CellKey>) -> BTreeMap<CellKey, Frame> {
        let were = self.where_they_were(whose, from);
        let mut out: BTreeMap<CellKey, Frame> = BTreeMap::new();
        let boxes = cells.iter().flat_map(|c| were.boxes.times(c).chain(were.passed.times(c)).map(move |s| (*c, s)));
        for (c, s) in were.present.iter().filter(|(c, _)| cells.contains(c)).copied().chain(boxes) {
            out.entry(c).and_modify(|f| *f = s.from.min(*f)).or_insert(s.from);
        }
        if let Some(first) = were.everywhere.iter().map(|s| s.from).min() {
            cells.iter().for_each(|c| _ = out.entry(*c).and_modify(|f| *f = first.min(*f)).or_insert(first));
        }
        out
    }
    /// The same with where they may have done something, there or elsewhere, for whatever stands for their notes: an edit counts from any distance. For whoever asks only where they were that is too dear.
    fn did_without_notes(&self, whose: &Whose, from: Frame) -> Noted {
        self.where_they_were(whose, from)
    }
    /// From when on `who` is in another world than before, if they ever went over to one: nothing is there with them from before that.
    fn went_over(&self, who: &MemberKey) -> Option<Frame>;
    /// Whether actions of that chain that somebody named ([`Course::take_lacking`]) are still asked for.
    fn still_asks(&self, author: &MemberKey, chain: &ChainId) -> bool {
        let _ = (author, chain);
        false
    }
    /// [`Self::has`], [`Self::works_out`] and [`Self::gave_as_guess`] will be asked of these: whoever answers from afar can have it for all of them at once.
    fn will_ask(&self, cells: &BTreeSet<CellKey>) {
        let _ = cells;
    }
    /// The same of [`Self::had`].
    fn will_ask_had(&self, who: &[MemberKey], cells: &BTreeSet<CellKey>, r: Frame) {
        let _ = (who, cells, r);
    }
    fn has(&self, cell: &CellKey) -> bool;
    /// Whether what somebody else had right of this cell as the last return went in is still to come. What stands there meanwhile doesn't count: that may be an old copy, which is put in after a while so that
    /// settling goes on, and lacks what they did.
    fn is_awaited(&self, cell: &CellKey) -> bool {
        !self.has(cell)
    }
    /// Those of `cells` that were here as of `at` with nothing in them, and have nothing in them by now. It may name fewer than there are.
    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        let _ = (cells, at);
        BTreeSet::new()
    }
    /// At which frame before `r` this player had the cell last, by being there or by a link, as the signed actions of all say. What a player
    /// did who couldn't be heard needn't be in it.
    fn had(&self, who: &MemberKey, cell: &CellKey, r: Frame) -> Option<Frame>;
    /// Of `cells` those that `who` had at the end of `at`, by being there or by a link, each with since when without a break. The signed positions say it, and whoever gets a world gets that with it. So everybody
    /// finds the same, however far back their own record of who was where goes.
    fn came_to(&self, who: &MemberKey, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeMap<CellKey, Frame>;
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
    /// Who of those who are heard says that somebody's part isn't in their world yet (`Stating::lack_a_part`), each with whose.
    fn lack_a_part(&self) -> &[(MemberKey, MemberKey)] {
        &[]
    }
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
    /// Whose version stays where they can't be worked out together: of the side that has the first action the two don't share. The same on every machine that joins them.
    pub stays: Side,
    /// The first action that the two don't share, whose it is, and which side has it: the same on every machine, whatever frame it goes in as of.
    pub first: ((Frame, MemberKey), Side),
    /// Where it stays, since a script lies there or in a cell that hangs together with it: the same on every machine too, whatever of it is
    /// here.
    pub one_stays: BTreeSet<CellKey>,
    /// Where somebody of this machine's side acted since the parting, or something moved, came or went, as when a player shoves it: a script that only counts does none of that.
    pub did: BTreeSet<CellKey>,
    /// Somebody else is still away, or hasn't put in yet what somebody did apart: the kept states and notes from before `as_of` have to become the joined ones too.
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
    /// Places of the other side alone that are worked out here, since all of them who were there went before they gave them ([`Course::takes_over_from_the_gone`]). An old copy of one may have gone in since the
    /// return did: what comes of it here counts, and not that.
    pub from_the_gone: BTreeSet<CellKey>,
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
            did: BTreeSet::new(),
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
            from_the_gone: BTreeSet::new(),
            for_all: BTreeSet::new(),
            others_have: false,
            gave_up: false,
            keeps: BTreeSet::new(),
            follows: BTreeMap::new(),
            anew: false,
            again_here: BTreeSet::new(),
            reached: Vec::new(),
            given: None,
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
        if self.from_the_gone.remove(cell) {
            // It is as it was before: theirs, and still to come.
            self.disputed.remove(cell);
            self.right.insert(*cell, Side::B);
            self.fetch.insert(*cell);
        }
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

    /// If only a few of the disputed places are left to others, they are worked out here too, from the start. Something nearly always goes from the ones into the others, and that turned out only at the end of the small
    /// world: then all of it was stepped once more from the parting, for 20 places among 280, and everybody waited for that (case 45, @provenance-eng, @engine-architect). Few are up to [`FEW`], or fewer than this
    /// machine's own. Of more than that somebody far away has a quarrel of their own there. Whoever works out nothing doesn't begin to for that.
    fn take_the_rest_too(&mut self) {
        let is_left = |c: &&CellKey| self.fetch.contains(*c) && !self.elsewhere.contains(*c);
        let rest: Vec<CellKey> = self.disputed.keys().filter(is_left).copied().collect();
        if !self.work.is_empty() && (rest.len() <= FEW || rest.len() < self.work.len()) {
            self.extend(&rest);
        }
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

/// Actions that `by` names in what their world holds and that aren't here: of one chain, from this place up to `last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lacking {
    pub by: MemberKey,
    pub first: ActAt,
    pub last: u64,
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
    /// Compared only from a later frame on than the parting, since nothing says any more when all from before that was done.
    pub begun_later: u64,
    /// Joinings in which one of two versions stayed somewhere.
    pub one_stays: u64,
    /// The other side was to say where its version stays, and this one waited for that.
    pub left_to_them: u64,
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
    /// The same, since whoever was to give a place had gone before it came.
    pub taken_over: u64,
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
    /// Shared: the course is copied for a plan ([`away`]).
    Here(Arc<Given>),
    /// It doesn't come.
    Blind,
}

/// How much there is of each kind in `n`, and one hash over what it says of its places: two who go by the same notes have the same line.
fn sums(n: &Noted) -> String {
    let nothing = Noted::nothing();
    let mut h = pe_core::commit::Hasher::new("pe.course.now");
    for (c, is) in &n.now {
        h.write(&c.level.to_le_bytes());
        c.c.iter().for_each(|v| _ = h.write(&v.to_le_bytes()));
        h.write(&is.0);
    }
    let some = n.now.values().filter(|is| **is != nothing).count();
    let Hash(hash) = h.finish();
    let guessed: Vec<String> = n.guessed.iter().map(|(what, n)| format!("{what} {n}")).collect();
    let guessed =
        if guessed.is_empty() { String::new() } else { format!(", as nobody gave them: {}", guessed.join(", ")) };
    format!(
        "since {}, up to {}, present {} and {} in {} boxes, happened {}, moving {}, groups {}, scripts {}, searched {}, started {}, lacks {}, {some} of {} places not empty, {:02x}{:02x}{:02x}{:02x}{guessed}",
        n.since.0,
        n.reaches.0,
        n.present.len(),
        n.boxes.count().saturating_add(n.passed.count()),
        n.boxes.len() + n.passed.len(),
        n.happened.len(),
        n.moving.len(),
        n.groups.len(),
        n.scripts.len(),
        n.searched.len(),
        n.started.len(),
        n.lacks.len(),
        n.now.len(),
        hash[0],
        hash[1],
        hash[2],
        hash[3]
    )
}

/// For the log.
fn player(m: &MemberKey) -> String {
    let hex: String = m.0[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("player {hex}")
}

/// All that is later than the end of a game that has ended.
fn after_its_end(h: &Holds) -> Option<(Frame, Frame)> {
    h.until.filter(|_| h.stopped).map(|until| (until, Frame(u64::MAX)))
}

/// For the log: whoever was to give these has gone, and they can't be worked out here either.
fn not_taken_over(cells: &[CellKey], why: &str) -> String {
    format!(
        "{} places whose givers have gone can't be worked out here ({why}), the first {:?}: an older copy goes on there, without what those did",
        cells.len(),
        cells[0]
    )
}

/// What is taken over of those who have gone ([`Course::takes_over_from_the_gone`]).
#[derive(Clone, Debug, Default)]
struct Taking {
    /// Which places were to be, last, and how often that was begun.
    cells: Vec<CellKey>,
    times: u32,
    /// Those that can't be, as the log has it.
    cant: BTreeSet<CellKey>,
}

/// Whether only the other side of `job` had `c`, and it hasn't come here yet.
fn is_to_come(job: &Job, c: &CellKey, here: &dyn Here) -> bool {
    job.right.get(c) == Some(&Side::B) && !job.disputed.contains_key(c) && here.is_awaited(c)
}

/// For the log: whoever has these may still give them, but if they go now an older copy stays there.
fn not_waited_for(cells: &[CellKey], why: &str) -> String {
    format!(
        "{} places that were to come from the other side of a return aren't looked after any longer ({why}), the first {:?}: if whoever has them goes, an older copy stays there, without what they did",
        cells.len(),
        cells[0]
    )
}

/// For the log: what it costs that `w`'s history can't be placed here. All where their player was counts as theirs then, whatever they did there, and what they had right may be worked out once more, or lost.
fn goes_without(w: &Whose, from: Frame, which: &str, here: &dyn Here) -> String {
    let were = here.where_they_were(w, from);
    let cells = were.present.len() as u64 + were.passed.count();
    let first = were.present.iter().map(|(c, _)| *c).chain(were.passed.cells()).take(3);
    let first: Vec<String> = first.map(|c| format!("level {} at {:?}", c.level, c.c)).collect();
    let everywhere = if were.everywhere.is_empty() { "" } else { ", and everywhere for a while" };
    let old = if w.old.is_some() { " (of a game that has ended)" } else { "" };
    format!(
        "a return goes on without the notes of {}{old}, since they name what can't be placed here: {which}. They were in up to {cells} places{everywhere}, and what they may have done something in counts as theirs: {}",
        player(&w.who),
        first.join(", ")
    )
}

#[derive(Clone, Debug)]
struct Source {
    from: Frame,
    /// How far their notes have to reach, if that turned out to be another frame than the one asked for first.
    upto: Option<Frame>,
    got: Got,
    /// They haven't got it.
    not: BTreeSet<MemberKey>,
    /// Since when notes of theirs that reach far enough are waited for: what came ended too early.
    early: Option<HostTime>,
    /// When they last said "not yet".
    not_yet: Option<HostTime>,
    /// How often they said so, for the log.
    later: u32,
}

impl Source {
    fn wanted(from: Frame, now: HostTime) -> Source {
        Source { from, upto: None, got: Got::Wanted(now), not: BTreeSet::new(), early: None, not_yet: None, later: 0 }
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
    /// Of those of it who gave no notes, and of games that have ended: where they were ([`unsaid_too`]).
    unsaid: Vec<Unsaid>,
    /// Nobody gave any notes of it.
    blind: bool,
    /// Something was done in it that nobody noted, since all of their notes begin only after the sides parted ([`Noted::since`]). Not where nobody of it ever
    /// missed anybody: they had every action in time. The first action that the sides don't share, and whose it is.
    late: Option<(Frame, MemberKey)>,
    /// Where it stopped.
    ended: Option<Frame>,
    /// Those of it whose world is no mixture: with all of it in, it is right up to now.
    pure: BTreeSet<MemberKey>,
    /// When each of them left last, as of the time at which it was sorted.
    left: BTreeMap<MemberKey, Option<Frame>>,
}

/// Where somebody was who gave no notes, or whose game has ended.
#[derive(Clone, Debug)]
struct Unsaid {
    who: Whose,
    noted: Noted,
    /// Who of their side has all that they did in their own world.
    by: BTreeSet<Whose>,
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
    /// What others had joined at the last look ([`Self::joined_since`]). More of it is looked at as soon as nothing is under way: it ends no rest and drops nothing (@chunks-reviewer).
    joined: BTreeSet<(MemberKey, Frame)>,
    /// When it is looked again though nothing here has changed. Until then there is nothing to do, so an edit that doesn't count after all can be taken out ([`Self::place`]).
    look_at: Option<HostTime>,
    /// When each was heard again whose actions the job takes in whole.
    again: BTreeMap<MemberKey, Frame>,
    /// Who had gone out already when the job was planned, and since when their old game is one ([`HeldBack::anew`]).
    were_out: BTreeMap<MemberKey, Option<Frame>>,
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
    sides: Option<Arc<Sides>>,
    looked: Option<HostTime>,
    /// When the last return first went in, however often it was worked out once more since.
    went_in: Option<HostTime>,
    /// Those of the last return who were still heard as it was last looked whether they gave all they were to give, and not before when that is done again ([`Self::takes_over_from_the_gone`]).
    givers: (BTreeSet<MemberKey>, Option<HostTime>),
    taking: Taking,
    /// Whether some of the last return is still to come from the other side, and when that is looked at again ([`Self::awaits`]).
    to_come: (bool, Option<HostTime>),
    /// Since when it has stood still ([`Self::stands_still`]).
    still: Option<HostTime>,
    /// The same of the one that is still on its way in: only then it takes the last one's place.
    coming: Option<Arc<Sides>>,
    /// Of returns that can't be worked out once more any longer ([`Self::take_over`]).
    over: Vec<Starts>,
    out: Vec<Do>,
    /// What keeps the next return from being planned, as the last look found it; since when it is so, and how often that was said.
    lacks: RefCell<Cow<'static, str>>,
    waits: Option<(HostTime, u32)>,
    /// From which frame on, and below which, a history couldn't be placed by the log here as the last look compared them.
    fails: Cell<Option<(Frame, Frame)>>,
    /// Only what was done from this frame on is compared: nothing here can say any more when all from before that was done ([`Self::compares_from`]).
    reads_from: Option<Frame>,
    lacking: Vec<Lacking>,
    said: Vec<String>,
    /// What the last small world was to work out, for the console ([`Self::work_on`]).
    worked_out: BTreeSet<CellKey>,
    /// Whose version stays, while they are to say where ([`Self::is_theirs_to_say`]).
    waiting: BTreeSet<MemberKey>,
    last: u32,
    pub counts: Counts,
    /// Where the plan is made beside the game, by what, and the one that is under way.
    beside: Option<(Beside, Duration)>,
    away: Away,
    /// How often in a row a plan was thrown away since something that it goes by had changed meanwhile.
    changed: u32,
}

impl Course {
    pub fn new(cfg: Config) -> Course {
        Course {
            cfg,
            phase: Phase::Quiet,
            seen: None,
            joined: BTreeSet::new(),
            look_at: None,
            again: BTreeMap::new(),
            were_out: BTreeMap::new(),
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
            went_in: None,
            givers: Default::default(),
            taking: Default::default(),
            to_come: Default::default(),
            still: None,
            coming: None,
            over: Vec::new(),
            out: Vec::new(),
            lacks: RefCell::default(),
            waits: None,
            fails: Cell::new(None),
            reads_from: None,
            lacking: Vec::new(),
            said: Vec::new(),
            worked_out: BTreeSet::new(),
            waiting: BTreeSet::new(),
            last: 0,
            counts: Counts::default(),
            beside: None,
            away: Away::default(),
            changed: 0,
        }
    }

    /// From now on returns are planned on a thread of their own ([`away`]). Without this in the tick itself: for tests in simulated time.
    pub fn plans_beside(&mut self, by: Beside) {
        self.beside = Some((by, away::BUDGET));
    }

    /// Lines for the console.
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// What a return can't be planned for as it isn't here, to be asked for: whoever names it first, and then everybody. The same comes again with every look until it is here.
    ///
    /// (Case 46, `l46-1052a`) Somebody crashed, and their last actions had reached only those they were for. Nobody was left to say to the others that these weren't for them, so nobody else knew that there were any
    /// until one who had them named them. Without this nobody gave them, and the return went on without the notes of whoever named them.
    pub fn take_lacking(&mut self) -> Vec<Lacking> {
        std::mem::take(&mut self.lacking)
    }

    /// Those that aren't here of what everybody else names.
    fn are_lacking(&self, log: &dyn HoldsBack) -> Vec<Lacking> {
        let mut out: Vec<Lacking> = Vec::new();
        for s in self.sources.values() {
            let Got::Here(g) = &s.got else { continue };
            for h in &g.holds.heads {
                let ends = g.holds.but.iter().filter(|b| b.chain == h.chain).map(|b| b.to);
                let last = ends.chain([h.seq]).max().expect("one at least");
                let here =
                    log.chains_of(&h.author).into_iter().find(|(c, _)| *c == h.chain).map_or(0, |(_, last)| last);
                if here < last {
                    let first = ActAt { author: h.author, chain: h.chain, seq: here + 1 };
                    out.push(Lacking { by: g.by, first, last });
                }
            }
        }
        out
    }

    /// The next return can't be planned yet: whatever it waits for, that never stays without a word for long (@engine-architect).
    fn isnt_planned(&mut self, now: HostTime) {
        self.isnt_planned_as(now, |c| c.lacks.borrow().clone().into_owned());
    }

    /// The same while notes are missing: whose, and how often they said "not yet". It stayed without a word for 100 s (case 44, l44-757c).
    fn waits_for_notes(&mut self, now: HostTime) {
        self.isnt_planned_as(now, |c| {
            let missing = c.sources.iter().filter(|(_, s)| s.is_missing());
            let all: Vec<String> = missing
                .map(|(w, s)| {
                    let old = if w.old.is_some() { " (of a game that has ended)" } else { "" };
                    format!("{}{old}, who said \"not yet\" {} times", player(&w.who), s.later)
                })
                .collect();
            format!("it waits for the notes of {}", all.join("; "))
        });
    }

    fn isnt_planned_as(&mut self, now: HostTime, why: impl Fn(&Self) -> String) {
        let (since, said) = *self.waits.get_or_insert((now, 0));
        if now >= since.plus(TOLD_EVERY * (said + 1)) {
            self.waits = Some((since, said + 1));
            let secs = TOLD_EVERY.as_secs() * u64::from(said + 1);
            let line = format!("a return hasn't been planned for {secs} s: {}", why(self));
            self.said.push(line);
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

    /// Whether something of the last joining may still come to light: it is kept until then, and so are the histories from before. For some longer if a place of it is still to come: whoever gives it may go before
    /// that ([`Self::takes_over_from_the_gone`]).
    pub fn is_needed(&self, now: HostTime) -> bool {
        self.job().is_some_and(Job::is_alone)
            || self
                .done
                .as_ref()
                .is_some_and(|(.., at)| now < at.plus(LATE) || self.to_come.0 && !self.is_too_late(now))
    }

    /// Whether another return is planned, worked out or about to go in. Not that the last one is looked back at, nor one that is only tried again if something is held back.
    pub fn has_one_ahead(&self) -> bool {
        !matches!(self.phase, Phase::Quiet | Phase::Resting(_)) || !self.waiting.is_empty()
    }

    /// Whether the last return is still looked back at: whether something late says otherwise, or something of it is still to come.
    pub fn looks_back(&self) -> bool {
        self.done.is_some()
    }

    /// Whether whatever hasn't come since the last return isn't looked after any longer ([`TO_COME`]).
    fn is_too_late(&self, now: HostTime) -> bool {
        self.went_in.is_none_or(|at| now >= at.plus(TO_COME))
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

    /// Whether the next one is being planned: others' notes are waited for, or what those name.
    pub fn is_gathering(&self) -> bool {
        matches!(self.phase, Phase::Gathering(_))
    }

    /// Whose version stays, and who are to say where: nothing is done here until they have it in, however long that takes them. Empty if nobody is waited for.
    pub fn waits_for_their_word(&self) -> &BTreeSet<MemberKey> {
        &self.waiting
    }

    /// (For tests) As if those of `who` were to say where their version stays.
    #[doc(hidden)]
    pub fn waiting_for(mut self, who: MemberKey) -> Course {
        self.waiting.insert(who);
        self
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
        let gone: Vec<CellKey> = job.from_the_gone.intersection(&places).copied().collect();
        if !gone.is_empty() {
            self.cant_take_over(gone);
        }
        let Some(job) = self.job() else { return };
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
            self.away.drop_it();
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
            self.waiting.clear();
            if !self.job().is_some_and(Job::is_alone) {
                self.out.extend(self.job().map(|j| Do::Drop(j.id)));
                self.phase = Phase::Quiet;
            }
            (self.seen, self.look_at) = (None, None);
            self.joined.clear();
            self.cant.clear();
            self.open.clear();
            self.tries.clear();
            self.cant_begin.clear();
            self.sources.clear();
            self.asking.clear();
        }
        self.drop_for_those_out(with, held);
        if matches!(self.phase, Phase::Worked(..)) {
            self.once_all_have_said(now, with, held, here);
        }
        if !any {
            self.look_back(now, with, here);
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
        let joined: BTreeSet<_> = self.joined_since(held).into_keys().collect();
        let begins = match &self.phase {
            // A word that is forgotten is no news.
            Phase::Quiet => {
                self.seen.as_ref() != Some(&seen)
                    || self.look_at.is_some_and(|at| now >= at)
                    || !joined.is_subset(&self.joined)
            }
            Phase::Resting(until) => now >= *until || self.seen.as_ref() != Some(&seen),
            _ => false,
        };
        if begins {
            // What an old game noted never changes; everybody else's goes on.
            self.sources.retain(|w, s| w.old.is_some() && matches!(s.got, Got::Here(_)));
            (self.seen, self.look_at, self.joined) = (Some(seen), None, joined);
            (self.own_blind, self.reads_from) = (false, None);
            let step = self.frames(STEP_S).max(1);
            let upto = Frame(here.present().0 / step * step);
            self.phase = Phase::Gathering(Gathering { since: now, named: None, next: now, upto });
            self.counts.gathered += 1;
        }
        if let Phase::Gathering(g) = self.phase {
            if self.away.is_away() {
                self.comes_home(now, with, held, here);
            } else {
                self.gather(now, g, with, held, here);
            }
        } else {
            self.away.drop_it();
        }
        self.look_back(now, with, here);
    }

    /// Somebody it was worked out with has gone, since it never got in ([`HeldBack::out`]): what they did waits for an admin's word now, except for what somebody else has in their world. So it is dropped, and
    /// planned anew with whoever is left. If it went in as it was, this world would have something that whoever had a return with them alone doesn't put in (case 45, `l45-1285h`). What is going in already goes on,
    /// and so does one that is worked out once more after it went in. It ends: nobody goes out twice while one return is planned.
    ///
    /// Nothing here happens as long as nobody was sent out: only their own leaving sets [`HeldBack::out`].
    fn drop_for_those_out(&mut self, with: &[MemberKey], held: &[HeldBack]) {
        if !held.iter().any(|h| h.out) {
            return;
        }
        let is_out = |w: &Whose| w.old.is_none() && held.iter().any(|h| h.who == w.who && h.out && h.again.is_none());
        // Whoever is in again has notes of their new game.
        let gone = |w: &Whose| is_out(w) && !with.contains(&w.who);
        self.sources.retain(|w, _| !gone(w));
        let of = match &self.phase {
            Phase::Working(job, _) | Phase::Worked(job, ..) if !job.anew => job,
            _ => return,
        };
        // Whoever had gone out before it was planned, and is in it as a newcomer, doesn't count, however often the link to them breaks (@chunks-reviewer). Everybody else was meant with the game that has ended,
        // whether they are linked or not.
        let since = |w: &Whose| held.iter().find(|h| h.who == w.who).map(|h| h.anew);
        let (out, left): (Vec<&Whose>, Vec<&Whose>) =
            of.theirs.iter().partition(|w| is_out(w) && since(w) != self.were_out.get(&w.who).copied());
        if out.is_empty() {
            return;
        }
        let names = |of: &[&Whose]| of.iter().map(|w| player(&w.who)).collect::<Vec<_>>().join(", ");
        self.said.push(match left.is_empty() {
            true => format!(
                "a return with {} is dropped: they went on in this world, and what they did apart waits for an admin's word",
                names(&out)
            ),
            false => format!(
                "a return with {} is planned anew without {}: they went on in this world, and what they did apart waits for an admin's word, unless somebody else has it in theirs",
                names(&left),
                names(&out)
            ),
        });
        self.out.push(Do::Drop(of.id));
        (self.phase, self.seen) = (Phase::Quiet, None);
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

    /// Somebody of whom something is held back has gone, or is in again as a newcomer, and others say since then that they came to the end of a return: they may have joined them while they were there, and nobody
    /// here can any more. Which of whom, and when that was heard. Without anybody like that it is none. For whoever was sent out it is looked anyway ([`OUT_S`]).
    fn joined_since(&self, held: &[HeldBack]) -> BTreeMap<(MemberKey, Frame), HostTime> {
        let gone = held.iter().filter(|h| h.count > 0 && !h.out && !matches!(h.again, Some(Some(_))));
        let words = |h: &HeldBack| {
            let who = h.who;
            h.first.into_iter().flat_map(|f| self.words.ended(f)).filter(move |((by, _), _)| *by != who)
        };
        gone.flat_map(words).collect()
    }

    /// The answer to [`Do::Ask`]: what this history holds and what was noted in it, checked and signed by whose it is. `None`: they
    /// haven't got it, or, with `later`, not yet.
    pub fn noted(&mut self, by: MemberKey, what: &ApartOf, got: Option<(Holds, Noted)>, later: bool, now: HostTime) {
        let Some(s) = self.sources.get_mut(&Whose { old: what.old, who: what.of }) else { return };
        if !matches!(s.got, Got::Asked(of) if of == by) || s.from != what.from {
            return;
        }
        s.got = match got {
            Some((holds, noted)) => Got::Here(Arc::new(Given { by, holds, noted })),
            None if later => {
                s.not_yet = Some(now);
                s.later += 1;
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
        // What it was planned by may become another.
        self.away.drop_it();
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
            (Did::Cant, Phase::Working(job, answer)) if self.is_theirs_to_say(&job, answer) => {
                self.waits_for_their_version(*job, now);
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
                let said = self.is_said_to_all(&job, answer);
                if said {
                    job.keeps.extend(all.iter().copied());
                }
                self.one_stays(&mut job, all, if said { Answer::KeepOurs } else { answer });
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
                        let s = Arc::make_mut(s);
                        if let Some(began) = s.trying.take() {
                            s.starts.are_in(began);
                            s.rests = None;
                            self.counts.begun_again += 1;
                        }
                    }
                    _ if job.anew => {}
                    _ => {
                        let was = std::mem::replace(&mut self.sides, self.coming.take());
                        self.over.extend(was.map(|s| Arc::unwrap_or_clone(s).starts));
                    }
                }
                if !job.anew {
                    self.forgets_what_is_to_come();
                    self.went_in = Some(now);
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
        self.worked_out = job.work.keys().copied().collect();
        self.waiting.clear();
        self.out.push(Do::Work(job.clone()));
        self.phase = Phase::Working(job, answer);
    }

    fn put_in(&mut self, job: Box<Job>, answer: Answer) {
        self.waiting.clear();
        self.out.push(Do::PutIn(job.clone()));
        self.phase = Phase::PuttingIn(job, answer);
    }

    /// What came of a place's job.
    fn is_placed(&mut self, did: Did, was: Phase, now: HostTime) {
        if let (Did::Swapped, Phase::PuttingIn(job, answer) | Phase::Worked(job, answer, _)) = (did, was) {
            self.forgets_what_is_to_come();
            self.went_in = Some(now);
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
            self.work_on(job, answer, "something of its own went there");
            return;
        }
        if let Some(r) = job.as_of {
            // What lay in one disputed place all the time everybody knows of, but for those that only this machine takes for disputed. Where it went from one of them into another one nobody knows who doesn't work
            // out both, though both are disputed for them as well: somebody who is only in the second one, or who comes later and fetches the first one from here. For them it would be in neither, and since
            // theirs counts where they are, gone from every world (@api-eng).
            self.words.say(r, went::to_say(&groups, &job.took));
        }
        job.reached = groups;
        self.phase = Phase::Worked(job, answer, now);
    }

    /// More was added to it: from the parting once more. `why` is for the console.
    fn work_on(&mut self, mut job: Box<Job>, answer: Answer, why: &str) {
        self.counts.further += 1;
        let had = std::mem::take(&mut self.worked_out);
        let new: Vec<&CellKey> = job.work.keys().filter(|c| !had.contains(c)).collect();
        let gone = had.iter().filter(|c| !job.work.contains_key(c)).count();
        self.said.push(format!(
            "a return is worked out once more: {why}. {} places more and {gone} fewer than the {} before, the first {:?}",
            new.len(),
            had.len(),
            &new[..new.len().min(5)]
        ));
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
        for g in groups {
            let mine = |c: &CellKey| !job.fetch.contains(c) && (here.works_out(c) || job.work.contains_key(c));
            if g.reached.iter().chain(&g.disputed).any(mine) {
                let (about, apart) = (job.ours.iter().chain(&job.theirs), job.parted);
                let is_new = |c: &&CellKey| !job.disputed.contains_key(*c) && !job.one_stays.contains(*c);
                let mut new: Vec<CellKey> = g.disputed.iter().filter(is_new).copied().collect();
                // Whoever lacks the place of an edit learns only here where it did something.
                if job.without.is_empty() && !new.is_empty() {
                    let named: BTreeSet<CellKey> = new.iter().copied().collect();
                    let were: BTreeSet<CellKey> =
                        about.clone().flat_map(|w| here.was_in(w, apart, &named).into_keys()).collect();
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
        let (own, said) = (job.take_what_was_reached(here), self.take_in_what_was_said(&mut job, here));
        if own || said {
            let why = match (own, said) {
                (true, false) => "something of its own went to a place that nobody else works out",
                (false, _) => "another player said so",
                _ => "something of its own went to a place that nobody else works out, and another player said so",
            };
            self.work_on(job, answer, why);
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
            let of = held.iter().find(|h| h.who == *m);
            let again = of.and_then(|h| h.again?);
            // Whoever is still in it has all of theirs in their world.
            of.is_some_and(|h| h.out && h.again.is_none()) || again.is_some() && again.as_ref() == self.again.get(m)
        };
        job.take.whole.retain(same);
        self.put_in(job, answer);
    }

    /// Somebody said only after the last joining went in that something of it reached a place here: then it is worked out once more, from the
    /// histories of before, and goes in as of the same frame.
    fn look_back(&mut self, now: HostTime, with: &[MemberKey], here: &dyn Here) {
        if !matches!(self.phase, Phase::Quiet | Phase::Resting(_)) {
            return;
        }
        let awaits = self.awaits(now, here);
        let is_late = self.done.as_ref().is_some_and(|(.., at)| now >= at.plus(LATE));
        if is_late && (!awaits || self.is_too_late(now)) {
            if let Some(places) = awaits.then(|| self.still_to_come(here)) {
                self.said.push(not_waited_for(&places, "it has been too long since the return"));
            }
            self.done = None;
        }
        if self.done.is_none() || is_late {
            self.are_over();
        }
        if is_late {
            // No word counts any more. Only whoever goes now still leaves something undone.
            self.takes_over_from_the_gone(now, with, here);
            return;
        }
        if self.begins_otherwise(now, here) || self.takes_over_from_the_gone(now, with, here) {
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
            self.work_on(job, answer, "another player said so only after it was in");
        }
    }

    /// A late word may say that a place should have begun from another state than this machine took ([`Starts`]). Then the last return is worked out
    /// once more, from the histories of before, and goes in as of the same frame. Whether it was so.
    fn begins_otherwise(&mut self, now: HostTime, here: &dyn Here) -> bool {
        // Where one version stays since it couldn't be worked out, that one does whatever it began from.
        let stays =
            |(job, ..): &(Box<Job>, Answer, HostTime)| job.gave_up || !job.keeps.is_empty() || !job.follows.is_empty();
        let may = self.done.as_ref().is_some_and(|d| !stays(d));
        let Some(sides) = self.sides.as_mut().filter(|_| may).map(Arc::make_mut) else { return false };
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
        if self.is_said_to_all(&job, answer) {
            // Nobody has said that a version stays anywhere, so none does now: a script that turns up leaves all as it went in.
            job.one_stays.clear();
        }
        self.with_one_version(&mut job, both, answer);
        self.rounds = 0;
        self.work_out(job, answer);
        true
    }

    /// Whether a place that only the other side had is still on its way since the last return. It is looked at once a second, at the cost of those that were to be fetched.
    fn awaits(&mut self, now: HostTime, here: &dyn Here) -> bool {
        let Some((job, ..)) = &self.done else {
            self.to_come = Default::default();
            return false;
        };
        if self.to_come.1.is_none_or(|at| now >= at) {
            let any = self.are_to_come(job, here).next().is_some();
            self.to_come = (any, Some(now.plus(LOOK_AGAIN)));
        }
        self.to_come.0
    }

    fn still_to_come(&self, here: &dyn Here) -> Vec<CellKey> {
        self.done.as_ref().map(|(job, ..)| self.are_to_come(job, here).copied().collect()).unwrap_or_default()
    }

    /// Not those that can't be had here either way: the log has them already.
    fn are_to_come<'a>(&'a self, job: &'a Job, here: &'a dyn Here) -> impl Iterator<Item = &'a CellKey> {
        job.fetch.iter().filter(move |c| !self.taking.cant.contains(*c) && is_to_come(job, c, here))
    }

    /// Another return is in, or places have got their real state, and with that takes the last one's place: whatever was still to come of that nobody looks after any more.
    fn forgets_what_is_to_come(&mut self) {
        if std::mem::take(&mut self.to_come).0
            && let Some((job, ..)) = &self.done
        {
            let places: Vec<CellKey> =
                job.fetch.iter().filter(|c| job.right.get(*c) == Some(&Side::B)).copied().collect();
            if !places.is_empty() {
                self.said.push(not_waited_for(&places, "another one went in, and some of these were still to come"));
            }
        }
        (self.givers, self.taking) = Default::default();
    }

    /// Whoever was to give a place has gone before it came: all of the other side who were there since the two parted, and nobody else has all of it in. What they did there is here, so the return is worked out once
    /// more with those places, as if nobody of that side had been left from the start. Else an old copy went on as if it were right, without what they did there, for everybody who stayed and without a word (`far_e3`,
    /// @world-model): a crate that somebody had thrown lay where it had been. Whether it was so.
    ///
    /// It costs the places that are to be fetched, once somebody of theirs has gone and once a second from then on. If something is missing, all from the return on is stepped once more beside the game, three times at
    /// most: the longer ago that was, the longer it takes. Whatever it can't have in the end is said in the log.
    fn takes_over_from_the_gone(&mut self, now: HostTime, with: &[MemberKey], here: &dyn Here) -> bool {
        let Some((job, answer, _)) = self.done.as_ref().filter(|_| !self.is_too_late(now)) else { return false };
        // A place that only gets its real state has no other side, and where one version stays that one counts.
        let stays = job.gave_up || !job.keeps.is_empty() || !job.follows.is_empty();
        let Some(r) = job.as_of.filter(|_| !job.fetch.is_empty() && !stays && !job.is_for_places()) else {
            return false;
        };
        let is_heard = |w: &Whose| w.old.is_none() && with.contains(&w.who);
        let heard: BTreeSet<MemberKey> = job.theirs.iter().filter(|w| is_heard(w)).map(|w| w.who).collect();
        // Whoever has it all in gives those too.
        if heard.len() == job.theirs.len() || job.others_have && job.from.iter().any(|m| with.contains(m)) {
            return false;
        }
        if self.givers.0 == heard && self.givers.1.is_some_and(|at| now < at) {
            return false;
        }
        let is_missing = |c: &&CellKey| {
            let had = |w: &&Whose| here.had(&w.who, c, r).is_some_and(|f| f >= job.parted);
            !self.taking.cant.contains(*c) && is_to_come(job, c, here) && {
                let mut were = job.theirs.iter().filter(had).peekable();
                were.peek().is_some() && were.all(|w| !is_heard(w))
            }
        };
        let missing: Vec<CellKey> = job.fetch.iter().filter(is_missing).copied().collect();
        // If nothing comes of it, it isn't tried again at once.
        self.givers = (heard, Some(now.plus(if missing.is_empty() { LOOK_AGAIN } else { REST })));
        if missing.is_empty() {
            return false;
        }
        let mut job = Box::new(Job { anew: true, take: Take::default(), agreed: Vec::new(), ..(**job).clone() });
        let answer = *answer;
        if self.taking.cells != missing {
            (self.taking.cells, self.taking.times) = (missing.clone(), 0);
        }
        self.taking.times += 1;
        // All of it is stepped once more each time, from the return on.
        if self.taking.times > TRIES {
            self.said.push(not_taken_over(&missing, "that came to nothing each time"));
            self.taking.cant.extend(missing);
            return false;
        }
        for c in &missing {
            job.right.remove(c);
            job.disputed.insert(*c, (job.apart, Base::Common));
            job.from_the_gone.insert(*c);
        }
        job.leave_what_cant_begin(missing.iter().copied().collect(), here);
        let more = job.extend(&missing);
        let cant: Vec<CellKey> = missing.iter().filter(|c| !job.work.contains_key(c)).copied().collect();
        if !cant.is_empty() {
            self.cant_take_over(cant);
        }
        if !more {
            return false;
        }
        self.counts.taken_over += 1;
        self.rounds = 0;
        self.work_on(job, answer, "whoever was to give the rest has gone");
        true
    }

    /// These stay what they were, and an old copy of one goes on. They aren't tried again with the next ones ([`Self::takes_over_from_the_gone`]).
    fn cant_take_over(&mut self, cells: Vec<CellKey>) {
        self.said.push(not_taken_over(&cells, "this machine has no state of them to begin with"));
        self.taking.cant.extend(cells);
    }

    /// What was to go in once more didn't. It is tried again, but not before `rests`.
    fn came_to_nothing(&mut self, rests: Option<HostTime>) {
        if let Some(s) = self.sides.as_mut().filter(|s| s.trying.is_some()).map(Arc::make_mut) {
            (s.trying, s.rests) = (None, rests);
        }
    }

    fn are_over(&mut self) {
        self.over.extend(self.sides.take().map(|s| Arc::unwrap_or_clone(s).starts));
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

    /// In these cells, where both did something, only one of the two stays: what an admin said, else that of [`Job::stays`].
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

    /// Whether one version staying in `job` is said to all ([`Kept`]) once it is in: between two whose games go on, if nobody was asked.
    ///
    /// Not every machine takes the same places for disputed: whoever got somebody's notes too late takes all where that player was, and with a script
    /// among them all that hangs together with it. Worked out, it all comes to the same; but with one version left in them each side would give up places that the
    /// other one leaves to it (case 45, l45-818). So only the side whose version stays puts its own in, and says where. The other one waits until that is in, and
    /// then fetches what is disputed from those who have all of it, as after somebody gave up ([`Self::give_up`]).
    fn is_said_to_all(&self, job: &Job, answer: Answer) -> bool {
        answer == Answer::Join
            && job.agreed.is_empty()
            && job.ended.is_none()
            && job.theirs.iter().all(|w| w.old.is_none())
    }

    /// Whether the other side is to say where one version stays in `job`. Not for ever: after enough tries this one gives up as well. And not if somebody has all of it in already: whatever is
    /// still worked out here they lack, and will never say anything of (@chunks-reviewer).
    fn is_theirs_to_say(&self, job: &Job, answer: Answer) -> bool {
        // What is in already goes in once more by the list it went in by.
        !job.anew
            && job.given.is_none()
            && job.stays == Side::B
            && self.is_said_to_all(job, answer)
            && self.tries_with(&job.theirs) < 4 * TRIES
    }

    fn waits_for_their_version(&mut self, job: Job, now: HostTime) {
        self.counts.left_to_them += 1;
        self.waiting = job.theirs.iter().map(|w| w.who).collect();
        let who: Vec<String> = job.theirs.iter().map(|w| player(&w.who)).collect();
        self.said.push(format!(
            "a return waits for {}: their version stays where the two can't be put together, and they say where",
            who.join(", ")
        ));
        self.failed(job.theirs, now);
    }

    /// Asks for what is missing, and goes on once nothing is.
    fn gather(&mut self, now: HostTime, mut g: Gathering, with: &[MemberKey], held: &[HeldBack], here: &dyn Here) {
        let mine = here.log().holds();
        if mine.is_none() {
            // Nobody can be compared with it yet.
            g.since = now;
        }
        // They are compared up to where the first of the histories became a mixture, by all that is known of that so far ([`Self::decide`]). Where that is another frame after all, the next question names it.
        let ends = self.sources.values().filter_map(|s| if let Got::Here(g) = &s.got { Some(&g.holds) } else { None });
        let ends = ends.filter(|h| !h.stopped).chain(mine.as_ref()).filter_map(|h| h.until);
        let upto = ends.chain([g.upto]).min().unwrap_or(g.upto);
        self.phase = Phase::Gathering(g);
        // Each from where they were apart: an old game that waits for an admin for hours makes nobody else's notes longer.
        let before = self.frames(BEFORE_S);
        let from = |old: bool, who: Option<&MemberKey>| {
            let of = held.iter().filter(|h| h.anew.is_some() == old && who.is_none_or(|w| h.who == *w));
            let first = of.filter_map(|h| h.first).min().or_else(|| first_end(held)).unwrap_or(here.present());
            Frame(first.0.saturating_sub(before))
        };
        let there: BTreeSet<MemberKey> = with.iter().copied().filter(|m| *m != self.cfg.me).collect();
        // Whoever has left belongs to it too, by what they did, and isn't asked: their game says nothing any more, or is over.
        let left: BTreeSet<MemberKey> = held.iter().filter(|h| h.left).map(|h| h.who).collect();
        let whose: BTreeSet<Whose> =
            there.union(&left).map(|m| Whose { old: None, who: *m }).chain(old_games(held)).collect();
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
                let own = [&w.who].into_iter().filter(|m| w.old.is_some() || !left.contains(m));
                let to = own.chain(others).find(|m| there.contains(m) && !s.not.contains(m));
                match to {
                    Some(to) if now >= at => {
                        s.got = Got::Asked(*to);
                        let what = ApartOf {
                            of: w.who,
                            old: w.old,
                            from: s.from,
                            ask: ApartAsk::Noted { upto: s.upto.unwrap_or(upto) },
                        };
                        self.out.push(Do::Ask { to: *to, what });
                    }
                    Some(_) => {}
                    None => {
                        s.got = Got::Blind;
                        self.counts.blind += 1;
                        // Taken for places in which something moved are then all in which they were: that can be the whole domain.
                        self.said.push(format!(
                            "a return goes on without the notes of {}{}: nobody who is heard has them",
                            player(&w.who),
                            if w.old.is_some() { " (of a game that has ended)" } else { "" }
                        ));
                    }
                }
            }
            // That theirs end too early may turn out only once somebody else was waited for in vain (@chunks-reviewer).
            let since = s.early.map_or(g.since, |at| at.max(g.since));
            // Whoever says "not yet" isn't silent.
            let until = s.not_yet.map_or(since, |at| at.max(since).plus(SAID_SO));
            let until = until.max(since.plus(HEARD)).min(since.plus(AT_IT));
            if now > until && s.is_missing() {
                s.got = Got::Blind;
                self.counts.blind += 1;
                self.said.push(format!(
                    "a return goes on without the notes of {}, who said \"not yet\" {} times",
                    player(&w.who),
                    s.later
                ));
            }
        }
        let Some(mine) = mine else {
            *self.lacks.borrow_mut() = "it isn't known yet what this side has of everybody's actions".into();
            return self.isnt_planned(now);
        };
        if self.sources.values().any(Source::is_missing) {
            return self.waits_for_notes(now);
        }
        if now < g.next {
            return;
        }
        if let Some((beside, _)) = self.beside {
            let moment = self.moment(&mine, &g, with, held, here);
            // What was said until now stays here.
            let (out, said) = (std::mem::take(&mut self.out), std::mem::take(&mut self.said));
            let over = std::mem::take(&mut self.over);
            let copy = Box::new(self.clone());
            (self.out, self.said, self.over) = (out, said, over);
            self.away.begin(beside, copy, Begun { mine, gathering: g, moment }, held.to_vec(), here, now);
            return;
        }
        let decided = self.decide(&mine, g, held, here, now).is_some();
        self.is_decided(decided, &mine, g, now, here);
    }

    /// The plan that is under way beside the game asks something, or is there.
    fn comes_home(&mut self, now: HostTime, with: &[MemberKey], held: &[HeldBack], here: &dyn Here) {
        let budget = self.beside.map_or(away::BUDGET, |(_, budget)| budget);
        match self.away.look(here, budget, now) {
            Look::None | Look::NotYet => {}
            // The same again would come to the same, so not at once.
            Look::Lost => {
                self.said.push("a return couldn't be planned: that failed, or took more than two minutes".into());
                self.phase = Phase::Resting(now.plus(REST));
            }
            Look::Home { mut course, decided, begun: Begun { mine, gathering, moment }, asked: (questions, ticks) } => {
                if let Some(what) = moment.what_changed(&self.moment_now(&mine, &gathering, with, held, here)) {
                    self.changed += 1;
                    self.said.push(format!("a return is planned anew: {what} has changed since its plan was begun"));
                    if self.changed > CHANGED {
                        self.changed = 0;
                        self.said
                            .push("a return couldn't be planned: what it goes by changed each time meanwhile".into());
                        self.phase = Phase::Resting(now.plus(REST));
                    }
                    return;
                }
                course.changed = 0;
                // What was heard meanwhile, and what is still to be said.
                std::mem::swap(&mut course.words, &mut self.words);
                (course.alive, course.placed) = (self.alive, self.placed);
                let mut said = std::mem::take(&mut self.said);
                said.append(&mut course.said);
                let mut out = std::mem::take(&mut self.out);
                out.append(&mut course.out);
                if decided {
                    said.push(format!("{PLANNED_BESIDE}: {questions} questions in {ticks} ticks"));
                }
                (course.said, course.out) = (said, out);
                let mut over = std::mem::take(&mut self.over);
                over.append(&mut course.over);
                course.over = over;
                *self = *course;
                self.is_decided(decided, &mine, gathering, now, here);
            }
        }
    }

    /// The same once a plan of `mine` is there. `None` for the end where it can't be said now, which is another one too.
    fn moment_now(
        &self,
        mine: &Holds,
        g: &Gathering,
        with: &[MemberKey],
        held: &[HeldBack],
        here: &dyn Here,
    ) -> Moment {
        let until = here.log().holds().map_or((None, false), |h| (h.until, h.stopped));
        Moment { until, ..self.moment(mine, g, with, held, here) }
    }

    fn moment(&self, mine: &Holds, g: &Gathering, with: &[MemberKey], held: &[HeldBack], here: &dyn Here) -> Moment {
        let upto = mine.until.map_or(g.upto, |f| f.min(g.upto));
        let lack = here.lack_a_part().iter().copied().collect();
        let from = self.readable(here.shared_to());
        let acts = Acts::of(&here.log().holds_below(upto), (from, upto), here.log());
        Moment { seen: self.look(with, held, here), lack, until: (mine.until, mine.stopped), acts }
    }

    /// What follows once it was looked whether a return can be planned, by what is here.
    fn is_decided(&mut self, decided: bool, mine: &Holds, g: Gathering, now: HostTime, here: &dyn Here) {
        if decided {
            self.waits = None;
            return;
        }
        self.isnt_planned(now);
        // Something they name isn't here yet. If nobody has it after a while, it is as if they had said nothing.
        let named = g.named.unwrap_or(now);
        let g = Gathering { named: Some(named), next: now.plus(LOOK_AGAIN), ..g };
        self.phase = Phase::Gathering(g);
        self.lacking = self.are_lacking(here.log());
        // While not all is here that was done before that, as everybody's own numbers say, nothing can be planned either way, and what comes in may be what they name. Taken for silent, they would be so
        // for good: their notes were thrown away, and what they had of a friend who joined them meanwhile wasn't taken in (@engine-architect).
        let ends = self.sources.values().filter_map(|s| if let Got::Here(g) = &s.got { g.holds.until } else { None });
        let upto = ends.chain(mine.until).chain([g.upto]).min().unwrap_or(g.upto);
        if !here.log().all_here(upto) {
            self.phase = Phase::Gathering(Gathering { named: None, ..g });
            return;
        }
        // While somebody may still give it, up to as long once more.
        let asks = self.lacking.iter().any(|l| here.still_asks(&l.first.author, &l.first.chain));
        if now > named.plus(PATIENCE) && !(asks && now <= named.plus(2 * PATIENCE)) {
            self.phase = Phase::Gathering(Gathering { named: None, ..g });
            let (log, present) = (here.log(), here.present());
            let from = self.sources.values().map(|s| s.from).min().unwrap_or(present);
            if !self.own_blind && here.noted(from).is_none() {
                self.own_blind = true;
                self.counts.blind += 1;
            }
            for (w, s) in &mut self.sources {
                let Got::Here(g) = &s.got else { continue };
                // Whether a game that has ended did anything after its end is looked at as well ([`Self::sides`]): that has to be known too, or nothing is ever planned (@chunks-reviewer).
                let spans = [Some((Frame(0), present)), after_its_end(&g.holds)];
                if let Some(span) = spans.into_iter().flatten().find(|s| Acts::of(&g.holds, *s, log).is_none()) {
                    let which = Acts::not_here(&g.holds, span, log).unwrap_or_default();
                    self.said.push(goes_without(w, s.from, &which, here));
                    s.got = Got::Blind;
                    self.counts.blind += 1;
                }
            }
            if let Some(span) = self.fails.take() {
                self.compares_from(span, here);
            }
        }
    }

    /// All that is named is here, and still the histories couldn't be compared from `from` on and below `below`: nothing here can say any more when some of it was done, as its stretch isn't on disk. That never
    /// gets better, and it waited for good (case 46: for over an hour). So they are compared from the first frame on from which all of them can be, this machine's own too. What anybody has otherwise from before
    /// that stays for the comparison of what is there now. If one of them can't be placed at all, it counts as given without notes.
    fn compares_from(&mut self, (from, below): (Frame, Frame), here: &dyn Here) {
        let log = here.log();
        let mine = log.holds_below(below);
        let is_known = |h: &Holds, f: Frame| Acts::of(h, (f, below), log).is_some();
        for (w, s) in &mut self.sources {
            if matches!(&s.got, Got::Here(g) if !is_known(&g.holds, below)) {
                self.said.push(goes_without(w, s.from, "what they name isn't here from when it is", here));
                s.got = Got::Blind;
                self.counts.blind += 1;
            }
        }
        let given = self.sources.values().filter_map(|s| if let Got::Here(g) = &s.got { Some(&g.holds) } else { None });
        let all: Vec<&Holds> = given.chain([&mine]).collect();
        let are_known = |f: Frame| all.iter().all(|h| is_known(h, f));
        if are_known(from) || !are_known(below) {
            return;
        }
        let (mut no, mut yes) = (from.0, below.0);
        while yes - no > 1 {
            let mid = no + (yes - no) / 2;
            if are_known(Frame(mid)) { yes = mid } else { no = mid }
        }
        let which = all.iter().find_map(|h| Acts::not_here(h, (Frame(no), below), log)).unwrap_or_default();
        self.said.push(format!(
            "a return compares what was done from step {yes} on, and not from step {}: before that this machine can't say any more when all of it was done: {which}",
            from.0
        ));
        self.reads_from = Some(Frame(yes));
        self.counts.begun_later += 1;
    }

    /// `from`, or the first frame that anything can be compared from, if that is later ([`Self::compares_from`]).
    fn readable(&self, from: Frame) -> Frame {
        from.max(self.reads_from.unwrap_or_default())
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
                (s.got, s.upto) = (Got::Wanted(now.plus(AGAIN)), Some(r));
                s.early.get_or_insert(now);
                behind = true;
            }
        }
        if behind {
            *self.lacks.borrow_mut() =
                "what somebody noted doesn't reach the frame up to which the two are compared".into();
            return None;
        }
        self.sides(r, old, here)
    }

    /// Everybody's history up to `r`, by what it holds, mine first. `None` while something in one of them isn't here. `old`: those who say
    /// nothing of it, since theirs was a mixture before anybody parted.
    fn sides(&self, r: Frame, old: &BTreeSet<Whose>, here: &dyn Here) -> Option<Vec<Group>> {
        let log = here.log();
        // This machine itself may not have come that far yet.
        if here.sure_to() < r {
            *self.lacks.borrow_mut() = "this game hasn't come to the frame up to which the two are compared, or steps something from before that again".into();
            return None;
        }
        if !log.all_here(r) {
            *self.lacks.borrow_mut() =
                "not everything is here that was done before the frame up to which the two are compared".into();
            return None;
        }
        let mine = log.holds_below(r);
        let span = (self.readable(self.shared_by_all(&mine, here)), r);
        self.fails.set(None);
        let from = self.sources.values().map(|s| s.from).min().unwrap_or(r);
        let me = Whose { old: None, who: self.cfg.me };
        let group = |w: Whose, (acts, authors): (Acts, BTreeMap<ChainId, MemberKey>), noted: Noted| Group {
            acts,
            authors,
            since: noted.since,
            began: vec![],
            unsaid: vec![],
            noted,
            who: vec![w],
            holds: vec![],
            by: BTreeSet::new(),
            blind: false,
            late: None,
            ended: None,
            pure: BTreeSet::new(),
            left: BTreeMap::new(),
        };
        let acts_of = |holds: &Holds, span: (Frame, Frame), by: &Whose| -> Option<Acts> {
            let acts = Acts::of(holds, span, log);
            if acts.is_none() {
                // Whose, which and why: three long games stood still for this, for over an hour, and nothing said more (case 46, `l46-1052a`, `l46-1052c`).
                let old = if by.old.is_some() { " (in a game that has ended)" } else { "" };
                let which = Acts::not_here(holds, span, log).unwrap_or_default();
                *self.lacks.borrow_mut() = format!(
                    "an action isn't here that one side names, namely player {}{old}: {which}",
                    player(&by.who)
                )
                .into();
            }
            acts
        };
        let of = |holds: &Holds, by: &Whose| -> Option<_> {
            let acts = acts_of(holds, span, by);
            if acts.is_none() {
                self.fails.set(Some(span));
            }
            Some((acts?, holds.heads.iter().map(|h| (h.chain, h.author)).collect()))
        };
        // Never as if it had done nothing: what it did would be gone.
        let own = match here.noted(from) {
            None if self.own_blind => Noted { since: Noted::NEVER, ..here.did_without_notes(&me, from) },
            noted => {
                *self.lacks.borrow_mut() =
                    "this game can't say for sure yet what its own side did, or it is too much".into();
                noted?
            }
        };
        let own_began = vec![(me, own.since)];
        // What was done later isn't what this is about.
        let below = |h: &Holds| Holds { but: h.but.iter().filter(|b| b.stamp < r).copied().collect(), ..h.clone() };
        let mut out = vec![Group { holds: vec![below(&mine)], began: own_began, ..group(me, of(&mine, &me)?, own) }];
        // What each has in their own world: those of one side may lack what another one of it did last ([`one_side_but_for_the_last`]).
        let mut each: BTreeMap<Whose, Acts> = [(me, out[0].acts.clone())].into();
        // A game that is said to have ended before actions of its own is none.
        let mut old = old.clone();
        for (w, s) in &self.sources {
            let Got::Here(given) = &s.got else { continue };
            // Can that not be said, the game counts as given without notes after a while ([`Self::is_decided`]).
            if let Some(span) = after_its_end(&given.holds)
                && !acts_of(&given.holds, span, w)?.is_empty()
            {
                old.insert(*w);
            }
        }
        for (w, s) in self.sources.iter().filter(|(w, _)| !old.contains(w)) {
            let Got::Here(given) = &s.got else { continue };
            let holds = &given.holds;
            let (acts, authors) = of(holds, w)?;
            each.insert(*w, acts.clone());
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
            if holds.until.is_none() && !holds.stopped {
                g.pure.insert(w.who);
            }
        }
        one_side_but_for_the_last(&mut out, r, self.frames(UNHEARD_S), log);
        // Whoever gave no notes is of the side that has all they did, sooner of another one than of mine.
        for (w, s) in self.sources.iter().filter(|(w, s)| old.contains(w) || matches!(s.got, Got::Blind)) {
            let chains = chains(w, here);
            let theirs = Acts::all_of(chains.iter().copied(), span, log);
            let noted = here.did_without_notes(w, s.from);
            let at = (1..out.len()).chain([0]).find(|at| theirs.is_in(&out[*at].acts));
            match at {
                Some(at) => {
                    let by = out[at].who.iter().filter(|w| each.get(w).is_some_and(|acts| theirs.is_in(acts)));
                    let by = by.copied().collect();
                    out[at].unsaid.push(Unsaid { who: *w, noted, by });
                    out[at].who.push(*w);
                }
                None => {
                    let ended = w.old.and_then(|_| Some(Frame(theirs.last(log)?.0.saturating_add(1))));
                    // It holds at least that. What else is in it, nobody knows.
                    let acts = theirs.with(&out[0].acts);
                    let mut authors = out[0].authors.clone();
                    authors.extend(chains.iter().map(|(chain, _)| (*chain, w.who)));
                    out.push(Group { blind: true, ended, ..group(*w, (acts, authors), noted) });
                }
            }
        }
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
        // Whose world has something in it that waits for a word.
        let mut wait: BTreeSet<MemberKey> = BTreeSet::new();
        loop {
            let end = ends.first().map(|e| e.0);
            let r0 = end.unwrap_or(g.upto);
            let mut sides = self.sides_up_to(r0, &old, here, now)?;
            let more = sides[1..].iter().filter(|g| !g.acts.is_in(&sides[0].acts));
            let new = |g: &Group, parted: Frame| g.who.iter().all(|w| came_since(g, &w.who, parted, here).is_some());
            let mut others: Vec<(bool, Frame, Vec<Whose>)> = more
                .map(|g| (g, sides[0].apart(g, log).unwrap_or(r0)))
                .map(|(g, parted)| (new(g, parted), parted, g.who.clone()))
                .collect();
            self.counts.old_ends += u64::from(end.is_some() && others.is_empty());
            // Those whose games stayed open first: they wait for nobody's word.
            // What came out open the last time is tried after all others. Then whoever parted from this side first: the two who did so longest ago choose each other, so nobody is held up by two
            // others who differ in some last moment only. That one waited until everybody else was through with the time that counts, for three minutes (case 44, @engine-architect).
            // Whoever came only since then holds what both did and noted nothing of it: whoever did it knows more.
            others.sort_by_key(|(new, parted, who)| {
                (who.iter().any(|w| self.open.contains(w)), *new, *parted, who.iter().min().copied())
            });
            for (.., who) in others {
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
                    let filled = filled(&sides, at, r, here);
                    let noted = [&filled[0].noted, &filled[at].noted];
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
                        wait.extend(who.iter().map(|w| w.who));
                        continue;
                    };
                    answer = Some(a);
                    // There is no frame at which their old game was heard again, and this one is the same for everybody.
                    if said < r || end.is_none() {
                        r = said;
                        sides = self.sides_up_to(r, &old, here, now)?;
                        *self.lacks.borrow_mut() =
                            "whoever is to be joined isn't on another side as of the admin's word".into();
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
                let mut sides = filled(&sides, at, r, here);
                let theirs = sides.remove(at);
                let ours = sides.swap_remove(0);
                self.plan((r, given), (answer, games), (ours, theirs), &sides, held, here, now);
                return Some(());
            }
            let Some(e) = end else {
                self.asking = asks.into_values().collect();
                // All of it is in, or waits for a word. What was done only just now is looked at again soon.
                let soon = held.iter().any(|h| h.first.is_some_and(|f| f >= r0));
                // Somebody may have had it going in just as they went: that shows in what they say of their world a moment later. On a slow machine, or at somebody who takes it from that one, it is in only minutes
                // after that, and nothing else tells this machine to look again.
                let since = held.iter().filter(|h| h.out && h.count > 0).filter_map(|h| h.anew).max();
                let since = since.map(|f| here.present().0.saturating_sub(f.0));
                // The same if they joined somebody who crashed since: they say so before it is in.
                let said = self.joined_since(held).into_values().max();
                let said = said.map(|at| self.frames(now.secs_since(at)));
                let since = since.into_iter().chain(said).min();
                if let Some(since) = since.filter(|n| !soon && *n < self.frames(OUT_S)) {
                    let often = if since < self.frames(UNASKED_S) { PATIENCE } else { REST };
                    self.look_at = Some(now.plus(often));
                }
                match soon {
                    true => self.phase = Phase::Resting(now.plus(PATIENCE)),
                    false => self.finds_nothing((r0, mine.until), &wait, held, here, now),
                }
                return Some(());
            };
            old.extend(ends.iter().filter(|(f, _)| *f == e).filter_map(|(_, w)| *w));
            ends.retain(|(f, _)| *f != e);
        }
    }

    /// Up to `r` no side has anything that this one lacks. That's how it is once a return is in, until a statement fits. But if something is held back all the same of somebody who is heard, nothing would ever settle
    /// with them any more, and nobody would look again (case 45, @engine-architect). They have it in their world, as they did it, so it goes in as late actions if it is recent. Else it is looked
    /// at again after a while, and the way out goes by the clock. That is no try: nobody worked anything out, and after some of those one version stays wherever both did something (@chunks-reviewer).
    ///
    /// `end`: that of this side's own history. `wait`: in whose world there is something that waits for an admin's word, so that nothing of theirs goes in before that. Nobody else is held up by it
    /// (@light-bounce).
    fn finds_nothing(
        &mut self,
        (r, end): (Frame, Option<Frame>),
        wait: &BTreeSet<MemberKey>,
        held: &[HeldBack],
        here: &dyn Here,
        now: HostTime,
    ) {
        self.phase = Phase::Quiet;
        let heard = |h: &&HeldBack| h.anew.is_none() && matches!(h.again, Some(Some(_)));
        let heard: Vec<&HeldBack> = held.iter().filter(heard).collect();
        if heard.is_empty() {
            return;
        }
        let frame = |f: Option<Frame>| f.map_or("none".to_string(), |f| f.0.to_string());
        let of = |h: &&HeldBack| {
            let again = frame(h.again.flatten());
            format!("{} heard since {again}, {} actions held back from {} on", player(&h.who), h.count, frame(h.first))
        };
        let said = |(w, s): (&Whose, &Source)| match &s.got {
            Got::Here(g) => format!("{} up to {}", player(&w.who), frame(g.holds.until)),
            _ => format!("{} without notes", player(&w.who)),
        };
        self.said.push(format!(
            "a return finds nothing to put in up to step {}, though not everybody is one yet: {}; each side's end: this one's {}, {}",
            r.0,
            heard.iter().map(of).collect::<Vec<_>>().join("; "),
            frame(end),
            self.sources.iter().map(said).collect::<Vec<_>>().join(", ")
        ));
        let left = heard.iter().filter(|h| !wait.contains(&h.who));
        let left: Vec<(MemberKey, Frame)> = left.filter_map(|h| Some((h.who, h.first?))).collect();
        let Some(first) = left.iter().map(|(_, f)| *f).min() else { return };
        if here.present().0.saturating_sub(first.0) > self.frames(SHORT_S) {
            self.sources.clear();
            self.phase = Phase::Resting(now.plus(REST));
            return;
        }
        let theirs: Vec<Whose> = left.iter().map(|(who, _)| Whose { old: None, who: *who }).collect();
        self.last = self.last.wrapping_add(1);
        self.counts.short += 1;
        let take = Take { whole: left.iter().map(|(who, _)| *who).collect(), runs: Vec::new() };
        let ours = vec![Whose { old: None, who: self.cfg.me }];
        let job = Job { id: self.last, take, ours, theirs, ..Job::of(first, None) };
        self.put_in(Box::new(job), Answer::Join);
    }

    /// Whether all that would go in of this old game with the side at `at` is what somebody else had in their world all along, whose own game stayed
    /// open: they were cut off together, and nobody waits for an admin because somebody else crashed (@engine-architect). It is somebody of whom
    /// something is held back here since the old game's actions are, or a few seconds later: whoever was heard here meanwhile can't have had them.
    /// What the old game did after they had lost it too isn't in their history, and waits for a word by itself.
    ///
    /// Of somebody who went since their return never got in ([`HeldBack::out`]) it is anybody else who has all of it in their world: where it was going in just as they went it went in to the end, and nobody can be left without it.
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
        let has = |w: &&Whose| w.old.is_none() && w.who != game.who && self.sources.get(w).is_some_and(Source::is_here);
        if game.out && !more.is_empty() {
            return sides[at].who.iter().any(|w| has(&w));
        }
        // They have joined them before that game ended, as they say, and nobody can take it out of their world any more. What an admin said and has settled counts all the same.
        let joined = |w: &&Whose| self.words.ended(first).any(|((by, _), _)| by == w.who);
        let word = game.anew.and_then(|anew| here.agreed(&Whose { old: Some(anew), who: game.who }));
        let said = word.is_some_and(|(_, at)| at < here.settled());
        if !said && !more.is_empty() && sides[at].who.iter().filter(has).any(|w| joined(&w)) {
            return true;
        }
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

    /// Who of `g`, which holds all that `sides` did since they parted at `parted`, has it in their world and can give it.
    ///
    /// (`l45-1221d`, @world-chunks, @engine-architect) Not somebody who came only after that, unless they have said that they put the two together. They began with the world of one side and hold the other one's actions as
    /// well, as those come to everybody, but nothing of what came of them: what was done before their start can't go in there. If they had begun to note since, for whatever reason, all was fetched from them,
    /// and nobody worked anything out. It goes by the log and by the ends of everybody's parts ([`came_since`]), so all who plan find the same. And nobody who says themselves that they lack the part of somebody of the two.
    ///
    /// Somebody who got their start from a world in which both are has all of it too, and isn't asked either: that costs only that it is worked out.
    fn givers(&self, g: &Group, parted: Frame, sides: [&Group; 2], here: &dyn Here) -> BTreeSet<MemberKey> {
        // Only what they said of the world that they are in now: a word stays when somebody leaves and comes in again (@chunks-reviewer).
        let said = |m: &MemberKey, since: Frame| {
            let is = |by: &MemberKey| by == m;
            self.words.newest(since, is).is_some() || self.words.newest_kept(since, is).is_some()
        };
        let is_in = |m: &MemberKey| came_since(g, m, parted, here).is_none_or(|since| said(m, since));
        let of_two = |m: &MemberKey| sides.iter().any(|g| g.who.iter().any(|w| w.who == *m));
        let lacks = |m: &MemberKey| here.lack_a_part().iter().any(|(who, whose)| who == m && of_two(whose));
        let by = g.pure.iter().filter(|m| !lacks(m) && is_in(m));
        by.copied().collect()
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
            self.finds_nothing((r, None), &BTreeSet::new(), held, here, now);
            return;
        };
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
            matches!(h.again, Some(Some(_)))
                && Acts::all_of(chains, (self.readable(here.shared_to()), r), log).is_in(&all)
        };
        self.again = held.iter().filter(whole).filter_map(|h| Some((h.who, h.again??))).collect();
        self.were_out = held.iter().filter(|h| h.out).map(|h| (h.who, h.anew)).collect();
        let take = Take { whole: self.again.keys().copied().collect(), runs: all.without(&ours.acts).runs().collect() };
        // Somebody of neither side who still lacks a part may drop out before it is in. They have shared this world only up to before that part, so with them all begins there.
        let lacks = |(m, _): &(MemberKey, MemberKey)| *m != self.cfg.me && !theirs.who.iter().any(|w| w.who == *m);
        let keep = held.iter().any(|h| h.again.is_some() && !self.again.contains_key(&h.who))
            || here.lack_a_part().iter().any(lacks);

        // Somebody who has all of it in already gives it as it is now, and nothing is worked out twice.
        let gives = |g: &&Group| all.is_in(&g.acts).then(|| self.givers(g, apart, [&ours, &theirs], here));
        let done = [&theirs].into_iter().chain(others);
        let done = done.filter_map(|g| Some((g, gives(&g).filter(|by| !by.is_empty())?))).next();
        let from: BTreeSet<MemberKey> = done.as_ref().map(|(_, by)| by.clone()).unwrap_or_default();
        let done = done.map(|(g, _)| g);
        let is_larger = ours.size(&theirs) > theirs.size(&ours);
        // By the actions alone: whoever hears the others only in part, or gets their notes too late, finds the same (@diverge-eng, @engine-architect).
        let first = ours.first_of_both(&theirs, log);
        let rest = theirs.by.difference(&from).copied();
        let mut job = Job {
            take,
            ours: ours.who.clone(),
            theirs: theirs.who.clone(),
            agreed,
            from: from.iter().copied().chain(rest).collect(),
            ended: theirs.ended,
            back: !is_larger,
            stays: first.1,
            first,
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
        if near && !started && !theirs.blind && ours.late.is_none() && theirs.late.is_none() && theirs.ended.is_none() {
            self.last = self.last.wrapping_add(1);
            (job.id, job.as_of) = (self.last, None);
            self.counts.short += 1;
            self.put_in(Box::new(job), Answer::Join);
            return;
        }

        self.counts.begun_late += u64::from(ours.late.is_some() || theirs.late.is_some());
        // Not one that would have needed a word: that came along with somebody who had it all the time.
        let crashed = old_in(&ours, &theirs, held, log).filter(|h| !h.needs_a_word(self.cfg.hz));
        let away = crashed.filter_map(|h| h.anew).max().map(|anew| anew.0.saturating_sub(apart.0));
        if let Some(long) = away.filter(|long| answer.is_none() && *long > self.frames(UNASKED_S)) {
            self.counts.unasked += 1;
            self.counts.unasked_secs += (long as f64 / self.cfg.hz) as u64;
        }
        job.others_have = others.iter().flat_map(|g| &g.began).any(|(_, since)| *since <= job.parted);
        let begun = std::time::Instant::now();
        let mut both = self.share_out(&mut job, [&ours, &theirs], done, here);
        let took = begun.elapsed().as_secs_f64();
        if took > 0.1 {
            self.said.push(format!("the places of both sides were sorted in {took:.2} s"));
        }
        if let Some(done) = done {
            // What is empty there and was here isn't fetched: the notes of whoever put their world together with somebody's begin only then, so all places in which they were count, ten thousand empty ones for
            // each player (case 40; the cure is @chunks-reviewer's).
            let did = idle_but_for(&ours.noted);
            let fetch = job.fetch.iter().filter(|c| !did.contains(c)).copied().collect();
            let empty = self.empty_there(done, &from, r, &fetch, here);
            for c in here.empty_as_of(&empty, r) {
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
        if done.is_some() && answer == Answer::Join {
            // Whoever has all of it gives these like the rest.
            job.one_stays.retain(|c| !done.is_some_and(|g| g.noted.gives(c)));
        }
        self.says_what_it_is_about(&job, [&ours, &theirs], &both, done.is_some());
        if done.is_none() && !job.one_stays.is_empty() && self.is_theirs_to_say(&job, answer) {
            return self.waits_for_their_version(job, now);
        }
        let mut answer_there = answer;
        if !job.one_stays.is_empty() && self.is_said_to_all(&job, answer) {
            // Also where whoever has all the rest in lacks the place: nobody but this side has a version of it then (@chunks-reviewer).
            job.keeps = job.one_stays.iter().copied().filter(|c| here.has(c)).collect();
            answer_there = Answer::KeepOurs;
        }
        let there = if answer == Answer::Join { std::mem::take(&mut job.one_stays) } else { both };
        self.one_stays(&mut job, there, answer_there);
        self.follow(&mut job, here);
        self.give_up(&mut job, done, here);
        if done.is_none() {
            job.take_the_rest_too();
        }
        // Whoever only fetches it took no state to begin from.
        if done.is_none() {
            let starts = Starts::of([&ours, &theirs], r, here.steps_before());
            let of = [ours, theirs];
            self.coming = starts.map(|starts| Arc::new(Sides { of, starts, trying: None, rests: None }));
        }
        self.rounds = 0;
        self.work_out(Box::new(job), answer);
    }

    /// For the console: what the two sides said, each player for themselves, and what of it is disputed. Two machines that take other places for disputed show it here: the same player's
    /// notes are another in the two lines, or they are the same and the fault is in what follows (case 45, @chunks-reviewer).
    fn says_what_it_is_about(&mut self, job: &Job, sides: [&Group; 2], both: &BTreeSet<CellKey>, done: bool) {
        let of = sides.map(|g| {
            let who: Vec<String> = g.who.iter().map(|w| player(&w.who)).collect();
            let mut how = String::from(if g.blind { ", without notes" } else { "" });
            if let Some((f, whose)) = &g.late {
                // By this action everything counts in which somebody of the side ever was.
                how += &format!(", notes that begin later than what {} did in step {}", player(whose), f.0);
            }
            for u in &g.unsaid {
                let old = if u.who.old.is_some() { " (of a game that has ended)" } else { "" };
                let why = if u.by.is_empty() {
                    "had all that they did"
                } else {
                    "who had all of it noted all since they parted"
                };
                how += &format!(", all places of {}{old} count, as nobody {why}", player(&u.who.who));
            }
            format!("{}{how} ({})", who.join(" and "), sums(&g.noted))
        });
        let stays = if job.stays == Side::A { "this" } else { "the other" };
        let scripts = of_scripts([&sides[0].noted, &sides[1].noted]);
        // Only then the groups are of any use.
        let groups = if job.one_stays.is_empty() {
            Vec::new()
        } else {
            hang_together(both, sides.map(|g| &g.noted), self.cfg.strip)
        };
        let with_one = groups.iter().filter(|g| g.iter().any(|c| scripts.contains(c)));
        let sizes: Vec<String> =
            with_one.map(|g| format!("{} with {} of a script", g.len(), g.intersection(&scripts).count())).collect();
        self.said.push(format!(
            "a return of {} with {} from step {}: {} places are disputed, {} of them in groups with a script ({}), {stays} side's version would stay{}",
            of[0],
            of[1],
            job.parted.0,
            both.len(),
            job.one_stays.len(),
            sizes.join(", "),
            if done { ", somebody has all of it already" } else { "" }
        ));
        let one = |(w, s): (&Whose, &Source)| match &s.got {
            Got::Here(g) => Some(format!("{}: {}", player(&w.who), sums(&g.noted))),
            _ => None,
        };
        let each: Vec<String> = self.sources.iter().filter_map(one).collect();
        self.said.push(format!("notes that this return goes by, besides this game's own: {}", each.join("; ")));
    }

    /// The places in which nothing lies on the side of `g`, and nothing happened since before `r`. Each of those whose world is no mixture says so only of the places in which they were as of that frame, by their
    /// signed actions, and nobody who was there says otherwise: whoever wasn't may have an old copy without what somebody of their side has put there (@chunks-reviewer).
    ///
    /// Only of `cells` is that asked.
    fn empty_there(
        &self,
        g: &Group,
        by: &BTreeSet<MemberKey>,
        r: Frame,
        cells: &BTreeSet<CellKey>,
        here: &dyn Here,
    ) -> BTreeSet<CellKey> {
        let nothing = Noted::nothing();
        let (mut empty, mut other): (BTreeSet<CellKey>, BTreeSet<CellKey>) = Default::default();
        for w in g.who.iter().filter(|w| w.old.is_none() && by.contains(&w.who)) {
            let Some(Got::Here(given)) = self.sources.get(w).map(|s| &s.got) else { continue };
            let did = idle_but_for(&given.noted);
            for (c, _) in here.was_in(w, r, cells).into_iter().filter(|(_, from)| *from <= r) {
                let says = given.noted.says(&c);
                // Whoever was everywhere was in all others as well, and says nothing of those.
                if says.is_none() && !given.noted.everywhere.is_empty() {
                    continue;
                }
                let is = given.noted.since <= r && says == Some(nothing) && !did.contains(&c);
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
            let there = here.was_in(w, job.parted, both).into_iter();
            (*w, there.filter(|(_, from)| *from <= r).map(|(c, _)| c).collect())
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
    /// (case 44, 721, @engine-architect). Whoever left and came back counts from then on. Not by when each is first seen there: a record of that begins anew with a world that somebody gives, and to
    /// two machines another one may have come first (@chunks-reviewer). If nobody was there, it is one that everybody finds alike. Whoever this names and for whom nothing there is a guess works it out as ever.
    fn knows_no_less(&self, job: &Job, sides: [&Group; 2], both: &BTreeSet<CellKey>, here: &dyn Here) -> Vec<CellKey> {
        if job.cant_begin.is_disjoint(both) || job.begins_alone() {
            return Vec::new();
        }
        let r = job.as_of.unwrap_or(Frame(u64::MAX));
        let of = |(w, side): (&Whose, Side)| {
            // Up to the parting everybody has the same.
            let mut first = here.came_to(&w.who, both, Frame(job.parted.0.saturating_sub(1)));
            for (c, from) in here.was_in(w, job.parted, both).into_iter().filter(|(_, from)| *from <= r) {
                first.entry(c).and_modify(|f| *f = from.min(*f)).or_insert(from);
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
        here.will_ask(&sorted.keys().copied().collect());
        // All that both did something in, whatever of it is here: so every machine finds the same.
        let both: BTreeSet<CellKey> =
            sorted.iter().filter(|(_, v)| matches!(v, Verdict::Again { .. })).map(|(c, _)| *c).collect();
        let sides = [&ours.noted, &theirs.noted];
        job.say_where_it_ends(sides);
        let since = |s: &pe_seams::noted::Span| s.ends_after(job.parted);
        let acted = ours.noted.acted.iter().filter(|(.., s)| since(s)).map(|(c, ..)| *c);
        let moving = ours.noted.moving.iter().filter(|(_, s)| since(s)).map(|(c, _)| *c);
        let lay = ours.noted.lay.values().flatten().filter(|(at, _)| *at >= job.parted).filter_map(|(_, c)| *c);
        job.did = acted.chain(moving).chain(lay).collect();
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

/// Since when `m` of `g` is in the world that they are in, if that is only after `parted`; `None` if it goes on from before that. Then their notes begin after it, and so does any of their chains, or they went over to
/// another world since. Whoever is let in once more, also after a crash, goes on with a new chain, so it doesn't matter that they had been there before (@engine-architect). So does whoever heard nobody for a while,
/// as soon as they hear somebody again. They were there all along, but they join as of about that same frame, so hardly any word of theirs is from after it, and they give nothing though they may have all of it. That costs only
/// that something is worked out twice, and the other way round a newcomer would give what they never had (@chunks-reviewer). Of a chain whose beginning can't be read here any more it isn't said.
fn came_since(g: &Group, m: &MemberKey, parted: Frame, here: &dyn Here) -> Option<Frame> {
    let log = here.log();
    g.began.iter().find(|(w, since)| w.old.is_none() && w.who == *m && *since > parted)?;
    let chains = log.chains_of(m);
    // Whoever did nothing yet may have come only now.
    let last = Frame(u64::MAX - 1);
    let new = chains.iter().filter(|(c, to)| log.last_place(c, *to, parted) == Some(0));
    let new = new.map(|(c, _)| log.stamp_from(c, 1).unwrap_or(last)).max();
    new.or(chains.is_empty().then_some(last)).max(here.went_over(m).filter(|f| *f > parted))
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
}

/// `sides` with all that nobody noted filled in, for the first one of them and the one at `at` to be joined as of `r`.
fn filled(sides: &[Group], at: usize, r: Frame, here: &dyn Here) -> Vec<Group> {
    let mut out = sides.to_vec();
    unsaid_too(&mut out, at, here.log());
    begun_late(&mut out, at, here);
    how_new(&mut out, r, here);
    out
}

/// Adds where those were who gave no notes, and whose game has ended. Not on one of the two sides that are to be joined, if somebody of it had all that these did in their own world and has noted all since the two
/// sides parted: what came of it is in those notes. Else whoever had crashed and come back shortly before counted with every place there is (case 45, `l45-1047a`; @chunks-reviewer).
fn unsaid_too(groups: &mut [Group], at: usize, log: &dyn HoldsBack) {
    let first = groups[0].apart_by(&groups[at], log).map(|(first, _)| first);
    for (n, g) in groups.iter_mut().enumerate() {
        if let Some(first) = first.filter(|_| n == 0 || n == at) {
            let noted_all = |w: &Whose| g.began.iter().any(|(who, since)| who == w && *since <= first);
            g.unsaid.retain(|u| !u.by.iter().any(noted_all));
        }
        for u in &g.unsaid {
            g.noted.with(u.noted.clone());
        }
    }
}

/// Fills in what nobody noted on the two sides that are to be joined, the first one and the one at `at`. Whoever has put their world together with somebody's since the
/// sides parted has nothing of the time before that, and whoever never missed anybody noted nothing at all. If all of a side are like that, everything
/// counts where they were, and where those were who did something there and aren't here any more: nobody else names it. Whoever only came later did
/// nothing before that. It is from the first frame that these two don't share: what a third side lacks from before that is in both of them. With that one's parting looked at, whoever had been apart from it for two
/// seconds longer had each place gone through in which anybody had ever been, ten thousand of them (case 45). As long as one of them has noted all of it, that has all places in which anybody of the side was.
///
/// From when their own notes begin these name all there was, so of somebody who gave any only the places count in which they were before that. Else whoever lost the others two seconds after they had come
/// in, and then walked for a minute, had each place on their way worked out or fetched, all of them empty (case 44).
///
/// Nor do those count that were empty all the time ([`empty_since`]): whoever only stands somewhere is in ten thousand places.
fn begun_late(groups: &mut [Group], at: usize, here: &dyn Here) {
    let log = here.log();
    let Some((first, whose)) = groups[0].apart_by(&groups[at], log) else { return };
    if [0, at].iter().flat_map(|g| &groups[*g].began).all(|(_, since)| *since <= first) {
        return;
    }
    // From when on each names all there was.
    let began: Vec<(Whose, Frame)> = groups.iter().flat_map(|g| g.began.iter().copied()).collect();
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
    let empty = empty_since(groups, &began, first);
    for g in [0, at] {
        let g = &mut groups[g];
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
        let is_late = of.iter().any(|(_, since)| *since != Noted::NEVER) && !names.is_empty();
        g.late = is_late.then_some((first, whose));
        let own = Noted { boxes: g.noted.boxes.clone(), now: g.noted.now.clone(), ..Noted::default() };
        let own = Noted { unsaid: g.noted.unsaid.clone(), ..own };
        names.into_iter().for_each(|(w, from, until)| {
            let mut there = first_there_before(here.did_without_notes(&w, from), until);
            // What only the others name they may have left something in.
            let counts = |c: &CellKey| own.says(c).is_none() || !empty.has(c);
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
fn empty_since(groups: &[Group], began: &[(Whose, Frame)], first: Frame) -> EmptySince {
    let nothing = Noted::nothing();
    let mut out = EmptySince::default();
    for g in groups {
        let n = &g.noted;
        out.other.extend(idle_but_for(n));
        out.other.extend(n.now.iter().filter(|(_, h)| **h != nothing).map(|(c, _)| *c));
        if began.iter().any(|(w, since)| *since <= first && g.who.contains(w)) {
            let (boxes, unsaid) = (n.boxes.clone(), n.unsaid.clone());
            let now = n.now.iter().filter(|(_, h)| **h == nothing).map(|(c, h)| (*c, *h)).collect();
            out.whole.push(Noted { boxes, unsaid, now, ..Noted::default() });
        }
    }
    out
}

/// [`empty_since`]: asked for one place at a time, as there is no list of all empty ones ([`Noted::boxes`]).
#[derive(Default)]
struct EmptySince {
    /// What is empty by the notes of each side that has all since then.
    whole: Vec<Noted>,
    /// Where anybody says otherwise.
    other: BTreeSet<CellKey>,
}

impl EmptySince {
    fn has(&self, c: &CellKey) -> bool {
        !self.other.contains(c) && self.whole.iter().any(|n| n.says(c).is_some())
    }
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
    n.boxes.retain_before(until);
    n.passed.retain_before(until);
    n.everywhere.retain(|s| s.from < until);
    n.moving.retain(|(_, s)| s.from < until);
    n.happened.retain(|(_, f, _)| *f < until);
    n.changed.retain(|c| c.from < until);
    n.acted.retain(|(_, _, s)| s.from < until);
    n.reads.retain(|(_, _, s)| s.from < until);
    n.counted.retain(|(_, _, f)| *f < until);
    n.aimed.retain(|(_, f, _)| *f < until);
    n.common.retain(|(_, f)| *f < until);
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
        let others: BTreeSet<CellKey> = began.iter().filter(|c| !g.noted.started.contains_key(c)).copied().collect();
        here.will_ask_had(&who.iter().map(|(m, _)| *m).collect::<Vec<_>>(), &others, r);
        for c in &others {
            had_last(&who, c, r, &|who, c, r| here.had(who, c, r)).into_iter().for_each(|f| later(*c, f));
        }
        // Where they were since, for whoever couldn't hear them.
        let present = g.noted.present.iter().filter(|(c, _)| others.contains(c)).copied();
        let (boxes, passed) = (&g.noted.boxes, &g.noted.passed);
        let boxes = others.iter().flat_map(|c| boxes.times(c).chain(passed.times(c)).map(move |s| (*c, s)));
        for (c, s) in present.chain(boxes) {
            later(c, Frame(s.to.map_or(r, |to| to.min(r)).0.saturating_sub(1)));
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
        self.apart_by(other, log).map(|(f, _)| f)
    }

    /// The same, and whose action it is.
    fn apart_by(&self, other: &Group, log: &dyn HoldsBack) -> Option<(Frame, MemberKey)> {
        [self.first(other, log), other.first(self, log)].into_iter().flatten().min()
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
