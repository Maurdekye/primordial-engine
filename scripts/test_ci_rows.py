"""Self-test of scripts/ci_rows.py: python -I scripts/test_ci_rows.py. Builds nothing; plays both sides in a scratch
repository with cargo replaced by canned output."""
import contextlib
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("ci_rows", os.path.join(HERE, "ci_rows.py"))
R = importlib.util.module_from_spec(spec)
sys.dont_write_bytecode = True
spec.loader.exec_module(R)


def argv(s, kind="pass"):
    return " ".join(R.test_args(s.split(), kind))


class Rules(unittest.TestCase):
    def bad(self, *a, **kw):
        self.assertRaises(R.Bad, *a, **kw)

    def test_a_test_row_is_locked_and_runs_every_target(self):
        self.assertEqual(argv("cargo test -p a --lib -- x::"), "test -p a --lib --locked --no-fail-fast -- x::")

    def test_only_cargo_test_and_only_with_a_crate(self):
        for s in ("cargo run -p a", "cargo +nightly test -p a", "bash -c x", "cargo test", "cargo test -p a --no-run", "cargo test -p a -- --show-output",
                  "cargo test -p a -q", "cargo test -p a -- --format=json"):
            self.bad(argv, s)

    def test_one_is_one_named_test_of_one_target(self):
        self.assertEqual(argv("cargo test -p a --lib -- m::t", "one"),
                         "test -p a --lib --locked --no-fail-fast -- m::t --exact --include-ignored")
        for s in ("cargo test -p a -- m::t", "cargo test -p a --lib", "cargo test -p a --lib -- t u", "cargo test -p a --lib -- m::",
                  "cargo test --workspace --lib -- t", "cargo test -p a --lib m::x -- m::t", "cargo test -p a --lib --test b -- t", "cargo test -p a -p b --lib -- t", "cargo test -p a --lib -- t --skip x"):
            self.bad(argv, s, "one")

    def row(self, **kw):
        return dict({"name": "check 1", "kind": "check", "platform": "linux-x64", "tree": "0" * 40, "patch": None}, **kw)

    def test_a_check_push_can_t_run_a_test(self):
        self.assertEqual(R.checked(self.row(crates=["pe-app"], features=["logic"]), "check"),
                         ["check", "--locked", "--all-targets", "-p", "pe-app", "--features", "logic"])
        for r in (self.row(kind="pass", args=["test", "-p", "a"]), self.row(kind="one", args=["test", "-p", "a", "--lib", "--", "t"]),
                  self.row(crates=["--config=x"]), self.row(crates=[]), self.row(crates=["a"], features=["--tests"])):
            self.bad(R.checked, r, "check")

    def test_a_joint_push_has_its_limit(self):
        rows = {"one": self.row(kind="one", name="one 1", args=["test", "-p", "a", "--lib", "--", "t"]), "check": self.row(crates=["a"])}
        for kind, most in (("one", 8), ("check", 12)):
            with tempfile.TemporaryDirectory() as d:
                for n in (1, most, most + 1):
                    with open(os.path.join(d, "rows.json"), "w", encoding="utf-8") as f:
                        json.dump({"rows": [rows[kind]] * n}, f)
                    if n <= most:
                        self.assertEqual(len(R.load(d, kind)), n)
                    else:
                        self.bad(R.load, d, kind)

    def test_a_red_names_its_tests_and_nothing_else_does(self):
        r = self.row(kind="red", name="red 1", args=["test", "-p", "a"])
        self.bad(R.checked, r, "rows")
        R.checked(dict(r, fails=["m::t"]), "rows")
        self.bad(R.checked, dict(r, kind="pass", fails=["m::t"]), "rows")
        self.bad(R.checked, dict(r, fails=["m::t"], patch="../t1.patch"), "rows")

    def test_only_a_linux_test_row_can_need_valgrind(self):
        r = self.row(kind="pass", name="pass 1", args=["test", "-p", "a"], needs=["valgrind"])
        R.checked(r, "rows")
        for x in (dict(r, platform="windows-x64"), dict(r, needs=["curl"]), dict(r, needs="valgrind"), dict(r, needs=["valgrind", "curl"])):
            self.bad(R.checked, x, "rows")
        self.bad(R.checked, self.row(crates=["a"], needs=["valgrind"]), "check")
        self.bad(R.parse, "pass tip\n  needs curl")

    def test_branches(self):
        self.assertEqual(R.kind_of("ci/check-1222104500"), "check")
        for b in ("ci/batch-1", "main", "ci/rows-", "ci/rows-A", "ci/rows-1/x"):
            self.bad(R.kind_of, b)

    def test_a_spec_that_can_t_be_read_names_its_line(self):
        for s in ("run cargo test", "red", "red a b", "each x", "pass tip\n  fail x"):
            self.bad(R.parse, s)


