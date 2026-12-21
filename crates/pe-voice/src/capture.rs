//! The send side's DSP chain (voice-design.md 2), device-free: mono 48 kHz in 10 ms blocks, then an 80 Hz high-pass,
//! the mic gain, noise suppression with its voice-activity probability, a voice-activation gate with a hangover, and
//! 20 ms frames out to the encoder, each stamped with its frame index.
//!
//! The frame index counts every 20 ms of capture since the stream's epoch began, sent or not, so a gap in what the
//! receiver gets is a gap in time (jitter.rs). While the gate is closed nothing is encoded or sent; the receiver
//! conceals briefly, then stops (its talkspurt ends).

use crate::FRAME_SAMPLES;

/// Samples in one 10 ms block (the noise suppressor's frame).
pub const BLOCK: usize = FRAME_SAMPLES / 2;
/// The gate opens above this voice probability.
pub const GATE_OPEN: f32 = 0.6;
/// And stays open this long after the last block above it: 300 ms.
pub const HANGOVER_BLOCKS: u32 = 30;

/// Automatic gain control, when on (`Capture::set_auto_gain`): speech is brought to about this RMS level, in dBFS.
pub const AGC_TARGET_DB: f32 = -18.0;
/// The gain it may add to a quiet mic, and take from a loud one, in dB.
pub const AGC_MAX_DB: f32 = 20.0;
pub const AGC_MIN_DB: f32 = -20.0;
/// No sample leaves the chain above this while it is on: a loud burst is held down at once, not over seconds.
pub const AGC_PEAK: f32 = 0.9;

/// Noise suppression (pe-app wires nnnoiseless): cleans one 10 ms block in place and returns the probability that
/// it holds voice, 0 to 1.
pub trait Denoise {
    fn process(&mut self, block: &mut [f32; BLOCK]) -> f32;
}

/// No suppression; every block counts as voice. For push-to-talk and for tests.
pub struct NoDenoise;

impl Denoise for NoDenoise {
    fn process(&mut self, _: &mut [f32; BLOCK]) -> f32 {
        1.0
    }
}

/// RNNoise's suppressor (nnnoiseless, pure Rust): 10 ms at 48 kHz, its voice probability as the gate's input. It
/// works on samples scaled as 16-bit PCM, so blocks are scaled up and back.
pub struct Rnnoise {
    state: Box<nnnoiseless::DenoiseState<'static>>,
    input: [f32; BLOCK],
    /// Whether to keep the cleaned audio (`voice.noise_suppression`); off, the probability still drives the gate.
    pub clean: bool,
}

impl Default for Rnnoise {
    fn default() -> Self {
        Self { state: nnnoiseless::DenoiseState::new(), input: [0.0; BLOCK], clean: true }
    }
}

impl Denoise for Rnnoise {
    fn process(&mut self, block: &mut [f32; BLOCK]) -> f32 {
        for (i, x) in block.iter().enumerate() {
            self.input[i] = x * 32_768.0;
        }
        let mut out = [0f32; BLOCK];
        let p = self.state.process_frame(&mut out, &self.input);
        if self.clean {
            for (b, o) in block.iter_mut().zip(out) {
                *b = o / 32_768.0;
            }
        }
        p
    }
}

/// Automatic gain control (the 12-21 two-player test, point 9: voices too quiet). It measures the speech level only
/// on blocks the suppressor calls voice, so noise and silence never pull the gain up, and moves the gain towards
/// `AGC_TARGET_DB` slowly.
#[derive(Clone, Copy)]
struct Agc {
    on: bool,
    /// Another player's voice is playing here ([`Capture::set_others_playing`]).
    others: bool,
    /// Added to the target: the mic-gain setting, which the measured level would otherwise cancel.
    offset_db: f32,
    /// The speech level so far, dBFS RMS: `None` until the first voice block.
    level_db: Option<f32>,
    /// Voice blocks in a row too quiet to count (`AGC_ASIDE_DB`).
    asides: u32,
    gain_db: f32,
    /// What the peak limit takes off the gain now, as a factor: 1 when nothing.
    limit: f32,
    /// The whole gain on the last sample sent, as a factor: the next block ramps from it.
    applied: f32,
}

