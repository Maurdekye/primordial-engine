//! A saved home as a file that only grows (design `home-file-design.md`, @domain-eng; Isolation Invariance): each save
//! adds what changed since the one before, so it costs what changed, however large the home is. This module is the
//! bytes; pe-app's `home` is the file.
//!
//! - **The file** is [`crate::content::MAGIC`], [`VERSION`], then **pieces**. A save is one or more of them, the last marked as its end;
//!   the first save, the **base**, holds the whole home. What is in the file is never changed.
//! - **Objects have numbers** in it, since their ids are new every time a home opens. A number is never used twice, and
//!   a new base keeps them.
//! - **Each piece stands alone:** its own hash, its place in the order, the layouts of the components it uses. So a
//!   damaged spot costs only the pieces it lies in: the others are found again by their mark, and the objects in them
//!   open ([`Read::damaged`]).
//! - **A cut-off save is no damage:** what follows the last whole save is left out ([`Read::good`]), and the writer cuts
//!   it off before it adds anything.
//! - **A save counts whole or not at all.** Until a save is flushed, a power cut can leave its later pieces on the disk and
//!   not its earlier ones. So its first piece is marked as well as its last, and if the newest save has a hole, the home
//!   opens as it was before it. That is told as damage, since it may be some.
//! - **A file made to be slow is given up on.** It may come from a stranger (the Archive), full of marks that each claim
//!   the whole rest: the bytes hashed for nothing are counted, and past [`VAIN`] times the file's length the search ends.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;

pub use live::{Next, Tracker, has_scripts};

use pe_sim::ComponentId;

use crate::components::{BlobRef, ids};
use crate::content::{Content, ContentError, Item, MAGIC, MAX_BLOB, MAX_ROWS, Rd, TopView, blobs_of, readable};
use crate::edit::MAX_ROW_BYTES;
use crate::saved::{is_settings, saved_desc};

mod live;

/// The format version this build writes, after [`MAGIC`] and in every piece. A growing file starts as content does and
/// has a number far above content's, so every build that knows only content's takes it for a later version's home and
/// leaves it alone ([`Content::newer_format`]).
pub const VERSION: u16 = 0x0101;
/// The length of what stands before the first piece.
pub const HEADER: usize = MAGIC.len() + 2;
/// How much of a file's start says which file it is ([`file_of`]).
pub const NAMED: usize = HEADER + 16 + 32 + 16;
/// What every piece starts with, so that the next one is found behind a damaged spot.
const MARK: [u8; 16] = [0x9d, 0x50, 0x45, 0x70, 0x69, 0x65, 0x63, 0x65, 0xf1, 0x0a, 0x1c, 0xe7, 0x33, 0x88, 0x5b, 0xc2];
/// Mark, hash, then what the hash covers: file, order, version, flags, time, length.
const HEAD: usize = 16 + 32 + COVERED;
const COVERED: usize = 16 + 8 + 2 + 2 + 8 + 8;
/// The piece ends a save.
const END: u16 = 1;
/// The piece belongs to the base.
const BASE: u16 = 2;
/// The piece starts a save.
const START: u16 = 4;
/// A piece is closed once it is this large, so a damaged spot in a base costs few objects.
const PIECE: usize = 256 << 10;
/// How many times a file's length may be hashed for pieces whose hash turns out wrong. Damage costs about one: each piece
/// it hit is hashed once in vain.
const VAIN: usize = 8;
const NONE: u64 = u64::MAX;

/// An object as the file has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The number of the object it is under.
    pub parent: Option<u64>,
    /// The number of the sibling before it; `None` for the first, and for a top-level object, whose order means nothing.
    pub before: Option<u64>,
    /// Its rows, as [`Item::rows`].
    pub rows: Vec<(ComponentId, Vec<u8>)>,
}

/// What one save changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// The numbers of the objects that went, each one under a removed object too.
    pub gone: Vec<u64>,
    /// The objects that are new or changed.
    pub put: BTreeMap<u64, Entry>,
    /// The blobs the file doesn't have yet.
    pub blobs: Vec<Vec<u8>>,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.put.is_empty() && self.blobs.is_empty()
    }
}

/// The home as a file has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub objects: BTreeMap<u64, Entry>,
    pub blobs: BTreeMap<[u8; 32], Vec<u8>>,
    /// The next number that was never used.
    pub next: u64,
}

/// Which file, and which piece comes next in it. A file is named by the home's number line, drawn at random when its
/// numbers start from nothing, and how many files came before it on that line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub file: [u8; 16],
    pub seq: u64,
}

impl At {
    /// The start of a file whose numbers follow no other's.
    pub fn first(random: [u8; 8]) -> At {
        At { file: std::array::from_fn(|i| random.get(i).copied().unwrap_or(0)), seq: 0 }
    }

