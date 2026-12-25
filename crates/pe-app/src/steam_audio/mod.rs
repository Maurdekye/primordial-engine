//! Presented-world observer, Steam Audio output, and timing for the friend-test trial.

mod events;
pub(crate) mod headless;
mod mix;
mod opus;
mod phonon;
mod pinned;
pub(crate) mod voice;
pub(crate) mod voicemix;
pub(crate) mod worldsound;

use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use pe_app::hidden::Hidden;
use pe_render::counters::{Histogram, Summary};
use pe_render::pose::WorldPose;
use pe_render::present::Presenter;

use self::events::{Listener, Publisher};
use self::mix::{BLOCK, DEFAULT_VOICE_CAP, DIRECT, Impact, MAX_VOICES, Mixer, RATE, output_sample};

const RELAXED: Ordering = Ordering::Relaxed;
const WARMUP: Duration = Duration::from_secs(2);
const MAX_ADMITS_PER_BLOCK: usize = 64;
#[cfg(windows)]
const PHONON_SHA256: &str = "ca3dbc01dbc24492717011e80f6a51404ca143ae344ca660971d2c983f1e058d";
#[cfg(target_os = "linux")]
const PHONON_SHA256: &str = "faf7c4d69e0f104366f6553cda38d3f946f761f7db223baf12663f6fbf2387da";

#[derive(Clone)]
pub(crate) struct PublishAudio {
    listener: Listener,
    impacts: SyncSender<Impact>,
    fixture: bool,
    report: Arc<StreamCounters>,
    mouths: voicemix::Mouths,
    world: worldsound::Tap,
    /// Whose sound files stay silent.
    hidden: Hidden,
}

impl PublishAudio {
    pub(crate) fn attach(&self, presenter: &mut Presenter) {
        Publisher {
            listener: self.listener.clone(),
            impacts: self.impacts.clone(),
            fixture: self.fixture,
            report: self.report.clone(),
            mouths: self.mouths.clone(),
            world: self.world.clone(),
            hidden: self.hidden.clone(),
        }
        .attach(presenter);
    }
}

pub(crate) struct AudioTrial {
    stream: Option<cpal::Stream>,
    publish: PublishAudio,
    metrics: Receiver<Report>,
    log: Option<File>,
    /// The voice thread's end of the voice bus, until it is taken.
    voice: Option<VoiceSink>,
    /// The world-sound thread's end of its bus, until it is taken.
    world: Option<worldsound::WorldSink>,
}

/// What the voice thread needs to play voices: slot assignments in, released slots back, the bus gain.
pub(crate) struct VoiceSink {
    pub(crate) slots: SyncSender<voicemix::SlotMsg>,
    pub(crate) returns: Receiver<voicemix::Slot>,
    pub(crate) bus_gain: Arc<std::sync::atomic::AtomicU32>,
}

impl AudioTrial {
    /// Starts Steam Audio if its library is there: `PE_STEAM_AUDIO_LIB`, or else Valve's library beside the executable,
    /// where the kits put it (AV1 ruling C11: on by default in the kits). `headless` sets the default
    /// loudness: a desktop or headset run plays sound, a headless run writes silence (user ruling, v0.1.1).
    /// `PE_STEAM_AUDIO_AUDIBLE=1` or `=0` overrides it either way.
    pub(crate) fn from_env(headless: bool) -> Option<Self> {
        let lib = std::env::var_os("PE_STEAM_AUDIO_LIB").map(PathBuf::from).or_else(beside_exe)?;
        let mut log = std::env::var_os("PE_STEAM_AUDIO_LOG").and_then(|path| match File::create(path) {
            Ok(file) => Some(file),
            Err(e) => {
                pe_app::err!("steam audio: cannot open the requested metrics log: {e}");
                None
            }
        });
        match Self::start(&lib, &mut log, headless) {
            Ok(mut trial) => {
                trial.log = log;
                Some(trial)
            }
            Err(e) => {
                emit(&mut log, &format!("steam audio: silent fallback ({e})"));
                None
            }
        }
    }

    /// The world-sound bus's sink, once (the world-sound thread takes it).
    pub(crate) fn world_sink(&mut self) -> Option<worldsound::WorldSink> {
        self.world.take()
    }