/// How fast the speech level follows each voice block (about half a second).
const AGC_LEVEL_FOLLOW: f32 = 0.02;
/// How far the gain moves in one 10 ms block: up 10 dB/s, down 30 dB/s, so a loud talker is caught sooner than a quiet
/// one is lifted.
const AGC_UP_DB: f32 = 0.1;
const AGC_DOWN_DB: f32 = 0.3;
/// A voice block this far under the speech level doesn't count towards it: an aside, someone else in the room, a
/// headset's speakers leaking into its mic. After `AGC_RELEARN` of them in a row (5 s of voice) the level starts over
/// there, so one loud thump taken for speech can't keep a quiet speaker down for good.
const AGC_ASIDE_DB: f32 = 15.0;
const AGC_RELEARN: u32 = 500;
/// How much of the peak limit is given back each block: most of it within 0.2 s, so it doesn't follow each vowel's peaks.
const AGC_LIMIT_RELEASE: f32 = 0.1;
/// A block reaches its gain over its first 2 ms: a gain that jumped would click.
const AGC_RAMP: usize = 96;

impl Default for Agc {
    fn default() -> Self {
        Self {
            on: false,
            others: false,
            offset_db: 0.0,
            level_db: None,
            asides: 0,
            gain_db: 0.0,
            limit: 1.0,
            applied: 1.0,
        }
    }
}

impl Agc {
    fn run(&mut self, block: &mut [f32; BLOCK], voice: bool) {
        if !self.on {
            self.applied = 1.0;
            return;
        }
        if voice {
            self.learn(block);
        }
        let gain = 10f32.powf(self.gain_db / 20.0);
        let peak = block.iter().fold(0f32, |m, x| m.max(x.abs()));
        let limit = if peak * gain > AGC_PEAK { AGC_PEAK / (peak * gain) } else { 1.0 };
        self.limit = limit.min(self.limit + AGC_LIMIT_RELEASE * (1.0 - self.limit));
        let (from, to) = (self.applied, gain * self.limit);
        for (i, x) in block.iter_mut().enumerate() {
            let t = ((i + 1) as f32 / AGC_RAMP as f32).min(1.0);
            // The clamp only meets a peak that comes during the ramp down.
            *x = (*x * (from + (to - from) * t)).clamp(-AGC_PEAK, AGC_PEAK);
        }
        self.applied = to;
    }

    /// Takes a voice block's level, and moves the gain a step towards what that level needs. While another player's
    /// voice is playing, the block may be that voice, leaking from the speakers: it can only lower the gain, never
    /// raise it.
    fn learn(&mut self, block: &[f32; BLOCK]) {
        let rms = (block.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32).sqrt();
        if rms <= 1e-7 {
            return;
        }
        let db = 20.0 * rms.log10();
        let level = match self.level_db {
            None if self.others => return,
            None => db,
            // Not an aside of this speaker's either: it leaves the count of those alone.
            Some(l) if db < l && self.others => return,
            Some(l) if db < l - AGC_ASIDE_DB => {
                self.asides += 1;
                if self.asides < AGC_RELEARN {
                    return;
                }
                db
            }
            Some(l) => l + AGC_LEVEL_FOLLOW * (db - l),
        };
        self.asides = 0;
        self.level_db = Some(level);
        let want = (AGC_TARGET_DB + self.offset_db - level).clamp(AGC_MIN_DB, AGC_MAX_DB);
        let up = if self.others { 0.0 } else { AGC_UP_DB };
        self.gain_db += (want - self.gain_db).clamp(-AGC_DOWN_DB, up);
    }
}

