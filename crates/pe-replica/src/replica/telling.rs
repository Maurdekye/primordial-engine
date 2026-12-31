//! (Regions, step 3) Telling others what comes near them (world-model.md 3.5b). After each step a machine asks, for what moved
//! in it, which players need it now and couldn't work out how it got there ([`pe_seams::who_needs`]), and makes their
//! [`Tell`]: the group as it is at the start of the next frame. For whoever gets it, it is an [`Arrival`] without a cell.
//!
//! - **Everybody who is present where a group is tells it,** by the hash of its state. Whose state goes over the line
//!   ([`Tell::speaks`]) follows from the presences; whoever has a hash and no state asks any of the others for it
//!   ([`ReplicaImpl::wanted`]). So nothing hangs on one machine, and nobody's word counts more.
//! - **A place that just came into somebody's range they may not have yet.** For a minute they are told each group in it that moves:
//!   else a ball could roll from a place that isn't there yet into one that is, and nobody would say so.
//! - **What goes together** ([`Together`]) is found from what moved: the group of each thing by its contacts and joints, and
//!   whatever its box reaches on the way it makes in the coming step, in a chain. What stays alone keeps what was found for it.
//! - **What an edit takes** is told to whoever is where it acts, or needs what it changed, and lacks any of it: as it was before the
//!   step, whatever came of the edit ([`ReplicaImpl::who_lacks_what_edits_take`]). Without it they have no verdict, and the place
//!   stays open there.
//! - **What gets to another cell without the physics** ([`ReplicaImpl::who_had`]) is told too: a wall that isn't a part of its house any more lies
//!   in a cell of its own, and whoever has only that one never had it. What did it, an edit, a script or a leave, doesn't matter.
//! - **What lands in one leap where nobody had it** is told by those who had it where it was: all that the edit takes which did it,
//!   as it was before the step ([`BEFORE`]), with every entry that changed any of it there. Whoever hears it steps that themselves,
//!   among what is where it lands. What came along and isn't needed is a guess from then on, and is let go ([`Brought`]).
//! - **Where that can't be,** the result is told ([`Leap`]): of what comes loose where it is, as something it hung on is deleted, and of
//!   what a hand or a script changed in that step too. Then they name the entry that did it, and it is taken only by what that
//!   says ([`ReplicaImpl::leapt`]): nothing else moves anything farther than the strip in a step.
//! - **After a roll-back** the frames are asked again as they are stepped again, and [`ReplicaImpl::take_tells`] gives only what
//!   differs from what it gave before: told, told otherwise, or taken back.
//! - **What two told each other** is compared by a running hash for each of the two ([`ReplicaImpl::told_sum`],
//!   [`ReplicaImpl::got_sum`]; [`pe_seams::statement`]). A guess is told and shown, and is in neither.
//! - **What two both work out though it lies in no cell they share** is listed for the statements ([`ReplicaImpl::both`]).
//! - **It costs what moved,** with what goes together with that. At rest nothing is asked, and in a world without ranges one
//!   flag is looked at.
//!
//! **Not there yet:** what a swept body met on its way without having been near it a frame ago; what a script made far from
//! whoever needs it (told as if an action had made it, so not at all), and what one moved there (told, but not taken); what
//! leapt and only a guest can tell of (not taken: that needs a proof that it was there); the frames replaced by a re-run that steps only a part
//! of what is here ([`TellCounts::swapped`]); and a fixed thing that was told is kept until its place goes.

use std::collections::btree_map::Entry;
use std::ops::BitAnd;
use std::sync::Mutex;

use pe_core::IdMap;
use pe_core::coords::{CellKey, cell_size};
use pe_core::idmap::{ArcRow, Row};
use pe_physics::Bounds;
use pe_seams::Hasher;
use pe_seams::acting::{ActAt, AskActs};
use pe_seams::presence::{Presences, Range};
use pe_seams::statement::{Ends, Gap, OwnBody, Passed, Short, THIN, chained};
use pe_seams::told::{
    BEFORE, COUNTED, Cause, Leap, MAX_STATE, RUN, SPEAKS, Said, Seen, State, THINGS, Tells, Told, ToldApart, state_hash,
};
use pe_seams::who_needs::{Bunch, Cells, From as Was, InRange, Players, Present, Roll, Signed, speaker, told};
use pe_world::World;
use pe_world::here::{does, may_move};
use pe_world::places::Places;

use super::acted::{Acted, Shared};
use super::as_it_was::{Company, Stays};
use super::by_group::groups_of;
use super::cells::{Arrival, things_of};
use super::runs::Known;
use super::sending::{Act, Sending};
use super::*;

/// How far around a thing's box others are told of it, in metres: what touches, and twice the farthest anything moves in a frame.
/// It is there before anybody can meet it, though the line takes time.
pub const STRIP: f64 = 13.5;

/// How far something moves in a frame, in metres along an axis, before it is looked at in any case: the room to spare that a box has in the
/// physics, and little against [`STRIP`].
const LEAP: f64 = 0.1;

/// How long somebody may take to load a place that came into their range, in seconds. A place that takes longer has to be asked
/// for anew with all around it, as of one frame.
const LOADS_WITHIN_S: u64 = 60;
/// For how many more stated frames it is kept where things were at one that is to be stated, once no roll-back of the live line reaches it.
const WAITS_ITS_TURN: u64 = 4;
/// How far back what is needed to step somebody's actions again is kept, while they are heard again and not one with this side yet: as long as the
/// states from before a return ([`ReplicaImpl::heard_again_from`]).
const HEARD_S: f64 = 600.0;
/// How long what went in stays while the state of a word that comes before it is on its way, in seconds. Mostly that takes a few tenths of one.
const COMES_WITHIN_S: u64 = 3;

/// Nobody's frame is this far ahead of another's.
const FAR_AHEAD: u64 = 1_200;

/// A group, or a fixed thing, that some players are told of.
#[derive(Clone, Debug, PartialEq)]
pub struct Tell {
    /// It is so at the start of this frame.
    pub at: Frame,
    /// Its least id, which names it, or the name of something that a script did ([`super::runs`]), or of what came and went in
    /// some places ([`super::counted`]).
    pub what: ObjectId,
    pub who: Vec<MemberKey>,
    /// Those of them who are told it only since they guess it at that frame. It goes beside what counts ([`Told::apart`]): they are answered once they have stated the frame, and by then it may have settled for them.
    /// Counted, it had whoever answers state that frame anew, and the other one never did, so for the first nothing settled any more as long as something was a guess at each of them (case 45, `l45-1042g`).
    /// If it gets lost they still guess it, name it in their next statement, and are answered again (@engine-architect).
    pub asked: Vec<MemberKey>,
    /// Something of it is a guess here, so it is shown and never compared.
    pub open: bool,
    /// Whether this machine is to send the state with it.
    pub speaks: bool,
    /// Over `state`.
    pub hash: Hash,
    /// [`THINGS`] and then [`Arrival::to_bytes`], or what [`super::runs`] or [`super::counted`] has to say.
    pub state: Arc<[u8]>,
    /// Nobody who is where it is now had it before.
    pub leap: Option<Leap>,
}

/// What there is to say since the last time.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum TellNews {
    /// They are told this, in place of what they were told of it at that frame, if anything. `apart`: [`Told::apart`].
    Told { tell: Tell, apart: bool },
    /// What they were told of `what` at that frame isn't so.
    TakenBack { at: Frame, what: ObjectId, who: Vec<MemberKey>, apart: bool },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TellCounts {
    /// Tells made, those of frames stepped again included.
    pub made: u64,
    /// The bytes of their states.
    pub bytes: u64,
    /// Tells whose state couldn't be had.
    pub lost: u64,
    /// Things looked at for who needs them.
    pub looked: u64,
    /// What was told by somebody who isn't where it is, and so was passed over.
    pub strange: u64,
    /// Of these, how often a leap was told that only a guest vouches for, or that a script is said to have done.
    pub unproven: u64,
    /// How often a re-run took the place of frames and hadn't asked them itself, so their tells stand as they were.
    pub swapped: u64,
    /// What scripts did elsewhere and may not do, as far as it was put in: each time it was stepped.
    pub refused: u64,
    /// What others say a script did and did differently here, likewise. What was worked out here counts.
    pub differs: u64,
    /// How often a step was done again since somebody else's word made what a run cost there count.
    pub vouched_again: u64,
}

/// Why something heard didn't go in. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HearError {
    Bytes(cells::ArrivalError),
    /// Its bytes are of another frame or don't have what they are told for.
    Another,
    /// Its bytes begin with a kind this machine doesn't know.
    Kind,
    /// So far ahead that nobody can have stepped there.
    Ahead,
    Late(cells::ArriveError),
}

/// What a machine was told, by the frame and the least id: what each teller said of it, the lowest key first.
type Heard = BTreeMap<(Frame, ObjectId), BTreeMap<MemberKey, Said>>;

/// Whether a leap is taken from whoever tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leapt {
    Yes,
    /// The entry that is to have done it wasn't stepped here, or not as one that lacks something.
    NoEntry(ActAt),
    /// It would take a proof that nobody can give yet.
    Unproven,
    No,
}

/// An entry that something heard waits for, and who told it. `lacking`: it has to have lacked something here.
#[derive(Clone, Copy, Debug)]
struct Lacks {
    act: ActAt,
    teller: MemberKey,
    lacking: bool,
}

/// What somebody was told of one thing at one frame.
#[derive(Clone, Debug, Default)]
struct Gave {
    /// The last word on it. `None`: that it isn't so.
    is: Option<(Said, Option<Leap>)>,
    /// That one counts in no hash ([`Told::apart`]).
    apart: bool,
    /// The one that does.
    counts: Option<Word>,
}

/// A word that is in the hash over what somebody was told. It stays there as it was ([`Telling::fixed_below`]).
#[derive(Clone, Debug)]
struct Word {
    said: Said,
    leap: Option<Leap>,
    state: Arc<[u8]>,
    speaks: bool,
}

/// What somebody says otherwise than the word of theirs that counts, or, with `None`, that it isn't so.
type HeardApart = BTreeMap<(Frame, ObjectId), BTreeMap<MemberKey, Option<Said>>>;

/// Things that may act on each other in the coming step ([`pe_seams::who_needs`]).
#[derive(Debug)]
struct Together {
    ids: Vec<ObjectId>,
    /// Where each of them was then.
    pos: Vec<Option<Pos>>,
    /// The fixed things they touch or are near.
    fixed: Vec<ObjectId>,
    bunch: Bunch,
    /// Who has it: whoever needs it, and whoever did and isn't an eighth of a cell farther away yet.
    has: Players,
    /// The latter: they get no action on it, and nobody tells them what a script did to it.
    keep: Players,
    /// Those of them that time ran for in the step before. Where nobody is, only whoever is near works them out.
    ran: Vec<ObjectId>,
    /// Those of these that ran as a guess, since nobody who can be reached knows better ([`World::runs_as_guess`]): that makes nothing right.
    guess: Vec<ObjectId>,
    /// When it was found.
    at: Frame,
}

impl ArcRow for Together {
    type Sum = ();
    fn sum(&self) {}
}

/// One frame's start: where everything and everybody is, and what goes together of all that can move.
#[derive(Clone, Default)]
pub(super) struct Near {
    pub(super) places: Places,
    pub(super) present: Presences,
    of: IdMap<Arc<Together>>,
    /// What was awake when all that was awake was last asked, and what moved since.
    loose: Arc<BTreeSet<ObjectId>>,
    /// When each player's range last changed, by their place in the roll.
    pub(super) came: Arc<BTreeMap<usize, Frame>>,
    /// Where each thing has been since this machine's player only still kept it, as long as it's a guess: whoever is there now may know how
    /// it really is.
    kept: Arc<BTreeMap<ObjectId, Bunch>>,
    pub(super) runs: Known,
    pub(super) stays: Arc<Stays>,
    /// As of which frame a thing was last known to be right by itself, whatever its place is: this machine worked it out until it stopped then, or was told of it.
    right: IdMap<RightAt>,
    /// Whether everybody holds the whole domain.
    whole: bool,
    /// What is near this machine's player by where it lies here, but only as a copy ([`pe_world::World::come_near`]): it may be somewhere else by now.
    copies: Arc<BTreeMap<ObjectId, Frame>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RightAt(Frame);

impl Row for RightAt {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

impl Near {
    fn put(
        &mut self,
        at: Frame,
        ids: BTreeSet<ObjectId>,
        fixed: BTreeSet<ObjectId>,
        bunch: Bunch,
        [has, keep]: [Players; 2],
        [ran, guess]: [Vec<ObjectId>; 2],
    ) {
        let all: Vec<ObjectId> = ids.into_iter().collect();
        let pos = all.iter().map(|x| Some(self.places.thing(*x)?.at?.pos)).collect();
        let together =
            Arc::new(Together { ids: all, pos, fixed: fixed.into_iter().collect(), bunch, has, keep, ran, guess, at });
        for &x in &together.ids {
            self.of.insert(x, Arc::clone(&together));
        }
    }

    /// In which cell `x` lies, if it is here and lies in one.
    pub(super) fn cell(&self, x: ObjectId) -> Option<CellKey> {
        self.places.cell(x)
    }

    /// Who needs `x`, or with `since` who has done so for that long; `None` if it isn't here or has no place.
    ///
    /// Where everybody holds the whole domain, what has no body or is fixed is needed as far around as what moves: whoever is beside it takes what is here of it for right, so
    /// what a script far from them does to it they have to be told ([`super::as_it_was::AsItWas`]).
    pub(super) fn needs(&self, x: ObjectId, roll: &Roll, since: Option<Frame>) -> Option<Players> {
        let by = &Signed { now: &self.present, roll, since };
        let thing = self.places.home(x)?.thing?;
        let together = self.of.get(&x).or_else(|| self.of.get(&thing));
        together.map(|t| t.bunch.needed(by)).or_else(|| {
            let cell = self.places.cell(x)?;
            Some(self.beside(x, by) | by.in_cell(&cell) | by.in_gap(&cell))
        })
    }

    /// Who has had all of `x` as it is, `since` then or longer: whoever works it out, and everybody where it stands and nobody is. `None` if it isn't here or has no
    /// place.
    fn had(&self, x: ObjectId, roll: &Roll, since: Option<Frame>) -> Option<Players> {
        let by = &Signed { now: &self.present, roll, since };
        let thing = self.places.home(x)?.thing?;
        match self.of.get(&x).or_else(|| self.of.get(&thing)) {
            Some(t) if !t.ran.is_empty() => Some(Was::Ran(&t.bunch, Players::NONE).had(by)),
            _ => self.needs(x, roll, since),
        }
    }

    /// Who works out what becomes of `x` in the coming step, if anything does. The others have it as it was, however right that may be. `None` if it isn't here or
    /// has no place.
    pub(super) fn works_out(&self, x: ObjectId, roll: &Roll) -> Option<Players> {
        let by = &Signed { now: &self.present, roll, since: None };
        let thing = self.places.home(x)?.thing?;
        let together = self.of.get(&x).or_else(|| self.of.get(&thing));
        together.map(|t| t.bunch.near(by) | t.keep).or_else(|| Some(self.near_one(x, by)))
    }

    /// Whoever is beside `x`, by where it is alone, if that counts: nobody has it for that alone where places can be missing.
    fn beside(&self, x: ObjectId, by: &Signed) -> Players {
        if self.whole { self.near_one(x, by) } else { Players::NONE }
    }

    /// Whoever is present where `x` lies, or within the strip around that, by where it is alone.
    fn near_one(&self, x: ObjectId, by: &Signed) -> Players {
        let Some(c) = self.places.cell(x) else { return Players::NONE };
        // Nothing reaches farther than a 32nd of its cell.
        let far = STRIP + cell_size(c.level).unwrap_or(0.0) / 32.0;
        let at = self.places.home(x).and_then(|h| self.places.thing(h.thing?)?.at).map(|t| t.pos);
        let corner = |by: f64| at?.checked_add(Offset([by; 3])).ok();
        let strip = corner(-far).zip(corner(far)).and_then(|(lo, hi)| Cells::around(c.level, lo, hi));
        by.in_cell(&c) | strip.map_or(Players::NONE, |s| by.in_cells(&s))
    }

    /// Whether the player at `who` has been near `x` since `from` without a break, so that they were told of all that became of it.
    pub(super) fn is_near(&self, x: ObjectId, roll: &Roll, who: usize, from: Frame) -> bool {
        let by = &Signed { now: &self.present, roll, since: Some(from) };
        self.of.get(&x).map_or_else(|| self.near_one(x, by), |t| t.bunch.near(by)).has(who)
    }

    /// As of which frame `x` was last known to be right by itself.
    pub(super) fn right_as_of(&self, x: ObjectId) -> Option<Frame> {
        let is = |t: &&Arc<Together>| t.ran.binary_search(&x).is_ok() && t.guess.binary_search(&x).is_err();
        let ran = self.of.get(&x).filter(is).map(|t| t.at);
        let right = self.right.get(&x).map(|r| r.0);
        ran.into_iter().chain(right).max()
    }

    /// Whether `x` ran in the step before, though it lies where nobody is: those who aren't near it have been told that it does, and not where it has got to.
    pub(super) fn runs_alone(&self, x: ObjectId) -> bool {
        let ran = self.of.get(&x).is_some_and(|t| t.ran.binary_search(&x).is_ok());
        ran && self.places.cell(x).is_some_and(|c| self.present.in_cell(&c).next().is_none())
    }

    /// Who has `t` still, though they may not need it any more: whoever went elsewhere since may have let it go, unless they
    /// needed it all the while.
    fn still(&self, t: &Together, roll: &Roll) -> Players {
        let went: Players = self.came.iter().filter(|(_, f)| **f > t.at).map(|(p, _)| *p).collect();
        if (t.has & went).is_empty() {
            return t.has;
        }
        t.has & (!went | t.bunch.needed(&Signed { now: &self.present, roll, since: Some(t.at) }))
    }
}

/// [`ReplicaImpl::both`] for one other player as it was last asked for, so that the next time costs what changed.
#[derive(Default)]
struct Pair {
    /// This machine's player's and the other's, each with the cells they are linked to.
    #[allow(clippy::type_complexity)]
    ranges: Option<[(Range, Vec<(CellKey, Frame)>); 2]>,
    of: IdMap<Arc<Together>>,
    /// What each group brought in, by its least id.
    sets: BTreeMap<ObjectId, Vec<ObjectId>>,
    /// How many of them each is in: a fixed thing may be near several.
    count: BTreeMap<ObjectId, u32>,
}

/// The running hashes over what one of the others was told by this machine, what they told it, and what both did have to get of
/// everybody's actions, up to some frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sums {
    /// From this frame on ([`Telling::since`]).
    since: Frame,
    told: Short,
    got: Short,
    /// Over the entries that both were to have ([`super::acted`]), from this frame on ([`since`]).
    acts_since: Frame,
    acts: Short,
}

/// What is told between this machine's player and somebody who was apart from here counts from a frame on: neither got what the other
/// told before. Or the two didn't have the same of it for long, though nobody was away ([`Tells::begin_anew`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anew {
    from: Frame,
    /// They name the same frame. Until then it may still be a later one.
    named: bool,
    /// The two worlds are put together. Until then all from that frame on is still to be stepped again, and told again.
    together: bool,
    /// Nobody was apart, as far as is known here, so there is nothing to put together.
    lost: bool,
}

/// What the joining at `at` puts into the hashes over the actions with each of the others ([`super::joined`]), in statements of the frames up
/// to `until`. After that the hashes are as if there had been nothing to work out: two for whom it came out differently compare what
/// they have then, instead of nothing for good.
#[derive(Clone, Debug)]
struct Folded {
    at: Frame,
    until: Frame,
    of: BTreeMap<MemberKey, Hash>,
}

impl Sums {
    /// What is told counts since `since` and the entries since `acts`: these go on, or they begin with nothing.
    fn go_on(self, (since, acts): (Frame, Frame)) -> Sums {
        let mut on = self;
        if on.since < since {
            (on.since, on.told, on.got) = (since, Short::default(), Short::default());
        }
        if on.acts_since < acts {
            (on.acts_since, on.acts) = (acts, Short::default());
        }
        on
    }
}

#[derive(Default)]
pub(crate) struct Telling {
    /// This machine's player. `None`: it tells nobody anything.
    pub(super) me: Option<MemberKey>,
    /// Who that will be once the world goes by places, and how often they state ([`ReplicaImpl::begin_telling`]).
    pub(super) begins_as: Option<(MemberKey, u64)>,
    pub(super) roll: Roll,
    /// How often, in frames, everything awake is asked anew ([`ReplicaImpl::tell_others`]).
    every: u64,
    /// How long, in frames, somebody may take to load a place that came into their range ([`ReplicaImpl::places_load_within`]).
    pub(super) loads_for: u64,
    pub(super) near: BTreeMap<Frame, Near>,
    /// The newest of `near` before a re-run took its frames' place.
    base: Option<Near>,
    /// A re-run's copy: its steps are asked though they aren't live ones.
    copy: bool,
    /// Below this frame, `near` is kept only where a state is.
    thinned: Frame,
    pairs: Mutex<BTreeMap<MemberKey, Pair>>,
    /// By frame, each frame's by id.
    tells: BTreeMap<Frame, Vec<Tell>>,
    /// What else there is to tell of the step under way.
    pub(super) also: Vec<Tell>,
    /// What others told of the frame that begins.
    pub(super) just_told: BTreeSet<ObjectId>,
    /// All that somebody said for the frame that is about to be stepped, in whatever way it came: how it is here is no old copy, also where it is just as it was.
    pub(super) just_came: BTreeSet<ObjectId>,
    /// What stopped or came to rest in the last step ([`ReplicaImpl::stops_here`]).
    pub(super) stopped: BTreeSet<ObjectId>,
    /// What [`ReplicaImpl::take_tells`] gave out: to whom, and which state.
    given: BTreeMap<(Frame, ObjectId), BTreeMap<MemberKey, Gave>>,
    /// The last frame that has ever settled here. Unlike [`ReplicaImpl`]'s it doesn't go back when somebody comes back: the others may have let go of what they were
    /// told of it since ([`Self::fixed_below`]).
    pub(super) settled: Option<Frame>,
    /// The furthest frame up to which each of the others has ever stated that it had settled for them. Until then they may still tell something else of a frame, and what counts of it with it.
    settled_by: BTreeMap<MemberKey, Frame>,
    /// What was told since the last time that was asked for ([`ReplicaImpl::told_apart`]).
    apart: ToldApart,
    /// What others had otherwise before an edit that was judged here, and the lines on it that nobody took yet ([`ReplicaImpl::had_it_otherwise`]).
    otherwise: (BTreeSet<(Frame, ObjectId, Hash)>, Vec<String>),
    /// (For tests) Everybody counts something as told of this frame that never went out.
    pub(super) never_went: Option<Frame>,
    /// (For tests) Answers to guesses count like any word.
    answers_count: bool,
    /// From this frame on, `tells` may differ from it.
    changed: Option<Frame>,
    /// Who guesses which things at a frame, by their statements ([`ReplicaImpl::tell_what_is_guessed`]).
    guessed: BTreeMap<Frame, BTreeMap<ObjectId, BTreeSet<MemberKey>>>,
    /// Why what somebody guesses at a frame isn't told them, by the first thing of its group, for the log.
    unsaid: BTreeMap<(Frame, ObjectId), &'static str>,
    /// Answers that were taken back since they were last looked at, each with why ([`Tells::answers_taken_back`]).
    answers_back: Vec<(Frame, ObjectId, &'static str)>,
    /// How much more a run in the step that led to this frame may have cost without anything there going otherwise, and how much of
    /// that was taken since ([`Self::takes_room`]).
    room: BTreeMap<Frame, (u64, u64)>,
    /// From this frame on, what was told or heard isn't what it was ([`ReplicaImpl::take_passed_anew`]).
    passed: Option<Frame>,
    heard: Heard,
    /// What was told apart ([`Told::apart`]): it goes before what the same one says in `heard`, which only counts.
    heard_apart: HeardApart,
    /// Only what was told of this frame and later ones is still kept in `heard`. The rest is in `sums`.
    heard_from: Frame,
    /// Up to there `sums` have gone: what was told or done below it is in them, and no longer by itself.
    summed: Frame,
    /// How it got there, of what was heard as a leap, by who said so.
    leaps: BTreeMap<(Frame, ObjectId), BTreeMap<MemberKey, Leap>>,
    /// What was heard and has to wait for entries that weren't stepped here yet.
    uncaused: BTreeMap<(Frame, ObjectId), Vec<Lacks>>,
    /// Whose word on what wasn't taken: it doesn't count as got, or a frame would settle in which something is missing here.
    passed_over: BTreeSet<(Frame, ObjectId, MemberKey)>,
    /// What leapt and this machine worked out itself, though whoever tells it can't know that: the state it has of it.
    own: BTreeMap<Frame, BTreeMap<ObjectId, Hash>>,
    /// Where that changed, so that what was heard of it has to be looked at again.
    own_anew: BTreeSet<(Frame, ObjectId)>,
    brought: Brought,
    /// The edits of which all that they did went in as somebody told it: without a verdict here, they open nothing any more.
    answered: BTreeMap<(Frame, ObjectId), ActAt>,
    /// One of the entries of the frame that is stepped next may move something far away.
    moves: bool,
    /// The same of the step under way, or the last one.
    moved: bool,
    /// What scripts did something to in the step under way.
    scripted: BTreeSet<ObjectId>,
    /// What edits made in the step under way that went by nothing old.
    pub(super) made: BTreeSet<ObjectId>,
    /// The states heard, by their hash, each with the frame it is of.
    states: BTreeMap<Hash, (Frame, Arc<[u8]>)>,
    /// Which state of it went in.
    taken: BTreeMap<(Frame, ObjectId), Hash>,
    /// As of which frame it was looked up who had been there how long, as something of it was first heard, and since when each of those who say something of it had been
    /// ([`Self::note_since`]).
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    there: BTreeMap<(Frame, ObjectId), (Frame, BTreeMap<MemberKey, Option<Frame>>)>,
    /// Those of them that went in without any frame being stepped again: they lie far from this machine's player ([`ReplicaImpl::lies_far`]).
    from_afar: BTreeSet<(Frame, ObjectId)>,
    /// What went in and stays although a word that comes before it is here, since the state of that one is still on its way: up to which frame, and whether it was looked at again since.
    awaited: BTreeMap<(Frame, ObjectId), (Frame, bool)>,
    /// For each player, the running hashes over what was told and heard and is no longer kept.
    sums: BTreeMap<MemberKey, Sums>,
    /// With whom what is told counts anew since a time apart.
    anew: BTreeMap<MemberKey, Anew>,
    /// From which frame on each of those who had been away was heard again last, and whether the two worlds have been put together since.
    apart_from: BTreeMap<MemberKey, (Frame, bool)>,
    /// The running hashes over the actions that this machine's player and each of the others were to have, with where each began, as
    /// they were at the frame from which on somebody can't be heard ([`Self::parted_at`]).
    #[allow(clippy::type_complexity)]
    pub(super) parted: Option<(Frame, BTreeMap<MemberKey, (Frame, Short)>)>,
    /// The same as of the last joining, as it worked them out ([`Self::acts_were`]).
    #[allow(clippy::type_complexity)]
    joined: Option<(Frame, BTreeMap<MemberKey, (Frame, Short)>)>,
    /// The joinings whose time isn't over yet, by their frame.
    folded: Vec<Folded>,
    /// What [`Self::acts_were`] gets once the world with this root at its base is the running one ([`super::joined`]).
    #[allow(clippy::type_complexity)]
    pub(super) joins: Option<(Hash, Frame, BTreeMap<Frame, Shared>, BTreeMap<MemberKey, Hash>)>,
    /// Until which frame nothing is waited for any more of those who left: the ends that were let go of ([`Ends`]).
    ended: BTreeMap<MemberKey, Frame>,
    /// Somebody doesn't count at other frames than when `heard` was last looked through for it.
    pub(super) recount: bool,
    /// Heard of a frame that hasn't been stepped here yet.
    ahead: BTreeSet<(Frame, ObjectId)>,
    /// What was heard of a frame whose state is to be worked out anew, and is so in the old one: it is looked at once more when that is done.
    anew_first: BTreeSet<(Frame, ObjectId)>,
    /// What was heard as of a frame after this one waits ([`ReplicaImpl::puts_words_aside`]), and all that does.
    aside: (Option<Frame>, BTreeSet<(Frame, ObjectId)>),
    pub(super) counts: TellCounts,
    /// Who told something of a frame that is over ([`ReplicaImpl::is_over`]) since that was last asked for: how much, and the first such frame.
    late: BTreeMap<MemberKey, (u64, Frame)>,
    /// Whom the actions go to.
    pub(super) sending: Sending,
    /// What it shares with each of the others of the entries stepped, by the frame that begins with them applied.
    acted: BTreeMap<Frame, Shared>,
}

impl Telling {
    pub(super) fn on(&self) -> bool {
        self.me.is_some()
    }

    /// The states after the start of `k` are gone.
    pub(super) fn forget_after(&mut self, k: Frame) {
        if !self.on() {
            return;
        }
        let after = Frame(k.0 + 1);
        drop(self.near.split_off(&after));
        drop(self.room.split_off(&after));
        drop(self.tells.split_off(&after));
        drop(self.acted.split_off(&after));
        self.thinned = self.thinned.min(after);
        self.changed_from(after);
    }

    /// Whether a step is asked about: a live one, or any of a re-run's copy.
    pub(super) fn asks(&self, live: bool) -> bool {
        self.on() && (live || self.copy)
    }

    /// Somebody can't be heard since `back`. What they did from there on goes in all at once later, so the hash over the actions has to go
    /// on from there then.
    pub(super) fn parted_at(&mut self, back: Frame, ends: &Ends) {
        if !self.on() || self.parted.as_ref().is_some_and(|(at, _)| *at <= back) {
            return;
        }
        let acted = self.acted.values().flat_map(|of| of.keys());
        let who: BTreeSet<MemberKey> = self.sums.keys().chain(acted).copied().collect();
        let sum = |m: MemberKey| (m, self.acts_alone(&m, back, ends));
        self.parted = Some((back, who.into_iter().map(sum).collect()));
    }

    /// All that was done up to `at` is in, as of which the last joining went in: the next one's hash over the actions goes on from what that one worked out, and not from the running one. That may have taken
    /// in later actions by now, and they would count twice, for good (@chunks-reviewer). Whether it does: not if the last one was another.
    pub(super) fn goes_on_from(&mut self, at: Frame) -> bool {
        let Some(joined) = self.joined.take_if(|(f, _)| *f == at) else { return !self.on() };
        self.parted = Some(joined);
        true
    }

    /// Two sides are put together as of `at`, and in the frames from the parting on up to there this is what the actions were that each of
    /// the others was to have as well as this machine's player. `folds`: what goes into it from `at` to `until` of the joining itself
    /// ([`super::joined`]).
    pub(super) fn acts_were(
        &mut self,
        (at, until): (Frame, Frame),
        acted: &BTreeMap<Frame, Shared>,
        folds: BTreeMap<MemberKey, Hash>,
        ends: &Ends,
    ) {
        let (Some(me), Some((parted, was))) = (self.me, &self.parted) else { return };
        // None, if they are together again as of the frame they parted in.
        let apart = acted.range(parted.next()..at.max(*parted).next());
        let all = was.keys().chain(apart.clone().flat_map(|(_, of)| of.keys()));
        let who: BTreeSet<MemberKey> = all.copied().collect();
        let mut joined = BTreeMap::new();
        for m in who {
            let (mut begun, mut sum) = was.get(&m).copied().unwrap_or_default();
            // Whoever came back with a new game counts from there.
            let mut from = |f: Frame, sum: &mut Short| {
                let now = since(&self.anew, ends, (&me, &m), f).1;
                if begun < now {
                    (begun, *sum) = (now, Short::default());
                }
            };
            for (f, of) in apart.clone() {
                from(*f, &mut sum);
                sum = of.get(&m).map_or(sum, |hash| chained(sum, *f, *hash));
            }
            from(at, &mut sum);
            let sums = self.sums.entry(m).or_default();
            (sums.acts_since, sums.acts) = (begun, sum);
            joined.insert(m, (begun, sum));
        }
        // Of one that is put in once more, or as of an earlier frame than another since the parting, only this one counts.
        let parted = *parted;
        self.joined = Some((at, joined));
        self.folded.retain(|f| f.at < parted);
        if !folds.is_empty() {
            self.folded.push(Folded { at, until, of: folds });
        }
        self.acted = self.acted.split_off(&at.next());
        self.passed_from(at);
    }