    fn nth(&self) -> u64 {
        u64::from_le_bytes(std::array::from_fn(|i| self.file[8 + i]))
    }

    /// The start of the file that takes this one's place, with the same numbers.
    pub fn next_file(&self) -> At {
        let n = self.nth().wrapping_add(1).to_le_bytes();
        At { file: std::array::from_fn(|i| if i < 8 { self.file[i] } else { n[i - 8] }), seq: 0 }
    }
}

/// The last piece of a file: where it starts and its hash. A file that has it there is the one it was, up to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tail {
    pub from: usize,
    pub hash: [u8; 32],
}

/// How many bytes from [`Tail::from`] on [`Tail::is`] looks at.
pub const TAIL: usize = 16 + 32;

impl Tail {
    /// Whether `bytes`, from [`Tail::from`] on, start with this piece.
    pub fn is(&self, bytes: &[u8]) -> bool {
        bytes.starts_with(&MARK) && bytes.get(16..TAIL) == Some(&self.hash[..])
    }
}

/// Reads back what [`encode`] made, `bytes` from `from` on, before it is written, and gives its last piece. An error when
/// [`read`] would refuse something in it (a picture over the limit, say): then the save has to fail now, not its opening.
pub fn sound(bytes: &[u8], from: usize) -> Result<Tail, ContentError> {
    const M: ContentError = ContentError::Malformed("a save that can't be read back");
    let (mut at, mut last) = (from, None);
    while at < bytes.len() {
        let p = piece(bytes, at).ok_or(M)?;
        held(p.payload)?;
        last = Some(Tail { from: at, hash: p.hash });
        at = p.end;
    }
    last.ok_or(M)
}

/// A file as [`read`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    pub state: State,
    /// How long the file is up to the end of its last whole save; the rest is a save that was cut off.
    pub good: usize,
    /// The last piece before `good`.
    pub tail: Tail,
    pub at: At,
    /// When the last save was made and when the base was, in ms since 1970 by this PC's clock.
    pub time: i64,
    pub base_time: i64,
    /// Something was saved after the base.
    pub grown: bool,
    /// Part of what stands before `good` can't be read: objects may be missing, or older than they were.
    pub damaged: bool,
    /// The numbers the file says went, so that [`Read::fill_from`] doesn't bring them back.
    pub gone: BTreeSet<u64>,
}

/// The first bytes of a new file.
pub fn header() -> Vec<u8> {
    [&MAGIC[..], &VERSION.to_le_bytes()].concat()
}

/// The version of a saved home a later build wrote, in one piece ([`Content::encode`]) or growing, by its first bytes;
/// `None` for any other.
pub fn newer_format(head: &[u8]) -> Option<u16> {
    let v = version(head)?;
    (v != VERSION && v > crate::content::VERSION).then_some(v)
}

/// Whether `head` starts a growing file of this version.
pub fn is_log(head: &[u8]) -> bool {
    version(head) == Some(VERSION)
}

/// Which file a growing file of this version is ([`At::file`]), by its first [`NAMED`] bytes.
pub fn file_of(head: &[u8]) -> Option<[u8; 16]> {
    let p = head.get(HEADER..NAMED).filter(|p| is_log(head) && p.starts_with(&MARK))?;
    p[48..].try_into().ok()
}

fn version(head: &[u8]) -> Option<u16> {
    head.strip_prefix(MAGIC)?.first_chunk().map(|v| u16::from_le_bytes(*v))
}

fn row_size(rows: &[(ComponentId, Vec<u8>)]) -> usize {
    28 + rows.iter().map(|r| 6 + r.1.len()).sum::<usize>()
}

/// What one piece of a save says: the numbers that went, the objects, the blobs.
type Part<'a> = (Vec<u64>, Vec<(u64, &'a Entry)>, Vec<&'a [u8]>);

/// The pieces of one save, `at` moved on behind them. `next` is the first number not used yet, and `base` says that this
/// is the whole home. An empty change that is no base gives nothing.
pub fn encode(at: &mut At, change: &Change, next: u64, time: i64, base: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if change.is_empty() && !base {
        return out;
    }
    // Blobs first, so a piece's objects never name bytes that only a later piece has.
    let mut parts: Vec<Part<'_>> = Vec::new();
    let mut size = usize::MAX;
    let mut part = |parts: &mut Vec<_>, add: usize| {
        if size >= PIECE {
            parts.push(Default::default());
            size = 0;
        }
        size += add;
        parts.len() - 1
    };
    for b in &change.blobs {
        let k = part(&mut parts, b.len() + 8);
        parts[k].2.push(b);
    }
    for &g in &change.gone {
        let k = part(&mut parts, 8);
        parts[k].0.push(g);
    }
    for (&n, e) in &change.put {
        let k = part(&mut parts, row_size(&e.rows));
        parts[k].1.push((n, e));
    }
    if parts.is_empty() {
        parts.push(Default::default()); // an empty home's base
    }
    let last = parts.len() - 1;
    for (k, (gone, put, blobs)) in parts.iter().enumerate() {
        let flags = if k == 0 { START } else { 0 } | if k == last { END } else { 0 } | if base { BASE } else { 0 };
        let p = payload(next, gone, put, blobs);
        let mut covered = Vec::with_capacity(COVERED + p.len());
        covered.extend_from_slice(&at.file);
        covered.extend_from_slice(&at.seq.to_le_bytes());
        covered.extend_from_slice(&VERSION.to_le_bytes());
        covered.extend_from_slice(&flags.to_le_bytes());
        covered.extend_from_slice(&time.to_le_bytes());
        covered.extend_from_slice(&(p.len() as u64).to_le_bytes());
        covered.extend_from_slice(&p);
        out.extend_from_slice(&MARK);
        out.extend_from_slice(&BlobRef::of(&covered).hash);
        out.extend_from_slice(&covered);
        at.seq += 1;
    }
    out
}

