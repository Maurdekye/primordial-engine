//! (Regions, step 4) What the replica does where two sides of a session that didn't hear each other are put together: it says what it
//! noted and gives its history, works out what both did something in, and puts the result into its world. When any of that happens
//! is pe-diverge's to say (its `course`), and who is asked is the driver's.
//!
//! What it hands out for a thread of its own is opaque here ([`Own`], [`Together`]): it is the replica's, and only goes back to it.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::agree::ChainHead;
use crate::noted::{Made, Noted};
use crate::presence::Trail;
use crate::{CellKey, EntryRef, EntrySource, Frame, Hash, MemberKey, ObjectId, SignedEntry, StateToSave};

/// A cube, and whether all that lies in it is meant.
pub type Cube = (CellKey, bool);

/// This machine's own world up to a frame, still to be stepped there.
pub struct Own(pub Box<dyn Any + Send>);

/// The two sides' world at a frame.
pub struct Together(pub Box<dyn Any + Send>);

/// What one side has of some places, to be kept: a world and its physics with nothing in it but what lies there, whole things and whole
/// groups.
pub struct Version {
    pub state: StateToSave,
    /// What lay there as the two parted and is no more.
    pub removed: Vec<ObjectId>,
}

/// A place as somebody kept it, from the domain's file or another member, in which time has stood still since: what
/// [`crate::BuildPlace`] makes ([`crate::Sealed`]). All its cells were come to at the same frame.
#[derive(Clone)]
pub struct Copied(pub Arc<dyn Any + Send + Sync>);

impl std::fmt::Debug for Copied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Copied")
    }
}

/// Whether a cube that came to a player as of a frame is still the newest there is of it at the start of a later one
/// ([`crate::presence::Trail::is_newest`]): what lies in memory may be from before somebody else was there. Without anybody to ask it always is.
#[derive(Clone, Default)]
pub struct Newest(Option<Arc<IsNewest>>);

type IsNewest = dyn Fn(&Cube, Frame, Frame) -> bool + Send + Sync;

impl Newest {
    pub fn by(is: impl Fn(&Cube, Frame, Frame) -> bool + Send + Sync + 'static) -> Newest {
        Newest(Some(Arc::new(is)))
    }

    pub fn is(&self, cube: &Cube, since: Frame, at: Frame) -> bool {
        self.0.as_ref().is_none_or(|is| is(cube, since, at))
    }
}

impl std::fmt::Debug for Newest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Newest(asks)" } else { "Newest(always)" })
    }
}

/// How long after a joining went in, in seconds, it may still come to light that something of it reached a place here: then it goes in once more.
/// Until then the places that were worked out for it are part of what two compare of their actions.
pub const LATE_S: u64 = 120;

/// What a place begins with that one side or both used, or put something into, without having its real state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Begins {
    /// What this side has of it first: 0 for this machine's, 1 for the other.
    Of(usize),
    /// Nothing: so both began it.
    Empty,
    /// What anybody has of it first. If nobody has any of it, it isn't here afterwards either, and what went there waits in it.
    Any,
}

/// What is to be worked out in a small world.
#[derive(Clone, Debug, Default)]
pub struct ToWorkOut {
    pub me: MemberKey,
    /// The first frame the two sides don't share, or an earlier one, and up to which frame it goes.
    pub apart: Frame,
    pub until: Frame,
    /// The cells, each from which frame on.
    pub cells: BTreeMap<CellKey, Frame>,
    /// Up to `apart` only this machine's own history has all that was done: the other side lacks something from before that. So the cells that are
    /// worked out begin with this one's states alone, those that come in later too: what the other one noted says nothing of the time before.
    pub own_only: bool,
    /// Cells of which only one side has the right history: 0 for this machine's, 1 for the other.
    pub right: BTreeMap<CellKey, usize>,
    /// What came and went of what guests made on both ([`crate::noted::made_on_both`]).
    pub made: BTreeMap<Frame, Vec<Made>>,
    /// What the other side noted.
    pub theirs: Noted,
    /// The real state of places among `cells` that were used without it: they begin with that, each at exactly the frame it is named with.
    pub copies: Vec<Copied>,
    /// Those of `cells` that weren't there with their real state on both sides, and of which no copy is here.
    pub begun: BTreeMap<CellKey, Begins>,
    /// Those of `cells` that this machine works out for everybody, whether it has them or not: nobody else does, so what came of them has to go into its world.
    pub for_all: BTreeSet<CellKey>,
    /// These edits count for nothing. Then there is one side only, this machine's own history, and what it is without them is worked out
    /// ([`Returns::left_by`]).
    pub without: BTreeSet<EntryRef>,
    /// It went in already as of `until`: this machine's own history is the one from before ([`Returns::forget_before`]).
    pub anew: bool,
    /// Both sides' actions from the last kept state before `apart` on, by frame and in the agreed order.
    pub entries: BTreeMap<Frame, Vec<SignedEntry>>,
    /// Of this machine's own history: a place in memory that somebody else had later is none that counts.
    pub newest: Newest,
}

