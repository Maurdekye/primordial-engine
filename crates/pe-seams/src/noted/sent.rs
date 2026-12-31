//! What a member of one side noted ([`Noted`]), as it goes to the other side, and what several of one side noted together.
//!
//! **It may name more than there was, never less,** so it is written short: a box is rounded outwards to an eighth of a metre, and of the
//! hash of something that happened twelve bytes go. Two sides that sort by what the other sent have to sort by their own in the same
//! form, or they would come to different answers ([`Noted::as_sent`]).
//!
//! Cells, things and members stand in three lists in front, and all else names them by their place there. A cell in which somebody
//! does something in every frame costs about 15 bytes a frame so.
//!
//! **Where somebody was goes as boxes,** and stays so where it is read ([`Noted::boxes`]): a few bytes may name more cells than any machine has room for.

use std::collections::BTreeSet;

use super::boxes::Block;
use super::*;
use crate::presence::{read_cell, read_varint, write_cell, write_varint};

const VERSION: u8 = 7;
/// How much of a hash goes.
const SHORT: usize = 12;
/// The level whose cells are an eighth of a metre wide, and how many of them a chunk has on an axis.
const FINE: i32 = -13;
const FINE_IN_A_CHUNK: i128 = 1 << 13;

/// The corner of the fine cell `c`. `None` past the end of the space.
fn corner(c: [i128; 3]) -> Option<Pos> {
    let chunk = |v: i128| i64::try_from(v.div_euclid(FINE_IN_A_CHUNK)).ok();
    let at = Pos::at_chunk([chunk(c[0])?, chunk(c[1])?, chunk(c[2])?]).ok()?;
    at.checked_add(Offset(c.map(|v| v.rem_euclid(FINE_IN_A_CHUNK) as f64 / 8.0))).ok()
}

/// The fine cells at whose corners the box from `lo` to `hi` ends, made as much larger as that takes. At the end of the space it ends
/// where it does.
fn outwards(lo: Pos, hi: Pos) -> Option<([i128; 3], [i128; 3])> {
    let lo = lo.cell(FINE)?.c;
    let mut up = hi.cell(FINE)?.c;
    let past = (hi - corner(up)?).0;
    for a in 0..3 {
        let mut next = up;
        next[a] += 1;
        if past[a] > 0.0 && corner(next).is_some() {
            up = next;
        }
    }
    Some((lo, up))
}

/// Writes by places in the three lists.
struct Out {
    bytes: Vec<u8>,
    cells: Vec<CellKey>,
    things: Vec<ObjectId>,
    who: Vec<MemberKey>,
    base: u64,
}

impl Out {
    fn n(&mut self, v: u64) {
        write_varint(&mut self.bytes, i128::from(v));
    }

    fn many(&mut self, n: usize) {
        self.n(n as u64);
    }

    fn cell(&mut self, c: &CellKey) {
        let at = self.cells.binary_search(c).expect("listed");
        self.many(at);
    }

    fn thing(&mut self, x: &ObjectId) {
        let at = self.things.binary_search(x).expect("listed");
        self.many(at);
    }

    fn member(&mut self, m: &MemberKey) {
        let at = self.who.binary_search(m).expect("listed");
        self.many(at);
    }

    fn frame(&mut self, f: Frame) {
        write_varint(&mut self.bytes, i128::from(f.0) - i128::from(self.base));
    }

    /// 0 for one that goes on up to the meeting, else one more than it is long.
    fn span(&mut self, s: &Span) {
        self.frame(s.from);
        self.n(s.to.map_or(0, |to| to.0.saturating_sub(s.from.0).saturating_add(1)));
    }

    fn hash(&mut self, h: &Hash) {
        self.bytes.extend_from_slice(&h.0[..SHORT]);
    }

    fn area(&mut self, lo: Pos, hi: Pos) -> Option<()> {
        let (lo, hi) = outwards(lo, hi)?;
        for a in 0..3 {
            write_varint(&mut self.bytes, lo[a]);
            write_varint(&mut self.bytes, hi[a] - lo[a]);
        }
        Some(())
    }
}

struct In<'a> {
    b: &'a [u8],
    cells: Vec<CellKey>,
    things: Vec<ObjectId>,
    who: Vec<MemberKey>,
    base: u64,
}

