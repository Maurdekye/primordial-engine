//! What a film or a recording says of whoever made it: MP4, MOV, M4A and their kin, as phones, cameras and editing programs
//! write them (blobs.md 2b).
//!
//! - **Overwritten in place.** Such a file is made of boxes, each with its length and its kind, and what a player doesn't know
//!   it skips. A box that tells something becomes a `free` one full of zeros, of the same length, so nothing else moves and
//!   every picture and sound stays where it was. No picture or sound is read here, let alone decoded.
//! - **What goes:** where, when and with what it was made, comments, names of people and paths, purchases, and the tracks
//!   beside pictures, sound and subtitles, in which action cameras and drones write the whole route, with all their samples.
//! - **What stays:** a song's or film's title, artist, album, genre, number and cover ([`KEPT`]), and its chapters.
//! - **First looked through, then written.** A file that isn't built as expected anywhere on the way isn't touched at all, and
//!   that is said ([`Told::MayTell`]).
//! - **What isn't found:** what a camera writes into the pictures themselves, such as a date shown in them.
//!
//! Every length and place in the file is a stranger's: each is checked before it is used, and the work grows with the file's
//! length alone.

use std::collections::BTreeSet;
use std::ops::Range;

use super::{Told, cover as cover_of};

type Span = Range<usize>;
type Kind = [u8; 4];

/// A box: where it starts, where what is in it does, and where it ends.
#[derive(Clone, Copy, Debug)]
struct Part {
    from: usize,
    body: usize,
    to: usize,
    kind: Kind,
}

/// What stays of a file's or a track's own words: in QuickTime's and iTunes' names, and in the phones' standard's.
const KEPT: [&Kind; 19] = [
    b"\xa9nam", b"\xa9ART", b"\xa9alb", b"\xa9gen", b"\xa9wrt", b"\xa9trk", b"\xa9grp", b"aART", b"gnre", b"trkn",
    b"disk", b"cpil", b"pgap", b"tmpo", b"titl", b"perf", b"albm", // The chapters, and how loud it is.
    b"chpl", b"ludt",
];
/// The cover, among iTunes' words.
const COVER: &Kind = b"covr";
/// More boxes than this in one place, or more tracks, has no film.
const MOST: usize = 1 << 17;
const MOST_TRACKS: usize = 1 << 10;
/// The same under the names that programs give in words, behind [`APPLE`] or alone.
const KEPT_WORDS: [&str; 9] =
    ["title", "artist", "album", "album_artist", "albumartist", "track", "genre", "composer", "artwork"];
const APPLE: &str = "com.apple.quicktime.";
/// That a film goes all around (Google's spherical video): players need it.
const ALL_AROUND: [u8; 16] =
    [0xff, 0xcc, 0x82, 0x63, 0xf8, 0x55, 0x4a, 0x93, 0x88, 0x14, 0x58, 0x7a, 0x02, 0x52, 0x1f, 0xdd];
/// When a piece of a live recording was made, and the next ones, by the clock (Smooth Streaming): no player needs it in a file.
const LIVE: [[u8; 16]; 2] = [
    [0x6d, 0x1d, 0x9b, 0x05, 0x42, 0xd5, 0x44, 0xe6, 0x80, 0xe2, 0x14, 0x1d, 0xaf, 0xf7, 0x57, 0xb2],
    [0xd4, 0x80, 0x7e, 0xf2, 0xca, 0x39, 0x46, 0x95, 0x8e, 0x54, 0x26, 0xcb, 0x9e, 0x46, 0xa7, 0x9f],
];
/// What says that a subtitle is the route: drones write it there, in words.
const ROUTE: [&[u8]; 4] = [b"GPS", b"latitude", b"Latitude", b"LATITUDE"];

/// Whether a file that starts with `head` is one of these.
pub(super) fn takes(head: &[u8]) -> bool {
    let Some(kind) = kind_at(head, 4) else { return false };
    // QuickTime's older ones begin without saying what they are. A length comes first, which no text begins with.
    &kind == b"ftyp" || head[0] < 0x20 && matches!(&kind, b"moov" | b"mdat" | b"wide" | b"free" | b"skip")
}

/// Overwrites what `file` says of whoever made it.
pub(super) fn clean(file: &mut [u8]) -> Told {
    match Plan::of(file) {
        Some(plan) => plan.carry_out(file),
        None => Told::MayTell,
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes(*b.get(at..)?.first_chunk()?)))
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(*b.get(at..)?.first_chunk()?) as usize)
}

fn u64_at(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u64::from_be_bytes(*b.get(at..)?.first_chunk()?)).ok()
}

fn kind_at(b: &[u8], at: usize) -> Option<Kind> {
    b.get(at..)?.first_chunk().copied()
}

/// The boxes that fill `span`; `None` if they don't. With `file` it is the whole file: its last box may go to its end, and one
/// with the pictures may be cut off there.
fn parts(b: &[u8], span: Span, file: bool) -> Option<Vec<Part>> {
    let (mut from, end) = (span.start, span.end);
    let mut out = Vec::new();
    while end - from >= 8 {
        let (said, kind) = (u32_at(b, from)?, kind_at(b, from + 4)?);
        let (body, to) = match said {
            0 if file => (from + 8, end),
            // QuickTime ends some lists with a 0.
            0 => break,
            1 => (from + 16, from.checked_add(u64_at(b, from + 8)?)?),
            n => (from + 8, from.checked_add(n)?),
        };
        let to = if file && to > end && &kind == b"mdat" { end } else { to };
        if body > to || to > end || out.len() == MOST {
            return None;
        }
        out.push(Part { from, body, to, kind });
        from = to;
    }
    b[from..end].iter().all(|x| *x == 0).then_some(out)
}

/// What will be overwritten, once the whole file has been looked through.
struct Plan<'a> {
    b: &'a [u8],
    /// The boxes that become free ones.
    free: Vec<usize>,
    /// What becomes zeros, and whether it says something of its maker: else it is only left over.
    wiped: Vec<(Span, bool)>,
    /// Where the samples of the tracks that go are.
    samples: Vec<Span>,
    /// It is known where every sample of those that stay is.
    known: bool,
    /// The covers as they are to be, and where each is.
    written: Vec<(usize, Vec<u8>)>,
}

