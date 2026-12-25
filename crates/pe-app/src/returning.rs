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
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::apart::{MAX_CUBES, signed_bytes};
use pe_diverge::course::{Answer, Config, Here, Starts, Whose};
use pe_diverge::returned::{Base, Side};
use pe_diverge::{ApartAsk, ApartEvent, ApartOf, ApartPlayers, Course, Did, Do, Job, MAX_COPIES, Offered, Said, Word};
use pe_seams::holding::{Holds, HoldsBack};
use pe_seams::noted::Noted;
use pe_seams::presence::{KnownBefore, Presences, Trail};
use pe_seams::returning::{
    Begins, Cube, Failed, GivesPast, LeavesOut, Newest, Own, Ran, Returns, ToWorkOut, Together, Version, WorksOut,
};
use pe_seams::statement::Ends;
use pe_seams::{Agreement, CellKey, Frame, Hash, HostTime, MemberKey, Replica, Signature};
use pe_world::presence::{Copied, Started};

use crate::their_world::{SOON, Theirs};
use crate::walking::{Guessed, Join, OnceMore, Step, Walking, has_since};

mod alike;
pub mod card;
mod copies;
mod giving;
mod offers;
pub mod told;

/// How far beyond its box something may count for what moves there, m: a touch, and twice the farthest that anything moves in a frame.
const STRIP: f64 = pe_replica::replica::telling::STRIP;
/// How many frames the small world steps before it looks whether anybody wants something of it.
const CHUNK: u64 = 32;
/// The same where it has no thread of its own, in each tick.
const CHUNK_INLINE: u64 = 256;
/// How soon somebody who says "not yet" is asked again for a history, and how long that goes on.
const AGAIN: Duration = Duration::from_secs(1);
const WITHIN: Duration = crate::way_out::LONGEST;
/// How long somebody who isn't heard any more still counts as heard for a history of theirs, and for whether a return gets on: a link may be quiet for a moment, and in games it was for 5 to 20 s
/// (@chunks-reviewer).
const LATELY: Duration = Duration::from_secs(30);
/// How long somebody whose part of the world has ended is still asked for their history: they answer until the world that they go to is there beside theirs.
const LEAVES: Duration = Duration::from_secs(10);
/// After how long a return that is still under way is told of.
const LONG: Duration = Duration::from_secs(30);
/// How long words are counted that come too late to put a return right by them.
const COUNTED: Duration = Duration::from_secs(480);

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
    dropped: Vec<(MemberKey, pe_seams::ObjectId)>,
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
                Err(Failed::Open) => match self.world.guesses_from_before(&fetch) {
                    places if places.is_empty() => Heard::Failed(Failed::Open),
                    places => Heard::CantBegin(places),
                },
                Err(e) => Heard::Failed(e),
            }),
        }
    }

    fn go(&mut self, frames: u64) -> Heard {
        let said = match self.world.run(frames) {
            Ok(Ran::To(f)) => return Heard::At(f),
            Ok(Ran::There) => Heard::There(self.world.went()),
            Ok(Ran::Lacks { places, things }) => Heard::Lacks { places, things },
            Ok(Ran::CantBegin(places)) => Heard::CantBegin(places),
            Err(e) => Heard::Failed(e),
        };
        self.goes = false;
        said
    }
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
            crate::world::lower_priority();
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
        std::thread::Builder::new().name("return".into()).spawn(run).ok()?;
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
}

/// For tests: what goes wrong with a return on this machine.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Odd {
    /// It never gives its notes.
    pub mute: bool,
    /// It reckons with a place to work out that nobody else ever heard of.
    pub strange: bool,
    /// It does nothing of its own about it before this frame, but answers.
    pub from: Option<Frame>,
    /// Up to this frame something of its own history is always stepped again, so that nothing can be worked out from it.
    pub busy: Option<Frame>,
    /// From the first of these frames until the second it steps something of its own history again, as after somebody's late actions: it says "not yet" to everybody, and does nothing about it itself.
    pub steps: Option<(Frame, Frame)>,
    /// Its notes and states from before this frame count as gone, as after another return shortly before ([`Noted::since`]).
    pub since: Option<Frame>,
}

#[cfg(test)]
impl Odd {
    fn steps_at(&self, at: Frame) -> bool {
        self.steps.is_some_and(|(from, until)| (from..until).contains(&at))
    }

