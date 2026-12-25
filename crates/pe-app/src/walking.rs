//! (Regions, step 3c; divergence.md 4.5g) A player walks, and the cells they come to are fetched from the others while they do:
//! which are wanted, whom to ask, and what becomes of an answer. `Sim` hands over the moment ([`Step`]); the cells are the replica's
//! ([`pe_seams::presence::walking::Walks`]), the asking is pe-diverge's ([`Cells`]).
//!
//! - **Every quarter of a second,** and as soon as an answer is in, it looks at what is lacking around the player and ahead of
//!   them ([`Loading`]).
//! - **Everybody gives as well as asks.** Whoever isn't sure that a cell of theirs is still as it was says so.
//! - **A second player is asked for the hashes** of what came, if there is one. The cells are in by then. If the two don't agree,
//!   a third one's word decides, or else that of whoever has been there longer, and the cells are fetched once more.
//! - **Two who stay apart** though they computed the same look for the cells it is, and what most of those who are present there have
//!   counts (`crate::mending`).
//! - **What is behind the player goes** only where somebody says that it may ([`Walking::with_letting_go`]): until a
//!   place is saved elsewhere, this machine may have the last copy.
//!
//! In a domain that is there whole for everybody none of it runs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use pe_diverge::cells::MAX_ACTS;
use pe_diverge::cells::signed_bytes;
use pe_diverge::{CellEvent, Cells, CellsProof, Want};
use pe_seams::cubes::{EVERYTHING, cube_at};
use pe_seams::presence::walking::{Came, CellAsk, Gave as Gives, NotTaken, Says, Sees, Wanted, Zone};
use pe_seams::presence::{
    Centres, Event, Going, Lack as Lacking, Loading, ORDINARY, Presences, Range, Reach, Trail, Whom,
};
use pe_seams::statement::{Lack, Part};
use pe_seams::told::Carries;
use pe_seams::{
    Agreement, CellKey, Class, Frame, Hash, HostTime, LineId, MemberKey, Offset, Pos, Replica, Sealed, Signature,
    SignedEntry,
};

use pe_world::presence::{Copied, Start};

use crate::asked_before::{Before, CameIn};
use crate::gave::Gave;
use crate::mending::{Mend, Verdict, later, verdict};

mod handed;

use handed::{At, Else, Handed, Own};

/// How long between two looks at what is lacking.
pub const ROUND: Duration = Duration::from_millis(250);
/// How many cells of the range's border are wanted with it, and kept, on every side.
pub(crate) const WANTED: u8 = 1;
const KEPT: u8 = 2;
/// The most cubes looked for at once: the next look finds the rest.
const MOST: usize = 512;
/// The most cells with something in them that go in one look: a few milliseconds' worth.
const GO_AT_ONCE: usize = 32;
/// Over how long the player's speed is measured.
const WAY: Duration = Duration::from_millis(500);
/// How long a cube that nobody has whole is asked for cell by cell.
const APART: Duration = Duration::from_secs(10);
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
/// How long two have to be apart before the cells are looked for, how long an answer is waited for then, and how long all of it
/// may take.
const MEND_AFTER: Duration = Duration::from_secs(5);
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
    /// Cubes of which it was asked what was done there before this player was.
    pub before: u64,
    /// Cubes that were asked for once more since an action from before their frame came later than they did.
    pub again: u64,
    /// Those of them of which whoever gave them said so.
    pub told: u64,
    /// (Step 4b) Cells that began from a copy: what a slow player had to themselves when their part ended, or the newest older one.
    pub handed: u64,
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
    /// Who is where, in the newest state.
    pub all: &'a Presences,
    /// The domain's steps before this session began.
    pub steps_before: u64,
    /// While another world is fetched beside this player's own ([`crate::leap`]): whether their own has a cell.
    pub behind: Option<&'a dyn Fn(&CellKey) -> bool>,
    /// This player's part has ended, or is about to, and they have yet to go on: the last frame of it that they stated. What is asked of
    /// them as of then or earlier they answer from their own world ([`Walking::give_own`]).
    pub ended: Option<Frame>,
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
    /// The frame asked about, and until when the answer is waited for. `None`: to be asked, as of the newest frame.
    asked: Option<(Frame, HostTime)>,
    /// The cells found, once all are, and what each of the others has said of them as of that frame.
    #[allow(clippy::type_complexity)]
    votes: Option<(Vec<CellAsk>, BTreeMap<MemberKey, Vec<Says>>)>,
    until: HostTime,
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
        for (f, entries) in self.entries {
            for e in entries.iter().filter(|e| e.entry.class == Class::Input) {
                if let Some(event) = signed(&e.entry) {
                    trail.add(*f, e.entry.seq, event);
                }
            }
        }
    }
}

/// What an entry says for the trail of who was where. Not that somebody goes on: the world may have refused it, and its ends say so
/// ([`Trail::end`]).
fn signed(e: &pe_seams::Entry) -> Option<Event> {
    pe_world::presence::event_of(e).filter(|e| !matches!(e, Event::GoesOn { .. }))
}

/// Whether `cell` is `cube` or lies in it.
pub(crate) fn lies_in(cell: &CellKey, cube: &CellKey) -> bool {
    let up = cube.level - cell.level;
    up >= 0 && (0..3).all(|a| cell.c[a] >> up.min(127) == cube.c[a])
}

/// Whether one of the last who had this cell besides `me` is here, in one world with this side. Not those of `over`, whose part has
/// ended.
fn is_had(s: &Step<'_>, over: &BTreeSet<MemberKey>, trail: &Trail, cell: &CellKey, present: Frame) -> bool {
    let here = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m) && !over.contains(m);
    trail.last_others(&s.me, cell, present.next()).iter().any(|(m, _)| here(m))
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

