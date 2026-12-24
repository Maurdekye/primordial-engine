//! A saved home as a file that only grows (design `home-file-design.md`, @domain-eng; Isolation Invariance): each save
//! adds what changed since the one before, so it costs what changed, however large the home is. This module is the
//! bytes; pe-app's `home` is the file.
//!
//! - **The file** is [`crate::content::MAGIC`], [`VERSION`], then **pieces**. A save is one or more of them, the last marked as its end;
//!   the first save, the **base**, holds the whole home. What is in the file is never changed.
//! - **Objects have numbers** in it, which are short, and which objects have that never were in a world. A number is never
//!   used twice, and a new base keeps them.
//! - **An object keeps its id** ([`Entry::id`]): a home opens with the ids it was saved with. One without gets one as the
//!   home opens, and the first save after that writes it down.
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
//! - **Scripts** ([`crate::saved_scripts`]) are in it beside the objects: a save has each script that is new or changed,
//!   whole but for its rows and settings, which are with the object they are on. Their layouts are the script's, so a row
//!   whose script can't be read is left out as the home opens.
//! - **A link to an object** is the object's number plus one, so that none is the empty link.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;

pub use live::{Next, Tracker, unsaved_scripts};

use pe_core::ObjectId;
use pe_sim::{ComponentDesc, ComponentId, LinkType, Place};

use crate::components::{BlobRef, ids};
use crate::content::{
    Content, ContentError, Item, MAGIC, MAX_BLOB, MAX_ROWS, Rd, TopView, blobs_of, item_at, readable,
};
use crate::edit::MAX_ROW_BYTES;
use crate::guests::Maker;
use crate::links::{links, relink, typed};
use crate::saved::{is_settings, saved_desc};
use crate::saved_scripts::{Kept, ModeOn, Scripts, modes_bytes, modes_from, row_fits};
use crate::script::AssetId;

mod live;

/// The format version this build writes, after [`MAGIC`] and in every piece. A growing file starts as content does and
/// has a number far above content's, so every build that knows only content's takes it for a later version's home and
/// leaves it alone ([`Content::newer_format`]).
pub const VERSION: u16 = 0x0107;
/// v0.3.0's, which has no scripts. Only read: such a file is written anew at the next save, never added to, since that build
/// looks at a file's first bytes alone before it writes over one.
const BEFORE_SCRIPTS: u16 = 0x0101;
/// The one with scripts and without objects' ids, likewise only read.
const BEFORE_IDS: u16 = 0x0102;
/// The one with ids and without who made what and whose each script is, likewise only read: whatever is in it counts as
/// nobody's.
const BEFORE_MAKERS: u16 = 0x0103;
/// The one with makers and the old look and solid in one ([`crate::convert`]). Only read, too: its rows are converted, and
/// what is added to a file is not.
const BEFORE_RENDERERS: u16 = 0x0104;
/// The one with renderers, in which an object names the sibling before it instead of its own place ([`Entry::place`]), and
/// doesn't say when it was made. Only read, too: its objects get places in the order they had.
const BEFORE_PLACES: u16 = 0x0105;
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
    /// Its id in the home's world; `NONE` for one that hasn't been in it since it was added, or since an older version.
    pub id: ObjectId,
    /// The number of the object it is under.
    pub parent: Option<u64>,
    /// Where it stands among its siblings; [`Place::NONE`] for a top-level object, whose order means nothing. It is the
    /// world's own, so an object is saved again only when it moved itself.
    pub place: Place,
    /// When it was made, by the world too ([`pe_sim::Node::made`]).
    pub made: u32,
    /// Its rows, as [`Item::rows`], its scripts' rows after them. Links are numbers ([`at_number`]).
    pub rows: Vec<(ComponentId, Vec<u8>)>,
    /// Its per-player settings, in order.
    pub modes: Vec<ModeOn>,
    /// Who made it, but for what world logic made.
    pub maker: Option<Maker>,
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
    /// The scripts that are new or changed, and those that went.
    pub scripts: Vec<Kept>,
    pub scripts_gone: Vec<AssetId>,
    /// How many steps the domain has made ([`Content::steps`]), if that is saved. It goes with any other change; by itself
    /// it is one only where the caller says so ([`Next::closing`]).
    pub steps: Option<u64>,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.gone.is_empty()
            && self.put.is_empty()
            && self.blobs.is_empty()
            && self.scripts.is_empty()
            && self.scripts_gone.is_empty()
            && self.steps.is_none()
    }
}

/// The home as a file has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub objects: BTreeMap<u64, Entry>,
    pub blobs: BTreeMap<[u8; 32], Vec<u8>>,
    /// The next number that was never used.
    pub next: u64,
    pub scripts: BTreeMap<AssetId, Kept>,
    pub steps: u64,
    /// Scripts in it that this build can't read ([`Content::unread`]).
    pub unread: Vec<String>,
}

/// Object `n` as a link in the file holds it.
pub(crate) fn at_number(n: u64) -> ObjectId {
    ObjectId::from_u128(u128::from(n) + 1)
}

