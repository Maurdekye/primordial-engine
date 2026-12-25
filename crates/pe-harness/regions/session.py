"""Sessions of the real game without a window, driven from outside: the players are headless pe-apps on this machine, the lines
between them go through relay.py, and what happens in the world is done and read as an agent would, over the game's own API.

- `Session` starts the players, connects them, cuts and joins their lines, and puts them somewhere.
- `Player` is one game: its console, its scripted hands and body, its API.
- `same_world` compares what the players have, cell by cell (below).

**Comparing worlds of which each has only a part.** The world's things are put in cells of the fixed grid, each with its parts,
and each cell gets a hash of everything in it. Two players must have the same hash for every cell that both have whole, and
every cell must have been compared with somebody's. In a world without a range everybody has every cell. In one with a range
(`Session(range=1)`) the game says which cells it has (`Has`) and which cell a thing lies in, and the world has nobody who
sees all of it.

**Nothing lost, nothing twice.** Two who agree can both lack a thing, or each have another one where the other can't see it. So
the session keeps what the players made and deleted (`Made`), and looks for each thing in all worlds together.
"""
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from collections import Counter

HERE = os.path.dirname(os.path.abspath(__file__))
HOST = "127.0.0.1"
QUIET = {"creationflags": 0x08000000} if os.name == "nt" else {}
# An ordinary line: about 40 ms one way between any two, and a lost packet now and then.
ORDINARY = {"delay_ms": [16, 24], "loss": 0.0025}
# The edge of the cells of things of ordinary size, and how many times its size a thing's cell is wide at least.
CELL, CELLS_PER_SIZE = 32.0, 32.0
# How many whole objects are asked for at once: a page holds 48 KB.
PIECE = 40
# What two players may differ in although they have the same world: when a player or a hand was heard last, and the hash of a
# body's physics, which a game writes only at the frames it signs. The signed frames themselves are compared by the games.
MOMENTARY = {"Player": ("stamp", "span", "moved", "prev_feet", "prev_head", "prev_heading"),
             "Hand": ("stamp", "prev_stamp"), "BodyState": ("digest",)}


class Failed(Exception):
    """The session couldn't be played as the case says: neither a pass nor a fault of what it checks."""


class Refused(Exception):
    """The game refused a call; its answer is the text."""


class NoBody(Refused):
    """The player has no body, or not yet."""


def until(what, seconds, ask, every=0.1):
    """Asks until the answer is true, and gives it back. Whoever has just come in may have no body yet: then it isn't true yet."""
    end = time.monotonic() + seconds
    while True:
        try:
            got = ask()
        except NoBody:
            got = None
        if got:
            return got
        if time.monotonic() > end:
            raise Failed(f"{what}: not within {seconds:g} s")
        time.sleep(every)


def cargo():
    """The cargo of the toolchain this repository uses, for a game that builds scripts. The one on the path may be rustup's,
    which stands in for it and lies in a folder that holds no toolchain."""
    try:
        root = subprocess.run(["rustc", "--print", "sysroot"], cwd=HERE, capture_output=True, text=True, check=True, **QUIET).stdout.strip()
    except (OSError, subprocess.CalledProcessError) as e:
        raise Failed(f"scripts need a Rust toolchain: {e}") from None
    return os.path.join(root, "bin", "cargo" + (".exe" if os.name == "nt" else ""))


def regions():
    """How much of regions a game with a range uses: 1, unless PE_REGIONS says 2. 1 is enough to join and walk. Whoever is silent
    for more than 3 s comes back properly only with 2: with 1 the others go on without them, but what they did meanwhile comes
    in one by one, below what is settled. A fault there says nothing. "own": the game isn't told, for one that has all of regions
    on by itself."""
    return os.environ.get("PE_REGIONS", "1")


class Has:
    """The cells a player has whole. A game lists those with something in them; an empty one within its range it has too, or a
    thing that's missing there would never be noticed. The middle of a range stays an eighth of a cell past the border before it
    follows, so near a border both sides count as possible."""

    def __init__(self, listed, body, reach, guessed=()):
        self.listed, self.body, self.reach, self.guessed = listed, body, reach, {*guessed}

    def sure(self, cell):
        """Whether what lies there is no guess: not around the player's range where somebody else is present, who knows better."""
        return cell in self and cell not in self.guessed

    def __contains__(self, cell):
        if cell == EVERYWHERE:
            return True
        if cell in self.listed:
            return self.listed[cell] == "here"
        level, at = cell.split(":")
        edge = 1024.0 * 2.0 ** int(level)
        return all(abs(int(c) - math.floor(x / edge + off)) <= self.reach
                   for c, x in zip(at.split(","), self.body) for off in (-1 / 8, 1 / 8))


# How often a session says how its games are, in seconds; which lines of their consoles it passes on; and what a game may hold, in MB.
EVERY = 5
MATTERS = re.compile(r"join:|regions:|holding|panicked|refus|fell behind|out of step|^slow:")
MOST_MB = 4500
DARK_SUN = {"op": "add", "component": "Light", "fields": {"kind": 2, "intensity": 0.0}, "replace": True}
# In place of a cell, for what lies in none: the world's settings and the templates. Every player has those.
EVERYWHERE = "everywhere"


def cell_at(at, level=-5):
    """The name of the cell at this place; left out, on the level of things of ordinary size, 32 m wide."""
    return f"{level}:" + ",".join(str(math.floor(x / (1024.0 * 2.0 ** level))) for x in at)


