//! libopus itself (ruling C), loaded at run time from the DLL scripts/voice/build-libopus.sh builds:
//! the harness's sanity check on the RFC 8251 vectors, and per-frame timing.

use std::ffi::{c_char, c_int, c_void};
use std::path::Path;

use libloading::{Library, Symbol};

type Create = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut i16, c_int, c_int) -> c_int;
type Ctl = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type Destroy = unsafe extern "C" fn(*mut c_void);
type Version = unsafe extern "C" fn() -> *const c_char;

const OPUS_GET_FINAL_RANGE: c_int = 4031;

pub struct Opus {
    lib: Library,
}

impl Opus {
    pub fn open(path: &Path) -> Self {
        // SAFETY: the DLL is libopus, built from Xiph's release by our script; its exports have these C signatures.
        let lib = unsafe { Library::new(path) }.expect("load libopus");
        let v: Symbol<Version> = unsafe { lib.get(b"opus_get_version_string\0") }.unwrap();
        let s = unsafe { std::ffi::CStr::from_ptr(v()) };
        println!("libopus: {}", s.to_string_lossy());
        Self { lib }
    }

    /// As main's `decode_stream`, through libopus: (PCM, final ranges matched, mismatched).
    pub fn decode_stream(&self, packets: &[(Vec<u8>, u32)], channels: usize) -> Result<(Vec<i16>, usize, usize), String> {
        unsafe {
            let create: Symbol<Create> = self.lib.get(b"opus_decoder_create\0").unwrap();
            let decode: Symbol<Decode> = self.lib.get(b"opus_decode\0").unwrap();
            let ctl: Symbol<Ctl> = self.lib.get(b"opus_decoder_ctl\0").unwrap();
            let destroy: Symbol<Destroy> = self.lib.get(b"opus_decoder_destroy\0").unwrap();
            let mut err = 0;
            let dec = create(48_000, channels as c_int, &mut err);
            if dec.is_null() || err != 0 {
                return Err(format!("create: {err}"));
            }
            let mut pcm = Vec::new();
            let mut buf = vec![0i16; super::MAX_FRAME * channels];
            let (mut ok, mut bad) = (0, 0);
            for (n, (payload, range)) in packets.iter().enumerate() {
                let (ptr, len) =
                    if payload.is_empty() { (std::ptr::null(), 0) } else { (payload.as_ptr(), payload.len() as i32) };
                let samples = decode(dec, ptr, len, buf.as_mut_ptr(), super::MAX_FRAME as c_int, 0);
                if samples < 0 {
                    destroy(dec);
                    return Err(format!("packet {n}: error {samples}"));
                }
                pcm.extend_from_slice(&buf[..samples as usize * channels]);
                if !payload.is_empty() {
                    let mut got: u32 = 0;
                    ctl(dec, OPUS_GET_FINAL_RANGE, &mut got as *mut u32);
                    if got == *range { ok += 1 } else { bad += 1 }
                }
            }
            destroy(dec);
            Ok((pcm, ok, bad))
        }
    }
}
