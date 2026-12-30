#!/usr/bin/env bash
# A batch candidate's checks on a hosted runner (.github/workflows/candidate.yml, on a push to ci/<name>): the
# lander's local landing checks, run on GitHub instead of on the local build slots (user go 2026-11-30, "may we push
# scrubbed, reviewed (not yet landed) branches to the public repo for CI?" "yes"). docs/landing-gates.md describes it.
#
#   bash scripts/candidate_checks.sh [--base <rev>] [--part <part>] <out-folder>
#   bash scripts/candidate_checks.sh --pass ignored <out-folder>       (the daily ignored pass, see below)
#   bash scripts/candidate_checks.sh --pass warm --part <part> <out-folder>       (fills the part's cache, see below)
#   bash scripts/candidate_checks.sh --part <part> --cache-key         (prints the part's cache key and its prefix)
#
# The candidate is HEAD; the base (default HEAD^, the published main the candidate commit sits on) decides what the
# path-selected steps run. The workflow runs the four parts side by side on each platform; without --part they run
# here one after another. `range`, a fifth one, runs only when it's asked for (see below). The steps, by part, each run
# even after one fails:
#   workspace
#     audit         on linux-x64: the native-code audit the landing's gate runs, over every workspace of the repository. A
#                   batch's push leaves it out, so a stale lock file or new native code shows here, not at the landing
#     check         cargo check --workspace --all-targets --locked
#     tier1         scripts/tier1.sh --base <base> --run (tier 1's own table, the dependents included), less what
#                   engine's tier1-engine takes: a check added to the table runs here
#     logic-ran     when engine leaves logic to tier1: its output shows that pe-replica was tested with the feature
#     regions-off   when the diff touches anything under crates/: candidate.yml runs the part `range` if regions are on in
#                   pe-app, as they are
#   engine
#     tier1-engine  the other half of tier 1, tier1_split below: the tests of pe-agree, pe-diverge and pe-seams, and the
#                   convergence grid
#     logic         pe-replica's tests with --features logic, when it touches crates/pe-logic or crates/pe-replica,
#                   unless tier1 already ran the same tests with the feature on (logic_in_tier1 below)
#     then the debug build is deleted (a hosted runner's disk holds only so much), and:
#     physics       pe-physics's tests in release, when the diff touches crates/pe-physics or crates/box3d-fork
#     box3d         box3d-rust's lib tests in release, likewise
#   app, when the diff touches anything under crates/ (kit also for its feature list or the lock file)
#     kit           cargo check of pe-app and its tests as the kits build it: in release, with the features of
#                   scripts/friend-kit/features.txt. No other step compiles what is behind those features
#     app           pe-app's tests in release with the ignored ones, less sim::tests, two of resolve_cost's harnesses and
#                   the isolation row
#     app-split     every pe-app test runs once in app, sim, trial, timed, range or isolation: none is missed and none runs
#                   twice
#     isolation     on linux-x64: the isolation row, which counts a step's instructions under valgrind. It fails if a step
#                   costs over a tenth more beside a hundred resting towers than alone
#   sim, likewise
#     range-known   each game of scripts/range_games.txt is a test, and leaving it out leaves out no other
#     sim           sim::tests in release with the ignored ones, less the next two and the games of that list
#     trial         sim::tests::physics_workers_trial alone, in release
#     timed         sim::tests::timed::, the rows that bound ticks in wall time, one at a time
#   range, likewise: the games of scripts/range_games.txt, which play in a domain with a range. A landing has to pass
#   them, since regions are on
#     range         those games in release, one at a time: side by side they took up to two hours each (2026-12-25)
# Each failed step is an error annotation naming its failing tests and their panics (GitHub's public API serves
# annotations; logs need a login), and every step's result and time go to the job summary, with the names of the tests
# that skipped themselves for want of a renderer.
# GPU/VR runs, two-machine runs and the landing itself (the gate, the fast-forward and main's hook) stay local.
# Exit 0 if every step passes, 1 if one fails, 2 on an error.
set -u
die() { echo "candidate: ERROR: $*" >&2; exit 2; }
base=HEAD^ pass='' part='' key=0
usage="usage: bash scripts/candidate_checks.sh [--base <rev>] [--pass ignored|warm] [--part workspace|engine|app|sim|range] <out-folder>|--cache-key"
while [ $# -gt 1 ]; do
  case $1 in
    --base) [ $# -ge 3 ] || die "$usage"; base=$2; shift 2 ;;
    --pass) case ${2:-} in ignored|warm) pass=$2; shift 2 ;; *) die "--pass takes ignored or warm" ;; esac ;;
    --part) case ${2:-} in workspace|engine|app|sim|range) part=$2; shift 2 ;; *) die "--part takes workspace, engine, app, sim or range" ;; esac ;;
    *) break ;;
  esac
