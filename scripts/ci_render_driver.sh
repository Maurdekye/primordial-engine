#!/usr/bin/env bash
# The software renderer the renderer tests draw on, on a hosted runner. On Linux it installs Mesa's software Vulkan
# driver (lavapipe) from Ubuntu's own archive: without it every test that draws skips itself and passes. Windows has
# WARP. Then it tells the later steps what the renderer is supposed to have (PE_RENDER_EXPECT, which
# pe_render::testing reads), so that a test that skips itself for want of it fails instead.
# The archive gets three tries of up to four minutes each, the last two without Azure's mirror, which can stall for
# minutes. If none gives the driver, the step warns and still says what the renderer should have had: a test that
# draws then fails and names the missing renderer, and the tests that draw nothing run (2026-12-24: v0.3.0's full run
# lost a whole job to one download). With --outage-skips (tier 2) it exits 1 and says nothing of a renderer, so those
# tests skip themselves: an outage of the archive must not turn main red. A driver that was downloaded and can't be
# installed is exit 1 either way.
set -u
summary=${GITHUB_STEP_SUMMARY:-/dev/null}
expect() { echo "PE_RENDER_EXPECT=$1" | tee -a "${GITHUB_ENV:-/dev/null}"; }
case $(uname -s) in
  Linux) ;;
  MINGW*|MSYS*) expect "adapter timestamps"; exit 0 ;;
  *) echo "ci_render_driver: no software renderer is known for $(uname -s)"; exit 1 ;;
esac
packages=(mesa-vulkan-drivers libvulkan1)
has="adapter timestamps multiview"
mirrors=${PE_APT_MIRRORS:-/etc/apt/apt-mirrors.txt}
# The downloads are what an outage breaks and a time limit may cut off; the install itself reads what they left.
got=0
for try in 1 2 3; do
  if sudo timeout 120 apt-get update -q &&
     sudo timeout 120 apt-get install -y -q --no-install-recommends --download-only "${packages[@]}"; then got=1; break; fi
  echo "ci_render_driver: try $try failed"
  # Only where another mirror is listed: apt would have none left otherwise.
  if grep -qv -e azure -e '^#' -e '^ *$' "$mirrors" 2> /dev/null; then sudo sed -i '/azure/d' "$mirrors"; fi
  [ $try = 3 ] || sleep $((try * 20))
done
if [ $got = 0 ]; then
  then=fails; [ "${1:-}" != --outage-skips ] || then="skips itself"
  echo "::warning::ci_render_driver: Ubuntu's archive didn't give ${packages[*]} in three tries: every test that draws $then"
  printf 'Software renderer: MISSING (the download failed), so every test that draws %s\n\n' "$then" >> "$summary"
  [ "${1:-}" != --outage-skips ] || exit 1
  expect "$has"
  exit 0
fi
sudo apt-get install -y -q --no-install-recommends --no-download "${packages[@]}" || exit 1
version=$(dpkg-query -W -f '${Version}' mesa-vulkan-drivers) || exit 1
echo "ci_render_driver: lavapipe from mesa-vulkan-drivers $version"
printf 'Software renderer: lavapipe, mesa-vulkan-drivers %s\n\n' "$version" >> "$summary"
expect "$has"
