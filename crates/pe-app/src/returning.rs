//! (Regions, step 4; divergence.md 4.5k) Two sides of the session that didn't hear each other do again. What comes next is
//! `pe_diverge::course`'s to say; here it is done: the others are asked for what they noted and for their history, a small world is
//! stepped on a thread of its own, and what comes of it goes into the running world.
//!
//! - **Everybody answers as well as asks.** What goes out is signed, and says what this machine's world holds.
//! - **While the log is ahead of the world nothing goes out by the log** ([`Returning::is_ahead`]): the other side's actions are in, and
//!   the world with them is still being stepped up to the present. Whoever asks for notes or a history gets "not yet", and nobody
//!   is let in from here.
//! - **Of the other side's history everybody is asked who has some of it.** Each gives only what they were there for, so one of them
//!   alone may lack a time.
//!
//! In a domain that is there whole for everybody none of it runs.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::apart::{MAX_CUBES, signed_bytes};
use pe_diverge::course::{Answer, Config, Here, Starts, Whose};
use pe_diverge::returned::{Base, Side};
use pe_diverge::{
    ApartAsk, ApartEvent, ApartOf, ApartPlayers, Course, Did, Do, Job, Lacking, MAX_COPIES, Offered, Said, Word,
};
use pe_seams::acting::ActAt;
use pe_seams::holding::{HeldBack, Holds, HoldsBack};
use pe_seams::noted::Noted;
use pe_seams::presence::{KnownBefore, Presences, Trail};
use pe_seams::returning::{
    Begins, Cube, Failed, GivesNoted, GivesPast, LeavesOut, LeftOut, Newest, NotThere, OpenWhy, Own, Ran, Returns,
    SideHas, StillOpen, ToWorkOut, Together, Version, WorksOut,
};
use pe_seams::statement::Ends;
use pe_seams::{
    Agreement, CellKey, ChainHead, ChainId, Frame, Hash, HostTime, MemberKey, Replica, Signature, SignedEntry,
};
use pe_world::presence::{Copied, Started};

use crate::home::apart::Gathered;
use crate::their_world::{SOON, Theirs};
use crate::walking::{Awaited, Guessed, Join, OnceMore, Step, Walking, has_since};

mod alike;
pub mod card;
mod copies;
mod giving;
mod missing;
mod offers;
mod own_kept;
pub mod told;

/// How far beyond its box something may count for what moves there, m: a touch, and twice the farthest that anything moves in a frame.
const STRIP: f64 = pe_replica::replica::telling::STRIP;
/// How many frames the small world steps before it looks whether anybody wants something of it.
const CHUNK: u64 = 32;
/// The same where it has no thread of its own, in each tick.
const CHUNK_INLINE: u64 = 256;
/// How soon somebody who says "not yet" is asked again for a history, and how long that goes on.
const AGAIN: Duration = Duration::from_secs(1);
const WITHIN: Duration = crate::clocks::WHOLE;
/// How long somebody who isn't heard any more still counts as heard for a history of theirs, and for whether a return gets on: a link may be quiet for a moment, and in games it was for 5 to 20 s
/// (@chunks-reviewer).
const LATELY: Duration = Duration::from_secs(30);
/// Of whom nothing has been heard on any path for so long doesn't count as linked for a return, though the link is up: their game hangs and only its network part goes on, or it has crashed a moment ago. Else a
/// return waited for their notes and then ten minutes for their history ([`WITHIN`]), and may be the only thing that says that they were sent out meanwhile (`4590f58f7`, @provenance-eng, @step4-scripts). Whoever
/// is slow or busy with a return of their own is heard all the while.
const HANGS: Duration = Duration::from_secs(60);
/// How long somebody whose part of the world has ended is still asked for their history: they answer until the world that they go to is there beside theirs.
const LEAVES: Duration = Duration::from_secs(10);
/// After how long a return that is still under way is told of.
const LONG: Duration = Duration::from_secs(30);
/// How long words are counted that come too late to put a return right by them.
const COUNTED: Duration = Duration::from_secs(480);

/// `beside`: what is planned is planned on a thread of its own. Not in simulated time.
fn new_course(cfg: Config, beside: bool) -> Course {
    let mut course = Course::new(cfg);
    if beside {
        course.plans_beside(|plan| {
            // At the game's own priority: it is short, everybody waits for it, and with every core busy it would hardly ever run otherwise. If it doesn't start, the course finds that nobody answers.
            drop(std::thread::Builder::new().name("return".into()).spawn(plan));
        });
    }
    course
}

/// What the small world is told, and what it says.
enum Tell {
    /// A part of a history of one side, and whose it is.
    Give(usize, MemberKey, Bytes),
    Go,
    /// With the places to be fetched, and the things that come with one of them or not at all ([`Job::gone`]).
    Join(Own, BTreeSet<CellKey>, BTreeSet<pe_seams::ObjectId>),
    /// Where that lies which came in from outside.
    Joined,
    /// What lies in these cells.
    Version(Vec<CellKey>),
}

enum Heard {
    At(Frame),
    Lacks {
        places: [BTreeMap<Cube, Frame>; 2],
        things: BTreeSet<pe_seams::ObjectId>,
    },
    /// [`Ran::CantBegin`].
    CantBegin(BTreeSet<CellKey>),
    /// [`Failed::Open`], and for what.
    Open(Vec<StillOpen>),
    /// With the cells that each thing lay in which moved or changed.
    There(Vec<BTreeSet<CellKey>>),
    Together(Together, CameTo),
    Joined(BTreeSet<CellKey>),
    Version(Option<Version>),
    /// What they gave doesn't go with this one, and none of it was taken in.
    Wrong(MemberKey),
    Failed(Failed),
}

/// What came of a small world, beside the world that goes in.
struct CameTo {
    /// The cells that were worked out, a hash for each.
    worked: BTreeMap<CellKey, Hash>,
    /// How many of this player's actions don't count any more.
    lost: usize,
    /// What isn't in it of what somebody changed in a place that both sides had begun ([`WorksOut::dropped`]).
    dropped: Vec<LeftOut>,
    /// [`WorksOut::nobody_had`]
    nobody_had: BTreeSet<CellKey>,
}

/// The small world: it waits, steps on, or is there.
struct Small {
    world: Box<dyn WorksOut>,
    goes: bool,
}

impl Small {
    /// Takes in what it is told. `None`: nothing to say to that.
    fn hear(&mut self, to: Tell) -> Option<Heard> {
        match to {
            Tell::Give(side, who, bytes) => self.world.give(side, Some(&bytes)).err().map(|_| Heard::Wrong(who)),
            Tell::Go => {
                self.goes = true;
                None
            }
            Tell::Joined => Some(Heard::Joined(self.world.joined())),
            Tell::Version(cells) => Some(Heard::Version(self.world.version(&cells))),
            Tell::Join(own, fetch, gone) => Some(match self.world.put_together(own, &fetch, &gone) {
                Ok(t) => {
                    let (worked, lost, dropped) = (self.world.worked(), self.world.lost(), self.world.dropped());
                    Heard::Together(t, CameTo { worked, lost, dropped, nobody_had: self.world.nobody_had() })
                }
                Err(Failed::Open) => self.open(&fetch),
                Err(e) => Heard::Failed(e),
            }),
        }
    }

    /// Every guess that holds it up. Of places that are one by themselves the console says how that came about.
    fn open(&self, fetch: &BTreeSet<CellKey>) -> Heard {
        let open = self.world.what_is_open(fetch);
        for c in open.iter().filter(|o| o.id.is_none()).filter_map(|o| o.lies).take(5) {
            if let Some(by) = self.world.marked(&c) {
                crate::out!("regions: the place of level {} at {:?} became a guess {by}", c.level, c.c);
            }
        }
        Heard::Open(open)
    }

    fn go(&mut self, frames: u64) -> Heard {
        let said = match self.world.run(frames) {
            Ok(Ran::To(f)) => return Heard::At(f),
            Ok(Ran::There) => Heard::There(self.world.went()),
            Ok(Ran::Lacks { places, things }) => Heard::Lacks { places, things },
            Ok(Ran::CantBegin(places)) => Heard::CantBegin(places),
            Err(Failed::Open) => self.open(&BTreeSet::new()),
            Err(e) => Heard::Failed(e),
        };
        self.goes = false;
        if let Some(line) = says_not_there(&self.world.not_there()).filter(|_| !matches!(said, Heard::Lacks { .. })) {
            crate::out!("{line}");
        }
        said
    }
}

/// For how many frames something may be a guess where the plan has a small world work it out: then nothing ends that any more, and it stops there. Somebody's body, or what lies beside them, may come in for
/// certain with a later state, and these are some seconds apart.
const OPEN_FOR: u64 = 600;
/// So often a return stops early since the same parting. Whatever comes after that goes to the end, and counts as one that didn't go in if it doesn't.
const EARLY: u32 = 2;

/// Whether it is about another side, and not only about places, or one that is in already.
fn is_return(job: &Job) -> bool {
    !job.theirs.is_empty() && !job.is_for_places() && !job.anew
}

/// For what guesses a return didn't go in, and from where on it was worked out. As of which frame it was to go in doesn't count, nor with whom: each depends on how far the others are, and may be one or the other
/// from one try to the next (`l45-1050e`).
struct OpenFor {
    apart: Frame,
    of: BTreeSet<(Option<pe_seams::ObjectId>, Option<CellKey>)>,
}

impl OpenFor {
    /// Whether one of them was one the last time too.
    fn is_again(&self, was: &OpenFor) -> bool {
        self.apart == was.apart && !self.of.is_disjoint(&was.of)
    }

    /// Whether there are fewer, and no new ones: then leaving out their places helped.
    fn is_less(&self, was: &OpenFor) -> bool {
        self.of.len() < was.of.len() && self.of.is_subset(&was.of)
    }
}

/// The guesses for which a return doesn't go in, for the log: how many, and the first three, each with where it lies, since when and why.
fn says_open(open: &[StillOpen]) -> String {
    let of = |o: &StillOpen| {
        let what = o.id.map_or("the place itself".into(), |x| format!("thing {:032x}", x.to_u128()));
        let place = o.lies.map_or("nowhere".into(), |c| format!("in the place of level {} at {:?}", c.level, c.c));
        let why = match o.why {
            OpenWhy::Before => "it was one before this began",
            OpenWhy::Meanwhile => "it became one while this was worked out",
            OpenWhy::LiesHere => "others give that place, but here it lies in one that was worked out",
            OpenWhy::NobodyHas => "nobody who was there has it as of then",
        };
        format!(
            "{what}, {place}, since step {}: {why}, and {} places can be left out for it",
            o.since.0,
            o.without.len()
        )
    };
    let first: Vec<String> = open.iter().take(3).map(of).collect();
    format!(
        "regions: a return doesn't go in, since {} things in it are still a guess: {}",
        open.len(),
        first.join("; ")
    )
}

/// What lay in a place that was worked out and not in the same place on a side that had that for certain, though the two hadn't parted yet: how many, and the first five. `None` if there is nothing, as should be.
fn says_not_there(all: &[NotThere]) -> Option<String> {
    let place = |c: &CellKey| format!("the place of level {} at {:?}", c.level, c.c);
    let has = |s: &SideHas| match s {
        SideHas::It => "has it there".into(),
        SideHas::Elsewhere(Some(c)) => format!("has it in {}", place(c)),
        SideHas::Elsewhere(None) => "has it in no place".into(),
        SideHas::NotAtAll => "has that place for certain, without it".into(),
        SideHas::Unsure => "doesn't have that place for certain".to_string(),
    };
    let of = |n: &NotThere| {
        let [ours, theirs] = n.sides.each_ref().map(has);
        let (id, lies) = (n.id.to_u128(), place(&n.lies));
        format!("thing {id:032x} in {lies} at step {}: this player's side {ours}, the other one {theirs}", n.at.0)
    };
    let first: Vec<String> = all.iter().take(5).map(of).collect();
    (!all.is_empty()).then(|| {
        format!(
            "regions: a return: {} things lie in a place where one side didn't have them before the two parted: {}",
            all.len(),
            first.join("; ")
        )
    })
}

/// Where it is stepped.
enum Task {
    Thread(Sender<Tell>, Receiver<Heard>),
    /// In the tick itself, for tests in simulated time.
    Inline(Small, VecDeque<Heard>, u64),
}

impl Task {
    /// `inline`: how many frames are stepped in each tick.
    fn new(world: Box<dyn WorksOut>, inline: Option<u64>) -> Option<Task> {
        let mut small = Small { world, goes: false };
        if let Some(frames) = inline {
            return Some(Task::Inline(small, VecDeque::new(), frames));
        }
        let ((to, told), (says, said)) = (channel::<Tell>(), channel::<Heard>());
        let run = move || {
            crate::world::step_back();
            loop {
                let next = if small.goes {
                    match told.try_recv() {
                        Ok(to) => Some(to),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => return,
                    }
                } else {
                    match told.recv() {
                        Ok(to) => Some(to),
                        Err(_) => return,
                    }
                };
                let say = match next {
                    Some(to) => small.hear(to),
                    None => Some(small.go(CHUNK)),
                };
                if say.is_some_and(|s| says.send(s).is_err()) {
                    return;
                }
            }
        };
        // The small world runs scripts, so its thread has the stack they need, as the simulation's.
        let stack = crate::replay::MIN_STACK.max(crate::net::runner_settings().0.thread_stack());
        std::thread::Builder::new().name("return".into()).stack_size(stack).spawn(run).ok()?;
        Some(Task::Thread(to, said))
    }

    fn tell(&mut self, to: Tell) {
        match self {
            // One that is gone shows when it is listened to.
            Task::Thread(tx, _) => drop(tx.send(to)),
            Task::Inline(small, said, _) => said.extend(small.hear(to)),
        }
    }

    /// What it has said since.
    fn listen(&mut self) -> Vec<Heard> {
        match self {
            Task::Thread(_, rx) => {
                let mut out = Vec::new();
                loop {
                    match rx.try_recv() {
                        Ok(f) => out.push(f),
                        Err(TryRecvError::Empty) => return out,
                        Err(TryRecvError::Disconnected) => {
                            // After its last word, or it panicked.
                            if out.is_empty() {
                                out.push(Heard::Failed(Failed::Refused));
                            }
                            return out;
                        }
                    }
                }
            }
            Task::Inline(small, said, frames) => {
                if small.goes {
                    said.push_back(small.go(*frames));
                }
                said.drain(..).collect()
            }
        }
    }
}

/// A part of a history that is asked for: of each who may have some of it.
struct Need {
    side: usize,
    what: ApartOf,
    /// To be asked from this time on; `None` while the answer is under way.
    next: Option<HostTime>,
    until: HostTime,
}

/// How long a return waited for the others' histories, for the log.
#[derive(Default)]
struct Waited {
    times: u32,
    since: Option<HostTime>,
    all: i64,
    most: i64,
    whom: BTreeSet<MemberKey>,
}

impl Waited {
    fn begins(&mut self, needs: &[Need], now: HostTime) {
        if !needs.is_empty() {
            self.times += 1;
            self.since.get_or_insert(now);
            self.whom.extend(needs.iter().map(|n| n.what.of));
        }
    }

    fn ends(&mut self, now: HostTime) {
        let Some(since) = self.since.take() else { return };
        let long = now.0.saturating_sub(since.0);
        (self.all, self.most) = (self.all.saturating_add(long), self.most.max(long));
    }

    fn says(&self) -> String {
        let secs = |ns: i64| ns as f64 / 1e9;
        let whom: Vec<String> = self.whom.iter().map(|m| crate::leave::player(*m)).collect();
        format!(
            "regions: a return is worked out. It asked {} times for more of the others' histories and waited {:.1} s for them in all, {:.1} s at most: {}",
            self.times,
            secs(self.all),
            secs(self.most),
            whom.join(", ")
        )
    }
}

/// Where a joining is.
enum Stage {
    /// It is to begin as soon as this machine's own history can be had: not while some of it is stepped again.
    Waits,
    /// The small world lacks these, or steps on once there are none.
    Working { task: Task, needs: Vec<Need>, waits: bool },
    /// It is there, and this machine's own world is to be put with it. First the cells that came into it on the way are added to the two
    /// versions that are kept, if there are any: `None` until it is known which.
    There { task: Task, joined: Option<BTreeSet<CellKey>> },
    /// That is being done.
    Joining { task: Task, old: BTreeSet<CellKey> },
    /// The actions are in, and the world with this root is stepped up to the present.
    GoingOn { together: Together, root: Option<Hash>, old: BTreeSet<CellKey>, came: CameTo },
    /// All of it went in as late actions, in this frame.
    Late(Frame),
}

struct Doing {
    job: Job,
    since: HostTime,
    /// How often it was told of, since it takes long.
    told: u32,
    /// How far the small world is.
    at: Frame,
    /// Since when the log is ahead of the world.
    ahead: Option<HostTime>,
    /// Since when this machine's own world is wanted for it and can't be had.
    waits: Option<HostTime>,
    stage: Stage,
}

impl Doing {
    /// Not one that is in already and is worked out once more, nor one for places alone.
    fn is_first(&self) -> bool {
        !self.job.anew && !self.job.is_for_places()
    }

    /// What it is at, for the log.
    fn is_at(&self, replica: &dyn Replica) -> String {
        let short = |m: &MemberKey| m.0[..4].iter().map(|b| format!("{b:02x}")).collect::<String>();
        match &self.stage {
            Stage::Waits => "it waits to be worked out until nothing is stepped again here".to_string(),
            Stage::Working { needs, .. } if !needs.is_empty() => {
                let of: BTreeSet<String> = needs.iter().map(|n| short(&n.what.of)).collect();
                format!("it is worked out up to step {} and waits for {} answers of {of:?}", self.at.0, needs.len())
            }
            Stage::Working { .. } => format!("it is worked out, up to step {} so far", self.at.0),
            Stage::There { .. } => "it is worked out, and waits to be put into this player's world".to_string(),
            Stage::Joining { .. } => "it is being put into this player's world".to_string(),
            Stage::GoingOn { .. } | Stage::Late(_) => {
                let now = replica.rerun_status();
                format!(
                    "it is in, and stepped up to the present: {:?}, lacking from {:?}, lost {:?}, not vouched for from {:?} of {}",
                    now.job,
                    now.lacking_from,
                    now.lost,
                    replica.first_unvouched().map(|f| f.0),
                    replica.frame().0
                )
            }
        }
    }
}

/// How often what happened, for the log and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReturnCounts {
    /// Joinings that went in, and how many of them as late actions.
    pub joined: u64,
    pub late: u64,
    /// Answers given to others, and those of others that were wrong.
    pub given: u64,
    pub wrong: u64,
    /// The bytes of histories that came.
    pub bytes: u64,
    /// Small worlds that came to nothing.
    pub failed: u64,
    /// How often the world with both sides' actions had to be stepped up to the present once more.
    pub again: u64,
    /// How often what came of it was compared with another machine's, and how often some of it was otherwise there.
    pub compared: u64,
    pub unlike: u64,
    /// How often it couldn't be: the other one put it in as of another frame, or was gone before.
    pub uncompared: u64,
    /// How often a late word showed that a place should have begun from another state: then the return was worked out once more and went in, or
    /// it never did, or the word came when nothing from before it was kept any more.
    pub begun_again: u64,
    pub too_late: u64,
    /// Changes in places that both sides had begun, and that aren't in what came of it (divergence.md 4.5k, a known limit).
    pub dropped: u64,
    /// How often it was looked, once everything had settled, whether what this side had before a return is still there, and how many things weren't, then or as it went in.
    pub looked: u64,
    /// How many there were to look for the last time.
    pub looks_for: u64,
    pub missing: u64,
}

/// For tests: what goes wrong with a return on this machine.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Odd {
    /// It never gives its notes.
    pub mute: bool,
    /// It can't put its notes together beside the game until it has begun to note for whoever asks.
    pub notes_late: bool,
    /// It reckons with a place to work out that nobody else ever heard of.
    pub strange: bool,
    /// It does nothing of its own about it before this frame, but answers.
    pub from: Option<Frame>,
    /// Up to this frame something of its own history is always stepped again, so that nothing can be worked out from it.
    pub busy: Option<Frame>,
    /// From the first of these frames until the second it steps something of its own history again, as after somebody's late actions: it says "not yet" to everybody, and does nothing about it itself.
    pub steps: Option<(Frame, Frame)>,
    /// From this frame on it steps again without a pause, and that from this frame on: what was before stays.
    pub steps_after: Option<Frame>,
    /// Whatever is worked out has a script in it, so one version stays there.
    pub scripted: bool,
    /// Its links stay up while nothing comes over them, so it waits for whoever is still away and then plans without their notes.
    pub links_stay: bool,
    /// What it comes to on the way may be otherwise than the others' ([`ReturnCounts::unlike`]): only the end is looked at.
    pub may_differ: bool,
}

#[cfg(test)]
impl Odd {
    fn steps_at(&self, at: Frame) -> bool {
        self.steps.is_some_and(|(from, until)| (from..until).contains(&at))
    }

    fn steps_from(&self, at: Frame) -> Option<Frame> {
        self.steps_at(at).then_some(Frame(0)).or(self.steps_after.filter(|f| *f <= at))
    }
}

/// For how long somebody was told "not yet" until this machine notes what happens here for them ([`Returns::is_asked_since`]). Whoever can say it within that needs none, and most can.
const CANT_SAY: std::time::Duration = std::time::Duration::from_secs(1);
/// Whoever hasn't asked for so long begins from the beginning. Longer than a slow machine takes for each answer: they ask again a second after it.
const ASKS_ANEW: std::time::Duration = std::time::Duration::from_secs(30);
/// Whose notes haven't come by then don't come any more: for the log.
const NOTES_ARE_LOST: std::time::Duration = std::time::Duration::from_secs(1_800);
/// How often it is said why somebody is told "not yet" ([`Returning::says_not_yet`]).
const TOLD_NOT_YET: std::time::Duration = std::time::Duration::from_secs(30);

/// This player's world as it was just before others' actions were taken into it, for their own versions if they go to the others' world after all ([`crate::way_out`]). From there on the running one is of
/// both, and may be minutes behind.
pub struct OwnWorld<T = crate::home::apart::Own> {
    /// Before the first return: what that may have left out is in this alone.
    first: Option<T>,
    /// Before the last one since they parted once more: with what this player did by themselves the second time.
    newest: Option<T>,
    /// Somebody has parted from this player since the last one went in.
    parted: bool,
}

impl<T> Default for OwnWorld<T> {
    fn default() -> Self {
        OwnWorld { first: None, newest: None, parted: false }
    }
}

impl<T: Clone> OwnWorld<T> {
    /// `still`: somebody is still apart from this player after that, so what they do from here on is their own again.
    pub(crate) fn keeps(&mut self, running: impl FnOnce() -> Option<T>, still: bool) {
        if self.first.is_none() {
            self.first = running();
        } else if self.parted {
            self.newest = running();
        }
        self.parted = still;
    }

    pub fn parts(&mut self) {
        self.parted = true;
    }

    /// Nobody goes to the others' world any more for what is over.
    pub fn is_over(&mut self) {
        (self.first, self.newest, self.parted) = (None, None, false);
    }

    /// What is to be saved, the oldest first.
    pub fn versions(&self, running: impl FnOnce() -> Option<T>) -> Vec<T> {
        let Some(first) = &self.first else { return running().into_iter().collect() };
        let newest = if self.parted { running() } else { self.newest.clone() };
        [first.clone()].into_iter().chain(newest).collect()
    }
}

/// Somebody asks for this player's notes and is told "not yet".
struct ToldNotYet {
    /// When that was said in the log last, how often it was told, and for what reason.
    said: Option<HostTime>,
    times: u64,
    why: String,
    /// Since when they have asked without a pause, and when they did last.
    since: HostTime,
    asked: HostTime,
    /// From when on this machine has begun to note for them.
    noted: Option<Frame>,
}

impl ToldNotYet {
    fn anew(now: HostTime) -> ToldNotYet {
        ToldNotYet { said: None, times: 0, why: String::new(), since: now, asked: now, noted: None }
    }

    /// They ask once more, for what happened from `from` on. Whether this machine is to step again from there for that and note it ([`Returns::is_asked_since`]): only once they have been told "not yet" for
    /// long enough, and once for each `from`. The notes may be gone again by the next question, and while they are made the answer is "not yet": else it would step back for every question, and they would
    /// never get one (@chunks-reviewer).
    fn is_to_note(&mut self, from: Frame, now: HostTime) -> bool {
        if now >= self.asked.plus(ASKS_ANEW) {
            (self.since, self.noted) = (now, None);
        }
        self.asked = now;
        let is = now >= self.since.plus(CANT_SAY) && self.noted.is_none_or(|noted| from < noted);
        if is {
            self.noted = Some(from);
        }
        is
    }
}

/// Others' actions are about to go into this player's world. Whether it is to be kept as it is before that: `None` if not. A job for places alone takes in nobody's: then nothing of this player's is held
/// back anywhere, and what is kept would only grow old. `whole`: those of whom all goes in. If so, whether somebody is still apart after it.
fn still_apart(log: &dyn HoldsBack, whole: &[MemberKey]) -> Option<bool> {
    let apart: Vec<MemberKey> = log.held_back().iter().filter(|h| h.again.is_some()).map(|h| h.who).collect();
    (!apart.is_empty()).then(|| apart.iter().any(|k| !whole.contains(k)))
}

/// The log of a world that goes on without somebody.
struct GoesOn {
    common: pe_seams::returning::Common,
    began_with: Holds,
    acts: Gathered,
    out: BTreeSet<MemberKey>,
}

/// Somebody of whom all is in here that they had done.
struct AllIn {
    /// Since when they were a member then.
    since: Option<Frame>,
    /// That they leave was among it, so nothing of that game of theirs comes any more.
    left: bool,
    /// It is written down that they have gone ([`crate::home::kept::has_all_of`]).
    told: bool,
}

/// The stamp of the last action of `who`'s that is here, of those from before `below`.
fn last_of(log: &dyn pe_seams::holding::HoldsBack, who: &MemberKey, below: Option<Frame>) -> Option<Frame> {
    let below = below.unwrap_or(Frame(u64::MAX));
    let of = |(chain, to): (pe_seams::ChainId, u64)| log.stamp_from(&chain, log.last_place(&chain, to, below)?);
    log.chains_of(who).into_iter().filter_map(of).filter(|f| *f < below).max()
}

