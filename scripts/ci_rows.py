"""Rows on hosted runners (.github/workflows/rows.yml): the test runs beside a batch's own checks.

A row is one cargo command on one tree. Three kinds of push, told apart by the branch, never land:
  ci/rows-<batch>  a batch's red commits, which must fail by the tests they name, and its extra rows, which must pass;
                   also one command on each commit of a batch, to find the piece that broke it
  ci/one-<time>    one named test on one commit, to look into a failure; a push may carry several builders', a job each
  ci/check-<time>  `cargo check` of single pieces: this kind can't run a test
Every row has a job of its own on a fresh machine, but two kinds share one, a few after another (LANE), because nearly
all of their time goes into compiling what they have in common (lanes and between below): a batch's reds that build the
same packages alike, and the checks for one platform. A test that must pass never shares one. A row that shares its job
is ended after LONGEST minutes and fails, and the next goes on. On Linux whatever its tests left running is ended too; on
Windows such a process can keep the next row from building, which turns that one wrongly red, never wrongly right.
The pushed commit is the batch's tree (for one- and check-, the published main's) plus .ci-rows/: rows.json, and a patch
from that tree to each row's. So the publication and secret checks, which read the pushed commit, read every row too.

  python -I scripts/ci_rows.py pack <kind> <candidate> <base> <spec file> <out folder>    (locally: ci_push.sh calls it)
  python -I scripts/ci_rows.py plan <branch>                   (hosted: checks rows.json, prints the job matrix)
  python -I scripts/ci_rows.py prepare <index> <rows folder>   (hosted: puts the row's tree in place)
  python -I scripts/ci_rows.py run <index> <rows folder> <out folder>       (hosted: runs it and judges it)
  python -I scripts/ci_rows.py lane <index,index,...> <rows folder> <out folder>   (hosted: a job's rows, one after
                                                                another; the first one's tree is already in place)
  python -I scripts/ci_rows.py status <branch> [--token-file <file>]        (the run's state and each row's result)

The spec file: blocks of lines, a row each. `#` starts a comment.
  red <commit>              its tree: the commit's change on top of the batch where that applies cleanly, else its own
    run cargo test -p pe-app --lib -- home::
    fails home::tests::a_newer_home_is_refused      (one line each; at least one; a trailing part of the name will do)
    on windows-x64          (default linux-x64; two lines for both)
    tree own                (the commit's own tree, whatever applies)
    needs valgrind          (any test row, linux-x64 only: valgrind is installed first)
  pass <commit>|tip         must pass, and run at least one test
    run cargo test -p pe-app --release --lib -- --ignored a_long_row
  each                      as pass, on every commit of the batch, first to last
    run cargo test ...
  one <commit>              must be the one test it runs; the only kind a ci/one- push takes
    run cargo test -p pe-net --lib -- core::tests::a_name
  check <commit>            the only kind a ci/check- push takes
    crates pe-app pe-world
    features logic          (optional)
Exit 0 fine, 1 a row didn't do what it must (or status: red), 2 an error, 3 status: not finished.
"""
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import threading

KINDS = {"rows": {"red", "pass"}, "one": {"one"}, "check": {"check"}}
LIMIT = {"rows": 32, "one": 8, "check": 12}     # rows a push (ci_try.sh sends up all that wait for one in one push)
PARALLEL = {"rows": 6, "one": 4, "check": 6}    # jobs at once, so the batches' own checks don't wait
LANE = {"red": 8, "check": 4}                   # rows a job, at most (GitHub keeps 10 annotations of a kind a step)
LONGEST = 40                                    # minutes for a row that shares its job (rows.yml's limit holds 8 of them)
OSES = {"linux-x64": "ubuntu-latest", "windows-x64": "windows-latest"}
ZERO_NAME = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")
TEST_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*(::[A-Za-z_][A-Za-z0-9_]*)*")
ARG = re.compile(r"[\x21-\x7e]{1,200}")
MAX_PATCH = 16_000_000  # bytes; a branch may stand far from the published main, and every scan reads all of it
REPO = "Maurdekye/primordial-engine"


