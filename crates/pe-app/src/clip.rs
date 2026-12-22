//! Sound files played from the world (world-model.md 3.2, a clip's `Sound`): decoding one from its chunks, and following
//! the position the world gives it.
//!
//! [`Clip`] decodes a file (WAV, FLAC, MP3, Ogg Vorbis, and with the `aac` feature M4A's AAC-LC; symphonia, pure Rust)
//! at any place in it, resampled to 48 kHz stereo. [`Player`] plays whichever file and place it is told, chunk by chunk:
//! it keeps to that place by running up to 0.3 % fast or slow, and jumps, faded, when it is further off. Neither writes
//! anything the simulation reads.
//!
//! The bytes come from other players. They are only ever decoded here, on the world-sound thread, and a file that
//! can't be read, breaks off, takes too long or makes the decoder panic is silent. The decoders are safe Rust: no `unsafe`
//! code sees a file (docs/untrusted-media.md).

use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pe_world::BlobRef;
use pe_world::file::{CHUNK, MAX_FILE, Manifest};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};

/// What the player plays at.
pub const OUT_RATE: u32 = 48_000;
/// Input samples each side of an output sample the resampler weighs, at a ratio of 1 or below.
const HALF: usize = 16;
/// The resampler's kernel is tabulated at this many places between two input samples, and interpolated between them.
const PHASES: usize = 256;
/// A packet or two more than this ahead of the buffer is reached by a seek, not by decoding up to it, in seconds.
const SEEK_AHEAD: f64 = 2.0;
/// A seek aims this far before the place wanted, in seconds: a decoder's first packet after one may come short.
const PREROLL: f64 = 0.1;
/// The most packets decoded for one read: a file made of empty ones can't hold the thread.
const MAX_PACKETS: usize = 4_096;
/// The longest opening a file, and decoding for one read, may take; and finding its length by decoding all of it, where a
/// file is taken in. Many times what an honest file needs, so a busy machine doesn't silence one [I].
const LONGEST: Duration = Duration::from_secs(5);
const LONGEST_WHOLE: Duration = Duration::from_secs(60);
/// Rates and channel counts a file may have.
const RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;
const MAX_CHANNELS: usize = 8;

/// The bytes of a blob, by its hash, if this machine has them.
pub type Blobs = Arc<dyn Fn(&[u8; 32]) -> Option<Arc<[u8]>> + Send + Sync>;

/// A stereo sample.
pub type Stereo = [f32; 2];

/// Why nothing came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unheard {
    /// Part of the file isn't on this machine yet.
    NotHere,
    /// It isn't a sound file this build reads.
    Unreadable,
}

/// Where a file's bytes are.
#[derive(Clone)]
struct Source {
    chunks: Arc<[BlobRef]>,
    len: u64,
    blobs: Blobs,
    until: Until,
}

impl Source {
    /// The file from its start, its head read.
    fn reader(&self) -> Result<Box<dyn FormatReader>, Unheard> {
        let stream =
            MediaSourceStream::new(Box::new(Chunks { of: self.clone(), at: 0, held: None }), Default::default());
        symphonia::default::get_probe()
            .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
            .map_err(why)
    }
}

/// A file as the decoder reads it: from its chunks in the store.
struct Chunks {
    of: Source,
    at: u64,
    /// The chunk read last.
    held: Option<(usize, Arc<[u8]>)>,
}

/// When whoever asked for a decode gives up on it: past it every read of the file fails. Shared by a clip and its reader.
#[derive(Clone)]
struct Until(Arc<Mutex<Instant>>);

