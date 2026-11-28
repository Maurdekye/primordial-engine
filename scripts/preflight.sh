#!/usr/bin/env bash
# A builder's preflight, run before posting an integration job: the checks that bounce a job late in the queue,
# run on the builder's own tree in minutes. Run it in a checkout of the tip you will post, with no uncommitted
# change to a tracked file, under the org's build-slot wrapper as ONE command (it nests no wrapper of its own):
#
#   bash "<team folder>/heavy.sh" bash scripts/preflight.sh [--base <rev>] [--docs-only]
#
# Code mode (the default), in this order, every step running even after one fails:
#   1. rebase: the tip merges into <base> (default main) without a conflict (git merge-tree);
#   2. process check: scripts/process_check.py over the tree and the messages of <base>..HEAD;
#   3. publication check: scripts/publish_check.sh over the tree and over <base>..HEAD's added lines and messages,
#      with the clone's term file (git config pe.gate.terms; skipped with a NOTE where none is named);
#   4. the landing gate (scripts/gate.sh --base <base> HEAD), when the job changes a Cargo.toml, a Cargo.lock, a
#      build.rs, a cargo or rustup configuration or one of the gate's allow files: its native audit refuses a
#      lockfile that another workspace needs updated, which only the whole audit finds;
#   5. fmt and clippy, the exact commands tier 1 runs for this diff (scripts/tier1.sh's listing);
#   6. compile: cargo check --workspace --all-targets --locked, on this tree;
#   7. tier 2's state (scripts/ci_status.py --check): a red public run doesn't fail the preflight, since the queue
#      holds a job until tier 2 is green or explained, but it is reported.
# --docs-only: steps 1-3 and 7, and the diff must trigger no tier-1 check (no Rust, manifest or toolchain change);
# a diff that does is refused, since it isn't docs-only.
# It runs no secret scan unless step 4 runs the gate: the gate runs it at landing.
# It can't check the docket: before posting, add every integrator integration-queue.md step 2 names as participants on the item, and attach the
# red run's log as evidence (integration-queue.md). Exit 0 if every step passes, 1 if one fails, 2 on an error.
set -u
die() { echo "preflight: ERROR: $*" >&2; exit 2; }
base=main docs=0
while [ $# -gt 0 ]; do
  case "$1" in
    --base) [ $# -ge 2 ] || die "--base needs a revision"; base=$2; shift 2 ;;
    --docs-only) docs=1; shift ;;
    *) die "usage: scripts/preflight.sh [--base <rev>] [--docs-only]" ;;
  esac
done
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) py=${PE_PYTHON:-python} ;; *) py=${PE_PYTHON:-python3} ;; esac
cd "$(git rev-parse --show-toplevel)" || die "not in a git checkout"
tip=$(git rev-parse -q --verify HEAD^{commit}) || die "HEAD is not a commit"
bsha=$(git rev-parse -q --verify "$base^{commit}") || die "$base is not a commit"
[ -z "$(git status --porcelain --untracked-files=no)" ] || die "uncommitted changes to tracked files: commit them first"
# An untracked file (a `mod foo;` whose foo.rs was never added) would compile and lint here and fail on the posted
# commit (chunks-reviewer), so none may be present outside the ignored ones.
stray=$(git status --porcelain --untracked-files=all | sed -n 's/^?? //p')
[ -z "$stray" ] || { echo "$stray" | head -10 | sed 's/^/    /'; die "untracked files: add, delete or ignore them first"; }
git merge-base --is-ancestor "$bsha" "$tip" ||
  echo "preflight: NOTE ${tip:0:10} isn't on $base (${bsha:0:10}): steps 5 and 6 check the tip as it is, not merged"
unset PE_GATE_WRAP PE_TIER1_WRAP  # this runs inside one build slot already: a nested wrapper would wait on itself
fails=0
step() {  # name, then the command: runs it, shows its output's tail, records PASS or FAIL
  local name=$1 log rc; shift
  log=$(mktemp)
  "$@" > "$log" 2>&1
  rc=$?
  if [ $rc = 0 ]; then echo "preflight: PASS $name"
  else echo "preflight: FAIL $name (exit $rc):"; tail -n 25 "$log" | sed 's/^/    /'; fails=$((fails + 1)); fi
  rm -f "$log"
  return $rc
}
echo "preflight: ${tip:0:10} against $base (${bsha:0:10}), $([ $docs = 1 ] && echo docs-only || echo code) mode"