/// The object a link in the file names.
fn number_at(id: ObjectId) -> Option<u64> {
    u64::try_from(id.to_u128().checked_sub(1)?).ok()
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
        held(p.payload, p.version)?;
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
    /// An older version wrote it: it can be read and not added to.
    pub old: bool,
    /// Part of what stands before `good` can't be read: objects may be missing, or older than they were.
    pub damaged: bool,
    /// The numbers the file says went, so that [`Read::fill_from`] doesn't bring them back.
    pub gone: BTreeSet<u64>,
    pub scripts_gone: BTreeSet<AssetId>,
}

/// The first bytes of a new file.
pub fn header() -> Vec<u8> {
    [&MAGIC[..], &VERSION.to_le_bytes()].concat()
}

/// The version of a saved home a later build wrote, in one piece ([`Content::encode`]) or growing, by its first bytes;
/// `None` for any other.
pub fn newer_format(head: &[u8]) -> Option<u16> {
    let v = version(head)?;
    (!is_log(head) && v > crate::content::VERSION).then_some(v)
}

/// Whether `head` starts a growing file that this build reads.
pub fn is_log(head: &[u8]) -> bool {
    version(head).is_some_and(known)
}

fn known(version: u16) -> bool {
    [BEFORE_SCRIPTS, BEFORE_IDS, BEFORE_MAKERS, BEFORE_RENDERERS, BEFORE_PLACES, VERSION].contains(&version)
}

/// Which file a growing file is ([`At::file`]), by its first [`NAMED`] bytes.
pub fn file_of(head: &[u8]) -> Option<[u8; 16]> {
    let p = head.get(HEADER..NAMED).filter(|p| is_log(head) && p.starts_with(&MARK))?;
    p[48..].try_into().ok()
}

fn version(head: &[u8]) -> Option<u16> {
    head.strip_prefix(MAGIC)?.first_chunk().map(|v| u16::from_le_bytes(*v))
}

fn entry_size(e: &Entry) -> usize {
    109 + e.rows.iter().map(|r| 6 + r.1.len()).sum::<usize>() + 52 * e.modes.len()
}

/// What one piece of a save says.
#[derive(Default)]
struct Part<'a> {
    gone: Vec<u64>,
    put: Vec<(u64, &'a Entry)>,
    blobs: Vec<&'a [u8]>,
    scripts: Vec<Vec<u8>>,
    scripts_gone: Vec<&'a AssetId>,
    steps: Option<u64>,
}

/// The pieces of one save, `at` moved on behind them. `next` is the first number not used yet, and `base` says that this
/// is the whole home. An empty change that is no base gives nothing.
pub fn encode(at: &mut At, change: &Change, next: u64, time: i64, base: bool) -> Vec<u8> {
    encode_as(VERSION, at, change, next, time, base)
}

