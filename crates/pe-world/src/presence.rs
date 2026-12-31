//! Who is in range of what, in the world (world-model.md 3.5b): the table that [`pe_seams::presence`] reckons with, changed by
//! signed entries alone; what the others know of the end of somebody who is gone; and the cells that began without their real
//! state.
//!
//! **A domain that is there whole for everybody has none of it,** and every member is present everywhere.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, MemberKey};
use pe_seams::Reason;
use pe_seams::cubes::is_cube;
use pe_seams::presence::{
    Centres, Event, MOST_LINKS, Presences, Reach, read_cell, read_varint, write_cell, write_varint,
};
use pe_seams::statement::{Asked, Ending, Ends, Parted, Word, Words};

use crate::agreed::{Agreed, Answer, Said};
use crate::world::{World, perm};

/// What somebody knows of the end of `who`, who is gone or let go of their own part ([`Input::Parts`](crate::Input::Parts)). Time ran because of them only as far as everybody can tell what
/// happened there. That frame follows from what all others say, and anybody who has the signed statements can check it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gone {
    pub who: MemberKey,
    /// Which end of theirs: the frame at which it began ([`Left::at`]).
    pub began: Frame,
    /// The last frame at which their statement fits what the author has.
    pub fits: Frame,
    /// The number of their last statement that the author has.
    pub statement: u64,
    /// The frame up to which everything is settled for the author.
    pub settled: Frame,
    /// Their last entry that the author has: its frame, its place in their chain, and its id.
    pub last: (Frame, u64, EntryRef),
    /// The others whose time had ended in the world the author says this of, in order, each with the frame at which their
    /// newest end began: what one of them stated may rest on another who disappeared before.
    pub reckons_with: Vec<(MemberKey, Frame)>,
    /// Of whom the author hears nothing, in order: nobody waits for what they have to say, once all who have said it name them.
    pub silent: Vec<MemberKey>,
    /// How new what the author has of their places is, and of those of whoever was gone before.
    pub word: Words,
    /// It was said in this frame, once the end was known without the author, whom nobody heard: only [`Self::word`] of it counts. No author says that themselves.
    pub late: Option<Frame>,
}

fn u64_of(b: &mut &[u8]) -> Option<u64> {
    let (v, rest) = b.split_first_chunk::<8>()?;
    *b = rest;
    Some(u64::from_le_bytes(*v))
}

fn key_of(b: &mut &[u8]) -> Option<[u8; 32]> {
    let (v, rest) = b.split_first_chunk::<32>()?;
    *b = rest;
    Some(*v)
}

fn byte_of(b: &mut &[u8]) -> Option<u8> {
    let (&v, rest) = b.split_first()?;
    *b = rest;
    Some(v)
}

/// `how many u8 ‖ the cells`, in order, of those that somebody is linked to.
pub(crate) fn write_links(out: &mut Vec<u8>, cells: &[CellKey]) {
    out.push(cells.len().min(255) as u8);
    cells.iter().for_each(|c| write_cell(out, c));
}

pub(crate) fn read_links(b: &mut &[u8]) -> Option<Vec<CellKey>> {
    let n = usize::from(byte_of(b)?);
    let cells = (0..n).map(|_| read_cell(b)).collect::<Option<Vec<_>>>()?;
    (n <= MOST_LINKS && cells.is_sorted_by(|a, b| a < b)).then_some(cells)
}

/// Somebody whose time ends: who was taken out of the world, by their own leave or by a removal; or who is too slow, and lets
/// go of their own part to go on with that of the others. It follows from the entry that did it, so it is the same for
/// everybody, also for whoever joins afterwards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    /// The frame at which they were taken out, or said that their part ends.
    pub at: Frame,
    /// The frame at which they had come: there is no part of theirs before it, so none ends there.
    pub came: Frame,
    /// The number of the last statement that belongs to it, by their own word; `None` for somebody who was taken out.
    pub until: Option<u64>,
    /// The frame from which on they are there again.
    pub on: Option<Frame>,
    /// All who have to have said what they know, and what counts of it is all that is kept. From then on nothing said of this end
    /// changes it, and neither does it who goes: others may have settled with it. It has the highest frame that anybody who spoke had
    /// settled, also of those whose word doesn't count, or the last one before [`Self::came`] if that is later: the end is never below that.
    /// Of somebody who was gone before they had ever said where they are it is known at once, and is [`Self::at`]: no time ran because of them.
    pub known: Option<Frame>,
    /// Who has to say what they know of the end, in order: all who were members then and have been ever since. Whoever came
    /// later never had anything of theirs. Nobody, if they were never anywhere.
    pub others: Vec<MemberKey>,
    /// The entry that took them out, or their own word that they give up. If it is that or their own leaving, and all others have it, their part goes as far as it ([`Ends::of_all`]).
    pub by: Option<EntryRef>,
}

/// How many seconds an end is kept at least, once it is known.
pub const KEPT: u64 = pe_seams::statement::ENDS_KEPT;
/// How many seconds after an end began it is known at the earliest without the word of somebody whom the others call silent. Since what
/// is known stays, whoever speaks first could else decide it alone, by calling all others silent.
const WAITED: u64 = 5;
/// How many seconds after an end began those who have to say something of it are waited for to name the same last statement and entry. What one of them has and the others lack is
/// on its way until then; if it isn't there by now, nobody may have it any more, and nothing would ever settle again.
const ALIKE_WITHIN: u64 = 15;
/// How many seconds after an end began it is known by the word of those who have spoken, whoever else hasn't. Somebody may have nothing to say for as long as they are there: whoever has only just come and
/// begins anew has no world to compare with, and gets none before the end is known (case 45, @chunks-reviewer).
const ANYBODY_WITHIN: u64 = 60;
/// How many seconds after going on somebody may let go of their part again: so nobody fills the table with ends.
const APART: u64 = 10;

impl Gone {
    /// The entry that says `p` of the end of `who` that `began` then ([`World::left`]). Of more places than go into one, and that is tens of
    /// thousands, the oldest are left out: whoever has something newer there keeps it, and nobody else hears of it.
    pub fn of(who: MemberKey, began: Frame, p: &Parted) -> Gone {
        let mut gone = Gone {
            who,
            began,
            fits: p.fits,
            statement: p.last,
            settled: p.settled,
            last: p.act,
            reckons_with: p.reckons_with.iter().map(|(m, f)| (*m, *f)).filter(|(m, _)| *m != who).collect(),
            silent: p.silent.iter().copied().collect(),
            word: p.word.clone(),
            late: None,
        };
        let bytes = |g: &Gone| {
            let mut out = Vec::new();
            g.encode(&mut out);
            out.len()
        };
        while bytes(&gone) > pe_seams::MAX_PAYLOAD - 4096 {
            let all = std::iter::once(&mut gone.word.of).chain(gone.word.older.iter_mut().map(|(.., w)| w));
            let Some(most) = all.max_by_key(|w| w.places.len()).filter(|w| !w.places.is_empty()) else { break };
            let mut frames: Vec<Frame> = most.places.iter().map(|(_, f)| *f).collect();
            frames.sort_unstable();
            let from = frames[frames.len() / 4];
            most.places.retain(|(_, f)| *f > from);
        }
        gone
    }

    /// What the rule for ends goes by.
    pub fn parted(&self) -> Parted {
        Parted {
            fits: self.fits,
            settled: self.settled,
            last: self.statement,
            act: self.last,
            reckons_with: self.reckons_with.iter().copied().collect(),
            silent: self.silent.iter().copied().collect(),
            word: self.word.clone(),
        }
    }

    /// `who 32 ‖ began u64 ‖ fits u64 ‖ statement u64 ‖ settled u64 ‖ last frame u64 ‖ its seq u64 ‖ its id 32 ‖ how many u8 ‖ those it reckons with,
    /// 32 ‖ u64 each, in order ‖ how many u8 ‖ the silent, 32 each ‖ what the author has of their places ‖ how many u16 ‖ the same of
    /// whoever was gone before, 32 ‖ the frame at which that end began u64 ‖ what the author has of theirs, in order`. Each of those is `up to where all of it is in u64 ‖ since when
    /// the author holds the domain u64 ‖ how many u32 ‖ the places it has as of later, a cell and how many frames later u32 each, in order`. At last `the frame in which it was said
    /// too late u64`, 0 if it wasn't.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        out.extend(self.who.0);
        out.extend(self.began.0.to_le_bytes());
        self.write(out);
    }

    fn write(&self, out: &mut Vec<u8>) {
        for v in [self.fits.0, self.statement, self.settled.0, self.last.0.0, self.last.1] {
            out.extend(v.to_le_bytes());
        }
        out.extend(self.last.2.0.0);
        out.push(self.reckons_with.len().min(255) as u8);
        for (m, began) in &self.reckons_with {
            out.extend(m.0);
            out.extend(began.0.to_le_bytes());
        }
        write_members(out, &self.silent);
        write_word(out, &self.word.of);
        out.extend((self.word.older.len().min(MOST_OLDER) as u16).to_le_bytes());
        for (who, began, word) in self.word.older.iter().take(MOST_OLDER) {
            out.extend(who.0);
            out.extend(began.0.to_le_bytes());
            write_word(out, word);
        }
        out.extend(self.late.unwrap_or_default().0.to_le_bytes());
    }

    pub(crate) fn decode(b: &mut &[u8]) -> Option<Gone> {
        Self::read(MemberKey(key_of(b)?), Frame(u64_of(b)?), b)
    }

    fn read(who: MemberKey, began: Frame, b: &mut &[u8]) -> Option<Gone> {
        let (fits, statement, settled) = (Frame(u64_of(b)?), u64_of(b)?, Frame(u64_of(b)?));
        let last = (Frame(u64_of(b)?), u64_of(b)?, EntryRef(Hash(key_of(b)?)));
        let n = usize::from(byte_of(b)?);
        let one = |b: &mut &[u8]| Some((MemberKey(key_of(b)?), Frame(u64_of(b)?)));
        let reckons_with = (0..n).map(|_| one(b)).collect::<Option<Vec<_>>>()?;
        if !reckons_with.is_sorted_by(|a, b| a.0 < b.0) || reckons_with.iter().any(|(m, _)| *m == who) {
            return None;
        }
        let silent = read_members(b)?;
        let of = read_word(b)?;
        let (n, rest) = b.split_first_chunk::<2>()?;
        *b = rest;
        let mut older: Vec<(MemberKey, Frame, Word)> = Vec::new();
        for _ in 0..u16::from_le_bytes(*n) {
            let (m, at) = one(b)?;
            if (m, at) == (who, began) || older.last().is_some_and(|(o, f, _)| (*o, *f) >= (m, at)) {
                return None;
            }
            older.push((m, at, read_word(b)?));
        }
        let late = Some(Frame(u64_of(b)?)).filter(|f| f.0 > 0);
        let word = Words { of, older };
        Some(Gone { who, began, fits, statement, settled, last, reckons_with, silent, word, late })
    }
}

/// Of how many ends before it the word on one says something: more than ever begin in the time that one is kept.
const MOST_OLDER: usize = u16::MAX as usize;

fn write_word(out: &mut Vec<u8>, w: &Word) {
    out.extend(w.all.0.to_le_bytes());
    out.extend(w.from.0.to_le_bytes());
    out.extend((w.places.len() as u32).to_le_bytes());
    for (c, f) in &w.places {
        write_cell(out, c);
        out.extend(u32::try_from(f.0 - w.all.0).unwrap_or(u32::MAX).to_le_bytes());
    }
}

fn read_word(b: &mut &[u8]) -> Option<Word> {
    let four = |b: &mut &[u8]| {
        let (v, rest) = b.split_first_chunk::<4>()?;
        *b = rest;
        Some(u32::from_le_bytes(*v))
    };
    let (all, from) = (Frame(u64_of(b)?), Frame(u64_of(b)?));
    let mut places: Vec<(CellKey, Frame)> = Vec::new();
    for _ in 0..four(b)? {
        let cell = read_cell(b)?;
        let later = u64::from(four(b)?);
        if later == 0 || places.last().is_some_and(|(c, _)| *c >= cell) {
            return None;
        }
        places.push((cell, Frame(all.0.checked_add(later)?)));
    }
    Some(Word { all, places, from })
}

/// A copy of a cell, by its hash, as it was at a step of the domain ([`World::steps`]): it may be from a session before this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Copied {
    pub hash: Hash,
    pub step: u64,
}

/// `how many u8 ‖ their keys`, in order.
pub(crate) fn read_members(b: &mut &[u8]) -> Option<Vec<MemberKey>> {
    let n = usize::from(byte_of(b)?);
    let all = (0..n).map(|_| key_of(b).map(MemberKey)).collect::<Option<Vec<_>>>()?;
    all.is_sorted_by(|a, b| a < b).then_some(all)
}

pub(crate) fn write_members(out: &mut Vec<u8>, all: &[MemberKey]) {
    out.push(all.len().min(255) as u8);
    all.iter().for_each(|m| out.extend(m.0));
}

/// What an entry about cells without their real state says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Started {
    /// The author comes into these, and nobody in the session has them: from this frame on they begin so.
    From(Vec<Start>),
    /// The author has the real state of this cell, or a newer copy than it began from ([`Real`]). `shared` and `bytes` as there.
    Here { cell: CellKey, copy: Copied, shared: Frame, bytes: Hash },
}

/// Cells that begin without their real state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// All cells of one level in a box, `size` of them along each axis from `lowest` on, empty.
    Empty { lowest: CellKey, size: [u32; 3] },
    /// One, as it was in the newest copy that anybody in the session has.
    Copy { cell: CellKey, copy: Copied },
}

/// The most of them one entry names, and the most cells along a side of a box.
pub const MOST_STARTS: usize = 64;
pub const WIDEST: u32 = 2 * Reach::MOST + 1;

impl Start {
    /// `0 ‖ the lowest cell ‖ its size, three varints`, or `1 ‖ the cell ‖ its hash 32 ‖ its step u64`.
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Start::Empty { lowest, size } => {
                out.push(0);
                write_cell(out, lowest);
                size.iter().for_each(|n| write_varint(out, (*n).into()));
            }
            Start::Copy { cell, copy } => {
                out.push(1);
                write_cell(out, cell);
                write_copy(out, copy);
            }
        }
    }

    fn decode(b: &mut &[u8]) -> Option<Start> {
        Some(match byte_of(b)? {
            0 => {
                let lowest = read_cell(b)?;
                let mut side = || u32::try_from(read_varint(b)?).ok();
                let size = [side()?, side()?, side()?];
                let last = CellKey { c: std::array::from_fn(|a| lowest.c[a] + i128::from(size[a]) - 1), ..lowest };
                if size.iter().any(|n| !(1..=WIDEST).contains(n)) || !is_cube(&last) {
                    return None;
                }
                Start::Empty { lowest, size }
            }
            1 => Start::Copy { cell: read_cell(b)?, copy: read_copy(b)? },
            _ => return None,
        })
    }

    fn holds(&self, cell: &CellKey) -> bool {
        match self {
            Start::Empty { lowest, size } => {
                lowest.level == cell.level
                    && (0..3).all(|a| (0..i128::from(size[a])).contains(&(cell.c[a].wrapping_sub(lowest.c[a]))))
            }
            Start::Copy { cell: c, .. } => c == cell,
        }
    }

    /// The lowest and the highest cell of it.
    fn corners(&self) -> (CellKey, CellKey) {
        match self {
            Start::Empty { lowest, size } => {
                (*lowest, CellKey { c: std::array::from_fn(|a| lowest.c[a] + i128::from(size[a]) - 1), ..*lowest })
            }
            Start::Copy { cell, .. } => (*cell, *cell),
        }
    }

    /// Whether any cell of it is `cube` or lies in it.
    fn meets(&self, cube: &CellKey) -> bool {
        let (low, high) = self.corners();
        let up = cube.level - low.level;
        let shift = |v: i128| v >> up.clamp(0, 127);
        up >= 0 && (0..3).all(|i| shift(low.c[i]) <= cube.c[i] && cube.c[i] <= shift(high.c[i]))
    }

    /// Whether both are boxes, and share a cell.
    fn overlaps(&self, other: &Start) -> bool {
        let ((a, b), (c, d)) = (self.corners(), other.corners());
        matches!((self, other), (Start::Empty { .. }, Start::Empty { .. }))
            && a.level == c.level
            && (0..3).all(|i| a.c[i] <= d.c[i] && c.c[i] <= b.c[i])
    }

    /// No copy is of a step that is still to come: nobody could have a newer one.
    fn is_older_than(&self, step: u64) -> bool {
        match self {
            Start::Empty { .. } => true,
            Start::Copy { copy, .. } => copy.step < step,
        }
    }

    /// Whether all of it is at most one cell from what somebody has, whoever says it: a machine brings places from its file for
    /// others as well, and what lies elsewhere nobody comes into.
    fn is_near(&self, all: &Presences) -> bool {
        let ((lo, hi), level) = (self.corners(), self.corners().0.level);
        let within = |a: [i128; 3], b: [i128; 3]| (0..3).all(|i| a[i] - 1 <= lo.c[i] && hi.c[i] <= b[i] + 1);
        all.ranges().any(|(m, r)| {
            r.is_everywhere()
                || r.span(level).is_some_and(|(a, b)| within(a, b))
                || all.links(m).any(|(c, _)| c.level == level && within(c.c, c.c))
        })
    }

    fn cells(&self) -> Vec<CellKey> {
        let (lowest, size) = match self {
            Start::Empty { lowest, size } => (*lowest, size.map(i128::from)),
            Start::Copy { cell, .. } => (*cell, [1; 3]),
        };
        let one = |i: i128| [i % size[0], i / size[0] % size[1], i / size[0] / size[1]];
        let at = |d: [i128; 3]| CellKey { c: std::array::from_fn(|a| lowest.c[a] + d[a]), ..lowest };
        (0..size.iter().product()).map(|i| at(one(i))).collect()
    }

    /// The same without `cell`, which it holds: a box falls into up to six.
    fn without(&self, cell: &CellKey) -> Vec<Start> {
        let Start::Empty { lowest, size } = self else { return Vec::new() };
        let mut out = Vec::new();
        // Along each axis what lies before the cell and what lies after it; the next axis goes on with the slice between.
        let (mut from, mut wide) = (*lowest, *size);
        for a in 0..3 {
            let at = (cell.c[a] - from.c[a]) as u32;
            let mut part = |shift: u32, n: u32| {
                if n > 0 {
                    let (mut lowest, mut size) = (from, wide);
                    lowest.c[a] += i128::from(shift);
                    size[a] = n;
                    out.push(Start::Empty { lowest, size });
                }
            };
            part(0, at);
            part(at + 1, wide[a] - at - 1);
            (from.c[a], wide[a]) = (cell.c[a], 1);
        }
        out
    }
}

fn write_copy(out: &mut Vec<u8>, c: &Copied) {
    out.extend(c.hash.0);
    out.extend(c.step.to_le_bytes());
}

