"""Scans a release's archives, every file inside them, for what must not be published.

It FAILS on (all but the mail ids skip a maker's pinned bytes, --upstream and --deps):
  - the publication terms (scripts/publish_check.sh's term file: names of people and machines, network
    addresses, workspace paths; the list itself is local and never in the repository);
  - a user profile path (C:\\Users\\<name>, /c/Users/<name>, /home/<name>, /Users/<name>) naming a real user;
  - a mail id of the team's (m and 12 hex digits, standing alone);
  - an e-mail address outside the licence and notice files (where crate authors' addresses belong);
  - a tailnet address (the shared address space of RFC 6598) or a .ts.net name.
A word term of at most three letters turns up by chance in every build's machine code, as the distance of a call or
of an address load. Such a match doesn't fail when all of this holds (`chance_in_code`), and a NOTE counts it:
  - it lies in the code of an x86-64 program (ELF or PE), in a readable run of at most 5 bytes;
  - its letters lie within the 4-byte distance of a call (e8, ff 15) or of an address load (48|4c 8d, rip-relative);
  - that distance leads, for e8, into the program's code, for ff 15 into its table of imported addresses, and for an
    address load into any of its sections. A matching byte in front can be chance; a target that fits as well hardly is.
It NOTES, without failing, the absolute build paths a binary keeps (a drive path, /mnt/<drive>, /var/tmp): cargo
records the crate folders it compiled, and a review reads them to confirm they name nothing private.

usage: python -I scripts/release/assetscan.py [--terms <file>] [--no-terms] [--allow <file>] [--upstream <file>]
       [--deps <file>] [--public <file>] <archive>...
  --terms    the term file (default: $PE_PUBLISH_TERMS, else scripts/publish_terms.local).
  --no-terms run without one (a machine with no local term file); the scan says so.
  --allow    hits to accept, one per line, # comments: each the token a FAIL line shows (the match with the
             printable, non-space bytes around it), such as a third-party author's address or a byte run in a
             binary that only looks like a term. Keep it beside the term file, out of the repository. A line
             `<file>\t<count>\t<token>` (tab-separated; <file> is its path in the kit below the top folder) allows the
             token only in that file and only exactly <count> times, as the FAIL line's xN gives it: use it for a token
             that is also a name a term guards (a crate author's first name), so it stays refused everywhere else.
  --upstream the pinned Rust toolchain's file list (scripts/friend-kit/toolchain.sha256). A file under a kit's
             toolchain/ whose sha256 that list gives for its path is rust-lang's own published bytes: its e-mail,
             user profile and tailnet matches are the toolchain's (crate authors in cargo, std's doc examples such as
             /home/xyz and an example of the shared address range), so those checks skip it. Its term matches (other
             people's addresses in the licence pages, byte runs in the libraries) don't fail either: bytes identical to
             a maker's public release can't carry anything of ours. They are counted per file in a NOTE, a tripwire
             without tokens. The mail ids are still checked.
  --deps     scripts/release/deps.txt, the run-time libraries and notices a kit carries from their makers' releases.
             A file whose name and sha256 a `file` line gives (such as Valve's libphonon.so, where a byte run reads as
             an e-mail address) is treated as --upstream treats the toolchain's. Nothing we build or generate is ever
             pinned (pe-app, libopus, THIRD-PARTY-NOTICES.md): those stay fully checked. The two pin lists are part of
             the publication guard, and a change to either gets a scan change's review (the gate flags them).
  --public   scripts/release/assetscan-public.txt: public stems (each holding '@') that are not ours to hide, each
             with its reason, such as a font designer's address inside an embedded font, or pe-api's component
             names (`Transform@engine`). An e-mail match that starts with one is allowed (a stem written with a
             leading dot may also follow a dot inside the match; one written `?@...` allows any local part of at
             most 7 bytes, the end of a number that the linker put before one of our own markers); the stems
             apply to the e-mail check only, never to the terms, mail ids, profile paths or tailnet addresses.
             Unlike --allow, the list is in the repository, so it names nothing private, and its tokens hold no term.
A FAIL line shows the token, term matches included, so the output is for the local review only; never paste it
into anything public. The release workflow runs it with --no-terms in a public log: there a FAIL line can show
only what the archive it scanned already holds, and the failure stops the run before that archive is uploaded.
Exit 0 when nothing fails, 1 when something does, 2 on an error.
"""
import hashlib
import os
import re
import struct
import sys
import tarfile
import zipfile
from collections import Counter, defaultdict