/// How soon it is asked again for the last state that both sides had, if it couldn't be said.
const COMMON_AGAIN: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Returning {
    own: OwnWorld,
    /// The last state that both sides had, held here from the parting on until all of it is over: a joining or a new beginning lets go of it, and a version that is saved after that couldn't be merged any more.
    /// One for both versions of [`OwnWorld`]: from it on all actions are saved, whichever side they are of.
    common: Option<pe_seams::returning::Common>,
    /// What this world held as of that.
    began_with: Holds,
    /// The session's record, for whoever puts the two together in another game.
    record: Vec<u8>,
    common_next: Option<HostTime>,
    /// It has to be from before this frame, or as of it: this world was stepped otherwise from there on after one was taken, or while one was asked for.
    common_upto: Option<Frame>,
    /// Whose part of the world had ended where when that was looked at last.
    common_ends: Option<Ends>,
    /// This player leaves, and an admin on their side keeps it: nothing of it stays with them ([`Self::leaves`]).
    keeps_none: bool,
    /// All that was done since.
    acts: Gathered,
    /// Whoever was apart since then, and since when they were a member: a later one is another game of theirs.
    went: BTreeMap<MemberKey, Option<Frame>>,
    /// Those of them who aren't missing anything here any more, since a return with all of theirs went in.
    all_in: BTreeMap<MemberKey, AllIn>,
    /// Who was away as [`Self::who_is_apart`] was told last.
    away: BTreeSet<MemberKey>,
    /// This player is an admin, as [`Self::gathers`] was told last.
    admin: bool,
    /// This player came in after the others had parted, so there is no state that both sides had ([`pe_seams::returning::Returns::shares_what_was`]).
    came_after: bool,
    /// The world as it goes on without somebody who went out from it, or never came back, for whoever puts the two together later (`103-saved-to-merge-later.md`, 1 and 2).
    goes_on: Option<GoesOn>,
    /// Those for whom an earlier session of this domain was kept here already: this one is too, from its beginning on.
    goes_on_for: Vec<MemberKey>,
    /// A state is asked for that.
    asked: Option<HostTime>,
    /// What this PC has of this domain that was never put together with the others' world, as its game began.
    unmerged: Vec<(MemberKey, crate::home::kept::Unmerged)>,
    /// They read that their drive is full ([`Self::says_full`]).
    told_full: bool,
    /// Who checks a signature of what was fetched for a log, in a test. `None`: as any.
    by: Option<std::sync::Arc<dyn pe_seams::Verifier>>,
    /// Where that is, and the domain.
    of_domain: Option<(std::path::PathBuf, [u8; 16])>,
    /// Whether whoever this game has a link to has something like that, by what their game says.
    has_left: BTreeMap<MemberKey, bool>,
    /// Who asks for the notes of this player and was told "not yet".
    told_not_yet: BTreeMap<MemberKey, ToldNotYet>,
    course: Option<Course>,
    /// The places that somebody was given as a guess meanwhile.
    guessed: Guessed,
    /// [`Walking::awaited`].
    awaited: Arc<Awaited>,
    /// Who of those who are heard still lacks whose part, and since when only that keeps the states from before the last return.
    lack: Vec<(MemberKey, MemberKey)>,
    lacks_since: Option<HostTime>,
    /// The places that the small world that has just come to nothing can't begin with here.
    cant_begin: BTreeSet<CellKey>,
    /// What [`Failed::Open`] was about, until it is looked at.
    still_open: Vec<StillOpen>,
    /// For what guesses a return didn't go in, and how often in a row it was for the same ones ([`Returning::is_open`]).
    open: Option<(OpenFor, u32)>,
    /// How often a return stopped early for a guess, by the frame at which the two sides parted ([`Returning::stops_early`]).
    early: BTreeMap<Frame, u32>,
    #[cfg(test)]
    pub(crate) odd: Odd,
    /// For tests: how many places each return worked out or fetched.
    #[cfg(test)]
    pub(crate) sizes: Vec<usize>,
    /// For tests: up to this frame it isn't known here what this player had, as if a word of it were still on its way.
    #[cfg(test)]
    pub(crate) unheard: Option<(MemberKey, Frame)>,
    /// Where the places of returns began that can't be worked out once more any longer, for as long as a word that comes too late is counted,
    /// each with until when, and when that is looked at.
    over: Vec<(Starts, HostTime)>,
    over_next: Option<HostTime>,
    doing: Option<Doing>,
    /// How many partings the one that is worked out knows of ([`Returns::shares_up_to`]).
    partings: usize,
    /// Small worlds are stepped in the tick, so many frames at once.
    inline: Option<u64>,
    /// Whoever gave a history that doesn't go with this one isn't asked for more of it until all is over.
    wrong: BTreeSet<MemberKey>,
    /// Nor is whoever gave nothing for all of [`WITHIN`], in this return: with each thing that is lacked after that it would take as long again.
    mute: BTreeSet<MemberKey>,
    /// Those whose histories this return is made of, and from when on each of them is in another world than before, if they ever went over to one: as the return was planned.
    made_of: BTreeMap<MemberKey, BTreeSet<Frame>>,
    /// Those of them whose part has ended and who aren't in another world yet, each with since when that is known here.
    leaving: BTreeMap<MemberKey, HostTime>,
    /// Who has gone over to another world, and from when on they are in it, as of the last look.
    gone_over: BTreeMap<MemberKey, Frame>,
    /// When something last came of the return that is being worked on.
    moved: Option<HostTime>,
    /// This machine is stepping something of its own history again, so nothing can be planned just now.
    steps: bool,
    /// When this machine last had a link to each ([`LATELY`]).
    linked: BTreeMap<MemberKey, HostTime>,
    /// From when on this player is in the others' world, if they went over to it: nothing from before that is kept.
    began: Option<Frame>,
    counts: ReturnCounts,
    said: Vec<String>,
    cant_build: Vec<(MemberKey, pe_seams::returning::Scripts)>,
    /// Actions that a return can't be planned without ([`Returning::take_lacking`]).
    lacking: Vec<Lacking>,
    news: Option<told::News>,
    /// How often in a row it came to nothing because of a script.
    scripts: u32,
    /// From when on it was to be worked out where this machine keeps no state from before that, and how often in a row it was so.
    no_state: Option<(Frame, u32)>,
    /// What this player loses where one version stays is saved first.
    own_kept: own_kept::OwnKept,
    placed: Option<Did>,
    /// What the admins are asked, and the versions that are kept before they answer.
    shown: card::Shown,
    /// From when on others are heard again who aren't one with this side yet.
    heard: BTreeMap<MemberKey, Frame>,
    /// Since when this machine works on a return whose other side is the larger one, over all its tries.
    long: Option<HostTime>,
    /// What came of it is compared with the others'.
    alike: alike::Alike,
    /// Whether it lost anything of this player's.
    missing: missing::Missing,
    /// Real states of cells that were used without them.
    copies: copies::Copies,
    /// Those that this machine has itself, until everybody knows of it, and what others offered.
    offers: offers::Offers,
    /// To be said by this player ([`Returning::take_real`]).
    real: Vec<(copies::Which, Frame)>,
    /// Histories that others asked for and that are being gathered.
    giving: giving::Giving,
    giving_notes: giving::Giving,
    /// Since when the notes are put together that somebody is to be given next.
    notes_since: HostTime,
    /// For the log: whose notes from which frame on were first asked for when, until they are there.
    notes_wanted: BTreeMap<(MemberKey, Frame), HostTime>,
    waited: Waited,
}

/// What a return goes by, beside the walk's ([`Step`]).
pub struct Now<'a> {
    pub step: &'a Step<'a>,
    /// Everybody who is a member here now.
    pub members: &'a [MemberKey],
    /// All parts of the world fit up to here.
    pub settled: Frame,
    /// The running world as it stands, and what time it is by this machine's clock, in seconds since 1970: to show.
    pub world: &'a pe_world::WorldSnapshot,
    pub unix: u64,
    /// What an admin said of an old game ([`Here::agreed`]).
    pub agreed: &'a dyn Fn(&Whose) -> Option<(Answer, Frame)>,
    /// Whether actions of that chain are still asked for ([`Here::still_asks`]).
    pub acts_open: &'a dyn Fn(&MemberKey, &ChainId) -> bool,
    /// Where this player's versions go, if the world is a home here.
    pub place: Option<&'a crate::joining::Place>,
}

/// Who can't give a place any more that they had last: they left, or their end is known. Merely not hearing them says nothing.
fn gone(members: &[MemberKey], ends: Ends) -> impl Fn(&MemberKey) -> bool + Send + Sync + 'static {
    let members: BTreeSet<MemberKey> = members.iter().copied().collect();
    move |m| !members.contains(m) || ends.of(m).last().is_some_and(|g| g.again.is_none())
}

/// What of this machine's memory counts, by who was where ([`Trail::is_newest`]).
fn newest(me: MemberKey, trail: Option<&Trail>, gone: impl Fn(&MemberKey) -> bool + Send + Sync + 'static) -> Newest {
    let Some(trail) = trail.cloned() else { return Newest::default() };
    Newest::by(move |(cube, within), since, at| trail.is_newest((cube, *within), &me, (since, at), &gone))
}

/// From when on `who` counts again after an end of their part ([`pe_seams::statement::Gap::again`]), the newest of them. The last end needn't have it: its part may still be over.
fn went_over(ends: &Ends, who: &MemberKey) -> Option<Frame> {
    went_over_at(ends, who).last().copied()
}

/// All of them.
fn went_over_at(ends: &Ends, who: &MemberKey) -> BTreeSet<Frame> {
    ends.of(who).iter().filter_map(|g| g.again).collect()
}

struct HereNow<'a> {
    trail: Option<&'a Trail>,
    /// When whom left last ([`Trail::left`]), as far as it was asked.
    left: RefCell<BTreeMap<MemberKey, Option<Frame>>>,
    log: &'a dyn HoldsBack,
    r: &'a dyn Returns,
    side: &'a BTreeSet<MemberKey>,
    present: Frame,
    /// From where on something is stepped again, if it is.
    steps_from: Option<Frame>,
    now: &'a Now<'a>,
    ends: Ends,
    /// What somebody who came there was given as a guess ([`Walking::gave_as_guess`]).
    guessed: &'a Guessed,
    /// What the last return left to the others, as long as none of them has given it ([`Walking::awaits`]).
    awaited: &'a Awaited,
    lack: &'a [(MemberKey, MemberKey)],
    #[cfg(test)]
    unheard: Option<(MemberKey, Frame)>,
}

impl Here for HereNow<'_> {
    fn lack_a_part(&self) -> &[(MemberKey, MemberKey)] {
        self.lack
    }

    fn log(&self) -> &dyn HoldsBack {
        self.log
    }

    fn present(&self) -> Frame {
        self.present
    }

    fn sure_to(&self) -> Frame {
        self.steps_from.map_or(self.present, |f| Frame(f.0.saturating_sub(1)).min(self.present))
    }

    fn settled(&self) -> Frame {
        self.now.settled
    }

    fn shared_to(&self) -> Frame {
        // Its states from there on are kept, too.
        self.r.apart().unwrap_or(self.present)
    }

    fn noted(&self, from: Frame) -> Option<Noted> {
        // Somebody is held back, so this side did something alone, whether the world knows it already or not.
        self.r.apart()?;
        self.r.noted(from, self.side)
    }

    fn gives_noted(&self, from: Frame) -> Option<GivesNoted> {
        self.r.apart()?;
        self.r.gives_noted(from, self.side)
    }

    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted {
        let acts = self.log.held_of(&whose.who, whose.old);
        // Of this player, and of anybody else on this side, nothing is held back: where they were is in the trail.
        self.r.where_they_were(&whose.who, from, &acts.iter().collect::<Vec<_>>(), self.trail)
    }

    fn did_without_notes(&self, whose: &Whose, from: Frame) -> Noted {
        let were = self.where_they_were(whose, from);
        // Of the one it is about only what counts for that game of theirs.
        let of = |h: &HeldBack| {
            let before = whose.old.filter(|_| h.who == whose.who);
            self.log.held_of(&h.who, before)
        };
        let acts: Vec<SignedEntry> = self.log.held_back().iter().flat_map(of).collect();
        self.r.did_far_away(&whose.who, from, &acts.iter().collect::<Vec<_>>(), were)
    }

    fn has(&self, cell: &CellKey) -> bool {
        self.r.has(cell)
    }

    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        self.r.empty_as_of(cells, at)
    }

    fn had(&self, who: &MemberKey, cell: &CellKey, r: Frame) -> Option<Frame> {
        #[cfg(test)]
        if self.unheard.is_some_and(|(of, until)| of == *who && self.present < until) {
            return None;
        }
        self.trail?.last_by(who, cell, r)
    }

    fn came_to(&self, who: &MemberKey, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeMap<CellKey, Frame> {
        let Some(then) = self.trail.map(|t| t.at(at)) else { return BTreeMap::new() };
        let since = |c: &CellKey| then.present(who, c).into_iter().chain(then.linked(who, c)).min();
        cells.iter().filter_map(|c| Some((*c, since(c)?))).collect()
    }

    fn known_before(&self, r: Frame) -> KnownBefore {
        let mut known = self.trail.map(|t| t.known_before(r)).unwrap_or_default();
        #[cfg(test)]
        if self.unheard.is_some_and(|(_, until)| self.present < until) {
            known.events = usize::MAX;
        }
        // Nothing is known without a trail, however late that comes.
        known.events = known.events.saturating_add(usize::from(self.trail.is_some()));
        known
    }

    fn left(&self, who: &MemberKey) -> Option<Frame> {
        let trail = self.trail?;
        *self.left.borrow_mut().entry(*who).or_insert_with(|| trail.left(who))
    }

    fn went_over(&self, who: &MemberKey) -> Option<Frame> {
        went_over(&self.ends, who)
    }

    fn steps_before(&self) -> u64 {
        self.now.step.steps_before
    }

    fn works_out(&self, cell: &CellKey) -> bool {
        let (me, all): (_, &Presences) = (self.now.step.me, self.now.step.all);
        // Where nobody is, whoever has it does: several come to the same.
        all.has(&me, cell) || self.r.has(cell) && all.holding(cell).next().is_none()
    }

    fn is_awaited(&self, cell: &CellKey) -> bool {
        self.awaited.is_to_come(cell, || Some(self.now.world.began(cell)?.from))
    }

    fn gave_as_guess(&self, cell: &CellKey) -> bool {
        self.guessed.has(cell)
    }

    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, anew: bool) -> Option<BTreeSet<CellKey>> {
        let newest = newest(self.now.step.me, self.trail, gone(self.now.members, self.ends.clone()));
        self.r.begins(cells, anew, &newest)
    }

    fn agreed(&self, whose: &Whose) -> Option<(Answer, Frame)> {
        (self.now.agreed)(whose)
    }

    fn still_asks(&self, author: &MemberKey, chain: &ChainId) -> bool {
        (self.now.acts_open)(author, chain)
    }
}

impl Returning {
    /// Small worlds are stepped in the tick, for sessions in simulated time.
    pub fn go_inline(&mut self) {
        self.inline = Some(CHUNK_INLINE);
    }

    /// The same with a machine on which it takes long.
    #[cfg(test)]
    pub(crate) fn slow(frames: u64) -> Returning {
        Returning { inline: Some(frames), ..Returning::default() }
    }

    /// One whose actions went into the log at `since`, and that the running world still lacks.
    #[cfg(test)]
    pub(crate) fn ahead_from(since: HostTime) -> Returning {
        let (job, stage) = (Job { id: 1, ..Job::of(Frame(65), None) }, Stage::Late(Frame(u64::MAX)));
        let doing = Doing { job, since, told: 0, at: Frame(0), ahead: Some(since), waits: None, stage };
        Returning { doing: Some(doing), ..Returning::default() }
    }

    /// What an admin is asked before an old game goes in.
    pub fn question(&self) -> Box<dyn crate::joining::Course + Send> {
        Box::new(self.shown.clone())
    }

    /// The places in which the last return came out otherwise, and at whom. For the log.
    pub fn came_out_otherwise(&self) -> &BTreeMap<CellKey, BTreeSet<MemberKey>> {
        self.alike.otherwise()
    }

    pub fn counts(&self) -> ReturnCounts {
        self.counts
    }

    pub fn course(&self) -> Option<&Course> {
        self.course.as_ref()
    }

    /// Places get their real state ([`Course::place`]). Whether it was taken: not while a return is worked out.
    pub fn place(&mut self, job: Job, me: MemberKey, hz: f64, now: HostTime) -> bool {
        self.placed = None;
        let beside = self.inline.is_none();
        self.course.get_or_insert_with(|| new_course(Config { me, hz, strip: STRIP }, beside)).place(job, now)
    }

    pub fn is_placing(&self) -> bool {
        self.course.as_ref().is_some_and(Course::is_placing)
    }

    /// What came of it ([`Course::take_placed`]).
    pub fn take_placed(&mut self) -> Option<Did> {
        self.placed.take()
    }

    /// What the player is to read of a return that has just come in.
    pub fn take_news(&mut self) -> Option<told::News> {
        self.news.take()
    }

    /// The same of what they lost by it, and why it can't go in yet.
    pub fn take_told(&mut self) -> Vec<String> {
        self.own_kept.take_news()
    }

    /// Actions that somebody names and that aren't here, to be asked for ([`Course::take_lacking`]).
    pub fn take_lacking(&mut self) -> Vec<Lacking> {
        std::mem::take(&mut self.lacking)
    }

    /// Whose machine couldn't build which scripts that run, heard since the last call ([`crate::own_version`]).
    pub fn take_cant_build(&mut self) -> Vec<(MemberKey, pe_seams::returning::Scripts)> {
        std::mem::take(&mut self.cant_build)
    }

    /// Lines for the console.
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// What went in here was worked out by somebody else, all of it, so this machine has nothing to compare.
    #[cfg(test)]
    pub fn has_only_fetched(&self) -> bool {
        self.alike.has_only_fetched()
    }

    /// Whether one is being worked out or put in.
    pub fn is_working(&self) -> bool {
        self.doing.is_some()
    }

    /// Whether trying again is of no use: a script stopped it, and then again with one version staying in every place ([`Did::Cant`]). So it is one of something that lies in no place, which is in every small world
    /// (@step4-scripts, @engine-architect). A try after which the others are to say where their version stays doesn't count: they may still be at it, also while this machine tries once more
    /// ([`Course::waits_for_their_word`], @chunks-reviewer).
    ///
    /// The same where this machine keeps no state from before the two parted, as after a join or an earlier return that went in later than that: the kept ones only grow newer, so there never will be one for that frame. If
    /// something else changes, as when a return with a third player goes in, it begins from elsewhere, and that counts anew (@engine-architect).
    ///
    /// And the same once it didn't go in twice for the same guess ([`Self::is_open`], @engine-architect). Whatever else is another then: that it was to go in as of another frame each time, by how far the others
    /// were, had somebody plan eight times and fail four (`l45-1050e`).
    pub fn cant_work(&self) -> bool {
        let twice = self.open.as_ref().is_some_and(|(_, times)| *times >= 2);
        self.scripts >= 2 || twice || self.no_state.is_some_and(|(_, times)| times >= 2)
    }

    /// `apart`: from where on `job` was to be worked out. `before`: how that was the last time. What becomes of a job for places says nothing of a return.
    fn has_no_state(&mut self, job: &Job, before: Option<(Frame, u32)>, apart: Frame) {
        if is_return(job) {
            let times = before.filter(|(from, _)| *from == apart).map_or(0, |(_, times)| times);
            self.no_state = Some((apart, times + 1));
        }
    }

    /// A small world has begun: for this one there is a state. Whatever one with others came to before that, the parting may lie elsewhere once this one is in (@chunks-reviewer).
    fn has_a_state(&mut self, job: &Job) {
        if is_return(job) {
            self.no_state = None;
        }
    }

    /// What this game keeps to begin with, for the log: a small world found no state.
    fn says_kept(&mut self, job: &Job, replica: &mut dyn Replica) {
        let Some(r) = replica.returns() else { return };
        let apart = r.apart().map_or(job.apart, |f| f.min(job.apart));
        self.said.push(format!("regions: a return finds no state to begin with: {}", r.kept_around(apart)));
    }

    /// Somebody is apart from this player: what is done since the state that both had last is gathered.
    pub fn gathers(
        &mut self,
        of: crate::home::apart::Of,
        (table, held, admin, with_admin): (&pe_seams::GovTable, &[pe_seams::holding::HeldBack], bool, bool),
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) {
        self.admin = admin;
        self.who_is_apart(table, held);
        self.tells_who_has_gone(table, of.0, &mut |k, below| last_of(&*agree.holds_back()?, k, below));
        // Also where this world came from somebody else after that: then no frame of it is stepped again.
        let ends = replica.ends();
        if let Some(f) = self.common_ends.as_ref().and_then(|was| was.changed_from(&ends)) {
            self.is_another_from(f);
        }
        self.common_ends = Some(ends);
        if let Some(c) = &self.common {
            self.acts.tick(c, replica.frame(), of.2, agree);
            let out = self.went.keys().copied().collect();
            let shared = crate::home::apart::Shared { admin, with_admin, over: false, out };
            self.acts.keep(of, (c, &self.began_with, &self.record), &shared, replica, agree);
        }
    }

    /// Whose actions may be missing here: whoever is apart, until all of theirs has gone in. What they do after that goes in at once, unless they are cut off once more.
    fn who_is_apart(&mut self, table: &pe_seams::GovTable, held: &[pe_seams::holding::HeldBack]) {
        self.knows_since_when(table);
        let away = held.iter().filter(|h| h.again == Some(None)).map(|h| h.who).collect();
        let were_away = std::mem::replace(&mut self.away, away);
        for h in held.iter().filter(|h| h.again.is_some()) {
            let since = table.members().get(&h.who).map(|m| m.since);
            if let Some(a) = self.all_in.get(&h.who) {
                let is_heard = h.count == 0 && matches!(h.again, Some(Some(_)));
                if (since.is_none() || since == a.since) && (a.left || is_heard) {
                    continue;
                }
                self.all_in.remove(&h.who);
            }
            let is_new = !self.went.contains_key(&h.who);
            self.went.entry(h.who).or_insert(since);
            // Whatever they said they had was before this. Once their link is back they say it again. Whoever has an old game held back is still among them as they are cut off once more.
            if is_new || self.away.contains(&h.who) && !were_away.contains(&h.who) {
                self.has_left.remove(&h.who);
            }
        }
    }

    /// Whom only the others had let in is a member here from when all of theirs is in.
    fn knows_since_when(&mut self, table: &pe_seams::GovTable) {
        for (who, a) in self.all_in.iter_mut().filter(|(_, a)| a.since.is_none()) {
            a.since = table.members().get(who).map(|m| m.since);
        }
    }

    /// All of `whole` has gone in. `before`: who was a member until then; `held`: what is held back after it. Whoever was let in anew since they were apart, or has an old game held back, goes on as before: what they did in that
    /// one isn't in, or was never sent here (@chunks-reviewer).
    fn are_all_in(
        &mut self,
        whole: &[MemberKey],
        left: &BTreeSet<MemberKey>,
        before: &pe_seams::GovTable,
        held: &[pe_seams::holding::HeldBack],
    ) {
        for k in whole {
            let Some(since) = self.went.get(k).copied() else { continue };
            let is_another = before.members().get(k).is_some_and(|m| Some(m.since) != since);
            if is_another || held.iter().any(|h| h.who == *k && h.old.is_some()) {
                continue;
            }
            self.went.remove(k);
            self.all_in.insert(*k, AllIn { since, left: left.contains(k), told: false });
        }
    }

    /// Whoever has left with all of theirs in doesn't count as out, and nothing is kept for them. But what they did while they were apart may still lie on their own PC. So that nobody ever merges it a second time, an
    /// admin's PC writes down that all of that game of theirs is in, up to the last action that is here (`last`, of those from before a frame): what they did in the seconds after their line dropped may be only on their PC
    /// (@chunks-reviewer).
    fn tells_who_has_gone(
        &mut self,
        table: &pe_seams::GovTable,
        line: pe_seams::LineId,
        last: &mut dyn FnMut(&MemberKey, Option<Frame>) -> Option<Frame>,
    ) {
        self.knows_since_when(table);
        let mut gone = Vec::new();
        for (who, a) in self.all_in.iter_mut().filter(|(_, a)| !a.told) {
            let now = table.members().get(who).map(|m| m.since);
            if now == a.since {
                continue;
            }
            a.told = true;
            match last(who, now) {
                Some(to) => gone.push(crate::home::kept::AllOf { line, who: *who, to }),
                None => crate::err!(
                    "regions: it isn't written down that all is in of {}, who left: none of it is here any more",
                    crate::leave::player(*who)
                ),
            }
        }
        let Some((data, domain)) = self.of_domain.as_ref().filter(|_| self.admin && !gone.is_empty()) else { return };
        let (data, domain) = (data.clone(), *domain);
        let write = move || crate::home::kept::has_all_of(&data, &domain, &gone);
        if let Err(e) = std::thread::Builder::new().name("all-is-in".into()).spawn(write) {
            crate::err!("regions: it isn't written down that all is in of somebody who left: {e}");
        }
    }

    /// Those of [`Self::went`] who aren't back with what they did: whoever isn't a member any more, or only as somebody who came in anew.
    fn are_out(&self, table: &pe_seams::GovTable, held: &[pe_seams::holding::HeldBack]) -> BTreeSet<MemberKey> {
        let is_out = |(k, since): &(&MemberKey, &Option<Frame>)| {
            table.members().get(k).map(|m| m.since) != **since || held.iter().any(|h| h.who == **k && h.old.is_some())
        };
        self.went.iter().filter(is_out).map(|(k, _)| *k).collect()
    }

    /// Nobody is apart any more. If somebody went out, or never came back, what is kept goes on for them; one log is enough for all of them, and the older one has all that the newer one has.
    pub fn ends(
        &mut self,
        line: pe_seams::LineId,
        table: &pe_seams::GovTable,
        held: &[pe_seams::holding::HeldBack],
        agree: &mut dyn Agreement,
    ) {
        self.tells_who_has_gone(table, line, &mut |k, below| last_of(&*agree.holds_back()?, k, below));
        let mut out = self.are_out(table, held);
        // Who was sent out has a version of it, and what their game said before it went out doesn't count.
        for k in held.iter().filter(|h| h.out).map(|h| h.who) {
            if out.contains(&k) {
                self.has_left.remove(&k);
            }
        }
        out.retain(|k| self.has_left.get(k) != Some(&false));
        if !out.is_empty() && self.acts.is_kept() {
            for k in &out {
                crate::out!("regions: the world is kept as it goes on without what {} did", crate::leave::player(*k));
            }
            match (&mut self.goes_on, self.common.take()) {
                (Some(g), _) => g.out.extend(out),
                (none, Some(common)) => {
                    let began_with = std::mem::take(&mut self.began_with);
                    let acts =
                        std::mem::replace(&mut self.acts, Gathered::new(self.of_domain.as_ref().map(|d| d.0.clone())));
                    *none = Some(GoesOn { common, began_with, acts, out });
                }
                (None, None) => {}
            }
        }
        self.is_over();
    }

