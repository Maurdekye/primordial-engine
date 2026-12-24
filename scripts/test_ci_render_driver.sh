#!/usr/bin/env bash
# Tests scripts/ci_render_driver.sh with stand-ins for uname, sudo, apt-get, dpkg-query and sleep: nothing is installed.
# Usage: bash scripts/test_ci_render_driver.sh [script]. Exit 0 when every case is right.
set -u
script=${1:-$(cd "$(dirname "$0")" && pwd)/ci_render_driver.sh}
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir "$t/bin"
stand_in() { printf '#!/usr/bin/env bash\n%s\n' "$2" > "$t/bin/$1"; chmod +x "$t/bin/$1"; }
stand_in uname 'echo Linux'
stand_in sleep 'exit 0'
stand_in dpkg-query 'printf 26.2.4'
stand_in sudo '[ "$1" = timeout ] && shift 2; exec "$@"'
# An apt-get whose downloads fail $FAIL times, then work; "azure" makes every download from Azure's mirror fail.
stand_in apt-get 'case "$*" in
  *--download-only*) echo x >> "$T/tries"; n=$(wc -l < "$T/tries")
    if [ "$FAIL" = azure ]; then ! grep -q azure "$PE_APT_MIRRORS"; else [ "$n" -gt "$FAIL" ]; fi ;;
  *--no-download*) echo installed >> "$T/installed"; [ -z "${BROKEN:-}" ] ;;
esac'
failed=0
# check <name> <failing downloads> <mirrors> <exit> <tries> <installed: 0|1> <warned: 0|1> [mirrors left]
check() {
  rm -f "$t/tries" "$t/installed" "$t/env" "$t/summary"; printf "$3" > "$t/mirrors"
  PATH="$t/bin:$PATH" T=$t FAIL=$2 PE_APT_MIRRORS=$t/mirrors GITHUB_ENV=$t/env GITHUB_STEP_SUMMARY=$t/summary bash "$script" ${OPTION:-} > "$t/out" 2>&1
  local rc=$? tries installed=0 warned=0 want="PE_RENDER_EXPECT=adapter timestamps multiview" ok=1
  tries=$(wc -l < "$t/tries"); [ -f "$t/installed" ] && installed=1; grep -q '^::warning::' "$t/out" && warned=1
  [ "$rc $((tries)) $installed $warned" = "$4 $5 $6 $7" ] || ok=0
  # Exit 0: the later steps must expect a renderer, whatever became of the download, or a test that draws would pass
  # without it. Exit 1: they expect none.
  [ "$4" = 0 ] || want=""
  [ "$(cat "$t/env" 2> /dev/null)" = "$want" ] || ok=0
  [ -z "${8:-}" ] || [ "$(cat "$t/mirrors")" = "$8" ] || ok=0
  if [ $ok = 1 ]; then echo "ok   $1"; else echo "FAIL $1 (exit $rc, tries $((tries)), installed $installed, warned $warned)"; cat "$t/out"; failed=1; fi
}
both='http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\n'
other=$(printf 'https://archive.ubuntu.com/ubuntu/\tpriority:2')
azure='http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\n'
check "the first try gives it" 0 "$both" 0 1 1 0 "$(printf "$both")"
check "the third try gives it" 2 "$both" 0 3 1 0
check "Azure's mirror stalls, the other one gives it" azure "$both" 0 2 1 0 "$other"
check "Azure's mirror is the only one: it stays" 1 "$azure" 0 2 1 0 "$(printf "$azure")"
check "no try gives it: warned, and still expected" 9 "$both" 0 3 0 1
OPTION=--outage-skips check "tier 2: no try gives it, so the tests that draw skip themselves" 9 "$both" 1 3 0 1
OPTION=--outage-skips check "tier 2: the first try gives it" 0 "$both" 0 1 1 0
BROKEN=1 check "downloaded, but it can't be installed" 0 "$both" 1 1 1 0
[ $failed = 0 ] && echo "test_ci_render_driver: all cases right"
exit $failed
