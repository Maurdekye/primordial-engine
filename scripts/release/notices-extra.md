## Inter typeface (embedded in pe-app, crates/pe-render/fonts)

Licence: OFL-1.1

```
{{file:crates/pe-render/fonts/Inter-LICENSE.txt}}
```

## Cantarell typeface (in the Linux kit's pe-app, embedded by the sctk-adwaita crate for window titles)

Copyright (c) 2009-2011, Understanding Limited (dave@understandinglimited.com), Copyright (c) 2010-2011, Jakub
Steiner (address in the font's metadata). Licence: OFL-1.1, the same SIL Open Font License 1.1 text as the Inter typeface's above. The font carries
its copyright lines, with both designers' addresses, and its licence in its own metadata; sctk-adwaita's crate is
listed with the others.

## musl 1.2.5 (the C library within the Linux kit's pe-shader-read, as Rust's x86_64-unknown-linux-musl target brings it)

Licence: MIT. The unwinder linked with it is LLVM's libunwind, Apache-2.0 WITH LLVM-exception, from the same target.

```
{{file:scripts/release/musl-1.2.5-COPYRIGHT.txt}}
```

{{if:steam-audio}}
## Valve Steam Audio (phonon.dll / libphonon.so, unmodified, loaded at run time)

Licence: Apache-2.0. Valve's own LICENSE.md and THIRDPARTY.md are next to the library in each archive.

{{end}}
{{if:libopus}}
## libopus (opus.dll / libopus.so.0, unmodified, loaded at run time)

Licence: BSD-3-Clause. Xiph's COPYING is next to the library in each archive as LICENSE-libopus.txt, with
libopus-build.txt, the record of how it was built from Xiph's release tarball.

{{end}}
## The Rust toolchain (toolchain/, unmodified: cargo, rustc, LLVM, rust-lld and the wasm32 standard library)

pe-app's build service compiles a world's scripts with it (scripts/friend-kit/kit_toolchain.py). Licence: Rust and
Cargo are MIT OR Apache-2.0; LLVM and rust-lld are Apache-2.0 WITH LLVM-exception. Their own licence and copyright
texts are in toolchain/ as LICENSE-rust-COPYRIGHT.html, LICENSE-rust-COPYRIGHT-library.html and LICENSE-cargo-*,
and toolchain/TOOLCHAIN.txt names the release and every file's SHA-256.

## Standard licence texts

### Apache-2.0

```
{{file:LICENSE-APACHE}}
```

### MIT (copyright line: the crate's authors as listed above)

```
Copyright (c) <the crate's authors>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
