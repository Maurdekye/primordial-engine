//! A home's table of contents: which things lie in which cell, and where in the file each object's newest version is. With
//! it a place is read without the rest of the home (regions, `41-saving-file.md`).
//!
//! - **It is derived from the saves** and may lag behind them: whoever opens the file reads what was saved since as well
//!   ([`ByPlace::open`]). So a save costs what it did, and [`update`] is due now and then ([`Since::due`]).
//! - **A save that moves what it doesn't hold says so** ([`super::Change::elsewhere`]): a group's things go where the group goes. A
//!   table has to follow it, and until one does the whole file is read.
//! - **When anything about it doesn't fit, the whole file is read** ([`TableError::Bad`]), which needs no table.
//! - **"Newest" is what stands later in the file.** That is right for a home that one PC writes in order, and not for a
//!   PC that gets others' states late.
//! - **It counts only in a file this machine wrote itself.** Damage never passes: every reference has the hash of what it
//!   names, an object counts only if the piece it is said to be in has it and it stands where it was listed, and a cell's things
//!   are counted against the number the table has for it. But whoever makes up a whole table can leave a thing out or name an
//!   older version of it, with every hash right, and only reading everything would show that. So a home that came from somebody
//!   else is read whole, once, and gets a new base. A made-up table never harms more than what is read by it, and no reading of
//!   one goes on for longer than twice the file.
//! - **The cells are those of [`crate::places`]' rules** ([`RULES`]). A table by others counts for nothing.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};
use pe_core::{Hash, ObjectId};
use pe_seams::CellIs;
use pe_sim::ComponentId;

use super::table::{self, Bytes, Edit, ROOT, Root, Stretch, TableError};
use super::{
    At, BASE, Begin, END, HEAD, HEADER, Held, LEADS, MARK, NAMED, Note, PIECE, Piece, START, State, Stood, TABLE,
    TABLES, Tail, Wide, file_of, found, is_script, number_at, piece, seal, version,
    wide::{cell_bytes, cell_from, note_key},
};
use crate::content::{blobs_of, is_real};
use crate::links::{links, relink};
use crate::piles::{On, Pile};
use crate::places::RULES;
use crate::saved::saved_desc;
use crate::script::AssetId;
use crate::together::{Brings, brings, is_carried, unit_of};
use crate::walk::ALL_FROM;

type Done<T> = Result<T, TableError>;

/// The version of the table's keys and values. A build that finds another one reads the whole file.
const FORM: u16 = 4;
/// How much may be saved before the table is written again.
const BEHIND: u64 = PIECE as u64;
/// How many bytes of pieces are kept while a place is read. They are asked for in the file's order, so one that goes is
/// hardly ever read again, and what a place takes in memory is what is there, not what the pieces have beside it.
const KEEP: usize = 16 * PIECE;

/// These cells and the cubes that they lie in.
fn around(cells: impl Iterator<Item = CellKey>) -> BTreeSet<CellKey> {
    let mut out = BTreeSet::new();
    for mut c in cells {
        while out.insert(c) && c.level < MAX_LEVEL {
            c = c.parent();
        }
    }
    out
}

/// The kinds of keys, their first byte.
pub(super) mod kind {
    /// A cell's path and a thing in it.
    pub const CELL: u8 = 1;
    /// A cell's path: how many things are in it.
    pub const COUNT: u8 = 2;
    /// A thing that has no place.
    pub const LOOSE: u8 = 3;
    /// An object's number: [`super::Known`].
    pub const OBJECT: u8 = 4;
    /// A thing and one of its parts.
    pub const PART: u8 = 5;
    /// A pile's least number: its piece.
    pub const PILE: u8 = 6;
    /// A blob's hash: its piece.
    pub const BLOB: u8 = 7;
    /// A script: its piece.
    pub const SCRIPT: u8 = 8;
    /// An object's id: its number.
    pub const ID: u8 = 9;
    /// A removed object's id: the piece that says so.
    pub const GONE: u8 = 10;
    /// A cell's path: until when time ran in it ([`super::super::Note`]).
    pub const STOOD: u8 = 11;
    /// The piece that says what the domain as a whole has ([`super::super::Wide`]).
    pub const WIDE: u8 = 12;
    /// An object's number: the least one in its pile. It may be out of date, which that pile shows.
    pub const IN_PILE: u8 = 13;
    /// An object's number: since when it isn't sure ([`super::super::Unsure`]).
    pub const UNSURE: u8 = 14;
    /// A cell's path: since when something of it isn't, and the cell.
    pub const UNSURE_CELL: u8 = 15;
    /// A thing and one that hangs below it: which of its parts that one hangs on.
    pub const UNDER: u8 = 16;
    /// The id of an object that was deleted while others may have hung on it: its row ([`crate::freed`]).
    pub const FREED: u8 = 17;
    /// A thing's number: since when its cell is without it ([`super::super::Unsure::absent`]).
    pub const ABSENT: u8 = 18;
}

/// Where an object belongs in the world ([`crate::places`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stand {
    /// It is a thing in this cell,
    In(CellKey),
    /// one that hangs below the thing with this number, on that one's part `on`, and goes where that goes,
    On { cell: CellKey, thing: u64, on: u64 },
    /// one that has no place, which whoever reads anything reads too,
    Loose,
    /// or a part of the thing with this number.
    PartOf(u64),
}

/// A cell's path from the largest cube down, a digit from 1 to 8 for each level and a 0 at its end, two in a byte. So a
/// cube's path without its end is the beginning of all that lies in it, and a cell stands before those in it.
pub(super) fn path(c: &CellKey) -> Vec<u8> {
    let digits = (c.level..=MAX_LEVEL).rev().map(|l| {
        let up = (l - c.level) as u32;
        (0..3).fold(1, |d, a| d + ((((c.c[a] >> up.min(127)) & 1) as u8) << a))
    });
    let mut out = Vec::with_capacity(33);
    let mut half = None;
    for d in digits.chain([0]) {
        match half.take() {
            Some(h) => out.push(h << 4 | d),
            None => half = Some(d),
        }
    }
    out.extend(half.map(|h| h << 4));
    out
}

/// The cell with this [`path`].
fn cell_at(path: &[u8]) -> Done<CellKey> {
    let digits = path.iter().flat_map(|b| [b >> 4, b & 15]).take_while(|d| *d > 0);
    let mut cell: Option<CellKey> = None;
    for d in digits {
        let d = d.checked_sub(1).filter(|d| *d < 8).ok_or(TableError::Bad)?;
        let bit = [0, 1, 2].map(|a| i128::from((d >> a) & 1));
        cell = Some(match cell {
            // The space's middle is a corner of the largest cubes: a set bit is the side below 0.
            None => CellKey { level: MAX_LEVEL, c: bit.map(|b| -b) },
            Some(up) if up.level > MIN_LEVEL => {
                CellKey { level: up.level - 1, c: [0, 1, 2].map(|a| up.c[a] * 2 + bit[a]) }
            }
            Some(_) => return Err(TableError::Bad),
        });
    }
    cell.filter(|c| self::path(c) == path).ok_or(TableError::Bad)
}

/// The keys of `kind` that start with the path of `c`, those of the cells in it too.
pub(super) fn within(kind: u8, c: &CellKey) -> (Vec<u8>, Vec<u8>) {
    let mut from = [&[kind][..], &path(c)].concat();
    let mut to = from.clone();
    let last = to.len() - 1;
    if to[last] == 0 {
        // The end has a byte to itself: the digit before it is a low half.
        from.pop();
        to.pop();
        to[last - 1] += 1;
    } else {
        to[last] += 0x10;
        // Its digit is a high half with the end behind it, which all in it have a digit for.
    }
    (from, to)
}

/// The keys of `kind` that start with the path of a cell in `c`, not those of `c` itself: that one's come before them.
fn inside(kind: u8, c: &CellKey) -> Stretch {
    (past(&key(kind, &[&path(c)])), within(kind, c).1)
}

/// What the table lists of `c` alone. A path has an end of its own, so no other cell's starts with it.
fn of_cell(c: &CellKey) -> [Stretch; 2] {
    [kind::CELL, kind::COUNT].map(|k| all_of(key(k, &[&path(c)])))
}

/// The largest cubes, in which everything lies.
pub(super) fn top_cubes() -> [CellKey; 8] {
    std::array::from_fn(|k| CellKey { level: MAX_LEVEL, c: std::array::from_fn(|a| -((k as i128 >> a) & 1)) })
}

/// The eight cells one level below `c`; none below the smallest.
pub(super) fn eight(c: &CellKey) -> impl Iterator<Item = CellKey> + use<> {
    let CellKey { level, c } = *c;
    let all = (0..if level > MIN_LEVEL { 8i128 } else { 0 }).map(move |n| [n & 1, n >> 1 & 1, n >> 2]);
    all.map(move |n| CellKey { level: level - 1, c: std::array::from_fn(|a| 2 * c[a] + n[a]) })
}

pub(super) fn key(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut k = vec![kind];
    parts.iter().for_each(|p| k.extend_from_slice(p));
    k
}

fn numbered(kind: u8, n: u64) -> Vec<u8> {
    key(kind, &[&n.to_be_bytes()])
}

fn by_id(kind: u8, id: ObjectId) -> Vec<u8> {
    key(kind, &[&id.to_u128().to_be_bytes()])
}

fn last_number(key: &[u8]) -> Done<u64> {
    key.last_chunk().map(|n| u64::from_be_bytes(*n)).ok_or(TableError::Bad)
}

fn number(v: &[u8]) -> Done<u64> {
    v.try_into().map(u64::from_le_bytes).map_err(|_| TableError::Bad)
}

/// The keys that start with `from`: those before this one.
fn past(from: &[u8]) -> Vec<u8> {
    let mut to = from.to_vec();
    while to.pop_if(|b| *b == u8::MAX).is_some() {}
    if let Some(b) = to.last_mut() {
        *b += 1;
    }
    to
}

/// [`Known::stand`] of an object that is gone, but for the place of what hangs on it ([`super::Entry::only_place`]).
const ONLY_PLACE: [u8; 1] = [4];

/// What the table has of an object.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Known {
    /// Where the piece with its newest version starts.
    piece: u64,
    id: ObjectId,
    /// [`Stand`], a cell by its path.
    stand: Vec<u8>,
}

impl Known {
    fn stand(s: &Stand) -> Vec<u8> {
        match s {
            Stand::In(c) => key(0, &[&path(c)]),
            Stand::On { cell, thing, on } => key(3, &[&thing.to_be_bytes(), &on.to_be_bytes(), &path(cell)]),
            Stand::Loose => vec![1],
            Stand::PartOf(t) => numbered(2, *t),
        }
    }

    fn encode(&self) -> Vec<u8> {
        [&self.piece.to_le_bytes()[..], &self.id.to_u128().to_le_bytes(), &self.stand].concat()
    }

    fn decode(b: &[u8]) -> Done<Known> {
        let known = b.split_first_chunk().and_then(|(piece, b)| {
            let (id, stand) = b.split_first_chunk()?;
            Some(Known {
                piece: u64::from_le_bytes(*piece),
                id: ObjectId::from_u128(u128::from_le_bytes(*id)),
                stand: stand.to_vec(),
            })
        });
        known.ok_or(TableError::Bad)
    }

    /// The key that lists object `n` where it stands. None for one that is only there for the place of others.
    fn listed(&self, n: u64) -> Option<Vec<u8>> {
        Some(match (self.cell(), self.stand.split_first()) {
            (Some(path), _) => key(kind::CELL, &[path, &n.to_be_bytes()]),
            (None, Some((2, thing))) => key(kind::PART, &[thing, &n.to_be_bytes()]),
            _ if self.only_place() => return None,
            _ => numbered(kind::LOOSE, n),
        })
    }

    fn only_place(&self) -> bool {
        self.stand == ONLY_PLACE
    }

    /// The path of the cell it is a thing in.
    fn cell(&self) -> Option<&[u8]> {
        match self.stand.split_first()? {
            (0, path) => Some(path),
            (3, at) => at.get(16..),
            _ => None,
        }
    }

    /// The key that lists object `n` with the thing it hangs below, if it is one that does, and what it hangs on.
    fn under(&self, n: u64) -> Option<(Vec<u8>, Vec<u8>)> {
        let (thing, rest) = self.stand.strip_prefix(&[3])?.split_first_chunk::<8>()?;
        let on = u64::from_be_bytes(*rest.first_chunk()?);
        Some((key(kind::UNDER, &[thing, &n.to_be_bytes()]), on.to_le_bytes().to_vec()))
    }
}

