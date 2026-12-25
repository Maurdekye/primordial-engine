"""The cases that regions have to answer, as sessions of the real game without a window.

    python cases.py <pe-app> [--range 1] [--out <folder>] [1 2 4 ...]

Each case says what happens and what's checked at the end. The first player, W, opens the world and stands far from the others;
21 has only the two that the user's own test has.

Without a range everybody has everything. With `--range 1` each player has only what's near: one cell more on every side of
their own, and larger things from farther away, since those lie in wider cells. So whoever stands at a place builds the small
things there and looks at them. At the end one more player, V, comes to each place in turn, looks at the same things, and
their cells are compared with everybody's who has them.

Every case also checks that all players end with the same world, cell by cell, that they're in step by the frames they signed,
that everybody's changes have settled, and that no game reports a fault, on its console or in what it counted.

3, 15, 17 and 18 are about places that aren't there yet. Without a range they always are, and then it's only the late line that
is tried.
"""
import argparse
import base64
import gzip
import io
import json
import math
import os
import random
import re
import shutil
import struct
import sys
import threading
import time
import traceback
import wave
import zlib
from collections import Counter

from build import (BOX, GROUND, SPHERE, STEP, WALK, again, all_marks, arrive, box, each_alone, fastest_fall, grab, ground, hangs, heap,
                   held_after, holder, look, look_at_end, lying, mark, marks, marks_there, member, place, rest, slide, solid, soon, takes_out, topple, tower, walk)
from session import HOST, Failed, NoBody, Refused, Session, cell_at, each, offset, position, regions, until

HERE = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(HERE, "faults.txt"), encoding="utf-8") as f:
    # A test in `tests/regions_cases.rs` finds each of these lines in the game's code.
    LINES = [".*".join(map(re.escape, l.strip().split(" ... "))) for l in f if not l.startswith("#")]
# Not faults here: that another player's clock runs fast or slow, and that the game's own had to be steered at the full rate for
# ten seconds. All games of a case read one clock, and while they catch up after a cut, or on a busy PC, messages come late and
# the estimates are off for a while. What has to be right is where they end (`clocks`).
FAULT = re.compile("panicked at|" + "|".join(LINES))
HARMLESS = re.compile("net: clock fault (PeerRate|Pinned)")
# A joining game asks for a card or two before it joins; a game's own traffic is more than this in a second or two.
QUESTION = 20_000
# How far two players' present may lie apart at the end, in seconds: a frame is 1/60, and asking a game takes a few of them.
APART = 0.1
# How long it may take, in seconds, until somebody who starts the game stands in the world. A newcomer takes 3 to 8 s here, and
# up to 14 where the others wait for a state to give (2026-12-26); it was 33 and 36 where they were turned down again and again.
IN_WITHIN = 20.0
# How far, in seconds, what the players' statements have settled may lie behind their present at the end, and for how long it may lie
# farther behind in between (@engine-architect).
SETTLED_WITHIN, UNSETTLED_FOR = 10.0, 20.0
# Statements come every 2 s, so this far behind everything counts as settled.
SETTLED_SOON = 5.0
# How long it may take after a return is in.
SETTLES_AFTER_RETURN = 30.0
# How long it may take after somebody left, before it's called a fault.
LEAVING = 20.0
# How much of a fault bundle or a console a red case prints, in characters.
BUNDLE_TEXT = 4_000_000
# What a game counts itself and says when it ends: checks of its own that failed. All of them must be there, and 0.
COUNTS = ("resting_wrong", "leaves_wrong", "kept_wrong", "sig_check_failed", "self_tests_failed", "sig_late_mismatches",
          "swapped_hold_mismatches", "desync_episodes", "view_missed")
# The same for those that don't stand by themselves: how each is said when nothing was wrong.
SOUND = {"mask_check_failed": r"\bmask_check_failed: None\b",
         "look_check": r"\blook_check: LookCheck \{ compared: \d+, missed: 0, near_compared: \d+, near_missed: 0 \}"}
ALL = {}
# Cases in which somebody is gone for more than 3 s. With a range they say something only with PE_REGIONS=2 (`regions`).
DROPOUT = {4, 6, 11, 13, 14, 16, 18, 21, 40, 43, 44}
# Whose consoles are printed though the case is good, for those who read more in them than the case checks (@provenance-eng).
CONSOLES = {4: "ABWV", 32: "WV", 44: "ABWV"}
# Only played when asked for: it's about a version that isn't released.
ASKED_FOR = {42}


def case(number, title, players, **how):
    def keep(play):
        ALL[number] = (title, players, how, play)
        return play
    return keep


class Checks:
    def __init__(self, session):
        self.session, self.list = session, []
        # What the games said of themselves and each other when a check first failed, and what the lines had passed.
        self.then = None

    def __call__(self, what, ok, detail=""):
        if not ok and self.then is None:
            self.then = state(self.session)
        self.list.append({"what": what, "ok": bool(ok), "detail": str(detail)})
        self.session.say(f"{'ok ' if ok else 'BAD'} {what}{': ' + str(detail) if detail != '' else ''}")
        return bool(ok)


def clocks(s, names, asks=10):
    """How far each player's present is ahead of the first one's, in seconds. All ask one clock here, so it should be nothing.
    Of several answers the one that shows the latest present counts: an answer can only be late."""
    ahead = {}
    for n in names:
        for _ in range(asks):
            info = s[n].info()
            ahead[n] = max(ahead.get(n, -math.inf), info["frame"] / info["tick_hz"] - s.now())
    return {n: round(a - ahead[names[0]], 3) for n, a in ahead.items()}


def ends_well(s, check, within=60):
    """What every case has to end with."""
    rest(s)
    time.sleep(3)
    names = [n for n in s.names if s[n].running()]
    without = until_none(30, lambda: [n for n in names if stands_at(s[n]) == NOWHERE])
    check("everybody has a body in the end", not without, without or "")
    asked, frame = s.now(), max(s[n].info()["frame"] for n in names)

    def behind():
        by = {n: frame - s[n].info().get("settled_frame", 0) for n in names}
        return {n: f"{b} frames to go" for n, b in by.items() if b > 0}

    left = until_none(within, behind)
    check("everybody's changes have settled", not left, left or f"{s.now() - asked:.1f} s after they were made")
    behind = s.catch_up(names)
    check("nobody is far behind", max(behind.values()) <= 3, behind)
    # Whoever reads what's settled gets the last state the game can vouch for. A re-run that never ends keeps that back, while the
    # game's own word for what's settled goes on (case 12, 2026-12-25, 805f66f0d).
    old = until_none(within, lambda: {n: f"as of frame {at}, {(frame - at) / 60:.0f} s before the case ended" for n in names if (at := s[n].settled_reads()) < frame})
    check("whoever reads what's settled gets a state from the end", not old, old or "")
    now = s.same_world(within=within, at="latest")
    check("everybody sees the same world as of now", now["same"],
          f"{now['things']} things in {now['cells']} cells" if now["same"] else [f"as of frames {now['read_as_of']}", *now["differ"]])
    got = s.same_world(within=within)
    s.say(f"compared as each game stood then: {got['standing']}, read as of frames {got['read_as_of']}")
    check("everybody has the same world", got["same"],
          f"{got['things']} things in {got['cells']} cells" if got["same"] else [f"as of frames {got['read_as_of']}", *got["differ"]])
    apart = until_none(within, lambda: s.out_of_step(frame))
    check("everybody is in step by the signed frames", not apart, apart or "")
    faults = [f"{n} at {t:.1f} s: {l[:200]}" for n in s.names for t, l in s[n].lines
              if FAULT.search(l) and not HARMLESS.search(l)]
    check("no console reports a fault", not faults, faults[:3] or "")
    ahead = until_none(20, lambda: a if max((a := clocks(s, names)).values()) - min(a.values()) > APART else None)
    check("everybody's present is the same moment", not ahead, ahead or "")
    for at, do, last in s.looks:
        for n in s.who_has(at) if last else ():
            do(n)
    if s.range:
        have = tour(s, check, got, within)
    else:
        have = got["have"]
        twice(check, have)
    nothing_lost(s, check, have)
    unknown = s.strangers()
    check("the lines knew every sender, but for the question before a join", max(unknown.values(), default=0) <= QUESTION, unknown or "")


def twice(check, have):
    """That whoever has a thing for certain has it in the same place as the others."""
    apart = {i: at for i, at in have.items() if len({c for c, _ in at.values()}) > 1 or any(
        a and b and math.dist(a, b) > 0.01 for _, a in at.values() for _, b in at.values())}
    check("nothing is in two places", not apart, [f"{i}: {at}" for i, at in apart.items()][:6] or "")


def nothing_lost(s, check, have):
    """That all that was made and not deleted is in somebody's world, and nothing else."""
    made = s.made
    lost = {i for i in made.things if i not in have and i not in made.perhaps and not made.gone(i)}
    check("nothing is lost", not lost, [made.about(i) for i in sorted(lost)][:8] or f"{len(made.things)} things made")
    back = {i for i in have if made.gone(i)}
    check("nothing that was deleted is there", not back, [f"{made.about(i)}, now {have[i]}" for i in sorted(back)][:8] or f"{len(made.deleted)} deleted")
    if not s.scripts:
        others = {i: at for i, at in have.items() if i not in made.things}
        check("nothing is there that nobody made", not others, [f"{i}: {at}" for i, at in others.items()][:8] or "")


def tour(s, check, before, within):
    """V comes to every place where something happened, one after the other, and looks at what the others looked at. In the end
    no cell with something in it may be left that only one player ever had, and no mark that V hasn't seen. What nobody has until then
    V looks for where it was seen last. Gives back what was found, and who had it: {id: {player: (cell, place)}}."""
    stops, compared, alone, seen = [], set(before["compared"]), set(before["alone"]), set()
    have = dict(before["have"])
    twice(check, before["have"])
    bodies = [position(s[n].body()) for n in s.names if s[n].running()]
    for at in [*s.places, *bodies, *(at for at, _, _ in s.looks), *s.marked.values()]:
        if all(math.dist(at, t) > 20 for t in stops):
            stops.append(tuple(at))

    def missing():
        """Where to look for what nobody had yet, one place for all that lie together."""
        for i, (_, _, at) in s.made.seen.items():
            if i not in have and i not in s.made.perhaps and not s.made.gone(i) and all(math.dist(at, t) > 20 for t in stops):
                return tuple(at)

    todo = list(stops)
    while todo or (len(stops) < 20 and (more := missing())):
        if not todo:
            stops.append(more)
            todo.append(more)
        at = todo.pop(0)
        arrive(s, "V", at, within=within + 60)
        there = soon(within, lambda: cell_at(at) in s["V"].has())
        if check(f"V has the place at {[round(x) for x in at]}", there):
            s.catch_up([n for n in s.names if s[n].running()])
            got = s.same_world(within=within)
            check("and its cells are the others'", got["same"], f"{len(got['compared'])} compared" if got["same"] else [f"as of frames {got['read_as_of']}", *got["differ"]])
            compared, alone = compared | got["compared"], alone | got["alone"]
            twice(check, got["have"])
            have.update(got["have"])
            for where, do, _ in s.looks:
                if math.dist(where, at) <= 20:
                    do("V")
            lacks = marks_there(s["V"]) - (now := {*marks(s["V"])})
            check("and it has every mark there", not lacks, sorted(lacks)[:8] or "")
            seen |= now
        s["V"].quit()
    check("every cell with something in it was compared", not alone - compared, sorted(alone - compared)[:8] or f"{len(compared)} cells")
    check("V has seen every mark", {*s.marked} <= seen, sorted({*s.marked} - seen)[:8] or f"{len(seen)}")
    return have


def state(s):
    """What each game says of itself and of the others now, and the bytes that passed on each line."""
    def ask(n):
        try:
            return s[n].info() if s[n].running() else "isn't running"
        except Exception as e:
            return f"doesn't answer: {e}"

    now = {"at_s": round(s.now(), 1), **{n: ask(n) for n in s.names}}
    try:
        now["passed"] = {">".join(way): much for way, much in s.passed().items()}
    except Exception as e:
        now["passed"] = f"the lines don't answer: {e}"
    return now


def as_text(what, path):
    """Prints a file as text; `base64 -d | gunzip` makes the file of it again."""
    with open(path, "rb") as f:
        raw = f.read()
    text = base64.b64encode(gzip.compress(raw)).decode()
    print(f"{what}: {len(raw)} bytes, {len(text)} as text{'' if len(text) <= BUNDLE_TEXT else ', too much to print'}")
    if len(text) <= BUNDLE_TEXT:
        print(*(text[i:i + 2000] for i in range(0, len(text), 2000)), sep="\n")


def evidence(s, then, last):
    """After a red case, for whoever has only the test's output: how the games saw each other when a check first failed and at
    the end; what each said around its first fault, or after a line was last joined again if it reports none; and every
    game's whole console and its fault bundles, as text."""
    print("when a check first failed:", json.dumps(then))
    print("at the end:", json.dumps(last))
    joined = max((t for t, l in s.log if l.endswith("is connected again")), default=None)
    for n in s.names:
        first = next((t for t, l in s[n].lines if FAULT.search(l) and not HARMLESS.search(l)), None)
        what, at, to = ("around its first fault", first, 2) if first is not None else ("after the last cut", joined, 30)
        if at is not None:
            lines = [(t, l) for t, l in s[n].lines if at - 4 <= t <= at + to]
            print(f"{n}'s console {what}, at {at:.2f} s{f', the first 120 of {len(lines)} lines' if len(lines) > 120 else ''}:")
            for t, l in lines[:120]:
                print(f"  {n} {t:8.2f} {l[:400]}")
        print(f"{n}'s ticks: {ticks(s[n])}")
        for root, _, files in os.walk(s[n].home):
            for f in sorted(files):
                if f == "ticks.txt":
                    as_text(f"ticks of {n}", os.path.join(root, f))
                if f.startswith("settling"):
                    as_text(f"{f[:-4]} of {n}", os.path.join(root, f))
                if f == "console.txt" or f.endswith(".pefault"):
                    as_text(f"{'whole console' if f == 'console.txt' else 'bundle ' + f} of {n}", os.path.join(root, f))
    sys.stdout.flush()


def ticks(p):
    """How long a game's ticks took."""
    try:
        with open(os.path.join(p.home, "ticks.txt"), encoding="utf-8") as f:
            # Only the lines of single ticks: those of a whole second have their sum under the same name.
            ms = [float(m) for m in re.findall(r"^long .*?tick_ms=([\d.]+)", f.read(), re.M)]
    except OSError:
        ms = []
    return f"{sum(ms) / len(ms):.1f} ms on average, longest {max(ms):.0f}, {sum(m > 1000 / 60 for m in ms)} of {len(ms)} too long" if ms else "none"


def counted(p):
    """What a game that has ended counted as wrong; empty if all is well."""
    last = next((l for _, l in reversed(p.lines) if "simulation: SimStats" in l), "")
    found = {c: re.search(rf"\b{c}: (\d+)", last) for c in COUNTS}
    wrong = {c: int(m[1]) if m else "not said" for c, m in found.items() if not m or int(m[1])}
    for c, sound in SOUND.items():
        if not re.search(sound, last):
            m = re.search(rf"\b{c}: .{{0,300}}", last)
            wrong[c] = m[0] if m else "not said"
    return wrong


def harmless(s):
    """How often each game said what isn't a fault here, but worth knowing if the clocks are ever suspected."""
    many = {n: dict(Counter(m[1] for _, l in s[n].lines if (m := HARMLESS.search(l)))) for n in s.names}
    return {n: m for n, m in many.items() if m}


def until_none(seconds, ask):
    """Asks until the answer is empty or the time is up, and gives back the last one."""
    end = time.monotonic() + seconds
    while (last := ask()) and time.monotonic() < end:
        time.sleep(0.5)
    return last


def topples(s, check, name, boxes):
    """Topples a tower that nobody can have touched, so it must still stand as it was built."""
    off = topple(s[name], boxes)
    check(f"the tower that {name} topples stood straight until then", off <= 0.01, f"{off:.4f} m off")


def everybody_has(s, check, made, since, within=120):
    """That all marks are in every player's world, within that time after the return."""
    want = {*all_marks(made)}
    for m in (n for n in s.names if s[n].running()):
        # With a range, those in the cells the player has whole, and perhaps some of the others.
        there = soon(max(2, since + within - s.now()), lambda: marks_there(s[m]) <= {*marks(s[m])} <= want)
        need = marks_there(s[m])
        check(f"all {len(need)} marks are in {m}'s world", there,
              f"{s.now() - since:.0f} s after the return" if there else f"missing {sorted(need - {*marks(s[m])})[:8]}")


@case(1, "Two players 2 km apart, each with a falling tower", "WAB")
def two_towers(s, check):
    places, towers = {"A": (-1000, 0, 0), "B": (1000, 0, 0)}, {}
    for n, at in places.items():
        ground(s["W"], f"Ground {n}", at, (12, 0.5, 12))
        arrive(s, n, at)
        towers[n] = tower(s[n], f"Tower {n}", (at[0] + 3, 0, -3))
    time.sleep(2)
    each("AB", lambda n: topples(s, check, n, towers[n]))
    time.sleep(6)
    for n in "AB":
        def fallen(m, n=n):
            down = lying(s[m], towers[n][1:])
            check(f"{n}'s tower has fallen in {m}'s world", down >= 7, f"{down} of 9 boxes on the ground")

        look(s, check, places[n], fallen)
    ends_well(s, check)


@case(2, "A player walks from one tower to the other and grabs something there at once", "WAB")
def walks_over(s, check, far=180.0):
    ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
    arrive(s, "A", (1000, 0, 0))
    arrive(s, "B", (1003, 0, -far))
    here, there = tower(s["A"], "Tower A", (1004, 0, -3)), tower(s["B"], "Tower B", (1005, 0, -far - 3))
    thing = s["B"].make(box("$t", "Thing", (1000.25, 0.1, -far - 0.45)))["$t"]
    time.sleep(1)
    topples(s, check, "A", here)
    time.sleep(walk(s["A"], far) - 2)
    topples(s, check, "B", there)
    time.sleep(2.5)
    there = s.who_has((1000, 0, -far))
    check("A and B both have the place", {*"AB"} <= {*there}, there)
    for m, seconds in held_after(s, s["A"], thing, there).items():
        check(f"A holds the thing at once, in {m}'s world", seconds <= 2, f"{seconds} s after closing the hand")
    ends_well(s, check)


