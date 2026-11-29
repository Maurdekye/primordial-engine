//! libopus for in-game voice (AV1; coordinator ruling C1 = C): the unmodified library, built from
//! Xiph's 1.5.2 release by scripts/voice/build-libopus.sh, loaded at run time through the same pin as Steam Audio
//! (pinned.rs), so only the bytes whose SHA-256 is below are ever loaded. The decoder parses peers' bytes, and
//! libopus is the reference implementation, fuzzed by OSS-Fuzz.
//!
//! Mono, 48 kHz, 20 ms frames (pe-voice). The encoder runs as voice-design.md 1 says: VoIP, about 24 kbit/s VBR,
//! complexity 8, in-band FEC, DTX, the signal hinted as voice. The low-bitrate tier's encoder (pe-net
//! voice_tier.rs) runs beside it on the same frames: 12 kbit/s VBR, at most wideband, no in-band FEC (its frames
//! travel three to a packet, so a frame's FEC would mostly be lost with it), each frame at most `MAX_LOW_OPUS`
//! bytes.

use std::ffi::{c_char, c_int, c_void};
use std::path::Path;
use std::sync::Arc;

use libloading::Library;
use pe_voice::FRAME_SAMPLES;
use pe_voice::packet::{MAX_LOW_OPUS, MAX_OPUS, Tier};
use pe_voice::speaker::Decode;

/// opus.dll / libopus.so.0 as scripts/voice/build-libopus.sh builds them (libopus-build.txt records each build): the
/// committed pins, unless the build sets `PE_LIBOPUS_SHA256` (build.rs; the release workflow pins its own build).
#[cfg(windows)]
const OPUS_SHA256_DEFAULT: &str = "99b996b796c1636c37c00047b0dbfaca3b095344b43c5b483b8e2ca71af54d0a";
/// Built on Ubuntu 24.04 (gcc 13.3, glibc 2.39); it needs glibc 2.29 or newer.
#[cfg(target_os = "linux")]
const OPUS_SHA256_DEFAULT: &str = "b97020dc1935faf3d83b8b89d1ba4fb04d7fcd33083a7953f174b149171146b0";
pub(super) const OPUS_SHA256: &str = {
    let pin = env!("PE_LIBOPUS_PIN");
    if pin.is_empty() { OPUS_SHA256_DEFAULT } else { pin }
};

const APPLICATION_VOIP: c_int = 2048;
const SIGNAL_VOICE: c_int = 3001;
const SET_BITRATE: c_int = 4002;
const SET_COMPLEXITY: c_int = 4010;
const SET_INBAND_FEC: c_int = 4012;
const SET_PACKET_LOSS_PERC: c_int = 4014;
const SET_DTX: c_int = 4016;
const SET_SIGNAL: c_int = 4024;
const SET_MAX_BANDWIDTH: c_int = 4004;
const BANDWIDTH_WIDEBAND: c_int = 1103;
const BANDWIDTH_FULLBAND: c_int = 1105;
const RESET_STATE: c_int = 4028;
const RATE: i32 = 48_000;

/// The voice encoder's bitrate, bits a second.
pub(super) const BITRATE: c_int = 24_000;
/// The low-bitrate tier's: its floor is 10 kbit/s (the tier's requirements), so it never goes lower.
pub(super) const BITRATE_LOW: c_int = 12_000;

type Create = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void;
type EncoderCreate = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
type DecodeFloat = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut f32, c_int, c_int) -> c_int;
type EncodeFloat = unsafe extern "C" fn(*mut c_void, *const f32, c_int, *mut u8, i32) -> i32;
type Ctl = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Version = unsafe extern "C" fn() -> *const c_char;

struct Api {
    _lib: Library,
    decoder_create: Create,
    decode_float: DecodeFloat,
    decoder_ctl: Ctl,
    decoder_destroy: Destroy,
    encoder_create: EncoderCreate,
    encode_float: EncodeFloat,
    encoder_ctl: Ctl,
    encoder_destroy: Destroy,
    version: String,
}

/// The loaded library. Cloning shares it; every decoder and encoder keeps it loaded.
#[derive(Clone)]
pub(crate) struct Libopus(Arc<Api>);