fn encode_as(version: u16, at: &mut At, change: &Change, next: u64, time: i64, base: bool) -> Vec<u8> {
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
        parts[k].blobs.push(b);
    }
    for s in &change.scripts {
        let b = s.encode(version > BEFORE_MAKERS);
        let k = part(&mut parts, b.len() + 4);
        parts[k].scripts.push(b);
    }
    for a in &change.scripts_gone {
        let k = part(&mut parts, a.len());
        parts[k].scripts_gone.push(a);
    }
    for &g in &change.gone {
        let k = part(&mut parts, 8);
        parts[k].gone.push(g);
    }
    for (&n, e) in &change.put {
        let k = part(&mut parts, entry_size(e));
        parts[k].put.push((n, e));
    }
    if parts.is_empty() {
        parts.push(Default::default()); // an empty home's base, or the steps alone
    }
    let last = parts.len() - 1;
    parts[last].steps = change.steps;
    for (k, one) in parts.iter().enumerate() {
        let flags = if k == 0 { START } else { 0 } | if k == last { END } else { 0 } | if base { BASE } else { 0 };
        let p = payload(version, next, one);
        let mut covered = Vec::with_capacity(COVERED + p.len());
        covered.extend_from_slice(&at.file);
        covered.extend_from_slice(&at.seq.to_le_bytes());
        covered.extend_from_slice(&version.to_le_bytes());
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

fn payload(version: u16, next: u64, part: &Part<'_>) -> Vec<u8> {
    let Part { gone, put, blobs, scripts, scripts_gone, steps } = part;
    let mut w = next.to_le_bytes().to_vec();
    // A row of a component no save may hold can't be labelled, so it is left out, as `Content::encode` does. A script's
    // component has an id that follows from its layout, so it needs no other label.
    let label = |c: ComponentId| if is_script(c) { Some(0) } else { saved_desc(c).map(|d| d.schema_hash()) };
    let table: BTreeMap<ComponentId, u64> =
        (put.iter().flat_map(|(_, e)| &e.rows)).filter_map(|r| Some((r.0, label(r.0)?))).collect();
    let index: Vec<ComponentId> = table.keys().copied().collect();
    w.extend_from_slice(&(table.len() as u64).to_le_bytes());
    for (c, hash) in &table {
        w.extend_from_slice(&c.0.to_le_bytes());
        w.extend_from_slice(&hash.to_le_bytes());
    }
    w.extend_from_slice(&(gone.len() as u64).to_le_bytes());
    gone.iter().for_each(|g| w.extend_from_slice(&g.to_le_bytes()));
    w.extend_from_slice(&(put.len() as u64).to_le_bytes());
    let before = if version > BEFORE_PLACES { HashMap::new() } else { before(put) };
    for (n, e) in put {
        for x in [*n, e.parent.unwrap_or(NONE)] {
            w.extend_from_slice(&x.to_le_bytes());
        }
        if version > BEFORE_PLACES {
            w.extend_from_slice(&e.place.to_u128().to_le_bytes());
            w.extend_from_slice(&e.made.to_le_bytes());
        } else {
            w.extend_from_slice(&before.get(n).copied().unwrap_or(NONE).to_le_bytes());
        }
        let rows: Vec<_> = e.rows.iter().filter_map(|(c, b)| Some((index.binary_search(c).ok()?, b))).collect();
        w.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for (c, bytes) in rows {
            w.extend_from_slice(&(c as u16).to_le_bytes());
            w.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            w.extend_from_slice(bytes);
        }
        if version > BEFORE_SCRIPTS {
            let modes = modes_bytes(&e.modes);
            w.extend_from_slice(&(modes.len() as u32).to_le_bytes());
            w.extend_from_slice(&modes);
        }
        if version > BEFORE_IDS {
            w.extend_from_slice(&e.id.to_u128().to_le_bytes());
        }
        if version > BEFORE_MAKERS {
            w.extend_from_slice(&Maker::bytes(e.maker.as_ref()));
        }
    }
    w.extend_from_slice(&(blobs.len() as u64).to_le_bytes());
    for b in blobs {
        w.extend_from_slice(&(b.len() as u64).to_le_bytes());
        w.extend_from_slice(b);
    }
    if version == BEFORE_SCRIPTS {
        return w;
    }
    w.extend_from_slice(&(scripts.len() as u64).to_le_bytes());
    for s in scripts {
        w.extend_from_slice(&(s.len() as u64).to_le_bytes());
        w.extend_from_slice(s);
    }
    w.extend_from_slice(&(scripts_gone.len() as u64).to_le_bytes());
    scripts_gone.iter().for_each(|a| w.extend_from_slice(&a[..]));
    w.push(u8::from(steps.is_some()));
    w.extend_from_slice(&steps.unwrap_or(0).to_le_bytes());
    w
}

/// The sibling before each of `put`, as the versions up to [`BEFORE_PLACES`] have it.
fn before(put: &[(u64, &Entry)]) -> HashMap<u64, u64> {
    let mut all: Vec<_> = put.iter().filter_map(|(n, e)| Some((e.parent?, e.place, *n))).collect();
    all.sort_unstable();
    all.windows(2).filter(|w| w[0].0 == w[1].0).map(|w| (w[1].2, w[0].2)).collect()
}

fn is_script(c: ComponentId) -> bool {
    c.0 >= ComponentId::FIRST_USER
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
    change: Change,
    /// Scripts that can't be read: another build of this version wrote them, or wrongly.
    unread: Vec<String>,
    /// Of each object in `change`, the sibling before it, in a version up to [`BEFORE_PLACES`].
    before: Vec<(u64, Option<u64>)>,
}

fn held(payload: &[u8], version: u16) -> Result<Held, ContentError> {
    const M: ContentError = ContentError::Malformed("a piece of a save");
    let mut r = Rd(payload);
    let u64_ = |r: &mut Rd| r.take(8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes).ok_or(M);
    let next = u64_(&mut r)?;
    let n = r.count(MAX_ROWS).ok_or(M)?;
    let mut table = Vec::with_capacity(n);
    for _ in 0..n {
        let c = ComponentId(r.u128().ok_or(M)?);
        // The bytes are sound (their hash was right), so a component this build doesn't know is another build's.
        match u64_(&mut r)? {
            0 if is_script(c) && version > BEFORE_SCRIPTS => {}
            hash => readable(c, hash)?,
        }
        table.push(c);
    }
    // Every count is of things that take at least a byte, so none asks for more memory than the piece is long.
    let n = r.count(r.0.len()).ok_or(M)?;
    let gone = (0..n).map(|_| u64_(&mut r)).collect::<Result<_, _>>()?;
    let n = r.count(r.0.len()).ok_or(M)?;
    let (mut put, mut before) = (BTreeMap::new(), Vec::new());
    let some = |x: u64| (x != NONE).then_some(x);
    for _ in 0..n {
        let (number, parent) = (u64_(&mut r)?, some(u64_(&mut r)?));
        let (mut place, mut made) = (Place::NONE, 0);
        if version > BEFORE_PLACES {
            place = Place::from_u128(r.u128().ok_or(M)?);
            made = r.u32().ok_or(M)?;
        } else {
            before.push((number, some(u64_(&mut r)?)));
        }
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
                || [ids::BODY_STATE, ids::MADE].contains(&c)
                || is_settings(c)
                || rows.last().is_some_and(|l| l.0 >= c)
                || (!is_script(c) && saved_desc(c).is_none_or(|d| d.size() != len))
            {
                return Err(M);
            }
            rows.push((c, r.take(len).ok_or(M)?.to_vec()));
        }
        let mut modes = Vec::new();
        if version > BEFORE_SCRIPTS {
            let len = r.u32().ok_or(M)? as usize;
            modes = r.take(len).and_then(modes_from).ok_or(M)?;
        }
        let id = if version > BEFORE_IDS { r.u128().ok_or(M)? } else { 0 };
        let maker = if version > BEFORE_MAKERS { Maker::from(|n| r.take(n)).ok_or(M)? } else { None };
        put.insert(number, Entry { id: ObjectId::from_u128(id), parent, place, made, rows, modes, maker });
    }
    let n = r.count(r.0.len()).ok_or(M)?;
    let mut blobs = Vec::new();
    for _ in 0..n {
        let len = r.count(MAX_BLOB).ok_or(M)?;
        blobs.push(r.take(len).ok_or(M)?.to_vec());
    }
    let mut change = Change { gone, put, blobs, ..Change::default() };
    let mut unread = Vec::new();
    if version > BEFORE_SCRIPTS {
        for _ in 0..r.count(r.0.len()).ok_or(M)? {
            let len = r.count(r.0.len()).ok_or(M)?;
            let one = r.take(len).ok_or(M)?;
            match Kept::decode(one, version > BEFORE_MAKERS) {
                Some(k) => change.scripts.push(k),
                None => unread.push(unread_name(one.get(..32).unwrap_or(one))),
            }
        }
        for _ in 0..r.count(r.0.len() / 32).ok_or(M)? {
            change.scripts_gone.push(r.take(32).and_then(|a| a.try_into().ok()).ok_or(M)?);
        }
        let has = r.take(1).ok_or(M)?[0];
        let steps = u64_(&mut r)?;
        change.steps = match has {
            0 if steps == 0 => None,
            1 => Some(steps),
            _ => return Err(M),
        };
    }
    if r.0.is_empty() { Ok(Held { next, change, unread, before }) } else { Err(M) }
}