class Judging(unittest.TestCase):
    RED = {"kind": "red", "fails": ["t::guard"]}
    FAIL = ["test m::t::guard ... FAILED", "test m::t::other ... ok", "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0"]

    def ok(self, row, rc, lines):
        return R.judge(row, rc, lines)[0]

    def test_a_red_fails_by_its_named_test(self):
        self.assertTrue(self.ok(self.RED, 101, self.FAIL))
        self.assertFalse(self.ok(self.RED, 0, ["test result: ok. 2 passed; 0 failed; 0"]), "it passed")
        self.assertFalse(self.ok(self.RED, 101, ["error[E0425]: cannot find value"]), "it doesn't compile")
        self.assertFalse(self.ok({"kind": "red", "fails": ["another"]}, 101, self.FAIL), "another test failed")
        self.assertFalse(self.ok({"kind": "red", "fails": ["uard"]}, 101, self.FAIL), "a part of a word is no name")

    def test_a_red_without_its_renderer_shows_nothing(self):
        want = "SKIPPED: m::t::guard (a.rs:1): no software adapter (x), but PE_RENDER_EXPECT lists Adapter"
        ok, say = R.judge(self.RED, 101, [*self.FAIL, want])
        self.assertFalse(ok)
        self.assertIn("want of a renderer", say)
        with open(os.path.join(os.path.dirname(R.__file__), "..", "crates/pe-render/src/testing.rs"), encoding="utf-8") as f:
            self.assertIn('but {EXPECT} lists {need:?}', f.read(), "the words judge looks for are skip's")

    def test_more_failures_are_told(self):
        ok, say = R.judge(self.RED, 101, [*self.FAIL, "---- m::t::extra stdout ----"])
        self.assertTrue(ok)
        self.assertIn("also failed: m::t::extra", say)

    def test_a_red_with_nocapture_is_named_by_the_list_at_the_end(self):
        """--nocapture puts the test's output between its name and FAILED: the list before the result line names it."""
        lines = ["test m::t::guard ... settled after 36 s", "FAILED", "", "failures:", "", "failures:", "    m::t::guard", "",
                 "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 9 filtered out; finished in 1.00s"]
        ok, say = R.judge(self.RED, 101, lines)
        self.assertTrue(ok, say)
        # Not the list right before the result line, or not as long as the result says: it names nothing.
        self.assertFalse(R.judge(self.RED, 101, [*lines[:7], "something else", *lines[7:]])[0])
        self.assertFalse(R.judge(self.RED, 101, [*lines[:-1], lines[-1].replace("1 failed", "2 failed")])[0])

    def test_a_pass_row_ran_something(self):
        self.assertTrue(self.ok({"kind": "pass"}, 0, ["test result: ok. 2 passed; 0 failed; 0"]))
        self.assertFalse(self.ok({"kind": "pass"}, 0, ["test result: ok. 0 passed; 0 failed; 5"]))
        self.assertFalse(self.ok({"kind": "pass"}, 101, self.FAIL))

    def test_one_ran_exactly_one(self):
        self.assertTrue(self.ok({"kind": "one"}, 0, ["test result: ok. 1 passed; 0 failed; 0", "test result: ok. 0 passed; 0 failed; 0"]))
        self.assertFalse(self.ok({"kind": "one"}, 0, ["test result: ok. 0 passed; 0 failed; 0"]))
        self.assertFalse(self.ok({"kind": "one"}, 101, self.FAIL[:1] + ["test result: FAILED. 0 passed; 1 failed; 0"]))


class Status(unittest.TestCase):
    def test_rows_that_shared_a_job_are_told_by_name_and_in_order(self):
        said = [{"title": f"check {k} on linux-x64", "message": m} for k, m in ((10, "compiles\ncargo c"), (9, "doesn't compile\ncargo b\nerror: x"))]
        self.assertEqual(R.told("check 9 10, linux-x64", [{"title": None, "message": "Process completed"}, *said]),
                         ["check 9: doesn't compile", "  cargo b", "  error: x", "check 10: compiles", "  cargo c"])

    def test_a_row_alone_in_its_job_is_told_as_before(self):
        self.assertEqual(R.told("pass 1 tip, linux-x64", [{"title": "pass 1 tip on linux-x64", "message": "3 tests passed\ncargo t"}]),
                         ["3 tests passed", "  cargo t"])