/// What some edits left in this machine's history, to be worked out without them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Left {
    /// The cells they did something in, each from the frame of the first on, and those that something went to that is there only by them. Empty if they did nothing here: then something they set going
    /// elsewhere may still have come here.
    pub cells: BTreeMap<CellKey, Frame>,
    /// Those of them that came here only later, with what the edits had done there: nothing here says what they were without.
    pub came_later: BTreeSet<CellKey>,
    /// What came and went of what guests made since the first of them, in the whole domain, but for what came of these edits.
    pub made: BTreeMap<Frame, Vec<Made>>,
}

/// Disputed places that something went between while they were worked out, and the other places that anything of theirs left or came to, at any
/// frame from the parting on: whoever has one of those needs what came of all the disputed ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reached {
    pub disputed: BTreeSet<CellKey>,
    pub reached: BTreeSet<CellKey>,
}

/// Somebody gave up working out what two sides did in the same places: the version of the giver's side stays in `cells`, all of which they have. Everybody
/// else fetches these from them (`pe_diverge::course`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// As of which frame it went in there.
    pub of: Frame,
    /// The first action that the two sides don't share, and whose it is: the same on every machine, whatever frame a joining goes in as of.
    pub parted: (Frame, MemberKey),
    /// The giver's side is the one that holds it. If both sides gave up, its version stays.
    pub first: bool,
    /// Who was on the other side. Of three who parted one after the other, the same action may be the first for each two of them.
    pub against: BTreeSet<MemberKey>,
    pub cells: BTreeSet<CellKey>,
}

/// Why nothing comes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// No state from before the parting is left on both sides.
    NoState,
    /// A script is in it, or came or changed meanwhile.
    Scripts,
    /// It hangs on something that nobody has.
    Open,
    /// Anything else: a history that doesn't go with this one, or something the physics refused.
    Refused,
}

/// How far a small world is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ran {
    /// At this frame, and it goes on.
    To(Frame),
    There,
    /// It needs more of a history to go on: places, by side, each from which frame on; and things, wherever they lay.
    Lacks {
        places: [BTreeMap<Cube, Frame>; 2],
        things: BTreeSet<ObjectId>,
    },
    /// It can only begin with this machine's own states ([`ToWorkOut::own_only`]), and none that the other side has too has these places. Or something in them is a guess for everybody whose states are here,
    /// and nothing in a small world would end that. Nothing comes of it as it is: they are for somebody else to work out.
    CantBegin(BTreeSet<CellKey>),
}