class Made:
    """What the players of a session made and deleted, by the ids the games gave; it follows from what was asked for alone."""

    def __init__(self):
        # {id: (name, the thing above it, who made it, when)}, and where each was seen last: (when, by whom, place).
        self.things, self.deleted, self.seen = {}, set(), {}
        # What may be gone all the same, by what the case allows.
        self.perhaps = set()

    def note(self, p, ops, created):
        ref = lambda x: created[x]["id"] if x in created else x
        for op in ops:
            if op["op"] == "create" and op.get("as") in created:
                i, at = ref(op["as"]), (op.get("components") or {}).get("Transform", {}).get("position", {})
                self.things[i] = (op.get("name"), ref(op.get("parent")), p.name, p.session.now())
                if at.get("relative_to") == "world_origin":
                    self.seen.setdefault(i, (p.session.now(), p.name, at["offset"]))
            elif op["op"] == "delete":
                self.deleted.add(ref(op["id"]))

    def look(self, p, objects):
        for o in objects:
            if o["id"] in self.things and "Transform" in o.get("components", {}):
                self.seen[o["id"]] = (p.session.now(), p.name, position(o))

    def gone(self, i):
        """Whether it was deleted, itself or with something above it."""
        while i in self.things and i not in self.deleted:
            i = self.things[i][1]
        return i in self.deleted

    def by_since(self, name, when):
        return {i for i, t in self.things.items() if t[2] == name and t[3] >= when}

    def about(self, i):
        name, _, by, when = self.things.get(i, ("?", None, "?", 0))
        at, who, place = self.seen.get(i, (0, "nobody", None))
        return f"{name} ({i}), made by {by} at {when:.1f} s, last seen by {who} at {at:.1f} s, {place and [round(x, 2) for x in place]}"