fn read_copy(b: &mut &[u8]) -> Option<Copied> {
    Some(Copied { hash: Hash(key_of(b)?), step: u64_of(b)? })
}

impl Started {
    /// `0 ‖ how many u8 ‖ them`, or `1 ‖ the cell ‖ its hash 32 ‖ its step u64 ‖ up to where it is shared u64 ‖ the hash
    /// of its bytes 32`.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Started::From(all) => {
                out.extend([0, all.len().min(255) as u8]);
                all.iter().for_each(|s| s.encode(out));
            }
            Started::Here { cell, copy, shared, bytes } => {
                out.push(1);
                write_cell(out, cell);
                write_copy(out, copy);
                out.extend(shared.0.to_le_bytes());
                out.extend(bytes.0);
            }
        }
    }

    pub(crate) fn decode(b: &mut &[u8]) -> Option<Started> {
        Some(match byte_of(b)? {
            0 => {
                let n = usize::from(byte_of(b)?);
                if !(1..=MOST_STARTS).contains(&n) {
                    return None;
                }
                Started::From((0..n).map(|_| Start::decode(b)).collect::<Option<_>>()?)
            }
            1 => {
                let (cell, copy, shared) = (read_cell(b)?, read_copy(b)?, Frame(u64_of(b)?));
                Started::Here { cell, copy, shared, bytes: Hash(key_of(b)?) }
            }
            _ => return None,
        })
    }
}

/// A place wakes, or begins, at the first frame from its first presence on that is a multiple of this. A rule of the world: a
/// machine goes on from a state it kept, and all have to go on from the same frame.
pub const WAKES_EVERY: u64 = 4;

/// How a cell began that had no real state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Began {
    /// The first frame of it ([`WAKES_EVERY`]): before that, time stood still there, and what was done there counts at it.
    pub from: Frame,
    /// What it began from: the newest copy anybody named; `None` if it was empty.
    pub copy: Option<Copied>,
}

/// The newest state anybody has of a cell that was used without it. Both have to become one history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Real {
    pub copy: Copied,
    /// The first frame of the cell without it.
    pub from: Frame,
    /// What the cell rested on when this was said: the copy it began from, or one that had gone in since; `None` if it was empty.
    /// Nobody's older copy counts, an admin's neither: what was done between the two would be lost.
    pub began: Option<Copied>,
    /// Up to this frame of the session the copy has what was done in the cell: whoever had put the real state in and left has a newer one,
    /// with that in it. 0 if it has nothing of the session. Its step doesn't say so: they may have played on in it by themselves.
    pub shared: Frame,
    /// The hash of the bytes in which it is handed on, unchanged by whoever has it. The copy's own hash doesn't cover what the physics remembers of
    /// contacts, nor what comes along from other cells, and everybody has to work with the same.
    pub bytes: Hash,
    /// When it was said that somebody has it.
    pub here: Frame,
    /// Who said so.
    pub by: MemberKey,
    /// They were an admin. Anybody else's word needs one's yes, for it takes the place of what was done here.
    pub by_admin: bool,
    /// What admins said of it.
    pub said: Agreed,
}

/// Up to so long a cell may have been used without its real state for the two to become one by themselves; beyond, an admin
/// has to say yes ([`crate::agreed::Whose::Places`]).
pub const BY_ITSELF_S: u64 = 60;

impl Real {
    /// From when on what was done in the cell goes on top of the copy. What the copy has already isn't done twice.
    pub fn since(&self) -> Frame {
        self.from.max(self.shared)
    }

    /// It goes by the first use alone, whatever the copy has of it.
    pub fn needs_a_yes(&self, hz: u32) -> bool {
        !self.by_admin || self.here.0.saturating_sub(self.from.0) > BY_ITSELF_S * u64::from(hz)
    }

    /// From which frame on it is decided what becomes of the two, and what: the real state goes in as of it. `None`: an admin is asked,
    /// and until then the cell goes on as it is.
    pub fn decided(&self, hz: u32) -> Option<(Frame, Answer)> {
        let by_itself = (!self.needs_a_yes(hz)).then_some((self.here, Answer::Join));
        match (self.said.keep, self.said.join) {
            (Some(keep), _) => Some((keep.at, keep.answer)),
            (None, Some(yes)) => by_itself.or(Some((yes.at, Answer::Join))),
            (None, None) => by_itself,
        }
    }
}

impl Real {
    /// What the cell rests on now: this copy once it has gone in, by itself or with a yes, else what it rested on before.
    fn rests_on(&self, hz: u32) -> Option<Copied> {
        match self.decided(hz) {
            Some((_, Answer::Join | Answer::KeepTheirs)) => Some(self.copy),
            Some((_, Answer::KeepOurs)) | None => self.began,
        }
    }
}

impl World {
    /// What `cell` rests on: the copy it began from, or one that has gone in since; the newer one if it began once more. `None` if
    /// it was empty.
    fn rests_on(&self, cell: &CellKey) -> Option<Copied> {
        let began = self.began(cell).and_then(|b| b.copy);
        let real = self.present.real.get(cell).and_then(|r| r.rests_on(self.rate.hz()));
        began.into_iter().chain(real).reduce(|a, b| if is_better(&b, &a) { b } else { a })
    }

    /// Whether this copy counts as the real state of the cell ([`Counts`]): the same rule for the entry that says so and for the game that has
    /// the copy. The newest goes first, whoever has it: an admin's needs no yes, and that is all.
    pub fn counts_as_real(&self, cell: &CellKey, copy: &Copied, by_admin: bool) -> Counts {
        let (began, real) = (self.began(cell), self.present.real.get(cell));
        if began.is_none() && real.is_none() {
            return Counts::Never;
        }
        // Only an admin's word is enough for it that nothing has to be joined.
        if began.is_some_and(|b| b.copy == Some(*copy)) {
            return if by_admin { Counts::Now } else { Counts::Never };
        }
        if self.rests_on(cell).is_some_and(|c| !is_better(copy, &c)) {
            return Counts::Never;
        }
        let Some(r) = real else { return Counts::Now };
        // One that was declined is in nobody's way: else a false copy would keep the real one out for good.
        let declined = r.decided(self.rate.hz()).is_some_and(|(_, a)| a == Answer::KeepOurs);
        match () {
            () if declined && r.copy == *copy => Counts::Never,
            () if declined || is_better(copy, &r.copy) => Counts::Now,
            () => Counts::Later,
        }
    }
}

/// Whether somebody's copy of a cell counts as its real state ([`World::counts_as_real`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Counts {
    Now,
    /// Another one waits for a yes, and if that is declined, this one counts.
    Later,
    /// The cell has all that is in it, or it was declined.
    Never,
}

/// Of two copies of one cell the newer one counts, and of two from the same step the one with the lower hash.
fn is_better(a: &Copied, than: &Copied) -> bool {
    (a.step, than.hash.0) > (than.step, a.hash.0)
}

/// When a row was signed: its frame, the entry's place among those of the frame that have rows here, and the row's in the entry. Not
/// among all inputs of the frame: nobody has all of those. What becomes of a box from which cells were taken out gets places of its
/// own.
type When = (Frame, u32, u32);

/// How long its key is; a cell's is longer.
const STARTED_KEY: usize = 16;

/// The most rows that stay of what one member said to have begun. Of more, their oldest go: by then such a place has long been given
/// from one to the next as it is.
const MOST_ROWS: usize = 512;

/// Whose end, and the frame at which it began.
type Which = (MemberKey, Frame);

/// All of it, a part of the world's state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Present {
    /// Everybody's ranges.
    pub(crate) at: Presences,
    /// By whose end, and who says so.
    gone: Arc<GoneRows>,
    /// Every end that began. Of one player's, the end before the newest is always known.
    left: Arc<LeftRows>,
    /// Each with who said so.
    started: Arc<BTreeMap<When, (MemberKey, Start)>>,
    /// The cells whose real state turned up after that.
    real: Arc<BTreeMap<CellKey, Real>>,
    /// Who says that nothing settles, and from where all began anew.
    pub(crate) standing: crate::stands::Standing,
    /// What [`Self::ends`] was last.
    ends: Memo,
}

/// The ends worked out last, with the rows they follow from: they are asked for several times a tick, and seldom change. The rows are
/// held here, so whoever changes one makes a new map of them.
#[derive(Default)]
struct Memo(Mutex<Option<WorkedOut>>);

type WorkedOut = (Arc<LeftRows>, Arc<GoneRows>, Ends);

type LeftRows = BTreeMap<Which, Left>;
type GoneRows = BTreeMap<(Which, MemberKey), Gone>;

impl Memo {
    fn get(&self, left: &Arc<LeftRows>, gone: &Arc<GoneRows>, work_out: impl FnOnce() -> Ends) -> Ends {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((l, g, ends)) = &*last
            && Arc::ptr_eq(l, left)
            && Arc::ptr_eq(g, gone)
        {
            return ends.clone();
        }
        let ends = work_out();
        *last = Some((left.clone(), gone.clone(), ends.clone()));
        ends
    }
}

impl Clone for Memo {
    fn clone(&self) -> Memo {
        Memo(Mutex::new(self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()))
    }
}

/// It is no part of the state.
impl PartialEq for Memo {
    fn eq(&self, _: &Memo) -> bool {
        true
    }
}

impl std::fmt::Debug for Memo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("..")
    }
}

fn all_of(who: &MemberKey) -> std::ops::RangeInclusive<Which> {
    (*who, Frame(0))..=(*who, Frame(u64::MAX))
}

fn all_on(which: Which) -> std::ops::RangeInclusive<(Which, MemberKey)> {
    (which, MemberKey([0; 32]))..=(which, MemberKey([0xff; 32]))
}

impl Present {
    /// Their newest end.
    fn newest(&self, who: &MemberKey) -> Option<(Which, &Left)> {
        self.left.range(all_of(who)).next_back().map(|(w, l)| (*w, l))
    }

    fn remove_end(&mut self, which: Which) {
        Arc::make_mut(&mut self.left).remove(&which);
        Arc::make_mut(&mut self.gone).retain(|(w, _), _| *w != which);
    }

    /// `who`, who was there since they `came`, is taken out at `frame`, with `others` left.
    pub(crate) fn leave(&mut self, who: MemberKey, came: Frame, frame: Frame, hz: u32, others: Vec<MemberKey>) {
        let there = self.at.known(&who);
        // Where time runs everywhere nobody says where they are, and no end is kept. By the setting, and not by whether somebody is somewhere just now: the only one who was may have gone while others still load.
        let in_parts = self.at.reach() != Reach::Everything;
        self.at.leave(&who);
        self.standing.drop_word_of(&who);
        if self.left.values().any(|l| l.others.contains(&who)) {
            Arc::make_mut(&mut self.left).values_mut().for_each(|l| l.others.retain(|m| *m != who));
            // Nobody waits for one who is alone: whoever let go of their part and has nobody left who could say how far it fits has it
            // still.
            let let_go = |l: &Left| l.until.is_some() && l.on.is_none() && l.others.is_empty();
            let unsaid = |w: &Which| self.gone.range(all_on(*w)).next().is_none();
            let of: Vec<Which> = self.left.iter().filter(|(w, l)| let_go(l) && unsaid(w)).map(|(w, _)| *w).collect();
            of.into_iter().for_each(|w| self.remove_end(w));
            self.write_known(frame, hz);
        }
        self.forget_old(frame, hz);
        if !there {
            // They were gone while the world still loaded for them, say. Without an end the others would wait for a statement of theirs (batch 1335). If they were here before and hadn't got to go on again,
            // that end still holds, and another one beside it would never be over.
            if in_parts && self.newest(&who).is_none_or(|(_, l)| l.on.is_some()) {
                let known = Some(frame);
                let nowhere = Left { at: frame, came, until: None, on: None, known, others: Vec::new(), by: None };
                Arc::make_mut(&mut self.left).insert((who, frame), nowhere);
            }
            return;
        }
        // Whoever let go of their part and never went on had an end already, if everybody has spoken; else this is it.
        if let Some((which, Left { until: Some(_), on: None, known, .. })) = self.newest(&who) {
            if known.is_some() {
                return;
            }
            self.remove_end(which);
        }
        Arc::make_mut(&mut self.left)
            .insert((who, frame), Left { at: frame, came, until: None, on: None, known: None, others, by: None });
    }

    /// `entry` is what took `who` out at `frame`.
    pub(crate) fn taken_out_by(&mut self, who: MemberKey, frame: Frame, entry: EntryRef) {
        if self.left.get(&(who, frame)).is_some_and(|l| l.until.is_none()) {
            Arc::make_mut(&mut self.left).entry((who, frame)).and_modify(|l| l.by = Some(entry));
        }
    }

    /// `entry` is `who`'s word of `frame` that they give up.
    pub(crate) fn let_go_by(&mut self, who: MemberKey, frame: Frame, entry: EntryRef) {
        if self.left.get(&(who, frame)).is_some_and(|l| l.until.is_some()) {
            Arc::make_mut(&mut self.left).entry((who, frame)).and_modify(|l| l.by = Some(entry));
        }
    }

    /// `who`'s game hung as all began anew at `at`: their part ends there, by the word of `by`, and once it answers they go on with that of the others.
    pub(crate) fn ends_at(
        &mut self,
        who: MemberKey,
        came: Frame,
        at: Frame,
        by: MemberKey,
        last: crate::stands::LastAct,
    ) {
        // They had let go of it already.
        if self.newest(&who).is_some_and(|(_, l)| l.until.is_some() && l.on.is_none()) {
            return;
        }
        let which = (who, at);
        let gone = Gone {
            who,
            began: at,
            fits: at,
            statement: u64::MAX,
            settled: at,
            last,
            reckons_with: Vec::new(),
            silent: Vec::new(),
            word: Words::default(),
            late: None,
        };
        Arc::make_mut(&mut self.left).insert(
            which,
            Left { at, came, until: Some(u64::MAX), on: None, known: Some(at), others: Vec::new(), by: None },
        );
        Arc::make_mut(&mut self.gone).insert((which, by), gone);
    }

    /// What was said of this end that counts, once that is enough for it to be known. That is what names the last statement that
    /// anybody has who has to speak of it, and of somebody who was taken out the last entry as well: whoever names an older one still
    /// lacks what is on its way, and says it anew. Whoever named their last statement themselves acts on, so no entry is their last.
    ///
    /// Everybody who has to must have said that, but for whoever is silent: of whom everybody else who spoke hears nothing, whichever
    /// statement they name. No single one decides that, as long as another still hears them. And what somebody names who is silent
    /// holds nobody up: they alone have it. By whom it was said, and whether that is all who have to.
    ///
    /// `late`: they have had the time to name the same ([`ALIKE_WITHIN`]). Then what each of those who are still there and aren't silent said counts, whatever they name. The end is where the lowest of
    /// them fits, for beyond it somebody has something of theirs that others can't get. Nor is it waited any longer then for whoever has let go of their own part and hasn't gone on yet: they may have no
    /// world any more to compare theirs with, and as long as an end isn't known nobody gives them another one (case 45: neither ever came). `last`: it isn't waited for anybody any longer
    /// ([`ANYBODY_WITHIN`]), as long as one of them has spoken.
    fn said_of(&self, which: Which, late: bool, last: bool) -> Option<(Vec<MemberKey>, bool)> {
        let left = self.left.get(&which)?;
        let all: Vec<(&MemberKey, &Gone)> = self.gone.range(all_on(which)).map(|((_, by), g)| (by, g)).collect();
        let known = |g: &Gone| (g.statement, left.until.is_none().then_some(g.last));
        // What somebody said who has gone since holds nothing up. If none of those who have to speak has, it is the last word.
        let mut spoke = all.clone();
        spoke.retain(|(by, _)| left.others.contains(by));
        if spoke.is_empty() {
            spoke = all.clone();
        }
        let silent = |m: &MemberKey| {
            let mut rest = spoke.iter().filter(|(by, _)| *by != m).peekable();
            rest.peek().is_some() && rest.all(|(_, g)| g.silent.contains(m))
        };
        let heard = spoke.iter().filter(|(by, _)| !silent(by)).map(|(_, g)| known(g)).max();
        // Where nobody hears anybody, none of them is the one that is silent.
        let newest = heard.or_else(|| spoke.iter().map(|(_, g)| known(g)).max())?;
        let counts =
            |(by, g): &&(&MemberKey, &Gone)| known(g) == newest || late && left.others.contains(by) && !silent(by);
        let said: Vec<MemberKey> = all.iter().filter(counts).map(|(by, _)| **by).collect();
        let let_go = |m: &MemberKey| self.newest(m).is_some_and(|(_, l)| l.until.is_some() && l.on.is_none());
        let done = left.others.iter().all(|m| said.contains(m) || silent(m) || late && let_go(m) || last);
        let all = left.others.iter().all(|m| said.contains(m));
        done.then_some((said, all))
    }

    /// After somebody has spoken, or has gone who had to, and at each frame's end: what is known by then is written down, and whatever
    /// was said and doesn't count goes.
    ///
    /// Nobody compares anything from before the frame from which all began anew, so no end is lower than the one before that. Until it has come nobody can say so, and it waits.
    pub(crate) fn write_known(&mut self, frame: Frame, hz: u32) {
        let anew = self.standing.newest().map(|a| a.from);
        if anew.is_some_and(|f| frame < f) {
            return;
        }
        let begins = Frame(anew.map_or(0, |f| f.0.saturating_sub(1)));
        let open: Vec<Which> = self.left.iter().filter(|(_, l)| l.known.is_none()).map(|(w, _)| *w).collect();
        for which in open {
            let after = |s: u64| frame.0 >= which.1.0 + s * u64::from(hz);
            let (late, last) = (after(ALIKE_WITHIN), after(ANYBODY_WITHIN));
            let said = self.said_of(which, false, false).or_else(|| self.said_of(which, true, last).filter(|_| late));
            let Some((said, all)) = said else { continue };
            if !all && frame.0 < which.1.0 + WAITED * u64::from(hz) {
                continue;
            }
            let settled = self.gone.range(all_on(which)).map(|(_, g)| g.settled).max();
            let l = Arc::make_mut(&mut self.left).get_mut(&which).expect("it is one of them");
            // If nothing has settled since long before they came, all that was stepped before that stays as it is: they had no part in it.
            l.known = settled.map(|f| f.max(Frame(l.came.0.saturating_sub(1))).max(begins));
            Arc::make_mut(&mut self.gone).retain(|(w, by), _| *w != which || said.contains(by));
        }
    }