    /// Goes on with that. Whether a state is wanted to begin it from: as of where everything has settled, for nothing from before that comes any more.
    pub fn goes_on(
        &mut self,
        of: crate::home::apart::Of,
        (admin, now): (bool, HostTime),
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) -> bool {
        // Whoever is here again and has nothing needs none of it.
        let has = |k: &MemberKey| self.has_left.get(k) != Some(&false);
        if let Some((data, domain)) = &self.of_domain
            && !self.goes_on_for.iter().chain(self.goes_on.iter().flat_map(|g| &g.out)).all(has)
        {
            // What earlier sessions kept, beside the game.
            let (data, domain) = (data.clone(), *domain);
            let none = self.has_left.iter().filter(|(_, has)| !**has).map(|(k, _)| *k).collect();
            let run = move || crate::home::kept::have_nothing(&data, &domain, &none);
            if let Err(e) = std::thread::Builder::new().name("nobody-needs-it".into()).spawn(run) {
                crate::err!("regions: what nobody needs any more stays on the disk: {e}");
            }
        }
        self.goes_on_for.retain(has);
        if let Some(mut g) = self.goes_on.take_if(|g| {
            g.out.retain(has);
            g.out.is_empty()
        }) {
            crate::out!(
                "regions: nobody who was apart has anything left to put together, so this world isn't kept any longer"
            );
            g.acts.is_over();
        }
        if let Some(g) = &mut self.goes_on {
            g.acts.tick(&g.common, replica.frame(), of.2, agree);
            let out = g.out.iter().copied().collect();
            let shared = crate::home::apart::Shared { admin, with_admin: false, over: true, out };
            g.acts.keep(of, (&g.common, &g.began_with, &self.record), &shared, replica, agree);
            return false;
        }
        if !admin || self.goes_on_for.is_empty() || self.asked.is_some_and(|at| now < at.plus(COMMON_AGAIN)) {
            return false;
        }
        self.asked = Some(now);
        true
    }

    /// That state. `None` if it isn't for this.
    pub fn goes_on_from(&mut self, common: pe_seams::returning::Common, agree: &mut dyn Agreement) {
        let Some(log) = agree.holds_back().filter(|_| self.asked.take().is_some() && self.goes_on.is_none()) else {
            return;
        };
        crate::out!(
            "regions: this domain is kept from frame {} on for {} who went on without the others",
            common.at.0,
            self.goes_on_for.len()
        );
        let (began_with, out) = (log.holds_below(common.at), std::mem::take(&mut self.goes_on_for));
        let out = out.into_iter().collect();
        let acts = Gathered::new(self.of_domain.as_ref().map(|d| d.0.clone()));
        self.goes_on = Some(GoesOn { common, began_with, acts, out });
    }

    /// What an admin's log lacks of what was done far away from them, and who is to be asked for it ([`crate::home::far`]).
    pub fn fetches(
        &mut self,
        of: crate::home::apart::Of,
        linked: &[MemberKey],
        ends: &mut dyn FnMut() -> Vec<crate::home::far::End>,
        present: Frame,
    ) -> Vec<(MemberKey, crate::home::far::Ask)> {
        // The older log has all that the newer one has.
        let log = match (&mut self.goes_on, &self.common) {
            (Some(g), _) => (&mut g.acts, &g.common, &g.began_with),
            (None, Some(c)) => (&mut self.acts, c, &self.began_with),
            (None, None) => return Vec::new(),
        };
        log.0.fetches(of, (log.1, log.2), linked, ends, present)
    }

    /// Which places aren't right in what a merge later starts from, and who is to be asked now how they really were ([`crate::home::real`]).
    pub fn wants_real(
        &mut self,
        linked: &[MemberKey],
        near: crate::home::real::Near<'_>,
        now: (Frame, u64),
    ) -> Vec<crate::home::real::Ask> {
        let mut out = Vec::new();
        if let Some(c) = &self.common {
            out.extend(self.acts.wants_real(c, linked, near, now));
        }
        if let Some(g) = &mut self.goes_on {
            out.extend(g.acts.wants_real(&g.common, linked, near, now));
        }
        out
    }

    /// An answer to that.
    pub fn real_came(
        &mut self,
        came: &crate::home::real::Came,
        look: crate::home::apart::Looks<'_>,
        now: (Frame, u64),
    ) {
        if !self.acts.real_came(came, &mut *look, now)
            && let Some(g) = &mut self.goes_on
        {
            g.acts.real_came(came, look, now);
        }
    }