@case(3, "A player gets far away in a moment while their line is 3 s late", "WAB")
def late_arrival(s, check, late=3.0):
    # Whoever falls into the void stands where players arrive, and that's moved to the other place meanwhile.
    here, there = (-1000, 0, 0), (1000, 0, 0)
    for at in (here, there):
        ground(s["W"], f"Ground {at[0]}", at, (12, 0.5, 12))
    arrive(s, "A", here)
    arrive(s, "B", there)
    boxes = tower(s["B"], "Tower", (1003, 0, -3))
    time.sleep(2)
    s.late("A", late)
    time.sleep(2 * late)
    s["A"].play("right rest 0.5", f"body walk 0 1 {20 / WALK:g}")
    time.sleep(3)
    topples(s, check, "B", boxes)

    def stands(n):
        x, y, _ = position(s[n].body())
        return abs(x - there[0]) < 10 and abs(y) < 0.3

    began = s.now()
    check("A stands at the other place in A's world", soon(30, lambda: stands("A")), f"after {s.now() - began:.1f} s")

    def acts():
        try:
            mark(s["A"], 1, (996, 0.05, -5))
            return True
        except Refused as e:
            acts.why = e

    check("A can act there while the line is late", soon(20, acts), getattr(acts, "why", ""))
    time.sleep(2 * late)
    s.late("A")
    everybody_has(s, check, {"A": 1}, s.now(), within=60)

    def fallen(m):
        down = lying(s[m], boxes[1:])
        check(f"the tower has fallen in {m}'s world", down >= 7, f"{down} of 9 boxes on the ground")

    look(s, check, there, fallen)
    ends_well(s, check, within=120)
    check("A still stands there", stands("A"), position(s["A"].body()))


@case(4, "A player is cut off for two minutes, acts here, walks over and acts there, then is back", "WAB")
def cut_off(s, check, far=150.0, gone=120.0):
    ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
    arrive(s, "B", (1003, 0, -far))
    there = tower(s["B"], "Tower there", (1005, 0, -far - 4))
    again(s, "B", (1003, 0, 0))
    here = tower(s["B"], "Tower here", (1005, 0, -4))
    arrive(s, "A", (1000, 0, 0))
    # Case 44 is about somebody who has only just come in (@engine-architect).
    time.sleep(15)
    s.cut("A")
    began, made = s.now(), {"A": 0, "B": 0}

    def build_until(end):
        while s.now() - began < end:
            z = position(s["A"].body())[2]
            for n, at in (("A", (996.5 + 0.2 * (made["A"] % 10), 0.05, z - 1)), ("B", (1006.5, 0.05, 5 - 0.2 * made["B"]))):
                made[n] += 1
                mark(s[n], made[n], at)
            time.sleep(4)

    build_until(12)
    topples(s, check, "A", here)
    build_until(20)
    build_until(22 + walk(s["A"], far))
    topples(s, check, "A", there)
    build_until(gone)
    each_alone(s, check, ["A", "WB"])
    s.mend("A")
    back = s.now()
    in_ = last_return_in(s, back, most=180.0)
    s.say("BACK: " + ("nobody begins a return" if in_ is None else "not every return is in after 180 s" if in_ == math.inf else f"the last return is in {in_:.1f} s after the line was there again"))
    one = 0.0 if in_ in (None, math.inf) else in_
    took = settled_after(s, back + one)
    if took is not None:
        s.say(f"BACK: everything is settled {one + took:.1f} s after the line was there again, {took:.1f} s after all were one")
    settles_soon(check, took)
    everybody_has(s, check, made, back)
    returns_are_in(s, check, began, back)
    rest(s)
    time.sleep(2)
    for a, b in ("AB", "AW", "BW"):
        have_each_other(s, check, a, b, "once A is back")
    for name, boxes, z in (("here", here, 0), ("there", there, -far)):
        def fallen(m, name=name, boxes=boxes):
            down = lying(s[m], boxes[1:])
            check(f"the tower {name} that A toppled while cut off has fallen in {m}'s world", down >= 7, f"{down} of 9 boxes")

        look_at_end(s, (1003, 0, z), fallen)
    ends_well(s, check, within=120)


@case(5, "A ball flies out of everyone's range, and somebody comes back later", "WAB")
def lost_ball(s, check, away=75.0):
    # Down a slide 25 m high and without friction along the road, out of sight of the player who let it go. The air stops it.
    ground(s["W"], "Road", (1000, 0, -200), (6, 0.5, 212))
    x, y, z = slide(s["W"], "Slide", (1000, 0, 11), 40.0, math.radians(40))
    from_here = (1004, 0, 3)
    arrive(s, "A", from_here)
    ball = s["A"].make({"op": "create", "as": "$b", "name": "Ball", "parent": "/Plane", "components": {
        "Transform": {"position": offset((x, y - 0.4, z - 1))},
        **solid(SPHERE, [0.1] * 3, {"kind": 2, "grabbable": True, "friction": 0.0, "linear_damping": 0.1, "density": 300.0})}}, label="Ball")["$b"]
    if s.range:
        return ball_out_of_range(s, check, ball, away)
    time.sleep(away)
    lies = s["W"].place_of(ball)
    if not lies:
        raise Failed("the ball is gone from W's world")
    check("the ball has left A's range", math.dist(lies, from_here) > 100, f"{math.dist(lies, from_here):.0f} m away")
    arrive(s, "B", (lies[0] - 0.25, 0, lies[2] + 0.45))
    found = s["B"].place_of(ball)
    check("B finds it where W knows it", found and math.dist(found, lies) < 0.01, found)
    me = member(s["B"])
    grab(s["B"])
    check("B can pick it up", soon(5, lambda: holder(s["W"], ball) == me), holder(s["W"], ball))
    ends_well(s, check)


def ball_out_of_range(s, check, ball, away):
    """The rest of case 5 where nobody sees the ball go on: it leaves A's range, and time stands still there until B comes. A keeps
    the ball as it was then."""
    last, end = None, s.now() + away
    while (at := s["A"].place_of(ball)) and (near := cell_at(at) in s["A"].has()) and s.now() < end:
        last = at
        time.sleep(0.05)
    if not check("the ball has left A's range", last and at and not near, at or f"it's gone, last seen at {last}"):
        return
    time.sleep(20)
    arrive(s, "B", (1003, 0, last[2] - 15))
    check("B finds the ball", soon(30, lambda: s["B"].place_of(ball)), f"last seen by A at {last}")
    # Every player has the ball, wherever it is. It goes on once B is there.
    time.sleep(5)
    was = [None]

    def lies():
        before, was[0] = was[0], s["B"].place_of(ball)
        time.sleep(1)
        return before and was[0] and math.dist(before, was[0]) < 0.01

    soon(away, lies)
    check("it went on from where A saw it last", was[0] and was[0][2] < last[2] + 1, was[0] or "it has left B's range as well")
    ends_well(s, check)


@case(6, "The only player in a place loses power", "WAB")
def loses_power(s, check, builds=20):
    # W is the admin whose PC stores everything. What A placed more than about a second earlier must be there.
    ground(s["W"], "Ground", (1000, 0, 0), (12, 0.5, 12))
    arrive(s, "B", (0, 0, 0))
    arrive(s, "A", (1000, 0, 0))
    shaken, placed = tower(s["A"], "Tower", (1003, 0, -3)), {}
    time.sleep(2)
    for k in range(1, builds + 1):
        mark(s["A"], k, (996 + 0.2 * k, 0.05, -4))
        placed[k] = s.now()
        if k == builds - 3:
            topples(s, check, "A", shaken)
        time.sleep(0.5)
    s["A"].process.kill()
    s["A"].process.wait()
    off = s.now()
    s.say("A's PC is off")
    s.made.perhaps |= s.made.by_since("A", off - 1.0)
    safe = {f"Mark A {k}" for k, t in placed.items() if off - t > 1.0}
    time.sleep(5)
    for m in s.who_has((1000, 0, 0)):
        there = {*marks(s[m])}
        check(f"what A had placed more than a second before is in {m}'s world", safe <= there, sorted(safe - there) or f"{len(there)} of {builds}")
    arrive(s, "A", (1000, 0, 0), within=180)
    there = {*marks(s["A"])}
    check("A finds it again on returning", safe <= there, sorted(safe - there) or f"{len(there)} of {builds}")
    if s.range:
        # What A placed in the last second may be gone, and then nobody has to have it.
        s.marked = {name: at for name, at in s.marked.items() if name in there}

    def fallen(m):
        down = lying(s[m], shaken[1:])
        check(f"the tower that was falling lies on the ground in {m}'s world", down >= 7, f"{down} of 9 boxes")

    look(s, check, (1000, 0, 0), fallen)
    ends_well(s, check, within=120)


@case(7, "A ship with crates on deck, pushed by a player far from the crates", "WAB", preset="gym")
def ship(s, check, long=300.0):
    # It slides on ground with little friction. A stands beside the crates at its bow, and B pushes at its stern. In this kind of
    # world players have a body that pushes; elsewhere a heavy thing only stops them.
    ground(s["W"], "Ice", (1000, 0, -long / 2), (15, 0.5, long / 2 + 40), friction=0.0007)
    hull = s["W"].make(box("$h", "Ship", (1000, 1.0, -long / 2 - 2), half=(3, 1, long / 2), density=1.0, grabbable=False), label="Ship")["$h"]
    arrive(s, "A", (1005, 0, -long + 3))
    crates = [b for k in range(4) for b in tower(s["A"], f"Crates {k}", (998.5 + k, 2.0, -long + 3), boxes=3)]
    arrive(s, "B", (1000, 0, 0))
    time.sleep(2)
    before = {i: s["A"].place_of(i) for i in [hull, *crates]}
    time.sleep(walk(s["B"], 15) + 15)
    went = {i: [b - a for a, b in zip(before[i], s["A"].place_of(i))] for i in before}
    check("the ship has moved", went[hull][2] < -1, f"{-went[hull][2]:.2f} m")
    slid = max(math.dist(went[i], went[hull]) for i in crates)
    check("its cargo went along", slid < 0.5, f"slid at most {slid:.3f} m on deck")
    ends_well(s, check)


GATE = """#![no_std]
#![forbid(unsafe_code)]
use pe_sdk::engine::Transform;
use pe_sdk::prelude::*;

pe_sdk::component! {
    /// The control box's lever.
    pub struct Lever { open: u32 }
}
pe_sdk::component! {
    /// A gate, and the control box that moves it.
    pub struct Gate { by: ObjectId }
}
pe_sdk::link! {
    /// An open gate sinks into the ground but for a sill.
    fn moves(read: [g: Gate { by }], through: [g.by -> l: Lever { open }], write: [t: Transform { mut scale }]) |me| {
        let open = me.l.is_some_and(|l| l.open != 0);
        me.t.set_scale([1.0, if open { 0.01 } else { 1.0 }, 1.0]);
    }
}
pe_sdk::script!(components: [Lever, Gate, Transform], systems: [moves]);
"""


@case(8, "A small control box moves a large gate for a player who hasn't loaded the box", "WAB", scripts=True)
def gate(s, check, far=180.0):
    # W and A stand beside the box where the world begins, and the road leads from the edge of its floor to the gate.
    w, wall_z = s["W"], -far - 5
    ground(w, "Road", (0, 0, -32 - far / 2), (8, 0.5, far / 2))
    got = w.make({"op": "create", "as": "$l", "name": "Control box", "parent": "/Plane", "components": {
                      "Transform": {"position": offset((-3, 0.1, -5))}, **solid(BOX, [0.1] * 3, GROUND)}},
                 {"op": "create", "as": "$g", "name": "Gate", "parent": "/Plane", "components": {
                      "Transform": {"position": offset((0, 0, wall_z))}, **solid(BOX, [8, 3, 0.3], GROUND)}})
    lever, wall = got["$l"], got["$g"]
    try:
        # The script by itself first, as a world with a range wants it.
        script = w.call("world_apply", label="the gate's script", ops=[{"op": "code", "id": "$gate", "source": GATE}])["scripts"]["$gate"]["id"]
        w.call("world_apply", label="put the script on", ops=[{"op": "attach", "script": script, "to": [lever, wall], "mode": "linked"}])
    except Refused as e:
        raise Failed(f"the gate's script: {e}") from None

    def connect():
        try:
            return w.make({"op": "add", "id": lever, "component": "Lever", "fields": {"open": 0}},
                          {"op": "add", "id": wall, "component": "Gate", "fields": {"by": lever}}, label="connect the gate") is not None
        except Refused as e:
            connect.why = e

    if not soon(180, connect):
        raise Failed(f"the gate's script doesn't start: {connect.why}")
    arrive(s, "A", (0, 0, 0), within=300)
    arrive(s, "B", (0, 0, -far), within=300)
    body = s["B"].body()["id"]
    time.sleep(walk(s["B"], 10) + 1)
    z = s["B"].place_of(body)[2]
    check("the closed gate stops B", z > wall_z, f"{z - wall_z:.2f} m before it")
    s["A"].make({"op": "set", "id": lever, "field": "Lever.open", "value": 1}, label="open the gate")
    time.sleep(1)
    time.sleep(walk(s["B"], 10) + 1)

    def through(m):
        z = s[m].place_of(body)[2]
        check(f"B has walked through the open gate in {m}'s world", z < wall_z - 1, f"{wall_z - z:.2f} m past it")

    look(s, check, position(s["B"].body()), through)
    ends_well(s, check)


@case(9, "A heap across several cells, with a player at each end", "WAB")
def long_heap(s, check, things=400):
    # Low and long: its middle is out of reach of both players, and a small PC keeps up with three games of it. Its boxes are as
    # long as they may be: a hand's `reach` takes nothing with a radius above half a metre for a target.
    ground(s["W"], "Ground", (1000, 0, -things / 4), (10, 0.5, things / 4 + 12))
    # A builds it, walking along beside it.
    arrive(s, "A", (1003, 0, 0))

    def beside(z):
        time.sleep(walk(s["A"], max(0.1, position(s["A"].body())[2] - z)) + 0.7)

    long = heap(s["A"], (1000, 0, 0), things, wide=1, high=2, long_box=0.9, group=40, before=beside)
    s.say(f"{things} boxes in one heap {long:.0f} m long")
    again(s, "A", (1000, 0, 0.8))
    arrive(s, "B", (1000, 0, -long - 0.6), within=300)
    s["B"].play("body turn 180 0.5", "body wait 1")
    time.sleep(3)
    ends = {n: near(s[n], s[n].body()["id"], "Box") for n in "AB"}
    was = {i: s[n].place_of(i) for n, boxes in ends.items() for i in boxes}
    each("AB", lambda n: s[n].play(*["right reach pile 0.5", "right close", "right swing 1.4 0.4 0 0.5", "right swing -1.4 0 0 1.0",
                                     "right open", "right wait 0.3"] * 6))
    time.sleep(18)
    for n, boxes in ends.items():
        moved = sum(1 for i in boxes if math.dist(was[i], s[n].place_of(i)) > 0.02)
        check(f"the heap has moved where {n} stirred it", moved > 0, f"{moved} of {len(boxes)} boxes there")
    ends_well(s, check, within=120)


def near(p, body, name):
    """The things of that name that a player can reach."""
    return [o["id"] for o in p.query({"near": {"of": body, "within_m": 3.5}}, fields=("Name",)) if o["name"] == name]


@case(10, "A player at 100 m/s, carrying something", "WAB", preset="gym")
def fast(s, check, high=700.0):
    # A long fall: these players have a body of their own, and nothing holds back its speed. Below lies ground 8 m thick. With a
    # range B doesn't see A fall from there, so A's own world is what's looked at.
    eye = "A" if s.range else "B"
    ground(s["W"], "Ground", (1000, 0, 0), (40, 4, 40))
    plate = ground(s["W"], "Plate", (1000, high, 0), (10, 0.1, 10))
    arrive(s, "A", (1000, high, 0))
    arrive(s, "B", (1020, 0, 0))
    thing = s["A"].make(box("$t", "Thing", (1000.25, high + 0.1, -0.45)))["$t"]
    me, body = member(s["A"]), s["A"].body()["id"]
    time.sleep(1)
    grab(s["A"])
    if not soon(6, lambda: holder(s["A"], thing) == me):
        raise Failed("A didn't get hold of the thing")
    s["W"].make({"op": "delete", "id": plate}, label="let go")
    s.places.remove((1000, high, 0))

    def carried():
        """Who holds it, and how far from A's body it is, in one look: at this speed two looks are metres apart."""
        both = {o["id"]: o for o in s[eye].query({"ids": [body, thing]})}
        by = both[thing].get("held_by")
        return (by.get("member") if isinstance(by, dict) else by) == me, math.dist(position(both[body]), position(both[thing]))

    speed, looks = fastest_fall(s[eye], body, 5, carried)
    check(f"A was as fast as 100 m/s in {eye}'s world", speed >= 100, f"{speed:.0f} m/s")
    check("A held on to the thing all the way", looks and all(h for h, _ in looks), f"in {sum(h for h, _ in looks)} of {len(looks)} looks")
    far = max((d for _, d in looks), default=math.inf)
    check(f"the thing came along with A in {eye}'s world", far < 3, f"at most {far:.1f} m from A's body")
    time.sleep(3)
    ends_well(s, check)