fn payload(next: u64, gone: &[u64], put: &[(u64, &Entry)], blobs: &[&[u8]]) -> Vec<u8> {
    let mut w = next.to_le_bytes().to_vec();
    // A row of a component no save may hold can't be labelled, so it is left out, as `Content::encode` does.
    let table: BTreeMap<ComponentId, u64> =
        (put.iter().flat_map(|(_, e)| &e.rows)).filter_map(|r| Some((r.0, saved_desc(r.0)?.schema_hash()))).collect();
    let index: Vec<ComponentId> = table.keys().copied().collect();
    w.extend_from_slice(&(table.len() as u64).to_le_bytes());
    for (c, hash) in &table {
        w.extend_from_slice(&c.0.to_le_bytes());
        w.extend_from_slice(&hash.to_le_bytes());
    }
    w.extend_from_slice(&(gone.len() as u64).to_le_bytes());
    gone.iter().for_each(|g| w.extend_from_slice(&g.to_le_bytes()));
    w.extend_from_slice(&(put.len() as u64).to_le_bytes());
    for (n, e) in put {
        for x in [*n, e.parent.unwrap_or(NONE), e.before.unwrap_or(NONE)] {
            w.extend_from_slice(&x.to_le_bytes());
        }
        let rows: Vec<_> = e.rows.iter().filter_map(|(c, b)| Some((index.binary_search(c).ok()?, b))).collect();
        w.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for (c, bytes) in rows {
            w.extend_from_slice(&(c as u16).to_le_bytes());
            w.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            w.extend_from_slice(bytes);
        }
    }
    w.extend_from_slice(&(blobs.len() as u64).to_le_bytes());
    for b in blobs {
        w.extend_from_slice(&(b.len() as u64).to_le_bytes());
        w.extend_from_slice(b);
    }
    w
}

/// A piece whose hash is right.
struct Piece<'a> {
    hash: [u8; 32],
    at: At,
    version: u16,
    flags: u16,
    time: i64,
    payload: &'a [u8],
    /// Where the next one starts.
    end: usize,
}

impl Piece<'_> {
    fn tail(&self) -> Tail {
        Tail { from: self.end - HEAD - self.payload.len(), hash: self.hash }
    }
}

fn piece(bytes: &[u8], from: usize) -> Option<Piece<'_>> {
    piece_or(bytes, from, &mut 0)
}

/// [`piece`]; `vain` grows by the bytes hashed if the hash is wrong.
fn piece_or<'a>(bytes: &'a [u8], from: usize, vain: &mut usize) -> Option<Piece<'a>> {
    let mut r = Rd(bytes.get(from..)?);
    if r.take(16)? != MARK {
        return None;
    }
    let hash = r.take(32)?;
    let covered = r.0;
    let file = r.take(16)?.try_into().ok()?;
    let u64_of = |b: &[u8]| Some(u64::from_le_bytes(b.try_into().ok()?));
    let seq = u64_of(r.take(8)?)?;
    let (version, flags) = (r.u16()?, r.u16()?);
    let time = u64_of(r.take(8)?)? as i64;
    let len = r.count(usize::MAX)?;
    let payload = r.take(len)?;
    if BlobRef::of(&covered[..COVERED + len]).hash != hash {
        *vain = vain.saturating_add(COVERED + len);
        return None;
    }
    Some(Piece {
        hash: hash.try_into().ok()?,
        at: At { file, seq },
        version,
        flags,
        time,
        payload,
        end: from + HEAD + len,
    })
}

/// What one piece holds.
struct Held {
    next: u64,
    gone: Vec<u64>,
    put: Vec<(u64, Entry)>,
    blobs: Vec<Vec<u8>>,
}