impl Until {
    fn allow(&self, long: Duration) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now() + long;
    }

    fn passed(&self) -> bool {
        Instant::now() > *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Read for Chunks {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.of.len || out.is_empty() {
            return Ok(0);
        }
        if self.of.until.passed() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let k = (self.at / CHUNK) as usize;
        if self.held.as_ref().is_none_or(|h| h.0 != k) {
            let c = &self.of.chunks[k];
            let bytes = (self.of.blobs)(&c.hash).filter(|b| b.len() as u64 == c.len);
            // `WouldBlock`, not `Interrupted`: a reader retries the latter for ever.
            self.held = Some((k, bytes.ok_or(io::ErrorKind::WouldBlock)?));
        }
        let bytes = &self.held.as_ref().expect("just read").1[(self.at % CHUNK) as usize..];
        let n = bytes.len().min(out.len());
        out[..n].copy_from_slice(&bytes[..n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Chunks {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.of.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.at.checked_add_signed(d),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl MediaSource for Chunks {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.of.len)
    }
}

/// A windowed-sinc low-pass, tabulated: weights `2 * half` input samples for an output sample between two of them.
struct Kernel {
    half: usize,
    /// `PHASES + 1` rows of `2 * half` weights, each row summing to 1.
    rows: Vec<f32>,
}

impl Kernel {
    /// For a file at `rate`: above 48 kHz it also takes away what 48 kHz can't hold, so it is longer.
    fn new(rate: u32) -> Kernel {
        let ratio = (f64::from(rate) / f64::from(OUT_RATE)).max(1.0);
        let half = (HALF as f64 * ratio).ceil() as usize;
        let cut = 0.97 / ratio;
        let mut rows = Vec::with_capacity((PHASES + 1) * 2 * half);
        for p in 0..=PHASES {
            let frac = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..2 * half)
                .map(|i| {
                    // This input sample's distance from the output's place, in input samples.
                    let x = i as f64 - (half as f64 - 1.0) - frac;
                    let w = x / half as f64;
                    if w.abs() >= 1.0 {
                        return 0.0;
                    }
                    let a = std::f64::consts::PI * x * cut;
                    let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
                    // Blackman.
                    let c = std::f64::consts::PI * w;
                    sinc * (0.42 + 0.5 * c.cos() + 0.08 * (2.0 * c).cos())
                })
                .collect();
            let sum: f64 = row.iter().sum();
            rows.extend(row.iter().map(|w| (w / sum) as f32));
        }
        Kernel { half, rows }
    }

    /// The value `frac` (0 to 1) past the middle of `around`, `2 * half` samples.
    fn at(&self, around: &[Stereo], frac: f64) -> Stereo {
        let n = 2 * self.half;
        let p = frac * PHASES as f64;
        let k = (p as usize).min(PHASES - 1);
        let t = (p - k as f64) as f32;
        let (a, b) = (&self.rows[k * n..(k + 1) * n], &self.rows[(k + 1) * n..(k + 2) * n]);
        let mut out = [0.0; 2];
        for (x, (a, b)) in around.iter().zip(a.iter().zip(b)) {
            let w = a + (b - a) * t;
            out[0] += x[0] * w;
            out[1] += x[1] * w;
        }
        out
    }
}

/// One sound file being decoded.
pub struct Clip {
    source: Source,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    base: TimeBase,
    rate: u32,
    kernel: Kernel,
    /// Decoded samples, at the file's rate, and the file's sample the first of them is.
    buf: Vec<Stereo>,
    buf_at: i64,
    scratch: Vec<f32>,
    /// The file ends where `buf` does.
    ended: bool,
}

impl Clip {
    /// The file whose manifest is `file`. Reads its head, so a file whose first chunk isn't here is [`Unheard::NotHere`].
    pub fn open(file: &[u8; 32], blobs: &Blobs) -> Result<Clip, Unheard> {
        let raw = blobs(file).ok_or(Unheard::NotHere)?;
        let m = Manifest::decode(&raw, MAX_FILE).ok_or(Unheard::Unreadable)?;
        let until = Until(Arc::new(Mutex::new(Instant::now() + LONGEST)));
        let source = Source { chunks: m.chunks().collect(), len: m.len(), blobs: blobs.clone(), until };
        guarded(|| Clip::probe(source))
    }

    fn probe(source: Source) -> Result<Clip, Unheard> {
        let format = source.reader()?;
        let track = format.default_track(TrackType::Audio).ok_or(Unheard::Unreadable)?;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or(Unheard::Unreadable)?;
        let rate = params.sample_rate.filter(|r| RATES.contains(r)).ok_or(Unheard::Unreadable)?;
        let base = track.time_base.or_else(|| TimeBase::try_from_recip(rate)).ok_or(Unheard::Unreadable)?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(why)?;
        let track = track.id;
        let (buf, scratch) = (Vec::new(), Vec::new());
        Ok(Clip {
            source,
            format,
            decoder,
            track,
            base,
            rate,
            kernel: Kernel::new(rate),
            buf,
            buf_at: 0,
            scratch,
            ended: false,
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// How long the file is, in microseconds, rounded up: from its head, or by decoding it to its end, for whoever takes a
    /// file in. The next [`Clip::read`] seeks.
    pub fn length_us(&mut self) -> Result<u64, Unheard> {
        self.source.until.allow(LONGEST_WHOLE);
        guarded(|| {
            let known = self.format.default_track(TrackType::Audio).and_then(|t| t.num_frames).filter(|&n| n > 0);
            let frames = match known {
                Some(n) => n,
                None => {
                    while !self.ended {
                        if self.source.until.passed() {
                            return Err(Unheard::Unreadable);
                        }
                        self.packet()?;
                        let n = self.buf.len();
                        self.buf.clear();
                        self.buf_at += n as i64;
                    }
                    self.buf_at.max(0) as u64
                }
            };
            Ok(u64::try_from((u128::from(frames) * 1_000_000).div_ceil(u128::from(self.rate))).unwrap_or(u64::MAX))
        })
    }

    /// Fills `out` from the file's sample `at` on, taking `step` of its samples for each of `out`'s. Silence past its
    /// ends.
    pub fn read(&mut self, at: f64, step: f64, out: &mut [Stereo]) -> Result<(), Unheard> {
        let half = self.kernel.half as i64;
        let first = at.floor() as i64 - half + 1;
        let last = (at + step * out.len() as f64).floor() as i64 + half + 1;
        self.source.until.allow(LONGEST);
        guarded(|| self.hold(first, last))?;
        let exact = step == 1.0 && at.fract() == 0.0;
        for (i, o) in out.iter_mut().enumerate() {
            let place = at + step * i as f64;
            let whole = place.floor() as i64;
            if exact {
                *o = self.sample(whole);
                continue;
            }
            let from = whole - half + 1 - self.buf_at;
            let n = 2 * half;
            *o = if from >= 0 && (from + n) as usize <= self.buf.len() {
                self.kernel.at(&self.buf[from as usize..(from + n) as usize], place.fract())
            } else {
                // At either end of the file: what lies outside is silent.
                let around: Vec<Stereo> = (0..n).map(|k| self.sample(whole - half + 1 + k)).collect();
                self.kernel.at(&around, place.fract())
            };
        }
        Ok(())
    }

    fn sample(&self, at: i64) -> Stereo {
        usize::try_from(at - self.buf_at).ok().and_then(|i| self.buf.get(i)).copied().unwrap_or_default()
    }

    /// Decodes until `buf` holds the file's samples `first..last`, as far as the file has them, and forgets those before.
    fn hold(&mut self, first: i64, last: i64) -> Result<(), Unheard> {
        let end = self.buf_at + self.buf.len() as i64;
        let from = first.max(0);
        if from < self.buf_at || from > end + (SEEK_AHEAD * f64::from(self.rate)) as i64 && !self.ended {
            self.seek(from)?;
        }
        let gone = (from - self.buf_at).clamp(0, self.buf.len() as i64);
        self.buf.drain(..gone as usize);
        self.buf_at += gone;
        for _ in 0..MAX_PACKETS {
            if self.ended || self.buf_at + self.buf.len() as i64 >= last {
                return Ok(());
            }
            if self.source.until.passed() {
                break;
            }
            self.packet()?;
            let gone = (from - self.buf_at).clamp(0, self.buf.len() as i64);
            self.buf.drain(..gone as usize);
            self.buf_at += gone;
        }
        Err(Unheard::Unreadable)
    }

    fn seek(&mut self, to: i64) -> Result<(), Unheard> {
        let secs = (to as f64 / f64::from(self.rate) - PREROLL).max(0.0);
        let time = Time::try_from_secs_f64(secs).ok_or(Unheard::Unreadable)?;
        // From its end it is opened anew: symphonia's MP4 reader (0.6.1) reads no packet after a seek back from there.
        if self.ended {
            self.format = self.source.reader()?;
        }
        self.buf.clear();
        self.ended = false;
        // Where the next packet says, whatever this seek reached.
        self.buf_at = to;
        match self.format.seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track) }) {
            Ok(_) => {}
            // Past the end, as a position in a file shorter than its row says.
            Err(symphonia::core::errors::Error::SeekError(_)) => self.ended = true,
            Err(e) => return Err(why(e)),
        }
        self.decoder.reset();
        Ok(())
    }

    /// Decodes one packet onto the end of `buf`.
    fn packet(&mut self) -> Result<(), Unheard> {
        use symphonia::core::errors::Error;
        let packet = match self.format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => {
                self.ended = true;
                return Ok(());
            }
            // Cut off mid-packet: it ends there.
            Err(Error::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                self.ended = true;
                return Ok(());
            }
            Err(e) => return Err(why(e)),
        };
        if packet.track_id != self.track {
            return Ok(());
        }
        let decoded = match self.decoder.decode(&packet) {
            Ok(d) => d,
            // One damaged packet is a gap, not the end of the song. One that breaks off inside is told as an input error,
            // though the packet is all the decoder reads.
            Err(Error::DecodeError(_) | Error::IoError(_)) => return Ok(()),
            Err(e) => return Err(why(e)),
        };
        let (n, channels) = (decoded.frames(), decoded.num_planes());
        if n == 0 {
            return Ok(());
        }
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(Unheard::Unreadable);
        }
        self.scratch.clear();
        decoded.copy_to_vec_interleaved(&mut self.scratch);
        // Its place in the file. A packet that gives fewer samples than it says (the first after a seek, whose overlap
        // is missing) gives its last ones.
        let (num, den) = (i128::from(self.base.numer.get()), i128::from(self.base.denom.get()));
        let frames = |t: i128| t * num * i128::from(self.rate) / den;
        let short = (frames(i128::from(packet.dur.get())) - n as i128).max(0);
        let at = frames(i128::from(packet.pts.get())) + short;
        if at.abs() > FARTHEST * i128::from(self.rate) {
            return Err(Unheard::Unreadable);
        }
        let at = at as i64;
        let end = self.buf_at + self.buf.len() as i64;
        let skip = if self.buf.is_empty() {
            self.buf_at = at;
            0
        } else if at > end {
            // A gap (a damaged packet): silence, up to a second of it.
            let gap = (at - end).min(i64::from(self.rate)) as usize;
            self.buf.resize(self.buf.len() + gap, [0.0; 2]);
            0
        } else {
            (end - at).min(n as i64) as usize
        };
        for s in self.scratch.chunks_exact(channels).skip(skip) {
            // The first two channels; a mono file in both ears.
            let (l, r) = (s[0], s[channels.min(2) - 1]);
            self.buf.push([l, r].map(|x| if x.is_finite() { x } else { 0.0 }));
        }
        Ok(())
    }
}