GENERIC_USERS = {"public", "default", "default user", "all users", "<user>", "user", "username", "runner",
                 "runneradmin", "x", "you", "me", "bob", "alice"}
PROFILE = re.compile(rb"(?i)(?:(?<![A-Za-z0-9])[a-z]:[\\/]+users|/c/users|(?<![A-Za-z0-9])/home|"
                     rb"(?<![A-Za-z0-9])/Users)[\\/]+([A-Za-z0-9_.<> -]{1,40}?)(?=[\\/\x00\"' ]|$)")
FAILS = {
    "mail id": re.compile(rb"(?<![0-9A-Za-z_])m[0-9a-f]{12}(?![0-9A-Za-z_])"),
    "e-mail": re.compile(rb"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"),
    "tailnet address": re.compile(rb"(?<![0-9.])100\.(?:6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]{1,3}\.[0-9]{1,3}(?![0-9])"),
    "tailnet name": re.compile(rb"(?i)\.ts\.net\b"),
}
NOTES = {
    "drive path": re.compile(rb"(?<![A-Za-z0-9])[A-Za-z]:[\\/]+[A-Za-z0-9_.-]+(?:[\\/]+[A-Za-z0-9_.-]+){0,3}"),
    "/mnt path": re.compile(rb"/mnt/[a-z]/[A-Za-z0-9_./-]{0,60}"),
    "/var/tmp path": re.compile(rb"/var/tmp/[A-Za-z0-9_./-]{0,60}"),
}
# Files where crate and library authors' addresses are expected.
LICENCE_FILE = re.compile(r"(?i)^(THIRD-PARTY-NOTICES\.md|THIRDPARTY\.md|LICENSE[^/]*|COPYING[^/]*|NOTICE[^/]*)$")
BOUNDS = {"word": (rb"(?<![A-Za-z0-9_])", rb"(?![A-Za-z0-9_])"), "start": (rb"(?<![A-Za-z])", b"")}


def die(msg):
    print(f"assetscan: {msg}", file=sys.stderr)
    sys.exit(2)


def token(data, m):
    """The match with the printable, non-space bytes around it (at most 80 on each side): what a hit is reported
    and allowed by."""
    a, b = m.start(), m.end()
    while a > 0 and m.start() - a < 80 and 0x21 <= data[a - 1] <= 0x7e:
        a -= 1
    while b < len(data) and b - m.end() < 80 and 0x21 <= data[b] <= 0x7e:
        b += 1
    return data[a:b]


def show(text):
    return repr(text.decode("utf-8", "replace"))


def sections(data):
    """An x86-64 program's sections: (name, file from, file to, address, size in memory, is code). Empty for any other
    file, and for one whose headers don't read."""
    try:
        if data[:5] == b"\x7fELF\x02" and struct.unpack_from("<H", data, 18)[0] == 62:
            at, = struct.unpack_from("<Q", data, 0x28)
            size, n, names = struct.unpack_from("<HHH", data, 0x3A)
            rows = [struct.unpack_from("<IIQQQQ", data, at + i * size) for i in range(n)]
            text = rows[names][4]
            # Only what is loaded (flag 2); type 8 has no bytes in the file.
            return [(data[text + r[0]:data.index(0, text + r[0])].decode(), r[4], r[4] + (0 if r[1] == 8 else r[5]),
                     r[3], r[5], bool(r[2] & 4)) for r in rows if r[2] & 2]
        if data[:2] == b"MZ":
            pe, = struct.unpack_from("<I", data, 0x3C)
            machine, n = struct.unpack_from("<HH", data, pe + 4)
            if data[pe:pe + 4] != b"PE\0\0" or machine != 0x8664:
                return []
            at, out = pe + 24 + struct.unpack_from("<H", data, pe + 20)[0], []
            for s in range(at, at + 40 * n, 40):
                size, va, raw, start = struct.unpack_from("<IIII", data, s + 8)
                flags, = struct.unpack_from("<I", data, s + 36)
                out.append((data[s:s + 8].rstrip(b"\0").decode(), start, start + raw, va, max(size, raw), bool(flags & 0x20)))
            return out
    except (struct.error, ValueError, IndexError, UnicodeDecodeError):
        pass
    return []