fn held(payload: &[u8]) -> Result<Held, ContentError> {
    const M: ContentError = ContentError::Malformed("a piece of a save");
    let mut r = Rd(payload);
    let u64_ = |r: &mut Rd| r.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes).ok_or(M);
    let next = u64_(&mut r)?;
    let n = r.count(MAX_ROWS).ok_or(M)?;
    let mut table = Vec::with_capacity(n);
    for _ in 0..n {
        let c = ComponentId(r.u128().ok_or(M)?);
        // The bytes are sound (their hash was right), so a component this build doesn't know is another build's.
        readable(c, u64_(&mut r)?)?;
        table.push(c);
    }
    // Every count is of things that take at least a byte, so none asks for more memory than the piece is long.
    let n = r.count(r.0.len()).ok_or(M)?;
    let gone = (0..n).map(|_| u64_(&mut r)).collect::<Result<_, _>>()?;
    let n = r.count(r.0.len()).ok_or(M)?;
    let mut put = Vec::new();
    let some = |x: u64| (x != NONE).then_some(x);
    for _ in 0..n {
        let (number, parent, before) = (u64_(&mut r)?, some(u64_(&mut r)?), some(u64_(&mut r)?));
        let k = r.u32().ok_or(M)? as usize;
        if k > MAX_ROWS {
            return Err(M);
        }
        let mut rows: Vec<(ComponentId, Vec<u8>)> = Vec::with_capacity(k);
        for _ in 0..k {
            let c = *table.get(r.u16().ok_or(M)? as usize).ok_or(M)?;
            let len = r.u32().ok_or(M)? as usize;
            if len > MAX_ROW_BYTES
                || c == ComponentId::NODE
                || c == ids::BODY_STATE
                || is_settings(c)
                || rows.last().is_some_and(|l| l.0 >= c)
                || saved_desc(c).is_none_or(|d| d.size() != len)
            {
                return Err(M);
            }
            rows.push((c, r.take(len).ok_or(M)?.to_vec()));
        }
        put.push((number, Entry { parent, before, rows }));
    }
    let n = r.count(r.0.len()).ok_or(M)?;
    let mut blobs = Vec::new();
    for _ in 0..n {
        let len = r.count(MAX_BLOB).ok_or(M)?;
        blobs.push(r.take(len).ok_or(M)?.to_vec());
    }
    if r.0.is_empty() { Ok(Held { next, gone, put, blobs }) } else { Err(M) }
}

/// The first piece with a right hash that starts at or after `from`; none once `vain` is past [`VAIN`] times the length.
fn found<'a>(bytes: &'a [u8], from: usize, vain: &mut usize) -> Option<Piece<'a>> {
    let mut i = from;
    while i + HEAD <= bytes.len() && !spent(bytes, *vain) {
        // By its first byte; `piece_or` looks at the whole mark before anything else.
        i += bytes[i..].iter().position(|&b| b == MARK[0])?;
        if let Some(p) = piece_or(bytes, i, vain) {
            return Some(p);
        }
        i += 1;
    }
    None
}

fn spent(bytes: &[u8], vain: usize) -> bool {
    vain > bytes.len().saturating_mul(VAIN)
}