    /// What the player reads once a log can't be written, until it can again.
    pub fn says_full(&mut self) -> Option<&'static str> {
        let own = self.acts.waits_for_room();
        let shared = self.goes_on.as_ref().is_some_and(|g| g.acts.waits_for_room());
        let was = std::mem::replace(&mut self.told_full, own || shared);
        (self.told_full && !was).then_some(if own { crate::way_out::FULL } else { crate::way_out::FULL_FOR_OTHERS })
    }

    /// Whether there is a log that it would go into.
    pub fn keeps_a_log(&self) -> bool {
        self.goes_on.is_some() || self.common.is_some()
    }

    /// What came of that.
    pub fn far_came(&mut self, from: MemberKey, answer: crate::home::far::Answer, line: pe_seams::LineId) {
        let by = self.by.clone().unwrap_or_else(|| std::sync::Arc::new(pe_net_crypto::identity::StrictVerifier));
        let acts = self.goes_on.as_mut().map_or(&mut self.acts, |g| &mut g.acts);
        acts.far_came(from, answer, (line, by));
    }

    /// Whether a state is asked for that: whoever is apart now needs another one, and this one is asked for once more later.
    pub fn asks_no_more(&mut self) -> bool {
        self.asked.take().is_some()
    }

    /// What this player's game says to every other one that it has a link to: what they have that was never put together with the others' world, also of right now.
    pub fn says_unmerged(&self, me: MemberKey, line: pe_seams::LineId) -> Vec<crate::home::kept::Unmerged> {
        let now = self.common.as_ref().map(|c| crate::home::kept::Unmerged { line, parted: c.at, version: None });
        self.unmerged.iter().filter(|(who, _)| *who == me).map(|(_, u)| *u).chain(now).collect()
    }

    /// The same as somebody else's game says it.
    pub fn hears_unmerged(&mut self, from: MemberKey, all: &[crate::home::kept::Unmerged]) {
        self.has_left.insert(from, !all.is_empty());
    }

    /// Their link is gone. Whoever comes next with their key may be another game.
    pub fn hears_no_more(&mut self, from: &MemberKey) {
        self.has_left.remove(from);
    }

    /// This player goes. `admin`: what is kept of a world that goes on without somebody stays only with those. `with_admin`: one besides them is on their side. Then a guest keeps nothing of a parting that is still open
    /// either. With no admin there it is their own work, and nobody else has it (@chunks-reviewer).
    pub fn leaves(&mut self, admin: bool, with_admin: bool) {
        if admin {
            return;
        }
        if let Some(mut g) = self.goes_on.take() {
            g.acts.is_over();
        }
        if with_admin {
            self.acts.is_over();
            (self.common, self.keeps_none) = (None, true);
        }
    }

    /// From before which frame a state is wanted for that ([`crate::walking::Walking::wants_base`]), if it is time to ask.
    pub fn wants_common(
        &mut self,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        now: HostTime,
    ) -> Option<Frame> {
        if self.keeps_none || self.common.is_some() {
            return None;
        }
        // One from before that isn't kept: a merge that began from it would take one side's world for that of both (@chunks-reviewer).
        self.came_after = !replica.returns()?.shares_what_was();
        if self.came_after || self.common_next.is_some_and(|at| now < at) {
            return None;
        }
        self.common_next = Some(now.plus(COMMON_AGAIN));
        // Not before all that this side did up to there is here: an action from before that state would never get into it.
        let there = agree.holds_back().and_then(|log| log.side_here_to())?;
        replica.returns()?.apart().filter(|a| *a <= there).map(|a| self.common_before(a))
    }

    /// The last frame that it may be as of, with the two sides apart from `apart` on.
    fn common_before(&self, apart: Frame) -> Frame {
        self.common_upto.map_or(apart, |f| f.min(apart))
    }

    /// This player's world is another one from `from` on than it was, mostly since it turned out that somebody's part ended there. If that is from before the common state, this world doesn't come from it any more, and
    /// whoever puts the two together would begin with a wrong one. The other side had the same up to there as well, so an older one will do. It is taken as soon as there is one, and all since then is gathered anew.
    fn is_another_from(&mut self, from: Frame) {
        // A log that goes on takes its start only from what has settled with nobody apart, and nobody's part ends before what somebody has settled ([`Ends::of_all`]). If it does all the same the log says so.
        if let Some(g) = self.goes_on.as_mut().filter(|g| from < g.common.at) {
            crate::err!(
                "regions: this world is another one from frame {} on, before the state of frame {} that it is kept from: it can't be merged later",
                from.0,
                g.common.at.0
            );
            g.acts.starts_wrong(g.common.at);
        }
        if !self.common.as_ref().map_or(self.common_next.is_some(), |c| from < c.at) {
            return;
        }
        self.common_upto = Some(self.common_before(from));
        if let Some(c) = self.common.take() {
            crate::out!(
                "regions: this world is another one from frame {} on, so the last common state, of frame {}, is replaced by an older one",
                from.0,
                c.at.0
            );
            self.acts.is_over();
            self.common_next = None;
        }
    }

    pub fn holds_common(&mut self, common: pe_seams::returning::Common, agree: &mut dyn Agreement) {
        let is_wanted = !self.keeps_none && self.common_before(common.at) == common.at;
        let Some(log) = agree.holds_back().filter(|_| is_wanted) else { return };
        crate::out!("regions: the last common state, of frame {}, is held from here on", common.at.0);
        self.began_with = log.holds_below(common.at);
        self.common = Some(common);
    }

    /// What has an effect from there on is another than before.
    pub fn has_changed(&mut self, from: Frame) {
        self.is_another_from(from);
        self.acts.has_changed(from);
        if let Some(g) = &mut self.goes_on {
            g.acts.has_changed(from);
        }
    }

    /// The session's record ([`crate::genesis::Genesis`]), and what this PC has of its domain already ([`crate::home::kept`]), in this data folder.
    pub fn has_record(&mut self, record: &crate::genesis::Genesis, data: Option<std::path::PathBuf>) {
        self.record = record.encode();
        self.acts = Gathered::new(data.clone());
        if let Some(data) = data {
            self.goes_on_for = crate::home::kept::open_for(&data, &record.domain);
            self.unmerged = crate::home::kept::unmerged(&data, &record.domain);
            self.of_domain = Some((data, record.domain));
        }
    }

    /// Whether there is anything of that to go on with, or to look for: else a tick has nothing to do for it.
    pub fn may_go_on(&self) -> bool {
        self.goes_on.is_some() || !self.goes_on_for.is_empty()
    }

    /// As [`Self::has_record`], for a game that has no record.
    #[cfg(test)]
    pub fn has_data(&mut self, data: std::path::PathBuf, domain: [u8; 16], by: std::sync::Arc<dyn pe_seams::Verifier>) {
        self.by = Some(by);
        self.acts = Gathered::new(Some(data.clone()));
        self.of_domain = Some((data, domain));
    }

    /// For whom this world is kept as it goes on without them.
    #[cfg(test)]
    pub fn goes_on_without(&self) -> Vec<MemberKey> {
        self.goes_on.iter().flat_map(|g| g.out.iter().copied()).collect()
    }

    /// The frame from which on it is kept, and the oldest up to which a place was right in what it starts from.
    #[cfg(test)]
    pub fn goes_on_since(&self) -> Option<(Frame, Frame)> {
        self.goes_on.as_ref().map(|g| (g.common.at, g.common.old_from))
    }

    /// Whether somebody was apart since it was over last.
    pub fn anybody_went(&self) -> bool {
        !self.went.is_empty() || !self.all_in.is_empty()
    }

    /// Nobody is apart from anybody any more, so nothing of it is saved.
    pub fn is_over(&mut self) {
        self.own.is_over();
        self.acts.is_over();
        self.went.clear();
        self.all_in.clear();
        self.away.clear();
        self.came_after = false;
        (self.common, self.common_next, self.common_upto, self.common_ends) = (None, None, None, None);
    }

    /// This player's version as it is now, with what it is merged from later.
    pub fn own_now(
        &mut self,
        of: (pe_seams::LineId, MemberKey, u32),
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) -> Option<crate::home::apart::Own> {
        let common = self.common.as_ref().map(|c| (c, &self.began_with, &mut self.acts));
        own_now(common, (of, &self.record, self.common_upto.is_some(), self.came_after), replica, agree)
    }

    /// Takes in what `take` says, once this player's world is kept as it is before that.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    fn takes_in(
        &mut self,
        s: &Step<'_>,
        (whole, runs, as_of): (&[MemberKey], &[(pe_seams::ChainId, u64, u64)], Option<Frame>),
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) {
        if let Some(still) = agree.holds_back().and_then(|log| still_apart(&*log, whole)) {
            let common = self.common.as_ref().map(|c| (c, &self.began_with, &mut self.acts));
            let of = ((s.line, s.me, s.hz), &self.record[..], self.common_upto.is_some(), self.came_after);
            self.own.keeps(|| own_now(common, of, replica, agree), still);
        }
        // Also where no version is kept once more: none of what goes in is held back any longer. A job for places alone takes in nothing.
        let any = !whole.is_empty() || !runs.is_empty();
        if any && self.common.is_some() {
            self.acts.all_held(agree);
        }
        if let Some(g) = self.goes_on.as_mut().filter(|_| any) {
            g.acts.all_held(agree);
        }
        let before = agree.present_table();
        if let Some(log) = agree.holds_back() {
            let left: BTreeSet<MemberKey> = log.held_back().iter().filter(|h| h.left).map(|h| h.who).collect();
            log.take_in(whole, runs, as_of);
            self.are_all_in(whole, &left, &before, &log.held_back());
        }
        if any {
            self.acts.takes_in();
            if let Some(g) = &mut self.goes_on {
                g.acts.takes_in();
            }
        }
    }

    pub fn own(&mut self) -> &mut OwnWorld {
        &mut self.own
    }

    /// Everybody here is one.
    pub fn nobody_is_apart(&mut self) {
        self.early.clear();
        (self.scripts, self.no_state, self.open) = (0, None, None);
    }

    /// Whether a return is still to be expected, so that nobody goes to the others' world meanwhile ([`crate::way_out`]). For each reason for which one can stand still (@engine-architect):
    ///
    /// - What it is planned by still comes in: others' notes, or actions that were never sent here. Yes.
    /// - This machine steps something of its own history again, before it is planned or before it begins. Yes.
    /// - It is being worked out and lacks nothing: this machine is at it, however slow it is. Yes.
    /// - It lacks something of somebody's history. Yes, as long as all of those are heard, `linked`, or were [`LATELY`]: they may be busy with their own, and then they say "not yet" or nothing (case 4 in 747).
    ///   Else for half a minute after something last came of it.
    /// - It is worked out, and waits for the others' word, or is being put in and stepped up to the present. Yes.
    /// - The others are to say where their version stays, and are at it ([`Course::waits_for_their_word`]). Yes, as long as one of them is heard (@chunks-reviewer).
    /// - Nothing is to be planned, or it rests after one that came to nothing. No: for that there is [`crate::way_out::NEXT_ONE`].
    pub fn gets_on(&self, now: HostTime, linked: &[MemberKey]) -> bool {
        let heard = |who: &MemberKey| linked.contains(who) || was_linked(&self.linked, who, now);
        let Some(d) = &self.doing else {
            let of = |c: &Course| c.is_gathering() || c.waits_for_their_word().iter().any(heard);
            return self.steps || self.course.as_ref().is_some_and(of);
        };
        let Stage::Working { needs, .. } = &d.stage else { return true };
        needs.iter().all(|n| heard(&n.what.of)) || self.moved.is_some_and(|at| now < at.plus(LONG))
    }

    /// One is worked out, and goes in as soon as the others have said theirs, or is being put in: for the way out ([`crate::clocks::OUT_GOING_IN`]).
    pub fn is_there(&self) -> bool {
        self.doing.as_ref().is_some_and(|d| !matches!(d.stage, Stage::Waits | Stage::Working { .. }))
    }

    /// The log has actions that the running world lacks. Nothing may go out by what the log says: no state for a joiner, no notes and no
    /// history.
    pub fn is_ahead(&self) -> bool {
        self.doing.as_ref().is_some_and(|d| matches!(d.stage, Stage::GoingOn { .. } | Stage::Late(_)))
    }

    /// Who of those still has the world of before this player's return ([`pe_seams::returning::Returns::others_behind`]).
    pub fn behind(&self, now: HostTime) -> BTreeSet<MemberKey> {
        self.alike.behind(now)
    }

    /// With whom this player isn't one yet, though nothing of theirs is held back here: only one of the two has a return in.
    pub fn not_one_yet(&self, now: HostTime) -> BTreeSet<MemberKey> {
        self.alike.not_one_yet(now)
    }

    /// Whether this player's return is in, as of whatever frame, and no other one is to come: none is under way or planned, and nothing of anybody is `held` back. Then nobody waits for it who has theirs in as of a later one, and
    /// what this player says counts for them (@chunks-reviewer).
    fn is_through(&self, held: bool) -> bool {
        let plans = self.course.as_ref().is_some_and(Course::has_one_ahead);
        self.alike.has_any() && self.doing.is_none() && !plans && !held
    }

    /// As of which frame this player's own return is to go in, until it begins to ([`pe_seams::returning::Returns::puts_words_aside`]).
    fn joins_as_of(&self) -> Option<Frame> {
        self.doing.as_ref().filter(|d| d.is_first() && !self.is_ahead()).and_then(|d| d.job.as_of)
    }

    /// Since when it is.
    pub fn ahead_since(&self) -> Option<HostTime> {
        self.doing.as_ref().filter(|_| self.is_ahead()).and_then(|d| d.ahead)
    }

    /// It is ahead only since a moment ago: a machine that is too far behind waits with leaving its own part, whose world is just being
    /// stepped up to the present. After that, it goes on where the others are.
    pub fn is_just_ahead(&self, now: HostTime) -> bool {
        self.doing.as_ref().and_then(|d| d.ahead).is_some_and(|since| now < since.plus(LONG))
    }

    /// Whose world the player is to see meanwhile, once a return into a larger side takes longer than a moment
    /// ([`crate::their_world`]).
    pub fn their_world(&self, now: HostTime) -> Option<Theirs> {
        self.long.filter(|since| now >= since.plus(SOON))?;
        let job = self.doing.as_ref().map(|d| &d.job).filter(|j| j.back)?;
        // A game that has ended has nobody to ask, and whoever isn't heard gives nothing.
        let live = job.theirs.iter().filter(|w| w.old.is_none());
        let heard: BTreeMap<MemberKey, Frame> = live.filter_map(|w| Some((w.who, *self.heard.get(&w.who)?))).collect();
        Some(Theirs { from: heard.values().copied().max()?, who: heard.into_keys().collect() })
    }

    /// Whether that is still to be: also between one try and the next.
    pub fn is_long(&self) -> bool {
        self.long.is_some()
    }

    /// This player goes on with the others' part: what was to go into their own comes to nothing. What is still held back then is looked
    /// at anew, by the world as it is now, which is theirs from `at` on.
    pub fn begin_anew(&mut self, at: Frame) {
        if self.is_placing() {
            self.placed = Some(Did::Gone);
        }
        (self.course, self.doing, self.long) = (None, None, None);
        self.wrong.clear();
        self.asks_all_again();
        self.began = Some(at);
    }

    /// This machine has the real state of a cell that somebody else began without it, as of the domain's step in `which`, with what
    /// was done there in the session up to `shared`.
    pub fn has_real(&mut self, cell: CellKey, copy: Copied, shared: Frame, bytes: Vec<u8>) {
        let which = (cell, copy, Hash::plain(&bytes));
        self.copies.put(&which, bytes.into());
        self.offers.have(which, shared);
    }

    /// Whether this copy of a cell is here, checked.
    #[cfg(test)]
    pub fn has_copy(&self, cell: &CellKey, of: &pe_world::presence::Real) -> bool {
        self.copies.get(&(*cell, of.copy, of.bytes)).is_some()
    }

    /// What this player says next: that they have the real states of these cells ([`pe_world::presence::Started::Here`]). One that
    /// doesn't reach the world is said again.
    pub fn take_real(&mut self) -> Vec<Started> {
        let real = std::mem::take(&mut self.real).into_iter();
        real.map(|((cell, copy, bytes), shared)| Started::Here { cell, copy, shared, bytes }).collect()
    }

    /// Real states on their way to a second machine, and those that are offered to this one. It costs nothing while there are none.
    fn step_copies(&mut self, now: &Now<'_>, replica: &mut dyn Replica, apart: &mut ApartPlayers) {
        let s = now.step;
        if self.copies.is_empty() && self.offers.is_idle() {
            return;
        }
        self.offers.look(|(cell, copy, _)| now.world.counts_as_real(cell, copy), s.now);
        let named: BTreeMap<CellKey, (copies::Which, MemberKey)> =
            now.world.real_states().map(|(c, r)| (*c, ((*c, r.copy, r.bytes), r.by))).collect();
        let offers = &self.offers;
        self.copies.keep(|w| offers.needs(w) || named.get(&w.0).is_some_and(|n| n.0 == *w));
        let first = |c: &CellKey| offers.giver(c).or_else(|| named.get(c).map(|n| n.1));
        self.copies.ask(s.linked, first, s.now, |who, (cell, copy, bytes)| {
            let ask = ApartAsk::Copy { cell: *cell, hash: *bytes };
            apart.ask(s.line, who, ApartOf { of: who, old: None, from: Frame(copy.step), ask }, s.now)
        });
        if let Some(places) = replica.places() {
            self.counts.wrong += self.copies.check(|cell, bytes| places.copy_hash(cell, bytes));
        }
        let copies = &self.copies;
        let arrived = self.offers.arrived(|w| copies.get(w).is_some());
        for (got, all) in [(true, arrived), (false, self.offers.offer(s.linked, s.now))] {
            for (to, which) in all {
                let which: Vec<_> = which
                    .into_iter()
                    .map(|(cell, copy, bytes)| Offered { cell, hash: copy.hash, step: copy.step, bytes })
                    .collect();
                which.chunks(MAX_COPIES).for_each(|some| apart.tell_copies(s.line, to, got, some.to_vec()));
            }
        }
        self.real.extend(self.offers.say(s.linked, s.now));
    }

    /// Whether the world of a return has taken the running one's place since the last [`Self::step`], and whether for the first time: then what others had said since its frame is thrown out too, and is
    /// to be asked for again. It is to be looked at before anything that came in this tick goes in.
    pub fn has_gone_in(&self, replica: &mut dyn Replica) -> Option<bool> {
        let d = self.doing.as_ref()?;
        let Stage::GoingOn { root: Some(root), .. } = d.stage else { return None };
        replica.returns()?.is_in(root).filter(|is_in| *is_in).map(|_| !d.job.anew && d.job.without.is_empty())
    }

    /// Who there is a link to now. A history is still waited for of whoever had one [`LATELY`].
    fn sees(&mut self, s: &Step<'_>, apart: &mut ApartPlayers) {
        for who in s.linked {
            self.linked.insert(*who, s.now);
        }
        apart.are_linked(s.linked, |who| was_linked(&self.linked, who, s.now), s.now);
    }

    /// Each tick, after the walk's.
    pub fn step(
        &mut self,
        now: &Now<'_>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        apart: &mut ApartPlayers,
        walking: &mut Walking,
    ) {
        let linked = but_who_hangs(now.step.linked, &|m| agree.last_heard(*m), now.step.now);
        let now = &Now { step: &Step { linked: &linked, ..*now.step }, ..*now };
        let s = now.step;
        self.sees(s, apart);
        let settled = agree.stating().and_then(|t| t.settled());
        if let Some((n, line)) = self.missing.step(settled, s.now, || crate::api::snapshot_of(&*replica)) {
            self.counts.looked += 1;
            self.counts.missing += n as u64;
            self.said.push(line);
        }
        let held = agree.holds_back().map(|h| h.held_back()).unwrap_or_default();
        // Asked for only while it can make a difference.
        let asks = !held.is_empty() || replica.returns().is_some_and(|r| r.apart().is_some());
        self.lack = agree.stating().filter(|_| asks).map(|t| t.lack_a_part()).unwrap_or_default();
        let Some(r) = replica.returns() else { return };
        for h in &held {
            if let Some(Some(from)) = h.again {
                r.is_heard_again(h.who, from);
                // Of a game that has ended nothing is noted here for that.
                if h.anew.is_none() {
                    r.was_missed(h.who, from, h.first);
                }
                self.heard.insert(h.who, from);
            }
        }
        if held.is_empty() && self.doing.is_none() {
            // Whoever still lacks somebody's part may drop out before it is in. What they share with this machine then ends before that part, and its states from there are what their return begins with.
            // Not for good: of somebody who never gets to it the way out has decided by then ([`crate::clocks::WHOLE`]), and whoever states nothing any more goes on saying what they said last (@chunks-reviewer).
            if r.apart().is_none() || self.lack.is_empty() {
                self.lacks_since = None;
            }
            if r.apart().is_some() {
                let since = (!self.lack.is_empty()).then(|| *self.lacks_since.get_or_insert(s.now));
                let too_long = since.is_some_and(|at| s.now >= at.plus(crate::clocks::WHOLE));
                if too_long {
                    self.said.push(format!(
                        "regions: the states from before the last return aren't kept any longer, though {} still lacks somebody's part",
                        crate::leave::player(self.lack[0].0)
                    ));
                }
                if since.is_none() || too_long {
                    self.lacks_since = None;
                    r.together();
                }
            }
            self.long = None;
            self.wrong.clear();
            self.heard.clear();
            // What reached a place here may still come to light, and others may still ask.
            if !self.course.as_ref().is_some_and(|c| c.is_needed(s.now))
                && let Some(c) = self.course.take()
            {
                r.forget_before();
                self.are_over(c.over(), s.now);
            }
        }
        self.count_late_words(s.now, walking.trail());
        let side: BTreeSet<MemberKey> =
            now.members.iter().copied().filter(|m| !held.iter().any(|h| h.who == *m && h.again.is_some())).collect();
        for e in apart.events() {
            self.hear(e, now, &side, replica, agree, (&mut *apart, walking.trail()));
        }
        self.give_histories(now, &side, replica, agree, apart, walking.trail());
        self.step_copies(now, replica, apart);
        self.guessed = walking.gave_as_guess();
        if self.doing.is_none() && !self.course.as_ref().is_some_and(Course::looks_back) {
            walking.awaits_nothing();
        }
        self.awaited.clone_from(walking.awaited());
        self.steps = false;
        if !held.is_empty() || self.course.is_some() {
            self.tick(now, &side, replica, agree, (&mut *apart, walking.trail()));
        }
        self.placed = self.course.as_mut().and_then(Course::take_placed).or(self.placed.take());
        let again = self.course.as_ref().and_then(Course::job).filter(|j| j.anew);
        walking.are_worked_out_again(again.map(|j| j.disputed.keys().chain(j.right.keys()).copied().collect()));
        self.go_on(now, replica, agree, apart, walking);
        walking.are_to_be_fetched(self.doing.as_ref().map(|d| (d.job.id, &d.job.fetch)));
        // One that is in already and is worked out once more was right but for a few places, and so is one for places alone.
        walking.is_coming_back(self.doing.as_ref().is_some_and(Doing::is_first));
        if let Some(d) = self.doing.as_ref().filter(|d| d.is_first()) {
            walking.is_put_together_with(d.job.theirs.iter().map(|w| w.who), d.job.apart);
        }
        let left = self.alike.ask(s.linked, s.now, |who, at| {
            let what = ApartOf { of: who, old: None, from: at, ask: ApartAsk::Worked };
            apart.ask(s.line, who, what, s.now)
        });
        self.counts.uncompared += left as u64;
        if let Some(r) = replica.returns() {
            r.others_not_in(self.alike.behind(s.now));
            r.others_may_be_out(self.alike.may_be_out());
            r.others_behind(self.alike.behind(s.now));
            r.puts_words_aside(self.joins_as_of());
        }
        let joined = self.doing.as_ref().map(|d| {
            let worked = match d.stage {
                Stage::Waits => 0,
                Stage::Working { .. } => card::percent(d.job.apart, d.job.as_of.unwrap_or_default(), d.at),
                _ => 100,
            };
            (&d.job.agreed[..], worked)
        });
        let asks = self.course.as_ref().map_or(&[][..], Course::asking);
        self.shown.step(asks, joined, now, self.inline, replica, agree);
    }

    fn tick(
        &mut self,
        now: &Now<'_>,
        side: &BTreeSet<MemberKey>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        (apart, trail): (&mut ApartPlayers, Option<&Trail>),
    ) {
        let s = now.step;
        let present = replica.frame();
        let cfg = Config { me: s.me, hz: f64::from(s.hz), strip: STRIP };
        let beside = self.inline.is_none();
        let course = self.course.get_or_insert_with(|| new_course(cfg, beside));
        let ends = replica.ends();
        // What was noted in the world that they have left says nothing of the one they are in.
        for who in s.linked {
            let Some(gap) = ends.of(who).last() else { continue };
            if let Some(again) = gap.again
                && self.gone_over.insert(*who, again) != Some(again)
            {
                course.has_gone_over(who, gap.last, s.now);
            }
        }
        let (Some(log), Some(r)) = (agree.holds_back(), replica.returns()) else { return };
        // What is stepped again is another history: what is noted of it isn't sure until then. But only from the first of those frames on: a return is planned up to where this history became a mixture or an
        // earlier frame, as in [`Self::may_give`], and what is stepped again after that holds it up no longer.
        let from = r.steps_again_from();
        #[cfg(test)]
        let from = self.odd.steps_from(present).into_iter().chain(from).min();
        if course.job().is_none() && from.is_some_and(|f| holds_up_the_plan(f, log.holds())) {
            course.stands_still(s.now);
            self.steps = true;
            return;
        }
        let here = HereNow {
            trail,
            left: RefCell::default(),
            log,
            r,
            side,
            present,
            steps_from: from,
            now,
            ends,
            guessed: &self.guessed,
            awaited: &self.awaited,
            lack: &self.lack,
            #[cfg(test)]
            unheard: self.unheard,
        };
        #[cfg(test)]
        if self.odd.from.is_some_and(|from| present < from) {
            return;
        }
        let all = course.tick(s.now, s.linked, &here);
        self.lacking.extend(course.take_lacking());
        self.said.extend(course.take_lines().into_iter().map(|l| format!("regions: {l}")));
        let over = course.take_over();
        self.are_over(over, s.now);
        for d in all {
            match d {
                Do::Ask { to, what } => {
                    if matches!(what.ask, ApartAsk::Noted { .. }) {
                        self.notes_wanted.retain(|_, at| s.now < at.plus(NOTES_ARE_LOST));
                        self.notes_wanted.entry((what.of, what.from)).or_insert(s.now);
                    }
                    // Too much is under way with them: soon again.
                    if !apart.ask(s.line, to, what.clone(), s.now)
                        && let Some(c) = &mut self.course
                    {
                        c.noted(to, &what, None, true, s.now);
                    }
                }
                Do::Say { to, of, went } => apart.say(s.line, to, of, went),
                Do::Stays { to, kept } => apart.stays(s.line, to, &kept),
                Do::Work(job) => self.work(*job, now, replica, agree, trail),
                Do::PutIn(job) => match (job.as_of, self.doing.as_mut()) {
                    // It is there already: from here on it is this machine's own world's turn.
                    (Some(_), Some(d)) => {
                        d.job = *job;
                        #[cfg(test)]
                        if self.odd.strange {
                            // What counts for the two ([`Job::counts`]).
                            for g in d.job.given.as_mut().unwrap_or(&mut d.job.reached) {
                                let of = g.disputed.first().copied();
                                // Only what went somewhere is named to anybody, and counts.
                                g.reached.extend(of);
                                g.disputed.extend(of.map(|c| CellKey { c: [c.c[0] + 1_000, c.c[1], c.c[2]], ..c }));
                            }
                        }
                    }
                    _ => {
                        self.takes_in(s, (&job.take.whole, &job.take.runs, None), replica, agree);
                        self.doing = Some(Doing {
                            job: *job,
                            since: s.now,
                            told: 0,
                            at: present,
                            ahead: Some(s.now),
                            waits: None,
                            stage: Stage::Late(present),
                        });
                    }
                },
                Do::Drop(_) => {
                    self.doing = None;
                    self.asks_all_again();
                }
            }
        }
    }

    fn are_over(&mut self, starts: Vec<Starts>, now: HostTime) {
        self.over.extend(starts.into_iter().map(|s| (s, now.plus(COUNTED))));
    }

    /// Whether a word came too late to put a return right by it, or that never went in.
    fn count_late_words(&mut self, now: HostTime, trail: Option<&Trail>) {
        let Some(trail) = trail.filter(|_| !self.over.is_empty() && self.over_next.is_none_or(|at| now >= at)) else {
            return;
        };
        self.over_next = Some(now.plus(Duration::from_secs(1)));
        for (starts, _) in &mut self.over {
            if starts.look(trail.known_before(starts.as_of()), &|who, cell, r| trail.last_by(who, cell, r)) {
                starts.is_counted();
                self.counts.too_late += 1;
                self.said.push(
                    "regions: a late word: a return began a place from an older state than there was".to_string(),
                );
            }
        }
        self.over.retain(|(_, until)| now < *until);
    }

    /// Whether this machine's own history can be had now, which `job` begins with. Not while some of it is stepped again that `job` needs, from before the frame as of which it goes in. One that goes in once more begins with what was kept from before the last
    /// joining: that is there, or never will be.
    fn has_history(&self, r: &dyn Returns, job: &Job, _present: Frame) -> bool {
        #[cfg(test)]
        if self.odd.busy.is_some_and(|until| _present < until) {
            return false;
        }
        job.anew || job.as_of.map_or_else(|| r.has_past(), |to| r.has_past_up_to(to))
    }

    /// Begins a small world, or has it wait. A machine that is behind steps much of the last seconds again, some tenths of a second each time. Whatever was to begin just then came to
    /// nothing, and was tried again only much later (case 44, `NoState`).
    fn work(
        &mut self,
        job: Job,
        now: &Now<'_>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        trail: Option<&Trail>,
    ) {
        self.is_planned(&job, now.step.me, &replica.ends());
        let present = replica.frame();
        if replica.returns().is_some_and(|r| !self.has_history(r, &job, present)) {
            let since = now.step.now;
            let stage = Stage::Waits;
            self.doing = Some(Doing { job, since, told: 0, at: Frame(0), ahead: None, waits: None, stage });
            return;
        }
        self.begin(job, now, replica, agree, trail);
    }

    fn begin(
        &mut self,
        job: Job,
        now: &Now<'_>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        trail: Option<&Trail>,
    ) {
        let s = now.step;
        let newest = newest(s.me, trail, gone(now.members, replica.ends()));
        self.partings = replica.returns().map_or(0, |r| r.partings());
        let present = replica.frame();
        let task = (|| {
            let r = replica.returns()?;
            let (r, until) = (self.has_history(r, &job, present).then_some(r)?, job.as_of?);
            let apart = r.apart().map_or(job.apart, |f| f.min(job.apart));
            let from = r.kept_before(apart)?;
            let entries = agree.holds_back()?.both_sides(from, until, &job.take.runs)?;
            let what = ToWorkOut {
                me: s.me,
                apart,
                until,
                cells: job.work.iter().map(|(c, (f, _))| (*c, *f)).collect(),
                own_only: job.begins_alone(),
                right: job.right.iter().map(|(c, side)| (*c, usize::from(*side == Side::B))).collect(),
                made: job.made.clone(),
                theirs: job.noted.0.clone(),
                copies: job.copies.iter().map(|c| c.0.clone()).collect(),
                begun: if job.copies.is_empty() { begun(&job) } else { BTreeMap::new() },
                for_all: job.for_all.clone(),
                without: job.without.clone(),
                anew: job.anew,
                entries,
                newest,
                stops_open_for: self.stops_open_for(&job),
            };
            Task::new(r.work_out(what).ok()?, self.inline)
        })();
        let Some(task) = task else {
            // Not while its own history is stepped again: then there may be one a moment later.
            let r = replica.returns().filter(|r| self.has_history(&**r, &job, present));
            let none = r.and_then(|r| {
                let apart = r.apart().map_or(job.apart, |f| f.min(job.apart));
                r.kept_before(apart).is_none().then_some(apart)
            });
            self.says_kept(&job, replica);
            let before = self.no_state;
            self.failed(job.id, Failed::NoState, s.now);
            if let Some(apart) = none {
                self.has_no_state(&job, before, apart);
            }
            return;
        };
        self.has_a_state(&job);
        // From this machine's own newest state before that on, not from the first action itself: the states that two keep right after a parting don't end at the
        // same frame, and whoever parted later has some that the other one lacks. Their history would begin at one of those, and nothing here goes with it
        // (@chunks-reviewer).
        let first = job.work.values().map(|(f, _)| (*f).min(job.apart)).min().unwrap_or(job.apart);
        let from = replica.returns().and_then(|r| r.kept_before(first)).unwrap_or(first);
        let places = job.work.keys().map(|c| ((*c, false), from)).collect();
        let needs = needs_of(&job, [BTreeMap::new(), places], &self.not_asked(s.me), s.now);
        self.said.push(format!(
            "regions: a return: {} places to work out, {} to fetch, from step {} up to {}",
            job.work.len(),
            job.fetch.len(),
            job.apart.0,
            job.as_of.unwrap_or_default().0
        ));
        #[cfg(test)]
        self.sizes.push(job.work.len() + job.fetch.len());
        self.long = if job.back { self.long.or(Some(s.now)) } else { None };
        self.moved = Some(s.now);
        self.waited = Waited::default();
        self.waited.begins(&needs, s.now);
        let stage = Stage::Working { task, needs, waits: true };
        self.doing = Some(Doing { job, since: s.now, told: 0, at: Frame(0), ahead: None, waits: None, stage });
    }

    fn not_asked(&self, me: MemberKey) -> BTreeSet<MemberKey> {
        self.wrong.iter().chain(&self.mute).copied().chain([me]).collect()
    }

    /// Whoever wasn't asked any more in this return is asked in the next one.
    fn asks_all_again(&mut self) {
        self.mute.clear();
        self.leaving.clear();
    }

    /// `job` is to be worked out, now or once it can be: by what everybody was in as it was planned (@world-model).
    fn is_planned(&mut self, job: &Job, me: MemberKey, ends: &Ends) {
        let of_now = job.ours.iter().chain(&job.theirs).filter(|w| w.old.is_none() && w.who != me);
        // All of them, as [`Self::is_outdated`] looks at all of them. With the last one alone every return with them was out of date as soon as it was planned, 69 times in one game, and two players were sent out for it.
        self.made_of = of_now.map(|w| (w.who, went_over_at(ends, &w.who))).collect();
    }

    /// Who of those whose histories this return is made of has gone over to another world since it was planned, and had a part in their old one no longer than up to a frame before the one as of which it goes
    /// in. Theirs from before that are gone, and what they did after the end of their part counts for nobody: worked out all the same, it would join a side that isn't there any more. If their part ended
    /// only later, all that they did up to there counts (@chunks-reviewer, @engine-architect).
    fn is_outdated(&self, d: &Doing, ends: &Ends) -> Option<MemberKey> {
        let as_of = d.job.as_of.filter(|_| matches!(d.stage, Stage::Waits | Stage::Working { .. }))?;
        let out = |who: &MemberKey, before: &BTreeSet<Frame>| {
            ends.of(who).iter().any(|g| g.again.is_some_and(|f| !before.contains(&f)) && g.last < as_of)
        };
        self.made_of.iter().find(|(who, before)| out(who, before)).map(|(who, _)| *who)
    }

    /// Whoever's part of the world has ended is on their way into another one, or gone. After [`LEAVES`] nothing is asked of them any more, nor waited for: they answer only once they are there, which may
    /// take minutes. Until then they may, and of a slow player it may be all that is known of what they did last (@engine-architect).
    fn leave_out_those_who_leave(&mut self, stage: &mut Stage, ends: &Ends, now: HostTime) {
        let Stage::Working { needs, .. } = stage else { return };
        for who in self.made_of.keys() {
            if ends.of(who).last().is_none_or(|g| g.again.is_some()) {
                self.leaving.remove(who);
            } else if now >= self.leaving.entry(*who).or_insert(now).plus(LEAVES) && self.mute.insert(*who) {
                self.said.push(format!(
                    "regions: player {} isn't asked for their history any more in this return: their part of the world has ended, and they aren't in another one yet",
                    alike::short(who)
                ));
            }
        }
        needs.retain(|n| !self.leaving.contains_key(&n.what.of) || !self.mute.contains(&n.what.of));
    }

    fn failed(&mut self, id: u32, why: Failed, now: HostTime) {
        self.counts.failed += 1;
        self.said.push(format!("regions: a return came to nothing for now: {why:?}"));
        self.doing = None;
        self.scripts = if why == Failed::Scripts { self.scripts + 1 } else { 0 };
        // What becomes of a job for places says nothing of a return ([`Self::is_open`]).
        let of_return = self.course.as_ref().and_then(Course::job).is_none_or(|j| j.id != id || is_return(j));
        self.no_state.take_if(|_| of_return);
        self.open.take_if(|_| of_return && why != Failed::Open);
        self.asks_all_again();
        let did = match why {
            Failed::Scripts => Did::Cant,
            Failed::NoState | Failed::Open => Did::Open,
            Failed::Refused => Did::Gone,
        };
        if let Some(c) = &mut self.course {
            c.did(id, did, now);
            if !c.waits_for_their_word().is_empty() {
                self.scripts = 0;
            }
        }
    }

    /// It was worked out, or nearly, and doesn't go in for these guesses. The log says which, where they lie and why. The first time the places they were in are for somebody else, and the rest is planned
    /// anew at once: the same plan comes to the same each time (case 46, `l46-1001b`: a player didn't get in for 20 minutes, and nothing said why). The second time for one of the same this return is given up
    /// ([`Self::cant_work`]), but if there are fewer of them, and there are places to leave out for the rest.
    fn is_open(&mut self, job: &Job, open: Vec<StillOpen>, now: HostTime) {
        self.said.push(says_open(&open));
        if !is_return(job) {
            // There is no other side that could take a place, and it says nothing of a return (@chunks-reviewer).
            return self.comes_to_nothing_open(job.id, now);
        }
        let without: BTreeSet<CellKey> = open.iter().flat_map(|o| &o.without).copied().collect();
        // Since when it is one differs from one try to the next, where it became one on the way.
        let of = open.into_iter().map(|o| (o.id, o.lies)).collect();
        let is = OpenFor { apart: job.apart, of };
        let times = self.open.take().filter(|(was, _)| is.is_again(was)).map_or(1, |(was, times)| {
            let goes_on = is.is_less(&was) && !without.is_empty();
            times + u32::from(!goes_on)
        });
        self.open = Some((is, times));
        if without.is_empty() || times > 1 {
            self.comes_to_nothing_open(job.id, now);
        } else {
            self.begins_without(job.id, without, now);
        }
    }

    /// It stopped at step `at`, before it was worked out, since these would never end; it had been under way since `since`. The places they are in are for somebody else, and the rest is planned anew at once. That is no
    /// return that didn't go in ([`Self::cant_work`]): two of these may come within a minute, and nobody is to be sent out sooner for that (@engine-architect). If all leave a place to the others, one of them works it
    /// out with what there is ([`Job::for_all`]).
    ///
    /// But not all the time ([`EARLY`]): of a place that was left already nothing more can be left, and the same plan would stop in the same place again, without an end and without anything that counts
    /// (@chunks-reviewer).
    fn stops_early(&mut self, job: &Job, (at, since): (Frame, HostTime), open: Vec<StillOpen>, now: HostTime) {
        let lies = open.first().and_then(|o| o.lies);
        let times = self.early.entry(job.parted).or_default();
        *times += 1;
        self.said.push(format!(
            "regions: a return stopped early ({times} of {EARLY}), at step {} of {}, after {:.1} s, for the place of level {} at {:?}",
            at.0,
            job.as_of.unwrap_or_default().0,
            (now.0 - since.0) as f64 / 1e9,
            lies.map_or(0, |c| c.level),
            lies.map(|c| c.c)
        ));
        self.said.push(says_open(&open));
        let without: BTreeSet<CellKey> = open.into_iter().flat_map(|o| o.without).collect();
        if without.is_empty() {
            self.comes_to_nothing_open(job.id, now);
        } else {
            self.begins_without(job.id, without, now);
        }
    }

    /// After how many frames as a guess something stops the small world of `job` ([`ToWorkOut::stops_open_for`]). Without another side there is nobody a place could be left to, and it goes to the end.
    fn stops_open_for(&self, job: &Job) -> Option<u64> {
        let times = self.early.get(&job.parted).copied().unwrap_or(0);
        (is_return(job) && times < EARLY).then_some(OPEN_FOR)
    }

    fn comes_to_nothing_open(&mut self, id: u32, now: HostTime) {
        if let Some(c) = self.course.as_mut().filter(|c| c.is_putting_in()) {
            // Nothing was taken in yet, so all of it is tried again.
            c.begin_again(now);
        }
        self.failed(id, Failed::Open, now);
    }

    /// It can't begin with these here. They are for somebody else, and the rest is planned anew at once: with the same plan it would come to nothing each time.
    fn begins_without(&mut self, id: u32, places: BTreeSet<CellKey>, now: HostTime) {
        self.counts.failed += 1;
        self.said.push(format!(
            "regions: a return can't begin in {} places with what this player had there, the first {:?}: it is planned anew without them",
            places.len(),
            places.first()
        ));
        self.doing = None;
        self.asks_all_again();
        if let Some(c) = &mut self.course {
            c.cant_begin(id, places, now);
        }
    }

    /// What is under way goes on.
    fn go_on(
        &mut self,
        now: &Now<'_>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        apart: &mut ApartPlayers,
        walking: &mut Walking,
    ) {
        let s = now.step;
        let Some(mut d) = self.doing.take() else { return };
        if matches!(d.stage, Stage::Waits | Stage::Working { .. }) {
            let ends = replica.ends();
            if let Some(who) = self.is_outdated(&d, &ends) {
                self.counts.failed += 1;
                let on = |f: Option<Frame>| f.map_or_else(|| "over".into(), |f| format!("on from {}", f.0));
                let all: Vec<String> =
                    ends.of(&who).iter().map(|g| format!("{} ({})", g.last.0, on(g.again))).collect();
                let knew: Vec<u64> = self.made_of.get(&who).into_iter().flatten().map(|f| f.0).collect();
                self.said.push(format!(
                    "regions: player {} has gone over to another world, so this return is planned anew: their part ended with {}, and it was planned with them on from {knew:?}",
                    alike::short(&who),
                    all.join(", ")
                ));
                self.asks_all_again();
                if let Some(c) = &mut self.course {
                    c.is_outdated(s.now);
                }
                return;
            }
            self.leave_out_those_who_leave(&mut d.stage, &ends, s.now);
        }
        if matches!(d.stage, Stage::Waits) {
            let present = replica.frame();
            let has = replica.returns().is_none_or(|r| self.has_history(r, &d.job, present));
            // Whoever is so far behind that it never can be had is told that it came to nothing.
            if has || s.now >= d.since.plus(LONG) {
                return self.begin(d.job, now, replica, agree, walking.trail());
            }
            self.doing = Some(d);
            return;
        }
        if s.now > d.since.plus(LONG * (d.told + 1)) {
            d.told += 1;
            let (secs, at) = (LONG.as_secs() * u64::from(d.told), d.is_at(&*replica));
            self.said.push(format!("regions: a return has been under way for {secs} s: {at}"));
        }
        let id = d.job.id;
        let theirs: BTreeSet<MemberKey> = d.job.theirs.iter().map(|w| w.who).collect();
        let to = d.job.as_of.unwrap_or(replica.frame());
        if matches!(d.stage, Stage::Working { .. }) {
            #[cfg_attr(not(test), expect(unused_mut))]
            let mut came = self.work_on(&mut d, s, apart);
            #[cfg(test)]
            if self.odd.scripted && matches!(came, Ok(Some(_))) && !d.job.work.is_empty() {
                came = Err(Failed::Scripts);
            }
            match came {
                Err(e) => {
                    if e == Failed::Open {
                        let open = std::mem::take(&mut self.still_open);
                        // It stops on the way also for a place that nobody has as of then: with the same plan it always would.
                        let nobody_has = open.iter().any(|o| o.why == OpenWhy::NobodyHas);
                        return if nobody_has || !is_return(&d.job) {
                            self.is_open(&d.job, open, s.now)
                        } else {
                            self.stops_early(&d.job, (d.at, d.since), open, s.now)
                        };
                    }
                    let cant = std::mem::take(&mut self.cant_begin);
                    if e == Failed::NoState && cant.is_empty() {
                        self.says_kept(&d.job, replica);
                    }
                    return if cant.is_empty() {
                        self.failed(id, e, s.now)
                    } else {
                        self.begins_without(id, cant, s.now)
                    };
                }
                Ok(None) => {}
                Ok(Some(went)) => {
                    if let Some(c) = &mut self.course {
                        c.went(id, went);
                        c.did(id, Did::Worked, s.now);
                    }
                    d.stage = match d.stage {
                        Stage::Working { mut task, .. } => {
                            task.tell(Tell::Joined);
                            Stage::There { task, joined: None }
                        }
                        same => same,
                    };
                }
            }
            self.doing = Some(d);
            return;
        }
        d.stage = match d.stage {
            // As it was left above.
            same @ (Stage::Waits | Stage::Working { .. }) => same,
            Stage::There { mut task, mut joined } => {
                for f in task.listen() {
                    match f {
                        Heard::Joined(c) => {
                            joined = Some(c.into_iter().filter(|c| !d.job.work.contains_key(c)).collect());
                        }
                        // It shows as soon as it is to be put together.
                        Heard::Failed(_) => joined = Some(BTreeSet::new()),
                        _ => {}
                    }
                }
                let kept = joined.as_ref().is_some_and(|c| self.shown.has_kept(&d.job.agreed, c, s.now));
                // Only once the course says so: whoever was away once more meanwhile isn't in it.
                let puts_in = kept && self.course.as_ref().is_some_and(Course::is_putting_in);
                let puts_in = puts_in && self.own_kept.is_ready(&d.job, now, self.inline.is_some(), &mut *replica);
                let own = replica.returns().filter(|_| puts_in).and_then(|r| {
                    // Once more it goes into the world from before the first time.
                    r.own_until(to, &*agree, d.job.keep, d.job.anew)
                });
                match own {
                    Some(own) => {
                        let none = BTreeMap::new();
                        let j = Join { theirs: &theirs, from: d.job.apart, to, entries: &none };
                        let old = walking.nobody_gives(&j, s, &d.job.fetch, replica.frame());
                        walking.wait(true);
                        task.tell(Tell::Join(own, d.job.fetch.difference(&old).copied().collect(), d.job.gone()));
                        Stage::Joining { task, old }
                    }
                    // What it began with may be gone. Then one that went in before stays as it is, and any other is tried again.
                    None if puts_in && s.now > d.waits.get_or_insert(s.now).plus(4 * LONG) => {
                        if let Some(c) = &mut self.course {
                            c.begin_again(s.now);
                        }
                        return self.failed(id, Failed::NoState, s.now);
                    }
                    None => Stage::There { task, joined },
                }
            }
            Stage::Joining { mut task, old } => {
                let mut stage = None;
                for f in task.listen() {
                    match f {
                        Heard::Together(together, came) => stage = Some((together, came)),
                        Heard::CantBegin(places) => {
                            walking.wait(false);
                            return self.begins_without(id, places, s.now);
                        }
                        Heard::Open(open) => {
                            walking.wait(false);
                            return self.is_open(&d.job, open, s.now);
                        }
                        Heard::Failed(e) => {
                            walking.wait(false);
                            // Nothing was taken in yet, so all of it is tried again.
                            if let Some(c) = &mut self.course {
                                c.begin_again(s.now);
                            }
                            return self.failed(id, e, s.now);
                        }
                        _ => {}
                    }
                }
                match (stage, agree.holds_back().is_some()) {
                    (Some((together, came)), true) => {
                        // From here on there is no way back: the log has everybody's actions.
                        if let Some(own) = crate::api::snapshot_of(&*replica) {
                            self.counts.looks_for = self.missing.goes_in(&d.job, (&s.me, s.steps_before), &own) as u64;
                        }
                        self.takes_in(s, (&d.job.take.whole, &d.job.take.runs, Some(to)), replica, agree);
                        d.ahead = Some(s.now);
                        let root = start(&together, &d.job, s, replica, agree);
                        Stage::GoingOn { together, root, old, came }
                    }
                    _ => Stage::Joining { task, old },
                }
            }
            Stage::GoingOn { together, root, old, came } => {
                match root.and_then(|root| replica.returns()?.is_in(root)) {
                    Some(true) => {
                        let kept = agree.kept_from();
                        let mut entries = agree
                            .holds_back()
                            .and_then(|log| log.both_sides(d.job.apart, to.min(kept), &[]))
                            .unwrap_or_default();
                        entries.retain(|_, all| !all.is_empty());
                        let j = Join { theirs: &theirs, from: d.job.apart, to, entries: &entries };
                        walking.join(&j, &old, once_more(&d.job, s), &worked_here(&d.job, s), s, &*replica, &*agree);
                        walking.large_are_guesses(d.job.fetch.difference(&old).copied(), s.now);
                        // Also what nobody gave any more as it went in, and stands as it was.
                        let theirs = d.job.fetch.iter().filter(|c| d.job.right.get(*c) == Some(&Side::B)).copied();
                        walking.awaits(theirs.collect(), &j, d.job.anew);
                        walking.wait(false);
                        let now = crate::api::snapshot_of(&*replica);
                        if let Some((n, line)) = now.and_then(|w| self.missing.is_in(&w, replica.frame(), s.now)) {
                            self.counts.missing += n as u64;
                            self.said.push(line);
                        }
                        let all = d.job.ours.iter().chain(&d.job.theirs).filter(|w| w.old.is_none() && w.who != s.me);
                        // Without an edit nobody says who worked it out, and the statements compare it.
                        let all = all.filter(|_| d.job.without.is_empty());
                        self.tell_dropped(&came.dropped);
                        self.tell_nobody_had(&came.nobody_had);
                        // Whoever else is here may have theirs still ahead. One that is worked out once more, or is for places alone, brings no more than others may have by now.
                        let first = !d.job.anew && !d.job.is_for_places();
                        let others = s.linked.iter().copied().filter(|m| first && *m != s.me);
                        self.alike.is_in(to, came.worked, all.map(|w| w.who).collect(), others, s.now);
                        // Only where it is about places that this player is in.
                        if !d.job.is_for_places()
                            && !d.job.anew
                            && d.job.work.keys().chain(&d.job.fetch).any(|c| s.all.has(&s.me, c))
                        {
                            let who = d.job.theirs.iter().map(|w| w.who).collect();
                            self.news = Some(told::News { own: d.job.back, who, lost: came.lost });
                        }
                        return self.is_in(&d.job, replica, s.now);
                    }
                    Some(false) => Stage::GoingOn { together, root, old, came },
                    None => {
                        self.counts.again += 1;
                        let root = start(&together, &d.job, s, replica, agree);
                        Stage::GoingOn { together, root, old, came }
                    }
                }
            }
            Stage::Late(f) => {
                let steps = replica.returns().is_none_or(|r| r.steps_again());
                if replica.frame() > f && !steps {
                    self.counts.late += 1;
                    return self.is_in(&d.job, replica, s.now);
                }
                Stage::Late(f)
            }
        };
        self.doing = Some(d);
    }

    /// The small world gets what it lacks, and steps on. Where things went in it, once it is there.
    fn work_on(
        &mut self,
        d: &mut Doing,
        s: &Step<'_>,
        apart: &mut ApartPlayers,
    ) -> Result<Option<Vec<BTreeSet<CellKey>>>, Failed> {
        let Stage::Working { task, needs, waits } = &mut d.stage else { return Ok(None) };
        ask(needs, s, &self.linked, apart);
        if *waits && needs.is_empty() {
            self.waited.ends(s.now);
            task.tell(Tell::Go);
            *waits = false;
        }
        let mut there = None;
        for f in task.listen() {
            match f {
                Heard::At(f) => {
                    d.at = f;
                    self.moved = Some(s.now);
                }
                Heard::Joined(_) | Heard::Together(..) | Heard::Version(_) => {}
                Heard::Lacks { mut places, things } => {
                    // Where they lay on either side.
                    for c in things.iter().filter_map(|x| d.job.lay.get(x)).flatten() {
                        places.iter_mut().for_each(|p| _ = p.insert((*c, false), d.job.apart));
                    }
                    let new = needs_of(&d.job, places, &self.not_asked(s.me), s.now);
                    self.waited.begins(&new, s.now);
                    needs.extend(new);
                    *waits = true;
                }
                Heard::There(went) => {
                    self.said.push(self.waited.says());
                    there = Some(went);
                }
                Heard::Wrong(who) => {
                    self.counts.wrong += 1;
                    self.wrong.insert(who);
                }
                Heard::CantBegin(places) => {
                    self.cant_begin = places;
                    return Err(Failed::NoState);
                }
                Heard::Open(open) => {
                    self.still_open = open;
                    return Err(Failed::Open);
                }
                Heard::Failed(e) => return Err(e),
            }
        }
        Ok(there)
    }

    /// Changes that this return leaves out never go without a word: what was done on purpose each by itself, as far as the line goes.
    fn tell_dropped(&mut self, dropped: &[LeftOut]) {
        self.counts.dropped += dropped.len() as u64;
        let mut by: BTreeMap<MemberKey, Vec<&LeftOut>> = BTreeMap::new();
        dropped.iter().for_each(|d| by.entry(d.who).or_default().push(d));
        for (who, all) in by {
            let things: BTreeSet<pe_seams::ObjectId> = all.iter().map(|d| d.thing).collect();
            let edits: Vec<String> = all
                .iter()
                .filter_map(|d| Some(format!("step {}: {} {:032x}", d.at.0, d.edit?, d.thing.to_u128())))
                .collect();
            self.said.push(format!(
                "regions: a return left out {} changes of {} on {} things in places that both sides had begun: {:?}; {} of them edits: {:?}",
                all.len(),
                crate::leave::player(who),
                things.len(),
                things.iter().take(8).collect::<Vec<_>>(),
                edits.len(),
                edits.iter().take(12).collect::<Vec<_>>()
            ));
        }
    }

    /// Whoever got an answer for one of these places has something else there, and if neither of the two is in it, nobody notices (@engine-architect).
    fn tell_nobody_had(&mut self, places: &BTreeSet<CellKey>) {
        if !places.is_empty() {
            self.said.push(format!(
                "regions: a return: nobody gave {} places as they were when the two sides parted, so they begin with whatever anybody has of them: {:?}",
                places.len(),
                places.iter().take(8).collect::<Vec<_>>()
            ));
        }
    }

    fn is_in(&mut self, job: &Job, replica: &mut dyn Replica, now: HostTime) {
        self.counts.joined += 1;
        self.long = None;
        (self.scripts, self.no_state, self.open) = (0, None, None);
        self.asks_all_again();
        self.said.push(format!(
            "regions: a return is in: {} players' actions since step {}",
            job.theirs.len(),
            job.apart.0
        ));
        self.own_kept.is_in(job.id);
        if !job.one_stays.is_empty() && !job.gave_up && job.follows.is_empty() {
            self.said.push(format!(
                "regions: one version stays in {} places where both sides did something",
                job.one_stays.len()
            ));
        }
        if job.gave_up {
            self.said.push(format!(
                "regions: it couldn't be worked out: one version stays in {} places where both sides did something",
                job.one_stays.len()
            ));
        }
        if !job.follows.is_empty() {
            self.said.push(format!(
                "regions: somebody couldn't work it out: their version stays in {} places where both sides did something",
                job.follows.len()
            ));
        }
        if !job.nowhere.is_empty() {
            self.said.push(format!(
                "regions: something went to {} places that this machine hasn't got, and is in nobody's world now",
                job.nowhere.len()
            ));
        }
        if let Some(r) = replica.returns() {
            if let Some(at) = job.as_of.filter(|_| !job.keep && !job.anew && !job.is_for_places()) {
                r.shares_up_to(at, self.partings);
            }
            job.take.whole.iter().for_each(|m| r.is_together(m));
        }
        if let Some(c) = &mut self.course {
            let before = c.counts.begun_again;
            c.did(job.id, Did::Swapped, now);
            if c.counts.begun_again > before {
                self.counts.begun_again += 1;
                self.said.push(
                    "regions: a place had begun from an older state than there was: the return went in once more"
                        .to_string(),
                );
            }
        }
    }

    fn hear(
        &mut self,
        e: ApartEvent,
        now: &Now<'_>,
        side: &BTreeSet<MemberKey>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        (apart, trail): (&mut ApartPlayers, Option<&Trail>),
    ) {
        let s = now.step;
        match e {
            ApartEvent::Wanted { asker, re, what } => {
                let (holds, whole) = agree.holds_back().map_or((None, None), |h| (h.holds(), h.side_here_to()));
                let mut sign = |words: &[u8]| agree.carries()?.sign_given(words);
                let newest = match what.ask {
                    ApartAsk::Past { .. } => newest(s.me, trail, gone(now.members, replica.ends())),
                    _ => Newest::default(),
                };
                let r = replica.returns().map(|r| &*r);
                if self.gives_beside() && self.may_give(&what, s.me, r, (holds.clone(), whole)).is_ok() {
                    match what.ask {
                        ApartAsk::Past { .. } => return self.giving.add((asker, re), what),
                        // Apart from the histories: nobody can plan before they are there.
                        ApartAsk::Noted { .. } => return self.giving_notes.add((asker, re), what),
                        ApartAsk::Worked | ApartAsk::Copy { .. } => {}
                    }
                }
                let why = self.why_not_yet(&what, r, (holds.is_some(), whole));
                let is_worked = matches!(what.ask, ApartAsk::Worked) && what.of == s.me && what.old.is_none();
                let (mut word, bytes) = self.give(&what, s, side, (r, &newest), (holds, whole), &mut sign);
                if is_worked {
                    let held = agree.holds_back().is_some_and(|h| is_to_go_in(&h.held_back(), &asker));
                    if matches!(word, Word::NotYet) && self.is_through(held) {
                        word = Word::Not;
                    }
                    self.alike.is_told(asker, matches!(word, Word::NotYet), s.now);
                }
                let why = matches!(word, Word::NotYet).then_some(why);
                if let Some(from) = self.is_told(asker, &what, why, s)
                    && let Some(r) = replica.returns()
                {
                    r.is_asked_since(&asker, from);
                }
                self.counts.given += u64::from(matches!(word, Word::Here(_)));
                apart.give(s.line, (asker, re), word, bytes);
            }
            ApartEvent::Came { by, what, said, bytes } => {
                let words = signed_bytes(s.line, &what, &said.holds, &bytes);
                let sig = <[u8; 64]>::try_from(&said.sig[..]).ok().map(Signature);
                let signed =
                    sig.is_some_and(|sig| agree.carries().is_some_and(|c| c.is_signed(&what.of, &words, &sig)));
                if !signed {
                    self.counts.wrong += 1;
                }
                match &what.ask {
                    ApartAsk::Noted { .. } => {
                        let began = std::time::Instant::now();
                        let noted = Noted::from_bytes(&bytes).filter(|_| signed).map(|n| (said.holds, n));
                        if let Some(at) = self.notes_wanted.remove(&(what.of, what.from)) {
                            self.said.push(format!(
                                "regions: the notes of {} since frame {} are here, {} bytes, {:.1} s after they were first asked for; {} places, read in {:.1} ms",
                                crate::leave::player(what.of),
                                what.from.0,
                                bytes.len(),
                                (s.now.0 - at.0) as f64 / 1.0e9,
                                noted.as_ref().map_or(0, |(_, n)| n.boxes.count() + n.present.len() as u64),
                                began.elapsed().as_secs_f64() * 1_000.0
                            ));
                        }
                        if let Some(c) = &mut self.course {
                            c.noted(by, &what, noted, false, s.now);
                        }
                    }
                    ApartAsk::Past { to, .. } => {
                        // A history that became a mixture before that isn't the one that was sorted by.
                        let mixed = said.holds.until.is_some_and(|u| u < *to && !said.holds.stopped);
                        self.counts.bytes += bytes.len() as u64;
                        self.past(&what, (signed && !mixed).then_some(bytes), false, s.now);
                    }
                    ApartAsk::Worked if signed && self.alike.is_only_in(by, what.from) => {}
                    ApartAsk::Worked => match self.alike.came(by, what.from, if signed { &bytes } else { &[0] }) {
                        Some(cells) => {
                            self.counts.compared += 1;
                            if !cells.is_empty() {
                                self.counts.unlike += 1;
                                self.said.push(alike::line(&by, what.from, &cells));
                            }
                        }
                        None => self.counts.wrong += u64::from(signed),
                    },
                    // Its hash says whether it is the right one, whoever signed it.
                    ApartAsk::Copy { cell, hash } => {
                        self.counts.bytes += bytes.len() as u64;
                        if let Some(which) = self.copies.named(cell, what.from.0, hash) {
                            self.counts.wrong += self.copies.came(by, which, bytes);
                        }
                    }
                }
            }
            ApartEvent::Copies { by, got, copies } => {
                for Offered { cell, hash, step, bytes } in copies {
                    let which = (cell, Copied { hash, step }, bytes);
                    if got {
                        self.offers.is_got(by, &which);
                    } else if self.offers.is_offered(by, which, s.now) {
                        self.copies.want(&which);
                    }
                }
            }
            // Whoever has nothing to join answers too, or they would be waited for.
            ApartEvent::Went { by, of, went } => {
                let cfg = Config { me: s.me, hz: f64::from(s.hz), strip: STRIP };
                let beside = self.inline.is_none();
                self.course.get_or_insert_with(|| new_course(cfg, beside)).heard(by, of, went, s.now);
            }
            ApartEvent::Stays { by, kept } => {
                let cfg = Config { me: s.me, hz: f64::from(s.hz), strip: STRIP };
                let beside = self.inline.is_none();
                self.course.get_or_insert_with(|| new_course(cfg, beside)).heard_kept(by, kept);
            }
            ApartEvent::CantBuild { by, scripts } => self.cant_build.push((by, scripts)),
            ApartEvent::TooMany { what, .. } => self.fewer(&what, s.now),
            ApartEvent::DidntCome { by, what, later } => match what.ask {
                ApartAsk::Noted { .. } => {
                    if let Some(c) = &mut self.course {
                        c.noted(by, &what, None, later, s.now);
                    }
                }
                ApartAsk::Past { .. } => self.past(&what, None, later, s.now),
                ApartAsk::Copy { cell, hash } => {
                    if let Some(which) = self.copies.named(&cell, what.from.0, &hash) {
                        self.copies.didnt_come(by, &which, later, s.now);
                    }
                }
                ApartAsk::Worked => {
                    // They put it in as of another frame, or somebody else's history.
                    if self.alike.didnt_come(by, what.from, later, s.now) {
                        self.counts.uncompared += 1;
                        self.said.push(alike::not_compared(&by, what.from));
                    }
                }
            },
        }
    }

    /// Nobody gives a history of all these places at once: each half of them is asked for by itself. An answer may only have been too long, and without it a full home wouldn't be put together at all.
    fn fewer(&mut self, what: &ApartOf, now: HostTime) {
        let Some(Doing { stage: Stage::Working { needs, .. }, .. }) = &mut self.doing else { return };
        let Some(i) = needs.iter().position(|n| n.what == *what && n.next.is_none()) else { return };
        let ApartAsk::Past { to, cubes } = &what.ask else { return };
        let side = needs.swap_remove(i).side;
        for some in cubes.chunks(cubes.len().div_ceil(2).max(1)) {
            let what = ApartOf { ask: ApartAsk::Past { to: *to, cubes: some.to_vec() }, ..what.clone() };
            needs.push(Need { side, what, next: Some(now), until: now.plus(WITHIN) });
        }
    }

    /// Of a history that was asked for this came, or nothing does; `later`: it may still.
    fn past(&mut self, what: &ApartOf, bytes: Option<Bytes>, later: bool, now: HostTime) {
        let Some(Doing { stage: Stage::Working { task, needs, .. }, .. }) = &mut self.doing else { return };
        let Some(i) = needs.iter().position(|n| n.what == *what && n.next.is_none()) else { return };
        if later && now < needs[i].until {
            needs[i].next = Some(now.plus(AGAIN));
            return;
        }
        let need = needs.swap_remove(i);
        if let Some(bytes) = bytes {
            self.moved = Some(now);
            task.tell(Tell::Give(need.side, what.of, bytes));
        } else if now >= need.until {
            // What of theirs hasn't gone out yet isn't asked for any more either.
            needs.retain(|n| n.what.of != what.of || n.next.is_none());
            self.mute.insert(what.of);
        }
    }

    /// What this machine says to somebody who asks for its notes or its history. `holds`: what its world holds, if that is known; and `whole`, up to where all that its
    /// side did is here ([`pe_seams::holding::HoldsBack::side_here_to`]).
    fn give(
        &self,
        what: &ApartOf,
        s: &Step<'_>,
        side: &BTreeSet<MemberKey>,
        (r, newest): (Option<&dyn Returns>, &Newest),
        (holds, whole): (Option<Holds>, Option<Frame>),
        sign: &mut dyn FnMut(&[u8]) -> Option<Signature>,
    ) -> (Word, Bytes) {
        let not = |w: Word| (w, Bytes::new());
        // It is of a time before anything here, so it doesn't matter what this world holds or is about to take in.
        if let ApartAsk::Copy { cell, hash } = &what.ask {
            let which = self.copies.named(cell, what.from.0, hash).filter(|_| what.of == s.me && what.old.is_none());
            let bytes = which.and_then(|w| self.copies.get(&w));
            let Some(bytes) = bytes.cloned() else { return not(Word::Not) };
            let holds = Holds::default();
            return match sign(&signed_bytes(s.line, what, &holds, &bytes)) {
                Some(sig) => (Word::Here(Said { holds, sig: sig.0.to_vec() }), bytes),
                None => not(Word::Not),
            };
        }
        // Nor does what a return came to, which is kept with its frame: whoever asks passes over what this player tells until they know that it is in, so it doesn't wait until nothing is stepped again.
        if matches!(what.ask, ApartAsk::Worked) && what.of == s.me && what.old.is_none() {
            if let Some(bytes) = self.alike.give(what.from) {
                return said(s.line, what, Holds::default(), Some(bytes), sign);
            }
            if self.alike.is_past(what.from) {
                return not(Word::Not);
            }
        }
        let (r, holds, reaches) = match self.may_give(what, s.me, r, (holds, whole)) {
            Ok(all) => all,
            Err(word) => return not(word),
        };
        let bytes = match &what.ask {
            #[cfg(test)]
            ApartAsk::Noted { .. } if self.odd.mute => return not(Word::Not),
            ApartAsk::Noted { .. } => {
                // As beside the game ([`Self::give_histories`]): they can be there later. "Not" is for good, and the return would go on without them (@diverge-eng).
                let Some(n) = r.noted(what.from, side) else { return not(Word::NotYet) };
                Noted { reaches: n.reaches.min(reaches), ..n }.to_bytes()
            }
            ApartAsk::Past { to, cubes } => r.give_past(&s.me, cubes, (what.from, *to), newest),
            // It isn't in yet, or may be put in as of another frame.
            ApartAsk::Worked if self.doing.is_some() || self.course.is_some() => return not(Word::NotYet),
            ApartAsk::Worked | ApartAsk::Copy { .. } => None,
        };
        said(s.line, what, holds, bytes, sign)
    }

    /// The history and the notes that were gathered since the last tick go out, and the next ones begin. What this machine keeps is copied for them only then, so never for two of a kind in one tick.
    fn give_histories(
        &mut self,
        now: &Now<'_>,
        side: &BTreeSet<MemberKey>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        apart: &mut ApartPlayers,
        trail: Option<&Trail>,
    ) {
        let s = now.step;
        for (asker, what, holds, bytes) in [self.giving.gathered(), self.giving_notes.gathered()].into_iter().flatten()
        {
            let mut sign = |words: &[u8]| agree.carries()?.sign_given(words);
            let (word, bytes) = said(s.line, &what, holds, bytes, &mut sign);
            if matches!((&what.ask, &word), (ApartAsk::Noted { .. }, Word::Here(_))) {
                self.said.push(format!(
                    "regions: {} gets this player's notes since frame {}, {} bytes, put together in {:.1} s",
                    crate::leave::player(asker.0),
                    what.from.0,
                    bytes.len(),
                    (s.now.0 - self.notes_since.0) as f64 / 1.0e9
                ));
            }
            self.is_told(asker.0, &what, None, s);
            self.counts.given += u64::from(matches!(word, Word::Here(_)));
            apart.give(s.line, asker, word, bytes);
        }
        for (asker, what) in [self.giving.next(s.linked), self.giving_notes.next(s.linked)].into_iter().flatten() {
            let (holds, whole) = agree.holds_back().map_or((None, None), |h| (h.holds(), h.side_here_to()));
            let newest = newest(s.me, trail, gone(now.members, replica.ends()));
            let r = replica.returns().map(|r| &*r);
            // Since it was asked for this machine may have put a return in, and be stepping it up to the present.
            let begins = self.may_give(&what, s.me, r, (holds, whole)).and_then(|(r, holds, reaches)| {
                let gathers = match &what.ask {
                    ApartAsk::Past { to, cubes } => r.gives_past(&s.me, cubes, (what.from, *to), &newest),
                    #[cfg(test)]
                    ApartAsk::Noted { .. }
                        if self.odd.notes_late
                            && self.told_not_yet.get(&asker.0).is_none_or(|told| told.noted.is_none()) =>
                    {
                        None
                    }
                    ApartAsk::Noted { .. } => r.gives_noted(what.from, side).map(|noted| -> GivesPast {
                        Box::new(move || {
                            noted().and_then(|n| Noted { reaches: n.reaches.min(reaches), ..n }.to_bytes())
                        })
                    }),
                    ApartAsk::Worked | ApartAsk::Copy { .. } => None,
                };
                // Notes that this machine can't give now it can give later. "Not" is for good.
                let word = if matches!(what.ask, ApartAsk::Noted { .. }) { Word::NotYet } else { Word::Not };
                Ok((gathers.ok_or(word)?, holds))
            });
            match begins {
                Ok((gathers, holds)) => {
                    // Nobody can plan before the notes are there, so those don't wait for a core that has nothing else to do.
                    let notes = matches!(what.ask, ApartAsk::Noted { .. });
                    if notes {
                        self.notes_since = s.now;
                    }
                    let giving = if notes { &mut self.giving_notes } else { &mut self.giving };
                    giving.begin(asker, what, holds, gathers, !notes);
                }
                Err(word) => {
                    // Counted like any other, or it would never be time to begin to note for them, and nobody would see that they wait for it (@physics-2).
                    let why = matches!(word, Word::NotYet).then(|| "they can't be put together here now".to_string());
                    if let Some(from) = self.is_told(asker.0, &what, why, s)
                        && let Some(r) = replica.returns()
                    {
                        r.is_asked_since(&asker.0, from);
                    }
                    apart.give(s.line, asker, word, Bytes::new());
                }
            }
        }
    }

    /// Whether what is given to others is put together on a thread: not in the tick, or everything stands still here for as long as it takes.
    fn gives_beside(&self) -> bool {
        #[cfg(test)]
        if self.odd.mute {
            return false;
        }
        self.inline.is_none()
    }

    /// For the log, should the answer be "not yet": what holds it up here ([`Self::may_give`]).
    fn why_not_yet(&self, what: &ApartOf, r: Option<&dyn Returns>, (known, whole): (bool, Option<Frame>)) -> String {
        let Some(r) = r else { return "there is no world to say it of".into() };
        let reached = r.reached();
        let from = r.steps_again_from();
        #[cfg(test)]
        let from = self.odd.steps_from(reached).into_iter().chain(from).min();
        if self.is_ahead() {
            "this player's own return is going in".into()
        } else if let Some(from) = from {
            format!("something is being stepped again here from frame {} on", from.0)
        } else if !known {
            "it isn't known what this world holds".into()
        } else if whole.is_none_or(|w| w.min(reached) < what.from) {
            format!(
                "all of this side's is here only up to {:?}, and this game has come to {}",
                whole.map(|w| w.0),
                reached.0
            )
        } else {
            "it reaches further than what is here".into()
        }
    }

    /// Whoever asks for notes and hears "not yet" can't plan their return. So it is said here why, at first, whenever it is for another reason, and every [`TOLD_NOT_YET`] seconds, with how often it was; `None`: they got an answer. The others
    /// waited for 100 s, and nothing said for what (case 44, l44-757c).
    fn says_not_yet(&mut self, asker: MemberKey, what: &ApartOf, why: Option<String>, now: HostTime) {
        let Some(why) = why else {
            self.told_not_yet.remove(&asker);
            return;
        };
        // The same with another frame in it is no other reason.
        let of: String = why.chars().filter(|c| !c.is_ascii_digit()).collect();
        let told = self.told_not_yet.entry(asker).or_insert_with(|| ToldNotYet::anew(now));
        told.times += 1;
        let times = told.times;
        if told.why != of || told.said.is_none_or(|at| now >= at.plus(TOLD_NOT_YET)) {
            (told.said, told.why) = (Some(now), of);
            self.said.push(format!(
                "regions: {} asks for this player's notes since frame {}, and is told \"not yet\" for time {times}: {why}",
                crate::leave::player(asker),
                what.from.0
            ));
        }
    }

    /// `asker` asked for `what` and is told "not yet", since `why`, or they got an answer: `None`. From which frame on this machine is to note for them from now on, if it is time for that ([`ToldNotYet::is_to_note`]). Only notes count:
    /// a question for the history from earlier on would pass for one that it has begun to note for (@physics-2).
    fn is_told(&mut self, asker: MemberKey, what: &ApartOf, why: Option<String>, s: &Step<'_>) -> Option<Frame> {
        if !matches!(what.ask, ApartAsk::Noted { .. }) {
            return None;
        }
        self.says_not_yet(asker, what, why, s.now);
        let notes = self.told_not_yet.get_mut(&asker).is_some_and(|told| told.is_to_note(what.from, s.now));
        // They ask from so long before what they hold back.
        let before = (pe_diverge::course::BEFORE_S * f64::from(s.hz)) as u64;
        notes.then_some(Frame(what.from.0 + before))
    }

    /// Whether this machine can say now what it is asked for, what its world holds then, and up to where all its side did is here. Else what it says instead.
    fn may_give<'a>(
        &self,
        what: &ApartOf,
        me: MemberKey,
        r: Option<&'a dyn Returns>,
        (holds, whole): (Option<Holds>, Option<Frame>),
    ) -> Result<(&'a dyn Returns, Holds, Frame), Word> {
        // Nobody keeps another's game, nor one of their own that has ended.
        let r = r.filter(|_| what.of == me && what.old.is_none()).ok_or(Word::Not)?;
        // Nor what was in their own world before they went over to the others', and that never comes: whoever hears "not yet" asks for ten minutes.
        if matches!(what.ask, ApartAsk::Past { .. }) && self.began.is_some_and(|began| what.from < began) {
            return Err(Word::Not);
        }
        let from = r.steps_again_from();
        #[cfg(test)]
        let from = self.odd.steps_from(r.reached()).into_iter().chain(from).min();
        let holds = holds.filter(|_| !self.is_ahead()).ok_or(Word::NotYet)?;
        // Something is stepped again here only from a later frame on: what was before that stays, and it can be said. Else whoever steps again without a pause holds up everybody's return (case 44, l44-757c).
        let reached = match from {
            None => r.reached(),
            Some(from) => {
                let sure = Frame(from.0.saturating_sub(1)).min(r.reached());
                let enough = match &what.ask {
                    // The two are compared up to where one of their histories became a mixture, or an earlier frame: whoever asks names theirs. Notes that end before that would count as those of somebody who is
                    // too slow, and who is left out after ten seconds: whoever says "not yet" is waited for much longer. This one's own end alone isn't enough: whoever has all in has none, and could never say
                    // anything while something is stepped again, whatever that is (case 45, l45-884: 18 minutes; @engine-architect, @chunks-reviewer).
                    ApartAsk::Noted { upto } => holds.until.map_or(*upto, |u| u.min(*upto)) <= sure,
                    ApartAsk::Past { .. } => true,
                    ApartAsk::Worked | ApartAsk::Copy { .. } => false,
                };
                if !enough {
                    return Err(Word::NotYet);
                }
                sure
            }
        };
        // A slow machine may not have come that far yet, or somebody's of this side last actions are still on their way here. Said now, it would be signed that
        // nothing happened there.
        let reaches = whole.map(|f| f.min(reached)).ok_or(Word::NotYet)?;
        let up_to = match &what.ask {
            ApartAsk::Noted { .. } => what.from,
            ApartAsk::Past { to, .. } => what.from.max(*to),
            ApartAsk::Worked | ApartAsk::Copy { .. } => Frame(0),
        };
        if up_to > reaches { Err(Word::NotYet) } else { Ok((r, holds, reaches)) }
    }
}

