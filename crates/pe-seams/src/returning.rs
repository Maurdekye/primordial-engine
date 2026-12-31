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

/// What a return doesn't have of what somebody did to a thing ([`WorksOut::dropped`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub who: MemberKey,
    pub thing: ObjectId,
    pub at: Frame,
    /// What it did to the thing, if it was done on purpose; `None` for a push, a hand or the like.
    pub edit: Option<&'static str>,
}

/// The two sides' world at a frame.
pub struct Together(pub Box<dyn Any + Send>);

/// What one side has of some places, to be kept: a world and its physics with nothing in it but what lies there, whole things and whole
/// groups.
pub struct Version {
    pub state: StateToSave,
    /// What lay there as the two parted and is no more.
    pub removed: Vec<ObjectId>,
}

/// Scripts by their assets, each with what players call it: whoever hears of one may have a world that never had it.
pub type Scripts = BTreeMap<[u8; 32], String>;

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
    pub theirs: Arc<Noted>,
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
    /// It stops ([`Failed::Open`]) once something that lies in one of `cells` has been a guess there for so many frames, from the step on in which it became one there: nothing ends that any more. `None`: it goes to the end whatever is a guess.
    pub stops_open_for: Option<u64>,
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

/// Why something is still a guess in what was worked out ([`StillOpen`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpenWhy {
    /// It was one before the small world began, on either side.
    Before,
    /// It became one while that was stepped.
    Meanwhile,
    /// It lies in a place that others give, but in this machine's own world in one that was worked out: there it can neither stay nor come.
    LiesHere,
    /// It is a place that nobody who was there has as of that frame.
    NobodyHas,
}

/// A guess in what was worked out, for which nothing of it goes in ([`Failed::Open`]).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StillOpen {
    /// `None` if it is about the place alone.
    pub id: Option<ObjectId>,
    pub lies: Option<CellKey>,
    pub since: Frame,
    pub why: OpenWhy,
    /// The places that were worked out here and that it was or lies in: without them the rest may go in.
    pub without: BTreeSet<CellKey>,
}

/// What one side has of a thing that lies in a place of a small world, at a frame up to which both did the same ([`NotThere`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideHas {
    /// The thing, in that place.
    It,
    /// The place for certain, and the thing in another one, or in none.
    Elsewhere(Option<CellKey>),
    /// The place for certain, and the thing nowhere.
    NotAtAll,
    /// The place only as a guess, or not at all. That says nothing.
    Unsure,
}

/// Something lies in a place that was worked out, and a side that has that place for certain doesn't have it there. Up to the frame at which the two parted they should have had the same. Only for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotThere {
    pub id: ObjectId,
    pub lies: CellKey,
    pub at: Frame,
    /// This player's side, and the other one.
    pub sides: [SideHas; 2],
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
    /// After [`Failed::Open`]: every guess that holds it up. `fetch`: as in [`Self::put_together`]. A place in it is never named as one to leave out: others give that already.
    fn what_is_open(&self, fetch: &BTreeSet<CellKey>) -> Vec<StillOpen> {
        let _ = fetch;
        Vec::new()
    }
    /// How this place came to count as a guess by itself, for the log.
    fn marked(&self, place: &CellKey) -> Option<String> {
        let _ = place;
        None
    }
    /// What the two sides didn't have alike before they parted, as far as it was seen ([`NotThere`]). For the log: nothing goes by it.
    fn not_there(&self) -> Vec<NotThere> {
        Vec::new()
    }
    /// Once it is there: the cells it worked out, each with the hash of what lies in it. Whoever else worked one out has to have the same.
    fn worked(&self) -> BTreeMap<CellKey, Hash>;
    /// Once it is there: all cells that each thing lay in that moved or changed in it, on either side or now, from the parting on.
    fn went(&self) -> Vec<BTreeSet<CellKey>>;
    /// Once it is there: how many of this member's own actions did something as long as its side was alone, and do nothing with what the other
    /// side did.
    fn lost(&self) -> usize;
    /// Once it is there: what either side changed on things in a place that both had begun, and that isn't in it.
    fn dropped(&self) -> Vec<LeftOut> {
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

/// A place that may be otherwise in a [`Common`] than it was at that frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OldPlace {
    pub cell: CellKey,
    /// With all that is smaller in it.
    pub within: bool,
    /// Up to which frame it was right. 0 with [`OldIs::NoFrame`].
    pub upto: Frame,
    pub is: OldIs,
}

