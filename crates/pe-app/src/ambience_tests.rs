use super::*;

#[path = "ambience_golden.rs"]
mod golden;

/// The largest difference from the reference allowed, as a fraction of the window's peak: the reference sums in a
/// different order (numpy's convolution, its float32 transcendentals), so agreement is to rounding, not to the bit.
const REL_TOL: f32 = 1e-3;

fn render(n0: i64, layers: Layers, len: usize) -> (Vec<f32>, Vec<f32>) {
    let mut s = Synth::new(len);
    let (mut l, mut r) = (vec![0.0; len], vec![0.0; len]);
    s.render(n0, layers, &mut l, &mut r);
    (l, r)
}

#[test]
fn the_hash_matches_the_reference_bit_for_bit() {
    // Values printed by breeze_synth.py's pcg_u32, hash_u01_scalar and hash_gauss.
    assert_eq!([0, 1, 12_345, u32::MAX].map(pcg_u32), [129_708_002, 2_831_084_092, 4_099_845_390, 3_861_530_882]);
    assert_eq!(hash_u01(-37 + 7000, 7601), 0.131_469_583_837_315_44);
    assert_eq!([0, 1, -2].map(|k| hash_gauss(k, 5003)), [-1.048_595_5, -0.279_332, -0.084_363_39]);
    assert_eq!(hash_u01(-1, 0), hash_u01(i64::from(u32::MAX), 0), "indices wrap to 32 bits");
    let g: f64 = (0..100_000).map(|k| f64::from(hash_gauss(k, 5003))).sum::<f64>() / 100_000.0;
    assert!(g.abs() < 0.02, "near-zero mean: {g}");
}

#[test]
fn the_air_firs_match_the_reference() {
    for (h, want) in golden::FIRS.iter().enumerate() {
        let got = design_bp_fir(AIR[h].0, AIR[h].1);
        for (a, b) in got.iter().zip(want) {
            assert!((a - b).abs() < 1e-6, "H{}: {a} against {b}", h + 1);
        }
    }
}

#[test]
fn every_layer_matches_the_reference_renderer() {
    for (name, n0, breeze, birds, crickets, want_l, want_r) in golden::CASES {
        let (l, r) = render(n0, Layers { breeze, birds, crickets }, want_l.len());
        let peak = want_l.iter().chain(&want_r).fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.0, "{name}: the golden window is silent");
        for (i, ((a, b), (c, d))) in l.iter().zip(&want_l).zip(r.iter().zip(&want_r)).enumerate() {
            assert!((a - b).abs() <= REL_TOL * peak, "{name} L[{i}]: {a} against {b} (peak {peak})");
            assert!((c - d).abs() <= REL_TOL * peak, "{name} R[{i}]: {c} against {d} (peak {peak})");
        }
    }
}

#[test]
fn any_split_into_blocks_gives_the_same_samples() {
    let layers = Layers::default();
    for n0 in [0, 2_241_000, 3_000_000] {
        let (whole_l, whole_r) = render(n0, layers, 1000);
        let mut s = Synth::new(1000);
        let (mut l, mut r) = (vec![0.0; 1000], vec![0.0; 1000]);
        let mut at = 0;
        for len in [1, 7, 128, 300, 64, 500] {
            s.render(n0 + at as i64, layers, &mut l[at..at + len], &mut r[at..at + len]);
            at += len;
        }
        assert_eq!(at, 1000);
        assert_eq!((l, r), (whole_l, whole_r), "at {n0}");
    }
}

