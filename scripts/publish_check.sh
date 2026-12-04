#!/usr/bin/env bash
# Publication check: greps every file of a commit (default HEAD) for terms that must not be
# published, case-insensitively, prints each hit and exits 1 if there is any (2 on an error).
# usage: scripts/publish_check.sh [--ref <ref>]          the tree of <ref> (default HEAD)
#        scripts/publish_check.sh --history [--ignore-identity] [--blobs] <range>...
#                                                          the history over <range> (see below)
# Run it before every push, on the ref being pushed. It reads the committed tree, so an uncommitted
# local fix doesn't hide a hit that is still committed.
#
# The terms are read from scripts/publish_terms.local, or the file named by PE_PUBLISH_TERMS. That
# file is gitignored: a list of the names to keep out would publish those names. Copy
# scripts/publish_terms.example to it and fill it in. Without a terms file, or with an empty one,
# the check fails rather than passing.
# Format, one term per line: `fixed <text>` matches the text anywhere; `word <text>` matches it as a
# whole word only; `start <text>` matches it where no letter comes right before it (at the start of a
# word, or after a digit, _ or punctuation: `start ab` finds abc, X_ABC and ab-c, not cab). Blank
# lines and lines starting with # are ignored.
#
# Allowlist (scripts/publish_allow.py): one exact, reviewed line of one file can be let through, by its
# path and line hash in scripts/publish_allow.local or PE_PUBLISH_ALLOW (gitignored like the terms;
# never the term itself). A changed line no longer matches. Allowed hits are printed as `allowed:` and
# counted in the result line; they don't fail the check. --history honours the same list.
#
# --history <range>... (git log revision arguments, e.g. `main` or `origin/main..main`): scans every
# commit's added lines (git log -p) and its message, author and committer, with
# scripts/publish_history.py. It reports the hits per term. It fails only on the terms of a second
# list, scripts/publish_history_terms.local or PE_PUBLISH_HISTORY_TERMS (same format, gitignored),
# which is empty when the file is missing: the history the user ruled to keep (2026-10-31 11:49Z) is
# reported, not failed. --ignore-identity never fails on author or committer fields (the accepted
# commit email); --blobs also scans every blob, binary ones included. scripts/publish_clean.sh
# makes the cleaned copy that is published (user ruling 2026-11-01 06:55Z) and checks it this way.
set -u
cd "$(dirname "$0")/.."
terms=${PE_PUBLISH_TERMS:-scripts/publish_terms.local}
[ -f "$terms" ] || { echo "publish_check: no terms file at $terms (copy scripts/publish_terms.example)"; exit 2; }

if [ "${1:-}" = --history ]; then
  shift
  # publish_history.py reads its flags before the two term files, so they go first (they used to follow
  # the files and reached git log as revision arguments).
  flags=()
  while [ $# -gt 0 ] && { [ "$1" = --ignore-identity ] || [ "$1" = --blobs ]; }; do flags+=("$1"); shift; done
  [ $# -gt 0 ] || { echo "publish_check: --history needs a revision range"; exit 2; }
  exec python -I scripts/publish_history.py ${flags[@]+"${flags[@]}"} "$terms" "${PE_PUBLISH_HISTORY_TERMS:-scripts/publish_history_terms.local}" "$@"
fi

ref=HEAD
case "${1:-}" in
  "") ;;
  --ref) [ $# -eq 2 ] || { echo "usage: scripts/publish_check.sh [--ref <ref>] | --history <range>..."; exit 2; }; ref=$2 ;;
  *) echo "usage: scripts/publish_check.sh [--ref <ref>] | --history <range>..."; exit 2 ;;
esac
git rev-parse -q --verify "$ref^{tree}" > /dev/null || { echo "publish_check: $ref is not a commit or tree here"; exit 2; }

# The terms are folded into one git grep per kind (fixed, word, start), not one per term: run per term,
# a check started about five processes per term, ~470 a run, and each process exit leaked kernel memory
# on the user's PC (2026-12-04, coordinator). A line that matches several terms is one hit.
n=0 fixed=() word=() start=()
while IFS= read -r line || [ -n "$line" ]; do
  line=${line%$'\r'}
  case "$line" in ''|'#'*) continue ;; esac
  kind=${line%% *} text=${line#* }
  case "$kind" in
    fixed) fixed+=(-e "$text") ;;
    word) word+=(-e "$text") ;;
    start)
      case "$text" in *[]\[\\^]*) echo "publish_check: a start term can't hold [ ] \\ or ^: $line"; exit 2 ;; esac
      # Each of . * + ? ( ) { } | $ goes in brackets, as a literal (in bash, without a sed per term).
      esc='' i=0
      while [ $i -lt ${#text} ]; do
        c=${text:i:1}
        case "$c" in '.'|'*'|'+'|'?'|'('|')'|'{'|'}'|'|'|'$') esc+="[$c]" ;; *) esc+=$c ;; esac
        i=$((i + 1))
      done
      start+=(-e "(^|[^A-Za-z])$esc") ;;
    *) echo "publish_check: bad line in $terms: $line"; exit 2 ;;
  esac
  n=$((n + 1))
done < "$terms"
[ $n -gt 0 ] || { echo "publish_check: $terms lists no terms"; exit 2; }

# One kind's git grep (its flags, then its -e patterns) through the allowlist filter. The status is git grep's
# (0 hits, 1 none); a failing filter makes it 2, so the check fails closed.
grep_kind() {
  local how=$1; shift
  git grep -z -n -i $how "$@" "$ref" -- | python -I scripts/publish_allow.py filter "$ref"
  local s=("${PIPESTATUS[@]}"); [ "${s[1]}" = 0 ] || return 2; return "${s[0]}"
}
all=''
for k in fixed word start; do
  case $k in
    fixed) [ ${#fixed[@]} -gt 0 ] || continue; out=$(grep_kind -F "${fixed[@]}"); rc=$? ;;
    word) [ ${#word[@]} -gt 0 ] || continue; out=$(grep_kind "-F -w" "${word[@]}"); rc=$? ;;
    start) [ ${#start[@]} -gt 0 ] || continue; out=$(grep_kind -E "${start[@]}"); rc=$? ;;
  esac
  case $rc in
    0) all+=$out$'\n' ;;
    1) ;;
    *) echo "publish_check: git grep or the allowlist filter failed (exit $rc) for the $k terms of $terms"; exit 2 ;;
  esac
done

hits=0 allowed=0
if [ -n "$all" ]; then
  # A line found by two kinds (a fixed and a word term, say) is printed and counted once.
  all=$(printf '%s' "$all" | awk '!seen[$0]++')
  printf '%s\n' "$all"
  while IFS= read -r l; do
    case "$l" in 'allowed: '*) allowed=$((allowed + 1)) ;; *) hits=$((hits + 1)) ;; esac
  done <<< "$all"
fi

if [ $hits -gt 0 ]; then
  echo "publish_check: FAIL, $hits line(s) of $ref match one of $n terms ($allowed allowlisted)"
  exit 1
fi
if [ $allowed -gt 0 ]; then
  echo "publish_check: PASS, no file of $ref matches any of $n terms except $allowed allowlisted line(s)"
else
  echo "publish_check: PASS, no file of $ref matches any of $n terms"
fi