done
[ $# = 1 ] || die "$usage"
[ "$1" != --cache-key ] || key=1
[ -z "$pass" ] || [ "$pass" = warm ] || [ -z "$part" ] || die "--pass $pass has no parts"
[ -n "$part" ] || { [ "$pass" != warm ] && [ $key = 0 ]; } || die "--pass warm and --cache-key need a --part"
[ -f Cargo.toml ] && [ -f scripts/candidate_checks.sh ] || die "run it from the root of a checkout"

# The cache of third-party builds (GitHub's own, one per platform and part): .github/workflows/candidate-cache.yml
# fills it on main with --pass warm, and candidates only read it. Its key holds what decides those builds: the
# runner's image, the lock file, the toolchain and the root manifest's profiles. A candidate that changes one of them
# starts from the newest cache by the prefix, and cargo builds what doesn't match. Raise the number when the warm
# pass below changes, or a cache has to be dropped. sim and range read app's cache: all three build pe-app's tests.
if [ $key = 1 ]; then
  case $part in sim|range) part=app ;; esac
  prefix="candidate-1-${PE_CANDIDATE_PLATFORM:?}-${ImageOS:-any}-$part-"
  sum=$(cat Cargo.lock rust-toolchain.toml Cargo.toml | sha256sum) || die "can't read the files the cache key is made of"
  echo "key=$prefix${sum:0:32}"
  echo "prefix=$prefix"
  exit 0
fi
out=$1
[ -n "$pass" ] || git rev-parse -q --verify "$base^{commit}" > /dev/null || die "no base $base (fetch it: fetch-depth 2)"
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
  lines=$(tr -d "$cr" < "$3" | grep -E '^test .* \.\.\. FAILED$|panicked at|^error(\[[A-Za-z0-9_]+\])?:|^tier1: .*: FAIL|^audit_native: (FAIL|ERROR)' |
    awk '!seen[$0]++' | cut -c1-300 | head -40 | sed 's/%/%25/g' | awk '{ printf "%s%%0A", $0 }')
  echo "::error title=candidate $where $1::the step failed (exit $2)%0A$lines"
}

# The games with a range (scripts/range_games.txt), and the same as arguments that leave them out.
range_games=() range_skips=()
range_names=$(bash scripts/range_games.sh names) || die "the list of games with a range can't be read"
while IFS= read -r g; do range_games+=("$g"); range_skips+=(--skip "$g"); done <<< "$range_names"

