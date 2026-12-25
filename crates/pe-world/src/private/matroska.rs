//! What an MKV or a WebM says of whoever made it, overwritten in place like [`super::film`]'s.
//!
//! - **It is made of elements,** each with its number, its length and what is in it. One that tells something becomes a `Void`
//!   of the same length, which every reader skips.
//! - **What goes:** when it was made, with which programs, its file's name, whatever a tag says that isn't on the list of what
//!   makes a song or a film ([`KEPT`]), and attached files but for subtitles' fonts and the cover.
//! - **What stays:** the title, the chapters, the tracks with their names, and every picture and sound, none of which is looked
//!   at.
//! - **Sums:** some programs write one in front of a part, over all that follows there. It is worked out anew.
//!
//! As there: the whole file is looked through before a byte is written, and one that isn't built as expected isn't touched.

use std::ops::Range;

use super::{Told, cover as cover_of};

/// An element: where its number starts, where what is in it does, and where it ends. `open`: its length isn't said, and it goes
/// on until something comes that can't be in it.
#[derive(Clone, Copy, Debug)]
struct Element {
    from: usize,
    body: usize,
    to: usize,
    id: u32,
    open: bool,
}

const HEAD: u32 = 0x1a45_dfa3;
const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_a966;
const TRACKS: u32 = 0x1654_ae6b;
const CLUSTER: u32 = 0x1f43_b675;
const TAGS: u32 = 0x1254_c367;
const ATTACHMENTS: u32 = 0x1941_a469;
/// What else a segment has: the list of its parts, the places to jump to and the chapters.
const OTHERS: [u32; 3] = [0x114d_9b74, 0x1c53_bb6b, 0x1043_a770];
const VOID: u32 = 0xec;
const SUM: u32 = 0xbf;

/// The names of tags that stay: what makes a song a song, how loud it is, and what is counted of the film itself.
const KEPT: [&str; 21] = [
    "TITLE",
    "SUBTITLE",
    "ARTIST",
    "LEAD_PERFORMER",
    "ALBUM",
    "ALBUM_ARTIST",
    "COMPOSER",
    "GENRE",
    "PART_NUMBER",
    "TOTAL_PARTS",
    "TRACK",
    "DISC",
    "LANGUAGE",
    "REPLAYGAIN_GAIN",
    "REPLAYGAIN_PEAK",
    "DURATION",
    "BPS",
    "NUMBER_OF_FRAMES",
    "NUMBER_OF_BYTES",
    "STEREO_MODE",
    "ALPHA_MODE",
];

/// More elements than this in one place has no film.
const MOST: usize = 1 << 20;

/// Whether a file that starts with `head` is one of these.
pub(super) fn takes(head: &[u8]) -> bool {
    head.starts_with(&HEAD.to_be_bytes())
}

/// Overwrites what `file` says of whoever made it.
pub(super) fn clean(file: &mut [u8]) -> Told {
    let Some(plan) = Plan::of(file) else { return Told::MayTell };
    let says = |span: &Range<usize>| file[span.clone()].iter().any(|b| *b != 0);
    let same = |(at, now): &(usize, Vec<u8>)| file[*at..at + now.len()] == now[..];
    if !plan.wiped.iter().any(says) && plan.written.iter().all(same) {
        return Told::Nothing;
    }
    plan.wiped.into_iter().for_each(|span| file[span].fill(0));
    plan.void.into_iter().for_each(|e| void(&mut file[e]));
    plan.written.into_iter().for_each(|(at, now)| file[at..at + now.len()].copy_from_slice(&now));
    // The innermost first: a sum is over the ones below it.
    for (at, over) in plan.sums.into_iter().rev() {
        let sum = crc32(&file[over]);
        file[at..at + 4].copy_from_slice(&sum.to_le_bytes());
    }
    Told::Cut
}

/// Makes `element`, all of it, a `Void` of the same length with zeros in it.
fn void(element: &mut [u8]) {
    let n = element.len();
    element.fill(0);
    element[0] = VOID as u8;
    if n < 9 {
        element[1] = 0x80 | (n - 2) as u8;
    } else {
        element[1..9].copy_from_slice(&(1 << 56 | (n - 9) as u64).to_be_bytes());
    }
}

/// The usual sum of 32 bits (as in ZIP and PNG).
fn crc32(b: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut n = 0;
        while n < 256 {
            let (mut c, mut k) = (n as u32, 0);
            while k < 8 {
                c = if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
                k += 1;
            }
            table[n] = c;
            n += 1;
        }
        table
    };
    !b.iter().fold(!0, |c, x| TABLE[((c ^ u32::from(*x)) & 0xff) as usize] ^ (c >> 8))
}