/// What lies in such a place. Whoever steps from the state goes wrong there without noticing, so each says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OldIs {
    /// What was there up to [`OldPlace::upto`], and on top of it every edit stamped from that frame on and before the state's which that world held, and no other action. Nothing was stepped.
    Stood,
    /// Something in it was stepped on without all that others did there, or is a guess, or isn't there any more: here, or at whoever this machine got it from. It is no state of any frame.
    Unsure,
    /// Nobody knows from when it is.
    NoFrame,
}

/// The last state that both sides have, for whoever puts them together much later: this machine's whole domain as somebody gets it who starts
/// ([`crate::presence::walking::Walks::give_all`]). So it names the places that are old in it, and one starts from it as from any player's.
#[derive(Clone)]
pub struct Common {
    /// The state is the one at the start of this frame.
    pub at: Frame,
    /// The places of which it isn't certain that they are in it as they were at that frame.
    pub old: std::sync::Arc<[OldPlace]>,
    /// The oldest frame up to which one of those was right that only stood still ([`OldIs::Stood`]), or `at` if there is none: what was done since is needed for it.
    pub old_from: Frame,
    /// All of that answer, packed, on any thread: a domain takes seconds. Until then it costs only what has changed since. [`crate::presence::walking::Gave`] with its word in front:
    /// `the hash of what every part has 32 ‖ the digest of the actions 32 ‖ the hash over the bytes 32 ‖ the bytes`.
    pub pack: std::sync::Arc<dyn Fn() -> Option<Vec<u8>> + Send + Sync>,
    /// The world as whoever keeps worlds knows it ([`crate::StateToSave::world`]): for the files that it names.
    pub world: std::sync::Arc<dyn std::any::Any + Send + Sync>,
}

/// Gathers a history ([`Returns::gives_past`]).
pub type GivesPast = Box<dyn FnOnce() -> Option<Vec<u8>> + Send>;