    /// What each of those who are still there has of the places of this one, and with which end that was said last. What somebody said who is gone by now themselves counts until
    /// their own end is known: with that, all others say anew what they have.
    fn words_of(&self, which: Which) -> (Vec<(MemberKey, Word)>, Frame) {
        let is_out = |l: &Left| l.until.is_none() && l.known.is_some();
        let stays = |by: &MemberKey, said: Frame| {
            !self.left.range((*by, said)..=(*by, Frame(u64::MAX))).any(|(_, l)| is_out(l))
        };
        let mut words: Vec<(MemberKey, Word)> = Vec::new();
        let mut at = which.1;
        for ((_, by), g) in self.gone.range(all_on(which)) {
            let said = g.late.unwrap_or(which.1);
            at = at.max(said);
            if stays(by, said) {
                words.push((*by, g.word.of.clone()));
            }
        }
        for (((who, began), by), g) in self.gone.iter() {
            let since = g.word.older.iter().filter(|(m, f, _)| (*m, *f) == which && *began > which.1);
            for (.., word) in since.filter(|_| self.left.get(&(*who, *began)).is_some_and(is_out)) {
                at = at.max(*began);
                if stays(by, *began) {
                    words.push((*by, word.clone()));
                }
            }
        }
        (words, at)
    }

    /// The ends that are known, and from when on one isn't.
    fn ends(&self, hz: u32) -> Ends {
        let settling = |ends: Ends| ends.with_anew(self.standing.from().collect(), self.standing.holds(hz).collect());
        if self.left.is_empty() {
            return settling(Ends::default());
        }
        settling(self.ends.get(&self.left, &self.gone, || {
            let of = |(which, l): (&Which, &Left)| {
                let in_time = self.gone.range(all_on(*which)).filter(|(_, g)| g.late.is_none());
                let said = in_time.map(|(_, g)| g.parted()).collect();
                let settled = l.known.unwrap_or_default();
                let (words, words_at) = self.words_of(*which);
                let gone = l.until.is_none();
                let by = l.by;
                Ending { who: which.0, begun: which.1, again: l.on, said, words, words_at, gone, settled, by }
            };
            // Of somebody who was taken out, back or not, and of whom somebody has to speak.
            let open = |(_, l): &(&Which, &Left)| l.known.is_none() && l.until.is_none() && !l.others.is_empty();
            let open = self.left.iter().filter(open).map(|(_, l)| l.at).min();
            Ends::of_all(self.left.iter().filter(|(_, l)| l.known.is_some()).map(of)).with_open(open)
        }))
    }

    /// Of what these said to have begun, the oldest goes past [`MOST_ROWS`].
    fn trim_started(&mut self, of: &BTreeSet<MemberKey>) {
        for by in of {
            let all: Vec<When> = self.started.iter().filter(|(_, (m, _))| m == by).map(|(w, _)| *w).collect();
            let old = &all[..all.len().saturating_sub(MOST_ROWS)];
            if !old.is_empty() {
                let rows = Arc::make_mut(&mut self.started);
                for w in old {
                    rows.remove(w);
                }
            }
        }
    }

    /// Room for one more row of `by`'s, for `cell`: of [`MOST_ROWS`] the oldest that is decided goes. One that still waits never does,
    /// for nothing else says that somebody has the real state of that cell. Whether there is room.
    fn room_for_real(&mut self, by: MemberKey, cell: &CellKey, hz: u32) -> bool {
        let theirs = || self.real.iter().filter(|(c, r)| r.by == by && *c != cell);
        if theirs().count() < MOST_ROWS {
            return true;
        }
        let old = theirs().filter(|(_, r)| r.decided(hz).is_some()).map(|(c, r)| (r.here, *c)).min();
        old.is_some_and(|(_, c)| Arc::make_mut(&mut self.real).remove(&c).is_some())
    }

    /// An admin said this of the real states of these cells.
    pub(crate) fn say(&mut self, cells: &[CellKey], said: Said) {
        if !cells.is_empty() {
            let rows = Arc::make_mut(&mut self.real);
            for c in cells {
                if let Some(r) = rows.get_mut(c) {
                    r.said.say(said);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_real(&mut self, rows: impl IntoIterator<Item = (CellKey, Real)>) {
        Arc::make_mut(&mut self.real).extend(rows);
    }

    /// Lets go of the ends that are over since long before `frame`, as far as no other's rests on theirs. An end is over once it
    /// is known, and whoever it is of has gone on or isn't there any more.
    fn forget_old(&mut self, frame: Frame, hz: u32) {
        let before = frame.0.saturating_sub(KEPT * u64::from(hz));
        let done = |(which, l): &(&Which, &Left)| {
            l.at.max(l.on.unwrap_or_default()).0 < before
                && (l.on.is_some() || !self.at.known(&which.0))
                && (l.others.is_empty() || l.known.is_some())
        };
        let mut old: BTreeSet<Which> = self.left.iter().filter(done).map(|(which, _)| *which).collect();
        loop {
            let rests = |(who, began): &Which| {
                self.gone.iter().any(|((of, _), g)| {
                    let reckons = of.0 == *who || g.reckons_with.iter().any(|(m, newest)| m == who && newest >= began);
                    // What counts of an older one that stays was said with this one.
                    let stays = |(m, f, _): &(MemberKey, Frame, Word)| {
                        !old.contains(&(*m, *f)) && self.left.contains_key(&(*m, *f))
                    };
                    let says_more = *of == (*who, *began) && g.word.older.iter().any(stays);
                    g.late.is_none() && !old.contains(of) && !reckons || says_more
                })
            };
            let Some(which) = old.iter().copied().find(rests) else { break };
            old.remove(&which);
        }
        if !old.is_empty() {
            Arc::make_mut(&mut self.left).retain(|which, _| !old.contains(which));
            Arc::make_mut(&mut self.gone).retain(|(which, _), _| !old.contains(which));
        }
    }

    /// The presence table's rows (6.6): the setting and everybody's ranges ([`Presences::entries`]); under the key of whose end it
    /// is and the frame at which it began, big-endian, `flags u8`, 1 with the last statement's number, 2 if they went on, 4 once it
    /// is known, 8 with the frame at which they had come, unless that is 0, and 16 with the entry that took them out, `that number u64`, `the frame from which on u64`, `what was settled u64`, `when they came u64` and `that entry 32` if so, and `how many u8 ‖ the others, 32 each`; and under the same with the
    /// key of who says so, what they say.
    pub(crate) fn entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let key = |(who, began): &Which| [&who.0[..], &began.0.to_be_bytes()].concat();
        let gone = |((which, by), g): (&(Which, MemberKey), &Gone)| {
            let mut v = Vec::new();
            g.write(&mut v);
            ([key(which), by.0.to_vec()].concat(), v)
        };
        let left = |(which, l): (&Which, &Left)| {
            let came = Some(l.came).filter(|f| *f > Frame(0));
            let flags = [l.until.is_some(), l.on.is_some(), l.known.is_some(), came.is_some(), l.by.is_some()];
            let mut v = vec![(0..5).map(|i| u8::from(flags[i]) << i).sum()];
            v.extend(
                l.until
                    .into_iter()
                    .chain([l.on, l.known, came].into_iter().flatten().map(|f| f.0))
                    .flat_map(u64::to_le_bytes),
            );
            v.extend(l.by.iter().flat_map(|by| by.0.0));
            write_members(&mut v, &l.others);
            (key(which), v)
        };
        let ends = self.left.iter().map(left).chain(self.gone.iter().map(gone));
        self.at.entries().into_iter().chain(ends).chain(self.standing.entries()).collect()
    }

    /// Takes the table from its rows; `None` for any that [`Self::entries`] wouldn't write.
    pub(crate) fn set_entries(&mut self, rows: &[(&[u8], &[u8])]) -> Option<()> {
        let which = |k: &mut &[u8]| {
            let who = MemberKey(key_of(k)?);
            let (began, rest) = k.split_first_chunk::<8>()?;
            *k = rest;
            Some((who, Frame(u64::from_be_bytes(*began))))
        };
        let (of_settling, rows): (Vec<_>, Vec<_>) =
            rows.iter().copied().partition(|(k, _)| crate::stands::Standing::is_row(k));
        let (of_two, rest): (Vec<_>, Vec<_>) = rows.into_iter().partition(|(k, _)| k.len() == 72);
        let (of_left, ranges): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(k, _)| k.len() == 40);
        let mut left = BTreeMap::new();
        for (mut k, mut v) in of_left {
            let which = which(&mut k)?;
            let flags = byte_of(&mut v).filter(|f| *f < 32)?;
            let until = if flags & 1 != 0 { Some(u64_of(&mut v)?) } else { None };
            let on = if flags & 2 != 0 { Some(Frame(u64_of(&mut v)?)) } else { None };
            let known = if flags & 4 != 0 { Some(Frame(u64_of(&mut v)?)) } else { None };
            // Only what is written, or two rows would say the same.
            let came = if flags & 8 != 0 { Some(u64_of(&mut v)?).filter(|f| *f > 0).map(Frame)? } else { Frame(0) };
            let by = if flags & 16 != 0 { Some(key_of(&mut v)?) } else { None };
            let by = by.map(|h| EntryRef(Hash(h)));
            let others = read_members(&mut v).filter(|all| v.is_empty() && !all.contains(&which.0))?;
            if left.insert(which, Left { at: which.1, came, until, on, known, others, by }).is_some() {
                return None;
            }
        }
        let mut gone = BTreeMap::new();
        for (mut k, mut v) in of_two {
            let which = which(&mut k)?;
            let by = MemberKey(key_of(&mut k)?);
            let g = Gone::read(which.0, which.1, &mut v).filter(|_| v.is_empty() && left.contains_key(&which))?;
            if gone.insert((which, by), g).is_some() {
                return None;
            }
        }
        let standing = crate::stands::Standing::from_entries(&of_settling)?;
        self.at = Presences::from_entries(&ranges)?;
        self.standing = standing;
        (self.gone, self.left) = (Arc::new(gone), Arc::new(left));
        Some(())
    }

    pub(crate) fn clear(&mut self) {
        (self.at, self.gone, self.left) = (Presences::default(), Arc::default(), Arc::default());
        self.standing = Default::default();
    }

    /// The rows of the table of cells without their real state: `frame u64 ‖ entry u32 ‖ place u32`, big-endian; who said so, 32, and
    /// what began. And under the cell whose real state turned up: its hash 32, its step, from when on it was used without, up to where
    /// the copy has that, and when it was said, u64 each; who said it, 32, 1 if an admin did, 1 and the copy the cell rested
    /// on or 0, and what admins said of it ([`Agreed`]).
    pub(crate) fn started_entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let row = |((f, i, k), (by, s)): (&When, &(MemberKey, Start))| {
            let mut v = by.0.to_vec();
            s.encode(&mut v);
            ([&f.0.to_be_bytes()[..], &i.to_be_bytes(), &k.to_be_bytes()].concat(), v)
        };
        let real = |(cell, r): (&CellKey, &Real)| {
            let (mut k, mut v) = (Vec::new(), Vec::new());
            write_cell(&mut k, cell);
            write_copy(&mut v, &r.copy);
            v.extend([r.from, r.shared, r.here].iter().flat_map(|f| f.0.to_le_bytes()));
            v.extend(r.bytes.0);
            v.extend(r.by.0);
            v.push(u8::from(r.by_admin));
            v.push(u8::from(r.began.is_some()));
            r.began.iter().for_each(|c| write_copy(&mut v, c));
            r.said.write(&mut v);
            (k, v)
        };
        let mut all: Vec<_> = self.started.iter().map(row).chain(self.real.iter().map(real)).collect();
        all.sort();
        all
    }

    pub(crate) fn set_started(&mut self, rows: &[(&[u8], &[u8])]) -> Option<()> {
        let (mut all, mut real) = (BTreeMap::new(), BTreeMap::new());
        for &(mut k, mut v) in rows {
            if k.len() != STARTED_KEY {
                let cell = read_cell(&mut k).filter(|_| k.is_empty())?;
                let copy = read_copy(&mut v)?;
                let [from, shared, here] = [u64_of(&mut v)?, u64_of(&mut v)?, u64_of(&mut v)?].map(Frame);
                let bytes = Hash(key_of(&mut v)?);
                let by = MemberKey(key_of(&mut v)?);
                let by_admin = byte_of(&mut v).filter(|b| *b < 2)? == 1;
                let began = match byte_of(&mut v)? {
                    0 => None,
                    1 => Some(read_copy(&mut v)?),
                    _ => return None,
                };
                let said = Agreed::read(&mut v).filter(|_| v.is_empty())?;
                if real.insert(cell, Real { copy, from, began, shared, bytes, here, by, by_admin, said }).is_some() {
                    return None;
                }
                continue;
            }
            let (f, k) = k.split_first_chunk::<8>()?;
            let (i, k) = k.split_first_chunk::<4>()?;
            let k = u32::from_be_bytes(k.try_into().ok()?);
            let by = MemberKey(key_of(&mut v)?);
            let start = Start::decode(&mut v).filter(|_| v.is_empty())?;
            if all.insert((Frame(u64::from_be_bytes(*f)), u32::from_be_bytes(*i), k), (by, start)).is_some() {
                return None;
            }
        }
        (self.started, self.real) = (Arc::new(all), Arc::new(real));
        Some(())
    }

    pub(crate) fn clear_started(&mut self) {
        (self.started, self.real) = (Arc::default(), Arc::default());
    }

    /// Something of each kind, for the tests that spoil every kind of row.
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn sample(a: MemberKey, b: MemberKey) -> Present {
        let mut p = Present::default();
        p.at.set_reach(Reach::NEAR, [a], Frame(2));
        let centres = Centres::of(pe_core::Pos::ORIGIN, pe_seams::presence::ORDINARY).expect("a place");
        p.at.sign(b, centres, false, Frame(3), 60).expect("a first place");
        let far = CellKey { level: pe_seams::presence::ORDINARY, c: [99, 0, -2] };
        p.at.link(b, &[far], Frame(3), 60).expect("the first links");
        let last = (Frame(2), 7, EntryRef(Hash([3; 32])));
        let which = (b, Frame(3));
        let reckons_with = vec![(a, Frame(2))];
        let silent = vec![MemberKey([9; 32])];
        let gone = Gone {
            who: b,
            began: which.1,
            fits: Frame(1),
            statement: 4,
            settled: Frame(1),
            last,
            reckons_with,
            silent,
            word: Words { of: Word::new(Frame(1), [(far, Frame(2))]), older: Vec::new() },
            late: None,
        };
        Arc::make_mut(&mut p.gone).insert((which, a), gone);
        Arc::make_mut(&mut p.left).insert(
            which,
            Left {
                at: which.1,
                came: Frame(3),
                until: Some(4),
                on: None,
                known: Some(Frame(1)),
                others: vec![a],
                by: None,
            },
        );
        p.standing = crate::stands::Standing::sample(a, b);
        let lowest = CellKey { level: pe_seams::presence::ORDINARY, c: [5, 0, -2] };
        Arc::make_mut(&mut p.started).insert((Frame(3), 0, 0), (b, Start::Empty { lowest, size: [2, 3, 1] }));
        let copy = Copied { hash: Hash([5; 32]), step: 1 };
        Arc::make_mut(&mut p.real).insert(
            far,
            Real {
                copy,
                from: Frame(4),
                began: Some(Copied { hash: Hash([7; 32]), step: 0 }),
                here: Frame(6),
                shared: Frame(5),
                bytes: Hash([6; 32]),
                by: a,
                by_admin: true,
                said: Agreed::default(),
            },
        );
        p
    }

    /// Changes one thing that somebody said of who is gone. Whether there was any.
    #[cfg(feature = "test-util")]
    pub(crate) fn spoil(&mut self) -> bool {
        Arc::make_mut(&mut self.gone).values_mut().next().map(|g| g.statement += 1).is_some()
    }

    /// Makes one start a frame later. Whether there was any.
    #[cfg(feature = "test-util")]
    pub(crate) fn spoil_started(&mut self) -> bool {
        let all = Arc::make_mut(&mut self.started);
        let Some(((f, i, k), s)) = all.pop_first() else { return false };
        all.insert((f.next(), i, k), s);
        true
    }
}

/// Where its author signs to be with this entry, if that is what it says.
pub fn stands_in(e: &pe_seams::Entry) -> Option<Centres> {
    stands_by(e).map(|(centres, _)| centres)
}

/// [`stands_in`], and whether they say that they jumped there.
pub fn stands_by(e: &pe_seams::Entry) -> Option<(Centres, bool)> {
    match e.class {
        pe_seams::Class::Input => match crate::Input::decode(&e.payload)? {
            crate::Input::Present { centres, jumps, .. } => Some((centres, jumps)),
            _ => None,
        },
        _ => None,
    }
}

/// What this entry changes of who has which cell: somebody's place, their links, or that they go on again after a gap.
pub fn event_of(e: &pe_seams::Entry) -> Option<Event> {
    let who = e.author;
    match e.class {
        pe_seams::Class::Input => match crate::Input::decode(&e.payload)? {
            crate::Input::Present { centres, jumps, .. } => Some(Event::Signed { who, centres, jumps }),
            crate::Input::Linked { cells } => Some(Event::Linked { who, cells }),
            crate::Input::GoesOn => Some(Event::GoesOn { who }),
            _ => None,
        },
        _ => None,
    }
}

fn invalid() -> Reason {
    Reason::Invalid { field: None }
}

impl World {
    /// Who is present where in this state (3.5b). In a domain that is there whole for everybody, every member everywhere.
    pub fn presences(&self) -> Presences {
        match self.present.at.reach() {
            Reach::Everything => {
                Presences::of_everything(self.members.keys().copied().filter(|m| *m != MemberKey::LOGIC))
            }
            Reach::All | Reach::Cells(_) => self.present.at.clone(),
        }
    }

    /// Whether not everybody is present everywhere. Costs nothing.
    pub fn has_ranges(&self) -> bool {
        self.present.at.reach() != Reach::Everything
    }

    /// How `cell` began, if it did without its real state and nobody has that yet.
    pub fn began(&self, cell: &CellKey) -> Option<Began> {
        let mut found: Option<Began> = None;
        for ((from, ..), (_, s)) in self.present.started.iter().filter(|(_, (_, s))| s.holds(cell)) {
            let copy = match s {
                Start::Copy { copy, .. } => Some(*copy),
                Start::Empty { .. } => None,
            };
            // The first one says since when; the newest copy says what it was, whoever named it.
            let from = Frame(from.0.next_multiple_of(WAKES_EVERY));
            let best = found.get_or_insert(Began { from, copy });
            if copy.map(|c| c.step) > best.copy.map(|c| c.step) {
                best.copy = copy;
            }
        }
        found
    }

    /// The cells of which [`Self::began`] says something: boxes of one level, from the lowest cell on so many along each axis. A
    /// cell can be in several.
    pub fn starts(&self) -> impl Iterator<Item = (CellKey, [u32; 3])> + '_ {
        self.present.started.values().map(|(_, s)| match s {
            Start::Empty { lowest, size } => (*lowest, *size),
            Start::Copy { cell, .. } => (*cell, [1; 3]),
        })
    }

    /// The cells that were used without their real state, and of which somebody has it by now. A row stays when the two have become
    /// one: which of them that is still to be done for, each machine knows by itself.
    pub fn real_states(&self) -> impl Iterator<Item = (&CellKey, &Real)> {
        self.present.real.iter()
    }

