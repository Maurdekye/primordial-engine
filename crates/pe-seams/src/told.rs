//! (Regions, step 3) What members tell each other of things that come near (world-model.md 3.5b): the forms in which it goes
//! from the replica to the others and back. Whom it is told follows from [`crate::who_needs`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::acting::{ActAt, ActsThere, AskActs};
use crate::ids::{CellKey, ChainId, Hash, Hasher, MemberKey, ObjectId};
use crate::statement::Passed;
use crate::{Frame, Signature};

/// The most things named in one message.
pub const MAX_TOLD: usize = 1024;
/// The largest state told, in bytes: what fits a message with room to spare. A group that needs more comes with its places.
pub const MAX_STATE: usize = 3 << 19;
/// The first byte of a state says what it is of: things and all that goes with them, as they are at the start of the frame.
pub const THINGS: u8 = 0;
/// What came and went of what guests made, in some places in the step before that frame (world-model.md 7.8a). (1 and 2 are what
/// scripts did elsewhere.)
pub const COUNTED: u8 = 3;
/// What one run of a script did elsewhere in the step before that frame (logic.md). Told by the frame after its step, like
/// things: a statement as of a frame counts what was told up to it, and is made before that frame is stepped.
pub const RUN: u8 = 1;
/// That whoever tells it says every run of a script on some object that the one it's told to can't do: from the step before that
/// frame on, or with `0` at its end no longer from that frame on. So nothing said of a run means that it did nothing.
pub const SPEAKS: u8 = 2;
/// The most things looked for in one message.
pub const MAX_SOUGHT: usize = 256;
/// What an edit takes that moved something far away in the step before that frame, as it was at the start of that step, with the
/// entries that changed any of it there: whoever hears it steps them there themselves, among all that is where it lands.
pub const BEFORE: u8 = 4;
/// The most states asked for in one message.
pub const MAX_ASKED: usize = 64;

/// The most things one [`Looked`] names.
pub const MOST_LOOKED: usize = 64;

/// What a member signs of `ids`, in order, that `reader`, which lies in `cell`, refers to (world-model.md 3.5c).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Looked {
    pub reader: ObjectId,
    pub cell: CellKey,
    /// Nobody has them, and that is the answer from the step of this frame on, in which its script asked first. `None`: they are
    /// here after all.
    pub since: Option<Frame>,
    pub ids: Vec<ObjectId>,
}

impl Looked {
    /// Whether it is one: some ids, each once and in order, and no more than fit.
    pub fn valid(&self) -> bool {
        (1..=MOST_LOOKED).contains(&self.ids.len())
            && self.ids.is_sorted_by(|a, b| a < b)
            && !self.reader.is_none()
            && !self.ids.contains(&ObjectId::NONE)
    }
}

/// Which state of a group somebody has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Said {
    /// [`state_hash`].
    pub hash: Hash,
    /// Something of it is a guess there, so it is shown and never compared.
    pub open: bool,
    /// Its state is larger than [`MAX_STATE`], so nobody can be sent it: whoever lacks it has to load the place.
    pub large: bool,
}

/// The group named by `what`, its least id, as it is at the start of `at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub at: Frame,
    pub what: ObjectId,
    /// `None`: what was told of it at that frame isn't so.
    pub said: Option<Said>,
    /// Its bytes, [`THINGS`], [`RUN`] or [`SPEAKS`] first, if whoever tells it is the one to send them.
    pub state: Option<Arc<[u8]>>,
    /// Told by whoever had it where it was, since nobody had it where it is now, and it can't be told as it was [`BEFORE`].
    pub leap: Option<Leap>,
    /// Whoever tells it had settled that frame already, or keeps it no longer, or only answers what the other one guesses. It is so, but it goes into no hash over what the two told each other ([`crate::statement::With::told`]):
    /// what was told of it before stays in there on both sides, since either may have let go of the frame. Else one word would keep them apart for good.
    pub apart: bool,
}