class RoundTrip(unittest.TestCase):
    """pack, then the hosted side, on Windows' line-ending settings too."""

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.repo = os.path.join(self.dir, "repo")
        os.mkdir(self.repo)
        self.back = os.getcwd()
        os.chdir(self.repo)
        self.env = dict(os.environ)
        for k in [k for k in os.environ if k.startswith("GIT_") or k in ("GITHUB_ACTIONS", "GITHUB_STEP_SUMMARY")]:
            del os.environ[k]
        for role in ("AUTHOR", "COMMITTER"):
            os.environ.update({f"GIT_{role}_NAME": "t", f"GIT_{role}_EMAIL": "t@invalid"})
        R.git("init", "-q", "-b", "main")
        R.git("config", "core.autocrlf", "true")
        self.base = self.commit({".gitattributes": b"* text=auto eol=lf\n*.bat text eol=crlf\n", "a.rs": b"one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
                                 "run.bat": b"x\r\n", "gone.rs": b"g\n"})
        self.red = self.commit({"a.rs": b"one\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n", "new.bin": bytes(range(256)), "run.bat": b"y\r\n",
                                "gone.rs": None})
        R.git("checkout", "-q", "-f", self.base)
        self.piece1 = self.commit({"a.rs": b"ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n"})
        self.tip = self.commit({"b.rs": b"b\n"})

    def tearDown(self):
        os.chdir(self.back)
        os.environ.clear()
        os.environ.update(self.env)
        shutil.rmtree(self.dir, onerror=lambda f, p, e: (os.chmod(p, stat.S_IWRITE), f(p)))

    def commit(self, files):
        for name, data in files.items():
            if data is None:
                os.remove(name)
            else:
                os.makedirs(os.path.dirname(name) or ".", exist_ok=True)
                with open(name, "wb") as f:
                    f.write(data)
        R.git("add", "-A")
        R.git("commit", "-q", "-m", "c")
        return R.out("rev-parse", "HEAD")

    def push(self, kind, text):
        """The commit ci_push.sh would push, checked out; returns its rows."""
        with open(os.path.join(self.dir, "spec"), "w", encoding="utf-8") as f:
            f.write(text)
        R.git("checkout", "-q", "-f", self.tip)
        R.pack(kind, self.tip, self.base, os.path.join(self.dir, "spec"), ".ci-rows")
        self.pushed = self.commit({})
        R.git("checkout", "-q", "-f", self.pushed)
        os.environ["GITHUB_REF_NAME"] = f"ci/{kind}-1"
        return R.load(".ci-rows", kind)

    def place(self, i):
        R.git("checkout", "-q", "-f", self.pushed)
        folder = os.path.join(self.dir, "rows")
        shutil.rmtree(folder, ignore_errors=True)
        shutil.copytree(".ci-rows", folder)
        R.prepare(str(i), folder)
        return folder

    def read(self, name):
        with open(name, "rb") as f:
            return f.read()

    def test_each_row_gets_its_tree(self):
        rows = self.push("rows", f"red {self.red}\n run cargo test -p a\n fails t\nred {self.red}\n tree own\n run cargo test -p a\n fails t\n"
                                 "each\n run cargo test -p a\npass tip\n run cargo test -p a\n on linux-x64\n on windows-x64\n")
        self.assertEqual([r["name"] for r in rows], ["red 1", "red 2", "pass 1 piece 1", "pass 2 piece 2", "pass 3 tip", "pass 4 tip"])
        self.place(0)
        self.assertEqual(self.read("a.rs"), b"ONE\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n", "the red's change, on the batch")
        self.assertTrue(os.path.exists("b.rs"))
        self.assertEqual(self.read("new.bin"), bytes(range(256)))
        self.assertEqual(self.read("run.bat"), b"y\r\n")
        self.assertFalse(os.path.exists("gone.rs"))
        self.assertFalse(os.path.exists(".ci-rows"))
        self.place(1)
        self.assertEqual(self.read("a.rs"), b"one\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n", "its own tree")
        self.assertFalse(os.path.exists("b.rs"))
        self.place(2)
        self.assertFalse(os.path.exists("b.rs"), "the first piece alone")
        self.place(4)
        self.assertEqual(R.out("rev-parse", "HEAD^{tree}"), R.out("rev-parse", f"{self.tip}^{{tree}}"))

    def test_the_job_of_a_row_that_needs_valgrind_says_so(self):
        self.push("rows", "pass tip\n run cargo test -p a\n needs valgrind\npass tip\n run cargo test -p a\n")
        said = io.StringIO()
        with contextlib.redirect_stdout(said):
            R.plan("ci/rows-1")
        matrix = json.loads(said.getvalue().splitlines()[0].split("=", 1)[1])
        self.assertEqual([j["valgrind"] for j in matrix["include"]], [True, False])

    def test_a_red_already_undone_by_the_batch_keeps_its_own_tree(self):
        rows = self.push("rows", f"red {self.piece1}\n run cargo test -p a\n fails t\n")
        self.assertEqual(rows[0]["tree"], R.out("rev-parse", f"{self.piece1}^{{tree}}"))

    def test_a_patch_that_doesn_t_give_the_row_s_tree_is_refused(self):
        self.push("rows", f"red {self.red}\n run cargo test -p a\n fails t\n")
        folder = os.path.join(self.dir, "rows")
        shutil.copytree(".ci-rows", folder)
        with open(os.path.join(folder, "t1.patch"), "rb") as f:
            data = f.read()
        with open(os.path.join(folder, "t1.patch"), "wb") as f:
            f.write(data.replace(b"+SEVEN", b"+EIGHT"))
        self.assertRaises(R.Bad, R.prepare, "0", folder)

    def test_a_check_branch_refuses_a_test_row(self):
        self.push("rows", "pass tip\n run cargo test -p a\n")
        self.assertRaises(R.Bad, R.plan, "ci/check-1")

    def matrix(self, kind="rows"):
        said = io.StringIO()
        with contextlib.redirect_stdout(said):
            R.plan(f"ci/{kind}-1")
        return json.loads(said.getvalue().splitlines()[0].split("=", 1)[1])["include"]

    def test_reds_that_build_alike_share_a_job_and_nothing_else_does(self):
        red = f"red {self.red}\n run cargo test -p "
        self.push("rows", red + "a --lib -- x\n fails x\n" + "pass tip\n run cargo test -p a --lib\n" + red + "a --test two -- y\n fails y\n"
                  + red + "a --release --lib\n fails x\n" + red + "a --lib\n fails x\n on windows-x64\n" + red + "a --lib\n fails x\n needs valgrind\n"
                  + red + "b --lib\n fails x\n" + red + "a --lib --features f\n fails x\n" + "pass tip\n run cargo test -p a --lib\n")
        self.assertEqual([(j["i"], j["name"], j["platform"], j["valgrind"]) for j in self.matrix()], [
            ("0,2", "red 1 2", "linux-x64", False), ("1", "pass 1 tip", "linux-x64", False), ("3", "red 3", "linux-x64", False),
            ("4", "red 4", "windows-x64", False), ("5", "red 5", "linux-x64", True), ("6", "red 6", "linux-x64", False),
            ("7", "red 7", "linux-x64", False), ("8", "pass 2 tip", "linux-x64", False)])

    def test_a_job_takes_no_more_reds_than_its_limit(self):
        red, check = f"red {self.red}\n run cargo test -p a\n fails t\n", f"check {self.red}\n crates a\n"
        for kind, row, n, want in (("rows", red, 8, [8]), ("rows", red, 9, [4, 5]), ("rows", red, 17, [5, 6, 6]),
                                   ("check", check, 4, [4]), ("check", check, 12, [4, 4, 4])):
            shutil.rmtree(".ci-rows", ignore_errors=True)
            self.push(kind, row * n)
            jobs = [j["i"].split(",") for j in self.matrix(kind)]
            self.assertEqual([len(j) for j in jobs], want)
            self.assertEqual(sorted(int(i) for j in jobs for i in j), list(range(n)), "every row runs once")

    def test_a_red_that_may_build_elsewhere_has_its_own_job(self):
        red = f"red {self.red}\n run cargo test %s\n fails t\n"
        for own in ("--manifest-path a/Cargo.toml", "-p a --target x86_64-unknown-linux-gnu", "-p a --target-dir b", "-p a --config c=1",
                    "--workspace", "-p a --profile q"):
            shutil.rmtree(".ci-rows", ignore_errors=True)
            self.push("rows", red % own * 2 + red % "-p a --tests" + red % "-p a --test b")
            self.assertEqual([j["i"] for j in self.matrix()], ["0", "1", "2,3"], own)

    def test_checks_of_one_platform_share_a_job(self):
        self.push("check", f"check {self.red}\n crates a\n on linux-x64\n on windows-x64\ncheck {self.piece1}\n crates b c\n features f\n")
        self.assertEqual([(j["i"], j["name"], j["platform"]) for j in self.matrix("check")],
                         [("0,2", "check 1 3", "linux-x64"), ("1", "check 2", "windows-x64")])

    def test_single_tests_never_share_a_job(self):
        self.push("one", f"one {self.red}\n run cargo test -p a --lib -- t\n" * 3)
        self.assertEqual([j["i"] for j in self.matrix("one")], ["0", "1", "2"])

    def test_a_red_with_another_toolchain_has_its_own_job(self):
        R.git("checkout", "-q", "-f", self.base)
        other = self.commit({"rust-toolchain.toml": b"x\n"})
        self.push("rows", f"red {self.red}\n run cargo test -p a\n fails t\nred {other}\n run cargo test -p a\n fails t\n"
                          f"red {self.red}\n run cargo test -p a\n fails t\n")
        self.assertEqual([j["i"] for j in self.matrix()], ["0,2", "1"])

    def test_reds_of_one_crate_stand_together(self):
        reds = []
        for k in range(10):
            R.git("checkout", "-q", "-f", self.tip)
            reds.append(self.commit({f"crates/{'xy'[k % 2]}/{k}.rs": b"x\n"}))
        self.push("rows", "".join(f"red {c}\n run cargo test -p a\n fails t\n" for c in reds))
        self.assertEqual([j["i"] for j in self.matrix()], ["0,2,4,6,8", "1,3,5,7,9"])

    def lane_of(self, says):
        """Runs the push's rows as one job, with a `cargo` that prints what `says` gives for the tree in place; returns the
        exit code, what the job printed and what each cargo saw."""
        folder = os.path.join(self.dir, "rows")
        shutil.rmtree(folder, ignore_errors=True)
        shutil.copytree(".ci-rows", folder)
        n = len(R.load(".ci-rows", "rows"))
        os.makedirs("target", exist_ok=True)
        R.prepare("0", folder)
        real, saw = subprocess.Popen, []

        def popen(a, **kw):
            if a[0] != "cargo":
                return real(a, **kw)
            known = "target/debug/.fingerprint"
            saw.append({"tree": R.out("rev-parse", "HEAD^{tree}"), "tmp": kw["env"]["TMPDIR"], "left": os.path.exists("left.txt"),
                        "known": sorted(os.listdir(known)) if os.path.isdir(known) else None})
            text, code, more = (*says(len(saw)), "")[:3]
            return real([sys.executable, "-I", "-c", f"import sys; sys.stdout.write({text!r}); sys.stdout.flush(); {more}sys.exit({code})"], **kw)

        R.subprocess.Popen = popen
        said = io.TextIOWrapper(io.BytesIO(), encoding="utf-8")
        try:
            with contextlib.redirect_stdout(said):
                code = R.lane(",".join(map(str, range(n))), folder, os.path.join(folder, "out"))
        finally:
            R.subprocess.Popen = real
        said.flush()
        return code, said.buffer.getvalue().decode(), saw

    def test_a_job_s_rows_each_get_their_tree_and_nothing_built_from_the_one_before(self):
        R.git("checkout", "-q", "-f", self.tip)
        manifest = lambda n: b'[package]\nname = "%s"\nversion = "0.1.0"\n' % n
        self.tip = self.commit({"Cargo.toml": b"[workspace]\n", "crates/one/Cargo.toml": manifest(b"pe-one"), "crates/one/src/lib.rs": b"1\n",
                                "crates/two/Cargo.toml": manifest(b"pe-two"), "crates/two/src/lib.rs": b"2\n"})
        reds = []
        for name in ("crates/one/src/lib.rs", "crates/two/src/lib.rs", "crates/two/src/lib.rs"):
            R.git("checkout", "-q", "-f", self.tip)
            reds.append(self.commit({name: b"broken %d\n" % len(reds)}))
        rows = self.push("rows", "".join(f"red {c}\n run cargo test -p a\n fails t\n" for c in reds))
        units = ["other-0123", "pe-one-0123", "pe-one-more-0123", "pe-two-0123", "pe-two-4567"]

        def says(k):
            for u in units:
                os.makedirs(f"target/debug/.fingerprint/{u}", exist_ok=True)
            with open("left.txt", "w") as f:
                f.write("a test wrote this")
            return "test t ... FAILED\n", 101
        code, said, saw = self.lane_of(says)
        self.assertEqual(code, 0, said)
        self.assertEqual([s["tree"] for s in saw], [r["tree"] for r in rows])
        # From the first to the second both packages differ, from the second to the third only pe-two.
        self.assertEqual([s["known"] for s in saw], [None, ["other-0123", "pe-one-more-0123"], ["other-0123", "pe-one-0123", "pe-one-more-0123"]])
        self.assertEqual([s["left"] for s in saw], [False] * 3)
        self.assertEqual(len({s["tmp"] for s in saw}), 3)
        self.assertIn("3 of 3 rows did what they must", said)

    def test_one_wrong_row_fails_its_job_and_the_others_still_run(self):
        self.push("rows", f"red {self.red}\n run cargo test -p a\n fails t\n" * 3)
        code, said, saw = self.lane_of(lambda k: [("test t ... FAILED\n", 101), ("test result: ok. 1 passed; 0 failed;\n", 0), ("test t ... FAILED\n", 101)][k - 1])
        self.assertEqual((code, len(saw)), (1, 3))
        for line in ("OK   red 1", "FAIL red 2", "OK   red 3", "2 of 3 rows did what they must"):
            self.assertIn(line, said)

    def test_a_row_that_never_ends_fails_and_the_next_goes_on(self):
        self.push("rows", f"red {self.red}\n run cargo test -p a\n fails t\n" * 3)
        keep, R.LONGEST = R.LONGEST, 5 / 60
        try:
            code, said, saw = self.lane_of(lambda k: ("test t ... FAILED\n", 101, "import time; time.sleep(600); " if k == 2 else ""))
        finally:
            R.LONGEST = keep
        self.assertEqual((code, len(saw)), (1, 3))
        self.assertIn("FAIL red 2 on linux-x64: ran too long", said)
        self.assertIn("2 of 3 rows did what they must", said)

    def test_a_process_left_behind_with_the_output_open_holds_nobody_up(self):
        self.push("rows", f"red {self.red}\n run cargo test -p a\n fails t\n" * 2)
        leave = "import subprocess; subprocess.Popen([sys.executable, '-I', '-c', 'import time; time.sleep(100)'], cwd=sys.prefix); "
        start = time.monotonic()
        code, said, saw = self.lane_of(lambda k: ("test t ... FAILED\n", 101, leave if k == 1 else ""))
        self.assertEqual((code, len(saw)), (0, 2), said)
        self.assertLess(time.monotonic() - start, 90)

    def test_a_row_that_can_t_be_put_in_place_fails_and_the_next_goes_on(self):
        R.git("checkout", "-q", "-f", self.tip)
        other = self.commit({"b.rs": b"broken\n"})
        self.push("rows", "".join(f"red {c}\n run cargo test -p a\n fails t\n" for c in (self.red, other, self.red)))
        with open(".ci-rows/t2.patch", "rb") as f:
            data = f.read()
        with open(".ci-rows/t2.patch", "wb") as f:
            f.write(data.replace(b"+broken", b"+other!"))
        os.environ["GITHUB_ACTIONS"] = "true"
        code, said, saw = self.lane_of(lambda k: ("test t ... FAILED\n", 101))
        self.assertEqual((code, len(saw)), (1, 2))
        self.assertIn("::error title=red 2 on linux-x64::ERROR: the patched tree is", said)
        self.assertEqual(said.count("::notice title=red"), 2)

    def test_run_judges_what_cargo_printed(self):
        self.push("rows", f"red {self.red}\n run cargo test -p a\n fails guard\n")
        folder = self.place(0)
        real = subprocess.Popen
        for text, code, want in (("test guard ... FAILED\r\n", 101, 0), ("error: no\n", 101, 1), ("test result: ok. 1 passed; 0 failed;\n", 0, 1)):
            canned = f"import sys; sys.stdout.write({text!r}); sys.exit({code})"
            R.subprocess.Popen = lambda a, **kw: real([sys.executable, "-I", "-c", canned], **kw)
            try:
                self.assertEqual(R.run("0", folder, os.path.join(folder, "out")), want)
            finally:
                R.subprocess.Popen = real


if __name__ == "__main__":
    unittest.main()
