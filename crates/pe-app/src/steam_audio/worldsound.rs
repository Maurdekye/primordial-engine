//! World sound (world-model.md 3.2, `Sound`): the sound sources in the world, heard on this machine only.
//!
//! The presenter tap (events.rs) hands over each frame's sounding objects and the veil that frame is drawn with. A
//! thread of its own, `pe-world-sound`, keeps one generator per source and renders ahead into an SPSC ring; the
//! audio callback adds a block of it to the mix, faded by the veil, so sound and picture reveal a world together
//! (render.md 6). Nothing here reads or writes the simulation, and nothing is sent: each machine starts each source
//! at its own random point, so there is no host and no shared "now".
//!
//! Real-time rules, as for voice (voicemix.rs): the callback's side neither allocates nor locks; its gains are
//! atomics, its samples come through the ring.
//!
//! The thread runs at normal priority: lowered, a loaded machine would starve it, the ring would run dry and the sound
//! would click. Its cost is the audible sources only; one out of earshot is skipped, not rendered.
//!
//! Known limit [I]: a spatial source is heard with distance only, centred, not yet placed through Steam Audio.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use pe_app::ambience::{Layers, Stream};
use pe_app::settings::Settings;
use pe_render::pose::offset_vec;
use pe_seams::{ObjectId, Pos, SoundGenerator};
use pe_voice::ring::{Consumer, Producer, ring};

use super::events::Listener;
use super::mix::{BLOCK, MASTER_GAIN};

/// The most sources heard at once; more are left out, the farthest first.
pub(crate) const MAX_SOURCES: usize = 16;
/// How far ahead the thread renders, in frames (85 ms at 48 kHz), and the ring's room (stereo, interleaved).
const AHEAD: usize = 4096;
const RING: usize = 4 * AHEAD;
/// The thread renders in chunks of this many frames, each with its own gains.
const CHUNK: usize = 256;
const TICK: Duration = Duration::from_millis(10);

/// One sounding object, as the newest view had it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Source {
    pub id: ObjectId,
    pub at: Pos,
    pub sound: pe_seams::Sound,
}

/// The presenter tap's side: the newest view's sources (at most [`MAX_SOURCES`], nearest first), and the veil.
#[derive(Clone)]
pub(crate) struct Tap {
    pub sources: Arc<Mutex<Vec<Source>>>,
    /// The veil this frame is drawn with, as f32 bits: 1 white (silent), 0 the world shown (full).
    pub veil: Arc<AtomicU32>,
}

impl Default for Tap {
    fn default() -> Self {
        Self {
            sources: Arc::new(Mutex::new(Vec::with_capacity(MAX_SOURCES))),
            veil: Arc::new(AtomicU32::new(0f32.to_bits())),
        }
    }
}

impl Tap {
    /// Publishes one frame's sources (events.rs): the sounding objects of `objects`, nearest `listener` first.
    pub(crate) fn publish<'a>(
        &self,
        objects: impl Iterator<Item = (ObjectId, Pos, &'a pe_seams::Sound)>,
        listener: Pos,
        veil: f32,
    ) {
        self.veil.store(veil.to_bits(), Ordering::Relaxed);
        let Ok(mut list) = self.sources.try_lock() else { return };
        // One pass, each distance computed once, the list never longer than MAX_SOURCES: no allocation or sort per
        // frame, however many sounding objects the world has.
        list.clear();
        let mut kept = [0f64; MAX_SOURCES];
        for (id, at, &sound) in objects {
            let d = offset_vec(at - listener).length_squared();
            let before = |i: usize| d.total_cmp(&kept[i]).then(id.cmp(&list[i].id)).is_lt();
            let rank = match (0..list.len()).find(|&i| before(i)) {
                Some(r) => r,
                None if list.len() < MAX_SOURCES => list.len(),
                None => continue,
            };
            if list.len() == MAX_SOURCES {
                list.pop();
            }
            list.insert(rank, Source { id, at, sound });
            kept.copy_within(rank..MAX_SOURCES - 1, rank + 1);
            kept[rank] = d;
        }
    }
}

