//! Files (blobs.md 2a): a file in the world is a *manifest*, a blob naming its *chunks*, each an ordinary blob of
//! [`CHUNK`] bytes, the last one shorter. So a large file arrives in pieces, from several members at once, and goes on
//! where it stopped when a link drops. A small file's manifest is short enough to travel inside its entry.
//!
//! Which references are manifests is decided by the component field that holds them ([`holds_file`]), never by the
//! bytes, so a chunk is never read as a manifest and nothing nests.

use std::io::{self, Read, Write};

use pe_sim::ComponentId;

use crate::components::{BlobRef, file_kind, ids};
use crate::private::{self, Told};
use crate::world::BlobStore;

/// The length of every chunk but the last.
pub const CHUNK: u64 = 1 << 20;
/// The largest file, for now: its bytes stay in memory and in every save until the store is on disk.
pub const MAX_FILE: u64 = 16 << 20;
/// What a manifest starts with, and one with a [`Preview`].
const MAGIC: [u8; 4] = *b"PEF1";
const WITH_PREVIEW: [u8; 4] = *b"PEF2";
/// The longest side of a picture's preview, pixels, and the most bytes it may have.
pub const PREVIEW_SIDE: u32 = 64;
pub const PREVIEW_BYTES: usize = 16 << 10;

/// Whether field `f`'s blobs are files' manifests: what it takes says so (3.6a).
pub fn takes_files(f: &pe_sim::FieldDesc) -> bool {
    use pe_sim::LinkType::{File, Sound, Texture2D};
    matches!(f.link, Some(File | Sound | Texture2D))
}

/// The components whose blobs are files' manifests: every blob field of theirs holds manifests only (`File.content`,
/// `Sound.asset`, `Standard`'s maps, each of `Playlist.clips`), and no other component's ever does.
pub fn holds_file(c: ComponentId) -> bool {
    [ids::FILE, ids::SOUND, ids::STANDARD, ids::PLAYLIST].contains(&c)
}

/// What a picture's manifest says of it, so that something of it shows before its file is here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    /// The picture's width and height as it is meant to be seen, pixels. A claim, like the preview: the file decides.
    pub size: [u32; 2],
    /// A PNG of at most [`PREVIEW_SIDE`] a side. Whoever reads it doesn't trust that it is one.
    pub png: Vec<u8>,
}

/// A file's manifest: its length and its chunks, in order, and of a picture perhaps a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    len: u64,
    chunks: Vec<[u8; 32]>,
    preview: Option<Preview>,
}

impl Manifest {
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    /// The same file with this preview, or `None` if it breaks a limit of [`Preview`]'s.
    pub fn with_preview(self, preview: Preview) -> Option<Manifest> {
        let right = !preview.size.contains(&0) && (1..=PREVIEW_BYTES).contains(&preview.png.len());
        right.then_some(Manifest { preview: Some(preview), ..self })
    }

