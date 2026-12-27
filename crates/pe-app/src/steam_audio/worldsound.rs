//! World sound (world-model.md 3.2, `Sound`): the sound sources in the world, heard on this machine only.
//!
//! The presenter tap (events.rs) hands over each frame's sounding objects and the veil that frame is drawn with. A
//! thread of its own, `pe-world-sound`, keeps one generator per source and renders ahead into an SPSC ring; the
//! audio callback adds a block of it to the mix, faded by the veil, so sound and picture reveal a world together
//! (render.md 6). Nothing here reads or writes the simulation, and nothing is sent: each machine starts each generator
//! at its own random point, and plays each sound file at the place the world's own frame count gives it (world-model.md
//! 3.2, `Playback`), so there is no host and no shared "now".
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
use std::time::{Duration, Instant};

use pe_app::ambience::{Layers, Stream};
use pe_app::clip::{Blobs, Player};
use pe_app::settings::Settings;
use pe_render::edge::Edge;
use pe_render::pose::offset_vec;
use pe_seams::{ObjectId, Pos, SoundClips, SoundGenerator};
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
/// How long a sound takes to come up when its place is loaded around the player: as long as its thing takes to fade in.
const COMES_UP: Duration = Duration::from_millis(300);
/// Once the newest view's frame is this old, sound files stop until a newer one comes: the world isn't moving on, whether
/// or not the old view is still drawn.
const STALLED: Duration = Duration::from_millis(500);

/// One sounding object, as the newest view had it.
#[derive(Clone, Debug)]
pub(crate) struct Source {
    pub id: ObjectId,
    pub at: Pos,
    pub sound: pe_seams::Sound,
    pub when: When,
    /// How much of it is left towards the edge of what this machine has of the world ([`Edge::strength`]).
    pub strength: f32,
    /// It came with its place ([`Edge::with_place`]): it comes up over [`COMES_UP`] rather than at once.
    pub came: bool,
}

/// When a view's frame was the present: its place in time, which a sound file goes on from until the next view.
#[derive(Clone, Copy, Debug)]
pub(crate) struct When {
    pub frame: Instant,
}

impl When {
    /// A view handed over now, drawn `drawn_after` its frame.
    pub(crate) fn now(drawn_after: Duration) -> When {
        let now = Instant::now();
        When { frame: now.checked_sub(drawn_after).unwrap_or(now) }
    }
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
    /// Publishes one frame's sources (events.rs): the sounding objects of `objects`, nearest `listener` first. Sound files
    /// that are paused, or over, take no place among them, and neither does a sound that is out at the
    /// world's `edge`.
    pub(crate) fn publish<'a>(
        &self,
        objects: impl Iterator<Item = (ObjectId, Pos, &'a pe_seams::Sound)>,
        listener: Pos,
        veil: f32,
        when: When,
        edge: &Edge,
    ) {
        self.veil.store(veil.to_bits(), Ordering::Relaxed);
        let Ok(mut list) = self.sources.try_lock() else { return };
        // One pass, each distance computed once, the list never longer than MAX_SOURCES: no allocation or sort per
        // frame, however many sounding objects the world has.
        list.clear();
        let mut kept = [0f64; MAX_SOURCES];
        let age = when.frame.elapsed().as_micros() as u64;
        let quiet = |s: &pe_seams::Sound| matches!(&s.generator, SoundGenerator::Clips(c) if !c.playing || c.over(age));
        for (id, at, sound) in objects.filter(|o| !quiet(o.2)) {
            let strength = edge.strength(id, at);
            if strength <= 0.0 {
                continue;
            }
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
            let came = edge.with_place.contains(&id);
            list.insert(rank, Source { id, at, sound: sound.clone(), when, strength, came });
            kept.copy_within(rank..MAX_SOURCES - 1, rank + 1);
            kept[rank] = d;
        }
    }
}