    /// The voice bus's sink, once (the voice thread takes it).
    pub(crate) fn voice_sink(&mut self) -> Option<VoiceSink> {
        self.voice.take()
    }

    /// What a presenter publishes to, leaving out the sound files of whoever `hidden` hides.
    pub(crate) fn publisher(&self, hidden: Hidden) -> PublishAudio {
        PublishAudio { hidden, ..self.publish.clone() }
    }

    fn start(path: &Path, log: &mut Option<File>, headless: bool) -> Result<Self, Box<dyn Error>> {
        let pinned = pinned::pin(path, PHONON_SHA256)?;
        let fixture = std::env::var("PE_STEAM_AUDIO_FIXTURE").ok();
        let synthetic_count = fixture.as_deref().unwrap_or("0").parse::<usize>()?;
        if synthetic_count > MAX_VOICES {
            return Err("PE_STEAM_AUDIO_FIXTURE must be between 0 and 512".into());
        }
        let voice_cap = DEFAULT_VOICE_CAP.max(synthetic_count);
        let (audible, silent_why) = loudness(std::env::var_os("PE_STEAM_AUDIO_AUDIBLE").as_deref(), headless);
        let host = cpal::default_host();
        let device = output_device(&host)?;
        let description = device.description()?;
        let range = device
            .supported_output_configs()?
            .filter(|range| {
                matches!(range.sample_format(), cpal::SampleFormat::F32 | cpal::SampleFormat::I16)
                    && range.min_sample_rate() <= RATE
                    && range.max_sample_rate() >= RATE
                    && range.channels() >= 2
            })
            .min_by_key(|range| (range.channels(), range.sample_format() != cpal::SampleFormat::F32))
            .ok_or("output device has no 48 kHz float or signed 16-bit configuration with two or more channels")?;
        let format = range.sample_format();
        let mut config = range.with_sample_rate(RATE).config();
        let channels = usize::from(config.channels);
        // The adapter handles endpoint callback sizes independently of the fixed DSP block.
        config.buffer_size = cpal::BufferSize::Default;
        // The library loads from the pinned bytes; once loaded, the pin may go (pinned.rs).
        let (slot_tx, slot_rx) = mpsc::sync_channel(voicemix::SLOT_MSGS);
        // Never full, so the callback never drops a slot (and frees its ring) itself: every returned slot is one
        // message taken off `slot_rx`, and between two drains of `return_rx` the voice thread sends at most one
        // release and one assign per slot (voicemix.rs, `RETURNS`).
        let (return_tx, return_rx) = mpsc::sync_channel(voicemix::RETURNS);
        let around = voicemix::Around { mouths: Vec::with_capacity(voicemix::MAX_MOUTHS), part: false };
        let mouths: voicemix::Mouths = Arc::new(std::sync::Mutex::new(around));
        let bus_gain = Arc::new(std::sync::atomic::AtomicU32::new(1f32.to_bits()));
        let bus = voicemix::VoiceBus::new(slot_rx, return_tx, mouths.clone(), bus_gain.clone());
        let voice = VoiceSink { slots: slot_tx, returns: return_rx, bus_gain };
        let mut mix = Mixer::new(pinned.load_path(), voice_cap, synthetic_count, Some(bus))?;
        let listener = Listener::default();
        let tap = worldsound::Tap::default();
        let (world_bus, world) = worldsound::bus(tap.clone(), listener.clone());
        mix.set_world(world_bus);
        drop(pinned);
        let (send_impact, recv_impact) = mpsc::sync_channel(MAX_VOICES);
        let (send_metrics, metrics) = mpsc::sync_channel(1);
        let publish = PublishAudio {
            listener,
            impacts: send_impact,
            fixture: fixture.is_some(),
            report: Arc::default(),
            mouths,
            world: tap,
            hidden: Hidden::new(pe_app::settings::Settings::in_memory()),
        };
        let counters = publish.report.clone();
        let callback = Callback {
            mix,
            onsets: Vec::with_capacity(MAX_VOICES),
            clock: None,
            previous: None,
            listener: publish.listener.clone(),
            listener_pose: None,
            impacts: recv_impact,
            metrics: Some(Metrics::default()),
            send_metrics,
            synthetic_count,
            cursor: BLOCK,
            channels,
            audible,
        };
        let stream = match format {
            cpal::SampleFormat::F32 => output_stream::<f32>(&device, config, callback, counters)?,
            cpal::SampleFormat::I16 => output_stream::<i16>(&device, config, callback, counters)?,
            _ => unreachable!("filtered above"),
        };
        stream.play()?;
        emit(
            log,
            &format!(
                "steam audio: sdk=4.8.1 sha256={PHONON_SHA256} host={:?} endpoint={description:?} \
                 output={config:?} format={format:?} rate={RATE} block={BLOCK} direct={DIRECT} bed_order=1 hrtf=nearest \
                 voice_cap={voice_cap} fixture={fixture:?} audible={audible}",
                host.id()
            ),
        );
        if let Some(why) = silent_why {
            // Say why a run is quiet, so a tester doesn't take it for a broken output (v0.1.0's "no sound" report).
            emit(log, &format!("steam audio: silent for this run: {why}"));
        }
        Ok(Self { stream: Some(stream), publish, metrics, log: None, voice: Some(voice), world: Some(world) })
    }
}

