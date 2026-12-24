"""The native audit's receipt: a landing's hook accepts an audit that already ran, and holds main's lock for seconds.

The audit reads one commit's whole dependency graph. Its cargo calls build nothing, but while a program start takes
seconds it can run for most of an hour (2026-12-24: 58 minutes, and nobody could land). So scripts/gate.sh, run by hand
before the landing, leaves a receipt once the whole gate has passed, and the hook (scripts/hooks/reference-transaction)
takes it instead of running the same audit again. Everything else in the gate runs in the hook as ever.

    python -I scripts/gate_receipt.py check|write <git folder> <commit> <base> <the running gate.sh> <code folder> <export>

A receipt is the text that receipt() builds, and counts only when the file holds exactly that text, byte for byte. It names
the commit, the base, the gate's own files (by their content: gate.sh, audit_native.py, the feature policy and this file)
and the cargo that answered (its version, the configuration in its home folder and in those above the export, and the
variables that change what it picks). `check` builds the text again from
what is there now, so any difference means no receipt: another commit, another base, a gate changed since, a rustup
update, a file cut short. The running gate.sh must also be the base's own, so that a gate somebody is editing leaves none.

gate.sh calls `write` as the last thing before it says PASS, and only when it saw the audit's own last line: not after a
failure anywhere in the gate, nor for a wrapper that ran no audit (PE_GATE_WRAP=true). The file is written under another
name and renamed, so an aborted run leaves nothing that `check` would read.

This guards against accidents. Whoever can write into the git folder can also write a receipt, as they can use PE_GATE=off.

Exit 0: the receipt counts (check), or is written (write). 1: it doesn't, or can't be; the last line says why.
"""

import hashlib
import os
import subprocess
import sys
import time

FOLDER = "pe-gate-receipts"       # in the common git folder, which a clone's worktrees share
KEEP_DAYS = 7                     # older ones are deleted at the next write
CODE = ("audit_native.py", "feature_policy.txt", "gate_receipt.py")   # in <code folder>/scripts, beside gate.sh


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


def ask(cmd, cwd):
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if r.returncode != 0:
        raise NoReceipt(f"`{' '.join(cmd)}` failed: {r.stderr.strip()[-200:]}")
    return r.stdout.strip()


def receipt(gitdir, commit, base, gate, code, export):
    mine, its = blob(gate), ask(["git", f"--git-dir={gitdir}", "rev-parse", f"{base}:scripts/gate.sh"], None)
    if mine != its:
        raise NoReceipt(f"the running gate.sh isn't the one of the base {base[:10]}")
    lines = ["The native audit passed, and so did the rest of the landing gate (scripts/gate_receipt.py).",
             f"commit {commit}", f"base {base}", f"gate.sh {mine}"]
    lines += [f"{name} {blob(os.path.join(code, 'scripts', name))}" for name in CODE]
    # In the export, where the audit's calls run: a rust-toolchain file there picks the cargo.
    lines += ["cargo: " + line for line in ask(["cargo", "-Vv"], export).splitlines()]
    home = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
    lines += [f"cargo home {name} {blob(os.path.join(home, name))}" for name in ("config", "config.toml")]
    # Cargo also reads the configuration of every folder above, and these variables can change what it picks for a target.
    above = os.path.dirname(os.path.abspath(export))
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


def main(what, gitdir, commit, base, gate, code, export):
    folder, name = os.path.join(gitdir, FOLDER), f"{commit}-{base}"
    path = os.path.join(folder, name)
    if what == "check" and not os.path.isfile(path):   # before anything is started
        raise NoReceipt("none for this commit on this base")
    text = receipt(gitdir, commit, base, gate, code, export)
    if what == "write":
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
    if len(sys.argv) != 8 or sys.argv[1] not in ("check", "write"):
        sys.exit("usage: gate_receipt.py check|write <git folder> <commit> <base> <gate.sh> <code folder> <export>")
    try:
        print("gate_receipt: " + main(*sys.argv[1:]))
    except (NoReceipt, OSError) as e:
        print(f"gate_receipt: {e}")
        sys.exit(1)