/// What a member told apart ([`Told::apart`]) in some time, for the log. Only `first` is as it should be: that is mostly what somebody guessed at a frame that had settled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToldApart {
    /// Words on something that wasn't told of that frame before.
    pub first: u64,
    /// Those that say something else than before, and those that say it isn't so after all: this member stepped a frame again that had settled.
    pub otherwise: u64,
    pub taken_back: u64,
    /// The first of those frames.
    pub from: Option<Frame>,
}

/// Something got somewhere in one step, farther than anything reaches by itself. Whoever hears of it can check that somebody
/// signed what did it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leap {
    /// The cell it was in. Whoever tells it has that one.
    pub from: CellKey,
    pub cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// This entry, in that step, by what it did to `by`: the thing itself, what it hung on, or what it was copied from. Whoever
    /// leaves or is cleared away has what hung on theirs come loose too: then `by` is what is gone.
    Act { at: ActAt, by: ObjectId },
    /// No entry named it, so a script did it. Not taken from anybody yet: that takes the checks for what scripts do elsewhere.
    Script,
}

/// A state, for somebody who has its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub at: Frame,
    pub what: ObjectId,
    pub bytes: Arc<[u8]>,
}

/// Where a thing was, as of a frame: a hint where to look for it, which proves nothing (world-model.md 3.5c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub cell: CellKey,
    pub at: Frame,
}

/// What came in from others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Heard {
    /// From `teller`, first-hand or passed on. `anew`: all they told from that frame on, in place of what they told before.
    Told {
        teller: MemberKey,
        anew: Option<Frame>,
        told: Vec<Told>,
    },
    States(Vec<State>),
    /// `by` asks for these states.
    Asked {
        by: MemberKey,
        hashes: Vec<Hash>,
    },
    /// `by` looks for these things.
    Sought {
        by: MemberKey,
        ids: Vec<ObjectId>,
    },
    /// Where `from` last saw what this member looks for, `None` for what they know nothing of.
    Seen {
        from: MemberKey,
        all: Vec<(ObjectId, Option<Seen>)>,
    },
}

/// What came in from others about the actions that one of the two may lack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AboutActs {
    Asked { by: MemberKey, ask: AskActs },
    Answered { by: MemberKey, there: ActsThere },
}

/// ([`Tells::counted_here`]) A thing that nobody has for real, and of which this machine's version counts from here on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counted {
    pub what: ObjectId,
    /// If it was a guess here, up to when it was certain. Else it was only an old copy.
    pub guess: Option<Frame>,
    /// Up to when this version is right, as this member said.
    pub of: Frame,
    /// Who else had one, up to when that is right, and whether they are near it.
    pub others: Vec<(MemberKey, Frame, bool)>,
}

/// ([`Tells::stood_there`]) An answer still had time standing still in a place in which somebody is by now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoodThere {
    pub place: CellKey,
    /// Whose answer it was, and as of when.
    pub who: MemberKey,
    pub as_of: Frame,
    /// The frame at which it goes in.
    pub goes_in: Frame,
    pub then: Then,
}

/// What becomes of such a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    /// It runs on as it does since somebody came. `others`: somebody else was there before this machine's player, or this one isn't there at all.
    Runs { since: Frame, others: bool },
    /// Nobody had woken it here, since nothing of what the answer brings lay there. It wakes as of the frame at which the first one came.
    Wakes,
    /// The same, but that frame can't be stepped again any more: it wakes now.
    WakesLate,
    /// Nothing stands there. This machine keeps no state of the answer's frame, so it can't say whether something was another one here then, and leaves it as it is.
    NotKept,
    /// Nothing stands there, and this machine wasn't sure of the place. So whoever told of it counts, though these things were worked out here: so many were `elsewhere`, by so many micrometres at most, and so many
    /// they don't have.
    TheirsCounts { elsewhere: u32, gone: u32, farthest: u64 },
    /// It would, but something there moves here, or for them.
    Moves { here: bool },
    /// It would, but this player has edited it and they may not have that yet.
    Edited,
    /// The answer goes in though it is as of a frame before this machine's world began, so many frames earlier. An edit from between the two that they lack isn't kept here, so it may be undone by it. How many
    /// places and things it has; `place` is the first of them.
    FromBefore { earlier: u32, places: u32, things: u32 },
}

