//! Pictures other players bring in, and the faces of the files in the world, as this machine draws them
//! (@ticket:primordial-engine/in-world-file-sharing-with-files-shown-as-icons-i; pe-render's faces.rs). Display only:
//! nothing here is simulated, agreed or sent.
//!
//! - **A thread of its own** ([`Faces`]) reads and decodes, so neither the frame nor the simulation waits for a picture.
//! - **A hostile file costs at most its own picture:** its size is checked before anything is allocated for it, it has
//!   [`LONGEST`] to decode, and a decoder that panics leaves a notice saying the picture can't be shown.
//! - **The decoders are safe Rust** (the coordinator's rule, 2026-12-22: a decoder with C or `unsafe` code belongs in the
//!   video decoder's sandbox): no `unsafe` in what reads a file's format. What is left is in arithmetic and checksums
//!   (docs/untrusted-media.md lists them).
//! - **Memory:** a picture is read at the size the renderer asks for (pe-render's images.rs, which holds all of them to one
//!   limit), and let go here [`SPARE`] after the renderer has it. For a larger size its file is read again. Of one far away
//!   only the average colour is kept.
//! - **A script that keeps changing images can't keep the thread busy** ([`Kept::read_now`]): one is read once it has been
//!   asked for [`NAMED`], and one read before waits longer each time. Those have half of the thread's time together, and
//!   [`AGAIN_PIXELS`] a second, so an image that is new here never waits long for them.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead, Cursor, Read, Seek, SeekFrom};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use image::metadata::Orientation;
use image::{DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage, RgbaImage};
use pe_render::faces::{
    AVERAGED, CardIcon, FaceImage, FaceSource, Has, ImageKey, ImageSource, LARGEST, Read as As, Waits, card, fitted,
    notice,
};
use pe_seams::{BlobRef, Face, FileKind, MemberKey, Shows};
use pe_world::BlobStore;
use pe_world::file::{MAX_FILE, Manifest, PREVIEW_BYTES, PREVIEW_SIDE, Preview};

use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::hidden::Hidden;
use crate::look::MeshStore;

/// The most pixels a picture may have: a 64 megapixel photograph.
pub const MAX_PIXELS: u64 = 64_000_000;
/// The longest side a JPEG may say it has: its format's own.
const MOST_A_SIDE: usize = 65_535;
/// The longest one picture may take to decode [I]: many times what the largest honest one needs.
const LONGEST: Duration = Duration::from_secs(20);
/// The longest file that gets no preview, bytes: it is here about as soon as one would be.
const SOON: usize = 64 << 10;
/// The most a preview's decoder may allocate, bytes: many times what 64 x 64 pixels take.
const PREVIEW_ALLOC: u64 = 1 << 20;
/// What stands for the bytes of a file that aren't counted, since its manifest isn't here.
const UNKNOWN: u64 = u64::MAX;
/// How often a file still arriving is looked at again.
const AGAIN: Duration = Duration::from_millis(500);
/// How long what is known of an image is kept that nothing asks for: longer than the renderer keeps it (900 frames), which
/// would else be given the same image under another version when the player looks back.
const KEEP: Duration = Duration::from_secs(60);
/// How long an image is kept itself once the renderer has it: another renderer, the headset's, may want it too.
const SPARE: Duration = Duration::from_secs(1);
/// How long an image is asked for before it is read: one that shows for a moment only isn't.
const NAMED: Duration = Duration::from_millis(100);
/// The longest wait of one that is read again and again. It is twice as long each time.
const LONGEST_WAIT: Duration = Duration::from_secs(10);
/// One that isn't asked for this long has to wait from the start, unless the frames themselves take so long.
const LEFT: Duration = Duration::from_millis(500);
/// One asked for in every frame is asked for again within so many: two, since the window and a headset have a renderer each,
/// and both count.
const NEXT: u64 = 2;
/// The pixels a second that all images together are read again with [I].
const AGAIN_PIXELS: f64 = 64e6;
/// How long an average colour is kept that nothing asks for: far longer than one round over all far pictures takes. Only
/// past so many of them is one forgotten at all.
const KEEP_AVERAGE: Duration = Duration::from_secs(600);
const AVERAGES: usize = 1000;

/// The file, as the decoders read it: past `until` every read fails, so none decodes for ever.
struct Timed<'a> {
    file: Cursor<&'a [u8]>,
    until: Instant,
}

impl Timed<'_> {
    fn check(&self) -> io::Result<()> {
        if Instant::now() > self.until { Err(io::ErrorKind::TimedOut.into()) } else { Ok(()) }
    }
}

impl Read for Timed<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.file.read(out)
    }
}

impl BufRead for Timed<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.check()?;
        self.file.fill_buf()
    }
    fn consume(&mut self, n: usize) {
        self.file.consume(n);
    }
}

impl Seek for Timed<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

/// A picture file, ready to decode, its pixels counted first.
enum Opened<'a> {
    Jpeg(Box<JpegDecoder<Timed<'a>>>),
    Other(Box<dyn ImageDecoder + 'a>),
}

impl<'a> Opened<'a> {
    /// It, its width and height as they lie in the file, and how it is turned to be seen.
    fn new(file: &'a [u8]) -> Result<(Opened<'a>, [u32; 2], Orientation), String> {
        let timed = Timed { file: Cursor::new(file), until: Instant::now() + LONGEST };
        if file.starts_with(b"\xff\xd8\xff") {
            // JPEG by zune-jpeg itself, not through `image`: that one turns on its fast paths, which aren't safe Rust.
            let options = DecoderOptions::default().set_strict_mode(false).set_use_unsafe(false);
            let options = options.set_max_width(MOST_A_SIDE).set_max_height(MOST_A_SIDE);
            let mut d = JpegDecoder::new_with_options(timed, options);
            d.decode_headers().map_err(|e| e.to_string())?;
            let (w, h) = d.dimensions().ok_or("it has no size")?;
            let size = counted(w as u32, h as u32)?;
            let turned = d.exif().and_then(|e| Orientation::from_exif_chunk(e));
            // Grey stays grey; everything else as red, green and blue. A progressive one goes over the picture once for each
            // of its scans, which a hostile file has many of: fewer for a larger picture.
            let to = if d.input_colorspace() == Some(ColorSpace::Luma) { ColorSpace::Luma } else { ColorSpace::RGB };
            let scans = (MAX_PIXELS * 10 / (w as u64 * h as u64)).clamp(10, 100) as usize;
            d.set_options(options.jpeg_set_out_colorspace(to).jpeg_set_max_scans(scans));
            return Ok((Opened::Jpeg(Box::new(d)), size, turned.unwrap_or(Orientation::NoTransforms)));
        }
        let mut r = ImageReader::new(timed).with_guessed_format().map_err(|e| e.to_string())?;
        // For what the decoder itself allocates; the picture it gives isn't in it, and is counted below.
        let mut limits = Limits::default();
        limits.max_alloc = Some(MAX_PIXELS * 6);
        r.limits(limits);
        let mut d = r.into_decoder().map_err(|e| e.to_string())?;
        let (w, h) = d.dimensions();
        let size = counted(w, h)?;
        // At most the largest picture at four bytes a pixel: one with 16 bits a colour takes eight.
        if d.total_bytes() > MAX_PIXELS * 4 {
            return Err(format!("{w} x {h} pixels take too much memory"));
        }
        let turned = d.orientation().unwrap_or(Orientation::NoTransforms);
        Ok((Opened::Other(Box::new(d)), size, turned))
    }

    fn decode(self, [w, h]: [u32; 2]) -> Result<DynamicImage, String> {
        match self {
            Opened::Jpeg(mut d) => {
                let grey = d.options().jpeg_get_out_colorspace() == ColorSpace::Luma;
                let px = d.decode().map_err(|e| e.to_string())?;
                let image = if grey {
                    GrayImage::from_raw(w, h, px).map(DynamicImage::ImageLuma8)
                } else {
                    RgbImage::from_raw(w, h, px).map(DynamicImage::ImageRgb8)
                };
                image.ok_or_else(|| "it breaks off".into())
            }
            Opened::Other(d) => DynamicImage::from_decoder(d).map_err(|e| e.to_string()),
        }
    }
}

fn counted(w: u32, h: u32) -> Result<[u32; 2], String> {
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("{w} x {h} pixels, past {} megapixels", MAX_PIXELS / 1_000_000));
    }
    Ok([w, h])
}

