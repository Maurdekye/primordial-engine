//! Files brought into the world (@ticket:primordial-engine/in-world-file-sharing-with-files-shown-as-icons-i): any file
//! becomes an object of its own, opened by itself (the user's ruling, 2026-12-21): a sound is a player that plays, a
//! picture hangs on a board of its shape, and any other file is a card to pick up and take a copy of.
//!
//! - **Its bytes go into this machine's store** in chunks ([`pe_world::file`]), and the object names them; the other
//!   members fetch them (blobs.md 2a). The file itself is never opened or run by anything but the decoders.
//! - **What it says about whoever took or made it** (where, when, with what) is taken out first ([`pe_world::private`]). A
//!   file that may still say it is shared only when the player chooses it a second time, having read so.
//! - **What it is** is read from its first bytes, never from its name: a name is whatever its sender typed.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use pe_render::pose::WorldPose;
use pe_sim::Transform;
use pe_world::components::{
    BuiltinMesh, Collider, File, Material, Playback, Renderer, RigidBody, Sound, Standard, blend, file_kind,
    shape_kind, sound_flags, sound_gen, sound_kind,
};
use pe_world::content::{Builder, Content};
use pe_world::edit::Row;
use pe_world::file::{CHUNK, FileError, MAX_FILE, Manifest, take_in_told};
use pe_world::private::Told;
use pe_world::{BlobRef, BlobStore};

use crate::clip::{Blobs, Clip};
use crate::files::{Here, ImportSink, Picked};
use crate::mydomain::TakeOutPose;

/// A file's card, half its size in metres: about a hand high.
pub const CARD_HALF: [f32; 3] = [0.075, 0.1, 0.006];
/// A picture's longer side when it is brought in, metres, and the board's edge around it and half its thickness.
pub const PICTURE_SIDE: f32 = 0.6;
const PICTURE_EDGE: f32 = 0.012;
const PICTURE_HALF_DEPTH: f32 = 0.008;
/// A picture is at least this fraction as wide as it is long, however thin its file is.
const PICTURE_THINNEST: f32 = 0.02;
/// How far a picture stands off its board, metres, so the two never flicker through each other, and its roughness: as a
/// picture saved before pictures were materials becomes one (pe-world's convert.rs).
const PICTURE_OFF: f32 = 0.0005;
const PICTURE_ROUGHNESS: f32 = 0.9;
/// The foot a card or a board stands on, half its size but for its width: deep enough that a nudge doesn't tip it.
const FOOT_HALF: [f32; 2] = [0.008, 0.07];
/// How near a sound is at full level, metres.
pub const SOUND_RADIUS: f32 = 2.0;
/// The longest name a file brought in gets, bytes: "Take out " and a name fit a change's label (pe-api's 200).
pub const MAX_NAME: usize = 180;

/// What a file is to this build, by its first bytes ([`pe_world::file::kind_of`]): an AAC song only if it decodes AAC.
pub fn kind_of(head: &[u8]) -> u32 {
    let aac = matches!(head.get(4..11), Some(b"ftypM4A" | b"ftypM4B"));
    if aac && !cfg!(feature = "aac") { file_kind::OTHER } else { pe_world::file::kind_of(head) }
}