    /// For a copy that steps on from a state that this history never had: where everything is and what is near what it finds itself.
    pub(super) fn for_another_base(&self) -> Telling {
        Telling { near: BTreeMap::new(), ..self.for_copy(Frame(0)) }
    }

    /// For a copy that steps on from the state at the start of `k`.
    pub(super) fn for_copy(&self, k: Frame) -> Telling {
        let near = self.near.get(&k).map(|n| (k, n.clone())).into_iter().collect();
        Telling {
            me: self.me,
            begins_as: self.begins_as,
            every: self.every,
            loads_for: self.loads_for,
            roll: self.roll.clone(),
            near,
            guessed: self.guessed.clone(),
            answers_count: self.answers_count,
            room: self.room.clone(),
            copy: true,
            ..Telling::default()
        }
    }

    /// The frames after `base` were stepped again by a copy, whose history this one goes on with. Says of which of them somebody's guess was only heard of while it stepped: the copy
    /// told nothing of that.
    pub(super) fn take_over(&mut self, base: Frame, copy: Option<Telling>) -> Vec<Frame> {
        // The copy came to where the world begins to go by places before this one did.
        if let Some(c) = copy.as_ref().filter(|c| !self.on() && c.on()) {
            (self.me, self.every, self.loads_for) = (c.me, c.every, c.loads_for);
        }
        let Some(copy) = copy.filter(|_| self.on()) else {
            self.swapped();
            return Vec::new();
        };
        let since = self.guessed.range(base.next()..).filter(|(f, of)| copy.guessed.get(*f) != Some(*of));
        let since: Vec<Frame> = since.map(|(f, _)| *f).collect();
        // The newest it stepped itself: how much later than the first answer another one came.
        let now = self.near.keys().next_back().copied().unwrap_or(base);
        let room = self.room.clone();
        self.forget_after(base);
        // Both began with the same places, and either may have given new ones since.
        if copy.roll.goes_on(&self.roll) {
            self.roll = copy.roll;
        } else if !self.roll.goes_on(&copy.roll) {
            self.roll = copy.roll;
            self.places_anew();
        }
        self.near.extend(copy.near);
        self.tells.extend(copy.tells);
        let _ = self.unsaid.split_off(&(base.next(), ObjectId::from_u128(0)));
        self.unsaid.extend(copy.unsaid);
        self.acted.extend(copy.acted);
        // The copy may have stepped before some of it was taken here.
        for (at, (left, _)) in copy.room.into_iter().filter(|(at, _)| *at > base) {
            let taken = room.get(&at).map_or(0, |r| r.1);
            self.room.insert(at, (left.saturating_sub(taken), taken));
        }
        let own = copy.own;
        for at in self.own.range(base.next()..).map(|(f, _)| *f).chain(own.keys().copied()).collect::<BTreeSet<_>>() {
            self.has_worked_out(at, own.get(&at).cloned().unwrap_or_default());
        }
        self.base = copy.base;
        self.sending.take_over(base, copy.sending, now);
        let (a, b) = (&mut self.counts, copy.counts);
        (a.made, a.bytes, a.lost, a.looked) =
            (a.made + b.made, a.bytes + b.bytes, a.lost + b.lost, a.looked + b.looked);
        (a.refused, a.differs) = (a.refused + b.refused, a.differs + b.differs);
        a.vouched_again += b.vouched_again;
        since
    }

    /// Nothing noted by the old places holds any more.
    fn places_anew(&mut self) {
        self.near.clear();
        self.base = None;
        self.sending.places_anew();
    }

    /// Forgets where things were before `oldest`, from which on a copy may go back to a state. Not at every [`THIN`]th frame that is stated: a copy that steps for longer than it keeps states would hand over
    /// none of them otherwise, and nobody could state a frame of all that time any more. Nothing settled as long as somebody was that far behind (case 46, `l46-1070b`).
    ///
    /// Nor at a frame whose state it has (`has`), since another copy may begin there: without knowing who was near what in its first step, it would name
    /// this player's actions of that step to everybody, and all of them would step everything since then again (case 46, `l46-1100g`).
    pub(crate) fn keep_from(&mut self, oldest: Frame, has: impl Fn(Frame) -> bool) {
        let far = self.every.saturating_mul(THIN);
        self.near.retain(|f, _| *f >= oldest || f.0.is_multiple_of(far) || has(*f));
    }

    /// A re-run's history took the place of this one, and says nothing of what comes near whom.
    pub(super) fn swapped(&mut self) {
        if self.on() {
            self.base = std::mem::take(&mut self.near).pop_last().map(|(_, n)| n).or(self.base.take());
            self.room.clear();
            self.counts.swapped += 1;
        }
    }

    /// The step that led to `at` had so much room left ([`Self::room`]).
    pub(super) fn has_room(&mut self, at: Frame, room: Option<u64>) {
        match room.filter(|_| self.on()) {
            Some(n) => drop(self.room.insert(at, (n, 0))),
            None => drop(self.room.remove(&at)),
        }
    }

    /// Takes `n` of that room, if there is that much.
    pub(super) fn takes_room(&mut self, at: Frame, n: u64) -> bool {
        let Some((left, taken)) = self.room.get_mut(&at).filter(|r| r.0 >= n) else { return false };
        (*left, *taken) = (*left - n, *taken + n);
        true
    }

    /// Of what was near in the last frame before `at` that is still kept and that `of` finds something in, else in the first one from there on: which frame that is, and what it finds. Of
    /// frames that are far back only those with a state are kept ([`Self::trim`]), so the very one before `at` is mostly gone by the time that an old word is told otherwise (case 12, batch
    /// 460: nobody's time there was known then, and the order went by the keys as before).
    fn near_before<T>(&self, at: Frame, of: impl Fn(&Near) -> Option<T>) -> Option<(Frame, T)> {
        let (before, after) = (self.near.range(..at).rev(), self.near.range(at..));
        before.chain(after).find_map(|(f, n)| Some((*f, of(n)?)))
    }

    /// Since when this player and each of those who say something of `what` at `at` had been where it was a frame earlier. As of `at` a word that went in already may have it elsewhere, and the order would turn
    /// round by what it is itself to decide. **The first answer stands** (@chunks-reviewer): later that frame is gone, and an earlier one may have it in another place, or somebody not there
    /// yet. Then the same words would be tried in another order, and one would take the other's place again though nobody said anything new.
    fn note_since(&mut self, at: Frame, what: ObjectId) {
        let known = self.there.get(&(at, what));
        let new = |m: &MemberKey| known.is_none_or(|(_, of)| !of.contains_key(m));
        let new: Vec<MemberKey> =
            self.heard_at(at, what).into_iter().map(|(m, _)| m).chain(self.me).filter(new).collect();
        if new.is_empty() {
            return;
        }
        let since = |n: &Near| {
            let cell = n.places.cell(what)?;
            Some(new.iter().map(|m| (*m, n.present.present(m, &cell))).collect::<Vec<_>>())
        };
        let Some((f, found)) = self.near_before(at, since) else { return };
        self.there.entry((at, what)).or_insert((f, BTreeMap::new())).1.extend(found);
    }

    /// Who says what by the name `what` at `at`, by the hash of it, whether it has come or not.
    pub(super) fn heard_at(&self, at: Frame, what: ObjectId) -> Vec<(MemberKey, Hash)> {
        self.says_of((at, what)).map(|(who, said)| (*who, said.hash)).collect()
    }

    /// What each said of `what` at `at`, as far as its bytes are here.
    pub(super) fn said_at(&self, at: Frame, what: ObjectId) -> impl Iterator<Item = (MemberKey, &[u8])> {
        self.says_of((at, what)).filter_map(|(who, said)| Some((*who, &*self.states.get(&said.hash)?.1)))
    }

    /// What each says of it now: what was told apart in place of what counts.
    fn says_of(&self, of: (Frame, ObjectId)) -> impl Iterator<Item = (&MemberKey, &Said)> {
        let apart = self.heard_apart.get(&of);
        let counts = self.heard.get(&of).into_iter().flatten();
        let counts = counts.filter(move |(m, _)| apart.is_none_or(|a| !a.contains_key(*m)));
        counts.chain(apart.into_iter().flatten().filter_map(|(m, said)| Some((m, said.as_ref()?))))
    }

    /// What `who` was told of frames before this one stays in the hash as it was: they may have let go of it by now, and it is in the running hash on one of the two sides or on
    /// both. That is so of what had settled here once, and of what is no longer kept here. What is told otherwise of such a frame, or for the first time, is told apart
    /// ([`Told::apart`]). With somebody who was apart from here all counts from the frame both name, until the two are put together. (@chunks-reviewer)
    fn fixed_below(&self, who: &MemberKey) -> Frame {
        let fixed = self.summed.max(self.settled.map_or(Frame(0), |f| f.next()));
        let anew = self.anew.get(who).filter(|a| !(a.named && a.together));
        anew.map_or(fixed, |a| fixed.min(a.from))
    }

    /// [`ReplicaImpl::take_tells`].
    fn news(&mut self) -> Vec<TellNews> {
        let Some(from) = self.changed.take() else { return Vec::new() };
        let (mut out, mut n) = (Vec::new(), std::mem::take(&mut self.apart));
        let mut before = self.given.split_off(&(from, ObjectId::from_u128(0)));
        let told: Vec<&Tell> = self.tells.range(from..).flat_map(|(_, v)| v).collect();
        let named: BTreeSet<(Frame, ObjectId)> = told.iter().map(|t| (t.at, t.what)).collect();
        let gone: Vec<(Frame, ObjectId)> = before.keys().filter(|k| !named.contains(k)).copied().collect();
        let all = told.into_iter().map(|t| ((t.at, t.what), Some(t))).chain(gone.into_iter().map(|k| (k, None)));
        let mut back = Vec::new();
        for ((at, what), tell) in all {
            let mut to = before.remove(&(at, what)).unwrap_or_default();
            for m in tell.into_iter().flat_map(|t| &t.who) {
                to.entry(*m).or_default();
            }
            // Whom to tell it, and who hears that it isn't so: each as it counts, and apart.
            let (mut new, mut gone) = ([const { Vec::new() }; 2], [const { Vec::new() }; 2]);
            to.retain(|m, g| {
                let over = at < self.fixed_below(m);
                let tell = tell.filter(|t| t.who.contains(m));
                // An answer to a guess counts nowhere, and nor does it that it isn't so after all ([`Self::counts_for`]).
                let answers = tell.map_or(g.apart, |t| t.asked.contains(m)) && g.counts.is_none();
                let apart = over || answers;
                let is = tell.map(|t| (t.said(), t.leap));
                if g.is != is || g.apart && !apart {
                    if over {
                        *match (&is, &g.counts) {
                            (Some(_), Some(_)) => &mut n.otherwise,
                            (Some(_), None) => &mut n.first,
                            (None, _) => &mut n.taken_back,
                        } += 1;
                        n.from = Some(n.from.map_or(at, |f| f.min(at)));
                    }
                    let whom = if is.is_some() { &mut new } else { &mut gone };
                    whom[usize::from(apart)].push(*m);
                    (g.is, g.apart) = (is, apart);
                }
                if !apart {
                    let word =
                        |t: &Tell| Word { said: t.said(), leap: t.leap, state: Arc::clone(&t.state), speaks: t.speaks };
                    g.counts = tell.map(word);
                }
                g.is.is_some() || g.counts.is_some()
            });
            if tell.is_none() && gone.iter().any(|who| !who.is_empty()) && self.guessed.contains_key(&at) {
                let why = self.unsaid.get(&(at, what)).copied();
                back.push((at, what, why.unwrap_or("nobody guesses it there any more, or it lies with other things")));
            }
            for (apart, who) in [false, true].into_iter().zip(gone).filter(|(_, who)| !who.is_empty()) {
                out.push(TellNews::TakenBack { at, what, who, apart });
            }
            for (apart, who) in [false, true].into_iter().zip(new).filter(|(_, who)| !who.is_empty()) {
                out.extend(tell.map(|t| TellNews::Told { tell: Tell { who, ..t.clone() }, apart }));
            }
            if !to.is_empty() {
                self.given.insert((at, what), to);
            }
        }
        self.apart = n;
        self.answers_back.extend(back);
        out
    }

    pub(super) fn scripted(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.scripted.iter().copied()
    }

    pub(super) fn note_scripted(&mut self, of: &[crate::world::ScriptTouch]) {
        self.scripted.extend(of.iter().flat_map(|s| &s.touched));
    }

    pub(super) fn near_now(&self) -> Option<&Near> {
        self.near.last_key_value().map(|(_, n)| n)
    }

    pub(super) fn near(&self, f: Frame) -> Option<&Near> {
        self.near.get(&f)
    }

    /// The entries of the step that led to `next`.
    pub(super) fn note_acted(&mut self, next: Frame, acted: Option<Acted>) {
        let shared = self.me.zip(acted).map(|(me, a)| a.shared(&me));
        if let Some(s) = shared.filter(|s| !s.is_empty()) {
            self.acted.insert(next, s);
        }
    }

    fn whole(&self, f: Frame) -> bool {
        f.0.is_multiple_of(self.every)
    }

    fn changed_from(&mut self, f: Frame) {
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
        self.passed_from(f);
    }

    /// This machine worked out what leapt to where it is at the start of `at`, and nothing else did.
    fn has_worked_out(&mut self, at: Frame, now: BTreeMap<ObjectId, Hash>) {
        let was = if now.is_empty() { self.own.remove(&at) } else { self.own.insert(at, now.clone()) };
        let was = was.unwrap_or_default();
        let other = was.keys().chain(now.keys()).filter(|x| was.get(x) != now.get(x));
        self.own_anew.extend(other.map(|x| (at, *x)));
    }

    /// Of what was told of `what` at `at`, only the words of `over` aren't taken, unless they say the same as what is (`taken`).
    fn pass_over(&mut self, at: Frame, what: ObjectId, over: Vec<(MemberKey, Hash)>, taken: Option<Hash>) {
        let over = over.into_iter().filter(|(_, hash)| Some(*hash) != taken).map(|(m, _)| m);
        let over: BTreeSet<MemberKey> = over.collect();
        let all = (at, what, MemberKey([0; 32]))..=(at, what, MemberKey([0xff; 32]));
        let was: Vec<_> = self.passed_over.range(all).copied().collect();
        if was.iter().map(|w| w.2).eq(over.iter().copied()) {
            return;
        }
        for w in &was {
            self.passed_over.remove(w);
        }
        self.passed_over.extend(over.into_iter().map(|m| (at, what, m)));
        self.passed_from(at);
    }

    fn note_leap(&mut self, teller: MemberKey, of: (Frame, ObjectId), leap: Option<Leap>) {
        match leap {
            Some(l) => {
                self.leaps.entry(of).or_default().insert(teller, l);
            }
            None => {
                if let Entry::Occupied(mut by) = self.leaps.entry(of) {
                    by.get_mut().remove(&teller);
                    if by.get().is_empty() {
                        by.remove();
                    }
                }
            }
        }
    }

    fn passed_from(&mut self, f: Frame) {
        self.passed = Some(self.passed.map_or(f, |c| c.min(f)));
    }

    /// `gap` of `who` is let go of, since no frame before its end is stepped again: what was told up to there counts for nothing.
    pub(super) fn has_ended(&mut self, who: MemberKey, gap: Gap) {
        let until = self.ended.entry(who).or_default();
        *until = gap.last.max(gap.begun).max(*until);
    }

    /// Forgets what no roll-back can reach any more: all before `oldest`, and before `floor` where things were at frames that
    /// have no state (`has`). `ends`: who didn't count when.
    pub(super) fn trim(&mut self, oldest: Frame, floor: Frame, ends: &Ends, has: impl Fn(Frame) -> bool) {
        let Some(me) = self.me else { return };
        let anew = self.anew.clone();
        let since = |m: &MemberKey, at: Frame| since(&anew, ends, (&me, m), at);
        // A state that is still given to others is worth nothing without it: whoever asks for a cell as of its frame would hear that
        // it isn't kept.
        // No older ones than there are frames to state.
        let oldest_said = Frame(floor.0.saturating_sub(self.every.saturating_mul(super::SIG_HEADS_KEPT as u64)));
        let before = oldest.max(oldest_said);
        let old: Vec<Frame> = self.near.range(..before).map(|(f, _)| *f).filter(|f| !has(*f)).collect();
        old.iter().for_each(|f| drop(self.near.remove(f)));
        if self.thinned < floor {
            // A frame that is to be stated waits its turn: after a long time stepped again there are many. And every tenth stays until it is settled, as in a copy ([`Self::keep_from`]).
            let (turn, far) = (self.every.saturating_mul(WAITS_ITS_TURN), self.every.saturating_mul(THIN));
            let waits = |f: Frame| self.whole(f) && (f.0.is_multiple_of(far) || f.0.saturating_add(turn) >= floor.0);
            let since = Frame(self.thinned.0.saturating_sub(turn));
            let range = self.near.range(since..floor).map(|(f, _)| *f);
            let gone: Vec<Frame> =
                range.filter(|f| (*f >= self.thinned || self.whole(*f)) && !has(*f) && !waits(*f)).collect();
            gone.iter().for_each(|f| drop(self.near.remove(f)));
            self.thinned = floor;
        }
        self.sending.trim(oldest);
        self.guessed = self.guessed.split_off(&oldest);
        self.unsaid = self.unsaid.split_off(&(oldest, ObjectId::from_u128(0)));
        self.room = self.room.split_off(&oldest);
        // What wasn't handed out yet stays.
        let oldest = self.changed.map_or(oldest, |c| c.min(oldest));
        // Nor may what counts anew go into a hash as long as it can still be another.
        let open = anew.values().filter(|a| !a.named || !a.together).map(|a| a.from);
        let oldest = open.fold(oldest, Frame::min);
        // Nor a word whose state is still wanted: the teller has it in theirs, and no frame settles without it. But only while it
        // counts: if one of the two has left since, or they were apart, it is in no hash any more, and maybe nobody has the state.
        // Of somebody who is silent it isn't known yet whether they are gone. They hold this up until they have an end or are back.
        let counts = |m: &MemberKey, at: Frame| {
            let left =
                [m, &me].into_iter().any(|x| !ends.counts(x, oldest) || self.ended.get(x).is_some_and(|e| at <= *e));
            !left && at >= since(m, oldest).0
        };
        let lacks = |at: Frame, by: &BTreeMap<MemberKey, Said>| {
            by.iter().any(|(m, s)| !s.large && !self.states.contains_key(&s.hash) && counts(m, at))
        };
        let old = self.heard.range(..(oldest, ObjectId::from_u128(0)));
        let oldest = old.into_iter().find(|((at, _), by)| lacks(*at, by)).map_or(oldest, |((at, _), _)| *at);
        let from = (oldest, ObjectId::from_u128(0));
        // Whoever told it may still tell something else of a frame that hasn't settled there, and it counts in place of this. So what each of them told is kept until they
        // state that it has: else it would be in this hash as it was, and in theirs as it is (@engine-architect, @chunks-reviewer).
        let open = |at: Frame, m: &MemberKey| self.settled_by.get(m).is_some_and(|f| at > *f) && counts(m, at);
        let mut old = self.heard.range(..from);
        let heard_to = old.find(|((at, _), by)| by.keys().any(|m| open(*at, m))).map_or(oldest, |((at, _), _)| *at);
        let heard_from = (heard_to, ObjectId::from_u128(0));
        self.heard_from = self.heard_from.max(heard_to);
        self.summed = self.summed.max(oldest);
        self.own = self.own.split_off(&oldest);
        self.own_anew = self.own_anew.split_off(&from);
        self.brought = self.brought.split_off(&from);
        self.answered = self.answered.split_off(&from);
        let done = |first: Option<Frame>| first.is_some_and(|f| f < oldest);
        self.tells = self.tells.split_off(&oldest);
        // All of it was handed out, so what each of them was told and counts is in here.
        let kept = self.given.split_off(&from);
        let mut told: BTreeMap<MemberKey, Vec<(Frame, ObjectId, Said)>> = BTreeMap::new();
        for ((at, what), to) in std::mem::replace(&mut self.given, kept) {
            for (m, word) in to.into_iter().filter_map(|(m, g)| Some((m, g.counts?))) {
                told.entry(m).or_default().push((at, what, word.said));
            }
        }
        for (m, all) in told {
            let sums = self.sums.entry(m).or_default();
            for of in all.chunk_by(|a, b| a.0 == b.0) {
                let at = of[0].0;
                *sums = sums.go_on(since(&m, at));
                if at >= sums.since {
                    add(&mut sums.told, at, of.iter().map(|(_, what, said)| (*what, *said)));
                }
            }
        }
        let first = self.heard.keys().next().into_iter().chain(self.heard_apart.keys().next()).min();
        if first.is_some_and(|(f, _)| *f < heard_to) {
            let kept = self.heard.split_off(&heard_from);
            let gone = std::mem::replace(&mut self.heard, kept);
            let who: BTreeSet<MemberKey> = gone.values().flat_map(|by| by.keys().copied()).collect();
            for m in who {
                let sums = self.sums.entry(m).or_default();
                by_frame(&gone, &self.passed_over, &self.states, &m, |at, of| {
                    // Of a frame before the one that `told` begins with there is nothing that counts any more.
                    *sums = sums.go_on(since(&m, at));
                    if at >= sums.since {
                        add(&mut sums.got, at, of);
                    }
                });
            }
            self.heard_apart = self.heard_apart.split_off(&heard_from);
            self.taken = self.taken.split_off(&heard_from);
            self.there = self.there.split_off(&heard_from);
            self.from_afar = self.from_afar.split_off(&heard_from);
            self.awaited = self.awaited.split_off(&heard_from);
            self.leaps = self.leaps.split_off(&heard_from);
            self.uncaused = self.uncaused.split_off(&heard_from);
            self.anew_first = self.anew_first.split_off(&heard_from);
            self.aside.1 = self.aside.1.split_off(&heard_from);
            self.otherwise.0.retain(|(at, ..)| *at >= heard_to);
            self.passed_over = self.passed_over.split_off(&(heard_from.0, heard_from.1, MemberKey([0; 32])));
            self.states.retain(|_, (at, _)| *at >= heard_to);
        }
        if done(self.acted.keys().next().copied()) {
            let kept = self.acted.split_off(&oldest);
            for (at, of) in std::mem::replace(&mut self.acted, kept) {
                for (m, hash) in of {
                    let sums = self.sums.entry(m).or_default();
                    // What was told above may have taken them past this one.
                    *sums = sums.go_on(since(&m, at));
                    if at >= sums.acts_since {
                        sums.acts = chained(sums.acts, at, hash);
                    }
                }
            }
        }
        self.ended.retain(|_, until| *until >= oldest);
        self.folded.retain(|f| f.until >= oldest);
        // Also of whom nothing was told since: the world forgets when they came back.
        for (m, sums) in &mut self.sums {
            *sums = sums.go_on(since(m, oldest));
        }
    }

    /// The hashes of what is no longer kept that go into those with `who` at `at`.
    fn sums_at(&self, who: &MemberKey, at: Frame, ends: &Ends) -> Sums {
        let since = self.me.map(|me| since(&self.anew, ends, (&me, who), at)).unwrap_or_default();
        self.sums.get(who).copied().unwrap_or_default().go_on(since)
    }

    /// What `who` and this machine's player tell each other counts from `from` on, if that is later than so far. `named`: they say so
    /// themselves.
    fn count_since(&mut self, who: MemberKey, from: Frame, named: bool) {
        match self.anew.get_mut(&who) {
            Some(a) if a.from == from => a.named |= named,
            Some(a) if a.from > from => {}
            was => {
                let together = named && was.is_some_and(|a| a.together);
                self.anew.insert(who, Anew { from, named, together, lost: false });
                self.heard_from = self.heard_from.min(from);
                // What was told apart counts from there on too.
                self.changed_from(from);
            }
        }
    }

    /// What `who` and this machine's player tell each other counts from `from` on though nobody was apart. `named`: they say so themselves.
    fn count_lost_since(&mut self, who: MemberKey, from: Frame, named: bool) {
        let lost = self.anew.get(&who).is_none_or(|a| a.lost || a.together);
        self.count_since(who, from, named);
        // Nothing is put together for it, and all that is kept until then would be kept for good.
        if let Some(a) = self.anew.get_mut(&who).filter(|a| lost && a.from == from) {
            (a.together, a.lost) = (true, true);
        }
    }

    /// Whether what `t` says to `who` goes into the hash over what they are told. An answer to a guess doesn't, but where a word on the same thing at that frame counts already, it takes its place.
    fn counts_for(&self, t: &Tell, who: &MemberKey) -> bool {
        let has_word =
            || self.given.get(&(t.at, t.what)).and_then(|to| to.get(who)).is_some_and(|g| g.counts.is_some());
        t.who.contains(who) && (!t.asked.contains(who) || has_word())
    }

    /// What of these goes into the hashes over what is told, with to whom.
    fn what_counts(&self, tells: &[Tell]) -> Vec<(ObjectId, Hash, bool, Vec<MemberKey>)> {
        let to = |t: &Tell| t.who.iter().copied().filter(|m| self.counts_for(t, m)).collect::<Vec<_>>();
        let all = tells.iter().map(|t| (t.what, t.hash, t.open, to(t)));
        all.filter(|(.., to)| !to.is_empty()).collect()
    }

    /// [`ReplicaImpl::told_sum`].
    fn told_sum(&self, who: &MemberKey, up_to: Frame, ends: &Ends) -> Short {
        let Sums { since, told: mut sum, .. } = self.sums_at(who, up_to, ends);
        let fixed = self.fixed_below(who);
        let old = self.given.range(..(fixed.min(up_to.next()), ObjectId::from_u128(0)));
        let old = old.filter(|((at, _), _)| *at >= since);
        let old = old.filter_map(|((at, what), to)| Some((*at, *what, to.get(who)?.counts.as_ref()?.said)));
        for of in old.collect::<Vec<_>>().chunk_by(|a, b| a.0 == b.0) {
            add(&mut sum, of[0].0, of.iter().map(|(_, what, said)| (*what, *said)));
        }
        for (at, v) in self.tells.range(..=up_to).filter(|(at, _)| **at >= since.max(fixed)) {
            add(&mut sum, *at, v.iter().filter(|t| self.counts_for(t, who)).map(|t| (t.what, t.said())));
        }
        if let Some(at) = self.never_went.filter(|at| (since..=up_to).contains(at)) {
            sum = chained(sum, at, Hash([0xff; 32]));
        }
        sum
    }

    /// The running hash over the entries that both this machine's player and `who` were to have, up to the start of `up_to`.
    /// While a joining's time isn't over, with the places that were to be worked out for it ([`Folded`]).
    fn acts_sum(&self, who: &MemberKey, up_to: Frame, ends: &Ends) -> Short {
        let (since, sum) = self.acts_alone(who, up_to, ends);
        let folded = self.folded.iter().filter(|f| since <= f.at && (f.at..=f.until).contains(&up_to));
        folded.filter_map(|f| Some((f.at, *f.of.get(who)?))).fold(sum, |sum, (at, hash)| chained(sum, at, hash))
    }

    /// The same over the entries alone, with the frame from which on they count.
    fn acts_alone(&self, who: &MemberKey, up_to: Frame, ends: &Ends) -> (Frame, Short) {
        let Sums { acts_since: since, acts: sum, .. } = self.sums_at(who, up_to, ends);
        let acted = self.acted.range(..=up_to).filter(|(at, _)| **at >= since);
        let acted = acted.filter_map(|(at, of)| Some((*at, *of.get(who)?)));
        (since, acted.fold(sum, |sum, (at, hash)| chained(sum, at, hash)))
    }

    /// [`ReplicaImpl::got_sum`].
    fn got_sum(&self, from: &MemberKey, up_to: Frame, ends: &Ends) -> Short {
        let Sums { since, got: mut sum, .. } = self.sums_at(from, up_to, ends);
        by_frame(&self.heard, &self.passed_over, &self.states, from, |at, of| {
            if (since..=up_to).contains(&at) {
                add(&mut sum, at, of);
            }
        });
        sum
    }
}

/// From which frame on, at `at`, what `me` and `who` tell each other counts, and from which the entries that both were to have: since one
/// of them came back anew, or since the frame that both name for a time apart, or for what was lost ([`Anew`]).
///
/// The entries count from the same frame as what is told (friend's game of batch 700, case 44, @provenance-eng, @engine-architect). What was done before that a return brings in, and a later one may bring something
/// from before the frame of the first: an action that somebody hadn't sent, as they didn't know yet that this player was near. Nobody can put that into a hash that has gone on since, so the two would never have
/// had the same again, for good, though both have every action. That something of theirs is still held back is stated by itself ([`pe_seams::statement::With::not_in_yet`]), and what came of it all is in what the two have ([`pe_seams::statement::With::both`]).
fn since(
    anew: &BTreeMap<MemberKey, Anew>,
    ends: &Ends,
    (me, who): (&MemberKey, &MemberKey),
    at: Frame,
) -> (Frame, Frame) {
    let back = ends.since(me, who, at);
    let apart = anew.get(who).map(|a| a.from).filter(|f| *f <= at);
    let since = apart.map_or(back, |f| f.max(back));
    (since, since)
}

impl Tell {
    fn told(&self) -> Told {
        let state = self.speaks.then(|| Arc::clone(&self.state));
        Told { at: self.at, what: self.what, said: Some(self.said()), state, leap: self.leap, apart: false }
    }