/// The farthest place in a file a packet may give, in seconds: 30 days.
const FARTHEST: i128 = 30 * 86_400;

/// Symphonia's error as ours: a chunk that isn't here comes back as our own `WouldBlock`.
fn why(e: symphonia::core::errors::Error) -> Unheard {
    match e {
        symphonia::core::errors::Error::IoError(e) if e.kind() == io::ErrorKind::WouldBlock => Unheard::NotHere,
        _ => Unheard::Unreadable,
    }
}

/// Runs a decoder on bytes another player chose: its panic is an unreadable file, not this thread's end.
fn guarded<T>(f: impl FnOnce() -> Result<T, Unheard>) -> Result<T, Unheard> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(Unheard::Unreadable))
}

/// How far a player may be off the world's place before it leans towards it, and how near it stops, in seconds.
const LEAN: f64 = 0.030;
const LEAN_DONE: f64 = 0.005;
/// Further off than this, it jumps.
const JUMP: f64 = 0.250;
/// How fast or slow it leans.
const LEAN_RATE: f64 = 0.003;
/// How long it waits to try again for bytes that aren't here.
const RETRY: Duration = Duration::from_secs(1);

/// Plays what the world says is playing: a file and a place in it, told before each chunk.
#[derive(Default)]
pub struct Player {
    file: Option<[u8; 32]>,
    clip: Option<Clip>,
    /// The file is one it can't play, or not before then.
    never: bool,
    not_before: Option<Instant>,
    /// Its place, in the file's samples: the next one it plays.
    at: f64,
    leaning: bool,
    /// The level the last chunk ended at, 0 or 1: a start, a stop and each side of a jump are a chunk's fade.
    level: f32,
}

