//! The first fallback, unsafe-libopus 0.2.0 (libopus 1.3.1 by c2rust), decoding the same vectors.

use unsafe_libopus::{OpusDecoder, opus_decode, opus_decoder_create, opus_decoder_ctl, opus_decoder_destroy};

/// As `decode_stream`, through unsafe-libopus: (PCM, final ranges matched, mismatched).
pub fn decode_stream(packets: &[(Vec<u8>, u32)], channels: usize) -> Result<(Vec<i16>, usize, usize), String> {
    let mut err = 0;
    // SAFETY: valid rate and channel count; the decoder is destroyed below.
    let dec: *mut OpusDecoder = unsafe { opus_decoder_create(48_000, channels as i32, &mut err) };
    if dec.is_null() || err != 0 {
        return Err(format!("create: {err}"));
    }
    let mut pcm = Vec::new();
    let mut buf = vec![0i16; super::MAX_FRAME * channels];
    let (mut ok, mut bad) = (0, 0);
    for (n, (payload, range)) in packets.iter().enumerate() {
        let (ptr, len) = if payload.is_empty() { (std::ptr::null(), 0) } else { (payload.as_ptr(), payload.len() as i32) };
        // SAFETY: `buf` holds MAX_FRAME samples per channel; `ptr` is null or `len` valid bytes.
        let samples = unsafe { opus_decode(dec, ptr, len, buf.as_mut_ptr(), super::MAX_FRAME as i32, 0) };
        if samples < 0 {
            unsafe { opus_decoder_destroy(dec) };
            return Err(format!("packet {n}: error {samples}"));
        }
        pcm.extend_from_slice(&buf[..samples as usize * channels]);
        if !payload.is_empty() {
            let mut got: u32 = 0;
            // SAFETY: OPUS_GET_FINAL_RANGE (4031) writes one u32.
            unsafe { opus_decoder_ctl!(dec, 4031, &mut got) };
            if got == *range {
                ok += 1;
            } else {
                bad += 1;
            }
        }
    }
    // SAFETY: created above, destroyed once.
    unsafe { opus_decoder_destroy(dec) };
    Ok((pcm, ok, bad))
}