@case(11, "Two groups who were cut off from each other meet in one place, each with its own version of it", "WABC")
def two_versions(s, check, apart=60.0):
    # W and A on one side, B and C on the other, and all but W in the same place.
    ground(s["W"], "Ground", (1000, 0, 0), (20, 0.5, 20))
    for i, n in enumerate("ABC"):
        arrive(s, n, (998 + 2 * i, 0, 2))
    # Both sides move the same two boxes. A change is refused if somebody changed the thing since it was read, so there the first
    # one stays; one that asks for no such check overwrites what came before it.
    got = s["B"].make(box("$x", "The first stays", (1000, 0.1, -4)), box("$y", "The later stays", (1000, 0.1, -6)))
    first, later = got["$x"], got["$y"]

    def move(n, x):
        s[n].make({"op": "set", "id": first, "field": "Transform.position", "value": offset((x, 0.1, -4))}, label="move the first")
        s[n].make({"op": "set", "id": later, "field": "Transform.position", "value": offset((x, 0.1, -6)), "if_version": "any"},
                  label="move the second")

    shared = tower(s["B"], "Tower", (1004, 0, -4))
    time.sleep(2)
    for n in "WA":
        s.cut(n, ["B", "C"])
    began, made = s.now(), {n: 0 for n in "ABC"}
    move("A", 996)
    topples(s, check, "B", shared)
    time.sleep(3)
    move("C", 1008)
    while s.now() - began < apart:
        for i, n in enumerate("ABC"):
            made[n] += 1
            mark(s[n], made[n], (996 + 3 * i, 0.05, -8 - 0.3 * made[n]))
        time.sleep(4)
    each_alone(s, check, ["WA", "BC"])
    for n in "WA":
        s.mend(n, ["B", "C"])
    everybody_has(s, check, made, s.now())

    def one_version(m):
        for box_id, x, whose in ((first, 996, "where the first change put it"), (later, 1008, "where the later one put it")):
            at = s[m].place_of(box_id)
            check(f"a box that both moved is {whose} in {m}'s world", at and abs(at[0] - x) < 0.05, at)
        down = lying(s[m], shared[1:])
        check(f"the tower that one side toppled has fallen in {m}'s world", down >= 7, f"{down} of 9 boxes on the ground")

    look_at_end(s, (1000, 0, 0), one_version)
    ends_well(s, check, within=120)


