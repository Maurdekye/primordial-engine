#!/usr/bin/env bash
# A batch candidate's checks on a hosted runner (.github/workflows/candidate.yml, on a push to ci/<name>): the
# lander's local landing checks, run on GitHub instead of on the local build slots (user go 2026-11-30, "may we push
# scrubbed, reviewed (not yet landed) branches to the public repo for CI?" "yes"). docs/landing-gates.md describes it.
#
#   bash scripts/candidate_checks.sh [--base <rev>] <out-folder>
#
# The candidate is HEAD; the base (default HEAD^, the published main the candidate commit sits on) decides what the
# path-selected steps run. The steps, each run even after one fails:
#   check      cargo check --workspace --all-targets --locked
#   tier1      scripts/tier1.sh --base <base> --run (tier 1's own table, the dependents included)
#   then the debug build is deleted (a hosted runner's disk holds only so much), and:
#   physics    pe-physics's tests in release, when the diff touches crates/pe-physics or crates/box3d-fork
#   box3d      box3d-rust's lib tests in release, likewise
#   logic      pe-replica's tests with --features logic, when it touches crates/pe-logic or crates/pe-replica
#   app        pe-app's tests in release with the ignored ones, less the worker trial and resolve_cost's grid
#              (each its own run), when it touches anything under crates/
#   trial      sim::tests::physics_workers_trial alone, in release, likewise
# Each failed step is an error annotation naming its failing tests and their panics (GitHub's public API serves
# annotations; logs need a login), and every step's result and time go to the job summary.
# GPU/VR runs, two-machine runs and the landing itself (the gate, the fast-forward and main's hook) stay local.
# Exit 0 if every step passes, 1 if one fails, 2 on an error.
set -u
die() { echo "candidate: ERROR: $*" >&2; exit 2; }
base=HEAD^
if [ "${1:-}" = --base ]; then [ $# -ge 2 ] || die "--base needs a revision"; base=$2; shift 2; fi
[ $# = 1 ] || die "usage: bash scripts/candidate_checks.sh [--base <rev>] <out-folder>"
out=$1
[ -f Cargo.toml ] && [ -f scripts/candidate_checks.sh ] || die "run it from the root of a checkout"
git rev-parse -q --verify "$base^{commit}" > /dev/null || die "no base $base (fetch it: fetch-depth 2)"
mkdir -p "$out" || die "can't make $out"
# On windows-x64 every cargo call runs under scripts/ci_crash_run.ps1, so a crashing test leaves a crash dump
# (scripts/ci_crash_watch.ps1): the runner's error mode has SEM_NOGPFAULTERRORBOX, which turns WER off for a crash,
# and Git bash sets it again for its own children, so the clearing has to sit between bash and cargo. Exported, so
# tier1.sh's `bash -c` uses it too. The tests themselves run as before.
if [ "${PE_CANDIDATE_PLATFORM:-}" = windows-x64 ]; then
  PE_CRASH_RUN_PS1=$(cygpath -w "$PWD/scripts/ci_crash_run.ps1")
  export PE_CRASH_RUN_PS1
  cargo() { pwsh -NoProfile -NonInteractive -File "$PE_CRASH_RUN_PS1" cargo "$@"; }
  export -f cargo
  echo "candidate: cargo runs under scripts/ci_crash_run.ps1 (a crash leaves a dump)"
fi
export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0} CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}
export CARGO_TERM_COLOR=${CARGO_TERM_COLOR:-never}
where=${PE_CANDIDATE_PLATFORM:-$(uname -s)-$(uname -m)}
cr=$(printf '\r')
fails=()
summary=${GITHUB_STEP_SUMMARY:-/dev/null}

annotate() {  # step name, exit code, log: one error annotation with the failing tests, their panics and the errors
  [ "${GITHUB_ACTIONS:-}" = true ] || return 0
  local lines
  lines=$(tr -d "$cr" < "$3" | grep -E '^test .* \.\.\. FAILED$|panicked at|^error(\[[A-Za-z0-9_]+\])?:|^tier1: .*: FAIL' |
    awk '!seen[$0]++' | cut -c1-300 | head -40 | sed 's/%/%25/g' | awk '{ printf "%s%%0A", $0 }')
  echo "::error title=candidate $where $1::the step failed (exit $2)%0A$lines"
}

step() {  # name, then the command; its output is shown and kept in <out>/<name>.log
  local name=$1 t0 rc dt; shift
  t0=$(date +%s)
  echo "candidate: --- $name: $*"
  "$@" 2>&1 | tee "$out/$name.log"
  rc=${PIPESTATUS[0]}
  dt=$(( $(date +%s) - t0 ))
  if [ "$rc" = 0 ]; then
    echo "candidate: ok   $name ($dt s)"; echo "| $name | ok | $dt s |" >> "$summary"
  else
    echo "candidate: FAIL $name (exit $rc, $dt s)"; echo "| $name | FAIL (exit $rc) | $dt s |" >> "$summary"
    fails+=("$name")
    annotate "$name" "$rc" "$out/$name.log"
  fi
}

touched() {  # path prefixes: true when the diff base..HEAD touches one of them
  git diff --name-only "$base" HEAD -- "$@" | grep -q .
}

echo "candidate: on $where, $(rustc -V 2> /dev/null || echo 'no rustc'), $(git rev-parse --short=10 HEAD) on $(git rev-parse --short=10 "$base")"
printf '### candidate checks on %s\n\n| step | result | time |\n|---|---|---|\n' "$where" >> "$summary"
step check cargo check --workspace --all-targets --locked
step tier1 bash scripts/tier1.sh --base "$base" --run HEAD
tdir=$(cargo metadata --format-version 1 --no-deps --locked 2> /dev/null |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' | sed 's|\\\\|/|g')
if [ -n "$tdir" ] && [ -d "$tdir/debug" ]; then rm -rf "$tdir/debug" && echo "candidate: freed $tdir/debug"; fi
if touched crates/pe-physics crates/box3d-fork; then
  step physics cargo test -p pe-physics --release --locked --no-fail-fast
  step box3d cargo test -p box3d-rust --release --locked --lib
fi
if touched crates/pe-logic crates/pe-replica; then
  step logic cargo test -p pe-replica --features logic --locked --no-fail-fast
fi
if touched crates; then
  step app cargo test -p pe-app --release --locked --no-fail-fast -- --include-ignored \
    --skip sim::tests::physics_workers_trial --skip resolve_cost::grid_runs
  step trial cargo test -p pe-app --release --locked --lib -- sim::tests::physics_workers_trial --exact \
    --include-ignored --test-threads=1
fi

if [ ${#fails[@]} -gt 0 ]; then
  echo "candidate: FAIL on $where: ${fails[*]}"
  exit 1
fi
echo "candidate: PASS on $where"