/// A picture file's width and height as it is meant to be seen, or why it isn't one this build shows.
pub fn size(file: &[u8]) -> Result<[u32; 2], String> {
    contained(|| {
        let (_, [w, h], turned) = Opened::new(file)?;
        use Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
        Ok(if matches!(turned, Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH) { [h, w] } else { [w, h] })
    })
}

/// A picture file decoded the right way up, at most `max_side` a side. Of an animation, its first frame. A colour profile in
/// it isn't applied: the code that would do it (moxcms) isn't safe Rust, and no one has read it.
pub fn decode(file: &[u8], max_side: u32) -> Result<FaceImage, String> {
    decode_as(file, max_side, As::Colour)
}

/// [`decode`], its numbers read as `read` says.
pub fn decode_as(file: &[u8], max_side: u32, read: As) -> Result<FaceImage, String> {
    decode_counted(file, max_side, read, &mut 0)
}

/// [`decode_as`], and how many `pixels` the file says it has, also if it breaks off later.
fn decode_counted(file: &[u8], max_side: u32, read: As, pixels: &mut u64) -> Result<FaceImage, String> {
    contained(|| {
        let (d, size, turned) = Opened::new(file)?;
        *pixels = u64::from(size[0]) * u64::from(size[1]);
        let mut i = d.decode(size)?;
        i.apply_orientation(turned);
        let (w, h) = (i.width(), i.height());
        FaceImage::read(w, h, i.into_rgba8().into_raw(), max_side, read).ok_or_else(|| "it is empty".into())
    })
}

/// What goes in front of a picture file's chunks, so that something of it shows while the rest arrives (blobs.md 2a). `None`
/// for one so small that it is here as soon, or that isn't a picture.
pub fn preview(file: &[u8]) -> Option<Preview> {
    if file.len() <= SOON {
        return None;
    }
    let size = size(file).ok()?;
    // Noise doesn't compress: then half the size does.
    [PREVIEW_SIDE, PREVIEW_SIDE / 2].into_iter().find_map(|side| {
        let small = decode(file, side).ok()?;
        let small = RgbaImage::from_raw(small.width, small.height, small.rgba().to_vec())?;
        let mut png = Cursor::new(Vec::new());
        small.write_to(&mut png, ImageFormat::Png).ok()?;
        let png = png.into_inner();
        (png.len() <= PREVIEW_BYTES).then_some(Preview { size, png })
    })
}

/// A preview someone sent, its numbers read as `read` says. One that claims to be larger than a preview may be is refused
/// before any memory is taken for it.
fn read_preview(png: &[u8], read: As) -> Result<FaceImage, String> {
    contained(|| {
        let mut r = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
        let mut limits = Limits::default();
        limits.max_image_width = Some(PREVIEW_SIDE);
        limits.max_image_height = Some(PREVIEW_SIDE);
        limits.max_alloc = Some(PREVIEW_ALLOC);
        r.limits(limits);
        let i = r.decode().map_err(|e| e.to_string())?;
        let (w, h) = (i.width(), i.height());
        FaceImage::read(w, h, i.into_rgba8().into_raw(), PREVIEW_SIDE, read).ok_or_else(|| "it is empty".into())
    })
}

/// Runs a decoder on a file someone sent: a panic in it is this file's failure.
fn contained<T>(run: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| Err("its decoder failed".into()))
}

/// The faces of the world being drawn, for the renderer: a [`FaceSource`] over the followed world's blobs.
pub struct Faces {
    kept: Arc<Mutex<Kept>>,
    ask: Sender<(ImageKey, For)>,
    /// Whose are left blank.
    hidden: Hidden,
}

/// What an image is made for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum For {
    /// For the renderer, with the level of at most so many pixels a side.
    Drawing(u32),
    Average,
}

#[derive(Default)]
struct Kept {
    made: BTreeMap<ImageKey, Made>,
    averages: BTreeMap<ImageKey, Average>,
    /// Over how many averages the old ones are looked for again.
    most: usize,
    /// The last version given to an image.
    versions: u64,
    /// The files that were read, for as long as [`Kept::averages`].
    read: BTreeMap<ImageKey, WasRead>,
    most_read: usize,
    /// One is being read again. The next may be from `again_from` on.
    reading_again: Option<ImageKey>,
    again_from: Option<Instant>,
    /// The frames so far, of all renderers.
    frame: u64,
}

struct WasRead {
    /// How often of late: its wait is twice as long for each.
    times: u32,
    last: Instant,
}

impl WasRead {
    /// How long it has to be asked for to be read again.
    fn wait(&self) -> Duration {
        (NAMED * (1 << self.times.min(10))).min(LONGEST_WAIT)
    }
}

/// An image's average colour, known without it.
struct Average {
    color: Option<[f32; 3]>,
    /// It isn't here, or can't be shown: a picture's place has its notice's colour.
    missing: bool,
    /// As [`Made::had`] and [`Made::again`].
    had: Option<u64>,
    again: Option<Instant>,
    /// Its whole file was here, so it stays as it is.
    whole: bool,
    asked: Instant,
}

/// What is known of an image that is drawn.
struct Made {
    /// 0 until it is made.
    version: u64,
    /// Itself, until the renderer has it.
    image: Option<Arc<FaceImage>>,
    /// The longest side it can be had with, pixels.
    full: u32,
    needed: Instant,
    /// The same as one of [`Kept::frame`]s.
    needed_in: u64,
    /// The thread has been asked for it.
    asking: bool,
    /// It is needed, and [`Kept::read_now`] doesn't have it read yet.
    held_back: bool,
    /// Since when it has been needed without a gap, and when and in which of [`Kept::frame`]s last.
    waits: Option<(Instant, Instant, u64)>,
    /// How much of its file it was made with, bytes.
    had: Option<u64>,
    /// A renderer needs it and it was let go here: it is made again, though no more of its file has come.
    gone: bool,
    /// When to look at its file again; `None` while it is asked for, and once it is as it stays.
    again: Option<Instant>,
    /// Its file is whole and isn't a picture this build shows.
    bad: bool,
    asked: Instant,
}

impl Made {
    fn new(now: Instant) -> Made {
        Made {
            version: 0,
            image: None,
            full: 0,
            needed: now,
            needed_in: 0,
            asking: false,
            held_back: false,
            waits: None,
            had: None,
            gone: false,
            again: None,
            bad: false,
            asked: now,
        }
    }
}

impl Kept {
    /// Whether the thread is to read `key`'s file now, which is needed.
    fn read_now(&mut self, key: &ImageKey, now: Instant) -> bool {
        let Some(m) = self.made.get_mut(key) else { return false };
        // What the game draws itself costs next to nothing.
        if !matches!(key, ImageKey::File(..)) {
            return true;
        }
        let still = |last: Instant, frame| {
            now.saturating_duration_since(last) <= LEFT || self.frame.saturating_sub(frame) <= NEXT
        };
        let since = m.waits.filter(|(_, last, frame)| still(*last, *frame)).map_or(now, |w| w.0);
        m.waits = Some((since, now, self.frame));
        let before = self.read.get_mut(key);
        let wait = before.map_or(NAMED, |r| {
            // Left alone for twice its wait, it is as if it had never been read: a slideshow's images are, each time round.
            if since.saturating_duration_since(r.last) > 2 * r.wait() {
                r.times = 0;
            }
            r.wait()
        });
        m.held_back = true;
        if now.saturating_duration_since(since) < wait {
            return false;
        }
        if self.read.contains_key(key) {
            if self.reading_again.is_some() || self.again_from.is_some_and(|t| now < t) {
                return false;
            }
            self.reading_again = Some(key.clone());
        }
        (m.waits, m.held_back) = (None, false);
        true
    }