#[derive(Default)]
pub struct Walking {
    aim: Option<Aim>,
    /// Nothing is asked for just now ([`Walking::wait`]).
    waits: bool,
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
    /// For each player who stores this one's places, the cells that they don't have as they are here ([`Walking::stored`]).
    unstored: Vec<BTreeSet<CellKey>>,
    trail: Option<Trail>,
    /// Up to where the entries were all here at the last look, and are in the trail.
    read: Frame,
    /// Who was there and how far they saw at the last look, for what no entry says by itself.
    were: BTreeSet<MemberKey>,
    reach: Reach,
    next: Option<HostTime>,
    way: VecDeque<(HostTime, Pos)>,
    apart: BTreeMap<CellKey, HostTime>,
    /// Cells that somebody had otherwise, each with all that lies in it ([`Walking::may_be_old`]).
    doubt: BTreeSet<CellKey>,
    /// What came in lately, as of which frame ([`Walking::changed_from`]), and who gave it.
    came_at: VecDeque<(Frame, MemberKey, Vec<Lack>)>,
    /// What others got from here.
    gave: Gave,
    /// (Regions, step 4b) Whose part has ended, so that they are asked only for what they had to themselves ([`handed`]).
    over: BTreeSet<MemberKey>,
    handed: Handed,
    /// What is wanted of this player's own part, which has ended ([`Step::ended`]).
    of_own: Vec<(MemberKey, u32, Frame, Zone, Vec<CellAsk>)>,
    /// Cells of which somebody asked this machine for the older copy that is kept elsewhere, each with until when that counts.
    brings: BTreeMap<CellKey, HostTime>,
    /// The cells that this machine began, each from which copy: another may have a newer one.
    begun: BTreeMap<CellKey, Option<Copied>>,
    /// Up to which frame what others began was looked at ([`Walking::begun_without_mine`]).
    starts_read: Frame,
    /// Cubes whose giver had other actions than this machine, each with when to ask again, and until when that is done.
    unlike: BTreeMap<CellKey, (HostTime, HostTime)>,
    shunned: BTreeMap<MemberKey, HostTime>,
    /// Since when each other member has been apart from this one, and the search because of it.
    apart_since: BTreeMap<MemberKey, HostTime>,
    /// Who is still asked which actions they have ([`Walking::still_asks`]).
    asking: BTreeSet<MemberKey>,
    mending: Option<Apart>,
    /// Whom to ask first for a cell, since they have it right.
    prefer: BTreeMap<CellKey, MemberKey>,
    /// Cells in which this machine and one other stand against each other, with nobody to decide it.
    even: BTreeMap<CellKey, MemberKey>,
    /// Places that a return is worked out for once more.
    redone: BTreeSet<CellKey>,
    words: Vec<Word>,
    lets_go: Option<LetsGo>,
    elsewhere: Option<Box<dyn Elsewhere>>,
    /// To be signed ([`Elsewhere::starts`]).
    starts: Vec<Start>,
    /// Copies in this machine's world of which nobody who is here has a newer one, though somebody had ([`Walking::join`]).
    /// Each with the last frame at which this player had it, and its hash once it was stated.
    old_copies: BTreeMap<CellKey, (Frame, Option<Hash>)>,
    /// Since when nobody has these, while somebody may who isn't one with this side yet.
    not_yet_one: BTreeMap<CellKey, HostTime>,
    /// What others did in a cell that came, before this player was there.
    came_in: CameIn,
    before: Vec<Before>,
    counts: WalkCounts,
    /// Lines for the console.
    said: Vec<String>,
    /// This player answers nobody.
    #[cfg(test)]
    pub(crate) mute: bool,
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
    /// Whether a cell may be there: not if it couldn't be had lately.
    fn may_have(&self, cell: &CellKey) -> bool;
    /// Whether a cell was asked for there and isn't here yet.
    fn is_coming(&self, cell: &CellKey) -> bool;
    /// Each tick, after everything else.
    fn step(&mut self, s: &Step<'_>, replica: &mut dyn Replica);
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

/// Up to when `who` had this cell last, before they came to where they are now.
pub(crate) fn had(trail: &Trail, all: &Presences, who: &MemberKey, cell: &CellKey, present: Frame) -> Option<Frame> {
    trail.last_by(who, cell, has_since(all, who, cell).unwrap_or(present.next()))
}

/// What this player wants, for the replica to look through.
struct Now<'a> {
    loading: Loading<'a>,
    zone: Zone,
    range: Option<&'a Range>,
    trail: &'a Trail,
    present: Frame,
    fresh: u64,
    as_of: Frame,
    apart: &'a BTreeMap<CellKey, HostTime>,
    doubt: &'a BTreeSet<CellKey>,
}

impl Now<'_> {
    /// Whether what was right at `since` is as new as it can be, or nearly so ([`Place::fresh`]): nobody can be asked for anything
    /// newer yet. Going by the present, a cell beside the range in which somebody else is would be asked for again with every look,
    /// always as of the same frame, and nobody would ever have all that is around a place, since what is given lies some seconds back.
    fn is_new(&self, since: Frame) -> bool {
        since.0 + self.fresh >= self.as_of.0
    }
}

impl Sees for Now<'_> {
    fn wants(&self, cell: &CellKey) -> bool {
        self.loading.wants(cell)
    }

    fn zone(&self) -> &Zone {
        &self.zone
    }

    fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
        self.doubt.contains(cell)
            || !self.is_new(since) && old(self.trail, self.range, &self.loading.who, cell, since, self.present)
    }

    fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
        !self.is_new(since)
            && self.trail.others_came_untold(cube, true, &self.loading.who, self.range, (since, self.present))
            || self.doubt.iter().any(|c| lies_in(c, cube))
    }

    fn apart(&self, cube: &CellKey) -> bool {
        self.apart.contains_key(cube)
    }

    fn on(&self, level: i32) -> Vec<CellKey> {
        self.zone.on(level)
    }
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
    apart: &'a BTreeMap<CellKey, HostTime>,
    doubt: &'a BTreeSet<CellKey>,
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
        let &By { me, takes, present, as_of, trail, far, apart, doubt } = by;
        let range = self.all.range(&me)?;
        let Reach::Cells(n) = self.all.reach() else { return None };
        let zone = Zone { centres: range.centres()?.clone(), cells: n + WANTED };
        let (at, velocity, presences) = (self.at, self.velocity, &self.all);
        let loading = Loading { who: me, at, velocity, takes, frame: present, presences, trail, far };
        Some(Now { loading, zone, range: Some(range), trail, present, fresh: self.fresh, as_of, apart, doubt })
    }
}

/// Whether a cell that was right at `since` may be old: somebody else was there, or beside it, before the others began to tell `me` of
/// what they do where they were.
fn old(trail: &Trail, range: Option<&Range>, me: &MemberKey, cell: &CellKey, since: Frame, present: Frame) -> bool {
    let told_from = range.and_then(|r| r.since(cell)).unwrap_or(present);
    since < told_from && trail.others_came_untold(cell, false, me, range, (since, told_from))
}

/// From where on the entries are to be read now: all before the horizon was here at the last look, `read`, but not all since.
fn read_from(read: &mut Frame, horizon: Option<Frame>, present: Frame, hz: u32) -> Frame {
    let complete = horizon.unwrap_or(present).min(present);
    let next = complete.max(Frame(present.0.saturating_sub(READ_AGAIN * u64::from(hz))));
    std::mem::replace(read, next).min(next)
}

/// The player's range and what lies around it, of which the cells are wanted.
fn wanted_zone(s: &Step<'_>, all: &Presences) -> Option<Zone> {
    let Reach::Cells(n) = all.reach() else { return None };
    Some(Zone { centres: all.range(&s.me)?.centres()?.clone(), cells: n + WANTED })
}

/// Since when `who` has this cell, because they are there or are linked to it.
pub(crate) fn has_since(all: &Presences, who: &MemberKey, cell: &CellKey) -> Option<Frame> {
    all.holding(cell).find(|h| h.who == *who).map(|h| h.since)
}

impl Walking {
    /// What lies behind the player goes once `lets_go` says that it may.
    pub fn with_letting_go(mut self, lets_go: LetsGo) -> Walking {
        self.lets_go = Some(lets_go);
        self
    }

    /// What is stepped beside the game is waited for, for a session on scripted time.
    pub fn go_inline(&mut self) {
        self.handed.waits = true;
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

    /// Since when that place is fetched, and whether all within [`GROUND`](pe_seams::presence::GROUND) of it is here, so that they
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

    /// The cells come into another world from here on: what was found out about this one doesn't count there. Who was where stays.
    pub fn begin_anew(&mut self) {
        (self.words, self.mending) = (Vec::new(), None);
        [&mut self.doubt, &mut self.later].into_iter().for_each(BTreeSet::clear);
        (self.mine, self.again, self.own_put) = (BTreeMap::new(), BTreeMap::new(), None);
        (self.apart, self.apart_since) = (BTreeMap::new(), BTreeMap::new());
        (self.prefer, self.even) = (BTreeMap::new(), BTreeMap::new());
        (self.came_in, self.before, self.next) = (CameIn::default(), Vec::new(), None);
    }

    /// While `on`, others are answered and followed, but nothing is asked for except by [`Walking::knows_own`]: something is about to go in.
    pub fn wait(&mut self, on: bool) {
        (self.waits, self.next) = (on, None);
    }

    /// Who was where, as far as this player was there.
    pub fn trail(&self) -> Option<&Trail> {
        self.trail.as_ref()
    }

    /// The answers for what every part has, for whoever begins with it ([`crate::part_start`]).
    pub fn take_of_all(&mut self) -> Vec<CellEvent> {
        std::mem::take(&mut self.of_all)
    }

    pub fn counts(&self) -> WalkCounts {
        self.counts
    }

    /// The cells that another member has otherwise, with nobody to say who is right: each with that member.
    pub fn even(&self) -> &BTreeMap<CellKey, MemberKey> {
        &self.even
    }

    /// The player takes `from`'s version of the cells in which the two stand against each other. How many there are.
    pub fn take_theirs(&mut self, from: &MemberKey) -> usize {
        let theirs: Vec<CellKey> = self.even.iter().filter(|(_, m)| *m == from).map(|(c, _)| *c).collect();
        for c in &theirs {
            self.even.remove(c);
            self.fetch_from(*c, *from);
        }
        theirs.len()
    }

    /// (Regions, step 4) Of `cells`, which only the other side has right: those that nobody who is here can give, since whoever had them
    /// last is gone. This machine's own old copy is the newest there is then, so it isn't to go. To be asked before the world is stepped
    /// without the others.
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
        let s = Step { apart: &[], ..*s };
        cells.iter().filter(|c| !is_had(&s, &self.over, &trail, c, present)).copied().collect()
    }

