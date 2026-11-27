# Release tooling

A public release is built from one commit of main, in four steps. Nothing reaches GitHub before the last one,
and the last one runs only on the user's go.

1. **Kits.** `scripts/friend-kit/build-windows.sh` and `build-linux.sh` build the Windows and Linux kits from
   the commit, with the release's features (`scripts/friend-kit/features.txt`) and the run-time libraries the
   features need.
2. **Notices.** `python -I scripts/release/notices.py <out.md> <audit.txt> --features <list> [--with <name>]...`
   writes THIRD-PARTY-NOTICES.md from cargo metadata, for pe-app's normal dependencies on Windows and Linux x64,
   plus `notices-extra.md` (the embedded font, the run-time libraries, the standard licence texts). It exits 1
   when a licence isn't on its permissive list.
3. **Stage.** `python -I scripts/release/stage.py --version <x.y.z> --commit <sha> --notices <md> --out <dir>
   --linux <kit .tar.gz> --windows <kit folder>` writes `primordial-engine-v<x.y.z>-{linux,windows}-x64`
   archives with the kits' files unchanged plus the licences and notices, SHA256SUMS and contents.txt. The
   archives are reproducible from the same inputs.
4. **Publish.** `bash scripts/release/release.sh <dir> --repo <owner/name> --tag v<x.y.z> --target <public sha>
   --title <text> --notes <file> [--prerelease]` checks the checksums, runs `assetscan.py` and gitleaks over
   every file in the archives, and checks the tag and the public commit. It is a dry run unless `--publish`
   is given: then it creates a draft, downloads it again, compares it byte for byte, and publishes it.

`assetscan.py` refuses the publication terms (the local term file of `scripts/publish_check.sh`), real user
profile paths, mail ids, e-mail addresses outside the licence files, and tailnet addresses. It reports the
absolute build paths a binary keeps for a person to read. Its `--allow` file accepts hits found to be harmless
(a third-party author's address, a byte run in a binary). Like the term file, it stays out of the repository,
and so does the scan's output.
