# Release tooling

A public release is built from one commit of main, in four steps. The Release appears only in the last one,
and the last one runs only on the user's go.

If a fault is found after main has gone on, the fix goes on a branch of its own, `release/v<x.y.z>`, on top of the
commit the release was cut from. The workflow and `release.sh` take a commit of that branch as they take one of main.
The same fix also lands on main.

Steps 1 to 3 run in the `release` workflow (`.github/workflows/release.yml`, started by hand with the commit
and the version) on GitHub's hosted runners, so the binaries name only the runners' folders. It builds,
smoke-checks (pe-app headless for five seconds; both kits must print the same build id), stages and scans, and
keeps the result as the workflow artifact `release-v<x.y.z>`. Its token only reads: it creates no tag, release
or draft. But the repository is public, so the run's logs and artifacts can be seen and downloaded by any
signed-in GitHub user while they last: each kit is scanned (`assetscan.py --no-terms` and gitleaks) before it is
uploaded, and every artifact is kept for 1 day only. Step 4 runs on the publisher's
machine, on the downloaded artifact, and scans again with the local term file.

1. **Kits.** `scripts/friend-kit/build-windows.sh` and `build-linux.sh` build the Windows and Linux kits from
   the commit, with the release's features (`scripts/friend-kit/features.txt`) and the run-time libraries the
   features need. `fetch_deps.py` fetches those from their makers' releases (`deps.txt`) and checks each file's
   SHA-256.
2. **Notices.** `python -I scripts/release/notices.py <out.md> <audit.txt> --features <list> [--with <name>]...`
   writes THIRD-PARTY-NOTICES.md from cargo metadata, for pe-app's normal dependencies on Windows and Linux x64,
   plus `notices-extra.md` (the embedded font, the C library in the Linux `pe-shader-read`, the run-time libraries,
   the standard licence texts). It exits 1 when a licence isn't on its permissive list.
3. **Stage.** `python -I scripts/release/stage.py --version <x.y.z> --commit <sha> --notices <md> --out <dir>
   --linux <kit .tar.gz> --windows <kit folder>` writes `primordial-engine-v<x.y.z>-{linux,windows}-x64`
   archives with the kits' files unchanged plus the licences and notices, SHA256SUMS and contents.txt. The
   archives are reproducible from the same inputs.
4. **Publish.** `bash scripts/release/release.sh <dir> --repo <owner/name> --tag v<x.y.z> --target <public sha>
   --title <text> --notes <file> [--prerelease]` checks the checksums, runs `assetscan.py` and gitleaks over
   every file in the archives, and checks the tag and the public commit, which must be the commit the kits were
   built from (`build-id.txt`). It is a dry run unless `--publish`
   is given: then it creates a draft, downloads it again, compares it byte for byte, and publishes it.

`assetscan.py` refuses the publication terms (the local term file of `scripts/publish_check.sh`), real user
profile paths, mail ids, e-mail addresses outside the licence files, and tailnet addresses. It reports the
absolute build paths a binary keeps for a person to read. Its `--allow` file accepts hits found to be harmless
(a third-party author's address, a byte run in a binary). Like the term file, it stays out of the repository,
and so does the scan's output. A term of at most three letters that is only the distance of a call or an address
load in x86-64 machine code doesn't stop it: a NOTE counts these per file, and far more than a handful is worth a look.

Each kit carries the build service's Rust toolchain (`toolchain/`) and pe-sdk, so scripted worlds open and join
(`scripts/friend-kit/kit_toolchain.py`). `scripts/friend-kit/toolchain.sha256` lists the toolchain's files as rustup
installed them; the kit refuses a copy that differs, and `assetscan.py --upstream` skips the terms and the e-mail,
profile and tailnet checks only for files with exactly those bytes (cargo names crate authors, std's docs name
`/home/xyz`, and the licence pages name many people). `assetscan.py --deps scripts/release/deps.txt` does the same
for the run-time libraries and notices fetched from their makers' releases, by name and SHA-256: Valve's
`libphonon.so` holds byte runs that read as an e-mail address or a term. Bytes identical to a maker's public release
can't carry anything of ours. The mail-id check still runs on them, and their term matches are counted per file in
a NOTE (a tripwire, without tokens). What we build or generate (pe-app, libopus, `THIRD-PARTY-NOTICES.md`) is never
pinned and stays fully checked; its harmless hits go in the local `--allow` file. The two pin lists are part of the
publication guard: a change to either gets the review a scan change gets, and the landing gate names it.
