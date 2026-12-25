//! (Regions, step 4; divergence.md 4.5k) The course of a return on one machine: two sides that didn't hear each other for a while do
//! again, and what each did meanwhile goes into one history.
//!
//! **The right history is always everybody's signed actions, from the parting on.** What a history holds of them says [`Acts`]. My own
//! running world is such a history, up to the frame at which I heard somebody of another side again; after that it is a mixture.
//!
//! 1. **Gathering.** Everybody connected is asked what they noted, and what their world holds. Those that hold the same are one side.
//! 2. **Sorting** ([`crate::returned::sort`]): what only the other side did anything in is fetched; what both did is worked out again.
//! 3. **Asking,** only for a game that had ended, and whose player was away for more than a minute: an admin has to have agreed.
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

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_seams::holding::{HeldBack, Holds, HoldsBack, UNASKED_S};
use pe_seams::noted::{HowNew, Made, Noted, made_on_both};
use pe_seams::presence::KnownBefore;
use pe_seams::returning::{Copied, Reached};
use pe_seams::{CellKey, ChainId, EntryRef, Frame, HostTime, MemberKey, ObjectId};

use crate::apart::{ApartAsk, ApartOf};
use crate::returned::{Base, Side, Verdict, sort};

mod acts;
mod starts;
mod together;
mod went;

pub use acts::Acts;
pub use starts::Starts;
use starts::{Began, had_last};
use together::{hang_together, with_scripts};
use went::Words;

