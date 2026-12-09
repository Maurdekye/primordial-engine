//! Renders the dawn ambience (pe-app `ambience`) offline, for listening and for the equivalence check against the
//! reference renderer, and times it.
//!
//! ```text
//! cargo run --release -p pe-app --example ambience_wav -- wav <out.wav> [seconds] [offset] [seed] [rate]
//! cargo run --release -p pe-app --example ambience_wav -- bench [seconds] [sources]
//! ```
//!
//! `wav` writes 32-bit float stereo. `rate` 48000 (the default) is what PE plays: the 44.1 kHz synthesizer through
//! the 147:160 resampler, as world sound streams it. `rate` 44100 is the synthesizer alone, sample `offset` on, to
//! compare with `breeze_synth.py` rendering the same samples. `offset` is a 44.1 kHz sample index; `seed` is a
//! `Sound` row's seed (0, the default, is the reference).
//!
//! `bench` renders `seconds` of 48 kHz audio for each of `sources` streams in the chunk size world sound uses, and
//! prints how long that took against real time: the CPU a machine spends per playing source.

use std::io::Write;
use std::time::Instant;

use pe_app::ambience::{Layers, OUT_RATE, SR, Stream, Synth};

/// The chunk world sound renders in (steam_audio/worldsound.rs).
const CHUNK: usize = 256;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, default: f64| args.get(i).map_or(default, |s| s.parse::<f64>().expect("a number"));
    match args.first().map(String::as_str) {
        Some("wav") => {
            let path = args.get(1).expect("an output path");
            let seconds = num(2, 30.0);
            let offset = num(3, 0.0) as u32;
            let seed = num(4, 0.0) as u32;
            let rate = num(5, f64::from(OUT_RATE)) as u32;
            let frames = (seconds * f64::from(rate)) as usize;
            let (mut left, mut right) = (vec![0.0f32; frames], vec![0.0f32; frames]);
            if rate == OUT_RATE {
                let mut s = Stream::with_seed(offset, Layers::default(), seed);
                for (l, r) in left.chunks_mut(CHUNK).zip(right.chunks_mut(CHUNK)) {
                    s.fill(l, r);
                }
            } else {
                assert_eq!(rate, SR, "rate is 48000 (PE) or 44100 (the synthesizer alone)");
                let block = 4410;
                let mut s = Synth::with_seed(block, seed);
                for (i, (l, r)) in left.chunks_mut(block).zip(right.chunks_mut(block)).enumerate() {
                    s.render(i64::from(offset) + (i * block) as i64, Layers::default(), l, r);
                }
            }
            write_wav(path, rate, &left, &right).expect("the wav written");
            let rms = |x: &[f32]| (x.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
            let db = 20.0 * ((rms(&left) + rms(&right)) / 2.0).log10();
            println!("{path}: {seconds} s at {rate} Hz, offset {offset}, seed {seed}, {db:.1} dBFS RMS");
        }
        Some("bench") => {
            let seconds = num(1, 10.0);
            let sources = num(2, 1.0) as usize;
            let frames = (seconds * f64::from(OUT_RATE)) as usize;
            let mut streams: Vec<Stream> =
                (0..sources).map(|i| Stream::with_seed(i as u32 * 1_000_003, Layers::default(), 0)).collect();
            let (mut l, mut r) = ([0.0f32; CHUNK], [0.0f32; CHUNK]);
            let start = Instant::now();
            for _ in 0..frames / CHUNK {
                for s in &mut streams {
                    s.fill(&mut l, &mut r);
                }
            }
            let took = start.elapsed().as_secs_f64();
            println!(
                "{sources} source(s), {seconds} s of 48 kHz stereo in {took:.3} s: {:.2} % of one core per source",
                100.0 * took / seconds / sources as f64
            );
        }
        _ => {
            eprintln!("usage: ambience_wav wav <out.wav> [seconds] [offset] [seed] [rate] | bench [seconds] [sources]");
            std::process::exit(2);
        }
    }
}

/// A 32-bit float stereo WAV (format 3, IEEE float).
fn write_wav(path: &str, rate: u32, left: &[f32], right: &[f32]) -> std::io::Result<()> {
    let data = (left.len() * 8) as u32;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + data).to_le_bytes())?;
    out.write_all(b"WAVEfmt ")?;
    out.write_all(&16u32.to_le_bytes())?;
    out.write_all(&3u16.to_le_bytes())?;
    out.write_all(&2u16.to_le_bytes())?;
    out.write_all(&rate.to_le_bytes())?;
    out.write_all(&(rate * 8).to_le_bytes())?;
    out.write_all(&8u16.to_le_bytes())?;
    out.write_all(&32u16.to_le_bytes())?;
    out.write_all(b"data")?;
    out.write_all(&data.to_le_bytes())?;
    for (l, r) in left.iter().zip(right) {
        out.write_all(&l.to_le_bytes())?;
        out.write_all(&r.to_le_bytes())?;
    }
    out.flush()
}