class Player:
    def __init__(self, session, name):
        self.session, self.name = session, name
        self.home = os.path.join(session.out, name)
        self.agent_file = os.path.join(self.home, "agent.json")
        self.lines, self.process, self.scripts, self.has_shape = [], None, 0, False
        self.read_as_of = math.inf
        # Whether the game starts as a player starts it: told nothing of regions, and with the data folder it finds by itself.
        self.as_a_player = False
        os.makedirs(self.home)

    # The game itself

    def start(self, through=None, more=()):
        s = self.session
        if os.path.exists(self.agent_file):
            os.remove(self.agent_file)
        # A game writes its ticks and what settles only to a file that isn't there yet, and one that starts again would do without.
        for kind in ("ticks", "settling"):
            old = os.path.join(self.home, f"{kind}.txt")
            if os.path.exists(old):
                os.replace(old, os.path.join(self.home, f"{kind}-{sum(f.startswith(kind) for f in os.listdir(self.home))}.txt"))
        env = dict(os.environ)
        # Without a toolchain a game builds no scripts, and starts and joins faster.
        env.pop("CARGO", None)
        env["RUST_BACKTRACE"] = "1"
        # Every so many seconds the game says how far behind it is and what waits for each player on its line, if it knows this.
        env["PE_LINES"] = str(EVERY)
        if s.scripts:
            env["CARGO"] = cargo()
        if s.range:
            # Whoever joins can't tell beforehand that the world has a range, and is refused without it.
            env["PE_REGIONS"] = regions()
        told = None if self.as_a_player else env.get("PE_REGIONS")
        if self.as_a_player:
            env.pop("PE_REGIONS", None)
        if told == "own":
            del env["PE_REGIONS"]
        env.update(s.env, LOCALAPPDATA=self.home, APPDATA=self.home, HOME=self.home,
                   XDG_DATA_HOME=self.home, XDG_CONFIG_HOME=self.home,
                   PE_TICK_TRACE=os.path.join(self.home, "ticks.txt"), PE_TICK_TRACE_MS="0",
                   PE_CUT_LOG=os.path.join(self.home, "settling.txt"))
        if self.as_a_player:
            # The test version of regions copies a player's data only for a player, unless it's told. That's safe here alone: the folder
            # it looks for them in is this case's own, never that of whoever sits at this PC.
            if not all(env[k] == self.home for k in ("LOCALAPPDATA", "APPDATA", "HOME", "XDG_DATA_HOME")):
                raise Failed(f"{self.name}'s game would find a real player's data")
            env["PE_TRIAL_AS_PLAYER"] = "1"
        args = [s.exe, "--headless", "--arm-kick", "--preset", s.preset, "--hands", "idle",
                *([] if self.as_a_player else ["--identity", os.path.join(self.home, "identity.seed")]),
                "--listen", f"{HOST}:{s.listen[self.name]}", "--advertise", f"{HOST}:{s.front[self.name]}"]
        args += ["--join", f"{HOST}:{s.front[through]}"] if through else ["--open"]
        if told and not through:
            # Unless it's told, a game with regions gives a new world a range.
            args += ["--range", str(s.range)]
        args += [*more, "--mcp-http", "--agent", sys.executable, os.path.join(HERE, "bridge.py"), self.agent_file]
        self.process = subprocess.Popen(args, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.STDOUT, encoding="utf-8", errors="replace", bufsize=1, **QUIET)
        threading.Thread(target=self._read, args=(self.process,), daemon=True).start()

    def _read(self, process):
        with open(os.path.join(self.home, "console.txt"), "a", encoding="utf-8") as log:
            for l in process.stdout:
                self.lines.append((self.session.now(), l.rstrip("\n")))
                log.write(f"{self.session.now():.2f} {l}")
                log.flush()

    def running(self):
        return self.process is not None and self.process.poll() is None

    def behind(self):
        """How many seconds behind its own game says it is, by the newest that its console says of it; 0 if it says nothing."""
        for _, l in reversed(self.lines):
            if m := re.match(r"lines: behind ([\d.]+) s", l):
                return float(m[1])
            if l.startswith("status: "):
                m = re.search(r"Behind by ([\d.]+) s", l)
                return float(m[1]) if m else 0.0
        return 0.0

    def settling(self):
        """Up to where the players' statements had settled, by each of its games' own word, about once a second: a list for each time it
        was started or joined anew by itself, of (session's time, seconds behind its present, frame, whom it waits for and why). Settled here is
        more than what
        the console and `session_info` call so: those go by the actions alone, and went on for two minutes in which no statement settled
        (2026-12-26). In a world of which everybody has everything it's the actions."""
        runs = []
        for f in (f for f in os.listdir(self.home) if f.startswith("settling")):
            with open(os.path.join(self.home, f), encoding="utf-8") as log:
                text = log.read()
            opened = re.search(r"opened at Unix time ([\d.]+)", text)
            if not opened:
                continue
            opened = float(opened[1]) - (time.time() - self.session.now())
            said = re.findall(r"^(?:parts|settled) t=([\d.]+) frame=(\d+) present=(\d+)(?: silent=\d+ waits=(.*))?$", text, re.M)
            runs.append((opened, [(opened + float(t), (int(present) - int(frame)) / 60, int(frame), self.session.by_name(waits or "-")) for t, frame, present, waits in said]))
        return [said for _, said in sorted(runs, key=lambda r: r[0])]

    def waits(self):
        """What waits for each player on its line by the game's newest word on it: {the first 8 digits of their key: (bytes, how it says it)}."""
        said = next((l for _, l in reversed(self.lines) if l.startswith("lines: ")), "")
        return {k: (int(n), kinds) for k, n, kinds in re.findall(r"to player (\w+) (\d+) B \(([^)]*)\)", said)}

    def key(self):
        """The first 8 digits of its player's key, as consoles name them."""
        return next((m[1] for _, l in reversed(self.lines) if (m := re.search(r"this machine (\w{8})", l))), None)

    def said(self, text, since=0):
        """When it first said something with `text` in it, from its line `since` on."""
        return next((t for t, l in self.lines[since:] if text in l), None)

    def tell(self, line):
        self.process.stdin.write(line + "\n")
        self.process.stdin.flush()

    def quit(self):
        if self.running():
            self.tell("quit")
            try:
                self.process.wait(60)
                self.session.left.append((self.session.now(), self.name))
            except subprocess.TimeoutExpired:
                self.process.kill()
                raise Failed(f"{self.name} didn't quit within 60 s") from None

    def play(self, *steps):
        """Hands and body steps, as `pe_app::scripted` describes them, from now on."""
        self.scripts += 1
        f = os.path.join(self.home, f"steps-{self.scripts}.txt")
        with open(f, "w", encoding="utf-8") as out:
            out.write("\n".join(steps) + "\n")
        self.tell(f"hands {f}")

    # Its API

    def call(self, tool, **arguments):
        try:
            with open(self.agent_file, encoding="utf-8") as f:
                agent = json.load(f)
        except (OSError, ValueError):
            raise Refused(f"{self.name} takes no calls yet") from None
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        ask = urllib.request.Request(agent["url"], json.dumps(body).encode(), {
            "Content-Type": "application/json", "Accept": "application/json, text/event-stream",
            "Authorization": "Bearer " + agent["token"]})
        try:
            with urllib.request.urlopen(ask, timeout=30) as r:
                text = r.read().decode()
        except (urllib.error.URLError, OSError) as e:
            raise Refused(f"{self.name}: {e}") from None
        events = [l[5:].strip() for l in text.splitlines() if l.startswith("data:") and l[5:].strip()]
        answer = json.loads(events[-1] if events else text)
        result = answer.get("result") or {}
        if "error" in answer or result.get("isError"):
            raise Refused(f"{self.name}: {tool}: {json.dumps(answer)[:600]}")
        got = result.get("structuredContent") or json.loads(result["content"][0]["text"])
        if got.get("refusal"):
            raise Refused(f"{self.name}: {tool}: {json.dumps(got['refusal'])[:600]}")
        return got

    def info(self):
        return self.call("session_info")

    def make(self, *ops, label="a case"):
        """Changes the world; the ids of what it created, by the names the operations gave. A game up to v0.3.0 still has one
        component Shape for what's solid and drawn: it says so when it refuses, and from then on gets things in that form."""
        try:
            got = self.call("world_apply", label=label, ops=[as_shape(o) for o in ops] if self.has_shape else list(ops))
        except Refused as e:
            if self.has_shape or not re.search(r"There is no component\W+Collider|Body has no field\W+density", str(e)):
                raise
            self.has_shape = True
            return self.make(*ops, label=label)
        self.session.made.note(self, ops, got.get("created") or {})
        return {k: v["id"] for k, v in (got.get("created") or {}).items()}

    def query(self, where=None, fields=("*",), at="latest"):
        """The objects a selector names (left out: the roots). It must fit on one page: the next page would be read from the
        same frame, and in a session a game keeps hardly any older frame."""
        ask = {"where": where} if where else {}
        r = self.call("world_query", at=at, fields=list(fields), frame="world_origin", limit=256, **ask)
        if r.get("more"):
            raise Failed(f"{self.name}: more than a page for {str(where)[:200]}")
        if at == "latest":
            self.session.made.look(self, r.get("objects", []))
        return r.get("objects", [])

    def these(self, ids, at):
        """These objects, whole, in as many pieces as they need."""
        fields = ["*", "cell"] if self.session.range else ["*"]
        r = self.call("world_query", at=at, fields=fields, frame="world_origin", limit=256, where={"ids": ids})
        self.read_as_of = min(self.read_as_of, r["frame"])
        if r.get("more") and len(ids) > 1:
            half = len(ids) // 2
            return self.these(ids[:half], at) + self.these(ids[half:], at)
        return r.get("objects", [])

    def parts(self):
        """What its game says of the session, with the cells it has. It puts those together about once a second, and only once
        somebody has asked."""
        def told():
            info = self.call("session_info", cells=True)
            return info if (info.get("parts") or {}).get("cells") else None

        return until(f"{self.name}'s game says which cells it has", 10, told)

    def has(self):
        """The cells it has whole, to ask with `in`; None for all of them."""
        if not self.session.range:
            return None
        info = self.parts()
        cells = info["parts"]["cells"]
        listed = {c["cell"]: c["state"] for c in cells}
        there = {c["cell"]: {m["member"] for m in c.get("present", [])} for c in cells}
        guessed = {c for c, who in there.items() if who and info["me"]["member"] not in who}
        return Has(listed, position(self.body()), self.session.range, guessed)

    def cell(self, name):
        """What its game says of one cell; empty if it has nothing of it."""
        return next((c for c in self.parts()["parts"]["cells"] if c["cell"] == name), {})

    def settled_reads(self):
        """The frame whose state this game gives to whoever reads what's settled. It can lie far behind what `session_info` calls
        settled: a game that computes something again keeps to the last state it can vouch for."""
        return self.call("world_query", at="settled", summary=True, limit=1)["frame"]

    def world(self, at="settled"):
        """Everything it has, as far as it's settled, or as of now: {id: object}. Read in pieces, so it's one state only if nothing
        changes meanwhile; `Session.same_world` is made for that. `read_as_of` is the oldest frame that a piece came from."""
        self.read_as_of = math.inf
        found, ask = {}, [None]
        while ask:
            above = ask.pop()
            where = {"where": {"child_of": above}} if above else {}
            r = self.call("world_query", at=at, summary=True, limit=1000, **where)
            self.read_as_of = min(self.read_as_of, r["frame"])
            if r["summary"].get("more"):
                raise Failed(f"{self.name}: more than a page of things directly under {above}; group them")
            ids = [o["id"] for o in r["summary"]["objects"]]
            for i in range(0, len(ids), PIECE):
                for o in self.these(ids[i:i + PIECE], at):
                    found[o["id"]] = o
            ask += ids
        return found

    def object(self, object_id, at="latest"):
        """One object as it is, or None if it doesn't exist."""
        found = self.query({"ids": [object_id]}, at=at)
        return found[0] if found else None

    def place_of(self, object_id):
        o = self.object(object_id)
        return position(o) if o else None

    def body(self):
        """Its own player's topmost object."""
        me = self.info()["me"]["member"]
        # A body that is gone for a moment while frames are stepped again is no reason to break off a whole case (728, both games of case 4).
        for again in range(20):
            players = self.query({"has": "Player"})
            mine = [o for o in players if o["components"]["Player"]["owner"] == me]
            if mine or again == 19:
                break
            time.sleep(0.25)
        if mine and again:
            print(f"   {self.name} had no body for a moment, {again} looks", flush=True)
        if not mine:
            raise NoBody(f"{self.name} has no body yet")
        return mine[0]