    /// (Regions, step 4) The world in which both sides are one has just taken this one's place. Whatever only the others had right isn't
    /// in it and is fetched like any other place, and `old` ([`Walking::nobody_gives`]) stands as it was here: whoever comes there, everybody
    /// is told that it began without its real state (entry 17).
    pub fn join(
        &mut self,
        j: &Join<'_>,
        old: &BTreeSet<CellKey>,
        more: Option<OnceMore>,
        s: &Step<'_>,
        replica: &dyn Replica,
        agree: &dyn Agreement,
    ) {
        self.keep_trail(s, replica, agree);
        let Some(trail) = &mut self.trail else { return };
        j.put_into(trail);
        // Before all of it counts as changed: only what is another now is told of.
        let gave = std::mem::take(&mut self.gave);
        self.changed_from(j.from);
        self.read_trail(s, replica, agree);
        let trail = self.trail.as_ref().expect("it was there above");
        let had = |c: &CellKey| trail.last_by(&s.me, c, replica.frame().next()).unwrap_or(j.from);
        self.old_copies.extend(old.iter().map(|c| (*c, (had(c), None))));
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
        self.even.clear();
        self.next = None;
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
        self.came_at.iter_mut().for_each(|(.., cubes)| cubes.retain(|c| !stays(&c.cell)));
    }

    /// These old copies begin now, since somebody comes there: everybody is told.
    fn begin_old(&mut self, cells: &[CellKey], steps_before: u64) {
        for cell in cells {
            if let Some((at, hash)) = self.old_copies.remove(cell) {
                let copy = Copied { hash: hash.unwrap_or(Hash::ZERO), step: steps_before.saturating_add(at.0) };
                self.starts.push(Start::Copy { cell: *cell, copy });
            }
        }
    }

    /// Which of the old copies begin, since this player has come there, and which don't count any more, since somebody has a newer one.
    fn look_at_old(&mut self, s: &Step<'_>, present: Frame, part: impl Fn() -> Option<Arc<dyn Part>>) {
        let Some(trail) = self.trail.as_ref().filter(|_| !self.old_copies.is_empty()) else { return };
        let had = |c: &&CellKey| is_had(s, &self.over, trail, c, present);
        let had: Vec<CellKey> = self.old_copies.keys().filter(had).copied().collect();
        for c in had {
            self.old_copies.remove(&c);
            self.may_be_old([c]);
        }
        let there = |c: &&CellKey| has_since(s.all, &s.me, c).is_some();
        let there: Vec<CellKey> = self.old_copies.keys().filter(there).copied().collect();
        self.begin_old(&there, s.steps_before);
        // The others still stand as they were.
        if self.old_copies.values().any(|(_, hash)| hash.is_none())
            && let Some(part) = part()
        {
            let nowhere = Zone { centres: Centres::of(Pos::ORIGIN, ORDINARY).expect("a place"), cells: 0 };
            for (cell, (_, hash)) in self.old_copies.iter_mut().filter(|(_, (_, hash))| hash.is_none()) {
                *hash = Some(part.asked(&CellAsk { cell: *cell, within: false, have: None }, &nowhere));
            }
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
        }
    }

    /// This came. Of a cell alone it says nothing of the smaller ones in it: they go on being asked for by themselves.
    fn has_come(&mut self, ask: &CellAsk) {
        self.doubt.remove(&ask.cell);
        self.again.remove(&ask.cell);
        self.prefer.remove(&ask.cell);
        if ask.within {
            self.apart.remove(&ask.cell);
            self.doubt.retain(|c| !lies_in(c, &ask.cell));
            self.prefer.retain(|c, _| !lies_in(c, &ask.cell));
        }
    }

    /// `cube` is asked for in parts for a while. Whether it was already.
    fn take_apart(&mut self, cube: CellKey, now: HostTime) -> bool {
        let was = self.apart.insert(cube, now.plus(APART)).is_some();
        if !was && self.doubt.contains(&cube) {
            self.may_be_old([cube]);
        }
        was
    }

    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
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

    /// Those of them that are due.
    fn ask_unlike(&mut self, now: HostTime) {
        self.unlike.retain(|_, (_, until)| now < *until);
        let due: Vec<CellKey> = self.unlike.iter().filter(|(_, (at, _))| now >= *at).map(|(c, _)| *c).collect();
        self.may_be_old(due);
    }

    /// Something came late that counts at `from`: who was where is read again from there on. What came in as of a later frame was
    /// worked out without it, unless its giver had it already, and nothing here can put it in: that is asked for once more, by its hash
    /// (@engine-architect). It takes somebody silent for whom nobody waited, since a place is only given as of a frame before which
    /// nothing could come any more.
    pub fn changed_from(&mut self, from: Frame) {
        self.read = self.read.min(from);
        self.starts_read = self.starts_read.min(Frame(from.0.saturating_sub(1)));
        self.gave.changed_from(from);
        self.own_put.iter_mut().filter(|p| from <= p.time.1).for_each(|p| p.late = true);
        let old = |(at, ..): &(Frame, MemberKey, Vec<Lack>)| *at > from;
        if self.came_at.iter().any(old) {
            let (again, right): (Vec<_>, Vec<_>) = std::mem::take(&mut self.came_at).into_iter().partition(old);
            self.came_at = right.into();
            self.counts.again += again.iter().map(|(_, _, cubes)| cubes.len() as u64).sum::<u64>();
            self.may_be_old(again.into_iter().flat_map(|(_, _, cubes)| cubes).map(|c| c.cell));
            self.next = None;
        }
    }

    /// The places that began without their real state, for this player to sign: as many as one entry takes.
    pub fn take_starts(&mut self) -> Vec<Start> {
        let n = self.starts.len().min(pe_world::presence::MOST_STARTS);
        self.starts.drain(..n).collect()
    }

    /// Those of [`Walking::take_starts`] that agreement didn't take, for the next time.
    pub fn sign_later(&mut self, starts: Vec<Start>) {
        self.starts.splice(..0, starts);
    }

    /// (Regions, step 5) The cells of which it is to be asked what was done there, before this player was: each once.
    pub fn take_before(&mut self) -> Vec<Before> {
        self.counts.before += self.before.iter().map(|b| b.cells.len() as u64).sum::<u64>();
        std::mem::take(&mut self.before)
    }

