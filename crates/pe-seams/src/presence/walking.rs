//! (Regions, step 3c; divergence.md 4.5g) A player walks on, and the cells ahead of them come from the others: the words in which
//! cells are asked for and given ([`CellAsk`], [`Says`]), and what the replica does for whoever drives that ([`Walks`]).
//!
//! - **A request names cubes and a [`Zone`]:** everything of each cube that lies in the zone comes with it, on every level. So one
//!   question is enough for a place that isn't here at all, however many small cells it has.
//! - **Whoever gives a cell says whether anything smaller lies in it** ([`crate::cubes`]). Where nothing does, one entry of the
//!   map stands for all of it.
//! - **Every cell that is here has the frame it was right at.** Nobody tells a player what happens in a place that only others are present
//!   in, so what they fetched ahead of their way, or kept behind them, may have changed since. Then it is asked for again
//!   ([`Trail::is_old`]), and mostly the answer is that it is the same.

use std::collections::BTreeSet;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL, Pos};

use super::way::Way;
use super::{Centres, Had, Kind, Presences, Range, Reach, Stay, Trail, Undone};
use crate::cubes::{EVERYTHING, is_cube};
use crate::ids::{Frame, Hash, MemberKey, ObjectId};

/// The most cells on every side of a [`Zone`]: two more than the widest range, which is as many as anybody keeps.
pub const MOST_ZONE: u32 = Reach::MOST + 2;

/// How many ends that became known late are remembered ([`Trail::undoes`]).
const MOST_UNDONE: usize = 64;

/// The [`Zone::cells`] of one that has every cell there is.
const EVERY: u32 = u32::MAX;

/// All cells near one place: on every level from the smallest up, those at most `cells` from the one at the middle. Or all there are ([`Zone::all`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    pub centres: Centres,
    pub cells: u32,
}

impl Zone {
    /// Every cell there is: what two are compared in who are both everywhere.
    pub fn all() -> Zone {
        Zone {
            centres: Centres::of(Pos::ORIGIN, MIN_LEVEL).expect("the origin is in every level's cells"),
            cells: EVERY,
        }
    }

    pub fn is_all(&self) -> bool {
        self.cells == EVERY
    }

    pub fn holds(&self, cell: &CellKey) -> bool {
        if self.is_all() {
            return true;
        }
        let n = i128::from(self.cells);
        self.centres.at(cell.level).is_some_and(|c| (0..3).all(|a| (c.c[a] - cell.c[a]).abs() <= n))
    }

    pub fn floor(&self) -> i32 {
        self.centres.floor()
    }

    /// Whether any cell of the zone is `cube` or lies in it, on whatever level.
    pub fn meets(&self, cube: &CellKey) -> bool {
        if cube.level > MAX_LEVEL || self.is_all() {
            return true;
        }
        let n = i128::from(self.cells);
        (self.floor()..=cube.level).rev().any(|level| {
            let up = (cube.level - level) as u32;
            let c = self.centres.at(level).expect("from its smallest level on").c;
            (0..3).all(|a| (c[a] + n) >> up >= cube.c[a] && (c[a] - n) >> up <= cube.c[a])
        })
    }

    /// The lowest and the highest coordinates on `level`; `None` below its smallest, and for one that has every cell.
    pub fn span(&self, level: i32) -> Option<([i128; 3], [i128; 3])> {
        let (c, n) = (self.centres.at(level).filter(|_| !self.is_all())?.c, i128::from(self.cells));
        Some((c.map(|x| x - n), c.map(|x| x + n)))
    }

    /// Its cells on `level`; none below its smallest, and for one that has every cell.
    pub fn on(&self, level: i32) -> Vec<CellKey> {
        let Some(c) = self.centres.at(level).filter(|_| !self.is_all()).map(|c| c.c) else { return Vec::new() };
        let n = i128::from(self.cells);
        let one = |a: usize| c[a] - n..=c[a] + n;
        let all = one(0).flat_map(|x| one(1).flat_map(move |y| one(2).map(move |z| CellKey { level, c: [x, y, z] })));
        all.filter(is_cube).collect()
    }

    /// The centres' bytes ‖ `cells`, a varint.
    pub fn encode(&self, out: &mut Vec<u8>) {
        self.centres.encode(out);
        super::write_varint(out, self.cells.into());
    }

    /// Reads [`Self::encode`]'s bytes from the front of `b`; `None` for anything else, and for a zone wider than anybody needs.
    pub fn decode(b: &mut &[u8]) -> Option<Zone> {
        let centres = Centres::decode(b)?;
        let cells = u32::try_from(super::read_varint(b)?).ok()?;
        let zone = Zone { centres, cells };
        (cells <= MOST_ZONE || zone == Zone::all()).then_some(zone)
    }
}

/// A cube in a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellAsk {
    pub cell: CellKey,
    /// With every smaller cell in it that lies in the request's [`Zone`]. Without it, the cell alone.
    pub within: bool,
    /// The hash of the asker's own copy of it, as of the frame it asks for.
    pub have: Option<Hash>,
}

impl CellAsk {
    /// What every part of a domain has: members, rights, settings, scripts, and what lies in no cell or in one of the largest.
    pub const COMMON: CellAsk = CellAsk { cell: EVERYTHING, within: false, have: None };
    /// The whole domain, as whoever is asked has it, with the same in front ([`Walks::give_all`]).
    pub const ALL: CellAsk = CellAsk { cell: EVERYTHING, within: true, have: None };
}

/// What an answer says of a cube.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Says {
    /// All that was asked for of it is in the answer, with this hash; or only the hash was wanted.
    Here(Hash),
    /// As the asker's own copy.
    Same,
    /// The same, but something of it is a guess at the giver's: for whoever stores it ([`Walks::give_to_store`]), or for whoever comes there while the giver still has the world of before
    /// somebody's return. They go on from it as a guess, until they get it from somebody who has it for certain.
    Guess(Hash),
    /// Something of it is missing at the giver's, a guess, or old.
    NotWhole,
    /// No state of that frame is kept any more.
    NotKept,
    /// There will be one in a moment.
    NotYet,
    /// There was no more room for it in this answer ([`Wanted::most`]): it is to be asked for next.
    NoRoom,
    /// All that was asked for of this cube is more than one answer may bring ([`Wanted::most`]): it is to be asked for in parts.
    TooMuch,
    /// Only where an older copy was asked for: there is one, in memory or on the disk, as the place was at this frame. 0 is before
    /// the session.
    Older(Frame),
}

/// What somebody wants of this machine.
#[derive(Clone, Copy, Debug)]
pub struct Wanted<'a> {
    pub asker: MemberKey,
    /// [`Frame`] 0 for the newest stated one: only for the cube of everything alone, which somebody asks for who starts and has
    /// stated nothing ([`crate::Replica::start_in_part`]).
    pub at: Frame,
    pub cells: &'a [CellAsk],
    pub zone: &'a Zone,
    /// What the asker has only as a guess there: it comes along as it is.
    pub guessed: &'a [ObjectId],
    /// The hashes alone are wanted, by a second one for its word.
    pub only_hashes: bool,
    /// Only what lies in the cells is given: it is of a frame long ago, and nobody goes on from there.
    pub alone: bool,
    /// About how many bytes may come, 0 for any number. An answer comes whole or not at all, and one name stands for everything near the asker in a cube of
    /// 16 km: so it has to be asked for in parts if that is much. Of a cube that the asker has already ([`CellAsk::have`]) an eighth of
    /// it: mostly little in it is another now, and only that is to come.
    pub most: usize,
}

/// What this machine gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gave {
    /// Of which frame: the one wanted, or the newest for whoever could name none ([`Wanted::at`]). [`Frame`] 0 where there is
    /// nothing.
    pub at: Frame,
    /// A word for each cube, in the order asked.
    pub says: Vec<Says>,
    /// The digest of the actions its state was computed with.
    pub set: Hash,
    /// Over all that comes along and lies in none of the cells; [`Hash::ZERO`] for nothing.
    pub rest: Hash,
    /// All that is [`Says::Here`], in one piece; empty if only hashes were wanted.
    pub bytes: Vec<u8>,
}

impl Gave {
    /// One word for all of them.
    pub fn none(cells: usize, word: Says) -> Gave {
        Gave { at: Frame(0), says: vec![word; cells], set: Hash::ZERO, rest: Hash::ZERO, bytes: Vec::new() }
    }
}

/// What becomes of a copy of a cube that somebody has whose own part ended, when they go on with that of the others
/// ([`Trail::left_to`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Somebody else had it since, so theirs counts.
    Theirs,
    /// Nobody has: it stands there as it is.
    Stands,
    /// And they were there themselves when their part ended: it goes on where they go on.
    Runs,
    /// Nobody has, as far as they had said, but somebody has begun it anew since: it doesn't go in, and is kept as it was at this frame, for the two to
    /// become one.
    Begun(Frame),
    /// Not the same for all in it: to be asked for the cell itself, and for each smaller cube in it.
    Parts,
}

/// What came from somebody, unchecked.
#[derive(Clone, Copy, Debug)]
pub struct Came<'a> {
    pub at: Frame,
    /// What was asked for, each with their word.
    pub cells: &'a [(CellAsk, Says)],
    pub zone: &'a Zone,
    pub rest: Hash,
    pub bytes: &'a [u8],
}

