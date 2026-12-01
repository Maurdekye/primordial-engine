"""Checks the shell of GitHub workflow files: every `run: |` block must parse (bash -n), and no line may hold a `\\n`
followed by indentation, which is what a line continuation turns into when an edit writes the two characters
backslash-n instead of a backslash and a line break. bash -n accepts that (`\\n` is just an escaped n), and a diff
shows it as one long line, so neither a parse nor a review catches it; the workflow then passes `n` as an argument
(release.yml, 2026-12-01: both kit scans stopped with "n: not a .tar.gz or .zip").

The `${{ ... }}` expressions are replaced by a word before parsing. A block GitHub runs with another shell (a
`shell:` naming pwsh, cmd or python) is skipped and named.

usage: python -I scripts/workflow_check.py <workflow.yml>...
Exit 0 when every block passes, 1 when one fails, 2 on an error (a file that can't be read, or no bash).
"""
import re
import shutil
import subprocess
import sys

RUN = re.compile(r"^(\s*)(?:- )?run: \|[-+]?\s*$")
SHELL = re.compile(r"^\s*(?:- )?shell:\s*(\S+)")
STRAY = re.compile(r"\\n {2,}\S")  # backslash, n, then the next line's indentation


def blocks(lines):
    """(line number of `run: |`, the block's text, the step's shell or None) for each run block."""
    found = []
    for i, line in enumerate(lines):
        m = RUN.match(line)
        if not m:
            continue
        ind, body, j = len(m.group(1)), [], i + 1
        while j < len(lines) and (not lines[j].strip() or len(lines[j]) - len(lines[j].lstrip()) > ind):
            body.append(lines[j])
            j += 1
        # The step's own `shell:` key, if any: at the run key's indentation, between the step's start and its end.
        shell = None
        k = i - 1
        while k >= 0 and lines[k].strip() and len(lines[k]) - len(lines[k].lstrip()) >= ind:
            s = SHELL.match(lines[k])
            if s and len(lines[k]) - len(lines[k].lstrip()) == ind:
                shell = s.group(1)
            if lines[k].lstrip().startswith("- "):
                break
            k -= 1
        for line_j in lines[j:]:
            if not line_j.strip():
                continue
            if len(line_j) - len(line_j.lstrip()) != ind or line_j.lstrip().startswith("- "):
                break
            s = SHELL.match(line_j)
            if s:
                shell = s.group(1)
        found.append((i + 1, "\n".join(body), shell))
    return found


def main():
    if len(sys.argv) < 2:
        print("usage: workflow_check.py <workflow.yml>...", file=sys.stderr)
        return 2
    bash = shutil.which("bash")
    if not bash:
        print("workflow_check: no bash on PATH", file=sys.stderr)
        return 2
    bad = total = skipped = 0
    for path in sys.argv[1:]:
        try:
            with open(path, encoding="utf-8", newline="") as f:
                lines = f.read().replace("\r\n", "\n").split("\n")
        except OSError as e:
            print(f"workflow_check: {path}: {e}", file=sys.stderr)
            return 2
        for start, body, shell in blocks(lines):
            if shell and not shell.startswith("bash"):
                skipped += 1
                print(f"workflow_check: {path}:{start}: run with {shell}, not checked")
                continue
            total += 1
            text = re.sub(r"\$\{\{.*?\}\}", "X", body)
            # Bytes, not text: in text mode on Windows the newlines would become CRLF, which bash refuses.
            r = subprocess.run([bash, "-n"], input=text.encode("utf-8"), capture_output=True)
            if r.returncode:
                bad += 1
                err = r.stderr.decode("utf-8", "replace").strip().splitlines()
                print(f"workflow_check: FAIL {path}:{start}: the run block doesn't parse: {err[-1] if err else ''}")
            for n, line in enumerate(body.split("\n"), start=start + 1):
                if STRAY.search(line):
                    bad += 1
                    print(f"workflow_check: FAIL {path}:{n}: a backslash-n followed by indentation, where a line "
                          f"continuation was meant: {line.strip()[:100]}")
    print(f"workflow_check: {total} run block(s) checked, {skipped} with another shell; "
          + (f"FAIL: {bad} finding(s)" if bad else "PASS"))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