/// A script that can't be read, for [`Content::unread`].
fn unread_name(asset: &[u8]) -> String {
    let hex: String = asset.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("script {hex}")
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
            || held(p.payload, p.version).is_err_and(|e| !e.other_build())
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
    // One file is all of one version.
    let first = all.first().map_or(VERSION, |(_, p)| p.version);
    if let Some((_, p)) = all.iter().find(|(_, p)| p.version != first || !known(p.version)) {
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
        old: first != VERSION,
        damaged: hole || spent(bytes, vain),
        gone: BTreeSet::new(),
        scripts_gone: BTreeSet::new(),
    };
    let mut before: HashMap<u64, Option<u64>> = HashMap::new();
    for (hurt, p) in &all {
        out.damaged |= hurt;
        let h = match held(p.payload, p.version) {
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
        before.extend(h.before.iter().copied());
        out.take(h);
    }
    if first <= BEFORE_PLACES {
        out.state.places_from(&before);
    }
    Ok(out)
}

impl Read {
    /// The home this holds, with what an older version wrote turned into what it is now ([`crate::convert`]). Its items are
    /// those of [`State::content`] only in a file that can go on ([`Read::old`]).
    pub fn content(&self) -> Content {
        crate::convert::convert(self.state.content().0)
    }

    fn take(&mut self, h: Held) {
        self.gone.extend(&h.change.gone);
        self.scripts_gone.extend(&h.change.scripts_gone);
        self.state.unread.extend(h.unread);
        self.state.apply(h.change, h.next);
    }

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
        let all = all.iter().map(|p| held(p.payload, p.version)).collect::<Result<Vec<_>, _>>().ok()?;
        for h in all {
            changed.extend(h.change.gone.iter().chain(h.change.put.keys()));
            self.take(h);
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
        for (a, s) in &older.scripts {
            if !self.scripts_gone.contains(a) {
                self.state.scripts.entry(*a).or_insert_with(|| s.clone());
            }
        }
        self.state.steps = self.state.steps.max(older.steps);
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
    /// missing becomes a top-level one, and a row that names
    /// bytes for the simulation which the file doesn't have is left out: a home that holds one couldn't be opened, nor
    /// saved again. Any other bytes may be missing: a picture that hadn't come yet when the home was saved. A script without
    /// its source is left out and said ([`Content::unread`]), and so are the rows of a script that isn't here, which are
    /// counted ([`Content::skipped_rows`]). A link to an object that isn't here is empty.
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
            v.sort_by_key(|n| (self.objects[n].place, *n));
        }
        let mut c = Content { unread: self.unread.clone(), ..Content::default() };
        let mut numbers = Vec::with_capacity(self.objects.len());
        let mut ids = Vec::with_capacity(self.objects.len());
        let mut places = Vec::with_capacity(self.objects.len());
        let mut made = Vec::with_capacity(self.objects.len());
        let mut wanted = BTreeSet::new();
        let (scripts, without): (Vec<&Kept>, Vec<&Kept>) =
            self.scripts.values().partition(|k| self.blobs.contains_key(&k.script.source.hash));
        c.unread.extend(without.iter().map(|k| unread_name(&k.script.asset)));
        let descs: HashMap<ComponentId, &ComponentDesc> =
            scripts.iter().flat_map(|k| &k.script.components).map(|d| (d.id(), d)).collect();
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
                    let own = descs.get(id).copied().filter(|d| row_fits(d, row));
                    let desc = if is_script(*id) { own } else { saved_desc(*id) };
                    let Some(desc) = desc else {
                        c.skipped_rows += 1;
                        continue;
                    };
                    let refs = blobs_of(desc, row, |r| self.blobs.get(&r.hash));
                    if refs.iter().all(|(r, sim)| !sim || r.len == 0 || self.blobs.contains_key(&r.hash)) {
                        wanted.extend(refs.iter().map(|r| r.0.hash));
                        if is_script(*id) {
                            c.scripts.rows.push((i, *id, row.clone()));
                        } else {
                            rows.push((*id, row.clone()));
                        }
                    }
                }
                let ours = |m: &&ModeOn| !is_script(m.0) || descs.contains_key(&m.0);
                c.scripts.modes.extend(e.modes.iter().filter(ours).map(|m| ((i, m.0, m.1), m.2)));
                c.makers.extend(e.maker.map(|m| (i, m)));
                c.items.push(Item { parent, rows });
                ids.push(e.id);
                places.push(if parent.is_some() { e.place } else { Place::NONE });
                made.push(e.made);
                numbers.push(n);
                stack.extend(under.get(&n).into_iter().flatten().rev().map(|&k| (k, Some(i))));
            }
        }
        c.set_ids(ids);
        c.set_places(places);
        c.set_made(made);
        // Only now has every object its place.
        let at: HashMap<u64, u32> = numbers.iter().zip(0..).map(|(n, i)| (*n, i)).collect();
        let to = |id| number_at(id).and_then(|n| at.get(&n)).map_or(ObjectId::NONE, |i| crate::content::at_item(*i));
        for (id, row) in c.items.iter_mut().flat_map(|it| &mut it.rows) {
            saved_desc(*id).into_iter().for_each(|d| relink(d, row, to));
        }
        for (_, id, row) in &mut c.scripts.rows {
            relink(descs[id], row, to);
        }
        for k in &scripts {
            wanted.insert(k.script.source.hash);
            c.scripts.scripts.push(k.script.clone());
            c.scripts.pins.extend(k.pins.iter().map(|(k, r)| (k.clone(), *r)));
        }
        c.steps = self.steps;
        c.blobs = wanted.iter().filter_map(|h| Some((*h, self.blobs.get(h)?.clone()))).collect();
        (c, numbers)
    }

    /// Gives every object that is under another a place, in the order that `before` says: of each object, the sibling before
    /// it. One whose place there is lost (of a damaged file) goes behind the others.
    fn places_from(&mut self, before: &HashMap<u64, Option<u64>>) {
        let mut under: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for (&n, e) in &self.objects {
            under.entry(e.parent.unwrap_or(NONE)).or_default().push(n);
        }
        under.remove(&NONE);
        for v in under.into_values() {
            let after: HashMap<Option<u64>, u64> = v.iter().map(|n| (before.get(n).copied().flatten(), *n)).collect();
            let mut order = Vec::with_capacity(v.len());
            let mut seen = BTreeSet::new();
            let mut at = None;
            while let Some(&n) = after.get(&at).filter(|n| seen.insert(**n)) {
                order.push(n);
                at = Some(n);
            }
            order.extend(v.iter().filter(|n| !seen.contains(n)));
            let mut last = None;
            for n in order {
                let place = Place::after(last);
                last = Some(place);
                self.objects.get_mut(&n).expect("one of them").place = place;
            }
        }
    }

    /// What a map shows of top-level object `n` ([`Content::top_view`]); `None` if it isn't one. Reads that object only.
    pub fn top_view(&self, n: u64) -> Option<TopView> {
        let e = self.objects.get(&n).filter(|e| e.parent.is_none())?;
        let shown = [ComponentId::TRANSFORM, ids::NAME, ids::RENDERER, ids::COLLIDER, ids::FOLDER];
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
    /// they name, and each item's number. One whose parent isn't among them is a top-level one. Their
    /// settings and the scripts whose rows are kept come along. Costs those objects, not
    /// the home.
    pub fn part(&self, some: &BTreeSet<u64>, keep: impl Fn(ComponentId) -> bool) -> (Content, Vec<u64>) {
        let mut part = State { next: self.next, steps: self.steps, ..State::default() };
        let mut of: BTreeSet<ComponentId> = BTreeSet::new();
        for (n, e) in some.iter().filter_map(|n| Some((*n, self.objects.get(n)?))) {
            let rows: Vec<_> = e.rows.iter().filter(|r| keep(r.0)).cloned().collect();
            for (id, row) in &rows {
                part.blobs.extend(self.held_by(*id, row));
            }
            of.extend(rows.iter().map(|r| r.0).filter(|c| is_script(*c)));
            let e = Entry {
                id: ObjectId::NONE,
                parent: e.parent,
                place: e.place,
                made: e.made,
                rows,
                modes: e.modes.clone(),
                maker: None,
            };
            part.objects.insert(n, e);
        }
        for (a, k) in self.scripts.iter().filter(|_| !of.is_empty()) {
            let used: Vec<_> = k.script.components.iter().filter(|d| of.contains(&d.id())).collect();
            if used.is_empty() {
                continue;
            }
            let hash = k.script.source.hash;
            part.blobs.extend(self.blobs.get(&hash).map(|b| (hash, b.clone())));
            for e in part.objects.values() {
                for (d, row) in e.rows.iter().filter_map(|(c, r)| Some((used.iter().find(|d| d.id() == *c)?, r))) {
                    for (r, _) in blobs_of(d, row, |r| self.blobs.get(&r.hash)) {
                        part.blobs.extend(self.blobs.get(&r.hash).map(|b| (r.hash, b.clone())));
                    }
                }
            }
            part.scripts.insert(*a, k.clone());
        }
        part.content()
    }

    /// The materials that the objects `some` are drawn with, wherever they are: a copy of the ones takes the others along
    /// ([`Content::subtree`]).
    pub fn materials_of(&self, some: &BTreeSet<u64>) -> BTreeSet<u64> {
        let rows = some.iter().filter_map(|n| self.objects.get(n)).flat_map(|e| &e.rows);
        let links = rows.flat_map(|(c, row)| saved_desc(*c).into_iter().flat_map(|d| typed(d, row)));
        let materials = links.filter(|(_, takes)| *takes == Some(LinkType::Material));
        materials.filter_map(|(to, _)| number_at(to).filter(|n| self.objects.contains_key(n))).collect()
    }

    /// The bytes this row names, here or not, and whether the simulation reads them.
    fn named(&self, id: ComponentId, row: &[u8]) -> Vec<(BlobRef, bool)> {
        saved_desc(id).map(|d| blobs_of(d, row, |r| self.blobs.get(&r.hash))).unwrap_or_default()
    }

    /// The change from this state to `content`, for a home that isn't running (an object kept from another domain, or
    /// moved on the map): a top-level object that is here with everything under it as it was keeps its numbers; one that
    /// stands where another of the same build stood takes its numbers; any other is new. Reads the whole home, and holds
    /// only what differs. One that `content` gives no id keeps the one that is here with its number.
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
        }
        // All of them: one that was found by what it is can link to one that has another number now.
        let mut all: Vec<_> = entries(content, 0..content.items.len(), &numbers).collect();
        for (n, e) in all.iter_mut().filter(|(_, e)| e.id.is_none()) {
            e.id = self.objects.get(n).map_or(ObjectId::NONE, |was| was.id);
        }
        change.put = all.into_iter().filter(|(n, e)| self.objects.get(n) != Some(e)).collect();
        let used: BTreeSet<u64> = numbers.iter().copied().collect();
        change.gone = self.objects.keys().filter(|n| !used.contains(n)).copied().collect();
        change.blobs = self.lacking(content);
        self.scripts_to(&content.scripts, &mut change);
        change.scripts_gone =
            self.scripts.keys().filter(|a| content.scripts.scripts.iter().all(|s| s.asset != **a)).copied().collect();
        change.steps = (content.steps != here.steps).then_some(content.steps);
        Changed { change, next, numbers }
    }

    /// Adds those of `scripts` that this state doesn't have so to `change`.
    fn scripts_to(&self, scripts: &Scripts, change: &mut Change) {
        change.scripts = scripts.kept().filter(|k| self.scripts.get(&k.script.asset) != Some(k)).collect();
    }

    fn lacking(&self, content: &Content) -> Vec<Vec<u8>> {
        content.blobs.iter().filter(|(h, _)| !self.blobs.contains_key(*h)).map(|(_, b)| b.clone()).collect()
    }

    /// The change that adds `piece`'s objects to this home as new ones, without ids, whatever `piece` says. Looks at
    /// nothing that is here, so it costs the piece.
    pub fn add(&self, piece: &Content) -> Changed {
        let numbers: Vec<u64> = (self.next..).take(piece.items.len()).collect();
        let mut change = Change { blobs: self.lacking(piece), ..Change::default() };
        if piece.scripts.is_empty() {
            change.put = entries(piece, 0..piece.items.len(), &numbers).collect();
        } else {
            // As `Content::append` joins them: a script that is here in another version stays as it is here.
            let mut scripts = Scripts::default();
            for k in self.scripts.values() {
                scripts.scripts.push(k.script.clone());
                scripts.pins.extend(k.pins.iter().map(|(k, r)| (k.clone(), *r)));
            }
            scripts.appended(&piece.scripts, 0);
            self.scripts_to(&scripts, &mut change);
            let piece = Content { items: piece.items.clone(), scripts, ..Content::default() };
            change.put = entries(&piece, 0..piece.items.len(), &numbers).collect();
        }
        // As `Content::append` says when they were made.
        let made = pe_sim::Node::made_at(self.steps);
        change.put.values_mut().for_each(|e| (e.id, e.made) = (ObjectId::NONE, made));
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
    pub fn apply(&mut self, change: Change, next: u64) {
        for g in &change.gone {
            self.objects.remove(g);
        }
        self.objects.extend(change.put);
        self.blobs.extend(change.blobs.into_iter().map(|b| (BlobRef::of(&b).hash, b)));
        for a in &change.scripts_gone {
            self.scripts.remove(a);
        }
        self.scripts.extend(change.scripts.into_iter().map(|k| (k.script.asset, k)));
        self.steps = change.steps.unwrap_or(self.steps);
        self.next = self.next.max(next);
    }

    /// This state as a base, its blobs only those a row names.
    pub fn base(&self) -> Change {
        let (c, _) = self.content();
        Change {
            put: self.objects.clone(),
            blobs: c.blobs.into_values().collect(),
            scripts: self.scripts.values().cloned().collect(),
            steps: Some(self.steps),
            ..Change::default()
        }
    }
}