/// The pieces of a file whose hashes are right, in their order, and whether something lies before or between them. Only
/// the first one's file counts: bytes of another, or of an earlier life of the place on the disk, are none of it. Then how
/// many bytes were hashed in vain; if that is [`spent`], the search ended there and there may be more behind.
fn pieces(bytes: &[u8]) -> (Vec<(bool, Piece<'_>)>, usize) {
    let mut out: Vec<(bool, Piece<'_>)> = Vec::new();
    let mut vain = 0;
    let mut hurt = !is_log(bytes);
    let mut i = if hurt { 0 } else { HEADER };
    while i < bytes.len() {
        let p = match piece_or(bytes, i, &mut vain) {
            Some(p) => p,
            None => {
                hurt = true;
                let Some(p) = found(bytes, i + 1, &mut vain) else { break };
                p
            }
        };
        i = p.end;
        let next = out.last().map(|(_, l)| At { seq: l.at.seq + 1, ..l.at });
        if next.is_some_and(|n| n.file != p.at.file || p.at.seq < n.seq) {
            hurt = true;
            continue;
        }
        hurt |= p.at.seq != next.map_or(0, |n| n.seq);
        out.push((std::mem::take(&mut hurt), p));
    }
    (out, vain)
}

/// Whether the last save in `all`, which ends there, has all its pieces, and each can be read.
fn last_is_whole(all: &[(bool, Piece<'_>)]) -> bool {
    let mut after: Option<&Piece<'_>> = None;
    for (_, p) in all.iter().rev() {
        if after.is_some_and(|a| p.flags & END != 0 || p.at.seq + 1 != a.at.seq)
            || held(p.payload).is_err_and(|e| !e.other_build())
        {
            return false;
        }
        if p.flags & START != 0 {
            return true;
        }
        after = Some(p);
    }
    false
}

/// Reads a file: its last whole save, or what can still be read of it ([`Read::damaged`]). An error when it holds no
/// whole save, or when another build wrote it ([`ContentError::other_build`]).
pub fn read(bytes: &[u8]) -> Result<Read, ContentError> {
    if let Some(v) = newer_format(bytes) {
        return Err(ContentError::Newer(v));
    }
    let (mut all, vain) = pieces(bytes);
    if let Some((_, p)) = all.iter().find(|(_, p)| p.version != VERSION) {
        return Err(ContentError::Newer(p.version));
    }
    // What follows the last whole save was cut off, or is what's left of a cut-off one.
    let saves = all.iter().rposition(|(_, p)| p.flags & END != 0).map_or(0, |k| k + 1);
    all.truncate(saves);
    // A save with a hole is left out, and the home is the one before it. A base has none before it in the file: what is
    // left of it is read.
    let mut hole = false;
    if all.last().is_some_and(|(_, p)| p.flags & BASE == 0)
        && !last_is_whole(&all)
        && let Some(k) = all[..saves - 1].iter().rposition(|(_, p)| p.flags & (END | BASE) != 0)
    {
        all.truncate(k + 1);
        hole = true;
    }
    let last = all.last().ok_or(ContentError::Malformed("no whole save"))?;
    let mut out = Read {
        state: State::default(),
        good: last.1.end,
        tail: last.1.tail(),
        at: At { seq: last.1.at.seq + 1, ..last.1.at },
        time: last.1.time,
        base_time: 0,
        grown: last.1.flags & BASE == 0,
        damaged: hole || spent(bytes, vain),
        gone: BTreeSet::new(),
    };
    for (hurt, p) in &all {
        out.damaged |= hurt;
        let h = match held(p.payload) {
            Ok(h) => h,
            Err(e) if e.other_build() => return Err(e),
            Err(_) => {
                out.damaged = true;
                continue;
            }
        };
        if p.flags & BASE != 0 {
            out.base_time = p.time;
        }
        out.state.next = out.state.next.max(h.next);
        for g in h.gone {
            out.state.objects.remove(&g);
            out.gone.insert(g);
        }
        out.state.objects.extend(h.put);
        out.state.blobs.extend(h.blobs.into_iter().map(|b| (BlobRef::of(&b).hash, b)));
    }
    Ok(out)
}

impl Read {
    /// Takes in what was added to the file since this was read: `tail` is the file from [`Read::good`] on. A save that was
    /// cut off is left out, as [`read`] does. Gives the objects that changed or went, though not those whose bytes only came
    /// now ([`State::lacks`]). `None`, with nothing taken in, when the tail doesn't simply go on from here: then only reading
    /// the whole file says what it holds.
    pub fn go_on(&mut self, tail: &[u8]) -> Option<BTreeSet<u64>> {
        let (mut at, mut from, mut all) = (self.at, 0, Vec::new());
        while let Some(p) = piece(tail, from) {
            if p.at != at || p.version != VERSION || p.flags & BASE != 0 {
                return None;
            }
            at.seq += 1;
            from = p.end;
            all.push(p);
        }
        let mut vain = 0;
        if found(tail, from, &mut vain).is_some() || spent(tail, vain) {
            return None; // whole pieces behind something that is none, or too much to look through: damage
        }
        let saves = all.iter().rposition(|p| p.flags & END != 0).map_or(0, |k| k + 1);
        all.truncate(saves);
        let mut changed = BTreeSet::new();
        let Some(last) = all.last() else { return Some(changed) };
        let (good, seq, time) = (self.good + last.end, last.at.seq + 1, last.time);
        let tail = Tail { from: self.good + last.tail().from, ..last.tail() };
        let all = all.iter().map(|p| held(p.payload)).collect::<Result<Vec<_>, _>>().ok()?;
        for h in all {
            changed.extend(h.gone.iter().copied().chain(h.put.iter().map(|p| p.0)));
            self.gone.extend(&h.gone);
            self.state.apply(&Change { gone: h.gone, put: h.put.into_iter().collect(), blobs: h.blobs }, h.next);
        }
        (self.good, self.tail, self.at.seq, self.time, self.grown) = (good, tail, seq, time, true);
        Some(changed)
    }

    /// For a damaged file: takes from `older`, the file before this one, the objects and blobs this one lacks and doesn't
    /// say went. That file ends as this one's base began, so they are what the damage cost. Gives how many objects; none
    /// if `older` is another file, whose numbers mean other objects.
    pub fn fill_from(&mut self, older: &Read) -> usize {
        if older.at.next_file().file != self.at.file {
            return 0;
        }
        let older = &older.state;
        let before = self.state.objects.len();
        for (n, e) in &older.objects {
            if !self.gone.contains(n) {
                self.state.objects.entry(*n).or_insert_with(|| e.clone());
            }
        }
        for (h, b) in &older.blobs {
            self.state.blobs.entry(*h).or_insert_with(|| b.clone());
        }
        self.state.next = self.state.next.max(older.next);
        self.state.objects.len() - before
    }
}

/// Every whole save in a file, oldest first: when it was made, and how long the file is up to its end. `read` of that
/// much of the file is the home as it was then.
pub fn saves(bytes: &[u8]) -> Vec<(i64, usize)> {
    pieces(bytes).0.iter().filter(|(_, p)| p.flags & END != 0).map(|(_, p)| (p.time, p.end)).collect()
}

/// What [`State::change_to`] gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub change: Change,
    /// The first number not used yet.
    pub next: u64,
    /// The number of each of the content's items.
    pub numbers: Vec<u64>,
}

impl State {
    /// The content, and each item's number. Siblings stand in their order. Of a damaged file, an object whose parent is
    /// missing becomes a top-level one, one whose place among its siblings is lost goes behind them, and a row that names
    /// bytes for the simulation which the file doesn't have is left out: a home that holds one couldn't be opened, nor
    /// saved again. Any other bytes may be missing: a picture that hadn't come yet when the home was saved.
    pub fn content(&self) -> (Content, Vec<u64>) {
        let mut under: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        let mut tops = Vec::new();
        for (&n, e) in &self.objects {
            match e.parent.filter(|p| self.objects.contains_key(p)) {
                Some(p) => under.entry(p).or_default().push(n),
                None => tops.push(n),
            }
        }
        for v in under.values_mut() {
            let after: HashMap<Option<u64>, u64> = v.iter().map(|n| (self.objects[n].before, *n)).collect();
            let mut order = Vec::with_capacity(v.len());
            let mut seen = BTreeSet::new();
            let mut at = None;
            while let Some(&n) = after.get(&at).filter(|n| seen.insert(**n)) {
                order.push(n);
                at = Some(n);
            }
            order.extend(v.iter().filter(|n| !seen.contains(n)));
            *v = order;
        }
        let mut c = Content::default();
        let mut numbers = Vec::with_capacity(self.objects.len());
        let mut wanted = BTreeSet::new();
        let mut placed = BTreeSet::new();
        // Depth first, each with its item's index as its children's parent. What isn't reached (a circle, which only a
        // damaged file can have) starts anew as a top-level object.
        for start in tops.into_iter().chain(self.objects.keys().copied()) {
            let mut stack = vec![(start, None)];
            while let Some((n, parent)) = stack.pop() {
                if !placed.insert(n) {
                    continue;
                }
                let e = &self.objects[&n];
                let i = c.items.len() as u32;
                let mut rows = Vec::with_capacity(e.rows.len());
                for (id, row) in &e.rows {
                    let refs = self.named(*id, row);
                    if refs.iter().all(|(r, sim)| !sim || r.len == 0 || self.blobs.contains_key(&r.hash)) {
                        wanted.extend(refs.iter().map(|r| r.0.hash));
                        rows.push((*id, row.clone()));
                    }
                }
                c.items.push(Item { parent, rows });
                numbers.push(n);
                stack.extend(under.get(&n).into_iter().flatten().rev().map(|&k| (k, Some(i))));
            }
        }
        c.blobs = wanted.iter().filter_map(|h| Some((*h, self.blobs.get(h)?.clone()))).collect();
        (c, numbers)
    }

    /// What a map shows of top-level object `n` ([`Content::top_view`]); `None` if it isn't one. Reads that object only.
    pub fn top_view(&self, n: u64) -> Option<TopView> {
        let e = self.objects.get(&n).filter(|e| e.parent.is_none())?;
        let shown = [ComponentId::TRANSFORM, ids::NAME, ids::SHAPE, ids::FOLDER];
        let rows: Vec<_> = e.rows.iter().filter(|r| shown.contains(&r.0)).cloned().collect();
        let mut one = Content::default();
        for (id, row) in rows.iter().filter(|r| r.0 == ids::NAME) {
            one.blobs.extend(self.held_by(*id, row));
        }
        one.items.push(Item { parent: None, rows });
        one.top_view(0)
    }

    /// The bytes this row names that are here, by their hashes.
    fn held_by(&self, id: ComponentId, row: &[u8]) -> impl Iterator<Item = ([u8; 32], Vec<u8>)> {
        self.named(id, row).into_iter().filter_map(|(r, _)| Some((r.hash, self.blobs.get(&r.hash)?.clone())))
    }

    /// The hashes of the bytes that object `n`'s rows of the components `of` name and that aren't here: a save that comes
    /// later can bring them, without the object.
    pub fn lacks(&self, n: u64, of: &[ComponentId]) -> BTreeSet<[u8; 32]> {
        let rows = self.objects.get(&n).into_iter().flat_map(|e| &e.rows).filter(|r| of.contains(&r.0));
        let named = rows.flat_map(|(id, row)| self.named(*id, row)).map(|(r, _)| r.hash);
        named.filter(|h| !self.blobs.contains_key(h)).collect()
    }

    /// The objects `some`, and of their rows those of the components `keep` picks, as content of their own with the bytes
    /// they name, and each item's number. One whose parent isn't among them is a top-level one. Costs those objects, not
    /// the home.
    pub fn part(&self, some: &BTreeSet<u64>, keep: impl Fn(ComponentId) -> bool) -> (Content, Vec<u64>) {
        let mut part = State { next: self.next, ..State::default() };
        for (n, e) in some.iter().filter_map(|n| Some((*n, self.objects.get(n)?))) {
            let rows: Vec<_> = e.rows.iter().filter(|r| keep(r.0)).cloned().collect();
            for (id, row) in &rows {
                part.blobs.extend(self.held_by(*id, row));
            }
            part.objects.insert(n, Entry { parent: e.parent, before: e.before, rows });
        }
        part.content()
    }

    /// The bytes this row names, here or not, and whether the simulation reads them.
    fn named(&self, id: ComponentId, row: &[u8]) -> Vec<(BlobRef, bool)> {
        saved_desc(id).map(|d| blobs_of(d, row, |r| self.blobs.get(&r.hash))).unwrap_or_default()
    }

    /// The change from this state to `content`, for a home that isn't running (an object kept from another domain, or
    /// moved on the map): a top-level object that is here with everything under it as it was keeps its numbers; one that
    /// stands where another of the same build stood takes its numbers; any other is new. Reads the whole home, and holds
    /// only what differs.
    pub fn change_to(&self, content: &Content) -> Changed {
        let (here, old) = self.content();
        let mut known: HashMap<[u8; 32], VecDeque<Range<usize>>> = HashMap::new();
        for r in subtrees(&here) {
            known.entry(digest(&here, r.clone())).or_default().push_back(r);
        }
        let mut numbers = vec![0; content.items.len()];
        let mut keep = BTreeSet::new();
        let mut differ = Vec::new();
        for r in subtrees(content) {
            match known.get_mut(&digest(content, r.clone())).and_then(VecDeque::pop_front) {
                Some(was) => {
                    numbers[r].copy_from_slice(&old[was.clone()]);
                    keep.insert(was.start);
                }
                None => differ.push(r),
            }
        }
        let mut left: VecDeque<Range<usize>> =
            subtrees(&here).into_iter().filter(|r| !keep.contains(&r.start)).collect();
        let build = |c: &Content, r: &Range<usize>| -> Vec<Option<u32>> {
            c.items[r.clone()].iter().map(|i| i.parent.map(|p| p - r.start as u32)).collect()
        };
        let mut change = Change::default();
        let mut next = self.next;
        for r in differ {
            match left.iter().position(|l| build(&here, l) == build(content, &r)).and_then(|k| left.remove(k)) {
                Some(was) => numbers[r.clone()].copy_from_slice(&old[was]),
                None => {
                    r.clone().zip(next..).for_each(|(i, n)| numbers[i] = n);
                    next += r.len() as u64;
                }
            }
            change.put.extend(entries(content, r, &numbers).filter(|(n, e)| self.objects.get(n) != Some(e)));
        }
        let used: BTreeSet<u64> = numbers.iter().copied().collect();
        change.gone = self.objects.keys().filter(|n| !used.contains(n)).copied().collect();
        change.blobs = self.lacking(content);
        Changed { change, next, numbers }
    }

    fn lacking(&self, content: &Content) -> Vec<Vec<u8>> {
        content.blobs.iter().filter(|(h, _)| !self.blobs.contains_key(*h)).map(|(_, b)| b.clone()).collect()
    }

    /// The change that adds `piece`'s objects to this home as new ones. Looks at nothing that is here, so it costs the
    /// piece.
    pub fn add(&self, piece: &Content) -> Changed {
        let numbers: Vec<u64> = (self.next..).take(piece.items.len()).collect();
        let put = entries(piece, 0..piece.items.len(), &numbers).collect();
        let change = Change { gone: Vec::new(), put, blobs: self.lacking(piece) };
        Changed { change, next: self.next + numbers.len() as u64, numbers }
    }

    /// The change that moves top-level object `n` as [`Content::move_top`] does; empty if it is there already, `None` if
    /// it isn't one that can be moved. Looks at that object only.
    pub fn move_top(&self, n: u64, x: f64, z: f64) -> Option<Change> {
        let was = self.objects.get(&n).filter(|e| e.parent.is_none())?;
        let mut one = Content { items: vec![Item { parent: None, rows: was.rows.clone() }], ..Content::default() };
        if !one.move_top(0, x, z) {
            return None;
        }
        let now = Entry { rows: one.items.pop()?.rows, ..was.clone() };
        let put = (now != *was).then_some((n, now)).into_iter().collect();
        Some(Change { put, ..Change::default() })
    }

    /// Makes the change here, as reading the file with it would.
    pub fn apply(&mut self, change: &Change, next: u64) {
        for g in &change.gone {
            self.objects.remove(g);
        }
        self.objects.extend(change.put.iter().map(|(n, e)| (*n, e.clone())));
        self.blobs.extend(change.blobs.iter().map(|b| (BlobRef::of(b).hash, b.clone())));
        self.next = self.next.max(next);
    }

    /// This state as a base, its blobs only those a row names.
    pub fn base(&self) -> Change {
        let (c, _) = self.content();
        Change { gone: Vec::new(), put: self.objects.clone(), blobs: c.blobs.into_values().collect() }
    }
}

/// The items `r` of `c`, whole top-level objects, as a file has them under their `numbers`.
fn entries<'a>(c: &'a Content, r: Range<usize>, numbers: &'a [u64]) -> impl Iterator<Item = (u64, Entry)> + 'a {
    let mut last: HashMap<u32, u64> = HashMap::new();
    r.map(move |i| {
        let it = &c.items[i];
        let parent = it.parent.map(|p| numbers[p as usize]);
        let before = it.parent.and_then(|p| last.insert(p, numbers[i]));
        (numbers[i], Entry { parent, before, rows: it.rows.clone() })
    })
}

/// The items of each top-level object with what is under it.
fn subtrees(c: &Content) -> Vec<Range<usize>> {
    let tops: Vec<usize> = c.tops().map(|t| t as usize).collect();
    let ends = tops.iter().skip(1).copied().chain([c.items.len()]);
    tops.iter().copied().zip(ends).map(|(a, b)| a..b).collect()
}

/// What the items `r` of `c` are, wherever they stand in it.
fn digest(c: &Content, r: Range<usize>) -> [u8; 32] {
    let mut w = Vec::new();
    for it in &c.items[r.clone()] {
        w.extend_from_slice(&it.parent.map_or(u32::MAX, |p| p - r.start as u32).to_le_bytes());
        w.extend_from_slice(&(it.rows.len() as u32).to_le_bytes());
        for (c, b) in &it.rows {
            w.extend_from_slice(&c.0.to_le_bytes());
            w.extend_from_slice(&(b.len() as u64).to_le_bytes());
            w.extend_from_slice(b);
        }
    }
    BlobRef::of(&w).hash
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (@engine-architect) A file full of marks that each claim the whole rest is given up on after a few times its own
    /// length: without the limit it is hashed thousands of times over, hours for a file of 256 MiB. What was read before
    /// that opens, as damaged.
    #[test]
    fn a_file_full_of_false_pieces_is_given_up_on() {
        let mut state = State::default();
        let c = crate::test_util::shelves();
        let Changed { change, next, .. } = state.change_to(&c);
        state.apply(&change, next);
        let mut whole = header();
        whole.extend(encode(&mut At::first([7; 8]), &change, next, 0, true));

        let mut b = whole.clone();
        let to = b.len() + (2 << 20);
        while b.len() + HEAD < to {
            let rest = (to - b.len() - HEAD) as u64;
            b.extend_from_slice(&MARK);
            b.resize(b.len() + HEAD - MARK.len() - 8, 0);
            b.extend_from_slice(&rest.to_le_bytes());
        }
        b.resize(to, 0);
        let (all, vain) = pieces(&b);
        assert!(!all.is_empty() && spent(&b, vain), "{vain} of {}", b.len());
        assert!(vain <= b.len() * (VAIN + 1), "{vain} of {}: hashed on past the limit", b.len());
        let r = read(&b).unwrap();
        assert!(r.damaged);
        assert_eq!((r.state, r.good), (state, whole.len()));
        assert!(read(&whole).unwrap().go_on(&b[whole.len()..]).is_none(), "and nothing is written behind it");
    }

    /// Damage in every piece at once stays far below the limit, so it never ends a search that could still find something.
    #[test]
    fn damage_in_every_piece_costs_one_length() {
        let c = crate::test_util::big_home(6000, 0, 0);
        let Changed { change, next, .. } = State::default().change_to(&c);
        let mut b = header();
        b.extend(encode(&mut At::first([7; 8]), &change, next, 0, true));
        let ends: Vec<usize> = pieces(&b).0.iter().map(|(_, p)| p.end).collect();
        assert!(ends.len() > 3, "{}", ends.len());
        for e in ends {
            b[e - 1] ^= 1;
        }
        let (all, vain) = pieces(&b);
        assert!(all.is_empty() && vain > b.len() / 2 && vain <= b.len(), "{vain} of {}", b.len());
    }
}