/// The number at `at`, up to `most` bytes long, and how long it is: as it stands, or without the mark that says its length.
fn number(b: &[u8], at: usize, most: usize, whole: bool) -> Option<(u64, usize)> {
    let first = *b.get(at)?;
    let n = first.leading_zeros() as usize + 1;
    let all = b.get(at..at + n).filter(|_| n <= most)?;
    let value = all.iter().fold(0, |v, x| v << 8 | u64::from(*x));
    Some((if whole { value } else { value & !(1 << (7 * n)) }, n))
}

fn element(b: &[u8], from: usize, end: usize) -> Option<Element> {
    let (id, n) = number(b, from, 4, true)?;
    let (len, m) = number(b, from + n, 8, false)?;
    let body = from + n + m;
    // All ones: not said.
    let open = len == (1 << (7 * m)) - 1;
    let to = if open { end } else { body.checked_add(usize::try_from(len).ok()?)? };
    (body <= end && to <= end).then_some(Element { from, body, to, id: id as u32, open })
}

/// The elements that fill `span`, none of them open.
fn elements(b: &[u8], span: Range<usize>) -> Option<Vec<Element>> {
    let (mut from, mut out) = (span.start, Vec::new());
    while from < span.end {
        let e = element(b, from, span.end).filter(|e| !e.open && out.len() < MOST)?;
        from = e.to;
        out.push(e);
    }
    Some(out)
}

/// Where a cluster of unsaid length ends: before the first element that can't be in one.
fn cluster_end(b: &[u8], from: usize, end: usize) -> Option<usize> {
    let mut at = from;
    while at < end {
        let e = element(b, at, end)?;
        // Its time, its place, the length of the one before, blocks alone and in groups, and the two that are anywhere.
        if ![0xe7, 0xa7, 0xab, 0xa3, 0xa0, 0x5854, VOID, SUM].contains(&e.id) {
            return Some(at);
        }
        if e.open {
            return None;
        }
        at = e.to;
    }
    Some(end)
}

#[derive(Default)]
struct Plan {
    /// Elements that become `Void`s.
    void: Vec<Range<usize>>,
    /// What becomes zeros: all of those, and texts that have to be there.
    wiped: Vec<Range<usize>>,
    /// The covers as they are to be, and where each is.
    written: Vec<(usize, Vec<u8>)>,
    /// Where a sum is, and over what.
    sums: Vec<(usize, Range<usize>)>,
}

impl Plan {
    fn of(b: &[u8]) -> Option<Plan> {
        let mut p = Plan::default();
        let (mut at, mut films) = (0, 0);
        while at < b.len() {
            let e = element(b, at, b.len())?;
            match e.id {
                HEAD if !e.open => {}
                VOID if !e.open => p.wiped.push(e.body..e.to),
                SEGMENT => {
                    p.segment(b, &e)?;
                    films += 1;
                }
                _ => return None,
            }
            at = e.to;
        }
        (films > 0).then_some(p)
    }

    /// `e` goes, but for what it was.
    fn lose(&mut self, e: &Element) {
        self.void.push(e.from..e.to);
        self.wiped.push(e.body..e.to);
    }

    fn segment(&mut self, b: &[u8], segment: &Element) -> Option<()> {
        let (mut at, mut tracks, mut unsure) = (segment.body, false, false);
        while at < segment.to {
            let mut e = match element(b, at, segment.to) {
                Some(e) => e,
                // Cut off among the pictures.
                None if number(b, at, 4, true).is_some_and(|(id, _)| id == u64::from(CLUSTER)) => break,
                None => return None,
            };
            if e.open {
                if e.id != CLUSTER {
                    return None;
                }
                e.to = cluster_end(b, e.body, segment.to)?;
            }
            match e.id {
                CLUSTER => {
                    unsure = e.open;
                    at = e.to;
                    continue;
                }
                INFO => self.info(b, &e)?,
                TRACKS => {
                    tracks = true;
                    self.tracks(b, &e)?;
                }
                TAGS => self.tags(b, &e)?,
                ATTACHMENTS => self.attachments(b, &e)?,
                VOID => self.wiped.push(e.body..e.to),
                // Over the whole film, so it is worked out last.
                SUM if at == segment.body && e.to - e.body == 4 => self.sums.push((e.body, e.to..segment.to)),
                SUM => {}
                id if OTHERS.contains(&id) => {}
                // It may belong to the cluster before it, which doesn't say where it ends.
                _ if unsure => return None,
                _ => self.lose(&e),
            }
            unsure = false;
            at = e.to;
        }
        tracks.then_some(())
    }