/// `name` as an object's: no path separator, no control or text-direction character that could disguise it, and at most
/// [`MAX_NAME`] bytes, its extension kept.
pub fn object_name(name: &str) -> String {
    let hidden = |c: char| {
        c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let clean: String =
        name.chars().filter(|&c| !hidden(c)).map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    let clean = clean.trim();
    let (stem, ext) = match clean.rfind('.') {
        Some(i) if i > 0 && clean.len() - i <= 17 => clean.split_at(i),
        _ => (clean, ""),
    };
    match format!("{}{ext}", cut(stem, MAX_NAME - ext.len())) {
        n if n.is_empty() => "file".into(),
        n => n,
    }
}

/// The start of `text`, at most `most` bytes of it.
pub fn cut(text: &str, most: usize) -> &str {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Takes `file` into `store` and makes the object it opens as, at the content's origin, and what came of what the file says
/// about whoever made it. An error is in player words. It hashes, and decodes a sound's head, so it runs off the simulation
/// and render threads.
///
/// Its front looks along +Z turned by `turn` about the vertical, radians.
pub fn bring_in(
    name: &str,
    len: u64,
    file: &mut dyn Read,
    store: &BlobStore,
    turn: f64,
) -> Result<(Content, Told), String> {
    let too_large = || format!("it's larger than {} MB, the most a file may be for now", MAX_FILE >> 20);
    if len > MAX_FILE {
        return Err(too_large());
    }
    let (mut content, len, told) = take_in_told(file, store).map_err(|e| match e {
        FileError::TooLarge(_) => too_large(),
        FileError::Unclear => {
            "it's a damaged picture, so what it may say about where and when it was made can't be taken \
                               out. It isn't shared"
                .into()
        }
        FileError::Io(e) => format!("it can't be read ({e})"),
    })?;
    let mut manifest = store.get(&content).ok_or("it can't be read back")?;
    let first = Manifest::decode(&manifest, MAX_FILE).and_then(|m| m.chunks().next()).and_then(|c| store.get(&c));
    let kind = kind_of(first.as_deref().unwrap_or_default());
    // A sound that doesn't decode, or has no length, is kept as a file like any other.
    let length = (kind == file_kind::SOUND).then(|| sound_length(&content, store)).flatten();
    // The same for a picture.
    let picture = (kind == file_kind::PICTURE).then(|| picture_size(&content, store)).flatten();
    if picture.is_some()
        && let Some(with) = with_preview(&content, store)
    {
        content = store.put(&with);
        manifest = store.get(&content).ok_or("it can't be read back")?;
    }
    let opens = match kind {
        file_kind::SOUND => length.is_some(),
        file_kind::PICTURE => picture.is_some(),
        _ => true,
    };
    let kind = if opens { kind } else { file_kind::OTHER };
    let half = picture.map_or(CARD_HALF, |[w, h]| [w / 2.0 + PICTURE_EDGE, h / 2.0 + PICTURE_EDGE, PICTURE_HALF_DEPTH]);

    let mut b = Builder::default();
    // The chunks stay in the store: only the manifest is the content's to carry.
    b.blob(&manifest);
    let at = Transform::local([0.0; 3]);
    let look = Standard { color: card_colour(kind), roughness: 0.6, ..Standard::default() };
    // A box, solid and drawn.
    let solid = |size: [f32; 3]| {
        [
            Row::of(&Collider { kind: shape_kind::BOX, size, ..Collider::default() }),
            Row::of(&Renderer { mesh: BuiltinMesh::Box.blob(), size, ..Renderer::default() }),
            Row::of(&Material::default()),
            Row::of(&look),
        ]
    };
    let mut rows = vec![
        Row::of(&Transform { rot: [0.0, (turn / 2.0).sin() as f32, 0.0, (turn / 2.0).cos() as f32], ..at }),
        Row::of(&RigidBody::DYNAMIC_DEFAULT),
        // The picture itself shows what the file is, so its board has no card.
        Row::of(&File { content, len, kind, card: u8::from(picture.is_none()), _pad: [0; 3] }),
    ];
    rows.extend(solid(half));
    if let Some(duration) = length {
        rows.push(Row::of(&Sound {
            kind: sound_kind::CLIP,
            generator: sound_gen::NONE,
            flags: sound_flags::ENABLED | sound_flags::SPATIAL,
            gain: 1.0,
            radius: SOUND_RADIUS,
            asset: content,
            ..Sound::default()
        }));
        rows.push(Row::of(&Playback { duration, playing: 1, ..Playback::default() }));
    }
    let top = b.top(&rows, &object_name(name));
    let under = Transform::local([0.0, f64::from(-half[1] - FOOT_HALF[0]), 0.0]);
    let mut foot = vec![Row::of(&under)];
    foot.extend(solid([half[0], FOOT_HALF[0], FOOT_HALF[1]]));
    b.child(top, &foot, "Stand");
    if let Some([w, h]) = picture {
        let mesh = BuiltinMesh::Flat.blob();
        let shown = [
            Row::of(&Transform::local([0.0, 0.0, f64::from(half[2] + PICTURE_OFF)])),
            Row::of(&Renderer { mesh, size: [w / 2.0, h / 2.0, 0.0], shadows: 0, ..Renderer::default() }),
            Row::of(&Material { blend: blend::CUTOUT, ..Material::default() }),
            Row::of(&Standard { color_map: content, roughness: PICTURE_ROUGHNESS, ..Standard::default() }),
        ];
        b.child(top, &shown, "Picture");
    }
    Ok((b.finish(), told))
}

/// What a player reads of a file that may still say where it was made, by its name.
fn may_tell(name: &str) -> &'static str {
    match ending(name).as_str() {
        "mp4" | "m4v" | "mov" | "3gp" | "3g2" | "mkv" | "webm" => {
            "This video may still contain where and when it was made."
        }
        "m4a" | "m4b" | "mka" | "mp3" => "This recording may still contain where and when it was made.",
        _ => "This photo may still contain where and when it was made.",
    }
}

/// What a player reads of a file of a kind that nobody looks into yet.
const AS_IT_IS: &str = "This file is shared as it is. It may say who made it, when and where.";

fn ending(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// The file browser's last sink (crate::files): it takes any file no one before it does.
#[derive(Default)]
pub struct Bring {
    /// The files whose player has read [`may_tell`] or [`AS_IT_IS`], by name and length: chosen again, one is shared.
    warned: BTreeSet<(String, u64)>,
    /// The endings of files that were shared after [`AS_IT_IS`]: it is said once for each, so eight songs aren't chosen twice.
    as_they_are: BTreeSet<String>,
}

impl Bring {
    /// Whether a file of which this came may be shared now, or why not yet.
    fn may_go(&mut self, name: &str, len: u64, told: Told) -> Result<(), String> {
        let says = match told {
            Told::MayTell => Some(may_tell(name)),
            Told::Unlooked if !self.as_they_are.contains(&ending(name)) => Some(AS_IT_IS),
            _ => None,
        };
        let this = (name.to_string(), len);
        // Asked each time: what was read before is for one time only.
        let read = self.warned.remove(&this);
        if let Some(says) = says.filter(|_| !read) {
            self.warned.insert(this);
            return Err(format!("{says} Choose it again to share it with everyone here."));
        }
        if told == Told::Unlooked {
            self.as_they_are.insert(ending(name));
        }
        Ok(())
    }
}

/// How far apart files brought in together stand around the player, radians.
const APART: f64 = 0.35;

impl ImportSink for Bring {
    fn takes(&self, _: &str) -> bool {
        true
    }

    fn picked(&mut self, files: Vec<Picked>, here: &Here, from: TakeOutPose) -> Vec<Result<String, String>> {
        let store = here.domain().blobs();
        let mut placed = 0;
        files
            .into_iter()
            .map(|mut f| {
                let from = beside(from, placed);
                let (made, told) = bring_in(&f.name, f.len, &mut f.file, &store, facing(&from))?;
                self.may_go(&f.name, f.len, told)?;
                let line = here.insert(SHARING, &object_name(&f.name), &made, from)?;
                placed += 1;
                Ok(line)
            })
            .collect()
    }
}

/// What the browser says while a file comes in: that everyone gets it.
const SHARING: &str = "Sharing with everyone here:";

/// `from`, turned towards the place of the `n`th file brought in together: ahead, then to the right and left by turns.
fn beside(from: TakeOutPose, n: u32) -> TakeOutPose {
    let steps = f64::from(n.div_ceil(2)) * if n % 2 == 1 { -1.0 } else { 1.0 };
    let turn = glam::DQuat::from_rotation_y(steps * APART);
    TakeOutPose { head: WorldPose { rot: turn * from.head.rot, ..from.head }, ..from }
}

/// The turn about the vertical that makes an object's +Z look back at the player at `from`, radians.
fn facing(from: &TakeOutPose) -> f64 {
    let ahead = from.head.rot * glam::DVec3::NEG_Z;
    // Looking straight up or down has no such turn: any will do.
    if ahead.x.hypot(ahead.z) < 1e-6 { 0.0 } else { (-ahead.x).atan2(-ahead.z) }
}

/// The manifest of a picture's file with its preview, encoded, unless it needs none ([`crate::picture::preview`]).
fn with_preview(file: &BlobRef, store: &BlobStore) -> Option<Vec<u8>> {
    let preview = crate::picture::preview(&whole(file, store)?)?;
    Some(Manifest::of(store, file)?.with_preview(preview)?.encode())
}

fn whole(file: &BlobRef, store: &BlobStore) -> Option<Vec<u8>> {
    let m = Manifest::of(store, file)?;
    let mut bytes = Vec::with_capacity(m.len() as usize);
    m.write_to(store, &mut bytes).ok()?;
    Some(bytes)
}

/// A picture's width and height in the world, if its file is one this build shows.
fn picture_size(file: &BlobRef, store: &BlobStore) -> Option<[f32; 2]> {
    let bytes = whole(file, store)?;
    let [w, h] = crate::picture::size(&bytes).ok()?.map(|n| n as f32);
    let side = |n: f32| PICTURE_SIDE * (n / w.max(h)).max(PICTURE_THINNEST);
    Some([side(w), side(h)])
}

/// A sound file's length in microseconds, if it is one this build plays.
fn sound_length(file: &BlobRef, store: &BlobStore) -> Option<u64> {
    let s = store.clone();
    let blobs: Blobs = std::sync::Arc::new(move |h| s.get_by_hash(h));
    let us = Clip::open(&file.hash, &blobs).ok()?.length_us().ok()?;
    (1..=Playback::MAX_TIME).contains(&us).then_some(us)
}

/// A card's colour by what it holds, linear, until its face is drawn.
fn card_colour(kind: u32) -> [f32; 4] {
    match kind {
        file_kind::PICTURE => [0.30, 0.42, 0.55, 1.0],
        file_kind::SOUND => [0.50, 0.38, 0.22, 1.0],
        file_kind::VIDEO => [0.42, 0.26, 0.40, 1.0],
        _ => [0.62, 0.60, 0.55, 1.0],
    }
}

/// The file whose manifest is `file`, written out whole as `name`: a player's copy, and where it is. `save` makes a new
/// file of that name and has it filled. An error in player words, before anything is written when part of it isn't here
/// yet.
pub fn copy_out(
    file: &[u8; 32],
    name: &str,
    store: &BlobStore,
    save: impl FnOnce(&str, &mut dyn FnMut(&mut std::fs::File) -> std::io::Result<()>) -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    let m = store.get_by_hash(file).and_then(|m| Manifest::decode(&m, MAX_FILE)).ok_or("it hasn't arrived yet")?;
    let held = m.held(store);
    if held < m.len() {
        return Err(format!(
            "it's still being downloaded ({} of {} MB)",
            held.div_ceil(CHUNK),
            m.len().div_ceil(CHUNK)
        ));
    }
    let at = save(name, &mut |f| m.write_to(store, f))?;
    from_the_internet(&at);
    Ok(at)
}

/// Marks a copy as come from another PC, as a browser marks a download, so Windows asks before it runs a program or
/// trusts a document. A disk that keeps no such mark has none: the panel's own warning came first.
fn from_the_internet(at: &Path) {
    if cfg!(windows) {
        let mut mark = at.as_os_str().to_owned();
        mark.push(":Zone.Identifier");
        let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// Whether a file of this name can run something when it is opened on its own: its copy comes with a warning. By its
/// name, since that is what the system goes by: the one the copy gets ([`crate::files::safe_name`]), which can end
/// otherwise than the object's.
pub fn can_run(name: &str) -> bool {
    const RUNS: &[&str] = &[
        "appimage",
        "application",
        "bash",
        "bat",
        "cmd",
        "com",
        "command",
        "cpl",
        "deb",
        "desktop",
        "dll",
        "dmg",
        "exe",
        "gadget",
        "hta",
        "inf",
        "jar",
        "js",
        "jse",
        "lnk",
        "msc",
        "msi",
        "msix",
        "msp",
        "pif",
        "pkg",
        "ps1",
        "psm1",
        "py",
        "pyw",
        "reg",
        "rpm",
        "run",
        "scf",
        "scr",
        "sh",
        "so",
        "sys",
        "url",
        "vb",
        "vbe",
        "vbs",
        "ws",
        "wsf",
        "wsh",
        "zsh",
    ];
    let ext = name.trim_end_matches(['.', ' ']).rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    ext.is_some_and(|e| RUNS.binary_search(&e.as_str()).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::components::Name;

    fn row<T: pe_sim::Component>(c: &Content) -> Option<T> {
        row_on(c, 0)
    }

    fn row_on<T: pe_sim::Component>(c: &Content, item: usize) -> Option<T> {
        let bytes = c.items[item].rows.iter().find(|r| r.0 == T::ID)?.1.clone();
        // Laid out as pe-world's rows are: through a world's store, which checks it.
        let mut s = pe_sim::SimStore::new(std::sync::Arc::new(pe_world::components::engine_registry()), 1);
        let id = pe_seams::ObjectId::from_u128(1);
        s.create(id).ok()?;
        s.insert_raw(T::ID, id, &bytes).ok()?;
        s.get::<T>(id).copied()
    }

    fn wav(frames: u32) -> Vec<u8> {
        let mut b = b"RIFF".to_vec();
        b.extend_from_slice(&(36 + 2 * frames).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        b.extend_from_slice(&48_000u32.to_le_bytes());
        b.extend_from_slice(&96_000u32.to_le_bytes());
        b.extend_from_slice(b"\x02\0\x10\0data");
        b.extend_from_slice(&(2 * frames).to_le_bytes());
        b.extend((0..frames).flat_map(|i| ((i % 100) as i16 * 100).to_le_bytes()));
        b
    }

    #[test]
    fn a_file_is_what_its_first_bytes_say() {
        for (head, kind) in [
            (&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], file_kind::PICTURE),
            (b"\xff\xd8\xff\xe0\0\x10JFIF\0", file_kind::PICTURE),
            (b"RIFF\0\0\0\0WEBPVP8 ", file_kind::PICTURE),
            (b"RIFF\0\0\0\0WAVEfmt ", file_kind::SOUND),
            (b"RIFF\0\0\0\0AVI LIST", file_kind::VIDEO),
            (b"OggS\0\x02\0\0\0\0\0\0", file_kind::SOUND),
            (b"ID3\x04\0\0\0\0\0\0\0\0", file_kind::SOUND),
            (b"\xff\xfb\x90\x64\0\0\0\0\0\0\0\0", file_kind::SOUND),
            (b"\0\0\0\x20ftypM4A \0\0", if cfg!(feature = "aac") { file_kind::SOUND } else { file_kind::OTHER }),
            (b"\0\0\0\x20ftypisom\0\0", file_kind::VIDEO),
            (b"\x1a\x45\xdf\xa3\x01\0\0\0", file_kind::VIDEO),
            (b"MZ\x90\0\x03\0\0\0\x04\0\0\0", file_kind::OTHER),
            (b"hello, world", file_kind::OTHER),
            (b"RI", file_kind::OTHER),
            (b"", file_kind::OTHER),
        ] {
            assert_eq!(kind_of(head), kind, "{head:?}");
        }
    }

    #[test]
    fn a_name_can_t_hide_what_it_is() {
        assert_eq!(object_name("cat.png"), "cat.png");
        assert_eq!(object_name("a/b\\c.png"), "a_b_c.png");
        assert_eq!(object_name("photo\u{202e}gnp.exe"), "photognp.exe", "a reversed ending is shown as it is");
        assert_eq!(object_name(" \n"), "file");
        let long = object_name(&format!("{}.flac", "é".repeat(300)));
        assert!(long.len() <= MAX_NAME && long.ends_with("é.flac"), "{long}");
    }

    /// A song opens as a player already playing; its chunks are in the store and not in the content.
    #[test]
    fn a_sound_opens_as_a_player() {
        let store = BlobStore::default();
        let song = wav(48_000 * 20);
        let c = bring_in("song.wav", song.len() as u64, &mut &song[..], &store, 0.0).expect("brought in").0;
        let f: File = row(&c).expect("a file");
        assert_eq!((f.kind, f.len, f.card), (file_kind::SOUND, song.len() as u64, 1));
        let s: Sound = row(&c).expect("a sound");
        assert_eq!((s.asset, s.invalid_field()), (f.content, None));
        let p: Playback = row(&c).expect("its playback");
        assert_eq!((p.duration, p.playing, p.period), (20_000_000, 1, 0));
        let n: Name = row(&c).expect("its name");
        assert_eq!(c.blobs[&n.text.hash], b"song.wav");
        assert_eq!(c.blobs.len(), 3, "its name, its stand's and its manifest");
        assert_eq!(Manifest::of(&store, &f.content).unwrap().held(&store), f.len);
        assert_eq!(c.items.len(), 2, "it and its stand");
    }

    /// A picture hangs on the front of a board of its own shape, and its material names the same file.
    #[test]
    fn a_picture_opens_on_its_board() {
        let store = BlobStore::default();
        let png = crate::picture::tests::png(300, 100);
        let c = bring_in("sea.png", png.len() as u64, &mut &png[..], &store, 0.0).expect("brought in").0;
        let f: File = row(&c).expect("a file");
        assert_eq!((f.kind, f.card), (file_kind::PICTURE, 0), "the picture shows it, not a card");
        assert_eq!(c.items.iter().map(|i| i.parent).collect::<Vec<_>>(), [None, Some(0), Some(0)]);
        let (r, m): (Renderer, Standard) = (row_on(&c, 2).expect("drawn"), row_on(&c, 2).expect("its material"));
        assert_eq!((m.color_map, m.invalid_field()), (f.content, None));
        assert_eq!(BuiltinMesh::named(&r.mesh), Some(BuiltinMesh::Flat));
        assert!((r.size[0] - 0.3).abs() < 1e-6 && (r.size[1] - 0.1).abs() < 1e-6, "{:?}", r.size);
        let s: Collider = row(&c).expect("its board");
        assert!(s.size[0] > r.size[0] && s.size[1] > r.size[1]);
        let t: Transform = row_on(&c, 2).expect("its place");
        assert!(t.pos[2] > f64::from(s.size[2]), "in front of the board");
        assert!(row_on::<Collider>(&c, 2).is_none(), "the board is what is held");
        assert_eq!(Manifest::of(&store, &f.content).unwrap().preview(), None, "a small file is here as soon");
        let large = crate::picture::tests::noise(300, 200);
        let c = bring_in("noise.png", large.len() as u64, &mut &large[..], &store, 0.0).expect("brought in").0;
        let (f, m): (File, Standard) = (row(&c).unwrap(), row_on(&c, 2).unwrap());
        let manifest = Manifest::of(&store, &f.content).unwrap();
        assert_eq!((manifest.preview().map(|p| p.size), m.color_map), (Some([300, 200]), f.content));
        assert_eq!(c.blobs[&f.content.hash], manifest.encode(), "carried with the object");
        // One whose head is wrong is a card.
        let mut broken = png.clone();
        broken[16] = 0xff;
        let c = bring_in("sea.png", png.len() as u64, &mut &broken[..], &store, 0.0).expect("brought in").0;
        assert_eq!(row::<File>(&c).map(|f| f.kind), Some(file_kind::OTHER));
        assert_eq!((c.items.len(), row::<File>(&c).map(|f| f.card)), (2, Some(1)), "a card, and nothing to show");
    }

    /// Anything else, and a sound that isn't one, is a card with its file on it; past the limit nothing is taken in.
    #[test]
    fn any_other_file_is_a_card() {
        let store = BlobStore::default();
        for (name, bytes) in [("notes.txt", &b"hello"[..]), ("broken.ogg", b"OggS but no more"), ("empty", b"")] {
            let c = bring_in(name, bytes.len() as u64, &mut &bytes[..], &store, 0.0).expect("brought in").0;
            let f: File = row(&c).expect("a file");
            assert_eq!((f.kind, f.len), (file_kind::OTHER, bytes.len() as u64), "{name}");
            assert!(row::<Sound>(&c).is_none() && row::<RigidBody>(&c).is_some_and(|b| b.grabbable == 1));
        }
        let e = bring_in("film.mkv", MAX_FILE + 1, &mut std::io::empty(), &store, 0.0).unwrap_err();
        assert!(e.contains("16 MB"), "{e}");
        // One that grew since its length was read.
        let e = bring_in("log", 5, &mut std::io::repeat(7), &store, 0.0).unwrap_err();
        assert!(e.contains("16 MB"), "{e}");
    }

    /// Files brought in together stand apart around the player, each with its front to them, standing on a foot.
    #[test]
    fn files_stand_around_the_player_and_face_them() {
        let head = WorldPose { pos: pe_seams::Pos::ORIGIN, rot: glam::DQuat::from_rotation_y(0.4) };
        let from = TakeOutPose { head, floor_y: None };
        for (n, turned) in [(0, 0.4), (1, 0.4 - APART), (2, 0.4 + APART), (3, 0.4 - 2.0 * APART)] {
            let to = beside(from, n);
            assert!((facing(&to) - turned).abs() < 1e-9, "{n}: {}", facing(&to));
            let front = glam::DQuat::from_rotation_y(facing(&to)) * glam::DVec3::Z;
            assert!(front.dot(to.head.rot * glam::DVec3::NEG_Z) < -0.999, "{n}");
        }
        let store = BlobStore::default();
        let c = bring_in("notes.txt", 5, &mut &b"hello"[..], &store, 0.4).expect("brought in").0;
        let t: Transform = row(&c).expect("its place");
        assert!((t.rot[1] - 0.2f32.sin()).abs() < 1e-6 && (t.rot[3] - 0.2f32.cos()).abs() < 1e-6);
        assert_eq!(c.items.len(), 2, "it and its stand");
    }

    #[test]
    fn a_copy_out_is_the_file_itself_and_waits_for_all_of_it() {
        let store = BlobStore::default();
        let song = wav(1_000_000);
        let c = bring_in("song.wav", song.len() as u64, &mut &song[..], &store, 0.0).unwrap().0;
        let f: File = row(&c).unwrap();
        let path = std::env::temp_dir().join(format!("pe-app-media-copy-{}", std::process::id()));
        let at = copy_out(&f.content.hash, "song.wav", &store, |name, fill| {
            assert_eq!(name, "song.wav");
            let mut out = std::fs::File::create(&path).map_err(|e| e.to_string())?;
            fill(&mut out).map_err(|e| e.to_string())?;
            Ok(path.clone())
        });
        assert_eq!(at.as_ref(), Ok(&path));
        assert!(std::fs::read(&path).unwrap() == song);
        if cfg!(windows) {
            let mark = std::fs::read_to_string(format!("{}:Zone.Identifier", path.display()));
            assert!(mark.is_ok_and(|m| m.contains("ZoneId=3")), "marked as a download");
        }
        let _ = std::fs::remove_file(&path);
        let here = BlobStore::default();
        let copy =
            |store: &BlobStore| copy_out(&f.content.hash, "song.wav", store, |_, _| panic!("made a file for nothing"));
        assert!(copy(&here).unwrap_err().contains("hasn't arrived"));
        here.put(&store.get(&f.content).unwrap());
        assert!(copy(&here).unwrap_err().contains("0 of 2 MB"));
    }

    #[test]
    fn programs_come_with_a_warning() {
        for n in ["setup.exe", "RUN.BAT", "x.ps1", "photo.png.scr", "evil.exe. ", "a.sh", "zip.vbs", "z.zsh"] {
            assert!(can_run(n), "{n}");
        }
        for n in ["song.ogg", "exe", "notes.txt", "photo.png", ""] {
            assert!(!can_run(n), "{n}");
        }
    }

    /// Everything that could reach another player: the change's own bytes, and the file's chunks in this machine's store.
    fn all_sent(c: &Content, store: &BlobStore) -> Vec<Vec<u8>> {
        let f: File = row(c).expect("a file");
        let chunks = Manifest::of(store, &f.content).expect("its manifest").chunks().collect::<Vec<_>>();
        let chunks = chunks.iter().map(|b| store.get(b).expect("here").to_vec());
        chunks.chain(c.blobs.values().map(|b| b.to_vec())).collect()
    }

    fn holds(bytes: &[u8], what: &[u8]) -> bool {
        bytes.windows(what.len()).any(|w| w == what)
    }

    /// A photograph that says where it was taken, brought in: nothing of it is in any byte another player could get, and it
    /// is the same picture, pixel for pixel and the same way up (pe-world's testdata/told/make.py made them).
    #[test]
    fn a_photograph_doesn_t_say_where_it_was_taken() {
        // The place's seconds, 617/50, as Pillow writes them.
        const SECONDS: [&[u8]; 2] = [&[0, 0, 2, 0x69, 0, 0, 0, 50], &[0x69, 2, 0, 0, 50, 0, 0, 0]];
        let files: [(&str, &[u8]); 6] = [
            ("photo.jpg", include_bytes!("../../pe-world/testdata/told/photo.jpg")),
            ("progressive.jpg", include_bytes!("../../pe-world/testdata/told/progressive.jpg")),
            ("photo.png", include_bytes!("../../pe-world/testdata/told/photo.png")),
            ("photo.webp", include_bytes!("../../pe-world/testdata/told/photo.webp")),
            ("moving.webp", include_bytes!("../../pe-world/testdata/told/moving.webp")),
            ("moving.gif", include_bytes!("../../pe-world/testdata/told/moving.gif")),
        ];
        for (name, taken) in files {
            assert!(holds(taken, b"SECRET"), "{name}: the test shows nothing");
            let store = BlobStore::default();
            let (c, told) = bring_in(name, taken.len() as u64, &mut &taken[..], &store, 0.0).expect("brought in");
            assert_eq!((told, row::<File>(&c).map(|f| f.kind)), (Told::Cut, Some(file_kind::PICTURE)), "{name}");
            for b in all_sent(&c, &store) {
                assert!(!holds(&b, b"SECRET") && !SECONDS.iter().any(|s| holds(&b, s)), "{name}: {} bytes", b.len());
            }
            let mut sent = Vec::new();
            Manifest::of(&store, &row::<File>(&c).unwrap().content).unwrap().write_to(&store, &mut sent).unwrap();
            let shown = |f: &[u8]| crate::picture::decode(f, 2048).expect(name);
            let mut known = taken.to_vec();
            if name == "moving.webp" {
                // Its notes begin as a JPEG's do. The decoder can't read those and leaves the picture lying; the cleaned
                // one stands up. Without that beginning it reads them.
                let at =
                    known.windows(14).position(|w| w.starts_with(b"EXIF") && w.ends_with(b"Exif\0\0")).expect(name);
                known.drain(at + 8..at + 14);
                known[at + 4] -= 6;
                let len = known.len() as u32 - 8;
                known[4..8].copy_from_slice(&len.to_le_bytes());
            }
            assert_eq!(shown(&sent), shown(&known), "{name}");
            if name != "moving.gif" {
                assert_eq!(crate::picture::size(&sent), Ok([32, 48]), "{name} stands up");
            }
        }
        // One large enough for a preview: it is made of the cleaned picture, and says nothing either.
        let mut taken = crate::picture::tests::noise(300, 200);
        let note = b"\0\0\0\x0dtEXtPlace\0SECRET!\0\0\0\0";
        taken.splice(33..33, note.iter().copied());
        let store = BlobStore::default();
        let (c, told) = bring_in("large.png", taken.len() as u64, &mut &taken[..], &store, 0.0).expect("brought in");
        assert!(Manifest::of(&store, &row::<File>(&c).unwrap().content).unwrap().preview().is_some());
        assert!(told == Told::Cut && all_sent(&c, &store).iter().all(|b| !holds(b, b"SECRET")));
    }

    /// A picture that can't be followed isn't shared at all, and nothing of it is kept.
    #[test]
    fn a_damaged_picture_isn_t_shared_with_what_it_says() {
        let store = BlobStore::default();
        let photo = include_bytes!("../../pe-world/testdata/told/photo.jpg");
        let cut = &photo[..200];
        let e = bring_in("photo.jpg", 200, &mut &cut[..], &store, 0.0).unwrap_err();
        assert!(e.contains("isn't shared"), "{e}");
        assert!(store.get(&BlobRef::of(cut)).is_none());
    }

    /// A file that may still say where it was made goes when it is chosen a second time, and one after it is asked about too.
    #[test]
    fn a_file_that_may_still_say_where_waits_for_a_second_choice() {
        let mut b = Bring::default();
        let e = b.may_go("sea.tif", 9, Told::MayTell).unwrap_err();
        assert!(e.starts_with("This photo may still contain where and when it was made."), "{e}");
        assert!(b.may_go("trip.MOV", 9, Told::MayTell).unwrap_err().starts_with("This video"));
        assert_eq!(b.may_go("sea.tif", 9, Told::MayTell), Ok(()), "also with another chosen between");
        assert_eq!(b.may_go("trip.MOV", 9, Told::MayTell), Ok(()));
        assert!(b.may_go("sea.tif", 9, Told::MayTell).is_err(), "it is asked each time");
        for told in [Told::Nothing, Told::Cut] {
            assert_eq!(b.may_go("song.flac", 9, told), Ok(()));
        }
        // A kind that nobody looks into is asked about once.
        assert!(b.may_go("one.FLAC", 9, Told::Unlooked).unwrap_err().starts_with(AS_IT_IS));
        assert!(b.may_go("two.flac", 9, Told::Unlooked).is_err(), "no song was shared yet");
        assert_eq!(b.may_go("two.flac", 9, Told::Unlooked), Ok(()));
        assert_eq!(b.may_go("three.flac", 9, Told::Unlooked), Ok(()));
        assert!(b.may_go("photos.zip", 9, Told::Unlooked).is_err());
        let store = BlobStore::default();
        let raw = b"II*\0 and the rest of a camera's raw file";
        let (_, told) = bring_in("sea.dng", raw.len() as u64, &mut &raw[..], &store, 0.0).expect("brought in");
        assert_eq!(told, Told::MayTell);
    }
}