/// How long somebody's notes are waited for, and then what they name.
const PATIENCE: Duration = Duration::from_secs(10);
/// How soon somebody who says "not yet" is asked again.
const AGAIN: Duration = Duration::from_secs(1);
/// How long nothing is tried after the small world came to nothing.
const REST: Duration = Duration::from_secs(30);
/// How often others hear that this machine is still working something out.
const ALIVE: Duration = Duration::from_secs(3);
/// After so many times that more had to be worked out, all there is at once: nobody can make it begin anew over and over by naming one more.
const ROUNDS: u32 = 3;
/// How long after a joining went in it may still come to light that something of it reached a place here.
const LATE: Duration = Duration::from_secs(120);
/// How far back late actions go without a small world, in seconds.
const SHORT_S: f64 = 10.0;
/// How much further back than the first action held back is asked, in seconds: somebody else may lack something from before it.
const BEFORE_S: f64 = 5.0;
/// Where none of the histories is a mixture, all goes in as of a frame that everybody finds: in steps of so many seconds.
const STEP_S: f64 = 10.0;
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
    /// Before this frame every side has the same: nobody was apart from here then.
    fn shared_to(&self) -> Frame;
    /// What this machine noted from `from` on.
    fn noted(&self, from: Frame) -> Noted;
    /// Of somebody whose notes nobody gives: all where they were present or linked, by their signed actions. It has to name more than
    /// there was, never less.
    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted;
    fn has(&self, cell: &CellKey) -> bool;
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
    /// The first frame the two don't share.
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
    /// Time stood there on both sides, and what waits there becomes one list.
    pub join: BTreeSet<CellKey>,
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
    /// Whose version stays where they can't be worked out together, the same on every machine.
    pub stays: Side,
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
    /// The real state of places that were used without it ([`Course::place`]).
    pub copies: Vec<Real>,
    /// Edits that were refused for everybody after their frame had settled here with what they did: this machine's own history is worked out
    /// without them ([`pe_seams::returning::Returns::left_by`]).
    pub without: BTreeSet<EntryRef>,
    /// All cells that are worked out by anybody, whoever does, but for those of which one version stays.
    pub disputed: BTreeMap<CellKey, (Frame, Base)>,
    /// It went in already, and something of it reached a place here that this machine heard of only then: all of it is worked out once more, from the
    /// histories as they were before it went in.
    pub anew: bool,
    /// Where things went in it ([`went`]).
    pub reached: Vec<Reached>,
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
            apart,
            as_of,
            take: Take::default(),
            work: BTreeMap::new(),
            right: BTreeMap::new(),
            fetch: BTreeSet::new(),
            join: BTreeSet::new(),
            ours: Vec::new(),
            theirs: Vec::new(),
            agreed: Vec::new(),
            from: Vec::new(),
            ended: None,
            back: false,
            stays: Side::A,
            one_stays: BTreeSet::new(),
            keep: false,
            made: BTreeMap::new(),
            noted: Noticed::default(),
            lay: BTreeMap::new(),
            copies: Vec::new(),
            without: BTreeSet::new(),
            disputed: BTreeMap::new(),
            anew: false,
            reached: Vec::new(),
        }
    }

    /// It is about places that get their real state, or go on without an edit, and joins nobody's history: every action in it is in the log
    /// already.
    pub fn is_for_places(&self) -> bool {
        !self.copies.is_empty() || !self.without.is_empty()
    }

    /// Whether it needs nobody who is held back.
    fn is_alone(&self) -> bool {
        self.is_for_places() || self.anew
    }

    /// These are worked out here too. Whether any of them wasn't yet.
    fn extend<'a>(&mut self, cells: impl IntoIterator<Item = &'a CellKey>) -> bool {
        let mut more = false;
        for c in cells {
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
    /// Joinings in which one of two versions stayed somewhere.
    pub one_stays: u64,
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
}

impl Source {
    fn wanted(from: Frame, now: HostTime) -> Source {
        Source { from, got: Got::Wanted(now), not: BTreeSet::new() }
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
    /// Who gave it.
    by: BTreeSet<MemberKey>,
    /// Nobody gave any notes of it.
    blind: bool,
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
    asking: Vec<Asks>,
    /// Old games that can't be worked out together with what is here.
    cant: BTreeSet<Whose>,
    /// Those with whom it came out open.
    open: BTreeSet<Whose>,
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
    /// The same of the one that is still on its way in: only then it takes the last one's place.
    coming: Option<Box<Sides>>,
    /// Of returns that can't be worked out once more any longer ([`Self::take_over`]).
    over: Vec<Starts>,
    out: Vec<Do>,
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
            asking: Vec::new(),
            cant: BTreeSet::new(),
            open: BTreeSet::new(),
            placed: None,
            words: Words::default(),
            paths: Vec::new(),
            rounds: 0,
            alive: None,
            done: None,
            sides: None,
            looked: None,
            coming: None,
            over: Vec::new(),
            out: Vec::new(),
            last: 0,
            counts: Counts::default(),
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

    /// What was to be put in can't be, and its actions aren't in: everything is looked at again.
    pub fn begin_again(&mut self, now: HostTime) {
        if self.is_placing() {
            self.placed = Some(Did::Gone);
        }
        self.came_to_nothing(Some(now.plus(REST)));
        (self.phase, self.seen) = (Phase::Quiet, None);
        self.counts.again += 1;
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
        let held = here.log().held_back();
        let any = held.iter().any(|h| h.count > 0 || matches!(h.again, Some(Some(_))));
        self.step(now, with, &held, any, here);
        self.say(now, with, any);
        std::mem::take(&mut self.out)
    }

    /// `any`: something is held back that can be joined.
    fn step(&mut self, now: HostTime, with: &[MemberKey], held: &[HeldBack], any: bool, here: &dyn Here) {
        // What is on its way in goes on: with it nothing may be held back any more.
        if !any && !matches!(self.phase, Phase::PuttingIn(..)) {
            if !self.job().is_some_and(Job::is_alone) {
                self.out.extend(self.job().map(|j| Do::Drop(j.id)));
                self.phase = Phase::Quiet;
            }
            self.seen = None;
            self.cant.clear();
            self.open.clear();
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
            None if later => Got::Wanted(now.plus(AGAIN)),
            None => {
                s.not.insert(by);
                Got::Wanted(now)
            }
        };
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
                    self.phase = Phase::Resting(now.plus(REST));
                    return;
                }
                let all: BTreeSet<CellKey> = job.work.keys().copied().collect();
                self.one_stays(&mut job, &all, answer);
                self.work_out(job, answer);
            }
            (Did::Open, Phase::Working(job, _)) => {
                self.counts.open += 1;
                self.open.extend(job.theirs);
                self.phase = Phase::Resting(now.plus(REST));
            }
            (Did::Gone, Phase::Working(..)) => {
                self.counts.again += 1;
                self.sources.clear();
                self.seen = None;
            }
            // There may be more to join.
            (Did::Swapped, Phase::PuttingIn(job, answer)) => {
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
            self.words.say(r, groups.iter().filter(|g| !g.reached.is_empty()).cloned().collect());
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

    /// Adds to `job` what others say went to places that are up to this machine. Whether anything did. Places of its own that somebody else works out are
    /// fetched from them.
    fn add_heard(&self, job: &mut Job, here: &dyn Here) -> bool {
        let Some(r) = job.as_of else { return false };
        let mut more = false;
        for g in self.words.of(r).filter_map(|(_, w)| w.went.as_ref()).flatten() {
            let mine = |c: &CellKey| here.works_out(c) && !job.fetch.contains(c);
            if g.reached.iter().chain(&g.disputed).any(mine) {
                if !job.without.is_empty() {
                    // Whoever lacks the place of an edit learns only here where it did something.
                    let from = (job.apart, Base::Common);
                    g.disputed.iter().for_each(|c| _ = job.disputed.entry(*c).or_insert(from));
                }
                more |= job.extend(&g.disputed);
            } else if !job.anew {
                job.fetch.extend(g.reached.iter().filter(|c| here.has(c) && !here.works_out(c)));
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
        if self.add_heard(&mut job, here) {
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
        if !job.as_of.is_some_and(|r| self.words.is_new(r)) {
            return;
        }
        let (job, answer) = (job.clone(), *answer);
        // Where nothing was worked out here, nothing went in, and this machine's history is the one there is.
        let anew = !(job.is_for_places() && job.work.is_empty());
        let mut job = Box::new(Job { anew, take: Take::default(), agreed: Vec::new(), ..*job });
        if self.add_heard(&mut job, here) {
            self.counts.late += 1;
            self.rounds = 0;
            self.work_on(job, answer);
        }
    }

    /// A late word may say that a place should have begun from another state than this machine took ([`Starts`]). Then the last return is worked out
    /// once more, from the histories of before, and goes in as of the same frame. Whether it was so.
    fn begins_otherwise(&mut self, now: HostTime, here: &dyn Here) -> bool {
        let Some(sides) = self.sides.as_mut().filter(|_| self.done.is_some()) else { return false };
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
        [&mut job.fetch, &mut job.join, &mut job.one_stays].into_iter().for_each(BTreeSet::clear);
        job.right.clear();
        job.reached.clear();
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
    fn one_stays(&mut self, job: &mut Job, cells: &BTreeSet<CellKey>, answer: Answer) {
        if cells.is_empty() {
            return;
        }
        self.counts.one_stays += 1;
        let stays = match answer {
            Answer::KeepTheirs => Side::B,
            Answer::KeepOurs => Side::A,
            Answer::Join => job.stays,
        };
        for &cell in cells {
            job.right.insert(cell, stays);
            job.disputed.remove(&cell);
            let here = job.work.remove(&cell).is_some() || job.fetch.contains(&cell);
            match stays {
                Side::A => drop(job.fetch.remove(&cell)),
                Side::B => job.fetch.extend(here.then_some(cell)),
            }
        }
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
        let late = now > g.since.plus(PATIENCE);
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
            if late && s.is_missing() {
                s.got = Got::Blind;
                self.counts.blind += 1;
            }
        }
        let Some(mine) = mine else { return };
        if self.sources.values().any(Source::is_missing) || now < g.next {
            return;
        }
        if self.decide(&mine, g, held, here, now).is_some() {
            return;
        }
        // Something they name isn't here yet. If nobody has it after a while, it is as if they had said nothing.
        let named = g.named.unwrap_or(now);
        let g = Gathering { named: Some(named), next: now.plus(LOOK_AGAIN), ..g };
        self.phase = Phase::Gathering(g);
        if now > named.plus(PATIENCE) {
            self.phase = Phase::Gathering(Gathering { named: None, ..g });
            let (log, present) = (here.log(), here.present());
            for s in self.sources.values_mut() {
                if matches!(&s.got, Got::Here(g) if Acts::of(&g.holds, (Frame(0), present), log).is_none()) {
                    s.got = Got::Blind;
                    self.counts.blind += 1;
                }
            }
        }
    }

    /// Everybody's history up to `r`, by what it holds, mine first. `None` while something in one of them isn't here. `old`: those who say
    /// nothing of it, since theirs was a mixture before anybody parted.
    fn sides(&self, r: Frame, old: &BTreeSet<Whose>, here: &dyn Here) -> Option<Vec<Group>> {
        let log = here.log();
        if !log.all_here(r) {
            return None;
        }
        let span = (here.shared_to(), r);
        let from = self.sources.values().map(|s| s.from).min().unwrap_or(r);
        let me = Whose { old: None, who: self.cfg.me };
        let group = |w: Whose, (acts, authors): (Acts, BTreeMap<ChainId, MemberKey>), noted: Noted| Group {
            acts,
            authors,
            noted,
            who: vec![w],
            by: BTreeSet::new(),
            blind: false,
            ended: None,
            pure: BTreeSet::new(),
            left: BTreeMap::new(),
        };
        let of = |holds: &Holds| -> Option<_> {
            Some((Acts::of(holds, span, log)?, holds.heads.iter().map(|h| (h.chain, h.author)).collect()))
        };
        let mut out = vec![group(me, of(&log.holds_below(r))?, here.noted(from))];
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
            g.noted.with(given.noted.clone());
            if holds.until.is_none() && !holds.stopped {
                g.pure.insert(w.who);
            }
        }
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
        ends.extend(mine.until.map(|f| (f, None)));
        ends.sort_unstable();
        // The first frame at which one of the histories became a mixture. If nobody differs before that who can be joined now, it is older than
        // the parting: that history has nothing to say of it, and the next end counts. If none is left, a frame that others find as well.
        let mut old: BTreeSet<Whose> = BTreeSet::new();
        let mut asks: BTreeMap<Vec<Whose>, Asks> = BTreeMap::new();
        loop {
            let end = ends.first().map(|e| e.0);
            let r0 = end.unwrap_or(g.upto);
            let mut sides = self.sides(r0, &old, here)?;
            let more = sides[1..].iter().filter(|g| !g.acts.is_in(&sides[0].acts));
            let mut others: Vec<Vec<Whose>> = more.map(|g| g.who.clone()).collect();
            self.counts.old_ends += u64::from(end.is_some() && others.is_empty());
            // Those whose games stayed open first: they wait for nobody's word.
            // What came out open the last time is tried after all others.
            others.sort_by_key(|who| (who.iter().any(|w| self.open.contains(w)), who.iter().min().copied()));
            for who in others {
                let find = |sides: &[Group]| sides.iter().position(|g| g.who.iter().any(|w| who.contains(w)));
                let Some(mut at) = find(&sides) else { continue };
                let (mut r, mut answer) = (r0, None);
                let words = old_in(&sides[0], &sides[at], held, log).filter(|h| h.needs_a_word(self.cfg.hz));
                let words: Vec<(Whose, Frame)> =
                    words.filter_map(|h| Some((Whose { old: Some(h.anew?), who: h.who }, h.old?.1.next()))).collect();
                let games: Vec<Whose> = words.iter().map(|(w, _)| *w).collect();
                if let Some(until) = words.iter().map(|(_, until)| *until).max() {
                    let apart = sides[0].apart(&sides[at], log).unwrap_or(r0);
                    let noted = [&sides[0].noted, &sides[at].noted];
                    let sorted = sort(apart, self.cfg.strip, noted);
                    let both = sorted.into_iter().filter(|(_, v)| matches!(v, Verdict::Again { .. }));
                    let both: BTreeSet<CellKey> = both.map(|(c, _)| c).collect();
                    let places = hang_together(&both, noted, self.cfg.strip);
                    // Where a script lies one of the two has to stay, and which one is the admin's to say.
                    let cant =
                        games.iter().any(|w| self.cant.contains(w)) || places.iter().any(|c| with_scripts(c, noted));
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
                        let ask = Asks { theirs: games.clone(), apart, until, cells, places, ours, cant, agreed };
                        asks.insert(games, ask);
                        continue;
                    };
                    answer = Some(a);
                    // There is no frame at which their old game was heard again, and this one is the same for everybody.
                    if said < r || end.is_none() {
                        r = said;
                        sides = self.sides(r, &old, here)?;
                        at = find(&sides)?;
                    }
                }
                // What else waits for a word goes on doing so.
                self.asking.retain(|a| {
                    !asks.contains_key(&a.theirs) && !a.theirs.iter().any(|w| games.contains(w) || who.contains(w))
                });
                self.asking.extend(asks.into_values());
                let theirs = sides.remove(at);
                let ours = sides.swap_remove(0);
                self.plan(r, (answer, games), (ours, theirs), &sides, held, here, now);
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

    /// Joins `ours` and `theirs` as of `r`.
    #[allow(clippy::too_many_arguments)]
    fn plan(
        &mut self,
        r: Frame,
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
            keep,
            made: made_on_both([&ours.noted.guests, &theirs.noted.guests]),
            noted: Noticed(if keep { Arc::new(theirs.noted.clone()) } else { Arc::default() }),
            ..Job::of(apart, Some(r))
        };
        for (x, lay) in ours.noted.lay.iter().chain(&theirs.noted.lay) {
            job.lay.entry(*x).or_default().extend(lay.iter().filter_map(|(_, c)| *c));
        }

        // Both have had every place they were in with its latest state, and their games went on: then all of it goes in as late actions.
        let started = !ours.noted.started.is_empty() || !theirs.noted.started.is_empty();
        let near = here.present().0.saturating_sub(apart.0) <= self.frames(SHORT_S);
        if near && !started && !theirs.blind && theirs.ended.is_none() {
            self.last = self.last.wrapping_add(1);
            (job.id, job.as_of) = (self.last, None);
            self.counts.short += 1;
            self.put_in(Box::new(job), Answer::Join);
            return;
        }

        let away =
            old_in(&ours, &theirs, held, log).filter_map(|h| h.anew).max().map(|anew| anew.0.saturating_sub(apart.0));
        if let Some(long) = away.filter(|long| answer.is_none() && *long > self.frames(UNASKED_S)) {
            self.counts.unasked += 1;
            self.counts.unasked_secs += (long as f64 / self.cfg.hz) as u64;
        }
        let both = self.share_out(&mut job, [&ours, &theirs], done, here);
        let answer = answer.unwrap_or(Answer::Join);
        self.with_one_version(&mut job, both, answer);
        // Whoever only fetches it took no state to begin from.
        if done.is_none() {
            let starts = Starts::of([&ours, &theirs], r, here.steps_before());
            let of = [ours, theirs];
            self.coming = starts.map(|starts| Box::new(Sides { of, starts, trying: None, rests: None }));
        }
        self.rounds = 0;
        self.work_out(Box::new(job), answer);
    }

    /// Where a script lies, or an admin said so, one version stays.
    fn with_one_version(&mut self, job: &mut Job, both: BTreeSet<CellKey>, answer: Answer) {
        let stays = if answer == Answer::Join { std::mem::take(&mut job.one_stays) } else { both };
        self.one_stays(job, &stays, answer);
        job.one_stays = stays;
    }

    /// Says for each place of the two sides who has it right, or that it is to be worked out, and here or fetched. `done`: somebody who has all
    /// of it in already. All that both did something in.
    fn share_out(
        &self,
        job: &mut Job,
        [ours, theirs]: [&Group; 2],
        done: Option<&Group>,
        here: &dyn Here,
    ) -> BTreeSet<CellKey> {
        let apart = job.apart;
        let sorted = sort(apart, self.cfg.strip, [&ours.noted, &theirs.noted]);
        // All that both did something in, whatever of it is here: so every machine finds the same.
        let both: BTreeSet<CellKey> =
            sorted.iter().filter(|(_, v)| matches!(v, Verdict::Again { .. })).map(|(c, _)| *c).collect();
        let sides = [&ours.noted, &theirs.noted];
        for cells in hang_together(&both, sides, self.cfg.strip) {
            if with_scripts(&cells, sides) {
                job.one_stays.extend(cells);
            }
        }
        for (cell, verdict) in sorted {
            let again = match verdict {
                Verdict::Same => None,
                Verdict::Join => {
                    job.join.insert(cell);
                    None
                }
                // Nobody has it, and what they did there is here.
                Verdict::From(Side::B) if theirs.blind => Some((apart, Base::Common)),
                Verdict::From(side) => {
                    job.right.insert(cell, side);
                    if side == Side::B && here.has(&cell) {
                        job.fetch.insert(cell);
                    }
                    None
                }
                // [To do: worked out from the copy they began from. Until then the side with the newer one is right.]
                Verdict::Again { base: base @ (Base::Begun(_) | Base::Empty), .. } => {
                    let side = if let Base::Begun(side) = base { side } else { job.stays };
                    job.right.insert(cell, side);
                    if side == Side::B && here.has(&cell) {
                        job.fetch.insert(cell);
                    }
                    None
                }
                Verdict::Again { from, base } => Some((from, base)),
            };
            let Some(again) = again else { continue };
            job.disputed.insert(cell, again);
            let is_done = done.is_some_and(|g| g.noted.now.contains_key(&cell));
            if !is_done && here.works_out(&cell) {
                job.work.insert(cell, again);
            } else if here.has(&cell) {
                job.fetch.insert(cell);
            }
        }
        both
    }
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

    /// The first frame that this one and `other` don't share.
    fn apart(&self, other: &Group, log: &dyn HoldsBack) -> Option<Frame> {
        let more = |a: &Group, b: &Group| a.acts.without(&b.acts).first(log);
        [more(self, other), more(other, self)].into_iter().flatten().min()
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
