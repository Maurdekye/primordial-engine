//! JPEG, PNG, WebP and GIF: each a list of parts. A file is written anew with the parts on a list of its kind and no other,
//! as they were. Each function gives `None` for a file it can't follow to a picture.
//!
//! What a note says about which way up the picture is goes into a note of our own that says nothing else.

use super::bytes;

/// A photograph's notes (Exif) in a JPEG start so.
const EXIF: &[u8] = b"Exif\0\0";

/// Which way up a picture is, 1 to 8, from its notes: as pe-app's decoder reads it (`image`'s `Orientation`), so that a
/// picture is shown as before.
fn turn_of(notes: &[u8]) -> Option<u8> {
    let big = match &bytes::<4>(notes, 0)? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let n16 = |at| bytes(notes, at).map(|b| if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) });
    let n32 = |at| bytes(notes, at).map(|b| if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) });
    let list = n32(4)? as usize;
    for k in 0..usize::from(n16(list)?) {
        let at = list + 2 + 12 * k;
        let (tag, format, count, value) = (n16(at)?, n16(at + 2)?, n32(at + 4)?, n16(at + 8)?);
        if (tag, format, count) == (0x112, 3, 1) {
            return u8::try_from(value).ok().filter(|v| (1..=8).contains(v));
        }
    }
    None
}

/// Notes that say which way up a picture is and nothing else; `None` for one that stands as it lies in its file.
fn notes(turn: Option<u8>) -> Option<Vec<u8>> {
    let turn = turn.filter(|t| (2..=8).contains(t))?;
    let mut b = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\0\0\0\0\0\0\0".to_vec();
    b[19] = turn;
    Some(b)
}

/// A JPEG's segments, up to its end mark: tables, frames and scans, its colour profile, and what says how its colours are
/// kept. Small pictures inside it go, and all behind its end: another picture, a film.
pub(super) fn jpeg(f: &[u8]) -> Option<Vec<u8>> {
    fn keep(out: &mut Vec<u8>, code: u8, data: &[u8]) {
        out.extend_from_slice(&[0xff, code]);
        out.extend_from_slice(&(data.len() as u16 + 2).to_be_bytes());
        out.extend_from_slice(data);
    }
    let mut out = f.get(..2)?.to_vec();
    // `front`: where notes go, behind the header if there is one.
    let (mut at, mut front, mut turn, mut scans) = (2, 2, None, false);
    // One that breaks off after a scan ends there: what came of the picture is kept.
    while let Some((code, data, next)) = segment(f, at) {
        at = next;
        match code {
            0xd9 => {
                out.extend_from_slice(&[0xff, code]);
                break;
            }
            0xda => {
                keep(&mut out, code, data);
                scans = true;
                at = scan_end(f, next);
                out.extend_from_slice(&f[next..at]);
            }
            0xc0..=0xcf | 0xdb..=0xdd => keep(&mut out, code, data),
            0xe0 if data.starts_with(b"JFIF\0") && data.len() >= 14 => {
                // Without the small picture it may hold: 0 by 0 pixels.
                let first = out.len() == 2;
                keep(&mut out, code, &[&data[..12], &[0, 0]].concat());
                front = if first { out.len() } else { front };
            }
            // A single picture of a film: it uses the usual tables, which aren't in it.
            0xe0 if data.starts_with(b"AVI1\0") => keep(&mut out, code, b"AVI1\0\0\0\0\0\0\0\0\0"),
            // The last one before the picture counts, as for the decoder.
            0xe1 if data.starts_with(EXIF) && !scans => turn = turn_of(&data[EXIF.len()..]),
            0xe2 if data.starts_with(b"ICC_PROFILE\0") => keep(&mut out, code, data),
            0xee if data.starts_with(b"Adobe") && data.len() >= 12 => keep(&mut out, code, &data[..12]),
            _ => {}
        }
    }
    if let Some(notes) = notes(turn) {
        let mut own = Vec::new();
        keep(&mut own, 0xe1, &[EXIF, &notes].concat());
        out.splice(front..front, own);
    }
    scans.then_some(out)
}

