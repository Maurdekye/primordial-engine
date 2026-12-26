//! What an MP3 says beside its sound, overwritten in place like [`super::film`]'s: the list in front of it (ID3v2), and the two
//! kinds behind it (ID3v1 and APE).
//!
//! - **What stays** is what makes a song a song: title, artists, album, genre, numbers, lyrics, chapters and cover, how loud it
//!   is and where it begins and ends to the sample.
//! - **What goes** is the rest: comments, dates, who bought it and where, addresses, programs and whatever isn't known. An
//!   entry becomes a private one of the same length without an owner, which every reader skips.
//!
//! The sound itself isn't looked at.

use std::ops::Range;

use super::{Told, bytes, cover as cover_of};

/// The entries that stay, as versions 3 and 4 name them, and as version 2 does.
const KEPT: [&[u8; 4]; 24] = [
    b"TIT1", b"TIT2", b"TIT3", b"TPE1", b"TPE2", b"TPE3", b"TPE4", b"TALB", b"TRCK", b"TPOS", b"TCON", b"TCOM",
    b"TEXT", b"TBPM", b"TKEY", b"TLAN", b"TLEN", b"TCMP", b"USLT", b"SYLT", b"CHAP", b"CTOC", b"RVA2", b"RVAD",
];
const KEPT_2: [&[u8; 3]; 16] = [
    b"TT1", b"TT2", b"TT3", b"TP1", b"TP2", b"TP3", b"TP4", b"TAL", b"TRK", b"TPA", b"TCO", b"TCM", b"TXT", b"TBP",
    b"TLE", b"ULT",
];
/// What stays of APE's, in small letters.
const KEPT_APE: [&str; 12] = [
    "title",
    "subtitle",
    "artist",
    "album artist",
    "albumartist",
    "album",
    "track",
    "disc",
    "genre",
    "composer",
    "lyrics",
    "language",
];
/// How loud it is, in entries that a program names as it likes.
const LOUDNESS: [&str; 2] = ["replaygain_", "mp3gain_"];

/// Whether `file` is one of these.
pub(super) fn takes(file: &[u8]) -> bool {
    file.starts_with(b"ID3") || matches!(file, [0xff, b, ..] if b & 0xe6 == 0xe2)
}

/// Overwrites what `file` says of whoever made it or has it.
pub(super) fn clean(file: &mut [u8]) -> Told {
    let mut plan = Plan::default();
    if plan.front(file).and_then(|()| plan.back(file)).is_none() {
        return Told::MayTell;
    }
    let same = |(at, now): &(usize, Vec<u8>)| file[*at..at + now.len()] == now[..];
    if !plan.wiped.iter().any(|span| file[span.clone()].iter().any(|b| *b != 0)) && plan.written.iter().all(same) {
        return Told::Nothing;
    }
    plan.wiped.into_iter().for_each(|span| file[span].fill(0));
    plan.written.into_iter().for_each(|(at, now)| file[at..at + now.len()].copy_from_slice(&now));
    plan.named.into_iter().for_each(|(at, name)| file[at..at + name.len()].copy_from_slice(name));
    Told::Cut
}

/// A length that never looks like sound: seven bits in each byte.
fn seven(b: [u8; 4]) -> Option<usize> {
    b.iter().all(|x| *x < 0x80).then(|| b.iter().fold(0, |n, x| n << 7 | usize::from(*x)))
}

#[derive(Default)]
struct Plan {
    wiped: Vec<Range<usize>>,
    /// The covers as they are to be, and where each is.
    written: Vec<(usize, Vec<u8>)>,
    /// The entries that become private ones, and as what.
    named: Vec<(usize, &'static [u8])>,
}

impl Plan {
    /// The lists in front, one after the other.
    fn front(&mut self, b: &[u8]) -> Option<()> {
        let mut at = 0;
        while b[at..].starts_with(b"ID3") {
            let [version, _, flags] = bytes(b, at + 3)?;
            let end = (at + 10).checked_add(seven(bytes(b, at + 6)?)?).filter(|end| *end <= b.len())?;
            // Written so that nothing in it looks like sound, which moves its lengths, unless there was nothing to do.
            let moved = flags & 0x80 != 0 && b[at + 10..end].windows(2).any(|w| w == [0xff, 0]);
            if !(2..=4).contains(&version) || moved || version == 2 && flags & 0x40 != 0 {
                return None;
            }
            let mut from = at + 10;
            if version > 2 && flags & 0x40 != 0 {
                // More about the list itself. Version 4's length counts itself.
                let more = bytes(b, from)?;
                from =
                    from.checked_add(if version == 4 { seven(more)? } else { u32::from_be_bytes(more) as usize + 4 })?;
            }
            while from < end && b[from] != 0 {
                from = self.entry(b, version, from, end)?;
            }
            // Room for more, in which something may be left.
            self.wiped.push(from.min(end)..end);
            // Version 4's may have a foot as long as its head.
            at = end + if version == 4 && flags & 0x10 != 0 { 10 } else { 0 };
            if at > b.len() {
                return None;
            }
        }
        Some(())
    }

