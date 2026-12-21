//! The voice thread (AV1; voice-design.md 0, 2, 5): the mic's cpal input stream, the capture chain and encoder, the
//! remote speakers' jitter buffers and decoders, and the slots the audio callback plays them from.
//!
//! It runs for the whole process, across sessions (session.rs): each networked session hands it that session's
//! `VoiceEnd` at its start and takes it back at its stop, and the mic is open only while it holds one.
//!
//! It never touches the simulation thread or its locks (@engine-architect): voice arrives and leaves through pe-net's
//! `VoiceEnd`, settings come from the local store (read when its generation changes), and the callback is reached
//! only through rings, atomics and a bounded channel (voicemix.rs). Voice is presentation, never simulation input;
//! the mic is outside data that no shared logic ever reads.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use pe_app::session::SharedVoiceEnd;
use pe_app::settings::{SettingValue, Settings, player_key};
use pe_net::core::VoiceReceived;
use pe_net::thread::VoiceEnd;
use pe_net::voice_tier::VoiceTier;
use pe_seams::MemberKey;
use pe_voice::capture::{Capture, Denoise, Rnnoise};
use pe_voice::packet::{Bundler, EPOCHS, MAX_OPUS, Source, Tier, VoicePacket};
use pe_voice::ring::{Consumer, Producer, ring};
use pe_voice::speaker::{Decode, Produced, Speaker};
use pe_voice::{FRAME_SAMPLES, RATE};

use super::VoiceSink;
use super::opus::{Decoder, Encoder, Libopus};
use super::voicemix::{Heard, Level, SlotMsg, VOICE_SLOTS};

/// How often the thread wakes.
const TICK: Duration = Duration::from_millis(5);
/// PCM kept ready ahead of the callback per speaker: two frames (40 ms).
const AHEAD: usize = 2 * FRAME_SAMPLES;
/// Each speaker's PCM ring, and the mic's: half a second.
const RING: usize = RATE as usize / 2;
/// A speaker silent this long gives up its slot.
const IDLE_RELEASE: Duration = Duration::from_secs(2);
/// A speaker's voice may still leak from the speakers into the mic this long after its last frame went to the callback:
/// the ring ahead of it, the device's buffer and the room.
const LEAK_TAIL: Duration = Duration::from_millis(300);
/// A remote without a slot and silent this long is dropped with its decoder and jitter buffer (a member who left).
const FORGET_AFTER: Duration = Duration::from_secs(60);
/// How often the voice line goes to the log.
const REPORT_EVERY: Duration = Duration::from_secs(30);

/// What the voice thread reaches outside itself: the codec, the mic and a session's voice end. [`Live`] is libopus,
/// cpal and pe-net; the tests put a fake in its place, so the thread's own logic runs without a device or a library.
trait Io {
    type Enc: Encode;
    type Dec: Decode;
    type Den: Suppress;
    type End: Link;
    fn version(&self) -> &str;
    /// The normal tier's encoder and the low tier's.
    fn encoders(&self) -> Result<(Self::Enc, Self::Enc), String>;
    fn decoder(&self) -> Result<Self::Dec, String>;
    fn suppressor(&self) -> Self::Den;
    fn open_mic(&mut self, device: Option<SettingValue>) -> Result<Mic, String>;
}

trait Encode {
    fn encode(&mut self, pcm: &[f32; FRAME_SAMPLES], out: &mut [u8; MAX_OPUS]) -> Option<usize>;
}

/// The capture chain's noise suppressor, with its `voice.noise_suppression` switch.
trait Suppress: Denoise {
    fn set_clean(&mut self, clean: bool);
}

/// A session's voice end (pe-net's [`VoiceEnd`]).
trait Link {
    fn send(&mut self, tier: VoiceTier, bytes: Bytes) -> bool;
    fn poll(&mut self) -> Option<VoiceReceived>;
    fn dropped_out(&self) -> u64;
    fn dropped_in(&self) -> u64;
}

/// The running process's [`Io`]: libopus, cpal's default host and pe-net.
struct Live {
    opus: Libopus,
}

impl Io for Live {
    type Enc = Encoder;
    type Dec = Decoder;
    type Den = Rnnoise;
    type End = VoiceEnd;

    fn version(&self) -> &str {
        self.opus.version()
    }

    fn encoders(&self) -> Result<(Encoder, Encoder), String> {
        Ok((self.opus.encoder(Tier::Normal)?, self.opus.encoder(Tier::Low)?))
    }

    fn decoder(&self) -> Result<Decoder, String> {
        self.opus.decoder()
    }

    fn suppressor(&self) -> Rnnoise {
        Rnnoise::default()
    }

    fn open_mic(&mut self, device: Option<SettingValue>) -> Result<Mic, String> {
        open_mic(device)
    }
}

impl Encode for Encoder {
    fn encode(&mut self, pcm: &[f32; FRAME_SAMPLES], out: &mut [u8; MAX_OPUS]) -> Option<usize> {
        Encoder::encode(self, pcm, out)
    }
}

impl Suppress for Rnnoise {
    fn set_clean(&mut self, clean: bool) {
        self.clean = clean;
    }
}

impl Link for VoiceEnd {
    fn send(&mut self, tier: VoiceTier, bytes: Bytes) -> bool {
        VoiceEnd::send(self, tier, bytes)
    }