impl Player {
    /// Whether anything it plays is still to fade out.
    pub fn sounding(&self) -> bool {
        self.level > 0.0
    }

    /// The next chunk into `out`: file `want.0` at `want.1` seconds into it, or silence. `now` paces the retries.
    pub fn fill(&mut self, want: Option<([u8; 32], f64)>, blobs: &Blobs, now: Instant, out: &mut [Stereo]) {
        out.fill([0.0; 2]);
        let same = want.is_some_and(|(f, _)| self.file == Some(f));
        let off = match (want, &self.clip) {
            (Some((_, secs)), Some(c)) if same => secs - self.at / f64::from(c.rate()),
            _ => f64::INFINITY,
        };
        // Another file, another place or none: what plays now fades out over this chunk, and the next one starts there.
        if off.abs() > JUMP {
            if self.level > 0.0 {
                self.play(1.0, 0.0, out);
                return;
            }
            let Some((file, secs)) = want else {
                *self = Player::default();
                return;
            };
            if !same {
                *self = Player { file: Some(file), ..Player::default() };
            }
            if self.clip.is_none() && !self.open(&file, blobs, now) {
                return;
            }
            let rate = f64::from(self.clip.as_ref().expect("open").rate());
            (self.at, self.leaning) = ((secs * rate).round(), false);
            self.play(1.0, 1.0, out);
            return;
        }
        self.leaning = off.abs() > if self.leaning { LEAN_DONE } else { LEAN };
        let lean = if self.leaning { LEAN_RATE.copysign(off) } else { 0.0 };
        self.play(1.0 + lean, 1.0, out);
    }