    /// One entry, and where the next one is.
    fn entry(&mut self, b: &[u8], version: u8, from: usize, end: usize) -> Option<usize> {
        let (body, len, stays, cover) = if version == 2 {
            let ([a, c, d], name) = (bytes(b, from + 3)?, bytes(b, from)?);
            (from + 6, u32::from_be_bytes([0, a, c, d]) as usize, KEPT_2.contains(&&name), &name == b"PIC")
        } else {
            let (name, len) = (bytes(b, from)?, bytes(b, from + 4)?);
            // iTunes wrote version 4 with version 3's lengths.
            let len = if version == 4 { seven(len)? } else { u32::from_be_bytes(len) as usize };
            (from + 10, len, KEPT.contains(&&name), &name == b"APIC")
        };
        let to = body.checked_add(len).filter(|to| *to <= end)?;
        let all = &b[body..to];
        let own = || {
            let says = String::from_utf8_lossy(all).to_ascii_lowercase();
            // In two bytes a letter, too.
            let says: String = says.chars().filter(|c| *c != '\0').collect();
            LOUDNESS.iter().any(|l| says.contains(l)) || says.contains("itunsmpb")
        };
        let named = &b[from..from + 4];
        if cover {
            // Its kind, what it shows and a few words come before the picture.
            let start = all.windows(3).position(|w| w == b"\xff\xd8\xff" || w == b"\x89PN");
            if let Some(now) = start.and_then(|s| Some((body + s, cover_of(&all[s..])?))) {
                self.written.push(now);
                return Some(to);
            }
        } else if stays || (named.starts_with(b"TXX") || named.starts_with(b"COM")) && own() {
            return Some(to);
        }
        self.wiped.push(body..to);
        if version == 2 {
            self.named.push((from, b"TXX"));
        } else {
            self.wiped.push(from + 8..from + 10);
            self.named.push((from, b"PRIV"));
        }
        Some(to)
    }