impl Then {
    /// Of these each says something else of the same answer: whether it still had time standing still or can't be compared, that it went in, why some of it didn't, and that it is from before this world.
    pub fn kind(&self) -> u8 {
        match self {
            Then::Runs { .. } | Then::Wakes | Then::WakesLate | Then::NotKept => 0,
            Then::TheirsCounts { .. } => 1,
            Then::Moves { .. } | Then::Edited => 2,
            Then::FromBefore { .. } => 3,
        }
    }
}

/// What kind of action it is that somebody left and that lacked something here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftIs {
    /// For the log.
    pub kind: &'static str,
    /// It only moves a body or a hand of its author's, who holds nothing here, or names them.
    pub moves_themselves: bool,
    /// It may have made something go along with them: they took hold of it, let go of it, or it is an edit.
    pub takes_along: bool,
}

/// What this member said to the others of what somebody left who is gone. For the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeftSaid {
    pub who: Option<MemberKey>,
    /// The first and the last frame of what was said, and how many of each kind.
    pub frames: Option<(Frame, Frame)>,
    pub kinds: BTreeMap<&'static str, usize>,
    /// How many movements of theirs weren't.
    pub left_out: usize,
}

/// Which actions of others this member named to somebody it doesn't fit with, who asked which act where both were. For the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedTo {
    pub who: MemberKey,
    /// The frame since which the two don't fit, and up to where the answer goes.
    pub frames: (Frame, Frame),
    /// Whose, and how many.
    pub of: Vec<(MemberKey, u64)>,
}

