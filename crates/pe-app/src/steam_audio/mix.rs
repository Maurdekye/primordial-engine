//! Procedural impact voices and the fixed-block Steam Audio mix.

use std::f32::consts::TAU;
use std::path::Path;
use std::time::Instant;

use glam::{DVec3, Vec3 as Direction};
use pe_app::click::{self, Click};
use pe_render::pose::{WorldPose, offset_vec};
use pe_seams::{Offset, Pos};

use super::phonon::{Orientation, Spatializer, Vec3};
use super::voicemix::{VOICE_SLOTS, VoiceBus};

pub(super) const RATE: u32 = 48_000;
pub(super) const BLOCK: usize = 128;
pub(super) const DIRECT: usize = 8;
pub(super) const DEFAULT_VOICE_CAP: usize = 128;
pub(super) const MAX_VOICES: usize = 512;
const BED_CHANNELS: usize = 4;
const MAX_DISTANCE: f32 = 80.0;
const TONE_PERIOD: usize = 2048;
// An incumbent retains its direct slot until a challenger is more than 10% closer.
const DIRECT_DISTANCE_BIAS_SQ: f32 = 0.9 * 0.9;
pub(super) const MASTER_GAIN: f32 = 0.5;
const LIMIT_KNEE: f32 = 0.30;
const OUTPUT_CEILING: f32 = 0.42;
/// Voices join after the sounds' master stage above, at the level they were decoded at, so 100 % is the speaker's own
/// level and 200 % twice it (the 12-21 two-player test: too quiet even at 200 %). The sum is only limited near full
/// scale; sounds alone never reach this knee.
const VOICE_KNEE: f32 = 0.70;
const VOICE_CEILING: f32 = 0.95;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Material {
    Wood,
    Metal,
}

/// Local-only impact data at the audio boundary. The presentation adapter
/// decides when a hit is admitted, then supplies its position and character.
#[derive(Clone, Copy)]
pub(super) struct Impact {
    pub at: Pos,
    pub material: Material,
    pub size_m: f32,
    pub strength: f32,
    pub submitted: Instant,
}

struct Voice {
    id: u64,
    impact: Impact,
    gain: f32,
    pitch: f32,
    sample: f32,
    pending_onset: bool,
}

#[derive(Clone, Copy)]
struct Source {
    id: u64,
    index: usize,
    relative: Direction,
    distance_sq: f32,
    direct_rank: f32,
    encoder: Option<usize>,
    synthetic: bool,
}

pub(super) struct Mixer {
    sdk: Spatializer,
    /// Voice chat's sources (AV1), on binaural effects DIRECT.. DIRECT + VOICE_SLOTS.
    voice: Option<VoiceBus>,
    /// The world's sound sources (worldsound.rs), set once the bus is made.
    world: Option<super::worldsound::WorldBus>,
    /// The in-game keyboard's click, at the game's sound level.
    click: Click,
    voice_cap: usize,
    voices: Vec<Voice>,
    sources: Vec<Source>,
    synthetic: Vec<Pos>,
    direct: [Option<u64>; DIRECT],
    // Sorted by source ID for lookup. The scratch map is reused across blocks.
    bed_slots: Vec<(u64, usize)>,
    next_bed_slots: Vec<(u64, usize)>,
    next_id: u64,
    samples: usize,
    waveforms: [Vec<f32>; 2],
    tone: [f32; TONE_PERIOD],
    mono: [f32; BLOCK],
    wet: [f32; BLOCK * 2],
    encoded: [f32; BLOCK * BED_CHANNELS],
    bed: [f32; BLOCK * BED_CHANNELS],
    pub stereo: [f32; BLOCK * 2],
    /// The voices' own block, laid out as `stereo`: they skip the sounds' master stage ([`output_sample`]).
    pub speech: [f32; BLOCK * 2],
    pub onsets: Vec<Instant>,
    pub stolen: u64,
    pub rejected: u64,
    pub peak_voices: usize,
}

impl Mixer {
    pub fn new(path: &Path, voice_cap: usize, synthetic_count: usize, voice: Option<VoiceBus>) -> Result<Self, String> {
        Ok(Self {
            sdk: Spatializer::open(path, RATE, BLOCK, DIRECT + VOICE_SLOTS, voice_cap - DIRECT, 1)?,
            voice,
            world: None,
            click: Click::new(RATE, click::pressed()),
            voice_cap,
            voices: Vec::with_capacity(voice_cap),
            sources: Vec::with_capacity(voice_cap),
            synthetic: Vec::with_capacity(synthetic_count),
            direct: [None; DIRECT],
            bed_slots: Vec::with_capacity(voice_cap - DIRECT),
            next_bed_slots: Vec::with_capacity(voice_cap - DIRECT),
            next_id: 1,
            samples: 0,
            waveforms: [waveform(Material::Wood), waveform(Material::Metal)],
            tone: std::array::from_fn(|i| (TAU * i as f32 / TONE_PERIOD as f32).sin()),
            mono: [0.0; BLOCK],
            wet: [0.0; BLOCK * 2],
            encoded: [0.0; BLOCK * BED_CHANNELS],
            bed: [0.0; BLOCK * BED_CHANNELS],
            stereo: [0.0; BLOCK * 2],
            speech: [0.0; BLOCK * 2],
            onsets: Vec::with_capacity(voice_cap),
            stolen: 0,
            rejected: 0,
            peak_voices: 0,
        })
    }