    /// The lists behind.
    fn back(&mut self, b: &[u8]) -> Option<()> {
        let mut end = b.len();
        if let Some(from) = end.checked_sub(128).filter(|from| b[*from..].starts_with(b"TAG")) {
            // The year, and the comment but for the song's number, which some put at its end.
            let numbered = b[from + 125] == 0 && b[from + 126] != 0;
            self.wiped.push(from + 93..from + if numbered { 125 } else { 127 });
            end = from;
        }
        let Some(foot) = end.checked_sub(32).filter(|foot| b[*foot..].starts_with(b"APETAGEX")) else {
            return Some(());
        };
        let n = |at: usize| bytes(b, at).map(|n| u32::from_le_bytes(n) as usize);
        let mut at = (foot + 32).checked_sub(n(foot + 12)?)?;
        for _ in 0..n(foot + 16)? {
            let len = n(at)?;
            let key = at + 8;
            let name = b.get(key..foot)?.iter().position(|x| *x == 0)?;
            let says = String::from_utf8_lossy(&b[key..key + name]).to_ascii_lowercase();
            let to = (key + name + 1).checked_add(len).filter(|to| *to <= foot)?;
            if !KEPT_APE.contains(&says.as_str()) && !LOUDNESS.iter().any(|l| says.starts_with(l)) {
                self.wiped.push(key + name + 1..to);
            }
            at = to;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOUND: &[u8] = b"\xff\xfb\x90\x64 all the sound there is";

    fn has(file: &[u8], what: &[u8]) -> bool {
        file.windows(what.len()).any(|w| w == what)
    }

    fn sevens(n: usize) -> [u8; 4] {
        [21, 14, 7, 0].map(|s| (n >> s & 0x7f) as u8)
    }

    /// A list of `entries` in front of a sound, with some room behind them.
    fn song(version: u8, entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut list = Vec::new();
        for (name, says) in entries {
            list.extend_from_slice(name.as_bytes());
            let n = says.len() as u32;
            match version {
                2 => list.extend_from_slice(&n.to_be_bytes()[1..]),
                3 => list.extend([&n.to_be_bytes()[..], &[0, 0]].concat()),
                _ => list.extend([&sevens(says.len())[..], &[0, 0]].concat()),
            }
            list.extend_from_slice(says);
        }
        list.extend([0; 40]);
        [&b"ID3"[..], &[version, 0, 0], &sevens(list.len()), &list, SOUND].concat()
    }

    /// In each version: what makes it a song stays, the rest goes, and the sound and the length are as they were.
    #[test]
    fn a_song_keeps_what_makes_it_a_song() {
        let cover = b"\0image/jpeg\0\x03\0\xff\xd8\xff\xe1\x00\x0fExif\0\0SECRET1\xff\xda\x00\x02 the cover \xff\xd9";
        let long = [b"\0eng\0SECRET ".repeat(30), vec![b'x'; 9]].concat();
        let new: [(&str, &[u8]); 9] = [
            ("TIT2", b"\0The Song"),
            ("COMM", &long),
            ("APIC", cover),
            ("TXXX", b"\0replaygain_track_gain\0-3 dB"),
            ("TXXX", b"\0recorded with\0SECRET"),
            ("COMM", b"\0eng iTunSMPB\0 00000000 00000210"),
            ("WXXX", b"\0\0https://example.org/SECRET"),
            ("TDRC", b"\x002025-12-24T18:01:02"),
            ("TALB", b"\0The Album"),
        ];
        let old: [(&str, &[u8]); 4] =
            [("TT2", b"\0The Song"), ("COM", b"\0eng\0SECRET"), ("TYE", b"\x002025"), ("TAL", b"\0The Album")];
        for (version, entries) in [(2, &old[..]), (3, &new[..]), (4, &new[..])] {
            let was = song(version, entries);
            let mut now = was.clone();
            assert!(takes(&now));
            assert_eq!((clean(&mut now), now.len()), (Told::Cut, was.len()), "version {version}");
            assert!(!has(&now, b"SECRET") && !has(&now, b"2025") && !has(&now, b"Exif"), "version {version}");
            assert!(has(&now, b"The Song") && has(&now, b"The Album") && now.ends_with(SOUND), "version {version}");
            if version > 2 {
                for stays in [&b"-3 dB"[..], b"00000210", b" the cover "] {
                    assert!(has(&now, stays), "version {version}: {}", String::from_utf8_lossy(stays));
                }
            }
            let again = now.clone();
            assert_eq!((clean(&mut now), now == again), (Told::Nothing, true), "once is enough");
        }
    }

    /// One that ffmpeg made (testdata/told/films/make.py), with a list in front of it and one behind.
    #[test]
    fn a_song_that_another_program_made_says_nothing_any_more() {
        let was = include_bytes!("../../testdata/told/films/song.mp3");
        let mut now = was.to_vec();
        assert_eq!((clean(&mut now), now.len()), (Told::Cut, was.len()));
        assert!(has(was, b"SECRET") && !has(&now, b"SECRET") && !has(&now, b"2025-12"));
        assert!(has(&now, b"The Song") && has(&now, b"The Album") && has(&now, b"APIC"));
        let sound = 10 + seven(bytes(was, 6).unwrap()).unwrap();
        assert_eq!(was[sound..was.len() - 128], now[sound..was.len() - 128]);
        assert_eq!(clean(&mut now), Told::Nothing);
    }

    #[test]
    fn the_lists_behind_a_song_are_cleaned_too() {
        let words = |s: &str, n: usize| [s.as_bytes(), &vec![0; n - s.len()]].concat();
        let mut last =
            [&b"TAG"[..], &words("The Song", 30), &words("Somebody", 30), &words("The Album", 30), b"2025"].concat();
        last.extend([words("SECRET comment", 28), vec![0, 7, 17]].concat());
        assert_eq!(last.len(), 128);
        let item = |name: &str, says: &[u8]| {
            [&(says.len() as u32).to_le_bytes()[..], &[0; 4], name.as_bytes(), &[0], says].concat()
        };
        let items =
            [item("Artist", b"Somebody else"), item("Comment", b"SECRET"), item("MP3GAIN_MINMAX", b"089,210")].concat();
        let n = |n: usize| (n as u32).to_le_bytes();
        let foot = [&b"APETAGEX"[..], &n(2000), &n(items.len() + 32), &n(3), &n(0), &[0; 8]].concat();
        let was = [SOUND, &items, &foot, &last].concat();
        let mut now = was.clone();
        assert_eq!((clean(&mut now), now.len()), (Told::Cut, was.len()));
        assert!(!has(&now, b"SECRET") && !has(&now, b"2025"));
        assert!(has(&now, b"The Song") && has(&now, b"Somebody else") && has(&now, b"089,210"));
        assert!(now.ends_with(&[0, 7, 17]) && now.starts_with(SOUND), "its number and its genre");
        assert_eq!(clean(&mut now), Told::Nothing);
        assert_eq!(clean(&mut SOUND.to_vec()), Told::Nothing, "a bare one says nothing");
        // One that says it has more entries than there are isn't followed.
        let foot = [&b"APETAGEX"[..], &n(2000), &n(items.len() + 32), &n(4), &n(0), &[0; 8]].concat();
        assert_eq!(clean(&mut [SOUND, &items, &foot].concat()), Told::MayTell);
    }

    /// Cut off anywhere or with any byte changed, never a panic; one that isn't followed isn't touched.
    #[test]
    fn no_broken_song_is_too_much() {
        let whole = song(4, &[("TIT2", b"\0The Song"), ("COMM", b"\0eng\0SECRET"), ("APIC", b"\0\0\0\0\xff\xd8\xff")]);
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
}