/// The callback's side of the world-sound bus.
pub(crate) struct WorldBus {
    pcm: Consumer,
    veil: Arc<AtomicU32>,
    /// The game's sound level (`pe_app::launch::sound_gain`), as f32 bits.
    volume: Arc<AtomicU32>,
    buf: [f32; BLOCK * 2],
    /// The gain the last block ended at, so a change ramps over a block instead of clicking.
    gain: f32,
    /// The level the last block of the other sounds ended at ([`WorldBus::level`]).
    others: f32,
    /// Blocks the ring came up short, once it first delivered (the thread logs them: a crackle's reason).
    underflow_blocks: Arc<AtomicU64>,
    started: bool,
}

impl WorldBus {
    /// Brings the block's other game sounds (the collisions) to the game's sound level, before this bus adds its own at
    /// that level. A change ramps over the block, as this bus's does.
    pub(crate) fn level(&mut self, stereo: &mut [f32; BLOCK * 2]) {
        let target = f32::from_bits(self.volume.load(Ordering::Relaxed));
        let (from, step) = (self.others, (target - self.others) / BLOCK as f32);
        self.others = target;
        if from == 1.0 && target == 1.0 {
            return;
        }
        for i in 0..BLOCK {
            let g = from + step * (i + 1) as f32;
            stereo[i] *= g;
            stereo[BLOCK + i] *= g;
        }
    }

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

/// How far from its object a sound can be heard, metres, at most: a bed to where it ends, a spatial source to where it is
/// a thousandth (-60 dB) of its calibrated level. `None` for one that makes no sound.
pub(super) fn heard_to(sound: &pe_seams::Sound) -> Option<f32> {
    let playing = !matches!(&sound.generator, SoundGenerator::Clips(c) if !c.playing);
    let far = sound.radius * if sound.spatial { 1000.0 * sound.gain.max(0.0) } else { 1.5 };
    (playing && far > 0.0).then_some(far)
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
        others: 1.0,
        underflow_blocks: underflow_blocks.clone(),
        started: false,
    };
    (bus, WorldSink { tap, listener, pcm: producer, volume, underflow_blocks })
}

/// One playing source on the thread.
struct Voice {
    id: ObjectId,
    plays: Plays,
    /// The gain its last chunk ended at; a source gone from the view fades to 0 and is dropped.
    gain: f32,
    /// Replaced by another sound of its source (a new seed, a file where a generator was): it fades out while the new one
    /// fades in.
    retired: bool,
    /// How far one that came with its place has come up, 0 to 1; 1 for any other.
    up: f32,
}

/// What a voice plays.
enum Plays {
    Dawn { stream: Box<Stream>, layers: Layers, seed: u32 },
    Clips { player: Box<Player>, clips: Arc<SoundClips>, when: When },
}

impl Plays {
    fn new(sound: &pe_seams::Sound, when: When) -> Plays {
        match &sound.generator {
            &SoundGenerator::DawnV8 { layers } => {
                let (layers, seed) = (dawn_layers(layers), sound.seed);
                Plays::Dawn { stream: Box::new(Stream::with_seed(random_offset(), layers, seed)), layers, seed }
            }
            SoundGenerator::Clips(clips) => Plays::Clips { player: Box::default(), clips: clips.clone(), when },
        }
    }

    /// Takes the source's newest row. Whether this voice can go on with it: another variation, or another kind of sound,
    /// needs a new one.
    fn take(&mut self, sound: &pe_seams::Sound, now: When) -> bool {
        match (self, &sound.generator) {
            (Plays::Dawn { stream, layers, seed }, &SoundGenerator::DawnV8 { layers: new }) => {
                let new = dawn_layers(new);
                if *seed == sound.seed && *layers != new {
                    stream.set_layers(new);
                    *layers = new;
                }
                *seed == sound.seed
            }
            (Plays::Clips { clips, when, .. }, SoundGenerator::Clips(new)) => {
                (*clips, *when) = (new.clone(), now);
                true
            }
            _ => false,
        }
    }

