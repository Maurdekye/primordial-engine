//! (Regions, step 3d) What a member states of its part of a world, several times a second: enough for everybody to see that
//! all parts fit together (agreement.md 3b).
//!
//! With regions nobody holds a whole world, so there is no root to compare. A member states instead, for each other one, a
//! hash over what they both have, one over all it has told them and one over all they have told it. If the statements of
//! everybody at one frame fit, and nobody misses anything, only one world is possible there: each frame follows from the
//! one before and the actions, and whatever comes in from elsewhere was told.
//!
//! This module holds the statement and the hash over what two members both have. The world says what is in it, pe-agree
//! signs, sends and compares it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Excluded, Unbounded};

use pe_core::coords::MAX_LEVEL;

use crate::cubes::octant_of;
use crate::ids::{CellKey, EntryRef, Hash, Hasher, MemberKey, ObjectId};
use crate::presence::walking::CellAsk;
use crate::presence::{Presences, Range, Trail, Zone};
use crate::{Frame, MAX_MEMBERS};

/// The most things a statement names, of each kind. Whoever guesses more says so ([`Stated::more`]). A pile of guesses ends only if all of it is named within one round, so it is
/// far more than there usually are (@chunks-reviewer, @engine-architect): 16 bytes each, 64 KB for a full list.
pub const MAX_THINGS: usize = 4_096;
/// The most places it names. Whoever has just come somewhere misses the cells of every level around them.
pub const MAX_LACKS: usize = 512;

/// The first 16 bytes of a hash. Nobody finds two contents with one of these by trying: that takes about 2^64 of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Short(pub [u8; 16]);

impl From<Hash> for Short {
    fn from(h: Hash) -> Short {
        let mut s = [0; 16];
        s.copy_from_slice(&h.0[..16]);
        Short(s)
    }
}

/// Two members don't have the same of what they told each other, or of the actions that both were to have, at the newest frame that both have stated ([`Stating::told_unlike`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToldUnlike {
    pub who: MemberKey,
    pub at: Frame,
    /// Of what this member told them; of what they told this member.
    pub told: bool,
    pub got: bool,
    /// Of the actions that both were to have ([`With::acts`]).
    pub acts: bool,
    /// The newest frame at which they do have the same, both ways. The hashes run over all before it, so nothing had parted up to there.
    pub fits: Option<Frame>,
}

/// What a member states about itself and one other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct With {
    pub member: MemberKey,
    /// Over what both have ([`shared`]).
    pub both: Short,
    /// Over what the two leave out of that, since one of them lacks or guesses it ([`left_out`]): with the same here both know of the same guesses, whatever else they have otherwise.
    pub left: Short,
    /// Over all it told the other, frame by frame, since the two were both here.
    pub told: Short,
    /// Over all it was told by the other.
    pub got: Short,
    /// Over the actions that both were to have: those in a place both had at their frame, and those in none. Or [`With::not_in_yet`].
    pub acts: Short,
    /// From which frame on `told`, `got` and `acts` count, if the two were apart: neither got then what the other told
    /// ([`crate::holding`]). The two name the later one of theirs, and until they name the same there is nothing to compare.
    pub since: Frame,
}

impl With {
    /// What `signer` states instead of [`With::acts`] as long as something that the other one did apart from it isn't in its world yet. The actions count only from where the two hear each other again, so by those
    /// alone nobody else could tell: whoever is done with their own return took the other's places for right, and with them the world of before it (case 44, `l44-739a`; @chunks-reviewer).
    ///
    /// Its own for each member: two who both hold something of the other's back don't have the same either.
    pub fn not_in_yet(signer: &MemberKey) -> Short {
        let mut s = [0; 16];
        s.copy_from_slice(&signer.0[..16]);
        Short(s)
    }
}

/// Whether one of the two says that what the other one did apart from it isn't in its world yet ([`With::not_in_yet`]).
pub fn still_apart(a: (&MemberKey, &Stated), b: (&MemberKey, &Stated)) -> bool {
    let says = |x: (&MemberKey, &Stated), y: &MemberKey| x.1.with(y).is_some_and(|w| w.acts == With::not_in_yet(x.0));
    says(a, b.0) || says(b, a.0)
}

/// A place that a member should have and in which something is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lack {
    pub cell: CellKey,
    /// The same goes for every smaller cell in it.
    pub within: bool,
}

impl Lack {
    /// Whether it says all that `other` does.
    pub fn covers(&self, other: &Lack) -> bool {
        if self.cell == other.cell {
            return self.within || !other.within;
        }
        self.within && octant_of(&self.cell, &other.cell).is_some()
    }

    /// Whether the two have a cell in common.
    pub fn meets(&self, other: &Lack) -> bool {
        self.cell == other.cell
            || self.within && octant_of(&self.cell, &other.cell).is_some()
            || other.within && octant_of(&other.cell, &self.cell).is_some()
    }
}

/// `lacks` as a statement names them: in order, without those that others among them cover.
pub fn outermost(lacks: impl IntoIterator<Item = Lack>) -> Vec<Lack> {
    let mut all: Vec<Lack> = lacks.into_iter().collect();
    // Whatever covers one comes before it.
    all.sort_unstable_by(|a, b| b.cell.level.cmp(&a.cell.level).then(b.within.cmp(&a.within)).then(a.cmp(b)));
    all.dedup();
    let mut within = Cubes::default();
    all.retain(|l| !within.cover(l, l.within));
    all.sort_unstable();
    all
}

/// `lacks`, as [`outermost`] leaves them, in no more than `most`: the smallest are named by the cubes around them, with all in those, until they
/// fit. That says that more is missing than is, so for a while less is compared, and settling goes on where somebody else has all of the larger
/// one. Whoever only says that there is more keeps everybody from settling in any case: somebody who has just come to a place with thousands of
/// things in it misses that many.
pub fn at_most(most: usize, mut lacks: Vec<Lack>) -> Vec<Lack> {
    while lacks.len() > most {
        let Some(level) = lacks.iter().map(|l| l.cell.level).min().filter(|l| *l < MAX_LEVEL) else { break };
        let around = |l: Lack| match l.cell.level == level {
            true => Lack { cell: CellKey { level: level + 1, c: l.cell.c.map(|c| c >> 1) }, within: true },
            false => l,
        };
        lacks = outermost(lacks.into_iter().map(around));
    }
    lacks
}

/// Whether [`outermost`] would leave `lacks` as they are. It comes from others, so it costs no more than looking each up on
/// every level that a cube of theirs is on.
fn is_outermost(lacks: &[Lack]) -> bool {
    let mut all = Cubes::default();
    lacks.iter().filter(|l| l.within).for_each(|l| all.add(&l.cell));
    lacks.windows(2).all(|w| w[0] < w[1])
        && lacks.iter().all(|l| !all.around(&l.cell) && (l.within || !all.has(&l.cell)))
}

/// Whether a message may name these places so: at most [`MAX_LACKS`], as [`outermost`] leaves them.
pub fn are_places(all: &[Lack]) -> bool {
    all.len() <= MAX_LACKS && all.iter().all(|l| crate::cubes::is_cube(&l.cell)) && is_outermost(all)
}

/// Cubes that stand for all in them, by level.
#[derive(Default)]
struct Cubes(BTreeMap<i32, BTreeSet<[i128; 3]>>);

impl Cubes {
    fn add(&mut self, c: &CellKey) {
        self.0.entry(c.level).or_default().insert(c.c);
    }

    fn has(&self, c: &CellKey) -> bool {
        self.0.get(&c.level).is_some_and(|of| of.contains(&c.c))
    }

    /// Whether one of them is around `c`, but isn't `c` itself.
    fn around(&self, c: &CellKey) -> bool {
        self.0.range((Excluded(c.level), Unbounded)).any(|(level, of)| {
            let up = level - c.level;
            // The cube of everything lies above all levels, in its one place.
            of.contains(&if *level > MAX_LEVEL { crate::cubes::EVERYTHING.c } else { c.c.map(|x| x >> up) })
        })
    }

    /// Whether they cover `l`; if not and with `add`, it is one of them from here on.
    fn cover(&mut self, l: &Lack, add: bool) -> bool {
        let covered = self.has(&l.cell) || self.around(&l.cell);
        if !covered && add {
            self.add(&l.cell);
        }
        covered
    }
}

/// Of the frames that are stated and lie further back, every one that is a multiple of this many steps stays until it is settled, for all the same ones: what is stated of it, and what it takes to state it anew.
/// So whoever is far behind, or steps a long time again, still states some of the frames that the others do.
pub const THIN: u64 = 10;

/// A member's part of the world at one frame, as that member states it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stated {
    pub frame: Frame,
    /// Up to where everything was settled for it when it signed this, never past `frame`.
    pub settled: Frame,
    /// From where on what its author has stated can still be put right, never past `frame`: 0 as a rule. Something it stated of an earlier
    /// frame before this is wrong by now, and it is too far behind to state that anew.
    pub from: Frame,
    /// The actions it was computed with: the set digest of the last one of every chain ([`crate::set_digest`]). Zeros once not
    /// everybody gets every action (step 5): then only [`With::acts`] says something of them.
    pub actions: Hash,
    /// Over what lies in no cell and follows from the actions alone: members, their rights, settings.
    pub common: Short,
    /// Everybody else who counts at this frame, by key.
    pub with: Vec<With>,
    /// The places it should have and hasn't got whole ([`outermost`]).
    pub lacks: Vec<Lack>,
    /// The things it holds only as a guess, in order: something it couldn't know has gone into them.
    pub open: Vec<ObjectId>,
    /// It misses or guesses more than it names.
    pub more: bool,
    /// Things that somebody else stated as open here, and that it has for real, in order.
    pub vouched: Vec<ObjectId>,
    /// Things that somebody else stated as open here or a moment ago, and that it has only as an old copy, though it is there, in order. Its silence would count as a proof that such a thing isn't there
    /// ([`Self::is_whole`]). It is no guess of its own: nothing goes by it but that whoever has the thing for real tells it, and that the two aren't compared by it (@chunks-reviewer).
    ///
    /// Each with the frame up to which it is known to be right as it is here. Whoever guesses something names that here as well: with the frame of the statement if they have been there all the while and
    /// worked it out, for then nobody has it any newer, and else with the one up to which it was certain. If nobody has it for real, the latest of all these counts ([`Stating::newest_copies`]).
    pub copies: Vec<(ObjectId, Frame)>,
}

impl Stated {
    /// Whether it is put together right: everything in order, once, and within the limits; `signer` not among the others.
    pub fn is_well_formed(&self, signer: &MemberKey) -> bool {
        fn ordered<T: Ord>(v: &[T]) -> bool {
            v.windows(2).all(|w| w[0] < w[1])
        }
        ordered(&self.with.iter().map(|w| w.member).collect::<Vec<_>>())
            && self.settled <= self.frame
            && self.from <= self.frame
            && self.with.len() < MAX_MEMBERS
            && self.with.iter().all(|w| w.member != *signer && w.since <= self.frame)
            && [self.open.len(), self.vouched.len(), self.copies.len()].iter().all(|&n| n <= MAX_THINGS)
            && are_places(&self.lacks)
            && ordered(&self.open)
            && ordered(&self.vouched)
            && self.copies.windows(2).all(|w| w[0].0 < w[1].0)
            && self.copies.iter().all(|(_, f)| *f <= self.frame)
    }

    /// What it states about `member`.
    pub fn with(&self, member: &MemberKey) -> Option<&With> {
        self.with.binary_search_by(|w| w.member.cmp(member)).ok().map(|i| &self.with[i])
    }

    /// Whether it has all it should, for real.
    pub fn is_whole(&self) -> bool {
        self.lacks.is_empty() && self.open.is_empty() && self.copies.is_empty() && !self.more
    }
}

/// Something that a statement names as a guess.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guessed {
    Thing(ObjectId),
    Place(Lack),
}

/// Who is where, at a frame everybody has all actions of.
pub trait Ranges {
    /// Whether `by` should have all that `of` should in the place `lack` names, on every level it speaks of.
    fn has_all(&self, by: &MemberKey, of: &MemberKey, frame: Frame, lack: &Lack) -> bool;
    /// (Regions, step 4a) Whether only somebody `silent` could still say how that really is at `frame`: whoever else was there is among `unsure`, who have stated that they don't know it
    /// either. It stays a guess until the silent one is back or their end is known, and holds nobody up that long.
    fn waits_for_silent(
        &self,
        what: Guessed,
        unsure: &BTreeSet<MemberKey>,
        frame: Frame,
        silent: &BTreeSet<MemberKey>,
    ) -> bool {
        let _ = (what, unsure, frame, silent);
        false
    }
    /// The cell that the thing `x` lies in here at `frame`, as this machine has it; `None` if it can't say.
    fn place_of(&self, x: ObjectId, frame: Frame) -> Option<CellKey> {
        let _ = (x, frame);
        None
    }
}

/// What the others state about themselves at a frame that goes into this member's own statement there. When it changes, the
/// frame is stated again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// Where each of them misses something: left out of what the two are compared by.
    pub lacks: BTreeMap<MemberKey, Vec<Lack>>,
    /// What each of them only guesses: left out as well, and whoever has it for real says so.
    pub open: BTreeMap<MemberKey, Vec<ObjectId>>,
    /// What each of them has only as an old copy: the same, but nobody goes by it who has only a copy themselves. Else two of them would keep each other asking for good.
    pub copies: BTreeMap<MemberKey, Vec<ObjectId>>,
    /// What any of them guessed in the round before this frame: whoever has it only as a copy goes on naming it until they have been told how it is. A change of this alone is no reason to state a frame again.
    pub still: BTreeSet<ObjectId>,
}

/// [`Ranges`] by the presences that everybody signed.
pub struct SignedRanges<'a> {
    trail: &'a Trail,
    /// Of the frame asked for last: a statement may lack many places.
    last: RefCell<Option<(Frame, Presences)>>,
}

impl<'a> SignedRanges<'a> {
    pub fn new(trail: &'a Trail) -> Self {
        SignedRanges { trail, last: RefCell::new(None) }
    }
}

impl Ranges for SignedRanges<'_> {
    fn has_all(&self, by: &MemberKey, of: &MemberKey, frame: Frame, lack: &Lack) -> bool {
        // A state at a frame has stepped those below it.
        let before = Frame(frame.0.saturating_sub(1));
        let mut last = self.last.borrow_mut();
        if last.as_ref().is_none_or(|(f, _)| *f != before) {
            *last = Some((before, self.trail.at(before)));
        }
        let Some((_, now)) = &*last else { return false };
        match (now.range(by), now.range(of)) {
            (Some(by), Some(of)) => range_has_all(by, of, lack),
            // Who is nowhere should have nothing.
            (_, None) => true,
            (None, _) => false,
        }
    }
}