    fn poll(&mut self) -> Option<VoiceReceived> {
        VoiceEnd::poll(self)
    }

    fn dropped_out(&self) -> u64 {
        self.dropped_out
    }

    fn dropped_in(&self) -> u64 {
        VoiceEnd::dropped_in(self)
    }
}

/// Starts voice on `trial`'s mixer: libopus from `PE_LIBOPUS_LIB` or beside the executable (pinned, opus.rs). `None`,
/// with a line in the log, when there is no library or the bus was taken; the sessions run on without voice.
pub(crate) fn start(trial: &mut super::AudioTrial, settings: Settings) -> Option<Voice> {
    let name = if cfg!(windows) { "opus.dll" } else { "libopus.so.0" };
    let path = std::env::var_os("PE_LIBOPUS_LIB")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok().map(|e| e.with_file_name(name)))?;
    let opus = match Libopus::open(&path) {
        Ok(o) => o,
        Err(e) => {
            pe_app::err!("voice: off ({e})");
            return None;
        }
    };
    let sink = trial.voice_sink()?;
    match Voice::start(opus, sink, settings) {
        Ok(v) => Some(v),
        Err(e) => {
            pe_app::err!("voice: off (the thread did not start: {e})");
            None
        }
    }
}

/// The running voice thread; dropping it stops the thread and the mic.
pub(crate) struct Voice {
    stop: Arc<AtomicBool>,
    ends: Sender<Option<SharedVoiceEnd>>,
    thread: Option<JoinHandle<()>>,
}