def chance_in_code(data, parts, m):
    """Whether the match is only the distance of a call or an address load in the program's code (see the top)."""
    here = next((p for p in parts if p[1] <= m.start() < p[2]), None)
    if not here or not here[5] or len(token(data, m)) > 5:
        return False
    for d in (m.start(), m.start() - 1):  # where the 4-byte distance may begin
        if m.end() > d + 4:
            continue
        if data[d - 3] in (0x48, 0x4C) and data[d - 2] == 0x8D and data[d - 1] & 0xC7 == 0x05:
            kind = "load"
        elif data[d - 2:d] == b"\xff\x15":
            kind = "table"
        elif data[d - 1] == 0xE8:
            kind = "call"
        else:
            continue
        target = here[3] + (d + 4 - here[1]) + struct.unpack_from("<i", data, d)[0]
        there = next((p for p in parts if p[3] <= target < p[3] + p[4]), None)
        return bool(there) and (kind == "load" or kind == "call" and there[5]
                                or kind == "table" and there[0] in (".got", ".got.plt", ".rdata", ".idata"))
    return False


def load_terms(path):
    terms = []
    for line in open(path, encoding="utf-8").read().splitlines():
        line = line.rstrip("\r")
        if not line or line.startswith("#"):
            continue
        kind, _, text = line.partition(" ")
        if kind not in ("fixed", "word", "start") or not text:
            die(f"bad line in the term file: {line}")
        before, after = BOUNDS.get(kind, (b"", b""))
        # Three letters at most: `chance_in_code` may explain a match.
        short = ", short" if kind == "word" and len(text) <= 3 and text.isalpha() else ""
        terms.append((f"{kind} term #{len(terms) + 1}{short}", re.compile(before + re.escape(text.encode()) + after, re.I)))
    if not terms:
        die("the term file holds no terms")
    return terms


def members(path):
    if path.endswith((".tar.gz", ".tgz", ".tar")):
        with tarfile.open(path) as t:
            for m in t.getmembers():
                if m.isfile():
                    yield m.name, t.extractfile(m).read()
    elif path.endswith(".zip"):
        with zipfile.ZipFile(path) as z:
            for i in z.infolist():
                if not i.is_dir():
                    yield i.filename, z.read(i)
    else:
        die(f"{path}: not a .tar.gz or .zip")


