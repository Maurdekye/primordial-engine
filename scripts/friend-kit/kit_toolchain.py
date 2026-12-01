"""Puts the build service's toolchain and pe-sdk into a kit, so a kit can open and join scripted worlds.

pe-app's build service compiles a world's scripts to wasm32 with the pinned toolchain's own cargo and rustc and against
pe-sdk (docs/spec/logic.md 6.2b). pe-app finds both beside its executable: a `toolchain` folder (builds::toolchain)
and a `pe-sdk` folder (builds::sdk). This copies, into <kit>:

  toolchain/  the minimal set of the toolchain rust-toolchain.toml pins: cargo, rustc and the rustc driver library
              (Linux: and the LLVM library it loads), rust-lld with gcc-ld, and the whole wasm32-unknown-unknown std
              (scripts/iter_bench_toolchain_min.py measured the Windows set: 62 files, 439.8 MiB). Its licences as
              LICENSE-rust-* and LICENSE-cargo-*, and TOOLCHAIN.txt: rustc's release lines and every file's sha256,
              for a review to compare two kits.
  pe-sdk/     pe-sdk's tracked files as the commit holds them, byte for byte (no line-ending conversion), so a Windows
              kit and a Linux kit hash the same pe-sdk into the build identity B.

Every machine in a session must have the same B (the session compares it at join), so both kits of one commit must
carry the same release and the same pe-sdk; the wasm32 std's files are the same on both hosts [V 2026-12-01, 54 files
by sha256]. Until D75 fetches the toolchain and checks its hash, this copy is what a kit runs.

usage, from a checkout at the kit's commit, with the pinned toolchain installed (rustup):
  python -I scripts/friend-kit/kit_toolchain.py <kit folder>
Exit 0 when copied, 2 on an error (the kit folder may then hold a partial copy; the build scripts stop).
"""
import hashlib
import os
import re
import shutil
import subprocess
import sys

WASM = "wasm32-unknown-unknown"
UPSTREAM = os.path.join(os.path.dirname(os.path.abspath(__file__)), "toolchain.sha256")


def die(msg):
    print(f"kit_toolchain: {msg}", file=sys.stderr)
    sys.exit(2)


def run(*args):
    r = subprocess.run(list(args), capture_output=True)
    if r.returncode:
        die(f"{' '.join(args)}: {r.stderr.decode(errors='replace').strip()}")
    return r.stdout


def pinned_channel():
    with open("rust-toolchain.toml", encoding="utf-8") as f:
        m = re.search(r'(?m)^channel\s*=\s*"([^"]+)"', f.read())
    if not m:
        die("rust-toolchain.toml names no channel")
    return m.group(1)


def sha_file(p):
    with open(p, "rb") as fh:
        return hashlib.sha256(fh.read()).hexdigest()


def copy(src, dst):
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.copy2(src, dst)


def selection():
    """The pinned toolchain's minimal set here: (host, rustc -vV, sysroot, files relative to the sysroot)."""
    # The rustup proxy, run here, picks rust-toolchain.toml's channel; the copy is that toolchain's own files.
    vv = run("rustc", "-vV").decode()
    release = re.search(r"(?m)^release: (\S+)$", vv)
    host = re.search(r"(?m)^host: (\S+)$", vv)
    if not release or not host:
        die(f"rustc -vV gave no release or host line:\n{vv}")
    if release.group(1) != pinned_channel():
        die(f"rustc is {release.group(1)}, but rust-toolchain.toml pins {pinned_channel()}")
    host = host.group(1)
    sysroot = run("rustc", "--print", "sysroot").decode().strip()
    exe = ".exe" if os.name == "nt" else ""
    files = [os.path.join("bin", f"cargo{exe}"), os.path.join("bin", f"rustc{exe}")]
    # The rustc driver: bin/rustc_driver-<hash>.dll on Windows; lib/librustc_driver-<hash>.so and the LLVM library it
    # loads (lib/libLLVM*.so*: the library and a small linker stub, a regular file) elsewhere.
    for d in ("bin", "lib"):
        for f in sorted(os.listdir(os.path.join(sysroot, d))):
            if re.fullmatch(r"(lib)?rustc_driver-[0-9a-f]+\.(dll|so|dylib)|libLLVM.*\.(so|dylib).*", f):
                files.append(os.path.join(d, f))
    hb = os.path.join("lib", "rustlib", host, "bin")
    files.append(os.path.join(hb, f"rust-lld{exe}"))
    # gcc-ld's linker wrappers, without their debug databases (Windows' .pdb files, 4.4 MiB each).
    gcc = sorted(os.listdir(os.path.join(sysroot, hb, "gcc-ld")))
    files += [os.path.join(hb, "gcc-ld", f) for f in gcc if not f.endswith(".pdb")]
    std = os.path.join("lib", "rustlib", WASM)
    for d, _, fs in os.walk(os.path.join(sysroot, std)):
        files += [os.path.relpath(os.path.join(d, f), sysroot) for f in sorted(fs)]
    if not any("rustc_driver" in f for f in files):
        die(f"no rustc driver library in {sysroot}")
    return host, vv, sysroot, files