/// [`Returning::own_now`]. `had`: there was a common state, and none that is old enough was found since.
fn own_now(
    mut common: Option<(&pe_seams::returning::Common, &Holds, &mut Gathered)>,
    (of, record, had, came_after): ((pe_seams::LineId, MemberKey, u32), &[u8], bool, bool),
    replica: &mut dyn Replica,
    agree: &mut dyn Agreement,
) -> Option<crate::home::apart::Own> {
    let state = crate::api::to_save_of(replica)?;
    let began = std::time::Instant::now();
    let parts = common
        .as_mut()
        .and_then(|(c, held, acts)| crate::home::apart::parts(of, (c, held, acts), record, replica, agree));
    crate::out!(
        "regions: this player's version is kept, {} what it is merged from later ({:.1} ms; {})",
        if parts.is_some() { "with" } else { "without" },
        began.elapsed().as_secs_f64() * 1e3,
        common.as_ref().map_or_else(|| "no common state".into(), |(_, _, acts)| acts.told())
    );
    let merges = common.is_some() || had || came_after;
    Some(crate::home::apart::Own { state, parts: parts.map(std::sync::Arc::new), merges, came_after })
}

/// Whether what is stepped again from `from` on holds up the plan of a return: only if this machine's history has become a mixture from there on or later, or it isn't known from where on.
fn holds_up_the_plan(from: Frame, holds: Option<Holds>) -> bool {
    holds.is_none_or(|h| h.until.is_none_or(|u| u >= from))
}

