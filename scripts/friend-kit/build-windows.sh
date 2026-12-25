#!/usr/bin/env bash
# Builds the friend test's Windows side (the user's PC): pe-app.exe in release from a commit, with run-windows.ps1 and
# README-windows.md, into friend-kit\pe-friend-win-<sha12>\ beside the main clone, or $PE_KIT_DROP (friend-test S7).
#
# usage, from Git Bash in a worktree of the repo, under the team's heavy.sh (one cargo build):
#   bash "<team folder>/heavy.sh" bash scripts/friend-kit/build-windows.sh <full sha>
#
# It builds in the worktree it is run from, which must be at <sha> with nothing changed, untracked or ignored under
# crates/ and in the root Cargo.lock and Cargo.toml: pe-app's build id hashes all of them, ignored files included
# (@engine-architect, @design-reviewer's L1 on S7), and both machines' ids must agree. The first line
# pe-app prints ("pe-app ..., sources <id>") must be the same in both kits' logs.
# The same holds for the Steam Audio trial's audit files and this kit's own scripts, so the audit that runs and the
# launcher that ships are the commit's (@coordinator-opus; build-linux.sh's clean checkout does this).
# The Linux kit (build-linux.sh) is built from the same commit.
#
# For the Steam Audio trial (features.txt; docs/steam-audio-trial.md), give Valve's files, which are never in Git:
#   PE_KIT_EXTRA      files (Git Bash paths, space-separated) copied into the kit beside pe-app.exe: phonon.dll and
#                     its LICENSE.md and THIRDPARTY.md, and for voice opus.dll, LICENSE-libopus.txt and libopus-build.txt
#                     (scripts/voice/build-libopus.sh). pe-app finds both libraries beside itself.
#   PE_KIT_VOICE      on (the default) or off. off builds a kit without voice: libopus isn't needed, it is refused in
#                     PE_KIT_EXTRA (beside pe-app, it would turn voice and the mic on), and COMMIT says so. pe-app then
#                     logs "voice: off" and runs as before.
#
# No path in this PC's user profile goes into the binary: cargo's home (the registry's sources, named by panic
# locations) is remapped to /cargo, and the build fails if the binary still names the profile (as in build-linux.sh,
# @coordinator-opus). The worktree's own path stays, because pe-logic and pe-app keep their crate
# folders.
#
# The kit carries the build service's minimal toolchain (toolchain/, 62 files, about 440 MiB) and pe-sdk (pe-sdk/),
# from the toolchain rust-toolchain.toml pins and this commit (kit_toolchain.py), so scripted worlds open and join.
set -euo pipefail
case ${PE_KIT_VOICE:-on} in
  on) voice_on=1 ;;
  off)
    voice_on=0
    for f in ${PE_KIT_EXTRA:-}; do
      [ "$(basename "$f")" != opus.dll ] || { echo "build-windows: PE_KIT_VOICE=off, but PE_KIT_EXTRA has $f" >&2; exit 2; }
    done ;;
  *) echo "build-windows: PE_KIT_VOICE is on or off, not ${PE_KIT_VOICE}" >&2; exit 2 ;;