    pub fn said(&self) -> Said {
        Said { hash: self.hash, open: self.open, large: self.state.len() > MAX_STATE }
    }
}

/// Adds to a running hash what was told at `at`, by id. A guess isn't in it, and neither is a frame at which nothing was told.
fn add(sum: &mut Short, at: Frame, of: impl IntoIterator<Item = (ObjectId, Said)>) {
    let mut h = Hasher::new("pe.told.frame.v1");
    let mut any = false;
    for (what, said) in of.into_iter().filter(|(_, s)| !s.open) {
        any = true;
        h.write(&what.to_u128().to_le_bytes()).write_hash(&said.hash);
    }
    if any {
        *sum = chained(*sum, at, h.finish());
    }
}

/// What `from` told, frame by frame, but for what was passed over, and for that whose state isn't here yet: a frame would settle in which
/// it is missing. Of what is too large to be sent only the word can come; whether it is right there the places show, which are compared as well.
fn by_frame(
    heard: &Heard,
    over: &BTreeSet<(Frame, ObjectId, MemberKey)>,
    states: &BTreeMap<Hash, (Frame, Arc<[u8]>)>,
    from: &MemberKey,
    mut f: impl FnMut(Frame, Vec<(ObjectId, Said)>),
) {
    let all = heard.iter().filter_map(|((at, what), by)| Some((*at, *what, *by.get(from)?)));
    let all = all.filter(|(_, _, said)| said.large || states.contains_key(&said.hash));
    let mut all = all.filter(|(at, what, _)| over.is_empty() || !over.contains(&(*at, *what, *from))).peekable();
    while let Some((at, what, said)) = all.next() {
        let mut of = vec![(what, said)];
        while let Some((_, what, said)) = all.next_if(|n| n.0 == at) {
            of.push((what, said));
        }
        f(at, of);
    }
}

/// What somebody told, read.
enum Came {
    /// All that this edit did, if one is named.
    Things(Box<Arrival>, Option<ActAt>),
    Before(Box<Arrival>),
    Run(super::runs::Word),
    Counted(Vec<pe_world::guests::Change>),
}

/// What to tell of a step, before its state is saved. With nobody in `who` it leapt here as others will tell it, and this machine worked
/// it out too.
#[derive(Debug)]
pub(super) struct Due {
    ids: Vec<ObjectId>,
    who: Vec<MemberKey>,
    speaks: bool,
    leap: Option<Leap>,
    /// It is told as it was before the step, with these entries.
    before: Option<Vec<ActAt>>,
    /// It is all that this edit did.
    edit: Option<ActAt>,
    /// Only what somebody had of what the edit takes, named by this: the rest others tell.
    part: Option<ObjectId>,
}

impl Due {
    /// What is told of an edit has one name, so that nothing more is to come once that is here.
    fn what(&self) -> ObjectId {
        let act = self.before.as_ref().map(|acts| acts[0]).or(self.edit);
        act.map_or_else(|| self.ids[0], |act| name_of(&act, self.part))
    }
}

/// The most lines on what others had otherwise that wait for whoever writes the log.
const MOST_LINES: usize = 32;

/// The most entries that what is told as it was before names: each is asked for that isn't here. With more the result is told.
const MOST_BEFORE: usize = 64;

/// The name under which what an entry takes is told as it was before, or all that an edit did; or the `part` of it that one of those had who have only that,
/// named by its least thing.
fn name_of(act: &ActAt, part: Option<ObjectId>) -> ObjectId {
    let mut h = Hasher::new("pe.told.before.v1");
    h.write(&act.author.0).write_hash(&act.chain.0).write(&act.seq.to_le_bytes());
    if let Some(x) = part {
        h.write(&x.to_u128().to_le_bytes());
    }
    ObjectId::from_u128(u128::from_le_bytes(*h.finish().0.first_chunk().expect("a hash has 32 bytes")))
}

/// What of `a` says where it is: all of it, but for something fixed that is only the floor under the rest of it. That is so if something in it has a body that moves, or if something hangs below the
/// fixed one (@chunks-reviewer).
///
/// What it hangs on itself has no part in that. It may have no body, and lie anywhere: taken for something that moves, it made a small fixed box that hung on something far away the floor, and whoever
/// stood beside the box somebody who isn't there. Each of their answers was refused, and the two never had the same of what they told each other (case 45, `l45-1026d`, `l45-1031a`).
fn but_for_floors(a: &Arrival) -> impl Iterator<Item = &ObjectId> {
    let moves = a.image.objects().any(|x| !a.image.has_static(x));
    let above: BTreeSet<ObjectId> = a.ids.iter().filter_map(|x| a.world.store().parent(*x)).collect();
    a.ids.iter().filter(move |x| !(a.image.has_static(**x) && (moves || above.contains(x))))
}

/// The same without what it only hangs on, if that has no body and is in `here` just as in `a`. It may lie anywhere, or nowhere at all, and comes along for its place alone: most of what is in a world hangs on one thing at
/// its middle, and whoever stood there had all since stepped again for each word about something a kilometre away (case 45, `l45-1175b`: back by up to 280 s, 23 times). If it is otherwise here, whatever else hangs on it
/// lies elsewhere too, also beside this player (@engine-architect).
fn but_for_what_it_hangs_on<'a>(a: &'a Arrival, here: &'a World) -> impl Iterator<Item = &'a ObjectId> {
    let above: BTreeSet<ObjectId> = a.ids.iter().filter_map(|x| a.world.store().parent(*x)).collect();
    let has_body = |x: ObjectId| a.image.has_static(x) || a.image.group_of(x).is_some();
    let is_so = |x: ObjectId| here.same_object(&a.world, x);
    but_for_floors(a).filter(move |x| !above.contains(x) || has_body(**x) || !is_so(**x))
}

/// Whose word is tried first, where several say different things of one thing, `of` that frame and name. Whoever only guesses it comes after all who don't. Then whoever has been there longest,
/// by `since`, and of two for whom that is alike the one of [`pe_seams::tie::whose`].
///
/// (Case 12, batch 450) By the key alone, three who came to a pile one after the other each took the others' words of it before those of the one who had been there all along. Each such word
/// had all since stepped again, that gave the others something else to hear, and so it went on to the end of the game. What the longest there says doesn't come of what it was told by those who came
/// later, so it goes round no more: whoever hears the words counts in the order themselves ([`ReplicaImpl::take_heard`]).
fn in_order<'a>(
    of: (Frame, ObjectId),
    heard: impl IntoIterator<Item = (&'a MemberKey, &'a Said)>,
    since: impl Fn(&MemberKey) -> Option<Frame>,
) -> Vec<(&'a MemberKey, &'a Said)> {
    let mut all: Vec<_> = heard.into_iter().collect();
    let rank = |(who, said): &(&MemberKey, &Said)| (said.open, since(who).unwrap_or(Frame(u64::MAX)));
    all.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| by_lot(of, a.0, b.0)));
    all
}

/// Which of two comes first who have been there equally long.
fn by_lot((at, what): (Frame, ObjectId), a: &MemberKey, b: &MemberKey) -> std::cmp::Ordering {
    let first = |x: &MemberKey| pe_seams::tie::whose(at, Some(what), [*a, *b]) == Some(*x);
    if a == b { std::cmp::Ordering::Equal } else { first(b).cmp(&first(a)) }
}

/// All who said this of it.
fn who_says(t: &Telling, of: (Frame, ObjectId), hash: Hash) -> Vec<MemberKey> {
    let mut all: Vec<MemberKey> = t.says_of(of).filter(|(_, said)| said.hash == hash).map(|(m, _)| *m).collect();
    all.sort_unstable();
    all
}

/// The edit of which `leap` says that `what` is all that it did.
fn edit_of(leap: &Leap, what: ObjectId) -> Option<ActAt> {
    match leap.cause {
        Cause::Act { at, .. } if name_of(&at, None) == what => Some(at),
        _ => None,
    }
}

/// [`BEFORE`], how many entries, these, the one that moved it first, and [`Arrival::to_bytes`].
fn before_bytes(acts: &[ActAt], things: &[u8]) -> Vec<u8> {
    let mut out = vec![BEFORE];
    // At most [`MOST_BEFORE`].
    out.push(acts.len() as u8);
    for a in acts {
        out.extend(a.author.0);
        out.extend(a.chain.0.0);
        out.extend(a.seq.to_le_bytes());
    }
    out.extend(things);
    out
}

/// [`before_bytes`] without the first one: the entries, and the rest.
fn read_before(b: &[u8]) -> Option<(Vec<ActAt>, &[u8])> {
    let (&n, mut b) = b.split_first()?;
    if n == 0 || usize::from(n) > MOST_BEFORE {
        return None;
    }
    let mut acts = Vec::new();
    for _ in 0..n {
        let (author, rest) = b.split_first_chunk::<32>()?;
        let (chain, rest) = rest.split_first_chunk::<32>()?;
        let (seq, rest) = rest.split_first_chunk::<8>()?;
        acts.push(ActAt { author: MemberKey(*author), chain: ChainId(Hash(*chain)), seq: u64::from_le_bytes(*seq) });
        b = rest;
    }
    Some((acts, b))
}

/// What came here for one step only, by the frame it led to and its name: those things that weren't here before.
type Brought = BTreeMap<(Frame, ObjectId), BTreeSet<ObjectId>>;

/// One of each, or a pair's running hashes would have twice what was got once: a fixed thing may be near several groups, and have
/// come here itself.
fn once_each(due: Vec<Due>) -> Vec<Due> {
    let mut out: BTreeMap<ObjectId, Due> = BTreeMap::new();
    for d in due {
        match out.entry(d.what()) {
            Entry::Vacant(e) => {
                e.insert(d);
            }
            Entry::Occupied(mut e) => {
                let one = e.get_mut();
                one.speaks |= d.speaks;
                one.leap = one.leap.or(d.leap);
                let new: Vec<MemberKey> = d.who.into_iter().filter(|m| !one.who.contains(m)).collect();
                one.who.extend(new);
            }
        }
    }
    out.into_values().collect()
}

/// What an entry did where whoever had it isn't: who lacks it, who tells it, and how it got there.
struct Afar {
    ids: BTreeSet<ObjectId>,
    lacking: Players,
    tell: Players,
    leap: Leap,
    /// [`Due::part`].
    part: Option<ObjectId>,
}

/// The step's own part in what is told: its entries, and what else changed something in it.
struct Stepped<'a> {
    acts: &'a [Act],
    /// As it was at the start, if that was kept.
    before: Option<&'a World>,
    /// What a script did something to, and what a hand holds.
    not_by_acts: &'a BTreeSet<ObjectId>,
}

/// All that the entry `at` takes, and the entries of its step that changed any of what comes along with that, itself first; with what
/// those take, and so on. `None` where that isn't enough to work out what became of it: no state was kept, since no entry places or
/// hangs up anything; it only let something come loose; or a hand or a script did something to it as well. `only`: only these of what it takes.
fn before_of(
    at: &ActAt,
    only: Option<&BTreeSet<ObjectId>>,
    step: &Stepped,
    gone: impl Fn(ObjectId) -> bool,
) -> Option<(Vec<ObjectId>, Vec<ActAt>)> {
    let (first, before) = (step.acts.iter().find(|a| a.at() == *at)?, step.before?);
    let mut takes: BTreeSet<ObjectId> = first.takes().filter(|x| only.is_none_or(|o| o.contains(x))).collect();
    // Of what is deleted and nothing else, what hung on it stays where it is, and nobody has to send a whole house for that.
    if takes.iter().all(|x| gone(*x)) {
        return None;
    }
    let mut acts = vec![*at];
    loop {
        // A part of something comes with all of it.
        let along = before.units(takes.iter().copied());
        if !along.is_disjoint(step.not_by_acts) {
            return None;
        }
        let new: Vec<&Act> = step.acts.iter().filter(|a| a.touches(&along) && !acts.contains(&a.at())).collect();
        if new.is_empty() {
            return Some((takes.into_iter().collect(), acts));
        }
        if new.iter().any(|a| a.is_by_hand()) || acts.len() + new.len() > MOST_BEFORE {
            return None;
        }
        acts.extend(new.iter().map(|a| a.at()));
        takes.extend(new.iter().flat_map(|a| a.takes()));
    }
}

/// What leapt, for these: as it was before the step if that is enough, else as it is.
fn far(ids: Vec<ObjectId>, (who, speaks): (Vec<MemberKey>, bool), leap: Leap, step: &Stepped, now: &Places) -> Due {
    let gone = |x| now.home(x).is_none();
    let before = match &leap.cause {
        Cause::Act { at, .. } => before_of(at, None, step, gone),
        Cause::Script => None,
    };
    match before {
        Some((ids, acts)) => Due { ids, who, speaks, leap: None, before: Some(acts), edit: None, part: None },
        None => Due { ids, who, speaks, leap: Some(leap), before: None, edit: None, part: None },
    }
}

/// Whether something is told as a leap, and by whom: by those who had it, if none of them is `there`, where it is now. `long`: who had it
/// for sure; `had`: whoever had its place at all, who count only if there are no others. `None`: whoever is there tells it.
fn from_afar(there: Players, long: Players, had: Players) -> Option<Players> {
    let had = if long.is_empty() { had } else { long };
    Some(had).filter(|h| !h.is_empty() && (there & *h).is_empty())
}

/// Where what leapt was before, and what took it to where it is: the entry that names one of `ids`, or something one of them hung on or
/// was copied from. `None` for what was nowhere.
fn leap_of([was, now]: [&Places; 2], ids: &[ObjectId], acts: &[Act]) -> Option<Leap> {
    let act = ids.iter().find_map(|&x| {
        let thing = was.home(x).and_then(|h| h.thing);
        let above: Vec<ObjectId> = std::iter::successors(thing, |&t| was.hangs_below(t)).collect();
        // Of several the last one counts.
        acts.iter()
            .rev()
            .find_map(|a| Some((a.moved(x, &above, |a| now.home(a).is_none())?, was.cell(a.source(x).unwrap_or(x))?)))
    });
    // A house without its far wall lies in a smaller cell.
    let by_part = |x: ObjectId| {
        let is = |y: ObjectId| y != x && was.home(y).is_some_and(|h| h.thing == Some(x));
        Some((acts.iter().rev().find_map(|a| a.moved_by_part(is))?, was.cell(x)?))
    };
    let act = act.or_else(|| ids.iter().find_map(|&x| by_part(x)));
    let (cause, from) = act.or_else(|| Some((Cause::Script, ids.iter().find_map(|&x| was.cell(x))?)))?;
    Some(Leap { from, cause })
}

/// Whether the thing `t`, which goes together with others in `base`, was put elsewhere since that was found, at once or little by little.
/// The physics names what left its box in a step, but not what was put somewhere right before it.
fn was_put(base: &Near, now: &Places, t: ObjectId) -> bool {
    let (Some(of), Some(is)) = (base.of.get(&t), now.thing(t)) else { return true };
    let was = of.ids.binary_search(&t).ok().and_then(|i| of.pos[i]);
    let far = |(a, b): (Pos, Pos)| (b - a).0.iter().any(|d| d.abs() > LEAP);
    base.cell(t) != Some(is.cell) || was.zip(is.at.map(|t| t.pos)).is_none_or(far)
}

/// Sets of things found so far, and which set each is in.
#[derive(Default)]
struct Sets {
    of: BTreeMap<ObjectId, usize>,
    sets: Vec<(BTreeSet<ObjectId>, BTreeSet<ObjectId>)>,
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// From the next step on, tells others what comes near them. `me`: this machine's player. [`Self::both`] is there at the
    /// multiples of `every`, the same on every machine: a frame of statements.
    pub fn tell_others(&mut self, me: MemberKey, every: u64) {
        let loads_for = LOADS_WITHIN_S * u64::from(self.world.settings().rate.hz());
        let begins_as = Some((me, every));
        let never_went = self.never_went;
        self.telling =
            Telling { me: Some(me), begins_as, every: every.max(1), loads_for, never_went, ..Telling::default() };
        self.cells.arrivals.set_me(me);
        self.cells.arrivals.elsewhere().load_within(loads_for);
    }

    /// Test hook: for how many frames it is kept where things were; for how many of those though they have no state (any more) and aren't to be stated; for how many only because they are to be stated; and how many have
    /// all that a statement says of them. `drops`: 1 lets go of the second kind, 2 of the third, 3 of all but the newest, to see what they took. What is let go of can't be stated any more ([`ReplicaImpl::lean_parts`]).
    #[doc(hidden)]
    pub fn notes_kept(&mut self, drops: u8) -> [usize; 4] {
        let has = |f: &Frame| self.ring.get(*f).is_some() || self.derived.contains_key(f) || self.given.contains_key(f);
        let only: Vec<Frame> = self.telling.near.keys().filter(|f| !has(f)).copied().collect();
        let (stated, left): (Vec<Frame>, Vec<Frame>) = only.into_iter().partition(|f| self.telling.whole(*f));
        let full = |s: &SigState| s.part.is_some() && !s.lean;
        let parts = self.sig_heads.values().filter(|s| full(s)).count();
        let kept = [self.telling.near.len(), left.len(), stated.len(), parts];
        match (drops, self.telling.near.last_key_value().map(|(f, _)| *f)) {
            (1, Some(newest)) => left.iter().filter(|f| **f < newest).for_each(|f| drop(self.telling.near.remove(f))),
            (2, Some(newest)) => stated.iter().filter(|f| **f < newest).for_each(|f| drop(self.telling.near.remove(f))),
            (3, Some(newest)) => self.telling.near = self.telling.near.split_off(&newest),
            _ => return kept,
        }
        self.leaned = 0;
        self.lean_parts();
        kept
    }

    /// These ran in the step that led here, as if something of what they touch had left its box in it. What goes together is found anew only then, and a test can't wait for that.
    #[cfg(test)]
    pub(super) fn have_just_run(&mut self, ids: &[ObjectId]) {
        let f = self.frame;
        let now = self.telling.near.get_mut(&f).expect("what goes together at this frame");
        ids.iter().for_each(|x| _ = now.right.insert(*x, RightAt(f)));
    }

    /// At the start of a step and at its end: as soon as the world goes by places, it is known whose machine this is
    /// ([`pe_seams::Replica::states_as`]).
    pub(super) fn begin_telling(&mut self, live: bool) {
        let Some((me, every)) = self.telling.begins_as.filter(|_| !self.telling.on()) else { return };
        if (live || self.telling.copy) && self.world.in_parts() {
            let copy = self.telling.copy;
            self.tell_others(me, every);
            self.telling.copy = copy;
        }
    }

    /// (For tests) As if something told of `at` had been lost for good: the others never have the same as this machine of what it told them, until that counts anew.
    #[doc(hidden)]
    pub fn with_a_word_that_never_went(mut self, at: Option<Frame>) -> Self {
        self.never_went = at;
        self
    }

    /// Sets how many frames after a place came into somebody's range they are taken to have it: a minute's, if nobody says.
    /// Until then they are told what moves in it.
    pub fn places_load_within(&mut self, frames: u64) {
        self.telling.loads_for = frames;
        self.cells.arrivals.elsewhere().load_within(frames);
    }

    /// Test seam, never used in the app: answers to guesses count like any word.
    #[doc(hidden)]
    pub fn count_answers(&mut self) {
        self.telling.answers_count = true;
    }

    pub fn tell_counts(&self) -> TellCounts {
        self.telling.counts
    }

    /// [`Self::take_tells`] by who is to be told it.
    pub fn to_tell(&mut self) -> Vec<(MemberKey, Vec<Told>)> {
        let mut out: BTreeMap<MemberKey, Vec<Told>> = BTreeMap::new();
        for news in self.take_tells() {
            let (who, told) = match news {
                TellNews::TakenBack { at, what, who, apart } => {
                    (who, Told { at, what, said: None, state: None, leap: None, apart })
                }
                TellNews::Told { tell, apart } => (tell.who.clone(), Told { apart, ..tell.told() }),
            };
            for m in who {
                out.entry(m).or_default().push(told.clone());
            }
        }
        out.into_iter().collect()
    }

    /// From which frame on what was told or heard has changed since the last call, if it has: what was stated of it doesn't hold
    /// any more, even where the world is as it was.
    pub fn take_passed_anew(&mut self) -> Option<Frame> {
        self.telling.passed.take()
    }

    /// `who` only guesses `things` at the start of `at`, by their statement. Those that this machine has as they really are it
    /// tells them of that frame, however they came to guess them; else they would go on with the guess, which may be elsewhere
    /// and meet something of theirs. Nothing for what is a guess here too, or lies where this machine's player isn't. Whether
    /// there was anything new to ask.
    pub fn tell_what_is_guessed(&mut self, who: MemberKey, at: Frame, things: &[ObjectId]) -> bool {
        if !self.telling.on() || at > self.frame {
            return false;
        }
        let Some(own) = self.state_to_tell(at) else { return false };
        let of = self.telling.guessed.entry(at).or_default();
        let new = things.iter().filter(|x| of.entry(**x).or_default().insert(who)).count();
        if new == 0 {
            return false;
        }
        let out = self.telling.tells.remove(&at).unwrap_or_default();
        self.put_tells(at, out, own.as_ref(), true);
        true
    }

    /// The state that what is guessed at `at` is told from: `Some(None)` if it's in the ring, `None` if there is none. Where frames were stepped again beside the game, the states of those
    /// that are stated are only among those that others are given from. Not one that lacks what came in since (@chunks-reviewer).
    #[allow(clippy::option_option)]
    fn state_to_tell(&self, at: Frame) -> Option<Option<(W::Saved, Arc<Keyframe>)>> {
        if self.ring.get(at).is_some() {
            return Some(None);
        }
        let g = self.given.get(&at).filter(|_| self.given_frames().any(|f| f == at))?;
        Some(Some((g.key.world.clone(), g.key.image.clone())))
    }

    /// (`l46-1001d`) A copy took over that didn't know yet what others guess at `these`. They get their answer from its states; it is asked for only once.
    pub(super) fn answer_since(&mut self, these: Vec<Frame>) {
        let t = self.frame;
        // What is after the present is stepped again by the live line, which answers it itself.
        for at in these.into_iter().filter(|at| *at <= t) {
            let Some(own) = self.state_to_tell(at) else {
                // Nothing to say it from. Whoever still guesses it is answered once this frame is stated again.
                self.telling.guessed.remove(&at);
                continue;
            };
            let out = self.telling.tells.remove(&at).unwrap_or_default();
            self.put_tells(at, out, own.as_ref(), true);
        }
    }

    /// (Every player holds the whole domain) `next` has been stepped to. If it is one that is stated, its state stays for a while: what somebody guesses there they say only once
    /// they have stated it, and then they are told how it was at that frame. The policy would let most of them go after half a second. The others are given from the same
    /// states, so it costs no more than they do.
    pub(super) fn keep_to_tell(&mut self, next: Frame) {
        if self.telling.on()
            && next.0.is_multiple_of(self.telling.every)
            && self.world.part_world().is_some_and(|w| w.holds_all().is_some())
        {
            self.ring.ask_newest(next, GIVEN);
        }
    }

    /// All this machine tells `who` from `from` on, for somebody whose running hash says that something got lost. Of a frame that is over here first the word that counts, then
    /// what is so, if that is something else ([`Told::apart`]).
    pub fn tell_again(&self, who: &MemberKey, from: Frame) -> Vec<Told> {
        let t = &self.telling;
        let fixed = t.fixed_below(who).max(from);
        let start = |f: Frame| (f, ObjectId::from_u128(0));
        let old = t.given.range(start(from)..start(fixed)).filter_map(|(of, to)| Some((*of, to.get(who)?)));
        let old = old.flat_map(|((at, what), g)| {
            let counts = g.counts.as_ref().map(|w| {
                let state = w.speaks.then(|| Arc::clone(&w.state));
                Told { at, what, said: Some(w.said), state, leap: w.leap, apart: false }
            });
            // Its state they ask for.
            let (said, leap) = g.is.map_or((None, None), |(said, leap)| (Some(said), leap));
            counts.into_iter().chain(g.apart.then_some(Told { at, what, said, state: None, leap, apart: true }))
        });
        let all = t.tells.range(fixed..).flat_map(|(_, v)| v);
        let all =
            all.filter(|t| t.who.contains(who)).map(|told| Told { apart: !t.counts_for(told, who), ..told.told() });
        old.chain(all).collect()
    }

    /// What was told apart since the last call. For the log.
    pub fn told_apart(&mut self) -> ToldApart {
        std::mem::take(&mut self.telling.apart)
    }

    /// `teller` told this machine all this ([`Self::hear`]). `anew`: it is all they tell from that frame on. Gives how much of it
    /// didn't go in, and the first reason.
    pub fn hear_all(
        &mut self,
        teller: MemberKey,
        anew: Option<Frame>,
        told: Vec<Told>,
    ) -> Result<(), (usize, HearError)> {
        let mut bad: Option<(usize, HearError)> = None;
        let mut note = |r: Result<(), HearError>| {
            if let Err(e) = r {
                bad = Some(bad.take().map_or((1, e), |(n, first)| (n + 1, first)));
            }
        };
        if let Some(from) = anew {
            let named: BTreeSet<(Frame, ObjectId)> = told.iter().map(|t| (t.at, t.what)).collect();
            let from = (from, ObjectId::from_u128(0));
            let old = self.telling.heard.range(from..).filter(|(_, by)| by.contains_key(&teller)).map(|(k, _)| *k);
            let apart = self.telling.heard_apart.range(from..).filter(|(_, by)| by.contains_key(&teller));
            let old: BTreeSet<(Frame, ObjectId)> = old.chain(apart.map(|(k, _)| *k)).collect();
            for (at, what) in old.into_iter().filter(|k| !named.contains(k)) {
                note(self.hear(teller, at, what, None));
            }
        }
        let mut told = told.into_iter().peekable();
        while let Some(t) = told.next() {
            // The state first: then what is said goes in at once.
            if let (Some(said), Some(bytes)) = (t.said, t.state)
                && t.at.0 <= self.frame.0.saturating_add(FAR_AHEAD)
                && state_hash(&bytes) == said.hash
            {
                self.telling.states.insert(said.hash, (t.at, bytes));
            }
            // What `hear` refuses for its frame would never be cleared away.
            let near = t.at.0 <= self.frame.0.saturating_add(FAR_AHEAD);
            self.telling.note_leap(teller, (t.at, t.what), t.leap.filter(|_| near && t.said.is_some()));
            // What counts, and what is so by now ([`Self::tell_again`]): only both together say what is to be here. One by one it went in and out again each time it was told once more, and all since was
            // stepped again though nothing was new (case 46: W and B from the same frame again and again for ten minutes).
            let goes_on = told.peek().is_some_and(|n| (n.at, n.what) == (t.at, t.what));
            note(self.hear_word(teller, (t.at, t.what), t.said, (t.apart, goes_on)));
        }
        bad.map_or(Ok(()), Err)
    }

    /// `teller` told this machine that the group named by `what` is so at the start of `at`, or with `None` takes back what they
    /// told of it. Everybody who is there tells it: what the first of them says who doesn't guess it goes in as an [`Arrival`], once its state is here
    /// ([`Self::hear_state`]), and is replaced when that one tells it otherwise.
    pub fn hear(&mut self, teller: MemberKey, at: Frame, what: ObjectId, said: Option<Said>) -> Result<(), HearError> {
        self.hear_word(teller, (at, what), said, (false, false))
    }

    /// [`Self::hear`]. `apart`: it is so, but what they told of it before goes on counting ([`Told::apart`]). `goes_on`: they say more of it, so nothing goes in or out yet.
    fn hear_word(
        &mut self,
        teller: MemberKey,
        (at, what): (Frame, ObjectId),
        said: Option<Said>,
        (apart, goes_on): (bool, bool),
    ) -> Result<(), HearError> {
        if at.0 > self.frame.0.saturating_add(FAR_AHEAD) {
            return Err(HearError::Ahead);
        }
        // Told once more, it would count twice, and nothing would settle any more: it's in the hash over what is no longer kept.
        let from = Frame(at.0.saturating_sub(1));
        // Not what may still count: none of what this one told after that is in the hash yet.
        let is_kept = self.telling.settled_by.get(&teller).is_some_and(|f| at > *f);
        if at < self.telling.heard_from
            && !is_kept
            && let Err(e @ cells::ArriveError::TooOld { .. }) = self.may_begin_at(from)
        {
            if self.is_past(at) {
                return Ok(());
            }
            self.note_why(from, "another player told something too late");
            self.lose_rerun(from);
            return Err(HearError::Late(e));
        }
        let counts = self.both_count(&teller, at);
        let said = said.filter(|_| counts);
        let was = self.telling.says_of((at, what)).find(|(m, _)| **m == teller).map(|(_, said)| *said);
        // What counts is said once and for all with the last word that isn't apart.
        let by = self.telling.heard_apart.entry((at, what)).or_default();
        if apart && counts {
            by.insert(teller, said);
        } else {
            by.remove(&teller);
        }
        if by.is_empty() {
            self.telling.heard_apart.remove(&(at, what));
        }
        if !apart {
            let by = self.telling.heard.entry((at, what)).or_default();
            let was = match said {
                Some(s) => by.insert(teller, s),
                None => by.remove(&teller),
            };
            if by.is_empty() {
                self.telling.heard.remove(&(at, what));
            }
            if was != said {
                self.telling.passed_from(at);
            }
        }
        if was != said && said.is_some() && self.is_over(at) {
            let (words, first) = self.telling.late.entry(teller).or_insert((0, at));
            (*words, *first) = (*words + 1, at.min(*first));
        }
        if goes_on {
            return Ok(());
        }
        self.take_heard(at, what)
    }

    /// Whether this machine's player and `who` both count at `at`, as far as the world knows.
    fn both_count(&self, who: &MemberKey, at: Frame) -> bool {
        let ends = self.cells.arrivals.ends();
        ends.counts(who, at) && self.telling.me.is_none_or(|me| ends.counts(&me, at))
    }

    /// Other frames than before are now those at which somebody doesn't count. What was heard from them of such a frame didn't
    /// happen, and what came in by it goes out again: nobody can tell any more how it came about.
    fn forget_what_doesnt_count(&mut self) {
        if !std::mem::take(&mut self.telling.recount) {
            return;
        }
        let heard = self.telling.heard.iter().flat_map(|((at, what), by)| by.keys().map(move |m| (*m, *at, *what)));
        let apart = self.telling.heard_apart.iter();
        let apart = apart.flat_map(|((at, what), by)| by.keys().map(move |m| (*m, *at, *what)));
        let gone: BTreeSet<_> = heard.chain(apart).filter(|(m, at, _)| !self.both_count(m, *at)).collect();
        for (teller, at, what) in gone {
            // What another told of it may go in in its place, and may not.
            let _ = self.hear(teller, at, what, None);
        }
        // Whom somebody spoke for in their game of before they may not have any more.
        let Some(me) = self.telling.me else { return };
        let ends = self.cells.arrivals.ends();
        for who in self.cells.arrivals.7.speakers() {
            self.cells.arrivals.7.forget(&who, ends.since(&me, &who, self.frame));
        }
    }

    /// A state that was asked for. One that nobody told is passed over.
    pub fn hear_state(&mut self, s: State) -> Result<(), HearError> {
        let (hash, key) = (state_hash(&s.bytes), (s.at, s.what));
        let counts = self.telling.heard.get(&key).is_some_and(|by| by.values().any(|said| said.hash == hash));
        if !counts && !self.telling.says_of(key).any(|(_, said)| said.hash == hash) {
            return Ok(());
        }
        // It counts as got from now on.
        if self.telling.states.insert(hash, (s.at, s.bytes)).is_none() && counts {
            self.telling.passed_from(s.at);
        }
        self.take_heard(s.at, s.what)
    }

    /// The states that were told and aren't here, each with who has it. Not those too large to be sent, nor, of answers to what is guessed here, those that there is a newer one of on the same thing: with each of them all
    /// since then would be stepped again ([`crate::drive`], the order in which they go).
    pub fn wanted(&self) -> Vec<(Hash, Vec<MemberKey>)> {
        let mut out: BTreeMap<Hash, Vec<MemberKey>> = BTreeMap::new();
        let apart = || {
            let all =
                self.telling.heard_apart.iter().flat_map(|(of, by)| by.iter().map(move |(m, said)| (of, m, said)));
            all.filter_map(|(of, m, said)| Some((of, m, said.as_ref()?)))
        };
        // By frame, so the last one stays.
        let newest: BTreeMap<ObjectId, Frame> = apart().map(|((at, what), ..)| (*what, *at)).collect();
        let apart = apart().filter(|((at, what), ..)| newest.get(what) == Some(at)).map(|(_, m, said)| (m, said));
        for (m, said) in self.telling.heard.values().flatten().chain(apart) {
            if !said.large && !self.telling.states.contains_key(&said.hash) {
                out.entry(said.hash).or_default().push(*m);
            }
        }
        out.into_iter().collect()
    }

    /// The states this machine told, for somebody who asks for them.
    pub fn states_told(&self, hashes: &[Hash]) -> Vec<State> {
        let told = self.telling.tells.values().flatten().filter(|t| hashes.contains(&t.hash));
        let told = told.map(|t| ((t.at, t.what, t.hash), &t.state));
        // What counts still though it is otherwise by now.
        let old = self.telling.given.iter().flat_map(|((at, what), to)| to.values().map(move |g| (*at, *what, g)));
        let old = old.filter(|(.., g)| g.apart).filter_map(|(at, what, g)| Some((at, what, g.counts.as_ref()?)));
        let old = old
            .filter(|(.., w)| hashes.contains(&w.said.hash))
            .map(|(at, what, w)| ((at, what, w.said.hash), &w.state));
        let all: BTreeMap<(Frame, ObjectId, Hash), &Arc<[u8]>> = told.chain(old).collect();
        all.into_iter().map(|((at, what, _), bytes)| State { at, what, bytes: Arc::clone(bytes) }).collect()
    }