/// Puts notes together ([`Returns::gives_noted`]).
pub type GivesNoted = Box<dyn FnOnce() -> Option<Noted> + Send>;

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
    /// Whether what was before that is something that both sides had. Not for whoever came in after it: their world begins with that of one side.
    fn shares_what_was(&self) -> bool {
        true
    }
    /// The frame that this machine's world has come to: from there on it knows nothing yet.
    fn reached(&self) -> Frame;
    /// Whether frames that were stepped already are to be stepped again, or are being so beside the running world.
    fn steps_again(&self) -> bool;
    /// The first frame from which on that may change something, if it does: up to there this machine's history stays as it is, and it can be said and given all the while. The first frame of all if it can't be told.
    fn steps_again_from(&self) -> Option<Frame> {
        self.steps_again().then_some(Frame(0))
    }
    /// What this side noted from `from` on, in the form in which it goes to the others. `side`: its players. `None` while it can't say. With nobody
    /// apart from it nothing is noted, and that is what it says ([`Noted::NEVER`]).
    fn noted(&self, from: Frame, side: &BTreeSet<MemberKey>) -> Option<Noted>;
    /// The same, to be put together on any thread, as of now: it takes the longer the longer ago `from` is.
    fn gives_noted(&self, from: Frame, side: &BTreeSet<MemberKey>) -> Option<GivesNoted> {
        let noted = self.noted(from, side)?;
        Some(Box::new(|| Some(noted)))
    }
    /// Of somebody whose notes nobody gives: all where they were from `from` on, by their own actions `acts` that are held back here, in the order of
    /// their chain, and by what is in `known`: where everybody was whose actions have an effect here ([`Noted::passed`], [`Noted::everywhere`]). It names more than there was, and doesn't say what they
    /// may have done there ([`Self::did_far_away`]).
    fn where_they_were(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], known: Option<&Trail>) -> Noted;
    /// `were`, as [`Self::where_they_were`] gives it, and with it what `who` did from `from` on in places where they weren't: an edit counts from any distance. That is among what happened, and not among
    /// where they were present. It also says where they may have done something at all, since that isn't all where they were. `acts`: all that is held back here, of others too, since one of theirs may be about what somebody else made. It costs the more the more of these there are.
    fn did_far_away(&self, who: &MemberKey, from: Frame, acts: &[&SignedEntry], were: Noted) -> Noted {
        let _ = (who, from, acts);
        were
    }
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
    /// The same for whoever needs it only up to `to`: also while something is stepped again from a later frame on ([`Self::steps_again_from`]).
    fn has_past_up_to(&self, _to: Frame) -> bool {
        self.has_past()
    }
    /// The newest kept state at or before `f` with which a small world can begin: all that happened since it is noted. From there on [`ToWorkOut::entries`] have to go.
    fn kept_before(&self, f: Frame) -> Option<Frame>;
    /// For the log: which states are kept around `f`, and from where on it is noted what happened.
    fn kept_around(&self, _f: Frame) -> String {
        String::new()
    }
    /// Of [`Self::noted`] only what can't be worked out from the common state and the actions: the places that this side began without their real state since `from`. It costs only those.
    fn began_without(&self, from: Frame) -> Noted {
        Noted { since: from, reaches: self.reached(), ..Noted::default() }
    }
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
    /// `who` is heard again since `from`, and the first of their actions that is held back here is from `first`. They went on without this player, who may have missed nobody: after a game stood still for a few
    /// seconds, as on a slow machine. From before that on this machine notes what happens, and steps it again. Said again and again, it does nothing more unless `first` is from earlier.
    fn was_missed(&mut self, who: MemberKey, from: Frame, first: Option<Frame>) {
        let _ = (who, from, first);
    }
    /// `who` wants to know what happened here since shortly before `first`, the first frame that they don't share with this player, and this machine can't say it for now. It may have missed nobody and hold nothing back:
    /// after a game stood still for a few seconds, everybody's actions of that time come all the same, and only the others went on without it. Then nothing told it to note anything, and by the time it could answer it had
    /// nothing to say. So from before `first` on it notes what happens, and steps it again. Said again it does nothing more.
    fn is_asked_since(&mut self, who: &MemberKey, first: Frame) {
        let _ = (who, first);
    }
    /// This world and `who`'s are put together, and all of it has been stepped again.
    fn is_together(&mut self, who: &MemberKey);
    /// This player's return may be in, and that of `who` isn't yet: what they alone tell of single things that it knows doesn't count.
    fn others_not_in(&mut self, _who: BTreeSet<MemberKey>) {}
    /// Whether this player's return is in and somebody else's isn't, or can't be told yet: for as long as it may take, a guess that anybody gives takes the place of nothing that is right here. It never knows better
    /// than what the return brought, and what is wrong here all the same is put right by whoever has it for certain. So it goes on longer than [`Self::others_not_in`] does (@engine-architect).
    fn others_may_be_out(&mut self, _on: bool) {}
    /// Whose own return may not be in yet while this player's is: they have the world of before it. A place that is certain here is no older than theirs then, even if somebody was there after what was worked out: that isn't in
    /// theirs either. So nothing that they say of one goes in, by whichever way, and what is lacking here still does. The driver takes whatever they say for a guess.
    fn others_behind(&mut self, _who: BTreeSet<MemberKey>) {}
    /// This player's own return is under way, and joins them as of frame `r`. From there on their world is replaced, so what others tell of single things as of a later frame waits until then, instead of having this
    /// world stepped again for each. `None`: none is, or it is being stepped up to the present by now. What waited goes in then, each shortly before that gets to its frame, and what is left after it bit by bit. To be said again and again.
    fn puts_words_aside(&mut self, _r: Option<Frame>) {}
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