@case(12, "Everyone within 70 m of each other", "WABC")
def all_near(s, check, play=60.0):
    # With everybody near everybody, regions mustn't change anything: this is today's game, played hard.
    for n in "ABC":
        s.join(n)
    towers = [tower(s["W"], f"Tower {k}", (-3 + 2 * k, 0, -4)) for k in range(4)]
    loose = s["W"].make(*[box(f"$b{i}", "Loose", (0.3 * (i % 5), 0.1 + 0.21 * (i // 5), 0.6)) for i in range(20)], label="loose boxes")
    time.sleep(2)
    was = {i: s["W"].place_of(i) for i in loose.values()}
    stir = ["right reach pile 0.8", "right close", "right swing 1.4 0.3 0 0.6", "right swing -1.4 0 0 1.2", "right open", "right wait 0.3"]
    run = ["body walk 0 1 1.5", "body turn 100 0.5", "right swing 1 0 -1 0.4", "right rest 0.4"]
    carry = ["body walk 0 0.6 1", "body turn -80 0.5", "right reach top 0.8", "right close", "right lift 0.4 0.5", "right open"]
    each({"W": stir, "A": stir, "B": run, "C": carry}, lambda n: s[n].play(*{"W": stir, "A": stir, "B": run, "C": carry}[n] * 25))
    for n, t in zip("ABCW", towers):
        time.sleep(play / 5)
        topple(s[n], t)
    time.sleep(play / 5)
    ends_well(s, check)
    # How many end up on the ground is up to the physics: where the lowest box is knocked out fast enough, the rest comes down in one piece and
    # stands (@engine-architect). That everybody has them in the same places is checked above.
    down = [lying(s["W"], t[1:]) for t in towers]
    came_down = [sum(1 for i, b in enumerate(t) if i and math.dist(s["W"].place_of(b) or (math.inf,) * 3, (-3 + 2 * k, STEP / 2 + i * STEP, -4)) > STEP / 2) for k, t in enumerate(towers)]
    check("all four towers have come down", min(came_down) >= 1, f"{came_down} of 9 boxes each are elsewhere than they were, {down} on the ground")
    for k in (k for k in range(4) if down[k] < 6):
        s.say(f"the boxes of tower {k} from the bottom up: {[[round(x, 2) for x in s['W'].place_of(b) or ()] for b in towers[k][1:]]}")
    moved = sum(1 for i, at in was.items() if math.dist(at, s["W"].place_of(i)) > 0.3)
    check("hands and bodies have moved loose boxes", moved >= 3, f"{moved} of {len(was)}")


@case(13, "A cut-off player takes a hammer elsewhere and builds with it, while somebody here uses the same one", "WAB")
def two_hammers(s, check, far=120.0, gone=60.0):
    ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
    arrive(s, "A", (1000, 0, 0))
    arrive(s, "B", (1002, 0, 0))
    hammer = s["B"].make(box("$h", "Hammer", (1000.25, 0.1, -0.45)))["$h"]
    me = member(s["A"])
    time.sleep(1.5)
    s.cut("A")
    began, made = s.now(), {"A": 0, "B": 0}
    # All in one: a hand lets go when its next steps begin.
    s["A"].play("right reach first 0.8", "right wait 0.2", "right close", "right wait 0.4", "right lift 0.3 0.6",
                f"right wait {gone:g}", "body wait 3", f"body walk 0 1 {far / WALK:.2f}")
    if not soon(6, lambda: holder(s["A"], hammer) == me):
        raise Failed("A didn't get hold of the hammer")
    # For B it still lies here.
    s["B"].make({"op": "set", "id": hammer, "field": "Transform.position", "value": offset((1003, 0.1, -1))}, label="use the hammer")
    time.sleep(far / WALK + 2)
    while s.now() - began < gone:
        for n, z in (("A", -far - 1), ("B", -3)):
            made[n] += 1
            mark(s[n], made[n], (996 + 0.3 * made[n], 0.05, z))
        time.sleep(3)
    where = {n: s[n].place_of(hammer) for n in "AB"}
    check("while they're apart, B has the hammer where B put it", math.dist(where["B"], (1003, 0.1, -1)) < 0.2, where["B"])
    check("and A has it far away, in the hand", where["A"][2] < -far + 10, where["A"])
    each_alone(s, check, ["A", "WB"])
    s.mend("A")
    everybody_has(s, check, made, s.now())
    found = {}

    def hammers(m):
        found[m] = [place(o) for o in s[m].query({"name": "Hammer"}, fields=("Transform",))]
        check(f"there's one hammer in {m}'s world", len(found[m]) == 1, found[m])

    for z in (0, -far):
        look_at_end(s, (1000, 0, z), hammers)
    ends_well(s, check, within=120)
    places = {tuple(round(x, 1) for x in at) for all_ in found.values() for at in all_}
    check("and it lies in one place", len(places) == 1, sorted(places))


@case(14, "A cut-off player walks through many places where nobody is, and others come to some of them", "WAB")
def many_places(s, check, places=12, wide=32.0):
    long = places * wide
    for k in range(places):
        ground(s["W"], f"Place {k}", (1000, 0, -(k + 0.5) * wide), (8, 0.5, wide / 2))
    arrive(s, "A", (1000, 0, -2))
    arrive(s, "B", (1003, 0, -long + 2))
    time.sleep(2)
    s.cut("A")
    began, made = s.now(), {"A": 0, "B": 0}
    s["A"].play("right rest 0.5", f"body walk 0 1 {(long - 6) / WALK:.2f}", "body wait 1")
    # B turns round and comes to meet A, through a third of the places. They pass each other, and neither sees the other.
    s["B"].play("right rest 0.5", "body turn 180 1", f"body walk 0 1 {long / 3 / WALK:.2f}", "body wait 1")
    while s.now() - began < long / WALK + 5:
        for n, x in (("A", 996), ("B", 1007)):
            made[n] += 1
            mark(s[n], made[n], (x, 0.05, min(-1.0, position(s[n].body())[2])))
        time.sleep(3)
    end = position(s["A"].body())[2]
    check("A came through all places", end < -long + wide, f"{-end:.0f} of {long:.0f} m")
    each_alone(s, check, ["A", "WB"])
    s.mend("A")
    everybody_has(s, check, made, s.now())
    ends_well(s, check, within=120)


@case(15, "A player at 100 m/s comes to a floor that arrives 3 s late, reaching for something behind it", "WAB", preset="gym")
def late_floor(s, check, high=700.0, deep=6.0):
    # As in case 10 it's a fall. The floor and the thing below it are small, so with a range A learns of them only on the way.
    ground(s["W"], "Ground", (1000, -deep, 0), (40, 4, 40))
    plate = ground(s["W"], "Plate", (1000, high, 0), (10, 0.1, 10))
    arrive(s, "B", (1008, -deep, 0))
    ground(s["B"], "Floor", (1000, 0, 0), (2, 0.1, 2))
    lay = (1000.25, 0.1 - deep, -0.45)
    thing = s["B"].make(box("$t", "Thing", lay))["$t"]
    arrive(s, "A", (1000, high, 0))
    s.places.remove((1000, high, 0))
    body = s["A"].body()["id"]
    time.sleep(1)
    s.late("A", 3)
    time.sleep(7)
    s["A"].play("right reach first 0.1", *["right close", "right wait 0.2", "right open", "right wait 0.1"] * 80)
    s["W"].make({"op": "delete", "id": plate}, label="let go")
    speed, _ = fastest_fall(s["A"], body, 20, lambda: None)
    check("A was as fast as 100 m/s", speed >= 100, f"{speed:.0f} m/s")
    time.sleep(10)
    s.late("A")

    def as_it_was(m):
        at = s[m].place_of(body) or (0, math.inf, 0)
        check(f"the floor has stopped A in {m}'s world", -0.3 < at[1] < 0.5, at)
        at = s[m].place_of(thing)
        check(f"the thing below it lies where it was in {m}'s world", at and math.dist(at, lay) < 0.05, at)

    look_at_end(s, (1000, 0, 0), as_it_was)
    ends_well(s, check, within=120)


@case(16, "A player who is cut off has a place with a house; somebody else builds in it without knowing, then they meet", "WAB")
def the_real_place(s, check, builds=60.0):
    ground(s["W"], "Ground", (1000, 0, 0), (20, 0.5, 20))
    arrive(s, "B", (997, 0, 2))
    # Until every game knows that B is in: what happens to somebody cut off sooner isn't this case's question, but 11's and 14's.
    time.sleep(12)
    s.cut("B")
    house, made = tower(s["B"], "House", (997, 0, -4)), {"A": 0, "B": 0}
    began = s.now()
    arrive(s, "A", (1004, 0, 2))
    while s.now() - began < builds:
        for n, x in (("A", 1001), ("B", 992)):
            made[n] += 1
            mark(s[n], made[n], (x + 0.3 * (made[n] % 10), 0.05, -6 - made[n] // 10))
        time.sleep(3)
    each_alone(s, check, ["B", "WA"])
    s.mend("B")
    everybody_has(s, check, made, s.now())

    def stands(m):
        at = [s[m].place_of(b) for b in house]
        check(f"the house stands in {m}'s world", all(p and math.dist(p, (997, STEP / 2 + i * STEP, -4)) < 0.05 for i, p in enumerate(at)), at[-1])

    look_at_end(s, (997, 0, -4), stands)
    ends_well(s, check, within=120)


@case(17, "A player whose line is late sends a ball to where others are, and they don't have that place yet", "WAB")
def ball_to_others(s, check, far=80.0):
    ground(s["W"], "Road", (1000, 0, -100), (6, 0.5, 112))
    x, y, z = slide(s["W"], "Slide", (1000, 0, 11), 40.0, math.radians(40))
    arrive(s, "B", (1004, 0, -far))
    pins = tower(s["B"], "Pins", (1000, 0, -far), boxes=5)
    arrive(s, "A", (1004, 0, 3))
    time.sleep(2)
    s.late("A", 3)
    time.sleep(6)
    s["A"].make({"op": "create", "as": "$b", "name": "Ball", "parent": "/Plane", "components": {
        "Transform": {"position": offset((x, y - 0.4, z - 1))},
        **solid(SPHERE, [0.1] * 3, {"kind": 2, "grabbable": True, "friction": 0.0, "linear_damping": 0.1, "density": 3000.0})}}, label="Ball")
    time.sleep(30)
    s.late("A")

    def hit(m):
        down = lying(s[m], pins)
        check(f"the ball has knocked down what stood there in {m}'s world", down >= 3, f"{down} of 5 boxes on the ground")

    look_at_end(s, (1000, 0, -far), hit)
    ends_well(s, check, within=120)


@case(18, "A player walks into a place that isn't there yet, and there's no floor", "WAB")
def no_floor_yet(s, check, away=190.0, tiles=20):
    # The road is wide and there from the start; the tiles behind it are small, and the line is cut before A gets near them.
    ground(s["W"], "Road", (1000, 0, 100), (8, 0.5, 100))
    ground(s["W"], "Ground", (1000, 0, -76), (12, 0.5, 12))
    arrive(s, "B", (1000, 0, -76))
    for k in range(tiles):
        ground(s["B"], f"Tile {k}", (1000, 0, -1.5 - 3 * k), (1.5, 0.2, 1.5))
    arrive(s, "A", (1000, 0, away))
    time.sleep(2)
    s.cut("A")
    time.sleep(walk(s["A"], away + 30) + 3)
    s.mend("A")
    time.sleep(5)
    ends_well(s, check, within=120)
    at = position(s["A"].body())
    # Whoever fell too deep stands again where players arrive.
    check("A stands on something in the end", abs(at[1]) < 0.3, at)
    if not s.range:
        check("and came to the tiles", at[2] < -20, at)


@case(19, "Something rolls in a place that everybody leaves, and somebody comes back after more than a minute", "WAB")
def rolls_alone(s, check, far=110.0, gone=100.0, speed=0.15):
    # Balls without friction on a plate that's hardly tilted, in air that holds them back: after a few seconds each rolls at an even
    # speed, so how far it got says for how long time ran. All of their way lies in one cell of 32 m.
    ground(s["W"], "Road", (1008, 0, 6 - far / 2), (8, 0.5, far / 2 + 10))
    arrive(s, "A", (1008, 0, 4))
    arrive(s, "B", (1010, 0, 4))
    thick = 2.0
    tilt = math.asin(speed * thick / 9.81)
    s["A"].make({"op": "create", "as": "$p", "name": "Plate", "parent": "/Plane", "components": {
        "Transform": {"position": offset((1008, 0.8, 24)), "rotation_quat": [0, 0, math.sin(-tilt / 2), math.cos(tilt / 2)]},
        **solid(BOX, [15, 0.1, 4], {**GROUND, "friction": 0.0})}}, label="Plate")
    top = lambda x: 0.8 + 0.1 / math.cos(tilt) + (1008 - x) * math.tan(tilt)
    balls = [*s["A"].make(*[{"op": "create", "as": f"$b{i}", "name": f"Ball {i}", "parent": "/Plane", "components": {
        "Transform": {"position": offset((994.5 + i / 2, top(994.5 + i / 2) + 0.2, 22 + 2 * i))},
        **solid(SPHERE, [0.2] * 3, {"kind": 2, "friction": 0.0, "linear_damping": thick, "density": 300.0})}} for i in range(3)],
        label="Balls").values()]
    time.sleep(14)
    first = rolling(s["A"], balls)
    time.sleep(5)
    then = rolling(s["A"], balls)
    even = {b: (then[1][b] - first[1][b]) / (then[0] - first[0]) for b in balls}
    if not check("the balls roll at an even speed", all(0.8 < 60 * v / speed < 1.2 for v in even.values()),
                 [round(60 * v, 3) for v in even.values()]):
        return
    for n in "AB":
        walk(s[n], far)
    left = then
    cell = cell_at((1008, 0, 24))
    # Everybody keeps the balls when they walk away, but they roll on only for whoever is there.
    there = lambda n: member(s[n]) in {p["member"] for p in s[n].cell(cell).get("present", [])}
    end = s.now() + far / WALK + 3
    while s.now() < end:
        for n in "AB":
            now = rolling(s[n], balls)
            left = now if s.range and len(now[1]) == len(balls) and now[0] > left[0] and there(n) else left
        time.sleep(0.05)
    if s.range:
        check("nobody is in the balls' place any more", not any(there(n) for n in "AB"), f"left at frame {left[0]}")
        for n in "AB":
            now = rolling(s[n], balls)[1]
            off = [abs(now[b] - left[1][b]) for b in balls if b in now]
            check(f"{n} has the balls about where they were then", len(off) == len(balls) and max(off) < 0.1, [round(o, 3) for o in off])
        # Whoever left first is told where they stand. After that it's exactly the same for both.
        alike = lambda: (a := rolling(s["A"], balls)[1]) == rolling(s["B"], balls)[1] and len(a) == len(balls)
        told(s, check, "both have the balls in exactly the same place", alike, lambda: {n: rolling(s[n], balls)[1] for n in "AB"})
    time.sleep(gone)
    if s.range:
        # Its hashes at the signed frames say it. Whoever left first is told by the other one where the balls stand, so not from the start.
        stands = {n: {h["hash"] for h in s[n].cell(cell).get("hashes", []) if h["frame"] > left[0] + 900} for n in "AB"}
        for n, hashes in stands.items():
            check(f"time stands still there in {n}'s world", len(hashes) == 1,
                  f"{len(balls) if len(hashes) == 1 else 0} things that rolled stand; {len(hashes)} states since, {s[n].cell(cell).get('state', 'gone')}")
        check("it stands alike for both", len(set.union(*stands.values())) == 1)
    s["B"].play("right rest 0.5", f"body walk 0 -1 {far / WALK:.2f}", "body wait 1")
    if not check("B finds the balls", soon(60, lambda: (not s.range or there("B")) and len(rolling(s["B"], balls)[1]) == len(balls))):
        return
    came = s["B"].cell(cell)["present"][0]["since"] if s.range else left[0]
    time.sleep(8)
    found = rolling(s["B"], balls)
    ran = [((found[1][b] - left[1][b]) / even[b] - (found[0] - came)) / 60 for b in balls]
    away = (came - left[0]) / 60
    if s.range:
        check("somebody was away for more than a minute", away > 70, f"{away:.1f} s")
        check("the balls rolled on by one minute", all(57 < r < 62 for r in ran), f"{[round(r, 1) for r in ran]} s")
    else:
        check("the balls rolled on all the time", all(abs(r) < 2 for r in ran), f"{(found[0] - left[0]) / 60:.1f} s")
    s["A"].play("right rest 0.5", f"body walk 0 -1 {far / WALK:.2f}", "body wait 1")
    check("A finds the balls, too", soon(60, lambda: (not s.range or there("A")) and len(rolling(s["A"], balls)[1]) == len(balls)))
    time.sleep(3)
    a, b = rolling(s["A"], balls), rolling(s["B"], balls)
    off = [a[1][x] + (b[0] - a[0]) * even[x] - b[1][x] for x in balls]
    check("both have them in the same place", all(abs(o) < 0.02 for o in off), [round(o, 4) for o in off])
    # They come to rest at a wall in front of the first.
    ground(s["A"], "Wall", (max(b[1].values()) + 1.5, 1, 24), (0.1, 0.5, 4))
    time.sleep(12)
    ends_well(s, check)


def rolling(p, things):
    """How far along x each of these things is that this player's world shows, and the frame of that: (frame, {id: x})."""
    r = p.call("world_query", at="latest", fields=["Transform"], frame="world_origin", limit=256, where={"ids": things})
    p.session.made.look(p, r.get("objects", []))
    return r["frame"], {o["id"]: position(o)[0] for o in r.get("objects", [])}


@case(20, "One group has things in two places, and nobody is in one of them for a while", "WAB")
def one_group_two_places(s, check, far=150.0, off=110.0, gone=15.0):
    ground(s["W"], "Road", (1000, 0, (off - far) / 2), (8, 0.5, (off + far) / 2 + 12))
    arrive(s, "A", (1000, 0, 0))
    arrive(s, "B", (1003, 0, -far))
    # As something large it's there for B as well; once B's things hang on it, it's an ordinary group.
    group = s["A"].make({"op": "create", "as": "$g", "name": "Group", "parent": "/Plane", "components": {
        "Transform": {"position": offset((1000, 0, -2))}, "SimSize": {"metres": 64.0}}}, label="Group")["$g"]
    until("B has the group", 30, lambda: s["B"].object(group))
    places = {"A": (1002, 0, -3), "B": (1004, 0, -far - 3)}
    things = {n: list(s[n].make(
        box("$c", f"Crate {n}", (x, 0.1, z), parent=group),
        {"op": "create", "as": "$l", "name": f"Lamp {n}", "parent": group, "components": {
            "Transform": {"position": offset((x + 1, 1, z))}, "Light": {"intensity": 0.5, "range": 4}}},
        label=f"What {n} puts there").values()) for n, (x, _, z) in places.items()}
    s["A"].make({"op": "set", "id": group, "field": "SimSize.metres", "value": 1.0}, label="an ordinary group")
    time.sleep(3)
    s["A"].play("right rest 0.5", f"body walk 0 -1 {off / WALK:.2f}", "body wait 1")
    time.sleep(off / WALK + 3)
    if s.range:
        here = [n for n in "AB" if s[n].cell(cell_at(places["A"])).get("present")]
        check("nobody is in A's place any more", not here, here or "")
    time.sleep(gone)
    walk(s["A"], off)
    time.sleep(off / WALK + 3)
    back = s["A"].info()["frame"]
    for n, at in places.items():
        check(f"{n} has its crate and its lamp", soon(30, lambda: all(s[n].place_of(t) for t in things[n])))
        if s.range:
            cell = [{}]

            def guess():
                c = cell[0] = s[n].cell(cell_at(at))
                return c.get("state") != "here" or "open_since" in c or c.get("settled_frame", 0) <= back

            check(f"{n}'s place settles, and nothing there is a guess", not until_none(60, guess),
                  {k: cell[0].get(k) for k in ("state", "open_since", "settled_frame", "waits_for")})
    ends_well(s, check)


# A street of The Mercaz that is flat and free from end to end, a few steps beside where players arrive: x, and z of both ends.
STREET, ENDS = 2.4, {"A": 95.0, "B": -78.0}


@case(21, "Two players in The Mercaz: far apart, together again, and one without a connection for half a minute", "AB", preset="mercaz")
def in_the_mercaz(s, check, apart=70.0, gone=30.0):
    # What the user tests with a friend, step by step, in a world as it ships: only the two of them, who arrive where players do.
    s.hanger()
    def at_now(n):
        """Where this player's body is, or None while it has none."""
        try:
            return position(s[n].body())
        except Refused:
            return None

    def stands(n):
        """Where this player's body is. Whoever has none, after a fall for example, gets some time to come back."""
        began, got = s.now(), at_now(n)
        if not got:
            got = until(f"{n} has a body again", 30, lambda: at_now(n))
            s.say(f"{n} had no body for {s.now() - began:.1f} s more, and is at {got and [round(v, 1) for v in got]} now")
        return got

    def steps(n, x, z):
        """Walks to a place on the street: sideways first, if at all, then along it. How long that takes."""
        at, does, takes = stands(n), [], 0.0
        across, along = x - at[0] if x is not None else 0, z - at[2]
        # Every script begins with the player facing -z, whatever the last one ended with, and there right is +x.
        if abs(across) > 0.05:
            does.append(f"body walk {1 if across > 0 else -1} 0 {abs(across) / WALK:.2f}")
            takes += abs(across) / WALK
        if along > 0:
            does.append("body turn 180 1")
            takes += 1
        does.append(f"body walk 0 1 {abs(along) / WALK:.2f}")
        takes += abs(along) / WALK
        s[n].play("right rest 0.5", *does, "body wait 1")
        return takes + 1.5

    def go(**where):
        """Both walk to where they're told, at once; checks that they get there."""
        ways, left = {n: [] for n in where}, dict(where)
        # A walk goes by the clock, so a game whose frames come late is there too early. Then it walks the rest.
        for _ in range(4):
            ends = max(steps(n, *to) for n, to in left.items()) + s.now()
            while True:
                for n in where:
                    ways[n].append(at_now(n))
                if s.now() >= ends:
                    break
                time.sleep(1)
            left = {n: to for n, to in left.items() if (p := at_now(n)) and abs(p[2] - to[1]) > 1.5}
            if not left:
                break
            s.say(f"walks on, since it isn't there yet: {', '.join(left)}")
        for n, (x, z) in where.items():
            s.say(f"{n}'s way, z and height once a second: " + ", ".join(f"{p[2]:.0f} {p[1]:.1f}" if p else "no body" for p in ways[n]))
            lost = next((i for i, p in enumerate(ways[n]) if not p or p[1] < -0.5), None)
            check(f"{n} has ground under its feet all the way to z = {z:g}", lost is None,
                  "" if lost is None else f"from the {lost}th second on not: {[p and [round(v, 1) for v in p] for p in ways[n][max(lost - 1, 0):lost + 3]]}")

            def there(n=n, x=x, z=z):
                at = at_now(n)
                return at and math.dist((at[0], at[2]), (x if x is not None else at[0], z)) < 2 and abs(at[1]) < 0.4
            if not check(f"{n} walks to z = {z:g}", soon(10, there), (p := at_now(n)) and [round(v, 2) for v in p]):
                # Everything after this happens there, and a game refuses changes from somebody who isn't.
                raise Failed(f"{n} didn't get to z = {z:g}, " + ("but stands elsewhere" if at_now(n) else "since they have no body any more"))

    def sees(n, other):
        """Whether the other one's body is in this player's world."""
        who = member(s[other])
        return any(o["components"]["Player"]["owner"] == who for o in s[n].query({"has": "Player"}))

    began = s.now()
    s.join("B")
    check("A sees B's body soon after they came", soon(10, lambda: sees("A", "B")), f"{s.now() - began:.1f} s after B's game was started")
    check("and B sees A's", soon(10, lambda: sees("B", "A")))
    go(A=(STREET, ENDS["A"]), B=(STREET + 1, ENDS["B"]))
    s.places += [(STREET, 0, z) for z in ENDS.values()]
    at = {n: (0.0, 0, z + (3 if z > 0 else -3)) for n, z in ENDS.items()}
    towers = {n: takes_out(s[n], f"Tower {n}", [(x, STEP / 2 + i * STEP, z) for i in range(10)]) for n, (x, _, z) in at.items()}
    time.sleep(3)
    each("AB", lambda n: topples(s, check, n, towers[n]))
    if s.range:
        for n, other in ("AB", "BA"):
            check(f"{n} doesn't have {other}'s place", other not in s.who_has(at[n]), s.who_has(at[n]))
            told(s, check, f"{n} has {other}'s body where {other} stands", lambda: has_body(s, n, other), lambda: has_body(s, n, other, say=True))
    time.sleep(apart)

    def same_places(where):
        """That both have the fallen tower that stood there, box by box in the same places."""
        boxes = towers[where][1:]
        for n in "AB":
            check(f"{n} has all of {where}'s boxes", soon(30, lambda: all(s[n].place_of(b) for b in boxes)))
            down = lying(s[n], boxes)
            check(f"{where}'s tower has fallen in {n}'s world", down >= 7, f"{down} of 9 boxes on the ground")

        def off():
            a, b = ([s[n].place_of(i) for i in boxes] for n in "AB")
            far = max((math.dist(p, q) if p and q else math.inf) for p, q in zip(a, b))
            return f"up to {far:.3f} m apart" if far > 0.01 else None

        left = until_none(30, off)
        check(f"both see {where}'s boxes in the same places", not left, left or "")

    go(A=(None, ENDS["B"]))
    check("A sees B's body again", soon(10, lambda: sees("A", "B")))
    same_places("B")
    go(A=(None, ENDS["A"]), B=(None, ENDS["A"]))
    same_places("A")

    # Without a connection for half a minute, each moves two boxes that lie here, to places of their own.
    s.cut("B")
    time.sleep(5)
    moved = {}
    for n, boxes, x in (("A", towers["A"][2:4], -2.0), ("B", towers["A"][4:6], -1.0)):
        for k, b in enumerate(boxes):
            moved[b] = (n, (x, STEP / 2, ENDS["A"] + 6 + k))
            s[n].make({"op": "set", "id": b, "field": "Transform.position", "value": offset(moved[b][1])}, label="moves a box")
    time.sleep(gone - 5)
    s.mend("B")
    back = s.now()

    def not_yet():
        return [f"{by}'s {b} isn't there in {n}'s world" for n in "AB" for b, (by, to) in moved.items()
                if not (p := s[n].place_of(b)) or math.dist(p, to) > 0.05]

    left = until_none(120, not_yet)
    check("both see all four boxes where they were moved to, within two minutes", not left, left or f"{s.now() - back:.0f} s after B was back")
    check("and see each other", soon(10, lambda: sees("A", "B") and sees("B", "A")))
    ends_well(s, check, within=120)


@case(22, "A player falls into the void far from where players arrive: once with nobody near, once with somebody", "WAB")
def falls_far_away(s, check, far=1000.0, within=10.0):
    ground(s["W"], "Plate", (far, 0, 0), (3, 0.5, 3))

    def falls(who):
        """A walks over the edge, while players arrive 1 km away, where W is."""
        s.arrive_at((0, 0, 0))
        if s.range:
            # A sun is everywhere, so everybody would have the thing that marks the place, however far away.
            s.seen_from_afar(False)
        time.sleep(3)
        s["A"].play("right rest 0.5", f"body walk 0 1 {8 / WALK:g}", "body wait 1")

        def at():
            try:
                return position(s["A"].body())
            except Refused:
                return None

        fell = until_none(15, lambda: not ((p := at()) and p[1] < -5) and "not yet")
        check(f"A falls, {who}", not fell, at())
        began = s.now()
        back = soon(60, lambda: (p := at()) and math.dist((p[0], p[2]), (0, 0)) < 20 and abs(p[1]) < 0.3)
        check(f"A stands where players arrive within {within:g} s, {who}", back and s.now() - began < within, f"{s.now() - began:.1f} s after falling 5 m, at {at()}")
        time.sleep(3)
        me, mine = member(s["A"]), at()
        for n in s.who_has((0, 0, 0)):
            there = [position(o) for o in s[n].query({"has": "Player"}) if o["components"]["Player"]["owner"] == me]
            check(f"{n} sees A at the same place, once", len(there) == 1 and mine and math.dist(there[0], mine) < 0.05, there)
        if s.range:
            s.seen_from_afar(True)

    arrive(s, "A", (far, 0, 1))
    falls("with nobody near")
    arrive(s, "B", (far - 1, 0, 1))
    again(s, "A", (far + 1, 0, 1))
    falls("with B near")
    check("B stands where it stood", math.dist(position(s["B"].body()), (far - 1, 0, 1)) < 3, position(s["B"].body()))
    ends_well(s, check)


@case(23, "A player carries something out of another's range, who fetches it there and brings it back", "WAB")
def fetched(s, check, far=120.0):
    ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
    arrive(s, "A", (1000, 0, 0))
    arrive(s, "B", (1002, 0, 0))
    parcel = s["B"].make(box("$p", "Parcel", (1000.25, 0.1, -0.45)))["$p"]
    time.sleep(1.5)

    def carries(n, others, metres, *before):
        """Takes the parcel, walks with it, and puts it down. How long the way takes."""
        way = metres / WALK
        s[n].play("right reach first 0.8", "right wait 0.2", "right close", "right wait 0.4", "right lift 0.3 0.6",
                  f"right wait {way + 2:.2f}", "right lift -0.25 0.6", "right open", "right wait 0.5", "right rest 0.5",
                  "body wait 3", *before, f"body walk 0 1 {way:.2f}", "body wait 1")
        for m in [n, *others]:
            check(f"{n} has the parcel in the hand in {m}'s world", soon(3, lambda: holder(s[m], parcel) == member(s[n])), holder(s[m], parcel))
        time.sleep(way + 5)

    def lies(n, near, what):
        """Where the parcel lies in this player's world, on the ground near that place."""
        ok = soon(20, lambda: not holder(s[n], parcel) and (at := s[n].place_of(parcel)) and at[1] < 0.2 and abs(at[2] - near) < 3)
        check(f"{what} in {n}'s world", ok, s[n].place_of(parcel))
        return s[n].place_of(parcel)

    carries("A", "B", far)
    there = lies("A", -far, "the parcel lies where A put it down")
    # B wasn't there when A put it down, and is told.
    at_it = lambda: there and (p := s["B"].place_of(parcel)) and math.dist(p, there) < 0.05
    told(s, check, "B, far away, has the parcel where it lies", at_it, lambda: s["B"].place_of(parcel))
    # A steps aside, and B walks to where the parcel is within reach, as it was for A.
    s["A"].play("right rest 0.5", f"body walk 1 0 {3 / WALK:.2f}", "body wait 1")
    at = position(s["B"].body())
    x, z = there[0] - 0.25 - at[0], at[2] - (there[2] + 0.45)
    s["B"].play("right rest 0.5", f"body walk {-1 if x < 0 else 1} 0 {abs(x) / WALK:.3f}", f"body walk 0 1 {z / WALK:.3f}", "body wait 1")
    time.sleep((abs(x) + z) / WALK + 1)
    check("B finds the parcel where A put it down", soon(20, lambda: (p := s["B"].place_of(parcel)) and math.dist(p, there) < 0.05), s["B"].place_of(parcel))
    carries("B", "A", far, "body turn 180 1")
    back = lies("B", 0, "the parcel lies where it came from")
    s["A"].play("right rest 0.5", "body turn 180 1", f"body walk 0 1 {far / WALK:.2f}", "body wait 1")
    time.sleep(far / WALK + 2)
    check("A finds it where B put it down", soon(20, lambda: (p := s["A"].place_of(parcel)) and math.dist(p, back) < 0.05), s["A"].place_of(parcel))
    ends_well(s, check)


def tent(ref, at, parent="/Plane", rows=24):
    """The operation that creates a loose box drawn with a mesh that no player has yet, too large to come along with the box."""
    points = [(0.05 * math.cos(i), 0.1 * i / rows, 0.05 * math.sin(i)) for i in range(rows)]
    sides = [(0, i, i + 1) for i in range(1, rows - 1)]
    mesh = b"".join([b"PEM1", struct.pack("<I", len(points)), *(struct.pack("<3f", *p) for p in points),
                     struct.pack("<I", len(sides)), *(struct.pack("<3I", *t) for t in sides)])
    own = box(ref, "Tent", at, parent=parent)
    own["components"]["Renderer"]["mesh"] = {"bytes": base64.b64encode(mesh).decode()}
    return own


def holds(p, mesh):
    """Whether this player's game has the bytes of a mesh. It takes a mesh by its hash only then, and here it's only asked."""
    try:
        p.call("world_apply", label="asked", mode="dry_run", ops=[{"op": "create", "name": "Asked", "parent": p.session.hangs_on or "/Plane", "components": {
            "Transform": {"position": offset((0, 1, 0))}, "Renderer": {"mesh": mesh, "size": [0.05] * 3}}}])
    except Refused as e:
        if "doesn't hold blob" in str(e):
            return False
        raise
    return True


def picture(seed, side=184):
    """A picture of about 100 KB: noise, which no packing makes smaller."""
    rng = random.Random(seed)
    rows = b"".join(b"\0" + rng.randbytes(3 * side) for _ in range(side))
    part = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(rows)) + part(b"IEND", b"")


def sound(seed, seconds=1.2, rate=44_100):
    """A sound of about 100 KB: very quiet noise."""
    rng, out = random.Random(seed), io.BytesIO()
    with wave.open(out, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(b"".join(struct.pack("<h", rng.randint(-30, 30)) for _ in range(int(seconds * rate))))
    return out.getvalue()


def has_file(p, field, ref):
    """Whether this player's game has all of a file: a picture or a sound. It says so of one that it is only asked to use. `field`: the
    component and the field that take such a file."""
    component, name = field
    more = {"Standard": {"Material": {}}, "Sound": {}}[component]
    try:
        got = p.call("world_apply", label="asked", mode="dry_run", ops=[{"op": "create", "name": "Asked", "parent": p.session.hangs_on or "/Plane", "components": {
            "Transform": {"position": offset((0, 1, 0))}, **more, component: {**CLIP, name: ref} if component == "Sound" else {name: ref}}}])
    except Refused as e:
        # Any other refusal means that this question is asked wrongly. It mustn't end the case.
        if "doesn't hold blob" not in str(e) and not any("asked wrongly" in l for _, l in p.session.log):
            p.session.say(f"asked wrongly for a file: {str(e)[:300]}")
        return False
    return "doesn't have the bytes of the file" not in json.dumps(got)


# A sound of a file, and not one of the game's own.
CLIP = {"kind": 1, "gain": 0.1, "radius": 5.0}


def brings(s, check, who, at, within, seed):
    """`who` gives three things something of their own there: a model, a picture and a sound, of about 100 KB each, one after the other.
    `within`: how soon each of the others must have all of it, by name; None: how soon they have it is only said, since whoever is far away
    and saves nothing needn't have what they can't see (@engine-architect). Gives back what was brought, to ask others for it later."""
    p, brought = s[who], []
    parent = "/Plane" if s.preset == "plane" else hangs(p)
    for k, (what, field) in enumerate({"model": None, "picture": ("Standard", "color_map"), "sound": ("Sound", "asset")}.items()):
        place = (at[0] + 0.5 * k, at[1], at[2])
        size = None
        if field is None:
            op = tent("$t", place, parent=parent, rows=4200 + seed)
        else:
            op = box("$t", f"Brought {what}", place, parent=parent)
            data = (picture if what == "picture" else sound)(seed)
            # What a query shows of a file is the size of the list of its pieces alone.
            file, size = {"bytes": base64.b64encode(data).decode()}, len(data)
            op["components"].update({"Material": {}, "Standard": {"color_map": file}} if what == "picture" else {"Sound": {**CLIP, "asset": file}})
        since = s.now()
        try:
            thing = p.make(op, label=f"{who} brings a {what}")["$t"]
        except Refused as e:
            check(f"{who} can bring a {what}", False, str(e)[:400])
            continue
        parts = p.object(thing)["components"]
        ref = parts["Renderer"]["mesh"] if field is None else parts[field[0]][field[1]]
        brought.append((what, field, ref))
        took = {}

        def gets(n):
            has = lambda: holds(s[n], ref) if field is None else has_file(s[n], field, ref)
            took[n] = s.now() - since if soon((within[n] or 5) + 15, has) else None

        each(list(within), gets)
        s.say(f"BROUGHT: a {what} of {(size or ref.get('len', 0)) / 1000:.0f} kB from {who}: " + ", ".join(f"{n} had it {'not at all' if t is None else f'after {t:.1f} s'}" for n, t in took.items()))
        must = {n: t for n, t in within.items() if t is not None}
        late = {n: "not at all" if took[n] is None else f"after {took[n]:.1f} s" for n, t in must.items() if took[n] is None or took[n] > t}
        if must:
            check(f"the {what} that {who} brings is with {', '.join(f'{n} within {t:g} s' for n, t in must.items())}", not late, late or "")
    return brought


def has_what_was_brought(s, check, n, brought, when, within=10.0):
    """That somebody who came later has all of it too, once they are in."""
    since, lacks = s.now(), []
    for what, field, ref in brought:
        has = lambda: holds(s[n], ref) if field is None else has_file(s[n], field, ref)
        if not soon(max(0.1, since + within - s.now()), has):
            lacks.append(what)
    check(f"{n} has what was brought, {when}", not lacks, f"lacks: {', '.join(lacks)}" if lacks else f"after {s.now() - since:.1f} s")


@case(24, "What a thing looks like comes along when somebody walks up to it, and whoever opened the world gets it too", "WAB")
def looks_come_along(s, check, far=120.0):
    ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
    arrive(s, "A", (1000, 0, -far))
    arrive(s, "B", (1002, 0, 0))
    thing = s["A"].make(tent("$t", (1000, 0.1, -far - 1.5)))["$t"]
    mesh = s["A"].object(thing)["components"]["Renderer"]["mesh"]
    check("a game says so when it lacks a mesh", not holds(s["A"], {**mesh, "hash": "ab" * 32}))
    check("A has the mesh it made", mesh.get("len", 0) > 256 and holds(s["A"], mesh), mesh)
    time.sleep(3)
    told(s, check, "B, 120 m away, has the thing as well", lambda: s["B"].place_of(thing), lambda: "not there")
    way = far / WALK
    s["B"].play("right rest 0.5", f"body walk 0 1 {way:.2f}", "body wait 1")
    time.sleep(way + 1)
    check("B sees the thing there", soon(20, lambda: s["B"].place_of(thing)), s["B"].place_of(thing))
    asked = s.now()
    check("B has what it looks like", soon(30, lambda: holds(s["B"], mesh)), f"{s.now() - asked:.1f} s after the thing was there")
    check("whoever opened the world has it too, 1 km away", soon(60, lambda: holds(s["W"], mesh)), f"{s.now() - asked:.1f} s after that")
    ends_well(s, check)


@case(25, "A player goes to a second world, stays connected to the first, and comes back to it", "WABZ")
def two_worlds(s, check):
    ground(s["W"], "Yard", (1000, 0, 0), (12, 0.5, 12))
    arrive(s, "A", (1000, 0, 0))
    arrive(s, "B", (1002, 0, 0))
    # Z has a world of their own.
    s["Z"].start()
    until("Z opens a world", 120, lambda: s._up(s["Z"]))
    mine = s["B"].make(box("$g", "Going", (1003, 0.1, -3)), box("$s", "Staying", (1001, 0.1, -3)))
    going, staying = mine["$g"], mine["$s"]
    check("A has B's two boxes", soon(5, lambda: s["A"].place_of(going) and s["A"].place_of(staying)))

    def of_b(n):
        """Where B's body is in the world that this player is in, who has another name for B in each."""
        is_b = (lambda who: who != member(s["Z"])) if n == "Z" else (lambda who: who == member(s["B"]))
        return next((position(o) for o in s[n].query({"has": "Player"}) if is_b(o["components"]["Player"]["owner"])), None)

    def goes(to, sees, what):
        """B enters the world that `to` is in, by address, and stays connected to the one they were in. An agent goes on asking the
        world its game began in. So what tells is that B's steps move their body there, as `sees` has it."""
        began, was = s.now(), None
        s["B"].tell(f"enter {HOST}:{s.front[to]}")
        while True:
            was = was or of_b(sees)
            s["B"].play("right rest 0.2", "body walk 0 1 0.3")
            time.sleep(2)
            at = of_b(sees)
            if was and at and math.dist(was, at) > 0.5:
                break
            if s.now() - began > 90:
                raise Failed(f"B's steps don't move them in {what} within 90 s: {was}, {at}")
        s.say(f"B walks in {what} after {s.now() - began:.1f} s")

    goes("Z", "Z", "Z's world")
    left = of_b("A")
    s["B"].play("right rest 0.2", "body walk 0 1 0.5")
    time.sleep(2)
    check("B's steps in Z's world don't move them in the first one", of_b("A") == left, [left, of_b("A")])
    # What happens at B's place meanwhile: something goes, something comes, and something is moved.
    s["A"].make({"op": "delete", "id": going}, label="gone")
    new = s["A"].make(box("$n", "New", (1002, 0.1, 3)))["$n"]
    s["A"].play("right rest 0.5", "body walk 1 0 1", "body wait 1")
    time.sleep(12)
    goes("W", "A", "the first world again")
    check("B has what A made meanwhile", soon(30, lambda: s["B"].place_of(new)), s["B"].place_of(new))
    check("B doesn't have what A deleted meanwhile", soon(30, lambda: not s["B"].object(going)))
    s["Z"].quit()
    check("Z's game ended as asked", s["Z"].process.returncode == 0, s["Z"].process.returncode)
    s.names.remove("Z")
    ends_well(s, check)


def home_of(p, below=None):
    """The folder of a player's home, or of the one below that folder."""
    found = [d for d, _, files in os.walk(below or p.home) if "domain.toml" in files and os.path.basename(d) == "home"]
    if len(found) != 1:
        raise Failed(f"{p.name} has {len(found)} homes: {found}")
    return found[0]


def reopens(s, **settings):
    """W, who has their home open, closes it and opens it again, with these lines changed in its settings."""
    w = s["W"]
    w.quit()
    if w.process.returncode:
        raise Failed(f"W's game ended with {w.process.returncode} when it closed its home")
    if settings:
        file = os.path.join(home_of(w), "domain.toml")
        with open(file, encoding="utf-8") as f:
            lines = [l for l in f.read().splitlines() if l.split("=")[0].strip() not in settings]
        with open(file, "w", encoding="utf-8") as f:
            f.write("\n".join([*lines, *(f"{k} = {v}" for k, v in settings.items())]) + "\n")
    since = len(w.lines)
    w.start()
    until("W opens the home again", 120, lambda: s._up(w))
    w.tell("row 4 admin")
    until("whoever comes in is an admin", 30, lambda: w.said("comes in by Stranger", since))


@case(26, "A friend builds far out in a player's home, everybody leaves, and another friend finds it there", "WAB", preset="home")
def built_in_a_home(s, check, far=120.0):
    # A new home lets nobody in, and is there as a whole.
    reopens(s, private="false", **({"range": s.range} if s.range else {}))
    s.hanger()
    # On the ground outside, beyond the court with its terraces. W stays in the court.
    at = 250.0
    arrive(s, "A", (at, 0, -far))
    thing = s["A"].make(tent("$t", (at, 0.1, -far - 1.5), parent=hangs(s["A"])))["$t"]
    mesh = s["A"].object(thing)["components"]["Renderer"]["mesh"]
    stands = s["A"].place_of(thing)
    check("whoever opened the home has what it looks like", soon(60, lambda: holds(s["W"], mesh)))
    # W's PC saves the home, so W must have it all soon, however far away they stand.
    far_off = (at + 3, 0.1, -far - 3)
    brought = brings(s, check, "A", far_off, {"W": 5.0}, 26)
    s["A"].quit()
    s.names.remove("A")
    time.sleep(3)
    # W comes in again where players arrive, so that place goes back first, or W would stand beside the thing.
    s.arrive_at((at - 4, 0, 0))
    time.sleep(3)
    # W's home is closed and opened again with that, after whoever brought something had left: if W didn't have it all, it would be gone for everybody.
    reopens(s)
    has_what_was_brought(s, check, "W", brought, "after the home was closed and opened again")
    check("W stands far from it", soon(30, lambda: math.dist(position(s["W"].body()), stands) > far - 10), stands_at(s["W"]))
    has = lambda: (p := s["W"].place_of(thing)) and math.dist(p, stands) < 0.05
    told(s, check, "W has the thing where A left it", has, lambda: [s["W"].place_of(thing), stands])
    arrive(s, "B", (at + 2, 0, 0))
    has_what_was_brought(s, check, "B", brought, "though whoever brought it had left before")
    s.looks.append((far_off, lambda n: has_what_was_brought(s, check, n, brought, "coming in last"), False))
    way = far / WALK
    s["B"].play("right rest 0.5", f"body walk 0 1 {way:.2f}", "body wait 1")
    time.sleep(way + 1)
    there = lambda: (p := s["B"].place_of(thing)) and math.dist(p, stands) < 0.05
    has_what_was_brought(s, check, "B", brought, "near enough to see it", within=2.0)
    check("B finds it where A left it", soon(30, there), [s["B"].place_of(thing), stands])
    check("B has what it looks like", soon(30, lambda: holds(s["B"], mesh)))
    told(s, check, "W has B's body where B stands, 120 m away", lambda: has_body(s, "W", "B"), lambda: has_body(s, "W", "B", say=True))
    ends_well(s, check)


def told(s, check, what, ask, detail, within=30):
    """That a change far away has arrived within that time, and how long it took. Players name what changed about every 5 s, so more
    than 10 s again and again means that answers are turned down or asked for anew (@engine-architect)."""
    began = s.now()
    ok = soon(within, ask)
    return check(what, ok, f"after {s.now() - began:.1f} s" if ok else detail())


NOWHERE = "no body in their own world"


def stands_at(p):
    """Where a player stands in their own world, or that they have no body there."""
    try:
        return position(p.body())
    except NoBody:
        return NOWHERE


def has_body(s, n, other, within=0.1, say=False):
    """Whether the other one's body is in this player's world, once, and where that one stands. `say`: both places instead."""
    who = member(s[other])
    has = [position(o) for o in s[n].query({"has": "Player"}) if o["components"]["Player"]["owner"] == who]
    stands = stands_at(s[other])
    if say:
        return {f"in {n}'s world": has, f"{other} stands at": stands}
    return len(has) == 1 and stands != NOWHERE and math.dist(has[0], stands) < within


def have_each_other(s, check, a, b, when):
    """That each of the two has the other one's body where that one stands."""
    for n, other in ((a, b), (b, a)):
        told(s, check, f"{n} has {other}'s body where {other} stands, {when}", lambda: has_body(s, n, other), lambda: has_body(s, n, other, say=True))


def walks_and_tells(s, check, who, other, way, *turn, look=None):
    """`who` walks that far. Where they and the other one were, in the world of each, is said if they had no body on the way or didn't
    get there. `look` is called all the while with where both stand, each in their own world."""
    def where(n, whose):
        try:
            has = [position(o) for o in s[n].query({"has": "Player"}) if o["components"]["Player"]["owner"] == member(s[whose])]
        except Refused as e:
            return str(e)[:80]
        return [[round(x, 1) for x in at] for at in has]

    def stands(n):
        at = stands_at(s[n])
        return None if at == NOWHERE else at

    began, trail, missing = s.now(), [], 0.0
    start = stands(who)
    s[who].play("right rest 0.5", *turn, f"body walk 0 1 {way / WALK:.2f}", "body wait 1")
    end, told_at, gone = began + way / WALK + 2 + len(turn), -math.inf, None
    while s.now() < end:
        mine, theirs = stands(who), stands(other)
        if mine is None:
            gone = s.now() if gone is None else gone
            missing = max(missing, s.now() - gone)
        else:
            gone = None
        if look and mine and theirs:
            look(mine, theirs)
        if s.now() - told_at >= 1:
            told_at = s.now()
            trail.append(f"{told_at - began:.0f} s: {who} at {where(who, who)}, for {other} at {where(other, who)}; {other} at {where(other, other)}")
        time.sleep(0.1)
    at = stands(who)
    went = math.dist(start, at) if start and at else None
    # A game that's a little behind may still have them under way.
    good = missing == 0 and went is not None and abs(went - way) < 5
    check(f"{who} walks {way:g} m and has a body all the way", good,
          f"{went:.1f} m" if good else f"{'no body in the end' if went is None else f'{went:.1f} m'}, without a body for up to {missing:.1f} s")
    return good, trail


def say_way(s, trail):
    for l in trail:
        s.say(f"on the way, {l}")


def comes_over(s, check, who, to, way, *turn):
    """`who` walks up to the other one, who looks for them all the while."""
    since, longest, looked, nearest = None, 0.0, 0, math.inf

    def look(mine, theirs):
        nonlocal since, longest, looked, nearest
        nearest = min(nearest, math.dist(mine, theirs))
        if math.dist(mine, theirs) < 40:
            looked += 1
            # Two games are asked one after the other, and by then somebody who walks is further on.
            if has_body(s, to, who, 3.0):
                since = None
            else:
                since = since or s.now()
                longest = max(longest, s.now() - since)

    there, trail = walks_and_tells(s, check, who, to, way, *turn, look=look)
    seen = check(f"{to} sees {who} come over the last 40 m", looked > 10 and longest < 1.0,
                 f"looked {looked} times, not there for up to {longest:.1f} s, {nearest:.1f} m apart at the nearest")
    if not (there and seen):
        say_way(s, trail)
    have_each_other(s, check, who, to, f"once {who} has come to {to}")


# Whoever arrives looks along -z.
ROUND = "body turn 180 1"


@case(27, "Somebody arrives far away and walks up to a player, who sees them all the way, and then the other way round", "WAB")
def walks_up(s, check, far=120.0):
    both_walk_up(s, check, far)
    ends_well(s, check)


def both_walk_up(s, check, far):
    # In case 26 one player didn't have the body of another at all, who stood 2.6 m away for a minute (2026-12-25, 712980b0f).
    ground(s["W"], "Road", (1000, 0, -far / 2), (8, 0.5, far / 2 + 12))
    arrive(s, "A", (1000, 0, 0))
    arrive(s, "B", (1002, 0, -far))
    have_each_other(s, check, "A", "B", f"{far:g} m away")
    comes_over(s, check, "B", "A", far - 3, ROUND)
    there, trail = walks_and_tells(s, check, "A", "B", far)
    if not there:
        say_way(s, trail)
    have_each_other(s, check, "A", "B", "after A walked away")
    comes_over(s, check, "A", "B", far - 3, ROUND)


@case(28, "A home that a friend has been in is opened again, and somebody arrives far away and walks up to its owner", "WAB", preset="home")
def walks_up_in_a_home(s, check, far=120.0, at=250.0):
    # As case 26 was played when W didn't have B's body: there W stood out by the tent (@diverge-eng, @provenance-eng).
    reopens(s, private="false", **({"range": s.range} if s.range else {}))
    s.hanger()
    arrive(s, "A", (at, 0, -far))
    s["A"].make(tent("$t", (at, 0.1, -far - 1.5), parent=hangs(s["A"])))
    time.sleep(3)
    s["A"].quit()
    s.names.remove("A")
    time.sleep(3)
    # Players still arrive out there, W too.
    reopens(s)
    out_there = lambda: math.dist(position(s["W"].body()), (at, 0, -far)) < 3
    check("W stands out by the tent", soon(30, out_there), stands_at(s["W"]))
    arrive(s, "B", (at + 2, 0, 0))
    have_each_other(s, check, "W", "B", f"{far:g} m away")
    comes_over(s, check, "B", "W", far - 3)
    ends_well(s, check)


def back_at_once(s, check, who, others, killed, number, away=5.0, within=IN_WITHIN):
    """`who` quits, or their game is ended from outside, and they start it again a moment later: they are let in by everybody, find what
    happened meanwhile, and what they made is still theirs. The arrival spot stays where it is."""
    how = "whose game was killed" if killed else "who quit"
    other = others[0]
    mark(s[who], number, (6 + number, 0.05, 4))
    time.sleep(3)
    if killed:
        s[who].process.kill()
        s[who].process.wait()
    else:
        s[who].quit()
    s.say(f"{who}'s game has ended")
    mark(s[other], number, (6 + number, 0.05, 5))
    time.sleep(away)
    began = s.now()
    s[who].start(s.names[0])
    # Whoever takes longer than they should gets some more time all the same, so that the rest can be looked at.
    came = soon(120, lambda: s._up(s[who]))
    check(f"{who}, {how}, is in again within {within:g} s", came and s.now() - began < within, f"{s.now() - began:.1f} s" if came else "not after 120 s")
    if not came:
        raise Failed(f"{who}, {how}, never got in again")
    for n in others:
        have_each_other(s, check, n, who, f"after {who}, {how}, came back")
    want = {f"Mark {n} {k}" for n in (who, other) for k in range(1, number + 1)}
    for n in (who, *others):
        told(s, check, f"{n} has all marks", lambda: want <= {*marks(s[n])}, lambda: sorted(want - {*marks(s[n])}))
    not_let_in = [f"{n} at {at:.1f} s: {l[:160]}" for n in (who, *others) for at, l in s[n].lines if at > began + within and "NotAdmitted" in l]
    check(f"nobody refuses {who} any more", not not_let_in, not_let_in[:3] or "")


@case(29, "A player quits and starts the game again five seconds later, and then once more after it was killed", "WA")
def comes_back_at_once(s, check):
    # Whoever did that was refused for good on 177a298ef (2026-12-25, the third player of case 26; @provenance-eng).
    arrive(s, "A", (3, 0, 0))
    have_each_other(s, check, "W", "A", "to begin with")
    back_at_once(s, check, "A", ["W"], False, 1)
    back_at_once(s, check, "A", ["W"], True, 2)
    ends_well(s, check)


@case(30, "The same with three players, of whom one has to let the other in who didn't open the domain", "WAB")
def comes_back_at_once_among_three(s, check):
    arrive(s, "A", (3, 0, 0))
    arrive(s, "B", (-3, 0, 0))
    have_each_other(s, check, "A", "B", "to begin with")
    back_at_once(s, check, "B", ["A", "W"], False, 1)
    back_at_once(s, check, "B", ["A", "W"], True, 2)
    ends_well(s, check)


def keeps_busy(s, n, home, over, trouble, does=("walks", "waves", "drops")):
    """Until `over`, this player walks to and fro by `home`, waves a hand, and lets one of ten boxes fall every three seconds, or only
    some of that."""
    x, z = home
    side = [(x + 2.5, STEP / 2 + 0.01, z - 1 - 0.7 * i) for i in range(10)]
    got = s[n].make(*[box(f"$b{i}", f"Busy {n} {i}", at) for i, at in enumerate(side)], label=f"{n}'s boxes") if "drops" in does else {}
    boxes, again_at, k = list(got.values()), 0.0, 0
    there, back = 1.6, "body turn 180 1"
    while not over.is_set():
        try:
            if s.now() >= again_at:
                # A walk goes by the clock and a script begins looking along -z, so each begins with the way back to where it's walked from.
                at = stands_at(s[n])
                off = (0, 0) if at == NOWHERE else (x - at[0], z - at[2])
                right = [f"body walk {math.copysign(1, d):g} 0 {abs(d) / WALK:.2f}" for d in off[:1] if abs(d) > 0.2]
                along = [f"body walk 0 {math.copysign(1, -d):g} {abs(d) / WALK:.2f}" for d in off[1:] if abs(d) > 0.2]
                to_and_fro = [f"body walk 0 1 {there}", back, f"body walk 0 1 {there}", back] * 5 if "walks" in does else ["body wait 26"]
                waves = ["right swing 0.6 0.3 0 0.6", "right swing -0.6 -0.3 0 0.6", "right wait 0.8"] * 13 if "waves" in does else []
                s[n].play("right rest 0.5", *waves, *right, *along, *to_and_fro)
                again_at = s.now() + (abs(off[0]) + abs(off[1])) / WALK + 5 * 2 * (there + 1) + 0.5
            i = k % 10
            k += 1
            if boxes:
                s[n].make({"op": "set", "id": boxes[i], "field": "Transform.position", "value": offset((side[i][0] + 0.4 * (k // 10 % 3), 1.2, side[i][2]))}, label=f"{n} lets a box fall")
        except Refused as e:
            trouble.append(f"{n} at {s.now():.0f} s: {str(e)[:1000]}")
        over.wait(3)


# A game says each second what waits on its lines, and one made for measuring also what came of whom (`CAME at`).
OFTEN = {"PE_LINES": "1"}
CAME = re.compile(r"; of (\w{8}) came (\d+) entries (\d+) B, (\d+) of them late (\d+) B, frames (\d+) to (\d+)")


def stood_still(s, n, since, until_):
    """For how long the frame up to which this player's game says all is settled stayed the same, at the longest, and how far behind it was."""
    said, still, first = [x for x in (s[n].settling() or [[]])[-1] if since <= x[0] <= until_], (0.0, None), None
    for x in said:
        if first is None or x[2] != first[2]:
            first = x
        still = max(still, (x[0] - first[0], x), key=lambda a: a[0])
    if not said:
        return f"{n}'s settling says nothing"
    most = max(said, key=lambda x: x[1])
    return (f"{n}'s settling stood still for {still[0]:.1f} s at the longest" + (f" (at frame {still[1][2]}, waiting for {still[1][3]})" if still[1] else "")
            + f", and was at most {most[1]:.1f} s behind (at {most[0] - since:.0f} s, waiting for {most[3]})")


def how_joining_went(s, who, began, inside, stated, until_):
    """Says what it took until `who` was in and said something of the world, and what that did to the others."""
    since = lambda t: "never" if t is None else f"{t - began:.1f} s after the start"
    says = any(l.startswith("CAME at") for _, l in s[who].lines)
    s.say(f"JOINED {who}: a body {since(inside)}, the first statement {since(stated) if says else 'not known: only a game made for measuring says it'}")
    settled = next((t for t, behind, frame, _ in (s[who].settling() or [[]])[-1] if (stated or inside) and t >= (stated or inside) and frame and behind <= SETTLED_WITHIN), None)
    s.say(f"JOINED {who}: what the players state is settled within {SETTLED_WITHIN:g} s for {who} {since(settled)}")
    for n in (n for n in s.names if n != who and s[n].running()):
        s.say(f"JOINED {who}: {stood_still(s, n, began, until_)}")
    # Only a game made for measuring says this (`CAME at`).
    lines = [(t, l) for t, l in s[who].lines if l.startswith("CAME at") and t >= began]
    names = {s[n].key(): n for n in s.names if s[n].key()}
    for what, t in (("once it had a body", inside), ("at its first statement", stated), ("in the end", until_)):
        line = next((l for at, l in lines if t is not None and at >= t), lines[-1][1] if lines and t is not None else None)
        if line is None:
            continue
        for key, n, size, late, late_size, first, last in CAME.findall(line):
            s.say(f"JOINED {who}, {what}: of {names.get(key, key)} it had {n} actions, {int(size) / 1000:.0f} kB; {late} of them, {int(late_size) / 1000:.0f} kB, came more than 2 s late; they are of frames {first} to {last}")
    if not lines:
        s.say(f"JOINED {who}: this game doesn't say what it fetched")
    for n in s.names:
        if s[n].process:
            s.say(f"JOINED {who}: {n}'s ticks: {ticks(s[n])}")


def both_busy(s, far, x=0.0, z=0.0, **does):
    """W by the origin, where they stand anyway, or by `x`, `z`, and B `far` from there do something until the event is set. Gives back
    that, what went wrong, and the two threads."""
    ground(s["W"], "Field", (x, 0, z - far / 2), (20 + abs(x), 0.5, far / 2 + 20 + abs(z)))
    arrive(s, "B", (x, 0, z - far))
    over, trouble, homes = threading.Event(), [], {"W": (x, z), "B": (x, z - far)}
    busy = [threading.Thread(target=keeps_busy, args=(s, n, at, over, trouble), kwargs=does, daemon=True) for n, at in homes.items()]
    for b in busy:
        b.start()
    return over, trouble, busy


def holds_far_away(s, far=2000.0, x=14.0, z=14.0, long=1500):
    """W plays as ever. B stands in one place on the other side of the origin, 2 km away, and moves something in the hand all the while: each
    of those actions names where it is, so W hears nothing of B, not even that they walked somewhere else."""
    ground(s["W"], "Field", (x, 0, z), (30, 0.5, 40))
    ground(s["W"], "Far field", (x, 0, z - far), (8, 0.5, 8))
    arrive(s, "B", (x, 0, z - far))
    held = s["B"].make(box("$h", "Held", (x + 0.25, 0.1, z - far - 0.45)))["$h"]
    time.sleep(1.5)
    # All in one: a hand lets go when its next steps begin.
    s["B"].play("right reach first 0.8", "right wait 0.2", "right close", "right wait 0.4", "right lift 0.5 0.6",
                *["right swing 0.3 0.1 0 0.5", "right swing -0.3 -0.1 0 0.5", "left swing -0.3 0.1 0 0.5", "left swing 0.3 -0.1 0 0.5"] * long)
    if not soon(8, lambda: holder(s["B"], held) == member(s["B"])):
        raise Failed("B didn't get hold of the box")
    over, trouble = threading.Event(), []
    busy = [threading.Thread(target=keeps_busy, args=(s, "W", (x, z), over, trouble), daemon=True)]
    busy[0].start()
    return over, trouble, busy


def last_heard(s, n, of):
    """How old the newest action is that this player's game has of another one, if it says so."""
    line = next((l for _, l in reversed(s[n].lines) if l.startswith("CAME at")), "")
    newest = next((int(m[-1]) for m in CAME.findall(line) if m[0] == s[of].key()), None)
    return f"{n} doesn't say what they heard of {of}" if newest is None else f"the newest action of {of} that {n} has is {(s[n].info()['frame'] - newest) / 60:.0f} s old"


def joins_later(s, check, alone, begin=lambda s: both_busy(s, 140.0), beside=(-4, 0, -4), most=300.0, within=None, brings_too=False):
    """W and B play far from each other for `alone` seconds, and go on while C joins beside W, `within` so many seconds."""
    over, trouble, busy = begin(s)
    time.sleep(alone)
    brought = brings(s, check, "W", (-8, 0.1, 4), {"B": None}, 31) if brings_too else []
    s.say(f"JOINED C: just before, {last_heard(s, 'W', 'B')}")
    s.say(f"C joins now; W stands at {stands_at(s['W'])}, B at {stands_at(s['B'])}")
    began, inside, stated = s.now(), None, None
    first = lambda: next((t for t, l in s["C"].lines if t >= began and re.match(r"CAME at \d+: stated \d", l)), None)
    try:
        arrive(s, "C", beside, within=most)
        inside = s.now()
        if s["C"].said("CAME at", 0) or soon(5, lambda: s["C"].said("CAME at", 0)):
            soon(most, first)
        if brings_too:
            has_what_was_brought(s, check, "C", brought, "though it was brought before")
            brings(s, check, "W", (-8, 0.1, 6), {"C": 2.0, "B": None}, 32)
        time.sleep(30)
    finally:
        stated = first()
        over.set()
        for b in busy:
            b.join(30)
        how_joining_went(s, "C", began, inside, stated, s.now())
    if within:
        # An ordinary game doesn't say when it first said something of the world.
        last = stated if s["C"].said("CAME at", 0) else inside
        check(f"C was in within {within:g} s", last and last - began <= within,
              f"{inside - began:.1f} s, the first statement {'not known' if stated is None else f'after {stated - began:.1f} s'}")
    check("W and B could act all the while", len(trouble) <= 2, trouble[:6] or "")
    ends_well(s, check, within=120)


@case(31, "Two play far apart for a minute, and a friend joins beside one of them", "WBC", env=OFTEN)
def joins_after_a_minute(s, check):
    joins_later(s, check, 60.0, brings_too=True)


@case(32, "Two play far apart for ten minutes, and a friend joins beside one of them", "WBC", env=OFTEN)
def joins_after_ten_minutes(s, check):
    joins_later(s, check, 600.0)


@case(39, "One plays for ten minutes, another stands 2 km away with something in the hand, and a friend joins the first", "WBC", env=OFTEN)
def joins_while_one_is_very_far(s, check):
    # Whoever joins needs all that the far one did since the last thing the near one heard of them (@engine-architect, @diverge-eng).
    joins_later(s, check, 600.0, holds_far_away, (10, 0, 10), within=10.0)


def only(s, check, *does, x=0.0, z=0.0, far=140.0, play=60.0):
    # In case 31 nothing settled for a hundred seconds, while two walked, waved and let boxes fall so far from each other (2026-12-26).
    over, trouble, busy = both_busy(s, far, x, z, does=does)
    began = s.now()
    time.sleep(play)
    over.set()
    for b in busy:
        b.join(30)
    ended, what, keys = s.now(), f"BUSY {', '.join(does)}, W by x = {x:g}, z = {z:g} m", {s[n].key(): n for n in "WB"}
    for n in "WB":
        s.say(f"{what}: {stood_still(s, n, began, ended)}")
        came = [(t, {keys.get(k, k): int(many) for k, many, *_ in CAME.findall(l)}) for t, l in s[n].lines if l.startswith("CAME at") and began + 10 <= t <= ended - 5]
        if len(came) > 1:
            (t0, a), (t1, b) = came[0], came[-1]
            s.say(f"{what}: {n} got " + ", ".join(f"{(b[m] - a.get(m, 0)) / (t1 - t0):.0f} actions a second of {m}" for m in b if m != n))
    check("W and B could act all the while", len(trouble) <= 2, trouble[:6] or "")
    ends_well(s, check, within=120)


@case(34, "Two are far apart for a minute, and only walk", "WB", env=OFTEN)
def only_walk(s, check):
    only(s, check, "walks")


@case(35, "Two are far apart for a minute, stand still and only wave a hand", "WB", env=OFTEN)
def only_wave(s, check):
    only(s, check, "waves")


@case(36, "Two are far apart for a minute, stand still and only let boxes fall", "WB", env=OFTEN)
def only_drop(s, check):
    only(s, check, "drops")


# At the origin the borders of the places of all sizes meet, and whoever walks across it is in other places of every size at once.
@case(37, "Two are far apart for a minute, walk, wave and let boxes fall, both on the same side of the world's origin", "WB", env=OFTEN)
def beside_the_origin(s, check):
    only(s, check, "walks", "waves", "drops", x=14.0, z=-10.0)


@case(38, "Two are far apart for a minute, walk, wave and let boxes fall, one on each side of the world's origin", "WB", env=OFTEN)
def the_origin_between(s, check):
    only(s, check, "walks", "waves", "drops", x=14.0, z=14.0, far=150.0)


@case(33, "As case 27, but B reaches only W directly, for the whole game, and A comes back to B twice", "WAB")
def reaches_only_one(s, check, far=120.0, gone=3.0):
    # Two friends behind home routers may never see each other directly (@engine-architect).
    apart = [n for n in s.names if n not in "WB"]
    for n in apart:
        s.never_meet(n, "B")
    both_walk_up(s, check, far)
    for time_ in ("first", "second"):
        s["A"].quit()
        time.sleep(gone)
        arrive(s, "A", (1000, 0, 0))
        have_each_other(s, check, "A", "B", f"back for the {time_} time")
    ends_well(s, check, within=120)
    got = {">".join(w): much for w, much in s.passed().items() if "B" in w and {*w} & {*apart} and much}
    check(f"nothing went between B and {' or '.join(apart)} directly", not got, got or "")


def sees_again(s, who, other, since, most=90.0):
    """`other` walks to and fro all the while. How many seconds after `since` it is until `who` sees them where they are for a second in which
    they moved by 2 m or more, or None. Somebody cut off sees them stand where they were last heard of."""
    began, first, far = None, None, 0.0
    while s.now() - since < most:
        at = stands_at(s[other])
        try:
            there = at != NOWHERE and has_body(s, who, other, 1.5)
        except Refused:
            there = False
        if not there:
            began = None
        elif began is None:
            began, first, far = s.now(), at, 0.0
        else:
            far = max(far, math.dist(first, at))
            if s.now() - began >= 1 and far >= 2:
                return began - since
        time.sleep(0.1)
    return None


def settled_after(s, since, within=5.0, most=60.0):
    """How many seconds after `since` it is until what the players state is settled up to `within` seconds before the present, for all of them
    and up to a time after `since`; or None."""
    names = [n for n in s.names if s[n].running()]

    def first(n):
        return next((t for t, late, *_ in (s[n].settling() or [[]])[-1] if t - late > since and late <= within), None)

    while s.now() - since < most:
        when = [first(n) for n in names]
        if None not in when:
            return max(when) - since
        time.sleep(0.5)
    return None


RETURN = re.compile(r"regions: a return(: \d+ places to work out| is in: | came to nothing for now: (.*)| has been under way for (\d+) s)")


def returns(s, n, since):
    """What this player's game says of its returns since then: when each was begun, was in, and came to nothing, and why."""
    begun, in_, failed = [], [], []
    for t, l in list(s[n].lines):
        if t < since or not (m := RETURN.match(l)):
            continue
        if m[1].endswith("work out"):
            begun.append(t)
        elif m[1].startswith(" is in"):
            in_.append(t)
        elif m[2]:
            failed.append((t, m[2]))
    return begun, in_, failed


def returns_are_in(s, check, cut_at, back, most=60.0):
    """Everybody who begins a return after a cut gets what the other side did in, at the second try at the latest (@engine-architect,
    @diverge-eng): until then the two sides stay apart. Not everybody has to begin one."""
    names = [n for n in s.names if s[n].running()]
    open_ = lambda: [n for n in names if (x := returns(s, n, cut_at))[0] and (not x[1] or x[1][-1] < x[0][-1])]
    left = until_none(most, open_)
    bad = {}
    for n in names:
        begun, in_, failed = returns(s, n, cut_at)
        after = lambda all_: [round(t - back, 1) for t in all_]
        s.say(f"BACK: {n}'s returns, in s after the line was there again: begun {after(begun)}, in {after(in_)}, came to nothing {[(round(t - back, 1), why[:60]) for t, why in failed]}")
        if n in left or len(failed) > 1:
            bad[n] = f"{len(begun)} begun, {len(in_)} in, {len(failed)} came to nothing"
    check("whoever begins a return gets it in, at the second try at the latest", not bad, bad or "")
    still = stands_still(s, back)
    check("no game stands still for more than a second meanwhile", not still, still or "")


def stands_still(s, since, most=1.0):
    """How long each game's longest tick since then was, in s: while a tick lasts, the whole game stands (@diverge-eng saw up to 46 s while a
    return was planned, case 33, 2026-12-26). The names of those with one over `most` s."""
    out = {}
    for n in (n for n in s.names if s[n].running()):
        try:
            with open(os.path.join(s[n].home, "ticks.txt"), encoding="utf-8", errors="replace") as f:
                text = f.read()
        except OSError:
            continue
        opened = re.search(r"opened at Unix time ([\d.]+)", text)
        at = float(opened[1]) - (time.time() - s.now()) if opened else 0.0
        out[n] = max(((float(ms) / 1000, round(at + float(t) - since, 1)) for t, ms in re.findall(r"^long t=([\d.]+) .*?tick_ms=([\d.]+)", text, re.M) if at + float(t) >= since), default=(0.0, 0.0))
    s.say("BACK: the longest tick since then: " + ", ".join(f"{n} {ms * 1000:.0f} ms at {t} s" for n, (ms, t) in out.items()))
    return {n: f"{ms:.1f} s, {t} s after the line was there again" for n, (ms, t) in out.items() if ms > most}


def last_return_in(s, back, most=90.0, begins=15.0):
    """Waits until every return begun since `back` is in, and says how many seconds after that the last one was; None if nobody begins one within
    `begins` s, infinity if one isn't in after `most` s."""
    names = [n for n in s.names if s[n].running()]
    while (now := s.now()) - back < most:
        all_ = [returns(s, n, back) for n in names]
        if now - back >= begins and all(not begun or (in_ and in_[-1] >= begun[-1]) for begun, in_, _ in all_):
            last = max((in_[-1] - back for _, in_, _ in all_ if in_), default=None)
            # Until then the two sides are apart, and nothing can settle: that's no fault of its own (`settles`; batch 671).
            s.recovers = max(s.recovers, (last or 0.0) + SETTLES_AFTER_RETURN)
            return last
        time.sleep(0.5)
    return math.inf


def settles_soon(check, took):
    """`took`: how many seconds after all were one again everything was settled. 10 were the aim before it was known how long a return takes
    (@engine-architect, after batch 644)."""
    check(f"everything settles within {SETTLES_AFTER_RETURN:g} s after both sides are one again", took is not None and took <= SETTLES_AFTER_RETURN, "not within 60 s" if took is None else f"{took:.1f} s")


def comes_together(s, check, who, walker, most=90.0):
    """`who` has just been connected again, and `walker` walks to and fro. Says how long it takes until they see each other move again, and
    checks that everything settles soon after that. Who is heard again may be seen to move, and all may count as settled, for a while before the
    return is planned (batch 644): so both are looked at again once the last return is in."""
    since = s.now()
    t = sees_again(s, who, walker, since, most)
    s.say(f"BACK: {who} first sees {walker} move " + (f"not within {most:g} s" if t is None else f"{t:.1f} s after the line was there again"))
    in_ = last_return_in(s, since, most)
    s.say("BACK: " + ("nobody begins a return" if in_ is None else f"not every return is in after {most:g} s" if in_ == math.inf else f"the last return is in {in_:.1f} s after the line was there again"))
    # From then on all are one again.
    one = since + max(t or 0.0, 0.0 if in_ in (None, math.inf) else in_)
    again_ = sees_again(s, who, walker, one, 30.0)
    check(f"{who} sees {walker} move again, with every return in", again_ is not None and in_ != math.inf, "not within 30 s" if again_ is None else f"{one + again_ - since:.1f} s after the line was there again")
    took = settled_after(s, one)
    s.say("BACK: " + ("nothing is settled within 60 s after that" if took is None else f"everything is settled {one + took - since:.1f} s after the line was there again, {took:.1f} s after all were one"))
    settles_soon(check, took)


@case(40, "One of three loses the connection for 20 s in a home; each moves something meanwhile, two of them the same thing", "WAB", preset="home")
def cut_off_for_a_moment(s, check, gone=20.0, at=250.0):
    # What @engine-architect asks of the user's first test; case 4 is the long one.
    reopens(s, private="false", **({"range": s.range} if s.range else {}))
    s.hanger()
    # W comes in again out on the flat ground, where the others arrive too.
    s.arrive_at((at, 0, 0))
    time.sleep(3)
    reopens(s)
    check("W stands outside the court", soon(30, lambda: math.dist(position(s["W"].body()), (at, 0, 0)) < 3), stands_at(s["W"]))
    arrive(s, "A", (at + 2, 0, 0))
    # Clear of the boxes, since B walks to and fro.
    arrive(s, "B", (at - 4, 0, 0))
    z, names = -4.0, ("A", "B", "W", "Shared")
    got = s["W"].make(*[box(f"$b{i}", f"Box {n}", (at - 1.5 + i, STEP / 2 + 0.01, z), parent=hangs(s["W"])) for i, n in enumerate(names)], label="four boxes")
    boxes = {n: got[f"$b{i}"] for i, n in enumerate(names)}
    for n in "AB":
        until(f"{n} has the boxes", 20, lambda: s[n].object(boxes["Shared"]))
    time.sleep(2)
    goes = {n: (at - 1.5 + i, STEP / 2 + 0.01, z - 2) for i, n in enumerate("ABW")}
    # The one that two of them move lies apart, so nothing else depends on whose place counts.
    shared = {"A": (at + 4, STEP / 2 + 0.01, z), "B": (at + 4, STEP / 2 + 0.01, z - 2)}
    move = lambda n, i, to: s[n].make({"op": "set", "id": i, "field": "Transform.position", "value": offset(to)}, label=f"{n} moves a box")
    s["B"].play("right rest 0.5", *["body walk 0 1 0.8", "body turn 180 1"] * 90)
    time.sleep(1)
    s.cut("A")
    began = s.now()
    time.sleep(4)
    for n in "ABW":
        move(n, boxes[n], goes[n])
    move("A", boxes["Shared"], shared["A"])
    time.sleep(4)
    move("B", boxes["Shared"], shared["B"])
    time.sleep(max(0, gone - (s.now() - began)))
    nowhere = (math.inf,) * 3
    apart = {n: s[n].place_of(boxes["Shared"]) or nowhere for n in "AB"}
    check("while they're apart, each has the box where they put it themselves", all(math.dist(apart[n], shared[n]) < 0.1 for n in "AB"), apart)
    s.mend("A")
    back = s.now()
    comes_together(s, check, "A", "B")
    s["B"].play("body wait 1", "right rest 0.5")
    time.sleep(2)
    for a, b in ("AB", "AW", "BW"):
        have_each_other(s, check, a, b, "once A is back")

    def lie(n):
        return {b: s[n].place_of(boxes[b]) for b in names}

    def right(n):
        has = lie(n)
        return all(has[b] and math.dist(has[b], goes[b]) < 0.1 for b in "ABW") and has["Shared"] and min(math.dist(has["Shared"], x) for x in shared.values()) < 0.1

    for n in "WAB":
        told(s, check, f"{n} has each box where somebody put it", lambda: right(n), lambda: {b: [round(v, 2) for v in p] if p else p for b, p in lie(n).items()})
    last = {n: s[n].place_of(boxes["Shared"]) or nowhere for n in "WAB"}
    check("the box that two of them moved lies in one place for all", max(math.dist(last["W"], last[n]) for n in "AB") < 0.05, last)
    returns_are_in(s, check, began, back)
    whose = {n: min(shared, key=lambda who: math.dist(last[n], shared[who])) if last[n] != nowhere else "nobody" for n in "WAB"}
    s.say(f"BACK: of the box that both moved, whose place counts for whom: {whose}")
    ends_well(s, check, within=120)


# What v0.3.0 itself saved: its courtyard, a leaning tower that its own interface built, and two boxes far out (a test of `pe-app/src/home.rs`
# opens the same file). Where it said that they were.
OLD_HOME = os.path.join(HERE, "..", "..", "pe-world", "tests", "data", "home-v0.3.0.bin")
OLD_TOWER = [(1.5063, -3.5952, 6.0008), (1.4998, -3.0979, 6.0016), (1.5248, -2.6002, 5.9910), (1.6213, -2.1021, 5.9707), (1.5664, -1.6027, 6.0273), (1.5796, -1.1033, 5.9706)]
# As v0.3.0 writes a home's settings; it knows no range.
OLD_SETTINGS = """# My Domain's settings (Primordial Engine). Edited by the game; safe to read.
format = 1
label = "My Domain"
browsable = false
private = true
domain = b9f4546582ee85dd7825c44f63e23172
courtyard = 1
"""


class OldHome:
    """What to look for in the home that v0.3.0 saved."""

    def __init__(self, s, check):
        self.s, self.check = s, check

    def put(self, folder, settings):
        """That home, in place of whatever is in this folder."""
        if os.path.isdir(folder):
            shutil.rmtree(folder)
        os.makedirs(folder)
        shutil.copy(OLD_HOME, os.path.join(folder, "home.bin"))
        for name, text in (("home.from", "none"), ("domain.toml", settings)):
            with open(os.path.join(folder, name), "w", encoding="utf-8", newline="\n") as f:
                f.write(text)

    def in_it(self, n):
        """Where the things that v0.3.0 named are in this player's world."""
        s = self.s
        return {o["name"]: position(o) for o in s[n].query({"name_like": "Tower "}) + s[n].query({"name_like": "At "}) if re.fullmatch(r"Tower [0-5]|At (40|200) m", o.get("name") or "")}

    def right(self, n, far):
        has = self.in_it(n)
        tower_ = far == 200 or all(f"Tower {k}" in has and math.dist(has[f"Tower {k}"], at) < 0.1 for k, at in enumerate(OLD_TOWER))
        return tower_ and f"At {far} m" in has and abs(has[f"At {far} m"][0] - far) < 0.1

    def as_it_was(self, n, when, far=40):
        """`far`: 40 for the tower and the nearer one of the boxes far out, 200 for the farther one alone."""
        what = "the box at 200 m" if far == 200 else "the tower's six boxes and the one at 40 m"
        told(self.s, self.check, f"{n} has {what} where v0.3.0 left them, {when}", lambda: self.right(n, far), lambda: {k: [round(v, 2) for v in at] for k, at in sorted(self.in_it(n).items())})

    def remembers(self):
        """All that's in W's world but for players' bodies, right after the old home was opened, so that `all_there` can look for it. v0.3.0 saved
        no word of who made a thing, so what the end of a case says of things that somebody made leaves these out (batch 628)."""
        self.things = {}
        world = self.s["W"].world("latest")
        for i, o in world.items():
            above, body = o, False
            while above is not None and not body:
                body = bool({"Player", "Hand"} & {*above["components"]})
                above = world.get(above.get("parent"))
            # The game makes the scenery itself.
            if not body and "Transform" in o["components"] and o.get("name") not in ("Lamp", "Floor", "World settings"):
                self.things[i] = (o.get("name"), position(o))
        self.s.say(f"OLD HOME: {len(self.things)} things are in it")

    def all_there(self, n, when, atleast=20):
        """That this player has every one of them that lies where they have everything, and where it was."""
        def looks():
            world, has = self.s[n].world("latest"), self.s[n].has()
            near = {i: x for i, x in self.things.items() if has is None or cell_at(x[1]) in has}
            wrong = [f"{name} ({i}): {position(world[i]) if i in world else 'gone'}, was at {at}" for i, (name, at) in near.items() if i not in world or math.dist(position(world[i]), at) > 0.1]
            return near, wrong

        told(self.s, self.check, f"{n} has all things of the old home that are near them, {when}", lambda: (x := looks()) and len(x[0]) >= atleast and not x[1], lambda: (lambda near, wrong: [f"{len(near)} looked for", *wrong[:8]])(*looks()))
        self.s.say(f"OLD HOME: {len(looks()[0])} of {len(self.things)} were looked for at {n}")

    def arrive_elsewhere(self):
        """The things that v0.3.0's players built hang on what marks where players arrive, and all of it moves along with that (batch 628). So
        from here on the lamp marks it, which nothing hangs on. A home isn't saved with its lamp, so nothing may be opened again after this."""
        w = self.s["W"]
        named = {o.get("name"): o["id"] for o in w.query(fields=("Name",)) if o.get("name") in ("Arrival", "Lamp")}
        w.make({"op": "set", "id": named["Arrival"], "field": "Name.text", "value": "Arrival before"},
               {"op": "set", "id": named["Lamp"], "field": "Name.text", "value": "Arrival"}, label="players arrive elsewhere")

    def says(self, since, about):
        """What W's console says of it from this line on."""
        for t, l in self.s["W"].lines[since:]:
            if re.search(about, l):
                self.s.say(f"OLD HOME: W says at {t:.1f} s: {l[:300]}")

    def built_on(self, n):
        """That player builds a box there. Gives back a check that W has it."""
        s, w = self.s, self.s["W"]
        new = s[n].make(box("$b", "New box", (-1.5, -3.79, 6), parent=hangs(s[n])))["$b"]
        time.sleep(3)
        lies = s[n].place_of(new)
        return lambda what: told(s, self.check, what, lambda: (p := w.place_of(new)) and math.dist(p, lies) < 0.05, lambda: [w.place_of(new), lies])


OLD_SAYS = r"^home: |older version|couldn't be read|can't be read|left out|damaged"


@case(41, "A home that v0.3.0 saved is opened, a friend joins, both have all that was in it, and it's closed and opened again", "WAB", preset="home")
def an_old_home(s, check):
    # The user's own homes are from v0.3.0 (@engine-architect, @provenance-eng).
    w, old = s["W"], OldHome(s, check)
    w.quit()
    old.put(home_of(w), OLD_SETTINGS)
    since = len(w.lines)
    reopens(s, private="false", **({"range": s.range} if s.range else {}))
    old.says(since, OLD_SAYS)
    old.as_it_was("W", "once the home is open")
    old.remembers()
    s.join("A")
    old.as_it_was("A", "who has just joined")
    s.hanger()
    has_new = old.built_on("A")
    has_new("W has what A builds there now")
    s["A"].quit()
    s.names.remove("A")
    time.sleep(3)
    reopens(s)
    old.as_it_was("W", "after it was closed and opened again")
    has_new("and what A had built is in it")
    old.all_there("W", "after it was closed and opened again")
    # Opened again it may be there in part, and what's far away comes from the disk when somebody stands there.
    old.arrive_elsewhere()
    arrive(s, "B", (200, 0, 4))
    old.as_it_was("B", "who has come in far from W", far=200)
    old.all_there("B", "far from W", atleast=1)
    ends_well(s, check)


# "Distance" on "Everything": the widest range there is, in cells on every side.
WIDEST = 8


LOCKED = b"(locked by a game)"


def content(at):
    """What is in a file, or LOCKED: on Windows nobody else may read one that a game holds locked."""
    try:
        with open(at, "rb") as file:
            return file.read()
    except PermissionError:
        return LOCKED


def all_files(folder):
    """Every file and folder below this one: what is in it, and when it was last written."""
    out = {}
    for d, folders, files in os.walk(folder):
        for f in (*folders, *files):
            at = os.path.join(d, f)
            try:
                out[os.path.relpath(at, folder)] = (content(at) if f in files else None, os.stat(at).st_mtime_ns)
            except FileNotFoundError:
                # A game that runs there has just taken it away.
                pass
    return out


@case(42, "Somebody who has played v0.3.0 starts the test version for the first time, as a player does, and a friend joins", "WAB", preset="home")
def a_first_start(s, check):
    # For the test version of regions alone (@engine-architect): it has regions on by itself, a home without a range gets 2, and it plays in a
    # folder of its own, into which it copies the player's at its first start. In every other version this is red.
    if not s.range:
        raise Failed("this case is about a world with a range")
    w, old = s["W"], OldHome(s, check)
    w.quit()
    # Its own data folder is where the game looks for it by itself.
    theirs = os.path.join(w.home, "Primordial Engine" if os.name == "nt" else "Library/Application Support/Primordial Engine" if sys.platform == "darwin" else "primordial-engine")
    # As v0.3.0 left it, but that friends may come in: else W would first have to invite them.
    old.put(os.path.join(theirs, "domains", "home"), OLD_SETTINGS.replace("private = true", "private = false"))
    shutil.copy(os.path.join(w.home, "identity.seed"), theirs)
    with open(os.path.join(theirs, "settings.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.write("voice.volume = 90\n")
    before = all_files(theirs)
    for p in s.players.values():
        p.as_a_player = True

    def same(when):
        now = all_files(theirs)
        # Neither the same nor changed, as nobody can tell while the game holds it.
        locked = sorted(f for f, (data, _) in now.items() if data == LOCKED)
        if locked:
            s.say(f"not compared in the player's own folder, since a game holds it locked: {locked}")
        differ = sorted(f for f in {*before, *now} - {*locked} if before.get(f) != now.get(f))
        check(f"the player's own folder is the same to the byte, {when}", not differ, differ[:8] or f"{len({*before} - {*locked})} files and folders")

    def starts():
        since = len(w.lines)
        w.start()
        until("W opens the home", 120, lambda: s._up(w))
        w.tell("row 4 admin")
        until("whoever comes in is an admin", 30, lambda: w.said("comes in by Stranger", since))
        old.says(since, OLD_SAYS + r"|^regions: |test version|trial|regions test")

    def distance(cells, when):
        def has():
            return [o["components"]["SimRange"]["cells"] for o in w.query({"has": "SimRange"})]
        told(s, check, f"the home's distance is {cells} cells, {when}", lambda: has() == [cells], has)

    starts()
    # Beside the player's own folder, or wherever else it lies: the one with the same identity and a home in it.
    seed = before["identity.seed"][0]
    copies = [d for d, _, files in os.walk(w.home) if d not in (w.home, theirs) and "identity.seed" in files and content(os.path.join(d, "identity.seed")) == seed]
    check("the test version has a folder of its own, with a copy of who the player is", len(copies) == 1, [os.path.relpath(d, w.home) for d in copies])
    if copies:
        has = all_files(copies[0])
        s.say(f"locked by the game in its own folder: {sorted(f for f, (data, _) in has.items() if data == LOCKED)}")
        check("and of what they had set", has.get("settings.txt", (b"",))[0].startswith(b"voice.volume = 90"), sorted(has)[:20])
        s.say(f"the home in it: {sorted(os.listdir(home_of(w, copies[0])))}")
    old.as_it_was("W", "at the first start")
    distance(2, "though its settings say nothing of it")
    old.remembers()
    same("after the first start")
    # A has never played.
    s.join("A")
    old.as_it_was("A", "who has just joined")
    s.hanger()
    has_new = old.built_on("A")
    has_new("W has what A builds there now")
    s["A"].quit()
    s.names.remove("A")
    settings = w.query({"has": "SimRange"})[0]["id"]
    w.make({"op": "set", "id": settings, "field": "SimRange.cells", "value": WIDEST}, label="everything")
    s.range = WIDEST
    old.as_it_was("W", "seen from the tower, once the distance is on Everything", far=200)
    time.sleep(3)
    w.quit()
    check("W's game ended as asked", w.process.returncode == 0, w.process.returncode)
    starts()
    distance(WIDEST, "after the next start")
    old.as_it_was("W", "after the next start")
    old.as_it_was("W", "seen from the tower after the next start", far=200)
    has_new("what A had built is still there: nothing was copied again")
    s.join("B")
    old.as_it_was("B", "who has come in by the tower")
    old.as_it_was("B", "seen from the tower", far=200)
    for n in "WB":
        old.all_there(n, "in the end")
    old.arrive_elsewhere()
    ends_well(s, check)
    same("in the end")


# What a player reads whose version couldn't be put together with the others', and where that version then is.
AWAY_TOO_LONG = "You were away too long for your version and the others' to be put together."
SAVED = os.path.join("domains", "saved")


def saved_versions(p):
    """The folders of the versions of others' domains that this player's game has saved whole."""
    return [d for d, _, files in os.walk(os.path.join(p.home, SAVED)) if "domain.toml" in files and "home.bin" in files and not d.endswith(("part", "gone"))]


def opened_alone(s, by, folder, look):
    """Opens a copy of a saved version as another player's home, by themselves, and gives back what `look` finds there. Its files are a home's."""
    p = s[by]
    home = os.path.join(p.home, "domains", "home")
    shutil.copytree(folder, home, ignore=shutil.ignore_patterns("*.lock", "*.own"))
    p.start()
    try:
        until(f"{by} opens the saved version", 120, lambda: s._up(p))
        soon(20, lambda: look(p))
        return look(p)
    finally:
        p.quit()
        # They were in a world of their own, so nobody has to settle without them.
        s.left = [x for x in s.left if x[1] != by]
        s.names.remove(by)


@case(43, "The owner of a home and a friend are apart for five minutes, both build and move the same box, then the line is back", "WAB", preset="home")
def apart_for_five_minutes(s, check, gone=300.0, most=480.0, asked=360.0, at=250.0):
    # @engine-architect's: one world again within six minutes (`asked`), with all that the owner built. What the friend built is there too, or the friend is
    # told why not, has a saved version with it, and is in again by themselves. B only opens that version.
    # On purpose the game takes up to seven minutes until the friend goes, and they still have to join (@diverge-eng): so it's red after eight.
    reopens(s, private="false", **({"range": s.range} if s.range else {}))
    s.hanger()
    s.arrive_at((at, 0, 0))
    time.sleep(3)
    reopens(s)
    check("W stands outside the court", soon(30, lambda: math.dist(position(s["W"].body()), (at, 0, 0)) < 3), stands_at(s["W"]))
    arrive(s, "A", (at + 2, 0, 0))
    lies = lambda x, z: (at + x, STEP / 2 + 0.01, z)
    both = s["W"].make(box("$b", "Shared", lies(-6, -4), parent=hangs(s["W"])), label="the box that both move")["$b"]
    until("A has the box", 20, lambda: s["A"].object(both))
    # Case 44 is about somebody who has only just come in, and was removed for it here, too (batch 653).
    time.sleep(15)
    shared, rows = {"W": lies(6, -4), "A": lies(6, -7)}, {"W": -4, "A": -7}
    # Where each built what: {player: {id: place}}.
    built = {"W": {}, "A": {}}

    def builds(n, name, to):
        i = s[n].make(box("$b", name, to, parent=hangs(s[n])), label=name)["$b"]
        built[n][i] = to

    s.cut("A")
    began, moved, k = s.now(), False, 0
    s.recovers = most
    while (gone_for := s.now() - began) < gone - 5:
        for n in "WA":
            builds(n, f"{n} built {k}", lies(-4 + 0.8 * k, rows[n]))
        k += 1
        if not moved and gone_for > gone / 3:
            moved = True
            for n in "WA":
                s[n].make({"op": "set", "id": both, "field": "Transform.position", "value": offset(shared[n])}, label=f"{n} moves the box")
        time.sleep(max(1.0, min(30.0, gone - (s.now() - began))))
    nowhere = (math.inf,) * 3
    near = lambda n, i, to, by=0.1: math.dist(s[n].place_of(i) or nowhere, to) < by
    check("while they're apart, each has the box where they put it themselves", all(near(n, both, shared[n]) for n in "WA"), {n: s[n].place_of(both) for n in "WA"})
    apart = s.made.by_since("A", began)
    s.mend("A")
    back = s.now()

    def told_why():
        return next(((t, l) for t, l in list(s["A"].lines) if t >= back and AWAY_TOO_LONG in l), None)

    def has(n, whose):
        """Which things that `whose` built this player's world lacks."""
        return [i for i, to in built[whose].items() if not near(n, i, to)]

    def not_one():
        """What still tells the two worlds apart, or None."""
        try:
            if lacks := {n: len(x) for n in "WA" if (x := has(n, "W"))}:
                return f"of W's {len(built['W'])} things there lack: {lacks}"
            places = [s[n].place_of(both) or nowhere for n in "WA"]
            if math.dist(*places) >= 0.05 or min(math.dist(places[0], x) for x in shared.values()) >= 0.1:
                return f"the box that both moved lies at {places}"
            if len(has("W", "A")) != len(has("A", "A")):
                return f"of A's {len(built['A'])} things W lacks {len(has('W', 'A'))} and A {len(has('A', 'A'))}"
            if not all(has_body(s, a, b, 0.5) for a, b in ("WA", "AW")):
                return "they don't have each other's body"
        except (Refused, NoBody) as e:
            return str(e)[:200]

    left = until_none(most, not_one)
    one = s.now() - back
    check(f"both have one world within {most:g} s after the line was there again, with all that W built", not left, left or f"{one:.1f} s")
    took = settled_after(s, back, most=max(5.0, most - one))
    check("and all of it settles in that time", took is not None, "it doesn't" if took is None else f"{took:.1f} s after the line was there again")
    if left or took is None or max(one, took) > asked:
        s.say(f"BACK: it took longer than the {asked:g} s that were asked for")
    for n in "WA":
        begun, in_, failed = returns(s, n, began)
        after = lambda all_: [round(t - back, 1) for t in all_]
        s.say(f"BACK: {n}'s returns, in s after the line was there again: begun {after(begun)}, in {after(in_)}, came to nothing {[(round(t - back, 1), why[:60]) for t, why in failed]}")
    stands_still(s, back)
    lost, why, versions = has("W", "A"), told_why(), saved_versions(s["A"])
    s.say(f"BACK: of A's {len(built['A'])} things {len(built['A']) - len(lost)} are in W's world; " + (f"{why[0] - back:.1f} s after the line was there again A read: {why[1]}" if why else "A was told nothing") + f"; A has {len(versions)} saved versions")
    if lost:
        # What A did apart may be gone from the others' world, but not without a word, and not from A.
        s.made.perhaps |= apart
        check("A was told why their things aren't there", why is not None, why and why[1])
        check("and has one saved version", len(versions) == 1, versions)
        if versions:
            named = {f"A built {i}" for i in range(len(built["A"]))}
            finds = opened_alone(s, "B", versions[0], lambda p: named <= {o.get("name") for o in p.query({"name_like": "A built "})} and sorted(o["name"] for o in p.query({"name_like": " built "})))
            check("with all in it that A built", bool(finds), finds or "not all of it")
        for i in lost:
            del built["A"][i]
    if "B" in s.names:
        s.names.remove("B")
    # From here on nothing may be lost, whoever built it.
    for n in "WA":
        builds(n, f"{n} built afterwards", lies(-2, rows[n] + 1.5))
    lacks = lambda n: {whose: x for whose in "WA" if (x := has(n, whose))}
    for n in "WA":
        told(s, check, f"{n} has what both built afterwards", lambda: not lacks(n), lambda: lacks(n))
    time.sleep(5)
    s["A"].quit()
    s.names.remove("A")
    time.sleep(3)
    reopens(s)
    told(s, check, "after the home was closed and opened again, W has all of that", lambda: not lacks("W"), lambda: lacks("W"))
    s.names.append("A")
    arrive(s, "A", (at + 2, 0, 0))
    told(s, check, "and so has A, who comes in once more", lambda: not lacks("A"), lambda: lacks("A"))
    ends_well(s, check, within=120)


@case(44, "A player is cut off two seconds after they came in, for a minute, and is back by themselves with what they did", "WAB")
def cut_off_right_after_joining(s, check, after=2.0, gone=60.0):
    # On 14's trials the others removed such a player as one who had never got in (case 4; @engine-architect).
    ground(s["W"], "Floor", (1000, 0, -4), (12, 0.5, 12))
    arrive(s, "B", (1005, 0, 0))
    lies = lambda x, z: (1000 + x, STEP / 2 + 0.01, z)
    boxes = s["B"].make(box("$b", "B's box", lies(0, -4)))["$b"]
    time.sleep(10)
    built = {}

    def builds(n, name, at):
        built[s[n].make(box("$b", name, at), label=name)["$b"]] = (name, at)

    arrive(s, "A", (1000, 0, 0))
    in_at = s.now()
    until("A has B's box", 10, lambda: s["A"].object(boxes))
    builds("A", "A's first box", lies(-3, -4))
    moved = lies(-3, -7)
    s["A"].make({"op": "set", "id": boxes, "field": "Transform.position", "value": offset(moved)}, label="A moves B's box")
    built[boxes] = ("B's box, moved by A", moved)
    did = s.now() - in_at
    time.sleep(max(0.0, after - did))
    s.cut("A")
    began = s.now()
    s.say(f"BACK: A did two things within {did:.1f} s of being in, and was cut off after {began - in_at:.1f} s")
    time.sleep(10)
    builds("A", "A's box from alone", lies(-1, -7))
    builds("B", "B's box from without A", lies(3, -4))
    s["B"].play("right rest 0.5", *["body walk 0 1 0.8", "body turn 180 1"] * 90)
    time.sleep(max(0.0, gone - (s.now() - began)))
    s.mend("A")
    back = s.now()
    comes_together(s, check, "A", "B")
    s["B"].play("body wait 1", "right rest 0.5")
    time.sleep(2)
    for a, b in ("AB", "AW", "BW"):
        have_each_other(s, check, a, b, "once A is back")

    def lacks(n):
        return [f"{name}: {at_ and [round(x, 2) for x in at_]}, not {[round(x, 2) for x in at]}" for i, (name, at) in built.items() if not (at_ := s[n].place_of(i)) or math.dist(at_, at) > 0.1]

    def look(n):
        told(s, check, f"{n} has what A did in the first two seconds, and what both did apart", lambda: not lacks(n), lambda: lacks(n))

    # W stands far away and may have none of it.
    for n in "AB":
        look(n)
    look_at_end(s, (1000, 0, 0), look)
    returns_are_in(s, check, began, back)
    for t, l in s["A"].lines:
        if t > in_at and re.match(r"session: ", l):
            s.say(f"BACK: A reads {t - back:.1f} s after the line was there again: {l[:200]}")
    ends_well(s, check, within=120)


def play(number, exe, out, seed=1, range=0):
    """Plays one case, and gives back its result."""
    title, players, how, body = ALL[number]
    if range:
        players, how = players + "V", {**how, "range": range}
    print(f"case {number}: {title}", flush=True)
    result = {"case": number, "title": title, "checks": [], "played": False}
    began = time.monotonic()
    try:
        with Session(exe, os.path.join(out, f"case-{number}"), players, seed=seed, later=players[1:], **how) as s:
            result["came_in_s"] = s.came
            check = Checks(s)
            result["checks"] = check.list
            try:
                try:
                    body(s, check)
                finally:
                    in_soon(s, check, how)
                    settles(s, check)
            except Exception as e:
                if isinstance(e, NoBody):
                    comes_back(s, str(e).split(" ")[0])
                evidence(s, check.then, state(s))
                raise
            last = state(s) if check.then else None
            running = [n for n in s.names if s[n].running()]
            each(running, lambda n: s[n].quit())
            codes = {n: s[n].process.returncode for n in s.names if s[n].process}
            check("every game ended as asked", set(codes.values()) == {0} and running == [n for n in s.names if n != "V"], codes)
            wrong = {n: c for n in codes if (c := counted(s[n]))}
            check("no game counted a fault of its own", not wrong, wrong or "")
            result["clock_estimates_off"] = harmless(s)
            print(f"case {number}: clock estimates that were off for a while: {result['clock_estimates_off'] or 'none'}")
            result["played"] = True
            if not all(c["ok"] for c in check.list):
                evidence(s, check.then, last)
            else:
                for n in CONSOLES.get(number, ""):
                    if n in s.players:
                        as_text(f"whole console of {n}", os.path.join(s[n].home, "console.txt"))
    except Failed as e:
        result["why"] = str(e)
    except Exception as e:
        result["why"] = f"{type(e).__name__}: {e}"
        traceback.print_exc()
    result["ok"] = result["played"] and all(c["ok"] for c in result["checks"])
    result["seconds"] = round(time.monotonic() - began, 1)
    print(f"case {number}: {verdict(result)}{'' if result['played'] else ', ' + result['why']}, {result['seconds']} s", flush=True)
    return result


def comes_back(s, who, within=15):
    """After a case that broke off since somebody had no body: whether they get one after all, and where the others have it (@engine-architect)."""
    began, at = s.now(), NOWHERE
    while s[who].running() and s.now() - began < within:
        try:
            if (at := stands_at(s[who])) != NOWHERE:
                break
        except Refused:
            pass
        time.sleep(1)
    s.say(f"the case broke off since {who} had no body: " + (f"it's back after {s.now() - began:.0f} s, at {[round(x, 1) for x in at]}" if at != NOWHERE else f"not back within {within} s"))
    for n in (n for n in s.names if n != who and s[n].running()):
        try:
            key = member(s[who])
            has = [[round(x, 1) for x in position(o)] for o in s[n].query({"has": "Player"}) if o["components"]["Player"]["owner"] == key]
            s.say(f"in {n}'s world {who}'s body is {f'at {has}' if has else 'nowhere'}")
        except Exception as e:
            s.say(f"{n} doesn't say where {who}'s body is: {str(e)[:120]}")


def in_soon(s, check, how):
    """That everybody was in soon after they started the game. A game that first builds its scripts may take longer."""
    if how.get("scripts") or not s.came_freely:
        return
    slow = [f"{n}: {t} s" for n, t in s.came_freely if t > IN_WITHIN]
    check(f"everybody who starts the game is in within {IN_WITHIN:g} s", not slow, slow or f"at most {max(t for _, t in s.came_freely)} s")


def settles(s, check):
    """That the players' statements settle: at the end, and all the way but for a while. While a line is late or cut, and for half a
    minute after that (`Session.recovers`), it's no fault if they don't."""
    # After somebody has left it may take a while until everything is settled without them (@engine-architect). How long is said; more than 20 s is red below.
    if s.left:
        left_at, who = s.left[-1]
        names = [n for n in s.names if s[n].running()]

        def settled_without(n):
            """When this game first said that all up to some time after they left is settled, or None."""
            run = (s[n].settling() or [[]])[-1]
            return next((t for t, late, *_ in run if t - late >= left_at and late <= SETTLED_SOON), None)

        def open_yet():
            return [n for n in names if settled_without(n) is None]

        still = until_none(max(0.0, left_at + LEAVING - s.now()), open_yet)
        when = {n: f"{t - left_at:.1f} s" for n in names if (t := settled_without(n)) is not None}
        s.say(f"LEFT: {who} was the last to leave, at {left_at:.1f} s; everything was settled after that within {when}" + (f", and not yet with {still}" if still else ""))
    bad = [(at, s.lines_changed[k + 1][0] if k + 1 < len(s.lines_changed) else math.inf) for k, (at, n) in enumerate(s.lines_changed) if n]
    end, long, most = {}, [], 0.0
    for n in s.names:
        for k, said in enumerate(runs := s[n].settling()):
            since = None
            for at, behind, frame, waits in [*said, (math.inf, 0.0, 0, "-")]:
                if behind > SETTLED_WITHIN and not any(a <= at <= b + s.recovers for a, b in bad):
                    since = since or (at, frame)
                    last = (at, behind, frame, waits)
                elif since:
                    if last[0] - since[0] > UNSETTLED_FOR:
                        long.append(f"{n} from {since[0]:.0f} to {last[0]:.0f} s, then {last[1]:.0f} s behind at frame {last[2]}, waiting for {last[3]}")
                    since = None
            most = max([most, *(b for _, b, _, _ in said)])
            if k == len(runs) - 1 and s[n].running():
                end[n] = said[-1] if said else None
    late = {n: f"{x[1]:.0f} s behind, up to frame {x[2]}, waiting for {x[3]}" if x else "says nothing" for n, x in end.items() if not x or x[1] > SETTLED_WITHIN}
    check(f"what the players state is settled up to {SETTLED_WITHIN:g} s before the end", not late, late or f"at most {max((x[1] for x in end.values()), default=0):.1f} s behind")
    check(f"and was never farther behind for more than {UNSETTLED_FOR:g} s", not long, long[:8] or f"at most {most:.1f} s behind")


def verdict(result):
    return "good" if result["ok"] else "BAD" if result["played"] else "NOT PLAYED"


def main():
    a = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    a.add_argument("exe")
    a.add_argument("cases", nargs="*", type=int, help=f"of {sorted(ALL)}; none: all but {sorted(ASKED_FOR)}")
    a.add_argument("--out", default="regions-cases")
    a.add_argument("--seed", type=int, default=1, help="of the lines' delays and losses")
    a.add_argument("--range", type=int, default=0, help="how many cells on every side of a player's own are there for them; 0: the whole world")
    o = a.parse_intermixed_args()
    if unknown := [n for n in o.cases if n not in ALL]:
        a.error(f"no case {unknown}; there are {sorted(ALL)}")
    left_out = DROPOUT if o.range and regions() not in ("2", "own") else set()
    if asked := sorted(left_out & {*o.cases}):
        a.error(f"with a range, cases {asked} say something only with PE_REGIONS=2: somebody drops out in them")
    if left_out:
        print(f"left out, since somebody drops out in them and PE_REGIONS isn't 2: cases {sorted(left_out)}", flush=True)
    os.makedirs(o.out, exist_ok=True)
    results = [play(n, o.exe, o.out, o.seed, o.range) for n in o.cases or sorted({*ALL} - left_out - ASKED_FOR)]
    with open(os.path.join(o.out, "cases.json"), "w", encoding="utf-8") as f:
        json.dump(results, f, indent=1)
    print(f"cases.json with a range of {o.range}: {json.dumps(results)}")
    for r in results:
        print(f"{r['case']:3} {verdict(r):10} {r['seconds']:6.1f} s  {r['title']}")
    sys.exit(0 if all(r["ok"] for r in results) else 1)


if __name__ == "__main__":
    main()