/// Whether `by` holds every cell of `of`'s that `lack` speaks of.
pub fn range_has_all(by: &Range, of: &Range, lack: &Lack) -> bool {
    if by.is_everywhere() {
        return true;
    }
    let cube = lack.cell;
    if cube.level <= MAX_LEVEL && of.holds(&cube) && !by.holds(&cube) {
        return false;
    }
    if !lack.within {
        return true;
    }
    if of.is_everywhere() {
        return false;
    }
    (of.floor()..cube.level.min(MAX_LEVEL + 1)).all(|level| {
        let Some((mut lo, mut hi)) = of.span(level) else { return true };
        if cube.level <= MAX_LEVEL {
            // Its part in the cube.
            let up = cube.level - level;
            for a in 0..3 {
                lo[a] = lo[a].max(cube.c[a] << up);
                hi[a] = hi[a].min(((cube.c[a] + 1) << up) - 1);
            }
        }
        let none = (0..3).any(|a| lo[a] > hi[a]);
        none || by.span(level).is_some_and(|(from, to)| (0..3).all(|a| from[a] <= lo[a] && hi[a] <= to[a]))
    })
}

impl Heard {
    /// The places left out of what this member, who lacks `mine`, and `other` are compared by: where either misses something.
    pub fn left_out(&self, mine: &[Lack], other: &MemberKey) -> Vec<Lack> {
        outermost(mine.iter().chain(self.lacks.get(other).into_iter().flatten()).copied())
    }

    /// The things left out of it: what either only guesses.
    pub fn guessed(&self, mine: &[ObjectId], other: &MemberKey) -> Vec<ObjectId> {
        let theirs = [&self.open, &self.copies].into_iter().filter_map(|of| of.get(other)).flatten();
        let all: BTreeSet<ObjectId> = mine.iter().chain(theirs).copied().collect();
        all.into_iter().collect()
    }

    /// Everything that somebody else only guesses, or has only as an old copy.
    pub fn asked(&self) -> BTreeSet<ObjectId> {
        self.open.values().chain(self.copies.values()).flatten().copied().collect()
    }
}

/// A cell that two members both have whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SharedCell {
    pub cell: CellKey,
    /// All that lies in it, with what happened to it so far: so two parts that differed once and are equal again still
    /// differ in this.
    pub hash: Hash,
}

/// The hash over what two members both have at a frame, the same for both of them:
/// - `cells`: those both have whole, that hold anything or where anything happened, in order;
/// - `things`: those both compute that lie in no such cell, each with its hash, in order: a heap that reaches from a cell
///   only one of them has into the other's (@chunks-reviewer);
/// - `left`: the places left out because one of the two misses something there, [`outermost`] of what either lacks; and
/// - `guessed`: the things left out because one of the two only guesses them, in order.
///
/// With the last two in it, the two compare the same cells and things, or see that they don't.
///
/// Hashed as one list and never added up: who can choose what is in a cell could make two sums equal.
pub fn shared(cells: &[SharedCell], things: &[(ObjectId, Hash)], left: &[Lack], guessed: &[ObjectId]) -> Short {
    debug_assert!(cells.windows(2).all(|w| w[0].cell < w[1].cell) && things.windows(2).all(|w| w[0].0 < w[1].0));
    let mut h = Hasher::new("pe.stated.shared.v1");
    let cube = |h: &mut Hasher, c: &CellKey| {
        h.write(&c.level.to_le_bytes());
        for x in c.c {
            h.write(&x.to_le_bytes());
        }
    };
    for n in [cells.len(), things.len(), left.len(), guessed.len()] {
        h.write_u64(n as u64);
    }
    for c in cells {
        cube(&mut h, &c.cell);
        h.write_hash(&c.hash);
    }
    for (id, hash) in things {
        h.write(&id.to_u128().to_le_bytes()).write_hash(hash);
    }
    for l in left {
        cube(&mut h, &l.cell);
        h.write_u8(u8::from(l.within));
    }
    for id in guessed {
        h.write(&id.to_u128().to_le_bytes());
    }
    h.finish().into()
}

/// The hash over the last two of [`shared`] alone.
///
/// What nobody has for real ends as a guess only once everybody has heard of it: whoever has it for certain vouches for it then. By [`With::both`] that can't be told from two who have some other place otherwise, and
/// that difference is put right only once neither guesses anything. So each waited for the other, for minutes (case 46, `l46-905`; @chunks-reviewer).
pub fn left_out(left: &[Lack], guessed: &[ObjectId]) -> Short {
    let mut h = Hasher::new("pe.stated.left.v1");
    h.write_u64(left.len() as u64).write_u64(guessed.len() as u64);
    for l in left {
        h.write(&l.cell.level.to_le_bytes());
        for x in l.cell.c {
            h.write(&x.to_le_bytes());
        }
        h.write_u8(u8::from(l.within));
    }
    for id in guessed {
        h.write(&id.to_u128().to_le_bytes());
    }
    h.finish().into()
}

/// A cell as a state has it, for whoever stores it (regions, `47-storing-far-places.md` 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellIs {
    pub cell: CellKey,
    /// Over what lies in it, marks included; [`Hash::ZERO`] if nothing does.
    pub hash: Hash,
    /// Nothing in it is a guess, and it is here.
    pub sure: bool,
}

/// A member's part of one state, as its world has it ([`state`]).
pub trait Part: std::fmt::Debug + Send + Sync {
    /// The hash over what lies in no cell and follows from the actions alone.
    fn common(&self) -> Hash;
    /// The hash over what every part has: [`Self::common`], what lies in no cell, and what lies in the largest cells. Whoever
    /// starts in a part compares it with a second member's. `None` where some of it is a guess here.
    fn common_word(&self) -> Option<Hash> {
        None
    }
    /// The places that `me` should have and hasn't got as they really are ([`outermost`]).
    fn lacks(&self, me: &MemberKey) -> Vec<Lack>;
    /// The cells that `me` came into a moment ago, after somebody else who is in them, and has only as they were before that one came: each by itself, in order. Whoever states what lies
    /// there as if it were right differs from that one at this frame, nobody ever states it anew, and nothing settles past it for a while; two who run side by side come into the next place before
    /// that ([`crate::statement::state`]).
    ///
    /// - **Only where the other one is in this very state, and was there first,** by what both have signed: then somebody has it. Two who come in at once both state what they have, or each would wait for the other.
    /// - **Only for a moment.** What stays old for longer is stated as it is, so that a difference shows and is put right.
    fn came_second(&self, me: &MemberKey) -> Vec<Lack> {
        let _ = me;
        Vec::new()
    }
    /// The same of the cells that `me` came into longer ago than that: somebody who has them has been there all the while, and they are still old. That shouldn't be. For the log.
    fn stays_old(&self, me: &MemberKey) -> Vec<CellKey> {
        let _ = me;
        Vec::new()
    }
    /// The objects here that are a guess, in order, each with the cell it lies in; but for those that its member doesn't need there
    /// and only still keeps.
    fn open(&self) -> Vec<(ObjectId, Option<CellKey>)>;
    /// (Every player holds the whole domain) Those of [`Self::open`], in order, that are a guess only because they went by an old copy of a place, and after them those that may end in the same way though they went by none. If nobody has them for
    /// real, nobody ever will, and one of those who guess them says how they are ([`Stating::is_ours_to_say`]).
    fn leaning(&self) -> Vec<ObjectId> {
        Vec::new()
    }
    /// If `me` would know how `x` is by where they are, and has it only as an old copy all the same: up to which frame that is right.
    fn copy_of(&self, me: &MemberKey, x: ObjectId) -> Option<Frame> {
        let _ = (me, x);
        None
    }
    /// What is a guess here, each with the frame up to which it was certain; `None` if its member has worked it out all the while since before that. In order.
    fn guesses(&self) -> Vec<(ObjectId, Option<Frame>)> {
        Vec::new()
    }
    /// Whether it has `x` as it really is, or knows that it is gone. `me`: its member. What lies in a cell out of their range they know only
    /// from a copy that nothing can have made old since.
    fn knows(&self, me: &MemberKey, x: ObjectId) -> bool;
    /// The cells that two members both have in range that hold anything, but for `left`, each with all that lies in it, in
    /// order. Under [`crate::cubes::EVERYTHING`] what has no place in the world, which every machine has. None if either is
    /// nowhere.
    fn cells(&self, a: &MemberKey, b: &MemberKey, left: &[Lack]) -> Vec<SharedCell>;
    /// Whether `cell` is one of those, or would be if it held anything.
    fn shares(&self, a: &MemberKey, b: &MemberKey, cell: &CellKey, left: &[Lack]) -> bool;
    /// The thing `x` is a part of: the cell it lies in and its hash.
    fn thing(&self, x: ObjectId) -> Option<(CellKey, Hash)>;
    /// Whether `who` has `cell` in range, and nobody else.
    fn alone(&self, who: &MemberKey, cell: &CellKey) -> bool;
    /// [`Ranges::has_all`] in this state.
    fn has_all(&self, by: &MemberKey, of: &MemberKey, lack: &Lack) -> bool;
    /// [`Ranges::waits_for_silent`] in this state.
    fn waits_for_silent(&self, what: Guessed, unsure: &BTreeSet<MemberKey>, silent: &BTreeSet<MemberKey>) -> bool {
        let _ = (what, unsure, silent);
        false
    }
    /// (Regions, step 3c) The hash over what lies in the cells that `ask` speaks of: the same for whoever has the same there.
    /// [`Hash::ZERO`], the default, for a world that nobody walks in.
    fn asked(&self, ask: &CellAsk, zone: &Zone) -> Hash {
        let _ = (ask, zone);
        Hash::ZERO
    }
    /// (Regions, step S) The cells here that are others than in `than`, an earlier state of the same machine, or whose word on being
    /// a guess is; with `None`, all that hold anything. In order. It costs what differs, whatever else there is. What isn't here any more isn't named: it isn't this machine's to speak of.
    fn changed(&self, than: Option<&dyn Part>) -> Vec<CellIs> {
        let _ = than;
        Vec::new()
    }
    /// These cells as they are here, in order; an empty one too. One that isn't here itself is named as not sure. It costs them, whatever else there is.
    fn cells_as_they_are(&self, cells: &std::collections::BTreeSet<CellKey>) -> Vec<CellIs> {
        let _ = cells;
        Vec::new()
    }
    /// (Every player holds the whole domain) Whether this machine had only a copy of `cell` in this very state, and somebody may have changed it since. What has
    /// come in after it makes the present world right, not this one.
    fn is_old(&self, cell: &CellKey) -> bool {
        let _ = cell;
        false
    }
    /// The same for a frame that can't be stated any more ([`Passed::forgot`]): without what only a statement takes, [`Self::lacks`] and
    /// [`Self::knows`], and never asked itself what has [changed](Self::changed). `None` if there is nothing to be saved by it.
    fn for_looking_back(&self) -> Option<std::sync::Arc<dyn Part>> {
        None
    }
    /// Whether it is what [`Self::for_looking_back`] left.
    fn is_lean(&self) -> bool {
        false
    }
    /// For [`Self::changed`], which only compares its own kind.
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        None
    }
}

/// What a member told each of the others and was told by them (12-who-needs-what.md).
pub trait Passed {
    /// The running hash ([`chained`]) over all it told `to` in the frames below `at`, and for `at`.
    fn told(&self, to: &MemberKey, at: Frame) -> Short;
    /// The same over all that `from` told it.
    fn got(&self, from: &MemberKey, at: Frame) -> Short;
    /// The same over the actions that both it and `other` were to have: those in a place both had, or in none.
    fn acts(&self, other: &MemberKey, at: Frame) -> Short;
    /// [`With::since`] at `at`.
    fn since(&self, other: &MemberKey, at: Frame) -> Frame {
        let _ = (other, at);
        Frame(0)
    }
    /// The things that both it and `other` compute, though they lie in no cell that both have in range; `None` while it can't
    /// say yet.
    fn both(&self, other: &MemberKey, at: Frame) -> Option<Vec<ObjectId>>;
    /// What it leaves out of [`Self::both`] at `at`, with everybody, since it has that only as a copy, in order. Once one of these has come for real, the frame would be stated otherwise, though
    /// nothing else in its state is another.
    fn left_out(&self, at: Frame) -> Vec<ObjectId> {
        let _ = at;
        Vec::new()
    }
    /// The first frame of which it can still say all this as it was: the hashes over older ones have gone on.
    fn from(&self) -> Frame {
        Frame(0)
    }
    /// Whether it can't say it of `at` any more, since it no longer keeps where things were then.
    fn forgot(&self, at: Frame) -> bool {
        let _ = at;
        false
    }
}

/// Nobody told anybody anything, and nobody computes what lies in another's cells.
#[derive(Clone, Copy, Debug, Default)]
pub struct NothingPassed;

impl Passed for NothingPassed {
    fn told(&self, _: &MemberKey, _: Frame) -> Short {
        Short::default()
    }
    fn got(&self, _: &MemberKey, _: Frame) -> Short {
        Short::default()
    }
    fn acts(&self, _: &MemberKey, _: Frame) -> Short {
        Short::default()
    }
    fn both(&self, _: &MemberKey, _: Frame) -> Option<Vec<ObjectId>> {
        Some(Vec::new())
    }
}

/// What `me` states of `part`, its part of the world at `frame`, computed with `actions`. `counts` are all who count there,
/// and `heard` is what the others state. `None` while `passed` can't say what else is computed by two of them.
pub fn state(
    part: &dyn Part,
    me: &MemberKey,
    (frame, actions): (Frame, Hash),
    counts: &[MemberKey],
    heard: &Heard,
    passed: &dyn Passed,
) -> Option<Stated> {
    let (exact, mut open) = (part.lacks(me), Vec::new());
    // Whoever guesses a thing guesses the cell it lies in as well, so it is named only where that isn't theirs. By the places as they are: a larger one
    // named for them may be around such a cell, and nobody would hear of the guess (@chunks-reviewer).
    for (x, cell) in part.open() {
        let one = cell.map(|cell| Lack { cell, within: false });
        if !one.is_some_and(|one| exact.iter().any(|l| l.covers(&one))) {
            open.push(x);
        }
    }
    let mut lacks = at_most(MAX_LACKS, exact);
    let more = lacks.len() > MAX_LACKS || open.len() > MAX_THINGS;
    lacks.truncate(MAX_LACKS);
    open.truncate(MAX_THINGS);
    // Never so many that it would have to say that it misses more, or be named by larger cubes: somebody else has to have all of what is named.
    let second = part.came_second(me);
    if !more && !second.is_empty() {
        let all = outermost(lacks.iter().copied().chain(second));
        if all.len() <= MAX_LACKS {
            lacks = all;
        }
    }
    // For these the place alone isn't enough: whoever is to say how they are has to hear of them, and else nothing would ever settle in one's own places. The rest of a
    // great many is named once these are decided. Until then the places say that something is a guess.
    let beside: Vec<ObjectId> = part.leaning().into_iter().filter(|x| open.binary_search(x).is_err()).collect();
    open.extend(beside.into_iter().take(MAX_THINGS - open.len()));
    open.sort_unstable();
    let vouched = heard.asked().into_iter().filter(|x| part.knows(me, *x)).take(MAX_THINGS).collect();
    let guessed: BTreeSet<ObjectId> = heard.open.values().flatten().chain(&heard.still).copied().collect();
    let copy = |x: ObjectId| open.binary_search(&x).is_err().then(|| part.copy_of(me, x)).flatten().map(|f| (x, f));
    // First what it guesses itself: without that nobody would know that it has a version of it.
    let guesses = part.guesses().into_iter().filter(|(x, _)| open.binary_search(x).is_ok());
    let guesses = guesses.map(|(x, f)| (x, f.unwrap_or(frame)));
    let copies = guesses.chain(guessed.into_iter().filter_map(copy)).take(MAX_THINGS);
    let mut copies: Vec<(ObjectId, Frame)> = copies.map(|(x, f)| (x, f.min(frame))).collect();
    copies.sort_unstable();
    let mut unsure: Vec<ObjectId> = open.iter().copied().chain(copies.iter().map(|(x, _)| *x)).collect();
    unsure.sort_unstable();
    let mut others: Vec<MemberKey> = counts.iter().copied().filter(|m| m != me).collect();
    others.sort_unstable();
    others.dedup();
    let mut with = Vec::with_capacity(others.len());
    for member in others {
        let (left, guessed) = (heard.left_out(&lacks, &member), heard.guessed(&unsure, &member));
        let both: BTreeSet<ObjectId> = passed.both(&member, frame)?.into_iter().collect();
        let mut things = Vec::new();
        for x in both.into_iter().filter(|x| guessed.binary_search(x).is_err()) {
            match part.thing(x) {
                Some((cell, _)) if part.shares(me, &member, &cell, &left) => {}
                // One that should be here and isn't shows as such.
                thing => things.push((x, thing.map_or(Hash::ZERO, |(_, hash)| hash))),
            }
        }
        let cells = part.cells(me, &member, &left);
        let (both, left) = (shared(&cells, &things, &left, &guessed), left_out(&left, &guessed));
        let [told, got, acts] = [passed.told(&member, frame), passed.got(&member, frame), passed.acts(&member, frame)];
        let since = passed.since(&member, frame);
        with.push(With { member, both, left, told, got, acts, since });
    }
    // Up to where it is settled its node says, and from where on it can say anything whoever asks for this.
    let common = part.common().into();
    Some(Stated { frame, settled: Frame(0), from: Frame(0), actions, common, with, lacks, open, more, vouched, copies })
}