/// The items `r` of `c`, whole top-level objects, as a file has them under their `numbers`.
fn entries<'a>(c: &'a Content, r: Range<usize>, numbers: &'a [u64]) -> impl Iterator<Item = (u64, Entry)> + 'a {
    let places = c.places_of(r.clone());
    r.zip(places).map(move |(i, place)| {
        let it = &c.items[i];
        let parent = it.parent.map(|p| numbers[p as usize]);
        let (item, s) = (i as u32, &c.scripts);
        let from = s.rows.partition_point(|r| r.0 < item);
        let theirs = s.rows[from..].iter().take_while(|r| r.0 == item).map(|(_, id, row)| (*id, row.clone()));
        let mut rows: Vec<_> = it.rows.iter().cloned().chain(theirs).collect();
        let to = |id| item_at(id).and_then(|i| numbers.get(i as usize)).map_or(ObjectId::NONE, |n| at_number(*n));
        for (id, row) in &mut rows {
            let desc = if is_script(*id) { s.desc(*id) } else { saved_desc(*id) };
            desc.into_iter().for_each(|d| relink(d, row, to));
        }
        let first = (item, ComponentId(0), 0);
        let maker = c.makers.get(&item).copied();
        let modes = s.modes.range(first..).take_while(|(k, _)| k.0 == item).map(|(k, m)| (k.1, k.2, *m)).collect();
        let id = c.ids.get(i).copied().unwrap_or(ObjectId::NONE);
        let made = c.made.get(i).copied().unwrap_or(0);
        (numbers[i], Entry { id, parent, place, made, rows, modes, maker })
    })
}