    /// The running hash over all that `who` was told by this machine up to the start of `up_to`, a frame whose state is still
    /// kept. If one of the two was gone for a while, since they came back.
    pub fn told_sum(&self, who: &MemberKey, up_to: Frame) -> Short {
        self.telling.told_sum(who, up_to, &self.cells.arrivals.ends())
    }

    /// The running hash over all that this machine was told by `from` up to the start of `up_to`, as [`Self::told_sum`].
    pub fn got_sum(&self, from: &MemberKey, up_to: Frame) -> Short {
        self.telling.got_sum(from, up_to, &self.cells.arrivals.ends())
    }

    /// What this machine and `q` both work out at the start of `at` though it lies in no cell where both are present: the
    /// groups that both need, with the fixed things near them, in id order. `q` gets the same list for this machine's player if
    /// both have what they need: it follows from the state at `at` alone. `None` for a frame without one: no multiple of
    /// `every`, no longer kept, or yet to be stepped.
    ///
    /// It costs what changed since it was last asked for; all that is here once one of the two has signed another place.
    pub fn both(&self, q: &MemberKey, at: Frame) -> Option<Vec<ObjectId>> {
        let t = &self.telling;
        let (me, near) = (t.me?, t.near.get(&at).filter(|_| t.whole(at))?);
        let has = |m: &MemberKey| Some((near.present.range(m)?.clone(), near.present.links(m).collect::<Vec<_>>()));
        let (Some(mine), Some(theirs)) = (has(&me), has(q)) else { return Some(Vec::new()) };
        let ranges = Some([mine, theirs]);
        let mut pairs = t.pairs.lock().unwrap_or_else(|e| e.into_inner());
        let pair = pairs.entry(*q).or_default();
        if pair.ranges != ranges {
            *pair = Pair { ranges, ..Pair::default() };
        }
        let (mut was, mut is) = (BTreeSet::new(), BTreeMap::new());
        pair.of.diff(&near.of, |_, a, b| {
            was.extend(a.map(|t| t.ids[0]));
            is.extend(b.map(|t| (t.ids[0], Arc::clone(t))));
        });
        for x in was.into_iter().filter_map(|w| pair.sets.remove(&w)).flatten() {
            if let Entry::Occupied(mut n) = pair.count.entry(x) {
                *n.get_mut() -= 1;
                if *n.get() == 0 {
                    n.remove();
                }
            }
        }
        // By who is there, as each signed it. Whoever is only linked to a place has that place and no more: what lies beside it is a copy at first, which they leave out and the other one names. Once it is
        // none any more nothing else at that frame has changed, so nobody stated it anew, and nothing settled past it, though both had all of it alike.
        let by = &InRange(Signed { now: &near.present, roll: &t.roll, since: None });
        let (Some(a), Some(b)) = (t.roll.place(&me), t.roll.place(q)) else { return Some(Vec::new()) };
        for (least, t) in is {
            // Not what lies where nobody is: whoever hasn't loaded that yet doesn't say so, and no frame would settle until then.
            let needed = t.bunch.near(by);
            if !(needed.has(a) && needed.has(b)) {
                continue;
            }
            let shared = |x: &ObjectId| {
                near.places.cell(*x).is_some_and(|c| near.present.has(&me, &c) && near.present.has(q, &c))
            };
            let ids: Vec<ObjectId> = t.ids.iter().chain(&t.fixed).copied().filter(|x| !shared(x)).collect();
            ids.iter().for_each(|x| *pair.count.entry(*x).or_default() += 1);
            pair.sets.insert(least, ids);
        }
        pair.of = near.of.clone();
        // What somebody has only as a copy they don't work out, wherever it lies here. Whoever has it knows better who does, and else the two would never fit.
        Some(pair.count.keys().copied().filter(|x| !near.copies.contains_key(x)).collect())
    }

    /// What somebody with this range, who is linked to these cells besides, needs at the start of `f` beside what lies in them: the groups that come near it and the fixed
    /// things near them. For whoever gives them its cells ([`ReplicaImpl::cells_for`]); what comes near later they are told, as
    /// long as the world has their range at `f`. `None` for a frame that isn't kept. It costs all that can move here.
    pub fn needed_beside(&self, range: &Range, links: &[CellKey], f: Frame) -> Option<Vec<ObjectId>> {
        let near = self.telling.near.get(&f)?;
        let has = |x: &ObjectId| near.places.cell(*x).is_some_and(|c| range.holds(&c) || links.contains(&c));
        let sets = near.of.iter().filter(|(x, t)| t.ids[0] == **x && t.bunch.needed_in(range, links));
        Some(sets.flat_map(|(_, t)| t.ids.iter().chain(&t.fixed).copied()).filter(|x| !has(x)).collect())
    }

    /// Who needs `x` at the start of `f`, by the signed presences, whether it moves or lies still, this machine's player among
    /// them. Not only whoever has yet to be told. `None` for a frame that isn't kept, or a thing that isn't here.
    pub fn who_needs(&self, f: Frame, x: ObjectId) -> Option<Vec<MemberKey>> {
        let roll = &self.telling.roll;
        let who = self.telling.near.get(&f)?.needs(x, roll, None)?;
        Some(who.places().filter_map(|p| roll.key(p)).collect())
    }

    /// `who`, who had been apart, is heard again since `from`. What the two told each other meanwhile reached neither, so it counts from
    /// there on, or from the frame that `who` names if that is later. All of it from there on is kept until [`Self::is_together`].
    /// Nothing changes if they have been put together for that already, which is said again and again until they're waited for once more: what they tell each other may
    /// count from a later frame by now ([`Tells::begin_anew`]).
    pub fn is_heard_again(&mut self, who: MemberKey, from: Frame) {
        let heard = self.telling.apart_from.entry(who).or_insert((from, false));
        if heard.1 && from <= heard.0 {
            return;
        }
        *heard = (from, false);
        self.telling.count_since(who, from, false);
        // They had been away after all: what they named was that.
        if let Some(a) = self.telling.anew.get_mut(&who).filter(|a| a.lost) {
            (a.together, a.lost) = (false, false);
        }
    }

    /// From which frame on what somebody who had been away does goes in at once, while they aren't one with this side again. The others settle without them until then, so an action of theirs may come after
    /// its frame has settled: they send only what concerns this player, and learn only by and by what does. From before the oldest state it would count as lost, and this player would go over to the
    /// others' world, though nothing is wrong in theirs. It is so until all are one again ([`Self::together`]): whoever has much to work out finds out a minute late whom an action concerns
    /// (the small game: 40 s). No more than ten minutes back ([`HEARD_S`]), as the states from before a return. Whoever was heard again in an earlier time apart doesn't count.
    pub(super) fn heard_again_from(&self) -> Option<Frame> {
        let apart = self.apart?;
        let from = self.telling.apart_from.values().map(|(from, _)| *from).filter(|from| *from >= apart).min()?;
        let back = (HEARD_S * f64::from(self.rate.hz())).ceil() as u64;
        Some(from.max(Frame(self.frame.0.saturating_sub(back))))
    }

    /// This world and `who`'s are put together, and all from the frame on that was given then has been stepped again.
    pub fn is_together(&mut self, who: &MemberKey) {
        if let Some(heard) = self.telling.apart_from.get_mut(who) {
            heard.1 = true;
        }
        if let Some(a) = self.telling.anew.get_mut(who) {
            a.together = true;
        }
    }

    /// [`pe_seams::returning::Returns::puts_words_aside`]. (Case 45, `l45-1175b`, @provenance-eng, @engine-architect) A slow machine stepped its own world again from 8 to 27 s back for each word, over and over,
    /// while its return was worked out: that took 5 minutes instead of one, and what came of those words was thrown away with that world. What is told as of `r` or before counts at once: the return begins with it.
    ///
    /// While the joined world is stepped up to the present, each waits until that is about to be given its frame. All at once they had the game stand still for up to two seconds: 50 of them, 30 to 40 ms each
    /// (`l45-1195a`).
    pub(super) fn puts_words_aside(&mut self, r: Option<Frame>) {
        let r = r.or_else(|| self.leaves_out_now().map(|_| Frame(self.rerun_fed.0 + RERUN_FEED_AHEAD)));
        self.telling.aside.0 = r;
        // If nothing came of it, or it is in: some each time, the oldest first, so that what is stepped again from there takes the later ones along.
        let first = self.telling.aside.1.first().map(|(f, _)| Frame(f.0 + 2 * RERUN_FEED_AHEAD));
        let Some(until) = r.or(first) else { return };
        let still = self.telling.aside.1.split_off(&(until.next(), ObjectId::from_u128(0)));
        for (at, what) in std::mem::replace(&mut self.telling.aside.1, still) {
            // Whatever can't go in any more says so itself.
            let _ = self.take_heard(at, what);
        }
    }

    fn take_heard(&mut self, at: Frame, what: ObjectId) -> Result<(), HearError> {
        if at > self.frame {
            self.telling.ahead.insert((at, what));
            return Ok(());
        }
        if self.telling.aside.0.is_some_and(|r| at > r) {
            self.telling.aside.1.insert((at, what));
            return Ok(());
        }
        self.hear_who_speaks(at, what);
        self.telling.note_since(at, what);
        let t = &self.telling;
        let (mut now, mut bad, mut strange, mut unproven, mut waits) = (None, None, 0, 0, Vec::new());
        // A state that is to be worked out anew says nothing of what is so here: what was just taken back is still in it, and would count without ever going in again. Nor does it go in
        // at once: it may be right already, and each word that goes in has all since stepped again (@chunks-reviewer).
        let (mut otherwise, steps, mut anew_first) = (Vec::new(), self.steps_from(), false);
        // Whose word can't be taken, as far as it is known what they say.
        let mut over: Vec<(MemberKey, Hash)> = Vec::new();
        let there = t.there.get(&(at, what)).map(|(_, of)| of);
        // Whoever was apart is there without a break by the table, and yet lacks all that went on here, until the two worlds are put together. Not whoever only counts anew, as somebody who has
        // just come does with everybody.
        let parted = self.apart.is_some();
        let apart = |who: &MemberKey| parted && t.anew.get(who).is_some_and(|a| !a.together);
        let since = |who: &MemberKey| there.and_then(|of| *of.get(who)?).filter(|_| !apart(who));
        let mine = t.me.and_then(|me| Some((me, since(&me)?)));
        let mut all = in_order((at, what), t.says_of((at, what)), since).into_iter();
        let is_in = t.taken.contains_key(&(at, what));
        for (teller, said) in all.by_ref() {
            let Some((_, state)) = t.states.get(&said.hash) else {
                // (Case 12, 534) What is in stays until then. The next one's in its place would go out again a moment later, and each time everything since is stepped once more and told
                // otherwise. Not without end: whoever told it may have gone.
                let waits = t.awaited.get(&(at, what)).is_none_or(|(until, _)| self.frame < *until);
                if is_in && waits && !said.large && !self.cells.arrivals.4.is(teller) {
                    let until = Frame(self.frame.0 + COMES_WITHIN_S * u64::from(self.world.settings().rate.hz()));
                    self.telling.awaited.entry((at, what)).or_insert((until, false));
                    return Ok(());
                }
                continue;
            };
            // What went in is known to be sound.
            if t.taken.get(&(at, what)) == Some(&said.hash) {
                let kind = state.first().copied();
                let (hash, run, guess) = (said.hash, kind == Some(RUN), said.open && kind == Some(THINGS));
                self.pass_over(at, what, over, Some(hash));
                if run {
                    self.vouch_for_run(at, what, hash);
                }
                if guess {
                    self.vouch_for_guess(at, what, hash);
                }
                self.telling.awaited.remove(&(at, what));
                return Ok(());
            }
            over.push((*teller, said.hash));
            // What makes no sense keeps nobody else's word out.
            let (acts, things) = match &state[..] {
                [THINGS, things @ ..] => (None, things),
                [BEFORE, rest @ ..] => match read_before(rest) {
                    Some((acts, things)) => (Some(acts), things),
                    None => {
                        bad = Some(HearError::Another);
                        continue;
                    }
                },
                [RUN, run @ ..] => {
                    match self.read_run(teller, at, what, run) {
                        Ok(Some(mut run)) => {
                            run.vouched_for(self.run_is_vouched_for(at, what, said.hash));
                            now = Some((said.hash, Came::Run(run)));
                            break;
                        }
                        Ok(None) => strange += 1,
                        Err(e) => bad = Some(e),
                    }
                    continue;
                }
                [COUNTED, all @ ..] => {
                    match self.read_counted(teller, at, what, all) {
                        Ok(Some(all)) => {
                            now = Some((said.hash, Came::Counted(all)));
                            break;
                        }
                        Ok(None) => strange += 1,
                        Err(e) => bad = Some(e),
                    }
                    continue;
                }
                // Each one's word is their own, and it was taken above.
                [SPEAKS, ..] => {
                    if self.takes_word(what, state) {
                        over.pop();
                    }
                    continue;
                }
                _ => {
                    bad = Some(HearError::Kind);
                    continue;
                }
            };
            let mut a = match self.read_arrival(things) {
                Ok(a) => a,
                Err(e) => {
                    bad = Some(HearError::Bytes(e));
                    continue;
                }
            };
            let as_of = if acts.is_some() { Frame(at.0.saturating_sub(1)) } else { at };
            // A result has the name of one of its things, or that of the edit that did it all.
            let leap = self.telling.leaps.get(&(at, what)).and_then(|by| by.get(teller));
            let edit = leap.filter(|_| acts.is_none()).and_then(|leap| edit_of(leap, what));
            if a.at != as_of || !a.cells.is_empty() || !(acts.is_some() || edit.is_some() || a.ids.contains(&what)) {
                bad = Some(HearError::Another);
                continue;
            }
            if let Some(acts) = acts {
                // All that the edit takes, or what one of those had who have only a part of it.
                if name_of(&acts[0], None) != what && !a.ids.iter().any(|x| name_of(&acts[0], Some(*x)) == what) {
                    bad = Some(HearError::Another);
                    continue;
                }
                let sending = &self.telling.sending;
                // Going by a copy it is a guess here, however right that is: only what is told makes it none.
                let by_old = sending.said(as_of, &acts[0]).is_some_and(|s| s.by_old);
                if !by_old && self.is_so(at, what, said.hash, &a, Some(&acts)) {
                    if steps.is_none_or(|f| f >= as_of) {
                        over.pop();
                    } else {
                        anew_first = true;
                    }
                    continue;
                }
                let mut lacks: Vec<Lacks> = (acts.iter().filter(|act| !sending.stepped(as_of, act)))
                    .map(|act| Lacks { act: *act, teller: *teller, lacking: false })
                    .collect();
                // Who had it there tells it, and the edit names it. Told otherwise than before, the edit counts here already.
                let names = |s: &super::sending::Said| {
                    a.ids.iter().any(|x| {
                        let does = does(&s.payload, *x);
                        does.changes || does.copies
                    })
                };
                let mut judged = false;
                let named = match sending.said(as_of, &acts[0]) {
                    Some(says) => names(says),
                    None if self.telling.brought.contains_key(&(at, what)) => true,
                    None => {
                        // Just taken back, it counts until the next step. Or this machine has all that the edit takes for certain, and worked out itself what came of it.
                        if lacks.is_empty() {
                            judged = true;
                            lacks.push(Lacks { act: acts[0], teller: *teller, lacking: true });
                        }
                        true
                    }
                };
                if at == Frame(0) || !self.is_there(teller, &a) || !named {
                    strange += 1;
                    continue;
                }
                if !lacks.is_empty() {
                    // (Case 12, batch 514) Then nothing of it has to go in, and it counts as got, also when the state of that frame is no longer kept and nobody can compare the two: whoever tells
                    // it can't know who has it for certain. It would never count, and nothing between the two would settle any more. If theirs was otherwise, what came of it differs, and that
                    // shows where both of them are. Should it lack something after the next step all the same, the word goes in.
                    if judged {
                        over.pop();
                        if let Some(line) = self.had_it_otherwise((at, what), teller, said.hash, &a) {
                            otherwise.push(line);
                        }
                        // If that step can't be done again any more there is nothing to wait for: it isn't too late, since nothing is lacking.
                        if matches!(self.may_begin_at(as_of), Err(cells::ArriveError::TooOld { .. })) {
                            continue;
                        }
                    }
                    waits.extend(lacks);
                    continue;
                }
                if !self.vouches(teller, at) {
                    (strange, unproven) = (strange + 1, unproven + 1);
                    continue;
                }
                if said.open && self.has_certain(&a) {
                    continue;
                }
                (a.named, a.tellers) = (Some(what), who_says(t, (at, what), said.hash));
                now = Some((said.hash, Came::Before(Box::new(a))));
                break;
            }
            let step = Frame(at.0.saturating_sub(1));
            if let Some(act) = edit.filter(|act| !self.telling.sending.stepped(step, act)) {
                waits.push(Lacks { act, teller: *teller, lacking: false });
                continue;
            }
            // Without a verdict here it has to go in even if nothing differs: that is what answers it.
            let verdict = edit.is_none_or(|act| self.telling.sending.said(step, &act).is_none());
            let there = match edit {
                Some(_) => self.is_where_it_lands(teller, &a),
                None => self.is_there(teller, &a),
            };
            // It is so here already: nothing has to go in, and it counts as got.
            // What came in one leap by itself, was just taken back and is told once more is still in the state that is to be worked out anew. It goes in again: else it would count and be gone after
            // that (@chunks-reviewer).
            let goes_out = edit.is_none()
                && steps.is_some_and(|f| f < at)
                && !there
                && self.leapt(teller, (at, what), &a) == Leapt::Yes;
            if verdict && (edit.is_some() || !there) && !goes_out && self.is_so(at, what, said.hash, &a, None) {
                over.pop();
                continue;
            }
            if !there {
                match self.leapt(teller, (at, what), &a) {
                    Leapt::Yes => {}
                    Leapt::NoEntry(act) => {
                        waits.push(Lacks { act, teller: *teller, lacking: true });
                        continue;
                    }
                    no => {
                        strange += 1;
                        unproven += u64::from(no == Leapt::Unproven);
                        continue;
                    }
                }
            }
            // (Case 12, 534) This player counts in the order too. If they have all of it for certain and have been there longer, theirs stays, and nothing that comes after counts as lacking. Else
            // the one there longest would take the others' while they take theirs, and it would go round without end. If the first one's is the same as theirs, nothing has to go in either.
            // While that state is to be worked out anew neither can be said (@chunks-reviewer): then it is looked at once more after it.
            if there && edit.is_none() && !is_in && !said.open && self.is_all_certain(&a) {
                let earlier = mine.is_some_and(|(me, mine)| {
                    let theirs = since(teller).unwrap_or(Frame(u64::MAX));
                    mine.cmp(&theirs).then_with(|| by_lot((at, what), &me, teller)).is_lt()
                });
                if earlier || self.is_so(at, what, said.hash, &a, None) {
                    if steps.is_none_or(|f| f >= at) {
                        over.pop();
                    } else {
                        anew_first = true;
                    }
                    break;
                }
            }
            // Nor that of this player's own body, if they are alone where they are, though it is a guess here too ([`OwnBody::Of`]): they would go on from where somebody last saw them, and that would be told
            // as their own version (@chunks-reviewer).
            let own = || t.me.is_some_and(|me| a.ids.iter().any(|x| self.is_own_body(*x, at) == OwnBody::Of(me)));
            if said.open && edit.is_none() && own() {
                continue;
            }
            // A guess doesn't take the place of what is certain here. Once whoever told it knows it for certain, they tell it anew. But if it's
            // one only for a place they lack, they never do: what of it isn't here yet has to go in ([`ReplicaImpl::as_known_here`]).
            if said.open && edit.is_none() && self.has_certain(&a) && !self.brings_more(&a) {
                continue;
            }
            (a.named, a.tellers) = (Some(what), who_says(t, (at, what), said.hash));
            now = Some((said.hash, Came::Things(Box::new(a), edit)));
            break;
        }
        // What comes after one that is looked at once more hasn't been looked at.
        over.extend(all.filter(|_| anew_first && now.is_none()).map(|(m, said)| (*m, said.hash)));
        self.telling.counts.strange += strange;
        self.telling.counts.unproven += unproven;
        if anew_first && now.is_none() {
            self.telling.anew_first.insert((at, what));
        }
        for (hash, line) in otherwise {
            // Said once, and not without end if nobody asks for it.
            if self.telling.otherwise.0.insert((at, what, hash)) && self.telling.otherwise.1.len() < MOST_LINES {
                self.telling.otherwise.1.push(line);
            }
        }
        self.pass_over(at, what, over, now.as_ref().map(|(hash, _)| *hash));
        if !waits.is_empty() && now.is_none() {
            // No step so far back is done again, whatever comes: the entry may have been here and gone.
            let from = Frame(at.0.saturating_sub(1));
            if let Err(e @ cells::ArriveError::TooOld { .. }) = self.may_begin_at(from) {
                self.telling.uncaused.remove(&(at, what));
                return Err(self.came_too_late((at, what), from, e));
            }
            self.telling.uncaused.insert((at, what), waits);
        } else {
            self.telling.uncaused.remove(&(at, what));
        }
        if now.is_none() && self.telling.says_of((at, what)).next().is_some() {
            // On its way, or nothing to be had of it.
            return bad.map_or(Ok(()), Err);
        }
        if self.telling.from_afar.remove(&(at, what)) {
            // It is in as of its frame, and what is told of a later one, or in the next round, takes its place.
            self.telling.taken.remove(&(at, what));
        }
        if self.telling.taken.contains_key(&(at, what)) {
            // What is told as it was before went in one frame earlier.
            let before = self.telling.brought.contains_key(&(at, what));
            let of = Frame(at.0.saturating_sub(u64::from(before)));
            // The state kept for that frame has it, so the one before has to be there still.
            let from = Frame(of.0.saturating_sub(1));
            if let Err(e) = self.may_begin_at(from) {
                return Err(self.came_too_late((at, what), from, e));
            }
            self.telling.taken.remove(&(at, what));
            if !self.take_back_run(at, what) && !self.take_back_counted(at, what) {
                self.take_back(of, what);
                self.is_unclear_again(at, what);
            }
        }
        if !matches!(now, Some((_, Came::Before(_)))) {
            self.telling.brought.remove(&(at, what));
        }
        if self.telling.answered.remove(&(at, what)).is_some() {
            self.telling.brought.remove(&(at.next(), what));
        }
        self.telling.awaited.remove(&(at, what));
        if let Some((hash, came)) = now {
            if let Came::Things(a, None) = &came
                && self.lies_far(a)
            {
                self.goes_in_from_afar(at, what, a);
                self.telling.taken.insert((at, what), hash);
                self.telling.from_afar.insert((at, what));
                return Ok(());
            }
            let put = match came {
                Came::Things(a, None) => self.arrive(*a),
                Came::Things(a, Some(edit)) => self.answer((at, what), edit, *a),
                Came::Before(a) => {
                    let (as_of, ids) = (a.at, a.ids.clone());
                    self.arrive(*a).map(|()| self.note_brought((at, what), as_of, ids))
                }
                Came::Run(run) => self.put_in_run(at, what, run),
                Came::Counted(all) => self.put_in_counted(at, what, all),
            };
            if let Err(e) = put {
                return Err(self.came_too_late((at, what), Frame(at.0.saturating_sub(1)), e));
            }
            self.telling.taken.insert((at, what), hash);
        }
        Ok(())
    }

    /// Whether nothing of `a` that can move is near this machine's player, neither where it was here nor where it is now, on a machine that has the whole domain. Then
    /// nothing that runs here has to do with it, and it goes in as what others say of their places does.
    fn lies_far(&self, a: &Arrival) -> bool {
        let Some(w) = self.world.part_world().filter(|w| w.holds_all().is_some()) else { return false };
        let t = &self.telling;
        let Some((me, near)) = t.me.zip(t.near.last_key_value().map(|(_, n)| n)) else { return false };
        let (Some(place), Some(range)) = (t.roll.place(&me), near.present.range(&me)) else { return false };
        let places = a.world.places();
        but_for_what_it_hangs_on(a, w).all(|&x| {
            let was = near.works_out(x, &t.roll).is_some_and(|who| who.has(place)) || w.open().things.contains_key(&x);
            let Some(c) = places.cell(x).or_else(|| a.world.went_from(x)) else { return false };
            let far = STRIP + cell_size(c.level).unwrap_or(0.0) / 32.0;
            let at = places.home(x).and_then(|h| places.thing(h.thing?)?.at).map(|t| t.pos);
            let corner = |by: f64| at?.checked_add(Offset([by; 3])).ok();
            let is = near.present.has(&me, &c)
                || corner(-far).zip(corner(far)).is_some_and(|(lo, hi)| range.in_box(c.level, lo, hi));
            !was && !is
        })
    }

    /// What others told of `at`, far from this machine's player, goes in at the frame that is stepped next ([`super::far`]). If it can't, the next round of whoever is
    /// there brings it.
    fn goes_in_from_afar(&mut self, at: Frame, what: ObjectId, a: &Arrival) {
        let Some(&from) = a.tellers.first() else { return };
        // As with what comes near ([`Self::arrive`]).
        if self.is_known_by_return(a) {
            return;
        }
        let Some(bytes) = a.to_bytes() else { return };
        let also: Vec<ObjectId> = a.ids.iter().copied().collect();
        let answer = pe_seams::far::Answer { from, at, since: None, places: Vec::new(), also, bytes };
        if self.take_far(&answer).is_err() {
            self.telling.counts.lost += 1;
            if let Some(w) = self.world.part_world_mut() {
                w.want_newest_of([what], at);
            }
        }
    }

    /// Whether something of `a` that can move is here at that frame and no guess.
    fn has_certain(&self, a: &Arrival) -> bool {
        let then = self.ring.at_or_before(a.at).and_then(|(_, k)| W::saved_world(&k.world));
        let certain = |w: &World| {
            let moving = a.image.objects().filter(|x| !a.image.has_static(*x));
            moving.into_iter().any(|x| w.store().exists(x) && !w.open().things.contains_key(&x) && !w.is_old_thing(x))
        };
        then.or_else(|| self.world.pe_world()).is_some_and(certain)
    }

    /// Whether `x` was part of the body of a player who was alone at `at`.
    fn is_own_body(&self, x: ObjectId, at: Frame) -> OwnBody {
        let Some(w) = self.world.part_world() else { return OwnBody::No };
        let now = w.on_whose_body(x);
        // A body or a hand is its player's for good, and by its id everybody knows that it is one, though it may not be here just now. Whether something else hangs on one may have changed since, and not
        // everybody may know that yet.
        let who = match x.of_player() {
            Some(_) => now.ok_or(OwnBody::Unknown),
            None => {
                let then = self.ring.get(at).and_then(|k| W::saved_world(&k.world)).map(|w| w.on_whose_body(x));
                if now == then.unwrap_or(None) { now.ok_or(OwnBody::No) } else { Err(OwnBody::Unknown) }
            }
        };
        let who = match who {
            Ok(who) => who,
            Err(is) => return is,
        };
        // Of somebody whose part had ended by then nobody will ever know where they were, for they were nowhere. All know of that end alike, and nothing of theirs is waited for any more: it goes by the rules for all
        // things. As something this machine can't tell it stayed a guess for good, and as nobody had it for certain, they couldn't come back either (batch 1216).
        if !self.cells.arrivals.ends().counts(&who, at) {
            return OwnBody::Among(who);
        }
        // Nothing is known of who was where between somebody's coming or going and the next step. Whoever knows it goes by it meanwhile, so this machine doesn't draw by lot (@chunks-reviewer).
        let Some(near) = self.telling.near_now() else { return OwnBody::Unknown };
        match near.stays.company(&who, at, self.frame) {
            Company::Unknown => OwnBody::Unknown,
            Company::Nobody => OwnBody::Of(who),
            // Whoever was nowhere wasn't in their body either, though they may count again: until they have arrived it is like any other thing, or it would stay a guess for as long (@world-model).
            Company::Somebody | Company::Nowhere => OwnBody::Among(who),
        }
    }

    /// Whether all of `a` that can move is here at that frame and no guess. The state that is kept may be some frames older: what became a guess between the two shows in the world as it is
    /// now, where each mark has the frame since when (@chunks-reviewer).
    fn is_all_certain(&self, a: &Arrival) -> bool {
        let moving: Vec<ObjectId> = a.image.objects().filter(|x| !a.image.has_static(*x)).collect();
        let now = self.world.pe_world();
        let since = |x: &ObjectId| now.and_then(|w| w.open().things.get(x).copied());
        let then = self.ring.at_or_before(a.at).and_then(|(_, k)| W::saved_world(&k.world));
        let certain = |w: &World| {
            let is = |x: &ObjectId| w.store().exists(*x) && !w.open().things.contains_key(x) && !w.is_old_thing(*x);
            !moving.is_empty() && moving.iter().all(is)
        };
        then.or(now).is_some_and(certain) && !moving.iter().any(|x| since(x).is_some_and(|f| f <= a.at))
    }

    /// Whether it's a guess only for want of a place, and something of it that can move isn't here at that frame for certain.
    fn brings_more(&self, a: &Arrival) -> bool {
        let open = a.world.open();
        let then = self.ring.at_or_before(a.at).and_then(|(_, k)| W::saved_world(&k.world));
        let lacks = |w: &World| {
            let mut moving = a.image.objects().filter(|x| !a.image.has_static(*x));
            moving.any(|x| !w.store().exists(x) || w.open().things.contains_key(&x))
        };
        !open.away.is_empty()
            && open.away.len() == open.things.len()
            && then.or_else(|| self.world.pe_world()).is_some_and(lacks)
    }

    /// (@design-reviewer) This guess went in already. If only now somebody says the same who is where something of it lies, it may be certain here after all
    /// ([`Self::as_known_here`]): it is stepped again from there, as long as something of it still is a guess for want of a place.
    fn vouch_for_guess(&mut self, at: Frame, what: ObjectId, hash: Hash) {
        let Some(a) = self.cells.arrivals.named(at, what) else { return };
        let tellers = who_says(&self.telling, (at, what), hash);
        let is_guess = |w: &World| a.ids.iter().any(|x| w.open().away.contains(x));
        if tellers.iter().all(|m| a.tellers.contains(m)) || !self.world.part_world().is_some_and(is_guess) {
            return;
        }
        let Some(near) = self.telling.near(at) else { return };
        let places = a.world.places();
        let is = |of: &[MemberKey], c: &CellKey| of.iter().any(|m| near.present.has(m, c));
        let mut lies = a.world.open().away.iter().filter_map(|x| places.cell(*x));
        let new = lies.any(|c| is(&tellers, &c) && !is(&a.tellers, &c));
        // Too late to be stepped again it changes nothing.
        if new && self.may_begin_at(Frame(at.0.saturating_sub(1))).is_ok() && self.take_back(at, what) {
            let again = self.arrive(Arrival { tellers, ..Arrival::clone(&a) });
            debug_assert!(again.is_ok(), "{again:?}");
        }
    }

    /// What was told of `what` at `at`, or that it's no longer so, can't be stepped any more: this world is wrong from after `from` on, and
    /// nobody's word but the one that is in counts as got. Nothing is lacking of a frame before this machine's world began, nor of one
    /// that has settled in it: both had everything of it then. What is told of such a frame counts as got ([`Self::is_over`]).
    fn came_too_late(&mut self, (at, what): (Frame, ObjectId), from: Frame, e: cells::ArriveError) -> HearError {
        if matches!(e, cells::ArriveError::TooOld { .. }) {
            let said = self.telling.heard.get(&(at, what)).into_iter().flatten();
            let said: Vec<(MemberKey, Hash)> = said.map(|(m, s)| (*m, s.hash)).collect();
            let taken = self.telling.taken.get(&(at, what)).copied();
            self.pass_over(at, what, said, taken);
            if !self.is_past(at) {
                self.note_why(from, "what another player told came too late");
                self.lose_rerun(from);
            }
        }
        HearError::Late(e)
    }