def docs():
    """The toolchain's licences as (path relative to the sysroot, name in the kit's toolchain/): named so assetscan.py
    reads them as licence files (their authors' addresses belong there)."""
    names = {"rust": ["COPYRIGHT.html", "COPYRIGHT-library.html"],
             "cargo": ["LICENSE-APACHE", "LICENSE-MIT", "LICENSE-THIRD-PARTY"]}
    return [(os.path.join("share", "doc", pkg, n), f"LICENSE-{pkg}-{n[len('LICENSE-'):] if n.startswith('LICENSE-') else n}")
            for pkg, ns in names.items() for n in ns]


def upstream():
    """toolchain.sha256: {(host, path): sha256} of the pinned toolchain's minimal set, from rustup's verified installs."""
    known = {}
    with open(UPSTREAM, encoding="utf-8") as fh:
        for line in fh:
            if line.strip() and not line.startswith("#"):
                digest, host, path = line.split()
                known[(host, path)] = digest
    return known


def toolchain(out):
    host, vv, sysroot, files = selection()
    release = re.search(r"(?m)^release: (\S+)$", vv).group(1)
    dest = os.path.join(out, "toolchain")
    if os.path.exists(dest):
        die(f"{dest} exists")
    for f in files:
        copy(os.path.join(sysroot, f), os.path.join(dest, f))
    for src, name in docs():
        if not os.path.isfile(os.path.join(sysroot, src)):
            die(f"no {os.path.join(sysroot, src)}")
        shutil.copy2(os.path.join(sysroot, src), os.path.join(dest, name))
    # Every copied file, the licences included, must be the pinned toolchain's own, as toolchain.sha256 lists it for
    # this host: a file that differs, is missing or is extra stops the kit (a new pinned toolchain regenerates the
    # list with --list). The pins are what assetscan.py --upstream trusts, so the licences must be pinned too.
    known = {p: d for (h, p), d in upstream().items() if h == host}
    if not known:
        die(f"{UPSTREAM} lists nothing for {host} (run kit_toolchain.py --list there)")
    got = {f.replace(os.sep, '/'): sha_file(os.path.join(dest, f)) for f in files + [n for _, n in docs()]}
    for f in sorted(set(known) | set(got)):
        if known.get(f) != got.get(f):
            die(f"toolchain/{f}: {got.get(f, 'missing')} here, {known.get(f, 'not listed')} in {UPSTREAM}")
    lines = [f"The build service's toolchain (scripts/friend-kit/kit_toolchain.py), from {host}:"]
    lines += [l for l in vv.splitlines() if l.split(":")[0] in ("release", "commit-hash", "LLVM version")]
    total = 0
    for f in files:
        p = os.path.join(dest, f)
        with open(p, "rb") as fh:
            data = fh.read()
        total += len(data)
        lines.append(f"{hashlib.sha256(data).hexdigest()}  {f.replace(os.sep, '/')}")
    with open(os.path.join(dest, "TOOLCHAIN.txt"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write("\n".join(lines) + "\n")
    print(f"kit_toolchain: {release} for {host}: {len(files)} files, {total / 2**20:.1f} MiB, as {os.path.basename(UPSTREAM)} lists")


def sdk(out):
    dest = os.path.join(out, "pe-sdk")
    if os.path.exists(dest):
        die(f"{dest} exists")
    listing = run("git", "ls-tree", "-r", "-z", "HEAD", "crates/pe-sdk").split(b"\0")
    n = 0
    for entry in filter(None, listing):
        meta, path = entry.split(b"\t", 1)
        mode, kind, obj = meta.split()
        if kind != b"blob" or mode not in (b"100644", b"100755"):
            die(f"pe-sdk holds {path.decode()} as {mode.decode()} {kind.decode()}")
        rel = path.decode()[len("crates/pe-sdk/"):]
        p = os.path.join(dest, *rel.split("/"))
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as fh:
            fh.write(run("git", "cat-file", "blob", obj.decode()))
        n += 1
    if not os.path.isfile(os.path.join(dest, "Cargo.toml")):
        die("pe-sdk has no Cargo.toml at HEAD")
    print(f"kit_toolchain: pe-sdk, {n} files")


def main():
    if sys.argv[1:] == ["--list"]:
        # This host's lines of toolchain.sha256, from the installed pinned toolchain (rustup checked its downloads).
        host, _, sysroot, files = selection()
        for f in files:
            print(f"{sha_file(os.path.join(sysroot, f))}  {host}  {f.replace(os.sep, '/')}")
        for src, name in docs():
            print(f"{sha_file(os.path.join(sysroot, src))}  {host}  {name}")
        return
    if len(sys.argv) != 2:
        die("usage: kit_toolchain.py <kit folder> | --list")
    out = sys.argv[1]
    if not os.path.isdir(out):
        die(f"no kit folder {out}")
    toolchain(out)
    sdk(out)


if __name__ == "__main__":
    main()