class Bad(Exception):
    pass


def git(*args, data=None, env=None, ok=(0,)):
    r = subprocess.run(["git", *args], capture_output=True, input=data, env=env)
    if r.returncode not in ok:
        raise Bad(f"git {' '.join(args)[:200]} failed: {r.stderr.decode('utf-8', 'replace').strip()[:400]}")
    return r


def out(*args, **kw):
    return git(*args, **kw).stdout.decode("utf-8", "replace").strip()


# --- What a row may say. The local side and the hosted side both check it.

def test_args(argv, kind):
    """The cargo arguments of a test row, --locked and --no-fail-fast added; raises Bad for anything else."""
    if argv[:2] != ["cargo", "test"]:
        raise Bad(f"a row runs `cargo test ...`, not `{' '.join(argv)[:80]}`")
    argv = argv[1:]
    if not all(ARG.fullmatch(a) for a in argv):
        raise Bad("an argument is empty, too long, or holds a space or a character outside ASCII")
    cut = argv.index("--") if "--" in argv else len(argv)
    cargo, tests = argv[:cut], argv[cut + 1:]
    if not any(a in ("-p", "--package", "--workspace", "--manifest-path") for a in cargo):
        raise Bad("name the crate: -p <crate>")
    if "--no-run" in cargo:
        raise Bad("--no-run runs no test")
    # These change what is printed, which is what a row is judged by.
    for a in argv:
        if a in ("--show-output", "-q", "--quiet", "--list", "-Z") or a.startswith(("--format", "--message-format")):
            raise Bad(f"a row doesn't take {a}: it changes the output that judges it")
    if kind == "one":
        rest, seen = cargo[1:], []
        while rest:
            a = rest.pop(0)
            seen.append(a)
            if a in ("-p", "--test", "--bin", "--features"):
                if not rest or not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_,/-]*", rest.pop(0)):
                    raise Bad(f"a `one` row's {a} needs a plain value")
            elif a not in ("--lib", "--release", "--locked", "--no-fail-fast", "--no-default-features"):
                raise Bad(f"a `one` row doesn't take {a} before `--`")
        if seen.count("-p") != 1:
            raise Bad("a `one` row names one crate with -p")
        if sum(seen.count(t) for t in ("--lib", "--test", "--bin")) != 1:
            raise Bad("a `one` row names one target: --lib, --test <file> or --bin <name>")
        names = [a for a in tests if not a.startswith("-")]
        if len(names) != 1 or not TEST_NAME.fullmatch(names[0]):
            raise Bad("a `one` row names one test in full after `--`")
        extra = [a for a in tests if a.startswith("-") and a not in ("--exact", "--ignored", "--include-ignored", "--nocapture")
                 and not re.fullmatch(r"--test-threads=\d+", a)]
        if extra:
            raise Bad(f"a `one` row doesn't take {' '.join(extra)}")
        if "--exact" not in tests:
            tests.append("--exact")
        if "--ignored" not in tests and "--include-ignored" not in tests:
            tests.append("--include-ignored")
    if "--locked" not in cargo:
        cargo.append("--locked")
    if "--no-fail-fast" not in cargo:
        cargo.append("--no-fail-fast")
    return cargo + (["--", *tests] if tests else [])


def check_args(crates, features):
    if not crates or not all(ZERO_NAME.fullmatch(c) for c in crates + features):
        raise Bad("a check row names its crates: `crates pe-app pe-world`")
    args = ["check", "--locked", "--all-targets", "--keep-going"]
    for c in crates:
        args += ["-p", c]
    return args + (["--features", ",".join(features)] if features else [])