    /// Whether nothing told of `at` can be lacking any more: it was before this machine's world began, or it has settled in it. Also if that has gone back since, as
    /// it does when somebody comes back who had been gone on without: the states for it don't come back with it (@browser-eng).
    fn is_past(&self, at: Frame) -> bool {
        [self.began_at, self.had_settled].into_iter().flatten().any(|f| at <= f)
    }

    /// Whether nothing can come of what is told of `at` here any more, and nothing is lacking for it either.
    fn is_over(&self, at: Frame) -> bool {
        let too_old = || self.may_begin_at(Frame(at.0.saturating_sub(1)));
        self.is_past(at) && matches!(too_old(), Err(cells::ArriveError::TooOld { .. }))
    }

    /// [`Telling::pass_over`]. Of a frame that is over every word counts as got, whatever it says. Else the hashes over what the two told each other would never be
    /// alike again, and nothing would ever settle. If they really have something that is lacking here, comparing the places shows it.
    fn pass_over(&mut self, at: Frame, what: ObjectId, mut over: Vec<(MemberKey, Hash)>, taken: Option<Hash>) {
        // Whoever says something else apart counts what they said before as told, so it counts as got.
        if let Some(apart) = self.telling.heard_apart.get(&(at, what)) {
            over.retain(|(m, _)| !apart.contains_key(m));
        }
        let counts = !over.is_empty() && self.is_over(at);
        self.telling.pass_over(at, what, if counts { Vec::new() } else { over }, taken);
    }

    /// Whether `who` has the place where something of `a` is, as somebody has to be who computed it: by the newest state kept here
    /// up to that frame, or by the present one, if they came in between.
    fn is_there(&self, who: &MemberKey, a: &Arrival) -> bool {
        let then = self.ring.at_or_before(a.at).and_then(|(_, k)| W::saved_world(&k.world));
        let places = a.world.places();
        let there = |w: &World| self.has_some(&w.presences(), who, a, &places);
        let near = self.telling.near(a.at).is_some_and(|n| self.has_some(&n.present, who, a, &places));
        near || then.is_some_and(there) || self.world.pe_world().is_some_and(there)
    }

    /// All that `edit` did goes in, told as `of`. The step of that edit is done again: it opens nothing any more.
    fn answer(&mut self, of: (Frame, ObjectId), edit: ActAt, a: Arrival) -> Result<(), cells::ArriveError> {
        let step = Frame(of.0.0.saturating_sub(1));
        self.may_begin_at(step)?;
        let (as_of, ids) = (a.at, a.ids.clone());
        self.arrive(a)?;
        // What it did elsewhere came along with what it did here.
        self.note_brought((of.0.next(), of.1), as_of, ids);
        self.telling.answered.insert(of, edit);
        self.begin_again_at(step);
        Ok(())
    }

    /// The edits without a verdict here of which somebody told all that they did, each with the frame that its step led to.
    pub fn answered(&self) -> Vec<(Frame, ActAt)> {
        self.telling.answered.iter().map(|((at, _), act)| (*at, *act)).collect()
    }

    /// Whether something of `a` is in a place that this machine's player has, and `who` has every such place too.
    fn is_where_it_lands(&self, who: &MemberKey, a: &Arrival) -> bool {
        let (Some(me), Some(near)) = (self.telling.me, self.telling.near(a.at)) else { return false };
        let places = a.world.places();
        let mut all = a.ids.iter().filter_map(|x| places.cell(*x)).filter(|c| near.present.has(&me, c)).peekable();
        all.peek().is_some() && all.all(|c| near.present.has(who, &c))
    }

    /// `ids` came in as of `as_of`, for the step that leads to `of`. What was here already stays.
    fn note_brought(&mut self, of: (Frame, ObjectId), as_of: Frame, ids: BTreeSet<ObjectId>) {
        let was = self.telling.brought.remove(&of).unwrap_or_default();
        let near = self.telling.near(as_of);
        let new = |x: &ObjectId| was.contains(x) || near.is_none_or(|n| n.places.home(*x).is_none());
        let new = ids.into_iter().filter(new).collect();
        self.telling.brought.insert(of, new);
    }

    /// Whether `who`'s word counts alone for what they could have made up. A guest may not make all that they could claim; for theirs
    /// there is no proof yet.
    pub(super) fn vouches(&self, who: &MemberKey, at: Frame) -> bool {
        let then = self.ring.at_or_before(at).and_then(|(_, k)| W::saved_world(&k.world));
        then.or_else(|| self.world.pe_world()).is_some_and(|w| w.permits(*who, pe_world::perm::OTHERS))
    }

    /// Whether this machine has it itself, in this very state. `acts`: as it was before the step, with these entries.
    fn is_so(&self, at: Frame, what: ObjectId, hash: Hash, a: &Arrival, acts: Option<&[ActAt]>) -> bool {
        if let Some(own) = self.telling.own.get(&at).and_then(|of| of.get(&what)) {
            return *own == hash;
        }
        // Something it was told is what it was told, and not its own.
        if self.telling.taken.contains_key(&(at, what)) || self.ring.get(a.at).is_none() {
            return false;
        }
        let mine = self.things_at(a.at, a.ids.iter().copied()).and_then(|m| m.to_bytes());
        mine.is_some_and(|b| {
            let bytes = acts.map_or_else(|| [&[THINGS], &b[..]].concat(), |acts| before_bytes(acts, &b));
            state_hash(&bytes) == hash
        })
    }

    /// The first step that is to be done again, now or beside the game.
    fn steps_from(&self) -> Option<Frame> {
        self.steps_again_from().into_iter().chain(self.late_low()).min()
    }

    /// (@engine-architect) `teller` had `a` otherwise before an edit than it was here, where this machine judged that edit itself: a line for the log, with its hash. `None` if it is the same or
    /// if that state isn't kept any more.
    fn had_it_otherwise(
        &self,
        (at, what): (Frame, ObjectId),
        teller: &MemberKey,
        hash: Hash,
        a: &Arrival,
    ) -> Option<(Hash, String)> {
        let mine = self.things_at(a.at, a.ids.iter().copied())?;
        let (theirs, here) = (a.world.places(), mine.world.places());
        let is = |places: &Places, x: &ObjectId| Some(places.thing(places.home(*x)?.thing?)?.at?.pos);
        let off = |x: &ObjectId| match (is(&theirs, x), is(&here, x)) {
            (Some(p), Some(q)) => p.dist2(&q).sqrt(),
            (None, None) => 0.0,
            _ => f64::INFINITY,
        };
        let far = a.ids.iter().map(|x| (off(x), *x)).max_by(|a, b| a.0.total_cmp(&b.0));
        let (far, x) = far?;
        let who: String = teller.0[..4].iter().map(|b| format!("{b:02x}")).collect();
        let line = format!(
            "player {who} had something otherwise before an edit that this machine judged itself (frame {}, {what:?}): {}",
            at.0,
            if far > 0.0 {
                format!("{x:?} was {far:.4} m from where it was here, the most of {} thing(s)", a.ids.len())
            } else {
                format!("{} thing(s) in the same places, but not the same in all else", a.ids.len())
            }
        );
        Some((hash, line))
    }

    /// Whether `who` may tell that `what` got to where it is at the start of `at` in one leap, though they aren't there: they had it
    /// where it was, this machine's player didn't, and the entry they name was stepped here and could have done it.
    ///
    /// - **It names** what leapt, or what that hung on or was copied from. Of these only what it deletes or copies may be missing
    ///   from what came along, and if it says where to, there it is.
    /// - **Its author could do that:** the thing is theirs, or they may change what isn't. Of what it deleted nobody can check any more who
    ///   made it. Whether they were in range only somebody who has the thing can say, so it isn't asked here: whoever tells it says so.
    ///
    /// What is left is that somebody who was alone there lies about the state it was in, as they may about anything there. Whoever
    /// loads that place can work it out again.
    fn leapt(&self, who: &MemberKey, (at, what): (Frame, ObjectId), a: &Arrival) -> Leapt {
        let t = &self.telling;
        let Some(leap) = t.leaps.get(&(at, what)).and_then(|by| by.get(who)) else { return Leapt::No };
        let then = self.ring.at_or_before(at).and_then(|(_, k)| W::saved_world(&k.world));
        let Some(world) = then.or_else(|| self.world.pe_world()) else { return Leapt::No };
        // As whoever tells it went by: those of that very frame.
        let now = t.near(at).map_or_else(|| world.presences(), |n| n.present.clone());
        let had = |m: &MemberKey| now.present(m, &leap.from).or_else(|| now.linked(m, &leap.from));
        // Whoever has that place only since a moment ago may not have loaded it yet, and whoever has no verdict lacked something else.
        let long = Frame(at.0.saturating_sub(t.loads_for));
        let said = |act: &ActAt| t.sending.said(Frame(at.0.checked_sub(1)?), act);
        let Some(me) = t.me.filter(|_| had(who).is_some()) else { return Leapt::No };
        let without = matches!(leap.cause, Cause::Act { at: act, .. } if said(&act).is_some_and(|s| !s.takes_out));
        if !without && had(&me).is_some_and(|f| f <= long) {
            return Leapt::No;
        }
        let Cause::Act { at: act, by } = leap.cause else { return Leapt::Unproven };
        let Some(entry) = said(&act) else { return Leapt::NoEntry(act) };
        let (places, came, whole) = (a.world.places(), a.world.store().exists(by), edit_of(leap, what).is_some());
        if !entry.takes_out {
            let does_to = does(&entry.payload, by);
            // Of an edit told whole, what it was to delete is still there if it was refused.
            if !(does_to.copies || does_to.deletes && (whole || !came) || does_to.changes && came) {
                return Leapt::No;
            }
            // Since then it can have moved for one step.
            let far = |x: ObjectId, to: Pos| {
                let is = places.thing(x).and_then(|t| t.at).map(|t| t.pos);
                is.is_none_or(|is| (is - to).0.iter().any(|d| d.abs() > STRIP / 2.0))
            };
            // An edit told whole may have done nothing here. What it changed that is here now has to be where it says, and its author's to
            // change. Whether they were in range isn't asked here either.
            let here = |x: &ObjectId| places.cell(*x).is_some_and(|c| now.has(&me, &c));
            let changed: Vec<ObjectId> = match whole {
                true => a.ids.iter().copied().filter(here).collect(),
                false => vec![by],
            };
            for x in changed.into_iter().filter(|x| a.world.store().exists(*x)) {
                let does_to = does(&entry.payload, x);
                if !does_to.changes {
                    continue;
                }
                let root = a.world.store().parent(x).is_none();
                if root && does_to.puts.is_some_and(|to| far(x, to)) {
                    return Leapt::No;
                }
                if a.world.store().node(x).creator != act.author && !world.permits(act.author, pe_world::perm::OTHERS) {
                    return Leapt::Unproven;
                }
            }
        } else if came {
            // It is said to be gone.
            return Leapt::No;
        }
        if world.permits(*who, pe_world::perm::OTHERS) { Leapt::Yes } else { Leapt::Unproven }
    }

    /// The entries that something heard waits for, each with who told it and the frame.
    fn no_entry_for(&self) -> Vec<(ActAt, Vec<MemberKey>, Frame)> {
        let mut out: BTreeMap<ActAt, (BTreeSet<MemberKey>, Frame)> = BTreeMap::new();
        for ((at, _), l) in self.telling.uncaused.iter().flat_map(|(of, all)| all.iter().map(move |l| (of, l))) {
            let one = out.entry(l.act).or_insert((BTreeSet::new(), *at));
            one.0.insert(l.teller);
            one.1 = one.1.max(*at);
        }
        out.into_iter().map(|(act, (who, at))| (act, who.into_iter().collect(), at)).collect()
    }

    /// Whether `who` has a place where something of `a` is. What that lies on comes with it, and that may be a floor which everybody has: it
    /// counts only where nothing else is told.
    fn has_some(&self, now: &Presences, who: &MemberKey, a: &Arrival, places: &Places) -> bool {
        let Some(range) = now.range(who) else { return false };
        let linked = |cells: Cells| now.links(who).any(|(c, _)| cells.has(&c));
        // Of what is gone there is only the cell it went from.
        let beside = |c: &CellKey| now.in_cell(c).next().is_none();
        if a.ids.iter().any(|&x| a.world.went_from(x).is_some_and(|c| now.has(who, &c) || beside(&c))) {
            return true;
        }
        but_for_floors(a).any(|&x| {
            let (Some(c), Some(t)) = (places.cell(x), places.home(x).and_then(|h| h.thing)) else { return false };
            // Nothing reaches farther than a 32nd of its cell.
            let far = STRIP + cell_size(c.level).unwrap_or(0.0) / 32.0;
            let at = places.thing(t).and_then(|t| t.at).map(|t| t.pos);
            let corner = |by: f64| at?.checked_add(Offset([by; 3])).ok();
            let near = |(lo, hi)| range.in_box(c.level, lo, hi) || Cells::around(c.level, lo, hi).is_some_and(linked);
            // Where nobody is, everybody was told of all that came there.
            now.has(who, &c) || beside(&c) || corner(-far).zip(corner(far)).is_some_and(near)
        })
    }

    /// Takes in what was heard of frames that have been stepped by now. To be called between steps. How much of it didn't go in.
    pub fn take_what_waited(&mut self) -> usize {
        self.forget_what_doesnt_count();
        let later = self.telling.ahead.split_off(&(Frame(self.frame.0 + 1), ObjectId::from_u128(0)));
        let mut due = std::mem::replace(&mut self.telling.ahead, later);
        // Whatever is to be stepped again begins at one frame, so all before that stand.
        let still = self.steps_from().map_or_else(BTreeSet::new, |from| {
            self.telling.anew_first.split_off(&(from.next(), ObjectId::from_u128(0)))
        });
        due.extend(std::mem::replace(&mut self.telling.anew_first, still));
        // What had to wait for an entry: is one of them here by now?
        let sending = &self.telling.sending;
        let here = |f: Frame, l: &Lacks| {
            let step = Frame(f.0.saturating_sub(1));
            if l.lacking { sending.said(step, &l.act).is_some() } else { sending.stepped(step, &l.act) }
        };
        let come = self.telling.uncaused.iter().filter(|((f, _), all)| all.iter().any(|l| here(*f, l)));
        due.extend(come.map(|(of, _)| *of));
        // What a state was waited for that didn't come: whoever is next in the order counts.
        let (now, silent) = (self.frame, self.cells.arrivals.4.now());
        let in_vain = |t: &Telling, of: (Frame, ObjectId)| t.says_of(of).any(|(who, _)| silent.is(who));
        let over = self.telling.awaited.iter().filter(|(_, (until, seen))| !seen && *until <= now).map(|(of, _)| *of);
        let gone = self.telling.awaited.iter().filter(|(of, (_, seen))| !seen && in_vain(&self.telling, **of));
        let over: BTreeSet<(Frame, ObjectId)> = over.chain(gone.map(|(of, _)| *of)).collect();
        for of in &over {
            self.telling.awaited.insert(*of, (now, true));
        }
        due.extend(over);
        let later = self.telling.own_anew.split_off(&(Frame(self.frame.0 + 1), ObjectId::from_u128(0)));
        let anew = std::mem::replace(&mut self.telling.own_anew, later);
        due.extend(anew.into_iter().filter(|of| self.telling.says_of(*of).next().is_some()));
        due.into_iter().filter(|(at, what)| self.take_heard(*at, *what).is_err()).count()
    }

    /// What others are to be told since the last call. Nothing while frames are being stepped again.
    pub fn take_tells(&mut self) -> Vec<TellNews> {
        if self.frame < self.reached {
            return Vec::new();
        }
        self.telling.news()
    }

    /// A corner of one of the physics' boxes, `by` metres farther out in every direction.
    fn corner(&self, c: [f32; 3], by: f64) -> Option<Pos> {
        self.origin.checked_add(Offset(c.map(|x| f64::from(x) + by))).ok()
    }

    /// What `x` can reach in the coming step; `None` for what is at rest.
    fn way(&self, x: ObjectId) -> Option<Bounds> {
        let b = self.physics.body_box(x).filter(|_| self.physics.is_awake(x) == Ok(true))?;
        let dt = 1.0 / f64::from(self.world.settings().rate.hz());
        let v = self.physics.velocity(x).ok()?.0.map(|v| (f64::from(v) * dt) as f32);
        let on = |c: [f32; 3]| std::array::from_fn(|i| c[i] + v[i]);
        Some(b.union(Bounds { lower: on(b.lower), upper: on(b.upper) }))
    }

    /// Whether every place that the box of `x` reaches into at the start of `f` is here.
    fn is_all_here(&self, f: Frame, x: ObjectId) -> bool {
        let (Some(world), Some(b)) = (self.world.part_world(), self.physics.body_box(x)) else { return true };
        self.corner(b.lower, 0.0)
            .zip(self.corner(b.upper, 0.0))
            .is_some_and(|(lo, hi)| self.has_place(world, f, lo, hi))
    }

    /// Finds the sets of `seeds` anew, and of all that was together with one of them or is now: `now.of` is without them until
    /// they are put in again. By the state alone, whatever `now.of` had.
    fn look(&self, now: &mut Near, seeds: impl IntoIterator<Item = ObjectId>) -> Result<Sets, PhysicsError> {
        let mut all: BTreeSet<ObjectId> = seeds.into_iter().collect();
        loop {
            let with = |x: &ObjectId| now.of.get(x).map_or(&[][..], |t| &t.ids[..]).iter().copied();
            let more: Vec<ObjectId> = all.iter().flat_map(with).collect();
            all.extend(more);
            let sets = self.sets_around(&now.places, all.iter().copied())?;
            let more: Vec<ObjectId> = sets.of.keys().flat_map(with).filter(|x| !all.contains(x)).collect();
            // Something that came in was together with what nobody asked about.
            if more.iter().any(|x| !sets.of.contains_key(x)) {
                all.extend(more);
                continue;
            }
            for x in all.iter().chain(sets.of.keys()) {
                now.of.remove(x);
            }
            return Ok(sets);
        }
    }

    /// Something came into the state at the start of `f` ([`super::cells`]), or somebody counts there no more: it goes together with
    /// others there already.
    pub(super) fn look_again(&mut self, f: Frame) {
        let told = std::mem::take(&mut self.telling.just_told);
        let came = std::mem::take(&mut self.telling.just_came);
        let Some(mut now) = self.telling.near.get(&f).cloned() else { return };
        let Some(world) = self.world.pe_world() else { return };
        told.into_iter().for_each(|x| _ = now.right.insert(x, RightAt(f)));
        let before = now.clone();
        // Somebody's time may have ended with this frame.
        now.present = world.presences();
        let was = std::mem::replace(&mut now.places, world.places());
        let changed = now.places.differ(&was).1;
        let roll = self.telling.roll.clone();
        let Ok(sets) = self.look(&mut now, changed) else {
            self.telling.counts.lost += 1;
            return;
        };
        let me = self.telling.me.and_then(|me| roll.place(&me)).filter(|_| now.whole);
        let mut came_near: Vec<ObjectId> = Vec::new();
        for (ids, fixed) in sets.sets.into_iter().filter(|(ids, _)| !ids.is_empty()) {
            let bunch = self.bunch_of(&now.places, &ids, STRIP, 0.0);
            let (by, ran) = (&Signed { now: &now.present, roll: &roll, since: None }, self.that_run(&ids));
            let has = if ran.is_empty() { bunch.needed(by) } else { bunch.near(by) };
            let guess = self.as_guess(&ran, &self.copies_of(&ran));
            // What came lies against a copy that is too far from this machine's player by itself, and was before: it is near them only with that, and stays the copy it was. What ran into it
            // would be certain otherwise, wherever that thing really is by now. But what somebody said lies where it is, also if that is where it lay (@chunks-reviewer).
            if let Some(me) = me.filter(|me| bunch.near(by).has(*me)) {
                let alone = |x: ObjectId| self.bunch_of(&now.places, &[x].into(), STRIP, 0.0).near(by).has(me);
                let was = |x: &ObjectId| before.of.get(x).is_some_and(|t| t.bunch.near(by).has(me));
                let copies = self.copies_of(&ids).into_iter();
                came_near.extend(copies.filter(|x| !came.contains(x) && !was(x) && !alone(*x)));
            }
            now.put(f, ids, fixed, bunch, [has, Players::NONE], [ran, guess]);
        }
        if let Some(w) = self.world.part_world_mut().filter(|w| w.holds_all().is_some()) {
            w.come_near(came_near, f);
        }
        now.copies = self.world.part_world().map(|w| w.near_and_told().0).unwrap_or_default();
        self.telling.near.insert(f, now);
    }

