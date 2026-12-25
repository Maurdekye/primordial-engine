#!/usr/bin/env bash
# The games with a range, scripts/range_games.txt, for scripts/candidate_checks.sh: which they are, and two checks that keep
# the list honest. Its self-test is scripts/test_range_games.sh; it runs no cargo.
#
#   bash scripts/range_games.sh names                     each game's whole name, one a line
#   bash scripts/range_games.sh known <file>              every game is a test in <file>, the names pe-app's test program lists
#   bash scripts/range_games.sh regions <main.rs> <candidate.yml>
#                                                         regions are off in <main.rs>, or <candidate.yml> requires the group
#
# known: a game that was renamed or deleted fails here, and so does a name that is part of another test's name, since
# `--skip` would leave that one out of `sim` as well.
# regions: whatever this can't read as clearly off counts as an error, never as off.
# Exit 0 if it holds, 1 if it doesn't, 2 on an error.
set -u
cr=$(printf '\r')
list=${PE_RANGE_GAMES:-$(dirname "$0")/range_games.txt}
die() { echo "error: range-games: $*" >&2; exit 2; }
names() {
  local all
  [ -f "$list" ] || die "no list at $list"
  all=$(tr -d "$cr" < "$list" | grep -vE '^[[:space:]]*(#|$)') || die "$list names no game"
  printf '%s\n' "$all" | grep -vE '^[a-z0-9_]+: [^ ].*$' | head -3 | grep . >&2 && die "a line of $list isn't '<game>: <why it needs a range>'"
  [ -z "$(printf '%s\n' "$all" | cut -d: -f1 | sort | uniq -d)" ] || die "$list names a game twice"
  printf '%s\n' "$all" | sed 's/:.*//; s/^/sim::tests::/'
}
case "${1:-}:$#" in
  names:1) names ;;
  known:2)
    [ -s "$2" ] || die "no list of tests at $2"
    games=$(names) || exit 2
    bad=0
    while IFS= read -r g; do
      if ! tr -d "$cr" < "$2" | grep -qxF -- "$g"; then
        echo "error: range-games: $g is in $list, but pe-app has no such test"; bad=1
      fi
      also=$(tr -d "$cr" < "$2" | grep -F -- "$g" | grep -vxF -- "$g")
      [ -z "$also" ] || { echo "error: range-games: leaving out $g would leave out $(echo $also) as well"; bad=1; }
    done <<< "$games"
    [ $bad = 0 ] && echo "range-games: pe-app has each of the $(printf '%s\n' "$games" | wc -l | tr -d ' ') games" ;;
  regions:3)
    [ -f "$2" ] && [ -f "$3" ] || die "no file at $2 or $3"
    # Off: players set nothing, and the match on PE_REGIONS then does nothing. On: main.rs decides it in `regions_on`.
    off=$(tr -d "$cr" < "$2" | awk '
      /^    match regions\.as_deref\(\)\.map\(str::trim\) \{$/ { on = 1; next }
      on && /^        _ => \{\}$/ { print "off" }
      on && /^    }$/ { on = 0 }')
    on=$(tr -d "$cr" < "$2" | grep -cE '^fn regions_on\(')
    case "$off:$on" in
      off:0) echo "range-games: regions are off in $2, so no landing has to pass the games with a range"; exit 0 ;;
      :1) ;;
      *) echo "error: range-games: $2 doesn't say clearly whether regions are off (off '$off', on $on): this check has to be brought up to date with it"
         exit 1 ;;
    esac
    if tr -d "$cr" < "$3" | grep -qE '^ +part: \[([a-z]+, )*range(, [a-z]+)*\]$'; then
      echo "range-games: regions are on in $2, and $3 requires the games with a range"; exit 0
    fi
    echo "error: range-games: regions are on in $2, but $3 doesn't have 'range' among its parts: these games have to pass now ($list)"
    exit 1 ;;
  *) die "usage: bash scripts/range_games.sh names | known <file> | regions <main.rs> <candidate.yml>" ;;
esac