    /// The next chunk of it, heard at `heard`.
    fn fill(&mut self, blobs: &Blobs, now: Instant, heard: Instant, left: &mut [f32], right: &mut [f32]) {
        match self {
            Plays::Dawn { stream, .. } => stream.fill(left, right),
            Plays::Clips { player, clips, when } => {
                let mut out = [[0.0; 2]; CHUNK];
                player.fill(wanted(clips, *when, now, heard), blobs, now, &mut out);
                for (i, [l, r]) in out.into_iter().enumerate() {
                    (left[i], right[i]) = (l, r);
                }
            }
        }
    }

    /// Moves on a chunk unheard, at no cost. A file's place is the world's, so it needs no moving: it takes up there.
    fn skip(&mut self) {
        match self {
            Plays::Dawn { stream, .. } => stream.skip(CHUNK),
            Plays::Clips { player, .. } => **player = Player::default(),
        }
    }
}

fn dawn_layers(l: [f32; 3]) -> Layers {
    Layers { breeze: l[0], birds: l[1], crickets: l[2] }
}

/// The file and the place in it, in seconds, that the world is at when this is `heard`; `None` for silence.
fn wanted(clips: &SoundClips, when: When, now: Instant, heard: Instant) -> Option<([u8; 32], f64)> {
    if now.saturating_duration_since(when.frame) > STALLED {
        return None;
    }
    let later = heard.saturating_duration_since(when.frame).as_micros() as u64;
    let (k, into) = clips.at(later)?;
    Some((clips.files[k].0.0, into as f64 / 1e6))
}