/// `bytes` as an answer to `what`, signed with what this machine's world held as they were made.
fn said(
    line: pe_seams::LineId,
    what: &ApartOf,
    holds: Holds,
    bytes: Option<Vec<u8>>,
    sign: &mut dyn FnMut(&[u8]) -> Option<Signature>,
) -> (Word, Bytes) {
    let there = bytes.map(Bytes::from).and_then(|b| Some((sign(&signed_bytes(line, what, &holds, &b))?, b)));
    match there {
        Some((sig, bytes)) => (Word::Here(Said { holds, sig: sig.0.to_vec() }), bytes),
        None => (Word::Not, Bytes::new()),
    }
}

/// All places that a return says anything of.
fn its_places(job: &Job) -> BTreeSet<CellKey> {
    let reached = job.reached.iter().flat_map(|r| r.disputed.iter().chain(&r.reached));
    job.disputed.keys().chain(job.right.keys()).chain(reached).copied().collect()
}

/// Whether something of what is `held` back has to go in here yet, as `asker` asks whether this player's return is in. Also if they aren't one with this player yet and nothing of theirs has come: that may still be on its way, and theirs is in
/// already (@chunks-reviewer).
fn is_to_go_in(held: &[HeldBack], asker: &MemberKey) -> bool {
    held.iter().any(|h| h.count > 0 || h.who == *asker && h.again.is_some())
}

/// Of a return that goes in once more: its places, and those of them that this machine has right from there on. That is so where its player has been
/// ever since: all that was done there came here. Where they left meanwhile, nobody here knows what was done until they were back. And those that whoever was to give them left without giving: whatever came in
/// there since is an old copy, also if this player walked in there and it began again for them.
fn once_more(job: &Job, s: &Step<'_>) -> Option<OnceMore> {
    let at = job.as_of.filter(|_| job.anew)?;
    let changed = its_places(job);
    let there = |c: &&CellKey| {
        job.from_the_gone.contains(c) && job.work.contains_key(c)
            || !job.fetch.contains(c) && has_since(s.all, &s.me, c).is_some_and(|f| f <= at)
    };
    Some(OnceMore { stays: changed.iter().filter(there).copied().collect(), changed })
}

/// What a return that goes in now has worked out here: that is right as of its frame, whatever anybody gave of it before. All that others gave since has been thrown out with it ([`start`]), and where somebody
/// has been since then without this player, who was where says so ([`pe_seams::presence::Trail::is_old`]). Once more only what this player has been in ever since: what came of the others stays.
fn worked_here(job: &Job, s: &Step<'_>) -> BTreeSet<CellKey> {
    let Some(at) = job.as_of else { return BTreeSet::new() };
    let there = |c: &CellKey| job.from_the_gone.contains(c) || has_since(s.all, &s.me, c).is_some_and(|f| f <= at);
    job.work.keys().filter(|c| !job.fetch.contains(*c) && (!job.anew || there(c))).copied().collect()
}

/// Says so in the log if the ends of the chains with which a return begins aren't those by which it was planned: what lies between is missing from its world for good then, and whoever has that gap
/// states nothing any more from the next action of that chain on (`l45-1264d`).
fn ends_as_planned(heads: &[ChainHead], at: Frame, agree: &mut dyn Agreement) {
    let Some(log) = agree.holds_back() else { return };
    for h in heads {
        let here = log.chains_of(&h.author).into_iter().find(|(c, _)| *c == h.chain);
        let place = here.and_then(|(_, last)| log.last_place(&h.chain, last, at)).filter(|place| *place > h.seq);
        // What is held back is no part of it.
        let held = |place: u64| log.is_held_back(&ActAt { author: h.author, chain: h.chain, seq: place });
        if let Some(place) = place.filter(|place| !held(*place)) {
            crate::out!(
                "regions: a return begins with {}'s actions up to {} as of step {}, but was planned with those up to {place}",
                crate::leave::player(h.author),
                h.seq,
                at.0
            );
        }
    }
}

/// Steps the two sides' world up to the present beside the running one.
fn start(t: &Together, job: &Job, s: &Step<'_>, replica: &mut dyn Replica, agree: &mut dyn Agreement) -> Option<Hash> {
    let heads = agree.holds_back()?.holds_below(job.as_of?).heads;
    ends_as_planned(&heads, job.as_of?, agree);
    // Without an edit nothing goes into the hash over the actions: whoever hadn't settled its frame works nothing out and has the same.
    let reached = if job.without.is_empty() { job.counts() } else { &[] };
    // From when the line was there again until now others told how places are, each by their own side's world: a crate that somebody had deleted while they were away came back that way (case 4).
    // Without an edit there is one side only, and what came is right.
    let first = || job.without.is_empty().then(|| (its_places(job), false));
    let out = once_more(job, s).map(|o| (o.stays, true)).or_else(first);
    let out = out.as_ref().map(|(cells, once_more)| LeavesOut { cells, once_more: *once_more });
    replica.returns()?.go_on(t, reached, out, heads, &*agree)
}

/// What those of `job`'s places begin with that weren't there with their real state on both sides.
fn begun(job: &Job) -> BTreeMap<CellKey, Begins> {
    let of = |side: Side| Begins::Of(usize::from(side == Side::B));
    let begins = |base: &Base| match base {
        Base::Common => None,
        Base::Real(side) | Base::Begun(side) => Some(of(*side)),
        Base::Empty => Some(Begins::Empty),
        Base::Nobody => Some(Begins::Any),
    };
    job.work.iter().filter_map(|(c, (_, base))| Some((*c, begins(base)?))).collect()
}

/// What is to be asked for, of everybody of each side who may have some of it, but for `but`.
fn needs_of(job: &Job, places: [BTreeMap<Cube, Frame>; 2], but: &BTreeSet<MemberKey>, now: HostTime) -> Vec<Need> {
    let mut out = Vec::new();
    for (side, places) in places.into_iter().enumerate() {
        let Some(from) = places.values().copied().min() else { continue };
        let whose = if side == 0 { &job.ours } else { &job.theirs };
        let cubes: Vec<Cube> = places.into_keys().collect();
        for w in whose.iter().filter(|w| w.old.is_none() && !but.contains(&w.who)) {
            for some in cubes.chunks(MAX_CUBES) {
                let ask = ApartAsk::Past { to: job.as_of.unwrap_or_default(), cubes: some.to_vec() };
                let what = ApartOf { of: w.who, old: None, from, ask };
                out.push(Need { side, what, next: Some(now), until: now.plus(WITHIN) });
            }
        }
    }
    out
}

/// Those of `linked` whose game goes on, as far as anybody can tell: not whoever hasn't been heard for [`HANGS`]. Whoever never was may just be coming in.
fn but_who_hangs(
    linked: &[MemberKey],
    last_heard: &dyn Fn(&MemberKey) -> Option<HostTime>,
    now: HostTime,
) -> Vec<MemberKey> {
    let hangs = |m: &MemberKey| last_heard(m).is_some_and(|at| now >= at.plus(HANGS));
    linked.iter().copied().filter(|m| !hangs(m)).collect()
}

/// Whether there was a link to this one [`LATELY`].
fn was_linked(linked: &BTreeMap<MemberKey, HostTime>, who: &MemberKey, now: HostTime) -> bool {
    linked.get(who).is_some_and(|at| now < at.plus(LATELY))
}