    /// Adds the world-sound bus to the mix.
    pub fn set_world(&mut self, world: super::worldsound::WorldBus) {
        self.world = Some(world);
    }

    pub fn place_synthetic(&mut self, origin: Pos, count: usize) {
        for i in 0..count {
            let angle = i as f64 * 2.399_963_23;
            let radius = 1.5 + i as f64 * 0.035;
            let offset = Offset([radius * angle.sin(), 0.25 * (angle * 2.0).sin(), -radius * angle.cos()]);
            if let Ok(at) = origin.checked_add(offset) {
                self.synthetic.push(at);
            }
        }
    }

    pub fn admit(&mut self, impact: Impact, listener: Pos) {
        let gain = (0.028 * impact.strength.sqrt()).min(0.18);
        let pitch = impact.size_m.clamp(0.04, 4.0).powf(-0.32).clamp(0.5, 2.0);
        let distance = offset_vec(impact.at - listener).length() as f32;
        if !gain.is_finite() || gain <= 0.0 || !pitch.is_finite() || distance >= MAX_DISTANCE {
            self.rejected += 1;
            return;
        }
        let voice = Voice { id: self.next_id, impact, gain, pitch, sample: 0.0, pending_onset: true };
        self.next_id += 1;
        if self.voices.len() < self.voice_cap {
            self.voices.push(voice);
            return;
        }
        let (quietest, priority) = self
            .voices
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let distance = offset_vec(v.impact.at - listener).length() as f32;
                (i, v.gain * attenuation(distance) / (1.0 + v.sample / 1024.0))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("a full voice pool");
        if gain * attenuation(distance) > priority {
            self.voices[quietest] = voice;
            self.stolen += 1;
        } else {
            self.rejected += 1;
        }
    }

    pub fn active_voices(&self) -> usize {
        self.sources.len()
    }

    /// A block before any view has drawn: voices only, centred ([`VoiceBus::render_unplaced`]).
    pub fn render_unplaced(&mut self) {
        self.stereo.fill(0.0);
        self.speech.fill(0.0);
        self.onsets.clear();
        if let Some(voice) = &mut self.voice {
            voice.render_unplaced(&mut self.speech);
        }
    }

    pub fn render(&mut self, listener: WorldPose) {
        self.stereo.fill(0.0);
        self.speech.fill(0.0);
        self.bed.fill(0.0);
        self.sources.clear();
        self.onsets.clear();
        for (index, voice) in self.voices.iter().enumerate() {
            self.sources.push(source(voice.id, index, voice.impact.at, listener.pos, false));
        }
        let synthetic = self.synthetic.len().saturating_sub(self.sources.len());
        for (i, &at) in self.synthetic.iter().take(synthetic).enumerate() {
            self.sources.push(source(u64::MAX - i as u64, i, at, listener.pos, true));
        }
        self.peak_voices = self.peak_voices.max(self.sources.len());
        self.assign_effects();
        let rotation = listener.rot.as_quat();
        for (index, source) in self.sources.iter().enumerate() {
            let direction = source.relative.try_normalize().unwrap_or(Direction::NEG_Z);
            let gain = attenuation(source.distance_sq.sqrt());
            if source.synthetic {
                let step = 5 + 23 * source.index % 40;
                let phase = self.samples.wrapping_mul(step) + source.index * 13;
                for (i, out) in self.mono.iter_mut().enumerate() {
                    *out = 0.003 * gain * self.tone[(phase + i * step) & (TONE_PERIOD - 1)];
                }
            } else {
                let voice = &mut self.voices[source.index];
                let wave = &self.waveforms[voice.impact.material as usize];
                for out in &mut self.mono {
                    let sample = voice.sample as usize;
                    let fraction = voice.sample.fract();
                    *out = wave.get(sample).map_or(0.0, |&a| {
                        let b = wave.get(sample + 1).copied().unwrap_or(0.0);
                        (a + fraction * (b - a)) * voice.gain * gain
                    });
                    voice.sample += voice.pitch;
                }
                if gain > 0.0 && std::mem::take(&mut voice.pending_onset) {
                    self.onsets.push(voice.impact.submitted);
                }
            }
            if index < DIRECT {
                let slot = self.direct.iter().position(|id| *id == Some(source.id)).expect("assigned above");
                let relative = rotation.inverse() * direction;
                self.sdk.binaural(slot, ipl(relative), false, &mut self.mono, &mut self.wet);
                add(&mut self.stereo, &self.wet);
            } else {
                let encoder = source.encoder.expect("bed encoder assigned above");
                self.sdk.encode(encoder, ipl(direction), &mut self.mono, &mut self.encoded);
                add(&mut self.bed, &self.encoded);
            }
        }
        self.voices.retain(|voice| (voice.sample as usize) < self.waveforms[voice.impact.material as usize].len());
        let orientation = Orientation {
            right: ipl(rotation * Direction::X),
            up: ipl(rotation * Direction::Y),
            ahead: ipl(rotation * Direction::NEG_Z),
            origin: Vec3::default(),
        };
        self.sdk.decode(orientation, &mut self.bed, &mut self.wet);
        add(&mut self.stereo, &self.wet);
        if let Some(voice) = &mut self.voice {
            voice.render(&self.sdk, listener, &mut self.speech);
        }
        // Above the world's level, or it would ignore the game's sound level.
        let (left, right) = self.stereo.split_at_mut(BLOCK);
        self.click.add(click::pressed(), left, right);
        if let Some(world) = &mut self.world {
            world.level(&mut self.stereo);
            world.render(&mut self.stereo);
        }
        self.samples = (self.samples + BLOCK) & (TONE_PERIOD - 1);
    }

