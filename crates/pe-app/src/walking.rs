//! (Regions, step 3c; divergence.md 4.5g) A player walks, and the cells they come to are fetched from the others while they do:
//! which are wanted, whom to ask, and what becomes of an answer. `Sim` hands over the moment ([`Step`]); the cells are the replica's
//! ([`pe_seams::presence::walking::Walks`]), the asking is pe-diverge's ([`Cells`]).
//!
//! - **Every quarter of a second,** and as soon as an answer is in, it looks at what is lacking around the player and ahead of
//!   them ([`Loading`]).
//! - **Everybody gives as well as asks.** Whoever isn't sure that a cell of theirs is still as it was says so.
//! - **A second player is asked for the hashes** of what came, if there is one. The cells are in by then. If the two don't agree,
//!   a third one's word decides, or else that of whoever has been there longer, and the cells are fetched once more.
//! - **Two who stay apart** though they computed the same work their own part out again first. If that doesn't help they look for the
//!   cells it is, and what most of those who are present there have counts, or a fixed rule ([`differ`], `crate::mending`). No player is
//!   asked.
//! - **What is behind the player goes** only where somebody says that it may ([`Walking::with_places_going`]), which
//!   the game doesn't: until a place is saved elsewhere, this machine may have the last copy.
//!
//! In a domain that is there whole for everybody none of it runs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use pe_diverge::cells::MAX_ACTS;
use pe_diverge::cells::signed_bytes;
use pe_diverge::exchange::Lately;
use pe_diverge::{CellEvent, Cells, CellsProof, Want};
use pe_seams::cubes::{EVERYTHING, cube_at};
use pe_seams::presence::walking::{
    Came, CellAsk, Gave as Gives, LinkCounts, Making, MayBeOld, Newly, NotTaken, Says, Sees, Walks, Wanted, Zone,
};
use pe_seams::presence::{
    Centres, Event, GROUND, Going, Lack as Lacking, Loading, ORDINARY, Presences, Range, Reach, SMALL, Trail, Untold,
    Whom,
};
use pe_seams::quick::QuickMap;
use pe_seams::returning::{OldIs, OldPlace};
use pe_seams::statement::{Lack, Part};
use pe_seams::told::Carries;
use pe_seams::{
    Agreement, CellKey, Class, Frame, Hash, HostTime, LineId, MemberKey, Offset, Pos, Replica, Sealed, Signature,
    SignedEntry,
};

use pe_world::WorldSnapshot;
use pe_world::presence::{Copied, Start};
use pe_world::savelog::{Note, Until};
use pe_world::walk::CellsNow;

use crate::asked_before::{Before, CameIn};
use crate::gave::{Gave, Late};
use crate::mending::{Mend, Whose, later, verdict};

pub mod differ;
mod handed;
mod held;
mod waited;
pub(crate) use handed::LEANS;

use differ::Differ;
use handed::{At, Else, Handed, Own};
use held::{Answer, Held};

/// How long between two looks at what is lacking.
pub const ROUND: Duration = Duration::from_millis(250);
/// So long at most a tick answers what others ask for, but for one that takes longer by itself. The rest waits in a line: whoever asks doesn't notice a few ticks, and whoever plays here
/// notices a tick of half a second (@engine-architect).
const ANSWERS_FOR: Duration = Duration::from_millis(8);
/// So many places at least are gone into for one answer, however long they take.
const LEAST_AT_ONCE: usize = 16;
/// How many cells of the range's border are wanted with it, and kept, on every side.
pub(crate) const WANTED: u32 = pe_seams::presence::RING;
const KEPT: u32 = 2;
/// How long somebody is waited for who says nothing when they're asked for a cell in which they aren't themselves. After that it goes on without
/// them, or one who never says anything would keep every place that nobody has from beginning, and every older copy in doubt.
const SAYS_NOTHING: Duration = Duration::from_secs(10);
/// The same for somebody who is in the place, so that they have it: after that they count for it as if they were away. And for how long a place is owed to nobody since somebody who can be asked has a newer
/// one, but doesn't give it. If what counts then isn't what they have, their statements show it (`regions/102`, rows 41 and 42; @engine-architect, @chunks-reviewer).
const HAS_IT_AND_SAYS_NOTHING: Duration = Duration::from_secs(60);
/// For how long a place is owed to nobody at most while whoever has it newer keeps saying "not yet", their last word no longer than [`SAYS_NOTHING`] ago: putting in a return took them up to 186 s
/// (@chunks-reviewer).
const IT_IS_ON_ITS_WAY: Duration = Duration::from_secs(300);
/// How long whoever asks for a place may be told that it is in doubt here, if this player has been in it longest of all who can be asked. Then it counts as it is here ([`Walking::owes`]).
/// The one who has been there second longest waits twice as long, and so on.
const OWED_FOR: Duration = Duration::from_secs(5);
/// Whoever asked for a place so long ago may have it by now. One that doesn't come is asked for again at least every eight seconds.
const ASKED: Duration = Duration::from_secs(12);
/// Whoever hasn't been heard from for this long is asked after the others: they may have just dropped out, and a request that nobody answers holds
/// up its places for three seconds ([`pe_diverge::cells::SILENT`]).
const QUIET: Duration = Duration::from_secs(2);
/// The most cubes looked for at once: the next look finds the rest.
const MOST: usize = 512;
/// The most cells with something in them that go in one look: a few milliseconds' worth.
const GO_AT_ONCE: usize = 32;
/// Over how long the player's speed is measured.
const WAY: Duration = Duration::from_millis(500);
/// How long a cube that nobody has whole is asked for cell by cell.
const APART: Duration = Duration::from_secs(10);
/// After so long one of the largest cells that is still a guess is asked for once more ([`Walking::large_are_guesses`]).
const LARGE_AGAIN: Duration = Duration::from_secs(1);
/// How long a place that this player is in may be a guess before somebody else who is in it is asked for theirs: most end by themselves once all that lies there is known. If nobody has it for
/// certain either, it is asked for again after the first of these, twice as long each time up to the second. And after how long it is said in the log.
const GUESS_FOR: Duration = Duration::from_secs(3);
const GUESS_AGAIN: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(30)];
/// But for the first of these it is never longer than the second. Most guesses end within some seconds for whoever was there first, and only a question brings that here: with the last pause eight seconds long, whoever was
/// cut off just then took the guess along, and each return of theirs began with it (case 45, `l45-1221a`, `d`; batch 1232).
const GUESS_NEW: [Duration; 2] = [Duration::from_secs(30), Duration::from_secs(2)];
const GUESS_SAID: Duration = Duration::from_secs(10);
/// How often it is said for whose word a place waits.
const OWES_SAID: Duration = Duration::from_secs(30);
/// How often all of them have to have been asked in vain before one of those who only guess it is taken at their word: one may be about to have it.
const GUESS_ROUNDS: u32 = 3;
/// How long what nobody has is waited for because somebody who is linked isn't one with this side yet: it may be theirs.
const NOT_YET_ONE: Duration = Duration::from_secs(60);
/// How long a second player's word is waited for.
const WORD: Duration = Duration::from_secs(10);
/// For how many seconds a cube that came with other actions is asked for again, and it is said again that one is another now. Longer than an
/// action that goes in late can lie back.
pub(crate) const CAME_FOR: u64 = 60;
const _: () = assert!(CAME_FOR as f64 > 2.0 * pe_seams::holding::TAKE_OVER_S);
/// How long a place that may be another's by now is asked for before a player who goes on with the others' part puts in what was their own.
const ONCE_MORE: Duration = Duration::from_secs(5);
/// How soon what was worked out with other actions than this machine has is asked for again.
const UNLIKE: Duration = Duration::from_secs(2);
/// How often the log says of looks that would have had no end, or that went into too many cubes, that there were more.
const LOOKS_AGAIN: Duration = Duration::from_secs(60);
/// How long two have to be apart before anything is done about it, how long an answer is waited for then, and how long all of it
/// may take.
const MEND_AFTER: Duration = Duration::from_secs(pe_seams::tie::STANDS_S);
const MEND_WAIT: Duration = Duration::from_secs(3);
const MEND_WITHIN: Duration = Duration::from_secs(60);
/// How long a place that is kept elsewhere goes on being brought for somebody who asked for the older copy.
const BRINGS: Duration = Duration::from_secs(30);
/// Whoever gave something wrong isn't asked for this long.
const SHUNNED: Duration = Duration::from_secs(60);

/// How many seconds what came of the place this player is about to be in may be older than the newest there is to ask for, to go
/// there. What happens there after that they are told once they are present, or they fetch it then.
const NEW_FOR: u64 = 2;
/// For how many seconds all around that place is asked for as of the same frame. Others keep what they give for 24 s, and what was asked for last has
/// to come within that too.
const ONE_FRAME: u64 = 16;
/// For how many seconds the entries are read again with each look while somebody's may still come late.
const READ_AGAIN: u64 = 20;

/// What was fetched and given so far, for the log and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalkCounts {
    /// Cubes that came, those that were as they had been, and the things in them.
    pub came: u64,
    pub same: u64,
    pub things: u64,
    pub bytes: u64,
    /// Answers that weren't what was asked for or what their giver said, and those that came too late.
    pub wrong: u64,
    pub late: u64,
    /// Requests answered for others.
    pub given: u64,
    /// Cubes a second player had otherwise, and those that nobody had.
    pub differed: u64,
    pub nobody: u64,
    /// Cells let go.
    pub let_go: u64,
    /// Searches for the cells in which two differ, and the cells taken from others because of them.
    pub mends: u64,
    pub mended: u64,
    /// Places beside this player's that nobody has and that stand here from an older copy, or empty; and how many of them were used.
    pub stood_in: u64,
    pub used: u64,
    /// Copies that are right as of a later frame without anybody having been asked.
    pub renewed: u64,
    /// Cells in which two differ and into which this player went with a copy that counted as right.
    pub trusted: u64,
    /// Times this machine worked its own part out again because of another player's, and those in which that changed something.
    pub again_alone: u64,
    pub cured_alone: u64,
    /// Cells that differed and stayed or were taken because most had them so, and because the fixed rule said so.
    pub by_most: u64,
    pub by_rule: u64,
    /// Cells that counted as they are here by that rule, but were taken from the other all the same, since nobody fetched them.
    pub yielded: u64,
    /// Cells of which both players fetched the other's version at the same time, so that they only swapped.
    pub swapped: u64,
    /// Cubes of which it was asked what was done there before this player was.
    pub before: u64,
    /// Cubes that were asked for once more since an action from before their frame came later than they did.
    pub again: u64,
    /// Those of them of which whoever gave them said so.
    pub told: u64,
    /// (Step 4b) Cells that began from a copy: what a slow player had to themselves when their part ended, or the newest older one.
    pub handed: u64,
    /// Cells that stayed as they are here, since nobody who has them otherwise gives them ([`Walking::stays_own`]).
    pub stayed: u64,
}

/// The moment, and whom to ask.
pub struct Step<'a> {
    pub me: MemberKey,
    pub line: LineId,
    /// The player's head.
    pub at: Option<Pos>,
    pub now: HostTime,
    pub hz: u32,
    /// Whom this machine has a link to.
    pub linked: &'a [MemberKey],
    /// (Regions, step 4) Those of them whose world and this one aren't put together yet after a time apart: what they have isn't asked
    /// for, since it isn't what both did.
    pub apart: &'a [MemberKey],
    /// Those of them who are heard again: they aren't simply away, but their world and this one are about to be put together. Until then this one is the world of before that.
    pub returns: &'a [MemberKey],
    /// Who is where, in the newest state.
    pub all: &'a Presences,
    /// The domain's steps before this session began.
    pub steps_before: u64,
    /// While another world is fetched beside this player's own ([`crate::leap`]): whether their own has a cell.
    pub behind: Option<&'a dyn Fn(&CellKey) -> bool>,
    /// This player's part has ended, or is about to, and they have yet to go on: the last frame of it that they stated. What is asked of
    /// them as of then or earlier they answer from their own world ([`Walking::give_own`]).
    pub ended: Option<Frame>,
    /// Everybody's actions from before this frame are here: what is given for others' copies is as of no later one.
    pub horizon: Frame,
}

/// A second player's word that is waited for.
#[derive(Clone, Debug)]
struct Word {
    at: Frame,
    from: MemberKey,
    zone: Zone,
    cells: Vec<(CellAsk, Hash)>,
    /// What the giver said of the actions, checked.
    proof: CellsProof,
    /// Who was asked, and what they said of each: whether it is the same.
    asked: Vec<MemberKey>,
    until: HostTime,
}

/// Two who are apart: the search for the cells, then everybody's word on them.
#[derive(Debug)]
struct Apart {
    mend: Mend,
    /// The frame it is all about, the same for both ([`pe_seams::tie::decides_at`]).
    at: Frame,
    /// Until when an answer is waited for. `None`: to be asked.
    asked: Option<HostTime>,
    /// The cells found, once all are, and what each of the others has said of them as of that frame.
    #[allow(clippy::type_complexity)]
    votes: Option<(Vec<CellAsk>, BTreeMap<MemberKey, Vec<Says>>)>,
    until: HostTime,
}

impl Apart {
    /// The same as of `at`, from the beginning: somebody has no state of the frame before any more.
    fn anew(&mut self, at: Frame) {
        self.mend = self.mend.anew(pe_world::walk::ALL_FROM - 1);
        (self.at, self.asked, self.votes) = (at, None, None);
    }
}

/// A time in which two sides were apart, once they are one again: who was on the other one, the first frame that the two didn't share, and that as of which what both did went in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WereApart {
    theirs: BTreeSet<MemberKey>,
    from: Frame,
    to: Frame,
}

/// What a return left to those of the other side, who have it right, until one of them gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Awaited {
    /// Whether it has come for certain from somebody who wasn't there themselves: they pass on what they have.
    cells: BTreeMap<CellKey, bool>,
    theirs: BTreeSet<MemberKey>,
    /// The first frame that the two sides didn't share, and that as of which it went in.
    apart: (Frame, Frame),
}

impl Awaited {
    /// Whether `cell` is still to come. What somebody passed on isn't theirs if the place `began` since the parting, as the world says: then an old copy goes round, for certain from whoever began it, without
    /// what the others did there.
    pub fn is_to_come(&self, cell: &CellKey, began: impl FnOnce() -> Option<Frame>) -> bool {
        self.cells.get(cell).is_some_and(|came| !came || began().is_some_and(|from| from >= self.apart.0))
    }
}

/// (Regions, step 4; divergence.md 4.5l) Two sides that were apart become one ([`Walking::join`]).
#[derive(Clone, Copy, Debug)]
pub struct Join<'a> {
    /// Everybody of the other side.
    pub theirs: &'a BTreeSet<MemberKey>,
    /// The first frame the two don't share, and that as of which what both did goes in.
    pub from: Frame,
    pub to: Frame,
    /// The actions of that time as far as agreement doesn't have them in memory any more, by frame.
    pub entries: &'a BTreeMap<Frame, Vec<SignedEntry>>,
}

/// A return that went in goes in once more, for a late word ([`Walking::join`]).
#[derive(Clone, Debug, Default)]
pub struct OnceMore {
    /// Its places: they are others now than those that anybody got from here.
    pub changed: BTreeSet<CellKey>,
    /// Those of them that are here, and right, from its frame on.
    pub stays: BTreeSet<CellKey>,
}

impl Join<'_> {
    fn put_into(&self, trail: &mut Trail) {
        trail.joined(self.theirs.clone(), self.from, self.to);
        trail.add_all(self.entries.iter().flat_map(|(f, entries)| all_signed(*f, entries)));
    }
}

/// What an entry says for the trail of who was where. Not that somebody goes on: the world may have refused it, and its ends say so
/// ([`Trail::end`]).
fn signed(e: &pe_seams::Entry) -> Option<Event> {
    pe_world::presence::event_of(e).filter(|e| !matches!(e, Event::GoesOn { .. }))
}

/// All of that among the entries of a frame, as [`Trail::add_all`] takes it.
fn all_signed(f: Frame, entries: &[SignedEntry]) -> impl Iterator<Item = (Frame, u64, Event)> + '_ {
    let inputs = entries.iter().map(|e| &e.entry).filter(|e| e.class == Class::Input);
    inputs.filter_map(move |e| Some((f, e.seq, signed(e)?)))
}

/// What a player gives of the places that are only a guess here, but their own ([`Walking::own_guesses`]), and nothing else of what is `wanted`. They have it, so they never say that they don't: the state asked
/// for may be gone again by now.
fn give_own_guesses(wanted: &Wanted<'_>, own: &BTreeMap<CellKey, Frame>, replica: &mut dyn Replica) -> Option<Gives> {
    if own.is_empty() {
        return None;
    }
    // Nothing is given of what is within another one: so the others aren't meant.
    let meant = |a: &CellAsk| CellAsk { within: a.within || !own.contains_key(&a.cell), ..*a };
    let meant: Vec<CellAsk> = wanted.cells.iter().map(meant).collect();
    let wanted = Wanted { cells: &meant, only_hashes: false, ..*wanted };
    let mut gives = replica.walks()?.give_guesses(&wanted, &|c| own.contains_key(c));
    for (a, says) in meant.iter().zip(&mut gives.says) {
        if a.within || matches!(says, Says::NotWhole | Says::NotKept) {
            *says = Says::NotYet;
        } else if let Says::Here(hash) = *says {
            // It may have been none in that very state, and one beside the others would make the answer a wrong one.
            *says = Says::Guess(hash);
        }
    }
    Some(gives)
}

/// Whether `cell` is `cube` or lies in it.
pub(crate) fn lies_in(cell: &CellKey, cube: &CellKey) -> bool {
    let up = cube.level - cell.level;
    up >= 0 && (0..3).all(|a| cell.c[a] >> up.min(127) == cube.c[a])
}

/// Whether `c` is what is asked for, or lies in it if that stands for all in it.
fn is_of(ask: &CellAsk, c: &CellKey) -> bool {
    *c == ask.cell || ask.within && lies_in(c, &ask.cell)
}

/// Those of `cells` that are among `cubes` or, where one stands for all in it, lie in it, in their order. The cubes are gone through once and not again for each
/// cell: whoever has played with somebody for minutes got tens of thousands from them, and for each of the hundreds of cells they named as others by now that took up
/// to 0.3 s in one tick, for as long as a friend was coming in (case 32).
pub(crate) fn those_in(cells: &[CellKey], cubes: impl Iterator<Item = Lack>) -> Vec<CellKey> {
    if cells.is_empty() {
        return Vec::new();
    }
    let mut among: QuickMap<CellKey, bool> = cells.iter().map(|c| (*c, false)).collect();
    // Those with all in them, each once, and the levels there are of them.
    let (mut whole, mut levels): (QuickMap<CellKey, ()>, _) = (QuickMap::default(), BTreeSet::new());
    for c in cubes {
        if let Some(is) = among.get_mut(&c.cell) {
            *is = true;
        }
        if c.within && whole.insert(c.cell, ()).is_none() {
            levels.insert(c.cell.level);
        }
    }
    // The cube of a level in which a cell lies, as [`lies_in`] has it.
    let around = |c: &CellKey, level: i32| CellKey { level, c: c.c.map(|x| x >> (level - c.level).min(127)) };
    let is_in = |c: &&CellKey| among[*c] || levels.range(c.level..).any(|l| whole.contains_key(&around(c, *l)));
    cells.iter().filter(is_in).copied().collect()
}

/// Whether nobody can know yet that nobody has a place: somebody who is linked isn't one with this side yet after a time apart. Until their own return is in they can't say what came out of it, and they
/// aren't asked. Only for one of which this player `had` something before their own return: that would pass for the right one. Any other place that a player comes to is held up for [`NOT_YET_ONE`] at most
/// (@chunks-reviewer).
fn waits_for_others(s: &Step<'_>, had: bool) -> bool {
    had && s.apart.iter().any(|m| s.linked.contains(m))
}

/// Whether one of the last who had this cell besides `me` is here, in one world with this side. Not those of `over`, whose part has
/// ended.
fn is_had(s: &Step<'_>, over: &BTreeSet<MemberKey>, trail: &Trail, cell: &CellKey, present: Frame) -> bool {
    let here = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m) && !over.contains(m);
    trail.last_others(&s.me, cell, present.next()).iter().any(|(m, _)| here(m))
}

/// What stands for a place that nobody has as it really is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Old {
    /// A copy, with the frame from which it is, and its hash once it was stated. `None`: nobody has any, so nothing lies there.
    copy: Option<(Frame, Option<Hash>)>,
    /// The domain's step from which it is, for one from the domain's file: that may be from before this session.
    step: Option<u64>,
    /// Its hash as it stands here, once that was stated.
    stands: Option<Hash>,
    /// Up to when it is known that nobody has it, for one that stands in beside this player's places ([`Else::Nothing`]).
    beside: Option<Frame>,
    /// Since when it stands, and the first frame that was stepped only after that: the states before it are from before it came.
    since: (Frame, Frame),
    /// Nobody has looked yet whether something lies there that didn't come with it, such as what had waited for the place.
    fresh: bool,
    /// Something went in: everybody is told, but not before those have said who may have a newer one.
    used: bool,
}

impl Old {
    /// Whether it has stood where nobody is since before all began anew at `anew`. Whoever had the real place said so by then or never will, also if this player has been in doubt about it since.
    fn counts_since(&self, anew: Option<Frame>) -> bool {
        self.beside.is_some() && anew.is_some_and(|f| self.since.0 < f)
    }
}

/// What only stands in for places ([`Old::beside`]), as it goes from here.
struct StandIns {
    /// Each with whether it may go: nobody has used it or is there, and it is as it stood when it came.
    cells: BTreeMap<CellKey, bool>,
    /// The cubes they lie in.
    above: BTreeSet<CellKey>,
}

/// All cubes in which any of `cells` lies on a smaller level.
fn cubes_above<'a>(cells: impl IntoIterator<Item = &'a CellKey>) -> BTreeSet<CellKey> {
    let mut above = BTreeSet::new();
    for c in cells {
        let mut at = *c;
        while at.level < pe_seams::cubes::TOP_LEVEL - 1 && above.insert(at.parent()) {
            at = at.parent();
        }
    }
    above
}

/// The whole domain is being put together for `asker`, on a thread of its own: it costs what there is in it, and whoever plays here is to notice nothing of that.
struct MakesAll {
    asker: MemberKey,
    re: u32,
    at: Frame,
    zone: Zone,
    made: Receiver<Gives>,
}

/// A place as [`MayBeOld::named`] has it.
type Named = (CellKey, bool, Frame, bool);

/// What is said of the places that are `named` as old in a state of `at` which is kept for a merge later, by where this player was, and from which frame on what was done is needed for them. One is said to
/// have stood still only if nothing speaks against that: this player wasn't next to it either, and this machine didn't get it as something old from somebody else.
pub(crate) fn old_in(named: &[Named], trail: &Trail, me: &MemberKey, at: Frame) -> (Vec<OldPlace>, Frame) {
    let is = |c: &CellKey, upto: Frame, guess: bool| match upto {
        Frame(0) => OldIs::NoFrame,
        _ if guess || upto < trail.old_before() || trail.may_have_run(me, c, (upto, at)) => OldIs::Unsure,
        _ => OldIs::Stood,
    };
    let place = |&(cell, within, upto, guess): &Named| OldPlace { cell, within, upto, is: is(&cell, upto, guess) };
    let all: Vec<OldPlace> = named.iter().map(place).collect();
    let from = all.iter().filter(|p| p.is == OldIs::Stood).map(|p| p.upto).min().unwrap_or(at);
    (all, from)
}

/// An answer with the whole domain as [`pe_seams::returning::Common::pack`] has it. `None` if there was none to give.
fn base_bytes(g: Gives) -> Option<Vec<u8>> {
    let [Says::Here(word)] = g.says[..] else { return None };
    let mut out = [word.0, g.set.0, g.rest.0].concat();
    out.extend(g.bytes);
    Some(out)
}

/// What is in doubt ([`Walking::doubt`]), for a look that asks it of thousands of cubes: gone through once, and not again for each of them.
struct Doubts<'a> {
    cells: &'a BTreeSet<CellKey>,
    /// Those without what lies in them ([`Walking::alone_in_doubt`]).
    alone: Option<&'a BTreeSet<CellKey>>,
    above: BTreeSet<CellKey>,
}

impl<'a> Doubts<'a> {
    fn of(cells: &'a BTreeSet<CellKey>) -> Doubts<'a> {
        Doubts { cells, alone: None, above: cubes_above(cells) }
    }

    fn with_alone(self, alone: &'a BTreeSet<CellKey>) -> Doubts<'a> {
        Doubts { alone: Some(alone), ..self }
    }

    /// Whether this very cell is in doubt, and what lies in it is not for that.
    fn is_alone(&self, cell: &CellKey) -> bool {
        self.has(cell) && self.alone.is_some_and(|a| a.contains(cell))
    }

    fn has(&self, cell: &CellKey) -> bool {
        self.cells.contains(cell)
    }

    /// Whether this cube or anything in it is in doubt.
    fn are_in(&self, cube: &CellKey) -> bool {
        self.has(cube) || self.above.contains(cube)
    }
}

impl StandIns {
    fn new(
        old: &BTreeMap<CellKey, Old>,
        nobody: impl Fn(&CellKey) -> bool,
        as_it_stood: impl Fn(&CellKey, &Old) -> bool,
    ) -> StandIns {
        let beside = old.iter().filter(|(_, o)| o.beside.is_some());
        let goes = |c: &CellKey, o: &Old| !o.used && !o.fresh && nobody(c) && as_it_stood(c, o);
        let cells: BTreeMap<CellKey, bool> = beside.map(|(c, o)| (*c, goes(c, o))).collect();
        let above = cubes_above(cells.keys());
        StandIns { cells, above }
    }

    /// By the present `world`, which is asked for its cells once, however many stand in.
    fn in_world(
        old: &BTreeMap<CellKey, Old>,
        nobody: impl Fn(&CellKey) -> bool,
        world: Option<&WorldSnapshot>,
    ) -> StandIns {
        let now = std::cell::OnceCell::new();
        let stood =
            |c: &CellKey, o: &Old| world.is_some_and(|w| o.is_as_it_stood(c, now.get_or_init(|| w.cells_now())));
        StandIns::new(old, nobody, stood)
    }

    /// Of a cell that only stands in: whether it may go, saved or not. `None` for any other.
    fn may_go(&self, cell: &CellKey) -> Option<bool> {
        self.cells.get(cell).copied()
    }

    /// Whether any lies in this cube on a smaller level: then it doesn't go as a whole, since they go without a note.
    fn are_in(&self, cube: &CellKey) -> bool {
        self.above.contains(cube)
    }

    /// Those of `went` that were real: only of these the file has what was here.
    fn real(&self, went: &[(CellKey, bool)]) -> Vec<(CellKey, bool)> {
        went.iter().copied().filter(|(c, _)| !self.cells.contains_key(c)).collect()
    }
}

/// What stands in for a cell from now on: [`Old::copy`] and [`Old::step`].
type StandsIn = (CellKey, Option<(Frame, Option<Hash>)>, Option<u64>);

impl Old {
    /// Whether this cell is in a world as it stood when this came, with nothing on a smaller level.
    fn is_as_it_stood(&self, cell: &CellKey, world: &CellsNow<'_>) -> bool {
        world.nothing_smaller(cell)
            && match (self.copy, self.stands) {
                (None, _) => world.is_empty(cell),
                (Some(_), Some(stood)) => world.hash_alone(cell) == stood,
                (Some(_), None) => false,
            }
    }

    /// How it is told of ([`Start::Copy`]).
    fn copied(&self, steps_before: u64) -> Option<Copied> {
        let step = |at: Frame| self.step.unwrap_or(steps_before.saturating_add(at.0));
        self.copy.map(|(at, hash)| Copied { hash: hash.unwrap_or(Hash::ZERO), step: step(at) })
    }
}

/// The same with empty cells beside each other put together, along one axis after the other: whoever walks past a border comes to a whole
/// side of them.
fn in_boxes(starts: Vec<Start>) -> Vec<Start> {
    let (mut boxes, mut out) = (Vec::new(), Vec::new());
    for s in starts {
        match s {
            Start::Empty { lowest, size } => boxes.push((lowest, size)),
            copy => out.push(copy),
        }
    }
    for a in 0..3 {
        let others = |(c, size): &(CellKey, [u32; 3])| {
            let (mut c, mut size) = (*c, *size);
            (c.c[a], size[a]) = (0, 0);
            (c, size)
        };
        boxes.sort_unstable_by_key(|b| (others(b), b.0.c[a]));
        let mut joined: Vec<(CellKey, [u32; 3])> = Vec::new();
        for b in boxes {
            match joined.last_mut() {
                Some(last)
                    if others(last) == others(&b)
                        && last.0.c[a] + i128::from(last.1[a]) == b.0.c[a]
                        && last.1[a] + b.1[a] <= pe_world::presence::WIDEST =>
                {
                    last.1[a] += b.1[a];
                }
                _ => joined.push(b),
            }
        }
        boxes = joined;
    }
    out.extend(boxes.into_iter().map(|(lowest, size)| Start::Empty { lowest, size }));
    out
}

/// A cell by itself, in no zone.
fn asked_alone(part: &dyn Part, cell: &CellKey) -> Hash {
    let nowhere = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 0 };
    part.asked(&CellAsk { cell: *cell, within: false, have: None }, &nowhere)
}

/// The place this player is about to be in ([`Walking::aim`]).
#[derive(Clone, Copy, Debug)]
struct Aim {
    at: Pos,
    since: HostTime,
    ready: bool,
    /// Nothing at all is missing there or may be old.
    whole: bool,
    /// The frame that all of it is asked for as of.
    from: Option<Frame>,
}

impl Aim {
    /// All that is around the place is asked for as of one frame, for up to [`ONE_FRAME`] seconds. Going by the newest one each time, on a slow
    /// line what came first would be old before the last is here, and nobody would ever get in where somebody else is. `newest`: the newest there is to
    /// ask for. `goes_in`: whether what comes as of a frame still goes in.
    fn as_of(
        &mut self,
        newest: Option<Frame>,
        present: Frame,
        hz: u32,
        goes_in: impl Fn(Frame) -> bool,
    ) -> Option<Frame> {
        let still = |f: &Frame| f.0 + ONE_FRAME * u64::from(hz) >= present.0 && goes_in(*f);
        self.from = self.from.filter(still).or(newest);
        self.from
    }
}

/// What went in from this player's own world when they went on ([`Walking::put_in`]).
struct OwnPut {
    /// Their last frame before that, and the one from which on they had it again.
    time: (Frame, Frame),
    cubes: Vec<Lack>,
    /// How it was then ([`pe_seams::LeftBehind::kept`]).
    kept: Option<Sealed>,
    /// Something from before that came late since it was looked at.
    late: bool,
}

/// Places that somebody was given as a guess, each with whether all that is smaller in it came with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guessed(BTreeMap<CellKey, bool>);

impl Guessed {
    fn add(&mut self, ask: &CellAsk) {
        *self.0.entry(ask.cell).or_default() |= ask.within;
    }

    /// Whether `cell` is one of them, by itself or in a larger one.
    pub fn has(&self, cell: &CellKey) -> bool {
        self.0.contains_key(cell) || self.0.iter().any(|(c, within)| *within && lies_in(cell, c))
    }
}

#[derive(Default)]
pub struct Walking {
    aim: Option<Aim>,
    /// Whether something around the player wasn't here at the last look, or may be old.
    lacks: bool,
    /// How many looks would have had no end ([`Looked::no_end`]), and when the log said so last.
    no_end: u64,
    no_end_said: Option<HostTime>,
    /// The same of those that went into too many cubes ([`Sees::too_many`]).
    too_many: u64,
    too_many_said: Option<HostTime>,
    /// Nothing is asked for just now ([`Walking::wait`]).
    waits: bool,
    /// What waits until its frame has been stepped again.
    held: Held,
    /// Cells that nobody has but this player, in their own world ([`Step::behind`]), each with the frame as of which that was said.
    mine: BTreeMap<CellKey, Frame>,
    /// Such cells that another slow player had longer than they did, so theirs counts. They are asked for them once this player is there.
    later: BTreeSet<CellKey>,
    /// Those of them that somebody has come to have since, and that are asked for once more before anything goes in, each with until when
    /// ([`Walking::knows_own`]).
    again: BTreeMap<CellKey, HostTime>,
    own_put: Option<OwnPut>,
    /// What came of what every part has.
    of_all: Vec<CellEvent>,
    /// What came to be stored.
    far: Vec<CellEvent>,
    /// What came for a merge much later ([`Cells::ask_real`]).
    real: Vec<CellEvent>,
    /// For each player who stores this one's places, the cells that they don't have as they are here ([`Walking::stored`]).
    unstored: Vec<BTreeSet<CellKey>>,
    trail: Option<Trail>,
    /// Up to where the entries were all here at the last look, and are in the trail.
    read: Frame,
    /// Who was there and how far they saw at the last look, for what no entry says by itself.
    were: BTreeSet<MemberKey>,
    reach: Reach,
    next: Option<HostTime>,
    /// When the last round was, and whether something near the player was lacking then: only that is worth another one before its time.
    round: Option<HostTime>,
    lacks_near: bool,
    /// What others have asked for and hasn't been answered yet, in the order it came ([`ANSWERS_FOR`]).
    line: VecDeque<CellEvent>,
    /// [`Self::answers_for`] of a test.
    #[cfg(test)]
    limit: Option<Duration>,
    /// How long one place took in the last answers.
    a_place_takes: Duration,
    way: VecDeque<(HostTime, Pos)>,
    apart: BTreeMap<CellKey, HostTime>,
    /// Cells that somebody had otherwise, each with all that lies in it ([`Walking::may_be_old`]).
    doubt: BTreeSet<CellKey>,
    /// Those of them that are in doubt without what lies in them: a copy of just this cell may be another ([`Walking::cell_may_be_old`]).
    alone_in_doubt: BTreeSet<CellKey>,
    /// Those of the largest cells that a return left as a guess, and from when on each is to be asked for ([`Walking::large_are_guesses`]).
    large_open: BTreeMap<CellKey, HostTime>,
    /// The places that this player is in, that are a guess here, and that somebody else has had since before that ([`Walking::doubt_guesses`]).
    guesses: BTreeMap<CellKey, Guess>,
    /// What came in lately, as of which frame ([`Walking::changed_from`]), and who gave it.
    came_at: VecDeque<(Frame, MemberKey, Vec<Lack>)>,
    /// What others got from here.
    gave: Gave,
    /// [`Walking::holds_back`].
    holds: bool,
    /// The late actions that aren't in effect yet.
    late: Late,
    /// (Regions, step 4b) Whose part has ended, so that they are asked only for what they had to themselves ([`handed`]).
    over: BTreeSet<MemberKey>,
    /// Who hasn't been heard from for a moment ([`QUIET`]).
    quiet: BTreeSet<MemberKey>,
    handed: Handed,
    /// While the cells come into a second world ([`Walking::begin_beside`]): as of which frame the running one began.
    began_before: Option<Frame>,
    /// What is wanted of this player's own part, which has ended ([`Step::ended`]).
    of_own: Vec<(MemberKey, u32, Frame, Zone, Vec<CellAsk>)>,
    /// The whole domain for somebody who starts, while it is put together ([`Walking::give_all`]).
    making: Vec<MakesAll>,
    /// From before which frame a state of the whole domain is wanted, for what this player's version is merged from later, and that once there is one.
    base_before: Option<Frame>,
    base: Option<pe_seams::returning::Common>,
    /// As of which frames somebody was given the whole domain, lately.
    gave_all: VecDeque<Frame>,
    /// What it takes to say what has changed lately, for whoever is given that ([`Walking::can_tell`]).
    lately: Lately,
    /// Cells of which somebody asked this machine for the older copy that is kept elsewhere, each with until when that counts.
    brings: BTreeMap<CellKey, HostTime>,
    /// The cells that this machine began, each from which copy: another may have a newer one. And the one that nobody could give, if any.
    begun: BTreeMap<CellKey, (Option<Copied>, Option<Copied>)>,
    /// Those of them over which somebody else's guess went in since: what is here isn't what they were begun from ([`Walking::begun_from`]).
    guess_over: BTreeSet<CellKey>,
    /// Those of them that are in doubt since somebody began the same from a newer one: this machine's own copy, and that one
    /// ([`Walking::look_for_newer`]).
    newer: BTreeMap<CellKey, (Option<Copied>, Copied)>,
    /// Up to which frame what others began was looked at ([`Walking::begun_without_mine`]).
    starts_read: Frame,
    /// Cubes whose giver had other actions than this machine, each with when to ask again, and until when that is done.
    unlike: BTreeMap<CellKey, (HostTime, HostTime)>,
    shunned: BTreeMap<MemberKey, HostTime>,
    /// Since when each other member has been apart from this one, and the search because of it.
    apart_since: BTreeMap<MemberKey, HostTime>,
    /// The newest frame at which each of them differed ([`Walking::still_apart`]).
    differed: BTreeMap<MemberKey, Frame>,
    /// Who is still asked which actions they have ([`Walking::still_asks`]).
    asking: BTreeSet<MemberKey>,
    /// Whose return isn't in while this player's is, or the other way round ([`Walking::isnt_one_with`]).
    not_one: BTreeSet<MemberKey>,
    /// Those of them who lack it ([`crate::returning::Returning::behind`]), and which places stayed as they are here whatever they said of them.
    behind: BTreeSet<MemberKey>,
    stayed: BTreeMap<MemberKey, BTreeSet<CellKey>>,
    /// Whom which places were given as a guess, since this is still the world of before somebody's return: they are told once it isn't.
    gave_guesses: BTreeMap<MemberKey, Guessed>,
    /// What the return that is under way is to fetch, and which one it is ([`Walking::are_to_be_fetched`]).
    to_fetch: Option<(u32, BTreeSet<CellKey>)>,
    /// When it was last said how many places given as a guess stayed out, and how many those were ([`pe_seams::presence::walking::Walks::guesses_left_out`]).
    guesses_out: (Option<HostTime>, (u64, u64)),
    /// Who was on the other side in the return that is or was last under way here, and since when ([`Self::is_put_together_with`]).
    parted: Option<(BTreeSet<MemberKey>, Frame)>,
    /// This player's own return isn't in yet ([`Walking::is_coming_back`]).
    comes_back: bool,
    /// The places that came as a guess, when, as of which frame, and whether with all that is smaller in them. As long as they are one nobody gets them from here ([`Walking::follow_guesses`]).
    came_guessed: BTreeMap<CellKey, (HostTime, Frame, bool)>,
    /// This player is about to leave ([`Walking::is_leaving`]).
    leaves: bool,
    /// Whoever asks for exactly this is given what is here, also if it is the world of before.
    #[cfg(test)]
    pub gives_the_old: Option<Zone>,
    /// What each said of places that this player asked for though they aren't there.
    #[cfg(test)]
    pub far_said: Vec<(MemberKey, CellKey, Says)>,
    /// What those were told who asked for an older copy, and whether they only asked how old it is.
    #[cfg(test)]
    pub told_old: Vec<(CellKey, bool, Says)>,
    /// What others were told of single places and larger ones, and whether they only asked for hashes or an age.
    #[cfg(test)]
    pub told_them: Vec<(CellKey, bool, Says)>,
    mending: Option<Apart>,
    /// Whom to ask first for a cell, since they have it right.
    prefer: BTreeMap<CellKey, MemberKey>,
    /// What is known of those who are apart, and what the player is told of it.
    differ: Differ,
    /// Places that a return is worked out for once more.
    redone: BTreeSet<CellKey>,
    /// What the last return left to the others and none of them has given yet ([`Walking::awaits`]).
    awaited: Arc<Awaited>,
    words: Vec<Word>,
    lets_go: Option<LetsGo>,
    elsewhere: Option<Box<dyn Elsewhere>>,
    /// Places go from memory once they are stored elsewhere ([`Walking::with_places_going`]). Otherwise nothing ever does.
    may_go: bool,
    /// Why this machine couldn't say what every part has, as it was said last in the log.
    not_common: Option<String>,
    /// Cells of this machine's world that others have newer ([`Walking::is_old`]), each with the frame from which this machine's copy is, and
    /// since when it counted as right then: the file leaves them out. Going there with it, and leaving again, makes that copy no newer.
    old_here: BTreeMap<CellKey, (Frame, Option<Frame>)>,
    /// To be signed ([`Elsewhere::starts`]).
    starts: Vec<Start>,
    /// Copies in this machine's world of which nobody who is here has a newer one, though somebody had ([`Walking::join`]), and what stands
    /// in for places beside this player's that nobody has. As long as nobody comes there and nothing goes in, nobody is told.
    old_copies: BTreeMap<CellKey, Old>,
    /// Those of them that were left out of the last save, since they only stand in ([`Walking::old_for_save`]).
    stood_out: BTreeSet<CellKey>,
    /// [`Self::use_older`]. `None`: something came in since, so they are to be named again.
    used_older: Option<BTreeMap<CellKey, Frame>>,
    /// The state in which it was looked last whether something had gone in, and who was one with this side then.
    old_part: Option<Arc<dyn Part>>,
    old_with: BTreeSet<MemberKey>,
    /// How much was known of who was where when it was looked last whether somebody has any of them newer.
    old_known: usize,
    /// Since when nobody has these, while somebody may who isn't one with this side yet.
    not_yet_one: BTreeMap<CellKey, HostTime>,
    /// What others did in a cell that came, before this player was there.
    came_in: CameIn,
    before: Vec<Before>,
    /// Who gave which places since the last [`Walking::take_gave`].
    gave_these: Vec<(MemberKey, Vec<Lack>)>,
    /// Things called back by whoever puts a place back, as read since the last [`Walking::take_called`].
    called: Vec<crate::put_back::told::Called>,
    counts: WalkCounts,
    /// Where this player was when their copies of the cells around their range were last looked at, as of when, and whether none was left
    /// out ([`Walks::renew`]).
    renewed: Option<(Centres, Frame, bool)>,
    links: LinkCounts,
    /// Lines for the console.
    said: Vec<String>,
    /// Who asked for a place lately that they lack: whom, and when last ([`Walking::lacks_it`]).
    lack: BTreeMap<(CellKey, MemberKey), HostTime>,
    /// Places in doubt here that somebody asks for: since when, when somebody did last, and whether it was said that this player hasn't got it whole either ([`Walking::owes`]).
    owed: BTreeMap<CellKey, (HostTime, HostTime, bool)>,
    /// Places that were to go on without anybody's word, whether or not they did, each with when it is tried again if it is still on its way ([`Walking::go_without`]), and whether that was said.
    no_place: BTreeMap<CellKey, HostTime>,
    said_no_place: bool,
    /// The times apart that ended with two worlds being joined ([`Walking::work_lacking`]).
    sides: Vec<WereApart>,
    /// When it was last said for whose word a place waits ([`handed::Next::waits`]).
    said_who_owes: Option<HostTime>,
    /// This player answers nobody.
    #[cfg(test)]
    pub(crate) mute: bool,
    /// Says of every older copy that it has the newest there is, and never gives one (case 43).
    #[cfg(test)]
    pub(crate) promises: bool,
}

/// After so long a place that couldn't go on without anybody's word is tried again, and so often some of them are tried in one step ([`Walking::go_without`]).
const NO_PLACE: Duration = Duration::from_secs(10);
const TRIES_AT_ONCE: usize = 32;

/// Puts in `all` of these together, or as many as go: halved again and again wherever `goes` says no, so that one that doesn't keeps no other one out and costs no try for each of them. At most `tries`
/// times: what isn't tried by then is left for the next time. How many went in, and those that don't go in even by themselves.
fn in_halves(all: Vec<CellKey>, tries: usize, goes: &mut dyn FnMut(&[CellKey]) -> bool) -> (usize, Vec<CellKey>) {
    let (mut left, mut is_in, mut not) = (vec![&all[..]], 0, Vec::new());
    for _ in 0..tries {
        let Some(of) = left.pop() else { break };
        if of.is_empty() {
            continue;
        }
        if goes(of) {
            is_in += of.len();
        } else if let [c] = of {
            not.push(*c);
        } else {
            let (a, b) = of.split_at(of.len() / 2);
            left.extend([b, a]);
        }
    }
    (is_in, not)
}

/// Whether a cube may go from this machine, with every cell in it: all of that is kept elsewhere.
pub type LetsGo = Box<dyn Fn(&CellKey) -> bool + Send>;

/// Somewhere else a place may come from that nobody online has, and where what isn't needed any more is kept: the file of the
/// domain, on the machine that opened it (`crate::home::places`). It puts the places in by itself.
pub trait Elsewhere: Send {
    /// This player lacks a cube that nobody online has whole. It is said again each time they were asked and nobody had it.
    fn wanted(&mut self, want: &Lost<'_>);
    /// Another player lacks it, and it isn't here either. Whether it is being fetched for them.
    fn wanted_by(&mut self, who: MemberKey, want: &Lost<'_>) -> bool;
    /// `coming`: this machine has the whole domain in memory and nothing of it ever goes, but for these places, which are on their way. Every other one is here as new as it is there or
    /// newer, and none of those is brought from there. If whoever has one of these goes before it has come, there is the only copy left. `None` where places may be missing.
    fn all_is_here(&mut self, coming: Option<Arc<[CellKey]>>) {
        let _ = coming;
    }
    /// Whether a cell may be there: not if it couldn't be had lately.
    fn may_have(&self, cell: &CellKey) -> bool;
    /// Whether a cell was asked for a moment ago and couldn't be had, however often it was tried.
    fn has_refused(&self, cell: &CellKey) -> bool {
        let _ = cell;
        false
    }
    /// Whatever was wanted so far no longer is, and nothing goes in that is on its way ([`Walking::forget_asked`]).
    fn forget_wanted(&mut self) {}
    /// Whether a cell was asked for there and isn't here yet.
    fn is_coming(&self, cell: &CellKey) -> bool;
    /// From when the copy there is, of a cell in which others were in this session: their last frame that is in it. `None` if it can't be
    /// had now, or nothing is known of it.
    fn as_of(&self, cell: &CellKey, trail: &Trail) -> Option<Frame> {
        let _ = (cell, trail);
        None
    }
    /// Cells of which something newer is there that can't be read: nothing is to be saved over it yet.
    fn unread(&self) -> BTreeSet<CellKey> {
        BTreeSet::new()
    }
    /// What the player is to know.
    fn take_told(&mut self) -> Vec<&'static str> {
        Vec::new()
    }
    /// The cells that came from there since the last tick, each with all in it if so said.
    fn came(&mut self) -> Vec<(CellKey, bool)> {
        Vec::new()
    }
    /// Those that came since the last tick without their real state for a place where nobody is: they stand in for it.
    fn stood(&mut self) -> Vec<Stood> {
        Vec::new()
    }
    /// Each tick, after everything else. `trail`: who was where, and those whose part has ended ([`Lost::over`]).
    fn step(&mut self, s: &Step<'_>, trail: Option<(&Trail, &BTreeSet<MemberKey>)>, replica: &mut dyn Replica);
    /// Before [`Elsewhere::may_go`], each time: the state it is asked about.
    fn look(&mut self, replica: &dyn Replica);
    /// Whether a cube may go from this machine with everything in it.
    fn may_go(&self, cube: &CellKey, s: &Step<'_>, trail: &Trail) -> bool;
    /// The places that came from there since the last tick though somebody was in them after they were saved, who isn't online any
    /// more: what they did is lost, and everybody is to know (entry 17).
    fn starts(&mut self) -> Vec<Start>;
    /// These went, each with everything in it if so said.
    fn went(&mut self, cells: &[(CellKey, bool)]);
    /// Lines for the console.
    fn take_lines(&mut self) -> Vec<String>;
    /// The domain's file, which keeps places of others too ([`crate::storing`]), once it is open.
    fn disk(&self) -> Option<&crate::home::places::FileSide> {
        None
    }
}

/// An older copy that stands where nobody is ([`Elsewhere::stood`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stood {
    pub cell: CellKey,
    pub hash: Hash,
    /// The domain's step from which it is.
    pub step: u64,
}

/// A cube that somebody lacks.
pub struct Lost<'a> {
    pub cell: CellKey,
    /// Only the cell itself: everybody was asked for it alone, and nobody has it. Otherwise nobody has all of the cube, but
    /// somebody may have cells in it.
    pub alone: bool,
    /// What in it is wanted.
    pub zone: &'a Zone,
    /// Who was where.
    pub trail: &'a Trail,
    pub step: &'a Step<'a>,
    pub present: Frame,
    /// The domain's steps before this session began.
    pub steps_before: u64,
    /// Those whose part has ended ([`Walking::step`]): they have been asked already, or gave nothing.
    pub over: &'a BTreeSet<MemberKey>,
}

impl Lost<'_> {
    /// Whether somebody online but `who`, for whom it is, and this machine has this cell: one of the last who were there.
    pub fn others_have(&self, cell: &CellKey, who: &MemberKey) -> bool {
        let last = self.trail.last_holding(cell, Frame(self.present.0 + 1));
        let here = |m: &MemberKey| self.step.linked.contains(m) && !self.over.contains(m);
        last.iter().any(|(m, _)| m != who && *m != self.step.me && here(m))
    }

    /// Whether somebody online, `who` too, for whom it is, had this cell later than this machine: then whatever is kept elsewhere is
    /// older than their copy, if they still have that. Those too whose part has ended.
    pub fn others_had_later(&self, cell: &CellKey, who: &MemberKey) -> bool {
        let s = self.step;
        let own = had(self.trail, s.all, &s.me, cell, self.present);
        let later = |m: &MemberKey| had(self.trail, s.all, m, cell, self.present) > own;
        s.linked.iter().filter(|m| *m != who).chain([who]).any(|m| *m != s.me && later(m))
    }
}

/// Whose world and this one aren't put together yet, of those who are `held` back. Not whoever has `gone` with all they did ([`pe_seams::holding::HoldsBack::gone_with_all`]): their return is in, and it is only named until something has settled with it.
/// Counted as one that is still to come it closed a circle: this player gave nothing for certain, so whoever lacked a place never got it, the two stayed different, and nothing settled any more (conditions 3 and 5, `1339p2`).
pub(crate) fn still_apart(held: &[pe_seams::holding::HeldBack], gone: &[MemberKey]) -> Vec<MemberKey> {
    held.iter().filter(|h| h.again.is_some() && !gone.contains(&h.who)).map(|h| h.who).collect()
}

/// Whether `m` lacks this cell: they have asked for it lately, with nothing there. `lack` is when who has asked for which last.
fn lacks_it(lack: &BTreeMap<(CellKey, MemberKey), HostTime>, m: &MemberKey, c: &CellKey, now: HostTime) -> bool {
    lack.get(&(*c, *m)).is_some_and(|asked| now < asked.plus(ASKED))
}

/// "I haven't got it" is "not yet" for each place that `comes`: else whoever asks takes it for one that nobody has. What every part has is no
/// place: whoever comes in needs no word of somebody who can't tell, and would wait for it ([`crate::part_start`], @chunks-reviewer).
fn wait_for_places(asks: &[CellAsk], says: &mut [Says], comes: &dyn Fn(&CellKey) -> bool) {
    let all = asks.iter().zip(says).filter(|(a, says)| **says == Says::NotWhole && a.cell != EVERYTHING);
    all.filter(|(a, _)| comes(&a.cell)).for_each(|(_, says)| *says = Says::NotYet);
}

/// Up to when `who` had this cell last, before they came to where they are now.
pub(crate) fn had(trail: &Trail, all: &Presences, who: &MemberKey, cell: &CellKey, present: Frame) -> Option<Frame> {
    trail.last_by(who, cell, has_since(all, who, cell).unwrap_or(present.next()))
}

/// What only this player has ([`Walking::mine`], [`Walking::later`]): it goes in from their own world once they are there, and nobody is asked for it.
type ByItself<'a> = (&'a BTreeMap<CellKey, Frame>, &'a BTreeSet<CellKey>);

/// A place this player is in, that is a guess here ([`Walking::doubt_guesses`]).
#[derive(Clone, Debug, Default)]
struct Guess {
    since: HostTime,
    /// Those who have been there without a break since before that, or for longer than this player.
    had: Vec<MemberKey>,
    /// Of all who have, this player has been there longest.
    is_first: bool,
    /// This player has been there since before it was one: what is here of it they have worked out themselves.
    own: bool,
    /// How often nobody gave it.
    in_vain: u32,
    /// When it is asked for next, and how long after that once more.
    due: HostTime,
    wait: Duration,
    asked: u32,
    /// It is asked for now, and for no other reason.
    waits: bool,
    logged: bool,
    /// Who said what of it last.
    said: Option<(MemberKey, Says)>,
}

/// What this player wants, for the replica to look through.
struct Now<'a> {
    loading: Loading<'a>,
    zone: Zone,
    trail: &'a Trail,
    present: Frame,
    fresh: u64,
    as_of: Frame,
    apart: &'a BTreeMap<CellKey, HostTime>,
    doubt: &'a Doubts<'a>,
    /// What others did there without this player having been told, gone through once and not for each cube.
    untold: Untold<'a>,
    /// What came of each question about a cell, or with `true` about a cube with all in it, by its frame. A look goes over the same ones two to five times, first
    /// around the player and then further out, and nothing that these answers go by changes while it does. It is gone with the look.
    asked: Asked,
    looked: Looked,
    own: Option<ByItself<'a>>,
}

/// What a look says of itself afterwards.
#[derive(Default)]
struct Looked {
    /// Somebody who is everywhere would have gone on below the smallest cells around them, and so down to the smallest there are ([`Now::wants`]).
    no_end: std::cell::Cell<bool>,
    /// [`Sees::too_many`].
    too_many: std::cell::Cell<Option<CellKey>>,
}

type Asked = std::cell::RefCell<QuickMap<(CellKey, Frame, bool), bool>>;

impl Now<'_> {
    /// Whether what was right at `since` is as new as it can be, or nearly so ([`Place::fresh`]): nobody can be asked for anything
    /// newer yet. Going by the present, a cell beside the range in which somebody else is would be asked for again with every look,
    /// always as of the same frame, and nobody would ever have all that is around a place, since what is given lies some seconds back.
    fn is_new(&self, since: Frame) -> bool {
        since.0 + self.fresh >= self.as_of.0
    }

    /// [`Self::asked`], or what `is` says of it.
    fn once(&self, of: (CellKey, Frame, bool), is: impl FnOnce() -> bool) -> bool {
        if let Some(is) = self.asked.borrow().get(&of) {
            return *is;
        }
        let is = is();
        self.asked.borrow_mut().insert(of, is);
        is
    }
}

impl Sees for Now<'_> {
    /// Whoever is everywhere wants every cell there is, and that has no end. So they look after what is around them ([`near`]), and after what is in doubt, wherever it is. Else a
    /// cube that may have something old in it, by what is known of cubes, was gone into down to the smallest there are, with none of them old by itself: the game stood still for good, and
    /// kept each of them in memory ([`Self::once`]).
    fn wants(&self, cell: &CellKey) -> bool {
        let is_everywhere = || self.loading.presences.range(&self.loading.who).is_some_and(Range::is_everywhere);
        let is_near =
            || self.zone.holds(cell) || self.doubt.are_in(cell) || self.loading.alone.iter().any(|(c, _)| c == cell);
        let wants = self.loading.wants(cell) && (!is_everywhere() || is_near());
        // What is in doubt by itself further down leads there with an end.
        let above = || CellKey { level: cell.level + 1, c: cell.c.map(|v| v >> 1) };
        if !wants && cell.level < self.zone.floor() && is_everywhere() && !self.doubt.are_in(&above()) {
            self.looked.no_end.set(true);
        }
        wants
    }

    fn too_many(&self, cube: &CellKey) {
        self.looked.too_many.set(Some(*cube));
    }

    fn zone(&self) -> &Zone {
        &self.zone
    }

    fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
        self.doubt.has(cell)
            || !self.is_new(since)
                && self.once((*cell, since, false), || {
                    self.trail.is_old(cell, &self.loading.who, self.loading.presences, (since, self.present))
                })
    }

    fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
        self.doubt.are_in(cube)
            || !self.is_new(since) && self.once((*cube, since, true), || self.untold.is_old_in(cube, since))
    }

    /// Also one that is in doubt without what lies in it. Asked for with all of that, nobody could give it to whoever stands there themselves: the smaller places around them
    /// only they have as they are now. So of two who both guessed a place one never got the other's, though it counted.
    fn apart(&self, cube: &CellKey) -> bool {
        self.apart.contains_key(cube) || self.doubt.is_alone(cube)
    }

    fn comes_by_itself(&self, ask: &CellAsk) -> bool {
        !ask.within && self.own.is_some_and(|(mine, later)| mine.contains_key(&ask.cell) || later.contains(&ask.cell))
    }

    fn alone(&self) -> &[(CellKey, bool)] {
        self.loading.alone
    }
}

/// Of what this player wants, that which is no further from them than `metres`.
struct Around<'a, 'b> {
    of: &'a Now<'b>,
    metres: f64,
    alone: Vec<(CellKey, bool)>,
}

impl<'a, 'b> Around<'a, 'b> {
    fn of(of: &'a Now<'b>, metres: f64) -> Around<'a, 'b> {
        let near = |(c, _): &&(CellKey, bool)| of.loading.is_within(c, metres);
        Around { of, metres, alone: of.loading.alone.iter().filter(near).copied().collect() }
    }
}

impl Sees for Around<'_, '_> {
    fn wants(&self, cell: &CellKey) -> bool {
        self.of.loading.is_within(cell, self.metres) && self.of.wants(cell)
    }

    fn zone(&self) -> &Zone {
        self.of.zone()
    }

    fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
        self.of.doubts(cell, since)
    }

    fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
        self.of.doubts_in(cube, since)
    }

    fn apart(&self, cube: &CellKey) -> bool {
        self.of.apart(cube)
    }

    fn comes_by_itself(&self, ask: &CellAsk) -> bool {
        self.of.comes_by_itself(ask)
    }

    fn alone(&self) -> &[(CellKey, bool)] {
        &self.alone
    }

    fn too_many(&self, cube: &CellKey) {
        self.of.too_many(cube);
    }
}

/// Those of `doubt` that are here in any world ([`pe_world::walk::ALL_FROM`]), the largest first. None of them is ever lacking, so they are asked for by name: with a box of
/// 2 km two players differed until the end, since what was decided was never fetched (batch 487).
fn large_in(doubt: &BTreeSet<CellKey>) -> impl Iterator<Item = CellKey> + '_ {
    doubt.iter().rev().copied().take_while(|c| c.level >= pe_world::walk::ALL_FROM)
}

/// Those of `doubt` that no look gets to from the largest cubes of its `zone`: a player who is everywhere may differ from somebody anywhere, and hears of it by [`Mend`]. They are asked for by name, too,
/// the largest first and [`MOST`] at a time.
fn far_in(doubt: &BTreeSet<CellKey>, zone: &Zone) -> Vec<CellKey> {
    let top = pe_world::walk::ALL_FROM - 1;
    let up = |c: &CellKey| CellKey { level: top, c: c.c.map(|v| v >> (top - c.level).min(127)) };
    doubt.iter().rev().filter(|c| c.level <= top && !zone.holds(&up(c))).take(MOST).copied().collect()
}

/// How far the looks go one after the other, past what a player stands on or could touch next, where one for everything doesn't find it all.
const FURTHER: [f64; 3] = [2.0 * GROUND, 4.0 * GROUND, 8.0 * GROUND];

/// What `n` lacks, first what is around the player. `look` finds [`MOST`] cubes at most, in the order of the map. With thousands of things in the
/// range, what they stand on or walk towards may not be among those, and how soon that comes mustn't depend on how much stands elsewhere. So
/// it looks around them in any case, since they go by that when they come in ([`Walking::aimed`]). Where [`MOST`] are found it goes further and further.
fn lacks(n: &Now<'_>, look: impl Fn(&dyn Sees) -> Vec<CellAsk>) -> Vec<CellAsk> {
    let mut out = look(&Around::of(n, GROUND));
    let mut named: BTreeSet<CellKey> = out.iter().map(|a| a.cell).collect();
    let all = look(n);
    for metres in FURTHER.into_iter().filter(|_| all.len() >= MOST) {
        if out.len() >= MOST {
            return out;
        }
        out.extend(look(&Around::of(n, metres)).into_iter().filter(|a| named.insert(a.cell)));
    }
    out.extend(all.into_iter().filter(|a| named.insert(a.cell)));
    out
}

/// Where this player is, or is about to be.
struct Place {
    at: Pos,
    velocity: Offset,
    /// Who is where, this player there.
    all: Presences,
    /// How many frames what came may be older than the newest there is to ask for and still count as new, though others are there
    /// who don't tell this player anything yet.
    fresh: u64,
}

/// By what a look goes, wherever it is.
struct By<'a> {
    me: MemberKey,
    takes: f64,
    present: Frame,
    /// The newest frame as of which cells are asked for.
    as_of: Frame,
    trail: &'a Trail,
    far: &'a [(Pos, Pos)],
    alone: &'a [(CellKey, bool)],
    apart: &'a BTreeMap<CellKey, HostTime>,
    doubt: &'a Doubts<'a>,
    own: Option<ByItself<'a>>,
}

impl Place {
    /// As if this player had just said that they are at `at`.
    fn about_to_be(s: &Step<'_>, at: Pos, present: Frame) -> Option<Place> {
        let centres = Going { at, speed: 0.0, scale: 1.0 }.signs(None, present, s.hz)?;
        let mut all = s.all.clone();
        all.leave(&s.me);
        all.sign(s.me, centres, true, present, s.hz).ok()?;
        Some(Place { at, velocity: Offset([0.0; 3]), all, fresh: NEW_FOR * u64::from(s.hz) })
    }

    fn now<'a>(&'a self, by: &By<'a>) -> Option<Now<'a>> {
        let &By { me, takes, present, as_of, trail, far, alone, apart, doubt, own } = by;
        let range = self.all.range(&me)?;
        let zone = match (self.all.reach(), range.centres()) {
            (Reach::Everything, _) => return None,
            (Reach::Cells(n), Some(centres)) => Zone { centres: centres.clone(), cells: n + WANTED },
            _ => near(self.at)?,
        };
        let (at, velocity, presences) = (self.at, self.velocity, &self.all);
        let loading = Loading { who: me, at, velocity, takes, frame: present, presences, trail, far, alone };
        let untold = trail.untold(&me, presences, present);
        let (fresh, asked, looked) = (self.fresh, Asked::default(), Looked::default());
        Some(Now { loading, zone, trail, present, fresh, as_of, apart, doubt, untold, asked, looked, own })
    }
}

/// From where on the entries are to be read now: all before the horizon was here at the last look, `read`, but not all since.
fn read_from(read: &mut Frame, horizon: Option<Frame>, present: Frame, hz: u32) -> Frame {
    let complete = horizon.unwrap_or(present).min(present);
    let next = complete.max(Frame(present.0.saturating_sub(READ_AGAIN * u64::from(hz))));
    std::mem::replace(read, next).min(next)
}

/// The player's range and what lies around it, of which the cells are wanted.
fn wanted_zone(s: &Step<'_>, all: &Presences) -> Option<Zone> {
    let range = all.range(&s.me)?;
    match (all.reach(), range.centres()) {
        (Reach::Everything, _) => None,
        (Reach::Cells(n), Some(centres)) => Some(Zone { centres: centres.clone(), cells: n + WANTED }),
        _ => near(s.at?),
    }
}

/// What somebody who is everywhere looks after by themselves: what lies around the place where they are. All that is farther away comes by the exchange
/// ([`crate::exchange`]), and nobody goes through all there is with every look.
fn near(at: Pos) -> Option<Zone> {
    let Reach::Cells(n) = Reach::NEAR else { return None };
    Some(Zone { centres: Centres::of(at, SMALL)?, cells: n + WANTED })
}

/// Since when `who` has this cell, because they are there or are linked to it.
pub(crate) fn has_since(all: &Presences, who: &MemberKey, cell: &CellKey) -> Option<Frame> {
    all.holding(cell).find(|h| h.who == *who).map(|h| h.since)
}

/// Whether somebody who has had a cell since `theirs`, if at all, waits for whoever has had it since `mine` and is only in doubt of it.
fn waits_for(theirs: Option<Frame>, mine: Option<Frame>) -> bool {
    mine.is_some_and(|mine| theirs.is_none_or(|theirs| mine < theirs))
}

/// Whether this machine has a cell as of `at`, `within` with all in it, with nothing in it a guess, and all of it is `sure`.
fn is_whole(
    walks: &dyn Walks,
    (at, zone): (Frame, &Zone),
    (cell, within): (CellKey, bool),
    sure: &dyn Fn(&CellKey, Frame) -> bool,
) -> bool {
    let own = walks.with_own(at, zone, vec![CellAsk { cell, within, have: None }]);
    own.first().is_some_and(|own| walks.is_same(at, zone, own, sure))
}

impl Walking {
    /// What lies behind the player goes once `lets_go` says that it may.
    pub fn with_letting_go(mut self, lets_go: LetsGo) -> Walking {
        self.lets_go = Some(lets_go);
        self.with_places_going()
    }

    /// What is stepped beside the game is waited for, for a session on scripted time.
    pub fn go_inline(&mut self) {
        self.handed.waits = true;
    }

    /// Places go from memory once the file or somebody who stores has them. Without this nothing ever does:
    /// everybody holds the whole domain, and what went would be missing in this machine's next save.
    pub fn with_places_going(mut self) -> Walking {
        self.may_go = true;
        self
    }

    /// Whether this machine's copy of a cell may be old: others were there after this player, or before they began to tell this player
    /// of it. `false` for one that isn't here.
    pub fn is_old(&self, me: &MemberKey, all: &Presences, world: &WorldSnapshot, cell: &CellKey) -> bool {
        let (Some(since), Some(trail)) = (world.cell_since(cell), &self.trail) else { return false };
        let (range, present) = (all.range(me), world.frame());
        let was_there = |after: Frame| trail.last_others(me, cell, present.next()).iter().any(|(_, f)| *f > after);
        // The same copy as when it was found to be old: that this player went there with it since makes it no newer.
        if let Some((age, _)) = self.old_here.get(cell).filter(|(_, then)| *then == Some(since)) {
            return was_there(*age);
        }
        if range.is_some_and(|r| r.holds(cell)) {
            return trail.is_old(cell, me, all, (since, present));
        }
        let mine = had(trail, all, me, cell, present).map_or(since, |f| f.max(since));
        was_there(mine)
    }

    /// Those of `cells` that are old here are left out of the file from the next save on ([`Walking::old_for_save`]).
    pub fn note_old(
        &mut self,
        me: &MemberKey,
        all: &Presences,
        world: &WorldSnapshot,
        cells: impl IntoIterator<Item = CellKey>,
    ) {
        let mut notes = Vec::new();
        for c in cells {
            if self.old_here.contains_key(&c) || !self.is_old(me, all, world, &c) {
                continue;
            }
            // Until then the file has it from here.
            let had = self.trail.as_ref().and_then(|t| had(t, all, me, &c, world.frame()));
            let last = had.unwrap_or(Frame(0));
            notes.push(Note::new(c, Until::Step(world.steps_before().saturating_add(last.0)), false));
            let since = world.cell_since(&c);
            self.old_here.insert(c, (last.max(since.unwrap_or(last)), since));
        }
        if let Some(file) = self.disk().filter(|_| !notes.is_empty()) {
            file.note(notes);
        }
    }

    /// The cells of `world`, which is to be saved, that others have newer. Costs what changed since the last save, and those cells.
    pub fn old_for_save(&mut self, me: &MemberKey, all: &Presences, world: &WorldSnapshot) -> BTreeSet<CellKey> {
        let Some(saved) = self.disk().map(|f| f.saved()) else { return BTreeSet::new() };
        // What others did there is named by them; what this machine worked out there is told from what changed.
        let changed = saved.map(|(saved, _)| world.unsaved(&saved)).unwrap_or_default();
        self.note_old(me, all, world, changed.changed.into_iter().chain(changed.crossed));
        // Another copy came, or it turns out that nobody was there after this one.
        let is_right = |c: &CellKey| !self.doubt.contains(c) && !self.is_old(me, all, world, c);
        let right: Vec<CellKey> = self.old_here.keys().copied().filter(is_right).collect();
        right.iter().for_each(|c| _ = self.old_here.remove(c));
        let runs = right.into_iter().filter(|c| world.cell_since(c).is_some());
        let runs: Vec<Note> = runs.map(|c| Note::new(c, Until::Last, false)).collect();
        if let Some(file) = self.disk().filter(|_| !runs.is_empty()) {
            file.note(runs);
        }
        let mut out: BTreeSet<CellKey> = self.old_here.keys().copied().collect();
        out.extend(self.stand_ins_for_save(world));
        out.extend(self.elsewhere.iter().flat_map(|e| e.unread()));
        out
    }

    /// What only stands in for a place is no state of it: saved, it would look as new as the save, and count for the real one from then on. It is
    /// saved once somebody has used it, or the real one is here.
    fn stand_ins_for_save(&mut self, world: &WorldSnapshot) -> BTreeSet<CellKey> {
        let stand: BTreeMap<CellKey, Option<u64>> =
            self.old_copies.iter().filter(|(_, o)| o.beside.is_some()).map(|(c, o)| (*c, o.step)).collect();
        let is_right =
            |c: &CellKey| !stand.contains_key(c) && !self.old_here.contains_key(c) && world.cell_since(c).is_some();
        let ended = self.stood_out.iter().filter(|c| is_right(c)).map(|c| Note::new(*c, Until::Last, false));
        // The file has it from then, however long it stands here.
        let new = stand.iter().filter(|(c, _)| !self.stood_out.contains(c));
        let notes: Vec<Note> =
            ended.chain(new.filter_map(|(c, step)| Some(Note::new(*c, Until::Step((*step)?), false)))).collect();
        if let Some(file) = self.disk().filter(|_| !notes.is_empty()) {
            file.note(notes);
        }
        self.stood_out = stand.into_keys().collect();
        self.stood_out.clone()
    }

    /// A place that nobody online has is asked for there.
    pub fn with_elsewhere(mut self, elsewhere: Box<dyn Elsewhere>) -> Walking {
        self.elsewhere = Some(elsewhere);
        self
    }

    /// This player is about to be at `at`, by a teleport or as they arrive: what lies around it is fetched as if they stood there
    /// already, until this is called without a place.
    pub fn aim(&mut self, at: Option<Pos>, now: HostTime) {
        if self.aim.map(|a| a.at) != at {
            self.aim = at.map(|at| Aim { at, since: now, ready: false, whole: false, from: None });
            self.next = None;
        }
    }

    /// Since when that place is fetched, and whether all within [`GROUND`] of it is here, so that they
    /// may go there now.
    pub fn aimed(&self) -> Option<(HostTime, bool)> {
        self.aim.map(|a| (a.since, a.ready))
    }

    /// Whether everybody who was asked for this cell said that they haven't got it, while this player's own world has it
    /// ([`Step::behind`]).
    pub fn is_nobodys(&self, cell: &CellKey) -> bool {
        self.mine.contains_key(cell)
    }

    /// Of what is only this player's own, whatever somebody else came to have since, up to `upto`: it isn't any more, for all that is known.
    fn no_longer_mine(&mut self, me: &MemberKey, upto: Frame) -> Vec<CellKey> {
        let Some(trail) = &self.trail else { return Vec::new() };
        let got = |c: &CellKey, at: &mut Frame| trail.others_got(c, me, (*at, upto));
        self.mine.extract_if(.., got).map(|(c, _)| c).collect()
    }

    /// Whether it is known what is this player's own as of `at`, where they go on; to be asked on each tick once every action up to then
    /// is here. Whatever somebody else came to have after it was asked for is asked for again. Of whom nothing is heard for
    /// [`ONCE_MORE`], they have it.
    pub fn knows_own(&mut self, me: &MemberKey, at: Frame, now: HostTime) -> bool {
        for c in self.no_longer_mine(me, at) {
            self.again.entry(c).or_insert(now.plus(ONCE_MORE));
        }
        self.again.retain(|_, until| now < *until);
        self.again.is_empty()
    }

    /// These went in from this player's own world, as it was at the first of the two frames, when they went on at the second.
    /// `kept` is how it all was then.
    pub fn put_in(&mut self, time: (Frame, Frame), cubes: Vec<Lack>, kept: Option<Sealed>) {
        self.own_put = Some(OwnPut { time, cubes, kept, late: false });
    }

    /// The time in which it is to be looked at what has begun, since something came late from then ([`Walking::begun`]). Not after all of
    /// that is `settled`.
    pub fn asks_begun(&mut self, settled: Frame) -> Option<(Frame, Frame)> {
        drop(self.own_put.take_if(|p| settled >= p.time.1 && !p.late));
        self.own_put.as_mut().and_then(|p| std::mem::take(&mut p.late).then_some(p.time))
    }

    /// These began in that time with somebody else, who has said so late: they are theirs, so they are asked for. Gives those that this
    /// player had, and how they were then.
    pub fn begun(&mut self, cells: &[CellKey]) -> (Vec<CellKey>, Option<&Sealed>) {
        let Some(p) = &self.own_put else { return (Vec::new(), None) };
        let put = |c: &&CellKey| p.cubes.iter().any(|l| l.cell == **c || l.within && lies_in(c, &l.cell));
        let theirs: Vec<CellKey> = cells.iter().filter(put).copied().collect();
        if !theirs.is_empty() {
            self.said
                .push(format!("regions: {} cells of this player's own had begun with somebody else", theirs.len()));
            self.may_be_old(theirs.iter().copied());
            self.next = None;
        }
        (theirs, self.own_put.as_ref().and_then(|p| p.kept.as_ref()))
    }

    /// Cells that somebody has begun since this was asked last, though a newer copy is here than they began from: they didn't hear of it in
    /// time. Each with the frame as of which this player has it, and the one from which it is used without that.
    pub fn begun_without_mine(
        &mut self,
        s: &Step<'_>,
        world: &pe_world::WorldSnapshot,
        present: Frame,
    ) -> Vec<(CellKey, (Frame, Frame))> {
        // What is signed for the frame to come isn't in yet.
        let upto = Frame(present.0.saturating_sub(1));
        let since = std::mem::replace(&mut self.starts_read, upto);
        let new = world.started_in((since, upto)).into_iter().filter(|(c, _)| !self.begun.contains_key(c));
        let mine = |(c, used): (CellKey, Frame)| {
            // From the file they come with the file's own search.
            let (at, _) = self.older(s, world, &c, present).filter(|(at, in_memory)| *in_memory && *at < used)?;
            let copy = Copied { hash: Hash::ZERO, step: s.steps_before.saturating_add(at.0) };
            world.began(&c).is_some_and(|b| b.copy.is_none_or(|c| c.step < copy.step)).then_some((c, (at, used)))
        };
        new.filter_map(mine).collect()
    }

    /// Whether all that is wanted around that place is here, and as the others have it.
    pub fn is_whole_there(&self) -> bool {
        self.aim.is_some_and(|a| a.whole)
    }

    /// Whether something that the player should have around them is still on its way.
    pub fn lacks_some(&self) -> bool {
        self.lacks
    }

    /// The cells come into another world from here on: what was found out about this one doesn't count there. Who was where stays.
    pub fn begin_anew(&mut self) {
        if let (Some(at), Some(trail)) = (self.began_before.take(), &mut self.trail) {
            trail.began_with_all(at);
        }
        (self.words, self.mending) = (Vec::new(), None);
        [&mut self.doubt, &mut self.alone_in_doubt, &mut self.later].into_iter().for_each(BTreeSet::clear);
        (self.mine, self.again, self.own_put) = (BTreeMap::new(), BTreeMap::new(), None);
        self.large_open.clear();
        self.guesses.clear();
        self.came_guessed.clear();
        (self.apart, self.apart_since) = (BTreeMap::new(), BTreeMap::new());
        self.differed.clear();
        (self.prefer, self.differ) = (BTreeMap::new(), Differ::default());
        (self.came_in, self.before) = (CameIn::default(), Vec::new());
        (self.next, self.round) = (None, None);
    }

    /// The cells come into a second world, which began with the whole domain as somebody had it at `at`: what was old there is old in it. What this
    /// player knows of who was where stays, as only that says what they had to themselves. Until [`Self::went_over`] or [`Self::begin_anew`].
    pub fn begin_beside(&mut self, at: Option<Frame>) {
        self.begin_anew();
        if let (Some(at), Some(trail)) = (at, &mut self.trail) {
            self.began_before = Some(trail.old_before());
            trail.began_with_all(at);
        }
    }

    /// The second world is the running one now.
    pub fn went_over(&mut self) {
        self.began_before = None;
    }

    /// While `on`, others are answered and followed, but nothing is asked for except by [`Walking::knows_own`]: something is about to go in.
    pub fn wait(&mut self, on: bool) {
        (self.waits, self.next, self.round) = (on, None, None);
    }

    /// The world of a return has just taken this one's place. Whatever was asked before that no longer counts, whatever frame it is as of: whoever gave it may not have had their own return in, and in
    /// their world of before is what was deleted meanwhile (case 4, `l4-753d`; @engine-architect). That goes for answers that wait here, for those still on their way, and for older copies that are read or
    /// stepped beside the game. What is lacking in this world is looked for and asked for anew.
    pub fn forget_asked(&mut self, cells: &mut Cells) {
        cells.forget_asked();
        self.held = Held::default();
        self.handed.forget();
        self.words.clear();
        if let Some(e) = &mut self.elsewhere {
            e.forget_wanted();
        }
        (self.next, self.round) = (None, None);
    }

    /// For tests: whatever comes from now on waits as if its frame were stepped again, or no longer.
    #[cfg(test)]
    pub(crate) fn keeps_waiting(&mut self, on: bool) {
        self.held.stays = on;
    }

    /// Whether what somebody gave of this cell waits to go in.
    #[cfg(test)]
    pub(crate) fn has_waiting(&self, cell: CellKey) -> bool {
        self.held.has(&CellAsk { cell, within: false, have: None })
    }

    /// Who was where, as far as this player was there.
    pub fn trail(&self) -> Option<&Trail> {
        self.trail.as_ref()
    }

    /// Whoever is given the whole domain gets the places along that have changed since these states: nobody else may be left by then who tells the others of them.
    pub fn can_tell(&mut self, lately: Lately) {
        self.lately = lately;
    }

    /// As of which frames somebody was given the whole domain, lately: they ask what has changed since then.
    pub fn gave_all(&self) -> Vec<Frame> {
        self.gave_all.iter().copied().collect()
    }

    /// This player's world is the whole domain as somebody gave it, as of `at` ([`Walks::give_all`]), and `all` says who was where then. What was old at the giver's is
    /// old here too, until it comes anew.
    pub fn began_with_all(&mut self, hz: u32, at: Frame, all: &Presences) {
        let mut trail = Trail::new(hz, at, all.clone());
        trail.began_with_all(at);
        (self.trail, self.read, self.reach) = (Some(trail), at, all.reach());
        self.were = all.ranges().map(|(m, _)| *m).collect();
    }

    /// The answers for what every part has, for whoever begins with it ([`crate::part_start`]).
    pub fn take_of_all(&mut self) -> Vec<CellEvent> {
        std::mem::take(&mut self.of_all)
    }

    pub fn counts(&self) -> WalkCounts {
        self.counts
    }

    /// What there is to tell the player of places that others had differently, once.
    pub fn take_news(&mut self) -> Vec<differ::News> {
        self.differ.take_news()
    }

    /// (Regions, step 4) Of `cells`, which only the other side has right: those that nobody who is here can give, since whoever had them
    /// last is gone. This machine's own old copy is the newest there is then, so it isn't to go. To be asked before the world is stepped
    /// without the others.
    ///
    /// Where everybody holds the whole domain, anybody of the other side who is here can give it: they have named it as theirs, whether anybody was ever there or not. A script may have made something where nobody
    /// ever was, and with this machine's own copy kept, only one of the two had that, for good (case 45).
    pub fn nobody_gives(
        &self,
        j: &Join<'_>,
        s: &Step<'_>,
        cells: &BTreeSet<CellKey>,
        present: Frame,
    ) -> BTreeSet<CellKey> {
        let Some(mut trail) = self.trail.clone() else { return BTreeSet::new() };
        j.put_into(&mut trail);
        // The other side counts as one with this one here: that is what is being done.
        let s = Step { apart: &[], returns: &[], ..*s };
        if !self.may_go && j.theirs.iter().any(|m| s.linked.contains(m) && !self.over.contains(m)) {
            return BTreeSet::new();
        }
        cells.iter().filter(|c| !is_had(&s, &self.over, &trail, c, present)).copied().collect()
    }

    /// (Regions, step 4) The world in which both sides are one has just taken this one's place. Whatever only the others had right isn't
    /// in it and is fetched like any other place, and `old` ([`Walking::nobody_gives`]) stands as it was here: whoever comes there, everybody
    /// is told that it began without its real state (entry 17). `right`: what was worked out here.
    #[allow(clippy::too_many_arguments, reason = "each is something else")]
    pub fn join(
        &mut self,
        j: &Join<'_>,
        old: &BTreeSet<CellKey>,
        more: Option<OnceMore>,
        right: &BTreeSet<CellKey>,
        s: &Step<'_>,
        replica: &dyn Replica,
        agree: &dyn Agreement,
    ) {
        self.keep_trail(s, replica, agree);
        let Some(trail) = &mut self.trail else { return };
        j.put_into(trail);
        let was = WereApart { theirs: j.theirs.clone(), from: j.from, to: j.to };
        if !self.sides.contains(&was) {
            self.sides.push(was);
        }
        // What the world from before lacked isn't lacking in this one.
        self.late = Late::default();
        // Before all of it counts as changed: only what is another now is told of.
        let gave = std::mem::take(&mut self.gave);
        self.changed_from(j.from);
        self.are_right(right);
        self.read_trail(s, replica, agree);
        let trail = self.trail.as_ref().expect("it was there above");
        let had = |c: &CellKey| trail.last_by(&s.me, c, replica.frame().next()).unwrap_or(j.from);
        self.old_copies.extend(old.iter().map(|c| (*c, Old { copy: Some((had(c), None)), ..Old::default() })));
        self.old_part = None;
        // What was asked for, said and found out was about the world from before. Those who got something from here are on this side, and
        // put the two together themselves. But if this is a return that was in already and has been worked out once more, they have got what it
        // came to the first time, and ask again.
        if let Some(more) = more {
            self.gave = gave;
            self.once_more(more, &s.me, s.now);
        }
        (self.words, self.mending) = (Vec::new(), None);
        [&mut self.apart, &mut self.not_yet_one].into_iter().for_each(BTreeMap::clear);
        self.apart_since.clear();
        self.differed.clear();
        self.differ = Differ::default();
        self.next = None;
    }

    /// These were worked out anew with everybody's actions. Whatever was found out about them was about the world from before, and above all what somebody gave of them since the parting, which
    /// [`Self::changed_from`] has just put in doubt: that isn't in them any more. In doubt they would be given to nobody, and those who fetch them from here, since they had an older version, would wait
    /// for each other (case 44: a large place that all three stood in, for 47 s and for 176 s).
    ///
    /// Nor is a larger one in doubt with all that lies in it, if one of these does (@chunks-reviewer): all of it would be asked for, and come as a guess from whoever isn't done yet. What else lies in it the
    /// other side did nothing to, or it would have been worked out or fetched as well.
    ///
    /// And from whichever older copy one of them began before, that doesn't count any more: it has everybody's actions in it now. Else the next copy that somebody begins it from would count as newer, only since
    /// it is of a later step, though they begin it so because they lack it (loss game, round 2: a copy with nothing in it, as of a frame after the return's, @diverge-eng). Nobody clears a place by beginning it:
    /// that is an edit, which goes to all and is in what was worked out.
    fn are_right(&mut self, right: &BTreeSet<CellKey>) {
        let (above, alone) = (cubes_above(right), &self.alone_in_doubt);
        let is = |c: &CellKey| right.contains(c) || above.contains(c) && !alone.contains(c);
        self.prefer.retain(|c, _| !is(c));
        self.unlike.retain(|c, _| !is(c));
        self.doubt.retain(|c| !is(c));
        self.alone_in_doubt.retain(|c| !right.contains(c));
        self.begun.retain(|c, _| !right.contains(c));
        self.newer.retain(|c, _| !right.contains(c));
    }

    fn once_more(&mut self, more: OnceMore, me: &MemberKey, now: HostTime) {
        let cells: Vec<Lack> = more.changed.iter().map(|&cell| Lack { cell, within: false }).collect();
        self.gave.replaced(me, &cells, now);
        // Nobody is asked for these: whoever got them from here has the wrong ones still, and nothing that came of them counts any more.
        let stays = |c: &CellKey| more.stays.contains(c);
        // Nor for a cube that has one of them in it: it would come with all of them.
        self.doubt.retain(|c| !more.stays.iter().any(|s| lies_in(s, c)));
        self.prefer.retain(|c, _| !stays(c));
        self.unlike.retain(|c, _| !stays(c));
        // An old copy that went in there meanwhile is gone, and what stands there now is none.
        self.old_copies.retain(|c, _| !stays(c));
        self.came_at.iter_mut().for_each(|(.., cubes)| cubes.retain(|c| !stays(&c.cell)));
    }

    /// These old copies begin now, since somebody comes there or something went in: everybody is told, and nobody is asked for them any more. If
    /// somebody has a newer one all the same, they say so.
    fn begin_old(&mut self, cells: &[CellKey], steps_before: u64) {
        for cell in cells {
            if let Some(old) = self.old_copies.remove(cell) {
                let copy = old.copied(steps_before);
                if old.used || old.beside.is_some() {
                    self.begun.insert(*cell, (copy, None));
                    self.guess_over.remove(cell);
                }
                self.starts.push(match copy {
                    Some(copy) => Start::Copy { cell: *cell, copy },
                    None => Start::Empty { lowest: *cell, size: [1; 3] },
                });
                self.doubt.remove(cell);
                self.handed.begun(&[*cell]);
            }
        }
    }

    /// Which of the old copies begin, since this player has come there, and which don't count any more, since somebody has a newer one.
    /// `part`: this machine's newest state that is stated, or the first from a frame on. `came`: in which of those that are [`Old::fresh`] something
    /// lies that didn't come with them.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    fn look_at_old(
        &mut self,
        s: &Step<'_>,
        present: Frame,
        part: &dyn Fn(Option<Frame>) -> Option<(Frame, Arc<dyn Part>)>,
        came: &BTreeSet<CellKey>,
    ) {
        let one = |m: &&MemberKey| !s.apart.contains(m) && !self.over.contains(m);
        let with: BTreeSet<MemberKey> = s.linked.iter().filter(one).copied().collect();
        if self.old_copies.is_empty() {
            (self.old_part, self.old_with) = (None, with);
            return;
        }
        let Some(trail) = &self.trail else { return };
        // Of one that stands in, whoever has turned up may have the real one, and is asked. Until they give it, it stays what it is.
        let new = with.iter().any(|m| !self.old_with.contains(m));
        let known = trail.how_much();
        let same = std::mem::replace(&mut self.old_known, known) == known;
        let had = |(c, old): (&CellKey, &Old)| {
            let has = match old.beside {
                None => is_had(s, &self.over, trail, c, present),
                Some(at) => new || !same && trail.is_old(c, &s.me, s.all, (at, present)),
            };
            has.then_some((*c, old.beside.is_none()))
        };
        let had: Vec<(CellKey, bool)> = self.old_copies.iter().filter_map(had).collect();
        self.old_with = with;
        for (c, goes) in had {
            if goes {
                self.old_copies.remove(&c);
            }
            self.cell_may_be_old(c);
        }
        // One of which somebody may have a newer one isn't told of before they have said.
        let there = |c: &&CellKey| has_since(s.all, &s.me, c).is_some() && !self.doubt.contains(c);
        let there: Vec<CellKey> = self.old_copies.keys().filter(there).copied().collect();
        self.begin_old(&there, s.steps_before);
        // Of the others: did anything go in? It costs what is another since the last look.
        let Some((newest, now)) = part(None) else { return };
        if self.old_part.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &now)) {
            for is in now.changed(self.old_part.as_deref()) {
                let Some(old) = self.old_copies.get_mut(&is.cell) else { continue };
                old.used |= match (old.copy, old.stands) {
                    (None, _) => is.hash != Hash::ZERO,
                    (Some(_), Some(stood)) => asked_alone(&*now, &is.cell) != stood,
                    (Some(_), None) => false,
                };
            }
        }
        for (cell, old) in self.old_copies.iter_mut().filter(|(_, old)| old.fresh && newest > old.since.1) {
            (old.fresh, old.used) = (false, old.used || came.contains(cell));
        }
        for (cell, old) in &mut self.old_copies {
            let Some((_, hash)) = old.copy.as_mut().filter(|_| old.stands.is_none()) else { continue };
            // As soon as it stands, before anything can have gone in.
            let then = match old.beside {
                None => Some(now.clone()),
                Some(_) if newest <= old.since.1 => None,
                Some(_) => part(Some(old.since.0.next())).map(|(_, p)| p),
            };
            let Some(then) = then else { continue };
            let is = asked_alone(&*then, cell);
            old.stands = Some(is);
            hash.get_or_insert(is);
            // What changed before this look isn't named again.
            old.used |= asked_alone(&*now, cell) != is;
        }
        self.old_part = Some(now);
        // As long as somebody is asked for a newer one, it is only remembered: if there is one, it goes in, and what came since stays.
        let used = self.old_copies.iter().filter(|(c, old)| old.used && !old.fresh && !self.doubt.contains(c));
        let used: Vec<CellKey> = used.map(|(c, _)| *c).collect();
        self.counts.used += used.len() as u64;
        self.begin_old(&used, s.steps_before);
    }

    /// Whether an older copy or nothing stands in this cell, and whether it was used.
    #[cfg(test)]
    pub(crate) fn stands_in(&self, cell: &CellKey) -> Option<bool> {
        self.old_copies.get(cell).filter(|old| old.beside.is_some()).map(|old| old.used)
    }

    /// As if this player had come to be in doubt about this cell.
    #[cfg(test)]
    pub(crate) fn doubts_for_test(&mut self, cell: CellKey) {
        self.doubt.insert(cell);
    }

    /// As if an older copy had stood in this cell since the beginning, and nobody had used it.
    #[cfg(test)]
    pub(crate) fn stands_from_the_start(&mut self, cell: CellKey) {
        let (copy, since) = (Some((Frame(1), None)), (Frame(1), Frame(1)));
        self.old_copies.insert(cell, Old { copy, beside: Some(Frame(1)), since, ..Old::default() });
    }

    /// As if two worlds had been joined here, with those of `theirs` on the other side since `from`.
    #[cfg(test)]
    pub(crate) fn was_apart_from(&mut self, theirs: BTreeSet<MemberKey>, (from, to): (Frame, Frame)) {
        self.sides.push(WereApart { theirs, from, to });
    }

    /// How many cells are in doubt, and how many are looked for.
    #[cfg(test)]
    pub(crate) fn still_asks_for(&self) -> (usize, usize) {
        (self.doubt.len(), self.handed.wanted().count())
    }

    /// Whatever older copy goes in here comes too late for its frame ([`handed::Handed::late`]).
    #[cfg(test)]
    pub(crate) fn make_late(&mut self) {
        self.handed.late = true;
    }

    /// As if nobody had this cell as it is now: the newest older copy is looked for.
    #[cfg(test)]
    pub(crate) fn nobody_has(&mut self, cell: CellKey, now: HostTime) {
        self.handed.want(cell, now);
    }

    /// How often that was so.
    #[cfg(test)]
    pub(crate) fn were_late(&self) -> u64 {
        self.handed.were_late
    }

    /// Whether the newest older copy of this cell is being looked for.
    #[cfg(test)]
    pub(crate) fn is_looked_for(&self, cell: &CellKey) -> bool {
        self.handed.wanted().any(|c| c == cell)
    }

    /// Somebody has turned up who may have a newer copy of this cell.
    #[cfg(test)]
    pub(crate) fn may_have_newer(&mut self, cell: CellKey) {
        self.doubt.insert(cell);
        self.next = None;
    }

    /// Nobody gives these, and this machine's own don't count as a copy either, since they are a guess here or in doubt. But they are here, with all that lies in them. So nothing goes in in their place, and
    /// they are looked for no longer, from nobody in particular either: else a guess would be looked for in this way again and again, and never end ([`Self::guess_stays`], @chunks-reviewer). They become
    /// no newer by that: whoever has a newer one still counts.
    fn go_on_as_they_are(&mut self, cells: &[CellKey]) {
        self.handed.begun(cells);
        cells.iter().for_each(|c| self.has_come(&CellAsk { cell: *c, within: false, have: None }));
    }

    /// Nobody has a newer one than what stands in these cells, though somebody might have: they stay what they are, as of `at`.
    fn stay_old(&mut self, cells: &[CellKey], at: Frame) {
        self.handed.begun(cells);
        for c in cells {
            self.doubt.remove(c);
            self.old_copies.get_mut(c).into_iter().for_each(|o| o.beside = Some(at));
        }
    }

    /// (Regions; [`crate::left_out`]) These cells are fetched anew from `from`, who has them right.
    pub fn take_from(&mut self, cells: &BTreeSet<CellKey>, from: MemberKey) {
        cells.iter().for_each(|c| self.fetch_from(*c, from));
    }

    fn fetch_from(&mut self, cell: CellKey, from: MemberKey) {
        self.counts.mended += 1;
        self.prefer.insert(cell, from);
        self.may_be_old([cell]);
        self.next = None;
    }

    /// These may be others now, with all that lies in them. What is asked for in parts just now has a doubt for each: the cell itself comes alone, and
    /// that would end the only one there is, though something in a smaller one is another. Whoever is to be asked first for it is for each of them, or somebody
    /// with the same old copy would say that all is as it was.
    fn may_be_old(&mut self, cells: impl IntoIterator<Item = CellKey>) {
        let mut all: Vec<CellKey> = cells.into_iter().collect();
        while let Some(c) = all.pop() {
            if self.apart.contains_key(&c) {
                let first = self.prefer.get(&c).copied();
                for part in (0..8).filter_map(|n| cube_at(&c, n)) {
                    first.into_iter().for_each(|m| _ = self.prefer.insert(part, m));
                    all.push(part);
                }
            }
            self.doubt.insert(c);
            self.alone_in_doubt.remove(&c);
        }
    }

    /// Somebody may have a newer copy of this very cell; each cell in it has a copy of its own. If nobody gives it, that is known of this cell and there
    /// is no more to ask. With a doubt for its parts as well those would be asked for next, then theirs, and so on down to the smallest there are.
    fn cell_may_be_old(&mut self, cell: CellKey) {
        if self.doubt.insert(cell) {
            self.alone_in_doubt.insert(cell);
            self.next = None;
        }
    }

    /// This came. Of a cell alone it says nothing of the smaller ones in it: they go on being asked for by themselves.
    fn has_come(&mut self, ask: &CellAsk) {
        self.doubt.remove(&ask.cell);
        self.old_here.remove(&ask.cell);
        self.again.remove(&ask.cell);
        self.prefer.remove(&ask.cell);
        if ask.within {
            self.apart.remove(&ask.cell);
            self.doubt.retain(|c| !lies_in(c, &ask.cell));
            self.old_here.retain(|c, _| !lies_in(c, &ask.cell));
            self.prefer.retain(|c, _| !lies_in(c, &ask.cell));
        }
    }

    /// Nobody gives this cell. If it is one of those that are here in any world, it stays as it is here, also with a guess in it: it is neither asked for in parts nor begun from an older
    /// copy, and if it still differs the next comparison names it again (@chunks-reviewer). Whether it is such a one.
    fn large_stays(&mut self, cell: &CellKey) -> bool {
        let is_large = cell.level >= pe_world::walk::ALL_FROM;
        if is_large {
            self.has_come(&CellAsk { cell: *cell, within: false, have: None });
        }
        is_large
    }

    /// A return has gone in, and the others have these cells right. Those that are here in any world aren't on their way here like the rest, but stand as they were, as a guess
    /// (`put_worked` in pe-replica). Nothing that looks for what is lacking names them, so they are asked for from here on, until they are no guess any more (@chunks-reviewer).
    pub fn large_are_guesses(&mut self, cells: impl Iterator<Item = CellKey>, now: HostTime) {
        self.large_open.extend(cells.filter(|c| c.level >= pe_world::walk::ALL_FROM).map(|c| (c, now)));
        self.next = None;
    }

    /// `open` are guesses in this player's world. Of those that a return left as one, whichever wasn't asked for within [`LARGE_AGAIN`] is in doubt again: right after a return the others may
    /// all say for a moment that they don't have it whole.
    fn doubt_large(&mut self, open: &[CellKey], now: HostTime) {
        self.large_open.retain(|c, _| open.contains(c));
        let due: Vec<CellKey> = self.large_open.iter().filter(|(_, at)| now >= **at).map(|(c, _)| *c).collect();
        due.into_iter().for_each(|c| self.cell_may_be_old(c));
    }

    /// `open` are the places that are a guess in this player's world, each with the frame since when. Their statements name each of those they are in as lacking, and that is excused as long as
    /// somebody else who is in it has it for certain: on the understanding that this player gets it from them. But they have been there all along, so nothing that looks for what is missing
    /// or old names it, and it stayed a guess for good. So it is asked for, whoever has been there longer: that counts only for those who hold theirs to be right.
    ///
    /// **Only somebody who has been there without a break for as long as this player, or since before it became a guess, is asked** (@chunks-reviewer, @engine-architect): all that this player did
    /// there went to them. Whoever came later may have an older copy and take it for certain, and what this player built there meanwhile would jump back. If there is nobody like that, this
    /// player's own version counts ([`Walks::own_places_count`]).
    ///
    /// Gives those of which that is so though there is somebody: none of them has it for certain either, by their answers, and this player has been there longest, or of two who came in the same
    /// frame the lot names them ([`pe_seams::tie::whose`]). The others then get it from here.
    fn doubt_guesses(&mut self, s: &Step<'_>, open: &[(CellKey, Frame)]) -> Vec<CellKey> {
        let had = |c: &CellKey, upto: Frame| -> Vec<(Frame, MemberKey)> {
            let all = s.all.holding(c).filter(|h| h.since <= upto).map(|h| (h.since, h.who));
            all.filter(|(_, m)| *m != s.me && s.linked.contains(m)).collect()
        };
        let mut now = BTreeMap::new();
        for of in open {
            let Some(own) = s.all.present(&s.me, &of.0) else { continue };
            let had = had(&of.0, own.max(of.1));
            if had.is_empty() {
                continue;
            }
            let new = || Guess { since: s.now, due: s.now.plus(GUESS_FOR), wait: GUESS_AGAIN[0], ..Guess::default() };
            let mut g = self.guesses.remove(&of.0).unwrap_or_else(new);
            // Somebody nobody hears from is asked as well, but not waited for.
            let heard = had.iter().copied().filter(|(_, m)| !self.quiet.contains(m)).chain([(own, s.me)]);
            let heard: Vec<(Frame, MemberKey)> = heard.collect();
            let first = heard.iter().map(|(f, _)| *f).min().unwrap_or(own);
            let longest = heard.into_iter().filter(|(f, _)| *f == first).map(|(_, m)| m);
            g.is_first = pe_seams::tie::whose(first, None, longest) == Some(s.me);
            g.had = had.into_iter().map(|(_, m)| m).collect();
            // Not while somebody is apart, or what this player had in another world is to come in: then theirs may be newer.
            g.own = own < of.1 && s.apart.is_empty() && !s.behind.is_some_and(|has| has(&of.0));
            if !g.logged && s.now >= g.since.plus(GUESS_SAID) {
                g.logged = true;
                let who: Vec<String> = g.had.iter().copied().map(crate::leave::player).collect();
                let last = g.said.map_or("nobody has answered yet".into(), |(who, says)| {
                    let says = match says {
                        Says::Here(_) => "gave it, and it is a guess again",
                        Says::NotYet => "said \"not yet\"",
                        _ => "didn't have it for certain either",
                    };
                    format!("{} {says}", crate::leave::player(who))
                });
                self.said.push(format!(
                    "regions: the place of level {} at {:?} has been a guess here for {:.0} s (since frame {}), and {} had it before that; asked {} time(s), and last {last}",
                    of.0.level,
                    of.0.c,
                    s.now.secs_since(g.since),
                    of.1.0,
                    who.join(", "),
                    g.asked
                ));
            }
            now.insert(of.0, g);
        }
        // Of a place that is no guess any more, or that nobody else has had for so long, there is nothing left to ask.
        for (c, g) in std::mem::replace(&mut self.guesses, now) {
            if g.waits && !self.prefer.contains_key(&c) {
                self.has_come(&CellAsk { cell: c, within: false, have: None });
            }
        }
        let due = |(c, g): &(&CellKey, &Guess)| s.now >= g.due && !self.doubt.contains(c);
        let due: Vec<CellKey> = self.guesses.iter().filter(due).map(|(c, _)| *c).collect();
        for c in due {
            self.cell_may_be_old(c);
            let Some(g) = self.guesses.get_mut(&c) else { continue };
            (g.asked, g.waits) = (g.asked + 1, true);
            let most = if s.now < g.since.plus(GUESS_NEW[0]) { GUESS_NEW[1] } else { GUESS_AGAIN[1] };
            (g.due, g.wait) = (s.now.plus(g.wait), (2 * g.wait).min(most));
        }
        let counts = self.guesses.iter().filter(|(_, g)| g.is_first && g.in_vain >= GUESS_ROUNDS);
        counts.map(|(c, _)| *c).collect()
    }

    /// Nobody gives this cell, which was only asked for since it is a guess here ([`Self::doubt_guesses`]). So it stays as it is for now: it is neither asked for in parts nor begun from an older
    /// copy, since this player has worked it out. Whether it is such a one.
    /// `silent`: one of those asked didn't answer, or only said "not yet", so they may have it all the same ([`Self::may_have`]), and this wasn't in vain yet; but for somebody nobody hears from, who isn't
    /// waited for (@chunks-reviewer).
    ///
    /// **The same if it was asked for for another reason, if this player has been there since before it was a guess** ([`Guess::own`]): that is no round, but nobody has an older copy that is any better. Two such
    /// answers within some seconds had the newest older copy looked for, and somebody who had left gave theirs, a guess as well. With that in it was one for a new reason, whatever was decided of the things in it, and a script
    /// that looked around itself there made its thing a guess again with every step (`1341p11`, `1350p2`; @engine-architect).
    fn guess_stays(&mut self, cell: &CellKey, silent: bool) -> bool {
        let (waits, own) = self.guesses.get_mut(cell).map_or((false, false), |g| (std::mem::take(&mut g.waits), g.own));
        let is = (waits || own) && !self.prefer.contains_key(cell);
        if is {
            let quiet = &self.quiet;
            let in_vain = |g: &Guess| waits && (!silent || g.had.iter().any(|m| quiet.contains(m)));
            self.guesses.entry(*cell).and_modify(|g| g.in_vain += u32::from(in_vain(g)));
            self.has_come(&CellAsk { cell: *cell, within: false, have: None });
        }
        is
    }

    /// The same of a guess that is to come from somebody in particular, or is in doubt for another reason ([`Self::stays_own`] is only for what this player has for certain). As long as somebody may still give it
    /// (`silent`), it is asked for once more; then it stays as it is, and is asked for as a guess again. An older copy is never looked for: `1354p3` had one that way. Not of what is to be begun from a newer copy
    /// ([`Self::nobody_has_newer`]).
    fn own_guess_stays(&mut self, cell: &CellKey, silent: bool) -> bool {
        if !self.guesses.get(cell).is_some_and(|g| g.own) || self.newer.contains_key(cell) {
            return false;
        }
        if !silent {
            self.has_come(&CellAsk { cell: *cell, within: false, have: None });
        }
        self.next = None;
        true
    }

    /// These are asked for now.
    fn large_asked(&mut self, cells: &[CellKey], now: HostTime) {
        for c in cells {
            self.large_open.entry(*c).and_modify(|at| *at = now.plus(LARGE_AGAIN));
        }
    }

    /// `cube` is asked for in parts for a while. Whether it was already.
    fn take_apart(&mut self, cube: CellKey, now: HostTime) -> bool {
        let was = self.apart.insert(cube, now.plus(APART)).is_some();
        if !was && self.doubt.contains(&cube) && !self.alone_in_doubt.contains(&cube) {
            self.may_be_old([cube]);
        }
        was
    }

    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// What the player is to know of the domain's file.
    pub fn take_told(&mut self) -> Vec<&'static str> {
        self.elsewhere.as_mut().map(|e| e.take_told()).unwrap_or_default()
    }

    /// Whether what came of these cubes, new or "the same", was worked out with the actions that this machine has too. If it wasn't,
    /// one of the two gets something late yet, so they are asked for again, by their hash, until it was (@engine-architect).
    fn compare(&mut self, cells: &[CellKey], alike: bool, now: HostTime) {
        for c in cells {
            if alike {
                self.unlike.remove(c);
            } else {
                let at = self.unlike.entry(*c).or_insert((now, now.plus(Duration::from_secs(CAME_FOR))));
                at.0 = now.plus(UNLIKE);
            }
        }
    }

    /// Those of them that are due, each once until an answer for it comes: the doubt stays until then anyway. One that is asked for in parts may never get one for itself, as the place that this player stands in, which is
    /// theirs alone. With that due for good its parts were asked for again in every tick though each was the same, and whoever went over from far away never got there (`988p1`).
    fn ask_unlike(&mut self, now: HostTime) {
        self.unlike.retain(|_, (_, until)| now < *until);
        let mut due: Vec<CellKey> = Vec::new();
        for (c, (at, until)) in self.unlike.iter_mut().filter(|(_, (at, _))| now >= *at) {
            due.push(*c);
            *at = *until;
        }
        self.may_be_old(due);
    }

    /// An action of `f` came late and was given to the replica: who was where is read again from there on. What it changes is known once it is
    /// in effect ([`Walking::advanced`]).
    pub fn came_late(&mut self, f: Frame) {
        self.read = self.read.min(f);
        self.starts_read = self.starts_read.min(Frame(f.0.saturating_sub(1)));
        self.late.came(f, self.gave.is_complete(f));
    }

    /// What the replica did now, and from which frame on it still lacks something ([`pe_seams::RerunStatus::lacking_from`]).
    pub fn advanced(&mut self, a: &pe_seams::Advance, lacking_from: Option<Frame>) {
        let now = self.late.in_effect(a, lacking_from);
        if let Some(from) = now.from {
            self.changed_from(from);
        }
        if let Some(from) = now.counted_on {
            self.gave.changed_from(from);
        }
    }

    /// Whether late poses are here that wait a moment to be stepped again together ([`crate::coalesce`]). Agreement counts them as here, and with
    /// them every frame up to the newest: what others got from here isn't another for that.
    pub fn holds_back(&mut self, holds: bool) {
        self.holds = holds;
    }

    /// Something came late that counts at `from`, and is in effect: who was where is read again from there on. What came in as of a later frame was
    /// worked out without it, unless its giver had it already, and nothing here can put it in: that is asked for once more, by its hash
    /// (@engine-architect). It takes somebody silent for whom nobody waited, since a place is only given as of a frame before which
    /// nothing could come any more. Whoever gave it is asked first, unless somebody else is known to have it otherwise; and if they doubt it too, because
    /// of the same action, it stays as it is here ([`Self::stays_own`]).
    pub fn changed_from(&mut self, from: Frame) {
        self.read = self.read.min(from);
        self.starts_read = self.starts_read.min(Frame(from.0.saturating_sub(1)));
        drop(self.renewed.take_if(|(_, as_of, _)| from < *as_of));
        self.own_put.iter_mut().filter(|p| from <= p.time.1).for_each(|p| p.late = true);
        let old = |(at, ..): &(Frame, MemberKey, Vec<Lack>)| *at > from;
        if self.came_at.iter().any(old) {
            let (again, right): (Vec<_>, Vec<_>) = std::mem::take(&mut self.came_at).into_iter().partition(old);
            self.came_at = right.into();
            self.counts.again += again.iter().map(|(_, _, cubes)| cubes.len() as u64).sum::<u64>();
            for (_, giver, cubes) in again {
                for c in cubes {
                    self.prefer.entry(c.cell).or_insert(giver);
                    self.may_be_old([c.cell]);
                }
            }
            self.next = None;
        }
    }

    /// The places that began without their real state, for this player to sign: as many as one entry takes.
    pub fn take_starts(&mut self) -> Vec<Start> {
        self.starts = in_boxes(std::mem::take(&mut self.starts));
        let n = self.starts.len().min(pe_world::presence::MOST_STARTS);
        self.starts.drain(..n).collect()
    }

    /// Those of [`Walking::take_starts`] that agreement didn't take, for the next time.
    pub fn sign_later(&mut self, starts: Vec<Start>) {
        self.starts.splice(..0, starts);
    }

    /// The calls that were read since the last time, some of them again.
    pub fn take_called(&mut self) -> Vec<crate::put_back::told::Called> {
        std::mem::take(&mut self.called)
    }

    /// (Regions, step 5) The cells of which it is to be asked what was done there, before this player was: each once.
    pub fn take_before(&mut self) -> Vec<Before> {
        self.counts.before += self.before.iter().map(|b| b.cells.len() as u64).sum::<u64>();
        std::mem::take(&mut self.before)
    }

    /// The places that came since the last call, by who gave them: they are asked first for the files there ([`crate::blobs`]).
    pub fn take_gave(&mut self) -> Vec<(MemberKey, Vec<Lack>)> {
        std::mem::take(&mut self.gave_these)
    }

    /// One tick: answers what is wanted of this machine, takes in what came, and asks for what is lacking.
    pub fn step(&mut self, s: &Step<'_>, replica: &mut dyn Replica, agree: &mut dyn Agreement, cells: &mut Cells) {
        if s.all.reach() == Reach::Everything {
            // Everything comes, or is here.
            cells.only(None);
            self.aim.iter_mut().for_each(|a| (a.ready, a.whole) = (true, true));
            self.lacks = false;
            if self.trail.is_some() {
                let (lets_go, elsewhere) = (self.lets_go.take(), self.elsewhere.take());
                let (aim, may_go, counts) = (self.aim, self.may_go, self.counts);
                *self = Walking { aim, lets_go, may_go, elsewhere, counts, ..Walking::default() };
            }
            return;
        }
        if let Some(e) = &mut self.elsewhere {
            let world = crate::api::snapshot_of(&*replica).filter(|w| !self.may_go && w.holds_all().is_some());
            e.all_is_here(world.map(|w| w.here().coming()));
        }
        // Where something is about to go in as one, nothing waits for anything else.
        let again = |w: &mut dyn Walks| held::Again {
            from: w.again_from().filter(|_| !self.waits),
            round: w.rounds(),
            left: w.steps_left(),
        };
        let again = replica.walks().map(again).unwrap_or_default();
        if self.held.begin(s.now, again, cells.asks_at()) {
            (self.next, self.round) = (None, None);
        }
        self.follow(s, &*replica, &*agree);
        self.give_made(s, &*replica, agree, cells);
        self.look_for_base(s, replica);
        let ends = replica.ends();
        let over = |m: &MemberKey| ends.of(m).last().is_some_and(|g| g.again.is_none());
        self.over = s.linked.iter().copied().filter(over).collect();
        let is_quiet = |m: &MemberKey| agree.last_heard(*m).is_some_and(|at| s.now > at.plus(QUIET));
        self.quiet = s.linked.iter().copied().filter(is_quiet).collect();
        let newest = replica.walks().and_then(|w| w.asks_as_of()).filter(|_| !self.waits);
        if let Some(newest) = newest {
            let is_there = |m: &MemberKey| {
                let away = s.apart.contains(m) || self.over.contains(m) || self.quiet.contains(m);
                s.linked.contains(m) && !away && !self.shunned.contains_key(m)
            };
            let at = (newest, replica.frame());
            let (answers, places) = self.held.let_go_of_old(s.now, at, u64::from(s.hz), &is_there);
            if answers > 0 {
                (self.next, self.round) = (None, None);
                self.said.push(format!(
                    "regions: {answers} answers about {places} places are too old by now, since their frames were being stepped again: asked for anew as of frame {}",
                    newest.0
                ));
            }
        }
        if let Some(at) = s.at {
            self.way.push_back((s.now, at));
            while self.way.len() > 2 && self.way[1].0.plus(WAY) < s.now {
                self.way.pop_front();
            }
        }
        let begun = Instant::now();
        let mut line = std::mem::take(&mut self.line);
        let mut now = Vec::new();
        for e in cells.events() {
            match is_question(&e) {
                true => {
                    if let Some((asker, re)) = wait_in_line(&mut line, e) {
                        cells.is_over(&asker, re);
                    }
                }
                false => now.push(e),
            }
        }
        // Whoever has asked for more since then has given these up.
        line.retain(|e| !matches!(e, CellEvent::Wanted { asker, re, .. } if !cells.is_asked(asker, *re)));
        // What came goes before what others ask for.
        for e in now.into_iter().chain(from_line(&mut line, begun, self.answers_for())) {
            let of_all = |cells: &[(CellAsk, Says)]| cells.iter().any(|(a, _)| a.cell == EVERYTHING);
            match e {
                CellEvent::Came { ref cells, .. } | CellEvent::Hashes { ref cells, .. } if of_all(cells) => {
                    self.of_all.push(e);
                }
                // Whoever waits for the whole domain asks somebody else then.
                CellEvent::Nobody { cell: EVERYTHING, .. } | CellEvent::Refused { .. } => self.of_all.push(e),
                CellEvent::LetGo { asker, waited_s } => {
                    crate::out!(
                        "regions: {} asks for more places than are answered here: their oldest question, of {waited_s:.1} s ago, is let go of (said once)",
                        crate::leave::player(asker)
                    );
                }
                CellEvent::Misfit { from, at, why } => {
                    let who = crate::leave::player(from);
                    crate::out!("regions: the answer of {who} as of frame {} doesn't fit together: {why}", at.0);
                }
                CellEvent::Wanted { asker, re, at, zone, cells: asks, old, far: true, most, .. } => {
                    let merges = old.then_some((at, most));
                    self.give_to_store(s, (asker, re, merges), (&zone, &asks), replica, agree, cells);
                }
                CellEvent::Far { .. } => self.far.push(e),
                CellEvent::Real { .. } => self.real.push(e),
                CellEvent::Wanted { asker, re, at, zone, cells: asks, only_hashes: false, old: false, .. }
                    if s.ended.is_some_and(|last| at <= last) && !asks.iter().any(|a| a.cell == EVERYTHING) =>
                {
                    self.of_own.push((asker, re, at, zone, asks));
                }
                CellEvent::Wanted { asker, re, at, zone, cells: asks, only_hashes, old: true, .. } => {
                    self.give_older(s, (asker, re, at), (&zone, &asks), only_hashes, replica, agree, cells);
                }
                CellEvent::Old { from, only_age, at, zone, cells: got, proof, arrival } => {
                    let rest = proof.as_ref().map_or(Hash::ZERO, |p| p.rest);
                    let came = Came { at, cells: &got, zone: &zone, rest, bytes: &arrival };
                    let signed = Self::signed(s, &from, (at, &zone), &got, proof.as_ref(), agree);
                    if !self.take_guesses(s, from, &came, proof.as_ref(), (&mut *replica, &mut *agree, &mut *cells)) {
                        self.take_older(s, (from, signed, only_age), &came, replica);
                    }
                }
                CellEvent::Wanted { asker, re, at, zone, cells: asks, only_hashes: false, .. }
                    if asks[..] == [CellAsk::ALL] =>
                {
                    self.give_all(s, (asker, re, at), zone, replica, agree, cells);
                }
                CellEvent::Wanted { asker, re, at, zone, cells: asks, guessed, only_hashes, most, .. } => {
                    if !only_hashes {
                        self.note_swaps(&asker, &asks);
                    }
                    let wanted = Wanted {
                        asker,
                        at,
                        cells: &asks,
                        zone: &zone,
                        guessed: &guessed,
                        only_hashes,
                        alone: false,
                        most,
                    };
                    self.give(s, &wanted, re, replica, agree, cells);
                }
                CellEvent::Came { from, at, zone, cells: got, proof, arrival } => {
                    if self.handed.is_of(&from, at, &got) {
                        let rest = proof.as_ref().map_or(Hash::ZERO, |p| p.rest);
                        let came = Came { at, cells: &got, zone: &zone, rest, bytes: &arrival };
                        self.take_handed(s, from, &came, proof.as_ref(), replica, agree);
                        continue;
                    }
                    let (line, changed) = (s.line, BTreeSet::new());
                    let answer = Answer { line, from, at, zone, cells: got, proof, arrival, changed };
                    if let Some(a) = self.held.put(answer, s.now) {
                        if let Some(why) = self.held.at_once(&a, replica.frame(), u64::from(s.hz)) {
                            self.said.push(format!(
                                "regions: an answer about {} places as of frame {} goes in at once, though that is being stepped again: {why}",
                                a.cells.len(),
                                a.at.0
                            ));
                        }
                        self.take_answer(s, &a, replica, agree, cells);
                    }
                    // The next cells don't wait for the next round.
                    self.next = None;
                }
                CellEvent::Hashes { from, at, zone, cells: got, proof, .. } => {
                    if self.hear_apart(s, from, at, &zone, &got, proof.as_ref(), &*replica, agree) {
                        continue;
                    }
                    self.hear_word(s, from, at, &zone, &got, proof.as_ref(), agree, cells);
                }
                CellEvent::Changed { from, cells } => {
                    self.held.changed(&from, &cells);
                    self.hear_changed(&from, cells);
                }
                CellEvent::TooMuch { cell } => {
                    // The cell itself and each of its eight parts, from now on.
                    self.take_apart(cell, s.now);
                    self.next = None;
                }
                CellEvent::Nobody { cell, silent, .. }
                    if self.large_stays(&cell) || self.guess_stays(&cell, silent && self.may_have(s, cells, &cell)) => {
                }
                CellEvent::Nobody { cell, at, silent } if self.waits => {
                    if !silent && self.again.remove(&cell).is_some() {
                        self.mine.insert(cell, at);
                    }
                }
                // Somebody who never answers isn't waited for for good here either: whoever comes there waits for this player.
                CellEvent::Nobody { cell, silent, .. }
                    if self.stays_own(s, cell, silent && self.may_come(s, cells, &cell), replica) => {}
                CellEvent::Nobody { cell, silent, .. }
                    if self.own_guess_stays(&cell, silent && self.may_come(s, cells, &cell)) => {}
                CellEvent::Nobody { cell, at, silent } => {
                    // Nobody has all of it. Somebody may have a part.
                    let alone = self.take_apart(cell, s.now);
                    self.counts.nobody += u64::from(alone);
                    if !s.apart.is_empty() && s.now < self.not_yet_one.entry(cell).or_insert(s.now).plus(NOT_YET_ONE) {
                        // It may be theirs who aren't one with this side yet.
                        self.next = None;
                        continue;
                    }
                    // What somebody who has been silent for long may have counts once they say so.
                    let sure = !(silent && self.may_come(s, cells, &cell)) && s.apart.is_empty();
                    if alone && self.nobody_has_newer(cell, sure) {
                        self.next = None;
                        continue;
                    }
                    let there = self.aim.as_ref().and_then(|a| Place::about_to_be(s, a.at, replica.frame()));
                    let zone = wanted_zone(s, s.all).or_else(|| wanted_zone(s, &there?.all));
                    if s.behind.is_some_and(|has| has(&cell)) {
                        // This player's own is newer than any that is kept elsewhere.
                        if alone && self.had_later(s, &cell, &*replica) {
                            self.later.insert(cell);
                            self.look_for(s, cell, replica.frame(), cells);
                        } else if alone && !silent {
                            self.mine.insert(cell, at);
                        }
                    } else if alone {
                        // Somebody slow has it, as it was when their part ended, or the newest older copy counts.
                        self.look_for(s, cell, replica.frame(), cells);
                    } else if let (Some(e), Some(zone), Some(trail)) = (&mut self.elsewhere, zone, &self.trail) {
                        let (present, steps_before, over) = (replica.frame(), s.steps_before, &self.over);
                        // The cells in it of which others may have a newer copy stay out.
                        e.wanted(&Lost { cell, alone, zone: &zone, trail, step: s, present, steps_before, over });
                    }
                    self.next = None;
                }
            }
        }
        self.line = line;
        if self.waits {
            self.ask_again(s, replica, cells);
        } else if self.is_due(s.now) {
            (self.next, self.round) = (Some(s.now.plus(ROUND)), Some(s.now));
            if let Some(trail) = &self.trail {
                self.before.extend(self.came_in.due(&s.me, s.all.range(&s.me), trail, replica.frame(), s.hz));
            }
            let part = |r: &dyn Replica, from: Option<Frame>| {
                let held = r.parts_held();
                let f = from.map_or(held.last(), |from| held.iter().find(|(f, _)| *f >= from))?.0;
                r.part_at(f).map(|(_, part)| (f, part))
            };
            let fresh: BTreeSet<CellKey> =
                self.old_copies.iter().filter(|(_, old)| old.fresh).map(|(c, _)| *c).collect();
            let came = replica.places().filter(|_| !fresh.is_empty()).map(|p| p.came_into(&fresh)).unwrap_or_default();
            self.look_at_old(s, replica.frame(), &|from| part(&*replica, from), &came);
            self.look(s, replica, cells);
            self.use_older(s, replica);
            self.look_for_handed(s, replica, cells);
            self.look_for_newer(replica);
            let out = replica.walks().map(|w| w.guesses_left_out()).unwrap_or_default();
            if out != self.guesses_out.1 && self.guesses_out.0.is_none_or(|t| s.now >= t.plus(GUESS_SAID)) {
                let was = std::mem::replace(&mut self.guesses_out, (Some(s.now), out)).1;
                self.said.push(format!(
                    "regions: {} places that somebody gave as a guess stay as they are here, since they are right, and {} more didn't come only because they share something with one of those",
                    out.0 - was.0,
                    out.1 - was.1
                ));
            }
            let own = replica.walks().map(|w| w.own_places_count()).unwrap_or_default();
            if !own.is_empty() {
                let all: Vec<String> = own.iter().take(8).map(|c| format!("{} {:?}", c.level, c.c)).collect();
                self.said.push(format!(
                    "regions: {} places were a guess here and nobody else can say how they are, so they count: {}",
                    own.len(),
                    all.join(", ")
                ));
            }
            self.mend(s, replica, agree, cells);
            for (who, changed) in self.gave.due(s.all, (s.now, replica.frame()), s.hz) {
                if s.linked.contains(&who) && !s.apart.contains(&who) {
                    cells.tell_changed(s.line, who, replica.frame(), &changed);
                }
            }
        }
        // What waited goes in only now, after all else that is lacking was looked for: no state from after its frame counts from here on.
        let waited = self.held.take(s.line);
        if !waited.is_empty() {
            let places: usize = waited.iter().map(|a| a.cells.len()).sum();
            self.said.push(format!(
                "regions: {} answers about {places} places came while their frames were being stepped again, and go in together now",
                waited.len()
            ));
        }
        for a in waited {
            if let Some(why) = self.held.why_old(&a) {
                self.said.push(format!(
                    "regions: an answer of {} about {} places as of frame {} goes in though it is {} s old: {why}",
                    crate::leave::player(a.from),
                    a.cells.len(),
                    a.at.0,
                    replica.frame().0.saturating_sub(a.at.0) / u64::from(s.hz).max(1)
                ));
            }
            self.take_answer(s, &a, replica, agree, cells);
            self.hear_changed(&a.from, a.changed.iter().copied().collect());
        }
        cells.only(self.held.only(cells.asks_at()));
        // What is asked for has to go in at its frame when it comes, however far on this machine is by then.
        if let Some(walks) = replica.walks() {
            let on_its_way = cells.under_way().into_values().chain(self.held.frames());
            let asked: BTreeSet<Frame> = on_its_way.chain(self.aim.and_then(|a| a.from)).collect();
            walks.keep_since(asked.into_iter().collect());
        }
        let is_own = |r: &dyn Replica, c: &CellKey, as_of: Frame, came: Frame| {
            let there = s.all.present(&s.me, c).is_some_and(|f| f <= came);
            // Also where the place is a guess: whoever builds where they have just come to has nearly always one.
            let w = there.then(|| crate::api::snapshot_of(r)).flatten().filter(|w| w.holds_cell(c))?;
            match w.edits_in(c, came) {
                _ if w.right_up_to(c) >= as_of => Some(handed::Kept::AsNew),
                0 => None,
                n => Some(handed::Kept::Edited(n)),
            }
        };
        let far = |c: &CellKey| {
            let centre = s.all.range(&s.me).and_then(|r| r.centre(c.level));
            centre.map_or(i128::MAX, |at| (0..3).map(|a| (c.c[a] - at.c[a]).abs()).max().unwrap_or(0))
        };
        let brought = self.handed.bring(replica, s.steps_before, s.now, &is_own, &far);
        let handed::Brought { starts, woke, older, stand, stay, own, line } = brought;
        self.said.extend(line);
        let began = |s: &Start| match s {
            Start::Copy { cell, .. } => *cell,
            Start::Empty { lowest, .. } => *lowest,
        };
        self.handed.went_on(&starts.iter().map(began).collect::<Vec<_>>(), true, s.now);
        self.handed.went_on(stand.iter().map(|(c, ..)| c), false, s.now);
        self.said.append(&mut self.handed.say_waited(s.now));
        if let Some((places, (things, deleted), first, right)) = older {
            self.said.push(format!(
                "regions: {places} places went on from an older copy with {things} things in them, {deleted} of which were deleted since; the first of level {} at {:?}, right up to {}",
                first.level, first.c, right.0
            ));
        }
        self.own_goes_on(s, &own, replica);
        for (w, kept) in own {
            let why = match kept {
                handed::Kept::AsNew => "is no newer".to_string(),
                handed::Kept::Edited(n) => format!("is newer, but {n} edits there would be lost"),
            };
            self.said.push(format!(
                "regions: a place of level {} at {:?} stays as this player has worked it out since they came at {}: {}'s state of {}, right up to {}, came too late for that and {why}",
                w.cell.level,
                w.cell.c,
                w.came.unwrap_or_default().0,
                crate::leave::player(w.copy.0),
                w.copy.1.0,
                w.as_of.0
            ));
            self.has_come(&CellAsk { cell: w.cell, within: false, have: None });
        }
        woke.iter().take(8).for_each(|w| self.say_how_it_woke(s, w, &*replica));
        let stand = stand.into_iter().map(|(c, hash, at)| (c, Some((at, Some(hash))), None));
        self.stand_in(stand.collect(), &mut *replica);
        let stay: Vec<CellKey> = stay.into_iter().filter(|c| self.old_copies.contains_key(c)).collect();
        if !stay.is_empty() {
            let at = replica.walks().and_then(|w| w.asks_as_of());
            self.stay_old(&stay, at.unwrap_or(replica.frame()));
        }
        self.counts.handed += starts.len() as u64;
        self.began(&starts);
        self.starts.extend(starts);
        if let Some(upto) = agree.stating().filter(|t| t.sends_parts() && !self.holds).and_then(|t| t.complete()) {
            self.gave.complete(upto);
        }
        if let Some(e) = &mut self.elsewhere {
            e.step(s, self.trail.as_ref().map(|t| (t, &self.over)), replica);
            self.said.append(&mut e.take_lines());
            let (starts, came, stood) = (e.starts(), e.came(), e.stood());
            // The file may have been told since that nothing changed there up to later.
            let (present, trail) = (replica.frame(), &self.trail);
            let told = |c: &CellKey| trail.as_ref().and_then(|t| e.as_of(c, t)).unwrap_or_default();
            let from = |w: &Stood| Frame(w.step.saturating_sub(s.steps_before)).max(told(&w.cell)).min(present);
            let stand: Vec<_> = stood.iter().map(|w| (w.cell, Some((from(w), Some(w.hash))), Some(w.step))).collect();
            self.handed.went_on(&starts.iter().map(began).collect::<Vec<_>>(), true, s.now);
            self.handed.went_on(stood.iter().map(|w| &w.cell), false, s.now);
            self.came_from_file(&came, &stood);
            self.began(&starts);
            self.starts.extend(starts);
            self.handed.begun(&stood.iter().map(|w| w.cell).collect::<Vec<_>>());
            self.stand_in(stand, &mut *replica);
        }
    }

    /// One tick while the player is in another world ([`crate::their_world`]): only who was where is kept.
    pub fn stay(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &dyn Agreement) {
        if s.all.reach() != Reach::Everything && self.is_due(s.now) {
            self.keep_trail(s, replica, agree);
            self.read_trail(s, replica, agree);
            (self.next, self.round) = (Some(s.now.plus(ROUND)), Some(s.now));
        }
    }

    /// Whether it is time for another round: after [`ROUND`], or sooner if something is new and what is near the player may be lacking. Whoever walks among others hears something new in
    /// nearly every tick, and a round goes over all places around them.
    fn is_due(&self, now: HostTime) -> bool {
        let is_new = self.next.is_none_or(|n| now >= n);
        is_new && (self.lacks_near || self.round.is_none_or(|last| now >= last.plus(ROUND)))
    }

    /// How long a tick may answer what others ask. However long it takes in a session on scripted time: what comes of that mustn't depend on how fast a machine is.
    fn answers_for(&self) -> Option<Duration> {
        #[cfg(test)]
        return self.limit;
        #[cfg(not(test))]
        Some(ANSWERS_FOR)
    }

    /// How many of these places one answer goes into.
    fn at_once(&self, places: usize) -> usize {
        let Some(most) = self.answers_for().filter(|_| !self.a_place_takes.is_zero()) else { return places };
        let fit = most.as_nanos() / self.a_place_takes.as_nanos();
        places.min(usize::try_from(fit).unwrap_or(usize::MAX).max(LEAST_AT_ONCE))
    }

    /// Keeps the trail: who signed what, and who is gone.
    fn follow(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &dyn Agreement) {
        self.keep_trail(s, replica, agree);
        // Whatever may still come late is looked at with each round; what was read before counts once.
        if !self.is_due(s.now) {
            return;
        }
        self.read_trail(s, replica, agree);
    }

    fn keep_trail(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &dyn Agreement) {
        let present = replica.frame();
        let trail = match &mut self.trail {
            Some(t) => t,
            none => {
                self.reach = s.all.reach();
                self.read = agree.horizon().unwrap_or(present).min(present);
                none.insert(Trail::new(s.hz, present, s.all.clone()))
            }
        };
        if s.all.reach() != self.reach {
            self.reach = s.all.reach();
            let members = s.all.ranges().map(|(m, _)| *m).collect();
            trail.add(present, 0, Event::Reach { reach: self.reach, members });
        }
        let are: BTreeSet<MemberKey> = s.all.ranges().map(|(m, _)| *m).collect();
        for who in self.were.difference(&are).filter(|w| !s.all.known(w)) {
            trail.add(present, 0, Event::Left { who: *who });
        }
        self.were = are;
    }

    fn read_trail(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &dyn Agreement) {
        let present = replica.frame();
        let Some(trail) = &mut self.trail else { return };
        // Whose time has ended, and with which frame, becomes known later, and may be put right after that.
        for (who, gap) in replica.ends().iter() {
            if let Some(from) = trail.end(who, &gap) {
                trail.undoes(&who, from, present);
            }
        }
        let from = read_from(&mut self.read, agree.horizon(), present, s.hz).0;
        // All at once: whoever hears of somebody's last seconds late has every one of those entries before many others.
        let mut new = Vec::new();
        for f in (from..=present.0).map(Frame) {
            let all = agree.entries_at(f).unwrap_or_default();
            self.called.extend(crate::put_back::told::Called::of(f, all));
            new.extend(all_signed(f, all));
        }
        trail.add_all(new);
    }

    fn velocity(&self) -> Offset {
        let (Some((t0, p0)), Some((t1, p1))) = (self.way.front(), self.way.back()) else { return Offset([0.0; 3]) };
        let took = t1.secs_since(*t0);
        let far = (*p1 - *p0).0;
        // Whoever jumps isn't on their way.
        let goes = took > 0.05 && far.iter().all(|x| x.abs() < 1.0e4 * took);
        Offset(if goes { far.map(|x| x / took) } else { [0.0; 3] })
    }

    /// Whom to ask for a cell, the best first: whoever is there, then who was there or next door, then anybody, who may have it from
    /// before; and whoever is quiet just now after all of these. But for the one who is known to have it otherwise: anybody else might say that this
    /// player's old copy is right.
    fn whom(&self, s: &Step<'_>, cell: &CellKey, w: Whom) -> Vec<MemberKey> {
        let may = |m: &MemberKey| {
            s.linked.contains(m) && !s.apart.contains(m) && !self.over.contains(m) && !self.shunned.contains_key(m)
        };
        // Anybody else may have an older copy, and take that for certain.
        if let Some(g) = self.guesses.get(cell).filter(|g| g.waits) {
            return g.had.iter().copied().filter(may).collect();
        }
        let best = self.prefer.get(cell).copied();
        let mut whom: Vec<MemberKey> = Vec::new();
        for m in best.into_iter().chain(w.state).chain(w.told).chain(s.linked.iter().copied()).filter(may) {
            if !whom.contains(&m) {
                whom.push(m);
            }
        }
        whom.sort_by_key(|m| Some(*m) != best && self.quiet.contains(m));
        whom
    }

    /// The cells that may be somebody else's by now are asked for, and nothing else.
    fn ask_again(&mut self, s: &Step<'_>, replica: &mut dyn Replica, cells: &mut Cells) {
        let present = replica.frame();
        let Some(frame) = replica.walks().and_then(|w| w.asks_as_of()) else { return };
        let (Some(zone), Some(trail)) = (wanted_zone(s, s.all), &self.trail) else { return };
        let want = |cell: &CellKey| {
            let state = trail.last_others(&s.me, cell, present.next()).into_iter().map(|(m, _)| m).collect();
            let ask = CellAsk { cell: *cell, within: false, have: None };
            Want { ask, whom: self.whom(s, cell, Whom { state, told: Vec::new() }) }
        };
        let wants = self.again.keys().map(want).collect();
        cells.want(frame, zone, wants, Vec::new(), s.now);
    }

    /// What is lacking is asked for, and what isn't kept goes.
    fn look(&mut self, s: &Step<'_>, replica: &mut dyn Replica, cells: &mut Cells) {
        self.apart.retain(|_, until| s.now < *until);
        self.shunned.retain(|_, until| s.now < *until);
        self.words.retain(|w| s.now < w.until);
        let present = replica.frame();
        // As long as whoever gave it remembers that.
        self.came_at.retain(|(at, ..)| at.0 + crate::gave::KEPT * u64::from(s.hz) > present.0);
        self.ask_unlike(s.now);
        self.no_longer_mine(&s.me, present);
        if !self.large_open.is_empty() {
            let open = replica.walks().map(|w| w.large_guesses()).unwrap_or_default();
            self.doubt_large(&open, s.now);
        }
        let open = replica.walks().map(|w| w.guessed_places()).unwrap_or_default();
        self.follow_guesses(s, &open, replica.frame(), cells);
        let counts = self.doubt_guesses(s, &open);
        let ended = replica.walks().map(|w| w.places_count(&counts)).unwrap_or_default();
        if !ended.is_empty() {
            let all: Vec<String> = ended.iter().take(8).map(|c| format!("{} {:?}", c.level, c.c)).collect();
            self.said.push(format!(
                "regions: {} places were a guess for everybody who is there, and this player has been there longest, so they count as they are here: {}",
                ended.len(),
                all.join(", ")
            ));
        }
        let own = s.at.map(|at| Place { at, velocity: self.velocity(), all: s.all.clone(), fresh: 0 });
        let aim = self.aim.as_ref().and_then(|a| Place::about_to_be(s, a.at, present));
        let Some(trail) = &self.trail else { return };
        // What may go is asked of nobody where nothing ever goes, and a look costs what has changed since the last save.
        if let Some(e) = self.elsewhere.as_mut().filter(|_| self.may_go) {
            e.look(&*replica);
        }
        let world =
            self.old_copies.values().any(|o| o.beside.is_some()).then(|| crate::api::snapshot_of(&*replica)).flatten();
        // By the present world: what has just flown into one, or out of it, is in no stated part yet.
        let nobody = |c: &CellKey| s.all.in_cell(c).next().is_none();
        let stand_ins = StandIns::in_world(&self.old_copies, nobody, world.as_deref());
        let Some(walks) = replica.walks() else { return };
        let (far, alone) = (walks.looked_out(), walks.alone());
        let links = walks.link_counts();
        if links != self.links {
            self.said.push(format!(
                "regions: linked to {} places with {} things for scripts, {} left out; not found: {} that nobody knew of, {} that came too late",
                links.cells, links.things, links.left_out, links.nowhere, links.late
            ));
            self.links = links;
        }
        let (me, takes, newest) = (s.me, cells.takes(), walks.asks_as_of());
        let from = self.aim.as_mut().and_then(|a| a.as_of(newest, present, s.hz, |f| walks.goes_in_at(f)));
        let as_of = newest.unwrap_or(present);
        let (apart, doubt) = (&self.apart, &Doubts::of(&self.doubt).with_alone(&self.alone_in_doubt));
        let by = By { me, takes, present, as_of, trail, far: &far, alone: &alone, apart, doubt, own: None };
        let there = By { as_of: from.unwrap_or(present), own: Some((&self.mine, &self.later)), ..by };
        let (own, aim) = (own.as_ref().and_then(|p| p.now(&by)), aim.as_ref().and_then(|p| p.now(&there)));
        // As soon as the domain has a range, not only once something may go: all of it is right as of this frame, and what others do elsewhere
        // from here on isn't told to this player.
        if walks.is_whole() {
            walks.become_part();
        }
        if own.is_some() && (self.lets_go.is_some() || self.elsewhere.is_some() || !self.unstored.is_empty()) {
            let both = || own.iter().chain(&aim);
            let zone = |n: &Now<'_>| Zone { cells: n.zone.cells + KEPT - WANTED, centres: n.zone.centres.clone() };
            let kept: Vec<Zone> = both().map(zone).collect();
            let stored = |c: &CellKey| self.unstored.iter().any(|not| !not.iter().any(|x| lies_in(x, c)));
            let may_go = |c: &CellKey| {
                stand_ins.may_go(c).unwrap_or_else(|| {
                    self.lets_go.as_ref().is_some_and(|f| f(c))
                        || stored(c)
                        || self.elsewhere.as_ref().is_some_and(|e| e.may_go(c, s, trail))
                })
            };
            let keeps = |c: &CellKey| both().any(|n| n.loading.keeps(c)) || !may_go(c);
            let meets = |c: &CellKey| {
                kept.iter().any(|z| z.meets(c))
                    || keeps(c)
                    || stand_ins.are_in(c)
                    || alone.iter().any(|(a, _)| a == c || lies_in(a, c))
            };
            let went = if self.may_go { walks.drop_unkept(&keeps, &meets, GO_AT_ONCE) } else { Vec::new() };
            if !went.is_empty() {
                let is_in = |c: &CellKey| went.iter().any(|(w, within)| w == c || *within && lies_in(c, w));
                self.old_copies.retain(|c, _| !is_in(c));
            }
            self.counts.let_go += went.len() as u64;
            let real = stand_ins.real(&went);
            if let Some(e) = self.elsewhere.as_mut().filter(|_| !real.is_empty()) {
                e.went(&real);
            }
        }
        if newest.or(from).is_none() {
            return;
        }
        // A copy from before the cell came into the ring, which nobody else has had there since, is as right as if somebody had
        // said so. Whoever goes by the state alone sees only the frame it is from.
        if let (Some(frame), Some(n)) = (newest, &own)
            && let Some(range) = s.all.range(&s.me).filter(|r| r.signed_at() <= frame)
            && self.renewed.as_ref().is_none_or(|(at, f, all)| *at != n.zone.centres || !all && frame > *f)
        {
            let untold = trail.untold(&s.me, s.all, frame);
            let right = |c: &CellKey, since: Frame, within: bool| {
                if within {
                    return !doubt.are_in(c) && !untold.is_old_in(c, since);
                }
                !doubt.has(c) && !trail.is_old(c, &s.me, s.all, (since, frame))
            };
            let (moved, all) = walks.renew(frame, &n.zone, &Newly::Ring(range), &right);
            self.counts.renewed += moved as u64;
            // With a guess left out it is looked again, once for each frame that is stated.
            self.renewed = Some((n.zone.centres.clone(), frame, all));
        }
        let near = |n: &Now<'_>, lacks: &[CellAsk]| lacks.iter().any(|c| n.loading.is_near(&c.cell));
        let looks = |n: &Now<'_>| lacks(n, |sees| walks.lacks(sees, MOST));
        let own = own.filter(|_| newest.is_some()).map(|n| (looks(&n), n));
        if newest.is_some() {
            self.lacks = own.as_ref().is_some_and(|(lacks, _)| !lacks.is_empty());
        }
        self.lacks_near = own.as_ref().is_some_and(|(lacks, n)| near(n, lacks));
        let theirs = aim.filter(|_| from.is_some()).map(|n| (looks(&n), n));
        for (_, n) in own.iter().chain(&theirs) {
            if n.looked.no_end.get() {
                self.no_end += 1;
                if self.no_end_said.is_none_or(|at| s.now >= at.plus(LOOKS_AGAIN)) {
                    self.no_end_said = Some(s.now);
                    self.said.push(format!(
                        "regions: a look around this player, who is everywhere, ended at the smallest cells around them, {} times so far: a cube may have something old in it with no cell in it that is",
                        self.no_end
                    ));
                }
            }
            if let Some(c) = n.looked.too_many.get() {
                self.too_many += 1;
                if self.too_many_said.is_none_or(|at| s.now >= at.plus(LOOKS_AGAIN)) {
                    self.too_many_said = Some(s.now);
                    self.said.push(format!(
                        "regions: a look around this player went into too many cubes, {} times so far, and asks for the rest whole, from {c:?} on",
                        self.too_many
                    ));
                }
            }
        }
        self.lacks_near |= theirs.as_ref().is_some_and(|(lacks, n)| near(n, lacks));
        // However much is still lacking further off.
        let ready = theirs.as_ref().is_some_and(|(lacks, n)| !near(n, lacks));
        let whole = theirs.as_ref().is_some_and(|(lacks, _)| lacks.is_empty());
        self.aim.iter_mut().for_each(|a| (a.ready, a.whole) = (ready, whole));
        // What this player stands on goes before the place they are about to be in, and that one before all else.
        let there = theirs.filter(|(lacks, _)| !lacks.is_empty());
        let wait = there.is_none();
        let own = own.filter(|(lacks, n)| wait || near(n, lacks)).zip(newest);
        self.held.as_of_one_frame(own.is_none());
        let Some(((mut lacks, sees), frame)) = own.or(there.zip(from)) else { return };
        let large: Vec<CellKey> = large_in(&self.doubt).collect();
        // Of a player with a range nothing out there is wanted.
        let is_everywhere = s.all.range(&s.me).is_some_and(Range::is_everywhere);
        let far = if is_everywhere { far_in(&self.doubt, &sees.zone) } else { Vec::new() };
        lacks.extend(large.iter().chain(&far).map(|&cell| CellAsk { cell, within: false, have: None }));
        let mut asks = walks.with_own(frame, &sees.zone, lacks);
        asks.retain(|a| !self.held.has(a));
        let guesses = walks.guesses(frame, &sees.zone, &asks);
        let world = crate::api::snapshot_of(&*replica);
        let is_here = |c: &CellKey| world.as_ref().is_some_and(|w| w.holds_cell(c));
        self.held.look(&asks, &|c| sees.loading.is_near(c), &is_here);
        let mut by_cube: BTreeMap<CellKey, CellAsk> = asks.into_iter().map(|a| (a.cell, a)).collect();
        // Large ones and near ones first.
        let first = sees.loading.first(by_cube.keys().map(|&cube| Lacking { cube, moves: false }).collect::<Vec<_>>());
        let want = |ask: CellAsk| Want { ask, whom: self.whom(s, &ask.cell, sees.loading.whom(&ask.cell)) };
        let first = large.iter().copied().chain(first.into_iter().map(|l| l.cube));
        let wants: Vec<Want> = first.filter_map(|c| by_cube.remove(&c)).map(want).collect();
        cells.want(frame, sees.zone.clone(), wants, guesses, s.now);
        self.large_asked(&large, s.now);
    }

    fn give(
        &mut self,
        s: &Step<'_>,
        all: &Wanted<'_>,
        re: u32,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        #[cfg(test)]
        if self.mute {
            return;
        }
        // Whoever only compares hashes has the place.
        if !all.only_hashes {
            self.is_asked(s, all.asker, all.cells, &|m, c| cells.said_not_yet(m, c), &mut |w, cell, within| {
                w.has_whole(s, (cell, within), &mut *replica)
            });
        }
        let begun = Instant::now();
        // Whoever comes to a place needs a floor at once. But as long as this is the world of before somebody's return, it isn't right: they get it as a guess, and never hear that theirs is the
        // same. Otherwise what was done there during the time apart would be gone for all, for whoever has their return in already gives this on as the newest (case 44).
        let as_guess =
            !all.only_hashes && self.has_the_world_of_before(s) && !all.cells.iter().any(|a| a.cell == EVERYTHING);
        #[cfg(test)]
        let as_guess = as_guess && self.gives_the_old.as_ref() != Some(all.zone);
        // The first of them are what matters most to whoever asks. What there is no time for has no room, and is asked for again at once.
        let n = if all.only_hashes { all.cells.len() } else { self.at_once(all.cells.len()) };
        let waits: Vec<bool> = all.cells[..n].iter().map(|a| as_guess && self.keeps_theirs(s, &all.asker, a)).collect();
        let whole_ones: Vec<CellAsk> = match as_guess {
            true => {
                let left = all.cells[..n].iter().zip(&waits).filter(|(_, waits)| !**waits);
                left.map(|(a, _)| CellAsk { have: None, ..*a }).collect()
            }
            false => Vec::new(),
        };
        let wanted = &Wanted { cells: if as_guess { &whole_ones } else { &all.cells[..n] }, ..*all };
        let present = replica.frame();
        let trail = self.trail.as_ref();
        let Some(walks) = replica.walks() else { return };
        let whole = walks.is_whole();
        let gone = walks.gone_from(wanted.at);
        // Whoever has everything has worked out everything; and nobody has an old copy that is the newest there is any newer.
        // That one counts as such only for whoever is there, and then everybody is told: anybody else asks for older copies, and knows what
        // they have.
        // As a guess it may also be old because the asker is there by now, if they have nothing there themselves: they need a floor.
        let lacked = |a: &&CellAsk| as_guess && a.have.is_none();
        let singles: BTreeSet<CellKey> =
            all.cells.iter().filter(lacked).filter(|a| !a.within).map(|a| a.cell).collect();
        let cubes: Vec<CellKey> = all.cells.iter().filter(lacked).filter(|a| a.within).map(|a| a.cell).collect();
        let nothing = |c: &CellKey| singles.contains(c) || cubes.iter().any(|cube| lies_in(c, cube));
        let sure = |c: &CellKey, since: Frame| match self.old_copies.contains_key(c) {
            true => whole || s.all.present(&wanted.asker, c).is_some(),
            false => {
                let time = (since, wanted.at);
                let is_right = || {
                    let but_for_them = |t: &Trail| !t.is_old_but_for(c, &[s.me, wanted.asker], s.all, time);
                    trail.is_some_and(|t| !t.is_old(c, &s.me, s.all, time) || nothing(c) && but_for_them(t))
                };
                whole || !self.doubt.contains(c) && !gone.contains(c) && is_right()
            }
        };
        let mut gave = walks.give(wanted, &sure);
        if matches!((wanted.cells, &gave.says[..]), ([a], [Says::NotWhole]) if a.cell == EVERYTHING) {
            let why = walks.why_not_common(wanted.at).unwrap_or_else(|| "it has no such state".into());
            if self.not_common.as_ref() != Some(&why) {
                crate::out!(
                    "regions: {} can't be told what every part has: not sure here of {why}",
                    crate::leave::player(wanted.asker)
                );
                self.not_common = Some(why);
            }
        }
        // Of two who came near a place at once, or one after the other left it, neither can give it. But what the asker did themselves they know
        // best: with that left out it may be right here, and if theirs is the same it is too.
        let but_for_them = |c: &CellKey, since: Frame| {
            let time = (since, wanted.at);
            let fits = || trail.is_some_and(|t| !t.is_old_but_for(c, &[s.me, wanted.asker], s.all, time));
            !self.doubt.contains(c) && !self.old_copies.contains_key(c) && !gone.contains(c) && fits()
        };
        for (ask, says) in wanted.cells.iter().zip(&mut gave.says).filter(|(_, says)| **says == Says::NotWhole) {
            if walks.is_same(wanted.at, wanted.zone, ask, &but_for_them) {
                *says = Says::Same;
            }
        }
        // Whoever has all of it and is only in doubt has it in a moment: they get it, or theirs stays ([`Self::stays_own`]). Nobody is to take that for a
        // place that nobody has. But of two in doubt one has to stay with theirs, or both would wait for good: whoever has had it longer. If something
        // was done there before the other one came, they alone have it.
        if !self.doubt.is_empty() {
            let had = |who: &MemberKey, c: &CellKey| has_since(s.all, who, c);
            let sure = |c: &CellKey, since: Frame| {
                !self.old_copies.contains_key(c)
                    && !gone.contains(c)
                    && trail.is_some_and(|t| !t.is_old(c, &s.me, s.all, (since, wanted.at)))
            };
            for (ask, says) in wanted.cells.iter().zip(&mut gave.says).filter(|(_, says)| **says == Says::NotWhole) {
                let waits = waits_for(had(&wanted.asker, &ask.cell), had(&s.me, &ask.cell));
                if waits && is_whole(walks, (wanted.at, wanted.zone), (ask.cell, ask.within), &sure) {
                    *says = Says::NotYet;
                }
            }
        }
        let given = |c: &&CellKey| {
            let is = |(a, says): (&CellAsk, &Says)| {
                matches!(says, Says::Here(_)) && (a.cell == **c || a.within && lies_in(c, &a.cell))
            };
            s.all.present(&wanted.asker, c).is_some() && wanted.cells.iter().zip(&gave.says).any(is)
        };
        let begin: Vec<CellKey> = self.old_copies.keys().filter(given).copied().collect();
        if let Some(has) = s.behind {
            // Whoever wants something that is on its way over with this player waits for it.
            wait_for_places(wanted.cells, &mut gave.says, has);
        }
        if self.waits {
            // The same once it is about to go in.
            wait_for_places(wanted.cells, &mut gave.says, &|_| true);
        }
        if let (false, Some(e), Some(trail)) = (whole || self.waits, &mut self.elsewhere, trail) {
            // What nobody else has either comes from there, for a player who is present in it already.
            for (ask, says) in wanted.cells.iter().zip(&mut gave.says).filter(|(_, says)| **says == Says::NotWhole) {
                let there = s.all.present(&wanted.asker, &ask.cell).is_some();
                let lost = Lost {
                    cell: ask.cell,
                    alone: !ask.within,
                    zone: wanted.zone,
                    trail,
                    step: s,
                    present,
                    steps_before: s.steps_before,
                    over: &self.over,
                };
                // Whoever asks looks for the newest copy, and says so if it is that one ([`Walking::give_older`]).
                let newest = || self.brings.contains_key(&ask.cell) || !lost.others_had_later(&ask.cell, &wanted.asker);
                if there && !lost.others_have(&ask.cell, &wanted.asker) && newest() && e.wanted_by(wanted.asker, &lost)
                {
                    *says = Says::NotYet;
                }
            }
        }
        if as_guess {
            for (ask, says) in wanted.cells.iter().zip(&mut gave.says) {
                if let Says::Here(hash) = *says {
                    *says = Says::Guess(hash);
                    self.gave_guesses.entry(all.asker).or_default().add(ask);
                }
            }
        }
        if waits.contains(&true) {
            let mut said = std::mem::take(&mut gave.says).into_iter();
            gave.says =
                waits.iter().map(|w| if *w { Says::NotYet } else { said.next().unwrap_or(Says::NotYet) }).collect();
        }
        self.begin_old(&begin, s.steps_before);
        // For a few places what an answer takes by itself would count as theirs.
        if n >= LEAST_AT_ONCE {
            self.a_place_takes = (self.a_place_takes + begun.elapsed() / u32::try_from(n).unwrap_or(u32::MAX)) / 2;
        }
        gave.says.resize(all.cells.len(), Says::NoRoom);
        let there = self.hand(s, all, re, gave, replica, agree, cells);
        if !wanted.only_hashes && agree.stating().is_some_and(|t| t.sends_parts()) {
            self.gave.asked(&wanted.asker, wanted.cells);
            // What every part has everybody is sent.
            self.gave.add(wanted.asker, there.0, there.1.into_iter().filter(|c| c.cell != EVERYTHING).collect());
        }
    }

    /// `asker` starts with the whole domain as this machine has it. What may be old here is looked up now, and the rest is made beside the game: it goes out with a later
    /// step. Somebody who asks once more gets only the newer one.
    fn give_all(
        &mut self,
        s: &Step<'_>,
        (asker, re, at): (MemberKey, u32, Frame),
        zone: Zone,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        #[cfg(test)]
        if self.mute {
            return;
        }
        let asks = [CellAsk::ALL];
        let wanted =
            Wanted { asker, at, cells: &asks, zone: &zone, guessed: &[], only_hashes: false, alone: true, most: 0 };
        // Only of whoever is heard again: of somebody who is away nothing later is in it either, and of an old game nobody has more.
        let returns = |h: &pe_seams::holding::HeldBack| {
            matches!(h.again, Some(Some(_))) && h.count > 0 && h.first.is_some_and(|f| f < at)
        };
        let lacks = agree.holds_back().is_some_and(|h| h.held_back().iter().any(returns));
        let making = self.begin_all(s, &wanted, lacks, replica).map(|(make, _)| make);
        if making.is_ok() && !self.gave_all.contains(&at) {
            // That very state is kept to compare with ([`Self::gave_all`]).
            self.gave_all.push_back(at);
            self.gave_all.drain(..self.gave_all.len().saturating_sub(16));
        }
        let gave = match making {
            Err(no) => no,
            // On scripted time nobody waits for a thread.
            Ok(make) if cfg!(test) => make(),
            Ok(make) => {
                let (tx, made) = std::sync::mpsc::channel();
                let run = move || drop(tx.send(make()));
                self.making.retain(|m| {
                    let stays = m.asker != asker;
                    if !stays {
                        cells.is_over(&asker, m.re);
                    }
                    stays
                });
                match std::thread::Builder::new().name("all-of-it".into()).spawn(run) {
                    Ok(_) => return self.making.push(MakesAll { asker, re, at, zone, made }),
                    Err(e) => {
                        crate::err!("regions: the whole domain can't be put together: {e}");
                        Gives { at, ..Gives::none(1, Says::NotWhole) }
                    }
                }
            }
        };
        self.hand_all(s, &wanted, re, gave, &*replica, agree, cells);
    }

    /// The whole domain as this machine has it as of that frame, for whoever starts from it ([`Walks::give_all`]). What may be old here is looked up now, and the rest is made on whatever thread. With it all
    /// that it names as old.
    fn begin_all(
        &self,
        s: &Step<'_>,
        wanted: &Wanted<'_>,
        lacks: bool,
        replica: &mut dyn Replica,
    ) -> Result<(Making, Vec<Named>), Gives> {
        let at = wanted.at;
        // Something else is about to go in here.
        let later = s.behind.is_some() || self.waits;
        let state = replica.part_at(at).filter(|_| !later);
        let news = state.map(|(_, state)| self.lately.changed(&*state)).unwrap_or_default();
        match (&self.trail, replica.walks()) {
            (Some(trail), Some(walks)) if !later => {
                let whole = walks.is_whole();
                let (doubt, untold) = (Doubts::of(&self.doubt), trail.untold(&s.me, s.all, at));
                let copies: BTreeSet<CellKey> = self.old_copies.keys().copied().collect();
                let copies = Doubts::of(&copies);
                let all = std::cell::RefCell::new(Vec::new());
                let cell = |c: &CellKey, since: Frame| {
                    !whole && (copies.has(c) || doubt.has(c) || trail.is_old(c, &s.me, s.all, (since, at)))
                };
                let cube = |c: &CellKey, since: Frame| {
                    !whole && (copies.are_in(c) || doubt.are_in(c) || untold.is_old_in(c, since))
                };
                let floors = s.all.ranges().filter_map(|(_, r)| Some(r.centres()?.floor()));
                let named = self.doubt.iter().chain(self.old_copies.keys()).map(|c| c.level);
                let floor = floors.chain(named).min().unwrap_or(ORDINARY);
                let cut = |named: usize, word: Frame| {
                    let who = crate::leave::player(wanted.asker);
                    crate::err!(
                        "regions: much of the domain may be old for {who}, so {named} places are named, most of them large; the oldest word still owed is as of frame {}",
                        word.0
                    );
                };
                let named = |c: CellKey, within: bool, upto: Frame, guess: bool| {
                    all.borrow_mut().push((c, within, upto, guess))
                };
                let old =
                    MayBeOld { cell: &cell, cube: &cube, before: trail.old_before(), floor, cut: &cut, named: &named };
                let began = std::time::Instant::now();
                let making = walks.give_all(wanted, old, (s.me, at), news, lacks);
                let (who, took) = (crate::leave::player(wanted.asker), began.elapsed().as_secs_f64() * 1e3);
                crate::out!("regions: what may be old for {who} was looked up in {took:.1} ms");
                making.map(|make| (make, all.take()))
            }
            _ => Err(Gives { at, ..Gives::none(1, Says::NotYet) }),
        }
    }

    /// A state of the whole domain from before that frame is wanted, the newest there is; `None`: not any more.
    pub fn wants_base(&mut self, before: Option<Frame>) {
        self.base_before = before;
        if before.is_none() {
            self.base = None;
        }
    }

    pub fn take_base(&mut self) -> Option<pe_seams::returning::Common> {
        self.base.take()
    }

    fn look_for_base(&mut self, s: &Step<'_>, replica: &mut dyn Replica) {
        let Some(before) = self.base_before.take() else { return };
        // Nothing of what is given goes by it.
        let Some(centres) = pe_seams::presence::Centres::of(Pos::ORIGIN, ORDINARY) else { return };
        let zone = Zone { centres, cells: 0 };
        let (asks, frames) = ([CellAsk::ALL], replica.parts_held());
        for (at, _) in frames.into_iter().rev().filter(|(f, _)| *f <= before) {
            let wanted = Wanted {
                asker: s.me,
                at,
                cells: &asks,
                zone: &zone,
                guessed: &[],
                only_hashes: false,
                alone: true,
                most: 0,
            };
            // It is from before the first of all who are apart, so nothing that is held back belongs before it ([`pe_seams::GoesOn::lacks`]).
            let Ok((making, named)) = self.begin_all(s, &wanted, false, replica) else { continue };
            let Some(world) = replica.walks().and_then(|w| w.snapshot_at(at)) else { continue };
            let Some(trail) = &self.trail else { return };
            let (old, old_from) = old_in(&named, trail, &s.me, at);
            // Made once, by whoever needs it first.
            let made = std::sync::Mutex::new((Some(making), None::<Arc<Vec<u8>>>));
            let pack = move || {
                let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(make) = made.0.take() {
                    made.1 = base_bytes(make()).map(Arc::new);
                }
                made.1.as_ref().map(|b| b.to_vec())
            };
            self.base =
                Some(pe_seams::returning::Common { at, old: old.into(), old_from, pack: Arc::new(pack), world });
            return;
        }
    }

    #[expect(clippy::too_many_arguments, reason = "an answer, and all it takes")]
    fn hand_all(
        &mut self,
        s: &Step<'_>,
        wanted: &Wanted<'_>,
        re: u32,
        gave: Gives,
        replica: &dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        let (bytes, says) = (gave.bytes.len(), gave.says.first().copied());
        crate::out!(
            "regions: the whole domain for {}, as of frame {}: {bytes} bytes, {}",
            crate::leave::player(wanted.asker),
            gave.at.0,
            if matches!(says, Some(Says::Here(_))) { "given".to_string() } else { format!("not given: {says:?}") }
        );
        self.hand(s, wanted, re, gave, replica, agree, cells);
        if agree.stating().is_some_and(|t| t.sends_parts()) {
            self.gave.asked(&wanted.asker, wanted.cells);
        }
    }

    /// What was put together meanwhile goes out ([`Self::give_all`]).
    fn give_made(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &mut dyn Agreement, cells: &mut Cells) {
        for m in std::mem::take(&mut self.making) {
            let gave = match m.made.try_recv() {
                Ok(gave) => gave,
                Err(TryRecvError::Empty) => {
                    self.making.push(m);
                    continue;
                }
                // It panicked.
                Err(TryRecvError::Disconnected) => Gives { at: m.at, ..Gives::none(1, Says::NotWhole) },
            };
            let asks = [CellAsk::ALL];
            let (asker, at, zone) = (m.asker, m.at, &m.zone);
            let wanted =
                Wanted { asker, at, cells: &asks, zone, guessed: &[], only_hashes: false, alone: true, most: 0 };
            self.hand_all(s, &wanted, m.re, gave, replica, agree, cells);
        }
    }

    /// This player is about to leave: nobody can get their places from them later.
    pub fn is_leaving(&mut self, leaves: bool) {
        self.leaves = leaves;
    }

    /// Whether what is here is still the world of before somebody's return. Not as long as whoever was cut off is simply away: then everybody on this side has the same world, and nobody would be given
    /// anything until they are back, or for good (@chunks-reviewer).
    ///
    /// Also from when everybody's actions are in here until the world with them is the one that is played in ([`Self::wait`]), and for as long as this player's own return is under way
    /// ([`Self::is_coming_back`]): by then those who come back may count as put together already, and this is still the old one.
    ///
    /// For whoever asks, those who come back too: whoever has their own return in may count this player as put together already, by the actions alone, while this one's isn't in yet. In 13 of 165 returns that
    /// were compared they did, for up to 68 s (@diverge-eng). What the two did in the same place isn't in the world of before, and taken for certain it would be gone for all (case 45, `l45-1123c`;
    /// @engine-architect).
    fn has_the_world_of_before(&self, s: &Step<'_>) -> bool {
        self.is_not_through(s) && !self.leaves
    }

    /// The same whether this player is leaving or not: somebody's return, or this player's own, isn't in the world that is played in.
    fn is_not_through(&self, s: &Step<'_>) -> bool {
        self.waits || self.comes_back || !s.returns.is_empty()
    }

    /// Whether a return of this player's is planned, worked out or being put in, and isn't in yet.
    pub fn is_coming_back(&mut self, on: bool) {
        self.comes_back = on;
    }

    /// The places that somebody has from here as a guess: whoever comes back works them out themselves ([`pe_diverge::course::Here::gave_as_guess`]).
    pub fn gave_as_guess(&self) -> Guessed {
        let mut all = Guessed::default();
        for (cell, within) in self.gave_guesses.values().flat_map(|g| &g.0) {
            *all.0.entry(*cell).or_default() |= within;
        }
        all
    }

    /// The return that is under way here puts this player together with `theirs`, after a time apart that began at that frame. It is kept until the next one: it only counts while a return isn't in.
    pub fn is_put_together_with(&mut self, theirs: impl Iterator<Item = MemberKey>, from: Frame) {
        self.parted = Some((theirs.collect(), from));
    }

    /// Whether `asker` keeps their own version of a place and waits, while only the world of before could be given here. So does whoever was on one of the two sides: their own return may be in, and then what they
    /// have is right, and the world of before went over it as a guess, for all in the end, with nobody left who had it for certain (case 45, `l45-1175a`). Whoever only came later has no return of their
    /// own and goes on getting guesses, but for what is about to be fetched here: that may be what they have.
    fn keeps_theirs(&self, s: &Step<'_>, asker: &MemberKey, a: &CellAsk) -> bool {
        let was_there = |from: Frame| self.trail.as_ref().is_some_and(|t| t.at(from).range(asker).is_some());
        let on_a_side =
            || self.parted.as_ref().is_some_and(|(theirs, from)| theirs.contains(asker) || was_there(*from));
        let fetched = || self.to_fetch.as_ref().is_some_and(|(_, cells)| cells.iter().any(|c| is_of(a, c)));
        a.have.is_some() && (s.returns.contains(asker) || on_a_side() || fetched())
    }

    /// A return is under way, and these places are fetched with it, `None` if there is none. From then on they are given as a guess only to whoever has nothing of their own there: what they have may
    /// be the very thing that is to be fetched (@chunks-reviewer).
    pub fn are_to_be_fetched(&mut self, of: Option<(u32, &BTreeSet<CellKey>)>) {
        let same = |a: &(u32, BTreeSet<CellKey>), b: (u32, &BTreeSet<CellKey>)| (a.0, a.1.len()) == (b.0, b.1.len());
        let is = match (&self.to_fetch, of) {
            (Some(a), Some(b)) => same(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if !is {
            self.to_fetch = of.map(|(id, cells)| (id, cells.clone()));
        }
    }

    /// Who is to be told that what they got as a guess they can have for certain now, once.
    fn guesses_no_more(&mut self, s: &Step<'_>) -> BTreeMap<MemberKey, Guessed> {
        if self.is_not_through(s) || self.gave_guesses.is_empty() {
            return BTreeMap::new();
        }
        let mut all = std::mem::take(&mut self.gave_guesses);
        all.retain(|who, _| s.linked.contains(who) && !s.apart.contains(who));
        all
    }

    /// Whoever was given places as a guess is told once they can have them for certain, and until then it is known here who has which: this player's return works those out itself (@chunks-reviewer). And what came here as one is forgotten once it is none any more: `open` are the guesses here, and what has only
    /// just come may not be in yet.
    fn follow_guesses(&mut self, s: &Step<'_>, open: &[(CellKey, Frame)], present: Frame, cells: &mut Cells) {
        for (who, of) in self.guesses_no_more(s) {
            cells.tell_changed(s.line, who, present, &of.0.into_keys().collect::<Vec<_>>());
        }
        if !self.came_guessed.is_empty() {
            let open: BTreeSet<CellKey> = open.iter().map(|(c, _)| *c).collect();
            self.came_guessed.retain(|c, (came, ..)| open.contains(c) || s.now < came.plus(GUESS_SAID));
        }
    }

    /// Somebody gave this as a guess, as of `at`. If this player had begun a place there, what is in it now is no more what they began it from (@chunks-reviewer).
    fn guess_came(&mut self, ask: &CellAsk, now: HostTime, at: Frame) {
        let all_in = self.came_guessed.get(&ask.cell).is_some_and(|g| g.2);
        self.came_guessed.insert(ask.cell, (now, at, ask.within || all_in));
        let over = |c: &&CellKey| **c == ask.cell || ask.within && lies_in(c, &ask.cell);
        self.guess_over.extend(self.begun.keys().filter(over));
    }

    /// Whether anything of what is asked for came here as a guess: by itself, in a larger place or in one of those within.
    fn came_as_guess(&self, a: &CellAsk) -> bool {
        let of = |(c, (.., within)): (&CellKey, &(HostTime, Frame, bool))| {
            *c == a.cell || a.within && lies_in(c, &a.cell) || *within && lies_in(&a.cell, c)
        };
        self.came_guessed.iter().any(of)
    }

    /// The places that came as a guess and that this player isn't in any more, each with the frame up to which it is wanted: nobody asks for them because of where they are, so they are fetched from
    /// afar, of whoever has them for certain.
    pub fn guesses_left_behind(&self, me: &MemberKey, all: &Presences) -> BTreeMap<CellKey, Frame> {
        let left = self.came_guessed.iter().filter(|(c, _)| all.present(me, c).is_none());
        left.map(|(c, (_, at, _))| (*c, *at)).collect()
    }

    /// Somebody stores cells that they aren't in, as this machine has them now. They aren't told what changes in them.
    ///
    /// **Not while somebody who was cut off is heard again and isn't put together with this player yet.** What is here is still the world of one side, up to the present, and what the others did meanwhile isn't in it. Whoever asks
    /// may be done with that already: they would take it for the newest there is, and this player in turn would take it back from them (case 44: a box that both had made was gone for all,
    /// @provenance-eng). Whoever was cut off themselves is given it: they know whose world it is.
    ///
    /// `merges`: it is for a merge much later ([`Cells::ask_real`]), as of that frame if there still is a state of it, and with about so many bytes. Only what is certain here is given then, and it says nothing of what
    /// whoever asks has in the running world.
    fn give_to_store(
        &mut self,
        s: &Step<'_>,
        (asker, re, merges): (MemberKey, u32, Option<(Frame, usize)>),
        (zone, asks): (&Zone, &[CellAsk]),
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        #[cfg(test)]
        if self.mute {
            return;
        }
        if self.has_the_world_of_before(s) {
            let at = s.horizon.min(replica.frame());
            let wanted =
                Wanted { asker, at, cells: asks, zone, guessed: &[], only_hashes: false, alone: true, most: 0 };
            let gave = Gives { at, ..Gives::none(asks.len(), Says::NotYet) };
            self.hand(s, &wanted, re, gave, &*replica, agree, cells);
            return;
        }
        if merges.is_none() {
            self.is_asked(s, asker, asks, &|m, c| cells.said_not_yet(m, c), &mut |w, cell, within| {
                w.has_whole(s, (cell, within), &mut *replica)
            });
        }
        let (then, most) = merges.unwrap_or_default();
        let (present, trail) = (replica.frame(), self.trail.as_ref());
        let (doubt, old) = (&self.doubt, &self.old_copies);
        let give = |horizon: Frame, given: &[CellAsk], replica: &mut dyn Replica| {
            // An older copy that stands in where nobody is counts for this player's world, so it is named to everybody. Before all begin anew it isn't given, since somebody may have the real place. From then on it is a version like
            // any other ([`Old::counts_since`]): with it named and never given, whoever had lost that place asked for it for good, and nothing settled for either of them (`1355p6`).
            let anew = crate::api::snapshot_of(&*replica).and_then(|w| Some(w.anew()?.from)).filter(|f| *f <= horizon);
            let walks = replica.walks()?;
            let gone = walks.gone_from(horizon);
            // The same judgment as for what this machine names, where the state has one of its own.
            let by_itself = walks.says_what_is_old(horizon);
            let sure = |c: &CellKey, since: Frame| {
                let is_old = |t: &Trail| match by_itself {
                    true => t.was_undone(c, &s.me, s.all, since),
                    false => t.is_old(c, &s.me, s.all, (since, present)),
                };
                let is_right = match old.get(c) {
                    Some(o) => o.counts_since(anew),
                    None => !doubt.contains(c),
                };
                is_right && !gone.contains(c) && trail.is_some_and(|t| !is_old(t))
            };
            Some(walks.give_to_store((asker, horizon, most), given, zone, &sure))
        };
        // What came here as a guess nobody gets from here: it may be older than what they have, and is as of now all the same.
        let mut given: Vec<CellAsk> = asks.iter().copied().filter(|a| !self.came_as_guess(a)).collect();
        let is_given = |g: &Gives| g.says.iter().any(|says| matches!(says, Says::Here(_)));
        // For a merge as of the frame that it starts from, if it can still be had.
        let as_of_then = match then {
            Frame(0) => None,
            then => give(then.min(s.horizon), &given, &mut *replica).filter(|g| g.at == then && is_given(g)),
        };
        let Some(mut gave) = as_of_then.or_else(|| give(s.horizon, &given, &mut *replica)) else { return };
        let guessed = |says: &Says| matches!(says, Says::Guess(_));
        if merges.is_some() && gave.says.iter().any(guessed) {
            // A guess is of no use to them, and its bytes would be among the others'.
            let sure = given.iter().zip(&gave.says).filter(|(_, says)| !guessed(says)).map(|(a, _)| *a);
            given = sure.collect();
            let Some(again) = give(gave.at, &given, &mut *replica) else { return };
            gave = again;
        }
        if given.len() < asks.len() {
            let mut said = given.iter().zip(std::mem::take(&mut gave.says)).peekable();
            // In the order asked.
            let word = |a: &CellAsk| said.next_if(|(g, _)| *g == a).map_or(Says::NotYet, |(_, says)| says);
            gave.says = asks.iter().map(word).collect();
        }
        let at = gave.at;
        let wanted = Wanted { asker, at, cells: asks, zone, guessed: &[], only_hashes: false, alone: true, most: 0 };
        self.hand(s, &wanted, re, gave, &*replica, agree, cells);
    }

    /// What came to be stored ([`Cells::ask_far`]), and whether who sent it signed that.
    pub fn take_far(&mut self, s: &Step<'_>, agree: &mut dyn Agreement) -> Vec<(CellEvent, bool)> {
        let mut out = Vec::new();
        for e in std::mem::take(&mut self.far) {
            let CellEvent::Far { from, at, zone, cells, proof, .. } = &e else { continue };
            let signed = Self::signed(s, from, (*at, zone), cells, proof.as_ref(), agree);
            #[cfg(test)]
            self.far_said.extend(cells.iter().map(|(a, says)| (*from, a.cell, *says)));
            out.push((e, signed));
        }
        out
    }

    /// What came for a merge much later ([`Cells::ask_real`]). Only what is signed by whom it is from has any places.
    pub fn take_real(&mut self, s: &Step<'_>, agree: &mut dyn Agreement) -> Vec<crate::home::real::Came> {
        let mut out = Vec::new();
        for e in std::mem::take(&mut self.real) {
            let CellEvent::Real { from, at, zone, cells, proof, arrival } = e else { continue };
            let signed = Self::signed(s, &from, (at, &zone), &cells, proof.as_ref(), agree);
            let rest = proof.as_ref().map_or(Hash::ZERO, |p| p.rest);
            out.push(crate::home::real::Came { from, at, signed, says: cells, zone, rest, bytes: arrival });
        }
        out
    }

    /// Who stores this player's places, each with the cells that they don't have as they are here. What one of them has may go from here.
    pub fn stored(&mut self, unstored: Vec<BTreeSet<CellKey>>) {
        self.unstored = unstored;
    }

    /// The domain's file ([`Elsewhere::disk`]).
    pub fn disk(&self) -> Option<&crate::home::places::FileSide> {
        self.elsewhere.as_ref()?.disk()
    }

    /// An answer goes out, signed: as of which frame, and which of the cubes whoever asked has then.
    #[expect(clippy::too_many_arguments, reason = "an answer, and all it takes")]
    fn hand(
        &mut self,
        s: &Step<'_>,
        wanted: &Wanted<'_>,
        re: u32,
        gave: Gives,
        replica: &dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) -> (Frame, Vec<Lack>) {
        let said: Vec<(CellAsk, Says)> = wanted.cells.iter().copied().zip(gave.says.iter().copied()).collect();
        #[cfg(test)]
        self.told_them.extend(said.iter().map(|(a, says)| (a.cell, wanted.only_hashes, *says)));
        let mut acts = Vec::new();
        if agree.stating().is_some_and(|t| t.sends_parts())
            && let Some(passed) = replica.passed()
        {
            // Whoever asked, and whoever may be asked for their word on the same.
            let there = |m: &MemberKey| {
                *m == wanted.asker
                    || wanted.cells.iter().any(|a| a.cell == EVERYTHING || has_since(s.all, m, &a.cell).is_some())
            };
            let who: BTreeSet<MemberKey> = s.all.ranges().map(|(m, _)| *m).chain([wanted.asker]).collect();
            let who = who.into_iter().filter(|m| *m != s.me && there(m)).take(MAX_ACTS);
            acts = who.map(|m| (m, passed.acts(&m, gave.at))).collect();
        }
        let proof = CellsProof::new(gave.set, gave.rest, acts);
        let words = signed_bytes(s.line, gave.at, wanted.zone, &said, &proof);
        let sig = agree.carries().and_then(|c| c.sign_given(&words));
        let proof = sig.map(|sig| CellsProof { sig: sig.0.to_vec(), ..proof });
        self.counts.given += 1;
        let at = gave.at;
        cells.give(s.line, (wanted.asker, re, at), gave.says, proof, gave.bytes.into());
        (at, are_there(&said))
    }

    /// (Regions, step 4b) What others asked for of this player's own part, which has ended ([`Step::ended`]). `own` is the world they had
    /// it in, whichever is fetched beside it now, and it answers as of that frame: since then time has stood still there.
    pub fn give_own(&mut self, s: &Step<'_>, own: &mut dyn Replica, agree: &mut dyn Agreement, cells: &mut Cells) {
        #[cfg(test)]
        if self.mute {
            return self.of_own.clear();
        }
        for (asker, re, at, zone, asks) in std::mem::take(&mut self.of_own) {
            let Some(trail) = &self.trail else { return };
            // By the running world, though another one is begun beside it.
            let trail = match self.began_before {
                None => std::borrow::Cow::Borrowed(trail),
                Some(before) => {
                    let mut trail = trail.clone();
                    trail.began_with_all(before);
                    std::borrow::Cow::Owned(trail)
                }
            };
            let then = trail.at(at);
            let Some(walks) = own.walks() else { return };
            let whole = walks.is_whole();
            let sure = |c: &CellKey, since: Frame| {
                whole || !self.doubt.contains(c) && !trail.is_old(c, &s.me, &then, (since, at))
            };
            let wanted =
                Wanted { asker, at, cells: &asks, zone: &zone, guessed: &[], only_hashes: false, alone: true, most: 0 };
            let gave = walks.give(&wanted, &sure);
            self.hand(s, &wanted, re, gave, &*own, agree, cells);
        }
    }

    /// Whether another one whose part has ended had `cell` longer than this player, whose part has too: then what this player had there isn't
    /// the newest.
    fn had_later(&self, s: &Step<'_>, cell: &CellKey, replica: &dyn Replica) -> bool {
        let Some(trail) = &self.trail else { return false };
        let ends = replica.ends();
        let had = |m: &MemberKey| {
            let g = ends.of(m).last()?;
            Some((trail.last_by(m, cell, g.last.next())?, g.last))
        };
        let own = had(&s.me);
        self.over.iter().any(|m| had(m) > own)
    }

    /// From when this machine's older copy of a cell is, whatever has come of the place since. In memory it was right when it came here, and
    /// as long as this player had the cell. `None` if there's none. Whether it is in memory comes with it.
    fn older(
        &self,
        s: &Step<'_>,
        world: &pe_world::WorldSnapshot,
        cell: &CellKey,
        present: Frame,
    ) -> Option<(Frame, bool)> {
        let elsewhere = self.elsewhere.as_ref().filter(|e| e.may_have(cell));
        // What others did there since is in the file, though this machine kept the place as it had it.
        let stored = elsewhere.zip(self.trail.as_ref()).and_then(|(e, t)| e.as_of(cell, t)).map(|f| f.min(present));
        if let Some(old) = self.old_copies.get(cell).filter(|old| old.beside.is_some()) {
            // Nobody has it any newer because it stands here.
            let at = old.copy.map(|(at, _)| at.min(present));
            return stored.filter(|_| stored > at).map(|f| (f, false)).or(at.map(|f| (f, true)));
        }
        let had = self.trail.as_ref().and_then(|t| had(t, s.all, &s.me, cell, present));
        match world.cell_since(cell).filter(|_| world.has_cell(cell)) {
            Some(since) => {
                let own =
                    self.old_here.get(cell).map(|o| o.0).unwrap_or(had.map_or(since, |h| h.max(since))).min(present);
                Some(stored.filter(|f| *f > own).map_or((own, true), |f| (f, false)))
            }
            // What went from memory was on the disk as this player had it last.
            None => elsewhere.map(|_| (stored.max(had).unwrap_or_default(), false)),
        }
    }

    /// (Regions, step 4b) Somebody asks for older copies, since nobody has these cells as they are now: how old this machine's are, or
    /// what they are.
    #[expect(clippy::too_many_arguments, reason = "a question, and all it takes to answer it")]
    fn give_older(
        &mut self,
        s: &Step<'_>,
        (asker, re, at): (MemberKey, u32, Frame),
        (zone, asks): (&Zone, &[CellAsk]),
        only_age: bool,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        #[cfg(test)]
        if self.mute {
            return;
        }
        let present = replica.frame();
        #[cfg(test)]
        if self.promises {
            if only_age {
                let wanted =
                    Wanted { asker, at, cells: asks, zone, guessed: &[], only_hashes: true, alone: true, most: 0 };
                let gave = Gives { at, ..Gives::none(asks.len(), Says::Older(present)) };
                self.hand(s, &wanted, re, gave, &*replica, agree, cells);
            }
            return;
        }
        let Some(world) = crate::api::snapshot_of(&*replica) else { return };
        // As long as this is the world of before somebody's return, a copy of it isn't given as an older one: once the return is in there is a newer one here, and whoever asks waits for that
        // ([`handed`]). If they have nothing there they are given it as a guess ([`Self::give`]).
        // But once all have begun anew whoever has only a guess of a place gives that as it is, or what they did there would be gone though they are there (@engine-architect). Nothing else goes into such an
        // answer: beside something else there would be no room for it (@chunks-reviewer).
        if self.has_the_world_of_before(s) {
            let wanted =
                Wanted { asker, at, cells: asks, zone, guessed: &[], only_hashes: only_age, alone: true, most: 0 };
            let mut gave = Gives { at, ..Gives::none(asks.len(), Says::NotYet) };
            let own = match self.began_anew(&world, present) {
                Some(_) => self.own_guesses(s, &world, asks, &mut *replica),
                None => BTreeMap::new(),
            };
            if only_age {
                let old = asks.iter().map(|a| own.get(&a.cell).map_or(Says::NotYet, |f| Says::Older(*f)));
                gave.says = old.collect();
            } else if let Some(gives) = give_own_guesses(&wanted, &own, &mut *replica) {
                gave = gives;
            }
            self.hand(s, &wanted, re, gave, &*replica, agree, cells);
            return;
        }
        // What came here as a guess is no copy of anybody's: by its frame it would be the newest. It may have come with all around it.
        let guess = |a: &CellAsk| self.came_as_guess(a);
        // But one of this player's own counts by up to when it is right, and is given as what it is: what they did there may be in no other copy (`clocks45-lost-marks`, @engine-architect).
        let mut own = self.own_guesses(s, &world, asks, &mut *replica);
        let older = |a: &CellAsk| {
            let older = self.older(s, &world, &a.cell, present).filter(|_| !guess(a));
            older.filter(|(f, _)| own.get(&a.cell).is_none_or(|own| own < f))
        };
        let older: Vec<_> = asks.iter().map(older).collect();
        for (a, _) in asks.iter().zip(&older).filter(|(_, o)| o.is_some()) {
            own.remove(&a.cell);
        }
        // Nor may anybody go on with theirs without having heard of a newer one that somebody else had before their own return (@engine-architect).
        let lacking = asks.iter().zip(&older).filter(|(_, o)| o.is_none()).map(|(a, _)| &a.cell);
        let mut before = self.had_before(s, lacking, &mut *replica);
        let begun: Vec<_> = asks.iter().map(|a| self.begun_from(s, &world, &a.cell)).collect();
        before.retain(|c, _| !own.contains_key(c));
        // What this player has begun is as old as they say it is, so another version of theirs from before isn't given for it.
        for (a, begun) in asks.iter().zip(&begun) {
            if begun.is_some_and(|f| before.get(&a.cell).is_some_and(|b| *b != f)) {
                before.remove(&a.cell);
            }
        }
        let wanted = Wanted { asker, at, cells: asks, zone, guessed: &[], only_hashes: only_age, alone: true, most: 0 };
        let mut gave = Gives { at, ..Gives::none(asks.len(), Says::NotWhole) };
        if only_age {
            let had = asks.iter().map(|a| before.get(&a.cell).copied());
            let all = older.iter().zip(&begun).zip(had);
            gave.says = all.map(|((o, begun), had)| handed::says_how_old(o.map(|o| o.0), *begun, had)).collect();
            let joined = !before.is_empty() && self.was_on_a_side(&asker);
            for (a, says) in asks.iter().zip(&mut gave.says) {
                // One from before two worlds were joined isn't handed on while the word of somebody is still waited for who was there since (@chunks-reviewer). But whoever was on either side then knows
                // what to make of it by themselves: else of two pairs that were apart everybody would wait for the word of somebody else, for good.
                let owed = |m: &MemberKey, f: Frame| {
                    !joined
                        && *m != asker
                        && self.handed.waits_for_word(&a.cell, m)
                        && self.owes_word(Some(&s.me), &a.cell, f, present, m)
                };
                match (own.get(&a.cell), before.get(&a.cell)) {
                    (Some(f), _) => *says = Says::Older(*f),
                    (_, Some(f)) if s.linked.iter().any(|m| !s.apart.contains(m) && owed(m, *f)) => {
                        *says = Says::NotYet
                    }
                    _ => {}
                }
            }
        } else {
            // What this player is in and has for certain by now is no older copy, though they were asked for one: they may have had it as a guess themselves when they said how old it is. Woken from when
            // the first one came, all that happened there up to that state would happen once more, and be a little otherwise for whoever asked ("two pairs"). So they give it as what they have now and nobody has
            // to count on: it goes in as of its own frame, and is asked for until somebody gives it for certain.
            let is_right = |a: &CellAsk| {
                let since = world.cell_since(&a.cell).filter(|_| world.has_cell(&a.cell));
                let known = !self.doubt.contains(&a.cell) && !self.old_copies.contains_key(&a.cell);
                let there = s.all.present(&s.me, &a.cell).is_some();
                !a.within
                    && known
                    && there
                    && since
                        .zip(self.trail.as_ref())
                        .is_some_and(|(since, t)| !t.is_old(&a.cell, &s.me, s.all, (since, present)))
            };
            let of_now = asks.iter().zip(&older).filter(|(a, o)| o.is_some_and(|o| o.1) && is_right(a));
            own.extend(of_now.map(|(a, _)| (a.cell, present)));
            // Memory's copy isn't given where the file has a newer one.
            let stored = asks.iter().zip(&older).filter(|(_, o)| o.is_some_and(|o| !o.1)).map(|(a, _)| a.cell);
            let stored: BTreeSet<CellKey> = stored.collect();
            if let Some(walks) = replica.walks() {
                gave = walks.give(&wanted, &|c, _| !stored.contains(c) && !own.contains_key(c));
            }
            let Some(trail) = &self.trail else { return };
            for (ask, says) in
                asks.iter().zip(&mut gave.says).zip(&older).filter_map(|(a, o)| o.is_some_and(|o| !o.1).then_some(a))
            {
                let (steps_before, over) = (s.steps_before, &self.over);
                let lost = Lost { cell: ask.cell, alone: true, zone, trail, step: s, present, steps_before, over };
                if self.elsewhere.as_mut().is_some_and(|e| e.wanted_by(asker, &lost)) {
                    // Once it is here it is given as any cell is.
                    self.brings.insert(ask.cell, s.now.plus(BRINGS));
                    *says = Says::NotYet;
                }
            }
            if !own.is_empty() {
                // They go by themselves too, before those of before.
                let others = gave.says.iter().any(|says| matches!(says, Says::Here(_)));
                let gives = if others { None } else { give_own_guesses(&wanted, &own, &mut *replica) };
                let word = if others { Says::NoRoom } else { Says::NotYet };
                for (i, says) in gave.says.iter_mut().enumerate().filter(|(i, _)| own.contains_key(&asks[*i].cell)) {
                    *says = gives.as_ref().map_or(word, |g| g.says[i]);
                }
                if let Some(gives) = gives {
                    gave = Gives { says: gave.says, ..gives };
                }
            }
            if !before.is_empty() {
                // An answer is of one frame, and those are of another one: they go by themselves, with the next request.
                let others = gave.says.iter().any(|says| matches!(says, Says::Here(_) | Says::Guess(_)));
                // The others of these aren't meant: nothing is given of what is within another one.
                let meant = |a: &CellAsk| CellAsk { within: a.within || !before.contains_key(&a.cell), ..*a };
                let meant: Vec<CellAsk> = asks.iter().map(meant).collect();
                let of_before = Wanted { cells: &meant, ..wanted };
                let had = replica.places().filter(|_| !others).and_then(|p| p.give_before(&of_before));
                let word = if others { Says::NoRoom } else { Says::NotWhole };
                let words: Vec<Says> = had.as_ref().map_or(vec![word; asks.len()], |g| g.says.clone());
                for ((ask, says), word) in asks.iter().zip(&mut gave.says).zip(words) {
                    if before.contains_key(&ask.cell) {
                        *says = word;
                    }
                }
                if let Some(had) = had {
                    gave = Gives { says: gave.says, ..had };
                }
            }
        }
        // Nor does anybody say that they have none while it is being woken here, or something is about to go in: whoever asks would go on without what this player did there (@engine-architect).
        for (a, says) in asks.iter().zip(&mut gave.says).filter(|(_, says)| **says == Says::NotWhole) {
            if self.waits || replica.places().is_some_and(|places| places.waking(&a.cell).is_some()) {
                *says = Says::NotYet;
            }
        }
        // What this player has begun can be given as soon as it is no guess any more. Nobody waits for that for good ([`handed`]), and how old it is they are told at once.
        for ((says, older), begun) in gave.says.iter_mut().zip(&older).zip(&begun) {
            if !only_age && older.is_none() && *says == Says::NotWhole && begun.is_some() {
                *says = Says::NotYet;
            }
        }
        #[cfg(test)]
        self.told_old.extend(asks.iter().zip(&gave.says).map(|(a, says)| (a.cell, only_age, *says)));
        self.hand(s, &wanted, re, gave, &*replica, agree, cells);
    }

    /// A place that nobody had as it is now went on from a copy: which one, and who has been there when. For the log.
    fn say_how_it_woke(&self, s: &Step<'_>, w: &handed::Woke, replica: &dyn Replica) {
        let (Some(trail), Some(wakes)) = (&self.trail, w.wakes) else { return };
        let (then, now) = (trail.at(w.copy.1), trail.at(wakes));
        let of = |all: &Presences, m: &MemberKey| match (all.range(m), all.present(m, &w.cell)) {
            (None, _) => "nowhere".to_string(),
            (Some(_), None) => "not there".to_string(),
            (Some(_), Some(f)) => format!("there since {}", f.0),
        };
        let ends = replica.ends();
        let who = s.all.ranges().map(|(m, _)| *m).chain(ends.newest().into_keys()).collect::<BTreeSet<_>>();
        let each = who.iter().map(|m| {
            let last = trail.last_by(m, &w.cell, wakes).map_or("never".to_string(), |f| f.0.to_string());
            let end = ends.of(m).last().map_or(String::new(), |g| {
                format!(", their part ended at {} (known at {}), again {:?}", g.last.0, g.begun.0, g.again.map(|f| f.0))
            });
            format!(
                "{}{}: {} at {}, {} at {}, last before that {last}{end}",
                crate::leave::player(*m),
                if *m == s.me { " (this player)" } else { "" },
                of(&then, m),
                w.copy.1.0,
                of(&now, m),
                wakes.0,
            )
        });
        let world = crate::api::snapshot_of(replica);
        let over = world.as_ref().zip(w.came).map(|(x, came)| {
            let guess = if x.open().cells.contains_key(&w.cell) { "a guess" } else { "no guess" };
            format!("over {} edits there since {} and {guess}", x.edits_in(&w.cell, came), came.0)
        });
        crate::out!(
            "regions: a place of level {} at {:?} goes on from {} (put off {} times) with {}'s state of {}, right up to {}, {}, here it is known since {:?}; {}",
            w.cell.level,
            w.cell.c,
            wakes.0,
            w.tries,
            crate::leave::player(w.copy.0),
            w.copy.1.0,
            w.as_of.0,
            over.unwrap_or_default(),
            world.and_then(|x| x.cell_since(&w.cell)).map(|f| f.0),
            each.collect::<Vec<_>>().join("; ")
        );
    }

    /// `from`'s word on older copies, or one of them.
    fn take_older(&mut self, s: &Step<'_>, from: (MemberKey, bool, bool), came: &Came<'_>, replica: &mut dyn Replica) {
        let (ends, present) = (replica.ends(), replica.frame());
        let (Some(trail), Some(places)) = (&self.trail, replica.places()) else { return };
        let linked = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        let at = At {
            me: &s.me,
            now: s.now,
            all: s.all,
            trail,
            ends: &ends,
            linked: &linked,
            others: &[],
            lacks: &|_, _| false,
            present,
        };
        if let Err(why) = self.handed.take_older(from, came, &at, places) {
            self.counts.wrong += 1;
            let who = crate::leave::player(from.0);
            self.said.push(format!("regions: {who} gave an older copy as of frame {} wrongly: {why:?}", came.at.0));
        }
    }

    /// Nobody gives this cell as it is now: it is looked for among older copies. For the log it counts as lacking since it was wanted and this player was there.
    fn look_for(&mut self, s: &Step<'_>, cell: CellKey, present: Frame, cells: &Cells) {
        let there = s.all.present(&s.me, &cell).unwrap_or(present);
        let came = s.now.plus_nanos(-((present.0.saturating_sub(there.0) * 1_000_000_000 / u64::from(s.hz)) as i64));
        let since = cells.wanted_since(&cell).unwrap_or(s.now).max(came);
        let unsaid = || cells.unsaid(&cell).into_iter().map(|(m, _, not_yet)| (m, not_yet)).collect();
        self.handed.want_since(cell, s.now, || waited::Waited::after_all(since, unsaid(), s.now));
    }

    /// Whether somebody who is waited for may have this cell.
    fn may_come(&self, s: &Step<'_>, cells: &Cells, c: &CellKey) -> bool {
        cells.may_come(c, &|m, since| self.is_waited_for(s, m, since, c))
    }

    /// Whether one of those who said "not yet" of this cell, or nothing, may have it all the same: not if all of them lack it themselves.
    fn may_have(&self, s: &Step<'_>, cells: &Cells, c: &CellKey) -> bool {
        cells.may_come(c, &|m, _| !self.lacks_it(m, c, s.now))
    }

    /// Whether `m`, who has said nothing of this cell since then, is still waited for ([`SAYS_NOTHING`]). Whoever is in it has it, so they are waited for longer ([`HAS_IT_AND_SAYS_NOTHING`]). But whoever asks for it
    /// themselves hasn't, also if they are in it: their "not yet" only says that it is on its way to them, and each would wait for the other (case 4, @engine-architect). After a return two stood in one place
    /// that both lacked, and it took 130 s more until one of them went on with it (case 44, `l44-750a`).
    fn is_waited_for(&self, s: &Step<'_>, m: &MemberKey, since: HostTime, c: &CellKey) -> bool {
        let there = s.all.present(m, c).is_some();
        let most = if there { HAS_IT_AND_SAYS_NOTHING } else { SAYS_NOTHING };
        !self.over.contains(m) && !self.lacks_it(m, c, s.now) && s.now < since.plus(most)
    }

    /// Of `cells`, what this player had there before two worlds were joined, each up to when that is right: for a place that the file doesn't give. It counts as in memory ([`Self::older`]): up to when they
    /// were there themselves, or to when it was right there, whichever is later, but only before they were apart: what they did there after that is only one side of it.
    fn had_before<'a>(
        &self,
        s: &Step<'_>,
        cells: impl Iterator<Item = &'a CellKey>,
        replica: &mut dyn Replica,
    ) -> BTreeMap<CellKey, Frame> {
        let present = replica.frame();
        let (Some(trail), Some(places)) = (&self.trail, replica.places()) else { return BTreeMap::new() };
        let right_up_to = |c: &CellKey| {
            let (right, parted) = places.had_before(c)?;
            let came = has_since(s.all, &s.me, c).unwrap_or(present.next());
            let last = trail.last_by(&s.me, c, came.min(parted));
            Some(last.map_or(right, |had| had.max(right)).min(present))
        };
        cells.filter_map(|c| Some((*c, right_up_to(c)?))).collect()
    }

    /// Who was in this cell or beside it from one frame to another, and whether in it. By where they were, not by what that says of a place's being old: of a time apart it says nothing
    /// ([`Trail::joined`], @chunks-reviewer).
    fn were_there(&self, c: &CellKey, (from, to): (Frame, Frame)) -> Vec<(MemberKey, bool)> {
        let Some(trail) = &self.trail else { return Vec::new() };
        let is_in = |m: &MemberKey| trail.last_by(m, c, to.next()).is_some_and(|f| f >= from);
        trail.next_door(c, from, to).into_iter().map(|m| (m, is_in(&m))).collect()
    }

    /// Up to when `who` was in this cell itself while two sides were apart, if they were.
    fn last_in(&self, who: &MemberKey, c: &CellKey, of: &WereApart) -> Option<Frame> {
        self.trail.as_ref()?.last_by(who, c, of.to.next()).filter(|f| *f >= of.from)
    }

    /// Whose work a copy of this cell lacks that `giver` gives, right up to `copy`, and whether they were in the cell itself: if it is from before two sides that were apart were one again, what those of the other side than the
    /// giver's did there until the two were one again, and what those of the giver's own side did there after the giver had last been in it. Judged by whose copy it is, so that it is the same whoever asks
    /// (@chunks-reviewer). Of nobody's, of an empty place, everybody's is missing.
    fn work_lacking(&self, giver: Option<&MemberKey>, c: &CellKey, copy: Frame) -> Vec<(MemberKey, bool)> {
        let mut all = Vec::new();
        for of in self.sides.iter().filter(|of| copy < of.to) {
            let theirs = |m: &MemberKey| of.theirs.contains(m);
            let is_other = |m: &MemberKey| giver.is_none_or(|giver| theirs(giver) != theirs(m));
            all.extend(self.were_there(c, (of.from, of.to)).into_iter().filter(|(m, _)| is_other(m)));
            let Some(giver) = giver else { continue };
            let left = self.last_in(giver, c, of).map_or(of.from, Frame::next);
            if left <= of.to {
                let after = self.were_there(c, (left, of.to)).into_iter();
                all.extend(after.filter(|(m, _)| m != giver && !is_other(m)));
            }
        }
        all
    }

    /// Whether `m` has to say what they have of this cell before such a copy counts: since it lacks what they did, or since they were there after the two were one again.
    fn owes_word(&self, giver: Option<&MemberKey>, c: &CellKey, copy: Frame, present: Frame, m: &MemberKey) -> bool {
        let is = |all: Vec<(MemberKey, bool)>| all.iter().any(|(x, _)| x == m);
        let since = self.sides.iter().filter(|of| copy < of.to).map(|of| of.to).min();
        !self.over.contains(m)
            && since.is_some_and(|to| is(self.work_lacking(giver, c, copy)) || is(self.were_there(c, (to, present))))
    }

    /// From when on all began anew together since nothing settled any more ([`crate::standstill`]), if that was after all times apart: from then on no place is waited for without end ([`handed::Own::anew_for`]).
    fn began_anew(&self, world: &pe_world::WorldSnapshot, present: Frame) -> Option<Frame> {
        let from = world.anew().map(|a| a.from).filter(|f| *f <= present)?;
        (!self.sides.is_empty() && self.sides.iter().all(|of| of.to < from)).then_some(from)
    }

    /// Whether `m` was on one of two sides as they parted. Whoever was knows of it, and what to make of a copy from before that. Not whoever came later.
    fn was_on_a_side(&self, m: &MemberKey) -> bool {
        let Some(trail) = &self.trail else { return false };
        self.sides.iter().any(|of| of.theirs.contains(m) || trail.at(of.from).range(m).is_some())
    }

    /// Up to when each of the places is right that are only a guess here, wherever this player is by now. But for one that they began from a copy ([`Self::begun_from`]), unless they were in it while two sides
    /// were apart since.
    ///
    /// What came as somebody else's guess is nobody's copy, and by its frame it would be the newest ([`Self::came_as_guess`]). But once two worlds were joined there may be nothing else left of what
    /// somebody did who is gone by now: so it is the oldest there is.
    fn own_guesses(
        &self,
        s: &Step<'_>,
        world: &pe_world::WorldSnapshot,
        asks: &[CellAsk],
        replica: &mut dyn Replica,
    ) -> BTreeMap<CellKey, Frame> {
        let is_guess = |a: &&CellAsk| !a.within && world.holds_cell(&a.cell) && !world.has_cell(&a.cell);
        // What this player saw there while two sides were apart is in it, however long nothing has been certain there since: so it is as new as that. Not if they only were beside it (@chunks-reviewer).
        let was_in = |c: &CellKey| self.sides.iter().filter_map(|of| self.last_in(&s.me, c, of)).max();
        // Whoever was there while two sides were apart has more than the copy that they once began it from.
        let own = |a: &&CellAsk| {
            (!self.came_as_guess(a) || !self.sides.is_empty())
                && (self.begun_from(s, world, &a.cell).is_none() || was_in(&a.cell).is_some())
        };
        let asked: BTreeSet<CellKey> = asks.iter().filter(is_guess).filter(own).map(|a| a.cell).collect();
        if asked.is_empty() {
            return BTreeMap::new();
        }
        let open = replica.walks().map(|w| w.guessed_places()).unwrap_or_default();
        let came = |c: &CellKey| self.came_as_guess(&CellAsk { cell: *c, within: false, have: None });
        let right = |c: &CellKey, since: Frame| match came(c) {
            true => Frame(0),
            false => world.right_up_to(c).min(since).max(was_in(c).unwrap_or_default()),
        };
        let open = open.into_iter().filter(|(c, _)| asked.contains(c));
        open.map(|(c, since)| (c, right(&c, since))).collect()
    }

    /// Of what `from` gave as an older copy, what they have only as a guess themselves: it goes in like any other one, and is asked for until somebody has it for certain ([`Self::doubt_guesses`]). Nobody is
    /// asked for a copy of it any more. Gives whether that was so: it's all the answer brings, then.
    fn take_guesses(
        &mut self,
        s: &Step<'_>,
        from: MemberKey,
        came: &Came<'_>,
        proof: Option<&CellsProof>,
        (replica, agree, cells): (&mut dyn Replica, &mut dyn Agreement, &mut Cells),
    ) -> bool {
        let is_one = |(a, says): &&(CellAsk, Says)| matches!(says, Says::Guess(_)) && !a.within;
        let of: Vec<CellKey> = came.cells.iter().filter(is_one).map(|(a, _)| a.cell).collect();
        if of.is_empty() {
            return false;
        }
        // Only what is still waited for: by now somebody may have come with something better.
        if of.iter().all(|c| self.handed.tries(&from, c)) {
            self.take(s, from, came, proof, replica, agree, cells);
            let is_in = |c: &CellKey| self.came_guessed.get(c).is_some_and(|(at, ..)| *at == s.now);
            let in_now: Vec<CellKey> = of.into_iter().filter(is_in).collect();
            if let Some(first) = in_now.first() {
                self.said.push(format!(
                    "regions: {} gave {} places as a guess, since nobody has them for certain, the first {first:?}",
                    crate::leave::player(from),
                    in_now.len()
                ));
                self.handed.begun(&in_now);
            }
        }
        true
    }

    /// Up to when the copy is right from which this player began `c`, as long as it is here and only a guess, so that it counts as no copy ([`Self::older`]). Everybody who comes to a place makes it one until
    /// they have said what they do there. An older one mustn't take its place meanwhile: that is how somebody who had begun a place from the newest there was went on with an older one a second later.
    /// `None` if somebody else's guess went in since: that is nobody's copy, whatever this player had begun there before.
    fn begun_from(&self, s: &Step<'_>, world: &pe_world::WorldSnapshot, c: &CellKey) -> Option<Frame> {
        if self.guess_over.contains(c) {
            return None;
        }
        let copy = self.begun.get(c).and_then(|(copy, _)| *copy)?;
        let is_guess = world.holds_cell(c) && !world.has_cell(c);
        is_guess.then(|| Frame(copy.step.saturating_sub(s.steps_before)))
    }

    fn lacks_it(&self, m: &MemberKey, c: &CellKey, now: HostTime) -> bool {
        lacks_it(&self.lack, m, c, now)
    }

    /// `asker` asks for these places. `not_yet`: when somebody last said that of one ([`Cells::said_not_yet`]). What is in doubt here and is asked for long enough counts from now on ([`Self::owes`]), if all of it is here: `whole` says so of a place, with all that lies in it or
    /// without, and nothing while there is no state to go by. Else this player would stop looking for what they can't give either (@chunks-reviewer).
    fn is_asked(
        &mut self,
        s: &Step<'_>,
        asker: MemberKey,
        asks: &[CellAsk],
        not_yet: &dyn Fn(&MemberKey, &CellKey) -> Option<HostTime>,
        whole: &mut dyn FnMut(&Walking, CellKey, bool) -> Option<bool>,
    ) {
        self.lack.retain(|_, asked| s.now < asked.plus(ASKED));
        let alone = asks.iter().filter(|a| !a.within && a.cell != EVERYTHING).map(|a| a.cell);
        // Also if they are in it: whoever has a place that they ask for says as what ([`Walks::with_own`]).
        let lacks = |a: &&CellAsk| !a.within && a.have.is_none();
        self.lack.extend(asks.iter().filter(lacks).map(|a| ((a.cell, asker), s.now)));
        for cell in self.owes(s, alone, not_yet) {
            let within = self.doubts_all_in(&cell);
            match whole(self, cell, within) {
                Some(true) => {}
                Some(false) => {
                    if let Some((_, _, said)) = self.owed.get_mut(&cell).filter(|(_, _, said)| !*said) {
                        *said = true;
                        self.said.push(format!(
                            "regions: the place of level {} at {:?} is in doubt here for as long as somebody has asked for it: this player has been there longest, but doesn't have it whole",
                            cell.level, cell.c
                        ));
                    }
                    continue;
                }
                None => continue,
            }
            self.has_come(&CellAsk { cell, within, have: None });
            self.handed.begun(&[cell]);
            self.next = None;
            self.said.push(format!(
                "regions: the place of level {} at {:?} was in doubt here for as long as somebody asked for it, and nobody has a newer one: it counts as this player has it, who has been there longest",
                cell.level, cell.c
            ));
        }
    }

    /// Whether a doubt of `cell` is one of all that lies in it. What is asked for in parts has each of them in doubt by itself.
    fn doubts_all_in(&self, cell: &CellKey) -> bool {
        !self.apart.contains_key(cell) && !self.alone_in_doubt.contains(cell)
    }

    /// Whether all of `cell` is here, `within` with all that lies in it, whatever is in doubt: no guess in it, and nobody was there later. `None` without a state to go by.
    fn has_whole(&self, s: &Step<'_>, (cell, within): (CellKey, bool), replica: &mut dyn Replica) -> Option<bool> {
        let (Some(zone), Some(trail)) = (wanted_zone(s, s.all), &self.trail) else { return Some(false) };
        let Some(walks) = replica.walks() else { return Some(false) };
        // While it works something out again there is no state to go by: later, then.
        let at = walks.asks_as_of()?;
        let sure =
            |c: &CellKey, since: Frame| !self.old_copies.contains_key(c) && !trail.is_old(c, &s.me, s.all, (since, at));
        Some(is_whole(walks, (at, &zone), (cell, within), &sure))
    }

    /// The how manieth this player is of those who can be asked and are in `cell`, by how long they have been there: 0 has been there longest. Of those who came at once the lot says who goes first,
    /// so all name the same ([`pe_seams::tie::whose`]). Whoever lacks it themselves can't give it, however long they have been there.
    fn turn_in(&self, s: &Step<'_>, cell: &CellKey) -> Option<u32> {
        let can = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m) && !self.lacks_it(m, cell, s.now);
        let heard = |m: &MemberKey| *m == s.me || can(m);
        let own = has_since(s.all, &s.me, cell)?;
        let there: Vec<(Frame, MemberKey)> =
            s.all.holding(cell).filter(|h| heard(&h.who)).map(|h| (h.since, h.who)).collect();
        let mut turn = there.iter().filter(|(since, _)| *since < own).count() as u32;
        let mut with: BTreeSet<MemberKey> = there.iter().filter(|(since, _)| *since == own).map(|(_, m)| *m).collect();
        while let Some(first) = pe_seams::tie::whose(own, None, with.iter().copied()).filter(|m| *m != s.me) {
            with.remove(&first);
            turn += 1;
        }
        Some(turn)
    }

    /// Of the places asked for those that are in doubt here and that this machine owes all the same by now: this player has been there longest of all who can be asked, or it is their turn since
    /// those before them gave nothing ([`OWED_FOR`]).
    ///
    /// Else it could stay so for good. This machine asks for a newer copy, whoever lacks the place says "not yet", since it is on its way to them, and is told in turn that it isn't sure here
    /// (case 4: nine places never came after a return, and nothing settled any more, @provenance-eng). If somebody has it otherwise all the same, their statements show it, and it is put right
    /// like any other place.
    ///
    /// Only what this player has worked out without a break: not what stands here as an older copy, nor where somebody began from a newer copy than theirs, nor what somebody is known to have right
    /// who doesn't lack it themselves (@engine-architect).
    fn owes(
        &mut self,
        s: &Step<'_>,
        asked: impl Iterator<Item = CellKey>,
        not_yet: &dyn Fn(&MemberKey, &CellKey) -> Option<HostTime>,
    ) -> Vec<CellKey> {
        self.owed.retain(|c, (_, last, _)| s.now < last.plus(ASKED) && self.doubt.contains(c));
        let mut out = Vec::new();
        for c in asked.filter(|c| self.doubt.contains(c)).collect::<Vec<_>>() {
            let (since, last, _) = self.owed.entry(c).or_insert((s.now, s.now, false));
            *last = s.now;
            let since = *since;
            let better = self.prefer.get(&c).filter(|m| s.linked.contains(m) && !self.lacks_it(m, &c, s.now));
            let others = better.is_some_and(|m| {
                let comes = not_yet(m, &c).is_some_and(|said| s.now < said.plus(SAYS_NOTHING));
                s.now < since.plus(if comes { IT_IS_ON_ITS_WAY } else { HAS_IT_AND_SAYS_NOTHING })
            });
            if others || self.old_copies.contains_key(&c) || self.newer.contains_key(&c) {
                continue;
            }
            if self.turn_in(s, &c).is_some_and(|turn| s.now >= since.plus(OWED_FOR * (turn + 1))) {
                out.push(c);
            }
        }
        out
    }

    /// These stay as this player has worked them out since they came ([`handed::Brought::own`]): from here on they count as right. Else they would stay as old as the copy they came from, would be looked
    /// for again every ten seconds and given to nobody, and nothing would settle any more (case 43, @provenance-eng). Whoever was there after that copy was made took what they did with them, so everybody
    /// is told what it goes on from ([`handed::Kept::goes_on_from`]), as of any place that begins from an older copy.
    fn own_goes_on(&mut self, s: &Step<'_>, own: &[(handed::Woke, handed::Kept)], replica: &mut dyn Replica) {
        if own.is_empty() {
            return;
        }
        // While frames are stepped again there is no state to say it of: the next time, then.
        let Some(at) = replica.walks().and_then(|w| w.asks_as_of()) else { return };
        let (Some(world), Some((_, part))) = (crate::api::snapshot_of(&*replica), replica.part_at(at)) else { return };
        let Some(zone) = wanted_zone(s, s.all) else { return };
        let is_old = |c: &CellKey| {
            let time = world.cell_since(c).map(|since| (since, world.frame()));
            self.trail.as_ref().zip(time).is_some_and(|(t, time)| t.is_old(c, &s.me, s.all, time))
        };
        let from = |(w, kept): &(handed::Woke, handed::Kept)| {
            let hash = part.asked(&CellAsk { cell: w.cell, within: false, have: None }, &zone);
            let own = (world.right_up_to(&w.cell), w.came.unwrap_or(at));
            (w.cell, kept.goes_on_from(hash, own, w.as_of, s.steps_before))
        };
        let old: BTreeMap<CellKey, Copied> = own.iter().filter(|(w, _)| is_old(&w.cell)).map(from).collect();
        let Some(walks) = replica.walks().filter(|_| !old.is_empty()) else { return };
        // One that is a guess is left out.
        walks
            .renew(at, &zone, &Newly::Any(&|c, _| old.contains_key(c)), &|c, _, within| !within && old.contains_key(c));
        let Some(world) = crate::api::snapshot_of(&*replica) else { return };
        let counts = |c: &CellKey| world.cell_since(c).is_some_and(|since| since >= at);
        let starts: Vec<Start> =
            old.into_iter().filter(|(c, _)| counts(c)).map(|(cell, copy)| Start::Copy { cell, copy }).collect();
        self.began(&starts);
        self.starts.extend(starts);
    }

    /// Asks for what nobody has as it is now, and begins what nobody has any copy of.
    fn look_for_handed(&mut self, s: &Step<'_>, replica: &mut dyn Replica, cells: &mut Cells) {
        self.brings.retain(|_, until| s.now < *until);
        if self.handed.is_idle() {
            return;
        }
        let Some(world) = crate::api::snapshot_of(&*replica) else { return };
        let as_of = replica.walks().and_then(|w| w.asks_as_of());
        let (Some(trail), Some(zone), Some(as_of)) = (&self.trail, wanted_zone(s, s.all), as_of) else { return };
        let linked = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        let others: Vec<MemberKey> = s.linked.iter().copied().filter(linked).collect();
        let (ends, present) = (replica.ends(), replica.frame());
        let mut handed = std::mem::take(&mut self.handed);
        // For tests: what is here by then is no reason either.
        #[cfg(test)]
        let goes_on = handed.late;
        #[cfg(not(test))]
        let goes_on = false;
        // An older copy of its own is no reason to stop looking.
        let here = |c: &CellKey| {
            let since = world.cell_since(c).filter(|_| world.has_cell(c));
            !goes_on
                && since
                    .is_some_and(|since| !self.doubt.contains(c) && !trail.is_old(c, &s.me, s.all, (since, present)))
        };
        // What is on its way from where it is kept is waited for, however long that takes: it is read and stepped on threads of their own.
        let kept = |c: &CellKey| self.elsewhere.as_ref().is_some_and(|e| e.is_coming(c));
        let before = self.had_before(s, handed.wanted(), &mut *replica);
        // What this machine wakes by itself it has, with all that lies in it: only its minute isn't in yet. Whoever is asked meanwhile lacks it as well, since it wakes there too, and begun without anybody's word it would
        // be empty, and what lay in it gone.
        let waking: BTreeSet<CellKey> = replica.places().map_or_else(BTreeSet::new, |places| {
            handed.wanted().filter(|c| places.waking(c).is_some()).copied().collect()
        });
        let soon = |c: &CellKey| {
            waking.contains(c) || waits_for_others(s, before.contains_key(c)) || kept(c) || self.may_come(s, cells, c)
        };
        // A guess of this player's own that has what they did there while two sides were apart: they offer it to others, so it counts for themselves as well.
        let asks: Vec<CellAsk> = handed
            .wanted()
            .map(|&cell| CellAsk { cell, within: false, have: None })
            .filter(|_| !self.sides.is_empty())
            .collect();
        let mut guesses = self.own_guesses(s, &world, &asks, &mut *replica);
        guesses.retain(|c, f| *f > Frame(0) && self.older(s, &world, c, present).is_none_or(|(old, _)| old <= *f));
        let older = |c: &CellKey| {
            let own = self.older(s, &world, c, present).map(|(f, _)| f);
            guesses
                .get(c)
                .copied()
                .or_else(|| handed::how_old(own, self.begun_from(s, &world, c), before.get(c).copied()))
        };
        // Only that field, since others of this change below.
        let lack = &self.lack;
        let lacks = |m: &MemberKey, c: &CellKey| lacks_it(lack, m, c, s.now);
        let (me, now, all, linked, others) = (&s.me, s.now, s.all, &linked, &others);
        let at = At { me, now, all, trail, ends: &ends, linked, others, lacks: &lacks, present };
        let lacks = |of: Option<&MemberKey>, c: &CellKey, copy: Frame| self.work_lacking(of, c, copy);
        let owes =
            |of: Option<&MemberKey>, c: &CellKey, copy: Frame, m: &MemberKey| self.owes_word(of, c, copy, present, m);
        let secs = |f: Frame| Duration::from_secs((present.0 - f.0) / u64::from(s.hz));
        let anew_for = self.began_anew(&world, present).map(secs);
        let own = Own { here: &here, soon: &soon, older: &older, lacks: &lacks, owes: &owes, anew_for };
        handed.count_waits(s.now, &|c| {
            let waits = |(m, since, _): &(MemberKey, HostTime, bool)| self.is_waited_for(s, m, *since, c);
            cells.unsaid(c).into_iter().filter(waits).map(|(m, _, not_yet)| (m, not_yet)).collect()
        });
        let next = handed.look(&at, &own);
        if let Some((c, m, last)) =
            next.waits.first().filter(|_| self.said_who_owes.is_none_or(|t| s.now >= t.plus(OWES_SAID)))
        {
            self.said_who_owes = Some(s.now);
            self.said.push(format!(
                "regions: {} places wait for somebody of the other side who was there while the two were apart, the first {c:?} for {}, who said {last:?} last: every older copy lacks what they did there",
                next.waits.len(),
                crate::leave::player(*m)
            ));
        }
        if let Some((c, giver, whose)) = next.lacking.first() {
            self.said.push(format!(
                "regions: {} places go on from a copy that lacks what somebody did there while two sides were apart, since there is none with it: the first {c:?} from {}, without what {} did",
                next.lacking.len(),
                crate::leave::player(*giver),
                crate::leave::player(*whose)
            ));
        }
        for (of, last, asks) in next.slow {
            cells.ask_as_of(s.line, of, (last, &zone), &asks, s.now);
        }
        for m in others.iter().filter(|_| !next.how_old.is_empty()) {
            cells.ask_old(s.line, *m, (as_of, &zone), &next.how_old, true, s.now);
        }
        for (m, asks) in &next.older {
            cells.ask_old(s.line, *m, (as_of, &zone), asks, false, s.now);
        }
        let mut empty: BTreeMap<Frame, Vec<CellKey>> = BTreeMap::new();
        let (mut nothing, mut still): (Vec<CellKey>, Vec<CellKey>) = (Vec::new(), Vec::new());
        let mut stays: Vec<CellKey> = Vec::new();
        let (mut own, mut own_before): (Vec<CellKey>, Vec<CellKey>) = (Vec::new(), Vec::new());
        let mut without: Vec<CellKey> = Vec::new();
        for e in next.other {
            let cell = match e {
                // Whoever turned up hasn't got it either.
                Else::Own(cell) | Else::Nothing(cell) | Else::Empty(cell, _)
                    if self.old_copies.get(&cell).is_some_and(|o| o.beside.is_some())
                        && self.older(s, &world, &cell, present).is_none_or(|(_, in_memory)| in_memory) =>
                {
                    still.push(cell);
                    continue;
                }
                Else::Nothing(cell) | Else::Empty(cell, _) if world.holds_cell(&cell) => {
                    stays.push(cell);
                    continue;
                }
                Else::Nothing(cell) => {
                    without.extend(self.elsewhere.as_ref().is_some_and(|e| e.has_refused(&cell)).then_some(cell));
                    nothing.push(cell);
                    continue;
                }
                Else::Empty(cell, from) => {
                    without.extend(self.elsewhere.as_ref().is_some_and(|e| e.has_refused(&cell)).then_some(cell));
                    empty.entry(from).or_default().push(cell);
                    continue;
                }
                Else::Own(cell) => cell,
            };
            let older = self.older(s, &world, &cell, present);
            if guesses.contains_key(&cell) {
                stays.push(cell);
            } else if older.is_some_and(|(_, in_memory)| in_memory) {
                own.push(cell);
            } else if older.is_none() && self.begun_from(s, &world, &cell).is_some() {
                stays.push(cell);
            } else if older.is_none() && before.contains_key(&cell) {
                own_before.push(cell);
            } else if let Some(e) = &mut self.elsewhere {
                let (steps_before, over) = (s.steps_before, &self.over);
                e.wanted(&Lost { cell, alone: true, zone: &zone, trail, step: s, present, steps_before, over });
            }
        }
        // As if somebody else had given them. Those that only stand go in together, each of the others by itself.
        let mut take = |handed: &mut Handed, cells: &[CellKey]| -> bool {
            let asks: Vec<CellAsk> = cells.iter().map(|&cell| CellAsk { cell, within: false, have: None }).collect();
            let w = Wanted {
                asker: s.me,
                at: as_of,
                cells: &asks,
                zone: &zone,
                guessed: &[],
                only_hashes: false,
                alone: true,
                most: 0,
            };
            let gave = replica.walks().map(|r| r.give(&w, &|_, _| true));
            let taken = gave.zip(replica.places()).and_then(|(gave, places)| {
                let says: Vec<_> = asks.iter().copied().zip(gave.says.iter().copied()).collect();
                let came = Came { at: gave.at, cells: &says, zone: &zone, rest: gave.rest, bytes: &gave.bytes };
                handed.take_older((s.me, true, false), &came, &at, places).ok()
            });
            taken.is_some()
        };
        let (together, mut each): (Vec<_>, Vec<_>) = own.into_iter().partition(|c| handed.goes_with_others(c));
        if !together.is_empty() && !take(&mut handed, &together) {
            each.extend(together);
        }
        for cell in each {
            if !take(&mut handed, &[cell]) {
                handed.refuse([cell].iter());
            }
        }
        if !own_before.is_empty() {
            self.said.push(format!(
                "regions: {} places that nobody gives go on as this player had them before the two worlds were joined, the first {:?}",
                own_before.len(),
                own_before[0]
            ));
        }
        let mut take_before = |handed: &mut Handed, cells: &[CellKey]| -> bool {
            let of: Vec<(CellKey, Frame)> = cells.iter().map(|c| (*c, before[c])).collect();
            replica.places().is_some_and(|places| handed.take_own_before(&of, &at, places))
        };
        let (together, mut each): (Vec<_>, Vec<_>) = own_before.into_iter().partition(|c| handed.goes_with_others(c));
        if !together.is_empty() && !take_before(&mut handed, &together) {
            each.extend(together);
        }
        for cell in each {
            if !take_before(&mut handed, &[cell]) {
                handed.refuse([cell].iter());
            }
        }
        if !without.is_empty() {
            self.said.push(format!(
                "regions: {} places begin empty: nobody gives them, the domain's file doesn't either, and nothing is kept of what this player had there; the first {:?}",
                without.len(),
                without[0]
            ));
        }
        self.handed = handed;
        if !stays.is_empty() {
            self.said.push(format!(
                "regions: {} places that nobody gives go on as they are here, though this player had them only in doubt or as a guess, the first {:?}; what was said of it last: {}",
                stays.len(),
                stays[0],
                self.handed.said_last(&stays[0])
            ));
            self.go_on_as_they_are(&stays);
        }
        if !still.is_empty() {
            self.stay_old(&still, as_of);
            if let Some(w) = replica.walks() {
                w.renew(as_of, &zone, &Newly::Any(&|_, _| true), &|c, _, within| !within && still.contains(c));
            }
        }
        if !nothing.is_empty() && replica.walks().is_some_and(|w| w.stands_empty(&nothing, as_of)) {
            self.handed.went_on(&nothing, false, s.now);
            self.handed.begun(&nothing);
            self.stand_in(nothing.into_iter().map(|c| (c, None, None)).collect(), &mut *replica);
        }
        let Some(places) = replica.places().filter(|_| !empty.is_empty()) else { return };
        let mut starts = Vec::new();
        for (from, all) in empty {
            // From when somebody came, or as soon after that as can still be stepped.
            let mut put = |at: Frame| places.empty_place(&all, at).is_some_and(|p| places.put_in(p).is_ok());
            if put(from) || put(present) {
                self.handed.went_on(&all, true, s.now);
                self.handed.begun(&all);
                starts.extend(all.iter().map(|&lowest| Start::Empty { lowest, size: [1; 3] }));
            }
        }
        self.began(&starts);
        self.starts.extend(starts);
    }

    /// Nobody gives these, far from here, and nobody is in them ([`crate::exchange::Exchanging::nobody_gives`]). As long as they are on their way nothing settles, so they go on without anybody's word: as
    /// this machine's own world had them before it was joined with another one, or empty if it had nothing there. Either way they only stand here as an old copy: whoever comes there looks for
    /// the newest one, and what somebody has of it after all goes in like any answer (case 43, @engine-architect).
    ///
    /// Not what lies in or beside this player's own range: [`Self::look_for_handed`] does that. Nor while somebody is still apart, who may have it. Nor what is worked out once more and on its way in: an old copy
    /// would go in on top of it, as in [`Self::take`].
    pub fn go_without(&mut self, s: &Step<'_>, cells: &[CellKey], replica: &mut dyn Replica) {
        if cells.is_empty() || !s.apart.is_empty() {
            return;
        }
        let Some(world) = crate::api::snapshot_of(&*replica) else { return };
        let coming = world.here().coming();
        let near = |c: &CellKey| s.all.range(&s.me).is_some_and(|r| r.since(c).is_some() || r.ring_since(c).is_some());
        self.no_place.retain(|_, until| s.now < *until);
        let later = |c: &CellKey| self.no_place.contains_key(c) || self.waits && self.redone.contains(c);
        let cells = cells.iter().filter(|c| coming.binary_search(c).is_ok() && !near(c) && !later(c));
        let Some(at) = replica.walks().and_then(|w| w.asks_as_of()) else { return };
        let Some(places) = replica.places() else { return };
        let (had, nothing): (Vec<CellKey>, Vec<CellKey>) = cells.partition(|c| places.had_before(c).is_some());
        let mut stand: Vec<StandsIn> = Vec::new();
        // All together as a rule: one by one each costs most of what all of them do.
        let (is_in, mut not) = in_halves(had, TRIES_AT_ONCE, &mut |of| {
            let Some((copy, _, hashes)) = places.own_before(of) else { return false };
            let is_in = places.stands(&copy, at, &|_| false).is_some_and(|copy| places.put_in(copy).is_ok());
            if is_in {
                let right = |c: &CellKey| places.had_before(c).map(|(right, _)| right).unwrap_or_default().min(at);
                stand.extend(of.iter().zip(hashes).map(|(c, hash)| (*c, Some((right(c), Some(hash))), None)));
            }
            is_in
        });
        debug_assert_eq!(is_in, stand.len());
        if !nothing.is_empty() {
            if replica.walks().is_some_and(|w| w.stands_empty(&nothing, at)) {
                stand.extend(nothing.into_iter().map(|c| (c, None, None)));
            } else {
                not.extend(nothing);
            }
        }
        if let Some(first) = not.first()
            && !std::mem::replace(&mut self.said_no_place, true)
        {
            self.said.push(format!(
                "regions: {} places far from here that nobody gives can't go on as this player had them, the first {first:?}: they stay on their way and are tried again every {} s (said once)",
                not.len(),
                NO_PLACE.as_secs()
            ));
        }
        // Also what went in: until its frame is stepped again it is still on its way here, and all of it went in ten times in a row (case 44).
        let until = s.now.plus(NO_PLACE);
        self.no_place.extend(not.into_iter().chain(stand.iter().map(|(c, ..)| *c)).map(|c| (c, until)));
        if let Some((first, ..)) = stand.first() {
            self.said.push(format!(
                "regions: {} places far from here that nobody gives go on without anybody's word, {} of them empty, the first {first:?}",
                stand.len(),
                stand.iter().filter(|(_, copy, _)| copy.is_none()).count()
            ));
        }
        self.stand_in(stand, replica);
    }

    /// (Regions, step 4b) What a slow player gave of the place they had to themselves.
    fn take_handed(
        &mut self,
        s: &Step<'_>,
        from: MemberKey,
        came: &Came<'_>,
        proof: Option<&CellsProof>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) {
        let signed = Self::signed(s, &from, (came.at, came.zone), came.cells, proof, agree);
        let (ends, present) = (replica.ends(), replica.frame());
        let (Some(trail), Some(places)) = (&self.trail, replica.places()) else { return };
        let linked = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        let at = At {
            me: &s.me,
            now: s.now,
            all: s.all,
            trail,
            ends: &ends,
            linked: &linked,
            others: &[],
            lacks: &|_, _| false,
            present,
        };
        if let Err(why) = self.handed.take((from, signed), came, &at, places) {
            self.counts.wrong += 1;
            self.said.push(format!(
                "regions: {} gave their own place as of frame {} wrongly: {why:?}",
                crate::leave::player(from),
                came.at.0
            ));
        }
    }

    /// These came from the file, each with all in it if so said: the real places, but for those that only stand in. Nothing stands in for the
    /// others any more. What of one of those that stand in was used before, [`Self::stand_in`] has to know.
    fn came_from_file(&mut self, came: &[(CellKey, bool)], stood: &[Stood]) {
        if came.is_empty() {
            return;
        }
        let is_in = |c: &CellKey| came.iter().any(|(x, within)| x == c || *within && lies_in(c, x));
        self.doubt.retain(|c| !is_in(c));
        self.old_here.retain(|c, _| !is_in(c));
        self.old_copies.retain(|c, _| !is_in(c) || stood.iter().any(|w| w.cell == *c));
    }

    /// Older copies, or nothing, stand in these cells from now on, beside this player's places. Also where somebody began one before and is gone:
    /// what everybody was told then was about another copy, and none of them is the real state.
    fn stand_in(&mut self, cells: Vec<StandsIn>, replica: &mut dyn Replica) {
        if cells.is_empty() {
            return;
        }
        let present = replica.frame();
        let at = replica.walks().and_then(|w| w.asks_as_of()).unwrap_or(present);
        self.counts.stood_in += cells.len() as u64;
        for (cell, copy, step) in cells {
            self.doubt.remove(&cell);
            // What was used of an older one counts for this one too: something may have gone from there.
            let used = self.old_copies.get(&cell).is_some_and(|old| old.used);
            let old = Old { copy, step, stands: None, beside: Some(at), since: (at, present), fresh: true, used };
            self.old_copies.insert(cell, old);
        }
        self.used_older = None;
    }

    /// The places that rest on an older copy, each with since when: where this player is while a newer one than theirs is looked for, and all
    /// that stand in. Not what is in doubt otherwise: that has come out wrong here, and all that is wrong in it is to go (@chunks-reviewer).
    fn rest_on_older(&self, all: &Presences, me: &MemberKey) -> BTreeMap<CellKey, Frame> {
        let there = |c: &CellKey| all.present(me, c).map(|from| (*c, from));
        let stands =
            self.old_copies.iter().filter(|(_, old)| old.beside.is_some()).map(|(c, old)| (*c, old.since.0.next()));
        let newer = self.newer.keys().filter(|c| self.doubt.contains(c));
        newer.chain(self.handed.wanted()).filter_map(there).chain(stands).collect()
    }

    /// What this player and others bring to those stays when another copy goes in ([`pe_seams::Places::uses_older`]).
    fn use_older(&mut self, s: &Step<'_>, replica: &mut dyn Replica) {
        let cells = self.rest_on_older(s.all, &s.me);
        if self.used_older.as_ref() != Some(&cells)
            && let Some(places) = replica.places()
        {
            places.uses_older(&cells);
            self.used_older = Some(cells);
        }
    }

    /// These cells began here, from this machine's word: all who are here were asked, and there is none newer.
    fn began(&mut self, starts: &[Start]) {
        for s in starts {
            let (cell, copy) = match s {
                Start::Copy { cell, copy } => (*cell, Some(*copy)),
                Start::Empty { lowest, .. } => (*lowest, None),
            };
            self.begun.insert(cell, (copy, None));
            self.guess_over.remove(&cell);
            self.doubt.remove(&cell);
            self.old_here.remove(&cell);
            self.old_copies.remove(&cell);
        }
    }

    /// Somebody else began the same cells from another copy, no older than this machine's: that one counts for everybody, so theirs are fetched.
    fn look_for_newer(&mut self, replica: &dyn Replica) {
        self.newer.retain(|c, _| self.doubt.contains(c));
        self.alone_in_doubt.retain(|c| self.doubt.contains(c));
        if self.begun.is_empty() {
            return;
        }
        let Some(world) = crate::api::snapshot_of(replica) else { return };
        self.look_for_newer_than(&|c| world.began(c).and_then(|b| b.copy));
    }

    /// `counts`: the newest copy that anybody began a cell from.
    fn look_for_newer_than(&mut self, counts: &dyn Fn(&CellKey) -> Option<Copied>) {
        // Of two as of one frame the one counts that the world names: somebody may have given two players different ones.
        let newer = |(c, (own, gone)): (&CellKey, &(Option<Copied>, Option<Copied>))| {
            let copy = counts(c).filter(|copy| Some(*copy) != *gone)?;
            own.is_none_or(|own| copy != own && copy.step >= own.step).then_some((*c, (*own, copy)))
        };
        let theirs: Vec<_> = self.begun.iter().filter_map(newer).collect();
        for (c, both) in theirs {
            self.begun.remove(&c);
            self.guess_over.remove(&c);
            self.newer.insert(c, both);
            self.cell_may_be_old(c);
        }
    }

    /// Nobody gave the newer copy from which somebody began this cell. `sure`: everybody is one with this side and has said that they haven't got
    /// it, so whoever did is gone. Then the cell goes on as it is here, whatever way it began, and that copy isn't looked for again. Else it is asked
    /// for once more. Never does it begin anew from this machine's own, without what was done there since (@chunks-reviewer). `false`: it
    /// isn't such a cell.
    fn nobody_has_newer(&mut self, cell: CellKey, sure: bool) -> bool {
        let Some(&(own, gone)) = self.newer.get(&cell).filter(|_| self.doubt.contains(&cell)) else { return false };
        if sure {
            self.newer.remove(&cell);
            self.doubt.remove(&cell);
            self.begun.insert(cell, (own, Some(gone)));
        }
        true
    }

    /// Nobody gives this one, which was only asked for since somebody has it otherwise, or said that theirs is another now, or since something came late
    /// from before it was given. They may be in
    /// doubt of it too: two who each told the other so have it both, and neither gives it. So this machine's own stays, if all of it is
    /// here and nobody was there later, and is given again. It never begins anew: what was done there would be gone. If one of the two is
    /// wrong, their statements show it. `silent`: somebody may still give it, so it is asked for once more. `false`: it isn't such a cell.
    fn stays_own(&mut self, s: &Step<'_>, cell: CellKey, silent: bool, replica: &mut dyn Replica) -> bool {
        if !self.prefer.contains_key(&cell) || !self.doubt.contains(&cell) || self.newer.contains_key(&cell) {
            return false;
        }
        let within = self.doubts_all_in(&cell);
        match self.has_whole(s, (cell, within), replica) {
            None => return true,
            Some(false) => return false,
            Some(true) => {}
        }
        if !silent {
            self.counts.stayed += 1;
            self.has_come(&CellAsk { cell, within, have: None });
        }
        self.next = None;
        true
    }

    /// Whether `from` signed this.
    fn signed(
        s: &Step<'_>,
        from: &MemberKey,
        (at, zone): (Frame, &Zone),
        cells: &[(CellAsk, Says)],
        proof: Option<&CellsProof>,
        agree: &mut dyn Agreement,
    ) -> bool {
        let Some(p) = proof else { return false };
        let Ok(sig) = <[u8; 64]>::try_from(&p.sig[..]) else { return false };
        let words = signed_bytes(s.line, at, zone, cells, p);
        agree.carries().is_some_and(|c: &mut dyn Carries| c.is_signed(from, &words, &Signature(sig)))
    }

    /// What somebody gave goes in as of its frame.
    fn take_answer(
        &mut self,
        s: &Step<'_>,
        a: &Answer,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        let rest = a.proof.as_ref().map_or(Hash::ZERO, |p| p.rest);
        let came = Came { at: a.at, cells: &a.cells, zone: &a.zone, rest, bytes: &a.arrival };
        self.take(s, a.from, &came, a.proof.as_ref(), replica, agree, cells);
    }

    #[expect(clippy::too_many_arguments, reason = "an answer, and all it goes to")]
    fn take(
        &mut self,
        s: &Step<'_>,
        from: MemberKey,
        came: &Came<'_>,
        proof: Option<&CellsProof>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        // It was asked for before that began, and would go in on top. What is still wanted of it is asked for again.
        let redone = |a: &CellAsk| self.redone.iter().any(|c| *c == a.cell || a.within && lies_in(c, &a.cell));
        if self.waits && came.cells.iter().any(|(a, _)| redone(a)) {
            return;
        }
        let signed = Self::signed(s, &from, (came.at, came.zone), came.cells, proof, agree);
        let as_guess: Vec<(CellAsk, Says)>;
        let came = &match self.behind.contains(&from) {
            false => Came { cells: came.cells, ..*came },
            true => {
                let is = |says: &Says| match says {
                    Says::Here(h) => Says::Guess(*h),
                    // It says of what is here no more than that, and beside a guess nothing may be certain.
                    Says::Same => Says::NotYet,
                    other => *other,
                };
                as_guess = came.cells.iter().map(|(a, says)| (*a, is(says))).collect();
                Came { cells: &as_guess, ..*came }
            }
        };
        let taken = match signed {
            false => Err(NotTaken::Wrong("not signed")),
            true => replica.walks().map_or(Err(NotTaken::Whole), |w| w.take_from(&from, came)),
        };
        if let Some((things, why)) = replica.walks().and_then(|w| w.new_along()) {
            let why: Vec<String> = why.iter().map(|(x, why)| format!("{:08x} {why}", x.to_u128() >> 96)).collect();
            self.said.push(format!(
                "regions: an answer of {} as of frame {}, {} s ago, says that all {} places are the same, but {things} things that came along are taken for new: {}",
                crate::leave::player(from),
                came.at.0,
                replica.frame().0.saturating_sub(came.at.0) / u64::from(s.hz).max(1),
                came.cells.len(),
                why.join(", ")
            ));
        }
        let went_in = replica.walks().and_then(|w| w.guess_went_in());
        match taken {
            Ok(things) => {
                self.counts.things += things as u64;
                self.counts.bytes += came.bytes.len() as u64;
                let mut here = Vec::new();
                let wrong = |a: &CellAsk| self.doubt.iter().any(|d| lies_in(d, &a.cell) || lies_in(&a.cell, d));
                let new = came.cells.iter().filter(|(a, says)| matches!(says, Says::Here(_)) && wrong(a));
                let new: Vec<Lack> = new.map(|(a, _)| Lack { cell: a.cell, within: a.within }).collect();
                self.gave.replaced(&from, &new, s.now);
                for (ask, says) in came.cells {
                    if let Some(g) = self.guesses.get_mut(&ask.cell) {
                        g.said = Some((from, *says));
                    }
                    match says {
                        Says::Here(hash) => here.push((*ask, *hash)),
                        Says::Same => self.counts.same += 1,
                        // It is asked for again until somebody has it for certain ([`Self::doubt_guesses`]). Nobody counts it as had from them.
                        // Nor is a place one that stayed as it is here, and no old copy goes for it.
                        Says::Guess(_) if went_in.as_ref().is_some_and(|went| !went.keys().any(|c| is_of(ask, c))) => {
                            if self.behind.contains(&from) {
                                self.stays_as_it_is(from, [ask.cell]);
                            }
                            self.has_come(ask);
                            continue;
                        }
                        Says::Guess(_) => {
                            match &went_in {
                                None => self.guess_came(ask, s.now, came.at),
                                Some(went) => went.iter().filter(|(c, _)| is_of(ask, c)).for_each(|(c, within)| {
                                    let part = CellAsk { cell: *c, within: *within, have: None };
                                    self.guess_came(&part, s.now, came.at);
                                }),
                            }
                            self.guesses.entry(ask.cell).and_modify(|g| g.waits = false);
                            if ask.cell.level >= pe_world::walk::ALL_FROM {
                                self.large_are_guesses([ask.cell].into_iter(), s.now);
                            }
                        }
                        _ => continue,
                    }
                    self.has_come(ask);
                    if !matches!(says, Says::Guess(_)) {
                        self.is_given(&from, [(ask.cell, ask.within)]);
                    }
                    // Somebody has the real one after all.
                    self.old_copies.retain(|c, _| *c != ask.cell && !(ask.within && lies_in(c, &ask.cell)));
                }
                self.counts.came += here.len() as u64;
                let in_now = are_there(came.cells);
                let cubes: Vec<CellKey> = in_now.iter().map(|c| c.cell).collect();
                let alike = is_like_own(s, &*replica, came.at, &from, proof);
                self.compare(&cubes, alike.unwrap_or(true), s.now);
                self.came_in.add(from, came.at, in_now.iter().copied());
                self.gave_these.push((from, in_now.clone()));
                drop(self.renewed.take_if(|(_, as_of, _)| came.at < *as_of));
                self.came_at.push_back((came.at, from, in_now));
                if let (false, Some(proof)) = (here.is_empty(), proof) {
                    let w = Word {
                        at: came.at,
                        from,
                        zone: came.zone.clone(),
                        cells: here,
                        proof: proof.clone(),
                        asked: Vec::new(),
                        until: s.now.plus(WORD),
                    };
                    self.ask_word(s, w, cells);
                }
            }
            Err(NotTaken::Wrong(why)) => {
                self.counts.wrong += 1;
                self.said.push(format!(
                    "regions: {} gave {} cubes of frame {} wrongly: {why}",
                    crate::leave::player(from),
                    came.cells.len(),
                    came.at.0
                ));
                self.shunned.insert(from, s.now.plus(SHUNNED));
            }
            // It is asked for again, as of now.
            Err(NotTaken::TooOld | NotTaken::Ahead) => self.counts.late += 1,
            Err(NotTaken::Whole) => {}
        }
    }

    /// `from` says that these are others now than those they gave ([`crate::gave`]): they are asked for again, by their hashes. Only what
    /// came from them counts.
    fn hear_changed(&mut self, from: &MemberKey, cells: Vec<CellKey>) {
        // The largest cells everybody works out for themselves: there a comparison says what differs.
        let small: Vec<CellKey> = cells.into_iter().filter(|c| c.level < pe_world::walk::ALL_FROM).collect();
        // What came as a guess they have for certain now. Where this player isn't, it is fetched from afar ([`Self::guesses_left_behind`]).
        for c in small.iter().filter(|c| self.came_guessed.contains_key(c)) {
            if let Some(g) = self.guesses.get_mut(c) {
                (g.due, g.wait) = (HostTime::default(), GUESS_AGAIN[0]);
                self.next = None;
            }
        }
        let theirs = self.came_at.iter().filter(|(_, giver, _)| giver == from).flat_map(|(.., cubes)| cubes);
        for c in those_in(&small, theirs.copied()) {
            self.counts.told += u64::from(!self.doubt.contains(&c));
            self.prefer.insert(c, *from);
            self.may_be_old([c]);
            self.next = None;
        }
    }

    /// Whether this very cell is in doubt.
    #[cfg(test)]
    pub(crate) fn doubts(&self, cell: &CellKey) -> bool {
        self.doubt.contains(cell)
    }

    /// As if `from`, who gave them, had said that these are others now.
    #[cfg(test)]
    pub fn is_in_doubt_by(&mut self, cells: &[CellKey], from: MemberKey) {
        cells.iter().for_each(|c| _ = self.prefer.insert(*c, from));
        self.may_be_old(cells.iter().copied());
        self.next = None;
    }

    /// Asks the next one who is present there for their hashes of what came.
    fn ask_word(&mut self, s: &Step<'_>, mut w: Word, cells: &mut Cells) {
        let there = |m: &MemberKey| w.cells.iter().any(|(a, _)| has_since(s.all, m, &a.cell).is_some());
        let may = |m: &&MemberKey| {
            let here = !s.apart.contains(m) && !self.over.contains(m) && !self.shunned.contains_key(m);
            **m != w.from && !w.asked.contains(m) && here && there(m)
        };
        let Some(second) = s.linked.iter().find(may).copied() else { return };
        let asks: Vec<CellAsk> = w.cells.iter().map(|(a, _)| *a).collect();
        cells.ask_hashes(s.line, second, (w.at, &w.zone), &asks, s.now);
        w.asked.push(second);
        w.until = s.now.plus(WORD);
        self.words.push(w);
    }

    #[expect(clippy::too_many_arguments, reason = "an answer, and all it goes to")]
    fn hear_word(
        &mut self,
        s: &Step<'_>,
        from: MemberKey,
        at: Frame,
        zone: &Zone,
        said: &[(CellAsk, Says)],
        proof: Option<&CellsProof>,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        let mine =
            |w: &Word| w.at == at && w.zone == *zone && w.asked.last() == Some(&from) && w.cells.len() == said.len();
        let Some(i) = self.words.iter().position(mine) else { return };
        let w = self.words.swap_remove(i);
        // Computed with other actions, it says nothing about these.
        let fits = proof.is_some_and(|p| w.proof.is_like(&w.from, p, &from))
            && Self::signed(s, &from, (at, zone), said, proof, agree);
        if !fits {
            return self.ask_word(s, w, cells);
        }
        let other = |((ask, is), (_, says)): (&(CellAsk, Hash), &(CellAsk, Says))| match says {
            Says::Here(hash) => (hash != is).then_some(ask.cell),
            _ => None,
        };
        let differ: BTreeSet<CellKey> = w.cells.iter().zip(said).filter_map(other).collect();
        if differ.is_empty() {
            return;
        }
        self.counts.differed += differ.len() as u64;
        self.said.push(format!(
            "regions: {} and {} have {} cubes of frame {} otherwise",
            crate::leave::player(w.from),
            crate::leave::player(from),
            differ.len(),
            at.0
        ));
        let since = |m: &MemberKey| differ.iter().filter_map(|c| has_since(s.all, m, c)).min();
        let more = s.linked.iter().any(|m| *m != w.from && !w.asked.contains(m) && since(m).is_some());
        // The second one to say so decides it, or whoever has been there longer where there is nobody else.
        let twice = w.asked.len() > 1;
        if twice || !more && since(&from) < since(&w.from) {
            self.shunned.insert(w.from, s.now.plus(SHUNNED));
            self.may_be_old(differ);
            self.next = None;
        } else if more {
            self.ask_word(s, w, cells);
        }
    }
}

/// Whether it is something that somebody asks, and not what became of what this player asked.
fn is_question(e: &CellEvent) -> bool {
    matches!(e, CellEvent::Wanted { .. })
}

/// What is answered now, the first one in any case, and more until `most` has passed since `begun`.
fn from_line(
    line: &mut VecDeque<CellEvent>,
    begun: Instant,
    most: Option<Duration>,
) -> impl Iterator<Item = CellEvent> {
    let mut any = false;
    std::iter::from_fn(move || {
        let may = !std::mem::replace(&mut any, true) || most.is_none_or(|most| begun.elapsed() < most);
        if may { line.pop_front() } else { None }
    })
}

/// `e` waits for its answer. If the same player asked for the same places before and is still waiting, that question is over for them: this one takes its place in the line. Gives whose
/// question it was, and its number.
fn wait_in_line(line: &mut VecDeque<CellEvent>, e: CellEvent) -> Option<(MemberKey, u32)> {
    let what = |e: &CellEvent| match e {
        CellEvent::Wanted { asker, cells, only_hashes, old, far, .. } => {
            Some((*asker, *only_hashes, *old, *far, cells.iter().map(|c| (c.cell, c.within)).collect::<Vec<_>>()))
        }
        _ => None,
    };
    let is = what(&e);
    let Some(had) = line.iter_mut().find(|had| what(had) == is) else {
        line.push_back(e);
        return None;
    };
    match std::mem::replace(had, e) {
        CellEvent::Wanted { asker, re, .. } => Some((asker, re)),
        _ => None,
    }
}

/// Those cubes of an answer that whoever asked has now as whoever answered has them.
fn are_there(cells: &[(CellAsk, Says)]) -> Vec<Lack> {
    let there = cells.iter().filter(|(_, says)| matches!(says, Says::Here(_) | Says::Same));
    there.map(|(a, _)| Lack { cell: a.cell, within: a.within }).collect()
}

/// Whether what `from` gave as of `at` was computed with the actions that this machine has too ([`CellsProof::is_like`]). `None` if this
/// machine has no state of that frame.
fn is_like_own(
    s: &Step<'_>,
    replica: &dyn Replica,
    at: Frame,
    from: &MemberKey,
    proof: Option<&CellsProof>,
) -> Option<bool> {
    let (set, _) = replica.part_at(at)?;
    let acts = || replica.passed().map(|p| p.acts(from, at));
    Some(proof.is_some_and(|p| p.is_like_own(&s.me, &set, acts)))
}

/// The beginning of a hash, for the log.
fn short(h: &Hash) -> String {
    h.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// This machine's own hash of what `ask` speaks of, as it stated it at `at`.
fn own_hash(replica: &dyn Replica, at: Frame, zone: &Zone) -> Option<impl Fn(&CellAsk) -> Hash + use<>> {
    let (_, part) = replica.part_at(at)?;
    let zone = zone.clone();
    Some(move |a: &CellAsk| part.asked(a, &zone))
}

/// Two who stay apart ([`crate::mending`]).
impl Walking {
    /// Of these members it isn't clear yet whether they only have an action that is missing here
    /// ([`pe_replica::Driver::still_asks`]). No cell is taken from one of them before it is.
    pub fn still_asks(&mut self, who: BTreeSet<MemberKey>) {
        self.asking = who;
    }

    /// Only one of the two, this player or one of these, has what both sides did in their world yet. What differs between them is that, and no place is taken from either: the other one would have it from before the return, and
    /// take the same place from here once theirs is in, for good ("go both ways", `far_there_before_e3_throws_and_one_is_a_minute_ahead`, @provenance-eng). Nor do they have a word on whose version counts.
    ///
    /// Those of them who are `behind` lack what is in here. Whatever they give is a guess, though they may take it for certain: it goes in where something is lacking and over nothing that is certain.
    pub fn isnt_one_with(&mut self, who: BTreeSet<MemberKey>, behind: BTreeSet<MemberKey>) {
        for m in self.behind.difference(&behind) {
            if let Some(cells) = self.stayed.remove(m) {
                self.said.push(format!(
                    "regions: as long as {} may have had the world of before the return, {} places stayed as they are here whatever they gave, the first {:?}",
                    crate::leave::player(*m),
                    cells.len(),
                    cells.iter().take(4).collect::<Vec<_>>()
                ));
            }
        }
        (self.not_one, self.behind) = (who, behind);
    }

    /// These stayed as they are here, though `from` gave them ([`Self::isnt_one_with`]).
    pub fn stays_as_it_is(&mut self, from: MemberKey, cells: impl IntoIterator<Item = CellKey>) {
        self.stayed.entry(from).or_default().extend(cells);
    }

    /// Whether this player and `m` have the same world but for what went wrong: only then does what they have of a place count here.
    fn is_one_with(&self, s: &Step<'_>, m: &MemberKey) -> bool {
        !self.not_one.contains(m) && !s.apart.contains(m)
    }

    /// A return has gone in, and the others have these right: each is awaited until somebody gives it for certain ([`Self::is_given`]). An older copy, which goes in after a while, is none, nor is a guess.
    /// `once_more`: it was in already, and of what came since then nothing is awaited again.
    pub fn awaits(&mut self, cells: BTreeSet<CellKey>, j: &Join<'_>, once_more: bool) {
        let was = |c: &CellKey| self.awaited.cells.get(c).copied();
        let cells = cells.into_iter().filter_map(|c| Some((c, if once_more { was(&c)? } else { false }))).collect();
        self.awaited = Arc::new(Awaited { cells, theirs: j.theirs.clone(), apart: (j.from, j.to) });
    }

    /// Nobody looks any more whether something of the last return is still to come.
    pub fn awaits_nothing(&mut self) {
        if !self.awaited.cells.is_empty() {
            self.awaited = Arc::default();
        }
    }

    pub fn awaited(&self) -> &Arc<Awaited> {
        &self.awaited
    }

    /// `from` gave these for certain, by whichever way, each alone or with all that lies in it. If it is one of the other side who was there since the parting, it is what was to come of them.
    pub fn is_given(&mut self, from: &MemberKey, cells: impl IntoIterator<Item = (CellKey, bool)>) {
        let a = &self.awaited;
        if a.cells.is_empty() || self.behind.contains(from) {
            return;
        }
        let mut came: Vec<CellKey> = Vec::new();
        for (cell, within) in cells {
            if within {
                came.extend(a.cells.keys().filter(|c| **c == cell || lies_in(c, &cell)));
            } else if a.cells.contains_key(&cell) {
                came.push(cell);
            }
        }
        let was_there = |c: &CellKey| {
            let last = || self.trail.as_ref()?.last_by(from, c, a.apart.1);
            a.theirs.contains(from) && last().is_some_and(|f| f >= a.apart.0)
        };
        let came: Vec<(CellKey, bool)> = came.into_iter().map(|c| (c, was_there(&c))).collect();
        if came.is_empty() {
            return;
        }
        let cells = &mut Arc::make_mut(&mut self.awaited).cells;
        for (c, is_theirs) in came {
            if is_theirs {
                cells.remove(&c);
            } else {
                cells.insert(c, true);
            }
        }
    }

    /// These places are being worked out once more here ([`crate::returning`]), so nobody's version is taken until that is in.
    pub fn are_worked_out_again(&mut self, cells: Option<BTreeSet<CellKey>>) {
        self.redone = cells.unwrap_or_default();
    }

    /// Whether `from` asks for cells that this machine is just fetching from them, since they differ: then both take the other's
    /// version. It goes on: they are still apart afterwards, and are compared again. Never seen where both decide by the same frame.
    fn note_swaps(&mut self, from: &MemberKey, asks: &[CellAsk]) {
        self.differ.are_fetched(asks);
        let both = asks.iter().filter(|a| self.differ.takes(&a.cell, from)).count();
        if both > 0 {
            self.counts.swapped += both as u64;
            self.said.push(format!(
                "regions: {both} cells go both ways between this player and {}: each takes the other's version",
                crate::leave::player(*from)
            ));
        }
    }

    /// Whom this player is apart from: whoever `differs` by the newest frame that both have stated, and whoever did before and hasn't been compared by one as late since. While one of the two steps
    /// old frames again, what they stated of the later ones is taken back, and the last one left is from before the difference: that both have the same there says nothing. Taken for the end of it, the
    /// search began from nothing each time an old action came in, so with everybody who walks (case 19: 30 s instead of 10). `compared`: that frame. `here`: whether somebody still counts.
    fn still_apart(
        &mut self,
        differs: &BTreeSet<MemberKey>,
        settled: Option<Frame>,
        compared: impl Fn(&MemberKey) -> Option<Frame>,
        here: impl Fn(&MemberKey) -> bool,
    ) -> BTreeSet<MemberKey> {
        for (m, f) in differs.iter().filter_map(|m| Some((*m, compared(m)?))) {
            let last = self.differed.entry(m).or_insert(f);
            *last = f.max(*last);
        }
        let open = |m: &MemberKey, f: Frame| settled < Some(f) && compared(m) < Some(f);
        self.differed.retain(|m, f| differs.contains(m) || here(m) && open(m, *f));
        differs.iter().chain(self.differed.keys()).copied().collect()
    }

    /// Since when each of `others` has been apart from this player: since nobody asks for an action any more, if that is later.
    fn are_apart(&mut self, others: &BTreeSet<MemberKey>, now: HostTime) {
        self.apart_since.retain(|m, _| others.contains(m));
        for m in others {
            let since = self.apart_since.entry(*m).or_insert(now);
            if self.asking.contains(m) || self.not_one.contains(m) || self.comes_back {
                *since = now.max(*since);
            }
        }
    }

    fn mend(&mut self, s: &Step<'_>, replica: &mut dyn Replica, agree: &mut dyn Agreement, cells: &mut Cells) {
        let held: Vec<Frame> = replica.parts_held().into_iter().map(|(f, _)| f).collect();
        let Some(&newest) = held.last() else { return };
        let Some(stating) = agree.stating() else { return };
        let (settled, every) = (stating.settled(), stating.every());
        let with = |f: Frame| differ::with(&s.me, &stating.apart(f));
        // Each pair is judged by the newest frame that both have stated, so whatever a third one still owes ends nothing.
        let differs = with(newest);
        let here = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        let others = self.still_apart(&differs, settled, |m| stating.compared(m, newest), here);
        self.are_apart(&others, s.now);
        self.differ.look(s, &others, settled, &*replica);
        if self
            .mending
            .as_ref()
            .is_some_and(|a| s.now >= a.until || !others.contains(&a.mend.other) || !s.linked.contains(&a.mend.other))
            || self.mending.as_ref().is_some_and(|a| self.comes_back || !self.is_one_with(s, &a.mend.other))
        {
            self.mending = None;
        }
        let due =
            |(m, since): &(&MemberKey, &HostTime)| s.now >= since.plus(MEND_AFTER) && differs.contains(m) && here(m);
        let other = self.apart_since.iter().find(due).map(|(m, _)| *m);
        if self.mending.is_none() {
            let Some(other) = other else { return };
            let (Some(range), true) = (s.all.range(&s.me), s.all.reach() != Reach::Everything) else { return };
            let since = differ::since(&held, settled, |f| with(f).contains(&other)).unwrap_or(newest);
            // One's own part first, from the last frame that all stated alike.
            match self.differ.work_out_again(settled, s.now, replica, &*agree) {
                differ::Alone::Runs => return,
                differ::Alone::Ended { changed } => {
                    if let Some(changed) = changed {
                        self.counts.again_alone += 1;
                        self.counts.cured_alone += u64::from(changed);
                        self.said.push(format!(
                            "regions: apart from {}; worked out again from frame {}: {}",
                            crate::leave::player(other),
                            settled.unwrap_or_default().0,
                            if changed { "it is another now" } else { "it is the same" }
                        ));
                        if changed {
                            // It is stated anew, and compared with what the others stated.
                            self.apart_since.values_mut().for_each(|at| *at = s.now);
                            return;
                        }
                    }
                }
            }
            self.counts.mends += 1;
            let mend = match (s.all.reach(), range.centres()) {
                (Reach::Cells(cells), Some(centres)) => {
                    let linked = crate::mending::linked(s.all, &s.me, &other);
                    Mend::new(other, Zone { centres: centres.clone(), cells }, pe_world::walk::ALL_FROM - 1, linked)
                }
                // Both are everywhere, so they may differ anywhere.
                _ => {
                    let world = crate::api::snapshot_of(&*replica);
                    Mend::everywhere(other, world.map(|w| w.top_cubes()).unwrap_or_default())
                }
            };
            let at = pe_seams::tie::decides_at(since, s.hz, every);
            self.mending = Some(Apart { mend, at, asked: None, votes: None, until: s.now.plus(MEND_WITHIN) });
        }
        let Some(a) = &mut self.mending else { return };
        if newest < a.at || a.asked.is_some_and(|until| s.now < until) {
            return;
        }
        if replica.part_at(a.at).is_none() {
            a.anew(pe_seams::tie::next_after(a.at, s.hz, every));
            return;
        }
        let (at, zone) = (a.at, a.mend.zone.clone());
        if let Some((found, votes)) = a.votes.take_if(|(_, votes)| !votes.is_empty()) {
            // Whoever hasn't answered by now has no word, but for the other one: theirs is known since the search.
            let (other, had) = (a.mend.other, a.mend.found().clone());
            self.mending = None;
            // Not again right after this one: what is fetched has to come, and to be stated.
            self.apart_since.insert(other, s.now.plus(MEND_AFTER));
            self.decide(s, at, &found, &votes, (other, &had), own_hash(&*replica, at, &zone));
            self.differ.remember(&*replica, newest);
            return;
        }
        a.asked = Some(s.now.plus(MEND_WAIT));
        if !a.mend.is_over() {
            return cells.ask_hashes(s.line, a.mend.other, (at, &zone), a.mend.asks(), s.now);
        }
        // The cells are known. Everybody who is present in one of them is asked for all, as of that frame.
        let found: Vec<CellAsk> =
            a.mend.found().keys().map(|&cell| CellAsk { cell, within: false, have: None }).collect();
        if found.is_empty() {
            // Nothing that differs lies in a cell of both, or it was put right after that frame.
            let other = a.mend.other;
            self.mending = None;
            self.differ.only_stood(other, &BTreeSet::new());
            self.apart_since.insert(other, s.now.plus(MEND_WITHIN));
            return;
        }
        // Whoever goes into a place that nobody was in goes by the copy they had ([`Trail::is_old`]). If that is ever wrong, only this shows it;
        // it also says so where the two have come apart only since.
        let went_in = |c: &CellAsk| {
            let came = s.all.range(&s.me).and_then(|r| r.since(&c.cell));
            came > crate::api::snapshot_of(&*replica).and_then(|w| w.cell_since(&c.cell)).or(came)
        };
        let trusted = found.iter().filter(|c| went_in(c)).count();
        if trusted > 0 {
            self.counts.trusted += trusted as u64;
            self.said.push(format!(
                "regions: {trusted} cells differ into which this player went with a copy that counted as right"
            ));
        }
        let there = |m: &MemberKey| found.iter().any(|c| has_since(s.all, m, &c.cell).is_some());
        a.votes = Some((found.clone(), BTreeMap::new()));
        for m in s.linked.iter().filter(|m| there(m) && self.is_one_with(s, m)) {
            cells.ask_hashes(s.line, *m, (at, &zone), &found, s.now);
        }
    }

    /// Whether these hashes were asked for because two are apart.
    #[expect(clippy::too_many_arguments, reason = "an answer, and all it goes to")]
    fn hear_apart(
        &mut self,
        s: &Step<'_>,
        from: MemberKey,
        at: Frame,
        zone: &Zone,
        said: &[(CellAsk, Says)],
        proof: Option<&CellsProof>,
        replica: &dyn Replica,
        agree: &mut dyn Agreement,
    ) -> bool {
        let Some(a) = self.mending.as_mut().filter(|a| a.mend.zone == *zone && a.asked.is_some() && a.at == at) else {
            return false;
        };
        let asked = a.votes.as_ref().map_or(a.mend.asks(), |(found, _)| found);
        let same = asked.iter().map(|c| (c.cell, c.within)).eq(said.iter().map(|(c, _)| (c.cell, c.within)));
        if !same || a.votes.is_none() && from != a.mend.other {
            return false;
        }
        let own = own_hash(replica, at, zone);
        // Computed with other actions, or not signed, it says nothing.
        let fits = is_like_own(s, replica, at, &from, proof) == Some(true)
            && Self::signed(s, &from, (at, zone), said, proof, agree);
        if a.votes.is_none() {
            if said.iter().all(|(_, w)| *w == Says::NotYet) {
                // Asked again once the time for an answer is over.
                return true;
            }
            if !fits || said.iter().all(|(_, w)| *w == Says::NotKept) {
                // They have no state of that frame any more, or one that can't be compared.
                a.anew(pe_seams::tie::next_after(at, s.hz, agree.stating().map_or(1, |t| t.every())));
                return true;
            }
        }
        let words: Vec<Says> = said.iter().map(|(_, w)| if fits { *w } else { Says::NotKept }).collect();
        match &mut a.votes {
            Some((_, votes)) => drop(votes.insert(from, words)),
            None => {
                if let Some(own) = own {
                    a.mend.heard(&words, &own);
                }
                a.asked = None;
            }
        }
        // The next question goes out at once.
        self.next = None;
        true
    }

    /// Whose version of each cell counts, by what everybody present there has said. `other`: whom this player is apart from, and their
    /// hashes as of the same frame, from the search.
    fn decide(
        &mut self,
        s: &Step<'_>,
        at: Frame,
        found: &[CellAsk],
        votes: &BTreeMap<MemberKey, Vec<Says>>,
        (other, had): (MemberKey, &BTreeMap<CellKey, Hash>),
        own: Option<impl Fn(&CellAsk) -> Hash>,
    ) {
        let Some(own) = own else { return };
        let (mut mine, mut theirs, mut tied) = (0, 0, 0);
        let mut stood = BTreeSet::new();
        for (i, ask) in found.iter().enumerate() {
            if self.redone.contains(&ask.cell) {
                continue;
            }
            let word = |(m, w): (&MemberKey, &Vec<Says>)| match w.get(i) {
                Some(Says::Here(h)) => Some((*m, *h)),
                _ => None,
            };
            // Nor of whoever turned out meanwhile not to be one with this player: theirs may be the lowest number, and is from before a return.
            let is_one = votes.iter().filter(|(m, _)| self.is_one_with(s, m));
            let mut said: BTreeMap<MemberKey, Hash> = is_one.filter_map(word).collect();
            if let Some(h) = had.get(&ask.cell) {
                said.entry(other).or_insert(*h);
            }
            // Whoever had it by a link first, and then came there, has had it all that time.
            let there = |m: &MemberKey| {
                let since = [s.all.present(m, &ask.cell), s.all.linked(m, &ask.cell)].into_iter().flatten().min()?;
                Some((*m, since))
            };
            let since: Vec<(MemberKey, Frame)> = said.keys().chain([&s.me]).filter_map(there).collect();
            let mut later = later(&since, (at, s.hz), |m, f| self.trail.as_ref().is_some_and(|t| t.went_on(m, f)));
            later.extend(crate::mending::only_linked(s.all, &ask.cell, said.keys().chain([&s.me])));
            said.retain(|m, _| !later.contains(m));
            let is = own(ask);
            let Some(v) = verdict((!later.contains(&s.me)).then_some(is), &said) else { continue };
            let from = match v.whose {
                Whose::Theirs(m) if said.get(&m) != Some(&is) => Some(m),
                _ => None,
            };
            // The lower number is here, but nobody has fetched it: somebody may have the most on their side whom this player doesn't hear.
            let stays = v.tied && v.whose == Whose::Mine && said.get(&other).is_some_and(|h| *h != is);
            if stays {
                stood.insert(ask.cell);
            }
            let yields = stays && self.differ.yields(other, ask.cell, s.me > other);
            self.counts.yielded += u64::from(yields);
            let from = if yields { Some(other) } else { from };
            match from {
                None => mine += 1,
                Some(m) => {
                    theirs += 1;
                    self.differ.take(ask.cell, m, s.now);
                    self.fetch_from(ask.cell, m);
                }
            }
            tied += u64::from(v.tied);
            // Each place, for whoever looks for the cause: it is the same everywhere, but for the actions.
            let times = self.differ.again_at(ask.cell);
            let theirs: Vec<String> =
                said.iter().map(|(m, h)| format!("{} {}", crate::leave::player(*m), short(h))).collect();
            self.said.push(format!(
                "regions: cell {} {:?} differs at frame {}: here {}, {}; {} by {}, time {times} there",
                ask.cell.level,
                ask.cell.c,
                at.0,
                short(&is),
                theirs.join(", "),
                from.map_or_else(|| "it stays".to_string(), |m| format!("taken from {}", crate::leave::player(m))),
                match (yields, v.tied) {
                    (true, _) => "nobody having fetched it from here",
                    (_, true) => "the lower number",
                    _ => "the most of a kind",
                },
            ));
        }
        self.differ.only_stood(other, &stood);
        self.counts.by_rule += tied;
        self.counts.by_most += mine + theirs - tied;
        self.said.push(format!(
            "regions: {} cells differ from another player's: {mine} stay as they are here, {theirs} are fetched again, {tied} of them \
             by the lower number",
            found.len()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const A: MemberKey = MemberKey([2; 32]);
    const B: MemberKey = MemberKey([3; 32]);

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    /// While a return goes in, whoever asks for a place hears "not yet" instead of "I haven't got it". Whoever asks what every part has still
    /// hears that this player can't tell. Red with both told to wait.
    #[test]
    fn whoever_comes_in_is_not_told_to_wait_for_a_return() {
        let asks = [EVERYTHING, cell(1), cell(2), cell(3)].map(|cell| CellAsk { cell, within: false, have: None });
        let mut says = [Says::NotWhole, Says::NotWhole, Says::NotWhole, Says::Same];
        wait_for_places(&asks, &mut says, &|c| *c != cell(2));
        assert_eq!(says, [Says::NotWhole, Says::NotYet, Says::NotWhole, Says::Same]);
        wait_for_places(&asks, &mut says, &|_| true);
        assert_eq!(says, [Says::NotWhole, Says::NotYet, Says::NotYet, Says::Same]);
    }

    /// Everybody stands somewhere from a frame on.
    fn trail(of: &[(MemberKey, u64, f64)]) -> Trail {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(1), members: vec![] });
        for (i, &(who, f, x)) in of.iter().enumerate() {
            let centres = Centres::of(at(x), ORDINARY).expect("a place");
            t.add(Frame(f), i as u64 + 1, Event::Signed { who, centres, jumps: true });
        }
        t
    }

    /// Of all who are in doubt of a cell nobody waits for somebody who waits for them, however many there are, and whoever hasn't got it waits for
    /// each. Red with whoever has had it as long waiting too.
    #[test]
    fn whoever_has_had_a_cell_longest_waits_for_nobody() {
        let since = [Some(Frame(5)), Some(Frame(5)), Some(Frame(9)), None];
        let waits = |i: usize| (0..4).filter(|j| *j != i && waits_for(since[i], since[*j])).collect::<Vec<_>>();
        assert_eq!([0, 1, 2, 3].map(waits), [vec![], vec![], vec![0, 1], vec![0, 1, 2]]);
    }

    /// However many ask at once, each is answered, one in each tick at least, in the order they came. Whoever asks the same again while they wait is answered once, for what they asked last.
    /// Red with the line left as it is when the time is over before the first one, and with the older question kept.
    #[test]
    fn whoever_asks_is_answered_in_turn_and_once() {
        let wants = |asker: MemberKey, re: u32, x: i128, only_hashes: bool| CellEvent::Wanted {
            asker,
            re,
            at: Frame(re.into()),
            zone: Zone { centres: Centres::of(at(16.0), ORDINARY).expect("a place"), cells: 1 },
            cells: vec![CellAsk { cell: cell(x), within: false, have: None }],
            guessed: Vec::new(),
            only_hashes,
            old: false,
            far: false,
            most: 0,
        };
        let mut line = VecDeque::new();
        let all = |line: &mut VecDeque<CellEvent>| {
            assert!((0..200).all(|n| wait_in_line(line, wants(A, n, n.into(), false)).is_none()));
        };
        all(&mut line);
        // The same places once more, those of somebody else, and only their hashes.
        let more =
            [(wants(A, 200, 7, false), Some((A, 7))), (wants(B, 1, 7, false), None), (wants(A, 201, 7, true), None)];
        for (e, over) in more {
            assert_eq!(wait_in_line(&mut line, e), over);
        }
        let begun = Instant::now();
        let mut said = Vec::new();
        for _ in 0..202 {
            let now: Vec<CellEvent> = from_line(&mut line, begun, Some(Duration::ZERO)).collect();
            assert_eq!(now.len(), 1);
            said.extend(now.into_iter().map(|e| match e {
                CellEvent::Wanted { asker, re, .. } => (asker, re),
                other => panic!("{other:?}"),
            }));
        }
        assert!(line.is_empty());
        let once = (0..200).map(|n| (A, if n == 7 { 200 } else { n })).chain([(B, 1), (A, 201)]);
        assert_eq!(said, once.collect::<Vec<_>>());
        all(&mut line);
        assert_eq!(from_line(&mut line, begun, None).count(), 200, "all at once on scripted time");
    }

    /// Something new makes a round due at once only while something near is lacking, and else four times a second. An answer goes into as many places as there is time for, but always into some.
    #[test]
    fn a_round_and_an_answer_take_no_more_time_than_there_is() {
        let ms = |n: i64| HostTime(n * 1_000_000);
        let mut w = Walking { round: Some(ms(1_000)), next: Some(ms(1_250)), ..Walking::default() };
        assert!(!w.is_due(ms(1_249)) && w.is_due(ms(1_250)));
        w.next = None;
        assert!(!w.is_due(ms(1_249)) && w.is_due(ms(1_250)), "new, but nothing near is lacking");
        w.lacks_near = true;
        assert!(w.is_due(ms(1_001)));
        w.next = Some(ms(1_250));
        assert!(!w.is_due(ms(1_249)), "nothing is new");
        assert!(Walking::default().is_due(ms(0)));

        assert_eq!(w.at_once(500), 500, "nothing is known of how long it takes");
        w.a_place_takes = Duration::from_micros(80);
        assert_eq!(w.at_once(500), 500, "scripted time");
        w.limit = Some(ANSWERS_FOR);
        assert_eq!([500, 60].map(|n| w.at_once(n)), [100, 60]);
        w.a_place_takes = Duration::from_millis(3);
        assert_eq!([500, 5].map(|n| w.at_once(n)), [LEAST_AT_ONCE, 5]);
    }

    /// How old a copy is: what somebody had before they came to where they are now. Red with the present counted.
    #[test]
    fn whoever_comes_back_had_a_cell_until_they_went() {
        let t = trail(&[(ME, 10, 16.0), (A, 10, 1_000.0), (A, 200, 16.0), (ME, 400, 1_000.0), (A, 600, 1_000.0)]);
        let had = |f: u64, who: MemberKey| had(&t, &t.at(Frame(f)), &who, &cell(0), Frame(f));
        assert_eq!([had(700, ME), had(700, A)], [Some(Frame(399)), Some(Frame(599))]);
        let back = trail(&[(ME, 10, 16.0), (ME, 400, 1_000.0), (ME, 800, 16.0)]);
        assert_eq!(
            super::had(&back, &back.at(Frame(900)), &ME, &cell(0), Frame(900)),
            Some(Frame(399)),
            "not till now"
        );
    }

    /// (@chunks-reviewer, batch 487) A cell that is here in any world is asked for once it is to be taken from somebody. If nobody gives it, it stays, and nothing of it is in doubt or looked for
    /// elsewhere; an ordinary one goes the usual way. Red without either: it was never asked for, or its parts stayed in doubt for good, and nobody was given them.
    #[test]
    fn one_of_the_largest_cells_is_asked_for_and_stays_if_nobody_gives_it() {
        let cells = [pe_world::walk::ALL_FROM + 1, pe_world::walk::ALL_FROM].map(|level| CellKey { level, c: [0; 3] });
        let mut w = Walking::default();
        w.fetch_from(cell(1), A);
        cells.iter().rev().for_each(|c| w.fetch_from(*c, A));
        assert_eq!(large_in(&w.doubt).collect::<Vec<_>>(), cells, "the largest first, and no ordinary one");
        assert!(cells.iter().all(|c| w.large_stays(c)) && !w.large_stays(&cell(1)));
        assert_eq!((w.doubt.clone(), w.prefer.clone()), ([cell(1)].into(), [(cell(1), A)].into()));
        assert!(w.apart.is_empty() && w.still_asks_for() == (1, 0));
    }

    /// (@chunks-reviewer) After a return one of the largest cells is a guess here. It is asked for at once. If nobody gives it, it is asked for once more a second later, for as long as it
    /// is one, and then no more; an ordinary cell comes by itself. Red without asking, with the first no taken for an answer, and with it asked for though it has come.
    #[test]
    fn one_of_the_largest_cells_is_asked_for_after_a_return_until_it_has_come() {
        let (large, now) = (CellKey { level: pe_world::walk::ALL_FROM, c: [0; 3] }, |ms: i64| HostTime(ms * 1_000_000));
        let mut w = Walking::default();
        let asks = |w: &mut Walking, open: &[CellKey], ms: i64| {
            w.doubt_large(open, now(ms));
            let all: Vec<CellKey> = large_in(&w.doubt).collect();
            w.large_asked(&all, now(ms));
            all
        };
        assert_eq!(asks(&mut w, &[large], 0), [], "somebody else's to look for");
        w.large_are_guesses([cell(1), large].into_iter(), now(0));
        assert_eq!(asks(&mut w, &[large], 0), [large]);
        assert!(!w.doubt.contains(&cell(1)));
        for round in 0..3 {
            assert!(w.large_stays(&large), "nobody gives it");
            assert_eq!(asks(&mut w, &[large], round * 1_000 + 750), [], "round {round}: not at once");
            assert_eq!(asks(&mut w, &[large], round * 1_000 + 1_000), [large], "round {round}");
        }
        w.has_come(&CellAsk { cell: large, within: false, have: None });
        assert_eq!(asks(&mut w, &[], 5_000), []);
        assert_eq!(asks(&mut w, &[large], 9_000), [], "a guess for another reason later on");
    }

    /// (@chunks-reviewer) A place is a guess, and somebody else who is in it is asked for it. That they only say "not yet" or nothing isn't in vain: they may have it for certain in a moment, and this
    /// player's guess doesn't count until they have said that they don't. Whoever nobody hears from isn't waited for. Red with every round counted.
    #[test]
    fn whoever_only_says_not_yet_was_not_asked_in_vain() {
        let mut w = Walking::default();
        let round = |w: &mut Walking, silent: bool| {
            w.cell_may_be_old(cell(1));
            w.guesses.entry(cell(1)).or_insert(Guess { had: vec![A], ..Guess::default() }).waits = true;
            assert!(w.guess_stays(&cell(1), silent) && w.doubt.is_empty(), "it stays as it is for now");
            w.guesses[&cell(1)].in_vain
        };
        assert_eq!([true, true, true, false].map(|silent| round(&mut w, silent)), [0, 0, 0, 1]);
        w.quiet.insert(A);
        assert_eq!(round(&mut w, true), 2);
        assert!(!w.guess_stays(&cell(1), false), "nobody was asked");
        assert!(!w.guess_stays(&cell(2), false), "it is none");
    }

    /// (`1341p11`, `1350p2`; @engine-architect) This player and A have been in a place for long, and it becomes a guess for both. It is asked for for another reason than that, twice within a second, and nobody gives it. It stays as it is here, and no
    /// older copy is looked for: whoever has left can't have a better one. That is no round of those in vain. If it is to come from A it is asked for until A has said that they haven't got it either. If this player only came there as it became one or later, it is looked for as before. Red
    /// with only what was asked for as a guess left as it is.
    #[test]
    fn nobody_s_older_copy_is_looked_for_where_this_player_was_all_along() {
        let c = cell(1);
        for (came, since, own) in [(20, 800, true), (800, 800, false), (850, 800, false)] {
            let t = trail(&[(A, 10, 1.5 * 32.0), (ME, came, 1.5 * 32.0)]);
            let (all, linked) = (t.at(Frame(900)), [A]);
            let s = Step { now: HostTime(0), ..moment(&all, &linked, &[]) };
            for from_a in [false, true] {
                let mut w = Walking::default();
                w.doubt_guesses(&s, &[(c, Frame(since))]);
                assert!(w.guesses.contains_key(&c), "it tests nothing");
                if from_a {
                    w.prefer.insert(c, A);
                }
                for round in 0..2 {
                    w.cell_may_be_old(c);
                    let what = format!("came at {came}, to come from A: {from_a}, round {round}");
                    assert_eq!(w.guess_stays(&c, false), own && !from_a, "{what}");
                    assert_eq!(w.doubt.is_empty(), own && !from_a, "{what}");
                    assert_eq!(w.guesses[&c].in_vain, 0, "{what}: it was asked for for another reason");
                }
                if from_a {
                    let what = format!("came at {came}, to come from A");
                    assert_eq!(w.own_guess_stays(&c, true), own, "{what}, who hasn't said so yet");
                    assert!(w.doubt.contains(&c) && w.prefer.contains_key(&c), "{what}: it is still asked for");
                    assert_eq!(w.own_guess_stays(&c, false), own, "{what}, who hasn't got it");
                    assert_eq!(
                        (w.doubt.is_empty(), w.prefer.is_empty()),
                        (own, own),
                        "{what}: the next round is one of a guess"
                    );
                    w.newer.insert(c, (None, Copied { hash: Hash([1; 32]), step: 900 }));
                    assert!(!w.own_guess_stays(&c, false), "{what}: there is a newer copy of it");
                }
            }
        }
    }

    /// (@chunks-reviewer) Something in a cube is another now, and all of the cube is too much for one answer. It is asked for in parts, and each of them
    /// is in doubt: the cell itself comes alone and is the same, and that says nothing of the smaller ones. The same of a cube of which that is heard
    /// while it is asked for in parts already. What comes with all in it ends every doubt in it. Red with the doubt on the cube alone, and with a cube
    /// that is asked for whole again as soon as its own cell is here.
    #[test]
    fn what_is_asked_for_in_parts_is_in_doubt_in_each_of_them() {
        let mut w = Walking::default();
        let now = HostTime(0);
        let cube = CellKey { level: 0, c: [0; 3] };
        let part = |n: u8| cube_at(&cube, n).expect("a smaller one");
        let ask = |cell: CellKey, within: bool| CellAsk { cell, within, have: None };
        let all: BTreeSet<CellKey> = (0..8).map(part).collect();
        w.fetch_from(cube, A);
        assert_eq!(w.doubt, [cube].into());
        assert!(!w.take_apart(cube, now));
        w.has_come(&ask(cube, false));
        assert_eq!(w.doubt, all, "each part");
        assert_eq!(w.prefer, all.iter().map(|c| (*c, A)).collect(), "whoever said so is asked for each");
        assert!(w.apart.contains_key(&cube), "its parts are still to come");

        // One of them is too much as well, and the others come.
        assert!(!w.take_apart(part(3), now));
        (0..8).filter(|n| *n != 3).for_each(|n| w.has_come(&ask(part(n), true)));
        w.has_come(&ask(part(3), false));
        assert_eq!(w.doubt, (0..8).map(|n| cube_at(&part(3), n).expect("smaller still")).collect());
        // It is heard once more that something in the cube is another.
        w.has_come(&ask(part(3), true));
        assert!(w.doubt.is_empty() && !w.apart.contains_key(&part(3)));
        w.may_be_old([cube]);
        w.has_come(&ask(cube, false));
        assert_eq!(w.doubt, all);
        assert!(w.take_apart(cube, now), "it was already");
        assert_eq!(w.doubt, all, "nothing is asked for twice");
        w.has_come(&ask(cube, true));
        assert!(w.doubt.is_empty() && w.apart.is_empty() && w.prefer.is_empty());
    }

    /// A cell fetched ahead of the way is old once this player is present there, if somebody else was there in between; from then
    /// on they are told. One they left behind is old as soon as somebody else comes there. Red with the frame left out from
    /// which they are told.
    #[test]
    fn a_cell_is_old_if_somebody_was_there_untold() {
        // A stands in cell 5 all the time, and B comes to cell 20 at frame 900. I come to cell 5 at frame 500.
        let t = trail(&[(ME, 10, 16.0), (A, 10, 5.5 * 32.0), (ME, 500, 5.5 * 32.0), (B, 900, 20.5 * 32.0)]);
        let now = t.at(Frame(1_000));
        let is = |c: i128, since: u64| t.is_old(&cell(c), &ME, &now, (Frame(since), Frame(1_000)));
        assert!(is(5, 400) && !is(5, 500) && !is(5, 700), "told since frame 500");
        assert!(!is(0, 100), "nobody was there but me");
        assert!(is(20, 800) && !is(20, 1_001) && is(20, 950), "somebody is there now, and I'm not");
        let before = t.at(Frame(899));
        assert!(!t.is_old(&cell(20), &ME, &before, (Frame(800), Frame(899))));
    }

    /// A copy stays as old as it was when its player comes back, so what counts is who was there while they weren't (@engine-architect). Red with
    /// everybody counted who was there since it came here, and with only the last time away looked at.
    #[test]
    fn what_was_done_while_i_was_there_makes_nothing_old() {
        let of = |a: &[(MemberKey, u64, f64)]| {
            let t = trail(a);
            let now = t.at(Frame(1_000));
            t.is_old(&cell(0), &ME, &now, (Frame(0), Frame(1_000)))
        };
        let (here, away) = (16.0, 1_000.0);
        let i = |more: &[(MemberKey, u64, f64)]| {
            // Each at least a second after the last: a jump sooner than that doesn't count.
            let mut all = vec![(ME, 10, here), (ME, 200, away), (ME, 700, here), (A, 5, away)];
            all.extend(more);
            all.sort_by_key(|e| e.1);
            of(&all)
        };
        assert!(!i(&[]), "nobody else was there");
        assert!(!i(&[(A, 100, here), (A, 200, away)]), "they went off together");
        assert!(!i(&[(A, 100, here), (A, 200, away), (A, 800, here)]), "and one of them came after me");
        assert!(i(&[(A, 100, here), (A, 230, away)]), "A stayed a little longer");
        assert!(i(&[(A, 300, here), (A, 400, away)]), "A was there meanwhile");
        // I looked in with the old copy for a second, and that made it no newer.
        assert!(i(&[(A, 300, here), (A, 400, away), (ME, 500, here), (ME, 600, away)]));
    }

    /// Two are apart for as long as nothing between them is asked for. After a try it takes longer, asked or not. Red with the time
    /// counted from when they first differed: then a cell is taken from somebody who only has one action more.
    #[test]
    fn whoever_is_still_asked_for_an_action_is_not_apart_yet() {
        let mut w = Walking::default();
        let ms = |n: i64| HostTime(n * 1_000_000);
        let both = BTreeSet::from([A, B]);
        w.are_apart(&both, ms(0));
        w.still_asks([A].into());
        w.are_apart(&both, ms(4_000));
        w.still_asks(BTreeSet::new());
        w.are_apart(&both, ms(6_000));
        assert_eq!(w.apart_since, [(A, ms(4_000)), (B, ms(0))].into());
        w.apart_since.insert(A, ms(60_000));
        w.still_asks([A].into());
        w.are_apart(&[A].into(), ms(7_000));
        assert_eq!(w.apart_since, [(A, ms(60_000))].into());
    }

    /// The same for as long as only one of the two has a return in: it counts anew from when both have it. Nobody else waits for that. Red without it: a place is taken from somebody who has it from before the return.
    #[test]
    fn whoever_lacks_the_return_that_is_in_here_is_not_apart_yet() {
        let mut w = Walking::default();
        let s = |n: i64| HostTime(n * 1_000_000_000);
        let both = BTreeSet::from([A, B]);
        w.are_apart(&both, s(0));
        for now in [10, 40] {
            w.isnt_one_with([A].into(), BTreeSet::new());
            w.are_apart(&both, s(now));
        }
        w.isnt_one_with(BTreeSet::new(), BTreeSet::new());
        w.are_apart(&both, s(45));
        assert_eq!(w.apart_since, [(A, s(40)), (B, s(0))].into());
        // This player's own is on its way: with nobody.
        w.is_coming_back(true);
        w.are_apart(&both, s(60));
        w.is_coming_back(false);
        w.are_apart(&both, s(65));
        assert_eq!(w.apart_since, [(A, s(60)), (B, s(60))].into());
    }

    /// (@chunks-reviewer) This player and A have their returns in and differ in a place, and B is there too, with the lowest number of the three but without the return. It goes by the two alone. Red with B's word: this player takes
    /// the place from them, as it was before the return.
    #[test]
    fn whoever_lacks_the_return_has_no_word_on_a_place() {
        let found = [CellAsk { cell: cell(0), within: false, have: None }];
        let says = |n: u8| vec![Says::Here(Hash([n; 32]))];
        let votes: BTreeMap<MemberKey, Vec<Says>> = [(A, says(5)), (B, says(1))].into();
        let all = Presences::default();
        let of = |own: u8, waits: &[MemberKey], apart: &[MemberKey]| {
            let mut w = Walking::default();
            w.isnt_one_with(waits.iter().copied().collect(), BTreeSet::new());
            let s = Step { apart, ..moment(&all, &[A, B], &[]) };
            w.decide(&s, Frame(600), &found, &votes, (A, &BTreeMap::new()), Some(|_: &CellAsk| Hash([own; 32])));
            w.prefer.get(&cell(0)).copied()
        };
        assert_eq!((of(3, &[], &[]), of(7, &[], &[])), (Some(B), Some(B)), "the lowest of three");
        for (waits, apart) in [(&[B][..], &[][..]), (&[], &[B])] {
            assert_eq!((of(3, waits, apart), of(7, waits, apart)), (None, Some(A)));
        }
    }

    /// Where most have it otherwise it is fetched from one of them, and where one other stands against this machine if theirs is the
    /// lower. Whoever says nothing has no vote. If the other fetches the same cell meanwhile, that is seen. Red with a tie left as it is.
    #[test]
    fn cells_that_differ_go_by_the_more_of_a_kind() {
        let mut w = Walking::default();
        let ask = |x| CellAsk { cell: cell(x), within: false, have: None };
        let found = [ask(1), ask(2), ask(3), ask(4)];
        let h = |n: u8| Says::Here(Hash([n; 32]));
        let no = Says::NotWhole;
        let votes: BTreeMap<MemberKey, Vec<Says>> =
            [(A, vec![h(6), h(5), h(4), h(6)]), (B, vec![h(6), h(6), no, no])].into();
        let nobody = Presences::default();
        w.decide(
            &moment(&nobody, &[], &[]),
            Frame(600),
            &found,
            &votes,
            (A, &BTreeMap::new()),
            Some(|_: &CellAsk| Hash([5; 32])),
        );
        assert_eq!(w.doubt, [cell(1), cell(3)].into());
        assert_eq!(w.prefer, [(cell(1), A), (cell(3), A)].into());
        let c = w.counts();
        assert_eq!((c.mended, c.by_most, c.by_rule), (2, 2, 2));
        let lines = w.take_lines();
        assert!(
            lines[2].contains("differs at frame 600: here 05050505") && lines[2].contains("the lower number"),
            "{lines:?}"
        );
        w.note_swaps(&B, &[ask(3)]);
        w.note_swaps(&A, &[ask(2)]);
        assert_eq!(w.counts().swapped, 0, "that isn't what is fetched from them");
        w.note_swaps(&A, &[ask(2), ask(3)]);
        assert_eq!(w.counts().swapped, 1);
    }

    /// An old action comes in, so one of the two steps its frames again and has stated nothing since then but what they had alike before. The search and the time they have been apart stay, until
    /// both have stated a frame as late as the one that differed. It is over once that fits, or is settled, or the other one is gone. Red with whoever doesn't differ by the last common frame forgotten at once.
    #[test]
    fn whoever_steps_old_frames_again_is_still_apart() {
        let (both, none) = (BTreeSet::from([A]), BTreeSet::new());
        let mut w = Walking::default();
        let mut look = |differs: &BTreeSet<MemberKey>, compared: Option<u64>, settled: u64, here: bool| {
            let others = w.still_apart(differs, Some(Frame(settled)), |_| compared.map(Frame), |_| here);
            w.are_apart(&others, HostTime(compared.map_or(9_000, |f| f as i64)));
            (others.contains(&A), w.apart_since.get(&A).copied())
        };
        let since = Some(HostTime(1_320));
        assert_eq!(look(&none, Some(1_200), 1_080, true), (false, None));
        assert_eq!(look(&both, Some(1_320), 1_200, true), (true, since));
        assert_eq!(look(&both, Some(1_560), 1_200, true), (true, since));
        // Now one of the two is back at 1200, and has stated nothing more at first.
        for f in [Some(1_200), None, Some(1_320), Some(1_440)] {
            assert_eq!(look(&none, f, 1_200, true), (true, since), "{f:?}");
        }
        // They still differ, and then they don't.
        assert_eq!(look(&both, Some(1_560), 1_200, true), (true, since));
        assert_eq!(look(&none, Some(1_560), 1_200, true), (false, None));
        // Settled without another word, or gone.
        for (settled, here) in [(1_560, true), (1_200, false)] {
            assert!(look(&both, Some(1_560), 1_200, true).0);
            assert!(!look(&none, Some(1_200), settled, here).0, "{settled} {here}");
        }
    }

    /// By the lower number it stays here, but the other one never fetches it, since they hear somebody whom this player doesn't. Then the one with
    /// the higher key takes the other's the third time, and the one with the lower key the fourth. Whatever is fetched, or stays by the most
    /// of a kind, never yields. And the other one's word is known from the search, though their second answer never came.
    /// Red with nobody yielding, and with the hashes of the search left out.
    #[test]
    fn what_nobody_fetches_yields_in_the_end() {
        let ask = CellAsk { cell: cell(1), within: false, have: None };
        let (nobody, silent) = (Presences::default(), BTreeMap::new());
        let theirs = BTreeMap::from([(cell(1), Hash([6; 32]))]);
        let times = |other: MemberKey, votes: &BTreeMap<MemberKey, Vec<Says>>, fetched: Option<usize>| {
            let mut w = Walking::default();
            (1..=6).find(|n| {
                if fetched == Some(*n) {
                    w.note_swaps(&other, &[ask]);
                }
                let own = Some(|_: &CellAsk| Hash([5; 32]));
                w.decide(&moment(&nobody, &[], &[]), Frame(600), &[ask], votes, (other, &theirs), own);
                w.prefer.get(&cell(1)) == Some(&other)
            })
        };
        let lower = MemberKey([0; 32]);
        assert_eq!((times(lower, &silent, None), times(A, &silent, None)), (Some(3), Some(4)));
        assert_eq!(times(lower, &silent, Some(3)), Some(5), "counted anew once it was fetched");
        let same = BTreeMap::from([(B, vec![Says::Here(Hash([5; 32]))])]);
        assert_eq!(times(lower, &same, None), None, "two have it as it is here");
        // Against each one it is counted alone, and only in a row.
        let (mut w, none) = (Walking::default(), BTreeMap::new());
        let mut goes = |other: MemberKey, votes: &BTreeMap<MemberKey, Vec<Says>>, theirs: &BTreeMap<CellKey, Hash>| {
            let own = Some(|_: &CellAsk| Hash([5; 32]));
            w.decide(&moment(&nobody, &[], &[]), Frame(600), &[ask], votes, (other, theirs), own);
            w.prefer.contains_key(&cell(1))
        };
        assert!(!goes(lower, &silent, &theirs) && !goes(lower, &silent, &theirs));
        assert!(!goes(A, &silent, &none), "another one has it as it is here");
        assert!(!goes(lower, &same, &theirs), "now it stays by the most of a kind");
        assert!(!goes(lower, &silent, &theirs) && !goes(lower, &silent, &theirs));
        assert!(goes(lower, &silent, &theirs));
    }

    /// (Case 44, `l44-750a` and `l44-753a`, @engine-architect) A return has worked out a place here that this player got from somebody after the parting. It is right now and in no doubt, so whoever lacks it
    /// is given it. What else came after the parting is still in doubt, and what came before it never is. Red with all in doubt that came since, and with a larger place around it left in doubt.
    #[test]
    fn what_a_return_has_worked_out_here_is_in_no_doubt() {
        let came = |at, x: &[i128]| {
            (Frame(at), B, x.iter().map(|x| Lack { cell: cell(*x), within: false }).collect::<Vec<_>>())
        };
        let mut w = Walking { came_at: [came(500, &[9]), came(800, &[0, 1])].into(), ..Walking::default() };
        w.cell_may_be_old(cell(2));
        w.cell_may_be_old(cell(3));
        // The first of these has cell 0 in it and is in doubt with all that lies there, the second one alone, and the third one has nothing in it that was worked out.
        let up = |level: i32, x: i128| CellKey { level: ORDINARY + level, c: [x, 0, 0] };
        let [whole, alone, other] = [up(1, 0), up(2, 0), up(1, 5)];
        w.is_in_doubt_by(&[whole, other], A);
        w.cell_may_be_old(alone);
        w.changed_from(Frame(600));
        assert_eq!(w.doubt, [cell(0), cell(1), cell(2), cell(3), whole, alone, other].into(), "it tests nothing");
        w.are_right(&[cell(0), cell(2)].into());
        assert_eq!((w.doubt, w.alone_in_doubt), ([cell(1), cell(3), alone, other].into(), [cell(3), alone].into()));
        assert_eq!(w.prefer, [(cell(1), B), (other, A)].into());
    }

    /// (Loss game, round 2, @diverge-eng, @engine-architect) A place began from an older copy here, and then a return worked it out with everybody's actions. Whoever lacks it begins it with nothing in it, as of
    /// a later step: it stays in no doubt here, so they are given it. One that wasn't worked out is looked for as before, and so is one that begins again after the return. Red with what it began from still
    /// counting, and with the newer copy that had been found before.
    #[test]
    fn what_a_return_has_worked_out_here_counts_over_any_copy_that_somebody_begins_from() {
        let copy = |step: u64| Copied { hash: Hash([step as u8; 32]), step };
        let start = |x: i128, step: u64| Start::Copy { cell: cell(x), copy: copy(step) };
        let nothing = |step: u64| Some(Copied { hash: Hash::ZERO, step });
        let mut w = Walking::default();
        w.began(&[start(2, 40)]);
        w.look_for_newer_than(&|_| nothing(70));
        w.began(&[start(0, 40), start(1, 40)]);
        assert_eq!((w.newer.len(), w.begun.len()), (1, 2), "it tests nothing");
        w.are_right(&[cell(0), cell(2)].into());
        assert_eq!((w.doubt.len(), w.newer.len()), (0, 0));
        w.look_for_newer_than(&|_| nothing(90));
        assert_eq!(w.doubt, [cell(1)].into());
        w.began(&[start(0, 100)]);
        w.look_for_newer_than(&|_| nothing(120));
        assert_eq!(w.doubt, [cell(0), cell(1)].into());
    }

    /// (@chunks-reviewer) A return goes in once more. Its places that are here all the time since are asked of nobody any more, whatever was found out
    /// about them, nor is the player asked; what is fetched is asked for anew. Whoever got a place of it from here hears of it, and of no other
    /// one. Red with all that anybody got told of, and with the ordinary repair going on meanwhile.
    #[test]
    fn nobody_is_asked_for_what_was_worked_out_once_more() {
        let t = trail(&[(ME, 10, 16.0), (A, 20, 48.0)]);
        let all = t.at(Frame(900));
        let one = |x| Lack { cell: cell(x), within: false };
        let mut w = Walking { trail: Some(t), read: Frame(900), ..Walking::default() };
        w.gave.add(A, Frame(850), vec![one(0), one(5)]);
        w.gave.complete(Frame(880));
        w.came_at = [(Frame(800), B, vec![one(0), one(1)])].into();
        for c in [0, 1] {
            w.doubt.insert(cell(c));
            w.prefer.insert(cell(c), B);
            w.old_copies.insert(cell(c), Old { beside: Some(Frame(700)), used: true, ..Old::default() });
        }
        w.are_worked_out_again(Some([cell(0)].into()));
        let votes: BTreeMap<MemberKey, Vec<Says>> = [(A, vec![Says::Here(Hash([2; 32]))])].into();
        let found = [CellAsk { cell: cell(0), within: false, have: None }];
        w.decide(
            &moment(&all, &[], &[]),
            Frame(600),
            &found,
            &votes,
            (A, &BTreeMap::new()),
            Some(|_: &CellAsk| Hash([9; 32])),
        );
        assert_eq!(w.counts().mended, 0, "it is being worked out");

        let more = OnceMore { changed: [cell(0), cell(1)].into(), stays: [cell(0)].into() };
        w.once_more(more, &ME, HostTime(0));
        assert_eq!((w.doubt.clone(), w.prefer.clone()), ([cell(1)].into(), [(cell(1), B)].into()));
        assert_eq!(w.old_copies.keys().copied().collect::<Vec<_>>(), [cell(1)], "it went in while that was worked out");
        assert_eq!(w.came_at[0].2.iter().map(|l| l.cell).collect::<Vec<_>>(), [cell(1)]);
        let told = w.gave.due(&all, (HostTime(1), Frame(900)), 60);
        assert_eq!(told, [(A, vec![cell(0)])]);
    }

    /// (@engine-architect, @chunks-reviewer) What a return left to the other side is to come until whoever was there gives it. Somebody else who gives it for certain may have it from them, or from an old copy that
    /// began since: the world says which. Red with any certain answer taken for theirs, and with none.
    #[test]
    fn what_was_left_to_others_is_to_come_until_they_give_it() {
        let trail = trail(&[(ME, 10, 16.0), (A, 20, 48.0), (B, 30, 16.0)]);
        let mut w = Walking { trail: Some(trail), ..Walking::default() };
        // A was at 1 and the places beside it, not at 3, and B stayed with this player.
        let j = Join { theirs: &[A].into(), from: Frame(100), to: Frame(500), entries: &BTreeMap::new() };
        let to_come = |w: &Walking, began: Option<u64>| -> Vec<i128> {
            (0..4).filter(|x| w.awaited().is_to_come(&cell(*x), || began.map(Frame))).collect()
        };
        w.awaits([cell(1), cell(3)].into(), &j, false);
        assert_eq!(to_come(&w, None), [1, 3]);
        // As long as B may have the world of before, what they give is none of it.
        w.isnt_one_with([B].into(), [B].into());
        w.is_given(&B, [(cell(1), false)]);
        assert_eq!(to_come(&w, None), [1, 3]);
        w.isnt_one_with(BTreeSet::new(), BTreeSet::new());
        w.is_given(&B, [(cell(1), false), (cell(2), false)]);
        assert_eq!(to_come(&w, None), [3], "B has it from A");
        assert_eq!(to_come(&w, Some(40)), [3], "it began long before");
        assert_eq!(to_come(&w, Some(600)), [1, 3], "B passed on what began from an old copy");
        w.is_given(&A, [(cell(3), false)]);
        assert_eq!(to_come(&w, Some(600)), [1, 3], "A never was at 3");
        // Worked out once more, what has come still has.
        w.awaits([cell(1), cell(2)].into(), &j, true);
        assert_eq!((to_come(&w, None), to_come(&w, Some(600))), (vec![], vec![1]));
        w.is_given(&A, [(cell(1), true)]);
        assert_eq!(to_come(&w, Some(600)), [0; 0]);
        w.awaits([cell(1)].into(), &j, false);
        w.awaits_nothing();
        assert_eq!(to_come(&w, Some(600)), [0; 0]);
    }

    /// (Regions, step 4b; @engine-architect) This player was too slow, and went on at 500 with their own version of a place where A was all
    /// along. A's counts there, here and at A's, also where A was only linked to the place at first, though this player's is the lower. What
    /// differs ten minutes later is something else, and goes by the rule. Red with the rule from the start.
    #[test]
    fn an_old_version_of_whoever_went_on_never_stands_against_a_newer_one() {
        let found = [CellAsk { cell: cell(0), within: false, have: None }];
        let after = |me: MemberKey, other: MemberKey, linked: bool, frame: u64| {
            let mut t = match linked {
                false => trail(&[(ME, 10, 16.0), (A, 100, 16.0)]),
                true => {
                    let mut t = trail(&[(ME, 10, 16.0), (A, 10, 80.0), (A, 550, 16.0)]);
                    t.add(Frame(100), 9, Event::Linked { who: A, cells: vec![cell(0)] });
                    t
                }
            };
            t.end(ME, &pe_seams::statement::Gap { begun: Frame(330), last: Frame(300), again: Some(Frame(500)) });
            let all = t.at(Frame(frame));
            let there = [500, if linked { 550 } else { 100 }].map(|f| Some(Frame(f)));
            assert_eq!([ME, A].map(|m| all.present(&m, &cell(0))), there);
            assert_eq!(all.linked(&A, &cell(0)), linked.then_some(Frame(100)));
            let mut w = Walking { trail: Some(t), ..Walking::default() };
            let votes = [(other, vec![Says::Here(Hash([2; 32]))])].into();
            let s = Step { me, ..moment(&all, &[], &[]) };
            w.decide(&s, Frame(frame), &found, &votes, (A, &BTreeMap::new()), Some(|_: &CellAsk| Hash([1; 32])));
            (w.prefer.clone(), w.counts().by_rule)
        };
        let (none, theirs) = (BTreeMap::new, |m| BTreeMap::from([(cell(0), m)]));
        for linked in [false, true] {
            assert_eq!(after(ME, A, linked, 700), (theirs(A), 0), "linked first: {linked}");
            assert_eq!(after(A, ME, linked, 700), (none(), 0), "linked first: {linked}");
            let later = 700 + 600 * 60;
            assert_eq!(after(ME, A, linked, later), (none(), 1), "the lower is this one's");
            assert_eq!(after(A, ME, linked, later), (none(), 1), "the lower is this one's");
        }
    }

    fn moment<'a>(all: &'a Presences, linked: &'a [MemberKey], apart: &'a [MemberKey]) -> Step<'a> {
        let (at, now) = (Some(at(16.0)), HostTime(0));
        Step {
            me: ME,
            line: LineId(Hash([0; 32])),
            at,
            now,
            hz: 60,
            linked,
            apart,
            returns: apart,
            all,
            steps_before: 0,
            behind: None,
            ended: None,
            horizon: Frame(u64::MAX),
        }
    }

    /// Of what only the other side had, that is fetched which somebody has who is here; what the last one there took with them stays
    /// as this machine has it. Red if one who had it before that counts, or if whoever is apart still isn't here.
    #[test]
    fn an_old_copy_stays_if_whoever_had_it_since_is_gone() {
        // I stand in cell 0. While we were apart, A was in cell 30 until B came there, and then in 20. B is gone.
        let t = trail(&[(ME, 10, 16.0), (A, 100, 30.5 * 32.0), (A, 500, 20.5 * 32.0), (B, 501, 30.5 * 32.0)]);
        let all = t.at(Frame(900));
        let mut w = Walking { trail: Some(t), may_go: true, ..Walking::default() };
        let (theirs, entries) = ([A, B].into(), BTreeMap::new());
        let j = Join { theirs: &theirs, from: Frame(50), to: Frame(800), entries: &entries };
        let cells = [cell(20), cell(30), cell(40)].into();
        let of = |linked: &[MemberKey]| w.nobody_gives(&j, &moment(&all, linked, linked), &cells, Frame(900));
        assert_eq!(of(&[A]), [cell(30), cell(40)].into(), "A left it before B came");
        assert_eq!(of(&[A, B]), [cell(40)].into());
        // Everybody holds the whole domain: then any of them gives it, also where nobody ever was. Only if none of them is here nobody does.
        w.may_go = false;
        let of = |linked: &[MemberKey]| w.nobody_gives(&j, &moment(&all, linked, linked), &cells, Frame(900));
        assert_eq!((of(&[A]), of(&[])), (BTreeSet::new(), cells.clone()));
    }

    /// Such a copy begins once this player comes there, and everybody is told with the hash it had. It is fetched after all if
    /// somebody turns up who had it since. Red if it is told of at once, or with the hash of the running place.
    #[test]
    fn an_old_copy_begins_when_somebody_comes_there() {
        let t = trail(&[(ME, 10, 5.5 * 32.0), (A, 100, 20.5 * 32.0), (ME, 1_000, 16.0)]);
        let (before, after) = (t.at(Frame(900)), t.at(Frame(1_100)));
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        let old = |c: i128| Old { copy: Some((Frame(40), Some(Hash([c as u8; 32])))), ..Old::default() };
        w.old_copies = [0, 20, 30].map(|c| (cell(c), old(c))).into();
        w.look_at_old(&moment(&before, &[], &[]), Frame(900), &|_| None, &BTreeSet::new());
        assert!(w.starts.is_empty() && w.doubt.is_empty() && w.old_copies.len() == 3);
        w.look_at_old(&moment(&after, &[A], &[A]), Frame(1_100), &|_| None, &BTreeSet::new());
        let copy = Copied { hash: Hash([0; 32]), step: 40 };
        assert_eq!(w.take_starts(), [Start::Copy { cell: cell(0), copy }]);
        assert!(w.doubt.is_empty(), "A isn't one with this side yet");
        w.look_at_old(&moment(&after, &[A], &[]), Frame(1_100), &|_| None, &BTreeSet::new());
        assert_eq!((w.doubt.clone(), w.old_copies.len()), ([cell(20)].into(), 1));
    }

    /// (@engine-architect) What stands in beside this player's places stays when somebody turns up who may have the real one: they are asked, and
    /// until they give it, nothing changes. Nobody is told of it, though nobody uses it. Red if it doesn't count any more from then on, as with
    /// one of a place in which nobody can have been, and with nobody asked.
    #[test]
    fn what_stands_in_stays_until_its_owner_gives_the_real_one() {
        // I have cells -1 to 1. A was in cell 2, and comes back later, far from here.
        let t = trail(&[(A, 10, 2.5 * 32.0), (ME, 100, 16.0), (A, 500, 40.5 * 32.0)]);
        let all = t.at(Frame(900));
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        let beside = |copy| Old { copy, beside: Some(Frame(800)), since: (Frame(800), Frame(805)), ..Old::default() };
        let old = [(cell(2), beside(None)), (cell(-2), beside(Some((Frame(40), Some(Hash([1; 32]))))))];
        w.old_copies = old.into();
        w.look_at_old(&moment(&all, &[], &[]), Frame(900), &|_| None, &BTreeSet::new());
        w.look_at_old(&moment(&all, &[], &[]), Frame(901), &|_| None, &BTreeSet::new());
        assert!(w.doubt.is_empty(), "nobody else is here");
        w.look_at_old(&moment(&all, &[A], &[A]), Frame(902), &|_| None, &BTreeSet::new());
        assert!(w.doubt.is_empty(), "A isn't one with this side yet");
        w.look_at_old(&moment(&all, &[A], &[]), Frame(903), &|_| None, &BTreeSet::new());
        assert_eq!(w.doubt, [cell(-2), cell(2)].into(), "A may have both");
        assert_eq!((w.old_copies.clone(), w.starts.len()), (old.into(), 0));
        // They hadn't, and nothing happened since: they aren't asked all the time.
        w.doubt.clear();
        w.look_at_old(&moment(&all, &[A], &[]), Frame(904), &|_| None, &BTreeSet::new());
        assert!(w.doubt.is_empty());
    }

    /// A state in which these cells hold something, and all it has is another than before.
    #[derive(Debug)]
    struct Holds(BTreeMap<CellKey, Hash>);

    impl Part for Holds {
        fn common(&self) -> Hash {
            Hash::ZERO
        }
        fn lacks(&self, _: &MemberKey) -> Vec<Lack> {
            Vec::new()
        }
        fn open(&self) -> Vec<(pe_seams::ObjectId, Option<CellKey>)> {
            Vec::new()
        }
        fn knows(&self, _: &MemberKey, _: pe_seams::ObjectId) -> bool {
            true
        }
        fn cells(&self, _: &MemberKey, _: &MemberKey, _: &[Lack]) -> Vec<pe_seams::statement::SharedCell> {
            Vec::new()
        }
        fn shares(&self, _: &MemberKey, _: &MemberKey, _: &CellKey, _: &[Lack]) -> bool {
            false
        }
        fn thing(&self, _: pe_seams::ObjectId) -> Option<(CellKey, Hash)> {
            None
        }
        fn alone(&self, _: &MemberKey, _: &CellKey) -> bool {
            false
        }
        fn has_all(&self, _: &MemberKey, _: &MemberKey, _: &Lack) -> bool {
            false
        }
        fn asked(&self, ask: &CellAsk, _: &Zone) -> Hash {
            self.0.get(&ask.cell).copied().unwrap_or(Hash::ZERO)
        }
        fn changed(&self, _: Option<&dyn Part>) -> Vec<pe_seams::statement::CellIs> {
            let is = |(c, h): (&CellKey, &Hash)| pe_seams::statement::CellIs { cell: *c, hash: *h, sure: true };
            self.0.iter().map(is).collect()
        }
    }

    /// (@chunks-reviewer) Of a thousand places two don't go in: all the others do, in few tries, and those two are named. With too few tries for that the rest is left for the next time, and whatever was
    /// found not to go in then isn't tried again. Red with each tried by itself as soon as one doesn't go in.
    #[test]
    fn one_place_that_doesn_t_go_in_keeps_no_other_one_out() {
        let bad = [cell(333), cell(700)];
        let all: Vec<CellKey> = (0..1_000).map(cell).collect();
        let tries = std::cell::Cell::new(0);
        let mut goes = |of: &[CellKey]| {
            tries.set(tries.get() + 1);
            !of.iter().any(|c| bad.contains(c))
        };
        assert_eq!(in_halves(all.clone(), 64, &mut goes), (998, bad.to_vec()));
        assert!(tries.get() < 45, "{tries:?}");
        let (is_in, not) = in_halves(all, 20, &mut goes);
        assert!(is_in > 0 && not == bad[..1], "{is_in}, {not:?}");
        assert_eq!(in_halves(Vec::new(), 16, &mut |_| panic!("nothing to try")), (0, Vec::new()));
    }

    /// (@chunks-reviewer) What rests on an older copy keeps what came there since when another one goes in. What has come out wrong here doesn't: all of
    /// that is to go. Red with every cell in doubt named.
    #[test]
    fn what_came_out_wrong_rests_on_no_older_copy() {
        let t = trail(&[(ME, 100, 16.0)]);
        let all = t.at(Frame(900));
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        w.fetch_from(cell(0), A);
        assert!(w.doubt.contains(&cell(0)) && w.rest_on_older(&all, &ME).is_empty());
        w.newer.insert(cell(1), (None, Copied { hash: Hash([1; 32]), step: 80 }));
        assert!(w.rest_on_older(&all, &ME).is_empty(), "that one has come");
        w.doubt.insert(cell(1));
        w.handed.want(cell(-1), HostTime(0));
        w.handed.want(cell(5), HostTime(0));
        let beside = Old { beside: Some(Frame(800)), since: (Frame(800), Frame(805)), ..Old::default() };
        w.old_copies = [(cell(2), beside), (cell(3), Old::default())].into();
        let is = [(cell(-1), Frame(100)), (cell(1), Frame(100)), (cell(2), Frame(801))];
        assert_eq!(w.rest_on_older(&all, &ME), is.into(), "those where this player is, and what stands in");
    }

    /// (@chunks-reviewer) An older copy stood in for a place, and then the real one came from the file: nobody is told that the place began from
    /// the older one, and it is saved. If another older copy came, it is still known that the first was used. Red with the first one
    /// left standing beside the real place.
    #[test]
    fn nothing_stands_in_for_a_place_that_came_from_the_file() {
        let old = Old { beside: Some(Frame(800)), used: true, ..Old::default() };
        let mut w = Walking { old_copies: [1, 2, 3].map(|x| (cell(x), old)).into(), ..Walking::default() };
        w.came_from_file(&[], &[]);
        assert_eq!(w.old_copies.len(), 3);
        let stands = Stood { cell: cell(2), hash: Hash([1; 32]), step: 40 };
        w.came_from_file(&[(cell(1), false), (cell(2), false)], &[stands]);
        assert_eq!(w.old_copies.keys().copied().collect::<Vec<_>>(), [cell(2), cell(3)]);
        assert!(w.old_copies[&cell(2)].used);
    }

    /// (@chunks-reviewer) A crate flies into a place that only stands in, or out of it, and this player is far away before anybody has stated that:
    /// the place stays, or the crate would be gone, or there twice. Red with only that looked at which was seen of it so far.
    #[test]
    fn what_has_just_changed_doesn_t_go_as_a_stand_in() {
        let world = |crates: u32| {
            let c = pe_world::test_util::big_home(crates, 0, 0);
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(LineId(Hash([4; 32])), 5, blobs, Pos::ORIGIN, &c).unwrap().world
        };
        let (two, three) = (world(2), world(3));
        let new = three.store().objects().find(|x| !two.store().exists(*x)).expect("the third box");
        let c = three.places().cell(new).expect("it lies somewhere");
        let (two, three) = (two.snapshot(two.frame()), three.snapshot(three.frame()));
        let (two, three) = (two.cells_now(), three.cells_now());
        let was = Old { copy: Some((Frame(40), None)), stands: Some(two.hash_alone(&c)), ..Old::default() };
        assert!(two.nothing_smaller(&c) && was.is_as_it_stood(&c, &two) && !was.is_as_it_stood(&c, &three));
        let then = Old { stands: Some(three.hash_alone(&c)), ..was };
        assert!(!then.is_as_it_stood(&c, &two), "it flew out");
        assert!(!Old { stands: None, ..was }.is_as_it_stood(&c, &two), "nobody knows yet how it stood");
        assert!(!Old::default().is_as_it_stood(&c, &three), "nothing lay there");
    }

    /// However many cells stand in, the world is asked for its cells once for all of them. Red with each asked of the world by itself: a look
    /// comes four times a second, and a wide range has thousands of them.
    #[test]
    fn whatever_stands_in_the_world_is_asked_once() {
        let c = pe_world::test_util::big_home(3, 0, 0);
        let blobs = pe_world::BlobStore::default();
        let world = pe_world::preset::home::home_on(LineId(Hash([4; 32])), 5, blobs, Pos::ORIGIN, &c).unwrap().world;
        let world = world.snapshot(world.frame());
        let far = |x: i128| CellKey { level: ORDINARY - 3, c: [x, 5_000, 0] };
        let copy = Some((Frame(40), None));
        let stands = Some(world.hash_alone(&far(0)));
        let old: BTreeMap<CellKey, Old> = (0..60)
            .map(|x| (far(x), Old { beside: Some(Frame(800)), ..Old::default() }))
            .chain((60..90).map(|x| (far(x), Old { beside: Some(Frame(800)), copy, stands, ..Old::default() })))
            .collect();
        let before = pe_world::tree::taken();
        let stand = StandIns::in_world(&old, |_| true, Some(&world));
        assert_eq!(pe_world::tree::taken() - before, 1);
        assert!(old.keys().all(|c| stand.may_go(c) == Some(true)), "nothing lies there, as when they came");
        assert!(
            old.keys().all(|c| StandIns::in_world(&old, |_| true, None).may_go(c) == Some(false)),
            "without a world"
        );
    }

    /// Whether anything in a cube is in doubt is the same as going through all that is, on every level and on both sides of the origin. Red with only
    /// the next larger cube around each, and with the cube itself left out.
    #[test]
    fn what_is_in_doubt_in_a_cube_is_found_without_going_through_all() {
        let mut n = 88_172_645_463_325_252_u64;
        let mut next = |most: u64| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n % most
        };
        let mut found = [0; 2];
        for _ in 0..40 {
            let mut some = |level: i32| CellKey { level, c: [0; 3].map(|_| i128::from(next(12)) - 6) };
            let cells: BTreeSet<CellKey> = (0..6).map(|k| some(-6 + k)).collect();
            let doubts = Doubts::of(&cells);
            for level in -8..8 {
                // Those around each of them, too: by chance hardly any would be.
                let up = |c: &CellKey| CellKey { level, c: c.c.map(|v| v >> (level - c.level)) };
                let around = cells.iter().filter(|c| c.level <= level).map(up);
                for cube in (0..20).map(|_| some(level)).chain(around) {
                    let is = cells.iter().any(|c| lies_in(c, &cube));
                    assert_eq!(doubts.are_in(&cube), is, "{cube:?} of {cells:?}");
                    found[usize::from(is)] += 1;
                }
            }
        }
        assert!(found.iter().all(|n| *n > 1_000), "both kinds: {found:?}");
        assert!(!Doubts::of(&BTreeSet::new()).are_in(&cell(0)));
    }

    /// (@chunks-reviewer) What only stands in goes though it isn't saved, and nothing is noted of it: the file's copy isn't of the last save. One
    /// that somebody used or is in stays, and so does one that isn't as it stood when it came. A cube around one
    /// goes piece by piece. Red with it noted as any other: the older copy would count as the real place the next time.
    #[test]
    fn what_only_stands_in_goes_without_a_note() {
        let beside = Old { beside: Some(Frame(800)), ..Old::default() };
        let old: BTreeMap<CellKey, Old> = [
            (cell(1), beside),
            (cell(2), Old { used: true, ..beside }),
            (cell(3), Old { fresh: true, ..beside }),
            (cell(4), beside),
            (cell(5), beside),
            (cell(6), Old::default()),
        ]
        .into();
        let stand = StandIns::new(&old, |c| *c != cell(4), |c, _| *c != cell(5));
        let goes = [1, 2, 3, 4, 5, 6, 7].map(|x| stand.may_go(&cell(x)));
        assert_eq!(goes, [Some(true), Some(false), Some(false), Some(false), Some(false), None, None]);
        assert!(stand.are_in(&cell(1).parent()) && !stand.are_in(&cell(1)) && !stand.are_in(&cell(40).parent()));
        assert_eq!(
            stand.real(&[(cell(1), true), (cell(6), false), (cell(7), true)]),
            [(cell(6), false), (cell(7), true)]
        );
    }

    /// (@chunks-reviewer) This player begins a place from their own copy, and somebody who is gone had begun it from a newer one: they are asked for it
    /// once, and then it goes on as it is. Not while somebody hasn't answered, who may have it. Another newer one is asked for all the same, also one
    /// that was named after the question. Red with the same one looked for each time the place begins, and with silence taken for a no.
    #[test]
    fn a_newer_copy_that_nobody_has_is_asked_for_once() {
        let mut w = Walking::default();
        let copy = |step: u64| Copied { hash: Hash([step as u8; 32]), step };
        let (c, own) = (cell(0), Start::Copy { cell: cell(0), copy: copy(40) });
        w.began(&[own]);
        w.look_for_newer_than(&|_| Some(copy(30)));
        assert!(w.doubt.is_empty(), "an older one");
        w.look_for_newer_than(&|_| Some(copy(80)));
        assert_eq!((w.doubt.clone(), w.begun.len()), ([c].into(), 0));
        assert!(w.nobody_has_newer(c, false) && w.doubt.contains(&c), "somebody hasn't answered");
        assert!(w.nobody_has_newer(c, true) && w.doubt.is_empty());
        w.look_for_newer_than(&|_| Some(copy(80)));
        assert!(w.doubt.is_empty() && !w.nobody_has_newer(c, true), "not again");
        w.look_for_newer_than(&|_| Some(copy(90)));
        assert_eq!(w.doubt, [c].into());
        // It has come: a later doubt of the same cell is another matter.
        w.doubt.clear();
        assert!(!w.nobody_has_newer(c, true));
    }

    /// (@engine-architect) Two are in one place. This player keeps their own version, since the older copy came too late here; the other one got that copy in time and began from it. Whoever's doesn't count
    /// looks for the other one, so in the end both have the same; the one whose does looks for nothing. Of two as new as each other the one counts that was named first, as in `World::began`. Red with that
    /// copy named here as well, or with nothing said at all: both keep what they have.
    #[test]
    fn of_two_versions_of_a_place_only_one_is_left() {
        let (own_hash, x) = (Hash([7; 32]), Copied { hash: Hash([1; 32]), step: 1_360 });
        let (came, late) = (Frame(5_000), Frame(360));
        let cases = [
            (handed::Kept::AsNew, Frame(2_000), 3_000),
            (handed::Kept::AsNew, Frame(360), 1_360),
            // Right only since after they came: up to then it was theirs alone.
            (handed::Kept::AsNew, Frame(9_000), 6_000),
            (handed::Kept::Edited(2), Frame(2), 1_360),
        ];
        for (kept, right, step) in cases {
            let own = kept.goes_on_from(own_hash, (right, came), late, 1_000);
            assert_eq!(own, Copied { hash: own_hash, step }, "{kept:?}");
            for own_first in [true, false] {
                let (first, then) = if own_first { (own, x) } else { (x, own) };
                let counts = if then.step > first.step { then } else { first };
                let looks = |begun: Copied| {
                    let mut w = Walking::default();
                    w.began(&[Start::Copy { cell: cell(0), copy: begun }]);
                    w.look_for_newer_than(&|_| Some(counts));
                    w.doubt.contains(&cell(0))
                };
                assert_eq!((looks(own), looks(x)), (counts != own, counts == own), "{kept:?}, {own_first}");
            }
        }
    }

    /// Nobody has the newer copy of a cell, so it is asked for in parts, and then that is known of it and nothing is in doubt any more. If somebody says
    /// meanwhile that something in it is another, its parts are in doubt all the same. Red with a doubt for each part from the start: each of them is asked
    /// for in parts in its turn, down to the smallest cells, and the player has never all there is around them.
    #[test]
    fn a_newer_copy_of_a_cell_puts_nothing_smaller_in_doubt() {
        let copy = |step: u64| Copied { hash: Hash([step as u8; 32]), step };
        let c = CellKey { level: 0, c: [0; 3] };
        let looked_for = || {
            let mut w = Walking::default();
            w.began(&[Start::Copy { cell: c, copy: copy(40) }]);
            w.look_for_newer_than(&|_| Some(copy(80)));
            w
        };
        let mut w = looked_for();
        assert!(!w.take_apart(c, HostTime(0)));
        assert_eq!(w.doubt, [c].into());
        assert!(w.take_apart(c, HostTime(1)) && w.nobody_has_newer(c, true));
        assert!(w.doubt.is_empty(), "{:?}", w.doubt);

        for told_first in [false, true] {
            let mut w = looked_for();
            if told_first {
                w.may_be_old([c]);
                w.take_apart(c, HostTime(0));
            } else {
                w.take_apart(c, HostTime(0));
                w.may_be_old([c]);
            }
            assert_eq!(w.doubt.len(), 9, "told first: {told_first}");
        }
    }

    /// (@chunks-reviewer) Something goes into places that stand in while somebody is asked for a newer copy: that is only remembered. Once those have
    /// said that they have none, everybody is told, once, and nobody is asked for these places any more. Red with it told of at once, since the
    /// newer copy would go in after that, and with the asking left to go on.
    #[test]
    fn while_somebody_is_asked_a_use_is_only_remembered() {
        let t = trail(&[(A, 10, 2.5 * 32.0), (ME, 100, 16.0), (A, 500, 40.5 * 32.0)]);
        let all = t.at(Frame(900));
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        let since = (Frame(800), Frame(805));
        let beside =
            |copy, stands, fresh| Old { copy, stands, beside: Some(Frame(800)), since, fresh, ..Old::default() };
        let is = |n: u8| Some(Hash([n; 32]));
        // The one is empty, the other two are from a copy, and in the third something had waited for the place.
        let copy = Some((Frame(40), is(1)));
        w.old_copies = [(cell(2), beside(None, None, false)), (cell(-2), beside(copy, is(3), false))].into();
        w.old_copies.insert(cell(-3), beside(copy, None, true));
        let part = |f: u64, of: &[(i128, u8)]| -> Option<(Frame, Arc<dyn Part>)> {
            Some((Frame(f), Arc::new(Holds(of.iter().map(|&(c, h)| (cell(c), Hash([h; 32]))).collect()))))
        };
        let none = BTreeSet::new();
        w.look_at_old(&moment(&all, &[A], &[]), Frame(900), &|_| part(804, &[(-2, 3), (-3, 5)]), &[cell(-3)].into());
        assert_eq!((w.doubt.len(), w.starts.len()), (3, 0), "A may have a newer one of each");
        assert!(w.old_copies[&cell(-3)].fresh, "that state is from before it came");
        for c in [2, -2, -3] {
            w.handed.want(cell(c), HostTime(0));
        }
        let now = |_: Option<Frame>| part(810, &[(2, 9), (-2, 4), (-3, 5)]);
        w.look_at_old(&moment(&all, &[A], &[]), Frame(901), &now, &[cell(-3)].into());
        assert_eq!((w.starts.len(), w.counts.used), (0, 0), "nobody has said yet");
        assert!(w.old_copies.values().all(|o| o.used && !o.fresh), "{:?}", w.old_copies);
        w.stay_old(&[cell(2), cell(-3)], Frame(890));
        w.look_at_old(&moment(&all, &[A], &[]), Frame(902), &now, &none);
        let copied = Start::Copy { cell: cell(-3), copy: Copied { hash: Hash([1; 32]), step: 40 } };
        assert_eq!(w.take_starts(), [copied, Start::Empty { lowest: cell(2), size: [1; 3] }]);
        assert_eq!((w.doubt.clone(), w.counts.used), ([cell(-2)].into(), 2));
        assert_eq!(w.handed.wanted().copied().collect::<Vec<_>>(), [cell(-2)]);
        // One is told of while it is still asked for, since somebody comes there who is given it.
        w.begin_old(&[cell(-2)], 0);
        assert!(w.doubt.is_empty() && w.handed.is_idle() && w.old_copies.is_empty());
        w.look_at_old(&moment(&all, &[A], &[]), Frame(903), &now, &none);
        assert_eq!((w.take_starts().len(), w.counts.used), (1, 2), "once each");
    }

    /// What is empty goes out in as few boxes as there are sides, and none twice. Red with each cell by itself.
    #[test]
    fn empty_places_are_told_of_in_boxes() {
        let empty = |c: [i128; 3], size: [u32; 3]| Start::Empty { lowest: CellKey { level: ORDINARY, c }, size };
        let copy = Start::Copy { cell: cell(9), copy: Copied { hash: Hash([1; 32]), step: 5 } };
        let side: Vec<Start> = (0..25).map(|i| empty([7, i % 5 - 2, i / 5 - 2], [1; 3])).collect();
        let mut all = side.clone();
        all.extend([copy, empty([20, 0, 0], [1; 3])]);
        assert_eq!(in_boxes(all), [copy, empty([7, -2, -2], [1, 5, 5]), empty([20, 0, 0], [1; 3])]);
        let long: Vec<Start> = (0..40).map(|x| empty([x, 0, 0], [1; 3])).collect();
        let widest = pe_world::presence::WIDEST;
        let of = |s: &Start| if let Start::Empty { size, .. } = s { size[0] } else { 0 };
        let got = in_boxes(long);
        assert!(got.iter().all(|s| of(s) <= widest) && got.iter().map(of).sum::<u32>() == 40);
    }

    /// Nobody had these when they were asked for at 900. Whoever comes there after that is asked once more before this player's own goes in,
    /// and has it if they say nothing. Red with what was heard at 900 taken as good for ever.
    #[test]
    fn what_was_nobodys_is_asked_for_again_once_somebody_came_there() {
        let t = trail(&[(A, 10, 20.5 * 32.0), (B, 10, 5.5 * 32.0), (A, 1_000, 16.0)]);
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        w.mine = [0, 5, 30].map(|c| (cell(c), Frame(900))).into();
        let now = |s: f64| HostTime((s * 1e9) as i64);
        assert!(w.knows_own(&ME, Frame(999), now(0.0)));
        assert!(!w.knows_own(&ME, Frame(1_500), now(0.0)));
        assert_eq!([0, 5, 30].map(|c| w.is_nobodys(&cell(c))), [false, true, true], "B had been there all the time");
        assert!(!w.knows_own(&ME, Frame(1_500), now(4.9)) && w.knows_own(&ME, Frame(1_500), now(5.1)));
        assert!(!w.is_nobodys(&cell(0)));
        // They answer that they haven't got it as of 1,400.
        w.mine.insert(cell(0), Frame(1_400));
        assert!(w.knows_own(&ME, Frame(1_500), now(6.0)) && w.is_nobodys(&cell(0)));
    }

    /// (Case 44, 727, @world-chunks) A place that is a guess is here all the same, and so is one with nothing in it. One that is on its way isn't, though something lies in it already. Red with that one
    /// counted, and with a guess left out.
    #[test]
    fn a_place_on_its_way_isn_t_here_whatever_lies_in_it() {
        use pe_world::here::{CellState, Known};
        let known = |state: CellState| Known { state, within: false };
        let whole = known(CellState::Whole { since: Frame(5) });
        let w = pe_world::preset::ball_pit_with(1, pe_world::BlobStore::default(), Pos::ORIGIN, 3);
        let (floor, place) = {
            let places = w.places();
            let small = |c: &CellKey| c.level < pe_world::walk::ALL_FROM;
            let mut all = w.store().objects().filter_map(|x| Some((x, places.cell(x).filter(small)?)));
            all.next().expect("something lies in a small place")
        };
        let mut here = pe_world::here::Here::only_from(pe_world::walk::ALL_FROM);
        let [empty, missing] =
            [1_000, 2_000].map(|by| CellKey { c: [place.c[0] + by, place.c[1], place.c[2]], ..place });
        here.set(empty, whole);
        for (what, state, is) in [("it is whole", whole, true), ("it is on its way", known(CellState::Coming), false)] {
            here.set(place, state);
            let mut w = w.clone();
            w.set_here(here.clone());
            for guess in [false, true] {
                if guess {
                    w.open_cells([place].into(), Frame(5));
                }
                assert!(w.store().exists(floor));
                let all = [place, empty, missing].map(|c| w.snapshot(Frame(9)).holds_cell(&c));
                assert_eq!(all, [is, true, false], "{what}, a guess: {guess}");
            }
        }
    }

    /// (@chunks-reviewer) A place is a guess and was to be taken from A, and nobody gives it. It goes on as it is, and then A isn't preferred any more: the next rounds count, and the guess ends. Red with A
    /// still preferred: no round ever counted.
    #[test]
    fn a_guess_that_was_to_come_from_somebody_ends_once_nobody_gave_it() {
        let mut w = Walking::default();
        w.fetch_from(cell(1), A);
        w.guesses.insert(cell(1), Guess { had: vec![A], waits: true, ..Guess::default() });
        assert!(!w.guess_stays(&cell(1), false), "it is A's to give");
        w.nobody_has(cell(1), HostTime(0));
        w.go_on_as_they_are(&[cell(1)]);
        assert!(!w.is_looked_for(&cell(1)) && w.doubt.is_empty() && w.prefer.is_empty());
        for round in 1..=GUESS_ROUNDS {
            w.cell_may_be_old(cell(1));
            w.guesses.get_mut(&cell(1)).expect("a guess").waits = true;
            assert!(w.guess_stays(&cell(1), false), "round {round}");
            assert_eq!(w.guesses[&cell(1)].in_vain, round);
        }
    }

    /// (Case 45, batch 1232, games 3 and 4) This player and A are in a place that is a guess here. A has it for certain eleven seconds after that, and a second and a half later nobody hears A any more: it was asked for in
    /// between. Whenever it is, for the first half minute; after that it is asked for less and less. Red with each pause twice as long from the start: asked after ten seconds and after eighteen.
    #[test]
    fn a_new_guess_is_asked_for_every_two_seconds_at_least() {
        let t = trail(&[(A, 10, 1.5 * 32.0), (ME, 20, 1.5 * 32.0)]);
        let (all, linked) = (t.at(Frame(900)), [A]);
        let (mut w, mut asked) = (Walking::default(), Vec::new());
        for tenths in 0..1_800_i64 {
            let s = Step { now: HostTime(tenths * 100_000_000), ..moment(&all, &linked, &[]) };
            w.doubt_guesses(&s, &[(cell(1), Frame(800))]);
            if w.doubt.contains(&cell(1)) {
                asked.push(tenths);
                // A hasn't got it for certain either.
                assert!(w.guess_stays(&cell(1), false));
            }
        }
        assert_eq!(asked[..4], [30, 40, 60, 80], "in tenths of a second");
        let pauses: Vec<i64> = asked.windows(2).filter(|a| a[0] < 300).map(|a| a[1] - a[0]).collect();
        assert!(pauses.len() > 10 && pauses.iter().all(|p| *p <= 20), "{asked:?}");
        assert!(asked.iter().any(|at| (110..=125).contains(at)), "{asked:?}");
        let later: Vec<i64> = asked.windows(2).filter(|a| a[0] >= 330).map(|a| a[1] - a[0]).collect();
        assert!(later.windows(2).all(|p| p[1] >= p[0]) && later.last().is_some_and(|p| *p == 300), "{asked:?}");
    }

    /// An entry that comes late says that a place of this player's own had begun with somebody else before they went on: it is theirs, and
    /// is asked for. Once nothing can come any more it isn't looked at. Red without that.
    #[test]
    fn what_had_begun_with_somebody_else_is_theirs_however_late_it_is_told() {
        let mut w = Walking::default();
        let large = CellKey { level: ORDINARY + 1, c: [4, 0, 0] };
        w.put_in(
            (Frame(100), Frame(500)),
            vec![Lack { cell: cell(1), within: false }, Lack { cell: large, within: true }],
            Some(Box::new(7)),
        );
        w.changed_from(Frame(501));
        assert_eq!(w.asks_begun(Frame(400)), None);
        w.changed_from(Frame(499));
        assert_eq!(w.asks_begun(Frame(600)), Some((Frame(100), Frame(500))));
        let (theirs, kept) = w.begun(&[cell(1), cell(2), cell(9)]);
        assert!(theirs == [cell(1), cell(9)] && kept.is_some(), "how it was goes to the others");
        assert_eq!(w.doubt, [cell(1), cell(9)].into());
        assert_eq!(w.asks_begun(Frame(499)), None, "once");
        w.changed_from(Frame(400));
        assert!(w.asks_begun(Frame(500)).is_some() && w.asks_begun(Frame(500)).is_none());
        w.changed_from(Frame(400));
        assert_eq!(w.asks_begun(Frame(500)), None, "all of that has settled");
    }

    /// Whoever isn't one with this side yet isn't asked for anything, though they were the last ones there.
    #[test]
    fn nobody_is_asked_who_is_still_apart() {
        let (all, w) = (Presences::default(), Walking::default());
        let last = || Whom { state: vec![A], told: vec![B] };
        assert_eq!(w.whom(&moment(&all, &[B, A], &[]), &cell(20), last()), [A, B]);
        assert_eq!(w.whom(&moment(&all, &[B, A], &[A]), &cell(20), last()), [B]);
        assert!(w.whom(&moment(&all, &[A], &[A]), &cell(20), last()).is_empty());
    }

    /// A cube that came as of a later frame than an action that came after it is asked for once more; one that came as of an earlier one
    /// isn't, for that action was stepped with it. Whoever gave it is asked first, but for one that somebody else is known to have otherwise. Red
    /// without that, and with everything asked for again; and with nobody to ask first: if its giver doubts it too, nobody has it then, and it is worked
    /// out again from an older copy.
    #[test]
    fn what_came_before_a_late_action_from_before_it_is_asked_for_again() {
        let mut w = Walking { read: Frame(900), ..Walking::default() };
        let one = |x| Lack { cell: cell(x), within: false };
        w.came_at = [(Frame(1_000), A, vec![one(1), one(2)]), (Frame(980), B, vec![one(3)])].into();
        w.changed_from(Frame(1_000));
        assert!(w.doubt.is_empty() && w.came_at.len() == 2);
        w.prefer.insert(cell(2), B);
        w.changed_from(Frame(990));
        assert_eq!((w.doubt.clone(), w.counts().again), ([cell(1), cell(2)].into(), 2));
        assert_eq!(w.prefer, [(cell(1), A), (cell(2), B)].into());
        assert_eq!((w.came_at.len(), w.read), (1, Frame(900)));
    }

    /// Whoever gave a cube says that it is another now: it is asked for again, of them first, or only the cell in it that they name. What
    /// didn't come from them stays, whatever they say. Red without that, and with everybody believed.
    #[test]
    fn what_its_giver_says_has_changed_is_asked_for_again() {
        let mut w = Walking::default();
        let large = CellKey { level: ORDINARY + 1, c: [4, 0, 0] };
        let cubes = vec![Lack { cell: cell(1), within: false }, Lack { cell: large, within: true }];
        w.came_at = [(Frame(1_000), A, cubes)].into();
        w.hear_changed(&B, vec![cell(1), large]);
        w.hear_changed(&A, vec![cell(2), cell(10)]);
        assert!(w.doubt.is_empty() && w.prefer.is_empty(), "{:?}", w.doubt);
        w.hear_changed(&A, vec![cell(1), cell(9)]);
        assert_eq!(w.doubt, [cell(1), cell(9)].into());
        assert_eq!((w.prefer.clone(), w.counts().told), ([(cell(1), A), (cell(9), A)].into(), 2));
    }

    /// For any cells and cubes it is as if each cell had been held against each cube, on both sides of the origin and up to the cube of everything. Red with the cubes
    /// taken that stand for themselves alone, and without the larger ones.
    #[test]
    fn those_in_cubes_are_found_as_if_each_was_held_against_each() {
        let mut n = 0x9e37_79b9_7f4a_7c15u64;
        let mut dice = |of: u64| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n % of
        };
        let mut found = [0u64; 3];
        for _ in 0..2_000 {
            let mut one = || {
                let level = ORDINARY - 3 + dice(8) as i32;
                let far = 256i128 >> (level - ORDINARY + 3);
                CellKey { level, c: [0; 3].map(|_| dice(2 * far as u64) as i128 - far) }
            };
            let cells: Vec<CellKey> = (0..40).map(|_| one()).collect();
            let mut cubes: Vec<Lack> = (0..60).map(|i| Lack { cell: one(), within: i % 2 == 0 }).collect();
            cubes.extend((0..6).map(|i| Lack { cell: cells[i * 5], within: false }));
            if dice(20) == 0 {
                cubes.push(Lack { cell: EVERYTHING, within: true });
            }
            let same = |c: &CellKey| cubes.iter().any(|t| t.cell == *c);
            let is = |c: &CellKey| cubes.iter().any(|t| t.cell == *c || t.within && lies_in(c, &t.cell));
            let want: Vec<CellKey> = cells.iter().filter(|c| is(c)).copied().collect();
            assert_eq!(those_in(&cells, cubes.iter().copied()), want);
            for c in &cells {
                found[if same(c) { 2 } else { usize::from(is(c)) }] += 1;
            }
        }
        println!("{found:?}");
        assert!(found.iter().all(|n| *n > 1_000), "it tests nothing: {found:?}");
    }

    /// 500 cells of which somebody says that they are others now, and 50,000 cubes that came from them. Prints how long it takes, and each against each before.
    #[test]
    #[ignore = "it measures"]
    fn what_it_costs_to_hear_what_changed() {
        let at = |i: i128, level| CellKey { level, c: [i % 40, i / 40 % 40, i / 1_600] };
        let cubes: Vec<Lack> = (0..50_000).map(|i| Lack { cell: at(i, ORDINARY - 2), within: i % 10 == 0 }).collect();
        let cells: Vec<CellKey> = (0..500).map(|i| at(1_000_000 + 7 * i, ORDINARY - 3)).collect();
        let begun = Instant::now();
        let new = those_in(&cells, cubes.iter().copied()).len();
        let took = begun.elapsed();
        let begun = Instant::now();
        let old =
            cells.iter().filter(|c| cubes.iter().any(|t| t.cell == **c || t.within && lies_in(c, &t.cell))).count();
        println!("500 cells, 50,000 cubes: {new} in {took:?}; each against each: {old} in {:?}", begun.elapsed());
        assert_eq!(new, old);
    }

    /// C was silent, and an action of theirs is here and not yet at A, who gives a cell as of a later frame and says "the same" when asked
    /// again. That counts only once A has the action too. Red with A's word taken from before that.
    #[test]
    fn the_same_counts_only_from_whoever_has_the_late_action_too() {
        let mut w = Walking::default();
        let ms = |t: i64| HostTime(t * 1_000_000);
        w.compare(&[cell(1), cell(2)], false, ms(0));
        w.ask_unlike(ms(1_000));
        assert!(w.doubt.is_empty(), "not at once");
        for t in [2_000, 4_000, 6_000] {
            w.ask_unlike(ms(t));
            assert_eq!(w.doubt, [cell(1), cell(2)].into(), "{t} ms");
            // The answer: the same, and still without it.
            w.doubt.clear();
            w.compare(&[cell(1), cell(2)], false, ms(t));
        }
        w.compare(&[cell(1)], true, ms(6_500));
        w.ask_unlike(ms(8_000));
        assert_eq!(w.doubt, [cell(2)].into());
        w.doubt.clear();
        w.ask_unlike(ms(60_000));
        assert!(w.doubt.is_empty() && w.unlike.is_empty(), "one who never gets it isn't asked for good");
    }

    /// (`988p1`) A place came with other actions, and is asked for in parts by the time it is due. The parts come, the same and with the same actions, and the place itself never does: only this player has it. It is not
    /// asked for again in every tick then. Red with what is due staying so until it comes itself.
    #[test]
    fn a_place_that_comes_in_parts_is_asked_for_again_only_once() {
        let mut w = Walking::default();
        let ms = |t: i64| HostTime(t * 1_000_000);
        w.compare(&[cell(1)], false, ms(0));
        w.apart.insert(cell(1), ms(600_000));
        w.ask_unlike(ms(2_000));
        let parts: Vec<CellKey> = (0..8).filter_map(|n| cube_at(&cell(1), n)).collect();
        assert!(
            parts.len() == 8 && parts.iter().all(|c| w.doubt.contains(c)),
            "each of them is asked for: {:?}",
            w.doubt
        );
        w.doubt.clear();
        w.compare(&parts, true, ms(2_050));
        for t in (2_066..20_000).step_by(16) {
            w.ask_unlike(ms(t));
            assert!(w.doubt.is_empty(), "again after {t} ms: {:?}", w.doubt);
        }
        // One of the parts came with other actions still: that one goes on.
        w.compare(&parts[..1], false, ms(20_000));
        w.ask_unlike(ms(22_000));
        assert_eq!(w.doubt, [parts[0]].into());
    }

    /// A stands two cells away, beside this player's range, so nobody tells this player what happens there. What came of it as of
    /// a frame is asked for again once there is a newer one to ask for, and until then not with every look, however old it is by
    /// now. The same for a cube around it, and for the cell next door, where A was before this player was told of it. Where they are
    /// only about to be, it may be two seconds older than the newest. Red with the present counted, here or there, and with nothing
    /// asked for again.
    #[test]
    fn what_came_as_of_the_newest_frame_is_not_asked_for_again() {
        // I came next to cell 1 at frame 500, and have been told of that one since then.
        let t = trail(&[(ME, 10, 8.5 * 32.0), (A, 10, 2.5 * 32.0), (ME, 500, 16.0)]);
        let (present, none, doubt) = (Frame(900), BTreeMap::new(), BTreeSet::new());
        let place = Place { at: at(16.0), velocity: Offset([0.0; 3]), all: t.at(present), fresh: 0 };
        let about_to_be = Place { at: place.at, velocity: place.velocity, all: place.all.clone(), fresh: 120 };
        let doubts_at = |place: &Place, came: u64, newest: u64| {
            let (apart, doubt) = (&none, &Doubts::of(&doubt));
            let by = By {
                me: ME,
                takes: 0.1,
                present,
                as_of: Frame(newest),
                trail: &t,
                far: &[],
                alone: &[],
                apart,
                doubt,
                own: None,
            };
            let now = place.now(&by).expect("I am somewhere");
            let cube = CellKey { level: ORDINARY + 1, c: [1, 0, 0] };
            (now.doubts(&cell(2), Frame(came)), now.doubts_in(&cube, Frame(came)), now.doubts(&cell(1), Frame(came)))
        };
        let doubts = |came, newest| doubts_at(&place, came, newest);
        assert_eq!(doubts(700, 700), (false, false, false), "as new as it can be");
        assert_eq!(doubts(700, 820), (true, true, false), "there is a newer one; cell 1 is told of");
        assert_eq!(doubts(820, 820), (false, false, false));
        assert_eq!((doubts(400, 400).2, doubts(400, 520).2), (false, true), "from before I was told of cell 1");
        assert_eq!(
            doubts_at(&about_to_be, 700, 820),
            (false, false, false),
            "new enough to go there, 3.3 s ago or not"
        );
        assert_eq!(doubts_at(&about_to_be, 699, 820), (true, true, false));
    }

    /// (The games without a limit of batch 1437) Whoever is everywhere, and has been all along, has no old cell, but by what is known of cubes each of them may have something old in it: so both are asked of
    /// more and more cubes, down to the smallest there are. A look ends all the same, after the few thousand cells around the player, and still finds what is in doubt far from them. Red with every
    /// cell wanted, and with what is in doubt far away left out.
    #[test]
    fn a_look_ends_for_whoever_is_everywhere() {
        struct Counts<'a>(&'a Now<'a>, std::cell::Cell<usize>);
        impl Sees for Counts<'_> {
            fn wants(&self, cell: &CellKey) -> bool {
                self.1.set(self.1.get() + 1);
                assert!(self.1.get() < 50_000, "it goes down to {cell:?}");
                self.0.wants(cell)
            }
            fn zone(&self) -> &Zone {
                self.0.zone()
            }
            fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
                self.0.doubts(cell, since)
            }
            fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
                self.0.doubts_in(cube, since)
            }
            fn apart(&self, cube: &CellKey) -> bool {
                self.0.apart(cube)
            }
        }
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::All, members: vec![ME, A] });
        let (present, none) = (Frame(900), BTreeMap::new());
        // By the world they went on at 500, as after a return. The trail knows of no time in which they were gone.
        let mut all = t.at(present);
        all.leave(&ME);
        all.sign(ME, Centres::of(at(16.0), ORDINARY).expect("a place"), true, Frame(500), 60).expect("they are there");
        let place = Place { at: at(16.0), velocity: Offset([0.0; 3]), all, fresh: 0 };
        let top = CellKey { level: pe_world::walk::ALL_FROM - 1, c: [0; 3] };
        let far = cell(9);
        for in_doubt in [vec![], vec![far]] {
            let mut world = pe_world::World::new(1, pe_world::BlobStore::default());
            world.set_here(pe_world::here::Here::of_whole([top], 1, Frame(100)));
            let doubt: BTreeSet<CellKey> = in_doubt.iter().copied().collect();
            let (apart, doubt) = (&none, &Doubts::of(&doubt));
            let by = By {
                me: ME,
                takes: 0.1,
                present,
                as_of: present,
                trail: &t,
                far: &[],
                alone: &[],
                apart,
                doubt,
                own: None,
            };
            let now = place.now(&by).expect("I am somewhere");
            assert!(place.all.range(&ME).expect("I am there").is_everywhere());
            let smallest = CellKey { level: -40, c: [1 << 44; 3] };
            assert!(
                [top, smallest].iter().all(|c| now.doubts_in(c, Frame(100)) && !now.doubts(c, Frame(100))),
                "it tests nothing: {:?}",
                [top, smallest].map(|c| (now.doubts_in(&c, Frame(100)), now.doubts(&c, Frame(100))))
            );
            let sees = Counts(&now, std::cell::Cell::new(0));
            let asks: Vec<CellKey> = world.lacks(&sees, MOST).into_iter().map(|a| a.cell).collect();
            assert_eq!(asks, in_doubt, "after {} cells", sees.1.get());
        }
    }

    /// (@chunks-reviewer) What is in doubt so far away that a look doesn't get there is asked for by name, and nothing that a look finds is. Red with none of them named.
    #[test]
    fn what_is_in_doubt_very_far_away_is_asked_for_by_name() {
        let zone = near(at(16.0)).expect("a place");
        let small = CellKey { level: ORDINARY - 2, c: [1 << 40, 0, 0] };
        let doubt = [cell(1), cell(9), cell(1 << 30), cell(-(1 << 30)), small].into();
        let far = far_in(&doubt, &zone);
        assert_eq!(far, [cell(1 << 30), cell(-(1 << 30)), small]);
    }

    /// (@physics-2) A place that is in doubt without what lies in it is asked for alone, and the smaller ones in it only where they are in doubt themselves. One that is in doubt with all in it is asked for so. Red with
    /// every place asked for with all in it: whoever stands there is the only one who has all of that.
    #[test]
    fn a_place_in_doubt_by_itself_is_asked_for_without_what_lies_in_it() {
        // They take part in smaller things than the place is for.
        let mut t = trail(&[(A, 10, 80.0)]);
        let centres = Centres::of(at(16.0), ORDINARY - 2).expect("a place");
        t.add(Frame(10), 2, Event::Signed { who: ME, centres, jumps: true });
        let (present, none) = (Frame(900), BTreeMap::new());
        let place = Place { at: at(16.0), velocity: Offset([0.0; 3]), all: t.at(present), fresh: 0 };
        let whole = pe_world::here::Known { state: pe_world::here::CellState::Whole { since: present }, within: true };
        let mut world = pe_world::World::new(1, pe_world::BlobStore::default());
        world.set_here(pe_world::here::Here::of_whole(
            [CellKey { level: pe_world::walk::ALL_FROM - 1, c: [0; 3] }],
            1,
            present,
        ));
        assert_eq!(world.here().known(&cell(1)), Some(whole));
        let asks = |alone: &[CellKey], with_all: &[CellKey]| {
            let mut w = Walking::default();
            alone.iter().for_each(|c| w.cell_may_be_old(*c));
            w.may_be_old(with_all.iter().copied());
            let (apart, doubt) = (&none, &Doubts::of(&w.doubt).with_alone(&w.alone_in_doubt));
            let by = By {
                me: ME,
                takes: 0.1,
                present,
                as_of: present,
                trail: &t,
                far: &[],
                alone: &[],
                apart,
                doubt,
                own: None,
            };
            let asks = world.lacks(&place.now(&by).expect("I am somewhere"), MOST);
            asks.into_iter().map(|a| (a.cell, a.within)).collect::<Vec<_>>()
        };
        let small = CellKey { level: ORDINARY - 1, c: [2, 0, 0] };
        assert_eq!(asks(&[], &[]), [], "nothing is in doubt");
        assert_eq!(asks(&[], &[cell(1)]), [(cell(1), true)]);
        assert_eq!(asks(&[cell(1)], &[]), [(cell(1), false)]);
        assert_eq!(asks(&[cell(1), small], &[]), [(cell(1), false), (small, false)]);
    }

    /// A look goes over the same places several times. Each question is worked out once, and the answer is the one that it has by itself, in whatever order they are
    /// asked: of a cell alone, of a cube with all in it, and by which frame. Red with the frame, or whether all in it is meant, left out of what is kept.
    #[test]
    fn a_look_works_each_question_out_once() {
        let t = trail(&[(ME, 10, 8.5 * 32.0), (A, 10, 2.5 * 32.0), (ME, 500, 16.0), (A, 700, 5.5 * 32.0)]);
        let (present, none, doubt) = (Frame(900), BTreeMap::new(), BTreeSet::new());
        let place = Place { at: at(16.0), velocity: Offset([0.0; 3]), all: t.at(present), fresh: 0 };
        let (apart, doubt) = (&none, &Doubts::of(&doubt));
        let by = By {
            me: ME,
            takes: 0.1,
            present,
            as_of: present,
            trail: &t,
            far: &[],
            alone: &[],
            apart,
            doubt,
            own: None,
        };
        let cubes = (-3..3).flat_map(|up| (-2..9).map(move |x| CellKey { level: ORDINARY + up, c: [x, 0, 0] }));
        let mut all: Vec<(CellKey, Frame, bool)> = cubes
            .flat_map(|c| [450, 650, 850].map(|f| [false, true].map(|within| (c, Frame(f), within))))
            .flatten()
            .collect();
        let alone = |(c, f, within): &(CellKey, Frame, bool)| {
            let untold = t.untold(&ME, &place.all, present);
            if *within { untold.is_old_in(c, *f) } else { t.is_old(c, &ME, &place.all, (*f, present)) }
        };
        for order in ["as they are", "from the back"] {
            let now = place.now(&by).expect("I am somewhere");
            let ask = |(c, f, within): &(CellKey, Frame, bool)| {
                if *within { now.doubts_in(c, *f) } else { now.doubts(c, *f) }
            };
            for _ in 0..3 {
                all.iter().for_each(|of| assert_eq!(ask(of), alone(of), "{order}: {of:?}"));
            }
            assert_eq!(now.asked.borrow().len(), all.len(), "{order}");
            all.reverse();
        }
        // Or it tests nothing.
        let is: BTreeMap<_, bool> = all.iter().map(|of| (*of, alone(of))).collect();
        assert!(is.iter().any(|((c, f, within), old)| !within && is[&(*c, *f, true)] != *old));
        assert!(is.iter().any(|((c, f, within), old)| *f == Frame(450) && is[&(*c, Frame(850), *within)] != *old));
    }

    /// (Case 44, @engine-architect) Somebody's own return isn't in yet: until it is, nobody can know that nobody has a place, and none goes on from what this player had before. Not if they aren't linked any more:
    /// whoever is gone never says anything. Nor for a place of which this player had nothing before the return: whoever comes there would stand in none for minutes (@chunks-reviewer). Red with only those
    /// counted who are one with this side: then nobody had it, as nobody was asked. And red with every place waited for.
    #[test]
    fn whoever_still_puts_it_together_is_waited_for() {
        let t = trail(&[(ME, 10, 16.0)]);
        let all = t.at(Frame(900));
        for (linked, apart, waits) in
            [(vec![A, B], vec![B], true), (vec![A], vec![B], false), (vec![A, B], vec![], false)]
        {
            let s = moment(&all, &linked, &apart);
            let is = [true, false].map(|had| waits_for_others(&s, had));
            assert_eq!(is, [waits, false], "{linked:?}, {apart:?}");
        }
    }

    /// Somebody who never answers is waited for ten seconds from when they first said nothing (@chunks-reviewer), and for a minute if they are
    /// there themselves. Whoever is known to be over isn't waited for. Red with no end to either wait: then a place that nobody has never begins, nor one whose player never says a word of
    /// it, and nothing settles; and red with those who are in it waited for no longer than anybody: they have what is there.
    #[test]
    fn whoever_never_answers_is_waited_for_ten_seconds_or_a_minute_if_they_are_there() {
        // A stands in cell 5, far from cell 1.
        let t = trail(&[(ME, 10, 16.0), (A, 10, 5.5 * 32.0)]);
        let (all, linked, since) = (t.at(Frame(900)), [A], HostTime(3_500_000_000));
        let mut w = Walking::default();
        let waited = |w: &Walking, after: Duration| {
            let s = Step { now: since.plus(after), ..moment(&all, &linked, &[]) };
            [1, 5].map(|x| w.is_waited_for(&s, &A, since, &cell(x)))
        };
        let (soon, late) = (Duration::from_millis(9_900), Duration::from_millis(10_100));
        assert_eq!(waited(&w, soon), [true, true]);
        assert_eq!(waited(&w, late), [false, true], "they are in cell 5");
        assert_eq!([59_900, 60_100].map(|ms| waited(&w, Duration::from_millis(ms))), [[false, true], [false, false]]);
        w.over.insert(A);
        assert_eq!(waited(&w, soon), [false, false]);
    }

    /// (@chunks-reviewer) Whose return isn't in has the world of before, also while the one with everybody's actions is still on its way in: then whoever asks gets nothing as certain, those who come
    /// back too. Whoever is leaving still gives it. Red with only the return counted, and with only those counted who aren't put together with this player: they may be by the actions alone, long before this one's
    /// return is in (@diverge-eng, @engine-architect).
    #[test]
    fn the_world_of_before_ends_as_the_new_one_is_in() {
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 10, 1.5 * 32.0), (B, 10, 1.5 * 32.0)]);
        let (all, linked) = (t.at(Frame(900)), [A, B]);
        let old = |waits: bool, comes_back: bool, leaves: bool, returns: &[MemberKey]| {
            let mut w = Walking::default();
            w.wait(waits);
            w.is_coming_back(comes_back);
            w.is_leaving(leaves);
            w.has_the_world_of_before(&moment(&all, &linked, returns))
        };
        assert!(!old(false, false, false, &[]));
        assert!(old(false, false, false, &[B]));
        assert!(old(true, false, false, &[B]));
        assert!(old(true, false, false, &[]), "all count as put together already");
        assert!(old(false, true, false, &[]), "and so they may while it is still worked out");
        let leaves = [old(true, false, true, &[]), old(false, true, true, &[]), old(false, false, true, &[B])];
        assert_eq!(leaves, [false; 3], "nobody could ask them later");
    }

    /// (Conditions 3 and 5, `1339p2`; @engine-architect, @world-model) B came back and has gone, with all they did in here. Nothing can settle with it before A has what this player has, so A gets it for certain. As long as something of B's
    /// is held back, or they are still there and don't fit yet, it is the world of before. Red with whoever is on the list counted.
    #[test]
    fn whoever_has_gone_with_all_is_no_return_that_is_still_to_come() {
        use pe_seams::holding::HeldBack;
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 10, 1.5 * 32.0)]);
        let (all, linked) = (t.at(Frame(900)), [A]);
        let held = |who, again, count| {
            let (anew, old, first) = (None, None, None);
            HeldBack { who, again, anew, old, out: false, left: false, count, first }
        };
        let is_old = |held: &[HeldBack], gone: &[MemberKey]| {
            let returns = still_apart(held, gone);
            Walking::default().has_the_world_of_before(&moment(&all, &linked, &returns))
        };
        let b = [held(B, Some(Some(Frame(800))), 0)];
        assert!(is_old(&b, &[]), "they are still there, and nothing of theirs fits yet");
        assert!(!is_old(&b, &[B]), "they have gone, and all of it is in");
        assert!(is_old(&[held(B, Some(Some(Frame(800))), 3)], &[]), "something is still to go in");
        assert!(is_old(&[held(A, Some(Some(Frame(800))), 0), b[0]], &[B]), "somebody else's isn't in");
        assert!(!is_old(&[held(B, None, 2)], &[]), "only an old game of theirs");
    }

    /// (Case 45, `l45-1175a`) B's return is in, and this player's isn't: what B has is right and stays, and so does what A has, who was on this side. Whoever has nothing there still gets a guess, and
    /// so does whoever only came later, but for what is about to be fetched here. All count as put together by the actions alone, or don't yet. Red with only what is fetched kept: everything B had
    /// right was a guess three seconds after their return.
    #[test]
    fn whoever_was_on_a_side_keeps_theirs_while_the_world_of_before_is_here() {
        let came = MemberKey([4; 32]);
        let places = [(ME, 10, 1.5 * 32.0), (A, 10, 1.5 * 32.0), (B, 10, 1.5 * 32.0), (came, 600, 1.5 * 32.0)];
        let t = trail(&places);
        let (all, linked) = (t.at(Frame(900)), [A, B, came]);
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        let ask = |c: i128, have: bool| CellAsk { cell: cell(c), within: false, have: have.then_some(Hash([1; 32])) };
        let keeps = |w: &Walking, returns: &[MemberKey], who: MemberKey, a: CellAsk| {
            w.keeps_theirs(&moment(&all, &linked, returns), &who, &a)
        };
        assert!(keeps(&w, &[B], B, ask(1, true)), "before it is planned");
        w.is_put_together_with([B].into_iter(), Frame(300));
        w.are_to_be_fetched(Some((1, &BTreeSet::from([cell(2)]))));
        for returns in [&[][..], &[B]] {
            assert_eq!([A, B, came].map(|m| keeps(&w, returns, m, ask(1, true))), [true, true, false]);
            assert_eq!([A, B, came].map(|m| keeps(&w, returns, m, ask(1, false))), [false; 3], "they need a floor");
            assert_eq!([A, B, came].map(|m| keeps(&w, returns, m, ask(2, true))), [true; 3]);
        }
    }

    /// (@chunks-reviewer) Somebody got a place as a guess, and all count as put together with this player, whose own return isn't in yet. Nobody is told that they can have it for certain, and it stays known who has
    /// it as one, for the plan of that return. Once it is in they are told, once. Red with only those counted who aren't put together yet: they were told in every tick, and the list was gone.
    #[test]
    fn a_guess_that_was_given_is_known_until_the_own_return_is_in() {
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 10, 1.5 * 32.0)]);
        let (all, linked) = (t.at(Frame(900)), [A]);
        let s = moment(&all, &linked, &[]);
        type Set = fn(&mut Walking, bool);
        let sets: [Set; 2] = [|w, on| w.is_coming_back(on), |w, on| w.wait(on)];
        for set in sets {
            let mut w = Walking::default();
            w.gave_guesses.entry(A).or_default().add(&CellAsk { cell: cell(2), within: false, have: None });
            let told = |w: &mut Walking| w.guesses_no_more(&s).into_keys().collect::<Vec<_>>();
            set(&mut w, true);
            assert_eq!([told(&mut w), told(&mut w)], [vec![], vec![]]);
            assert!(w.gave_as_guess().has(&cell(2)));
            set(&mut w, false);
            assert_eq!([told(&mut w), told(&mut w)], [vec![A], vec![]], "once");
            assert!(!w.gave_as_guess().has(&cell(2)));
        }
    }

    /// (Case 4, `l4-753d`, @engine-architect) A return is in: the older copies that were looked for, and those already on their way in, were for the world of before, as was what is asked for with
    /// them. Red with those left on their way.
    #[test]
    fn once_a_return_is_in_nothing_is_looked_for_that_was_before() {
        let (mut w, mut cells) = (Walking::default(), Cells::default());
        w.nobody_has(cell(1), HostTime(0));
        w.keeps_waiting(true);
        let zone = Zone { centres: Centres::of(at(16.0), ORDINARY).expect("a place"), cells: 2 };
        let ask = CellAsk { cell: cell(2), within: false, have: None };
        let got = vec![(ask, Says::Here(Hash([1; 32])))];
        let (line, proof, arrival, changed) = (LineId(Hash([0; 32])), None, bytes::Bytes::new(), BTreeSet::new());
        let a = Answer { line, from: A, at: Frame(120), zone: zone.clone(), cells: got, proof, arrival, changed };
        assert!(w.held.put(a, HostTime(0)).is_none());
        cells.ask_as_of(line, A, (Frame(120), &zone), &[ask], HostTime(0));
        assert!(w.is_looked_for(&cell(1)) && w.has_waiting(cell(2)) && cells.under_way().len() == 1);
        w.forget_asked(&mut cells);
        assert!(!w.is_looked_for(&cell(1)) && !w.has_waiting(cell(2)) && cells.under_way().is_empty());
        w.keeps_waiting(false);
        assert!(w.held.take(line).is_empty());
    }

    /// (Case 44, @engine-architect) What was given with all around it counts as given place by place: whoever gave it works each of them out. Red with only the larger one noted.
    #[test]
    fn a_place_given_in_a_larger_one_is_one_of_those_given() {
        let small = CellKey { level: -5, c: [3, -1, 7] };
        let up = CellKey { level: -4, c: [1, -1, 3] };
        let mut g = Guessed::default();
        g.add(&CellAsk { cell: up, within: false, have: None });
        assert_eq!([up, small].map(|c| g.has(&c)), [true, false]);
        g.add(&CellAsk { cell: up, within: true, have: None });
        g.add(&CellAsk { cell: up, within: false, have: None });
        let beside = CellKey { level: -5, c: [4, -1, 7] };
        assert_eq!([up, small, beside].map(|c| g.has(&c)), [true, true, false]);

        // And whoever has it from there gives none of it on, whichever way they are asked for it.
        let mut w = Walking::default();
        let mut came = |cell: CellKey, within: bool| {
            w.came_guessed = [(cell, (HostTime(0), Frame(9), within))].into();
            let ask = |cell: CellKey, within: bool| w.came_as_guess(&CellAsk { cell, within, have: None });
            [ask(up, false), ask(up, true), ask(small, false), ask(beside, false)]
        };
        assert_eq!(came(up, true), [true, true, true, false]);
        assert_eq!(came(up, false), [true, true, false, false]);
        assert_eq!(came(small, false), [false, true, true, false]);
    }

    /// (@chunks-reviewer) This player begins a place from their copy of 20, and it is a guess here. As long as it is what they began, it is as old as that. Then somebody's guess goes in over it, by itself or
    /// with all around it: that is nobody's copy, so they say that they have none, and a real one right up to 10 counts. A guess beside it changes nothing. If they begin it again after that, it counts again.
    /// Where it is no guess it is a copy as any other. Red with what was begun once counted whatever has come since.
    #[test]
    fn a_place_over_which_a_guess_came_is_not_as_old_as_it_was_begun_from() {
        let (c, up) = (cell(0), CellKey { level: ORDINARY + 1, c: [0; 3] });
        assert!(lies_in(&c, &up));
        let line = pe_world::preset::m1_line();
        let mut world = pe_world::preset::plane_on(line, 5, pe_world::BlobStore::default(), Pos::ORIGIN);
        let certain = world.snapshot(Frame(900));
        world.open_cells([c].into(), Frame(60));
        let guess = world.snapshot(Frame(900));
        let all = trail(&[(ME, 10, 16.0)]).at(Frame(900));
        let s = Step { steps_before: 100, ..moment(&all, &[], &[]) };
        let start = Start::Copy { cell: c, copy: Copied { hash: Hash([1; 32]), step: 120 } };
        let mut w = Walking::default();
        let counts = |w: &Walking| {
            let begun = w.begun_from(&s, &guess, &c);
            (handed::says_how_old(None, begun, None), handed::how_old(None, begun, Some(Frame(10))))
        };
        let (own, other) = ((Says::Older(Frame(20)), Some(Frame(20))), (Says::NotWhole, Some(Frame(10))));
        assert_eq!(counts(&w), other);
        w.began(&[start]);
        assert_eq!((counts(&w), w.begun_from(&s, &certain, &c)), (own, None));
        for (came, within) in [(c, false), (up, true)] {
            w.guess_came(&CellAsk { cell: cell(1), within: false, have: None }, HostTime(0), Frame(800));
            w.guess_came(&CellAsk { cell: up, within: false, have: None }, HostTime(0), Frame(800));
            assert_eq!(counts(&w), own, "beside it, or the larger one alone");
            w.guess_came(&CellAsk { cell: came, within, have: None }, HostTime(0), Frame(800));
            assert_eq!(counts(&w), other, "{came:?}");
            w.began(&[start]);
            assert_eq!(counts(&w), own, "begun again after {came:?}");
            w.came_guessed.clear();
        }
    }

    /// (@engine-architect) A place began empty here, since nobody could give it, and somebody who has left had begun it from a copy and still has that. An empty one is older than any copy, so theirs is looked
    /// for, and until they have said that they haven't got it either that goes on. Red with an empty one counted as new as a copy: then what lay there is gone for good.
    #[test]
    fn a_place_that_began_empty_is_looked_for_if_somebody_began_it_from_a_copy() {
        let (mut w, c) = (Walking::default(), cell(0));
        w.began(&[Start::Empty { lowest: c, size: [1; 3] }]);
        w.look_for_newer_than(&|_| None);
        assert!(w.doubt.is_empty(), "nobody has begun it from anything");
        w.look_for_newer_than(&|_| Some(Copied { hash: Hash([1; 32]), step: 20 }));
        assert_eq!(w.doubt, [c].into());
        assert!(w.nobody_has_newer(c, false) && w.doubt.contains(&c), "they haven't said");
    }

    /// (Case 44, `l44-750a`; @engine-architect) After a return A, B and I are in one place. A and I lack it, and each asks the other for it and hears "not yet". Neither waits for the other, however long A
    /// has been there. B says "not yet" and asks for nothing: their own return isn't in, or they step something again, so they are waited for. Once A hasn't asked for a while, they may have it. Red
    /// with whoever is in the place waited for whatever they say: then the two waited for each other for good.
    #[test]
    fn two_in_a_place_that_both_lack_don_t_wait_for_each_other() {
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 5, 1.5 * 32.0), (B, 10, 1.5 * 32.0)]);
        let (all, linked, begun) = (t.at(Frame(900)), [A, B], HostTime(3_500_000_000));
        let at = |s: f64| Step { now: begun.plus(Duration::from_secs_f64(s)), ..moment(&all, &linked, &[]) };
        let ask = |have: Option<Hash>| [CellAsk { cell: cell(1), within: false, have }];
        let mut w = Walking::default();
        let waited = |w: &Walking, s: f64| [A, B].map(|m| w.is_waited_for(&at(s), &m, begun, &cell(1)));
        w.is_asked(&at(0.0), A, &ask(Some(Hash([1; 32]))), &|_, _| None, &mut |_, _, _| None);
        assert_eq!(waited(&w, 0.5), [true; 2], "whoever says what they have has something");
        w.is_asked(&at(1.0), A, &ask(None), &|_, _| None, &mut |_, _, _| None);
        assert_eq!([1.5, 12.9, 13.1].map(|s| waited(&w, s)), [[false, true], [false, true], [true, true]]);
    }

    /// (Case 4, @provenance-eng, @engine-architect) I have been in cell 1 longest and have it in doubt. A is elsewhere, asks me for it and says "not yet" when I ask them, since it is on its way to
    /// them. That is no word of somebody who may have it, unlike B's, who doesn't ask. After five seconds it counts as I have it, if I have it whole (@chunks-reviewer). Red with their "not yet" waited for, with a doubt that nothing ends, and with one that ends though I lack something of it.
    #[test]
    fn two_who_ask_each_other_for_a_place_don_t_wait_for_good() {
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 10, 60.5 * 32.0), (B, 10, 90.5 * 32.0)]);
        let (all, linked, begun) = (t.at(Frame(900)), [A, B], HostTime(3_500_000_000));
        let at = |s: f64| Step { now: begun.plus(Duration::from_secs_f64(s)), ..moment(&all, &linked, &[]) };
        let ask = [CellAsk { cell: cell(1), within: false, have: None }];
        let mut w = Walking::default();
        w.doubt.insert(cell(1));
        let mut whole = |_: &Walking, _: CellKey, _: bool| Some(true);
        w.is_asked(&at(0.0), A, &ask, &|_, _| None, &mut whole);
        let waited = |w: &Walking, m: MemberKey| w.is_waited_for(&at(0.5), &m, begun, &cell(1));
        assert_eq!([A, B].map(|m| waited(&w, m)), [false, true]);
        w.is_asked(&at(4.0), A, &ask, &|_, _| None, &mut whole);
        assert!(w.doubt.contains(&cell(1)), "somebody may still give it");
        // Nothing is said while there is no state to go by, and once that this player hasn't got it whole either: then they go on looking for it.
        w.is_asked(&at(5.2), A, &ask, &|_, _| None, &mut |_, _, _| None);
        assert!(w.doubt.contains(&cell(1)) && w.said.is_empty());
        for n in [5.3, 5.4] {
            w.is_asked(&at(n), A, &ask, &|_, _| None, &mut |_, _, _| Some(false));
        }
        assert!(w.doubt.contains(&cell(1)) && w.said.len() == 1, "{:?}", w.said);
        w.said.clear();
        w.is_asked(&at(5.5), A, &ask, &|_, _| None, &mut whole);
        assert!(w.doubt.is_empty() && w.said.len() == 1, "{:?}", w.said);
    }

    /// (`regions/102`, row 42) I have cell 1 in doubt, since B, who is there too, has it otherwise and I would rather take it from them, and A asks me for it. B gives nothing and doesn't say that they
    /// lack it. After a minute it counts as I have it, and not before. Red with no end to the wait: then nobody ever has it for certain, and nothing settles.
    #[test]
    fn a_place_somebody_has_newer_and_doesn_t_give_is_owed_after_a_minute() {
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 10, 60.5 * 32.0), (B, 20, 1.5 * 32.0)]);
        let (all, linked, begun) = (t.at(Frame(900)), [A, B], HostTime(3_500_000_000));
        let ask = [CellAsk { cell: cell(1), within: false, have: None }];
        let mut w = Walking::default();
        w.doubt.insert(cell(1));
        w.prefer.insert(cell(1), B);
        // A asks again every few seconds.
        for n in 0..=20 {
            let now = begun.plus(Duration::from_millis(3_010 * n));
            w.is_asked(&Step { now, ..moment(&all, &linked, &[]) }, A, &ask, &|_, _| None, &mut |_, _, _| Some(true));
            assert_eq!(w.doubt.contains(&cell(1)), n < 20, "{} s", 3.01 * n as f64);
        }
    }

    /// (@chunks-reviewer, @engine-architect) The same, but B says "not yet" every few seconds, since their own return is going in. As long as they do, it doesn't count as I have it: theirs is on its way, and
    /// everybody would step back once more. Two minutes later it comes, and nothing here has taken its place. If they say no more, it counts ten seconds after their last word, and after five minutes
    /// whatever they say. Red with the one minute for that too.
    #[test]
    fn a_place_that_is_on_its_way_to_whoever_has_it_newer_is_waited_for() {
        let t = trail(&[(ME, 10, 1.5 * 32.0), (A, 10, 60.5 * 32.0), (B, 20, 1.5 * 32.0)]);
        let (all, linked, begun) = (t.at(Frame(900)), [A, B], HostTime(3_500_000_000));
        let ask = [CellAsk { cell: cell(1), within: false, have: None }];
        // When it counts as I have it, in seconds, if B says "not yet" every four seconds up to `until`.
        let counts_at = |until: u64| {
            let mut w = Walking::default();
            w.doubt.insert(cell(1));
            w.prefer.insert(cell(1), B);
            (0..400).find(|n| {
                let now = begun.plus(Duration::from_secs(*n));
                let said = begun.plus(Duration::from_secs((*n).min(until) / 4 * 4));
                let not_yet = |m: &MemberKey, c: &CellKey| (*m == B && *c == cell(1)).then_some(said);
                let s = Step { now, ..moment(&all, &linked, &[]) };
                w.is_asked(&s, A, &ask, &not_yet, &mut |_, _, _| Some(true));
                !w.doubt.contains(&cell(1))
            })
        };
        assert_eq!([8, 120, 399].map(counts_at), [Some(60), Some(130), Some(300)]);
    }

    /// (@engine-architect) Who gives it all name alike: whoever has been there longest, and of two who came at once the one whom the lot names. If they don't, it is the next one's turn five seconds
    /// later. Not whoever has only an older copy, nor where somebody else is known to have it right. Red with everybody giving theirs at once, and with nobody but the first one ever doing it. Red also
    /// with whoever is there taken to have it though they ask for it.
    #[test]
    fn whoever_has_been_there_longest_gives_it_first() {
        let place = 1.5 * 32.0;
        let ask = [CellAsk { cell: cell(1), within: false, have: None }];
        let far = MemberKey([9; 32]);
        // After how many seconds `me` gives it, if `asker` asks for it.
        type Begins<'a> = &'a dyn Fn(&mut Walking);
        let gives_to =
            |asker: MemberKey, of: &[(MemberKey, u64, f64)], me: MemberKey, begins: Begins<'_>| -> Option<u64> {
                let all = trail(of).at(Frame(900));
                let linked: Vec<MemberKey> = [ME, A, far].into_iter().filter(|m| *m != me).collect();
                let mut w = Walking::default();
                w.doubt.insert(cell(1));
                begins(&mut w);
                (0..30).find(|n| {
                    let now = HostTime(1_000_000_000).plus(Duration::from_secs(*n));
                    w.is_asked(
                        &Step { me, now, ..moment(&all, &linked, &[]) },
                        asker,
                        &ask,
                        &|_, _| None,
                        &mut |_, _, _| Some(true),
                    );
                    !w.doubt.contains(&cell(1))
                })
            };
        let gives = |of: &[(MemberKey, u64, f64)], me: MemberKey, begins: Begins<'_>| gives_to(far, of, me, begins);
        let none = |_: &mut Walking| ();
        let later = [(ME, 10, place), (A, 500, place)];
        assert_eq!([ME, A].map(|m| gives(&later, m, &none)), [Some(5), Some(10)]);
        let at_once = [(ME, 10, place), (A, 10, place)];
        let mut both = [ME, A].map(|m| gives(&at_once, m, &none));
        both.sort_unstable();
        assert_eq!(both, [Some(5), Some(10)], "one after the other");
        let older = |w: &mut Walking| _ = w.old_copies.insert(cell(1), Old::default());
        assert_eq!(gives(&later, ME, &older), None);
        let theirs = |w: &mut Walking| _ = w.prefer.insert(cell(1), A);
        assert_eq!(gives(&later, ME, &theirs), None);
        // A has been there longer and lacks it all the same, as after a return: what I have here is in doubt for theirs, and they wait for mine (case 44, @provenance-eng).
        let sooner = [(ME, 500, place), (A, 10, place)];
        assert_eq!([far, A].map(|asker| gives_to(asker, &sooner, ME, &theirs)), [None, Some(5)]);
        assert_eq!(gives(&[(A, 10, place)], ME, &none), None, "I'm not there");
    }

    /// (@chunks-reviewer) ME and A were on one side from frame 100 to 200, B on the other. A copy from before that lacks what whoever of the other side did who was there, and what somebody of the giver's own
    /// side did who was there after the giver. A copy from after they were one again lacks nothing. And a guess of one's own is as new as when one was last in the place in that time: not if one was beside it, and no
    /// newer if one left. Red with only the other side looked at: then a friend's old copy counted before all others.
    #[test]
    fn whose_work_a_copy_from_before_a_time_apart_lacks() {
        let (place, beside, far) = (48.0, 112.0, 4_000.0);
        let of = |stays: &[(MemberKey, u64, f64)]| {
            let mut w = Walking { trail: Some(trail(stays)), ..Walking::default() };
            w.was_apart_from([B].into(), (Frame(100), Frame(200)));
            w
        };
        let lacks = |w: &Walking, giver: Option<MemberKey>, copy: u64| {
            let mut all = w.work_lacking(giver.as_ref(), &cell(1), Frame(copy));
            all.sort_unstable();
            all
        };
        // A built there, ME was far away, and B beside it.
        let w = of(&[(ME, 10, far), (A, 10, place), (B, 10, beside)]);
        assert_eq!(lacks(&w, Some(B), 95), [(A, true)]);
        assert_eq!(lacks(&w, Some(ME), 40), {
            let mut all = [(A, true), (B, false)];
            all.sort_unstable();
            all
        });
        assert_eq!(lacks(&w, Some(A), 95), [(B, false)]);
        assert_eq!([Some(ME), Some(B), None].map(|m| lacks(&w, m, 200).len()), [0; 3], "it isn't from before");
        let last = |w: &Walking, m: MemberKey| w.last_in(&m, &cell(1), &w.sides[0]);
        assert_eq!([A, B, ME].map(|m| last(&w, m)), [Some(Frame(200)), None, None]);
        // ME left early, and A stayed to the end.
        let w = of(&[(ME, 10, place), (A, 10, place), (B, 10, far), (ME, 150, far)]);
        assert_eq!((lacks(&w, Some(ME), 40), lacks(&w, Some(A), 40)), (vec![(A, true)], vec![]));
        // Also what ME saw up to then: A went on there. Red with only copies from before the parting looked at.
        assert_eq!((lacks(&w, Some(ME), 150), lacks(&w, Some(A), 200)), (vec![(A, true)], vec![]));
        assert_eq!([ME, A].map(|m| last(&w, m).map(|f| f < Frame(200))), [Some(true), Some(false)]);
        // Before ME's version from then counts, A has to say what they have, and so does whoever only came there once the two were one again; B, who never was there, hasn't. Not any more once it is known that A is
        // gone, and not for a version from after that time. Red with nobody waited for, and with only those from that time.
        let came = MemberKey([4; 32]);
        let mut w = of(&[(ME, 10, place), (A, 10, place), (B, 10, far), (ME, 150, far), (came, 250, place)]);
        let owe = |w: &Walking, copy: u64| {
            [A, came, B].map(|m| w.owes_word(Some(&ME), &cell(1), Frame(copy), Frame(300), &m))
        };
        assert_eq!((owe(&w, 40), owe(&w, 200)), ([true, true, false], [false; 3]));
        w.over.insert(A);
        assert_eq!(owe(&w, 40), [false, true, false], "A is gone");
    }

    /// Whoever has just gone quiet is asked after those who answer, though they have been there as long, and not left out. Only who is known to have it
    /// otherwise stays the first. Red with them asked in their turn: then a place that somebody else has as well comes three seconds later.
    #[test]
    fn whoever_is_quiet_is_asked_last() {
        let (all, linked) = (Presences::default(), [A, B]);
        let s = moment(&all, &linked, &[]);
        let there = || Whom { state: vec![A, B], told: Vec::new() };
        let mut w = Walking::default();
        assert_eq!(w.whom(&s, &cell(1), there()), [A, B]);
        w.quiet.insert(A);
        assert_eq!(w.whom(&s, &cell(1), there()), [B, A]);
        w.prefer.insert(cell(1), A);
        assert_eq!(w.whom(&s, &cell(1), there()), [A, B], "theirs is another");
        w.prefer.clear();
        w.quiet.insert(B);
        assert_eq!(w.whom(&s, &cell(1), there()), [A, B], "both are");
    }

    /// A look ends after so many cubes, in the order of the map. What is around the player is found all the same, then what is a little further off.
    /// Each cube is named once. Red with one look for everything: then a player among thousands of things is in only once nearly all of them are
    /// here, and red with only what is around them looked for by itself.
    #[test]
    fn what_is_near_a_player_is_looked_for_first() {
        // In cell 2, 10 m from cell 1 and 22 m from cell 3.
        let t = trail(&[(ME, 10, 74.0)]);
        let (present, none, doubt) = (Frame(900), BTreeMap::new(), BTreeSet::new());
        let place = Place { at: at(74.0), velocity: Offset([0.0; 3]), all: t.at(present), fresh: 0 };
        let (apart, doubt) = (&none, &Doubts::of(&doubt));
        let by = By {
            me: ME,
            takes: 0.1,
            present,
            as_of: present,
            trail: &t,
            far: &[],
            alone: &[],
            apart,
            doubt,
            own: None,
        };
        let now = place.now(&by).expect("I am somewhere");
        // So many small ones in cell 0 that a look gets no further.
        let small = |n: i128| CellKey { level: ORDINARY - 10, c: [n, 0, 0] };
        let looks = std::cell::Cell::new(0);
        let look = |many: i128| {
            let looks = &looks;
            move |sees: &dyn Sees| -> Vec<CellAsk> {
                looks.set(looks.get() + 1);
                let small = (0..many).map(small).filter(|_| sees.wants(&cell(0)));
                let all = small.chain((1..9).map(cell).filter(|c| sees.wants(c))).take(MOST);
                all.map(|cell| CellAsk { cell, within: false, have: None }).collect()
            }
        };
        let cells = |asks: Vec<CellAsk>| asks.into_iter().map(|a| a.cell).collect::<Vec<_>>();
        let of_all = cells(look(1_000)(&now));
        assert!(!of_all.contains(&cell(2)), "one look doesn't get that far");
        let found = cells(lacks(&now, look(1_000)));
        assert_eq!(found[..3], [1, 2, 3].map(cell), "what they stand on, and then what they walk towards");
        assert!(of_all.iter().all(|c| found.contains(c)), "and the rest after that");
        assert_eq!(found.iter().collect::<BTreeSet<_>>().len(), found.len(), "each once");
        // One that was cut off, and of which something wakes by itself.
        let one_less = |sees: &dyn Sees| {
            let mut all = look(1_000)(sees);
            if all.len() == MOST {
                all.pop();
            }
            all
        };
        assert_eq!(cells(lacks(&now, one_less))[..2], [1, 2].map(cell), "it doesn't count as all there is");
        looks.set(0);
        assert_eq!(cells(lacks(&now, look(0))), [1, 2, 3, 4].map(cell));
        assert_eq!(
            looks.get(),
            2,
            "where little is lacking that is all, and one of the two goes no further than around them"
        );
    }

    /// Whatever comes until its frame is complete is read after that once more, however rarely one looks. Red if reading begins at
    /// the horizon as it is now.
    #[test]
    fn every_entry_is_read_after_all_of_its_frame_is_here() {
        let mut read = Frame(100);
        let mut upto = 100;
        for present in (115..2_000).step_by(15) {
            let horizon = present - present % 7;
            let from = read_from(&mut read, Some(Frame(horizon)), Frame(present), 60).0;
            assert!(from <= upto, "frames {upto} to {from} are never read once they are complete");
            upto = horizon;
        }
        // One who is silent holds it up, and not every frame since is read with each look.
        for present in (2_000..6_000).step_by(15) {
            let from = read_from(&mut read, Some(Frame(1_990)), Frame(present), 60);
            assert!(from.0 + 20 * 60 + 15 >= present, "{from:?} at {present}");
        }
        assert_eq!(read, Frame(5_990 - 20 * 60));
        assert_eq!(read_from(&mut read, None, Frame(6_000), 60), Frame(5_990 - 20 * 60));
    }

    /// The speed is that of the last half second, and a jump is none.
    /// All around a place is asked for as of one frame while newer ones come, for a while and as long as what comes still goes in there.
    #[test]
    fn a_place_is_asked_for_as_of_one_frame() {
        let mut a = Aim { at: at(0.0), since: HostTime(0), ready: false, whole: false, from: None };
        let mut as_of = |newest: Option<u64>, present, goes_in: bool| {
            a.as_of(newest.map(Frame), Frame(present), 60, |_| goes_in).map(|f| f.0)
        };
        assert_eq!(as_of(None, 100, true), None);
        assert_eq!(as_of(Some(120), 200, true), Some(120));
        assert_eq!(as_of(Some(360), 480, true), Some(120), "a newer one is no reason");
        assert_eq!(
            as_of(None, 500, true),
            Some(120),
            "nor is that none can be named, for this machine is stepping again"
        );
        assert_eq!(as_of(Some(960), 120 + ONE_FRAME * 60, true), Some(120));
        assert_eq!(as_of(Some(960), 121 + ONE_FRAME * 60, true), Some(960));
        assert_eq!(as_of(Some(1_080), 1_200, false), Some(1_080), "nothing goes in there any more");
    }

    #[test]
    fn a_jump_is_no_speed() {
        let mut w = Walking::default();
        let ms = |t: i64| HostTime(t * 1_000_000);
        w.way.extend([(ms(0), at(0.0)), (ms(500), at(10.0))]);
        assert!((w.velocity().0[0] - 20.0).abs() < 1e-9);
        w.way.push_back((ms(510), at(1.0e6)));
        assert_eq!(w.velocity().0, [0.0; 3]);
    }
}