def checked(row, kind):
    """One row of rows.json, checked against what a <kind> push may hold; its cargo arguments are rebuilt, not trusted."""
    if row.get("kind") not in KINDS[kind]:
        raise Bad(f"a ci/{kind}- push takes no {row.get('kind')!r} row")
    if row.get("platform") not in OSES:
        raise Bad(f"platform {row.get('platform')!r}")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9 ._-]{0,60}", row.get("name", "")):
        raise Bad(f"name {row.get('name')!r}")
    if not re.fullmatch(r"[0-9a-f]{40}", row.get("tree", "")):
        raise Bad("a row needs its tree")
    if row.get("patch") is not None and not re.fullmatch(r"t\d{1,3}\.patch", row["patch"]):
        raise Bad(f"patch {row.get('patch')!r}")
    if row["kind"] == "check":
        args = check_args(list(row.get("crates", [])), list(row.get("features", [])))
    else:
        args = test_args(["cargo", *row.get("args", [])], row["kind"])
    fails = row.get("fails", [])
    if (row["kind"] == "red") != bool(fails) or not all(TEST_NAME.fullmatch(f) for f in fails):
        raise Bad("a red row, and only a red row, names the tests that must fail")
    if row.get("needs", []) not in ([], ["valgrind"]):
        raise Bad(f"a row can need valgrind, not {row['needs']!r}")
    if row.get("needs") and (row["kind"] == "check" or row["platform"] != "linux-x64"):
        raise Bad("only a test row on linux-x64 can need valgrind")
    return args


def load(folder, kind):
    with open(os.path.join(folder, "rows.json"), encoding="utf-8") as f:
        rows = json.load(f)["rows"]
    if not 1 <= len(rows) <= LIMIT[kind]:
        raise Bad(f"{len(rows)} rows; a ci/{kind}- push takes 1 to {LIMIT[kind]}")
    for r in rows:
        r["argv"] = checked(r, kind)
    return rows


def kind_of(branch):
    m = re.fullmatch(r"(?:refs/heads/)?ci/(rows|one|check)-[a-z0-9-]{1,40}", branch)
    if not m:
        raise Bad(f"{branch!r} isn't a rows branch")
    return m.group(1)


# --- pack, locally

def parse(text):
    blocks = []
    for n, line in enumerate(text.splitlines(), 1):
        words = line.split("#", 1)[0].split()
        if not words:
            continue
        head, rest = words[0], words[1:]
        if head in ("red", "pass", "one", "check") and len(rest) == 1 or head == "each" and not rest:
            blocks.append({"kind": head, "commit": rest[0] if rest else None, "line": n, "run": None, "fails": [],
                           "on": [], "own": False, "crates": [], "features": [], "needs": []})
            continue
        if not blocks:
            raise Bad(f"line {n}: a block starts with red, pass, each, one or check")
        b = blocks[-1]
        if head == "run" and rest and b["run"] is None:
            b["run"] = shlex.split(line.split("#", 1)[0].strip()[3:])
        elif head == "fails" and len(rest) == 1:
            b["fails"].append(rest[0])
        elif head == "on" and len(rest) == 1:
            b["on"].append(rest[0])
        elif head == "needs" and rest == ["valgrind"]:
            b["needs"] = rest
        elif head == "tree" and rest == ["own"]:
            b["own"] = True
        elif head in ("crates", "features") and rest:
            b[head] += rest
        else:
            raise Bad(f"line {n}: can't read `{line.strip()[:80]}`")
    return blocks


def red_tree(commit, candidate, own):
    """A red's tree: its own change on top of the batch where that applies and changes something, else its own tree."""
    tree = out("rev-parse", f"{commit}^{{tree}}")
    if own:
        return tree, "its own tree"
    parents = out("rev-list", "--parents", "-n", "1", commit).split()[1:]
    if len(parents) == 1:
        r = git("merge-tree", "--write-tree", "--no-messages", f"--merge-base={parents[0]}", candidate, commit, ok=(0, 1))
        if r.returncode == 0:
            on = r.stdout.decode().split()[0]
            if on != out("rev-parse", f"{candidate}^{{tree}}"):
                return on, "its change on the batch"
    return tree, "its own tree (its change doesn't apply to the batch, or changes nothing there)"


