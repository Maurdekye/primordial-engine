"""Checks the shell of GitHub workflow files: every `run: |` block must parse (bash -n), and no line may hold a `\\n`
followed by indentation, which is what a line continuation turns into when an edit writes the two characters
backslash-n instead of a backslash and a line break. bash -n accepts that (`\\n` is just an escaped n), and a diff
shows it as one long line, so neither a parse nor a review catches it; the workflow then passes `n` as an argument
(release.yml, 2026-12-01: both kit scans stopped with "n: not a .tar.gz or .zip").

The `${{ ... }}` expressions are replaced by a word before parsing. A block GitHub runs with another shell is
skipped and named: the step's `shell:` (naming pwsh, cmd or python), else its job's `defaults: run: shell:`, else the
workflow's. The step may start with its run key (`- run: |`, its other keys two columns deeper) or with another key.

Out of scope, so a review still reads them: a folded block (`run: >`) and a one-line `run:` aren't checked (a
one-line run can't hold the fault; a folded one could). A job on a Windows runner with no `shell:` anywhere runs
pwsh by default, but is checked as bash: give it `shell:` or a job default (this fails closed, never open). And a
backslash-n that is meant, followed by two or more spaces inside a quoted string (`printf 'a\\n  b'`), is refused
like the fault: write it another way (`printf 'a\\n%s' '  b'`).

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


def indent(line):
    return len(line) - len(line.lstrip())


def default_shell(lines, start, end, key_ind):
    """The `defaults: run: shell:` among the keys at key_ind in lines[start:end], or None."""
    for d in range(start, end):
        if indent(lines[d]) == key_ind and lines[d].strip() == "defaults:":
            for r in range(d + 1, end):
                if lines[r].strip() and indent(lines[r]) <= key_ind:
                    break
                if lines[r].strip() == "run:":
                    for s in range(r + 1, end):
                        if lines[s].strip() and indent(lines[s]) <= indent(lines[r]):
                            break
                        m = SHELL.match(lines[s])
                        if m and indent(lines[s]) > indent(lines[r]):
                            return m.group(1)
    return None


def job_default(lines, i):
    """The shell the job holding line i, or else the workflow, gives its steps by `defaults:`, or None."""
    jobs = next((k for k in range(i, -1, -1) if lines[k].rstrip() == "jobs:"), None)
    if jobs is not None:
        kids = [k for k in range(jobs + 1, i) if lines[k].strip() and not lines[k].lstrip().startswith("#")]
        if kids:
            job_ind = indent(lines[kids[0]])
            job = max(k for k in kids if indent(lines[k]) == job_ind)
            end = next((k for k in range(job + 1, len(lines))
                        if lines[k].strip() and indent(lines[k]) <= job_ind), len(lines))
            body = [k for k in range(job + 1, end) if lines[k].strip()]
            if body:
                shell = default_shell(lines, job + 1, end, indent(lines[body[0]]))
                if shell:
                    return shell
    return default_shell(lines, 0, len(lines), 0)


def blocks(lines):
    """(line number of `run: |`, the block's text, the shell GitHub runs it with or None) for each run block."""
    found = []
    for i, line in enumerate(lines):
        m = RUN.match(line)
        if not m:
            continue
        # The step's keys sit at the run key's column: two past the dash when the step starts with it (`- run: |`).
        first = line.lstrip().startswith("- ")
        ind = len(m.group(1)) + (2 if first else 0)
        body, j = [], i + 1
        while j < len(lines) and (not lines[j].strip() or indent(lines[j]) > ind):
            body.append(lines[j])
            j += 1
        # The step's own `shell:` key, if any: at the run key's column, between the step's start and its end.
        shell = None
        k = i - 1
        while not first and k >= 0 and lines[k].strip():
            s = SHELL.match(lines[k])
            dash = lines[k].lstrip().startswith("- ")
            # A key of this step: at the run key's column, or the step's first key, after its dash (`- shell: pwsh`).
            if s and (indent(lines[k]) == ind and not dash or dash and indent(lines[k]) + 2 == ind):
                shell = s.group(1)
            if dash or indent(lines[k]) < ind:
                break
            k -= 1
        for line_j in lines[j:]:
            if not line_j.strip():
                continue
            if indent(line_j) != ind or line_j.lstrip().startswith("- "):
                break
            s = SHELL.match(line_j)
            if s:
                shell = s.group(1)
        found.append((i + 1, "\n".join(body), shell or job_default(lines, i)))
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
            # sh's syntax is a subset of bash's, so bash -n covers an sh block too.
            if shell and not (shell.startswith("bash") or shell == "sh" or shell.startswith("sh ")):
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