/// Asks for what isn't under way yet. What nobody can be asked for any more is let go, but not as soon as somebody's link is quiet ([`LATELY`]).
fn ask(needs: &mut Vec<Need>, s: &Step<'_>, lately: &BTreeMap<MemberKey, HostTime>, apart: &mut ApartPlayers) {
    let there = |n: &Need| s.linked.contains(&n.what.of);
    needs.retain(|n| n.next.is_none() || there(n) || was_linked(lately, &n.what.of, s.now));
    for n in needs.iter_mut().filter(|n| there(n) && n.next.is_some_and(|at| s.now >= at)) {
        if apart.ask(s.line, n.what.of, n.what.clone(), s.now) {
            n.next = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pe_seams::returning::{Left, Reached};
    use pe_seams::{ChainId, EntryRef, EntrySource, LineId, ObjectId, Pos, SignedEntry, agree::ChainHead};

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    fn at(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn cell(x: i128) -> CellKey {
        CellKey { level: 0, c: [x, 0, 0] }
    }

    fn now_of(who: MemberKey) -> Whose {
        Whose { old: None, who }
    }

    fn step<'a>(now: HostTime, linked: &'a [MemberKey], all: &'a Presences) -> Step<'a> {
        let line = LineId(Hash([7; 32]));
        Step {
            me: A,
            line,
            at: None,
            now,
            hz: 60,
            linked,
            apart: &[],
            returns: &[],
            all,
            steps_before: 0,
            behind: None,
            ended: None,
            horizon: Frame(u64::MAX),
        }
    }

    /// Whoever hasn't been heard for a minute doesn't count as linked, and does again as soon as they are. Whoever was never heard does.
    #[test]
    fn whoever_hangs_is_not_linked_for_a_return() {
        let heard = |m: &MemberKey| [(B, 100.0), (C, 130.0)].iter().find(|(k, _)| k == m).map(|(_, t)| at(*t));
        let linked = [A, B, C];
        assert_eq!(but_who_hangs(&linked, &heard, at(159.9)), linked);
        assert_eq!(but_who_hangs(&linked, &heard, at(160.0)), [A, C]);
        assert_eq!(but_who_hangs(&linked, &|_| Some(at(159.0)), at(160.0)), linked);
    }

    /// A world with nothing in it that can be put together with another one.
    #[derive(Default)]
    struct World {
        apart: Option<Frame>,
        steps: bool,
    }

    impl Returns for World {
        fn apart(&self) -> Option<Frame> {
            self.apart
        }

        fn reached(&self) -> Frame {
            Frame(90)
        }

        fn steps_again(&self) -> bool {
            self.steps
        }

        fn noted(&self, _: Frame, _: &BTreeSet<MemberKey>) -> Option<Noted> {
            let happened = vec![(cell(4), Frame(70), Hash([4; 32]))];
            Some(Noted { reaches: self.reached(), happened, ..Noted::default() })
        }

        fn where_they_were(&self, _: &MemberKey, _: Frame, _: &[&SignedEntry], _: Option<&Trail>) -> Noted {
            unreachable!()
        }

        fn gives_past(
            &self,
            _: &MemberKey,
            _: &[Cube],
            _: (Frame, Frame),
            _: &Newest,
        ) -> Option<pe_seams::returning::GivesPast> {
            Some(Box::new(|| Some(vec![9; 40])))
        }

        fn has(&self, _: &CellKey) -> bool {
            unreachable!()
        }

        fn work_out(&self, _: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed> {
            unreachable!()
        }

        fn alone(&self, _: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed> {
            unreachable!()
        }

        fn version(&mut self, _: &[CellKey], _: Frame) -> Option<Version> {
            unreachable!()
        }

        fn has_past(&self) -> bool {
            unreachable!()
        }

        fn kept_before(&self, _: Frame) -> Option<Frame> {
            unreachable!()
        }

        fn begins(&self, _: &BTreeMap<CellKey, Frame>, _: bool, _: &Newest) -> Option<BTreeSet<CellKey>> {
            unreachable!()
        }

        fn own_until(&self, _: Frame, _: &dyn EntrySource, _: bool, _: bool) -> Option<Own> {
            unreachable!()
        }

        fn go_on(
            &mut self,
            _: &Together,
            _: &[Reached],
            _: Option<LeavesOut<'_>>,
            _: Vec<ChainHead>,
            _: &dyn EntrySource,
        ) -> Option<Hash> {
            unreachable!()
        }

        fn is_in(&self, _: Hash) -> Option<bool> {
            unreachable!()
        }

        fn is_heard_again(&mut self, _: MemberKey, _: Frame) {
            unreachable!()
        }

        fn is_together(&mut self, _: &MemberKey) {
            unreachable!()
        }

        fn together(&mut self) {
            unreachable!()
        }

        fn forget_before(&mut self) {
            unreachable!()
        }

        fn used_since(&mut self, _: Option<Frame>) {
            unreachable!()
        }

        fn may_leave_out_from(&mut self, _: Option<Frame>) {
            unreachable!()
        }

        fn left_by(&self, _: &BTreeSet<EntryRef>, _: Frame) -> Option<Left> {
            unreachable!()
        }
    }

    /// (@chunks-reviewer) A guest who leaves while somebody is apart keeps nothing of it if an admin is on their side, and none is begun anew. An admin does, and so does whoever is cut off from all of them: nobody else has
    /// what they did. Red with only a world that goes on looked at.
    #[test]
    fn a_guest_who_leaves_keeps_only_what_no_admin_has() {
        for (admin, with_admin, keeps) in [(false, true, false), (false, false, true), (true, true, true)] {
            let common = pe_seams::returning::Common {
                at: Frame(600),
                old: Vec::new().into(),
                old_from: Frame(600),
                pack: Arc::new(|| None),
                world: Arc::new(()),
            };
            let mut r = Returning { common: Some(common), ..Returning::default() };
            r.leaves(admin, with_admin);
            assert_eq!((r.common.is_some(), r.keeps_none), (keeps, !keeps), "{admin}, {with_admin}");
        }
    }

    /// (@chunks-reviewer, @engine-architect) Whoever has all of theirs in and leaves after that isn't out: nothing is missing, so nothing is kept for them. Whoever leaves without that is, and whoever is cut off once more
    /// after it. Red with everybody out who isn't a member any more, and with whoever was in once never apart again.
    #[test]
    fn whoever_leaves_with_all_of_theirs_in_is_not_out() {
        use pe_seams::holding::HeldBack;
        let (b, c) = (B, MemberKey([3; 32]));
        let table = |who: &[MemberKey]| {
            pe_seams::GovTable::of_rights(Frame(0), who.iter().map(|k| (*k, pe_world::perm::ADMIN)))
        };
        let (all, none) = (table(&[A, b, c]), table(&[A]));
        let held = |who, again: Option<u64>, count, left| HeldBack {
            who,
            again: Some(again.map(Frame)),
            anew: None,
            old: None,
            out: false,
            left,
            count,
            first: None,
        };
        let is_in = |r: &mut Returning, k: MemberKey, left| {
            let gone: BTreeSet<_> = [k].into_iter().filter(|_| left).collect();
            r.are_all_in(&[k], &gone, &all, &[held(k, Some(900), 0, left)]);
            assert!(!r.went.contains_key(&k) && r.all_in.contains_key(&k));
        };
        let line = pe_world::preset::m1_line();
        // `left`: they left while they were cut off, and else some time after they were back.
        for left in [false, true] {
            let mut r = Returning::default();
            // That they had nothing as they came in says nothing of what they do while they are apart. What they say after that counts.
            r.hears_unmerged(b, &[]);
            r.who_is_apart(&all, &[held(b, None, 0, false), held(c, None, 0, false)]);
            assert!(!r.has_left.contains_key(&b));
            r.hears_unmerged(c, &[]);
            r.who_is_apart(&all, &[held(b, None, 0, false), held(c, None, 0, false)]);
            assert_eq!(r.has_left, [(c, false)].into());
            assert_eq!(r.are_out(&none, &[]), [b, c].into());
            is_in(&mut r, b, left);
            r.who_is_apart(&all, &[held(b, Some(900), 0, false), held(c, None, 0, false)]);
            r.who_is_apart(&none, &[held(b, if left { None } else { Some(900) }, 0, false)]);
            assert_eq!(r.are_out(&none, &[]), [c].into(), "{left}");
            let mut asked = Vec::new();
            let mut last = |k: &MemberKey, below: Option<Frame>| {
                asked.push((*k, below));
                Some(Frame(950))
            };
            r.tells_who_has_gone(&all, line, &mut last);
            assert!(!r.all_in[&b].told, "they are still there");
            r.tells_who_has_gone(&none, line, &mut last);
            assert_eq!(asked, [(b, None)]);
            assert!(r.all_in[&b].told && r.anybody_went());
        }
        let mut r = Returning::default();
        r.who_is_apart(&all, &[held(b, None, 0, false)]);
        is_in(&mut r, b, false);
        r.who_is_apart(&all, &[held(b, None, 0, false)]);
        assert_eq!((r.are_out(&none, &[]), r.all_in.len()), ([b].into(), 0), "cut off once more");
    }

    /// (@chunks-reviewer) Whose game ended while they were apart, and who was let in anew: as a return of the present game goes in, the old one still isn't in. So they stay out, and nothing says that all of theirs is in. Red
    /// with everybody whose return went in taken as all in.
    #[test]
    fn whoever_has_an_old_game_held_back_is_not_all_in() {
        use pe_seams::holding::HeldBack;
        let table = |since: u64| {
            pe_seams::GovTable::of_rights(Frame(since), [A, B].into_iter().map(|k| (k, pe_world::perm::ADMIN)))
        };
        let held = |again: Option<u64>, old: Option<(Frame, Frame)>| {
            let anew = old.map(|_| Frame(700));
            [HeldBack {
                who: B,
                again: Some(again.map(Frame)),
                anew,
                old,
                out: false,
                left: false,
                count: 0,
                first: None,
            }]
        };
        let old = Some((Frame(500), Frame(600)));
        let none = BTreeSet::new();
        // Its frames are held back; or nothing of it is, since it never came here, and only the time since when they are a member tells.
        for old in [old, None] {
            let mut r = Returning::default();
            r.who_is_apart(&table(0), &held(None, None));
            r.hears_unmerged(B, &[]);
            r.who_is_apart(&table(700), &held(None, old));
            assert_eq!(r.has_left, [(B, false)].into(), "it goes on");
            r.are_all_in(&[B], &none, &table(700), &held(Some(900), old));
            assert_eq!((r.went.len(), r.all_in.len()), (1, 0), "{old:?}");
            r.who_is_apart(&table(700), &held(Some(900), old));
            assert_eq!(r.are_out(&table(700), &held(Some(900), old)), [B].into(), "{old:?}");
            r.tells_who_has_gone(&table(700), pe_world::preset::m1_line(), &mut |_, _| unreachable!("nothing to tell"));
            // Cut off once more: what they said before that doesn't count.
            r.who_is_apart(&table(700), &held(None, old));
            assert_eq!(r.has_left, [].into(), "{old:?}");
        }
        // Of the same game, if an old one is held back all the same.
        let mut r = Returning::default();
        r.who_is_apart(&table(700), &held(None, old));
        r.are_all_in(&[B], &none, &table(700), &held(Some(900), old));
        assert_eq!((r.went.len(), r.all_in.len()), (1, 0));
        // Whom only the others had let in is here from then on, and hasn't gone.
        let mut r = Returning::default();
        let without = pe_seams::GovTable::of_rights(Frame(0), [(A, pe_world::perm::ADMIN)]);
        r.who_is_apart(&without, &held(None, None));
        r.are_all_in(&[B], &none, &without, &held(Some(900), None));
        r.tells_who_has_gone(&table(700), pe_world::preset::m1_line(), &mut |_, _| unreachable!("they are here"));
        r.who_is_apart(&table(700), &held(Some(900), None));
        assert_eq!((r.went.len(), r.all_in.len()), (0, 1));
    }

    /// It turns out later that somebody's part had ended before the common state: this world doesn't come from it any more, and an older one is wanted. Red if the one that was taken stays, and if the next one may be as
    /// new again.
    #[test]
    fn a_common_state_that_this_world_no_longer_comes_from_is_replaced_by_an_older_one() {
        let of = |at: u64| pe_seams::returning::Common {
            at: Frame(at),
            old: Vec::new().into(),
            old_from: Frame(at),
            pack: Arc::new(|| None),
            world: Arc::new(()),
        };
        let mut r = Returning { common: Some(of(600)), common_next: Some(at(1.0)), ..Returning::default() };
        // What changes from its own frame on isn't in it yet.
        [900, 600].into_iter().for_each(|f| r.has_changed(Frame(f)));
        assert_eq!((r.common.is_some(), r.common_before(Frame(720))), (true, Frame(720)));
        r.has_changed(Frame(500));
        assert_eq!((r.common.is_some(), r.common_next), (false, None), "it is asked for at once");
        assert_eq!([720, 400].map(|apart| r.common_before(Frame(apart))), [Frame(500), Frame(400)]);
        // The same while it is asked for, and none of it counts any more once nobody is apart.
        r.common_next = Some(at(2.0));
        [550, 480].into_iter().for_each(|f| r.has_changed(Frame(f)));
        assert_eq!(r.common_before(Frame(720)), Frame(480));
        r.goes_on = Some(GoesOn {
            common: of(600),
            began_with: Holds::default(),
            acts: Gathered::default(),
            out: BTreeSet::new(),
        });
        r.has_changed(Frame(600));
        assert_eq!(r.goes_on.as_ref().and_then(|g| g.acts.missing_from()), None);
        r.has_changed(Frame(599));
        assert_eq!(r.goes_on.as_ref().and_then(|g| g.acts.missing_from()), Some(Frame(600)), "that one says so");
        r.is_over();
        r.has_changed(Frame(300));
        assert_eq!(r.common_before(Frame(720)), Frame(720));
    }

    /// Nothing leaves this machine while its log and its world aren't about the same: while the other side's actions are in and the world is still
    /// being stepped, while something late is, and while it isn't known what the world holds. Else it goes out signed, with that. Of a game that
    /// has ended, or another's, there is nothing. Red without the look at the log being ahead: then the other side takes a world for one that
    /// has their actions in.
    #[test]
    fn nothing_goes_out_while_the_log_is_ahead_of_the_world() {
        let all = Presences::default();
        let (s, holds) = (step(at(1.0), &[B], &all), Holds { until: Some(Frame(90)), ..Holds::default() });
        let of = |of, old, ask| ApartOf { of, old, from: Frame(60), ask };
        let past = || ApartAsk::Past { to: Frame(90), cubes: vec![(cell(4), false)] };
        let mut r = Returning::default();
        let mut w = World { apart: Some(Frame(65)), steps: false };
        let say = |r: &Returning, w: &World, holds: Option<Holds>, what: ApartOf| {
            r.give(
                &what,
                &s,
                &BTreeSet::from([A]),
                (Some(w), &Newest::default()),
                (holds, Some(Frame(u64::MAX))),
                &mut |words| Some(Signature([words.len() as u8; 64])),
            )
        };
        let noted = || of(A, None, ApartAsk::Noted { upto: Frame(u64::MAX) });
        for ask in [ApartAsk::Noted { upto: Frame(u64::MAX) }, past()] {
            let what = of(A, None, ask);
            let (word, bytes) = say(&r, &w, Some(holds.clone()), what.clone());
            let Word::Here(said) = word else { panic!("{word:?}") };
            assert_eq!(said.holds, holds);
            assert_eq!(said.sig, vec![signed_bytes(s.line, &what, &holds, &bytes).len() as u8; 64]);
            assert!(!bytes.is_empty());
        }
        for of_another in [
            of(B, None, ApartAsk::Noted { upto: Frame(u64::MAX) }),
            of(A, Some(Frame(80)), ApartAsk::Noted { upto: Frame(u64::MAX) }),
        ] {
            assert_eq!(say(&r, &w, Some(holds.clone()), of_another), (Word::Not, Bytes::new()));
        }
        assert_eq!(say(&r, &w, None, noted()).0, Word::NotYet, "what it holds isn't known");
        w.steps = true;
        assert_eq!(say(&r, &w, Some(holds.clone()), noted()).0, Word::NotYet, "something late is stepped");
        w.steps = false;
        let job = Job { id: 1, ..Job::of(Frame(65), None) };
        let stage = Stage::Late(Frame(100));
        r.doing = Some(Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: Some(at(0.0)), waits: None, stage });
        for ask in [ApartAsk::Noted { upto: Frame(u64::MAX) }, past()] {
            let what = of(A, None, ask);
            assert_eq!(say(&r, &w, Some(holds.clone()), what), (Word::NotYet, Bytes::new()), "its log is ahead");
        }
        assert!(r.is_just_ahead(at(29.0)) && !r.is_just_ahead(at(31.0)));
    }

    /// A log in which nothing of this player's is held back, as it never is.
    struct Nothing;

    impl HoldsBack for Nothing {
        fn held_back(&self) -> Vec<pe_seams::holding::HeldBack> {
            unreachable!()
        }

        fn is_held_back(&self, _: &pe_seams::acting::ActAt) -> bool {
            unreachable!()
        }

        fn holds(&self) -> Option<Holds> {
            unreachable!()
        }

        fn holds_below(&self, _: Frame) -> Holds {
            unreachable!()
        }

        fn take_over(&mut self, _: &MemberKey, _: &[pe_seams::acting::ActAt]) -> bool {
            unreachable!()
        }

        fn take_in(&mut self, _: &[MemberKey], _: &[(ChainId, u64, u64)], _: Option<Frame>) {
            unreachable!()
        }

        fn members_with_all(&self) -> Vec<MemberKey> {
            unreachable!()
        }

        fn held_of(&self, _: &MemberKey, _: Option<Frame>) -> Vec<SignedEntry> {
            Vec::new()
        }

        fn both_sides(
            &self,
            _: Frame,
            _: Frame,
            _: &[(ChainId, u64, u64)],
        ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
            unreachable!()
        }

        fn all_here(&self, _: Frame) -> bool {
            unreachable!()
        }

        fn chains_of(&self, _: &MemberKey) -> Vec<(ChainId, u64)> {
            unreachable!()
        }

        fn last_place(&self, _: &ChainId, _: u64, _: Frame) -> Option<u64> {
            unreachable!()
        }

        fn stamp_from(&self, _: &ChainId, _: u64) -> Option<Frame> {
            unreachable!()
        }
    }

    /// (@chunks-reviewer) This player's machine can't say what they did. They stood in one place as the sides parted, and walked through three more:
    /// all four are named, and no place from before. Red with the actions that are held back alone, of which there are none: then it is
    /// only the place where they are now.
    #[test]
    fn whoever_can_t_say_what_they_did_was_wherever_they_walked() {
        use pe_seams::presence::{Centres, Event, ORDINARY, Reach};
        let line = pe_world::preset::m1_line();
        let mut world = pe_world::preset::plane_on(line, 7, pe_world::BlobStore::default(), Pos::ORIGIN);
        world.set_sim_range(1).expect("a settings object");
        let spawn = world.join_spawn();
        world.admit(line, A, pe_world::perm::ADMIN, Frame(0), spawn).expect("admitted");
        let (rate, snapshot) = (pe_seams::SimRate::DEFAULT, world.snapshot(Frame(0)));
        let clock = Arc::new(pe_replica::mock::MockClock::new(rate));
        let config = pe_replica::ReplicaConfig::new(rate, Duration::from_millis(133), clock);
        let world = pe_replica::PeWorld::new(world, pe_seams::DomainId(0));
        let replica = pe_replica::ReplicaImpl::new(world, config).expect("a replica");

        let mut trail = Trail::new(rate.hz(), Frame(0), Presences::default());
        trail.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let at_x = |x: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, 1.0, 1.0])).expect("in range");
        for (seq, x) in (1..=5).zip([16.0, 1_000.0, 2_000.0, 3_000.0, 4_000.0]) {
            let centres = Centres::of(at_x(x), ORDINARY).expect("a place");
            trail.add(Frame(100 * seq), seq, Event::Signed { who: A, centres, jumps: true });
        }
        let all = trail.at(Frame(600));
        let (step, side) = (step(at(1.0), &[], &all), BTreeSet::from([A]));
        let (members, agreed) = ([A], |_: &Whose| None);
        let now = Now {
            step: &step,
            members: &members,
            settled: Frame(0),
            world: &snapshot,
            unix: 0,
            agreed: &agreed,
            acts_open: &|_, _| false,
            place: None,
        };
        let here = HereNow {
            trail: Some(&trail),
            left: RefCell::default(),
            log: &Nothing,
            r: &replica,
            side: &side,
            present: Frame(600),
            steps_from: None,
            now: &now,
            ends: Ends::default(),
            guessed: &Guessed::default(),
            awaited: &Awaited::default(),
            lack: &[],
            unheard: None,
        };
        let were = here.where_they_were(&now_of(A), Frame(250));
        let in_it = [16.0, 1_000.0, 2_000.0, 3_000.0, 4_000.0].map(|x| {
            let cell = at_x(x).cell(ORDINARY).expect("a cell");
            were.passed.times(&cell).map(|s| s.from.0).min()
        });
        assert_eq!(in_it, [None, Some(250), Some(301), Some(401), Some(501)]);
        assert!(here.noted(Frame(250)).is_none(), "nobody is silent as far as its world knows, so it can't say yet");

        // (@chunks-reviewer) Since when they have a place is the same with a record that begins only while they are there. Red with the beginning of that taken for it.
        let mut later = Trail::new(rate.hz(), Frame(350), trail.at(Frame(350)));
        later.add_all(trail.events().filter(|(f, ..)| *f > Frame(350)).map(|(f, seq, e)| (f, seq, e.clone())));
        let place = at_x(2_000.0).cell(ORDINARY).expect("a cell");
        let of = |t: &Trail, at: u64| {
            let here = HereNow { trail: Some(t), left: RefCell::default(), ends: Ends::default(), ..here };
            here.came_to(&A, &[place].into(), Frame(at)).get(&place).copied()
        };
        let since = of(&trail, 360);
        assert!(since.is_some_and(|f| (300..=301).contains(&f.0)), "{since:?}");
        assert_eq!(of(&later, 360), since);
        assert_eq!([&trail, &later].map(|t| of(t, 450)), [None; 2], "they went on");
    }

    /// Takes what it is given, but for what begins with a 9; lacks a place so many times, and is there then.
    struct Fake {
        #[allow(clippy::type_complexity)]
        gave: Arc<Mutex<Vec<(usize, Vec<u8>)>>>,
        runs: u32,
        lacks: u32,
    }

    impl WorksOut for Fake {
        fn give(&mut self, side: usize, bytes: Option<&[u8]>) -> Result<(), Failed> {
            let bytes = bytes.expect("only what came").to_vec();
            if bytes[0] == 9 {
                return Err(Failed::Refused);
            }
            self.gave.lock().unwrap().push((side, bytes));
            Ok(())
        }

        fn run(&mut self, _: u64) -> Result<Ran, Failed> {
            self.runs += 1;
            let places = [BTreeMap::from([((cell(6), true), Frame(50))]), BTreeMap::new()];
            Ok(match self.runs {
                1 => Ran::To(Frame(66)),
                n if n < 2 + self.lacks => Ran::Lacks { places, things: BTreeSet::from([ObjectId::from_u128(5)]) },
                _ => Ran::There,
            })
        }

        fn put_together(&mut self, _: Own, _: &BTreeSet<CellKey>, _: &BTreeSet<ObjectId>) -> Result<Together, Failed> {
            unreachable!()
        }

        fn worked(&self) -> BTreeMap<CellKey, Hash> {
            unreachable!()
        }

        fn went(&self) -> Vec<BTreeSet<CellKey>> {
            vec![[cell(6), cell(7)].into()]
        }

        fn lost(&self) -> usize {
            unreachable!()
        }

        fn joined(&self) -> BTreeSet<CellKey> {
            unreachable!()
        }

        fn version(&mut self, _: &[CellKey]) -> Option<Version> {
            unreachable!()
        }
    }

    /// Somebody asks for a time that this machine's world hasn't come to: it says "not yet", so they ask again. Else it would sign that nothing
    /// happened there. Red without the look at how far it has come.
    #[test]
    fn nobody_says_what_happened_in_a_time_that_has_not_come_yet() {
        let all = Presences::default();
        let (s, holds) = (step(at(1.0), &[B], &all), Holds::default());
        let (r, w) = (Returning::default(), World { apart: Some(Frame(65)), steps: false });
        let past = |to| ApartAsk::Past { to: Frame(to), cubes: vec![(cell(4), false)] };
        for (from, ask, is_there) in [
            (90, ApartAsk::Noted { upto: Frame(u64::MAX) }, true),
            (91, ApartAsk::Noted { upto: Frame(u64::MAX) }, false),
            (u64::MAX, ApartAsk::Noted { upto: Frame(u64::MAX) }, false),
            (60, past(90), true),
            (60, past(91), false),
            (60, past(u64::MAX), false),
            (91, past(60), false),
        ] {
            let what = ApartOf { of: A, old: None, from: Frame(from), ask };
            let of = (Some(&w as &dyn Returns), &Newest::default());
            let (word, bytes) =
                r.give(&what, &s, &BTreeSet::from([A]), of, (Some(holds.clone()), Some(Frame(90))), &mut |_| {
                    Some(Signature([1; 64]))
                });
            assert_eq!((matches!(word, Word::Here(_)), bytes.is_empty()), (is_there, !is_there), "{what:?}");
            assert!(is_there || word == Word::NotYet, "{what:?}: {word:?}");
        }
    }

    /// The last actions of somebody on this machine's side are still on their way here. Notes reach no further than what is here of all of them, and a history that goes further
    /// isn't given yet. Red if either goes by how far the world has come alone: then what the last ones did is in nobody's joined world.
    #[test]
    fn nobody_says_more_than_what_is_here_of_their_own_side() {
        let all = Presences::default();
        let (s, holds) = (step(at(1.0), &[B], &all), Holds::default());
        let (r, w) = (Returning::default(), World { apart: Some(Frame(65)), steps: false });
        let say = |ask: ApartAsk, whole: Option<Frame>| {
            let what = ApartOf { of: A, old: None, from: Frame(60), ask };
            let of = (Some(&w as &dyn Returns), &Newest::default());
            r.give(&what, &s, &BTreeSet::from([A]), of, (Some(holds.clone()), whole), &mut |_| Some(Signature([1; 64])))
        };
        assert_eq!(say(ApartAsk::Noted { upto: Frame(u64::MAX) }, None).0, Word::NotYet, "it can't say what is here");
        for (whole, reaches) in [(Some(Frame(95)), 90), (Some(Frame(80)), 80)] {
            let (word, bytes) = say(ApartAsk::Noted { upto: Frame(u64::MAX) }, whole);
            assert!(matches!(word, Word::Here(_)), "{whole:?}: {word:?}");
            assert_eq!(Noted::from_bytes(&bytes).map(|n| n.reaches), Some(Frame(reaches)), "{whole:?}");
        }
        let past = |to| ApartAsk::Past { to: Frame(to), cubes: vec![(cell(4), false)] };
        assert!(matches!(say(past(80), Some(Frame(80))).0, Word::Here(_)));
        assert_eq!(say(past(81), Some(Frame(80))).0, Word::NotYet);
    }

    /// (Case 44) What is worked out here is right here as of the return's frame, but not what is fetched. Once more it is only that where this player has been ever since: what others gave of the rest stays. Red
    /// with one of the two left out.
    #[test]
    fn what_is_worked_out_here_and_not_fetched_is_right() {
        let all = Presences::default();
        let mut job = Job::of(Frame(65), Some(Frame(90)));
        job.work = [1, 2].map(|x| (cell(x), (Frame(65), Base::Common))).into();
        job.fetch = [cell(2), cell(3)].into();
        assert_eq!(worked_here(&job, &step(at(0.0), &[A, B], &all)), [cell(1)].into());
        job.anew = true;
        assert_eq!(worked_here(&job, &step(at(0.0), &[A, B], &all)), BTreeSet::new(), "nobody has been there");
    }

    /// (@engine-architect) Somebody can't give the history of so many places at once. Each half is asked for by itself, and the small world waits for both. Red with the places taken for those that nobody has.
    #[test]
    fn a_history_that_is_too_long_is_asked_for_by_halves() {
        let all = Presences::default();
        let mut r = Returning::default();
        let mut job = Job::of(Frame(65), Some(Frame(90)));
        (job.ours, job.theirs) = (vec![now_of(A)], vec![now_of(B)]);
        let cubes: Vec<Cube> = (0..MAX_CUBES as i128).map(|x| (cell(x), false)).collect();
        let places = [BTreeMap::new(), cubes.iter().map(|c| (*c, Frame(65))).collect()];
        let needs = needs_of(&job, places, &r.not_asked(A), at(0.0));
        let small = Fake { gave: Arc::new(Mutex::new(Vec::new())), runs: 0, lacks: 1 };
        let task = Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick");
        let stage = Stage::Working { task, needs, waits: true };
        r.doing = Some(Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage });
        let asked = |r: &mut Returning, now: f64| -> Vec<ApartOf> {
            let (mut d, mut apart) = (r.doing.take().expect("it is under way"), ApartPlayers::default());
            assert_eq!(r.work_on(&mut d, &step(at(now), &[A, B], &all), &mut apart), Ok(None));
            r.doing = Some(d);
            apart.under_way().map(|(_, w)| w.clone()).collect()
        };
        let whole = asked(&mut r, 0.0);
        let of = |w: &ApartOf| if let ApartAsk::Past { cubes, .. } = &w.ask { cubes.clone() } else { Vec::new() };
        assert_eq!(whole.iter().map(of).collect::<Vec<_>>(), std::slice::from_ref(&cubes));
        r.fewer(&whole[0], at(1.0));
        let halves = asked(&mut r, 1.0);
        assert_eq!(halves.iter().map(|w| of(w).len()).collect::<Vec<_>>(), [MAX_CUBES / 2; 2]);
        let mut both: Vec<Cube> = halves.iter().flat_map(of).collect();
        both.sort_unstable();
        assert_eq!(both, cubes);
        // One of them alone isn't enough.
        r.past(&halves[0], Some(Bytes::from(vec![1; 3])), false, at(2.0));
        assert_eq!(asked(&mut r, 2.0), []);
        let Some(Doing { stage: Stage::Working { needs, waits, .. }, .. }) = &r.doing else { panic!("it is over") };
        assert_eq!((needs.len(), *waits), (1, true));
    }

    /// (@chunks-reviewer) What a player did by themselves is always in one of the versions that are saved. Each state is told by how much they had built. Red if whatever goes in ends the time in which it is theirs alone.
    #[test]
    fn whoever_goes_has_all_they_did_by_themselves() {
        let one = || OwnWorld::<u32>::default();
        // Nothing went in: the running world.
        assert_eq!(one().versions(|| Some(1)), [1]);
        // One went in, and nobody is apart since: what is built after that is everybody's at once.
        let mut own = one();
        own.parts();
        own.keeps(|| Some(1), false);
        assert_eq!(own.versions(|| Some(2)), [1]);
        // They parted once more, and nothing went in since; then something did.
        own.parts();
        assert_eq!(own.versions(|| Some(3)), [1, 3]);
        own.keeps(|| Some(4), false);
        assert_eq!(own.versions(|| Some(5)), [1, 4]);
        // A and C are away, and only C's goes in.
        let mut own = one();
        own.parts();
        own.keeps(|| Some(1), true);
        assert_eq!(own.versions(|| Some(2)), [1, 2]);
        // A job for places while somebody is away, and then the return.
        let mut own = one();
        own.parts();
        own.keeps(|| Some(1), true);
        own.keeps(|| Some(2), false);
        assert_eq!(own.versions(|| Some(3)), [1, 2]);
        own.is_over();
        assert_eq!(own.versions(|| Some(9)), [9]);
    }

    /// A return that lacks something of the histories of these.
    fn waits_for(whom: &[MemberKey]) -> Returning {
        let small = Fake { gave: Arc::new(Mutex::new(Vec::new())), runs: 0, lacks: 1 };
        let task = Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick");
        let mut job = Job::of(Frame(65), Some(Frame(90)));
        (job.ours, job.theirs) = (vec![now_of(A)], whom.iter().copied().map(now_of).collect());
        let places = [BTreeMap::new(), BTreeMap::from([((cell(4), false), Frame(65))])];
        let needs = needs_of(&job, places, &BTreeSet::from([A]), at(0.0));
        assert_eq!(needs.len(), whom.len());
        let stage = Stage::Working { task, needs, waits: true };
        let doing = Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage };
        Returning { doing: Some(doing), ..Returning::default() }
    }

    /// (@engine-architect) Each reason for which a return can stand still, and whether it still gets on ([`Returning::gets_on`]). Red with only what came of it lately.
    #[test]
    fn what_stands_still_for_a_reason_gets_on() {
        let later = at(1_000.0);
        let gets_on = |r: &Returning, linked: &[MemberKey]| r.gets_on(later, linked);
        let mut r = Returning::default();
        assert!(!gets_on(&r, &[B]), "nothing is to be planned");
        r.steps = true;
        assert!(gets_on(&r, &[]), "its own history is stepped again");
        let left = Course::new(Config { me: A, hz: 60.0, strip: STRIP }).waiting_for(B);
        let mut r = Returning { course: Some(left), ..Returning::default() };
        assert!(gets_on(&r, &[B]) && !gets_on(&r, &[C]), "B's version stays, and B is at it");
        r.linked.insert(B, at(971.0));
        assert!(gets_on(&r, &[]), "B was 29 seconds ago");
        assert!(gets_on(&waits_for(&[]), &[]), "it is worked out here");
        let mut both = waits_for(&[B, C]);
        assert!(gets_on(&both, &[B, C]) && !gets_on(&both, &[B]), "all of those who are asked are heard");
        both.linked.insert(C, at(971.0));
        assert!(gets_on(&both, &[B]), "C was 29 seconds ago");
        both.linked.insert(C, at(969.0));
        assert!(!gets_on(&both, &[B]));
        let mut r = waits_for(&[B]);
        r.moved = Some(at(971.0));
        assert!(gets_on(&r, &[]), "something came of it 29 seconds ago");
        r.moved = Some(at(969.0));
        assert!(!gets_on(&r, &[]));
        let doing = r.doing.as_mut().expect("it is under way");
        let Stage::Working { task, .. } = std::mem::replace(&mut doing.stage, Stage::Waits) else { panic!("it is") };
        assert!(gets_on(&r, &[]), "it waits until its own history can be had");
        r.doing.as_mut().expect("it is under way").stage = Stage::There { task, joined: None };
        assert!(gets_on(&r, &[]), "it waits for the others' word");
        r.doing.as_mut().expect("it is under way").stage = Stage::Late(Frame(95));
        assert!(gets_on(&r, &[]), "it is stepped up to the present");
    }

    /// A script ends two tries in a row, and a third one is running. Where B is to say where B's version stays, B may still be at it all that time, so nobody goes because of it; where nobody is waited for,
    /// more tries are of no use (@chunks-reviewer). Red with each try counted, and with only a look at whether somebody is waited for now: while one runs nobody is.
    #[test]
    fn tries_that_only_wait_for_the_others_word_send_nobody_away() {
        let course = || Course::new(Config { me: A, hz: 60.0, strip: STRIP });
        for (waits, cant) in [(true, false), (false, true)] {
            let left = if waits { course().waiting_for(B) } else { course() };
            let mut r = Returning { course: Some(left), ..Returning::default() };
            for id in 1..=2 {
                r.failed(id, Failed::Scripts, at(30.0 * f64::from(id)));
            }
            r.course = Some(course());
            assert_eq!(r.cant_work(), cant, "waits: {waits}");
        }
    }

    /// (@engine-architect, @domain-eng) This machine keeps no state from before the two parted. The second time in a row it is clear that there won't be one. If the next one begins from another frame, or comes to
    /// nothing for another reason, it isn't, nor while one with somebody else is worked out, after which the parting may lie elsewhere (@chunks-reviewer). A job for places counts for nothing. Red with each reason
    /// counted, and with none; with nothing cleared as one begins, a player went to the others' world in the middle of a return that would have worked.
    #[test]
    fn without_a_state_from_before_no_try_is_of_use() {
        let of = |theirs: Vec<Whose>| Job { theirs, ..Job::of(Frame(65), None) };
        let (back, places) = (of(vec![now_of(B)]), of(Vec::new()));
        let mut r = Returning::default();
        let without = |r: &mut Returning, job: &Job, apart: u64| {
            let before = r.no_state;
            r.failed(1, Failed::NoState, at(1.0));
            r.has_no_state(job, before, Frame(apart));
        };
        without(&mut r, &back, 900);
        assert!(!r.cant_work(), "once");
        without(&mut r, &back, 900);
        assert!(r.cant_work(), "twice");
        without(&mut r, &back, 1_200);
        assert!(!r.cant_work(), "from another frame");
        without(&mut r, &back, 1_200);
        assert!(r.cant_work());
        for other in [Failed::NoState, Failed::Open, Failed::Refused] {
            r.failed(1, other, at(2.0));
            assert!(!r.cant_work(), "{other:?}: the others may only not have their histories yet");
            without(&mut r, &back, 1_200);
            assert!(!r.cant_work(), "in a row");
        }
        without(&mut r, &back, 1_200);
        assert!(r.cant_work());
        r.has_a_state(&places);
        assert!(r.cant_work(), "a few places say nothing of it");
        r.has_a_state(&back);
        assert!(!r.cant_work(), "one with somebody else has begun");
        for _ in 0..3 {
            without(&mut r, &places, 900);
        }
        assert!(!r.cant_work(), "that was no return");
        without(&mut r, &back, 1_200);
        without(&mut r, &back, 1_200);
        r.nobody_is_apart();
        assert!(!r.cant_work(), "the next time apart begins anew");
    }

    /// (@chunks-reviewer) Somebody asks for notes twice a second and is told "not yet". After a second this machine steps again to have them, once: the notes may be gone by the next question, and it doesn't
    /// begin again for that. It does if they ask from earlier on. After a pause it isn't at once either. Red with each question counting, and with the time before a pause.
    #[test]
    fn notes_are_made_once_for_each_question() {
        let at = |half: i64| HostTime(half * 500_000_000);
        let mut told = ToldNotYet::anew(at(0));
        let mut asked = |from: u64, halves: std::ops::Range<i64>| {
            halves.filter(|n| told.is_to_note(Frame(from), at(*n))).collect::<Vec<_>>()
        };
        assert_eq!(asked(900, 0..40), [2]);
        assert_eq!(asked(840, 40..60), [40], "from earlier on");
        assert_eq!(asked(900, 60..80), Vec::<i64>::new(), "it has those");
        assert_eq!(asked(840, 120..140), Vec::<i64>::new(), "after 20 s, which is no pause yet");
        assert_eq!(asked(600, 200..220), [202], "after a pause");
        assert_eq!(asked(100_000, 300..320), [302], "after a pause, and from later on: that is another time apart");
    }

    /// (`l45-1221d`, @physics-2) Somebody asks for notes once a second. Whenever it was that they turned out not to be there, now or only as they were to be put together, it counts: the log says why, after a second this machine begins to
    /// note for them, and only an answer ends it. Red with it forgotten at each question, as it was for notes that are put together beside the game: then it never came to noting.
    #[test]
    fn whoever_is_told_not_yet_again_and_again_gets_notes_made_for_them() {
        let all = Presences::default();
        let what = ApartOf { of: A, old: None, from: Frame(900), ask: ApartAsk::Noted { upto: Frame(2_000) } };
        let mut r = Returning::default();
        let told = |r: &mut Returning, secs: std::ops::Range<u32>, why: Option<&str>| -> Vec<(u32, u64)> {
            let one = |n: u32| {
                let s = step(at(f64::from(n)), &[B], &all);
                r.is_told(B, &what, why.map(str::to_string), &s).map(|from| (n, from.0))
            };
            secs.filter_map(one).collect()
        };
        let from = told(&mut r, 0..10, Some("they aren't there"));
        assert!(matches!(from[..], [(1, from)] if from > 900), "once: {from:?}");
        assert!(r.take_lines().join(" ").contains("they aren't there"));
        assert_eq!(told(&mut r, 10..11, None), []);
        assert_eq!(told(&mut r, 11..12, Some("they aren't there")), [], "after an answer it counts anew");
        // Meanwhile they ask for the history from earlier on.
        let past =
            ApartOf { from: Frame(600), ask: ApartAsk::Past { to: Frame(900), cubes: Vec::new() }, ..what.clone() };
        for why in [None, Some("it isn't there".to_string())] {
            assert_eq!(r.is_told(B, &past, why, &step(at(12.5), &[B], &all)), None);
        }
        assert_eq!(told(&mut r, 13..16, Some("they aren't there")).len(), 1, "for the history it hasn't begun to note");
    }

    /// (Case 46, `l46-1001b`) A return doesn't go in for a guess. The log says which one, where it lies and why, and it is planned anew at once without the places it was in. The second time for the same one, with
    /// nothing new from the others, trying again is of no use. Another guess or another place counts anew, and from where on it was worked out. Red with the guess not named, and with each time counted by itself.
    ///
    /// (Case 45, `l45-1050e`) That it is to go in as of another frame than the last time, or that there are other guesses with it, is no reason to begin the count anew: somebody planned eight times and failed four, and stood in
    /// everybody's way for as long. If there are fewer, and places to leave out for them, it goes on.
    #[test]
    fn a_return_that_twice_doesn_t_go_in_for_the_same_guess_is_given_up() {
        let mut r = Returning::default();
        let job = |as_of: u64| Job {
            id: 1,
            theirs: vec![Whose { old: None, who: B }],
            ..Job::of(Frame(65), Some(Frame(as_of)))
        };
        let open = |lies: i128, since: u64| StillOpen {
            id: Some(ObjectId::from_u128(0xabc)),
            lies: Some(cell(lies)),
            since: Frame(since),
            why: OpenWhy::Meanwhile,
            without: [cell(lies)].into(),
        };
        let told = |r: &mut Returning, as_of: u64, o: StillOpen| {
            r.is_open(&job(as_of), vec![o], at(1.0));
            (r.cant_work(), r.take_lines())
        };
        let (cant, lines) = told(&mut r, 90, open(3, 70));
        assert!(!cant, "once");
        let all = lines.join(" ");
        assert!(all.contains("abc") && all.contains("[3, ") && all.contains("became one"), "{all}");
        assert!(told(&mut r, 90, open(3, 72)).0, "the same one twice, whenever it became one");
        assert!(told(&mut r, 95, open(3, 70)).0, "as of another frame: that is no other reason");
        assert!(!told(&mut r, 95, open(4, 70)).0, "in another place: that is another reason");
        assert!(told(&mut r, 90, open(4, 70)).0);
        let some = |lies: &[i128], left: bool| -> Vec<StillOpen> {
            let of = lies.iter().map(|c| open(*c, 70));
            of.map(|o| if left { o } else { StillOpen { without: BTreeSet::new(), ..o } }).collect()
        };
        for (first, then, left, cant) in [
            (&[1, 2, 3][..], &[2, 3][..], true, false),
            (&[1, 2, 3], &[2, 3], false, true),
            (&[1, 2, 3], &[2, 3, 4], true, true),
            (&[1, 2], &[3, 4], true, false),
        ] {
            let mut r = Returning::default();
            r.is_open(&job(90), some(first, true), at(1.0));
            assert!(!r.cant_work(), "once");
            r.is_open(&job(95), some(then, left), at(1.0));
            assert_eq!(r.cant_work(), cant, "{first:?}, then {then:?}, with places to leave out: {left}");
        }
        let mut r3 = Returning::default();
        told(&mut r3, 90, open(3, 70));
        let later = Job { apart: Frame(70), parted: Frame(70), ..job(90) };
        r3.is_open(&later, vec![open(3, 70)], at(1.0));
        assert!(!r3.cant_work(), "it begins from elsewhere");
        // One that would always stop at the same place (@chunks-reviewer): twice it stops early, and that counts for nothing, since it never got so far as to not go in. The next two go to the end, and then it is
        // given up. The log says when it stopped, and for what. Red if stopping early counts, and red if it stops early each time: then nothing ever ends it.
        let mut r4 = Returning::default();
        for times in 1..=2 {
            assert_eq!(r4.stops_open_for(&job(90)), Some(OPEN_FOR), "{times}");
            r4.stops_early(&job(90), (Frame(77), at(1.0)), vec![open(3, 70)], at(5.5));
            let lines = r4.take_lines().join(" ");
            let says = format!("stopped early ({times} of 2), at step 77 of 90, after 4.5 s, for the place of level");
            assert!(lines.contains(&says), "{lines}");
            assert!(!r4.cant_work(), "{times}");
        }
        assert_eq!(r4.stops_open_for(&job(95)), None, "to the end, whatever frame it is to go in as of");
        assert!(!told(&mut r4, 95, open(3, 70)).0, "the first one that was worked out");
        assert_eq!(r4.stops_open_for(&job(95)), None);
        assert!(told(&mut r4, 95, open(3, 70)).0, "the second one");
        let later = Job { apart: Frame(70), parted: Frame(70), ..job(90) };
        assert_eq!(r4.stops_open_for(&later), Some(OPEN_FOR), "they parted once more");
        assert_eq!(r4.stops_open_for(&job(90)), None, "and that doesn't begin the count of the first parting anew");
        r4.nobody_is_apart();
        assert_eq!(r4.stops_open_for(&job(90)), Some(OPEN_FOR));
        for alone in [Job { theirs: vec![], ..job(95) }, Job { anew: true, ..job(95) }] {
            assert_eq!(
                Returning::default().stops_open_for(&alone),
                None,
                "nobody else could take the place: {alone:?}"
            );
        }
        // One for places alone, or one that is in and is worked out once more, says nothing of it (@chunks-reviewer).
        let mut r2 = Returning::default();
        let alone = Job { theirs: vec![], ..job(95) };
        let anew = Job { anew: true, ..job(95) };
        for j in [&alone, &alone, &anew, &anew] {
            r2.is_open(j, vec![open(4, 70)], at(1.0));
            assert!(!r2.cant_work() && r2.take_lines().len() > 1, "{j:?}");
        }
        assert!(!told(&mut r2, 95, open(4, 70)).0);
        r2.is_open(&alone, vec![open(4, 70)], at(1.0));
        assert!(told(&mut r2, 95, open(4, 70)).0, "one in between doesn't begin the count anew");
        r.failed(1, Failed::Refused, at(2.0));
        assert!(!r.cant_work(), "in a row");
        told(&mut r, 95, open(4, 70));
        told(&mut r, 95, open(4, 70));
        r.nobody_is_apart();
        assert!(!r.cant_work(), "the next time apart begins anew");
    }

    /// (@engine-architect; case 44) One of two only ever says "not yet", and three times something is lacked. That takes ten minutes, and not ten more for each time: whoever gave nothing for so long
    /// isn't asked again in this return. The other one gives it each time. In the next return the first one is asked as before. Red with them asked again: then it takes forty.
    #[test]
    fn whoever_gives_nothing_for_ten_minutes_is_not_waited_for_again() {
        let all = Presences::default();
        let gave = Arc::new(Mutex::new(Vec::new()));
        let small = Fake { gave: gave.clone(), runs: 0, lacks: 3 };
        let mut r = Returning::default();
        let mut job = Job::of(Frame(65), Some(Frame(90)));
        (job.ours, job.theirs) = (vec![now_of(A)], vec![now_of(B), now_of(C)]);
        job.lay.insert(ObjectId::from_u128(5), BTreeSet::from([cell(7)]));
        let places = [BTreeMap::new(), BTreeMap::from([((cell(4), false), Frame(65))])];
        let needs = needs_of(&job, places, &r.not_asked(A), at(0.0));
        let task = Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick");
        let stage = Stage::Working { task, needs, waits: true };
        r.doing = Some(Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage });
        let mut now = 0.0;
        loop {
            let (mut d, mut apart) = (r.doing.take().expect("it is under way"), ApartPlayers::default());
            let there = r.work_on(&mut d, &step(at(now), &[A, B, C], &all), &mut apart);
            r.doing = Some(d);
            if there.expect("nothing fails").is_some() {
                break;
            }
            let asked: Vec<ApartOf> = apart.under_way().map(|(_, w)| w.clone()).collect();
            for w in asked {
                let gives = (w.of == C).then(|| Bytes::from(vec![1; 3]));
                r.past(&w, gives, w.of == B, at(now));
            }
            now += 0.5;
            assert!(now < 900.0, "it is never there");
        }
        assert!((600.0..610.0).contains(&now), "it took {now} s");
        assert_eq!(
            gave.lock().unwrap().len(),
            4,
            "C gave what was asked for first, and each time something was lacked"
        );
        assert_eq!(r.not_asked(A), BTreeSet::from([A, B]));
        r.failed(0, Failed::NoState, at(now));
        assert_eq!(r.not_asked(A), BTreeSet::from([A]), "the next one asks B again");
    }

    /// (@engine-architect) A return waits for B's history when the link to B is quiet: the request is under way, or B has just said "not yet". After ten seconds B is back, is asked again, and what it gives
    /// counts. After forty the return has gone on without it: half a minute after B was last heard. Red with what is asked of B let go as soon as there is no link: nothing of B's counts in either.
    #[test]
    fn a_link_that_is_quiet_for_a_moment_costs_nobody_their_history() {
        let all = Presences::default();
        for (not_yet, quiet) in [(false, 10), (true, 10), (false, 40), (true, 40)] {
            let gave = Arc::new(Mutex::new(Vec::new()));
            let small = Fake { gave: gave.clone(), runs: 0, lacks: 0 };
            let mut r = waits_for(&[B]);
            let Some(Doing { stage: Stage::Working { task, .. }, .. }) = &mut r.doing else { panic!("it is") };
            *task = Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick");
            let mut apart = ApartPlayers::default();
            // B is heard for the last time after 5 seconds.
            let back = 5 + quiet;
            let there = (0..120).find(|secs| {
                let now = at(f64::from(*secs));
                let linked = if (6..back).contains(secs) { &[C][..] } else { &[B, C] };
                r.sees(&step(now, linked, &all), &mut apart);
                for e in apart.events() {
                    let ApartEvent::DidntCome { what, later, .. } = e else { panic!("{e:?}") };
                    r.past(&what, None, later, now);
                }
                let asked: Vec<ApartOf> = apart.under_way().map(|(_, w)| w.clone()).collect();
                if not_yet && *secs == 5 {
                    asked.iter().for_each(|w| r.past(w, None, true, now));
                    apart = ApartPlayers::default();
                } else if *secs == back + 2 {
                    asked.iter().for_each(|w| r.past(w, Some(Bytes::from_static(&[1])), false, now));
                }
                let mut d = r.doing.take().expect("it is under way");
                let there = r.work_on(&mut d, &step(now, linked, &all), &mut apart);
                r.doing = Some(d);
                there.expect("nothing fails").is_some()
            });
            let there = there.expect("it is there in the end");
            let gave = gave.lock().unwrap().len();
            if quiet == 10 {
                assert!((back + 2..back + 6).contains(&there) && gave == 1, "{not_yet}: {there}, {gave}");
            } else {
                assert!((35..40).contains(&there) && gave == 0, "{not_yet}: {there}, {gave}");
            }
        }
    }

    /// (Case 4, 704 part 4; @engine-architect, @chunks-reviewer) Of two who are asked for a history one loses their part of the world, and gives nothing until they are in the others', two minutes later. They are
    /// waited for ten seconds more, and then neither waited for nor asked for what is lacked next; the other one still is. If they are back by the next return, they are asked in it from the start. Red with
    /// them waited for: a minute for each thing that is lacked, until this player is out. And with them left out in the next one too.
    #[test]
    fn whoever_is_on_their_way_to_another_world_is_not_waited_for() {
        use pe_seams::statement::Gap;
        let ends = |again: Option<u64>| -> Ends {
            [(B, Gap { begun: Frame(80), last: Frame(70), again: again.map(Frame) })].into_iter().collect()
        };
        let mut r = Returning::default();
        let mut job = Job::of(Frame(65), Some(Frame(90)));
        (job.ours, job.theirs) = (vec![now_of(A)], vec![now_of(B), now_of(C)]);
        r.is_planned(&job, A, &Ends::default());
        let lacks = |r: &Returning| {
            let places = [BTreeMap::new(), BTreeMap::from([((cell(4), false), Frame(65))])];
            needs_of(&job, places, &r.not_asked(A), at(0.0))
        };
        let small = Fake { gave: Arc::new(Mutex::new(Vec::new())), runs: 0, lacks: 1 };
        let task = Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick");
        let mut stage = Stage::Working { task, needs: lacks(&r), waits: true };
        let asked = |stage: &Stage| -> Vec<MemberKey> {
            let Stage::Working { needs, .. } = stage else { panic!("it is worked out") };
            needs.iter().map(|n| n.what.of).collect()
        };
        for (secs, ended, waited_for) in [
            (1.0, false, vec![B, C]),
            (2.0, true, vec![B, C]),
            (11.9, true, vec![B, C]),
            (12.0, true, vec![C]),
            (13.0, true, vec![C]),
        ] {
            let ends = if ended { ends(None) } else { Ends::default() };
            r.leave_out_those_who_leave(&mut stage, &ends, at(secs));
            assert_eq!(asked(&stage), waited_for, "{secs}");
        }
        assert_eq!(r.said.iter().filter(|l| l.contains("isn't asked for their history")).count(), 1);
        assert_eq!(lacks(&r).iter().map(|n| n.what.of).collect::<Vec<_>>(), [C]);
        r.failed(0, Failed::NoState, at(14.0));
        assert_eq!(lacks(&r).iter().map(|n| n.what.of).collect::<Vec<_>>(), [B, C]);
        let Stage::Working { needs, .. } = &mut stage else { panic!("it is worked out") };
        *needs = lacks(&r);
        r.is_planned(&job, A, &ends(Some(95)));
        r.leave_out_those_who_leave(&mut stage, &ends(Some(95)), at(15.0));
        assert_eq!(asked(&stage), [B, C], "they are back");
    }

    /// (Case 4, l4-757d) What is stepped again from after the frame up to which a return is planned doesn't hold up its plan. Red with whatever is stepped again holding it up: whoever steps without a pause
    /// never plans one.
    #[test]
    fn what_is_stepped_again_from_later_on_holds_up_no_plan() {
        let until = |f: Option<u64>| Some(Holds { until: f.map(Frame), ..Holds::default() });
        assert!(!holds_up_the_plan(Frame(80), until(Some(79))));
        for holds in [until(Some(80)), until(Some(90)), until(None), None] {
            assert!(holds_up_the_plan(Frame(80), holds.clone()), "{holds:?}");
        }
    }

    /// (Case 44, l44-757c, @engine-architect) Something is stepped again here from frame 80 on. The two are compared up to where this history became a mixture: from before that notes are given, and say that they
    /// end there, and so is a history up to there. If they would end too early for it, it is "not yet" as before: notes that end early count as those of somebody too slow, who is left out after ten seconds.
    /// The same goes for the frame that whoever asks has to reach: this one may have everybody's actions in, and so no end of its own (case 45, l45-884).
    /// Red with "not yet" for as long as anything is stepped again, and with notes given that end too early, and with this one's own end alone.
    #[test]
    fn what_was_before_the_frame_from_which_it_steps_again_is_given() {
        let (all, w) = (Presences::default(), World { apart: Some(Frame(65)), steps: false });
        let s = step(at(1.0), &[B], &all);
        let r = Returning { odd: Odd { steps_after: Some(Frame(80)), ..Odd::default() }, ..Returning::default() };
        let say = |until: Option<u64>, ask: ApartAsk| {
            let what = ApartOf { of: A, old: None, from: Frame(60), ask };
            let of = (Some(&w as &dyn Returns), &Newest::default());
            let holds = Holds { until: until.map(Frame), ..Holds::default() };
            r.give(&what, &s, &BTreeSet::from([A]), of, (Some(holds), Some(Frame(90))), &mut |_| {
                Some(Signature([1; 64]))
            })
        };
        // By this one's own end, and by the one that whoever asks has to reach.
        for (until, upto) in [(Some(70), u64::MAX), (None, 79), (Some(85), 79), (Some(70), 79)] {
            let (word, bytes) = say(until, ApartAsk::Noted { upto: Frame(upto) });
            assert!(matches!(word, Word::Here(_)), "{until:?}, {upto}: {word:?}");
            assert_eq!(Noted::from_bytes(&bytes).expect("notes").reaches, Frame(79), "{until:?}, {upto}");
        }
        for (until, upto) in [(Some(80), u64::MAX), (Some(85), 80), (None, 80), (None, u64::MAX)] {
            let word = say(until, ApartAsk::Noted { upto: Frame(upto) }).0;
            assert_eq!(word, Word::NotYet, "{until:?}, {upto}: they would end too early");
        }
        let past = |to: u64| ApartAsk::Past { to: Frame(to), cubes: vec![(cell(4), false)] };
        assert!(matches!(say(Some(70), past(79)).0, Word::Here(_)));
        assert_eq!(say(Some(70), past(80)).0, Word::NotYet);
    }

    /// (Case 44) This player has gone over to the others' world. What they are asked for from before that they don't have any more, and they say so at once, also while something is being stepped again.
    /// What is from after it is given as ever, and so is what they noted. Red with "not yet" said to it: whoever asks waits for a minute then.
    #[test]
    fn whoever_has_gone_over_says_that_their_old_history_is_gone() {
        let all = Presences::default();
        let (s, holds) = (step(at(1.0), &[B], &all), Holds::default());
        let mut r = Returning::default();
        let say = |r: &Returning, steps: bool, from: u64, ask: ApartAsk| {
            let what = ApartOf { of: A, old: None, from: Frame(from), ask };
            let w = World { apart: Some(Frame(65)), steps };
            let of = (Some(&w as &dyn Returns), &Newest::default());
            let holds = (Some(holds.clone()), Some(Frame(90)));
            r.give(&what, &s, &BTreeSet::from([A]), of, holds, &mut |_| Some(Signature([1; 64]))).0
        };
        let past = || ApartAsk::Past { to: Frame(90), cubes: vec![(cell(4), false)] };
        assert!(matches!(say(&r, false, 60, past()), Word::Here(_)));
        assert_eq!(say(&r, true, 60, past()), Word::NotYet);
        r.begin_anew(Frame(70));
        for steps in [false, true] {
            assert_eq!(say(&r, steps, 69, past()), Word::Not, "{steps}");
        }
        assert!(matches!(say(&r, false, 70, past()), Word::Here(_)));
        assert_eq!(say(&r, true, 70, past()), Word::NotYet);
        assert!(matches!(say(&r, false, 60, ApartAsk::Noted { upto: Frame(u64::MAX) }), Word::Here(_)));
    }

    /// (Case 46, `l46-1107a`, @chunks-reviewer) What this player's return came to they say at once, also while something is being stepped again, as nearly always right after a return: until then whoever asks passes
    /// over what they tell of single things. If one of a later frame is in, none comes as of that one any more. Red with "not yet" for as long as anything is stepped again: that took half a minute.
    #[test]
    fn what_a_return_came_to_is_said_while_something_is_stepped_again() {
        let all = Presences::default();
        let (s, mut r) = (step(at(1.0), &[B], &all), Returning::default());
        let say = |r: &Returning, of: MemberKey, from: u64| {
            let what = ApartOf { of, old: None, from: Frame(from), ask: ApartAsk::Worked };
            let w = World { apart: Some(Frame(65)), steps: true };
            let holds = (Some(Holds::default()), Some(Frame(90)));
            let world = (Some(&w as &dyn Returns), &Newest::default());
            r.give(&what, &s, &BTreeSet::from([A]), world, holds, &mut |_| Some(Signature([1; 64])))
        };
        assert_eq!(say(&r, A, 70).0, Word::NotYet, "it isn't in yet");
        r.alike.is_in(Frame(70), [(cell(4), Hash([5; 32]))].into(), [B].into(), [], at(1.0));
        let (word, bytes) = say(&r, A, 70);
        assert!(matches!(word, Word::Here(_)), "{word:?}");
        assert_eq!(Some(bytes.to_vec()), r.alike.give(Frame(70)));
        assert_eq!(say(&r, A, 69).0, Word::Not, "one of a later frame is in");
        assert_eq!(say(&r, A, 71).0, Word::NotYet, "that one may still come");
        assert_eq!(say(&r, B, 70).0, Word::Not, "nobody says it for another");
    }

    /// (@chunks-reviewer) Whoever has theirs in as of an earlier frame than somebody else says that there is none as of that one, once nothing more is to come: else each would take the other one's word for that of the world before,
    /// for three minutes. Not while one is planned or under way, or while something is held back that has to go in. Red with "not yet" for as long as the last return is looked back at.
    #[test]
    fn whoever_is_through_says_so_whatever_frame_theirs_went_in_as_of() {
        let mut r = Returning::default();
        assert!(!r.is_through(false), "none is in");
        r.alike.is_in(Frame(90), [(cell(4), Hash([5; 32]))].into(), [B].into(), [], at(1.0));
        assert!(r.is_through(false) && !r.is_through(true), "whether anything is held back");
        // The results of returns from before a second dropout are still kept: whoever asks may be another one's world since then, with nothing of theirs here yet.
        let held = |who, again, count| {
            let old = None;
            HeldBack { who, again, anew: None, old, out: false, left: false, count, first: None }
        };
        let to_go_in = |h: HeldBack| is_to_go_in(&[h], &B);
        assert!(to_go_in(held(B, Some(Some(Frame(200))), 0)) && to_go_in(held(B, Some(None), 0)));
        assert!(to_go_in(held(A, None, 3)) && !to_go_in(held(A, Some(Some(Frame(200))), 0)), "somebody else's");
        assert!(!to_go_in(held(B, None, 0)) && !is_to_go_in(&[], &B));
        r.course = Some(new_course(Config { me: A, hz: 60.0, strip: STRIP }, false));
        assert!(r.is_through(false), "it looks back at the last one");
        let planned = Course::new(Config { me: A, hz: 60.0, strip: STRIP }).waiting_for(B);
        let was = r.course.replace(planned);
        assert!(!r.is_through(false), "another one is planned, and waits for B's word");
        r.course = was;
        let job = Job::of(Frame(65), Some(Frame(90)));
        let stage = Stage::Waits;
        r.doing = Some(Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage });
        assert!(!r.is_through(false), "another one is under way");
    }

    /// (Case 45, `l45-1175b`) What others tell of single things waits from the plan on until the return begins to go in, and not for one that is in and is worked out once more. Red with it over once the small world is
    /// there: then it can still wait for the others for minutes.
    #[test]
    fn words_wait_from_the_plan_on_until_the_return_goes_in() {
        let of = |stage: Stage, anew: bool| {
            let mut job = Job::of(Frame(65), Some(Frame(90)));
            job.anew = anew;
            let doing = Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage };
            Returning { doing: Some(doing), ..Returning::default() }.joins_as_of()
        };
        let task = || {
            let small = Fake { gave: Arc::new(Mutex::new(Vec::new())), runs: 0, lacks: 1 };
            Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick")
        };
        let works = || Stage::Working { task: task(), needs: Vec::new(), waits: true };
        for stage in [Stage::Waits, works(), Stage::There { task: task(), joined: None }] {
            assert_eq!(of(stage, false), Some(Frame(90)));
        }
        assert_eq!((of(works(), true), of(Stage::Late(Frame(95)), false)), (None, None));
        assert_eq!(Returning::default().joins_as_of(), None);
    }

    /// (@engine-architect, @chunks-reviewer; case 44) Somebody whose history a return is made of goes over to another world while it is worked out, or while it waits to be (@world-model). It is out of date from
    /// then on if their part ended before the frame as of which it goes in, and goes on if it ended there or later. Not by the end of their part alone, nor by their having gone over before it was
    /// planned. Red with the end enough, with one that ended later, without a look at one that waits, and with only their last end looked at as it is planned.
    #[test]
    fn a_return_is_out_of_date_once_one_of_them_has_gone_over() {
        use pe_seams::statement::Gap;
        let gap =
            |begun, last, again: Option<u64>| Gap { begun: Frame(begun), last: Frame(last), again: again.map(Frame) };
        let ends = |of_b: &[Gap]| -> Ends { of_b.iter().map(|g| (B, *g)).collect() };
        let doing = |stage: Stage| {
            let mut job = Job::of(Frame(65), Some(Frame(90)));
            (job.ours, job.theirs) = (vec![now_of(A)], vec![now_of(B), now_of(C)]);
            Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage }
        };
        let works = || {
            let small = Fake { gave: Arc::new(Mutex::new(Vec::new())), runs: 0, lacks: 1 };
            let task = Task::new(Box::new(small), Some(CHUNK_INLINE)).expect("in the tick");
            Stage::Working { task, needs: Vec::new(), waits: true }
        };
        for d in [doing(works()), doing(Stage::Waits)] {
            for before in [vec![], vec![gap(20, 10, Some(30))]] {
                let mut r = Returning::default();
                r.is_planned(&d.job, A, &ends(&before));
                let with = |last, again| ends(&[&before[..], &[gap(100, last, again)]].concat());
                assert_eq!(r.is_outdated(&d, &ends(&before)), None, "{before:?}");
                for (last, again, out) in
                    [(89, None, None), (89, Some(120), Some(B)), (90, Some(120), None), (95, Some(120), None)]
                {
                    assert_eq!(r.is_outdated(&d, &with(last, again)), out, "{before:?}, {last}, {again:?}");
                }
                r.is_planned(&d.job, A, &with(89, Some(120)));
                assert_eq!(r.is_outdated(&d, &with(89, Some(120))), None, "{before:?}: made of what they have now");
                // Whatever their last end says.
                for last in [gap(200, 95, None), gap(200, 60, Some(100)), gap(200, 60, None)] {
                    let all = ends(&[&before[..], &[gap(100, 89, Some(120)), last]].concat());
                    r.is_planned(&d.job, A, &all);
                    assert_eq!(r.is_outdated(&d, &all), None, "{before:?}, {last:?}: planned with it");
                }
            }
        }
        assert_eq!(Returning::default().is_outdated(&doing(Stage::Late(Frame(95))), &ends(&[])), None);
        // The plan goes by the newest, too (@diverge-eng).
        assert_eq!(went_over(&ends(&[gap(100, 89, Some(120)), gap(200, 150, None)]), &B), Some(Frame(120)));
    }

    /// Everybody of a side is asked for its history, but not this machine itself. The small world steps only once all have answered, or there is
    /// nobody left to ask; whoever says "not yet" is asked again after a second, and for 20 at most. What it lacks then is asked for on both
    /// sides, a thing wherever it lay, but not of somebody whose answer didn't go with this machine's. Red if one answer is enough, and if
    /// a wrong one ends it.
    #[test]
    fn a_small_world_gets_what_it_lacks_from_everybody_who_was_there() {
        for on_a_thread in [false, true] {
            let all = Presences::default();
            let gave = Arc::new(Mutex::new(Vec::new()));
            let small = Fake { gave: gave.clone(), runs: 0, lacks: 1 };
            let mut r = Returning::default();
            let mut job = Job::of(Frame(65), Some(Frame(90)));
            (job.ours, job.theirs) =
                (vec![now_of(A)], vec![now_of(B), now_of(C), Whose { old: Some(Frame(80)), who: C }]);
            job.lay.insert(ObjectId::from_u128(5), BTreeSet::from([cell(7)]));
            let places = [BTreeMap::new(), BTreeMap::from([((cell(4), false), Frame(65))])];
            let needs = needs_of(&job, places, &r.not_asked(A), at(0.0));
            let task = Task::new(Box::new(small), (!on_a_thread).then_some(CHUNK_INLINE)).expect("a thread");
            let stage = Stage::Working { task, needs, waits: true };
            r.doing = Some(Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: None, waits: None, stage });
            let tick = |r: &mut Returning, now: f64, apart: &mut ApartPlayers, linked: &[MemberKey]| {
                let mut d = r.doing.take().expect("it is under way");
                let there = r.work_on(&mut d, &step(at(now), linked, &all), apart);
                r.doing = Some(d);
                there
            };
            let asked = |apart: &ApartPlayers| apart.under_way().map(|(_, w)| w.clone()).collect::<Vec<_>>();
            let bytes = |b: u8| Some(Bytes::from(vec![b; 3]));

            let mut apart = ApartPlayers::default();
            assert_eq!(tick(&mut r, 0.0, &mut apart, &[A, B, C]), Ok(None));
            let first = asked(&apart);
            assert_eq!(
                first.iter().map(|w| (w.of, w.old, w.from)).collect::<Vec<_>>(),
                [(B, None, Frame(65)), (C, None, Frame(65))]
            );
            let (b, c) = (first[0].clone(), first[1].clone());
            r.past(&b, bytes(1), false, at(0.5));
            r.past(&c, None, true, at(0.5));
            // C isn't ready yet.
            let mut apart = ApartPlayers::default();
            assert_eq!(tick(&mut r, 1.0, &mut apart, &[A, B, C]), Ok(None));
            assert_eq!(asked(&apart), []);
            assert_eq!(tick(&mut r, 1.6, &mut apart, &[A, B, C]), Ok(None));
            assert_eq!(asked(&apart), std::slice::from_ref(&c));
            // What they give then is wrong.
            r.past(&c, bytes(9), false, at(2.0));
            let mut apart = ApartPlayers::default();
            let mut now = 2.0;
            while asked(&apart).is_empty() {
                assert_eq!(tick(&mut r, now, &mut apart, &[A, B, C]), Ok(None));
                now += 0.01;
                if on_a_thread {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(now < 60.0, "it asks for nothing more");
            }
            let more = asked(&apart);
            let [ApartOf { of: B, old: None, from: Frame(65), ask: ApartAsk::Past { to: Frame(90), cubes } }] =
                &more[..]
            else {
                panic!("{more:?}")
            };
            assert_eq!(cubes, &[(cell(7), false)], "where the thing lay; and its own side is only itself");
            assert_eq!((r.counts.wrong, r.not_asked(A)), (1, BTreeSet::from([A, C])));
            // B has gone: nobody is left to ask, and it goes on with what it has.
            let mut apart = ApartPlayers::default();
            r.past(&more[0], None, false, at(now));
            let mut there = Ok(None);
            while there == Ok(None) {
                there = tick(&mut r, now, &mut apart, &[A]);
                now += 0.01;
                if on_a_thread {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(now < 120.0, "it is never there");
            }
            assert_eq!(there, Ok(Some(vec![[cell(6), cell(7)].into()])));
            assert_eq!(*gave.lock().unwrap(), [(1, vec![1; 3])]);
        }
    }
}