/// The items of each top-level object with what is under it.
fn subtrees(c: &Content) -> Vec<Range<usize>> {
    let tops: Vec<usize> = c.tops().map(|t| t as usize).collect();
    let ends = tops.iter().skip(1).copied().chain([c.items.len()]);
    tops.iter().copied().zip(ends).map(|(a, b)| a..b).collect()
}

/// What the items `r` of `c` are, wherever they stand in it, but for their links and what scripts hold on them.
fn digest(c: &Content, r: Range<usize>) -> [u8; 32] {
    let mut w = Vec::new();
    for it in &c.items[r.clone()] {
        w.extend_from_slice(&it.parent.map_or(u32::MAX, |p| p - r.start as u32).to_le_bytes());
        w.extend_from_slice(&(it.rows.len() as u32).to_le_bytes());
        for (c, b) in &it.rows {
            w.extend_from_slice(&c.0.to_le_bytes());
            w.extend_from_slice(&(b.len() as u64).to_le_bytes());
            match saved_desc(*c).filter(|d| links(d, b).next().is_some()) {
                Some(d) => {
                    let mut b = b.clone();
                    relink(d, &mut b, |_| ObjectId::NONE);
                    w.extend_from_slice(&b);
                }
                None => w.extend_from_slice(b),
            }
        }
    }
    BlobRef::of(&w).hash
}