def pack(kind, candidate, base, spec, folder):
    if kind not in KINDS:
        raise Bad(f"kind {kind!r}")
    with open(spec, encoding="utf-8") as f:
        blocks = parse(f.read())
    candidate = out("rev-parse", "--verify", f"{candidate}^{{commit}}")
    start = out("rev-parse", f"{candidate}^{{tree}}")
    rows, notes, counts = [], [], {}
    for b in blocks:
        try:
            if b["kind"] == "each":
                pieces = out("rev-list", "--reverse", "--first-parent", f"{base}..{candidate}").split()
                trees = [(f"piece {i}", out("rev-parse", f"{c}^{{tree}}"), out("log", "-1", "--format=%h %s", c))
                         for i, c in enumerate(pieces, 1)]
            elif b["commit"] == "tip":
                trees = [("tip", start, "the batch's tip")]
            else:
                c = out("rev-parse", "--verify", f"{b['commit']}^{{commit}}")
                if b["kind"] == "red":
                    tree, how = red_tree(c, candidate, b["own"])
                else:
                    tree, how = out("rev-parse", f"{c}^{{tree}}"), "its own tree"
                trees = [("", tree, f"{out('log', '-1', '--format=%h %s', c)}: {how}")]
            for what, tree, note in trees:
                for platform in b["on"] or ["linux-x64"]:
                    k = {"each": "pass"}.get(b["kind"], b["kind"])
                    counts[k] = counts.get(k, 0) + 1
                    row = {"name": f"{k} {counts[k]}" + (f" {what}" if what else ""), "kind": k, "platform": platform, "tree": tree}
                    if k == "check":
                        if b["run"] or b["fails"]:
                            raise Bad("a check row takes crates, features and on, nothing else")
                        row.update(crates=b["crates"], features=b["features"])
                    else:
                        if not b["run"] or b["crates"] or b["features"]:
                            raise Bad("a test row needs its `run cargo test ...` line, and takes no crates or features line")
                        row["args"] = b["run"][1:] if b["run"][:1] == ["cargo"] else b["run"]
                    if b["fails"]:
                        row["fails"] = b["fails"]
                    if b["needs"]:
                        row["needs"] = b["needs"]
                    checked(row, kind)
                    rows.append(row)
                    notes.append(note)
        except Bad as e:
            raise Bad(f"the block at line {b['line']}: {e}") from None
    if not 1 <= len(rows) <= LIMIT[kind]:
        raise Bad(f"{len(rows)} rows; a {kind} push takes 1 to {LIMIT[kind]}")
    os.makedirs(folder)
    patches = {start: None}
    for r in rows:
        if r["tree"] not in patches:
            data = git("diff", "--binary", "--full-index", "--no-renames", "--no-ext-diff", "--no-textconv", "--no-color",
                       start, r["tree"]).stdout
            if len(data) > MAX_PATCH:
                raise Bad(f"{r['name']}: its patch has {len(data)} bytes, over {MAX_PATCH}")
            name = f"t{len(patches)}.patch"
            with open(os.path.join(folder, name), "wb") as f:
                f.write(data)
            patches[r["tree"]] = name
        r["patch"] = patches[r["tree"]]
    # Patches keep their bytes: no line-ending conversion, and no diff noise in a listing.
    with open(os.path.join(folder, ".gitattributes"), "w", encoding="utf-8", newline="\n") as f:
        f.write("*.patch -text\n")
    with open(os.path.join(folder, "rows.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump({"rows": rows}, f, indent=1)
        f.write("\n")
    for r, note in zip(rows, notes):
        print(f"  {r['name']} ({r['platform']}, {r['patch'] or 'no patch'}): {note}")
    return 0


# --- hosted

def touched(row, folder):
    """The files the row's patch changes."""
    if not row["patch"]:
        return []
    listed = git("apply", "--numstat", "-z", os.path.abspath(os.path.join(folder, row["patch"]))).stdout
    return [f.split("\t", 2)[2] for f in listed.decode("utf-8", "replace").split("\0") if f]


def lane_key(row, files):
    """What rows must have in common to share a job. For reds that's the platform and all that decides how their packages are
    built, for checks the platform. None for a row that gets a job of its own."""
    if row["kind"] not in LANE or row.get("needs") or any(f.startswith((".cargo/", "rust-toolchain")) for f in files):
        return None
    if row["kind"] == "check":
        return row["platform"], "check"
    # Only what is known to build in target/ may share: `between` forgets builds there and nowhere else. So a row with
    # --manifest-path, --target-dir, --config or anything else has a job of its own.
    cut = row["argv"].index("--") if "--" in row["argv"] else len(row["argv"])
    build, args = [], iter(row["argv"][1:cut])
    for a in args:
        if a in ("-p", "--features"):
            build += [a, next(args, "")]
        elif a in ("--release", "--no-default-features"):
            build.append(a)
        elif a in ("--test", "--bin"):
            next(args, None)
        elif a not in ("--lib", "--tests", "--locked", "--no-fail-fast"):
            return None
    return (row["platform"], *build)


def lanes(rows, folder):
    """The rows' indices, a list for each job. Rows that change the same crates stand next to each other: the less that
    differs between two trees, the less is compiled again."""
    alone, groups = [], {}
    for i, r in enumerate(rows):
        files = touched(r, folder)
        key = lane_key(r, files)
        if key is None:
            alone.append([i])
        else:
            groups.setdefault(key, []).append((sorted({"/".join(f.split("/")[:2]) for f in files}), i))
    for group in groups.values():
        order = [i for _, i in sorted(group)]
        n = -(-len(order) // LANE[rows[order[0]]["kind"]])
        alone += [sorted(order[len(order) * k // n:len(order) * (k + 1) // n]) for k in range(n)]
    return sorted(alone)


def plan(branch):
    kind = kind_of(branch)
    rows = load(".ci-rows", kind)
    include = []
    for lane in lanes(rows, ".ci-rows"):
        first = rows[lane[0]]
        name = first["name"] if len(lane) == 1 else first["kind"] + " " + " ".join(rows[i]["name"].split()[1] for i in lane)
        include.append({"i": ",".join(map(str, lane)), "name": name, "platform": first["platform"],
                        "os": OSES[first["platform"]], "valgrind": "valgrind" in first.get("needs", [])})
    print("matrix=" + json.dumps({"include": include}, separators=(",", ":")))
    print(f"parallel={PARALLEL[kind]}")
    return 0


def row_at(index, folder):
    kind = kind_of(os.environ.get("GITHUB_REF_NAME", ""))
    return load(folder, kind)[int(index)]


def prepare(index, folder):
    row = row_at(index, folder)
    # The pushed commit, which every patch starts from: HEAD only until the job's first row is in place.
    kept = os.path.join(folder, "start")
    if not os.path.exists(kept):
        with open(kept, "w", encoding="ascii") as f:
            f.write(out("rev-parse", "HEAD"))
    with open(kept, encoding="ascii") as f:
        start = f.read()
    env = dict(os.environ, GIT_INDEX_FILE=os.path.abspath(os.path.join(folder, "index")))
    for role in ("AUTHOR", "COMMITTER"):
        env.update({f"GIT_{role}_NAME": "rows", f"GIT_{role}_EMAIL": "rows@invalid"})
    git("read-tree", start, env=env)
    git("rm", "-r", "-q", "--cached", ".ci-rows", env=env)
    if row["patch"]:
        git("apply", "--cached", "--whitespace=nowarn", os.path.abspath(os.path.join(folder, row["patch"])), env=env)
    tree = out("write-tree", env=env)
    if tree != row["tree"]:
        raise Bad(f"the patched tree is {tree}, not the row's {row['tree']}")
    commit = out("commit-tree", tree, "-p", start, "-m", "the row's tree", env=env)
    git("checkout", "-q", "-f", "--detach", commit)
    print(f"ci_rows: {row['name']}: tree {tree} in place")
    return 0


ANSI = re.compile(rb"\x1b\[[0-9;]*m")
FAILED = re.compile(r"^test (\S+)(?: - should panic)? \.\.\. FAILED")
SECTION = re.compile(r"^---- (\S+) stdout ----$")
RESULT = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed;")
LISTED = re.compile(r"^    ([A-Za-z0-9_:]+)$")
NO_RENDERER = "but PE_RENDER_EXPECT lists"  # what pe_render::testing's skip says when it refuses


def judge(row, rc, lines):
    """(did the row do what it must, what to say). A red that doesn't compile, fails by another test, or fails only
    because the machine lacks the renderer (pe_render::testing), didn't."""
    if row["kind"] == "check":
        return rc == 0, "compiles" if rc == 0 else f"doesn't compile (exit {rc})"
    # With --nocapture a test's own output stands between its name and `FAILED`: then only the list after the last
    # `failures:`, right before the result line, names it.
    failed, ran, listed = [], 0, None
    for line in lines:
        m = FAILED.match(line) or SECTION.match(line)
        if m and m.group(1) not in failed:
            failed.append(m.group(1))
        m = RESULT.match(line)
        if m:
            ran += int(m.group(1)) + int(m.group(2))
            if int(m.group(2)) == len(listed or []):
                failed += [f for f in listed or [] if f not in failed]
            listed = None
        elif line == "failures:":
            listed = []
        elif listed is not None and line:
            m = LISTED.match(line)
            listed = [*listed, m.group(1)] if m else None
    if row["kind"] != "red":
        if rc != 0:
            return False, f"failed (exit {rc}): " + (", ".join(failed) or "no failing test named; see the errors")
        if row["kind"] == "one" and ran != 1:
            return False, f"ran {ran} tests, not one: is the name complete?"
        if ran == 0:
            return False, "passed, but ran no test: check the names"
        return True, f"{ran} test{'s' if ran > 1 else ''} passed"
    if rc == 0:
        return False, f"must fail, but passed ({ran} tests ran)"
    if not failed:
        return False, f"must fail by a test, but failed with none (exit {rc}): it may not compile"
    if any(NO_RENDERER in line for line in lines):
        return False, "a test failed for want of a renderer (PE_RENDER_EXPECT), so this shows nothing about its fault"
    hit = {w: [f for f in failed if f == w or f.endswith("::" + w)] for w in row["fails"]}
    missing = [w for w in row["fails"] if not hit[w]]
    other = [f for f in failed if not any(f in h for h in hit.values())]
    tail = f"; also failed: {', '.join(other)}" if other else ""
    if missing:
        return False, f"didn't fail by {', '.join(missing)}{tail}"
    return True, f"failed as it must, by {', '.join(row['fails'])}{tail}"


def package_of(path):
    """The name of the package a file belongs to, by the nearest manifest above it in the tree in place, or None."""
    while "/" in path:
        path = path.rsplit("/", 1)[0]
        try:
            with open(os.path.join(path, "Cargo.toml"), encoding="utf-8") as f:
                m = re.search(r"^\[package\][^\[]*?^name\s*=\s*\"([^\"]+)\"", f.read(), re.M | re.S)
        except OSError:
            continue
        if m:
            return m.group(1)
    return None


def between(index, folder, built):
    """Puts the job's next row in place of the one before it. <built> is the tree of the last row that cargo ran on. Cargo compiles a file again when it's newer than what was
    built from it, and a checkout writes every file that differs anew. No row may be judged by a build of the one before,
    so this doesn't rest on times alone: cargo also forgets every build of a package with a changed file, and so builds it
    and all that depend on it again."""
    prepare(index, folder)
    git("clean", "-f", "-d", "-q", "-e", "/target")
    changed = git("diff", "--name-only", "--no-renames", "-z", built, "HEAD").stdout.decode("utf-8", "replace").split("\0")
    packages = sorted({p for p in map(package_of, changed) if p})
    gone = 0
    for profile in os.listdir("target") if os.path.isdir("target") else []:
        known = os.path.join("target", profile, ".fingerprint")
        for unit in os.listdir(known) if os.path.isdir(known) else []:
            if unit.rsplit("-", 1)[0] in packages:
                shutil.rmtree(os.path.join(known, unit))
                gone += 1
    print(f"ci_rows: {len(changed) - 1} files differ; forgot {gone} builds of {', '.join(packages) or 'no package'}", flush=True)


def lane(indices, folder, outdir):
    """A job's rows. Each is judged and told by itself; one that can't be put in place fails, and the next goes on."""
    indices, bad, built = indices.split(","), 0, out("rev-parse", "HEAD^{tree}")
    if len(indices) == 1:
        return run(indices[0], folder, outdir)
    for n, i in enumerate(indices):
        row = row_at(i, folder)
        print(f"\nci_rows: ===== {row['name']}, {n + 1} of {len(indices)} in this job", flush=True)
        try:
            if n:
                between(i, folder, built)
            # Its own folder for temporary files, so nothing a test left there meets the next row's tests.
            temp = os.path.abspath(os.path.join(folder, f"tmp-{i}"))
            os.makedirs(temp)
            built = row["tree"]
            bad += run(i, folder, os.path.join(outdir, row["name"].replace(" ", "-")), temp) != 0
        except (Bad, OSError) as e:
            bad += 1
            tell(row, False, f"ERROR: {e}")
    print(f"ci_rows: {len(indices) - bad} of {len(indices)} rows did what they must")
    return 1 if bad else 0


def tell(row, ok, message):
    """A row's result as an annotation, which status reads, and in the job's summary."""
    if os.environ.get("GITHUB_ACTIONS") == "true":
        text = message.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
        print(f"::{'notice' if ok else 'error'} title={row['name']} on {row['platform']}::{text}")
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            f.write(f"### {row['name']} on {row['platform']}: {'ok' if ok else 'FAIL'}\n\n```\n{message}\n```\n")
    sys.stdout.flush()


def end(p, group):
    """Ends a row's cargo with all it started; on Linux also what outlived it."""
    if group:
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    elif p.poll() is None:
        subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
        p.kill()


def run(index, folder, outdir, temp=None):
    """One row, whose tree is in place. With <temp>, others may follow it in the job: its tests get that folder for
    temporary files, it is ended after LONGEST minutes, and nothing its tests leave behind holds up the next."""
    row = row_at(index, folder)
    os.makedirs(outdir, exist_ok=True)
    env = dict(os.environ)
    if temp:
        env.update(TMPDIR=temp, TMP=temp, TEMP=temp)
    group = bool(temp) and os.name == "posix"
    for k, v in (("CARGO_PROFILE_DEV_DEBUG", "0"), ("CARGO_INCREMENTAL", "0"), ("CARGO_TERM_COLOR", "never")):
        env.setdefault(k, v)
    print("ci_rows: cargo " + " ".join(row["argv"]), flush=True)
    lines, over = [], threading.Event()
    p = subprocess.Popen(["cargo", *row["argv"]], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env,
                         start_new_session=group)

    log = open(os.path.join(outdir, "row.log"), "wb")

    def read():
        for raw in p.stdout:
            if over.is_set():
                return
            log.write(raw)
            sys.stdout.buffer.write(raw)
            sys.stdout.buffer.flush()
            lines.append(ANSI.sub(b"", raw).decode("utf-8", "replace").rstrip("\r\n"))
    reader, late = threading.Thread(target=read, daemon=True), False
    reader.start()
    if temp:
        try:
            p.wait(LONGEST * 60)
        except subprocess.TimeoutExpired:
            late = True
        end(p, group)
        rc = p.wait()
        reader.join(30)  # a process its tests left behind may hold the output open for good
    else:
        reader.join()
        rc = p.wait()
    over.set()
    log.close()  # here, not in the reader, which may still wait for that process
    lines = lines[:]
    ok, say = judge(row, rc, lines)
    if late:
        ok, say = False, f"ran too long: ended after {LONGEST} minutes, so that the job's other rows get their turn"
    errors = [] if ok else [x for x in dict.fromkeys(lines) if re.match(r"error(\[\w+\])?:|.*panicked at", x)][:20]
    message = "\n".join([say, "cargo " + " ".join(row["argv"]), *(e[:300] for e in errors)])
    print(f"ci_rows: {'OK  ' if ok else 'FAIL'} {row['name']} on {row['platform']}: {say}")
    tell(row, ok, message)
    return 0 if ok else 1


# --- status

def api(path, token):
    import urllib.request
    req = urllib.request.Request(f"https://api.github.com/repos/{REPO}/{path}",
                                 headers={"Accept": "application/vnd.github+json", "User-Agent": "pe-ci-rows"})
    if token:
        req.add_header("Authorization", "Bearer " + token)
    with urllib.request.urlopen(req, timeout=20) as r:
        return json.load(r)


def told(job, annotations):
    """What a job's rows said, as lines, in the rows' order; with each row's name when they shared the job."""
    rows = []
    for a in annotations:
        name = (a.get("title") or "").rsplit(" on ", 1)[0]
        m = re.match(r"(?:red|pass|one|check) (\d+)\b", name)
        if m:
            say = (a.get("message") or "").splitlines() or [""]
            rows.append((int(m.group(1)), ("" if job.startswith(name + ",") else name + ": ") + say[0], say[1:]))
    return [line for _, first, rest in sorted(rows) for line in [first, *("  " + s for s in rest)]]


def status(branch, token_file=None):
    kind_of(branch)
    token = open(token_file, encoding="utf-8").read().strip() if token_file else None
    runs = api(f"actions/workflows/rows.yml/runs?branch={branch}&per_page=5", token)["workflow_runs"]
    if not runs:
        print(f"ROWS {branch} NONE")
        return 3
    r = runs[0]  # the newest; a replaced push cancels the run before it
    state = "RUNNING" if r["status"] != "completed" else "GREEN" if r["conclusion"] == "success" else "RED"
    print(f"ROWS {branch} {state} {r['id']} commit {r['head_sha'][:10]} {r['html_url']}")
    for j in api(f"actions/runs/{r['id']}/jobs?per_page=50", token)["jobs"]:
        print(f"  {j['name']}: {j['conclusion'] or j['status']}")
        if j["conclusion"]:
            for line in told(j["name"], api(f"check-runs/{j['id']}/annotations?per_page=20", token)):
                print("    " + line)
    return {"RUNNING": 3, "GREEN": 0, "RED": 1}[state]


def main(argv):
    cmd, args = (argv[1] if len(argv) > 1 else ""), argv[2:]
    if cmd == "status" and len(args) == 3 and args[1] == "--token-file":
        return status(args[0], args[2])
    want = {"pack": (pack, 5), "plan": (plan, 1), "prepare": (prepare, 2), "run": (run, 3), "lane": (lane, 3), "status": (status, 1)}
    if cmd not in want or len(args) != want[cmd][1]:
        print(__doc__)
        return 2
    return want[cmd][0](*args)


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except (Bad, OSError, ValueError, KeyError) as e:
        print(f"ci_rows: ERROR: {e}")
        sys.exit(2)