/// Whether the stream plays, and if not, why: `PE_STEAM_AUDIO_AUDIBLE=1` or `=0` decides; otherwise only a headless run
/// is silent. Any other value is ignored.
fn loudness(var: Option<&std::ffi::OsStr>, headless: bool) -> (bool, Option<&'static str>) {
    match var.and_then(|v| v.to_str()) {
        Some("1") => (true, None),
        Some("0") => (false, Some("PE_STEAM_AUDIO_AUDIBLE=0")),
        Some(_) if headless => {
            (false, Some("a --headless run (PE_STEAM_AUDIO_AUDIBLE is not 0 or 1, so it is ignored)"))
        }
        Some(_) => (true, None),
        None if headless => (false, Some("a --headless run (PE_STEAM_AUDIO_AUDIBLE=1 turns sound on)")),
        None => (true, None),
    }
}

impl Drop for AudioTrial {
    fn drop(&mut self) {
        // The pinned WASAPI and ALSA backends join the output worker on drop.
        drop(self.stream.take());
        let Ok(report) = self.metrics.try_recv() else {
            emit(&mut self.log, "steam audio: callback metrics unavailable on shutdown");
            return;
        };
        let m = report.metrics;
        let counters = &self.publish.report;
        let received = counters.hits_received.load(RELAXED);
        let queued = counters.hits_queued.load(RELAXED);
        let full = counters.queue_drops.load(RELAXED);
        emit(
            &mut self.log,
            &format!(
                "steam audio: seconds={:.3} callbacks={} no_view_callbacks={} frames_min={} frames_max={} late_gaps={} callback_overruns={} \
                 errors={} reported_xruns={} pre_mute_peak={:.6} invalid_samples={} limited_samples={} \
                 hits_received={received} hits_queued={queued} queue_drops={full} gate_or_cap_drops={} \
                 voice_rejects={} voices_stolen={} peak_voices={} onset_samples_dropped={}",
                report.seconds,
                m.callbacks,
                m.no_view_callbacks,
                if m.frames_max > 0 { m.frames_min } else { 0 },
                m.frames_max,
                m.late,
                m.overruns,
                counters.errors.load(RELAXED),
                counters.xruns.load(RELAXED),
                m.peak,
                m.invalid_samples,
                m.limited_samples,
                received.saturating_sub(queued + full),
                report.rejected,
                report.stolen,
                report.peak_voices,
                m.onset_samples_dropped,
            ),
        );
        for (name, histogram) in [
            ("dsp_block_us", m.dsp),
            ("dsp_block_8plus_voices_us", m.busy_dsp),
            ("active_voices_per_block", m.active_voices),
            ("callback_jitter_us", m.jitter),
            ("callback_work_us", m.callback),
            ("hit_to_carrying_callback_us", m.onset),
            ("backend_playback_estimate_us", m.backend),
        ] {
            let Summary { count, p50, p99, max, .. } = histogram.summary();
            emit(&mut self.log, &format!("steam audio: {name} n={count} p50={p50:.3} p99={p99:.3} max={max:.3}"));
        }
    }
}