/// What was saved since the table was last written, and where in the file.
#[derive(Clone, Debug, Default)]
pub struct Since {
    put: BTreeMap<u64, (u64, ObjectId)>,
    gone: BTreeMap<u64, u64>,
    /// Those of `put` that are only there for their place.
    left: BTreeSet<u64>,
    /// The ids of those that were made and removed since: the table never had them.
    never_listed: BTreeMap<ObjectId, u64>,
    piles: BTreeMap<u64, Option<(u64, Vec<u64>)>>,
    blobs: BTreeMap<[u8; 32], u64>,
    scripts: BTreeMap<AssetId, Option<u64>>,
    steps: Option<u64>,
    wide: Option<u64>,
    stood: Vec<Note>,
    unsure: BTreeMap<u64, Option<u64>>,
    unsure_cells: BTreeMap<CellKey, Option<u64>>,
    absent: BTreeMap<u64, Option<u64>>,
    freed: BTreeMap<ObjectId, Option<(u64, crate::freed::Whose)>>,
    next: u64,
    /// How many bytes that was.
    bytes: u64,
    /// One of the saves was [`super::Change::elsewhere`].
    elsewhere: bool,
}

impl Since {
    /// Takes in saves that were just written at `at`: `bytes` are whole pieces.
    pub fn take(&mut self, bytes: &[u8], at: u64) -> Done<()> {
        let mut from = 0;
        while from < bytes.len() {
            let p = piece(bytes, from).ok_or(TableError::Bad)?;
            self.piece(p.held().map_err(|_| TableError::Bad)?, at + from as u64);
            from = p.end;
        }
        self.bytes += bytes.len() as u64;
        Ok(())
    }

    fn piece(&mut self, h: Held, at: u64) {
        let c = h.change;
        self.elsewhere |= c.elsewhere;
        for g in c.gone {
            if let Some((_, id)) = self.put.remove(&g).filter(|(_, id)| !id.is_none()) {
                self.never_listed.insert(id, at);
            }
            self.gone.insert(g, at);
            self.left.remove(&g);
        }
        for (n, e) in c.put {
            self.gone.remove(&n);
            self.never_listed.remove(&e.id);
            self.put.insert(n, (at, e.id));
            if e.only_place {
                self.left.insert(n);
            } else {
                self.left.remove(&n);
            }
        }
        self.piles.extend(c.piles_gone.into_iter().map(|g| (g, None)));
        self.piles.extend(c.piles.into_iter().filter_map(|p| Some((p.least()?, Some((at, p.members))))));
        self.blobs.extend(c.blobs.iter().map(|b| (crate::components::BlobRef::of(b).hash, at)));
        self.scripts.extend(c.scripts_gone.into_iter().map(|a| (a, None)));
        self.scripts.extend(c.scripts.into_iter().map(|k| (k.script.asset, Some(at))));
        self.steps = c.steps.or(self.steps);
        self.wide = c.wide.map(|_| at).or(self.wide);
        self.stood.extend(c.stood);
        self.unsure.extend(c.unsure);
        self.unsure_cells.extend(c.unsure_cells);
        self.absent.extend(c.absent);
        self.freed.extend(c.freed);
        self.next = self.next.max(h.next);
    }

    /// Whether only a table can say where some of the objects are now.
    pub fn elsewhere(&self) -> bool {
        self.elsewhere
    }

    /// Whether the table should be written again by now.
    pub fn due(&self) -> bool {
        self.bytes >= BEHIND
    }

    /// What the file `src`, `len` bytes long, holds behind its newest table, or all of it if it has none; `at` is its end.
    pub fn of(src: &dyn Bytes, len: u64, at: &At) -> Done<Since> {
        let from = match at.table.ok_or(TableError::Bad)? {
            0 => HEADER as u64,
            t => record_at(src, t)?.2,
        };
        let mut since = Since::default();
        since.take(&src.bytes(from, usize::try_from(len - from).map_err(|_| TableError::Bad)?)?, from)?;
        Ok(since)
    }

    /// The objects whose [`Stand`] [`update`] has to be told.
    pub fn objects(&self) -> impl Iterator<Item = u64> + '_ {
        self.put.keys().copied()
    }
}

/// The end of a table's last piece: what is known of the home beside the table itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Record {
    /// Where in the file its piece starts, by [`Written::seal`]. A table in a copy of the file, kept as a picture in it, says
    /// another place, and what it leads to is older than what the file has.
    pub(super) here: u64,
    pub(super) root: Option<Root>,
    pub(super) next: u64,
    pub(super) steps: u64,
    pub(super) objects: u64,
    /// How much of the home counted, in bytes, when all of it was gone over last ([`super::clear`]), and how long it was then.
    pub(super) live: u64,
    pub(super) live_at: u64,
}

const RECORD: usize = 2 + 2 + 1 + ROOT + 48;

impl Record {
    fn encode(&self) -> Vec<u8> {
        let mut b = [FORM.to_le_bytes(), RULES.to_le_bytes()].concat();
        b.push(u8::from(self.root.is_some()));
        b.extend(self.root.map_or(vec![0; ROOT], Root::to_bytes));
        [self.next, self.steps, self.objects, self.live, self.live_at, self.here]
            .iter()
            .for_each(|n| b.extend_from_slice(&n.to_le_bytes()));
        b
    }

    fn decode(b: &[u8]) -> Option<Record> {
        let b: &[u8; RECORD] = b.last_chunk()?;
        let (form, b) = b.split_first_chunk()?;
        let (rules, b) = b.split_first_chunk()?;
        let (has, b) = b.split_first()?;
        let (root, b) = b.split_at_checked(ROOT)?;
        let root = match has {
            0 => None,
            _ => Some(Root::from(root)?),
        };
        let n = |i: usize| Some(u64::from_le_bytes(b.get(8 * i..8 * i + 8)?.try_into().ok()?));
        let mine = [*form, *rules].map(u16::from_le_bytes) == [FORM, RULES];
        let (live, live_at, here) = (n(3)?, n(4)?, n(5)?);
        mine.then_some(Record { root, next: n(0)?, steps: n(1)?, objects: n(2)?, live, live_at, here })
    }
}

type Found = BTreeMap<Vec<u8>, Vec<u8>>;

/// What the table has under `keys`, whatever their order.
fn look_up(src: &dyn Bytes, root: Option<Root>, keys: impl IntoIterator<Item = Vec<u8>>) -> Done<Found> {
    look_in(src, root, keys.into_iter().map(table::only))
}

/// What the table has in `wants`, whatever their order. Two of them are the same, or one lies in the other, or they are apart.
fn look_in(src: &dyn Bytes, root: Option<Root>, wants: impl IntoIterator<Item = Stretch>) -> Done<Found> {
    let mut wants: Vec<Stretch> = wants.into_iter().collect();
    wants.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    wants.dedup_by(|w, before| w.0 < before.1);
    let mut out = Found::new();
    table::ranges(src, root, &wants, &mut |k, v| drop(out.insert(k.to_vec(), v.to_vec())))?;
    Ok(out)
}

/// Keys whose values are places of pieces, in the order of those.
fn by_piece(found: Found) -> Done<Vec<(u64, Vec<u8>)>> {
    let mut all = found.into_iter().map(|(k, v)| Ok((number(&v)?, k))).collect::<Done<Vec<_>>>()?;
    all.sort_unstable();
    Ok(all)
}

/// The keys that start with `from`.
fn all_of(from: Vec<u8>) -> Stretch {
    let to = past(&from);
    (from, to)
}

/// The piece that starts at `at`: its bytes, for [`piece`].
pub(super) fn piece_at(src: &dyn Bytes, at: u64) -> Done<Vec<u8>> {
    let head = src.bytes(at, HEAD)?;
    let len: [u8; 8] = *head.last_chunk().ok_or(TableError::Bad)?;
    let len = usize::try_from(u64::from_le_bytes(len)).ok().and_then(|l| l.checked_add(HEAD));
    Ok(src.bytes(at, len.ok_or(TableError::Bad)?)?)
}

pub(super) fn record_at(src: &dyn Bytes, at: u64) -> Done<(Record, At, u64)> {
    let b = piece_at(src, at)?;
    let p = piece(&b, 0).filter(|p| p.flags & TABLE != 0 && p.flags & END != 0).ok_or(TableError::Bad)?;
    let record = Record::decode(p.payload).filter(|r| r.here == at).ok_or(TableError::Bad)?;
    Ok((record, p.after(at), at + p.end as u64))
}

/// The pieces of the table brought up to date, to be added to the file `src`, whose length is `len` and where `at` stands;
/// `at` is moved on behind them. `stand` says where each object belongs: all of [`Since::objects`], and those that belong
/// elsewhere now without having been saved, such as what hangs below something that moved. Those must be here at the save that
/// moves them ([`super::Change::elsewhere`]), or whoever reads the file between the two looks for them in the old place. With them goes the last
/// piece's [`Tail`].
pub fn update(
    src: &dyn Bytes,
    len: u64,
    at: &mut At,
    since: &Since,
    stand: &BTreeMap<u64, Stand>,
    time: i64,
) -> Done<(Vec<u8>, Tail)> {
    // A new file has nothing old in it.
    let first = at.table == Some(0);
    let old = match at.table {
        None => return Err(TableError::Bad),
        Some(0) => Record::default(),
        Some(t) => record_at(src, t)?.0,
    };
    let mut edits: BTreeMap<Vec<u8>, Option<Vec<u8>>> = BTreeMap::new();
    let mut counts: BTreeMap<Vec<u8>, i64> = BTreeMap::new();
    let mut objects = old.objects as i64;
    let numbers: BTreeSet<u64> = since.put.keys().chain(since.gone.keys()).chain(stand.keys()).copied().collect();
    let had = look_up(src, old.root, numbers.iter().map(|n| numbered(kind::OBJECT, *n)))?;
    // Taking out first: what one object leaves another may have by now.
    let mut puts = Vec::new();
    for n in numbers {
        let was = had.get(&numbered(kind::OBJECT, n)).map(|v| Known::decode(v)).transpose()?;
        let saved = since.put.get(&n);
        let now = if since.gone.contains_key(&n) || (saved.is_none() && was.is_none()) {
            None
        } else {
            let left = since.left.contains(&n).then(|| ONLY_PLACE.to_vec());
            let at = left.or(stand.get(&n).map(Known::stand)).or(was.as_ref().map(|w| w.stand.clone()));
            let (piece, id) = saved.copied().or(was.as_ref().map(|w| (w.piece, w.id))).ok_or(TableError::Bad)?;
            Some(Known { piece, id, stand: at.ok_or(TableError::Bad)? })
        };
        if was == now {
            continue;
        }
        if let Some(w) = &was {
            objects -= i64::from(!w.only_place());
            edits.extend(w.listed(n).map(|k| (k, None)));
            edits.extend(w.under(n).map(|(k, _)| (k, None)));
            edits.insert(by_id(kind::ID, w.id), None);
            w.cell().into_iter().for_each(|c| *counts.entry(c.to_vec()).or_default() -= 1);
        }
        if now.as_ref().is_none_or(Known::only_place) {
            edits.insert(numbered(kind::OBJECT, n), None);
            edits.insert(numbered(kind::IN_PILE, n), None);
            edits.insert(numbered(kind::UNSURE, n), None);
            edits.insert(numbered(kind::ABSENT, n), None);
            let by = since.gone.get(&n).copied().or(now.as_ref().map(|k| k.piece));
            if let (Some(w), Some(p)) = (was.filter(|w| !w.id.is_none()), by) {
                edits.insert(by_id(kind::GONE, w.id), Some(p.to_le_bytes().to_vec()));
            }
        }
        puts.extend(now.map(|k| (n, k)));
    }
    for (id, p) in &since.never_listed {
        edits.insert(by_id(kind::GONE, *id), Some(p.to_le_bytes().to_vec()));
    }
    for (n, k) in puts {
        objects += i64::from(!k.only_place());
        k.cell().into_iter().for_each(|c| *counts.entry(c.to_vec()).or_default() += 1);
        edits.extend(k.listed(n).map(|k| (k, Some(Vec::new()))));
        edits.extend(k.under(n).map(|(k, on)| (k, Some(on))));
        if !k.id.is_none() {
            edits.insert(by_id(kind::ID, k.id), Some(n.to_le_bytes().to_vec()));
            edits.insert(by_id(kind::GONE, k.id), None);
        }
        edits.insert(numbered(kind::OBJECT, n), Some(k.encode()));
    }
    let had = look_up(src, old.root, counts.keys().map(|c| key(kind::COUNT, &[c])))?;
    for (c, by) in counts {
        let k = key(kind::COUNT, &[&c]);
        let was = had.get(&k).map_or(Ok(0), |v| number(v))?;
        let now = was.checked_add_signed(by).ok_or(TableError::Bad)?;
        edits.insert(k, (now > 0).then(|| now.to_le_bytes().to_vec()));
    }
    let place = |p: &Option<u64>| p.map(|p| p.to_le_bytes().to_vec());
    for (n, p) in &since.piles {
        edits.insert(numbered(kind::PILE, *n), place(&p.as_ref().map(|p| p.0)));
        let members = p.iter().flat_map(|p| &p.1);
        edits.extend(members.map(|m| (numbered(kind::IN_PILE, *m), Some(n.to_le_bytes().to_vec()))));
    }
    edits.extend(since.blobs.iter().map(|(h, p)| (key(kind::BLOB, &[h]), place(&Some(*p)))));
    edits.extend(since.scripts.iter().map(|(a, p)| (key(kind::SCRIPT, &[a]), place(p))));
    edits.extend(since.wide.map(|p| (vec![kind::WIDE], Some(p.to_le_bytes().to_vec()))));
    edits.extend(since.freed.iter().map(|(x, r)| (by_id(kind::FREED, *x), r.map(crate::freed::row))));
    let sure = |n: &u64| since.gone.contains_key(n) || since.left.contains(n);
    edits.extend(since.unsure.iter().filter(|(n, _)| !sure(n)).map(|(n, s)| (numbered(kind::UNSURE, *n), place(s))));
    edits.extend(since.absent.iter().filter(|(n, _)| !sure(n)).map(|(n, s)| (numbered(kind::ABSENT, *n), place(s))));
    for (c, s) in &since.unsure_cells {
        let v = s.map(|s| [&s.to_le_bytes()[..], &cell_bytes(c)].concat());
        edits.insert(key(kind::UNSURE_CELL, &[&path(c)]), v);
    }
    for n in &since.stood {
        if n.within {
            // It stands for all in it.
            let (from, to) = within(kind::STOOD, &n.cell);
            edits.retain(|k, _| *k < from || *k >= to);
            let old = look_in(src, old.root, [(from, to)])?;
            edits.extend(old.into_keys().map(|k| (k, None)));
        }
        edits.insert(n.key(), Some(n.to_bytes().to_vec()));
    }

    let edits: Vec<Edit> = edits.into_iter().collect();
    let new = Written::new(src, len);
    let root = table::edit(src, old.root, &edits, &mut |node| new.put(node))?;
    let record = Record {
        here: 0,
        root,
        next: old.next.max(since.next),
        steps: since.steps.unwrap_or(old.steps),
        objects: u64::try_from(objects).map_err(|_| TableError::Bad)?,
        live: if first { len } else { old.live },
        live_at: if first { len } else { old.live_at },
    };
    new.seal(at, &record, time)
}

