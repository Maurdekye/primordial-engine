"""Writes a release's THIRD-PARTY-NOTICES.md and a licence audit, from cargo metadata.

The crates listed are pe-app's normal dependencies (not build or dev ones) on every target given, with the given
features. Each gets its manifest's licence expression and the licence, notice, copyright and authors files it
ships. A crate that ships none is listed with its authors, and the file ends with the standard texts
(scripts/release/notices-extra.md, which also holds what cargo doesn't see: the embedded font and the libraries
the kits load at run time).

Our own crates are covered by the repository's LICENSE-MIT and LICENSE-APACHE and are not listed, except a fork
of a third-party crate (a crate folder with a FORK.md).

usage, from a checkout (it runs cargo metadata, which needs no build):
  python -I scripts/release/notices.py <out.md> <audit.txt> [--features <list>] [--with <name>]...
        [--target <triple>]... [--metadata <json>]...
  --features   cargo features, as `cargo metadata --features` takes them (e.g. pe-app/steam-audio-trial).
  --with       turn on a notices-extra.md section {{if:<name>}} (steam-audio, libopus).
  --target     a target triple (default: x86_64-pc-windows-msvc and x86_64-unknown-linux-gnu).
  --metadata   read cargo metadata JSON from this file instead of running cargo (one per target; for tests).
Exit 0 when every licence is on the permissive list below, 1 when the audit flags a licence (the notices are
still written), 2 on an error. A crate without a licence file is listed in the audit but is not a failure.
"""
import glob
import json
import os
import re
import subprocess
import sys
from collections import Counter

PERMISSIVE = re.compile(
    r"^(MIT|MIT-0|Apache-2\.0|Apache-2\.0 WITH LLVM-exception|BSD-2-Clause|BSD-3-Clause|ISC|Zlib|Unicode-3\.0|"
    r"Unicode-DFS-2016|0BSD|BSL-1\.0|CC0-1\.0|Unlicense|MPL-2\.0|OFL-1\.1|NCSA|CDLA-Permissive-2\.0)$")
LICENCE_FILE = re.compile(r"(?i)(licen[cs]e|copying|notice|copyright|authors)")
DEFAULT_TARGETS = ["x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"]


def die(msg):
    print(f"notices: {msg}", file=sys.stderr)
    sys.exit(2)


def metadata(target, features):
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
    if features:
        cmd += ["--features", features]
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8")
    if r.returncode:
        die(f"{' '.join(cmd)} failed:\n{r.stderr[-2000:]}")
    return json.loads(r.stdout)


def shipped(meta):
    """pe-app and every package it reaches through normal dependencies."""
    byid = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    roots = [p["id"] for p in meta["packages"] if p["name"] == "pe-app" and p["source"] is None]
    if len(roots) != 1:
        die("cargo metadata names no single pe-app")
    seen, todo = set(), roots
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for dep in nodes[i]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    return [byid[i] for i in seen]


def permissive(expr):
    def term(t):
        return bool(PERMISSIVE.match(t.strip("() ")))
    alternatives = re.split(r"\s+OR\s+", expr.replace("/", " OR "))
    return any(all(term(t) for t in re.split(r"\s+AND\s+", a)) for a in alternatives)


def extra_text(path, names):
    """notices-extra.md with {{file:<path>}} included and {{if:<name>}} ... {{end}} kept only for given names."""
    text = open(path, encoding="utf-8").read()

    def cond(m):
        return m.group(2) if m.group(1) in names else ""
    text = re.sub(r"\{\{if:([\w-]+)\}\}\n(.*?)\{\{end\}\}\n", cond, text, flags=re.S)

    def include(m):
        try:
            return open(m.group(1), encoding="utf-8").read().strip("\n")
        except OSError as e:
            die(f"notices-extra.md includes {m.group(1)}: {e}")
    text = re.sub(r"\{\{file:([^}]+)\}\}", include, text)
    if "{{" in text:
        die("notices-extra.md has a directive this script doesn't know")
    return text


def main():
    args = sys.argv[1:]
    if len(args) < 2:
        die("usage: notices.py <out.md> <audit.txt> [--features <list>] [--with <name>]... [--target <triple>]...")
    out, audit = args[0], args[1]
    features, names, targets, files = "", set(), [], []
    rest = args[2:]
    while rest:
        flag = rest.pop(0)
        if not rest:
            die(f"{flag} needs a value")
        value = rest.pop(0)
        if flag == "--features":
            features = value
        elif flag == "--with":
            names.add(value)
        elif flag == "--target":
            targets.append(value)
        elif flag == "--metadata":
            files.append(value)
        else:
            die(f"unknown option {flag}")
    top = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True)
    if top.returncode:
        die("not inside a git checkout")
    os.chdir(top.stdout.strip())

    metas = [json.load(open(f, encoding="utf-8")) for f in files] or \
        [metadata(t, features) for t in (targets or DEFAULT_TARGETS)]
    pkgs = {}
    for meta in metas:
        for p in shipped(meta):
            pkgs[(p["name"], p["version"])] = p

    flags, no_file, counts = [], [], Counter()
    lines = ["# Third-party notices", "",
             "pe-app links the Rust crates below. Each is listed with its licence as its",
             "manifest declares it, followed by the licence and notice files the crate ships.", ""]
    for (name, version), p in sorted(pkgs.items()):
        expr = p.get("license") or ("file: " + p["license_file"] if p.get("license_file") else "NONE")
        counts[expr] += 1
        if not permissive(expr):
            flags.append(f"{name} {version}: {expr}")
        folder = os.path.dirname(p["manifest_path"])
        if p["source"] is None and not os.path.exists(os.path.join(folder, "FORK.md")):
            continue
        found = sorted(f for f in glob.glob(os.path.join(folder, "*"))
                       if os.path.isfile(f) and LICENCE_FILE.match(os.path.basename(f)))
        lines += [f"## {name} {version}", "", f"Licence: {expr}", f"Source: {p.get('repository') or 'crates.io'}", ""]
        if not found:
            no_file.append(f"{name} {version}")
            authors = ", ".join(p.get("authors") or []) or "see source"
            lines += [f"Authors: {authors}. The crate ships no licence file; the standard text of its licence is "
                      "at the end of this file.", ""]
        for f in found:
            body = open(f, encoding="utf-8", errors="replace").read().strip()
            lines += [f"### {os.path.basename(f)}", "", "```", body, "```", ""]
    lines.append(extra_text("scripts/release/notices-extra.md", names))
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines).rstrip("\n") + "\n")

    own = sum(1 for p in pkgs.values() if p["source"] is None)
    with open(audit, "w", encoding="utf-8", newline="\n") as a:
        a.write(f"packages {len(pkgs)} (own {own}, third-party {len(pkgs) - own})\n")
        a.write(f"features {features or '(default)'}; sections {', '.join(sorted(names)) or '(none)'}\n")
        for expr, n in counts.most_common():
            a.write(f"{n:4} {expr}\n")
        a.write(f"NOT PERMISSIVE ({len(flags)}):\n" + "".join(f"  {x}\n" for x in flags))
        a.write(f"NO LICENCE FILE ({len(no_file)}, standard text used):\n" + "".join(f"  {x}\n" for x in no_file))
    print(f"notices: {len(pkgs)} packages, {len(flags)} flagged, {len(no_file)} without a licence file")
    sys.exit(1 if flags else 0)


if __name__ == "__main__":
    main()