    /// Since when `cell` was used without its real state, also if somebody has said by now that they have that ([`Self::real_states`]): what
    /// was done there since is the others'.
    pub fn used_since(&self, cell: &CellKey) -> Option<Frame> {
        self.began(cell).map(|b| b.from).or_else(|| self.present.real.get(cell).map(|r| r.from))
    }

    /// Whether `cube`, or if `within` any cell in it, was used so ([`Self::used_since`]).
    pub fn used_in(&self, cube: &CellKey, within: bool) -> bool {
        if !within {
            return self.used_since(cube).is_some();
        }
        let real = self.present.real.iter().any(|(c, r)| Start::Copy { cell: *c, copy: r.copy }.meets(cube));
        real || self.present.started.values().any(|(_, s)| s.meets(cube))
    }

    /// The cells that began without their real state after `from`, up to `to`, also if somebody has said since that they have that.
    pub fn begun_in(&self, (from, to): (Frame, Frame)) -> Vec<CellKey> {
        let these = self.present.started.iter().filter(|((f, ..), _)| *f > from && *f <= to);
        // Of these the frame is a rounded one, up to the next at which places begin.
        let to = Frame(to.0.next_multiple_of(WAKES_EVERY));
        let real = self.present.real.iter().filter(|(_, r)| r.from > from && r.from <= to).map(|(c, _)| *c);
        these.flat_map(|(_, s)| s.1.cells()).chain(real).collect()
    }

    /// The cells that began without their real state in entries from after `from`, up to `to`, each with the frame from which it is used. It costs
    /// those alone.
    pub fn started_in(&self, (from, to): (Frame, Frame)) -> Vec<(CellKey, Frame)> {
        if from >= to {
            return Vec::new();
        }
        let these = self.present.started.range((from.next(), 0, 0)..=(to, u32::MAX, u32::MAX));
        let used = |f: Frame| Frame(f.0.next_multiple_of(WAKES_EVERY));
        these.flat_map(|((f, ..), (_, s))| s.cells().into_iter().map(move |c| (c, used(*f)))).collect()
    }

    /// The newest end of `who` that began, and who has to say what they know of it.
    pub fn left(&self, who: &MemberKey) -> Option<&Left> {
        self.present.newest(who).map(|(_, l)| l)
    }

    /// Everybody who was taken out, back or not, with the frame at which that end began and the last one that they have part in, if that is known.
    pub fn taken_out(&self) -> Vec<(MemberKey, Frame, Option<Frame>)> {
        let ends = self.ends();
        let out = self.present.left.iter().filter(|(_, l)| l.until.is_none());
        out.map(|((m, began), _)| (*m, *began, ends.end(m, *began))).collect()
    }

    /// Whether what somebody who was taken out had comes too late here: `me` has nothing to say of how they ended, or everybody has said it. They may be back
    /// since, and what they have as of later than that counts.
    pub fn is_too_late(&self, me: &MemberKey, from: &MemberKey, at: Frame, has_said: impl Fn(Frame) -> bool) -> bool {
        self.left(from).is_some_and(|l| {
            let over = l.until.is_none() && l.on.is_none_or(|on| at < on);
            over && (l.known.is_some() || !l.others.contains(me) || has_said(l.at))
        })
    }

    /// What each of the others says of that one.
    pub fn gone(&self, who: &MemberKey) -> impl Iterator<Item = (MemberKey, Gone)> {
        let which = self.present.newest(who).map(|(which, _)| which);
        which.into_iter().flat_map(move |w| self.present.gone.range(all_on(w)).map(|((_, by), g)| (*by, g.clone())))
    }

    /// The ends of which `me` has to say what it knows, each with what it has said. Of one that is known nobody has to say more, but for how much they have of the places of
    /// whoever was taken out: who hadn't been heard when the others said it does that afterwards ([`Asked::late`]).
    pub fn asked_of(&self, me: &MemberKey) -> Vec<Asked> {
        let of = |(which, l): (&Which, &Left)| Asked {
            who: which.0,
            begun: which.1,
            until: l.until,
            by: l.by.filter(|_| l.until.is_some()),
            said: self.present.gone.get(&(*which, *me)).map(Gone::parted),
            named: self.present.gone.range(all_on(*which)).map(|((_, by), g)| (*by, g.statement)).collect(),
            late: l.known.is_some(),
        };
        let is_late = |which: &Which, l: &Left| {
            l.until.is_none() && l.on.is_none() && !self.present.gone.contains_key(&(*which, *me))
        };
        let asks = |(which, l): &(&Which, &Left)| l.others.contains(me) && (l.known.is_none() || is_late(which, l));
        self.present.left.iter().filter(asks).map(of).collect()
    }

    /// Whether `who` has let go of their own part to go on with that of the others, and hasn't yet: they may come with what they had.
    pub(crate) fn may_come_back(&self, who: &MemberKey) -> bool {
        self.present.newest(who).is_some_and(|(_, l)| l.until.is_some() && l.on.is_none())
    }

    /// Of every end of which all who have to have said what they know ([`Self::left`]), the last frame at which time runs because
    /// of them, and from where on again. It follows from this state's rows alone, so it is the same for everybody.
    pub fn ends(&self) -> Ends {
        self.present.ends(self.rate.hz())
    }

    /// Whether an end isn't known yet, of somebody who was taken out or who let go of their own part: once it is, whatever was stepped since anybody
    /// had settled last may be another.
    pub fn waits_for_an_end(&self) -> bool {
        self.present.left.values().any(|l| l.known.is_none() && !l.others.is_empty())
    }

    /// From here on no time runs because of `who`, who is gone. It isn't the work of one entry: which frame that is follows
    /// from what everybody says ([`Self::ends`]), so whoever works out these frames says so at the first of them.
    pub fn end_presence(&mut self, who: MemberKey) {
        self.present.at.end(who);
    }

