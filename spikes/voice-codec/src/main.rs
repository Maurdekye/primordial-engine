//! AV1 voice codec bake-off for opus-rs (voice-design.md 1, ruling C1, coordinator).
//!
//! voice-codec-bakeoff vectors <dir>              RFC 8251 vectors: decoder final range per packet, PCM vs .dec
//! voice-codec-bakeoff timing <dir>               per-20 ms-frame encode/decode/FEC/PLC time on the vectors' audio
//! voice-codec-bakeoff fuzz <dir> <secs> <threads> <crashdir>
//!                                                mutation fuzz of the decoder; every panic is saved
//!
//! Evidence only, never built into the engine. The fuzz build runs with debug assertions and overflow checks,
//! so std's UB checks turn an out-of-bounds `get_unchecked` into a panic.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod libopus;
mod opus_compare;
#[cfg(feature = "c2rust")]
mod c2rust;

use opus_rs::{Application, Bandwidth, OpusDecoder, OpusEncoder, Signal};

const RATE: i32 = 48_000;
const MAX_FRAME: usize = 5_760; // 120 ms at 48 kHz
const FRAME_20MS: usize = 960;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("vectors") => vectors(Path::new(&args[2]), decode_stream),
        // libopus itself, from the DLL at args[3]: the harness's sanity check.
        Some("vectors-libopus") => {
            let opus = libopus::Opus::open(Path::new(&args[3]));
            LIBOPUS.with(|l| *l.borrow_mut() = Some(opus));
            vectors(Path::new(&args[2]), |p, c| LIBOPUS.with(|l| l.borrow().as_ref().unwrap().decode_stream(p, c)))
        }
        #[cfg(feature = "c2rust")]
        Some("vectors-c2rust") => vectors(Path::new(&args[2]), c2rust::decode_stream),
        Some("timing") => timing(Path::new(&args[2])),
        Some("fuzz") => fuzz(
            Path::new(&args[2]),
            args[3].parse().expect("seconds"),
            args[4].parse().expect("threads"),
            Path::new(&args[5]),
        ),
        _ => {
            eprintln!("usage: vectors <dir> | timing <dir> | fuzz <dir> <secs> <threads> <crashdir>");
            2
        }
    };
    std::process::exit(code);
}

/// One opus_demo record: (payload, encoder final range). An empty payload is a lost packet.
fn read_bit(path: &Path) -> Vec<(Vec<u8>, u32)> {
    let data = fs::read(path).expect("read .bit");
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= data.len() {
        let len = u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
        let range = u32::from_be_bytes(data[i + 4..i + 8].try_into().unwrap());
        i += 8;
        assert!(i + len <= data.len(), "{}: truncated record", path.display());
        out.push((data[i..i + len].to_vec(), range));
        i += len;
    }
    out
}

fn to_i16(x: f32) -> i16 {
    (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

fn vector_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("vector dir")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".bit").map(str::to_owned))
        .collect();
    names.sort();
    names
}

fn decode_stream(packets: &[(Vec<u8>, u32)], channels: usize) -> Result<(Vec<i16>, usize, usize), String> {
    let mut dec = OpusDecoder::new(RATE, channels).map_err(str::to_owned)?;
    let mut pcm = Vec::new();
    let mut buf = vec![0f32; MAX_FRAME * channels];
    let (mut range_ok, mut range_bad) = (0, 0);
    for (n, (payload, range)) in packets.iter().enumerate() {
        let samples = dec.decode(payload, MAX_FRAME, &mut buf).map_err(|e| format!("packet {n}: {e}"))?;
        pcm.extend(buf[..samples * channels].iter().map(|&x| to_i16(x)));
        if !payload.is_empty() {
            if dec.final_range() == *range {
                range_ok += 1;
            } else {
                range_bad += 1;
            }
        }
    }
    Ok((pcm, range_ok, range_bad))
}