impl Libopus {
    /// Verifies and loads libopus at `path`.
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let pinned = super::pinned::pin(path, OPUS_SHA256)?;
        // SAFETY: the pinned bytes are libopus 1.5.2 as our script builds it; the symbols below have these C
        // signatures in its opus.h.
        unsafe {
            let lib = Library::new(pinned.load_path()).map_err(|e| format!("{}: {e}", path.display()))?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(|e| format!("libopus {}: {e}", $name))?
                };
            }
            let version: Version = sym!("opus_get_version_string");
            let version = std::ffi::CStr::from_ptr(version()).to_string_lossy().into_owned();
            let api = Api {
                decoder_create: sym!("opus_decoder_create"),
                decode_float: sym!("opus_decode_float"),
                decoder_ctl: sym!("opus_decoder_ctl"),
                decoder_destroy: sym!("opus_decoder_destroy"),
                encoder_create: sym!("opus_encoder_create"),
                encode_float: sym!("opus_encode_float"),
                encoder_ctl: sym!("opus_encoder_ctl"),
                encoder_destroy: sym!("opus_encoder_destroy"),
                version,
                _lib: lib,
            };
            Ok(Self(Arc::new(api)))
        }
    }

    pub(crate) fn version(&self) -> &str {
        &self.0.version
    }

    pub(crate) fn decoder(&self) -> Result<Decoder, String> {
        let mut err = 0;
        // SAFETY: a valid rate and channel count; the state is destroyed in Drop.
        let st = unsafe { (self.0.decoder_create)(RATE, 1, &mut err) };
        if st.is_null() || err != 0 {
            return Err(format!("opus_decoder_create: {err}"));
        }
        Ok(Decoder { api: self.0.clone(), st })
    }

    pub(crate) fn encoder(&self, tier: Tier) -> Result<Encoder, String> {
        let mut err = 0;
        // SAFETY: as above.
        let st = unsafe { (self.0.encoder_create)(RATE, 1, APPLICATION_VOIP, &mut err) };
        if st.is_null() || err != 0 {
            return Err(format!("opus_encoder_create: {err}"));
        }
        let max = match tier {
            Tier::Normal => MAX_OPUS,
            Tier::Low => MAX_LOW_OPUS,
        };
        let enc = Encoder { api: self.0.clone(), st, max };
        let (bitrate, fec, bandwidth) = match tier {
            Tier::Normal => (BITRATE, 1, BANDWIDTH_FULLBAND),
            Tier::Low => (BITRATE_LOW, 0, BANDWIDTH_WIDEBAND),
        };
        for (request, value) in [
            (SET_BITRATE, bitrate),
            (SET_MAX_BANDWIDTH, bandwidth),
            (SET_COMPLEXITY, 8),
            (SET_INBAND_FEC, fec),
            (SET_PACKET_LOSS_PERC, 10),
            (SET_DTX, 1),
            (SET_SIGNAL, SIGNAL_VOICE),
        ] {
            // SAFETY: each of these requests takes one opus_int32 by value.
            let code = unsafe { (self.0.encoder_ctl)(enc.st, request, value) };
            if code != 0 {
                return Err(format!("opus_encoder_ctl({request}, {value}): {code}"));
            }
        }
        Ok(enc)
    }
}

/// One speaker's decoder.
pub(crate) struct Decoder {
    api: Arc<Api>,
    st: *mut c_void,
}

// SAFETY: the state is owned by this value alone and libopus keeps no thread affinity.
unsafe impl Send for Decoder {}

impl Decoder {
    fn run(&mut self, data: &[u8], fec: bool, out: &mut [f32; FRAME_SAMPLES]) -> bool {
        let (ptr, len) = if data.is_empty() { (std::ptr::null(), 0) } else { (data.as_ptr(), data.len() as i32) };
        // SAFETY: `out` holds FRAME_SAMPLES mono samples; `ptr` is null (conceal) or `len` readable bytes.
        let n = unsafe {
            (self.api.decode_float)(self.st, ptr, len, out.as_mut_ptr(), FRAME_SAMPLES as c_int, c_int::from(fec))
        };
        n == FRAME_SAMPLES as c_int
    }
}