impl Voice {
    pub(crate) fn start(opus: Libopus, sink: VoiceSink, settings: Settings) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (ends, ends_rx) = channel();
        let thread = std::thread::Builder::new().name("pe-voice".into()).spawn(move || {
            let mut state = State::new(Live { opus }, ends_rx, sink, settings);
            while !flag.load(Ordering::Relaxed) {
                state.tick();
                std::thread::sleep(TICK);
            }
            state.report();
        })?;
        Ok(Self { stop, ends, thread: Some(thread) })
    }

    /// What each session calls with its voice end at its start, and with `None` at its stop (session.rs).
    pub(crate) fn attacher(&self) -> pe_app::session::VoiceAttach {
        let ends = self.ends.clone();
        Arc::new(move |end| {
            let _ = ends.send(end);
        })
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Remote<D: Decode> {
    speaker: Speaker<D>,
    slot: Option<usize>,
    pcm: Option<Producer>,
    level: Arc<Level>,
    /// What its level had summed up to at the last log line.
    heard: Heard,
    last_audio: Instant,
    /// The last packet from this member; a remote silent for `FORGET_AFTER` without a slot is dropped.
    last_heard: Instant,
    /// It wanted a slot while all were taken: what its buffer holds by then is stale.
    waited: bool,
}

struct Mic {
    /// The cpal stream, built on this thread and kept here: cpal's streams aren't `Send` on every host. Dropping it
    /// closes the mic.
    _stream: Box<dyn std::any::Any>,
    samples: Consumer,
    rate: u32,
}

/// A session's voice end as the thread holds it: shared with that session.
type Shared<E> = Arc<Mutex<E>>;

/// The level of what the mic sent since the last log line, after the capture chain.
#[derive(Default)]
struct SentLevel {
    samples: u64,
    sum: f64,
    peak: f32,
}

impl SentLevel {
    fn note(&mut self, pcm: &[f32]) {
        self.samples += pcm.len() as u64;
        self.sum += pcm.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>();
        self.peak = pcm.iter().fold(self.peak, |m, x| m.max(x.abs()));
    }

    /// RMS and peak, in dBFS; `None` when nothing was sent.
    fn dbfs(&self) -> Option<(f64, f64)> {
        let rms = (self.samples > 0).then(|| self.sum / self.samples as f64)?;
        Some((10.0 * rms.max(1e-12).log10(), 20.0 * f64::from(self.peak).max(1e-6).log10()))
    }
}

struct State<I: Io> {
    io: I,
    /// The running session's voice end; `None` between sessions and in a world alone.
    /// The present session's end, shared with that session (it keeps it while it runs, and hands it over again when
    /// this machine travels back to it).
    end: Option<Shared<I::End>>,
    ends: Receiver<Option<Shared<I::End>>>,
    /// Slots of the last session's speakers, still to be released on the bus.
    releasing: Vec<usize>,
    sink: VoiceSink,
    settings: Settings,
    seen: u64,
    start: Instant,
    mic: Option<Mic>,
    mic_wanted: bool,
    capture: Capture<I::Den>,
    /// The normal tier's encoder and the low tier's, run on the same frames (pe-net picks one per link).
    encoder: Option<(I::Enc, I::Enc)>,
    bundler: Bundler,
    epoch: u8,
    resample: Resample,
    scratch: Vec<f32>,
    mono: Vec<f32>,
    remotes: BTreeMap<MemberKey, Remote<I::Dec>>,
    free: Vec<usize>,
    frame: Box<[f32; FRAME_SAMPLES]>,
    packet: Box<[u8; MAX_OPUS]>,
    wire: Vec<u8>,
    last_report: Instant,
    sent: u64,
    sent_level: SentLevel,
    received: u64,
    mic_errors: u64,
}

impl<I: Io> State<I> {
    fn new(io: I, ends: Receiver<Option<Shared<I::End>>>, sink: VoiceSink, settings: Settings) -> Self {
        let now = Instant::now();
        let capture = Capture::new(io.suppressor());
        Self {
            io,
            end: None,
            ends,
            releasing: Vec::with_capacity(VOICE_SLOTS),
            sink,
            settings,
            seen: u64::MAX,
            start: now,
            mic: None,
            mic_wanted: true,
            capture,
            encoder: None,
            bundler: Bundler::default(),
            epoch: 0,
            resample: Resample::new(RATE),
            scratch: Vec::with_capacity(RING),
            mono: Vec::with_capacity(RING),
            remotes: BTreeMap::new(),
            free: (0..VOICE_SLOTS).rev().collect(),
            frame: Box::new([0.0; FRAME_SAMPLES]),
            packet: Box::new([0; MAX_OPUS]),
            wire: Vec::with_capacity(pe_voice::packet::MAX_PACKET),
            last_report: now,
            sent: 0,
            sent_level: SentLevel::default(),
            received: 0,
            mic_errors: 0,
        }
    }

    fn now_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn tick(&mut self) {
        while self.sink.returns.try_recv().is_ok() {} // released slots, freed here
        while let Ok(end) = self.ends.try_recv() {
            self.switch(end);
        }
        let (slots, free) = (&self.sink.slots, &mut self.free);
        self.releasing.retain(|&slot| {
            let sent = slots.try_send(SlotMsg::Release { slot }).is_ok();
            if sent {
                free.push(slot);
            }
            !sent
        });
        self.read_settings();
        self.run_mic();
        self.take_voice();
        self.play();
        if self.last_report.elapsed() >= REPORT_EVERY {
            self.report();
            self.last_report = Instant::now();
        }
    }

    /// A session handed over its end, or took it back: the last session's speakers go, with their slots.
    fn switch(&mut self, end: Option<Shared<I::End>>) {
        if self.end.is_some() {
            self.report();
        }
        for remote in std::mem::take(&mut self.remotes).into_values() {
            if let Some(slot) = remote.slot {
                self.releasing.push(slot);
            }
        }
        // An end handed over again after a Travel (B2) held what arrived while its domain wasn't present: seconds old,
        // so it is dropped, not played now (@neon-reviewer).
        if let Some(e) = &end {
            let mut e = e.lock().unwrap_or_else(|e| e.into_inner());
            while e.poll().is_some() {}
        }
        // A travel hands over `None`, then the new domain's end, in one tick, so `run_mic` never sees the mic unwanted
        // and doesn't reopen it. What was said before the travel (queued in the mic, part of a frame in the capture
        // chain, held in the bundler) was for the last domain's audience only: it goes to nobody.
        if end.is_some()
            && let Some(rate) = self.mic.as_ref().map(|m| {
                m.samples.clear();
                m.rate
            })
        {
            self.restart_outgoing(rate);
        }
        self.end = end;
    }

    fn read_settings(&mut self) {
        let generation = self.settings.generation();
        if generation == self.seen {
            return;
        }
        self.seen = generation;
        let s = &self.settings;
        self.mic_wanted = s.get_bool("voice.mic").unwrap_or(true);
        self.capture.set_gain_db(s.get_int("voice.mic_gain_db").unwrap_or(0) as f32);
        self.capture.set_auto_gain(s.get_bool("voice.auto_gain").unwrap_or(true));
        self.capture.denoise_mut().set_clean(s.get_bool("voice.noise_suppression").unwrap_or(true));
        let bus = s.get_int("voice.volume").unwrap_or(100) as f32 / 100.0;
        self.sink.bus_gain.store(bus.to_bits(), Ordering::Relaxed);
        for (member, remote) in &self.remotes {
            remote.level.set_gain(player_gain(s, member));
        }
    }

    /// The mic: open while `voice.mic` is on and a session holds voice, closed (the OS's mic light off) otherwise. Each
    /// opening is a new epoch, so receivers start a new talkspurt.
    fn run_mic(&mut self) {
        match (self.mic_wanted && self.end.is_some(), self.mic.is_some()) {
            (true, false) => match self.io.open_mic(self.settings.get("voice.input_device")) {
                Ok(mic) => {
                    self.restart_outgoing(mic.rate);
                    self.mic = Some(mic);
                }
                Err(e) => {
                    self.mic_errors += 1;
                    if self.mic_errors == 1 {
                        pe_app::err!("voice: no microphone ({e}); voice receives only");
                    }
                    self.mic_wanted = false;
                }
            },
            (false, true) => self.mic = None,
            _ => {}
        }
        let others = self.others_playing();
        let Some(mic) = &self.mic else { return };
        self.scratch.resize(mic.samples.len(), 0.0);
        let n = mic.samples.pop(&mut self.scratch);
        self.scratch.truncate(n);
        // The callback already mixed down to mono; resample to 48 kHz if the device runs at another rate.
        self.mono.clear();
        self.resample.run(&self.scratch, &mut self.mono);
        let (epoch, encoder, bundler, packet, wire, end, sent, level) = (
            self.epoch,
            &mut self.encoder,
            &mut self.bundler,
            &mut self.packet,
            &mut self.wire,
            &mut self.end,
            &mut self.sent,
            &mut self.sent_level,
        );
        let (Some((normal, low)), Some(end)) = (encoder, end) else { return };
        let mut end = end.lock().unwrap_or_else(|e| e.into_inner());
        self.capture.set_others_playing(others);
        self.capture.push(&self.mono, |frame| {
            level.note(frame.pcm);
            // Both tiers' encodings of every frame; pe-net hands each link only its own tier's (voice_tier.rs).
            if let Some(len) = normal.encode(frame.pcm, packet) {
                wire.clear();
                VoicePacket::new(Source::Mic, epoch, frame.index, Tier::Normal, &[&packet[..len]]).write(wire);
                if end.send(VoiceTier::Normal, Bytes::copy_from_slice(wire)) {
                    *sent += 1;
                }
            }
            if let Some(len) = low.encode(frame.pcm, packet) {
                bundler.push(Source::Mic, epoch, frame.index, &packet[..len], |b| {
                    if end.send(VoiceTier::Low, Bytes::copy_from_slice(b)) {
                        *sent += 1;
                    }
                });
            }
        });
        // The frame after those held passed with the gate closed: send them now, not at the next talkspurt.
        bundler.flush(Source::Mic, epoch, self.capture.next_index(), |b| {
            if end.send(VoiceTier::Low, Bytes::copy_from_slice(b)) {
                *sent += 1;
            }
        });
    }

    /// Whether another player's voice is playing here, audibly: the headset's speakers may leak it into the mic.
    fn others_playing(&self) -> bool {
        f32::from_bits(self.sink.bus_gain.load(Ordering::Relaxed)) > 0.0
            && self
                .remotes
                .values()
                .any(|r| r.slot.is_some() && r.last_audio.elapsed() < LEAK_TAIL && r.level.audible())
    }

    /// The outgoing side starts over as a new stream: a new epoch (receivers start a new talkspurt), a fresh
    /// resampler, capture chain and encoders, and nothing held in the bundler. At each opening of the mic, and when the
    /// session's end changes with the mic open.
    fn restart_outgoing(&mut self, rate: u32) {
        self.resample = Resample::new(rate);
        let mut capture = Capture::new(self.io.suppressor());
        capture.keep_auto_gain(&self.capture); // the same voice at the same mic: nothing to learn again
        self.capture = capture;
        self.seen = u64::MAX; // re-apply gain and push-to-talk to the new chain
        self.epoch = (self.epoch + 1) % EPOCHS;
        self.encoder = self.io.encoders().map_err(|e| pe_app::err!("voice: {e}")).ok();
        self.bundler.clear();
    }

    fn take_voice(&mut self) {
        let now = self.now_ns();
        let Some(end) = self.end.clone() else { return };
        let mut end = end.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(v) = end.poll() {
            self.received += 1;
            if !self.remotes.contains_key(&v.from) {
                let Ok(decoder) = self.io.decoder() else { continue };
                let level = Arc::new(Level::new(player_gain(&self.settings, &v.from)));
                let remote = Remote {
                    speaker: Speaker::new(now, Source::Mic, decoder),
                    slot: None,
                    pcm: None,
                    level,
                    heard: Heard::default(),
                    last_audio: Instant::now(),
                    last_heard: Instant::now(),
                    waited: false,
                };
                self.remotes.insert(v.from, remote);
            }
            let remote = self.remotes.get_mut(&v.from).expect("inserted above");
            remote.last_heard = Instant::now();
            let _ = remote.speaker.receive(now, &v.bytes);
        }
        self.remotes.retain(|_, r| r.slot.is_some() || r.last_heard.elapsed() < FORGET_AFTER);
    }

    /// Keeps each speaker's ring `AHEAD` ahead of the callback, and assigns and releases slots.
    fn play(&mut self) {
        let now = self.now_ns();
        for (member, remote) in &mut self.remotes {
            if remote.slot.is_none() && remote.speaker.jitter().active() {
                let Some(slot) = self.free.pop() else {
                    remote.waited = true;
                    continue;
                };
                if std::mem::take(&mut remote.waited) {
                    // Its buffer filled while no slot pulled it: start from its next packet instead of playing
                    // stale frames.
                    remote.speaker.restart();
                }
                let (producer, consumer) = ring(RING);
                let msg = SlotMsg::Assign { slot, member: *member, pcm: consumer, level: remote.level.clone() };
                if self.sink.slots.try_send(msg).is_err() {
                    self.free.push(slot);
                    continue;
                }
                remote.slot = Some(slot);
                remote.pcm = Some(producer);
                // The idle release counts from here, or a restarted speaker loses its slot at once.
                remote.last_audio = Instant::now();
            }
            let Some(pcm) = &remote.pcm else { continue };
            while pcm.len() < AHEAD {
                if remote.speaker.next_frame(now, &mut self.frame) == Produced::Audio {
                    remote.last_audio = Instant::now();
                }
                pcm.push(&self.frame[..]);
            }
            if !remote.speaker.jitter().active() && remote.last_audio.elapsed() >= IDLE_RELEASE {
                let slot = remote.slot.take().expect("has a ring, so a slot");
                if self.sink.slots.try_send(SlotMsg::Release { slot }).is_ok() {
                    self.free.push(slot);
                    remote.pcm = None;
                } else {
                    remote.slot = Some(slot);
                }
            }
        }
    }

    fn report(&mut self) {
        let mut line = format!(
            "voice: libopus {} mic={} epoch={} sent={} received={} dropped_out={} dropped_in={} speakers={}",
            self.io.version(),
            self.mic.is_some(),
            self.epoch,
            self.sent,
            self.received,
            self.end.as_ref().map_or(0, |e| e.lock().unwrap_or_else(|e| e.into_inner()).dropped_out()),
            self.end.as_ref().map_or(0, |e| e.lock().unwrap_or_else(|e| e.into_inner()).dropped_in()),
            self.remotes.len()
        );
        if let Some((rms, peak)) = std::mem::take(&mut self.sent_level).dbfs() {
            let auto = self.capture.auto_gain_db();
            line.push_str(&format!(" mic_rms={rms:.1}dBFS mic_peak={peak:.1}dBFS auto_gain={auto:+.1}dB"));
        }
        for (member, r) in &mut self.remotes {
            let j = r.speaker.jitter().stats;
            let l = r.speaker.limits();
            line.push_str(&format!(
                " | {:02x}{:02x}: target_ms={} played={} fec={} concealed={} late={} skipped={} inserted={} \
                 talkspurts={} refused={}/{}/{} panics={}",
                member.0[0],
                member.0[1],
                r.speaker.jitter().target_ns() / 1_000_000,
                j.played,
                j.fec,
                j.concealed,
                j.late,
                j.skipped,
                j.inserted,
                j.talkspurts,
                l.refused_rate,
                l.refused_size,
                l.refused_decode,
                r.speaker.stats.decoder_panics
            ));
            // How loud they spoke and how loud they were played (volumes and distance applied), since the last line.
            let heard = r.level.heard();
            if let Some((decoded, played)) = heard.since(&r.heard) {
                line.push_str(&format!(" decoded={decoded:.1}dBFS level={played:.1}dBFS from="));
                line.push_str(&r.level.distance_m().map_or("centre".into(), |d| format!("{d:.1}m")));
            }
            r.heard = heard;
        }
        pe_app::out!("{line}");
    }
}

/// A player's gain: their volume, or nothing when muted.
fn player_gain(s: &Settings, member: &MemberKey) -> f32 {
    if s.get_bool(&player_key(&member.0, "muted")).unwrap_or(false) {
        return 0.0;
    }
    s.get_int(&player_key(&member.0, "volume")).unwrap_or(100) as f32 / 100.0
}

/// Opens the input device (`voice.input_device`, or the system default) at 48 kHz if it can, else at its own rate.
/// The callback mixes down to mono and only copies into the ring.
fn open_mic(device: Option<pe_app::settings::SettingValue>) -> Result<Mic, String> {
    let host = cpal::default_host();
    let named = match device {
        Some(pe_app::settings::SettingValue::Text(name)) if !name.is_empty() => Some(name),
        _ => None,
    };
    let device = match &named {
        Some(name) => host
            .input_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.description().is_ok_and(|desc| desc.name() == name))
            .ok_or_else(|| format!("no input device {name:?}"))?,
        None => host.default_input_device().ok_or("no default input device")?,
    };
    let ranges: Vec<_> = device.supported_input_configs().map_err(|e| e.to_string())?.collect();
    let pick = ranges
        .iter()
        .filter(|r| matches!(r.sample_format(), cpal::SampleFormat::F32 | cpal::SampleFormat::I16))
        .find(|r| r.min_sample_rate() <= RATE && r.max_sample_rate() >= RATE)
        .map(|r| r.with_sample_rate(RATE))
        .or_else(|| {
            // No 48 kHz: the lowest rate above it, since the resampler has no low-pass and a far higher rate aliases
            // more; else the highest below it.
            let ok = ranges
                .iter()
                .filter(|r| matches!(r.sample_format(), cpal::SampleFormat::F32 | cpal::SampleFormat::I16));
            ok.clone()
                .filter(|r| r.min_sample_rate() > RATE)
                .min_by_key(|r| r.min_sample_rate())
                .map(|r| r.with_sample_rate(r.min_sample_rate()))
                .or_else(|| ok.max_by_key(|r| r.max_sample_rate()).map(|r| r.with_max_sample_rate()))
        })
        .ok_or("the input device has no float or 16-bit format")?;
    let format = pick.sample_format();
    let config = pick.config();
    let channels = usize::from(config.channels);
    let rate = config.sample_rate;
    let (producer, consumer) = ring(RING);
    let stream = match format {
        cpal::SampleFormat::F32 => input_stream::<f32>(&device, config, producer, channels)?,
        cpal::SampleFormat::I16 => input_stream::<i16>(&device, config, producer, channels)?,
        _ => unreachable!("filtered above"),
    };
    stream.play().map_err(|e| e.to_string())?;
    pe_app::out!("voice: mic open, {} Hz, {channels} channel(s), {format:?}", rate);
    Ok(Mic { _stream: Box::new(stream), samples: consumer, rate })
}