    fn assign_effects(&mut self) {
        for source in &mut self.sources {
            if self.direct.contains(&Some(source.id)) {
                source.direct_rank *= DIRECT_DISTANCE_BIAS_SQ;
            }
        }
        self.sources.sort_unstable_by(|a, b| a.direct_rank.total_cmp(&b.direct_rank).then(a.id.cmp(&b.id)));
        let direct_count = self.sources.len().min(DIRECT);
        let (direct, bed) = self.sources.split_at_mut(direct_count);
        let last = self.direct;
        for slot in &mut self.direct {
            if !direct.iter().any(|source| Some(source.id) == *slot) {
                *slot = None;
            }
        }
        for source in direct {
            if !self.direct.contains(&Some(source.id)) {
                let slot = self.direct.iter_mut().find(|slot| slot.is_none()).expect("at most eight direct sources");
                *slot = Some(source.id);
            }
        }
        for (index, id) in self.direct.iter().enumerate() {
            if *id != last[index] {
                self.sdk.reset_binaural(index);
            }
        }

        // Reserve surviving encoders before assigning new ones, even if the spatial order has changed.
        let mut used = [false; MAX_VOICES - DIRECT];
        for source in &mut *bed {
            if let Ok(index) = self.bed_slots.binary_search_by_key(&source.id, |&(id, _)| id) {
                let slot = self.bed_slots[index].1;
                used[slot] = true;
                source.encoder = Some(slot);
            }
        }
        let mut free =
            used[..self.voice_cap - DIRECT].iter().enumerate().filter_map(|(slot, used)| (!used).then_some(slot));
        self.next_bed_slots.clear();
        for source in bed {
            let slot = *source.encoder.get_or_insert_with(|| {
                let slot = free.next().expect("at most voice_cap - DIRECT bed sources");
                self.sdk.reset_encoder(slot);
                slot
            });
            self.next_bed_slots.push((source.id, slot));
        }
        self.next_bed_slots.sort_unstable_by_key(|&(id, _)| id);
        std::mem::swap(&mut self.bed_slots, &mut self.next_bed_slots);
    }
}

fn source(id: u64, index: usize, at: Pos, listener: Pos, synthetic: bool) -> Source {
    let relative = offset_vec(at - listener).clamp(DVec3::splat(-1e6), DVec3::splat(1e6)).as_vec3();
    let distance_sq = relative.length_squared();
    Source { id, index, relative, distance_sq, direct_rank: distance_sq, encoder: None, synthetic }
}

/// The device's sample from a finite one of the sounds (`Mixer::stereo`) and of the voices (`Mixer::speech`): the sounds
/// under their bus gain and soft knee, the voices on top at their own level, and whether either was limited.
pub(super) fn output_sample(sounds: f32, speech: f32) -> (f32, bool) {
    let (sounds, sounds_limited) = soft_limit(sounds * MASTER_GAIN, LIMIT_KNEE, OUTPUT_CEILING);
    let (output, limited) = soft_limit(sounds + speech, VOICE_KNEE, VOICE_CEILING);
    (output, limited || sounds_limited)
}