impl Decode for Decoder {
    fn decode(&mut self, opus: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> bool {
        !opus.is_empty() && self.run(opus, false, out)
    }

    fn decode_fec(&mut self, next: &[u8], out: &mut [f32; FRAME_SAMPLES]) -> bool {
        !next.is_empty() && self.run(next, true, out)
    }

    fn conceal(&mut self, out: &mut [f32; FRAME_SAMPLES]) -> bool {
        self.run(&[], false, out)
    }

    fn reset(&mut self) {
        // SAFETY: OPUS_RESET_STATE takes no argument.
        unsafe { (self.api.decoder_ctl)(self.st, RESET_STATE) };
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { (self.api.decoder_destroy)(self.st) }
    }
}

/// The local mic's encoder, one per tier.
pub(crate) struct Encoder {
    api: Arc<Api>,
    st: *mut c_void,
    /// The largest packet it writes: `MAX_OPUS`, or `MAX_LOW_OPUS` for the low tier.
    max: usize,
}

// SAFETY: as Decoder.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Encodes one 20 ms frame into `out`, at most the tier's largest packet; the packet's length, or `None` on an
    /// error.
    pub(crate) fn encode(&mut self, pcm: &[f32; FRAME_SAMPLES], out: &mut [u8; MAX_OPUS]) -> Option<usize> {
        // SAFETY: `pcm` holds one frame; `out` has MAX_OPUS writable bytes, of which libopus writes at most `max`
        // (<= MAX_OPUS).
        let n = unsafe {
            (self.api.encode_float)(self.st, pcm.as_ptr(), FRAME_SAMPLES as c_int, out.as_mut_ptr(), self.max as i32)
        };
        usize::try_from(n).ok().filter(|&n| n > 0)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { (self.api.encoder_destroy)(self.st) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode a tone, decode it, conceal and recover a frame: needs the pinned build at PE_LIBOPUS_LIB.
    #[test]
    #[ignore = "requires the pinned libopus build at PE_LIBOPUS_LIB"]
    fn a_tone_survives_encode_and_decode() {
        let path = std::env::var_os("PE_LIBOPUS_LIB").expect("path to the pinned libopus");
        let opus = Libopus::open(Path::new(&path)).unwrap();
        println!("libopus: {}", opus.version());
        let (mut enc, mut dec) = (opus.encoder(Tier::Normal).unwrap(), opus.decoder().unwrap());
        let mut packet = [0u8; MAX_OPUS];
        let mut out = [0f32; FRAME_SAMPLES];
        let mut energy = 0f32;
        let mut last = 0;
        for f in 0..100 {
            let pcm: [f32; FRAME_SAMPLES] = std::array::from_fn(|i| {
                0.3 * (std::f32::consts::TAU * 440.0 * (f * FRAME_SAMPLES + i) as f32 / 48_000.0).sin()
            });
            let n = enc.encode(&pcm, &mut packet).expect("encoded");
            assert!(n <= 200, "{n} bytes at 24 kbit/s");
            assert!(dec.decode(&packet[..n], &mut out));
            last = n;
            if f > 50 {
                energy += out.iter().map(|x| x * x).sum::<f32>();
            }
        }
        let rms = (energy / (49.0 * FRAME_SAMPLES as f32)).sqrt();
        assert!((rms - 0.3 / 2f32.sqrt()).abs() < 0.05, "rms {rms}");
        assert!(dec.conceal(&mut out));
        assert!(!dec.decode(&[0xff; 3], &mut out) || out.iter().all(|x| x.is_finite()));
        // A peer's 40 ms packet (the last one's frame twice, TOC code 1) is refused before decoding: the output holds
        // 20 ms, so libopus returns OPUS_BUFFER_TOO_SMALL and decode cost per packet stays one frame's.
        let toc = packet[0];
        assert_eq!(toc & 3, 0, "one frame per packet");
        let mut long = vec![toc | 1];
        long.extend_from_slice(&packet[1..last]);
        long.extend_from_slice(&packet[1..last]);
        assert!(!dec.decode(&long, &mut out), "a 40 ms packet is refused");
        assert!(dec.decode(&packet[..last], &mut out), "and the decoder still works");
    }

    fn tone(f: usize) -> [f32; FRAME_SAMPLES] {
        std::array::from_fn(|i| 0.3 * (std::f32::consts::TAU * 440.0 * (f * FRAME_SAMPLES + i) as f32 / 48_000.0).sin())
    }

    /// The low tier's floor (its requirements): at most 12 kbit/s on average and `MAX_LOW_OPUS` a frame, and one
    /// decoder plays on across tier changes, Normal to Low and back, with no failed frame and the tone's level
    /// kept in the last 20 frames of each stretch. Needs the pinned build at PE_LIBOPUS_LIB.
    #[test]
    #[ignore = "requires the pinned libopus build at PE_LIBOPUS_LIB"]
    fn the_low_tier_stays_under_its_bitrate_and_one_decoder_plays_across_tier_changes() {
        let path = std::env::var_os("PE_LIBOPUS_LIB").expect("path to the pinned libopus");
        let opus = Libopus::open(Path::new(&path)).unwrap();
        let (mut normal, mut low) = (opus.encoder(Tier::Normal).unwrap(), opus.encoder(Tier::Low).unwrap());
        let mut dec = opus.decoder().unwrap();
        let (mut np, mut lp) = ([0u8; MAX_OPUS], [0u8; MAX_OPUS]);
        let mut out = [0f32; FRAME_SAMPLES];
        let mut low_bytes = 0;
        for stretch in 0..4 {
            let mut energy = 0f32;
            for k in 0..50 {
                let f = stretch * 50 + k;
                // Both encoders run on every frame, as the voice thread runs them.
                let n = normal.encode(&tone(f), &mut np).expect("normal");
                let l = low.encode(&tone(f), &mut lp).expect("low");
                assert!(l <= MAX_LOW_OPUS);
                low_bytes += l;
                let packet = if stretch % 2 == 0 { &np[..n] } else { &lp[..l] };
                assert!(dec.decode(packet, &mut out), "frame {f} of stretch {stretch}");
                assert!(out.iter().all(|x| x.is_finite()));
                if k >= 30 {
                    energy += out.iter().map(|x| x * x).sum::<f32>();
                }
            }
            let rms = (energy / (20.0 * FRAME_SAMPLES as f32)).sqrt();
            println!("stretch {stretch} ({}): rms {rms:.3}", if stretch % 2 == 0 { "normal" } else { "low" });
            assert!((rms - 0.3 / 2f32.sqrt()).abs() < 0.07, "stretch {stretch}: rms {rms}");
        }
        let kbit = low_bytes as f32 * 8.0 / 4.0 / 1000.0;
        println!("low tier: {kbit:.1} kbit/s");
        assert!(kbit <= 13.0, "{kbit} kbit/s");
    }
}