esac
sha=${1:?usage: build-windows.sh <full sha>}
main=$(git rev-parse --show-toplevel)
main=${main%%/.worktrees/*}
drop=${PE_KIT_DROP:-$(dirname "$main")/friend-kit}
[ "$(git rev-parse HEAD)" = "$sha" ] || { echo "build-windows: this worktree isn't at $sha (it's $(git rev-parse HEAD))" >&2; exit 2; }
left=$(git status --porcelain --ignored -- crates Cargo.lock Cargo.toml scripts/friend-kit scripts/audit_steam_audio_trial.py \
  scripts/audit_native.py scripts/native_allow.txt scripts/native_allow_steam_audio.txt)
[ -z "$left" ] || { echo "build-windows: changed, untracked or ignored files would change the build id, the audit or the kit:" >&2; echo "$left" >&2; exit 2; }
unset CARGO
# The kits' features: scripts/friend-kit/features.txt at this commit (as build-linux.sh), unless PE_KIT_FEATURES is set.
features=${PE_KIT_FEATURES-$({ sed -e 's/#.*//' scripts/friend-kit/features.txt 2>/dev/null || true; } | xargs)}
if [[ $features =~ (^|[[:space:],])(pe-app/)?steam-audio-trial($|[[:space:],]) ]]; then
  # A trial kit without the library would run silent with nothing said at build time, and Apache-2.0 4(a) wants the
  # licence and notices beside it (docs/steam-audio-trial.md; @design-reviewer's L1).
  # Voice (AV1) needs libopus beside it, as scripts/voice/build-libopus.sh builds it, with its BSD licence and the
  # build record (coordinator ruling C).
  voice=(opus.dll LICENSE-libopus.txt libopus-build.txt)
  [ "$voice_on" = 1 ] || voice=()
  for need in phonon.dll LICENSE.md THIRDPARTY.md "${voice[@]}"; do
    have=
    for f in ${PE_KIT_EXTRA:-}; do [ "$(basename "$f")" != "$need" ] || have=1; done
    [ -n "$have" ] || { echo "build-windows: the steam-audio-trial kit needs $need in PE_KIT_EXTRA" >&2; exit 2; }
  done
  python -B -I scripts/audit_steam_audio_trial.py
fi
feat=()
[ -z "$features" ] || feat=(--features "$features")
cargo_home=$(cygpath -w "${CARGO_HOME:-$USERPROFILE/.cargo}")
# RUSTFLAGS replaces every cargo config's build.rustflags and target.*.rustflags: none are set today [V,
# @design-reviewer's N1]. A flag added there later must be added here too, or the kit builds without it.
RUSTFLAGS="--remap-path-prefix=$cargo_home=/cargo" cargo build --release --locked -p pe-app "${feat[@]}"
# The program that reads players' shaders (render.md 6.3), which pe-app looks for beside itself. A build of its own, so
# that it has none of pe-app's features. The C library is within it: in its sandbox it can't open vcruntime140.dll.
programs=(release/pe-app.exe)
if [ -e crates/pe-shader/src/bin/pe-shader-read.rs ]; then
  RUSTFLAGS="--remap-path-prefix=$cargo_home=/cargo -C target-feature=+crt-static" \
    cargo build --release --locked -p pe-shader --bin pe-shader-read --target x86_64-pc-windows-msvc
  programs+=(x86_64-pc-windows-msvc/release/pe-shader-read.exe)
fi
target=$(cargo metadata --format-version 1 --no-deps | python -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")
short=${sha:0:12}${features:+-${features//[ ,\/]/-}}
out=$drop/pe-friend-win-$short
rm -rf "$out"
mkdir -p "$out"
for p in "${programs[@]}"; do cp "$target/$p" "$out/"; done
programs=("${programs[@]##*/}")
profile="$(cygpath -w "$USERPROFILE")\\"
# No -i: Git Bash's grep -i aborts on binary input (the team's scrub note); cygpath gives the profile's own case.
# The profile, and the bare user name for any other spelling (forward slashes, another case; @design-reviewer's L1).
for p in "${programs[@]}"; do
  named=$(grep -a -c -F -e "$profile" -e "$USERNAME" "$out/$p" || true)
  if [ "${named:-0}" != 0 ]; then
    echo "build-windows: $p still names $profile or $USERNAME (on $named lines)" >&2
    exit 2
  fi
done
if [ -e "$out/pe-shader-read.exe" ] && grep -a -q -F -e VCRUNTIME140 -e vcruntime140 "$out/pe-shader-read.exe"; then
  echo "build-windows: pe-shader-read.exe needs vcruntime140.dll, which it can't open in its sandbox" >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
cp "$here/run-windows.ps1" "$here/README-windows.md" "$out/"
# The build service's toolchain and pe-sdk, beside pe-app.exe, so the kit can open and join scripted worlds
# (kit_toolchain.py; pe-app's builds::toolchain and builds::sdk find them there).
python -B -I "$here/kit_toolchain.py" "$out"
extra=()
for f in ${PE_KIT_EXTRA:-}; do cp "$f" "$out/"; extra+=("$(basename "$f")"); done
echo "$sha${features:+ features: $features}" > "$out/COMMIT"
[ "$voice_on" = 1 ] || echo "voice: off (PE_KIT_VOICE=off): the kit ships no libopus" >> "$out/COMMIT"
echo "build-windows: $out"
(cd "$out" && sha256sum "${programs[@]}" "${extra[@]}")