/// Another member's statements and this one's haven't fitted for a while: something never came, or one of the two computes
/// wrongly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unlike {
    pub with: MemberKey,
    /// The last frame at which they did, as far as it is known.
    pub fitted: Option<Frame>,
    /// The newest that both have stated, or the first that isn't settled and doesn't fit, if they fit again at the newest.
    pub now: Frame,
    /// Whether it is the actions that differ ([`With::acts`]): one that both were to have is missing at one of them. If not, it is
    /// what they hold: an action that names another place than it acts in, or a wrong result.
    pub acts: bool,
}

/// Why what this member guesses, and nobody has for real, doesn't end yet: how far the round came that says whose version counts ([`Stating::is_ours_to_say`]), and what it says of each. For the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Undecided {
    /// The first frame of the round that counts now.
    pub round: Frame,
    /// At which frame it stopped, if not all of it could be looked at, and for whom, each with a word for what.
    pub stops: Option<(Frame, Vec<(MemberKey, &'static str)>)>,
    /// The newest frame that everybody who counts has stated. Without one nothing can be decided.
    pub common: Option<Frame>,
    /// What it says of what this member guesses: whose version counts, or why nobody's does.
    pub things: Vec<(ObjectId, &'static str, Option<MemberKey>)>,
    /// Where those lie here.
    pub places: BTreeSet<CellKey>,
}

/// Why a guess of which this member's version counts doesn't end all the same ([`crate::Tells::why_they_stay`]). For the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stays {
    pub what: ObjectId,
    pub why: &'static str,
    /// Whose word is waited for, in which places, and the guesses that it touches.
    pub who: Vec<MemberKey>,
    pub places: Vec<CellKey>,
    pub with: Vec<ObjectId>,
}

/// [`Stating::newest_copies`]: a thing whose version here counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewestCopy {
    pub what: ObjectId,
    /// The newest frame at which all have said so, and the one before which this member has to say how the thing is.
    pub at: Frame,
    pub until: Frame,
    /// Up to which frame this member's version is right, and who else has one, each likewise. For the log.
    pub of: Frame,
    pub others: Vec<(MemberKey, Frame)>,
}

/// What somebody did before the last settled frame, that wasn't meant for this member and came all the same: it is kept, and changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptAside {
    pub author: MemberKey,
    pub sent_by: MemberKey,
    pub acts: u64,
    /// The first and the last stamp among them.
    pub stamped: [Frame; 2],
    /// The settled frame when the last of them came.
    pub settled: Frame,
    /// The edits among them, the first few: number, stamp, and the numbers of the places they act in. Everybody works out every edit, so a copy of a place where nobody is may lack one
    /// here that somebody else had in time, and no statement shows it (@chunks-reviewer).
    pub edits: Vec<(u64, Frame, Vec<u32>)>,
}

/// Whether a thing is part of a player's own body, and only what they do decides where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnBody {
    /// It is nobody's body: it goes by the rules for all things.
    No,
    /// It is this player's, but they weren't alone where they were, or were nowhere, or their part had ended. As long as they have a say it goes by the rules for all things.
    ///
    /// **If they have none at that frame, it is drawn at once,** as is what is theirs alone ([`Self::Of`]): nobody can say any more where they were, and the rule for how long something has been a guess needs the statements of three rounds.
    /// On a busy machine one of those was always missing, so nobody could tell, and whoever had left couldn't come back for it (`whoever_joins_while_a_return_waits_learns_where_somebody_walked_meanwhile`).
    /// Whether they have a say follows from whose statements are looked at, not from what is known of their end: whoever doesn't know of that yet waits for their statement instead of going by another rule (@chunks-reviewer).
    Among(MemberKey),
    /// It is this player's body, hand, or what hangs on one of them, and nobody else is present where they signed to be. Where it goes follows from their own actions, and they are the only one who surely
    /// has all of those. That is the only reason why their version counts before the others', and only where nobody has it for certain. It gives nobody a say over anything that two have to do with: with
    /// somebody else there it is no longer so (@engine-architect, @chunks-reviewer).
    Of(MemberKey),
    /// This machine can't tell any more how it was at that frame. Then it isn't its turn: another one may go by it.
    Unknown,
}

/// That of a thing at a frame. It goes by what everybody signed up to there, so all who can tell come to the same.
pub type BodyOf<'a> = &'a dyn Fn(&ObjectId, Frame) -> OwnBody;

/// Where the statements of all members meet, in a world of which everybody states a part: pe-agree's side of it
/// ([`crate::Agreement::stating`]).
pub trait Stating {
    /// Who states here.
    fn me(&self) -> MemberKey;
    /// How many frames lie between two that are stated.
    fn every(&self) -> u64;
    /// (Step 5) Whether members send each other only the actions that concern the one they go to: then a statement names none of
    /// them all together ([`Stated::actions`]).
    fn sends_parts(&self) -> bool;
    /// Whether `frame` is one of those to state, and recent enough.
    fn states_at(&self, frame: Frame) -> bool;
    /// Everybody who counts there.
    fn counts_at(&self, frame: Frame) -> Vec<MemberKey>;
    /// What the others state there that goes into this member's own.
    fn heard_at(&self, frame: Frame) -> Heard;
    /// The frames stated with something else in mind than what the others state now.
    fn to_state_again(&self) -> Vec<Frame>;
    /// Signs and sends this member's statement, made with `heard` in mind. Whether it has said that now; if not, it can't yet.
    fn state(&mut self, stated: Stated, heard: Heard) -> bool;
    /// What this member stated from `from` on isn't what it holds any more, until it states it again.
    fn withdraw_from(&mut self, from: Frame);
    /// Looks at what changed since the last call: the newest frame settled now, if that is a later one.
    fn settle_parts(&mut self, ranges: &dyn Ranges) -> Option<Frame>;
    /// The newest frame at which all parts are known to fit.
    fn settled(&self) -> Option<Frame>;
    /// The newest frame that fits, if it doesn't settle only because this member has said that nothing does ([`Ends::holds`]).
    fn could_settle(&self) -> Option<Frame> {
        None
    }
    /// Nothing from `from` on is settled any more: somebody came back, and what they did changes it.
    fn reopen_from(&mut self, from: Frame);
    /// Since the last call: frames that had settled, had to settle again, and are stated anew, each with what is otherwise. For the log.
    fn take_said_anew(&mut self) -> Vec<(Frame, String)> {
        Vec::new()
    }
    /// Since the last call: frames that settled though what somebody who had left said last doesn't fit, each with who that is. For the log.
    fn take_passed_over(&mut self) -> Vec<(Frame, Vec<MemberKey>)> {
        Vec::new()
    }
    /// Since the last call, for the log.
    fn take_kept_aside(&mut self) -> Vec<KeptAside> {
        Vec::new()
    }
    /// Up to where all actions are here, but for those of whoever the others go on without: whoever is silent would else hold up
    /// everything that waits for it, for as long as they are away.
    fn complete(&self) -> Option<Frame>;
    /// Those the others go on without now, if they do that ([`Self::go_on_without`]).
    fn silent(&self, ranges: &dyn Ranges) -> Vec<Silent>;
    /// The members nobody has heard from for a while, who may soon be among the silent, and those who are none any more since
    /// less than ten seconds.
    fn quiet(&self) -> Vec<MemberKey> {
        Vec::new()
    }
    /// Whom settling waits for at frames below `before`, each with a word for what. For the log and the player's display.
    fn held_up_by(&self, before: Frame, ranges: &dyn Ranges) -> Vec<(MemberKey, &'static str)>;
    /// How old the others' actions were as they came, since the last call; it counts from the first call on. For the log.
    fn take_came(&mut self) -> Vec<Came> {
        Vec::new()
    }
    /// How far actions and statements are, each by itself, while settling is behind. For the log: it looks at every frame that hasn't settled.
    fn how_far(&self, before: Frame, ranges: &dyn Ranges) -> Option<HowFar> {
        let _ = (before, ranges);
        None
    }
    /// How far the others could settle if they didn't wait for this member: the newest frame after what has settled at which all others who count have stated the same, and miss nothing. `None` if they
    /// couldn't at all, or while something else is waited for as well, as when a return is on its way. If that is long ago, the others have trouble of their own. Nor while this member's fit
    /// as well by now, and only haven't for long enough: then nobody is waited for.
    fn waits_for_me_alone(&self, ranges: &dyn Ranges) -> Option<Frame> {
        let _ = ranges;
        None
    }
    /// The newest frame at which all others who count have stated the same and miss nothing, whether this member counts there or not: each of them has in what all of them did. `None` as for
    /// [`Self::waits_for_me_alone`].
    fn others_fit(&self, ranges: &dyn Ranges) -> Option<Frame> {
        let _ = ranges;
        None
    }

    /// Whose actions count as here only up to more than `back` frames ago, of those who are heard. For the log.
    fn late_actions(&self, back: u64) -> Vec<LateActions> {
        let _ = back;
        Vec::new()
    }
    /// What this member only guesses and nobody has for real, though all have answered: at which frame, and who misses nothing there.
    fn not_known(&self) -> Vec<(Frame, ObjectId, Vec<MemberKey>)> {
        Vec::new()
    }
    /// What this member only guesses, and nobody else has or will have any version of ([`Self::newest_copies`]), or where it is this member's that counts: the newest frame at which all have
    /// said so, the thing, and the frame before which it has to say it. `now`: the frame at which it would end, which says what all go by. `round`: how many steps lie between two of those
    /// ([`crate::common_interval`]).
    /// `body_of`: of a player's own body theirs counts.
    fn is_ours_to_say(&self, now: Frame, round: u64, body_of: BodyOf<'_>) -> Vec<(Frame, ObjectId, Frame)> {
        let _ = (now, round, body_of);
        Vec::new()
    }
    /// What somebody guesses, others have a version of too, as a guess or an old copy, and nobody has for real, where this member's version is the one that was last known to be right latest.
    fn newest_copies(&self, now: Frame, round: u64, body_of: BodyOf<'_>) -> Vec<NewestCopy> {
        let _ = (now, round, body_of);
        Vec::new()
    }
    /// Why [`Self::is_ours_to_say`] and [`Self::newest_copies`] don't end what this member guesses. `None` if it guesses nothing. For the log: it costs as much as those two.
    fn undecided(&self, now: Frame, round: u64, body_of: BodyOf<'_>) -> Option<Undecided> {
        let _ = (now, round, body_of);
        None
    }
    /// Up to where everything `who` did and computed is known, as far as anybody here can know it.
    fn known_until(&self, who: &MemberKey, ranges: &dyn Ranges) -> Frame;
    /// Whether to settle without those who are silent. Only where the world says what they may have changed.
    fn go_on_without(&mut self, on: bool);
    /// Whom this member's statements haven't fitted with, up to `before`, so that what is still on its way has had its time.
    fn unlike(&self, before: Frame) -> Vec<Unlike>;
    /// From which frame on what is told between it and this member counts for each of the others, by their newest statement
    /// ([`With::since`]).
    fn named_since(&self) -> Vec<(MemberKey, Frame)>;
    /// With whom this member doesn't agree now on what the two told each other, by what is stated of the last `back` frames.
    fn told_unlike(&self, back: u64) -> Vec<ToldUnlike> {
        let _ = back;
        Vec::new()
    }
    /// Up to where each of the others had settled when it signed its newest statement ([`Stated::settled`]).
    fn settled_by(&self) -> Vec<(MemberKey, Frame)> {
        Vec::new()
    }
    /// The number of this member's newest statement, 0 for none: with it, somebody whose machine is too slow says where their part
    /// ends.
    fn last_number(&self) -> u64;
    /// The newest frame that `who` is known to have stated: how far their world has come at least.
    fn newest_of(&self, who: &MemberKey) -> Option<Frame> {
        let _ = who;
        None
    }
    /// Who says in their newest statement that what somebody did apart from them isn't in their world yet ([`With::not_in_yet`]), each with of whom. Only of members who are heard.
    fn lack_a_part(&self) -> Vec<(MemberKey, MemberKey)> {
        Vec::new()
    }
    /// The newest action of `who`'s that this member has with all before it in its chain, and that has an effect here: its frame, its place there and its id.
    fn last_act_of(&self, who: &MemberKey) -> Option<(Frame, u64, EntryRef)> {
        let _ = who;
        None
    }
    /// How many statements of each of the others weren't kept, since together they named too many places. For the log.
    fn not_kept(&self) -> Vec<(MemberKey, u64)> {
        Vec::new()
    }
    /// Where those who are gone don't count, as this member's world has it.
    fn set_ends(&mut self, ends: Ends);
    /// Of the ends it is asked about whose player is still here: whoever has named an older last statement than this member has is sent
    /// those they lack, and again every few seconds until they name it. Their player sends them only once, and it may have reached some and
    /// not others.
    fn send_what_lacks(&mut self, asked: &[Asked]) {
        let _ = asked;
    }
    /// What this member has to say of the ends it is asked about, in an entry each: of whom, the frame at which the end began,
    /// and what. Nothing of those where the world has that already.
    fn gone_to_say(&self, asked: &[Asked], ranges: &dyn Ranges) -> Vec<(MemberKey, Frame, Parted)>;
    /// The pairs of members who differ though nothing else is left between them, each by the newest frame up to `upto` that both have stated: one of
    /// the two computes wrongly. With them whoever was apart from this member and has the same actions by now.
    fn apart(&self, upto: Frame) -> Vec<(MemberKey, MemberKey)>;
    /// The newest frame up to `upto` that both this member and `other` have stated, and not taken back since: that by which [`Self::apart`] compares the two.
    fn compared(&self, other: &MemberKey, upto: Frame) -> Option<Frame> {
        let _ = other;
        Some(upto)
    }
    /// Those who were apart from this member, aren't one with it again, and count the same actions as it does by the newest frame up to `upto` that both have stated since: they and this member have put the two
    /// worlds together. What one of them lacks since, the other one may have, and nobody else.
    fn put_together(&self, upto: Frame) -> Vec<MemberKey> {
        let _ = upto;
        Vec::new()
    }
}

/// A running hash over what happens frame by frame: `next = H(last ‖ frame ‖ what)`. A frame at which nothing happens leaves
/// it as it is, so rest costs nothing. It begins with all zeros.
pub fn chained(last: Short, frame: Frame, what: Hash) -> Short {
    let mut h = Hasher::new("pe.stated.chain.v1");
    h.write(&last.0).write_u64(frame.0).write_hash(&what);
    h.finish().into()
}

/// An end of which this member has to say what it knows, as its world has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub who: MemberKey,
    /// [`Gap::begun`].
    pub begun: Frame,
    /// The number of the last statement that counts, if they named one themselves: they are still here, and only their old part
    /// ends. Their actions go on, so none of those is the last.
    pub until: Option<u64>,
    /// Their own word that they give up, if it is that. Whoever has all that they did up to it names it as the last action.
    pub by: Option<EntryRef>,
    /// What it has said of it.
    pub said: Option<Parted>,
    /// What the others who have to say something have named as their last statement, each by its number.
    pub named: Vec<(MemberKey, u64)>,
    /// All others have said it already, and heard nothing of this member then: only what it has of their places is to be said ([`Words`]).
    pub late: bool,
}

