"""Stages a release's assets from the kits scripts/friend-kit builds, with their files unchanged.

Each kit becomes primordial-engine-v<version>-<platform>-x64 (a .tar.gz for Linux, a .zip for Windows) with the
kit's files byte for byte, plus LICENSE-MIT, LICENSE-APACHE (as the commit holds them) and the given
THIRD-PARTY-NOTICES.md. The archives are reproducible: every entry carries the commit's time, the tar records no
owner, and entries are sorted. SHA256SUMS lists the archives, and contents.txt every file's sha256, so a review
can compare them with the kits.

usage, from a checkout that has <commit>:
  python -I scripts/release/stage.py --version <x.y.z> --commit <sha> --notices <md> --out <dir>
         [--linux <kit .tar.gz>] [--windows <kit folder or .zip>]
Exit 0 when staged, 2 on an error (nothing is half-written into an existing archive: it is replaced whole).
"""
import gzip
import hashlib
import io
import os
import subprocess
import sys
import tarfile
import time
import zipfile


def die(msg):
    print(f"stage: {msg}", file=sys.stderr)
    sys.exit(2)


def git(*args):
    r = subprocess.run(["git", *args], capture_output=True)
    if r.returncode:
        die(f"git {' '.join(args)}: {r.stderr.decode(errors='replace').strip()}")
    return r.stdout


def sha(data):
    return hashlib.sha256(data).hexdigest()


def linux_files(path):
    """(name inside the kit, data, mode) for each file of a kit tar, its top folder cut off."""
    out = []
    with tarfile.open(path) as src:
        for m in src.getmembers():
            if m.issym() or m.islnk():
                die(f"{path}: {m.name} is a link; the stager copies files only")
            if m.isfile():
                name = m.name.split("/", 1)[1] if "/" in m.name else m.name
                out.append((name, src.extractfile(m).read(), m.mode & 0o777))
    return sorted(out)


def windows_files(path):
    out = []
    if os.path.isdir(path):
        for folder, _, names in os.walk(path):
            for n in names:
                full = os.path.join(folder, n)
                out.append((os.path.relpath(full, path).replace(os.sep, "/"), open(full, "rb").read(), 0o644))
    else:
        with zipfile.ZipFile(path) as z:
            for i in z.infolist():
                if not i.is_dir():
                    name = i.filename.split("/", 1)[1] if "/" in i.filename else i.filename
                    out.append((name, z.read(i), 0o644))
    return sorted(out)


def write_tar(path, top, files, mtime):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.PAX_FORMAT) as t:
        d = tarfile.TarInfo(top)
        d.type, d.mode, d.mtime, d.uname, d.gname = tarfile.DIRTYPE, 0o755, mtime, "", ""
        t.addfile(d)
        for name, data, mode in files:
            i = tarfile.TarInfo(f"{top}/{name}")
            i.size, i.mode, i.mtime, i.uid, i.gid, i.uname, i.gname = len(data), mode, mtime, 0, 0, "", ""
            t.addfile(i, io.BytesIO(data))
    tmp = path + ".part"
    with open(tmp, "wb") as f, gzip.GzipFile(filename="", mode="wb", fileobj=f, mtime=mtime, compresslevel=9) as g:
        g.write(buf.getvalue())
    os.replace(tmp, path)


def write_zip(path, top, files, mtime):
    t = time.gmtime(mtime)
    stamp = (t.tm_year, t.tm_mon, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec - t.tm_sec % 2)
    tmp = path + ".part"
    with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name, data, mode in files:
            zi = zipfile.ZipInfo(f"{top}/{name}", date_time=stamp)
            zi.compress_type, zi.external_attr = zipfile.ZIP_DEFLATED, mode << 16
            z.writestr(zi, data)
    os.replace(tmp, path)


def main():
    opts = {}
    args = sys.argv[1:]
    while args:
        flag = args.pop(0)
        if flag not in ("--version", "--commit", "--notices", "--out", "--linux", "--windows") or not args:
            die("usage: stage.py --version <x.y.z> --commit <sha> --notices <md> --out <dir> "
                "[--linux <kit .tar.gz>] [--windows <kit folder or .zip>]")
        opts[flag[2:]] = args.pop(0)
    for need in ("version", "commit", "notices", "out"):
        if need not in opts:
            die(f"--{need} is required")
    if "linux" not in opts and "windows" not in opts:
        die("give --linux, --windows or both")
    commit = git("rev-parse", "--verify", opts["commit"] + "^{commit}").decode().strip()
    mtime = int(git("log", "-1", "--format=%ct", commit).decode().strip())
    extra = [("LICENSE-MIT", git("show", f"{commit}:LICENSE-MIT"), 0o644),
             ("LICENSE-APACHE", git("show", f"{commit}:LICENSE-APACHE"), 0o644),
             ("THIRD-PARTY-NOTICES.md", open(opts["notices"], "rb").read(), 0o644)]
    out, v = opts["out"], opts["version"]
    os.makedirs(out, exist_ok=True)
    made, contents = [], []
    for side, read, write, ext in (("linux", linux_files, write_tar, ".tar.gz"),
                                   ("windows", windows_files, write_zip, ".zip")):
        if side not in opts:
            continue
        files = read(opts[side])
        clash = {n for n, _, _ in files} & {n for n, _, _ in extra}
        if clash:
            die(f"the {side} kit already has {', '.join(sorted(clash))}")
        files = sorted(files + extra)
        top = f"primordial-engine-v{v}-{side}-x64"
        path = os.path.join(out, top + ext)
        write(path, top, files, mtime)
        made.append(path)
        contents += [f"{side} {name} {sha(data)}" for name, data, _ in files]
    with open(os.path.join(out, "SHA256SUMS"), "w", newline="\n") as f:
        for p in made:
            f.write(f"{sha(open(p, 'rb').read())}  {os.path.basename(p)}\n")
    with open(os.path.join(out, "THIRD-PARTY-NOTICES.md"), "wb") as f:
        f.write(extra[2][1])
    with open(os.path.join(out, "contents.txt"), "w", newline="\n") as f:
        f.write("\n".join(contents) + "\n")
    print(open(os.path.join(out, "SHA256SUMS")).read(), end="")


if __name__ == "__main__":
    main()