/// The callback's side of the world-sound bus.
pub(crate) struct WorldBus {
    pcm: Consumer,
    veil: Arc<AtomicU32>,
    /// The `sound.volume` setting, as f32 bits.
    volume: Arc<AtomicU32>,
    buf: [f32; BLOCK * 2],
    /// The gain the last block ended at, so a change ramps over a block instead of clicking.
    gain: f32,
    /// Blocks the ring came up short, once it first delivered (the thread logs them: a crackle's reason).
    underflow_blocks: Arc<AtomicU64>,
    started: bool,
}

impl WorldBus {
    /// Adds one block into `stereo` (planar: left then right, BLOCK each). The ring's samples are at their mixed
    /// level; the bus puts them after the master gain (coordinator ruling e), times the reveal and the volume.
    pub(crate) fn render(&mut self, stereo: &mut [f32; BLOCK * 2]) {
        let got = self.pcm.pop(&mut self.buf);
        self.buf[got..].fill(0.0);
        if got == BLOCK * 2 {
            self.started = true;
        } else if self.started {
            self.underflow_blocks.fetch_add(1, Ordering::Relaxed);
        }
        let veil = f32::from_bits(self.veil.load(Ordering::Relaxed));
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let target = reveal_gain(veil) * volume / MASTER_GAIN;
        let (from, step) = (self.gain, (target - self.gain) / BLOCK as f32);
        self.gain = target;
        if got == 0 || (from == 0.0 && target == 0.0) {
            return;
        }
        for i in 0..BLOCK {
            let g = from + step * (i + 1) as f32;
            stereo[i] += clamp_out(self.buf[2 * i] * g);
            stereo[BLOCK + i] += clamp_out(self.buf[2 * i + 1] * g);
        }
    }
}

/// Hearing safety, whatever a row or a generator does: the bus adds at most full scale (after the master gain) per
/// sample, and nothing that isn't a number.
fn clamp_out(x: f32) -> f32 {
    if x.is_finite() { x.clamp(-1.0 / MASTER_GAIN, 1.0 / MASTER_GAIN) } else { 0.0 }
}

/// How much of the world's sound the veil lets through: none while it is white, all once it has lifted.
pub(crate) fn reveal_gain(veil: f32) -> f32 {
    if veil.is_finite() { (1.0 - veil).clamp(0.0, 1.0) } else { 0.0 }
}

/// An ambient bed's level at `distance` from its object: full within `radius`, eased down to nothing by 1.5 times it
/// (world-model.md 3.2). A spatial source (centred for now) falls off as `radius / distance` beyond its reference
/// distance.
pub(crate) fn zone_gain(sound: &pe_seams::Sound, distance: f32) -> f32 {
    let r = sound.radius;
    if !(distance.is_finite() && r.is_finite() && r > 0.0) {
        return 0.0;
    }
    if sound.spatial {
        return if distance <= r { 1.0 } else { r / distance };
    }
    let x = ((distance - r) / (0.5 * r)).clamp(0.0, 1.0);
    1.0 - x * x * (3.0 - 2.0 * x)
}

/// What the thread needs: the tap, the listener, the ring's writing end and the volume it sets.
pub(crate) struct WorldSink {
    pub tap: Tap,
    pub listener: Listener,
    pub pcm: Producer,
    pub volume: Arc<AtomicU32>,
    pub underflow_blocks: Arc<AtomicU64>,
}

/// Makes the bus's two ends: the callback's and the thread's.
pub(crate) fn bus(tap: Tap, listener: Listener) -> (WorldBus, WorldSink) {
    let (producer, consumer) = ring(RING);
    let volume = Arc::new(AtomicU32::new(1f32.to_bits()));
    let underflow_blocks = Arc::new(AtomicU64::new(0));
    let bus = WorldBus {
        pcm: consumer,
        veil: tap.veil.clone(),
        volume: volume.clone(),
        buf: [0.0; BLOCK * 2],
        gain: 0.0,
        underflow_blocks: underflow_blocks.clone(),
        started: false,
    };
    (bus, WorldSink { tap, listener, pcm: producer, volume, underflow_blocks })
}