/// What came of one player's own actions since that was last asked for ([`Stating::take_came`]).
///
/// It can look better than it is on a bad line: an action that was named by its number before it came isn't counted, often one that got lost and was asked for again, nor is what comes in any other way than under its
/// author's numbers (@chunks-reviewer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Came {
    pub who: MemberKey,
    /// Those that name a place. They go out as they are signed to whoever has it, as their author sees it, and once their author's world has stepped their frame to whoever else needs them. One that comes to somebody
    /// only by that second way is older by that wait.
    pub placed: CameSo,
    /// Those that name none go to everybody as they are signed.
    pub others: CameSo,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameSo {
    /// The latest stamp of any that ever came, whether or not something before it is missing or its author has said that all up to there was sent.
    pub newest: Option<Frame>,
    /// How many frames each lay behind this machine's present as it came, ascending; ahead of it is less than nothing.
    pub ages: Vec<i64>,
}

/// [`Stating::how_far`]: what tells the wait for actions from the one for statements.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HowFar {
    /// The oldest frame after what has settled that doesn't fit, and what it waits for, as [`Stating::held_up_by`] says it.
    pub first: Option<(Frame, Vec<(MemberKey, &'static str)>)>,
    /// Of each who isn't gone on without: up to where all their actions are here by their own word, and the newest frame they have stated. Whoever is behind gives that word only as far as their
    /// own world has come: which are really here [`Came`] says.
    pub of: Vec<(MemberKey, Frame, Option<Frame>)>,
    /// The newest frame at which all others fit without these, whatever actions are here. First without nobody, then without each one alone, then without all who haven't stated for a while if
    /// they are several. Only where two are left: one alone fits with everything.
    ///
    /// It is as far as it could get at most: an earlier frame at which two differ may hold it up all the same, and what the others only guess and one of these might know better counts as if nobody waited
    /// for it, as with somebody silent (@chunks-reviewer).
    pub without: Vec<(Vec<MemberKey>, Option<Frame>)>,
}

/// Somebody whose actions this member has waited for ([`Stating::late_actions`]), in words for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LateActions {
    pub who: MemberKey,
    /// Up to where they count as here.
    pub upto: Frame,
    /// What is missing.
    pub missing: String,
    /// What came and waits, what each of the chains concerned has, and what the count goes by.
    pub rest: String,
}

/// What a present member says of one who is gone, once it has all statements and actions of theirs that anybody has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parted {
    /// The last frame at which its own statement and theirs fit, and theirs with those of others who are gone.
    pub fits: Frame,
    /// Up to where it has settled itself.
    pub settled: Frame,
    /// The number of the last statement of theirs that it has (0 for none), so whoever holds the signed statements can work
    /// out both frames and show a wrong one (@chunks-reviewer).
    pub last: u64,
    /// Their last action that it has: its frame, its number in its chain, and which it is; zeros for none. The frame first, since the
    /// numbers of two chains of theirs say nothing of one another. An end holds only once all
    /// name the same last statement and action: until then something is on its way to one of them, who then says it again.
    pub act: (Frame, u64, EntryRef),
    /// The others whose time had ended in the world this was said of, each with the frame at which the newest end of theirs
    /// began ([`Gap::begun`]). It reckons with their older ones as well.
    pub reckons_with: BTreeMap<MemberKey, Frame>,
    /// Those it doesn't hear, and nobody it hears does: the end doesn't wait for whoever all others name.
    pub silent: BTreeSet<MemberKey>,
    /// What it has of the places where nobody else was ([`Word`]).
    pub word: Words,
}

/// (Every player holds the whole domain) How new what one member has of the places of somebody who is gone is. Nobody can ever say more of those than what somebody
/// has: the newest of it counts for all, and what was done there after that never happened ([`Ends::word`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Word {
    /// All that had changed in their places up to this frame is in.
    pub all: Frame,
    /// The places that it has as of a later frame than that, in order: it was there with them, or had asked for that one.
    pub places: Vec<(CellKey, Frame)>,
    /// Since when it has held the domain. What changed before that it only has as it was given, and names to nobody.
    pub from: Frame,
}

/// What a member says of that with somebody's end.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    /// Of the places of the one whose end it is.
    pub of: Word,
    /// The same of everybody who had been taken out before, each with the frame at which that end began, in order. The newest that anybody had of theirs may have been with
    /// the one who is gone now, and what others were given of it by then is known to nobody else (@chunks-reviewer).
    pub older: Vec<(MemberKey, Frame, Word)>,
}

impl Word {
    pub fn new(all: Frame, places: impl IntoIterator<Item = (CellKey, Frame)>) -> Word {
        let mut newest: BTreeMap<CellKey, Frame> = BTreeMap::new();
        for (c, f) in places.into_iter().filter(|(_, f)| *f > all) {
            let had = newest.entry(c).or_default();
            *had = (*had).max(f);
        }
        Word { all, places: newest.into_iter().collect(), from: Frame(0) }
    }

    /// Up to which frame what lay in `cell` is known.
    pub fn of(&self, cell: &CellKey) -> Frame {
        self.places.binary_search_by_key(cell, |(c, _)| *c).map_or(self.all, |i| self.places[i].1.max(self.all))
    }

    /// Whether nothing of `other` is newer than this: whoever said this has all that counts but for the places that are named there.
    pub fn has_all_of(&self, other: &Word) -> bool {
        self.all >= other.all
    }
}

/// (Step 4) Somebody nobody here hears from. They are a member and may come back; meanwhile the others settle without them,
/// but for what they may have changed ([`crate::statement::Stating::silent`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Silent {
    pub who: MemberKey,
    /// All their actions stamped below this frame are here.
    pub acts: Frame,
    /// The last frame at which their statement fits with this member's. If their machine was slow before they fell silent, that
    /// may be long before `acts`: nobody has compared anything of theirs since, and what came out of the places they had
    /// alone may never have been told (@design-reviewer, @engine-architect).
    pub fits: Frame,
}

impl Silent {
    /// From where on anything in their places may be another than here.
    pub fn from(&self) -> Frame {
        self.acts.min(self.fits.next())
    }
}

/// Somebody silent, and where they may have changed something.
#[derive(Clone, Debug)]
pub struct SilentPart {
    pub silent: Silent,
    /// Where they are.
    pub range: Range,
    /// The cells they are linked to: a script there may have acted here, and nobody else may have what it acted on.
    pub links: Vec<CellKey>,
    /// This member's parts at the stated frames between their last statement that fits and their last known action.
    pub parts: Vec<std::sync::Arc<dyn Part>>,
}

impl SilentPart {
    pub fn may_change(&self, cell: &CellKey) -> bool {
        self.range.holds(cell)
            || self.links.contains(cell)
            || self.parts.iter().any(|p| p.alone(&self.silent.who, cell))
    }
}

/// What those who are silent may have changed: nothing there is settled past the frame named, whatever the rest of the world is.
#[derive(Clone, Debug, Default)]
pub struct OpenParts {
    pub silent: Vec<SilentPart>,
    /// The cells that something lies in which came from their places since, or touched what did.
    pub cells: BTreeMap<CellKey, Frame>,
}

impl OpenParts {
    pub fn is_empty(&self) -> bool {
        self.silent.is_empty()
    }

    /// From which frame on `cell` is open; `None` if it isn't.
    pub fn since(&self, cell: &CellKey) -> Option<Frame> {
        let there = self.silent.iter().filter(|s| s.may_change(cell)).map(|s| s.silent.from());
        there.chain(self.cells.get(cell).copied()).min()
    }

    /// The same of what lies in no cell: members, their rights, the settings. Whoever is silent may have changed that from
    /// wherever they are.
    pub fn common(&self) -> Option<Frame> {
        self.silent.iter().map(|s| s.silent.from()).min()
    }
}

/// Up to where a world of parts is settled, for whoever saves it or reports of it: at these frames and before nothing changes any
/// more, unless somebody silent comes back.
#[derive(Clone, Debug, Default)]
pub struct SettledParts {
    /// All of it that isn't open: the newest frame at which all parts fit.
    pub all: Frame,
    pub open: Option<OpenParts>,
}

impl SettledParts {
    /// Up to where what lies in `cell` is. Of a cell that is empty as well: something of somebody silent may lie there.
    pub fn of(&self, cell: &CellKey) -> Frame {
        self.but_for(self.open.as_ref().and_then(|o| o.since(cell)))
    }

    /// Up to where what lies in no cell is.
    pub fn common(&self) -> Frame {
        self.but_for(self.open.as_ref().and_then(OpenParts::common))
    }

    fn but_for(&self, since: Option<Frame>) -> Frame {
        since.map_or(self.all, |f| self.all.min(Frame(f.0.saturating_sub(1))))
    }
}

/// How many seconds the world keeps an end at least, once it is known. After that it may name none any more of somebody who left. So whoever left and has none counts up to this long after it, and from then on
/// they don't.
pub const ENDS_KEPT: u64 = 600;

/// Frames in which time doesn't run because of somebody: they are gone, or their machine was too slow and jumped ahead
/// (10-agreeing.md 3.12).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Gap {
    /// The frame of the entry that began it: their leave, their removal, or their own word that their old part ends. With who it
    /// is about it is the gap's name.
    pub begun: Frame,
    /// The last frame whose state they have part in: with the step from it on, time doesn't run because of them.
    pub last: Frame,
    /// From when on it does again, if they are back.
    pub again: Option<Frame>,
}

impl Gap {
    fn holds(&self, frame: Frame) -> bool {
        frame > self.last && self.again.is_none_or(|a| frame < a)
    }
}

/// What has been said of one gap, as the world has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ending {
    pub who: MemberKey,
    pub begun: Frame,
    pub again: Option<Frame>,
    /// What everybody has said who has to say something of it. None while one of them hasn't, or not the same of what there is.
    pub said: Vec<Parted>,
    /// How much each of those who are still there has of their places, and as of when that was said: anew with the end of somebody else ([`Words::older`]).
    pub words: Vec<(MemberKey, Word)>,
    pub words_at: Frame,
    /// Whether they were taken out, by a leave, a crash or an admin. Whoever only let go of their own part is still here, and has the newest of their places themselves.
    pub gone: bool,
    /// The highest frame that anybody who spoke had settled, whether or not the rest of their word counts. Of somebody who was never anywhere ([`Self::was_nowhere`]) it is [`Self::begun`].
    pub settled: Frame,
    /// The entry that took them out, if one did, or their own word that they give up.
    pub by: Option<EntryRef>,
}

impl Ending {
    /// Whether they were gone before they had ever said where they are, as whoever quits while the world still loads for them. No time ran because of them, so nobody has anything to say of it: the world itself
    /// names the end, at their very leaving.
    fn was_nowhere(&self) -> bool {
        self.gone && self.said.is_empty() && self.settled >= self.begun
    }

    /// Whether they left by themselves, and everybody who spoke has all that they ever did: each names that very leaving as the last action. Not one of the same frame: whoever is thrown out may have
    /// done something in that frame too.
    fn is_in_order(&self) -> bool {
        self.gone && self.is_whole()
    }

    /// Whether everybody who spoke has all that they did up to where it began: each names what began it as the last action, their own leaving or their own word that their part ends.
    fn is_whole(&self) -> bool {
        self.by.is_some_and(|by| self.said.iter().all(|s| s.act.2 == by))
    }
}

/// Everybody's gaps, in order. They follow from what the present members say of them alone, so they are the same for
/// everybody.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ends {
    of: BTreeMap<MemberKey, Vec<Gap>>,
    /// The first frame at which somebody was taken out of whom those who have to haven't said yet how far theirs goes. They may be a
    /// member again by now.
    open: Option<Frame>,
    /// By whose gap it is and when that began.
    words: std::sync::Arc<BTreeMap<(MemberKey, Frame), Known>>,
    /// The frames from which all began anew, since nothing settled any more, in order. The newest may be still to come.
    anew: Vec<Frame>,
    /// Those whose settling waits, each with the frame from which on it counts; `None`: from the next at which all begin anew.
    holds: BTreeMap<MemberKey, Option<Frame>>,
    /// Whose gap ends nothing, and when it began: they left in order, and all have what they did. Up to then their time ran for everybody, and their own leaving ended it.
    in_order: BTreeSet<(MemberKey, Frame)>,
}

/// The newest that anybody has of the places of somebody who is gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Known {
    word: Word,
    /// Who has all of it, but for the places that it names one by one, and since when each has named what changed.
    by: Vec<(MemberKey, Frame)>,
    /// [`Ending::words_at`].
    at: Frame,
}

impl Known {
    fn of(e: &Ending) -> Known {
        let all = e.words.iter().map(|(_, w)| w.all).max().unwrap_or_default();
        let mut places: BTreeMap<CellKey, Frame> = BTreeMap::new();
        for (c, f) in e.words.iter().flat_map(|(_, w)| &w.places).filter(|(_, f)| *f > all) {
            let had = places.entry(*c).or_default();
            *had = (*had).max(*f);
        }
        let word = Word { all, places: places.into_iter().collect(), from: Frame(0) };
        let by = e.words.iter().filter(|(_, w)| w.has_all_of(&word)).map(|(m, w)| (*m, w.from)).collect();
        Known { word, by, at: e.words_at }
    }
}

