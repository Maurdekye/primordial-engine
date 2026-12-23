#!/usr/bin/env bash
# The software renderer the renderer tests draw on, on a hosted runner. On Linux it installs Mesa's software Vulkan
# driver (lavapipe) from Ubuntu's own archive: without it every test that draws skips itself and passes. Windows has
# WARP. Then it tells the later steps what the renderer is supposed to have (PE_RENDER_EXPECT, which
# pe_render::testing reads), so that a test that skips itself for want of it fails instead.
# The archive gets three tries of up to four minutes each. Exit 0 when the renderer is there, 1 when it isn't.
set -u
summary=${GITHUB_STEP_SUMMARY:-/dev/null}
expect() { echo "PE_RENDER_EXPECT=$1" | tee -a "${GITHUB_ENV:-/dev/null}"; }
case $(uname -s) in
  Linux) ;;
  MINGW*|MSYS*) expect "adapter timestamps"; exit 0 ;;
  *) echo "ci_render_driver: no software renderer is known for $(uname -s)"; exit 1 ;;
esac
packages=(mesa-vulkan-drivers libvulkan1)
# The downloads are what an outage breaks and a time limit may cut off; the install itself reads what they left.
got=0
for try in 1 2 3; do
  if sudo timeout 120 apt-get update -q &&
     sudo timeout 120 apt-get install -y -q --no-install-recommends --download-only "${packages[@]}"; then got=1; break; fi
  echo "ci_render_driver: try $try failed"
  [ $try = 3 ] || sleep $((try * 20))
done
[ $got = 1 ] || { echo "::warning::ci_render_driver: Ubuntu's archive didn't give ${packages[*]} in three tries"; exit 1; }
sudo apt-get install -y -q --no-install-recommends --no-download "${packages[@]}" || exit 1
version=$(dpkg-query -W -f '${Version}' mesa-vulkan-drivers) || exit 1
echo "ci_render_driver: lavapipe from mesa-vulkan-drivers $version"
printf 'Software renderer: lavapipe, mesa-vulkan-drivers %s\n\n' "$version" >> "$summary"
expect "adapter timestamps multiview"
