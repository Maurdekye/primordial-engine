# Strangers' pictures and sounds: what decodes them

Anyone in a world can bring in a file, and it opens for everyone without a click (docs/spec/app.md 4.7). So whatever decodes
one reads bytes an unknown person chose.

**The rule** (the coordinator, 2026-12-22, on the design reviewer's reading): a decoder with C or `unsafe` code that reads a
file's format runs in the video decoder's sandbox, a process of its own. Pictures and sounds are decoded in the game's
process, because no `unsafe` code of theirs reads a format. The small `unsafe` arithmetic, checksum and container libraries
under them are accepted, and listed below with their versions.

- **JPEG** is decoded by `zune-jpeg` directly, without its `x86` and `neon` features: then it compiles with `unsafe`
  forbidden. `image`'s own `jpeg` feature turns them on, so it stays off.
- **Sounds:** `symphonia` without `opt-simd`, which would bring in `rustfft`.
- **Colour profiles aren't applied.** `image` always brings `moxcms` for them, which has `unsafe` code no one here has read.
  A picture's colours are taken as sRGB whatever its file says.
- **Threads:** pictures on `pe-faces`, sounds on `pe-world-sound`, a file's first look on the thread that brings it in.
  Never the frame's or the simulation's.
- **Limits, for each file:** 16 MiB of it, 64 megapixels and four bytes for each, counted before anything is allocated,
  20 s to decode a picture, 5 s to open a sound or decode for one read of it. A panic is caught. A stack overflow and
  running out of memory can't be, so `crates/pe-app/tests/untrusted_media.rs` decodes a sweep of broken files of each
  format on a small stack, with its memory counted.

## The crates

That test fails when a crate or a version here changes. Then read what changed, and write it down, before using it.
"`unsafe`" counts blocks, functions and impls in the crate's source, on every platform; most aren't built on any one.

### They read a file's format: no `unsafe` built

`image` 0.25.10 (6 in its pixel buffers' casts, none in its reading), `png` 0.18.1, `gif` 0.14.2, `image-webp` 0.2.4,
`zune-jpeg` 0.5.15 (79, none built without its fast paths), `zune-core` 0.5.5, `fdeflate` 0.3.7, `miniz_oxide` 0.8.9,
`miniz_oxide` 0.9.1, `weezl` 0.1.12, `color_quant` 1.1.0, `byteorder-lite` 0.1.0, `symphonia` 0.6.1, `symphonia-core` 0.6.1,
`symphonia-common` 0.6.1, `symphonia-metadata` 0.6.1, `symphonia-bundle-flac` 0.6.1, `symphonia-bundle-mp3` 0.6.1,
`symphonia-codec-aac` 0.6.1, `symphonia-codec-pcm` 0.6.1, `symphonia-codec-vorbis` 0.6.1, `symphonia-format-isomp4` 0.6.1,
`symphonia-format-ogg` 0.6.1, `symphonia-format-riff` 0.6.1, `extended` 0.1.0, `regex-lite` 0.1.9.

`symphonia-codec-aac` and `symphonia-format-isomp4` are built only with `pe-app`'s `aac` feature, which the kits turn on.

### They work for those, with `unsafe`: accepted

| Crate | `unsafe` | What for |
|---|---|---|
| `flate2` 1.1.11 | 36 | A front for `miniz_oxide`; most of it is for the C libraries we don't use |
| `crc32fast` 1.5.5 | 22 | PNG's checksums |
| `simd-adler32` 0.3.10 | 36 | PNG's checksums |
| `bytemuck` 1.25.2, `bytemuck_derive` 1.12.1 | 324 | Bytes as numbers and back |
| `smallvec` 1.16.5 | 79 | Short lists |
| `num-traits` 0.2.19, `num-complex` 0.4.6, `libm` 0.2.16 | 59 | Arithmetic |
| `log` 0.4.35, `lazy_static` 1.5.1, `bitflags` 2.13.2 | 10 | Logging, constants, flags |

### In the lock file, but not given a stranger's bytes

- `moxcms` 0.8.2 and `pxfm` 0.2.2: built, never called.
- `zlib-rs` 0.6.8, `serde` 1.0.229, `serde_core` 1.0.229: `flate2`'s, `bytemuck`'s and `num-complex`'s options, not on for these.
- `autocfg` 1.5.1, `cfg-if` 1.0.5, `quick-error` 2.0.1, `adler2` 2.0.1: build steps, small macros, a checksum without `unsafe`.
- `proc-macro2` 1.0.107, `quote` 1.0.47, `syn` 3.0.9, `unicode-ident` 1.0.27, `serde_derive` 1.0.229: compile time only.