    pub(crate) fn present_input(
        &mut self,
        frame: Frame,
        author: MemberKey,
        centres: Centres,
        jumps: bool,
    ) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        // Somebody here anew: from this frame on they count again. Not before it is known how their last time ended, or what they
        // did last would settle with nobody having compared it; but nobody waits where nobody has anything to say of it.
        let new = !self.present.at.known(&author);
        let ended = self.present.newest(&author).filter(|(_, l)| new && l.on.is_none());
        let ended = ended.map(|(which, l)| (which, l.known.is_some(), l.others.is_empty()));
        if matches!(ended, Some((_, false, false))) {
            return Err(invalid());
        }
        self.present.at.sign(author, centres, jumps, frame, self.rate.hz()).map_err(|_| invalid())?;
        match ended {
            Some((which, true, _)) => {
                Arc::make_mut(&mut self.present.left).get_mut(&which).expect("the newest").on = Some(frame);
            }
            Some((which, ..)) => self.present.remove_end(which),
            None => {}
        }
        Ok(())
    }

    /// The author is linked to just these cells.
    pub(crate) fn link_input(&mut self, frame: Frame, author: MemberKey, cells: &[CellKey]) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        self.present.at.link(author, cells, frame, self.rate.hz()).map_err(|_| invalid())
    }

    /// The author's own part ends with its statement number `until`.
    pub(crate) fn parts_input(&mut self, frame: Frame, author: MemberKey, until: u64) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        let others: Vec<MemberKey> =
            self.members.keys().copied().filter(|m| *m != author && *m != MemberKey::LOGIC).collect();
        // Nobody waits for one who is alone.
        if !self.present.at.known(&author) || others.is_empty() {
            return Err(invalid());
        }
        let hz = self.rate.hz();
        self.present.forget_old(frame, hz);
        let mut said = Vec::new();
        match self.present.newest(&author) {
            Some((which, Left { on: None, known, .. })) => {
                // It has stated more since. What was said of the same statement stays. Not once the end is known, since others
                // reckon with that.
                if known.is_some() {
                    return Err(invalid());
                }
                let of = self.present.gone.range(all_on(which)).filter(|(_, g)| g.statement == until);
                said = of.map(|((_, by), g)| (*by, Gone { began: frame, ..g.clone() })).collect();
                self.present.remove_end(which);
            }
            Some((_, Left { on: Some(on), .. })) if frame.0 < on.0 + APART * u64::from(hz) => return Err(invalid()),
            _ => {}
        }
        let which = (author, frame);
        let came = self.came(&author);
        Arc::make_mut(&mut self.present.left)
            .insert(which, Left { at: frame, came, until: Some(until), on: None, known: None, others, by: None });
        Arc::make_mut(&mut self.present.gone).extend(said.into_iter().map(|(by, g)| ((which, by), g)));
        // From here on they have none, so their word on it counts for nothing.
        self.present.standing.drop_word_of(&author);
        // Somebody may have joined and be gone again since.
        self.present.write_known(frame, hz);
        Ok(())
    }

    /// The frame at which `who`, who is a member, became one. 0 for somebody who isn't.
    pub fn came(&self, who: &MemberKey) -> Frame {
        self.gov.members().get(who).map_or(Frame(0), |m| m.since)
    }

    /// The author, whose own part has ended, goes on from this frame with that of the others.
    pub(crate) fn go_on_input(&mut self, frame: Frame, author: MemberKey) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        let Some((which, Left { until: Some(_), on: None, known: Some(_), .. })) = self.present.newest(&author) else {
            // Up to where it counts has to be known, or nobody could tell which frames it left out.
            return Err(invalid());
        };
        if self.ends().end(&author, which.1).is_none_or(|last| last >= frame) {
            return Err(invalid());
        }
        Arc::make_mut(&mut self.present.left).get_mut(&which).expect("the newest").on = Some(frame);
        self.present.at.go_on(author, frame);
        Ok(())
    }

    pub(crate) fn gone_input(&mut self, frame: Frame, author: MemberKey, g: Gone) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        // Nobody has a statement of a frame that is still to come, and an end after this one could hold somebody up for ever.
        if g.fits.max(g.settled) >= frame || g.late.is_some() {
            return Err(invalid());
        }
        // Two sides were apart, and one of them has said by itself what counts of somebody who is gone. The other may have more, and then that counts for both
        // (@diverge-eng, @engine-architect). It changes nothing else of the end: others have settled with that.
        let has_said = self.present.gone.contains_key(&((g.who, g.began), author));
        let is_late = |(which, l): (Which, &Left)| {
            let known = which.1 == g.began && l.known.is_some() && l.until.is_none() && l.on.is_none();
            known && l.others.contains(&author) && !has_said
        };
        if self.present.newest(&g.who).is_some_and(is_late) {
            let g = Gone { late: Some(frame), ..g };
            Arc::make_mut(&mut self.present.gone).insert(((g.who, g.began), author), g);
            return Ok(());
        }
        // Only of somebody's newest end, until it is known, by those who were there with them; and of a part that ends with a
        // statement, only by that one, or by an older one if nobody has it: whatever number they named, the end becomes known.
        let of = |(which, l): (Which, &Left)| {
            which.1 == g.began
                && l.known.is_none()
                && l.others.contains(&author)
                && l.until.is_none_or(|until| g.statement <= until)
        };
        if !self.present.newest(&g.who).is_some_and(of) {
            return Err(invalid());
        }
        let hz = self.rate.hz();
        Arc::make_mut(&mut self.present.gone).insert(((g.who, g.began), author), g);
        self.present.write_known(frame, hz);
        Ok(())
    }

    pub(crate) fn started_input(&mut self, frame: Frame, author: MemberKey, s: Started) -> Result<(), Reason> {
        if !self.permits(author, 0) {
            return Err(Reason::NoPermission);
        }
        if self.present.at.reach() == Reach::Everything {
            return Err(invalid());
        }
        let (step, hz) = (self.steps_before.saturating_add(frame.0), self.rate.hz());
        match s {
            Started::From(all) => {
                // Two boxes that share cells would fall into more and more pieces as those turn up.
                if (1..all.len()).any(|i| all[..i].iter().any(|s| s.overlaps(&all[i]))) {
                    return Err(invalid());
                }
                let last = self.present.started.range((frame, 0, 0)..=(frame, u32::MAX, u32::MAX)).next_back();
                let index = last.map_or(0, |((_, i, _), _)| i.saturating_add(1));
                let counts = |s: &Start| s.is_older_than(step) && s.is_near(&self.present.at);
                let new: Vec<(When, (MemberKey, Start))> =
                    (0..).zip(all).filter(|(_, s)| counts(s)).map(|(k, s)| ((frame, index, k), (author, s))).collect();
                if new.is_empty() {
                    return Err(invalid());
                }
                Arc::make_mut(&mut self.present.started).extend(new);
                self.present.trim_started(&[author].into());
            }
            Started::Here { cell, copy, shared, bytes } => {
                let by_admin = self.permits(author, perm::ADMIN);
                let (began, known) = (self.began(&cell), self.present.real.get(&cell).copied());
                let (than, rests) = (began.and_then(|b| b.copy), self.rests_on(&cell));
                // The same state once more changes neither whose bytes count nor what was decided: whoever has worked it out already is
                // done. That an admin says so too still means that nobody else has to.
                if let Some(r) = known.filter(|r| r.copy == copy) {
                    if r.by_admin || !by_admin || r.decided(hz).is_some() {
                        return Err(invalid());
                    }
                    Arc::make_mut(&mut self.present.real).insert(cell, Real { by_admin, here: frame, ..r });
                    return Ok(());
                }
                let nothing_new = self.counts_as_real(&cell, &copy, by_admin) != Counts::Now;
                // Nobody has more of the session than their copy is old, nor any of what is still to come.
                let too_much = shared.0 > 0 && self.steps_before.saturating_add(shared.0) > copy.step;
                if copy.step >= step || too_much || nothing_new {
                    return Err(invalid());
                }
                let of: Vec<(When, (MemberKey, Start))> =
                    self.present.started.iter().filter(|(_, (_, s))| s.holds(&cell)).map(|(w, s)| (*w, *s)).collect();
                // What began from this very copy has its real state. One that began anew was used without it only since then.
                let from = began.map(|b| b.from).or(known.map(|r| r.from)).filter(|_| than != Some(copy));
                if let Some(from) = from {
                    if !self.present.room_for_real(author, &cell, hz) {
                        return Err(invalid());
                    }
                    let said = Agreed::default();
                    let real =
                        Real { copy, from, began: rests, shared, bytes, here: frame, by: author, by_admin, said };
                    Arc::make_mut(&mut self.present.real).insert(cell, real);
                }
                let rows = Arc::make_mut(&mut self.present.started);
                for ((f, i, k), (by, s)) in &of {
                    rows.remove(&(*f, *i, *k));
                    // The parts keep the frame and the entry of the whole, under places of their own.
                    let last = rows.range((*f, *i, 0)..=(*f, *i, u32::MAX)).next_back().map(|((.., k), _)| *k);
                    let next = last.unwrap_or(0).max(*k).saturating_add(1);
                    rows.extend((next..).zip(s.without(&cell)).map(|(k, part)| ((*f, *i, k), (*by, part))));
                }
                self.present.trim_started(&of.iter().map(|(_, (by, _))| *by).collect());
            }
        }
        Ok(())
    }

    /// The setting as it stands at the frame's end, after everything that was signed in it. A longer range grows by a cell each full second, up to [`Reach::MOST`] cells and then to all
    /// there is. That follows from the frame and from what the table has, so everybody has the same, also whoever joins or comes back in between.
    pub(crate) fn end_frame_presence(&mut self, frame: Frame) {
        // Mostly there is none.
        self.present.write_known(frame, self.rate.hz());
        self.end_frame_standing(frame);
        let is = self.present.at.reach();
        let reach = is.towards(self.sim_range());
        let grows = match (is, reach) {
            (Reach::Cells(n), Reach::Cells(m)) => n < m,
            (Reach::Cells(_), Reach::All) => true,
            _ => false,
        };
        if reach != is && (!grows || frame.0.is_multiple_of(self.rate.hz().into())) {
            let members: Vec<MemberKey> = self.members.keys().copied().filter(|m| *m != MemberKey::LOGIC).collect();
            self.present.at.set_reach(reach, members, frame);
            self.note_bodies();
            if reach == Reach::Everything {
                (self.present.gone, self.present.left) = (Arc::default(), Arc::default());
                self.present.standing = Default::default();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_core::Pos;
    use pe_seams::presence::ORDINARY;

    use super::*;
    use crate::input::{Input, input_phase};

    fn cell(c: [i128; 3]) -> CellKey {
        CellKey { level: ORDINARY, c }
    }

    fn copy(n: u8, at: u64) -> Copied {
        Copied { hash: Hash([n; 32]), step: at }
    }

    fn who(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    impl World {
        /// `by` says it, once whoever is silent isn't waited for any more, and before whatever the others name counts ([`ALIKE_WITHIN`]).
        fn says(&mut self, by: MemberKey, g: Gone) -> Result<(), Reason> {
            let at = g.began.0 + (WAITED + ALIKE_WITHIN) / 2 * u64::from(self.rate.hz());
            self.gone_input(Frame(at), by, g)
        }
    }

    /// Two members, in a domain of cells.
    fn world() -> World {
        let mut w = World::new(1, crate::BlobStore::default());
        for n in [1, 2] {
            w.set_member(who(n), crate::perm::EDITOR);
        }
        w.present.at.set_reach(Reach::NEAR, [], Frame(0));
        w
    }

    /// Where the range gets longer, it does so by a cell each second, the same for whoever has the table as it was somewhere in between; at the end everybody is everywhere, and has what they had
    /// since they had it. A shorter one counts at once, and until somebody says where they are they stay everywhere. Red with all of it at once, with it counted from the frame of the
    /// edit, and with a place that somebody had taken for one they have just come to.
    #[test]
    fn a_longer_range_grows() {
        let mut w = world();
        w.create(pe_core::ObjectId::from_u128(77), None, MemberKey::LOGIC, crate::GENESIS).unwrap();
        w.set_access(pe_core::ObjectId::from_u128(77), crate::components::Access::default()).unwrap();
        let hz = u64::from(w.rate.hz());
        w.set_sim_range(2).unwrap();
        let here = Centres::of(Pos::ORIGIN, ORDINARY).unwrap();
        for n in [1, 2] {
            w.present.at.sign(who(n), here.clone(), false, Frame(5), w.rate.hz()).unwrap();
        }
        w.set_angle(crate::components::SimRange::default()).unwrap();
        let mut joined: Option<World> = None;
        for f in 10..=9 * hz {
            w.end_frame_presence(Frame(f));
            if let Some(j) = &mut joined {
                j.end_frame_presence(Frame(f));
                assert_eq!(j.present.at, w.present.at, "at {f}");
            }
            if f == 3 * hz + 7 {
                joined = Some(w.clone());
            }
            let seconds = (f / hz) as u32;
            let want = if seconds > 6 { Reach::All } else { Reach::Cells(2 + seconds) };
            assert_eq!(w.present.at.reach(), want, "at {f}");
        }
        let r = w.present.at.range(&who(1)).unwrap();
        assert!(r.is_everywhere());
        assert_eq!([0, 2, 3, 8, 9, 5_000].map(|x| r.since(&cell([x, 0, 0]))), {
            let at = |second: u64| Some(Frame(second * hz));
            [Some(Frame(5)), Some(Frame(5)), at(1), at(6), at(7), at(7)]
        });
        let rows = w.present.at.entries();
        let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(Presences::from_entries(&rows).as_ref(), Some(&w.present.at), "written and read");
        w.set_sim_range(2).unwrap();
        w.end_frame_presence(Frame(9 * hz + 1));
        assert_eq!(w.present.at.reach(), Reach::NEAR);
        assert!(w.present.at.range(&who(1)).unwrap().is_everywhere());
        w.present.at.sign(who(1), here, false, Frame(9 * hz + 5), w.rate.hz()).unwrap();
        let r = w.present.at.range(&who(1)).unwrap();
        assert_eq!([2, 3].map(|x| r.since(&cell([x, 0, 0]))), [Some(Frame(5)), None]);
    }

    /// Every kind of entry comes back from its bytes, and nothing else is one.
    #[test]
    fn an_entry_is_written_one_way() {
        let gone = Gone {
            who: who(9),
            began: Frame(90),
            fits: Frame(77),
            statement: 12,
            settled: Frame(70),
            last: (Frame(66), 5, EntryRef(Hash([8; 32]))),
            reckons_with: vec![(who(3), Frame(4)), (who(7), Frame(80))],
            silent: vec![who(2), who(5)],
            word: {
                let places = [(cell([4, 4, 4]), Frame(66)), (cell([-3, 0, 900]), Frame(61))];
                let of = Word { from: Frame(9), ..Word::new(Frame(60), places) };
                Words { older: vec![(who(3), Frame(4), of.clone()), (who(9), Frame(20), Word::default())], of }
            },
            late: None,
        };
        let start = vec![
            Start::Empty { lowest: cell([-3, 0, 900]), size: [5, 1, 17] },
            Start::Copy { cell: cell([4, 4, 4]), copy: copy(1, 60) },
        ];
        let all = [
            Input::Present { centres: Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), jumps: true, angle: None },
            Input::Present { centres: Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), jumps: false, angle: Some(500) },
            Input::Gone(gone),
            Input::Started(Started::From(start)),
            Input::Started(Started::Here { cell: cell([1, 2, 3]), copy: copy(2, 5), shared: Frame(4), bytes: BYTES }),
            Input::Parts { until: 700, gives_up: false },
            Input::Parts { until: 700, gives_up: true },
            Input::Linked { cells: vec![cell([-9, 0, 4]), cell([1, 2, 3])] },
            Input::Linked { cells: Vec::new() },
            Input::GoesOn,
        ];
        for i in &all {
            let b = i.encode();
            assert_eq!(Input::decode(&b).as_ref(), Some(i));
            for n in 0..b.len() {
                assert_eq!(Input::decode(&b[..n]), None, "{i:?} cut at {n}");
            }
            for (at, bit) in (0..b.len()).flat_map(|at| (0..8).map(move |bit| (at, bit))) {
                let mut other = b.clone();
                other[at] ^= 1 << bit;
                if let Some(o) = Input::decode(&other) {
                    assert_eq!(o.encode(), other);
                }
            }
            assert!(i.named_objects().is_empty());
        }
        assert_eq!(Input::decode(&[17, 0, 0]), None, "none");
    }

    /// In its frame a presence comes before what is done there.
    #[test]
    fn presence_comes_first_in_its_frame() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        let present =
            Input::Present { centres: Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), jumps: false, angle: None };
        let mut by = EntryBuilder::new(&TestKeys::new(1, 1), 0);
        let mut of = |i: &Input| input_phase(&by.next(pe_seams::Class::Input, Frame(4), i.encode().into()));
        assert_eq!(of(&present), 0);
        let all = [
            Input::Parts { until: 3, gives_up: false },
            Input::Parts { until: 3, gives_up: true },
            Input::GoesOn,
            Input::Linked { cells: Vec::new() },
        ];
        assert_eq!(all.map(|i| of(&i)), [0; 4]);
        assert_eq!(of(&Input::Grab { object: pe_core::ObjectId::from_u128(4), hand: None }), 1);
    }

    /// Of several who start one cell, the first says since when and the newest copy what from. Somebody who has it after all
    /// takes just that cell out, and one with an older copy takes nothing.
    #[test]
    fn a_cell_begins_from_the_newest_copy() {
        let mut w = world();
        // Their range has cells 0 to 4 along x.
        let at = Pos::ORIGIN.checked_add(pe_core::Offset([80.0, 1.0, 1.0])).unwrap();
        w.present_input(Frame(1), who(1), Centres::of(at, ORDINARY).unwrap(), false).unwrap();
        w.set_member(who(2), perm::ADMIN);
        let lots = Start::Empty { lowest: cell([0, 0, 0]), size: [5, 4, 3] };
        let c = cell([2, 1, 1]);
        w.started_input(Frame(10), who(1), Started::From(vec![lots])).unwrap();
        assert_eq!(w.began(&c), Some(Began { from: Frame(12), copy: None }), "the next multiple of 4");
        let begun: std::collections::BTreeSet<CellKey> = w.begun_in((Frame(9), Frame(10))).into_iter().collect();
        assert!(begun.len() == 60 && begun.iter().all(|c| lots.holds(c)));
        assert!(w.begun_in((Frame(10), Frame(99))).is_empty());
        for (f, n, at) in [(520, 1, 300), (512, 2, 500), (530, 3, 400)] {
            let s = Started::From(vec![Start::Copy { cell: c, copy: copy(n, at) }]);
            w.started_input(Frame(f), who(2), s).unwrap();
        }
        assert_eq!(w.began(&c), Some(Began { from: Frame(12), copy: Some(copy(2, 500)) }));
        let older = Started::Here { cell: c, copy: copy(4, 499), shared: Frame(0), bytes: BYTES };
        assert_eq!(w.started_input(Frame(540), who(2), older), Err(invalid()));
        w.started_input(
            Frame(541),
            who(2),
            Started::Here { cell: c, copy: copy(4, 501), shared: Frame(0), bytes: BYTES },
        )
        .unwrap();
        for x in -1..6 {
            for (y, z) in (-1..5).flat_map(|y| (-1..4).map(move |z| (y, z))) {
                let inside = (0..5).contains(&x) && (0..4).contains(&y) && (0..3).contains(&z);
                let c = [x, y, z];
                let began = (inside && c != [2, 1, 1]).then_some(Began { from: Frame(12), copy: None });
                assert_eq!(w.began(&cell(c)), began, "{c:?}");
            }
        }
        // Again and again, and the rows never meet.
        for c in [[0, 0, 0], [4, 3, 2], [2, 0, 1], [2, 1, 0]] {
            w.started_input(
                Frame(550),
                who(2),
                Started::Here { cell: cell(c), copy: copy(4, 501), shared: Frame(0), bytes: BYTES },
            )
            .unwrap();
        }
        assert_eq!(cells_started(&w), 5 * 4 * 3 - 5);
    }

    const BYTES: Hash = Hash([8; 32]);

    /// (@engine-architect) Two have the same state in different bytes: those of whoever said so first count, for everybody, also when an admin
    /// says it after a guest. Red with the later ones taking their place.
    #[test]
    fn the_first_one_s_bytes_count_for_the_same_state() {
        let mut w = world();
        w.set_member(who(2), perm::ADMIN);
        w.present_input(Frame(1), who(1), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        let c = cell([1, 0, 0]);
        w.started_input(Frame(10), who(1), Started::From(vec![Start::Copy { cell: c, copy: copy(1, 3) }])).unwrap();
        let here = |b: u8| Started::Here { cell: c, copy: copy(1, 9), shared: Frame(0), bytes: Hash([b; 32]) };
        let row = |w: &World| w.real_states().next().map(|(_, r)| (r.bytes, r.by, r.by_admin, r.here)).unwrap();
        w.started_input(Frame(20), who(1), here(9)).unwrap();
        assert_eq!(w.started_input(Frame(21), who(1), here(3)), Err(invalid()));
        assert_eq!(row(&w), (Hash([9; 32]), who(1), false, Frame(20)));
        w.started_input(Frame(22), who(2), here(3)).unwrap();
        assert_eq!(row(&w), (Hash([9; 32]), who(1), true, Frame(22)), "it goes by itself now, with the same bytes");
        assert_eq!(w.started_input(Frame(23), who(2), here(1)), Err(invalid()));
        assert_eq!(row(&w), (Hash([9; 32]), who(1), true, Frame(22)));
    }

    /// Once a guest's copy has gone in with an admin's yes, the cell rests on it: an older one counts no more, an admin's neither, also
    /// after somebody offered another that waits; a newer one does, whoever says it. While the yes is still missing, an older one waits,
    /// and after a no it counts, anybody's. Red with only what it began from looked at, and with one that was declined in the way.
    #[test]
    fn what_has_gone_in_is_what_a_cell_rests_on() {
        let mut w = world();
        w.set_member(who(3), crate::perm::EDITOR);
        w.set_member(who(2), perm::ADMIN);
        w.present_input(Frame(1), who(1), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        let c = cell([1, 0, 0]);
        let from = Started::From(vec![Start::Copy { cell: c, copy: copy(1, 3) }]);
        w.started_input(Frame(10), who(1), from).unwrap();
        let here = |n, at| Started::Here { cell: c, copy: copy(n, at), shared: Frame(0), bytes: BYTES };
        w.started_input(Frame(20), who(1), here(1, 9)).unwrap();
        let counts = |w: &World, n, at| w.counts_as_real(&c, &copy(n, at), false);
        assert_eq!(w.started_input(Frame(20), who(2), here(5, 5)), Err(invalid()), "in the same moment");
        assert_eq!(
            [counts(&w, 5, 5), counts(&w, 5, 2), counts(&w, 5, 10)],
            [Counts::Later, Counts::Never, Counts::Now]
        );
        assert_eq!(w.started_input(Frame(21), who(2), here(1, 3)), Err(invalid()), "what it rests on is nothing new");

        let say = |w: &mut World, answer| {
            let real = Arc::make_mut(&mut w.present.real).get_mut(&c).unwrap();
            real.said.say(crate::agreed::Said { answer, by: who(2), at: Frame(30), entry: EntryRef(Hash([8; 32])) });
        };
        let mut kept = w.clone();
        say(&mut kept, Answer::KeepOurs);
        assert_eq!(
            [counts(&kept, 5, 5), counts(&kept, 1, 9)],
            [Counts::Now, Counts::Never],
            "the guest's never went in"
        );
        let mut other = kept.clone();
        other.started_input(Frame(31), who(3), here(4, 7)).expect("another guest's");
        assert_eq!(other.present.real.get(&c).unwrap().decided(60), None, "it waits");
        kept.started_input(Frame(31), who(2), here(5, 5)).expect("the admin's");
        say(&mut w, Answer::Join);
        assert_eq!(w.started_input(Frame(31), who(2), here(5, 5)), Err(invalid()));
        assert_eq!(counts(&w, 5, 5), Counts::Never);
        let mut admins = w.clone();
        admins.started_input(Frame(31), who(2), here(5, 10)).expect("a newer one");
        w.started_input(Frame(31), who(1), here(6, 11)).expect("the guest was away and comes back with more");
        let row = *w.present.real.get(&c).unwrap();
        assert_eq!((row.began, row.decided(60)), (Some(copy(1, 9)), None));
        assert_eq!(w.started_input(Frame(32), who(2), here(5, 5)), Err(invalid()), "while that one waits");
    }

    /// The real state of a cell that was used without it leaves a row, for whoever comes later: the newest copy, and since when it
    /// was used. Of two from one frame everybody takes the same. Red with the later word counting, with an admin's
    /// older one before a guest's, and with the time starting anew at a better copy.
    #[test]
    fn a_real_state_that_turns_up_is_known_to_all() {
        let mut w = world();
        w.set_member(who(2), perm::ADMIN);
        w.present_input(Frame(1), who(1), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        let (c, other) = (cell([1, 0, 0]), cell([2, 0, 0]));
        let from = |c, n, at| Started::From(vec![Start::Copy { cell: c, copy: copy(n, at) }]);
        let here = |c, n, at| Started::Here { cell: c, copy: copy(n, at), shared: Frame(0), bytes: BYTES };
        w.started_input(Frame(10), who(1), from(c, 1, 3)).unwrap();
        w.started_input(Frame(10), who(1), from(other, 1, 3)).unwrap();
        let same = w.started_input(Frame(20), who(1), here(other, 1, 3));
        assert_eq!(same, Err(invalid()), "a guest says that nothing has to be joined");
        // Once somebody has named a real state, what it began from is forgotten: then an admin's word counts, whatever they have.
        assert_eq!(w.started_input(Frame(20), who(2), here(c, 5, 2)), Err(invalid()), "older than what it began from");
        w.started_input(Frame(20), who(1), here(c, 1, 9)).unwrap();
        assert_eq!(w.started_input(Frame(20), who(2), here(cell([0; 3]), 5, 8)), Err(invalid()), "it began as it was");
        w.started_input(Frame(20), who(2), here(other, 1, 3)).unwrap();
        assert!(w.began(&other).is_none() && w.real_states().all(|(x, _)| *x == c), "it began from that very copy");

        // Theirs waits for a yes however short it was, and an older one waits for what becomes of it, an admin's too.
        let guest = Real {
            copy: copy(1, 9),
            from: Frame(12),
            began: Some(copy(1, 3)),
            shared: Frame(0),
            bytes: BYTES,
            here: Frame(20),
            by: who(1),
            by_admin: false,
            said: Agreed::default(),
        };
        let row = |n, at, here| Real {
            copy: copy(n, at),
            from: Frame(12),
            began: Some(copy(1, 3)),
            shared: Frame(0),
            bytes: BYTES,
            here: Frame(here),
            by: who(2),
            by_admin: true,
            said: Agreed::default(),
        };
        let all = |w: &World| w.real_states().map(|(c, r)| (*c, *r)).collect::<Vec<_>>();
        assert_eq!((all(&w), guest.needs_a_yes(60)), (vec![(c, guest)], true));
        // Each: what the admin says, and what stands then. Of two from one frame the lower hash.
        for (f, n, at, now) in [
            (20, 5, 8, None),
            (21, 4, 9, None),
            (22, 5, 10, Some((5, 10, 22))),
            (23, 6, 10, Some((5, 10, 22))),
            (24, 3, 10, Some((3, 10, 24))),
            (25, 9, 9, Some((3, 10, 24))),
            (26, 9, 11, Some((9, 11, 26))),
        ] {
            let counts = w.started_input(Frame(f), who(2), here(c, n, at)).is_ok();
            // What it rests on moves along: an admin's goes in by itself so early.
            let stands: Vec<_> = all(&w).into_iter().map(|(c, r)| (c, Real { began: Some(copy(1, 3)), ..r })).collect();
            let row = now.map_or(guest, |(n, at, here)| row(n, at, here));
            assert_eq!((counts, stands), (row.here == Frame(f) && row.by == who(2), vec![(c, row)]), "at {f}");
            assert_eq!(
                (w.began(&c), w.used_since(&c)),
                (None, Some(Frame(12))),
                "what was done there is still the others'"
            );
            assert!(w.begun_in((Frame(9), Frame(10))).contains(&c) && !w.begun_in((Frame(12), Frame(99))).contains(&c));
        }
        // A guest who has more than an admin had is heard, and waits.
        w.started_input(Frame(27), who(1), here(c, 1, 20)).unwrap();
        assert_eq!((all(&w)[0].1.began, all(&w)[0].1.decided(60)), (Some(copy(9, 11)), None));
        // Whoever had put it in, left and comes back has what was done there up to then, and that isn't done once more; but not of more
        // than their copy is old. Whether a yes is needed goes by the first use all the same.
        let again = |n, at, shared| Started::Here { cell: c, copy: copy(n, at), shared: Frame(shared), bytes: BYTES };
        assert_eq!(w.started_input(Frame(5_000), who(2), again(2, 4_000, 4_001)), Err(invalid()));
        for (f, at, shared, since) in [(5_000, 4_000, 4_000, 4_000), (5_100, 4_900, 7, 12), (5_200, 5_000, 0, 12)] {
            w.started_input(Frame(f), who(2), again(2, at, shared)).unwrap();
            let r = all(&w)[0].1;
            assert_eq!((r.from, r.since(), r.needs_a_yes(60)), (Frame(12), Frame(since), true), "{at}");
        }

        // Up to a minute from when it was first used, whichever copy counts.
        let used = |s: u64, more: u64| Real { here: Frame(12 + s * 60 + more), ..row(9, 9, 0) };
        assert_eq!([used(59, 0), used(60, 0), used(60, 1)].map(|r| r.needs_a_yes(60)), [false, false, true]);

        // One player's rows only go so far: the oldest that is decided goes, and one that waits never does.
        let mut p = Present::default();
        let waits = |here| Real { by_admin: false, ..row(1, 1, here) };
        for k in 0..MOST_ROWS as i128 {
            let r = if k == 7 || k == 9 { row(1, 1, 30 + k as u64) } else { waits(20) };
            Arc::make_mut(&mut p.real).insert(cell([50, k, 0]), r);
        }
        assert!(p.room_for_real(who(1), &c, 60) && p.real.len() == MOST_ROWS, "somebody else's");
        assert!(p.room_for_real(who(2), &cell([50, 3, 0]), 60) && p.real.len() == MOST_ROWS, "in the place of its own");
        for gone in [7, 9] {
            assert!(p.room_for_real(who(2), &c, 60) && !p.real.contains_key(&cell([50, gone, 0])), "{gone}");
            Arc::make_mut(&mut p.real).insert(cell([60, gone, 0]), waits(50));
        }
        assert!(!p.room_for_real(who(2), &c, 60) && p.real.len() == MOST_ROWS);
    }

    fn cells_started(w: &World) -> usize {
        let size = |s: &Start| match s {
            Start::Empty { size, .. } => size.iter().map(|n| *n as usize).product(),
            Start::Copy { .. } => 1,
        };
        w.present.started.values().map(|(_, s)| size(s)).sum()
    }

    /// (@chunks-reviewer) A box may fall into more pieces than a byte counts, and none is lost; the same box many times over is
    /// refused, or one word would make pieces of all of them. Red with places of a byte, and with boxes that share cells taken.
    #[test]
    fn a_box_may_fall_into_many_pieces() {
        let mut w = world();
        w.set_member(who(2), perm::ADMIN);
        w.present.at.set_reach(Reach::Cells(8), [], Frame(0));
        w.present_input(Frame(1), who(1), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        let of = |level: i32| Start::Empty { lowest: CellKey { level, c: [-8; 3] }, size: [17; 3] };
        let part = Start::Empty { lowest: cell([8; 3]), size: [1; 3] };
        for bad in [vec![of(ORDINARY); 64], vec![of(ORDINARY), of(ORDINARY + 1), part]] {
            assert_eq!(w.started_input(Frame(10), who(1), Started::From(bad)), Err(invalid()));
        }
        let levels = (ORDINARY..ORDINARY + 20).map(of).collect();
        w.started_input(Frame(10), who(1), Started::From(levels)).unwrap();
        let mut out = 0;
        // Every second cell along each axis: none beside another.
        'all: for x in (-7..8).step_by(2) {
            for (y, z) in (-7..8).step_by(2).flat_map(|y| (-7..8).step_by(2).map(move |z| (y, z))) {
                let here = Started::Here { cell: cell([x, y, z]), copy: copy(1, 10), shared: Frame(0), bytes: BYTES };
                w.started_input(Frame(20), who(2), here).unwrap();
                out += 1;
                assert!(w.began(&cell([x, y, z])).is_none() && w.began(&cell([x + 1, y, z])).is_some());
                if w.present.started.len() > 400 {
                    break 'all;
                }
            }
        }
        assert!(w.present.started.len() > 300, "{out} cells made {}", w.present.started.len());
        assert_eq!(cells_started(&w), 20 * 17usize.pow(3) - out);
    }

    /// What is said to have begun: only near what somebody has, with no copy from a frame to come, which nobody could have a newer
    /// one than, and of each member's only so much. Red without the one or the other.
    #[test]
    fn what_may_be_said_to_have_begun() {
        let mut w = world();
        w.present_input(Frame(1), who(1), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        w.present.at.link(who(1), &[cell([40, 0, 0])], Frame(1), 60).unwrap();
        let one = |x: i128, at: u64| Start::Copy { cell: cell([x, 0, 0]), copy: copy(1, at) };
        let from = |w: &mut World, f: u64, all: Vec<Start>| w.started_input(Frame(f), who(2), Started::From(all));
        // Their range goes to 2, and the second member, whose machine has the file, is nowhere.
        for (x, may) in [(3, true), (4, false), (-3, true), (-4, false), (39, true), (41, true), (42, false)] {
            assert_eq!(from(&mut w.clone(), 50, vec![one(x, 9)]).is_ok(), may, "{x}");
        }
        let wide = |lowest: i128| Start::Empty { lowest: cell([lowest, 0, 0]), size: [4, 1, 1] };
        assert_eq!([0, 1].map(|x| from(&mut w.clone(), 50, vec![wide(x)]).is_ok()), [true, false]);
        assert_eq!(
            [49, 50, u64::MAX].map(|at| from(&mut w.clone(), 50, vec![one(1, at)]).is_ok()),
            [true, false, false]
        );
        // What is wrong in an entry doesn't take the rest with it.
        from(&mut w, 50, vec![one(9, 5), one(1, 5), one(2, 99)]).unwrap();
        assert_eq!([9, 1, 2].map(|x| w.began(&cell([x, 0, 0])).is_some()), [false, true, false]);
        w.set_member(who(1), perm::ADMIN);
        let here = |at| Started::Here { cell: cell([1, 0, 0]), copy: copy(2, at), shared: Frame(0), bytes: BYTES };
        assert_eq!([60, 61].map(|at| w.started_input(Frame(60), who(1), here(at))), [(); 2].map(|()| Err(invalid())));
        // The oldest of whoever says the most go, and nobody else's.
        w.started_input(Frame(51), who(1), Started::From(vec![one(3, 5)])).unwrap();
        for f in 0..20 {
            from(&mut w, 100 + f, vec![one(2, 5); 64]).unwrap();
        }
        assert_eq!(w.present.started.len(), MOST_ROWS + 1);
        assert_eq!([1, 2, 3].map(|x| w.began(&cell([x, 0, 0])).is_some()), [false, true, true]);
    }

    /// Both tables come back from their rows, and a world without any counts none.
    #[test]
    fn the_tables_come_back_from_their_rows() {
        let p = Present::sample(who(1), who(2));
        fn slices(rows: &[(Vec<u8>, Vec<u8>)]) -> Vec<(&[u8], &[u8])> {
            rows.iter().map(|(k, v)| (&k[..], &v[..])).collect()
        }
        let (mut rows, started) = (p.entries(), p.started_entries());
        // As the state's tree has them.
        rows.sort();
        assert!(rows.len() == 7 && started.is_sorted() && started.len() == 2);
        let mut q = Present::default();
        assert_eq!((q.set_entries(&slices(&rows)), q.set_started(&slices(&started))), (Some(()), Some(())));
        assert_eq!(q, p);
        q.clear();
        q.clear_started();
        assert_eq!(q, Present::default());
        assert!(q.entries().is_empty() && q.started_entries().is_empty());
    }

    /// The setting takes effect at its frame's end, whoever leaves is present nowhere, and who comes back begins anew.
    #[test]
    fn the_setting_and_the_members_say_who_is_there() {
        let mut w = world();
        let here = || Centres::of(Pos::ORIGIN, ORDINARY).unwrap();
        w.end_frame_presence(Frame(1));
        assert_eq!(w.present.at.reach(), Reach::Everything, "no row says otherwise");
        assert_eq!(w.presences().present(&who(1), &cell([77, 0, 0])), Some(Frame(0)));
        assert_eq!(w.present_input(Frame(2), who(1), here(), false), Err(invalid()), "nobody signs there");
        w.present.at.set_reach(Reach::NEAR, [who(1), who(2)], Frame(2));
        assert_eq!(w.present_input(Frame(3), who(9), here(), false), Err(Reason::NoPermission));
        w.present_input(Frame(3), who(1), here(), false).unwrap();
        assert_eq!(w.presences().present(&who(1), &cell([77, 0, 0])), None);
        w.end_presence(who(1));
        let at = w.presences();
        assert_eq!((at.present(&who(1), &cell([0; 3])), at.may_act(&who(1), &cell([0; 3]))), (None, true));
        assert_eq!(w.says(who(2), gone(1, 3, 1)), Err(invalid()), "still a member");
        w.store.set_frame(Frame(5));
        w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        assert!(!w.presences().may_act(&who(1), &cell([0; 3])));
        let left = Left {
            at: Frame(5),
            came: Frame(0),
            until: None,
            on: None,
            known: None,
            others: vec![who(2)],
            by: Some(EntryRef(Hash([5; 32]))),
        };
        assert_eq!(w.left(&who(1)), Some(&left));
        w.set_member(who(1), crate::perm::EDITOR);
        let said = Gone { began: Frame(5), ..gone(1, 3, 1) };
        assert_eq!(w.says(who(1), said.clone()), Err(invalid()), "not of oneself");
        // Back before anybody has said how it ended: they are nowhere until that is known, unless nobody has anything to say of it.
        assert_eq!(w.present_input(Frame(8), who(1), here(), false), Err(invalid()));
        assert_eq!((w.left(&who(1)), w.presences().known(&who(1))), (Some(&left), false));
        let mut alone = w.clone();
        alone.store.set_frame(Frame(8));
        alone.leave(who(2), EntryRef(Hash([6; 32]))).unwrap();
        alone.present_input(Frame(9), who(1), here(), false).unwrap();
        assert_eq!(alone.left(&who(1)), None);
        assert_eq!(alone.ends(), Ends::default().with_open(Some(Frame(8))), "only that of the second one");
        w.says(who(2), said.clone()).unwrap();
        assert_eq!(w.gone(&who(1)).collect::<Vec<_>>(), [(who(2), said.clone())]);
        w.present_input(Frame(9), who(1), here(), false).unwrap();
        assert_eq!(w.presences().present(&who(1), &cell([0; 3])), Some(Frame(9)));
        // Else they count again from now on, and that they were away stays known.
        assert_eq!(w.left(&who(1)).unwrap().on, Some(Frame(9)));
        assert_eq!([3, 4, 8, 9].map(|f| w.ends().counts(&who(1), Frame(f))), [true, false, false, true]);
        assert_eq!(w.says(who(2), said), Err(invalid()), "over");
    }

    /// (Batch 1335) The second one is taken out while the world still loads for them: they had never said where they are. Their end is known at once and lies at that very frame, nobody is asked for it, the third one, for whom
    /// it still loads too, among them, and a world that is saved and loaded has it as well. Let in again they don't count before they are somewhere, and are held to nothing then. Red with no end kept: then the others
    /// wait for a statement of theirs.
    #[test]
    fn whoever_is_gone_before_they_were_anywhere_has_an_end_at_once() {
        let mut w = world();
        let here = || Centres::of(Pos::ORIGIN, ORDINARY).unwrap();
        w.set_member(who(3), crate::perm::EDITOR);
        w.present_input(Frame(1), who(1), here(), false).unwrap();
        let (came, by) = (w.came(&who(2)), EntryRef(Hash([5; 32])));
        w.store.set_frame(Frame(50));
        w.leave(who(2), by).unwrap();
        let known = Some(Frame(50));
        let left = Left { at: Frame(50), came, until: None, on: None, known, others: vec![], by: Some(by) };
        assert_eq!(w.left(&who(2)), Some(&left));
        assert_eq!([1, 3].map(|n| w.asked_of(&who(n)).len()), [0, 0]);
        let counts = |w: &World, at: [u64; 3]| at.map(|f| w.ends().counts(&who(2), Frame(f)));
        assert_eq!((w.ends().open_from(), counts(&w, [49, 50, 51])), (None, [true, true, false]));
        assert!(!w.waits_for_an_end());
        let rows = w.present.entries();
        let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        let mut loaded = Present::default();
        loaded.set_entries(&rows).unwrap();
        assert_eq!((&loaded.left, loaded.ends(60)), (&w.present.left, w.ends()));

        // Let in again, and gone again the same way: the first end still holds, and one is enough.
        w.set_member(who(2), crate::perm::EDITOR);
        w.store.set_frame(Frame(60));
        w.leave(who(2), EntryRef(Hash([6; 32]))).unwrap();
        assert_eq!((w.left(&who(2)), w.present.left.len()), (Some(&left), 1));
        w.set_member(who(2), crate::perm::EDITOR);
        w.present_input(Frame(70), who(2), here(), false).unwrap();
        assert_eq!(counts(&w, [51, 69, 70]), [false, false, true]);
        // Somewhere by now, they leave as anybody does.
        w.store.set_frame(Frame(80));
        w.leave(who(2), EntryRef(Hash([7; 32]))).unwrap();
        assert_eq!(w.left(&who(2)).map(|l| (l.known, l.others.clone())), Some((None, vec![who(1), who(3)])));

        // The only one who is somewhere leaves, and then somebody for whom it still loads. The third one, who loads too, waits for neither for long.
        let mut nobody = world();
        nobody.set_member(who(3), crate::perm::EDITOR);
        nobody.present_input(Frame(1), who(1), here(), false).unwrap();
        for (n, at) in [(1, 20), (2, 30)] {
            nobody.store.set_frame(Frame(at));
            nobody.leave(who(n), by).unwrap();
        }
        assert_eq!(nobody.left(&who(2)).and_then(|l| l.known), Some(Frame(30)));

        // Where nobody says where they are no end is kept.
        let mut whole = World::new(1, crate::BlobStore::default());
        [1, 2].iter().for_each(|n| whole.set_member(who(*n), crate::perm::EDITOR));
        whole.leave(who(2), by).unwrap();
        assert_eq!((whole.left(&who(2)), whole.ends()), (None, Ends::default()));
    }

    /// The first one is gone, and the third had the newest of their places. Then the third is gone too, once before everybody has spoken of the first and once after it. From the
    /// third one's end on what counts is the newest that anybody has who is left, and they say that anew: the second had been given some of it by then. Red with what
    /// somebody said who is gone counting for good, or with nothing said anew (@chunks-reviewer).
    #[test]
    fn the_newest_word_may_be_with_somebody_who_goes_as_well() {
        let word = |all: u64, places: &[(i128, u64)]| {
            Word::new(Frame(all), places.iter().map(|(x, f)| (cell([*x, 0, 0]), Frame(*f))))
        };
        let of = |n: u8, began: u64, of: Word, older: &[(u8, u64, Word)]| {
            let older = older.iter().map(|(m, f, w)| (who(*m), Frame(*f), w.clone())).collect();
            Gone { began: Frame(began), word: Words { of, older }, ..gone(n, 3, 1) }
        };
        for first_known in [false, true] {
            let mut w = world();
            for n in [3, 4] {
                w.set_member(who(n), crate::perm::EDITOR);
            }
            for n in [1, 2, 3, 4] {
                w.present_input(Frame(1), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
            }
            w.present.leave(who(1), Frame(0), Frame(10), 60, vec![who(2), who(3), who(4)]);
            let first = |w: &World| w.ends().word(&who(1), Frame(10)).cloned();
            w.says(who(3), of(1, 10, word(9, &[]), &[])).unwrap();
            w.says(who(2), of(1, 10, word(4, &[]), &[])).unwrap();
            assert_eq!(first(&w), None);
            if first_known {
                w.says(who(4), of(1, 10, word(4, &[(1, 5)]), &[])).unwrap();
                assert_eq!(first(&w), Some(word(9, &[])));
            }
            w.present.leave(who(3), Frame(0), Frame(20), 60, vec![who(2), who(4)]);
            if !first_known {
                w.says(who(4), of(1, 10, word(4, &[(1, 5)]), &[])).unwrap();
            }
            // Until the third one's end is known, nobody has said anew what they have.
            assert_eq!((first(&w), w.ends().word_said_at(&who(1), Frame(10))), (Some(word(9, &[])), Some(Frame(10))));
            w.says(who(2), of(3, 20, word(18, &[]), &[(1, 10, word(4, &[(2, 9)]))])).unwrap();
            w.says(who(4), of(3, 20, word(18, &[]), &[(1, 10, word(4, &[(1, 5)]))])).unwrap();
            assert_eq!(first(&w), Some(word(4, &[(1, 5), (2, 9)])), "{first_known}");
            assert_eq!(w.ends().word_said_at(&who(1), Frame(10)), Some(Frame(20)));
            let rows = w.present.entries();
            let mut back = Present::default();
            back.set_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>()).expect("its own rows");
            assert_eq!(back.ends(w.rate.hz()), w.ends());
        }
    }

    /// Two sides are apart when somebody is taken out, and the one says by itself how it ended and what it has of their places. The other had more of them, and says so once
    /// they are together again: from then on that counts for both, once for each of them, and the end stays where it was. Red if nothing counts that comes after the end is
    /// known, or if it is another end by that.
    #[test]
    fn whoever_was_apart_says_afterwards_what_they_have() {
        let mut w = world();
        w.set_member(who(4), crate::perm::EDITOR);
        for n in [1, 2, 4] {
            w.present_input(Frame(1), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        }
        w.present.leave(who(1), Frame(0), Frame(10), 60, vec![who(2), who(4)]);
        let word = |all| Words { of: Word::new(Frame(all), []), older: Vec::new() };
        w.says(who(2), Gone { silent: vec![who(4)], word: word(4), ..gone(1, 3, 1) }).unwrap();
        let all = |w: &World| w.ends().word(&who(1), Frame(10)).map(|w| w.all);
        let end = w.ends().end(&who(1), Frame(10));
        assert_eq!((all(&w), end), (Some(Frame(4)), Some(Frame(3))), "it is known without the one who isn't heard");
        assert!(w.asked_of(&who(2)).is_empty());
        assert!(matches!(&w.asked_of(&who(4))[..], [a] if a.late && a.who == who(1)));
        // Their statements were those of another side.
        w.says(who(4), Gone { word: word(9), ..gone(1, 0, 0) }).unwrap();
        assert_eq!((all(&w), w.ends().end(&who(1), Frame(10))), (Some(Frame(9)), end));
        assert_eq!(w.ends().word_said_at(&who(1), Frame(10)), Some(Frame(10 + (WAITED + ALIKE_WITHIN) / 2 * 60)));
        assert!(w.asked_of(&who(4)).is_empty());
        for n in [2, 4] {
            assert_eq!(w.says(who(n), Gone { word: word(50), ..gone(1, 3, 1) }), Err(invalid()), "{n} said it");
        }
        let rows = w.present.entries();
        let mut back = Present::default();
        back.set_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>()).expect("its own rows");
        assert_eq!(back.ends(w.rate.hz()), w.ends());
    }

    /// What somebody had who was taken out goes in for as long as this machine hasn't said how much it has of theirs, and not after it; nor once everybody has. If they are back,
    /// only what they have since then goes in. Red without the word that was said.
    #[test]
    fn nothing_of_somebody_who_is_gone_comes_after_the_word_on_it() {
        let mut w = world();
        for n in [1, 2] {
            w.present_input(Frame(1), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        }
        let late = |w: &World, me: u8, at: u64, said: bool| w.is_too_late(&who(me), &who(1), Frame(at), |_| said);
        assert!(!late(&w, 2, 9, true), "they are here");
        w.present.leave(who(1), Frame(0), Frame(10), 60, vec![who(2)]);
        assert_eq!([late(&w, 2, 9, false), late(&w, 2, 9, true), late(&w, 3, 9, false)], [false, true, true]);
        w.says(who(2), gone(1, 3, 1)).unwrap();
        assert!(late(&w, 2, 9, false), "everybody has spoken");
        w.set_member(who(1), crate::perm::EDITOR);
        w.present_input(Frame(30), who(1), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        assert_eq!([late(&w, 2, 29, true), late(&w, 2, 30, true)], [true, false]);
    }

    /// Somebody flew through many places, and each is named. Red with only the newest 256 of them.
    #[test]
    fn every_place_of_somebody_who_is_gone_is_named() {
        let places = |n: i128| (0..n).map(|x| (cell([x, 0, 0]), Frame(6 + x as u64)));
        let said = |n| Parted {
            word: Words { of: Word::new(Frame(5), places(n)), older: Vec::new() },
            ..gone(1, 3, 1).parted()
        };
        let of = |n| Gone::of(who(1), Frame(10), &said(n));
        let written = |g: &Gone| Input::Gone(g.clone()).encode();
        let some = of(3_000);
        assert_eq!(some.word.of.places.len(), 3_000);
        assert!(matches!(Input::decode(&written(&some)), Some(Input::Gone(g)) if g == some));
        // As many as go into one entry, the newest of them.
        let many = of(300_000);
        assert!(written(&many).len() <= pe_seams::MAX_PAYLOAD && many.word.of.places.len() > 20_000);
        assert_eq!(many.word.of.places.last(), places(300_000).next_back().as_ref());
    }

    /// Of `n`'s end that began at frame 10: their statements fit up to `fits`, and the last of them is `statement`.
    fn gone(n: u8, fits: u64, statement: u64) -> Gone {
        let (began, last) = (Frame(10), (Frame(8), 1, EntryRef(Hash([1; 32]))));
        Gone {
            who: who(n),
            began,
            fits: Frame(fits),
            statement,
            settled: Frame(1),
            last,
            reckons_with: Vec::new(),
            silent: Vec::new(),
            word: Words::default(),
            late: None,
        }
    }

    /// (Case 45) Two say what they know of somebody who left. If both name that very leaving as the last thing they did, they were there until then, and else only as far as what they stated fitted. Whoever was taken out by
    /// somebody else's entry did something else last. The table's rows say it too, and are taken by whoever joins. Red without the entry in the table.
    #[test]
    fn somebody_who_left_in_order_was_there_until_then() {
        let own = EntryRef(Hash([5; 32]));
        for (last, end) in [([own, own], 10), ([own, EntryRef(Hash([6; 32]))], 3)] {
            let mut w = world();
            w.set_member(who(3), crate::perm::EDITOR);
            for n in [1, 2, 3] {
                w.present_input(Frame(1), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
            }
            w.store.set_frame(Frame(10));
            w.leave(who(1), own).unwrap();
            for (by, last) in [2, 3].into_iter().zip(last) {
                w.says(who(by), Gone { last: (Frame(10), 9, last), ..gone(1, 3, 1) }).unwrap();
            }
            // Fifteen seconds later whoever names another one isn't waited for any more.
            w.present.write_known(Frame(10 + 16 * 60), 60);
            assert_eq!(w.ends().end(&who(1), Frame(10)), Some(Frame(end)), "{last:?}");
            let rows = w.present.entries();
            let mut back = Present::default();
            back.set_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>()).expect("its own rows");
            assert_eq!((back.ends(w.rate.hz()), &back.left), (w.ends(), &w.present.left));
        }
    }

    /// (@chunks-reviewer) Only the word of somebody who gives up is asked for as their last action. Red with that of everybody who lets go: whoever is slow hasn't stepped the time up to it, and somebody would have to.
    #[test]
    fn only_whoever_gives_up_had_their_part_until_their_word() {
        use pe_seams::test_util::{EntryBuilder, TestKeys};
        let keys = TestKeys::new(1, 1);
        for gives_up in [false, true] {
            let mut w = world();
            w.set_member(keys.key(0), crate::perm::EDITOR);
            for who in [keys.key(0), who(2)] {
                w.present_input(Frame(1), who, Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
            }
            let word = Input::Parts { until: 1, gives_up }.encode();
            let entry = EntryBuilder::new(&keys, 0).next(pe_seams::Class::Input, Frame(10), word.into());
            let done = w.apply_input(Frame(10), &entry).0;
            assert!(matches!(done, pe_seams::Outcome::Applied { .. }), "{done:?}");
            let by: Vec<_> = w.asked_of(&who(2)).iter().map(|a| a.by).collect();
            assert_eq!(by, [gives_up.then(|| entry.id())]);
        }
    }

    /// (`l46-1123d`) Two say what they know of somebody who let go of their part. If both name that very word of theirs as the last thing they did, they had part in it until then, and else only as far as what they stated
    /// fitted. They go on after it as ever. The table's rows say it too. Red without the entry in the table, and with only a leaving looked at.
    #[test]
    fn somebody_who_let_go_of_their_part_had_it_until_then() {
        let own = EntryRef(Hash([5; 32]));
        for (last, end) in [([own, own], 10), ([own, EntryRef(Hash([6; 32]))], 3)] {
            let mut w = world();
            w.set_member(who(3), crate::perm::EDITOR);
            for n in [1, 2, 3] {
                w.present_input(Frame(1), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
            }
            w.parts_input(Frame(10), who(1), 1).unwrap();
            w.present.let_go_by(who(1), Frame(10), own);
            assert_eq!(w.asked_of(&who(2)).iter().map(|a| a.by).collect::<Vec<_>>(), [Some(own)]);
            for (by, last) in [2, 3].into_iter().zip(last) {
                w.says(who(by), Gone { last: (Frame(10), 9, last), ..gone(1, 3, 1) }).unwrap();
            }
            let rows = w.present.entries();
            let mut back = Present::default();
            back.set_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>()).expect("its own rows");
            assert_eq!((back.ends(w.rate.hz()), &back.left), (w.ends(), &w.present.left));
            assert_eq!(w.ends().end(&who(1), Frame(10)), Some(Frame(end)), "{last:?}");
            // Known before anybody leaves it: whoever goes on does so from a later frame.
            w.end_presence(who(1));
            assert_eq!(w.go_on_input(Frame(end), who(1)), Err(invalid()));
            w.go_on_input(Frame(20), who(1)).unwrap();
            assert_eq!([end, end + 1, 19, 20].map(|f| w.ends().counts(&who(1), Frame(f))), [true, false, false, true]);
        }
    }

    /// Who has to speak of somebody who was taken out: all who were there then and still are. Neither who joined later nor who
    /// goes as well holds the end up, and it stays as it was when one who has spoken goes. Red with every member asked, with
    /// those who go still asked, or with answers that name different last statements.
    #[test]
    fn who_was_there_says_how_it_ended() {
        let mut w = world();
        let here = || Centres::of(Pos::ORIGIN, ORDINARY).unwrap();
        for n in [3, 4] {
            w.set_member(who(n), crate::perm::EDITOR);
        }
        for n in [1, 2, 3, 4] {
            w.present_input(Frame(1), who(n), here(), false).unwrap();
        }
        w.store.set_frame(Frame(10));
        w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        w.set_member(who(5), crate::perm::EDITOR);
        assert_eq!(w.says(who(5), gone(1, 3, 1)), Err(invalid()), "came later");
        let said = |w: &World, n: u8| -> Option<Vec<u64>> {
            let known = w.left(&who(n)).is_some_and(|l| l.known.is_some());
            known.then(|| w.gone(&who(n)).map(|(_, g)| g.fits.0).collect())
        };
        w.says(who(2), gone(1, 7, 2)).unwrap();
        w.says(who(3), gone(1, 5, 1)).unwrap();
        assert_eq!(said(&w, 1), None, "one hasn't spoken");
        w.says(who(4), gone(1, 6, 2)).unwrap();
        assert_eq!(said(&w, 1), None, "one lacks a statement that others have");
        assert_eq!(w.ends(), Ends::default().with_open(Some(Frame(10))));
        w.says(who(3), gone(1, 8, 2)).unwrap();
        assert_eq!(said(&w, 1), Some(vec![7, 8, 6]));
        assert_eq!(w.ends().end(&who(1), Frame(10)), Some(Frame(6)), "the lowest that fits");
        // One who has spoken goes too, never spoken of: what they said still counts, and nobody waits for them.
        w.store.set_frame(Frame(20));
        w.leave(who(4), EntryRef(Hash([6; 32]))).unwrap();
        assert_eq!(w.left(&who(1)).unwrap().others, [who(2), who(3)]);
        assert_eq!((said(&w, 1), said(&w, 4)), (Some(vec![7, 8, 6]), None));
        // What is known stays, whatever anybody finds out later: others may have settled with it.
        for n in [2, 3] {
            assert_eq!(w.says(who(n), gone(1, 9, 3)), Err(invalid()));
        }
        for (n, f) in [(2, 30), (3, 40)] {
            w.store.set_frame(Frame(f));
            w.leave(who(n), EntryRef(Hash([7; 32]))).unwrap();
        }
        assert_eq!(said(&w, 1), Some(vec![7, 8, 6]), "nobody is left who had to say it");
        // All of it comes back from its rows.
        let rows = w.present.entries();
        let mut p = Present::default();
        let of: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        p.set_entries(&of).unwrap();
        assert_eq!(p, w.present);
    }

    /// (Cases 26 and 27, @provenance-eng) Nothing has settled since long before somebody came, and they leave again. Their part ends right before it began, and not where the last frame has
    /// settled: what was stepped before they came stays as it is. The same if they let go of it by themselves. Red with the end at what has settled: all since then is stepped again, and whoever
    /// joined after that can't.
    #[test]
    fn nobody_s_part_ends_before_they_came() {
        for lets_go in [false, true] {
            let mut w = world();
            w.present_input(Frame(1), who(2), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
            w.set_member_since(who(3), crate::perm::EDITOR, Frame(6));
            w.present_input(Frame(6), who(3), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
            let others: Vec<MemberKey> =
                w.members.keys().copied().filter(|m| *m != who(3) && *m != MemberKey::LOGIC).collect();
            w.store.set_frame(Frame(10));
            match lets_go {
                true => w.parts_input(Frame(10), who(3), 1).unwrap(),
                false => drop(w.leave(who(3), EntryRef(Hash([5; 32]))).unwrap()),
            }
            for m in &others {
                let said = Gone { fits: Frame(2), settled: Frame(2), ..gone(3, 2, 1) };
                w.says(*m, said).unwrap();
            }
            assert_eq!(w.ends().end(&who(3), Frame(10)), Some(Frame(5)), "lets go {lets_go}");
            // It comes back from its rows, and so does one of somebody who was there from the start.
            w.present.leave(who(2), Frame(0), Frame(11), 60, Vec::new());
            let rows = w.present.entries();
            let mut p = Present::default();
            p.set_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>()).unwrap();
            assert_eq!(p, w.present);
        }
    }

    /// Three others and the first member, all at one place since frame 1, in frame 100. The domain's settings say how far things are
    /// there, so that holds past the end of a frame.
    fn four() -> World {
        let mut w = world();
        let settings = pe_core::ObjectId::from_u128(1);
        w.create(settings, None, who(1), crate::GENESIS).expect("an object");
        w.set_access(settings, crate::components::Access::default()).expect("the settings");
        w.set_sim_range(2).expect("a settings object");
        assert_eq!(w.sim_range(), w.present.at.reach());
        for n in [3, 4] {
            w.set_member(who(n), crate::perm::EDITOR);
        }
        for n in 1..=4 {
            w.present_input(Frame(1), who(n), Centres::of(Pos::ORIGIN, ORDINARY).unwrap(), false).unwrap();
        }
        w.store.set_frame(Frame(100));
        w
    }

    /// Up to `fits`, of the first member's part that `began` to end then with statement 7.
    fn parted(began: u64, fits: u64) -> Gone {
        Gone { began: Frame(began), ..gone(1, fits, 7) }
    }

    /// Whoever is too slow lets go of their part and goes on: once the others have said up to where it fits, and with a gap in
    /// which they don't count. As often as they do; and nothing said afterwards changes it. Red with later statements counted,
    /// with their last entry compared, or with one end kept for each player.
    #[test]
    fn a_slow_one_lets_go_of_its_part_and_goes_on() {
        let mut w = four();
        let (c, one) = (cell([0; 3]), who(1));
        let end = |w: &World, began: u64| w.ends().end(&one, Frame(began)).map(|f| f.0);
        assert_eq!(w.go_on_input(Frame(100), one), Err(invalid()), "nothing has ended");
        w.parts_input(Frame(100), one, 7).unwrap();
        assert_eq!(w.left(&one).unwrap().others, [who(2), who(3), who(4)]);
        assert_eq!(
            (w.ends(), w.presences().present(&one, &c)),
            (Ends::default(), Some(Frame(1))),
            "it goes on till then"
        );
        assert_eq!(w.says(who(2), Gone { began: Frame(99), ..parted(100, 80) }), Err(invalid()), "of another end");
        assert_eq!(w.says(who(2), Gone { statement: 8, ..parted(100, 80) }), Err(invalid()), "past the last");
        w.says(who(2), parted(100, 80)).unwrap();
        w.says(who(4), parted(100, 90)).unwrap();
        assert_eq!(w.go_on_input(Frame(110), one), Err(invalid()), "the third hasn't spoken");
        // They act on, so each of the others has another last entry of theirs.
        w.says(who(3), Gone { last: (Frame(90), 9, EntryRef(Hash([9; 32]))), ..parted(100, 70) }).unwrap();
        assert_eq!(end(&w, 100), Some(70));
        assert_eq!(w.go_on_input(Frame(70), one), Err(invalid()), "not before it ended");
        assert_eq!(w.parts_input(Frame(111), one, 8), Err(invalid()), "others reckon with it");
        // Whoever works these frames out again ends the time at the first of them; on it goes in any case.
        for ended in [false, true] {
            let mut w = w.clone();
            if ended {
                w.end_presence(one);
            }
            w.go_on_input(Frame(120), one).unwrap();
            assert_eq!(w.presences().present(&one, &c), Some(Frame(120)));
            assert_eq!([70, 71, 119, 120].map(|f| w.ends().counts(&one, Frame(f))), [true, false, false, true]);
        }
        w.go_on_input(Frame(120), one).unwrap();
        assert_eq!(w.says(who(2), parted(100, 60)), Err(invalid()), "it stays as it was");
        assert_eq!(w.go_on_input(Frame(121), one), Err(invalid()), "once");
        // Again, but not at once.
        let later = 120 + APART * u64::from(w.rate.hz());
        assert_eq!(w.parts_input(Frame(later - 1), one, 7), Err(invalid()));
        w.parts_input(Frame(later), one, 7).unwrap();
        for n in [2, 3, 4] {
            w.says(who(n), parted(later, later - 20)).unwrap();
        }
        w.go_on_input(Frame(later + 9), one).unwrap();
        let all = [70, 71, 120, later - 20, later - 19, later + 8, later + 9];
        assert_eq!(all.map(|f| w.ends().counts(&one, Frame(f))), [true, false, true, true, false, false, true]);
        // All of it comes back from its rows.
        let rows = w.present.entries();
        let mut p = Present::default();
        p.set_entries(&rows.iter().map(|(k, v)| (&k[..], &v[..])).collect::<Vec<_>>()).unwrap();
        assert_eq!(p, w.present);
    }

    /// It names a last statement that nobody has. The newest one before that counts then, and all have to name the same. Red with only
    /// the very number taken: nobody could ever say how that part ended, and nothing would settle any more.
    #[test]
    fn a_last_statement_that_never_was_doesn_t_hold_the_end_up() {
        let mut w = four();
        let said = |statement, fits| Gone { statement, ..parted(100, fits) };
        w.parts_input(Frame(100), who(1), 900).unwrap();
        w.says(who(2), said(6, 70)).unwrap();
        w.says(who(3), said(7, 80)).unwrap();
        w.says(who(4), said(7, 90)).unwrap();
        assert_eq!(w.ends(), Ends::default(), "the second member lacks what the others have");
        w.says(who(2), said(7, 80)).unwrap();
        assert_eq!(w.ends().end(&who(1), Frame(100)), Some(Frame(80)));
    }

    /// A slow one lets go of its part, and all others leave before one of them has said how far it fits: it goes on as if it had said
    /// nothing. If one has, that is where it ended. Red with the end kept for good: nobody could ever say it, and it could never go on.
    #[test]
    fn a_slow_one_who_is_left_alone_has_its_part_still() {
        let mut w = four();
        let (c, one) = (cell([0; 3]), who(1));
        w.parts_input(Frame(100), one, 7).unwrap();
        let mut said = w.clone();
        said.says(who(3), parted(100, 80)).unwrap();
        let hz = w.rate.hz();
        for (n, others) in [(2, vec![one, who(3), who(4)]), (3, vec![one, who(4)]), (4, vec![one])] {
            assert!(w.left(&one).is_some(), "{n} is there yet");
            w.present.leave(who(n), Frame(0), Frame(100 + u64::from(n)), hz, others.clone());
            said.present.leave(who(n), Frame(0), Frame(100 + u64::from(n)), hz, others);
        }
        assert!(w.left(&one).is_none() && w.ends().counts(&one, Frame(104)));
        assert_eq!(w.presences().present(&one, &c), Some(Frame(1)));
        assert_eq!(said.ends().end(&one, Frame(100)), Some(Frame(80)));
        said.go_on_input(Frame(110), one).unwrap();
    }

    /// It stated more before anybody could say how it ended: it names another last statement, and only what was said of that one
    /// stays. Alone it lets go of nothing. Red with everything said kept, or nothing.
    #[test]
    fn a_slow_one_names_another_last_statement() {
        let mut w = four();
        let one = who(1);
        w.parts_input(Frame(100), one, 7).unwrap();
        w.says(who(2), parted(100, 80)).unwrap();
        let mut same = w.clone();
        w.parts_input(Frame(130), one, 9).unwrap();
        assert_eq!((w.present.left.len(), w.gone(&one).count()), (1, 0));
        same.parts_input(Frame(130), one, 7).unwrap();
        assert_eq!(same.gone(&one).map(|(by, g)| (by, g.began)).collect::<Vec<_>>(), [(who(2), Frame(130))]);
        let mut alone = World::new(1, crate::BlobStore::default());
        alone.set_member(one, crate::perm::EDITOR);
        alone.present.at.set_reach(Reach::NEAR, [one], Frame(0));
        assert_eq!(alone.parts_input(Frame(100), one, 7), Err(invalid()));
    }

    /// Nobody waits for somebody who is silent, once all who have spoken say that they are, whether somebody was taken out or let
    /// go of their part. One who still hears them is enough to wait. Red with one saying so enough, with everybody waited for,
    /// with those asked who have gone since, with a statement counted that only somebody gone named, or with somebody asked
    /// about an end that is known.
    #[test]
    fn nobody_waits_for_a_silent_one() {
        for slow in [false, true] {
            let mut w = four();
            if slow {
                w.parts_input(Frame(100), who(1), 7).unwrap();
            } else {
                w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
            }
            let end = |w: &World| w.ends().end(&who(1), Frame(100)).map(|f| f.0);
            let deaf = |fits: u64| Gone { silent: vec![who(4)], ..parted(100, fits) };
            w.says(who(2), deaf(80)).unwrap();
            assert_eq!(end(&w), None, "the third hasn't said anything");
            w.says(who(3), parted(100, 70)).unwrap();
            assert_eq!(end(&w), None, "and hears the fourth");
            let mut waits = w.clone();
            w.says(who(3), deaf(70)).unwrap();
            assert_eq!(end(&w), Some(70));
            let asked = |n: &u8| w.asked_of(&who(*n)).iter().any(|a| !a.late);
            assert!(![2, 3, 4].iter().any(asked), "nobody is asked any more, {slow}");
            // Back again, they come too late: it is known. Of somebody who was taken out they still say what they have, which leaves the end as it is.
            assert_eq!(w.says(who(4), parted(100, 60)).is_ok(), !slow);
            assert_eq!(end(&w), Some(70));
            // The third heard them, and goes too: what the second says is left.
            waits.store.set_frame(Frame(200));
            waits.leave(who(3), EntryRef(Hash([6; 32]))).unwrap();
            assert_eq!(end(&waits), None, "the fourth has five seconds to speak");
            waits.end_frame_presence(Frame(100 + WAITED * u64::from(waits.rate.hz())));
            assert_eq!(end(&waits), Some(70), "what the third said of the end still counts");
        }
        // Who names a statement that nobody else has holds the end up only until they are taken out.
        let mut w = four();
        w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        for (n, statement) in [(2, 7), (3, 7), (4, 700)] {
            w.says(who(n), Gone { statement, ..parted(100, 80) }).unwrap();
        }
        assert_eq!(w.ends(), Ends::default().with_open(Some(Frame(100))));
        w.store.set_frame(Frame(200));
        w.leave(who(4), EntryRef(Hash([6; 32]))).unwrap();
        assert_eq!(w.ends().end(&who(1), Frame(100)), Some(Frame(80)));
    }

    /// Somebody names a statement that nobody else has, and falls silent: that holds nobody up. And once it is known, it stays, though
    /// they say it again, and though those go by whose word it is known. Red with the newest statement of them all awaited, with a
    /// word taken after that, and with it worked out again from who is left.
    #[test]
    fn a_silent_one_with_a_newer_statement_changes_nothing() {
        let mut w = four();
        w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        let end = |w: &World| w.ends().end(&who(1), Frame(100)).map(|f| f.0);
        let newer = || Gone { statement: 9, ..parted(100, 95) };
        let deaf = |fits: u64| Gone { silent: vec![who(4)], ..parted(100, fits) };
        w.says(who(4), newer()).unwrap();
        w.says(who(2), deaf(80)).unwrap();
        w.says(who(3), parted(100, 70)).unwrap();
        assert_eq!(end(&w), None, "one still hears them, so it is on its way");
        assert_eq!(w.ends().open_from(), Some(Frame(100)));
        w.says(who(3), deaf(70)).unwrap();
        assert_eq!((end(&w), w.ends().open_from()), (Some(70), None));
        assert!(!w.gone(&who(1)).any(|(by, _)| by == who(4)), "what doesn't count isn't kept");
        w.says(who(4), newer()).expect("what they have of the places");
        assert_eq!((end(&w), w.ends().open_from()), (Some(70), None));
        let asked = |n: &u8| w.asked_of(&who(*n)).iter().any(|a| !a.late);
        assert!(![2, 3, 4].iter().any(asked), "nobody is asked any more");
        for (n, f) in [(2, 200), (3, 210)] {
            w.store.set_frame(Frame(f));
            w.leave(who(n), EntryRef(Hash([6; 32]))).unwrap();
            assert_eq!(end(&w), Some(70), "{n} is gone too");
        }
        // Two that don't hear one another: neither is taken for the silent one, or nobody's word would count.
        let mut w = four();
        w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        let says = |statement, silent: &[u8]| Gone {
            statement,
            silent: silent.iter().map(|n| who(*n)).collect(),
            ..parted(100, 80)
        };
        w.says(who(2), says(9, &[3])).unwrap();
        w.says(who(3), says(7, &[2, 4])).unwrap();
        assert_eq!(end(&w), None, "the fourth hasn't said anything");
        w.says(who(2), says(9, &[3, 4])).unwrap();
        assert_eq!(end(&w), Some(80));
    }

    /// Whoever speaks first and calls all others silent doesn't decide it: they have five seconds to say what they know. After those
    /// nobody waits for them, though no further word comes. Red without the five seconds, and with them looked at only when
    /// somebody speaks.
    #[test]
    fn no_single_one_decides_an_end() {
        let mut w = four();
        w.parts_input(Frame(100), who(1), 7).unwrap();
        let end = |w: &World| w.ends().end(&who(1), Frame(100)).map(|f| f.0);
        w.gone_input(Frame(101), who(2), Gone { silent: vec![who(3), who(4)], ..parted(100, 2) }).unwrap();
        w.end_frame_presence(Frame(101));
        assert!(end(&w).is_none() && w.gone(&who(1)).count() == 1, "it is said, and not known");
        let mut nobody = w.clone();
        for n in [3, 4] {
            w.gone_input(Frame(140), who(n), Gone { settled: Frame(75), ..parted(100, 80) }).unwrap();
        }
        assert_eq!(end(&w), Some(75), "never below what anybody has settled");
        let late = 100 + WAITED * u64::from(w.rate.hz());
        for f in [140, late - 1] {
            nobody.end_frame_presence(Frame(f));
            assert_eq!(end(&nobody), None, "{f}");
        }
        nobody.end_frame_presence(Frame(late));
        assert_eq!(end(&nobody), Some(2));
    }

    /// (@chunks-reviewer) One has a statement that the others lack, and it never gets to them: nobody has it any more. All have said what they know, so after 15 seconds the end is known,
    /// where the lowest of them fits, and never below what anybody has settled. Not if somebody who is heard hasn't said anything yet. Whoever is silent and named something newer
    /// doesn't count then either, and nor does what somebody said who was taken out since. Red with the newest statement waited for as long as it takes: nothing would ever settle
    /// again. And red with the word of whoever was taken out.
    #[test]
    fn a_statement_that_nobody_can_pass_on_is_not_waited_for_forever() {
        let late = 100 + ALIKE_WITHIN * 60;
        for (until, settled, silent, is) in
            [(None, 0, false, 70), (Some(9), 0, false, 70), (None, 75, false, 75), (None, 0, true, 80)]
        {
            let mut w = four();
            assert_eq!(w.rate.hz(), 60);
            match until {
                Some(n) => w.parts_input(Frame(100), who(1), n).unwrap(),
                None => _ = w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap(),
            }
            let end = |w: &World| w.ends().end(&who(1), Frame(100)).map(|f| f.0);
            let deaf = if silent { vec![who(4)] } else { vec![] };
            let says = |statement, fits| Gone { statement, silent: deaf.clone(), ..parted(100, fits) };
            w.gone_input(Frame(110), who(2), Gone { settled: Frame(settled), ..says(8, 90) }).unwrap();
            w.gone_input(Frame(110), who(3), says(7, 80)).unwrap();
            let mut waits = w.clone();
            waits.end_frame_presence(Frame(late));
            assert_eq!(end(&waits).is_some(), silent, "the fourth hasn't said anything, silent {silent}");
            w.gone_input(Frame(110), who(4), Gone { statement: 9, ..parted(100, 70) }).unwrap();
            let mut taken_out = w.clone();
            taken_out.store.set_frame(Frame(200));
            taken_out.leave(who(4), EntryRef(Hash([6; 32]))).unwrap();
            assert_eq!(end(&taken_out), None, "the other two name different ones");
            taken_out.end_frame_presence(Frame(late));
            assert_eq!(end(&taken_out), Some(80), "where those two fit");
            w.end_frame_presence(Frame(late - 1));
            // Whoever only named their last statement is still here, and holds nothing open.
            let open = until.is_none().then_some(Frame(100));
            assert_eq!((end(&w), w.ends().open_from()), (None, open), "it may be on its way");
            w.end_frame_presence(Frame(late));
            assert_eq!((end(&w), w.ends().open_from()), (Some(is), None));
        }
    }

    /// (Case 45) One is taken out, and somebody else has let go of their own part and hasn't gone on: they have no world to compare with, so they say nothing, and nobody gives them another one before the
    /// end is known. After 15 seconds nobody waits for them any more. What they do say until then counts, and so does it that somebody else hasn't said anything yet. If all who are left have
    /// let go of theirs, it waits for one of them, and whoever has gone on since is waited for like anybody. Red without that: the end never comes.
    #[test]
    fn whoever_has_let_go_of_their_part_holds_no_end_up_for_good() {
        let late = Frame(100 + ALIKE_WITHIN * 60);
        let end = |w: &World, n: u8, at: u64| w.ends().end(&who(n), Frame(at)).map(|f| f.0);
        let ends = |mut w: World| {
            w.end_frame_presence(Frame(late.0 - 1));
            let before = end(&w, 1, 100);
            w.end_frame_presence(late);
            (before, end(&w, 1, 100))
        };
        let mut w = four();
        w.parts_input(Frame(90), who(4), 5).unwrap();
        w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        assert_eq!(w.left(&who(1)).unwrap().others, [who(2), who(3), who(4)]);
        w.gone_input(Frame(110), who(2), parted(100, 80)).unwrap();
        assert_eq!(ends(w.clone()), (None, None), "the third has their world still");
        w.gone_input(Frame(110), who(3), parted(100, 70)).unwrap();
        let mut nobody = w.clone();
        assert_eq!(ends(w.clone()), (None, Some(70)));
        // They say it in time after all.
        w.gone_input(Frame(120), who(4), parted(100, 60)).unwrap();
        assert_eq!(end(&w, 1, 100), Some(60));

        // They have gone on since: the others said where their part ended.
        for n in [2, 3] {
            nobody.gone_input(Frame(120), who(n), Gone { began: Frame(90), ..gone(4, 50, 5) }).unwrap();
        }
        assert_eq!(end(&nobody, 4, 90), Some(50), "whoever was taken out isn't asked");
        nobody.go_on_input(Frame(130), who(4)).unwrap();
        assert_eq!(ends(nobody), (None, None));

        // Two have let go, and one still has a world: neither waits for the other's word on their own end (@chunks-reviewer).
        let mut two = four();
        two.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        for n in [2, 3] {
            two.parts_input(Frame(100), who(n), 5).unwrap();
        }
        for n in [2, 3] {
            two.gone_input(Frame(110), who(4), Gone { began: Frame(100), ..gone(n, 50, 5) }).unwrap();
        }
        assert_eq!([2, 3].map(|n| end(&two, n, 100)), [None; 2]);
        two.end_frame_presence(late);
        assert_eq!([2, 3].map(|n| end(&two, n, 100)), [Some(50); 2]);

        // All have let go of theirs, and only one of them can say anything.
        let mut all = four();
        for n in [2, 3, 4] {
            all.parts_input(Frame(90), who(n), 5).unwrap();
        }
        all.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
        assert_eq!(ends(all.clone()), (None, None), "nobody has said anything");
        all.gone_input(Frame(110), who(3), parted(100, 70)).unwrap();
        assert_eq!(ends(all), (None, Some(70)));
    }

    /// (Case 45, @chunks-reviewer) The first one lets go of their part, the second and the third say up to where it fits, and the fourth has only just come and begins anew, so they say nothing for as long as they
    /// are there. After a minute the end is known all the same, by the word of the others. Not without anybody's. The same if somebody was taken out. Red with the fourth waited for: the first one never
    /// gets another world to go on in.
    #[test]
    fn whoever_never_says_anything_holds_no_end_up_for_good() {
        let last = 100 + ANYBODY_WITHIN * 60;
        for until in [Some(7), None] {
            let mut w = four();
            match until {
                Some(n) => w.parts_input(Frame(100), who(1), n).unwrap(),
                None => _ = w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap(),
            }
            let end = |w: &World| w.ends().end(&who(1), Frame(100)).map(|f| f.0);
            let mut nobody = w.clone();
            nobody.end_frame_presence(Frame(last));
            assert_eq!(end(&nobody), None, "nobody has said anything");
            for (n, fits) in [(2, 80), (3, 70)] {
                w.gone_input(Frame(110), who(n), parted(100, fits)).unwrap();
            }
            w.end_frame_presence(Frame(last - 1));
            assert_eq!(end(&w), None, "they may still say it");
            let mut says = w.clone();
            w.end_frame_presence(Frame(last));
            assert_eq!(end(&w), Some(70), "where the lowest of the others fits");
            says.gone_input(Frame(last - 1), who(4), parted(100, 60)).unwrap();
            assert_eq!(end(&says), Some(60), "what they do say counts");
        }
    }

    /// (@chunks-reviewer) One with a modified game names a statement that nobody has, and calls all others silent. As long as those hear
    /// one another, they can hold the end up for 15 seconds, and make it as low as what the others had settled. With only one other nobody can tell which of the two is right; but it
    /// is never below what that one had settled. Red with only those asked who is silent who name the newest statement, and with only
    /// the words that count kept for what was settled.
    #[test]
    fn whoever_makes_up_a_statement_decides_no_end() {
        let end = |w: &World| w.ends().end(&who(1), Frame(100)).map(|f| f.0);
        let after = Frame(100 + 2 * WAITED * 60);
        for two_left in [false, true] {
            let mut w = four();
            if two_left {
                w.leave(who(4), EntryRef(Hash([6; 32]))).unwrap();
            }
            w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
            let made_up = Gone { statement: 700, silent: vec![who(3), who(4)], ..parted(100, 2) };
            w.gone_input(Frame(101), who(2), made_up).unwrap();
            let honest = || Gone { settled: Frame(75), ..parted(100, 80) };
            w.gone_input(Frame(130), who(3), honest()).unwrap();
            if two_left {
                w.end_frame_presence(after);
                assert_eq!(end(&w), Some(75));
                assert_eq!(w.gone(&who(1)).map(|(by, _)| by).collect::<Vec<_>>(), [who(2)]);
                continue;
            }
            w.gone_input(Frame(130), who(4), honest()).unwrap();
            w.end_frame_presence(after);
            assert!(end(&w).is_none() && w.gone(&who(1)).count() == 3, "all is said, and it isn't known");
            let mut waited = w.clone();
            waited.end_frame_presence(Frame(100 + ALIKE_WITHIN * 60));
            assert_eq!(end(&waited), Some(75), "never below what anybody has settled");
            w.store.set_frame(after);
            w.leave(who(2), EntryRef(Hash([7; 32]))).unwrap();
            assert_eq!(end(&w), Some(80), "it is taken out");
        }
    }

    /// (@chunks-reviewer) Nobody can say that something fits, or is settled, up to a frame that is still to come: it would panic, or
    /// hold somebody up for ever. Red without the check.
    #[test]
    fn nobody_speaks_of_frames_to_come() {
        let mut w = four();
        w.parts_input(Frame(100), who(1), 7).unwrap();
        for late in [120, 121, u64::MAX] {
            let settled = Gone { settled: Frame(late), ..parted(100, 80) };
            for g in [parted(100, late), settled] {
                assert_eq!(w.gone_input(Frame(120), who(2), g), Err(invalid()), "{late}");
            }
        }
        for n in [2, 3, 4] {
            w.gone_input(Frame(120), who(n), Gone { settled: Frame(119), ..parted(100, 119) }).unwrap();
        }
        assert_eq!(w.ends().end(&who(1), Frame(100)), Some(Frame(119)));
        w.go_on_input(Frame(120), who(1)).unwrap();
    }

    /// Whoever is taken out before they went on: a known end stays, and else the leave begins one. Red with the end of a leave
    /// always taken, which would count what they did after letting go.
    #[test]
    fn a_slow_one_is_taken_out() {
        let mut w = four();
        w.parts_input(Frame(100), who(1), 7).unwrap();
        let mut unknown = w.clone();
        for n in [2, 3, 4] {
            w.says(who(n), parted(100, 80)).unwrap();
        }
        for (w, began) in [(&mut w, 100), (&mut unknown, 150)] {
            w.store.set_frame(Frame(150));
            w.leave(who(1), EntryRef(Hash([5; 32]))).unwrap();
            assert_eq!((w.left(&who(1)).unwrap().at, w.present.left.len()), (Frame(began), 1));
        }
        let open = Ends::default().with_open(Some(Frame(150)));
        assert_eq!((w.ends().end(&who(1), Frame(100)), unknown.ends()), (Some(Frame(80)), open));
        assert_eq!(unknown.gone(&who(1)).count(), 0);
    }

    /// Whoever let go of their part and didn't go on stays among the ends however old that is, since without it they would count
    /// again; and the ends before go when they are old. Red with either not so.
    #[test]
    fn an_end_that_lasts_isnt_let_go_of() {
        let mut w = four();
        let hz = u64::from(w.rate.hz());
        let ends = |w: &World| w.present.left.keys().map(|(_, at)| at.0).collect::<Vec<_>>();
        w.parts_input(Frame(100), who(1), 7).unwrap();
        for n in [2, 3, 4] {
            w.says(who(n), parted(100, 80)).unwrap();
        }
        w.present.forget_old(Frame(101 + 2 * KEPT * hz), hz as u32);
        assert_eq!(ends(&w), [100], "still a member, and never went on");
        w.go_on_input(Frame(120), who(1)).unwrap();
        w.parts_input(Frame(120 + KEPT * hz), who(1), 7).unwrap();
        assert_eq!(ends(&w), [100, 120 + KEPT * hz]);
        w.present.forget_old(Frame(121 + KEPT * hz), hz as u32);
        assert_eq!(ends(&w), [120 + KEPT * hz], "nobody has spoken of the second yet");
    }

    /// Ends are let go of when they are old: no table that grows for ever. But not while another's rests on them, and not
    /// while somebody still has to speak. Red with all old ones let go of, or none.
    #[test]
    fn old_ends_are_let_go_of() {
        let mut w = world();
        let here = || Centres::of(Pos::ORIGIN, ORDINARY).unwrap();
        for n in 3..=6 {
            w.set_member(who(n), crate::perm::EDITOR);
        }
        for n in 1..=6 {
            w.present_input(Frame(1), who(n), here(), false).unwrap();
        }
        let long = KEPT * u64::from(w.rate.hz());
        let go = |w: &mut World, n: u8, at: u64| {
            w.store.set_frame(Frame(at));
            w.leave(who(n), EntryRef(Hash([n; 32]))).unwrap();
        };
        let all = |w: &World| w.present.left.keys().map(|(k, _)| k.0[0]).collect::<Vec<_>>();
        // Said of `n`, whose end began at `at`, by somebody who reckons with these.
        let of = |n: u8, at: u64, fits: u64, with: &[(u8, u64)]| Gone {
            began: Frame(at),
            reckons_with: with.iter().map(|(m, a)| (who(*m), Frame(*a))).collect(),
            ..gone(n, fits, 1)
        };
        go(&mut w, 1, 10);
        go(&mut w, 2, 20);
        // The two know nothing of one another's end.
        for (by, n) in [3, 4, 5, 6].into_iter().flat_map(|by| [(by, 1), (by, 2)]) {
            w.says(who(by), of(n, 10 * u64::from(n), if (by, n) == (3, 2) { 2 } else { 3 }, &[])).unwrap();
        }
        let end = |n: u8| w.ends().end(&who(n), Frame(10 * u64::from(n)));
        assert_eq!([1, 2].map(end), [Some(Frame(2)); 2], "one can't reckon with the other's");
        go(&mut w, 3, 20 + long);
        assert_eq!(all(&w), [1, 2, 3], "the second isn't old enough, and rests on the first");
        // What the fourth says of the third reckons with one of them only.
        for (by, with) in [(4, &[(1, 10)][..]), (5, &[(1, 10), (2, 20)]), (6, &[(1, 10), (2, 20)])] {
            w.says(who(by), of(3, 20 + long, 3, with)).unwrap();
        }
        go(&mut w, 4, 21 + long);
        assert_eq!(all(&w), [1, 2, 3, 4]);
        for by in [5, 6] {
            w.says(who(by), of(4, 21 + long, 3, &[(1, 10), (2, 20)])).unwrap();
        }
        // What the fourth said of the third still doesn't reckon with the second.
        go(&mut w, 5, 22 + long);
        assert_eq!(all(&w), [1, 2, 3, 4, 5]);
        go(&mut w, 6, 100 + 2 * long);
        assert_eq!(all(&w), [6], "all but one are old, and nobody has anything to say of the fifth any more");
        assert_eq!(w.gone(&who(1)).count(), 0);
    }
}