/// A small world, on whatever thread.
pub trait WorksOut: Send {
    /// More of the history of `side`, as [`Returns::give_past`] gave it. `None`: nobody has any of what it lacks.
    fn give(&mut self, side: usize, bytes: Option<&[u8]>) -> Result<(), Failed>;
    /// Steps on by at most `frames`.
    fn run(&mut self, frames: u64) -> Result<Ran, Failed>;
    /// Once it is there: what came of it goes into this machine's own world of that frame. `fetch`: the places here that somebody else
    /// has right. `gone`: things that are somewhere else by the version that stays of a place they lay in: they come from there with it, or not at
    /// all.
    fn put_together(
        &mut self,
        own: Own,
        fetch: &BTreeSet<CellKey>,
        gone: &BTreeSet<ObjectId>,
    ) -> Result<Together, Failed>;
    /// After [`Self::put_together`] found something that is still a guess: the places of this world where such a thing has been that was one before it began, but for those in `fetch`. Without them it may go in.
    fn guesses_from_before(&self, fetch: &BTreeSet<CellKey>) -> BTreeSet<CellKey> {
        let _ = fetch;
        BTreeSet::new()
    }
    /// Once it is there: the cells it worked out, each with the hash of what lies in it. Whoever else worked one out has to have the same.
    fn worked(&self) -> BTreeMap<CellKey, Hash>;
    /// Once it is there: all cells that each thing lay in that moved or changed in it, on either side or now, from the parting on.
    fn went(&self) -> Vec<BTreeSet<CellKey>>;
    /// Once it is there: how many of this member's own actions did something as long as its side was alone, and do nothing with what the other
    /// side did.
    fn lost(&self) -> usize;
    /// Once it is there: what either side changed on things in a place that both had begun, and that isn't in it: by whom, and on which thing.
    fn dropped(&self) -> Vec<(MemberKey, ObjectId)> {
        Vec::new()
    }
    /// Once it is there: the cells that nobody who was asked had as they were at its beginning. What went to one waits in it, as in one that nobody has.
    /// Whoever got an answer began with something else there.
    fn nobody_had(&self) -> BTreeSet<CellKey> {
        BTreeSet::new()
    }
    /// The cells in which that lies now which came in from outside while it was stepped.
    fn joined(&self) -> BTreeSet<CellKey>;
    /// What lies in `cells` as far as it has come.
    fn version(&mut self, cells: &[CellKey]) -> Option<Version>;
}

/// Gathers a history ([`Returns::gives_past`]).
pub type GivesPast = Box<dyn FnOnce() -> Option<Vec<u8>> + Send>;

/// The places for which nothing counts that came from others since the frame as of which a return goes in ([`Returns::go_on`]).
#[derive(Clone, Copy, Debug)]
pub struct LeavesOut<'a> {
    /// The first time these are all of its places, also those that are fetched: whoever told of one of them between that frame and now had their own side's world. Once more only those that are here, and
    /// right, from its frame on until now.
    pub cells: &'a BTreeSet<CellKey>,
    /// It is done once more. Then what came of any other place that is here takes the place of what it makes of it.
    pub once_more: bool,
}