/// `x` untouched up to `knee`, bent smoothly towards `ceiling` beyond it.
fn soft_limit(x: f32, knee: f32, ceiling: f32) -> (f32, bool) {
    let limited = x.abs() > knee;
    let output = if limited {
        let range = ceiling - knee;
        (knee + range * ((x.abs() - knee) / range).tanh()).copysign(x)
    } else {
        x
    };
    (output.clamp(-ceiling, ceiling), limited)
}

fn ipl(v: Direction) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn attenuation(distance: f32) -> f32 {
    (1.0 - distance / MAX_DISTANCE).max(0.0) / (1.0 + distance)
}

fn add(mix: &mut [f32], samples: &[f32]) {
    for (out, &sample) in mix.iter_mut().zip(samples) {
        *out += sample;
    }
}

fn waveform(material: Material) -> Vec<f32> {
    let (duration, modes) = match material {
        Material::Wood => (0.11, [(210.0, 0.55, 48.0), (430.0, 0.28, 75.0), (790.0, 0.17, 110.0)]),
        Material::Metal => (0.42, [(410.0, 0.46, 15.0), (1_031.0, 0.32, 24.0), (1_843.0, 0.22, 37.0)]),
    };
    let frames = (duration * RATE as f32) as usize;
    (0..frames)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let attack = (t * 1750.0).min(1.0);
            let release = ((frames - i) as f32 / 240.0).min(1.0);
            attack * release * modes.iter().map(|&(f, a, d)| a * (TAU * f * t).sin() * (-d * t).exp()).sum::<f32>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_gain_preserves_small_signals_and_soft_limits_loud_ones() {
        assert_eq!(output_sample(0.0, 0.0), (0.0, false));
        assert_eq!(output_sample(0.2, 0.0), (0.1, false));
        let (loud, limited) = output_sample(0.8, 0.0);
        assert!(limited && loud > LIMIT_KNEE && loud < OUTPUT_CEILING);
        assert_eq!(output_sample(-0.8, 0.0), (-loud, true));
        assert!(output_sample(10.0, 0.0).0 <= OUTPUT_CEILING);
    }

    /// Point 9 of the 12-21 two-player test: a voice at 100 % plays at the level it was decoded at, and louder sounds
    /// around it neither halve it nor push the output past full scale.
    #[test]
    fn a_voice_plays_at_its_own_level_beside_the_sounds() {
        assert_eq!(output_sample(0.0, 0.5), (0.5, false));
        assert_eq!(output_sample(0.2, -0.5), (-0.4, false));
        let (both, limited) = output_sample(10.0, 0.9);
        assert!(limited && both > 0.9 && both <= VOICE_CEILING, "{both}");
        assert!(output_sample(-10.0, -10.0).0 >= -VOICE_CEILING);
    }

    #[test]
    #[ignore = "requires the pinned Steam Audio SDK at PE_STEAM_AUDIO_LIB"]
    fn crowded_impact_mix() {
        let path = std::env::var_os("PE_STEAM_AUDIO_LIB").expect("path to Steam Audio 4.8.1");
        let pinned = super::super::verified_library(Path::new(&path)).unwrap();
        let mut mix = Mixer::new(pinned.load_path(), DEFAULT_VOICE_CAP, 0, None).unwrap();
        let at = Pos::ORIGIN.checked_add(Offset([0.0, 0.0, -0.75])).unwrap();
        let listener = WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let mut raw_peak = 0.0f32;
        let mut peak = 0.0f32;
        let mut limited_samples = 0;
        let mut old_hard_clipped = 0;
        let mut remaining = DEFAULT_VOICE_CAP;
        for _ in 0..(RATE as usize / BLOCK / 2) {
            let count = remaining.min(super::super::MAX_ADMITS_PER_BLOCK);
            for i in 0..count {
                let material = if i % 2 == 0 { Material::Wood } else { Material::Metal };
                mix.admit(
                    Impact { at, material, size_m: 0.30, strength: 25.0, submitted: Instant::now() },
                    listener.pos,
                );
            }
            remaining -= count;
            mix.render(listener);
            for raw in mix.stereo {
                assert!(raw.is_finite());
                let (sample, limited) = output_sample(raw, 0.0);
                raw_peak = raw_peak.max(raw.abs());
                peak = peak.max(sample.abs());
                limited_samples += usize::from(limited);
                old_hard_clipped += usize::from(raw.abs() > OUTPUT_CEILING);
            }
        }
        println!(
            "crowded mix: voices={} raw_peak={raw_peak:.6} pre_mute_peak={peak:.6} limited_samples={limited_samples} legacy_hard_clipped={old_hard_clipped}",
            mix.peak_voices
        );
        assert_eq!(mix.peak_voices, DEFAULT_VOICE_CAP);
        assert!(raw_peak > OUTPUT_CEILING && limited_samples > 0 && peak <= OUTPUT_CEILING);
    }
}