/// The next segment of a JPEG from `at` on: its code, what is in it, and where it ends. What lies before its mark, which
/// decoders skip, isn't part of any. `None` at the end, or where it breaks off.
fn segment(f: &[u8], mut at: usize) -> Option<(u8, &[u8], usize)> {
    loop {
        at += f.get(at..)?.iter().position(|b| *b == 0xff)?;
        at += f[at..].iter().position(|b| *b != 0xff)?;
        let code = f[at];
        at += 1;
        match code {
            // No mark, and marks that nothing belongs to.
            0x00 | 0x01 | 0xd0..=0xd7 => continue,
            0xd9 => return Some((code, &[], at)),
            // A picture that starts inside this one.
            0xd8 => return None,
            _ => {}
        }
        let end = at + usize::from(u16::from_be_bytes(bytes(f, at)?));
        return Some((code, f.get(at + 2..end)?, end));
    }
}

/// Where the scan's data from `at` on ends: at the next mark that isn't one of its own.
fn scan_end(f: &[u8], mut at: usize) -> usize {
    while let Some(k) = f[at..].iter().position(|b| *b == 0xff) {
        at += k;
        match f.get(at + 1) {
            Some(0x00 | 0xd0..=0xd7) => at += 2,
            Some(0xff) => at += 1,
            Some(_) => return at,
            None => break,
        }
    }
    f.len()
}

pub(super) const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// A PNG's chunks, up to its end: the picture, its colours and an animation's frames. Texts, dates and all behind its end go.
pub(super) fn png(f: &[u8]) -> Option<Vec<u8>> {
    let mut out = PNG.to_vec();
    let (mut at, mut picture) = (PNG.len(), false);
    // One that breaks off in the middle of the picture ends there.
    while let Some((kind, data, next)) = chunk(f, at) {
        if at == PNG.len() && kind != *b"IHDR" {
            return None;
        }
        match &kind {
            b"IEND" => {
                put_chunk(&mut out, &kind, &[]);
                break;
            }
            b"eXIf" => {
                if let Some(notes) = notes(turn_of(data)) {
                    put_chunk(&mut out, &kind, &notes);
                }
            }
            b"IHDR" | b"PLTE" | b"IDAT" | b"tRNS" | b"cHRM" | b"gAMA" | b"iCCP" | b"sBIT" | b"sRGB" | b"cICP"
            | b"mDCV" | b"mDCv" | b"cLLI" | b"cLLi" | b"bKGD" | b"hIST" | b"pHYs" | b"acTL" | b"fcTL" | b"fdAT" => {
                picture |= kind == *b"IDAT";
                // With its own check code, right or wrong.
                out.extend_from_slice(&f[at..next]);
            }
            _ => {}
        }
        at = next;
    }
    picture.then_some(out)
}

/// The chunk of a PNG at `at`: its kind, what is in it, and where it ends with its check code.
fn chunk(f: &[u8], at: usize) -> Option<([u8; 4], &[u8], usize)> {
    let end = (at + 8).checked_add(u32::from_be_bytes(bytes(f, at)?) as usize)?;
    let data = f.get(at + 8..end)?;
    bytes::<4>(f, end)?;
    Some((bytes(f, at + 4)?, data, end + 4))
}

fn put_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let from = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let check = !out[from..]
        .iter()
        .fold(!0u32, |c, b| (0..8).fold(c ^ u32::from(*b), |c, _| (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg())));
    out.extend_from_slice(&check.to_be_bytes());
}

