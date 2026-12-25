#!/usr/bin/env bash
# Whether a `cargo test` that passed ran any test: `bash scripts/tests_ran.sh <log> <command...>` fails if all its test
# programs together ran none, or if the log has no result of any. One program without a test is fine, and so is a command
# that is no `cargo test` or only builds (`--no-run`). A wrong filter lets every program pass with 0 tests, so a job is
# green and has shown nothing: on Windows that was tier 1's whole check `test` (2026-12-25, run 51806482536).
# tier1.sh asks it for each check, tier2.sh and candidate_checks.sh for each step. Its self-test is test_tests_ran.sh.
set -u
[ $# -ge 2 ] && [ -r "$1" ] || { echo "tests_ran: usage: tests_ran.sh <log> <command...>" >&2; exit 2; }
log=$1; shift
cmd=" $(printf '%s ' "$*" | tr -s '[:space:]' ' ')"
[[ $cmd =~ [\ \;]cargo\ (.*\ )?test\  ]] || exit 0
case $cmd in *' --no-run '*) exit 0 ;; esac
LC_ALL=C awk '
  /^test result: / {
    programs++
    if (match($0, /[0-9]+ passed; [0-9]+ failed;/)) { split(substr($0, RSTART, RLENGTH), n, " "); ran += n[1] + n[3] }
    if (match($0, /[0-9]+ filtered out/)) { split(substr($0, RSTART, RLENGTH), o, " "); out += o[1] }
  }
  END {
    if (ran) exit 0
    printf "error: no test ran: %d test program(s) with a result, %d test(s) filtered out\n", programs, out
    exit 1
  }' "$log"