def as_shape(op):
    """A `create` as games up to v0.3.0 take it."""
    c = dict(op.get("components") or {})
    if "Collider" not in c:
        return op
    body, _ = dict(c.pop("Body")), c.pop("Renderer")
    shape = {**c.pop("Collider"), **({"density": body.pop("density")} if "density" in body else {})}
    return {**op, "components": {**c, "Body": body, "Shape": shape}}


def position(o):
    return o["components"]["Transform"]["position"]["offset"]


def offset(at):
    return {"relative_to": "world_origin", "offset": [float(x) for x in at]}


def cell_of(o):
    """The cell a thing lies in, as the game says it. Where the world isn't kept by cells, a name for a place in reports: the
    smallest power of two that is at least 32 times its size wide, and at least the usual 32 m here."""
    if o.get("cell"):
        return o["cell"]
    size = (o["components"].get("SimSize") or {}).get("metres") or 1.0
    edge = CELL
    while edge < CELLS_PER_SIZE * size:
        edge *= 2
    return (edge, *(math.floor(x / edge) for x in position(o)))


def cells_of(world, by_cell):
    """{cell: {id: record}}: every thing with its parts under the cell of the thing. `by_cell`: the world is kept by cells, so what
    the game names no cell for lies in none, even if that's everything a player has just then."""
    cells = {}
    for i, o in world.items():
        if by_cell and not o.get("cell"):
            cells.setdefault(EVERYWHERE, {})[i] = o
            continue
        top, seen = o, set()
        while top.get("parent") in world and top["id"] not in seen:
            seen.add(top["id"])
            above = world[top["parent"]]
            if "Body" not in above["components"] and "Player" not in above["components"] and "Hand" not in above["components"]:
                break
            top = above
        # The game gives a part its thing's cell.
        cells.setdefault(cell_of(o if o.get("cell") else top), {})[i] = o
    return cells


def digest(things):
    return hashlib.sha256(json.dumps(things, sort_keys=True).encode()).hexdigest()[:16]