#[test]
fn the_resampler_passes_dc_and_a_tone() {
    let rs = Resampler::new();
    let (first, span) = Resampler::input_span(1000, 480);
    let dc = vec![1.0f32; span];
    let mut out = vec![0.0f32; 480];
    rs.run(1000, &dc, first, &mut out);
    assert!(out.iter().all(|x| (x - 1.0).abs() < 1e-5), "DC");

    // A 1 kHz tone at 44.1 kHz comes out as the same tone at 48 kHz.
    let tone: Vec<f32> = (0..span as i64).map(|i| (TWO_PI * 1000.0 * (first + i) as f64 / SR_F).sin() as f32).collect();
    rs.run(1000, &tone, first, &mut out);
    for (k, o) in out.iter().enumerate() {
        let want = (TWO_PI * 1000.0 * (1000 + k as i64) as f64 / f64::from(OUT_RATE)).sin() as f32;
        assert!((o - want).abs() < 1e-3, "frame {k}: {o} against {want}");
    }
    // And 16 kHz, the top of the air band, still passes nearly whole.
    let tone: Vec<f32> =
        (0..span as i64).map(|i| (TWO_PI * 16_000.0 * (first + i) as f64 / SR_F).sin() as f32).collect();
    rs.run(1000, &tone, first, &mut out);
    let rms = (out.iter().map(|x| x * x).sum::<f32>() / out.len() as f32).sqrt();
    assert!((rms - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.05, "16 kHz at {rms}");
}

#[test]
fn the_stream_is_at_the_specified_level() {
    // dsp-spec 5: the master trim calibrates the whole to about -51.2 dBFS RMS. Four seconds from a random start.
    let mut s = Stream::new(987_654, Layers::default());
    let (mut l, mut r) = (vec![0.0; Stream::CHUNK], vec![0.0; Stream::CHUNK]);
    let (mut sum, mut count) = (0.0f64, 0usize);
    for _ in 0..(4 * OUT_RATE as usize / Stream::CHUNK) {
        s.fill(&mut l, &mut r);
        sum += l.iter().chain(&r).map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>();
        count += 2 * Stream::CHUNK;
    }
    let db = 10.0 * (sum / count as f64).log10();
    assert!((-56.0..-47.0).contains(&db), "{db:.1} dBFS");
}

/// A `Sound` row's seed (world-model.md 3.2): 0 is the reference itself; another seed is another variation of the
/// same sound, at about the same level, and the same seed always gives the same samples.
#[test]
fn a_seed_is_a_variation_and_seed_0_is_the_reference() {
    assert_eq!(salt_of(0), 0);
    let render = |seed: u32| {
        let mut s = Synth::with_seed(4410, seed);
        let (mut l, mut r) = (vec![0.0; 4410], vec![0.0; 4410]);
        s.render(441_000, Layers::default(), &mut l, &mut r);
        (l, r)
    };
    let reference = {
        let mut s = Synth::new(4410);
        let (mut l, mut r) = (vec![0.0; 4410], vec![0.0; 4410]);
        s.render(441_000, Layers::default(), &mut l, &mut r);
        (l, r)
    };
    assert_eq!(render(0), reference, "seed 0 is the reference renderer's output");
    let other = render(7);
    assert_ne!(other, reference, "another seed is another variation");
    assert_eq!(render(7), other, "and the same seed gives the same samples");
    let rms = |x: &[f32]| (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
    let ratio = rms(&other.0) / rms(&reference.0);
    assert!((0.25..4.0).contains(&ratio), "about the same level: {ratio}");
    // Each layer varies on its own. The lattices' salt is not the synthesizer's, so a seed salted by the caller and
    // again by a lattice keeps its variation instead of cancelling back to the reference.
    for seed in [7, 12_345, u32::MAX] {
        let s = Synth::with_seed(1, seed);
        assert!(s.lat.iter().all(|l| l.salt != s.salt && l.salt != 0), "seed {seed}");
    }
    // Half a second around where the reference sounds in each layer (the golden cases' windows): seed 7 differs there.
    let layer = |seed: u32, layers: Layers, at: i64| {
        let mut s = Synth::with_seed(Stream::CHUNK, seed);
        let (mut l, mut r) = (vec![0.0; Stream::CHUNK], vec![0.0; Stream::CHUNK]);
        let mut out = Vec::new();
        for n0 in (at - 11_025..at + 11_025).step_by(Stream::CHUNK) {
            s.render(n0, layers, &mut l, &mut r);
            out.extend_from_slice(&l);
            out.extend_from_slice(&r);
        }
        out
    };
    for (only, at) in [
        (Layers { breeze: 1.0, birds: 0.0, crickets: 0.0 }, 123_457),
        (Layers { breeze: 0.0, birds: 1.0, crickets: 0.0 }, 2_241_089),
        (Layers { breeze: 0.0, birds: 0.0, crickets: 1.0 }, 241_853),
    ] {
        let reference = layer(0, only, at);
        assert!(reference.iter().any(|&x| x != 0.0), "{only:?}: the reference sounds at {at}");
        assert_ne!(layer(7, only, at), reference, "{only:?} varies with the seed");
    }
}

/// What a world can hand the synth: a start anywhere up to `u32::MAX >> 4`, a session days long, any seed an edit
/// writes, layers up to their cap. Every sample stays a number below full scale, and nothing panics.
#[test]
fn far_indices_and_any_seed_stay_finite_and_below_full_scale() {
    let seeds = [0, 7, 12_345, 0x9E37_79B9, 0xDEAD_BEEF, u32::MAX];
    let day = 86_400 * i64::from(SR);
    let check = |l: &[f32], r: &[f32], what: &str| {
        for (i, x) in l.iter().chain(r).enumerate() {
            assert!(x.is_finite() && x.abs() < 1.0, "{what}: sample {i} is {x}");
        }
    };
    for (k, &seed) in seeds.iter().enumerate() {
        let layers = if k % 2 == 0 { Layers::default() } else { Layers { breeze: 4.0, birds: 4.0, crickets: 4.0 } };
        let mut synth = Synth::with_seed(Stream::CHUNK, seed);
        let (mut l, mut r) = (vec![0.0; Stream::CHUNK], vec![0.0; Stream::CHUNK]);
        for n0 in [i64::from(u32::MAX >> 4), i64::from(u32::MAX >> 4) + day, 7 * day, 30 * day + 12_345] {
            synth.render(n0, layers, &mut l, &mut r);
            check(&l, &r, &format!("synth seed {seed} at {n0}"));
        }
        let mut stream = Stream::with_seed(u32::MAX >> 4, layers, seed);
        let (mut l, mut r) = ([0.0; 256], [0.0; 256]);
        for _ in 0..3 {
            stream.fill(&mut l, &mut r);
            check(&l, &r, &format!("stream seed {seed}"));
            stream.skip(86_400 * OUT_RATE as usize);
        }
    }
}