fn read_dec(path: &Path) -> Vec<i16> {
    fs::read(path).expect("read .dec").chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

/// (max |diff|, SNR dB) of `pcm` against `reference`; a mono decode is compared with the stereo reference's
/// downmix, as opus_compare does without -s.
fn compare(pcm: &[i16], reference: &[i16], channels: usize) -> (i32, f64, bool) {
    let reference: Vec<i16> = if channels == 1 {
        reference.chunks_exact(2).map(|c| ((i32::from(c[0]) + i32::from(c[1])) / 2) as i16).collect()
    } else {
        reference.to_vec()
    };
    let n = pcm.len().min(reference.len());
    let (mut sig, mut noise, mut max) = (0f64, 0f64, 0i32);
    for i in 0..n {
        let r = f64::from(reference[i]);
        let d = i32::from(pcm[i]) - i32::from(reference[i]);
        sig += r * r;
        noise += f64::from(d) * f64::from(d);
        max = max.max(d.abs());
    }
    let snr = if noise == 0.0 { f64::INFINITY } else { 10.0 * (sig / noise).log10() };
    (max, snr, pcm.len() == reference.len())
}

/// RFC 8251 11: a decoder passes a vector if its output matches either reference, testvectorNN.dec or
/// testvectorNNm.dec (both stereo 48 kHz). Without opus_compare's perceptual metric, this reports the decoder's
/// final range per packet (bit-exact range-coder state, the check opus_demo makes) and the SNR to each reference.
thread_local! {
    static LIBOPUS: std::cell::RefCell<Option<libopus::Opus>> = const { std::cell::RefCell::new(None) };
}

type Decode = fn(&[(Vec<u8>, u32)], usize) -> Result<(Vec<i16>, usize, usize), String>;

fn vectors(dir: &Path, decode: Decode) -> i32 {
    let mut failed = false;
    println!("vector,channels,packets,range_ok,range_bad,len_ok,max_diff_dec,snr_dec,max_diff_m,snr_m,q_dec,q_m,verdict");
    for name in vector_names(dir) {
        let packets = read_bit(&dir.join(format!("{name}.bit")));
        let dec = read_dec(&dir.join(format!("{name}.dec")));
        let dec_m = read_dec(&dir.join(format!("{name}m.dec")));
        for channels in [2usize, 1] {
            match decode(&packets, channels) {
                Err(e) => {
                    println!("{name},{channels},{},ERROR {e}", packets.len());
                    failed = true;
                }
                Ok((pcm, ok, bad)) => {
                    let (m1, s1, l1) = compare(&pcm, &dec, channels);
                    let (m2, s2, l2) = compare(&pcm, &dec_m, channels);
                    let q = |r: Result<f32, f64>| match r {
                        Ok(q) => format!("{q:.1}"),
                        Err(e) => format!("FAIL(err {e:.3})"),
                    };
                    let (q1, q2) = (opus_compare::compare(&dec, &pcm, channels), opus_compare::compare(&dec_m, &pcm, channels));
                    let pass = (q1.is_ok() || q2.is_ok()) && bad == 0 && l1 && l2;
                    println!(
                        "{name},{channels},{},{ok},{bad},{},{m1},{s1:.2},{m2},{s2:.2},{},{},{}",
                        packets.len(),
                        l1 && l2,
                        q(q1),
                        q(q2),
                        if pass { "PASS" } else { "FAIL" }
                    );
                    failed |= !pass;
                }
            }
        }
    }
    println!(
        "vectors: {}",
        if failed { "FAIL" } else { "PASS (opus_compare passes against .dec or m.dec, every final range matched)" }
    );
    i32::from(failed)
}

/// Mono 48 kHz audio for the encoder: every vector decoded to mono, concatenated.
fn speechish(dir: &Path) -> Vec<f32> {
    let mut out = Vec::new();
    for name in vector_names(dir) {
        let packets = read_bit(&dir.join(format!("{name}.bit")));
        let (pcm, _, _) = decode_stream(&packets, 1).expect("decode");
        out.extend(pcm.iter().map(|&s| f32::from(s) / 32768.0));
    }
    out
}

struct Stats(Vec<f64>);

impl Stats {
    fn line(&mut self, name: &str) -> String {
        self.0.sort_by(f64::total_cmp);
        let q = |p: f64| self.0[((self.0.len() - 1) as f64 * p) as usize];
        format!(
            "{name}: n={} p50={:.1}us p99={:.1}us max={:.1}us ({:.2}% of a 20 ms frame at p99)",
            self.0.len(),
            q(0.5),
            q(0.99),
            q(1.0),
            q(0.99) / 200.0
        )
    }
}

fn encoder(complexity: i32, bitrate: i32) -> OpusEncoder {
    let mut enc = OpusEncoder::new(RATE, 1, Application::Voip).expect("encoder");
    enc.complexity = complexity;
    enc.bitrate_bps = bitrate;
    enc.use_inband_fec = true;
    enc.packet_loss_perc = 10;
    enc.set_dtx(true);
    enc.set_signal(Signal::Voice);
    enc.set_max_bandwidth(Bandwidth::Fullband);
    enc
}

fn timing(dir: &Path) -> i32 {
    let audio = speechish(dir);
    println!("timing: {:.1} s of mono audio from the vectors", audio.len() as f64 / f64::from(RATE));
    for (complexity, bitrate) in [(5, 24_000), (8, 24_000), (10, 24_000), (8, 32_000)] {
        let mut enc = encoder(complexity, bitrate);
        let mut dec = OpusDecoder::new(RATE, 1).expect("decoder");
        let (mut te, mut td, mut tf, mut tp) = (Stats(vec![]), Stats(vec![]), Stats(vec![]), Stats(vec![]));
        let mut packet = [0u8; 1500];
        let mut out = vec![0f32; MAX_FRAME];
        let mut bytes = 0usize;
        let mut sent = 0usize;
        let mut frames = 0usize;
        let mut prev: Option<Vec<u8>> = None;
        for frame in audio.chunks_exact(FRAME_20MS) {
            frames += 1;
            let t = Instant::now();
            let len = enc.encode(frame, FRAME_20MS, &mut packet).expect("encode");
            te.0.push(t.elapsed().as_secs_f64() * 1e6);
            if len > 2 {
                bytes += len;
                sent += 1;
            }
            let p = packet[..len].to_vec();
            let t = Instant::now();
            dec.decode(&p, FRAME_20MS, &mut out).expect("decode");
            td.0.push(t.elapsed().as_secs_f64() * 1e6);
            if frames % 10 == 0 {
                let t = Instant::now();
                dec.decode_fec(&p, FRAME_20MS, &mut out).expect("fec");
                tf.0.push(t.elapsed().as_secs_f64() * 1e6);
                let t = Instant::now();
                dec.decode(&[], FRAME_20MS, &mut out).expect("plc");
                tp.0.push(t.elapsed().as_secs_f64() * 1e6);
            }
            prev = Some(p);
        }
        let _ = prev;
        let secs = frames as f64 * 0.02;
        println!(
            "complexity={complexity} bitrate={bitrate}: frames={frames} non-dtx_packets={sent} \
             mean_non-dtx_bytes={:.1} payload_kbit_s={:.2}",
            bytes as f64 / sent.max(1) as f64,
            bytes as f64 * 8.0 / secs / 1000.0
        );
        println!("  {}", te.line("encode"));
        println!("  {}", td.line("decode"));
        println!("  {}", tf.line("decode_fec"));
        println!("  {}", tp.line("plc"));
    }
    0
}

/// xorshift64*: a small deterministic generator per fuzz thread.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn mutate(rng: &mut Rng, corpus: &[Vec<u8>]) -> Vec<u8> {
    let mut p = corpus[rng.below(corpus.len())].clone();
    match rng.below(8) {
        0 => {
            let len = 1 + rng.below(1276);
            p = (0..len).map(|_| rng.next() as u8).collect();
        }
        1 => {
            if !p.is_empty() {
                p[0] = rng.next() as u8; // a new TOC: mode, bandwidth, frame count code
            }
        }
        2 => {
            let len = rng.below(p.len() + 1);
            p.truncate(len);
        }
        3 => {
            let extra = rng.below(64);
            p.extend((0..extra).map(|_| rng.next() as u8));
            p.truncate(1276);
        }
        4 => {
            let other = &corpus[rng.below(corpus.len())];
            let cut = rng.below(p.len() + 1);
            let from = rng.below(other.len() + 1);
            p.truncate(cut);
            p.extend_from_slice(&other[from..]);
            p.truncate(1276);
        }
        _ => {
            for _ in 0..1 + rng.below(8) {
                if !p.is_empty() {
                    let i = rng.below(p.len());
                    p[i] ^= 1 << rng.below(8);
                }
            }
        }
    }
    p
}

