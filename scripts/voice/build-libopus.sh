#!/usr/bin/env bash
# Builds libopus, unmodified, from Xiph's release tarball, for pe-app to load at run time (AV1 voice; coordinator
# ruling C1 = option C: the decoder parses untrusted peer bytes, and libopus is the reference, fuzzed by
# OSS-Fuzz; the user's ruling lets an unmodified native library stay as it is behind FFI).
#
# Usage:  scripts/voice/build-libopus.sh <opus-1.5.2.tar.gz> <out-dir> [jobs]
#   Windows (Git Bash): needs Visual Studio 2022 (MSVC, and its bundled CMake and Ninja); PE_VS_ROOT names its install
#   folder (default: the Build Tools folder).
#   Linux: needs a C compiler and make (Ubuntu: build-essential); it runs the release's configure.
# Run it under the team's heavy.sh, which holds a build slot; [jobs] defaults to heavy.jobs' value or 2.
#
# Writes <out-dir>/opus.dll (Windows) or <out-dir>/libopus.so.0 (Linux), the licence (COPYING) as LICENSE-libopus.txt,
# and libopus-build.txt: the tarball's SHA-256, the toolchain, the options and the library's SHA-256, which pe-app
# pins (steam_audio/opus.rs). The tarball must be the release whose SHA-256 is below; nothing in it is changed.
set -euo pipefail

VERSION=1.5.2
TARBALL_SHA256=65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1 # downloads.xiph.org SHA256SUMS.txt
OPTIONS=(
  -DCMAKE_BUILD_TYPE=Release
  -DOPUS_BUILD_SHARED_LIBRARY=ON
  -DOPUS_BUILD_PROGRAMS=OFF
  -DOPUS_BUILD_TESTING=OFF
  -DOPUS_CUSTOM_MODES=OFF
  -DOPUS_DRED=OFF
  -DOPUS_OSCE=OFF
  -DOPUS_FIXED_POINT=OFF
  -DOPUS_HARDENING=ON
  -DOPUS_INSTALL_PKG_CONFIG_MODULE=OFF
  -DOPUS_INSTALL_CMAKE_CONFIG_MODULE=OFF
)