    /// Opens the file, unless it can't be played or it's too soon to try again.
    fn open(&mut self, file: &[u8; 32], blobs: &Blobs, now: Instant) -> bool {
        if self.never || self.not_before.is_some_and(|t| now < t) {
            return false;
        }
        match Clip::open(file, blobs) {
            Ok(c) => self.clip = Some(c),
            Err(e) => self.failed(e, now),
        }
        self.clip.is_some()
    }

    fn failed(&mut self, e: Unheard, now: Instant) {
        self.clip = None;
        self.never = e == Unheard::Unreadable;
        self.not_before = Some(now + RETRY);
    }

    /// Plays on at `speed`, from the last chunk's level to `level`.
    fn play(&mut self, speed: f64, level: f32, out: &mut [Stereo]) {
        let Some(clip) = &mut self.clip else {
            self.level = 0.0;
            return;
        };
        let step = speed * f64::from(clip.rate()) / f64::from(OUT_RATE);
        if let Err(e) = clip.read(self.at, step, out) {
            // Mid-song: silent from here, a click at worst, until its bytes come.
            out.fill([0.0; 2]);
            self.level = 0.0;
            self.failed(e, Instant::now());
            return;
        }
        self.at += step * out.len() as f64;
        let (from, by) = (self.level, (level - self.level) / out.len() as f32);
        if by != 0.0 || from != 1.0 {
            for (i, s) in out.iter_mut().enumerate() {
                let g = from + by * (i + 1) as f32;
                *s = s.map(|x| x * g);
            }
        }
        self.level = level;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_world::BlobStore;
    use pe_world::file::take_in;

    /// A 16-bit WAV of `n` frames at `rate`, whose left is `f(seconds)` and right its negative.
    fn wav(rate: u32, n: usize, f: impl Fn(f64) -> f64) -> Vec<u8> {
        let data = 4 * n as u32;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(4 * rate).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data.to_le_bytes());
        for i in 0..n {
            let x = (f(i as f64 / f64::from(rate)) * 32_767.0).round() as i16;
            b.extend_from_slice(&x.to_le_bytes());
            b.extend_from_slice(&(-x).to_le_bytes());
        }
        b
    }