    /// One tick: answers what is wanted of this machine, takes in what came, and asks for what is lacking.
    pub fn step(&mut self, s: &Step<'_>, replica: &mut dyn Replica, agree: &mut dyn Agreement, cells: &mut Cells) {
        if s.all.reach() == Reach::Everything {
            // Everything comes, or is here.
            self.aim.iter_mut().for_each(|a| (a.ready, a.whole) = (true, true));
            if self.trail.is_some() {
                let (lets_go, elsewhere) = (self.lets_go.take(), self.elsewhere.take());
                *self = Walking { aim: self.aim, lets_go, elsewhere, counts: self.counts, ..Walking::default() };
            }
            return;
        }
        self.follow(s, &*replica, &*agree);
        let ends = replica.ends();
        let over = |m: &MemberKey| ends.of(m).last().is_some_and(|g| g.again.is_none());
        self.over = s.linked.iter().copied().filter(over).collect();
        if let Some(at) = s.at {
            self.way.push_back((s.now, at));
            while self.way.len() > 2 && self.way[1].0.plus(WAY) < s.now {
                self.way.pop_front();
            }
        }
        for e in cells.events() {
            let of_all = |cells: &[(CellAsk, Says)]| cells.iter().any(|(a, _)| a.cell == EVERYTHING);
            match e {
                CellEvent::Came { ref cells, .. } | CellEvent::Hashes { ref cells, .. } if of_all(cells) => {
                    self.of_all.push(e);
                }
                CellEvent::Nobody { cell: EVERYTHING, .. } => {}
                CellEvent::Wanted { asker, re, zone, cells: asks, far: true, .. } => {
                    self.give_to_store(s, (asker, re), (&zone, &asks), replica, agree, cells);
                }
                CellEvent::Far { .. } => self.far.push(e),
                CellEvent::Wanted { asker, re, at, zone, cells: asks, only_hashes: false, old: false, .. }
                    if s.ended.is_some_and(|last| at <= last) && !asks.iter().any(|a| a.cell == EVERYTHING) =>
                {
                    self.of_own.push((asker, re, at, zone, asks));
                }
                CellEvent::Wanted { asker, re, at, zone, cells: asks, only_hashes, old: true, .. } => {
                    self.give_older(s, (asker, re, at), (&zone, &asks), only_hashes, replica, agree, cells);
                }
                CellEvent::Old { from, at, zone, cells: got, proof, arrival } => {
                    let rest = proof.as_ref().map_or(Hash::ZERO, |p| p.rest);
                    let came = Came { at, cells: &got, zone: &zone, rest, bytes: &arrival };
                    let signed = Self::signed(s, &from, (at, &zone), &got, proof.as_ref(), agree);
                    self.take_older(s, (from, signed), &came, replica);
                }
                CellEvent::Wanted { asker, re, at, zone, cells: asks, guessed, only_hashes, most, .. } => {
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
                    let came = Came {
                        at,
                        cells: &got,
                        zone: &zone,
                        rest: proof.as_ref().map_or(Hash::ZERO, |p| p.rest),
                        bytes: &arrival,
                    };
                    if self.handed.is_of(&from, at, &got) {
                        self.take_handed(s, from, &came, proof.as_ref(), replica, agree);
                        continue;
                    }
                    self.take(s, from, &came, proof.as_ref(), replica, agree, cells);
                    // The next cells don't wait for the next round.
                    self.next = None;
                }
                CellEvent::Hashes { from, at, zone, cells: got, proof, .. } => {
                    if self.hear_apart(s, from, at, &zone, &got, proof.as_ref(), &*replica, agree) {
                        continue;
                    }
                    self.hear_word(s, from, at, &zone, &got, proof.as_ref(), agree, cells);
                }
                CellEvent::Changed { from, cells } => self.hear_changed(&from, cells),
                CellEvent::TooMuch { cell } => {
                    // The cell itself and each of its eight parts, from now on.
                    self.take_apart(cell, s.now);
                    self.next = None;
                }
                CellEvent::Nobody { cell, at, silent } if self.waits => {
                    if !silent && self.again.remove(&cell).is_some() {
                        self.mine.insert(cell, at);
                    }
                }
                CellEvent::Nobody { cell, at, silent } => {
                    // Nobody has all of it. Somebody may have a part.
                    let alone = self.take_apart(cell, s.now);
                    self.counts.nobody += u64::from(alone);
                    if !s.apart.is_empty() && s.now < self.not_yet_one.entry(cell).or_insert(s.now).plus(NOT_YET_ONE) {
                        // It may be theirs who aren't one with this side yet.
                        self.next = None;
                        continue;
                    }
                    let there = self.aim.as_ref().and_then(|a| Place::about_to_be(s, a.at, replica.frame()));
                    let zone = wanted_zone(s, s.all).or_else(|| wanted_zone(s, &there?.all));
                    if s.behind.is_some_and(|has| has(&cell)) {
                        // This player's own is newer than any that is kept elsewhere.
                        if alone && self.had_later(s, &cell, &*replica) {
                            self.later.insert(cell);
                            self.handed.want(cell, s.now);
                        } else if alone && !silent {
                            self.mine.insert(cell, at);
                        }
                    } else if alone {
                        // Somebody slow has it, as it was when their part ended, or the newest older copy counts.
                        self.handed.want(cell, s.now);
                    } else if let (Some(e), Some(zone), Some(trail)) = (&mut self.elsewhere, zone, &self.trail) {
                        let (present, steps_before, over) = (replica.frame(), s.steps_before, &self.over);
                        // The cells in it of which others may have a newer copy stay out.
                        e.wanted(&Lost { cell, alone, zone: &zone, trail, step: s, present, steps_before, over });
                    }
                    self.next = None;
                }
            }
        }
        if self.waits {
            self.ask_again(s, replica, cells);
        } else if self.next.is_none_or(|n| s.now >= n) {
            self.next = Some(s.now.plus(ROUND));
            if let Some(trail) = &self.trail {
                self.before.extend(self.came_in.due(&s.me, s.all.range(&s.me), trail, replica.frame(), s.hz));
            }
            let newest = |r: &dyn Replica| r.part_at(r.parts_held().last()?.0).map(|(_, part)| part);
            self.look_at_old(s, replica.frame(), || newest(&*replica));
            self.look(s, replica, cells);
            self.look_for_handed(s, replica, cells);
            self.look_for_newer(replica);
            self.mend(s, &*replica, agree, cells);
            for (who, changed) in self.gave.due(s.all, (s.now, replica.frame()), s.hz) {
                if s.linked.contains(&who) && !s.apart.contains(&who) {
                    cells.tell_changed(s.line, who, replica.frame(), &changed);
                }
            }
        }
        // What is asked for has to go in at its frame when it comes, however far on this machine is by then.
        if let Some(walks) = replica.walks() {
            let asked: BTreeSet<Frame> = cells.under_way().into_values().chain(self.aim.and_then(|a| a.from)).collect();
            walks.keep_since(asked.into_iter().collect());
        }
        let starts = self.handed.bring(replica, s.steps_before, s.now);
        self.counts.handed += starts.len() as u64;
        self.began(&starts);
        self.starts.extend(starts);
        if let Some(upto) = agree.stating().filter(|t| t.sends_parts()).and_then(|t| t.complete()) {
            self.gave.complete(upto);
        }
        if let Some(e) = &mut self.elsewhere {
            e.step(s, replica);
            self.said.append(&mut e.take_lines());
            let starts = e.starts();
            self.began(&starts);
            self.starts.extend(starts);
        }
    }

    /// One tick while the player is in another world ([`crate::their_world`]): only who was where is kept.
    pub fn stay(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &dyn Agreement) {
        if s.all.reach() != Reach::Everything && self.next.is_none_or(|n| s.now >= n) {
            self.keep_trail(s, replica, agree);
            self.read_trail(s, replica, agree);
            self.next = Some(s.now.plus(ROUND));
        }
    }