/// One playing source on the thread.
struct Voice {
    id: ObjectId,
    stream: Stream,
    layers: Layers,
    seed: u32,
    /// The gain its last chunk ended at; a source gone from the view fades to 0 and is dropped.
    gain: f32,
    /// Replaced by another variation of its source (a new seed): it fades out while the new one fades in.
    retired: bool,
}

/// The thread's state: the sources it plays and its buffers.
pub(crate) struct Renderer {
    sink: WorldSink,
    settings: Option<Settings>,
    seen: u64,
    sources: Vec<Source>,
    voices: Vec<Voice>,
    left: Vec<f32>,
    right: Vec<f32>,
    mix: Vec<f32>,
    /// Chunks a voice was actually rendered for (a silent one is skipped).
    fills: u64,
    /// The underflow count the log last reported; it reports the first, then at each tenfold.
    underflows_logged: u64,
}

impl Renderer {
    pub(crate) fn new(sink: WorldSink, settings: Option<Settings>) -> Self {
        Self {
            sink,
            settings,
            seen: u64::MAX,
            sources: Vec::with_capacity(MAX_SOURCES),
            voices: Vec::with_capacity(MAX_SOURCES),
            left: vec![0.0; CHUNK],
            right: vec![0.0; CHUNK],
            mix: vec![0.0; 2 * CHUNK],
            fills: 0,
            underflows_logged: 0,
        }
    }

    /// Reads the settings, takes the newest sources, and renders until the ring holds [`AHEAD`] frames.
    pub(crate) fn tick(&mut self) {
        if let Some(s) = &self.settings {
            let generation = s.generation();
            if generation != self.seen {
                self.seen = generation;
                let v = s.get_int("sound.volume").unwrap_or(100) as f32 / 100.0;
                self.sink.volume.store(v.to_bits(), Ordering::Relaxed);
            }
        }
        if let Ok(list) = self.sink.tap.sources.lock() {
            self.sources.clear();
            self.sources.extend(list.iter().copied());
        }
        let underflows = self.sink.underflow_blocks.load(Ordering::Relaxed);
        if underflows > 0 && underflows >= self.underflows_logged.saturating_mul(10).max(1) {
            pe_app::err!(
                "world sound: the ring ran dry {underflows} times (the sound thread fell behind, so it clicks)"
            );
            self.underflows_logged = underflows;
        }
        let listener = self.sink.listener.lock().ok().and_then(|l| *l).map(|l| l.pos);
        for source in &self.sources {
            let SoundGenerator::DawnV8 { layers } = source.sound.generator;
            let layers = Layers { breeze: layers[0], birds: layers[1], crickets: layers[2] };
            let fresh = |seed| Voice {
                id: source.id,
                stream: Stream::with_seed(random_offset(), layers, seed),
                layers,
                seed,
                gain: 0.0,
                retired: false,
            };
            match self.voices.iter_mut().find(|v| v.id == source.id && !v.retired) {
                Some(v) if v.seed != source.sound.seed => {
                    // Another variation: a new stream from a new random point, crossfaded over a chunk (no click).
                    v.retired = true;
                    self.voices.push(fresh(source.sound.seed));
                }
                Some(v) if v.layers == layers => {}
                Some(v) => {
                    v.stream.set_layers(layers);
                    v.layers = layers;
                }
                None => self.voices.push(fresh(source.sound.seed)),
            }
        }
        while self.sink.pcm.len() + 2 * CHUNK <= 2 * AHEAD {
            self.render_chunk(listener);
        }
        self.voices.retain(|v| v.gain > 0.0 || (!v.retired && self.sources.iter().any(|s| s.id == v.id)));
    }

