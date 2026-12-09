//! The home's dawn ambience (the user's "04 Light breeze", 2026-12-01; @ambience-neon's procedural v8, judged
//! equivalent to the clip by @neon-reviewer): breeze, birds and crickets, synthesized from nothing as they play.
//!
//! The specification is `assets/home-domain/audio/procedural/dsp-spec.md` and its reference renderer
//! `breeze_synth.py` (outside the repo). Every stereo sample is a pure function of its absolute sample index `n` at
//! 44.1 kHz: there is no state between samples or blocks, so any block can be rendered on its own, in any order,
//! with the same result. [`Synth::render`] follows `synth_chunk` operation for operation, in the same precision
//! (`f32` where the reference uses float32, `f64` where it uses float64), so the two agree to rounding.
//!
//! PE plays at 48 kHz; [`Resampler`] turns the 44.1 kHz signal into 48 kHz with a fixed 147:160 polyphase filter
//! (coordinator ruling a). It is stateless too: output frame `j` reads the input samples around `j * 147 / 160`.
//!
//! Presentation only (app.md): nothing here reads or writes the simulation, and nothing is sent. The caller picks
//! the starting index (a random one at each world entry, ruling f).

#![allow(clippy::needless_range_loop)] // per-sample loops index several buffers at once, as the reference does

/// The specification's sample rate.
pub const SR: u32 = 44_100;
const SR_F: f64 = 44_100.0;
/// The output rate (the Steam Audio stream's).
pub const OUT_RATE: u32 = 48_000;
const TWO_PI: f64 = std::f64::consts::TAU;
const PI: f64 = std::f64::consts::PI;
/// The high air bank's FIR length (dsp-spec 3.3).
const FIR_TAPS: usize = 39;
const FIR_HALF: usize = FIR_TAPS / 2;

/// Each layer's gain (dsp-spec: `breeze_gain`, `birds_gain`, `crickets_gain`); 0 skips the layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layers {
    pub breeze: f32,
    pub birds: f32,
    pub crickets: f32,
}