/// The keys that list these blobs, to be taken out.
pub(super) fn blob_keys(hashes: &[[u8; 32]]) -> Vec<Edit> {
    let hashes: BTreeSet<&[u8; 32]> = hashes.iter().collect();
    hashes.into_iter().map(|h| (key(kind::BLOB, &[h]), None)).collect()
}

/// Nodes of a table that are written behind the file `src`, which is `len` bytes long: that file with them, for whoever
/// goes on changing the same table.
pub(super) struct Written<'a> {
    src: &'a dyn Bytes,
    all: RefCell<Parts>,
}

struct Parts {
    /// What goes into each of the pieces, and where the last of them starts.
    of: Vec<Vec<u8>>,
    start: u64,
    len: u64,
    /// The nodes by their places.
    nodes: BTreeMap<u64, (usize, usize)>,
}

impl<'a> Written<'a> {
    pub(super) fn new(src: &'a dyn Bytes, len: u64) -> Written<'a> {
        let all = Parts { of: vec![Vec::new()], start: len, len, nodes: BTreeMap::new() };
        Written { src, all: RefCell::new(all) }
    }

    /// Adds a node and gives its place in the file, which follows from the piece it goes into.
    pub(super) fn put(&self, node: Vec<u8>) -> u64 {
        const BEFORE: usize = HEAD + LEADS;
        let all = &mut *self.all.borrow_mut();
        let full = all.of.last().map(Vec::len).filter(|n| *n >= PIECE);
        if let Some(n) = full {
            all.start += (BEFORE + n) as u64;
            all.of.push(Vec::new());
        }
        let k = all.of.len() - 1;
        let from = all.of[k].len();
        let at = all.start + (BEFORE + from) as u64;
        all.of[k].extend(node);
        all.nodes.insert(at, (k, from));
        at
    }

    /// The pieces, with the table's `record` at their end; `at` is moved on behind them.
    pub(super) fn seal(self, at: &mut At, record: &Record, time: i64) -> Done<(Vec<u8>, Tail)> {
        let Parts { mut of, start, len, .. } = self.all.into_inner();
        let last = of.len() - 1;
        of[last].extend(Record { here: start, ..*record }.encode());
        let (mut out, mut tail) = (Vec::new(), None);
        for (k, p) in of.iter().enumerate() {
            let flags = TABLE | if k == 0 { START } else { 0 } | if k == last { END } else { 0 };
            let from = out.len();
            seal(&mut out, at, TABLES, flags, time, p);
            let hash = std::array::from_fn(|i| out[from + MARK.len() + i]);
            tail = Some(Tail { from: len as usize + from, hash });
        }
        at.table = Some(start);
        Ok((out, tail.ok_or(TableError::Bad)?))
    }
}

impl Bytes for Written<'_> {
    fn bytes(&self, at: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let all = self.all.borrow();
        if at < all.len {
            return self.src.bytes(at, len);
        }
        let node = all.nodes.get(&at).and_then(|(k, from)| all.of[*k].get(*from..from.checked_add(len)?));
        node.map(<[u8]>::to_vec).ok_or_else(|| std::io::ErrorKind::UnexpectedEof.into())
    }
}

/// Which cell the table lists each thing in, by its path; `None` for one without a place.
type Listed = BTreeMap<u64, Option<Vec<u8>>>;

/// The part of a home that was asked for. What comes and goes together ([`crate::together`]) is there together, wherever it lies, as a part
/// of a running world has it ([`World::units`](crate::World::units)). What is above that is there for its place alone, without what else
/// hangs below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// Its objects, with those they hang below and the bytes they name; all scripts. A link that leads out of it is the id of
    /// what it leads to ([`State::part_content`]).
    pub state: State,
    /// The things in the cells that were asked for, and those without a place.
    pub things: BTreeSet<u64>,
    /// The cells asked for one by one ([`ByPlace::near_in`]) in which something smaller lies by the last table, whether it came
    /// along or not.
    pub smaller: BTreeSet<CellKey>,
    /// The things of which not all parts came, since only what hangs above something else is here, each with the level of the
    /// cell it lies in ([`World::alone`](crate::World::alone)).
    pub alone: BTreeMap<ObjectId, i32>,
}

/// What became unsure or sure since the table: objects, cells, and things their cell is without. `None`: not any more.
type Unsure = (BTreeMap<u64, Option<u64>>, BTreeMap<CellKey, Option<u64>>, BTreeMap<u64, Option<u64>>);

/// A home's file, of which places can be read.
pub struct ByPlace<'a> {
    src: &'a dyn Bytes,
    record: Record,
    /// What was saved after the table.
    fresh: State,
    gone: BTreeSet<u64>,
    /// What was saved since of [`State::freed`].
    fresh_freed: BTreeMap<ObjectId, Option<(u64, crate::freed::Whose)>>,
    /// The ids of those that came and went since.
    came_and_went: BTreeSet<ObjectId>,
    piles_gone: BTreeSet<u64>,
    /// The pile each object is in, by the least number in that, of the piles saved after the table.
    pile_of: HashMap<u64, u64>,
    fresh_unsure: Unsure,
    scripts_gone: BTreeSet<AssetId>,
    pieces: HashMap<u64, Rc<Held>>,
    /// How long those are in the file.
    kept: usize,
    /// How much of the file may still be read for one place: a file that asks for more is nonsense.
    left: u64,
    len: u64,
    /// The hashes of the pieces after the table.
    since: Vec<[u8; 32]>,
    end: (At, u64, Tail),
}

