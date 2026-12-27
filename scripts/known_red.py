"""The tests that are known to be red, each marked where it stands with why:

    #[ignore = "known red: <kind>. No longer checked: <what>. Covered by: <a test, or nobody>."]

  <kind>  `wants the old way`, `its set-up is wrong`, `a limit isn't met` or `a real fault`, with more in brackets if need be.
The mark stands in place of any other `ignore` of that test; a comment below it keeps the other one for later. `cargo test` leaves such a test out by itself;
scripts/candidate_checks.sh runs ignored tests too, and leaves these out by the names that this prints. When the test
is right again, its mark goes, and nothing else has to be changed.

usage: python -I scripts/known_red.py names <crate>             each marked test's name (without its modules), one a line
       python -I scripts/known_red.py known <crate> <file>      each is one test in <file>, the names the crate's test
                                                                programs list, and no part of another one's name: a
                                                                `--skip` would leave that one out too
       python -I scripts/known_red.py list [<crate>...]         each with its file and reason, for a person; every crate
                                                                without one named
PE_KNOWN_RED_CRATES: the folder of the crates, for the self-test (scripts/test_known_red.sh).
Exit 0 if all is well, 1 if a mark or a name isn't as it has to be, 2 on an error.
"""
import os
import re
import sys

CRATES = os.environ.get("PE_KNOWN_RED_CRATES", "crates")
# Any attribute that says `known red`, and what one has to look like.
ANY = re.compile(r'#\[(?:[^\]"]|"[^"]*")*?\bignore\s*=\s*"known red(?:[^"\\]|\\.)*"[^\n]*', re.S)
MARK = re.compile(r'#\[ignore\s*=\s*"known red: ((?:[^"\\]|\\.)*)"\]', re.S)
REASON = re.compile(
    r"(wants the old way|its set-up is wrong|a limit isn't met|a real fault)( \([^)]+\))?\. No longer checked: \S.*\. Covered by: \S.*\.")
# What may stand between the mark and the test's name: other attributes, comments, blank lines.
BETWEEN = re.compile(r"(?:\s|//[^\n]*\n|#\[(?:[^\[\]]|\[[^\]]*\])*\])*(?:pub(?:\([^)]*\))? )?(?:async )?fn (\w+)")


def die(msg):
    print(f"error: known-red: {msg}", file=sys.stderr)
    sys.exit(2)


def marks(crate):
    """(name, file:line, reason) of each marked test, and what is wrong with the marks."""
    root = os.path.join(CRATES, crate)
    if not os.path.isdir(root):
        die(f"no crate at {root}")
    found, bad = [], []
    for folder, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d != "target")
        for f in sorted(f for f in files if f.endswith(".rs")):
            path = os.path.join(folder, f).replace("\\", "/")
            with open(path, encoding="utf-8", newline="") as file:
                text = file.read().replace("\r\n", "\n")
            for m in ANY.finditer(text):
                at = f"{path}:{text.count(chr(10), 0, m.start()) + 1}"
                mark = MARK.match(text, m.start())
                if not mark:
                    bad.append(f"{at}: a mark has to be the whole attribute: #[ignore = \"known red: ...\"]")
                    continue
                # A string that goes on in the next line after a backslash.
                reason = re.sub(r"\\\n\s*", "", mark[1])
                if not REASON.fullmatch(reason):
                    bad.append(f"{at}: the reason isn't '<kind>. No longer checked: <what>. Covered by: <a test, or nobody>.'")
                name = BETWEEN.match(text, mark.end())
                if not name:
                    bad.append(f"{at}: no test follows this mark")
                    continue
                found.append((name[1], at, reason))
    names = [n for n, _, _ in found]
    bad += [f"{n} is marked twice" for n in sorted({n for n in names if names.count(n) > 1})]
    return found, bad


def main(args):
    if args[:1] == ["names"] and len(args) == 2:
        found, bad = marks(args[1])
        print("".join(f"{n}\n" for n, _, _ in found), end="")
    elif args[:1] == ["known"] and len(args) == 3:
        found, bad = marks(args[1])
        try:
            with open(args[2], encoding="utf-8") as f:
                tests = [t for t in f.read().split() if t]
        except OSError as e:
            die(f"no list of tests: {e}")
        if not tests:
            die(f"no list of tests at {args[2]}")
        for name, at, _ in found:
            its = [t for t in tests if t.rsplit("::", 1)[-1] == name]
            if len(its) != 1:
                bad.append(f"{at}: {args[1]} has {len(its)} tests named {name}, not one")
            also = [t for t in tests if name in t and t not in its]
            if also:
                bad.append(f"{at}: leaving out {name} would leave out {' '.join(also)} as well")
        if not bad:
            print(f"known-red: {args[1]} has each of the {len(found)} tests that are marked")
    elif args[:1] == ["list"]:
        bad = []
        for crate in args[1:] or sorted(os.listdir(CRATES)):
            found, wrong = marks(crate)
            bad += wrong
            for name, at, reason in found:
                print(f"{crate} {name} ({at}): {reason}")
    else:
        print(__doc__, file=sys.stderr)
        return 2
    for b in bad:
        print(f"error: known-red: {b}", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    # Bash reads the names on Windows too.
    sys.stdout.reconfigure(newline="\n")
    sys.exit(main(sys.argv[1:]))