    /// `key`'s file was read, all of it, from `start` to `now`: a picture of so many `pixels`, 0 if it wasn't one.
    fn was_read(&mut self, key: &ImageKey, pixels: u64, start: Instant, now: Instant) {
        if self.read.contains_key(key) {
            let took = now.saturating_duration_since(start);
            self.again_from = Some(now + took.max(Duration::from_secs_f64(pixels as f64 / AGAIN_PIXELS)));
        }
        let r = self.read.entry(key.clone()).or_insert(WasRead { times: 0, last: now });
        (r.times, r.last) = (r.times.saturating_add(1), now);
        if self.read.len() > self.most_read.max(AVERAGES) {
            self.read.retain(|_, r| now.saturating_duration_since(r.last) < KEEP_AVERAGE);
            self.most_read = self.read.len() * 2;
        }
    }

    fn average(&mut self, key: &ImageKey, a: Average) {
        let now = a.asked;
        self.averages.insert(key.clone(), a);
        if self.averages.len() > self.most.max(AVERAGES) {
            self.averages.retain(|_, a| now.saturating_duration_since(a.asked) < KEEP_AVERAGE);
            self.most = self.averages.len() * 2;
        }
    }

    /// Lets go what nothing asks for, and the images the renderer has: it had [`NEXT`] frames to take them, however long
    /// one takes.
    fn tidy(&mut self, now: Instant) {
        let frame = self.frame;
        self.made.retain(|_, m| now.saturating_duration_since(m.asked) < KEEP);
        for m in self.made.values_mut() {
            if now.saturating_duration_since(m.needed) >= SPARE && frame.saturating_sub(m.needed_in) > NEXT {
                m.image = None;
            }
        }
    }

    fn bad(&self, file: &BlobRef) -> bool {
        self.made.get(&ImageKey::File(*file, As::Colour)).is_some_and(|m| m.bad)
    }
}

