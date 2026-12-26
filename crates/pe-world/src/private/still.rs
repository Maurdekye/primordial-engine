//! HEIC (an iPhone's photographs) and AVIF: a `meta` box lists the file's items and where each one's bytes are. Whatever isn't
//! an item's that is needed to show the picture is overwritten: the notes, bytes that no item names, boxes nobody here knows.
//! Which way up the picture is isn't in the notes but among its properties, so it stays.
//!
//! A small picture that is an item of its own stays, since programs show it in their lists.

use std::collections::BTreeSet;
use std::ops::Range;

use super::{Told, bytes};

/// Whether an `ftyp` file is a still picture, or several, by its main brand.
pub(super) fn is_one(f: &[u8]) -> bool {
    const BRANDS: [&[u8; 4]; 12] =
        [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"hevm", b"hevs", b"mif1", b"msf1", b"avif", b"avis"];
    bytes(f, 8).is_some_and(|b: [u8; 4]| BRANDS.contains(&&b))
}

/// The most items of notes a file may have, and four times as many pieces of them: more than any camera writes.
const MOST_NOTES: usize = 16;

/// A photograph's notes (Exif) with nothing in them, as such a file holds them: zeros alone wouldn't do, since a reader
/// refuses the whole picture for them (libavif).
const EMPTY: &[u8] = b"\0\0\0\0MM\0*\0\0\0\x08\0\0\0\0\0\0";

/// Where what a file consists of lies.
#[derive(Default)]
struct Parts {
    /// Notes, each with what it begins with once it is overwritten: zeros follow.
    notes: Vec<(Range<usize>, &'static [u8])>,
    /// What the picture is made of.
    picture: Vec<Range<usize>>,
    /// Where the bytes of items are, and boxes nobody here knows: whatever in them isn't the picture's goes.
    rest: Vec<Range<usize>>,
}

pub(super) fn clean(f: &mut [u8]) -> Told {
    let Some(mut parts) = parts(f) else { return Told::MayTell };
    // In order, each range once.
    parts.picture.sort_unstable_by_key(|r| r.start);
    let mut picture: Vec<Range<usize>> = Vec::new();
    for r in parts.picture.into_iter().filter(|r| !r.is_empty()) {
        match picture.last_mut().filter(|last| r.start <= last.end) {
            Some(last) => last.end = last.end.max(r.end),
            None => picture.push(r),
        }
    }
    let after = |at: usize| picture.partition_point(|r| r.end <= at);
    // A note that shares bytes with the picture, or lies in the lists themselves: something is told wrong.
    let odd = |r: &Range<usize>| {
        picture.get(after(r.start)).is_some_and(|p| p.start < r.end)
            || !parts.rest.iter().any(|rest| rest.start <= r.start && r.end <= rest.end)
    };
    if parts.notes.len() > 4 * MOST_NOTES || parts.notes.iter().any(|(r, _)| odd(r)) {
        return Told::MayTell;
    }
    let mut new = f.to_vec();
    for rest in parts.rest {
        let mut at = rest.start;
        for r in &picture[after(rest.start)..] {
            if r.start >= rest.end {
                break;
            }
            new[at..r.start.max(at)].fill(0);
            at = r.end;
        }
        if at < rest.end {
            new[at..rest.end].fill(0);
        }
    }
    for (r, start) in parts.notes {
        new[r.clone()].fill(0);
        if let Some(place) = new[r].get_mut(..start.len()) {
            place.copy_from_slice(start);
        }
    }
    if new == f {
        return Told::Nothing;
    }
    f.copy_from_slice(&new);
    Told::Cut
}

/// `None` if the file can't be followed.
fn parts(f: &[u8]) -> Option<Parts> {
    let mut parts = Parts::default();
    let (mut listed, mut at) = (false, 0);
    while at < f.len() {
        let Some((kind, data)) = boxed(f, at, f.len()) else {
            // Behind the last box some phones write more of their own.
            parts.rest.push(at..f.len());
            break;
        };
        at = data.end;
        match &kind {
            b"meta" => {
                items(f, data, &mut parts)?;
                listed = true;
            }
            // Pictures over time, as a film has them: their bytes are in no list of items.
            b"moov" => return None,
            b"ftyp" => {}
            // Where the items' bytes are, or another program's: notes, or the film that belongs to the photograph.
            _ => parts.rest.push(data),
        }
    }
    listed.then_some(parts)
}

/// The box at `at`, before `end`: its kind, and where what is in it lies.
fn boxed(f: &[u8], at: usize, end: usize) -> Option<([u8; 4], Range<usize>)> {
    let kind = bytes(f, at + 4)?;
    let (from, len) = match u32::from_be_bytes(bytes(f, at)?) {
        0 => (at + 8, end - at),
        1 => (at + 16, usize::try_from(u64::from_be_bytes(bytes(f, at + 8)?)).ok()?),
        n => (at + 8, n as usize),
    };
    let to = at.checked_add(len)?;
    (from <= to && to <= end).then_some((kind, from..to))
}

/// Numbers of a box, one after the other.
struct Numbers<'a> {
    f: &'a [u8],
    at: usize,
}

