"""The landing gate's receipt: the hook accepts a gate that already passed, and holds main's lock for a short time only.

The gate starts hundreds of small programs, and while a start takes seconds (when the PC is busy) that adds up: on 2026-12-24
one landing held main's lock for 58 minutes, and nobody else could land. So scripts/gate.sh, run by hand before the landing,
leaves a receipt once it has passed in full, and the hook (scripts/hooks/reference-transaction) takes it instead of running
the same steps again. Only tier 2's state is read again at the landing, since it changes with time.

    python -I scripts/gate_receipt.py start|check|write <git folder> <commit> <base> <the running gate.sh> \\
        <temporary folder> <term file> <allowlist>          (an empty argument: the clone names no such file)

What the other steps answer depends on the commit, on its base (which all of the gate's code and rules come from), on the two
local files of the publication check, and on cargo. A receipt is the text that receipt() builds from these, and counts only
when the file holds exactly that text, byte for byte: the two commits, the content of gate.sh and of the two local files, the
cargo that answers (its version, the configuration in its home folder and in those above the export, and the variables that
change what it picks). `check` builds the text again from what is there now, so any difference means no receipt: another
commit, another base, a new term, a rustup update, a file cut short. The running gate.sh must be the base's own, so that a
gate somebody is editing leaves none.

gate.sh calls `start` before its first step, which keeps the text in the gate's temporary folder, and `write` as the last
thing before it says PASS. There is no receipt if the text has changed by then (somebody added a term meanwhile), nor after a
failure in any step, nor if the audit didn't run (PE_GATE_WRAP=true). The file is written under another name and renamed, so
an aborted run leaves nothing that `check` would read.

This guards against accidents. Whoever can write into the git folder can also write a receipt, as they can use PE_GATE=off.

Exit 0: the text is kept (start), the receipt counts (check), or it is written (write). 1: it doesn't, or can't be; the last line says why.
"""

import hashlib
import os
import subprocess
import sys
import tempfile
import time

FOLDER = "pe-gate-receipts"       # in the common git folder, which a clone's worktrees share
KEEP_DAYS = 7                     # older ones are deleted at the next write
TOOLCHAIN = ("rust-toolchain", "rust-toolchain.toml")


class NoReceipt(Exception):
    pass


def blob(path):
    """The file's git object id, as `git hash-object --no-filters` gives it; "none" if there is no such file."""
    try:
        with open(path, "rb") as f:
            data = f.read()
    except FileNotFoundError:
        return "none"
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def local(name, path):
    """The line for a file that no commit holds; there is no receipt without a file that the clone names."""
    held = blob(path) if path else "not named here"
    if held == "none":
        raise NoReceipt(f"the {name} doesn't exist")
    return f"{name}: {held}"


def ask(cmd, cwd=None):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if r.returncode != 0:
        raise NoReceipt(f"`{' '.join(cmd)}` failed: {r.stderr.strip()[-200:]}")
    return r.stdout.strip()


def receipt(gitdir, commit, base, gate, tmp, terms, allow):
    git = ["git", f"--git-dir={gitdir}"]
    held = {}
    for line in ask([*git, "ls-tree", "--full-tree", base, "--", "scripts/gate.sh", *TOOLCHAIN]).splitlines():
        meta, name = line.split("\t", 1)
        held[name] = meta.split(" ")[2]
    mine = blob(gate)
    if mine != held.get("scripts/gate.sh"):
        raise NoReceipt(f"the running gate.sh isn't the one of the base {base[:10]}")
    lines = ["The landing gate passed in full (scripts/gate_receipt.py).", f"commit {commit}", f"base {base}", f"gate.sh {mine}",
             local("term file", terms), local("allowlist", allow)]
    # The cargo that the base's rust-toolchain file picks, as in the audit, asked in a folder beside the export's.
    with tempfile.TemporaryDirectory(dir=tmp) as here:
        for name in TOOLCHAIN:
            if name in held:
                with open(os.path.join(here, name), "w", encoding="utf-8", newline="\n") as f:
                    f.write(ask([*git, "cat-file", "blob", held[name]]) + "\n")
        lines += ["cargo: " + line for line in ask(["cargo", "-Vv"], here).splitlines()]
    home = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
    lines += [f"cargo home {name} {blob(os.path.join(home, name))}" for name in ("config", "config.toml")]
    # Cargo also reads the configuration of every folder above, and these variables can change what it picks for a target.
    above = os.path.abspath(tmp)
    while True:
        found = [blob(os.path.join(above, ".cargo", name)) for name in ("config", "config.toml")]
        lines += [f"cargo configuration above {b}" for b in found if b != "none"]
        if os.path.dirname(above) == above:
            break
        above = os.path.dirname(above)
    lines += [f"{k}={os.environ[k]!r}" for k in sorted(os.environ)
              if k.endswith("RUSTFLAGS") or k in ("RUSTC", "CARGO_BUILD_RUSTC", "CARGO_BUILD_TARGET")]
    return ("\n".join(lines) + "\nend\n").encode()


def write(folder, name, text):
    os.makedirs(folder, exist_ok=True)
    for old in os.listdir(folder):
        path = os.path.join(folder, old)
        if time.time() - os.path.getmtime(path) > KEEP_DAYS * 86400:
            os.remove(path)
    part = os.path.join(folder, f"{name}.{os.getpid()}.part")
    with open(part, "wb") as f:
        f.write(text)
        f.flush()
        os.fsync(f.fileno())
    os.replace(part, os.path.join(folder, name))


def main(what, gitdir, commit, base, gate, tmp, terms, allow):
    folder, name = os.path.join(gitdir, FOLDER), f"{commit}-{base}"
    path = os.path.join(folder, name)
    if what == "check" and not os.path.isfile(path):   # before anything is started
        raise NoReceipt("none for this commit on this base")
    text = receipt(gitdir, commit, base, gate, tmp, terms, allow)
    first = os.path.join(tmp, "receipt.start")
    if what == "start":
        with open(first, "wb") as f:
            f.write(text)
        return "started"
    if what == "write":
        with open(first, "rb") as f:
            if f.read() != text:
                raise NoReceipt("what the gate checks with changed while it ran")
        write(folder, name, text)
        return f"written for {commit[:10]} on {base[:10]}"
    with open(path, "rb") as f:
        held = f.read()
    if held != text:
        now, then = text.decode().splitlines(), held.decode("utf-8", "replace").splitlines()
        differs = next((a for a, b in zip(now, then) if a != b), "its length")
        raise NoReceipt(f"the one for this commit on this base doesn't hold any more (now: {differs})")
    return time.strftime("written %Y-%m-%dT%H:%M:%SZ", time.gmtime(os.path.getmtime(path)))


if __name__ == "__main__":
    if len(sys.argv) != 9 or sys.argv[1] not in ("start", "check", "write"):
        sys.exit("usage: gate_receipt.py start|check|write <git folder> <commit> <base> <gate.sh> <temporary folder> <term file> <allowlist>")
    try:
        print("gate_receipt: " + main(*sys.argv[1:]))
    except (NoReceipt, OSError) as e:
        print(f"gate_receipt: {e}")
        sys.exit(1)