/// A second-order section (RBJ cookbook high-pass), in transposed direct form II.
#[derive(Clone, Copy, Debug)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    /// A Butterworth (Q = 1/sqrt 2) high-pass at `hz` for 48 kHz.
    fn high_pass(hz: f32) -> Self {
        let w = std::f32::consts::TAU * hz / crate::RATE as f32;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let b0 = (1.0 + cos) / 2.0 / a0;
        Self { b: [b0, -2.0 * b0, b0], a: [-2.0 * cos / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// What the chain hands the encoder: a 20 ms frame and its index.
pub struct Frame<'a> {
    pub index: u64,
    pub pcm: &'a [f32; FRAME_SAMPLES],
}

/// The chain for one stream epoch.
pub struct Capture<D: Denoise> {
    denoise: D,
    high_pass: Biquad,
    gain: f32,
    /// Push-to-talk: the gate follows `held` instead of the voice probability.
    push_to_talk: bool,
    held: bool,
    hangover: u32,
    agc: Agc,
    block: [f32; BLOCK],
    block_len: usize,
    frame: [f32; FRAME_SAMPLES],
    /// Blocks in `frame` (0 to 2), and whether the gate was open for any of them.
    halves: usize,
    frame_open: bool,
    next_index: u64,
    pub blocks: u64,
    pub frames_sent: u64,
}

impl<D: Denoise> Capture<D> {
    pub fn new(denoise: D) -> Self {
        Self {
            denoise,
            high_pass: Biquad::high_pass(80.0),
            gain: 1.0,
            push_to_talk: false,
            held: false,
            hangover: 0,
            agc: Agc::default(),
            block: [0.0; BLOCK],
            block_len: 0,
            frame: [0.0; FRAME_SAMPLES],
            halves: 0,
            frame_open: false,
            next_index: 0,
            blocks: 0,
            frames_sent: 0,
        }
    }

    /// The suppressor, for its own settings.
    pub fn denoise_mut(&mut self) -> &mut D {
        &mut self.denoise
    }

    /// The mic gain in dB (the `voice.mic_gain_db` setting). With automatic gain on, it moves the level speech is brought
    /// to.
    pub fn set_gain_db(&mut self, db: f32) {
        self.agc.offset_db = db;
        self.gain = 10f32.powf(db / 20.0);
    }

    /// Automatic gain control (the `voice.auto_gain` setting), off until turned on.
    pub fn set_auto_gain(&mut self, on: bool) {
        self.agc.on = on;
    }

    /// Whether another player's voice is playing here now: automatic gain then never rises, as what the mic hears may be
    /// that voice from the speakers, which would come back to them louder.
    pub fn set_others_playing(&mut self, playing: bool) {
        self.agc.others = playing;
    }

    /// Goes on from the level `last` learned: the same speaker at the same mic, after the chain starts over.
    pub fn keep_auto_gain(&mut self, last: &Self) {
        self.agc = last.agc;
    }

    /// The gain automatic gain control applies now, in dB (0 while it is off).
    pub fn auto_gain_db(&self) -> f32 {
        if self.agc.on { self.agc.gain_db } else { 0.0 }
    }

    pub fn set_push_to_talk(&mut self, on: bool) {
        self.push_to_talk = on;
    }

    /// Whether the push-to-talk binding is held.
    pub fn set_held(&mut self, held: bool) {
        self.held = held;
    }

    /// Whether the gate is open now.
    /// The index the next 20 ms frame will have, sent or not.
    pub fn next_index(&self) -> u64 {
        self.next_index
    }

    pub fn open(&self) -> bool {
        if self.push_to_talk { self.held } else { self.hangover > 0 }
    }

    /// Takes in mono samples; calls `send` with each 20 ms frame the gate lets through.
    pub fn push(&mut self, samples: &[f32], mut send: impl FnMut(Frame<'_>)) {
        for &x in samples {
            self.block[self.block_len] = self.high_pass.run(x * self.gain);
            self.block_len += 1;
            if self.block_len < BLOCK {
                continue;
            }
            self.block_len = 0;
            self.blocks += 1;
            let p = self.denoise.process(&mut self.block);
            self.agc.run(&mut self.block, p > GATE_OPEN);
            if p > GATE_OPEN {
                self.hangover = HANGOVER_BLOCKS;
            } else {
                self.hangover = self.hangover.saturating_sub(1);
            }
            let open = self.open();
            let at = self.halves * BLOCK;
            self.frame[at..at + BLOCK].copy_from_slice(&self.block);
            self.frame_open |= open;
            self.halves += 1;
            if self.halves == 2 {
                let index = self.next_index;
                self.next_index += 1;
                if std::mem::take(&mut self.frame_open) {
                    self.frames_sent += 1;
                    send(Frame { index, pcm: &self.frame });
                }
                self.halves = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test suppressor that reports voice when the block's mean square is over a threshold.
    struct Level(f32);

    impl Denoise for Level {
        fn process(&mut self, block: &mut [f32; BLOCK]) -> f32 {
            let power = block.iter().map(|x| x * x).sum::<f32>() / BLOCK as f32;
            if power > self.0 { 1.0 } else { 0.0 }
        }
    }

    fn tone(hz: f32, amp: f32, samples: usize, from: usize) -> Vec<f32> {
        (from..from + samples).map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin()).collect()
    }

    #[test]
    fn frames_are_numbered_through_gaps_and_the_hangover_holds_the_gate() {
        let mut c = Capture::new(Level(1e-4));
        let mut sent = Vec::new();
        // 200 ms of speech, 500 ms of silence, 200 ms of speech.
        let mut audio = tone(300.0, 0.3, 9_600, 0);
        audio.extend(std::iter::repeat_n(0.0, 24_000));
        audio.extend(tone(300.0, 0.3, 9_600, 33_600));
        c.push(&audio, |f| sent.push(f.index));
        // Speech frames 0-9, the 300 ms hangover's 15 frames (10-24), then speech again at frame 35.
        let expected: Vec<u64> = (0..25).chain(35..45).collect();
        assert_eq!(sent, expected);
    }

    #[test]
    fn the_high_pass_removes_rumble_and_keeps_speech() {
        let mut c = Capture::new(NoDenoise);
        let power = |hz: f32, c: &mut Capture<NoDenoise>| {
            let mut out = Vec::new();
            c.push(&tone(hz, 0.5, 48_000, 0), |f| out.extend_from_slice(f.pcm));
            out[24_000..].iter().map(|x| x * x).sum::<f32>() / 24_000.0
        };
        let rumble = power(20.0, &mut c);
        let speech = power(1_000.0, &mut Capture::new(NoDenoise));
        assert!(rumble < 0.125 * 0.1, "20 Hz kept at {rumble}");
        assert!((speech - 0.125).abs() < 0.01, "1 kHz at {speech}");
    }

    #[test]
    fn push_to_talk_follows_the_binding() {
        let mut c = Capture::new(NoDenoise);
        c.set_push_to_talk(true);
        let mut n = 0;
        c.push(&[0.1; 4_800], |_| n += 1);
        assert_eq!(n, 0);
        c.set_held(true);
        c.push(&[0.1; 4_800], |_| n += 1);
        assert_eq!(n, 5);
    }

    #[test]
    fn rnnoise_keeps_the_gate_shut_on_steady_noise() {
        let mut c = Capture::new(Rnnoise::default());
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let noise: Vec<f32> = (0..96_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 2_000) as f32 / 2_000.0 * 0.02 - 0.01
            })
            .collect();
        let mut sent = 0;
        c.push(&noise, |_| sent += 1);
        // Two seconds of faint white noise: the suppressor may need its first frames to settle, then stays shut.
        assert!(sent < 20, "{sent} of 100 frames sent");
    }

    #[test]
    fn gain_scales_the_signal() {
        let mut c = Capture::new(NoDenoise);
        c.set_gain_db(-20.0);
        let mut peak = 0f32;
        c.push(&tone(1_000.0, 0.5, 48_000, 0), |f| peak = peak.max(f.pcm.iter().fold(0f32, |m, x| m.max(x.abs()))));
        assert!((peak - 0.05).abs() < 0.005, "peak {peak}");
    }

    /// RMS in dBFS of everything a capture sends from `samples` on.
    fn sent_db(c: &mut Capture<impl Denoise>, audio: &[f32], from: usize) -> f32 {
        let mut out = Vec::new();
        c.push(audio, |f| out.extend_from_slice(f.pcm));
        assert!(out.len() > from, "{} samples sent", out.len());
        let tail = &out[from..];
        10.0 * (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).log10()
    }

    /// A 1 kHz tone at `db` dBFS RMS.
    fn tone_db(db: f32, samples: usize, from: usize) -> Vec<f32> {
        tone(1_000.0, 10f32.powf(db / 20.0) * std::f32::consts::SQRT_2, samples, from)
    }

    #[test]
    fn auto_gain_brings_a_quiet_mic_up_to_the_target() {
        let mut c = Capture::new(Level(1e-7));
        c.set_auto_gain(true);
        // Four seconds of speech at -34 dBFS; the last second is measured.
        let db = sent_db(&mut c, &tone_db(-34.0, 4 * 48_000, 0), 3 * 48_000);
        assert!((db - AGC_TARGET_DB).abs() < 1.0, "sent at {db:.1} dBFS");
    }

    #[test]
    fn auto_gain_brings_a_loud_mic_down_to_the_target() {
        let mut c = Capture::new(Level(1e-7));
        c.set_auto_gain(true);
        let db = sent_db(&mut c, &tone_db(-6.0, 4 * 48_000, 0), 3 * 48_000);
        assert!((db - AGC_TARGET_DB).abs() < 1.0, "sent at {db:.1} dBFS");
    }

    #[test]
    fn auto_gain_adds_at_most_its_maximum() {
        let mut c = Capture::new(Level(1e-12));
        c.set_auto_gain(true);
        let db = sent_db(&mut c, &tone_db(-60.0, 6 * 48_000, 0), 5 * 48_000);
        assert!((db - (-60.0 + AGC_MAX_DB)).abs() < 1.0, "sent at {db:.1} dBFS");
        assert!((c.auto_gain_db() - AGC_MAX_DB).abs() < 0.01, "{}", c.auto_gain_db());
    }

    /// Blocks the suppressor doesn't call voice (sent here by push-to-talk) never move the gain.
    #[test]
    fn auto_gain_ignores_what_is_not_voice() {
        let mut c = Capture::new(Level(1.0));
        c.set_auto_gain(true);
        c.set_push_to_talk(true);
        c.set_held(true);
        let db = sent_db(&mut c, &tone_db(-40.0, 4 * 48_000, 0), 3 * 48_000);
        assert!((db - -40.0).abs() < 0.5, "sent at {db:.1} dBFS");
        assert_eq!(c.auto_gain_db(), 0.0);
    }

    /// After seconds of quiet speech (the gain well up), a sudden shout leaves the chain below `AGC_PEAK`.
    #[test]
    fn auto_gain_holds_a_sudden_shout_below_its_peak() {
        let mut c = Capture::new(Level(1e-7));
        c.set_auto_gain(true);
        let mut audio = tone_db(-34.0, 3 * 48_000, 0);
        audio.extend(tone(1_000.0, 0.99, 48_000, 3 * 48_000));
        let mut peak = 0f32;
        c.push(&audio, |f| peak = peak.max(f.pcm.iter().fold(0f32, |m, x| m.max(x.abs()))));
        assert!(peak <= AGC_PEAK + 1e-6, "peak {peak}");
    }

    #[test]
    fn a_chain_that_starts_over_keeps_the_gain_it_learned() {
        let mut c = Capture::new(Level(1e-7));
        c.set_auto_gain(true);
        sent_db(&mut c, &tone_db(-34.0, 4 * 48_000, 0), 0);
        let learned = c.auto_gain_db();
        assert!(learned > 10.0, "{learned}");
        let mut again = Capture::new(Level(1e-7));
        again.keep_auto_gain(&c);
        assert_eq!(again.auto_gain_db(), learned);
    }

    /// A gain that jumps between two blocks clicks. Straight through `Agc` with a slow signal, so the only jumps are its own.
    #[test]
    fn auto_gain_never_jumps_between_samples() {
        let mut agc = Agc { on: true, ..Agc::default() };
        for _ in 0..300 {
            agc.run(&mut [0.02; BLOCK], true); // -34 dBFS: +16 dB, so 0.126 out
        }
        assert!((agc.gain_db - 16.0).abs() < 0.1, "{}", agc.gain_db);
        // One block that swells to 0.9 and back, which the peak limit must hold down, and the quiet signal again.
        let swell = std::array::from_fn(|i| 0.02 + 0.88 * (1.0 - (i as f32 / 240.0 - 1.0).abs()));
        let mut out = Vec::new();
        for mut block in [[0.02; BLOCK], swell, [0.02; BLOCK], [0.02; BLOCK]] {
            agc.run(&mut block, true);
            out.extend_from_slice(&block);
        }
        let jump = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        // The swell's own slope at the full gain is 0.023 a sample; an unramped limit would step by 0.1.
        assert!(jump < 0.03, "a jump of {jump}");
        assert!(out.iter().all(|x| x.abs() <= AGC_PEAK));
    }

    /// The headset's speakers leak the others' voices into the mic, and the suppressor rightly calls that voice.
    #[test]
    fn auto_gain_does_not_rise_on_the_others_voices() {
        let mut c = Capture::new(Level(1e-9));
        c.set_auto_gain(true);
        sent_db(&mut c, &tone_db(-30.0, 3 * 48_000, 0), 0);
        let before = c.auto_gain_db();
        c.set_others_playing(true);
        // Both under the aside gate and over it.
        for db in [-55.0, -40.0] {
            sent_db(&mut c, &tone_db(db, 6 * 48_000, 0), 0);
            assert!(c.auto_gain_db() <= before, "{} after {before}, at {db} dBFS", c.auto_gain_db());
        }
        // Shouting over them still lowers it.
        sent_db(&mut c, &tone_db(-6.0, 48_000, 0), 0);
        assert!(c.auto_gain_db() < before - 10.0, "{} after {before}", c.auto_gain_db());
        // And it's not learned from them in the first place.
        let mut new = Capture::new(Level(1e-9));
        new.set_auto_gain(true);
        new.set_others_playing(true);
        sent_db(&mut new, &tone_db(-55.0, 3 * 48_000, 0), 0);
        assert_eq!(new.auto_gain_db(), 0.0);
    }

    /// A faint aside leaves the gain alone, and a loud thump taken for speech doesn't hold it down for good.
    #[test]
    fn auto_gain_ignores_an_aside_but_not_for_ever() {
        let mut c = Capture::new(Level(1e-9));
        c.set_auto_gain(true);
        sent_db(&mut c, &tone_db(-30.0, 3 * 48_000, 0), 0);
        let before = c.auto_gain_db();
        sent_db(&mut c, &tone_db(-55.0, 2 * 48_000, 0), 0);
        assert!((c.auto_gain_db() - before).abs() < 0.2, "{} after {before}", c.auto_gain_db());

        let mut c = Capture::new(Level(1e-9));
        c.set_auto_gain(true);
        sent_db(&mut c, &tone_db(-6.0, 24_000, 0), 0);
        let db = sent_db(&mut c, &tone_db(-34.0, 12 * 48_000, 0), 11 * 48_000);
        assert!((db - AGC_TARGET_DB).abs() < 1.0, "sent at {db:.1} dBFS");
    }

    /// The mic-gain setting still does something: it moves the target, instead of being measured away.
    #[test]
    fn the_mic_gain_moves_what_auto_gain_aims_at() {
        let mut c = Capture::new(Level(1e-7));
        c.set_auto_gain(true);
        c.set_gain_db(-6.0);
        let db = sent_db(&mut c, &tone_db(-24.0, 4 * 48_000, 0), 3 * 48_000);
        assert!((db - (AGC_TARGET_DB - 6.0)).abs() < 1.0, "sent at {db:.1} dBFS");
    }

    #[test]
    fn auto_gain_off_leaves_the_level_alone() {
        let mut c = Capture::new(Level(1e-7));
        let db = sent_db(&mut c, &tone_db(-34.0, 4 * 48_000, 0), 3 * 48_000);
        assert!((db - -34.0).abs() < 0.5, "sent at {db:.1} dBFS");
        assert_eq!(c.auto_gain_db(), 0.0);
    }
}