/// The thread's state: the sources it plays and its buffers.
pub(crate) struct Renderer {
    sink: WorldSink,
    settings: Option<Settings>,
    /// The present world's blobs, for sound files.
    blobs: Blobs,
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
    pub(crate) fn new(sink: WorldSink, settings: Option<Settings>, blobs: Blobs) -> Self {
        Self {
            sink,
            settings,
            blobs,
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
                self.sink.volume.store(pe_app::launch::sound_gain(s).to_bits(), Ordering::Relaxed);
            }
        }
        if let Ok(list) = self.sink.tap.sources.lock() {
            self.sources.clear();
            self.sources.extend_from_slice(&list);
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
            if let Some(v) = self.voices.iter_mut().find(|v| v.id == source.id && !v.retired) {
                if v.plays.take(&source.sound, source.when) {
                    continue;
                }
                // Another sound: from its start, crossfaded over a chunk (no click).
                v.retired = true;
            }
            let plays = Plays::new(&source.sound, source.when);
            // Another sound of one that is there already just goes on.
            let up = if source.came && !self.voices.iter().any(|v| v.id == source.id) { 0.0 } else { 1.0 };
            self.voices.push(Voice { id: source.id, plays, gain: 0.0, retired: false, up });
        }
        while self.sink.pcm.len() + 2 * CHUNK <= 2 * AHEAD {
            self.render_chunk(listener);
        }
        self.voices.retain(|v| v.gain > 0.0 || (!v.retired && self.sources.iter().any(|s| s.id == v.id)));
    }

    /// One chunk of every voice, each ramped from its last gain to the one its source has now, into the ring.
    fn render_chunk(&mut self, listener: Option<Pos>) {
        self.mix.fill(0.0);
        // This chunk is heard once the ring ahead of it has played.
        let now = Instant::now();
        let heard = now + Duration::from_micros((self.sink.pcm.len() / 2) as u64 * 1_000_000 / 48_000);
        for v in &mut self.voices {
            v.up = (v.up + CHUNK as f32 / (48_000.0 * COMES_UP.as_secs_f32())).min(1.0);
            let target = match (self.sources.iter().find(|s| s.id == v.id && !v.retired), listener) {
                (Some(s), Some(at)) => {
                    let gain = s.sound.gain;
                    gain * s.strength * v.up * v.up * zone_gain(&s.sound, offset_vec(s.at - at).length() as f32)
                }
                _ => 0.0,
            };
            let (from, step) = (v.gain, (target - v.gain) / CHUNK as f32);
            v.gain = target;
            if from == 0.0 && target == 0.0 {
                // Out of earshot: not rendered, only moved on, so it costs nothing and fades in where it would be.
                v.plays.skip();
                continue;
            }
            v.plays.fill(&self.blobs, now, heard, &mut self.left, &mut self.right);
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
pub(crate) fn start(trial: &mut super::AudioTrial, settings: Settings, blobs: Blobs) -> Option<WorldSound> {
    let sink = trial.world_sink()?;
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let spawned = std::thread::Builder::new().name("pe-world-sound".into()).spawn(move || {
        let mut r = Renderer::new(sink, Some(settings), blobs);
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

    fn no_blobs() -> Blobs {
        Arc::new(|_| None)
    }

    fn dawn_position(v: &Voice) -> u64 {
        match &v.plays {
            Plays::Dawn { stream, .. } => stream.position() as u64,
            Plays::Clips { .. } => panic!("a file"),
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
        let mut r = Renderer::new(sink, None, no_blobs());
        let sound = dawn(false);
        let id = ObjectId::from_u128(5);
        tap.publish(
            [(id, Pos::ORIGIN, &sound)].into_iter(),
            Pos::ORIGIN,
            1.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
        r.tick();
        assert_eq!(bus.pcm.len(), 2 * AHEAD, "rendered ahead");
        let mut stereo = [0.0; BLOCK * 2];
        bus.render(&mut stereo);
        assert!(stereo.iter().all(|&x| x == 0.0), "the white void is silent");
        tap.publish(
            [(id, Pos::ORIGIN, &sound)].into_iter(),
            Pos::ORIGIN,
            0.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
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
        tap.publish(std::iter::empty(), Pos::ORIGIN, 0.0, When::now(Duration::ZERO), &Edge::default());
        r.tick();
        assert_eq!(r.voices.len(), 1, "kept until its fade-out chunk is rendered");
        for _ in 0..CHUNK / BLOCK {
            bus.render(&mut stereo);
        }
        r.tick();
        assert!(r.voices.is_empty());
    }

    /// The game's sound setting covers the other game sounds too: off brings a block down to silence without a step, and
    /// the next is silent; at 100 % they are untouched.
    #[test]
    fn turning_the_games_sound_off_silences_the_other_sounds() {
        let (mut bus, sink) = bus(Tap::default(), Listener::default());
        let settings = Settings::in_memory();
        let mut r = Renderer::new(sink, Some(settings.clone()), no_blobs());
        r.tick();
        let mut stereo = [0.5; BLOCK * 2];
        bus.level(&mut stereo);
        assert!(stereo.iter().all(|&x| x == 0.5));
        settings.set(pe_app::launch::SOUND_ON, pe_app::settings::SettingValue::Bool(false)).unwrap();
        r.tick();
        bus.level(&mut stereo);
        assert!(stereo[0] > 0.49 && stereo[BLOCK - 1].abs() < 1e-6 && stereo[2 * BLOCK - 1].abs() < 1e-6, "ramped");
        stereo = [0.5; BLOCK * 2];
        bus.level(&mut stereo);
        assert!(stereo.iter().all(|&x| x == 0.0));
    }

    /// A source beyond 1.5 times its radius is skipped, not rendered, and fades in from silence when the listener
    /// comes back within it.
    #[test]
    fn a_source_out_of_earshot_costs_nothing_and_fades_in_on_return() {
        let tap = Tap::default();
        let listener: Listener = Arc::new(Mutex::new(Some(WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY })));
        let (mut bus, sink) = bus(tap.clone(), listener);
        let mut r = Renderer::new(sink, None, no_blobs());
        let sound = dawn(false);
        let id = ObjectId::from_u128(9);
        let far = Pos::ORIGIN.checked_add(pe_seams::Offset([100.0, 0.0, 0.0])).unwrap();
        tap.publish([(id, far, &sound)].into_iter(), Pos::ORIGIN, 0.0, When::now(Duration::ZERO), &Edge::default());
        let mut stereo = [0.0; BLOCK * 2];
        for _ in 0..8 {
            r.tick();
            bus.render(&mut stereo);
        }
        assert_eq!(r.fills, 0, "nothing rendered out of earshot");
        assert!(dawn_position(&r.voices[0]) > 0, "yet it moved on");
        assert!(stereo.iter().all(|&x| x == 0.0));
        tap.publish(
            [(id, Pos::ORIGIN, &sound)].into_iter(),
            Pos::ORIGIN,
            0.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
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
        let mut r = Renderer::new(sink, None, no_blobs());
        let (id, mut sound) = (ObjectId::from_u128(3), dawn(false));
        tap.publish(
            [(id, Pos::ORIGIN, &sound)].into_iter(),
            Pos::ORIGIN,
            0.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
        r.tick();
        sound.seed = 5;
        tap.publish(
            [(id, Pos::ORIGIN, &sound)].into_iter(),
            Pos::ORIGIN,
            0.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
        r.tick();
        assert_eq!(r.voices.len(), 2, "both while the ring is full");
        let mut stereo = [0.0; BLOCK * 2];
        for _ in 0..2 * CHUNK / BLOCK {
            bus.render(&mut stereo);
        }
        r.tick();
        assert_eq!(r.voices.len(), 1, "the old variation dropped once faded");
        assert!(matches!(r.voices[0].plays, Plays::Dawn { seed: 5, .. }) && !r.voices[0].retired);
        assert!(r.voices[0].gain > 0.0, "the new one playing");
    }

    /// A clip whose file is in the world's store is heard at the place the world gives; paused, or with no new view for
    /// half a second, it is silent.
    #[test]
    fn a_clip_plays_from_the_world_s_store_while_the_world_moves_on() {
        let store = pe_world::BlobStore::default();
        let (r, _) = pe_world::file::take_in(&mut &tone_wav()[..], &store).expect("taken in");
        let mut clips = SoundClips {
            files: [pe_seams::BlobRef(pe_seams::Hash(r.hash)); SoundClips::MAX],
            lengths_us: [2_000_000; SoundClips::MAX],
            count: 1,
            gap_us: 0,
            repeats: false,
            playing: true,
            at_us: 500_000,
            by: pe_seams::MemberKey([4; 32]),
        };
        let energy = |clips: SoundClips, when: When| {
            let tap = Tap::default();
            let listener: Listener =
                Arc::new(Mutex::new(Some(WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY })));
            let (mut bus, sink) = bus(tap.clone(), listener);
            let blobs = store.clone();
            let mut r = Renderer::new(sink, None, Arc::new(move |h| blobs.get_by_hash(h)));
            let sound = pe_seams::Sound { generator: SoundGenerator::Clips(Arc::new(clips)), ..dawn(false) };
            tap.publish(
                [(ObjectId::from_u128(4), Pos::ORIGIN, &sound)].into_iter(),
                Pos::ORIGIN,
                0.0,
                when,
                &Edge::default(),
            );
            r.tick();
            let mut stereo = [0.0; BLOCK * 2];
            (0..AHEAD / BLOCK).for_each(|_| bus.render(&mut stereo));
            stereo.iter().map(|x| x * x).sum::<f32>()
        };
        let now = When::now(Duration::ZERO);
        assert!(energy(clips, now) > 1.0);
        assert_eq!(energy(SoundClips { at_us: 2_000_000, ..clips }, now), 0.0, "ended");
        assert_eq!(
            energy(clips, When::now(2 * STALLED)),
            0.0,
            "the world stands still, though its last view is still drawn"
        );
        clips.playing = false;
        assert_eq!(energy(clips, now), 0.0, "paused");
    }

    /// Beyond where it is looked for, a sound is silent, or a thousandth of its level. A paused one isn't looked for.
    #[test]
    fn a_sound_is_looked_for_as_far_as_it_is_heard() {
        for spatial in [false, true] {
            let s = dawn(spatial);
            let to = heard_to(&s).expect("it sounds");
            assert!(zone_gain(&s, to * 1.001) * s.gain * f32::from(u8::from(spatial)) <= 0.001, "{spatial}, {to}");
            assert!(spatial || zone_gain(&s, to) == 0.0 && zone_gain(&s, to * 0.9) > 0.0, "{to}");
        }
        assert_eq!(heard_to(&pe_seams::Sound { gain: 0.0, ..dawn(true) }), None);
        assert_eq!(heard_to(&pe_seams::Sound { radius: f32::NAN, ..dawn(true) }), None);
    }

    /// Paused and ended songs near the listener leave the places to one that plays farther off; a gap in a list keeps its.
    #[test]
    fn a_song_that_plays_isn_t_crowded_out_by_silent_ones() {
        let clips = |playing, at_us, repeats| SoundClips {
            files: [pe_seams::BlobRef(pe_seams::Hash([7; 32])); SoundClips::MAX],
            lengths_us: [2_000_000; SoundClips::MAX],
            count: 1,
            gap_us: 1_000_000,
            repeats,
            playing,
            at_us,
            by: pe_seams::MemberKey([4; 32]),
        };
        let sound = |c| pe_seams::Sound { generator: SoundGenerator::Clips(Arc::new(c)), ..dawn(false) };
        let (paused, over) = (sound(clips(false, 0, true)), sound(clips(true, 2_000_000, false)));
        let (gap, plays) = (sound(clips(true, 2_100_000, true)), sound(clips(true, 0, false)));
        let far = Pos::ORIGIN.checked_add(pe_seams::Offset([5.0, 0.0, 0.0])).unwrap();
        let near = (0..2 * MAX_SOURCES).map(|i| (i as u128, Pos::ORIGIN, if i % 2 == 0 { &paused } else { &over }));
        let tap = Tap::default();
        let objects = near.chain([(98, far, &gap), (99, far, &plays)]);
        tap.publish(
            objects.map(|(id, at, s)| (ObjectId::from_u128(id + 1), at, s)),
            Pos::ORIGIN,
            0.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
        let heard: Vec<ObjectId> = tap.sources.lock().unwrap().iter().map(|s| s.id).collect();
        assert_eq!(heard, [ObjectId::from_u128(99), ObjectId::from_u128(100)]);
    }

    /// Two seconds of a loud 16-bit mono tone at 48 kHz.
    fn tone_wav() -> Vec<u8> {
        let n = 96_000u32;
        let mut b = b"RIFF".to_vec();
        b.extend_from_slice(&(36 + 2 * n).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00");
        b.extend_from_slice(&48_000u32.to_le_bytes());
        b.extend_from_slice(&96_000u32.to_le_bytes());
        b.extend_from_slice(b"\x02\x00\x10\x00data");
        b.extend_from_slice(&(2 * n).to_le_bytes());
        b.extend((0..n).flat_map(|i| (((f64::from(i) * 0.06).sin() * 16_000.0) as i16).to_le_bytes()));
        b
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
            let mut r = Renderer::new(sink, None, no_blobs());
            let ids: Vec<_> = (0..audible + silent).map(|i| ObjectId::from_u128(i as u128 + 1)).collect();
            let at = |i: usize| if i < audible { Pos::ORIGIN } else { far };
            tap.publish(
                ids.iter().enumerate().map(|(i, &id)| (id, at(i), &sound)),
                Pos::ORIGIN,
                0.0,
                When::now(Duration::ZERO),
                &Edge::default(),
            );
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
        tap.publish(
            far.iter().map(|&(id, _, i)| (id, at(39 - i), &sound)),
            Pos::ORIGIN,
            0.0,
            When::now(Duration::ZERO),
            &Edge::default(),
        );
        let list = tap.sources.lock().unwrap();
        assert_eq!(list.len(), MAX_SOURCES);
        assert_eq!(list[0].id, ObjectId::from_u128(40), "the nearest first");
    }

    /// A sound goes out towards the edge of what is there, and past it takes no place among those that are heard. Without
    /// an edge nothing changes.
    #[test]
    fn a_sound_goes_out_towards_the_edge() {
        let at = |x: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, 0.0, 0.0])).unwrap();
        let sound = pe_seams::Sound { radius: 1000.0, ..dawn(false) };
        let id = |n: u32| ObjectId::from_u128(u128::from(n) + 1);
        let places = [10.0, 48.0, 65.0, 66.0].map(at);
        // Cells of 32 m, and one too large for any of it to be out.
        let levels = [-5, -5, -5, 0];
        let cells = (0..4).map(|n| (id(n), places[n as usize].cell(levels[n as usize]).unwrap())).collect();
        let edge = Edge { cells: Arc::new(cells), ..Default::default() };
        let gains = |edge: Edge| {
            let tap = Tap::default();
            let me = WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
            let (_bus, sink) = bus(tap.clone(), Arc::new(Mutex::new(Some(me))));
            let mut r = Renderer::new(sink, None, no_blobs());
            let heard = (0..4).map(|n| (id(n), places[n as usize], &sound));
            tap.publish(heard, Pos::ORIGIN, 0.0, When::now(Duration::ZERO), &edge);
            r.tick();
            r.voices.iter().map(|v| (v.id, v.gain)).collect::<Vec<_>>()
        };
        assert_eq!(gains(Edge::default()), [0, 1, 2, 3].map(|n| (id(n), 1.0)));
        assert_eq!(gains(edge), [(id(0), 1.0), (id(1), 0.5), (id(3), 1.0)]);
    }

    /// A sound that comes with its place comes up over the time its thing fades in. One made there, and another sound of
    /// one that is there, begin at once.
    #[test]
    fn a_sound_comes_up_with_its_place() {
        let tap = Tap::default();
        let (came, made) = (ObjectId::from_u128(1), ObjectId::from_u128(2));
        let edge = Edge { with_place: Arc::new([came].into_iter().collect()), ..Default::default() };
        let me = WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let (mut bus, sink) = bus(tap.clone(), Arc::new(Mutex::new(Some(me))));
        let mut r = Renderer::new(sink, None, no_blobs());
        let mut sound = dawn(false);
        let mut stereo = [0.0; BLOCK * 2];
        let mut gains = Vec::new();
        for _ in 0..100 {
            let heard = [came, made].map(|id| (id, Pos::ORIGIN, &sound));
            tap.publish(heard.into_iter(), Pos::ORIGIN, 0.0, When::now(Duration::ZERO), &edge);
            r.tick();
            gains.push(r.voices.iter().map(|v| v.gain).collect::<Vec<_>>());
            for _ in 0..CHUNK / BLOCK {
                bus.render(&mut stereo);
            }
        }
        // The first tick renders what the ring holds, 85 ms, and each after it a chunk of 5.
        assert!(gains[0][0] > 0.0 && gains[0][0] < 0.1, "{:?}", gains[0]);
        assert!(gains.iter().all(|g| g[1] == 1.0), "one made there is at once at its level");
        assert!(gains.windows(2).all(|w| w[1][0] >= w[0][0] && w[1][0] - w[0][0] < 0.04), "it jumps");
        let ticks = gains.iter().filter(|g| g[0] < 1.0).count();
        assert!((35..=45).contains(&ticks), "215 ms after the first tick, in chunks of 5.3: {ticks}");
        sound.seed = 7;
        tap.publish([(came, Pos::ORIGIN, &sound)].into_iter(), Pos::ORIGIN, 0.0, When::now(Duration::ZERO), &edge);
        for _ in 0..2 {
            for _ in 0..CHUNK / BLOCK {
                bus.render(&mut stereo);
            }
            r.tick();
        }
        assert_eq!(r.voices.iter().map(|v| (v.id, v.gain)).collect::<Vec<_>>(), [(came, 1.0)], "its new sound");
    }
}
