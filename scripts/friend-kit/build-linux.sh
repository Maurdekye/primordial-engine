#!/usr/bin/env bash
# Builds the friend kit (pe-app for Linux, with run.sh, collect-logs.sh and the README) from a commit, inside WSL's
# Ubuntu 24.04. Its glibc (2.39) is older than current Fedora's, so the binary runs there.
#
# usage, from Windows' Git Bash, under the team's heavy.sh (one cargo build):
#   MSYS_NO_PATHCONV=1 bash "<team folder>/heavy.sh" wsl.exe -d Ubuntu-24.04 -- \
#     bash /mnt/<drive>/<path to the repo>/scripts/friend-kit/build-linux.sh <full sha> [jobs]
#
# The sources are a git checkout on WSL's own disk (/var/tmp/pe-friend-kit/src, or $PE_KIT_BASE/src), fetched from
# the repo on S:, so a rebuild touches only the files that changed (an archive copy would reset every mtime, or keep
# stale ones). The cargo target is beside it (target/). The kit is written to out/ and copied to
# friend-kit/pe-friend-kit-<sha12>.tar.gz beside the main clone (or $PE_KIT_DROP).
#
# No path in the build machine's home goes into the binary, which the friend runs and whose messages and logs they
# see (the friend's first run showed /home/<builder>/...; @coordinator-opus): the build folder is
# outside home, because pe-logic and pe-app keep their crate folders (env!("CARGO_MANIFEST_DIR")), and cargo's home
# (the registry's sources, named by panic locations) is remapped to /cargo. The build fails if the binary still names
# $HOME.
#
# The kit carries the build service's minimal toolchain (toolchain/, about 400 MiB) and pe-sdk (pe-sdk/), from the
# toolchain rust-toolchain.toml pins and this commit (kit_toolchain.py), so scripted worlds open and join.
#
# Optional, for a trial build (@audio-eval's Steam Audio trial):
#   PE_KIT_FEATURES   cargo features for pe-app, e.g. steam-audio-trial; the kit's name gets them as a suffix
#   PE_KIT_EXTRA      files (WSL paths, space-separated) copied into the kit beside pe-app, e.g. libphonon.so
#                     and its LICENSE.md and THIRDPARTY.md. They are never in Git.
#   PE_KIT_VOICE      on (the default) or off. off builds a kit without voice: libopus isn't needed, it is refused in
#                     PE_KIT_EXTRA (beside pe-app, it would turn voice and the mic on), and COMMIT says so. pe-app then
#                     logs "voice: off" and runs as before.
set -euo pipefail
case ${PE_KIT_VOICE:-on} in
  on) voice_on=1 ;;
  off)
    voice_on=0
    for f in ${PE_KIT_EXTRA:-}; do
      [ "$(basename "$f")" != libopus.so.0 ] || { echo "build-linux: PE_KIT_VOICE=off, but PE_KIT_EXTRA has $f" >&2; exit 2; }
    done ;;
  *) echo "build-linux: PE_KIT_VOICE is on or off, not ${PE_KIT_VOICE}" >&2; exit 2 ;;