    fn noted(self, n: Noted) -> Noted {
        Noted { since: n.since.max(self.since.unwrap_or_default()), ..n }
    }
}

#[derive(Default)]
pub struct Returning {
    course: Option<Course>,
    /// The places that somebody was given as a guess meanwhile.
    guessed: Guessed,
    /// The places that the small world that has just come to nothing can't begin with here.
    cant_begin: BTreeSet<CellKey>,
    #[cfg(test)]
    pub(crate) odd: Odd,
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
    made_of: BTreeMap<MemberKey, Option<Frame>>,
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
    news: Option<told::News>,
    placed: Option<Did>,
    /// What the admins are asked, and the versions that are kept before they answer.
    shown: card::Shown,
    /// From when on others are heard again who aren't one with this side yet.
    heard: BTreeMap<MemberKey, Frame>,
    /// Since when this machine works on a return whose other side is the larger one, over all its tries.
    long: Option<HostTime>,
    /// What came of it is compared with the others'.
    alike: alike::Alike,
    /// Real states of cells that were used without them.
    copies: copies::Copies,
    /// Those that this machine has itself, until everybody knows of it, and what others offered.
    offers: offers::Offers,
    /// To be said by this player ([`Returning::take_real`]).
    real: Vec<(copies::Which, Frame)>,
    /// Histories that others asked for and that are being gathered.
    giving: giving::Giving,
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

/// From when on `who` counts again after the last end of their part ([`pe_seams::statement::Gap::again`]).
fn went_over(ends: &Ends, who: &MemberKey) -> Option<Frame> {
    ends.of(who).last()?.again
}

struct HereNow<'a> {
    trail: Option<&'a Trail>,
    /// When whom left last ([`Trail::left`]), as far as it was asked.
    left: RefCell<BTreeMap<MemberKey, Option<Frame>>>,
    log: &'a dyn HoldsBack,
    r: &'a dyn Returns,
    side: &'a BTreeSet<MemberKey>,
    present: Frame,
    now: &'a Now<'a>,
    ends: Ends,
    /// What somebody who came there was given as a guess ([`Walking::gave_as_guess`]).
    guessed: &'a Guessed,
    #[cfg(test)]
    unheard: Option<(MemberKey, Frame)>,
    #[cfg(test)]
    odd: Odd,
}