    /// The one encoding: [`MAGIC`], the length (u64 little-endian), then each chunk's hash. The chunks' lengths follow
    /// from the file's. With a preview it is [`WITH_PREVIEW`], the length, the picture's width, its height and the
    /// preview's length (u32 each), the preview, then the hashes.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(24 + 32 * self.chunks.len() + self.preview.as_ref().map_or(0, |p| p.png.len()));
        b.extend_from_slice(if self.preview.is_some() { &WITH_PREVIEW } else { &MAGIC });
        b.extend_from_slice(&self.len.to_le_bytes());
        if let Some(Preview { size: [w, h], png }) = &self.preview {
            [*w, *h, png.len() as u32].iter().for_each(|n| b.extend_from_slice(&n.to_le_bytes()));
            b.extend_from_slice(png);
        }
        self.chunks.iter().for_each(|h| b.extend_from_slice(h));
        b
    }

    /// `None` unless `b` is exactly one manifest, of a file of at most `max` bytes, with as many chunks as its length
    /// takes.
    pub fn decode(b: &[u8], max: u64) -> Option<Manifest> {
        let (magic, b) = b.split_first_chunk::<4>()?;
        let (len, mut hashes) = b.split_first_chunk::<8>()?;
        let len = u64::from_le_bytes(*len);
        let mut preview = None;
        if *magic == WITH_PREVIEW {
            let (numbers, rest) = hashes.split_first_chunk::<12>()?;
            let n = |k: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| numbers[4 * k + i]));
            let (png, rest) = rest.split_at_checked(n(2) as usize)?;
            (hashes, preview) = (rest, Some(Preview { size: [n(0), n(1)], png: png.to_vec() }));
        } else if *magic != MAGIC {
            return None;
        }
        let (chunks, rest) = hashes.as_chunks::<32>();
        let right = rest.is_empty() && len <= max && chunks.len() as u64 == len.div_ceil(CHUNK);
        let m = right.then(|| Manifest { len, chunks: chunks.to_vec(), preview: None })?;
        match preview {
            Some(p) => m.with_preview(p),
            None => Some(m),
        }
    }

    /// The chunks' references, in the file's order. Two equal chunks have the same one.
    pub fn chunks(&self) -> impl Iterator<Item = BlobRef> + '_ {
        let last = self.chunks.len().saturating_sub(1) as u64;
        self.chunks.iter().enumerate().map(move |(i, &hash)| {
            let i = i as u64;
            BlobRef { hash, len: if i == last { self.len - i * CHUNK } else { CHUNK } }
        })
    }

    /// The manifest `r` names, if this machine holds it and it is one.
    pub fn of(store: &BlobStore, r: &BlobRef) -> Option<Manifest> {
        Manifest::decode(&store.get(r)?, MAX_FILE)
    }

    /// How many of the file's bytes this machine holds.
    pub fn held(&self, store: &BlobStore) -> u64 {
        self.chunks().filter(|c| store.get(c).is_some()).map(|c| c.len).sum()
    }

    /// Writes the whole file into `out`, chunk by chunk. An error if a chunk isn't here ([`Manifest::held`] says so
    /// first).
    pub fn write_to(&self, store: &BlobStore, out: &mut dyn Write) -> io::Result<()> {
        for c in self.chunks() {
            let bytes =
                store.get(&c).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "a part isn't here yet"))?;
            out.write_all(&bytes)?;
        }
        Ok(())
    }
}

/// What a file is ([`file_kind`]), by its first bytes (at least 12, if it has them).
pub fn kind_of(head: &[u8]) -> u32 {
    let is = |at: usize, magic: &[u8]| head.get(at..at + magic.len()) == Some(magic);
    if is(0, b"\x89PNG\r\n\x1a\n") || is(0, b"\xff\xd8\xff") || is(0, b"GIF8") || is(0, b"RIFF") && is(8, b"WEBP") {
        return file_kind::PICTURE;
    }
    // MP4 and its kin: a song when its brand says so.
    if is(4, b"ftyp") {
        return if is(8, b"M4A") || is(8, b"M4B") { file_kind::SOUND } else { file_kind::VIDEO };
    }
    if is(0, b"\x1a\x45\xdf\xa3") || is(0, b"RIFF") && is(8, b"AVI ") || is(0, b"FLV") {
        return file_kind::VIDEO;
    }
    let mp3 = is(0, b"ID3") || matches!(head, [0xff, b, ..] if b & 0xe6 == 0xe2);
    if mp3 || is(0, b"OggS") || is(0, b"fLaC") || is(0, b"RIFF") && is(8, b"WAVE") {
        return file_kind::SOUND;
    }
    file_kind::OTHER
}

#[derive(Debug)]
pub enum FileError {
    /// Longer than the limit, given.
    TooLarge(u64),
    /// A picture whose parts can't be told apart, so what it says about whoever took it can't be taken out.
    Unclear,
    Io(io::Error),
}

