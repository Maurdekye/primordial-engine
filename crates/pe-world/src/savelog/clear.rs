//! Clearing a home's file from its beginning (regions, `41-saving-file.md` 5): what of the oldest pieces still counts is
//! saved once more at the end, and then they can go. So no clearing writes more than it frees, however large the home is.
//!
//! - **Always the oldest.** A removal in them can only concern something in them or in what went before, so nothing that was
//!   removed comes back. Were a stretch in the middle to go, a removal could go while what it removed still stands before it.
//! - **What still counts is told by reading** ([`still_counts`]), not by the table: a version of an object goes only if a later one
//!   or its removal was read. A table that says wrongly that something is old then costs nothing.
//! - **Places in the file are counted on**, as if the beginning were still there. So whatever names a place stays right, and
//!   the home is one unbroken stretch from [`Begin`] on.
//! - **The table's nodes in the oldest pieces are written again** too ([`table_from`]), after the ones for what was saved once more.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use pe_sim::{ComponentDesc, ComponentId};

use super::by_place::{Record, Written, blob_keys, piece_at, record_at};
use super::table::{self, Bytes, TableError};
use super::{At, Begin, Change, Kept, Piece, State, TABLES, Tail, entry_size, is_script, piece};
use crate::content::blobs_of;
use crate::file::{MAX_FILE, Manifest};
use crate::saved::saved_desc;

type Done<T> = Result<T, TableError>;

/// What of a home's oldest pieces still counts.
#[derive(Clone, Debug, PartialEq)]
pub struct Counts {
    /// It, as a save to be added at the end. It changes nothing.
    pub again: Change,
    /// The first number not used yet.
    pub next: u64,
    /// The pictures and files in them that nothing names any more. Whoever goes on writing the home has to take them for gone
    /// ([`super::Tracker::forget`]).
    pub dropped: Vec<[u8; 32]>,
    /// How many bytes of the whole home count, about.
    pub live: u64,
}

/// What is to be done about the old versions in a home's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    Nothing,
    /// To go over all of it, since nobody knows how much of it still counts.
    Look,
    /// To let the oldest pieces go.
    Clear,
}

/// What is due in the file `src` that `at` is the end of, `end` bytes long, whose beginning is at `begin` now. Less than
/// `least` bytes of old versions are never worth it, nor fewer than what counts: so in the long run each byte that changes is
/// written twice at most, and a home takes up to twice its size.
pub fn due(src: &dyn Bytes, at: &At, begin: u64, end: u64, least: u64) -> Done<Due> {
    let Some(table) = at.table.filter(|t| *t > 0) else { return Ok(Due::Nothing) };
    let r = record_at(src, table)?.0;
    let much = least.max(r.live);
    let old = r.live_at.saturating_sub(begin).saturating_sub(r.live);
    Ok(match (old > much, end.saturating_sub(r.live_at) > much) {
        (true, _) => Due::Clear,
        (_, true) => Due::Look,
        _ => Due::Nothing,
    })
}

/// Where the newest of something stands, by what it is known by, and how long it is.
type Newest<K> = BTreeMap<K, (u64, u64)>;

fn older<K: Ord>(of: &Newest<K>, k: &K, at: u64) -> bool {
    of.get(k).is_some_and(|n| n.0 == at)
}