# The tests of pe-app that are known to be red, each marked where it stands (scripts/known_red.py): what runs ignored tests
# too leaves them out by name. In the games with a range they are taken out of the list itself. Of the other crates no step
# runs an ignored test that it doesn't name.
py=python3; "$py" -c "" 2> /dev/null || py=python  # on Windows `python3` can be a stub that only opens the store
app_red=() red_names=' '
known_red() { "$py" -I scripts/known_red.py "$@"; }
app_names=$(known_red names pe-app) || die "the marks of tests that are known to be red can't be read"
while IFS= read -r t; do [ -z "$t" ] || { app_red+=(--skip "$t"); red_names+="$t "; }; done <<< "$app_names"
range_now=()
for g in "${range_games[@]}"; do case $red_names in *" ${g##*::} "*) ;; *) range_now+=("$g") ;; esac; done
[ ${#range_now[@]} -gt 0 ] || die "every game with a range is marked as known to be red"

step() {  # name, then the command; its output is shown and kept in <out>/<name>.log
  local name=$1 t0 rc dt; shift
  t0=$(date +%s)
  echo "candidate: --- $name: $*"
  # A debug test gets 8 MB of stack: some whole games don't fit into the 2 MB that a test has by itself, and one that runs over ends its
  # program with all tests after it. It is 8 since `cargo test` compiles too, and the compiler, which has 8 by itself, goes by the same variable.
  # In release they fit into the 2 MB, one of them only just, so that a real growth shows there.
  case " $* " in *" --release "*) ;; " cargo test "*) local -x RUST_MIN_STACK=8388608 ;; esac
  "$@" 2>&1 | tee "$out/$name.log"
  rc=${PIPESTATUS[0]}
  if [ "$rc" = 0 ]; then bash scripts/tests_ran.sh "$out/$name.log" "$@" 2>&1 | tee -a "$out/$name.log"; rc=${PIPESTATUS[0]}; fi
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

in_part() { [ -z "$part" ] || [ "$part" = "$1" ]; }

target_dir() {  # cargo's target folder, with forward slashes
  cargo metadata --format-version 1 --no-deps --locked 2> /dev/null |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p' | sed 's|\\\\|/|g'
}

# --pass warm: builds what the part's steps build, running no test, then deletes every workspace package's output, so
# that only third-party builds are left for the cache. A candidate always compiles our own crates itself. The commands
# follow the steps below; where they drift apart, a candidate builds more, and nothing else changes.
if [ "$pass" = warm ]; then
  echo "candidate: warming $part on $where, $(rustc -V 2> /dev/null || echo 'no rustc'), $(git rev-parse --short=10 HEAD)"
  printf '### the %s cache on %s\n\n| step | result | time |\n|---|---|---|\n' "$part" "$where" >> "$summary"
  case $part in
    workspace)
      step warm-check cargo check --workspace --all-targets --locked
      step warm-lamp cargo test -p pe-logic --locked --test lamp --no-run
      step warm-test cargo test --workspace --exclude box3d-rust --locked --no-run
      step warm-app cargo test -p pe-app --locked --no-run ;;
    engine)
      step warm-agree cargo test -p pe-agree --locked --no-run
      step warm-logic cargo test -p pe-replica --features logic --locked --no-run
      step warm-grid cargo test -p pe-render --release --locked --test ballpit --no-run
      step warm-physics cargo test -p pe-physics --release --locked --no-run
      step warm-box3d cargo test -p box3d-rust --release --locked --lib --no-run ;;
    app) step warm-app cargo test -p pe-app --release --locked --no-run ;;
    *) die "$part has no cache of its own" ;;
  esac
  [ ${#fails[@]} = 0 ] || { echo "candidate: FAIL, warming $part on $where: ${fails[*]}"; exit 1; }
  # Ours: every package built from this repository, the vendored ones that aren't workspace members included.
  host=$(rustc -vV | sed -n 's/^host: //p')
  ours=$(cargo metadata --format-version 1 --locked --filter-platform "$host" | grep -oE '"id":"path\+file:[^"]+"' |
    cut -d'"' -f4 | sort -u)
  [ -n "$ours" ] || die "can't read the repository's packages"
  specs=(); while IFS= read -r p; do specs+=(-p "$p"); done <<< "$ours"
  tdir=$(target_dir); [ -d "$tdir" ] || die "no target folder"
  { cargo clean --locked "${specs[@]}" && cargo clean --locked --release "${specs[@]}"; } || die "cargo clean failed"
  while IFS= read -r p; do
    case $p in *@*) p=${p##*#}; p=${p%@*} ;; *) p=${p%#*}; p=${p##*/} ;; esac  # path#name@version, or folder#version
    left=$(find "$tdir"/*/.fingerprint -maxdepth 1 -name "$p-*" 2> /dev/null | grep -E "/$p-[0-9a-f]{16}\$" | head -3)
    [ -z "$left" ] || die "cargo clean left our own $p in the cache: $left"
  done <<< "$ours"
  echo "candidate: PASS, warmed $part on $where: $(find "$tdir"/*/.fingerprint -mindepth 1 -maxdepth 1 | wc -l) third-party units; $(echo "$ours" | wc -l) packages of ours deleted"
  exit 0
fi

# --pass ignored (.github/workflows/ignored.yml, daily on main): the rows tier 1 and the candidate steps never run,
# so a premise that drifts is caught (two pe-agree rows broke unnoticed this way, 2026-12-02 and 12-03). It runs, in
# release: pe-agree's tests with its mutants controls, then its ignored rows that assert; the mutants controls of
# pe-diverge and pe-world; pe-replica's and pe-physics's ignored rows that assert; and pe-app's ignored set as the
# app and trial steps run it. Left out on purpose: rows that only print a measurement (they can't fail), timing rows
# (a shared runner's clock isn't a clean window), rows that write files or re-record by hand, and pe-logic's two
# PKRU rows (each needs a process of its own). A row added to the list below runs from the next pass. A red here
# never blocks a landing: it is reported to the coordinator and the row's owner.
if [ "$pass" = ignored ]; then
  echo "candidate: the ignored pass on $where, $(rustc -V 2> /dev/null || echo 'no rustc'), $(git rev-parse --short=10 HEAD)"
  printf '### the ignored pass on %s\n\n| step | result | time |\n|---|---|---|\n' "$where" >> "$summary"
  step agree cargo test -p pe-agree --release --locked --features mutants --no-fail-fast
  step agree-ignored cargo test -p pe-agree --release --locked --features mutants --no-fail-fast -- --ignored \
    a_stall_of_25_s_keeps_an_honest_authors_backlog_waiting_without_blame \
    one_dead_link_at_eight_members_delays_entries_but_voids_none \
    a_slow_lossy_member_at_eight_voids_nothing_without_the_relay \
    the_last_entries_before_a_pause_reach_a_member_that_lost_them \
    a_congested_lossy_downlink_at_thirty_two_voids_nothing \
    stale_stamp_sweep_at_every_back_stamp_and_link \
    two_hostile_authors_at_n_7_from_the_start_stand_members_still_one_burst_at_most
  step diverge cargo test -p pe-diverge --release --locked --features mutants --no-fail-fast
  step world cargo test -p pe-world --release --locked --features mutants --no-fail-fast
  step replica-ignored cargo test -p pe-replica --release --locked --features logic --no-fail-fast -- --ignored \
    measure_the_author_s_cost_while_it_predicts \
    measure_vote_cost_in_a_stall \
    measure_the_hold_s_trail_and_launch_in_a_swing \
    measure_the_tight_hold_at_30_60_and_120_hz \
    measure_a_full_signature_window \
    measure_a_kept_cut_on_the_ball_pit \
    measure_frame_signature_costs
  step physics-ignored cargo test -p pe-physics --release --locked --no-fail-fast -- --ignored \
    a_far_group_s_change_and_what_it_does_to_this_group
  step app cargo test -p pe-app --release --locked --no-fail-fast -- --include-ignored \
    --skip sim::tests::physics_workers_trial --skip resolve_cost::grid_runs \
    --skip resolve_cost::l4_piece4_runs --skip sim::tests::timed:: "${range_skips[@]}" ${app_red[@]+"${app_red[@]}"}  # those: scripts/range_games.txt, and known red
  step trial cargo test -p pe-app --release --locked --lib -- sim::tests::physics_workers_trial --exact \
    --include-ignored --test-threads=1
  # The rows that bound ticks in wall time, alone: under the parallel pass's load they measure the machine.
  step timed cargo test -p pe-app --release --locked --lib -- sim::tests::timed:: --include-ignored --test-threads=1
  bash scripts/list_skips.sh "$out"
  if [ ${#fails[@]} -gt 0 ]; then
    echo "candidate: FAIL, the ignored pass on $where: ${fails[*]}"
    exit 1
  fi
  echo "candidate: PASS, the ignored pass on $where"
  exit 0
fi

echo "candidate: ${part:-every part} on $where, $(rustc -V 2> /dev/null || echo 'no rustc'), $(git rev-parse --short=10 HEAD) on $(git rev-parse --short=10 "$base")" |
  tee "$out/part.log"  # kept in a file too, so that a part with nothing to run still leaves a log
printf '### candidate checks on %s, %s\n\n| step | result | time |\n|---|---|---|\n' "$where" "${part:-every part}" >> "$summary"
# What engine takes of tier 1, so the two halves take about as long (on Windows, with every crate touched, workspace
# took 3 h 31 min of its 5 hours before pe-diverge and pe-seams went over, engine 1 h 41 min). Both halves read this one
# list, and what it doesn't name runs in workspace (PE_TIER1_SPLIT in scripts/tier1.sh).
tier1_split='test=pe-agree test=pe-diverge test=pe-seams convergence-grid'
# Whether tier 1 tests pe-replica with its `logic` feature on. Cargo builds the packages of one command with every
# feature any of them asks for, and these four ask for pe-replica's `logic`: beside one of them, pe-replica's tests are
# the logic step's. This reads the command that workspace's side of tier 1 would run. workspace then proves it from tier
# 1's output (logic_ran), so if one of the four stops asking for the feature, workspace fails rather than leaving the step
# out unseen.
logic_in_tier1() {
  local run
  run=" $(PE_TIER1_SPLIT="$tier1_split" PE_TIER1_SIDE=less bash scripts/tier1.sh --base "$base" HEAD | sed -n 's/^tier1:   run: cargo test //p' | tr -s '[:space:]' ' ') "
  case $run in *" -p pe-replica "*) ;; *) return 1 ;; esac
  case $run in *" -p pe-app "*|*" -p pe-harness "*|*" -p pe-diverge "*|*" -p pe-fork "*) return 0 ;; esac
  return 1
}
logic_ran() {  # all of pe-replica's tests/reach_scripts.rs is behind the feature, so without it that file has 0 tests
  local n
  n=$(tr -d "$cr" < "$out/tier1.log" |
    awk '/ Running tests.reach_scripts[.]rs [(]/ { on = 1; next } on && /^running [0-9]+ tests?$/ { print $2; exit }')
  if [ "${n:-0}" -gt 0 ]; then echo "logic-ran: tier 1 tested pe-replica with logic ($n tests of reach_scripts.rs)"; return 0; fi
  echo "error: logic-ran: engine left the logic step to tier 1, but tier 1 didn't test pe-replica with that feature"
  return 1
}
# Tier 1 runs as the base has it. If that one doesn't give debug tests their 8 MB of stack yet, it gets them from here, or a landing
# that brings both the tests and the setting could never pass. For its release tests too, then: only until the base has the setting.
tier1_stack=()
git show "$base:scripts/tier1.sh" 2> /dev/null | grep -q RUST_MIN_STACK || tier1_stack=(RUST_MIN_STACK=8388608)
if in_part workspace; then
  if [ "$where" = windows-x64 ]; then step crash-run bash scripts/test_ci_crash_run.sh; fi
  if [ "$where" = linux-x64 ]; then
    step audit python3 -I scripts/audit_native.py --check --tree . --allow scripts/native_allow.txt \
      --forbid scripts/feature_policy.txt --md "$out/native-audit.md"
  fi
  step check cargo check --workspace --all-targets --locked
  step tier1 env PE_TIER1_SPLIT="$tier1_split" PE_TIER1_SIDE=less ${tier1_stack[@]+"${tier1_stack[@]}"} bash scripts/tier1.sh --base "$base" --run HEAD
  if touched crates/pe-logic crates/pe-replica && logic_in_tier1; then
    case " ${fails[*]-} " in *" tier1 "*) ;; *) step logic-ran logic_ran ;; esac  # a failed tier1 may have stopped short of it
  fi
  if touched crates; then
    step regions-off bash scripts/range_games.sh regions crates/pe-app/src/main.rs .github/workflows/candidate.yml
  fi