    /// Keeps the trail: who signed what, and who is gone.
    fn follow(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &dyn Agreement) {
        self.keep_trail(s, replica, agree);
        // Whatever may still come late is looked at with each round; what was read before counts once.
        if self.next.is_some_and(|n| s.now < n) {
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
            trail.end(who, &gap);
        }
        let from = read_from(&mut self.read, agree.horizon(), present, s.hz).0;
        for f in from..=present.0 {
            for e in agree.entries_at(Frame(f)).into_iter().flatten().filter(|e| e.entry.class == Class::Input) {
                if let Some(event) = signed(&e.entry) {
                    trail.add(Frame(f), e.entry.seq, event);
                }
            }
        }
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
    /// before.
    fn whom(&self, s: &Step<'_>, cell: &CellKey, w: Whom) -> Vec<MemberKey> {
        let may = |m: &MemberKey| {
            s.linked.contains(m) && !s.apart.contains(m) && !self.over.contains(m) && !self.shunned.contains_key(m)
        };
        let best = self.prefer.get(cell).copied();
        let mut whom: Vec<MemberKey> = Vec::new();
        for m in best.into_iter().chain(w.state).chain(w.told).chain(s.linked.iter().copied()).filter(may) {
            if !whom.contains(&m) {
                whom.push(m);
            }
        }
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
        let own = s.at.map(|at| Place { at, velocity: self.velocity(), all: s.all.clone(), fresh: 0 });
        let aim = self.aim.as_ref().and_then(|a| Place::about_to_be(s, a.at, present));
        let Some(trail) = &self.trail else { return };
        if let Some(e) = &mut self.elsewhere {
            e.look(&*replica);
        }
        let Some(walks) = replica.walks() else { return };
        let far = walks.looked_out();
        let (me, takes, newest) = (s.me, cells.takes(), walks.asks_as_of());
        let from = self.aim.as_mut().and_then(|a| a.as_of(newest, present, s.hz, |f| walks.goes_in_at(f)));
        let as_of = newest.unwrap_or(present);
        let by = By { me, takes, present, as_of, trail, far: &far, apart: &self.apart, doubt: &self.doubt };
        let there = By { as_of: from.unwrap_or(present), ..by };
        let (own, aim) = (own.as_ref().and_then(|p| p.now(&by)), aim.as_ref().and_then(|p| p.now(&there)));
        if own.is_some() && (self.lets_go.is_some() || self.elsewhere.is_some() || !self.unstored.is_empty()) {
            if walks.is_whole() {
                walks.become_part();
            }
            let both = || own.iter().chain(&aim);
            let zone = |n: &Now<'_>| Zone { cells: n.zone.cells + KEPT - WANTED, centres: n.zone.centres.clone() };
            let kept: Vec<Zone> = both().map(zone).collect();
            let stored = |c: &CellKey| self.unstored.iter().any(|not| !not.iter().any(|x| lies_in(x, c)));
            let may_go = |c: &CellKey| {
                self.lets_go.as_ref().is_some_and(|f| f(c))
                    || stored(c)
                    || self.elsewhere.as_ref().is_some_and(|e| e.may_go(c, s, trail))
            };
            let keeps = |c: &CellKey| both().any(|n| n.loading.keeps(c)) || !may_go(c);
            let meets = |c: &CellKey| kept.iter().any(|z| z.meets(c)) || keeps(c);
            let went = walks.drop_unkept(&keeps, &meets, GO_AT_ONCE);
            self.counts.let_go += went.len() as u64;
            if let Some(e) = self.elsewhere.as_mut().filter(|_| !went.is_empty()) {
                e.went(&went);
            }
        }
        // With everything here nothing is lacking, but some of it may have to be put right.
        if walks.is_whole() && !self.doubt.is_empty() {
            walks.become_part();
        }
        if walks.is_whole() {
            self.aim.iter_mut().for_each(|a| (a.ready, a.whole) = (true, true));
            return;
        }
        if newest.or(from).is_none() {
            return;
        }
        let near = |n: &Now<'_>, lacks: &[CellAsk]| lacks.iter().any(|c| n.loading.is_near(&c.cell));
        let own = own.filter(|_| newest.is_some()).map(|n| (walks.lacks(&n, MOST), n));
        let theirs = aim.filter(|_| from.is_some()).map(|n| (walks.lacks(&n, MOST), n));
        let all = theirs.as_ref().is_some_and(|(lacks, _)| lacks.len() < MOST);
        // What only this player has goes in from their own world once they are there.
        let (mine, later) = (&self.mine, &self.later);
        let others = |mut lacks: Vec<CellAsk>| {
            lacks.retain(|a| a.within || !mine.contains_key(&a.cell) && !later.contains(&a.cell));
            lacks
        };
        let theirs = theirs.map(|(lacks, n)| (others(lacks), n));
        let ready = all && theirs.as_ref().is_some_and(|(lacks, n)| !near(n, lacks));
        let whole = theirs.as_ref().is_some_and(|(lacks, _)| lacks.is_empty());
        self.aim.iter_mut().for_each(|a| (a.ready, a.whole) = (ready, whole));
        // What this player stands on goes before the place they are about to be in, and that one before all else.
        let there = theirs.filter(|(lacks, _)| !lacks.is_empty());
        let wait = there.is_none();
        let own = own.filter(|(lacks, n)| wait || near(n, lacks)).zip(newest);
        let Some(((lacks, sees), frame)) = own.or(there.zip(from)) else { return };
        let asks = walks.with_own(frame, &sees.zone, lacks);
        let guesses = walks.guesses(frame, &sees.zone, &asks);
        let mut by_cube: BTreeMap<CellKey, CellAsk> = asks.into_iter().map(|a| (a.cell, a)).collect();
        // Large ones and near ones first.
        let first = sees.loading.first(by_cube.keys().map(|&cube| Lacking { cube, moves: false }).collect::<Vec<_>>());
        let want = |ask: CellAsk| Want { ask, whom: self.whom(s, &ask.cell, sees.loading.whom(&ask.cell)) };
        let wants: Vec<Want> = first.into_iter().filter_map(|l| by_cube.remove(&l.cube)).map(want).collect();
        cells.want(frame, sees.zone.clone(), wants, guesses, s.now);
    }

    fn give(
        &mut self,
        s: &Step<'_>,
        wanted: &Wanted<'_>,
        re: u32,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        #[cfg(test)]
        if self.mute {
            return;
        }
        let present = replica.frame();
        let (range, trail) = (s.all.range(&s.me), self.trail.as_ref());
        let Some(walks) = replica.walks() else { return };
        let whole = walks.is_whole();
        // Whoever has everything has worked out everything; and nobody has an old copy that is the newest there is any newer.
        let sure = |c: &CellKey, since: Frame| {
            whole
                || self.old_copies.contains_key(c)
                || !self.doubt.contains(c) && trail.is_some_and(|t| !old(t, range, &s.me, c, since, present))
        };
        let mut gave = walks.give(wanted, &sure);
        let given = |c: &&CellKey| {
            let is = |(a, says): (&CellAsk, &Says)| {
                matches!(says, Says::Here(_)) && (a.cell == **c || a.within && lies_in(c, &a.cell))
            };
            s.all.present(&wanted.asker, c).is_some() && wanted.cells.iter().zip(&gave.says).any(is)
        };
        let begin: Vec<CellKey> = self.old_copies.keys().filter(given).copied().collect();
        if let Some(has) = s.behind {
            // Whoever wants something that is on its way over with this player waits for it.
            let both = wanted.cells.iter().zip(&mut gave.says);
            both.filter(|(a, says)| **says == Says::NotWhole && has(&a.cell))
                .for_each(|(_, says)| *says = Says::NotYet);
        }
        if self.waits {
            // The same once it is about to go in.
            gave.says.iter_mut().filter(|says| **says == Says::NotWhole).for_each(|says| *says = Says::NotYet);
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
        self.begin_old(&begin, s.steps_before);
        let there = self.hand(s, wanted, re, gave, replica, agree, cells);
        if !wanted.only_hashes && agree.stating().is_some_and(|t| t.sends_parts()) {
            self.gave.asked(&wanted.asker, wanted.cells);
            // What every part has everybody is sent.
            self.gave.add(wanted.asker, there.0, there.1.into_iter().filter(|c| c.cell != EVERYTHING).collect());
        }
    }

    /// Somebody stores cells that they aren't in, as this machine has them now. They aren't told what changes in them.
    fn give_to_store(
        &mut self,
        s: &Step<'_>,
        (asker, re): (MemberKey, u32),
        (zone, asks): (&Zone, &[CellAsk]),
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
        cells: &mut Cells,
    ) {
        let (present, range, trail) = (replica.frame(), s.all.range(&s.me), self.trail.as_ref());
        let doubt = &self.doubt;
        let sure = |c: &CellKey, since: Frame| {
            !doubt.contains(c) && trail.is_some_and(|t| !old(t, range, &s.me, c, since, present))
        };
        let Some(gave) = replica.walks().map(|w| w.give_to_store(asker, asks, zone, &sure)) else { return };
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
            out.push((e, signed));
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
            let then = trail.at(at);
            let Some(walks) = own.walks() else { return };
            let whole = walks.is_whole();
            let sure = |c: &CellKey, since: Frame| {
                whole || !self.doubt.contains(c) && !old(trail, then.range(&s.me), &s.me, c, since, at)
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
        let had = self.trail.as_ref().and_then(|t| had(t, s.all, &s.me, cell, present));
        match world.cell_since(cell).filter(|_| world.has_cell(cell)) {
            Some(since) => Some((had.map_or(since, |h| h.max(since)).min(present), true)),
            // What went from memory was on the disk as this player had it last.
            None => self.elsewhere.as_ref().is_some_and(|e| e.may_have(cell)).then(|| (had.unwrap_or_default(), false)),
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
        let Some(world) = crate::api::snapshot_of(&*replica) else { return };
        let older: Vec<_> = asks.iter().map(|a| self.older(s, &world, &a.cell, present)).collect();
        let wanted = Wanted { asker, at, cells: asks, zone, guessed: &[], only_hashes: only_age, alone: true, most: 0 };
        let mut gave = Gives { at, ..Gives::none(asks.len(), Says::NotWhole) };
        if only_age {
            gave.says = older.iter().map(|o| o.map_or(Says::NotWhole, |(f, _)| Says::Older(f))).collect();
        } else {
            if let Some(walks) = replica.walks() {
                gave = walks.give(&wanted, &|_, _| true);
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
        }
        self.hand(s, &wanted, re, gave, &*replica, agree, cells);
    }

    /// `from`'s word on older copies, or one of them.
    fn take_older(&mut self, s: &Step<'_>, from: (MemberKey, bool), came: &Came<'_>, replica: &mut dyn Replica) {
        let (ends, present) = (replica.ends(), replica.frame());
        let (Some(trail), Some(places)) = (&self.trail, replica.places()) else { return };
        let linked = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        let at = At { me: &s.me, now: s.now, all: s.all, trail, ends: &ends, linked: &linked, others: &[], present };
        if let Err(why) = self.handed.take_older(from, came, &at, places) {
            self.counts.wrong += 1;
            let who = crate::leave::player(from.0);
            self.said.push(format!("regions: {who} gave an older copy as of frame {} wrongly: {why:?}", came.at.0));
        }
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
        let range = s.all.range(&s.me);
        let mut handed = std::mem::take(&mut self.handed);
        // An older copy of its own is no reason to stop looking.
        let here = |c: &CellKey| {
            let since = world.cell_since(c).filter(|_| world.has_cell(c));
            since.is_some_and(|since| !self.doubt.contains(c) && !old(trail, range, &s.me, c, since, present))
        };
        // What is on its way from where it is kept is waited for, however long that takes: it is read and stepped on threads of their own.
        let kept = |c: &CellKey| self.elsewhere.as_ref().is_some_and(|e| e.is_coming(c));
        let soon = |c: &CellKey| kept(c) || cells.may_come(c, &|m| !self.over.contains(m));
        let older = |c: &CellKey| self.older(s, &world, c, present).map(|(f, _)| f);
        let at =
            At { me: &s.me, now: s.now, all: s.all, trail, ends: &ends, linked: &linked, others: &others, present };
        let next = handed.look(&at, &Own { here: &here, soon: &soon, older: &older });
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
        for e in next.other {
            let cell = match e {
                Else::Empty(cell, from) => {
                    empty.entry(from).or_default().push(cell);
                    continue;
                }
                Else::Own(cell) => cell,
            };
            if self.older(s, &world, &cell, present).is_some_and(|(_, in_memory)| in_memory) {
                // As if somebody else had given it.
                let asks = [CellAsk { cell, within: false, have: None }];
                let (asker, zone) = (s.me, &zone);
                let w = Wanted {
                    asker,
                    at: as_of,
                    cells: &asks,
                    zone,
                    guessed: &[],
                    only_hashes: false,
                    alone: true,
                    most: 0,
                };
                let gave = replica.walks().map(|r| r.give(&w, &|_, _| true));
                let taken = gave.zip(replica.places()).and_then(|(gave, places)| {
                    let says = [(asks[0], gave.says[0])];
                    let came = Came { at: gave.at, cells: &says, zone, rest: gave.rest, bytes: &gave.bytes };
                    handed.take_older((s.me, true), &came, &at, places).ok()
                });
                if taken.is_none() {
                    handed.refuse([cell].iter());
                }
            } else if let Some(e) = &mut self.elsewhere {
                let (steps_before, over) = (s.steps_before, &self.over);
                e.wanted(&Lost { cell, alone: true, zone: &zone, trail, step: s, present, steps_before, over });
            }
        }
        self.handed = handed;
        let Some(places) = replica.places().filter(|_| !empty.is_empty()) else { return };
        let mut starts = Vec::new();
        for (from, all) in empty {
            // From when somebody came, or as soon after that as can still be stepped.
            let mut put = |at: Frame| places.empty_place(&all, at).is_some_and(|p| places.put_in(p).is_ok());
            if put(from) || put(present) {
                self.handed.begun(&all);
                starts.extend(all.iter().map(|&lowest| Start::Empty { lowest, size: [1; 3] }));
            }
        }
        self.began(&starts);
        self.starts.extend(starts);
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
        let at = At { me: &s.me, now: s.now, all: s.all, trail, ends: &ends, linked: &linked, others: &[], present };
        if let Err(why) = self.handed.take((from, signed), came, &at, places) {
            self.counts.wrong += 1;
            self.said.push(format!(
                "regions: {} gave their own place as of frame {} wrongly: {why:?}",
                crate::leave::player(from),
                came.at.0
            ));
        }
    }

    /// These cells began here, from this machine's word.
    fn began(&mut self, starts: &[Start]) {
        self.begun.extend(starts.iter().map(|s| match s {
            Start::Copy { cell, copy } => (*cell, Some(*copy)),
            Start::Empty { lowest, .. } => (*lowest, None),
        }));
    }

    /// Somebody else began the same cells from another copy, no older than this machine's: that one counts for everybody, so theirs are fetched.
    fn look_for_newer(&mut self, replica: &dyn Replica) {
        if self.begun.is_empty() {
            return;
        }
        let Some(world) = crate::api::snapshot_of(replica) else { return };
        // Of two as of one frame the one counts that the world names: somebody may have given two players different ones.
        let newer = |(c, own): &(&CellKey, &Option<Copied>)| {
            let counts = world.began(c).and_then(|b| b.copy);
            counts.is_some_and(|copy| own.is_none_or(|own| copy != own && copy.step >= own.step))
        };
        let theirs: Vec<CellKey> = self.begun.iter().filter(newer).map(|(c, _)| *c).collect();
        for c in theirs {
            self.begun.remove(&c);
            self.may_be_old([c]);
            self.next = None;
        }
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
        let taken = match Self::signed(s, &from, (came.at, came.zone), came.cells, proof, agree) {
            false => Err(NotTaken::Wrong("not signed")),
            true => replica.walks().map_or(Err(NotTaken::Whole), |w| w.take(came)),
        };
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
                    match says {
                        Says::Here(hash) => here.push((*ask, *hash)),
                        Says::Same => self.counts.same += 1,
                        _ => continue,
                    }
                    self.has_come(ask);
                }
                self.counts.came += here.len() as u64;
                let in_now = are_there(came.cells);
                let cubes: Vec<CellKey> = in_now.iter().map(|c| c.cell).collect();
                let alike = is_like_own(s, &*replica, came.at, &from, proof);
                self.compare(&cubes, alike.unwrap_or(true), s.now);
                self.came_in.add(from, came.at, in_now.iter().copied());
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
        let theirs: Vec<Lack> =
            self.came_at.iter().filter(|(_, giver, _)| giver == from).flat_map(|(.., cubes)| cubes).copied().collect();
        let gave = |c: &CellKey| theirs.iter().any(|t| t.cell == *c || t.within && lies_in(c, &t.cell));
        for c in cells.into_iter().filter(gave) {
            self.counts.told += u64::from(!self.doubt.contains(&c));
            self.prefer.insert(c, *from);
            self.may_be_old([c]);
            self.next = None;
        }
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

    /// These places are being worked out once more here ([`crate::returning`]), so nobody's version is taken by how many have it, and no player
    /// is asked, until that is in.
    pub fn are_worked_out_again(&mut self, cells: Option<BTreeSet<CellKey>>) {
        self.redone = cells.unwrap_or_default();
        // Nor is what they were asked before that: their answer would go in on top.
        self.even.retain(|c, _| !self.redone.contains(c));
    }

    /// Since when each of `others` has been apart from this player: since nobody asks for an action any more, if that is later.
    fn are_apart(&mut self, others: &BTreeSet<MemberKey>, now: HostTime) {
        self.apart_since.retain(|m, _| others.contains(m));
        for m in others {
            let since = self.apart_since.entry(*m).or_insert(now);
            if self.asking.contains(m) {
                *since = now.max(*since);
            }
        }
    }

    fn mend(&mut self, s: &Step<'_>, replica: &dyn Replica, agree: &mut dyn Agreement, cells: &mut Cells) {
        let Some(newest) = replica.parts_held().last().map(|(f, _)| *f) else { return };
        let pairs = agree.stating().map(|t| t.apart(newest)).unwrap_or_default();
        let others: BTreeSet<MemberKey> = pairs
            .iter()
            .filter(|(a, b)| s.me == *a || s.me == *b)
            .map(|(a, b)| if s.me == *a { *b } else { *a })
            .collect();
        self.are_apart(&others, s.now);
        if others.is_empty() {
            self.even.clear();
        }
        if self.mending.as_ref().is_some_and(|a| s.now >= a.until || !others.contains(&a.mend.other)) {
            self.mending = None;
        }
        if self.mending.is_none() {
            let due = |(m, since): &(&MemberKey, &HostTime)| {
                s.now >= since.plus(MEND_AFTER) && s.linked.contains(m) && !s.apart.contains(m)
            };
            let Some(other) = self.apart_since.iter().find(due).map(|(m, _)| *m) else { return };
            let Some((centres, Reach::Cells(n))) =
                s.all.range(&s.me).and_then(Range::centres).map(|c| (c.clone(), s.all.reach()))
            else {
                return;
            };
            self.counts.mends += 1;
            // Not again right after this one.
            self.apart_since.insert(other, s.now.plus(MEND_WITHIN));
            let mend = Mend::new(other, Zone { centres, cells: n }, pe_world::walk::ALL_FROM - 1);
            self.mending = Some(Apart { mend, asked: None, votes: None, until: s.now.plus(MEND_WITHIN) });
        }
        let Some(a) = &mut self.mending else { return };
        if a.asked.is_some_and(|(_, until)| s.now < until) {
            return;
        }
        let zone = a.mend.zone.clone();
        if let Some((found, votes)) = a.votes.take_if(|(_, votes)| !votes.is_empty()) {
            // Whoever hasn't answered by now has no word.
            let at = a.asked.map_or(newest, |(at, _)| at);
            self.mending = None;
            return self.decide(s, at, &found, &votes, own_hash(replica, at, &zone));
        }
        a.asked = Some((newest, s.now.plus(MEND_WAIT)));
        if !a.mend.is_over() {
            return cells.ask_hashes(s.line, a.mend.other, (newest, &zone), a.mend.asks(), s.now);
        }
        // The cells are known. Everybody who is present in one of them is asked for all, as of one frame.
        let found: Vec<CellAsk> =
            a.mend.found().keys().map(|&cell| CellAsk { cell, within: false, have: None }).collect();
        if found.is_empty() {
            self.mending = None;
            return;
        }
        let there = |m: &MemberKey| found.iter().any(|c| has_since(s.all, m, &c.cell).is_some());
        for m in s.linked.iter().filter(|m| there(m)) {
            cells.ask_hashes(s.line, *m, (newest, &zone), &found, s.now);
        }
        a.votes = Some((found, BTreeMap::new()));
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
        let Some(a) = self.mending.as_mut().filter(|a| a.mend.zone == *zone && a.asked.is_some_and(|(f, _)| f == at))
        else {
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

    /// Whose version of each cell counts, by what everybody present there has said.
    fn decide(
        &mut self,
        s: &Step<'_>,
        at: Frame,
        found: &[CellAsk],
        votes: &BTreeMap<MemberKey, Vec<Says>>,
        own: Option<impl Fn(&CellAsk) -> Hash>,
    ) {
        let Some(own) = own else { return };
        let (mut mine, mut theirs, mut even) = (0, 0, 0);
        for (i, ask) in found.iter().enumerate() {
            if self.redone.contains(&ask.cell) {
                continue;
            }
            let word = |(m, w): (&MemberKey, &Vec<Says>)| match w.get(i) {
                Some(Says::Here(h)) => Some((*m, *h)),
                _ => None,
            };
            let mut said: BTreeMap<MemberKey, Hash> = votes.iter().filter_map(word).collect();
            // Whoever had it by a link first, and then came there, has had it all that time.
            let had = |m: &MemberKey| {
                let since = [s.all.present(m, &ask.cell), s.all.linked(m, &ask.cell)].into_iter().flatten().min()?;
                Some((*m, since))
            };
            let since: Vec<(MemberKey, Frame)> = said.keys().chain([&s.me]).filter_map(had).collect();
            let later = later(&since, (at, s.hz), |m, f| self.trail.as_ref().is_some_and(|t| t.went_on(m, f)));
            said.retain(|m, _| !later.contains(m));
            let is = own(ask);
            match verdict((!later.contains(&s.me)).then_some(is), &said) {
                Verdict::Theirs(m) if said.get(&m) == Some(&is) => mine += 1,
                Verdict::Mine => mine += 1,
                Verdict::Theirs(m) => {
                    theirs += 1;
                    self.fetch_from(ask.cell, m);
                }
                Verdict::Even => {
                    even += 1;
                    said.iter().find(|(_, h)| **h != is).map(|(m, _)| self.even.insert(ask.cell, *m));
                }
            }
        }
        self.said.push(format!(
            "regions: {} cells differ from another player's: {mine} are right here, {theirs} are fetched again, {even} undecided",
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
        let is = |c: i128, since: u64| old(&t, now.range(&ME), &ME, &cell(c), Frame(since), Frame(1_000));
        assert!(is(5, 400) && !is(5, 500) && !is(5, 700), "told since frame 500");
        assert!(!is(0, 100), "nobody was there but me");
        assert!(is(20, 800) && !is(20, 1_001) && is(20, 950), "somebody is there now, and I'm not");
        let before = t.at(Frame(899));
        assert!(!old(&t, before.range(&ME), &ME, &cell(20), Frame(800), Frame(899)));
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

    /// Where most have it otherwise it is fetched from one of them, where one other stands against this machine it is shown, and taken if
    /// the player says so. Whoever says nothing has no vote.
    #[test]
    fn cells_that_differ_go_by_the_more_of_a_kind() {
        let mut w = Walking::default();
        let ask = |x| CellAsk { cell: cell(x), within: false, have: None };
        let found = [ask(1), ask(2), ask(3)];
        let h = |n: u8| Says::Here(Hash([n; 32]));
        let votes: BTreeMap<MemberKey, Vec<Says>> =
            [(A, vec![h(2), h(1), h(2)]), (B, vec![h(2), h(2), Says::NotWhole])].into();
        let nobody = Presences::default();
        w.decide(&moment(&nobody, &[], &[]), Frame(600), &found, &votes, Some(|_: &CellAsk| Hash([1; 32])));
        assert_eq!(w.doubt, [cell(1)].into());
        assert_eq!(w.prefer, [(cell(1), A)].into());
        assert_eq!(*w.even(), [(cell(3), A)].into());
        assert_eq!((w.take_theirs(&B), w.take_theirs(&A)), (0, 1));
        assert!(w.even().is_empty() && w.doubt.contains(&cell(3)));
        assert_eq!(w.counts().mended, 2);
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
            w.even.insert(cell(c), B);
        }
        w.are_worked_out_again(Some([cell(0)].into()));
        assert_eq!(*w.even(), [(cell(1), B)].into());
        let votes: BTreeMap<MemberKey, Vec<Says>> = [(A, vec![Says::Here(Hash([2; 32]))])].into();
        let found = [CellAsk { cell: cell(0), within: false, have: None }];
        w.decide(&moment(&all, &[], &[]), Frame(600), &found, &votes, Some(|_: &CellAsk| Hash([1; 32])));
        assert_eq!(*w.even(), [(cell(1), B)].into(), "it is being worked out");

        let more = OnceMore { changed: [cell(0), cell(1)].into(), stays: [cell(0)].into() };
        w.once_more(more, &ME, HostTime(0));
        assert_eq!((w.doubt.clone(), w.prefer.clone()), ([cell(1)].into(), [(cell(1), B)].into()));
        assert_eq!(w.came_at[0].2.iter().map(|l| l.cell).collect::<Vec<_>>(), [cell(1)]);
        let told = w.gave.due(&all, (HostTime(1), Frame(900)), 60);
        assert_eq!(told, [(A, vec![cell(0)])]);
    }

    /// (Regions, step 4b; @engine-architect) This player was too slow, and went on at 500 with their own version of a place where A was all
    /// along. Whom they stand against there is shown to nobody: A's counts, here and at A's, also where A was only linked to the place at
    /// first. What differs ten minutes later is something else, and left to both. Red with the two left to the player from the start.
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
            w.decide(&s, Frame(frame), &found, &votes, Some(|_: &CellAsk| Hash([1; 32])));
            (w.prefer, w.even)
        };
        let (none, theirs) = (BTreeMap::new, |m| BTreeMap::from([(cell(0), m)]));
        for linked in [false, true] {
            assert_eq!(after(ME, A, linked, 700), (theirs(A), none()), "linked first: {linked}");
            assert_eq!(after(A, ME, linked, 700), (none(), none()), "linked first: {linked}");
            let later = 700 + 600 * 60;
            assert_eq!(after(ME, A, linked, later), (none(), theirs(A)), "both choose");
            assert_eq!(after(A, ME, linked, later), (none(), theirs(ME)), "both choose");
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
            all,
            steps_before: 0,
            behind: None,
            ended: None,
        }
    }

    /// Of what only the other side had, that is fetched which somebody has who is here; what the last one there took with them stays
    /// as this machine has it. Red if one who had it before that counts, or if whoever is apart still isn't here.
    #[test]
    fn an_old_copy_stays_if_whoever_had_it_since_is_gone() {
        // I stand in cell 0. While we were apart, A was in cell 30 until B came there, and then in 20. B is gone.
        let t = trail(&[(ME, 10, 16.0), (A, 100, 30.5 * 32.0), (A, 500, 20.5 * 32.0), (B, 501, 30.5 * 32.0)]);
        let all = t.at(Frame(900));
        let w = Walking { trail: Some(t), ..Walking::default() };
        let (theirs, entries) = ([A, B].into(), BTreeMap::new());
        let j = Join { theirs: &theirs, from: Frame(50), to: Frame(800), entries: &entries };
        let cells = [cell(20), cell(30), cell(40)].into();
        let of = |linked: &[MemberKey]| w.nobody_gives(&j, &moment(&all, linked, linked), &cells, Frame(900));
        assert_eq!(of(&[A]), [cell(30), cell(40)].into(), "A left it before B came");
        assert_eq!(of(&[A, B]), [cell(40)].into());
    }

    /// Such a copy begins once this player comes there, and everybody is told with the hash it had. It is fetched after all if
    /// somebody turns up who had it since. Red if it is told of at once, or with the hash of the running place.
    #[test]
    fn an_old_copy_begins_when_somebody_comes_there() {
        let t = trail(&[(ME, 10, 5.5 * 32.0), (A, 100, 20.5 * 32.0), (ME, 1_000, 16.0)]);
        let (before, after) = (t.at(Frame(900)), t.at(Frame(1_100)));
        let mut w = Walking { trail: Some(t), ..Walking::default() };
        w.old_copies = [0, 20, 30].map(|c| (cell(c), (Frame(40), Some(Hash([c as u8; 32]))))).into();
        w.look_at_old(&moment(&before, &[], &[]), Frame(900), || None);
        assert!(w.starts.is_empty() && w.doubt.is_empty() && w.old_copies.len() == 3);
        w.look_at_old(&moment(&after, &[A], &[A]), Frame(1_100), || None);
        let copy = Copied { hash: Hash([0; 32]), step: 40 };
        assert_eq!(w.take_starts(), [Start::Copy { cell: cell(0), copy }]);
        assert!(w.doubt.is_empty(), "A isn't one with this side yet");
        w.look_at_old(&moment(&after, &[A], &[]), Frame(1_100), || None);
        assert_eq!((w.doubt.clone(), w.old_copies.len()), ([cell(20)].into(), 1));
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
    /// isn't, for that action was stepped with it. Red without that, and with everything asked for again.
    #[test]
    fn what_came_before_a_late_action_from_before_it_is_asked_for_again() {
        let mut w = Walking { read: Frame(900), ..Walking::default() };
        let one = |x| Lack { cell: cell(x), within: false };
        w.came_at = [(Frame(1_000), A, vec![one(1), one(2)]), (Frame(980), B, vec![one(3)])].into();
        w.changed_from(Frame(1_000));
        assert!(w.doubt.is_empty() && w.came_at.len() == 2);
        w.changed_from(Frame(990));
        assert_eq!((w.doubt.clone(), w.counts().again), ([cell(1), cell(2)].into(), 2));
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
            let (apart, doubt) = (&none, &doubt);
            let by = By { me: ME, takes: 0.1, present, as_of: Frame(newest), trail: &t, far: &[], apart, doubt };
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