    fn tone(hz: f64) -> impl Fn(f64) -> f64 {
        move |t| 0.5 * (std::f64::consts::TAU * hz * t).sin()
    }

    fn stored(bytes: &[u8]) -> ([u8; 32], Blobs, BlobStore) {
        let store = BlobStore::default();
        let (r, _) = take_in(&mut &bytes[..], &store).expect("taken in");
        let s = store.clone();
        (r.hash, Arc::new(move |h| s.get_by_hash(h)), store)
    }

    /// The largest difference from `f` over `out`, which starts at `secs`.
    fn error(out: &[Stereo], secs: f64, f: impl Fn(f64) -> f64) -> f64 {
        let at = |i: usize| f(secs + i as f64 / f64::from(OUT_RATE));
        out.iter()
            .enumerate()
            .map(|(i, s)| (f64::from(s[0]) - at(i)).abs().max((f64::from(s[1]) + at(i)).abs()))
            .fold(0.0, f64::max)
    }

    #[test]
    fn a_clip_reads_any_place_in_any_order_across_its_chunks() {
        // 10 s at 48 kHz is 1.9 MB: two chunks.
        let (file, blobs, _) = stored(&wav(48_000, 480_000, tone(440.0)));
        let mut c = Clip::open(&file, &blobs).expect("a sound file");
        assert_eq!((c.rate(), c.length_us()), (48_000, Ok(10_000_000)));
        let mut out = vec![[0.0; 2]; 4_096];
        for at in [0.0, 4_096.0, 300_000.0, 270_000.0, 1_000.0, 475_000.0] {
            c.read(at, 1.0, &mut out).expect("read");
            let e = error(&out, at / 48_000.0, tone(440.0));
            assert!(e < 1e-4, "at {at}: off by {e}");
        }
        c.read(479_000.0, 1.0, &mut out).expect("read over its end");
        assert!(error(&out[..1_000], 479_000.0 / 48_000.0, tone(440.0)) < 1e-4);
        assert!(out[1_000..].iter().all(|s| *s == [0.0; 2]), "silent past it");
    }

    /// A song heard to its end plays again, the same, from its start and from its middle: every kind of file.
    #[test]
    fn a_clip_plays_again_after_its_end() {
        let files: [(&str, &[u8]); 4] = [
            ("flac", include_bytes!("../testdata/tone.flac")),
            ("mp3", include_bytes!("../testdata/tone.mp3")),
            ("ogg", include_bytes!("../testdata/tone.ogg")),
            ("m4a", include_bytes!("../testdata/tone.m4a")),
        ];
        for (name, bytes) in files.into_iter().filter(|f| f.0 != "m4a" || cfg!(feature = "aac")) {
            let (file, blobs, _) = stored(bytes);
            let mut c = Clip::open(&file, &blobs).expect(name);
            let n = (c.length_us().expect(name) as f64 / 1e6 * f64::from(c.rate())) as usize;
            // Its length may have been found by decoding it all, so this may already be a second time through.
            let mut whole = vec![[0.0; 2]; n + 4_096];
            c.read(0.0, 1.0, &mut whole).expect(name);
            for from in [0, n / 2, 0] {
                let mut again = vec![[0.0; 2]; whole.len() - from];
                c.read(from as f64, 1.0, &mut again).unwrap_or_else(|e| panic!("{name} again from {from}: {e:?}"));
                let off = again.iter().zip(&whole[from..]).map(|(a, b)| (a[0] - b[0]).abs()).fold(0f32, f32::max);
                // AAC leaves some bands to the decoder to fill with noise, which is new each time.
                let most = if name == "m4a" { 5e-3 } else { 1e-3 };
                assert!(off < most, "{name} from {from}: off by {off}");
            }
        }
    }