impl Here for HereNow<'_> {
    fn log(&self) -> &dyn HoldsBack {
        self.log
    }

    fn present(&self) -> Frame {
        self.present
    }

    fn settled(&self) -> Frame {
        self.now.settled
    }

    fn shared_to(&self) -> Frame {
        // Its states from there on are kept, too.
        let from = self.r.apart().unwrap_or(self.present);
        #[cfg(test)]
        let from = from.max(self.odd.since.unwrap_or_default());
        from
    }

    fn noted(&self, from: Frame) -> Option<Noted> {
        // Somebody is held back, so this side did something alone, whether the world knows it already or not.
        self.r.apart()?;
        let noted = self.r.noted(from, self.side);
        #[cfg(test)]
        let noted = noted.map(|n| self.odd.noted(n));
        noted
    }

    fn where_they_were(&self, whose: &Whose, from: Frame) -> Noted {
        let acts = self.log.held_of(&whose.who, whose.old);
        // Of this player, and of anybody else on this side, nothing is held back: where they were is in the trail.
        self.r.where_they_were(&whose.who, from, &acts.iter().collect::<Vec<_>>(), self.trail)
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

    fn steps_before(&self) -> u64 {
        self.now.step.steps_before
    }

    fn works_out(&self, cell: &CellKey) -> bool {
        let (me, all): (_, &Presences) = (self.now.step.me, self.now.step.all);
        // Where nobody is, whoever has it does: several come to the same.
        all.has(&me, cell) || self.r.has(cell) && all.holding(cell).next().is_none()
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

    /// What an admin is asked before an old game goes in.
    pub fn question(&self) -> Box<dyn crate::joining::Course + Send> {
        Box::new(self.shown.clone())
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
        self.course.get_or_insert_with(|| Course::new(Config { me, hz, strip: STRIP })).place(job, now)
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

    /// Whether a return is still to be expected, so that nobody goes to the others' world meanwhile ([`crate::way_out`]). For each reason for which one can stand still (@engine-architect):
    ///
    /// - What it is planned by still comes in: others' notes, or actions that were never sent here. Yes.
    /// - This machine steps something of its own history again, before it is planned or before it begins. Yes.
    /// - It is being worked out and lacks nothing: this machine is at it, however slow it is. Yes.
    /// - It lacks something of somebody's history. Yes, as long as all of those are heard, `linked`, or were [`LATELY`]: they may be busy with their own, and then they say "not yet" or nothing (case 4 in 747).
    ///   Else for half a minute after something last came of it.
    /// - It is worked out, and waits for the others' word, or is being put in and stepped up to the present. Yes.
    /// - Nothing is to be planned, or it rests after one that came to nothing. No: for that there is [`crate::way_out::NEXT_ONE`].
    pub fn gets_on(&self, now: HostTime, linked: &[MemberKey]) -> bool {
        let Some(d) = &self.doing else {
            return self.steps || self.course.as_ref().is_some_and(Course::is_gathering);
        };
        let Stage::Working { needs, .. } = &d.stage else { return true };
        let heard = |who: &MemberKey| linked.contains(who) || was_linked(&self.linked, who, now);
        needs.iter().all(|n| heard(&n.what.of)) || self.moved.is_some_and(|at| now < at.plus(LONG))
    }

    /// The log has actions that the running world lacks. Nothing may go out by what the log says: no state for a joiner, no notes and no
    /// history.
    pub fn is_ahead(&self) -> bool {
        self.doing.as_ref().is_some_and(|d| matches!(d.stage, Stage::GoingOn { .. } | Stage::Late(_)))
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
        let s = now.step;
        self.sees(s, apart);
        let held = agree.holds_back().map(|h| h.held_back()).unwrap_or_default();
        let Some(r) = replica.returns() else { return };
        for h in &held {
            if let Some(Some(from)) = h.again {
                r.is_heard_again(h.who, from);
                self.heard.insert(h.who, from);
            }
        }
        if held.is_empty() && self.doing.is_none() {
            if r.apart().is_some() {
                r.together();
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
        self.give_histories(now, replica, agree, apart, walking.trail());
        self.step_copies(now, replica, apart);
        self.guessed = walking.gave_as_guess();
        self.steps = false;
        if !held.is_empty() || self.course.is_some() {
            self.tick(now, &side, replica, agree, (&mut *apart, walking.trail()));
        }
        self.placed = self.course.as_mut().and_then(Course::take_placed).or(self.placed.take());
        let again = self.course.as_ref().and_then(Course::job).filter(|j| j.anew);
        walking.are_worked_out_again(again.map(|j| j.disputed.keys().chain(j.right.keys()).copied().collect()));
        self.go_on(now, replica, agree, apart, walking);
        walking.are_to_be_fetched(self.doing.as_ref().map(|d| (d.job.id, &d.job.fetch)));
        let left = self.alike.ask(s.linked, s.now, |who, at| {
            let what = ApartOf { of: who, old: None, from: at, ask: ApartAsk::Worked };
            apart.ask(s.line, who, what, s.now)
        });
        self.counts.uncompared += left as u64;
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
        let course = self.course.get_or_insert_with(|| Course::new(cfg));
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
        // What is stepped again is another history: what is noted of it isn't sure until then.
        let steps = r.steps_again();
        #[cfg(test)]
        let steps = steps || self.odd.steps_at(present);
        if steps && course.job().is_none() {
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
            now,
            ends,
            guessed: &self.guessed,
            #[cfg(test)]
            unheard: self.unheard,
            #[cfg(test)]
            odd: self.odd,
        };
        #[cfg(test)]
        if self.odd.from.is_some_and(|from| present < from) {
            return;
        }
        let all = course.tick(s.now, s.linked, &here);
        self.said.extend(course.take_lines().into_iter().map(|l| format!("regions: {l}")));
        let over = course.take_over();
        self.are_over(over, s.now);
        for d in all {
            match d {
                Do::Ask { to, what } => {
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
                        if let Some(log) = agree.holds_back() {
                            log.take_in(&job.take.whole, &job.take.runs, None);
                        }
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

    /// Whether this machine's own history can be had now, which `job` begins with. Not while some of it is stepped again. One that goes in once more begins with what was kept from before the last
    /// joining: that is there, or never will be.
    fn has_history(&self, r: &dyn Returns, job: &Job, _present: Frame) -> bool {
        #[cfg(test)]
        if self.odd.busy.is_some_and(|until| _present < until) {
            return false;
        }
        job.anew || r.has_past()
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
                theirs: (*job.noted.0).clone(),
                copies: job.copies.iter().map(|c| c.0.clone()).collect(),
                begun: if job.copies.is_empty() { begun(&job) } else { BTreeMap::new() },
                for_all: job.for_all.clone(),
                without: job.without.clone(),
                anew: job.anew,
                entries,
                newest,
            };
            Task::new(r.work_out(what).ok()?, self.inline)
        })();
        let Some(task) = task else {
            self.failed(job.id, Failed::NoState, s.now);
            return;
        };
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
        self.long = if job.back { self.long.or(Some(s.now)) } else { None };
        self.moved = Some(s.now);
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
        self.made_of = of_now.map(|w| (w.who, went_over(ends, &w.who))).collect();
    }

    /// Who of those whose histories this return is made of has gone over to another world since it was planned, and had a part in their old one no longer than up to a frame before the one as of which it goes
    /// in. Theirs from before that are gone, and what they did after the end of their part counts for nobody: worked out all the same, it would join a side that isn't there any more. If their part ended
    /// only later, all that they did up to there counts (@chunks-reviewer, @engine-architect).
    fn is_outdated(&self, d: &Doing, ends: &Ends) -> Option<MemberKey> {
        let as_of = d.job.as_of.filter(|_| matches!(d.stage, Stage::Waits | Stage::Working { .. }))?;
        let out = |who: &MemberKey, before: &Option<Frame>| {
            ends.of(who).iter().any(|g| g.again.is_some() && g.again > *before && g.last < as_of)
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
        self.asks_all_again();
        let did = match why {
            Failed::Scripts => Did::Cant,
            Failed::NoState | Failed::Open => Did::Open,
            Failed::Refused => Did::Gone,
        };
        if let Some(c) = &mut self.course {
            c.did(id, did, now);
        }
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
                self.said.push(format!(
                    "regions: player {} has gone over to another world, so this return is planned anew",
                    alike::short(&who)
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
            match self.work_on(&mut d, s, apart) {
                Err(e) => {
                    let cant = std::mem::take(&mut self.cant_begin);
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
                match (stage, agree.holds_back()) {
                    (Some((together, came)), Some(log)) => {
                        // From here on there is no way back: the log has everybody's actions.
                        log.take_in(&d.job.take.whole, &d.job.take.runs, Some(to));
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
                        walking.join(&j, &old, once_more(&d.job, s), s, &*replica, &*agree);
                        walking.large_are_guesses(d.job.fetch.difference(&old).copied(), s.now);
                        walking.wait(false);
                        let all = d.job.ours.iter().chain(&d.job.theirs).filter(|w| w.old.is_none() && w.who != s.me);
                        // Without an edit nobody says who worked it out, and the statements compare it.
                        let all = all.filter(|_| d.job.without.is_empty());
                        self.tell_dropped(&came.dropped);
                        self.tell_nobody_had(&came.nobody_had);
                        self.alike.is_in(to, came.worked, all.map(|w| w.who).collect(), s.now);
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
                    needs.extend(needs_of(&d.job, places, &self.not_asked(s.me), s.now));
                    *waits = true;
                }
                Heard::There(went) => there = Some(went),
                Heard::Wrong(who) => {
                    self.counts.wrong += 1;
                    self.wrong.insert(who);
                }
                Heard::CantBegin(places) => {
                    self.cant_begin = places;
                    return Err(Failed::NoState);
                }
                Heard::Failed(e) => return Err(e),
            }
        }
        Ok(there)
    }

    /// Changes that this return leaves out never go without a word.
    fn tell_dropped(&mut self, dropped: &[(MemberKey, pe_seams::ObjectId)]) {
        self.counts.dropped += dropped.len() as u64;
        let mut by: BTreeMap<MemberKey, BTreeMap<pe_seams::ObjectId, usize>> = BTreeMap::new();
        for (who, thing) in dropped {
            *by.entry(*who).or_default().entry(*thing).or_default() += 1;
        }
        for (who, things) in by {
            let (many, first) = (things.values().sum::<usize>(), things.keys().take(8).collect::<Vec<_>>());
            self.said.push(format!(
                "regions: a return left out {many} changes of {} on {} things in places that both sides had begun: {first:?}",
                crate::leave::player(who),
                things.len()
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
        self.asks_all_again();
        self.said.push(format!(
            "regions: a return is in: {} players' actions since step {}",
            job.theirs.len(),
            job.apart.0
        ));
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
                // Not in the tick, or everything stands still here for as long as it takes.
                if matches!(what.ask, ApartAsk::Past { .. })
                    && self.inline.is_none()
                    && self.may_give(&what, s.me, r, (holds.clone(), whole)).is_ok()
                {
                    self.giving.add((asker, re), what);
                    return;
                }
                let (word, bytes) = self.give(&what, s, side, (r, &newest), (holds, whole), &mut sign);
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
                    ApartAsk::Noted => {
                        let noted = Noted::from_bytes(&bytes).filter(|_| signed).map(|n| (said.holds, n));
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
                self.course.get_or_insert_with(|| Course::new(cfg)).heard(by, of, went, s.now);
            }
            ApartEvent::Stays { by, kept } => {
                let cfg = Config { me: s.me, hz: f64::from(s.hz), strip: STRIP };
                self.course.get_or_insert_with(|| Course::new(cfg)).heard_kept(by, kept);
            }
            ApartEvent::TooMany { what, .. } => self.fewer(&what, s.now),
            ApartEvent::DidntCome { by, what, later } => match what.ask {
                ApartAsk::Noted => {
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
        let (r, holds, reaches) = match self.may_give(what, s.me, r, (holds, whole)) {
            Ok(all) => all,
            Err(word) => return not(word),
        };
        let bytes = match &what.ask {
            #[cfg(test)]
            ApartAsk::Noted if self.odd.mute => return not(Word::Not),
            ApartAsk::Noted => {
                let noted = r.noted(what.from, side);
                #[cfg(test)]
                let noted = noted.map(|n| self.odd.noted(n));
                noted.and_then(|n| Noted { reaches: n.reaches.min(reaches), ..n }.to_bytes())
            }
            ApartAsk::Past { to, cubes } => r.give_past(&s.me, cubes, (what.from, *to), newest),
            ApartAsk::Worked => match self.alike.give(what.from) {
                // It isn't in yet, or may be put in as of another frame.
                None if self.doing.is_some() || self.course.is_some() => return not(Word::NotYet),
                all => all,
            },
            ApartAsk::Copy { .. } => None,
        };
        said(s.line, what, holds, bytes, sign)
    }

    /// The history that was gathered since the last tick goes out, and the next one begins. What this machine keeps is copied for it only then, so never for two in one tick.
    fn give_histories(
        &mut self,
        now: &Now<'_>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        apart: &mut ApartPlayers,
        trail: Option<&Trail>,
    ) {
        let s = now.step;
        if let Some((asker, what, holds, bytes)) = self.giving.gathered() {
            let mut sign = |words: &[u8]| agree.carries()?.sign_given(words);
            let (word, bytes) = said(s.line, &what, holds, bytes, &mut sign);
            self.counts.given += u64::from(matches!(word, Word::Here(_)));
            apart.give(s.line, asker, word, bytes);
        }
        let Some((asker, what)) = self.giving.next(s.linked) else { return };
        let ApartAsk::Past { to, cubes } = &what.ask else { return };
        let (holds, whole) = agree.holds_back().map_or((None, None), |h| (h.holds(), h.side_here_to()));
        let newest = newest(s.me, trail, gone(now.members, replica.ends()));
        let r = replica.returns().map(|r| &*r);
        // Since it was asked for this machine may have put a return in, and be stepping it up to the present.
        let begins = self.may_give(&what, s.me, r, (holds, whole)).and_then(|(r, holds, _)| {
            Ok((r.gives_past(&s.me, cubes, (what.from, *to), &newest).ok_or(Word::Not)?, holds))
        });
        match begins {
            Ok((gathers, holds)) => self.giving.begin(asker, what, holds, gathers),
            Err(word) => apart.give(s.line, asker, word, Bytes::new()),
        }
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
        let steps = r.steps_again();
        #[cfg(test)]
        let steps = steps || self.odd.steps_at(r.reached());
        let holds = holds.filter(|_| !self.is_ahead() && !steps).ok_or(Word::NotYet)?;
        // A slow machine may not have come that far yet, or somebody's of this side last actions are still on their way here. Said now, it would be signed that
        // nothing happened there.
        let reaches = whole.map(|f| f.min(r.reached())).ok_or(Word::NotYet)?;
        let up_to = match &what.ask {
            ApartAsk::Noted => what.from,
            ApartAsk::Past { to, .. } => what.from.max(*to),
            ApartAsk::Worked | ApartAsk::Copy { .. } => Frame(0),
        };
        if up_to > reaches { Err(Word::NotYet) } else { Ok((r, holds, reaches)) }
    }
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

/// Of a return that goes in once more: its places, and those of them that this machine has right from there on. That is so where its player has been
/// ever since: all that was done there came here. Where they left meanwhile, nobody here knows what was done until they were back.
fn once_more(job: &Job, s: &Step<'_>) -> Option<OnceMore> {
    let at = job.as_of.filter(|_| job.anew)?;
    let changed = its_places(job);
    let there = |c: &&CellKey| !job.fetch.contains(c) && has_since(s.all, &s.me, c).is_some_and(|f| f <= at);
    Some(OnceMore { stays: changed.iter().filter(there).copied().collect(), changed })
}

/// Steps the two sides' world up to the present beside the running one.
fn start(t: &Together, job: &Job, s: &Step<'_>, replica: &mut dyn Replica, agree: &mut dyn Agreement) -> Option<Hash> {
    let heads = agree.holds_back()?.holds_below(job.as_of?).heads;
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

        fn gives_past(&self, _: &MemberKey, _: &[Cube], _: (Frame, Frame), _: &Newest) -> Option<GivesPast> {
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
        let noted = || of(A, None, ApartAsk::Noted);
        for ask in [ApartAsk::Noted, past()] {
            let what = of(A, None, ask);
            let (word, bytes) = say(&r, &w, Some(holds.clone()), what.clone());
            let Word::Here(said) = word else { panic!("{word:?}") };
            assert_eq!(said.holds, holds);
            assert_eq!(said.sig, vec![signed_bytes(s.line, &what, &holds, &bytes).len() as u8; 64]);
            assert!(!bytes.is_empty());
        }
        for of_another in [of(B, None, ApartAsk::Noted), of(A, Some(Frame(80)), ApartAsk::Noted)] {
            assert_eq!(say(&r, &w, Some(holds.clone()), of_another), (Word::Not, Bytes::new()));
        }
        assert_eq!(say(&r, &w, None, noted()).0, Word::NotYet, "what it holds isn't known");
        w.steps = true;
        assert_eq!(say(&r, &w, Some(holds.clone()), noted()).0, Word::NotYet, "something late is stepped");
        w.steps = false;
        let job = Job { id: 1, ..Job::of(Frame(65), None) };
        let stage = Stage::Late(Frame(100));
        r.doing = Some(Doing { job, since: at(0.0), told: 0, at: Frame(0), ahead: Some(at(0.0)), waits: None, stage });
        for ask in [ApartAsk::Noted, past()] {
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
        let now = Now { step: &step, members: &members, settled: Frame(0), world: &snapshot, unix: 0, agreed: &agreed };
        let here = HereNow {
            trail: Some(&trail),
            left: RefCell::default(),
            log: &Nothing,
            r: &replica,
            side: &side,
            present: Frame(600),
            now: &now,
            ends: Ends::default(),
            guessed: &Guessed::default(),
            unheard: None,
            odd: Odd::default(),
        };
        let were = here.where_they_were(&now_of(A), Frame(250));
        let in_it = [16.0, 1_000.0, 2_000.0, 3_000.0, 4_000.0].map(|x| {
            let cell = at_x(x).cell(ORDINARY).expect("a cell");
            were.present.iter().find(|(c, _)| *c == cell).map(|(_, s)| s.from.0)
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
            (90, ApartAsk::Noted, true),
            (91, ApartAsk::Noted, false),
            (u64::MAX, ApartAsk::Noted, false),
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
        assert_eq!(say(ApartAsk::Noted, None).0, Word::NotYet, "it can't say what is here");
        for (whole, reaches) in [(Some(Frame(95)), 90), (Some(Frame(80)), 80)] {
            let (word, bytes) = say(ApartAsk::Noted, whole);
            assert!(matches!(word, Word::Here(_)), "{whole:?}: {word:?}");
            assert_eq!(Noted::from_bytes(&bytes).map(|n| n.reaches), Some(Frame(reaches)), "{whole:?}");
        }
        let past = |to| ApartAsk::Past { to: Frame(to), cubes: vec![(cell(4), false)] };
        assert!(matches!(say(past(80), Some(Frame(80))).0, Word::Here(_)));
        assert_eq!(say(past(81), Some(Frame(80))).0, Word::NotYet);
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
        let mut asked = |r: &mut Returning, now: f64| -> Vec<ApartOf> {
            let (mut d, mut apart) = (r.doing.take().expect("it is under way"), ApartPlayers::default());
            assert_eq!(r.work_on(&mut d, &step(at(now), &[A, B], &all), &mut apart), Ok(None));
            r.doing = Some(d);
            apart.under_way().map(|(_, w)| w.clone()).collect()
        };
        let whole = asked(&mut r, 0.0);
        let of = |w: &ApartOf| if let ApartAsk::Past { cubes, .. } = &w.ask { cubes.clone() } else { Vec::new() };
        assert_eq!(whole.iter().map(of).collect::<Vec<_>>(), [cubes.clone()]);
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

    /// (@engine-architect; case 4 in 747) A return lacks something of B's history. As long as B is heard it gets on, whatever B says, and nobody goes for ten minutes, also if B's link is quiet for ten
    /// seconds (@chunks-reviewer). Once B isn't heard any more it has half a minute from then, or from when something last came of it, and five minutes in all. Red with that for everybody: A was out after 307
    /// seconds, while B was busy with its own. And with whoever is heard at that very moment: then A is out at the first one without a link.
    #[test]
    fn whoever_waits_for_somebody_who_is_heard_isn_t_sent_away() {
        use crate::way_out::{Do as Goes, Seen, WayOut};
        let mut t = pe_seams::GovTable::default();
        [(A, 60), (B, 120), (C, 0)].into_iter().for_each(|(k, f)| t.set_rights(k, 1, Frame(f)));
        // C opened the session, and is who A isn't one with.
        let held = [pe_seams::holding::HeldBack {
            who: C,
            again: Some(Some(Frame(600))),
            anew: None,
            old: None,
            count: 1,
            first: None,
        }];
        let all = Presences::default();
        // While B isn't heard.
        let goes = |quiet: std::ops::Range<u32>| {
            let mut r = waits_for(&[B]);
            r.moved = Some(at(290.0));
            let mut w = WayOut::default();
            (0..1_000).find(|secs| {
                let now = at(f64::from(*secs));
                let linked = if quiet.contains(secs) { &[C][..] } else { &[B, C] };
                r.sees(&step(now, linked, &all), &mut ApartPlayers::default());
                let (works, moves) = (r.is_working(), r.gets_on(now, linked));
                let seen = Seen { me: A, table: &t, held: &held, linked, busy: false, works, moves, joined: 0 };
                w.next(&seen, now) == Goes::Save
            })
        };
        assert_eq!(
            [0..1_000, 310..1_000, 400..1_000, 400..410, 1_000..1_000].map(goes),
            [Some(320), Some(339), Some(429), Some(600), Some(600)]
        );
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
        assert!(matches!(say(&r, false, 60, ApartAsk::Noted), Word::Here(_)));
    }

    /// (@engine-architect, @chunks-reviewer; case 44) Somebody whose history a return is made of goes over to another world while it is worked out, or while it waits to be (@world-model). It is out of date from
    /// then on if their part ended before the frame as of which it goes in, and goes on if it ended there or later. Not by the end of their part alone, nor by their having gone over before it was
    /// planned. Red with the end enough, with one that ended later, and without a look at one that waits.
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
            }
        }
        assert_eq!(Returning::default().is_outdated(&doing(Stage::Late(Frame(95))), &ends(&[])), None);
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
