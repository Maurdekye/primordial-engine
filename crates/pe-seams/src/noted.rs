//! (Regions, step 4) What one side of a session notes while it can't hear the other, by what the two have to sort their cells when
//! they meet: which of them only one side did anything in, and which have to be worked out again (pe-diverge's `returned`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::{CellKey, Frame, Hash, MemberKey, ObjectId, Offset, Pos};

mod sent;

/// From a frame on, up to another one, that itself not in it. `None`: up to the meeting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Span {
    pub from: Frame,
    pub to: Option<Frame>,
}

impl Span {
    pub fn new(from: Frame, to: Option<Frame>) -> Span {
        Span { from, to }
    }

    /// Whether it still holds after `f`.
    pub fn ends_after(&self, f: Frame) -> bool {
        self.to.is_none_or(|to| to > f)
    }

    /// The first frame of it at or after `f`.
    pub fn at_or_after(&self, f: Frame) -> Option<Frame> {
        self.ends_after(f).then(|| self.from.max(f))
    }

    /// What is in both; `None` if nothing is.
    pub fn within(&self, other: &Span) -> Option<Span> {
        let to = match (self.to, other.to) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let both = Span { from: self.from.max(other.from), to };
        both.ends_after(both.from).then_some(both)
    }
}

/// Something a side placed, moved, changed or removed, in one frame or in several in a row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    pub id: ObjectId,
    pub from: Frame,
    /// Where it was and came to, the whole way.
    pub lo: Pos,
    pub hi: Pos,
}

/// An entry that goes to everybody, by where it can change something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Common {
    /// Where this member did something afterwards, or something they made lay: a kick, their rights.
    Of(MemberKey),
    /// Where something moved afterwards: gravity.
    Moving,
    /// Where something of this script lay: a new version, or that it is stopped.
    Script([u8; 32]),
    /// Where something this member made lay: all of it is gone.
    MadeBy(MemberKey),
    /// Wherever time ran. For every other kind.
    Anywhere,
}

/// So many things and objects more, or fewer, of what a guest made in a cube came of the step of a frame, wherever it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Made {
    pub at: Frame,
    pub maker: MemberKey,
    pub cube: [i64; 3],
    pub things: i32,
    pub parts: i32,
}

/// What came and went of what guests made on two sides that were apart, by frame: what both have of a frame is the same thing, and
/// counts once.
pub fn made_on_both(sides: [&[Made]; 2]) -> BTreeMap<Frame, Vec<Made>> {
    let by = |all: &[Made]| all.iter().map(|m| ((m.at, m.maker, m.cube), *m)).collect::<BTreeMap<_, _>>();
    let [mut all, more] = sides.map(by);
    for (k, m) in more {
        let was = all.entry(k).or_insert(Made { things: 0, parts: 0, ..m });
        if (was.things, was.parts) != (m.things, m.parts) {
            (was.things, was.parts) = (was.things.saturating_add(m.things), was.parts.saturating_add(m.parts));
        }
    }
    let mut out: BTreeMap<Frame, Vec<Made>> = BTreeMap::new();
    all.into_values().for_each(|m| out.entry(m.at).or_default().push(m));
    out
}

/// How new the state is that a side has of a place: the greater the newer. One of these is what the place is worked out from
/// (pe-diverge's `returned`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HowNew {
    /// It began with nothing in it, for nobody had any copy.
    Empty,
    /// As of this step of the domain. Of two as new, the one with the lower hash counts.
    Copy { step: u64, hash: Reverse<Hash> },
}

impl HowNew {
    pub fn of(step: u64, hash: Hash) -> HowNew {
        HowNew::Copy { step, hash: Reverse(hash) }
    }

    /// The real state of a place, by somebody who had it last at that step. It goes before a copy of the same step that somebody began from.
    pub fn kept(step: u64) -> HowNew {
        HowNew::of(step, Hash::ZERO)
    }
}

/// (Every player holds the whole domain) An action that was nothing but an edit of rows: whoever does it again on their own copy comes to the same, as long as they have the same of what it read.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edited {
    pub at: Frame,
    /// As in [`Noted::happened`].
    pub what: Hash,
    /// What it read that lay in none of the cells in which it happened, and where that lay. `None`: in no cell.
    pub read: Vec<(ObjectId, Option<CellKey>)>,
}