    /// Other rates come out at 48 kHz, and nothing a 96 kHz file holds above 24 kHz folds back into hearing.
    #[test]
    fn a_clip_at_another_rate_is_resampled() {
        for rate in [44_100, 22_050, 96_000] {
            let (file, blobs, _) = stored(&wav(rate, 2 * rate as usize, tone(1_000.0)));
            let mut c = Clip::open(&file, &blobs).expect("a sound file");
            let mut out = vec![[0.0; 2]; 8_192];
            c.read(f64::from(rate) / 2.0, f64::from(rate) / 48_000.0, &mut out).expect("read");
            let e = error(&out, 0.5, tone(1_000.0));
            assert!(e < 2e-3, "{rate} Hz: off by {e}");
        }
        let (file, blobs, _) = stored(&wav(96_000, 96_000, tone(30_000.0)));
        let mut c = Clip::open(&file, &blobs).expect("a sound file");
        let mut out = vec![[0.0; 2]; 8_192];
        c.read(10_000.0, 2.0, &mut out).expect("read");
        let loudest = out.iter().map(|s| s[0].abs()).fold(0f32, f32::max);
        assert!(loudest < 0.005, "30 kHz comes back at {loudest}");
    }

    #[test]
    fn bytes_that_are_no_sound_are_unreadable_and_missing_ones_only_late() {
        let (file, blobs, _) = stored(&vec![7; 5_000]);
        assert_eq!(Clip::open(&file, &blobs).err(), Some(Unheard::Unreadable));
        let mut cut = wav(48_000, 48_000, tone(440.0));
        cut.truncate(20);
        let (file, blobs, _) = stored(&cut);
        assert_eq!(Clip::open(&file, &blobs).err(), Some(Unheard::Unreadable));

        let song = wav(48_000, 480_000, tone(440.0));
        let (file, all, full) = stored(&song);
        let second = Manifest::decode(&all(&file).unwrap(), MAX_FILE).unwrap().chunks().nth(1).unwrap();
        let here = BlobStore::default();
        let s = here.clone();
        let blobs: Blobs = Arc::new(move |h| s.get_by_hash(h));
        assert_eq!(Clip::open(&file, &blobs).err(), Some(Unheard::NotHere), "not even its manifest");
        for r in Manifest::decode(&all(&file).unwrap(), MAX_FILE).unwrap().chunks().filter(|c| *c != second) {
            here.put(&full.get(&r).unwrap());
        }
        here.put(&all(&file).unwrap());
        let mut c = Clip::open(&file, &blobs).expect("its first chunk is here");
        let mut out = vec![[0.0; 2]; 512];
        assert_eq!(c.read(0.0, 1.0, &mut out), Ok(()));
        assert_eq!(c.read(400_000.0, 1.0, &mut out), Err(Unheard::NotHere));
        here.put(&full.get(&second).unwrap());
        let mut c = Clip::open(&file, &blobs).expect("again");
        assert_eq!(c.read(400_000.0, 1.0, &mut out), Ok(()));
        assert!(error(&out, 400_000.0 / 48_000.0, tone(440.0)) < 1e-4);
    }

    const CHUNK_FRAMES: usize = 256;

    /// Plays `n` chunks, `want` saying where the world is at each chunk's start.
    fn run(p: &mut Player, blobs: &Blobs, n: usize, want: impl Fn(f64) -> Option<([u8; 32], f64)>) -> Vec<Stereo> {
        let (now, mut all) = (Instant::now(), Vec::new());
        for k in 0..n {
            let mut out = [[0.0; 2]; CHUNK_FRAMES];
            p.fill(want(k as f64 * CHUNK_FRAMES as f64 / 48_000.0), blobs, now, &mut out);
            all.extend_from_slice(&out);
        }
        all
    }

