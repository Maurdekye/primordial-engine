#!/usr/bin/env bash
# Self-test of scripts/known_red.py. It runs no cargo.
#   bash scripts/test_known_red.sh
set -u
cd "$(dirname "$0")/.."
# On Windows `python3` can be a stub that only opens the store.
py=python3; "$py" -c "" 2> /dev/null || py=python; "$py" -c "" || { echo "error: no python"; exit 2; }
d=$(mktemp -d) || exit 2
trap 'rm -rf "$d"' EXIT
bad=0 n=0
expect() {  # name, exit code, a regex its output has, then the command
  local name=$1 want=$2 re=$3 got rc; shift 3
  got=$("$@" 2>&1); rc=$?; n=$((n + 1))
  if [ $rc = "$want" ] && printf '%s\n' "$got" | grep -qE -- "$re"; then return; fi
  echo "FAIL $name: exit $rc, not $want, or no line like /$re/ in:"; printf '%s\n' "$got" | sed 's/^/  /'; bad=1
}
kr() { PE_KNOWN_RED_CRATES=$d "$py" -I scripts/known_red.py "$@"; }
real() { "$py" -I scripts/known_red.py "$@"; }
crate() { mkdir -p "$d/one/src"; cat > "$d/one/src/lib.rs"; }

# The repository's own marks.
expect ours 0 '' real list
crate <<'RS'
#[ignore = "known red: a limit isn't met (39 s, 30 allowed). No longer checked: that a place comes back. Covered by: nobody."]
#[test]
fn a_place_comes_back() {}

    /// Something else.
    #[test]
    #[ignore = "known red: a real fault (two worlds). No longer checked: that both have \
                the same. Covered by: another_test."]
    // #[cfg_attr(debug_assertions, ignore = "release only: minutes")]
    #[should_panic(expected = "a[0]")]
    fn both_have_the_same() {}

#[test]
#[ignore = "takes minutes"]
fn slow() {}
RS
expect names 0 '^both_have_the_same$' kr names one
expect names-count 0 '^2$' bash -c "PE_KNOWN_RED_CRATES='$d' '$py' -I scripts/known_red.py names one | wc -l | tr -d ' '"
expect no-slow 0 '^0$' bash -c "PE_KNOWN_RED_CRATES='$d' '$py' -I scripts/known_red.py names one | grep -c slow; true"
expect joined-lines 0 'that both have the same\. Covered by: another_test\.$' kr list one
printf 'm::a_place_comes_back\r\nboth_have_the_same\r\nslow\r\n' > "$d/tests"
expect known 0 'each of the 2 tests' kr known one "$d/tests"
printf 'm::a_place_comes_back\nslow\n' > "$d/gone"
expect gone 1 'has 0 tests named both_have_the_same' kr known one "$d/gone"
printf 'm::a_place_comes_back\nn::a_place_comes_back\nboth_have_the_same\n' > "$d/two"
expect two-of-a-name 1 'has 2 tests named a_place_comes_back' kr known one "$d/two"
printf 'm::a_place_comes_back\nm::a_place_comes_back_late\nboth_have_the_same\n' > "$d/longer"
expect part-of-another-name 1 'would leave out m::a_place_comes_back_late as well' kr known one "$d/longer"
: > "$d/none"
expect no-tests 2 'no list of tests' kr known one "$d/none"
expect no-crate 2 'no crate at' kr names two

crate <<< '#[ignore = "known red: it fails. No longer checked: all. Covered by: nobody."]
fn a() {}'
expect other-kind 1 "the reason isn't" kr names one
crate <<< '#[ignore = "known red: a real fault. Covered by: nobody."]
fn a() {}'
expect half-a-reason 1 "the reason isn't" kr names one
crate <<< '#[cfg_attr(debug_assertions, ignore = "known red: a real fault. No longer checked: all. Covered by: nobody.")]
fn a() {}'
expect in-a-cfg 1 'has to be the whole attribute' kr names one
crate <<< '#[cfg_attr(
    debug_assertions,
    ignore = "known red: a real fault. No longer checked: all. Covered by: nobody."
)]
fn a() {}'
expect in-a-cfg-over-lines 1 'has to be the whole attribute' kr names one
crate <<< '#[ignore = "known red: a real fault. No longer checked: all. Covered by: nobody."]
struct A;'
expect no-test-follows 1 'no test follows' kr names one
crate <<< '        #[ignore = "known red: a real fault. No longer checked: all. Covered by: nobody."]
        #[test]
        // One line of a comment, and
        // another one.
        unsafe fn a() {}'
expect no-test-follows-soon 1 'no test follows' timeout 20 env PE_KNOWN_RED_CRATES="$d" "$py" -I scripts/known_red.py names one
crate <<< '#[ignore = "known red: a real fault. No longer checked: all. Covered by: nobody."]
fn a() {}
#[ignore = "known red: a real fault. No longer checked: all. Covered by: nobody."]
fn a() {}'
expect marked-twice 1 'a is marked twice' kr names one
crate <<< 'fn a() {}'
expect none-marked 0 '^$' kr names one

[ $bad = 0 ] && echo "test_known_red: PASS, $n cases"
exit $bad