def main():
    args = sys.argv[1:]
    terms_path, no_terms, allow_path, upstream_path, archives = os.environ.get("PE_PUBLISH_TERMS"), False, None, None, []
    public_path, deps_path = None, None
    while args:
        a = args.pop(0)
        if a == "--terms":
            terms_path = args.pop(0) if args else die("--terms needs a file")
        elif a == "--no-terms":
            no_terms = True
        elif a == "--allow":
            allow_path = args.pop(0) if args else die("--allow needs a file")
        elif a == "--public":
            public_path = args.pop(0) if args else die("--public needs a file")
        elif a == "--upstream":
            upstream_path = args.pop(0) if args else die("--upstream needs a file")
        elif a == "--deps":
            deps_path = args.pop(0) if args else die("--deps needs a file")
        else:
            archives.append(a)
    if not archives:
        die("usage: assetscan.py [--terms <file>] [--no-terms] [--allow <file>] [--upstream <file>] [--deps <file>] "
            "[--public <file>] <archive>...")
    terms = []
    if not no_terms:
        terms_path = terms_path or os.path.join(os.path.dirname(__file__), "..", "publish_terms.local")
        if not os.path.isfile(terms_path):
            die(f"no term file at {terms_path} (give --terms, or --no-terms to scan without)")
        terms = load_terms(terms_path)
    # --allow: a line is a token, allowed anywhere, or `<file>\t<count>\t<token>`, allowed only in that file (its
    # path in the kit below the top folder, so one line serves every version and platform) and only exactly <count>
    # times: a token that is also a real name stays refused everywhere else, and one more of it anywhere fails.
    allowed, scoped = set(), {}
    if allow_path:
        for line in open(allow_path, encoding="utf-8"):
            line = line.rstrip("\r\n")
            if not line.strip() or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) == 1:
                allowed.add(line.strip().encode())
            elif len(parts) == 3 and parts[1].isdigit() and parts[0] and parts[2]:
                scoped[(parts[0], parts[2].encode())] = int(parts[1])
            else:
                die(f"{allow_path}: bad line (a token, or <file> TAB <count> TAB <token>): {line!r}")

    upstream = defaultdict(set)
    if upstream_path:
        for line in open(upstream_path, encoding="utf-8"):
            if line.strip() and not line.startswith("#"):
                digest, _host, path = line.split()
                upstream[path].add(digest)
        if not upstream:
            die(f"{upstream_path} lists no file")

    # deps.txt's kit files, by the last part of their member name: `file <platform> <source> <member> <sha256>`.
    deps = defaultdict(set)
    if deps_path:
        for line in open(deps_path, encoding="utf-8"):
            parts = line.split()
            if parts and parts[0] == "file":
                if len(parts) != 5:
                    die(f"{deps_path}: bad file line: {line.strip()}")
                # Member "." is a download used whole (a licence file named by its URL): no kit name to key it by,
                # so it pins nothing here; licence files skip the e-mail check anyway, and stay term-checked.
                if parts[3] != ".":
                    deps[parts[3].rsplit("/", 1)[-1]].add(parts[4])
        if not deps:
            die(f"{deps_path} lists no file")

    stems = []
    if public_path:
        for line in open(public_path, encoding="utf-8"):
            if line.strip() and not line.startswith("#"):
                stem = line.strip()
                if "@" not in stem or " " in stem:
                    die(f"{public_path}: {stem!r} is not a stem holding '@'")
                stems.append(stem.encode())
        if not stems:
            die(f"{public_path} lists no stem")
        # Nothing public may match a term (when a term file is loaded: release.sh's local scan).
        for stem in stems:
            for label, rx in terms:
                if rx.search(stem.lstrip(b".?")):
                    die(f"{public_path}: a stem matches the term file ({label}); remove it from the public list")
    public_hits = Counter()

    failed, notes, files, from_upstream, pinned_terms, by_chance = 0, defaultdict(Counter), 0, 0, Counter(), Counter()
    for archive in archives:
        for name, data in members(archive):
            files += 1
            base = name.rsplit("/", 1)[-1]
            inkit = name.split("/", 1)[1] if "/" in name else name
            ok = lambda text, n: text in allowed or scoped.get((inkit, text)) == n
            hits = []
            # A file with the bytes its maker published, downloaded byte for byte: a kit's toolchain file (--upstream),
            # or a run-time library or notice from deps.txt (--deps). Only the mail ids fail on it: bytes identical to
            # rust-lang's or Valve's public release can't carry anything of ours (coordinator's ruling (A), with
            # @fable-reviewer's conditions). Its term matches are counted as a tripwire NOTE, without their tokens.
            # What we build or generate (pe-app, libopus, THIRD-PARTY-NOTICES.md) is never pinned, so stays checked.
            rel = name.split("/toolchain/", 1)[1] if "/toolchain/" in name else None
            pins = (upstream.get(rel, set()) if rel else set()) | deps.get(base, set())
            ours = not (pins and hashlib.sha256(data).hexdigest() in pins)
            from_upstream += not ours
            parts = sections(data) if ours else []
            for label, rx in terms:
                ms = list(rx.finditer(data))
                if parts and label.endswith("short"):
                    kept = [m for m in ms if not chance_in_code(data, parts, m)]
                    by_chance[name] += len(ms) - len(kept)
                    ms = kept
                found = Counter(token(data, m) for m in ms)
                for text, n in found.most_common():
                    if not ours:
                        pinned_terms[name] += n
                    elif not ok(text, n):
                        hits.append(f"{label}: {show(text)} x{n}")
            for m in PROFILE.finditer(data) if ours else ():
                user = m.group(1).strip().decode("utf-8", "replace")
                if user.lower() not in GENERIC_USERS and token(data, m) not in allowed:
                    hits.append(f"user profile path: {show(token(data, m))}")
            for label, rx in FAILS.items():
                if label == "e-mail" and LICENCE_FILE.match(base) or not ours and label != "mail id":
                    continue
                ms = list(rx.finditer(data)) if label != "e-mail" or not stems else []
                if label == "e-mail" and stems:
                    # The public stems: an e-mail match that holds one is not ours (--public).
                    kept, m = [], rx.search(data)
                    while m:
                        # At the start of the match only: the local part reaches left as far as it can, so a stem
                        # found further in would also allow `x<stem>` (@design-reviewer's F1).
                        # A stem written with a leading dot may also follow a dot inside the local part, where
                        # the linker joins another string's tail (`chunk.Transform@engine`).
                        # A stem written `?@<marker>` takes any local part of at most 7 bytes: a number's last bytes,
                        # when its top byte is 0x40, '@' (48.0 ends in `H@`), right before the marker.
                        text = m.group(0)
                        at = text.index(b"@")
                        stem = next((st for st in stems if text.startswith(st.lstrip(b"."))
                                     or st.startswith(b".") and st in text
                                     or st.startswith(b"?@") and at <= 7 and text[at:].startswith(st[1:])), None)
                        end = m.end()
                        if stem:
                            public_hits[stem.decode()] += 1
                            # On from the stem's end, not the match's: the match runs into whatever the linker put
                            # after the stem, and that could be the start of a real address.
                            body = stem[1:] if stem.startswith(b"?@") else stem.lstrip(b".")
                            end = m.start() + text.index(body) + len(body)
                        else:
                            kept.append(m)
                        m = rx.search(data, end)
                    ms = kept
                found = Counter(token(data, m) for m in ms)
                for text, n in found.most_common():
                    if not ok(text, n):
                        hits.append(f"{label}: {show(text)} x{n}")
            for label, rx in NOTES.items():
                for m in rx.finditer(data):
                    notes[label][m.group(0)[:70].decode("utf-8", "replace")] += 1
            for h in hits:
                print(f"FAIL {os.path.basename(archive)}: {name}: {h}")
            failed += bool(hits)
    for label, c in notes.items():
        print(f"NOTE {label}: {sum(c.values())} matches, {len(c)} distinct; most common:")
        for text, n in c.most_common(8):
            print(f"       {n:5}  {text}")
    # The tripwire: a pinned file's term matches, per file, with no token. With new pins, a reviewer reads the new
    # files' matches locally before accepting them.
    for name, n in sorted(pinned_terms.items()):
        print(f"NOTE term matches in a maker's pinned file (not a failure): {n} in {name}")
    for name, n in sorted(by_chance.items()):
        if n:
            print(f"NOTE short terms by chance in the machine code (not a failure): {n} in {name}")
    for stem, n in sorted(public_hits.items()):
        print(f"assetscan: {n} e-mail match(es) hold the public stem {stem} ({os.path.basename(public_path)})")
    if upstream_path or deps_path:
        lists = ", ".join(os.path.basename(p) for p in (upstream_path, deps_path) if p)
        print(f"assetscan: {from_upstream} file(s) are their makers' own pinned bytes ({lists}): "
              "their e-mail, profile and tailnet checks skipped")
    print(f"assetscan: {files} files in {len(archives)} archive(s); {'no term file' if no_terms else f'{len(terms)} terms'}; "
          f"{'FAIL: ' + str(failed) + ' file(s)' if failed else 'PASS'}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