#[derive(Default)]
struct StreamCounters {
    errors: AtomicU64,
    xruns: AtomicU64,
    hits_received: AtomicU64,
    hits_queued: AtomicU64,
    queue_drops: AtomicU64,
}

#[derive(Default)]
struct Metrics {
    dsp: Histogram,
    busy_dsp: Histogram,
    active_voices: Histogram,
    jitter: Histogram,
    callback: Histogram,
    onset: Histogram,
    backend: Histogram,
    callbacks: u64,
    /// Callbacks before the first view: voices only, and in none of the other counters.
    no_view_callbacks: u64,
    frames_min: usize,
    frames_max: usize,
    late: u64,
    overruns: u64,
    peak: f32,
    invalid_samples: u64,
    limited_samples: u64,
    onset_samples_dropped: u64,
}

struct Report {
    metrics: Metrics,
    seconds: f64,
    rejected: u64,
    stolen: u64,
    peak_voices: usize,
}

struct Callback {
    mix: Mixer,
    onsets: Vec<Instant>,
    clock: Option<Instant>,
    previous: Option<(Instant, usize)>,
    listener: Listener,
    listener_pose: Option<WorldPose>,
    impacts: Receiver<Impact>,
    metrics: Option<Metrics>,
    send_metrics: SyncSender<Report>,
    synthetic_count: usize,
    cursor: usize,
    channels: usize,
    audible: bool,
}

impl Callback {
    fn fill<T: cpal::Sample + cpal::FromSample<f32>>(&mut self, output: &mut [T], info: &cpal::OutputCallbackInfo) {
        let start = Instant::now();
        output.fill(T::EQUILIBRIUM);
        if let Ok(listener) = self.listener.try_lock() {
            self.listener_pose = *listener;
        }
        // `None` until the first view draws (VR still starting, or being retried): voices play centred until then, and
        // the run's clock and counters wait for it.
        let listener = self.listener_pose;
        let frames = output.len() / self.channels;
        if frames == 0 {
            return;
        }
        let recording = listener.is_some_and(|listener| {
            if self.clock.is_none() {
                self.mix.place_synthetic(listener.pos, self.synthetic_count);
            }
            start.duration_since(*self.clock.get_or_insert(start)) >= WARMUP
        });
        let stats = self.metrics.as_mut().expect("callback still owns its metrics");
        stats.no_view_callbacks += u64::from(listener.is_none());
        if recording {
            stats.callbacks += 1;
            if stats.frames_max == 0 {
                stats.frames_min = frames;
            }
            stats.frames_min = stats.frames_min.min(frames);
            stats.frames_max = stats.frames_max.max(frames);
            if let Some((previous, previous_frames)) = self.previous {
                let interval = start.duration_since(previous);
                let expected = frame_period(previous_frames);
                stats.jitter.record(micros(interval.abs_diff(expected)));
                stats.late += u64::from(interval > 2 * expected);
            }
            let stamp = info.timestamp();
            stats.backend.record(micros(stamp.playback.duration_since(stamp.callback)));
        }
        self.previous = Some((start, frames));
        self.onsets.clear();
        for frame in output.chunks_exact_mut(self.channels) {
            if self.cursor == BLOCK {
                let dsp_start = Instant::now();
                if let Some(listener) = listener {
                    for hit in self.impacts.try_iter().take(MAX_ADMITS_PER_BLOCK) {
                        self.mix.admit(hit, listener.pos);
                    }
                    self.mix.render(listener);
                } else {
                    self.mix.render_unplaced();
                }
                if recording {
                    let dsp_us = micros(dsp_start.elapsed());
                    let active_voices = self.mix.active_voices();
                    stats.dsp.record(dsp_us);
                    stats.active_voices.record(active_voices as f64);
                    if active_voices >= DIRECT {
                        stats.busy_dsp.record(dsp_us);
                    }
                    let room = self.onsets.capacity() - self.onsets.len();
                    stats.onset_samples_dropped += self.mix.onsets.len().saturating_sub(room) as u64;
                    self.onsets.extend(self.mix.onsets.iter().take(room).copied());
                }
                self.cursor = 0;
            }
            for (channel, out) in frame.iter_mut().take(2).enumerate() {
                let at = self.cursor + BLOCK * channel;
                let (sounds, speech) = (self.mix.stereo[at], self.mix.speech[at]);
                if !(sounds.is_finite() && speech.is_finite()) {
                    stats.invalid_samples += u64::from(recording);
                    continue;
                }
                let (sample, limited) = output_sample(sounds, speech);
                if recording {
                    stats.peak = stats.peak.max(sample.abs());
                    stats.limited_samples += u64::from(limited);
                }
                if self.audible {
                    *out = T::from_sample(sample);
                }
            }
            self.cursor += 1;
        }
        if recording {
            let finished = Instant::now();
            let work = finished.duration_since(start);
            stats.callback.record(micros(work));
            stats.overruns += u64::from(work > frame_period(frames));
            for hit in &self.onsets {
                stats.onset.record(micros(finished.duration_since(*hit)));
            }
        }
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        if let Some(metrics) = self.metrics.take() {
            let _ = self.send_metrics.try_send(Report {
                metrics,
                seconds: self.clock.map_or(0.0, |t| t.elapsed().saturating_sub(WARMUP).as_secs_f64()),
                rejected: self.mix.rejected,
                stolen: self.mix.stolen,
                peak_voices: self.mix.peak_voices,
            });
        }
    }
}

