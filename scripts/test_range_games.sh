#!/usr/bin/env bash
# Self-test of scripts/range_games.sh. It runs no cargo.
#   bash scripts/test_range_games.sh
set -u
cd "$(dirname "$0")/.."
d=$(mktemp -d) || exit 2
trap 'rm -rf "$d"' EXIT
bad=0 n=0
expect() {  # name, exit code, a regex its output has, then the command
  local name=$1 want=$2 re=$3 got rc; shift 3
  got=$("$@" 2>&1); rc=$?; n=$((n + 1))
  if [ $rc = "$want" ] && printf '%s\n' "$got" | grep -qE -- "$re"; then return; fi
  echo "FAIL $name: exit $rc, not $want, or no line like /$re/ in:"; printf '%s\n' "$got" | sed 's/^/  /'; bad=1
}
rg() { bash scripts/range_games.sh "$@"; }
two() { PE_RANGE_GAMES=$d/two.txt bash scripts/range_games.sh "$@"; }

expect names 0 '^sim::tests::nobody_waits_for_good_for_a_slow_player$' rg names
printf '# two\n\none_game: a reason\nanother: a reason: with a colon\n' > "$d/two.txt"
expect names-two 0 '^sim::tests::another$' two names

printf 'sim::tests::another\nsim::tests::one_game\nsim::tests::a_third\n' > "$d/tests"
expect known 0 'each of the 2 games' two known "$d/tests"
printf 'sim::tests::another\r\nsim::tests::one_game\r\n' > "$d/crlf"
expect known-crlf 0 'each of the 2 games' two known "$d/crlf"
printf 'sim::tests::another\nsim::tests::one_game_renamed_since\n' > "$d/renamed"
expect renamed 1 'one_game is in .* no such test' two known "$d/renamed"
printf 'sim::tests::another\n' > "$d/deleted"
expect deleted 1 'one_game is in .* no such test' two known "$d/deleted"
printf 'sim::tests::another\nsim::tests::one_game\nsim::tests::one_game_and_more\n' > "$d/longer"
expect part-of-another-name 1 'would leave out sim::tests::one_game_and_more as well' two known "$d/longer"
: > "$d/none"
expect no-tests 2 'no list of tests' two known "$d/none"
printf 'one_game\n' > "$d/two.txt"; expect no-reason 2 "isn't '<game>" two names
printf 'one_game: a\none_game: b\n' > "$d/two.txt"; expect twice 2 'twice' two names
printf '# nothing\n' > "$d/two.txt"; expect empty 2 'names no game' two names

# main.rs as it was while regions were off, and as it is with them on.
cat > "$d/off.rs" <<'RS'
fn main() {
    let regions = std::env::var("PE_REGIONS").ok();
    match regions.as_deref().map(str::trim) {
        Some("2") => {
            pe_app::genesis::set_parts_only();
        }
        _ => {}
    }
}
RS
cat > "$d/on.rs" <<'RS'
fn main() {
    match regions_on(std::env::var("PE_REGIONS").ok().as_deref(), options.range) {
        Regions::On => pe_app::genesis::set_parts_only(),
        Regions::Off => {}
    }
}
fn regions_on(told: Option<&str>, range: Option<u32>) -> Regions {
RS
yml=.github/workflows/candidate.yml
sed 's/^\( *part: \[.*\), range\]$/\1]/' $yml > "$d/without.yml"
expect off 0 'regions are off' rg regions "$d/off.rs" "$d/without.yml"
expect on-without-the-group 1 "doesn't have 'range' among its parts" rg regions "$d/on.rs" "$d/without.yml"
expect on-with-the-group 0 'requires the games' rg regions "$d/on.rs" $yml
sed 's/^        _ => {}$/        _ => pe_app::genesis::set_parts_only(),/' "$d/off.rs" > "$d/default-on.rs"
expect on-by-default 1 "doesn't say clearly" rg regions "$d/default-on.rs" $yml
sed 's/match regions/match told/' "$d/off.rs" > "$d/renamed.rs"
expect line-renamed 1 "doesn't say clearly" rg regions "$d/renamed.rs" $yml
printf 'fn main() {}\n' > "$d/nothing.rs"
expect nothing-there 1 "doesn't say clearly" rg regions "$d/nothing.rs" $yml
cat "$d/off.rs" "$d/on.rs" > "$d/both.rs"
expect both 1 "doesn't say clearly" rg regions "$d/both.rs" $yml
expect no-file 2 'no file' rg regions "$d/missing.rs" $yml

[ $bad = 0 ] && echo "test_range_games: PASS, $n cases"
exit $bad
