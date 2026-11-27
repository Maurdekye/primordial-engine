"""Fetches a platform's run-time libraries and notices (scripts/release/deps.txt), checking every SHA-256.

usage: python -I scripts/release/fetch_deps.py <platform> <out dir> [--cache <dir>]
       python -I scripts/release/fetch_deps.py --source <name> <out dir> [--cache <dir>]
  <platform>  windows-x64 or linux-x64: that platform's kit files.
  --source    one source as it is downloaded (e.g. a tarball something is built from), under its URL's name.
  --cache     keep the downloads here and reuse one whose SHA-256 matches (default: <out dir>/.downloads).
Prints each file it wrote with its SHA-256, and, last, the files as one space-separated line (for PE_KIT_EXTRA).
Exit 0 when every file is written and matches, 1 on a mismatch, 2 on any other error. Nothing unchecked is left
in <out dir>: a file is written only after its bytes matched.
"""
import hashlib
import io
import os
import sys
import urllib.request
import zipfile

DEPS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "deps.txt")


def die(msg, code=2):
    print(f"fetch_deps: {msg}", file=sys.stderr)
    sys.exit(code)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_deps():
    sources, files = {}, []
    for n, line in enumerate(open(DEPS, encoding="utf-8").read().splitlines(), 1):
        f = line.split()
        if not f or f[0].startswith("#"):
            continue
        if f[0] == "source" and len(f) == 4:
            sources[f[1]] = (f[2], f[3])
        elif f[0] == "file" and len(f) == 5:
            files.append(tuple(f[1:]))
        else:
            die(f"deps.txt line {n}: {line}")
    for _, src, _, _ in files:
        if src not in sources:
            die(f"deps.txt names an unknown source {src}")
    return sources, files


def download(name, url, want, cache):
    path = os.path.join(cache, f"{name}-{want[:16]}")
    if os.path.isfile(path):
        data = open(path, "rb").read()
        if sha(data) == want:
            return data
    if not url.startswith("https://"):
        die(f"{name}: only https downloads ({url})")
    req = urllib.request.Request(url, headers={"User-Agent": "release-fetch"})
    with urllib.request.urlopen(req, timeout=300) as r:
        data = r.read()
    got = sha(data)
    if got != want:
        die(f"{name}: {url} has SHA-256 {got}, not the pinned {want}", 1)
    os.makedirs(cache, exist_ok=True)
    with open(path + ".part", "wb") as f:
        f.write(data)
    os.replace(path + ".part", path)
    return data


def main():
    args = sys.argv[1:]
    cache = None
    if "--cache" in args:
        i = args.index("--cache")
        cache = args[i + 1] if i + 1 < len(args) else die("--cache needs a folder")
        del args[i:i + 2]
    source = None
    if args[:1] == ["--source"]:
        source = args[1] if len(args) > 1 else die("--source needs a name")
        args = args[2:]
    if len(args) != (1 if source else 2):
        die("usage: fetch_deps.py <platform> <out dir> | --source <name> <out dir>  [--cache <dir>]")
    platform, out = (None, args[0]) if source else args
    cache = cache or os.path.join(out, ".downloads")
    sources, files = read_deps()
    if source:
        if source not in sources:
            die(f"deps.txt has no source {source}")
        url, want = sources[source]
        data = download(source, url, want, cache)
        path = os.path.join(out, url.rsplit("/", 1)[1])
        os.makedirs(out, exist_ok=True)
        with open(path, "wb") as f:
            f.write(data)
        print(f"{want}  {os.path.basename(path)}")
        print(path.replace(os.sep, "/"))
        return
    mine = [f for f in files if f[0] == platform]
    if not mine:
        die(f"deps.txt has no file for {platform}")
    os.makedirs(out, exist_ok=True)
    got, written = {}, []
    for _, src, member, want in mine:
        if src not in got:
            got[src] = download(src, *sources[src], cache)
        if member == ".":
            data, name = got[src], sources[src][0].rsplit("/", 1)[1]
        else:
            try:
                data = zipfile.ZipFile(io.BytesIO(got[src])).read(member)
            except KeyError:
                die(f"{src} has no {member}")
            name = member.rsplit("/", 1)[1]
        if sha(data) != want:
            die(f"{src}:{member} has SHA-256 {sha(data)}, not the pinned {want}", 1)
        path = os.path.join(out, name)
        if path in written:
            die(f"two files of {platform} are both named {name}")
        with open(path, "wb") as f:
            f.write(data)
        written.append(path)
        print(f"{want}  {name}")
    print(" ".join(p.replace(os.sep, "/") for p in written))


if __name__ == "__main__":
    main()
