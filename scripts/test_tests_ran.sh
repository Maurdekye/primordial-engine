#!/usr/bin/env bash
# Self-test of scripts/tests_ran.sh. It runs no cargo.
#   bash scripts/test_tests_ran.sh
set -u
d=$(mktemp -d) || exit 2
trap 'rm -rf "$d"' EXIT
none='test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 17 filtered out; finished in 0.00s'
some='test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s'
bad=0 n=0
expect() {  # the exit code wanted, the log's lines, then the command
  local want=$1 rc; printf '%b' "$2" > "$d/log"; shift 2
  bash scripts/tests_ran.sh "$d/log" "$@" > "$d/out" 2>&1; rc=$?
  n=$((n + 1)); [ $rc = "$want" ] || { bad=1; echo "test_tests_ran: BAD: exit $rc, wanted $want: $*"; cat "$d/out"; }
}
expect 1 "$none\n$none\n" cargo test -p a --locked -- --skip=x
expect 1 "$none\r\n" "cargo test -p a --locked"
expect 1 "$none\n" pwsh -NoProfile -File 'D:\a\scripts\ci_crash_run.ps1' cargo test --locked
expect 1 "running\n" cargo test -p a
expect 1 "" cargo test
expect 0 "$none\n$some\n" cargo test -p a
expect 0 "$some\r\n" "cargo test -p a --locked"
expect 0 "$none\n${some/3 passed; 0/0 passed; 2}\n" cargo test -p a
expect 0 "" cargo test -p a --no-run
expect 0 "" cargo clippy -p a --all-targets --test b
expect 0 "$none\n" bash scripts/tier1.sh --base HEAD^ --run HEAD
[ $bad = 0 ] && echo "test_tests_ran: PASS, $n cases"
exit $bad