fi
if in_part engine; then
  step tier1-engine env PE_TIER1_SPLIT="$tier1_split" PE_TIER1_SIDE=only ${tier1_stack[@]+"${tier1_stack[@]}"} bash scripts/tier1.sh --base "$base" --run HEAD
  if touched crates/pe-logic crates/pe-replica && ! logic_in_tier1; then
    step logic cargo test -p pe-replica --features logic --locked --no-fail-fast
  fi
fi
if in_part engine; then
  tdir=$(target_dir)
  if [ -n "$tdir" ] && [ -d "$tdir/debug" ]; then rm -rf "$tdir/debug" && echo "candidate: freed $tdir/debug"; fi
fi
if in_part engine && touched crates/pe-physics crates/box3d-fork; then
  step physics cargo test -p pe-physics --release --locked --no-fail-fast
  step box3d cargo test -p box3d-rust --release --locked --lib
fi
# pe-app's release tests, shared between app and sim. app leaves out what sim's filter takes, so a new test runs in one
# of them, and app_split checks that over the lists the test programs print. resolve_cost's two harnesses that app
# skips size things by hand and take hours; the isolation row is a step of its own, on Linux only, where the workflow
# installs valgrind.
pe_app=(cargo test -p pe-app --release --locked)
app_out=(resolve_cost::grid_runs resolve_cost::l4_piece4_runs isolation::cost_beside_other_towers)
app_args=(--no-fail-fast -- --include-ignored --skip sim::tests:: --skip "${app_out[0]}" --skip "${app_out[1]}" --skip "${app_out[2]}" ${app_red[@]+"${app_red[@]}"})
sim_args=(--lib -- sim::tests:: --include-ignored --skip sim::tests::physics_workers_trial --skip sim::tests::timed:: "${range_skips[@]}" ${app_red[@]+"${app_red[@]}"})
trial_args=(--lib -- sim::tests::physics_workers_trial --exact --include-ignored --test-threads=1)
# The rows that bound ticks in wall time, alone: under the parallel pass's load they measure the machine.
timed_args=(--lib -- sim::tests::timed:: --include-ignored --test-threads=1 ${app_red[@]+"${app_red[@]}"})
range_args=(--lib -- "${range_now[@]}" --exact --include-ignored --test-threads=1)
range_known() {  # each game of the list is a test of pe-app's, and `--skip` with its name leaves out no other
  local d rc
  d=$(mktemp) || return 2
  "${pe_app[@]}" --lib -- --list | tr -d "$cr" | sed -n 's/: test$//p' > "$d"
  bash scripts/range_games.sh known "$d"; rc=$?
  rm -f "$d"; return $rc
}
# Each marked test of pe-app is one of its tests, and leaving it out leaves out no other. How many there are in all crates
# goes into the job's summary, so that nobody forgets them.
red_known() {
  local d rc
  d=$(mktemp) || return 2
  "${pe_app[@]}" -- --list | tr -d "$cr" | sed -n 's/: test$//p' > "$d"
  known_red known pe-app "$d"; rc=$?
  rm -f "$d"; [ $rc = 0 ] || return $rc
  known_red list || return
  printf '\n%s tests are known to be red and left out (scripts/known_red.py list)\n' "$(known_red list | grep -c .)" >> "$summary"
}
app_split() {
  local d all n
  names() { "${pe_app[@]}" "$@" --list | tr -d "$cr" | sed -n 's/: test$//p'; }
  d=$(mktemp -d) || return 2
  (
    set -o pipefail
    names --no-fail-fast -- | sort > "$d/all" || exit 2
    { names "${app_args[@]}" && names "${sim_args[@]}" && names "${trial_args[@]}" && names "${timed_args[@]}" &&
      names "${range_args[@]}"; } > "$d/parts" || exit 2
    printf '%s\n' "${app_out[@]}" >> "$d/parts"
    # Those known to be red run nowhere, by their marks.
    while IFS= read -r t; do [ -z "$t" ] || grep -E "(^|::)$t\$" "$d/all"; done <<< "$app_names" >> "$d/parts"
    sort -o "$d/parts" "$d/parts"
  ) || { echo "error: app-split: a list of pe-app's tests couldn't be read"; rm -rf "$d"; return 2; }
  all=$(wc -l < "$d/all"); n=$(diff "$d/all" "$d/parts" | grep -c '^[<>]')
  if [ "$all" -gt 0 ] && [ "$n" = 0 ]; then
    echo "app-split: each of pe-app's $((all - ${#app_out[@]})) tests runs once; ${#app_out[@]} are left out by name"; rm -rf "$d"; return 0
  fi
  echo "error: app-split: $n of pe-app's $all tests don't run exactly once in app, sim, trial, timed and range"
  diff "$d/all" "$d/parts" | sed -n 's/^< /error: runs in none: /p; s/^> /error: runs twice, or is gone: /p'
  rm -rf "$d"; return 1
}
# The features are read here as the kits' builders read them. Linux needs ALSA's development files for the sound
# (the workflow installs them); Valve's library is only loaded at run time.
kit_check() {
  local features
  features=$(sed -e 's/#.*//' scripts/friend-kit/features.txt | xargs) && [ -n "$features" ] ||
    { echo "error: kit: no features in scripts/friend-kit/features.txt"; return 2; }
  echo "kit: pe-app with $features"
  cargo check -p pe-app --all-targets --release --locked --features "${features// /,}"
}
if in_part app && touched crates scripts/friend-kit/features.txt Cargo.lock; then
  step kit kit_check
fi
if in_part app && touched crates; then
  step red-known red_known
  step app "${pe_app[@]}" "${app_args[@]}"
  step app-split app_split
  if [ "$where" = linux-x64 ]; then
    step isolation "${pe_app[@]}" --lib -- isolation::cost_beside_other_towers --exact --include-ignored --nocapture
  fi
fi
if in_part sim && touched crates; then
  step range-known range_known
  step sim "${pe_app[@]}" "${sim_args[@]}"
  step trial "${pe_app[@]}" "${trial_args[@]}"
  step timed "${pe_app[@]}" "${timed_args[@]}"
fi
if [ "$part" = range ] && touched crates; then
  step range-known range_known
  step range "${pe_app[@]}" "${range_args[@]}"
fi

bash scripts/list_skips.sh "$out"
if [ ${#fails[@]} -gt 0 ]; then
  echo "candidate: FAIL on $where: ${fails[*]}"
  exit 1
fi
echo "candidate: PASS on $where, ${part:-every part}"