    /// Those of `ids` that time runs for, by the last step.
    fn that_run<'a>(&self, ids: impl IntoIterator<Item = &'a ObjectId>) -> Vec<ObjectId> {
        let runs = |x: &&ObjectId| self.physics.is_awake(**x) == Ok(true) && !self.telling.stopped.contains(*x);
        ids.into_iter().filter(runs).copied().collect()
    }

    /// Those of `ran` that did so though they are old: nobody can say how they are, or something pushed a mere copy. That says nothing of how right they are.
    fn as_guess(&self, ran: &[ObjectId], copies: &[ObjectId]) -> Vec<ObjectId> {
        let Some(w) = self.world.part_world() else { return Vec::new() };
        ran.iter().copied().filter(|x| copies.binary_search(x).is_ok() || w.runs_as_guess(*x)).collect()
    }

    /// Those of `ids`, which are in order, that are here only as a copy. None where places can be missing.
    fn copies_of<'a>(&self, ids: impl IntoIterator<Item = &'a ObjectId>) -> Vec<ObjectId> {
        let world = self.world.part_world().filter(|w| w.holds_all().is_some());
        world.map_or_else(Vec::new, |w| ids.into_iter().copied().filter(|x| w.is_copy(*x)).collect())
    }

    /// What goes together with `seeds`.
    fn sets_around(&self, places: &Places, seeds: impl IntoIterator<Item = ObjectId>) -> Result<Sets, PhysicsError> {
        let mut out = Sets::default();
        for seed in seeds {
            // What can't move joins nothing.
            if out.of.contains_key(&seed) || !self.physics.has_body(seed) || self.physics.body_box(seed).is_none() {
                continue;
            }
            let k = out.sets.len();
            out.sets.push(Default::default());
            let mut todo = vec![seed];
            while let Some(x) = todo.pop() {
                match out.of.get(&x).copied() {
                    Some(j) if j == k => continue,
                    // One found before reaches here from this side.
                    Some(j) => {
                        let (ids, fixed) = std::mem::take(&mut out.sets[j]);
                        out.of.extend(ids.iter().map(|&i| (i, k)));
                        out.sets[k].0.extend(ids);
                        out.sets[k].1.extend(fixed);
                        continue;
                    }
                    None => {}
                }
                let (group, leans) = self.physics.group_of(&[x], false)?;
                out.sets[k].1.extend(leans);
                for g in group {
                    match out.of.entry(g) {
                        Entry::Occupied(e) if *e.get() == k => continue,
                        Entry::Occupied(_) => {
                            todo.push(g);
                            continue;
                        }
                        Entry::Vacant(e) => e.insert(k),
                    };
                    out.sets[k].0.insert(g);
                    if let Some(way) = self.way(g) {
                        todo.extend(self.physics.reaching(&way));
                        out.sets[k].1.extend(self.physics.fixed_reaching(&way));
                    }
                    // Its place is kept from what it hangs below.
                    todo.extend(places.hangs_below(g).filter(|&o| self.physics.has_body(o)));
                }
            }
        }
        Ok(out)
    }

    /// `ids` as a bunch, those in reach of `strip` metres around their boxes, and `cell` parts of their cells' width beyond.
    fn bunch_of(&self, places: &Places, ids: &BTreeSet<ObjectId>, strip: f64, cell: f64) -> Bunch {
        let mut out = Bunch::default();
        for &x in ids {
            let (Some(c), Some(b)) = (places.cell(x), self.physics.body_box(x)) else { continue };
            let by = strip + cell * cell_size(c.level).unwrap_or(0.0);
            if let (Some(lo), Some(hi)) = (self.corner(b.lower, -by), self.corner(b.upper, by)) {
                out.add(c, lo, hi);
            }
        }
        out
    }

    /// `x` by itself, as it was in `was`: nothing is known of what it was together with. So somebody may be told of it who had
    /// it, and nobody is left out who didn't.
    fn alone(&self, was: &Places, x: ObjectId) -> Option<Bunch> {
        let (cell, at) = (was.cell(x)?, was.thing(was.home(x)?.thing?)?.at?.pos);
        let half = self
            .physics
            .body_box(x)
            .map_or(0.0, |b| (0..3).map(|i| f64::from(b.upper[i] - b.lower[i])).fold(0.0, f64::max));
        let far = |by: f64| at.checked_add(Offset([by; 3])).ok();
        let mut out = Bunch::default();
        out.add(cell, far(-half - STRIP)?, far(half + STRIP)?);
        Some(out)
    }

    /// For each thing that one of the step's actions changed or made, who has all that the action takes: only they can work out
    /// what it did. Those that whoever needs them can judge are left out. `since`: only the places that somebody has had for that long
    /// count.
    fn who_can_judge(
        &self,
        was: &Near,
        now: &Places,
        acts: &[Act],
        since: Option<Frame>,
    ) -> BTreeMap<ObjectId, Players> {
        let mut out: BTreeMap<ObjectId, Players> = BTreeMap::new();
        let by = Signed { now: &was.present, roll: &self.telling.roll, since };
        // What an edit takes is told by itself ([`Self::who_lacks_what_edits_take`]).
        for act in acts.iter().filter(|a| !a.is_judged_edit()) {
            if act.is_by_place() {
                let there = |x: &ObjectId| Some((*x, by.in_cell(&now.cell(*x)?)));
                out.extend(act.made.iter().filter_map(there));
                continue;
            }
            let takes: BTreeSet<ObjectId> = act.takes().collect();
            // One about a single thing and nothing else: whoever has that can judge it.
            if takes.len() < 2 {
                continue;
            }
            let have = |x: ObjectId| was.had(x, &self.telling.roll, since).unwrap_or(Players::ALL);
            let can = takes.iter().fold(Players::ALL, |all, &x| all & have(x));
            for x in act.changed() {
                let all = out.entry(x).or_insert(Players::ALL);
                *all = *all & can;
            }
        }
        out
    }

    /// The edits with a verdict here that somebody lacks something of where they act: who needs what it changed or has a cell it acts in, but
    /// not all that it takes, and who had all of that and tells it. By where it really acted, and by the cells that its author named: who
    /// names too few leaves nobody out.
    ///
    /// Whoever came to a place a moment ago counts as lacking it where an edit takes more than one thing, makes something, or takes it
    /// to another cell. An edit of a single thing that stays is one of those that they ask for with their places.
    fn who_lacks_what_edits_take(&self, was: &Near, now: &Near, acts: &[Act], long: &Signed) -> BTreeMap<ActAt, Afar> {
        let (roll, mut out) = (long.roll, BTreeMap::new());
        for act in acts.iter().filter(|a| a.is_judged_edit()) {
            let takes: BTreeSet<ObjectId> = act.takes().collect();
            if takes.is_empty() {
                continue;
            }
            let had = |since| {
                let have = |x: &ObjectId| was.had(*x, roll, since).unwrap_or(Players::ALL);
                takes.iter().fold(Players::ALL, |all, x| all & have(x))
            };
            let by = &Signed { since: None, ..*long };
            let mut there = act.cells.iter().fold(Players::NONE, |all, c| all | by.in_cell(c));
            for x in act.changed() {
                there |= was.needs(x, roll, None).unwrap_or(Players::NONE);
                there |= now.needs(x, roll, None).unwrap_or(Players::NONE);
            }
            let goes = || act.changed().any(|x| was.places.cell(x) != now.places.cell(x));
            let (sure, any) = (had(long.since), had(None));
            let tell = if sure.is_empty() { any } else { sure };
            let lacking = there & !tell & !(if takes.len() > 1 || goes() { sure } else { any });
            // Something of it that lies somewhere; a mere group doesn't.
            let first = takes.iter().find_map(|x| Some((*x, was.places.cell(*x)?)));
            if let Some((by, from)) = first.filter(|_| !lacking.is_empty() && !tell.is_empty()) {
                // The result, if that is what is told, is of all it is about that there still is.
                let all = takes.iter().copied().chain(act.changed());
                let ids = all.filter(|x| now.places.home(*x).is_some()).collect();
                let leap = Leap { from, cause: Cause::Act { at: act.at(), by } };
                out.insert(act.at(), Afar { ids, lacking, tell, leap, part: None });
            }
        }
        out
    }

    /// (Every player holds the whole domain; piece 12) The edits with a verdict here that take something from where only some are and something from where only
    /// others are: nobody has had all of it, and each of them went by a copy of the rest. So each tells what they had, as it was before the step, to those who
    /// need what came of it and hadn't. With all of it in, the edit is no guess any more, for any of them.
    fn who_had_parts_of_what_edits_take(&self, was: &Near, now: &Near, acts: &[Act], long: &Signed) -> Vec<Afar> {
        let (roll, mut out) = (long.roll, Vec::new());
        if self.world.part_world().is_none_or(|w| w.holds_all().is_none()) {
            return out;
        }
        let by = &Signed { since: None, ..*long };
        for act in acts.iter().filter(|a| a.is_judged_edit()) {
            let had = |x: ObjectId| {
                let of = |since| was.had(x, roll, since).unwrap_or(Players::ALL);
                let (sure, any) = (of(long.since), of(None));
                if sure.is_empty() { any } else { sure }
            };
            let each: Vec<(ObjectId, Players)> =
                act.takes().collect::<BTreeSet<_>>().into_iter().map(|x| (x, had(x))).collect();
            if !each.iter().fold(Players::ALL, |all, (_, had)| all & *had).is_empty() {
                continue;
            }
            let mut there = act.cells.iter().fold(Players::NONE, |all, c| all | by.in_cell(c));
            for x in act.changed() {
                there |= was.needs(x, roll, None).unwrap_or(Players::NONE);
                there |= now.needs(x, roll, None).unwrap_or(Players::NONE);
            }
            // Those that the same players had go together.
            let mut parts: Vec<(Players, BTreeSet<ObjectId>)> = Vec::new();
            for (x, had) in each.into_iter().filter(|(_, had)| !had.is_empty()) {
                match parts.iter_mut().find(|(who, _)| *who == had) {
                    Some((_, ids)) => _ = ids.insert(x),
                    None => parts.push((had, [x].into())),
                }
            }
            for (tell, ids) in parts {
                let lacking = there & !tell;
                let first = ids.iter().find_map(|x| Some((*x, was.places.cell(*x)?)));
                if let Some((x, from)) = first.filter(|_| !lacking.is_empty()) {
                    let (part, leap) = (ids.first().copied(), Leap { from, cause: Cause::Act { at: act.at(), by: x } });
                    out.push(Afar { ids, lacking, tell, leap, part });
                }
            }
        }
        out
    }

    /// Who had what is now in another cell, or a part of something else, though no body of its own took it there: a fixed thing that
    /// was moved, a part that is by itself now, or one of something else. By the thing that it is or belongs to now: only
    /// whoever had all of that can work out how it is. It costs what differs.
    fn who_had(
        &self,
        was: &Near,
        now: &Near,
        [homes, things]: [&[ObjectId]; 2],
        long: &Signed,
    ) -> BTreeMap<ObjectId, Players> {
        let mut out: BTreeMap<ObjectId, Players> = BTreeMap::new();
        for x in homes.iter().chain(things) {
            // Where a body that moves came from, its group says.
            if was.of.contains_key(x) && now.places.home(*x).is_some_and(|h| h.thing == Some(*x)) {
                continue;
            }
            let of = |n: &Near| Some((n.places.home(*x)?.thing?, n.places.cell(*x)?));
            let (Some((before, from)), Some((thing, to))) = (of(was), of(now)) else { continue };
            if (before, from) == (thing, to) {
                continue;
            }
            let had = match was.of.get(&before) {
                Some(t) if !t.ran.is_empty() => Was::Ran(&t.bunch, now.still(t, long.roll)).had(long),
                Some(t) => Was::Kept(&t.bunch, now.still(t, long.roll)).had(long),
                None => Was::Fixed { cell: from, by: None }.had(long) | was.beside(*x, long),
            };
            let all = out.entry(thing).or_insert(Players::ALL);
            *all = *all & had;
        }
        out
    }

    /// After a step of the live history, `next` being the frame it led to: finds what goes together now, whom to tell of what,
    /// and what this machine needs no longer.
    pub(super) fn note_near(&mut self, next: Frame, acts: &[Act]) -> Vec<Due> {
        let Some(me) = self.telling.me else { return Vec::new() };
        let Some(world) = self.world.pe_world() else { return Vec::new() };
        // One look in a world without ranges.
        if !world.has_ranges() {
            return Vec::new();
        }
        let (present, places) = (world.presences(), world.places());
        if !self.telling.roll.take_in(&present) {
            self.telling.places_anew();
        }
        let roll = self.telling.roll.clone();
        let me = roll.place(&me);
        let was = next.0.checked_sub(1).and_then(|f| self.telling.near.get(&Frame(f)).cloned());
        let base = self.telling.base.take();
        let base = was.clone().or(base).unwrap_or_default();
        // What moved out of its box, what is new here or gone, and after a re-run whatever isn't where it was.
        let mut seeds: Vec<ObjectId> = self.physics.moved_boxes().into_iter().map(|(x, _)| x).collect();
        let mut loose = Arc::clone(&base.loose);
        if self.telling.whole(next) {
            let awake: BTreeSet<ObjectId> = self.physics.awake_objects().into_iter().collect();
            seeds.extend(loose.iter().chain(&awake));
            loose = Arc::new(awake);
        } else if !seeds.is_empty() {
            Arc::make_mut(&mut loose).extend(&seeds);
        }
        let known = |t: &ObjectId| was.is_some() && base.of.contains_key(t) && places.thing(*t).is_some();
        let since = Some(Frame(next.0.saturating_sub(self.telling.loads_for)));
        let judge = |since| was.as_ref().map_or_else(BTreeMap::new, |w| self.who_can_judge(w, &places, acts, since));
        // Who had it for sure, and whoever had its place at all ([`from_afar`]).
        let [mut lack, mut can] = [judge(since), judge(None)];
        let (homes, things) = places.differ(&base.places);
        seeds.extend(things.iter().filter(|t| !known(t) || was_put(&base, &places, **t)));
        // What stands now where nobody is, though it ran before: whoever isn't near it is told how.
        let alone = |x: &&ObjectId| places.cell(**x).is_some_and(|c| present.in_cell(&c).next().is_none());
        seeds.extend(self.telling.stopped.iter().filter(alone));
        // Where what is a guess only for a missing place has been is kept from its first frame as one, also of what stopped right then.
        if let Some(w) = self.world.part_world() {
            seeds.extend(w.open().away.iter().filter(|x| !base.kept.contains_key(x) && places.home(**x).is_some()));
        }
        let mut came = Arc::clone(&base.came);
        for (who, range) in present.ranges() {
            let same = || base.present.range(who) == Some(range) && base.present.links(who).eq(present.links(who));
            if let Some(p) = roll.place(who).filter(|_| !same()) {
                Arc::make_mut(&mut came).insert(p, next);
            }
        }
        let mut stays = Arc::clone(&base.stays);
        if was.is_none() || stays.is_new(&present) {
            let held = self.world.part_world().filter(|w| w.holds_all().is_some());
            let words = held.map(|w| {
                let me = self.telling.me;
                // Of whoever is gone, and of whom all have said what they have, nothing comes any more but that.
                let is_over = move |m: &MemberKey| {
                    w.left(m).is_some_and(|l| l.until.is_none() && l.known.is_some() && l.on.is_none())
                };
                move |m: &MemberKey| match me == Some(*m) || is_over(m) {
                    true => Frame(u64::MAX),
                    false => w.has_word_of(m).unwrap_or_default(),
                }
            });
            let words = words.as_ref().map(|w| w as &dyn Fn(&MemberKey) -> Frame);
            Arc::make_mut(&mut stays).follow_all(&present, next, words);
        }
        let (kept, runs, right) = (Arc::clone(&base.kept), base.runs.clone(), base.right.clone());
        let whole = self.world.part_world().is_some_and(|w| w.holds_all().is_some());
        // What is near only as a copy is known at the end of this.
        let copies = Arc::default();
        let mut now =
            Near { places, present, of: base.of.clone(), loose, came, kept, runs, stays, right, whole, copies };
        // What came along for this step alone: is it needed any longer?
        let of_step = (next, ObjectId::from_u128(0))..(next.next(), ObjectId::from_u128(0));
        let brought: BTreeSet<ObjectId> = self.telling.brought.range(of_step).flat_map(|(_, x)| x).copied().collect();
        seeds.extend(brought.iter().filter(|x| now.places.home(**x).is_some()));
        let mut not_by_acts = std::mem::take(&mut self.telling.scripted);
        // What changed by something that not everybody hears of who only keeps it.
        let by_acts = acts.iter().filter(|a| !a.is_for_all()).flat_map(Act::changed);
        let changed = not_by_acts.iter().copied().chain(by_acts);
        let changed: BTreeSet<ObjectId> =
            changed.flat_map(|x| [Some(x), now.places.home(x).and_then(|h| h.thing)]).flatten().collect();
        let is_kept = |x: &&ObjectId| base.of.get(x).is_some_and(|t| !t.keep.is_empty());
        seeds.extend(changed.iter().filter(is_kept).filter(|x| now.places.home(**x).is_some()));
        // Only a step for which that may be asked has a state from its start.
        let before = self.state_before(next);
        if let Some(w) = &before {
            not_by_acts.extend(w.claims().map(|(x, _)| x));
            not_by_acts.extend(self.world.claims().into_iter().map(|c| c.object));
        }
        let step = Stepped { acts, before: before.as_ref(), not_by_acts: &not_by_acts };
        let present = now.present.clone();
        let by = &Signed { now: &present, roll: &roll, since: None };
        // What just came into somebody's range they may not have yet.
        let long = &Signed { since, ..*by };
        for (all, by) in [(&mut lack, long), (&mut can, by)] {
            for (t, had) in was.iter().flat_map(|was| self.who_had(was, &now, [&homes, &things], by)) {
                let all = all.entry(t).or_insert(Players::ALL);
                *all = *all & had;
            }
        }
        seeds.extend(lack.keys());
        let Ok(sets) = self.look(&mut now, seeds) else {
            self.telling.counts.lost += 1;
            return Vec::new();
        };
        let keys = |p: Players| -> Vec<MemberKey> { p.places().filter_map(|p| roll.key(p)).collect() };
        let mine = me.map_or(Players::NONE, Players::one);
        let mut due: Vec<Due> = Vec::new();
        let mut all_afar: Vec<Afar> = Vec::new();
        let mut unwanted: Vec<ObjectId> = Vec::new();
        let mut came_near: Vec<ObjectId> = Vec::new();
        // What this machine's player only still keeps, and what they need.
        let (mut kept, mut wanted) = (BTreeSet::new(), BTreeSet::new());
        let placed = me.filter(|_| self.telling.me.is_some_and(|me| now.present.range(&me).is_some()));
        for (ids, fixed) in sets.sets.into_iter().filter(|(ids, _)| !ids.is_empty()) {
            self.telling.counts.looked += ids.len() as u64;
            let bunch = self.bunch_of(&now.places, &ids, STRIP, 0.0);
            let needed = bunch.needed(by);
            let (near, ran) = (bunch.near(by), self.that_run(&ids));
            // Asked once, for the two that go by it below.
            let copies = if near == Players::NONE && ran.is_empty() { Vec::new() } else { self.copies_of(&ids) };
            if let Some(me) = placed {
                let keeps = !near.has(me) && ids.iter().any(|&x| !self.is_all_here(next, x));
                if near.has(me) {
                    wanted.extend(&ids);
                    // By where they are here. Whether they really are there, whoever is there says.
                    // What runs here as a guess isn't waited for: it is a guess wherever it goes.
                    came_near.extend(&copies);
                } else if keeps {
                    kept.extend(&ids);
                }
                let away = self.world.part_world().map(|w| &w.open().away);
                let is_away = |x: &ObjectId| away.is_some_and(|away| away.contains(x));
                let been = ids.iter().copied().filter(|x| keeps || now.kept.contains_key(x) || is_away(x));
                let been: Vec<ObjectId> = been.collect();
                if !been.is_empty() {
                    let all = Arc::make_mut(&mut now.kept);
                    been.into_iter().for_each(|x| all.entry(x).or_default().join(&bunch));
                }
            }
            let mut keep = Players::NONE;
            if let Some(was) = &was {
                let alone: BTreeMap<ObjectId, Bunch> = (ids.iter().filter(|x| !was.of.contains_key(x)))
                    .filter_map(|&x| Some((x, self.alone(&was.places, x)?)))
                    .collect();
                // Of what changed it whoever only keeps it hears nothing. Whoever is near gets that too: once told of it, they have it, however short
                // a time they have been there. Else a pile that somebody rummages in would be told to them in every frame.
                let also = |x: &ObjectId, t: &Together| {
                    let still = now.still(t, &roll);
                    if changed.contains(x) { still & near } else { still }
                };
                let from = |x: &ObjectId| match (was.of.get(x), alone.get(x)) {
                    (Some(t), _) if t.ran.binary_search(x).is_ok() => Was::Ran(&t.bunch, also(x, t)),
                    (Some(t), _) => Was::Kept(&t.bunch, also(x, t)),
                    (None, Some(b)) => Was::Bunch(b),
                    (None, None) => Was::Action,
                };
                // Who had a fixed thing that is near them now.
                let had_fixed = |f: ObjectId, cell: CellKey| {
                    let beside = ids.iter().filter_map(|x| was.of.get(x)).filter(|t| t.fixed.binary_search(&f).is_ok());
                    beside.fold(Was::Fixed { cell, by: None }.had(long), |all, t| {
                        all | Was::Kept(&t.bunch, now.still(t, &roll)).had(long)
                    })
                };
                // Whoever had all of it and isn't far away keeps it. But at theirs it goes through a wall that they lack, and they don't hear of what
                // somebody or a script does to it out there: they are told of it anew once they need it again.
                //
                // Where everybody holds the whole domain nobody does: what isn't near them any more is an old copy at once ([`super::as_it_was::AsItWas`]), and stands. Whoever counted them
                // as having it still never told them when it came back, and it was missing for good.
                let had = ids.iter().fold(Players::ALL, |all, x| all & from(x).had(long));
                if !now.whole && !(had & !needed).is_empty() && ids.iter().chain(&fixed).all(|x| !changed.contains(x)) {
                    let near = had & !needed & self.bunch_of(&now.places, &ids, STRIP, 0.125).near(by);
                    let walls = fixed.iter().filter_map(|&f| Some((f, now.places.cell(f)?)));
                    keep = walls
                        .fold(near, |near, (f, cell)| if near.is_empty() { near } else { near & had_fixed(f, cell) });
                }
                let mut left = ids.clone();
                while let Some(&x) = left.first() {
                    let group = self.physics.group_of(&[x], false).map_or_else(|_| vec![x], |g| g.0);
                    let group: Vec<ObjectId> = group.into_iter().filter(|g| left.remove(g)).collect();
                    // Whoever has it only because they were told doesn't tell it on.
                    let mut there = self.bunch_of(&now.places, &group.iter().copied().collect(), STRIP, 0.0).near(by);
                    // What an action did that they can't judge, since they lack something it takes.
                    let judged = group.iter().filter_map(|x| lack.remove(x)).fold(Players::ALL, BitAnd::bitand);
                    let runs = group.iter().any(|x| ran.binary_search(x).is_ok());
                    if there.is_empty() && judged == Players::ALL {
                        // Something long had it with it farther out than anybody is near. Whoever worked it out in this step tells it.
                        let did = group.iter().filter_map(|x| was.of.get(x)).filter(|t| !t.ran.is_empty());
                        there = did.fold(Players::NONE, |all, t| all | t.bunch.near(by));
                    }
                    let lacking = told([by, long], group.iter().map(from), &bunch, runs) | needed & !judged;
                    let who = lacking & !mine;
                    if lacking.is_empty() {
                        continue;
                    }
                    let able = group.iter().filter_map(|x| can.get(x).copied()).fold(Players::ALL, BitAnd::bitand);
                    let [long, had] = [(judged, long), (able, by)]
                        .map(|(all, by)| group.iter().fold(all, |all, x| all & from(x).had(by)));
                    let Some(afar) = from_afar(there, long, had) else {
                        if !who.is_empty() && me.is_some_and(|me| there.has(me)) {
                            let cell = now.places.cell(group[0]);
                            let first = cell.and_then(|c| speaker(by, there & !who, &c));
                            let (who, speaks) = (keys(who), first == me);
                            due.push(Due { ids: group, who, speaks, leap: None, before: None, edit: None, part: None });
                        }
                        continue;
                    };
                    if let Some(leap) = leap_of([&was.places, &now.places], &group, acts) {
                        all_afar.push(Afar { ids: group.into_iter().collect(), lacking, tell: afar, leap, part: None });
                    }
                }
                for &f in &fixed {
                    let Some(cell) = now.places.cell(f) else { continue };
                    let had = had_fixed(f, cell);
                    // The others have it as it was, as all else there, and nothing moves at theirs that could meet it.
                    let (who, there) = (near & !had & !mine, by.in_cell(&cell));
                    if !who.is_empty() && me.is_some_and(|me| there.has(me)) {
                        let speaks = speaker(by, there, &cell) == me;
                        due.push(Due {
                            ids: vec![f],
                            who: keys(who),
                            speaks,
                            leap: None,
                            before: None,
                            edit: None,
                            part: None,
                        });
                    }
                }
            }
            let has = if ran.is_empty() { needed } else { near } | keep;
            // Where nobody is, everybody has it, and nobody works it out.
            if !me.is_some_and(|me| has.has(me)) && !has.is_empty() {
                unwanted.extend(ids.iter().copied());
            }
            let guess = self.as_guess(&ran, &copies);
            now.put(next, ids, fixed, bunch, [has, keep], [ran, guess]);
        }
        // Of what moves by no physics, or is fixed.
        for (x, judged) in lack {
            let (Some(who), Some(cell)) = (now.needs(x, &roll, None), now.places.cell(x)) else { continue };
            let (there, lacking) = (by.in_cell(&cell), who & !judged);
            let who = lacking & !mine;
            if lacking.is_empty() {
                continue;
            }
            let Some(afar) = from_afar(there, judged, can.get(&x).copied().unwrap_or(Players::ALL)) else {
                if !who.is_empty() && me.is_some_and(|me| there.has(me)) {
                    let speaks = speaker(by, there & !who, &cell) == me;
                    due.push(Due {
                        ids: vec![x],
                        who: keys(who),
                        speaks,
                        leap: None,
                        before: None,
                        edit: None,
                        part: None,
                    });
                }
                continue;
            };
            let leap = was.as_ref().and_then(|was| leap_of([&was.places, &now.places], &[x], acts));
            let Some(leap) = leap else { continue };
            if me.is_some_and(|me| afar.has(me)) {
                // Those who are there go on with it.
                unwanted.push(x);
            }
            all_afar.push(Afar { ids: [x].into(), lacking, tell: afar, leap, part: None });
        }
        // What edits take, for whoever lacks it where they act. What else such an edit did far away, like letting something come loose, is
        // told with it, and by the same players: they had all that it takes, so all of them say the same.
        let mut edits =
            was.as_ref().map_or_else(BTreeMap::new, |was| self.who_lacks_what_edits_take(was, &now, acts, long));
        let mut others = Vec::new();
        // What was a part of it and is a thing of its own now, by what was done to that: whoever hears it has to see that it is there.
        let part = |one: &Afar| match one.leap.cause {
            Cause::Act { by, .. } => {
                let of = was.as_ref().and_then(|was| was.places.home(by)?.thing).filter(|t| *t != by);
                of.filter(|t| one.ids.contains(t) && now.places.home(by).is_some()).map(|_| by)
            }
            Cause::Script => None,
        };
        for mut one in all_afar {
            one.ids.extend(part(&one));
            let edit = match &one.leap.cause {
                Cause::Act { at, .. } => edits.get_mut(at),
                Cause::Script => None,
            };
            match edit {
                Some(edit) => {
                    edit.ids.extend(one.ids);
                    edit.lacking |= one.lacking & !edit.tell;
                }
                None => others.push((None, one)),
            }
        }
        for (edit, one) in edits.into_iter().map(|(at, one)| (Some(at), one)).chain(others) {
            let Afar { ids, lacking, tell, leap, part: _ } = one;
            // Of whoever lacks it by the rule the others can't know that it was worked out here.
            let (told, lacks) = me.map_or((false, false), |me| (tell.has(me), lacking.has(me)));
            let who = lacking & !mine;
            if !lacks && (!told || who.is_empty()) {
                continue;
            }
            let (who, speaks) =
                if told { (keys(who), speaker(by, tell, &leap.from) == me) } else { (Vec::new(), false) };
            let one = far(ids.into_iter().collect(), (who, speaks), leap, &step, &now.places);
            due.push(Due { edit: edit.filter(|_| one.before.is_none()), ..one });
        }
        // What nobody had all of: each their part. Where that isn't enough to work out what came of it, it ends like any guess that went by a copy.
        let parts =
            was.as_ref().map_or_else(Vec::new, |was| self.who_had_parts_of_what_edits_take(was, &now, acts, long));
        for one in parts {
            let who = one.lacking & !mine;
            let Cause::Act { at, .. } = &one.leap.cause else { continue };
            if !me.is_some_and(|me| one.tell.has(me)) || who.is_empty() {
                continue;
            }
            let gone = |x| now.places.home(x).is_none();
            let Some((ids, acts)) = before_of(at, Some(&one.ids), &step, gone) else { continue };
            let speaks = speaker(by, one.tell, &one.leap.from) == me;
            due.push(Due { ids, who: keys(who), speaks, leap: None, before: Some(acts), edit: None, part: one.part });
        }
        // Nobody keeps this one, also where nobody is any more: it is a leftover, and stepped without what is around it. As a guess it
        // is told to nobody, and keeps nothing out that comes from there later.
        let left = |x: &ObjectId| {
            now.places.home(*x).is_some() && !now.works_out(*x, &roll).zip(me).is_some_and(|(all, me)| all.has(me))
        };
        let left: Vec<ObjectId> = brought.into_iter().filter(left).collect();
        // A new range may reach what lies still.
        if let Some((me, w)) = placed.zip(self.world.part_world()).filter(|(me, _)| now.came.get(me) == Some(&next)) {
            let needs = |x: &ObjectId| now.works_out(*x, &roll).is_some_and(|all| all.has(me));
            wanted.extend(w.open().silent.iter().copied().filter(needs));
        }
        // What was in a place of this player's as a guess may really be there still. So others are asked about it wherever it is by now, and it
        // isn't let go of.
        let own = self.telling.me;
        let mine_at = |c: &CellKey| own.is_some_and(|me| now.present.present(&me, c).is_some());
        let near_me: BTreeSet<ObjectId> = match self.world.part_world().filter(|w| w.holds_all().is_some()).zip(me) {
            Some((w, me)) => {
                let told = w.near_and_told().1;
                let near = |x: &ObjectId| self.alone(&now.places, *x).is_some_and(|b| b.near(by).has(me));
                told.iter().copied().filter(|x| self.physics.is_static(*x) && near(x)).collect()
            }
            None => BTreeSet::new(),
        };
        if let Some(w) = self.world.part_world_mut().filter(|w| w.holds_all().is_some()) {
            w.come_near(came_near, next);
            // Where nobody is everybody needs it, however far away.
            let needs = |x| now.works_out(x, &roll).zip(me).is_some_and(|(all, me)| all.has(me));
            let as_guess: BTreeSet<ObjectId> =
                w.near_and_told().0.keys().copied().filter(|x| w.runs_as_guess(*x)).collect();
            w.after_what_came(|x| near_me.contains(&x), |x| needs(x) && !as_guess.contains(&x));
            // Nothing goes: from here on they are here as they were last. If that was a guess, their newest state is wanted. It is none any more, since whoever
            // reads a copy knows that it is one.
            let mine = |x: &ObjectId| w.open().left(x, mine_at);
            let copies = w.with_all_below(std::mem::take(&mut kept).into_iter().chain(left).chain(unwanted.drain(..)));
            let copies: Vec<ObjectId> = copies.into_iter().filter(|x| !mine(x)).collect();
            // Where nobody else is nobody works it out: there it stays a guess, or it would pass for right, and be given to others as that (@chunks-reviewer).
            let is_old = |x: &ObjectId| {
                now.works_out(*x, &roll).is_some_and(|who| !who.is_empty())
                    || now.places.cell(*x).is_some_and(|c| w.is_old(&c))
            };
            let open = copies.iter().copied().filter(|x| w.open().things.contains_key(x));
            let (guesses, stay): (Vec<ObjectId>, Vec<ObjectId>) = open.partition(is_old);
            w.want_newest_of(guesses.iter().copied().chain(stay), next);
            w.are_certain(guesses);
        } else if let Some(w) = self.world.part_world_mut() {
            if !left.is_empty() {
                w.mark_open(w.with_all_below(left.iter().copied()), next);
            }
            // Nobody tells this machine what they meet there. So they are a guess from here on, but one that nobody is asked about.
            if !kept.is_empty() {
                let kept = w.with_all_below(kept);
                w.mark_open(kept.iter().copied(), next);
                let silent: Vec<ObjectId> = kept.into_iter().filter(|x| !w.open().left(x, mine_at)).collect();
                w.keep_silent(silent);
            }
            if !w.open().silent.is_empty() {
                w.needed_again(w.with_all_below(wanted), next);
            }
            unwanted.extend(left);
            unwanted.retain(|x| !w.open().left(x, mine_at));
            self.let_go_things(unwanted);
        }
        if let Some(open) = self.world.part_world().map(World::open).filter(|_| !now.kept.is_empty()) {
            if now.kept.keys().any(|x| !open.things.contains_key(x)) {
                Arc::make_mut(&mut now.kept).retain(|x, _| open.things.contains_key(x));
            }
            // Whoever is there and still loads the place will know, or somebody who comes after them.
            let silent = |p: usize| roll.key(p).is_some_and(|m| self.cells.arrivals.4.is(&m));
            let nobody =
                |x: &ObjectId| now.kept.get(x).is_some_and(|been| (been.needed(by) & !mine).places().all(silent));
            let alone: Vec<(ObjectId, Frame)> = open
                .back
                .iter()
                .filter(|(x, _)| !open.silent.contains(x) && nobody(x))
                .map(|(x, f)| (*x, *f))
                .collect();
            // (@engine-architect) What is a guess only for a place that wasn't here, has reached nowhere that still isn't, and was near nobody else, only
            // this player can judge. What they threw comes first: as long as others are asked about anything that it can have met, this waits.
            let judged = |x: &ObjectId| {
                let thing = now.places.home(*x).and_then(|h| h.thing);
                let w = self.world.part_world();
                // Nothing keeps a player's hands apart from their body, and only the body has a box of its own to go by.
                let body = thing.zip(w).map(|(t, w)| w.body_with(t));
                let near = [Some(*x), thing, body].into_iter().flatten().any(|x| nobody(&x));
                near && w.zip(self.telling.me).zip(open.been.get(x)).is_some_and(|((w, me), been)| {
                    // An old copy says nothing: somebody else may have changed the place since.
                    let sure = |c: &CellKey| !now.present.counts_to(&me, c) || w.here().has(c) && w.is_sure_of(&me, c);
                    been.cells.iter().all(sure) && been.reached.is_none_or(|(lo, hi)| w.has_surely_around(&me, lo, hi))
                })
            };
            let asked = open.asked().filter(|_| !open.away.is_empty());
            let (only_mine, others): (Vec<ObjectId>, Vec<ObjectId>) =
                asked.partition(|x| open.away.contains(x) && judged(x));
            let only_mine =
                if only_mine.is_empty() || others.is_empty() { only_mine } else { open.never_near(only_mine, &others) };
            alone.into_iter().for_each(|(x, from)| self.nobody_can_tell(x, from, next));
            if let Some(w) = self.world.part_world_mut().filter(|_| !only_mine.is_empty()) {
                w.are_certain(only_mine);
                w.follow_open();
            }
        }
        // (@design-reviewer) What left a place of this player's as a guess, and is or went where only they could have a place, or nobody: nobody will ever
        // say whether it really did. So it counts as they have it. If it went with its place it isn't asked about any more: then only who is present there
        // could still say it by themselves (@chunks-reviewer).
        let gone: Vec<ObjectId> = match self.world.part_world().filter(|w| !w.open().visited.is_empty()) {
            None => Vec::new(),
            Some(w) => {
                let open = w.open();
                let unsaid = |c: &CellKey, asked: bool| {
                    // Whoever is there could say so. Where nobody is everybody was told what came there, and has the same.
                    let has = |m: &MemberKey| Some(*m) == own || now.present.has(m, c);
                    now.present.ranges().filter(|(m, _)| has(m)).all(|(m, _)| match Some(*m) == own {
                        true => w.here().has(c) && w.is_sure_of(m, c),
                        false => self.cells.arrivals.4.is(m) || !asked && !now.present.has(m, c),
                    })
                };
                let out = |x: &ObjectId| now.places.cell(*x).is_none_or(|c| !mine_at(&c));
                let left = open.been.iter().filter(|(x, _)| open.left(x, mine_at) && out(x));
                let left = left.filter(|(x, b)| {
                    let asked = open.things.contains_key(x);
                    let mut others = b.cells.iter().filter(|c| !mine_at(c)).peekable();
                    others.peek().is_some() && others.all(|c| unsaid(c, asked))
                });
                left.map(|(x, _)| *x).collect()
            }
        };
        if let Some(w) = self.world.part_world_mut().filter(|_| !gone.is_empty()) {
            gone.into_iter().for_each(|x| w.has_left(x, mine_at));
            w.follow_open();
        }
        // What this machine worked out until it stopped is right as it is now, unless it was old all the while.
        let is_old = |x: &ObjectId| self.world.part_world().is_some_and(|w| w.is_old_thing(*x));
        let mine = |x: &ObjectId| !is_old(x) && me.is_some_and(|me| now.is_near(*x, &roll, me, next));
        let stopped: Vec<ObjectId> = self.telling.stopped.iter().copied().filter(mine).collect();
        stopped.into_iter().for_each(|x| _ = now.right.insert(x, RightAt(next)));
        // Everybody has the edit that made it, and it is just what that says, however old the place is (@chunks-reviewer). A box that somebody makes in a place they have only
        // come to falls at once.
        let made = std::mem::take(&mut self.telling.made);
        made.into_iter().for_each(|x| _ = now.right.insert(x, RightAt(next)));
        // What rests beside this player's places: somebody came nearer, or something may have been put there.
        let anew = self.telling.whole(next) || now.came.values().any(|f| *f == next);
        let own = self.telling.me;
        if let Some((me, w)) = own.zip(self.world.part_world_mut()).filter(|(_, w)| anew && w.holds_all().is_some()) {
            let cells = w.cells_beside(&me, STRIP, &|c| w.right_up_to(c));
            w.want_newest_in(cells, next);
        }
        now.copies = self.world.part_world().map(|w| w.near_and_told().0).unwrap_or_default();
        self.telling.near.insert(next, now);
        once_each(due)
    }

    /// Before a step with these entries: whether one of them may move something far away, which is told as it was before.
    pub(crate) fn note_moves<'e>(&mut self, entries: impl IntoIterator<Item = &'e SignedEntry>, live: bool) {
        let asks = self.telling.asks(live) && self.world.pe_world().is_some_and(|w| w.has_ranges());
        self.telling.moves = asks && entries.into_iter().any(may_move);
    }

    /// The step begins: its state is kept, if [`Self::note_moves`] said so. It costs what changed since the last one that was.
    pub(super) fn keep_before(&mut self, live: bool) {
        self.telling.scripted.clear();
        self.telling.made.clear();
        self.before_step = None;
        self.telling.moved = std::mem::take(&mut self.telling.moves);
        if !self.telling.moved {
            return;
        }
        let f = self.frame;
        if !live {
            self.before_step = self.whole_state().map(|(world, image)| (f, world, image));
        } else if self.ring.get(f).is_none() {
            self.keyframe(f);
        }
    }

    /// The world at the start of the step that led to `next`, if one of its entries may have moved something far away. Copying it
    /// copies no rows.
    fn state_before(&self, next: Frame) -> Option<World> {
        if !self.telling.moved {
            return None;
        }
        let step = Frame(next.0.checked_sub(1)?);
        match &self.before_step {
            Some((f, world, _)) if *f == step => W::saved_world(world).cloned(),
            _ => W::saved_world(&self.ring.get(step)?.world).cloned(),
        }
    }

    /// Makes the tells of `next`, whose state is saved by now.
    pub(super) fn make_tells(&mut self, next: Frame, due: Vec<Due>, mut out: Vec<Tell>) {
        out.append(&mut self.telling.also);
        if due.is_empty() && self.telling.own.contains_key(&next) {
            self.telling.has_worked_out(next, BTreeMap::new());
        }
        if due.is_empty() && out.is_empty() && !self.telling.guessed.contains_key(&next) {
            return;
        }
        // A copy keeps no states to look them up in.
        let tells = !due.is_empty() || self.telling.guessed.contains_key(&next);
        let own = (self.telling.copy && tells).then(|| self.whole_state()).flatten();
        // What is told to nobody is only known to be so here.
        let mut mine = BTreeMap::new();
        for d in due {
            match self.make_tell(next, d, own.as_ref()) {
                Some(t) if t.who.is_empty() => {
                    mine.insert(t.what, t.hash);
                }
                t => out.extend(t),
            }
        }
        self.telling.has_worked_out(next, mine);
        self.put_tells(next, out, own.as_ref(), false);
    }

    /// `own`: the state at `at`, if it isn't in the ring.
    fn make_tell(&mut self, at: Frame, due: Due, own: Option<&(W::Saved, Arc<Keyframe>)>) -> Option<Tell> {
        let what = due.what();
        // The edit gave it its name.
        let Due { ids, who, speaks, leap, before, edit: _, part: _ } = due;
        // What this player only still keeps is a guess from here on: what it did until now is right, and so is what is told of it.
        let still = before.is_none().then(|| match own {
            Some((world, _)) => W::saved_world(world),
            None => self.ring.get(at).and_then(|k| W::saved_world(&k.world)),
        });
        let still: Vec<ObjectId> = still.flatten().map_or_else(Vec::new, |w| {
            let silent = &w.open().silent;
            ids.iter()
                .copied()
                .filter(|_| !silent.is_empty())
                .flat_map(|x| w.with_all_below([x]))
                .filter(|x| silent.contains(x))
                .collect()
        });
        let state = match (&before, own) {
            (None, Some((world, image))) => things_of(at, W::saved_world(world), image, ids),
            (None, None) => self.things_at(at, ids),
            (Some(_), _) => at.0.checked_sub(1).map(Frame).and_then(|step| match &self.before_step {
                Some((f, world, image)) if *f == step => things_of(step, W::saved_world(world), image, ids),
                _ => self.things_at(step, ids),
            }),
        };
        let state = state.and_then(|mut a| {
            a.world.are_certain_yet(still, at);
            let (open, bytes) = (a.world.open(), a.to_bytes()?);
            let bytes = before.map_or_else(|| [&[THINGS], &bytes[..]].concat(), |acts| before_bytes(&acts, &bytes));
            // Whatever lacks what a script did is a guess, whoever hears it.
            let without = self.without_a_script_from().is_some_and(|from| from < at);
            Some((without || !(open.things.is_empty() && open.cells.is_empty()), bytes))
        });
        let Some((open, state)) = state else {
            self.telling.counts.lost += 1;
            return None;
        };
        self.telling.counts.made += 1;
        self.telling.counts.bytes += state.len() as u64;
        Some(Tell {
            at,
            what,
            who,
            asked: Vec::new(),
            open,
            speaks,
            hash: state_hash(&state),
            state: state.into(),
            leap,
        })
    }

    /// `out` is what is told of `at` from now on, with what others guess there. `only_more`: it is what was told of it already, and what is guessed there is new.
    fn put_tells(&mut self, at: Frame, mut out: Vec<Tell>, own: Option<&(W::Saved, Arc<Keyframe>)>, only_more: bool) {
        let was = only_more.then(|| self.telling.what_counts(&out));
        let (dues, unsaid) = self.guessed_there(at, own);
        self.telling.unsaid.extend(unsaid.into_iter().map(|(x, why)| ((at, x), why)));
        for due in dues {
            let what = due.ids[0];
            if let Some(t) = out.iter_mut().find(|t| t.what == due.ids[0]) {
                if !t.open {
                    let new = due.who.into_iter().filter(|m| !t.who.contains(m)).collect::<Vec<_>>();
                    if !self.telling.answers_count {
                        t.asked.extend(&new);
                    }
                    t.who.extend(new);
                }
                continue;
            }
            let why = match self.make_tell(at, due, own) {
                Some(t) if !t.open => {
                    self.telling.unsaid.remove(&(at, what));
                    let asked = if self.telling.answers_count { Vec::new() } else { t.who.clone() };
                    out.push(Tell { asked, ..t });
                    continue;
                }
                Some(_) => "a part of it is a guess here",
                None => "the state there isn't whole",
            };
            self.telling.unsaid.insert((at, what), why);
        }
        if out.is_empty() {
            return;
        }
        out.sort_unstable_by_key(|t| t.what);
        // Answers change nothing that was stated: only what counts does.
        let is = self.telling.what_counts(&out);
        if was.map_or(!is.is_empty(), |was| is != was) {
            self.telling.changed_from(at);
        } else {
            self.telling.changed = Some(self.telling.changed.map_or(at, |c| c.min(at)));
        }
        self.telling.tells.insert(at, out);
    }

    /// The groups of what others guess at `at`, those that this machine's player is near, each with who guesses something of it. And those that nothing can be said of, each with why.
    #[allow(clippy::type_complexity)]
    fn guessed_there(
        &self,
        at: Frame,
        own: Option<&(W::Saved, Arc<Keyframe>)>,
    ) -> (Vec<Due>, Vec<(ObjectId, &'static str)>) {
        let t = &self.telling;
        let (Some(of), Some(me)) = (t.guessed.get(&at), t.me.and_then(|me| t.roll.place(&me))) else {
            return Default::default();
        };
        let image: Option<&Keyframe> = match own {
            Some((_, image)) => Some(image),
            None => self.ring.get(at).map(|k| -> &Keyframe { &k.image }),
        };
        let (Some(near), Some(image)) = (t.near.get(&at), image.and_then(groups_of)) else {
            let all = of.keys().map(|x| (*x, "there is no state of that frame"));
            return (Vec::new(), all.collect());
        };
        let mut unsaid = Vec::new();
        let by = &Signed { now: &near.present, roll: &t.roll, since: None };
        let mut all: BTreeMap<Vec<ObjectId>, BTreeSet<MemberKey>> = BTreeMap::new();
        let world = own.map_or_else(|| self.ring.get(at).map(|k| &k.world), |(w, _)| Some(w)).and_then(W::saved_world);
        let mut out = Vec::new();
        for (x, who) in of {
            let Some(thing) = near.places.home(*x).and_then(|h| h.thing) else {
                // It is gone, and they don't know that.
                let Some(cell) = world.and_then(|w| w.went_from(*x)) else {
                    unsaid.push((*x, "it isn't here"));
                    continue;
                };
                let there = by.in_cell(&cell) | by.in_gap(&cell);
                if !t.me.zip(world).is_none_or(|(me, w)| w.has_surely(&me, *x) && !w.is_old(&cell)) {
                    unsaid.push((*x, "it's gone here, but not for certain"));
                    continue;
                }
                let asks: Players = who.iter().filter_map(|m| t.roll.place(m)).collect();
                let speaks = speaker(by, there & !asks, &cell) == Some(me);
                let who: Vec<MemberKey> = who.iter().copied().filter(|m| Some(*m) != t.me).collect();
                if there.has(me) && !who.is_empty() {
                    out.push(Due { ids: vec![*x], who, speaks, leap: None, before: None, edit: None, part: None });
                }
                continue;
            };
            let group = image.group_of(thing).map_or_else(|| vec![thing], |g| g.members.clone());
            all.entry(group).or_default().extend(who);
        }
        for (ids, who) in all {
            let there = ids.iter().filter_map(|x| near.needs(*x, &t.roll, None)).fold(Players::NONE, |a, p| a | p);
            // From an old copy nobody is told anything, whether this machine's player is only beside the place or has just come into it (@chunks-reviewer): what they get of others' actions
            // there doesn't make it right, for nothing of it is stepped.
            let is_copy = |w: &World, x: &ObjectId| w.is_only_copy(*x);
            let sure = |x: &ObjectId| t.me.zip(world).is_none_or(|(me, w)| w.has_surely(&me, *x) && !is_copy(w, x));
            let Some(cell) = near.places.cell(ids[0]).filter(|_| there.has(me) && ids.iter().all(sure)) else {
                let is_guess = || world.is_some_and(|w| ids.iter().any(|x| w.open().things.contains_key(x)));
                let why = match () {
                    () if !there.has(me) => "this player isn't there",
                    () if world.is_some_and(|w| ids.iter().any(|x| is_copy(w, x))) => "it's only an old copy here",
                    () if is_guess() => "it's a guess here too",
                    () => "it isn't certain here",
                };
                unsaid.push((ids[0], why));
                continue;
            };
            let asks: Players = who.iter().filter_map(|m| t.roll.place(m)).collect();
            let speaks = speaker(by, there & !asks, &cell) == Some(me);
            let who: Vec<MemberKey> = who.into_iter().filter(|m| Some(*m) != t.me).collect();
            if !who.is_empty() {
                out.push(Due { ids, who, speaks, leap: None, before: None, edit: None, part: None });
            }
        }
        (out, unsaid)
    }
}

