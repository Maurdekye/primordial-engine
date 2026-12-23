#!/usr/bin/env bash
# The tests that skipped themselves for want of a renderer, by name, from the logs of a hosted run
# (scripts/candidate_checks.sh, scripts/tier2.sh): pe_render::testing prints a line for each, and the test counts as
# passed. Where the renderer is supposed to be there (scripts/ci_render_driver.sh), such a test fails instead.
#   bash scripts/list_skips.sh <folder with the logs>
# Printed, and written to the job's summary. Always exits 0: it reports, and judges nothing.
set -u
cr=$(printf '\r')
s=$(cat "$1"/*.log 2> /dev/null | tr -d "$cr" | grep -oE 'SKIPPED: .+ \([^ ()]+:[0-9]+\): .*' | sort -u)
[ -n "$s" ] || exit 0
n=$(printf '%s\n' "$s" | wc -l)
echo "list_skips: $n renderer tests skipped themselves and count as passed:"; printf '%s\n' "$s"
{ printf '\n**%s renderer tests skipped themselves and count as passed:**\n\n' "$n"
  printf '%s\n' "$s" | sed 's/^SKIPPED: /- /'; } >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
exit 0
