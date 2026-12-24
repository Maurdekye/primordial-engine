//! Files (blobs.md 2a): a file in the world is a *manifest*, a blob naming its *chunks*, each an ordinary blob of
//! [`CHUNK`] bytes, the last one shorter. So a large file arrives in pieces, from several members at once, and goes on
//! where it stopped when a link drops. A small file's manifest is short enough to travel inside its entry.
//!
//! Which references are manifests is decided by the component field that holds them ([`holds_file`]), never by the
//! bytes, so a chunk is never read as a manifest and nothing nests.

use std::io::{self, Read, Write};

use pe_sim::ComponentId;

use crate::components::{BlobRef, file_kind, ids};
use crate::world::BlobStore;

/// The length of every chunk but the last.
pub const CHUNK: u64 = 1 << 20;
/// The largest file, for now: its bytes stay in memory and in every save until the store is on disk.
pub const MAX_FILE: u64 = 16 << 20;
/// What a manifest starts with.
const MAGIC: [u8; 4] = *b"PEF1";
const HEADER: usize = 4 + 8;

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

/// A file's manifest: its length and its chunks, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    len: u64,
    chunks: Vec<[u8; 32]>,
}

impl Manifest {
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The one encoding: [`MAGIC`], the length (u64 little-endian), then each chunk's hash. The chunks' lengths follow
    /// from the file's.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(HEADER + 32 * self.chunks.len());
        b.extend_from_slice(&MAGIC);
        b.extend_from_slice(&self.len.to_le_bytes());
        self.chunks.iter().for_each(|h| b.extend_from_slice(h));
        b
    }

    /// `None` unless `b` is exactly one manifest, of a file of at most `max` bytes, with as many chunks as its length
    /// takes.
    pub fn decode(b: &[u8], max: u64) -> Option<Manifest> {
        let (head, hashes) = b.split_at_checked(HEADER)?;
        let len = u64::from_le_bytes(head[4..].try_into().ok()?);
        let (chunks, rest) = hashes.as_chunks::<32>();
        let right = head[..4] == MAGIC && rest.is_empty() && len <= max && chunks.len() as u64 == len.div_ceil(CHUNK);
        right.then(|| Manifest { len, chunks: chunks.to_vec() })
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
    Io(io::Error),
}

/// Reads `file` to its end into `store`, chunk by chunk, and returns its manifest's reference and its length. Nothing
/// past [`MAX_FILE`] is read. It hashes as it reads, so the caller runs it off the simulation and render threads.
pub fn take_in(file: &mut dyn Read, store: &BlobStore) -> Result<(BlobRef, u64), FileError> {
    let (mut len, mut parts) = (0u64, Vec::new());
    loop {
        let mut chunk = Vec::new();
        Read::take(&mut *file, CHUNK).read_to_end(&mut chunk).map_err(FileError::Io)?;
        if chunk.is_empty() {
            break;
        }
        len += chunk.len() as u64;
        if len > MAX_FILE {
            return Err(FileError::TooLarge(MAX_FILE));
        }
        let end = (chunk.len() as u64) < CHUNK;
        parts.push(chunk);
        if end {
            break;
        }
    }
    // Stored only once the whole file is in, so a refused one leaves nothing behind.
    let chunks = parts.iter().map(|c| store.put(c).hash).collect();
    Ok((store.put(&Manifest { len, chunks }.encode()), len))
}