/// What a replica finds that others have to be told, and what it does with what they tell ([`crate::Replica::tells`]).
pub trait Tells: Passed {
    /// From now on it tells others what comes near them. `me`: this machine's player. `every`: how many frames lie between two
    /// statements. The same again changes nothing.
    fn tell_as(&mut self, me: MemberKey, every: u64);
    /// What each of the others is to be told since the last call.
    fn to_tell(&mut self) -> Vec<(MemberKey, Vec<Told>)>;
    /// (Step 5) Who needs which of this player's own actions, as far as that is new since the last call: whoever has or comes near one
    /// of the things it is about at its frame. More may follow as the frame is stepped again.
    fn to_send(&mut self) -> Vec<(ActAt, Vec<MemberKey>)>;
    /// (Step 5) The actions of `who` stamped at `from` or later that are here, but not all they are about: by their stamps. `who` may
    /// have been wrong about where those things are, so that whoever has them was never sent the action.
    fn left_undone(&self, who: &MemberKey, from: Frame) -> Vec<(Frame, ActAt)>;
    /// What each of those is ([`Self::left_undone`]).
    fn left_undone_is(&self, who: &MemberKey, from: Frame) -> BTreeMap<ActAt, LeftIs> {
        let _ = (who, from);
        BTreeMap::new()
    }
    /// (Step 5) The actions among those `who` asks about that by this machine's own step concern them, whatever places they
    /// name: whoever `who` has to have them from can't go by what an author may have named wrong. Of those that name no
    /// place it says nothing. By chain and number.
    fn needed_by(&self, who: &MemberKey, ask: &AskActs) -> BTreeSet<(ChainId, u64)>;
    /// The first frame of which something it told or was told changed since the last call: what this member stated from there on
    /// doesn't hold any more.
    fn passed_anew(&mut self) -> Option<Frame>;
    /// Who has told it something since the last call of a frame that had settled here and can't be stepped again any more, for the log: how much, and the first such frame.
    /// It counts as heard, and nothing comes of it.
    fn told_late(&mut self) -> BTreeMap<MemberKey, (u64, Frame)> {
        BTreeMap::new()
    }
    /// `who` states that they only guess these at the start of `at`, and this machine has said that it knows them: it tells them
    /// how they really are.
    fn tell_guessed(&mut self, who: MemberKey, at: Frame, things: &[ObjectId]);
    /// Nobody has `x` for real, which this machine only guesses at the start of `at`, and `whole` miss nothing of what they should have there
    /// ([`crate::Stating::not_known`]). If one of them should have the places where it was, it isn't there, and is let go of here, not
    /// deleted. Whether it is, for the log.
    fn not_here(&mut self, at: Frame, x: ObjectId, whole: &[MemberKey]) -> bool {
        let _ = (at, x, whole);
        false
    }
    /// Nobody has these for real, which this machine only guessed at the frame given with each, and its version counts, as long as it says so before the last
    /// one ([`crate::Stating::is_ours_to_say`]). Those that are a guess only because they went by something others may have known better, and all of those have
    /// had their say, are none any more: they are as they are here. Gives them, for the log.
    fn ends_guesses(&mut self, all: &[(Frame, ObjectId, Frame)]) -> Vec<ObjectId> {
        let _ = all;
        Vec::new()
    }
    /// This machine's versions of these count, since nobody has them for real and it was last known to be right latest ([`crate::Stating::newest_copies`]). What is a guess here ends with the next
    /// [`Self::ends_guesses`], and what is only an old copy is the right one from here on, so that it is told to whoever asks. Gives those of the latter.
    fn these_count(&mut self, all: &[crate::statement::NewestCopy]) -> Vec<ObjectId> {
        let _ = all;
        Vec::new()
    }
    /// Whether `x` was part of the body of a player who was alone at `at` ([`crate::statement::BodyOf`]).
    fn body_of(&self, x: &ObjectId, at: Frame) -> crate::statement::OwnBody {
        let _ = (x, at);
        crate::statement::OwnBody::No
    }
    /// The places in which these lie here. For the log.
    fn places_of(&self, these: &[ObjectId]) -> std::collections::BTreeSet<crate::CellKey> {
        let _ = these;
        Default::default()
    }
    /// Why these don't end, of which this machine's version counts, as [`Self::ends_guesses`] and [`Self::these_count`] were told: each with the frame that it goes by. For the log, and for a few at once.
    fn why_they_stay(&self, these: &[(Frame, ObjectId)]) -> Vec<crate::statement::Stays> {
        let _ = these;
        Vec::new()
    }
    /// Things that touch each other and that were guesses, of which the versions of two different players went in within a few seconds: each with whose and as of which frame. For the log.
    fn split_piles(&mut self) -> Vec<[(ObjectId, MemberKey, Frame); 2]> {
        Vec::new()
    }
    /// What came of [`Self::these_count`] since the last call. For the log.
    fn counted_here(&mut self) -> Vec<Counted> {
        Vec::new()
    }
    /// Answers to what others guess that were taken back since the last call: of which frame and thing, and why. Whoever had one steps everything since again. For the log.
    fn answers_taken_back(&mut self) -> Vec<(Frame, ObjectId, &'static str)> {
        Vec::new()
    }
    /// Those of them since the last call that had gone by nothing that others may have known better, each with since when it was a guess and the frame at which it ended. For the log.
    fn ended_alone(&mut self) -> Vec<(ObjectId, Frame, Frame)> {
        Vec::new()
    }
    /// What was put more than 10 cm away as a place woke, since the last call: at which frame, and how far in metres. For the log.
    fn jumped(&mut self) -> Vec<(Frame, ObjectId, f64)> {
        Vec::new()
    }
    /// Places in which somebody is, and of which an answer still said that time stands there, since the last call. For the log.
    fn stood_there(&mut self) -> Vec<StoodThere> {
        Vec::new()
    }
    /// The frame from which on what it tells `who` counts now ([`crate::statement::Ends::since`]).
    fn told_since(&self, who: &MemberKey) -> Frame;
    /// Nothing told before this frame is worth anything to `who`, since one of the two was away. That may be earlier than [`Self::told_since`]: when the two begin to count anew
    /// ([`Self::begin_anew`]), what is still on its way is as true as before.
    fn told_worth_since(&self, who: &MemberKey) -> Frame {
        self.told_since(who)
    }
    /// This member and `who` have had something else of what they told each other for so long that nothing on its way can put it right. What they tell counts anew from now on,
    /// which this member's statements name as [`crate::statement::With::since`], and `who` goes along with ([`Self::named_since`]). From which frame on, or `None` if the two are
    /// about to begin anew already.
    fn begin_anew(&mut self, who: MemberKey) -> Option<Frame> {
        let _ = who;
        None
    }
    /// What it told apart since the last call, for the log.
    fn told_apart(&mut self) -> ToldApart {
        ToldApart::default()
    }
    /// What others had otherwise before an edit that this member judged itself, a line for each since the last call, for the log: their worlds may differ there.
    fn had_otherwise(&mut self) -> Vec<String> {
        Vec::new()
    }
    /// Up to where the others had settled by their newest statements ([`crate::Stating::settled_by`]): what each of them told of later frames may still change, and is kept word by
    /// word until then.
    fn settled_by(&mut self, all: Vec<(MemberKey, Frame)>) {
        let _ = all;
    }
    /// How much of what it was told is still kept word by word though its frame is no longer kept here, since whoever told it hasn't stated yet that it has settled for them too
    /// ([`Self::settled_by`]): how many words, the first frame of them, and the first one that is kept. For the log.
    fn heard_kept(&self) -> Option<(u64, Frame, Frame)> {
        None
    }
    /// The words between this member and `who` of the frames after `after` up to `to` that are still here, each as a line for the log: what it told and what it heard, and what of that doesn't
    /// count as got. For when the two don't have the same of them.
    fn words_between(&self, who: &MemberKey, after: Frame, to: Frame) -> Vec<String> {
        let _ = (who, after, to);
        Vec::new()
    }
    /// The first frame of which it still has word by word what it told. What was told before is only in the hashes.
    fn told_kept_from(&self) -> Frame {
        Frame(0)
    }
    /// `who` names this frame as the one from which on what is told between the two counts ([`crate::statement::With::since`]). If that is
    /// later than here, it counts from there on here too.
    fn named_since(&mut self, who: MemberKey, from: Frame);
    /// All it tells `who` from `from` on.
    fn tell_again(&self, who: &MemberKey, from: Frame) -> Vec<Told>;
    /// [`Heard::Told`]. How much of it didn't go in.
    fn hear(&mut self, teller: MemberKey, anew: Option<Frame>, told: Vec<Told>) -> usize;
    /// [`Heard::States`]. How many didn't go in.
    fn hear_states(&mut self, states: Vec<State>) -> usize;
    /// What it heard of frames that have been stepped by now goes in. How much of it didn't.
    fn hear_waiting(&mut self) -> usize;
    /// The entries that moved something here in one leap, as others tell it, and that weren't stepped here, each with who told it and
    /// the frame it is of.
    fn uncaused(&self) -> Vec<(ActAt, Vec<MemberKey>, Frame)>;
    /// The states it was told the hash of and doesn't have, each with who has it.
    fn wanted(&self) -> Vec<(Hash, Vec<MemberKey>)>;
    /// Those it told, by their hashes.
    fn states_told(&self, hashes: &[Hash]) -> Vec<State>;
    /// [`Heard::Sought`]: what it knows of each. Whoever has the file the session was opened from says "nothing" only after
    /// looking there.
    fn where_are(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Seen>)> {
        ids.iter().map(|id| (*id, None)).collect()
    }
    /// All actions up to this frame are here, so none of them is taken back any more.
    fn all_here_to(&mut self, _upto: Frame) {}
    /// [`Heard::Seen`].
    fn seen(&mut self, _from: MemberKey, _all: Vec<(ObjectId, Option<Seen>)>) {}
    /// Whom to ask for which things, of `reached`, the members this one can reach. To be called a few times a second.
    fn to_ask(&mut self, _reached: &BTreeSet<MemberKey>, _now_ms: u64) -> BTreeMap<MemberKey, Vec<ObjectId>> {
        BTreeMap::new()
    }
    /// What this member has to sign of what nobody has, and of what is here after all.
    fn to_sign(&mut self, _now_ms: u64) -> Vec<Looked> {
        Vec::new()
    }
    /// Whether this machine's player and `other` both had `cell` at the start of `frame` or right after it, or as it was last known if
    /// that is no longer kept.
    fn both_had(&self, frame: Frame, other: &MemberKey, cell: &CellKey) -> bool;
    /// Who has `cell` now, this machine's player left out.
    fn others_with(&self, cell: &CellKey) -> Vec<MemberKey>;
}