    /// One chunk of every voice, each ramped from its last gain to the one its source has now, into the ring.
    fn render_chunk(&mut self, listener: Option<Pos>) {
        self.mix.fill(0.0);
        for v in &mut self.voices {
            let target = match (self.sources.iter().find(|s| s.id == v.id && !v.retired), listener) {
                (Some(s), Some(at)) => {
                    let gain = s.sound.gain;
                    gain * zone_gain(&s.sound, offset_vec(s.at - at).length() as f32)
                }
                _ => 0.0,
            };
            let (from, step) = (v.gain, (target - v.gain) / CHUNK as f32);
            v.gain = target;
            if from == 0.0 && target == 0.0 {
                // Out of earshot: not rendered, only moved on, so it costs nothing and fades in where it would be.
                v.stream.skip(CHUNK);
                continue;
            }
            v.stream.fill(&mut self.left, &mut self.right);
            self.fills += 1;
            for i in 0..CHUNK {
                let g = from + step * (i + 1) as f32;
                self.mix[2 * i] += self.left[i] * g;
                self.mix[2 * i + 1] += self.right[i] * g;
            }
        }
        self.sink.pcm.push(&self.mix);
    }
}

/// A source's starting point: random on each machine at each entry (ruling f), so no two machines share a phase and
/// none needs a shared clock.
fn random_offset() -> u32 {
    let mut b = [0u8; 4];
    match getrandom::fill(&mut b) {
        Ok(()) => u32::from_le_bytes(b) >> 4,
        Err(_) => 0,
    }
}

/// The running world-sound thread; dropping it stops the thread.
pub(crate) struct WorldSound {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Starts the world-sound thread on `trial`'s bus. `None`, with a line in the log, when the bus was taken or the
/// thread did not start; the sessions run on without world sound.
pub(crate) fn start(trial: &mut super::AudioTrial, settings: Settings) -> Option<WorldSound> {
    let sink = trial.world_sink()?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let spawned = std::thread::Builder::new().name("pe-world-sound".into()).spawn(move || {
        let mut r = Renderer::new(sink, Some(settings));
        while !flag.load(Ordering::Relaxed) {
            r.tick();
            std::thread::sleep(TICK);
        }
    });
    match spawned {
        Ok(t) => Some(WorldSound { stop, thread: Some(t) }),
        Err(e) => {
            pe_app::err!("world sound: off (the thread did not start: {e})");
            None
        }
    }
}

impl Drop for WorldSound {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_render::pose::WorldPose;

    fn dawn(spatial: bool) -> pe_seams::Sound {
        pe_seams::Sound {
            generator: SoundGenerator::DawnV8 { layers: [1.0; 3] },
            spatial,
            seed: 0,
            gain: 1.0,
            radius: 40.0,
        }
    }

    #[test]
    fn an_ambient_bed_is_full_in_its_zone_and_gone_by_half_again() {
        let s = dawn(false);
        assert_eq!(zone_gain(&s, 0.0), 1.0);
        assert_eq!(zone_gain(&s, 40.0), 1.0);
        assert_eq!(zone_gain(&s, 50.0), 0.5, "halfway through the fade");
        assert_eq!(zone_gain(&s, 60.0), 0.0);
        assert_eq!(zone_gain(&s, 1e9), 0.0);
        assert_eq!(zone_gain(&s, f32::NAN), 0.0);
        let mut last = 1.0;
        for d in 0..=70 {
            let g = zone_gain(&s, d as f32);
            assert!(g <= last, "rises at {d} m");
            last = g;
        }
        let p = dawn(true);
        assert_eq!(zone_gain(&p, 20.0), 1.0);
        assert_eq!(zone_gain(&p, 80.0), 0.5, "inverse distance past the reference");
    }

    #[test]
    fn the_bus_never_adds_more_than_full_scale_or_a_non_number() {
        assert_eq!(clamp_out(0.25), 0.25);
        assert_eq!(clamp_out(1e30), 1.0 / MASTER_GAIN);
        assert_eq!(clamp_out(-1e30), -1.0 / MASTER_GAIN);
        assert_eq!(clamp_out(f32::NAN), 0.0);
        assert_eq!(clamp_out(f32::INFINITY), 0.0);
    }