def fields(x, y):
    """Which fields of a component differ, with both values. Where one of them has none at all, or it's a single value: both as they are."""
    if not isinstance(x, dict) or not isinstance(y, dict):
        return f" ({json.dumps(x)[:80]} / {json.dumps(y)[:80]})"
    return " (" + "; ".join(f"{k} {x.get(k)} / {y.get(k)}" for k in sorted({*x, *y}) if x.get(k) != y.get(k)) + ")"


def differences(a, b, most=6):
    """What differs between two versions of a cell, in words."""
    out = []
    for i in sorted({*a, *b}):
        if a.get(i) == b.get(i):
            continue
        name = (a.get(i) or b.get(i)).get("name")
        if i not in a or i not in b:
            out.append(f"{name or 'unnamed'} {i} only on the {'first' if i in a else 'second'}")
            continue
        x, y = a[i], b[i]
        kinds = [k for k in sorted({*x["components"], *y["components"]}) if x["components"].get(k) != y["components"].get(k)]
        kinds += [k for k in sorted({*x, *y} - {"components"}) if x.get(k) != y.get(k)]
        apart = math.dist(position(x), position(y)) if "Transform" in kinds else 0
        # What isn't a component, as what it hangs on or who holds it, stands beside them.
        of = lambda o, k: o["components"].get(k) if k in x["components"] or k in y["components"] else o.get(k)
        what = [k + fields(of(x, k), of(y, k)) for k in kinds]
        out.append(f"{name or 'unnamed'} {i}: {', '.join(what)}" + (f", {apart:.3f} m apart" if apart else ""))
    return out[:most] + ([f"and {len(out) - most} more"] if len(out) > most else [])


