#!/usr/bin/env bash
# Publishes a staged release (scripts/release/stage.py's output) as a GitHub Release. It runs as a DRY RUN unless
# --publish is given: the dry run checks everything and changes nothing on GitHub (its gh calls only read).
#
# usage: bash scripts/release/release.sh <staged dir> --repo <owner/name> --tag <vX.Y.Z> --target <public sha>
#          --title <text> --notes <file> [--prerelease] [--terms <file>] [--allow <file>] [--publish]
#   <staged dir>  holds SHA256SUMS and the archives it lists.
#   --target      the commit on the PUBLIC repository that the tag names, on its main or on the version's own branch
#                 release/<tag> (the publishing step rewrites SHAs, so it is not the local commit: find it by tree and
#                 message).
#   --terms/--allow  for scripts/release/assetscan.py (default: $PE_PUBLISH_TERMS, else scripts/publish_terms.local).
#
# Checks, in order, all of which must pass before anything is created:
#   1. every archive matches SHA256SUMS;
#   2. assetscan.py passes over every file in every archive;
#   3. gitleaks (when installed) finds nothing in the unpacked archives;
#   4. <target> is on the public repository's main or on release/<tag>, and neither the release nor the tag exists yet;
#   5. the kits were built from <target>: build-id.txt (the kits' first line, "... (commit <12 hex>)") names it.
# With --publish it then creates the release as a DRAFT, downloads its assets again and compares them byte for byte
# with the staged ones, and only then publishes it. A failed comparison leaves the draft for a person to inspect.
set -euo pipefail
die() { echo "release: $*" >&2; exit 2; }

dir= repo= tag= target= title= notes= pre= publish= scan=()
while [ $# -gt 0 ]; do
  case $1 in
    --repo) repo=${2:?}; shift 2 ;;
    --tag) tag=${2:?}; shift 2 ;;
    --target) target=${2:?}; shift 2 ;;
    --title) title=${2:?}; shift 2 ;;
    --notes) notes=${2:?}; shift 2 ;;
    --terms|--allow) scan+=("$1" "${2:?}"); shift 2 ;;
    --prerelease) pre=--prerelease; shift ;;
    --publish) publish=1; shift ;;
    -*) die "unknown option $1" ;;
    *) [ -z "$dir" ] || die "one staged dir only"; dir=$1; shift ;;
  esac
done
for v in dir repo tag target title notes; do [ -n "${!v}" ] || die "--$v is required (see the usage at the top)"; done
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "the tag $tag isn't vX.Y.Z"
[[ $target =~ ^[0-9a-f]{40}$ ]] || die "--target must be a full 40-digit sha"
[ -f "$notes" ] || die "no notes file $notes"
here=$(cd "$(dirname "$0")" && pwd)
notes=$(cd "$(dirname "$notes")" && pwd)/$(basename "$notes")
cd "$dir"
[ -f SHA256SUMS ] || die "$dir has no SHA256SUMS"
mapfile -t assets < <(awk '{print $2}' SHA256SUMS)
[ ${#assets[@]} -gt 0 ] || die "SHA256SUMS lists nothing"
assets+=(SHA256SUMS)
# The tag goes on the commit the kits were built from, never on another (the workflow writes build-id.txt).
[ -f build-id.txt ] || die "$dir has no build-id.txt (the release workflow's staged output has one)"
built=$(tr -d '\r' < build-id.txt | sed -n 's/^pe-app .* (commit \([0-9a-f]\{12\}\))$/\1/p')
[ -n "$built" ] || die "build-id.txt names no commit: $(head -c 200 build-id.txt)"
[ "$built" = "${target:0:12}" ] || die "the kits were built from $built, not from --target $target"

echo "== 1. checksums"
sha256sum -c SHA256SUMS
echo "== 2. asset scan"
# The kits' toolchain/ files that are rust-lang's own bytes, as this checkout's list gives them (a list that doesn't
# match the kits exempts nothing, so the scan fails rather than passes).
up="$here/../friend-kit/toolchain.sha256"
[ -f "$up" ] && scan+=(--upstream "$up")
# The run-time libraries and notices with their makers' own bytes, as deps.txt pins them.
[ -f "$here/deps.txt" ] && scan+=(--deps "$here/deps.txt")
# The reviewed public stems (e-mail check only); the private --allow file, if given, still applies too.
[ -f "$here/assetscan-public.txt" ] && scan+=(--public "$here/assetscan-public.txt")
python -I "$here/assetscan.py" ${scan[@]+"${scan[@]}"} "${assets[@]:0:${#assets[@]}-1}" | grep -v '^      ' || die "the asset scan failed"
echo "== 3. gitleaks"
# As scripts/gate.sh finds it: PE_GITLEAKS, then the main checkout's .tools (scripts/install_gitleaks.sh), then PATH.
gl=${PE_GITLEAKS:-}
if [ -z "$gl" ]; then
  main=$(dirname "$(git -C "$here" rev-parse --path-format=absolute --git-common-dir)")
  for f in "$main"/.tools/gitleaks-*/gitleaks.exe "$main"/.tools/gitleaks-*/gitleaks; do [ -x "$f" ] && gl=$f; done
fi
[ -n "$gl" ] || gl=$(command -v gitleaks || true)
[ -n "$gl" ] || die "no gitleaks: run scripts/install_gitleaks.sh, or set PE_GITLEAKS"
u=$(mktemp -d); trap 'rm -rf "$u"' EXIT
for a in "${assets[@]}"; do
  case $a in
    *.tar.gz) tar -xzf "$a" -C "$u" ;;
    *.zip) python -I -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$a" "$u" ;;
  esac
done
"$gl" dir --no-banner --redact "$u" || die "gitleaks found something in the unpacked archives"
echo "== 4. GitHub (read-only)"
[ "$(gh api "repos/$repo/commits/$target" --jq .sha)" = "$target" ] || die "$target isn't on $repo"
on= said=
for b in main "release/$tag"; do
  # compare's status is about the branch, seen from the target. A branch that doesn't exist is no answer.
  st=$(gh api "repos/$repo/compare/$target...$b" --jq .status 2> /dev/null) || st="no such branch"
  if [[ $st == ahead || $st == identical ]]; then on=$b; break; fi
  said="$said $b: $st;"
done
[ -n "$on" ] || die "$target is on neither $repo's main nor its release/$tag (compare:$said)"
! gh release view "$tag" -R "$repo" > /dev/null 2>&1 || die "the release $tag already exists"
! gh api "repos/$repo/git/refs/tags/$tag" > /dev/null 2>&1 || die "the tag $tag already exists"

cmd=(gh release create "$tag" -R "$repo" --target "$target" --title "$title" --notes-file "$notes" --draft ${pre:+"$pre"}
     "${assets[@]}")
echo "checks ok: ${#assets[@]} assets match SHA256SUMS and pass the scans; $target is on $repo's $on; no $tag yet."
echo "would run: ${cmd[*]}"
[ -n "$publish" ] || { echo "DRY RUN: nothing was created."; exit 0; }

"${cmd[@]}"
d=$(mktemp -d)
gh release download "$tag" -R "$repo" -D "$d"
for a in "${assets[@]}"; do
  cmp "$a" "$d/$a" || die "the draft's $a differs from the staged one: the draft is left for inspection"
done
echo "the draft's assets match the staged files byte for byte"
gh release edit "$tag" -R "$repo" --draft=false
echo "published $tag"