/// ([Module docs](self)) `None` from a replica of a world that is there whole for everybody ([`crate::Replica::returns`]).
pub trait Returns {
    /// The first frame that somebody who fell silent and this side don't share, until [`Self::together`].
    fn apart(&self) -> Option<Frame>;
    /// The frame that this machine's world has come to: from there on it knows nothing yet.
    fn reached(&self) -> Frame;
    /// Whether frames that were stepped already are to be stepped again, or are being so beside the running world.
    fn steps_again(&self) -> bool;
    /// What this side noted from `from` on, in the form in which it goes to the others. `side`: its players. `None` while it can't say. With nobody
    /// apart from it nothing is noted, and that is what it says ([`Noted::NEVER`]).
    fn noted(&self, from: Frame, side: &BTreeSet<MemberKey>) -> Option<Noted>;
    /// Of somebody whose notes nobody gives: all where they were from `from` on, by their own actions `acts` that are held back here, in the order of
    /// their chain, and by what is in `known`: where everybody was whose actions have an effect here. It names more than there was: whatever lies
    /// there may have changed.
    fn where_they_were(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], known: Option<&Trail>) -> Noted;
    /// This machine's history of `cubes` from the state at or before `from` up to `to`: of each only while `me` was present there or
    /// linked to it, or had it in memory with nobody there later. `None` if it has none, or can't say yet.
    fn give_past(&self, me: &MemberKey, cubes: &[Cube], frames: (Frame, Frame), newest: &Newest) -> Option<Vec<u8>> {
        self.gives_past(me, cubes, frames, newest)?()
    }
    /// The same, to be gathered on any thread: a history of minutes takes seconds. It is as of now, whatever this machine's world comes to
    /// meanwhile.
    fn gives_past(&self, me: &MemberKey, cubes: &[Cube], frames: (Frame, Frame), newest: &Newest) -> Option<GivesPast>;
    /// Whether this cell is here.
    fn has(&self, cell: &CellKey) -> bool;
    /// Those of `cells` that were here as of `at` with nothing in them, and are empty by now, not as a guess. It may name fewer than there are.
    fn empty_as_of(&self, cells: &BTreeSet<CellKey>, at: Frame) -> BTreeSet<CellKey> {
        let _ = (cells, at);
        BTreeSet::new()
    }
    /// A small world, with this machine's own history in it and nothing yet of the other side's.
    fn work_out(&self, what: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed>;
    /// The other side alone: as if nobody of this one had done anything since `apart`, with only their actions from there on in
    /// [`ToWorkOut::entries`]. What lies around the cells stands as it did then. For what nobody has a state of, as of a game that crashed.
    fn alone(&self, what: ToWorkOut) -> Result<Box<dyn WorksOut>, Failed>;
    /// What lies in `cells` in the running world. `apart`: when the two parted.
    fn version(&mut self, cells: &[CellKey], apart: Frame) -> Option<Version>;
    /// Whether this machine's own history can be had now: not while some of it is stepped again. It copies nothing, unlike [`Self::kept_before`] and the others.
    fn has_past(&self) -> bool;
    /// The newest kept state at or before `f`: from there on [`ToWorkOut::entries`] have to go.
    fn kept_before(&self, f: Frame) -> Option<Frame>;
    /// Those of `cells` that this machine's own history has in that state, each of the frame named with it, as nobody had them later. `anew`: as with
    /// [`ToWorkOut::anew`]. `None` if it can't say yet.
    fn begins(&self, cells: &BTreeMap<CellKey, Frame>, anew: bool, newest: &Newest) -> Option<BTreeSet<CellKey>>;
    /// This machine's world of frame `at`. To be called while `source` serves its own side's actions alone. `keep`: somebody else is still
    /// away, so the time before `at` is to become both sides' history too. `anew`: a joining went in as of `at` already and is done once more,
    /// so it is the world from before that.
    fn own_until(&self, at: Frame, source: &dyn EntrySource, keep: bool, anew: bool) -> Option<Own>;
    /// Steps it up to the present beside the running world and puts it in its place. By now `source` serves everybody's actions, and `heads`
    /// are those stamped before its frame. `reached`: where things went from the disputed places worked out in it. That goes into the hash over
    /// the actions with everybody who had one of these places too, so that nothing is compared with them until they have worked out the
    /// same. `out`: what came from others since its frame doesn't count for these places, for it may be from before. Gives its root there.
    fn go_on(
        &mut self,
        with: &Together,
        reached: &[Reached],
        out: Option<LeavesOut<'_>>,
        heads: Vec<ChainHead>,
        source: &dyn EntrySource,
    ) -> Option<Hash>;
    /// Whether that is in; `None` if it ended without.
    fn is_in(&self, root: Hash) -> Option<bool>;
    /// `who`, who had been apart, is heard again since `from`: what is told between them counts anew from there.
    fn is_heard_again(&mut self, who: MemberKey, from: Frame);
    /// This world and `who`'s are put together, and all of it has been stepped again.
    fn is_together(&mut self, who: &MemberKey);
    /// How often somebody fell silent since the first one ([`Self::shares_up_to`]).
    fn partings(&self) -> usize {
        0
    }
    /// Everybody's actions up to `at` are in this world now, and nothing of its history from before that is left. So whatever is put together from here on begins no earlier, also if somebody else fell
    /// silent before all here were one again. Not if anybody did so before `at` whom that joining didn't count: `partings` is how many it knew of.
    fn shares_up_to(&mut self, at: Frame, partings: usize) {
        let _ = (at, partings);
    }
    /// Nobody is apart from here any more: nothing is written down, and no more states are kept for it, unless [`Self::used_since`] wants it.
    fn together(&mut self);
    /// The histories from before the last joining went in aren't needed any more: until then others may ask for this side's, and it may have to
    /// be worked out once more.
    fn forget_before(&mut self);
    /// Places here are used without their real state since this frame, or no longer. From there on all is written down and states are kept, as while
    /// somebody is away, or what was done there couldn't be put on top of the real state once somebody has it.
    fn used_since(&mut self, from: Option<Frame>);
    /// An edit of this frame may still be refused for everybody, or none any more ([`Self::left_by`]). As long as that goes, all is written down
    /// from there on and states are kept, as with [`Self::used_since`]. Whoever names an earlier frame first has it stepped again once.
    fn may_leave_out_from(&mut self, from: Option<Frame>);
    /// What these edits, the first of them of frame `from`, left in the running world's history, for a small world without them
    /// ([`ToWorkOut::without`]). `None` if this machine didn't write down all since, or can't say yet.
    fn left_by(&self, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left>;
}