impl Ends {
    /// From everything that has been said, in whichever order it came: a world has only that, also after going back or for
    /// somebody who has just joined. A gap begins after the lowest frame up to which their statements fit with all, for beyond it
    /// somebody has something of theirs that others can't get.
    /// - Never below what anybody has settled: that took this very fit, so whoever names less is wrong (@design-reviewer).
    /// - What others who are gone stated past it was computed with this one's part, and nobody can correct it: it ends there for
    ///   them too, unless all who spoke of them reckoned with it (@chunks-reviewer). That too never below what anybody has settled: they
    ///   settled it with this one's statements, and nothing settles past an end that isn't known. Or one word that reckons with
    ///   nobody would throw all of them back to an end from long before.
    /// - Whoever left in order ([`Ending::is_in_order`]) was there until then, however long nothing has settled: everybody has all of their actions, and has stepped with them. What else they told somebody, or computed
    ///   otherwise, nobody can put right by an earlier end either. With that, all stepped a minute or two again at the same moment, and what a visitor had done was undone (case 45, @chunks-reviewer).
    /// - The same for whoever gives up, as the others wait for them alone, if everybody has all that they did up to that word of theirs (`l46-1123d`, @engine-architect): what they computed goes with their old world, and
    ///   they take over the others'. Not for whoever is too slow (`Input::Parts`). But they are still here, and nothing else ends their time, so it isn't in order: all step again from there on, some seconds.
    /// - Whoever was never anywhere ([`Ending::was_nowhere`]) goes as far as their leaving, in order: nothing is stepped again, it lowers nobody else's end, and no place was theirs last.
    pub fn of_all(endings: impl IntoIterator<Item = Ending>) -> Ends {
        let all: Vec<Ending> = endings.into_iter().filter(|e| !e.said.is_empty() || e.was_nowhere()).collect();
        let settled = |e: &Ending| e.said.iter().map(|s| s.settled).fold(e.settled, Frame::max);
        let first = |e: &Ending| {
            let fits = e.said.iter().map(|s| s.fits).min().unwrap_or(e.settled);
            if e.is_whole() { e.begun } else { fits }.max(settled(e))
        };
        let mut last: Vec<Frame> = all.iter().map(first).collect();
        let reckoned = |e: &Ending, with: &Ending| {
            e.said.iter().all(|s| s.reckons_with.get(&with.who).is_some_and(|begun| *begun >= with.begun))
        };
        // Whoever is lowered may lower others: at most as many rounds as there are gaps.
        loop {
            let lowest = |e: &Ending| {
                let counts = |o: &Ending| o.who != e.who && !o.was_nowhere() && !reckoned(e, o);
                let others = all.iter().zip(&last).filter(|(o, _)| counts(o));
                others.map(|(_, at)| *at).min()
            };
            let next: Vec<Frame> = all
                .iter()
                .zip(&last)
                .map(|(e, at)| lowest(e).map_or(*at, |low| low.min(*at).max(settled(e))))
                .collect();
            if next == last {
                break;
            }
            last = next;
        }
        let words = all.iter().filter(|e| e.gone && !e.was_nowhere()).map(|e| ((e.who, e.begun), Known::of(e)));
        let words = std::sync::Arc::new(words.collect());
        // Not if somebody else's end lowered it.
        let in_order = all.iter().zip(&last).filter(|(e, last)| e.is_in_order() && **last >= e.begun);
        let in_order = in_order.map(|(e, _)| (e.who, e.begun)).collect();
        let of: Ends =
            all.iter().zip(last).map(|(e, last)| (e.who, Gap { begun: e.begun, last, again: e.again })).collect();
        Ends { words, in_order, ..of }
    }

    /// The newest that anybody had of `who`'s places as their gap `begun` then.
    pub fn word(&self, who: &MemberKey, begun: Frame) -> Option<&Word> {
        self.words.get(&(*who, begun)).map(|k| &k.word)
    }

    /// As of when that was said. It is another once somebody else is gone who had the newest: from then on the newest that anybody has left counts.
    pub fn word_said_at(&self, who: &MemberKey, begun: Frame) -> Option<Frame> {
        self.words.get(&(*who, begun)).map(|k| k.at)
    }

    /// Of how many ends that is known.
    pub fn words(&self) -> usize {
        self.words.len()
    }

    /// Whether `by` had all of that but for the places named in it, and has named to whoever asked what changed there since `since`: whoever had `who`'s word up to then and has
    /// `by`'s now lacks nothing but those. Not of somebody who came only later (@design-reviewer): they don't know what others lack.
    pub fn has_word(&self, by: &MemberKey, who: &MemberKey, (begun, since): (Frame, Frame)) -> bool {
        self.words.get(&(*who, begun)).is_some_and(|k| k.by.iter().any(|(m, from)| m == by && *from <= since))
    }

    /// From which frame on what `who` did in `cell` counts for somebody who has that right as of `since`: from after their last gap of which nobody knows more.
    /// `None` if none is.
    pub fn over(&self, who: &MemberKey, cell: &CellKey, since: Frame) -> Option<Frame> {
        let known = |g: &&Gap| self.word(who, g.begun).is_some_and(|w| w.of(cell) <= since);
        self.of(who).iter().filter(known).map(|g| g.last.next()).max()
    }

    /// Whether what is in `cell` as of `row` is newer than all that anybody else can say of it: whoever was the last one there is gone, and had said nothing since. So
    /// it stays, whoever says that it isn't there.
    pub fn is_last_of(&self, cell: &CellKey, row: Frame) -> bool {
        self.iter().any(|(m, g)| row <= g.last && self.word(&m, g.begun).is_some_and(|w| w.of(cell) < row))
    }

    /// These, with the first frame at which an end began that isn't known yet ([`Self::open_from`]).
    pub fn with_open(self, from: Option<Frame>) -> Ends {
        Ends { open: from, ..self }
    }

    /// These, with the frames from which all began anew, and whose settling waits ([`Self::anew`], [`Self::holds`]).
    pub fn with_anew(self, anew: Vec<Frame>, holds: BTreeMap<MemberKey, Option<Frame>>) -> Ends {
        Ends { anew, holds, ..self }
    }

    /// These, with the frames from which all began anew and whose settling waits as `other` has it.
    pub fn begun_as(self, other: &Ends) -> Ends {
        self.with_anew(other.anew.clone(), other.holds.clone())
    }

    /// These, with whose gap ends nothing as either of these two has it, of those that go as far as when it began ([`Self::of_all`]).
    pub fn in_order_as(mut self, a: &Ends, b: &Ends) -> Ends {
        let is = |(who, begun): &&(MemberKey, Frame)| self.end(who, *begun).is_some_and(|last| last >= *begun);
        self.in_order = a.in_order.union(&b.in_order).filter(is).copied().collect();
        self
    }

    /// The newest frame from which all begin anew: none before it is stated or compared, and nothing from before it waited for. It may be still to come.
    pub fn anew(&self) -> Option<Frame> {
        self.anew.last().copied()
    }

    /// Whether `who`'s settling waits, since they said that nothing settles: until the frame from which on it counts, or without one until all begin anew.
    pub fn holds(&self, who: &MemberKey) -> Option<Option<Frame>> {
        self.holds.get(who).copied()
    }

    /// Nothing from this frame on settles: how far the part of somebody who was taken out then goes isn't known. Whether they are
    /// a member again makes no difference, or what their old game computed last would never be compared with anything.
    pub fn open_from(&self) -> Option<Frame> {
        self.open
    }

    /// The frame from which on what `a` and `b` tell each other counts at `frame`, where both do: since the last time one of them
    /// came back, or all began anew. The running hashes over it begin anew there.
    pub fn since(&self, a: &MemberKey, b: &MemberKey, frame: Frame) -> Frame {
        let again = self.of(a).iter().chain(self.of(b)).filter_map(|g| g.again);
        again.chain(self.anew.iter().copied()).filter(|f| *f <= frame).max().unwrap_or(Frame(0))
    }

    /// Whether `who` counts at `frame`, as far as this goes.
    pub fn counts(&self, who: &MemberKey, frame: Frame) -> bool {
        !self.of(who).iter().any(|g| g.holds(frame))
    }

    /// These, with these gaps as well.
    pub fn and(mut self, gaps: impl IntoIterator<Item = (MemberKey, Gap)>) -> Ends {
        for (who, gap) in gaps {
            let of = self.of.entry(who).or_default();
            of.push(gap);
            of.sort_unstable();
        }
        self
    }

    /// `who`'s gaps.
    pub fn of(&self, who: &MemberKey) -> &[Gap] {
        self.of.get(who).map_or(&[], |g| g)
    }

    /// The last frame of `who`'s gap that began at `begun`, once it is known.
    pub fn end(&self, who: &MemberKey, begun: Frame) -> Option<Frame> {
        self.of(who).iter().find(|g| g.begun == begun).map(|g| g.last)
    }

    /// Who has one, with the beginning of their newest: what somebody who speaks of another reckons with.
    pub fn newest(&self) -> BTreeMap<MemberKey, Frame> {
        self.of.iter().filter_map(|(m, g)| Some((*m, g.last()?.begun))).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (MemberKey, Gap)> + '_ {
        self.of.iter().flat_map(|(m, gaps)| gaps.iter().map(|g| (*m, *g)))
    }

    /// Those whose time ends with `frame`, and not by their own leaving.
    pub fn at(&self, frame: Frame) -> impl Iterator<Item = MemberKey> + '_ {
        self.iter().filter(move |(m, g)| g.last == frame && !self.in_order.contains(&(*m, g.begun))).map(|(m, _)| m)
    }

    /// Those whose time is over in `frame`, whatever they signed for it: their gap has its beginning yet to come. They may have
    /// come, or gone on, in a frame that nobody has settled, and then been gone at once.
    pub fn within(&self, frame: Frame) -> impl Iterator<Item = MemberKey> + '_ {
        self.iter().filter(move |(_, g)| g.last <= frame && frame < g.begun).map(|(m, _)| m)
    }

    /// The lowest frame at which `now` differs from these in whose time runs: from there on the world is another. Only for how
    /// it ends: that somebody goes on again is an entry, which counts at its own frame.
    pub fn changed_from(&self, now: &Ends) -> Option<Frame> {
        self.changed_since(now, Frame(0))
    }

    /// The same without the differences that were over before `from`: no frame of theirs is stepped again. It goes by the time that runs otherwise and not by the gaps: of two that overlap one
    /// may have been over long before, and it still says from where on the other one makes a difference (@chunks-reviewer).
    pub fn changed_since(&self, now: &Ends, from: Frame) -> Option<Frame> {
        // Whatever somebody names: there is a last frame.
        let next = |f: Frame| Frame(f.0.saturating_add(1));
        // Both have the same of it, or a return would step what it changed twice.
        let agains: BTreeMap<(MemberKey, Frame), Frame> =
            self.iter().chain(now.iter()).filter_map(|(m, g)| Some(((m, g.begun), g.again?))).collect();
        let until = |who: MemberKey, g: Gap| agains.get(&(who, g.begun)).copied().unwrap_or(g.begun).max(next(g.last));
        let over = |e: &Ends, who: MemberKey, f: Frame| {
            let ends = |g: &&Gap| !e.in_order.contains(&(who, g.begun));
            e.of(&who).iter().filter(ends).any(|g| g.last <= f && f < until(who, *g))
        };
        // Between two of these nothing changes.
        let mut bounds: BTreeMap<MemberKey, BTreeSet<Frame>> = BTreeMap::new();
        for (m, g) in self.iter().chain(now.iter()) {
            bounds.entry(m).or_default().extend([g.last, until(m, g)]);
        }
        let first = |(m, all): (&MemberKey, &BTreeSet<Frame>)| {
            let differs = |f: &Frame| over(self, *m, *f) != over(now, *m, *f);
            // One with no end goes on.
            let counts = |f: &Frame| all.range(*f..).find(|e| !differs(e)).is_none_or(|e| *e >= from);
            all.iter().find(|f| differs(f) && counts(f)).map(|f| next(*f))
        };
        bounds.iter().filter_map(first).min()
    }
}

impl FromIterator<(MemberKey, Gap)> for Ends {
    fn from_iter<T: IntoIterator<Item = (MemberKey, Gap)>>(gaps: T) -> Ends {
        let mut of: BTreeMap<MemberKey, Vec<Gap>> = BTreeMap::new();
        gaps.into_iter().for_each(|(m, g)| of.entry(m).or_default().push(g));
        of.values_mut().for_each(|g| g.sort_unstable());
        Ends { of, ..Ends::default() }
    }
}

