//! What a file says about whoever took or made it, taken out before the file is stored, so that nobody it is shared with
//! can read it (blobs.md 2a). A phone writes into a photograph where it was taken, when, and
//! with which phone; everyone in the world gets the file, and may keep a copy.
//!
//! - **One place:** [`crate::file::take_in`], which every file goes through, calls [`clean`].
//! - **Pictures** (`picture`): written anew from the parts that are needed to show them, so a kind of note nobody thought of
//!   goes too. The parts that hold the picture are copied and never decoded, so it is the same picture. Which way up it is
//!   and its colour profile stay.
//! - **HEIC and AVIF** (`still`), and **films, recordings and songs** (`film`, `matroska`, `song`): overwritten in place, since
//!   most of them say of their parts how many bytes from the start they are.
//! - **Not followed:** a picture whose parts can't be told apart isn't taken in at all ([`Told::Refused`]). Another file stays
//!   as it is, and its player is told ([`Told::MayTell`]).
//! - **Not looked into yet** ([`Told::Unlooked`]): other sounds, AVI and WMV, documents, 3D files, archives.
//!
//! It reads the player's own file on the player's own PC, in one go through its bytes, and never panics on a broken one.

mod film;
mod matroska;
mod picture;
mod song;
mod still;

/// What came of cleaning a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// It said nothing.
    Nothing,
    /// What it said is taken out.
    Cut,
    /// Files of its kind often say something, and this one couldn't be followed, or not to its end.
    MayTell,
    /// Nobody looks into files of its kind yet: it is as it was.
    Unlooked,
    /// A picture that couldn't be followed: it isn't to be stored.
    Refused,
}

/// How other pictures begin that carry a photograph's notes, which nobody takes out: TIFF and most cameras' raw files (their
/// notes and their pictures are in one list), Olympus', Panasonic's, Fujifilm's and Canon's older ones, Photoshop's, JPEG XL
/// (alone and in boxes) and JPEG 2000.
const PICTURES: [&[u8]; 13] = [
    b"II*\0",
    b"MM\0*",
    b"IIRO",
    b"IIRS",
    b"MMOR",
    b"IIU\0",
    b"FUJIFILM",
    b"II\x1a\0",
    b"8BPS",
    b"\xff\x0a",
    b"\0\0\0\x0cJXL ",
    b"\0\0\0\x0cjP  ",
    b"\xff\x4f\xff\x51",
];

/// Takes out of `file` what it says about whoever took or made it, as far as it can be followed.
pub fn clean(file: &mut Vec<u8>) -> Told {
    let is = |at: usize, magic: &[u8]| file.get(at..at + magic.len()) == Some(magic);
    let anew = if is(0, b"\xff\xd8\xff") {
        picture::jpeg(file)
    } else if is(0, picture::PNG) {
        picture::png(file)
    } else if is(0, b"RIFF") && is(8, b"WEBP") {
        picture::webp(file)
    } else if is(0, b"GIF8") {
        picture::gif(file)
    } else if is(4, b"ftyp") && still::is_one(file) {
        return still::clean(file);
    } else if is(4, b"ftypcrx ") {
        // Canon's raw files are such files too, with notes of their own.
        return Told::MayTell;
    } else if film::takes(file) {
        return film::clean(file);
    } else if matroska::takes(file) {
        return matroska::clean(file);
    } else if song::takes(file) {
        return song::clean(file);
    } else if PICTURES.iter().any(|p| is(0, p)) {
        return Told::MayTell;
    } else {
        return Told::Unlooked;
    };
    match anew {
        None => Told::Refused,
        Some(anew) if anew == *file => Told::Nothing,
        Some(anew) => {
            *file = anew;
            Told::Cut
        }
    }
}

/// A cover that is in a film or a song, as a picture brought in by itself comes out, and as long as it was: zeros behind its end
/// are nothing to any reader. `None` for one that can't be kept so: it isn't followed, or would be longer.
fn cover(was: &[u8]) -> Option<Vec<u8>> {
    let mut now = if was.starts_with(picture::PNG) { picture::png(was)? } else { picture::jpeg(was)? };
    (now.len() <= was.len()).then(|| {
        now.resize(was.len(), 0);
        now
    })
}

/// `N` bytes of `b` from `at` on.
fn bytes<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
    b.get(at..at.checked_add(N)?)?.try_into().ok()
}