impl Numbers<'_> {
    /// One of `n` bytes, at most 8; 0 for one of none.
    fn next(&mut self, n: usize) -> Option<u64> {
        let b = self.f.get(self.at..self.at + n).filter(|_| n <= 8)?;
        self.at += n;
        Some(b.iter().fold(0, |all, b| all << 8 | u64::from(*b)))
    }
}

/// The properties that the picture is shown by: how large it is, its colours, how it is turned, cut out and packed.
const NEEDED: [&[u8; 4]; 29] = [
    b"ispe", b"pixi", b"colr", b"pasp", b"clap", b"irot", b"imir", b"auxC", b"hvcC", b"lhvC", b"av1C", b"avcC",
    b"vvcC", b"jpgC", b"j2kH", b"uncC", b"cmpd", b"clli", b"mdcv", b"cclv", b"amve", b"reve", b"ndwt", b"lsel",
    b"a1op", b"a1lx", b"oinf", b"tols", b"rloc",
];

/// The items' properties, `list` being the box's inside: a description, a date and whatever nobody here knows is emptied. The
/// box stays, since items name a property by its place among them. `None` if the picture says that it can't be shown without
/// one that nobody here knows.
fn properties(f: &[u8], list: Range<usize>, parts: &mut Parts) -> Option<()> {
    let (mut unknown, mut needed) = (BTreeSet::new(), BTreeSet::new());
    let (mut count, mut at) = (0, list.start);
    while at < list.end {
        let (kind, inside) = boxed(f, at, list.end)?;
        at = inside.end;
        match &kind {
            b"ipco" => {
                let mut at = inside.start;
                while at < inside.end {
                    let (kind, property) = boxed(f, at, inside.end)?;
                    at = property.end;
                    // The first is 1.
                    count += 1;
                    if !NEEDED.contains(&&kind) {
                        unknown.insert(count);
                        parts.rest.push(property);
                    }
                }
            }
            // Which item has which, and whether it needs it.
            b"ipma" => {
                let mut n = Numbers { f: &f[..inside.end], at: inside.start };
                let head = n.next(4)?;
                let id = if head >> 24 == 0 { 2 } else { 4 };
                let wide = 1 + (head & 1) as usize;
                for _ in 0..n.next(4)? {
                    n.next(id)?;
                    for _ in 0..n.next(1)? {
                        let one = n.next(wide)?;
                        let top = 1 << (8 * wide - 1);
                        if one & top != 0 {
                            needed.insert(one & (top - 1));
                        }
                    }
                }
            }
            _ => parts.rest.push(inside),
        }
    }
    unknown.is_disjoint(&needed).then_some(())
}