[ $# -ge 2 ] || { echo "usage: $0 <opus-$VERSION.tar.gz> <out-dir> [jobs]" >&2; exit 2; }
tarball=$1
out=$2
jobs=${3:-$(cat "${PE_HEAVY_JOBS_FILE:-/dev/null}" 2>/dev/null || echo 2)}
[ -n "$jobs" ] || jobs=2

got=$(sha256sum "$tarball" | cut -d' ' -f1)
[ "$got" = "$TARBALL_SHA256" ] || { echo "build-libopus: $tarball is not opus-$VERSION (SHA-256 $got)" >&2; exit 1; }

mkdir -p "$out"
# The work folder sits beside the output, not in the system temp folder (no working files on C:).
work=$(mktemp -d "$out/.libopus-build.XXXXXX")
trap 'rm -rf "$work"' EXIT
# The tarball's own file times are kept (no -m): the work folder is new each run, so there is no stale product to
# outrun, and the release's generated files (configure, Makefile.in) must stay newer than their sources, or make
# tries to run automake again.
tar --force-local -x -z -f "$tarball" -C "$work"
src="$work/opus-$VERSION"
build="$work/build"

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    # The Visual Studio install folder: PE_VS_ROOT (the release workflow passes vswhere's installationPath, since
    # hosted images keep VS elsewhere), or the BuildTools folder this machine has.
    vs=$(cygpath -u "${PE_VS_ROOT:-C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools}")
    vcvars="$vs/VC/Auxiliary/Build/vcvars64.bat"
    cmake="$vs/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe"
    ninja="$vs/Common7/IDE/CommonExtensions/Microsoft/CMake/Ninja/ninja.exe"
    for f in "$vcvars" "$cmake" "$ninja"; do [ -f "$f" ] || { echo "build-libopus: missing $f" >&2; exit 2; }; done
    # A static C runtime, so the DLL needs no Visual C++ redistributable on the player's machine.
    # The Windows cmake.exe takes Ninja's path in Windows form (a Git Bash /c/... path leaves it no make program).
    win_opts=(-DOPUS_STATIC_RUNTIME=ON -DCMAKE_MAKE_PROGRAM="$(cygpath -w "$ninja")")
    cmd_file="$work/build.cmd"
    {
      echo "@echo off"
      echo "call \"$(cygpath -w "$vcvars")\" >nul || exit /b 1"
      printf '"%s" -S "%s" -B "%s" -G Ninja' "$(cygpath -w "$cmake")" "$(cygpath -w "$src")" "$(cygpath -w "$build")"
      for o in "${OPTIONS[@]}" "${win_opts[@]}"; do printf ' "%s"' "$o"; done
      echo " || exit /b 1"
      echo "\"$(cygpath -w "$cmake")\" --build \"$(cygpath -w "$build")\" -j $jobs || exit /b 1"
      echo "cl 2>&1 | findstr /i version > \"$(cygpath -w "$work/compiler.txt")\""
      echo "dumpbin /nologo /dependents \"$(cygpath -w "$build/opus.dll")\" > \"$(cygpath -w "$work/deps.txt")\" || exit /b 1"
    } > "$cmd_file"
    cmd //c "$(cygpath -w "$cmd_file")"
    lib="$build/opus.dll"
    name=opus.dll
    toolchain="MSVC: $(tr -d '\r' < "$work/compiler.txt"); $("$cmake" --version | sed -n 1p)"
    # What else loading it makes Windows load: with the static runtime, KERNEL32 alone, so the pin covers the rest.
    imports=$(tr -d '\r' < "$work/deps.txt" | grep -ioE '^ +[a-z0-9_.-]+\.dll$' | tr -d ' ' | sort -fu | tr '\n' ' ')
    allowed="KERNEL32.dll"
    ;;
  Linux)
    # The release's own autotools build, which needs only make and a C compiler, with the same choices as the CMake
    # options above (DRED, OSCE, deep PLC and custom modes are off by default there; hardening is on).
    linux_opts=(--disable-static --enable-shared --disable-doc --disable-extra-programs --enable-hardening)
    (cd "$src" && ./configure "${linux_opts[@]}" >"$work/configure.log" && make -j "$jobs" >"$work/make.log")
    lib=$(readlink -f "$src/.libs/libopus.so.0")
    name=libopus.so.0
    win_opts=("${linux_opts[@]}")
    toolchain="$(cc --version | sed -n 1p); $(make --version | sed -n 1p); $(ldd --version | sed -n 1p)"
    imports=$(objdump -p "$lib" | awk '$1 == "NEEDED" { print $2 }' | sort -u | tr '\n' ' ')
    allowed="libc.so.6 libm.so.6"
    ;;
  *) echo "build-libopus: Windows (Git Bash) or Linux only" >&2; exit 2 ;;
esac

[ -n "$imports" ] || { echo "build-libopus: could not read $name's imports" >&2; exit 1; }
for i in $imports; do
  case " $allowed " in
    *" $i "*) ;;
    *) echo "build-libopus: $name imports $i (only $allowed are expected)" >&2; exit 1 ;;
  esac
done
cp "$lib" "$out/$name"
cp "$src/COPYING" "$out/LICENSE-libopus.txt"
lib_sha=$(sha256sum "$out/$name" | cut -d' ' -f1)
{
  echo "libopus $VERSION, unmodified, built by scripts/voice/build-libopus.sh"
  echo "source: https://downloads.xiph.org/releases/opus/opus-$VERSION.tar.gz sha256 $TARBALL_SHA256"
  echo "built: $(date -u +%Y-%m-%dT%H:%M:%SZ) on $(uname -srm)"
  echo "toolchain: $toolchain"
  if [ "$name" = opus.dll ]; then echo "options: ${OPTIONS[*]} ${win_opts[*]}"; else echo "options: configure ${win_opts[*]}"; fi
  echo "imports: $imports"
  echo "$name sha256 $lib_sha"
} > "$out/libopus-build.txt"
cat "$out/libopus-build.txt"