/// Makes an answer, on whatever thread ([`Walks::give_all`]).
pub type Making = Box<dyn FnOnce() -> Gave + Send>;

/// What of a machine's own copies may be another by now, for a look at all of them.
#[derive(Clone, Copy)]
pub struct MayBeOld<'a> {
    /// Whether that goes for a cell which was right as of that frame.
    pub cell: &'a dyn Fn(&CellKey, Frame) -> bool,
    /// The same of anything in a cube, on any level.
    pub cube: &'a dyn Fn(&CellKey, Frame) -> bool,
    /// Whatever was right only up to an earlier frame than this one is old, wherever it is ([`Trail::began_with_all`]).
    pub before: Frame,
    /// Nobody has had cells on smaller levels than this one.
    pub floor: i32,
    /// Told if so much may be old that the rest is named in whole cubes: how many places are named, and the oldest word that somebody still owes. For the log.
    pub cut: &'a dyn Fn(usize, Frame),
    /// Told each place that is named in the end: whether all that is smaller in it is meant too, up to which frame it was right (0 if nobody knows), and whether something in it is a guess or isn't there any more.
    pub named: &'a dyn Fn(CellKey, bool, Frame, bool),
}

/// Checks what came to be stored and makes of it what the file takes ([`Walks::for_the_disk`]).
pub type ForTheDisk = Box<dyn FnOnce() -> Result<crate::Sealed, &'static str> + Send>;

/// Why something that came didn't go in. Nothing was changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotTaken {
    /// It isn't what was asked for, or not what its giver said: a fault of theirs.
    Wrong(&'static str),
    /// This machine keeps no state from so far back any more. It is to be asked for as of a later frame.
    TooOld,
    /// This machine hasn't stepped that frame.
    Ahead,
    /// It has the whole world.
    Whole,
}

/// Which cells may be right as of later than it is known ([`Walks::renew`]), beside those in which time has stopped.
pub enum Newly<'a> {
    /// Those that came into this range, or into the ring around it, after the frame they were right at.
    Ring(&'a Range),
    /// Those for which this holds, with that frame.
    Any(&'a dyn Fn(&CellKey, Frame) -> bool),
}

/// What a driver knows of the cells that its replica doesn't.
pub trait Sees {
    /// Whether this cell is to be here. If it isn't, neither is any smaller one in it.
    fn wants(&self, cell: &CellKey) -> bool;
    /// What of it goes into a request at once.
    fn zone(&self) -> &Zone;
    /// Whether what was right in this cell at `since` may not be any more, with nobody having told this player.
    fn doubts(&self, cell: &CellKey, since: Frame) -> bool;
    /// The same of anything in this cube, on any level.
    fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool;
    /// Whether nobody has this cube whole, so its cells are asked for one by one.
    fn apart(&self, cube: &CellKey) -> bool;
    /// Whether this isn't asked for though it is lacking: it comes from this machine itself. It doesn't count among the most that are looked for
    /// either, or with enough of those nobody would see what else is lacking.
    fn comes_by_itself(&self, _: &CellAsk) -> bool {
        false
    }
    /// Cells that are wanted each by itself, wherever they are ([`Walks::alone`]).
    fn alone(&self) -> &[(CellKey, bool)] {
        &[]
    }
    /// A look went into more cubes than it ever should, and names the rest whole, from this one on. That is a fault, and the log is to say so.
    fn too_many(&self, _: &CellKey) {}
}

/// The links of this machine's player and what was given up, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkCounts {
    /// How many cells they are to be linked to, and what lies in them as far as that is known.
    pub cells: usize,
    pub things: usize,
    /// Cells left out since there are too many, or too much in them.
    pub left_out: usize,
    /// What they signed as not found, a script and a thing each: of which nobody knew anything, and whose place didn't come in time.
    pub nowhere: u64,
    pub late: u64,
}