    /// The sum that `of` begins with, if any: over all that is behind it.
    fn sum(&mut self, of: &Element, all: &[Element]) {
        if let Some(s) = all.first().filter(|s| s.id == SUM && s.to - s.body == 4) {
            self.sums.push((s.body, s.to..of.to));
        }
    }

    fn info(&mut self, b: &[u8], info: &Element) -> Option<()> {
        let all = elements(b, info.body..info.to)?;
        self.sum(info, &all);
        for e in &all {
            match e.id {
                // The programs: they have to be named, so the names become empty.
                0x4d80 | 0x5741 => self.wiped.push(e.body..e.to),
                // When it was made, its own file's name and those of the ones before and after it.
                0x4461 | 0x7384 | 0x003c_83ab | 0x003e_83bb => self.lose(e),
                VOID => self.wiped.push(e.body..e.to),
                _ => {}
            }
        }
        Some(())
    }

    /// Only looked at: a track that is nothing to see, hear or read might be the route, and its blocks lie among the others.
    fn tracks(&mut self, b: &[u8], tracks: &Element) -> Option<()> {
        for t in elements(b, tracks.body..tracks.to)?.iter().filter(|t| t.id == 0xae) {
            let what = elements(b, t.body..t.to)?.into_iter().find(|e| e.id == 0x83)?;
            // Pictures, sound, both, a logo, subtitles and buttons.
            let what = b[what.body..what.to].iter().fold(0u64, |v, x| v << 8 | u64::from(*x));
            if ![1, 2, 3, 0x10, 0x11, 0x12].contains(&what) {
                return None;
            }
        }
        Some(())
    }

    fn tags(&mut self, b: &[u8], tags: &Element) -> Option<()> {
        let all = elements(b, tags.body..tags.to)?;
        self.sum(tags, &all);
        for tag in all.iter().filter(|t| t.id == 0x7373) {
            let words = elements(b, tag.body..tag.to)?;
            self.sum(tag, &words);
            for w in words.iter().filter(|w| w.id == 0x67c8) {
                let says = elements(b, w.body..w.to)?;
                let name = says.iter().find(|e| e.id == 0x45a3).map(|e| String::from_utf8_lossy(&b[e.body..e.to]));
                let stays =
                    name.is_some_and(|n| KEPT.contains(&n.trim_end_matches('\0').to_ascii_uppercase().as_str()));
                // One below it says more of the same, such as an artist's address.
                if !stays || says.iter().any(|e| e.id == 0x67c8) {
                    self.lose(w);
                }
            }
        }
        Some(())
    }