/// A WebP's chunks: the picture, how clear it is, its colour profile, an animation's frames.
pub(super) fn webp(f: &[u8]) -> Option<Vec<u8>> {
    // What the header of an extended one says it has.
    const HAS_EXIF: u8 = 8;
    const HAS_XMP: u8 = 4;
    let end = f.len().min(u32::from_le_bytes(bytes(f, 4)?) as usize + 8);
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    let (first, data, mut at) = part(f, 12)?;
    let mut picture = false;
    match &first {
        // A plain one is one chunk.
        b"VP8 " | b"VP8L" => {
            put_part(&mut out, &first, data);
            picture = true;
        }
        b"VP8X" => {
            let mut head: [u8; 10] = bytes(data, 0)?;
            head[0] &= !(HAS_EXIF | HAS_XMP);
            put_part(&mut out, &first, &head);
            let mut noted = false;
            while at + 8 <= end {
                let (kind, data, next) = part(f, at)?;
                at = next;
                match &kind {
                    b"VP8 " | b"VP8L" | b"ALPH" | b"ICCP" | b"ANIM" => put_part(&mut out, &kind, data),
                    b"ANMF" => {
                        // Where the frame lies and how long it shows, then chunks again.
                        let mut frame = data.get(..16)?.to_vec();
                        let mut at = 16;
                        while at + 8 <= data.len() {
                            let (kind, inner, next) = part(data, at)?;
                            at = next;
                            if matches!(&kind, b"VP8 " | b"VP8L" | b"ALPH") {
                                put_part(&mut frame, &kind, inner);
                            }
                        }
                        put_part(&mut out, &kind, &frame);
                    }
                    // Of two, the first counts. Some programs begin it as a JPEG's.
                    b"EXIF" if !noted => {
                        noted = true;
                        if let Some(notes) = notes(turn_of(data.strip_prefix(EXIF).unwrap_or(data))) {
                            put_part(&mut out, &kind, &notes);
                            // The header's first byte, behind the file's own header and the chunk's.
                            out[20] |= HAS_EXIF;
                        }
                    }
                    _ => {}
                }
                picture |= matches!(&kind, b"VP8 " | b"VP8L" | b"ANMF");
            }
        }
        _ => return None,
    }
    let len = out.len() as u32 - 8;
    out[4..8].copy_from_slice(&len.to_le_bytes());
    picture.then_some(out)
}

/// The chunk of a WebP at `at`: its kind, what is in it, and where the next one is. The last may lack its filling byte.
fn part(f: &[u8], at: usize) -> Option<([u8; 4], &[u8], usize)> {
    let len = u32::from_le_bytes(bytes(f, at + 4)?) as usize;
    let end = (at + 8).checked_add(len)?;
    Some((bytes(f, at)?, f.get(at + 8..end)?, end + len % 2))
}

fn put_part(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(kind);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out.extend(std::iter::repeat_n(0, data.len() % 2));
}

/// A GIF's frames with their times and how often they repeat. Comments and other programs' notes go.
pub(super) fn gif(f: &[u8]) -> Option<Vec<u8>> {
    // How long a table of colours is, by the byte that says so.
    fn table(flags: u8) -> usize {
        if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 }
    }
    // Where a list of pieces, each with its length before it, ends.
    fn pieces(f: &[u8], mut at: usize) -> Option<usize> {
        loop {
            let n = usize::from(*f.get(at)?);
            at += 1 + n;
            if n == 0 {
                return Some(at);
            }
        }
    }
    let mut at = 13 + table(*f.get(10)?);
    let mut out = f.get(..at)?.to_vec();
    let mut picture = false;
    loop {
        let (end, keep) = match f.get(at) {
            Some(0x2c) => {
                let end = f.get(at + 9).and_then(|flags| pieces(f, at + 11 + table(*flags)));
                picture |= end.is_some();
                (end, true)
            }
            Some(0x21) => {
                let app = |name: &[u8]| f.get(at + 3..at + 14) == Some(name);
                let known = app(b"NETSCAPE2.0") || app(b"ANIMEXTS1.0") || app(b"ICCRGBG1012");
                let code = f.get(at + 1);
                (pieces(f, at + 2), code == Some(&0xf9) || code == Some(&0xff) && known)
            }
            // Its end, or nothing a GIF has.
            _ => break,
        };
        // One that breaks off after a frame ends there.
        let Some(end) = end else { break };
        if keep {
            out.extend_from_slice(&f[at..end]);
        }
        at = end;
    }
    out.push(0x3b);
    picture.then_some(out)
}