impl Faces {
    /// Reads from the world `store` follows, on a thread that ends with this.
    pub fn new(store: MeshStore, hidden: Hidden) -> Faces {
        let (ask, asks) = channel();
        let kept: Arc<Mutex<Kept>> = Arc::default();
        let k = kept.clone();
        let started = std::thread::Builder::new().name("pe-faces".into()).spawn(move || work(&store, &k, &asks));
        if let Err(e) = started {
            crate::err!("pictures and file cards can't be drawn: no thread for them ({e})");
        }
        Faces { kept, ask, hidden }
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A face's image: a picture's file itself, or its card.
fn key_of(shows: &Shows) -> ImageKey {
    match shows {
        Shows::Picture { file, .. } => ImageKey::File(*file, As::Colour),
        Shows::Card { .. } => ImageKey::Drawn(shows.clone(), [0; 2]),
    }
}

impl ImageSource for Faces {
    fn frame(&self) {
        locked(&self.kept).frame += 1;
    }

    fn image(&self, key: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
        let now = Instant::now();
        let mut kept = locked(&self.kept);
        let frame = kept.frame;
        let m = kept.made.entry(key.clone()).or_insert_with(|| Made::new(now));
        m.asked = now;
        if m.again.is_some_and(|t| now >= t) && self.ask.send((key.clone(), For::Drawing(side))).is_ok() {
            (m.again, m.asking) = (None, true);
        }
        if m.version != 0 {
            let gives = fitted(m.full, side);
            if has.is_some_and(|h| h.version == m.version && h.side >= gives) {
                return None;
            }
            (m.needed, m.needed_in) = (now, frame);
            if let Some(i) = m.image.as_ref().filter(|i| i.side() >= gives) {
                return Some((m.version, i.clone()));
            }
            m.gone = true;
        }
        // One that can't be read again stays as the renderer has it, and one whose file is looked at soon anyway waits for that.
        if !m.asking && !m.bad && m.again.is_none() && kept.read_now(key, now) {
            let asking = self.ask.send((key.clone(), For::Drawing(side))).is_ok();
            kept.made.get_mut(key).expect("asked for").asking = asking;
        }
        None
    }

    fn waits(&self, key: &ImageKey) -> Waits {
        match locked(&self.kept).made.get(key) {
            // One whose file was looked at and wasn't all here isn't: it could take for ever, and nothing else would grow.
            Some(m) if m.asking && m.had.is_none() => Waits::InLine,
            Some(m) if m.held_back => Waits::HeldBack,
            // Not one that was asked for larger since and can't be read again.
            Some(m) if m.image.is_some() && !m.gone => Waits::Here,
            _ => Waits::No,
        }
    }
}

impl FaceSource for Faces {
    fn face(&self, face: &Face) -> Option<ImageKey> {
        (!self.hidden.hides(&face.by)).then(|| key_of(&face.shows))
    }

    /// Named also once the image is made: the renderer still has to take it up.
    fn until(&self, face: &Face) -> Option<ImageKey> {
        let image = key_of(&face.shows);
        let kept = locked(&self.kept);
        match &face.shows {
            // A notice, once its file is known not to be all here, or to be no picture.
            Shows::Picture { .. } => {
                let mm = face.size.map(|s| (s * 1000.0).round().max(1.0) as u32);
                let notice = ImageKey::Drawn(face.shows.clone(), mm);
                let needed = kept.made.get(&image).is_some_and(|m| m.bad || m.had.is_some());
                (needed || kept.made.contains_key(&notice)).then_some(notice)
            }
            // A card pressed to play or pause is another image: until it is here, the one drawn last stands. A file's cards
            // lie together.
            Shows::Card { file, .. } => {
                static NO_NAME: LazyLock<Arc<str>> = LazyLock::new(|| "".into());
                let first =
                    Shows::Card { file: *file, kind: FileKind::Other, len: 0, name: NO_NAME.clone(), playing: None };
                let of_file =
                    |k: &ImageKey| matches!(k, ImageKey::Drawn(s @ Shows::Card { .. }, _) if s.file() == file);
                let cards = kept.made.range(ImageKey::Drawn(first, [0; 2])..).take_while(|(k, _)| of_file(k));
                let others = cards.filter(|(k, m)| m.version != 0 && **k != image);
                others.max_by_key(|(_, m)| m.asked).map(|(k, _)| k.clone())
            }
        }
    }

    fn average(&self, face: &Face) -> Option<[f32; 3]> {
        if self.hidden.hides(&face.by) {
            return None;
        }
        self.average_by(key_of(&face.shows), true)
    }

    fn hides(&self, by: &MemberKey) -> bool {
        self.hidden.hides(by)
    }

    fn average_of(&self, file: &BlobRef, read: As) -> Option<[f32; 3]> {
        self.average_by(ImageKey::File(*file, read), false)
    }
}

impl Faces {
    /// An image's average colour, asked for if it isn't known. `notices`: or that of the notice in its place.
    fn average_by(&self, key: ImageKey, notices: bool) -> Option<[f32; 3]> {
        let now = Instant::now();
        let mut kept = locked(&self.kept);
        let Some(a) = kept.averages.get_mut(&key) else {
            if self.ask.send((key.clone(), For::Average)).is_ok() {
                let a = Average { color: None, missing: false, had: None, again: None, whole: false, asked: now };
                kept.average(&key, a);
            }
            return None;
        };
        a.asked = now;
        if a.again.is_some_and(|t| now >= t) && self.ask.send((key, For::Average)).is_ok() {
            a.again = None;
        }
        // The same for all, so drawn once.
        static NOTICE: OnceLock<Option<[f32; 3]>> = OnceLock::new();
        let blank = || *NOTICE.get_or_init(|| notice([1.0; 2], "", None).average());
        if a.missing && notices { blank() } else { a.color }
    }
}

/// Makes what is asked for until [`Faces`] is gone: first what is to be drawn, then the averages, each in turn.
fn work(store: &MeshStore, kept: &Mutex<Kept>, asks: &Receiver<(ImageKey, For)>) {
    let (mut near, mut far) = (VecDeque::new(), VecDeque::new());
    loop {
        let next = if !near.is_empty() || !far.is_empty() {
            asks.try_recv()
        } else if locked(kept).made.is_empty() {
            asks.recv().map_err(|_| TryRecvError::Disconnected)
        } else {
            asks.recv_timeout(SPARE).map_err(|e| match e {
                RecvTimeoutError::Timeout => TryRecvError::Empty,
                RecvTimeoutError::Disconnected => TryRecvError::Disconnected,
            })
        };
        match next {
            Ok((key, For::Drawing(side))) => near.push_back((key, side)),
            Ok((key, For::Average)) => far.push_back(key),
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => {
                locked(kept).tidy(Instant::now());
                match near.pop_front() {
                    Some((key, side)) => {
                        draw(store, kept, &key, side);
                        locked(kept).reading_again.take_if(|k| *k == key);
                    }
                    None => far.pop_front().into_iter().for_each(|key| average(store, kept, &key)),
                }
            }
        }
    }
}

fn average(store: &MeshStore, kept: &Mutex<Kept>, key: &ImageKey) {
    let now = Instant::now();
    // It may have been drawn since, or be forgotten.
    let Some(had) = locked(kept).averages.get(key).filter(|a| !a.whole).map(|a| a.had) else { return };
    let new = store.store().map_or(Look::Same, |s| look(key, &s, had, AVERAGED, false, &mut 0));
    let mut kept = locked(kept);
    let Some(a) = kept.averages.get_mut(key) else { return };
    let again = Some(now + AGAIN);
    if !matches!(new, Look::Same) {
        a.missing = matches!(new, Look::Missing(_) | Look::Bad);
    }
    match new {
        Look::Same => a.again = again,
        Look::Missing(had) => (a.color, a.had, a.again) = (None, Some(had), again),
        Look::Part(image, had) => (a.color, a.had, a.again) = (image.average(), Some(had), again),
        Look::Whole(image) => (a.color, a.again, a.whole) = (image.average(), None, true),
        Look::Bad => (a.color, a.again, a.whole) = (None, None, true),
    }
}

fn draw(store: &MeshStore, kept: &Mutex<Kept>, key: &ImageKey, side: u32) {
    let now = Instant::now();
    let (had, bad) = {
        let k = locked(kept);
        // It may be forgotten by now.
        let Some(m) = k.made.get(key) else { return };
        (m.had.filter(|_| !m.gone), matches!(key, ImageKey::Drawn(s, _) if k.bad(s.file())))
    };
    let mut pixels = 0;
    let new = store.store().map_or(Look::Same, |s| look(key, &s, had, side, bad, &mut pixels));
    let mut kept = locked(kept);
    if matches!((key, &new), (ImageKey::File(..), Look::Whole(_) | Look::Bad)) {
        kept.was_read(key, pixels, now, Instant::now());
    }
    if let Look::Whole(image) = &new {
        let a = Average { color: image.average(), missing: false, had: None, again: None, whole: true, asked: now };
        kept.average(key, a);
    }
    let (versions, frame) = (kept.versions + 1, kept.frame);
    let Some(m) = kept.made.get_mut(key) else { return };
    let again = Some(now + AGAIN);
    m.asking = false;
    let made = |m: &mut Made, image: FaceImage, version| {
        (m.version, m.full, m.image) = (version, image.full, Some(Arc::new(image)));
        (m.needed, m.needed_in, m.gone) = (Instant::now(), frame, false);
    };
    match new {
        Look::Same => m.again = again,
        Look::Missing(had) => (m.had, m.again) = (Some(had), again),
        Look::Part(image, had) => {
            made(m, image, versions);
            (m.had, m.again) = (Some(had), again);
        }
        Look::Whole(image) => {
            // Read again for another size, it shows the same.
            let version = if m.had.is_none() && m.version != 0 { m.version } else { versions };
            made(m, image, version);
            (m.had, m.again) = (None, None);
        }
        Look::Bad => {
            (m.bad, m.again) = (true, None);
            // Its notices say so.
            let ImageKey::File(file, _) = key else { return };
            for (_, n) in kept.made.iter_mut().filter(|(k, _)| matches!(k, ImageKey::Drawn(s, _) if s.file() == file)) {
                (n.had, n.again) = (Some(u64::MAX), Some(now));
            }
        }
    }
    kept.versions = versions;
}

/// What an image is now.
enum Look {
    /// As it was: no more of its file has come.
    Same,
    /// A picture whose file isn't all here: this machine has so many bytes of it.
    Missing(u64),
    /// Drawn while its file isn't all here, of which this machine has so many bytes.
    Part(FaceImage, u64),
    Whole(FaceImage),
    /// Its file isn't a picture this build shows.
    Bad,
}

/// Makes `key`'s image from what `store` holds, unless it was made with the same `had` bytes of its file. A picture has the
/// level of at most `side` pixels a side. `bad`: a notice's picture can't be shown. `pixels`: how many a file that was read
/// has.
fn look(key: &ImageKey, store: &BlobStore, had: Option<u64>, side: u32, bad: bool, pixels: &mut u64) -> Look {
    let (file, len) = match key {
        ImageKey::File(file, _) => (file, None),
        ImageKey::Drawn(s @ Shows::Card { len, .. }, _) => (s.file(), Some(*len)),
        ImageKey::Drawn(s, _) => (s.file(), None),
    };
    // How much of it is here, and how much there is, once its manifest is.
    let manifest = store.get_by_hash(&file.0.0).and_then(|m| Manifest::decode(&m, MAX_FILE));
    let held = manifest.as_ref().map_or(0, |m| m.held(store));
    let len = manifest.as_ref().map(Manifest::len).or(len);
    let whole = len == Some(held);
    if had == Some(held) && !(whole && matches!(key, ImageKey::File(..))) {
        return Look::Same;
    }
    let part = len.filter(|&l| l > 0).map_or(0.0, |l| (held as f64 / l as f64) as f32);
    match key {
        ImageKey::Drawn(Shows::Card { kind, name, len, playing, .. }, _) => {
            let icon = match kind {
                FileKind::Other => CardIcon::File,
                FileKind::Picture => CardIcon::Picture,
                FileKind::Sound => CardIcon::Sound,
                FileKind::Video => CardIcon::Video,
            };
            let image = card(icon, name, &bytes_text(*len), (!whole).then_some(part), *playing);
            if whole { Look::Whole(image) } else { Look::Part(image, held) }
        }
        ImageKey::Drawn(Shows::Picture { .. }, mm) => {
            let size = mm.map(|s| s as f32);
            if bad {
                return Look::Whole(notice(size, "This picture can't be shown", None));
            }
            Look::Part(notice(size, "Downloading...", Some(part)), held)
        }
        // Nothing is known of it yet.
        ImageKey::File(..) if manifest.is_none() => Look::Missing(UNKNOWN),
        ImageKey::File(_, read) if !whole => {
            // Once: the parts of the file that come after change nothing of it.
            let first = had.is_none_or(|h| h == UNKNOWN);
            let preview = manifest.as_ref().and_then(Manifest::preview).filter(|_| first);
            match preview.map(|p| read_preview(&p.png, *read)) {
                Some(Ok(image)) => Look::Part(image, held),
                _ => Look::Missing(held),
            }
        }
        ImageKey::File(_, read) => {
            let mut bytes = Vec::with_capacity(held as usize);
            let written = manifest.map(|m| m.write_to(store, &mut bytes));
            let image = match written {
                Some(Ok(())) => decode_counted(&bytes, side.min(LARGEST), *read, pixels),
                _ => Err("its parts can't be read back".into()),
            };
            image.map_or_else(
                |e| {
                    crate::out!("a picture can't be shown: {e}");
                    Look::Bad
                },
                Look::Whole,
            )
        }
    }
}

/// A file's size as people say it.
pub(crate) fn bytes_text(len: u64) -> String {
    const MB: f64 = (1 << 20) as f64;
    match len {
        0..1024 => format!("{len} bytes"),
        1024..1_048_576 => format!("{} KB", len.div_ceil(1024)),
        _ if len as f64 >= 100.0 * MB => format!("{:.0} MB", len as f64 / MB),
        _ => format!("{:.1} MB", len as f64 / MB),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pe_world::file::{CHUNK, store_as_it_is, take_in};

    /// A `w` x `h` PNG, red on its left half and blue on its right.
    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let i = image::RgbImage::from_fn(w, h, |x, _| image::Rgb(if x < w / 2 { [255, 0, 0] } else { [0, 0, 255] }));
        let mut out = std::io::Cursor::new(Vec::new());
        i.write_to(&mut out, image::ImageFormat::Png).expect("encoded");
        out.into_inner()
    }

    /// A PNG of noise, which can't be made smaller: about 3 bytes a pixel.
    pub(crate) fn noise(w: u32, h: u32) -> Vec<u8> {
        let mut n = 1u32;
        let mut next = move || {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (n >> 24) as u8
        };
        let i = RgbImage::from_fn(w, h, |_, _| image::Rgb([next(), next(), next()]));
        let mut file = Cursor::new(Vec::new());
        i.write_to(&mut file, ImageFormat::Png).expect("encoded");
        file.into_inner()
    }

    fn pixel(i: &FaceImage, x: u32, y: u32) -> [u8; 4] {
        let k = ((y * i.width + x) * 4) as usize;
        i.rgba()[k..k + 4].try_into().unwrap()
    }

    #[test]
    fn a_picture_is_read_at_its_size_and_scaled_to_fit() {
        let f = png(300, 100);
        assert_eq!(size(&f), Ok([300, 100]));
        let i = decode(&f, 2048).unwrap();
        assert_eq!((i.width, i.height), (300, 100));
        assert_eq!((pixel(&i, 0, 50), pixel(&i, 299, 50)), ([255, 0, 0, 255], [0, 0, 255, 255]));
        let i = decode(&f, 100).unwrap();
        assert_eq!((i.width, i.height), (75, 25));
    }

    /// 64 x 32, red on its left half and blue on its right, and the same as a progressive file; 16 x 16 in one grey.
    const HALVES: &[u8] = include_bytes!("../testdata/halves.jpg");
    const PROGRESSIVE: &[u8] = include_bytes!("../testdata/halves-progressive.jpg");
    const GREY: &[u8] = include_bytes!("../testdata/grey.jpg");

    #[test]
    fn jpegs_are_read_plain_progressive_and_grey() {
        for f in [HALVES, PROGRESSIVE] {
            let i = decode(f, 2048).unwrap();
            assert_eq!((i.width, i.height), (64, 32));
            let (l, r) = (pixel(&i, 8, 16), pixel(&i, 56, 16));
            assert!(l[0] > 230 && l[2] < 30 && r[2] > 230 && r[0] < 30, "{l:?} {r:?}");
        }
        let p = pixel(&decode(GREY, 2048).unwrap(), 8, 8);
        assert!(p[0].abs_diff(180) <= 3 && p[0] == p[1] && p[1] == p[2] && p[3] == 255, "{p:?}");
    }

    /// A file that says its colours are another space's (cICP: BT.2020 and PQ) gives them as they are: moxcms, which would
    /// change them, isn't called.
    #[test]
    fn a_colour_profile_isn_t_applied() {
        let plain = png(8, 8);
        let mut chunk = b"cICP\x09\x10\x00\x01".to_vec();
        let crc = crc32(&chunk);
        chunk.extend_from_slice(&crc.to_be_bytes());
        let mut f = plain.clone();
        // After the signature (8 bytes) and the header chunk (25).
        f.splice(33..33, [&4u32.to_be_bytes()[..], &chunk].concat());
        assert_eq!(decode(&f, 64).unwrap(), decode(&plain, 64).unwrap());
    }

    /// Past its time a file gives nothing more.
    #[test]
    fn a_read_past_its_time_fails() {
        let mut t = Timed { file: Cursor::new(b"abc"), until: Instant::now() - Duration::from_millis(1) };
        assert_eq!(t.read(&mut [0; 2]).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(t.fill_buf().is_err());
    }

    /// A phone's photograph lies on its side in the file and says so.
    #[test]
    fn a_turned_photograph_stands_up() {
        let mut f = HALVES.to_vec();
        // Orientation 6 in an APP1 segment after the start marker: turn it a quarter clockwise.
        let mut tiff = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec();
        let mut app1 = vec![0xff, 0xe1];
        app1.extend_from_slice(&(tiff.len() as u16 + 2).to_be_bytes());
        app1.append(&mut tiff);
        f.splice(2..2, app1);
        assert_eq!(size(&f), Ok([32, 64]));
        let i = decode(&f, 2048).unwrap();
        assert_eq!((i.width, i.height), (32, 64));
        let (top, foot) = (pixel(&i, 16, 8), pixel(&i, 16, 56));
        assert!(top[0] > 200 && top[2] < 60 && foot[2] > 200 && foot[0] < 60, "{top:?} {foot:?}");
    }

    #[test]
    fn what_isn_t_a_picture_is_refused_before_it_costs_memory() {
        assert!(size(b"hello").is_err() && size(b"").is_err());
        let mut f = png(8, 8);
        f.truncate(f.len() / 2);
        assert!(decode(&f, 2048).is_err(), "half a picture");
        // A header that claims 60000 x 60000: its length and check code redone.
        let mut f = png(8, 8);
        f[16..20].copy_from_slice(&60_000u32.to_be_bytes());
        f[20..24].copy_from_slice(&60_000u32.to_be_bytes());
        let crc = crc32(&f[12..29]);
        f[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(size(&f).is_err_and(|e| e.contains("60000")), "{:?}", size(&f));
        // 8000 x 8000 at 16 bits a colour, with alpha: few enough pixels, but 512 MB of them.
        f[16..20].copy_from_slice(&8_000u32.to_be_bytes());
        f[20..24].copy_from_slice(&8_000u32.to_be_bytes());
        f[24..26].copy_from_slice(&[16, 6]);
        let crc = crc32(&f[12..29]);
        f[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(size(&f).is_err_and(|e| e.contains("memory")), "{:?}", size(&f));
    }

    fn crc32(b: &[u8]) -> u32 {
        !b.iter().fold(!0u32, |c, &x| {
            (0..8).fold(c ^ u32::from(x), |c, _| (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg()))
        })
    }

    const BY: pe_seams::MemberKey = pe_seams::MemberKey([4; 32]);

    fn face(shows: Shows) -> Face {
        Face { shows, size: [0.6, 0.2], lift: 0.0, by: BY }
    }

    /// Asks as the renderer does, every few milliseconds, until `done` likes what is drawn, at most `side` a side.
    fn until_at(f: &Faces, face: &Face, side: u32, done: impl Fn(&FaceImage) -> bool) -> (u64, Arc<FaceImage>) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let image = f.face(face).expect("not hidden");
            let of = |k: &ImageKey| f.image(k, side, None);
            if let Some(i) = of(&image).or_else(|| f.until(face).as_ref().and_then(of)).filter(|i| done(&i.1)) {
                return i;
            }
            assert!(Instant::now() < end, "no such image");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn until(f: &Faces, face: &Face, done: impl Fn(&FaceImage) -> bool) -> Arc<FaceImage> {
        until_at(f, face, LARGEST, done).1
    }

    /// Its manifest shows a small picture until the file is here, once, whatever of it has come. One that can't be read, or
    /// claims to be larger than a preview, shows nothing, and the file does all the same.
    #[test]
    fn a_picture_shows_its_preview_until_it_is_here() {
        // Not the picture's own colours, to tell them apart.
        let green = |side: u32| {
            let i = image::RgbImage::from_pixel(side, side, image::Rgb([0, 255, 0]));
            let mut out = Cursor::new(Vec::new());
            i.write_to(&mut out, ImageFormat::Png).unwrap();
            out.into_inner()
        };
        for (png_bytes, shows) in [(green(64), true), (green(65), false), (b"no picture".to_vec(), false)] {
            let (there, here) = (BlobStore::default(), BlobStore::default());
            let (r, _) = take_in(&mut &png(300, 100)[..], &there).unwrap();
            let plain = Manifest::of(&there, &r).unwrap();
            let m = plain.with_preview(Preview { size: [300, 100], png: png_bytes }).unwrap();
            let file = BlobRef(pe_seams::Hash(here.put(&m.encode()).hash));
            let store = MeshStore::default();
            store.follow(&here);
            let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
            let key = ImageKey::File(file, As::Colour);
            let looked = |f: &Faces| locked(&f.kept).made.get(&key).is_some_and(|m| m.had.is_some());
            let end = Instant::now() + Duration::from_secs(30);
            let mut first = None;
            while first.is_none() && !(looked(&faces) && !shows) {
                first = faces.image(&key, LARGEST, None);
                assert!(Instant::now() < end, "it was never looked at");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(first.is_some(), shows);
            if let Some((_, i)) = &first {
                assert_eq!((i.width, pixel(i, 9, 9)), (64, [0, 255, 0, 255]));
                assert_eq!(faces.average_of(&file, As::Colour), None, "asked for now");
            }
            for c in m.chunks() {
                here.put(&there.get(&c).unwrap());
            }
            let whole = loop {
                match faces.image(&key, LARGEST, None) {
                    Some((version, i)) if i.width == 300 => break version,
                    _ => assert!(Instant::now() < end, "the file never came"),
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_ne!(first.map(|f| f.0), Some(whole), "another version");
        }
    }

    /// The preview made of a picture brought in is small enough to go with its manifest, has its shape, and reads back.
    #[test]
    fn a_preview_is_small_whatever_the_picture() {
        assert!(preview(&png(300, 100)).is_none(), "a small file needs none");
        for (w, h) in [(600, 300), (64, 2000), (1000, 1000)] {
            let p = preview(&noise(w, h)).expect("a large picture");
            assert_eq!(p.size, [w, h]);
            assert!(p.png.len() <= PREVIEW_BYTES);
            let i = read_preview(&p.png, As::Colour).expect("read back");
            assert!(i.width.max(i.height) <= PREVIEW_SIDE && i.width.max(i.height) >= PREVIEW_SIDE / 4);
        }
        assert!(preview(&[7; 100_000]).is_none());
    }

    #[test]
    fn a_picture_shows_its_progress_and_then_itself() {
        let (there, here) = (BlobStore::default(), BlobStore::default());
        let f = png(300, 100);
        let (r, _) = take_in(&mut &f[..], &there).unwrap();
        let store = MeshStore::default();
        store.follow(&here);
        let hidden = Hidden::new(crate::settings::Settings::in_memory());
        let faces = Faces::new(store, hidden.clone());
        let shown = face(Shows::Picture { file: BlobRef(pe_seams::Hash(r.hash)), both_sides: false });
        let waiting = until(&faces, &shown, |_| true);
        assert_ne!((waiting.width, waiting.height), (300, 100), "a notice until it is here");
        for c in Manifest::of(&there, &r).unwrap().chunks() {
            here.put(&there.get(&c).unwrap());
        }
        here.put(&there.get(&r).unwrap());
        let i = until(&faces, &shown, |i| i.width == 300);
        assert_eq!(pixel(&i, 0, 50), [255, 0, 0, 255]);
        assert!(Arc::ptr_eq(&i, &until(&faces, &shown, |_| true)), "decoded once");
        hidden.set(&BY, true).unwrap();
        assert!(faces.face(&shown).is_none(), "its bringer hidden");
    }

    /// Once the renderer has a picture its pixels are let go here, and they are read again when it wants more of them, or
    /// another renderer does. It is the same version then.
    #[test]
    fn a_picture_is_let_go_once_it_is_drawn_and_read_again_for_a_larger_size() {
        let here = BlobStore::default();
        let (r, _) = take_in(&mut &png(300, 100)[..], &here).unwrap();
        let store = MeshStore::default();
        store.follow(&here);
        let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
        let shown = face(Shows::Picture { file: BlobRef(pe_seams::Hash(r.hash)), both_sides: false });
        let key = key_of(&shown.shows);
        let (version, small) = until_at(&faces, &shown, 100, |i| i.full == 300);
        assert_eq!((small.width, small.height), (75, 25), "read at the size asked for");
        let has = |side| Some(Has { version, side });
        let end = Instant::now() + Duration::from_secs(30);
        while locked(&faces.kept).made[&key].image.is_some() {
            faces.frame();
            assert!(faces.image(&key, 100, has(75)).is_none(), "it has that already");
            assert!(Instant::now() < end, "it is kept here too");
            std::thread::sleep(Duration::from_millis(20));
        }
        let end = Instant::now() + Duration::from_secs(30);
        let (again, large) = loop {
            if let Some(i) = faces.image(&key, 151, has(75)) {
                break i;
            }
            assert!(Instant::now() < end, "it isn't read again");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!((again, large.width), (version, 150));
        assert_eq!(until_at(&faces, &shown, LARGEST, |i| i.width == 300).0, version);
    }

    /// What the renderer asks for in every frame of 10 ms, from `from` to `to` ms, each time what `shown` names. Reading
    /// `pixels` takes the thread a second for every 100 million, one after the other. When each was begun, in ms.
    fn asked_for(
        kept: &mut Kept,
        start: Instant,
        ms: [u64; 2],
        pixels: u64,
        shown: impl Fn(u64) -> Vec<ImageKey>,
    ) -> Vec<(ImageKey, u64)> {
        let at = |ms: u64| start + Duration::from_millis(ms);
        let takes = pixels / 100_000;
        let (mut queue, mut begun) = (VecDeque::new(), Vec::new());
        let mut busy: Option<(ImageKey, u64)> = None;
        // Frames in which nothing was asked for.
        kept.frame += 10;
        for t in (ms[0]..ms[1]).step_by(10) {
            kept.frame += 1;
            if let Some((key, since)) = busy.take_if(|b| t >= b.1 + takes) {
                kept.was_read(&key, pixels, at(since), at(t));
                kept.reading_again.take_if(|k| *k == key);
                // The renderer has it, and it is soon let go again.
                kept.made.remove(&key);
            }
            for key in shown(t) {
                let now = at(t);
                let m = kept.made.entry(key.clone()).or_insert_with(|| Made::new(now));
                if !m.asking && kept.read_now(&key, now) {
                    kept.made.get_mut(&key).unwrap().asking = true;
                    queue.push_back(key);
                }
            }
            if busy.is_none()
                && let Some(key) = queue.pop_front()
            {
                begun.push((key.clone(), t));
                busy = Some((key, t));
            }
        }
        begun
    }

    fn numbered(k: u64) -> ImageKey {
        let mut h = [0; 32];
        h[..8].copy_from_slice(&k.to_le_bytes());
        ImageKey::File(BlobRef(pe_seams::Hash(h)), As::Opaque)
    }

    /// One shown for a moment isn't read; one that stays is, a tenth of a second later. Read again at once, it waits
    /// twice as long each time, and once it was left alone for longer than that as at first.
    #[test]
    fn an_image_is_read_once_it_stays_and_ever_later_again() {
        let (mut kept, start) = (Kept::default(), Instant::now());
        let one = |k: u64| move |_: u64| vec![numbered(k)];
        assert!(asked_for(&mut kept, start, [0, 90], 1_000_000, one(1)).is_empty());
        assert!(asked_for(&mut kept, start, [1_000, 1_090], 1_000_000, one(1)).is_empty(), "nor counted together");
        let begun = asked_for(&mut kept, start, [2_000, 60_000], 1_000_000, one(2));
        let times: Vec<u64> = begun.iter().map(|b| b.1).collect();
        assert_eq!(times[0], 2_100);
        let gaps: Vec<u64> = times.windows(2).map(|w| w[1] - w[0]).collect();
        let wanted = [200, 400, 800, 1_600, 3_200, 6_400, 10_000, 10_000];
        for (gap, wait) in gaps.iter().zip(wanted) {
            assert!((wait..wait + 50).contains(gap), "{gaps:?}");
        }
        assert!(gaps.len() >= wanted.len(), "{gaps:?}");
        // Out of sight for a moment only: it waits as long as before.
        assert!(asked_for(&mut kept, start, [65_000, 66_000], 1_000_000, one(2)).is_empty());
        let begun = asked_for(&mut kept, start, [130_000, 130_300], 1_000_000, one(2));
        assert_eq!(begun.first().map(|b| b.1), Some(130_100));
    }

    /// Where a frame takes 3 s, an image that is in each of them is read with the second. One that others are drawn between
    /// isn't, and has to wait from the start.
    #[test]
    fn an_image_is_read_however_long_a_frame_takes() {
        let (mut kept, start) = (Kept::default(), Instant::now());
        let mut frame = |n: u64, shown: &[u64]| -> Vec<bool> {
            let now = start + Duration::from_secs(3 * n);
            kept.frame += 1;
            let ask = |k: &u64| {
                kept.made.entry(numbered(*k)).or_insert_with(|| Made::new(now));
                kept.read_now(&numbered(*k), now)
            };
            shown.iter().map(ask).collect()
        };
        assert_eq!(frame(0, &[1, 2]), [false, false]);
        assert_eq!(frame(1, &[1]), [true]);
        assert_eq!(frame(2, &[3]), [false]);
        assert_eq!(frame(3, &[2, 3]), [false, true], "2 was left alone for two frames");
    }

    /// The same with a file and the frames a renderer reports.
    #[test]
    fn a_picture_is_read_where_frames_are_long() {
        let here = BlobStore::default();
        let (r, _) = take_in(&mut &png(300, 100)[..], &here).unwrap();
        let store = MeshStore::default();
        store.follow(&here);
        let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
        let key = ImageKey::File(BlobRef(pe_seams::Hash(r.hash)), As::Opaque);
        faces.frame();
        assert!(faces.image(&key, LARGEST, None).is_none());
        assert_eq!(faces.waits(&key), Waits::HeldBack);
        std::thread::sleep(LEFT + NAMED);
        faces.frame();
        assert!(faces.image(&key, LARGEST, None).is_none());
        assert_ne!(faces.waits(&key), Waits::HeldBack, "it is read with the second frame");
        let end = Instant::now() + Duration::from_secs(30);
        while faces.waits(&key) != Waits::Here {
            assert!(Instant::now() < end, "it isn't read");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The third frame comes long after that, and finds it.
        locked(&faces.kept).tidy(Instant::now() + 5 * SPARE);
        faces.frame();
        assert!(faces.image(&key, LARGEST, None).is_some(), "it was let go before the renderer could have it");
        (0..=NEXT).for_each(|_| faces.frame());
        locked(&faces.kept).tidy(Instant::now() + 5 * SPARE);
        assert_eq!(faces.waits(&key), Waits::No, "it is kept for good");
    }

    /// A slideshow of four images, 5 s each, shows every one of them soon each time round, for ten minutes: the renderer has
    /// let each go meanwhile.
    #[test]
    fn a_slideshow_goes_on_for_ever() {
        let (mut kept, start) = (Kept::default(), Instant::now());
        let begun = asked_for(&mut kept, start, [0, 600_000], 4_000_000, |t| {
            // Once it is read, the renderer has it for the rest of its turn.
            let (turn, within) = (t / 5_000, t % 5_000);
            (within < 250).then(|| numbered(turn % 4)).into_iter().collect()
        });
        for turn in 0..120 {
            let read =
                begun.iter().find(|b| b.1 / 5_000 == turn).unwrap_or_else(|| panic!("turn {turn} shows nothing"));
            assert_eq!(read.0, numbered(turn % 4));
            assert!(read.1 % 5_000 <= 200, "turn {turn}: after {} ms", read.1 % 5_000);
        }
    }

    /// A script goes round 200 pictures of 64 megapixels, each for as long as it takes to be read. The rereading leaves
    /// the thread free at least half of the time and stays within its pixels, and a new picture is read soon even so.
    #[test]
    fn pictures_read_again_and_again_leave_room_for_new_ones() {
        const BIG: u64 = 64_000_000;
        let (mut kept, start) = (Kept::default(), Instant::now());
        let round = |t: u64| vec![numbered(t / 150 % 200)];
        // All of them once, which isn't limited.
        let first = asked_for(&mut kept, start, [0, 200_000], BIG, round);
        assert!(first.iter().map(|b| &b.0).collect::<std::collections::BTreeSet<_>>().len() > 100);
        for m in kept.made.values_mut() {
            m.asking = false;
        }
        kept.reading_again = None;
        let known = kept.read.keys().cloned().collect::<Vec<_>>();
        let round = |t: u64| {
            let new = (t >= 250_000).then(|| numbered(1_000));
            let old = known[(t / 150) as usize % known.len()].clone();
            new.into_iter().chain([old]).collect()
        };
        let again = asked_for(&mut kept, start, [200_000, 300_000], BIG, round);
        let reread = again.iter().filter(|b| b.0 != numbered(1_000)).count() as u64;
        assert!((10..=65).contains(&reread), "{reread} in 100 s, of 0.64 s each");
        let new = again.iter().find(|b| b.0 == numbered(1_000)).expect("the new one is read").1;
        assert!(new - 250_000 <= 1_500, "after {} ms", new - 250_000);
    }

    /// Whatever asks for it once doesn't have it read.
    #[test]
    fn a_picture_asked_for_once_isn_t_read() {
        let here = BlobStore::default();
        let (r, _) = take_in(&mut &png(300, 100)[..], &here).unwrap();
        let store = MeshStore::default();
        store.follow(&here);
        let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
        let key = ImageKey::File(BlobRef(pe_seams::Hash(r.hash)), As::Opaque);
        assert!(faces.image(&key, LARGEST, None).is_none());
        std::thread::sleep(Duration::from_millis(300));
        assert!(locked(&faces.kept).read.is_empty());
        let end = Instant::now() + Duration::from_secs(30);
        while faces.image(&key, LARGEST, None).is_none() {
            assert!(Instant::now() < end, "it is never read");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(locked(&faces.kept).read.len(), 1);
    }

    /// The renderer wants a picture larger whose file is no longer all here, or can't be decoded any more: the thread isn't
    /// asked for it in every frame.
    #[test]
    fn a_picture_that_can_t_be_read_again_isn_t_asked_for_without_end() {
        let here = BlobStore::default();
        let (r, _) = take_in(&mut &png(300, 100)[..], &here).unwrap();
        let store = MeshStore::default();
        store.follow(&here);
        let faces = Faces::new(store.clone(), Hidden::new(crate::settings::Settings::in_memory()));
        let shown = face(Shows::Picture { file: BlobRef(pe_seams::Hash(r.hash)), both_sides: false });
        let key = key_of(&shown.shows);
        let (version, _) = until_at(&faces, &shown, 100, |i| i.full == 300);
        store.follow(&BlobStore::default());
        let larger = || faces.image(&key, 151, Some(Has { version, side: 75 }));
        let end = Instant::now() + Duration::from_secs(30);
        let looks_again = loop {
            assert!(larger().is_none());
            if let Some(t) = locked(&faces.kept).made[&key].again {
                break t;
            }
            assert!(Instant::now() < end, "it isn't looked at again");
            std::thread::sleep(Duration::from_millis(1));
        };
        larger();
        let asking = locked(&faces.kept).made[&key].asking;
        assert!(!asking || Instant::now() >= looks_again, "asked for again before its time");
        // Looked at again and again, it doesn't keep the others from growing.
        let looked_again = Instant::now() + 3 * AGAIN;
        while Instant::now() < looked_again {
            larger();
            assert_eq!(faces.waits(&key), Waits::No);
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut kept = locked(&faces.kept);
        let m = kept.made.get_mut(&key).unwrap();
        (m.bad, m.asking, m.again) = (true, false, None);
        drop(kept);
        larger();
        let m = &locked(&faces.kept).made[&key];
        assert!(!m.asking && m.again.is_none(), "asked for, though it can't be shown");
    }

    /// The card of a file that has stopped arriving is there for a second renderer too, after it was let go here.
    #[test]
    fn a_stalled_file_s_card_is_made_again_for_another_renderer() {
        let store = MeshStore::default();
        store.follow(&BlobStore::default());
        let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
        let file = BlobRef(pe_seams::Hash([1; 32]));
        let shown = face(Shows::Card { file, kind: FileKind::Other, len: 9, name: "a.txt".into(), playing: None });
        let key = key_of(&shown.shows);
        let (version, card) = until_at(&faces, &shown, LARGEST, |_| true);
        let end = Instant::now() + Duration::from_secs(30);
        while locked(&faces.kept).made[&key].image.is_some() {
            faces.frame();
            assert!(faces.image(&key, LARGEST, Some(Has { version, side: card.side() })).is_none());
            assert!(Instant::now() < end, "it is kept here too");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(until_at(&faces, &shown, LARGEST, |_| true).1, card);
    }

    /// A picture whose file is all here gets no notice; one whose file isn't does, and keeps it while the renderer takes the
    /// picture up.
    #[test]
    fn a_notice_is_made_only_when_it_is_needed() {
        let (there, here) = (BlobStore::default(), BlobStore::default());
        let (r, _) = take_in(&mut &png(300, 100)[..], &there).unwrap();
        let shown = face(Shows::Picture { file: BlobRef(pe_seams::Hash(r.hash)), both_sides: false });
        let of = |store: &BlobStore| {
            let s = MeshStore::default();
            s.follow(store);
            Faces::new(s, Hidden::new(crate::settings::Settings::in_memory()))
        };
        let faces = of(&there);
        until(&faces, &shown, |i| i.width == 300);
        assert_eq!(faces.until(&shown), None);
        assert_eq!(locked(&faces.kept).made.len(), 1, "a notice was made");
        let faces = of(&here);
        until(&faces, &shown, |_| true);
        for c in Manifest::of(&there, &r).unwrap().chunks() {
            here.put(&there.get(&c).unwrap());
        }
        here.put(&there.get(&r).unwrap());
        until(&faces, &shown, |i| i.width == 300);
        assert!(faces.until(&shown).is_some(), "its notice goes before it is there");
    }

    /// A card pressed to pause keeps the look it had, also while the renderer takes the new one up; neither another file's
    /// card stands in for it nor an older one of its own.
    #[test]
    fn a_pressed_card_never_goes_blank() {
        let here = BlobStore::default();
        let store = MeshStore::default();
        store.follow(&here);
        let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
        let card = |b: u8, playing| {
            let file = BlobRef(pe_seams::Hash([b; 32]));
            face(Shows::Card { file, kind: FileKind::Sound, len: 9, name: "song.ogg".into(), playing })
        };
        let song = |b, playing| card(b, Some(playing));
        // Its own, not one that stands in for it.
        let made = |f: &Face| {
            let end = Instant::now() + Duration::from_secs(30);
            while faces.image(&key_of(&f.shows), LARGEST, None).is_none() {
                assert!(Instant::now() < end, "its own isn't made");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        made(&card(1, None));
        made(&song(1, true));
        made(&song(3, true));
        assert_eq!(faces.until(&song(1, false)), Some(key_of(&song(1, true).shows)));
        assert_eq!(faces.until(&song(2, false)), None, "another file's");
        // The old one is still named once its own is made.
        made(&song(1, false));
        assert_eq!(faces.face(&song(1, false)), Some(key_of(&song(1, false).shows)));
        assert_eq!(faces.until(&song(1, false)), Some(key_of(&song(1, true).shows)));
    }

    /// Of a far picture only the colour is kept: its image isn't, and asking for the colour doesn't keep one in use.
    #[test]
    fn a_far_picture_is_its_average_colour() {
        let (there, here) = (BlobStore::default(), BlobStore::default());
        let f = png(300, 100);
        let (r, _) = take_in(&mut &f[..], &there).unwrap();
        let store = MeshStore::default();
        store.follow(&here);
        let hidden = Hidden::new(crate::settings::Settings::in_memory());
        let faces = Faces::new(store, hidden.clone());
        let far = face(Shows::Picture { file: BlobRef(pe_seams::Hash(r.hash)), both_sides: false });
        // Half red, half blue, in linear light.
        let right = |c: Option<[f32; 3]>| {
            c.is_some_and(|c| (c[0] - 0.5).abs() < 0.03 && c[1] < 0.01 && (c[2] - 0.5).abs() < 0.03)
        };
        assert_eq!(faces.average(&far), None, "nothing is known yet");
        for c in Manifest::of(&there, &r).unwrap().chunks() {
            here.put(&there.get(&c).unwrap());
        }
        here.put(&there.get(&r).unwrap());
        let end = Instant::now() + Duration::from_secs(30);
        while !right(faces.average(&far)) {
            assert!(Instant::now() < end, "no colour");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(locked(&faces.kept).made.is_empty(), "its image is kept");

        until(&faces, &far, |i| i.width == 300);
        let asked = |f: &Faces| locked(&f.kept).made[&key_of(&far.shows)].asked;
        let before = asked(&faces);
        std::thread::sleep(Duration::from_millis(5));
        assert!(right(faces.average(&far)) && asked(&faces) == before, "asking for the colour keeps the image");
        locked(&faces.kept).made.clear();
        assert!(right(faces.average(&far)), "the colour goes with the image");
        hidden.set(&BY, true).unwrap();
        assert_eq!(faces.average(&far), None, "its bringer hidden");
    }

    #[test]
    fn a_file_that_isn_t_a_picture_says_so() {
        let here = BlobStore::default();
        let (r, _) = store_as_it_is(b"\x89PNG\r\n\x1a\n and nonsense", &here);
        let store = MeshStore::default();
        store.follow(&here);
        let faces = Faces::new(store, Hidden::new(crate::settings::Settings::in_memory()));
        let shown = face(Shows::Picture { file: BlobRef(pe_seams::Hash(r.hash)), both_sides: false });
        let says = notice([600.0, 200.0], "This picture can't be shown", None);
        until(&faces, &shown, |i| *i == says);
    }

    /// A card is drawn again only when more of its file has come, and is as it stays once all of it has.
    #[test]
    fn a_card_follows_its_file() {
        let (there, here) = (BlobStore::default(), BlobStore::default());
        let bytes = vec![7; CHUNK as usize + 100];
        let (r, len) = take_in(&mut &bytes[..], &there).unwrap();
        let file = BlobRef(pe_seams::Hash(r.hash));
        let f = key_of(&Shows::Card { file, kind: FileKind::Other, len, name: "notes.bin".into(), playing: None });
        let look = |store: &BlobStore, had| look(&f, store, had, LARGEST, false, &mut 0);
        let Look::Part(none, 0) = look(&here, None) else { panic!("nothing is here") };
        here.put(&there.get(&r).unwrap());
        assert!(matches!(look(&here, Some(0)), Look::Same));
        let first = Manifest::of(&there, &r).unwrap().chunks().next().unwrap();
        here.put(&there.get(&first).unwrap());
        let Look::Part(most, CHUNK) = look(&here, Some(0)) else { panic!("a part is here") };
        assert_ne!(none, most, "its bar moved");
        assert!(matches!(look(&there, Some(CHUNK)), Look::Whole(_)));
    }

    #[test]
    fn sizes_read_as_people_say_them() {
        let all: Vec<_> = [0, 900, 1025, 3_565_158, 268_435_456].into_iter().map(bytes_text).collect();
        assert_eq!(all, ["0 bytes", "900 bytes", "2 KB", "3.4 MB", "256 MB"]);
    }
}