step "rebase onto $base (no conflict)" git merge-tree --write-tree "$bsha" "$tip"
step "process check" "$py" -I scripts/process_check.py "$tip" "$bsha..$tip"
terms=${PE_PUBLISH_TERMS:-$(git config --get pe.gate.terms 2> /dev/null)}
if [ -n "$terms" ]; then
  allow=${PE_PUBLISH_ALLOW:-$(git config --get pe.gate.allow 2> /dev/null)}
  export PE_PUBLISH_TERMS=$terms
  [ -n "$allow" ] && export PE_PUBLISH_ALLOW=$allow
  step "publication check of the tree" bash scripts/publish_check.sh --ref "$tip"
  step "publication check of the new commits" \
    env PE_PUBLISH_HISTORY_TERMS="$terms" bash scripts/publish_check.sh --history --ignore-identity "$bsha..$tip"
else
  echo "preflight: NOTE no term file (git config pe.gate.terms): publication check skipped; the gate runs it"
fi

listing=$(bash scripts/tier1.sh --base "$bsha" "$tip" 2>&1)
case $? in
  0) ;;
  1) echo "preflight: FAIL tier 1's listing refuses the landing:"; echo "$listing" | tail -n 15 | sed 's/^/    /'; fails=$((fails + 1)) ;;
  *) echo "$listing" | sed 's/^/    /'; die "tier1.sh couldn't list the checks" ;;
esac
triggered=$(echo "$listing" | sed -n 's/^tier1: \([a-z0-9-]*\): triggered by.*/\1/p' | tr '\n' ' ')
# The command tier 1 prints for check $1, or nothing: the next check's header ends the search, so a check with
# nothing to run (its {crates} left empty) never takes the next check's command (chunks-reviewer).
cmd_of() {
  echo "$listing" | awk -v c="tier1: $1: triggered" '
    index($0, c) == 1 { f = 1; next }
    f && /^tier1: [a-z0-9-]+: / { exit }
    f && /^tier1:   run: / { sub(/^tier1:   run: /, ""); print; exit }'
}
if [ $docs = 1 ]; then
  if [ -n "$triggered" ]; then
    echo "preflight: FAIL docs-only: the diff triggers tier-1 checks ($triggered), so it isn't docs-only"; fails=$((fails + 1))
  else
    echo "preflight: PASS docs-only (the diff triggers no tier-1 check)"
  fi
else
  manifests=$(git diff --name-only "$bsha" "$tip" -- '*Cargo.toml' '*Cargo.lock' ':(glob)**/build.rs' '*/.cargo/config' \
    '*/.cargo/config.toml' '.cargo/config' '.cargo/config.toml' 'rust-toolchain' 'rust-toolchain.toml' \
    .gitleaks.toml 'scripts/native_allow*.txt' scripts/feature_policy.txt | head -5 | tr '\n' ' ')
  if [ -n "$manifests" ]; then
    echo "preflight: manifests change ($manifests): running the whole landing gate for its native audit"
    step "landing gate" bash scripts/gate.sh --base "$bsha" "$tip"
  fi
  for c in fmt clippy; do
    cmd=$(cmd_of $c)
    if [ -n "$cmd" ]; then step "$c ($cmd)" bash -c "$cmd"; else echo "preflight: PASS $c (not triggered)"; fi
  done
  step "compile (cargo check --workspace --all-targets --locked)" cargo check --workspace --all-targets --locked
fi

tok=${PE_GATE_GHTOKEN:-$(git config --get pe.gate.ghtoken 2> /dev/null)}
t2=$("$py" -I scripts/ci_status.py ${tok:+--token-file "$tok"} --check scripts/tier2_explained.txt 2>&1)
case $? in
  0) echo "preflight: PASS tier 2 (${t2#ci_status: })" ;;
  1) echo "preflight: NOTE tier 2 is red (${t2#ci_status: }): post anyway; the queue holds the job until it's explained" ;;
  *) echo "preflight: NOTE tier 2's state unknown (${t2#ci_status: })" ;;
esac

if [ $fails = 0 ]; then
  echo "preflight: PASS for ${tip:0:10} on $base ${bsha:0:10} ($([ $docs = 1 ] && echo docs-only || echo code)). Before posting: every integrator (integration-queue.md step 2) on the docket item, and the red log attached as evidence."
  exit 0
fi
echo "preflight: FAIL for ${tip:0:10}: $fails step(s) failed; fix them before posting"
exit 1