impl Default for Layers {
    fn default() -> Self {
        Self { breeze: 1.0, birds: 1.0, crickets: 1.0 }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Shared stateless primitives (dsp-spec 2)
// ---------------------------------------------------------------------------------------------------------------

/// The 32-bit PCG-style hash (`pcg_u32`).
#[inline]
pub fn pcg_u32(x: u32) -> u32 {
    let v = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let shift = ((v >> 28) + 4) & 31;
    let word = ((v >> shift) ^ v).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn unit(h: u32) -> f64 {
    f64::from(h) * (1.0 / 4_294_967_296.0)
}

/// `hash_u01_scalar(k, seed)`: uniform in [0, 1). Both arguments wrap to 32 bits, as the reference masks them.
#[inline]
pub fn hash_u01(k: i64, seed: i64) -> f64 {
    unit(pcg_u32((k as u32) ^ (seed as u32)))
}

/// `hash_gauss(k, seed)`: zero-mean, unit-variance near-Gaussian noise (a three-sum Irwin-Hall).
#[inline]
pub fn hash_gauss(k: i64, seed: u32) -> f32 {
    let k0 = (k as u32) ^ seed;
    let s = unit(pcg_u32(k0)) + unit(pcg_u32(k0 ^ 0x9E37_79B9)) + unit(pcg_u32(k0 ^ 0x85EB_CA6B));
    ((s - 1.5) as f32) * 2.0
}

/// The cubic B-spline weights at fraction `f`.
#[inline]
fn weights(f: f32) -> [f32; 4] {
    let f2 = f * f;
    let f3 = f2 * f;
    let sixth = (1.0f64 / 6.0) as f32;
    let g = 1.0 - f;
    [g * g * g * sixth, (3.0 * f3 - 6.0 * f2 + 4.0) * sixth, (-3.0 * f3 + 3.0 * f2 + 3.0 * f + 1.0) * sixth, f3 * sixth]
}

/// One lattice of noise points at `rate` Hz, cached over a range of sample indices, so each point is hashed once per
/// block rather than once per sample.
#[derive(Default)]
struct Lattice {
    /// XORed into every seed it hashes: the source's variation ([`Synth::with_seed`]); 0 for the reference. It is a
    /// second salt, derived from the synthesizer's: a seed the caller already salted (the birds' and crickets') would
    /// lose a salt XORed in twice.
    salt: u32,
    ratio: f64,
    /// The lattice index of `g[0]`.
    base: i64,
    g: Vec<f32>,
}

impl Lattice {
    /// Hashes the points that samples `n0..n1` read: `lo` before each sample's own point and `hi` after it.
    fn prepare(&mut self, rate: f64, seed: u32, n0: i64, n1: i64, lo: i64, hi: i64) {
        self.ratio = rate / SR_F;
        let k_first = (n0 as f64 * self.ratio).floor() as i64;
        let k_last = ((n1 - 1).max(n0) as f64 * self.ratio).floor() as i64;
        self.base = k_first - lo;
        self.g.clear();
        let seed = seed ^ self.salt;
        self.g.extend((self.base..=k_last + hi).map(|k| hash_gauss(k, seed)));
    }

    #[inline]
    fn at(&self, n: i64) -> (usize, f32) {
        let u = n as f64 * self.ratio;
        let k = u.floor();
        ((k as i64 - self.base) as usize, (u - k) as f32)
    }

    /// `bspline_noise_unit` at sample `n` (prepared with `lo` 1, `hi` 2).
    #[inline]
    fn spline(&self, n: i64) -> f32 {
        let (j, f) = self.at(n);
        let [w0, w1, w2, w3] = weights(f);
        let inv = 1.0 / (w0 * w0 + w1 * w1 + w2 * w2 + w3 * w3).sqrt();
        let g = &self.g[j - 1..j + 3];
        (w0 * g[0] + w1 * g[1] + w2 * g[2] + w3 * g[3]) * inv
    }

    /// One lattice of `bspline_bandpass_bell` at sample `n` (prepared with `lo` 2, `hi` 3).
    #[inline]
    fn bell(&self, n: i64) -> f32 {
        let (j, f) = self.at(n);
        let [w0, w1, w2, w3] = weights(f);
        let c = [-w0, 2.0 * w0 - w1, -w0 + 2.0 * w1 - w2, -w1 + 2.0 * w2 - w3, -w2 + 2.0 * w3, -w3];
        let inv = 1.0 / (c[0] * c[0] + c[1] * c[1] + c[2] * c[2] + c[3] * c[3] + c[4] * c[4] + c[5] * c[5]).sqrt();
        let g = &self.g[j - 2..j + 4];
        (c[0] * g[0] + c[1] * g[1] + c[2] * g[2] + c[3] * g[3] + c[4] * g[4] + c[5] * g[5]) * inv
    }
}

/// `bspline_noise_unit` over a block (`out[i]` at sample `n0 + i`).
fn spline_block(lat: &mut Lattice, out: &mut [f32], n0: i64, rate: f64, seed: u32) {
    lat.prepare(rate, seed, n0, n0 + out.len() as i64, 1, 2);
    for (i, o) in out.iter_mut().enumerate() {
        *o = lat.spline(n0 + i as i64);
    }
}

/// `smooth_fbm_env` over a block: each component's spline at 2.6 times its frequency, weighted and normalized.
fn fbm_block(lat: &mut Lattice, tmp: &mut [f32], out: &mut [f32], n0: i64, freqs: &[f64], weights: &[f64], seed: i64) {
    out.fill(0.0);
    for (i, (&f, &w)) in freqs.iter().zip(weights).enumerate() {
        spline_block(lat, tmp, n0, f * 2.6, (seed + i as i64 * 3571) as u32);
        let w = w as f32;
        for (o, &y) in out.iter_mut().zip(tmp.iter()) {
            *o += w * y;
        }
    }
    let norm = weights.iter().map(|w| w * w).sum::<f64>().sqrt() as f32;
    for o in out.iter_mut() {
        *o /= norm;
    }
}

/// `stereo_mix`'s two coefficients for coherence `coh`.
fn coherence(coh: f64) -> (f32, f32) {
    (coh.clamp(0.0, 1.0).sqrt() as f32, (1.0 - coh).clamp(0.0, 1.0).sqrt() as f32)
}

/// `asym_db_gain`: a soft-saturated dB value, as a linear gain.
#[inline]
fn asym_db_gain(db: f32, pos_cap: f64, neg_cap: f64) -> f32 {
    let (p, q) = (pos_cap as f32, neg_cap as f32);
    let shaped = if db >= 0.0 { p * (db / p).tanh() } else { q * (db / q).tanh() };
    10.0f32.powf(shaped * 0.05)
}

/// `design_bp_fir`: a Blackman-windowed ideal bandpass, zero DC, unit L2 norm.
fn design_bp_fir(f_lo: f64, f_hi: f64) -> [f32; FIR_TAPS] {
    let sinc = |x: f64| if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
    let (w_hi, w_lo) = (2.0 * f_hi / SR_F, 2.0 * f_lo / SR_F);
    let last = (FIR_TAPS - 1) as f64;
    let mut h = [0.0f64; FIR_TAPS];
    for (i, h) in h.iter_mut().enumerate() {
        let m = i as f64 - FIR_HALF as f64;
        let x = i as f64;
        let blackman = 0.42 - 0.5 * (TWO_PI * x / last).cos() + 0.08 * (2.0 * TWO_PI * x / last).cos();
        *h = (w_hi * sinc(w_hi * m) - w_lo * sinc(w_lo * m)) * blackman;
    }
    let mean = h.iter().sum::<f64>() / FIR_TAPS as f64;
    h.iter_mut().for_each(|v| *v -= mean);
    let norm = h.iter().map(|v| v * v).sum::<f64>().sqrt();
    h.map(|v| (v / norm) as f32)
}

/// `quad_bp_noise` at one sample: two prepared splines at 1.15 times the bandwidth, turned by `phase`. The product
/// is in `f64`, as in the reference (a float32 spline times a float64 cosine).
#[inline]
fn quad(xi: &Lattice, xq: &Lattice, n: i64, phase: f64) -> f32 {
    (f64::from(xi.spline(n)) * phase.cos() + f64::from(xq.spline(n)) * phase.sin()) as f32
}

/// Prepares the two splines of a `quad_bp_noise` of bandwidth `bw` and `seed` over samples `n0..n1`.
fn prepare_quad(xi: &mut Lattice, xq: &mut Lattice, bw: f64, seed: i64, n0: i64, n1: i64) {
    xi.prepare(bw * 1.15, seed as u32, n0, n1, 1, 2);
    xq.prepare(bw * 1.15, (seed + 4093) as u32, n0, n1, 1, 2);
}

// ---------------------------------------------------------------------------------------------------------------
// The synthesizer
// ---------------------------------------------------------------------------------------------------------------

/// The breeze's per-block signals (dsp-spec 3), one buffer each.
#[derive(Default)]
struct Breeze {
    g_macro: Vec<f32>,
    puff_c: Vec<f32>,
    wisp: [Vec<f32>; 2],
    g_loc: [Vec<f32>; 2],
    g_low_c: Vec<f32>,
    g_low: [Vec<f32>; 2],
    g_mid_c: Vec<f32>,
    g_mid: [Vec<f32>; 2],
    g_hi: [Vec<f32>; 2],
    flut_c: Vec<f32>,
    grain_c: Vec<f32>,
    env_low: [Vec<f32>; 2],
    env_mid: [Vec<f32>; 2],
    env_prs: [Vec<f32>; 2],
    /// H1..H4, each L and R.
    env_h: [[Vec<f32>; 2]; 4],
    out: [Vec<f32>; 2],
    /// Scratch for one fBm and its components.
    a: Vec<f32>,
    b: Vec<f32>,
    c: Vec<f32>,
    tmp: Vec<f32>,
    /// The air bank's noise, with the FIRs' margins.
    wide: [Vec<f32>; 3],
    air: [Vec<f32>; 2],
}

/// The three layers' synthesizer. Owns its scratch, sized for blocks of up to `max_block` samples, so a render never
/// allocates (after the first, when the lattice caches find their size).
pub struct Synth {
    max_block: usize,
    /// The variation's salt (0: the reference renderer's own output).
    salt: u32,
    fir: [[f32; FIR_TAPS]; 4],
    bz: Breeze,
    lat: [Lattice; 8],
    birds: [Vec<f32>; 2],
    note: [Vec<f32>; 2],
    crickets: [Vec<f32>; 2],
    voice: [Vec<f32>; 2],
}

/// The 39-tap air bank: passbands (Hz), gains, tilts and fine grain (dB) (dsp-spec 3.3).
const AIR: [(f64, f64, f32, f64, f64); 4] = [
    (4600.0, 7400.0, 0.00062, 0.88, 0.40),
    (7200.0, 10700.0, 0.00095, 1.00, 0.65),
    (10400.0, 13900.0, 0.00105, 1.08, 0.80),
    (13800.0, 16620.0, 0.00148, 1.15, 0.90),
];
/// The air envelopes' seeds, L and R, for H1..H4.
const AIR_SEEDS: [[i64; 2]; 4] = [[1301, 1319], [1361, 1381], [1409, 1427], [1451, 1471]];

#[derive(Clone, Copy, PartialEq)]
enum Group {
    Low,
    Mid,
    Prs,
}

/// The low and mid bank (dsp-spec 3.2): centre (Hz), gain, coherence, envelope, seed.
const BANDS: [(f64, f32, f64, Group, i64); 9] = [
    (50.0, 0.00019, 0.40, Group::Low, 2003),
    (102.0, 0.00053, 0.68, Group::Low, 2111),
    (180.0, 0.00055, 0.46, Group::Low, 2207),
    (315.0, 0.00053, 0.22, Group::Mid, 2309),
    (565.0, 0.00086, 0.22, Group::Mid, 2411),
    (920.0, 0.00058, 0.20, Group::Mid, 2503),
    (1600.0, 0.00021, 0.20, Group::Prs, 2609),
    (2700.0, 0.00030, 0.20, Group::Prs, 2707),
    (3950.0, 0.00040, 0.13, Group::Prs, 2801),
];

fn buf(len: usize) -> Vec<f32> {
    vec![0.0; len]
}

fn pair(len: usize) -> [Vec<f32>; 2] {
    [buf(len), buf(len)]
}

/// A `Sound` row's seed as the salt XORed into every seed the synthesizer hashes: 0 stays 0, so seed 0 is the
/// reference renderer's output; any other seed is spread over 30 bits, keeping every salted seed positive.
pub fn salt_of(seed: u32) -> u32 {
    if seed == 0 { 0 } else { pcg_u32(seed) & 0x3fff_ffff }
}

impl Synth {
    pub fn new(max_block: usize) -> Self {
        Self::with_seed(max_block, 0)
    }

    /// A synthesizer playing variation `seed` (world-model.md 3.2, `Sound::seed`): the same sound, other birds,
    /// gusts and chirps. Seed 0 is the reference.
    pub fn with_seed(max_block: usize, seed: u32) -> Self {
        let m = max_block.max(1);
        let bz = Breeze {
            g_macro: buf(m),
            puff_c: buf(m),
            wisp: pair(m),
            g_loc: pair(m),
            g_low_c: buf(m),
            g_low: pair(m),
            g_mid_c: buf(m),
            g_mid: pair(m),
            g_hi: pair(m),
            flut_c: buf(m),
            grain_c: buf(m),
            env_low: pair(m),
            env_mid: pair(m),
            env_prs: pair(m),
            env_h: [pair(m), pair(m), pair(m), pair(m)],
            out: pair(m),
            a: buf(m),
            b: buf(m),
            c: buf(m),
            tmp: buf(m),
            wide: [buf(m + 2 * FIR_HALF), buf(m + 2 * FIR_HALF), buf(m + 2 * FIR_HALF)],
            air: pair(m),
        };
        let fir = AIR.map(|(lo, hi, ..)| design_bp_fir(lo, hi));
        let mut lat: [Lattice; 8] = Default::default();
        let salt = salt_of(seed);
        for l in &mut lat {
            l.g.reserve(m + 8);
            l.salt = salt_of(salt);
        }
        Self { max_block: m, salt, fir, bz, lat, birds: pair(m), note: pair(m), crickets: pair(m), voice: pair(m) }
    }

    pub fn max_block(&self) -> usize {
        self.max_block
    }

    /// Renders samples `n0 .. n0 + left.len()` (at 44.1 kHz) into `left` and `right`: `synth_chunk(n0, len)` of the
    /// reference, master trim and clamp included.
    ///
    /// # Panics
    /// If the two lengths differ or exceed `max_block`, or `n0` is negative: the caller's bug.
    pub fn render(&mut self, n0: i64, layers: Layers, left: &mut [f32], right: &mut [f32]) {
        let len = left.len();
        assert!(len == right.len() && len <= self.max_block && n0 >= 0, "ambience block of {len} at {n0}");
        left.fill(0.0);
        right.fill(0.0);
        if len == 0 {
            return;
        }
        if layers.breeze > 0.0 {
            self.breeze(n0, len);
            for (o, &b) in left.iter_mut().zip(&self.bz.out[0][..len]) {
                *o += layers.breeze * b;
            }
            for (o, &b) in right.iter_mut().zip(&self.bz.out[1][..len]) {
                *o += layers.breeze * b;
            }
        }
        if layers.birds > 0.0 {
            self.birds(n0, len);
            for (o, &b) in left.iter_mut().zip(&self.birds[0][..len]) {
                *o += layers.birds * b;
            }
            for (o, &b) in right.iter_mut().zip(&self.birds[1][..len]) {
                *o += layers.birds * b;
            }
        }
        if layers.crickets > 0.0 {
            self.crickets(n0, len);
            for (o, &c) in left.iter_mut().zip(&self.crickets[0][..len]) {
                *o += layers.crickets * c;
            }
            for (o, &c) in right.iter_mut().zip(&self.crickets[1][..len]) {
                *o += layers.crickets * c;
            }
        }
        let trim = 1.03f32;
        let ceiling = 0.99f32;
        for o in left.iter_mut().chain(right.iter_mut()) {
            *o = (*o * trim).clamp(-ceiling, ceiling);
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Layer 1: the breeze (dsp-spec 3; `synth_chunk`'s breeze branch)
    // -----------------------------------------------------------------------------------------------------------

    fn breeze(&mut self, n0: i64, len: usize) {
        let Self { bz, lat, fir, salt, .. } = self;
        let [l0, l1, l2, l3, l4, l5, ..] = lat;
        let n1 = n0 + len as i64;
        macro_rules! fbm {
            ($out:expr, $f:expr, $w:expr, $s:expr) => {
                fbm_block(l0, &mut bz.tmp[..len], &mut $out[..len], n0, &$f, &$w, $s)
            };
        }
        fbm!(bz.g_macro, [0.048, 0.105, 0.21], [1.0, 0.65, 0.35], 1001);

        // Brisk irregular wispy puffs (0.30 - 1.85 Hz).
        fbm!(bz.puff_c, [0.30, 0.72, 1.45], [0.85, 0.65, 0.40], 1051);
        for (side, (f, s)) in [([0.34, 0.85, 1.75], 1069), ([0.37, 0.91, 1.85], 1087)].into_iter().enumerate() {
            fbm!(bz.a, f, [0.80, 0.65, 0.45], s);
            for i in 0..len {
                let puff = 0.60f32 * bz.puff_c[i] + 0.80f32 * bz.a[i];
                bz.wisp[side][i] = (puff + 0.25f32).max(0.0).powf(1.25) - 0.45f32;
            }
        }

        fbm!(bz.g_loc[0], [0.075, 0.19, 0.42], [0.85, 0.55, 0.30], 1021);
        fbm!(bz.g_loc[1], [0.080, 0.20, 0.45], [0.85, 0.55, 0.30], 1039);

        fbm!(bz.g_low_c, [0.055, 0.15, 0.35], [1.0, 0.55, 0.28], 1103);
        for (side, (f, s)) in [([0.12, 0.32], 1117), ([0.13, 0.34], 1129)].into_iter().enumerate() {
            fbm!(bz.a, f, [0.7, 0.5], s);
            for i in 0..len {
                bz.g_low[side][i] = 0.75f32 * bz.g_low_c[i] + 0.24f32 * bz.g_macro[i] + 0.42f32 * bz.a[i];
            }
        }

        fbm!(bz.a, [0.065, 0.16, 0.36], [1.0, 0.55, 0.30], 1201);
        for i in 0..len {
            bz.g_mid_c[i] = 0.50f32 * bz.g_macro[i] + 0.84f32 * bz.a[i];
        }
        for side in 0..2 {
            for i in 0..len {
                let (loc, wisp) = (bz.g_loc[side][i], bz.wisp[side][i]);
                bz.g_mid[side][i] = 0.86f32 * bz.g_mid_c[i] + 0.42f32 * loc + 0.34f32 * wisp;
                bz.g_hi[side][i] = 0.80f32 * bz.g_macro[i] + 0.46f32 * loc + 0.52f32 * wisp;
            }
        }

        fbm!(bz.flut_c, [5.2, 11.8], [0.55, 0.85], 1501);
        fbm!(bz.grain_c, [22.0, 48.0], [0.65, 0.76], 1553);

        // Low, mid and presence envelopes.
        let lows = [([3.2, 8.8], 1601), ([3.4, 9.1], 1619)];
        let mids = [([3.8, 9.6], 1657), ([4.0, 9.9], 1669)];
        for side in 0..2 {
            let (f, s) = lows[side];
            fbm!(bz.a, f, [0.55, 0.75], s);
            for i in 0..len {
                bz.env_low[side][i] = asym_db_gain(bz.g_low[side][i] * 1.75f32 + bz.a[i] * 0.55f32, 3.0, 6.0);
            }
            let (f, s) = mids[side];
            fbm!(bz.a, f, [0.55, 0.75], s);
            for i in 0..len {
                bz.env_mid[side][i] = asym_db_gain(bz.g_mid[side][i] * 1.85f32 + bz.a[i] * 0.65f32, 3.0, 6.5);
            }
            for i in 0..len {
                let prs = (0.50f32 * bz.g_mid[side][i] + 0.50f32 * bz.g_hi[side][i]) * 1.85f32;
                bz.env_prs[side][i] = asym_db_gain(prs, 3.2, 6.8);
            }
        }

        // The air envelopes (`hi_env`): H1..H4, L and R.
        for (h, &(_, _, _, tilt, grain_db)) in AIR.iter().enumerate() {
            for side in 0..2 {
                let s = AIR_SEEDS[h][side];
                fbm!(bz.a, [4.6, 10.2, 16.8], [0.45, 0.75, 0.60], s);
                fbm!(bz.b, [1.1, 2.8], [0.70, 0.65], s + 53);
                fbm!(bz.c, [24.0, 52.0], [0.65, 0.76], s + 97);
                let (k_slow, k_grain) = ((2.85 * tilt) as f32, grain_db as f32);
                for i in 0..len {
                    let slow_hi = bz.g_hi[side][i];
                    let flut = 0.24f32 * bz.flut_c[i] + 0.97f32 * bz.a[i];
                    let act = (1.0f32 + 0.25f32 * slow_hi).clamp(0.68, 1.38);
                    let mut db = slow_hi * k_slow + bz.b[i] * 0.65f32 + flut * 1.38f32 * act;
                    let grain = 0.60f32 * bz.grain_c[i] + 0.80f32 * bz.c[i];
                    db += grain * k_grain * act;
                    bz.env_h[h][side][i] = asym_db_gain(db, 3.6 * tilt, 9.2 * tilt);
                }
            }
        }

        // The low and mid bank: three dual-lattice bells per band (common, L, R), mixed to the band's coherence.
        bz.out[0][..len].fill(0.0);
        bz.out[1][..len].fill(0.0);
        let half = std::f32::consts::FRAC_1_SQRT_2; // the reference's float32(0.70710678), same bits
        for &(fc, gain, coh, group, seed) in &BANDS {
            let r = fc / 0.345;
            for (s, (a, b)) in [seed, seed + 131, seed + 263].into_iter().zip([
                (&mut *l0, &mut *l1),
                (&mut *l2, &mut *l3),
                (&mut *l4, &mut *l5),
            ]) {
                a.prepare(r * 0.96, s as u32, n0, n1, 2, 3);
                b.prepare(r * 1.045, (s + 7919) as u32, n0, n1, 2, 3);
            }
            let (sc, su) = coherence(coh);
            let env = match group {
                Group::Low => &bz.env_low,
                Group::Mid => &bz.env_mid,
                Group::Prs => &bz.env_prs,
            };
            for i in 0..len {
                let n = n0 + i as i64;
                let c = (l0.bell(n) + l1.bell(n)) * half;
                let l = (l2.bell(n) + l3.bell(n)) * half;
                let r = (l4.bell(n) + l5.bell(n)) * half;
                bz.out[0][i] += gain * (sc * c + su * l) * env[0][i];
                bz.out[1][i] += gain * (sc * c + su * r) * env[1][i];
            }
        }

        // The high foliage air sheen: three full-rate noise streams, mixed to coherence 0.085, through the four FIRs.
        let wide = len + 2 * FIR_HALF;
        let ext0 = n0 - FIR_HALF as i64;
        for (w, seed) in bz.wide.iter_mut().zip([5003u32, 5107, 5209].map(|s| s ^ *salt)) {
            for (i, x) in w[..wide].iter_mut().enumerate() {
                *x = hash_gauss(ext0 + i as i64, seed);
            }
        }
        let (sc, su) = coherence(0.085);
        let [wc, wl, wr] = &mut bz.wide;
        for i in 0..wide {
            let c = wc[i];
            wl[i] = sc * c + su * wl[i];
            wr[i] = sc * c + su * wr[i];
        }
        for side in 0..2 {
            let x = &bz.wide[1 + side];
            for i in 0..len {
                let mut acc = 0.0f32;
                for (h, taps) in fir.iter().enumerate() {
                    let conv: f32 = x[i..i + FIR_TAPS].iter().zip(taps.iter().rev()).map(|(a, b)| a * b).sum();
                    acc += AIR[h].2 * conv * bz.env_h[h][side][i];
                }
                bz.air[side][i] = acc;
            }
            for i in 0..len {
                bz.out[side][i] += bz.air[side][i];
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Layer 2: sparse distant dawn birds (dsp-spec 4; `synth_birds_layer`)
    // -----------------------------------------------------------------------------------------------------------

    fn birds(&mut self, n0: i64, len: usize) {
        // The primary grid into `birds`, the far grid into `voice`, then their sum (`pL + fL`).
        let grids = [(5.4, 0.44, 1.00, 0.45, 0.92, 7000), (7.9, 0.34, 0.58, 0.72, 1.00, 9100)];
        let salt = self.salt;
        for (g, &(cell, active, amp_scale, d_min, d_max, seed)) in grids.iter().enumerate() {
            let Self { birds, voice, note, lat, .. } = self;
            let out = if g == 0 { birds } else { voice };
            out[0][..len].fill(0.0);
            out[1][..len].fill(0.0);
            let grid = Grid { cell, active, amp_scale, d_min, d_max, seed: seed ^ i64::from(salt) };
            bird_grid(lat, note, out, n0, len, &grid);
        }
        for side in 0..2 {
            for i in 0..len {
                self.birds[side][i] += self.voice[side][i];
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Layer 3: faint glassy dawn crickets (dsp-spec 5; `synth_crickets_layer`)
    // -----------------------------------------------------------------------------------------------------------

    fn crickets(&mut self, n0: i64, len: usize) {
        self.crickets[0][..len].fill(0.0);
        self.crickets[1][..len].fill(0.0);
        let salt = i64::from(self.salt);
        for v in &CRICKETS {
            let Self { voice, note, lat, crickets, .. } = self;
            let v = Cricket { bout_seed: v.bout_seed ^ salt, chirp_seed: v.chirp_seed ^ salt, ..*v };
            cricket_voice(lat, note, voice, n0, len, &v);
            for side in 0..2 {
                for i in 0..len {
                    crickets[side][i] += voice[side][i];
                }
            }
        }
    }
}

/// One bird grid (`synth_bird_grid`'s arguments).
struct Grid {
    cell: f64,
    active: f64,
    amp_scale: f64,
    d_min: f64,
    d_max: f64,
    seed: i64,
}

/// One bird note's parameters (`eval_distant_bird_note`'s arguments).
struct Note {
    t_start: f64,
    dur: f64,
    f: [f64; 3],
    pan: f64,
    amp: f64,
    dist: f64,
    breath: f64,
    jitter: f64,
    attack: f64,
    tail_tau: f64,
    seed: i64,
}

/// `synth_bird_grid`: the cells whose phrases can sound in this block, each note added to `out`.
fn bird_grid(lat: &mut [Lattice; 8], note: &mut [Vec<f32>; 2], out: &mut [Vec<f32>; 2], n0: i64, len: usize, g: &Grid) {
    let gs = g.seed;
    let t_first = n0 as f64 / SR_F;
    let t_last = (n0 + len as i64 - 1) as f64 / SR_F;
    let c_min = (t_first / g.cell).floor() as i64 - 1;
    let c_max = (t_last / g.cell).floor() as i64;
    let mut play = |lat: &mut [Lattice; 8], nt: &Note| {
        if let Some((a, b)) = eval_note(lat, note, n0, len, nt) {
            for side in 0..2 {
                for i in a..b {
                    out[side][i] += note[side][i];
                }
            }
        }
    };
    for c in c_min..=c_max {
        if hash_u01(c, gs + 11) > g.active {
            continue;
        }
        let t_cell = c as f64 * g.cell;
        let t_base = t_cell + 0.18 + (g.cell - 1.55) * hash_u01(c, gs + 29);
        let fam = (hash_u01(c, gs + 47) * 8.0) as i64;
        let pan = -0.78 + 1.56 * hash_u01(c, gs + 71);
        let dist = g.d_min + (g.d_max - g.d_min) * hash_u01(c, gs + 97).powf(0.75);
        let amp_base = g.amp_scale * (0.00068 + 0.00140 * hash_u01(c, gs + 113).powf(1.6));
        let breath_base = 0.34 + 0.24 * hash_u01(c, gs + 137) + 0.14 * dist;
        let tail_tau = 0.13 + 0.13 * dist + 0.05 * hash_u01(c, gs + 151);
        let f_reg = 1950.0 + 1750.0 * hash_u01(c, gs + 173);
        let count = |seed: i64, a: f64, b: f64, lo: i64| {
            let r = hash_u01(c, gs + seed);
            if r < a {
                lo
            } else if r < b {
                lo + 1
            } else {
                lo + 2
            }
        };
        let notes = match fam {
            0 | 1 | 7 => 1,
            2 => 2,
            3 => count(191, 0.35, 0.78, 2),
            4 => count(199, 0.40, 0.80, 3),
            5 => {
                if hash_u01(c, gs + 211) < 0.55 {
                    2
                } else {
                    3
                }
            }
            _ => count(229, 0.35, 0.75, 2),
        };

        let mut t_cur = t_base;
        let mut f_prev = f_reg;
        for k in 0..notes {
            let sd = c * 37 + k * 131 + gs;
            let [r0, r1, r2, r3, r4] = [7207, 7229, 7253, 7283, 7307].map(|s| hash_u01(sd, s));
            let (dur, f, jit, atk, gap);
            match fam {
                0 => {
                    dur = 0.080 + 0.085 * r0;
                    let f_m = 2150.0 + 950.0 * r1;
                    f = [f_m * (1.06 + 0.08 * r2), f_m * (0.98 + 0.04 * r3), f_m * (0.82 + 0.08 * r4)];
                    (jit, atk, gap) = (0.55 + 0.45 * r2, 0.72, 0.20);
                }
                1 => {
                    dur = 0.065 + 0.070 * r0;
                    let f_m = 2250.0 + 1100.0 * r1;
                    f = [f_m * (0.84 + 0.06 * r2), f_m * (0.98 + 0.05 * r3), f_m * (1.10 + 0.10 * r4)];
                    (jit, atk, gap) = (0.50 + 0.40 * r2, 0.68, 0.20);
                }
                2 => {
                    dur = 0.070 + 0.075 * r0;
                    if k == 0 {
                        let f_m = 2100.0 + 850.0 * r1;
                        f_prev = f_m;
                        let up = r2 > 0.45;
                        f = [
                            f_m * if up { 0.94 } else { 1.08 },
                            f_m * if up { 1.06 } else { 1.02 },
                            f_m * if up { 1.00 } else { 0.90 },
                        ];
                    } else {
                        let step = if r3 < 0.65 { 0.78 + 0.14 * r1 } else { 1.08 + 0.14 * r1 };
                        let f_m = (f_prev * step).clamp(1850.0, 3600.0);
                        f = [f_m * 1.04, f_m * (0.96 + 0.08 * r2), f_m * (0.86 + 0.10 * r4)];
                    }
                    (jit, atk, gap) = (0.48 + 0.45 * r4, 0.66, 0.16 + 0.24 * r3);
                }
                3 => {
                    dur = 0.022 + 0.018 * r0;
                    let f_m = 2650.0 + 1150.0 * r1;
                    f = [f_m * (0.84 + 0.10 * r2), f_m * (1.14 + 0.12 * r3), f_m * (0.80 + 0.14 * r4)];
                    (jit, atk, gap) = (0.68 + 0.50 * r2, 0.56, 0.028 + 0.030 * r3);
                }
                4 => {
                    dur = 0.022 + 0.022 * r0;
                    let f_m = (f_prev * (0.84 + 0.34 * r1)).clamp(2050.0, 3700.0);
                    f_prev = f_m;
                    let bend = -0.16 + 0.32 * r2;
                    f = [
                        f_m * (1.0 - 0.5 * bend),
                        f_m * (1.0 + 0.65 * bend),
                        f_m * (1.0 - 0.3 * bend + 0.12 * (r4 - 0.5)),
                    ];
                    (jit, atk, gap) = (0.65 + 0.45 * r3, 0.58, 0.030 + 0.035 * r4);
                }
                5 => {
                    dur = 0.060 + 0.055 * r0;
                    let f_m = (2600.0 + 750.0 * hash_u01(c, gs + 251)) * 0.90f64.powf(k as f64) * (0.95 + 0.10 * r1);
                    f = [f_m * 1.05, f_m * 0.99, f_m * (0.88 + 0.06 * r2)];
                    (jit, atk, gap) = (0.50 + 0.35 * r3, 0.68, 0.13 + 0.19 * r4);
                }
                6 => {
                    dur = 0.020 + 0.018 * r0;
                    let f_m = 3150.0 + 860.0 * r1;
                    f = [f_m * (0.90 + 0.08 * r2), f_m * (1.06 + 0.08 * r3), f_m * (0.90 + 0.12 * r4)];
                    (jit, atk, gap) = (0.72 + 0.50 * r2, 0.58, 0.026 + 0.026 * r3);
                }
                _ => {
                    dur = 0.105 + 0.085 * r0;
                    let f_m = 1820.0 + 520.0 * r1;
                    f = [f_m * (0.96 + 0.06 * r2), f_m * (1.02 + 0.04 * r3), f_m * (0.90 + 0.06 * r4)];
                    (jit, atk, gap) = (0.42 + 0.35 * r2, 0.76, 0.22);
                }
            }
            let amp = amp_base * (0.68 + 0.42 * r3) * 0.88f64.powf(k as f64);
            let breath = (breath_base * (0.88 + 0.28 * r4)).min(0.72);
            let nt =
                Note { t_start: t_cur, dur, f, pan, amp, dist, breath, jitter: jit, attack: atk, tail_tau, seed: sd };
            play(lat, &nt);
            t_cur += dur + gap;
        }

        // A rare (22 %) far-opposite answering whisper, 0.65-1.6 s later.
        if hash_u01(c, gs + 311) < 0.22 {
            let sd = c * 53 + gs + 997;
            let h = |s: i64| hash_u01(sd, s);
            let f_a = 2050.0 + 1350.0 * h(7457);
            let nt = Note {
                t_start: t_cur + 0.65 + 0.95 * h(7411),
                dur: 0.055 + 0.065 * h(7433),
                f: [f_a * (0.92 + 0.14 * h(7499)), f_a * (1.02 + 0.08 * h(7517)), f_a * (0.85 + 0.16 * h(7529))],
                pan: (-pan * 0.75 + (-0.25 + 0.50 * h(7481))).clamp(-0.80, 0.80),
                amp: amp_base * 0.48,
                dist: (dist + 0.25).min(1.0),
                breath: (breath_base + 0.12).min(0.78),
                jitter: 0.65,
                attack: 0.70,
                tail_tau: tail_tau * 1.20,
                seed: sd,
            };
            play(lat, &nt);
        }
    }
}

/// `eval_distant_bird_note` into `out`: the breathy direct note, then its smooth decorrelated diffuse tail. `None`
/// if it doesn't sound in this block; else the range of samples it wrote (`out` is untouched elsewhere).
fn eval_note(
    lat: &mut [Lattice; 8],
    out: &mut [Vec<f32>; 2],
    n0: i64,
    len: usize,
    nt: &Note,
) -> Option<(usize, usize)> {
    let t_rel = |i: usize| (n0 + i as i64) as f64 / SR_F - nt.t_start;
    let tail_end = nt.dur + 5.5 * nt.tail_tau;
    let a = (0..len).find(|&i| t_rel(i) > 0.0)?;
    if t_rel(a) >= tail_end {
        return None;
    }
    let b = (a..len).find(|&i| t_rel(i) >= tail_end).unwrap_or(len);
    out[0][a..b].fill(0.0);
    out[1][a..b].fill(0.0);
    let seed = nt.seed;
    let [f0, f1, f2] = nt.f;
    let f_mean = (f0 + 2.0 * f1 + f2) * 0.25;
    let air_atten = 1.0 / (1.0 + nt.dist * (f_mean / 3100.0).powf(2.2)).sqrt();
    let eff_amp = nt.amp * air_atten;
    let [l0, l1, l2, l3, l4, l5, l6, ..] = lat;

    // 1. The breathy direct note.
    let d = (a..b).find(|&i| t_rel(i) >= nt.dur).unwrap_or(b);
    if d > a {
        let (m0, m1) = (n0 + a as i64, n0 + d as i64);
        l0.prepare(12.0 + 7.0 * hash_u01(seed, 7601), (seed + 17) as u32, m0, m1, 1, 2);
        l1.prepare(42.0 + 26.0 * hash_u01(seed, 7607), (seed + 31) as u32, m0, m1, 1, 2);
        l2.prepare(24.0 + 18.0 * hash_u01(seed, 7639), (seed + 53) as u32, m0, m1, 1, 2);
        prepare_quad(l3, l4, 280.0 + 150.0 * nt.dist, seed + 101, m0, m1);
        prepare_quad(l5, l6, 780.0 + 300.0 * nt.dist, seed + 211, m0, m1);
        let ph0 = TWO_PI * hash_u01(seed, 7621);
        let h2 = (0.032 * (1.0 - nt.dist)).max(0.0) as f32;
        let tone_w = (1.0 - 0.55 * nt.breath) as f32;
        let (b_tight, b_air) = ((nt.breath * 0.62) as f32, (nt.breath * 0.24) as f32);
        let dir_scale = (eff_amp * (0.76 - 0.24 * nt.dist)) as f32;
        let pan_eff = nt.pan * (0.85 - 0.20 * nt.dist);
        let (g_l, g_r) = ((0.5 * (1.0 - pan_eff)).sqrt() as f32, (0.5 * (1.0 + pan_eff)).sqrt() as f32);
        let jit = nt.jitter as f32;
        for i in a..d {
            let n = n0 + i as i64;
            let u = t_rel(i) / nt.dur;
            let u2 = u * u;
            let u3 = u2 * u;
            let int_f = nt.dur * (f0 * (u - u2 + u3 / 3.0) + f1 * (u2 - (2.0 / 3.0) * u3) + f2 * (u3 / 3.0));
            let ph_jit = f64::from(jit * (1.8f32 * l0.spline(n) + 1.15f32 * l1.spline(n)));
            let phase = TWO_PI * int_f + ph_jit + ph0;
            let env = (PI * u.powf(nt.attack)).sin().powf(1.75) as f32;
            let env = env * (1.0f32 + 0.24f32 * l2.spline(n)).clamp(0.20, 1.45);
            let core = phase.sin() as f32 + h2 * env * ((2.0 * phase + 0.4).sin() as f32);
            let tight = quad(l3, l4, n, phase);
            let air = quad(l5, l6, n, phase);
            let onset = (1.30 - 0.60 * u) as f32;
            let sig = env * (tone_w * core + b_tight * tight + b_air * onset * air);
            out[0][i] += dir_scale * g_l * sig;
            out[1][i] += dir_scale * g_r * sig;
        }
    }

    // 2. The smooth decorrelated stereo diffuse tail (no discrete echoes).
    let (m0, m1) = (n0 + a as i64, n0 + b as i64);
    let f_tail = f_mean * (0.93 - 0.04 * nt.dist);
    let bw_tail = 480.0 + 360.0 * nt.dist;
    prepare_quad(l0, l1, bw_tail, seed + 401, m0, m1);
    prepare_quad(l2, l3, bw_tail, seed + 607, m0, m1);
    let rise_tau = 0.026 + 0.022 * nt.dist;
    let ph_off = TWO_PI * hash_u01(seed, 7703);
    let tail_scale = (eff_amp * (0.34 + 0.30 * nt.dist)) as f32;
    let bias_l = (0.5 * (1.0 - 0.35 * nt.pan)).sqrt() as f32;
    let bias_r = (0.5 * (1.0 + 0.35 * nt.pan)).sqrt() as f32;
    let taper = 0.02f64.max(0.5 * nt.tail_tau);
    for i in a..b {
        let n = n0 + i as i64;
        let t = t_rel(i);
        let env = ((1.0 - (-t / rise_tau).exp()) * (-(t - 0.45 * nt.dur).max(0.0) / nt.tail_tau).exp()) as f32;
        let env = env * ((tail_end - t) / taper).clamp(0.0, 1.0) as f32;
        let ph = TWO_PI * f_tail * t + ph_off;
        out[0][i] += tail_scale * bias_l * env * quad(l0, l1, n, ph);
        out[1][i] += tail_scale * bias_r * env * quad(l2, l3, n, ph + 1.57);
    }
    Some((a, b))
}

/// One cricket voice (`synth_cricket_voice`'s arguments, dsp-spec 5).
#[derive(Clone, Copy)]
struct Cricket {
    f_center: f64,
    bw_ring: f64,
    bw_scrape: f64,
    pulse_hz: f64,
    cell: f64,
    chirp_dur: f64,
    bout_seed: i64,
    chirp_seed: i64,
    amp: f64,
    pan: f64,
    bout_floor: f64,
    dropout: f64,
}

const CRICKETS: [Cricket; 3] = [
    Cricket {
        f_center: 9180.0,
        bw_ring: 95.0,
        bw_scrape: 700.0,
        pulse_hz: 47.0,
        cell: 0.36,
        chirp_dur: 0.088,
        bout_seed: 8101,
        chirp_seed: 8147,
        amp: 0.00044,
        pan: 0.44,
        bout_floor: 0.42,
        dropout: 0.07,
    },
    Cricket {
        f_center: 5120.0,
        bw_ring: 70.0,
        bw_scrape: 560.0,
        pulse_hz: 50.0,
        cell: 0.43,
        chirp_dur: 0.080,
        bout_seed: 8237,
        chirp_seed: 8273,
        amp: 0.00024,
        pan: -0.38,
        bout_floor: 0.0,
        dropout: 0.11,
    },
    Cricket {
        f_center: 8350.0,
        bw_ring: 115.0,
        bw_scrape: 780.0,
        pulse_hz: 43.0,
        cell: 0.49,
        chirp_dur: 0.074,
        bout_seed: 8389,
        chirp_seed: 8423,
        amp: 0.00028,
        pan: 0.66,
        bout_floor: 0.0,
        dropout: 0.12,
    },
];

/// `synth_cricket_voice` into `out` (every sample written). Outside a chirp the reference's product is zero, so those
/// samples are written as zero without evaluating the carrier.
fn cricket_voice(
    lat: &mut [Lattice; 8],
    scratch: &mut [Vec<f32>; 2],
    out: &mut [Vec<f32>; 2],
    n0: i64,
    len: usize,
    v: &Cricket,
) {
    let [l0, l1, l2, l3, l4, l5, l6, l7] = lat;
    let [bout, tmp] = scratch;
    let (m0, m1) = (n0, n0 + len as i64);
    fbm_block(l0, &mut tmp[..len], &mut bout[..len], n0, &[0.055, 0.135, 0.29], &[1.0, 0.55, 0.25], v.bout_seed);
    let floor = v.bout_floor as f32;
    let rest = (1.0 - v.bout_floor) as f32;
    let cs = v.chirp_seed;
    l0.prepare(10.0, (cs + 521) as u32, m0, m1, 1, 2);
    l1.prepare(180.0, (cs + 887) as u32, m0, m1, 1, 2);
    prepare_quad(l2, l3, v.bw_ring, cs + 1013, m0, m1);
    prepare_quad(l4, l5, v.bw_scrape, cs + 1237, m0, m1);
    prepare_quad(l6, l7, v.bw_ring * 1.35, cs + 1481, m0, m1);
    let max_jit = (v.cell - v.chirp_dur * 1.25 - 0.04).clamp(0.02, 0.065);
    let (amp, amp_scat) = (v.amp as f32, (v.amp * 0.24) as f32);
    let (g_l, g_r) = ((0.5 * (1.0 - v.pan)).sqrt() as f32, (0.5 * (1.0 + v.pan)).sqrt() as f32);
    let inv = (1.0f64 / 0.70) as f32;
    for i in 0..len {
        let n = n0 + i as i64;
        out[0][i] = 0.0;
        out[1][i] = 0.0;
        let t = n as f64 / SR_F;
        let u = t / v.cell;
        let ci = u.floor();
        let ciu = ci as i64 as u32;
        let r = |s: i64| unit(pcg_u32(ciu ^ s as u32));
        if r(cs + 397) <= v.dropout {
            continue;
        }
        let (r_on, r_dur, r_rate) = (r(cs), r(cs + 131), r(cs + 263));
        let t_in_cell = (u - ci) * v.cell;
        let t_start = 0.025 + max_jit * r_on;
        let d_c = v.chirp_dur * (0.88 + 0.24 * r_dur);
        let t_rel = t_in_cell - t_start;
        if !(t_rel > 0.0 && t_rel < d_c) {
            continue;
        }
        let u_c = (t_rel / d_c.max(1e-4)).clamp(0.0, 1.0);
        let chirp_win = (PI * u_c).sin().powf(1.15) as f32;
        let norm = ((bout[i] + 0.16f32) * 1.35f32).clamp(0.0, 1.0);
        let bout_env = floor + rest * (norm * norm * (3.0f32 - 2.0f32 * norm));

        let p_hz = v.pulse_hz * (0.96 + 0.08 * r_rate);
        let p_warp = f64::from(l0.spline(n)) * 0.06;
        let tick_phase = p_hz * t_rel.max(0.0) + p_warp;
        let tick = tick_phase.floor();
        let frac = tick_phase - tick;
        let tk_hash = ciu.wrapping_mul(131) ^ (tick as i64 as u32).wrapping_mul(1973) ^ ((cs + 701) as u32);
        let tk_gain = (0.78 + 0.40 * unit(pcg_u32(tk_hash))) as f32;
        let stroke = (PI * frac.clamp(0.0, 1.0)).sin().powf(3.2) as f32;
        let rough = (1.0f32 + 0.12f32 * l1.spline(n)).clamp(0.72, 1.28);
        let env = bout_env * chirp_win * stroke * tk_gain * rough;

        let f_j = v.f_center + (r_dur - 0.5) * 55.0;
        let ph_c = TWO_PI * f_j * t;
        let car_raw = 0.82f32 * quad(l2, l3, n, ph_c) + 0.18f32 * quad(l4, l5, n, ph_c);
        let car = (car_raw * 0.70f32).tanh() * inv;
        let ring_diff = quad(l6, l7, n, ph_c + 1.57);
        let dry = amp * env * car;
        let scat = amp_scat * env * ring_diff;
        out[0][i] = g_l * dry + g_r * scat;
        out[1][i] = g_r * dry + g_l * scat;
    }
}

// ---------------------------------------------------------------------------------------------------------------
// 44.1 kHz to 48 kHz (coordinator ruling a)
// ---------------------------------------------------------------------------------------------------------------

/// Upsampling and downsampling factors: 48 000 / 44 100 = 160 / 147.
const UP: i64 = 160;
const DOWN: i64 = 147;
/// Taps per output sample. The signal holds nothing above about 16.6 kHz (the H4 band's top), so the filter passes
/// to about 18 kHz and stops by about 23 kHz, well before the first image (44.1 kHz less 16.6 kHz).
const RS_TAPS: usize = 48;
const RS_HALF: i64 = RS_TAPS as i64 / 2;
/// The cutoff, as a fraction of the input's Nyquist frequency, and the Kaiser window's beta (about 90 dB).
const RS_CUTOFF: f64 = 0.93;
const RS_BETA: f64 = 9.0;

/// A fixed 147:160 polyphase resampler. Stateless: output frame `j` reads the 48 input samples around
/// `j * 147 / 160` ([`Resampler::input_span`]).
pub struct Resampler {
    /// `UP` phases of `RS_TAPS` coefficients each, every phase normalized to unit DC gain.
    coef: Vec<f32>,
}

impl Default for Resampler {
    fn default() -> Self {
        Self::new()
    }
}

/// The zeroth-order modified Bessel function of the first kind, by its series.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, q) = (1.0f64, 1.0f64, x * x / 4.0);
    for k in 1..64u32 {
        term *= q / f64::from(k * k);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

impl Resampler {
    pub fn new() -> Self {
        let mut coef = Vec::with_capacity(UP as usize * RS_TAPS);
        let norm_i0 = bessel_i0(RS_BETA);
        for phase in 0..UP {
            let start = coef.len();
            for t in 0..RS_TAPS as i64 {
                // The tap's distance from the output instant, in input samples.
                let d = (RS_HALF - 1 - t) as f64 + phase as f64 / UP as f64;
                let x = RS_CUTOFF * d;
                let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
                let w = d / RS_HALF as f64;
                let kaiser = if w.abs() >= 1.0 { 0.0 } else { bessel_i0(RS_BETA * (1.0 - w * w).sqrt()) / norm_i0 };
                coef.push(RS_CUTOFF * sinc * kaiser);
            }
            let sum: f64 = coef[start..].iter().sum();
            coef[start..].iter_mut().for_each(|c| *c /= sum);
        }
        Self { coef: coef.into_iter().map(|c| c as f32).collect() }
    }

    /// The input samples output frames `j0 .. j0 + count` read: the first one's index and how many.
    pub fn input_span(j0: i64, count: usize) -> (i64, usize) {
        let first = (j0 * DOWN).div_euclid(UP) - (RS_HALF - 1);
        let last = ((j0 + count as i64 - 1).max(j0) * DOWN).div_euclid(UP) + RS_HALF;
        (first, (last - first + 1) as usize)
    }

    /// Writes output frames `j0 .. j0 + out.len()` from `input`, which holds input samples from index `in0` on (at
    /// least [`Resampler::input_span`]'s).
    ///
    /// # Panics
    /// If `input` doesn't cover the span: the caller's bug.
    pub fn run(&self, j0: i64, input: &[f32], in0: i64, out: &mut [f32]) {
        for (k, o) in out.iter_mut().enumerate() {
            let p = (j0 + k as i64) * DOWN;
            let (base, phase) = (p.div_euclid(UP), p.rem_euclid(UP) as usize);
            let from = (base - (RS_HALF - 1) - in0) as usize;
            let x = &input[from..from + RS_TAPS];
            let c = &self.coef[phase * RS_TAPS..(phase + 1) * RS_TAPS];
            *o = x.iter().zip(c).map(|(a, b)| a * b).sum();
        }
    }
}

/// The ambience as a 48 kHz stereo stream: the synthesizer and the resampler, from a starting sample index on.
pub struct Stream {
    synth: Synth,
    resampler: Resampler,
    layers: Layers,
    /// The 44.1 kHz index of the resampler's input sample 0 (ruling f: random per world entry).
    offset: i64,
    /// The next output frame.
    next: i64,
    in_l: Vec<f32>,
    in_r: Vec<f32>,
}

impl Stream {
    /// The most frames one [`Stream::fill`] writes.
    pub const CHUNK: usize = 1024;

    /// A stream whose 44.1 kHz signal starts near sample `offset` (shifted by the resampler's reach, so no index is
    /// negative).
    pub fn new(offset: u32, layers: Layers) -> Self {
        Self::with_seed(offset, layers, 0)
    }

    /// The stream of variation `seed` ([`Synth::with_seed`]).
    pub fn with_seed(offset: u32, layers: Layers, seed: u32) -> Self {
        let (_, span) = Resampler::input_span(0, Self::CHUNK);
        let span = span + 1;
        Self {
            synth: Synth::with_seed(span, seed),
            resampler: Resampler::new(),
            layers,
            offset: i64::from(offset) + RS_HALF,
            next: 0,
            in_l: vec![0.0; span],
            in_r: vec![0.0; span],
        }
    }

    /// Changes the layers' gains from the next frame on (a source's row was edited).
    pub fn set_layers(&mut self, layers: Layers) {
        self.layers = layers;
    }

    /// Writes the next `left.len()` frames (at most [`Stream::CHUNK`]) at 48 kHz.
    ///
    /// # Panics
    /// If the lengths differ or exceed the chunk: the caller's bug.
    pub fn fill(&mut self, left: &mut [f32], right: &mut [f32]) {
        let count = left.len();
        assert!(count == right.len() && count <= Self::CHUNK, "ambience chunk of {count}");
        if count == 0 {
            return;
        }
        let (first, span) = Resampler::input_span(self.next, count);
        let (il, ir) = (&mut self.in_l[..span], &mut self.in_r[..span]);
        self.synth.render(self.offset + first, self.layers, il, ir);
        self.resampler.run(self.next, il, first, left);
        self.resampler.run(self.next, ir, first, right);
        self.next += count as i64;
    }

    /// Moves on `frames` frames without rendering them: the stream keeps no history, so a source out of earshot
    /// costs nothing and comes back where it would have been.
    pub fn skip(&mut self, frames: usize) {
        self.next += frames as i64;
    }

    /// The next output frame's index, counted from the stream's start.
    pub fn position(&self) -> i64 {
        self.next
    }
}

#[cfg(test)]
#[path = "ambience_tests.rs"]
mod tests;