    #[test]
    fn the_reveal_lets_sound_through_as_the_veil_lifts() {
        assert_eq!(reveal_gain(1.0), 0.0, "silent in the white void");
        assert_eq!(reveal_gain(0.25), 0.75);
        assert_eq!(reveal_gain(0.0), 1.0);
        assert_eq!(reveal_gain(f32::NAN), 0.0);
    }

    /// The thread renders ahead into the ring, and the callback's block is the ring's samples at the bus's gain: silent
    /// under the veil, full once it lifts, ramped over a block between.
    #[test]
    fn a_source_near_the_listener_plays_through_the_bus_once_the_veil_lifts() {
        let tap = Tap::default();
        let listener: Listener = Arc::new(Mutex::new(Some(WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY })));
        let (mut bus, sink) = bus(tap.clone(), listener);
        let mut r = Renderer::new(sink, None);
        let sound = dawn(false);
        let id = ObjectId::from_u128(5);
        tap.publish([(id, Pos::ORIGIN, &sound)].into_iter(), Pos::ORIGIN, 1.0);
        r.tick();
        assert_eq!(bus.pcm.len(), 2 * AHEAD, "rendered ahead");
        let mut stereo = [0.0; BLOCK * 2];
        bus.render(&mut stereo);
        assert!(stereo.iter().all(|&x| x == 0.0), "the white void is silent");
        tap.publish([(id, Pos::ORIGIN, &sound)].into_iter(), Pos::ORIGIN, 0.0);
        let mut energy = 0.0;
        for _ in 0..64 {
            stereo = [0.0; BLOCK * 2];
            bus.render(&mut stereo);
            energy += stereo.iter().map(|x| x * x).sum::<f32>();
            r.tick();
        }
        assert!(energy > 0.0 && stereo.iter().all(|x| x.is_finite()), "it plays once the veil lifts");
        assert_eq!(bus.underflow_blocks.load(Ordering::Relaxed), 0);
        // Gone from the view: the next chunk rendered fades it out, and then it is dropped. The ring is full, so the
        // callback has to free a chunk first.
        tap.publish(std::iter::empty(), Pos::ORIGIN, 0.0);
        r.tick();
        assert_eq!(r.voices.len(), 1, "kept until its fade-out chunk is rendered");
        for _ in 0..CHUNK / BLOCK {
            bus.render(&mut stereo);
        }
        r.tick();
        assert!(r.voices.is_empty());
    }