/// Reads `file` to its end into `store`, chunk by chunk, without what it says about whoever took or made it ([`private`]), and
/// returns its manifest's reference and its length. Nothing past [`MAX_FILE`] is read. It hashes, so the caller runs it off
/// the simulation and render threads.
pub fn take_in(file: &mut dyn Read, store: &BlobStore) -> Result<(BlobRef, u64), FileError> {
    take_in_told(file, store).map(|(r, len, _)| (r, len))
}

/// [`take_in`], and what came of what it said.
pub fn take_in_told(file: &mut dyn Read, store: &BlobStore) -> Result<(BlobRef, u64, Told), FileError> {
    let mut all = Vec::new();
    Read::take(file, MAX_FILE + 1).read_to_end(&mut all).map_err(FileError::Io)?;
    let short = |all: &[u8]| if all.len() as u64 > MAX_FILE { Err(FileError::TooLarge(MAX_FILE)) } else { Ok(()) };
    short(&all)?;
    let told = private::clean(&mut all);
    if told == Told::Refused {
        return Err(FileError::Unclear);
    }
    // A note that says only which way up a picture is can be a few bytes longer than a very short one.
    short(&all)?;
    let (r, len) = store_as_it_is(&all, store);
    Ok((r, len, told))
}

/// Stores `file` with all it says. For [`take_in`], and for tests of files as others may send them: whoever shares a
/// player's file with this gives away where it was made.
pub fn store_as_it_is(file: &[u8], store: &BlobStore) -> (BlobRef, u64) {
    let len = file.len() as u64;
    let chunks = file.chunks(CHUNK as usize).map(|c| store.put(c).hash).collect();
    (store.put(&Manifest { len, chunks, preview: None }.encode()), len)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manifest with a preview reads back as it was, names the same chunks as one without, and is refused when it is cut
    /// short, has a byte too many, or breaks a limit.
    #[test]
    fn a_manifest_with_a_preview_has_one_encoding() {
        let store = BlobStore::default();
        let file = vec![7; CHUNK as usize + 5];
        let (r, _) = take_in(&mut &file[..], &store).unwrap();
        let plain = Manifest::of(&store, &r).unwrap();
        let preview = Preview { size: [2000, 1000], png: vec![1, 2, 3] };
        let m = plain.clone().with_preview(preview.clone()).unwrap();
        let bytes = m.encode();
        assert_eq!(bytes.len(), 4 + 8 + 12 + 3 + 2 * 32);
        let back = Manifest::decode(&bytes, MAX_FILE).unwrap();
        assert_eq!((back.preview(), back.encode()), (Some(&preview), bytes.clone()));
        assert!(back.chunks().eq(plain.chunks()) && back.len() == plain.len());
        for cut in 0..bytes.len() {
            assert!(Manifest::decode(&bytes[..cut], MAX_FILE).is_none(), "cut to {cut} bytes");
        }
        assert!(Manifest::decode(&[&bytes[..], &[0]].concat(), MAX_FILE).is_none());
        assert!(Manifest::decode(&bytes, plain.len() - 1).is_none(), "over the file's limit");
        let with = |size, n| plain.clone().with_preview(Preview { size, png: vec![0; n] });
        assert!(with([1, 1], PREVIEW_BYTES).is_some());
        assert!(with([0, 1], 9).is_none() && with([1, 1], 0).is_none() && with([1, 1], PREVIEW_BYTES + 1).is_none());
        // The same said in the bytes: no width, no preview, one over the limit, and one longer than the rest.
        let said = |at: usize, n: u32| {
            let mut b = bytes.clone();
            b[at..at + 4].copy_from_slice(&n.to_le_bytes());
            Manifest::decode(&b, MAX_FILE)
        };
        assert!(said(12, 2001).is_some(), "the control");
        assert!([(12, 0), (20, 0), (20, 4), (20, u32::MAX)].iter().all(|(at, n)| said(*at, *n).is_none()));
    }
}