/// What a replica does for a player who has a part of the world and walks ([`crate::Replica::walks`]).
pub trait Walks {
    /// Whether all of the world is here, so that nothing is ever asked for.
    fn is_whole(&self) -> bool;
    /// The newest frame of which this machine can ask for cells and give some; `None` before it stated any.
    fn asks_as_of(&self) -> Option<Frame>;
    /// How many frames lie between two that are stated, and so can be given; 0 if none are.
    fn stated_every(&self) -> u64 {
        0
    }
    /// Whether more may be asked for as of `at`: this machine keeps its state of that frame, and what comes can still go in there.
    fn goes_in_at(&self, at: Frame) -> bool;
    /// From where on what was stepped already is being stepped again beside the game, or is about to be; `None` if nothing is. Whatever comes in meanwhile as of that frame or a later one
    /// has the same done once more, and until it is through no later state counts here.
    fn again_from(&self) -> Option<Frame>;
    /// How often that has begun so far.
    fn rounds(&self) -> u64;
    /// How many steps that still has before it until it is at the present, which goes on meanwhile; 0 if nothing is stepped again.
    fn steps_left(&self) -> u64;
    /// Something is on its way here as of each of these frames: what is needed to put it in there is kept until this is called without them, but no
    /// longer than others keep their states to give ([`Self::give`]).
    fn keep_since(&mut self, at: Vec<Frame>);
    /// This machine has only a part from now on, though all is here yet: what it doesn't keep goes with [`Self::drop_unkept`].
    fn become_part(&mut self);
    /// What is wanted and isn't here, or may be old, the largest cubes first: at most `most`. It costs the cells that are
    /// wanted, not what lies in them or elsewhere.
    fn lacks(&self, sees: &dyn Sees, most: usize) -> Vec<CellAsk>;
    /// `asks`, with the hash of its own copy as of `at` where this machine has one already. Without those that have come and are only still to be
    /// stepped in: asked for again, they would come once more, whole.
    fn with_own(&self, at: Frame, zone: &Zone, asks: Vec<CellAsk>) -> Vec<CellAsk>;
    /// Where something looked in the newest frame, in places that are missing and that nobody tells of, each from its lowest corner
    /// to its highest: a thing that moves far from this player. They are to be here too.
    fn looked_out(&self) -> Vec<(Pos, Pos)>;
    /// The cells that are to be here though this machine's player isn't near: those they are linked to, and those that something is
    /// looked for in. `true`: a script waits for it.
    fn alone(&self) -> Vec<(CellKey, bool)> {
        Vec::new()
    }
    /// The cells this machine's player is to be linked to, in order: a script where they are asks for something in them. They count
    /// once that is signed ([`Presences::link`](super::Presences::link)).
    fn to_link(&self) -> Vec<CellKey> {
        Vec::new()
    }
    fn link_counts(&self) -> LinkCounts {
        LinkCounts::default()
    }
    /// The cells that are here in any world and are a guess here all the same: nothing that looks for what is lacking names one of those.
    fn large_guesses(&self) -> Vec<CellKey> {
        Vec::new()
    }
    /// The other cells that are here and are a guess, each with the frame since when: a statement names each as lacking, and nothing that looks for what is lacking names one of those either.
    fn guessed_places(&self) -> Vec<(CellKey, Frame)> {
        Vec::new()
    }
    /// What is only a guess here as of `at`, and what a cube that is asked for again holds together with others.
    fn guesses(&self, at: Frame, zone: &Zone, asks: &[CellAsk]) -> Vec<ObjectId>;
    /// What this machine has of what somebody wants. `sure`: whether what it has of a cell, right at that frame, still is.
    fn give(&self, wanted: &Wanted<'_>, sure: &dyn Fn(&CellKey, Frame) -> bool) -> Gave;
    /// The whole domain as this machine has it ([`CellAsk::ALL`]), for somebody who starts: all of one frame, so that everything is in it once, however old some
    /// of it is. What is only a guess here, or may be old, comes as it is here, and its places are named with the frame up to which they were right.
    /// Up to which frame each other player's word is in it on what changed where they are goes along, by that very state: whatever came in since isn't in it. `own`: the same
    /// for this machine's own player. Whoever starts goes on asking from there. `news`: the places that have changed here lately, for them to tell on. `lacks`: [`crate::GoesOn::lacks`].
    ///
    /// What has to be looked at in this machine's own world is, and the rest, which costs what there is, is done on whatever thread.
    fn give_all(
        &self,
        wanted: &Wanted<'_>,
        old: MayBeOld<'_>,
        own: (MemberKey, Frame),
        news: BTreeSet<CellKey>,
        lacks: bool,
    ) -> Result<Making, Gave> {
        let _ = (old, own, news, lacks);
        Err(Gave { at: wanted.at, ..Gave::none(1, Says::NotWhole) })
    }
    /// The world of that frame, as whoever keeps worlds knows it ([`crate::StateToSave::world`]), as long as it is kept for others.
    fn snapshot_at(&self, at: Frame) -> Option<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
        let _ = at;
        None
    }
    /// Whether the newest state to give from up to `last` says itself which of its places are old ([`crate::Part::is_old`]), and [`Self::give_to_store`] goes by that. Whoever holds the whole
    /// domain names what has changed by the same judgment: with another one here, a place could be named again and again and never be given.
    fn says_what_is_old(&self, last: Frame) -> bool {
        let _ = last;
        false
    }
    /// The places in which something lies here that is known to be gone from there, while nobody has said yet where it is, by the newest state to give from up to `last`, and by
    /// now. Whoever says of a place that it is so now leaves these out. An older copy is given all the same: with one thing too many it is far better than a place
    /// that begins empty since nobody gives any (@chunks-reviewer).
    fn gone_from(&self, last: Frame) -> std::collections::BTreeSet<CellKey> {
        let _ = last;
        Default::default()
    }
    /// Why this machine can't say what every part has as of `at`, for the log.
    fn why_not_common(&self, at: Frame) -> Option<String> {
        let _ = at;
        None
    }
    /// What this machine has of these cells, each alone, for somebody who isn't there, as of the newest state that it can
    /// give from before `horizon`, up to which it has everybody's edits: what is a guess too, said to be that. `sure` as in [`Self::give`]; but where the state says itself what is old
    /// ([`Self::says_what_is_old`]), only what the caller knows besides, asked with the frame up to which that state has the place right, by the words that
    /// are in it: the place's own never rises again if nobody names it. `most` as in [`Wanted::most`].
    fn give_to_store(
        &self,
        (asker, horizon, most): (MemberKey, Frame, usize),
        cells: &[CellAsk],
        zone: &Zone,
        sure: &dyn Fn(&CellKey, Frame) -> bool,
    ) -> Gave {
        let _ = (asker, horizon, most, zone, sure);
        Gave::none(cells.len(), Says::NotWhole)
    }
    /// What this machine has of `cells`, each alone, though they are only a guess here: said to be that, and as right as it is and no more, also if somebody else is there by now and this player isn't. For
    /// whoever looks for what somebody did in a time apart. Only those of which `own` says that they are to be given so.
    fn give_guesses(&self, wanted: &Wanted<'_>, own: &dyn Fn(&CellKey) -> bool) -> Gave {
        let _ = own;
        Gave { at: wanted.at, ..Gave::none(wanted.cells.len(), Says::NotWhole) }
    }
    /// What came to be stored, for the domain's file: it isn't taken in. The rest is done on whatever thread, and gives pe-world's
    /// `savelog::FromFar`, or why it isn't what its giver says.
    fn for_the_disk(&self, came: &Came<'_>) -> Result<ForTheDisk, NotTaken> {
        let _ = came;
        Err(NotTaken::Whole)
    }
    /// Whether what this machine has of `ask` as of `at` is as the asker's own copy. `sure` as in [`Self::give`].
    fn is_same(&self, at: Frame, zone: &Zone, ask: &CellAsk, sure: &dyn Fn(&CellKey, Frame) -> bool) -> bool;
    /// This player's copies are right as of `at` too, without anybody having been asked: of every cell of the zone that is here,
    /// also an empty one, for which `right` holds with the frame it was right at before; with `true` it is asked for all that is smaller
    /// in it too, wherever that lies. Only `newly` ones are looked at, and those in which time has stopped since that frame, whoever left
    /// them. How many, and whether that was all: a guess is left out. It costs what is looked at, a copy for each cell of the zone, and no
    /// step. A roll-back to before `at` forgets it.
    fn renew(
        &mut self,
        at: Frame,
        zone: &Zone,
        newly: &Newly<'_>,
        right: &dyn Fn(&CellKey, Frame, bool) -> bool,
    ) -> (usize, bool);
    /// Nobody who is here has any copy of these cells, and nobody is present in them: they are here from `at` on with nothing in them. No
    /// real state, as with [`crate::Places::empty_place`]. `false` if the state of that frame is gone.
    fn stands_empty(&mut self, cells: &[CellKey], at: Frame) -> bool;
    /// (Every player holds the whole domain) What this machine has of those of `cells` that are a guess is right from the next step on, but for the things in them that are one: gives those for which
    /// that is so now. Not as long as somebody who was there still owes their word on it, nor while frames are stepped again. Whose version counts is for the caller to say.
    fn places_count(&mut self, cells: &[CellKey]) -> Vec<CellKey> {
        let _ = cells;
        Vec::new()
    }
    /// The same for all places in which this machine's player is and has been longest, if everybody else there came only after it had become a guess: nobody can say better how it is.
    fn own_places_count(&mut self) -> Vec<CellKey> {
        Vec::new()
    }
    /// Takes in what came, if all of it is what it says it is. The frames from then on are stepped again with it, unless nothing
    /// lies in it: how many things came.
    fn take(&mut self, came: &Came<'_>) -> Result<usize, NotTaken>;
    /// The same from `who`: a guess of somebody whose own return isn't in goes over nothing that is certain here ([`crate::returning::Returns::others_behind`]).
    fn take_from(&mut self, who: &MemberKey, came: &Came<'_>) -> Result<usize, NotTaken> {
        let _ = who;
        self.take(came)
    }
    /// (Every player holds the whole domain) What somebody says of the places they are in goes in: where this machine's player isn't, at the frame that is
    /// stepped next and without any other frame being stepped again, with all edits since on top; where they are, as of its own frame. To be called once
    /// everybody's edits from before that are here, and with the answers of one giver in the order of their frames. An error changes nothing:
    /// [`NotTaken::TooOld`] is to be asked for again as of a later frame.
    fn take_answer(&mut self, a: &crate::far::Answer) -> Result<crate::far::WentIn, NotTaken> {
        let _ = a;
        Err(NotTaken::Whole)
    }
    /// What this machine's newest kept statement says of these places ([`crate::Part::cells_as_they_are`]), but only of those that are here now as they were in it. Another place has changed
    /// since, by an edit, by what somebody said or by itself, and the statement speaks of what is gone. The running world by itself can't be compared with what others state:
    /// it lacks what the physics has of the bodies.
    fn as_stated(
        &self,
        cells: &std::collections::BTreeSet<CellKey>,
    ) -> std::collections::BTreeMap<CellKey, crate::Hash> {
        let _ = cells;
        Default::default()
    }
    /// (`regions/101`) What this machine's player is to put where it is here now that all began anew, by an edit of their own: what lies in their place and in somebody else's too, who has been in theirs for less
    /// long; and what nobody has where it is supposed to be, once everybody has said so. That one with `true`: some may not have it at all, so it is brought whole.
    fn to_put_right(&self) -> Vec<(crate::ObjectId, bool)> {
        Vec::new()
    }
    /// These were put right by an edit stamped `at`.
    fn are_put_right(&mut self, ids: &[crate::ObjectId], at: Frame) {
        let _ = (ids, at);
    }
    /// Of the last answer taken in that said of every cell that this machine's own is right, if what came along with it was taken for new all the same: how many things that were, and some of them with why.
    /// Since the last call. For the log.
    fn new_along(&mut self) -> Option<(usize, Vec<(crate::ObjectId, &'static str)>)> {
        None
    }
    /// Which places of the last guess taken in really went in, each with whether all in it did, if some didn't since they are right here ([`crate::returning::Returns::others_may_be_out`]). `None`: all of them.
    /// Since the last call.
    fn guess_went_in(&mut self) -> Option<std::collections::BTreeMap<CellKey, bool>> {
        None
    }
    /// How many places given as a guess stayed out so in all: those that are right here, and those that only share something with one. For the log.
    fn guesses_left_out(&self) -> (u64, u64) {
        (0, 0)
    }
    /// How often an answer was left out whole, since something of this machine's player's own is held to something in it that they have otherwise. The place is asked for again.
    fn left_out(&self) -> u64 {
        0
    }
    /// Whatever others sent of far places is gone, but for what they only said, and the frames since are stepped again without it. How many answers that were. With `really` false they stay, and the
    /// frames are only stepped again. For tests alone.
    #[doc(hidden)]
    fn loses_what_came(&mut self, really: bool) -> usize {
        let _ = really;
        0
    }
    /// Nobody gives these places, which aren't as somebody's "the same" had them: they stay as they are here, and aren't asked for any more.
    fn stay_as_they_are(&mut self, cells: &BTreeSet<CellKey>) {
        let _ = cells;
    }
    /// What came since the last call and differs from what is here without anything saying which counts.
    fn take_ties(&mut self) -> Vec<crate::far::Tie> {
        Vec::new()
    }
    /// (Piece 4b) `a` is what this machine's player had to themselves in the world that they left for this one
    /// ([`crate::Places::own_behind`]). It goes in like any answer, as [`Self::take_answer`] has it, but
    /// - **however old it is:** the edits from its frame up to where this world began are read from `source`, and [`NotTaken::TooOld`] says that it doesn't
    ///   have them any more;
    /// - **as the newest there is** in the places for which `alone` says that nobody else has been there since its frame: they are right as of now.
    fn take_own(
        &mut self,
        a: &crate::far::Answer,
        alone: &dyn Fn(&CellKey) -> bool,
        source: &dyn crate::EntrySource,
    ) -> Result<crate::far::WentIn, NotTaken> {
        let _ = (a, alone, source);
        Err(NotTaken::Whole)
    }
    /// Lets what isn't kept go: at most `most` cells at a time. `keeps`: whether a cell stays, `meets`: whether anything in a cube
    /// does. Those that go, each with all in it if so said.
    fn drop_unkept(
        &mut self,
        keeps: &dyn Fn(&CellKey) -> bool,
        meets: &dyn Fn(&CellKey) -> bool,
        most: usize,
    ) -> Vec<(CellKey, bool)>;
}

impl Had {
    /// Whether any cell of it is `cube` or at most `beside` from it, or `within` lies in one of these, that somebody whose range is `told`
    /// hasn't had since `by` or longer.
    fn is_near(&self, (cube, within): (&CellKey, bool), beside: u128, told: Option<&Range>, by: Frame) -> bool {
        let is_told = |level, a, x| told.and_then(|t| t.along(level, a, x)).is_some_and(|since| since <= by);
        let Had::Zone(z) = self else {
            return !told.is_some_and(|t| matches!(t.0, Kind::Everywhere(since, _) if since <= by));
        };
        let (n, top) = (i128::from(z.cells), cube.level.min(MAX_LEVEL));
        let from = if within { z.floor() } else { cube.level };
        (from..=top).rev().any(|level| {
            let Some(c) = z.centres.at(level).map(|c| c.c) else { return false };
            let these = |a: usize| {
                let is = move |x: &i128| cube.level > MAX_LEVEL || (x >> (top - level)).abs_diff(cube.c[a]) <= beside;
                (c[a] - n..=c[a] + n).filter(is)
            };
            // A cell is told of if it is along each axis, and any three make one.
            (0..3).all(|a| these(a).next().is_some()) && !(0..3).all(|a| these(a).all(|x| is_told(level, a, x)))
        })
    }
}

impl Trail {
    /// What becomes of `me`'s copy of a cube, with every smaller cell in it if `within`. My part ended with frame `last` and I go on at
    /// `now`; the copy was right as of `since`. Whoever stood next to it doesn't have it, so nothing of it is lost through them.
    ///
    /// `nobodys`: whether everybody who was asked for a cell has said that they haven't got it, so whoever has come there since waits for
    /// me. The trail alone doesn't say that: they may have asked for it before my part ended, and come with it. It isn't mine either if
    /// somebody still had it when my part had ended, whose own has ended since: theirs is newer, and is to be asked for.
    pub fn left_to(
        &self,
        me: &MemberKey,
        cube: &CellKey,
        within: bool,
        since: Frame,
        (last, now): (Frame, Frame),
        nobodys: &dyn Fn(&CellKey) -> bool,
    ) -> Left {
        // At the last frame itself it is over already.
        let mine = self.held(|m| m == me, cube, within, (Frame(last.0.saturating_sub(1)), last));
        let from = if mine { last } else { since };
        match self.held(|m| m != me, cube, within, (from, now)) {
            true if within => Left::Parts,
            true if !nobodys(cube) || self.held(|m| m != me, cube, false, (from, last)) => Left::Theirs,
            _ if mine => Left::Runs,
            _ => Left::Stands,
        }
    }

    /// Whether somebody but `me` had `cell` after `from`, up to `to`.
    pub fn others_had(&self, me: &MemberKey, cell: &CellKey, (from, to): (Frame, Frame)) -> bool {
        self.held(|m| m != me, cell, false, (from.next(), to))
    }

    /// Whether one of these had a cell from `from` to `to`: `cube`, or if `within` any in it.
    fn held(&self, of: impl Fn(&MemberKey) -> bool, cube: &CellKey, within: bool, (from, to): (Frame, Frame)) -> bool {
        from <= to
            && self.stays.iter().filter(|(m, _)| of(m)).any(|(_, stays)| {
                let first = stays.partition_point(|s| s.from <= from).saturating_sub(1);
                stays[first..].iter().take_while(|s| s.from <= to).any(|s| s.has_any(cube, within))
            })
    }

    /// Whether what `me` had of `cube`, and `within` of all in it, as it was at the start of frame `since`, was still the newest there was at the start
    /// of `at`: nobody else was there, or had it by a link, after `me` had it last. Those who are `gone` can't give theirs any more, so an older
    /// one counts.
    pub fn is_newest(
        &self,
        (cube, within): (&CellKey, bool),
        me: &MemberKey,
        (since, at): (Frame, Frame),
        gone: impl Fn(&MemberKey) -> bool,
    ) -> bool {
        let Some(to) = at.0.checked_sub(1).map(Frame) else { return true };
        let from = self.last_by(me, cube, at).map_or(since, |f| since.max(f.next()));
        // Of somebody who was heard again since, and whose time apart is in, it isn't that time that makes it old.
        let others = self.stays.iter().filter(|(m, _)| *m != me && !gone(m));
        // Mostly nobody was near it, and that is found at once, however long ago that was.
        let near = |way: &Way| within || way.latest(cube, 0, true, (from, to)).is_some();
        !others.into_iter().filter(|(_, way)| near(way)).any(|(m, stays)| {
            let first = stays.partition_point(|s| s.from <= from).saturating_sub(1);
            let these = stays[first..].iter().take_while(|s| s.from <= to).enumerate();
            these.filter(|(_, s)| s.has_any(cube, within)).any(|(i, s)| {
                let last = stays.get(first + i + 1).map_or(to, |next| Frame(next.from.0.saturating_sub(1)).min(to));
                self.counts(m, s.from.max(from), last)
            })
        })
    }

    /// Whether somebody but `me` who hadn't got this cell came to have it after `from`, up to `to`: what they said of it as of `from`
    /// doesn't hold any more. Of two who come to have it at `to` itself it is theirs who had it last before that; if both had it as
    /// long, they have the same.
    pub fn others_got(&self, cell: &CellKey, me: &MemberKey, (from, to): (Frame, Frame)) -> bool {
        self.stays.iter().filter(|(m, _)| *m != me).any(|(m, stays)| {
            let first = stays.partition_point(|s| s.from <= from);
            let mut had = first.checked_sub(1).is_some_and(|i| stays[i].has(cell));
            stays[first..].iter().take_while(|s| s.from <= to).any(|s| {
                let was = std::mem::replace(&mut had, s.has(cell));
                had && !was && (s.from < to || self.last_by(m, cell, to) > self.last_by(me, cell, to))
            })
        })
    }

    /// Whether anybody but `me` was present from `from` to `to` in `cube` or beside it, on its own level or, `within`, on any
    /// smaller one: then something may be other there than it was. It costs what the others signed since. Of a cell alone, what somebody
    /// did while `me` had it too doesn't count.
    pub fn others_came(&self, cube: &CellKey, within: bool, me: &MemberKey, time: (Frame, Frame)) -> bool {
        self.others_near((cube, within), 1, &[*me], (None, 0), time)
    }

    /// Whether what `me` has of `cell`, right as of `since`, may be another by `now` without their having been told. `all`: who is where
    /// now. As long as nobody is present in a cell, everybody is told what comes into it who was anywhere at the time ([`Range::told_since`]).
    /// So it is old only
    /// - if somebody else was in it since, before `me` was present there;
    /// - or beside it, before `me` was anywhere: something may have come into it from there;
    /// - or if what ran there because of somebody has turned out not to have ([`Self::end`]);
    /// - or if it came with a start, and was old there already ([`Self::began_with_all`]).
    ///
    /// Whatever they did while `me` was in it too doesn't count, however long the copy has been here: `me` was told
    /// of it. But a time when `me` wasn't there stays one, also if they have been there again since.
    pub fn is_old(&self, cell: &CellKey, me: &MemberKey, all: &Presences, time: (Frame, Frame)) -> bool {
        self.is_old_but_for(cell, &[*me], all, time)
    }

    /// Only that part of it which no state says of itself: somebody turned out later to have been gone from here since before the frame that this copy is right as of ([`Self::undoes`]), so
    /// it went on too long at whoever it is from. A word from after that was known cures it: whoever gave the copy has worked it out anew by then, and names what is other in it (@chunks-reviewer).
    pub fn was_undone(&self, cell: &CellKey, me: &MemberKey, all: &Presences, since: Frame) -> bool {
        self.is_undone((cell, false), all.range(me), since)
    }

    /// The same for the first of `who`, with nothing counted of what the others of them did. Somebody who wants to know whether their copy is as this
    /// one knows best what they did themselves: if the two are the same, theirs is right.
    pub fn is_old_but_for(
        &self,
        cell: &CellKey,
        who: &[MemberKey],
        all: &Presences,
        (since, now): (Frame, Frame),
    ) -> bool {
        let range = who.first().and_then(|m| all.range(m));
        // Whoever is linked to a cell is told as if they were there.
        let linked = who.first().and_then(|m| all.linked(m, cell));
        let first = |since: Option<Frame>| since.into_iter().chain(linked).min();
        let told = first(range.and_then(|r| r.since(cell))).unwrap_or(now).min(now);
        let ring = first(range.map(Range::told_since)).unwrap_or(now.next()).min(now.next());
        since < self.old_before
            || since < told && self.others_near((cell, false), 0, who, (range, 0), (since, told))
            || since < ring && self.others_near((cell, false), 1, who, (range, super::RING), (since, Frame(ring.0 - 1)))
            || self.is_undone((cell, false), range, since)
    }

    /// What [`Untold::is_old_in`](super::Untold::is_old_in) says, with everything gone through again for each cube: the tests compare the two.
    #[cfg(test)]
    pub(super) fn is_old_in(
        &self,
        cube: &CellKey,
        me: &MemberKey,
        all: &Presences,
        (since, now): (Frame, Frame),
    ) -> bool {
        let range = all.range(me);
        // Up to when they weren't told what comes into a place where nobody is.
        let not_yet = range.map_or(now, |r| Frame(r.told_since().0.saturating_sub(1)));
        since < self.old_before
            || self.others_near((cube, true), 0, &[*me], (range, 0), (since, now))
            || self.others_near((cube, true), 1, &[*me], (range, 0), (since, not_yet))
            || self.is_undone((cube, true), range, since)
    }

    /// `who` turns out to have been there only until `last`, or again from another frame on than was thought, and that is known here by `now`:
    /// whatever anybody had in between of a place that time ran in because of them, or of one beside it, went on too long or not at all.
    pub fn undoes(&mut self, who: &MemberKey, last: Frame, now: Frame) {
        let before = Frame(last.0.saturating_sub(1));
        let stays = self.stays.get(who).map_or(&[][..], |way| way);
        let there = stays[..stays.partition_point(|s| s.from <= before)].iter().rev().find_map(|s| s.range.clone());
        if let Some(there) = there {
            // Of the oldest ones every copy has been asked for again long ago.
            if self.undone.len() >= MOST_UNDONE {
                self.undone.remove(0);
            }
            self.undone.push(Undone { from: last, to: now, there });
        }
    }

    pub(super) fn is_undone(&self, of: (&CellKey, bool), told: Option<&Range>, since: Frame) -> bool {
        let is = |u: &Undone| u.from < since && since <= u.to && u.there.is_near(of, 1, told, u.from);
        self.undone.iter().any(is)
    }

    /// Whether anybody but `these` was present in `cube` from `from` to `to`, or at most `beside` cells from it, and `within` on any smaller
    /// level. Where a player whose range is `told` was told all along what they did, it doesn't count: their machine worked out what came of it
    /// as theirs did. So two who stand together don't ask each other for all that lies around them. Nor does what they did while the first of
    /// `these` had the cell, or had it at most so many cells from theirs. Of a cube, `within`, it may say so of more than there is in it.
    ///
    /// As a domain gets a range, everybody is everywhere until they sign where they are, one a moment later than the other. Until then all that they
    /// do goes to everybody, so here they count as where they sign to be then. Else all that there is would have to be asked for anew.
    ///
    /// Of a cell alone it costs the places they had near it, not how often they went from one to another: a copy may be as old as the session.
    pub(super) fn others_near(
        &self,
        of: (&CellKey, bool),
        beside: u32,
        these: &[MemberKey],
        (told, had): (Option<&Range>, u32),
        (from, to): (Frame, Frame),
    ) -> bool {
        let (cell, within) = of;
        if within || cell.level > MAX_LEVEL {
            return self.others_near_one_by_one(of, beside, these, (told, had), (from, to));
        }
        let all_along = |time| these.first().is_some_and(|me| self.had_all_along(me, cell, had, time));
        if from > to || all_along((from, to)) {
            return false;
        }
        self.stays.iter().filter(|(m, _)| !these.contains(m)).any(|(m, way)| {
            // The stay that was on at `from`, and the first one after `to`.
            let on = way.partition_point(|s| s.from <= from).saturating_sub(1);
            let end = way.partition_point(|s| s.from <= to);
            let joined = self.joined.iter().any(|j| j.who.contains(m));
            let counts = |i: usize| {
                let time = (way[i].from.max(from), way.last_frame(i, to));
                !all_along(time) && self.counts(m, time.0, time.1)
            };
            let everywhere = |i: usize| {
                let next = way.get(i + 1).and_then(|next| next.range.as_ref());
                next.or(way[i].range.as_ref())
                    .is_some_and(|r| r.is_near(of, beside.into(), told, way[i].from.max(from)))
            };
            if way.everywhere(to).take_while(|i| *i >= on).any(|i| everywhere(i) && counts(i)) {
                return true;
            }
            way.any_near(cell, beside.into(), (from, to), |c, n, stays| {
                // Since when all of these cells have been told of: whatever they did from then on doesn't count.
                let near =
                    |a: usize| (c.c[a] - n..=c.c[a] + n).filter(move |x| x.abs_diff(cell.c[a]) <= u128::from(beside));
                let since = |a: usize, x| told.and_then(|t| t.along(cell.level, a, x)).map_or(u64::MAX, |f| f.0);
                let told = (0..3).flat_map(|a| near(a).map(move |x| since(a, x))).max().unwrap_or(u64::MAX);
                if from.0 >= told {
                    return false;
                }
                let (first, after) =
                    (stays.start.max(on), stays.end.min(end).min(way.partition_point(|s| s.from.0 < told)));
                if first >= after {
                    return false;
                }
                if joined {
                    return (first..after).any(counts);
                }
                let time = (way[first].from.max(from), way.last_frame(after - 1, to));
                time.0 <= time.1 && !all_along(time)
            })
        })
    }

    /// The same with all their stays gone through one after the other.
    pub(super) fn others_near_one_by_one(
        &self,
        of: (&CellKey, bool),
        beside: u32,
        these: &[MemberKey],
        (told, had): (Option<&Range>, u32),
        (from, to): (Frame, Frame),
    ) -> bool {
        let cube = of.0;
        let all_along = |time| !of.1 && these.first().is_some_and(|me| self.had_all_along(me, cube, had, time));
        if from > to {
            return false;
        }
        // Whoever has cells in or beside the cube has some on its own level at most two from it, since all of theirs are about one
        // place. Mostly nobody does, and that is found at once.
        let any =
            |way: &Way| cube.level > MAX_LEVEL || way.latest(cube, 1 + i128::from(beside), false, (from, to)).is_some();
        self.stays.iter().filter(|(m, way)| !these.contains(m) && any(way)).any(|(m, stays)| {
            // The stay that was on at `from`, and those that began until `to`.
            let first = stays.partition_point(|s| s.from <= from).saturating_sub(1);
            let near = |i: usize, s: &Stay| {
                let next = || stays.get(first + i + 1).and_then(|next| next.range.as_ref());
                let was = match &s.range {
                    Some(Had::All) => next().or(s.range.as_ref()),
                    r => r.as_ref(),
                };
                was.is_some_and(|r| r.is_near(of, beside.into(), told, s.from.max(from)))
            };
            let on = stays[first..].iter().take_while(|s| s.from <= to).enumerate();
            on.filter(|(i, s)| near(*i, s)).any(|(i, s)| {
                let last = stays.get(first + i + 1).map_or(to, |next| Frame(next.from.0.saturating_sub(1)).min(to));
                let time = (s.from.max(from), last);
                !all_along(time) && self.counts(m, time.0, time.1)
            })
        })
    }

    /// Whether `who` had `cell` from `from` to `to` without a break, or had it at most `beside` cells from theirs.
    pub(super) fn had_all_along(&self, who: &MemberKey, cell: &CellKey, beside: u32, time: (Frame, Frame)) -> bool {
        let all = self.stays.get(who).and_then(|way| way.all_along(cell, beside.into(), time));
        all.unwrap_or_else(|| self.had_all_along_one_by_one(who, cell, beside, time))
    }

    /// The same with all their stays gone through one after the other.
    pub(super) fn had_all_along_one_by_one(
        &self,
        who: &MemberKey,
        cell: &CellKey,
        beside: u32,
        (from, to): (Frame, Frame),
    ) -> bool {
        let stays = self.stays.get(who).map_or(&[][..], |way| way);
        // The one that was on at `from`, if there was any yet, and those that began until `to`.
        let Some(first) = stays.partition_point(|s| s.from <= from).checked_sub(1) else { return false };
        let near = |s: &Stay| match &s.range {
            Some(Had::Zone(z)) => {
                let n = i128::from(z.cells) + i128::from(beside);
                z.centres.at(cell.level).is_some_and(|c| (0..3).all(|a| (c.c[a] - cell.c[a]).abs() <= n))
            }
            Some(Had::All) => true,
            None => false,
        };
        // Of two from the same frame on only the later one was there.
        let on = |i: usize| i == first || stays.get(i + 1).is_none_or(|next| next.from > stays[i].from);
        let these = (first..stays.len()).take_while(|i| stays[*i].from <= to).filter(|i| on(*i));
        these.map(|i| &stays[i]).all(|s| s.has(cell) || near(s))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use pe_core::Offset;
    use pe_core::coords::Pos;

    use super::super::{Event, ORDINARY, Presences};
    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const YOU: MemberKey = MemberKey([2; 32]);

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    fn cell(level: i32, x: i128) -> CellKey {
        CellKey { level, c: [x, 0, 0] }
    }

    /// Against every cell near it: whatever the zone holds, each cube around that meets it, and no other does.
    #[test]
    fn a_cube_meets_a_zone_if_one_of_its_cells_lies_in_it() {
        let zone = Zone { centres: Centres::of(at(37.0), ORDINARY - 3).expect("a place"), cells: 1 };
        let mut around = std::collections::BTreeSet::new();
        for level in ORDINARY - 3..=ORDINARY + 2 {
            let on = zone.on(level);
            assert_eq!(on.len(), 27);
            for c in on {
                assert!(zone.holds(&c));
                for up in 0..=(ORDINARY + 2 - level) {
                    around.insert(CellKey { level: level + up, c: c.c.map(|v| v >> up) });
                }
            }
        }
        for level in ORDINARY - 3..=ORDINARY + 2 {
            for i in 0..12i128.pow(3) {
                let c =
                    CellKey { level, c: [i / 144 - 4 + (1 << (ORDINARY + 2 - level)), i / 12 % 12 - 6, i % 12 - 6] };
                assert_eq!(zone.meets(&c), around.contains(&c), "{c:?}");
            }
        }
        assert!(zone.on(ORDINARY - 4).is_empty() && !zone.holds(&cell(ORDINARY - 4, 0)));
        let mut b = Vec::new();
        zone.encode(&mut b);
        assert_eq!(Zone::decode(&mut &b[..]), Some(zone));
        b.pop();
        super::super::write_varint(&mut b, i128::from(MOST_ZONE) + 1);
        assert_eq!(Zone::decode(&mut &b[..]), None);
    }

    /// Whoever was there or next door meanwhile may have changed something; whoever was there before, elsewhere, or is this
    /// player, hasn't. Red without the cells beside it, and with the stay left out that was on when it began.
    #[test]
    fn a_place_is_doubted_only_if_somebody_else_was_there() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        // The other one stands in cell 10, and from frame 1,000 in cell 20.
        stands(YOU, 100, 1, 10.5 * 32.0);
        stands(YOU, 1_000, 2, 20.5 * 32.0);
        stands(ME, 100, 1, 0.5 * 32.0);
        let came = |x, from, to| t.others_came(&cell(ORDINARY, x), false, &ME, (Frame(from), Frame(to)));
        assert!(came(10, 500, 600) && came(11, 500, 600) && came(12, 500, 600), "there, in range, next door");
        assert!(!came(13, 500, 600) && !came(0, 500, 600));
        assert!(!came(10, 1_000, 2_000) && came(20, 500, 1_000) && !came(20, 500, 999));
        assert!(!came(10, 0, 99) && !came(10, 700, 600));
        // A cube of 256 m has cell 10 in it, and nobody is in it on its own level.
        let cube = cell(ORDINARY + 3, 1);
        assert!(t.others_came(&cube, true, &ME, (Frame(500), Frame(600))));
        assert!(!t.others_came(&cell(ORDINARY, 40), true, &ME, (Frame(0), Frame(2_000))));
    }

    /// One stands in cell 10, and this player comes to the same place at frame 500, and was nowhere before. What the other one does is told to this player from there on,
    /// and so is what comes into any place where nobody is, however far away. From before that they may have done something there. Once they stand a cell further, only
    /// what they are in themselves is old here, and what lies beside them still isn't. A cube never says less than any cell in it. Red
    /// with whoever is beside a cell counted all the time, and with nobody beside it counted before this player was anywhere.
    #[test]
    fn a_place_nobody_is_in_is_old_only_as_of_before_i_was_anywhere() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let floor = ORDINARY - 3;
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), floor).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        stands(YOU, 100, 1, 10.5 * 32.0);
        stands(ME, 500, 1, 10.5 * 32.0);
        stands(YOU, 1_000, 2, 11.5 * 32.0);
        let is_old = |x, since, now| {
            let all = t.at(Frame(now));
            t.is_old(&cell(ORDINARY, x), &ME, &all, (Frame(since), Frame(now)))
        };
        assert!(!is_old(12, 500, 900) && !is_old(8, 500, 900), "nobody is in it, and I am told what comes into it");
        assert!(is_old(12, 499, 900) && is_old(8, 400, 900), "not before I came");
        assert!(is_old(12, 600, 1_000), "they are in 12 now");
        assert!(!is_old(13, 600, 1_000), "nobody is in 13, and I am told what comes into it from beside it");
        assert!(!is_old(8, 600, 2_000) && !is_old(9, 600, 2_000) && !is_old(11, 600, 2_000));
        // This player got their whole world from somebody as of frame 700: what was right only before that was old there already.
        let mut whole = t.clone();
        whole.began_with_all(Frame(700));
        let all = whole.at(Frame(900));
        let is = |x, since| whole.is_old(&cell(ORDINARY, x), &ME, &all, (Frame(since), Frame(900)));
        assert_eq!(
            [(12, 699), (12, 700), (8, 500), (8, 800)].map(|(x, since)| is(x, since)),
            [true, false, true, false]
        );