class Session:
    """`with Session(exe, out, names) as s:` opens a world as the first name and joins the others through it."""

    def __init__(self, exe, out, names, line=ORDINARY, base=None, seed=1, env=None, later=(), preset="plane",
                 scripts=False, range=0):
        self.exe, self.out, self.names, self.seed = os.path.abspath(exe), os.path.abspath(out), list(names), seed
        self.env, self.line, self.later = dict(env or {}), dict(line), set(later)
        # How many cells on every side of a player's own are there for them; 0 for the whole world.
        self.range = range
        # What a case looks at in a place, for whoever has that place: (where, what to do with a player's name, only at the end).
        self.looks, self.marked, self.places = [], {}, []
        self.in_no_cell, self.in_no_cell_said, self.hangs_on = set(), False, None
        # Who came in, and how many seconds after their game was started.
        self.came = []
        # The same for those who came in while no line was late or cut: how long that may take is checked at the end.
        self.came_freely, self.bad_lines = [], set()
        # When a line became late or was cut, and when it was as usual again: (time, how many players' lines are bad from then on).
        self.lines_changed = []
        # For how many seconds after that it's no fault if what the players state doesn't settle.
        self.recovers = 30.0
        # Who quit, and when their game was gone.
        self.left = []
        self.preset, self.scripts, self.made = preset, scripts, Made()
        base = base or int(os.environ.get("PE_CASES_PORTS", 27000))
        self.listen = {n: base + i for i, n in enumerate(names)}
        self.front = {n: base + 50 + i for i, n in enumerate(names)}
        self.began, self.log = time.monotonic(), []
        shutil.rmtree(self.out, ignore_errors=True)
        os.makedirs(self.out)
        self.players, self.arrival = {n: Player(self, n) for n in names}, None

    def now(self):
        return time.monotonic() - self.began

    def say(self, text):
        self.log.append((self.now(), text))
        print(f"  {self.now():6.1f} {text}", flush=True)

    def __getitem__(self, name):
        return self.players[name]

    def standing(self, names):
        """How far behind each of these games is, and how long ago the newest was that it has settled: what a comparison is worth."""
        out = {}
        for n in names:
            try:
                i = self[n].info()
                out[n] = {"behind_s": self[n].behind(), "settled_s_ago": round((i["frame"] - i.get("settled_frame", 0)) / i["tick_hz"], 1),
                          "settled_frame": i.get("settled_frame")}
            except Exception as e:
                out[n] = f"doesn't answer: {str(e)[:100]}"
        return out

    def catch_up(self, names, within=120, most=3.0):
        """Waits until none of these games is more than `most` seconds behind: one that is has an old world, not another one. Gives back
        how far behind each is then."""
        began = self.now()
        late = lambda: {n: b for n in names if (b := self[n].behind()) > most}
        if first := late():
            self.say(f"waits with the comparison, since they're behind: {first} s")
            while (left := late()) and self.now() - began < within:
                time.sleep(1)
            self.say(f"compares after {self.now() - began:.0f} s" + (f", though they're still behind: {left} s" if left else ", nobody is behind any more"))
        return {n: self[n].behind() for n in names}

    def _watch(self):
        """Says live every few seconds what each game holds, how far behind it is and what waits on its lines, and passes on what matters of
        their consoles. It ends a game before the machine runs out of memory and is shut down with all that was said (@provenance-eng)."""
        seen, told, next_ = {}, 0, EVERY
        while self.relay and self.relay.poll() is None:
            time.sleep(1)
            for p in list(self.players.values()):
                for _, l in p.lines[seen.get(p.name, 0):]:
                    seen[p.name] = seen.get(p.name, 0) + 1
                    if told < 400 and MATTERS.search(l):
                        told += 1
                        self.say(f"[{p.name}] {l[:300]}")
                if p.running() and (mb := memory_of(p)) and mb > MOST_MB:
                    self.say(f"TOO MUCH MEMORY: {p.name} holds {mb} MB and is ended; its busiest threads (1/100 s): {busiest(p)}")
                    for t, l in p.lines[-60:]:
                        self.say(f"[{p.name}] {t:.1f} {l[:300]}")
                    p.process.kill()
            if self.now() < next_:
                continue
            next_ = self.now() + EVERY
            keys, all_ = {p.key(): p.name for p in list(self.players.values())}, []
            for p in list(self.players.values()):
                if p.running():
                    mb = memory_of(p)
                    waits = [f"{keys.get(k, k)} {n / 1e6:.2f} MB ({kinds})" for k, (n, kinds) in p.waits().items() if n >= 10_000]
                    all_.append(f"{p.name}{f' {mb} MB' if mb else ''}, {p.behind():.0f} s behind{', waits for ' + ', '.join(waits) if waits else ''}")
            if all_:
                self.say("games: " + "; ".join(all_))

    def __enter__(self):
        self.relay = subprocess.Popen(
            [sys.executable, os.path.join(HERE, "relay.py"), json.dumps(self.listen), json.dumps(self.front), str(self.seed)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, encoding="utf-8", bufsize=1, **QUIET)
        threading.Thread(target=self._watch, daemon=True).start()
        try:
            if self.relay.stdout.readline().strip() != "ready":
                raise Failed("the relay didn't start")
            for i, a in enumerate(self.names):
                for b in self.names[i + 1:]:
                    self.line_between(a, b, **self.line)
            first = self[self.names[0]]
            first.start()
            until(f"{first.name} opens a world", 120, lambda: self._up(first))
            # The others come by address, as strangers, and a stranger is a guest, who may change nothing that others made. Here
            # they play as friends do, whom a world lets in as admins. A game up to v0.3.0 knows no such rows, and no guests.
            first.tell("row 4 admin")
            until("whoever comes in is an admin", 30, lambda: first.said("comes in by Stranger") or first.said("isn't a command here"))
            for n in self.names[1:]:
                if n not in self.later:
                    self.join(n)
        except BaseException:
            self._end()
            raise
        return self

    def __exit__(self, *_):
        self._end()

    def _end(self):
        for p in self.players.values():
            if p.running():
                p.process.kill()
                p.process.wait()
            if os.path.exists(p.agent_file):
                os.remove(p.agent_file)
        self.relay.stdin.close()
        self.relay.wait(10)

    def _up(self, p):
        if not p.running():
            raise Failed(f"{p.name} ended: {[l for _, l in p.lines[-3:]]}")
        try:
            return p.body()
        except Refused:
            return None

    def join(self, name, through=None, within=120):
        """Starts a player's game and waits until it stands in the world; how long that took."""
        began = self.now()
        self[name].start(through or self.names[0])
        until(f"{name} joins", within, lambda: self._up(self[name]))
        self.came.append((name, round(self.now() - began, 1)))
        if not self.bad_lines:
            self.came_freely.append(self.came[-1])
        self.say(f"{name} is in after {self.now() - began:.1f} s")
        return self.now() - began

    # The lines

    def _relay(self, **command):
        self.relay.stdin.write(json.dumps(command) + "\n")
        self.relay.stdin.flush()

    def _line_is(self, name, bad):
        (self.bad_lines.add if bad else self.bad_lines.discard)(name)
        self.lines_changed.append((self.now(), len(self.bad_lines)))

    def by_name(self, text):
        """A text of the game's that names players by the first digits of their keys, with their names here."""
        for n in self.names:
            if key := self[n].key():
                text = re.sub(rf"\b{key}\w*", n, text)
        return text

    def line_between(self, a, b, **how):
        self._relay(line=[a, b], **how)

    def late(self, name, seconds=None):
        """Whatever `name` asks the others for arrives that much later: half of it on the way there, half on the way back. Left out:
        as usual again."""
        for b in (n for n in self.names if n != name):
            self.line_between(name, b, **(dict(self.line, delay_ms=[500 * seconds] * 2) if seconds else self.line))
        self._line_is(name, bool(seconds))
        self.say(f"{name}'s line is {f'{seconds:g} s late' if seconds else 'as usual again'}")

    def cut(self, name, others=None):
        """Nothing passes between `name` and the others any more."""
        if self.range and regions() != "2":
            raise Failed("with a range, a dropout says something only with PE_REGIONS=2")
        for b in others or [n for n in self.names if n != name]:
            self._relay(cut=[name, b])
        self._line_is(name, True)
        self.say(f"{name} is cut off from {', '.join(others) if others else 'everybody'}")

    def never_meet(self, a, b):
        """Nothing ever passes between these two, as between two behind routers that neither gets through. Each reaches the others, and the
        world has to do with that: so unlike a cut it excuses nothing."""
        self._relay(cut=[a, b])
        self.say(f"{a} and {b} never reach each other directly")

    def mend(self, name, others=None):
        for b in others or [n for n in self.names if n != name]:
            self._relay(join=[name, b])
        self._line_is(name, False)
        self.say(f"{name} is connected again")

    def passed(self):
        """What passed so far: {(from, to): bytes}."""
        self._relay(counts=True)
        return {tuple(way.split(">")): n[1] for way, n in json.loads(self.relay.stdout.readline()).items()}

    def bytes_of(self, name):
        """What this player sent and received so far, on all its lines."""
        passed = self.passed()
        return sum(n for (a, _), n in passed.items() if a == name), sum(n for (_, b), n in passed.items() if b == name)

    def strangers(self):
        """Senders the relay can't tell whose they are, and the bytes that passed to and from each. No cut and no delay applies
        to them. A game that joins is one for a moment: from a socket of its own it asks the address who is there."""
        much = {}
        for way, n in self.passed().items():
            for x in {*way} - {*self.players}:
                much[x] = much.get(x, 0) + n
        return much

    # Where the players are

    def arrive_at(self, at, by=None):
        """From now on, whoever joins or falls into the void stands at this place. That's how a player gets far away: the
        world has no edit that moves one, but the object named Arrival says where players arrive, and an admin may move it.
        It has to be a root and `create` makes none, so in a world without one the root for spawned things, which nothing here
        uses, becomes it."""
        if self.arrival is None:
            by = by or self[self.names[0]]
            roots = {o.get("name"): o["id"] for o in by.query(fields=("Name",))}
            self.arrival = roots.get("Arrival")
            if self.arrival is None:
                self.arrival = roots["Spawned"]
                by.make({"op": "set", "id": self.arrival, "field": "Name.text", "value": "Arrival"}, label="where players arrive")
            if self.range:
                self.seen_from_afar(True, by)
        (by or self[self.names[0]]).make(
            {"op": "set", "id": self.arrival, "field": "Transform.position", "value": offset(at)}, label="arrive here")

    def hanger(self):
        """In a world without /Plane: a root for things to hang on, since `create` makes none. Not the one that marks where players
        arrive: that moves, and all on it with it. So it's the world's background sound, which nobody moves. With a dark sun every player
        has it, wherever they are. The first call has to come while the first player has it."""
        if self.hangs_on is None:
            by = self[self.names[0]]
            self.hangs_on = next((o["id"] for o in by.query(fields=("Name",)) if (o.get("name") or "").endswith(" ambience")), None)
            if self.hangs_on is None:
                raise Failed(f"{by.name} has no background sound for things to hang on")
            if self.range:
                by.make({**DARK_SUN, "id": self.hangs_on}, label="seen from afar")
        return self.hangs_on

    def seen_from_afar(self, so, by=None):
        """Whether everybody has the thing that marks where players arrive, and may move it to any place. A sun is everywhere, so
        it gets a dark one. No number for its size does that: such a number counts for 64 m at most."""
        (by or self[self.names[0]]).make({**(DARK_SUN if so else {"op": "remove", "component": "Light"}), "id": self.arrival},
                                         label="seen from afar" if so else "an ordinary marker")

    def who_has(self, at):
        """Whose world has this place whole, of those who play now."""
        names = [n for n in self.names if self[n].running()]
        return [n for n in names if not self.range or cell_at(at) in self[n].has()]

    # Whether they have the same

    def same_world(self, names=None, within=60, at="settled"):
        """Waits until all these players have the same in every cell they share, and gives back {"same", "after_s", "cells",
        "things", "differ"}, and in a world with a range "compared" and "alone": the cells that two of them have, and those with
        something in them that only one has. "have" is {id: {player: (cell, place)}} of all things that players made, in cells
        that a player has for sure (`Has.sure`): what lies in others may be a guess or an old copy. For the end of a case, when everything has come to rest: the worlds are
        read one after another in pieces, and two that are the same at two moments are only the same world if nothing moves any
        more. That they agree while things move is what the game itself compares, by the frames the players sign
        (`out_of_step`). `at`: "settled", or "latest" for the worlds as the players see them. "read_as_of" is the frame each was read
        at: a game whose settled state is held back is compared as it was then."""
        names = [n for n in (names or self.names) if self[n].running()]
        began = self.now()
        while True:
            worlds = {}

            def read(n):
                worlds[n] = self[n].world(at)

            each(names, read)
            for n in names if self.range else ():
                self.placeless(n, worlds[n])
            last = {**compare(worlds, {n: self[n].has() for n in names}, bool(self.range)), "standing": self.standing(names),
                    "read_as_of": {n: self[n].read_as_of for n in names}}
            if not last["same"] and self.now() - began > within:
                last["differ"] = last["differ"] + whereabouts(worlds, {n: self[n].info()["me"]["member"] for n in names}, last["others"])
            if last["same"] or self.now() - began > within:
                return {**last, "after_s": round(self.now() - began, 1)}
            time.sleep(1)

    def placeless(self, name, world):
        """Says once of each thing that the game names no cell for it, and whether it has a place all the same. The world's settings
        and what lies under the templates are meant to be in none, so of those only how many."""
        meant = Counter()
        if len(world) > 10 and not any(o.get("cell") for o in world.values()):
            # Where every player holds the whole domain, a game names none, and all of it is compared.
            if name not in self.in_no_cell:
                self.in_no_cell.add(name)
                self.say(f"{name}'s game names no cells, so all {len(world)} things of its world are compared")
            return
        for i, o in world.items():
            if o.get("cell"):
                continue
            top = o
            while top.get("parent") in world:
                top = world[top["parent"]]
            if top.get("name") in ("World settings", "Templates"):
                meant[top["name"]] += 1
            elif i not in self.in_no_cell:
                self.in_no_cell.add(i)
                at = position(o) if "Transform" in o["components"] else None
                self.say(f"in no cell in {name}'s world: {o.get('name') or 'unnamed'} {i}, {f'at {at}' if at else 'without a place'}")
        if meant and not self.in_no_cell_said:
            self.in_no_cell_said = True
            self.say(f"in no cell, as meant: {dict(meant)}")

    def out_of_step(self, since=0):
        """Which running players aren't shown to be in step at a frame from `since` on, by the frames both signed. Without a range
        a signature covers the whole world, and a pair of which nothing was compared yet counts as not in step. With one, two may
        have no place in common, so only those who say they differ count."""
        infos = {n: self[n].info() for n in self.names if self[n].running()}
        out = []
        for a, info in infos.items():
            about = {m["member"]: m.get("sync") for m in info.get("members", [])}
            for b, other in infos.items():
                sync = about.get(other["me"]["member"]) or {}
                late = sync.get("state") != "in_step" or (sync.get("last_in_step_frame") or 0) < since
                if a != b and (sync.get("state") == "desynced" if self.range else late):
                    out.append(f"{a} about {b}: {sync or 'nothing compared'}, wanted from frame {since} on")
        return out


def memory_of(p):
    """How many MB this game holds, or None where the system doesn't tell."""
    try:
        with open(f"/proc/{p.process.pid}/status") as f:
            return int(re.search(r"VmRSS:\s+(\d+)", f.read())[1]) // 1024
    except (OSError, TypeError):
        return None


def busiest(p, most=6):
    """This game's threads that have worked most, with their time in 1/100 s."""
    out = []
    try:
        for t in os.listdir(f"/proc/{p.process.pid}/task"):
            with open(f"/proc/{p.process.pid}/task/{t}/stat") as f:
                x = f.read()
            n = x[x.rindex(")") + 2:].split()
            out.append((int(n[11]) + int(n[12]), x[x.index("(") + 1:x.rindex(")")]))
    except (OSError, ValueError):
        pass
    return sorted(out)[-most:]


def each(names, do):
    """Does it for all of them at once. The first that fails fails the whole."""
    wrong = []

    def one(n):
        try:
            do(n)
        except Exception as e:
            wrong.append(e)

    threads = [threading.Thread(target=one, args=(n,)) for n in names]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if wrong:
        raise wrong[0]


def compare(worlds, has, parts=False):
    names = list(worlds)
    cells = {n: cells_of({i: lasting(o) for i, o in w.items()}, parts) for n, w in worlds.items()}
    differ, compared, checked, others = [], set(), {n: set() for n in names}, {}
    for i, a in enumerate(names):
        for b in names[i + 1:]:
            for c in sorted({*cells[a], *cells[b]}, key=str):
                if any(has[n] is not None and c not in has[n] for n in (a, b)):
                    continue
                compared.add(c)
                checked[a].add(c)
                checked[b].add(c)
                x, y = cells[a].get(c, {}), cells[b].get(c, {})
                if digest(x) != digest(y):
                    differ += [f"{a} and {b}, cell {c}: {d}" for d in differences(x, y)]
                    others.update((i, None) for i in sorted({*x, *y}) if x.get(i) != y.get(i))
    alone = {c for n in names for c in {*cells[n]} - checked[n] if has[n] is None or c in has[n]}
    have = {}
    for n in names:
        for c, things in cells[n].items():
            if has[n] is None or has[n].sure(c):
                # What the game made itself, the world's own things and players' bodies, is nobody's.
                for i, o in ((i, o) for i, o in things.items() if o.get("creator", "").strip("m:0")):
                    have.setdefault(i, {})[n] = (c, position(o) if "Transform" in o["components"] else None)
    if not parts:
        # Two worlds that share nothing aren't the same world, and neither is a part that nobody else could be asked about.
        differ += [f"cell {c} of {n} was compared with nobody's" for n in names for c in sorted({*cells[n]} - checked[n], key=str)]
        if not compared:
            differ.append("nothing was compared")
    return {"same": not differ, "cells": len(compared), "things": max(len(w) for w in worlds.values()), "differ": differ[:12],
            "compared": compared, "alone": alone, "have": have, "others": [*others]}


def whereabouts(worlds, members, things, most=12):
    """Of each of these things: where each player's world has it, whose body or hand it is or hangs on, and how far from it each player stands
    in their own world (@engine-architect). `members`: the players' keys by their names here."""
    owner = lambda o: next((c["owner"] for k in ("Player", "Hand") if isinstance(c := o["components"].get(k), dict) and "owner" in c), None)
    names = {m: n for n, m in members.items()}
    stands = {n: next((position(o) for o in w.values() if "Player" in o["components"] and owner(o) == members.get(n)), None) for n, w in worlds.items()}
    out = []
    for i in things[:most]:
        at, whose = {}, None
        for n, w in worlds.items():
            if i not in w:
                continue
            at[n] = position(w[i]) if "Transform" in w[i]["components"] else None
            above, steps = w[i], 0
            while whose is None and above is not None and steps < 50:
                if (who := owner(above)) is not None:
                    whose = f"{names.get(who, who[:10])}'s {'body' if 'Player' in above['components'] else 'hand'}" + ("" if above is w[i] else ", on which it hangs")
                above, steps = w.get(above.get("parent")), steps + 1
        round_ = lambda p: [round(x, 1) for x in p] if p else "without a place"
        places = {json.dumps(round_(p)): [n for n in at if at[n] == p] for p in at.values()}
        said = ", ".join(f"{p} for {' and '.join(ns)}" for p, ns in places.items())
        here = next((p for p in at.values() if p), None)
        far = ", ".join(f"{n} {math.dist(here, p):.0f} m" if p else f"{n} has no body" for n, p in stands.items()) if here else ""
        without = [n for n in worlds if n not in at]
        out.append(f"{i} is at {said}" + (f", {' and '.join(without)} without it" if without else "") + (f"; it's {whose}" if whose else "") + (f"; away from it: {far}" if far else ""))
    return out + ([f"and {len(things) - most} more things"] if len(things) > most else [])


def lasting(o):
    """An object without what two players may differ in."""
    return {**o, "components": {c: {k: v for k, v in row.items() if k not in MOMENTARY.get(c, ())} if isinstance(row, dict) else row
                                for c, row in o["components"].items()}}