/// What takes it to the others and brings theirs ([`crate::Agreement::carries`]).
pub trait Carries {
    /// Tells `to` this. `anew`: it is all this member tells them from that frame on, in place of what it told before.
    fn tell(&mut self, to: MemberKey, anew: Option<Frame>, told: Vec<Told>);
    fn ask_states(&mut self, of: MemberKey, hashes: &[Hash]);
    fn send_states(&mut self, to: MemberKey, states: Vec<State>);
    /// Asks `of` where they last saw `ids`.
    fn ask_where(&mut self, _of: MemberKey, _ids: &[ObjectId]) {}
    /// Answers [`Heard::Sought`].
    fn say_where(&mut self, _to: MemberKey, _all: Vec<(ObjectId, Option<Seen>)>) {}
    /// The other members this one can reach.
    fn reached(&self) -> BTreeSet<MemberKey> {
        BTreeSet::new()
    }
    /// What came in since the last call, in the order it came.
    fn take_heard(&mut self) -> Vec<Heard>;
    /// Who states something else of what this member told them than it does, at the newest frame before `before` that both
    /// have stated: something got lost.
    fn untold(&self, before: Frame) -> Vec<MemberKey>;
    /// The newest frame up to which `who` states to have got just what this member states to have told them.
    fn told_right_to(&self, who: &MemberKey) -> Option<Frame> {
        let _ = who;
        None
    }
    /// The newest frame at which all parts are known to fit: what was told up to there arrived.
    fn all_told_to(&self) -> Option<Frame>;
    fn ask_acts(&mut self, of: MemberKey, ask: AskActs);
    fn answer_acts(&mut self, to: MemberKey, there: ActsThere);
    /// What came in about them since the last call.
    fn take_about_acts(&mut self) -> Vec<AboutActs>;
    /// Whether this entry is here.
    fn has_act(&self, at: &ActAt) -> bool;
    /// This member came to a place and asks for so many of `of`'s entries there, `most`, stamped in these frames, the last one not with them. They are let in as fast as they come, as what somebody missed while they were away
    /// is: never more than were asked for, nor than `of` may have made in that time.
    fn let_in_soon(&mut self, of: &MemberKey, most: u64, frames: (Frame, Frame)) {
        let _ = (of, most, frames);
    }
    /// Those of `these` that came and only wait to be taken in, for a tick with time for them or for their author's limit. Asked for again they would only come once more.
    fn waiting(&self, these: &[ActAt]) -> BTreeSet<ActAt> {
        let _ = these;
        BTreeSet::new()
    }
    /// (Step 5) This member's own entry goes to `to` too, but for those who were sent it already. Nothing happens where every entry
    /// goes to everybody anyway.
    fn send_act(&mut self, at: &ActAt, to: &[MemberKey]);
    /// (Step 5) Of all this member's own entries stamped below `f` it was said by now to whom they go. Until then others hear no later frame up to
    /// which everything that concerns them went to them.
    fn said_whom_below(&mut self, f: Frame) {
        let _ = f;
    }
    /// Asks `of` for these entries of one chain, from the first to the last.
    fn fetch_acts(&mut self, of: MemberKey, first: ActAt, last: u64);
    /// (Step 3c) This member's signature of what it says of cells it gives: `None`, the default, where it can't sign.
    fn sign_given(&self, words: &[u8]) -> Option<Signature> {
        let _ = words;
        None
    }
    /// Whether `by` signed these words.
    fn is_signed(&self, by: &MemberKey, words: &[u8], sig: &Signature) -> bool {
        let _ = (by, words, sig);
        false
    }
}

/// The hash a state is told by.
pub fn state_hash(state: &[u8]) -> Hash {
    let mut h = Hasher::new("pe.told.state.v1");
    h.write(state);
    h.finish()
}