    /// A source beyond 1.5 times its radius is skipped, not rendered, and fades in from silence when the listener
    /// comes back within it.
    #[test]
    fn a_source_out_of_earshot_costs_nothing_and_fades_in_on_return() {
        let tap = Tap::default();
        let listener: Listener = Arc::new(Mutex::new(Some(WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY })));
        let (mut bus, sink) = bus(tap.clone(), listener);
        let mut r = Renderer::new(sink, None);
        let sound = dawn(false);
        let id = ObjectId::from_u128(9);
        let far = Pos::ORIGIN.checked_add(pe_seams::Offset([100.0, 0.0, 0.0])).unwrap();
        tap.publish([(id, far, &sound)].into_iter(), Pos::ORIGIN, 0.0);
        let mut stereo = [0.0; BLOCK * 2];
        for _ in 0..8 {
            r.tick();
            bus.render(&mut stereo);
        }
        assert_eq!(r.fills, 0, "nothing rendered out of earshot");
        assert!(r.voices[0].stream.position() > 0, "yet it moved on");
        assert!(stereo.iter().all(|&x| x == 0.0));
        tap.publish([(id, Pos::ORIGIN, &sound)].into_iter(), Pos::ORIGIN, 0.0);
        let mut energy = 0.0;
        for _ in 0..64 {
            r.tick();
            stereo = [0.0; BLOCK * 2];
            bus.render(&mut stereo);
            energy += stereo.iter().map(|x| x * x).sum::<f32>();
        }
        assert!(r.fills > 0 && energy > 0.0, "heard once back in its zone");
    }

    /// A row's new seed is another variation: the old stream fades out while the new one fades in, then the old one
    /// is dropped.
    #[test]
    fn a_new_seed_crossfades_to_another_variation() {
        let tap = Tap::default();
        let listener: Listener = Arc::new(Mutex::new(Some(WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY })));
        let (mut bus, sink) = bus(tap.clone(), listener);
        let mut r = Renderer::new(sink, None);
        let (id, mut sound) = (ObjectId::from_u128(3), dawn(false));
        tap.publish([(id, Pos::ORIGIN, &sound)].into_iter(), Pos::ORIGIN, 0.0);
        r.tick();
        sound.seed = 5;
        tap.publish([(id, Pos::ORIGIN, &sound)].into_iter(), Pos::ORIGIN, 0.0);
        r.tick();
        assert_eq!(r.voices.len(), 2, "both while the ring is full");
        let mut stereo = [0.0; BLOCK * 2];
        for _ in 0..2 * CHUNK / BLOCK {
            bus.render(&mut stereo);
        }
        r.tick();
        assert_eq!(r.voices.len(), 1, "the old variation dropped once faded");
        assert_eq!((r.voices[0].seed, r.voices[0].retired), (5, false));
        assert!(r.voices[0].gain > 0.0, "the new one playing");
    }

    /// The thread's CPU cost, as it runs in play: `audible` sources at the listener and `silent` ones out of earshot,
    /// ticked once per chunk the callback takes, over 10 s of sound. Release only (the coordinator's clean timing run):
    /// `cargo test --release -p pe-app --features steam-audio-trial --bin pe-app -- --ignored world_sound_cpu
    /// --nocapture --test-threads=1`.
    #[test]
    #[ignore = "a timing run: release, alone, on a quiet machine"]
    fn world_sound_cpu() {
        let sound = dawn(false);
        let far = Pos::ORIGIN.checked_add(pe_seams::Offset([100.0, 0.0, 0.0])).unwrap();
        for (audible, silent) in [(0, 0), (0, 16), (1, 0), (1, 15), (4, 0), (4, 12)] {
            let tap = Tap::default();
            let listener: Listener =
                Arc::new(Mutex::new(Some(WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY })));
            let (mut bus, sink) = bus(tap.clone(), listener);
            let mut r = Renderer::new(sink, None);
            let ids: Vec<_> = (0..audible + silent).map(|i| ObjectId::from_u128(i as u128 + 1)).collect();
            let at = |i: usize| if i < audible { Pos::ORIGIN } else { far };
            tap.publish(ids.iter().enumerate().map(|(i, &id)| (id, at(i), &sound)), Pos::ORIGIN, 0.0);
            r.tick();
            let secs = 10;
            let mut busy = Duration::ZERO;
            let mut stereo = [0.0; BLOCK * 2];
            for b in 0..secs * 48_000 / BLOCK {
                bus.render(&mut stereo);
                if b % (CHUNK / BLOCK) == 0 {
                    let t = std::time::Instant::now();
                    r.tick();
                    busy += t.elapsed();
                }
            }
            let core = 100.0 * busy.as_secs_f64() / secs as f64;
            let each = if audible > 0 { core / audible as f64 } else { 0.0 };
            let dry = bus.underflow_blocks.load(Ordering::Relaxed);
            println!(
                "world sound: {audible} audible + {silent} silent: {core:.2} % of a core ({each:.2} % each), {dry} dry"
            );
        }
    }

    #[test]
    fn the_tap_keeps_the_nearest_sources() {
        let tap = Tap::default();
        let sound = dawn(false);
        let far: Vec<_> = (0..40u128).map(|i| (ObjectId::from_u128(i + 1), Pos::ORIGIN, i)).collect();
        let at = |i: u128| Pos::ORIGIN.checked_add(pe_seams::Offset([i as f64, 0.0, 0.0])).unwrap();
        tap.publish(far.iter().map(|&(id, _, i)| (id, at(39 - i), &sound)), Pos::ORIGIN, 0.0);
        let list = tap.sources.lock().unwrap();
        assert_eq!(list.len(), MAX_SOURCES);
        assert_eq!(list[0].id, ObjectId::from_u128(40), "the nearest first");
    }
}