/// Takes the items that `meta`, the box's inside, lists into `parts`. `None` also for an item nobody here knows: it could be
/// the picture or a note.
fn items(f: &[u8], meta: Range<usize>, parts: &mut Parts) -> Option<()> {
    let (mut what, mut places, mut data) = (None, None, None);
    // Behind the box's version.
    let mut at = meta.start + 4;
    while at < meta.end {
        let (kind, inside) = boxed(f, at, meta.end)?;
        at = inside.end;
        match &kind {
            b"iinf" => what = Some(inside),
            b"iloc" => places = Some(inside),
            b"idat" => {
                data = Some(inside.clone());
                parts.rest.push(inside);
            }
            b"iprp" => properties(f, inside, parts)?,
            // What kind of list it is, and in words who made it.
            b"hdlr" => parts.rest.push(inside.end.min(inside.start + 24)..inside.end),
            // Which item comes first, and how they belong together.
            b"pitm" | b"iref" | b"grpl" | b"dinf" => {}
            _ => parts.rest.push(inside),
        }
    }
    let (what, places) = (what?, places?);

    // Which items are notes.
    let mut n = Numbers { f: &f[..what.end], at: what.start };
    let version = n.next(4)? >> 24;
    n.next(if version == 0 { 2 } else { 4 })?;
    let (mut notes, mut named, mut at) = (Vec::new(), BTreeSet::new(), n.at);
    while at < what.end {
        let (kind, inside) = boxed(f, at, what.end)?;
        at = inside.end;
        if kind != *b"infe" {
            continue;
        }
        let mut n = Numbers { f: &f[..inside.end], at: inside.start };
        // An older one names no kind: it isn't one of these files'.
        let version = n.next(4)? >> 24;
        let id = n.next(match version {
            2 => 2,
            3 => 4,
            _ => return None,
        })?;
        named.insert(id);
        n.next(2)?;
        let kind = (n.next(4)? as u32).to_be_bytes();
        // Its name in words, and of a note what it is written in.
        parts.rest.push(n.at..inside.end);
        match &kind {
            b"Exif" => notes.push((id, EMPTY)),
            b"mime" | b"uri " => notes.push((id, &[][..])),
            b"hvc1" | b"hev1" | b"lhv1" | b"av01" | b"avc1" | b"vvc1" | b"jpeg" | b"j2k1" | b"unci" | b"grid"
            | b"iovl" | b"iden" | b"tmap" => {}
            _ => return None,
        }
    }
    if notes.len() > MOST_NOTES {
        return None;
    }

    // Where each item is.
    let mut n = Numbers { f: &f[..places.end], at: places.start };
    let version = n.next(4)? >> 24;
    let sizes = n.next(2)?;
    let [offset, length, base, index] = [12, 8, 4, 0].map(|k| (sizes >> k & 15) as usize);
    // Else a short list could name pieces without end.
    if offset + length == 0 {
        return None;
    }
    let wide = if version < 2 { 2 } else { 4 };
    for _ in 0..n.next(wide)? {
        let id = n.next(wide)?;
        // Nobody says what it is.
        if !named.contains(&id) {
            return None;
        }
        let inside = if version == 0 { 0 } else { n.next(2)? & 15 };
        // Another file's bytes, or this one's by another name.
        if n.next(2)? != 0 {
            return None;
        }
        let base = n.next(base)?;
        for _ in 0..n.next(2)? {
            if version != 0 {
                n.next(index)?;
            }
            let from = base.checked_add(n.next(offset)?)?;
            let len = n.next(length)?;
            let start = match inside {
                0 => 0,
                1 => data.as_ref()?.start as u64,
                // Made of other items, whose bytes are listed themselves: a note would be the picture's bytes.
                _ if notes.iter().any(|n| n.0 == id) => return None,
                _ => continue,
            };
            let from = usize::try_from(start.checked_add(from)?).ok()?;
            // No length: to the file's end.
            let to = if len == 0 { f.len() } else { from.checked_add(usize::try_from(len).ok()?)? };
            if from > to || to > f.len() {
                return None;
            }
            match notes.iter_mut().find(|n| n.0 == id) {
                // Only its first piece begins it.
                Some((_, start)) => parts.notes.push((from..to, std::mem::take(start))),
                None => parts.picture.push(from..to),
            }
        }
    }
    Some(())
}
