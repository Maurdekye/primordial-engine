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

    /// The mic gain in dB (the `voice.mic_gain_db` setting).
    pub fn set_gain_db(&mut self, db: f32) {
        self.gain = 10f32.powf(db / 20.0);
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
}