impl In<'_> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, rest) = self.b.split_first_chunk::<N>()?;
        self.b = rest;
        Some(*a)
    }

    fn n(&mut self) -> Option<u64> {
        read_varint(&mut self.b)?.try_into().ok()
    }

    /// All of a list, each of whose items takes `least` bytes or more, so that no number makes room for more than there is.
    fn all<T>(&mut self, least: usize, mut one: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = usize::try_from(self.n()?).ok()?;
        (n <= self.b.len() / least).then_some(())?;
        (0..n).map(|_| one(self)).collect()
    }

    fn cell(&mut self) -> Option<CellKey> {
        let at = usize::try_from(self.n()?).ok()?;
        self.cells.get(at).copied()
    }

    fn thing(&mut self) -> Option<ObjectId> {
        let at = usize::try_from(self.n()?).ok()?;
        self.things.get(at).copied()
    }

    fn member(&mut self) -> Option<MemberKey> {
        let at = usize::try_from(self.n()?).ok()?;
        self.who.get(at).copied()
    }

    fn frame(&mut self) -> Option<Frame> {
        let f = read_varint(&mut self.b)?.checked_add(i128::from(self.base))?;
        Some(Frame(f.try_into().ok()?))
    }

    fn span(&mut self) -> Option<Span> {
        let from = self.frame()?;
        let to = match self.n()? {
            0 => None,
            long => Some(Frame(from.0.checked_add(long - 1)?)),
        };
        Some(Span { from, to })
    }

    fn hash(&mut self) -> Option<Hash> {
        let mut h = [0; 32];
        h[..SHORT].copy_from_slice(&self.bytes::<SHORT>()?);
        Some(Hash(h))
    }

    fn area(&mut self) -> Option<(Pos, Pos)> {
        let (mut lo, mut hi) = ([0; 3], [0; 3]);
        for a in 0..3 {
            lo[a] = read_varint(&mut self.b)?;
            hi[a] = read_varint(&mut self.b).filter(|long| *long >= 0)?.checked_add(lo[a])?;
        }
        Some((corner(lo)?, corner(hi)?))
    }
}

/// `0` with the member, `1`, `2` with the script, `3` with the member, `4`.
fn put_common(out: &mut Out, c: &Common) {
    match c {
        Common::Of(m) => {
            out.bytes.push(0);
            out.member(m);
        }
        Common::Moving => out.bytes.push(1),
        Common::Script(id) => {
            out.bytes.push(2);
            out.bytes.extend_from_slice(id);
        }
        Common::MadeBy(m) => {
            out.bytes.push(3);
            out.member(m);
        }
        Common::Anywhere => out.bytes.push(4),
    }
}

fn read_common(b: &mut In<'_>) -> Option<Common> {
    Some(match b.bytes::<1>()?[0] {
        0 => Common::Of(b.member()?),
        1 => Common::Moving,
        2 => Common::Script(b.bytes()?),
        3 => Common::MadeBy(b.member()?),
        4 => Common::Anywhere,
        _ => return None,
    })
}

/// In order, each once, by what tells them apart.
fn once<T: PartialEq, K: Ord>(all: &mut Vec<T>, by: impl FnMut(&T) -> K) {
    all.sort_by_key(by);
    all.dedup();
}

impl Noted {
    /// It as bytes: `version u8 ‖ the first frame ‖ from when on it is whole ‖ up to when ‖ the cells ‖ the things ‖ the members ‖ each list in the order of its fields`, all numbers
    /// as varints. [`Noted::boxes`]: `how many times ‖ each the time ‖ how many boxes ‖ each the lowest cell and how many along each axis`. `None` for a change that ends outside the space.
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        let boxes = self.boxes.by_time();
        let mut cells: BTreeSet<CellKey> = self.now.keys().copied().collect();
        cells.extend(self.started.keys().chain(&self.lacks).chain(&self.unsaid).chain(&self.beside));
        cells.extend(self.present.iter().map(|(c, _)| *c));
        cells.extend(self.moving.iter().map(|(c, _)| *c));
        cells.extend(self.groups.iter().flat_map(|(g, _)| g));
        cells.extend(self.happened.iter().map(|(c, ..)| *c));
        cells.extend(self.lay.values().flatten().filter_map(|(_, c)| *c));
        cells.extend(self.lay_first.values().map(|(_, c)| *c));
        cells.extend(self.reads.iter().map(|(c, ..)| *c));
        cells.extend(self.searched.iter().map(|(c, ..)| *c));
        cells.extend(self.counted.iter().map(|(c, ..)| *c));
        cells.extend(self.acted.iter().chain(&self.made).map(|(c, ..)| *c));
        cells.extend(self.scripts.iter().map(|(c, ..)| *c));
        let mut things: BTreeSet<ObjectId> =
            self.changed.iter().map(|c| c.id).chain(self.lay.keys().chain(self.lay_first.keys()).copied()).collect();
        things.extend(self.aimed.iter().map(|(x, ..)| *x).chain(self.reads.iter().map(|(_, x, _)| *x)));
        let mut who: BTreeSet<MemberKey> = self.counted.iter().map(|(_, m, _)| *m).collect();
        who.extend(self.counts.iter().map(|(m, _)| *m));
        who.extend(self.acted.iter().chain(&self.made).map(|(_, m, _)| *m));
        who.extend(self.guests.iter().map(|m| m.maker));
        who.extend(self.common.iter().filter_map(|(c, _)| match c {
            Common::Of(m) | Common::MadeBy(m) => Some(*m),
            _ => None,
        }));
        let base = self.happened.iter().map(|(_, f, _)| f.0).chain(self.present.iter().map(|(_, s)| s.from.0));
        let base = base.chain(self.boxes.from().map(|f| f.0)).min();