esac
sha=${1:?usage: build-linux.sh <full sha> [jobs]}
jobs=${2:-3}
# Defaults: the main clone this script belongs to (a worktree's path is cut at /.worktrees/), and friend-kit/
# beside it.
main=$(cd "$(dirname "$0")/../.." && pwd)
main=${main%%/.worktrees/*}
repo=${PE_KIT_REPO:-$main}
drop=${PE_KIT_DROP:-$(dirname "$main")/friend-kit}
base=${PE_KIT_BASE:-/var/tmp/pe-friend-kit}
case "$base/" in "$HOME"/*) echo "build-linux: PE_KIT_BASE must be outside $HOME (the binary keeps its path)" >&2; exit 2 ;; esac
# run.sh, collect-logs.sh and the README: the built commit's, or (a commit from before the kit, e.g. a trial branch)
# the ones beside this script.
here=$(cd "$(dirname "$0")" && pwd)
export PATH=$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin

mkdir -p "$base"
[ -d "$base/src/.git" ] || git init -q "$base/src"
# The repo on S: is owned by another user as WSL sees it; this fetch only reads it.
git -C "$base/src" -c safe.directory='*' fetch -q "$repo" "$sha"
git -C "$base/src" -c advice.detachedHead=false checkout -q --force FETCH_HEAD
# pe-app's build id hashes every file under crates/, untracked ones too, so a stray file would make the friend's
# build refuse to join (@engine-architect's L1 on S6). The target is outside src.
git -C "$base/src" clean -ffdxq
[ "$(git -C "$base/src" rev-parse HEAD)" = "$sha" ] || { echo "build-linux: checked out the wrong commit" >&2; exit 2; }

cd "$base/src"
uname -srm
rustc --version
ldd --version | sed -n 1p
# The kits' features: scripts/friend-kit/features.txt at this commit (comments and blank lines skipped), unless
# PE_KIT_FEATURES is set. `|| true`: under pipefail, a file of comments only (or none, before the kit) is no features,
# not an exit (an all-comment file killed both builders silently at d4f1313f).
features=${PE_KIT_FEATURES-$({ sed -e 's/#.*//' scripts/friend-kit/features.txt 2>/dev/null || true; } | xargs)}
if [[ $features =~ (^|[[:space:],])(pe-app/)?steam-audio-trial($|[[:space:],]) ]]; then
  # A trial kit without the library would run silent with nothing said at build time, and Apache-2.0 4(a) wants the
  # licence and notices beside it (docs/steam-audio-trial.md; @design-reviewer's L1).
  # Voice (AV1) needs libopus beside it, as scripts/voice/build-libopus.sh builds it, with its BSD licence and the
  # build record (coordinator ruling C).
  voice=(libopus.so.0 LICENSE-libopus.txt libopus-build.txt)
  [ "$voice_on" = 1 ] || voice=()
  for need in libphonon.so LICENSE.md THIRDPARTY.md "${voice[@]}"; do
    have=
    for f in ${PE_KIT_EXTRA:-}; do [ "$(basename "$f")" != "$need" ] || have=1; done
    [ -n "$have" ] || { echo "build-linux: the steam-audio-trial kit needs $need in PE_KIT_EXTRA" >&2; exit 2; }
  done
  python3 -B -I scripts/audit_steam_audio_trial.py
fi
feat=()
[ -z "$features" ] || feat=(--features "$features")
# RUSTFLAGS replaces every cargo config's build.rustflags and target.*.rustflags: none are set today [V,
# @design-reviewer's N1]. A flag added there later (a target-cpu, a --cfg) must be added here too, or the kit builds
# without it.
CARGO_TARGET_DIR=$base/target RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
  nice -n 19 cargo build --release --locked -p pe-app -j "$jobs" "${feat[@]}"
# The program that reads players' shaders (render.md 6.3), which pe-app looks for beside itself. A build of its own, so
# that it has none of pe-app's features. It has to be static: in its sandbox it can open no file, a library neither. So it
# holds its C library, which is musl (MIT, scripts/release/notices-extra.md): glibc within it would bring the LGPL's terms.
programs=("$base/target/release/pe-app")
if [ -e crates/pe-shader/src/bin/pe-shader-read.rs ]; then
  rustup target add x86_64-unknown-linux-musl  # Rust's own build of musl comes with it
  reader=$base/target/x86_64-unknown-linux-musl/release/pe-shader-read
  CARGO_TARGET_DIR=$base/target \
    RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo -C target-feature=+crt-static" \
    nice -n 19 cargo build --release --locked -p pe-shader --bin pe-shader-read --target x86_64-unknown-linux-musl -j "$jobs"
  # `ldd` names the libraries of a program that has any, and says so of one that has none.
  libraries=$(LC_ALL=C ldd "$reader" 2>&1 || true)
  case $libraries in
    *"statically linked"* | *"not a dynamic executable"*) ;;
    *) echo "build-linux: pe-shader-read needs libraries, which it can't open in its sandbox: $libraries" >&2; exit 2 ;;
  esac
  programs+=("$reader")
fi
# The home folder, and the bare user name for any other spelling (@design-reviewer's L1): a false positive only fails
# the build.
for p in "${programs[@]}"; do
  named=$(grep -a -c -F -e "$HOME/" -e "$USER" "$p" || true)
  if [ "${named:-0}" != 0 ]; then
    echo "build-linux: $(basename "$p") still names $HOME/ or $USER (on $named lines)" >&2
    exit 2
  fi
done

short=${sha:0:12}${features:+-${features//[ ,\/]/-}}
out=$base/out/pe-friend-kit-$short
rm -rf "$out"
mkdir -p "$out"
cp "${programs[@]}" "$out/"
kit=scripts/friend-kit
[ -e "$kit/run.sh" ] || { kit=$here; echo "build-linux: $sha has no scripts/friend-kit; using $kit's"; }
cp "$kit/run.sh" "$kit/collect-logs.sh" "$kit/README.md" "$out/"
# The build service's toolchain and pe-sdk, beside pe-app, so the kit can open and join scripted worlds
# (kit_toolchain.py, run in the checkout at $sha; pe-app's builds::toolchain and builds::sdk find them there).
[ -e "$kit/kit_toolchain.py" ] || { echo "build-linux: $kit has no kit_toolchain.py" >&2; exit 2; }
python3 -B -I "$kit/kit_toolchain.py" "$out"
for p in "${programs[@]}"; do chmod +x "$out/$(basename "$p")"; done
chmod +x "$out/run.sh" "$out/collect-logs.sh"
extra=()
for f in ${PE_KIT_EXTRA:-}; do cp "$f" "$out/"; extra+=("$(basename "$f")"); done
echo "$sha${features:+ features: $features}" > "$out/COMMIT"
[ "$voice_on" = 1 ] || echo "voice: off (PE_KIT_VOICE=off): the kit ships no libopus" >> "$out/COMMIT"
(cd "$base/out" && tar czf "pe-friend-kit-$short.tar.gz" "pe-friend-kit-$short")
mkdir -p "$drop"
cp "$base/out/pe-friend-kit-$short.tar.gz" "$drop/"
echo "build-linux: kit $drop/pe-friend-kit-$short.tar.gz"
(cd "$out" && sha256sum "${programs[@]##*/}" "${extra[@]}")
sha256sum "$drop/pe-friend-kit-$short.tar.gz"