        // What they did while I was told makes nothing old later, however long my copy has been here.
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), floor).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        stands(ME, 3_000, 2, 100.5 * 32.0);
        stands(YOU, 3_000, 3, 200.5 * 32.0);
        stands(ME, 4_000, 3, 10.5 * 32.0);
        let is_old = |x, since, now| {
            let all = t.at(Frame(now));
            t.is_old(&cell(ORDINARY, x), &ME, &all, (Frame(since), Frame(now)))
        };
        assert!(!is_old(10, 600, 4_100) && !is_old(9, 600, 4_100), "we left together");
        assert!(is_old(10, 499, 4_100), "before that I wasn't told");
        assert!(is_old(12, 600, 4_100), "in 12 they were alone");

        let mut some = 0;
        for (since, now) in [(600, 900), (400, 900), (600, 2_000)] {
            let (all, time) = (t.at(Frame(now)), (Frame(since), Frame(now)));
            for level in floor..=ORDINARY + 2 {
                for i in 0..20i128.pow(2) {
                    let up = level - ORDINARY;
                    let middle = if up < 0 { 11 << -up } else { 11 >> up };
                    let cube = CellKey { level, c: [middle + i / 20 - 10, i % 20 - 10, 0] };
                    let any = t.is_old_in(&cube, &ME, &all, time);
                    let mut below = vec![cube];
                    while let Some(c) = below.pop() {
                        let is = t.is_old(&c, &ME, &all, time);
                        assert!(any || !is, "{c:?} in {cube:?}, {time:?}");
                        some += u64::from(any);
                        let eight = (0..8).map(|i| [i & 1, i >> 1 & 1, i >> 2]);
                        let eight = eight.map(|d| std::array::from_fn(|a| 2 * c.c[a] + d[a]));
                        let eight = eight.map(|small| CellKey { level: c.level - 1, c: small });
                        below.extend(eight.filter(|_| c.level > floor));
                    }
                    // Two who stand together ask each other nothing.
                    assert!(!any || since != 600 || now != 900, "{cube:?}");
                }
            }
        }
        assert!(some > 0, "it tests nothing");
    }

    /// Where something may be old in a cube, something may be in each larger cube around it: whoever walks asks for 64 cubes at once and
    /// looks at none of them if nothing in the large one may be (pe-world's `World::lacks`). Wherever three players stood and for how
    /// long, also if one of them turned out to have been gone. Red with nobody beside a cube counted.
    #[test]
    fn a_cube_is_doubted_if_anything_in_it_is() {
        const ALL: [MemberKey; 3] = [ME, YOU, MemberKey([3; 32])];
        let (floor, top) = (ORDINARY - 1, ORDINARY + 3);
        let (mut sure, mut old) = (0u64, 0u64);
        for seed in 1..=80u64 {
            let mut n = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut dice = |of: u64| {
                n ^= n << 13;
                n ^= n >> 7;
                n ^= n << 17;
                n % of
            };
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1 + dice(2) as u32), members: vec![] });
            let mut now = 0;
            for turn in 0..12u64 {
                now += dice(200);
                let who = ALL[if turn < 3 { turn } else { dice(3) } as usize];
                let place = Offset(std::array::from_fn(|_| (dice(12) as f64 - 5.5) * 32.0));
                let centres = Centres::of(Pos::ORIGIN.checked_add(place).expect("in range"), floor).expect("a place");
                t.add(Frame(now), turn, Event::Signed { who, centres, jumps: true });
            }
            if dice(2) == 0 {
                t.undoes(&YOU, Frame(now / 2), Frame(now * 3 / 4));
            }
            now += 1 + dice(100);
            let all = t.at(Frame(now));
            for _ in 0..200 {
                let time = (Frame(dice(now)), Frame(now));
                let c: [i128; 3] = std::array::from_fn(|_| i128::from(dice(48)) - 24);
                let cubes = (floor..=top).map(|level| CellKey { level, c: c.map(|x| x >> (level - floor)) });
                let mut smaller = false;
                for cube in cubes {
                    let itself = t.is_old(&cube, &ME, &all, time);
                    let any = t.is_old_in(&cube, &ME, &all, time);
                    assert!(any || !itself && !smaller, "seed {seed}, {cube:?}, {time:?}");
                    (smaller, old) = (any, old + u64::from(itself));
                }
                sure += u64::from(!smaller);
            }
        }
        assert!(sure > 1_000 && old > 1_000, "it tests nothing: {sure}, {old}");
    }

    /// Somebody crashed at frame 300, and that is known only at 800. A copy from in between has what ran in their place after that, so it's old, and
    /// one from after 800 isn't. Nor is one from before, or of a place where they weren't. Red without it.
    #[test]
    fn what_ran_because_of_somebody_who_was_gone_makes_a_copy_old() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        for (who, f, x) in [(YOU, 100, 10.5), (ME, 100, 14.5)] {
            let centres = Centres::of(at(x * 32.0), ORDINARY).expect("a place");
            t.add(Frame(f), 1, Event::Signed { who, centres, jumps: true });
        }
        let gap = |last, again: Option<u64>| crate::statement::Gap {
            begun: Frame(360),
            last: Frame(last),
            again: again.map(Frame),
        };
        assert_eq!(t.end(YOU, &gap(300, None)), Some(Frame(300)));
        let is_old = |t: &Trail, x, since| {
            let all = t.at(Frame(900));
            t.is_old(&cell(ORDINARY, x), &ME, &all, (Frame(since), Frame(900)))
        };
        // Where nobody is, beside theirs.
        assert!(!is_old(&t, 12, 500), "it tests nothing");
        t.undoes(&YOU, Frame(300), Frame(800));
        assert_eq!([250, 300, 301, 500, 800, 801].map(|f| is_old(&t, 12, f)), [false, false, true, true, true, false]);
        assert!(!is_old(&t, 14, 500) && !is_old(&t, 16, 500), "they weren't there");
        let undone = |x, f| t.was_undone(&cell(ORDINARY, x), &ME, &t.at(Frame(900)), Frame(f));
        assert_eq!(
            [(12, 300), (12, 301), (12, 800), (12, 801), (14, 500)].map(|(x, f)| undone(x, f)),
            [false, true, true, false, false]
        );
        // The same end again is no news, an earlier one is.
        assert_eq!((t.end(YOU, &gap(300, None)), t.end(YOU, &gap(280, None))), (None, Some(Frame(280))));
        assert_eq!((t.end(YOU, &gap(280, Some(600))), t.end(YOU, &gap(280, Some(600)))), (Some(Frame(600)), None));
    }

    /// Three players walk to and fro along a line of cells, and throw something into cells now and then. All of them hold the whole line. Whoever is
    /// present in a cell is told what comes into it, and where nobody is, everybody is. Each asks for the cells around them again only while those are old,
    /// of somebody whose copy isn't; or hears that it's the same as theirs is, but for what they did themselves. Then no copy that counts as right, however
    /// far away, ever lacks anything that was thrown, or has too much.
    ///
    /// Red with whoever is in the cell not counted, and with only those told who have it beside their range.
    #[test]
    fn whoever_has_a_copy_that_is_not_old_has_all_that_was_thrown_into_it() {
        const ALL: [MemberKey; 3] = [ME, YOU, MemberKey([3; 32])];
        const LAG: u64 = 20;
        let mut n = 0x9e37_79b9_7f4a_7c15_u64;
        let mut dice = |of: u64| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n % of
        };
        let (mut compared, mut thrown, mut stuck, mut asked, mut far) = (0u64, 0u64, 0u64, 0u64, 0u64);
        for _ in 0..30 {
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
            let mut at_x = [20i128, 23, 26];
            // What was thrown into each cell, and when; and each one's copy with the frame it was right at.
            let mut truth: BTreeMap<i128, Vec<(u64, u64)>> = BTreeMap::new();
            let mut copies: [BTreeMap<i128, (u64, BTreeSet<u64>)>; 3] =
                std::array::from_fn(|_| (5..=41).map(|x| (x, (0, BTreeSet::new()))).collect());
            let mut told: [Vec<(i128, u64, u64)>; 3] = Default::default();
            for now in (10..4_000u64).step_by(10) {
                for (i, who) in ALL.iter().enumerate() {
                    if now == 10 || dice(12) == 0 {
                        at_x[i] = (at_x[i] + dice(3) as i128 - 1).clamp(15, 31);
                        let centres = Centres::of(at((at_x[i] as f64 + 0.5) * 32.0), ORDINARY).expect("a place");
                        t.add(Frame(now), now, Event::Signed { who: *who, centres, jumps: false });
                    }
                }
                let all = t.at(Frame(now));
                let range = |i: usize| all.range(&ALL[i]).expect("they signed it");
                let as_of = now.saturating_sub(LAG);
                let mut comes: Vec<(i128, u64)> = Vec::new();
                if dice(3) == 0 {
                    // One throws something into a cell of theirs, or as far as three cells from those.
                    let x = at_x[dice(3) as usize] + dice(9) as i128 - 4;
                    thrown += 1;
                    comes.push((x, thrown));
                }
                // Of what lies in a cell now, what had come into it by then.
                let then = |truth: &BTreeMap<i128, Vec<(u64, u64)>>, x: i128, of: Option<&BTreeSet<u64>>| {
                    let before = truth.get(&x).into_iter().flatten().filter(|(f, _)| *f < as_of).map(|(_, id)| *id);
                    before.filter(|id| of.is_none_or(|all| all.contains(id))).collect::<BTreeSet<u64>>()
                };
                for i in 0..3 {
                    for x in at_x[i] - 2..=at_x[i] + 2 {
                        let (c, mine) = (cell(ORDINARY, x), copies[i].get(&x));
                        let is_old = |since: u64| t.is_old(&c, &ALL[i], &all, (Frame(since), Frame(now)));
                        if mine.is_some_and(|(since, _)| !is_old(*since)) {
                            continue;
                        }
                        // A copy is given as of a frame, and has to be right as of that.
                        let (mut given, mut same, mut nobody) = (false, false, true);
                        for j in (0..3).filter(|j| *j != i) {
                            let Some((since, had)) = copies[j].get(&x) else { continue };
                            nobody = false;
                            let old =
                                |who: &[MemberKey]| t.is_old_but_for(&c, who, &all, (Frame(*since), Frame(as_of)));
                            let theirs = then(&truth, x, Some(had));
                            if !old(&[ALL[j]]) {
                                let right = then(&truth, x, None);
                                assert_eq!(theirs, right, "{j} gives {x} at {now}, right since {since}");
                                given = true;
                            } else if !old(&[ALL[j], ALL[i]]) {
                                same |= mine.is_some_and(|(_, mine)| then(&truth, x, Some(mine)) == theirs);
                            }
                        }
                        asked += 1;
                        // What nobody has comes from where it is kept.
                        if given || nobody {
                            let since = told[i].iter().filter(|(y, f, _)| *y == x && *f >= as_of).map(|(.., id)| *id);
                            let has = then(&truth, x, None).into_iter().chain(since).collect();
                            copies[i].insert(x, (as_of, has));
                        } else if let Some((since, _)) = copies[i].get_mut(&x) {
                            if same { *since = as_of } else { stuck += 1 }
                        }
                    }
                }
                for (x, id) in comes {
                    let c = cell(ORDINARY, x);
                    let nobody = (0..3).all(|i| !range(i).holds(&c));
                    truth.entry(x).or_default().push((now, id));
                    for i in 0..3 {
                        if nobody || range(i).holds(&c) {
                            told[i].push((x, now, id));
                            copies[i].entry(x).and_modify(|(_, has)| _ = has.insert(id));
                        }
                    }
                }
                for i in 0..3 {
                    for (x, (since, has)) in &copies[i] {
                        let time = (Frame(*since), Frame(now));
                        if t.is_old(&cell(ORDINARY, *x), &ALL[i], &all, time) {
                            continue;
                        }
                        let right: BTreeSet<u64> = truth.get(x).into_iter().flatten().map(|(_, id)| *id).collect();
                        assert_eq!(*has, right, "{i}'s copy of {x} at {now}, right since {since}, of {at_x:?}");
                        far += u64::from(!right.is_empty() && (x - at_x[i]).abs() > 2);
                        compared += u64::from(!right.is_empty());
                    }
                }
            }
        }
        println!(
            "{thrown} thrown, {compared} compared, {far} of them farther away, {asked} asked for, {stuck} times nobody could say"
        );
        assert!(compared > 10_000 && asked > 1_000 && far > 10_000, "it tests nothing");
    }

    /// What somebody had of a place is the newest until another one was there after them, or had it by a link. Whoever is gone doesn't count, for
    /// theirs can't be had. If they were there together and one stayed on, theirs is newer; and nobody else's is while they are there themselves.
    /// Red with everybody counted who was there since it came into memory.
    #[test]
    fn what_is_in_memory_is_the_newest_until_somebody_else_was_there() {
        let third = MemberKey([3; 32]);
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        // Both are in cell 10 from 100 on. This player goes at 500 and the other one at 600. A third one is there from 900 to 950.
        let (there, away) = (10.5 * 32.0, 40.5 * 32.0);
        for (who, goes) in [(ME, 500), (YOU, 600)] {
            stands(who, 100, 1, there);
            stands(who, goes, 2, away);
        }
        stands(third, 900, 1, there);
        stands(third, 950, 2, away);
        let is = |who: MemberKey, since: u64, at: u64, gone: Option<MemberKey>| {
            t.is_newest((&cell(ORDINARY, 10), false), &who, (Frame(since), Frame(at)), |m| gone == Some(*m))
        };
        assert!(is(ME, 0, 400, None) && is(ME, 0, 500, None), "while they are there");
        assert!(!is(ME, 0, 501, None) && !is(ME, 0, 800, None), "the other one stayed on");
        assert!(is(ME, 0, 800, Some(YOU)), "who is gone");
        assert!(is(YOU, 0, 800, None) && is(YOU, 0, 900, None) && !is(YOU, 0, 901, None));
        // It came into memory without anybody going there.
        assert!(is(ME, 600, 800, None) && !is(ME, 600, 901, None));
        let cube = |at: u64| t.is_newest((&cell(ORDINARY + 3, 1), true), &YOU, (Frame(0), Frame(at)), |_| false);
        assert!(!cube(901), "a cube with cell 10 in it");
    }

    /// Two sides are one again: where the other one was while they were apart doesn't make a place here old, but where they were before
    /// and after it does, and so does whoever else was there. Their end is no end then. Red with the time apart counted, with all of a
    /// longer stay left out, with somebody else's left out too, and with the end kept.
    #[test]
    fn where_the_other_side_was_makes_nothing_old_once_that_is_in() {
        let third = MemberKey([3; 32]);
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let stands = |t: &mut Trail, who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        stands(&mut t, YOU, 100, 1, 10.5 * 32.0);
        stands(&mut t, third, 100, 1, 50.5 * 32.0);
        t.add(Frame(1_000), 0, Event::Ended { who: YOU, begun: Frame(1_060) });
        assert_eq!(t.at(Frame(1_500)).present(&YOU, &cell(ORDINARY, 10)), None);
        // Apart from 1,000 to 2,000. Meanwhile they walked to 20 and back, and the third one to 60.
        t.joined([YOU].into(), Frame(1_000), Frame(2_000));
        stands(&mut t, YOU, 1_200, 2, 20.5 * 32.0);
        stands(&mut t, YOU, 1_800, 3, 10.5 * 32.0);
        stands(&mut t, third, 1_300, 2, 60.5 * 32.0);
        let came = |x, from, to| t.others_came(&cell(ORDINARY, x), false, &ME, (Frame(from), Frame(to)));
        assert!(!came(20, 500, 3_000) && !came(10, 1_000, 2_000) && !came(10, 1_300, 2_000));
        assert!(came(10, 500, 1_500), "they had been there before");
        assert!(came(10, 1_000, 2_001) && came(10, 2_500, 3_000), "and still were after it");
        assert!(came(60, 1_000, 2_000), "the third one was on this side");
        assert!(t.at(Frame(1_500)).present(&YOU, &cell(ORDINARY, 20)).is_some(), "their time had never ended");
        assert_eq!(t.last_by(&YOU, &cell(ORDINARY, 20), Frame(5_000)), Some(Frame(1_799)));
        // If they really are gone, that is named anew.
        t.add(Frame(2_500), 0, Event::Ended { who: YOU, begun: Frame(2_560) });
        assert_eq!(t.at(Frame(3_000)).present(&YOU, &cell(ORDINARY, 10)), None);
    }

    /// A domain that is all there gets a range, and the other one says a moment later than I where they are. From then on only what is around them may be
    /// another than I have it. Red with them taken for everywhere until then: all there is would be old for me.
    #[test]
    fn whoever_says_later_where_they_are_was_not_everywhere() {
        let mut p = Presences::of_everything([ME, YOU]);
        p.set_reach(Reach::Cells(2), [ME, YOU], Frame(100));
        let mut t = Trail::new(60, Frame(100), p);
        let mut stands = |who, f, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), 1, Event::Signed { who, centres, jumps: true });
        };
        stands(ME, 101, 16.0);
        stands(YOU, 104, 20.5 * 32.0);
        t.add(Frame(2_000), 0, Event::Reach { reach: Reach::Cells(8), members: vec![] });
        let (all, time) = (t.at(Frame(2_001)), (Frame(100), Frame(2_001)));
        let old = |x| t.is_old(&cell(ORDINARY, x), &ME, &all, time);
        assert_eq!([0, 6, 8].map(old), [false; 3], "neither was there");
        let old_in = |x| t.is_old_in(&cell(ORDINARY + 1, x), &ME, &all, time);
        assert_eq!([0, 3, 10].map(old_in), [false, false, true]);
        assert!(old(20) && old(18), "where the other one is");
    }

    /// Whoever goes on with the others' part keeps of their own what nobody else had since: where they stood it runs on, elsewhere
    /// it stands. Where others came after the end it is theirs, unless all of them say that they haven't got it. Red if whoever stood
    /// next door counts, if one who came after the end doesn't, if their word doesn't count, and if one who had left before the end
    /// does.
    #[test]
    fn whoever_goes_on_keeps_what_nobody_else_had_since() {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        let mut stands = |who, f, seq, x: f64| {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), seq, Event::Signed { who, centres, jumps: true });
        };
        // I stand in cell 0, have 1 and -1, and have seen 10 and 20 before. The other one was in 1 until frame 300, then in 10,
        // and goes to 3 after my part has ended at 1,000: they have 2 to 4 from there on. Then they come to where I stand.
        stands(ME, 100, 1, 0.5 * 32.0);
        stands(YOU, 100, 1, 1.5 * 32.0);
        stands(YOU, 300, 2, 10.5 * 32.0);
        stands(YOU, 1_500, 3, 3.5 * 32.0);
        stands(YOU, 1_700, 4, 0.5 * 32.0);
        let ended = |who, last: u64| Event::Ended { who, begun: Frame(last + 60) };
        t.add(Frame(1_000), 0, ended(ME, 1_000));
        // They found nothing in 0, and had 1 from me before my part ended. Of 3 they say it too, and I wasn't there.
        let nobodys = |c: &CellKey| [0, 3].iter().any(|x| *c == cell(ORDINARY, *x));
        let time = (Frame(1_000), Frame(2_000));
        let of = |x, within, since| t.left_to(&ME, &cell(ORDINARY, x), within, Frame(since), time, &nobodys);
        // Of the time between two frames: what they had for a part of it counts, and what I had alone doesn't.
        let had = |x, from, to| t.others_had(&ME, &cell(ORDINARY, x), (Frame(from), Frame(to)));
        assert_eq!(
            [(1, 250, 900), (1, 400, 900), (10, 400, 900), (-1, 0, 1_400)].map(|(x, a, b)| had(x, a, b)),
            [true, false, true, false]
        );
        assert_eq!([-1, 0, 1].map(|x| of(x, false, 100)), [Left::Theirs, Left::Runs, Left::Theirs]);
        assert_eq!([2, 3, 4].map(|x| of(x, false, 100)), [Left::Theirs, Left::Stands, Left::Theirs]);
        assert_eq!((of(10, false, 200), of(10, false, 1_600)), (Left::Theirs, Left::Stands));
        assert_eq!((of(20, false, 200), of(20, true, 200)), (Left::Stands, Left::Stands));
        assert_eq!((of(0, true, 100), of(2, true, 100)), (Left::Parts, Left::Parts));
        // A cube of 256 m with all of these.
        let all = t.left_to(&ME, &cell(ORDINARY + 3, 0), true, Frame(100), time, &nobodys);
        assert_eq!(all, Left::Parts);
    }

    /// Two whose parts ended at the same frame in the same place: whoever goes on first has it, and it is theirs for the other one, though
    /// that one had heard before that nobody has it. Red with that word taken as good for ever, and with nobody asked who had it longer.
    #[test]
    fn of_two_whose_parts_ended_in_one_place_the_first_to_go_on_has_it() {
        let place = cell(ORDINARY, 0);
        for (first, second) in [(ME, YOU), (YOU, ME)] {
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
            for who in [ME, YOU] {
                let centres = Centres::of(at(0.5 * 32.0), ORDINARY).expect("a place");
                t.add(Frame(10), 1, Event::Signed { who, centres, jumps: true });
                t.add(Frame(100), 0, Event::Ended { who, begun: Frame(160) });
            }
            // Each heard at 900 that nobody has it.
            let of = |t: &Trail, me: MemberKey, now: u64| {
                let nobodys = |c: &CellKey| !t.others_got(c, &me, (Frame(900), Frame(now)));
                t.left_to(&me, &place, false, Frame(10), (Frame(100), Frame(now)), &nobodys)
            };
            assert_eq!(of(&t, first, 999), Left::Runs);
            t.add(Frame(1_000), 2, Event::GoesOn { who: first });
            assert_eq!((of(&t, first, 1_000), of(&t, second, 999)), (Left::Runs, Left::Runs));
            assert_eq!(of(&t, second, 1_500), Left::Theirs);
            // Whoever had it, left and came back has come to have it, too.
            t.add(Frame(1_100), 0, Event::Ended { who: first, begun: Frame(1_160) });
            t.add(Frame(1_300), 3, Event::GoesOn { who: first });
            let got = |from| t.others_got(&place, &second, (Frame(from), Frame(1_500)));
            assert!(got(1_050) && got(1_200) && !got(1_300));
            // Asked again as of a later frame, they still have it.
            assert!(!t.others_got(&place, &second, (Frame(1_300), Frame(1_500))));
        }
        // One part ended later: that one went on there without the other, so theirs is the newer one, whoever asks first.
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        for (who, last) in [(ME, 100), (YOU, 300)] {
            let centres = Centres::of(at(0.5 * 32.0), ORDINARY).expect("a place");
            t.add(Frame(10), 1, Event::Signed { who, centres, jumps: true });
            t.add(Frame(last), 0, Event::Ended { who, begun: Frame(last + 60) });
        }
        let of = |me, last| t.left_to(&me, &place, false, Frame(10), (Frame(last), Frame(1_000)), &|_| true);
        assert_eq!((of(ME, 100), of(YOU, 300)), (Left::Theirs, Left::Runs));
        // Both go on at the same frame: with the same end they have the same, else whoever had it longer.
        for (yours, theirs) in [(100, false), (300, true)] {
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
            for (who, last) in [(ME, 100), (YOU, yours)] {
                let centres = Centres::of(at(0.5 * 32.0), ORDINARY).expect("a place");
                t.add(Frame(10), 1, Event::Signed { who, centres, jumps: true });
                t.add(Frame(last), 0, Event::Ended { who, begun: Frame(last + 60) });
                t.add(Frame(1_000), 2, Event::GoesOn { who });
            }
            let got = |me| t.others_got(&place, me, (Frame(900), Frame(1_000)));
            assert_eq!((got(&ME), got(&YOU)), (theirs, false));
        }
    }
}