#[cfg(test)]
mod tests {
    use pe_core::{Hash, MemberKey};

    use super::*;
    use crate::saved_scripts::SavedScript;
    use crate::script::{Author, Ran, tag_desc};

    /// (@engine-architect) A file full of marks that each claim the whole rest is given up on after a few times its own
    /// length: without the limit it is hashed thousands of times over, hours for a file of 256 MiB. What was read before
    /// that opens, as damaged.
    #[test]
    fn a_file_full_of_false_pieces_is_given_up_on() {
        let mut state = State::default();
        let c = crate::test_util::shelves();
        let Changed { change, next, .. } = state.change_to(&c);
        state.apply(change.clone(), next);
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

    /// A home as v0.3.0 wrote it opens, and isn't one to add to: a piece of this version behind it makes it a later
    /// version's, as that build says of it too.
    #[test]
    fn a_file_from_before_scripts_opens_and_is_not_added_to() {
        let c = crate::test_util::shelves();
        let Changed { change, next, .. } = State::default().change_to(&c);
        let mut b = [&MAGIC[..], &BEFORE_SCRIPTS.to_le_bytes()].concat();
        let mut at = At::first([7; 8]);
        b.extend(encode_as(BEFORE_SCRIPTS, &mut at, &change, next, 0, true));
        assert!(is_log(&b) && newer_format(&b).is_none() && file_of(&b) == Some(at.file));
        let r = read(&b).unwrap();
        assert!(r.old && !r.damaged && r.good == b.len());
        assert_eq!(r.state.content().0, c);
        let mut more = b.clone();
        more.extend(encode(&mut at, &Change { gone: vec![0], ..Change::default() }, next, 0, false));
        assert_eq!(read(&more).unwrap_err(), ContentError::Newer(VERSION));
        b[MAGIC.len()] = VERSION.to_le_bytes()[0] + 1;
        assert_eq!(newer_format(&b), Some(VERSION + 1));
    }

    /// Nor is one with makers and the old components: its rows come converted, under the ids they had, and the file is
    /// written anew.
    #[test]
    fn a_file_from_before_renderers_opens_converted_and_is_not_added_to() {
        use crate::components::old::{Appearance, Shape};
        use pe_sim::Component;
        let row = |c, b: &[u8]| (c, b.to_vec());
        let rows = vec![
            row(ComponentId::TRANSFORM, bytemuck::bytes_of(&pe_sim::Transform::IDENTITY)),
            row(Shape::ID, bytemuck::bytes_of(&Shape { kind: 1, size: [0.5; 3], ..Shape::default() })),
            row(Appearance::ID, bytemuck::bytes_of(&Appearance::default())),
        ];
        let ids = vec![ObjectId::from_u128(1000)];
        let c = Content { items: vec![crate::content::Item { parent: None, rows }], ids, ..Content::default() };
        let Changed { change, next, .. } = State::default().change_to(&c);
        let mut b = [&MAGIC[..], &BEFORE_RENDERERS.to_le_bytes()].concat();
        b.extend(encode_as(BEFORE_RENDERERS, &mut At::first([7; 8]), &change, next, 0, true));
        let r = read(&b).unwrap();
        assert!(r.old && !r.damaged);
        let now = r.content();
        assert_eq!(now, crate::convert::convert(c));
        assert_eq!(now.ids, [ObjectId::from_u128(1000)]);
        let has = |x| now.items[0].rows.iter().any(|r| r.0 == x);
        assert!(has(ids::RENDERER) && has(ids::COLLIDER) && !has(Shape::ID));
    }

    /// A home saved before objects' ids were opens without them, and is written anew at its next save.
    #[test]
    fn a_file_from_before_ids_opens_without_them() {
        let mut c = crate::test_util::shelves();
        c.ids = (0..c.items.len()).map(|i| ObjectId::from_u128(1000 + i as u128)).collect();
        let Changed { change, next, .. } = State::default().change_to(&c);
        let file = |version: u16| {
            let mut b = [&MAGIC[..], &version.to_le_bytes()].concat();
            b.extend(encode_as(version, &mut At::first([7; 8]), &change, next, 0, true));
            read(&b).unwrap()
        };
        let (old, new) = (file(BEFORE_IDS), file(VERSION));
        assert!(old.old && !old.damaged && !new.old);
        assert_eq!(new.state.content().0, c);
        c.ids.clear();
        assert_eq!(old.state.content().0, c);
        // Content that says no ids, or a piece that says some: the ids here stay, and what is added has none.
        assert!(new.state.change_to(&c).change.is_empty());
        let added = new.state.add(&new.state.content().0).change.put;
        assert!(added.len() == c.items.len() && added.values().all(|e| e.id.is_none()));
    }

    /// A home saved before the file said who made what and whose a script is opens with everything as nobody's, from either
    /// version that has scripts, and is written anew at its next save.
    #[test]
    fn a_file_from_before_makers_opens_without_them() {
        let mut c = crate::test_util::shelves();
        c.ids = (0..c.items.len()).map(|i| ObjectId::from_u128(1000 + i as u128)).collect();
        let (one, guest) = (MemberKey([3; 32]), MemberKey([4; 32]));
        c.makers = [(0, Maker { key: one, guest: None }), (1, Maker { key: guest, guest: Some([-1, 0, 2]) })].into();
        let archive = b"a script's source".to_vec();
        let source = BlobRef::of(&archive);
        c.blobs.insert(source.hash, archive);
        c.scripts.scripts.push(SavedScript {
            asset: [5; 32],
            source,
            kind: crate::script::Kind::Shared,
            components: vec![tag_desc(&Hash(source.hash))],
            declared: Vec::new(),
            ran: Some(Ran { born: 7, changed: 9 }),
            by: Author { key: guest, guest: true },
        });
        c.steps = 1_000;
        let Changed { change, next, .. } = State::default().change_to(&c);
        for version in [BEFORE_IDS, BEFORE_MAKERS, BEFORE_RENDERERS, VERSION] {
            let mut b = [&MAGIC[..], &version.to_le_bytes()].concat();
            b.extend(encode_as(version, &mut At::first([7; 8]), &change, next, 0, true));
            let r = read(&b).unwrap();
            assert!(!r.damaged && r.old == (version != VERSION), "{version:#x}");
            let mut want = c.clone();
            if version <= BEFORE_MAKERS {
                want.makers.clear();
                want.scripts.scripts[0].by = Author::LOGIC;
            }
            if version == BEFORE_IDS {
                want.ids.clear();
            }
            assert_eq!(r.state.content().0, want, "{version:#x}");
        }
    }

    /// A script that can't be read costs only itself, and is said ([`Content::unread`]).
    #[test]
    fn a_script_that_can_t_be_read_leaves_the_rest() {
        let c = crate::test_util::shelves();
        let Changed { change, next, .. } = State::default().change_to(&c);
        let put = change.put.iter().map(|(n, e)| (*n, e)).collect();
        let blobs = change.blobs.iter().map(|b| &b[..]).collect();
        let part = Part { put, blobs, scripts: vec![vec![0xab; 40]], ..Part::default() };
        let h = held(&payload(VERSION, next, &part), VERSION).unwrap();
        assert_eq!(h.change, change);
        let mut state = State { unread: h.unread, ..State::default() };
        state.apply(h.change, h.next);
        let back = state.content().0;
        assert_eq!(back.unread, ["script abababababababab"]);
        assert_eq!(back.items, c.items);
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