impl<W: WorldModel> Passed for ReplicaImpl<W> {
    fn told(&self, to: &MemberKey, at: Frame) -> Short {
        self.told_sum(to, at)
    }

    fn got(&self, from: &MemberKey, at: Frame) -> Short {
        self.got_sum(from, at)
    }

    fn acts(&self, other: &MemberKey, at: Frame) -> Short {
        self.telling.acts_sum(other, at, &self.cells.arrivals.ends())
    }

    fn since(&self, other: &MemberKey, at: Frame) -> Frame {
        self.telling.sums_at(other, at, &self.cells.arrivals.ends()).since
    }

    fn both(&self, other: &MemberKey, at: Frame) -> Option<Vec<ObjectId>> {
        ReplicaImpl::both(self, other, at)
    }

    fn left_out(&self, at: Frame) -> Vec<ObjectId> {
        self.telling.near.get(&at).map_or_else(Vec::new, |near| near.copies.keys().copied().collect())
    }

    fn from(&self) -> Frame {
        Frame(self.telling.summed.0.saturating_sub(1))
    }

    fn forgot(&self, at: Frame) -> bool {
        let near = &self.telling.near;
        // What was made leaner stays forgotten, also once `near` has older frames again.
        self.sig_heads.get(&at).is_some_and(|s| s.lean)
            || !near.contains_key(&at) && near.last_key_value().is_some_and(|(newest, _)| at < *newest)
    }
}

impl<W: WorldModel> Tells for ReplicaImpl<W> {
    fn tell_as(&mut self, me: MemberKey, every: u64) {
        if self.telling.me != Some(me) {
            self.tell_others(me, every);
        }
        // Another rate has other frames to state. What was told stays.
        self.telling.every = every.max(1);
    }

    fn to_tell(&mut self) -> Vec<(MemberKey, Vec<Told>)> {
        ReplicaImpl::to_tell(self)
    }

    fn to_send(&mut self) -> Vec<(ActAt, Vec<MemberKey>)> {
        self.acts_to_send()
    }

    fn left_undone(&self, who: &MemberKey, from: Frame) -> Vec<(Frame, ActAt)> {
        self.acts_left_undone(who, from)
    }

    fn left_undone_is(&self, who: &MemberKey, from: Frame) -> BTreeMap<ActAt, pe_seams::told::LeftIs> {
        self.acts_left_undone_are(who, from)
    }

    fn needed_by(&self, who: &MemberKey, ask: &AskActs) -> BTreeSet<(ChainId, u64)> {
        self.acts_needed_by(who, ask)
    }

    fn passed_anew(&mut self) -> Option<Frame> {
        self.take_passed_anew()
    }

    fn told_late(&mut self) -> BTreeMap<MemberKey, (u64, Frame)> {
        std::mem::take(&mut self.telling.late)
    }

    fn tell_guessed(&mut self, who: MemberKey, at: Frame, things: &[ObjectId]) {
        self.tell_what_is_guessed(who, at, things);
    }

    fn named_since(&mut self, who: MemberKey, from: Frame) {
        if from > self.frame {
            return;
        }
        match self.telling.anew.get(&who) {
            Some(a) if from == a.from && !a.named => self.telling.count_since(who, from, true),
            // Either they were away and it isn't known here yet, or what the two told each other parted.
            _ if from > self.told_since(&who) => self.telling.count_lost_since(who, from, true),
            _ => {}
        }
    }

    fn told_worth_since(&self, who: &MemberKey) -> Frame {
        let back = self.telling.me.map(|me| self.cells.arrivals.ends().since(&me, who, self.frame));
        let apart = self.telling.anew.get(who).filter(|a| !a.lost).map(|a| a.from);
        // They had been away before that, too, if it has begun anew once more since.
        let away = self.telling.apart_from.get(who).map(|(from, _)| *from);
        back.max(apart).max(away).unwrap_or_default()
    }

    fn begin_anew(&mut self, who: MemberKey) -> Option<Frame> {
        let on_its_way = |a: &Anew| !(a.named && a.together);
        if !self.telling.on() || self.frame < self.reached || self.telling.anew.get(&who).is_some_and(on_its_way) {
            return None;
        }
        self.telling.count_lost_since(who, self.frame, false);
        Some(self.frame)
    }

    fn not_here(&mut self, at: Frame, x: ObjectId, whole: &[MemberKey]) -> bool {
        let known = || {
            let world = W::saved_world(&self.ring.get(at)?.world)?;
            let open = world.open();
            let back = *open.back.get(&x).filter(|_| !open.silent.contains(&x))?;
            let near = self.telling.near(at)?;
            let been = near.kept.get(&x)?;
            let has = |m: &MemberKey| {
                let range = near.present.range(m)?;
                // They say nothing of a place that they only have beside theirs. So after the time that loading it may take, and as of this frame:
                // who was in it until when doesn't show here.
                let beside = |c: &CellKey| {
                    let since = near.present.in_cell(c).next().is_none().then_some(range.told_since())?;
                    (since.0.saturating_add(self.telling.loads_for) <= at.0).then_some(at)
                };
                // Into this player's own places it came only from out there.
                let mine = |c: &&CellKey| self.telling.me.is_some_and(|me| near.present.present(&me, c).is_some());
                let mut out_there = been.cells().filter(|c| !mine(c)).peekable();
                out_there.peek()?;
                out_there.try_fold(Frame(0), |all, c| Some(all.max(range.since(c).or_else(|| beside(c))?)))
            };
            // Until when they had loaded it nobody knows better.
            let since = whole.iter().filter_map(has).min()?;
            Some([back, Frame(since.0.saturating_add(self.telling.loads_for)), at])
        };
        known().is_some_and(|when| self.is_not_here(x, when))
    }

    fn ends_guesses(&mut self, all: &[(Frame, ObjectId, Frame)]) -> Vec<ObjectId> {
        self.end_guesses(all)
    }

    fn these_count(&mut self, all: &[pe_seams::statement::NewestCopy]) -> Vec<ObjectId> {
        ReplicaImpl::these_count(self, all)
    }

    fn body_of(&self, x: &ObjectId, at: Frame) -> OwnBody {
        self.is_own_body(*x, at)
    }

    fn places_of(&self, these: &[ObjectId]) -> BTreeSet<CellKey> {
        let Some(places) = self.world.part_world().map(|w| w.places()) else { return BTreeSet::new() };
        these.iter().filter_map(|x| places.cell(*x)).collect()
    }

    fn why_they_stay(&self, these: &[(Frame, ObjectId)]) -> Vec<pe_seams::statement::Stays> {
        self.why_these_stay(these)
    }

    fn split_piles(&mut self) -> Vec<[(ObjectId, MemberKey, Frame); 2]> {
        self.cells.arrivals.ended().split()
    }

    fn counted_here(&mut self) -> Vec<pe_seams::told::Counted> {
        self.cells.arrivals.ended().counted()
    }

    fn answers_taken_back(&mut self) -> Vec<(Frame, ObjectId, &'static str)> {
        std::mem::take(&mut self.telling.answers_back)
    }

    fn ended_alone(&mut self) -> Vec<(ObjectId, Frame, Frame)> {
        self.cells.arrivals.ended().news()
    }

    fn jumped(&mut self) -> Vec<(Frame, ObjectId, f64)> {
        ReplicaImpl::jumped(self)
    }

    fn stood_there(&mut self) -> Vec<pe_seams::told::StoodThere> {
        self.cells.arrivals.far().stood_there()
    }

    fn told_since(&self, who: &MemberKey) -> Frame {
        self.telling.sums_at(who, self.frame, &self.cells.arrivals.ends()).since
    }

    fn told_kept_from(&self) -> Frame {
        self.telling.summed
    }

    fn words_between(&self, who: &MemberKey, after: Frame, to: Frame) -> Vec<String> {
        let t = &self.telling;
        let range = (after.next(), ObjectId::from_u128(0))..(to.next(), ObjectId::from_u128(0));
        if range.start >= range.end {
            return Vec::new();
        }
        let line = |how: &str, (at, what): &(Frame, ObjectId), said: &Said| {
            let kind = t.states.get(&said.hash).and_then(|(_, b)| b.first().copied());
            let own = || t.tells.get(at)?.iter().find(|t| t.hash == said.hash)?.state.first().copied();
            let [a, b, ..] = said.hash.0;
            let guess = if said.open { ", a guess" } else { "" };
            format!("{how} {} {what:?} {a:02x}{b:02x} of kind {:?}{guess}", at.0, kind.or_else(own))
        };
        let fixed = t.fixed_below(who);
        let mut out = Vec::new();
        if range.start.0 < t.summed {
            out.push(format!(
                "of what was told before frame {} only the hash is left, so what isn't here may have been told",
                t.summed.0
            ));
        }
        for (of, to) in t.given.range(range.clone()) {
            let Some(g) = to.get(who) else { continue };
            if let Some(w) = &g.counts {
                out.push(line(if of.0 < fixed { "told, over" } else { "told" }, of, &w.said));
            }
            if g.apart {
                out.push(g.is.map_or(format!("told apart {} {:?}: it isn't so", of.0.0, of.1), |(said, _)| {
                    line("told apart", of, &said)
                }));
            }
        }
        for (of, by) in t.heard.range(range.clone()) {
            let Some(said) = by.get(who) else { continue };
            let here = said.large || t.states.contains_key(&said.hash);
            let how = match (here, t.passed_over.contains(&(of.0, of.1, *who))) {
                (false, _) => "heard, its state isn't here,",
                (_, true) => "heard, passed over,",
                _ => "heard",
            };
            out.push(line(how, of, said));
        }
        for (of, by) in t.heard_apart.range(range) {
            if let Some(said) = by.get(who) {
                out.push(said.map_or(format!("heard apart {} {:?}: it isn't so", of.0.0, of.1), |said| {
                    line("heard apart", of, &said)
                }));
            }
        }
        out
    }

    fn told_apart(&mut self) -> ToldApart {
        ReplicaImpl::told_apart(self)
    }

    fn had_otherwise(&mut self) -> Vec<String> {
        std::mem::take(&mut self.telling.otherwise.1)
    }

    fn heard_kept(&self) -> Option<(u64, Frame, Frame)> {
        let t = &self.telling;
        let ((first, _), _) = t.heard.first_key_value().filter(|((f, _), _)| *f < t.summed)?;
        let all = t.heard.range(..(t.summed, ObjectId::from_u128(0)));
        Some((all.map(|(_, by)| by.len() as u64).sum(), *first, t.summed))
    }

    fn settled_by(&mut self, all: Vec<(MemberKey, Frame)>) {
        for (who, f) in all {
            let furthest = self.telling.settled_by.entry(who).or_default();
            *furthest = f.max(*furthest);
        }
    }

    fn tell_again(&self, who: &MemberKey, from: Frame) -> Vec<Told> {
        ReplicaImpl::tell_again(self, who, from)
    }

    fn hear(&mut self, teller: MemberKey, anew: Option<Frame>, told: Vec<Told>) -> usize {
        self.hear_all(teller, anew, told).err().map_or(0, |(n, _)| n)
    }

    fn hear_states(&mut self, states: Vec<State>) -> usize {
        states.into_iter().filter(|s| self.hear_state(s.clone()).is_err()).count()
    }

    fn hear_waiting(&mut self) -> usize {
        self.take_what_waited()
    }

    fn uncaused(&self) -> Vec<(ActAt, Vec<MemberKey>, Frame)> {
        self.no_entry_for()
    }

    fn wanted(&self) -> Vec<(Hash, Vec<MemberKey>)> {
        ReplicaImpl::wanted(self)
    }

    fn states_told(&self, hashes: &[Hash]) -> Vec<State> {
        ReplicaImpl::states_told(self, hashes)
    }

    fn where_are(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Seen>)> {
        self.where_these_are(ids)
    }

    fn seen(&mut self, from: MemberKey, all: Vec<(ObjectId, Option<Seen>)>) {
        self.they_saw(from, all);
    }

    fn to_ask(&mut self, reached: &BTreeSet<MemberKey>, now_ms: u64) -> BTreeMap<MemberKey, Vec<ObjectId>> {
        self.whom_to_ask(reached, now_ms)
    }

    fn to_sign(&mut self, now_ms: u64) -> Vec<pe_seams::told::Looked> {
        self.looked_for(now_ms)
    }

    fn all_here_to(&mut self, upto: Frame) {
        self.finding.here_to = upto;
    }

    fn both_had(&self, frame: Frame, other: &MemberKey, cell: &CellKey) -> bool {
        let t = &self.telling;
        let Some(me) = t.me else { return false };
        let had = |n: &Near| n.present.has(&me, cell) && n.present.has(other, cell);
        let then = t.near(frame).or_else(|| t.near.last_key_value().map(|(_, n)| n));
        // One of them may have come in at that very frame.
        then.is_some_and(had) || t.near(frame.next()).is_some_and(had)
    }