/// Whether two of `said` can't both be true: somebody has settled a frame at which theirs didn't fit with another's. The
/// signed statements show who named a wrong one.
pub fn disputed(said: &[Parted]) -> bool {
    said.iter().map(|s| s.settled).max() > said.iter().map(|s| s.fits).min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{Offset, Pos};
    use crate::presence::{Centres, Event, Reach};

    /// Whoever is present wherever another is, in a cube, against going through every cell. Red with only the cube's own
    /// level looked at.
    #[test]
    fn who_has_all_that_another_has_in_a_cube() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: i128| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            i128::from(seed % n as u64)
        };
        let mut found = [0; 2];
        for _ in 0..800 {
            // Two near one another, each with a smallest level of its own.
            let range = |next: &mut dyn FnMut(i128) -> i128| {
                let at = [(); 3].map(|()| (next(40) - 20) as f64 * 8.0);
                let pos = Pos::ORIGIN.checked_add(Offset(at)).expect("in range");
                let centres = Centres::of(pos, -7 + next(3) as i32).expect("a place");
                let mut p = Trail::new(60, Frame(0), Presences::default());
                p.add(Frame(0), 0, Event::Reach { reach: Reach::NEAR, members: vec![k(1)] });
                p.add(Frame(1), 1, Event::Signed { who: k(1), centres, jumps: false });
                p.at(Frame(1)).range(&k(1)).expect("signed").clone()
            };
            let (by, of) = (range(&mut next), range(&mut next));
            let level = -7 + next(5) as i32;
            let cube = CellKey { level, c: [(); 3].map(|()| next(6) - 3) };
            for within in [false, true] {
                let lack = Lack { cell: cube, within };
                let lowest = if within { -7 } else { level };
                let all = (lowest..=level).flat_map(|l| of.cells(l));
                let want = all.filter(|c| *c == cube || octant_of(&cube, c).is_some()).all(|c| by.holds(&c));
                assert_eq!(range_has_all(&by, &of, &lack), want, "{lack:?}");
                found[usize::from(want)] += 1;
            }
        }
        assert!(found.iter().all(|n| *n > 100), "{found:?}");
        let everywhere = Range::everywhere(Frame(0));
        let all = Lack { cell: crate::cubes::EVERYTHING, within: true };
        let one = range_has_all(&everywhere, &everywhere, &all);
        assert!(one);
    }

    /// Everybody has settled up to 19,000 when E goes, and one of them doesn't reckon with O, who had gone at 1,000. E's part goes as far as
    /// they had settled all the same, and what was only stated beyond that goes. Red with only O's end looked at.
    #[test]
    fn one_word_throws_nobody_back_to_an_older_end() {
        let says = |fits, settled, with: &[(MemberKey, Frame)]| Parted {
            fits: Frame(fits),
            settled: Frame(settled),
            last: 0,
            act: Default::default(),
            reckons_with: with.iter().copied().collect(),
            silent: [].into(),
            word: Words::default(),
        };
        let (o, e) = (k(1), k(2));
        let ending = |who, begun, said| Ending {
            who,
            begun: Frame(begun),
            again: None,
            said,
            settled: Frame(0),
            words: vec![],
            words_at: Frame(0),
            gone: true,
            by: None,
        };
        let gone = ending(o, 1_010, vec![says(1_000, 990, &[]); 3]);
        let honest = says(19_050, 19_000, &[(o, Frame(1_010))]);
        let mut now = ending(e, 19_100, vec![honest.clone(), says(19_050, 19_000, &[]), honest.clone()]);
        let end = |now: &Ending| Ends::of_all([gone.clone(), now.clone()]).end(&e, Frame(19_100));
        assert_eq!(end(&now), Some(Frame(19_000)));
        // Also if all who had settled that don't count any more.
        now.said.iter_mut().for_each(|s| s.settled = Frame(500));
        now.settled = Frame(18_000);
        assert_eq!(end(&now), Some(Frame(18_000)));
        now.said[1] = honest;
        assert_eq!(end(&now), Some(Frame(19_050)), "all reckon with it");
    }

    /// (`l46-1123d`) Somebody lets go of their part at 9,000, and what they stated fitted last at 1,000. All who speak name that very word of theirs as the last action: so they had part in it until then. They are still here, so
    /// that ends their time, and whoever finds it out later steps again from there on, not from 1,000. If one lacks something they did, it ends at 1,000 as ever. Red with only a leaving looked at, and if it counts as in
    /// order: then nothing would end their time.
    #[test]
    fn whoever_lets_go_of_their_part_had_it_until_then() {
        let id = |n| EntryRef(Hash([n; 32]));
        let begun = Frame(9_000);
        let says = |last: u8| Parted {
            fits: Frame(1_000),
            settled: Frame(900),
            last: 7,
            act: (begun, 50, id(last)),
            reckons_with: BTreeMap::new(),
            silent: [].into(),
            word: Words::default(),
        };
        let let_go = |last: [u8; 2]| {
            let said = last.map(says).to_vec();
            Ends::of_all([Ending { begun, by: Some(id(1)), gone: false, said, ..ending(1, &[says(9)]) }])
        };
        let ends = let_go([1, 1]);
        assert_eq!(ends.end(&k(1), begun), Some(begun));
        assert_eq!([begun, begun.next()].map(|f| ends.counts(&k(1), f)), [true, false]);
        assert_eq!((ends.at(begun).collect::<Vec<_>>(), ends.within(begun).count()), (vec![k(1)], 0));
        assert_eq!(Ends::default().changed_from(&ends), Some(begun.next()));
        for last in [[1, 2], [2, 2]] {
            assert_eq!(let_go(last).end(&k(1), begun), Some(Frame(1_000)), "{last:?}");
        }
    }

    /// (Case 45) Somebody leaves at 9,000, and what they stated fitted last at 1,000. All who speak name that very leaving as the last action: so they were there until then, and nothing is stepped again because of it. Not
    /// if one names another action, also of the same frame, as of somebody who is thrown out; or if somebody else's end, that not everybody reckons with, is lower. Red with their end
    /// where the statements fitted, and with the frame of the last action looked at instead of the entry.
    #[test]
    fn whoever_leaves_in_order_was_there_until_they_left() {
        let id = |n| EntryRef(Hash([n; 32]));
        let begun = Frame(9_000);
        let says = |last: EntryRef| Parted {
            fits: Frame(1_000),
            settled: Frame(900),
            last: 7,
            act: (begun, 50, last),
            reckons_with: BTreeMap::new(),
            silent: [].into(),
            word: Words::default(),
        };
        let left = |last: [u8; 2]| Ending {
            begun,
            by: Some(id(1)),
            said: last.map(|n| says(id(n))).to_vec(),
            ..ending(1, &[says(id(9))])
        };
        let end = |of: Vec<Ending>| Ends::of_all(of).end(&k(1), begun);
        let ends = Ends::of_all([left([1, 1])]);
        assert_eq!(ends.end(&k(1), begun), Some(begun));
        assert_eq!([begun, begun.next()].map(|f| ends.counts(&k(1), f)), [true, false]);
        // It ends nothing by itself, whether they are back or not, and whoever finds it out later has nothing to step again.
        assert_eq!(ends.at(begun).count() + ends.within(Frame(begun.0 - 1)).count(), 0);
        let back = Ends::of_all([Ending { again: Some(Frame(9_500)), ..left([1, 1]) }]);
        let none = Ends::default();
        for ends in [&ends, &back] {
            assert_eq!([none.changed_from(ends), ends.changed_from(&none)], [None; 2]);
            // Also with the gaps alone, as whoever steps them keeps them.
            let gaps: Ends = ends.iter().collect();
            assert_eq!(&gaps.clone().in_order_as(ends, &none), &Ends { words: Default::default(), ..ends.clone() });
            assert_eq!(gaps.in_order_as(&none, ends).at(begun).count(), 0);
        }
        // As before: one lacks something, or they were thrown out and had done something in that frame.
        assert_eq!([[1, 2], [2, 2]].map(|last| end(vec![left(last)])), [Some(Frame(1_000)); 2]);
        assert_eq!(end(vec![Ending { by: None, ..left([1, 1]) }]), Some(Frame(1_000)));
        // Never below what anybody has settled.
        assert_eq!(end(vec![Ending { settled: Frame(9_600), ..left([1, 1]) }]), Some(Frame(9_600)));
        // Another one's end that not everybody reckons with is lower. Then it's no longer in order, and is stepped again.
        let other = Ending { begun: Frame(9_010), ..ending(2, &[says(id(2))]) };
        let lowered = Ends::of_all([left([1, 1]), other]);
        assert_eq!(lowered.end(&k(1), begun), Some(Frame(1_000)));
        assert_eq!((lowered.at(Frame(1_000)).count(), ends.changed_from(&lowered)), (2, Some(Frame(1_001))));
    }

    /// Nobody's gap begins after another's that not everybody who spoke of them reckoned with, however many were lowered before
    /// it; and none begins earlier than it has to. In random cases, against going over all of them again and again. Red with only
    /// one round, or with nobody lowered by another.
    #[test]
    fn gaps_from_all_that_was_said() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut lowered = 0;
        for _ in 0..2_000 {
            let mut endings: Vec<Ending> = Vec::new();
            for n in 0..5 {
                // The first of them twice.
                let (who, begun) = (k(n.max(1) as u8), Frame(100 + n));
                let said = (0..=next(3)).map(|_| {
                    let before = endings.iter().filter(|_| next(4) > 0).map(|e| (e.who, e.begun)).collect();
                    let (fits, settled) = (Frame(next(20)), Frame(next(8)));
                    Parted {
                        fits,
                        settled,
                        last: 0,
                        act: Default::default(),
                        reckons_with: before,
                        silent: [].into(),
                        word: Words::default(),
                    }
                });
                endings.push(Ending {
                    who,
                    begun,
                    again: None,
                    said: said.collect(),
                    settled: Frame(next(8)),
                    words: vec![],
                    words_at: Frame(0),
                    gone: true,
                    by: None,
                });
            }
            let settled = |e: &Ending| e.said.iter().map(|s| s.settled).max().max(Some(e.settled));
            let own = |e: &Ending| e.said.iter().map(|s| s.fits).min().max(settled(e));
            let ends = Ends::of_all(endings.clone());
            let at = |e: &Ending| ends.end(&e.who, e.begun).expect("all have spoken");
            for e in &endings {
                let open = |o: &&Ending| {
                    let known = |s: &Parted| s.reckons_with.get(&o.who).is_some_and(|b| *b >= o.begun);
                    o.who != e.who && !e.said.iter().all(known)
                };
                let low = endings.iter().filter(open).map(at).min();
                assert_eq!(
                    Some(at(e)),
                    low.map_or(own(e), |l| own(e).min(Some(l)).max(settled(e))),
                    "{e:?} in {endings:?}"
                );
                lowered += u32::from(Some(at(e)) != own(e));
            }
            endings.reverse();
            assert_eq!(Ends::of_all(endings), ends, "in any order");
        }
        assert!(lowered > 500, "{lowered}");
        let nothing = Ending {
            who: k(1),
            begun: Frame(4),
            again: None,
            said: Vec::new(),
            settled: Frame(0),
            words: vec![],
            words_at: Frame(0),
            gone: true,
            by: None,
        };
        assert_eq!(Ends::of_all([nothing]), Ends::default(), "nothing said");
    }

    /// A part made up of cells along a line, each with one thing in it.
    #[derive(Clone, Debug, Default)]
    struct Line {
        /// By who has them in range.
        ranges: BTreeMap<MemberKey, std::ops::Range<i128>>,
        things: BTreeMap<ObjectId, (i128, u8)>,
        lacks: Vec<i128>,
        second: Vec<i128>,
        open: BTreeSet<ObjectId>,
        leaning: BTreeSet<ObjectId>,
        copies: BTreeMap<ObjectId, Frame>,
        guesses: Vec<(ObjectId, Option<Frame>)>,
    }

    fn at(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, 0, 0] }
    }

    fn missing(x: i128) -> Lack {
        Lack { cell: at(x), within: false }
    }

    impl Part for Line {
        fn common(&self) -> Hash {
            Hash([7; 32])
        }
        fn lacks(&self, _: &MemberKey) -> Vec<Lack> {
            self.lacks.iter().map(|x| missing(*x)).collect()
        }
        fn came_second(&self, _: &MemberKey) -> Vec<Lack> {
            self.second.iter().map(|x| missing(*x)).collect()
        }
        fn open(&self) -> Vec<(ObjectId, Option<CellKey>)> {
            self.open.iter().map(|x| (*x, self.things.get(x).map(|t| at(t.0)))).collect()
        }
        fn leaning(&self) -> Vec<ObjectId> {
            self.leaning.iter().copied().collect()
        }
        fn copy_of(&self, _: &MemberKey, x: ObjectId) -> Option<Frame> {
            self.copies.get(&x).copied()
        }
        fn guesses(&self) -> Vec<(ObjectId, Option<Frame>)> {
            self.guesses.clone()
        }
        fn knows(&self, _: &MemberKey, x: ObjectId) -> bool {
            self.things.contains_key(&x) && !self.open.contains(&x) && !self.copies.contains_key(&x)
        }
        fn cells(&self, a: &MemberKey, b: &MemberKey, left: &[Lack]) -> Vec<SharedCell> {
            let all = self.things.values().filter(|(x, _)| self.shares(a, b, &at(*x), left));
            let mut all: Vec<_> = all.map(|(x, v)| SharedCell { cell: at(*x), hash: Hash([*v; 32]) }).collect();
            all.sort_unstable();
            all
        }
        fn shares(&self, a: &MemberKey, b: &MemberKey, cell: &CellKey, left: &[Lack]) -> bool {
            [a, b].iter().all(|m| self.ranges.get(*m).is_some_and(|r| r.contains(&cell.c[0])))
                && !left.iter().any(|l| l.covers(&Lack { cell: *cell, within: false }))
        }
        fn thing(&self, x: ObjectId) -> Option<(CellKey, Hash)> {
            self.things.get(&x).map(|(x, v)| (at(*x), Hash([*v; 32])))
        }
        fn alone(&self, who: &MemberKey, cell: &CellKey) -> bool {
            self.ranges.iter().all(|(m, r)| r.contains(&cell.c[0]) == (m == who))
        }
        fn has_all(&self, by: &MemberKey, _: &MemberKey, lack: &Lack) -> bool {
            self.ranges.get(by).is_some_and(|r| r.contains(&lack.cell.c[0]))
        }
    }

    /// Both compute these outside the cells they share.
    struct Heap(Option<Vec<ObjectId>>);

    impl Passed for Heap {
        fn told(&self, _: &MemberKey, _: Frame) -> Short {
            Short([1; 16])
        }
        fn acts(&self, _: &MemberKey, _: Frame) -> Short {
            Short::default()
        }
        fn got(&self, _: &MemberKey, _: Frame) -> Short {
            Short([2; 16])
        }
        fn both(&self, _: &MemberKey, _: Frame) -> Option<Vec<ObjectId>> {
            self.0.clone()
        }
    }

    /// Two players, each with four cells, two of them the same: `x` lies in cell `x`.
    fn two() -> (Line, impl Fn(&Line, u8, &Heard, &Heap) -> Option<Stated>) {
        // No thing's hash is zeros: those stand for one that is missing.
        let things = (0..6).map(|x| (ObjectId::from_u128(x), (x as i128, x as u8 + 1))).collect();
        let line = Line { ranges: [(k(1), 0..4), (k(2), 2..6)].into(), things, ..Line::default() };
        let by = |l: &Line, who: u8, heard: &Heard, heap: &Heap| {
            state(l, &k(who), (Frame(18), Hash([3; 32])), &[k(2), k(1)], heard, heap)
        };
        (line, by)
    }

    /// (@chunks-reviewer) Whoever came into a place after somebody else names it for a moment, and what the two have fits though it is another there. But never so many that somebody would have to say that they miss
    /// more than they name, or would name larger places: then they state those as they have them. Red with these named like all that is missing.
    #[test]
    fn a_place_somebody_came_to_second_is_named_as_long_as_there_is_room() {
        let (line, by) = two();
        let none = Heap(Some(Vec::new()));
        let mut second = line.clone();
        second.things.get_mut(&ObjectId::from_u128(3)).expect("it is there").1 = 99;
        let fits = |second: &Line| {
            let mine = by(second, 2, &Heard::default(), &none).expect("ready");
            let heard = Heard { lacks: [(k(2), mine.lacks.clone())].into(), ..Heard::default() };
            let theirs = by(&line, 1, &heard, &none).expect("ready");
            assert!(mine.is_well_formed(&k(2)) && !mine.more, "{}", mine.lacks.len());
            (mine.lacks.clone(), mine.with(&k(1)).expect("named").both == theirs.with(&k(2)).expect("named").both)
        };
        assert_eq!(fits(&second), (vec![], false), "as it was");
        second.second = vec![3];
        assert_eq!(fits(&second), (vec![missing(3)], true));
        // With as many others as a statement names, there is no room for one more.
        second.lacks = (100..100 + MAX_LACKS as i128).collect();
        let (named, fit) = fits(&second);
        assert!(named.len() == MAX_LACKS && !named.contains(&missing(3)) && !fit, "{}", named.len());
        (second.lacks, second.second) = (vec![], (3..4 + MAX_LACKS as i128).collect());
        assert_eq!(fits(&second), (vec![], false), "none of them, if they are too many");
    }

    /// (Piece 4g) What is a guess in a place that the member misses for it isn't named by itself, but for what only went by a copy: nobody may have that for real, and then
    /// somebody has to say how it is. At most as many as a statement takes, and no more is said to be guessed for it. Red with only the place named: then nothing settles.
    #[test]
    fn what_leans_in_a_place_of_ones_own_is_named_too() {
        let (mut line, by) = two();
        let id = ObjectId::from_u128;
        let none = Heap(Some(Vec::new()));
        let says = |l: &Line| {
            let s = by(l, 1, &Heard::default(), &none).expect("ready");
            assert!(s.is_well_formed(&k(1)));
            (s.open, s.more, s.lacks)
        };
        (line.open, line.lacks) = ([id(1), id(2), id(3)].into(), vec![1, 2]);
        assert_eq!(says(&line), (vec![id(3)], false, vec![missing(1), missing(2)]));
        line.leaning = [id(1), id(3)].into();
        assert_eq!(says(&line), (vec![id(1), id(3)], false, vec![missing(1), missing(2)]));
        // A great many of them, all in one place.
        let many = (100..100 + 2 * MAX_THINGS as u128).map(id);
        many.clone().for_each(|x| _ = line.things.insert(x, (1, 1)));
        line.open.extend(many.clone());
        line.leaning.extend(many);
        let (open, more, _) = says(&line);
        assert!(open.len() == MAX_THINGS && open.contains(&id(3)) && !more, "{more}");
    }

    /// (@chunks-reviewer) Somebody else guesses a thing that this member has only as an old copy, though they are there. They don't vouch for it, and they name it: else they would be taken for one who has
    /// all there is and doesn't know of it, and the other one would let go of it. They go on for a round after that one has it for real, so that they are told. Of what nobody asks about they
    /// say nothing. Red with it only not vouched for, and with it named only while the other one guesses it.
    #[test]
    fn what_is_asked_about_and_only_a_copy_is_named() {
        let (mut line, by) = two();
        let id = ObjectId::from_u128;
        let none = Heap(Some(Vec::new()));
        line.copies = [(id(2), Frame(9)), (id(3), Frame(7))].into();
        let guesses = Heard { open: [(k(2), vec![id(1), id(2)])].into(), ..Heard::default() };
        let after = Heard { still: [id(1), id(2)].into(), ..Heard::default() };
        // Somebody else's copy is nothing to go by for one's own.
        let theirs = Heard { copies: [(k(2), vec![id(1), id(2)])].into(), ..Heard::default() };
        for (heard, copies, vouched) in [
            (Heard::default(), vec![], vec![]),
            (guesses, vec![id(2)], vec![id(1)]),
            (after, vec![id(2)], vec![]),
            (theirs, vec![], vec![id(1)]),
        ] {
            let s = by(&line, 1, &heard, &none).expect("ready");
            assert_eq!((s.is_whole(), &s.vouched), (copies.is_empty(), &vouched), "{heard:?}");
            assert_eq!(s.copies, copies.iter().map(|x| (*x, Frame(9))).collect::<Vec<_>>(), "{heard:?}");
            assert!(s.open.is_empty() && s.is_well_formed(&k(1)));
        }
    }

    /// What is a guess is named among the copies as well, with the frame up to which it was certain or that of the statement, and the other one leaves it out once. Red with only what others guess named there.
    #[test]
    fn a_guess_is_named_with_the_frame_it_was_certain_up_to() {
        let (mut line, by) = two();
        let x = ObjectId::from_u128(1);
        (line.open, line.leaning) = ([x].into(), [x].into());
        (line.lacks, line.guesses) = (vec![1], vec![(x, None), (ObjectId::from_u128(2), Some(Frame(4)))]);
        let none = Heap(Some(Vec::new()));
        let all_the_while = by(&line, 1, &Heard::default(), &none).expect("ready");
        assert_eq!(all_the_while.copies, [(x, all_the_while.frame)]);
        line.guesses[0].1 = Some(Frame(4));
        let s = by(&line, 1, &Heard::default(), &none).expect("ready");
        assert_eq!((s.open.clone(), s.copies.clone()), (vec![x], vec![(x, Frame(4))]), "the other one isn't a guess");
        assert!(s.is_well_formed(&k(1)));
        let (whole, _) = two();
        let heard = Heard {
            lacks: [(k(1), s.lacks.clone())].into(),
            open: [(k(1), s.open.clone())].into(),
            copies: [(k(1), vec![x])].into(),
            ..Heard::default()
        };
        let other = by(&whole, 2, &heard, &none).expect("ready");
        assert_eq!(other.with(&k(1)).map(|w| w.both), s.with(&k(2)).map(|w| w.both));
        assert_eq!(other.vouched, [x]);
    }

    /// The two state the same of what both have, whatever lies in the cells of one of them alone. What both compute of
    /// that counts as well, and what one of them misses or guesses is left out by both, once they know. Red with the things
    /// outside the shared cells left out of the hash, or with only one's own lacks reckoned with.
    #[test]
    fn two_who_hold_the_same_state_the_same() {
        let (line, by) = two();
        let none = Heap(Some(Vec::new()));
        let both = |l: &Line, who: u8, heard: &Heard, heap: &Heap| {
            let s = by(l, who, heard, heap).expect("ready");
            assert!(s.is_well_formed(&k(who)));
            assert_eq!((s.with.len(), s.with[0].member), (1, k(3 - who)));
            s.with[0].both
        };
        let nothing = Heard::default();
        let same = both(&line, 1, &nothing, &none);
        assert_eq!(both(&line, 2, &nothing, &none), same);
        let id = ObjectId::from_u128;
        let other = |x: u128| {
            let mut l = line.clone();
            l.things.get_mut(&id(x)).expect("there").1 = 99;
            l
        };
        assert_eq!(both(&other(0), 1, &nothing, &none), same, "in a cell of one's own");
        assert_ne!(both(&other(2), 1, &nothing, &none), same, "in a shared one");
        let heap = Heap(Some(vec![id(0), id(2)]));
        let with = both(&line, 1, &nothing, &heap);
        assert_ne!(with, same);
        assert_ne!(both(&other(0), 1, &nothing, &heap), with, "both compute it");
        let mut without = line.clone();
        without.things.remove(&id(0));
        assert_ne!(both(&without, 1, &nothing, &heap), with, "it should be here");
        assert_eq!(by(&line, 1, &nothing, &Heap(None)), None, "not yet known");

        // Two misses what lies in cell 3, and says so.
        let mut less = other(3);
        less.lacks = vec![3];
        let said = by(&less, 2, &nothing, &none).expect("ready");
        assert_eq!(said.lacks, [missing(3)]);
        let heard = Heard { lacks: [(k(2), said.lacks.clone())].into(), ..Heard::default() };
        assert_ne!(said.with[0].both, same);
        assert_eq!(both(&line, 1, &heard, &none), said.with[0].both);

        // And it guesses 0, which lies in no cell of its own. One has that for real, and says so.
        let mut guess = other(0);
        guess.open = [id(0)].into();
        let said = by(&guess, 2, &nothing, &heap).expect("ready");
        assert_eq!(said.open, [id(0)]);
        let heard = Heard { open: [(k(2), said.open.clone())].into(), ..Heard::default() };
        let one = by(&line, 1, &heard, &heap).expect("ready");
        assert_eq!((one.with[0].both, one.vouched), (said.with[0].both, vec![id(0)]));
        // A guess in a place that it misses anyway isn't named twice.
        guess.lacks = vec![0];
        assert!(by(&guess, 2, &nothing, &heap).expect("ready").open.is_empty());
    }

    /// Whoever misses more places than a statement holds names them by larger ones: each is in one of those, and nothing is left open. Few are named
    /// as they are. Red with the rest left out and "there is more" instead: then nobody settles while somebody comes to a place with many
    /// things; and red with what they guess left out by the larger ones.
    #[test]
    fn many_missing_places_are_named_by_larger_ones() {
        let (mut line, by) = two();
        for n in [MAX_LACKS as u128, 600, 5_000] {
            // No two of them beside each other.
            line.lacks = (0..n as i128).map(|x| 2 * x).collect();
            let s = by(&line, 1, &Heard::default(), &Heap(Some(Vec::new()))).expect("ready");
            assert!(!s.more && s.is_well_formed(&k(1)), "{n}: {} named", s.lacks.len());
            assert!(line.lacks.iter().all(|x| s.lacks.iter().any(|l| l.covers(&missing(*x)))), "{n}: each is in one");
            assert_eq!(n as usize <= MAX_LACKS, s.lacks.iter().all(|l| !l.within), "{n}: only if they are too many");
            assert!(s.lacks.len() > MAX_LACKS / 2, "{n}: no larger than needed, {} named", s.lacks.len());
        }
        // A thing that they guess in a cell that isn't theirs, and that a larger one named for others is around.
        let x = ObjectId::from_u128(77);
        (line.lacks, line.open) = ((0..600).map(|x| 2 * x).collect(), [x].into());
        line.things.insert(x, (101, 5));
        let s = by(&line, 1, &Heard::default(), &Heap(Some(Vec::new()))).expect("ready");
        assert!(s.lacks.iter().any(|l| l.covers(&missing(101))) && s.is_well_formed(&k(1)));
        assert_eq!(s.open, [x], "it is named all the same");
    }

    /// Who misses more than a statement holds says that there is more.
    #[test]
    fn it_says_that_there_is_more_than_it_names() {
        let (mut line, by) = two();
        let full = MAX_THINGS as u128;
        for (n, more) in [(full, false), (full + 1, true)] {
            line.open = (100..100 + n).map(ObjectId::from_u128).collect();
            let s = by(&line, 1, &Heard::default(), &Heap(Some(Vec::new()))).expect("ready");
            assert_eq!((s.open.len(), s.more, s.is_well_formed(&k(1))), (MAX_THINGS, more, true));
        }
    }

    /// Each of `reckons_with` has one gap, which began at 1,000 and their number.
    fn said(fits: u64, settled: u64, reckons_with: &[MemberKey]) -> Parted {
        let reckons_with = reckons_with.iter().map(|m| (*m, begun(m))).collect();
        let (fits, settled) = (Frame(fits), Frame(settled));
        Parted {
            fits,
            settled,
            last: 7,
            act: Default::default(),
            reckons_with,
            silent: [].into(),
            word: Words::default(),
        }
    }
    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }
    fn begun(m: &MemberKey) -> Frame {
        Frame(1_000 + u64::from(m.0[0]))
    }
    fn ending(n: u8, said: &[Parted]) -> Ending {
        Ending {
            who: k(n),
            begun: begun(&k(n)),
            again: None,
            said: said.to_vec(),
            settled: Frame(0),
            words: vec![],
            words_at: Frame(0),
            gone: true,
            by: None,
        }
    }

    /// What a silent player may have changed is settled only up to where they are known, all else up to the common frame. Red with
    /// what lies in no cell left out, or a place open past the common frame.
    #[test]
    fn a_place_is_settled_as_far_as_nobody_silent_can_change_it() {
        use crate::presence::{Centres, ORDINARY, Presences, Reach};
        let mut p = Presences::default();
        p.set_reach(Reach::NEAR, [], Frame(0));
        let near = pe_core::Pos::ORIGIN.cell(ORDINARY).expect("a level there is");
        p.sign(k(1), Centres::of(pe_core::Pos::ORIGIN, ORDINARY).expect("a place"), false, Frame(1), 60)
            .expect("the first");
        let by = |x: i128| CellKey { c: [near.c[0] + x, near.c[1], near.c[2]], ..near };
        let one = |acts, fits| {
            let silent = Silent { who: k(1), acts: Frame(acts), fits: Frame(fits) };
            let range = p.range(&k(1)).expect("somewhere").clone();
            SilentPart { silent, range, links: vec![by(70)], parts: Vec::new() }
        };
        let mut parts = SettledParts { all: Frame(500), open: None };
        assert_eq!((parts.of(&near), parts.common()), (Frame(500), Frame(500)));
        parts.open =
            Some(OpenParts { silent: vec![one(300, 200)], cells: [(by(50), Frame(250)), (by(60), Frame(900))].into() });
        assert_eq!([near, by(50), by(60), by(70), by(80)].map(|c| parts.of(&c).0), [200, 249, 500, 200, 500]);
        assert_eq!(parts.common(), Frame(200));
        parts.open = Some(OpenParts { silent: vec![one(300, 400)], cells: BTreeMap::new() });
        assert_eq!(parts.of(&near), Frame(299));
    }

    #[test]
    fn time_ends_at_the_last_frame_that_fits_with_all_but_never_below_what_is_settled() {
        let end = |said: &[Parted]| Ends::of_all([ending(1, said)]).end(&k(1), begun(&k(1))).map(|f| f.0);
        assert_eq!(end(&[]), None);
        assert_eq!(end(&[said(90, 60, &[]), said(72, 54, &[]), said(108, 72, &[])]), Some(72));
        // One of them names far too low a frame. Red with the lowest one whatever it is.
        let odd = [said(90, 60, &[]), said(6, 0, &[]), said(108, 72, &[])];
        assert_eq!((end(&odd), disputed(&odd)), (Some(72), true));
        assert!(!disputed(&[said(90, 60, &[]), said(72, 54, &[]), said(108, 72, &[])]) && !disputed(&[]));
    }

    /// Two are gone soon after one another. Red in both halves if the first one's end stays, or the second's isn't lowered:
    /// what one of them stated past the other's end was computed with the other's part.
    #[test]
    fn whoever_is_gone_ends_no_later_than_another_nobody_reckoned_with() {
        let ends = |all: &[Ending]| {
            let e = Ends::of_all(all.iter().cloned());
            [1, 2, 3].map(|n| e.end(&k(n), begun(&k(n))).map(|f| f.0))
        };
        // Long gone, and everybody knows.
        let old = ending(3, &[said(40, 40, &[])]);
        let first = ending(1, &[said(100, 50, &[k(3)])]);
        assert_eq!(ends(&[old.clone(), first.clone()]), [Some(100), None, Some(40)]);
        // The second's part fitted for less long: the first ends there too.
        let short = ending(2, &[said(60, 50, &[k(3)])]);
        assert_eq!(ends(&[old.clone(), first.clone(), short]), [Some(60), Some(60), Some(40)]);
        // It fitted for longer, but one who said so didn't reckon with the first one's end.
        let one = ending(2, &[said(120, 50, &[k(1), k(3)]), said(120, 50, &[k(3)])]);
        assert_eq!(ends(&[old.clone(), first.clone(), one]), [Some(100), Some(100), Some(40)]);
        // All did: the first had been gone for a while.
        let all = ending(2, &[said(120, 110, &[k(1), k(3)]), said(130, 50, &[k(1), k(3)])]);
        assert_eq!(ends(&[old, first, all]), [Some(100), Some(120), Some(40)]);
    }

    /// Whoever jumps ahead is gone for a while, perhaps more than once. An older gap still counts after the next one, and that
    /// somebody goes on again changes nothing that was stepped before. Red with only the newest gap looked at.
    #[test]
    fn somebody_who_goes_on_counts_again() {
        let gap =
            |begun, last, again: Option<u64>| Gap { begun: Frame(begun), last: Frame(last), again: again.map(Frame) };
        let of = |gaps: &[Gap]| gaps.iter().map(|g| (k(1), *g)).collect::<Ends>();
        let ends = of(&[gap(300, 250, None), gap(100, 40, Some(120))]);
        let counts = |f: u64| ends.counts(&k(1), Frame(f));
        assert_eq!([40, 41, 119, 120, 250, 251, 900].map(counts), [true, false, false, true, true, false, false]);
        assert!(ends.counts(&k(9), Frame(500)));
        assert_eq!((ends.end(&k(1), Frame(100)), ends.end(&k(1), Frame(7))), (Some(Frame(40)), None));
        assert_eq!(ends.newest(), [(k(1), Frame(300))].into());
        assert_eq!([90, 120, 900].map(|f| ends.since(&k(2), &k(1), Frame(f)).0), [0, 120, 120]);
        assert_eq!(ends.at(Frame(40)).collect::<Vec<_>>(), [k(1)]);
        // The lowest frame at which time runs otherwise.
        let changed = |a: &Ends, b: &Ends| (a.changed_from(b).map(|f| f.0), b.changed_from(a).map(|f| f.0));
        let first = of(&[gap(100, 40, Some(120))]);
        assert_eq!(changed(&first, &ends), (Some(251), Some(251)));
        assert_eq!(changed(&first, &of(&[gap(100, 40, None)])), (None, None), "that is an entry");
        assert_eq!(changed(&first, &of(&[gap(100, 60, Some(120))])), (Some(41), Some(41)));
        assert_eq!(changed(&first, &Ends::default()), (Some(41), Some(41)));
        // Whatever frame somebody names.
        let far = of(&[gap(100, u64::MAX, None)]);
        assert_eq!(changed(&first, &far), (Some(41), Some(41)));
        assert_eq!(changed(&far, &Ends::default()), (None, None));
        // Two at the same frame.
        let two: Ends =
            [(k(1), gap(1, 50, None)), (k(3), gap(2, 50, None)), (k(2), gap(3, 40, None))].into_iter().collect();
        assert_eq!(two.at(Frame(50)).collect::<Vec<_>>(), [k(1), k(3)]);
    }

    /// Whoever goes on and is gone again before anything of theirs has settled has two gaps that end their time at the same frame:
    /// the second covers what they signed in between. Red with only the frame compared at which each gap ends their time, and with each gap left out by itself that was over before the
    /// frame that is asked for.
    #[test]
    fn two_gaps_may_end_at_the_same_frame() {
        let gap =
            |begun, last, again: Option<u64>| Gap { begun: Frame(begun), last: Frame(last), again: again.map(Frame) };
        let of = |gaps: &[Gap]| gaps.iter().map(|g| (k(1), *g)).collect::<Ends>();
        let once = of(&[gap(100, 40, Some(120))]);
        let both = of(&[gap(100, 40, Some(120)), gap(200, 40, None)]);
        let within = |e: &Ends, f: u64| e.within(Frame(f)).next().is_some();
        assert_eq!([39, 40, 99, 100, 199].map(|f| within(&once, f)), [false, true, true, false, false]);
        assert_eq!([39, 40, 120, 199, 200].map(|f| within(&both, f)), [false, true, true, true, false]);
        assert_eq!(once.changed_from(&both), Some(Frame(121)), "not from 41: they were away all the time till 120");
        assert_eq!(both.changed_from(&once), Some(Frame(121)));
        // The first was over at 120, and the second one goes on until 200.
        let none = Ends::default();
        let since = |f: u64| [none.changed_since(&once, Frame(f)), once.changed_since(&none, Frame(f))];
        assert_eq!([since(120), since(121)], [[Some(Frame(41)); 2], [None; 2]]);
        let since = |f: u64| [once.changed_since(&both, Frame(f)), both.changed_since(&once, Frame(f))];
        assert_eq!([150, 200, 201].map(since), [[Some(Frame(121)); 2], [Some(Frame(121)); 2], [None; 2]]);
    }

    fn cell(level: i32, x: i128) -> CellKey {
        CellKey { level, c: [x, 0, 0] }
    }
    fn lack(level: i32, x: i128, within: bool) -> Lack {
        Lack { cell: cell(level, x), within }
    }
    fn me() -> MemberKey {
        MemberKey([1; 32])
    }
    fn stated() -> Stated {
        let with = |n: u8| With {
            member: MemberKey([n; 32]),
            both: Short::default(),
            left: Short::default(),
            told: Short([n; 16]),
            got: Short([0; 16]),
            since: Frame(0),
            acts: Short::default(),
        };
        Stated {
            frame: Frame(18),
            settled: Frame(0),
            from: Frame(0),
            actions: Hash([3; 32]),
            common: Short([4; 16]),
            with: vec![with(2), with(3)],
            lacks: vec![lack(-5, 1, true), lack(-5, 2, false)],
            open: vec![ObjectId::from_u128(1), ObjectId::from_u128(9)],
            more: false,
            vouched: vec![],
            copies: vec![],
        }
    }

    #[test]
    fn only_what_is_in_order_and_within_the_limits_is_well_formed() {
        let ok = stated();
        assert!(ok.is_well_formed(&me()));
        assert_eq!(ok.with(&MemberKey([3; 32])).map(|w| w.told), Some(Short([3; 16])));
        assert_eq!(ok.with(&me()), None);
        type Change = fn(&mut Stated);
        let wrong: [(&str, Change); 13] = [
            ("forgotten itself", |s| s.from = Frame(19)),
            ("two of one member", |s| s.with[1].member = s.with[0].member),
            ("out of order", |s| s.with.swap(0, 1)),
            ("about itself", |s| s.with[0].member = me()),
            ("cubes out of order", |s| s.lacks.swap(0, 1)),
            ("a cube in another", |s| s.lacks = vec![lack(-5, 2, false), lack(-4, 1, true)]),
            ("no such cube", |s| s.lacks = vec![lack(i32::MAX, 0, true)]),
            ("too many things", |s| s.open = (0..=MAX_THINGS as u128).map(ObjectId::from_u128).collect()),
            ("a thing twice", |s| s.open[1] = s.open[0]),
            ("too many copies", |s| {
                s.copies = (0..=MAX_THINGS as u128).map(|n| (ObjectId::from_u128(n), Frame(0))).collect()
            }),
            ("a copy that is right up to later", |s| s.copies = vec![(ObjectId::from_u128(1), s.frame.next())]),
            ("copies out of order", |s| s.copies = [2, 1].map(|n| (ObjectId::from_u128(n), Frame(0))).into()),
            ("vouched out of order", |s| s.vouched = vec![ObjectId::from_u128(2), ObjectId::from_u128(1)]),
        ];
        for (what, change) in wrong {
            let mut s = stated();
            change(&mut s);
            assert!(!s.is_well_formed(&me()), "{what}");
        }
    }

    #[test]
    fn only_the_outermost_places_are_named() {
        let all = [
            lack(-5, 2, true),
            lack(-4, 1, true),
            lack(-6, 40, false),
            lack(-5, 3, false),
            lack(-6, 40, true),
            lack(-5, -1, false),
            // Says nothing of the cells in it.
            lack(-4, 0, false),
            lack(-5, 0, false),
        ];
        let mut want =
            vec![lack(-4, 1, true), lack(-6, 40, true), lack(-5, -1, false), lack(-4, 0, false), lack(-5, 0, false)];
        want.sort();
        assert_eq!(outermost(all), want);
        assert_eq!(outermost(outermost(all)), want);
        assert!(is_outermost(&want) && !is_outermost(&all));
        // One covered by another, one twice, two out of order.
        for (at, more) in [(0, lack(-4, 1, false)), (0, want[0]), (0, lack(-6, 41, true))] {
            let mut odd = want.clone();
            odd.insert(at, more);
            assert_eq!(is_outermost(&odd), outermost(odd.clone()) == odd, "{more:?} at {at}");
            assert!(!is_outermost(&odd), "{more:?} at {at}");
        }
        let everything = Lack { cell: crate::cubes::EVERYTHING, within: true };
        assert_eq!(outermost(all.into_iter().chain([everything])), [everything]);
        assert!(!is_outermost(&[lack(-5, 3, false), everything]) && is_outermost(&[everything]));
        let big = lack(-4, 1, true);
        assert!(big.meets(&lack(-6, 7, false)) && lack(-6, 7, false).meets(&big) && !big.meets(&lack(-6, 8, true)));
        assert!(!lack(-4, 1, false).meets(&lack(-6, 7, true)));
    }

    /// Each part of it counts, and none can pass for another.
    #[test]
    fn what_both_have_covers_every_part() {
        let c = |x, h| SharedCell { cell: cell(-5, x), hash: Hash([h; 32]) };
        let t = |n: u128, h| (ObjectId::from_u128(n), Hash([h; 32]));
        let (l, id) = (|x, within| lack(-5, x, within), ObjectId::from_u128);
        let all = [
            shared(&[], &[], &[], &[]),
            shared(&[c(1, 1)], &[], &[], &[]),
            shared(&[c(2, 1)], &[], &[], &[]),
            shared(&[c(1, 2)], &[], &[], &[]),
            shared(&[c(1, 1), c(2, 1)], &[], &[], &[]),
            shared(&[c(1, 1)], &[t(1, 1)], &[], &[]),
            shared(&[c(1, 1)], &[t(2, 1)], &[], &[]),
            shared(&[c(1, 1)], &[t(1, 2)], &[], &[]),
            shared(&[c(1, 1)], &[], &[l(2, false)], &[]),
            shared(&[c(1, 1)], &[], &[l(2, true)], &[]),
            shared(&[], &[], &[l(1, true)], &[]),
            shared(&[], &[], &[], &[id(1)]),
            shared(&[], &[], &[], &[id(2)]),
        ];
        let distinct: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!(distinct.len(), all.len());
    }

    #[test]
    fn a_running_hash_remembers_what_is_over() {
        let (a, b) = (Hash([1; 32]), Hash([2; 32]));
        let zero = Short::default();
        let one = chained(zero, Frame(3), a);
        assert_ne!(one, chained(zero, Frame(4), a));
        assert_ne!(one, chained(zero, Frame(3), b));
        // Made and removed again, against never made.
        assert_ne!(chained(one, Frame(5), b), zero);
        assert_ne!(chained(one, Frame(5), b), chained(zero, Frame(5), b));
    }

    /// (Batch 1335) Somebody was let in and gone again before they were anywhere, and the world knows that by itself. They count up to their leaving and no longer, nothing is stepped again for it, no place was theirs last, and
    /// nobody who leaves later ends earlier for it, though what is said of that one doesn't name them. Red with only the ends kept of which something was said.
    #[test]
    fn whoever_was_never_anywhere_ends_as_they_leave() {
        let begun = begun(&k(1));
        let nowhere = Ending { settled: begun, by: Some(EntryRef(Hash([7; 32]))), ..ending(1, &[]) };
        let ends = Ends::of_all([nowhere.clone()]);
        assert_eq!(ends.of(&k(1)), [Gap { begun, last: begun, again: None }]);
        assert!(ends.counts(&k(1), begun) && !ends.counts(&k(1), begun.next()));
        assert_eq!((Ends::default().changed_from(&ends), ends.at(begun).count()), (None, 0));
        let cell = CellKey { level: 0, c: [1, 0, 0] };
        assert!(!ends.is_last_of(&cell, Frame(1)) && ends.words() == 0 && ends.over(&k(1), &cell, begun).is_none());
        let later = Ending { begun: Frame(begun.0 + 900), ..ending(2, &[said(begun.0 + 800, begun.0 + 700, &[])]) };
        let own = Ends::of_all([later.clone()]).end(&k(2), later.begun);
        assert_eq!(own, Some(Frame(begun.0 + 800)));
        assert_eq!(Ends::of_all([nowhere.clone(), later.clone()]).end(&k(2), later.begun), own);
        // Of whoever only let go of their part, or as long as the world doesn't know it, nothing said is no end.
        for not in [Ending { gone: false, ..nowhere.clone() }, Ending { settled: Frame(begun.0 - 1), ..nowhere }] {
            assert_eq!(Ends::of_all([not]), Ends::default());
        }
    }

    /// Three knew something of somebody's places when they were gone. For each place the newest that any of them has counts, whoever it is, and nothing that was done there after that. Whoever
    /// has as much of it needn't ask, and whoever has less does. Of somebody who only let go of their part nothing is said here. Red with one frame for all of their places.
    #[test]
    fn of_somebody_who_is_gone_the_newest_that_anybody_has_counts() {
        let cell = |x| CellKey { level: 0, c: [x, 0, 0] };
        let word =
            |all, places: &[(i128, u64)]| Word::new(Frame(all), places.iter().map(|(x, f)| (cell(*x), Frame(*f))));
        let with = |by, all, places: &[(i128, u64)]| (k(by), word(all, places));
        // The first one had asked for place 1 by itself, and what it has of 2 is older than what the second one was told of everything.
        let ended = Ending {
            words: vec![with(2, 600, &[(1, 750), (2, 650)]), with(3, 720, &[(3, 710)]), with(4, 720, &[(1, 730)])],
            ..ending(1, &[said(800, 700, &[])])
        };
        // Whoever holds the domain only since 650 doesn't know what somebody lacks who had their word up to 600.
        let mut late = ended.clone();
        late.words[1].1.from = Frame(650);
        let late = Ends::of_all([late]);
        let has = |n, since| late.has_word(&k(n), &k(1), (late.of(&k(1))[0].begun, Frame(since)));
        assert_eq!([has(3, 600), has(3, 650), has(4, 600)], [false, true, true]);
        let ends = Ends::of_all([ended.clone()]);
        let gap = ends.of(&k(1))[0];
        assert_eq!(ends.word(&k(1), gap.begun), Some(&word(720, &[(1, 750)])));
        let over = |x, since| ends.over(&k(1), &cell(x), Frame(since)).is_some();
        assert_eq!(
            [over(1, 749), over(1, 750), over(2, 719), over(2, 720), over(9, 720)],
            [false, true, false, true, true]
        );
        assert_eq!(ends.over(&k(1), &cell(2), Frame(720)), Some(gap.last.next()));
        assert_eq!([2, 3, 4].map(|n| ends.has_word(&k(n), &k(1), (gap.begun, Frame(600)))), [false, true, true]);
        // What somebody has as of later than that they had worked out themselves.
        assert!(ends.is_last_of(&cell(2), Frame(721)) && !ends.is_last_of(&cell(2), Frame(720)));
        assert!(!ends.is_last_of(&cell(1), Frame(740)) && !ends.is_last_of(&cell(2), Frame(gap.last.0 + 1)));
        let here = Ends::of_all([Ending { gone: false, ..ended }]);
        assert_eq!((here.word(&k(1), gap.begun), here.over(&k(1), &cell(9), Frame(799))), (None, None));
        // Nobody knew anything of theirs: their places are as they were before.
        let nobody = Ends::of_all([ending(1, &[said(800, 700, &[])])]);
        assert!(nobody.over(&k(1), &cell(1), Frame(0)).is_some());
        // Of however many places: one that was left out would count as right for whoever has less of it (@design-reviewer).
        let many = Word::new(Frame(5), (0..1_000).map(|x| (cell(x), Frame(x as u64))));
        assert_eq!((many.places.len(), many.of(&cell(999)), many.of(&cell(6))), (994, Frame(999), Frame(6)));
    }
}