fn output_device(host: &cpal::Host) -> Result<cpal::Device, Box<dyn Error>> {
    if let Ok(name) = std::env::var("PE_STEAM_AUDIO_DEVICE") {
        for device in host.output_devices()? {
            if device.description().is_ok_and(|d| d.name() == name) {
                return Ok(device);
            }
        }
        return Err(format!("no output device matches {name:?}").into());
    }
    host.default_output_device().ok_or_else(|| "no default audio output device".into())
}

fn output_stream<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut callback: Callback,
    counters: Arc<StreamCounters>,
) -> Result<cpal::Stream, cpal::Error> {
    device.build_output_stream::<T, _, _>(
        config,
        move |buffer, info| callback.fill(buffer, info),
        move |error| {
            counters.errors.fetch_add(1, RELAXED);
            if error.kind() == cpal::ErrorKind::Xrun {
                counters.xruns.fetch_add(1, RELAXED);
            }
        },
        None,
    )
}

/// Valve's library beside the executable, if it is there.
fn beside_exe() -> Option<PathBuf> {
    let name = if cfg!(windows) { "phonon.dll" } else { "libphonon.so" };
    let path = std::env::current_exe().ok()?.with_file_name(name);
    path.exists().then_some(path)
}

/// Verifies and pins Valve's library (pinned.rs), for the release test that opens the SDK without a device.
#[cfg(test)]
fn verified_library(path: &Path) -> Result<pinned::Pinned, Box<dyn Error>> {
    Ok(pinned::pin(path, PHONON_SHA256)?)
}

fn emit(log: &mut Option<File>, line: &str) {
    pe_app::out!("{line}");
    if let Some(file) = log
        && let Err(e) = writeln!(file, "{line}")
    {
        pe_app::err!("steam audio: metrics log failed: {e}");
        *log = None;
    }
}

fn frame_period(frames: usize) -> Duration {
    Duration::from_nanos(frames as u64 * 1_000_000_000 / u64::from(RATE))
}

fn micros(t: Duration) -> f64 {
    t.as_secs_f64() * 1e6
}

#[cfg(test)]
mod tests {
    use super::loudness;
    use std::ffi::OsStr;

    #[test]
    fn desktop_runs_play_and_headless_runs_are_silent_unless_the_variable_says_otherwise() {
        assert!(loudness(None, false).0, "a desktop or headset run plays by default");
        assert!(!loudness(None, true).0, "a headless run is silent by default");
        assert!(loudness(None, true).1.is_some(), "and says why");
        assert!(loudness(Some(OsStr::new("1")), true).0, "=1 turns a headless run on");
        let off = loudness(Some(OsStr::new("0")), false);
        assert!(!off.0 && off.1.is_some(), "=0 turns a desktop run off and says why");
        assert!(loudness(Some(OsStr::new("yes")), false).0, "another value keeps the default");
        assert!(!loudness(Some(OsStr::new("yes")), true).0);
    }
}