/// The pieces of the file `src` from `begin` up to `end`, each with its place, in their order. An error where they aren't one
/// unbroken row of one file.
fn each(src: &dyn Bytes, begin: Begin, end: u64, mut take: impl FnMut(u64, Piece<'_>) -> Done<()>) -> Done<Begin> {
    let (mut at, mut seq, mut file) = (begin.at, begin.seq, None);
    while at < end {
        let b = piece_at(src, at)?;
        let p = piece(&b, 0).ok_or(TableError::Bad)?;
        if p.version != TABLES || p.at.seq != seq || *file.get_or_insert(p.at.file) != p.at.file {
            return Err(TableError::Bad);
        }
        let len = p.end as u64;
        take(at, p)?;
        (at, seq) = (at + len, seq + 1);
    }
    if at == end { Ok(Begin { at, seq }) } else { Err(TableError::Bad) }
}

/// The first place at or after `wish` where a piece starts, in the file `src` that begins at `begin` and ends at `end`: the
/// beginning can go up to there.
pub fn cut_at(src: &dyn Bytes, begin: Begin, wish: u64, end: u64) -> Done<Begin> {
    let mut at = begin;
    while at.at < wish.min(end) {
        let head = src.bytes(at.at, super::HEAD)?;
        let len = head.last_chunk().map(|l| u64::from_le_bytes(*l)).ok_or(TableError::Bad)?;
        let next = len.checked_add(super::HEAD as u64).and_then(|l| at.at.checked_add(l));
        at = Begin { at: next.filter(|n| *n <= end).ok_or(TableError::Bad)?, seq: at.seq + 1 };
    }
    Ok(at)
}

/// What stands before `cut` in the file `src`, which begins at `begin` and ends at `end`, and still counts there. Reads all of the
/// file once and what stands before `cut` twice. In memory at once are a piece, what counts, and for every object where
/// it stands.
pub fn still_counts(src: &dyn Bytes, begin: Begin, cut: u64, end: u64) -> Done<Counts> {
    let mut objects: Newest<u64> = Newest::new();
    let (mut blobs, mut scripts, mut piles) = (Newest::new(), Newest::new(), Newest::new());
    let (mut steps, mut wide) = (None, None);
    // What the lists say in the end, since a later one takes the place of an earlier.
    let mut lists = State::default();
    let mut named: BTreeMap<u64, Vec<[u8; 32]>> = BTreeMap::new();
    let mut sources = BTreeMap::new();
    let mut descs: HashMap<ComponentId, ComponentDesc> = HashMap::new();
    // Those rows of scripts that were read before the script itself: it was saved once more, behind them.
    let mut unknown: BTreeMap<u64, Vec<(ComponentId, Vec<u8>)>> = BTreeMap::new();
    let files: RefCell<BTreeSet<[u8; 32]>> = RefCell::default();
    let names = |d: &ComponentDesc, row: &[u8]| -> Vec<[u8; 32]> {
        let file = |r: &crate::components::BlobRef| -> Option<Vec<u8>> {
            files.borrow_mut().insert(r.hash);
            None
        };
        if d.size() == row.len() { blobs_of(d, row, file).iter().map(|r| r.0.hash).collect() } else { Vec::new() }
    };
    let mut cut_there = cut == begin.at || cut == end;
    each(src, begin, end, |at, p| {
        cut_there |= at == cut;
        let h = p.held().map_err(|_| TableError::Bad)?;
        // One that this build can't read would be lost.
        if !h.unread.is_empty() {
            return Err(TableError::Bad);
        }
        let c = h.change;
        lists.next = lists.next.max(h.next);
        for k in &c.scripts {
            scripts.insert(k.script.asset, (at, 0));
            sources.insert(k.script.asset, k.script.source.hash);
            descs.extend(k.script.components.iter().map(|d| (d.id(), d.clone())));
        }
        for a in &c.scripts_gone {
            scripts.remove(a);
            sources.remove(a);
        }
        for n in &c.gone {
            objects.remove(n);
            named.remove(n);
            unknown.remove(n);
        }
        for (n, e) in &c.put {
            objects.insert(*n, (at, entry_size(e) as u64));
            let (mut of, mut later) = (Vec::new(), Vec::new());
            for (id, row) in &e.rows {
                match if is_script(*id) { descs.get(id) } else { saved_desc(*id) } {
                    Some(d) => of.extend(names(d, row)),
                    None => later.push((*id, row.clone())),
                }
            }
            put(&mut named, *n, of);
            put(&mut unknown, *n, later);
        }
        blobs.extend(c.blobs.iter().map(|b| (crate::components::BlobRef::of(b).hash, (at, b.len() as u64))));
        for n in &c.piles_gone {
            piles.remove(n);
        }
        piles.extend(c.piles.iter().filter_map(|p| Some((p.least()?, (at, p.size() as u64)))));
        steps = c.steps.map(|s| (at, s)).or(steps);
        wide = c.wide.clone().map(|w| (at, w)).or(wide.take());
        for n in &c.gone {
            lists.unsure.things.remove(n);
            lists.unsure.absent.remove(n);
        }
        lists.unsure.apply(c.unsure, c.unsure_cells, c.absent);
        lists.apply(Change { freed: c.freed, ..Change::default() }, 0);
        c.stood.into_iter().for_each(|n| lists.stood.set(n));
        Ok(())
    })?;
    if !cut_there {
        return Err(TableError::Bad);
    }

    // What is named: by the objects as they are now, by the scripts, and a file's chunks by its first bytes.
    let mut wanted: BTreeSet<[u8; 32]> = named.into_values().flatten().chain(sources.into_values()).collect();
    for (id, row) in unknown.values().flatten() {
        wanted.extend(descs.get(id).into_iter().flat_map(|d| names(d, row)));
    }
    for hash in files.into_inner().iter().filter(|h| wanted.contains(*h)).copied().collect::<Vec<_>>() {
        let Some(at) = blobs.get(&hash) else { continue };
        let b = piece_at(src, at.0)?;
        let h = piece(&b, 0).and_then(|p| p.held().ok()).ok_or(TableError::Bad)?;
        let first = h.change.blobs.iter().find(|b| crate::components::BlobRef::of(b).hash == hash);
        let file = first.and_then(|b| Manifest::decode(b, MAX_FILE));
        wanted.extend(file.iter().flat_map(Manifest::chunks).map(|c| c.hash));
    }

    let live = (objects.values().chain(piles.values()).map(|n| n.1).sum::<u64>())
        + blobs.iter().filter(|(h, _)| wanted.contains(*h)).map(|(_, n)| n.1).sum::<u64>();
    let mut again = Change::default();
    let (mut kept, mut dropped) = (BTreeSet::new(), Vec::new());
    each(src, begin, cut, |at, p| {
        let c = p.held().map_err(|_| TableError::Bad)?.change;
        again.put.extend(c.put.into_iter().filter(|(n, _)| older(&objects, n, at)));
        again.scripts.extend(c.scripts.into_iter().filter(|k: &Kept| older(&scripts, &k.script.asset, at)));
        again.piles.extend(c.piles.into_iter().filter(|p| p.least().is_some_and(|n| older(&piles, &n, at))));
        for b in c.blobs {
            let hash = crate::components::BlobRef::of(&b).hash;
            if older(&blobs, &hash, at) && kept.insert(hash) {
                if wanted.contains(&hash) { again.blobs.push(b) } else { dropped.push(hash) }
            }
        }
        Ok(())
    })?;
    again.steps = steps.filter(|(at, _)| *at < cut).map(|s| s.1);
    again.wide = wide.filter(|(at, _)| *at < cut).map(|w| w.1);
    // All of them: which of them the oldest pieces say isn't worth remembering, and to say one twice changes nothing.
    again.stood = lists.stood.notes().copied().collect();
    again.unsure = lists.unsure.things.iter().map(|(n, s)| (*n, Some(*s))).collect();
    again.unsure_cells = lists.unsure.cells.iter().map(|(c, s)| (*c, Some(*s))).collect();
    again.absent = lists.unsure.absent.iter().map(|(n, s)| (*n, Some(*s))).collect();
    again.freed = lists.freed.iter().map(|(x, r)| (*x, Some(*r))).collect();
    Ok(Counts { again, next: lists.next, dropped, live })
}

/// `v` for `n` in `of`, which has no empty ones.
fn put<T>(of: &mut BTreeMap<u64, Vec<T>>, n: u64, v: Vec<T>) {
    if v.is_empty() { drop(of.remove(&n)) } else { drop(of.insert(n, v)) }
}

/// The table of the file `src`, whose length is `len` and where `at` stands, with nothing of it before `from`, to be added at the
/// end; `at` is moved on behind it. From then on the home begins there. `counts`: what [`still_counts`] said of what stands before
/// that. It must have been saved again, and [`super::by_place::update`] have followed. With `from` where the home begins
/// already this only notes how much of it counts.
pub fn table_from(
    src: &dyn Bytes,
    len: u64,
    at: &mut At,
    from: u64,
    counts: &Counts,
    time: i64,
) -> Done<(Vec<u8>, Tail)> {
    let newest = at.table.filter(|t| *t > 0).ok_or(TableError::Bad)?;
    let record: Record = record_at(src, newest)?.0;
    let new = Written::new(src, len);
    let root = table::edit(&new, record.root, &blob_keys(&counts.dropped), &mut |node| new.put(node))?;
    let root = table::raise(&new, root, from, &mut |node| new.put(node))?;
    at.begin = from;
    new.seal(at, &Record { root, live: counts.live, live_at: len, ..record }, time)
}
