#!/usr/bin/env bash
# Self-test of scripts/ci_crash_run.ps1, on Windows with pwsh 7: what the program gets is what was given, also an argument
# that starts with a dash and holds a colon (`pwsh -File` cuts those, Windows PowerShell 5.1 doesn't), and its exit code
# comes back. candidate_checks.sh runs it before tier 1.
#   bash scripts/test_ci_crash_run.sh
set -u
command -v pwsh > /dev/null || { echo "test_ci_crash_run: ERROR: no pwsh" >&2; exit 2; }
d=$(mktemp -d) || exit 2
trap 'rm -rf "$d"' EXIT
wrapper=$(cygpath -w "$PWD/scripts/ci_crash_run.ps1") me=$(cygpath -w "$BASH")
printf 'printf "%%s\\n" "$@"; exit 7\n' > "$d/show.sh"
given=(test --locked -- --skip=sim::tests::one --skip sim::tests::two -x:y '--k=a b' '' -File last)
pwsh -NoProfile -NonInteractive -File "$wrapper" "$me" "$(cygpath -w "$d/show.sh")" "${given[@]}" > "$d/got"; rc=$?
if [ $rc = 7 ] && diff <(printf '%s\n' "${given[@]}") <(tr -d '\r' < "$d/got"); then
  echo "test_ci_crash_run: PASS, ${#given[@]} arguments came as they were given, and the exit code too"; exit 0
fi
echo "error: test_ci_crash_run: exit $rc (wanted 7), or what came (>) isn't what was given (<)"; exit 1