    fn biggest_step(out: &[Stereo]) -> f32 {
        out.windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0, f32::max)
    }

    /// In step it plays the file's own samples; a skip, a pause and a start are each faded, never a click.
    #[test]
    fn a_player_plays_where_the_world_says_and_never_clicks() {
        let (file, blobs, _) = stored(&wav(48_000, 480_000, tone(440.0)));
        let mut p = Player::default();
        let out = run(&mut p, &blobs, 100, |t| Some((file, 3.0 + t)));
        assert!(error(&out[CHUNK_FRAMES..], 3.0 + CHUNK_FRAMES as f64 / 48_000.0, tone(440.0)) < 1e-4);
        let tone_step = 0.5 * std::f32::consts::TAU * 440.0 / 48_000.0;
        assert!(biggest_step(&out) <= tone_step * 1.05, "the start");
        // A skip to 7 s, then a pause.
        let out = run(&mut p, &blobs, 100, |t| Some((file, 7.0 + t)));
        assert!(biggest_step(&out) <= tone_step * 1.2, "the skip: {}", biggest_step(&out));
        let from = 10 * CHUNK_FRAMES;
        let off = error(&out[from..], 7.0 + from as f64 / 48_000.0, tone(440.0));
        assert!(off < 0.5 * (std::f64::consts::TAU * 440.0 * LEAN), "it is there within the lean: {off}");
        let out = run(&mut p, &blobs, 4, |_| None);
        assert!(biggest_step(&out) <= tone_step * 1.2 && out[CHUNK_FRAMES..].iter().all(|s| *s == [0.0; 2]));
        assert!(!p.sounding());
    }

    /// 100 ms behind the world, it catches up by running a little fast, without a jump; then it runs even again.
    #[test]
    fn a_player_a_little_behind_leans_until_it_is_there() {
        let (file, blobs, _) = stored(&wav(48_000, 48_000 * 60, tone(440.0)));
        let mut p = Player::default();
        run(&mut p, &blobs, 10, |t| Some((file, 1.0 + t)));
        let start = p.at / 48_000.0;
        let chunk = CHUNK_FRAMES as f64 / 48_000.0;
        let n = (40.0 / chunk) as usize;
        let world = |t: f64| Some((file, start + 0.1 + t));
        let out = run(&mut p, &blobs, n, world);
        let off = start + 0.1 + n as f64 * chunk - p.at / 48_000.0;
        assert!(off.abs() <= LEAN, "{off} s off after 40 s");
        assert!(!p.leaning, "even again");
        assert!(biggest_step(&out) <= 0.5 * std::f32::consts::TAU * 440.0 / 48_000.0 * 1.05);
    }

    /// A file that isn't here yet is silent and tried again after a second; one that is no sound is never tried again.
    #[test]
    fn a_player_waits_for_bytes_and_gives_up_on_junk() {
        let song = wav(48_000, 48_000, tone(440.0));
        let (file, all, _) = stored(&song);
        let here = BlobStore::default();
        let s = here.clone();
        let blobs: Blobs = Arc::new(move |h| s.get_by_hash(h));
        let mut p = Player::default();
        let now = Instant::now();
        let mut out = [[0.0; 2]; CHUNK_FRAMES];
        p.fill(Some((file, 0.1)), &blobs, now, &mut out);
        assert!(!p.sounding() && !p.never);
        take_in(&mut &song[..], &here).unwrap();
        p.fill(Some((file, 0.2)), &blobs, now, &mut out);
        assert!(!p.sounding(), "too soon to look again");
        p.fill(Some((file, 0.3)), &blobs, now + RETRY, &mut out);
        assert!(p.sounding());
        drop(all);
        let (junk, blobs, _) = stored(&vec![7; 5_000]);
        let mut p = Player::default();
        p.fill(Some((junk, 0.0)), &blobs, now, &mut out);
        assert!(p.never);
        p.fill(Some((junk, 5.0)), &blobs, now + 9 * RETRY, &mut out);
        assert!(!p.sounding());
    }
}