    fn attachments(&mut self, b: &[u8], list: &Element) -> Option<()> {
        let all = elements(b, list.body..list.to)?;
        self.sum(list, &all);
        for file in all.iter().filter(|f| f.id == 0x61a7) {
            let parts = elements(b, file.body..file.to)?;
            let text = |id: u32| {
                let e = parts.iter().find(|e| e.id == id);
                e.map(|e| String::from_utf8_lossy(&b[e.body..e.to]).to_ascii_lowercase()).unwrap_or_default()
            };
            let (kind, name) = (text(0x4660), text(0x466e));
            let font = kind.starts_with("font/") || kind.contains("truetype") || kind.contains("opentype");
            let cover =
                ["cover.", "cover_land.", "small_cover.", "small_cover_land."].iter().any(|c| name.starts_with(c));
            let data = parts.iter().find(|e| e.id == 0x465c).filter(|_| cover);
            let now = data.and_then(|e| Some((e.body, cover_of(&b[e.body..e.to])?)));
            match now {
                Some(now) => self.written.push(now),
                None if font => {}
                None => self.lose(file),
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(file: &[u8], what: &[u8]) -> bool {
        file.windows(what.len()).any(|w| w == what)
    }

    /// An element, its length in eight bytes, or in one.
    fn part(id: u32, inside: &[&[u8]]) -> Vec<u8> {
        let inside = inside.concat();
        let id: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        let len = match inside.len() {
            n @ 0..127 => vec![0x80 | n as u8],
            n => (1u64 << 56 | n as u64).to_be_bytes().to_vec(),
        };
        [id, len, inside].concat()
    }

    /// `inside` behind its sum.
    fn summed(id: u32, inside: &[&[u8]]) -> Vec<u8> {
        let inside = inside.concat();
        part(id, &[&part(SUM, &[&crc32(&inside).to_le_bytes()]), &inside])
    }

    fn word(name: &str, says: &[u8]) -> Vec<u8> {
        part(0x67c8, &[&part(0x45a3, &[name.as_bytes()]), &part(0x4487, &[says])])
    }

    fn track(what: u8) -> Vec<u8> {
        part(TRACKS, &[&part(0xae, &[&part(0xd7, &[&[1]]), &part(0x83, &[&[what]]), &part(0x536e, &[b"English"])])])
    }

    fn film(tracks: &[u8], more: &[&[u8]]) -> Vec<u8> {
        let info = summed(
            INFO,
            &[
                &part(0x7ba9, &[b"Holiday"]),
                &part(0x4d80, &[b"SECRET muxer"]),
                &part(0x4461, &[b"SECRETat"]),
                &part(0x7384, &[b"C:/Users/SECRET/film.mkv"]),
            ],
        );
        let pictures = part(CLUSTER, &[&part(0xe7, &[&[0]]), &part(0xa3, &[b"\x81\0\0\x80the picture"])]);
        [part(HEAD, &[&part(0x4282, &[b"webm"])]), summed(SEGMENT, &[&info, tracks, &pictures, &more.concat()])]
            .concat()
    }

    /// Every sum in it is right.
    fn right(b: &[u8], span: Range<usize>) -> usize {
        let all = elements(b, span).expect("whole");
        let mut n = 0;
        for e in all.iter().filter(|e| [SEGMENT, INFO, TAGS, ATTACHMENTS].contains(&e.id)) {
            let below = elements(b, e.body..e.to).expect("whole");
            if let Some(s) = below.first().filter(|s| s.id == SUM) {
                assert_eq!(b[s.body..s.to], crc32(&b[s.to..e.to]).to_le_bytes(), "the sum at {}", s.from);
                n += 1;
            }
            n += if e.id == SEGMENT { right(b, e.body..e.to) } else { 0 };
        }
        n
    }

    /// The names of people, places, programs and files go; the title, the pictures and the fonts stay, every sum is right,
    /// and the file is as long as it was.
    #[test]
    fn a_film_says_nothing_of_its_maker() {
        let jpeg = b"\xff\xd8\xff\xe1\x00\x0fExif\0\0SECRET1\xff\xda\x00\x02 the cover \xff\xd9SECRET2";
        let file = |name: &str, kind: &str, data: &[u8]| {
            let parts = [part(0x466e, &[name.as_bytes()]), part(0x4660, &[kind.as_bytes()]), part(0x465c, &[data])];
            part(0x61a7, &[&parts.concat()])
        };
        let words = [word("ARTIST", b"Somebody"), word("LOCATION", b"SECRET place"), word("comment", &[b'S'; 300])];
        let more = [
            summed(TAGS, &[&part(0x7373, &[&part(0x63c0, &[]), &words.concat()])]),
            summed(
                ATTACHMENTS,
                &[
                    &file("SECRET notes.txt", "text/plain", b"SECRET words"),
                    &file("Font.ttf", "application/x-truetype-font", b"the font"),
                    &file("cover.jpg", "image/jpeg", jpeg),
                ],
            ),
            part(0x4321, &[b"SECRET: nobody knows what this is"]),
        ];
        let was = film(&track(1), &more.each_ref().map(|m| &m[..]));
        let mut now = was.clone();
        assert_eq!((clean(&mut now), now.len()), (Told::Cut, was.len()));
        assert!(!has(&now, b"SECRET") && !has(&now, b"SSS") && !has(&now, b"Exif"));
        for stays in [&b"Holiday"[..], b"Somebody", b"the font", b" the cover ", b"the picture", b"English", b"webm"] {
            assert!(has(&now, stays), "{}", String::from_utf8_lossy(stays));
        }
        assert_eq!((right(&was, 0..was.len()), right(&now, 0..now.len())), (4, 4));
        let again = now.clone();
        assert_eq!((clean(&mut now), now == again), (Told::Nothing, true), "once is enough");
    }

    /// Two that ffmpeg made (testdata/told/films/make.py): nothing of what they said is left, and every picture and sound is as
    /// it was.
    #[test]
    fn films_that_another_program_made_say_nothing_any_more() {
        let films: [(&str, &[u8]); 2] = [
            ("words.mkv", include_bytes!("../../testdata/told/films/words.mkv")),
            ("words.webm", include_bytes!("../../testdata/told/films/words.webm")),
        ];
        for (name, was) in films {
            let mut now = was.to_vec();
            assert_eq!((clean(&mut now), now.len()), (Told::Cut, was.len()), "{name}");
            for told in [&b"SECRET"[..], b"+52.52", b"Lavf", b"notes.py"] {
                assert!(has(was, told) || told == b"notes.py" && name == "words.webm", "{name}");
                assert!(!has(&now, told), "{name}: {}", String::from_utf8_lossy(told));
            }
            assert!(has(&now, b"Holiday") && has(&now, b"Somebody"), "{name}");
            let sums = right(was, 0..was.len());
            assert_eq!(right(&now, 0..now.len()), sums, "{name}");
            let clusters = |b: &[u8]| {
                let all = elements(b, 0..b.len()).expect("whole");
                let film = all.iter().find(|e| e.id == SEGMENT).expect("a film");
                let all = elements(b, film.body..film.to).expect("whole");
                all.iter().filter(|e| e.id == CLUSTER).map(|e| b[e.from..e.to].to_vec()).collect::<Vec<_>>()
            };
            assert!(!clusters(was).is_empty() && clusters(was) == clusters(&now), "{name}");
            assert_eq!(clean(&mut now), Told::Nothing, "{name}");
        }
    }

    /// A recording that a browser or a screen recorder wrote as it went doesn't say how long its parts are.
    #[test]
    fn a_film_that_was_written_as_it_went() {
        let open = |id: u32, inside: &[&[u8]]| {
            [&id.to_be_bytes()[..], &[0x01, 255, 255, 255, 255, 255, 255, 255], &inside.concat()].concat()
        };
        let info = part(INFO, &[&part(0x4461, &[b"SECRETat"])]);
        let pictures = open(CLUSTER, &[&part(0xe7, &[&[0]]), &part(0xa3, &[b"\x81\0\0\x80the picture"])]);
        let tags = part(TAGS, &[&part(0x7373, &[&word("COMMENT", b"SECRET")])]);
        let segment = open(SEGMENT, &[&info, &track(2), &pictures, &pictures, &tags]);
        let mut file = [part(HEAD, &[]), segment].concat();
        assert_eq!(clean(&mut file), Told::Cut);
        assert!(!has(&file, b"SECRET") && has(&file, b"the picture"));
        // What isn't known behind such a part may be a picture of it.
        let odd = open(SEGMENT, &[&info, &track(2), &pictures, &part(0xaf, &[b"a protected picture"])]);
        assert_eq!(clean(&mut [part(HEAD, &[]), odd].concat()), Told::MayTell);
        // Cut off among the pictures, as after a crash.
        let whole = film(&track(1), &[]);
        let at = whole.windows(11).position(|w| w == b"the picture").unwrap();
        let mut cut =
            [&part(HEAD, &[])[..], &SEGMENT.to_be_bytes(), &[0x01, 255, 255, 255, 255, 255, 255, 255]].concat();
        let body = whole.windows(4).position(|w| w == INFO.to_be_bytes()).unwrap();
        cut.extend_from_slice(&whole[body..at + 3]);
        assert_eq!((clean(&mut cut), has(&cut, b"SECRET")), (Told::Cut, false));
    }

    /// What can't be followed stays as it is: a track of an unknown kind, no tracks, another kind of file, and any broken one.
    #[test]
    fn what_cannot_be_followed_is_left_alone() {
        let alone = |what: &str, file: Vec<u8>| {
            let mut now = file.clone();
            assert!(clean(&mut now) == Told::MayTell && now == file, "{what}");
        };
        alone("a track that is no picture and no sound", film(&track(0x21), &[]));
        alone("no tracks", film(&[], &[]));
        alone("nothing", Vec::new());
        let whole = film(&track(1), &[&part(TAGS, &[&part(0x7373, &[&word("COMMENT", b"SECRET")])])]);
        assert!(takes(&whole) && !takes(b"RIFF"));
        let mut seed = 5u64;
        let mut next = move |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let mut came = [0; 2];
        let mut tried = |file: Vec<u8>| {
            let mut now = file.clone();
            let told = clean(&mut now);
            assert!(now.len() == file.len() && (told == Told::Cut || now == file));
            came[usize::from(told == Told::Cut)] += 1;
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
        assert!(came.iter().all(|n| *n > 1000), "{came:?}");
    }

    /// A `Void` is as long as what it takes the place of, whatever that length is.
    #[test]
    fn a_void_fits() {
        for n in 2..400 {
            let mut b = vec![7; n + 3];
            void(&mut b[..n]);
            let e = element(&b, 0, b.len()).unwrap();
            assert_eq!((e.id, e.to, b[n]), (VOID, n, 7));
            assert!(b[e.body..n].iter().all(|x| *x == 0));
        }
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926, "the sum everybody checks theirs with");
    }
}