fn input_stream<T: cpal::SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    producer: Producer,
    channels: usize,
) -> Result<cpal::Stream, String>
where
    f32: cpal::FromSample<T>,
{
    // A fixed buffer for the mixed-down block: the callback never allocates after its first call.
    let mut mono = vec![0f32; 4096];
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _| {
                for chunk in data.chunks(channels * mono.len()) {
                    let frames = chunk.len() / channels;
                    for (i, frame) in chunk.chunks_exact(channels).enumerate() {
                        let sum: f32 = frame.iter().map(|&s| <f32 as cpal::FromSample<T>>::from_sample_(s)).sum();
                        mono[i] = sum / channels as f32;
                    }
                    producer.push(&mono[..frames]);
                }
            },
            |e| pe_app::err!("voice: mic stream error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// A small resampler to 48 kHz for a mic that won't open at 48 kHz (44.1 kHz, typically): cubic Hermite
/// interpolation, which is enough for voice going into Opus.
struct Resample {
    step: f64,
    pos: f64,
    hist: [f32; 4],
}

impl Resample {
    fn new(from: u32) -> Self {
        Self { step: f64::from(from) / f64::from(RATE), pos: 0.0, hist: [0.0; 4] }
    }

    fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < 1e-12 {
            out.extend_from_slice(input);
            return;
        }
        for &x in input {
            self.hist = [self.hist[1], self.hist[2], self.hist[3], x];
            while self.pos < 1.0 {
                let t = self.pos as f32;
                let [y0, y1, y2, y3] = self.hist;
                let c1 = 0.5 * (y2 - y0);
                let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
                let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
                out.push(((c3 * t + c2) * t + c1) * t + y1);
                self.pos += self.step;
            }
            self.pos -= 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_44k1_to_48k_keeps_length_and_tone() {
        let mut r = Resample::new(44_100);
        let input: Vec<f32> =
            (0..44_100).map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / 44_100.0).sin()).collect();
        let mut out = Vec::new();
        r.run(&input, &mut out);
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{} samples", out.len());
        // Compare with the ideal 48 kHz tone, one sample of delay allowed for the interpolator.
        let err: f32 = (2_000..40_000)
            .map(|i| {
                let ideal = (std::f32::consts::TAU * 440.0 * (i as f32 - 48_000.0 / 44_100.0 * 2.0) / 48_000.0).sin();
                (out[i] - ideal).powi(2)
            })
            .sum::<f32>()
            / 38_000.0;
        assert!(err < 1e-3, "mean square error {err}");
    }

    #[test]
    fn at_48k_nothing_changes() {
        let mut r = Resample::new(48_000);
        let mut out = Vec::new();
        r.run(&[1.0, 2.0, 3.0], &mut out);
        assert_eq!(out, [1.0, 2.0, 3.0]);
    }

    /// The switch rows (full review area 05 §1): the thread with a fake mic, codec and ends in place of cpal, libopus
    /// and pe-net. Each domain's speech is a 1 kHz tone at its own level, so each 10 ms half of an encoded frame says
    /// whose speech it holds.
    mod switch {
        use super::*;
        use std::sync::atomic::AtomicU32;
        use std::sync::mpsc::sync_channel;

        /// The levels of domain A's speech and domain B's.
        const A: f32 = 0.5;
        const B: f32 = 0.05;

        /// Encodes a frame as two bytes, one per 10 ms half: `A` or `B` by its level, `-` for silence.
        struct Tagger;

        impl Encode for Tagger {
            fn encode(&mut self, pcm: &[f32; FRAME_SAMPLES], out: &mut [u8; MAX_OPUS]) -> Option<usize> {
                for (half, o) in pcm.chunks(FRAME_SAMPLES / 2).zip(out.iter_mut()) {
                    let rms = (half.iter().map(|x| x * x).sum::<f32>() / half.len() as f32).sqrt();
                    *o = if rms > 0.1 {
                        b'A'
                    } else if rms > 0.01 {
                        b'B'
                    } else {
                        b'-'
                    };
                }
                Some(2)
            }
        }

        struct Deaf;

        impl Decode for Deaf {
            fn decode(&mut self, _: &[u8], _: &mut [f32; FRAME_SAMPLES]) -> bool {
                false
            }
            fn decode_fec(&mut self, _: &[u8], _: &mut [f32; FRAME_SAMPLES]) -> bool {
                false
            }
            fn conceal(&mut self, _: &mut [f32; FRAME_SAMPLES]) -> bool {
                false
            }
            fn reset(&mut self) {}
        }

        /// Every block counts as voice, so the gate stays open.
        struct Open;

        impl Denoise for Open {
            fn process(&mut self, _: &mut [f32; pe_voice::capture::BLOCK]) -> f32 {
                1.0
            }
        }

        impl Suppress for Open {
            fn set_clean(&mut self, _: bool) {}
        }

        /// An end that keeps what it is sent.
        #[derive(Default)]
        struct Rec(Vec<Vec<u8>>);

        impl Link for Rec {
            fn send(&mut self, _: VoiceTier, bytes: Bytes) -> bool {
                self.0.push(bytes.to_vec());
                true
            }
            fn poll(&mut self) -> Option<VoiceReceived> {
                None
            }
            fn dropped_out(&self) -> u64 {
                0
            }
            fn dropped_in(&self) -> u64 {
                0
            }
        }

        /// The fake mic: each opening hands its ring's producer to the test.
        struct Fake(Arc<Mutex<Option<Producer>>>);

        impl Io for Fake {
            type Enc = Tagger;
            type Dec = Deaf;
            type Den = Open;
            type End = Rec;
            fn version(&self) -> &str {
                "fake"
            }
            fn encoders(&self) -> Result<(Tagger, Tagger), String> {
                Ok((Tagger, Tagger))
            }
            fn decoder(&self) -> Result<Deaf, String> {
                Ok(Deaf)
            }
            fn suppressor(&self) -> Open {
                Open
            }
            fn open_mic(&mut self, _: Option<SettingValue>) -> Result<Mic, String> {
                let (producer, samples) = ring(RING);
                *self.0.lock().unwrap() = Some(producer);
                Ok(Mic { _stream: Box::new(()), samples, rate: RATE })
            }
        }

        struct Rig {
            state: State<Fake>,
            ends: Sender<Option<Shared<Rec>>>,
            mic: Arc<Mutex<Option<Producer>>>,
            settings: Settings,
            _slots: Receiver<SlotMsg>,
            _returns: Sender<crate::steam_audio::voicemix::Slot>,
            at: usize,
        }

        impl Rig {
            fn new() -> Self {
                let mic = Arc::new(Mutex::new(None));
                let (ends, ends_rx) = channel();
                let (slots, slots_rx) = sync_channel(VOICE_SLOTS * 2);
                let (returns_tx, returns) = channel();
                let sink = VoiceSink { slots, returns, bus_gain: Arc::new(AtomicU32::new(1f32.to_bits())) };
                let settings = Settings::in_memory();
                let state = State::new(Fake(mic.clone()), ends_rx, sink, settings.clone());
                Self { state, ends, mic, settings, _slots: slots_rx, _returns: returns_tx, at: 0 }
            }

            fn attach(&self, end: Option<&Shared<Rec>>) {
                self.ends.send(end.cloned()).unwrap();
            }

            /// `ms` of a domain's speech into the mic, after what it queued so far.
            fn speak(&mut self, level: f32, ms: usize) {
                let n = RATE as usize * ms / 1000;
                let tone: Vec<f32> = (self.at..self.at + n)
                    .map(|i| level * (std::f32::consts::TAU * 1000.0 * i as f32 / RATE as f32).sin())
                    .collect();
                self.at += n;
                let mic = self.mic.lock().unwrap();
                assert_eq!(mic.as_ref().expect("the mic was opened").push(&tone), n);
            }

            fn mic(&mut self, on: bool) {
                self.settings.set("voice.mic", SettingValue::Bool(on)).unwrap();
            }

            /// Talking to `a` with the outgoing side full: frames 0-2 sent on the low tier and 3-4 held in the
            /// bundler, 10 ms of frame 5 in the capture chain and 30 ms queued in the mic.
            fn talking(&mut self, a: &Shared<Rec>) {
                self.attach(Some(a));
                self.state.tick(); // opens the mic
                self.speak(A, 110);
                self.state.tick();
                let tiers = a.lock().unwrap().0.iter().map(|p| VoicePacket::parse(p).unwrap()).fold((0, 0), |n, p| {
                    match p.tier {
                        Tier::Normal => (n.0 + p.frames().len(), n.1),
                        Tier::Low => (n.0, n.1 + p.frames().len()),
                    }
                });
                assert_eq!(tiers, (5, 3), "frames 0-4 sent on the normal tier, 3 and 4 held for the low tier");
                self.speak(A, 30);
            }
        }

        fn end() -> Shared<Rec> {
            Arc::new(Mutex::new(Rec::default()))
        }

        /// (epoch, halves) of each frame an end was sent, both tiers.
        fn sent(end: &Shared<Rec>) -> Vec<(u8, [u8; 2])> {
            let end = end.lock().unwrap();
            let mut out = Vec::new();
            for bytes in &end.0 {
                let p = VoicePacket::parse(bytes).expect("a packet the thread wrote");
                out.extend(p.frames().iter().map(|f| (p.epoch, [f[0], f[1]])));
            }
            out
        }

        /// Whether any half of `frames` holds the speech tagged `who`.
        fn holds(frames: &[(u8, [u8; 2])], who: u8) -> bool {
            frames.iter().any(|(_, h)| h.contains(&who))
        }

        fn epochs(frames: &[(u8, [u8; 2])]) -> std::collections::BTreeSet<u8> {
            frames.iter().map(|&(e, _)| e).collect()
        }

        /// session.rs `travel`: depart (`None`) and arrive (`Some`) reach the thread in one tick. Nothing A's audience
        /// was meant to hear reaches B: not the queued samples, the part frame or the bundler's held frames.
        #[test]
        fn travel_in_one_tick_sends_the_new_end_nothing_said_before_it() {
            let mut rig = Rig::new();
            let (a, b) = (end(), end());
            rig.talking(&a);
            rig.attach(None);
            rig.attach(Some(&b));
            rig.state.tick();
            rig.speak(B, 100);
            rig.state.tick();
            let (to_a, to_b) = (sent(&a), sent(&b));
            assert!(!holds(&to_b, b'A'), "A's speech reached B: {to_b:?}");
            assert!(to_b.iter().filter(|(_, h)| h == b"BB").count() >= 4, "B hears its own domain: {to_b:?}");
            assert!(epochs(&to_a).is_disjoint(&epochs(&to_b)), "B's stream is a new epoch");
        }

        /// The control: depart and arrive in separate ticks. The mic closes between them, so this was already safe.
        #[test]
        fn travel_over_two_ticks_sends_the_new_end_nothing_said_before_it() {
            let mut rig = Rig::new();
            let (a, b) = (end(), end());
            rig.talking(&a);
            rig.attach(None);
            rig.state.tick();
            assert!(rig.state.mic.is_none(), "no end, no mic");
            rig.attach(Some(&b));
            rig.state.tick();
            rig.speak(B, 100);
            rig.state.tick();
            let to_b = sent(&b);
            assert!(!holds(&to_b, b'A'), "A's speech reached B: {to_b:?}");
            assert!(to_b.iter().filter(|(_, h)| h == b"BB").count() >= 4, "{to_b:?}");
        }

        /// Travel there and back, each in one tick: B's speech doesn't follow the player home to A.
        #[test]
        fn travel_back_sends_the_old_end_nothing_said_away() {
            let mut rig = Rig::new();
            let (a, b) = (end(), end());
            rig.talking(&a);
            rig.attach(None);
            rig.attach(Some(&b));
            rig.state.tick();
            rig.speak(B, 110);
            rig.state.tick();
            rig.speak(B, 30);
            let before = sent(&a).len();
            rig.attach(None);
            rig.attach(Some(&a));
            rig.state.tick();
            rig.speak(A, 100);
            rig.state.tick();
            let home = sent(&a).split_off(before);
            assert!(!holds(&home, b'B'), "B's speech reached A: {home:?}");
            assert!(home.iter().filter(|(_, h)| h == b"AA").count() >= 4, "{home:?}");
            assert!(holds(&sent(&b), b'B') && !holds(&sent(&b), b'A'), "{:?}", sent(&b));
        }

        /// A failed travel: depart, then the same domain arrives again (session.rs `travel`'s way back). The stream
        /// starts over in a new epoch and goes on.
        #[test]
        fn a_failed_travel_starts_a_new_epoch_for_the_same_end() {
            let mut rig = Rig::new();
            let a = end();
            rig.talking(&a);
            let before = epochs(&sent(&a));
            rig.attach(None);
            rig.attach(Some(&a));
            rig.state.tick();
            rig.speak(A, 100);
            rig.state.tick();
            let after: Vec<_> = sent(&a).into_iter().filter(|(e, _)| !before.contains(e)).collect();
            assert!(after.iter().filter(|(_, h)| h == b"AA").count() >= 4, "{:?}", sent(&a));
        }

        /// The mic's level in the log line is that of the speech sent since the last one (automatic gain off here).
        #[test]
        fn the_log_line_has_the_level_that_was_sent() {
            let mut rig = Rig::new();
            rig.settings.set("voice.auto_gain", SettingValue::Bool(false)).unwrap();
            let a = end();
            rig.talking(&a);
            let (rms, peak) = rig.state.sent_level.dbfs().expect("something was sent");
            // A 1 kHz tone at 0.5: -9 dBFS RMS, and a -6 dBFS peak that the high-pass overshoots by 0.7 dB as it starts.
            assert!((rms - -9.0).abs() < 0.5 && (peak - -5.3).abs() < 0.2, "{rms} {peak}");
            rig.state.report();
            assert!(rig.state.sent_level.dbfs().is_none(), "each line starts over");
        }

        /// Automatic gain holds still for a speaker who is playing, not for one who is muted or has stopped.
        #[test]
        fn others_playing_is_a_speaker_heard_just_now() {
            let mut rig = Rig::new();
            assert!(!rig.state.others_playing());
            let level = Arc::new(Level::new(1.0));
            let remote = Remote {
                speaker: Speaker::new(0, Source::Mic, Deaf),
                slot: Some(0),
                pcm: None,
                level: level.clone(),
                heard: Heard::default(),
                last_audio: Instant::now(),
                last_heard: Instant::now(),
                waited: false,
            };
            rig.state.remotes.insert(MemberKey([9; 32]), remote);
            assert!(rig.state.others_playing());
            level.set_gain(0.0);
            assert!(!rig.state.others_playing(), "muted");
            level.set_gain(1.0);
            let remote = rig.state.remotes.get_mut(&MemberKey([9; 32])).unwrap();
            remote.last_audio = Instant::now().checked_sub(LEAK_TAIL).expect("the machine is up that long");
            assert!(!rig.state.others_playing(), "stopped");
        }

        /// Muted in the tick of the travel: nothing goes to B while muted, and after unmuting only B's speech does.
        #[test]
        fn muted_across_travel_sends_nothing_then_only_new_speech() {
            let mut rig = Rig::new();
            let (a, b) = (end(), end());
            rig.talking(&a);
            rig.mic(false);
            rig.attach(None);
            rig.attach(Some(&b));
            rig.state.tick();
            assert!(rig.state.mic.is_none() && sent(&b).is_empty());
            rig.mic(true);
            rig.state.tick(); // reopens the mic
            rig.speak(B, 100);
            rig.state.tick();
            let to_b = sent(&b);
            assert!(!holds(&to_b, b'A'), "A's speech reached B: {to_b:?}");
            assert!(to_b.iter().filter(|(_, h)| h == b"BB").count() >= 4, "{to_b:?}");
        }
    }
}