fn fuzz(dir: &Path, secs: u64, threads: usize, crashes: &Path) -> i32 {
    fs::create_dir_all(crashes).expect("crash dir");
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    for name in vector_names(dir) {
        corpus.extend(read_bit(&dir.join(format!("{name}.bit"))).into_iter().map(|(p, _)| p).filter(|p| !p.is_empty()));
    }
    // Our own encoder's packets, the shape voice will send.
    let audio = speechish(dir);
    let mut enc = encoder(8, 24_000);
    let mut packet = [0u8; 1500];
    for frame in audio.chunks_exact(FRAME_20MS).take(20_000) {
        let len = enc.encode(frame, FRAME_20MS, &mut packet).expect("encode");
        corpus.push(packet[..len].to_vec());
    }
    println!("fuzz: corpus {} packets, {threads} threads, {secs} s", corpus.len());
    let corpus = Arc::new(corpus);
    let execs = Arc::new(AtomicU64::new(0));
    let panics = Arc::new(AtomicU64::new(0));
    let errors = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    std::panic::set_hook(Box::new(|_| {})); // counted and saved below; keep stderr quiet
    let deadline = Instant::now() + Duration::from_secs(secs);
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let (corpus, execs, panics, errors, stop) =
                (corpus.clone(), execs.clone(), panics.clone(), errors.clone(), stop.clone());
            let crashes: PathBuf = crashes.to_path_buf();
            std::thread::spawn(move || {
                let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (t as u64 + 1).wrapping_mul(0xd1b5_4a32_d192_ed03));
                let mut out = vec![0f32; MAX_FRAME * 2];
                let mut history: Vec<Vec<u8>> = Vec::new();
                let mut channels = 1;
                let mut dec = OpusDecoder::new(RATE, channels).unwrap();
                let mut local = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    if local % 1000 == 0 {
                        channels = 1 + rng.below(2);
                        dec = OpusDecoder::new(RATE, channels).unwrap();
                        history.clear();
                    }
                    let p = mutate(&mut rng, &corpus);
                    let call = rng.below(10);
                    let frame = [120, 240, 480, 960, 1920, 2880, MAX_FRAME][rng.below(7)];
                    history.push(p.clone());
                    let r = catch_unwind(AssertUnwindSafe(|| match call {
                        0 => dec.decode_fec(&p, frame, &mut out[..frame * channels]),
                        1 => dec.decode(&[], frame, &mut out[..frame * channels]),
                        _ => dec.decode(&p, MAX_FRAME, &mut out[..MAX_FRAME * channels]),
                    }));
                    match r {
                        Ok(Ok(_)) => {}
                        Ok(Err(_)) => {
                            errors.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            let n = panics.fetch_add(1, Ordering::Relaxed);
                            let msg = e
                                .downcast_ref::<String>()
                                .cloned()
                                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                                .unwrap_or_default();
                            if n < 200 {
                                let base = crashes.join(format!("t{t}-{n}"));
                                let mut seq = Vec::new();
                                for h in &history {
                                    seq.extend_from_slice(&(h.len() as u32).to_be_bytes());
                                    seq.extend_from_slice(h);
                                }
                                let _ = fs::write(base.with_extension("seq"), seq);
                                let _ = fs::write(
                                    base.with_extension("txt"),
                                    format!("call={call} channels={channels} frame={frame}\n{msg}\n"),
                                );
                            }
                            dec = OpusDecoder::new(RATE, channels).unwrap();
                            history.clear();
                        }
                    }
                    if history.len() > 64 {
                        history.remove(0);
                    }
                    local += 1;
                    if local % 256 == 0 {
                        execs.fetch_add(256, Ordering::Relaxed);
                    }
                }
            })
        })
        .collect();
    let start = Instant::now();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(60).min(deadline - Instant::now()));
        println!(
            "fuzz: {:.0} s execs={} errors={} panics={}",
            start.elapsed().as_secs_f64(),
            execs.load(Ordering::Relaxed),
            errors.load(Ordering::Relaxed),
            panics.load(Ordering::Relaxed)
        );
    }
    stop.store(true, Ordering::Relaxed);
    for h in handles {
        let _ = h.join();
    }
    let p = panics.load(Ordering::Relaxed);
    println!(
        "fuzz: done execs={} errors={} panics={p} -> {}",
        execs.load(Ordering::Relaxed),
        errors.load(Ordering::Relaxed),
        if p == 0 { "PASS" } else { "FAIL" }
    );
    i32::from(p > 0)
}