    fn others_with(&self, cell: &CellKey) -> Vec<MemberKey> {
        let Some((_, near)) = self.telling.near.last_key_value() else { return Vec::new() };
        near.present.holding(cell).map(|h| h.who).filter(|who| Some(*who) != self.telling.me).collect()
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    impl Telling {
        /// It is told as [`ReplicaImpl::take_tells`] gives it out.
        fn says(&mut self, tell: Tell) -> Vec<TellNews> {
            let at = tell.at;
            self.tells.insert(at, vec![tell]);
            self.changed_from(at);
            self.news()
        }
    }

    /// What is told of a frame that is no longer kept, or that had settled, for the first time, otherwise or taken back, goes out apart and changes no hash, whatever is let go of
    /// afterwards; with somebody who was apart from here it counts, until the two are put together. Red with all of it counted, with only what settled told apart, and with only
    /// what is no longer kept.
    #[test]
    fn what_is_told_of_a_frame_that_is_over_is_told_apart() {
        let ends = Ends::default();
        let tell = |f: u64, who: &[u8], n: u8| {
            let (hash, who) = (Hash([n; 32]), who.iter().map(|w| k(*w)).collect());
            let state = Arc::from([n]);
            Tell { at: Frame(f), what: oid(1), who, asked: vec![], open: false, speaks: true, hash, state, leap: None }
        };
        let how = |news: &[TellNews]| {
            let one = |n: &TellNews| match n {
                TellNews::Told { tell, apart } => (tell.who.clone(), true, *apart),
                TellNews::TakenBack { who, apart, .. } => (who.clone(), false, *apart),
            };
            news.iter().map(one).collect::<Vec<_>>()
        };
        for kept in [false, true] {
            let mut t = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
            let both = vec![k(2), k(3)];
            for (f, n) in [(10, 1), (20, 2), (30, 3)] {
                assert_eq!(how(&t.says(tell(f, &[2, 3], n))), [(both.clone(), true, false)]);
            }
            let sum = |t: &Telling, who: u8| t.told_sum(&k(who), Frame(40), &ends);
            let was = [2, 3].map(|m| sum(&t, m));
            if kept {
                // It goes back as somebody comes back, and that changes nothing.
                t.settled = Some(Frame(20));
            } else {
                t.trim(Frame(21), Frame(0), &ends, |_| true);
            }
            // The first time, otherwise, and not to one of them any more.
            assert_eq!(how(&t.says(tell(15, &[2, 3], 4))), [(both.clone(), true, true)], "{kept}");
            assert_eq!(how(&t.says(tell(20, &[2], 5))).last(), Some(&(vec![k(2)], true, true)), "{kept}");
            assert_eq!([2, 3].map(|m| sum(&t, m)), was, "{kept}");
            assert!(t.apart.from == Some(Frame(15)) && t.apart.first >= 2, "{kept}: {:?}", t.apart);
            assert_eq!((t.apart.otherwise, t.apart.taken_back), if kept { (1, 1) } else { (0, 0) });
            // What hasn't settled is told as ever.
            assert_eq!(how(&t.says(tell(30, &[2, 3], 6))), [(both.clone(), true, false)], "{kept}");
            let was = [2, 3].map(|m| sum(&t, m));
            // One of them had been apart. All that was told since counts with them, and only with them.
            t.count_since(k(3), Frame(15), false);
            let news = t.news();
            // So does that what they were told of frame 20 isn't so, if that is still kept.
            let mut all = vec![(vec![k(3)], true, false)];
            all.extend(kept.then(|| (vec![k(3)], false, false)));
            assert_eq!(how(&news), all, "{kept}: {news:?}");
            let alone = |all: &[(u64, u8)]| {
                let mut t = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
                all.iter().for_each(|(f, n)| drop(t.says(tell(*f, &[3], *n))));
                sum(&t, 3)
            };
            assert_eq!([2, 3].map(|m| sum(&t, m)), [was[0], alone(&[(15, 4), (30, 6)])], "{kept}");
            assert_eq!(how(&t.says(tell(18, &[2, 3], 7))), [(vec![k(3)], true, false), (vec![k(2)], true, true)]);
            let now = [was[0], alone(&[(15, 4), (18, 7), (30, 6)])];
            assert_eq!([2, 3].map(|m| sum(&t, m)), now, "{kept}");
            t.count_since(k(3), Frame(15), true);
            t.anew.get_mut(&k(3)).expect("apart").together = true;
            assert_eq!([2, 3].map(|m| sum(&t, m)), now, "{kept}");
            assert_eq!(how(&t.says(tell(18, &[2, 3], 8))), [(both.clone(), true, true)], "{kept}");
            for f in [25, 35] {
                assert_eq!([2, 3].map(|m| sum(&t, m)), now, "{kept}, {f}");
                t.trim(Frame(f), Frame(0), &ends, |_| true);
            }
            assert_eq!([2, 3].map(|m| sum(&t, m)), now, "{kept}: nothing of it is kept");
            assert!(t.given.is_empty() && t.tells.is_empty());
        }
    }

    /// (Case 45, `l45-1042g`; @chunks-reviewer) One of two is told of something since they are near it, the other one only since they guess it. It counts for the first alone, however often it is told, taken back or let
    /// go of. Once the second is near after all, it counts for them too; and where a word counts already, whoever asks as well gets the next one in its place. Red with an answer counted, and with a word that counts
    /// left out as soon as somebody asks.
    #[test]
    fn an_answer_to_a_guess_counts_only_where_a_word_does_already() {
        let ends = Ends::default();
        let tell = |who: &[u8], asked: &[u8], n: u8| {
            let [who, asked] = [who, asked].map(|of| of.iter().map(|w| k(*w)).collect::<Vec<_>>());
            let (hash, state) = (Hash([n; 32]), Arc::from([n]));
            Tell { at: Frame(10), what: oid(1), who, asked, open: false, speaks: true, hash, state, leap: None }
        };
        let how = |news: &[TellNews]| {
            let one = |n: &TellNews| match n {
                TellNews::Told { tell, apart } => (tell.who.clone(), true, *apart),
                TellNews::TakenBack { who, apart, .. } => (who.clone(), false, *apart),
            };
            news.iter().map(one).collect::<Vec<_>>()
        };
        let sum = |t: &Telling, who: u8| t.told_sum(&k(who), Frame(20), &ends);
        let new = || Telling { me: Some(k(1)), every: 1, ..Telling::default() };
        let counted = |n: u8| {
            let mut t = new();
            t.says(tell(&[2], &[], n));
            sum(&t, 2)
        };
        let told = || {
            let mut t = new();
            assert_eq!(how(&t.says(tell(&[2, 3], &[3], 1))), [(vec![k(2)], true, false), (vec![k(3)], true, true)]);
            assert_eq!([sum(&t, 2), sum(&t, 3)], [counted(1), Short::default()]);
            assert_eq!(t.apart, ToldApart::default(), "the log takes it for a word on what had settled");
            // It is otherwise by now.
            assert_eq!(how(&t.says(tell(&[2, 3], &[3], 2))), [(vec![k(2)], true, false), (vec![k(3)], true, true)]);
            assert_eq!([sum(&t, 2), sum(&t, 3)], [counted(2), Short::default()]);
            t
        };
        // Let go of, taken back, or told as a word.
        let mut gone = told();
        gone.trim(Frame(15), Frame(0), &ends, |_| true);
        assert_eq!([sum(&gone, 2), sum(&gone, 3)], [counted(2), Short::default()]);
        let mut back = told();
        assert_eq!(how(&back.says(tell(&[2], &[], 2))), [(vec![k(3)], false, true)]);
        assert_eq!([sum(&back, 2), sum(&back, 3)], [counted(2), Short::default()]);
        let mut t = told();
        assert_eq!(how(&t.says(tell(&[2, 3], &[], 2))), [(vec![k(3)], true, false)]);
        assert_eq!([sum(&t, 2), sum(&t, 3)], [counted(2); 2]);
        // Only an answer from now on: what counts already goes on counting, as it is now.
        assert_eq!(how(&t.says(tell(&[2, 3], &[3], 4))), [(vec![k(2), k(3)], true, false)]);
        assert_eq!([sum(&t, 2), sum(&t, 3)], [counted(4); 2]);
    }

    /// One of two tells the other something every few frames, and one of them is gone for a while, twice. Whenever each lets go of
    /// what is old, the two hashes are alike, and they are those of somebody who only ever knew what came after. Red with the
    /// hashes going on over what was told before, or beginning anew only when something is let go of.
    #[test]
    fn what_two_tell_each_other_begins_anew_when_one_comes_back() {
        const LAST: u64 = 400;
        for (seed, gone) in (0..40).flat_map(|s| [(s, 1), (s, 2)]) {
            let mut x = 7 + 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(seed + 1);
            let mut next = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let gap = |begun, last, again| Gap { begun: Frame(begun), last: Frame(last), again: Some(Frame(again)) };
            let gaps = [gap(100, 80 + next(20), 110 + next(40)), gap(300, 250 + next(50), 310)];
            let ends: Ends = gaps.iter().map(|g| (k(gone), *g)).collect();
            // The entries that both were to have, too.
            let mut teller = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
            let mut hearer = Telling { me: Some(k(2)), every: 1, ..Telling::default() };
            let mut fresh: Vec<Telling> = Vec::new();
            for at in (0..LAST).map(Frame) {
                if gaps.iter().any(|g| g.again == Some(at)) {
                    fresh.push(Telling { me: Some(k(1)), every: 1, ..Telling::default() });
                }
                // What is told while one of them doesn't count is kept by the teller, but doesn't matter.
                if next(3) == 0 {
                    let (what, hash) = (oid(1 + next(3)), Hash([next(200) as u8; 32]));
                    let state: Arc<[u8]> = Arc::from([]);
                    let tell = Tell {
                        at,
                        what,
                        who: vec![k(2)],
                        asked: vec![],
                        open: false,
                        speaks: false,
                        hash,
                        state,
                        leap: None,
                    };
                    if ends.counts(&k(gone), at) {
                        hearer.states.insert(hash, (at, Arc::clone(&tell.state)));
                        hearer.heard.insert((at, what), [(k(1), tell.said())].into());
                    }
                    teller.says(tell.clone());
                    fresh.iter_mut().for_each(|t| drop(t.says(tell.clone())));
                }
                if next(4) == 0 && ends.counts(&k(gone), at) {
                    let hash = Hash([next(200) as u8; 32]);
                    hearer.acted.insert(at, [(k(1), hash)].into());
                    [&mut teller]
                        .into_iter()
                        .chain(&mut fresh)
                        .for_each(|t| drop(t.acted.insert(at, [(k(2), hash)].into())));
                }
                for t in [&mut teller, &mut hearer] {
                    if next(20) == 0 {
                        t.trim(Frame(at.0.saturating_sub(next(60))), Frame(0), &ends, |_| true);
                    }
                }
                if ends.counts(&k(gone), at) {
                    let sums = (teller.told_sum(&k(2), at, &ends), hearer.got_sum(&k(1), at, &ends));
                    assert_eq!(sums.0, sums.1, "seed {seed}, {at:?}");
                    let acts = teller.acts_sum(&k(2), at, &ends);
                    assert_eq!(acts, hearer.acts_sum(&k(1), at, &ends), "seed {seed}, {at:?}");
                    if let Some(t) = fresh.last() {
                        assert_eq!(sums.0, t.told_sum(&k(2), at, &Ends::default()), "seed {seed}, {at:?}");
                        assert_eq!(acts, t.acts_sum(&k(2), at, &Ends::default()), "seed {seed}, {at:?}");
                    }
                }
            }
            // The world forgets old ends. By then nothing told before them is kept.
            [&mut teller, &mut hearer].into_iter().for_each(|t| t.trim(Frame(390), Frame(0), &ends, |_| true));
            let at = Frame(LAST - 1);
            assert_eq!(teller.told_sum(&k(2), at, &Ends::default()), fresh[1].told_sum(&k(2), at, &Ends::default()));
        }
    }

    /// Two put the same time apart together, but one of them knows of a place to work out that the other one never heard of, or puts it in as of
    /// another frame. Their hashes over the actions differ for as long as more may come to light, and not after that, whatever is let
    /// go of meanwhile. With the same places they are alike throughout. Red with the places in the running hash itself: they differ
    /// for good.
    #[test]
    fn what_a_joining_was_about_counts_for_a_while_only() {
        let ends = Ends::default();
        let (was, late) = (Frame(100), 7_200);
        // Its own player, the other one, as of when, and which places.
        let one = |me: u8, other: u8, r: u64, places: Option<u8>| {
            let mut t = Telling { me: Some(k(me)), every: 1, ..Telling::default() };
            t.parted = Some((was, [(k(other), (Frame(0), Short([9; 16])))].into()));
            let acted = (101..=r).step_by(7).map(|f| (Frame(f), [(k(other), Hash([f as u8; 32]))].into())).collect();
            let folds = places.map(|p| (k(other), Hash([p; 32]))).into_iter().collect();
            t.acts_were((Frame(r), Frame(r + late)), &acted, folds, &ends);
            // The first one's running world has what came after its own frame already.
            t.acted.extend((r + 1..=600).filter(|f| (f - 101) % 7 == 0).map(|f| {
                let of: Shared = [(k(other), Hash([f as u8; 32]))].into();
                (Frame(f), of)
            }));
            t
        };
        let of = |t: &Telling, other: u8, f: u64| t.acts_sum(&k(other), Frame(f), &ends);
        for (theirs, r, alike) in
            [(Some(1), 500, true), (Some(2), 500, false), (None, 500, false), (Some(1), 400, false)]
        {
            let what = format!("{theirs:?} as of {r}");
            let (mut a, mut b) = (one(1, 2, 500, Some(1)), one(2, 1, r, theirs));
            for f in [600, 5_000, 400 + late] {
                assert_eq!(of(&a, 2, f) == of(&b, 1, f), alike, "{what}, at {f}");
            }
            for f in [500 + late + 1, 20_000] {
                assert_eq!(of(&a, 2, f), of(&b, 1, f), "{what}, at {f}");
            }
            [&mut a, &mut b].into_iter().for_each(|t| t.trim(Frame(5_000), Frame(0), &ends, |_| true));
            assert_eq!(of(&a, 2, 5_001) == of(&b, 1, 5_001), alike, "{what}: let go of too early");
            [&mut a, &mut b].into_iter().for_each(|t| t.trim(Frame(500 + late + 1), Frame(0), &ends, |_| true));
            assert!(a.folded.is_empty() && b.folded.is_empty());
            assert_eq!(of(&a, 2, 20_000), of(&b, 1, 20_000), "{what}, all let go of");
        }
        // It goes in once more, with a place more: that takes the first one's place.
        let (mut a, b) = (one(1, 2, 500, Some(1)), one(2, 1, 500, Some(2)));
        let acted = (101..=500).step_by(7).map(|f| (Frame(f), [(k(2), Hash([f as u8; 32]))].into())).collect();
        a.acts_were((Frame(500), Frame(500 + late)), &acted, [(k(2), Hash([2; 32]))].into(), &ends);
        assert_eq!(of(&a, 2, 5_000), of(&b, 1, 5_000));
    }

    /// Two have put a time apart together, and one of them has let go of actions from after it already. Then a third one's return goes in on top. The hash over the actions is as if all of it had gone in at once.
    /// Red with the next one going on from the running hash: it has the later actions twice.
    #[test]
    fn a_second_joining_counts_no_action_twice() {
        let ends = Ends::default();
        let acted = |from: u64, to: u64| -> BTreeMap<Frame, Shared> {
            (from..=to).step_by(7).map(|f| (Frame(f), [(k(2), Hash([f as u8; 32]))].into())).collect()
        };
        let joins = |t: &mut Telling, from: u64, r: u64| {
            let folds = [(k(2), Hash([r as u8; 32]))].into();
            t.acts_were((Frame(r), Frame(r + 7_200)), &acted(from, r), folds, &ends);
        };
        let new = || {
            let mut t = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
            t.parted = Some((Frame(100), [(k(2), (Frame(0), Short([9; 16])))].into()));
            t.acted = acted(101, 800);
            t
        };
        let (mut a, mut b, mut once) = (new(), new(), new());
        for (t, trims) in [(&mut a, true), (&mut b, false)] {
            joins(t, 101, 500);
            if trims {
                t.trim(Frame(650), Frame(0), &ends, |_| true);
            }
            assert!(t.goes_on_from(Frame(500)) && !t.goes_on_from(Frame(500)));
            // The small world begins there.
            joins(t, 500, 700);
        }
        joins(&mut once, 101, 700);
        let of = |t: &Telling, f: u64| t.acts_sum(&k(2), Frame(f), &ends);
        for f in [750, 800, 5_000, 20_000] {
            assert_eq!([of(&a, f), of(&b, f)], [of(&once, f); 2], "at {f}");
        }
    }

    /// (Friend's game of batch 700, case 44; @provenance-eng, @engine-architect) Two have put a time apart together, and one of them got an action from before that joining's frame only after it: a second return brings
    /// it in, and that one is worked out from the first one's frame on. What both were to have is the same all the same, as it counts from where they hear each other again. Red with the entries counted from before
    /// the time apart: the one that came late is in the hash of one of them only, for good.
    #[test]
    fn an_action_from_before_the_last_joining_keeps_nobody_apart() {
        let ends = Ends::default();
        let of = |other: u8, from: u64, to: u64, but: u64| -> BTreeMap<Frame, Shared> {
            let all = (from..=to).step_by(7).filter(|f| *f != but);
            all.map(|f| (Frame(f), [(k(other), Hash([f as u8; 32]))].into())).collect()
        };
        let one = |me: u8, other: u8, but: u64| {
            let mut t = Telling { me: Some(k(me)), every: 1, ..Telling::default() };
            t.parted = Some((Frame(100), [(k(other), (Frame(0), Short([9; 16])))].into()));
            t.count_since(k(other), Frame(450 + u64::from(me)), false);
            t.count_since(k(other), Frame(452), true);
            t.acted = of(other, 101, 800, but);
            t.acts_were((Frame(500), Frame(7_700)), &of(other, 101, 500, but), BTreeMap::new(), &ends);
            t.anew.values_mut().for_each(|a| a.together = true);
            t
        };
        // 150 is the 8th of them.
        let (mut a, mut b) = (one(1, 2, 0), one(2, 1, 150));
        assert!(b.goes_on_from(Frame(500)));
        b.acts_were((Frame(700), Frame(7_900)), &of(1, 507, 700, 0), BTreeMap::new(), &ends);
        for trims in [false, true] {
            if trims {
                [&mut a, &mut b].into_iter().for_each(|t| t.trim(Frame(750), Frame(0), &ends, |_| true));
            }
            for f in [760, 800, 5_000] {
                assert_eq!(a.acts_sum(&k(2), Frame(f), &ends), b.acts_sum(&k(1), Frame(f), &ends), "at {f}, {trims}");
            }
        }
    }

    /// (Case 12, batch 460) Of frames far back only a few are kept. What was near then goes by the last one before, and if it finds nothing there by an earlier one, else by the first after. Red with
    /// just that frame asked for.
    #[test]
    fn what_was_near_goes_by_the_last_frame_that_is_kept() {
        let mut t = Telling { me: Some(k(1)), ..Telling::default() };
        t.near = [60, 120, 600].map(|f| (Frame(f), Near { whole: f != 120, ..Near::default() })).into();
        let of = |t: &Telling, at: u64| t.near_before(Frame(at), |n| n.whole.then_some(())).map(|(f, ())| f.0);
        assert_eq!([130, 121, 60, 30, 601, 9_000].map(|at| of(&t, at)), [60, 60, 60, 60, 600, 600].map(Some));
        t.near.clear();
        assert_eq!(of(&t, 130), None);
    }

    /// (@chunks-reviewer) Who had been there how long is looked up once, as something of it is first heard. Later only frames are kept in which it wasn't there yet, or lay elsewhere: that
    /// changes nothing. Whoever says something of it only then is looked up then. Red with it looked up each time.
    #[test]
    fn who_was_there_longest_stays_as_it_was_first_looked_up() {
        let (at, x) = (Frame(1_030), ObjectId::from_u128(7));
        let said = |n: u8| Said { hash: Hash([n; 32]), open: false, large: false };
        let mut t = Telling { me: Some(k(1)), ..Telling::default() };
        t.heard.insert((at, x), [(k(2), said(2)), (k(3), said(3))].into());
        let first = (Frame(1_029), BTreeMap::from([(k(2), Some(Frame(900))), (k(3), Some(Frame(0)))]));
        t.there.insert((at, x), first.clone());
        t.near.insert(Frame(960), Near::default());
        t.note_since(at, x);
        assert_eq!(t.there.get(&(at, x)), Some(&first));
        // Of what is found nowhere nothing is remembered: it may be found once more is here.
        t.heard.insert((Frame(1_040), x), [(k(2), said(2))].into());
        t.note_since(Frame(1_040), x);
        assert_eq!(t.there.len(), 1);
    }

    /// (Case 12) Of three who say something of one thing, whoever has been there longest is heard first, whatever their keys are; a guess comes last, and so does whoever isn't there. Where that
    /// is alike the lot decides, so nobody has the edge for good. Red with the order of the keys.
    #[test]
    fn whoever_has_been_there_longest_is_heard_first() {
        let who = [1u8, 2, 3, 4].map(|n| MemberKey([n; 32]));
        let thing = (Frame(700), ObjectId::from_u128(7));
        let said = |open: bool| Said { hash: Hash::ZERO, open, large: false };
        let all = [(who[0], said(false)), (who[1], said(false)), (who[2], said(false)), (who[3], said(true))];
        let order = |since: [Option<u64>; 4]| -> Vec<u8> {
            let of = |m: &MemberKey| since[usize::from(m.0[0]) - 1].map(Frame);
            in_order(thing, all.iter().map(|(m, s)| (m, s)), of).iter().map(|(m, _)| m.0[0]).collect()
        };
        assert_eq!(order([Some(620), Some(406), Some(0), Some(0)]), [3, 2, 1, 4]);
        // Where that is alike the lot decides, one by one.
        let lot = |among: &[u8]| -> Vec<u8> {
            let mut left: Vec<MemberKey> = among.iter().map(|n| who[usize::from(*n) - 1]).collect();
            let mut out = Vec::new();
            while let Some(m) = pe_seams::tie::whose(thing.0, Some(thing.1), left.iter().copied()) {
                left.retain(|x| *x != m);
                out.push(m.0[0]);
            }
            out
        };
        assert_eq!(order([Some(5); 4]), [&lot(&[1, 2, 3])[..], &[4]].concat());
        assert_eq!(order([None, Some(9), Some(9), None]), [&lot(&[2, 3])[..], &[1, 4]].concat());
    }

    /// (@chunks-reviewer) Whether this player has a thing for certain as of a frame isn't told by the kept state alone, which may be from before that frame: a guess since that frame or an earlier one
    /// shows in the world as it is now. One since a later frame changes nothing. Red with only the kept state asked: a word on it counts, and it stays a guess for good.
    #[test]
    fn what_became_a_guess_since_the_kept_state_is_not_certain() {
        use super::super::joined::tests::{BOX, given, two_boxes};
        let mut r = two_boxes((1.0, 0.25), (3.0, 0.25));
        let a = given(&mut r, [BOX], &BTreeSet::new());
        assert!(a.image.objects().any(|x| x == BOX) && r.ring.at_or_before(a.at).is_some());
        assert!(r.is_all_certain(&a));
        for (since, certain) in [(a.at.next(), true), (a.at, false), (Frame(a.at.0 - 1), false)] {
            r.world.world_mut().mark_open([BOX], since);
            assert_eq!(r.is_all_certain(&a), certain, "a guess since {since:?}, asked as of {:?}", a.at);
        }
    }

    /// (@chunks-reviewer) This player's body is a guess for them, and somebody has it 24 m further on, where they last saw it. As a guess that doesn't go in as long as this player is alone where they are: they
    /// would go on from there, and it would be told as their own version. It does if they have it for certain, and if the two are in one place. Red without the first.
    #[test]
    fn somebody_s_guess_of_one_s_own_body_goes_in_only_beside_them() {
        use super::super::joined::tests::{BODY, BOX, part, two_boxes};
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        let keys = TestKeys::new(5, 2);
        let (at, up_to) = (Frame(60), 66);
        // This player signed to be in the first cell, and the other one so many cells further on. Each is present in those next to theirs, too.
        let scene_of = |x: f64, cells: f64, guess: bool, who: &[usize]| {
            let mut r = two_boxes((x, 0.25), (x + 3.0, 0.25));
            let w = r.world.part_world_mut().expect("a part");
            (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDITOR | pe_world::perm::ADMIN));
            w.hold_all(Frame(0));
            r.tell_others(keys.key(0), 60);
            let there =
                [0.0, cells].map(|n| Pos::ORIGIN.checked_add(Offset([n * 32.0 + 16.3, 1.0, 16.3])).expect("in range"));
            let stands: Vec<_> = who
                .iter()
                .map(|&i| {
                    let centres =
                        pe_seams::presence::Centres::of(there[i], pe_seams::presence::ORDINARY).expect("a place");
                    let input = pe_world::Input::Present { centres, jumps: false, angle: None };
                    EntryBuilder::new(&keys, i).next(pe_seams::Class::Input, Frame(30), input.encode().into())
                })
                .collect();
            for f in 30..up_to {
                // From before that frame on, or the state of it would have it for certain.
                if f == 50 && guess {
                    r.world.world_mut().mark_open([BODY], Frame(f));
                }
                if f == at.0 {
                    r.keyframe(at);
                }
                r.step(&if f == 30 { stands.iter().collect::<Vec<_>>() } else { vec![] }, true);
            }
            r
        };
        let scene = |x, cells, guess| scene_of(x, cells, guess, &[0, 1]);
        for (cells, open, goes_in) in [(2.0, true, false), (2.0, false, true), (1.0, true, true)] {
            let how = format!("{cells} cells away, a guess: {open}");
            let (mut r, theirs) = (scene(16.3, cells, true), scene(40.3, cells, false));
            assert!(part(&r).open().things.contains_key(&BODY), "{how}: it tests nothing");
            let alone = if cells > 1.0 { OwnBody::Of } else { OwnBody::Among }(keys.key(0));
            assert_eq!(r.is_own_body(BODY, at), alone, "{how}");
            let a = theirs.things_at(at, [BODY]).expect("it is kept");
            let state: Arc<[u8]> = [&[THINGS], &a.to_bytes().expect("sound")[..]].concat().into();
            let said = Some(Said { hash: state_hash(&state), open, large: false });
            let told = Told { at, what: BODY, said, state: Some(state), leap: None, apart: false };
            assert_eq!(r.hear_all(keys.key(1), None, vec![told]), Ok(()), "{how}");
            assert_eq!(r.telling.taken.contains_key(&(at, BODY)), goes_in, "{how}");
        }
        // What this machine can't tell it leaves to the others, and doesn't take for a thing like any other: a body that isn't here, and any while nothing is known of who was where (@chunks-reviewer).
        let mut r = scene(16.3, 2.0, true);
        let gone = ObjectId::body(pe_world::preset::m1_line(), keys.key(1), 0, Frame(9));
        assert_eq!(
            [BODY, BOX, gone].map(|x| r.is_own_body(x, at)),
            [OwnBody::Of(keys.key(0)), OwnBody::No, OwnBody::Unknown]
        );
        // Their part had ended by then: it is like any other thing, also if nothing is known of who was where. Not if it ended only later, nor once they are back.
        let ended = |r: &ReplicaImpl<crate::PeWorld>, last: u64, again: Option<u64>| {
            let gap = Gap { begun: Frame(last), last: Frame(last), again: again.map(Frame) };
            r.cells.arrivals.set_ends([(keys.key(0), gap)].into_iter().collect());
            r.is_own_body(BODY, at)
        };
        assert_eq!(ended(&r, 40, None), OwnBody::Among(keys.key(0)));
        assert_eq!([ended(&r, 40, Some(50)), ended(&r, 63, None)], [OwnBody::Of(keys.key(0)); 2]);
        r.telling.near.clear();
        assert_eq!(ended(&r, 40, None), OwnBody::Among(keys.key(0)));
        assert_eq!(ended(&r, 40, Some(50)), OwnBody::Unknown);
        // They count again by then and haven't arrived yet, or never have: they were nowhere, and that is known.
        let mut away = scene_of(16.3, 2.0, true, &[1]);
        assert_eq!(ended(&away, 40, Some(50)), OwnBody::Among(keys.key(0)));
        away.cells.arrivals.set_ends(Ends::default());
        assert_eq!(away.is_own_body(BODY, at), OwnBody::Among(keys.key(0)));
        away.telling.near.clear();
        assert_eq!(away.is_own_body(BODY, at), OwnBody::Unknown);
        r.cells.arrivals.set_ends(Ends::default());
        assert_eq!([BODY, BOX, gone].map(|x| r.is_own_body(x, at)), [OwnBody::Unknown, OwnBody::No, OwnBody::Unknown]);
    }

    /// The state of a word comes only after its frame would have been let go of. The two hashes are alike all the same, then and later on.
    /// Red with the word let go of before: it is in the teller's for good, and never in the other's.
    #[test]
    fn a_word_whose_state_comes_late_is_kept_until_then() {
        let mut teller = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
        let mut hearer = Telling { me: Some(k(2)), every: 1, ..Telling::default() };
        let ends = Ends::default();
        let state: Arc<[u8]> = Arc::from([]);
        let hash = |f: u64| Hash([f as u8; 32]);
        for f in [10, 20, 30] {
            let (at, what) = (Frame(f), oid(1));
            let state = Arc::clone(&state);
            let tell = Tell {
                at,
                what,
                who: vec![k(2)],
                asked: vec![],
                open: false,
                speaks: true,
                hash: hash(f),
                state,
                leap: None,
            };
            hearer.heard.insert((at, what), [(k(1), tell.said())].into());
            teller.says(tell);
            if f != 20 {
                hearer.states.insert(hash(f), (at, state_of(&teller, at)));
            }
        }
        let alike = |teller: &Telling, hearer: &Telling| {
            teller.told_sum(&k(2), Frame(40), &ends) == hearer.got_sum(&k(1), Frame(40), &ends)
        };
        [&mut teller, &mut hearer].into_iter().for_each(|t| t.trim(Frame(25), Frame(0), &ends, |_| true));
        assert!(!alike(&teller, &hearer) && hearer.heard.len() == 2, "it is waited for");
        hearer.states.insert(hash(20), (Frame(20), state));
        assert!(alike(&teller, &hearer));
        [&mut teller, &mut hearer].into_iter().for_each(|t| t.trim(Frame(35), Frame(0), &ends, |_| true));
        assert!(alike(&teller, &hearer) && hearer.heard.is_empty());
    }

    /// The state never comes, and the word doesn't count any more: whoever told it has left, which is known still or was let go
    /// of already, or so has this machine's player, or the two were apart and count anew. Then nothing old is kept for it. As
    /// long as it counts, it is. Red with each of the four waited for.
    #[test]
    fn a_word_that_no_longer_counts_is_not_waited_for() {
        let gap = Gap { begun: Frame(22), last: Frame(21), again: None };
        let left = |m: u8| [(k(m), gap)].into_iter().collect::<Ends>();
        type Change = fn(&mut Telling);
        let cases: [(Ends, Change, bool); 5] = [
            (Ends::default(), |_| (), true),
            (left(1), |_| (), false),
            (left(2), |_| (), false),
            (Ends::default(), |t| t.has_ended(k(1), Gap { begun: Frame(22), last: Frame(21), again: None }), false),
            (Ends::default(), |t| t.count_since(k(1), Frame(25), true), false),
        ];
        for (i, (ends, change, waits)) in cases.into_iter().enumerate() {
            let mut t = Telling { me: Some(k(2)), every: 1, ..Telling::default() };
            for f in [10, 20, 30] {
                let (at, what, state) = (Frame(f), oid(1), Arc::<[u8]>::from([]));
                let hash = Hash([f as u8; 32]);
                let tell = Tell {
                    at,
                    what,
                    who: vec![k(1)],
                    asked: vec![],
                    open: false,
                    speaks: true,
                    hash,
                    state,
                    leap: None,
                };
                t.heard.insert((at, what), [(k(1), tell.said())].into());
                if f != 20 {
                    t.states.insert(hash, (at, Arc::clone(&tell.state)));
                }
                t.says(tell);
            }
            change(&mut t);
            if let Some(a) = t.anew.get_mut(&k(1)) {
                a.together = true;
            }
            t.trim(Frame(28), Frame(0), &ends, |_| true);
            let kept = [t.heard.len(), t.tells.len(), t.states.len()];
            assert_eq!(kept, if waits { [2, 2, 1] } else { [1, 1, 1] }, "case {i}");
            assert_eq!(t.ended.len(), 0, "case {i}");
        }
    }

    /// Something is told from afar where nobody is who had it, whether somebody is there or not. Whoever had it for sure tells it, and
    /// only if there are none whoever had its place at all. Red with it told from afar only where nobody is, and with those who
    /// had its place at all always.
    #[test]
    fn those_who_had_it_tell_it_where_none_of_them_is() {
        let p = |of: &[usize]| of.iter().copied().collect::<Players>();
        for (there, long, had, tell) in [
            (p(&[]), p(&[0]), p(&[0, 1]), Some(p(&[0]))),
            (p(&[2]), p(&[0]), p(&[0, 1]), Some(p(&[0]))),
            (p(&[1]), p(&[0]), p(&[0, 1]), Some(p(&[0]))),
            (p(&[2]), p(&[]), p(&[1]), Some(p(&[1]))),
            (p(&[1]), p(&[]), p(&[1]), None),
            (p(&[0, 2]), p(&[0]), p(&[0, 1]), None),
            (p(&[2]), p(&[]), p(&[]), None),
        ] {
            assert_eq!(from_afar(there, long, had), tell, "{there:?} {long:?} {had:?}");
        }
    }

    /// A box that is put 0.07 m farther in each frame is looked at from the second frame on, though it lies in the same cell all along.
    /// Red with its place a frame ago compared with: it is never looked at.
    #[test]
    fn what_is_put_a_little_farther_each_frame_is_looked_at() {
        use pe_world::components::{Collider, RigidBody};
        let mut w = World::new(1, pe_world::BlobStore::default());
        w.create(oid(1), None, k(1), pe_world::GENESIS).expect("made");
        w.insert(oid(1), RigidBody::default()).expect("a body");
        w.insert(oid(1), Collider::default()).expect("a shape");
        let mut put = |x: f64| {
            let at = Pos::ORIGIN.checked_add(pe_seams::Offset([x, 16.0, 16.0])).expect("in range");
            w.insert(oid(1), pe_sim::Transform::at(at)).expect("placed");
            w.places().clone()
        };
        let mut base = Near { places: put(10.0), ..Near::default() };
        base.put(
            Frame(0),
            [oid(1)].into(),
            BTreeSet::new(),
            Bunch::default(),
            [Players::NONE; 2],
            [Vec::new(), Vec::new()],
        );
        let mut looked = Vec::new();
        for n in 1..=4 {
            let now = put(10.0 + 0.07 * f64::from(n));
            assert_eq!(now.cell(oid(1)), base.cell(oid(1)), "it stays in its cell");
            looked.push(was_put(&base, &now, oid(1)));
            base.places = now;
        }
        assert_eq!(looked, [false, true, true, true]);
    }

    /// A lamp without a body, 5 cm in size, with somebody beside it. Where everybody holds the whole domain, somebody who stands 10 m away needs it as well: they take it for right.
    /// Somebody 40 m away doesn't. Where places can be missing only the first one does. Red with it needed only by whoever has its place in range.
    #[test]
    fn what_has_no_body_is_needed_beside_its_place_too() {
        use pe_seams::presence::{Centres, ORDINARY, Reach};
        use pe_world::components::{Collider, SimSize};
        let at = |x: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, 16.0, 16.0])).expect("in range");
        let mut w = World::new(1, pe_world::BlobStore::default());
        w.create(oid(1), None, k(1), pe_world::GENESIS).expect("made");
        w.insert(oid(1), Collider::default()).expect("a shape");
        w.insert(oid(1), pe_sim::Transform { scale: [0.05; 3], ..pe_sim::Transform::at(at(100.0)) }).expect("placed");
        // Without that it counts as being as large as what an ordinary player has, and all three have it in range.
        w.insert(oid(1), SimSize { metres: 0.05 }).expect("sized");
        let mut present = Presences::default();
        present.set_reach(Reach::Cells(2), [], Frame(0));
        for (who, x) in [(1, 100.0), (2, 110.0), (3, 140.0)] {
            let centres = Centres::of(at(x), ORDINARY - 7).expect("a place");
            present.sign(k(who), centres, true, Frame(5), 60).expect("signed");
        }
        let mut roll = Roll::default();
        assert!(roll.take_in(&present));
        let mut near = Near { places: w.places().clone(), present, ..Near::default() };
        let one = |n: u8| Players::one(roll.place(&k(n)).expect("a place"));
        assert_eq!(near.needs(oid(1), &roll, None), Some(one(1)));
        near.whole = true;
        assert_eq!(near.needs(oid(1), &roll, None), Some(one(1) | one(2)));
    }

    fn state_of(t: &Telling, at: Frame) -> Arc<[u8]> {
        Arc::clone(&t.tells[&at][0].state)
    }

    /// A wall near two groups that come to somebody in the same frame is told to them once, and to whoever only one of the two comes
    /// to as well. Red without [`once_each`]: twice, which their running hash of what they got doesn't have.
    #[test]
    fn what_is_near_two_groups_is_told_once() {
        let due = |ids: &[u64], who: &[u8], speaks| Due {
            ids: ids.iter().map(|&x| oid(x)).collect(),
            who: who.iter().map(|&m| k(m)).collect(),
            speaks,
            leap: None,
            before: None,
            edit: None,
            part: None,
        };
        let all = vec![due(&[2, 5], &[1], false), due(&[9], &[1, 2], false), due(&[9], &[2, 3], true)];
        let all: Vec<_> = once_each(all).into_iter().map(|d| (d.ids, d.who, d.speaks)).collect();
        let want = [(vec![oid(2), oid(5)], vec![k(1)], false), (vec![oid(9)], vec![k(1), k(2), k(3)], true)];
        assert_eq!(all, want);
    }

    /// Two are apart from frame 100 on. Neither gets what the other tells then, but the entries both were to have both work in afterwards.
    /// Each hears the other again at another frame, and names that one, then the later of the two. From there on what one told
    /// is what the other got, however much each let go of meanwhile, and the entries' hash is the same too. Red with what counts
    /// from a frame on let go of before the other has named it.
    #[test]
    fn what_two_tell_each_other_counts_from_where_both_say_after_a_time_apart() {
        for seed in 0..40u64 {
            let mut x = 11 + 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(seed + 1);
            let mut next = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let (mine, theirs) = (Frame(180 + next(60)), Frame(180 + next(60)));
            let (later, named) = (mine.max(theirs), 260 + next(30));
            let ends = Ends::default();
            let mut teller = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
            let mut hearer = Telling { me: Some(k(2)), every: 1, ..Telling::default() };
            for at in (0..400).map(Frame) {
                if next(3) == 0 {
                    let (what, hash) = (oid(1), Hash([next(200) as u8; 32]));
                    let tell = Tell {
                        at,
                        what,
                        who: vec![k(2)],
                        asked: vec![],
                        open: false,
                        speaks: false,
                        hash,
                        state: Arc::from([]),
                        leap: None,
                    };
                    if at < Frame(100) || at >= theirs.min(mine) {
                        hearer.states.insert(hash, (at, Arc::clone(&tell.state)));
                        hearer.heard.insert((at, what), [(k(1), tell.said())].into());
                    }
                    teller.says(tell);
                    teller.acted.insert(at, [(k(2), hash)].into());
                    hearer.acted.insert(at, [(k(1), hash)].into());
                }
                if at == mine {
                    teller.count_since(k(2), mine, false);
                }
                if at == theirs {
                    hearer.count_since(k(1), theirs, false);
                }
                let since = |t: &Telling, who: u8| t.sums_at(&k(who), at, &ends).since;
                if at == Frame(250) {
                    assert_eq!((since(&teller, 2), since(&hearer, 1)), (mine, theirs));
                }
                if at == Frame(named) {
                    teller.count_since(k(2), since(&hearer, 1), true);
                    hearer.count_since(k(1), since(&teller, 2), true);
                    teller.count_since(k(2), since(&hearer, 1), true);
                    assert_eq!((since(&teller, 2), since(&hearer, 1)), (later, later), "seed {seed}");
                }
                if at == Frame(320) {
                    // Put together, it is stepped again from there on, and one of the tells is another.
                    let told = teller.tells.range(later..).next().map(|(f, v)| (*f, v[0].clone()));
                    let (f, tell) = told.expect("nothing of it is let go of before");
                    let tell = Tell { hash: Hash([201; 32]), ..tell };
                    hearer.states.insert(tell.hash, (f, Arc::clone(&tell.state)));
                    hearer.heard.insert((f, tell.what), [(k(1), tell.said())].into());
                    teller.says(tell);
                    [&mut teller, &mut hearer]
                        .into_iter()
                        .for_each(|t| t.anew.values_mut().for_each(|a| a.together = true));
                }
                for t in [&mut teller, &mut hearer] {
                    if next(20) == 0 {
                        t.trim(Frame(at.0.saturating_sub(next(60))), Frame(0), &ends, |_| true);
                    }
                }
                if at.0 < 100 || at.0 >= named {
                    let acts = teller.acts_sum(&k(2), at, &ends);
                    assert_eq!(acts, hearer.acts_sum(&k(1), at, &ends), "seed {seed}, {at:?}");
                    let sums = (teller.told_sum(&k(2), at, &ends), hearer.got_sum(&k(1), at, &ends));
                    assert_eq!(sums.0, sums.1, "seed {seed}, {at:?}");
                }
            }
            assert!(teller.tells.len() < 130, "it lets go again: {}", teller.tells.len());
        }
    }

    /// The live line and a copy began with the same places. What one of them gave beyond that holds; where they gave the same
    /// place to two players, or the copy gave all of them anew, nobody is told by an old one: the live line's near frames go,
    /// and what it decided of an action is for everybody. Red with the copy's places always taken as they are.
    #[test]
    fn a_copy_that_gave_other_places_voids_what_was_noted_by_the_old_ones() {
        let there = |who: &[u8]| Presences::of_everything(who.iter().map(|n| k(*n)));
        let live = || {
            let mut t = Telling { me: Some(k(1)), every: 1, ..Telling::default() };
            assert!(t.roll.take_in(&there(&[1, 2])));
            t.near = [5, 10].map(|f| (Frame(f), Near::default())).into();
            t
        };
        // Who is new to the live line, and to the copy, and which places hold then.
        #[allow(clippy::type_complexity)]
        let cases: [(&[u8], &[u8], bool, &[u8]); 3] = [
            (&[1, 2], &[1, 2, 3], false, &[1, 2, 3]),
            (&[1, 2, 3], &[1, 2], false, &[1, 2, 3]),
            (&[1, 2, 3], &[1, 2, 4], true, &[1, 2, 4]),
        ];
        for (more, copys, voids, holds) in cases {
            let mut t = live();
            let mut copy = t.for_copy(Frame(10));
            assert!(t.roll.take_in(&there(more)) && copy.roll.take_in(&there(copys)));
            t.take_over(Frame(10), Some(copy));
            assert_eq!(t.near.contains_key(&Frame(5)), !voids, "{more:?}, {copys:?}");
            let places = holds.iter().map(|n| t.roll.place(&k(*n))).collect::<Vec<_>>();
            assert_eq!(places, (0..holds.len()).map(Some).collect::<Vec<_>>(), "{more:?}, {copys:?}");
        }
        // More than there are places for: the copy gives all of them anew.
        let mut t = live();
        let mut copy = t.for_copy(Frame(10));
        let all: Vec<u8> = (3..=70).collect();
        assert!(!copy.roll.take_in(&there(&all)));
        copy.places_anew();
        t.take_over(Frame(10), Some(copy));
        assert!(t.near.is_empty() && t.roll.place(&k(3)) == Some(0));
    }

    /// A session goes over to a range while a copy steps: the copy gets there first, and the live line goes on with its history. From
    /// then on it states its part as the copy did, with everything the copy noted. Red with the copy's word on that left out.
    #[test]
    fn a_copy_that_came_first_to_where_places_count_hands_that_on() {
        let mut t = Telling::default();
        let mut copy = t.for_copy(Frame(10));
        (copy.me, copy.every, copy.loads_for) = (Some(k(1)), 5, 240);
        copy.near = [12, 15].map(|f| (Frame(f), Near::default())).into();
        copy.acted.insert(Frame(13), [(k(2), Hash([7; 32]))].into());
        t.take_over(Frame(10), Some(copy));
        assert_eq!((t.me, t.every, t.loads_for, t.copy), (Some(k(1)), 5, 240, false));
        assert_eq!(t.near.keys().copied().collect::<Vec<_>>(), [Frame(12), Frame(15)]);
        assert!(t.acted.contains_key(&Frame(13)), "what was done in between counts");
    }

    fn oid(n: u64) -> ObjectId {
        ObjectId::from_u128(n.into())
    }
}