impl Plan<'_> {
    fn of(b: &[u8]) -> Option<Wiped> {
        let mut p =
            Plan { b, free: Vec::new(), wiped: Vec::new(), samples: Vec::new(), known: true, written: Vec::new() };
        let top = parts(b, 0..b.len(), true)?;
        let in_pieces = top.iter().any(|t| &t.kind == b"moof");
        p.known = !in_pieces && top.iter().filter(|t| &t.kind == b"moov").count() == 1;
        let mut kept = Vec::new();
        for t in &top {
            match &t.kind {
                b"moov" => kept.extend(p.movie(t, in_pieces)?),
                b"moof" => p.piece(t)?,
                b"ftyp" | b"styp" | b"mdat" | b"wide" | b"sidx" | b"ssix" | b"mfra" | b"pdin" => {}
                // Items that lie among the pictures, which this would not find.
                b"meta" if parts(b, p.inside_meta(t)?, false)?.iter().any(|k| &k.kind == b"iloc") => return None,
                _ => p.lose(t),
            }
        }
        if !top.iter().any(|t| &t.kind == b"moov") {
            return None;
        }
        p.only_samples(&top, kept)?;
        Some(Wiped { free: p.free, wiped: p.wiped, written: p.written })
    }

    fn wipe(&mut self, span: Span, tells: bool) {
        if span.start < span.end {
            self.wiped.push((span, tells));
        }
    }

    /// `part` and all that is in it goes. What was free already only holds what was left over.
    fn lose(&mut self, part: &Part) {
        self.free.push(part.from);
        self.wipe(part.body..part.to, !matches!(&part.kind, b"free" | b"skip"));
    }

    /// All samples lie among the pictures and sounds, and none of those that go is one of those that stay. What lies there and is no
    /// track's goes too, if that is known: what somebody has cut away is often still there, or an old description.
    fn only_samples(&mut self, top: &[Part], mut kept: Vec<Span>) -> Option<()> {
        let mut gone = std::mem::take(&mut self.samples);
        for all in [&mut gone, &mut kept] {
            all.retain(|s| s.start < s.end);
            all.sort_unstable_by_key(|s| s.start);
        }
        // In a box that isn't theirs they could be overwritten with it.
        for all in [&gone, &kept] {
            let mut within = top.iter().filter(|t| &t.kind == b"mdat").peekable();
            for s in all {
                while within.next_if(|m| m.to <= s.start).is_some() {}
                if !within.peek().is_some_and(|m| m.body <= s.start && s.end <= m.to) {
                    return None;
                }
            }
        }
        let (mut k, mut reach) = (0, 0);
        for s in &gone {
            // The kept ones that start before its end: how far the farthest of them goes.
            while kept.get(k).is_some_and(|o| o.start < s.end) {
                reach = reach.max(kept[k].end);
                k += 1;
            }
            if reach > s.start {
                return None;
            }
        }
        if self.known {
            kept.extend(gone.iter().cloned());
            kept.sort_unstable_by_key(|s| s.start);
            let mut spans = kept.iter().peekable();
            let mut at = 0;
            for m in top.iter().filter(|t| &t.kind == b"mdat") {
                at = at.max(m.body);
                while let Some(s) = spans.next_if(|s| s.start < m.to) {
                    self.wipe(at..s.start, true);
                    at = at.max(s.end);
                }
                self.wipe(at..m.to, true);
            }
        }
        gone.into_iter().for_each(|s| self.wipe(s, true));
        Some(())
    }

    /// The film's own description. Gives where the samples of the tracks that stay are.
    fn movie(&mut self, movie: &Part, in_pieces: bool) -> Option<Vec<Span>> {
        let (mut tracks, mut gone) = (Vec::new(), BTreeSet::new());
        for k in parts(self.b, movie.body..movie.to, false)? {
            match &k.kind {
                b"mvhd" => self.dates(&k)?,
                b"trak" => tracks.push(Track::of(self.b, k)?),
                b"udta" => self.words(&k),
                b"meta" => self.meta(&k),
                b"gps " => self.dash_cam(&k),
                // Packed: nothing in it can be read here.
                b"cmov" => return None,
                // It only points to other films, by where they are.
                b"rmra" => return None,
                b"iods" | b"mvex" | b"pssh" | b"ctab" => {}
                _ => self.lose(&k),
            }
        }
        if tracks.len() > MOST_TRACKS {
            return None;
        }
        for t in &tracks {
            if t.stays(self.b)? {
                continue;
            }
            // Its samples would have to be looked for in every piece.
            if in_pieces {
                return None;
            }
            gone.insert(t.id);
            self.samples.extend(t.samples(self.b)?);
            self.lose(&t.part);
        }
        let mut kept = Vec::new();
        for t in tracks.iter().filter(|t| !gone.contains(&t.id)) {
            self.track(t, &gone)?;
            self.known &= t.is_plain(self.b);
            match t.samples(self.b) {
                Some(samples) => kept.extend(samples),
                None if gone.is_empty() => self.known = false,
                None => return None,
            }
        }
        Some(kept)
    }

    /// One piece of a film that is written in pieces.
    fn piece(&mut self, piece: &Part) -> Option<()> {
        for k in parts(self.b, piece.body..piece.to, false)? {
            let below = if &k.kind == b"traf" { parts(self.b, k.body..k.to, false)? } else { vec![k] };
            let live = |k: &Part| &k.kind == b"uuid" && LIVE.iter().any(|l| self.b[k.body..k.to].starts_with(l));
            let gone: Vec<&Part> = below.iter().filter(|k| matches!(&k.kind, b"udta" | b"meta") || live(k)).collect();
            gone.into_iter().for_each(|k| self.lose(k));
        }
        Some(())
    }

    /// When it was made and changed last, which `mvhd`, `tkhd` and `mdhd` all start with. 0 is "not said".
    fn dates(&mut self, part: &Part) -> Option<()> {
        let each = if *self.b.get(part.body)? == 1 { 8 } else { 4 };
        let span = part.body + 4..part.body + 4 + 2 * each;
        (span.end <= part.to).then(|| self.wipe(span, true))
    }

    /// A track that stays.
    fn track(&mut self, t: &Track, gone: &BTreeSet<usize>) -> Option<()> {
        for k in parts(self.b, t.part.body..t.part.to, false)? {
            match &k.kind {
                b"tkhd" => self.dates(&k)?,
                b"udta" => self.words(&k),
                b"meta" => self.meta(&k),
                b"mdia" => self.media(&k, t.what)?,
                // What it says of tracks that go.
                b"tref" => {
                    for r in parts(self.b, k.body..k.to, false)? {
                        let (ids, _) = self.b[r.body..r.to].as_chunks::<4>();
                        if ids.iter().all(|id| gone.contains(&(u32::from_be_bytes(*id) as usize))) {
                            self.free.push(r.from);
                            self.wipe(r.body..r.to, false);
                        }
                    }
                }
                b"uuid" if self.b[k.body..k.to].starts_with(&ALL_AROUND) => {}
                b"edts" | b"tapt" | b"load" | b"trgr" | b"clip" | b"matt" | b"imap" => {}
                _ => self.lose(&k),
            }
        }
        Some(())
    }

    fn media(&mut self, media: &Part, what: Kind) -> Option<()> {
        for k in parts(self.b, media.body..media.to, false)? {
            match &k.kind {
                b"mdhd" => self.dates(&k)?,
                // The name of the program that wrote it, or of the camera.
                b"hdlr" => self.wipe((k.body + 12).min(k.to)..k.to, true),
                b"udta" | b"meta" | b"uuid" | b"free" | b"skip" => self.lose(&k),
                b"minf" => {
                    for k in parts(self.b, k.body..k.to, false)? {
                        match &k.kind {
                            b"hdlr" => self.wipe((k.body + 12).min(k.to)..k.to, true),
                            b"dinf" => self.where_from(&k)?,
                            b"stbl" => self.formats(&k, what)?,
                            b"udta" | b"meta" | b"uuid" | b"free" | b"skip" => self.lose(&k),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    /// Where its samples are: in the file itself, but some programs write a path beside that.
    fn where_from(&mut self, info: &Part) -> Option<()> {
        for k in parts(self.b, info.body..info.to, false)?.iter().filter(|k| &k.kind == b"dref") {
            for e in parts(self.b, (k.body + 8).min(k.to)..k.to, false)? {
                self.wipe((e.body + 4).min(e.to)..e.to, true);
            }
        }
        Some(())
    }

    /// The names that encoders give themselves, and in a bought song the buyer's.
    fn formats(&mut self, table: &Part, what: Kind) -> Option<()> {
        for k in parts(self.b, table.body..table.to, false)?.iter().filter(|k| &k.kind == b"stsd") {
            for e in parts(self.b, (k.body + 8).min(k.to)..k.to, false)? {
                if &what == b"vide" && e.body + 78 <= e.to {
                    self.wipe(e.body + 12..e.body + 16, true);
                    let name = &self.b[e.body + 43..e.body + 74];
                    // Players tell two old formats by these.
                    if !name.starts_with(b"Planar") && !name.starts_with(b"Sorenson") {
                        self.wipe(e.body + 42..e.body + 74, true);
                    }
                }
                if &what == b"soun" && e.body + 28 <= e.to {
                    let more = match u16_at(self.b, e.body + 8)? {
                        1 => 16,
                        2 => 36,
                        _ => 0,
                    };
                    let below = parts(self.b, (e.body + 28 + more).min(e.to)..e.to, false).unwrap_or_default();
                    below.iter().filter(|k| &k.kind == b"pinf").for_each(|k| self.lose(k));
                }
            }
        }
        Some(())
    }

    /// What a file or a track says in words, each in a box of its own.
    fn words(&mut self, list: &Part) {
        let Some(all) = parts(self.b, list.body..list.to, false) else { return self.lose(list) };
        for k in &all {
            match &k.kind {
                b"meta" => self.meta(k),
                kind if KEPT.contains(&kind) => {}
                _ => self.lose(k),
            }
        }
    }

    /// Where the boxes in a `meta` begin: Apple's own has no version before them.
    fn inside_meta(&self, meta: &Part) -> Option<Span> {
        let first = [meta.body, meta.body + 4].into_iter().find(|at| kind_at(self.b, at + 4) == Some(*b"hdlr"))?;
        Some(first.min(meta.to)..meta.to)
    }

    /// iTunes' and Apple's own list of words. Goes as a whole if nothing in it stays, or if it isn't one of the two.
    fn meta(&mut self, meta: &Part) {
        if self.words_of(meta).is_none() {
            self.lose(meta);
        }
    }

    /// `None` if nothing of it stays.
    fn words_of(&mut self, meta: &Part) -> Option<()> {
        let b = self.b;
        let all = parts(b, self.inside_meta(meta)?, false)?;
        let one = |kind: &Kind| all.iter().find(|k| &k.kind == kind);
        let itunes = match &kind_at(b, one(b"hdlr")?.body + 8)? {
            b"mdir" => true,
            b"mdta" => false,
            _ => return None,
        };
        let names = if itunes { Vec::new() } else { names(b, one(b"keys")?)? };
        let list = one(b"ilst")?;
        let mut stay = BTreeSet::new();
        let (mut gone, mut in_covers) = (Vec::new(), Vec::new());
        for item in parts(b, list.body..list.to, false)? {
            let below = parts(b, item.body..item.to, false)?;
            let name = |k: &Part| b[k.body..k.to].ends_with(b"iTunSMPB");
            // By its place among the names, from 1.
            let word = || names.get((u32::from_be_bytes(item.kind) as usize).checked_sub(1)?);
            let (keeps, cover) = match &item.kind {
                // Where a song begins and ends to the sample.
                b"----" if itunes => (below.iter().any(|k| &k.kind == b"name" && name(k)), false),
                COVER if itunes => (true, true),
                kind if itunes => (KEPT.contains(&kind), false),
                _ => word().map_or((false, false), |(_, w)| (kept_word(w), w.ends_with("artwork"))),
            };
            let covers = below.iter().filter(|k| cover && &k.kind == b"data");
            let covers: Option<Vec<(usize, Vec<u8>)>> = covers
                .map(|k| {
                    let from = (k.body + 8).min(k.to);
                    Some((from, cover_of(&b[from..k.to])?))
                })
                .collect();
            match covers.filter(|_| keeps) {
                Some(covers) => {
                    in_covers.extend(covers);
                    stay.insert(item.kind);
                }
                None => gone.push(item),
            }
        }
        if stay.is_empty() {
            return None;
        }
        gone.iter().for_each(|item| self.lose(item));
        self.written.extend(in_covers);
        // The names of what went tell which phone it was, too.
        for (span, _) in names.into_iter().zip(1u32..).filter(|(_, n)| !stay.contains(&n.to_be_bytes())).map(|(n, _)| n)
        {
            self.wipe(span, true);
        }
        all.iter().filter(|k| !matches!(&k.kind, b"hdlr" | b"keys" | b"ilst")).for_each(|k| self.lose(k));
        Some(())
    }

    /// The route as many car cameras keep it: a list of places in the file, each of which begins like a free box.
    fn dash_cam(&mut self, list: &Part) {
        let from = (list.from + 16).min(list.to);
        // Each byte of the file once at most, whatever the list says. A box says itself how long it is.
        let mut left = self.b.len();
        for at in self.b[from..list.to].as_chunks::<8>().0.iter().filter_map(|e| u32_at(e, 0)) {
            let len = u32_at(self.b, at).filter(|len| *len <= left).unwrap_or(0);
            if self.b.get(at..at + len).and_then(|p| p.get(4..12)) == Some(&b"freeGPS "[..]) {
                left -= len;
                self.wipe(at + 8..at + len, true);
            }
        }
        self.lose(list);
    }
}

/// Whether the word `w` names stays.
fn kept_word(w: &str) -> bool {
    KEPT_WORDS.contains(&w.strip_prefix(APPLE).unwrap_or(w))
}

/// The names in a `keys` box, and where each is.
fn names(b: &[u8], keys: &Part) -> Option<Vec<(Span, String)>> {
    let entries = parts(b, (keys.body + 8).min(keys.to)..keys.to, false)?;
    Some(entries.iter().map(|e| (e.body..e.to, String::from_utf8_lossy(&b[e.body..e.to]).into_owned())).collect())
}

/// One track.
struct Track {
    part: Part,
    id: usize,
    /// What it holds.
    what: Kind,
    /// Its table of samples.
    table: Vec<Part>,
}

impl Track {
    fn of(b: &[u8], part: Part) -> Option<Track> {
        let all = parts(b, part.body..part.to, false)?;
        let find = |all: &[Part], kind: &Kind| all.iter().find(|k| &k.kind == kind).copied();
        let head = find(&all, b"tkhd")?;
        let id = u32_at(b, head.body + if *b.get(head.body)? == 1 { 20 } else { 12 })?;
        let media = find(&all, b"mdia")?;
        let media = parts(b, media.body..media.to, false)?;
        let what = kind_at(b, find(&media, b"hdlr")?.body + 8)?;
        let info = find(&media, b"minf")?;
        let table = find(&parts(b, info.body..info.to, false)?, b"stbl")?;
        Some(Track { part, id, what, table: parts(b, table.body..table.to, false)? })
    }

    /// Whether its table says where all of it is. A sound whose samples are all of one length often counts them otherwise, and
    /// a protected film has more beside its samples.
    fn is_plain(&self, b: &[u8]) -> bool {
        let one_length = |k: &Part| &k.kind == b"stsz" && u32_at(&b[..k.to], k.body + 4) != Some(0);
        !self.table.iter().any(|k| &self.what == b"soun" && one_length(k) || matches!(&k.kind, b"saio" | b"senc"))
    }

    /// Whether it is something to see, hear or read. The rest is about how it was made: where the camera was, what it saw, the
    /// time of day.
    fn stays(&self, b: &[u8]) -> Option<bool> {
        Some(match &self.what {
            b"vide" | b"soun" | b"auxv" => true,
            b"text" | b"sbtl" | b"subt" | b"clcp" => {
                let samples = self.samples(b)?;
                let route = |s: &&Span| ROUTE.iter().any(|w| b[(*s).clone()].windows(w.len()).any(|x| x == *w));
                // Somebody may well speak of it.
                2 * samples.iter().filter(route).count() <= samples.len()
            }
            _ => false,
        })
    }

    /// Where its samples are, those that lie together as one. In a file that is cut off, those that are there.
    fn samples(&self, b: &[u8]) -> Option<Vec<Span>> {
        let find = |kind: &Kind| self.table.iter().find(|k| &k.kind == kind);
        // `n` entries of `each` bytes behind the first `skip`.
        let list = |k: &Part, n: usize, skip: usize, each: usize| {
            let at = k.body.checked_add(skip)?;
            b[..k.to].get(at..at.checked_add(n.checked_mul(each)?)?)
        };
        let count = |k: &Part| u32_at(&b[..k.to], k.body + 4);
        let wide = find(b"co64");
        let k = find(b"stco").or(wide)?;
        let each = if wide.is_some() && find(b"stco").is_none() { 8 } else { 4 };
        let places = list(k, count(k)?, 8, each)?.chunks_exact(each);
        let k = find(b"stsc")?;
        let mut runs = list(k, count(k)?, 8, 12)?.as_chunks::<12>().0.iter().peekable();
        // All of one length, or each with its own.
        let (same, mut left, lengths, bits) = match find(b"stsz") {
            Some(k) => {
                let (same, n) = (u32_at(&b[..k.to], k.body + 4)?, u32_at(&b[..k.to], k.body + 8)?);
                (same, n, if same == 0 { list(k, n, 12, 4)? } else { &[] }, 32)
            }
            None => {
                let k = find(b"stz2")?;
                let (bits, n) = (*b[..k.to].get(k.body + 7)? as usize, u32_at(&b[..k.to], k.body + 8)?);
                if ![4, 8, 16].contains(&bits) {
                    return None;
                }
                (0, n, list(k, n.checked_mul(bits)?.div_ceil(8), 12, 1)?, bits)
            }
        };
        let length = |i: usize| match bits {
            4 => usize::from(lengths[i / 2] >> (4 * (1 - i % 2)) & 15),
            8 => usize::from(lengths[i]),
            16 => u16_at(lengths, 2 * i).unwrap_or(0),
            _ => u32_at(lengths, 4 * i).unwrap_or(0),
        };
        let (mut out, mut next, mut each_time, mut all) = (Vec::with_capacity(places.len()), 0, 0, 0);
        for (n, at) in places.enumerate() {
            while let Some(r) = runs.next_if(|r| u32_at(&r[..], 0).is_some_and(|first| first <= n + 1)) {
                each_time = u32_at(r, 4)?;
            }
            let here = each_time.min(left);
            let long = match same {
                0 => (next..next + here).try_fold(0usize, |sum, i| sum.checked_add(length(i)))?,
                same => here.checked_mul(same)?,
            };
            (next, left) = (next + here, left - here);
            let at = if each == 8 { u64_at(at, 0)? } else { u32_at(at, 0)? };
            let span = at.min(b.len())..at.checked_add(long)?.min(b.len());
            // No two of them are the same bytes, or a small file could ask for work without end.
            all += span.len();
            if all > b.len() {
                return None;
            }
            out.push(span);
        }
        Some(out)
    }
}

/// A [`Plan`] that worked out.
struct Wiped {
    free: Vec<usize>,
    wiped: Vec<(Span, bool)>,
    written: Vec<(usize, Vec<u8>)>,
}

impl Wiped {
    /// Only if something in it tells something: what was left over in a free box isn't worth another file.
    fn carry_out(self, file: &mut [u8]) -> Told {
        let said = |(span, tells): &(Span, bool)| *tells && file[span.clone()].iter().any(|b| *b != 0);
        let same = |(at, now): &(usize, Vec<u8>)| file[*at..at + now.len()] == now[..];
        if !self.wiped.iter().any(said) && self.written.iter().all(same) {
            return Told::Nothing;
        }
        self.free.into_iter().for_each(|at| file[at + 4..at + 8].copy_from_slice(b"free"));
        self.wiped.into_iter().for_each(|(span, _)| file[span].fill(0));
        self.written.into_iter().for_each(|(at, now)| file[at..at + now.len()].copy_from_slice(&now));
        Told::Cut
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: &[u8] = b"+52.5200+013.4050/";

    fn part(kind: &Kind, inside: &[&[u8]]) -> Vec<u8> {
        let inside = inside.concat();
        [&(inside.len() as u32 + 8).to_be_bytes()[..], kind, &inside].concat()
    }

    fn be(n: &[u32]) -> Vec<u8> {
        n.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    /// `mvhd`, `tkhd` or `mdhd`, made in 2025, with `more` behind the two dates.
    fn dated(kind: &Kind, more: &[u32]) -> Vec<u8> {
        part(kind, &[&be(&[0, 0xe4_2f_10_00, 0xe4_2f_10_01]), &be(more)])
    }

    fn handler(what: &Kind, name: &[u8]) -> Vec<u8> {
        part(b"hdlr", &[&be(&[0, 0]), what, &be(&[0; 3]), name])
    }

    /// A word as QuickTime has it, in a language of its own.
    fn word(kind: &Kind, says: &[u8]) -> Vec<u8> {
        part(kind, &[&(says.len() as u16).to_be_bytes(), &[0x15, 0xc7], says])
    }

    /// A track of one sample a chunk, each at its place and as long as it is said.
    fn track(id: u32, what: &Kind, format: &[u8], samples: &[Span], more: &[u8]) -> Vec<u8> {
        let n = samples.len() as u32;
        let lengths: Vec<u32> = samples.iter().map(|s| s.len() as u32).collect();
        let places: Vec<u32> = samples.iter().map(|s| s.start as u32).collect();
        let table = part(
            b"stbl",
            &[
                &part(b"stsd", &[&be(&[0, 1]), format]),
                &part(b"stsc", &[&be(&[0, 1, 1, 1, 1])]),
                &part(b"stsz", &[&be(&[0, 0, n]), &be(&lengths)]),
                &part(b"stco", &[&be(&[0, n]), &be(&places)]),
            ],
        );
        let own = part(b"url ", &[&be(&[1]), b"file:///C:/Users/Anna/film.mov"]);
        let from = part(b"dinf", &[&part(b"dref", &[&be(&[0, 1]), &own])]);
        let media = part(
            b"mdia",
            &[&dated(b"mdhd", &[1000, 9, 0]), &handler(what, b"Core Media"), &part(b"minf", &[&from, &table])],
        );
        part(b"trak", &[&dated(b"tkhd", &[id, 0, 9]), more, &media])
    }

    /// What is in a film: each track's kind and its samples.
    type Tracks<'a> = [(&'a Kind, &'a [&'a [u8]])];

    /// A film with these tracks, their samples by turns, and `says` in its `moov`. And where each track's samples are.
    fn film(tracks: &Tracks<'_>, says: &[&[u8]]) -> (Vec<u8>, Vec<Vec<Span>>) {
        let mut file = part(b"ftyp", &[b"qt  ", &be(&[0]), b"qt  "]);
        let start = file.len();
        file.extend(part(b"mdat", &[]));
        let mut at = vec![Vec::new(); tracks.len()];
        for k in 0..tracks.iter().map(|t| t.1.len()).max().unwrap_or(0) {
            for (t, at) in tracks.iter().zip(&mut at) {
                if let Some(s) = t.1.get(k) {
                    at.push(file.len()..file.len() + s.len());
                    file.extend_from_slice(s);
                }
            }
        }
        let len = (file.len() - start) as u32;
        file[start..start + 4].copy_from_slice(&len.to_be_bytes());
        // The name in the box of a picture's format, and what a song's has.
        let picture = [&[0; 42][..], b"\x13GoPro HEVC encoder ", &[0; 16]].concat();
        let formats = |what: &Kind| match what {
            b"vide" => part(b"hvc1", &[&picture]),
            b"soun" => part(b"mp4a", &[&[0; 28], &part(b"pinf", &[b"Anna Example"])]),
            _ => part(b"mebx", &[&[0; 8]]),
        };
        let all: Vec<Vec<u8>> = tracks
            .iter()
            .zip(&at)
            .zip(1u32..)
            // The first says that the third describes it.
            .map(|(((what, _), at), id)| {
                let of = part(b"tref", &[&part(b"cdsc", &[&be(&[3])])]);
                track(id, what, &formats(what), at, if id == 1 { &of } else { &[] })
            })
            .collect();
        file.extend(part(b"moov", &[&dated(b"mvhd", &[1000, 9]), &all.concat(), &says.concat()]));
        (file, at)
    }

    const SEEN: [&[u8]; 3] = [b"picture one", b"picture 2", b"the third picture"];
    const HEARD: [&[u8]; 3] = [b"sound a", b"sound b", b"sound c"];

    fn has(file: &[u8], what: &[u8]) -> bool {
        file.windows(what.len()).any(|w| w == what)
    }

    /// The words of an iPhone: names, and what each says.
    fn apple(words: &[(&str, &[u8])]) -> Vec<u8> {
        let names: Vec<u8> = words.iter().flat_map(|(n, _)| part(b"mdta", &[n.as_bytes()])).collect();
        let says = words
            .iter()
            .zip(1u32..)
            .flat_map(|((_, s), n)| part(&n.to_be_bytes(), &[&part(b"data", &[&be(&[1, 0]), s])]));
        let keys = part(b"keys", &[&be(&[0, words.len() as u32]), &names]);
        part(b"meta", &[&handler(b"mdta", b""), &keys, &part(b"ilst", &[&says.collect::<Vec<u8>>()])])
    }

    /// iTunes' words, in a list with a version.
    fn itunes(items: &[Vec<u8>]) -> Vec<u8> {
        part(b"udta", &[&part(b"meta", &[&be(&[0]), &handler(b"mdir", b""), &part(b"ilst", &[&items.concat()])])])
    }

    /// The film of an iPhone and of an Android phone at once, with the route beside the pictures.
    fn phone() -> (Vec<u8>, Vec<Vec<Span>>) {
        let route: [&[u8]; 3] = [PLACE, b"+52.5201+013.4051/", b"+52.5202+013.4052/"];
        let own = apple(&[
            ("com.apple.quicktime.make", b"Apple"),
            ("com.apple.quicktime.title", b"Holiday"),
            ("com.apple.quicktime.location.ISO6709", PLACE),
        ]);
        let words =
            [word(b"\xa9xyz", PLACE), word(b"\xa9nam", b"Summer"), word(b"\xa9mod", b"Pixel 12"), be(&[0])].concat();
        let paths = part(b"uuid", &[&[7; 16], b"<x:xmpmeta>D:/Anna/holiday.prproj</x:xmpmeta>"]);
        film(&[(b"vide", &SEEN), (b"soun", &HEARD), (b"meta", &route)], &[&own, &part(b"udta", &[&words]), &paths])
    }

    /// Where, when, with what and by whom goes, with the route and all its samples; the title, the pictures and the sound stay
    /// as they were, and every byte that isn't zero now is the one it was, but for the boxes' kinds.
    #[test]
    fn a_phone_s_film_is_the_same_film_and_says_nothing_of_its_maker() {
        let (was, at) = phone();
        let mut now = was.clone();
        assert_eq!(clean(&mut now), Told::Cut);
        for told in [
            PLACE,
            b"+52.5202",
            b"Apple",
            b"quicktime.make",
            b"Pixel",
            b"Anna",
            b"GoPro",
            b"Core Media",
            b"\xe4\x2f\x10",
        ] {
            assert!(has(&was, told) && !has(&now, told), "{}", String::from_utf8_lossy(told));
        }
        assert!(has(&now, b"Holiday") && has(&now, b"quicktime.title") && has(&now, b"Summer"));
        assert_eq!(now.len(), was.len());
        for (k, samples) in [SEEN, HEARD].iter().enumerate() {
            assert!(at[k].iter().zip(samples).all(|(s, is)| now[s.clone()] == **is), "track {k}");
        }
        for (i, (a, b)) in was.iter().zip(&now).enumerate().filter(|(_, (a, b))| a != b && **b != 0) {
            let near = &now[i.saturating_sub(3)..(i + 4).min(now.len())];
            assert!(has(near, b"free"), "{a} became {b} at {i}");
        }
        // It can still be read: two tracks, and nothing speaks of the third.
        let top = parts(&now, 0..now.len(), true).unwrap();
        let movie = parts(&now, top[2].body..top[2].to, false).unwrap();
        let tracks: Vec<Track> =
            movie.iter().filter(|k| &k.kind == b"trak").map(|k| Track::of(&now, *k).unwrap()).collect();
        assert_eq!(tracks.iter().map(|t| t.samples(&now).unwrap()).collect::<Vec<_>>(), at[..2]);
        assert!(!has(&now, b"cdsc"));
        let again = now.clone();
        assert_eq!((clean(&mut now), now == again), (Told::Nothing, true), "once is enough");
    }

    /// A drone's subtitles are the route; a film's own stay, even if somebody in it speaks of GPS.
    #[test]
    fn subtitles_stay_unless_they_are_the_route() {
        let route: [&[u8]; 3] = [b"GPS(13.4050,52.5200,18)", b"GPS(13.4051,52.5201,18)", b"BAROMETER: 91.2"];
        let talk: [&[u8]; 3] = [b"Where are we?", b"The GPS says left.", b"So we go right."];
        for (words, stays) in [(route, false), (talk, true)] {
            let (mut file, at) = film(&[(b"vide", &SEEN), (b"text", &words)], &[]);
            assert_eq!(clean(&mut file), Told::Cut, "its dates at least");
            assert_eq!(at[1].iter().zip(words).all(|(s, is)| file[s.clone()] == *is), stays);
            assert_eq!(has(&file, words[0]), stays);
            assert!(at[0].iter().zip(SEEN).all(|(s, is)| file[s.clone()] == *is));
        }
    }

    /// A bought song stays the song it is: title, album, cover, and where it begins to the sample. Not who bought it, nor what
    /// the cover says of itself.
    #[test]
    fn a_song_keeps_what_makes_it_a_song() {
        let data = |says: &[u8]| part(b"data", &[&be(&[1, 0]), says]);
        let told = [&b"\xff\xe1\x00\x1aExif\0\0"[..], PLACE].concat();
        let jpeg = [
            &b"\xff\xd8\xff\xe0\x00\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0"[..],
            &told,
            b"\xff\xda\x00\x02 the pixels \xff\xd9",
        ]
        .concat();
        let gapless = [part(b"name", &[&be(&[0]), b"iTunSMPB"]), data(b" 00000000 00000840")].concat();
        let file = |cover: &[u8]| {
            let says = itunes(&[
                part(b"\xa9nam", &[&data(b"The Song")]),
                part(b"\xa9alb", &[&data(b"The Album")]),
                part(b"\xa9day", &[&data(b"2025-12-24T18:01:02Z")]),
                part(b"apID", &[&data(b"anna@example.org")]),
                part(b"\xa9too", &[&data(b"Voice Memos")]),
                part(b"----", &[&gapless]),
                part(b"covr", &[&data(cover)]),
            ]);
            film(&[(b"soun", &HEARD)], &[&says]).0
        };
        let mut song = file(&jpeg);
        assert!(has(&song, PLACE));
        assert_eq!(clean(&mut song), Told::Cut);
        for stays in
            [&b"The Song"[..], b"The Album", b"iTunSMPB", b"00000840", b"covr", b"JFIF", b" the pixels ", b"sound c"]
        {
            assert!(has(&song, stays), "{}", String::from_utf8_lossy(stays));
        }
        for goes in [&b"2025-12"[..], b"anna@", b"Voice Memos", b"Exif", PLACE, b"Anna Example"] {
            assert!(!has(&song, goes), "{}", String::from_utf8_lossy(goes));
        }
        // A cover that can't be followed goes whole.
        let mut song = file(b"\x89PNG\r\n\x1a\n\0\0\0\x04tEXtAnna\0\0\0\0");
        assert_eq!(clean(&mut song), Told::Cut);
        assert!(!has(&song, b"covr") && has(&song, b"The Song"));
    }

    /// A film that isn't built as expected stays as it is, to the byte, and that is said.
    #[test]
    fn what_cannot_be_followed_is_left_alone() {
        let route: [&[u8]; 1] = [PLACE];
        let (whole, at) = film(&[(b"vide", &SEEN), (b"meta", &route)], &[]);
        let alone = |what: &str, file: Vec<u8>| {
            let mut now = file.clone();
            assert!(clean(&mut now) == Told::MayTell && now == file, "{what}");
        };
        alone("no description", part(b"ftyp", &[b"isom"]));
        alone("a packed one", part(b"moov", &[&part(b"cmov", &[b"zlib"])]));
        alone("nothing", Vec::new());
        alone("one that points to others", part(b"moov", &[&part(b"rmra", &[b"/Users/Anna/film.mov"])]));
        // Its pictures in a box that would be overwritten.
        let mut skipped = film(&[(b"vide", &SEEN)], &[]).0;
        let from = skipped.windows(4).position(|w| w == b"mdat").unwrap();
        skipped[from..from + 4].copy_from_slice(b"skip");
        alone("pictures in a free box", skipped);
        // In pieces, the route's samples may be in any of them.
        alone("in pieces", [&whole[..], &part(b"moof", &[&part(b"mfhd", &[&be(&[0, 1])])])].concat());
        let place = be(&[at[1][0].start as u32]);
        let to = |n: usize| {
            let mut file = whole.clone();
            let from = file.windows(4).rposition(|w| w == place).unwrap();
            file[from..from + 4].copy_from_slice(&(n as u32).to_be_bytes());
            file
        };
        assert_eq!(clean(&mut to(at[1][0].start)), Told::Cut, "the control");
        alone("a route over a picture", to(at[0][1].start));
        alone("a route over the description", to(whole.len() - 30));
        // The same in a film without a route is a film like any other.
        let mut pieces = film(&[(b"vide", &SEEN)], &[]).0;
        pieces
            .extend(part(b"moof", &[&part(b"traf", &[&part(b"udta", &[PLACE]), &part(b"uuid", &[&LIVE[0], PLACE])])]));
        assert_eq!((clean(&mut pieces), has(&pieces, PLACE)), (Told::Cut, false));
    }

    /// What lies among the pictures and is nobody's, such as a scene that was cut away, goes. Where it isn't known what is
    /// whose, it stays.
    #[test]
    fn what_no_track_has_goes_too() {
        let scenes: [&[u8]; 3] = [b"picture one", b"a scene that was cut away", b"the third picture"];
        let (whole, at) = film(&[(b"vide", &scenes), (b"soun", &HEARD)], &[]);
        // The table of the pictures skips the second.
        let place = |s: &Span| be(&[s.start as u32]);
        let (tables, second) = ([place(&at[0][0]), place(&at[0][1]), place(&at[0][2])].concat(), place(&at[0][0]));
        let lengths = [be(&[11]), be(&[25]), be(&[17])].concat();
        let cut = |file: &[u8]| {
            let mut file = file.to_vec();
            let from = file.windows(12).position(|w| w == tables).unwrap();
            file[from + 4..from + 8].copy_from_slice(&second);
            let from = file.windows(12).position(|w| w == lengths).unwrap();
            file[from + 4..from + 8].fill(0);
            file
        };
        let mut file = cut(&whole);
        assert!(has(&file, b"cut away"));
        assert_eq!((clean(&mut file), has(&file, b"cut away")), (Told::Cut, false));
        for s in [&b"picture one"[..], b"the third picture", b"sound a", b"sound b", b"sound c"] {
            assert!(has(&file, s), "{}", String::from_utf8_lossy(s));
        }
        // A sound that says one length for all of its samples may mean another.
        let mut file = cut(&whole);
        let sizes = [be(&[0, 3]), be(&[7, 7, 7])].concat();
        let from = file.windows(20).position(|w| w == sizes).unwrap();
        file[from..from + 4].copy_from_slice(&be(&[1]));
        assert_eq!((clean(&mut file), has(&file, b"cut away")), (Told::Cut, true));
        assert!(has(&file, b"sound c"));
    }

    /// Cut off anywhere, or with any of its bytes changed, it is never a panic; the length stays, and one that isn't followed
    /// isn't touched.
    #[test]
    fn no_broken_film_is_too_much() {
        let (whole, _) = phone();
        let mut seed = 5u64;
        let mut next = move |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let mut came = [0; 3];
        let mut tried = |file: Vec<u8>| {
            let mut now = file.clone();
            let told = clean(&mut now);
            assert_eq!(now.len(), file.len());
            assert!(told == Told::Cut || now == file);
            came[[Told::Nothing, Told::Cut, Told::MayTell].iter().position(|t| *t == told).expect("one of these")] += 1;
        };
        (0..whole.len()).for_each(|n| tried(whole[..n].to_vec()));
        for _ in 0..20_000 {
            let mut file = whole.clone();
            for _ in 0..=next(3) {
                let at = next(file.len());
                file[at] = [0, 1, 0x7f, 0xff, next(256) as u8][next(5)];
            }
            tried(file);
        }
        assert!(came[1] > 1000 && came[2] > 1000, "{came:?}");
    }

    /// Small files that claim much more than they have, or the same bytes over and over, are done with at once.
    #[test]
    fn a_film_can_t_ask_for_work_without_end() {
        let big = vec![7u8; 4 << 20];
        let samples: [&[u8]; 1] = [&big];
        let started = std::time::Instant::now();
        let (whole, at) = film(&[(b"vide", &SEEN), (b"text", &samples)], &[]);
        // Two hundred thousand chunks, all of them the same four megabytes.
        let n = 200_000;
        let table = part(
            b"stbl",
            &[
                &part(b"stsc", &[&be(&[0, 1, 1, 1, 1])]),
                &part(b"stsz", &[&be(&[0, big.len() as u32, u32::MAX])]),
                &part(b"stco", &[&be(&[0, n]), &be(&vec![at[1][0].start as u32; n as usize])]),
            ],
        );
        let media = part(b"mdia", &[&handler(b"text", b""), &part(b"minf", &[&table])]);
        let track = part(b"trak", &[&dated(b"tkhd", &[9, 0, 9]), &media]);
        let mut same = [&whole[..], &part(b"moov", &[&track])].concat();
        assert_eq!(clean(&mut same), Told::MayTell);
        // A car camera's list of the same, and a list of nothing but empty boxes.
        let mut block = part(b"free", &[b"GPS ", &big]);
        let mut list = vec![0; 8];
        (0..n).for_each(|_| list.extend(be(&[0, block.len() as u32])));
        block.extend(part(b"moov", &[&part(b"gps ", &[&list])]));
        assert_eq!(clean(&mut block), Told::Cut);
        assert!(block[8..(4 << 20) + 12].iter().all(|b| *b == 0));
        let empty = part(b"free", &[]).repeat(MOST + 1);
        assert_eq!(clean(&mut part(b"moov", &[&empty])), Told::MayTell);
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }

    #[test]
    fn a_film_is_known_by_its_first_bytes() {
        assert!(takes(&phone().0) && takes(b"\0\0\0\x08wide\0\0\x10\0mdat"));
        assert!(!takes(b"Oh, free wine") && !takes(b"") && !takes(b"\xff\xfb\x90\x64"));
    }

    /// What is to see, hear and read in a film: each track's kind and its samples.
    fn content(file: &[u8]) -> Vec<(Kind, Vec<Vec<u8>>)> {
        let mut out = Vec::new();
        for m in parts(file, 0..file.len(), true).expect("a film").iter().filter(|m| &m.kind == b"moov") {
            for t in parts(file, m.body..m.to, false).expect("its tracks").iter().filter(|t| &t.kind == b"trak") {
                let t = Track::of(file, *t).expect("a track");
                let samples = t.samples(file).expect("its samples");
                out.push((t.what, samples.into_iter().map(|s| file[s].to_vec()).collect()));
            }
        }
        out
    }

    /// Films that ffmpeg made (testdata/told/films/make.py), which say where, when and with what as phones, cameras and
    /// screen recorders do: nothing of that is left, and what is to see, hear and read is as it was.
    #[test]
    fn films_that_another_program_made_say_nothing_any_more() {
        // Its name, the file, what stays, and how many tracks go.
        type Made<'a> = (&'a str, &'a [u8], &'a [&'a [u8]], usize);
        let films: [Made<'_>; 7] = [
            ("android.mp4", include_bytes!("../../testdata/told/films/android.mp4"), &[b"Holiday", b"Somebody"], 0),
            ("iphone.mov", include_bytes!("../../testdata/told/films/iphone.mov"), &[b"Holiday"], 0),
            ("timecode.mov", include_bytes!("../../testdata/told/films/timecode.mov"), &[], 1),
            ("pieces.mp4", include_bytes!("../../testdata/told/films/pieces.mp4"), &[], 0),
            ("talk.mp4", include_bytes!("../../testdata/told/films/talk.mp4"), &[b"The GPS says left."], 0),
            ("drone.mp4", include_bytes!("../../testdata/told/films/drone.mp4"), &[], 1),
            (
                "song.m4a",
                include_bytes!("../../testdata/told/films/song.m4a"),
                &[b"The Song", b"The Album", b"covr"],
                0,
            ),
        ];
        for (name, was, stays, fewer) in films {
            let mut now = was.to_vec();
            assert_eq!(clean(&mut now), Told::Cut, "{name}");
            for told in [&b"SECRET"[..], b"+52.52", b"VideoHandler", b"2025-12"] {
                assert!(!has(&now, told), "{name}: {}", String::from_utf8_lossy(told));
            }
            assert!(stays.iter().all(|s| has(&now, s)), "{name}");
            let (mut a, b) = (content(was), content(&now));
            assert!(!b.is_empty() && a.len() == b.len() + fewer, "{name}: {} tracks of {}", b.len(), a.len());
            a.truncate(b.len());
            assert!(a == b && now.len() == was.len(), "{name}");
            assert_eq!(clean(&mut now), Told::Nothing, "{name}");
        }
    }

    /// Real films, in the folder `PE_FILMS`: each is cleaned and written beside itself as `clean-` and its name, for a look at
    /// both with other programs (`scripts/media/same-film.py` compares every picture and every sound).
    #[test]
    #[ignore = "needs a folder of films"]
    fn real_films_are_cleaned() {
        let folder = std::path::PathBuf::from(std::env::var("PE_FILMS").expect("PE_FILMS"));
        for f in std::fs::read_dir(&folder).expect("a folder").flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            let mut bytes = std::fs::read(f.path()).expect("read");
            if name.starts_with("clean-") || !takes(&bytes) {
                continue;
            }
            println!("{name}: {:?}", clean(&mut bytes));
            std::fs::write(folder.join(format!("clean-{name}")), bytes).expect("written");
        }
    }
}