/// What one side has noted since the two parted. Each list may name more than there was, never less; only [`Noted::guests`] is exact.
#[derive(Clone, Debug, Default)]
pub struct Noted {
    /// From this frame on it names all there was. More may have been done before: from then there are no notes, since whoever gave these came only
    /// then, put their world together with somebody else's, or missed nobody before. It counts for one player's notes, and not for what several gave ([`Noted::with`]).
    /// [`Noted::NEVER`] if nothing was ever noted.
    pub since: Frame,
    /// Up to this frame, not with it: from there on whoever noted it knew nothing yet ([`crate::returning::Returns::reached`]). As [`Noted::since`], it
    /// counts for one player's notes.
    pub reaches: Frame,
    /// Where its players were present, by their signed presences.
    pub present: Vec<(CellKey, Span)>,
    /// Groups that lay in several cells: where time runs for one member, it does for all.
    pub groups: Vec<(Vec<CellKey>, Span)>,
    /// What happened in a cell, by what it was: an action, something that came in from another cell or waits beside one in which
    /// time stands. The two sides give the same thing the same hash.
    pub happened: Vec<(CellKey, Frame, Hash)>,
    /// Where something moved.
    pub moving: Vec<(CellKey, Span)>,
    pub changed: Vec<Change>,
    /// What was meant for an object, a call or a push, also if the object wasn't there: the two sides give the same one the same
    /// hash. On the other side the object may have lain in another cell than the one it was sent to.
    pub aimed: Vec<(ObjectId, Frame, Hash)>,
    /// (Every player holds the whole domain) Those of the actions in [`Noted::happened`] that were only edits.
    pub edits: Vec<Edited>,
    /// Every object it placed, brought to another cell or removed: the frame in which it did, and the cell it lay in from then
    /// on, by frame.
    pub lay: BTreeMap<ObjectId, Vec<(Frame, Option<CellKey>)>>,
    /// Of those of them that were there already, the frame in which it did the first of that, and where the object had lain until then.
    pub lay_first: BTreeMap<ObjectId, (Frame, CellKey)>,
    /// (Every player holds the whole domain) Of the other things where somebody of this side was and whose copy isn't old: the cell it lay in all the while. The other side may only have an older copy, in
    /// which it lies elsewhere. It grows with what lies around the players, not with the domain.
    pub stood: BTreeMap<ObjectId, CellKey>,
    /// An object that something in this cell read or hung below, whether it was there or not.
    pub reads: Vec<(CellKey, ObjectId, Span)>,
    /// A box that a script in this cell searched, whether it found anything or not.
    pub searched: Vec<(CellKey, Pos, Pos, Span)>,
    /// In this cell a verdict went by how much this member has in the whole domain.
    pub counted: Vec<(CellKey, MemberKey, Frame)>,
    /// When what a member has in the whole domain first changed.
    pub counts: Vec<(MemberKey, Frame)>,
    pub common: Vec<(Common, Frame)>,
    /// Who acted in a cell, refused actions too.
    pub acted: Vec<(CellKey, MemberKey, Span)>,
    /// Where something of a script lay.
    pub scripts: Vec<(CellKey, [u8; 32], Span)>,
    /// Where something a member made lay, or waited.
    pub made: Vec<(CellKey, MemberKey, Span)>,
    /// Cells that it began without their real state since then, by what they began from.
    pub started: BTreeMap<CellKey, HowNew>,
    /// Cells into which something came though the place itself was never here: what else lies there this side doesn't know.
    pub lacks: BTreeSet<CellKey>,
    /// Of the cells the other side began so, how new what this one has is. That follows from the log, and isn't sent.
    pub real: BTreeMap<CellKey, HowNew>,
    /// Of every cell in which time may have run, or something happened: its hash now with that of all that happened in it. One that
    /// neither side names here is known to nobody, and so isn't the same.
    pub now: BTreeMap<CellKey, Hash>,
    /// What came and went of what guests made, in the whole domain: each frame's by maker and cube, each once. Everybody on a side has
    /// the same of it.
    pub guests: Vec<Made>,
}

impl Noted {
    /// [`Noted::since`] of somebody who never missed anybody, and so wrote nothing down.
    pub const NEVER: Frame = Frame(u64::MAX);

    /// Whether whoever noted this can give the place, and doesn't only know of something that went there: that alone is in [`Noted::now`] too.
    pub fn gives(&self, cell: &CellKey) -> bool {
        self.now.contains_key(cell) && !self.lacks.contains(cell)
    }
}