        let mut out = Out {
            bytes: vec![VERSION],
            cells: cells.into_iter().collect(),
            things: things.into_iter().collect(),
            who: who.into_iter().collect(),
            base: base.unwrap_or(0),
        };
        out.n(out.base);
        out.n(self.since.0);
        out.n(self.reaches.0);
        out.many(out.cells.len());
        out.cells.iter().for_each(|c| write_cell(&mut out.bytes, c));
        out.many(out.things.len());
        out.things.iter().for_each(|x| out.bytes.extend(x.to_u128().to_le_bytes()));
        out.many(out.who.len());
        out.who.iter().for_each(|m| out.bytes.extend(m.0));

        out.many(boxes.len());
        for (s, of) in &boxes {
            out.span(s);
            out.many(of.len());
            for b in of {
                write_cell(&mut out.bytes, &b.lowest);
                b.size.iter().for_each(|n| out.n(*n));
            }
        }
        out.many(self.present.len());
        for (c, s) in &self.present {
            out.cell(c);
            out.span(s);
        }
        out.many(self.everywhere.len());
        self.everywhere.iter().for_each(|s| out.span(s));
        out.many(self.moving.len());
        for (c, s) in &self.moving {
            out.cell(c);
            out.span(s);
        }
        out.many(self.groups.len());
        for (g, s) in &self.groups {
            out.many(g.len());
            g.iter().for_each(|c| out.cell(c));
            out.span(s);
        }
        out.many(self.happened.len());
        for (c, f, h) in &self.happened {
            out.cell(c);
            out.frame(*f);
            out.hash(h);
        }
        out.many(self.changed.len());
        for c in &self.changed {
            out.thing(&c.id);
            out.frame(c.from);
            out.area(c.lo, c.hi)?;
        }
        out.many(self.beside.len());
        self.beside.iter().for_each(|c| out.cell(c));
        out.many(self.aimed.len());
        for (x, f, h) in &self.aimed {
            out.thing(x);
            out.frame(*f);
            out.hash(h);
        }
        out.many(self.lay.len());
        for (x, lay) in &self.lay {
            out.thing(x);
            out.many(lay.len());
            for (f, c) in lay {
                out.frame(*f);
                match c {
                    // One more than its place, so that 0 is none.
                    Some(c) => {
                        let at = out.cells.binary_search(c).expect("listed");
                        out.many(at + 1);
                    }
                    None => out.n(0),
                }
            }
        }
        out.many(self.lay_first.len());
        for (x, (f, c)) in &self.lay_first {
            out.thing(x);
            out.frame(*f);
            out.cell(c);
        }
        out.many(self.reads.len());
        for (c, x, s) in &self.reads {
            out.cell(c);
            out.thing(x);
            out.span(s);
        }
        out.many(self.searched.len());
        for (c, lo, hi, s) in &self.searched {
            out.cell(c);
            out.area(*lo, *hi)?;
            out.span(s);
        }
        out.many(self.counted.len());
        for (c, m, f) in &self.counted {
            out.cell(c);
            out.member(m);
            out.frame(*f);
        }
        out.many(self.counts.len());
        for (m, f) in &self.counts {
            out.member(m);
            out.frame(*f);
        }
        out.many(self.common.len());
        for (c, f) in &self.common {
            put_common(&mut out, c);
            out.frame(*f);
        }
        for list in [&self.acted, &self.made] {
            out.many(list.len());
            for (c, m, s) in list {
                out.cell(c);
                out.member(m);
                out.span(s);
            }
        }
        out.many(self.scripts.len());
        for (c, id, s) in &self.scripts {
            out.cell(c);
            out.bytes.extend_from_slice(id);
            out.span(s);
        }
        out.many(self.started.len());
        for (c, new) in &self.started {
            out.cell(c);
            match new {
                HowNew::Empty => out.n(0),
                HowNew::Copy { step, hash } => {
                    out.n(1);
                    out.n(*step);
                    out.bytes.extend_from_slice(&hash.0.0);
                }
            }
        }
        out.many(self.lacks.len());
        self.lacks.iter().for_each(|c| out.cell(c));
        out.many(self.now.len());
        for (c, h) in &self.now {
            out.cell(c);
            out.bytes.extend_from_slice(&h.0);
        }
        out.many(self.unsaid.len());
        self.unsaid.iter().for_each(|c| out.cell(c));
        out.many(self.guests.len());
        for m in &self.guests {
            out.frame(m.at);
            out.member(&m.maker);
            for v in m.cube.into_iter().chain([m.things.into(), m.parts.into()]) {
                write_varint(&mut out.bytes, v.into());
            }
        }
        Some(out.bytes)
    }

    /// Reads [`Self::to_bytes`]. `None` for anything that isn't put together so. What comes out takes at most a few times the room of
    /// the bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Noted> {
        let mut b = In { b: bytes, cells: Vec::new(), things: Vec::new(), who: Vec::new(), base: 0 };
        (b.bytes::<1>()? == [VERSION]).then_some(())?;
        b.base = b.n()?;
        let since = Frame(b.n()?);
        let reaches = Frame(b.n()?);
        b.cells = b.all(4, |b| read_cell(&mut b.b))?;
        b.things = b.all(16, |b| Some(ObjectId::from_u128(u128::from_le_bytes(b.bytes()?))))?;
        b.who = b.all(32, |b| Some(MemberKey(b.bytes()?)))?;
        let rising = b.cells.windows(2).all(|w| w[0] < w[1])
            && b.things.windows(2).all(|w| w[0] < w[1])
            && b.who.windows(2).all(|w| w[0] < w[1]);
        rising.then_some(())?;

        let spans = |b: &mut In<'_>| b.all(3, |b| Some((b.cell()?, b.span()?)));
        let of_members = |b: &mut In<'_>| b.all(4, |b| Some((b.cell()?, b.member()?, b.span()?)));
        let cells = |b: &mut In<'_>| b.all(1, In::cell);
        let boxes = b.all(3, |b| {
            let s = b.span()?;
            b.all(7, |b| {
                let of = Block { lowest: read_cell(&mut b.b)?, size: [b.n()?, b.n()?, b.n()?] };
                of.is_sound().then_some((of, s))
            })
        })?;
        let out = Noted {
            since,
            reaches,
            boxes: Boxes::of(boxes.into_iter().flatten().collect()),
            present: {
                let mut all = spans(&mut b)?;
                once(&mut all, |p| *p);
                all
            },
            everywhere: b.all(2, |b| b.span())?,
            moving: spans(&mut b)?,
            groups: b.all(3, |b| Some((cells(b)?, b.span()?)))?,
            happened: b.all(2 + SHORT, |b| Some((b.cell()?, b.frame()?, b.hash()?)))?,
            changed: b.all(8, |b| {
                let (id, from) = (b.thing()?, b.frame()?);
                let (lo, hi) = b.area()?;
                Some(Change { id, from, lo, hi })
            })?,
            beside: cells(&mut b)?.into_iter().collect(),
            aimed: b.all(2 + SHORT, |b| Some((b.thing()?, b.frame()?, b.hash()?)))?,
            lay: {
                let all = b.all(2, |b| {
                    let at = |b: &mut In<'_>| {
                        let f = b.frame()?;
                        let cell = match b.n()? {
                            0 => None,
                            n => Some(*b.cells.get(usize::try_from(n - 1).ok()?)?),
                        };
                        Some((f, cell))
                    };
                    Some((b.thing()?, b.all(2, at)?))
                })?;
                all.into_iter().collect()
            },
            lay_first: b.all(3, |b| Some((b.thing()?, (b.frame()?, b.cell()?))))?.into_iter().collect(),
            reads: b.all(4, |b| Some((b.cell()?, b.thing()?, b.span()?)))?,
            searched: b.all(9, |b| {
                let (c, (lo, hi)) = (b.cell()?, b.area()?);
                Some((c, lo, hi, b.span()?))
            })?,
            counted: b.all(3, |b| Some((b.cell()?, b.member()?, b.frame()?)))?,
            counts: b.all(2, |b| Some((b.member()?, b.frame()?)))?,
            common: b.all(2, |b| Some((read_common(b)?, b.frame()?)))?,
            acted: of_members(&mut b)?,
            made: of_members(&mut b)?,
            scripts: b.all(35, |b| Some((b.cell()?, b.bytes()?, b.span()?)))?,
            started: {
                let all = b.all(2, |b| {
                    let c = b.cell()?;
                    let new = match b.n()? {
                        0 => HowNew::Empty,
                        1 => HowNew::of(b.n()?, Hash(b.bytes()?)),
                        _ => return None,
                    };
                    Some((c, new))
                })?;
                all.into_iter().collect()
            },
            lacks: b.all(1, |b| b.cell())?.into_iter().collect(),
            real: BTreeMap::new(),
            now: b.all(33, |b| Some((b.cell()?, Hash(b.bytes()?))))?.into_iter().collect(),
            unsaid: cells(&mut b)?.into_iter().collect(),
            passed: Boxes::default(),
            guessed: Vec::new(),
            guests: b.all(7, |b| {
                let (at, maker) = (b.frame()?, b.member()?);
                let mut v = [0i128; 5];
                for v in &mut v {
                    *v = read_varint(&mut b.b)?;
                }
                let [x, y, z, things, parts] = v;
                let cube = [x.try_into().ok()?, y.try_into().ok()?, z.try_into().ok()?];
                Some(Made { at, maker, cube, things: things.try_into().ok()?, parts: parts.try_into().ok()? })
            })?,
        };
        b.b.is_empty().then_some(out)
    }

    /// It as the other side reads it: what a side sorts by, of its own too. `None` as [`Self::to_bytes`].
    pub fn as_sent(&self) -> Option<Noted> {
        Some(Noted {
            passed: self.passed.clone(),
            guessed: self.guessed.clone(),
            ..Noted::from_bytes(&self.to_bytes()?)?
        })
    }

    /// Takes in what another member of the same side noted, who may have been elsewhere. Of a cell that the two don't have the same of,
    /// the hash is like nobody else's. [`Noted::since`] and [`Noted::reaches`] stay as they were.
    pub fn with(&mut self, other: Noted) {
        let place = |p: &Pos| p.cell(FINE).map(|c| c.c);
        // Before the boxes are put together: of an empty place in one of the two nobody else needs to say so.
        let named = self.now.keys().chain(other.now.keys()).chain(&self.unsaid).chain(&other.unsaid);
        let named: BTreeSet<CellKey> = named.copied().collect();
        let nothing = Noted::nothing();
        let (mut now, mut unsaid) = (BTreeMap::new(), BTreeSet::new());
        for c in named {
            let says = match (self.says(&c), other.says(&c)) {
                (Some(a), Some(b)) if a != b => Hash::of("pe.noted.unlike.v1", &[a.0.min(b.0), a.0.max(b.0)].concat()),
                (None, None) => {
                    unsaid.insert(c);
                    continue;
                }
                (a, b) => a.or(b).unwrap_or(nothing),
            };
            if says != nothing || !(self.boxes.holds(&c) || other.boxes.holds(&c)) {
                now.insert(c, says);
            }
        }
        (self.now, self.unsaid) = (now, unsaid);
        self.boxes.with(other.boxes);
        self.passed.with(other.passed);
        self.guessed.extend(other.guessed);
        self.present.extend(other.present);
        once(&mut self.present, |p| *p);
        self.everywhere.extend(other.everywhere);
        once(&mut self.everywhere, |s| *s);
        self.beside.extend(other.beside);
        self.groups.extend(other.groups);
        once(&mut self.groups, Clone::clone);
        self.happened.extend(other.happened);
        once(&mut self.happened, |h| *h);
        self.moving.extend(other.moving);
        once(&mut self.moving, |m| *m);
        self.changed.extend(other.changed);
        once(&mut self.changed, |c| (c.id, c.from, place(&c.lo), place(&c.hi)));
        self.aimed.extend(other.aimed);
        once(&mut self.aimed, |a| *a);
        for (x, more) in other.lay {
            let lay = self.lay.entry(x).or_default();
            // Whoever has the place it went to says so. "Nowhere" is what one says who lacks it.
            lay.extend(more);
            lay.sort_by_key(|(f, c)| (*f, c.is_none(), *c));
            lay.dedup_by(|b, a| a == b || a.0 == b.0 && b.1.is_none());
        }
        for (x, first) in other.lay_first {
            let was = self.lay_first.entry(x).or_insert(first);
            *was = first.min(*was);
        }
        // Where one of them saw it come from nowhere earlier than that, it wasn't there before.
        let lay = &self.lay;
        self.lay_first.retain(|x, (f, _)| lay.get(x).and_then(|l| l.first()).is_none_or(|(g, _)| *f <= *g));
        self.reads.extend(other.reads);
        once(&mut self.reads, |r| *r);
        self.searched.extend(other.searched);
        once(&mut self.searched, |s| (s.0, s.3, place(&s.1), place(&s.2)));
        self.counted.extend(other.counted);
        once(&mut self.counted, |c| *c);
        self.counts.extend(other.counts);
        // The first time counts.
        self.counts.sort_unstable();
        self.counts.dedup_by_key(|(m, _)| *m);
        self.common.extend(other.common);
        once(&mut self.common, |c| *c);
        self.acted.extend(other.acted);
        once(&mut self.acted, |a| *a);
        self.scripts.extend(other.scripts);
        once(&mut self.scripts, |s| *s);
        self.made.extend(other.made);
        once(&mut self.made, |m| *m);
        for (mine, theirs) in [(&mut self.started, other.started), (&mut self.real, other.real)] {
            for (c, new) in theirs {
                let had = mine.entry(c).or_insert(new);
                *had = new.max(*had);
            }
        }
        // If the other one has the place, it is as it was when the two sides parted, but for what is noted here: so nothing is lost by
        // working it out.
        self.lacks.extend(other.lacks);
        self.guests.extend(other.guests);
        once(&mut self.guests, |m| *m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, -x, 3] }
    }

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, x, 0.0])).expect("in range")
    }

    fn h(n: u8) -> Hash {
        Hash([n; 32])
    }

    fn who(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    fn x(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn some() -> Noted {
        let span = |a: u64, b: Option<u64>| Span::new(Frame(a), b.map(Frame));
        Noted {
            since: Frame(88),
            reaches: Frame(301),
            present: vec![(cell(1), span(100, None)), (cell(-7), span(90, Some(130)))],
            boxes: [(cell(20), span(70, None)), (cell(1), span(71, Some(80)))].into_iter().collect(),
            unsaid: [cell(20)].into(),
            passed: Boxes::default(),
            guessed: Vec::new(),
            everywhere: vec![span(95, Some(99)), span(200, None)],
            beside: [cell(4), cell(9)].into(),
            groups: vec![(vec![cell(1), cell(2)], span(105, Some(105)))],
            happened: vec![(cell(1), Frame(120), h(1)), (cell(3), Frame(99), h(2))],
            moving: vec![(cell(1), span(101, Some(300)))],
            changed: vec![
                Change { id: x(5), from: Frame(120), lo: pos(-3.01), hi: pos(2000.3) },
                Change { id: x(4), from: Frame(121), lo: pos(0.0), hi: pos(0.125) },
            ],
            aimed: vec![(x(6), Frame(130), h(3))],
            lay: [(x(5), vec![(Frame(120), Some(cell(1))), (Frame(140), None)])].into(),
            lay_first: [(x(5), (Frame(120), cell(4)))].into(),
            reads: vec![(cell(2), x(7), span(100, None))],
            searched: vec![(
                cell(2),
                Pos::at_chunk([i64::MIN + 1; 3]).unwrap(),
                Pos::at_chunk([i64::MAX; 3]).unwrap(),
                span(1, None),
            )],
            counted: vec![(cell(1), who(1), Frame(120))],
            counts: vec![(who(1), Frame(120)), (who(2), Frame(4))],
            common: vec![
                (Common::Of(who(2)), Frame(100)),
                (Common::Moving, Frame(101)),
                (Common::Script([8; 32]), Frame(102)),
                (Common::MadeBy(who(1)), Frame(103)),
                (Common::Anywhere, Frame(104)),
            ],
            acted: vec![(cell(1), who(1), span(120, Some(121)))],
            scripts: vec![(cell(1), [9; 32], span(100, None))],
            made: vec![(cell(3), who(2), span(100, None))],
            started: [(cell(3), HowNew::of(700, h(6))), (cell(1), HowNew::Empty)].into(),
            lacks: [cell(3)].into(),
            real: BTreeMap::new(),
            now: [(cell(1), h(4)), (cell(3), h(5))].into(),
            guests: vec![
                Made { at: Frame(120), maker: who(1), cube: [-7, 0, i64::MAX], things: 1, parts: 3 },
                Made { at: Frame(121), maker: who(3), cube: [2, 0, 0], things: -1, parts: -3 },
            ],
        }
    }

    fn short(h: &Hash) -> Hash {
        let mut out = [0; 32];
        out[..SHORT].copy_from_slice(&h.0[..SHORT]);
        Hash(out)
    }

    /// All of it comes back, but for the short hashes and the boxes, which are no smaller and less than an eighth of a metre larger. What
    /// was sent once stays as it is. Red with a box rounded to the nearest corner.
    #[test]
    fn what_is_sent_names_no_less() {
        let mut a = some();
        let b = a.as_sent().expect("in range");
        a.present.sort_unstable();
        assert_eq!((b.since, b.present, b.groups, b.moving, b.lay), (a.since, a.present, a.groups, a.moving, a.lay));
        assert_eq!((b.reaches, b.everywhere, b.beside), (a.reaches, a.everywhere, a.beside));
        assert_eq!((b.boxes, b.unsaid), (a.boxes, a.unsaid));
        assert_eq!(b.lay_first, a.lay_first);
        assert_eq!((b.reads, b.counted, b.counts, b.common), (a.reads, a.counted, a.counts, a.common));
        assert_eq!((b.acted, b.scripts, b.made), (a.acted, a.scripts, a.made));
        assert_eq!((b.started, b.lacks, b.now, b.guests), (a.started, a.lacks, a.now, a.guests));
        assert_eq!(b.happened[0], (cell(1), Frame(120), short(&h(1))));
        assert_eq!(b.aimed, [(x(6), Frame(130), short(&h(3)))]);
        for (a, b) in a.changed.iter().zip(&b.changed) {
            assert_eq!((a.id, a.from), (b.id, b.from));
            for (more, less) in [(a.lo, b.lo), (b.hi, a.hi)] {
                assert!((more - less).0.iter().all(|d| (0.0..0.125).contains(d)), "{more:?} {less:?}");
            }
        }
        assert_eq!((b.changed[1].lo, b.changed[1].hi), (a.changed[1].lo, a.changed[1].hi), "on corners already");
        assert_eq!(b.searched[0].1, a.searched[0].1);
        assert_eq!(b.searched[0].2, a.searched[0].2);
        let once = some().as_sent().expect("in range");
        assert_eq!(format!("{once:?}"), format!("{:?}", once.as_sent().expect("in range")));
    }

    /// Somebody stands, walks on and stands again with a range of 8 cells on every level, and few of the places aren't empty: what is read says of each of them what the list of all says, whatever that is:
    /// nothing in it, something, not here, partly a guess, or nothing at all. It takes hundreds of bytes and not millions, on foot some thousands. Red with a cell left out that isn't certainly empty, and
    /// with one that was named for nothing taken for empty.
    #[test]
    fn a_wide_range_is_said_in_few_bytes_and_read_as_all_its_cells() {
        use crate::presence::{Centres, ORDINARY, Presences, Reach};
        let at = |x: f64| Centres::of(pos(x), ORDINARY - 2).expect("a place");
        let mut p = Presences::default();
        p.set_reach(Reach::Cells(8), [], Frame(0));
        p.sign(who(1), at(0.0), false, Frame(1), 60).expect("there");
        let all = |p: &Presences, to: Option<u64>| -> Vec<(CellKey, Span)> {
            let r = p.range(&who(1)).expect("there");
            let on = (r.floor()..=crate::presence::ORDINARY + 8).flat_map(|l| r.cells(l));
            on.map(|c| (c, Span::new(r.since(&c).expect("in range"), to.map(Frame)))).collect()
        };
        let stands = all(&p, None);
        let mut walks = Vec::new();
        for n in 1..=20 {
            walks.extend(all(&p, Some(60 * n)));
            p.sign(who(1), at(9.0 * n as f64), false, Frame(60 * n), 60).expect("a step");
        }
        for (what, mut list, most) in [("stands", stands, 1_500), ("walks", walks, 60_000)] {
            once(&mut list, |p| *p);
            let mut n = Noted { boxes: list.iter().copied().collect(), ..Noted::default() };
            let mut says: BTreeMap<CellKey, Option<Hash>> = BTreeMap::new();
            let elsewhere = |i: usize| cell(1_000_000 + i as i128);
            for (i, (c, _)) in list.iter().enumerate() {
                match i % 5_003 {
                    0 => _ = says.insert(*c, Some(h(7))),
                    // Whoever hasn't got it, or has only a guess.
                    1 => _ = says.insert(*c, Some(Hash::of("noted.test not here", &[1]))),
                    2 => _ = says.insert(*c, None),
                    3 => _ = n.lacks.insert(*c),
                    4 => _ = says.insert(elsewhere(i), Some(Noted::nothing())),
                    _ => {}
                }
            }
            n.now = says.iter().filter_map(|(c, h)| Some((*c, (*h)?))).collect();
            n.unsaid = says.iter().filter(|(_, h)| h.is_none()).map(|(c, _)| *c).collect();
            let bytes = n.to_bytes().expect("in range");
            let own = 60 * list.len().div_ceil(1_000);
            println!("{what}: {} cells in {} boxes and {} bytes", list.len(), n.boxes.len(), bytes.len());
            assert!(bytes.len() < most + own, "{what}: {} bytes for {} cells", bytes.len(), list.len());
            let read = Noted::from_bytes(&bytes).expect("it can be read");
            assert_eq!((&read.now, &read.lacks, &read.unsaid), (&n.now, &n.lacks, &n.unsaid), "{what}");
            // Each of a walk's cells is looked for among its boxes: some of them are enough.
            for (c, s) in list.iter().step_by(list.len().div_ceil(20_000)) {
                assert!(read.boxes.times(c).any(|t| t == *s), "{what}: {c:?} {s:?}");
                assert_eq!(read.says(c), says.get(c).copied().unwrap_or(Some(Noted::nothing())), "{what}: {c:?}");
            }
            assert_eq!((read.boxes.count(), read.says(&elsewhere(0))), (list.len() as u64, None), "and no others");
        }
    }

    /// A box may hold more cells than any machine has room for: a few bytes say so. It is read, takes no room, and says of each of them what is said of any. One without cells, or that ends outside the space, is
    /// nothing. Red with a list made of them.
    #[test]
    fn a_box_without_end_takes_no_room() {
        let of = |lowest: CellKey, size: [u64; 3]| {
            let boxes = Boxes::of(vec![(Block { lowest, size }, Span::new(Frame(5), None))]);
            let n = Noted { boxes, ..some() };
            let bytes = n.to_bytes().expect("in range");
            assert!(bytes.len() < 4_000, "{}", bytes.len());
            Noted::from_bytes(&bytes)
        };
        let large = of(cell(0), [1 << 40; 3]).expect("it can be read");
        let far = CellKey { level: -5, c: [1 << 39, 7, (1 << 40) + 2] };
        assert_eq!((large.says(&far), large.boxes.times(&far).count()), (Some(Noted::nothing()), 1));
        assert!(large.says(&CellKey { c: [1 << 40, 7, 9], ..far }).is_none(), "one past its end");
        assert_eq!(large.boxes.count(), u64::MAX);
        let last = CellKey { level: -5, c: [(1 << (pe_core::coords::MAX_LEVEL + 5)) - 32, 0, 0] };
        assert!(of(last, [32, 1, 1]).is_some() && of(last, [33, 1, 1]).is_none(), "past the end of the space");
        assert!(of(cell(0), [0, 1, 1]).is_none(), "no cell in it");
    }

    /// One says of a place that it is empty by being near it, and the other one names it: together they say what the two lists would. Red with only the named places compared, and with one that both have empty
    /// named.
    #[test]
    fn an_empty_place_in_a_box_counts_as_one_that_is_named() {
        let always = Span::new(Frame(1), None);
        let near = |x: &[i128]| -> Boxes { x.iter().map(|x| (cell(*x), always)).collect() };
        let nothing = Noted::nothing();
        let a = Noted {
            boxes: near(&[1, 2, 3, 4, 5]),
            unsaid: [cell(4), cell(5)].into(),
            now: [(cell(2), h(1))].into(),
            ..Noted::default()
        };
        let b = Noted {
            boxes: near(&[2, 3, 4]),
            unsaid: [cell(3)].into(),
            now: [(cell(1), h(2)), (cell(9), nothing)].into(),
            ..Noted::default()
        };
        let (mut ab, mut ba) = (a.clone(), b.clone());
        ab.with(b);
        ba.with(a);
        assert_eq!((&ab.now, &ab.unsaid, &ab.boxes), (&ba.now, &ba.unsaid, &ba.boxes), "in either order");
        let unlike = |c: i128| ab.says(&cell(c)).is_some_and(|is| ![nothing, h(1), h(2)].contains(&is));
        assert!(unlike(1) && unlike(2), "empty for one, and not for the other");
        assert_eq!([3, 4, 5, 9].map(|c| ab.says(&cell(c))), [Some(nothing), Some(nothing), None, Some(nothing)]);
        assert!(!ab.now.contains_key(&cell(3)) && ab.now.contains_key(&cell(9)));
    }

    /// Bytes that are cut short, longer, or name what isn't in the lists make nothing, and no number in them makes room for more than
    /// there is.
    #[test]
    fn what_can_t_be_read_is_nothing() {
        let bytes = some().to_bytes().expect("in range");
        for n in 0..bytes.len() {
            assert!(Noted::from_bytes(&bytes[..n]).is_none(), "{n} bytes");
        }
        assert!(Noted::from_bytes(&[bytes.clone(), vec![0]].concat()).is_none());
        for i in 0..bytes.len() {
            for v in [0x7f, 0xff, 0] {
                let mut b = bytes.clone();
                b[i] = v;
                // Whatever comes of it, it comes to an end.
                let _ = Noted::from_bytes(&b);
            }
        }
    }

    /// Two of one side, each with a part: together they name all of it, each thing once, the first time a count changed, and a cell that
    /// they have otherwise is like nobody else's. Whoever lacks the place a thing went to doesn't take it back.
    #[test]
    fn two_of_one_side_name_all_of_it() {
        let all = some().as_sent().expect("in range");
        let mut same = all.clone();
        same.with(all.clone());
        assert_eq!((same.happened.len(), same.changed.len(), same.present.len()), (2, 2, 2));
        assert_eq!((&same.boxes, &same.unsaid), (&all.boxes, &all.unsaid));
        assert_eq!((&same.lay, &same.now, same.counts.len()), (&all.lay, &all.now, 2));

        let other = Noted {
            lay: [(x(5), vec![(Frame(120), None), (Frame(140), Some(cell(2)))])].into(),
            counts: vec![(who(1), Frame(7))],
            now: [(cell(1), h(6)), (cell(2), h(7))].into(),
            ..Noted::default()
        };
        let (mut a, mut b) = (all.clone(), other.clone());
        a.with(other);
        b.with(all.clone());
        assert_eq!(a.lay[&x(5)], [(Frame(120), Some(cell(1))), (Frame(140), Some(cell(2)))]);
        assert_eq!(a.counts, [(who(1), Frame(7)), (who(2), Frame(4))]);
        assert_eq!((&a.now, &a.lay, &a.counts), (&b.now, &b.lay, &b.counts), "in either order");
        assert_eq!((&a.lay_first, &b.lay_first), (&all.lay_first, &all.lay_first));
        // A third one saw it being made before that.
        let made = Noted { lay: [(x(5), vec![(Frame(110), Some(cell(2)))])].into(), ..Noted::default() };
        let mut first = made.clone();
        first.with(all.clone());
        let mut last = all.clone();
        last.with(made);
        assert!(first.lay_first.is_empty() && last.lay_first.is_empty(), "in either order");
        assert!(a.now[&cell(1)] != h(4) && a.now[&cell(1)] != h(6) && a.now[&cell(2)] == h(7));
    }

    /// What guests made on two sides adds up, but what both have of a frame counts once. Red if it counts twice.
    #[test]
    fn what_guests_made_on_two_sides_adds_up() {
        let made = |at: u64, by: u8, x: i64, things: i32| {
            let cube = [x, 0, 0];
            Made { at: Frame(at), maker: who(by), cube, things, parts: 2 * things }
        };
        let (a, b) = ([made(5, 1, 0, 1), made(7, 2, 0, 1)], [made(5, 1, 0, 1), made(7, 2, 0, -2), made(7, 2, 1, 1)]);
        let both = made_on_both([&a, &b]);
        assert_eq!(both, made_on_both([&b, &a]));
        assert_eq!(both[&Frame(5)], [made(5, 1, 0, 1)]);
        assert_eq!(both[&Frame(7)], [made(7, 2, 0, -1), made(7, 2, 1, 1)]);
    }
}