impl<'a> ByPlace<'a> {
    /// Opens the file `src`, `len` bytes long: reads its end, and nothing else of it but the last table's own record. The save
    /// it ends with is the one [`super::read`] would find.
    pub fn open(src: &'a dyn Bytes, len: u64) -> Done<ByPlace<'a>> {
        let head = src.bytes(0, NAMED)?;
        let file = file_of(&head).filter(|_| version(&head) == Some(TABLES)).ok_or(TableError::Bad)?;
        ByPlace::open_from(src, Begin::default(), len, file)
    }

    /// The same for a file whose beginning went ([`super::clear`]): the home `file` from `begin` on, up to `len`.
    pub fn open_from(src: &'a dyn Bytes, begin: Begin, len: u64, file: [u8; 16]) -> Done<ByPlace<'a>> {
        let (last, table) = end_of(src, begin.at, len, file)?;
        let (record, mut at, end) = record_at(src, table)?;
        let tabled = at;
        if at.file != file || end > len {
            return Err(TableError::Bad);
        }
        // What was saved since, read forwards. It has to end with the save that was found from the back: else that was
        // something in a picture, or there is damage in between.
        let rest = src.bytes(end, usize::try_from(len - end).map_err(|_| TableError::Bad)?)?;
        let mut all: Vec<Piece<'_>> = Vec::new();
        while let Some(p) = piece(&rest, all.last().map_or(0, |p| p.end)) {
            if !at.is(&p.at) || p.version != TABLES || p.flags & (BASE | TABLE) != 0 || p.at.table != Some(table) {
                return Err(TableError::Bad);
            }
            at.seq += 1;
            all.push(p);
        }
        all.truncate(all.iter().rposition(|p| p.flags & END != 0).map_or(0, |k| k + 1));
        if all.last().map_or(table, |p| end + p.start as u64) != last {
            return Err(TableError::Bad);
        }
        let tail = match all.last() {
            Some(p) => (p.after(end), end + p.end as u64, Tail { from: end as usize + p.start, hash: p.hash }),
            None => {
                let hash = src.bytes(table + MARK.len() as u64, 32)?.try_into().map_err(|_| TableError::Bad)?;
                (tabled, end, Tail { from: table as usize, hash })
            }
        };
        if begin.at > tail.0.begin {
            return Err(TableError::Bad);
        }
        let mut out = ByPlace {
            since: all.iter().map(|p| p.hash).collect(),
            end: tail,
            src,
            record,
            fresh: State { next: record.next, steps: record.steps, ..State::default() },
            gone: BTreeSet::new(),
            came_and_went: BTreeSet::new(),
            piles_gone: BTreeSet::new(),
            pile_of: HashMap::new(),
            fresh_unsure: Default::default(),
            fresh_freed: BTreeMap::new(),
            scripts_gone: BTreeSet::new(),
            pieces: HashMap::new(),
            kept: 0,
            left: 2 * len,
            len,
        };
        for p in &all {
            let Held { next, change, unread, .. } = p.held().map_err(|_| TableError::Bad)?;
            if change.elsewhere {
                return Err(TableError::Bad);
            }
            out.fresh.unread.extend(unread);
            let of_fresh = change.gone.iter().filter_map(|n| out.fresh.objects.get(n)).map(|e| e.id);
            out.came_and_went.extend(of_fresh.filter(|id| !id.is_none()));
            for e in change.put.values().filter(|e| !e.only_place) {
                out.came_and_went.remove(&e.id);
            }
            out.gone.extend(&change.gone);
            out.gone.retain(|n| !change.put.contains_key(n));
            out.piles_gone.extend(&change.piles_gone);
            out.fresh_unsure.0.extend(&change.unsure);
            out.fresh_unsure.1.extend(&change.unsure_cells);
            out.fresh_unsure.2.extend(&change.absent);
            out.fresh_freed.extend(&change.freed);
            out.scripts_gone.extend(&change.scripts_gone);
            out.scripts_gone.retain(|a| change.scripts.iter().all(|k| k.script.asset != *a));
            out.fresh.apply(change, next);
        }
        let of = out.fresh.piles.iter().flat_map(|(k, p)| p.members.iter().map(|m| (*m, *k)));
        out.pile_of = of.collect();
        Ok(out)
    }

    /// Where the home begins, as its last save says.
    pub fn begin(&self) -> u64 {
        self.end.0.begin
    }

    /// Whether nothing was saved since the table.
    pub fn is_tabled(&self) -> bool {
        self.since.is_empty()
    }

    /// How many objects the home had at its last table.
    pub fn objects(&self) -> u64 {
        self.record.objects
    }

    fn look_up(&self, keys: impl IntoIterator<Item = Vec<u8>>) -> Done<Found> {
        look_up(self.src, self.record.root, keys)
    }

    fn look_in(&self, wants: impl IntoIterator<Item = Stretch>) -> Done<Found> {
        look_in(self.src, self.record.root, wants)
    }

    fn held(&mut self, at: u64) -> Done<Rc<Held>> {
        if let Some(h) = self.pieces.get(&at) {
            return Ok(h.clone());
        }
        let b = piece_at(self.src, at)?;
        self.left = self.left.checked_sub(b.len() as u64).ok_or(TableError::Bad)?;
        let h = piece(&b, 0).filter(|p| p.version == TABLES && p.flags & TABLE == 0).and_then(|p| p.held().ok());
        let h = Rc::new(h.ok_or(TableError::Bad)?);
        if self.kept + b.len() > KEEP {
            (self.pieces, self.kept) = (HashMap::new(), 0);
        }
        self.kept += b.len();
        self.pieces.insert(at, h.clone());
        Ok(h)
    }

    /// Where the object with this id is: its number and, by the table, whether it is there. `None`: the home never had it as
    /// far as the table says; `Some(None)`: it was removed.
    pub fn find(&self, id: ObjectId) -> Done<Option<Option<u64>>> {
        if let Some((n, _)) = self.fresh.objects.iter().find(|(_, e)| e.id == id) {
            return Ok(Some(Some(*n)));
        }
        if self.came_and_went.contains(&id) {
            return Ok(Some(None));
        }
        let (there, gone) = (by_id(kind::ID, id), by_id(kind::GONE, id));
        let had = self.look_up([there.clone(), gone.clone()])?;
        if let Some(v) = had.get(&there) {
            let n = number(v)?;
            // Of one that only its place is left of since the table, nothing else is.
            let gone = self.gone.contains(&n) || self.fresh.left.contains_key(&n);
            return Ok(Some((!gone).then_some(n)));
        }
        Ok(had.get(&gone).map(|_| None))
    }

    /// All that lies in the cubes `cells`, what is larger and reaches there, and what has no place; and whatever was saved
    /// since the table, wherever it is. What is in a pile brings the pile, with all in it and what it rests on, wherever that
    /// lies: none of it could stand by itself.
    pub fn near(&mut self, cells: &[CellKey]) -> Done<Part> {
        let mut wants = vec![all_of(vec![kind::LOOSE])];
        let mut above: BTreeSet<CellKey> = BTreeSet::new();
        for c in cells {
            wants.extend([kind::CELL, kind::COUNT].map(|k| within(k, c)));
            let mut up = *c;
            while up.level < MAX_LEVEL && above.insert(up.parent()) {
                up = up.parent();
            }
        }
        wants.extend(above.iter().flat_map(of_cell));
        self.gather(wants, cells, &above, BTreeSet::new())
    }

    /// All that lies in some cells, for a player who has the larger ones already: `asks` are cubes, each alone or with every smaller
    /// cell in it that `holds` says yes to. What has no place isn't among it, and what was saved since the table is, wherever
    /// it lies. It costs the cells that hold anything, not how large the cubes are.
    pub fn near_in(&mut self, asks: &[(CellKey, bool)], holds: &dyn Fn(&CellKey) -> bool) -> Done<Part> {
        self.cells_in(asks, holds, Vec::new())
    }

    /// What a session of the domain begins with: everything in the cells that `holds` says yes to and in the largest ones, which
    /// are here everywhere ([`crate::walk::ALL_FROM`]), and what has no place.
    pub fn opening(&mut self, holds: &dyn Fn(&CellKey) -> bool) -> Done<Part> {
        let holds = |c: &CellKey| c.level >= ALL_FROM || holds(c);
        let mut part = self.cells_in(&top_cubes().map(|c| (c, true)), &holds, vec![all_of(vec![kind::LOOSE])])?;
        // A place that comes later goes by what the session knows by then.
        part.state.freed = self.freed()?;
        Ok(part)
    }

    /// All of [`State::freed`].
    pub fn freed(&self) -> Done<crate::freed::Freed> {
        let mut out = crate::freed::Freed::default();
        for (k, v) in self.look_in([all_of(vec![kind::FREED])])? {
            let id = k.last_chunk().map(|b| ObjectId::from_u128(u128::from_be_bytes(*b))).ok_or(TableError::Bad)?;
            out.insert(id, crate::freed::row_from(&v).ok_or(TableError::Bad)?);
        }
        for (x, row) in &self.fresh_freed {
            match row {
                Some(row) => _ = out.insert(*x, *row),
                None => _ = out.remove(x),
            }
        }
        Ok(out)
    }

    /// The notes of all cells ([`Stood`]), for a session that goes on writing them.
    pub fn all_stood(&self) -> Done<Stood> {
        self.stood(&top_cubes(), &BTreeSet::new())
    }

    /// Which of `cells` the file doesn't have as they are said to be, each with nothing smaller in it: another hash is known of it or none,
    /// or it is a guess in one of the two and not in the other. It reads what is noted of them, not what lies in them. Only of a file
    /// whose table is up to date ([`ByPlace::is_tabled`]).
    pub fn differs(&self, cells: &[CellIs]) -> Done<Vec<bool>> {
        let around = around(cells.iter().map(|c| c.cell));
        let notes = self.stood(&[], &around)?;
        let guesses = self.unsure(&BTreeMap::new(), &[], &around)?.cells;
        let held = self.look_up(cells.iter().map(|c| key(kind::COUNT, &[&path(&c.cell)])))?;
        let is = |c: &CellIs| {
            let holds = held.contains_key(&key(kind::COUNT, &[&path(&c.cell)]));
            // A cell of which not all could be stored has the same note as an empty one.
            let same = match notes.note(&c.cell).filter(|n| n.cell == c.cell) {
                Some(n) => n.of.hash == c.hash && (c.hash != Hash::ZERO || !holds),
                None => c.hash == Hash::ZERO && !holds,
            };
            !same || guesses.contains_key(&c.cell) == c.sure
        };
        Ok(cells.iter().map(is).collect())
    }

    /// The cells for which `holds` that hold anything, by the last table. It costs those, whatever else there is.
    pub fn held_in(&self, holds: &dyn Fn(&CellKey) -> bool) -> Done<Vec<CellKey>> {
        let (mut out, mut look) = (BTreeSet::new(), top_cubes().to_vec());
        while !look.is_empty() {
            let mut of: Vec<(Stretch, CellKey)> = look.iter().map(|c| (within(kind::COUNT, c), *c)).collect();
            of.sort();
            let (wants, cubes): (Vec<Stretch>, Vec<CellKey>) = of.into_iter().unzip();
            let any = table::any(self.src, self.record.root, &wants)?;
            let some: Vec<CellKey> = cubes.into_iter().zip(any).filter(|(_, any)| *any).map(|(c, _)| c).collect();
            look = some.iter().flat_map(eight).filter(|c| holds(c)).collect();
            out.extend(some);
        }
        let held = self.look_up(out.iter().map(|c| key(kind::COUNT, &[&path(c)])))?;
        out.retain(|c| holds(c) && held.contains_key(&key(kind::COUNT, &[&path(c)])));
        Ok(out.into_iter().collect())
    }

    fn cells_in(
        &mut self,
        asks: &[(CellKey, bool)],
        holds: &dyn Fn(&CellKey) -> bool,
        with: Vec<Stretch>,
    ) -> Done<Part> {
        let mut cells: BTreeSet<CellKey> = asks.iter().map(|a| a.0).collect();
        let mut smaller: BTreeSet<CellKey> = BTreeSet::new();
        let mut look = asks.to_vec();
        while !look.is_empty() {
            let mut of: Vec<(Stretch, (CellKey, bool))> =
                look.iter().map(|a| (inside(kind::COUNT, &a.0), *a)).collect();
            of.sort();
            let (wants, asks): (Vec<Stretch>, Vec<(CellKey, bool)>) = of.into_iter().unzip();
            look.clear();
            for ((c, within), any) in asks.into_iter().zip(table::any(self.src, self.record.root, &wants)?) {
                if any && smaller.insert(c) && within {
                    look.extend(eight(&c).filter(|c| holds(c)).map(|c| (c, true)));
                }
            }
            cells.extend(look.iter().map(|a| a.0));
        }
        let wants = with.into_iter().chain(cells.iter().flat_map(of_cell)).collect();
        // What is said of a larger cube can be about them too.
        for (c, _) in asks {
            let mut up = *c;
            while up.level < MAX_LEVEL && cells.insert(up.parent()) {
                up = up.parent();
            }
        }
        self.gather(wants, &[], &cells, smaller)
    }

    /// The part of the home with the things listed in `wants`, and what is known of `cells` with all in them and of those `above`.
    fn gather(
        &mut self,
        wants: Vec<Stretch>,
        cells: &[CellKey],
        above: &BTreeSet<CellKey>,
        smaller: BTreeSet<CellKey>,
    ) -> Done<Part> {
        self.left = 2 * self.len;
        let mut things: BTreeSet<u64> = BTreeSet::new();
        // Where the table lists each of them, as its own entry has to say too.
        let mut listed: Listed = Listed::new();
        let (mut there, mut said) = (BTreeMap::<Vec<u8>, u64>::new(), BTreeMap::new());
        for (k, v) in self.look_in(wants)? {
            if k[0] == kind::COUNT {
                said.insert(k[1..].to_vec(), number(&v)?);
                continue;
            }
            let (path, _) = k[1..].split_last_chunk::<8>().ok_or(TableError::Bad)?;
            let n = last_number(&k)?;
            let cell = (k[0] == kind::CELL).then(|| path.to_vec());
            if let Some(path) = &cell {
                *there.entry(path.clone()).or_default() += 1;
            }
            if !things.insert(n) || listed.insert(n, cell).is_some() {
                return Err(TableError::Bad);
            }
        }
        if there != said {
            return Err(TableError::Bad);
        }
        // What moved here since has its parts with it, though they weren't saved again.
        let mut wanted: BTreeSet<u64> = things.iter().chain(self.fresh.objects.keys()).copied().collect();
        let parts = self.look_in(wanted.iter().map(|t| all_of(numbered(kind::PART, *t))))?;
        for k in parts.keys() {
            wanted.insert(last_number(k)?);
        }
        things.retain(|n| !self.gone.contains(n));

        let mut out = State { next: self.fresh.next, steps: self.fresh.steps, ..State::default() };
        out.unread.clone_from(&self.fresh.unread);
        let (mut asked, mut units) = (BTreeSet::<u64>::new(), BTreeSet::new());
        while !wanted.is_empty() {
            asked.extend(&wanted);
            let mut new = wanted.clone();
            wanted.retain(|n| !out.objects.contains_key(n));
            self.read_objects(&mut out, wanted, &listed)?;
            new.retain(|n| out.objects.contains_key(n));
            let new = Vec::from_iter(new);
            wanted = self.piles(&mut out, &new)?;
            // What comes and goes as one is only of use as one. What is merely above it brings nothing else.
            let tops = new.iter().map(|n| unit_of(&out, *n)).filter(|top| units.insert(*top)).collect();
            wanted.extend(self.along(&mut out, tops)?);
            wanted.retain(|n| !asked.contains(n));
        }
        self.scripts(&mut out)?;
        self.blobs(&mut out)?;
        self.links_out(&mut out)?;
        out.wide = self.wide()?;
        out.stood = self.stood(cells, above)?;
        out.unsure = self.unsure(&out.objects, cells, above)?;
        let alone = self.alone(&out, &asked)?;
        Ok(Part { state: out, things, smaller, alone })
    }

    /// The things in `out` that have parts in the file which aren't there, by the table. `asked`: what came for itself, and so whole.
    /// It costs what is in `out`, not how many parts such a thing has.
    fn alone(&self, out: &State, asked: &BTreeSet<u64>) -> Done<BTreeMap<ObjectId, i32>> {
        let above = || out.objects.keys().filter(|n| !asked.contains(n));
        let mut things: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
        for (k, v) in self.look_up(above().map(|n| numbered(kind::OBJECT, *n)))? {
            let k = (last_number(&k)?, Known::decode(&v)?);
            match k.1.stand.split_first() {
                Some((2, thing)) => _ = things.entry(last_number(thing)?).or_default(),
                _ if k.1.cell().is_some() => _ = things.entry(k.0).or_default(),
                _ => {}
            }
        }
        if things.is_empty() {
            return Ok(BTreeMap::new());
        }
        // Which of their parts are here: those are among what hangs below them. What was saved or removed since is no part of them, or
        // they came whole.
        for n in out.objects.keys() {
            let mut at = out.objects[n].parent;
            while let Some(a) = at {
                if let Some(here) = things.get_mut(&a) {
                    here.insert(*n);
                }
                at = out.objects.get(&a).and_then(|e| e.parent);
            }
        }
        let since: BTreeSet<u64> = self.fresh.objects.keys().chain(&self.gone).copied().collect();
        // Whether there is one between two of them.
        let (mut wants, mut of): (Vec<Stretch>, Vec<u64>) = (Vec::new(), Vec::new());
        for (t, here) in &things {
            let mut from = numbered(kind::PART, *t);
            for n in here.union(&since) {
                let part = key(kind::PART, &[&t.to_be_bytes(), &n.to_be_bytes()]);
                let next = past(&part);
                wants.push((std::mem::replace(&mut from, next), part));
                of.push(*t);
            }
            wants.push((from, past(&numbered(kind::PART, *t))));
            of.push(*t);
        }
        let any = table::any(self.src, self.record.root, &wants)?;
        let lacks: BTreeSet<u64> = of.into_iter().zip(any).filter(|(_, any)| *any).map(|(t, _)| t).collect();
        let known = self.look_up(lacks.iter().map(|t| numbered(kind::OBJECT, *t)))?;
        let mut alone = BTreeMap::new();
        for v in known.values() {
            let k = Known::decode(v)?;
            alone.insert(k.id, cell_at(k.cell().ok_or(TableError::Bad)?)?.level);
        }
        Ok(alone)
    }

    /// Those of `ids` that the home has, with those they hang below and their piles; not what those name. For whoever has them
    /// already and wants to know their numbers and what is saved of them.
    pub fn those(&mut self, ids: &[ObjectId]) -> Done<State> {
        self.left = 2 * self.len;
        let mut out = State { next: self.fresh.next, steps: self.fresh.steps, ..State::default() };
        let fresh: HashMap<ObjectId, u64> = self.fresh.objects.iter().map(|(n, e)| (e.id, *n)).collect();
        let mut wanted: BTreeSet<u64> = ids.iter().filter_map(|x| fresh.get(x)).copied().collect();
        let rest = ids.iter().filter(|x| !fresh.contains_key(*x));
        for v in self.look_up(rest.map(|x| by_id(kind::ID, *x)))?.values() {
            wanted.insert(number(v)?);
        }
        self.read_objects(&mut out, wanted, &Listed::new())?;
        let of: Vec<u64> = out.objects.keys().copied().collect();
        self.piles(&mut out, &of)?;
        // What they were made with says which of their rows' fields are links.
        self.scripts(&mut out)?;
        out.unsure = self.unsure(&out.objects, &[], &BTreeSet::new())?;
        out.unsure.cells.clear();
        Ok(out)
    }

    /// The hash of all that is in the file: of the newest table, and of each save after it. Two files with the same one hold the
    /// same domain, which reading a part of it can't say.
    pub fn whole_hash(&self) -> pe_core::Hash {
        let mut h = pe_core::commit::Hasher::new("pe.home.file.v1");
        h.write(&self.record.encode());
        for s in self.since.iter() {
            h.write(s);
        }
        h.finish()
    }

    /// Where the file ends, for whoever goes on writing it: its last whole save, and the last piece in it.
    pub fn end(&self) -> (At, u64, Tail) {
        self.end
    }

    /// `tops`, each the topmost of what comes and goes together, with all that comes along with them. Of those that stand still, it
    /// reads the parts into `out`: a floor can have thousands of boxes on it that come by themselves, and which do follows from what
    /// they hang on, without reading any of them.
    fn along(&mut self, out: &mut State, tops: BTreeSet<u64>) -> Done<BTreeSet<u64>> {
        let (mut all, still): (BTreeSet<u64>, BTreeSet<u64>) =
            tops.into_iter().partition(|t| brings(&*out, *t) == Brings::All);
        let mut found = still.clone();
        for k in self.look_in(still.iter().map(|t| all_of(numbered(kind::PART, *t))))?.keys() {
            found.insert(last_number(k)?);
        }
        let new = found.iter().copied().filter(|n| !out.objects.contains_key(n)).collect();
        self.read_objects(out, new, &Listed::new())?;
        // Below a door in a floor, say, everything comes.
        let carry = |n: &&u64| out.objects.contains_key(n) && is_carried(&*out, **n);
        let carry: BTreeSet<u64> = found.iter().filter(carry).copied().collect();
        if !carry.is_empty() {
            for (k, on) in self.look_in(still.iter().map(|t| all_of(numbered(kind::UNDER, *t))))? {
                if carry.contains(&number(&on)?) {
                    all.insert(last_number(&k)?);
                }
            }
        }
        found.extend(self.whole(all)?);
        Ok(found)
    }

    /// `of` with the things they are parts of, and all parts of those and all that hangs below them.
    fn whole(&self, of: BTreeSet<u64>) -> Done<BTreeSet<u64>> {
        let (mut out, mut seen) = (of.clone(), BTreeSet::new());
        let mut look: Vec<u64> = of.into_iter().collect();
        while !look.is_empty() {
            let mut things = look.clone();
            for v in self.look_up(look.iter().map(|n| numbered(kind::OBJECT, *n)))?.values() {
                if let Some((2, thing)) = Known::decode(v)?.stand.split_first() {
                    things.push(last_number(thing)?);
                }
            }
            things.retain(|t| seen.insert(*t));
            let of = |t: &u64| [kind::PART, kind::UNDER].map(|k| all_of(numbered(k, *t)));
            look = things.iter().copied().filter(|t| out.insert(*t)).collect();
            for k in self.look_in(things.iter().flat_map(of))?.keys() {
                let n = last_number(k)?;
                if out.insert(n) {
                    look.push(n);
                }
            }
        }
        Ok(out)
    }

    /// Adds the objects `wanted` to `out`, then those they hang below, up to the topmost.
    /// `listed`: where the table said that some of them are. What hangs on something that is only there for its place is a top-level object
    /// in `out`, and that one isn't in it.
    fn read_objects(&mut self, out: &mut State, mut wanted: BTreeSet<u64>, listed: &Listed) -> Done<()> {
        let (asked, mut new) = (wanted.clone(), BTreeSet::<u64>::new());
        while !wanted.is_empty() {
            new.extend(wanted.iter().filter(|n| !out.objects.contains_key(n)));
            wanted.retain(|n| !self.gone.contains(n));
            let fresh = |n: &u64| self.fresh.objects.contains_key(n) || self.fresh.left.contains_key(n);
            let saved = wanted.iter().filter(|n| !fresh(n));
            let known = self.look_up(saved.map(|n| numbered(kind::OBJECT, *n)))?;
            let mut above = BTreeSet::new();
            let mut there = Vec::new();
            for n in std::mem::take(&mut wanted) {
                if let Some(e) = self.fresh.objects.get(&n) {
                    above.extend(e.parent);
                    out.objects.insert(n, e.clone());
                } else if let Some(e) = self.fresh.left.get(&n) {
                    above.extend(e.parent);
                    out.left.insert(n, e.clone());
                } else {
                    let k = Known::decode(known.get(&numbered(kind::OBJECT, n)).ok_or(TableError::Bad)?)?;
                    let as_listed = |cell: &Option<Vec<u8>>| match cell {
                        Some(path) => k.cell() == Some(path),
                        None => k.stand == [1],
                    };
                    if !listed.get(&n).is_none_or(as_listed) {
                        return Err(TableError::Bad);
                    }
                    there.push((k.piece, n, k.id));
                }
            }
            there.sort_unstable_by_key(|t| (t.0, t.1));
            for (piece, n, id) in there {
                let h = self.held(piece)?;
                let e = h.change.put.get(&n).filter(|e| e.id == id).cloned().ok_or(TableError::Bad)?;
                above.extend(e.parent);
                let to = if e.only_place { &mut out.left } else { &mut out.objects };
                to.insert(n, e);
            }
            let there = |n: &u64| out.objects.contains_key(n) || out.left.contains_key(n);
            wanted = above.into_iter().filter(|n| !there(n)).collect();
        }
        if out.left.is_empty() {
            return Ok(());
        }
        out.settle();
        out.left.clear();
        // What only those hung below isn't above anything here.
        let mut above = BTreeSet::new();
        for n in asked {
            let mut up = Some(n).filter(|n| out.objects.contains_key(n));
            while let Some(n) = up.filter(|n| above.insert(*n)) {
                up = out.objects.get(&n).and_then(|e| e.parent);
            }
        }
        out.objects.retain(|n, _| !new.contains(n) || above.contains(n));
        Ok(())
    }

    /// Adds the piles that `of` are in to `out`, and gives what is in those and what they rest on.
    fn piles(&mut self, out: &mut State, of: &[u64]) -> Done<BTreeSet<u64>> {
        let mut new: Vec<Pile> = Vec::new();
        // By the least number in each: what led there.
        let mut saved: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        let known = self.look_up(of.iter().map(|n| numbered(kind::IN_PILE, *n)))?;
        for n in of {
            if let Some(k) = self.pile_of.get(n) {
                new.extend(self.fresh.piles.get(k).filter(|_| !out.piles.contains_key(k)).cloned());
            } else if let Some(v) = known.get(&numbered(kind::IN_PILE, *n)) {
                let k = number(v)?;
                if ![&self.fresh.piles, &out.piles].iter().any(|p| p.contains_key(&k)) && !self.piles_gone.contains(&k)
                {
                    saved.entry(k).or_default().push(*n);
                }
            }
        }
        for (at, k) in by_piece(self.look_up(saved.keys().map(|n| numbered(kind::PILE, *n)))?)? {
            let k = last_number(&k)?;
            let h = self.held(at)?;
            let p = h.change.piles.iter().find(|p| p.least() == Some(k)).ok_or(TableError::Bad)?;
            // Else it was in that pile once.
            if saved[&k].iter().any(|n| p.members.contains(n)) {
                new.push(p.clone());
            }
        }
        let mut with = BTreeSet::new();
        for p in new {
            with.extend(p.members.iter().copied());
            with.extend(p.on.iter().filter_map(|o| if let On::Thing(n) = o { Some(*n) } else { None }));
            out.piles.extend(p.least().map(|k| (k, p)));
        }
        Ok(with)
    }

    fn scripts(&mut self, out: &mut State) -> Done<()> {
        for (at, k) in by_piece(self.look_in([all_of(vec![kind::SCRIPT])])?)? {
            let asset: AssetId = k[1..].try_into().map_err(|_| TableError::Bad)?;
            if self.scripts_gone.contains(&asset) || self.fresh.scripts.contains_key(&asset) {
                continue;
            }
            let h = self.held(at)?;
            match h.change.scripts.iter().find(|k| k.script.asset == asset) {
                Some(k) => drop(out.scripts.insert(asset, k.clone())),
                None => return Err(TableError::Bad),
            }
        }
        out.scripts.extend(self.fresh.scripts.iter().map(|(a, k)| (*a, k.clone())));
        Ok(())
    }

    /// What the file has of the domain as a whole.
    pub fn wide(&mut self) -> Done<Option<Wide>> {
        if self.fresh.wide.is_some() {
            return Ok(self.fresh.wide.clone());
        }
        let known = self.look_up([vec![kind::WIDE]])?;
        let Some(v) = known.values().next() else { return Ok(None) };
        let h = self.held(number(v)?)?;
        h.change.wide.clone().map(Some).ok_or(TableError::Bad)
    }

    /// The notes of `cells` and all in them, and of those `above`.
    fn stood(&self, cells: &[CellKey], above: &BTreeSet<CellKey>) -> Done<Stood> {
        let mut out = Stood::default();
        let wants = cells.iter().map(|c| within(kind::STOOD, c));
        let wants = wants.chain(above.iter().map(|c| table::only(note_key(c))));
        for (k, v) in self.look_in(wants)? {
            // The largest come first, so none takes away what a smaller one said.
            out.set(Note::from_bytes(&v).filter(|n| n.key() == k).ok_or(TableError::Bad)?);
        }
        self.fresh.stood.notes().for_each(|n| out.set(*n));
        Ok(out)
    }

    /// What wasn't sure of `objects`, and of `cells` with all in them and those `above`.
    fn unsure(
        &self,
        objects: &BTreeMap<u64, super::Entry>,
        cells: &[CellKey],
        above: &BTreeSet<CellKey>,
    ) -> Done<super::Unsure> {
        let mut out = super::Unsure::default();
        for (k, v) in self.look_up(objects.keys().map(|n| numbered(kind::UNSURE, *n)))? {
            out.things.insert(last_number(&k)?, number(&v)?);
        }
        for (k, v) in self.look_up(objects.keys().map(|n| numbered(kind::ABSENT, *n)))? {
            out.absent.insert(last_number(&k)?, number(&v)?);
        }
        let wants = cells.iter().map(|c| within(kind::UNSURE_CELL, c));
        for v in
            self.look_in(wants.chain(above.iter().map(|c| table::only(key(kind::UNSURE_CELL, &[&path(c)])))))?.values()
        {
            let (since, cell) = v.split_first_chunk().ok_or(TableError::Bad)?;
            out.cells.insert(cell_from(cell).ok_or(TableError::Bad)?, u64::from_le_bytes(*since));
        }
        let of = |all: &BTreeMap<u64, Option<u64>>| {
            all.iter().filter(|(n, _)| objects.contains_key(n)).map(|(n, s)| (*n, *s)).collect()
        };
        out.apply(of(&self.fresh_unsure.0), self.fresh_unsure.1.clone(), of(&self.fresh_unsure.2));
        Ok(out)
    }

    /// The cell object `id` lies in with the thing it is a part of, by the last table: where to look for it. `None` if the table
    /// has no such object, or it has no place.
    pub fn cell_of(&self, id: ObjectId) -> Done<Option<CellKey>> {
        let Some(Some(mut n)) = self.find(id)? else { return Ok(None) };
        // A thing's part names the thing.
        for _ in 0..2 {
            let k = numbered(kind::OBJECT, n);
            let Some(v) = self.look_up([k.clone()])?.remove(&k) else { return Ok(None) };
            let stand = Known::decode(&v)?.stand;
            match stand.split_first() {
                Some((0, path)) => return cell_at(path).map(Some),
                Some((3, at)) => return cell_at(at.get(16..).ok_or(TableError::Bad)?).map(Some),
                Some((2, thing)) => n = last_number(thing)?,
                _ => return Ok(None),
            }
        }
        Err(TableError::Bad)
    }

    /// Gives each link to an object that isn't in `out` that one's id; one to an object that is gone, or that never had an id,
    /// is empty.
    fn links_out(&self, out: &mut State) -> Done<()> {
        let descs: BTreeMap<ComponentId, _> =
            out.scripts.values().flat_map(|k| &k.script.components).map(|d| (d.id(), d.clone())).collect();
        let desc = |id: ComponentId| if is_script(id) { descs.get(&id) } else { saved_desc(id) };
        let mut away: BTreeSet<u64> = BTreeSet::new();
        for (id, row) in out.objects.values().flat_map(|e| &e.rows) {
            let to = desc(*id).into_iter().flat_map(|d| links(d, row)).filter_map(number_at);
            away.extend(to.filter(|n| !out.objects.contains_key(n)));
        }
        if away.is_empty() {
            return Ok(());
        }
        let had = self.look_up(away.iter().filter(|n| !self.gone.contains(n)).map(|n| numbered(kind::OBJECT, *n)))?;
        let mut to: BTreeMap<u64, ObjectId> = BTreeMap::new();
        for (k, v) in &had {
            to.insert(last_number(k)?, Known::decode(v)?.id);
        }
        for (id, row) in out.objects.values_mut().flat_map(|e| &mut e.rows) {
            let Some(d) = desc(*id) else { continue };
            relink(d, row, |x| match number_at(x).filter(|n| away.contains(n)) {
                Some(n) => to.get(&n).copied().filter(|id| is_real(*id)).unwrap_or(ObjectId::NONE),
                None => x,
            });
        }
        Ok(())
    }

    /// The bytes that what is in `out` names, as far as the file has them.
    fn blobs(&mut self, out: &mut State) -> Done<()> {
        let mut looked: BTreeSet<[u8; 32]> = BTreeSet::new();
        loop {
            // Again once some came: a file's first bytes name the others.
            let descs: BTreeMap<ComponentId, _> =
                out.scripts.values().flat_map(|k| &k.script.components).map(|d| (d.id(), d)).collect();
            let mut named: BTreeSet<[u8; 32]> = out.scripts.values().map(|k| k.script.source.hash).collect();
            for (id, row) in out.objects.values().flat_map(|e| &e.rows) {
                let desc = if is_script(*id) { descs.get(id).copied() } else { saved_desc(*id) };
                let Some(desc) = desc.filter(|d| d.size() == row.len()) else { continue };
                named.extend(blobs_of(desc, row, |r| out.blobs.get(&r.hash)).iter().map(|r| r.0.hash));
            }
            named.retain(|h| looked.insert(*h));
            if named.is_empty() {
                return Ok(());
            }
            let fresh = named.iter().filter_map(|h| Some((*h, self.fresh.blobs.get(h)?.clone())));
            out.blobs.extend(fresh);
            named.retain(|h| !out.blobs.contains_key(h));
            for (at, k) in by_piece(self.look_up(named.iter().map(|h| key(kind::BLOB, &[h])))?)? {
                let hash: [u8; 32] = k[1..].try_into().map_err(|_| TableError::Bad)?;
                let h = self.held(at)?;
                let b = h.change.blobs.iter().find(|b| crate::components::BlobRef::of(b).hash == hash);
                out.blobs.insert(hash, b.ok_or(TableError::Bad)?.clone());
            }
        }
    }
}

/// Where the last piece of the last whole save of `file` starts, looking from the end, and where the table it names is.
fn end_of(src: &dyn Bytes, begin: u64, len: u64, file: [u8; 16]) -> Done<(u64, u64)> {
    let mut back = 1 << 16;
    loop {
        let from = len.saturating_sub(back).max(begin);
        let b = src.bytes(from, usize::try_from(len.saturating_sub(from)).map_err(|_| TableError::Bad)?)?;
        let (mut last, mut i, mut vain) = (None, 0, 0);
        while let Some(p) = found(&b, i, &mut vain) {
            if p.at.file == file && p.flags & END != 0 {
                last = Some((from + p.start as u64, p.after(from).table));
            }
            i = p.end;
        }
        match last {
            Some((at, Some(table))) if table > 0 => return Ok((at, table)),
            Some(_) => return Err(TableError::Bad),
            None if from == begin => return Err(TableError::Bad),
            // A save as large as a picture ends with a piece that starts further back.
            None => back *= 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_core::Pos;
    use pe_core::coords::Offset;
    use pe_sim::{Component, Transform};

    use super::*;
    use crate::components::{BlobRef, File, Name};
    use crate::savelog::{Change, Changed, Entry, Until, clear, encode, encode_base, read, read_from, sound};
    use crate::test_util::big_home;

    /// Always the same numbers, without a pattern.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    /// A home that is being saved, with its table.
    struct Home {
        file: Vec<u8>,
        /// What stands before this went, and is 0 in `file`.
        begin: Begin,
        at: At,
        state: State,
        since: Since,
        /// The objects that stand elsewhere than the table says though nothing of them was saved.
        moved: BTreeSet<u64>,
    }

    fn at_metres(p: [f64; 3], level: i32) -> CellKey {
        Pos::ORIGIN.checked_add(Offset(p)).unwrap().cell(level).unwrap()
    }

    fn place(e: &Entry) -> Transform {
        let row = e.rows.iter().find(|r| r.0 == ComponentId::TRANSFORM).expect("a place");
        bytemuck::pod_read_unaligned(&row.1)
    }

    impl Home {
        /// `loose` things and `folders` with two parts each, in cells of 32 m, but for every seventh, which is a large thing.
        fn new(loose: u32, folders: u32) -> Home {
            let Changed { change, next, .. } = State::default().change_to(&big_home(loose, folders, 2));
            let mut h = Home {
                file: Vec::new(),
                begin: Begin::default(),
                at: At::first([7; 8]).with_tables(),
                state: State::default(),
                since: Since::default(),
                moved: BTreeSet::new(),
            };
            h.file = h.at.header();
            let mut change = change;
            change.put.iter_mut().for_each(|(n, e)| e.id = ObjectId::from_u128(u128::from(*n) + 5000));
            h.state.apply(change.clone(), next);
            let mut order: Vec<u64> = change.put.keys().copied().collect();
            order.sort_by_key(|n| (Known::stand(&h.stand(h.thing(*n))), *n));
            let b = encode_base(&mut h.at, &change, next, 0, &order);
            h.add(&b);
            h
        }

        fn add(&mut self, b: &[u8]) {
            self.since.take(b, self.file.len() as u64).unwrap();
            self.file.extend_from_slice(b);
        }

        fn save(&mut self, change: Change) {
            let b = encode(&mut self.at, &change, self.state.next, 1, false);
            self.state.apply(change, 0);
            self.add(&b);
        }

        fn thing(&self, n: u64) -> u64 {
            self.state.objects[&n].parent.map_or(n, |p| self.thing(p))
        }

        fn stand(&self, n: u64) -> Stand {
            if self.state.objects[&n].parent.is_some() {
                return Stand::PartOf(self.thing(n));
            }
            match n % 7 {
                0 if n.is_multiple_of(5) => Stand::Loose,
                0 => Stand::In(at_metres(place(&self.state.objects[&n]).pos, 0)),
                _ => Stand::In(at_metres(place(&self.state.objects[&n]).pos, -5)),
            }
        }

        fn table(&mut self) -> usize {
            let numbers = self.since.objects().chain(self.moved.iter().copied());
            let stand = numbers.filter(|n| self.state.objects.contains_key(n)).map(|n| (n, self.stand(n))).collect();
            let from = self.file.len() as u64;
            let (b, tail) = update(&self.file, from, &mut self.at, &self.since, &stand, 2).unwrap();
            assert_eq!(sound(&[&self.file[..], &b].concat(), self.file.len()).unwrap(), tail);
            self.file.extend_from_slice(&b);
            (self.since, self.moved) = (Since::default(), BTreeSet::new());
            b.len()
        }

        fn move_to(&self, n: u64, to: [f64; 3]) -> Change {
            let mut e = self.state.objects[&n].clone();
            let row = e.rows.iter_mut().find(|r| r.0 == ComponentId::TRANSFORM).unwrap();
            row.1 = bytemuck::bytes_of(&Transform { pos: to, ..place(&self.state.objects[&n]) }).to_vec();
            Change { put: [(n, e)].into(), ..Change::default() }
        }

        fn open(&self) -> Done<ByPlace<'_>> {
            match self.begin == Begin::default() {
                true => ByPlace::open(&self.file, self.file.len() as u64),
                false => ByPlace::open_from(&self.file, self.begin, self.file.len() as u64, self.at.file),
            }
        }

        fn whole(&self) -> crate::savelog::Read {
            if self.begin == Begin::default() {
                return read(&self.file).unwrap();
            }
            read_from(&self.file[self.begin.at as usize..], self.begin, self.at.file).unwrap()
        }

        /// The beginning goes, up to the first piece at `wish` or behind it.
        fn clear(&mut self, wish: u64) {
            let end = self.file.len() as u64;
            let cut = clear::cut_at(&self.file, self.begin, wish, end).unwrap();
            let c = clear::still_counts(&self.file, self.begin, cut.at, end).unwrap();
            assert_eq!(c.next, self.state.next);
            let before = self.state.clone();
            self.save(c.again.clone());
            assert_eq!(self.state, before, "it changes nothing");
            self.table();
            let from = self.file.len() as u64;
            let (b, tail) = clear::table_from(&self.file, from, &mut self.at, cut.at, &c, 3).unwrap();
            assert_eq!(sound(&[&self.file[..], &b].concat(), self.file.len()).unwrap(), tail);
            self.file.extend_from_slice(&b);
            self.file[..cut.at as usize].fill(0);
            self.begin = cut;
            for h in &c.dropped {
                assert!(self.state.blobs.remove(h).is_some(), "it was there");
            }
        }

        /// The objects of the things that touch `cubes` by their cells, with what is above and below them, and the piles they
        /// are in with what those rest on.
        fn picked(&self, cubes: &[CellKey]) -> BTreeSet<u64> {
            let is_in = |inner: CellKey, outer: CellKey| {
                let mut c = inner;
                while c.level < outer.level {
                    c = c.parent();
                }
                c == outer
            };
            let there = |n: u64| match self.stand(self.thing(n)) {
                Stand::In(c) => cubes.iter().any(|q| is_in(c, *q) || is_in(*q, c)),
                _ => true,
            };
            let mut all: BTreeSet<u64> = self.state.objects.keys().copied().filter(|n| there(*n)).collect();
            loop {
                let piles = self.state.piles.values().filter(|p| p.members.iter().any(|m| all.contains(m)));
                let on = |o: &On| if let On::Thing(n) = o { Some(*n) } else { None };
                let things: BTreeSet<u64> =
                    piles.flat_map(|p| p.members.iter().copied().chain(p.on.iter().filter_map(on))).collect();
                let things: BTreeSet<u64> = things.into_iter().map(|n| self.thing(n)).collect();
                let had = all.len();
                all.extend(self.state.objects.keys().copied().filter(|n| things.contains(&self.thing(*n))));
                if all.len() == had {
                    return all;
                }
            }
        }

        /// Reading by place gives what reading whole and picking gives, everywhere and here and there.
        fn check(&self, d: &mut Dice, what: &str) {
            let whole = self.whole();
            assert!(!whole.damaged && !whole.old && whole.state == self.state, "{what}");
            assert_eq!((whole.good, whole.at), (self.file.len(), self.at), "{what}");
            let mut o = self.open().unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert_eq!(o.begin(), self.begin.at, "{what}");
            let fresh: BTreeSet<u64> = o.fresh.objects.keys().copied().collect();
            for round in 0..4 {
                let cubes: Vec<CellKey> = match round {
                    0 => (0..8).map(|k| CellKey { level: MAX_LEVEL, c: [0, 1, 2].map(|a| -((k >> a) & 1)) }).collect(),
                    1 => vec![],
                    _ => (0..d.below(4) + 1)
                        .map(|_| {
                            let at = [d.below(160) as f64 - 30.0, d.below(3) as f64, d.below(60) as f64 - 20.0];
                            at_metres(at, d.below(5) as i32 - 7)
                        })
                        .collect(),
                };
                let part = o.near(&cubes).unwrap_or_else(|e| panic!("{what}, {cubes:?}: {e:?}"));
                let mut want = self.picked(&cubes);
                for (n, e) in &part.state.objects {
                    assert_eq!(e, &self.state.objects[n], "{what}: object {n}");
                    if want.remove(n) {
                        continue;
                    }
                    // Else only what was saved since the table, its parts and what those hang below.
                    assert!(round > 0 && !fresh.is_empty(), "{what}: object {n} is elsewhere");
                }
                assert!(want.is_empty(), "{what}: {want:?} aren't there");
                if round == 0 {
                    // A picture that nothing names any more is in the file until its piece goes, and no place brings it.
                    let blobs = self.state.content().0.blobs;
                    assert_eq!(part.state, State { blobs, ..self.state.clone() }, "{what}");
                }
            }
        }
    }

    /// Through moves, removals, parts that change, piles and tables written now and then, a home reads by place as it
    /// reads whole.
    #[test]
    fn a_place_reads_as_the_whole_file_says() {
        for seed in 0..12 {
            let mut d = Dice(seed);
            let mut h = Home::new(300, 20);
            h.table();
            h.check(&mut d, "a base");
            for round in 0..25 {
                for _ in 0..d.below(4) + 1 {
                    let tops: Vec<u64> =
                        h.state.objects.iter().filter(|e| e.1.parent.is_none()).map(|e| *e.0).collect();
                    let mut one = || tops[d.below(tops.len() as u64) as usize];
                    let (n, beside, on) = (one(), one(), one());
                    // Those that lose something by it: the physics names them.
                    let of = |x: u64| h.state.piles.iter().find(|(_, p)| p.members.contains(&x)).map(|(k, _)| *k);
                    let rests = |x: u64| {
                        let on_it = h.state.piles.iter().filter(move |(_, p)| p.on.contains(&On::Thing(x)));
                        on_it.map(|(k, _)| *k).chain(of(x)).collect::<Vec<u64>>()
                    };
                    let to = [d.below(200) as f64 - 50.0, 0.0, d.below(80) as f64 - 30.0];
                    let under: Vec<u64> = h.state.objects.keys().copied().filter(|k| h.thing(*k) == n).collect();
                    let change = match d.below(6) {
                        0 => Change { gone: under, piles_gone: rests(n), ..Change::default() },
                        1 => {
                            let mut members = vec![n, beside];
                            members.sort_unstable();
                            members.dedup();
                            let gone = members.iter().filter_map(|m| of(*m)).collect::<BTreeSet<u64>>();
                            let on = (!members.contains(&on)).then_some(On::Thing(on)).into_iter().collect();
                            let new = Pile { members, on, bytes: vec![round as u8; 40] };
                            let piles_gone = gone.into_iter().filter(|k| new.least() != Some(*k)).collect();
                            Change { piles: vec![new], piles_gone, ..Change::default() }
                        }
                        2 if under.len() > 1 => {
                            // A part becomes a thing of its own.
                            let mut e = h.state.objects[&under[1]].clone();
                            (e.parent, e.place) = (None, pe_sim::Place::NONE);
                            Change { put: [(under[1], e)].into(), ..Change::default() }
                        }
                        _ => h.move_to(n, to),
                    };
                    let gone = |k: &u64| h.state.piles.contains_key(k);
                    let change =
                        Change { piles_gone: change.piles_gone.iter().copied().filter(gone).collect(), ..change };
                    h.save(change);
                }
                h.check(&mut d, &format!("seed {seed}, round {round}, before a table"));
                if d.below(3) == 0 {
                    h.table();
                    h.check(&mut d, &format!("seed {seed}, round {round}, after a table"));
                }
            }
        }
    }

    /// Again and again the beginning of a home goes, wherever, and what still counted in it was saved once more: the home reads as
    /// before, whole and by place, with the pictures that something names and without the others. Red when a version is taken for old
    /// without a newer one having been read, and when a file's chunks aren't followed.
    #[test]
    fn the_beginning_of_a_home_goes() {
        let mut went = (0, 0);
        for seed in 0..8 {
            let mut d = Dice(seed);
            let mut h = Home::new(300, 20);
            h.table();
            for round in 0..25u8 {
                for _ in 0..d.below(5) + 1 {
                    let tops: Vec<u64> =
                        h.state.objects.iter().filter(|e| e.1.parent.is_none()).map(|e| *e.0).collect();
                    let n = tops[d.below(tops.len() as u64) as usize];
                    let of = h.state.piles.iter().find(|(_, p)| p.members.contains(&n)).map(|(k, _)| *k);
                    let cell = at_metres([d.below(200) as f64, 0.0, 0.0], d.below(6) as i32 - 7);
                    let step = 10 * u64::from(round) + d.below(10);
                    let change = match d.below(8) {
                        0 => {
                            let under = h.state.objects.keys().copied().filter(|k| h.thing(*k) == n);
                            Change { gone: under.collect(), piles_gone: of.into_iter().collect(), ..Change::default() }
                        }
                        1 if of.is_none() => Change {
                            piles: vec![Pile { members: vec![n], on: vec![], bytes: vec![round; 40] }],
                            ..Change::default()
                        },
                        // It gets a picture's name, or a file, whose chunk is named by the file's first bytes alone.
                        k @ (2 | 3) => {
                            // One of a few, so that most of them get another later, and the first is named by nothing.
                            let n = tops[d.below(4) as usize];
                            let bytes = [&[round, seed as u8][..], &d.below(1 << 30).to_le_bytes()].concat();
                            let r = BlobRef::of(&bytes);
                            let mut e = h.state.objects[&n].clone();
                            let (id, row, blobs) = if k == 2 {
                                (Name::ID, bytemuck::bytes_of(&Name { text: r }).to_vec(), vec![bytes])
                            } else {
                                let first = [&b"PEF1"[..], &r.len.to_le_bytes(), &r.hash].concat();
                                let f = File { content: BlobRef::of(&first), len: r.len, ..File::default() };
                                (File::ID, bytemuck::bytes_of(&f).to_vec(), vec![bytes, first])
                            };
                            e.rows.retain(|r| r.0 != id);
                            e.rows.push((id, row));
                            e.rows.sort_by_key(|r| r.0);
                            Change { put: [(n, e)].into(), blobs, ..Change::default() }
                        }
                        4 => {
                            let until = if d.below(3) == 0 { Until::Last } else { Until::Step(step) };
                            let stood = vec![Note::new(cell, until, d.below(2) == 0)];
                            let ground = [f64::from(round), 0.0];
                            let wide = (d.below(3) == 0).then(|| Wide { ground, ..Wide::default() });
                            Change { stood, wide, steps: Some(step), ..Change::default() }
                        }
                        5 => {
                            let since = (d.below(2) == 0).then_some(step);
                            let (unsure, unsure_cells) = ([(n, since)].into(), [(cell, since)].into());
                            Change { unsure, unsure_cells, ..Change::default() }
                        }
                        _ => h.move_to(n, [d.below(200) as f64 - 50.0, 0.0, d.below(80) as f64 - 30.0]),
                    };
                    h.save(change);
                }
                if d.below(3) == 0 {
                    let (from, end) = (h.begin.at, h.file.len() as u64);
                    let had = h.state.blobs.len();
                    h.clear(from + d.below(end - from));
                    went = (went.0 + 1, went.1 + had - h.state.blobs.len());
                    h.check(&mut d, &format!("seed {seed}, round {round}, cleared"));
                    let named = h.state.content().0.blobs;
                    assert!(named.iter().all(|(k, b)| h.state.blobs.get(k) == Some(b)), "seed {seed}, round {round}");
                    // Another go at the same beginning finds nothing to do.
                    assert_eq!(
                        clear::still_counts(&h.file, h.begin, h.begin.at, h.file.len() as u64).unwrap().dropped,
                        [[0; 32]; 0]
                    );
                }
            }
            // All that was there goes, but for what counts.
            let end = h.file.len() as u64;
            h.clear(end);
            h.check(&mut d, &format!("seed {seed}, all of it cleared"));
            assert_eq!(h.state.content().0.blobs, h.state.blobs, "seed {seed}: what nothing names went");
            assert!(h.begin.at == end);
        }
        assert!(went.0 > 30 && went.1 > 30, "{went:?}");
    }

    /// A save that moves things it doesn't hold: until a table has them, no place is read, or they would be missing in the new
    /// one and there in the old. The whole file says it all the while.
    #[test]
    fn what_moved_without_being_saved_waits_for_a_table() {
        let mut h = Home::new(40, 0);
        h.table();
        // Object 1 hangs below a group that moves; only the group's row changes.
        let (group, far) = (2, [600.0, 0.0, 0.0]);
        let mut change = h.move_to(group, far);
        change.elsewhere = true;
        h.save(change);
        assert!(matches!(h.open(), Err(TableError::Bad)));
        assert_eq!(read(&h.file).unwrap().state, h.state);
        let there = at_metres(far, -5);
        let stand = BTreeMap::from([(1, Stand::In(there)), (group, Stand::In(there))]);
        let (b, _) = update(&h.file, h.file.len() as u64, &mut h.at, &h.since, &stand, 2).unwrap();
        h.file.extend(b);
        let mut o = h.open().unwrap();
        assert!(o.near(&[there]).unwrap().things.is_superset(&[1, group].into()));
        let old = at_metres(place(&h.state.objects[&1]).pos, -5);
        assert!(!o.near(&[old]).unwrap().things.contains(&1));
    }

    /// Cells asked for one by one, down to where a player sees no smaller ones, have what lies in them and nothing else, and each
    /// that holds something smaller is known, though that lies too far off to come along. Red with those left out that hold
    /// nothing themselves, and with only what comes along counted.
    #[test]
    fn cells_are_read_down_to_the_smallest_a_player_has() {
        let mut met = (0, 0, 0);
        for seed in 0..40 {
            let mut d = Dice(seed);
            let mut h = Home::new(400, 20);
            h.table();
            // Some moved since the table, and some went.
            for _ in 0..d.below(4) {
                let n = d.below(400) + 1;
                if h.state.objects.contains_key(&n) {
                    let to = [d.below(120) as f64, 0.0, d.below(40) as f64];
                    h.save(if d.below(3) > 0 {
                        h.move_to(n, to)
                    } else {
                        Change { gone: vec![n], ..Change::default() }
                    });
                }
            }
            let fresh: BTreeSet<u64> = h.since.objects().collect();
            let middle = [d.below(100) as f64, 0.0, d.below(30) as f64];
            let far = d.below(2) as i128;
            let holds = |c: &CellKey| {
                let m = at_metres(middle, c.level.max(-6));
                c.level >= -6 && (0..3).all(|a| (c.c[a] - m.c[a]).abs() <= far)
            };
            // The cube of 1 km or of 256 m around the player, and one cell alone.
            let asks = [(at_metres(middle, -(d.below(2) as i32) * 2), true), (at_metres(middle, 3), false)];
            let part = h.open().unwrap().near_in(&asks, &holds).unwrap();

            let cell = |n: &u64| match h.stand(*n) {
                Stand::In(c) => Some(c),
                _ => None,
            };
            let all: Vec<(u64, CellKey)> = h.state.objects.keys().filter_map(|n| Some((*n, cell(n)?))).collect();
            let lies_in = |c: &CellKey, outer: &CellKey| c != outer && Stood::lies_in(c, outer);
            let (mut listed, mut look) = (BTreeSet::new(), asks.to_vec());
            while let Some((c, within)) = look.pop() {
                listed.insert(c);
                if all.iter().any(|(_, x)| lies_in(x, &c)) {
                    // One whose last smaller thing went is still named: it is asked for cell by cell then.
                    assert!(part.smaller.contains(&c) || all.iter().any(|(n, x)| lies_in(x, &c) && fresh.contains(n)));
                    look.extend(eight(&c).filter(|c| within && holds(c)).map(|c| (c, true)));
                    met.2 += u32::from(!all.iter().any(|(_, x)| *x == c));
                }
            }
            let want: BTreeSet<u64> = all.iter().filter(|(_, c)| listed.contains(c)).map(|a| a.0).collect();
            for n in &want {
                assert_eq!(part.state.objects.get(n), h.state.objects.get(n), "seed {seed}: thing {n}");
            }
            for n in &part.things {
                assert!(want.contains(n) || fresh.contains(n), "seed {seed}: {n} lies elsewhere");
            }
            met = (met.0 + want.len(), met.1 + usize::from(want.len() < all.len()), met.2);
        }
        assert!(met.0 > 1000 && met.1 > 20 && met.2 > 20, "{met:?}");
    }

    /// An object is found by its id, one that was removed is known as such, and one that never was is neither.
    #[test]
    fn an_id_leads_to_its_object_or_to_its_end() {
        let mut h = Home::new(50, 0);
        h.table();
        let id = |n: u128| ObjectId::from_u128(n + 5000);
        for table in [false, true] {
            let (a, b) = if table { (3, 4) } else { (7, 8) };
            assert_eq!(h.open().unwrap().find(id(a)).unwrap(), Some(Some(a as u64)));
            h.save(Change { gone: vec![a as u64], ..Change::default() });
            if table {
                h.table();
            }
            let o = h.open().unwrap();
            assert_eq!(o.find(id(a)).unwrap(), Some(None));
            assert_eq!(o.find(id(b)).unwrap(), Some(Some(b as u64)));
            assert_eq!(o.find(id(999)).unwrap(), None);
        }
        // One that was made and removed between two tables, and one that was removed and brought back.
        let mut e = h.state.objects[&8].clone();
        e.id = id(777);
        h.save(Change { put: [(777, e)].into(), ..Change::default() });
        h.save(Change { gone: vec![777], ..Change::default() });
        assert_eq!(h.open().unwrap().find(id(777)).unwrap(), Some(None), "before the table");
        h.table();
        assert_eq!(h.open().unwrap().find(id(777)).unwrap(), Some(None), "and by it");
        assert_eq!(h.open().unwrap().objects(), 48);
    }

    /// Whatever bit of the file is wrong, a place reads as it was or not at all, and the saves still read whole where the
    /// damage is in a table. A file cut anywhere opens as the last whole save in it, or not by its table.
    #[test]
    fn damage_never_changes_what_a_place_holds() {
        // A few pieces, of which the place needs some.
        let mut h = Home::new(6000, 8);
        let base = h.file.len();
        assert!(base > 4 * PIECE, "{base}");
        h.table();
        let table = base..h.file.len();
        h.save(h.move_to(5, [90.0, 0.0, 0.0]));
        let cells = [at_metres([1.0, 0.0, 1.0], -5), at_metres([90.0, 0.0, 0.0], -5)];
        let right = h.open().unwrap().near(&cells).unwrap();
        let mut b = h.file.clone();
        let (mut whole, mut fell) = (0, 0);
        let some = |i: &usize| match *i {
            i if i < HEADER + 200 || i >= table.end => true,
            i if i < base => i % 4001 == 0,
            i => i % 401 == 0,
        };
        for i in (0..b.len()).filter(some) {
            b[i] ^= 1 << (i % 8);
            match ByPlace::open(&b, b.len() as u64).and_then(|mut o| o.near(&cells)) {
                Ok(p) if p == right => whole += 1,
                Ok(p) => {
                    // The last save is damaged, so it is one that was cut off.
                    assert!(i >= table.end && p.state.objects[&5] != right.state.objects[&5], "byte {i}");
                }
                Err(_) => fell += 1,
            }
            if table.contains(&i) && i % 5 == 0 {
                assert_eq!(read(&b).unwrap().state, h.state, "byte {i} of the table");
            }
            b[i] ^= 1 << (i % 8);
        }
        assert!(whole > 0 && fell > 100, "{whole} read, {fell} didn't");
        for cut in (table.start..h.file.len()).filter(|c| c % 2003 == 0 || *c + 60 > table.end) {
            let o = ByPlace::open(&h.file, cut as u64);
            let mut short = h.file.clone();
            short.truncate(cut);
            let s = ByPlace::open(&short, cut as u64);
            assert_eq!(o.is_ok(), s.is_ok(), "cut at {cut}");
            assert_eq!(s.is_ok(), cut >= table.end, "cut at {cut}: only the whole table counts");
            assert!(cut < table.end || cut % 29 > 0 || s.unwrap().near(&cells).is_ok());
        }
    }

    /// A table that leaves a thing out, or has one twice, or leads to another object, isn't believed, though all its hashes
    /// are right.
    #[test]
    fn a_table_that_lies_is_refused() {
        let mut h = Home::new(60, 4);
        h.table();
        let cell = |n: u64, h: &Home| match h.stand(n) {
            Stand::In(c) => c,
            s => panic!("{s:?}"),
        };
        let c = cell(1, &h);
        // The largest cube is always looked at too.
        let mut top = c;
        while top.level < MAX_LEVEL {
            top = top.parent();
        }
        let twice = key(kind::CELL, &[&path(&top), &1u64.to_be_bytes()]);
        let short = key(kind::CELL, &[&path(&top), &[0; 6]]);
        let known = |id: u64| {
            let stand = Known::stand(&Stand::In(c));
            Known { piece: HEADER as u64, id: ObjectId::from_u128(u128::from(id) + 5000), stand }.encode()
        };
        let one = key(kind::CELL, &[&path(&c), &1u64.to_be_bytes()]);
        let more = key(kind::CELL, &[&path(&c), &900u64.to_be_bytes()]);
        let count = key(kind::COUNT, &[&path(&c)]);
        let lies: Vec<(&str, Vec<Edit>)> = vec![
            ("a thing left out", vec![(one.clone(), None)]),
            ("a thing that isn't", vec![(more, Some(vec![]))]),
            ("a thing in two cells", {
                let count = key(kind::COUNT, &[&path(&top)]);
                vec![(twice, Some(vec![])), (count, Some(1u64.to_le_bytes().to_vec()))]
            }),
            ("a key cut short", vec![(short, Some(vec![]))]),
            ("no count", vec![(count.clone(), None)]),
            ("another count", vec![(count, Some(9u64.to_le_bytes().to_vec()))]),
            ("another object's id", vec![(numbered(kind::OBJECT, 1), Some(known(2)))]),
            ("no object", vec![(numbered(kind::OBJECT, 1), None)]),
            ("nonsense", vec![(numbered(kind::OBJECT, 1), Some(vec![1; 5]))]),
            (
                "a pile that isn't",
                vec![
                    (numbered(kind::PILE, 1), Some((HEADER as u64).to_le_bytes().to_vec())),
                    (numbered(kind::IN_PILE, 1), Some(1u64.to_le_bytes().to_vec())),
                ],
            ),
        ];
        let len = h.file.len() as u64;
        let lie = |edits: &[Edit]| {
            let (mut file, mut at) = (h.file.clone(), h.at);
            let old = record_at(&file, at.table.unwrap()).unwrap().0;
            let mut nodes = Vec::new();
            let root = table::edit(&file, old.root, edits, &mut |b| {
                let at = len + (HEAD + LEADS + nodes.len()) as u64;
                nodes.extend(b);
                at
            });
            nodes.extend(Record { here: len, root: root.unwrap(), ..old }.encode());
            seal(&mut file, &mut at, TABLES, TABLE | START | END, 3, &nodes);
            let len = file.len() as u64;
            assert!(!read(&file).unwrap().damaged);
            ByPlace::open(&file, len).and_then(|mut o| o.near(&[c]))
        };
        assert!(lie(&[(numbered(kind::PILE, 77), Some(vec![0; 8]))]).is_ok(), "one that says nothing wrong of here");
        assert!(lie(&[(numbered(kind::OBJECT, 1), Some(known(1)))]).is_ok(), "nor does the object's own id");
        for (what, edits) in lies {
            assert!(matches!(lie(&edits), Err(TableError::Bad)), "{what}");
        }
    }

    /// A picture in the home that is itself a copy of the home's file, at its end, isn't taken for the end of the file.
    #[test]
    fn a_copy_of_the_file_inside_it_is_not_its_end() {
        let mut h = Home::new(30, 0);
        h.table();
        h.save(h.move_to(2, [70.0, 0.0, 0.0]));
        let copy = h.file.clone();
        let before = h.state.clone();
        h.save(h.move_to(2, [10.0, 0.0, 0.0]));
        let good = h.file.len();
        h.save(Change { blobs: vec![copy], ..Change::default() });
        let two = h.open().unwrap().near(&[]).unwrap().state.objects[&2].clone();
        assert_eq!(two, h.state.objects[&2]);
        // The last save cut off right behind the copy: the save before it is the last whole one.
        for cut in good..h.file.len() {
            let mut o = match ByPlace::open(&h.file, cut as u64) {
                Ok(o) => o,
                Err(TableError::Bad) => continue,
                Err(e) => panic!("{e:?}"),
            };
            let now = o.near(&[]).unwrap().state.objects[&2].clone();
            assert!(now != before.objects[&2] && now == h.state.objects[&2], "cut at {cut}");
        }
        // A copy that ends with its table, so far into a picture that the search from the end starts inside that: its table
        // isn't the file's, though nothing is damaged.
        let mut h = Home::new(30, 0);
        h.table();
        let copy = [&vec![0; 1 << 17][..], &h.file].concat();
        h.save(h.move_to(2, [70.0, 0.0, 0.0]));
        h.save(Change { blobs: vec![copy], ..Change::default() });
        assert!(matches!(h.open(), Err(TableError::Bad)), "the whole file is read instead");
        assert_eq!(read(&h.file).unwrap().state, h.state);
    }

    /// Damage in a save that others follow: the file isn't read as if it ended before it.
    #[test]
    fn damage_before_the_last_save_is_no_end() {
        let mut h = Home::new(30, 0);
        h.table();
        let from = h.file.len();
        h.save(h.move_to(2, [70.0, 0.0, 0.0]));
        let to = h.file.len();
        h.save(h.move_to(3, [70.0, 0.0, 0.0]));
        assert!(h.open().is_ok());
        for i in from..to {
            h.file[i] ^= 1 << (i % 8);
            assert!(matches!(h.open(), Err(TableError::Bad)), "byte {i}");
            h.file[i] ^= 1 << (i % 8);
        }
    }

    /// What a path is for: a cube's keys are those of the cells in it, and no other's.
    #[test]
    fn a_cube_s_keys_are_those_of_what_is_in_it() {
        let mut d = Dice(4);
        let mut some = |level: i32| {
            at_metres([0; 3].map(|_| (d.below(4000) as f64 - 2000.0) * if level > 0 { 1e6 } else { 0.1 }), level)
        };
        let cells: Vec<CellKey> = (0..400).map(|i| some([-9, -7, -6, -5, -4, 0, 1, 12, 13, 63, 64][i % 11])).collect();
        for q in &cells {
            let (from, to) = within(1, q);
            for c in &cells {
                let mut up = *c;
                while up.level < q.level {
                    up = up.parent();
                }
                let k = key(1, &[&path(c), &u64::MAX.to_be_bytes()]);
                assert_eq!(from <= k && k < to, up == *q, "{c:?} in {q:?}");
                assert_eq!(path(c) == path(q), c == q);
                let own = all_of(key(1, &[&path(q)]));
                assert_eq!(own.0 <= k && k < own.1, c == q, "{c:?} is {q:?}");
            }
        }
    }
}
